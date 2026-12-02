use anyhow::bail;
use tracing::{debug, info};

use crate::{
    context::build_context,
    model::{Message, ModelProvider},
    tool::ToolRegistry,
};

/// 驱动“模型 → 工具 → 模型”的状态循环。
///
/// 该函数不处理终端输入，也不知道底层模型使用什么 HTTP 协议。
pub async fn run_agent<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &ToolRegistry,
) -> anyhow::Result<String> {
    // 防止模型反复请求工具，导致任务无法结束。
    const MAX_STEPS: usize = 8;
    // 上下文预算限制。
    const MAX_CONTEXT_CHARS: usize = 24_000;

    // 本轮任务期间注册表不变，因此不需要每一步重新构造声明。
    let definitions = tools.definitions();

    for step in 1..=MAX_STEPS {
        debug!(
            step,
            max_steps = MAX_STEPS,
            history_len = messages.len(),
            "开始一轮模型推理"
        );

        let request_messages = build_context(messages, MAX_CONTEXT_CHARS);

        debug!(
            full_history_messages = messages.len(),
            request_messages = request_messages.len(),
            max_context_chars = MAX_CONTEXT_CHARS,
            "模型请求上下文构造完成"
        );

        let reply = provider.complete(&request_messages, &definitions).await?;

        if let Some(calls) = reply.tool_calls.filter(|calls| !calls.is_empty()) {
            debug!(tool_call_count = calls.len(), "模型请求执行工具");

            // 必须先保存 assistant 的 tool_calls，
            // 后续 tool 消息才有明确的请求来源。
            messages.push(Message {
                role: "assistant".to_owned(),
                content: reply.content,
                tool_calls: Some(calls.clone()),
                tool_call_id: None,
            });

            for call in calls {
                debug!(
                    call_id = %call.id,
                    tool = %call.function.name,
                    arguments = %call.function.arguments,
                    "开始执行工具"
                );

                let output = tools.execute(&call);

                // 只记录结果长度，不打印可能敏感的文件内容。
                debug!(
                    call_id = %call.id,
                    output_bytes = output.len(),
                    "工具执行结束，准备写回结果"
                );

                messages.push(Message::tool_result(call.id, output));
            }

            debug!("工具结果已写入历史，重新请求模型");

            // 工具结果不是最终答案，需要让模型继续处理。
            continue;
        }

        if let Some(answer) = reply.content {
            if !answer.trim().is_empty() {
                messages.push(Message::text("assistant", answer.clone()));

                info!(step, answer_bytes = answer.len(), "智能体执行完成");

                return Ok(answer);
            }
        }

        bail!("模型返回了无法处理的消息");
    }

    bail!("智能体达到最大执行步数：{MAX_STEPS}")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use anyhow::Context;

    use super::*;
    use crate::{
        model::{AssistantMessage, FunctionCall, ToolCall, ToolDefinition},
        tool::ReadFileTool,
    };

    /// 按预设顺序返回模型响应，并记录每次收到的消息历史。
    struct MockProvider {
        replies: VecDeque<AssistantMessage>,
        requests: Vec<Vec<Message>>,
    }

    impl MockProvider {
        fn new(replies: Vec<AssistantMessage>) -> Self {
            Self {
                replies: replies.into(),
                requests: Vec::new(),
            }
        }
    }

    impl ModelProvider for MockProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            self.requests.push(messages.to_vec());

            self.replies
                .pop_front()
                .context("MockProvider 没有剩余的预设响应")
        }
    }

    fn text_reply(content: &str) -> AssistantMessage {
        AssistantMessage {
            content: Some(content.to_owned()),
            tool_calls: None,
        }
    }

    #[tokio::test]
    async fn agent_executes_tool_and_returns_final_answer() -> anyhow::Result<()> {
        let provider_replies = vec![
            // 第一次响应：模型要求读取 Cargo.toml。
            AssistantMessage {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_test".to_owned(),
                    function: FunctionCall {
                        name: "read_file".to_owned(),
                        arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                    },
                }]),
            },
            // 第二次响应：模型根据工具结果给出最终回答。
            text_reply("已经读取 Cargo.toml"),
        ];

        let mut provider = MockProvider::new(provider_replies);
        let mut messages = vec![Message::text("user", "请读取 Cargo.toml")];
        let mut tools = ToolRegistry::new();
        tools.register(ReadFileTool)?;

        let answer = run_agent(&mut provider, &mut messages, &tools).await?;

        assert_eq!(answer, "已经读取 Cargo.toml");
        assert_eq!(provider.requests.len(), 2);

        // 第一次请求只有用户问题。
        assert_eq!(provider.requests[0].len(), 1);
        assert_eq!(provider.requests[0][0].role, "user");

        // 第二次请求增加了 assistant 工具请求和 tool 结果。
        assert_eq!(provider.requests[1].len(), 3);
        assert_eq!(provider.requests[1][1].role, "assistant");
        assert_eq!(provider.requests[1][2].role, "tool");

        assert_eq!(
            provider.requests[1][2].tool_call_id.as_deref(),
            Some("call_test")
        );

        let tool_content = provider.requests[1][2]
            .content
            .as_deref()
            .expect("工具消息应该包含文件内容");

        assert!(tool_content.contains("[package]"));

        assert_eq!(messages.last().unwrap().role, "assistant");
        assert_eq!(
            messages.last().unwrap().content.as_deref(),
            Some("已经读取 Cargo.toml")
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools.definitions().len(), 1);

        Ok(())
    }
}
