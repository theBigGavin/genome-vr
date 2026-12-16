use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use serde::Deserialize;

use crate::role::lane::LaneRole;

/// 应用启动时需要的模型服务配置。
///
/// 不实现 Debug，降低意外使用 `println!("{config:?}")`
/// 打印 api_key 的风险。
#[derive(Clone, Deserialize)]
pub struct Config {
    pub base_url: String,
    pub api_key: String,
    pub model: String,

    /// 实际使用的逻辑 profile；不是发送给模型服务的模型名。
    #[serde(skip)]
    pub profile: String,

    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,

    #[serde(default = "default_max_steps")]
    pub max_steps: usize,

    #[serde(default = "default_max_tool_calls")]
    pub max_tool_calls: usize,

    #[serde(default = "default_max_context_chars")]
    pub max_context_chars: usize,

    #[serde(default = "default_compact_tool_results")]
    pub compact_tool_results: bool,

    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,

    #[serde(default)]
    pub tools: ToolsConfig,

    #[serde(default)]
    pub mcp: McpConfig,

    #[serde(default)]
    pub skills: SkillsConfig,

    #[serde(default)]
    pub proxy: ProxyConfig,

    #[serde(default)]
    pub orchestration: OrchestrationConfig,

    #[serde(default)]
    pub workspace: WorkspaceConfig,

    #[serde(default)]
    pub lanes: BTreeMap<String, LaneProfileConfig>,

    #[serde(default)]
    pub models: BTreeMap<String, crate::model_routing::NamedModelConfig>,

    #[serde(default)]
    pub routing: crate::model_routing::ModelRoutingConfig,

    #[serde(default)]
    pub logging: LoggingConfig,

    #[serde(default)]
    pub gateway: GatewayConfig,
}

#[derive(Clone, Deserialize)]
pub struct GatewayClientConfig {
    pub token_hash: String,
    pub issued_at: String,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

/// loopback 节点网关；owner 与设备凭据只从本地扩展读取，不进入展示或日志。
#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct GatewayConfig {
    pub enabled: bool,
    pub bind: String,
    pub auth_token: Option<String>,
    pub clients: BTreeMap<String, GatewayClientConfig>,
    pub command_submission: bool,
    pub remote_approval: bool,
    pub artifact_download: bool,
    pub artifact_max_bytes: usize,
    pub command_timeout_ms: u64,
    pub request_timeout_ms: u64,
    pub requests_per_second: u32,
    pub burst: u32,
    pub max_page_size: usize,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1:18080".to_owned(),
            auth_token: None,
            clients: BTreeMap::new(),
            command_submission: false,
            remote_approval: false,
            artifact_download: false,
            artifact_max_bytes: 16 * 1024 * 1024,
            command_timeout_ms: 600_000,
            request_timeout_ms: 5_000,
            requests_per_second: 20,
            burst: 40,
            max_page_size: 100,
        }
    }
}

#[derive(Clone, Deserialize)]
pub struct OrchestrationConfig {
    #[serde(default = "default_vertical_slicing")]
    pub vertical_slicing: bool,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            vertical_slicing: default_vertical_slicing(),
        }
    }
}

const fn default_vertical_slicing() -> bool {
    true
}

/// 模型内容日志默认关闭；日志级别与内容开关共同生效。
#[derive(Clone, Default, Deserialize)]
pub struct LoggingConfig {
    #[serde(default)]
    pub model_content: bool,
}

#[derive(Clone, Deserialize)]
pub struct WorkspaceConfig {
    /// 默认工作区；空值由宿主选择源码目录或安装数据目录下的 workspace。
    #[serde(default)]
    pub root: PathBuf,
    /// 可选的 Session 级覆盖，键为 Session ID。
    #[serde(default)]
    pub roots: BTreeMap<String, PathBuf>,
    #[serde(default = "default_workspace_scan_timeout_ms")]
    pub scan_timeout_ms: u64,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            roots: BTreeMap::new(),
            scan_timeout_ms: default_workspace_scan_timeout_ms(),
        }
    }
}

impl WorkspaceConfig {
    pub fn root_for_session(&self, session_id: &str, fallback: &Path) -> PathBuf {
        let configured = self.roots.get(session_id).unwrap_or(&self.root);
        if configured.as_os_str().is_empty() {
            fallback.to_path_buf()
        } else if configured.is_absolute() {
            configured.clone()
        } else {
            fallback.join(configured)
        }
    }
}

const fn default_workspace_scan_timeout_ms() -> u64 {
    5_000
}

#[derive(Clone, Default, Deserialize)]
pub struct LaneProfileConfig {
    #[serde(default)]
    pub role: LaneRole,
    /// 自定义角色开场正文；目标、Skill 和项目模型仍由宿主统一注入。
    #[serde(default)]
    pub prompt: Option<String>,
    /// None 继承全局 Skill；Some([]) 表示该 Lane 禁用 Skill。
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    /// None 继承全部已启用 MCP；Some([]) 表示该 Lane 禁用 MCP。
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
struct RawConfig {
    #[serde(flatten)]
    connection: ConnectionFields,
    #[serde(flatten)]
    limits: LimitFields,
    #[serde(default)]
    tools: ToolsConfig,
    #[serde(default)]
    mcp: McpConfig,
    #[serde(default)]
    skills: SkillsConfig,
    #[serde(default)]
    proxy: ProxyConfig,
    #[serde(default)]
    orchestration: OrchestrationConfig,
    #[serde(default)]
    workspace: WorkspaceConfig,
    #[serde(default)]
    lanes: BTreeMap<String, LaneProfileConfig>,
    #[serde(default)]
    models: BTreeMap<String, crate::model_routing::NamedModelConfig>,
    #[serde(default)]
    routing: crate::model_routing::ModelRoutingConfig,
    #[serde(default)]
    logging: LoggingConfig,
    #[serde(default)]
    gateway: GatewayConfig,
    #[serde(default)]
    model: Option<ModelField>,
}

#[derive(Default, Deserialize)]
struct ConnectionFields {
    base_url: Option<String>,
    api_key: Option<String>,
}

#[derive(Default, Deserialize)]
struct LimitFields {
    max_tokens: Option<u32>,
    max_steps: Option<usize>,
    max_tool_calls: Option<usize>,
    max_context_chars: Option<usize>,
    compact_tool_results: Option<bool>,
    request_timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ModelField {
    Name(String),
    Section(ModelSection),
}

#[derive(Default, Deserialize)]
struct ModelSection {
    base_url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
    max_tokens: Option<u32>,
    max_steps: Option<usize>,
    max_tool_calls: Option<usize>,
    max_context_chars: Option<usize>,
    compact_tool_results: Option<bool>,
    request_timeout_ms: Option<u64>,
}

#[derive(Clone, Default, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    #[default]
    Stdio,
    Http,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpApprovalPolicy {
    Allow,
    #[default]
    Ask,
    Deny,
}

#[derive(Clone, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(default)]
    pub transport: McpTransport,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub approval: McpApprovalPolicy,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_mcp_enabled")]
    pub enabled: bool,
    #[serde(default = "default_mcp_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_mcp_output_chars")]
    pub max_output_chars: usize,
}

const fn default_mcp_enabled() -> bool {
    true
}

const fn default_mcp_timeout_ms() -> u64 {
    10_000
}

const fn default_mcp_output_chars() -> usize {
    12_000
}

#[derive(Clone, Deserialize)]
pub struct ToolsConfig {
    #[serde(default = "default_builtin_tools")]
    pub builtin: Vec<String>,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            builtin: default_builtin_tools(),
        }
    }
}

#[derive(Clone, Deserialize)]
pub struct SkillsConfig {
    #[serde(default = "default_skills_enabled")]
    pub enabled: bool,
    #[serde(default = "default_skill_paths")]
    pub paths: Vec<PathBuf>,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            enabled: default_skills_enabled(),
            paths: default_skill_paths(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ProxyConfig {
    #[serde(default)]
    pub mode: ProxyMode,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "default_no_proxy")]
    pub no_proxy: Vec<String>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            mode: ProxyMode::System,
            url: None,
            no_proxy: default_no_proxy(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    #[default]
    System,
    Off,
    Url,
}

fn default_no_proxy() -> Vec<String> {
    [
        "localhost",
        ".local",
        "127.0.0.0/8",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
        "::1/128",
        "fe80::/10",
    ]
    .map(str::to_owned)
    .to_vec()
}

const fn default_skills_enabled() -> bool {
    true
}

fn default_skill_paths() -> Vec<PathBuf> {
    vec![PathBuf::from("skills")]
}

fn default_builtin_tools() -> Vec<String> {
    [
        "read_file",
        "list_dir",
        "write_file",
        "patch_file",
        "run_command",
        "search_text",
        "load_skill",
    ]
    .map(str::to_owned)
    .to_vec()
}

const fn default_max_tokens() -> u32 {
    4096
}

const fn default_max_steps() -> usize {
    16
}

const fn default_max_tool_calls() -> usize {
    32
}

const fn default_max_context_chars() -> usize {
    24_000
}

const fn default_compact_tool_results() -> bool {
    true
}

const fn default_request_timeout_ms() -> u64 {
    180_000
}

impl Config {
    /// 固定按 base → advance → extends 加载项目配置。
    ///
    /// base 和 advance 是入库模板；extends 是可选的本地覆盖层。
    pub fn load() -> anyhow::Result<Self> {
        Self::load_root(Path::new("."))
    }

    fn load_root(root: &Path) -> anyhow::Result<Self> {
        let mut layers = vec![
            root.join("config.base.toml"),
            root.join("config.advance.toml"),
        ];
        let local = root.join("config.extends.toml");
        if local.exists() {
            layers.push(local);
        }
        Self::load_layers(&layers)
    }

    /// 按调用方明确给出的固定顺序加载配置层；合并与校验规则与开发入口一致。
    pub fn load_layers(layers: &[PathBuf]) -> anyhow::Result<Self> {
        if layers.is_empty() {
            bail!("至少需要一个配置层");
        }
        let mut document = toml::Value::Table(toml::map::Map::new());
        for path in layers {
            let text = fs::read_to_string(path)
                .with_context(|| format!("无法读取配置层：{}", path.display()))?;
            let layer: toml::Value = toml::from_str(&text)
                .with_context(|| format!("无法解析配置层：{}", path.display()))?;
            if layer
                .as_table()
                .is_some_and(|table| table.contains_key("extends"))
            {
                bail!(
                    "配置层 {} 使用了已移除的 extends 指令；请改用固定三层文件",
                    path.display()
                );
            }
            merge_toml(&mut document, layer);
        }
        let raw: RawConfig = document.try_into().context("无法解析合并后的配置结构")?;
        let (
            base_url,
            api_key,
            model_name,
            max_tokens,
            max_steps,
            max_tool_calls,
            max_context_chars,
            compact_tool_results,
            request_timeout_ms,
        ) = match raw.model {
            Some(ModelField::Name(model)) => (
                raw.connection.base_url,
                raw.connection.api_key,
                Some(model),
                raw.limits.max_tokens,
                raw.limits.max_steps,
                raw.limits.max_tool_calls,
                raw.limits.max_context_chars,
                raw.limits.compact_tool_results,
                raw.limits.request_timeout_ms,
            ),
            Some(ModelField::Section(section)) => (
                section.base_url.or(raw.connection.base_url),
                section.api_key.or(raw.connection.api_key),
                section.model,
                section.max_tokens.or(raw.limits.max_tokens),
                section.max_steps.or(raw.limits.max_steps),
                section.max_tool_calls.or(raw.limits.max_tool_calls),
                section.max_context_chars.or(raw.limits.max_context_chars),
                section
                    .compact_tool_results
                    .or(raw.limits.compact_tool_results),
                section.request_timeout_ms.or(raw.limits.request_timeout_ms),
            ),
            None => (
                raw.connection.base_url,
                raw.connection.api_key,
                None,
                raw.limits.max_tokens,
                raw.limits.max_steps,
                raw.limits.max_tool_calls,
                raw.limits.max_context_chars,
                raw.limits.compact_tool_results,
                raw.limits.request_timeout_ms,
            ),
        };
        let config = Self {
            base_url: base_url.context("缺少模型服务 base_url；请在 config.extends.toml 中配置")?,
            api_key: api_key.context("缺少模型服务 api_key；请在 config.extends.toml 中配置")?,
            model: model_name.context("缺少模型名称；请在 config.extends.toml 中配置")?,
            profile: "default".to_owned(),
            max_tokens: max_tokens.unwrap_or_else(default_max_tokens),
            max_steps: max_steps.unwrap_or_else(default_max_steps),
            max_tool_calls: max_tool_calls.unwrap_or_else(default_max_tool_calls),
            max_context_chars: max_context_chars.unwrap_or_else(default_max_context_chars),
            compact_tool_results: compact_tool_results.unwrap_or_else(default_compact_tool_results),
            request_timeout_ms: request_timeout_ms.unwrap_or_else(default_request_timeout_ms),
            tools: raw.tools,
            mcp: raw.mcp,
            skills: raw.skills,
            proxy: raw.proxy,
            orchestration: raw.orchestration,
            workspace: raw.workspace,
            lanes: raw.lanes,
            models: raw.models,
            routing: raw.routing,
            logging: raw.logging,
            gateway: raw.gateway,
        };

        let bind = config
            .gateway
            .bind
            .parse::<std::net::SocketAddr>()
            .context("gateway.bind 必须是明确的 IP:端口")?;
        if !bind.ip().is_loopback() {
            bail!("gateway.bind 只能绑定 loopback 地址，不得监听局域网或公网");
        }
        if config.gateway.enabled {
            let token = config
                .gateway
                .auth_token
                .as_deref()
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .context("启用 gateway 时必须在 config.extends.toml 配置 auth_token")?;
            if token.chars().count() < 16 {
                bail!("gateway.auth_token 至少需要 16 个字符");
            }
        }
        if config.gateway.request_timeout_ms == 0
            || config.gateway.command_timeout_ms == 0
            || config.gateway.requests_per_second == 0
            || config.gateway.burst == 0
            || config.gateway.max_page_size == 0
            || config.gateway.max_page_size > 500
        {
            bail!("gateway 的超时、速率和 burst 必须大于 0，max_page_size 必须在 1..=500");
        }
        if config.gateway.artifact_max_bytes == 0
            || config.gateway.artifact_max_bytes > 64 * 1024 * 1024
        {
            bail!("gateway.artifact_max_bytes 必须在 1..=67108864");
        }
        for (id, client) in &config.gateway.clients {
            if !(2..=64).contains(&id.len())
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                bail!("gateway 设备 ID 非法：{id}");
            }
            if client
                .token_hash
                .strip_prefix("sha256:")
                .is_none_or(|hash| {
                    hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                || client.issued_at.trim().is_empty()
            {
                bail!("gateway 设备 {id} 的 token_hash 或 issued_at 无效");
            }
            if client.revoked == client.revoked_at.is_none() {
                bail!("gateway 设备 {id} 的 revoked 与 revoked_at 必须一致");
            }
        }
        if config.workspace.scan_timeout_ms == 0 {
            bail!("workspace.scan_timeout_ms 必须大于 0");
        }
        if config.max_tokens == 0 {
            bail!("max_tokens 必须大于 0");
        }
        if config.max_steps == 0 {
            bail!("max_steps 必须大于 0");
        }
        if config.max_tool_calls == 0 {
            bail!("max_tool_calls 必须大于 0");
        }
        if config.max_context_chars == 0 {
            bail!("max_context_chars 必须大于 0");
        }
        if config.request_timeout_ms == 0 {
            bail!("model.request_timeout_ms 必须大于 0");
        }
        if config.proxy.mode == ProxyMode::Url {
            let proxy = config
                .proxy
                .url
                .as_deref()
                .context("proxy.mode = \"url\" 时必须配置 proxy.url")?;
            let parsed = reqwest::Url::parse(proxy).context("proxy.url 不是有效 URL")?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                bail!("proxy.url 必须是有效的 http:// 或 https:// 地址");
            }
        }
        for (name, profile) in &config.lanes {
            if profile
                .prompt
                .as_deref()
                .is_some_and(|prompt| prompt.trim().is_empty())
            {
                bail!("Lane 类型 {name} 的 prompt 不能为空；省略该字段可继承内置角色");
            }
        }
        for name in config.models.keys() {
            if name.trim().is_empty() || name == "default" {
                bail!("模型 profile 名称不能为空，也不能覆盖保留名 default");
            }
        }
        for role in crate::model_routing::ModelRole::ALL {
            let Some(name) = config.profile_for_role(role) else {
                continue;
            };
            let resolved = config
                .for_profile(name)
                .with_context(|| format!("角色 {} 的模型路由无效", role.as_str()))?;
            if resolved.model.trim().is_empty()
                || resolved.api_key.trim().is_empty()
                || resolved.base_url.trim().is_empty()
            {
                bail!(
                    "角色 {} 的 profile {name} 缺少有效模型、密钥或地址",
                    role.as_str()
                );
            }
            if resolved.max_tokens == 0
                || resolved.max_steps == 0
                || resolved.max_tool_calls == 0
                || resolved.max_context_chars == 0
                || resolved.request_timeout_ms == 0
            {
                bail!("角色 {} 的 profile {name} 存在零值限额", role.as_str());
            }
        }

        Ok(config)
    }

    pub fn lane_profile(&self, name: &str) -> LaneProfileConfig {
        self.lanes.get(name).cloned().unwrap_or_default()
    }
}

fn merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base.as_table_mut(), overlay) {
        (Some(base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                if let Some(existing) = base.get_mut(&key) {
                    merge_toml(existing, value);
                } else {
                    base.insert(key, value);
                }
            }
        }
        (_, overlay) => *base = overlay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_requires_loopback_and_a_private_credential() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("gateway.toml");
        fs::write(
            &path,
            r#"base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
"#,
        )?;
        let defaults = Config::load_layers(std::slice::from_ref(&path))?;
        assert!(!defaults.gateway.enabled);
        assert!(!defaults.gateway.command_submission);
        assert!(!defaults.gateway.remote_approval);
        assert!(!defaults.gateway.artifact_download);
        assert_eq!(defaults.gateway.artifact_max_bytes, 16 * 1024 * 1024);
        assert_eq!(defaults.gateway.command_timeout_ms, 600_000);
        assert_eq!(defaults.gateway.bind, "127.0.0.1:18080");
        assert_eq!(defaults.gateway.max_page_size, 100);

        fs::write(
            &path,
            r#"base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
[gateway]
enabled = true
auth_token = "0123456789abcdef"
command_timeout_ms = 0
"#,
        )?;
        assert!(Config::load_layers(std::slice::from_ref(&path)).is_err());

        fs::write(
            &path,
            r#"base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
[gateway]
enabled = true
auth_token = "short"
"#,
        )?;
        assert!(Config::load_layers(std::slice::from_ref(&path)).is_err());

        fs::write(
            &path,
            r#"base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
[gateway]
enabled = true
bind = "0.0.0.0:18080"
auth_token = "0123456789abcdef"
"#,
        )?;
        let error = match Config::load_layers(std::slice::from_ref(&path)) {
            Ok(_) => panic!("非 loopback 地址必须被拒绝"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("loopback"));

        fs::write(
            &path,
            r#"base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
[gateway]
enabled = true
auth_token = "0123456789abcdef"
"#,
        )?;
        let enabled = Config::load_layers(std::slice::from_ref(&path))?;
        assert!(enabled.gateway.enabled);
        assert_eq!(
            enabled.gateway.auth_token.as_deref(),
            Some("0123456789abcdef")
        );
        Ok(())
    }

    #[test]
    fn limits_have_defaults_and_can_be_overridden() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.toml");
        fs::write(
            &path,
            r#"
base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
"#,
        )
        .unwrap();
        let defaults = Config::load_layers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(defaults.max_tokens, 4096);
        assert_eq!(defaults.max_steps, 16);
        assert_eq!(defaults.max_tool_calls, 32);
        assert_eq!(defaults.max_context_chars, 24_000);
        assert!(defaults.compact_tool_results);
        assert!(!defaults.logging.model_content);
        assert_eq!(defaults.request_timeout_ms, 180_000);
        assert!(defaults.tools.builtin.contains(&"read_file".to_owned()));
        assert!(defaults.tools.builtin.contains(&"search_text".to_owned()));

        fs::write(
            &path,
            r#"
base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
max_tokens = 8192
max_steps = 24
max_tool_calls = 64
max_context_chars = 32000
compact_tool_results = false
request_timeout_ms = 240000

[logging]
model_content = true
"#,
        )
        .unwrap();
        let custom = Config::load_layers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(custom.max_tokens, 8192);
        assert_eq!(custom.max_steps, 24);
        assert_eq!(custom.max_tool_calls, 64);
        assert_eq!(custom.max_context_chars, 32_000);
        assert!(!custom.compact_tool_results);
        assert!(custom.logging.model_content);
        assert_eq!(custom.request_timeout_ms, 240_000);
    }

    #[test]
    fn model_section_is_supported() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.toml");
        fs::write(
            &path,
            r#"
base_url = "http://legacy.example"
api_key = "legacy-key"

[model]
base_url = "http://section.example"
api_key = "section-key"
model = "section-model"
max_tokens = 8192
max_steps = 24
max_tool_calls = 64
"#,
        )
        .unwrap();
        let config = Config::load_layers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(config.base_url, "http://section.example");
        assert_eq!(config.api_key, "section-key");
        assert_eq!(config.model, "section-model");
        assert_eq!(config.max_tokens, 8192);
        assert_eq!(config.max_steps, 24);
        assert_eq!(config.max_tool_calls, 64);
    }

    #[test]
    fn builtin_tool_list_can_be_overridden() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.toml");
        fs::write(
            &path,
            r#"
base_url = "http://localhost:1234"
api_key = "secret"
model = "test"

[tools]
builtin = ["read_file", "list_dir"]
"#,
        )
        .unwrap();
        let config = Config::load_layers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(config.tools.builtin, vec!["read_file", "list_dir"]);
    }

    #[test]
    fn http_mcp_server_config_is_parsed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.toml");
        fs::write(
            &path,
            r#"
base_url = "http://localhost:1234"
api_key = "secret"
model = "test"

[[mcp.servers]]
name = "remote"
transport = "http"
url = "http://localhost:8000/mcp"
"#,
        )
        .unwrap();
        let config = Config::load_layers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(config.mcp.servers.len(), 1);
        assert_eq!(config.mcp.servers[0].transport, McpTransport::Http);
        assert_eq!(
            config.mcp.servers[0].url.as_deref(),
            Some("http://localhost:8000/mcp")
        );
        assert!(config.mcp.servers[0].command.is_empty());
    }

    #[test]
    fn fixed_layers_support_custom_lanes_and_mcp() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("config.base.toml"),
            "[tools]\nbuiltin = [\"read_file\", \"list_dir\", \"write_file\", \"patch_file\", \"run_command\", \"search_text\", \"load_skill\"]\n[skills]\nenabled = true\npaths = [\"skills\"]",
        )
        .unwrap();
        fs::write(
            directory.path().join("config.advance.toml"),
            "[orchestration]\nvertical_slicing = true\n[lanes.review]\nrole = \"review\"\nskills = [\"code-review\"]\nmcp = []",
        )
        .unwrap();
        fs::write(
            directory.path().join("config.extends.toml"),
            "base_url = \"http://localhost:1234\"\napi_key = \"secret\"\nmodel = \"test\"\n[lanes.docs]\nrole = \"research\"\nprompt = \"你是 Genome 的项目文档调研智能体。\"\nskills = [\"research\"]\nmcp = []\n[[mcp.servers]]\nname = \"remote\"\ntransport = \"http\"\nurl = \"http://localhost:8000/mcp\"\nenabled = false",
        )
        .unwrap();
        let config = Config::load_root(directory.path()).unwrap();
        assert_eq!(config.mcp.servers.len(), 1);
        assert!(config.mcp.servers.iter().all(|server| !server.enabled));
        assert_eq!(config.tools.builtin.len(), 7);
        assert!(config.skills.enabled);
        assert_eq!(config.skills.paths, vec![PathBuf::from("skills")]);
        assert!(config.orchestration.vertical_slicing);
        assert_eq!(config.lane_profile("review").role, LaneRole::Review);
        assert_eq!(config.lane_profile("review").mcp, Some(Vec::new()));
        assert_eq!(config.lane_profile("missing").role, LaneRole::Worker);
        assert!(
            config
                .lane_profile("docs")
                .prompt
                .as_deref()
                .is_some_and(|prompt| prompt.contains("项目文档调研智能体"))
        );
    }

    #[test]
    fn layered_config_merges_tables_and_overrides_arrays_in_order() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("config.base.toml"),
            "max_tokens = 2048\nmax_steps = 12\n[tools]\nbuiltin = [\"read_file\"]\n[skills]\nenabled = true\npaths = [\"skills\"]",
        )
        .unwrap();
        fs::write(
            directory.path().join("config.advance.toml"),
            "max_steps = 24\n[orchestration]\nvertical_slicing = false\n[lanes.review]\nrole = \"review\"\nskills = [\"code-review\"]\nmcp = []",
        )
        .unwrap();
        fs::write(
            directory.path().join("config.extends.toml"),
            "base_url = \"http://localhost:1234\"\napi_key = \"secret\"\nmodel = \"test\"\nmax_tokens = 8192\n[orchestration]\nvertical_slicing = true\n[tools]\nbuiltin = [\"read_file\", \"list_dir\"]\n[skills]\npaths = [\"project-skills\"]",
        )
        .unwrap();
        let config = Config::load_root(directory.path()).unwrap();
        assert_eq!(config.max_tokens, 8192);
        assert_eq!(config.max_steps, 24);
        assert_eq!(config.tools.builtin, vec!["read_file", "list_dir"]);
        assert_eq!(config.skills.paths, vec![PathBuf::from("project-skills")]);
        assert!(config.orchestration.vertical_slicing);
        let review = config.lane_profile("review");
        assert_eq!(review.role, LaneRole::Review);
        assert_eq!(review.skills, Some(vec!["code-review".to_owned()]));
        assert_eq!(review.mcp, Some(Vec::new()));
    }

    #[test]
    fn canonical_entrypoint_allows_missing_local_extension() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("config.base.toml"),
            "base_url = \"http://localhost:1234\"\napi_key = \"secret\"\nmodel = \"test\"",
        )
        .unwrap();
        fs::write(
            directory.path().join("config.advance.toml"),
            "[orchestration]\nvertical_slicing = true",
        )
        .unwrap();
        let config = Config::load_root(directory.path()).unwrap();
        assert_eq!(config.model, "test");
        assert!(config.orchestration.vertical_slicing);
    }

    #[test]
    fn proxy_config_is_explicit_and_validated() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.toml");
        fs::write(
            &path,
            r#"
base_url = "http://192.168.1.20:8080/v1"
api_key = "secret"
model = "test"
[proxy]
mode = "url"
url = "http://127.0.0.1:7890"
no_proxy = ["localhost", ".local", "192.168.0.0/16"]
"#,
        )
        .unwrap();
        let config = Config::load_layers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(config.proxy.mode, ProxyMode::Url);
        assert_eq!(config.proxy.url.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(config.proxy.no_proxy.len(), 3);

        fs::write(
            &path,
            "base_url = \"http://localhost:1234\"\napi_key = \"secret\"\nmodel = \"test\"\n[proxy]\nmode = \"url\"",
        )
        .unwrap();
        let result = Config::load_layers(std::slice::from_ref(&path));
        assert!(matches!(result, Err(error) if error.to_string().contains("proxy.url")));
    }

    #[test]
    fn workspace_supports_default_and_session_specific_roots() {
        let workspace: WorkspaceConfig = toml::from_str(
            r#"
root = "default-work"
scan_timeout_ms = 2500
[roots]
default = "video-work"
absolute = "/tmp/absolute-work"
"#,
        )
        .unwrap();
        let fallback = Path::new("/workspace");
        assert_eq!(
            workspace.root_for_session("default", fallback),
            fallback.join("video-work")
        );
        assert_eq!(
            workspace.root_for_session("other", fallback),
            fallback.join("default-work")
        );
        assert_eq!(
            workspace.root_for_session("absolute", fallback),
            PathBuf::from("/tmp/absolute-work")
        );
        assert_eq!(workspace.scan_timeout_ms, 2500);
    }

    #[test]
    fn repository_base_contains_non_secret_model_defaults() {
        let text = fs::read_to_string("config.base.toml").unwrap();
        let base: toml::Value = toml::from_str(&text).unwrap();
        let model = base["model"].as_table().expect("base 缺少 [model]");
        assert!(
            model["base_url"]
                .as_str()
                .is_some_and(|url| url.starts_with("https://"))
        );
        assert!(!model["model"].as_str().unwrap_or_default().is_empty());
        assert_eq!(model["max_tokens"].as_integer(), Some(4096));
        assert_eq!(model["max_steps"].as_integer(), Some(16));
        assert_eq!(model["max_tool_calls"].as_integer(), Some(32));
        assert!(!model.contains_key("api_key"), "入库 base 不得包含模型密钥");
    }

    #[test]
    fn removed_extend_directive_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.toml");
        fs::write(&path, "extends = [\"config.base.toml\"]").unwrap();
        let error = match Config::load_layers(std::slice::from_ref(&path)) {
            Ok(_) => panic!("旧 extends 指令不应加载成功"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("已移除"));
    }
}
