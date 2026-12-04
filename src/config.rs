use std::{fs, path::PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

/// 应用启动时需要的模型服务配置。
///
/// 不实现 Debug，降低意外使用 `println!("{config:?}")`
/// 打印 api_key 的风险。
#[derive(Clone, Deserialize)]
pub struct Config {
    pub base_url: String,
    pub api_key: String,
    pub model: String,

    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,

    #[serde(default = "default_max_steps")]
    pub max_steps: usize,

    #[serde(default = "default_max_tool_calls")]
    pub max_tool_calls: usize,

    #[serde(default)]
    pub tools: ToolsConfig,

    #[serde(default)]
    pub mcp: McpConfig,

    #[serde(default)]
    pub skills: SkillsConfig,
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

impl Config {
    /// 从 TOML 文件加载配置。
    ///
    /// 文件不存在、字段缺失或字段类型错误时，
    /// 都会在启动阶段直接返回错误。
    pub fn load(path: &str) -> anyhow::Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("无法读取配置文件：{path}"))?;

        let raw: RawConfig =
            toml::from_str(&text).with_context(|| format!("无法解析配置文件：{path}"))?;
        let (base_url, api_key, model_name, max_tokens, max_steps, max_tool_calls) = match raw.model
        {
            Some(ModelField::Name(model)) => (
                raw.connection.base_url,
                raw.connection.api_key,
                Some(model),
                raw.limits.max_tokens,
                raw.limits.max_steps,
                raw.limits.max_tool_calls,
            ),
            Some(ModelField::Section(section)) => (
                section.base_url.or(raw.connection.base_url),
                section.api_key.or(raw.connection.api_key),
                section.model,
                section.max_tokens.or(raw.limits.max_tokens),
                section.max_steps.or(raw.limits.max_steps),
                section.max_tool_calls.or(raw.limits.max_tool_calls),
            ),
            None => (
                raw.connection.base_url,
                raw.connection.api_key,
                None,
                raw.limits.max_tokens,
                raw.limits.max_steps,
                raw.limits.max_tool_calls,
            ),
        };
        let config = Self {
            base_url: base_url.context("缺少模型服务 base_url")?,
            api_key: api_key.context("缺少模型服务 api_key")?,
            model: model_name.context("缺少模型名称")?,
            max_tokens: max_tokens.unwrap_or_else(default_max_tokens),
            max_steps: max_steps.unwrap_or_else(default_max_steps),
            max_tool_calls: max_tool_calls.unwrap_or_else(default_max_tool_calls),
            tools: raw.tools,
            mcp: raw.mcp,
            skills: raw.skills,
        };

        if config.max_tokens == 0 {
            bail!("max_tokens 必须大于 0");
        }
        if config.max_steps == 0 {
            bail!("max_steps 必须大于 0");
        }
        if config.max_tool_calls == 0 {
            bail!("max_tool_calls 必须大于 0");
        }

        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_have_defaults_and_can_be_overridden() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(
            &path,
            r#"
base_url = "http://localhost:1234"
api_key = "secret"
model = "test"
"#,
        )
        .unwrap();
        let defaults = Config::load(path.to_str().unwrap()).unwrap();
        assert_eq!(defaults.max_tokens, 4096);
        assert_eq!(defaults.max_steps, 16);
        assert_eq!(defaults.max_tool_calls, 32);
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
"#,
        )
        .unwrap();
        let custom = Config::load(path.to_str().unwrap()).unwrap();
        assert_eq!(custom.max_tokens, 8192);
        assert_eq!(custom.max_steps, 24);
        assert_eq!(custom.max_tool_calls, 64);
    }

    #[test]
    fn model_section_is_supported() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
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
        let config = Config::load(path.to_str().unwrap()).unwrap();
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
        let path = directory.path().join("config.toml");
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
        let config = Config::load(path.to_str().unwrap()).unwrap();
        assert_eq!(config.tools.builtin, vec!["read_file", "list_dir"]);
    }

    #[test]
    fn http_mcp_server_config_is_parsed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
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
        let config = Config::load(path.to_str().unwrap()).unwrap();
        assert_eq!(config.mcp.servers.len(), 1);
        assert_eq!(config.mcp.servers[0].transport, McpTransport::Http);
        assert_eq!(
            config.mcp.servers[0].url.as_deref(),
            Some("http://localhost:8000/mcp")
        );
        assert!(config.mcp.servers[0].command.is_empty());
    }

    #[test]
    fn example_config_is_valid_and_mcp_disabled() {
        let config = Config::load("config.example.toml").unwrap();
        assert_eq!(config.mcp.servers.len(), 2);
        assert!(config.mcp.servers.iter().all(|server| !server.enabled));
        assert_eq!(config.tools.builtin.len(), 7);
        assert!(config.skills.enabled);
        assert_eq!(config.skills.paths, vec![PathBuf::from("skills")]);
    }
}
