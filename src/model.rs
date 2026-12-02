use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, Utc};
use reqwest::{StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use crate::config::Config;

/// 发送给模型服务的 HTTP 请求体。
#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<Message>,
    tools: Vec<ToolDefinition>,
}

/// 对话历史中的一条消息。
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
    /// 构造 system、user 或普通 assistant 文本消息。
    pub fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// 构造与 assistant 工具请求对应的执行结果。
    pub fn tool_result(tool_call_id: String, content: String) -> Self {
        Self {
            role: "tool".to_owned(),
            content: Some(content),
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }
}

/// 发送给模型的一项工具声明。
#[derive(Clone, Serialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: FunctionDefinition,
}

#[derive(Clone, Serialize)]
struct FunctionDefinition {
    name: &'static str,
    description: &'static str,
    parameters: serde_json::Value,
}

impl ToolDefinition {
    pub fn function(
        name: &'static str,
        description: &'static str,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            tool_type: "function",
            function: FunctionDefinition {
                name,
                description,
                parameters,
            },
        }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: AssistantMessage,
}

/// 模型一次响应中的 assistant 消息。
#[derive(Deserialize)]
pub struct AssistantMessage {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub function: FunctionCall,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,

    /// 包含 JSON 文本的字符串，还需要由工具模块再次解析。
    pub arguments: String,
}

/// 智能体依赖的模型能力。
pub trait ModelProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage>;
}

/// 可分类的模型调用错误。
///
/// 重试策略依据错误类型判断，而不是对所有错误盲目重试。
#[derive(Debug, Error)]
enum ModelError {
    #[error("模型请求超时：{0}")]
    Timeout(reqwest::Error),

    #[error("无法连接模型服务：{0}")]
    Connect(reqwest::Error),

    #[error("模型请求传输失败：{0}")]
    Transport(reqwest::Error),

    #[error("模型服务返回 HTTP {status}：{body}")]
    Http {
        status: StatusCode,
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
            Self::Timeout(_) | Self::Connect(_) | Self::Transport(_) => true,
            Self::Http { status, .. } => {
                matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
            }
            Self::Decode(_) | Self::Protocol(_) => false,
        }
    }

    fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Http { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

/// HTTP 模型请求的重试限制。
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

/// 通过 OpenAI 兼容 HTTP 接口调用模型。
pub struct HttpProvider {
    client: reqwest::Client,
    config: Config,
    retry_policy: RetryPolicy,
}

impl HttpProvider {
    pub fn new(client: reqwest::Client, config: Config) -> Self {
        Self {
            client,
            config,
            retry_policy: RetryPolicy::default(),
        }
    }

    #[cfg(test)]
    pub fn with_retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }
}

impl ModelProvider for HttpProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        let max_attempts = self.retry_policy.max_attempts.max(1);

        for attempt in 1..=max_attempts {
            debug!(
                attempt,
                max_attempts,
                message_count = messages.len(),
                tool_count = tools.len(),
                "开始向模型服务发送请求"
            );

            match chat(
                &self.client,
                &self.config.base_url,
                &self.config.api_key,
                &self.config.model,
                messages,
                tools,
            )
            .await
            {
                Ok(reply) => {
                    let tool_call_count = reply.tool_calls.as_ref().map_or(0, Vec::len);

                    debug!(
                        attempt,
                        has_text = reply.content.is_some(),
                        tool_call_count,
                        "模型响应解析完成"
                    );

                    return Ok(reply);
                }
                Err(error) => {
                    let can_retry = attempt < max_attempts && error.is_retryable();

                    if !can_retry {
                        return Err(anyhow::Error::new(error));
                    }

                    let delay = self.retry_policy.delay_for(&error, attempt);

                    debug!(
                        attempt,
                        delay_ms = delay.as_millis(),
                        error = %error,
                        "模型调用出现可重试错误，等待后重试"
                    );

                    // Agent 外层总超时仍然覆盖这段 sleep。
                    tokio::time::sleep(delay).await;
                }
            }
        }

        unreachable!("重试循环至少执行一次，并在最后一次返回结果或错误")
    }
}

/// 发送一次非流式聊天请求，不修改历史，也不执行工具。
async fn chat(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
) -> Result<AssistantMessage, ModelError> {
    let request = ChatRequest {
        model,
        messages: messages.to_vec(),
        tools: tools.to_vec(),
    };

    let tool_names: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.function.name)
        .collect();

    debug!(
        ?tool_names,
        message_count = request.messages.len(),
        "本次模型请求携带的工具"
    );

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));

    let response = client
        .post(url)
        .bearer_auth(api_key)
        .json(&request)
        .send()
        .await
        .map_err(classify_request_error)?;

    let status = response.status();

    if !status.is_success() {
        let retry_after = parse_retry_after(response.headers());
        let text = response.text().await.map_err(ModelError::Transport)?;

        // 错误响应只保留有限预览，避免服务端异常返回撑满日志。
        let body = text.chars().take(2_000).collect();

        return Err(ModelError::Http {
            status,
            body,
            retry_after,
        });
    }

    let response: ChatResponse = response.json().await.map_err(ModelError::Decode)?;

    let reply = response
        .choices
        .into_iter()
        .next()
        .context("模型没有返回任何 choice")
        .map_err(|error| ModelError::Protocol(error.to_string()))?
        .message;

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

    Ok(reply)
}

fn classify_request_error(error: reqwest::Error) -> ModelError {
    if error.is_timeout() {
        ModelError::Timeout(error)
    } else if error.is_connect() {
        ModelError::Connect(error)
    } else {
        ModelError::Transport(error)
    }
}

/// 支持 Retry-After 秒数和 HTTP 日期两种常见形式。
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
    fn permanent_http_errors_are_not_retryable() {
        let error = ModelError::Http {
            status: StatusCode::UNAUTHORIZED,
            body: "invalid key".to_owned(),
            retry_after: None,
        };

        assert!(!error.is_retryable());
    }

    /// 启动只监听本机的临时 HTTP 服务，验证第一次限流、第二次成功的完整重试链路。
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
                r#"{"choices":[{"message":{"content":"重试成功","tool_calls":null}}]}"#,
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
                    "HTTP/1.1 {status}\r\n\
                     Content-Type: application/json\r\n\
                     Content-Length: {}\r\n\
                     {retry_header}\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );

                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let config = Config {
            base_url: format!("http://{address}"),
            api_key: "test-key".to_owned(),
            model: "test-model".to_owned(),
        };

        let mut provider =
            HttpProvider::new(reqwest::Client::new(), config).with_retry_policy(RetryPolicy {
                max_attempts: 2,
                base_delay: Duration::ZERO,
                max_delay: Duration::ZERO,
            });

        let reply = provider.complete(&[], &[]).await?;
        server.await?;

        assert_eq!(reply.content.as_deref(), Some("重试成功"));
        Ok(())
    }
}
