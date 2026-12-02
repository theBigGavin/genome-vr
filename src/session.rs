use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use anyhow::{Context, bail};
use tracing::debug;

use crate::model::Message;

/// 加载已有会话；文件不存在时，创建包含系统消息的新会话。
///
/// 已有文件损坏或为空时直接报错，不静默覆盖用户历史。
pub fn load_or_create(path: &Path, system_prompt: &str) -> anyhow::Result<Vec<Message>> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let mut messages = Vec::new();

            for (index, line) in text.lines().enumerate() {
                // 允许文件末尾或人工编辑时出现空行。
                if line.trim().is_empty() {
                    continue;
                }

                let message = serde_json::from_str(line)
                    .with_context(|| format!("会话文件第 {} 行不是有效消息", index + 1))?;

                messages.push(message);
            }

            if messages.is_empty() {
                bail!("已有会话文件为空：{}", path.display());
            }

            Ok(messages)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let messages = vec![Message::text("system", system_prompt)];

            // 立即保存系统消息，确保后续文件始终是完整会话。
            append(path, &messages)?;

            Ok(messages)
        }
        Err(error) => Err(error).with_context(|| format!("无法读取会话文件：{}", path.display())),
    }
}

/// 将一组消息追加到会话文件。
///
/// 调用方应只传入已经成功完成的轮次，
/// 避免保存没有最终响应的半个工具调用链。
pub fn append(path: &Path, messages: &[Message]) -> anyhow::Result<()> {
    if messages.is_empty() {
        return Ok(());
    }

    // 先在内存中构造完整追加内容，避免逐条序列化时
    // 因某条消息失败而只写入半组消息。
    let mut bytes = Vec::new();

    for message in messages {
        serde_json::to_writer(&mut bytes, message).context("无法序列化会话消息")?;
        bytes.push(b'\n');
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("无法打开会话文件：{}", path.display()))?;

    file.write_all(&bytes)
        .with_context(|| format!("无法写入会话文件：{}", path.display()))?;

    file.flush()
        .with_context(|| format!("无法刷新会话文件：{}", path.display()))?;

    debug!(
        path = %path.display(),
        appended_messages = messages.len(),
        appended_bytes = bytes.len(),
        "会话消息已追加"
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trip() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");

        let mut messages = load_or_create(&path, "测试系统规则")?;

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "system");

        let new_messages = vec![
            Message::text("user", "你好"),
            Message::text("assistant", "你好，有什么可以帮你？"),
        ];

        append(&path, &new_messages)?;
        messages.extend(new_messages);

        let restored = load_or_create(&path, "这个提示词不会覆盖已有会话")?;

        assert_eq!(restored.len(), 3);
        assert_eq!(restored[0].role, "system");
        assert_eq!(restored[0].content.as_deref(), Some("测试系统规则"));
        assert_eq!(restored[1].role, "user");
        assert_eq!(restored[2].role, "assistant");

        Ok(())
    }

    #[test]
    fn corrupted_session_is_not_silently_overwritten() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");

        fs::write(&path, "not valid json\n")?;

        let error = load_or_create(&path, "系统规则").unwrap_err();

        assert!(format!("{error:#}").contains("第 1 行"));

        // 加载失败后，原文件仍应保留，便于用户修复或排查。
        let original = fs::read_to_string(&path)?;
        assert_eq!(original, "not valid json\n");

        Ok(())
    }
}
