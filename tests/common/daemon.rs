//! 真实模型工程评测使用的隔离 daemon 驱动器。

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::Context;
use genome_vr::{
    config::Config,
    discussion::ProposalRecord,
    lifecycle::{
        AppPaths, ConfigInitOptions, DaemonRequest, config_init, copy_directory, daemon_request,
    },
    work::{WorkItem, WorkStore},
};

pub struct RealDaemon {
    root: PathBuf,
    home: PathBuf,
    paths: AppPaths,
    allowed_write: PathBuf,
    allowed_programs: Vec<String>,
    child: Option<Child>,
}

// 不同集成测试复用同一驱动的不同方法，单目标编译时不应产生误报。
#[allow(dead_code)]
impl RealDaemon {
    pub async fn start(
        root: PathBuf,
        allowed_write: &str,
        allowed_programs: &[&str],
        max_steps: usize,
    ) -> anyhow::Result<Self> {
        Self::start_with_context(root, allowed_write, allowed_programs, max_steps, 24_000).await
    }

    pub async fn start_with_context(
        root: PathBuf,
        allowed_write: &str,
        allowed_programs: &[&str],
        max_steps: usize,
        max_context_chars: usize,
    ) -> anyhow::Result<Self> {
        Self::start_configured(
            root,
            allowed_write,
            allowed_programs,
            max_steps,
            max_context_chars,
            None,
        )
        .await
    }

    pub async fn start_with_routing(
        root: PathBuf,
        allowed_write: &str,
        allowed_programs: &[&str],
        routing: &str,
    ) -> anyhow::Result<Self> {
        Self::start_configured(
            root,
            allowed_write,
            allowed_programs,
            20,
            24_000,
            Some(routing),
        )
        .await
    }

    async fn start_configured(
        root: PathBuf,
        allowed_write: &str,
        allowed_programs: &[&str],
        max_steps: usize,
        max_context_chars: usize,
        routing: Option<&str>,
    ) -> anyhow::Result<Self> {
        let home = root.join("home");
        let paths = AppPaths::with_root(home.clone());
        paths.ensure_directories()?;
        for name in ["config.base.toml", "config.advance.toml"] {
            fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR")).join(name),
                paths.root().join("config").join(name),
            )?;
        }
        copy_directory(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("skills"),
            &paths.root().join("skills"),
        )?;
        let config = Config::load()?;
        config_init(
            &paths,
            ConfigInitOptions {
                api_key: Some(config.api_key),
                base_url: Some(config.base_url),
                model: Some(config.model),
            },
        )?;
        let local = paths.local_config();
        let mut text = fs::read_to_string(&local)?;
        text.push_str(&format!(
            "\n[workspace]\nroot = {}\n\n[orchestration]\nvertical_slicing = true\n",
            toml_string(&root)?
        ));
        fs::write(&local, text)?;
        if let Some(routing) = routing {
            let mut text = fs::read_to_string(&local)?;
            text.push('\n');
            text.push_str(routing);
            fs::write(&local, text)?;
        }
        set_max_steps(&local, max_steps)?;
        set_model_limit(&local, "max_context_chars", max_context_chars)?;
        let effective = paths.load_config()?;
        anyhow::ensure!(
            effective.max_context_chars == max_context_chars,
            "daemon 合并上下文字符预算不一致：{} != {max_context_chars}",
            effective.max_context_chars
        );
        let mut daemon = Self {
            root,
            home,
            paths,
            allowed_write: PathBuf::from(allowed_write),
            allowed_programs: allowed_programs
                .iter()
                .map(|program| (*program).to_owned())
                .collect(),
            child: None,
        };
        daemon.spawn().await?;
        Ok(daemon)
    }

    pub fn store(&self) -> anyhow::Result<WorkStore> {
        WorkStore::open(&self.home.join(".agent/default/work.db"))
    }

    pub fn pending(&self) -> anyhow::Result<ProposalRecord> {
        self.store()?
            .pending_proposals()?
            .into_iter()
            .next()
            .context("daemon 没有创建待确认提案")
    }

    pub async fn prompt(&self, text: &str) -> anyhow::Result<String> {
        let response = daemon_request(
            &self.paths,
            DaemonRequest::Prompt {
                text: text.to_owned(),
            },
        );
        tokio::pin!(response);
        loop {
            tokio::select! {
                response = &mut response => {
                    let response = response?;
                    anyhow::ensure!(response.ok, "daemon 请求失败：{}", response.message);
                    return Ok(response.message);
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    self.process_approvals().await?;
                }
            }
        }
    }

    pub async fn confirm_and_wait(&self, proposal_id: &str) -> anyhow::Result<Vec<WorkItem>> {
        let previous_report_id = self
            .store()?
            .execution_reports(1, 0)?
            .first()
            .map(|stored| stored.id)
            .unwrap_or(0);
        self.prompt("确认").await?;
        let deadline = std::time::Instant::now() + Duration::from_secs(600);
        loop {
            self.process_approvals().await?;
            let store = self.store()?;
            let items = store.vertical_slice_items(proposal_id)?;
            let finished = store.execution_reports(20, 0)?.iter().any(|stored| {
                stored.id > previous_report_id
                    && stored.report.execution_id.as_deref() == Some(proposal_id)
            });
            if finished && !items.is_empty() {
                return Ok(items);
            }
            anyhow::ensure!(std::time::Instant::now() < deadline, "daemon 工程任务超时");
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    pub async fn history(&self) -> anyhow::Result<String> {
        Ok(daemon_request(&self.paths, DaemonRequest::History)
            .await?
            .message)
    }

    pub async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub async fn restart_with_limits(&mut self, max_steps: usize) -> anyhow::Result<()> {
        self.stop().await;
        set_max_steps(&self.paths.local_config(), max_steps)?;
        self.spawn().await
    }

    async fn spawn(&mut self) -> anyhow::Result<()> {
        let log_root = self.home.join("logs");
        fs::create_dir_all(&log_root)?;
        let stdout = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_root.join("daemon.stdout.log"))?;
        let stderr = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_root.join("daemon.stderr.log"))?;
        let child = Command::new(env!("CARGO_BIN_EXE_genomed"))
            .env("GENOME_HOME", &self.home)
            .current_dir(&self.root)
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()?;
        self.child = Some(child);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if daemon_request(&self.paths, DaemonRequest::Health)
                .await
                .is_ok()
            {
                return Ok(());
            }
            if let Some(status) = self.child.as_mut().expect("daemon 子进程").try_wait()? {
                let log = fs::read_to_string(log_root.join("daemon.stderr.log"))
                    .unwrap_or_else(|error| format!("无法读取 daemon 日志：{error}"));
                anyhow::bail!("真实 daemon 提前退出：{status}\n{log}");
            }
            if std::time::Instant::now() >= deadline {
                let log = fs::read_to_string(log_root.join("daemon.stderr.log"))
                    .unwrap_or_else(|error| format!("无法读取 daemon 日志：{error}"));
                anyhow::bail!("真实 daemon 启动超时\n{log}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn process_approvals(&self) -> anyhow::Result<()> {
        let pending = daemon_request(&self.paths, DaemonRequest::Approvals).await?;
        for approval in pending.data.as_array().into_iter().flatten() {
            let Some(id) = approval["id"].as_str() else {
                continue;
            };
            let detail = approval["detail"].as_str().unwrap_or_default();
            let file = format!(
                "模型请求修改文件：{}",
                self.root.join(&self.allowed_write).display()
            );
            let write_allowed = detail.starts_with(&file);
            let command_allowed = parse_command_detail(detail).is_some_and(|(program, args)| {
                detail.contains(&format!("工作目录：{}", self.root.display()))
                    && self
                        .allowed_programs
                        .iter()
                        .any(|rule| command_rule_matches(rule, &program, &args))
            });
            let runbook_allowed = self.runbook_allowed(detail);
            let _ = daemon_request(
                &self.paths,
                DaemonRequest::Approve {
                    id: id.to_owned(),
                    approved: write_allowed || command_allowed || runbook_allowed,
                },
            )
            .await?;
        }
        Ok(())
    }

    fn runbook_allowed(&self, detail: &str) -> bool {
        if !detail.contains(&format!("工作目录：{}", self.root.display())) {
            return false;
        }
        let Some(arguments) = detail
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("模型请求执行命令：runbook "))
        else {
            return false;
        };
        let Ok(arguments) = serde_json::from_str::<Vec<String>>(arguments) else {
            return false;
        };
        let Some(book) = arguments
            .first()
            .and_then(|manifest| serde_json::from_str::<genome_vr::runbook::Runbook>(manifest).ok())
            .filter(|_| arguments.len() == 1)
        else {
            return false;
        };
        book.validate().is_ok()
            && book.steps.iter().all(|step| {
                step.network.is_empty()
                    && self
                        .allowed_programs
                        .iter()
                        .any(|rule| command_rule_matches(rule, &step.program, &step.args))
            })
    }
}

fn parse_command_detail(detail: &str) -> Option<(String, Vec<String>)> {
    let command = detail.lines().next()?.strip_prefix("模型请求执行命令：")?;
    let (program, args) = command.split_once(' ')?;
    let args = serde_json::from_str(args).ok()?;
    Some((program.to_owned(), args))
}

pub(crate) fn command_rule_matches(rule: &str, program: &str, args: &[String]) -> bool {
    let mut expected = rule.split_whitespace();
    if expected.next() != Some(program) {
        return false;
    }
    let expected = expected.collect::<Vec<_>>();
    args.len() >= expected.len()
        && args
            .iter()
            .zip(expected)
            .all(|(actual, expected)| actual == expected)
}

impl Drop for RealDaemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn set_max_steps(path: &Path, max_steps: usize) -> anyhow::Result<()> {
    set_model_limit(path, "max_steps", max_steps)
}

fn set_model_limit(path: &Path, key: &str, value: usize) -> anyhow::Result<()> {
    let text = fs::read_to_string(path)?;
    let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
    if let Some(line) = lines
        .iter_mut()
        .find(|line| line.trim_start().starts_with(key))
    {
        *line = format!("{key} = {value}");
    } else {
        let index = lines
            .iter()
            .position(|line| line.trim() == "[model]")
            .map(|index| index + 1)
            .context("本地配置缺少 [model] 节")?;
        lines.insert(index, format!("{key} = {value}"));
    }
    fs::write(path, lines.join("\n") + "\n")?;
    Ok(())
}

fn toml_string(path: &Path) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&path.to_string_lossy())?)
}
