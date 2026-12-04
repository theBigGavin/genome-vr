use std::sync::Arc;

use genome_vr::{
    config::{McpServerConfig, McpTransport},
    model::{FunctionCall, ToolCall},
    tool::{McpToolProvider, ToolContext, ToolRegistry},
};

fn server_config(timeout_ms: u64) -> McpServerConfig {
    McpServerConfig {
        name: "echo".to_owned(),
        transport: McpTransport::Stdio,
        url: None,
        bearer_token: None,
        command: "python3".to_owned(),
        args: vec!["tests/fixtures/mcp_echo_server.py".to_owned()],
        enabled: true,
        request_timeout_ms: timeout_ms,
        max_output_chars: 12,
    }
}

fn tool_call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: format!("call_{name}"),
        function: FunctionCall {
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_mcp_discovers_calls_and_handles_failures() -> anyhow::Result<()> {
    let mut provider = McpToolProvider::connect(server_config(30)).await?;
    let registry = ToolRegistry::new();
    assert_eq!(registry.load_from(&mut provider).await?, 4);
    let registry = Arc::new(registry);
    let _reload_task = provider.spawn_reload_listener(Arc::clone(&registry));

    let tools = Arc::clone(&registry);
    let output = tokio::task::spawn_blocking(move || {
        tools.execute_detailed(
            &tool_call("mcp__echo__echo", r#"{"text":"hello mcp"}"#),
            &ToolContext::default(),
        )
    })
    .await?;
    assert!(output.succeeded);
    assert_eq!(output.content, "hello mcp");

    let tools = Arc::clone(&registry);
    let output = tokio::task::spawn_blocking(move || {
        tools.execute_detailed(&tool_call("mcp__echo__long", "{}"), &ToolContext::default())
    })
    .await?;
    assert!(output.succeeded);
    assert_eq!(output.content.chars().count(), 12);
    assert!(output.content.ends_with('…'));

    let tools = Arc::clone(&registry);
    let output = tokio::task::spawn_blocking(move || {
        tools.execute_detailed(
            &tool_call("mcp__echo__enable_extra", "{}"),
            &ToolContext::default(),
        )
    })
    .await?;
    assert!(output.succeeded);
    for _ in 0..50 {
        if registry.contains("mcp__echo__extra") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        registry.contains("mcp__echo__extra"),
        "tools/list_changed 应触发热重载"
    );

    let tools = Arc::clone(&registry);
    let output = tokio::task::spawn_blocking(move || {
        tools.execute_detailed(&tool_call("mcp__echo__slow", "{}"), &ToolContext::default())
    })
    .await?;
    assert!(!output.succeeded);
    assert!(output.content.contains("超时"));

    let output = registry.execute_detailed(
        &tool_call("mcp__echo__missing", "{}"),
        &ToolContext::default(),
    );
    assert!(!output.succeeded);
    assert!(output.content.contains("未知工具"));
    Ok(())
}
