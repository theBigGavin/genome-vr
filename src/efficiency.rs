//! 模型请求测量与效率汇总；只保存指标，不读取或输出原始提示词。

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    context::message_chars,
    model::{Message, RequestMeasurement, ToolDefinition},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EfficiencyFilter {
    pub session_id: Option<String>,
    pub plan_id: Option<String>,
    pub lane_id: Option<String>,
    pub work_item_id: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EfficiencySummary {
    pub requests: u64,
    pub retries: u64,
    pub failed_requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub elapsed_ms: u64,
    pub cache_observed_requests: u64,
    pub cache_observed_prompt_tokens: u64,
    pub cached_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub accepted_work_items: u64,
}

impl EfficiencySummary {
    pub fn merge(&mut self, other: &Self) {
        self.requests += other.requests;
        self.retries += other.retries;
        self.failed_requests += other.failed_requests;
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        self.elapsed_ms += other.elapsed_ms;
        self.cache_observed_requests += other.cache_observed_requests;
        self.cache_observed_prompt_tokens += other.cache_observed_prompt_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.uncached_input_tokens += other.uncached_input_tokens;
        self.accepted_work_items += other.accepted_work_items;
    }

    pub fn render(&self, scope: &str) -> String {
        let cache = if self.cache_observed_requests == 0 {
            "服务商未返回缓存明细".to_owned()
        } else {
            format!(
                "命中 {} · 未命中 {} · 覆盖 {} 次请求",
                self.cached_input_tokens, self.uncached_input_tokens, self.cache_observed_requests
            )
        };
        format!(
            "范围：{scope}\n\
             模型请求：{} 次（重试 {} · 失败 {}）\n\
             输入 Token：{}\n输出 Token：{}\n总 Token：{}\n\
             缓存：{cache}\n模型累计耗时：{:.2} 秒\n验收通过工作单：{}",
            self.requests,
            self.retries,
            self.failed_requests,
            self.prompt_tokens,
            self.completion_tokens,
            self.total_tokens,
            self.elapsed_ms as f64 / 1000.0,
            self.accepted_work_items,
        )
    }
}

/// 在模型 Provider 入口测量真实请求；不会把指纹当作服务商缓存命中证明。
pub fn measure_request(
    messages: &[Message],
    tools: &[ToolDefinition],
    model: &str,
    profile: &str,
) -> anyhow::Result<RequestMeasurement> {
    let message_chars_total = messages.iter().map(message_chars).sum::<usize>();
    let latest_user = messages
        .iter()
        .rposition(|message| message.role == "user" && !is_runtime_observation(message));
    let history_chars = messages
        .iter()
        .enumerate()
        .filter(|(index, message)| Some(*index) != latest_user && !is_runtime_observation(message))
        .map(|(_, message)| message_chars(message))
        .sum::<usize>();
    let tool_json = serde_json::to_string(tools).context("无法序列化工具声明")?;
    let stable_messages = messages
        .iter()
        .filter(|message| !is_runtime_observation(message))
        .collect::<Vec<_>>();
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_vec(&stable_messages).context("无法序列化请求前缀")?);
    hasher.update(tool_json.as_bytes());
    Ok(RequestMeasurement {
        model: model.to_owned(),
        message_chars: u64::try_from(message_chars_total).unwrap_or(u64::MAX),
        history_chars: u64::try_from(history_chars).unwrap_or(u64::MAX),
        tool_schema_chars: u64::try_from(tool_json.chars().count()).unwrap_or(u64::MAX),
        prefix_hash: hex::encode(hasher.finalize()),
        profile: profile.to_owned(),
    })
}

fn is_runtime_observation(message: &Message) -> bool {
    message
        .content
        .as_deref()
        .is_some_and(|content| content.starts_with("宿主观察时间："))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_summary_does_not_treat_missing_details_as_zero() {
        let summary = EfficiencySummary::default();
        assert!(summary.render("test").contains("未返回缓存明细"));
    }

    #[test]
    fn measurement_ignores_time_but_not_real_history_changes() -> anyhow::Result<()> {
        let history = vec![
            Message::text("system", "固定规则"),
            Message::text("user", "真实目标"),
        ];
        let first = measure_request(&history, &[], "model", "default")?;
        let with_time = vec![
            Message::text("system", "固定规则"),
            Message::text("user", "真实目标"),
            Message::text("system", "宿主观察时间：now=changed"),
        ];
        let second = measure_request(&with_time, &[], "model", "default")?;
        assert_eq!(first.prefix_hash, second.prefix_hash);
        let changed = vec![
            Message::text("system", "固定规则"),
            Message::text("user", "另一个目标"),
        ];
        assert_ne!(
            first.prefix_hash,
            measure_request(&changed, &[], "model", "default")?.prefix_hash
        );
        Ok(())
    }
}
