//! loopback 节点只读访问层。HTTP 请求只翻译为现有 daemon 读取命令。

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    BoxError, Json, Router,
    error_handling::HandleErrorLayer,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tower::ServiceBuilder;

use crate::{
    config::GatewayConfig,
    lifecycle::{AppPaths, DaemonRequest, daemon_request},
};

const PROTOCOL_VERSION: u32 = 1;
const DEFAULT_PAGE_SIZE: usize = 50;

#[derive(Clone)]
struct AccessState {
    paths: AppPaths,
    config: GatewayConfig,
    limiter: Arc<Mutex<RateLimiter>>,
}

pub async fn serve(paths: AppPaths, config: GatewayConfig) -> anyhow::Result<()> {
    let (address, server) = listen(paths, config).await?;
    tracing::info!(%address, "Genome loopback 只读网关已启动");
    server.await
}

/// 显式绑定由配置校验过的 loopback 地址；返回实际地址便于零端口测试。
pub async fn listen(
    paths: AppPaths,
    config: GatewayConfig,
) -> anyhow::Result<(SocketAddr, impl Future<Output = anyhow::Result<()>>)> {
    let address: SocketAddr = config.bind.parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    let address = listener.local_addr()?;
    let limiter = RateLimiter::new(config.requests_per_second, config.burst);
    let state = AccessState {
        paths,
        limiter: Arc::new(Mutex::new(limiter)),
        config: config.clone(),
    };
    let protected = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/sessions", get(sessions))
        .route("/v1/sessions/{id}/events", get(session_events))
        .route("/v1/lanes", get(lanes))
        .route("/v1/lanes/{id}/events", get(lane_events))
        .route("/v1/lanes/{id}/work-items", get(work_items))
        .route("/v1/work-items/{id}/evidence", get(evidence))
        .route("/v1/proposals", get(proposals))
        .route("/v1/logs/summary", get(log_summary))
        .route_layer(from_fn_with_state(state.clone(), authorize))
        .layer(DefaultBodyLimit::max(1024))
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(timeout_error))
                .layer(tower::timeout::TimeoutLayer::new(Duration::from_millis(
                    config.request_timeout_ms,
                ))),
        );
    let commands = Router::new()
        .route("/v1/commands", post(submit_command))
        .route("/v1/commands/{id}", get(command_status))
        .route("/v1/approvals", get(pending_approvals))
        .route("/v1/approvals/{id}", post(resolve_approval))
        .route("/v1/proposals/{id}", post(resolve_proposal))
        .route("/v1/artifacts/{id}", get(download_artifact))
        .route_layer(from_fn_with_state(state.clone(), authorize))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(timeout_error))
                .layer(tower::timeout::TimeoutLayer::new(Duration::from_millis(
                    config.command_timeout_ms,
                ))),
        );
    let app = Router::new()
        .route("/v1/version", get(version))
        .merge(protected)
        .merge(commands)
        .with_state(state);
    let server = async move {
        axum::serve(listener, app)
            .await
            .map_err(|error| anyhow::anyhow!("loopback 网关失败：{error}"))
    };
    Ok((address, server))
}

async fn version(State(state): State<AccessState>) -> Json<serde_json::Value> {
    let mut capabilities = vec![
        "status",
        "sessions",
        "session_events",
        "lanes",
        "work_items",
        "evidence",
        "proposal_list",
        "lane_events",
        "log_metadata",
    ];
    if state.config.command_submission {
        capabilities.extend([
            "command_submit",
            "command_status",
            "proposal_decision",
            "lane_continue",
        ]);
    }
    if state.config.remote_approval {
        capabilities.extend(["approval_list", "approval_decision"]);
    }
    if state.config.artifact_download {
        capabilities.push("artifact_download");
    }
    Json(serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "supported_protocols": [PROTOCOL_VERSION],
        "version": env!("CARGO_PKG_VERSION"),
        "read_only": !(state.config.command_submission || state.config.remote_approval),
        "command_submission": state.config.command_submission,
        "remote_approval": state.config.remote_approval,
        "artifact_download": state.config.artifact_download,
        "capabilities": capabilities,
    }))
}

#[derive(Deserialize)]
struct PageQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct EventQuery {
    after: Option<u64>,
    limit: Option<usize>,
}

async fn status(State(state): State<AccessState>) -> Result<Json<serde_json::Value>, AccessError> {
    let mut response = request(&state, DaemonRequest::Status).await?;
    if let Some(object) = response.data.as_object_mut() {
        let pending_approvals = object
            .remove("pending_approvals")
            .and_then(|value| value.as_array().map(|items| items.len()))
            .unwrap_or(0);
        object.insert(
            "pending_approval_count".to_owned(),
            serde_json::json!(pending_approvals),
        );
        if let Some(proposal) = object.get_mut("proposal")
            && let Some(text) = proposal.as_str()
        {
            *proposal = serde_json::json!(text.chars().take(2_000).collect::<String>());
        }
    }
    Ok(Json(response.data))
}

async fn sessions(
    State(state): State<AccessState>,
    Query(query): Query<PageQuery>,
) -> Result<Json<serde_json::Value>, AccessError> {
    let limit = page_limit(&state, query.limit)?;
    let response = request(&state, DaemonRequest::Sessions).await?;
    let current = response.data["current"].as_str().unwrap_or_default();
    let mut ids = response.data["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(|id| id.trim_start().trim_start_matches("* ").to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    if let Some(cursor) = query.cursor {
        ids.retain(|id| id > &cursor);
    }
    let has_more = ids.len() > limit;
    ids.truncate(limit);
    let next_cursor = ids.last().cloned();
    Ok(Json(serde_json::json!({
        "current": current,
        "items": ids,
        "next_cursor": next_cursor,
        "has_more": has_more,
    })))
}

async fn session_events(
    State(state): State<AccessState>,
    Path(id): Path<String>,
    Query(query): Query<EventQuery>,
) -> Result<Json<serde_json::Value>, AccessError> {
    let limit = page_limit(&state, query.limit)?;
    read(
        state,
        DaemonRequest::SessionEvents {
            id,
            after: query.after,
            limit,
        },
    )
    .await
}

async fn lanes(
    State(state): State<AccessState>,
    Query(query): Query<PageQuery>,
) -> Result<Json<serde_json::Value>, AccessError> {
    let limit = page_limit(&state, query.limit)?;
    read(
        state,
        DaemonRequest::LanePage {
            cursor: query.cursor,
            limit,
        },
    )
    .await
}

async fn lane_events(
    State(state): State<AccessState>,
    Path(id): Path<String>,
    Query(query): Query<EventQuery>,
) -> Result<Json<serde_json::Value>, AccessError> {
    let limit = page_limit(&state, query.limit)?;
    read(
        state,
        DaemonRequest::LaneEvents {
            lane_id: id,
            after: query.after,
            limit,
        },
    )
    .await
}

async fn work_items(
    State(state): State<AccessState>,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<serde_json::Value>, AccessError> {
    let limit = page_limit(&state, query.limit)?;
    read(
        state,
        DaemonRequest::WorkItemPage {
            lane_id: id,
            cursor: query.cursor,
            limit,
        },
    )
    .await
}

async fn evidence(
    State(state): State<AccessState>,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<serde_json::Value>, AccessError> {
    let limit = page_limit(&state, query.limit)?;
    read(
        state,
        DaemonRequest::EvidencePage {
            work_item_id: id,
            cursor: query.cursor,
            limit,
        },
    )
    .await
}

async fn log_summary(
    State(state): State<AccessState>,
) -> Result<Json<serde_json::Value>, AccessError> {
    read(state, DaemonRequest::LogSummary).await
}

#[derive(Deserialize)]
struct SubmitCommandBody {
    command_id: String,
    objective: String,
    #[serde(default)]
    lane_id: Option<String>,
}

async fn submit_command(
    State(state): State<AccessState>,
    Json(body): Json<SubmitCommandBody>,
) -> Result<Json<serde_json::Value>, AccessError> {
    ensure_command_submission(&state)?;
    let response = command_request(
        &state,
        DaemonRequest::SubmitCommand {
            id: body.command_id,
            text: body.objective,
            lane_id: body.lane_id,
        },
    )
    .await?;
    Ok(Json(response.data))
}

async fn command_status(
    State(state): State<AccessState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AccessError> {
    ensure_command_submission(&state)?;
    let response = command_request(&state, DaemonRequest::CommandStatus { id }).await?;
    Ok(Json(response.data))
}

fn ensure_command_submission(state: &AccessState) -> Result<(), AccessError> {
    if state.config.command_submission {
        return Ok(());
    }
    Err(AccessError::new(
        StatusCode::FORBIDDEN,
        "commands_disabled",
        "节点未开启远程任务提交；请在 config.extends.toml 显式设置 gateway.command_submission = true",
    ))
}

async fn command_request(
    state: &AccessState,
    command: DaemonRequest,
) -> Result<crate::lifecycle::DaemonResponse, AccessError> {
    let response = daemon_request(&state.paths, command)
        .await
        .map_err(|error| {
            AccessError::new(
                StatusCode::BAD_GATEWAY,
                "daemon_unavailable",
                format!("无法请求本机 Genome 服务：{error:#}"),
            )
        })?;
    if response.ok {
        return Ok(response);
    }
    let code = response.data["code"].as_str().unwrap_or("command_rejected");
    let (status, error_code) = match code {
        "command_not_found" => (StatusCode::NOT_FOUND, "command_not_found"),
        "command_conflict" => (StatusCode::CONFLICT, "command_conflict"),
        "invalid_command_id" => (StatusCode::BAD_REQUEST, "invalid_command_id"),
        "invalid_objective" => (StatusCode::BAD_REQUEST, "invalid_objective"),
        "invalid_lane_id" => (StatusCode::BAD_REQUEST, "invalid_lane_id"),
        "approval_not_found" => (StatusCode::NOT_FOUND, "approval_not_found"),
        "approval_conflict" | "approval_already_decided" => {
            (StatusCode::CONFLICT, "approval_conflict")
        }
        "approval_unavailable" => (StatusCode::SERVICE_UNAVAILABLE, "approval_unavailable"),
        "proposal_not_found" => (StatusCode::NOT_FOUND, "proposal_not_found"),
        "proposal_not_pending" => (StatusCode::CONFLICT, "proposal_not_pending"),
        "proposal_conflict" => (StatusCode::CONFLICT, "proposal_conflict"),
        "artifact_not_found" => (StatusCode::NOT_FOUND, "artifact_not_found"),
        "artifact_forbidden" => (StatusCode::FORBIDDEN, "artifact_forbidden"),
        "artifact_too_large" => (StatusCode::PAYLOAD_TOO_LARGE, "artifact_too_large"),
        "artifact_hash_mismatch" => (StatusCode::CONFLICT, "artifact_hash_mismatch"),
        _ => (StatusCode::BAD_REQUEST, "command_rejected"),
    };
    Err(AccessError::new(status, error_code, response.message))
}

#[derive(Deserialize)]
struct ResolveApprovalBody {
    approved: bool,
    content_hash: String,
}

async fn pending_approvals(
    State(state): State<AccessState>,
) -> Result<Json<serde_json::Value>, AccessError> {
    ensure_remote_approval(&state)?;
    let response = command_request(&state, DaemonRequest::Approvals).await?;
    Ok(Json(serde_json::json!({"items": response.data})))
}

async fn resolve_approval(
    State(state): State<AccessState>,
    Path(id): Path<String>,
    Json(body): Json<ResolveApprovalBody>,
) -> Result<Json<serde_json::Value>, AccessError> {
    ensure_remote_approval(&state)?;
    let response = command_request(
        &state,
        DaemonRequest::RemoteApprove {
            id,
            approved: body.approved,
            content_hash: body.content_hash,
        },
    )
    .await?;
    Ok(Json(response.data))
}

async fn proposals(
    State(state): State<AccessState>,
) -> Result<Json<serde_json::Value>, AccessError> {
    read(state, DaemonRequest::Proposals).await
}

async fn resolve_proposal(
    State(state): State<AccessState>,
    Path(id): Path<String>,
    Json(body): Json<ResolveApprovalBody>,
) -> Result<Json<serde_json::Value>, AccessError> {
    ensure_command_submission(&state)?;
    let response = command_request(
        &state,
        DaemonRequest::ResolveProposal {
            id,
            approved: body.approved,
            content_hash: body.content_hash,
        },
    )
    .await?;
    Ok(Json(response.data))
}

async fn download_artifact(
    State(state): State<AccessState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AccessError> {
    if !state.config.artifact_download {
        return Err(AccessError::new(
            StatusCode::FORBIDDEN,
            "artifacts_disabled",
            "节点未开启产物下载；请显式设置 gateway.artifact_download = true",
        ));
    }
    let response = command_request(&state, DaemonRequest::Artifact { id }).await?;
    Ok(Json(response.data))
}

fn ensure_remote_approval(state: &AccessState) -> Result<(), AccessError> {
    if state.config.remote_approval {
        return Ok(());
    }
    Err(AccessError::new(
        StatusCode::FORBIDDEN,
        "approvals_disabled",
        "节点未开启远程审批；请显式设置 gateway.remote_approval = true",
    ))
}

fn page_limit(state: &AccessState, requested: Option<usize>) -> Result<usize, AccessError> {
    let maximum = state.config.max_page_size;
    let limit = requested.unwrap_or(DEFAULT_PAGE_SIZE.min(maximum));
    if limit == 0 || limit > maximum {
        return Err(AccessError::new(
            StatusCode::BAD_REQUEST,
            "invalid_page_size",
            format!("limit 必须在 1..={maximum}"),
        ));
    }
    Ok(limit)
}

async fn read(
    state: AccessState,
    command: DaemonRequest,
) -> Result<Json<serde_json::Value>, AccessError> {
    let response = request(&state, command).await?;
    Ok(Json(response.data))
}

async fn request(
    state: &AccessState,
    command: DaemonRequest,
) -> Result<crate::lifecycle::DaemonResponse, AccessError> {
    let response = daemon_request(&state.paths, command)
        .await
        .map_err(|error| {
            AccessError::new(
                StatusCode::BAD_GATEWAY,
                "daemon_unavailable",
                format!("无法读取本机 Genome 服务：{error:#}"),
            )
        })?;
    if !response.ok {
        return Err(AccessError::new(
            StatusCode::BAD_REQUEST,
            "read_rejected",
            response.message,
        ));
    }
    Ok(response)
}

fn token_authenticated(config: &GatewayConfig, provided: &str) -> bool {
    let constant_time_eq = |left: &str, right: &str| {
        bool::from(
            Sha256::digest(left.as_bytes()).ct_eq(Sha256::digest(right.as_bytes()).as_slice()),
        )
    };
    if config
        .auth_token
        .as_deref()
        .is_some_and(|owner| constant_time_eq(owner, provided))
    {
        return true;
    }
    let provided = crate::lifecycle::gateway_access::token_hash(provided);
    config
        .clients
        .values()
        .any(|client| !client.revoked && constant_time_eq(&client.token_hash, &provided))
}

async fn authorize(State(state): State<AccessState>, request: Request, next: Next) -> Response {
    if !state
        .limiter
        .lock()
        .map(|mut limiter| limiter.try_acquire())
        .unwrap_or(false)
    {
        let mut response = AccessError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "只读网关请求过于频繁，请稍后重试",
        )
        .into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    }
    if let Some(version) = request.headers().get("x-genome-protocol") {
        let supported = version
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            == Some(PROTOCOL_VERSION);
        if !supported {
            return AccessError::new(
                StatusCode::BAD_REQUEST,
                "unsupported_protocol",
                format!("仅支持 X-Genome-Protocol: {PROTOCOL_VERSION}；请先访问 /v1/version"),
            )
            .into_response();
        }
    }
    let authenticated = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|provided| token_authenticated(&state.config, provided));
    if !authenticated {
        let mut response = AccessError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少有效的 Bearer 凭据",
        )
        .into_response();
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    }
    next.run(request).await
}

async fn timeout_error(error: BoxError) -> Response {
    if error.is::<tower::timeout::error::Elapsed>() {
        return AccessError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "request_timeout",
            "节点请求超时；命令可使用相同 ID 查询或重试，读取可缩小分页",
        )
        .into_response();
    }
    AccessError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "gateway_error",
        "只读网关处理失败",
    )
    .into_response()
}

struct AccessError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl AccessError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

impl IntoResponse for AccessError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({
                "error": {
                    "code": self.code,
                    "message": self.message,
                }
            })),
        )
            .into_response()
    }
}

struct RateLimiter {
    tokens: f64,
    capacity: f64,
    refill_per_second: f64,
    updated_at: Instant,
}

impl RateLimiter {
    fn new(requests_per_second: u32, burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            capacity: f64::from(burst),
            refill_per_second: f64::from(requests_per_second),
            updated_at: Instant::now(),
        }
    }

    fn try_acquire(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.updated_at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_per_second).min(self.capacity);
        self.updated_at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_bucket_enforces_burst_and_replenishes() -> anyhow::Result<()> {
        let mut limiter = RateLimiter::new(1, 2);
        assert!(limiter.try_acquire());
        assert!(limiter.try_acquire());
        assert!(!limiter.try_acquire());
        limiter.updated_at = Instant::now() - Duration::from_secs(2);
        assert!(limiter.try_acquire());
        assert!(limiter.try_acquire());
        assert!(!limiter.try_acquire());
        Ok(())
    }

    #[test]
    fn authentication_uses_digest_comparison() {
        let expected = Sha256::digest(b"correct-token");
        let wrong = Sha256::digest(b"wrong-token");
        assert!(!bool::from(expected.ct_eq(&wrong)));
        assert!(bool::from(expected.ct_eq(&expected)));
    }

    #[test]
    fn revoked_device_fails_without_affecting_owner_or_other_devices() {
        let mut config = GatewayConfig {
            auth_token: Some("owner-token".to_owned()),
            ..GatewayConfig::default()
        };
        for (id, token, revoked) in [
            ("zte", "zte-token", true),
            ("office", "office-token", false),
        ] {
            config.clients.insert(
                id.to_owned(),
                crate::config::GatewayClientConfig {
                    token_hash: crate::lifecycle::gateway_access::token_hash(token),
                    issued_at: "now".to_owned(),
                    revoked,
                    revoked_at: revoked.then(|| "now".to_owned()),
                },
            );
        }
        assert!(token_authenticated(&config, "owner-token"));
        assert!(token_authenticated(&config, "office-token"));
        assert!(!token_authenticated(&config, "zte-token"));
        assert!(!token_authenticated(&config, "wrong-token"));
        assert!(!token_authenticated(&GatewayConfig::default(), ""));
    }
}
