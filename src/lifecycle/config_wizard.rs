//! 交互式模型配置向导；只生成本地扩展，不改变固定三层配置语义。

use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

use anyhow::{Context, bail};
use chrono::Utc;

use crate::lifecycle::{AppPaths, doctor, set_private_permissions};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSettings {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub max_tokens: u32,
    pub max_steps: usize,
    pub max_tool_calls: usize,
}

impl ModelSettings {
    pub(crate) fn current(paths: &AppPaths) -> Self {
        if let Ok(config) = paths.load_config() {
            return Self {
                base_url: config.base_url,
                model: config.model,
                api_key: config.api_key,
                max_tokens: config.max_tokens,
                max_steps: config.max_steps,
                max_tool_calls: config.max_tool_calls,
            };
        }
        let defaults = fs::read_to_string(paths.base_config())
            .ok()
            .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
        let string = |key: &str, fallback: &str| {
            defaults
                .as_ref()
                .and_then(|document| document.get("model"))
                .and_then(|model| model.get(key))
                .and_then(toml::Value::as_str)
                .unwrap_or(fallback)
                .to_owned()
        };
        let number = |key: &str, fallback: u64| {
            defaults
                .as_ref()
                .and_then(|document| document.get("model"))
                .and_then(|model| model.get(key))
                .and_then(toml::Value::as_integer)
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(fallback)
        };
        Self {
            base_url: string("base_url", "https://api.openai.com/v1"),
            model: string("model", "gpt-4.1"),
            api_key: String::new(),
            max_tokens: number("max_tokens", 4096) as u32,
            max_steps: number("max_steps", 16) as usize,
            max_tool_calls: number("max_tool_calls", 32) as usize,
        }
    }
}

pub async fn run(paths: &AppPaths) -> anyhow::Result<PathBuf> {
    if !io::stdin().is_terminal() {
        bail!("配置向导需要交互终端；自动化环境请使用 config init 和 GENOME_API_KEY");
    }
    let current = ModelSettings::current(paths);
    println!(
        "Genome 模型配置向导\n  1. 使用当前或 Release 默认值\n  2. OpenAI\n  3. 自定义 OpenAI 兼容服务"
    );
    let choice = prompt("请选择 [1]：")?;
    let mut settings = match choice.trim() {
        "" | "1" => current,
        "2" => ModelSettings {
            base_url: "https://api.openai.com/v1".to_owned(),
            model: "gpt-4.1".to_owned(),
            ..current
        },
        "3" => current,
        _ => bail!("无效选择：{choice}"),
    };

    settings.base_url = prompt_default("模型服务地址", &settings.base_url)?;
    let url = reqwest::Url::parse(&settings.base_url).context("模型服务地址不是有效 URL")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("模型服务地址必须是有效的 http:// 或 https:// URL");
    }
    settings.model = prompt_default("模型名称", &settings.model)?;
    if settings.model.trim().is_empty() {
        bail!("模型名称不能为空");
    }
    let key_hint = if settings.api_key.is_empty() {
        "API Key（无回显）"
    } else {
        "API Key（无回显，留空保留现有）"
    };
    let api_key = prompt_secret(key_hint)?;
    if !api_key.is_empty() {
        settings.api_key = api_key;
    }
    if settings.api_key.trim().is_empty() {
        bail!("API Key 不能为空");
    }
    settings.max_tokens = prompt_number("最大输出 tokens", settings.max_tokens as u64)? as u32;
    settings.max_steps = prompt_number("单轮最大模型步数", settings.max_steps as u64)? as usize;
    settings.max_tool_calls =
        prompt_number("单轮最大工具调用数", settings.max_tool_calls as u64)? as usize;

    println!(
        "\n配置摘要：\n  地址：{}\n  模型：{}\n  API Key：已配置（不回显）\n  max_tokens：{}\n  max_steps：{}\n  max_tool_calls：{}\n  保存到：{}",
        settings.base_url,
        settings.model,
        settings.max_tokens,
        settings.max_steps,
        settings.max_tool_calls,
        paths.local_config().display()
    );
    if !confirm("确认保存配置", true)? {
        bail!("已取消，未修改配置");
    }
    let local = write_model_settings(paths, &settings)?;
    println!("配置已保存：{}", local.display());

    if confirm("现在检查模型服务连通性", false)? {
        let report = doctor::run(
            paths,
            doctor::DoctorOptions {
                check_model: true,
                ..doctor::DoctorOptions::default()
            },
        )
        .await?;
        doctor::print_report(&report, false)?;
        if !report.healthy {
            bail!("配置已保存，但模型服务检查失败；可用 config edit 修正");
        }
    }
    Ok(local)
}

pub fn write_model_settings(paths: &AppPaths, settings: &ModelSettings) -> anyhow::Result<PathBuf> {
    paths.ensure_directories()?;
    let local = paths.local_config();
    if local.is_file() {
        let backup = paths.backups_dir().join(format!(
            "config-extends-{}.toml",
            Utc::now().format("%Y%m%dT%H%M%S%9fZ")
        ));
        fs::copy(&local, &backup).with_context(|| format!("无法备份配置：{}", backup.display()))?;
    }
    let mut model = toml::map::Map::new();
    model.insert(
        "base_url".to_owned(),
        toml::Value::String(settings.base_url.clone()),
    );
    model.insert(
        "model".to_owned(),
        toml::Value::String(settings.model.clone()),
    );
    model.insert(
        "api_key".to_owned(),
        toml::Value::String(settings.api_key.clone()),
    );
    model.insert(
        "max_tokens".to_owned(),
        toml::Value::Integer(settings.max_tokens.into()),
    );
    model.insert(
        "max_steps".to_owned(),
        toml::Value::Integer(settings.max_steps as i64),
    );
    model.insert(
        "max_tool_calls".to_owned(),
        toml::Value::Integer(settings.max_tool_calls as i64),
    );
    let mut document = toml::map::Map::new();
    document.insert("model".to_owned(), toml::Value::Table(model));
    let text = toml::to_string_pretty(&document).context("无法生成模型配置")?;
    let temporary = local.with_extension("toml.tmp");
    fs::write(&temporary, text)
        .with_context(|| format!("无法写入配置：{}", temporary.display()))?;
    set_private_permissions(&temporary)?;
    fs::rename(&temporary, &local).with_context(|| format!("无法保存配置：{}", local.display()))?;
    Ok(local)
}

pub fn config_summary(paths: &AppPaths) -> anyhow::Result<String> {
    let config = paths.load_config()?;
    let mut output = format!(
        "配置目录：{}\n本地扩展：{}\n模型地址：{}\n模型名称：{}\nAPI Key：已配置（隐藏）\nmax_tokens：{}\nmax_steps：{}\nmax_tool_calls：{}\n内置工具：{}\nSkill 路径：{:?}\nLane 类型：{:?}\nMCP Server：{:?}",
        paths.root().display(),
        paths.local_config().display(),
        config.base_url,
        config.model,
        config.max_tokens,
        config.max_steps,
        config.max_tool_calls,
        config.tools.builtin.join(", "),
        config.skills.paths,
        config.lanes.keys().collect::<Vec<_>>(),
        config
            .mcp
            .servers
            .iter()
            .map(|server| &server.name)
            .collect::<Vec<_>>(),
    );
    output.push_str("\n配置顺序：config.base.toml → config.advance.toml → config.extends.toml");
    Ok(output)
}

fn prompt(label: &str) -> anyhow::Result<String> {
    print!("{label}");
    io::stdout().flush().context("无法显示配置提示")?;
    let mut value = String::new();
    io::stdin()
        .read_line(&mut value)
        .context("无法读取配置输入")?;
    Ok(value.trim().to_owned())
}

fn prompt_default(label: &str, default: &str) -> anyhow::Result<String> {
    let value = prompt(&format!("{label} [{default}]："))?;
    if value.is_empty() {
        Ok(default.to_owned())
    } else {
        Ok(value)
    }
}

fn prompt_number(label: &str, default: u64) -> anyhow::Result<u64> {
    let value = prompt(&format!("{label} [{default}]："))?;
    if value.is_empty() {
        return Ok(default);
    }
    let parsed = value.parse::<u64>().context("请输入非负整数")?;
    if parsed == 0 {
        bail!("{label}必须大于 0");
    }
    Ok(parsed)
}

fn prompt_secret(label: &str) -> anyhow::Result<String> {
    Ok(rpassword::prompt_password(format!("{label}："))
        .context("无法隐藏读取 API Key")?
        .trim()
        .to_owned())
}

fn confirm(label: &str, default: bool) -> anyhow::Result<bool> {
    let hint = if default { "Y/n" } else { "y/N" };
    let value = prompt(&format!("{label} [{hint}]："))?.to_ascii_lowercase();
    match value.as_str() {
        "" => Ok(default),
        "y" | "yes" | "是" => Ok(true),
        "n" | "no" | "否" => Ok(false),
        _ => bail!("请输入 y 或 n"),
    }
}
