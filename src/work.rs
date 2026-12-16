use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::debug;
use uuid::Uuid;

mod commands;
mod dag;
mod efficiency;
mod evidence;
mod lanes;
mod recovery;
mod runbook;
mod telemetry;

pub use commands::RemoteCommand;
pub use dag::PlanRuntime;
pub use evidence::{EvidenceRecord, NewEvidence};
pub use lanes::{
    DerivedSummaryStatus, LaneInfo, LaneLease, LaneMessageEvent, LaneRecord, LaneStatus,
};
pub use recovery::RecoveryReport;
pub use telemetry::StoredExecutionReport;

use crate::{
    model::{ExecutionReport, Message},
    runbook::{RunbookStatus, RunbookStepResult},
    slice::{DagBudget, SliceContract, SlicePlan},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkStatus {
    Pending,
    Ready,
    Running,
    Blocked,
    Succeeded,
    Failed,
    NeedsIntervention,
    Cancelled,
}

impl WorkStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::NeedsIntervention => "needs_intervention",
            Self::Cancelled => "cancelled",
        }
    }

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "ready" => Ok(Self::Ready),
            "running" => Ok(Self::Running),
            "blocked" => Ok(Self::Blocked),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "needs_intervention" => Ok(Self::NeedsIntervention),
            "cancelled" => Ok(Self::Cancelled),
            _ => bail!("未知 WorkStatus：{value}"),
        }
    }

    fn can_transition_to(self, next: Self) -> bool {
        use WorkStatus::*;

        matches!(
            (self, next),
            (Pending, Ready | Blocked | Cancelled)
                | (Ready, Running | Blocked | NeedsIntervention | Cancelled)
                | (
                    Running,
                    Blocked | Succeeded | Failed | NeedsIntervention | Cancelled
                )
                | (Blocked, Ready | Pending | Cancelled)
                | (Failed, NeedsIntervention)
        )
    }
}

#[derive(Clone, Debug)]
pub struct WorkItem {
    pub id: String,
    pub lane_id: String,
    pub kind: String,
    pub status: WorkStatus,
    pub input: Value,
    pub result: Option<Value>,
    pub blocked_reason: Option<String>,
    pub assigned_worker: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub attempt: u32,
    pub version: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub struct LaneTurnCommit<'a> {
    pub lane_id: &'a str,
    pub work_item_id: &'a str,
    pub expected_version: u64,
    pub messages: &'a [Message],
    pub evidence: &'a [NewEvidence],
    pub skills: &'a [String],
    pub result: Value,
}

/// SQLite 工作存储：结构化状态是唯一事实来源，JSONL 只保留对话与审计导出。
pub struct WorkStore {
    pub(crate) connection: Connection,
    path: PathBuf,
}

impl WorkStore {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("无法创建工作存储目录：{}", parent.display()))?;
        }

        let connection = Connection::open(path)
            .with_context(|| format!("无法打开工作数据库：{}", path.display()))?;
        connection.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;",
        )?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS lanes (
                id TEXT PRIMARY KEY,
                objective TEXT NOT NULL,
                status TEXT NOT NULL,
                summary TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                version INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS work_items (
                id TEXT PRIMARY KEY,
                lane_id TEXT NOT NULL REFERENCES lanes(id),
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                input_json TEXT NOT NULL,
                result_json TEXT,
                blocked_reason TEXT,
                assigned_worker TEXT,
                lease_expires_at TEXT,
                attempt INTEGER NOT NULL,
                version INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS work_ready
                ON work_items(status, created_at);
            CREATE TABLE IF NOT EXISTS evidence (
                id TEXT PRIMARY KEY,
                work_item_id TEXT NOT NULL REFERENCES work_items(id),
                kind TEXT NOT NULL,
                artifact_location TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                description TEXT NOT NULL,
                payload_json TEXT,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS lane_messages (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                lane_id TEXT NOT NULL REFERENCES lanes(id),
                message_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS lane_messages_order
                ON lane_messages(lane_id, sequence);
            CREATE TABLE IF NOT EXISTS derived_lane_summaries (
                lane_id TEXT PRIMARY KEY REFERENCES lanes(id) ON DELETE CASCADE,
                covered_messages INTEGER NOT NULL,
                source_hash TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS work_item_skills (
                work_item_id TEXT NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
                skill_name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (work_item_id, skill_name)
            );
            CREATE TABLE IF NOT EXISTS lane_execution_leases (
                lane_id TEXT PRIMARY KEY REFERENCES lanes(id) ON DELETE CASCADE,
                owner TEXT NOT NULL,
                expires_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS work_item_dependencies (
                work_item_id TEXT NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
                depends_on TEXT NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
                PRIMARY KEY (work_item_id, depends_on)
            );
            CREATE TABLE IF NOT EXISTS execution_reports (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                report_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS model_request_ledger (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                report_id INTEGER NOT NULL,
                execution_id TEXT NOT NULL,
                request_index INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                session_id TEXT,
                plan_id TEXT,
                lane_id TEXT,
                work_item_id TEXT,
                role TEXT NOT NULL,
                stage TEXT NOT NULL,
                model TEXT NOT NULL,
                profile TEXT NOT NULL DEFAULT 'default',
                succeeded INTEGER NOT NULL,
                attempts INTEGER NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                prompt_tokens INTEGER,
                completion_tokens INTEGER,
                total_tokens INTEGER,
                cached_input_tokens INTEGER,
                message_chars INTEGER NOT NULL,
                history_chars INTEGER NOT NULL,
                tool_schema_chars INTEGER NOT NULL,
                prefix_hash TEXT NOT NULL,
                error_kind TEXT,
                UNIQUE(report_id, request_index)
            );
            CREATE INDEX IF NOT EXISTS idx_request_ledger_work_item
                ON model_request_ledger(work_item_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_request_ledger_session
                ON model_request_ledger(session_id, created_at);
            CREATE TABLE IF NOT EXISTS plan_runtime (
                plan_id TEXT PRIMARY KEY,
                budget_json TEXT NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                resume_count INTEGER NOT NULL,
                last_error_fingerprint TEXT,
                repeated_error_count INTEGER NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS remote_commands (
                id TEXT PRIMARY KEY,
                session TEXT NOT NULL,
                objective TEXT NOT NULL,
                objective_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                message TEXT NOT NULL,
                lane_id TEXT,
                proposal_id TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS remote_commands_session
                ON remote_commands(session, created_at);
            CREATE TABLE IF NOT EXISTS runbook_runs (
                run_id TEXT PRIMARY KEY,
                manifest_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS runbook_steps (
                run_id TEXT NOT NULL,
                step_id TEXT NOT NULL,
                status TEXT NOT NULL,
                attempt INTEGER NOT NULL,
                exit_code INTEGER,
                elapsed_ms INTEGER NOT NULL,
                stdout_log TEXT NOT NULL,
                stderr_log TEXT NOT NULL,
                error TEXT,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (run_id, step_id)
            );",
        )?;
        let has_blocked_reason = connection
            .prepare("PRAGMA table_info(work_items)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .any(|column| column == "blocked_reason");
        if !has_blocked_reason {
            connection.execute("ALTER TABLE work_items ADD COLUMN blocked_reason TEXT", [])?;
        }
        let has_payload_json = connection
            .prepare("PRAGMA table_info(evidence)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .any(|column| column == "payload_json");
        if !has_payload_json {
            connection.execute("ALTER TABLE evidence ADD COLUMN payload_json TEXT", [])?;
        }
        let has_profile = connection
            .prepare("PRAGMA table_info(model_request_ledger)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .any(|column| column == "profile");
        if !has_profile {
            connection.execute(
                "ALTER TABLE model_request_ledger ADD COLUMN profile TEXT NOT NULL DEFAULT 'default'",
                [],
            )?;
        }
        crate::discussion::migrate(&connection)?;

        Ok(Self {
            connection,
            path: path.to_path_buf(),
        })
    }

    pub fn create_work_item(
        &self,
        lane_id: &str,
        kind: &str,
        input: Value,
    ) -> anyhow::Result<WorkItem> {
        insert_work_item(&self.connection, lane_id, kind, input)
    }

    pub fn transition_work_item(
        &self,
        id: &str,
        expected_version: u64,
        next: WorkStatus,
    ) -> anyhow::Result<WorkItem> {
        self.transition_work_item_with_reason(id, expected_version, next, None)
    }

    pub fn transition_work_item_with_reason(
        &self,
        id: &str,
        expected_version: u64,
        next: WorkStatus,
        blocked_reason: Option<&str>,
    ) -> anyhow::Result<WorkItem> {
        let current = self.work_item(id)?;

        if current.version != expected_version {
            bail!(
                "工作单版本冲突：预期 {expected_version}，实际 {}",
                current.version
            );
        }
        if !current.status.can_transition_to(next) {
            bail!(
                "非法状态迁移：{} → {}",
                current.status.as_str(),
                next.as_str()
            );
        }
        if matches!(next, WorkStatus::Blocked | WorkStatus::NeedsIntervention)
            && blocked_reason.is_none_or(|reason| reason.trim().is_empty())
        {
            bail!("Blocked 和 NeedsIntervention 必须提供原因");
        }

        let changed = self.connection.execute(
            "UPDATE work_items
             SET status = ?3, blocked_reason = ?4, version = version + 1, updated_at = ?5
             WHERE id = ?1 AND version = ?2",
            params![
                id,
                expected_version,
                next.as_str(),
                blocked_reason,
                Utc::now().to_rfc3339()
            ],
        )?;

        if changed != 1 {
            bail!("工作单状态迁移时发生版本冲突：预期版本 {expected_version}");
        }

        debug!(
            work_item_id = id,
            previous_status = current.status.as_str(),
            next_status = next.as_str(),
            expected_version,
            "工作单状态迁移完成"
        );

        self.work_item(id)
    }

    /// 原子领取最早的 Ready 工作单，并写入执行租约。
    pub fn claim_next(
        &mut self,
        worker_id: &str,
        lease: Duration,
    ) -> anyhow::Result<Option<WorkItem>> {
        let transaction = self.transaction_with_immediate()?;
        let now = Utc::now();
        let expires = now + lease;

        let candidate = {
            let mut statement = transaction.prepare(
                "SELECT id FROM work_items WHERE status = 'ready' ORDER BY created_at LIMIT 1",
            )?;
            statement
                .query_row([], |row| row.get::<_, String>(0))
                .optional()?
        };

        let Some(id) = candidate else {
            return Ok(None);
        };

        let changed = transaction.execute(
            "UPDATE work_items
             SET status = 'running', blocked_reason = NULL, assigned_worker = ?2, lease_expires_at = ?3,
                 attempt = attempt + 1, version = version + 1, updated_at = ?4
             WHERE id = ?1 AND status = 'ready'",
            params![id, worker_id, expires.to_rfc3339(), now.to_rfc3339()],
        )?;

        if changed != 1 {
            return Ok(None);
        }

        let item = query_work_item(&transaction, &id)?.expect("刚更新的工作单必须存在");
        transaction.commit()?;

        debug!(
            work_item_id = %item.id,
            lane_id = %item.lane_id,
            worker_id,
            attempt = item.attempt,
            lease_expires_at = %expires.to_rfc3339(),
            "Worker 已领取工作单"
        );

        Ok(Some(item))
    }

    /// 按 ID 和预期版本原子领取指定的 Ready 工作单，并写入执行租约。
    pub fn claim_work_item(
        &mut self,
        id: &str,
        expected_version: u64,
        worker_id: &str,
        lease: Duration,
    ) -> anyhow::Result<WorkItem> {
        let transaction = self.transaction_with_immediate()?;
        let now = Utc::now();
        let expires = now + lease;
        let changed = transaction.execute(
            "UPDATE work_items
             SET status = 'running', blocked_reason = NULL, assigned_worker = ?3, lease_expires_at = ?4,
                 attempt = attempt + 1, version = version + 1, updated_at = ?5
             WHERE id = ?1 AND version = ?2 AND status = 'ready'",
            params![
                id,
                expected_version,
                worker_id,
                expires.to_rfc3339(),
                now.to_rfc3339()
            ],
        )?;

        if changed != 1 {
            bail!("工作单领取冲突：{id} 不存在、不是 Ready 或版本不是 {expected_version}");
        }

        let item = query_work_item(&transaction, id)?.expect("刚更新的工作单必须存在");
        transaction.commit()?;

        debug!(
            work_item_id = %item.id,
            lane_id = %item.lane_id,
            worker_id,
            attempt = item.attempt,
            lease_expires_at = %expires.to_rfc3339(),
            "Worker 已领取指定工作单"
        );

        Ok(item)
    }

    pub fn complete_work_item(
        &self,
        id: &str,
        expected_version: u64,
        result: Value,
    ) -> anyhow::Result<WorkItem> {
        let current = self.work_item(id)?;
        if current.status != WorkStatus::Running {
            bail!("只有 Running 工作单可以完成");
        }

        let changed = self.connection.execute(
            "UPDATE work_items
             SET status = 'succeeded', result_json = ?3, blocked_reason = NULL, lease_expires_at = NULL,
                 version = version + 1, updated_at = ?4
             WHERE id = ?1 AND version = ?2 AND status = 'running'",
            params![
                id,
                expected_version,
                result.to_string(),
                Utc::now().to_rfc3339()
            ],
        )?;

        if changed != 1 {
            bail!("工作单完成时发生版本冲突");
        }

        self.work_item(id)
    }

    /// 在一个立即事务中提交 Lane 消息、证据、Skill 和工作单成功终态。
    pub fn commit_lane_turn(&mut self, commit: LaneTurnCommit<'_>) -> anyhow::Result<WorkItem> {
        let transaction = self.transaction_with_immediate()?;
        let now = Utc::now().to_rfc3339();
        for message in commit.messages {
            transaction.execute(
                "INSERT INTO lane_messages (lane_id, message_json, created_at)
                 VALUES (?1, ?2, ?3)",
                params![commit.lane_id, serde_json::to_string(message)?, now],
            )?;
        }
        for evidence in commit.evidence {
            transaction.execute(
                "INSERT INTO evidence
                 (id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    Uuid::new_v4().to_string(),
                    commit.work_item_id,
                    evidence.kind,
                    evidence.artifact_location,
                    evidence.content_hash,
                    evidence.description,
                    evidence.payload_json,
                    now
                ],
            )?;
        }
        transaction.execute(
            "DELETE FROM work_item_skills WHERE work_item_id = ?1",
            [commit.work_item_id],
        )?;
        for skill in commit.skills {
            transaction.execute(
                "INSERT INTO work_item_skills (work_item_id, skill_name, created_at)
                 VALUES (?1, ?2, ?3)",
                params![commit.work_item_id, skill, now],
            )?;
        }
        let changed = transaction.execute(
            "UPDATE work_items
             SET status = 'succeeded', result_json = ?3, blocked_reason = NULL, lease_expires_at = NULL,
                 assigned_worker = NULL, version = version + 1, updated_at = ?4
             WHERE id = ?1 AND version = ?2 AND status = 'running'",
            params![
                commit.work_item_id,
                commit.expected_version,
                commit.result.to_string(),
                now
            ],
        )?;
        if changed != 1 {
            bail!("Lane 提交时工作单版本冲突或状态不是 Running");
        }
        transaction.commit()?;
        self.work_item(commit.work_item_id)
    }

    pub fn record_work_item_skills(
        &mut self,
        work_item_id: &str,
        skills: &[String],
    ) -> anyhow::Result<()> {
        let transaction = self.transaction_with_immediate()?;
        transaction.execute(
            "DELETE FROM work_item_skills WHERE work_item_id = ?1",
            [work_item_id],
        )?;
        for skill in skills {
            transaction.execute(
                "INSERT INTO work_item_skills (work_item_id, skill_name, created_at)
                 VALUES (?1, ?2, ?3)",
                params![work_item_id, skill, Utc::now().to_rfc3339()],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn work_item_skills(&self, work_item_id: &str) -> anyhow::Result<Vec<String>> {
        let mut statement = self.connection.prepare(
            "SELECT skill_name FROM work_item_skills WHERE work_item_id = ?1 ORDER BY skill_name",
        )?;
        let skills = statement
            .query_map([work_item_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(skills)
    }

    /// 将租约过期的 Running 工作重新放回 Ready，保留 attempt 供审计。
    pub fn release_expired(&self, now: DateTime<Utc>) -> anyhow::Result<usize> {
        let count = self.connection.execute(
            "UPDATE work_items
             SET status = 'ready', assigned_worker = NULL, lease_expires_at = NULL,
                 version = version + 1, updated_at = ?1
             WHERE status = 'running' AND lease_expires_at IS NOT NULL
               AND julianday(lease_expires_at) <= julianday(?1)",
            params![now.to_rfc3339()],
        )?;
        Ok(count)
    }

    /// 进程重启后的显式恢复：不自动重放工具，把中断状态交还给用户确认。
    pub fn work_item(&self, id: &str) -> anyhow::Result<WorkItem> {
        query_work_item(&self.connection, id)?.with_context(|| format!("工作单不存在：{id}"))
    }

    pub(crate) fn transaction_with_immediate(&mut self) -> anyhow::Result<Transaction<'_>> {
        Ok(self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?)
    }
}

fn insert_work_item(
    connection: &Connection,
    lane_id: &str,
    kind: &str,
    input: Value,
) -> anyhow::Result<WorkItem> {
    let now = Utc::now();
    let item = WorkItem {
        id: Uuid::new_v4().to_string(),
        lane_id: lane_id.to_owned(),
        kind: kind.to_owned(),
        status: WorkStatus::Pending,
        input,
        result: None,
        blocked_reason: None,
        assigned_worker: None,
        lease_expires_at: None,
        attempt: 0,
        version: 1,
        created_at: now,
        updated_at: now,
    };
    connection.execute(
        "INSERT INTO work_items
         (id, lane_id, kind, status, input_json, result_json, blocked_reason,
          assigned_worker, lease_expires_at, attempt, version, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'pending', ?4, NULL, NULL, NULL, NULL, 0, 1, ?5, ?5)",
        params![
            item.id,
            item.lane_id,
            item.kind,
            item.input.to_string(),
            now.to_rfc3339()
        ],
    )?;
    Ok(item)
}

fn query_work_item(connection: &Connection, id: &str) -> anyhow::Result<Option<WorkItem>> {
    let item = connection
        .query_row(
            "SELECT id, lane_id, kind, status, input_json, result_json, blocked_reason,
                    assigned_worker, lease_expires_at, attempt, version, created_at, updated_at
             FROM work_items WHERE id = ?1",
            [id],
            row_to_work_item,
        )
        .optional()?;

    Ok(item)
}

fn row_to_work_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkItem> {
    let input = row.get::<_, String>(4)?;
    let result = row.get::<_, Option<String>>(5)?;
    let status = row.get::<_, String>(3)?;
    let lease = row.get::<_, Option<String>>(8)?;
    let created_at = row.get::<_, String>(11)?;
    let updated_at = row.get::<_, String>(12)?;

    let parse_error = |message: String| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                message,
            )),
        )
    };

    Ok(WorkItem {
        id: row.get(0)?,
        lane_id: row.get(1)?,
        kind: row.get(2)?,
        status: WorkStatus::from_str(&status).map_err(|error| parse_error(error.to_string()))?,
        input: serde_json::from_str(&input).map_err(|error| parse_error(error.to_string()))?,
        result: result
            .map(|text| serde_json::from_str(&text))
            .transpose()
            .map_err(|error| parse_error(error.to_string()))?,
        blocked_reason: row.get(6)?,
        assigned_worker: row.get(7)?,
        lease_expires_at: lease
            .map(|text| DateTime::parse_from_rfc3339(&text).map(|date| date.with_timezone(&Utc)))
            .transpose()
            .map_err(|error| parse_error(error.to_string()))?,
        attempt: row.get(9)?,
        version: row.get(10)?,
        created_at: DateTime::parse_from_rfc3339(&created_at)
            .map_err(|error| parse_error(error.to_string()))?
            .with_timezone(&Utc),
        updated_at: DateTime::parse_from_rfc3339(&updated_at)
            .map_err(|error| parse_error(error.to_string()))?
            .with_timezone(&Utc),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_item_lifecycle_and_evidence_are_persistent() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("修复并验证 add")?;
        let item =
            store.create_work_item(&lane.id, "edit", serde_json::json!({"path": "src/lib.rs"}))?;

        store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        let item = store
            .claim_next("worker-a", Duration::from_secs(30))?
            .expect("应该领取到工作单");
        assert_eq!(item.status, WorkStatus::Running);
        assert_eq!(item.attempt, 1);

        let item = store.complete_work_item(
            &item.id,
            item.version,
            serde_json::json!({"tests": "passed"}),
        )?;
        assert_eq!(item.status, WorkStatus::Succeeded);

        let evidence = store.add_evidence(
            &item.id,
            "test_result",
            "artifacts/test-output.txt",
            "sha256:test",
            "cargo test 退出码 0",
        )?;
        assert_eq!(evidence.work_item_id, item.id);

        assert!(
            store
                .transition_work_item(&item.id, item.version, WorkStatus::Running)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn evidence_pages_use_id_as_same_timestamp_tiebreaker() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("测试同时间戳 Evidence 分页")?;
        let item = store.create_work_item(&lane.id, "test", Value::Null)?;
        store.add_evidence(
            &item.id,
            "tool_result",
            "lane://test/0",
            "sha256:0",
            "第一条",
        )?;
        store.add_evidence(
            &item.id,
            "test_success",
            "test://cargo",
            "sha256:1",
            "第二条",
        )?;
        let timestamp = Utc::now().to_rfc3339();
        store.connection.execute(
            "UPDATE evidence SET created_at = ?1 WHERE work_item_id = ?2",
            params![timestamp, item.id],
        )?;
        let mut expected = store.evidence_for_work_item(&item.id)?;
        expected.sort_by(|left, right| left.id.cmp(&right.id));

        let first = store.evidence_for_work_item_page(&item.id, None, 1)?;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, expected[0].id);
        let second = store.evidence_for_work_item_page(
            &item.id,
            Some((first[0].created_at, first[0].id.clone())),
            1,
        )?;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].id, expected[1].id);
        let remaining = store.evidence_for_work_item_page(
            &item.id,
            Some((second[0].created_at, second[0].id.clone())),
            1,
        )?;
        assert!(remaining.is_empty());
        Ok(())
    }

    #[test]
    fn expired_worker_lease_returns_work_to_ready() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("测试崩溃恢复")?;
        let item = store.create_work_item(&lane.id, "test", Value::Null)?;
        store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        let item = store
            .claim_next("worker-a", Duration::from_millis(1))?
            .unwrap();

        std::thread::sleep(Duration::from_millis(3));
        assert_eq!(store.release_expired(Utc::now())?, 1);

        let recovered = store.work_item(&item.id)?;
        assert_eq!(recovered.status, WorkStatus::Ready);
        assert_eq!(recovered.attempt, 1);
        assert!(recovered.assigned_worker.is_none());
        Ok(())
    }

    #[test]
    fn concurrent_connections_can_claim_target_work_item_only_once() -> anyhow::Result<()> {
        use std::sync::{Arc, Barrier};

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        let store = WorkStore::open(&path)?;
        let lane = store.create_lane("测试指定工作单并发领取")?;
        let item = store.create_work_item(&lane.id, "test", Value::Null)?;
        let ready = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        let barrier = Arc::new(Barrier::new(2));

        let mut first = WorkStore::open(&path)?;
        let mut second = WorkStore::open(&path)?;
        first.connection.busy_timeout(Duration::from_secs(5))?;
        second.connection.busy_timeout(Duration::from_secs(5))?;

        let first_barrier = Arc::clone(&barrier);
        let first_id = ready.id.clone();
        let first_handle = std::thread::spawn(move || -> anyhow::Result<WorkItem> {
            first_barrier.wait();
            first.claim_work_item(
                &first_id,
                ready.version,
                "worker-a",
                Duration::from_secs(30),
            )
        });
        let second_barrier = Arc::clone(&barrier);
        let second_id = ready.id.clone();
        let second_handle = std::thread::spawn(move || -> anyhow::Result<WorkItem> {
            second_barrier.wait();
            second.claim_work_item(
                &second_id,
                ready.version,
                "worker-b",
                Duration::from_secs(30),
            )
        });

        let results = [
            first_handle.join().expect("第一个领取线程不应崩溃"),
            second_handle.join().expect("第二个领取线程不应崩溃"),
        ];
        assert_eq!(
            results.iter().filter(|result| result.is_ok()).count(),
            1,
            "同一工作单只能有一个领取成功：{results:?}"
        );

        let claimed = store.work_item(&ready.id)?;
        assert_eq!(claimed.status, WorkStatus::Running);
        assert_eq!(claimed.version, ready.version + 1);
        assert_eq!(claimed.attempt, 1);
        assert!(matches!(
            claimed.assigned_worker.as_deref(),
            Some("worker-a" | "worker-b")
        ));
        Ok(())
    }

    #[test]
    fn concurrent_connections_can_claim_different_work_items() -> anyhow::Result<()> {
        use std::sync::{Arc, Barrier};

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        let store = WorkStore::open(&path)?;
        let lane = store.create_lane("测试不同工作单并发领取")?;
        let first = store.create_work_item(&lane.id, "test", Value::Null)?;
        let second = store.create_work_item(&lane.id, "test", Value::Null)?;
        let first = store.transition_work_item(&first.id, first.version, WorkStatus::Ready)?;
        let second = store.transition_work_item(&second.id, second.version, WorkStatus::Ready)?;
        let barrier = Arc::new(Barrier::new(2));

        let mut first_store = WorkStore::open(&path)?;
        let mut second_store = WorkStore::open(&path)?;
        first_store
            .connection
            .busy_timeout(Duration::from_secs(5))?;
        second_store
            .connection
            .busy_timeout(Duration::from_secs(5))?;

        let first_barrier = Arc::clone(&barrier);
        let first_handle = std::thread::spawn(move || -> anyhow::Result<WorkItem> {
            first_barrier.wait();
            first_store.claim_work_item(
                &first.id,
                first.version,
                "worker-a",
                Duration::from_secs(30),
            )
        });
        let second_barrier = Arc::clone(&barrier);
        let second_handle = std::thread::spawn(move || -> anyhow::Result<WorkItem> {
            second_barrier.wait();
            second_store.claim_work_item(
                &second.id,
                second.version,
                "worker-b",
                Duration::from_secs(30),
            )
        });

        let first = first_handle.join().expect("第一个领取线程不应崩溃")?;
        let second = second_handle.join().expect("第二个领取线程不应崩溃")?;
        assert_eq!(first.status, WorkStatus::Running);
        assert_eq!(second.status, WorkStatus::Running);
        assert_ne!(first.id, second.id);
        assert_eq!(first.assigned_worker.as_deref(), Some("worker-a"));
        assert_eq!(second.assigned_worker.as_deref(), Some("worker-b"));
        Ok(())
    }

    #[test]
    fn stale_versions_reject_claims_and_transitions() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("测试过期版本冲突")?;
        let item = store.create_work_item(&lane.id, "test", Value::Null)?;
        let ready = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        let stale_version = ready.version - 1;

        let claim_error = store
            .claim_work_item(
                &ready.id,
                stale_version,
                "worker-a",
                Duration::from_secs(30),
            )
            .expect_err("过期版本不应领取成功");
        assert!(claim_error.to_string().contains("工作单领取冲突"));

        let transition_error = store
            .transition_work_item(&ready.id, stale_version, WorkStatus::Running)
            .expect_err("过期版本不应迁移成功");
        assert!(transition_error.to_string().contains("版本冲突"));

        let unchanged = store.work_item(&ready.id)?;
        assert_eq!(unchanged.status, WorkStatus::Ready);
        assert_eq!(unchanged.version, ready.version);
        assert_eq!(unchanged.attempt, 0);
        assert!(unchanged.assigned_worker.is_none());
        Ok(())
    }

    #[test]
    fn lane_truncation_removes_only_the_failed_suffix() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("测试消息回滚")?;

        for text in ["first", "second", "third"] {
            store.append_lane_message(&lane.id, &Message::text("user", text))?;
        }

        store.truncate_lane_messages(&lane.id, 1)?;
        let remaining = store.lane_messages(&lane.id)?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].content.as_deref(), Some("first"));

        store.append_lane_message(&lane.id, &Message::text("user", "replacement"))?;
        let messages = store.lane_messages(&lane.id)?;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].content.as_deref(), Some("replacement"));
        Ok(())
    }

    #[test]
    fn execution_report_survives_reopen_and_is_pruned() -> anyhow::Result<()> {
        use crate::model::{ModelRequestRecord, TokenUsage, ToolCallRecord, ToolOutcome};

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        let store = WorkStore::open(&path)?;
        store.save_execution_report(&ExecutionReport {
            elapsed_ms: 1_250,
            model_requests: vec![ModelRequestRecord {
                index: 1,
                elapsed_ms: 42,
                usage: Some(TokenUsage {
                    prompt_tokens: 10,
                    completion_tokens: 3,
                    total_tokens: 13,
                    cached_input_tokens: None,
                }),
                ..Default::default()
            }],
            tool_calls: vec![ToolCallRecord {
                name: "read_file".to_owned(),
                used: 1,
                elapsed_ms: 25,
                outcome: ToolOutcome::Succeeded,
            }],
            lane_id: None,
            execution_id: None,
            ..Default::default()
        })?;
        drop(store);

        let store = WorkStore::open(&path)?;
        let restored = store
            .latest_execution_report()?
            .expect("重开后应恢复执行报告");
        assert_eq!(restored.elapsed_ms, 1_250);
        assert_eq!(restored.model_requests.len(), 1);
        assert_eq!(
            restored.model_requests[0].usage,
            Some(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 3,
                total_tokens: 13,
                cached_input_tokens: None,
            })
        );
        assert_eq!(restored.tool_calls[0].name, "read_file");

        for elapsed_ms in 0..55 {
            store.save_execution_report(&ExecutionReport {
                elapsed_ms,
                model_requests: Vec::new(),
                tool_calls: Vec::new(),
                lane_id: None,
                execution_id: None,
                ..Default::default()
            })?;
        }
        let count: i64 =
            store
                .connection
                .query_row("SELECT COUNT(*) FROM execution_reports", [], |row| {
                    row.get(0)
                })?;
        assert_eq!(count, 50);
        assert_eq!(store.execution_report_count()?, 50);
        assert_eq!(
            store
                .latest_execution_report()?
                .map(|report| report.elapsed_ms),
            Some(54)
        );
        let first_page = store.execution_reports(5, 0)?;
        assert_eq!(first_page.len(), 5);
        assert_eq!(first_page[0].report.elapsed_ms, 54);
        assert_eq!(first_page[4].report.elapsed_ms, 50);
        let second_page = store.execution_reports(5, 5)?;
        assert_eq!(second_page.len(), 5);
        assert_eq!(second_page[0].report.elapsed_ms, 49);
        assert!(first_page[0].id > second_page[0].id);
        Ok(())
    }

    #[test]
    fn derived_summary_can_be_deleted_and_rebuilt_from_authoritative_messages() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("验证派生记忆可重建")?;
        store.append_lane_message(&lane.id, &Message::text("user", "当前目标"))?;
        store.append_lane_message(&lane.id, &Message::text("assistant", "真实完成结果"))?;

        store.update_lane_summary(&lane.id, "真实完成结果")?;
        let before = store.derived_summary_status(&lane.id)?.unwrap();
        assert_eq!(before.covered_messages, 2);
        assert!(before.source_hash.starts_with("sha256:"));

        store.delete_derived_lane_summary(&lane.id)?;
        assert!(store.derived_summary_status(&lane.id)?.is_none());
        assert!(store.list_lanes()?[0].summary.is_none());
        // 删除缓存不影响权威原始消息。
        assert_eq!(store.lane_messages(&lane.id)?.len(), 2);

        let rebuilt = store.rebuild_lane_summary(&lane.id)?;
        assert_eq!(rebuilt, "真实完成结果");
        let after = store.derived_summary_status(&lane.id)?.unwrap();
        assert_eq!(after.source_hash, before.source_hash);
        assert_eq!(after.covered_messages, 2);
        Ok(())
    }

    #[test]
    fn changed_history_invalidates_and_rebuilds_summary_before_routing() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("验证摘要新鲜度")?;
        store.append_lane_message(&lane.id, &Message::text("user", "旧目标"))?;
        store.append_lane_message(&lane.id, &Message::text("assistant", "旧结果"))?;
        store.update_lane_summary(&lane.id, "旧结果")?;
        let old_hash = store.derived_summary_status(&lane.id)?.unwrap().source_hash;

        // 原始历史发生变化，但没有手动更新派生摘要。
        store.append_lane_message(&lane.id, &Message::text("assistant", "新结果"))?;

        let lanes = store.ensure_fresh_lane_summaries()?;
        assert_eq!(lanes[0].summary.as_deref(), Some("新结果"));

        let status = store.derived_summary_status(&lane.id)?.unwrap();
        assert_eq!(status.covered_messages, 3);
        assert_ne!(status.source_hash, old_hash);
        Ok(())
    }

    #[test]
    fn lane_turn_commit_rolls_back_every_artifact_on_version_conflict() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("事务提交")?;
        let item =
            store.create_work_item(&lane.id, "agent_turn", serde_json::json!({"input": "提交"}))?;
        let ready = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        let running = store.claim_work_item(
            &ready.id,
            ready.version,
            "worker-a",
            Duration::from_secs(30),
        )?;
        let messages = [Message::text("assistant", "完成")];
        let evidence = [NewEvidence {
            kind: "tool_result".to_owned(),
            artifact_location: "lane://test".to_owned(),
            content_hash: "sha256:test".to_owned(),
            description: "测试证据".to_owned(),
            payload_json: Some(r#"{"schema_version":1,"tool":"read_file"}"#.to_owned()),
        }];
        let skills = vec!["code-review".to_owned()];
        let conflict = store.commit_lane_turn(LaneTurnCommit {
            lane_id: &lane.id,
            work_item_id: &running.id,
            expected_version: running.version + 1,
            messages: &messages,
            evidence: &evidence,
            skills: &skills,
            result: serde_json::json!({"answer": "完成"}),
        });
        assert!(conflict.is_err());
        assert!(store.lane_messages(&lane.id)?.is_empty());
        assert!(store.evidence_for_work_item(&running.id)?.is_empty());
        assert!(store.work_item_skills(&running.id)?.is_empty());
        assert_eq!(store.work_item(&running.id)?.status, WorkStatus::Running);

        let completed = store.commit_lane_turn(LaneTurnCommit {
            lane_id: &lane.id,
            work_item_id: &running.id,
            expected_version: running.version,
            messages: &messages,
            evidence: &evidence,
            skills: &skills,
            result: serde_json::json!({"answer": "完成"}),
        })?;
        assert_eq!(completed.status, WorkStatus::Succeeded);
        assert_eq!(store.lane_messages(&lane.id)?.len(), 1);
        assert_eq!(store.evidence_for_work_item(&running.id)?.len(), 1);
        assert_eq!(store.work_item_skills(&running.id)?, skills);
        Ok(())
    }

    #[test]
    fn startup_recovery_marks_interrupted_work_and_reopens_accepted_proposal() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("崩溃恢复目标")?;
        let discussion = store.create_discussion(&lane.objective)?;
        let proposal = store.create_proposal(
            &discussion.id,
            crate::discussion::ProposalAction::NewLane,
            None,
            "unspecified",
            None,
        )?;
        store.confirm_proposal(&proposal.id, &proposal.content_hash)?;
        let item =
            store.create_work_item(&lane.id, "agent_turn", serde_json::json!({"input": "执行"}))?;
        let ready = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        store.claim_work_item(
            &ready.id,
            ready.version,
            "worker-a",
            Duration::from_secs(30),
        )?;

        let recovery = store.recover_interrupted_work(Utc::now())?;
        assert_eq!(recovery.failed_work_items, 1);
        assert_eq!(recovery.reopened_proposals, 1);
        assert_eq!(store.work_item(&item.id)?.status, WorkStatus::Failed);
        let pending = store.pending_proposals()?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].target_lane_id.as_deref(), Some(lane.id.as_str()));
        assert!(matches!(
            pending[0].action,
            crate::discussion::ProposalAction::ContinueLane
        ));

        let second = store.recover_interrupted_work(Utc::now())?;
        assert_eq!(second, RecoveryReport::default());
        Ok(())
    }

    #[test]
    fn startup_recovery_reopens_accepted_proposal_without_lane() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("尚未形成 Lane 的后台任务")?;
        let proposal = store.create_proposal(
            &discussion.id,
            crate::discussion::ProposalAction::NewLane,
            None,
            "unspecified",
            None,
        )?;
        store.confirm_proposal(&proposal.id, &proposal.content_hash)?;

        let recovery = store.recover_interrupted_work(Utc::now())?;
        assert_eq!(recovery.reopened_proposals, 1);
        assert!(store.list_lanes()?.is_empty());
        let pending = store.pending_proposals()?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, proposal.id);
        assert!(matches!(
            pending[0].action,
            crate::discussion::ProposalAction::NewLane
        ));
        assert!(pending[0].target_lane_id.is_none());
        Ok(())
    }

    #[test]
    fn lane_lease_excludes_another_connection_until_release_or_expiry() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        let mut first = WorkStore::open(&path)?;
        let mut second = WorkStore::open(&path)?;
        let lane = first.create_lane("跨进程互斥")?;

        let lease = first.acquire_lane_lease(&lane.id, Duration::from_secs(30))?;
        assert!(
            second
                .acquire_lane_lease(&lane.id, Duration::from_secs(30))
                .is_err()
        );
        drop(lease);
        let second_lease = second.acquire_lane_lease(&lane.id, Duration::from_secs(30))?;
        drop(second_lease);

        let expired =
            first.acquire_lane_lease_with_heartbeat(&lane.id, Duration::from_millis(100), false)?;
        std::thread::sleep(Duration::from_millis(150));
        let recovered = second.acquire_lane_lease(&lane.id, Duration::from_secs(30))?;
        drop(recovered);
        drop(expired);
        Ok(())
    }

    #[test]
    fn vertical_slice_frontier_respects_dependencies_and_failure_recovery() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let contract = |id: &str| SliceContract {
            id: id.to_owned(),
            title: format!("切片 {id}"),
            value: "端到端价值".to_owned(),
            execution_input: "实现并验证".to_owned(),
            acceptance_criteria: vec!["测试通过".to_owned()],
            acceptance: Vec::new(),
            test_seam: None,
            dependencies: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            exclusive_resources: Vec::new(),
            retry: crate::slice::RetryPolicy::default(),
            failure_policy: crate::slice::FailurePolicy::default(),
            lane_type: "default".to_owned(),
        };
        let lane_a = store.create_lane("A")?;
        let lane_b = store.create_lane("B")?;
        let a = store.create_vertical_slice("plan", &lane_a.id, &contract("a"))?;
        let b = store.create_vertical_slice("plan", &lane_b.id, &contract("b"))?;
        store.add_work_item_dependency(&b.id, &a.id)?;

        let initial = store.vertical_slice_frontier("plan")?;
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].id, a.id);
        let running = store.start_work_item_by_id(&a.id)?;
        store.complete_work_item(
            &running.id,
            running.version,
            serde_json::json!({"answer": "A 完成"}),
        )?;
        let next = store.vertical_slice_frontier("plan")?;
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].id, b.id);

        let running_b = store.start_work_item_by_id(&b.id)?;
        store.transition_work_item(&running_b.id, running_b.version, WorkStatus::Failed)?;
        assert!(store.vertical_slice_frontier("plan")?.is_empty());
        let recovered = store.retry_vertical_slice(&b.id)?;
        assert_eq!(recovered.status, WorkStatus::Ready);
        assert_eq!(store.vertical_slice_frontier("plan")?[0].id, b.id);
        Ok(())
    }

    #[test]
    fn persisted_dependency_cycle_is_rejected_without_overwriting_graph() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane_a = store.create_lane("A")?;
        let lane_b = store.create_lane("B")?;
        let mut contract_a = SliceContract::single("A", "执行 A");
        contract_a.id = "a".to_owned();
        let mut contract_b = SliceContract::single("B", "执行 B");
        contract_b.id = "b".to_owned();
        let a = store.create_vertical_slice("plan", &lane_a.id, &contract_a)?;
        let b = store.create_vertical_slice("plan", &lane_b.id, &contract_b)?;
        store.add_work_item_dependency(&b.id, &a.id)?;
        assert!(store.add_work_item_dependency(&a.id, &b.id).is_err());
        let frontier = store.vertical_slice_frontier("plan")?;
        assert_eq!(frontier.len(), 1);
        assert_eq!(frontier[0].id, a.id);
        Ok(())
    }

    #[test]
    fn failed_parent_blocks_descendants_and_resume_clears_block() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut a = SliceContract::single("A", "执行 A");
        a.id = "a".to_owned();
        let mut b = SliceContract::single("B", "执行 B");
        b.id = "b".to_owned();
        b.dependencies = vec!["a".to_owned()];
        let mut c = SliceContract::single("C", "执行 C");
        c.id = "c".to_owned();
        c.dependencies = vec!["b".to_owned()];
        let plan = SlicePlan::new(vec![a, b, c])?;
        store.create_vertical_plan("plan", "目标", &plan)?;
        let items = store.vertical_slice_items("plan")?;
        let running_a = store.start_work_item_by_id(&items[0].id)?;
        store.complete_work_item(&running_a.id, running_a.version, serde_json::json!({}))?;
        let running_b = store.start_work_item_by_id(&items[1].id)?;
        store.transition_work_item(&running_b.id, running_b.version, WorkStatus::Failed)?;
        store.block_failed_dependents("plan")?;
        let blocked = store.work_item(&items[2].id)?;
        assert_eq!(blocked.status, WorkStatus::Blocked);
        assert!(blocked.blocked_reason.is_some());
        store.retry_vertical_plan_for_lane(&items[1].lane_id)?;
        assert_eq!(store.work_item(&items[2].id)?.status, WorkStatus::Pending);
        assert_eq!(store.work_item(&items[1].id)?.status, WorkStatus::Ready);
        Ok(())
    }

    #[test]
    fn plan_runtime_accumulates_budget_and_error_fingerprint_counts() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let plan = SlicePlan::single("目标", "执行");
        store.create_vertical_plan("plan", "目标", &plan)?;
        store.add_plan_elapsed("plan", Duration::from_millis(25))?;
        assert_eq!(store.register_plan_resume("plan")?.resume_count, 1);
        store.record_plan_error("plan", "same")?;
        assert_eq!(
            store
                .record_plan_error("plan", "same")?
                .repeated_error_count,
            2
        );
        assert_eq!(
            store.plan_runtime("plan")?.expect("运行状态").elapsed_ms,
            25
        );
        store.clear_plan_error("plan")?;
        assert_eq!(
            store
                .plan_runtime("plan")?
                .expect("运行状态")
                .repeated_error_count,
            0
        );
        store.mark_plan_needs_intervention("plan", "预算耗尽")?;
        store.mark_plan_needs_intervention("plan", "预算耗尽")?;
        let lane_id = store.vertical_slice_items("plan")?[0].lane_id.clone();
        let resolved = store.resolve_needs_intervention(&lane_id, "已调整模型输出上限")?;
        assert_eq!(resolved.status, WorkStatus::Failed);
        assert!(
            resolved
                .blocked_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("人工处理完成"))
        );
        assert_eq!(
            store
                .plan_runtime("plan")?
                .expect("运行状态")
                .repeated_error_count,
            0
        );
        assert!(store.retry_vertical_plan_for_lane(&lane_id)?.is_some());
        Ok(())
    }

    #[test]
    fn existing_work_db_is_migrated_with_blocked_reason() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE work_items (
                id TEXT PRIMARY KEY,
                lane_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                input_json TEXT NOT NULL,
                result_json TEXT,
                assigned_worker TEXT,
                lease_expires_at TEXT,
                attempt INTEGER NOT NULL,
                version INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            )",
        )?;
        let store = WorkStore::open(&path)?;
        let columns = store
            .connection
            .prepare("PRAGMA table_info(work_items)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(columns.iter().any(|column| column == "blocked_reason"));
        let lane = store.create_lane("迁移")?;
        assert_eq!(
            store
                .create_work_item(&lane.id, "test", serde_json::json!({}))?
                .blocked_reason,
            None
        );
        Ok(())
    }

    #[test]
    fn existing_evidence_gains_payload_column_without_fabricating_legacy_facts()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE lanes (
                id TEXT PRIMARY KEY,
                objective TEXT NOT NULL,
                status TEXT NOT NULL,
                summary TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                version INTEGER NOT NULL
            );
            CREATE TABLE work_items (
                id TEXT PRIMARY KEY,
                lane_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                input_json TEXT NOT NULL,
                result_json TEXT,
                blocked_reason TEXT,
                assigned_worker TEXT,
                lease_expires_at TEXT,
                attempt INTEGER NOT NULL,
                version INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE evidence (
                id TEXT PRIMARY KEY,
                work_item_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                artifact_location TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                description TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            INSERT INTO lanes VALUES (
                'legacy-lane', '旧任务', 'running', NULL,
                '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1
            );
            INSERT INTO work_items VALUES (
                'legacy-item', 'legacy-lane', 'agent_turn', 'succeeded', '{}', NULL,
                NULL, NULL, NULL, 1, 1,
                '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
            );
            INSERT INTO evidence VALUES (
                'legacy-evidence', 'legacy-item', 'test_success', 'lane://legacy',
                'sha256:legacy', '旧展示文本', '2026-01-01T00:00:00Z'
            );",
        )?;
        let store = WorkStore::open(&path)?;
        let records = store.evidence_for_work_item("legacy-item")?;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].description, "旧展示文本");
        assert_eq!(records[0].payload_json, None);

        store.add_evidence_with_payload(
            "legacy-item",
            "test_success",
            "lane://new",
            "sha256:new",
            "新证据",
            Some(r#"{"schema_version":1,"exit_code":0}"#),
        )?;
        let records = store.evidence_for_work_item("legacy-item")?;
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|record| record.payload_json.as_deref()
            == Some(r#"{"schema_version":1,"exit_code":0}"#)));
        Ok(())
    }
}
