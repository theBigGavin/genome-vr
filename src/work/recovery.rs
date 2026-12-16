//! 启动时的中断恢复与原提案重开。

use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub failed_work_items: usize,
    pub cancelled_work_items: usize,
    pub reopened_proposals: usize,
    pub expired_proposals: usize,
    pub interrupted_commands: usize,
}

impl WorkStore {
    pub fn recover_interrupted_work(
        &mut self,
        now: DateTime<Utc>,
    ) -> anyhow::Result<RecoveryReport> {
        let mut report = RecoveryReport::default();
        let transaction = self.transaction_with_immediate()?;
        let timestamp = now.to_rfc3339();
        transaction.execute(
            "DELETE FROM lane_execution_leases
             WHERE julianday(expires_at) <= julianday(?1)",
            [&timestamp],
        )?;
        report.failed_work_items = transaction.execute(
            "UPDATE work_items
             SET status = 'failed', result_json = ?2, assigned_worker = NULL,
                 lease_expires_at = NULL, version = version + 1, updated_at = ?3
             WHERE status IN ('ready', 'running')
               AND NOT EXISTS (
                   SELECT 1 FROM lane_execution_leases l
                   WHERE l.lane_id = work_items.lane_id
                     AND julianday(l.expires_at) > julianday(?3)
               )",
            params![
                timestamp,
                serde_json::json!({
                    "error": "进程在任务完成前中断，已保留现场供恢复",
                    "recoverable": true
                })
                .to_string(),
                timestamp
            ],
        )?;
        report.cancelled_work_items = transaction.execute(
            "UPDATE work_items
             SET status = 'cancelled', result_json = ?2,
                 version = version + 1, updated_at = ?3
             WHERE status = 'pending'
               AND NOT EXISTS (
                   SELECT 1 FROM lane_execution_leases l
                   WHERE l.lane_id = work_items.lane_id
                     AND julianday(l.expires_at) > julianday(?3)
               )",
            params![
                timestamp,
                serde_json::json!({"error": "进程在工作单就绪前中断"}).to_string(),
                timestamp
            ],
        )?;
        report.interrupted_commands = transaction.execute(
            "UPDATE remote_commands
             SET status = 'failed', message = ?1, updated_at = ?2
             WHERE status = 'running'",
            params!["进程在远程命令完成前中断；保留记录但不自动重放", timestamp],
        )?;

        let accepted = {
            let mut statement = transaction.prepare(
                "SELECT p.id, p.discussion_id, d.topic, p.action, p.target_lane_id
                 FROM proposals p
                 JOIN discussions d ON d.id = p.discussion_id
                 WHERE p.status = 'accepted' AND d.status != 'archived'",
            )?;
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (proposal_id, discussion_id, topic, action, target_lane_id) in accepted {
            // 垂直切片 Lane 的 objective 带有切片标题，不能靠讨论主题反查。
            // plan_id 就是原提案 ID，是重启后恢复原 DAG 的稳定关联。
            let vertical_lane = transaction
                .query_row(
                    "SELECT lane_id FROM work_items
                     WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                     ORDER BY CASE status
                         WHEN 'failed' THEN 0 WHEN 'cancelled' THEN 1
                         WHEN 'ready' THEN 2 WHEN 'pending' THEN 3 ELSE 4 END,
                         updated_at DESC LIMIT 1",
                    [&proposal_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let matching_lanes = {
                let mut statement =
                    transaction.prepare("SELECT id FROM lanes WHERE objective = ?1")?;
                statement
                    .query_map([&topic], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            if vertical_lane.is_none() && matching_lanes.len() > 1 {
                transaction.execute(
                    "UPDATE proposals SET status = 'expired', expires_at = ?2 WHERE id = ?1",
                    params![proposal_id, timestamp],
                )?;
                report.expired_proposals += 1;
                continue;
            }
            let target = vertical_lane
                .or_else(|| matching_lanes.first().cloned())
                .or(target_lane_id);
            let latest_status = if let Some(lane_id) = &target {
                transaction
                    .query_row(
                        "SELECT status FROM work_items WHERE lane_id = ?1
                     ORDER BY updated_at DESC LIMIT 1",
                        [lane_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
            } else {
                None
            };
            if matches!(latest_status.as_deref(), Some("succeeded" | "running")) {
                continue;
            }
            let next_action = if target.is_some() {
                "continue_lane"
            } else {
                action.as_str()
            };
            let expires = now + chrono::Duration::minutes(10);
            transaction.execute(
                "UPDATE proposals
                 SET status = 'pending', action = ?2, target_lane_id = ?3, expires_at = ?4
                 WHERE id = ?1",
                params![proposal_id, next_action, target, expires.to_rfc3339()],
            )?;
            transaction.execute(
                "UPDATE discussions SET status = 'awaiting_confirmation', updated_at = ?2 WHERE id = ?1",
                params![discussion_id, timestamp],
            )?;
            report.reopened_proposals += 1;
        }
        transaction.commit()?;
        Ok(report)
    }
}
