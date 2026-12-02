mod agent;
mod config;
mod context;
mod model;
mod session;
mod tool;

use std::{
    io::{self, Write},
    path::Path,
    time::Duration,
};

use agent::run_agent;
use config::Config;
use model::{HttpProvider, Message};
use tool::{ListDirTool, ReadFileTool, ToolRegistry};
use tracing::{error, info};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_target(false)
        .with_writer(io::stderr)
        .init();

    let config = Config::load("config.toml")?;

    // Config 包含 api_key，因此不打印完整配置。
    info!("配置文件加载完成");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;

    let mut provider = HttpProvider::new(client, config);
    //注册工具
    let mut tools = ToolRegistry::new();
    tools.register(ReadFileTool)?;
    tools.register(ListDirTool)?;

    info!(
        tool_count = tools.len(),
        "模型 Provider 与工具注册表初始化完成"
    );

    info!("HTTP 模型 Provider 初始化完成");

    const SESSION_PATH: &str = "session.jsonl";

    let mut messages = session::load_or_create(
        Path::new(SESSION_PATH),
        "你是一个简洁、准确的助手。\
            需要了解项目时，优先使用可用工具获取真实信息，不要猜测文件内容。\
            工具尚未返回结果时，不要声称已经读取或查看。\
            如果工具执行失败，说明原因并选择合理的替代方案。",
    )?;

    info!(
        session_path = SESSION_PATH,
        restored_messages = messages.len(),
        "会话历史加载完成"
    );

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

        // 如果一轮任务在中途失败，就恢复到这里，
        // 避免残缺的 assistant/tool 消息污染后续对话。
        let checkpoint = messages.len();
        messages.push(Message::text("user", text));

        match run_agent(&mut provider, &mut messages, &tools).await {
            Ok(answer) => {
                // checkpoint 之后是本轮新增内容：
                // user、可能的 assistant.tool_calls、tool 和最终 assistant。
                let new_messages = &messages[checkpoint..];

                if let Err(error) = session::append(Path::new(SESSION_PATH), new_messages) {
                    // 内存中的回答仍然有效，但磁盘保存失败必须明确提示。
                    error!(
                        error = %format!("{error:#}"),
                        "本轮回答已生成，但会话保存失败"
                    );
                }

                println!("助手> {answer}\n");
            }
            Err(error) => {
                messages.truncate(checkpoint);

                error!(
                    error = %format!("{error:#}"),
                    "本轮智能体执行失败，消息历史已回滚"
                );
            }
        }
    }

    info!("程序退出");
    Ok(())
}
