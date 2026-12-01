use std::{
    env,
    io::{self, Write},
    time::Duration,
};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<Message>,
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
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let base_url = env::var("OPENAI_BASE_URL")
        .context("请设置 OPENAI_BASE_URL")?;
    let api_key = env::var("OPENAI_API_KEY")
        .context("请设置 OPENAI_API_KEY")?;
    let model = env::var("OPENAI_MODEL")
        .context("请设置 OPENAI_MODEL")?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;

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

        match chat(
            &client,
            &base_url,
            &api_key,
            &model,
            text,
        )
        .await
        {
            Ok(answer) => println!("助手> {answer}\n"),
            Err(error) => eprintln!("请求失败：{error:#}\n"),
        }
    }

    Ok(())
}

async fn chat(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    user_input: &str,
) -> anyhow::Result<String> {
    let request = ChatRequest {
        model,
        messages: vec![
            Message {
                role: "system".to_owned(),
                content: "你是一个简洁、准确的助手。".to_owned(),
            },
            Message {
                role: "user".to_owned(),
                content: user_input.to_owned(),
            },
        ],
    };

    let url = format!(
        "{}/chat/completions",
        base_url.trim_end_matches('/')
    );

    let response = client
        .post(url)
        .bearer_auth(api_key)
        .json(&request)
        .send()
        .await
        .context("无法连接模型服务")?
        .error_for_status()
        .context("模型服务返回了 HTTP 错误")?;

    let response: ChatResponse = response
        .json()
        .await
        .context("无法解析模型响应")?;

    let answer = response
        .choices
        .into_iter()
        .next()
        .and_then(|choice| choice.message.content)
        .unwrap_or_default();

    if answer.trim().is_empty() {
        bail!("模型没有返回文本内容");
    }

    Ok(answer)
}