use std::{ fs, io::{ self, Write }, time::Duration };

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
    content: String,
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

    let mut messages = vec![Message {
        role: "system".to_owned(),
        content: "你是一个简洁、准确的助手。".to_owned(),
    }];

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

        // 1. 先把用户消息加入历史。
        messages.push(Message {
            role: "user".to_owned(),
            content: text.to_owned(),
        });

        // 2. 把完整历史发送给模型。
        match chat(&client, &config.base_url, &config.api_key, &config.model, &messages).await {
            Ok(reply) => {
                if let Some(calls) = reply.tool_calls {
                    println!("模型请求调用工具：");

                    for call in calls {
                        println!("  调用 ID：{}", call.id);
                        println!("  工具名称：{}", call.function.name);
                        println!("  原始参数：{}", call.function.arguments);
                    }

                    println!("当前版本还没有执行工具。\n");

                    // 本轮尚未形成完整的“用户—助手”对话，
                    // 移除刚才加入的用户消息。
                    messages.pop();
                } else if let Some(answer) = reply.content {
                    messages.push(Message {
                        role: "assistant".to_owned(),
                        content: answer.clone(),
                    });

                    println!("助手> {answer}\n");
                }
            }
            Err(error) => {
                // 本次请求失败，移除刚加入的用户消息，
                // 让历史中只保留完整、成功的对话轮次。
                messages.pop();

                eprintln!("请求失败：{error:#}\n");
            }
        }
    }

    Ok(())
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
