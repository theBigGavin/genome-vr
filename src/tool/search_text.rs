use std::{path::PathBuf, process::Command, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::debug;

use super::{
    Tool, ToolContext, WorkspaceRoot,
    path::resolve_existing,
    process::{MAX_OUTPUT_BYTES, ProcessOutput, run_bounded},
    workspace_root,
};

const PROCESS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESULTS: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchTextArgs {
    query: String,
    path: Option<String>,
    max_results: Option<usize>,
}

/// 使用系统 ripgrep 的受控文本搜索工具。
pub struct SearchTextTool {
    program: PathBuf,
    root: WorkspaceRoot,
}

impl SearchTextTool {
    /// 探测 rg 是否存在且能正常运行；调用方决定缺失时是否禁用工具。
    pub fn detect(root: PathBuf) -> anyhow::Result<Self> {
        let tool = Self {
            program: PathBuf::from("rg"),
            root: workspace_root(root),
        };

        let mut command = Command::new(&tool.program);
        command.arg("--version");

        let output = run_bounded(
            command,
            Duration::from_secs(2),
            &super::process::CancellationToken::default(),
        )?;

        if !output.status.success() {
            bail!("rg --version 执行失败");
        }

        Ok(tool)
    }
}

impl Tool for SearchTextTool {
    fn name(&self) -> &'static str {
        "search_text"
    }

    fn description(&self) -> &'static str {
        "在当前项目目录中搜索文本；遵循 rg 的忽略规则，返回文件、行号和匹配内容"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "要搜索的文本，支持 rg 正则语法"
                },
                "path": {
                    "type": "string",
                    "description": "相对于项目根目录的搜索路径，默认是当前目录"
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_RESULTS,
                    "description": "最多返回多少条结果，默认 100"
                }
            },
            "required": ["query"],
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
        let args: SearchTextArgs =
            serde_json::from_str(arguments).context("search_text 的参数不是有效 JSON")?;

        if args.query.trim().is_empty() {
            bail!("搜索 query 不能为空");
        }

        if args.query.chars().count() > 1_000 {
            bail!("搜索 query 不能超过 1000 个字符");
        }

        let max_results = args.max_results.unwrap_or(100).clamp(1, MAX_RESULTS);
        let requested_path = args.path.as_deref().unwrap_or(".");
        let path = resolve_existing(&self.root.read().expect("工作区读锁已损坏"), requested_path)?;

        debug!(
            query_chars = args.query.chars().count(),
            path = %path.display(),
            max_results,
            "search_text 参数与路径检查通过"
        );

        let mut command = Command::new(&self.program);
        command
            .arg("--line-number")
            .arg("--no-heading")
            .arg("--color=never")
            .arg("--with-filename")
            .arg("--max-filesize")
            .arg("1M")
            .arg("--max-count")
            .arg(max_results.to_string())
            .arg("--max-columns")
            .arg("300")
            .arg("--max-columns-preview")
            // 后面的 query 即使以 - 开头，也只能作为搜索模式而非命令选项。
            .arg("--")
            .arg(&args.query)
            .arg(&path);

        let output = run_bounded(command, PROCESS_TIMEOUT, &context.cancellation_token())?;

        match output.status.code() {
            Some(0) => Ok(format_matches(output, max_results)),
            Some(1) => Ok("未找到匹配项。".to_owned()),
            _ => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!("rg 搜索失败：{}", stderr.trim())
            }
        }
    }

    fn clone_for_workspace(&self, root: &WorkspaceRoot) -> Arc<dyn Tool> {
        Arc::new(Self {
            program: self.program.clone(),
            root: Arc::clone(root),
        })
    }
}

fn format_matches(output: ProcessOutput, max_results: usize) -> String {
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines().collect::<Vec<_>>();
    lines.sort_unstable();

    let total = lines.len();
    let truncated = output.output_truncated || total > max_results;
    lines.truncate(max_results);

    let mut result = lines.join("\n");

    if result.is_empty() {
        result = "未找到匹配项。".to_owned();
    }

    if truncated {
        result.push_str(&format!(
            "\n……搜索结果已截断，最多保留 {max_results} 条、{MAX_OUTPUT_BYTES} 字节原始输出"
        ));
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_query_before_starting_a_process() {
        let tool = SearchTextTool {
            program: PathBuf::from("rg"),
            root: workspace_root(PathBuf::from(".")),
        };

        let error = tool.execute(r#"{"query":""}"#).unwrap_err();
        assert!(error.to_string().contains("query 不能为空"));
    }

    #[test]
    fn missing_backend_returns_a_clear_error() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let tool = SearchTextTool {
            program: directory.path().join("definitely-missing-rg"),
            root: workspace_root(directory.path().to_path_buf()),
        };

        let error = tool
            .execute(r#"{"query":"run_agent","path":"."}"#)
            .unwrap_err();

        assert!(format!("{error:#}").contains("无法启动外部工具进程"));
        Ok(())
    }
}
