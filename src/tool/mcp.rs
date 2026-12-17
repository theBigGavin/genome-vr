use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail};
use rmcp::{
    ClientHandler,
    model::{CallToolRequestParams, CallToolResult, RawContent as ContentBlock},
    service::{MaybeSendFuture, NotificationContext, RoleClient, RunningService, ServiceExt},
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::Value;
use tokio::{process::Command, runtime::Runtime, sync::mpsc};

use crate::{
    config::{McpApprovalPolicy, McpServerConfig, McpTransport},
    tool::{LoadedTool, Tool, ToolContext, ToolProvider},
};

pub trait McpApprover: Send + Sync {
    fn approve(&self, server: &str, tool: &str, arguments: &str) -> bool;
}

struct AllowAllMcpApprover;
impl McpApprover for AllowAllMcpApprover {
    fn approve(&self, _server: &str, _tool: &str, _arguments: &str) -> bool {
        true
    }
}

type ClientService = RunningService<RoleClient, ReloadNotifier>;

#[derive(Clone)]
struct ReloadNotifier {
    sender: mpsc::UnboundedSender<()>,
}

impl ClientHandler for ReloadNotifier {
    fn on_tool_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        let _ = self.sender.send(());
        std::future::ready(())
    }
}

struct McpClient {
    runtime: &'static Runtime,
    service: Arc<ClientService>,
}

/// 一个 stdio 或 Streamable HTTP MCP Server 及其工具快照。
pub struct McpToolProvider {
    id: String,
    client: Arc<McpClient>,
    tools: Vec<rmcp::model::Tool>,
    timeout: Duration,
    max_output_chars: usize,
    approval: McpApprovalPolicy,
    approver: Arc<dyn McpApprover>,
    allowlist: Vec<String>,
    reload_receiver: Option<mpsc::UnboundedReceiver<()>>,
}

impl McpToolProvider {
    pub async fn connect(config: McpServerConfig) -> anyhow::Result<Self> {
        Self::connect_with_approver(config, Arc::new(AllowAllMcpApprover)).await
    }

    pub async fn connect_with_approver(
        config: McpServerConfig,
        approver: Arc<dyn McpApprover>,
    ) -> anyhow::Result<Self> {
        if config.name.trim().is_empty() {
            bail!("MCP Server 的 name 不能为空");
        }
        match config.transport {
            McpTransport::Stdio if config.command.trim().is_empty() => {
                bail!("stdio MCP Server 的 command 不能为空");
            }
            McpTransport::Http
                if config
                    .url
                    .as_deref()
                    .is_none_or(|url| url.trim().is_empty()) =>
            {
                bail!("HTTP MCP Server 的 url 不能为空");
            }
            _ => {}
        }
        if config.transport == McpTransport::Http
            && config
                .bearer_token
                .as_deref()
                .is_some_and(|token| token.trim().is_empty())
        {
            bail!("HTTP bearer_token 不能为空；不需要认证时请移除此项");
        }
        if config.request_timeout_ms == 0 {
            bail!("MCP request_timeout_ms 必须大于 0");
        }
        if config.max_output_chars == 0 {
            bail!("MCP max_output_chars 必须大于 0");
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("无法创建 MCP Runtime")?;
        // MCP 会话是应用级长期组件，不能在异步上下文中直接销毁其 Runtime。
        let runtime = Box::leak(Box::new(runtime));
        let timeout = Duration::from_millis(config.request_timeout_ms);
        let startup_timeout = timeout.max(Duration::from_secs(2));
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let command_name = config.command.clone();
        let args = config.args.clone();
        let transport = config.transport;
        let url = config.url.clone();
        let bearer_token = config.bearer_token.clone();
        let (reload_sender, reload_receiver) = mpsc::unbounded_channel();

        runtime.spawn(async move {
            let result = async {
                let service = match transport {
                    McpTransport::Stdio => {
                        let mut command = Command::new(command_name);
                        command
                            .args(args)
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::null());
                        let transport = TokioChildProcess::new(command)
                            .context("无法启动 MCP Server 子进程")?;
                        ReloadNotifier {
                            sender: reload_sender,
                        }
                        .serve(transport)
                        .await
                        .context("MCP 初始化握手失败")?
                    }
                    McpTransport::Http => {
                        let url = url.expect("HTTP transport 已校验 url");
                        let parsed_url =
                            reqwest_mcp::Url::parse(&url).context("MCP HTTP url 无法解析")?;
                        let transport_config = StreamableHttpClientTransportConfig::with_uri(url);
                        let transport_config = match bearer_token {
                            Some(token) => transport_config.auth_header(token),
                            None => transport_config,
                        };
                        let is_loopback = parsed_url.host_str().is_some_and(|host| {
                            host.eq_ignore_ascii_case("localhost")
                                || host
                                    .parse::<std::net::IpAddr>()
                                    .is_ok_and(|address| address.is_loopback())
                        });
                        let mut http = reqwest_mcp::Client::builder().pool_max_idle_per_host(0);
                        if is_loopback {
                            // rmcp 默认客户端会初始化 macOS 系统代理；本机 MCP 不应经过该路径。
                            http = http.no_proxy();
                        }
                        let http = http.build().context("无法创建 MCP HTTP 客户端")?;
                        let transport =
                            StreamableHttpClientTransport::with_client(http, transport_config);
                        ReloadNotifier {
                            sender: reload_sender,
                        }
                        .serve(transport)
                        .await
                        .context("MCP HTTP 初始化握手失败")?
                    }
                };
                let tools = service
                    .list_all_tools()
                    .await
                    .context("MCP tools/list 失败")?;
                anyhow::Ok((service, tools))
            }
            .await;
            let _ = sender.send(result);
        });

        let (service, tools) = tokio::time::timeout(startup_timeout, receiver)
            .await
            .map_err(|_| anyhow::anyhow!("MCP 初始化超过时间限制 {:?}", startup_timeout))?
            .context("MCP 初始化任务已退出")??;
        let id = format!("mcp:{}", config.name);
        Ok(Self {
            id,
            client: Arc::new(McpClient {
                runtime,
                service: Arc::new(service),
            }),
            tools,
            timeout,
            max_output_chars: config.max_output_chars,
            approval: config.approval,
            approver,
            allowlist: config.tools,
            reload_receiver: Some(reload_receiver),
        })
    }

    pub fn spawn_reload_listener(
        &mut self,
        registry: Arc<crate::tool::ToolRegistry>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let mut receiver = self.reload_receiver.take()?;
        let mut provider = Self {
            id: self.id.clone(),
            client: Arc::clone(&self.client),
            tools: self.tools.clone(),
            timeout: self.timeout,
            max_output_chars: self.max_output_chars,
            approval: self.approval,
            approver: Arc::clone(&self.approver),
            allowlist: self.allowlist.clone(),
            reload_receiver: None,
        };
        Some(tokio::spawn(async move {
            while receiver.recv().await.is_some() {
                if let Err(error) = async {
                    provider.tools = provider
                        .client
                        .service
                        .list_all_tools()
                        .await
                        .context("MCP tools/list 热重载失败")?;
                    registry.reload_from(&mut provider).await
                }
                .await
                {
                    tracing::warn!(provider = provider.id, error = %format!("{error:#}"), "MCP 工具热重载失败，保留旧工具表");
                }
            }
        }))
    }
}

impl ToolProvider for McpToolProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn discover(&mut self) -> anyhow::Result<Vec<LoadedTool>> {
        let server_name = self.id.trim_start_matches("mcp:").to_owned();
        Ok(self
            .tools
            .iter()
            .filter(|tool| {
                self.allowlist.is_empty()
                    || self
                        .allowlist
                        .iter()
                        .any(|allowed| allowed == &tool.name.to_string())
            })
            .map(|tool| {
                LoadedTool::from_arc(Arc::new(McpTool {
                    name: format!("mcp__{server_name}__{}", tool.name),
                    remote_name: tool.name.to_string(),
                    description: tool
                        .description
                        .clone()
                        .map(|description| description.into_owned())
                        .unwrap_or_else(|| "MCP 工具".to_owned()),
                    parameters: tool.schema_as_json_value(),
                    client: Arc::clone(&self.client),
                    timeout: self.timeout,
                    max_output_chars: self.max_output_chars,
                    approval: self.approval,
                    approver: Arc::clone(&self.approver),
                    server_name: server_name.clone(),
                }))
            })
            .collect())
    }
}

struct McpTool {
    name: String,
    remote_name: String,
    description: String,
    parameters: Value,
    client: Arc<McpClient>,
    timeout: Duration,
    max_output_chars: usize,
    approval: McpApprovalPolicy,
    approver: Arc<dyn McpApprover>,
    server_name: String,
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        self.execute_with_context(arguments, &ToolContext::default())
    }

    fn execute_with_context(
        &self,
        arguments: &str,
        context: &ToolContext,
    ) -> anyhow::Result<String> {
        let cancellation = context.cancellation_token();
        if cancellation.is_cancelled() {
            bail!("MCP 工具 {} 已取消", self.remote_name);
        }
        match self.approval {
            McpApprovalPolicy::Allow => {}
            McpApprovalPolicy::Deny => {
                bail!("MCP 工具 {} 已被 approval=deny 策略禁止", self.remote_name);
            }
            McpApprovalPolicy::Ask
                if !self
                    .approver
                    .approve(&self.server_name, &self.remote_name, arguments) =>
            {
                bail!("用户拒绝执行 MCP 工具 {}", self.remote_name);
            }
            McpApprovalPolicy::Ask => {}
        }
        if cancellation.is_cancelled() {
            bail!("MCP 工具 {} 在审批后已取消", self.remote_name);
        }
        let arguments: Value = serde_json::from_str(arguments).context("MCP 参数不是有效 JSON")?;
        let Value::Object(arguments) = arguments else {
            bail!("MCP 参数必须是 JSON object");
        };
        let params = CallToolRequestParams::new(self.remote_name.clone()).with_arguments(arguments);
        let result = self.client.runtime.block_on(async {
            tokio::select! {
                result = tokio::time::timeout(self.timeout, self.client.service.call_tool(params)) => {
                    result
                        .map_err(|_| anyhow::anyhow!("MCP 工具 {} 调用超时", self.remote_name))?
                        .map_err(|error| anyhow::anyhow!("MCP 工具 {} 调用失败：{error}", self.remote_name))
                }
                _ = cancellation.cancelled() => {
                    Err(anyhow::anyhow!("MCP 工具 {} 已取消", self.remote_name))
                }
            }
        });
        let result = result?;
        let (content, succeeded) = normalize_result(result, self.max_output_chars);
        if succeeded {
            Ok(content)
        } else {
            bail!(content)
        }
    }
}

fn normalize_result(result: CallToolResult, max_chars: usize) -> (String, bool) {
    let succeeded = !result.is_error.unwrap_or(false);
    let mut parts = Vec::new();
    for block in result.content {
        let text = match block.raw {
            ContentBlock::Text(text) => text.text,
            ContentBlock::Image(image) => format!("[图片 {}]", image.mime_type),
            ContentBlock::Audio(audio) => format!("[音频 {}]", audio.mime_type),
            ContentBlock::Resource(resource) => match resource.resource {
                rmcp::model::ResourceContents::TextResourceContents { text, .. } => text,
                _ => "[嵌入资源]".to_owned(),
            },
            ContentBlock::ResourceLink(resource) => format!("[资源链接] {}", resource.uri),
        };
        parts.push(text);
    }
    if let Some(structured) = result.structured_content {
        parts.push(structured.to_string());
    }
    let mut output = parts.join("\n");
    if output.chars().count() > max_chars {
        output = format!(
            "{}…",
            output
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        );
    }
    (output, succeeded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_normalized_and_truncated() {
        let result = CallToolResult::success(vec![
            rmcp::model::Content::text("abcdef"),
            rmcp::model::Content::text("第二段"),
        ]);
        let (output, succeeded) = normalize_result(result, 5);
        assert!(succeeded);
        assert_eq!(output, "abcd…");
    }

    #[test]
    fn error_result_is_marked_as_failed() {
        let result = CallToolResult::error(vec![rmcp::model::Content::text("失败")]);
        let (_, succeeded) = normalize_result(result, 100);
        assert!(!succeeded);
    }
}
