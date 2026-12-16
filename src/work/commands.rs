//! 远程定向命令的持久化幂等记录；不包含审批或自动重放逻辑。

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteCommand {
    pub id: String,
    pub session: String,
    pub objective: String,
    pub objective_hash: String,
    pub status: String,
    pub message: String,
    pub lane_id: Option<String>,
    pub proposal_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RemoteCommand {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let created_at = row
            .get::<_, String>(8)?
            .parse::<DateTime<Utc>>()
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    8,
                    rusqlite::types::Type::Text,
                    error.into(),
                )
            })?;
        let updated_at = row
            .get::<_, String>(9)?
            .parse::<DateTime<Utc>>()
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    9,
                    rusqlite::types::Type::Text,
                    error.into(),
                )
            })?;
        Ok(Self {
            id: row.get(0)?,
            session: row.get(1)?,
            objective: row.get(2)?,
            objective_hash: row.get(3)?,
            status: row.get(4)?,
            message: row.get(5)?,
            lane_id: row.get(6)?,
            proposal_id: row.get(7)?,
            created_at,
            updated_at,
        })
    }

    const COLUMNS: &'static str = "id, session, objective, objective_hash, status, message, lane_id, proposal_id, created_at, updated_at";
}

impl WorkStore {
    pub fn remote_command(&self, id: &str) -> anyhow::Result<Option<RemoteCommand>> {
        let sql = format!(
            "SELECT {} FROM remote_commands WHERE id = ?1",
            RemoteCommand::COLUMNS
        );
        Ok(self
            .connection
            .query_row(&sql, [id], RemoteCommand::from_row)
            .optional()?)
    }

    pub fn begin_remote_command(
        &mut self,
        id: &str,
        session: &str,
        objective: &str,
    ) -> anyhow::Result<(RemoteCommand, bool)> {
        let now = Utc::now();
        let objective_hash = format!(
            "sha256:{}",
            hex::encode(Sha256::digest(objective.as_bytes()))
        );
        let transaction = self.transaction_with_immediate()?;
        let inserted = transaction.execute(
            "INSERT INTO remote_commands (
                id, session, objective, objective_hash, status, message,
                lane_id, proposal_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, 'running', ?5, NULL, NULL, ?6, ?6)
             ON CONFLICT(id) DO NOTHING",
            params![
                id,
                session,
                objective,
                objective_hash,
                "命令已受理，正在使用节点现有任务主干处理",
                now.to_rfc3339()
            ],
        )?;
        let sql = format!(
            "SELECT {} FROM remote_commands WHERE id = ?1",
            RemoteCommand::COLUMNS
        );
        let command = transaction.query_row(&sql, [id], RemoteCommand::from_row)?;
        if command.objective_hash != objective_hash || command.session != session {
            bail!("命令 ID 已绑定其他 Session 或目标，不能复用")
        }
        transaction.commit()?;
        Ok((command, inserted == 1))
    }

    pub fn finish_remote_command(
        &mut self,
        id: &str,
        status: &str,
        message: &str,
        lane_id: Option<&str>,
        proposal_id: Option<&str>,
    ) -> anyhow::Result<RemoteCommand> {
        let transaction = self.transaction_with_immediate()?;
        let changed = transaction.execute(
            "UPDATE remote_commands
             SET status = ?2, message = ?3, lane_id = ?4, proposal_id = ?5, updated_at = ?6
             WHERE id = ?1 AND status = 'running'",
            params![
                id,
                status,
                message,
                lane_id,
                proposal_id,
                Utc::now().to_rfc3339()
            ],
        )?;
        if changed != 1 {
            bail!("远程命令不在 running 状态或不存在：{id}")
        }
        let sql = format!(
            "SELECT {} FROM remote_commands WHERE id = ?1",
            RemoteCommand::COLUMNS
        );
        let command = transaction.query_row(&sql, [id], RemoteCommand::from_row)?;
        transaction.commit()?;
        Ok(command)
    }

    /// 提案确认、拒绝与后台完成共用同一原命令；终态不得被重复覆盖。
    pub fn transition_remote_command_by_proposal(
        &mut self,
        proposal_id: &str,
        status: &str,
        message: &str,
    ) -> anyhow::Result<usize> {
        let transaction = self.transaction_with_immediate()?;
        let changed = transaction.execute(
            "UPDATE remote_commands
             SET status = ?2, message = ?3, updated_at = ?4
             WHERE proposal_id = ?1 AND status IN ('running', 'waiting_confirmation')",
            params![proposal_id, status, message, Utc::now().to_rfc3339()],
        )?;
        transaction.commit()?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_commands_are_persistent_idempotent_and_conflict_on_reuse() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkStore::open(&directory.path().join("work.db")).unwrap();
        let (first, is_new) = store
            .begin_remote_command("command-1", "default", "修复并测试项目")
            .unwrap();
        assert!(is_new);
        assert_eq!(first.status, "running");

        let (duplicate, is_new) = store
            .begin_remote_command("command-1", "default", "修复并测试项目")
            .unwrap();
        assert!(!is_new);
        assert_eq!(duplicate, first);

        let conflict = store.begin_remote_command("command-1", "default", "另一个目标");
        assert!(conflict.is_err());
        let other_session = store.begin_remote_command("command-1", "other", "修复并测试项目");
        assert!(other_session.is_err());

        let finished = store
            .finish_remote_command(
                "command-1",
                "waiting_confirmation",
                "提案等待确认",
                None,
                Some("proposal-1"),
            )
            .unwrap();
        assert_eq!(finished.status, "waiting_confirmation");
        assert_eq!(finished.proposal_id.as_deref(), Some("proposal-1"));
        assert_eq!(
            store
                .transition_remote_command_by_proposal("proposal-1", "running", "已确认并执行")
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .transition_remote_command_by_proposal("proposal-1", "succeeded", "执行完成")
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .transition_remote_command_by_proposal("proposal-1", "rejected", "不应覆盖终态")
                .unwrap(),
            0
        );

        let restored = WorkStore::open(&directory.path().join("work.db"))
            .unwrap()
            .remote_command("command-1")
            .unwrap()
            .unwrap();
        assert_eq!(restored.id, finished.id);
        assert_eq!(restored.proposal_id, finished.proposal_id);
        assert_eq!(restored.status, "succeeded");
        assert_eq!(restored.message, "执行完成");
        assert!(restored.updated_at >= finished.updated_at);
        assert!(store.remote_command("missing").unwrap().is_none());
    }

    #[test]
    fn interrupted_remote_command_is_failed_without_replay() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkStore::open(&directory.path().join("work.db")).unwrap();
        store
            .begin_remote_command("command-restart", "default", "重启前尚未完成")
            .unwrap();
        let report = store.recover_interrupted_work(Utc::now()).unwrap();
        assert_eq!(report.interrupted_commands, 1);
        let command = store.remote_command("command-restart").unwrap().unwrap();
        assert_eq!(command.status, "failed");
        assert!(command.message.contains("不自动重放"));
        let repeated = store.recover_interrupted_work(Utc::now()).unwrap();
        assert_eq!(repeated.interrupted_commands, 0);
    }
}
