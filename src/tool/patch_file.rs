use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::debug;

use super::{
    Tool, ToolContext, WorkspaceRoot,
    path::resolve_existing,
    process::CancellationToken,
    workspace_root,
    write_file::{WriteApprover, approved_atomic_write},
};

/// 基于唯一文本匹配的精确文件修改工具。
pub struct PatchFileTool {
    root: WorkspaceRoot,
    approver: Arc<dyn WriteApprover>,
}

impl PatchFileTool {
    pub fn new(root: PathBuf, approver: Arc<dyn WriteApprover>) -> Self {
        Self {
            root: workspace_root(root),
            approver,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchFileArgs {
    path: String,
    old_string: String,
    new_string: String,
    expected_matches: Option<usize>,
}

impl Tool for PatchFileTool {
    fn name(&self) -> &'static str {
        "patch_file"
    }

    fn description(&self) -> &'static str {
        "经用户审批后精确替换项目文件中的文本；默认要求 old_string 唯一匹配"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "相对于项目根目录的已有文件路径"
                },
                "old_string": {
                    "type": "string",
                    "description": "要被替换的原始文本，必须精确匹配"
                },
                "new_string": {
                    "type": "string",
                    "description": "替换后的文本"
                },
                "expected_matches": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "预期匹配数量，默认 1；匹配数不符时拒绝修改"
                }
            },
            "required": ["path", "old_string", "new_string"],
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
        execute_patch_file_at_with_cancellation(
            &self.root.read().expect("工作区读锁已损坏"),
            self.approver.as_ref(),
            arguments,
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

#[cfg(test)]
fn execute_patch_file_at(
    root: &Path,
    approver: &dyn WriteApprover,
    arguments: &str,
) -> anyhow::Result<String> {
    execute_patch_file_at_with_cancellation(
        root,
        approver,
        arguments,
        &CancellationToken::default(),
    )
}

fn execute_patch_file_at_with_cancellation(
    root: &Path,
    approver: &dyn WriteApprover,
    arguments: &str,
    cancellation: &CancellationToken,
) -> anyhow::Result<String> {
    let args: PatchFileArgs =
        serde_json::from_str(arguments).context("patch_file 的参数不是有效 JSON")?;

    if args.old_string.is_empty() {
        bail!("old_string 不能为空");
    }

    if args.old_string == args.new_string {
        bail!("old_string 与 new_string 相同，没有可应用的修改");
    }

    let expected = args.expected_matches.unwrap_or(1);
    if !(1..=100).contains(&expected) {
        bail!("expected_matches 必须在 1 到 100 之间");
    }

    let path = resolve_existing(root, &args.path)?;
    if !path.is_file() {
        bail!("修改目标不是普通文件：{}", path.display());
    }

    let size = fs::metadata(&path)
        .context("无法读取待修改文件元数据")?
        .len();
    if size > 64 * 1024 {
        bail!("待修改文件超过 64 KiB，请先拆分为更小的修改范围");
    }

    let existing = fs::read_to_string(&path)
        .with_context(|| format!("无法读取待修改文件：{}", path.display()))?;

    let found = existing.match_indices(&args.old_string).count();
    if found != expected {
        bail!("old_string 匹配数量不符：预期 {expected} 处，实际 {found} 处；文件未修改");
    }

    let updated = if expected == 1 {
        existing.replacen(&args.old_string, &args.new_string, 1)
    } else {
        existing.replace(&args.old_string, &args.new_string)
    };

    debug!(
        path = %path.display(),
        replacements = expected,
        original_bytes = existing.len(),
        updated_bytes = updated.len(),
        "patch_file 匹配检查通过，等待审批"
    );

    approved_atomic_write(&path, approver, Some(existing), &updated, cancellation)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Allow;

    impl WriteApprover for Allow {
        fn approve(&self, _path: &Path, _existing: Option<&str>, _new: &str) -> bool {
            true
        }
    }

    struct ModifyDuringApproval {
        path: PathBuf,
    }

    impl WriteApprover for ModifyDuringApproval {
        fn approve(&self, _path: &Path, _existing: Option<&str>, _new: &str) -> bool {
            fs::write(&self.path, "external change").unwrap();
            true
        }
    }

    #[test]
    fn applies_a_unique_patch() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("main.rs");
        fs::write(&path, "fn main() {\n    println!(\"old\");\n}\n")?;
        let arguments = serde_json::json!({
            "path": "main.rs",
            "old_string": "println!(\"old\");",
            "new_string": "println!(\"new\");"
        });

        execute_patch_file_at(directory.path(), &Allow, &arguments.to_string())?;

        let content = fs::read_to_string(path)?;
        assert!(content.contains("println!(\"new\");"));
        assert!(!content.contains("println!(\"old\");"));
        Ok(())
    }

    #[test]
    fn rejects_missing_or_multiple_matches() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("text.txt");
        fs::write(&path, "same same")?;

        let missing = serde_json::json!({
            "path": "text.txt", "old_string": "missing", "new_string": "x"
        });
        assert!(
            execute_patch_file_at(directory.path(), &Allow, &missing.to_string())
                .unwrap_err()
                .to_string()
                .contains("实际 0 处")
        );

        let multiple = serde_json::json!({
            "path": "text.txt", "old_string": "same", "new_string": "x"
        });
        assert!(
            execute_patch_file_at(directory.path(), &Allow, &multiple.to_string())
                .unwrap_err()
                .to_string()
                .contains("实际 2 处")
        );

        assert_eq!(fs::read_to_string(path)?, "same same");
        Ok(())
    }

    #[test]
    fn rejects_external_modification_during_approval() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("main.rs");
        fs::write(&path, "before")?;
        let arguments = serde_json::json!({
            "path": "main.rs", "old_string": "before", "new_string": "agent change"
        });
        let approver = ModifyDuringApproval { path: path.clone() };

        let error =
            execute_patch_file_at(directory.path(), &approver, &arguments.to_string()).unwrap_err();

        assert!(error.to_string().contains("文件发生变化"));
        assert_eq!(fs::read_to_string(path)?, "external change");
        Ok(())
    }

    #[test]
    fn preserves_crlf_and_unicode_outside_the_patch() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("unicode.txt");
        fs::write(&path, "中文\r\nold\r\n保留\r\n")?;
        let arguments = serde_json::json!({
            "path": "unicode.txt", "old_string": "old", "new_string": "新值"
        });

        execute_patch_file_at(directory.path(), &Allow, &arguments.to_string())?;

        assert_eq!(fs::read_to_string(path)?, "中文\r\n新值\r\n保留\r\n");
        Ok(())
    }
}
