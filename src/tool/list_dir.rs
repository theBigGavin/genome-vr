use std::{ fs, path::Path };

use anyhow::{ bail, Context };
use serde::Deserialize;
use tracing::debug;

use super::Tool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListDirArgs {
    /// 相对项目根目录的路径；省略时列出根目录。
    path: Option<String>,
}

/// 有界、只读的目录列举工具。
pub struct ListDirTool;

impl Tool for ListDirTool {
    fn name(&self) -> &'static str {
        "list_dir"
    }

    fn description(&self) -> &'static str {
        "列出当前项目目录中某个目录的文件和子目录"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "相对于当前项目目录的路径，省略时列出根目录"
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        let root = std::env::current_dir().context("无法获取当前目录")?;

        execute_list_dir_at(&root, arguments)
    }
}

/// 在指定根目录执行 list_dir，便于使用临时目录测试。
fn execute_list_dir_at(root: &Path, arguments: &str) -> anyhow::Result<String> {
    let args: ListDirArgs = serde_json
        ::from_str(arguments)
        .context("list_dir 的参数不是有效 JSON")?;

    let requested_path = args.path.as_deref().unwrap_or(".");

    debug!(requested_path, "list_dir 参数解析成功");

    let root = root.canonicalize().context("无法解析工具根目录")?;

    let path = root
        .join(requested_path)
        .canonicalize()
        .with_context(|| { format!("无法找到目录：{requested_path}") })?;

    // 与 read_file 使用相同的边界：
    // 不能通过 .. 或符号链接访问项目外内容。
    if !path.starts_with(&root) {
        bail!("禁止读取当前项目目录之外的目录");
    }

    if !path.is_dir() {
        bail!("目标不是目录：{}", path.display());
    }

    debug!(
        canonical_path = %path.display(),
        "list_dir 安全检查通过"
    );

    const MAX_ENTRIES: usize = 200;

    let mut entries = Vec::new();

    for entry in fs
        ::read_dir(&path)
        .with_context(|| { format!("无法读取目录：{}", path.display()) })? {
        let entry = entry.context("读取目录项失败")?;
        let file_type = entry.file_type().context("无法读取目录项类型")?;

        let kind = if file_type.is_dir() {
            "dir"
        } else if file_type.is_file() {
            "file"
        } else {
            // 不跟随符号链接，避免因为探测目标而访问目录外内容。
            "other"
        };

        let name = entry.file_name().to_string_lossy().into_owned();

        entries.push(format!("{kind}\t{name}"));
    }

    // 对完整字符串排序：先按类型 dir/file/other 排列，
    // 同类型内部再按名称排列，保证输出顺序稳定。
    entries.sort();

    let total = entries.len();
    let truncated = total > MAX_ENTRIES;

    entries.truncate(MAX_ENTRIES);

    let mut output = if entries.is_empty() { "（空目录）".to_owned() } else { entries.join("\n") };

    if truncated {
        output.push_str(&format!("\n……结果已截断，共 {total} 项，仅显示前 {MAX_ENTRIES} 项"));
    }

    debug!(
        total_entries = total,
        returned_entries = total.min(MAX_ENTRIES),
        output_bytes = output.len(),
        "list_dir 执行完成"
    );

    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_directory_entries_in_stable_order() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;

        fs::write(directory.path().join("b.txt"), "b")?;
        fs::write(directory.path().join("a.txt"), "a")?;
        fs::create_dir(directory.path().join("src"))?;

        let output = execute_list_dir_at(directory.path(), r#"{"path":"."}"#)?;

        let lines: Vec<&str> = output.lines().collect();

        assert_eq!(lines, vec!["dir\tsrc", "file\ta.txt", "file\tb.txt"]);

        Ok(())
    }

    #[test]
    fn list_dir_rejects_regular_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;

        fs::write(directory.path().join("note.txt"), "not a directory")?;

        let error = execute_list_dir_at(directory.path(), r#"{"path":"note.txt"}"#).unwrap_err();

        assert!(error.to_string().contains("目标不是目录"));
        Ok(())
    }
}
