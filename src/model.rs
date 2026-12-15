use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use anyhow::Context;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use reqwest::{StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::{debug, trace};

use crate::config::Config;

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<Message>,
    tools: Vec<ToolDefinition>,
    stream: bool,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn tool_result(tool_call_id: String, content: String) -> Self {
        Self {
            role: "tool".to_owned(),
            content: Some(content),
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: FunctionDefinition,
}

#[derive(Clone, Serialize)]
struct FunctionDefinition {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

impl ToolDefinition {
    pub fn function(name: &str, description: &str, parameters: serde_json::Value) -> Self {
        Self {
            tool_type: "function",
            function: FunctionDefinition {
                name: name.to_owned(),
                description: description.to_owned(),
                parameters,
            },
        }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<TokenUsage>,
}

#[derive(Deserialize)]
struct Choice {
    message: AssistantMessage,
}

#[derive(Clone, Deserialize)]
pub struct AssistantMessage {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub function: FunctionCall,
}

impl Serialize for ToolCall {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;

        let mut state = serializer.serialize_struct("ToolCall", 3)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("type", "function")?;
        state.serialize_field("function", &self.function)?;
        state.end()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExecutionStage {
    Routing,
    Confirming,
    Discussing,
    Responding,
    Planning,
    Working,
    Verifying,
    Model,
    WaitingConfirmation,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct TokenUsage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    /// 服务商明确返回的缓存输入；None 表示未提供，不等于零。
    #[serde(default)]
    pub cached_input_tokens: Option<u64>,
}

impl<'de> Deserialize<'de> for TokenUsage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct PromptDetails {
            cached_tokens: Option<u64>,
        }
        #[derive(Deserialize)]
        struct Wire {
            #[serde(default)]
            prompt_tokens: u64,
            #[serde(default)]
            completion_tokens: u64,
            #[serde(default)]
            total_tokens: u64,
            #[serde(default)]
            cached_input_tokens: Option<u64>,
            #[serde(default)]
            prompt_tokens_details: Option<PromptDetails>,
        }
        let wire = Wire::deserialize(deserializer)?;
        Ok(Self {
            prompt_tokens: wire.prompt_tokens,
            completion_tokens: wire.completion_tokens,
            total_tokens: wire.total_tokens,
            cached_input_tokens: wire.cached_input_tokens.or_else(|| {
                wire.prompt_tokens_details
                    .and_then(|details| details.cached_tokens)
            }),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ToolOutcome {
    Succeeded,
    Failed,
    TimedOut,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestMeasurement {
    pub model: String,
    pub message_chars: u64,
    pub history_chars: u64,
    pub tool_schema_chars: u64,
    pub prefix_hash: String,
    #[serde(default = "default_profile_name")]
    pub profile: String,
}

fn default_profile_name() -> String {
    "default".to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRequestRecord {
    pub index: usize,
    pub elapsed_ms: u64,
    pub usage: Option<TokenUsage>,
    #[serde(default)]
    pub stage: Option<ExecutionStage>,
    #[serde(default = "default_request_attempts")]
    pub attempts: u32,
    #[serde(default)]
    pub measurement: Option<RequestMeasurement>,
    #[serde(default)]
    pub error_kind: Option<String>,
}

impl Default for ModelRequestRecord {
    fn default() -> Self {
        Self {
            index: 0,
            elapsed_ms: 0,
            usage: None,
            stage: None,
            attempts: default_request_attempts(),
            measurement: None,
            error_kind: None,
        }
    }
}

const fn default_request_attempts() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub name: String,
    pub used: usize,
    pub elapsed_ms: u64,
    pub outcome: ToolOutcome,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub elapsed_ms: u64,
    pub model_requests: Vec<ModelRequestRecord>,
    pub tool_calls: Vec<ToolCallRecord>,
    #[serde(default)]
    pub lane_id: Option<String>,
    #[serde(default)]
    pub execution_id: Option<String>,
    #[serde(default)]
    pub work_item_id: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub model: String,
}

impl ExecutionReport {
    pub fn from_events(
        elapsed_ms: u64,
        lane_id: Option<String>,
        execution_id: Option<String>,
        events: impl IntoIterator<Item = StreamEvent>,
    ) -> Self {
        let mut model_requests = Vec::new();
        let mut tool_calls = Vec::new();
        let mut stage = None;
        let mut attempts = 0_u32;
        let mut measurement = None;
        let mut error_kind = None;
        let mut work_item_id = None;
        let mut role = None;
        let mut model = String::new();
        for event in events {
            match event {
                StreamEvent::Stage(current) => stage = Some(current),
                StreamEvent::ModelAttempt { .. } => attempts = attempts.saturating_add(1),
                StreamEvent::ModelMeasured {
                    measurement: current,
                } => {
                    if !current.model.is_empty() {
                        model = current.model.clone();
                    }
                    measurement = Some(current);
                }
                StreamEvent::ModelFailed {
                    error_kind: current,
                } => error_kind = Some(current),
                StreamEvent::WorkItem {
                    work_item_id: current,
                    role: current_role,
                } => {
                    work_item_id = Some(current);
                    role = Some(current_role);
                }
                StreamEvent::ModelFinished { elapsed_ms, usage } => {
                    model_requests.push(ModelRequestRecord {
                        index: model_requests.len() + 1,
                        elapsed_ms,
                        usage,
                        stage: stage.clone(),
                        attempts: if attempts == 0 { 1 } else { attempts },
                        measurement: measurement.clone(),
                        error_kind: error_kind.clone(),
                    });
                    attempts = 0;
                    measurement = None;
                    error_kind = None;
                }
                StreamEvent::ToolFinished {
                    name,
                    used,
                    elapsed_ms,
                    outcome,
                } => tool_calls.push(ToolCallRecord {
                    name,
                    used,
                    elapsed_ms,
                    outcome,
                }),
                _ => {}
            }
        }
        let role = role.unwrap_or_else(|| {
            if lane_id.is_some() {
                "lane".to_owned()
            } else {
                "main".to_owned()
            }
        });
        Self {
            elapsed_ms,
            model_requests,
            tool_calls,
            lane_id,
            execution_id,
            work_item_id,
            role,
            model,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum StreamEvent {
    Text(String),
    Stage(ExecutionStage),
    ModelStarted,
    /// 每次真实 HTTP 尝试都发送一次，避免重试成本被隐藏。
    ModelAttempt {
        attempt: u32,
    },
    /// 一次逻辑请求的输入规模与稳定前缀指纹。
    ModelMeasured {
        measurement: RequestMeasurement,
    },
    /// 仅携带分类，不保存可能含敏感信息的原始错误。
    ModelFailed {
        error_kind: String,
    },
    /// 将模型调用归属到真实工作单与 Lane 角色。
    WorkItem {
        work_item_id: String,
        role: String,
    },
    ModelFinished {
        elapsed_ms: u64,
        usage: Option<TokenUsage>,
    },
    ToolStarted {
        name: String,
        used: usize,
    },
    ToolFinished {
        name: String,
        used: usize,
        elapsed_ms: u64,
        outcome: ToolOutcome,
    },
    Finished,
}

// 这是进程内 Provider 接口，所有实现均由本 crate 控制；目前不要求跨线程发送 Future。
#[allow(async_fn_in_trait)]
pub trait ModelProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage>;

    /// 默认实现兼容不支持流式的假模型：完整文本作为一次增量回调。
    async fn complete_streaming(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<AssistantMessage> {
        on_event(StreamEvent::ModelStarted);
        let started = Instant::now();
        let reply = self.complete(messages, tools).await?;
        on_event(StreamEvent::ModelFinished {
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            usage: None,
        });
        if let Some(content) = reply.content.as_deref() {
            on_event(StreamEvent::Text(content.to_owned()));
        }
        on_event(StreamEvent::Finished);
        Ok(reply)
    }
}

#[derive(Debug, Error)]
enum ModelError {
    #[error("模型请求超时：{url}\n{message}")]
    Timeout { url: String, message: String },

    #[error("无法连接模型服务：{url}\n{message}")]
    Connect { url: String, message: String },

    #[error("模型请求传输失败：{url}\n{message}")]
    Transport { url: String, message: String },

    #[error("模型服务返回 HTTP {status}：{url}\n{body}")]
    Http {
        status: StatusCode,
        url: String,
        body: String,
        retry_after: Option<Duration>,
    },

    #[error("无法解析模型响应：{0}")]
    Decode(reqwest::Error),

    #[error("模型响应协议错误：{0}")]
    Protocol(String),
}

impl ModelError {
    fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout { .. } | Self::Connect { .. } | Self::Transport { .. } => true,
            Self::Http { status, .. } => {
                matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
            }
            Self::Decode(_) | Self::Protocol(_) => false,
        }
    }

    fn rejects_stream_usage(&self) -> bool {
        let Self::Http { status, body, .. } = self else {
            return false;
        };
        if !matches!(status.as_u16(), 400 | 422) {
            return false;
        }
        let body = body.to_ascii_lowercase();
        body.contains("stream_options") || body.contains("include_usage")
    }

    fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Http { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    fn kind(&self) -> String {
        match self {
            Self::Timeout { .. } => "timeout".to_owned(),
            Self::Connect { .. } => "connect".to_owned(),
            Self::Transport { .. } => "transport".to_owned(),
            Self::Http { status, .. } => format!("http_{}", status.as_u16()),
            Self::Decode(_) => "decode".to_owned(),
            Self::Protocol(_) => "protocol".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    pub max_attempts: usize,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_millis(200),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl RetryPolicy {
    fn delay_for(&self, error: &ModelError, attempt: usize) -> Duration {
        if let Some(retry_after) = error.retry_after() {
            return retry_after.min(self.max_delay);
        }

        let exponent = attempt.saturating_sub(1).min(15) as u32;
        let factor = 1_u32 << exponent;

        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }
}

/// 按显式代理配置创建模型客户端，no_proxy 支持 host、域名后缀和 CIDR。
pub fn model_http_client(
    base_url: &str,
    timeout: Duration,
    proxy: &crate::config::ProxyConfig,
) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().timeout(timeout);
    match proxy.mode {
        crate::config::ProxyMode::Off => {
            builder = builder.no_proxy();
        }
        crate::config::ProxyMode::System => {
            if should_bypass_proxy(base_url, &proxy.no_proxy) {
                builder = builder.no_proxy();
            }
        }
        crate::config::ProxyMode::Url => {
            if should_bypass_proxy(base_url, &proxy.no_proxy) {
                builder = builder.no_proxy();
            } else {
                let url = proxy
                    .url
                    .as_deref()
                    .context("proxy.mode = \"url\" 时必须配置 proxy.url")?;
                builder = builder.proxy(reqwest::Proxy::all(url).context("无法配置模型代理")?);
            }
        }
    }
    builder.build().context("无法创建模型 HTTP 客户端")
}

pub(crate) fn should_bypass_proxy(base_url: &str, rules: &[String]) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let ip = host.parse::<std::net::IpAddr>().ok();
    rules.iter().any(|rule| {
        let rule = rule.trim().to_ascii_lowercase();
        if rule == "*" {
            return true;
        }
        if rule.starts_with('.') {
            return host.ends_with(&rule);
        }
        if rule.contains('/') {
            return ip.is_some_and(|ip| ip_matches_cidr(ip, &rule));
        }
        host == rule
    })
}

fn ip_matches_cidr(ip: std::net::IpAddr, cidr: &str) -> bool {
    let Some((network, prefix)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(network) = network.parse::<std::net::IpAddr>() else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match (ip, network) {
        (std::net::IpAddr::V4(ip), std::net::IpAddr::V4(network)) if prefix <= 32 => {
            let mask = u32::MAX.checked_shl((32 - prefix).into()).unwrap_or(0);
            u32::from(ip) & mask == u32::from(network) & mask
        }
        (std::net::IpAddr::V6(ip), std::net::IpAddr::V6(network)) if prefix <= 128 => {
            let mask = u128::MAX.checked_shl((128 - prefix).into()).unwrap_or(0);
            u128::from(ip) & mask == u128::from(network) & mask
        }
        _ => false,
    }
}

#[derive(Clone)]
pub struct HttpProvider {
    client: reqwest::Client,
    config: Config,
    retry_policy: RetryPolicy,
    stream_usage_supported: Option<bool>,
}

impl HttpProvider {
    pub fn new(client: reqwest::Client, config: Config) -> Self {
        Self {
            client,
            config,
            retry_policy: RetryPolicy::default(),
            stream_usage_supported: None,
        }
    }

    pub fn agent_limits(&self) -> crate::agent::AgentLimits {
        crate::agent::AgentLimits::from_config(&self.config)
    }

    #[cfg(test)]
    pub fn with_retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }

    async fn complete_inner(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
        stream: bool,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<AssistantMessage> {
        let configured_attempts = self.retry_policy.max_attempts.max(1);
        let mut max_attempts = configured_attempts;
        let mut request_stream_usage = stream && self.stream_usage_supported != Some(false);
        let started = Instant::now();
        on_event(StreamEvent::ModelMeasured {
            measurement: crate::efficiency::measure_request(
                messages,
                tools,
                &self.config.model,
                &self.config.profile,
            )?,
        });

        // 预留一次仅用于 stream_options 协议回退的尝试；普通失败仍受原预算限制。
        for attempt in 1..=configured_attempts.saturating_add(1) {
            on_event(StreamEvent::ModelAttempt {
                attempt: u32::try_from(attempt).unwrap_or(u32::MAX),
            });
            debug!(
                attempt,
                max_attempts,
                stream,
                message_count = messages.len(),
                tool_count = tools.len(),
                "开始向模型服务发送请求"
            );

            let mut emitted = false;
            let result = chat(
                &self.client,
                &self.config.base_url,
                &self.config.api_key,
                &self.config.model,
                self.config.max_tokens,
                messages,
                tools,
                stream,
                request_stream_usage,
                self.config.logging.model_content,
                &mut |event| {
                    if matches!(&event, StreamEvent::Text(_)) {
                        emitted = true;
                    }
                    on_event(event);
                },
            )
            .await;

            match result {
                Ok(reply) => {
                    if request_stream_usage {
                        self.stream_usage_supported = Some(true);
                    }
                    // 明确的结束事件由呈现层处理，不把换行伪装成模型文本。
                    if stream {
                        on_event(StreamEvent::Finished);
                    }

                    debug!(
                        attempt,
                        stream,
                        has_text = reply.content.is_some(),
                        tool_call_count = reply.tool_calls.as_ref().map_or(0, Vec::len),
                        "模型响应解析完成"
                    );
                    return Ok(reply);
                }
                Err(error) => {
                    if request_stream_usage && error.rejects_stream_usage() {
                        self.stream_usage_supported = Some(false);
                        request_stream_usage = false;
                        max_attempts = max_attempts.saturating_add(1);
                        debug!(
                            attempt,
                            "服务商拒绝 stream_options.include_usage，使用一次有界兼容回退"
                        );
                        continue;
                    }
                    // 已经显示的文本不能在后台重试时再输出一遍。
                    let can_retry = attempt < max_attempts && error.is_retryable() && !emitted;

                    if !can_retry {
                        on_event(StreamEvent::ModelFailed {
                            error_kind: error.kind(),
                        });
                        on_event(StreamEvent::ModelFinished {
                            elapsed_ms: u64::try_from(started.elapsed().as_millis())
                                .unwrap_or(u64::MAX),
                            usage: None,
                        });
                        return Err(anyhow::Error::new(error));
                    }

                    let delay = self.retry_policy.delay_for(&error, attempt);
                    debug!(
                        attempt,
                        delay_ms = delay.as_millis(),
                        error = %error,
                        "模型调用出现可重试错误，等待后重试"
                    );
                    tokio::time::sleep(delay).await;
                }
            }
        }

        unreachable!("重试循环至少执行一次")
    }
}

impl ModelProvider for HttpProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        self.complete_inner(messages, tools, false, &mut |_| {})
            .await
    }

    async fn complete_streaming(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<AssistantMessage> {
        self.complete_inner(messages, tools, true, on_event).await
    }
}

fn log_preview(text: &str) -> String {
    const MAX_CHARS: usize = 12_000;
    if text.chars().count() <= MAX_CHARS {
        return text.to_owned();
    }
    format!(
        "{}…（日志内容已截断）",
        text.chars().take(MAX_CHARS).collect::<String>()
    )
}

fn log_fingerprint(text: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
}

// 这些参数分别属于连接、认证、协议和流式回调，合并只会增加无意义包装。
#[allow(clippy::too_many_arguments)]
async fn chat(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    max_tokens: u32,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    request_stream_usage: bool,
    log_model_content: bool,
    on_event: &mut dyn FnMut(StreamEvent),
) -> Result<AssistantMessage, ModelError> {
    on_event(StreamEvent::ModelStarted);
    let started = Instant::now();
    let request = ChatRequest {
        model,
        messages: messages.to_vec(),
        tools: tools.to_vec(),
        stream,
        max_tokens,
        stream_options: (stream && request_stream_usage).then_some(StreamOptions {
            include_usage: true,
        }),
    };

    let tool_names: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.function.name.as_str())
        .collect();

    debug!(?tool_names, stream, "本次模型请求配置");
    let request_messages = serde_json::to_string(&request.messages)
        .unwrap_or_else(|error| format!("无法序列化请求消息日志：{error}"));
    if log_model_content {
        debug!(
            model,
            max_tokens,
            messages = %log_preview(&request_messages),
            "模型请求消息全文"
        );
        if let Ok(tool_definitions) = serde_json::to_string(&request.tools) {
            trace!(tools = %log_preview(&tool_definitions), "模型请求工具定义");
        }
    } else {
        debug!(
            model,
            max_tokens,
            message_count = request.messages.len(),
            message_chars = request_messages.chars().count(),
            tool_count = request.tools.len(),
            request_hash = %log_fingerprint(&request_messages),
            "模型请求摘要（内容日志已关闭）"
        );
        trace!(tool_count = request.tools.len(), "模型请求工具定义摘要");
    }

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let response = client
        .post(url.clone())
        .bearer_auth(api_key)
        .json(&request)
        .send()
        .await
        .map_err(|error| classify_request_error(error, url.clone()))?;

    let status = response.status();
    debug!(
        %status,
        content_type = ?response.headers().get(reqwest::header::CONTENT_TYPE),
        stream,
        "收到模型 HTTP 响应头"
    );

    if !status.is_success() {
        let retry_after = parse_retry_after(response.headers());
        let text = response
            .text()
            .await
            .map_err(|error| ModelError::Transport {
                url: url.clone(),
                message: request_error_message(error),
            })?;
        let body = sanitize_model_response(&text, api_key);

        return Err(ModelError::Http {
            status,
            url: url.clone(),
            body,
            retry_after,
        });
    }

    let (reply, usage) = if stream {
        parse_stream(response, on_event, &url, log_model_content).await?
    } else {
        let response: ChatResponse = response.json().await.map_err(ModelError::Decode)?;
        let ChatResponse { choices, usage } = response;
        let reply = choices
            .into_iter()
            .next()
            .context("模型没有返回任何 choice")
            .map_err(|error| ModelError::Protocol(error.to_string()))?
            .message;

        if log_model_content {
            debug!(
                content = %log_preview(reply.content.as_deref().unwrap_or_default()),
                tool_calls = %serde_json::to_string(&reply.tool_calls).unwrap_or_default(),
                "模型非流式返回全文"
            );
        } else {
            debug!(
                content_chars = reply.content.as_deref().unwrap_or_default().chars().count(),
                tool_call_count = reply.tool_calls.as_deref().unwrap_or_default().len(),
                content_hash = %log_fingerprint(reply.content.as_deref().unwrap_or_default()),
                "模型非流式返回摘要（内容日志已关闭）"
            );
        }
        validate_reply(&reply)?;
        if let Some(content) = reply.content.as_deref() {
            on_event(StreamEvent::Text(content.to_owned()));
        }
        (reply, usage)
    };
    on_event(StreamEvent::ModelFinished {
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        usage,
    });
    Ok(reply)
}

#[derive(Deserialize)]
struct StreamChunk {
    choices: Vec<StreamChoice>,
    #[serde(default)]
    usage: Option<TokenUsage>,
}

#[derive(Deserialize)]
struct StreamChoice {
    delta: StreamDelta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct StreamDelta {
    content: Option<String>,
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<StreamToolCall>>,
}

#[derive(Deserialize)]
struct StreamToolCall {
    index: usize,
    id: Option<String>,
    function: Option<StreamFunction>,
}

#[derive(Deserialize)]
struct StreamFunction {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct ToolCallBuilder {
    id: String,
    name: String,
    arguments: String,
}

async fn parse_stream(
    response: reqwest::Response,
    on_event: &mut dyn FnMut(StreamEvent),
    url: &str,
    log_model_content: bool,
) -> Result<(AssistantMessage, Option<TokenUsage>), ModelError> {
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut content = String::new();
    let mut reasoning_content = String::new();
    let mut builders: BTreeMap<usize, ToolCallBuilder> = BTreeMap::new();
    let mut usage = None;
    let mut done = false;
    let mut finish_reason = None;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| ModelError::Transport {
            url: url.to_owned(),
            message: request_error_message(error),
        })?;
        buffer.extend_from_slice(&chunk);

        while let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
            let line = buffer.drain(..=newline).collect::<Vec<_>>();
            if process_sse_line(
                &line,
                &mut content,
                &mut reasoning_content,
                &mut builders,
                &mut usage,
                &mut finish_reason,
                log_model_content,
                on_event,
            )? {
                done = true;
                break;
            }
        }

        if done {
            break;
        }
    }

    if !done && !buffer.is_empty() {
        process_sse_line(
            &buffer,
            &mut content,
            &mut reasoning_content,
            &mut builders,
            &mut usage,
            &mut finish_reason,
            log_model_content,
            on_event,
        )?;
    }

    validate_stream_termination(done, finish_reason.as_deref())?;

    let content = if content.is_empty() {
        None
    } else {
        Some(content)
    };
    let tool_calls = if builders.is_empty() {
        None
    } else {
        Some(
            builders
                .into_values()
                .map(|call| ToolCall {
                    id: call.id,
                    function: FunctionCall {
                        name: call.name,
                        arguments: call.arguments,
                    },
                })
                .collect(),
        )
    };

    let reply = AssistantMessage {
        content,
        tool_calls,
    };
    if log_model_content {
        let reasoning_log = if reasoning_content.is_empty() {
            "(服务商未返回推理字段)".to_owned()
        } else {
            log_preview(&reasoning_content)
        };
        debug!(
            content = %log_preview(reply.content.as_deref().unwrap_or_default()),
            reasoning_content = %reasoning_log,
            tool_calls = %serde_json::to_string(&reply.tool_calls).unwrap_or_default(),
            "模型流式返回全文"
        );
    } else {
        debug!(
            content_chars = reply.content.as_deref().unwrap_or_default().chars().count(),
            reasoning_chars = reasoning_content.chars().count(),
            tool_call_count = reply.tool_calls.as_deref().unwrap_or_default().len(),
            content_hash = %log_fingerprint(reply.content.as_deref().unwrap_or_default()),
            reasoning_hash = %log_fingerprint(&reasoning_content),
            "模型流式返回摘要（内容日志已关闭）"
        );
    }
    validate_reply(&reply)?;
    Ok((reply, usage))
}

fn validate_stream_termination(done: bool, finish_reason: Option<&str>) -> Result<(), ModelError> {
    if matches!(
        finish_reason,
        Some("length" | "max_tokens" | "content_filter")
    ) {
        return Err(ModelError::Protocol(format!(
            "模型流式输出被截断，finish_reason={}",
            finish_reason.unwrap_or_default()
        )));
    }
    if !done && finish_reason.is_none() {
        return Err(ModelError::Protocol(
            "模型流式输出意外结束：未收到 [DONE] 或 finish_reason".to_owned(),
        ));
    }
    Ok(())
}

/// 处理一行 SSE；网络 chunk 可以出现在任意字节位置，因此先按行重组。
// 解析器显式接收各项可变状态，避免为内部热路径增加包装和间接状态所有权。
#[allow(clippy::too_many_arguments)]
fn process_sse_line(
    bytes: &[u8],
    content: &mut String,
    reasoning_content: &mut String,
    builders: &mut BTreeMap<usize, ToolCallBuilder>,
    usage: &mut Option<TokenUsage>,
    finish_reason: &mut Option<String>,
    log_model_content: bool,
    on_event: &mut dyn FnMut(StreamEvent),
) -> Result<bool, ModelError> {
    let line = std::str::from_utf8(bytes)
        .map_err(|error| ModelError::Protocol(format!("SSE 不是 UTF-8：{error}")))?
        .trim_end_matches(['\r', '\n']);

    if line.is_empty() || line.starts_with(':') {
        return Ok(false);
    }

    let Some(data) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let data = data.trim_start();

    if data == "[DONE]" {
        return Ok(true);
    }

    let chunk: StreamChunk = serde_json::from_str(data)
        .map_err(|error| ModelError::Protocol(format!("无法解析 SSE JSON：{error}")))?;
    let StreamChunk {
        choices,
        usage: chunk_usage,
    } = chunk;
    if chunk_usage.is_some() {
        *usage = chunk_usage;
    }

    for choice in choices {
        if let Some(reason) = choice.finish_reason {
            *finish_reason = Some(reason);
        }
        if let Some(text) = choice.delta.content
            && !text.is_empty()
        {
            content.push_str(&text);
            on_event(StreamEvent::Text(text.to_owned()));
        }

        if let Some(reasoning) = choice.delta.reasoning_content
            && !reasoning.is_empty()
        {
            if log_model_content {
                trace!(fragment = %log_preview(&reasoning), "模型思考增量");
            }
            reasoning_content.push_str(&reasoning);
        }

        for fragment in choice.delta.tool_calls.unwrap_or_default() {
            let builder = builders.entry(fragment.index).or_default();

            if let Some(id) = fragment.id {
                builder.id.push_str(&id);
            }

            if let Some(function) = fragment.function {
                if let Some(name) = function.name {
                    builder.name.push_str(&name);
                }
                if let Some(arguments) = function.arguments {
                    builder.arguments.push_str(&arguments);
                }
            }
        }
    }

    Ok(false)
}

fn validate_reply(reply: &AssistantMessage) -> Result<(), ModelError> {
    let has_text = reply
        .content
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty());
    let has_tool_calls = reply
        .tool_calls
        .as_ref()
        .is_some_and(|calls| !calls.is_empty());

    if !has_text && !has_tool_calls {
        return Err(ModelError::Protocol(
            "模型既没有返回文本，也没有请求工具".to_owned(),
        ));
    }

    if let Some(calls) = &reply.tool_calls {
        for call in calls {
            if call.id.is_empty() || call.function.name.is_empty() {
                return Err(ModelError::Protocol(
                    "工具调用缺少 id 或 function.name".to_owned(),
                ));
            }
        }
    }

    Ok(())
}

fn classify_request_error(error: reqwest::Error, url: String) -> ModelError {
    if error.is_timeout() {
        let message = request_error_message(error);
        ModelError::Timeout { url, message }
    } else if error.is_connect() {
        let message = request_error_message(error);
        ModelError::Connect { url, message }
    } else {
        let message = request_error_message(error);
        ModelError::Transport { url, message }
    }
}

fn request_error_message(error: reqwest::Error) -> String {
    format!("{:#}", anyhow::Error::new(error))
}

fn sanitize_model_response(body: &str, api_key: &str) -> String {
    let redacted = if api_key.is_empty() {
        body.to_owned()
    } else {
        body.replace(api_key, "[REDACTED]")
    };
    const MAX_CHARS: usize = 4_000;
    if redacted.chars().count() > MAX_CHARS {
        format!(
            "{}……<响应体已截断>",
            redacted.chars().take(MAX_CHARS).collect::<String>()
        )
    } else {
        redacted
    }
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();

    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }

    let date = DateTime::parse_from_rfc2822(value).ok()?;
    let remaining = date.with_timezone(&Utc) - Utc::now();

    remaining
        .to_std()
        .ok()
        .filter(|duration| !duration.is_zero())
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    #[test]
    fn request_includes_configured_max_tokens() {
        let request = ChatRequest {
            model: "test-model",
            messages: Vec::new(),
            tools: Vec::new(),
            stream: false,
            max_tokens: 8192,
            stream_options: None,
        };
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["max_tokens"], 8192);
        assert!(value.get("stream_options").is_none());
    }

    #[test]
    fn stream_request_asks_for_usage() {
        let request = ChatRequest {
            model: "test-model",
            messages: Vec::new(),
            tools: Vec::new(),
            stream: true,
            max_tokens: 8192,
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
        };
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);
    }

    #[test]
    fn no_proxy_rules_match_hosts_domains_and_cidrs() {
        let rules = crate::config::ProxyConfig::default().no_proxy;
        for url in [
            "http://127.0.0.1:8080/v1",
            "http://192.168.254.127:8080/v1",
            "http://10.1.2.3/v1",
            "http://172.16.2.3/v1",
            "http://localhost:8080/v1",
            "http://mini1.local:8080/v1",
        ] {
            assert!(should_bypass_proxy(url, &rules), "应绕过代理：{url}");
        }
        for url in [
            "https://api.openai.com/v1",
            "https://www.example.com/v1",
            "not a url",
        ] {
            assert!(!should_bypass_proxy(url, &rules), "不应绕过代理：{url}");
        }
        assert!(should_bypass_proxy(
            "http://service.internal/v1",
            &[".internal".to_owned()]
        ));
        assert!(should_bypass_proxy(
            "http://10.1.2.3/v1",
            &["10.1.0.0/16".to_owned()]
        ));
        assert!(!should_bypass_proxy(
            "http://10.2.2.3/v1",
            &["10.1.0.0/16".to_owned()]
        ));
        assert!(!should_bypass_proxy("http://127.0.0.1/v1", &[]));
    }

    #[test]
    fn tool_result_preserves_call_id() -> anyhow::Result<()> {
        let message = Message::tool_result("call_123".to_owned(), "file content".to_owned());
        let value = serde_json::to_value(message)?;

        assert_eq!(value["role"], "tool");
        assert_eq!(value["tool_call_id"], "call_123");
        assert_eq!(value["content"], "file content");
        assert!(value.get("tool_calls").is_none());
        Ok(())
    }

    #[test]
    fn history_tool_call_includes_function_type() -> anyhow::Result<()> {
        let message = Message {
            role: "assistant".to_owned(),
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_123".to_owned(),
                function: FunctionCall {
                    name: "read_file".to_owned(),
                    arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                },
            }]),
            tool_call_id: None,
        };

        let value = serde_json::to_value(message)?;
        let call = &value["tool_calls"][0];
        assert_eq!(call["id"], "call_123");
        assert_eq!(call["type"], "function");
        assert_eq!(call["function"]["name"], "read_file");
        Ok(())
    }

    #[test]
    fn reasoning_is_collected_separately_from_answer() -> anyhow::Result<()> {
        let line =
            r#"data: {"choices":[{"delta":{"reasoning_content":"先分析","content":"正式答案"}}]}

"#
            .as_bytes();
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut builders = BTreeMap::new();
        let mut usage = None;
        let mut finish_reason = None;
        process_sse_line(
            line,
            &mut content,
            &mut reasoning,
            &mut builders,
            &mut usage,
            &mut finish_reason,
            false,
            &mut |_| {},
        )?;
        assert_eq!(content, "正式答案");
        assert_eq!(reasoning, "先分析");
        assert!(builders.is_empty());
        Ok(())
    }

    #[test]
    fn stream_termination_requires_normal_evidence() {
        assert!(validate_stream_termination(true, Some("stop")).is_ok());
        assert!(validate_stream_termination(false, Some("tool_calls")).is_ok());
        assert!(validate_stream_termination(false, None).is_err());
        assert!(validate_stream_termination(true, Some("length")).is_err());
        assert!(validate_stream_termination(false, Some("max_tokens")).is_err());
    }

    #[test]
    fn model_response_diagnostics_redact_keys_and_keep_the_url() {
        let error = ModelError::Http {
            status: StatusCode::BAD_GATEWAY,
            url: "http://192.168.1.20/v1/chat/completions".to_owned(),
            body: sanitize_model_response("gateway failed: test-key", "test-key"),
            retry_after: None,
        };
        let message = error.to_string();
        assert!(message.contains("502 Bad Gateway"));
        assert!(message.contains("http://192.168.1.20/v1/chat/completions"));
        assert!(message.contains("[REDACTED]"));
        assert!(!message.contains("test-key"));
    }

    #[test]
    fn permanent_http_errors_are_not_retryable() {
        let error = ModelError::Http {
            status: StatusCode::UNAUTHORIZED,
            url: "https://example.invalid/chat/completions".to_owned(),
            body: "invalid key".to_owned(),
            retry_after: None,
        };
        assert!(!error.is_retryable());
    }

    #[tokio::test]
    async fn rate_limited_request_is_retried() -> anyhow::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let responses = vec![
            (
                "429 Too Many Requests",
                Some(0),
                r#"{"error":"rate limited"}"#,
            ),
            (
                "200 OK",
                None,
                r#"{"choices":[{"message":{"content":"重试成功","tool_calls":null}}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
            ),
        ];

        let server = tokio::spawn(async move {
            for (status, retry_after, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0_u8; 8192];
                let _ = socket.read(&mut buffer).await.unwrap();
                let retry_header = retry_after
                    .map(|seconds| format!("Retry-After: {seconds}\r\n"))
                    .unwrap_or_default();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{retry_header}Connection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let config = Config {
            base_url: format!("http://{address}"),
            api_key: "test-key".to_owned(),
            model: "test-model".to_owned(),
            profile: "default".to_owned(),
            max_tokens: 4096,
            max_steps: 16,
            max_tool_calls: 32,
            max_context_chars: 24_000,
            compact_tool_results: true,
            request_timeout_ms: 180_000,
            tools: Default::default(),
            mcp: Default::default(),
            skills: Default::default(),
            proxy: Default::default(),
            orchestration: Default::default(),
            workspace: Default::default(),
            lanes: Default::default(),
            models: Default::default(),
            routing: Default::default(),
            logging: Default::default(),
            gateway: Default::default(),
        };
        let mut provider =
            HttpProvider::new(reqwest::Client::new(), config).with_retry_policy(RetryPolicy {
                max_attempts: 2,
                base_delay: Duration::ZERO,
                max_delay: Duration::ZERO,
            });

        let mut usage = None;
        let reply = provider
            .complete_inner(&[], &[], false, &mut |event| {
                if let StreamEvent::ModelFinished {
                    usage: model_usage, ..
                } = event
                {
                    usage = model_usage;
                }
            })
            .await?;
        server.await?;
        assert_eq!(reply.content.as_deref(), Some("重试成功"));
        assert_eq!(
            usage,
            Some(TokenUsage {
                prompt_tokens: 12,
                completion_tokens: 4,
                total_tokens: 16,
                cached_input_tokens: None,
            })
        );
        Ok(())
    }

    #[tokio::test]
    async fn streaming_text_and_fragmented_tool_call_are_assembled() -> anyhow::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;

        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Cargo.toml\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n",
            "data: [DONE]\n\n"
        );

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 8192];
            let _ = socket.read(&mut buffer).await.unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );

            // 强制拆成两次 TCP 写入，验证解析不依赖网络 chunk 边界。
            let split = response.len() / 2;
            socket
                .write_all(&response.as_bytes()[..split])
                .await
                .unwrap();
            socket
                .write_all(&response.as_bytes()[split..])
                .await
                .unwrap();
        });

        let config = Config {
            base_url: format!("http://{address}"),
            api_key: "test-key".to_owned(),
            model: "test-model".to_owned(),
            profile: "default".to_owned(),
            max_tokens: 4096,
            max_steps: 16,
            max_tool_calls: 32,
            max_context_chars: 24_000,
            compact_tool_results: true,
            request_timeout_ms: 180_000,
            tools: Default::default(),
            mcp: Default::default(),
            skills: Default::default(),
            proxy: Default::default(),
            orchestration: Default::default(),
            workspace: Default::default(),
            lanes: Default::default(),
            models: Default::default(),
            routing: Default::default(),
            logging: Default::default(),
            gateway: Default::default(),
        };
        let mut provider = HttpProvider::new(reqwest::Client::new(), config);
        let mut streamed = String::new();
        let mut finished = false;
        let mut usage = None;

        let reply = provider
            .complete_streaming(&[], &[], &mut |event| match event {
                StreamEvent::Text(text) => streamed.push_str(&text),
                StreamEvent::Finished => finished = true,
                StreamEvent::ModelFinished {
                    usage: model_usage, ..
                } => usage = model_usage,
                _ => {}
            })
            .await?;
        server.await?;

        assert_eq!(streamed, "hello world");
        assert!(finished);
        assert_eq!(reply.content.as_deref(), Some("hello world"));
        assert_eq!(
            usage,
            Some(TokenUsage {
                prompt_tokens: 11,
                completion_tokens: 7,
                total_tokens: 18,
                cached_input_tokens: None,
            })
        );
        let calls = reply.tool_calls.expect("应该包含工具调用");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].function.name, "read_file");
        assert_eq!(calls[0].function.arguments, r#"{"path":"Cargo.toml"}"#);
        Ok(())
    }

    #[tokio::test]
    async fn unsupported_stream_usage_falls_back_once_and_counts_attempts() -> anyhow::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0_u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                requests.push(request);
                let (status, content_type, body) = if index == 0 {
                    (
                        "400 Bad Request",
                        "application/json",
                        r#"{"error":"Unknown field stream_options"}"#.to_owned(),
                    )
                } else {
                    (
                        "200 OK",
                        "text/event-stream",
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"兼容成功\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":3,\"total_tokens\":11}}\n\n",
                            "data: [DONE]\n\n"
                        )
                        .to_owned(),
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let config = Config {
            base_url: format!("http://{address}"),
            api_key: "test-key".to_owned(),
            model: "test-model".to_owned(),
            profile: "default".to_owned(),
            max_tokens: 4096,
            max_steps: 16,
            max_tool_calls: 32,
            max_context_chars: 24_000,
            compact_tool_results: true,
            request_timeout_ms: 180_000,
            tools: Default::default(),
            mcp: Default::default(),
            skills: Default::default(),
            proxy: Default::default(),
            orchestration: Default::default(),
            workspace: Default::default(),
            lanes: Default::default(),
            models: Default::default(),
            routing: Default::default(),
            logging: Default::default(),
            gateway: Default::default(),
        };
        let mut provider =
            HttpProvider::new(reqwest::Client::new(), config).with_retry_policy(RetryPolicy {
                max_attempts: 1,
                base_delay: Duration::ZERO,
                max_delay: Duration::ZERO,
            });
        let mut attempts = 0;
        let mut usage = None;
        let reply = provider
            .complete_streaming(&[], &[], &mut |event| match event {
                StreamEvent::ModelAttempt { .. } => attempts += 1,
                StreamEvent::ModelFinished {
                    usage: model_usage, ..
                } => usage = model_usage,
                _ => {}
            })
            .await?;
        let requests = server.await?;
        assert_eq!(reply.content.as_deref(), Some("兼容成功"));
        assert_eq!(attempts, 2, "协议回退也是一次真实 HTTP 尝试");
        assert_eq!(provider.stream_usage_supported, Some(false));
        assert!(requests[0].contains("\"stream_options\":{\"include_usage\":true}"));
        assert!(!requests[1].contains("stream_options"));
        assert_eq!(usage.map(|usage| usage.total_tokens), Some(11));
        Ok(())
    }

    #[test]
    fn usage_parses_cached_tokens_without_hiding_missing_details() {
        let usage: TokenUsage = serde_json::from_str(
            r#"{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120,"prompt_tokens_details":{"cached_tokens":64}}"#,
        )
        .unwrap();
        assert_eq!(usage.cached_input_tokens, Some(64));
        let missing: TokenUsage = serde_json::from_str(r#"{"prompt_tokens":10}"#).unwrap();
        assert_eq!(missing.cached_input_tokens, None);
    }

    #[test]
    fn report_keeps_attempts_failures_and_work_item_attribution() {
        let measurement = RequestMeasurement {
            model: "test-model".to_owned(),
            profile: "default".to_owned(),
            message_chars: 100,
            history_chars: 80,
            tool_schema_chars: 20,
            prefix_hash: "sha256:test".to_owned(),
        };
        let report = ExecutionReport::from_events(
            500,
            Some("lane-1".to_owned()),
            Some("execution-1".to_owned()),
            vec![
                StreamEvent::Stage(ExecutionStage::Working),
                StreamEvent::WorkItem {
                    work_item_id: "work-1".to_owned(),
                    role: "worker".to_owned(),
                },
                StreamEvent::ModelMeasured { measurement },
                StreamEvent::ModelAttempt { attempt: 1 },
                StreamEvent::ModelAttempt { attempt: 2 },
                StreamEvent::ModelFailed {
                    error_kind: "timeout".to_owned(),
                },
                StreamEvent::ModelFinished {
                    elapsed_ms: 500,
                    usage: None,
                },
            ],
        );
        assert_eq!(report.work_item_id.as_deref(), Some("work-1"));
        assert_eq!(report.role, "worker");
        assert_eq!(report.model, "test-model");
        let request = &report.model_requests[0];
        assert_eq!(request.attempts, 2);
        assert_eq!(request.stage, Some(ExecutionStage::Working));
        assert_eq!(request.error_kind.as_deref(), Some("timeout"));
        assert_eq!(
            request.measurement.as_ref().map(|item| item.history_chars),
            Some(80)
        );
    }
}
