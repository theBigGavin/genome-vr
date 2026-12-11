use std::{
    ffi::OsStr,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::debug;

use super::{Tool, ToolContext, WorkspaceRoot, process::run_bounded, workspace_root};

const MAX_ARGS: usize = 32;
const MAX_TIMEOUT_SECS: u64 = 300;

/// 宿主实现的命令审批接口。
pub trait CommandApprover: Send + Sync {
    fn approve(&self, program: &str, args: &[String], working_dir: &std::path::Path) -> bool;
}

/// 经审批运行受控构建检查、项目测试、只读操作和工作区内 Python 脚本的命令工具。
pub struct RunCommandTool {
    root: WorkspaceRoot,
    approver: Arc<dyn CommandApprover>,
}

impl RunCommandTool {
    pub fn new(root: PathBuf, approver: Arc<dyn CommandApprover>) -> Self {
        Self {
            root: workspace_root(root),
            approver,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunCommandArgs {
    program: String,
    args: Vec<String>,
    timeout_secs: Option<u64>,
}

impl Tool for RunCommandTool {
    fn name(&self) -> &'static str {
        "run_command"
    }

    fn description(&self) -> &'static str {
        "经用户批准后运行受控项目命令；支持 Cargo/Go/npm 构建检查、pytest、工作区内 Python .py 脚本和只读 Git/gofmt；Python 脚本最长 300 秒，不属于测试证据"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "program": {
                    "type": "string",
                    "enum": ["cargo", "git", "go", "gofmt", "npm", "pytest", "python", "python3"]
                },
                "args": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "独立参数数组，不经过 Shell；Python 脚本首参数必须是工作区内 .py 文件"
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_SECS,
                    "description": "进程超时秒数，默认 30，最大 300"
                }
            },
            "required": ["program", "args"],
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
        let args: RunCommandArgs =
            serde_json::from_str(arguments).context("run_command 的参数不是有效 JSON")?;

        validate_command(&args.program, &args.args)?;
        let cancellation = context.cancellation_token();
        if cancellation.is_cancelled() {
            bail!("命令已取消，不再请求审批或启动进程");
        }

        let root = self
            .root
            .read()
            .expect("工作区读锁已损坏")
            .canonicalize()
            .context("无法解析命令工作目录")?;
        validate_python_script(&args.program, &args.args, &root)?;
        let timeout_secs = args.timeout_secs.unwrap_or(30).clamp(1, MAX_TIMEOUT_SECS);

        // 白名单通过后仍需真实用户批准，模型无法自行提升权限。
        if !self.approver.approve(&args.program, &args.args, &root) {
            bail!("用户拒绝执行命令；请尊重拒绝，不要重复请求同一命令");
        }
        if cancellation.is_cancelled() {
            bail!("命令在审批后已取消，不再启动进程");
        }

        debug!(
            program = %args.program,
            args = ?args.args,
            working_dir = %root.display(),
            timeout_secs,
            "run_command 审批通过，启动进程"
        );

        let mut command = Command::new(&args.program);
        command.args(&args.args).current_dir(&root);

        let output = run_bounded(command, Duration::from_secs(timeout_secs), &cancellation)?;

        Ok(format_command_result(output))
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

fn validate_command(program: &str, args: &[String]) -> anyhow::Result<()> {
    if args.is_empty() || args.len() > MAX_ARGS {
        bail!("命令参数数量必须为 1 到 {MAX_ARGS}");
    }

    if args.iter().any(|argument| argument.len() > 1_000) {
        bail!("单个命令参数不能超过 1000 字节");
    }

    let subcommand = args[0].as_str();
    let allowed = match program {
        "cargo" => matches!(subcommand, "check" | "test" | "fmt" | "clippy"),
        "git" => matches!(subcommand, "status" | "diff" | "log"),
        "go" => matches!(subcommand, "build" | "test" | "vet"),
        "gofmt" => subcommand == "-l",
        "npm" | "pytest" => super::is_project_test(program, args),
        "python" | "python3" => {
            super::is_project_test(program, args) || python_script_path(program, args).is_some()
        }
        _ => bail!("不允许执行程序：{program}"),
    };

    if !allowed {
        bail!("不允许执行：{program} {subcommand}");
    }

    // 即使子命令允许，也拒绝可能改变仓库、执行外部程序或写输出的选项。
    let forbidden = args.iter().any(|argument| {
        matches!(
            argument.as_str(),
            "-C" | "--ext-diff" | "--textconv" | "--no-index"
        ) || argument.starts_with("--output")
            || argument.starts_with("--exec")
            || argument.starts_with("--git-dir")
            || argument.starts_with("--work-tree")
    });

    if forbidden {
        bail!("命令包含被禁止的选项");
    }

    Ok(())
}

fn python_script_path<'a>(program: &str, args: &'a [String]) -> Option<&'a Path> {
    if !matches!(program, "python" | "python3") {
        return None;
    }
    let path = Path::new(args.first()?);
    let bounded = !path.is_absolute()
        && path.extension() == Some(OsStr::new("py"))
        && path
            .components()
            .all(|part| matches!(part, Component::CurDir | Component::Normal(_)));
    bounded.then_some(path)
}

fn validate_python_script(program: &str, args: &[String], root: &Path) -> anyhow::Result<()> {
    if !matches!(program, "python" | "python3") || super::is_project_test(program, args) {
        return Ok(());
    }
    let relative =
        python_script_path(program, args).context("Python 入口必须是工作区内的 .py 文件")?;
    let script = root
        .join(relative)
        .canonicalize()
        .context("无法解析 Python 脚本；文件必须已存在")?;
    if !script.starts_with(root) || !script.is_file() {
        bail!("Python 脚本必须位于当前工作区内");
    }
    Ok(())
}

fn format_command_result(output: super::process::ProcessOutput) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let mut result = format!(
        "进程退出状态：{}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        stdout.trim_end(),
        stderr.trim_end()
    );

    if output.output_truncated {
        result.push_str("\n……stdout/stderr 原始输出已截断");
    }

    result
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    struct Deny;
    struct Allow;

    impl CommandApprover for Deny {
        fn approve(&self, _program: &str, _args: &[String], _root: &Path) -> bool {
            false
        }
    }

    impl CommandApprover for Allow {
        fn approve(&self, _program: &str, _args: &[String], _root: &Path) -> bool {
            true
        }
    }

    #[test]
    fn rejects_disallowed_programs_and_subcommands() {
        assert!(validate_command("sh", &["-c".into(), "echo".into()]).is_err());
        assert!(validate_command("cargo", &["install".into(), "ripgrep".into()]).is_err());
        assert!(validate_command("git", &["push".into()]).is_err());
        assert!(validate_command("git", &["diff".into(), "--ext-diff".into()]).is_err());
        assert!(validate_command("git", &["diff".into(), "--output=x".into()]).is_err());
    }

    #[test]
    fn allows_only_bounded_project_commands() {
        for (program, args) in [
            ("go", vec!["build".into(), "./...".into()]),
            ("go", vec!["test".into(), "./...".into()]),
            ("go", vec!["vet".into(), "./...".into()]),
            ("gofmt", vec!["-l".into(), ".".into()]),
            ("npm", vec!["test".into()]),
            ("npm", vec!["run".into(), "test".into()]),
            ("npm", vec!["run".into(), "test:unit".into()]),
            ("npm", vec!["run".into(), "test:integration".into()]),
            ("pytest", vec!["-q".into()]),
            ("python", vec!["-m".into(), "pytest".into(), "-q".into()]),
            ("python3", vec!["-m".into(), "pytest".into(), "-q".into()]),
            ("python3", vec!["pipeline.py".into(), "量子计算入门".into()]),
        ] {
            assert!(
                validate_command(program, &args).is_ok(),
                "{program} {args:?}"
            );
        }
        assert!(validate_command("go", &["run".into(), "main.go".into()]).is_err());
        assert!(validate_command("gofmt", &["-w".into(), "math.go".into()]).is_err());
        assert!(validate_command("npm", &["run".into(), "build".into()]).is_err());
        assert!(validate_command("npm", &["run".into(), "test:watch".into()]).is_err());
        assert!(validate_command("python", &["-m".into(), "http.server".into()]).is_err());
        assert!(validate_command("python3", &["-c".into(), "print(1)".into()]).is_err());
        assert!(validate_command("python3", &["../outside.py".into()]).is_err());
        assert!(validate_command("python3", &["/tmp/outside.py".into()]).is_err());
    }

    #[test]
    fn approved_python_project_script_runs_a_real_entrypoint() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("pipeline.py"),
            "print('project-script-ok')\n",
        )?;
        let tool = RunCommandTool::new(directory.path().to_path_buf(), Arc::new(Allow));
        let output =
            tool.execute(r#"{"program":"python3","args":["pipeline.py"],"timeout_secs":10}"#)?;
        assert!(output.contains("exit status: 0"));
        assert!(output.contains("project-script-ok"));
        Ok(())
    }

    #[test]
    fn python_project_script_must_exist_inside_workspace() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let tool = RunCommandTool::new(directory.path().to_path_buf(), Arc::new(Allow));
        let missing = tool
            .execute(r#"{"program":"python3","args":["missing.py"]}"#)
            .unwrap_err();
        assert!(missing.to_string().contains("文件必须已存在"));

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir()?;
            let outside_script = outside.path().join("outside.py");
            std::fs::write(&outside_script, "print('outside')\n")?;
            std::os::unix::fs::symlink(&outside_script, directory.path().join("linked.py"))?;
            let escaped = tool
                .execute(r#"{"program":"python3","args":["linked.py"]}"#)
                .unwrap_err();
            assert!(escaped.to_string().contains("当前工作区内"));
        }
        Ok(())
    }

    #[test]
    fn denied_command_does_not_start() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let tool = RunCommandTool::new(directory.path().to_path_buf(), Arc::new(Deny));
        let arguments = r#"{"program":"cargo","args":["check"]}"#;

        let error = tool.execute(arguments).unwrap_err();
        assert!(error.to_string().contains("用户拒绝"));
        Ok(())
    }

    #[test]
    fn approved_cargo_version_like_policy_can_run_a_real_allowed_command() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let tool = RunCommandTool::new(directory.path().to_path_buf(), Arc::new(Allow));
        let arguments = r#"{"program":"cargo","args":["fmt","--version"],"timeout_secs":10}"#;

        // rustfmt 随 Rust 工具链提供；fmt --version 不修改项目文件。
        let output = tool.execute(arguments)?;
        assert!(output.contains("exit status: 0"));
        assert!(output.contains("rustfmt"));
        Ok(())
    }

    #[test]
    fn approved_npm_test_runs_a_real_project_test() -> anyhow::Result<()> {
        if std::process::Command::new("npm")
            .arg("--version")
            .output()
            .is_err()
        {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("package.json"),
            r#"{"name":"command-fixture","private":true,"scripts":{"test":"node --test"}}"#,
        )?;
        let tool = RunCommandTool::new(directory.path().to_path_buf(), Arc::new(Allow));
        let output = tool.execute(r#"{"program":"npm","args":["test"],"timeout_secs":30}"#)?;
        assert!(output.contains("exit status: 0"));
        Ok(())
    }

    #[test]
    fn approved_go_project_commands_run_real_checks() -> anyhow::Result<()> {
        if std::process::Command::new("go")
            .arg("version")
            .output()
            .is_err()
        {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("go.mod"),
            "module command-fixture\n\ngo 1.22\n",
        )?;
        std::fs::write(
            directory.path().join("math.go"),
            "package math\n\nfunc Add(left, right int) int { return left + right }\n",
        )?;
        std::fs::write(
            directory.path().join("math_test.go"),
            "package math\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(2, 3) != 5 {\n\t\tt.Fatal(\"add returned the wrong result\")\n\t}\n}\n",
        )?;
        let tool = RunCommandTool::new(directory.path().to_path_buf(), Arc::new(Allow));
        for subcommand in ["test", "vet", "build"] {
            let arguments = format!(
                "{{\"program\":\"go\",\"args\":[\"{subcommand}\",\"./...\"],\"timeout_secs\":60}}"
            );
            let output = tool.execute(&arguments)?;
            assert!(output.contains("exit status: 0"), "go {subcommand} 失败");
        }
        let output = tool.execute(r#"{"program":"gofmt","args":["-l","."],"timeout_secs":30}"#)?;
        assert!(output.contains("exit status: 0"));
        Ok(())
    }
}
