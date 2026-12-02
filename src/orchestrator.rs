use anyhow::{Context, bail};
use serde::Deserialize;

use crate::{
    model::{Message, ModelProvider},
    work::WorkStore,
};

/// 主 Agent 的内部路由选择，不要求用户理解或管理 Lane。
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum RouteAction {
    Direct,
    Continue,
    New,
}

#[derive(Deserialize)]
struct RouteDecision {
    action: RouteAction,
    lane_id: Option<String>,
    objective: Option<String>,
}

pub struct OrchestratorResult {
    pub answer: String,
    pub lane_id: Option<String>,
}

/// 长期对话入口：主 Agent 负责路由，Lane 保存独立上下文。
pub struct Orchestrator<P: ModelProvider> {
    provider: P,
    store: WorkStore,
}

impl<P: ModelProvider> Orchestrator<P> {
    pub fn new(provider: P, store: WorkStore) -> Self {
        Self { provider, store }
    }

    pub fn store(&self) -> &WorkStore {
        &self.store
    }

    pub async fn handle(&mut self, input: &str) -> anyhow::Result<OrchestratorResult> {
        let decision = self.route(input).await?;

        match decision.action {
            RouteAction::Direct => {
                let answer = self.answer_directly(input).await?;
                Ok(OrchestratorResult {
                    answer,
                    lane_id: None,
                })
            }
            RouteAction::Continue => {
                let lane_id = decision.lane_id.context("continue 路由缺少 lane_id")?;
                let answer = self.execute_lane(&lane_id, input).await?;
                Ok(OrchestratorResult {
                    answer,
                    lane_id: Some(lane_id),
                })
            }
            RouteAction::New => {
                let objective = decision
                    .objective
                    .filter(|value| !value.trim().is_empty())
                    .context("new 路由缺少 objective")?;
                let lane = self.store.create_lane(&objective)?;
                let answer = self.execute_lane(&lane.id, input).await?;
                Ok(OrchestratorResult {
                    answer,
                    lane_id: Some(lane.id),
                })
            }
        }
    }

    async fn route(&mut self, input: &str) -> anyhow::Result<RouteDecision> {
        let lanes = self.store.list_lanes()?;
        let lane_json = serde_json::to_string(&serde_json::json!({
            "lanes": lanes.iter().map(|lane| serde_json::json!({
                "id": lane.id,
                "objective": lane.objective,
                "summary": lane.summary,
            })).collect::<Vec<_>>()
        }))?;

        let messages = vec![
            Message::text(
                "system",
                "你是主 Agent 的内部路由器。根据用户输入和 Lane 索引，只输出 JSON：\
                 {\"action\":\"direct\"} 用于无需任务上下文的简单交流；\
                 {\"action\":\"continue\",\"lane_id\":\"...\"} 用于继续已有目标；\
                 {\"action\":\"new\",\"objective\":\"简短目标\"} 用于新的独立目标。\
                 不得编造不存在的 lane_id，不要输出 Markdown。",
            ),
            Message::text(
                "user",
                format!("用户输入：\n{input}\n\n可用 Lane：\n{lane_json}"),
            ),
        ];

        let reply = self.provider.complete(&messages, &[]).await?;
        let content = reply.content.context("路由器没有返回文本")?;
        parse_route(&content)
    }

    async fn answer_directly(&mut self, input: &str) -> anyhow::Result<String> {
        let messages = vec![
            Message::text("system", "你是一个简洁、准确的长期助手。"),
            Message::text("user", input),
        ];
        let reply = self.provider.complete(&messages, &[]).await?;
        reply.content.context("主 Agent 没有返回文本")
    }

    async fn execute_lane(&mut self, lane_id: &str, input: &str) -> anyhow::Result<String> {
        let mut messages = self.store.lane_messages(lane_id)?;

        if messages.is_empty() {
            messages.push(Message::text(
                "system",
                "你是该 Lane 的执行 Agent。围绕 Lane 目标工作，回答必须区分实际完成与推测。",
            ));
        }

        let user = Message::text("user", input);
        self.store.append_lane_message(lane_id, &user)?;
        messages.push(user);

        // 这一阶段只验证路由与独立上下文；下一步再接入工具和完整 Agent 循环。
        let reply = self.provider.complete(&messages, &[]).await?;
        let answer = reply.content.context("Lane 没有返回文本")?;

        let assistant = Message::text("assistant", answer.clone());
        self.store.append_lane_message(lane_id, &assistant)?;

        let summary = answer.chars().take(500).collect::<String>();
        self.store.update_lane_summary(lane_id, &summary)?;

        Ok(answer)
    }
}

fn parse_route(content: &str) -> anyhow::Result<RouteDecision> {
    let trimmed = content.trim();
    let json = trimmed
        .strip_prefix("```json")
        .and_then(|text| text.strip_suffix("```"))
        .or_else(|| {
            trimmed
                .strip_prefix("```")
                .and_then(|text| text.strip_suffix("```"))
        })
        .unwrap_or(trimmed)
        .trim();

    let decision: RouteDecision =
        serde_json::from_str(json).context("主 Agent 路由不是有效 JSON")?;

    if matches!(decision.action, RouteAction::Continue)
        && decision.lane_id.as_deref().unwrap_or("").is_empty()
    {
        bail!("continue 路由的 lane_id 不能为空");
    }

    Ok(decision)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crate::{
        model::{AssistantMessage, ToolDefinition},
        work::WorkStatus,
    };

    use super::*;

    struct ScriptedProvider {
        replies: VecDeque<String>,
        continue_lane: Option<String>,
    }

    impl ModelProvider for ScriptedProvider {
        async fn complete(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            let mut reply = self.replies.pop_front().context("缺少测试响应")?;

            // 第三条路由在测试运行时用真实 Lane ID 替换占位符。
            if reply.contains("$LANE") {
                let lane = self.continue_lane.clone().expect("测试应已设置 Lane ID");
                reply = reply.replace("$LANE", &lane);
            }

            Ok(AssistantMessage {
                content: Some(reply),
                tool_calls: None,
            })
        }
    }

    #[tokio::test]
    async fn automatically_creates_and_resumes_lanes_in_one_session() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = ScriptedProvider {
            replies: VecDeque::from([
                r#"{"action":"new","objective":"修复 add"}"#.to_owned(),
                "add 已修复并验证".to_owned(),
                r#"{"action":"new","objective":"增加流式输出"}"#.to_owned(),
                "流式输出已实现".to_owned(),
                r#"{"action":"continue","lane_id":"$LANE"}"#.to_owned(),
                "回到 add，继续补充溢出测试".to_owned(),
            ]),
            continue_lane: None,
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        let first = orchestrator.handle("修复 add 并运行测试").await?;
        let first_lane = first.lane_id.clone().unwrap();

        let second = orchestrator.handle("现在增加流式输出").await?;
        assert_ne!(first_lane, second.lane_id.clone().unwrap());

        // 模拟主 Agent 已根据真实 Lane 索引完成引用解析。
        orchestrator.provider.continue_lane = Some(first_lane.clone());
        let third = orchestrator
            .handle("回到刚才 add，再补一个溢出测试")
            .await?;

        assert_eq!(third.lane_id.as_deref(), Some(first_lane.as_str()));
        assert_eq!(orchestrator.store.lane_messages(&first_lane)?.len(), 4);
        assert_eq!(
            orchestrator
                .store
                .lane_messages(second.lane_id.as_deref().unwrap())?
                .len(),
            2
        );
        assert_eq!(orchestrator.store.list_lanes()?.len(), 2);

        // 现有工作单状态机保持独立，不被对话路由修改。
        assert_eq!(WorkStatus::Pending.as_str(), "pending");
        Ok(())
    }
}
