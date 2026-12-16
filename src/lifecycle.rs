//! 安装后的目录、配置初始化与本地服务协议。

pub mod access;
pub mod config_wizard;
pub mod daemon;
pub mod doctor;
pub mod gateway_access;
pub mod report;
pub mod service;
pub mod update;

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

use crate::config::Config;

pub const SERVICE_LABEL: &str = "ai.genome.daemon";
pub const DEFAULT_REPOSITORY: &str = "theBigGavin/genome-vr";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    root: PathBuf,
    config_dir: PathBuf,
    development: bool,
}

impl AppPaths {
    pub fn installed() -> anyhow::Result<Self> {
        let root = env::var_os("GENOME_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join("Library/Application Support/Genome"))
            })
            .context("无法确定 Genome 数据目录，请设置 HOME 或 GENOME_HOME")?;
        Ok(Self {
            config_dir: root.join("config"),
            root,
            development: false,
        })
    }

    pub fn development(root: PathBuf) -> Self {
        Self {
            config_dir: root.clone(),
            root,
            development: true,
        }
    }

    pub fn discover() -> anyhow::Result<Self> {
        if env::var_os("GENOME_HOME").is_some() {
            return Self::installed();
        }
        let current = env::current_dir().context("无法获取当前目录")?;
        if current.join("config.base.toml").is_file()
            && current.join("config.advance.toml").is_file()
        {
            Ok(Self::development(current))
        } else {
            Self::installed()
        }
    }

    pub fn with_root(root: PathBuf) -> Self {
        Self {
            config_dir: root.join("config"),
            root,
            development: false,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_development(&self) -> bool {
        self.development
    }

    pub fn base_config(&self) -> PathBuf {
        self.config_dir.join("config.base.toml")
    }

    pub fn advance_config(&self) -> PathBuf {
        self.config_dir.join("config.advance.toml")
    }

    pub fn local_config(&self) -> PathBuf {
        if self.development {
            self.root.join("config.extends.toml")
        } else {
            self.config_dir.join("config.extends.toml")
        }
    }

    pub fn legacy_local_config(&self) -> PathBuf {
        self.root.join("config.extends.toml")
    }

    /// 将早期根目录配置迁移到统一 config 目录；不保留两个有效配置入口。
    pub fn migrate_legacy_local_config(&self) -> anyhow::Result<()> {
        if self.development {
            return Ok(());
        }
        let current = self.local_config();
        let legacy = self.legacy_local_config();
        if current.exists() || !legacy.is_file() {
            return Ok(());
        }
        fs::create_dir_all(&self.config_dir)?;
        fs::rename(&legacy, &current).with_context(|| {
            format!(
                "无法迁移本地配置：{} → {}",
                legacy.display(),
                current.display()
            )
        })?;
        Ok(())
    }

    pub fn config_layers(&self) -> Vec<PathBuf> {
        let mut layers = vec![self.base_config(), self.advance_config()];
        if self.local_config().is_file() {
            layers.push(self.local_config());
        }
        layers
    }

    pub fn load_config(&self) -> anyhow::Result<Config> {
        self.migrate_legacy_local_config()?;
        Config::load_layers(&self.config_layers())
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn agent_dir(&self) -> PathBuf {
        self.root.join(".agent")
    }

    pub fn log_dir(&self) -> PathBuf {
        if self.development {
            self.agent_dir().join("logs")
        } else {
            self.root.join("logs")
        }
    }

    pub fn run_dir(&self) -> PathBuf {
        if self.development {
            self.agent_dir().join("run")
        } else {
            self.root.join("run")
        }
    }

    pub fn socket_path(&self) -> PathBuf {
        self.run_dir().join("genomed.sock")
    }

    pub fn backups_dir(&self) -> PathBuf {
        if self.development {
            self.agent_dir().join("backups")
        } else {
            self.root.join("backups")
        }
    }

    pub fn ensure_directories(&self) -> anyhow::Result<()> {
        for directory in [
            self.root.clone(),
            self.config_dir.clone(),
            self.sessions_dir(),
            self.agent_dir(),
            self.log_dir(),
            self.run_dir(),
            self.backups_dir(),
        ] {
            fs::create_dir_all(&directory)
                .with_context(|| format!("无法创建目录：{}", directory.display()))?;
        }
        self.migrate_legacy_local_config()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConfigInitOptions {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
}

/// 初始化本地扩展，不覆盖已有密钥文件。
pub fn config_init(paths: &AppPaths, options: ConfigInitOptions) -> anyhow::Result<PathBuf> {
    paths.ensure_directories()?;
    let local = paths.local_config();
    if local.exists() {
        bail!("本地配置已存在：{}；如需修改请编辑该文件", local.display());
    }
    let defaults = fs::read_to_string(paths.base_config())
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
    let default_value = |key: &str| {
        defaults
            .as_ref()
            .and_then(|document| document.get("model"))
            .and_then(|model| model.get(key))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    let base_url = options
        .base_url
        .or_else(|| default_value("base_url"))
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let model = options
        .model
        .or_else(|| default_value("model"))
        .unwrap_or_else(|| "gpt-4.1".to_owned());
    let api_key = match options.api_key.or_else(|| env::var("GENOME_API_KEY").ok()) {
        Some(value) if !value.trim().is_empty() => value,
        _ => prompt_secret("模型 API Key：")?,
    };

    config_wizard::write_model_settings(
        paths,
        &config_wizard::ModelSettings {
            base_url,
            model,
            api_key,
            ..config_wizard::ModelSettings::current(paths)
        },
    )
}

fn prompt_secret(prompt: &str) -> anyhow::Result<String> {
    let value = rpassword::prompt_password(prompt).context("无法隐藏读取 API Key")?;
    let value = value.trim().to_owned();
    if value.is_empty() {
        bail!("API Key 不能为空");
    }
    Ok(value)
}

#[cfg(unix)]
pub fn set_private_permissions(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("无法限制配置文件权限：{}", path.display()))
}

#[cfg(not(unix))]
pub fn set_private_permissions(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum DaemonRequest {
    Health,
    Status,
    Events,
    StreamPrompt {
        text: String,
    },
    Sessions,
    SessionEvents {
        id: String,
        after: Option<u64>,
        limit: usize,
    },
    LanePage {
        cursor: Option<String>,
        limit: usize,
    },
    WorkItemPage {
        lane_id: String,
        cursor: Option<String>,
        limit: usize,
    },
    EvidencePage {
        work_item_id: String,
        cursor: Option<String>,
        limit: usize,
    },
    LogSummary,
    NewSession,
    UseSession {
        id: String,
    },
    History,
    Prompt {
        text: String,
    },
    SubmitCommand {
        id: String,
        text: String,
        #[serde(default)]
        lane_id: Option<String>,
    },
    LaneEvents {
        lane_id: String,
        after: Option<u64>,
        limit: usize,
    },
    CommandStatus {
        id: String,
    },
    Artifact {
        id: String,
    },
    Proposals,
    ResolveProposal {
        id: String,
        approved: bool,
        content_hash: String,
    },
    Approvals,
    Approve {
        id: String,
        approved: bool,
    },
    RemoteApprove {
        id: String,
        approved: bool,
        content_hash: String,
    },
    ResolveIntervention {
        lane_id: String,
        resolution: String,
    },
    Runbook {
        book: crate::runbook::Runbook,
    },
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonStreamEvent {
    Event(crate::model::StreamEvent),
    Background(crate::background::BackgroundEvent),
    Finished {
        ok: bool,
        message: String,
        #[serde(default)]
        data: serde_json::Value,
    },
}

pub struct DaemonEventReader {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
}

impl DaemonEventReader {
    pub async fn connect(paths: &AppPaths, request: DaemonRequest) -> anyhow::Result<Self> {
        let stream = UnixStream::connect(paths.socket_path())
            .await
            .with_context(|| format!("无法连接 Genome 服务：{}", paths.socket_path().display()))?;
        let (reader, mut writer) = stream.into_split();
        let body = serde_json::to_string(&request).context("无法编码服务请求")?;
        writer.write_all(body.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.shutdown().await?;
        Ok(Self {
            reader: BufReader::new(reader),
        })
    }

    pub async fn next(&mut self) -> anyhow::Result<Option<DaemonStreamEvent>> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).await?;
        if read == 0 {
            return Ok(None);
        }
        let event = serde_json::from_str(&line).context(
            "无法解析服务事件；客户端与服务版本可能不兼容，请执行 genome-vr service restart 后重试",
        )?;
        Ok(Some(event))
    }
}

pub async fn daemon_request(
    paths: &AppPaths,
    request: DaemonRequest,
) -> anyhow::Result<DaemonResponse> {
    let stream = UnixStream::connect(paths.socket_path())
        .await
        .with_context(|| format!("无法连接 Genome 服务：{}", paths.socket_path().display()))?;
    let response_timeout = match &request {
        DaemonRequest::Prompt { .. } | DaemonRequest::SubmitCommand { .. } => {
            Duration::from_secs(3600)
        }
        DaemonRequest::Runbook { .. } => Duration::from_secs(600),
        _ => Duration::from_secs(10),
    };
    let (reader, mut writer) = stream.into_split();
    let body = serde_json::to_string(&request).context("无法编码服务请求")?;
    writer.write_all(body.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.shutdown().await?;
    let mut reader = BufReader::new(reader);
    let mut response = String::new();
    tokio::time::timeout(response_timeout, reader.read_line(&mut response))
        .await
        .context("等待 Genome 服务响应超时")??;
    let response: DaemonResponse = serde_json::from_str(&response).context(
        "无法解析服务响应；客户端与服务版本可能不兼容，请执行 genome-vr service restart 后重试",
    )?;
    Ok(response)
}

pub fn copy_directory(source: &Path, destination: &Path) -> anyhow::Result<()> {
    if !source.exists() {
        return Ok(());
    }
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_directory(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
