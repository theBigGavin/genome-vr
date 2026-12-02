use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tempfile::NamedTempFile;
use tracing::debug;

use super::{Tool, path::resolve_for_write};

const MAX_CONTENT_BYTES: usize = 64 * 1024;

/// 宿主实现的写入审批接口。
///
/// 模型永远不能通过参数自行授权；是否批准由宿主和用户决定。
pub trait WriteApprover: Send + Sync {
    fn approve(&self, path: &Path, existing: Option<&str>, new_content: &str) -> bool;
}

/// 经用户批准后原子写入 UTF-8 文件的工具。
pub struct WriteFileTool {
    root: PathBuf,
    approver: Arc<dyn WriteApprover>,
}

impl WriteFileTool {
    pub fn new(root: PathBuf, approver: Arc<dyn WriteApprover>) -> Self {
        Self { root, approver }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteFileArgs {
    path: String,
    content: String,
}

impl Tool for WriteFileTool {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn description(&self) -> &'static str {
        "经用户明确批准后，原子写入或替换项目内的 UTF-8 文本文件"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "相对于项目根目录的目标文件路径"
                },
                "content": {
                    "type": "string",
                    "description": "写入文件的完整新内容，最大 64 KiB"
                }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        execute_write_file_at(&self.root, self.approver.as_ref(), arguments)
    }
}

fn execute_write_file_at(
    root: &Path,
    approver: &dyn WriteApprover,
    arguments: &str,
) -> anyhow::Result<String> {
    let args: WriteFileArgs =
        serde_json::from_str(arguments).context("write_file 的参数不是有效 JSON")?;

    if args.content.len() > MAX_CONTENT_BYTES {
        bail!("写入内容超过 64 KiB 限制");
    }

    let path = resolve_for_write(root, &args.path)?;

    let existing = if path.exists() {
        let size = fs::metadata(&path)
            .context("无法读取待覆盖文件元数据")?
            .len();

        if size > MAX_CONTENT_BYTES as u64 {
            bail!("待覆盖文件超过 64 KiB，拒绝在未完整审阅时替换");
        }

        Some(
            fs::read_to_string(&path)
                .with_context(|| format!("无法读取待覆盖文件：{}", path.display()))?,
        )
    } else {
        None
    };

    // 审批发生在任何目标修改之前；模型提供的 confirm 等字段没有意义。
    if !approver.approve(&path, existing.as_deref(), &args.content) {
        bail!("用户拒绝了本次写入；请尊重拒绝，不要重复请求同一写入");
    }

    let parent = path.parent().context("写入目标缺少父目录")?;
    let mut temporary = NamedTempFile::new_in(parent).context("无法在目标目录创建临时文件")?;

    // 替换已有文件时保留权限，避免普通可执行文件或共享文件权限被意外改变。
    if path.exists() {
        let permissions = fs::metadata(&path)
            .context("无法读取原文件权限")?
            .permissions();
        temporary
            .as_file()
            .set_permissions(permissions)
            .context("无法继承原文件权限")?;
    }

    temporary
        .write_all(args.content.as_bytes())
        .context("无法写入临时文件")?;
    temporary.flush().context("无法刷新临时文件")?;
    temporary
        .as_file()
        .sync_all()
        .context("无法同步临时文件到磁盘")?;

    // 临时文件与目标位于同一目录，rename 不涉及跨文件系统移动。
    temporary
        .persist(&path)
        .map_err(|error| error.error)
        .with_context(|| format!("无法原子替换目标文件：{}", path.display()))?;

    debug!(
        path = %path.display(),
        written_bytes = args.content.len(),
        replaced = existing.is_some(),
        "write_file 原子写入完成"
    );

    Ok(format!(
        "写入成功：{}（{} 字节）",
        path.display(),
        args.content.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Allow;
    struct Deny;

    impl WriteApprover for Allow {
        fn approve(&self, _path: &Path, _existing: Option<&str>, _new: &str) -> bool {
            true
        }
    }

    impl WriteApprover for Deny {
        fn approve(&self, _path: &Path, _existing: Option<&str>, _new: &str) -> bool {
            false
        }
    }

    #[test]
    fn approved_write_replaces_the_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("note.txt");
        fs::write(&path, "old")?;

        let arguments = serde_json::json!({"path": "note.txt", "content": "new content"});
        let result = execute_write_file_at(directory.path(), &Allow, &arguments.to_string())?;

        assert!(result.contains("写入成功"));
        assert_eq!(fs::read_to_string(path)?, "new content");
        Ok(())
    }

    #[test]
    fn denied_write_does_not_create_a_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("denied.txt");
        let arguments = serde_json::json!({"path": "denied.txt", "content": "blocked"});

        let error =
            execute_write_file_at(directory.path(), &Deny, &arguments.to_string()).unwrap_err();

        assert!(error.to_string().contains("用户拒绝"));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn write_rejects_parent_directory_escape() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        fs::create_dir(&root)?;
        let arguments = serde_json::json!({"path": "../outside.txt", "content": "blocked"});

        let error = execute_write_file_at(&root, &Allow, &arguments.to_string()).unwrap_err();

        assert!(error.to_string().contains("禁止写入"));
        assert!(!directory.path().join("outside.txt").exists());
        Ok(())
    }
}
