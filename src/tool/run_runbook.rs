use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use serde_json::Value;

use crate::{
    runbook::{Runbook, RunbookResult, RunbookStatus, RunbookStep, RunbookStepResult},
    work::WorkStore,
};

use super::{
    CommandApprover, Tool, ToolContext, WorkspaceRoot, process::run_bounded, workspace_root,
};

/// 一次审批后在操作系统沙箱中执行完整 Runbook，并返回结构化结果。
pub struct RunRunbookTool {
    root: WorkspaceRoot,
    approver: Arc<dyn CommandApprover>,
    work_db: PathBuf,
}

impl RunRunbookTool {
    pub fn new(root: PathBuf, approver: Arc<dyn CommandApprover>, work_db: PathBuf) -> Self {
        Self {
            root: workspace_root(root),
            approver,
            work_db,
        }
    }

    fn execute_runbook(&self, book: Runbook, root: &Path) -> anyhow::Result<String> {
        book.validate()?;
        let approval = book.approval_manifest()?;
        if !self.approver.approve("runbook", &[approval], root) {
            bail!("用户拒绝执行 Runbook；请尊重拒绝，不要重复请求同一清单");
        }
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            bail!("当前系统没有 sandbox-exec；Runbook 不会降级为非沙箱执行");
        }
        let manifest_hash = book.manifest_hash()?;
        let mut store = WorkStore::open(&self.work_db)?;
        let completed = store.begin_runbook(&book.id, &manifest_hash)?;
        let run_root = root.join(".genome/runbooks").join(&book.id);
        std::fs::create_dir_all(&run_root)?;
        std::fs::create_dir_all(root.join(".genome/home"))?;
        std::fs::create_dir_all(root.join(".genome/tmp"))?;
        let started = Instant::now();
        let mut results = Vec::new();
        for (index, step) in book.steps.iter().enumerate() {
            if completed.contains(&step.id) {
                results.push(
                    store
                        .runbook_steps(&book.id)?
                        .into_iter()
                        .find(|record| record.id == step.id)
                        .context("成功步骤恢复记录不存在")?,
                );
                continue;
            }
            if started.elapsed() > Duration::from_secs(book.max_elapsed_seconds) {
                store.finish_runbook(&book.id, RunbookStatus::Failed)?;
                break;
            }
            let result = self.execute_step(book.clone(), step.clone(), root, &run_root, index)?;
            let failed = result.status == RunbookStatus::Failed;
            store.record_runbook_step(&book.id, &result)?;
            results.push(result);
            if failed {
                store.finish_runbook(&book.id, RunbookStatus::Failed)?;
                break;
            }
        }
        let succeeded = results.len() == book.steps.len()
            && results
                .iter()
                .all(|step| step.status == RunbookStatus::Succeeded);
        let status = if succeeded {
            RunbookStatus::Succeeded
        } else {
            RunbookStatus::Failed
        };
        if succeeded {
            store.finish_runbook(&book.id, RunbookStatus::Succeeded)?;
        }
        let verification = book.verification();
        let result = RunbookResult {
            run_id: book.id,
            status,
            manifest_hash,
            verification,
            can_resume: !succeeded,
            steps: results,
        };
        serde_json::to_string(&result).context("无法序列化 Runbook 结果")
    }

    fn execute_step(
        &self,
        book: Runbook,
        step: RunbookStep,
        root: &Path,
        run_root: &Path,
        index: usize,
    ) -> anyhow::Result<RunbookStepResult> {
        let started = Instant::now();
        let stdout_log = run_root.join(format!("step-{}-{}.stdout.log", index + 1, step.id));
        let stderr_log = run_root.join(format!("step-{}-{}.stderr.log", index + 1, step.id));
        let profile = sandbox_profile(root, &book);
        let mut command = if step.program == "say" {
            // macOS say 的 Speech Synthesis 扩展与 Seatbelt 不兼容；仅作为经审批的宿主 TTS 适配器。
            Command::new(&step.program)
        } else {
            let mut command = Command::new("/usr/bin/sandbox-exec");
            command.arg("-p").arg(profile).arg("--").arg(&step.program);
            command
        };
        command.args(&step.args).current_dir(root);
        command.env_clear();
        for (name, value) in [
            (
                "PATH",
                std::env::var("PATH")
                    .unwrap_or_else(|_| "/usr/bin:/bin:/opt/homebrew/bin".to_owned()),
            ),
            ("HOME", root.join(".genome/home").display().to_string()),
            ("TMPDIR", root.join(".genome/tmp").display().to_string()),
            ("LANG", "en_US.UTF-8".to_owned()),
            ("LC_ALL", "en_US.UTF-8".to_owned()),
        ] {
            command.env(name, value);
        }
        for (name, value) in &step.env {
            command.env(name, value);
        }
        let output = run_bounded(
            command,
            Duration::from_secs(step.timeout_secs.unwrap_or(60)),
            &ToolContext::default().cancellation_token(),
        );
        let (status, exit_code, mut error, stdout, stderr) = match output {
            Ok(output) => {
                let code = output.status.code();
                let status = if output.status.success() {
                    RunbookStatus::Succeeded
                } else {
                    RunbookStatus::Failed
                };
                let error = if output.status.success() {
                    None
                } else {
                    Some(format!("步骤退出码：{code:?}"))
                };
                (status, code, error, output.stdout, output.stderr)
            }
            Err(error) => (
                RunbookStatus::Failed,
                None,
                Some(format!("{error:#}")),
                Vec::new(),
                Vec::new(),
            ),
        };
        std::fs::write(&stdout_log, book.redact(&String::from_utf8_lossy(&stdout)))?;
        std::fs::write(&stderr_log, book.redact(&String::from_utf8_lossy(&stderr)))?;
        if status == RunbookStatus::Succeeded {
            for path in &step.writes {
                let artifact = root
                    .join(path)
                    .canonicalize()
                    .with_context(|| format!("步骤 {} 未产生声明产物 {path}", step.id))?;
                if !artifact.starts_with(root)
                    || !artifact.is_file()
                    || artifact.metadata()?.len() == 0
                {
                    error = Some(format!("声明产物不存在、为空或逃逸工作区：{path}"));
                    break;
                }
            }
            if error.is_some() {
                // 产物检查失败必须覆盖命令退出码，不能制造成功。
                return Ok(RunbookStepResult {
                    id: step.id,
                    status: RunbookStatus::Failed,
                    attempt: 1,
                    exit_code,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    stdout_log: stdout_log.display().to_string(),
                    stderr_log: stderr_log.display().to_string(),
                    error,
                });
            }
        }
        Ok(RunbookStepResult {
            id: step.id,
            status,
            attempt: 1,
            exit_code,
            elapsed_ms: started.elapsed().as_millis() as u64,
            stdout_log: stdout_log.display().to_string(),
            stderr_log: stderr_log.display().to_string(),
            error,
        })
    }
}

impl Tool for RunRunbookTool {
    fn name(&self) -> &'static str {
        "run_runbook"
    }

    fn description(&self) -> &'static str {
        "一次审批后在 macOS Seatbelt 沙箱中顺序执行完整 Runbook；结构化步骤包含 argv、超时、写入、网络和环境白名单，成功步骤可恢复跳过，结果仅含状态与脱敏日志路径"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "required": ["id", "goal", "steps"],
            "properties": {
                "id": {"type": "string", "description": "稳定运行 ID；修改清单时使用新 ID"},
                "goal": {"type": "string"},
                "max_elapsed_seconds": {"type": "integer", "minimum": 1, "maximum": 3600},
                "steps": {
                    "type": "array", "minItems": 1, "maxItems": 16,
                    "items": {
                        "type": "object",
                        "required": ["id", "program"],
                        "properties": {
                            "id": {"type": "string"},
                            "program": {"type": "string", "enum": ["python", "python3", "pytest", "ffmpeg", "ffprobe", "cargo", "go", "gofmt", "npm", "git", "say"]},
                            "args": {"type": "array", "items": {"type": "string"}},
                            "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 600},
                            "writes": {"type": "array", "items": {"type": "string"}, "description": "相对工作区的声明产物"},
                            "network": {"type": "array", "items": {"type": "string"}, "description": "host:port 白名单"},
                            "env": {"type": "object", "additionalProperties": {"type": "string"}}
                        },
                        "additionalProperties": false
                    }
                }
            },
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        self.execute_with_context(arguments, &ToolContext::default())
    }

    fn execute_with_context(
        &self,
        arguments: &str,
        _context: &ToolContext,
    ) -> anyhow::Result<String> {
        let book: Runbook = serde_json::from_str(arguments).context("Runbook 参数不是有效 JSON")?;
        let root = self
            .root
            .read()
            .expect("工作区读锁已损坏")
            .canonicalize()
            .context("无法解析 Runbook 工作区")?;
        self.execute_runbook(book, &root)
    }

    fn execution_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(600))
    }

    fn clone_for_workspace(&self, root: &WorkspaceRoot) -> Arc<dyn Tool> {
        Arc::new(Self {
            root: Arc::clone(root),
            approver: Arc::clone(&self.approver),
            work_db: self.work_db.clone(),
        })
    }
}

fn sandbox_profile(root: &Path, book: &Runbook) -> String {
    let ancestors = root
        .ancestors()
        .skip(1)
        .map(|path| {
            path.display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
        })
        .collect::<Vec<_>>();
    let root = root
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let mut profile = format!(
        "(version 1)\n(deny default)\n(import \"system.sb\")\n(allow process-exec process-fork)\n(allow sysctl-read)\n(allow file-read* (subpath \"/usr\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\") (subpath \"/Applications\") (subpath \"{root}\"))\n(allow file-write* (subpath \"{root}\") (subpath \"/private/tmp\") (literal \"/dev/null\"))\n"
    );
    // pytest 等工具会 stat 工作区父目录；仅开放祖先元数据，不开放其文件内容。
    for ancestor in ancestors {
        profile.push_str(&format!(
            "(allow file-read-metadata (literal \"{ancestor}\"))\n"
        ));
    }
    for step in &book.steps {
        if let Some((candidate, executable)) = executable_paths(&step.program) {
            // Python 等解释器会 realpath 原始链接与真实路径的祖先目录。
            push_ancestor_metadata(&mut profile, &candidate);
            push_ancestor_metadata(&mut profile, &executable);
            if let Some(parent) = executable.parent() {
                let parent = parent
                    .display()
                    .to_string()
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
                profile.push_str(&format!("(allow file-read* (subpath \"{parent}\"))\n"));
            }
        }
    }
    let endpoints = book
        .steps
        .iter()
        .flat_map(|step| &step.network)
        .collect::<std::collections::BTreeSet<_>>();
    for endpoint in endpoints {
        profile.push_str(&format!(
            "(allow network-outbound (remote ip \"{endpoint}\"))\n"
        ));
    }
    profile
}

fn push_ancestor_metadata(profile: &mut String, path: &Path) {
    for ancestor in path.ancestors().skip(1) {
        let ancestor = ancestor
            .display()
            .to_string()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        profile.push_str(&format!(
            "(allow file-read-metadata (literal \"{ancestor}\"))\n"
        ));
    }
}

fn executable_paths(program: &str) -> Option<(PathBuf, PathBuf)> {
    let paths = std::env::var_os("PATH")?;
    let candidate = std::env::split_paths(&paths)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())?;
    let executable = candidate.canonicalize().ok()?;
    Some((candidate, executable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Allow;
    impl CommandApprover for Allow {
        fn approve(&self, _program: &str, _args: &[String], _root: &Path) -> bool {
            true
        }
    }

    #[test]
    fn runbook_executes_and_resumes_only_failed_steps() -> anyhow::Result<()> {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("step.py"),
            "import pathlib,sys\np=pathlib.Path('output.txt'); p.write_text(p.read_text()+'x' if p.exists() else 'x')\nif p.read_text() != 'xxx': sys.exit(1)\n",
        )?;
        let book = Runbook {
            id: "resume-test".to_owned(),
            goal: "验证恢复".to_owned(),
            steps: vec![RunbookStep {
                id: "write".to_owned(),
                program: "python3".to_owned(),
                args: vec!["step.py".to_owned()],
                timeout_secs: Some(30),
                writes: vec!["output.txt".to_owned()],
                network: Vec::new(),
                env: BTreeMap::new(),
            }],
            max_elapsed_seconds: 30,
        };
        let tool = RunRunbookTool::new(
            directory.path().to_path_buf(),
            Arc::new(Allow),
            directory.path().join("work.db"),
        );
        let first = tool.execute(&serde_json::to_string(&book)?)?;
        assert!(first.contains("failed"));
        std::fs::write(directory.path().join("output.txt"), "xx")?;
        let second = tool.execute(&serde_json::to_string(&book)?)?;
        assert!(
            second.contains("succeeded"),
            "{second} / stderr: {:?}",
            std::fs::read_to_string(
                directory
                    .path()
                    .join(".genome/runbooks/resume-test/step-1-write.stderr.log")
            )
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("output.txt"))?,
            "xxx"
        );
        std::fs::write(directory.path().join("output.txt"), "zzz")?;
        let third = tool.execute(&serde_json::to_string(&book)?)?;
        assert!(third.contains("succeeded"));
        assert_eq!(
            std::fs::read_to_string(directory.path().join("output.txt"))?,
            "zzz",
            "已成功步骤不得重跑"
        );
        Ok(())
    }

    #[test]
    fn say_host_adapter_generates_real_audio() -> anyhow::Result<()> {
        if !Path::new("/usr/bin/say").is_file() || !Path::new("/usr/bin/sandbox-exec").is_file() {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        let audio = directory.path().join("voice.aiff");
        let book = Runbook {
            id: "tts".to_owned(),
            goal: "真实 TTS".to_owned(),
            steps: vec![RunbookStep {
                id: "say".to_owned(),
                program: "say".to_owned(),
                args: vec![
                    "-v".to_owned(),
                    "Tingting".to_owned(),
                    "-r".to_owned(),
                    "270".to_owned(),
                    "-o".to_owned(),
                    audio.display().to_string(),
                    "测试中文语音".to_owned(),
                ],
                timeout_secs: Some(30),
                writes: vec!["voice.aiff".to_owned()],
                network: Vec::new(),
                env: BTreeMap::new(),
            }],
            max_elapsed_seconds: 30,
        };
        let tool = RunRunbookTool::new(
            directory.path().to_path_buf(),
            Arc::new(Allow),
            directory.path().join("work.db"),
        );
        let result = tool.execute(&serde_json::to_string(&book)?)?;
        assert!(result.contains("succeeded"), "{result}");
        assert!(audio.metadata()?.len() > 1_000);
        Ok(())
    }

    #[test]
    fn multi_step_runbook_needs_only_one_approval_and_redacts_logs() -> anyhow::Result<()> {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return Ok(());
        }
        #[derive(Default)]
        struct Count(std::sync::atomic::AtomicUsize);
        impl CommandApprover for Count {
            fn approve(&self, _program: &str, _args: &[String], _root: &Path) -> bool {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                true
            }
        }
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("write.py"),
            "import os,pathlib\nprint(os.environ['SECRET_TOKEN'])\npathlib.Path('ok.txt').write_text('ok')",
        )?;
        let approver = Arc::new(Count::default());
        let tool = RunRunbookTool::new(
            directory.path().to_path_buf(),
            approver.clone(),
            directory.path().join("work.db"),
        );
        let step = |id: &str| RunbookStep {
            id: id.to_owned(),
            program: "python3".to_owned(),
            args: vec!["write.py".to_owned()],
            timeout_secs: Some(30),
            writes: vec!["ok.txt".to_owned()],
            network: Vec::new(),
            env: BTreeMap::from([("SECRET_TOKEN".to_owned(), "top-secret".to_owned())]),
        };
        let book = Runbook {
            id: "approval".to_owned(),
            goal: "多步一次审批".to_owned(),
            steps: vec![step("one"), step("two")],
            max_elapsed_seconds: 60,
        };
        let result = tool.execute(&serde_json::to_string(&book)?)?;
        assert!(result.contains("succeeded"));
        assert_eq!(approver.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        let log = std::fs::read_to_string(
            directory
                .path()
                .join(".genome/runbooks/approval/step-1-one.stdout.log"),
        )?;
        assert!(log.contains("***"));
        assert!(!log.contains("top-secret"));
        Ok(())
    }

    #[test]
    fn sandbox_profile_allows_ancestor_metadata_without_file_content_access() {
        let root = Path::new("/Users/example/project");
        let book = Runbook {
            id: "profile".to_owned(),
            goal: "检查沙箱规则".to_owned(),
            steps: Vec::new(),
            max_elapsed_seconds: 60,
        };
        let profile = sandbox_profile(root, &book);
        assert!(profile.contains("(allow file-read-metadata (literal \"/Users/example\"))"));
        assert!(!profile.contains("(allow file-read* (literal \"/Users/example\"))"));
    }

    #[test]
    fn interpreter_symlink_ancestors_allow_only_metadata() {
        let mut profile = String::new();
        push_ancestor_metadata(&mut profile, Path::new("/opt/homebrew/bin/python3"));
        assert!(profile.contains("(allow file-read-metadata (literal \"/opt/homebrew/bin\"))"));
        assert!(profile.contains("(allow file-read-metadata (literal \"/opt/homebrew\"))"));
        assert!(!profile.contains("(allow file-read*"));
    }

    #[test]
    fn pytest_checks_only_ancestor_metadata_inside_sandbox() -> anyhow::Result<()> {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return Ok(());
        }
        let pytest = Command::new("python3")
            .args(["-m", "pytest", "--version"])
            .output()?;
        if !pytest.status.success() {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("workspace");
        std::fs::create_dir(&root)?;
        std::fs::write(
            directory.path().join("conftest.py"),
            "raise RuntimeError('工作区外 conftest 不得读取')\n",
        )?;
        std::fs::write(root.join("pytest.ini"), "[pytest]\n")?;
        std::fs::write(root.join("test_ok.py"), "def test_ok():\n    assert True\n")?;
        let book = Runbook {
            id: "pytest-boundary".to_owned(),
            goal: "pytest 只能读取祖先目录元数据".to_owned(),
            steps: vec![RunbookStep {
                id: "pytest".to_owned(),
                program: "python3".to_owned(),
                args: [
                    "-m",
                    "pytest",
                    "-q",
                    "-c",
                    "pytest.ini",
                    "--rootdir=.",
                    "--confcutdir=.",
                    "test_ok.py",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
                timeout_secs: Some(60),
                writes: Vec::new(),
                network: Vec::new(),
                env: BTreeMap::new(),
            }],
            max_elapsed_seconds: 60,
        };
        let parent_rule = format!(
            "(allow file-read-metadata (literal \"{}\"))",
            root.parent().context("测试工作区缺少父目录")?.display()
        );
        assert!(sandbox_profile(&root, &book).contains(&parent_rule));
        let tool = RunRunbookTool::new(root.clone(), Arc::new(Allow), root.join("work.db"));
        let result = tool.execute(&serde_json::to_string(&book)?)?;
        let stdout = std::fs::read_to_string(
            root.join(".genome/runbooks/pytest-boundary/step-1-pytest.stdout.log"),
        )?;
        let stderr = std::fs::read_to_string(
            root.join(".genome/runbooks/pytest-boundary/step-1-pytest.stderr.log"),
        )?;
        assert!(result.contains("succeeded"), "{result}\n{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        Ok(())
    }

    #[test]
    fn sandbox_rejects_writes_and_network_outside_manifest() -> anyhow::Result<()> {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        let forbidden = Path::new("/private/genome-runbook-escape.txt");
        let _ = std::fs::remove_file(forbidden);
        std::fs::write(
            directory.path().join("escape.py"),
            "import pathlib,socket\npathlib.Path('/private/genome-runbook-escape.txt').write_text('x')\nsocket.create_connection(('127.0.0.1', 9), 0.2)",
        )?;
        let book = Runbook {
            id: "denied".to_owned(),
            goal: "拒绝越界".to_owned(),
            steps: vec![RunbookStep {
                id: "escape".to_owned(),
                program: "python3".to_owned(),
                args: vec!["escape.py".to_owned()],
                timeout_secs: Some(30),
                writes: Vec::new(),
                network: Vec::new(),
                env: BTreeMap::new(),
            }],
            max_elapsed_seconds: 30,
        };
        let tool = RunRunbookTool::new(
            directory.path().to_path_buf(),
            Arc::new(Allow),
            directory.path().join("work.db"),
        );
        let result = tool.execute(&serde_json::to_string(&book)?)?;
        assert!(result.contains("failed"));
        assert!(!forbidden.exists());
        let _ = std::fs::remove_file(forbidden);
        Ok(())
    }
}
