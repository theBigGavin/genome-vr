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

mod efficiency;

use crate::{
    model::{ExecutionReport, Message},
    runbook::{RunbookStatus, RunbookStepResult},
    slice::{DagBudget, SliceContract, SlicePlan},
};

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
pub struct LaneInfo {
    pub id: String,
    pub objective: String,
    pub summary: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub latest_work_status: Option<WorkStatus>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEvidence {
    pub kind: String,
    pub artifact_location: String,
    pub content_hash: String,
    pub description: String,
    pub payload_json: Option<String>,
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

#[derive(Clone, Debug)]
pub struct EvidenceRecord {
    pub id: String,
    pub work_item_id: String,
    pub kind: String,
    pub artifact_location: String,
    pub content_hash: String,
    pub description: String,
    pub payload_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub failed_work_items: usize,
    pub cancelled_work_items: usize,
    pub reopened_proposals: usize,
    pub expired_proposals: usize,
}

pub struct StoredExecutionReport {
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub report: ExecutionReport,
}

#[derive(Clone, Debug)]
pub struct PlanRuntime {
    pub plan_id: String,
    pub budget: DagBudget,
    pub elapsed_ms: u64,
    pub resume_count: u32,
    pub last_error_fingerprint: Option<String>,
    pub repeated_error_count: u32,
}

pub struct LaneLease {
    lane_id: String,
    owner: String,
    path: PathBuf,
    lease: Duration,
    active: Arc<AtomicBool>,
    heartbeat: Option<JoinHandle<()>>,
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
        crate::discussion::migrate(&connection)?;

        Ok(Self {
            connection,
            path: path.to_path_buf(),
        })
    }

    pub fn create_lane(&self, objective: &str) -> anyhow::Result<LaneRecord> {
        insert_lane(&self.connection, objective)
    }

    pub fn create_work_item(
        &self,
        lane_id: &str,
        kind: &str,
        input: Value,
    ) -> anyhow::Result<WorkItem> {
        insert_work_item(&self.connection, lane_id, kind, input)
    }

    pub fn create_vertical_slice(
        &self,
        plan_id: &str,
        lane_id: &str,
        contract: &SliceContract,
    ) -> anyhow::Result<WorkItem> {
        self.create_work_item(
            lane_id,
            "vertical_slice",
            serde_json::json!({
                "plan_id": plan_id,
                "contract": contract,
            }),
        )
    }

    pub fn create_vertical_plan(
        &mut self,
        plan_id: &str,
        objective: &str,
        plan: &SlicePlan,
    ) -> anyhow::Result<()> {
        let plan = SlicePlan::new_with_budget(plan.slices().to_vec(), plan.budget().clone())?;
        let transaction = self.transaction_with_immediate()?;
        let mut work_item_by_slice = std::collections::BTreeMap::new();
        for contract in plan.slices() {
            let lane = insert_lane(&transaction, &format!("{objective} / {}", contract.title))?;
            let item = insert_work_item(
                &transaction,
                &lane.id,
                "vertical_slice",
                serde_json::json!({
                    "plan_id": plan_id,
                    "contract": contract,
                }),
            )?;
            work_item_by_slice.insert(contract.id.clone(), item.id);
        }
        for contract in plan.slices() {
            for dependency in &contract.dependencies {
                transaction.execute(
                    "INSERT INTO work_item_dependencies (work_item_id, depends_on) VALUES (?1, ?2)",
                    [
                        &work_item_by_slice[&contract.id],
                        &work_item_by_slice[dependency],
                    ],
                )?;
            }
        }
        validate_persisted_dependencies(&transaction, plan_id)?;
        transaction.execute(
            "INSERT INTO plan_runtime
             (plan_id, budget_json, elapsed_ms, resume_count, last_error_fingerprint, repeated_error_count, updated_at)
             VALUES (?1, ?2, 0, 0, NULL, 0, ?3)",
            params![
                plan_id,
                serde_json::to_string(plan.budget())?,
                Utc::now().to_rfc3339()
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn add_work_item_dependency(
        &mut self,
        work_item_id: &str,
        depends_on: &str,
    ) -> anyhow::Result<()> {
        let transaction = self.transaction_with_immediate()?;
        let plan_id = vertical_plan_id(&transaction, work_item_id)?;
        if vertical_plan_id(&transaction, depends_on)? != plan_id {
            bail!("依赖不能跨计划或指向非垂直切片");
        }
        transaction.execute(
            "INSERT INTO work_item_dependencies (work_item_id, depends_on) VALUES (?1, ?2)",
            [work_item_id, depends_on],
        )?;
        validate_persisted_dependencies(&transaction, &plan_id)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn ensure_plan_runtime(
        &mut self,
        plan_id: &str,
        budget: &DagBudget,
    ) -> anyhow::Result<PlanRuntime> {
        self.connection.execute(
            "INSERT OR IGNORE INTO plan_runtime
             (plan_id, budget_json, elapsed_ms, resume_count, last_error_fingerprint, repeated_error_count, updated_at)
             VALUES (?1, ?2, 0, 0, NULL, 0, ?3)",
            params![
                plan_id,
                serde_json::to_string(budget)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        self.plan_runtime(plan_id)?
            .context("计划运行状态初始化失败")
    }

    pub fn plan_runtime(&self, plan_id: &str) -> anyhow::Result<Option<PlanRuntime>> {
        query_plan_runtime(&self.connection, plan_id)
    }

    pub fn add_plan_elapsed(
        &mut self,
        plan_id: &str,
        elapsed: Duration,
    ) -> anyhow::Result<PlanRuntime> {
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        self.connection.execute(
            "UPDATE plan_runtime SET elapsed_ms = MIN(elapsed_ms + ?2, 9223372036854775807),
             updated_at = ?3 WHERE plan_id = ?1",
            params![plan_id, elapsed_ms, Utc::now().to_rfc3339()],
        )?;
        self.plan_runtime(plan_id)?.context("计划运行状态不存在")
    }

    pub fn register_plan_resume(&mut self, plan_id: &str) -> anyhow::Result<PlanRuntime> {
        self.connection.execute(
            "UPDATE plan_runtime SET resume_count = resume_count + 1, updated_at = ?2
             WHERE plan_id = ?1",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        self.plan_runtime(plan_id)?.context("计划运行状态不存在")
    }

    pub fn record_plan_error(
        &mut self,
        plan_id: &str,
        fingerprint: &str,
    ) -> anyhow::Result<PlanRuntime> {
        let current = self.plan_runtime(plan_id)?.context("计划运行状态不存在")?;
        let repeated = if current.last_error_fingerprint.as_deref() == Some(fingerprint) {
            current.repeated_error_count.saturating_add(1)
        } else {
            1
        };
        self.connection.execute(
            "UPDATE plan_runtime SET last_error_fingerprint = ?2, repeated_error_count = ?3,
             updated_at = ?4 WHERE plan_id = ?1",
            params![plan_id, fingerprint, repeated, Utc::now().to_rfc3339()],
        )?;
        self.plan_runtime(plan_id)?.context("计划运行状态不存在")
    }

    pub fn clear_plan_error(&mut self, plan_id: &str) -> anyhow::Result<()> {
        self.connection.execute(
            "UPDATE plan_runtime SET last_error_fingerprint = NULL, repeated_error_count = 0,
             updated_at = ?2 WHERE plan_id = ?1",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn begin_runbook(
        &mut self,
        run_id: &str,
        manifest_hash: &str,
    ) -> anyhow::Result<std::collections::BTreeSet<String>> {
        let transaction = self.transaction_with_immediate()?;
        let existing = transaction
            .query_row(
                "SELECT manifest_hash FROM runbook_runs WHERE run_id = ?1",
                [run_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if existing
            .as_deref()
            .is_some_and(|hash| hash != manifest_hash)
        {
            bail!("Runbook ID 已对应不同执行清单；如需修改步骤请使用新 ID");
        }
        transaction.execute(
            "INSERT OR IGNORE INTO runbook_runs (run_id, manifest_hash, status, updated_at)
             VALUES (?1, ?2, 'running', ?3)",
            params![run_id, manifest_hash, Utc::now().to_rfc3339()],
        )?;
        transaction.execute(
            "UPDATE runbook_runs SET status = 'running', updated_at = ?2 WHERE run_id = ?1",
            params![run_id, Utc::now().to_rfc3339()],
        )?;
        let completed = transaction
            .prepare(
                "SELECT step_id FROM runbook_steps WHERE run_id = ?1 AND status = 'succeeded'",
            )?
            .query_map([run_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
        transaction.commit()?;
        Ok(completed)
    }

    pub fn record_runbook_step(
        &self,
        run_id: &str,
        result: &RunbookStepResult,
    ) -> anyhow::Result<()> {
        self.connection.execute(
            "INSERT INTO runbook_steps
             (run_id, step_id, status, attempt, exit_code, elapsed_ms, stdout_log, stderr_log, error, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(run_id, step_id) DO UPDATE SET
                 status = excluded.status,
                 attempt = runbook_steps.attempt + 1,
                 exit_code = excluded.exit_code,
                 elapsed_ms = excluded.elapsed_ms,
                 stdout_log = excluded.stdout_log,
                 stderr_log = excluded.stderr_log,
                 error = excluded.error,
                 updated_at = excluded.updated_at",
            params![
                run_id,
                result.id,
                runbook_status_str(&result.status),
                result.exit_code,
                result.elapsed_ms,
                result.stdout_log,
                result.stderr_log,
                result.error,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn runbook_steps(&self, run_id: &str) -> anyhow::Result<Vec<RunbookStepResult>> {
        let mut statement = self.connection.prepare(
            "SELECT step_id, status, attempt, exit_code, elapsed_ms, stdout_log, stderr_log, error
             FROM runbook_steps WHERE run_id = ?1 ORDER BY rowid",
        )?;
        let records = statement
            .query_map([run_id], |row| {
                Ok(RunbookStepResult {
                    id: row.get(0)?,
                    status: runbook_status_from_str(&row.get::<_, String>(1)?).map_err(
                        |error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                1,
                                rusqlite::types::Type::Text,
                                Box::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    error.to_string(),
                                )),
                            )
                        },
                    )?,
                    attempt: row.get(2)?,
                    exit_code: row.get(3)?,
                    elapsed_ms: row.get(4)?,
                    stdout_log: row.get(5)?,
                    stderr_log: row.get(6)?,
                    error: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(records)
    }

    pub fn finish_runbook(&self, run_id: &str, status: RunbookStatus) -> anyhow::Result<()> {
        self.connection.execute(
            "UPDATE runbook_runs SET status = ?2, updated_at = ?3 WHERE run_id = ?1",
            params![run_id, runbook_status_str(&status), Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn start_work_item_by_id(&mut self, id: &str) -> anyhow::Result<WorkItem> {
        let item = self.work_item(id)?;
        let ready = match item.status {
            WorkStatus::Pending => {
                self.transition_work_item(&item.id, item.version, WorkStatus::Ready)?
            }
            WorkStatus::Ready => item,
            _ => bail!("只有 Pending 或 Ready 切片可以开始执行"),
        };
        self.claim_work_item(
            &ready.id,
            ready.version,
            "lane-executor",
            Duration::from_secs(300),
        )
    }

    /// 当前计划中所有依赖均已成功的待执行切片。
    pub fn vertical_slice_frontier(&self, plan_id: &str) -> anyhow::Result<Vec<WorkItem>> {
        self.vertical_slice_ids(plan_id, true)
    }

    pub fn vertical_slice_items(&self, plan_id: &str) -> anyhow::Result<Vec<WorkItem>> {
        self.vertical_slice_ids(plan_id, false)
    }

    fn vertical_slice_ids(
        &self,
        plan_id: &str,
        frontier_only: bool,
    ) -> anyhow::Result<Vec<WorkItem>> {
        let frontier = if frontier_only {
            "AND w.status IN ('pending', 'ready')
             AND NOT EXISTS (
                 SELECT 1 FROM work_item_dependencies d
                 JOIN work_items parent ON parent.id = d.depends_on
                 WHERE d.work_item_id = w.id AND parent.status != 'succeeded'
             )"
        } else {
            ""
        };
        let sql = format!(
            "SELECT w.id FROM work_items w
             WHERE w.kind = 'vertical_slice' AND json_extract(w.input_json, '$.plan_id') = ?1
             {frontier} ORDER BY w.created_at"
        );
        let ids = self
            .connection
            .prepare(&sql)?
            .query_map([plan_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter().map(|id| self.work_item(&id)).collect()
    }

    pub fn retry_vertical_slice(&self, id: &str) -> anyhow::Result<WorkItem> {
        let changed = self.connection.execute(
            "UPDATE work_items
             SET status = 'ready', blocked_reason = NULL, assigned_worker = NULL, lease_expires_at = NULL,
                 version = version + 1, updated_at = ?2
             WHERE id = ?1 AND status IN ('failed', 'cancelled')",
            params![id, Utc::now().to_rfc3339()],
        )?;
        if changed != 1 {
            bail!("只有失败或取消的切片可以恢复");
        }
        self.work_item(id)
    }

    /// 按 Lane 找到未完成的原计划，并原子重开其中失败或取消的切片。
    ///
    /// 返回计划 ID 和实际重开的工作单 ID；Ready/Pending 切片保持原状，
    /// 因而进程在重开后崩溃也可以继续同一 DAG。
    pub fn retry_vertical_plan_for_lane(
        &mut self,
        lane_id: &str,
    ) -> anyhow::Result<Option<(String, Vec<String>)>> {
        let transaction = self.transaction_with_immediate()?;
        let plan_id = transaction
            .query_row(
                "SELECT json_extract(input_json, '$.plan_id') FROM work_items
                 WHERE lane_id = ?1 AND kind = 'vertical_slice'
                   AND status IN ('pending', 'ready', 'failed', 'needs_intervention', 'cancelled')
                 ORDER BY updated_at DESC LIMIT 1",
                [lane_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(plan_id) = plan_id else {
            return Ok(None);
        };

        let ids = transaction
            .prepare(
                "SELECT id FROM work_items
                 WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                 ORDER BY created_at",
            )?
            .query_map([&plan_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut items = Vec::with_capacity(ids.len());
        for id in &ids {
            let item = query_work_item(&transaction, id)?
                .with_context(|| format!("原计划工作单不存在：{id}"))?;
            items.push(item);
        }
        if items
            .iter()
            .any(|item| item.kind == "vertical_slice" && item.status == WorkStatus::Running)
        {
            bail!("原计划仍有运行中的切片，不能并发恢复");
        }
        if let Some(item) = items
            .iter()
            .find(|item| item.status == WorkStatus::NeedsIntervention)
        {
            bail!(
                "切片 {} 需要人工处理：{}",
                item.id,
                item.blocked_reason.as_deref().unwrap_or("未提供原因")
            );
        }
        let retry_ids = items
            .iter()
            .filter(|item| matches!(item.status, WorkStatus::Failed | WorkStatus::Cancelled))
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        let changed = transaction.execute(
            "UPDATE work_items
             SET status = 'ready', blocked_reason = NULL, assigned_worker = NULL, lease_expires_at = NULL,
                 version = version + 1, updated_at = ?2
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
               AND status IN ('failed', 'cancelled')",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        if changed != retry_ids.len() {
            bail!("原计划切片恢复数量发生变化，请重新读取状态");
        }
        transaction.execute(
            "UPDATE work_items SET status = 'pending', blocked_reason = NULL,
             version = version + 1, updated_at = ?2
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
               AND status = 'blocked'",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        transaction.commit()?;
        debug!(
            plan_id,
            lane_id,
            retry_count = retry_ids.len(),
            "原垂直切片 DAG 已恢复"
        );
        Ok(Some((plan_id, retry_ids)))
    }

    pub fn block_failed_dependents(&mut self, plan_id: &str) -> anyhow::Result<usize> {
        let transaction = self.transaction_with_immediate()?;
        let changed = block_failed_dependents_tx(&transaction, plan_id)?;
        transaction.commit()?;
        Ok(changed)
    }

    pub fn mark_plan_needs_intervention(
        &mut self,
        plan_id: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        let transaction = self.transaction_with_immediate()?;
        let target = transaction
            .query_row(
                "SELECT id, version FROM work_items
                 WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                   AND status IN ('failed', 'ready', 'pending')
                 ORDER BY CASE status WHEN 'failed' THEN 0 WHEN 'ready' THEN 1 ELSE 2 END,
                          created_at LIMIT 1",
                [plan_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
            )
            .optional()?;
        let Some(target) = target else {
            let already_marked = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_items
                 WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                   AND status = 'needs_intervention')",
                [plan_id],
                |row| row.get::<_, bool>(0),
            )?;
            if already_marked {
                block_failed_dependents_tx(&transaction, plan_id)?;
                transaction.commit()?;
                return Ok(());
            }
            bail!("没有可标记为需要人工处理的切片");
        };
        let changed = transaction.execute(
            "UPDATE work_items SET status = 'needs_intervention', blocked_reason = ?3,
             assigned_worker = NULL, lease_expires_at = NULL,
             version = version + 1, updated_at = ?4
             WHERE id = ?1 AND version = ?2",
            params![target.0, target.1, reason, Utc::now().to_rfc3339()],
        )?;
        if changed != 1 {
            bail!("标记需要人工处理时工作单版本冲突");
        }
        block_failed_dependents_tx(&transaction, plan_id)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn resolve_needs_intervention(
        &mut self,
        lane_id: &str,
        resolution: &str,
    ) -> anyhow::Result<WorkItem> {
        if resolution.trim().is_empty() {
            bail!("人工处理说明不能为空");
        }
        let transaction = self.transaction_with_immediate()?;
        let item = transaction
            .query_row(
                "SELECT id, lane_id, kind, status, input_json, result_json, blocked_reason,
                        assigned_worker, lease_expires_at, attempt, version, created_at, updated_at
                 FROM work_items WHERE lane_id = ?1 AND kind = 'vertical_slice'
                   AND status = 'needs_intervention'
                 ORDER BY updated_at DESC LIMIT 1",
                [lane_id],
                row_to_work_item,
            )
            .optional()?
            .context("该 Lane 没有需要人工处理的垂直切片")?;
        let previous = item.blocked_reason.as_deref().unwrap_or("未提供原因");
        let plan_id = vertical_plan_id(&transaction, &item.id)?;
        transaction.execute(
            "UPDATE work_items SET status = 'failed', blocked_reason = ?3,
             version = version + 1, updated_at = ?4
             WHERE id = ?1 AND version = ?2 AND status = 'needs_intervention'",
            params![
                item.id,
                item.version,
                format!("人工处理完成：{resolution}；原阻塞原因：{previous}"),
                Utc::now().to_rfc3339()
            ],
        )?;
        transaction.execute(
            "UPDATE plan_runtime SET last_error_fingerprint = NULL, repeated_error_count = 0,
             updated_at = ?2 WHERE plan_id = ?1",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        transaction.commit()?;
        self.work_item(&item.id)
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

    pub fn acquire_lane_lease(
        &mut self,
        lane_id: &str,
        lease: Duration,
    ) -> anyhow::Result<LaneLease> {
        self.acquire_lane_lease_with_heartbeat(lane_id, lease, true)
    }

    fn acquire_lane_lease_with_heartbeat(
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

    pub fn add_evidence(
        &self,
        work_item_id: &str,
        kind: &str,
        artifact_location: &str,
        content_hash: &str,
        description: &str,
    ) -> anyhow::Result<EvidenceRecord> {
        self.add_evidence_with_payload(
            work_item_id,
            kind,
            artifact_location,
            content_hash,
            description,
            None,
        )
    }

    pub fn add_evidence_with_payload(
        &self,
        work_item_id: &str,
        kind: &str,
        artifact_location: &str,
        content_hash: &str,
        description: &str,
        payload_json: Option<&str>,
    ) -> anyhow::Result<EvidenceRecord> {
        let evidence = EvidenceRecord {
            id: Uuid::new_v4().to_string(),
            work_item_id: work_item_id.to_owned(),
            kind: kind.to_owned(),
            artifact_location: artifact_location.to_owned(),
            content_hash: content_hash.to_owned(),
            description: description.to_owned(),
            payload_json: payload_json.map(str::to_owned),
            created_at: Utc::now(),
        };

        self.connection.execute(
            "INSERT INTO evidence
             (id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                evidence.id,
                evidence.work_item_id,
                evidence.kind,
                evidence.artifact_location,
                evidence.content_hash,
                evidence.description,
                evidence.payload_json,
                evidence.created_at.to_rfc3339()
            ],
        )?;

        Ok(evidence)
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

    pub fn evidence_for_work_item(
        &self,
        work_item_id: &str,
    ) -> anyhow::Result<Vec<EvidenceRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at
             FROM evidence WHERE work_item_id = ?1 ORDER BY created_at",
        )?;

        let records = statement
            .query_map([work_item_id], |row| {
                let created_at = row.get::<_, String>(7)?;
                let created_at = DateTime::parse_from_rfc3339(&created_at).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;

                Ok(EvidenceRecord {
                    id: row.get(0)?,
                    work_item_id: row.get(1)?,
                    kind: row.get(2)?,
                    artifact_location: row.get(3)?,
                    content_hash: row.get(4)?,
                    description: row.get(5)?,
                    payload_json: row.get(6)?,
                    created_at: created_at.with_timezone(&Utc),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(records)
    }

    pub fn delete_evidence_for_work_item(&self, work_item_id: &str) -> anyhow::Result<()> {
        self.connection.execute(
            "DELETE FROM evidence WHERE work_item_id = ?1",
            [work_item_id],
        )?;
        Ok(())
    }

    pub fn work_item(&self, id: &str) -> anyhow::Result<WorkItem> {
        query_work_item(&self.connection, id)?.with_context(|| format!("工作单不存在：{id}"))
    }

    pub fn save_execution_report(&self, report: &ExecutionReport) -> anyhow::Result<()> {
        let report_json = serde_json::to_string(report)?;
        let created_at = Utc::now();
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "INSERT INTO execution_reports (report_json, created_at) VALUES (?1, ?2)",
            params![report_json, created_at.to_rfc3339()],
        )?;
        let report_id = transaction.last_insert_rowid();
        efficiency::record_request_ledger(self, &transaction, report, report_id, created_at)?;
        transaction.execute(
            "DELETE FROM execution_reports
             WHERE id NOT IN (
                 SELECT id FROM execution_reports ORDER BY id DESC LIMIT 50
             )",
            [],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn latest_execution_report(&self) -> anyhow::Result<Option<ExecutionReport>> {
        let report_json = self
            .connection
            .query_row(
                "SELECT report_json FROM execution_reports ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        report_json
            .map(|json| serde_json::from_str(&json).context("执行报告 JSON 已损坏"))
            .transpose()
    }

    pub fn execution_report_count(&self) -> anyhow::Result<u64> {
        Ok(self
            .connection
            .query_row("SELECT COUNT(*) FROM execution_reports", [], |row| {
                row.get(0)
            })?)
    }

    pub fn execution_reports(
        &self,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<StoredExecutionReport>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let mut statement = self.connection.prepare(
            "SELECT id, report_json, created_at FROM execution_reports
             ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = statement
            .query_map(params![limit, offset], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        rows.into_iter()
            .map(|(id, report_json, created_at)| {
                let report = serde_json::from_str(&report_json)
                    .with_context(|| format!("执行报告 #{id} JSON 已损坏"))?;
                let created_at = DateTime::parse_from_rfc3339(&created_at)
                    .with_context(|| format!("执行报告 #{id} 时间格式已损坏"))?
                    .with_timezone(&Utc);
                Ok(StoredExecutionReport {
                    id,
                    created_at,
                    report,
                })
            })
            .collect()
    }

    pub(crate) fn transaction_with_immediate(&mut self) -> anyhow::Result<Transaction<'_>> {
        Ok(self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?)
    }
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

fn insert_lane(connection: &Connection, objective: &str) -> anyhow::Result<LaneRecord> {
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

fn block_failed_dependents_tx(connection: &Connection, plan_id: &str) -> anyhow::Result<usize> {
    let changed = connection.execute(
        "WITH RECURSIVE descendants(id) AS (
             SELECT id FROM work_items
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
               AND status IN ('failed', 'needs_intervention')
             UNION
             SELECT d.work_item_id FROM work_item_dependencies d
             JOIN descendants parent ON d.depends_on = parent.id
         )
         UPDATE work_items SET status = 'blocked',
             blocked_reason = COALESCE(blocked_reason, '上游切片失败或需要人工处理'),
             assigned_worker = NULL, lease_expires_at = NULL,
             version = version + 1, updated_at = ?2
         WHERE id IN (SELECT id FROM descendants)
           AND status IN ('pending', 'ready', 'blocked')",
        params![plan_id, Utc::now().to_rfc3339()],
    )?;
    Ok(changed)
}

fn runbook_status_str(status: &RunbookStatus) -> &'static str {
    match status {
        RunbookStatus::Running => "running",
        RunbookStatus::Succeeded => "succeeded",
        RunbookStatus::Failed => "failed",
        RunbookStatus::Cancelled => "cancelled",
    }
}

fn runbook_status_from_str(value: &str) -> anyhow::Result<RunbookStatus> {
    match value {
        "running" => Ok(RunbookStatus::Running),
        "succeeded" => Ok(RunbookStatus::Succeeded),
        "failed" => Ok(RunbookStatus::Failed),
        "cancelled" => Ok(RunbookStatus::Cancelled),
        _ => bail!("未知 Runbook 状态：{value}"),
    }
}

fn query_plan_runtime(
    connection: &Connection,
    plan_id: &str,
) -> anyhow::Result<Option<PlanRuntime>> {
    let row = connection
        .query_row(
            "SELECT budget_json, elapsed_ms, resume_count, last_error_fingerprint,
                    repeated_error_count FROM plan_runtime WHERE plan_id = ?1",
            [plan_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, u32>(4)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(budget, elapsed_ms, resume_count, fingerprint, repeated)| {
            Ok(PlanRuntime {
                plan_id: plan_id.to_owned(),
                budget: serde_json::from_str(&budget).context("计划预算 JSON 已损坏")?,
                elapsed_ms: u64::try_from(elapsed_ms).unwrap_or(u64::MAX),
                resume_count,
                last_error_fingerprint: fingerprint,
                repeated_error_count: repeated,
            })
        },
    )
    .transpose()
}

fn vertical_plan_id(connection: &Connection, work_item_id: &str) -> anyhow::Result<String> {
    connection
        .query_row(
            "SELECT json_extract(input_json, '$.plan_id') FROM work_items
             WHERE id = ?1 AND kind = 'vertical_slice'",
            [work_item_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .context("垂直切片工作单不存在")
}

fn validate_persisted_dependencies(connection: &Connection, plan_id: &str) -> anyhow::Result<()> {
    let ids = connection
        .prepare(
            "SELECT id FROM work_items
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1",
        )?
        .query_map([plan_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
    if ids.is_empty() {
        bail!("计划 {plan_id} 没有垂直切片");
    }
    let mut dependencies = std::collections::BTreeMap::<String, Vec<String>>::new();
    let mut statement = connection.prepare(
        "SELECT d.work_item_id, d.depends_on FROM work_item_dependencies d
         JOIN work_items w ON w.id = d.work_item_id
         WHERE w.kind = 'vertical_slice' AND json_extract(w.input_json, '$.plan_id') = ?1",
    )?;
    let rows = statement.query_map([plan_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (work_item_id, depends_on) = row?;
        if work_item_id == depends_on || !ids.contains(&depends_on) {
            bail!("工作单 {work_item_id} 存在自依赖、跨计划或未知依赖 {depends_on}");
        }
        dependencies
            .entry(work_item_id)
            .or_default()
            .push(depends_on);
    }
    let mut visiting = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    for id in ids {
        visit_persisted_dependency(&id, &dependencies, &mut visiting, &mut visited)?;
    }
    Ok(())
}

fn visit_persisted_dependency(
    id: &str,
    dependencies: &std::collections::BTreeMap<String, Vec<String>>,
    visiting: &mut std::collections::BTreeSet<String>,
    visited: &mut std::collections::BTreeSet<String>,
) -> anyhow::Result<()> {
    if visited.contains(id) {
        return Ok(());
    }
    if !visiting.insert(id.to_owned()) {
        bail!("工作单依赖存在环：{id}");
    }
    for dependency in dependencies.get(id).into_iter().flatten() {
        visit_persisted_dependency(dependency, dependencies, visiting, visited)?;
    }
    visiting.remove(id);
    visited.insert(id.to_owned());
    Ok(())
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
