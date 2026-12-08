use std::{
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use genome_vr::{
    config::{McpServerConfig, McpTransport},
    model::{FunctionCall, ToolCall},
    tool::{McpToolProvider, ToolContext, ToolRegistry},
};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(port: u16, token: Option<&str>) -> anyhow::Result<ChildGuard> {
    let mut command = Command::new("python3");
    command
        .arg("tests/fixtures/mcp_http_server.py")
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(token) = token {
        command.arg("--token").arg(token);
    }
    let child = command.spawn()?;
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Ok(ChildGuard(child));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    anyhow::bail!("HTTP 测试 Server 启动超时")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streamable_http_discovers_and_calls_tools() -> anyhow::Result<()> {
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let _server = start_server(port, None)?;
    let mut provider = McpToolProvider::connect(McpServerConfig {
        name: "http_echo".to_owned(),
        transport: McpTransport::Http,
        url: Some(format!("http://127.0.0.1:{port}/mcp")),
        bearer_token: None,
        approval: genome_vr::config::McpApprovalPolicy::Allow,
        tools: Vec::new(),
        command: String::new(),
        args: Vec::new(),
        enabled: true,
        request_timeout_ms: 10_000,
        max_output_chars: 100,
    })
    .await?;

    let registry = ToolRegistry::new();
    assert_eq!(registry.load_from(&mut provider).await?, 1);
    let registry = Arc::new(registry);
    let output = tokio::task::spawn_blocking(move || {
        registry.execute_detailed(
            &ToolCall {
                id: "http_echo_1".to_owned(),
                function: FunctionCall {
                    name: "mcp__http_echo__echo".to_owned(),
                    arguments: r#"{"text":"hello http"}"#.to_owned(),
                },
            },
            &ToolContext::default(),
        )
    })
    .await?;
    assert!(output.succeeded);
    assert_eq!(output.content, "hello http");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_token_is_required_and_accepted() -> anyhow::Result<()> {
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let _server = start_server(port, Some("secret-token"))?;
    let config = |bearer_token: Option<String>| McpServerConfig {
        name: "secure_echo".to_owned(),
        transport: McpTransport::Http,
        url: Some(format!("http://127.0.0.1:{port}/mcp")),
        bearer_token,
        approval: genome_vr::config::McpApprovalPolicy::Allow,
        tools: Vec::new(),
        command: String::new(),
        args: Vec::new(),
        enabled: true,
        request_timeout_ms: 10_000,
        max_output_chars: 100,
    };

    assert!(McpToolProvider::connect(config(None)).await.is_err());
    assert!(
        McpToolProvider::connect(config(Some("wrong-token".to_owned())))
            .await
            .is_err()
    );
    assert!(
        McpToolProvider::connect(config(Some(" ".to_owned())))
            .await
            .is_err()
    );

    let mut provider = McpToolProvider::connect(config(Some("secret-token".to_owned()))).await?;
    let registry = ToolRegistry::new();
    assert_eq!(registry.load_from(&mut provider).await?, 1);
    let registry = Arc::new(registry);
    let output = tokio::task::spawn_blocking(move || {
        registry.execute_detailed(
            &ToolCall {
                id: "secure_echo_1".to_owned(),
                function: FunctionCall {
                    name: "mcp__secure_echo__echo".to_owned(),
                    arguments: r#"{"text":"authorized"}"#.to_owned(),
                },
            },
            &ToolContext::default(),
        )
    })
    .await?;
    assert!(output.succeeded);
    assert_eq!(output.content, "authorized");
    Ok(())
}
