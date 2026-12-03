use std::fs;

use anyhow::Context;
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
}

impl Config {
    /// 从 TOML 文件加载配置。
    ///
    /// 文件不存在、字段缺失或字段类型错误时，
    /// 都会在启动阶段直接返回错误。
    pub fn load(path: &str) -> anyhow::Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("无法读取配置文件：{path}"))?;

        let config = toml::from_str(&text).with_context(|| format!("无法解析配置文件：{path}"))?;

        Ok(config)
    }
}
