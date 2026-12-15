//! 主 Agent 的路由、讨论、规划和验收流程。

use super::*;

/// 主 Agent 的内部路由选择，不要求用户理解或管理 Lane。
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum RouteAction {
    Direct,
    Continue,
    New,
}

#[derive(Debug, Deserialize)]
pub(super) struct RouteDecision {
    pub(super) action: RouteAction,
    pub(super) lane_id: Option<String>,
    pub(super) objective: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub(super) enum ConfirmationDecision {
    Confirm,
    Discuss,
    Reject,
    Postpone,
    NewTopic,
    Unclear,
}

impl<P: ModelProvider> Orchestrator<P> {
    pub(super) async fn continue_pending_discussion(
        &mut self,
        proposal: &ProposalRecord,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        on_event(StreamEvent::Stage(ExecutionStage::Discussing));
        let discussion = self.store.discussion(&proposal.discussion_id)?;
        self.store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::UserInput,
                title: "用户补充讨论".to_owned(),
                facts: vec![format!("用户补充：{input}")],
                content: input.to_owned(),
                sources: vec!["user_input".to_owned(), "discussion".to_owned()],
                open_questions: Vec::new(),
            },
        )?;

        let notes = self.store.notes_for_discussion(&discussion.id)?;
        let notes_text = notes
            .iter()
            .map(|note| format!("v{}: {}", note.version, note.content))
            .collect::<Vec<_>>()
            .join("\n");

        let mut messages = vec![Message::text("system", main_role::DISCUSSION_PROMPT)];
        messages.extend_from_slice(history);
        append_runtime_observation(&mut messages);
        messages.push(Message::text(
            "user",
            format!(
                "当前提案主题：{}\n用户最新输入：{}\n已有讨论笔记：\n{}",
                discussion.topic, input, notes_text
            ),
        ));

        let reply = self
            .provider_for(ModelRole::Main)
            .complete_streaming(&messages, &[], on_event)
            .await?;
        let answer = reply.content.context("提案讨论没有返回文本")?;

        // 同时保存用户补充和助手回答，后续确认可沿用到最新讨论。
        self.store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::AssistantAnalysis,
                title: "提案讨论与方案说明".to_owned(),
                facts: vec![format!("助手分析：{answer}")],
                content: answer.clone(),
                sources: vec!["assistant".to_owned(), "discussion".to_owned()],
                open_questions: Vec::new(),
            },
        )?;
        if matches!(proposal.action, ProposalAction::NewLane) && self.vertical_slicing {
            let plan = self
                .build_task_plan(
                    &discussion.topic,
                    &format!("最新用户补充：{input}\n已有讨论笔记：\n{notes_text}"),
                    on_event,
                )
                .await?;
            self.store.add_structured_note(
                &discussion.id,
                crate::discussion::NewNote {
                    kind: crate::discussion::NoteKind::AssistantAnalysis,
                    title: PLAN_NOTE_TITLE.to_owned(),
                    facts: plan.facts.clone(),
                    content: serde_json::to_string_pretty(&plan)?,
                    sources: vec!["planning_tools".to_owned(), "project_model".to_owned()],
                    open_questions: plan.unknowns.clone(),
                },
            )?;
        }
        self.store.renew_proposal(
            &proposal.id,
            Some(chrono::Utc::now() + chrono::Duration::minutes(10)),
        )?;
        self.store.refresh_proposal_target(&proposal.id)?;

        Ok(OrchestratorResult {
            answer,
            lane_id: None,
        })
    }

    pub(super) async fn classify_confirmation(
        &mut self,
        proposal: &ProposalRecord,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<ConfirmationDecision> {
        let mut messages = vec![Message::text("system", main_role::CONFIRMATION_PROMPT)];
        messages.extend_from_slice(history);
        append_runtime_observation(&mut messages);
        messages.push(Message::text(
            "user",
            format!(
                "提案动作：{}；任务类型：{}；用户输入：{}",
                match proposal.action {
                    ProposalAction::NewLane => "新建 Lane",
                    ProposalAction::ContinueLane => "继续已有 Lane",
                },
                proposal.task_class,
                input
            ),
        ));

        let reply = self
            .provider_for(ModelRole::Main)
            .complete_streaming(&messages, &[], &mut |event| {
                if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                    on_event(event);
                }
            })
            .await?;
        let content = reply.content.context("确认意图分析没有返回文本")?;
        let decision = match parse_confirmation_decision(&content) {
            Ok(decision) => decision,
            Err(first_error) => {
                warn!(error = %format!("{first_error:#}"), proposal_id = %proposal.id, "确认意图协议无效，进行一次紧凑 JSON 修复");
                messages.push(Message::text("assistant", content));
                messages.push(Message::text(
                    "user",
                    format!(
                        "上次确认意图输出未通过解析，实际错误：{first_error:#}。只修复该错误，\
                         只返回一个完整、紧凑的确认意图 JSON，不要 Markdown、解释或代码块。\
                         无法确定时必须返回 unclear，不得猜测为 confirm。"
                    ),
                ));
                let repaired = self
                    .provider_for(ModelRole::Main)
                    .complete_streaming(&messages, &[], &mut |event| {
                        if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                            on_event(event);
                        }
                    })
                    .await?;
                let repaired = repaired.content.context("确认意图修复没有返回文本")?;
                parse_confirmation_decision(&repaired).context("确认意图修复后仍不是有效 JSON")?
            }
        };
        debug!(proposal_id = %proposal.id, decision = ?decision, "用户确认意图分析完成");
        Ok(decision)
    }

    pub(super) async fn build_task_plan(
        &mut self,
        objective: &str,
        input: &str,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<TaskPlan> {
        on_event(StreamEvent::Stage(ExecutionStage::Planning));
        let project_prompt = self.project_prompt().await?.unwrap_or_default();
        let available_lane_types = std::iter::once("default".to_owned())
            .chain(
                self.lane_profiles
                    .keys()
                    .filter(|name| name.as_str() != "default")
                    .cloned(),
            )
            .collect::<Vec<_>>();
        let planning_tools = Arc::new(self.tools.scoped_for_planning()?);
        let skills = self
            .skills
            .as_ref()
            .map(|skills| skills.summaries())
            .unwrap_or_default()
            .into_iter()
            .map(|skill| {
                serde_json::json!({
                    "name": skill.name,
                    "description": skill.description,
                })
            })
            .collect::<Vec<_>>();
        let lane_profiles = self
            .lane_profiles
            .iter()
            .map(|(name, profile)| {
                serde_json::json!({
                    "name": name,
                    "role": format!("{:?}", profile.role),
                    "skills": profile.skills,
                    "mcp": profile.mcp,
                })
            })
            .collect::<Vec<_>>();
        let executable_inventory =
            capabilities(&["ffmpeg", "ffprobe", "python3", "node", "npm", "rg", "chafa"]);
        let mut messages = vec![
            Message::text("system", main_role::TASK_PLANNER_PROMPT),
            Message::text(
                "user",
                serde_json::json!({
                    "objective": objective,
                    "execution_input": input,
                    "project_model": project_prompt,
                    "available_lane_types": available_lane_types,
                    "lane_profiles": lane_profiles,
                    "capability_inventory": {
                        "registered_tools": self.tools.definitions(),
                        "planning_tools": planning_tools.definitions(),
                        "skills": skills,
                        "executables": executable_inventory,
                    },
                })
                .to_string(),
            ),
        ];
        if let Some(registry) = &self.skills {
            for skill in registry.automatic_for_task(input)? {
                messages.push(Message::text(
                    "system",
                    format!(
                        "宿主已根据规划任务自动加载 Skill：{}\n{}",
                        skill.summary.name, skill.instructions
                    ),
                ));
            }
        }
        let limits = AgentLimits {
            max_steps: 8,
            max_tool_calls: 12,
            ..self.limits
        };
        let answer = run_agent_with_context_and_stream_events(
            self.provider_for(ModelRole::Planning),
            &mut messages,
            &planning_tools,
            limits,
            ToolContext::default(),
            &mut |event| {
                if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                    on_event(event);
                }
            },
        )
        .await?;
        let parse = |raw: &str| {
            let json = extract_json_object(raw.trim()).unwrap_or(raw.trim());
            let plan: TaskPlan = serde_json::from_str(json).context("结构化规划不是有效 JSON")?;
            plan.validate()?;
            Ok::<TaskPlan, anyhow::Error>(plan)
        };
        let plan = match parse(&answer) {
            Ok(plan) => plan,
            Err(first_error) => {
                warn!(error = %format!("{first_error:#}"), "结构化规划无效，进行一次紧凑 JSON 修复");
                messages.push(Message::text("assistant", answer));
                messages.push(Message::text(
                    "user",
                    format!(
                        "上次输出未通过 JSON 解析或宿主校验，实际错误：{first_error:#}。\
                         只修复上述错误并保留其他合法内容，不要更换任务。\
                         只返回一个完整、紧凑的 TaskPlan JSON，不要 Markdown、解释或代码块；\
                         test 验收必须同时包含 program 和 args，且只能使用宿主支持的测试形式：\
                         cargo test、go test ./...、npm test、npm run test、\
                         npm run test:unit、npm run test:integration、pytest、python -m pytest；\
                         例如 {{\"type\":\"test\",\"program\":\"python3\",\"args\":[\"-m\",\"pytest\",\"-q\"]}}。\
                         不得使用 shell、bash、sh 或其他程序代替测试；\
                         同一切片的 inputs 和 outputs 不得包含同一路径，修改已有文件时通常 inputs=[]；\
                         artifact 必须包含 path 和 min_bytes；media 必须包含 path、width、height、\
                         min_duration_ms、max_duration_ms、require_audio。\
                         总长度不超过 3000 字符，facts/unknowns/capability_gaps/risks 各不超过 3 条，\
                         备选方案不超过 2 个，切片不超过 4 个，每条文字保持简短。"
                    ),
                ));
                let reply = self
                    .provider_for(ModelRole::Planning)
                    .complete_streaming(&messages, &[], &mut |event| {
                        if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                            on_event(event);
                        }
                    })
                    .await?;
                let repaired = reply.content.context("规划修复没有返回文本")?;
                parse(&repaired).context("结构化规划修复后仍不是有效 JSON")?
            }
        };
        Ok(plan)
    }

    pub(super) async fn plan_vertical_slices(
        &mut self,
        target: &ProposalTarget,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<SlicePlan> {
        let proposal = self.store.proposal(&target.proposal_id)?;
        let notes = self.store.notes_for_discussion(&proposal.discussion_id)?;
        if let Some(note) = notes
            .iter()
            .rev()
            .find(|note| note.title == PLAN_NOTE_TITLE)
        {
            let plan: TaskPlan =
                serde_json::from_str(&note.content).context("讨论中的结构化规划无法解析")?;
            plan.validate()?;
            return SlicePlan::new_with_budget(plan.slices, plan.execution_budget);
        }

        on_event(StreamEvent::Stage(ExecutionStage::Planning));
        let project_prompt = self.project_prompt().await?.unwrap_or_default();
        let available_lane_types = std::iter::once("default".to_owned())
            .chain(
                self.lane_profiles
                    .keys()
                    .filter(|name| name.as_str() != "default")
                    .cloned(),
            )
            .collect::<Vec<_>>();
        let mut messages = vec![
            Message::text("system", main_role::SLICE_PLANNER_PROMPT),
            Message::text(
                "user",
                serde_json::json!({
                    "objective": target.objective,
                    "execution_input": target.execution_input,
                    "target_version": target.version,
                    "project_model": project_prompt,
                    "available_lane_types": available_lane_types,
                })
                .to_string(),
            ),
        ];
        append_runtime_observation(&mut messages);
        let reply = self
            .provider_for(ModelRole::Planning)
            .complete_streaming(&messages, &[], &mut |event| {
                if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                    on_event(event);
                }
            })
            .await?;
        let content = reply.content.context("垂直切片规划没有返回内容")?;
        match parse_slice_plan(&content) {
            Ok(plan) => {
                debug!(slice_count = plan.slices().len(), "垂直切片规划完成");
                Ok(plan)
            }
            Err(error) => {
                // 规划协议失败时仍交付完整功能，不让格式问题阻塞工程执行。
                warn!(error = %format!("{error:#}"), "切片规划无效，降级为单个完整切片");
                Ok(SlicePlan::single(
                    &target.objective,
                    &target.execution_input,
                ))
            }
        }
    }

    pub(super) async fn verify_lane_result(
        &mut self,
        lane_id: &str,
        input: &str,
        work_item: &WorkItem,
        worker_answer: &str,
        tool_context: &ToolContext,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> String {
        on_event(StreamEvent::Stage(ExecutionStage::Verifying));
        let review_discipline = self
            .skills
            .as_ref()
            .and_then(|skills| skills.load_for_model("code-review").ok())
            .map(|skill| {
                tool_context.record_skill_use("code-review");
                format!("\n自动加载 code-review Skill：\n{}", skill.instructions)
            })
            .unwrap_or_default();
        let verification = async {
            let completed = self.store.work_item(&work_item.id)?;
            if completed.status != WorkStatus::Succeeded {
                bail!("工作单尚未成功完成，不能验收");
            }

            let evidence = self.store.evidence_for_work_item(&work_item.id)?;
            let evidence_json = evidence
                .iter()
                .map(|record| {
                    serde_json::json!({
                        "kind": record.kind,
                        "artifact_location": record.artifact_location,
                        "content_hash": record.content_hash,
                        "description": record.description,
                    })
                })
                .collect::<Vec<_>>();

            let tool_outputs = self
                .store
                .lane_messages(lane_id)?
                .into_iter()
                .filter(|message| message.role == "tool")
                .map(|message| {
                    serde_json::json!({
                        "tool_call_id": message.tool_call_id,
                        "content": message
                            .content
                            .as_deref()
                            .unwrap_or_default()
                            .chars()
                            .take(4_000)
                            .collect::<String>(),
                    })
                })
                .collect::<Vec<_>>();

            let mut messages = vec![
                Message::text("system", main_role::verification_prompt(&review_discipline)),
                Message::text(
                    "user",
                    serde_json::json!({
                        "lane_id": lane_id,
                        "user_input": input,
                        "worker_answer": worker_answer,
                        "work_status": completed.status.as_str(),
                        "work_input": completed.input,
                        "work_result": completed.result,
                        "evidence": evidence_json,
                        "tool_outputs": tool_outputs,
                    })
                    .to_string(),
                ),
            ];
            append_runtime_observation(&mut messages);

            let reply = self
                .provider_for(ModelRole::Verifier)
                .complete_streaming(&messages, &[], on_event)
                .await?;
            reply.content.context("主 Agent 验收没有返回文本")
        }
        .await;

        match verification {
            Ok(answer) => {
                debug!(
                    work_item_id = %work_item.id,
                    worker_answer_bytes = worker_answer.len(),
                    verified_answer_bytes = answer.len(),
                    "主 Agent 证据验收完成"
                );
                answer
            }
            Err(error) => {
                warn!(error = %format!("{error:#}"), "主 Agent 验收失败，返回明确标记的原始结果");
                let fallback =
                    format!("{worker_answer}\n\n（主 Agent 复核不可用，以上结果未经二次验收。）");
                on_event(StreamEvent::Text(fallback.clone()));
                fallback
            }
        }
    }
    pub(super) async fn route(
        &mut self,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<RouteDecision> {
        let lanes = self.store.ensure_fresh_lane_summaries()?;
        debug!(
            input_chars = input.chars().count(),
            available_lanes = lanes.len(),
            "主 Agent 开始路由"
        );
        let lane_json = serde_json::to_string(&serde_json::json!({
            "lanes": lanes.iter().map(|lane| serde_json::json!({
                "id": lane.id,
                "objective": lane.objective,
                "summary": lane.summary,
                "latest_work_status": lane.latest_work_status.map(|status| status.as_str()),
                "updated_at": lane.updated_at.to_rfc3339(),
            })).collect::<Vec<_>>()
        }))?;

        let mut messages = vec![Message::text("system", main_role::ROUTER_PROMPT)];
        messages.extend_from_slice(history);
        append_runtime_observation(&mut messages);
        messages.push(Message::text(
            "user",
            format!("用户输入：\n{input}\n\n可用 Lane：\n{lane_json}"),
        ));

        let reply = self
            .provider_for(ModelRole::Main)
            .complete_streaming(&messages, &[], &mut |event| {
                if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                    on_event(event);
                }
            })
            .await?;
        let content = reply.content.context("路由器没有返回文本")?;
        let decision = match parse_route(&content) {
            Ok(decision) => decision,
            Err(first_error) => {
                warn!(error = %format!("{first_error:#}"), "路由协议无效，进行一次紧凑 JSON 修复");
                messages.push(Message::text("assistant", content));
                messages.push(Message::text(
                    "user",
                    format!(
                        "上次路由输出未通过解析，实际错误：{first_error:#}。只修复该错误，\
                         只返回一个完整、紧凑的路由 JSON，不要 Markdown、解释或代码块。"
                    ),
                ));
                let repaired = self
                    .provider_for(ModelRole::Main)
                    .complete_streaming(&messages, &[], &mut |event| {
                        if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                            on_event(event);
                        }
                    })
                    .await?;
                let repaired = repaired.content.context("路由修复没有返回文本")?;
                parse_route(&repaired).context("路由修复后仍不是有效 JSON")?
            }
        };

        debug!(
            action = ?decision.action,
            lane_id = decision.lane_id.as_deref(),
            "主 Agent 路由完成"
        );

        Ok(decision)
    }

    pub(super) async fn answer_directly(
        &mut self,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<String> {
        on_event(StreamEvent::Stage(ExecutionStage::Responding));
        let lanes = self.store.ensure_fresh_lane_summaries()?;
        let lane_json = serde_json::to_string(&serde_json::json!({
            "lanes": lanes.iter().map(|lane| serde_json::json!({
                "id": lane.id,
                "objective": lane.objective,
                "summary": lane.summary,
                "latest_work_status": lane.latest_work_status.map(|status| status.as_str()),
                "updated_at": lane.updated_at.to_rfc3339(),
            })).collect::<Vec<_>>()
        }))?;

        let mut messages = vec![Message::text("system", main_role::DIRECT_PROMPT)];
        messages.extend_from_slice(history);
        append_runtime_observation(&mut messages);
        messages.push(Message::text(
            "user",
            format!("用户输入：\n{input}\n\n相关 Lane 摘要：\n{lane_json}"),
        ));
        let reply = self
            .provider_for(ModelRole::Main)
            .complete_streaming(&messages, &[], on_event)
            .await?;
        reply.content.context("主 Agent 没有返回文本")
    }
}

pub(super) fn parse_confirmation_decision(content: &str) -> anyhow::Result<ConfirmationDecision> {
    let trimmed = content.trim();
    let json = extract_json_object(trimmed).unwrap_or(trimmed);
    serde_json::from_str(json).context("确认意图不是有效 JSON")
}

pub(super) fn parse_route(content: &str) -> anyhow::Result<RouteDecision> {
    let trimmed = content.trim();
    let without_fence = trimmed
        .strip_prefix("```json")
        .and_then(|text| text.strip_suffix("```"))
        .or_else(|| {
            trimmed
                .strip_prefix("```")
                .and_then(|text| text.strip_suffix("```"))
        })
        .unwrap_or(trimmed)
        .trim();
    let json = extract_json_object(without_fence).unwrap_or(without_fence);

    let decision: RouteDecision =
        serde_json::from_str(json).context("主 Agent 路由不是有效 JSON")?;

    if matches!(decision.action, RouteAction::Continue)
        && decision.lane_id.as_deref().unwrap_or("").is_empty()
    {
        bail!("continue 路由的 lane_id 不能为空");
    }

    Ok(decision)
}

/// 从带解释文字的响应中提取第一个完整 JSON 对象，支持字符串内的括号与转义。
fn extract_json_object(text: &str) -> Option<&str> {
    let mut start = None;
    let mut depth = 0_u32;
    let mut in_string = false;
    let mut escaped = false;

    for (index, character) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }

        match character {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return start.map(|start| &text[start..=index]);
                }
            }
            _ => {}
        }
    }

    None
}
