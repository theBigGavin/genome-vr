mod session;

use genome_vr::{
    background::BackgroundResult,
    config::Config,
    context::build_context,
    input::Input,
    logging,
    model::{HttpProvider, Message},
    orchestrator::Orchestrator,
    terminal::{Terminal, log_writer},
    tool::{
        CommandApprover, ListDirTool, PatchFileTool, ReadFileTool, RunCommandTool, SearchTextTool,
        ToolRegistry, WriteApprover, WriteFileTool,
    },
    work::WorkStore,
};

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use chrono::Utc;
use session::Session;
use similar::{ChangeTag, TextDiff};
use tracing::{error, info, warn};
use tracing_subscriber::{Layer as _, layer::SubscriberExt, util::SubscriberInitExt};

const SESSION_DIR: &str = "sessions";
const DEFAULT_SESSION: &str = "default";

const SYSTEM_PROMPT: &str = "你是一个简洁、准确的编程助手。\
     需要了解项目时，优先使用可用工具获取真实信息，不要猜测文件内容。\
     工具尚未返回结果时，不要声称已经读取或查看。\
     如果工具执行失败，说明原因并选择合理的替代方案。";

/// 终端写入审批：只有用户完整输入 yes 才批准。
struct CliWriteApprover;

impl WriteApprover for CliWriteApprover {
    fn approve(&self, path: &Path, existing: Option<&str>, new_content: &str) -> bool {
        println!("\n模型请求修改文件：{}", path.display());
        print_change_diff(existing.unwrap_or(""), new_content);
        print!("输入 yes 批准写入，其他输入拒绝：");

        if let Err(error) = io::stdout().flush() {
            eprintln!("无法显示写入确认提示：{error}");
            return false;
        }

        let mut answer = String::new();
        match io::stdin().read_line(&mut answer) {
            Ok(_) => answer.trim() == "yes",
            Err(error) => {
                eprintln!("读取写入确认失败：{error}");
                false
            }
        }
    }
}

/// 命令审批与文件审批分离，授权写入不代表授权执行命令。
struct CliCommandApprover;

impl CommandApprover for CliCommandApprover {
    fn approve(&self, program: &str, args: &[String], working_dir: &Path) -> bool {
        println!("\n模型请求执行命令：{program} {args:?}");
        println!("工作目录：{}", working_dir.display());
        print!("输入 yes 批准执行，其他输入拒绝：");

        if let Err(error) = io::stdout().flush() {
            eprintln!("无法显示命令确认提示：{error}");
            return false;
        }

        let mut answer = String::new();
        match io::stdin().read_line(&mut answer) {
            Ok(_) => answer.trim() == "yes",
            Err(error) => {
                eprintln!("读取命令确认失败：{error}");
                false
            }
        }
    }
}

fn print_change_diff(existing: &str, new_content: &str) {
    const MAX_DIFF_LINES: usize = 300;

    let diff = TextDiff::from_lines(existing, new_content);
    let mut changes = diff.iter_all_changes();

    for change in changes.by_ref().take(MAX_DIFF_LINES) {
        let marker = match change.tag() {
            ChangeTag::Delete => "-",
            ChangeTag::Insert => "+",
            ChangeTag::Equal => " ",
        };
        print!("{marker}{change}");
    }

    if changes.next().is_some() {
        println!("\n……diff 已截断，请读取文件确认完整变更");
    }

    println!();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_directory = Path::new(".agent/logs");
    fs::create_dir_all(log_directory).context("无法创建日志目录")?;

    let file_appender = tracing_appender::rolling::daily(log_directory, "agent.log");
    let (file_writer, log_guard) = tracing_appender::non_blocking(file_appender);

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(log_writer())
                .with_target(false)
                .with_ansi(false)
                .with_filter(logging::terminal_filter()),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_target(false)
                .with_ansi(false)
                .with_filter(logging::file_filter()),
        )
        .try_init()?;

    // 必须在 main 结束时才释放，否则后台日志线程可能丢失最后一批事件。
    let _log_guard = log_guard;

    info!(path = %log_directory.display(), "文件日志初始化完成");

    let config = Config::load("config.toml")?;

    // Config 包含 api_key，因此不打印完整配置。
    info!("配置文件加载完成");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;

    let provider = HttpProvider::new(client, config);
    //注册工具
    let project_root = std::env::current_dir().context("无法获取项目根目录")?;
    let mut tools = ToolRegistry::new();
    tools.register(ReadFileTool)?;
    tools.register(ListDirTool)?;
    tools.register(WriteFileTool::new(
        project_root.clone(),
        Arc::new(CliWriteApprover),
    ))?;
    tools.register(PatchFileTool::new(
        project_root.clone(),
        Arc::new(CliWriteApprover),
    ))?;
    tools.register(RunCommandTool::new(
        project_root,
        Arc::new(CliCommandApprover),
    ))?;

    // 搜索是可选能力：未安装 rg 时禁用该工具，不影响其他功能。
    match SearchTextTool::detect() {
        Ok(search) => tools.register(search)?,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "rg 不可用，search_text 未注册");
        }
    }

    // spawn_blocking 执行工具时需要共享注册表，并保证其生命周期足够长。
    let tools = Arc::new(tools);

    fs::create_dir_all(SESSION_DIR).context("无法创建会话目录")?;

    let default_path = session_path(DEFAULT_SESSION)?;

    let mut session = Session::load_or_create(&default_path, SYSTEM_PROMPT)?;
    let work_store = work_store_for(&session)?;
    let tool_count = tools.len();
    let limits = provider.agent_limits();
    let mut orchestrator = Orchestrator::with_limits(provider, work_store, tools, limits);
    let mut background_events = orchestrator.enable_background();

    info!(
        session_path = %session.path().display(),
        restored_messages = session.messages().len(),
        tool_count,
        "Orchestrator 初始化完成"
    );

    let mut input = Input::open(Path::new(".agent/input_history.txt"))?;
    let mut terminal = Terminal::stdout();

    loop {
        let prompt = terminal.user_prompt_text();
        let Some(line) = input.read_line(&prompt)? else {
            break;
        };

        let text = line.trim();

        if text.is_empty() {
            continue;
        }

        // 斜杠命令由宿主直接处理，不发送给模型。
        if text.starts_with('/') {
            match text {
                "/exit" | "/quit" => {
                    break;
                }

                "/help" => {
                    print_help();
                }

                "/new" => match create_session().and_then(|new_session| {
                    activate_session(&mut orchestrator, &mut session, new_session)
                }) {
                    Ok(()) => {
                        println!(
                            "已创建新会话：{}\n",
                            session.path().file_stem().unwrap().to_string_lossy()
                        );
                    }
                    Err(error) => {
                        eprintln!("创建会话失败：{error:#}\n");
                    }
                },

                "/wait" => {
                    match tokio::time::timeout(Duration::from_secs(120), background_events.recv())
                        .await
                    {
                        Ok(Some(event)) => {
                            handle_background_result(event, &mut session, &mut terminal)?;
                        }
                        Ok(None) => {
                            println!("没有正在执行的后台任务。\n");
                        }
                        Err(_) => {
                            println!("等待后台任务超时，请稍后继续。\n");
                        }
                    }
                }

                "/history" => {
                    print_history(&session);
                }

                "/notes" => match print_notes(&orchestrator, &session) {
                    Ok(()) => {}
                    Err(error) => {
                        eprintln!("读取笔记失败：{error:#}\n");
                    }
                },

                "/sessions" => match list_sessions(&session) {
                    Ok(()) => {}
                    Err(error) => {
                        eprintln!("读取会话列表失败：{error:#}\n");
                    }
                },

                _ => {
                    if let Some(id) = text.strip_prefix("/use ") {
                        let id = id.trim();

                        match open_existing_session(id).and_then(|loaded| {
                            activate_session(&mut orchestrator, &mut session, loaded)
                        }) {
                            Ok(()) => {
                                println!(
                                    "已切换到会话：{id}，共 {} 条消息\n",
                                    session.messages().len()
                                );
                            }
                            Err(error) => {
                                eprintln!("切换会话失败：{error:#}\n");
                            }
                        }
                    } else {
                        println!("未知命令：{text}，输入 /help 查看帮助\n");
                    }
                }
            }

            continue;
        }

        // 如果一轮任务在中途失败，就恢复到这里，
        // 避免残缺的 assistant/tool 消息污染后续对话。
        let checkpoint = session.messages().len();
        let history = build_context(&session.messages()[..checkpoint], 8_000);

        session.messages_mut().push(Message::text("user", text));

        terminal.begin_turn();

        let mut on_event = |event| {
            if let Err(error) = terminal.handle_event(event) {
                eprintln!("无法显示流式回答：{error}");
            }
        };

        // 运行期间 Ctrl-C 只取消本轮任务，不直接退出整个 CLI。
        let result = tokio::select! {
            result = orchestrator.handle_with_context(text, &history, &mut on_event) => result,
            event = background_events.recv() => {
                if let Some(event) = event {
                    handle_background_result(event, &mut session, &mut terminal)?;
                }
                continue;
            },
            signal = tokio::signal::ctrl_c() => {
                match signal {
                    Ok(()) => Err(anyhow::anyhow!("用户通过 Ctrl-C 取消了本轮任务")),
                    Err(error) => Err(anyhow::anyhow!("无法监听 Ctrl-C：{error}")),
                }
            }
        };

        // 在提交、错误处理或下一条日志之前关闭消息边界。
        terminal.finish_agent_message()?;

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
            }
            Err(error) => {
                session.messages_mut().truncate(checkpoint);

                error!(
                    error = %format!("{error:#}"),
                    "本轮智能体执行失败，消息历史已回滚"
                );
            }
        }
    }

    info!("程序退出");
    Ok(())
}

/// 将会话 ID 映射到 sessions 目录。
///
/// 不接受斜杠、点号或路径分隔符，避免 /use 被用于读取任意路径。
fn session_path(id: &str) -> anyhow::Result<PathBuf> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));

    if !valid {
        bail!("会话 ID 只能包含 ASCII 字母、数字、- 和 _");
    }

    Ok(Path::new(SESSION_DIR).join(format!("{id}.jsonl")))
}

fn create_session() -> anyhow::Result<Session> {
    // 纳秒和进程 ID 降低同一台机器上重复命名的概率。
    let id = format!(
        "{}-{}",
        Utc::now().format("%Y%m%dT%H%M%S%9fZ"),
        std::process::id()
    );

    Session::load_or_create(&session_path(&id)?, SYSTEM_PROMPT)
}

fn open_existing_session(id: &str) -> anyhow::Result<Session> {
    let path = session_path(id)?;

    if !path.is_file() {
        bail!("会话不存在：{id}");
    }

    Session::load_or_create(&path, SYSTEM_PROMPT)
}

fn work_db_path(session: &Session) -> anyhow::Result<PathBuf> {
    let id = session
        .path()
        .file_stem()
        .context("会话路径缺少 ID")?
        .to_string_lossy();

    Ok(Path::new(".agent").join(id.as_ref()).join("work.db"))
}

fn work_store_for(session: &Session) -> anyhow::Result<WorkStore> {
    WorkStore::open(&work_db_path(session)?)
}

fn activate_session(
    orchestrator: &mut Orchestrator<HttpProvider>,
    session: &mut Session,
    loaded: Session,
) -> anyhow::Result<()> {
    // 先成功打开对应工作库，再同时切换，避免 Session 与 Lane 存储错配。
    let store = work_store_for(&loaded)?;
    let session_path = loaded.path().to_path_buf();
    orchestrator.replace_store(store);
    *session = loaded;

    info!(session_path = %session_path.display(), "Session 与 Lane 工作库已同步切换");
    Ok(())
}

fn list_sessions(current: &Session) -> anyhow::Result<()> {
    let current_id = current
        .path()
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();

    let mut sessions = Vec::new();

    for entry in fs::read_dir(SESSION_DIR)? {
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

    println!("会话列表：");

    for id in sessions {
        let marker = if id == current_id { "*" } else { " " };

        println!("  {marker} {id}");
    }

    println!("  使用 /use <id> 切换会话\n");
    Ok(())
}

fn handle_background_result(
    event: BackgroundResult,
    session: &mut Session,
    terminal: &mut Terminal<io::Stdout>,
) -> anyhow::Result<()> {
    if event.session_path != work_db_path(session)? {
        info!(
            session_path = %event.session_path.display(),
            "后台任务已完成，结果已保存在对应 Session 工作库"
        );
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
            eprintln!("后台任务失败：{error}\n");
        }
    }

    Ok(())
}

fn print_history(session: &Session) {
    println!("当前会话：{}", session.path().display());

    for (index, message) in session.messages().iter().enumerate() {
        let content = message.content.as_deref().unwrap_or("<无文本>");

        // 将多行内容压成一行，避免一条消息破坏整个列表布局。
        let normalized = content.split_whitespace().collect::<Vec<_>>().join(" ");

        let preview = normalized.chars().take(100).collect::<String>();

        println!("{index:>3} {:<9} {}", message.role, preview);
    }

    println!();
}

fn print_notes(orchestrator: &Orchestrator<HttpProvider>, session: &Session) -> anyhow::Result<()> {
    let store = orchestrator.store();
    let discussions = store.list_discussions()?;

    println!("主对话记录：{}", session.path().display());
    println!(
        "讨论与笔记数据库：.agent/{}/work.db",
        session
            .path()
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
    );

    if discussions.is_empty() {
        println!("当前 Session 还没有讨论笔记。\n");
        return Ok(());
    }

    for discussion in discussions {
        println!(
            "\n讨论：{} [{}]（{}）",
            discussion.topic,
            discussion.status.as_str(),
            discussion.id
        );

        if let Some(summary) = &discussion.summary {
            println!("  概要：{summary}");
        }

        for proposal in store.proposals_for_discussion(&discussion.id)? {
            let action = match proposal.action {
                genome_vr::discussion::ProposalAction::NewLane => "新建 Lane",
                genome_vr::discussion::ProposalAction::ContinueLane => "继续已有 Lane",
            };
            println!(
                "  提案：{}；动作：{}；类型：{}；状态：{}",
                proposal.id,
                action,
                proposal.task_class,
                proposal.status.as_str()
            );
            println!("    创建时间：{}", proposal.created_at.to_rfc3339());
            if let Some(expires_at) = proposal.expires_at {
                println!("    失效时间：{}", expires_at.to_rfc3339());
            }
            if let Some(lane_id) = &proposal.target_lane_id {
                println!("    目标 Lane：{lane_id}");
            }
            println!("    内容哈希：{}", proposal.content_hash);
        }

        let notes = store.notes_for_discussion(&discussion.id)?;
        for note in notes {
            println!(
                "  v{} [{}] {}（{}）",
                note.version,
                note.kind.as_str(),
                note.title,
                note.created_at.to_rfc3339()
            );
            println!("    内容：{}", note.content);
            for fact in note.facts {
                println!("    事实：{fact}");
            }
            println!("    来源：{}", note.sources.join(","));
            println!("    内容哈希：{}", note.content_hash);
            if !note.open_questions.is_empty() {
                println!("    未决问题：{}", note.open_questions.join("；"));
            }
        }
    }

    println!();
    Ok(())
}

fn print_help() {
    println!(
        "/new          创建新会话\n\
         /wait         等待后台任务完成\n\
         /history      查看当前会话\n\
         /notes        查看讨论与笔记\n\
         /sessions     列出会话，* 表示当前会话\n\
         /use <id>     切换会话\n\
         /help         显示帮助\n\
         /exit         退出\n"
    );
}
