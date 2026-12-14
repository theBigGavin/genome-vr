//! CLI 与 TUI 共用的人工审批实现。

use std::{
    io::{self, Write},
    path::Path,
};

use genome_vr::{
    tool::{CommandApprover, McpApprover, WriteApprover},
    tui::TuiHandle,
};
use similar::{ChangeTag, TextDiff};

/// 终端写入审批：TUI 内按 Y 批准，非 TTY 回退为完整输入 yes。
pub(super) struct CliWriteApprover {
    pub(super) ui: TuiHandle,
}

impl WriteApprover for CliWriteApprover {
    fn approve(&self, path: &Path, existing: Option<&str>, new_content: &str) -> bool {
        let detail = format!(
            "模型请求修改文件：{}\n\n{}",
            path.display(),
            change_diff(existing.unwrap_or(""), new_content)
        );
        self.ui.request_approval(
            "等待文件写入审批",
            "文件写入审批",
            &detail,
            || plain_approval(&detail),
        )
    }
}

/// 命令审批与文件审批分离，授权写入不代表授权执行命令。
pub(super) struct CliCommandApprover {
    pub(super) ui: TuiHandle,
}

impl CommandApprover for CliCommandApprover {
    fn approve(&self, program: &str, args: &[String], working_dir: &Path) -> bool {
        let detail = format!(
            "模型请求执行命令：{program} {args:?}\n工作目录：{}",
            working_dir.display()
        );
        self.ui.request_approval(
            "等待命令执行审批",
            "命令执行审批",
            &detail,
            || plain_approval(&detail),
        )
    }
}

pub(super) struct CliMcpApprover {
    pub(super) ui: TuiHandle,
}

impl McpApprover for CliMcpApprover {
    fn approve(&self, server: &str, tool: &str, arguments: &str) -> bool {
        let detail = format!("模型请求调用 MCP 工具：{server} / {tool}\n参数：{arguments}");
        self.ui.request_approval(
            "等待 MCP 工具审批",
            "MCP 工具审批",
            &detail,
            || plain_approval(&detail),
        )
    }
}

fn plain_approval(detail: &str) -> bool {
    println!("\n{detail}");
    print!("输入 yes 批准执行，其他输入拒绝：");
    if let Err(error) = io::stdout().flush() {
        eprintln!("无法显示确认提示：{error}");
        return false;
    }

    let mut answer = String::new();
    match io::stdin().read_line(&mut answer) {
        Ok(_) => answer.trim() == "yes",
        Err(error) => {
            eprintln!("读取确认失败：{error}");
            false
        }
    }
}

fn change_diff(existing: &str, new_content: &str) -> String {
    const MAX_DIFF_LINES: usize = 300;

    let diff = TextDiff::from_lines(existing, new_content);
    let mut changes = diff.iter_all_changes();
    let mut output = String::new();
    for change in changes.by_ref().take(MAX_DIFF_LINES) {
        let marker = match change.tag() {
            ChangeTag::Delete => "-",
            ChangeTag::Insert => "+",
            ChangeTag::Equal => " ",
        };
        output.push_str(marker);
        output.push_str(&change.to_string());
    }
    if changes.next().is_some() {
        output.push_str("\n……diff 已截断，请读取文件确认完整变更\n");
    }
    output
}
