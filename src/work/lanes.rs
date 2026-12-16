//! Lane 历史、派生摘要与执行租约。

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneStatus {
    Active,
    Paused,
    Completed,
}

impl LaneStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LaneInfo {
    pub id: String,
    pub objective: String,
    pub summary: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub latest_work_status: Option<WorkStatus>,
}

#[derive(Clone, Debug)]
pub struct LaneMessageEvent {
    pub sequence: u64,
    pub recorded_at: DateTime<Utc>,
    pub role: String,
    pub content: String,
    pub tool_call_count: usize,
}

/// 派生摘要的来源信息；原始 Lane 消息才是权威历史。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivedSummaryStatus {
    pub lane_id: String,
    pub covered_messages: usize,
    pub source_hash: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct LaneRecord {
    pub id: String,
    pub objective: String,
    pub status: LaneStatus,
    pub summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub version: u64,
}

pub struct LaneLease {
    lane_id: String,
    owner: String,
    path: PathBuf,
    lease: Duration,
    active: Arc<AtomicBool>,
    heartbeat: Option<JoinHandle<()>>,
}

impl LaneLease {
    fn start_heartbeat(&mut self) -> anyhow::Result<()> {
        let lane_id = self.lane_id.clone();
        let owner = self.owner.clone();
        let path = self.path.clone();
        let lease = self.lease;
        let active = Arc::clone(&self.active);
        let interval = Duration::from_millis((lease.as_millis() / 3).clamp(50, 30_000) as u64);
        let handle = std::thread::Builder::new()
            .name(format!("lane-lease-{}", self.lane_id))
            .spawn(move || {
                while active.load(Ordering::SeqCst) {
                    std::thread::park_timeout(interval);
                    if !active.load(Ordering::SeqCst) {
                        break;
                    }
                    let renewed = (|| -> anyhow::Result<bool> {
                        let connection = Connection::open(&path)?;
                        let expires = Utc::now() + lease;
                        let changed = connection.execute(
                            "UPDATE lane_execution_leases SET expires_at = ?3
                             WHERE lane_id = ?1 AND owner = ?2",
                            params![lane_id, owner, expires.to_rfc3339()],
                        )?;
                        Ok(changed == 1)
                    })();
                    match renewed {
                        Ok(true) => {}
                        Ok(false) => {
                            active.store(false, Ordering::SeqCst);
                            break;
                        }
                        Err(error) => {
                            tracing::warn!(error = %format!("{error:#}"), "Lane 租约续期失败");
                            active.store(false, Ordering::SeqCst);
                            break;
                        }
                    }
                }
            })?;
        self.heartbeat = Some(handle);
        Ok(())
    }

    fn release(&mut self) {
        self.active.store(false, Ordering::SeqCst);
        if let Some(handle) = self.heartbeat.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
        match Connection::open(&self.path).and_then(|connection| {
            connection.execute(
                "DELETE FROM lane_execution_leases WHERE lane_id = ?1 AND owner = ?2",
                params![self.lane_id, self.owner],
            )
        }) {
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(lane_id = %self.lane_id, error = %error, "Lane 租约释放失败");
            }
        }
    }
}

impl Drop for LaneLease {
    fn drop(&mut self) {
        self.release();
    }
}

fn hash_lane_messages(messages: &[Message]) -> anyhow::Result<String> {
    let mut hasher = Sha256::new();

    for message in messages {
        // 分隔符避免两条消息的拼接边界产生歧义。
        hasher.update(serde_json::to_vec(message)?);
        hasher.update([0xff]);
    }

    Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
}

pub(super) fn insert_lane(connection: &Connection, objective: &str) -> anyhow::Result<LaneRecord> {
    let now = Utc::now();
    let lane = LaneRecord {
        id: Uuid::new_v4().to_string(),
        objective: objective.to_owned(),
        status: LaneStatus::Active,
        summary: None,
        created_at: now,
        updated_at: now,
        version: 1,
    };
    connection.execute(
        "INSERT INTO lanes
         (id, objective, status, summary, created_at, updated_at, version)
         VALUES (?1, ?2, ?3, NULL, ?4, ?4, 1)",
        params![
            lane.id,
            lane.objective,
            lane.status.as_str(),
            now.to_rfc3339()
        ],
    )?;
    Ok(lane)
}

impl WorkStore {
    pub fn create_lane(&self, objective: &str) -> anyhow::Result<LaneRecord> {
        insert_lane(&self.connection, objective)
    }

    pub fn acquire_lane_lease(
        &mut self,
        lane_id: &str,
        lease: Duration,
    ) -> anyhow::Result<LaneLease> {
        self.acquire_lane_lease_with_heartbeat(lane_id, lease, true)
    }

    pub(super) fn acquire_lane_lease_with_heartbeat(
        &mut self,
        lane_id: &str,
        lease: Duration,
        heartbeat: bool,
    ) -> anyhow::Result<LaneLease> {
        let lease = lease.max(Duration::from_millis(100));
        let owner = Uuid::new_v4().to_string();
        let now = Utc::now();
        let expires = now + lease;
        let transaction = self.transaction_with_immediate()?;
        let existing = transaction
            .query_row(
                "SELECT expires_at FROM lane_execution_leases WHERE lane_id = ?1",
                [lane_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            let existing = DateTime::parse_from_rfc3339(&existing)?.with_timezone(&Utc);
            if existing > now {
                bail!("Lane 正在其他进程执行：{lane_id}");
            }
            transaction.execute(
                "DELETE FROM lane_execution_leases WHERE lane_id = ?1",
                [lane_id],
            )?;
        }
        transaction.execute(
            "INSERT INTO lane_execution_leases (lane_id, owner, expires_at)
             VALUES (?1, ?2, ?3)",
            params![lane_id, owner, expires.to_rfc3339()],
        )?;
        transaction.commit()?;
        let mut guard = LaneLease {
            lane_id: lane_id.to_owned(),
            owner,
            path: self.path.clone(),
            lease,
            active: Arc::new(AtomicBool::new(true)),
            heartbeat: None,
        };
        if heartbeat {
            guard.start_heartbeat()?;
        }
        Ok(guard)
    }

    /// 主 Agent 路由所需的轻量 Lane 索引，不加载完整消息。
    pub fn list_lanes(&self) -> anyhow::Result<Vec<LaneInfo>> {
        let mut statement = self.connection.prepare(
            "SELECT l.id, l.objective, l.summary, l.updated_at,
                    (SELECT w.status FROM work_items w
                     WHERE w.lane_id = l.id ORDER BY w.updated_at DESC LIMIT 1)
             FROM lanes l ORDER BY l.updated_at DESC",
        )?;

        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let lanes = rows
            .into_iter()
            .map(|(id, objective, summary, updated_at, status)| {
                Ok(LaneInfo {
                    id,
                    objective,
                    summary,
                    updated_at: DateTime::parse_from_rfc3339(&updated_at)?.with_timezone(&Utc),
                    latest_work_status: status
                        .map(|value| WorkStatus::from_str(&value))
                        .transpose()?,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        Ok(lanes)
    }

    /// 供只读访问层使用的 keyset 分页，按更新时间倒序并以 ID 消除同时间戳歧义。
    pub fn list_lanes_page(
        &self,
        after: Option<(DateTime<Utc>, String)>,
        limit: usize,
    ) -> anyhow::Result<Vec<LaneInfo>> {
        let has_cursor = after.is_some();
        let (updated_at, id) = after
            .map(|(updated_at, id)| (updated_at.to_rfc3339(), id))
            .unwrap_or_default();
        let limit = i64::try_from(limit).context("Lane 分页大小超出范围")?;
        let mut statement = self.connection.prepare(
            "SELECT l.id, l.objective, l.summary, l.updated_at,
                    (SELECT w.status FROM work_items w
                     WHERE w.lane_id = l.id ORDER BY w.updated_at DESC LIMIT 1)
             FROM lanes l
             WHERE (?1 = 0 OR l.updated_at < ?2 OR (l.updated_at = ?2 AND l.id < ?3))
             ORDER BY l.updated_at DESC, l.id DESC LIMIT ?4",
        )?;
        let rows = statement
            .query_map(params![has_cursor as i64, updated_at, id, limit], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, objective, summary, updated_at, status)| {
                Ok(LaneInfo {
                    id,
                    objective,
                    summary,
                    updated_at: DateTime::parse_from_rfc3339(&updated_at)?.with_timezone(&Utc),
                    latest_work_status: status
                        .map(|value| WorkStatus::from_str(&value))
                        .transpose()?,
                })
            })
            .collect()
    }

    pub fn lane_work_items_page(
        &self,
        lane_id: &str,
        after: Option<(DateTime<Utc>, String)>,
        limit: usize,
    ) -> anyhow::Result<Vec<WorkItem>> {
        let has_cursor = after.is_some();
        let (created_at, id) = after
            .map(|(created_at, id)| (created_at.to_rfc3339(), id))
            .unwrap_or_default();
        let limit = i64::try_from(limit).context("工作单分页大小超出范围")?;
        let mut statement = self.connection.prepare(
            "SELECT id, lane_id, kind, status, input_json, result_json, blocked_reason,
                    assigned_worker, lease_expires_at, attempt, version, created_at, updated_at
             FROM work_items
             WHERE lane_id = ?1
               AND (?2 = 0 OR created_at > ?3 OR (created_at = ?3 AND id > ?4))
             ORDER BY created_at, id LIMIT ?5",
        )?;
        let items = statement
            .query_map(
                params![lane_id, has_cursor as i64, created_at, id, limit],
                row_to_work_item,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    }

    pub fn append_lane_message(&self, lane_id: &str, message: &Message) -> anyhow::Result<()> {
        self.connection.execute(
            "INSERT INTO lane_messages (lane_id, message_json, created_at)
             VALUES (?1, ?2, ?3)",
            params![
                lane_id,
                serde_json::to_string(message)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn lane_messages(&self, lane_id: &str) -> anyhow::Result<Vec<Message>> {
        let mut statement = self.connection.prepare(
            "SELECT message_json FROM lane_messages WHERE lane_id = ?1 ORDER BY sequence",
        )?;

        let messages = statement
            .query_map([lane_id], |row| row.get::<_, String>(0))?
            .map(|row| {
                let text = row?;
                serde_json::from_str(&text).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(messages)
    }

    /// 按权威 sequence 续读 Lane 消息；返回原始内容，由访问层负责有界摘要。
    pub fn lane_message_page(
        &self,
        lane_id: &str,
        after: Option<u64>,
        limit: usize,
    ) -> anyhow::Result<(Vec<LaneMessageEvent>, bool)> {
        let after = after.unwrap_or(0);
        let mut statement = self.connection.prepare(
            "SELECT sequence, message_json, created_at FROM lane_messages
             WHERE lane_id = ?1 AND sequence > ?2
             ORDER BY sequence LIMIT ?3",
        )?;
        let mut events = statement
            .query_map(params![lane_id, after as i64, limit as i64 + 1], |row| {
                let sequence = row.get::<_, i64>(0)? as u64;
                let text = row.get::<_, String>(1)?;
                let recorded = row.get::<_, String>(2)?;
                let message: Message = serde_json::from_str(&text).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;
                let recorded_at = DateTime::parse_from_rfc3339(&recorded)
                    .map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            error.into(),
                        )
                    })?
                    .with_timezone(&Utc);
                Ok(LaneMessageEvent {
                    sequence,
                    recorded_at,
                    role: message.role,
                    content: message.content.unwrap_or_default(),
                    tool_call_count: message.tool_calls.as_deref().unwrap_or_default().len(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = events.len() > limit;
        events.truncate(limit);
        Ok((events, has_more))
    }

    /// 删除指定序号之后的消息，用于失败轮次回滚。
    pub fn truncate_lane_messages(
        &self,
        lane_id: &str,
        persisted_len: usize,
    ) -> anyhow::Result<()> {
        self.connection.execute(
            "DELETE FROM lane_messages
             WHERE lane_id = ?1 AND sequence IN (
                 SELECT sequence FROM lane_messages
                 WHERE lane_id = ?1 ORDER BY sequence LIMIT -1 OFFSET ?2
             )",
            params![lane_id, persisted_len],
        )?;
        Ok(())
    }

    /// 更新派生摘要，同时记录它对应的权威原始历史版本。
    pub fn update_lane_summary(&mut self, lane_id: &str, summary: &str) -> anyhow::Result<()> {
        let messages = self.lane_messages(lane_id)?;
        let covered_messages = messages.len();
        let source_hash = hash_lane_messages(&messages)?;
        let now = Utc::now().to_rfc3339();
        let transaction = self.transaction_with_immediate()?;

        transaction.execute(
            "UPDATE lanes SET summary = ?2, version = version + 1, updated_at = ?3 WHERE id = ?1",
            params![lane_id, summary, now],
        )?;
        transaction.execute(
            "INSERT INTO derived_lane_summaries
             (lane_id, covered_messages, source_hash, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(lane_id) DO UPDATE SET
                 covered_messages = excluded.covered_messages,
                 source_hash = excluded.source_hash,
                 created_at = excluded.created_at",
            params![lane_id, covered_messages, source_hash, now],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn derived_summary_status(
        &self,
        lane_id: &str,
    ) -> anyhow::Result<Option<DerivedSummaryStatus>> {
        self.connection
            .query_row(
                "SELECT lane_id, covered_messages, source_hash, created_at
                 FROM derived_lane_summaries WHERE lane_id = ?1",
                [lane_id],
                |row| {
                    let created_at = row.get::<_, String>(3)?;
                    Ok(DerivedSummaryStatus {
                        lane_id: row.get(0)?,
                        covered_messages: row.get(1)?,
                        source_hash: row.get(2)?,
                        created_at: DateTime::parse_from_rfc3339(&created_at)
                            .map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    3,
                                    rusqlite::types::Type::Text,
                                    Box::new(error),
                                )
                            })?
                            .with_timezone(&Utc),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// 删除派生缓存，不删除任何原始 Lane 消息。
    pub fn delete_derived_lane_summary(&mut self, lane_id: &str) -> anyhow::Result<()> {
        let transaction = self.transaction_with_immediate()?;
        transaction.execute(
            "UPDATE lanes SET summary = NULL, version = version + 1 WHERE id = ?1",
            [lane_id],
        )?;
        transaction.execute(
            "DELETE FROM derived_lane_summaries WHERE lane_id = ?1",
            [lane_id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// 从权威原始消息重建当前确定性摘要；无需调用模型。
    pub fn rebuild_lane_summary(&mut self, lane_id: &str) -> anyhow::Result<String> {
        let messages = self.lane_messages(lane_id)?;
        let summary = messages
            .iter()
            .rev()
            .find_map(|message| {
                message
                    .content
                    .as_deref()
                    .filter(|content| !content.trim().is_empty())
            })
            .context("没有可用于重建摘要的文本消息")?
            .chars()
            .take(500)
            .collect::<String>();

        self.update_lane_summary(lane_id, &summary)?;
        Ok(summary)
    }

    /// 返回可供路由使用的 Lane 索引，过期摘要先重建，失败则降级为空。
    pub fn ensure_fresh_lane_summaries(&mut self) -> anyhow::Result<Vec<LaneInfo>> {
        let mut lanes = self.list_lanes()?;

        for lane in &mut lanes {
            if lane.summary.is_none() {
                continue;
            }

            let messages = self.lane_messages(&lane.id)?;
            let source_hash = hash_lane_messages(&messages)?;
            let fresh = self
                .derived_summary_status(&lane.id)?
                .is_some_and(|status| {
                    status.covered_messages == messages.len() && status.source_hash == source_hash
                });

            if fresh {
                continue;
            }

            debug!(lane_id = %lane.id, "Lane 摘要来源已变化，需要重建");

            match self.rebuild_lane_summary(&lane.id) {
                Ok(summary) => lane.summary = Some(summary),
                Err(error) => {
                    // 路由仍可使用 objective，但不能把旧摘要当作当前事实。
                    tracing::warn!(
                        lane_id = %lane.id,
                        error = %format!("{error:#}"),
                        "Lane 摘要重建失败，路由将不使用该摘要"
                    );
                    self.delete_derived_lane_summary(&lane.id)?;
                    lane.summary = None;
                }
            }
        }

        Ok(lanes)
    }

    pub fn lane_work_items(&self, lane_id: &str) -> anyhow::Result<Vec<WorkItem>> {
        let mut statement = self.connection.prepare(
            "SELECT id, lane_id, kind, status, input_json, result_json, blocked_reason,
                    assigned_worker, lease_expires_at, attempt, version, created_at, updated_at
             FROM work_items WHERE lane_id = ?1 ORDER BY created_at",
        )?;

        let items = statement
            .query_map([lane_id], row_to_work_item)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_message_events_resume_by_sequence() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("时间线分页")?;
        for text in ["第一", "第二", "第三"] {
            store.append_lane_message(&lane.id, &Message::text("user", text))?;
        }
        let (first, more) = store.lane_message_page(&lane.id, None, 2)?;
        assert!(more);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].content, "第一");
        let cursor = first.last().map(|event| event.sequence);
        let (second, more) = store.lane_message_page(&lane.id, cursor, 2)?;
        assert!(!more);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].content, "第三");
        assert!(second[0].sequence > cursor.unwrap());
        Ok(())
    }
}
