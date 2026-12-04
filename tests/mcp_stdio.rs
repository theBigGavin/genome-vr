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
    let mut registry = ToolRegistry::new();
    assert_eq!(registry.load_from(&mut provider).await?, 3);
    let registry = Arc::new(registry);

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
