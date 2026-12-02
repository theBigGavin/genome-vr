use std::time::Instant;

use anyhow::bail;
use chrono::{Local, Utc};
use tracing::{debug, info};

use crate::{
    context::build_context,
    model::{Message, ModelProvider},
    tool::ToolRegistry,
};

/// 为一次模型请求创建临时时间上下文。
///
/// 这条消息不写入完整会话，因此每次模型请求都能重新生成，
/// 不会积累大量已经过期的“当前时间”。
fn runtime_time_message() -> Message {
    let utc = Utc::now();
    let local = utc.with_timezone(&Local);

    let compact_utc = utc.format("%Y%m%dT%H%M%SZ");
    let local_rfc3339 = local.to_rfc3339();

    Message::text(
        "system",
        format!(
            "宿主观察时间：now={compact_utc}；\
             本地时间：{local_rfc3339}。\
             这是本次模型请求构造时的时间，不是最终回答完成时间。"
        ),
    )
}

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
    let run_started = Instant::now();

    for step in 1..=MAX_STEPS {
        debug!(
            step,
            max_steps = MAX_STEPS,
            history_len = messages.len(),
            "开始一轮模型推理"
        );

        let mut request_messages = build_context(messages, MAX_CONTEXT_CHARS);
        // 当前程序保证第一条是持久化的系统提示。
        // 动态时间放在它后面，仅存在于本次请求视图中。
        request_messages.insert(1, runtime_time_message());

        debug!(
            full_history_messages = messages.len(),
            request_messages = request_messages.len(),
            max_context_chars = MAX_CONTEXT_CHARS,
            "模型请求上下文构造完成"
        );

        let model_started = Instant::now();

        let result = provider.complete(&request_messages, &definitions).await;

        debug!(
            step,
            elapsed_ms = model_started.elapsed().as_millis(),
            success = result.is_ok(),
            "模型请求结束"
        );

        let reply = result?;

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

                let tool_started = Instant::now();
                let output = tools.execute(&call);

                // 只记录结果长度，不打印可能敏感的文件内容。
                debug!(
                    call_id = %call.id,
                    elapsed_ms = tool_started.elapsed().as_millis(),
                    output_bytes = output.len(),
                    "工具执行结束，准备写回结果"
                );

                messages.push(Message::tool_result(call.id, output));
            }

            debug!("工具结果已写入历史，重新请求模型");

            // 工具结果不是最终答案，需要让模型继续处理。
            // 下一次循环会重新调用 runtime_time_message()，
            // 因此模型看到的是新一轮请求的时间，而不是首轮旧时间。
            continue;
        }

        if let Some(answer) = reply.content {
            if !answer.trim().is_empty() {
                messages.push(Message::text("assistant", answer.clone()));

                info!(
                    step,
                    answer_bytes = answer.len(),
                    total_elapsed_ms = run_started.elapsed().as_millis(),
                    "智能体执行完成"
                );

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
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "请读取 Cargo.toml"),
        ];
        let mut tools = ToolRegistry::new();
        tools.register(ReadFileTool)?;

        let answer = run_agent(&mut provider, &mut messages, &tools).await?;

        assert_eq!(answer, "已经读取 Cargo.toml");
        assert_eq!(provider.requests.len(), 2);

        // 第一次请求只有用户问题。
        assert_eq!(provider.requests[0].len(), 3);
        assert_eq!(provider.requests[0][0].role, "system");
        assert_eq!(provider.requests[0][1].role, "system");
        assert_eq!(provider.requests[0][2].role, "user");

        let time_context = provider.requests[0][1]
            .content
            .as_deref()
            .expect("应该包含动态时间上下文");

        assert!(time_context.contains("now="));

        // 第二次请求增加了 assistant 工具请求和 tool 结果。
        assert_eq!(provider.requests[1].len(), 5);
        assert_eq!(provider.requests[1][3].role, "assistant");
        assert_eq!(provider.requests[1][4].role, "tool");

        assert_eq!(
            provider.requests[1][4].tool_call_id.as_deref(),
            Some("call_test")
        );

        let tool_content = provider.requests[1][4]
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
