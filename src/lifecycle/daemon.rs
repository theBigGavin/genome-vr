use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use chrono::Utc;
use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Mutex as AsyncMutex, Notify},
};
use uuid::Uuid;

use crate::{
    background::{BackgroundEvent, BackgroundResult},
    context::build_context,
    lifecycle::{AppPaths, DaemonRequest, DaemonResponse},
    model::{HttpProvider, Message},
    orchestrator::Orchestrator,
    session::Session,
    tool::{CommandApprover, McpApprover, WriteApprover},
    work::WorkStore,
};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Serialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub kind: String,
    pub detail: String,
}

#[derive(Default)]
struct ApprovalState {
    pending: BTreeMap<String, (ApprovalRequest, Option<bool>)>,
}

/// 服务审批 broker：工具线程等待，客户端通过 Socket 查询并裁决。
#[derive(Clone, Default)]
pub struct ApprovalHub {
    state: Arc<(Mutex<ApprovalState>, Condvar)>,
}

impl ApprovalHub {
    pub fn request(&self, kind: &str, detail: String) -> bool {
        let id = Uuid::new_v4().to_string();
        let request = ApprovalRequest {
            id: id.clone(),
            kind: kind.to_owned(),
            detail,
        };
        let (lock, signal) = &*self.state;
        let mut state = match lock.lock() {
            Ok(state) => state,
            Err(_) => return false,
        };
        state.pending.insert(id.clone(), (request, None));
        let deadline = Instant::now() + APPROVAL_TIMEOUT;
        loop {
            let decided = state.pending.get(&id).and_then(|(_, decision)| *decision);
            if let Some(approved) = decided {
                state.pending.remove(&id);
                return approved;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                state.pending.remove(&id);
                return false;
            }
            let (next, timeout) = match signal.wait_timeout(state, remaining) {
                Ok(result) => result,
                Err(_) => return false,
            };
            state = next;
            if timeout.timed_out() {
                state.pending.remove(&id);
                return false;
            }
        }
    }

    pub fn resolve(&self, id: &str, approved: bool) -> bool {
        let (lock, signal) = &*self.state;
        let Ok(mut state) = lock.lock() else {
            return false;
        };
        let Some((_, decision)) = state.pending.get_mut(id) else {
            return false;
        };
        *decision = Some(approved);
        signal.notify_all();
        true
    }

    pub fn list(&self) -> Vec<ApprovalRequest> {
        self.state
            .0
            .lock()
            .map(|state| {
                state
                    .pending
                    .values()
                    .map(|(request, _)| request.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub struct ServiceWriteApprover {
    pub hub: ApprovalHub,
}

impl WriteApprover for ServiceWriteApprover {
    fn approve(&self, path: &Path, existing: Option<&str>, new_content: &str) -> bool {
        let preview = new_content.chars().take(12_000).collect::<String>();
        let truncated = new_content.chars().count() > 12_000;
        self.hub.request(
            "write",
            format!(
                "模型请求修改文件：{}\n原内容字节：{}，新内容字节：{}\n\n新内容预览：\n{}{}",
                path.display(),
                existing.unwrap_or("").len(),
                new_content.len(),
                preview,
                if truncated {
                    "\n……预览已截断"
                } else {
                    ""
                }
            ),
        )
    }
}

pub struct ServiceCommandApprover {
    pub hub: ApprovalHub,
}

impl CommandApprover for ServiceCommandApprover {
    fn approve(&self, program: &str, args: &[String], working_dir: &Path) -> bool {
        self.hub.request(
            "command",
            format!(
                "模型请求执行命令：{program} {args:?}\n工作目录：{}",
                working_dir.display()
            ),
        )
    }
}

pub struct ServiceMcpApprover {
    pub hub: ApprovalHub,
}

impl McpApprover for ServiceMcpApprover {
    fn approve(&self, server: &str, tool: &str, arguments: &str) -> bool {
        self.hub.request(
            "mcp",
            format!("模型请求调用 MCP 工具：{server} / {tool}\n参数：{arguments}"),
        )
    }
}

pub struct DaemonRuntime {
    pub paths: AppPaths,
    pub session: Session,
    pub orchestrator: Orchestrator<HttpProvider>,
    pub background_events: tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
    pub approvals: ApprovalHub,
}

struct DaemonState {
    session: Session,
    orchestrator: Orchestrator<HttpProvider>,
    background_events: tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
}

struct SocketGuard(PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub async fn run(runtime: DaemonRuntime) -> anyhow::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(run_inner(runtime))
        .await
}

async fn run_inner(runtime: DaemonRuntime) -> anyhow::Result<()> {
    runtime.paths.ensure_directories()?;
    let socket = runtime.paths.socket_path();
    if socket.exists() {
        if UnixStream::connect(&socket).await.is_ok() {
            bail!("Genome 服务已经运行：{}", socket.display());
        }
        fs::remove_file(&socket).context("无法清理失效的服务 Socket")?;
    }
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("无法监听服务 Socket：{}", socket.display()))?;
    let _guard = SocketGuard(socket.clone());
    let state = Arc::new(AsyncMutex::new(DaemonState {
        session: runtime.session,
        orchestrator: runtime.orchestrator,
        background_events: runtime.background_events,
    }));
    let approvals = runtime.approvals;
    let stop = Arc::new(Notify::new());
    println!("Genome 服务已启动：{}", socket.display());

    loop {
        tokio::select! {
            _ = stop.notified() => break,
            accepted = listener.accept() => {
                let (stream, _) = accepted.context("接受服务连接失败")?;
                let state = Arc::clone(&state);
                let approvals = approvals.clone();
                let stop = Arc::clone(&stop);
                tokio::task::spawn_local(async move {
                    if let Err(error) = handle_connection(stream, state, approvals, stop).await {
                        tracing::warn!(error = %format!("{error:#}"), "服务客户端请求失败");
                    }
                });
            }
        }
    }
    Ok(())
}

async fn handle_connection(
    stream: UnixStream,
    state: Arc<AsyncMutex<DaemonState>>,
    approvals: ApprovalHub,
    stop: Arc<Notify>,
) -> anyhow::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let request: DaemonRequest = serde_json::from_str(&line).context("无效的服务请求")?;
    let mut stop_after_response = false;
    let result: anyhow::Result<DaemonResponse> = async {
        let response = match request {
            DaemonRequest::Health => DaemonResponse {
                ok: true,
                message: format!(
                    "Genome 服务健康 · v{} · pid {}",
                    env!("CARGO_PKG_VERSION"),
                    std::process::id()
                ),
                data: serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                }),
            },
            DaemonRequest::Status => {
                let state = state.lock().await;
                let lanes = state.orchestrator.store().list_lanes()?;
                let pending = state.orchestrator.store().pending_proposals()?.len();
                DaemonResponse {
                    ok: true,
                    message: format!(
                        "Genome 服务运行中 · {} 个 Lane · {pending} 个待确认提案",
                        lanes.len()
                    ),
                    data: serde_json::json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "pid": std::process::id(),
                        "lanes": lanes.len(),
                        "pending_proposals": pending,
                        "pending_approvals": approvals.list(),
                    }),
                }
            }
            DaemonRequest::Approvals => DaemonResponse {
                ok: true,
                message: "待审批请求".to_owned(),
                data: serde_json::to_value(approvals.list())?,
            },
            DaemonRequest::Approve { id, approved } => {
                let resolved = approvals.resolve(&id, approved);
                DaemonResponse {
                    ok: resolved,
                    message: if resolved {
                        "审批已提交"
                    } else {
                        "审批不存在或已处理"
                    }
                    .to_owned(),
                    data: serde_json::Value::Null,
                }
            }
            DaemonRequest::Sessions => {
                let state = state.lock().await;
                let current = session_id(&state.session);
                let sessions = list_sessions(&state.session)?;
                DaemonResponse {
                    ok: true,
                    message: sessions.join("\n"),
                    data: serde_json::json!({ "current": current, "sessions": sessions }),
                }
            }
            DaemonRequest::NewSession => {
                let mut state = state.lock().await;
                let session = create_session(&state.session)?;
                let id = activate_session(&mut state, session)?;
                DaemonResponse {
                    ok: true,
                    message: format!("已创建并切换到会话：{id}"),
                    data: serde_json::json!({ "id": id }),
                }
            }
            DaemonRequest::UseSession { id } => {
                let mut state = state.lock().await;
                let session = open_session(&state.session, &id)?;
                let id = activate_session(&mut state, session)?;
                DaemonResponse {
                    ok: true,
                    message: format!("已切换到会话：{id}"),
                    data: serde_json::json!({ "id": id }),
                }
            }
            DaemonRequest::History => {
                let state = state.lock().await;
                DaemonResponse {
                    ok: true,
                    message: session_history(&state.session),
                    data: serde_json::Value::Null,
                }
            }
            DaemonRequest::Prompt { text } => prompt(&state, &text).await?,
            DaemonRequest::Stop => {
                stop_after_response = true;
                DaemonResponse {
                    ok: true,
                    message: "Genome 服务正在停止".to_owned(),
                    data: serde_json::Value::Null,
                }
            }
        };
        Ok(response)
    }
    .await;
    let response = match result {
        Ok(response) => response,
        Err(error) => DaemonResponse {
            ok: false,
            message: format!("{error:#}"),
            data: serde_json::Value::Null,
        },
    };
    let body = serde_json::to_string(&response)?;
    writer.write_all(body.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    if stop_after_response {
        stop.notify_one();
    }
    Ok(())
}

fn session_id(session: &Session) -> String {
    session
        .path()
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn session_path(current: &Session, id: &str) -> anyhow::Result<PathBuf> {
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        bail!("会话 ID 只能包含 ASCII 字母、数字、- 和 _");
    }
    let directory = current.path().parent().context("Session 缺少目录")?;
    Ok(directory.join(format!("{id}.jsonl")))
}

fn create_session(current: &Session) -> anyhow::Result<Session> {
    let id = format!(
        "{}-{}",
        Utc::now().format("%Y%m%dT%H%M%S%9fZ"),
        std::process::id()
    );
    Session::load_or_create(
        &session_path(current, &id)?,
        crate::role::main_agent::SESSION_PROMPT,
    )
}

fn open_session(current: &Session, id: &str) -> anyhow::Result<Session> {
    let path = session_path(current, id)?;
    if !path.is_file() {
        bail!("会话不存在：{id}");
    }
    Session::load_or_create(&path, crate::role::main_agent::SESSION_PROMPT)
}

fn work_db_path(session: &Session) -> anyhow::Result<PathBuf> {
    let sessions = session.path().parent().context("Session 缺少目录")?;
    let root = sessions.parent().context("Session 缺少数据根目录")?;
    Ok(root
        .join(".agent")
        .join(session_id(session))
        .join("work.db"))
}

fn activate_session(state: &mut DaemonState, session: Session) -> anyhow::Result<String> {
    let mut store = WorkStore::open(&work_db_path(&session)?)?;
    let recovery = store.recover_interrupted_work(Utc::now())?;
    tracing::info!(?recovery, "Session 切换中断恢复检查完成");
    let id = session_id(&session);
    state.orchestrator.replace_store(store);
    state.session = session;
    Ok(id)
}

fn list_sessions(current: &Session) -> anyhow::Result<Vec<String>> {
    let current_id = session_id(current);
    let directory = current.path().parent().context("Session 缺少目录")?;
    let mut sessions = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        sessions.push(if id == current_id {
            format!("* {id}")
        } else {
            format!("  {id}")
        });
    }
    sessions.sort();
    Ok(sessions)
}

fn session_history(session: &Session) -> String {
    let messages = session.messages();
    let start = messages.len().saturating_sub(20);
    messages[start..]
        .iter()
        .map(|message| {
            format!(
                "{}：{}",
                message.role,
                message.content.as_deref().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

async fn prompt(
    state: &Arc<AsyncMutex<DaemonState>>,
    text: &str,
) -> anyhow::Result<DaemonResponse> {
    if text.trim().is_empty() {
        bail!("输入不能为空");
    }
    let mut state = state.lock().await;
    let state = &mut *state;
    let checkpoint = state.session.messages().len();
    let history = build_context(&state.session.messages()[..checkpoint], 8_000);
    state
        .session
        .messages_mut()
        .push(Message::text("user", text));
    let result = state
        .orchestrator
        .handle_with_context(text, &history, &mut |_| {})
        .await;
    let mut background = Vec::new();
    while let Ok(event) = state.background_events.try_recv() {
        background.push(event);
    }
    let response = match result {
        Ok(result) => {
            state
                .session
                .messages_mut()
                .push(Message::text("assistant", result.answer.clone()));
            state.session.commit_or_rollback(checkpoint)?;
            DaemonResponse {
                ok: true,
                message: result.answer,
                data: serde_json::json!({ "lane_id": result.lane_id }),
            }
        }
        Err(error) => {
            state.session.messages_mut().truncate(checkpoint);
            DaemonResponse {
                ok: false,
                message: format!("{error:#}"),
                data: serde_json::Value::Null,
            }
        }
    };
    for event in background {
        handle_background(state, event)?;
    }
    Ok(response)
}

fn handle_background(state: &mut DaemonState, event: BackgroundEvent) -> anyhow::Result<()> {
    let BackgroundEvent::Finished(BackgroundResult {
        session_path,
        result,
    }) = event
    else {
        return Ok(());
    };
    if session_path.as_path() != state.orchestrator.store().path() {
        return Ok(());
    }
    if let Ok(result) = result {
        let checkpoint = state.session.messages().len();
        state
            .session
            .messages_mut()
            .push(Message::text("assistant", result.answer));
        state.session.commit_or_rollback(checkpoint)?;
    }
    Ok(())
}
