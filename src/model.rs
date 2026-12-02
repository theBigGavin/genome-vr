use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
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
///
/// 同一个类型同时表示 system、user、assistant 和 tool 消息。
/// 不需要的可选字段不会序列化进 JSON。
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

    /// 构造工具执行结果。
    ///
    /// tool_call_id 必须对应 assistant 之前返回的调用 ID。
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
///
/// 字段保持私有，由构造函数保证 type 始终为 function。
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
///
/// content 和 tool_calls 可能分别出现，也可能同时出现。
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
///
/// run_agent 只依赖这个接口，不需要知道底层使用 HTTP 还是测试假模型。
pub trait ModelProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage>;
}

/// 通过 OpenAI 兼容 HTTP 接口调用模型。
pub struct HttpProvider {
    client: reqwest::Client,
    config: Config,
}

impl HttpProvider {
    pub fn new(client: reqwest::Client, config: Config) -> Self {
        Self { client, config }
    }
}

impl ModelProvider for HttpProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        debug!(
            message_count = messages.len(),
            tool_count = tools.len(),
            "开始向模型服务发送请求"
        );

        let reply = chat(
            &self.client,
            &self.config.base_url,
            &self.config.api_key,
            &self.config.model,
            messages,
            tools,
        )
        .await?;

        let tool_call_count = reply.tool_calls.as_ref().map_or(0, Vec::len);

        debug!(
            has_text = reply.content.is_some(),
            tool_call_count, "模型响应解析完成"
        );

        Ok(reply)
    }
}

/// 发送一次非流式聊天请求。
///
/// 该函数不修改消息历史，也不执行工具；
/// 这些状态变化由智能体层负责。
async fn chat(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
) -> anyhow::Result<AssistantMessage> {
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

    debug!(
        url = %url,
        message_count = request.messages.len(),
        tool_count = request.tools.len(),
        "HTTP 请求体构造完成"
    );

    let response = client
        .post(url)
        .bearer_auth(api_key)
        .json(&request)
        .send()
        .await
        .context("无法连接模型服务")?
        .error_for_status()
        .context("模型服务返回了 HTTP 错误")?;

    let response: ChatResponse = response.json().await.context("无法解析模型响应")?;

    let reply = response
        .choices
        .into_iter()
        .next()
        .context("模型没有返回任何 choice")?
        .message;

    let has_text = reply
        .content
        .as_deref()
        .map_or(false, |text| !text.trim().is_empty());

    let has_tool_calls = reply
        .tool_calls
        .as_ref()
        .map_or(false, |calls| !calls.is_empty());

    if !has_text && !has_tool_calls {
        bail!("模型既没有返回文本，也没有请求工具");
    }

    Ok(reply)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_result_preserves_call_id() -> anyhow::Result<()> {
        let message = Message::tool_result("call_123".to_owned(), "file content".to_owned());

        let value = serde_json::to_value(message)?;

        assert_eq!(value["role"], "tool");
        assert_eq!(value["tool_call_id"], "call_123");
        assert_eq!(value["content"], "file content");

        // None 字段不应出现在模型请求 JSON 中。
        assert!(value.get("tool_calls").is_none());

        Ok(())
    }
}
