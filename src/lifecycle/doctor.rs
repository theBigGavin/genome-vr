use std::{fs, process::Command, time::Duration};

use serde::Serialize;

use crate::{
    lifecycle::{AppPaths, DaemonRequest, daemon_request},
    work::WorkStore,
};

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct DoctorOptions {
    pub fix: bool,
    pub json: bool,
    pub require_service: bool,
    pub check_model: bool,
    pub offline: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub healthy: bool,
    pub checks: Vec<Check>,
}

impl DoctorReport {
    fn push(&mut self, name: &str, status: CheckStatus, message: impl Into<String>) {
        self.checks.push(Check {
            name: name.to_owned(),
            status,
            message: message.into(),
        });
    }

    fn finish(mut self) -> Self {
        self.healthy = !self
            .checks
            .iter()
            .any(|check| check.status == CheckStatus::Fail);
        self
    }
}

pub async fn run(paths: &AppPaths, options: DoctorOptions) -> anyhow::Result<DoctorReport> {
    let mut report = DoctorReport {
        healthy: false,
        checks: Vec::new(),
    };

    let missing = [
        paths.root().to_path_buf(),
        paths.sessions_dir(),
        paths.agent_dir(),
        paths.log_dir(),
        paths.run_dir(),
    ]
    .into_iter()
    .filter(|path| !path.is_dir())
    .collect::<Vec<_>>();
    if missing.is_empty() {
        report.push(
            "directories",
            CheckStatus::Pass,
            paths.root().display().to_string(),
        );
    } else if options.fix {
        paths.ensure_directories()?;
        report.push("directories", CheckStatus::Pass, "已创建缺失目录");
    } else {
        report.push(
            "directories",
            CheckStatus::Fail,
            format!("缺少目录；可执行 genome-vr doctor --fix：{missing:?}"),
        );
    }

    for (name, path) in [
        ("base_config", paths.base_config()),
        ("advance_config", paths.advance_config()),
        ("local_config", paths.local_config()),
    ] {
        if path.is_file() {
            report.push(name, CheckStatus::Pass, path.display().to_string());
        } else {
            report.push(
                name,
                CheckStatus::Fail,
                format!("缺少 {}；请运行安装器或 config init", path.display()),
            );
        }
    }

    match paths.load_config() {
        Ok(config) => {
            report.push(
                "config",
                CheckStatus::Pass,
                format!("模型 {} · {}", config.model, config.base_url),
            );
            if options.check_model {
                check_model(&config, &mut report).await;
            }
            if config.gateway.enabled && options.offline {
                report.push("gateway", CheckStatus::Warn, "离线模式未执行网关网络检查");
            } else if config.gateway.enabled {
                check_gateway(&config, &mut report).await;
            }
        }
        Err(error) => report.push("config", CheckStatus::Fail, format!("{error:#}")),
    }

    check_private_permissions(paths, options.fix, &mut report);
    check_work_databases(paths, &mut report);

    if Command::new("rg").arg("--version").output().is_ok() {
        report.push("ripgrep", CheckStatus::Pass, "search_text 可用");
    } else {
        report.push(
            "ripgrep",
            CheckStatus::Warn,
            "未找到 rg；仅 search_text 不可用，可安装 ripgrep",
        );
    }

    match daemon_request(paths, DaemonRequest::Health).await {
        Ok(response) if response.ok => {
            if let Some(issue) = service_version_issue(&response) {
                report.push("service", CheckStatus::Fail, issue);
            } else {
                report.push("service", CheckStatus::Pass, response.message);
            }
        }
        Ok(response) => report.push(
            "service",
            if options.require_service {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            response.message,
        ),
        Err(error) => report.push(
            "service",
            if options.require_service {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            format!("服务未运行：{error:#}"),
        ),
    }

    Ok(report.finish())
}

pub(crate) fn service_version_issue(response: &crate::lifecycle::DaemonResponse) -> Option<String> {
    let version = response
        .data
        .get("version")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("未知");
    if version == env!("CARGO_PKG_VERSION") {
        return None;
    }
    Some(format!(
        "{}；服务进程版本与当前二进制不一致（服务 {version}，二进制 {}）。请执行 genome-vr service restart",
        response.message,
        env!("CARGO_PKG_VERSION")
    ))
}

async fn check_gateway(config: &crate::config::Config, report: &mut DoctorReport) {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(config.gateway.request_timeout_ms))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            report.push("gateway", CheckStatus::Fail, error.to_string());
            return;
        }
    };
    let url = format!("http://{}/v1/status", config.gateway.bind);
    let result = client
        .get(&url)
        .bearer_auth(config.gateway.auth_token.as_deref().unwrap_or_default())
        .header("x-genome-protocol", "1")
        .send()
        .await;
    match result {
        Ok(response) if response.status() == reqwest::StatusCode::OK => {
            match response.json::<serde_json::Value>().await {
                Ok(body) if body["version"] == env!("CARGO_PKG_VERSION") => {
                    report.push(
                        "gateway",
                        CheckStatus::Pass,
                        format!("loopback 只读网关健康 · {}", config.gateway.bind),
                    );
                }
                Ok(body) => report.push(
                    "gateway",
                    CheckStatus::Fail,
                    format!("网关版本不匹配：{}", body["version"]),
                ),
                Err(error) => report.push(
                    "gateway",
                    CheckStatus::Fail,
                    format!("网关响应不是有效 JSON：{error}"),
                ),
            }
        }
        Ok(response) => report.push(
            "gateway",
            CheckStatus::Fail,
            format!("只读网关返回 HTTP {}", response.status()),
        ),
        Err(error) => report.push(
            "gateway",
            CheckStatus::Fail,
            format!("无法访问已启用的 loopback 只读网关：{error}"),
        ),
    }
}

async fn check_model(config: &crate::config::Config, report: &mut DoctorReport) {
    let url = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
    let client = match crate::model::model_http_client(
        &config.base_url,
        Duration::from_secs(60),
        &config.proxy,
    ) {
        Ok(client) => client,
        Err(error) => {
            report.push("model", CheckStatus::Fail, error.to_string());
            return;
        }
    };
    let request = serde_json::json!({
        "model": config.model,
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 8,
        "stream": false,
    });
    match client
        .post(&url)
        .bearer_auth(&config.api_key)
        .json(&request)
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status();
            let body = match response.text().await {
                Ok(body) => body,
                Err(error) => {
                    report.push(
                        "model",
                        CheckStatus::Fail,
                        format!("POST {url}\n无法读取响应体：{error}"),
                    );
                    return;
                }
            };
            if status.is_success() {
                let payload = serde_json::from_str::<serde_json::Value>(&body);
                let has_choice = payload
                    .as_ref()
                    .ok()
                    .and_then(|value| value.get("choices"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|choices| !choices.is_empty());
                if has_choice {
                    report.push(
                        "model",
                        CheckStatus::Pass,
                        format!("POST {url}\n实际模型推理请求成功：{}", config.model),
                    );
                    check_model_catalog(config, report).await;
                } else {
                    report.push(
                        "model",
                        CheckStatus::Fail,
                        format!(
                            "POST {url}\nHTTP {status}，但响应缺少 choices，不是有效的 OpenAI 聊天响应\n响应体：{}",
                            sanitize_model_body(&body, &config.api_key)
                        ),
                    );
                }
                return;
            }
            let hint = match status {
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
                    "检查 API Key 是否正确、是否过期，以及账号是否有该模型的访问权限。"
                }
                reqwest::StatusCode::NOT_FOUND => {
                    "检查 base_url 是否包含正确的 /v1，以及服务是否实现 /chat/completions。"
                }
                reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    "模型服务正在限流；检查账号配额、并发限制和可用额度。"
                }
                status if status.is_server_error() => {
                    "模型服务商或网关上游错误；保留响应体用于排查，并检查推理服务和网关日志。"
                }
                _ => "检查模型名称、OpenAI 兼容协议、请求路径和服务端返回的具体错误。",
            };
            report.push(
                "model",
                CheckStatus::Fail,
                format!(
                    "POST {url}\nHTTP {status}\n{hint}\n响应体：{}",
                    sanitize_model_body(&body, &config.api_key)
                ),
            );
        }
        Err(error) => report.push(
            "model",
            CheckStatus::Fail,
            format!("POST {url}\n请求失败：{:#}", anyhow::Error::new(error)),
        ),
    }
}

async fn check_model_catalog(config: &crate::config::Config, report: &mut DoctorReport) {
    let url = format!("{}/models", config.base_url.trim_end_matches('/'));
    let client = match crate::model::model_http_client(
        &config.base_url,
        Duration::from_secs(10),
        &config.proxy,
    ) {
        Ok(client) => client,
        Err(error) => {
            report.push("model_catalog", CheckStatus::Warn, error.to_string());
            return;
        }
    };
    match client.get(&url).bearer_auth(&config.api_key).send().await {
        Ok(response) => {
            let status = response.status();
            let body = match response.text().await {
                Ok(body) => body,
                Err(error) => {
                    report.push(
                        "model_catalog",
                        CheckStatus::Warn,
                        format!("GET {url}\n无法读取模型目录：{error}"),
                    );
                    return;
                }
            };
            if !status.is_success() {
                report.push(
                    "model_catalog",
                    CheckStatus::Warn,
                    format!(
                        "GET {url}\nHTTP {status}；真实推理已通过，模型目录异常不影响本次验收\n响应体：{}",
                        sanitize_model_body(&body, &config.api_key)
                    ),
                );
                return;
            }
            let listed = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|payload| payload.get("data").cloned())
                .and_then(|data| data.as_array().cloned())
                .is_some_and(|models| {
                    models.iter().any(|model| {
                        model.get("id").and_then(serde_json::Value::as_str)
                            == Some(config.model.as_str())
                    })
                });
            if listed {
                report.push(
                    "model_catalog",
                    CheckStatus::Pass,
                    format!("GET {url}\n模型目录包含：{}", config.model),
                );
            } else {
                report.push(
                    "model_catalog",
                    CheckStatus::Warn,
                    format!(
                        "GET {url}\n模型目录未列出 {}，但实际推理已通过；检查目录兼容性、别名或模型映射\n响应体：{}",
                        config.model,
                        sanitize_model_body(&body, &config.api_key)
                    ),
                );
            }
        }
        Err(error) => report.push(
            "model_catalog",
            CheckStatus::Warn,
            format!(
                "GET {url}\n模型目录请求失败：{:#}；真实推理已通过",
                anyhow::Error::new(error)
            ),
        ),
    }
}

fn sanitize_model_body(body: &str, api_key: &str) -> String {
    let redacted = if api_key.is_empty() {
        body.to_owned()
    } else {
        body.replace(api_key, "[REDACTED]")
    };
    const MAX_CHARS: usize = 4_000;
    if redacted.chars().count() > MAX_CHARS {
        format!(
            "{}……<响应体已截断>",
            redacted.chars().take(MAX_CHARS).collect::<String>()
        )
    } else {
        redacted
    }
}

fn check_private_permissions(paths: &AppPaths, fix: bool, report: &mut DoctorReport) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = paths.local_config();
        if !path.is_file() {
            return;
        }
        let mode = match fs::metadata(&path) {
            Ok(metadata) => metadata.permissions().mode() & 0o777,
            Err(error) => {
                report.push("permissions", CheckStatus::Fail, error.to_string());
                return;
            }
        };
        if mode & 0o077 == 0 {
            report.push("permissions", CheckStatus::Pass, "本地配置仅当前用户可读写");
        } else if fix {
            match crate::lifecycle::set_private_permissions(&path) {
                Ok(()) => report.push("permissions", CheckStatus::Pass, "已收紧本地配置权限"),
                Err(error) => report.push("permissions", CheckStatus::Fail, format!("{error:#}")),
            }
        } else {
            report.push(
                "permissions",
                CheckStatus::Fail,
                format!("配置权限为 {mode:o}；建议改为 600"),
            );
        }
    }
}

fn check_work_databases(paths: &AppPaths, report: &mut DoctorReport) {
    let sessions = match fs::read_dir(paths.sessions_dir()) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|value| value == "jsonl"))
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let mut failures = Vec::new();
    for session in sessions {
        let Some(id) = session.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let database = paths.agent_dir().join(id).join("work.db");
        if !database.is_file() {
            continue;
        }
        if let Err(error) = WorkStore::open(&database) {
            failures.push(format!("{}：{error:#}", database.display()));
        }
    }
    if failures.is_empty() {
        report.push("workstore", CheckStatus::Pass, "现有工作数据库可打开");
    } else {
        report.push("workstore", CheckStatus::Fail, failures.join("；"));
    }
}

pub fn print_report(report: &DoctorReport, json: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        for check in &report.checks {
            let symbol = match check.status {
                CheckStatus::Pass => "通过",
                CheckStatus::Warn => "警告",
                CheckStatus::Fail => "失败",
            };
            println!("{symbol:<4} {:<16} {}", check.name, check.message);
        }
        println!(
            "总体：{}",
            if report.healthy {
                "健康"
            } else {
                "需要处理"
            }
        );
    }
    Ok(())
}
