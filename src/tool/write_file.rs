use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tempfile::NamedTempFile;
use tracing::debug;

use super::{
    Tool, ToolContext, WorkspaceRoot, path::resolve_for_write, process::CancellationToken,
    workspace_root,
};

const MAX_CONTENT_BYTES: usize = 64 * 1024;

/// 宿主实现的写入审批接口。
pub trait WriteApprover: Send + Sync {
    fn approve(&self, path: &Path, existing: Option<&str>, new_content: &str) -> bool;
}

/// 经用户批准后原子写入 UTF-8 文件的工具。
pub struct WriteFileTool {
    root: WorkspaceRoot,
    approver: Arc<dyn WriteApprover>,
}

impl WriteFileTool {
    pub fn new(root: PathBuf, approver: Arc<dyn WriteApprover>) -> Self {
        Self {
            root: workspace_root(root),
            approver,
        }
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
        self.execute_with_context(arguments, &ToolContext::default())
    }

    fn execute_with_context(
        &self,
        arguments: &str,
        context: &ToolContext,
    ) -> anyhow::Result<String> {
        let args: WriteFileArgs =
            serde_json::from_str(arguments).context("write_file 的参数不是有效 JSON")?;
        let path = resolve_for_write(&self.root.read().expect("工作区读锁已损坏"), &args.path)?;
        let existing = read_existing_for_write(&path)?;

        approved_atomic_write(
            &path,
            self.approver.as_ref(),
            existing,
            &args.content,
            &context.cancellation_token(),
        )
    }

    fn execution_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(600))
    }

    fn clone_for_workspace(&self, root: &WorkspaceRoot) -> Arc<dyn Tool> {
        Arc::new(Self {
            root: Arc::clone(root),
            approver: Arc::clone(&self.approver),
        })
    }
}

fn read_existing_for_write(path: &Path) -> anyhow::Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }

    let size = fs::metadata(path)
        .context("无法读取待覆盖文件元数据")?
        .len();

    if size > MAX_CONTENT_BYTES as u64 {
        bail!("待覆盖文件超过 64 KiB，拒绝在未完整审阅时替换");
    }

    Ok(Some(fs::read_to_string(path).with_context(|| {
        format!("无法读取待覆盖文件：{}", path.display())
    })?))
}

/// 审批并原子写入，write_file 和 patch_file 共用。
///
/// 这是乐观并发检查，不是文件锁：审批后和替换前都会重新读取目标，
/// 但仍不能彻底消除所有文件系统竞态。
pub(super) fn approved_atomic_write(
    path: &Path,
    approver: &dyn WriteApprover,
    existing: Option<String>,
    new_content: &str,
    cancellation: &CancellationToken,
) -> anyhow::Result<String> {
    if new_content.len() > MAX_CONTENT_BYTES {
        bail!("写入内容超过 64 KiB 限制");
    }

    if existing.as_deref() == Some(new_content) {
        return Ok(format!("内容未变化：{}", path.display()));
    }

    ensure_write_not_cancelled(cancellation)?;
    if !approver.approve(path, existing.as_deref(), new_content) {
        bail!("用户拒绝了本次写入；请尊重拒绝，不要重复请求同一写入");
    }
    // 审批可能等待很久，批准不等于仍然允许执行已超时的操作。
    ensure_write_not_cancelled(cancellation)?;

    verify_unchanged(path, existing.as_deref())?;

    let parent = path.parent().context("写入目标缺少父目录")?;
    let mut temporary = NamedTempFile::new_in(parent).context("无法在目标目录创建临时文件")?;

    if path.exists() {
        let permissions = fs::metadata(path)
            .context("无法读取原文件权限")?
            .permissions();
        temporary
            .as_file()
            .set_permissions(permissions)
            .context("无法继承原文件权限")?;
    }

    temporary
        .write_all(new_content.as_bytes())
        .context("无法写入临时文件")?;
    temporary.flush().context("无法刷新临时文件")?;
    temporary
        .as_file()
        .sync_all()
        .context("无法同步临时文件到磁盘")?;

    // 在最终替换前再检查一次，覆盖临时文件写入期间的外部修改。
    verify_unchanged(path, existing.as_deref())?;
    ensure_write_not_cancelled(cancellation)?;

    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("无法原子替换目标文件：{}", path.display()))?;

    debug!(
        path = %path.display(),
        written_bytes = new_content.len(),
        replaced = existing.is_some(),
        "原子写入完成"
    );

    Ok(format!(
        "写入成功：{}（{} 字节）",
        path.display(),
        new_content.len()
    ))
}

fn ensure_write_not_cancelled(cancellation: &CancellationToken) -> anyhow::Result<()> {
    if cancellation.is_cancelled() {
        bail!("写入操作已取消，不再修改目标文件");
    }
    Ok(())
}

fn verify_unchanged(path: &Path, expected: Option<&str>) -> anyhow::Result<()> {
    let current = if path.exists() {
        Some(
            fs::read_to_string(path)
                .with_context(|| format!("无法复查待写入文件：{}", path.display()))?,
        )
    } else {
        None
    };

    if current.as_deref() != expected {
        bail!("审批期间文件发生变化，已放弃写入；请重新读取并生成修改");
    }

    Ok(())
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

    struct CancelDuringApproval(CancellationToken);

    impl WriteApprover for CancelDuringApproval {
        fn approve(&self, _path: &Path, _existing: Option<&str>, _new: &str) -> bool {
            self.0.cancel();
            true
        }
    }

    #[test]
    fn approved_write_replaces_the_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("note.txt");
        fs::write(&path, "old")?;

        let arguments = serde_json::json!({"path": "note.txt", "content": "new content"});
        let result = WriteFileTool::new(directory.path().to_path_buf(), Arc::new(Allow))
            .execute(&arguments.to_string())?;

        assert!(result.contains("写入成功"));
        assert_eq!(fs::read_to_string(path)?, "new content");
        Ok(())
    }

    #[test]
    fn denied_write_does_not_create_a_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("denied.txt");
        let arguments = serde_json::json!({"path": "denied.txt", "content": "blocked"});

        let error = WriteFileTool::new(directory.path().to_path_buf(), Arc::new(Deny))
            .execute(&arguments.to_string())
            .unwrap_err();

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

        let error = WriteFileTool::new(root, Arc::new(Allow))
            .execute(&arguments.to_string())
            .unwrap_err();

        assert!(error.to_string().contains("禁止写入"));
        assert!(!directory.path().join("outside.txt").exists());
        Ok(())
    }

    #[test]
    fn cancellation_during_approval_never_writes_the_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("note.txt");
        fs::write(&path, "old")?;
        let context = ToolContext::default();
        let tool = WriteFileTool::new(
            directory.path().to_path_buf(),
            Arc::new(CancelDuringApproval(context.cancellation_token())),
        );
        let arguments = serde_json::json!({"path": "note.txt", "content": "new"});
        let error = tool
            .execute_with_context(&arguments.to_string(), &context)
            .unwrap_err();
        assert!(error.to_string().contains("取消"));
        assert_eq!(fs::read_to_string(path)?, "old");
        Ok(())
    }
}
