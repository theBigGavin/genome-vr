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
    pub max_context_chars: usize,
    pub compact_tool_results: bool,
    pub model_content_log: bool,
    pub request_timeout_ms: u64,
    pub proxy: crate::config::ProxyConfig,
}

impl ModelSettings {
    pub fn current(paths: &AppPaths) -> Self {
        if let Ok(config) = paths.load_config() {
            return Self {
                base_url: config.base_url,
                model: config.model,
                api_key: config.api_key,
                max_tokens: config.max_tokens,
                max_steps: config.max_steps,
                max_tool_calls: config.max_tool_calls,
                max_context_chars: config.max_context_chars,
                compact_tool_results: config.compact_tool_results,
                model_content_log: config.logging.model_content,
                request_timeout_ms: config.request_timeout_ms,
                proxy: config.proxy,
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
        let boolean = |key: &str, fallback: bool| {
            defaults
                .as_ref()
                .and_then(|document| document.get("model"))
                .and_then(|model| model.get(key))
                .and_then(toml::Value::as_bool)
                .unwrap_or(fallback)
        };
        Self {
            base_url: string("base_url", "https://api.openai.com/v1"),
            model: string("model", "gpt-4.1"),
            api_key: String::new(),
            max_tokens: number("max_tokens", 4096) as u32,
            max_steps: number("max_steps", 16) as usize,
            max_tool_calls: number("max_tool_calls", 32) as usize,
            max_context_chars: number("max_context_chars", 24_000) as usize,
            compact_tool_results: boolean("compact_tool_results", true),
            model_content_log: false,
            request_timeout_ms: number("request_timeout_ms", 180_000),
            proxy: crate::config::ProxyConfig::default(),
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
    settings.max_context_chars = prompt_number(
        "单次请求上下文软字符预算",
        settings.max_context_chars as u64,
    )? as usize;
    settings.compact_tool_results = confirm(
        "超预算时压缩旧工具结果并保留可恢复引用",
        settings.compact_tool_results,
    )?;
    settings.model_content_log = confirm(
        "允许在 DEBUG 日志中记录模型内容（可能包含敏感信息）",
        settings.model_content_log,
    )?;
    settings.request_timeout_ms = prompt_number(
        "单次模型 HTTP 请求超时（毫秒）",
        settings.request_timeout_ms,
    )?;
    let mode = prompt_default(
        "代理模式（system/off/url）",
        proxy_mode_name(settings.proxy.mode),
    )?;
    settings.proxy.mode = match mode.as_str() {
        "system" => crate::config::ProxyMode::System,
        "off" => crate::config::ProxyMode::Off,
        "url" => crate::config::ProxyMode::Url,
        _ => bail!("代理模式只能是 system、off 或 url"),
    };
    if settings.proxy.mode == crate::config::ProxyMode::Url {
        let current = settings
            .proxy
            .url
            .as_deref()
            .unwrap_or("http://127.0.0.1:7890");
        let url = prompt_default("代理地址", current)?;
        let parsed = reqwest::Url::parse(&url).context("代理地址不是有效 URL")?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            bail!("代理地址必须是有效的 http:// 或 https:// URL");
        }
        settings.proxy.url = Some(url);
    }
    let no_proxy = prompt_default(
        "不走代理的 host、域名后缀或 CIDR（逗号分隔，none 表示清空）",
        &settings.proxy.no_proxy.join(","),
    )?;
    settings.proxy.no_proxy = if no_proxy.trim().eq_ignore_ascii_case("none") {
        Vec::new()
    } else {
        no_proxy
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect()
    };

    println!(
        "\n配置摘要：\n  地址：{}\n  模型：{}\n  API Key：已配置（不回显）\n  max_tokens：{}\n  max_steps：{}\n  max_tool_calls：{}\n  请求超时(ms)：{}\n  代理模式：{}\n  no_proxy：{:?}\n  保存到：{}",
        settings.base_url,
        settings.model,
        settings.max_tokens,
        settings.max_steps,
        settings.max_tool_calls,
        settings.request_timeout_ms,
        proxy_mode_name(settings.proxy.mode),
        settings.proxy.no_proxy,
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
    model.insert(
        "max_context_chars".to_owned(),
        toml::Value::Integer(settings.max_context_chars as i64),
    );
    model.insert(
        "compact_tool_results".to_owned(),
        toml::Value::Boolean(settings.compact_tool_results),
    );
    model.insert(
        "request_timeout_ms".to_owned(),
        toml::Value::Integer(settings.request_timeout_ms as i64),
    );
    let mut proxy = toml::map::Map::new();
    proxy.insert(
        "mode".to_owned(),
        toml::Value::String(proxy_mode_name(settings.proxy.mode).to_owned()),
    );
    if let Some(url) = &settings.proxy.url {
        proxy.insert("url".to_owned(), toml::Value::String(url.clone()));
    }
    proxy.insert(
        "no_proxy".to_owned(),
        toml::Value::Array(
            settings
                .proxy
                .no_proxy
                .iter()
                .map(|rule| toml::Value::String(rule.clone()))
                .collect(),
        ),
    );
    let mut document = if local.is_file() {
        let existing: toml::Value =
            toml::from_str(&fs::read_to_string(&local).context("无法读取现有本地配置")?)
                .context("现有本地配置不是有效 TOML")?;
        existing
            .as_table()
            .cloned()
            .context("本地配置根节点不是 TOML 表")?
    } else {
        toml::map::Map::new()
    };
    document.insert("model".to_owned(), toml::Value::Table(model));
    document.insert("proxy".to_owned(), toml::Value::Table(proxy));
    let logging = toml::map::Map::from_iter([(
        "model_content".to_owned(),
        toml::Value::Boolean(settings.model_content_log),
    )]);
    document.insert("logging".to_owned(), toml::Value::Table(logging));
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
        "配置目录：{}\n本地扩展：{}\n模型地址：{}\n模型名称：{}\nAPI Key：已配置（隐藏）\nmax_tokens：{}\nmax_steps：{}\nmax_tool_calls：{}\nmax_context_chars：{}\n请求超时(ms)：{}\n代理模式：{}\n代理地址：{}\nno_proxy：{:?}\n内置工具：{}\nSkill 路径：{:?}\nLane 类型：{:?}\nMCP Server：{:?}",
        paths.root().display(),
        paths.local_config().display(),
        config.base_url,
        config.model,
        config.max_tokens,
        config.max_steps,
        config.max_tool_calls,
        config.max_context_chars,
        config.request_timeout_ms,
        proxy_mode_name(config.proxy.mode),
        proxy_url_for_display(&config.proxy),
        config.proxy.no_proxy,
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
    output.push_str(&format!(
        "\n旧工具结果压缩：{}\n模型内容日志：{}\n垂直切片：{}\n工作区根目录：{}\n工作区扫描超时(ms)：{}",
        config.compact_tool_results,
        config.logging.model_content,
        config.orchestration.vertical_slicing,
        config.workspace.root.display(),
        config.workspace.scan_timeout_ms,
    ));
    output.push_str(&format!(
        "\n只读网关：{}\n网关绑定：{}\n网关认证：{}\n远程任务提交：{}\n远程审批：{}\n产物下载：{} · 上限 {} 字节\n网关速率：{}/s · burst {}\n网关分页上限：{}\n网关超时(ms)：{}\n命令超时(ms)：{}",
        config.gateway.enabled,
        config.gateway.bind,
        if config.gateway.auth_token.is_some() {
            "已配置（隐藏）"
        } else {
            "未配置"
        },
        config.gateway.command_submission,
        config.gateway.remote_approval,
        config.gateway.artifact_download,
        config.gateway.artifact_max_bytes,
        config.gateway.requests_per_second,
        config.gateway.burst,
        config.gateway.max_page_size,
        config.gateway.request_timeout_ms,
        config.gateway.command_timeout_ms,
    ));
    output.push_str(&format!(
        "\n设备凭据：{} 有效 · {} 已吊销（仅显示状态，不显示哈希）",
        config
            .gateway
            .clients
            .values()
            .filter(|client| !client.revoked)
            .count(),
        config
            .gateway
            .clients
            .values()
            .filter(|client| client.revoked)
            .count(),
    ));
    if !config.models.is_empty() {
        output.push_str(&format!(
            "\n模型 profiles：{:?}",
            config.models.keys().collect::<Vec<_>>()
        ));
    }
    for role in crate::model_routing::ModelRole::ALL {
        if let Some(profile) = config.profile_for_role(role) {
            output.push_str(&format!("\n角色 {}：{}", role.as_str(), profile));
        }
    }
    output.push_str("\n配置顺序：config.base.toml → config.advance.toml → config.extends.toml");
    Ok(output)
}

fn proxy_url_for_display(proxy: &crate::config::ProxyConfig) -> String {
    let Some(url) = &proxy.url else {
        return "（未显式配置）".to_owned();
    };
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return "（无效地址）".to_owned();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.to_string()
}

fn proxy_mode_name(mode: crate::config::ProxyMode) -> &'static str {
    match mode {
        crate::config::ProxyMode::System => "system",
        crate::config::ProxyMode::Off => "off",
        crate::config::ProxyMode::Url => "url",
    }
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
