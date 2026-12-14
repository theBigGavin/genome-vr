//! 请求账本持久化与聚合；实现细节不进入模型提示词。

use super::*;
use crate::{
    efficiency::{EfficiencyFilter, EfficiencySummary},
    model::{ExecutionReport, ExecutionStage},
};

const LEDGER_RETENTION: usize = 10_000;

pub(super) fn record_request_ledger(
    store: &WorkStore,
    connection: &Connection,
    report: &ExecutionReport,
    report_id: i64,
    created_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    let session_id = store
        .path
        .parent()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().to_string());
    let execution_id = report
        .execution_id
        .clone()
        .unwrap_or_else(|| format!("report-{report_id}"));
    let role = if report.role.is_empty() {
        if report.lane_id.is_some() {
            "lane"
        } else {
            "main"
        }
    } else {
        &report.role
    };
    let plan_id = report
        .work_item_id
        .as_deref()
        .map(|id| {
            connection
                .query_row(
                    "SELECT json_extract(input_json, '$.plan_id') FROM work_items WHERE id = ?1",
                    [id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()
        })
        .transpose()?
        .flatten();

    for record in &report.model_requests {
        let measurement = record.measurement.as_ref();
        let usage = record.usage.as_ref();
        let model = if !report.model.is_empty() {
            report.model.clone()
        } else if let Some(measurement) = measurement {
            measurement.model.clone()
        } else {
            "unknown".to_owned()
        };
        let stage = record
            .stage
            .as_ref()
            .map(stage_name)
            .unwrap_or("unknown")
            .to_owned();
        connection.execute(
            "INSERT INTO model_request_ledger (
                report_id, execution_id, request_index, created_at,
                session_id, plan_id, lane_id, work_item_id, role, stage, model, profile,
                succeeded, attempts, elapsed_ms,
                prompt_tokens, completion_tokens, total_tokens, cached_input_tokens,
                message_chars, history_chars, tool_schema_chars, prefix_hash, error_kind
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24
            )",
            params![
                report_id,
                execution_id,
                record.index as u64,
                created_at.to_rfc3339(),
                session_id,
                plan_id,
                report.lane_id,
                report.work_item_id,
                role,
                stage,
                model,
                measurement.map_or("default", |item| {
                    if item.profile.is_empty() {
                        "default"
                    } else {
                        item.profile.as_str()
                    }
                }),
                record.error_kind.is_none(),
                record.attempts.max(1) as u64,
                record.elapsed_ms,
                usage.map(|usage| usage.prompt_tokens),
                usage.map(|usage| usage.completion_tokens),
                usage.map(|usage| usage.total_tokens),
                usage.and_then(|usage| usage.cached_input_tokens),
                measurement.map_or(0, |item| item.message_chars),
                measurement.map_or(0, |item| item.history_chars),
                measurement.map_or(0, |item| item.tool_schema_chars),
                measurement.map_or("", |item| item.prefix_hash.as_str()),
                record.error_kind,
            ],
        )?;
    }
    connection.execute(
        "DELETE FROM model_request_ledger
         WHERE id NOT IN (
             SELECT id FROM model_request_ledger ORDER BY id DESC LIMIT ?1
         )",
        [LEDGER_RETENTION],
    )?;
    Ok(())
}

fn stage_name(stage: &ExecutionStage) -> &'static str {
    match stage {
        ExecutionStage::Routing => "routing",
        ExecutionStage::Confirming => "confirming",
        ExecutionStage::Discussing => "discussing",
        ExecutionStage::Responding => "responding",
        ExecutionStage::Planning => "planning",
        ExecutionStage::Working => "working",
        ExecutionStage::Verifying => "verifying",
        ExecutionStage::Model => "model",
        ExecutionStage::WaitingConfirmation => "waiting_confirmation",
    }
}

impl WorkStore {
    pub fn efficiency_summary(
        &self,
        filter: &EfficiencyFilter,
    ) -> anyhow::Result<EfficiencySummary> {
        let mut summary = self
            .connection
            .query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN attempts > 1 THEN attempts - 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN error_kind IS NOT NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(total_tokens), 0),
                    COALESCE(SUM(elapsed_ms), 0),
                    COUNT(cached_input_tokens),
                    COALESCE(SUM(CASE WHEN cached_input_tokens IS NOT NULL THEN prompt_tokens ELSE 0 END), 0),
                    COALESCE(SUM(cached_input_tokens), 0),
                    COALESCE(SUM(CASE WHEN cached_input_tokens IS NOT NULL
                        THEN MAX(prompt_tokens - cached_input_tokens, 0) ELSE 0 END), 0)
                 FROM model_request_ledger
                 WHERE (?1 IS NULL OR session_id = ?1)
                   AND (?2 IS NULL OR plan_id = ?2)
                   AND (?3 IS NULL OR lane_id = ?3)
                   AND (?4 IS NULL OR work_item_id = ?4)",
                params![
                    filter.session_id,
                    filter.plan_id,
                    filter.lane_id,
                    filter.work_item_id
                ],
                |row| {
                    Ok(EfficiencySummary {
                        requests: row.get(0)?,
                        retries: row.get(1)?,
                        failed_requests: row.get(2)?,
                        prompt_tokens: row.get(3)?,
                        completion_tokens: row.get(4)?,
                        total_tokens: row.get(5)?,
                        elapsed_ms: row.get(6)?,
                        cache_observed_requests: row.get(7)?,
                        cache_observed_prompt_tokens: row.get(8)?,
                        cached_input_tokens: row.get(9)?,
                        uncached_input_tokens: row.get(10)?,
                        accepted_work_items: 0,
                    })
                },
            )?;
        let current_session = self
            .path
            .parent()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string());
        if filter.session_id.is_some() && filter.session_id != current_session {
            return Ok(summary);
        }
        summary.accepted_work_items = self.connection.query_row(
            "SELECT COUNT(*) FROM work_items
             WHERE status = 'succeeded'
               AND (?1 IS NULL OR json_extract(input_json, '$.plan_id') = ?1)
               AND (?2 IS NULL OR lane_id = ?2)
               AND (?3 IS NULL OR id = ?3)",
            params![filter.plan_id, filter.lane_id, filter.work_item_id],
            |row| row.get(0),
        )?;
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelRequestRecord, RequestMeasurement, TokenUsage};

    #[test]
    fn request_ledger_is_linked_and_aggregated_without_fake_cache() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("真实工作")?;
        let work = store.create_work_item(
            &lane.id,
            "vertical_slice",
            serde_json::json!({"plan_id": "plan-1"}),
        )?;
        let report = ExecutionReport {
            model_requests: vec![ModelRequestRecord {
                index: 1,
                elapsed_ms: 42,
                usage: Some(TokenUsage {
                    prompt_tokens: 100,
                    completion_tokens: 20,
                    total_tokens: 120,
                    cached_input_tokens: Some(64),
                }),
                attempts: 2,
                measurement: Some(RequestMeasurement {
                    model: "test-model".to_owned(),
                    message_chars: 100,
                    history_chars: 80,
                    tool_schema_chars: 20,
                    prefix_hash: "hash".to_owned(),
                    profile: "default".to_owned(),
                }),
                ..Default::default()
            }],
            execution_id: Some("execution-1".to_owned()),
            work_item_id: Some(work.id.clone()),
            role: "worker".to_owned(),
            model: "test-model".to_owned(),
            ..Default::default()
        };
        store.save_execution_report(&report)?;
        let summary = store.efficiency_summary(&EfficiencyFilter {
            plan_id: Some("plan-1".to_owned()),
            ..Default::default()
        })?;
        assert_eq!(summary.requests, 1);
        assert_eq!(summary.retries, 1);
        assert_eq!(summary.cached_input_tokens, 64);
        assert_eq!(summary.uncached_input_tokens, 36);
        assert_eq!(summary.accepted_work_items, 0);
        let missing = store.efficiency_summary(&EfficiencyFilter {
            work_item_id: Some("missing".to_owned()),
            ..Default::default()
        })?;
        assert_eq!(missing.requests, 0);
        Ok(())
    }

    #[test]
    fn ledger_failure_rolls_back_the_execution_report() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        store.connection.execute(
            "CREATE TRIGGER reject_ledger BEFORE INSERT ON model_request_ledger
             BEGIN SELECT RAISE(ABORT, 'reject'); END",
            [],
        )?;
        let report = ExecutionReport {
            model_requests: vec![ModelRequestRecord::default()],
            ..Default::default()
        };
        assert!(store.save_execution_report(&report).is_err());
        assert_eq!(store.execution_report_count()?, 0);
        Ok(())
    }
}
