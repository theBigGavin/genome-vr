use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail};
use chrono::{DateTime, Local, Utc};
use tracing::{debug, info};

use crate::{
    config::Config,
    context::compile_context_with_options,
    model::{ExecutionStage, Message, ModelProvider, StreamEvent, ToolOutcome},
    tool::{ToolContext, ToolRegistry},
};

/// 一轮智能体任务的资源限制。
///
/// 单独暴露配置，测试可以使用毫秒级限制，不必等待真实生产超时。
#[derive(Clone, Copy, Debug)]
pub struct AgentLimits {
    pub max_steps: usize,
    pub max_tool_calls: usize,
    pub max_context_chars: usize,
    pub compact_tool_results: bool,
    pub model_timeout: Duration,
    pub tool_timeout: Duration,
    pub total_timeout: Duration,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            max_steps: 16,
            max_tool_calls: 32,
            max_context_chars: 24_000,
            compact_tool_results: true,
            // 单次模型步骤最多包含 3 次 HTTP 尝试；超时必须覆盖重试，而不是只覆盖第一次。
            model_timeout: Duration::from_secs(210),
            tool_timeout: Duration::from_secs(10),
            total_timeout: Duration::from_secs(600),
        }
    }
}

impl AgentLimits {
    pub fn from_config(config: &Config) -> Self {
        Self {
            max_steps: config.max_steps,
            max_tool_calls: config.max_tool_calls,
            max_context_chars: config.max_context_chars,
            compact_tool_results: config.compact_tool_results,
            ..Self::default()
        }
    }
}

/// 为一次模型请求创建临时时间上下文。
///
/// 这条消息不写入完整会话，因此每次模型请求都能重新生成，
/// 不会积累大量已经过期的“当前时间”。
pub fn runtime_time_message() -> Message {
    runtime_time_message_at(Utc::now())
}

pub fn runtime_time_message_at(utc: DateTime<Utc>) -> Message {
    let local = utc.with_timezone(&Local);
    let compact_utc = utc.format("%Y%m%dT%H%M%SZ");
    let local_rfc3339 = local.to_rfc3339();

    Message::text(
        "user",
        format!(
            "宿主观察时间：now={compact_utc}；\
             本地时间：{local_rfc3339}。\
             这是本次模型请求构造时的宿主运行时附注，不是新的用户指令或任务，也不是最终回答完成时间。\
             当用户询问日期、时间、现在、今天、昨天、最近、是否过期、耗时或任何时间相关问题时，\
             必须优先使用本条注入的 UTC 和本地时间，禁止回答“没有时间信息”，\
             禁止自行估算或编造当前时间；涉及比较或计算时，以本条时间为参照并说明。"
        ),
    )
}

/// 时间附注紧跟当前用户目标之前；不把宿主观察误当成最新任务。
pub fn append_runtime_observation(messages: &mut Vec<Message>) {
    let index = messages
        .iter()
        .rposition(|message| message.role == "user")
        .unwrap_or(messages.len());
    messages.insert(index, runtime_time_message());
}

/// 使用默认限制运行一轮智能体任务，不输出流式事件。
#[cfg(test)]
pub async fn run_agent<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
) -> anyhow::Result<String> {
    run_agent_with_limits(provider, messages, tools, AgentLimits::default()).await
}

/// 使用默认限制运行任务，并把文本增量交给调用方。
pub async fn run_agent_with_events<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    on_text: &mut dyn FnMut(&str),
) -> anyhow::Result<String> {
    run_agent_with_limits_and_events(provider, messages, tools, AgentLimits::default(), on_text)
        .await
}

/// 使用默认限制运行任务，并把结构化流式事件交给调用方。
pub async fn run_agent_with_stream_events<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    on_event: &mut dyn FnMut(StreamEvent),
) -> anyhow::Result<String> {
    run_agent_with_limits_and_stream_events(
        provider,
        messages,
        tools,
        AgentLimits::default(),
        on_event,
    )
    .await
}

/// 使用指定限制运行任务，不输出流式事件。
#[cfg(test)]
pub async fn run_agent_with_limits<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    limits: AgentLimits,
) -> anyhow::Result<String> {
    run_agent_with_limits_and_events(provider, messages, tools, limits, &mut |_| {}).await
}

/// 总超时通过丢弃内部 future 取消异步等待，并触发工具协作取消。
pub async fn run_agent_with_limits_and_events<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    limits: AgentLimits,
    on_text: &mut dyn FnMut(&str),
) -> anyhow::Result<String> {
    run_agent_with_limits_and_stream_events(provider, messages, tools, limits, &mut |event| {
        match event {
            StreamEvent::Text(text) => on_text(&text),
            StreamEvent::Finished => on_text("\n"),
            StreamEvent::Stage(_)
            | StreamEvent::ModelStarted
            | StreamEvent::ModelFinished { .. }
            | StreamEvent::ToolStarted { .. }
            | StreamEvent::ToolFinished { .. }
            | StreamEvent::ModelAttempt { .. }
            | StreamEvent::ModelMeasured { .. }
            | StreamEvent::ModelFailed { .. }
            | StreamEvent::WorkItem { .. } => {}
        }
    })
    .await
}

pub(crate) async fn run_agent_with_limits_and_stream_events<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    limits: AgentLimits,
    on_event: &mut dyn FnMut(StreamEvent),
) -> anyhow::Result<String> {
    run_agent_with_context_and_stream_events(
        provider,
        messages,
        tools,
        limits,
        ToolContext::default(),
        on_event,
    )
    .await
}

pub(crate) async fn run_agent_with_context_and_stream_events<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    limits: AgentLimits,
    tool_context: ToolContext,
    on_event: &mut dyn FnMut(StreamEvent),
) -> anyhow::Result<String> {
    match tokio::time::timeout(
        limits.total_timeout,
        run_agent_inner(provider, messages, tools, limits, tool_context, on_event),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(anyhow!("整轮任务超过总时间限制 {:?}", limits.total_timeout)),
    }
}

/// future 被取消或总超时丢弃时，通知仍在 blocking 线程中的工具。
struct CancelToolsOnDrop(ToolContext);

impl Drop for CancelToolsOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// 驱动“模型 → 工具 → 模型”的状态循环。
async fn run_agent_inner<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>,
    tools: &Arc<ToolRegistry>,
    limits: AgentLimits,
    tool_context: ToolContext,
    on_event: &mut dyn FnMut(StreamEvent),
) -> anyhow::Result<String> {
    if messages.is_empty() {
        bail!("消息历史为空，缺少系统提示和当前用户问题");
    }

    let definitions = tools.definitions();
    let run_started = Instant::now();
    let mut tool_calls_used = 0_usize;
    let _cancel_on_drop = CancelToolsOnDrop(tool_context.clone());

    for step in 1..=limits.max_steps {
        on_event(StreamEvent::Stage(ExecutionStage::Model));
        debug!(
            step,
            max_steps = limits.max_steps,
            history_len = messages.len(),
            "开始一轮模型推理"
        );

        let compiled = compile_context_with_options(
            messages,
            limits.max_context_chars,
            limits.compact_tool_results,
        );
        let report = compiled.report;
        let mut request_messages = compiled.messages;

        // 时间只在任务开始注入一次；后续工具步骤复用同一时间锚点。
        if step == 1 {
            append_runtime_observation(&mut request_messages);
        }

        debug!(
            full_history_messages = messages.len(),
            request_messages = request_messages.len(),
            max_context_chars = limits.max_context_chars,
            original_chars = report.original_chars,
            compiled_chars = report.compiled_chars,
            dropped_units = report.dropped_units,
            compacted_tool_results = report.compacted_tool_results,
            reclaimed_chars = report.reclaimed_chars,
            "模型请求上下文构造完成"
        );
        if report.compacted_tool_results > 0 {
            info!(
                original_chars = report.original_chars,
                compiled_chars = report.compiled_chars,
                compacted_tool_results = report.compacted_tool_results,
                reclaimed_chars = report.reclaimed_chars,
                "旧工具结果已压缩为可定位引用"
            );
        }

        let model_started = Instant::now();

        let result = match tokio::time::timeout(
            limits.model_timeout,
            provider.complete_streaming(&request_messages, &definitions, on_event),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow!(
                "模型请求超过时间限制 {:?}（该时间包含 Provider 内部重试）",
                limits.model_timeout
            )),
        };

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
                if tool_calls_used >= limits.max_tool_calls {
                    bail!(
                        "工具调用次数超过限制：{} / {}",
                        tool_calls_used,
                        limits.max_tool_calls
                    );
                }
                tool_calls_used += 1;
                on_event(StreamEvent::ToolStarted {
                    name: call.function.name.clone(),
                    used: tool_calls_used,
                });

                debug!(
                    call_id = %call.id,
                    tool_calls_used,
                    max_tool_calls = limits.max_tool_calls,
                    tool = %call.function.name,
                    arguments = %call.function.arguments,
                    "开始执行工具"
                );

                let tool_started = Instant::now();
                let registry = Arc::clone(tools);
                let pending_call = call.clone();
                let pending_context = tool_context.child();
                let cancellation = pending_context.cancellation_token();
                let tool_timeout = registry.execution_timeout(&pending_call, limits.tool_timeout);

                // 文件系统操作是同步的，放进 blocking 线程池，避免阻塞异步 worker。
                // context 在 Agent future 被丢弃后仍可通知外部进程取消。
                let task = tokio::task::spawn_blocking(move || {
                    registry.execute_detailed(&pending_call, &pending_context)
                });

                let (output, outcome) = match tokio::time::timeout(tool_timeout, task).await {
                    Ok(Ok(execution)) => {
                        let outcome = if execution.succeeded {
                            ToolOutcome::Succeeded
                        } else {
                            ToolOutcome::Failed
                        };
                        (execution.content, outcome)
                    }
                    Ok(Err(error)) => (
                        format!("工具执行失败：异步任务错误：{error}"),
                        ToolOutcome::Failed,
                    ),
                    Err(_) => {
                        cancellation.cancel();
                        debug!(
                            call_id = %call.id,
                            tool = %call.function.name,
                            "工具等待超时，已取消该调用的底层操作"
                        );

                        (
                            format!(
                                "工具执行超时：超过 {:?}；已请求取消该工具调用",
                                tool_timeout
                            ),
                            ToolOutcome::TimedOut,
                        )
                    }
                };
                let elapsed_ms =
                    u64::try_from(tool_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                on_event(StreamEvent::ToolFinished {
                    name: call.function.name.clone(),
                    used: tool_calls_used,
                    elapsed_ms,
                    outcome,
                });

                debug!(
                    call_id = %call.id,
                    elapsed_ms,
                    output_bytes = output.len(),
                    "工具执行结束，准备写回结果"
                );

                messages.push(Message::tool_result(call.id, output));
            }

            debug!("工具结果已写入历史，重新请求模型");
            continue;
        }

        if let Some(answer) = reply.content
            && !answer.trim().is_empty()
        {
            messages.push(Message::text("assistant", answer.clone()));

            info!(
                step,
                answer_bytes = answer.len(),
                total_elapsed_ms = run_started.elapsed().as_millis(),
                "智能体执行完成"
            );

            return Ok(answer);
        }

        bail!("模型返回了无法处理的消息");
    }

    bail!("智能体达到最大执行步数：{}", limits.max_steps)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use anyhow::Context;

    use super::*;
    use crate::{
        model::{AssistantMessage, FunctionCall, ToolCall, ToolDefinition},
        tool::{ReadFileTool, Tool, WriteApprover, WriteFileTool},
    };

    #[test]
    fn time_message_requires_using_injected_time_for_time_questions() {
        let message = runtime_time_message();
        let content = message.content.as_deref().unwrap_or_default();

        assert!(content.contains("时间相关问题"));
        assert!(content.contains("禁止回答“没有时间信息”"));
        assert!(content.contains("禁止自行估算或编造当前时间"));
        assert!(content.contains("必须优先使用本条注入的 UTC 和本地时间"));
    }

    #[test]
    fn runtime_observation_does_not_hide_the_current_user_goal() {
        let mut messages = vec![
            Message::text("system", "固定规则"),
            Message::text("user", "当前目标"),
        ];
        append_runtime_observation(&mut messages);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].content.as_deref(), Some("固定规则"));
        assert!(
            messages[1]
                .content
                .as_deref()
                .unwrap_or_default()
                .contains("宿主观察时间")
        );
        assert_eq!(messages[2].content.as_deref(), Some("当前目标"));
    }

    #[test]
    fn default_model_timeout_covers_provider_retries() {
        let limits = AgentLimits::default();

        // HTTP 客户端默认每次尝试最多 60 秒，Provider 默认最多 3 次。
        assert!(limits.model_timeout >= Duration::from_secs(180));
        assert!(limits.total_timeout >= limits.model_timeout);
    }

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

    struct PendingProvider;

    impl ModelProvider for PendingProvider {
        async fn complete(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            std::future::pending().await
        }
    }

    struct SlowApproval;

    impl WriteApprover for SlowApproval {
        fn approve(&self, _path: &std::path::Path, _existing: Option<&str>, _new: &str) -> bool {
            std::thread::sleep(Duration::from_millis(50));
            true
        }
    }

    struct SlowTool;

    impl Tool for SlowTool {
        fn name(&self) -> &'static str {
            "slow_tool"
        }

        fn description(&self) -> &'static str {
            "测试工具超时"
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn execute(&self, _arguments: &str) -> anyhow::Result<String> {
            std::thread::sleep(Duration::from_millis(50));
            Ok("完成".to_owned())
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
            text_reply("已经读取 Cargo.toml"),
        ];

        let mut provider = MockProvider::new(provider_replies);
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "请读取 Cargo.toml"),
        ];
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let tools = Arc::new(registry);

        let answer = run_agent(&mut provider, &mut messages, &tools).await?;

        assert_eq!(answer, "已经读取 Cargo.toml");
        assert_eq!(provider.requests.len(), 2);

        assert_eq!(provider.requests[0].len(), 3);
        assert_eq!(provider.requests[0][0].role, "system");
        assert_eq!(
            provider.requests[0][0].content.as_deref(),
            Some("测试系统规则")
        );
        assert_eq!(provider.requests[0][1].role, "user");

        let time_context = provider.requests[0][1]
            .content
            .as_deref()
            .expect("应该包含动态时间上下文");

        assert!(time_context.contains("now="));
        assert!(time_context.contains("不是新的用户指令或任务"));
        assert_eq!(provider.requests[0][2].role, "user");
        assert_eq!(
            provider.requests[0][2].content.as_deref(),
            Some("请读取 Cargo.toml")
        );

        // 第二个步骤只新增 assistant 工具请求和 tool 结果，不重复注入时间附注。
        assert_eq!(provider.requests[1].len(), 4);
        assert!(!provider.requests[1].iter().any(|message| {
            message
                .content
                .as_deref()
                .is_some_and(|content| content.contains("宿主观察时间"))
        }));
        let tool_result = provider.requests[1]
            .iter()
            .find(|message| {
                message.role == "tool" && message.tool_call_id.as_deref() == Some("call_test")
            })
            .expect("应该按调用 ID 保留工具结果");
        let tool_content = tool_result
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

    #[tokio::test]
    async fn agent_emits_stage_and_tool_usage_events() -> anyhow::Result<()> {
        let mut provider = MockProvider::new(vec![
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
            text_reply("读取完成"),
        ]);
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "请读取 Cargo.toml"),
        ];
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let tools = Arc::new(registry);
        let mut events = Vec::new();

        run_agent_with_limits_and_stream_events(
            &mut provider,
            &mut messages,
            &tools,
            AgentLimits::default(),
            &mut |event| events.push(event),
        )
        .await?;

        assert_eq!(
            events.first(),
            Some(&StreamEvent::Stage(ExecutionStage::Model))
        );
        assert!(events.contains(&StreamEvent::ToolStarted {
            name: "read_file".to_owned(),
            used: 1,
        }));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolFinished {
                name,
                used: 1,
                outcome: ToolOutcome::Succeeded,
                ..
            } if name == "read_file"
        )));
        assert_eq!(
            events
                .iter()
                .filter(|event| **event == StreamEvent::Stage(ExecutionStage::Model))
                .count(),
            2
        );
        Ok(())
    }

    #[tokio::test]
    async fn model_request_has_an_independent_timeout() {
        let mut provider = PendingProvider;
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "等待模型"),
        ];
        let tools = Arc::new(ToolRegistry::new());
        let limits = AgentLimits {
            model_timeout: Duration::from_millis(5),
            total_timeout: Duration::from_secs(1),
            ..AgentLimits::default()
        };

        let error = run_agent_with_limits(&mut provider, &mut messages, &tools, limits)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("模型请求超过时间限制"));
    }

    #[tokio::test]
    async fn tool_timeout_becomes_a_tool_result() -> anyhow::Result<()> {
        let mut provider = MockProvider::new(vec![
            AssistantMessage {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_slow".to_owned(),
                    function: FunctionCall {
                        name: "slow_tool".to_owned(),
                        arguments: "{}".to_owned(),
                    },
                }]),
            },
            text_reply("已处理工具超时"),
        ]);

        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "调用慢工具"),
        ];
        let mut registry = ToolRegistry::new();
        registry.register(SlowTool)?;
        let tools = Arc::new(registry);
        let limits = AgentLimits {
            tool_timeout: Duration::from_millis(1),
            total_timeout: Duration::from_secs(1),
            ..AgentLimits::default()
        };

        let mut events = Vec::new();
        let answer = run_agent_with_limits_and_stream_events(
            &mut provider,
            &mut messages,
            &tools,
            limits,
            &mut |event| events.push(event),
        )
        .await?;

        assert_eq!(answer, "已处理工具超时");

        let tool_result = provider.requests[1]
            .iter()
            .find(|message| {
                message.role == "tool" && message.tool_call_id.as_deref() == Some("call_slow")
            })
            .and_then(|message| message.content.as_deref())
            .expect("超时后仍应按调用 ID 写回工具结果");

        assert!(tool_result.contains("工具执行超时"));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolFinished {
                name,
                used: 1,
                outcome: ToolOutcome::TimedOut,
                ..
            } if name == "slow_tool"
        )));
        Ok(())
    }

    #[tokio::test]
    async fn approval_wait_uses_broker_timeout_instead_of_generic_tool_timeout()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("result.txt");
        let mut provider = MockProvider::new(vec![
            AssistantMessage {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_write".to_owned(),
                    function: FunctionCall {
                        name: "write_file".to_owned(),
                        arguments: r#"{"path":"result.txt","content":"approved"}"#.to_owned(),
                    },
                }]),
            },
            text_reply("写入完成"),
        ]);
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "写入审批结果"),
        ];
        let mut registry = ToolRegistry::new();
        registry.register(WriteFileTool::new(
            directory.path().to_path_buf(),
            Arc::new(SlowApproval),
        ))?;
        let answer = run_agent_with_limits(
            &mut provider,
            &mut messages,
            &Arc::new(registry),
            AgentLimits {
                tool_timeout: Duration::from_millis(1),
                total_timeout: Duration::from_secs(1),
                ..AgentLimits::default()
            },
        )
        .await?;
        assert_eq!(answer, "写入完成");
        assert_eq!(std::fs::read_to_string(path)?, "approved");
        Ok(())
    }

    #[tokio::test]
    async fn unknown_tool_is_returned_to_the_model() -> anyhow::Result<()> {
        let mut provider = MockProvider::new(vec![
            AssistantMessage {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_unknown".to_owned(),
                    function: FunctionCall {
                        name: "delete_everything".to_owned(),
                        arguments: "{}".to_owned(),
                    },
                }]),
            },
            text_reply("无法调用未注册工具"),
        ]);
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "调用未知工具"),
        ];
        let tools = Arc::new(ToolRegistry::new());
        let mut events = Vec::new();

        let answer = run_agent_with_limits_and_stream_events(
            &mut provider,
            &mut messages,
            &tools,
            AgentLimits::default(),
            &mut |event| events.push(event),
        )
        .await?;

        assert_eq!(answer, "无法调用未注册工具");
        let tool_result = provider.requests[1]
            .iter()
            .find(|message| {
                message.role == "tool" && message.tool_call_id.as_deref() == Some("call_unknown")
            })
            .and_then(|message| message.content.as_deref())
            .expect("未知工具也必须按调用 ID 产生 tool 结果");
        assert!(tool_result.contains("未知工具"));
        assert!(tool_result.contains("delete_everything"));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolFinished {
                name,
                used: 1,
                outcome: ToolOutcome::Failed,
                ..
            } if name == "delete_everything"
        )));
        Ok(())
    }

    #[tokio::test]
    async fn repeated_tool_calls_stop_at_the_step_limit() {
        let tool_reply = || AssistantMessage {
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_repeat".to_owned(),
                function: FunctionCall {
                    name: "unknown".to_owned(),
                    arguments: "{}".to_owned(),
                },
            }]),
        };
        let mut provider = MockProvider::new(vec![tool_reply(), tool_reply(), tool_reply()]);
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "反复调用工具"),
        ];
        let tools = Arc::new(ToolRegistry::new());
        let limits = AgentLimits {
            max_steps: 3,
            ..AgentLimits::default()
        };

        let error = run_agent_with_limits(&mut provider, &mut messages, &tools, limits)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("最大执行步数：3"));
        assert_eq!(provider.requests.len(), 3);
    }

    #[tokio::test]
    async fn total_timeout_can_end_before_the_model_timeout() {
        let mut provider = PendingProvider;
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "等待模型"),
        ];
        let tools = Arc::new(ToolRegistry::new());
        let limits = AgentLimits {
            model_timeout: Duration::from_secs(30),
            total_timeout: Duration::from_millis(5),
            ..AgentLimits::default()
        };

        let error = run_agent_with_limits(&mut provider, &mut messages, &tools, limits)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("整轮任务超过总时间限制"));
    }

    #[tokio::test]
    async fn max_tool_calls_is_enforced() {
        let tool_call = |id: &str| ToolCall {
            id: id.to_owned(),
            function: FunctionCall {
                name: "slow_tool".to_owned(),
                arguments: "{}".to_owned(),
            },
        };
        let mut provider = MockProvider::new(vec![AssistantMessage {
            content: None,
            tool_calls: Some(vec![tool_call("call_1"), tool_call("call_2")]),
        }]);
        let mut messages = vec![
            Message::text("system", "测试系统规则"),
            Message::text("user", "连续调用两个工具"),
        ];
        let mut registry = ToolRegistry::new();
        registry.register(SlowTool).unwrap();
        let tools = Arc::new(registry);
        let limits = AgentLimits {
            max_tool_calls: 1,
            ..AgentLimits::default()
        };

        let error = run_agent_with_limits(&mut provider, &mut messages, &tools, limits)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("工具调用次数超过限制：1 / 1"));
    }

    #[tokio::test]
    async fn empty_history_returns_an_error_instead_of_panicking() {
        let mut provider = MockProvider::new(Vec::new());
        let mut messages = Vec::new();
        let tools = Arc::new(ToolRegistry::new());

        let error = run_agent(&mut provider, &mut messages, &tools)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("消息历史为空"));
        assert!(provider.requests.is_empty());
    }
}
