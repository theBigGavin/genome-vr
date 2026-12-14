//! 命名模型配置与按执行角色的显式路由。

use serde::Deserialize;

use crate::config::{Config, ProxyConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModelRole {
    Main,
    Planning,
    Worker,
    Verifier,
}

impl ModelRole {
    pub const ALL: [Self; 4] = [Self::Main, Self::Planning, Self::Worker, Self::Verifier];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Planning => "planning",
            Self::Worker => "worker",
            Self::Verifier => "verifier",
        }
    }
}

/// 命名 profile 只写需要覆盖的字段；密钥不参与 Debug 输出。
#[derive(Clone, Default, Deserialize)]
pub struct NamedModelConfig {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub max_tokens: Option<u32>,
    pub max_steps: Option<usize>,
    pub max_tool_calls: Option<usize>,
    pub max_context_chars: Option<usize>,
    pub compact_tool_results: Option<bool>,
    pub request_timeout_ms: Option<u64>,
    pub proxy: Option<ProxyConfig>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelRoutingConfig {
    pub main: Option<String>,
    pub planning: Option<String>,
    pub worker: Option<String>,
    pub verifier: Option<String>,
}

impl ModelRoutingConfig {
    pub fn profile_for(&self, role: ModelRole) -> Option<&str> {
        match role {
            ModelRole::Main => self.main.as_deref(),
            ModelRole::Planning => self.planning.as_deref(),
            ModelRole::Worker => self.worker.as_deref(),
            ModelRole::Verifier => self.verifier.as_deref(),
        }
    }
}

impl Config {
    /// 返回角色显式绑定的 profile 名；未配置时使用默认模型。
    pub fn profile_for_role(&self, role: ModelRole) -> Option<&str> {
        self.routing.profile_for(role)
    }

    pub fn for_role(&self, role: ModelRole) -> anyhow::Result<Self> {
        match self.profile_for_role(role) {
            Some(profile) => self.for_profile(profile),
            None => Ok(self.clone()),
        }
    }

    /// 将命名 profile 解析为完整配置，不改变工具、Skill、Lane 或工作区规则。
    pub fn for_profile(&self, name: &str) -> anyhow::Result<Self> {
        if name == "default" {
            return Ok(self.clone());
        }
        let profile = self
            .models
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("未定义模型 profile：{name}"))?;
        let mut resolved = self.clone();
        resolved.profile = name.to_owned();
        if let Some(value) = &profile.base_url {
            resolved.base_url = value.clone();
        }
        if let Some(value) = &profile.api_key {
            resolved.api_key = value.clone();
        }
        if let Some(value) = &profile.model {
            resolved.model = value.clone();
        }
        if let Some(value) = profile.max_tokens {
            resolved.max_tokens = value;
        }
        if let Some(value) = profile.max_steps {
            resolved.max_steps = value;
        }
        if let Some(value) = profile.max_tool_calls {
            resolved.max_tool_calls = value;
        }
        if let Some(value) = profile.max_context_chars {
            resolved.max_context_chars = value;
        }
        if let Some(value) = profile.compact_tool_results {
            resolved.compact_tool_results = value;
        }
        if let Some(value) = profile.request_timeout_ms {
            resolved.request_timeout_ms = value;
        }
        if let Some(value) = &profile.proxy {
            resolved.proxy = value.clone();
        }
        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_profiles_inherit_and_route_by_role() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[model]
base_url = "http://default.invalid/v1"
api_key = "default-key"
model = "default-model"
max_steps = 12
max_context_chars = 24000

[models.fast]
model = "fast-model"
max_context_chars = 12000

[models.strong]
base_url = "http://strong.invalid/v1"
api_key = "strong-key"
model = "strong-model"
max_steps = 4
max_context_chars = 64000

[routing]
main = "fast"
planning = "strong"
worker = "fast"
verifier = "strong"
"#,
        )?;
        let config = Config::load_layers(&[path])?;
        let main = config.for_role(ModelRole::Main)?;
        assert_eq!(main.profile, "fast");
        assert_eq!(main.model, "fast-model");
        assert_eq!(main.base_url, "http://default.invalid/v1");
        assert_eq!(main.api_key, "default-key");
        assert_eq!(main.max_context_chars, 12_000);
        assert_eq!(main.max_steps, 12);
        let verifier = config.for_role(ModelRole::Verifier)?;
        assert_eq!(verifier.profile, "strong");
        assert_eq!(verifier.model, "strong-model");
        assert_eq!(verifier.base_url, "http://strong.invalid/v1");
        assert_eq!(verifier.api_key, "strong-key");
        assert_eq!(verifier.max_steps, 4);
        assert_eq!(verifier.max_context_chars, 64_000);
        assert!(config.for_profile("missing").is_err());
        Ok(())
    }

    #[test]
    fn unknown_role_profile_is_rejected_at_load() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[model]
base_url = "http://default.invalid/v1"
api_key = "default-key"
model = "default-model"

[routing]
worker = "missing"
"#,
        )?;
        let error = match Config::load_layers(&[path]) {
            Ok(_) => panic!("未知 profile 必须失败"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("角色 worker 的模型路由无效"));
        Ok(())
    }
}
