use std::{fs, path::Path};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::debug;

use crate::model::ToolCall;

#[derive(Deserialize)]
struct ReadFileArgs {
    path: String,
}

/// 从进程当前目录执行 read_file。
///
/// 智能体运行期间不修改当前目录，避免影响其他并发任务。
fn execute_read_file(arguments: &str) -> anyhow::Result<String> {
    let root = std::env::current_dir().context("无法获取当前目录")?;

    execute_read_file_at(&root, arguments)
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

    let root = root.canonicalize().context("无法解析工具根目录")?;

    debug!(
        root = %root.display(),
        "read_file 根目录解析完成"
    );

    // canonicalize 会解析 .. 和符号链接，同时要求目标已经存在。
    let path = root
        .join(&args.path)
        .canonicalize()
        .with_context(|| format!("无法找到文件：{}", args.path))?;

    // 同时阻止 ../ 路径逃逸和指向根目录之外的符号链接。
    if !path.starts_with(&root) {
        bail!("禁止读取当前项目目录之外的文件");
    }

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

/// 将模型给出的工具名称路由到具体实现。
///
/// 工具错误会作为 tool 消息返回给模型，而不是直接终止智能体。
pub(crate) fn execute_tool(call: &ToolCall) -> String {
    let result = match call.function.name.as_str() {
        "read_file" => execute_read_file(&call.function.arguments),
        other => Err(anyhow::anyhow!("未知工具：{other}")),
    };

    match result {
        Ok(content) => content,
        Err(error) => {
            let message = format!("工具执行失败：{error:#}");

            debug!(
                call_id = %call.id,
                tool = %call.function.name,
                error = %format!("{error:#}"),
                "工具执行失败，错误将作为 tool 消息返回给模型"
            );

            message
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_file_inside_root() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(directory.path().join("note.txt"), "hello rust")?;

        let content = execute_read_file_at(directory.path(), r#"{"path":"note.txt"}"#)?;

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

        assert!(error.to_string().contains("禁止读取当前项目目录之外"));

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
