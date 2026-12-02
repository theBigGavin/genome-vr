use std::{ fs, io::{ self, Write }, path::Path, time::Duration };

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

    let root = root.canonicalize().context("无法解析工具根目录")?;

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

    fs::read_to_string(&path).with_context(|| format!("无法以 UTF-8 读取文件：{}", path.display()))
}

fn execute_tool(call: &ToolCall) -> String {
    let result = match call.function.name.as_str() {
        "read_file" => execute_read_file(&call.function.arguments),
        other => Err(anyhow::anyhow!("未知工具：{other}")),
    };

    match result {
        Ok(content) => content,
        Err(error) => format!("工具执行失败：{error:#}"),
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

// 主函数
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::load("config.toml")?;

    let client = reqwest::Client::builder().timeout(Duration::from_secs(60)).build()?;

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

        match run_agent(&client, &config, &mut messages).await {
            Ok(answer) => println!("助手> {answer}\n"),
            Err(error) => {
                messages.truncate(checkpoint);
                eprintln!("请求失败：{error:#}\n");
            }
        }
    }

    Ok(())
}

async fn run_agent(
    client: &reqwest::Client,
    config: &Config,
    messages: &mut Vec<Message>
) -> anyhow::Result<String> {
    const MAX_STEPS: usize = 8;

    for _ in 0..MAX_STEPS {
        let reply = chat(client, &config.base_url, &config.api_key, &config.model, messages).await?;

        if let Some(calls) = reply.tool_calls.filter(|calls| !calls.is_empty()) {
            // 保存“助手请求调用工具”这条消息。
            messages.push(Message {
                role: "assistant".to_owned(),
                content: reply.content,
                tool_calls: Some(calls.clone()),
                tool_call_id: None,
            });

            for call in calls {
                println!("工具> {}，参数：{}", call.function.name, call.function.arguments);

                let output = execute_tool(&call);

                // 用调用 ID 将结果与工具请求对应起来。
                messages.push(Message::tool_result(call.id, output));
            }

            // 工具结果已加入历史，再次请求模型。
            continue;
        }

        if let Some(answer) = reply.content {
            if !answer.trim().is_empty() {
                messages.push(Message::text("assistant", answer.clone()));
                return Ok(answer);
            }
        }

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
}
