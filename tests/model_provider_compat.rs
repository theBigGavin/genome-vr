//! 真实模型服务商兼容性测试。
//!
//! 运行：cargo test --test model_provider_compat -- --ignored --nocapture
//! 连接信息从 config.extends.toml 读取；默认测试套件不会访问真实模型服务。

mod common;

use std::time::Duration;

use anyhow::Context;
use common::EvaluationFixture;
use genome_vr::{
    config::Config,
    efficiency::EfficiencyFilter,
    model::{ExecutionReport, HttpProvider, Message, ModelProvider, ToolDefinition},
    work::WorkStore,
};
use serde_json::json;

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务，并会产生 API 调用"]
async fn tool_call_round_trip_is_accepted_by_configured_provider() -> anyhow::Result<()> {
    let config = Config::load()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut provider = HttpProvider::new(client, config.clone());
    let fixture = EvaluationFixture::from_current_test()?;
    let store = WorkStore::open(&fixture.root.join("work.db"))?;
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

    let mut first_events = Vec::new();
    let first_result = provider
        .complete_streaming(&messages, &tools, &mut |event| first_events.push(event))
        .await;
    store.save_execution_report(&ExecutionReport::from_events(
        0,
        None,
        Some("provider-tools-first".to_owned()),
        first_events,
    ))?;
    let first_reply = first_result.context("首次工具调用请求失败")?;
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

    let mut second_events = Vec::new();
    let second_result = provider
        .complete_streaming(&messages, &tools, &mut |event| second_events.push(event))
        .await;
    store.save_execution_report(&ExecutionReport::from_events(
        0,
        None,
        Some("provider-tools-second".to_owned()),
        second_events,
    ))?;
    let second_reply = second_result.context("携带历史工具调用和工具结果的请求失败")?;
    let answer = second_reply.content.context("第二轮请求没有返回文本回答")?;
    anyhow::ensure!(
        answer.contains("genome-vr"),
        "第二轮回答未包含预期项目名：{answer}"
    );

    Ok(())
}

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务，会产生两次 API 调用"]
async fn request_efficiency_is_persisted_from_the_real_provider() -> anyhow::Result<()> {
    let config = Config::load()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut provider = HttpProvider::new(client, config.clone());
    let fixture = EvaluationFixture::from_current_test()?;
    let store = WorkStore::open(&fixture.root.join("work.db"))?;
    let messages = vec![
        Message::text("system", "你是效率账本兼容性测试助手，只返回简短答案。"),
        Message::text("user", "请只回答：账本测试完成"),
    ];
    let mut prefix_hashes = Vec::new();

    for index in 0..2 {
        let mut events = Vec::new();
        let result = provider
            .complete_streaming(&messages, &[], &mut |event| events.push(event))
            .await;
        let report =
            ExecutionReport::from_events(0, None, Some(format!("real-efficiency-{index}")), events);
        store.save_execution_report(&report)?;
        let reply = result.with_context(|| format!("真实模型第 {} 次请求失败", index + 1))?;
        anyhow::ensure!(reply.content.is_some(), "真实模型没有返回文本");
        anyhow::ensure!(report.model == config.model, "请求模型归属不正确");
        anyhow::ensure!(report.model_requests.len() == 1, "逻辑请求记录数量不正确");
        let record = &report.model_requests[0];
        let measurement = record.measurement.as_ref().context("缺少真实请求测量")?;
        anyhow::ensure!(measurement.message_chars > 0, "请求字符量没有记录");
        anyhow::ensure!(!measurement.prefix_hash.is_empty(), "前缀指纹为空");
        prefix_hashes.push(measurement.prefix_hash.clone());
    }

    anyhow::ensure!(prefix_hashes[0] == prefix_hashes[1], "相同请求指纹不稳定");
    let summary = store.efficiency_summary(&EfficiencyFilter::default())?;
    anyhow::ensure!(summary.requests == 2, "账本没有聚合两次真实请求");
    anyhow::ensure!(summary.total_tokens > 0, "真实 Token 用量没有进入账本");
    if summary.cache_observed_requests == 0 {
        eprintln!("服务商未返回 prompt_tokens_details.cached_tokens，缓存入库仍未验证");
    } else {
        anyhow::ensure!(
            summary.cache_observed_requests == 2,
            "缓存明细只记录了部分请求"
        );
    }
    println!("{}", summary.render("真实模型隔离测试"));
    Ok(())
}
