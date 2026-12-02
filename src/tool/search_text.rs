use std::{
    io::Read,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::debug;

use super::{Tool, path::resolve_existing};

const PROCESS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_RESULTS: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchTextArgs {
    query: String,
    path: Option<String>,
    max_results: Option<usize>,
}

/// 使用系统 ripgrep 的受控文本搜索工具。
///
/// 不经过 Shell，query 和 path 作为独立参数传递，避免命令字符串注入。
pub struct SearchTextTool {
    program: PathBuf,
}

impl SearchTextTool {
    /// 探测 rg 是否存在且能正常运行；调用方决定缺失时是否禁用工具。
    pub fn detect() -> anyhow::Result<Self> {
        let tool = Self {
            program: PathBuf::from("rg"),
        };

        let mut command = Command::new(&tool.program);
        command.arg("--version");

        let output = run_bounded(command, Duration::from_secs(2))?;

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
        let root = std::env::current_dir().context("无法获取当前目录")?;
        let path = resolve_existing(&root, requested_path)?;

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
            .arg(&path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let output = run_bounded(command, PROCESS_TIMEOUT)?;

        match output.status.code() {
            Some(0) => Ok(format_matches(output, max_results)),
            Some(1) => Ok("未找到匹配项。".to_owned()),
            _ => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!("rg 搜索失败：{}", stderr.trim())
            }
        }
    }
}

struct ProcessOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    output_truncated: bool,
}

struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

/// 运行子进程，持续排空输出管道，并限制内存中的输出大小。
///
/// 超时会 kill 并 wait 子进程；目前不建立进程组，因此 rg 若再派生后代，
/// 后代进程需要由更上层的沙箱或进程组策略管理。
fn run_bounded(mut command: Command, timeout: Duration) -> anyhow::Result<ProcessOutput> {
    // 探测后端和执行搜索都统一使用管道，确保 stdout/stderr 一定可读取。
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = command.spawn().context("无法启动外部工具进程")?;

    let stdout = child.stdout.take().context("无法获取工具 stdout")?;
    let stderr = child.stderr.take().context("无法获取工具 stderr")?;

    // 两个管道必须同时读取，否则大量 stderr 可能反过来阻塞子进程。
    let stdout_reader = thread::spawn(move || read_bounded(stdout));
    let stderr_reader = thread::spawn(move || read_bounded(stderr));
    let started = Instant::now();

    let status = loop {
        if let Some(status) = child.try_wait().context("无法检查工具进程状态")? {
            break status;
        }

        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();

            // 等待读取线程退出，避免遗留持有管道的后台线程。
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();

            bail!("外部工具执行超过 {:?}，进程已终止", timeout);
        }

        thread::sleep(Duration::from_millis(10));
    };

    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stdout 读取线程异常"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stderr 读取线程异常"))??;

    Ok(ProcessOutput {
        status,
        stdout: stdout.bytes,
        stderr: stderr.bytes,
        output_truncated: stdout.truncated || stderr.truncated,
    })
}

/// 只保留前 limit 字节，但继续读取并丢弃剩余内容，防止子进程阻塞。
fn read_bounded(mut reader: impl Read) -> std::io::Result<Capture> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut truncated = false;

    loop {
        let count = reader.read(&mut buffer)?;

        if count == 0 {
            break;
        }

        let remaining = MAX_OUTPUT_BYTES.saturating_sub(bytes.len());
        let keep = remaining.min(count);
        bytes.extend_from_slice(&buffer[..keep]);

        if keep < count {
            truncated = true;
        }
    }

    Ok(Capture { bytes, truncated })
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
        };

        let error = tool.execute(r#"{"query":""}"#).unwrap_err();
        assert!(error.to_string().contains("query 不能为空"));
    }

    #[test]
    fn missing_backend_returns_a_clear_error() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let tool = SearchTextTool {
            program: directory.path().join("definitely-missing-rg"),
        };

        let error = tool
            .execute(r#"{"query":"run_agent","path":"."}"#)
            .unwrap_err();

        // 当前目录会先经过统一路径检查，随后才启动外部程序。
        assert!(format!("{error:#}").contains("无法启动外部工具进程"));
        Ok(())
    }
}
