use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use tracing::debug;
use uuid::Uuid;

use crate::work::WorkStore;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscussionStatus {
    Discussing,
    Investigating,
    ProposalReady,
    AwaitingConfirmation,
    Paused,
    Archived,
}

impl DiscussionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discussing => "discussing",
            Self::Investigating => "investigating",
            Self::ProposalReady => "proposal_ready",
            Self::AwaitingConfirmation => "awaiting_confirmation",
            Self::Paused => "paused",
            Self::Archived => "archived",
        }
    }

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "discussing" => Ok(Self::Discussing),
            "investigating" => Ok(Self::Investigating),
            "proposal_ready" => Ok(Self::ProposalReady),
            "awaiting_confirmation" => Ok(Self::AwaitingConfirmation),
            "paused" => Ok(Self::Paused),
            "archived" => Ok(Self::Archived),
            _ => bail!("未知 DiscussionStatus：{value}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalAction {
    NewLane,
    ContinueLane,
}

impl ProposalAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::NewLane => "new_lane",
            Self::ContinueLane => "continue_lane",
        }
    }

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "new_lane" => Ok(Self::NewLane),
            "continue_lane" => Ok(Self::ContinueLane),
            _ => bail!("未知 ProposalAction：{value}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalStatus {
    Pending,
    Accepted,
    Rejected,
    Expired,
}

impl ProposalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "expired" => Ok(Self::Expired),
            _ => bail!("未知 ProposalStatus：{value}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiscussionRecord {
    pub id: String,
    pub topic: String,
    pub status: DiscussionStatus,
    pub summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    UserInput,
    Investigation,
    AssistantAnalysis,
    ExecutionSummary,
}

impl NoteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserInput => "user_input",
            Self::Investigation => "investigation",
            Self::AssistantAnalysis => "assistant_analysis",
            Self::ExecutionSummary => "execution_summary",
        }
    }

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value {
            "user_input" => Ok(Self::UserInput),
            "investigation" => Ok(Self::Investigation),
            "assistant_analysis" => Ok(Self::AssistantAnalysis),
            "execution_summary" => Ok(Self::ExecutionSummary),
            _ => bail!("未知 NoteKind：{value}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct NewNote {
    pub kind: NoteKind,
    pub title: String,
    pub facts: Vec<String>,
    pub content: String,
    pub sources: Vec<String>,
    pub open_questions: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct NoteRecord {
    pub id: String,
    pub discussion_id: String,
    pub version: u64,
    pub kind: NoteKind,
    pub title: String,
    pub facts: Vec<String>,
    pub content: String,
    pub sources: Vec<String>,
    pub open_questions: Vec<String>,
    pub content_hash: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalTarget {
    pub proposal_id: String,
    pub version: u64,
    pub objective: String,
    pub execution_input: String,
    pub content_hash: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct ProposalRecord {
    pub id: String,
    pub discussion_id: String,
    pub action: ProposalAction,
    pub target_lane_id: Option<String>,
    pub task_class: String,
    pub status: ProposalStatus,
    pub content_hash: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
}

pub(crate) fn migrate(connection: &Connection) -> anyhow::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS discussions (
            id TEXT PRIMARY KEY,
            topic TEXT NOT NULL,
            status TEXT NOT NULL,
            summary TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS notes (
            id TEXT PRIMARY KEY,
            discussion_id TEXT NOT NULL REFERENCES discussions(id),
            version INTEGER NOT NULL,
            content TEXT NOT NULL,
            sources_json TEXT NOT NULL,
            open_questions_json TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            created_at TEXT NOT NULL,
            UNIQUE(discussion_id, version)
        );
        CREATE TABLE IF NOT EXISTS proposals (
            id TEXT PRIMARY KEY,
            discussion_id TEXT NOT NULL REFERENCES discussions(id),
            action TEXT NOT NULL,
            target_lane_id TEXT,
            task_class TEXT NOT NULL,
            status TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            created_at TEXT NOT NULL,
            expires_at TEXT
        );
        CREATE TABLE IF NOT EXISTS proposal_targets (
            proposal_id TEXT PRIMARY KEY REFERENCES proposals(id) ON DELETE CASCADE,
            version INTEGER NOT NULL,
            objective TEXT NOT NULL,
            execution_input TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        PRAGMA user_version = 6;",
    )?;
    ensure_column(
        connection,
        "notes",
        "kind",
        "TEXT NOT NULL DEFAULT 'investigation'",
    )?;
    ensure_column(connection, "notes", "title", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(
        connection,
        "notes",
        "facts_json",
        "TEXT NOT NULL DEFAULT '[]'",
    )?;

    // 为结构化升级前的记录补齐可读标题和事实，避免旧笔记迁移后信息缺失。
    connection.execute("UPDATE notes SET title = '讨论笔记' WHERE title = ''", [])?;
    connection.execute(
        "UPDATE notes SET facts_json = json_array(content) WHERE facts_json = '[]'",
        [],
    )?;
    Ok(())
}

fn ensure_column(
    connection: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> anyhow::Result<()> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let exists = columns.iter().any(|name| name == column);

    if !exists {
        connection.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )?;
    }
    Ok(())
}

impl WorkStore {
    pub fn create_discussion(&self, topic: &str) -> anyhow::Result<DiscussionRecord> {
        if topic.trim().is_empty() {
            bail!("讨论主题不能为空");
        }

        let now = Utc::now();
        let discussion = DiscussionRecord {
            id: Uuid::new_v4().to_string(),
            topic: topic.to_owned(),
            status: DiscussionStatus::Discussing,
            summary: None,
            created_at: now,
            updated_at: now,
        };

        self.connection.execute(
            "INSERT INTO discussions (id, topic, status, summary, created_at, updated_at)
             VALUES (?1, ?2, 'discussing', NULL, ?3, ?3)",
            params![discussion.id, discussion.topic, now.to_rfc3339()],
        )?;
        Ok(discussion)
    }

    pub fn add_note(
        &self,
        discussion_id: &str,
        content: &str,
        sources: Vec<String>,
        open_questions: Vec<String>,
    ) -> anyhow::Result<NoteRecord> {
        self.add_structured_note(
            discussion_id,
            NewNote {
                kind: NoteKind::Investigation,
                title: "讨论笔记".to_owned(),
                facts: Vec::new(),
                content: content.to_owned(),
                sources,
                open_questions,
            },
        )
    }

    pub fn add_structured_note(
        &self,
        discussion_id: &str,
        note: NewNote,
    ) -> anyhow::Result<NoteRecord> {
        let NewNote {
            kind,
            title,
            facts,
            content,
            sources,
            open_questions,
        } = note;

        if content.trim().is_empty() {
            bail!("笔记内容不能为空");
        }

        let discussion = self.discussion(discussion_id)?;
        if discussion.status == DiscussionStatus::Archived {
            bail!("已归档讨论不能继续添加笔记");
        }

        let version: u64 = self.connection.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM notes WHERE discussion_id = ?1",
            [discussion_id],
            |row| row.get(0),
        )?;
        let note = NoteRecord {
            id: Uuid::new_v4().to_string(),
            discussion_id: discussion_id.to_owned(),
            version,
            kind,
            title: title.to_owned(),
            facts,
            content: content.to_owned(),
            content_hash: hash_text(&content),
            sources,
            open_questions,
            created_at: Utc::now(),
        };

        self.connection.execute(
            "INSERT INTO notes
             (id, discussion_id, version, kind, title, facts_json, content,
              sources_json, open_questions_json, content_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                note.id,
                note.discussion_id,
                note.version,
                note.kind.as_str(),
                note.title,
                serde_json::to_string(&note.facts)?,
                note.content,
                serde_json::to_string(&note.sources)?,
                serde_json::to_string(&note.open_questions)?,
                note.content_hash,
                note.created_at.to_rfc3339()
            ],
        )?;
        self.connection.execute(
            "UPDATE discussions SET status = 'investigating', updated_at = ?2
             WHERE id = ?1 AND status IN ('discussing', 'investigating')",
            params![discussion_id, Utc::now().to_rfc3339()],
        )?;
        Ok(note)
    }

    pub fn notes_for_discussion(&self, discussion_id: &str) -> anyhow::Result<Vec<NoteRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT id, discussion_id, version, kind, title, facts_json, content,
                    sources_json, open_questions_json, content_hash, created_at
             FROM notes WHERE discussion_id = ?1 ORDER BY version",
        )?;

        let notes = statement
            .query_map([discussion_id], |row| {
                let created_at = row.get::<_, String>(10)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    created_at,
                ))
            })?
            .map(|row| {
                let (
                    id,
                    discussion_id,
                    version,
                    kind,
                    title,
                    facts,
                    content,
                    sources,
                    questions,
                    created_at,
                ) = row?;
                Ok(NoteRecord {
                    id,
                    discussion_id,
                    version,
                    kind: NoteKind::from_str(&kind)?,
                    title,
                    facts: serde_json::from_str(&facts)?,
                    content_hash: hash_text(&content),
                    content,
                    sources: serde_json::from_str(&sources)?,
                    open_questions: serde_json::from_str(&questions)?,
                    created_at: DateTime::parse_from_rfc3339(&created_at)
                        .with_context(|| format!("无法解析笔记时间：{created_at}"))?
                        .with_timezone(&Utc),
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        Ok(notes)
    }

    pub fn create_proposal(
        &self,
        discussion_id: &str,
        action: ProposalAction,
        target_lane_id: Option<String>,
        task_class: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<ProposalRecord> {
        let discussion = self.discussion(discussion_id)?;
        if discussion.status == DiscussionStatus::Archived {
            bail!("已归档讨论不能创建提案");
        }
        if discussion.status == DiscussionStatus::AwaitingConfirmation {
            bail!("已有待确认提案，不能重复创建");
        }
        if action == ProposalAction::ContinueLane
            && target_lane_id.as_deref().unwrap_or("").is_empty()
        {
            bail!("继续 Lane 的提案必须提供 target_lane_id");
        }

        let content_hash = hash_text(
            &serde_json::json!({
                "discussion_id": discussion_id,
                "action": action.as_str(),
                "target_lane_id": target_lane_id,
                "task_class": task_class,
            })
            .to_string(),
        );
        let proposal = ProposalRecord {
            id: Uuid::new_v4().to_string(),
            discussion_id: discussion_id.to_owned(),
            action,
            target_lane_id,
            task_class: task_class.to_owned(),
            status: ProposalStatus::Pending,
            content_hash,
            created_at: Utc::now(),
            expires_at,
        };

        self.connection.execute(
            "INSERT INTO proposals
             (id, discussion_id, action, target_lane_id, task_class,
              status, content_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7, ?8)",
            params![
                proposal.id,
                proposal.discussion_id,
                proposal.action.as_str(),
                proposal.target_lane_id,
                proposal.task_class,
                proposal.content_hash,
                proposal.created_at.to_rfc3339(),
                proposal.expires_at.map(|date| date.to_rfc3339())
            ],
        )?;
        self.connection.execute(
            "UPDATE discussions SET status = 'awaiting_confirmation', updated_at = ?2 WHERE id = ?1",
            params![discussion_id, Utc::now().to_rfc3339()],
        )?;
        Ok(proposal)
    }

    pub fn initialize_proposal_target(
        &mut self,
        proposal_id: &str,
        _objective: &str,
        _execution_input: &str,
    ) -> anyhow::Result<ProposalTarget> {
        // 目标和输入由权威讨论笔记合成，避免外部绕过版本与哈希。
        self.refresh_proposal_target(proposal_id)
    }

    /// 根据当前讨论笔记生成最新执行版本；内容未变化时复用原版本。
    pub fn refresh_proposal_target(&mut self, proposal_id: &str) -> anyhow::Result<ProposalTarget> {
        let proposal = self.proposal(proposal_id)?;
        let discussion = self.discussion(&proposal.discussion_id)?;
        let notes = self.notes_for_discussion(&discussion.id)?;
        let execution_input = compose_execution_input(&notes)?;
        let content_hash = hash_text(
            &serde_json::json!({
                "action": proposal.action.as_str(),
                "target_lane_id": proposal.target_lane_id,
                "objective": discussion.topic,
                "execution_input": execution_input,
            })
            .to_string(),
        );
        let current = self.find_proposal_target(proposal_id)?;
        if let Some(ref current) = current
            && current.content_hash == content_hash
        {
            return Ok(current.clone());
        }

        let target = ProposalTarget {
            proposal_id: proposal_id.to_owned(),
            version: current.map(|target| target.version + 1).unwrap_or(1),
            objective: discussion.topic.clone(),
            execution_input,
            content_hash,
            updated_at: Utc::now(),
        };
        let transaction = self.transaction_with_immediate()?;
        transaction.execute(
            "INSERT INTO proposal_targets
             (proposal_id, version, objective, execution_input, content_hash, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(proposal_id) DO UPDATE SET
                 version = excluded.version,
                 objective = excluded.objective,
                 execution_input = excluded.execution_input,
                 content_hash = excluded.content_hash,
                 updated_at = excluded.updated_at",
            params![
                target.proposal_id,
                target.version,
                target.objective,
                target.execution_input,
                target.content_hash,
                target.updated_at.to_rfc3339()
            ],
        )?;
        transaction.execute(
            "UPDATE proposals SET content_hash = ?2 WHERE id = ?1",
            params![proposal_id, target.content_hash],
        )?;
        transaction.commit()?;
        debug!(
            proposal_id,
            version = target.version,
            "提案执行目标版本已更新"
        );
        Ok(target)
    }

    pub fn proposal_target(&self, proposal_id: &str) -> anyhow::Result<ProposalTarget> {
        if let Some(target) = self.find_proposal_target(proposal_id)? {
            return Ok(target);
        }
        // 兼容旧提案：读取时只合成视图，不在界面渲染过程中写数据库。
        let proposal = self.proposal(proposal_id)?;
        let discussion = self.discussion(&proposal.discussion_id)?;
        let execution_input = compose_execution_input(&self.notes_for_discussion(&discussion.id)?)?;
        let content_hash = hash_text(
            &serde_json::json!({
                "action": proposal.action.as_str(),
                "target_lane_id": proposal.target_lane_id,
                "objective": discussion.topic,
                "execution_input": execution_input,
            })
            .to_string(),
        );
        Ok(ProposalTarget {
            proposal_id: proposal_id.to_owned(),
            version: 1,
            objective: discussion.topic,
            execution_input,
            content_hash,
            updated_at: proposal.created_at,
        })
    }

    fn find_proposal_target(&self, proposal_id: &str) -> anyhow::Result<Option<ProposalTarget>> {
        self.connection
            .query_row(
                "SELECT proposal_id, version, objective, execution_input, content_hash, updated_at
                 FROM proposal_targets WHERE proposal_id = ?1",
                [proposal_id],
                |row| {
                    let updated_at = row.get::<_, String>(5)?;
                    Ok(ProposalTarget {
                        proposal_id: row.get(0)?,
                        version: row.get(1)?,
                        objective: row.get(2)?,
                        execution_input: row.get(3)?,
                        content_hash: row.get(4)?,
                        updated_at: DateTime::parse_from_rfc3339(&updated_at)
                            .map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    5,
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

    pub fn confirm_proposal(
        &self,
        proposal_id: &str,
        expected_hash: &str,
    ) -> anyhow::Result<ProposalRecord> {
        let proposal = self.proposal(proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            bail!("提案当前状态不允许确认：{}", proposal.status.as_str());
        }
        if proposal.content_hash != expected_hash {
            bail!("提案内容已变化，旧确认无效");
        }
        if proposal
            .expires_at
            .is_some_and(|expires| expires <= Utc::now())
        {
            self.expire_proposal(proposal_id)?;
            bail!("提案已超时，不能视为用户已确认");
        }

        self.connection.execute(
            "UPDATE proposals SET status = 'accepted' WHERE id = ?1",
            [proposal_id],
        )?;
        self.connection.execute(
            "UPDATE discussions SET status = 'proposal_ready', updated_at = ?2 WHERE id = ?1",
            params![proposal.discussion_id, Utc::now().to_rfc3339()],
        )?;
        self.proposal(proposal_id)
    }

    /// 用户跳开话题时暂停讨论，并使未确认提案失效，而不是视为默认同意。
    pub fn pause_discussion(&self, discussion_id: &str) -> anyhow::Result<()> {
        self.connection.execute(
            "UPDATE proposals SET status = 'expired'
             WHERE discussion_id = ?1 AND status = 'pending'",
            [discussion_id],
        )?;
        self.connection.execute(
            "UPDATE discussions SET status = 'paused', updated_at = ?2 WHERE id = ?1",
            params![discussion_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// 只有笔记已持久化后，才允许将讨论归档为概要。
    pub fn compact_discussion(&self, discussion_id: &str, summary: &str) -> anyhow::Result<()> {
        if summary.trim().is_empty() {
            bail!("讨论概要不能为空");
        }

        let note_count: usize = self.connection.query_row(
            "SELECT COUNT(*) FROM notes WHERE discussion_id = ?1",
            [discussion_id],
            |row| row.get(0),
        )?;
        if note_count == 0 {
            bail!("尚未保存任何笔记，不能压缩讨论");
        }

        self.connection.execute(
            "UPDATE discussions SET status = 'archived', summary = ?2, updated_at = ?3 WHERE id = ?1",
            params![discussion_id, summary, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn discussion(&self, id: &str) -> anyhow::Result<DiscussionRecord> {
        let (topic, status, summary, created_at, updated_at) = self
            .connection
            .query_row(
                "SELECT topic, status, summary, created_at, updated_at FROM discussions WHERE id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .with_context(|| format!("讨论不存在：{id}"))?;

        Ok(DiscussionRecord {
            id: id.to_owned(),
            topic,
            status: DiscussionStatus::from_str(&status)?,
            summary,
            created_at: DateTime::parse_from_rfc3339(&created_at)?.with_timezone(&Utc),
            updated_at: DateTime::parse_from_rfc3339(&updated_at)?.with_timezone(&Utc),
        })
    }

    pub fn proposal(&self, id: &str) -> anyhow::Result<ProposalRecord> {
        let (
            discussion_id,
            action,
            target_lane_id,
            task_class,
            status,
            content_hash,
            created_at,
            expires_at,
        ) = self
            .connection
            .query_row(
                "SELECT discussion_id, action, target_lane_id, task_class,
                        status, content_hash, created_at, expires_at
                 FROM proposals WHERE id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .with_context(|| format!("提案不存在：{id}"))?;

        Ok(ProposalRecord {
            id: id.to_owned(),
            discussion_id,
            action: ProposalAction::from_str(&action)?,
            target_lane_id,
            task_class,
            status: ProposalStatus::from_str(&status)?,
            content_hash,
            created_at: DateTime::parse_from_rfc3339(&created_at)?.with_timezone(&Utc),
            expires_at: expires_at
                .map(|date| {
                    DateTime::parse_from_rfc3339(&date).map(|value| value.with_timezone(&Utc))
                })
                .transpose()?,
        })
    }

    /// 讨论仍在活跃推进时延长确认窗口，避免用户被迫在讨论中接受方案。
    pub fn renew_proposal(
        &self,
        proposal_id: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<()> {
        let proposal = self.proposal(proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            bail!("只有待确认提案可以延长确认时间");
        }

        self.connection.execute(
            "UPDATE proposals SET expires_at = ?2 WHERE id = ?1",
            params![proposal_id, expires_at.map(|date| date.to_rfc3339())],
        )?;
        self.connection.execute(
            "UPDATE discussions SET updated_at = ?2 WHERE id = ?1",
            params![proposal.discussion_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn list_discussions(&self) -> anyhow::Result<Vec<DiscussionRecord>> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM discussions ORDER BY updated_at DESC")?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        ids.into_iter().map(|id| self.discussion(&id)).collect()
    }

    pub fn proposals_for_discussion(
        &self,
        discussion_id: &str,
    ) -> anyhow::Result<Vec<ProposalRecord>> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM proposals WHERE discussion_id = ?1 ORDER BY created_at")?;
        let ids = statement
            .query_map([discussion_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        ids.into_iter().map(|id| self.proposal(&id)).collect()
    }

    pub fn pending_proposals(&self) -> anyhow::Result<Vec<ProposalRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT id FROM proposals WHERE status = 'pending' ORDER BY created_at DESC",
        )?;

        let proposals = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        proposals.into_iter().map(|id| self.proposal(&id)).collect()
    }

    pub fn reject_proposal(&self, proposal_id: &str) -> anyhow::Result<()> {
        let proposal = self.proposal(proposal_id)?;
        self.connection.execute(
            "UPDATE proposals SET status = 'rejected' WHERE id = ?1",
            [proposal_id],
        )?;
        self.connection.execute(
            "UPDATE discussions SET status = 'paused', updated_at = ?2 WHERE id = ?1",
            params![proposal.discussion_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    fn expire_proposal(&self, proposal_id: &str) -> anyhow::Result<()> {
        self.connection.execute(
            "UPDATE proposals SET status = 'expired' WHERE id = ?1",
            [proposal_id],
        )?;
        Ok(())
    }
}

fn compose_execution_input(notes: &[NoteRecord]) -> anyhow::Result<String> {
    let original = notes
        .first()
        .map(|note| note.content.as_str())
        .context("提案缺少原始用户输入")?;
    if notes.len() == 1 {
        return Ok(original.to_owned());
    }

    let revisions = notes
        .iter()
        .skip(1)
        .map(|note| format!("## v{} {}\n{}", note.version, note.title, note.content))
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(format!(
        "原始用户目标：\n{original}\n\n\
         按时间顺序排列的补充、修订与方案讨论：\n{revisions}\n\n\
         执行时必须综合全部修订，以最新讨论形成的约束为准；不得只执行最初输入。"
    ))
}

fn hash_text(text: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn discussion_notes_and_confirmation_are_persisted() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("add 是否需要溢出测试")?;
        let note = store.add_note(
            &discussion.id,
            "实现正确，但尚未验证溢出边界",
            vec!["src/lib.rs".to_owned()],
            vec!["需要哪些溢出用例？".to_owned()],
        )?;
        assert_eq!(note.version, 1);

        let proposal = store.create_proposal(
            &discussion.id,
            ProposalAction::NewLane,
            None,
            "code_change",
            Some(Utc::now() + Duration::from_secs(60)),
        )?;
        assert_eq!(proposal.status, ProposalStatus::Pending);

        let confirmed = store.confirm_proposal(&proposal.id, &proposal.content_hash)?;
        assert_eq!(confirmed.status, ProposalStatus::Accepted);
        assert_eq!(
            store.discussion(&discussion.id)?.status,
            DiscussionStatus::ProposalReady
        );
        Ok(())
    }

    #[test]
    fn timeout_and_topic_jump_never_mean_confirmation() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("确认规则")?;
        let expired = store.create_proposal(
            &discussion.id,
            ProposalAction::NewLane,
            None,
            "code_change",
            Some(Utc::now() - Duration::from_secs(1)),
        )?;

        assert!(
            store
                .confirm_proposal(&expired.id, &expired.content_hash)
                .is_err()
        );
        assert_eq!(store.proposal(&expired.id)?.status, ProposalStatus::Expired);

        let second = store.create_discussion("跳话题规则")?;
        let proposal = store.create_proposal(
            &second.id,
            ProposalAction::NewLane,
            None,
            "code_change",
            None,
        )?;
        store.pause_discussion(&second.id)?;

        assert_eq!(
            store.proposal(&proposal.id)?.status,
            ProposalStatus::Expired
        );
        assert_eq!(
            store.discussion(&second.id)?.status,
            DiscussionStatus::Paused
        );
        Ok(())
    }

    #[test]
    fn discussion_is_compacted_only_after_notes_exist() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("先保存后压缩")?;

        assert!(store.compact_discussion(&discussion.id, "概要").is_err());
        store.add_note(
            &discussion.id,
            "已确认事实",
            vec!["journal:1".into()],
            vec![],
        )?;
        store.compact_discussion(&discussion.id, "讨论概要＋笔记索引")?;

        let archived = store.discussion(&discussion.id)?;
        assert_eq!(archived.status, DiscussionStatus::Archived);
        assert_eq!(archived.summary.as_deref(), Some("讨论概要＋笔记索引"));
        assert_eq!(store.notes_for_discussion(&discussion.id)?.len(), 1);
        Ok(())
    }

    #[test]
    fn proposal_target_tracks_latest_revision_and_invalidates_old_hash() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("实现配置热重载")?;
        store.add_structured_note(
            &discussion.id,
            NewNote {
                kind: NoteKind::UserInput,
                title: "原始用户目标".to_owned(),
                facts: vec!["实现热重载".to_owned()],
                content: "实现配置热重载".to_owned(),
                sources: vec!["user_input".to_owned()],
                open_questions: Vec::new(),
            },
        )?;
        let proposal = store.create_proposal(
            &discussion.id,
            ProposalAction::NewLane,
            None,
            "code_change",
            None,
        )?;
        let first =
            store.initialize_proposal_target(&proposal.id, &discussion.topic, "实现配置热重载")?;
        assert_eq!(first.version, 1);

        store.add_structured_note(
            &discussion.id,
            NewNote {
                kind: NoteKind::UserInput,
                title: "用户补充讨论".to_owned(),
                facts: vec!["不要修改公开接口".to_owned()],
                content: "只修改实现，不要修改公开接口".to_owned(),
                sources: vec!["user_input".to_owned()],
                open_questions: Vec::new(),
            },
        )?;
        let second = store.refresh_proposal_target(&proposal.id)?;
        assert_eq!(second.version, 2);
        assert_ne!(first.content_hash, second.content_hash);
        assert!(second.execution_input.contains("不要修改公开接口"));
        assert!(
            store
                .confirm_proposal(&proposal.id, &first.content_hash)
                .is_err()
        );
        store.confirm_proposal(&proposal.id, &second.content_hash)?;
        let unchanged = store.refresh_proposal_target(&proposal.id)?;
        assert_eq!(unchanged.version, 2);
        Ok(())
    }
}
