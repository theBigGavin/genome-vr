//! 节点只读读取模型：从宿主事实生成有界摘要，不提供状态修改入口。

use chrono::DateTime;

use super::*;

const MAX_PAGE_SIZE: usize = 500;
const MAX_LOG_FILES: usize = 32;
const EVENT_PREVIEW_CHARS: usize = 512;
const SUMMARY_PREVIEW_CHARS: usize = 2_000;

#[derive(Clone)]
struct RecordCursor {
    timestamp: DateTime<Utc>,
    id: String,
}

fn page_limit(limit: usize) -> anyhow::Result<usize> {
    if (1..=MAX_PAGE_SIZE).contains(&limit) {
        Ok(limit)
    } else {
        bail!("分页大小必须在 1..={MAX_PAGE_SIZE}")
    }
}

fn encode_cursor(timestamp: DateTime<Utc>, id: &str) -> String {
    // 数据库按 RFC3339 文本比较；游标必须保留相同精度，不能截断到微秒。
    format!(
        "{}:{id}",
        timestamp.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    )
}

fn decode_cursor(cursor: Option<&str>) -> anyhow::Result<Option<RecordCursor>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let (timestamp, id) = cursor.rsplit_once(':').context("游标格式无效")?;
    if id.is_empty() {
        bail!("游标缺少记录 ID");
    }
    let timestamp = DateTime::parse_from_rfc3339(timestamp)
        .context("游标时间戳无效")?
        .with_timezone(&Utc);
    Ok(Some(RecordCursor {
        timestamp,
        id: id.to_owned(),
    }))
}

fn preview(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

pub(super) fn session_events_response(
    state: &DaemonState,
    id: &str,
    after: Option<u64>,
    limit: usize,
) -> anyhow::Result<DaemonResponse> {
    let limit = page_limit(limit)?;
    let path = session_path(&state.session, id)?;
    let page = read_event_page(&path, after, limit)?;
    let events = page
        .events
        .into_iter()
        .map(|event| {
            let content = event.message.content.as_deref().unwrap_or_default();
            serde_json::json!({
                "seq": event.seq,
                "recorded_at": event.recorded_at.map(|time| time.to_rfc3339()),
                "role": event.message.role,
                "content_chars": content.chars().count(),
                "content_preview": preview(content, EVENT_PREVIEW_CHARS),
                "tool_call_count": event.message.tool_calls.as_deref().unwrap_or_default().len(),
            })
        })
        .collect::<Vec<_>>();
    let next_cursor = events
        .last()
        .and_then(|event| event["seq"].as_u64())
        .or(after);
    Ok(DaemonResponse {
        ok: true,
        message: format!("Session {id} 事件一页"),
        data: serde_json::json!({
            "session": id,
            "items": events,
            "next_cursor": next_cursor,
            "has_more": page.has_more,
        }),
    })
}

pub(super) fn lane_events_response(
    state: &DaemonState,
    lane_id: &str,
    after: Option<u64>,
    limit: usize,
) -> anyhow::Result<DaemonResponse> {
    let limit = page_limit(limit)?;
    let (events, has_more) = state
        .orchestrator
        .store()
        .lane_message_page(lane_id, after, limit)?;
    let next_cursor = events.last().map(|event| event.sequence).or(after);
    let items = events
        .into_iter()
        .map(|event| {
            serde_json::json!({
                "seq": event.sequence,
                "recorded_at": event.recorded_at.to_rfc3339(),
                "role": event.role,
                "content_chars": event.content.chars().count(),
                "content_preview": preview(&event.content, EVENT_PREVIEW_CHARS),
                "tool_call_count": event.tool_call_count,
            })
        })
        .collect::<Vec<_>>();
    Ok(DaemonResponse {
        ok: true,
        message: format!("Lane {lane_id} 时间线一页"),
        data: serde_json::json!({
            "lane_id": lane_id,
            "items": items,
            "next_cursor": next_cursor,
            "has_more": has_more,
        }),
    })
}

pub(super) fn lane_page_response(
    state: &DaemonState,
    cursor: Option<&str>,
    limit: usize,
) -> anyhow::Result<DaemonResponse> {
    let limit = page_limit(limit)?;
    let cursor = decode_cursor(cursor)?;
    let mut lanes = state.orchestrator.store().list_lanes_page(
        cursor
            .as_ref()
            .map(|cursor| (cursor.timestamp, cursor.id.clone())),
        limit + 1,
    )?;
    let has_more = lanes.len() > limit;
    lanes.truncate(limit);
    let next_cursor = lanes
        .last()
        .map(|lane| encode_cursor(lane.updated_at, &lane.id));
    let items = lanes
        .into_iter()
        .map(|lane| {
            serde_json::json!({
                "id": lane.id,
                "objective": preview(&lane.objective, SUMMARY_PREVIEW_CHARS),
                "summary": lane.summary.map(|summary| preview(&summary, SUMMARY_PREVIEW_CHARS)),
                "updated_at": lane.updated_at.to_rfc3339(),
                "latest_work_status": lane.latest_work_status.map(|status| status.as_str()),
            })
        })
        .collect::<Vec<_>>();
    Ok(DaemonResponse {
        ok: true,
        message: format!("Lane 一页 · {} 条", items.len()),
        data: serde_json::json!({
            "items": items,
            "next_cursor": next_cursor,
            "has_more": has_more,
        }),
    })
}

pub(super) fn work_item_page_response(
    state: &DaemonState,
    lane_id: &str,
    cursor: Option<&str>,
    limit: usize,
) -> anyhow::Result<DaemonResponse> {
    let limit = page_limit(limit)?;
    let cursor = decode_cursor(cursor)?;
    let mut items = state.orchestrator.store().lane_work_items_page(
        lane_id,
        cursor
            .as_ref()
            .map(|cursor| (cursor.timestamp, cursor.id.clone())),
        limit + 1,
    )?;
    let has_more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = items
        .last()
        .map(|item| encode_cursor(item.created_at, &item.id));
    let items = items
        .into_iter()
        .map(|item| {
            let answer = item
                .result
                .as_ref()
                .and_then(|result| result["answer"].as_str())
                .map(|answer| preview(answer, EVENT_PREVIEW_CHARS));
            serde_json::json!({
                "id": item.id,
                "lane_id": item.lane_id,
                "kind": item.kind,
                "status": item.status.as_str(),
                "blocked_reason": item.blocked_reason.map(|reason| preview(&reason, EVENT_PREVIEW_CHARS)),
                "attempt": item.attempt,
                "version": item.version,
                "created_at": item.created_at.to_rfc3339(),
                "updated_at": item.updated_at.to_rfc3339(),
                "input_chars": item.input.to_string().chars().count(),
                "result_preview": answer,
            })
        })
        .collect::<Vec<_>>();
    Ok(DaemonResponse {
        ok: true,
        message: format!("Lane {lane_id} 工作单一页"),
        data: serde_json::json!({
            "lane_id": lane_id,
            "items": items,
            "next_cursor": next_cursor,
            "has_more": has_more,
        }),
    })
}

pub(super) fn evidence_page_response(
    state: &DaemonState,
    work_item_id: &str,
    cursor: Option<&str>,
    limit: usize,
) -> anyhow::Result<DaemonResponse> {
    let limit = page_limit(limit)?;
    let cursor = decode_cursor(cursor)?;
    let mut records = state.orchestrator.store().evidence_for_work_item_page(
        work_item_id,
        cursor
            .as_ref()
            .map(|cursor| (cursor.timestamp, cursor.id.clone())),
        limit + 1,
    )?;
    let has_more = records.len() > limit;
    records.truncate(limit);
    let next_cursor = records
        .last()
        .map(|record| encode_cursor(record.created_at, &record.id));
    let items = records
        .into_iter()
        .map(|record| {
            serde_json::json!({
                "id": record.id,
                "work_item_id": record.work_item_id,
                "kind": record.kind,
                "artifact_location": record.artifact_location,
                "content_hash": record.content_hash,
                "description": preview(&record.description, SUMMARY_PREVIEW_CHARS),
                "has_structured_payload": record.payload_json.is_some(),
                "created_at": record.created_at.to_rfc3339(),
            })
        })
        .collect::<Vec<_>>();
    Ok(DaemonResponse {
        ok: true,
        message: format!("工作单 {work_item_id} Evidence 一页"),
        data: serde_json::json!({
            "work_item_id": work_item_id,
            "items": items,
            "next_cursor": next_cursor,
            "has_more": has_more,
        }),
    })
}

pub(super) fn log_summary_response(state: &DaemonState) -> anyhow::Result<DaemonResponse> {
    let sessions = state.session.path().parent().context("Session 缺少目录")?;
    let root = sessions.parent().context("Session 缺少数据根目录")?;
    let directory = root.join("logs");
    let mut logs = Vec::new();
    if directory.is_dir() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("agent.log") {
                continue;
            }
            let metadata = entry.metadata()?;
            let modified = metadata
                .modified()
                .ok()
                .map(|time| DateTime::<Utc>::from(time).to_rfc3339());
            logs.push(serde_json::json!({
                "name": name,
                "size_bytes": metadata.len(),
                "modified_at": modified,
            }));
        }
    }
    logs.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    let total = logs.len();
    logs.truncate(MAX_LOG_FILES);
    Ok(DaemonResponse {
        ok: true,
        message: "日志文件元数据摘要；不包含日志正文".to_owned(),
        data: serde_json::json!({
            "items": logs,
            "total_files": total,
            "truncated": total > MAX_LOG_FILES,
            "includes_content": false,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_cursor_round_trip_and_rejects_invalid_values() -> anyhow::Result<()> {
        let timestamp = DateTime::parse_from_rfc3339("2026-12-15T10:34:10.123456789+00:00")?
            .with_timezone(&Utc);
        let encoded = encode_cursor(timestamp, "lane-1");
        let decoded = decode_cursor(Some(&encoded))?.expect("合法游标");
        assert_eq!(decoded.timestamp, timestamp);
        assert_eq!(decoded.id, "lane-1");
        assert!(decode_cursor(Some("not-a-cursor")).is_err());
        assert!(decode_cursor(Some("1:")).is_err());
        Ok(())
    }
}
