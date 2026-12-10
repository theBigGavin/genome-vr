use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::debug;

use super::{Tool, WorkspaceRoot, path::resolve_existing, workspace_root};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArgs {
    path: String,
}

pub struct ReadFileTool {
    root: WorkspaceRoot,
}

impl ReadFileTool {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root: workspace_root(root),
        }
    }
}

impl Tool for ReadFileTool {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "读取当前项目目录中的一个 UTF-8 文本文件"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "相对于当前项目目录的文件路径"
                }
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        execute_read_file_at(&self.root.read().expect("工作区读锁已损坏"), arguments)
    }

    fn clone_for_workspace(&self, root: &WorkspaceRoot) -> Arc<dyn Tool> {
        Arc::new(Self {
            root: Arc::clone(root),
        })
    }
}

/// 在指定根目录下执行 read_file。
///
/// 单独接收 root 主要是为了测试：测试可以传入独立临时目录，
/// 不需要修改进程级当前目录。
fn execute_read_file_at(root: &Path, arguments: &str) -> anyhow::Result<String> {
    let args: ReadFileArgs =
        serde_json::from_str(arguments).context("read_file 的参数不是有效 JSON")?;

    debug!(
        requested_path = %args.path,
        "read_file 参数解析成功"
    );

    let path = resolve_existing(root, &args.path)?;

    if !path.is_file() {
        bail!("目标不是普通文件：{}", path.display());
    }

    const MAX_FILE_BYTES: u64 = 64 * 1024;

    let size = fs::metadata(&path).context("无法读取文件元数据")?.len();

    if size > MAX_FILE_BYTES {
        bail!("文件超过 64 KiB 限制，拒绝一次性读取");
    }

    debug!(
        canonical_path = %path.display(),
        size_bytes = size,
        "read_file 安全检查通过，开始读取文件"
    );

    fs::read_to_string(&path).with_context(|| format!("无法以 UTF-8 读取文件：{}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_file_inside_root() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(directory.path().join("note.txt"), "hello rust")?;

        let tool = ReadFileTool::new(directory.path().to_path_buf());
        let content = tool.execute(r#"{"path":"note.txt"}"#)?;

        assert_eq!(content, "hello rust");
        Ok(())
    }

    #[test]
    fn rejects_invalid_arguments() {
        let error = execute_read_file_at(Path::new("."), r#"{"path":123}"#).unwrap_err();

        assert!(format!("{error:#}").contains("参数不是有效 JSON"));
    }

    #[test]
    fn rejects_parent_directory_escape() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");

        fs::create_dir(&root)?;
        fs::write(directory.path().join("secret.txt"), "outside content")?;

        let error = execute_read_file_at(&root, r#"{"path":"../secret.txt"}"#).unwrap_err();

        assert!(error.to_string().contains("禁止访问当前项目目录之外"));

        Ok(())
    }

    #[test]
    fn rejects_large_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("large.txt");

        fs::write(&path, vec![b'a'; 64 * 1024 + 1])?;

        let error = execute_read_file_at(directory.path(), r#"{"path":"large.txt"}"#).unwrap_err();

        assert!(error.to_string().contains("超过 64 KiB"));
        Ok(())
    }
}
