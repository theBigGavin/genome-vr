//! 真实模型服务商兼容性测试。
//!
//! 运行：cargo test --test model_provider_compat -- --ignored --nocapture
//! 连接信息从 config.extends.toml 读取；默认测试套件不会访问真实模型服务。

use std::time::Duration;

use anyhow::Context;
use genome_vr::{
    config::Config,
    model::{HttpProvider, Message, ModelProvider, ToolDefinition},
};
use serde_json::json;

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务，并会产生 API 调用"]
async fn tool_call_round_trip_is_accepted_by_configured_provider() -> anyhow::Result<()> {
    let config = Config::load()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut provider = HttpProvider::new(client, config);
    let tools = vec![ToolDefinition::function(
        "read_file",
        "读取项目中的文本文件",
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "项目内的相对文件路径"
                }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
    )];
    let mut messages = vec![
        Message::text(
            "system",
            "你是兼容性测试助手。需要文件内容时必须调用工具，不要猜测文件内容。",
        ),
        Message::text(
            "user",
            "请立即调用 read_file 工具读取 Cargo.toml。本轮只调用工具，不要直接回答。",
        ),
    ];

    let first_reply = provider
        .complete_streaming(&messages, &tools, &mut |_| {})
        .await
        .context("首次工具调用请求失败")?;
    let calls = first_reply
        .tool_calls
        .clone()
        .filter(|calls| !calls.is_empty())
        .context("模型没有按测试要求发起工具调用")?;
    let call = calls.first().context("工具调用列表为空")?;
    anyhow::ensure!(
        call.function.name == "read_file",
        "模型调用了非预期工具：{}",
        call.function.name
    );
    let call_id = call.id.clone();

    messages.push(Message {
        role: "assistant".to_owned(),
        content: first_reply.content,
        tool_calls: Some(calls),
        tool_call_id: None,
    });
    messages.push(Message::tool_result(
        call_id,
        "[package]\nname = \"genome-vr\"\nversion = \"0.1.0\"\n".to_owned(),
    ));
    messages.push(Message::text(
        "user",
        "工具结果已返回。请用一句中文告诉我项目名称，不要再调用工具。",
    ));

    let second_reply = provider
        .complete_streaming(&messages, &tools, &mut |_| {})
        .await
        .context("携带历史工具调用和工具结果的请求失败")?;
    let answer = second_reply.content.context("第二轮请求没有返回文本回答")?;
    anyhow::ensure!(
        answer.contains("genome-vr"),
        "第二轮回答未包含预期项目名：{answer}"
    );

    Ok(())
}
