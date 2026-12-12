use genome_vr::{
    background::{BackgroundEvent, BackgroundResult},
    context::build_context,
    discussion::ProposalAction,
    input::Input,
    lifecycle::{
        AppPaths, DaemonEventReader, DaemonRequest, DaemonStreamEvent,
        daemon::{
            ApprovalHub, DaemonRuntime, ServiceCommandApprover, ServiceMcpApprover,
            ServiceWriteApprover,
        },
        daemon_request,
    },
    logging,
    model::{ExecutionReport, HttpProvider, Message, model_http_client},
    orchestrator::Orchestrator,
    session::Session,
    skill::SkillRegistry,
    tool::{
        BuiltinToolProvider, CommandApprover, McpApprover, McpToolProvider, RunRunbookTool, Tool,
        ToolRegistry, WriteApprover,
    },
    tui::{Tui, TuiControl, TuiHandle, TuiInput, log_writer},
    work::WorkStore,
};

use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use chrono::Utc;
use similar::{ChangeTag, TextDiff};
use tracing::{error, info, warn};
use tracing_subscriber::{Layer as _, layer::SubscriberExt, reload, util::SubscriberInitExt};

const DEFAULT_SESSION: &str = "default";

const SYSTEM_PROMPT: &str = genome_vr::role::main_agent::SESSION_PROMPT;

/// 终端写入审批：TUI 内按 Y 批准，非 TTY 回退为完整输入 yes。
struct CliWriteApprover {
    ui: TuiHandle,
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
struct CliCommandApprover {
    ui: TuiHandle,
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

struct CliMcpApprover {
    ui: TuiHandle,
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let daemon_mode = std::env::args().skip(1).collect::<Vec<_>>() == ["service", "run"];
    if !daemon_mode && handle_lifecycle_command().await? {
        return Ok(());
    }
    let paths = if daemon_mode {
        AppPaths::installed()?
    } else {
        AppPaths::discover()?
    };
    if daemon_mode {
        if daemon_request(&paths, DaemonRequest::Health).await.is_ok() {
            bail!(
                "同一数据目录已有 Genome 服务在运行：{}",
                paths.root().display()
            );
        }
    } else if !paths.is_development() && daemon_request(&paths, DaemonRequest::Health).await.is_ok()
    {
        return run_service_client(&paths).await;
    }
    paths.ensure_directories()?;
    let log_directory = paths.log_dir();

    let ui = TuiHandle::detect();
    let file_appender = tracing_appender::rolling::daily(&log_directory, "agent.log");
    let (file_writer, log_guard) = tracing_appender::non_blocking(file_appender);

    let (terminal_filter, terminal_reload) = reload::Layer::new(logging::terminal_filter());
    let (file_filter, file_reload) = reload::Layer::new(logging::file_filter());
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(log_writer(ui.clone()))
                .with_target(false)
                .with_ansi(false)
                .with_filter(terminal_filter),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_target(false)
                .with_ansi(false)
                .with_filter(file_filter),
        )
        .try_init()?;
    let log_control = logging::LogControl::new(
        move |level| {
            terminal_reload
                .modify(|filter| *filter = logging::terminal_filter_for(level))
                .map_err(|error| anyhow::anyhow!("无法切换终端日志级别：{error}"))
        },
        move |level| {
            file_reload
                .modify(|filter| *filter = logging::file_filter_for(level))
                .map_err(|error| anyhow::anyhow!("无法切换文件日志级别：{error}"))
        },
    );

    // 必须在 main 结束时才释放，否则后台日志线程可能丢失最后一批事件。
    let _log_guard = log_guard;

    info!(path = %log_directory.display(), "文件日志初始化完成");

    let config = paths.load_config()?;

    // Config 包含 api_key，因此不打印完整配置。
    info!("配置文件加载完成");

    let client = model_http_client(
        &config.base_url,
        Duration::from_millis(config.request_timeout_ms),
        &config.proxy,
    )?;

    let model_name = config.model.clone();
    let mut tools_config = config.tools.clone();
    let mcp_config = config.mcp.clone();
    let mut skills_config = config.skills.clone();
    let orchestration_config = config.orchestration.clone();
    let workspace_config = config.workspace.clone();
    let lane_profiles = config.lanes.clone();
    if !paths.is_development() {
        for path in &mut skills_config.paths {
            if path.is_relative() {
                *path = paths.root().join(&*path);
            }
        }
    }
    if skills_config.enabled && !tools_config.builtin.iter().any(|name| name == "load_skill") {
        tools_config.builtin.push("load_skill".to_owned());
    }
    let provider = HttpProvider::new(client, config);

    // 本地工具与 MCP 工具共用动态发现和原子注册管线。
    let project_root = std::env::current_dir().context("无法获取项目根目录")?;
    let default_workspace = if paths.is_development() {
        project_root.clone()
    } else {
        paths.root().join("workspace")
    };
    std::fs::create_dir_all(&default_workspace)
        .with_context(|| format!("无法创建工作区：{}", default_workspace.display()))?;
    let skills = Arc::new(SkillRegistry::new(&project_root, &skills_config.paths));
    if skills_config.enabled {
        let count = skills.reload()?;
        info!(count, "Skill 目录加载完成");
    }
    let approval_hub = daemon_mode.then(ApprovalHub::default);
    let write_approver: Arc<dyn WriteApprover> = if let Some(hub) = &approval_hub {
        Arc::new(ServiceWriteApprover { hub: hub.clone() })
    } else {
        Arc::new(CliWriteApprover { ui: ui.clone() })
    };
    let command_approver: Arc<dyn CommandApprover> = if let Some(hub) = &approval_hub {
        Arc::new(ServiceCommandApprover { hub: hub.clone() })
    } else {
        Arc::new(CliCommandApprover { ui: ui.clone() })
    };
    let mcp_approver: Arc<dyn McpApprover> = if let Some(hub) = &approval_hub {
        Arc::new(ServiceMcpApprover { hub: hub.clone() })
    } else {
        Arc::new(CliMcpApprover { ui: ui.clone() })
    };
    let default_path = session_path(DEFAULT_SESSION, &paths)?;
    let mut session = Session::load_or_create(&default_path, SYSTEM_PROMPT)?;
    let work_db = work_store_for(&session)?.path().to_path_buf();
    let tools = ToolRegistry::new();
    let mut builtin = BuiltinToolProvider::new(
        project_root.clone(),
        write_approver,
        command_approver,
        tools_config,
    )
    .with_work_db(work_db);
    if skills_config.enabled {
        builtin = builtin.with_skills(Arc::clone(&skills));
    }
    let loaded_count = tools.load_from(&mut builtin).await?;
    info!(loaded_count, "内置工具动态加载完成");
    let tools = Arc::new(tools);

    for server in mcp_config
        .servers
        .into_iter()
        .filter(|server| server.enabled)
    {
        let server_name = server.name.clone();
        match McpToolProvider::connect_with_approver(server, mcp_approver.clone()).await {
            Ok(mut provider) => match tools.load_from(&mut provider).await {
                Ok(_) => {
                    let _reload_task = provider.spawn_reload_listener(Arc::clone(&tools));
                }
                Err(error) => {
                    warn!(server = server_name, error = %format!("{error:#}"), "MCP 工具注册失败");
                }
            },
            Err(error) => {
                warn!(server = server_name, error = %format!("{error:#}"), "MCP Server 连接失败，已跳过");
            }
        }
    }

    let mut work_store = work_store_for(&session)?;
    let recovery = work_store.recover_interrupted_work(Utc::now())?;
    info!(?recovery, "启动中断恢复检查完成");
    let tool_count = tools.len();
    let limits = provider.agent_limits();
    let default_workspace_root =
        workspace_config.root_for_session(DEFAULT_SESSION, &default_workspace);
    let mut orchestrator = Orchestrator::with_limits(provider, work_store, tools, limits)
        .with_project_root(default_workspace_root)
        .with_workspace_scan_timeout(Duration::from_millis(workspace_config.scan_timeout_ms))
        .with_vertical_slicing(orchestration_config.vertical_slicing)
        .with_lane_profiles(lane_profiles);
    if skills_config.enabled {
        orchestrator = orchestrator.with_skill_registry(Arc::clone(&skills));
    }
    let mut background_events = orchestrator.enable_background();

    info!(
        session_path = %session.path().display(),
        restored_messages = session.messages().len(),
        tool_count,
        "Orchestrator 初始化完成"
    );

    if daemon_mode {
        return genome_vr::lifecycle::daemon::run(DaemonRuntime {
            paths,
            session,
            orchestrator,
            background_events,
            approvals: approval_hub.context("服务审批 broker 未初始化")?,
            workspace: workspace_config,
            workspace_fallback: default_workspace,
            model: model_name,
            tool_count,
            max_tool_calls: limits.max_tool_calls,
        })
        .await;
    }

    let input = Input::open(&paths.agent_dir().join("input_history.txt"))?;
    let mut terminal = Tui::new(input, ui)?;
    terminal.show_welcome();
    terminal.set_terminal_log_level(log_control.settings().terminal);
    terminal.set_model(&model_name);
    terminal.set_session(&session_id(&session));
    terminal.set_tools(tool_count, limits.max_tool_calls);
    if let Some(activity) = orchestrator.background_activity() {
        terminal.set_background_activity(activity);
    }
    if let Some(report) = orchestrator.store().latest_execution_report()? {
        terminal.restore_execution_report(report);
    }
    sync_proposal_prompt(&orchestrator, &mut terminal)?;

    loop {
        let prompt = terminal.user_prompt_text();
        let (line, proposal_decision) = match terminal.read_line(&prompt, &mut background_events)? {
            TuiInput::Line(line) => (line, None),
            TuiInput::ProposalDecision(approved) => (String::new(), Some(approved)),
            TuiInput::Background(event) => {
                handle_background_event(event, &mut session, &mut terminal)?;
                continue;
            }
            TuiInput::Exit => break,
        };

        let text = match proposal_decision {
            Some(true) => "用户已通过 TUI 快捷键确认执行提案",
            Some(false) => "用户已通过 TUI 快捷键取消提案",
            None => line.trim(),
        };

        if text.is_empty() {
            continue;
        }

        // 斜杠命令由宿主直接处理，不发送给模型。
        if text.starts_with('/') {
            match text {
                "/exit" | "/quit" => break,
                "/help" => terminal.system_message(help_text())?,
                "/new" => {
                    match create_session(&paths).and_then(|new_session| {
                        let root = workspace_config
                            .root_for_session(&session_id(&new_session), &default_workspace);
                        activate_session(
                            &mut orchestrator,
                            &mut session,
                            new_session,
                            &mut terminal,
                            root,
                        )
                    }) {
                        Ok(()) => {
                            terminal.system_message(&format!(
                                "已创建新会话：{}",
                                session_id(&session)
                            ))?;
                        }
                        Err(error) => {
                            terminal.error_message(&format!("创建会话失败：{error:#}"))?;
                        }
                    }
                }
                "/wait" => {
                    terminal.set_status("等待后台任务");
                    let completed = tokio::time::timeout(Duration::from_secs(120), async {
                        while let Some(event) = background_events.recv().await {
                            let finished = matches!(&event, BackgroundEvent::Finished(_));
                            handle_background_event(event, &mut session, &mut terminal)?;
                            if finished {
                                return Ok::<_, anyhow::Error>(true);
                            }
                        }
                        Ok(false)
                    })
                    .await;
                    match completed {
                        Ok(Ok(true)) => {}
                        Ok(Ok(false)) => {
                            terminal.system_message("没有正在执行的后台任务。")?;
                        }
                        Ok(Err(error)) => return Err(error),
                        Err(_) => {
                            terminal.system_message("等待后台任务超时，请稍后继续。")?;
                        }
                    }
                    terminal.set_status("空闲");
                }
                "/history" => terminal.system_message(&history_text(&session))?,
                "/status" => {
                    let report = terminal.status_report();
                    terminal.system_message(&report)?;
                }
                "/status history" => match status_history_text(&orchestrator, &terminal, 1) {
                    Ok(text) => terminal.system_message(&text)?,
                    Err(error) => {
                        terminal.error_message(&format!("读取执行历史失败：{error:#}"))?;
                    }
                },
                "/notes" => match notes_text(&orchestrator, &session) {
                    Ok(text) => terminal.system_message(&text)?,
                    Err(error) => {
                        terminal.error_message(&format!("读取笔记失败：{error:#}"))?;
                    }
                },
                "/sessions" => match sessions_text(&session) {
                    Ok(text) => terminal.system_message(&text)?,
                    Err(error) => {
                        terminal.error_message(&format!("读取会话列表失败：{error:#}"))?;
                    }
                },
                _ => {
                    if handle_skill_command(text, &skills, &mut terminal)? {
                        // Skill 查看与热重载立即生效，不进入模型。
                    } else if handle_log_command(text, &log_control, &mut terminal)? {
                        // 日志开关和级别立即生效，不进入模型。
                    } else if terminal.queue_command(text)? {
                        // 队列、鼠标和面板命令立即生效，不进入模型或提交队列。
                    } else if let Some(raw_page) = text.strip_prefix("/status history ") {
                        match raw_page.trim().parse::<usize>() {
                            Ok(page) if page > 0 => {
                                match status_history_text(&orchestrator, &terminal, page) {
                                    Ok(text) => terminal.system_message(&text)?,
                                    Err(error) => {
                                        terminal.error_message(&format!(
                                            "读取执行历史失败：{error:#}"
                                        ))?;
                                    }
                                }
                            }
                            _ => {
                                terminal.error_message(
                                    "页码必须是大于 0 的整数，例如 /status history 2",
                                )?;
                            }
                        }
                    } else if let Some(id) = text.strip_prefix("/use ") {
                        let id = id.trim();

                        match open_existing_session(id, &paths).and_then(|loaded| {
                            let root = workspace_config.root_for_session(id, &default_workspace);
                            activate_session(
                                &mut orchestrator,
                                &mut session,
                                loaded,
                                &mut terminal,
                                root,
                            )
                        }) {
                            Ok(()) => {
                                terminal.system_message(&format!(
                                    "已切换到会话：{id}，共 {} 条消息",
                                    session.messages().len()
                                ))?;
                            }
                            Err(error) => {
                                terminal.error_message(&format!("切换会话失败：{error:#}"))?;
                            }
                        }
                    } else {
                        terminal
                            .system_message(&format!("未知命令：{text}，输入 /help 查看帮助"))?;
                    }
                }
            }

            continue;
        }

        // 如果一轮任务在中途失败，就恢复到这里，
        // 避免残缺的 assistant/tool 消息污染后续对话。
        let checkpoint = session.messages().len();
        let history = build_context(&session.messages()[..checkpoint], 8_000);
        terminal.set_context_chars(
            history
                .iter()
                .map(|message| {
                    message
                        .content
                        .as_deref()
                        .unwrap_or_default()
                        .chars()
                        .count()
                        + message.role.len()
                })
                .sum(),
        );

        session.messages_mut().push(Message::text("user", text));
        terminal.begin_turn();

        // 流式事件通过队列进入界面，后台完成事件不会取消正在执行的主任务。
        // 后台结果暂存到主任务提交或回滚之后，避免两份消息历史交叉写入。
        let mut pending_background = Vec::new();
        let result = {
            let (stream_sender, mut stream_receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut on_event = move |event| {
                let _ = stream_sender.send(event);
            };
            let task = async {
                if let Some(approved) = proposal_decision {
                    orchestrator
                        .resolve_pending_proposal(approved, &mut on_event)
                        .await
                } else {
                    orchestrator
                        .handle_with_context(text, &history, &mut on_event)
                        .await
                }
            };
            tokio::pin!(task);

            let result = loop {
                tokio::select! {
                    result = &mut task => break result,
                    event = stream_receiver.recv() => {
                        if let Some(event) = event
                            && let Err(error) = terminal.handle_event(event)
                        {
                            let _ = terminal.error_message(&format!("无法显示流式回答：{error}"));
                        }
                    },
                    event = background_events.recv() => {
                        if let Some(event) = event {
                            pending_background.push(event);
                        }
                    },
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if terminal.poll_view_events()? == TuiControl::Cancel {
                            break Err(anyhow::anyhow!("用户通过 Ctrl-C 取消了本轮任务"));
                        }
                    },
                    signal = tokio::signal::ctrl_c() => {
                        break match signal {
                            Ok(()) => Err(anyhow::anyhow!("用户通过 Ctrl-C 取消了本轮任务")),
                            Err(error) => Err(anyhow::anyhow!("无法监听 Ctrl-C：{error}")),
                        };
                    }
                }
            };

            while let Ok(event) = stream_receiver.try_recv() {
                terminal.handle_event(event)?;
            }
            result
        };

        // 在提交、错误处理或下一条日志之前结束整轮计时并关闭消息边界。
        terminal.finish_turn()?;
        if let Err(error) = orchestrator
            .store()
            .save_execution_report(&terminal.execution_report())
        {
            warn!(error = %format!("{error:#}"), "执行明细保存失败");
        }

        match result {
            Ok(result) => {
                // Session 只保存主对话；Lane 的工具细节由 WorkStore 单独持久化。
                session
                    .messages_mut()
                    .push(Message::text("assistant", result.answer.clone()));

                if let Err(error) = session.commit_or_rollback(checkpoint) {
                    error!(
                        error = %format!("{error:#}"),
                        "本轮回答已生成，但会话保存失败，本轮内存历史已回滚"
                    );
                }

                if !terminal.has_streamed_text() {
                    terminal.agent_message(&result.answer)?;
                }
                sync_proposal_prompt(&orchestrator, &mut terminal)?;
            }
            Err(error) => {
                session.messages_mut().truncate(checkpoint);
                terminal.set_status("执行失败");
                terminal.error_message(&format!("本轮智能体执行失败：{error:#}"))?;

                error!(
                    error = %format!("{error:#}"),
                    "本轮智能体执行失败，消息历史已回滚"
                );
            }
        }

        for event in pending_background {
            handle_background_event(event, &mut session, &mut terminal)?;
        }
    }

    info!("程序退出");
    Ok(())
}

async fn run_service_client(paths: &AppPaths) -> anyhow::Result<()> {
    if !io::stdin().is_terminal() {
        bail!("Genome 服务正在运行；非交互环境请使用 genome-vr chat <文本>");
    }
    let input = Input::open(&paths.agent_dir().join("input_history.txt"))?;
    let mut terminal = Tui::new(input, TuiHandle::detect())?;
    terminal.show_welcome();
    terminal.set_terminal_log_level(logging::LogLevel::Info);
    sync_attached_status(paths, &mut terminal).await?;

    let (background_sender, mut background_events) = tokio::sync::mpsc::unbounded_channel();
    let event_paths = paths.clone();
    tokio::spawn(async move {
        let mut reader = DaemonEventReader::connect(&event_paths, DaemonRequest::Events).await?;
        while let Some(event) = reader.next().await? {
            if let DaemonStreamEvent::Background(event) = event {
                let _ = background_sender.send(event);
            }
        }
        Ok::<(), anyhow::Error>(())
    });

    loop {
        let prompt = terminal.user_prompt_text();
        let (line, proposal_decision) = match terminal.read_line(&prompt, &mut background_events)? {
            TuiInput::Line(line) => (line, None),
            TuiInput::ProposalDecision(approved) => (String::new(), Some(approved)),
            TuiInput::Background(event) => {
                handle_attached_background(&mut terminal, event)?;
                continue;
            }
            TuiInput::Exit => break,
        };
        let text = match proposal_decision {
            Some(true) => "用户已通过 TUI 快捷键确认执行提案",
            Some(false) => "用户已通过 TUI 快捷键取消提案",
            None => line.trim(),
        };
        if text.is_empty() {
            continue;
        }
        if matches!(text, "/exit" | "/quit") {
            break;
        }
        if handle_attached_command(paths, &mut terminal, text).await? {
            continue;
        }

        terminal.begin_turn();
        let result =
            stream_attached_prompt(paths, &mut terminal, &mut background_events, text).await;
        terminal.finish_turn()?;
        result?;
        sync_attached_status(paths, &mut terminal).await?;
    }
    Ok(())
}

async fn sync_attached_status(paths: &AppPaths, terminal: &mut Tui) -> anyhow::Result<()> {
    let response = daemon_request(paths, DaemonRequest::Status).await?;
    let data = response.data;
    terminal.set_model(data["model"].as_str().unwrap_or("default"));
    terminal.set_session(data["session"].as_str().unwrap_or("default"));
    terminal.set_tools(
        data["tool_count"].as_u64().unwrap_or_default() as usize,
        data["max_tool_calls"].as_u64().unwrap_or(32) as usize,
    );
    terminal.set_pending_proposal(data["proposal"].as_str().map(str::to_owned));
    Ok(())
}

async fn handle_attached_command(
    paths: &AppPaths,
    terminal: &mut Tui,
    text: &str,
) -> anyhow::Result<bool> {
    if text == "/help" {
        terminal.system_message(
            "/status 查看状态；/sessions 列出会话；/new 新建会话；/use <id> 切换；/history 查看历史；/approvals 查看审批；/approve <id> <yes|no>；/exit 退出",
        )?;
        return Ok(true);
    }
    if terminal.queue_command(text)? {
        return Ok(true);
    }
    let request = if text == "/status" {
        DaemonRequest::Status
    } else if text == "/sessions" {
        DaemonRequest::Sessions
    } else if text == "/new" {
        DaemonRequest::NewSession
    } else if text == "/history" {
        DaemonRequest::History
    } else if let Some(id) = text.strip_prefix("/use ") {
        if id.trim().is_empty() {
            bail!("用法：/use <会话 ID>");
        }
        DaemonRequest::UseSession {
            id: id.trim().to_owned(),
        }
    } else if text == "/approvals" {
        DaemonRequest::Approvals
    } else if let Some(arguments) = text.strip_prefix("/approve ") {
        let mut parts = arguments.split_whitespace();
        let id = parts.next().context("用法：/approve <id> <yes|no>")?;
        let approved = match parts.next() {
            Some("yes" | "true" | "approve") => true,
            Some("no" | "false" | "deny") => false,
            _ => bail!("用法：/approve <id> <yes|no>"),
        };
        if parts.next().is_some() {
            bail!("用法：/approve <id> <yes|no>");
        }
        DaemonRequest::Approve {
            id: id.to_owned(),
            approved,
        }
    } else if text.starts_with('/') {
        terminal.error_message(&format!("未知客户端命令：{text}；输入 /help 查看可用命令"))?;
        return Ok(true);
    } else {
        return Ok(false);
    };
    let response = daemon_request(paths, request).await?;
    if response.data.is_array() {
        terminal.system_message(&serde_json::to_string_pretty(&response.data)?)?;
    } else {
        terminal.system_message(&response.message)?;
    }
    sync_attached_status(paths, terminal).await?;
    Ok(true)
}

async fn stream_attached_prompt(
    paths: &AppPaths,
    terminal: &mut Tui,
    background_events: &mut tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
    text: &str,
) -> anyhow::Result<()> {
    let mut events = DaemonEventReader::connect(
        paths,
        DaemonRequest::StreamPrompt {
            text: text.to_owned(),
        },
    )
    .await?;
    loop {
        tokio::select! {
            event = events.next() => {
                match event? {
                    Some(event) => handle_attached_stream_event(terminal, event)?,
                    None => break Ok(()),
                }
            },
            event = background_events.recv() => {
                if let Some(event) = event {
                    handle_attached_background(terminal, event)?;
                }
            },
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                if terminal.poll_view_events()? == TuiControl::Cancel {
                    break Err(anyhow::anyhow!("用户通过 Ctrl-C 取消了本轮任务"));
                }
            },
            signal = tokio::signal::ctrl_c() => {
                break match signal {
                    Ok(()) => Err(anyhow::anyhow!("用户通过 Ctrl-C 取消了本轮任务")),
                    Err(error) => Err(anyhow::anyhow!("无法监听 Ctrl-C：{error}")),
                };
            }
        }
    }
}

fn handle_attached_stream_event(
    terminal: &mut Tui,
    event: DaemonStreamEvent,
) -> anyhow::Result<()> {
    match event {
        DaemonStreamEvent::Event(event) => terminal.handle_event(event)?,
        DaemonStreamEvent::Background(event) => handle_attached_background(terminal, event)?,
        DaemonStreamEvent::Finished { ok, message, .. } => {
            if !ok {
                terminal.error_message(&message)?;
            } else if !terminal.has_streamed_text() && !message.is_empty() {
                terminal.agent_message(&message)?;
            }
        }
    }
    Ok(())
}

fn handle_attached_background(terminal: &mut Tui, event: BackgroundEvent) -> anyhow::Result<()> {
    match event {
        BackgroundEvent::Progress { event, .. } => terminal.handle_background_progress(event)?,
        BackgroundEvent::Finished(BackgroundResult { result, .. }) => match result {
            Ok(result) => terminal.agent_message(&result.answer)?,
            Err(error) => terminal.error_message(&format!("后台任务失败：{error}"))?,
        },
    }
    Ok(())
}

async fn handle_lifecycle_command() -> anyhow::Result<bool> {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    let Some(command) = arguments.first().map(String::as_str) else {
        return Ok(false);
    };
    let paths = AppPaths::discover()?;
    match command {
        "--version" | "-V" => {
            println!("genome-vr {}", env!("CARGO_PKG_VERSION"));
        }
        "--help" | "-h" => {
            println!(
                "Genome 长期工程智能体\n\n\
                 genome-vr                    启动交互 TUI\n\
                 genome-vr chat <文本>        通过常驻服务提交一轮请求\n\
                 genome-vr config            交互式模型配置向导\n\
                 genome-vr config edit       编辑现有模型配置\n\
                 genome-vr config show       查看生效配置并隐藏密钥\n\
                 genome-vr config init       非交互初始化模型配置\n\
                 genome-vr doctor [--fix]    检查安装、配置、数据与服务\n\
                 genome-vr service <install|start|stop|restart|status|logs|uninstall>\n\
                 genome-vr approvals         列出服务待审批请求\n\
                 genome-vr approve <id> <yes|no>\n\
                 genome-vr resolve-intervention <lane_id> <处理说明>\n\
                 genome-vr runbook <清单文件> [--local] 无模型调用，直接或本地执行沙箱 Runbook\n\
                 genome-vr report efficiency  汇总真实模型请求与缓存指标\n\
                 genome-vr update [--check|--rollback|--version <版本>|--archive <包> --checksums <文件>]"
            );
        }
        "config" => match arguments.get(1).map(String::as_str) {
            None | Some("wizard" | "edit") => {
                genome_vr::lifecycle::config_wizard::run(&paths).await?;
            }
            Some("show") => {
                println!(
                    "{}",
                    genome_vr::lifecycle::config_wizard::config_summary(&paths)?
                );
            }
            Some("init") => {
                let mut options = genome_vr::lifecycle::ConfigInitOptions::default();
                let mut index = 2;
                while index < arguments.len() {
                    let (target, value) = match arguments[index].as_str() {
                        "--api-key" => (&mut options.api_key, arguments.get(index + 1)),
                        "--base-url" => (&mut options.base_url, arguments.get(index + 1)),
                        "--model" => (&mut options.model, arguments.get(index + 1)),
                        flag => bail!("未知 config init 参数：{flag}"),
                    };
                    *target = Some(value.context("配置参数缺少值")?.clone());
                    index += 2;
                }
                let path = genome_vr::lifecycle::config_init(&paths, options)?;
                println!("配置已创建：{}", path.display());
            }
            _ => bail!("用法：genome-vr config [wizard|edit|show|init]"),
        },
        "doctor" => {
            let mut options = genome_vr::lifecycle::doctor::DoctorOptions::default();
            for argument in &arguments[1..] {
                match argument.as_str() {
                    "--fix" => options.fix = true,
                    "--json" => options.json = true,
                    "--require-service" => options.require_service = true,
                    "--model" => options.check_model = true,
                    flag => bail!("未知 doctor 参数：{flag}"),
                }
            }
            let report = genome_vr::lifecycle::doctor::run(&paths, options.clone()).await?;
            genome_vr::lifecycle::doctor::print_report(&report, options.json)?;
            if !report.healthy {
                bail!("doctor 发现必须处理的问题");
            }
        }
        "report" => {
            if arguments.get(1).map(String::as_str) != Some("efficiency") {
                bail!(
                    "用法：genome-vr report efficiency [--session <id> --lane <id> --plan <id> --work-item <id>]"
                );
            }
            println!(
                "{}",
                genome_vr::lifecycle::report::efficiency(&paths, &arguments[2..])?
            );
        }
        "service" => {
            let action = match arguments.get(1).map(String::as_str) {
                Some("install") => genome_vr::lifecycle::service::ServiceAction::Install,
                Some("start") => genome_vr::lifecycle::service::ServiceAction::Start,
                Some("stop") => genome_vr::lifecycle::service::ServiceAction::Stop,
                Some("restart") => genome_vr::lifecycle::service::ServiceAction::Restart,
                Some("status") => genome_vr::lifecycle::service::ServiceAction::Status,
                Some("logs") => genome_vr::lifecycle::service::ServiceAction::Logs,
                Some("uninstall") => genome_vr::lifecycle::service::ServiceAction::Uninstall,
                Some("run") => return Ok(false),
                _ => bail!(
                    "用法：genome-vr service <install|start|stop|restart|status|logs|uninstall>"
                ),
            };
            genome_vr::lifecycle::service::run(&paths, action).await?;
        }
        "chat" => {
            let text = arguments[1..].join(" ");
            if text.trim().is_empty() {
                bail!("用法：genome-vr chat <文本>");
            }
            let response = daemon_request(&paths, DaemonRequest::Prompt { text }).await?;
            println!("{}", response.message);
            if !response.ok {
                bail!("服务请求失败");
            }
        }
        "approvals" => {
            let response = daemon_request(&paths, DaemonRequest::Approvals).await?;
            println!("{}", serde_json::to_string_pretty(&response.data)?);
        }
        "approve" => {
            let id = arguments
                .get(1)
                .context("用法：genome-vr approve <id> <yes|no>")?;
            let approved = match arguments.get(2).map(String::as_str) {
                Some("yes" | "true" | "approve") => true,
                Some("no" | "false" | "deny") => false,
                _ => bail!("用法：genome-vr approve <id> <yes|no>"),
            };
            let response = daemon_request(
                &paths,
                DaemonRequest::Approve {
                    id: id.clone(),
                    approved,
                },
            )
            .await?;
            println!("{}", response.message);
            if !response.ok {
                bail!("审批提交失败");
            }
        }
        "resolve-intervention" => {
            let lane_id = arguments
                .get(1)
                .context("用法：genome-vr resolve-intervention <lane_id> <处理说明>")?;
            let resolution = arguments[2..].join(" ");
            if resolution.trim().is_empty() {
                bail!("用法：genome-vr resolve-intervention <lane_id> <处理说明>");
            }
            let response = daemon_request(
                &paths,
                DaemonRequest::ResolveIntervention {
                    lane_id: lane_id.clone(),
                    resolution,
                },
            )
            .await?;
            println!("{}", response.message);
            if !response.ok {
                bail!("人工处理提交失败");
            }
        }
        "runbook" => {
            let path = arguments
                .get(1)
                .context("用法：genome-vr runbook <清单文件>")?;
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("无法读取 Runbook：{path}"))?;
            let book: genome_vr::runbook::Runbook =
                serde_json::from_str(&text).context("Runbook 不是有效 JSON")?;
            if arguments
                .get(2)
                .is_some_and(|argument| argument == "--local")
            {
                let default_path = session_path(DEFAULT_SESSION, &paths)?;
                let session = Session::load_or_create(&default_path, SYSTEM_PROMPT)?;
                let work_db = work_store_for(&session)?.path().to_path_buf();
                let workspace = paths.load_config()?.workspace;
                let root =
                    workspace.root_for_session(DEFAULT_SESSION, &paths.root().join("workspace"));
                let tool = RunRunbookTool::new(
                    root,
                    Arc::new(CliCommandApprover {
                        ui: TuiHandle::detect(),
                    }),
                    work_db,
                );
                let output = tool.execute(&text)?;
                println!("{output}");
                let result: genome_vr::runbook::RunbookResult = serde_json::from_str(&output)?;
                if result.status != genome_vr::runbook::RunbookStatus::Succeeded {
                    bail!("Runbook 执行失败");
                }
                return Ok(true);
            }
            let response = daemon_request(&paths, DaemonRequest::Runbook { book }).await?;
            println!("{}", response.message);
            println!("{}", serde_json::to_string_pretty(&response.data)?);
            if !response.ok {
                bail!("Runbook 执行失败");
            }
        }
        "update" => {
            let mut options = genome_vr::lifecycle::update::UpdateOptions::default();
            let mut index = 1;
            while index < arguments.len() {
                match arguments[index].as_str() {
                    "--check" => options.check = true,
                    "--rollback" => options.rollback = true,
                    "--version" => {
                        options.version = Some(
                            arguments
                                .get(index + 1)
                                .context("--version 缺少值")?
                                .clone(),
                        );
                        index += 1;
                    }
                    "--repository" => {
                        options.repository = Some(
                            arguments
                                .get(index + 1)
                                .context("--repository 缺少值")?
                                .clone(),
                        );
                        index += 1;
                    }
                    "--archive" => {
                        options.archive =
                            Some(arguments.get(index + 1).context("--archive 缺少值")?.into());
                        index += 1;
                    }
                    "--checksums" => {
                        options.checksums = Some(
                            arguments
                                .get(index + 1)
                                .context("--checksums 缺少值")?
                                .into(),
                        );
                        index += 1;
                    }
                    flag => bail!("未知 update 参数：{flag}"),
                }
                index += 1;
            }
            genome_vr::lifecycle::update::run(&paths, options).await?;
        }
        _ => bail!("未知命令：{command}；使用 --help 查看可用命令"),
    }
    Ok(true)
}

fn session_id(session: &Session) -> String {
    session
        .path()
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// 将会话 ID 映射到 sessions 目录。
///
/// 不接受斜杠、点号或路径分隔符，避免 /use 被用于读取任意路径。
fn session_path(id: &str, paths: &AppPaths) -> anyhow::Result<PathBuf> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));

    if !valid {
        bail!("会话 ID 只能包含 ASCII 字母、数字、- 和 _");
    }

    Ok(paths.sessions_dir().join(format!("{id}.jsonl")))
}

fn create_session(paths: &AppPaths) -> anyhow::Result<Session> {
    // 纳秒和进程 ID 降低同一台机器上重复命名的概率。
    let id = format!(
        "{}-{}",
        Utc::now().format("%Y%m%dT%H%M%S%9fZ"),
        std::process::id()
    );

    Session::load_or_create(&session_path(&id, paths)?, SYSTEM_PROMPT)
}

fn open_existing_session(id: &str, paths: &AppPaths) -> anyhow::Result<Session> {
    let path = session_path(id, paths)?;

    if !path.is_file() {
        bail!("会话不存在：{id}");
    }

    Session::load_or_create(&path, SYSTEM_PROMPT)
}

fn work_db_path(session: &Session) -> anyhow::Result<PathBuf> {
    let sessions = session.path().parent().context("Session 缺少目录")?;
    let root = sessions.parent().context("Session 缺少数据根目录")?;
    Ok(root
        .join(".agent")
        .join(session_id(session))
        .join("work.db"))
}

fn work_store_for(session: &Session) -> anyhow::Result<WorkStore> {
    WorkStore::open(&work_db_path(session)?)
}

fn handle_skill_command(
    command: &str,
    registry: &SkillRegistry,
    terminal: &mut Tui,
) -> anyhow::Result<bool> {
    match command {
        "/skills" => {
            let summaries = registry.summaries();
            if summaries.is_empty() {
                terminal.system_message(
                    "当前没有可用 Skill。请检查 [skills] 配置；每个技能目录应包含 SKILL.md。",
                )?;
            } else {
                let catalog = summaries
                    .iter()
                    .map(|skill| format!("- {}：{}", skill.name, skill.description))
                    .collect::<Vec<_>>()
                    .join("\n");
                terminal.system_message(&format!(
                    "可用 Skill：{} 个\n{}\n/skills reload 重新扫描目录",
                    summaries.len(),
                    catalog
                ))?;
            }
            Ok(true)
        }
        "/skills reload" => match registry.reload() {
            Ok(count) => {
                terminal.system_message(&format!("Skill 热重载完成，当前共 {count} 个。"))?;
                Ok(true)
            }
            Err(error) => {
                terminal.error_message(&format!("Skill 热重载失败，已保留旧目录：{error:#}"))?;
                Ok(true)
            }
        },
        _ => Ok(false),
    }
}

fn handle_log_command(
    command: &str,
    control: &logging::LogControl,
    terminal: &mut Tui,
) -> anyhow::Result<bool> {
    let parts = command.split_whitespace().collect::<Vec<_>>();
    if parts.first() != Some(&"/log") {
        return Ok(false);
    }
    if parts.len() == 1 {
        terminal.queue_command("/log")?;
        return Ok(true);
    }

    let (destination, raw_level) = match parts.as_slice() {
        [_, level] => ("terminal", *level),
        [_, "terminal", level] => ("terminal", *level),
        [_, "file", level] => ("file", *level),
        _ => {
            terminal.error_message(
                "用法：/log [off|error|warn|info|debug|trace]，或 /log file <级别>",
            )?;
            return Ok(true);
        }
    };
    let level = if raw_level.eq_ignore_ascii_case("on") {
        Some(logging::LogLevel::Debug)
    } else {
        logging::LogLevel::parse(raw_level)
    };
    let Some(level) = level else {
        terminal.error_message(&format!("未知日志级别：{raw_level}"))?;
        return Ok(true);
    };

    if destination == "file" {
        control.set_file(level)?;
    } else {
        control.set_terminal(level)?;
        terminal.set_terminal_log_level(level);
    }
    let settings = control.settings();
    terminal.system_message(&format!(
        "日志已更新：终端 {} · 文件 {}",
        settings.terminal.as_str().to_ascii_uppercase(),
        settings.file.as_str().to_ascii_uppercase()
    ))?;
    Ok(true)
}

fn sync_proposal_prompt(
    orchestrator: &Orchestrator<HttpProvider>,
    terminal: &mut Tui,
) -> anyhow::Result<()> {
    let detail = if let Some(proposal) = orchestrator.pending_proposal()? {
        let target = orchestrator.store().proposal_target(&proposal.id)?;
        let action = match proposal.action {
            ProposalAction::NewLane => "新建任务 Lane",
            ProposalAction::ContinueLane => "继续已有任务 Lane",
        };
        Some(format!(
            "目标：{}\n目标版本：v{}\n执行方式：{action}\n\n最新执行内容：\n{}",
            target.objective, target.version, target.execution_input
        ))
    } else {
        None
    };
    terminal.set_pending_proposal(detail);
    Ok(())
}

fn activate_session(
    orchestrator: &mut Orchestrator<HttpProvider>,
    session: &mut Session,
    loaded: Session,
    terminal: &mut Tui,
    project_root: std::path::PathBuf,
) -> anyhow::Result<()> {
    // 先成功打开对应工作库，再同时切换，避免 Session 与 Lane 存储错配。
    let mut store = work_store_for(&loaded)?;
    let recovery = store.recover_interrupted_work(Utc::now())?;
    info!(?recovery, "Session 切换中断恢复检查完成");
    let report = store.latest_execution_report()?;
    let session_path = loaded.path().to_path_buf();
    let id = session_id(&loaded);
    orchestrator.replace_store(store);
    orchestrator.set_project_root(project_root);
    *session = loaded;
    terminal.set_session(&id);
    terminal.set_context_chars(0);
    terminal.restore_execution_report(report.unwrap_or(ExecutionReport {
        elapsed_ms: 0,
        model_requests: Vec::new(),
        tool_calls: Vec::new(),
        lane_id: None,
        execution_id: None,
        ..Default::default()
    }));
    sync_proposal_prompt(orchestrator, terminal)?;

    info!(session_path = %session_path.display(), "Session 与 Lane 工作库已同步切换");
    Ok(())
}

fn sessions_text(current: &Session) -> anyhow::Result<String> {
    let current_id = session_id(current);
    let mut sessions = Vec::new();

    let directory = current.path().parent().context("Session 缺少目录")?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }

        if let Some(id) = path.file_stem() {
            sessions.push(id.to_string_lossy().into_owned());
        }
    }

    sessions.sort();

    let mut output = "会话列表：\n".to_owned();
    for id in sessions {
        let marker = if id == current_id { "*" } else { " " };
        output.push_str(&format!("  {marker} {id}\n"));
    }
    output.push_str("  使用 /use <id> 切换会话");
    Ok(output)
}

fn handle_background_event(
    event: BackgroundEvent,
    session: &mut Session,
    terminal: &mut Tui,
) -> anyhow::Result<()> {
    match event {
        BackgroundEvent::Progress {
            session_path,
            event,
        } => {
            if session_path == work_db_path(session)? {
                terminal.handle_background_progress(event)?;
            }
            Ok(())
        }
        BackgroundEvent::Finished(event) => handle_background_result(event, session, terminal),
    }
}

fn handle_background_result(
    event: BackgroundResult,
    session: &mut Session,
    terminal: &mut Tui,
) -> anyhow::Result<()> {
    if event.session_path != work_db_path(session)? {
        info!(
            session_path = %event.session_path.display(),
            "后台任务已完成，结果已保存在对应 Session 工作库"
        );
        terminal.system_message("一个其他会话的后台任务已完成，结果已保存到对应工作库。")?;
        return Ok(());
    }

    match event.result {
        Ok(result) => {
            let checkpoint = session.messages().len();
            session
                .messages_mut()
                .push(Message::text("assistant", result.answer.clone()));
            session.commit_or_rollback(checkpoint)?;

            info!(lane_id = ?result.lane_id, "后台任务完成并写回主 Session");
            terminal.agent_message(&result.answer)?;
        }
        Err(error) => {
            terminal.set_status("后台任务失败");
            terminal.error_message(&format!("后台任务失败：{error}"))?;
        }
    }

    Ok(())
}

fn status_history_text(
    orchestrator: &Orchestrator<HttpProvider>,
    terminal: &Tui,
    page: usize,
) -> anyhow::Result<String> {
    const PAGE_SIZE: usize = 5;

    if page == 0 {
        bail!("页码必须大于 0");
    }
    let total = orchestrator.store().execution_report_count()?;
    if total == 0 {
        return Ok("暂无历史执行报告。".to_owned());
    }
    let page_count = total.div_ceil(PAGE_SIZE as u64) as usize;
    if page > page_count {
        bail!("页码超出范围：共 {page_count} 页");
    }

    let reports = orchestrator
        .store()
        .execution_reports(PAGE_SIZE, (page - 1) * PAGE_SIZE)?;
    let mut output = format!(
        "执行历史：第 {page}/{page_count} 页 · 共 {total} 轮\n使用 /status history <页码> 翻页"
    );
    for stored in reports {
        let created_at = stored
            .created_at
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S %:z");
        output.push_str(&format!(
            "\n\n报告 #{} · {}\n{}",
            stored.id,
            created_at,
            terminal.format_execution_report(&stored.report)
        ));
    }
    Ok(output)
}

fn history_text(session: &Session) -> String {
    let mut output = format!("当前会话：{}\n", session.path().display());

    for (index, message) in session.messages().iter().enumerate() {
        let content = message.content.as_deref().unwrap_or("<无文本>");

        // 将多行内容压成一行，避免一条消息破坏整个列表布局。
        let normalized = content.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview = normalized.chars().take(100).collect::<String>();
        output.push_str(&format!("{index:>3} {:<9} {}\n", message.role, preview));
    }

    output.trim_end().to_owned()
}

fn notes_text(
    orchestrator: &Orchestrator<HttpProvider>,
    session: &Session,
) -> anyhow::Result<String> {
    let store = orchestrator.store();
    let discussions = store.list_discussions()?;

    let mut output = format!(
        "主对话记录：{}\n讨论与笔记数据库：.agent/{}/work.db",
        session.path().display(),
        session_id(session)
    );

    if discussions.is_empty() {
        output.push_str("\n当前 Session 还没有讨论笔记。");
        return Ok(output);
    }

    for discussion in discussions {
        output.push_str(&format!(
            "\n\n讨论：{} [{}]（{}）",
            discussion.topic,
            discussion.status.as_str(),
            discussion.id
        ));

        if let Some(summary) = &discussion.summary {
            output.push_str(&format!("\n  概要：{summary}"));
        }

        for proposal in store.proposals_for_discussion(&discussion.id)? {
            let action = match proposal.action {
                genome_vr::discussion::ProposalAction::NewLane => "新建 Lane",
                genome_vr::discussion::ProposalAction::ContinueLane => "继续已有 Lane",
            };
            output.push_str(&format!(
                "\n  提案：{}；动作：{}；类型：{}；状态：{}",
                proposal.id,
                action,
                proposal.task_class,
                proposal.status.as_str()
            ));
            output.push_str(&format!(
                "\n    创建时间：{}",
                proposal.created_at.to_rfc3339()
            ));
            if let Some(expires_at) = proposal.expires_at {
                output.push_str(&format!("\n    失效时间：{}", expires_at.to_rfc3339()));
            }
            if let Some(lane_id) = &proposal.target_lane_id {
                output.push_str(&format!("\n    目标 Lane：{lane_id}"));
            }
            output.push_str(&format!("\n    内容哈希：{}", proposal.content_hash));
        }

        let notes = store.notes_for_discussion(&discussion.id)?;
        for note in notes {
            output.push_str(&format!(
                "\n  v{} [{}] {}（{}）",
                note.version,
                note.kind.as_str(),
                note.title,
                note.created_at.to_rfc3339()
            ));
            output.push_str(&format!("\n    内容：{}", note.content));
            for fact in note.facts {
                output.push_str(&format!("\n    事实：{fact}"));
            }
            output.push_str(&format!("\n    来源：{}", note.sources.join(",")));
            output.push_str(&format!("\n    内容哈希：{}", note.content_hash));
            if !note.open_questions.is_empty() {
                output.push_str(&format!(
                    "\n    未决问题：{}",
                    note.open_questions.join("；")
                ));
            }
        }
    }

    Ok(output)
}

fn help_text() -> &'static str {
    "F1 / Ctrl+P 打开命令面板\n\
     F2           查看本轮状态\n\
     F3 / /mouse  切换鼠标捕获与原生选择复制\n\
     F4 / Ctrl+Q  打开输入队列\n\
     F5 / /log    打开终端日志级别菜单\n\
     /log file <级别> 独立调整文件日志\n\
     Delete       删除选中队列项\n\
     Ctrl+D       清空输入队列\n\
     Y / N / Esc  批准或拒绝工具审批\n\
     提案弹窗     Y 执行 · N 取消 · D/Esc 讨论\n\
     /new          创建新会话\n\
     /wait         等待后台任务完成\n\
     /history      查看当前会话\n\
     /status       查看本轮模型与工具明细\n\
     /status history [页码] 查看历史执行报告\n\
     /queue        查看待提交输入队列\n\
     /queue drop <序号> 删除指定输入\n\
     /queue clear  清空待提交输入\n\
     /skills       查看可用 Skill\n\
     /skills reload 重新扫描 Skill 目录\n\
     /notes        查看讨论与笔记\n\
     /sessions     列出会话，* 表示当前会话\n\
     /use <id>     切换会话\n\
     /help         显示帮助\n\
     /exit         退出"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_commands_switch_terminal_and_file_independently() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut terminal = Tui::new(input, TuiHandle::new(false))?;
        let control = logging::LogControl::new(|_| Ok(()), |_| Ok(()));

        assert!(handle_log_command("/log off", &control, &mut terminal)?);
        assert_eq!(control.settings().terminal, logging::LogLevel::Off);
        assert!(handle_log_command(
            "/log file trace",
            &control,
            &mut terminal
        )?);
        assert_eq!(control.settings().file, logging::LogLevel::Trace);
        assert_eq!(control.settings().terminal, logging::LogLevel::Off);
        Ok(())
    }
}
