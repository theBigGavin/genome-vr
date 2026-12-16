use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Mutex as AsyncMutex, Notify},
};
use uuid::Uuid;

mod read_api;
use read_api::{
    evidence_page_response, lane_events_response, lane_page_response, log_summary_response,
    session_events_response, work_item_page_response,
};

use crate::{
    background::{BackgroundEvent, BackgroundResult},
    config::{GatewayConfig, WorkspaceConfig},
    context::build_context,
    discussion::ProposalAction,
    lifecycle::{AppPaths, DaemonRequest, DaemonResponse},
    model::{HttpProvider, Message, StreamEvent},
    orchestrator::Orchestrator,
    session::{Session, read_event_page},
    tool::{CommandApprover, McpApprover, RunRunbookTool, Tool, WriteApprover},
    work::WorkStore,
};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Serialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub kind: String,
    pub detail: String,
    pub content_hash: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteApprovalError {
    NotFound,
    AlreadyDecided,
    ContentConflict,
    Unavailable,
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

fn approval_content_hash(kind: &str, detail: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.len().to_be_bytes());
    hasher.update(kind.as_bytes());
    hasher.update(detail.len().to_be_bytes());
    hasher.update(detail.as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

impl ApprovalHub {
    pub fn request(&self, kind: &str, detail: String) -> bool {
        let id = Uuid::new_v4().to_string();
        let content_hash = approval_content_hash(kind, &detail);
        let request = ApprovalRequest {
            id: id.clone(),
            kind: kind.to_owned(),
            detail,
            content_hash,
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

    pub(crate) fn resolve_bound(
        &self,
        id: &str,
        approved: bool,
        content_hash: &str,
    ) -> Result<(), RemoteApprovalError> {
        let (lock, signal) = &*self.state;
        let mut state = lock.lock().map_err(|_| RemoteApprovalError::Unavailable)?;
        let Some((request, decision)) = state.pending.get_mut(id) else {
            return Err(RemoteApprovalError::NotFound);
        };
        if decision.is_some() {
            return Err(RemoteApprovalError::AlreadyDecided);
        }
        let expected = Sha256::digest(request.content_hash.as_bytes());
        let provided = Sha256::digest(content_hash.as_bytes());
        if !bool::from(expected.ct_eq(&provided)) {
            return Err(RemoteApprovalError::ContentConflict);
        }
        *decision = Some(approved);
        signal.notify_all();
        Ok(())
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
    pub gateway: GatewayConfig,
    pub workspace: WorkspaceConfig,
    pub workspace_fallback: PathBuf,
    pub model: String,
    pub tool_count: usize,
    pub max_tool_calls: usize,
}

struct DaemonState {
    session: Session,
    orchestrator: Orchestrator<HttpProvider>,
    background_sender: tokio::sync::broadcast::Sender<BackgroundEvent>,
    background_stage: Option<String>,
    gateway: GatewayConfig,
    workspace: WorkspaceConfig,
    workspace_fallback: PathBuf,
    model: String,
    tool_count: usize,
    max_tool_calls: usize,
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
    let (background_sender, _) = tokio::sync::broadcast::channel(256);
    let state = Arc::new(AsyncMutex::new(DaemonState {
        session: runtime.session,
        orchestrator: runtime.orchestrator,
        background_sender: background_sender.clone(),
        background_stage: None,
        gateway: runtime.gateway.clone(),
        workspace: runtime.workspace,
        workspace_fallback: runtime.workspace_fallback,
        model: runtime.model,
        tool_count: runtime.tool_count,
        max_tool_calls: runtime.max_tool_calls,
    }));
    let mut background_events = runtime.background_events;
    let background_state = Arc::clone(&state);
    tokio::task::spawn_local(async move {
        while let Some(event) = background_events.recv().await {
            if let BackgroundEvent::Progress {
                event: StreamEvent::Stage(stage),
                ..
            } = &event
            {
                let mut state = background_state.lock().await;
                state.background_stage = Some(format!("{stage:?}"));
            }
            if matches!(event, BackgroundEvent::Finished(_)) {
                let mut state = background_state.lock().await;
                if let Err(error) = handle_background(&mut state, event.clone()) {
                    tracing::warn!(error = %format!("{error:#}"), "后台结果写入会话失败");
                }
                state.background_stage = Some("finished".to_owned());
            }
            let _ = background_sender.send(event);
        }
    });
    let mut gateway = if runtime.gateway.enabled {
        let paths = runtime.paths.clone();
        let config = runtime.gateway.clone();
        Some(tokio::task::spawn_local(async move {
            crate::lifecycle::access::serve(paths, config).await
        }))
    } else {
        None
    };
    let approvals = runtime.approvals;
    let stop = Arc::new(Notify::new());
    println!("Genome 服务已启动：{}", socket.display());

    loop {
        tokio::select! {
            _ = stop.notified() => break,
            result = async {
                match &mut gateway {
                    Some(task) => match task.await {
                        Ok(result) => result,
                        Err(error) => Err(anyhow::anyhow!("只读网关任务失败：{error}")),
                    },
                    None => std::future::pending::<anyhow::Result<()>>().await,
                }
            } => {
                result.context("只读网关运行失败")?;
                bail!("只读网关意外退出");
            }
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
    match request {
        DaemonRequest::Events => return stream_background_events(&state, &mut writer).await,
        DaemonRequest::StreamPrompt { text } => {
            return stream_prompt_events(&state, &text, &mut writer).await;
        }
        _ => {}
    }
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
                let proposal = state.orchestrator.pending_proposal()?;
                let proposal_detail = match proposal {
                    Some(proposal) => {
                        let target = state.orchestrator.store().proposal_target(&proposal.id)?;
                        let action = match proposal.action {
                            ProposalAction::NewLane => "新建任务 Lane",
                            ProposalAction::ContinueLane => "继续已有任务 Lane",
                        };
                        Some(format!(
                            "目标：{}\n目标版本：v{}\n执行方式：{action}\n\n最新执行内容：\n{}",
                            target.objective, target.version, target.execution_input
                        ))
                    }
                    None => None,
                };
                let background_active = state
                    .orchestrator
                    .background_activity()
                    .map(|activity| activity.load(std::sync::atomic::Ordering::SeqCst))
                    .unwrap_or(0);
                DaemonResponse {
                    ok: true,
                    message: format!(
                        "Genome 服务运行中 · {} 个 Lane · {background_active} 个后台 · {pending} 个待确认提案",
                        lanes.len()
                    ),
                    data: serde_json::json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "pid": std::process::id(),
                        "lanes": lanes.len(),
                        "background_active": background_active,
                        "background_stage": state.background_stage,
                        "pending_proposals": pending,
                        "pending_approvals": approvals.list(),
                        "model": state.model,
                        "session": session_id(&state.session),
                        "tool_count": state.tool_count,
                        "max_tool_calls": state.max_tool_calls,
                        "proposal": proposal_detail,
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
            DaemonRequest::RemoteApprove {
                id,
                approved,
                content_hash,
            } => match approvals.resolve_bound(&id, approved, &content_hash) {
                Ok(()) => DaemonResponse {
                    ok: true,
                    message: if approved { "远程批准已提交" } else { "远程拒绝已提交" }.to_owned(),
                    data: serde_json::json!({"id": id, "approved": approved}),
                },
                Err(error) => {
                    let (code, message) = match error {
                        RemoteApprovalError::NotFound => ("approval_not_found", "审批不存在或已处理"),
                        RemoteApprovalError::AlreadyDecided => ("approval_already_decided", "审批已被其他客户端处理"),
                        RemoteApprovalError::ContentConflict => ("approval_conflict", "审批内容已变化，拒绝使用旧内容裁决"),
                        RemoteApprovalError::Unavailable => ("approval_unavailable", "审批服务暂时不可用"),
                    };
                    DaemonResponse {
                        ok: false,
                        message: message.to_owned(),
                        data: serde_json::json!({"code": code}),
                    }
                }
            },
            DaemonRequest::ResolveIntervention { lane_id, resolution } => {
                let mut state = state.lock().await;
                let item = state
                    .orchestrator
                    .resolve_intervention(&lane_id, &resolution)?;
                DaemonResponse {
                    ok: true,
                    message: format!("已记录人工处理，可恢复原 Lane：{}", item.lane_id),
                    data: serde_json::json!({
                        "lane_id": item.lane_id,
                        "work_item_id": item.id,
                        "status": item.status.as_str(),
                    }),
                }
            }
            DaemonRequest::Runbook { book } => {
                let (root, work_db) = {
                    let state = state.lock().await;
                    (
                        state.workspace.root_for_session(
                            &session_id(&state.session),
                            &state.workspace_fallback,
                        ),
                        work_db_path(&state.session)?,
                    )
                };
                let tool = RunRunbookTool::new(
                    root,
                    Arc::new(ServiceCommandApprover {
                        hub: approvals.clone(),
                    }),
                    work_db,
                );
                let arguments = serde_json::to_string(&book)?;
                let output = tokio::task::spawn_blocking(move || tool.execute(&arguments)).await??;
                let result: crate::runbook::RunbookResult = serde_json::from_str(&output)?;
                let ok = result.status == crate::runbook::RunbookStatus::Succeeded;
                DaemonResponse {
                    ok,
                    message: if ok {
                        format!("Runbook 执行成功：{}", result.run_id)
                    } else {
                        format!("Runbook 执行失败：{}", result.run_id)
                    },
                    data: serde_json::to_value(result)?,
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
            DaemonRequest::SessionEvents { id, after, limit } => {
                let state = state.lock().await;
                session_events_response(&state, &id, after, limit)?
            }
            DaemonRequest::LanePage { cursor, limit } => {
                let state = state.lock().await;
                lane_page_response(&state, cursor.as_deref(), limit)?
            }
            DaemonRequest::WorkItemPage {
                lane_id,
                cursor,
                limit,
            } => {
                let state = state.lock().await;
                work_item_page_response(&state, &lane_id, cursor.as_deref(), limit)?
            }
            DaemonRequest::EvidencePage {
                work_item_id,
                cursor,
                limit,
            } => {
                let state = state.lock().await;
                evidence_page_response(&state, &work_item_id, cursor.as_deref(), limit)?
            }
            DaemonRequest::LogSummary => {
                let state = state.lock().await;
                log_summary_response(&state)?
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
            DaemonRequest::LaneEvents {
                lane_id,
                after,
                limit,
            } => {
                let state = state.lock().await;
                lane_events_response(&state, &lane_id, after, limit)?
            }
            DaemonRequest::SubmitCommand {
                id,
                text,
                lane_id,
            } => {
                submit_remote_command(&state, &id, &text, lane_id.as_deref()).await?
            }
            DaemonRequest::CommandStatus { id } => remote_command_status(&state, &id).await?,
            DaemonRequest::Artifact { id } => download_artifact(&state, &id).await?,
            DaemonRequest::Proposals => {
                let state = state.lock().await;
                proposals_response(&state)?
            }
            DaemonRequest::ResolveProposal {
                id,
                approved,
                content_hash,
            } => {
                let mut state = state.lock().await;
                match state
                    .orchestrator
                    .resolve_remote_proposal(&id, &content_hash, approved, &mut |_| {})
                    .await
                {
                    Ok(result) => {
                        let background = state.orchestrator.background_activity().is_some();
                        let status = if !approved {
                            "rejected"
                        } else if result.answer.contains("已过期") {
                            "expired"
                        } else if background {
                            "running"
                        } else {
                            "succeeded"
                        };
                        state
                            .orchestrator
                            .store_mut()
                            .transition_remote_command_by_proposal(&id, status, &result.answer)?;
                        DaemonResponse {
                            ok: true,
                            message: result.answer.clone(),
                            data: serde_json::json!({
                                "id": id,
                                "approved": approved,
                                "status": status,
                                "lane_id": result.lane_id,
                            }),
                        }
                    }
                    Err(error) => {
                        let code = match error.downcast_ref::<crate::orchestrator::RemoteProposalError>() {
                            Some(crate::orchestrator::RemoteProposalError::NotFound) => "proposal_not_found",
                            Some(crate::orchestrator::RemoteProposalError::NotPending) => "proposal_not_pending",
                            Some(crate::orchestrator::RemoteProposalError::ContentConflict) => "proposal_conflict",
                            None => return Err(error),
                        };
                        remote_command_error(code, error.to_string())
                    }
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
            DaemonRequest::Events | DaemonRequest::StreamPrompt { .. } => {
                unreachable!("流式请求已在普通响应匹配前处理")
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

async fn stream_background_events(
    state: &Arc<AsyncMutex<DaemonState>>,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
) -> anyhow::Result<()> {
    let sender = {
        let state = state.lock().await;
        state.background_sender.clone()
    };
    let mut receiver = sender.subscribe();
    loop {
        match receiver.recv().await {
            Ok(event) => {
                write_stream_event(
                    writer,
                    crate::lifecycle::DaemonStreamEvent::Background(event),
                )
                .await?;
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
        }
    }
}

async fn stream_prompt_events(
    state: &Arc<AsyncMutex<DaemonState>>,
    text: &str,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
) -> anyhow::Result<()> {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut on_event = move |event| {
        let _ = sender.send(event);
    };
    let task = run_prompt(state, text, &mut on_event);
    tokio::pin!(task);
    let mut write_error = None;
    let result = loop {
        tokio::select! {
            result = &mut task => break result,
            event = receiver.recv() => {
                if let Some(event) = event
                    && write_error.is_none()
                    && let Err(error) = write_stream_event(writer, event).await
                {
                    write_error = Some(error);
                }
            }
        }
    };
    while let Ok(event) = receiver.try_recv() {
        if write_error.is_none()
            && let Err(error) = write_stream_event(writer, event).await
        {
            write_error = Some(error);
        }
    }
    let response = match result {
        Ok(response) => response,
        Err(error) => crate::lifecycle::DaemonResponse {
            ok: false,
            message: format!("{error:#}"),
            data: serde_json::Value::Null,
        },
    };
    if let Some(error) = write_error {
        return Err(error);
    }
    write_stream_event(
        writer,
        crate::lifecycle::DaemonStreamEvent::Finished {
            ok: response.ok,
            message: response.message,
            data: response.data,
        },
    )
    .await
}

async fn write_stream_event(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    event: crate::lifecycle::DaemonStreamEvent,
) -> anyhow::Result<()> {
    let body = serde_json::to_string(&event)?;
    writer.write_all(body.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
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
    let root = state
        .workspace
        .root_for_session(&id, &state.workspace_fallback);
    state.orchestrator.replace_store(store);
    state.orchestrator.set_project_root(root);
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

fn proposals_response(state: &DaemonState) -> anyhow::Result<DaemonResponse> {
    let proposals = state.orchestrator.store().pending_proposals()?;
    let mut items = Vec::with_capacity(proposals.len());
    for proposal in proposals {
        let target = state.orchestrator.store().proposal_target(&proposal.id)?;
        let action = match proposal.action {
            ProposalAction::NewLane => "new_lane",
            ProposalAction::ContinueLane => "continue_lane",
        };
        items.push(serde_json::json!({
            "id": proposal.id,
            "action": action,
            "objective": target.objective,
            "execution_input": target.execution_input,
            "version": target.version,
            "content_hash": target.content_hash,
            "created_at": proposal.created_at.to_rfc3339(),
            "expires_at": proposal.expires_at.map(|value| value.to_rfc3339()),
        }));
    }
    Ok(DaemonResponse {
        ok: true,
        message: format!("{} 个待确认提案", items.len()),
        data: serde_json::json!({"items": items}),
    })
}

fn artifact_error(code: &str, message: impl Into<String>) -> DaemonResponse {
    DaemonResponse {
        ok: false,
        message: message.into(),
        data: serde_json::json!({"code": code}),
    }
}

async fn download_artifact(
    state: &Arc<AsyncMutex<DaemonState>>,
    id: &str,
) -> anyhow::Result<DaemonResponse> {
    let state = state.lock().await;
    let root = state
        .workspace
        .root_for_session(&session_id(&state.session), &state.workspace_fallback);
    let artifact = match crate::artifact::load_evidence_artifact(
        state.orchestrator.store(),
        &root,
        state.gateway.artifact_max_bytes,
        id,
    ) {
        Ok(artifact) => artifact,
        Err(error) => {
            let (code, message) = match error.downcast_ref::<crate::artifact::ArtifactError>() {
                Some(crate::artifact::ArtifactError::NotFound) => {
                    ("artifact_not_found", error.to_string())
                }
                Some(crate::artifact::ArtifactError::Forbidden) => {
                    ("artifact_forbidden", error.to_string())
                }
                Some(crate::artifact::ArtifactError::TooLarge) => {
                    ("artifact_too_large", error.to_string())
                }
                Some(crate::artifact::ArtifactError::HashMismatch) => {
                    ("artifact_hash_mismatch", error.to_string())
                }
                None if error.to_string().contains("不存在") => {
                    ("artifact_not_found", format!("{error:#}"))
                }
                None => return Err(error),
            };
            return Ok(artifact_error(code, message));
        }
    };
    Ok(DaemonResponse {
        ok: true,
        message: "验收产物已读取并核对哈希".to_owned(),
        data: serde_json::json!({
            "id": artifact.id,
            "work_item_id": artifact.work_item_id,
            "file_name": artifact.file_name,
            "size": artifact.bytes.len(),
            "content_hash": artifact.content_hash,
            "content_base64": BASE64.encode(artifact.bytes),
        }),
    })
}

fn remote_command_error(code: &str, message: impl Into<String>) -> DaemonResponse {
    DaemonResponse {
        ok: false,
        message: message.into(),
        data: serde_json::json!({"code": code}),
    }
}

fn remote_command_response(command: crate::work::RemoteCommand) -> anyhow::Result<DaemonResponse> {
    Ok(DaemonResponse {
        ok: true,
        message: command.message.clone(),
        data: serde_json::to_value(command)?,
    })
}

fn validate_remote_command(id: &str, text: &str) -> Option<DaemonResponse> {
    let valid_id = (8..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if !valid_id {
        return Some(remote_command_error(
            "invalid_command_id",
            "命令 ID 须为 8–128 位字母、数字、短横线或下划线",
        ));
    }
    if text.trim().is_empty() || text.chars().count() > 8_000 {
        return Some(remote_command_error(
            "invalid_objective",
            "任务目标不能为空且不能超过 8,000 字符",
        ));
    }
    None
}

async fn remote_command_status(
    state: &Arc<AsyncMutex<DaemonState>>,
    id: &str,
) -> anyhow::Result<DaemonResponse> {
    if let Some(error) = validate_remote_command(id, "状态查询") {
        return Ok(error);
    }
    let state = state.lock().await;
    match state.orchestrator.store().remote_command(id)? {
        Some(command) => remote_command_response(command),
        None => Ok(remote_command_error("command_not_found", "远程命令不存在")),
    }
}

async fn submit_remote_command(
    state: &Arc<AsyncMutex<DaemonState>>,
    id: &str,
    text: &str,
    lane_id: Option<&str>,
) -> anyhow::Result<DaemonResponse> {
    if let Some(error) = validate_remote_command(id, text) {
        return Ok(error);
    }
    if lane_id.is_some_and(|id| id.trim().is_empty()) {
        return Ok(remote_command_error(
            "invalid_lane_id",
            "继续任务时 lane_id 不能为空",
        ));
    }
    let objective = text.trim();
    let begin = {
        let mut state = state.lock().await;
        let session = session_id(&state.session);
        state
            .orchestrator
            .store_mut()
            .begin_remote_command(id, &session, objective)
    };
    let (existing, is_new) = match begin {
        Ok(result) => result,
        Err(error) => {
            return Ok(remote_command_error(
                "command_conflict",
                format!("{error:#}"),
            ));
        }
    };
    if !is_new {
        if lane_id.is_some_and(|requested| existing.lane_id.as_deref() != Some(requested)) {
            return Ok(remote_command_error(
                "command_conflict",
                "命令 ID 已绑定其他 Lane，不能复用",
            ));
        }
        return remote_command_response(existing);
    }

    let response = run_prompt_with_lane(state, objective, lane_id, &mut |_| {}).await;
    let mut state = state.lock().await;
    let finished = match response {
        Ok(response) => {
            let proposal_id = response.data["proposal_id"].as_str();
            let result_lane_id = response.data["lane_id"].as_str().or(lane_id);
            let status = if !response.ok {
                "failed"
            } else if proposal_id.is_some() {
                "waiting_confirmation"
            } else {
                "succeeded"
            };
            state.orchestrator.store_mut().finish_remote_command(
                id,
                status,
                &response.message,
                result_lane_id,
                proposal_id,
            )?
        }
        Err(error) => {
            let message = format!("远程命令处理失败：{error:#}");
            state
                .orchestrator
                .store_mut()
                .finish_remote_command(id, "failed", &message, None, None)?
        }
    };
    remote_command_response(finished)
}

async fn prompt(
    state: &Arc<AsyncMutex<DaemonState>>,
    text: &str,
) -> anyhow::Result<DaemonResponse> {
    run_prompt(state, text, &mut |_| {}).await
}

async fn run_prompt(
    state: &Arc<AsyncMutex<DaemonState>>,
    text: &str,
    on_event: &mut dyn FnMut(crate::lifecycle::DaemonStreamEvent),
) -> anyhow::Result<DaemonResponse> {
    run_prompt_with_lane(state, text, None, on_event).await
}

async fn run_prompt_with_lane(
    state: &Arc<AsyncMutex<DaemonState>>,
    text: &str,
    lane_id: Option<&str>,
    on_event: &mut dyn FnMut(crate::lifecycle::DaemonStreamEvent),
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
    let mut background = state.background_sender.subscribe();
    let (event_sender, mut event_receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut forward = move |event| {
        let _ = event_sender.send(event);
    };
    let result = {
        let task = async {
            if let Some(lane_id) = lane_id {
                state
                    .orchestrator
                    .continue_lane_with_context(lane_id, text, &history, &mut forward)
                    .await
            } else {
                state
                    .orchestrator
                    .handle_with_context(text, &history, &mut forward)
                    .await
            }
        };
        tokio::pin!(task);
        loop {
            tokio::select! {
                result = &mut task => break result,
                event = background.recv() => {
                    match event {
                        Ok(BackgroundEvent::Finished(_)) => {},
                        Ok(event) => on_event(crate::lifecycle::DaemonStreamEvent::Background(event)),
                        Err(_) => {}
                    }
                },
                event = event_receiver.recv() => {
                    if let Some(event) = event {
                        on_event(crate::lifecycle::DaemonStreamEvent::Event(event));
                    }
                }
            }
        }
    };
    while let Ok(event) = event_receiver.try_recv() {
        on_event(crate::lifecycle::DaemonStreamEvent::Event(event));
    }
    let response = match result {
        Ok(result) => {
            state
                .session
                .messages_mut()
                .push(Message::text("assistant", result.answer.clone()));
            state.session.commit_or_rollback(checkpoint)?;
            let proposal_id = state
                .orchestrator
                .pending_proposal()?
                .map(|proposal| proposal.id);
            DaemonResponse {
                ok: true,
                message: result.answer,
                data: serde_json::json!({ "lane_id": result.lane_id, "proposal_id": proposal_id }),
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
    Ok(response)
}

fn handle_background(state: &mut DaemonState, event: BackgroundEvent) -> anyhow::Result<()> {
    let BackgroundEvent::Finished(BackgroundResult {
        session_path,
        proposal_id,
        result,
    }) = event
    else {
        return Ok(());
    };
    let (message, status) = match result {
        Ok(result) => (result.answer, "succeeded"),
        Err(error) => {
            tracing::warn!(
                session_path = %session_path.display(),
                error = %error,
                "后台任务执行失败"
            );
            (format!("后台任务失败：{error}"), "failed")
        }
    };
    state
        .orchestrator
        .store_mut()
        .transition_remote_command_by_proposal(&proposal_id, status, &message)?;
    if session_path.as_path() == state.orchestrator.store().path() {
        let checkpoint = state.session.messages().len();
        state
            .session
            .messages_mut()
            .push(Message::text("assistant", message));
        state.session.commit_or_rollback(checkpoint)?;
        return Ok(());
    }

    let path = session_file_for_work_db(&session_path)?;
    if !path.is_file() {
        bail!("后台任务对应的 Session 不存在：{}", path.display());
    }
    let mut session = Session::load_or_create(&path, crate::role::main_agent::SESSION_PROMPT)?;
    let checkpoint = session.messages().len();
    session
        .messages_mut()
        .push(Message::text("assistant", message));
    session.commit_or_rollback(checkpoint)?;
    Ok(())
}

fn session_file_for_work_db(work_db: &Path) -> anyhow::Result<PathBuf> {
    let lane_directory = work_db.parent().context("后台工作库缺少 Session 目录")?;
    let id = lane_directory
        .file_name()
        .and_then(|value| value.to_str())
        .context("后台工作库 Session ID 无效")?;
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        bail!("后台工作库 Session ID 不安全");
    }
    let root = lane_directory
        .parent()
        .and_then(Path::parent)
        .context("后台工作库缺少数据根目录")?;
    Ok(root.join("sessions").join(format!("{id}.jsonl")))
}
