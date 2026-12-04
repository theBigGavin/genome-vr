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

fn start_server(port: u16) -> anyhow::Result<ChildGuard> {
    let child = Command::new("python3")
        .arg("tests/fixtures/mcp_http_server.py")
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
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
    let _server = start_server(port)?;
    let mut provider = McpToolProvider::connect(McpServerConfig {
        name: "http_echo".to_owned(),
        transport: McpTransport::Http,
        url: Some(format!("http://127.0.0.1:{port}/mcp")),
        command: String::new(),
        args: Vec::new(),
        enabled: true,
        request_timeout_ms: 2_000,
        max_output_chars: 100,
    })
    .await?;

    let mut registry = ToolRegistry::new();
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
