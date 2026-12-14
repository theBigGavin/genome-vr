//! Lane 的角色能力快照、工具执行循环和工作单提交。

use std::collections::HashSet;

use super::evidence::{start_work_item, turn_evidence};
use super::*;

fn repair_unanswered_tool_calls(messages: &mut Vec<Message>, failure: &str) {
    let answered = messages
        .iter()
        .filter_map(|message| message.tool_call_id.clone())
        .collect::<HashSet<_>>();
    let missing = messages
        .iter()
        .filter_map(|message| message.tool_calls.as_ref())
        .flatten()
        .filter(|call| !answered.contains(&call.id))
        .map(|call| call.id.clone())
        .collect::<Vec<_>>();

    for call_id in missing {
        messages.push(Message::tool_result(
            call_id,
            format!("宿主未执行该工具或未能取得结果：{failure}"),
        ));
    }
}

impl<P: ModelProvider> Orchestrator<P> {
    pub(crate) async fn execute_lane(
        &mut self,
        lane_id: &str,
        input: &str,
        target: Option<&ProposalTarget>,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        self.execute_lane_as("default", lane_id, input, target, on_event)
            .await
    }

    pub(super) async fn execute_lane_as(
        &mut self,
        lane_type: &str,
        lane_id: &str,
        input: &str,
        target: Option<&ProposalTarget>,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        let profile = self
            .lane_profiles
            .get(lane_type)
            .cloned()
            .unwrap_or_default();
        let lane_skills = match (&self.skills, &profile.skills) {
            (Some(registry), Some(allowed)) => Some(Arc::new(registry.scoped(allowed)?)),
            (Some(registry), None) => Some(Arc::clone(registry)),
            (None, Some(_)) => bail!("Lane 类型 {lane_type} 配置了 Skill，但宿主未启用 Skill"),
            (None, None) => None,
        };
        let lane_tools = if profile.skills.is_some() || profile.mcp.is_some() {
            Arc::new(
                self.tools
                    .scoped_for_lane(profile.mcp.as_deref(), lane_skills.clone())?,
            )
        } else {
            Arc::clone(&self.tools)
        };
        let _execution = self.lane_locks.lock(lane_id).await;
        let _lease = self
            .store
            .acquire_lane_lease(lane_id, std::time::Duration::from_secs(300))?;
        let objective = self
            .store
            .list_lanes()?
            .into_iter()
            .find(|lane| lane.id == lane_id)
            .map(|lane| lane.objective)
            .with_context(|| format!("执行 Lane 不存在：{lane_id}"))?;
        let mut messages = self.store.lane_messages(lane_id)?;
        let catalog = lane_skills
            .as_ref()
            .map(|skills| skills.catalog_prompt())
            .filter(|catalog| !catalog.is_empty())
            .unwrap_or_else(|| "（当前没有可用 Skill）".to_owned());
        let target_line = target
            .map(|target| {
                format!(
                    "当前确认目标版本：v{}；目标哈希：{}。",
                    target.version, target.content_hash
                )
            })
            .unwrap_or_else(|| "当前没有显式目标版本。".to_owned());
        let project_prompt = self
            .project_prompt()
            .await?
            .unwrap_or_else(|| "未提供项目根目录；需要项目事实时使用受控工具读取。".to_owned());
        let system_prompt = lane_role::execution_prompt_with_custom(
            profile.role,
            profile.prompt.as_deref(),
            &objective,
            &target_line,
            &catalog,
            &project_prompt,
        );

        // 每次注入目标和最新目录，修复前已丢失历史的失败 Lane 也能按原目标恢复。
        let system_injected =
            messages.first().map(|message| message.role.as_str()) != Some("system");
        if system_injected {
            messages.insert(0, Message::text("system", system_prompt));
        } else {
            messages[0].content = Some(system_prompt);
        }

        let tool_context = ToolContext::default();
        if let Some(skills) = &lane_skills {
            let automatic = skills.automatic_for_task(input)?;
            for skill in automatic {
                debug!(skill = %skill.summary.name, "宿主自动加载工程 Skill");
                tool_context.record_skill_use(&skill.summary.name);
                messages.push(Message::text(
                    "system",
                    format!(
                        "宿主已根据当前任务自动加载 Skill：{}\n{}",
                        skill.summary.name, skill.instructions
                    ),
                ));
            }
        }

        let checkpoint = messages.len();
        let user = Message::text("user", input);
        self.store.append_lane_message(lane_id, &user)?;
        messages.push(user);

        let work_item = start_work_item(&mut self.store, lane_id, input, target)?;
        on_event(StreamEvent::WorkItem {
            work_item_id: work_item.id.clone(),
            role: format!("{:?}", profile.role).to_lowercase(),
        });
        // Worker 回答先交给主 Agent 验收；只转发阶段和工具状态，不展示原始文本。
        let limits = self.limits;
        let result = run_agent_with_context_and_stream_events(
            self.provider_for(ModelRole::Worker),
            &mut messages,
            &lane_tools,
            limits,
            tool_context.clone(),
            &mut |event| {
                if matches!(
                    &event,
                    StreamEvent::Stage(_)
                        | StreamEvent::ModelStarted
                        | StreamEvent::ModelFinished { .. }
                        | StreamEvent::ToolStarted { .. }
                        | StreamEvent::ToolFinished { .. }
                        | StreamEvent::ModelAttempt { .. }
                        | StreamEvent::ModelMeasured { .. }
                        | StreamEvent::ModelFailed { .. }
                        | StreamEvent::WorkItem { .. }
                ) {
                    on_event(event);
                }
            },
        )
        .await;
        let skills_used = tool_context.skills_used();

        let answer = match result {
            Ok(answer) => answer,
            Err(error) => {
                let failure_text = format!("{error:#}");
                self.store.transition_work_item(
                    &work_item.id,
                    work_item.version,
                    WorkStatus::Failed,
                )?;
                if let Err(record_error) = self
                    .store
                    .record_work_item_skills(&work_item.id, &skills_used)
                {
                    warn!(work_item_id = %work_item.id, error = %format!("{record_error:#}"), "失败工作单 Skill 记录失败");
                }

                repair_unanswered_tool_calls(&mut messages, &failure_text);
                messages.push(Message::text(
                    "user",
                    format!(
                        "宿主失败记录：上一轮执行失败：{failure_text}。\
                         后续用户要求继续时，应利用此记录之前的对话和工具结果从失败处恢复，\
                         不要重新开始目标，也不要重复已经成功的工具操作。"
                    ),
                ));
                for message in &messages[checkpoint + 1..] {
                    self.store.append_lane_message(lane_id, message)?;
                }
                let summary = format!(
                    "上一轮执行失败：{}。失败现场已保留，可以在当前 Lane 继续。",
                    failure_text.chars().take(300).collect::<String>()
                );
                if let Err(summary_error) = self.store.update_lane_summary(lane_id, &summary) {
                    warn!(lane_id, error = %format!("{summary_error:#}"), "失败 Lane 摘要更新失败");
                }
                return Err(error);
            }
        };

        let finalized = (|| -> anyhow::Result<WorkItem> {
            let evidence = turn_evidence(lane_id, &messages[checkpoint + 1..])?;
            self.store.commit_lane_turn(LaneTurnCommit {
                lane_id,
                work_item_id: &work_item.id,
                expected_version: work_item.version,
                messages: &messages[checkpoint + 1..],
                evidence: &evidence,
                skills: &skills_used,
                result: serde_json::json!({"answer": answer, "skills_used": skills_used}),
            })
        })();

        if let Err(error) = finalized {
            // commit_lane_turn 要么全部成功，要么完全回滚，不做破坏性二次清理。
            let _ = self.store.transition_work_item(
                &work_item.id,
                work_item.version,
                WorkStatus::Failed,
            );
            return Err(error);
        }

        let used_tools = messages[checkpoint + 1..].iter().any(|message| {
            message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty())
        });

        let final_answer = if used_tools {
            self.verify_lane_result(lane_id, input, &work_item, &answer, &tool_context, on_event)
                .await
        } else {
            on_event(StreamEvent::Text(answer.clone()));
            answer
        };

        // 自动验收可能在初始提交后新增 code-review 使用记录。
        let skills_used = tool_context.skills_used();
        if let Err(record_error) = self
            .store
            .record_work_item_skills(&work_item.id, &skills_used)
        {
            warn!(work_item_id = %work_item.id, error = %format!("{record_error:#}"), "验收 Skill 使用记录失败");
        }

        let summary = final_answer.chars().take(500).collect::<String>();
        if let Err(error) = self.store.update_lane_summary(lane_id, &summary) {
            // 工作已完成，摘要只是索引优化，不能把真实成功反转为失败。
            warn!(error = %format!("{error:#}"), "Lane 摘要更新失败");
        }

        let work_item = self.store.work_item(&work_item.id)?;
        Ok((final_answer, work_item))
    }
}
