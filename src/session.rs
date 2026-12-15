use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::model::Message;

/// 写入 JSONL 的本地事件。
///
/// 时间和序号属于本地存储协议，不属于模型消息协议，
/// 因此包装在 Message 外部。
#[derive(Serialize, Deserialize)]
struct SessionEvent {
    seq: u64,
    recorded_at: DateTime<Utc>,
    message: Message,
}

/// 兼容旧版会话：早期 JSONL 每行直接保存 Message。
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredRecord {
    Event(SessionEvent),
    LegacyMessage(Message),
}

/// 一个已打开的会话及其持久化状态。
pub struct Session {
    path: PathBuf,
    messages: Vec<Message>,
    next_seq: u64,
}

impl Session {
    /// 当前会话文件路径，用于列表中标记活动会话。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 加载已有会话，或者创建包含系统消息的新会话。
    pub fn load_or_create(path: &Path, system_prompt: &str) -> anyhow::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mut messages = Vec::new();
                let mut next_seq = 0;

                for (index, line) in text.lines().enumerate() {
                    if line.trim().is_empty() {
                        continue;
                    }

                    let record: StoredRecord = serde_json::from_str(line)
                        .with_context(|| format!("会话文件第 {} 行不是有效记录", index + 1))?;

                    match record {
                        StoredRecord::Event(event) => {
                            // 即使事件序号不连续，也从已知最大序号之后继续。
                            next_seq = next_seq.max(event.seq + 1);
                            messages.push(event.message);
                        }
                        StoredRecord::LegacyMessage(message) => {
                            // 旧记录没有序号，按现有消息数量推进新序号。
                            // 不重写旧行，新的记录会使用带时间的格式。
                            next_seq += 1;
                            messages.push(message);
                        }
                    }
                }

                if messages.is_empty() {
                    bail!("已有会话文件为空：{}", path.display());
                }

                Ok(Self {
                    path: path.to_path_buf(),
                    messages,
                    next_seq,
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut session = Self {
                    path: path.to_path_buf(),
                    messages: vec![Message::text("system", system_prompt)],
                    next_seq: 0,
                };

                // 立即保存系统消息。
                session.commit(0)?;

                Ok(session)
            }
            Err(error) => {
                Err(error).with_context(|| format!("无法读取会话文件：{}", path.display()))
            }
        }
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn messages_mut(&mut self) -> &mut Vec<Message> {
        &mut self.messages
    }

    /// 保存 checkpoint 之后新增的消息。
    ///
    /// 只有内存中的完整轮次成功后，main 才应调用此方法。
    pub fn commit(&mut self, checkpoint: usize) -> anyhow::Result<()> {
        if checkpoint > self.messages.len() {
            bail!("会话 checkpoint 超出消息历史长度");
        }

        let new_messages = &self.messages[checkpoint..];

        if new_messages.is_empty() {
            return Ok(());
        }

        let mut bytes = Vec::new();
        let mut seq = self.next_seq;

        for message in new_messages {
            let event = SessionEvent {
                seq,
                recorded_at: Utc::now(),
                message: message.clone(),
            };

            serde_json::to_writer(&mut bytes, &event).context("无法序列化会话事件")?;

            bytes.push(b'\n');
            seq += 1;
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("无法打开会话文件：{}", self.path.display()))?;

        file.write_all(&bytes)
            .with_context(|| format!("无法写入会话文件：{}", self.path.display()))?;

        file.flush()
            .with_context(|| format!("无法刷新会话文件：{}", self.path.display()))?;

        debug!(
            path = %self.path.display(),
            first_seq = self.next_seq,
            appended_messages = new_messages.len(),
            appended_bytes = bytes.len(),
            "会话事件已追加"
        );

        // 只有完整写入后才推进内存状态。
        // 注意：这仍不是文件事务；进程在写盘途中崩溃，
        // 最后一条物理记录仍可能不完整。
        self.next_seq = seq;

        Ok(())
    }

    /// 提交本轮消息；如果写盘失败，同时回滚内存中的本轮历史。
    ///
    /// 这样内存与磁盘都从同一个 checkpoint 继续，避免下一轮只保存新消息，
    /// 却把此前保存失败的完整轮次永久遗漏。
    pub fn commit_or_rollback(&mut self, checkpoint: usize) -> anyhow::Result<()> {
        if let Err(error) = self.commit(checkpoint) {
            self.messages.truncate(checkpoint);
            return Err(error);
        }

        Ok(())
    }
}

/// 只读访问层使用的单条 Session 事件；调用方决定如何裁剪正文。
#[derive(Debug)]
pub struct SessionEventRecord {
    pub seq: u64,
    pub recorded_at: Option<DateTime<Utc>>,
    pub message: Message,
}

#[derive(Debug)]
pub struct SessionEventPage {
    pub events: Vec<SessionEventRecord>,
    pub has_more: bool,
}

/// 按持久化序号读取一页，不创建或修改 Session，也不依赖一次性广播。
pub fn read_event_page(
    path: &Path,
    after: Option<u64>,
    limit: usize,
) -> anyhow::Result<SessionEventPage> {
    if limit == 0 {
        bail!("Session 事件分页大小必须大于 0");
    }
    let reader = BufReader::new(
        File::open(path)
            .with_context(|| format!("无法读取 Session 事件文件：{}", path.display()))?,
    );
    let mut events = Vec::with_capacity(limit.min(100));
    let mut has_more = false;
    let mut legacy_seq = 0_u64;
    for (index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("无法读取 Session 第 {} 行", index + 1))?;
        if line.len() > 2_000_000 {
            bail!("Session 第 {} 行超过 2 MB 读取上限", index + 1);
        }
        if line.trim().is_empty() {
            continue;
        }
        let record: StoredRecord = serde_json::from_str(&line)
            .with_context(|| format!("会话文件第 {} 行不是有效记录", index + 1))?;
        let (seq, recorded_at, message) = match record {
            StoredRecord::Event(event) => (event.seq, Some(event.recorded_at), event.message),
            StoredRecord::LegacyMessage(message) => {
                let seq = legacy_seq;
                legacy_seq += 1;
                (seq, None, message)
            }
        };
        if after.is_some_and(|cursor| seq <= cursor) {
            continue;
        }
        if events.len() == limit {
            has_more = true;
            break;
        }
        events.push(SessionEventRecord {
            seq,
            recorded_at,
            message,
        });
    }
    Ok(SessionEventPage { events, has_more })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trip_with_time_and_sequence() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");

        let mut session = Session::load_or_create(&path, "测试系统规则")?;

        assert_eq!(session.messages().len(), 1);

        let checkpoint = session.messages().len();

        session.messages_mut().extend([
            Message::text("user", "你好"),
            Message::text("assistant", "你好，有什么可以帮你？"),
        ]);

        session.commit(checkpoint)?;

        let text = fs::read_to_string(&path)?;
        let first_line = text.lines().next().unwrap();
        let first_event: serde_json::Value = serde_json::from_str(first_line)?;

        assert_eq!(first_event["seq"], 0);
        assert!(first_event["recorded_at"].is_string());
        assert_eq!(first_event["message"]["role"], "system");

        // 确认时间确实使用 RFC 3339 格式。
        DateTime::parse_from_rfc3339(first_event["recorded_at"].as_str().unwrap())?;

        let restored = Session::load_or_create(&path, "不会覆盖已有系统提示")?;

        assert_eq!(restored.messages.len(), 3);
        assert_eq!(restored.next_seq, 3);
        assert_eq!(
            restored.messages[0].content.as_deref(),
            Some("测试系统规则")
        );

        Ok(())
    }

    #[test]
    fn event_pages_resume_after_the_last_persisted_sequence() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");
        let mut session = Session::load_or_create(&path, "系统规则")?;
        let checkpoint = session.messages().len();
        session.messages_mut().extend([
            Message::text("user", "第一条"),
            Message::text("assistant", "第二条"),
        ]);
        session.commit(checkpoint)?;

        let first = read_event_page(&path, None, 2)?;
        assert_eq!(first.events.len(), 2);
        assert!(first.has_more);
        assert_eq!(first.events[0].seq, 0);
        assert_eq!(first.events[1].seq, 1);
        let second = read_event_page(&path, Some(first.events[1].seq), 2)?;
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.events[0].seq, 2);
        assert!(!second.has_more);
        let empty = read_event_page(&path, Some(2), 2)?;
        assert!(empty.events.is_empty());
        assert!(!empty.has_more);
        Ok(())
    }

    #[test]
    fn failed_commit_rolls_back_the_current_turn() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");
        let mut session = Session::load_or_create(&path, "测试系统规则")?;
        let checkpoint = session.messages().len();

        session
            .messages_mut()
            .push(Message::text("user", "这条消息不应残留"));

        // 用同名目录替换会话文件，稳定地制造“无法打开文件追加写入”错误。
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;

        let error = session.commit_or_rollback(checkpoint).unwrap_err();

        assert!(format!("{error:#}").contains("无法打开会话文件"));
        assert_eq!(session.messages().len(), checkpoint);
        assert_eq!(session.next_seq, 1);

        Ok(())
    }

    #[test]
    fn corrupted_session_is_not_silently_overwritten() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");

        fs::write(&path, "not valid json\n")?;

        // 避免 unwrap_err 要求 Session 实现 Debug。
        let error = match Session::load_or_create(&path, "系统规则") {
            Ok(_) => panic!("损坏的会话不应该加载成功"),
            Err(error) => error,
        };

        assert!(format!("{error:#}").contains("第 1 行"));

        let original = fs::read_to_string(&path)?;
        assert_eq!(original, "not valid json\n");

        Ok(())
    }
}
