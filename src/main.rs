use std::{ fs, io::{ self, Write }, path::Path, time::Duration };
use tracing::{ debug, error, info };
use anyhow::{ bail, Context };
use serde::{ Deserialize, Serialize };

// 配置
#[derive(Deserialize)]
struct Config {
    base_url: String,
    api_key: String,
    model: String,
}

impl Config {
    fn load(path: &str) -> anyhow::Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("无法读取配置文件：{path}"))?;

        let config = toml::from_str(&text).with_context(|| format!("无法解析配置文件：{path}"))?;

        Ok(config)
    }
}

// 请求和响应相关的结构体
#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<Message>,
    tools: Vec<ToolDefinition>,
}

#[derive(Serialize)]
struct ToolDefinition {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: FunctionDefinition,
}

#[derive(Serialize)]
struct FunctionDefinition {
    name: &'static str,
    description: &'static str,
    parameters: serde_json::Value,
}

#[derive(Clone, Serialize)]
struct Message {
    role: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCall>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>, // 必须等于模型之前返回的调用 ID
}

impl Message {
    fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    fn tool_result(tool_call_id: String, content: String) -> Self {
        Self {
            role: "tool".to_owned(),
            content: Some(content),
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: AssistantMessage,
}

#[derive(Deserialize)]
struct AssistantMessage {
    content: Option<String>,
    tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ToolCall {
    id: String,
    function: FunctionCall,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FunctionCall {
    name: String,
    arguments: String,
}

// 安全的 read_file
#[derive(Deserialize)]
struct ReadFileArgs {
    path: String,
}

fn execute_read_file(arguments: &str) -> anyhow::Result<String> {
    let root = std::env::current_dir().context("无法获取当前目录")?;

    execute_read_file_at(&root, arguments)
}

fn execute_read_file_at(root: &Path, arguments: &str) -> anyhow::Result<String> {
    let args: ReadFileArgs = serde_json
        ::from_str(arguments)
        .context("read_file 的参数不是有效 JSON")?;

    // 给文件安全路径增加日志
    debug!(
        requested_path = %args.path,
        "read_file 参数解析成功"
    );

    let root = root.canonicalize().context("无法解析工具根目录")?;

    debug!(
        root = %root.display(),
        "read_file 根目录解析完成"
    );

    let path = root
        .join(&args.path)
        .canonicalize()
        .with_context(|| format!("无法找到文件：{}", args.path))?;

    if !path.starts_with(&root) {
        bail!("禁止读取当前项目目录之外的文件");
    }

    if !path.is_file() {
        bail!("目标不是普通文件：{}", path.display());
    }

    const MAX_FILE_BYTES: u64 = 64 * 1024;

    let size = fs::metadata(&path).context("无法读取文件元数据")?.len();

    if size > MAX_FILE_BYTES {
        bail!("文件超过 64 KiB 限制，拒绝一次性读取");
    }

    debug!(
        canonical_path = %path.display(),
        size_bytes = size,
        "read_file 安全检查通过，开始读取文件"
    );

    fs::read_to_string(&path).with_context(|| format!("无法以 UTF-8 读取文件：{}", path.display()))
}

fn execute_tool(call: &ToolCall) -> String {
    let result = match call.function.name.as_str() {
        "read_file" => { execute_read_file(&call.function.arguments) }
        other => {
            // 即使模型生成了未注册的工具名称，也不能执行任何操作。
            Err(anyhow::anyhow!("未知工具：{other}"))
        }
    };

    match result {
        Ok(content) => content,
        Err(error) => {
            let message = format!("工具执行失败：{error:#}");

            debug!(
                call_id = %call.id,
                tool = %call.function.name,
                error = %format!("{error:#}"),
                "工具执行失败，错误将作为 tool 消息返回给模型"
            );

            // 工具失败不一定意味着整个智能体失败。
            // 把错误交给模型，它可能修正参数、选择其他方案，
            // 或者向用户说明无法完成任务。
            message
        }
    }
}

// read_file 工具
fn tool_definitions() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        tool_type: "function",
        function: FunctionDefinition {
            name: "read_file",
            description: "读取当前项目目录中的一个 UTF-8 文本文件",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "相对于当前项目目录的文件路径"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
    }]
}

// 抽象 ModelProvider
trait ModelProvider {
    async fn complete(&mut self, messages: &[Message]) -> anyhow::Result<AssistantMessage>;
}

struct HttpProvider {
    client: reqwest::Client,
    config: Config,
}

impl ModelProvider for HttpProvider {
    async fn complete(&mut self, messages: &[Message]) -> anyhow::Result<AssistantMessage> {
        debug!(message_count = messages.len(), "开始向模型服务发送请求");

        let reply = chat(
            &self.client,
            &self.config.base_url,
            &self.config.api_key,
            &self.config.model,
            messages
        ).await?;

        let tool_call_count = reply.tool_calls.as_ref().map_or(0, Vec::len);

        debug!(has_text = reply.content.is_some(), tool_call_count, "模型响应解析完成");

        Ok(reply)
    }
}

// 主函数
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber
        ::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_target(false)
        .with_writer(io::stderr)
        .init();

    let config = Config::load("config.toml")?;

    let client = reqwest::Client::builder().timeout(Duration::from_secs(60)).build()?;

    let mut provider = HttpProvider { client, config };

    let mut messages = vec![
        Message::text("system", "你是一个简洁、准确的助手。需要读取文件时，使用 read_file 工具。")
    ];

    let stdin = io::stdin();
    let mut input = String::new();

    loop {
        print!("你> ");
        io::stdout().flush()?;

        input.clear();
        if stdin.read_line(&mut input)? == 0 {
            break;
        }

        let text = input.trim();
        if text.is_empty() {
            continue;
        }
        if matches!(text, "/exit" | "/quit") {
            break;
        }

        // 记录本轮开始前的位置，失败时可以回滚不完整的历史。
        let checkpoint = messages.len();

        messages.push(Message::text("user", text));

        match run_agent(&mut provider, &mut messages).await {
            Ok(answer) => println!("助手> {answer}\n"),
            Err(error) => {
                // 一次任务可能包含多条 assistant/tool 消息。
                // 如果中途失败，仅 pop() 无法保证清理干净，
                // 因此回滚到本轮开始前的位置。
                messages.truncate(checkpoint);

                error!(
                    error = %format!("{error:#}"),
                    "本轮智能体执行失败，消息历史已回滚"
                );
            }
        }
    }

    Ok(())
}

// 这里使用泛型 P: ModelProvider，
// 先不引入 Box<dyn ModelProvider>，
// 可以避免动态分发和异步 trait 对象带来的额外复杂度。
async fn run_agent<P: ModelProvider>(
    provider: &mut P,
    messages: &mut Vec<Message>
) -> anyhow::Result<String> {
    // 防止模型反复请求工具，导致任务永远无法结束。
    const MAX_STEPS: usize = 8;

    for step in 1..=MAX_STEPS {
        debug!(step, max_steps = MAX_STEPS, history_len = messages.len(), "开始一轮模型推理");

        let reply = provider.complete(messages).await?;

        if let Some(calls) = reply.tool_calls.filter(|calls| !calls.is_empty()) {
            debug!(tool_call_count = calls.len(), "模型请求执行工具");

            // OpenAI 兼容协议要求：
            // 工具结果之前，必须先保存 assistant 发出的 tool_calls。
            // 否则仅发送一条孤立的 tool 消息，无法完整表达调用关系。
            // 保存“助手请求调用工具”这条消息。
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

                let output = execute_tool(&call);
                // 不打印 output 的具体内容，避免泄露文件内容。
                // 长度足以帮助我们发现工具是否返回了空内容或超大结果。
                debug!(
                    call_id = %call.id,
                    output_bytes = output.len(),
                    "工具执行结束，准备写回结果"
                );

                // tool_call_id 必须与模型给出的调用 ID 完全一致。
                // 模型服务依靠它匹配“工具请求”和“工具结果”。
                messages.push(Message::tool_result(call.id, output));
            }

            debug!("工具结果已写入历史，重新请求模型");

            // 工具结果不是最终答案。
            // 再次请求模型，让它根据真实结果继续推理或给出回答。
            continue;
        }

        if let Some(answer) = reply.content {
            if !answer.trim().is_empty() {
                // 只有成功得到最终回答后，才把它写入对话历史。
                messages.push(Message::text("assistant", answer.clone()));

                info!(step, answer_bytes = answer.len(), "智能体执行完成");

                return Ok(answer);
            }
        }

        // 既没有工具调用，也没有有效文本，无法继续推进状态机。
        bail!("模型返回了无法处理的消息");
    }

    bail!("智能体达到最大执行步数：{MAX_STEPS}")
}

async fn chat(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[Message]
) -> anyhow::Result<AssistantMessage> {
    let request = ChatRequest {
        model,
        messages: messages.to_vec(),
        tools: tool_definitions(),
    };

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));

    let response = client
        .post(url)
        .bearer_auth(api_key)
        .json(&request)
        .send().await
        .context("无法连接模型服务")?
        .error_for_status()
        .context("模型服务返回了 HTTP 错误")?;

    let response: ChatResponse = response.json().await.context("无法解析模型响应")?;

    let reply = response.choices.into_iter().next().context("模型没有返回任何 choice")?.message;

    let has_text = reply.content.as_deref().map_or(false, |text| !text.trim().is_empty());

    let has_tool_calls = reply.tool_calls.as_ref().map_or(false, |calls| !calls.is_empty());

    if !has_text && !has_tool_calls {
        bail!("模型既没有返回文本，也没有请求工具");
    }

    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // 正常文件能够读取，防止安全校验误伤正常功能。
    fn reads_file_inside_root() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(directory.path().join("note.txt"), "hello rust")?;

        let content = execute_read_file_at(directory.path(), r#"{"path":"note.txt"}"#)?;

        assert_eq!(content, "hello rust");
        Ok(())
    }

    #[test]
    // 即使模型生成错误类型，Rust 也不会执行错误操作。
    fn rejects_invalid_arguments() {
        let error = execute_read_file_at(Path::new("."), r#"{"path":123}"#).unwrap_err();

        assert!(format!("{error:#}").contains("参数不是有效 JSON"));
    }

    #[test]
    // ../ 不能读取项目外文件。
    fn rejects_parent_directory_escape() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");

        fs::create_dir(&root)?;
        fs::write(directory.path().join("secret.txt"), "outside content")?;

        let error = execute_read_file_at(&root, r#"{"path":"../secret.txt"}"#).unwrap_err();

        assert!(error.to_string().contains("禁止读取当前项目目录之外"));

        Ok(())
    }

    #[test]
    // 工具不会把超大文件一次性送入内存和模型上下文。
    fn rejects_large_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("large.txt");

        fs::write(&path, vec![b'a'; 64 * 1024 + 1])?;

        let error = execute_read_file_at(directory.path(), r#"{"path":"large.txt"}"#).unwrap_err();

        assert!(error.to_string().contains("超过 64 KiB"));
        Ok(())
    }

    #[test]
    // 工具结果消息符合协议，并保留调用 ID。
    fn tool_result_preserves_call_id() -> anyhow::Result<()> {
        let message = Message::tool_result("call_123".to_owned(), "file content".to_owned());

        let value = serde_json::to_value(message)?;

        assert_eq!(value["role"], "tool");
        assert_eq!(value["tool_call_id"], "call_123");
        assert_eq!(value["content"], "file content");
        assert!(value.get("tool_calls").is_none());

        Ok(())
    }

    // 可控的假模型
    use std::collections::VecDeque;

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
        async fn complete(&mut self, messages: &[Message]) -> anyhow::Result<AssistantMessage> {
            // 保存每次调用时看到的历史，供测试检查。
            self.requests.push(messages.to_vec());

            self.replies.pop_front().context("MockProvider 没有剩余的预设响应")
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
                tool_calls: Some(
                    vec![ToolCall {
                        id: "call_test".to_owned(),
                        function: FunctionCall {
                            name: "read_file".to_owned(),
                            arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                        },
                    }]
                ),
            },
            text_reply("已经读取 Cargo.toml")
        ];

        let mut provider = MockProvider::new(provider_replies);

        let mut messages = vec![Message::text("user", "请读取 Cargo.toml")];

        let answer = run_agent(&mut provider, &mut messages).await?;

        assert_eq!(answer, "已经读取 Cargo.toml");
        assert_eq!(provider.requests.len(), 2);

        // 第一次请求只包含用户问题。
        assert_eq!(provider.requests[0].len(), 1);
        assert_eq!(provider.requests[0][0].role, "user");

        // 第二次请求还必须包含助手工具调用和工具结果。
        assert_eq!(provider.requests[1].len(), 3);
        assert_eq!(provider.requests[1][1].role, "assistant");
        assert_eq!(provider.requests[1][2].role, "tool");

        assert_eq!(provider.requests[1][2].tool_call_id.as_deref(), Some("call_test"));

        let tool_content = provider.requests[1][2].content
            .as_deref()
            .expect("工具消息应该包含文件内容");

        assert!(tool_content.contains("[package]"));

        // 最终回答也已经写入历史。
        assert_eq!(messages.last().unwrap().role, "assistant");
        assert_eq!(messages.last().unwrap().content.as_deref(), Some("已经读取 Cargo.toml"));

        Ok(())
    }
}
