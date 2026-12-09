use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::{Arc, atomic::AtomicUsize},
};

use anyhow::{Context, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::{
    agent::{AgentLimits, run_agent_with_context_and_stream_events, runtime_time_message},
    background::{BackgroundEvent, BackgroundManager, BackgroundRunner, ParallelLaneRequest},
    config::LaneProfileConfig,
    discussion::{ProposalAction, ProposalRecord, ProposalTarget},
    lane::LaneExecutionLocks,
    model::{ExecutionStage, Message, ModelProvider, StreamEvent},
    project::ProjectModel,
    role::{lane as lane_role, main_agent as main_role},
    skill::SkillRegistry,
    slice::{SliceContract, SlicePlan, parse_slice_plan},
    tool::{ToolContext, ToolRegistry},
    work::{LaneTurnCommit, NewEvidence, WorkItem, WorkStatus, WorkStore},
};

/// 主 Agent 的内部路由选择，不要求用户理解或管理 Lane。
#[derive(Clone, Copy, Debug, Deserialize)]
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

#[derive(Debug, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
enum ConfirmationDecision {
    Confirm,
    Discuss,
    Reject,
    Postpone,
    NewTopic,
    Unclear,
}

#[derive(Debug)]
pub struct OrchestratorResult {
    pub answer: String,
    pub lane_id: Option<String>,
}

/// 长期对话入口：主 Agent 负责路由，Lane 保存独立上下文并运行完整工具循环。
pub struct Orchestrator<P: ModelProvider> {
    provider: P,
    store: WorkStore,
    tools: Arc<ToolRegistry>,
    limits: AgentLimits,
    skills: Option<Arc<SkillRegistry>>,
    project_root: Option<PathBuf>,
    vertical_slicing: bool,
    lane_profiles: BTreeMap<String, LaneProfileConfig>,
    lane_locks: LaneExecutionLocks,
    background: Option<Box<dyn BackgroundRunner>>,
}

impl<P: ModelProvider> Orchestrator<P> {
    pub fn new(provider: P, store: WorkStore) -> Self {
        Self::with_tools(provider, store, Arc::new(ToolRegistry::new()))
    }

    pub fn with_tools(provider: P, store: WorkStore, tools: Arc<ToolRegistry>) -> Self {
        Self {
            provider,
            store,
            tools,
            limits: AgentLimits::default(),
            skills: None,
            project_root: None,
            vertical_slicing: false,
            lane_profiles: BTreeMap::new(),
            lane_locks: LaneExecutionLocks::default(),
            background: None,
        }
    }

    pub fn with_limits(
        provider: P,
        store: WorkStore,
        tools: Arc<ToolRegistry>,
        limits: AgentLimits,
    ) -> Self {
        let mut orchestrator = Self::with_tools(provider, store, tools);
        orchestrator.limits = limits;
        orchestrator
    }

    pub fn with_skill_registry(mut self, skills: Arc<SkillRegistry>) -> Self {
        self.skills = Some(skills);
        self
    }

    pub fn with_project_root(mut self, root: PathBuf) -> Self {
        self.project_root = Some(root);
        self
    }

    pub fn with_vertical_slicing(mut self, enabled: bool) -> Self {
        self.vertical_slicing = enabled;
        self
    }

    pub fn with_lane_profiles(mut self, profiles: BTreeMap<String, LaneProfileConfig>) -> Self {
        self.lane_profiles = profiles;
        self
    }

    pub fn with_lane_locks(mut self, locks: LaneExecutionLocks) -> Self {
        self.lane_locks = locks;
        self
    }

    pub fn store(&self) -> &WorkStore {
        &self.store
    }

    /// 切换 Session 时替换工作存储，Provider、工具注册表和后台事件通道保持复用。
    pub fn replace_store(&mut self, store: WorkStore) {
        if let Some(background) = self.background.as_mut() {
            background.set_work_db(store.path().to_path_buf());
        }
        self.store = store;
    }

    /// 启用后台 Lane 执行，并取出完成事件接收器。
    pub fn enable_background(&mut self) -> tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>
    where
        P: Clone + Send + 'static,
    {
        let mut manager =
            BackgroundManager::new(self.provider.clone(), &self.store, Arc::clone(&self.tools))
                .with_limits(self.limits)
                .with_vertical_slicing(self.vertical_slicing)
                .with_lane_profiles(self.lane_profiles.clone())
                .with_lane_locks(self.lane_locks.clone());
        if let Some(skills) = &self.skills {
            manager = manager.with_skills(Arc::clone(skills));
        }
        if let Some(root) = &self.project_root {
            manager = manager.with_project_root(root.clone());
        }
        let receiver = manager.take_receiver();
        self.background = Some(Box::new(manager));

        receiver.expect("后台接收器只应被取出一次")
    }

    pub fn background_activity(&self) -> Option<Arc<AtomicUsize>> {
        self.background
            .as_ref()
            .map(|background| background.activity())
    }

    pub async fn handle(&mut self, input: &str) -> anyhow::Result<OrchestratorResult> {
        self.handle_with_events(input, &mut |_| {}).await
    }

    pub async fn handle_with_events(
        &mut self,
        input: &str,
        on_event: &mut dyn FnMut(&str),
    ) -> anyhow::Result<OrchestratorResult> {
        self.handle_with_stream_events(input, &mut |event| match event {
            StreamEvent::Text(text) => on_event(&text),
            StreamEvent::Finished => on_event("\n"),
            StreamEvent::Stage(_)
            | StreamEvent::ModelStarted
            | StreamEvent::ModelFinished { .. }
            | StreamEvent::ToolStarted { .. }
            | StreamEvent::ToolFinished { .. } => {}
        })
        .await
    }

    pub async fn handle_with_stream_events(
        &mut self,
        input: &str,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        self.handle_with_context(input, &[], on_event).await
    }

    /// 使用主 Session 的最近对话辅助路由、确认和直接回答。
    pub async fn handle_with_context(
        &mut self,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        on_event(StreamEvent::Stage(ExecutionStage::Routing));
        if let Some(proposal) = self.store.pending_proposals()?.into_iter().next()
            && let Some(result) = self
                .handle_pending(&proposal, input, history, on_event)
                .await?
        {
            return Ok(result);
        }

        let decision = if let Some(lane_id) = self.failed_continuation_route(input)? {
            RouteDecision {
                action: RouteAction::Continue,
                lane_id: Some(lane_id),
                objective: None,
            }
        } else {
            self.route(input, history, on_event).await?
        };

        match decision.action {
            RouteAction::Direct => {
                let answer = self.answer_directly(input, history, on_event).await?;
                Ok(OrchestratorResult {
                    answer,
                    lane_id: None,
                })
            }
            RouteAction::Continue | RouteAction::New => {
                self.create_task_proposal(decision, input, on_event).await
            }
        }
    }

    fn failed_continuation_route(&self, input: &str) -> anyhow::Result<Option<String>> {
        let normalized = input
            .trim()
            .trim_matches(|character: char| {
                matches!(character, '，' | '。' | '！' | '!' | ',' | '.' | '：' | ':')
            })
            .to_ascii_lowercase();
        if !matches!(
            normalized.as_str(),
            "继续" | "请继续" | "接着做" | "继续执行" | "继续刚才的任务" | "continue" | "resume"
        ) {
            return Ok(None);
        }

        let failed = self
            .store
            .list_lanes()?
            .into_iter()
            .filter(|lane| lane.latest_work_status == Some(WorkStatus::Failed))
            .collect::<Vec<_>>();
        if failed.len() != 1 {
            return Ok(None);
        }
        let lane_id = failed[0].id.clone();
        debug!(lane_id, "明确的继续请求将恢复唯一失败 Lane");
        Ok(Some(lane_id))
    }

    async fn create_task_proposal(
        &mut self,
        decision: RouteDecision,
        input: &str,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        on_event(StreamEvent::Stage(ExecutionStage::WaitingConfirmation));
        let (action, target_lane_id, objective) = match decision.action {
            RouteAction::Continue => {
                let lane_id = decision.lane_id.context("continue 路由缺少 lane_id")?;
                let lanes = self.store.list_lanes()?;
                let lane = lanes
                    .iter()
                    .find(|lane| lane.id == lane_id)
                    .with_context(|| format!("路由选择的 Lane 不存在：{lane_id}"))?;
                (
                    ProposalAction::ContinueLane,
                    Some(lane_id),
                    lane.objective.clone(),
                )
            }
            RouteAction::New => {
                let objective = decision
                    .objective
                    .filter(|value| !value.trim().is_empty())
                    .context("new 路由缺少 objective")?;
                (ProposalAction::NewLane, None, objective)
            }
            RouteAction::Direct => unreachable!("direct 不应创建执行提案"),
        };

        let discussion = self.store.create_discussion(&objective)?;
        self.store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::UserInput,
                title: "原始用户目标".to_owned(),
                facts: vec![format!("用户希望：{input}")],
                content: input.to_owned(),
                sources: vec![
                    "user_input".to_owned(),
                    target_lane_id
                        .clone()
                        .unwrap_or_else(|| "router".to_owned()),
                ],
                open_questions: vec!["等待用户确认是否推进".to_owned()],
            },
        )?;
        let proposal = self.store.create_proposal(
            &discussion.id,
            action,
            target_lane_id,
            "unspecified",
            Some(chrono::Utc::now() + chrono::Duration::minutes(10)),
        )?;
        self.store
            .initialize_proposal_target(&proposal.id, &objective, input)?;

        let answer = format!(
            "这件事我理解为「{objective}」。请确认是否按这个方向推进；如果需要调整或不想继续，直接说明即可。"
        );
        debug!(
            proposal_id = %proposal.id,
            discussion_id = %discussion.id,
            "已创建待确认执行提案"
        );
        on_event(StreamEvent::Text(answer.clone()));

        Ok(OrchestratorResult {
            answer,
            lane_id: None,
        })
    }

    pub fn pending_proposal(&self) -> anyhow::Result<Option<ProposalRecord>> {
        Ok(self.store.pending_proposals()?.into_iter().next())
    }

    /// TUI 快捷键直接确认或拒绝提案，不再用模型解释一次确定性的按钮操作。
    pub async fn resolve_pending_proposal(
        &mut self,
        approved: bool,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        let proposal = self.pending_proposal()?.context("没有等待确认的提案")?;
        if proposal
            .expires_at
            .is_some_and(|expires| expires <= chrono::Utc::now())
        {
            self.store.pause_discussion(&proposal.discussion_id)?;
            let answer = "这项提案已过期，没有创建执行任务。".to_owned();
            on_event(StreamEvent::Text(answer.clone()));
            return Ok(OrchestratorResult {
                answer,
                lane_id: None,
            });
        }

        if approved {
            self.accept_proposal(&proposal, on_event).await
        } else {
            self.reject_proposal(&proposal, on_event)
        }
    }

    async fn handle_pending(
        &mut self,
        proposal: &ProposalRecord,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<Option<OrchestratorResult>> {
        if proposal
            .expires_at
            .is_some_and(|expires| expires <= chrono::Utc::now())
        {
            self.store.pause_discussion(&proposal.discussion_id)?;
            debug!(
                proposal_id = %proposal.id,
                "过期提案已失效，继续处理新的用户输入"
            );

            // 过期只是不再执行旧提案，不能替代或阻断当前问题的正常路由。
            return Ok(None);
        }

        on_event(StreamEvent::Stage(ExecutionStage::Confirming));
        let decision = self
            .classify_confirmation(proposal, input, history, on_event)
            .await?;
        match decision {
            ConfirmationDecision::Confirm => {
                Ok(Some(self.accept_proposal(proposal, on_event).await?))
            }
            ConfirmationDecision::Discuss => {
                let answer = self
                    .continue_pending_discussion(proposal, input, history, on_event)
                    .await?;
                Ok(Some(answer))
            }
            ConfirmationDecision::Reject => Ok(Some(self.reject_proposal(proposal, on_event)?)),
            ConfirmationDecision::Postpone => {
                self.store.pause_discussion(&proposal.discussion_id)?;
                let answer = "已保留讨论记录，暂不执行；之后可以继续讨论这个方向。".to_owned();
                on_event(StreamEvent::Text(answer.clone()));
                Ok(Some(OrchestratorResult {
                    answer,
                    lane_id: None,
                }))
            }
            ConfirmationDecision::NewTopic => {
                self.store.pause_discussion(&proposal.discussion_id)?;
                Ok(None)
            }
            ConfirmationDecision::Unclear => {
                let answer = "我还不确定你的意思。如果希望执行刚才的提案，请明确回复“确认”；否则可以拒绝或换个话题。".to_owned();
                on_event(StreamEvent::Text(answer.clone()));
                Ok(Some(OrchestratorResult {
                    answer,
                    lane_id: None,
                }))
            }
        }
    }

    async fn accept_proposal(
        &mut self,
        proposal: &ProposalRecord,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        self.store
            .confirm_proposal(&proposal.id, &proposal.content_hash)?;
        if let Some(background) = &self.background {
            background.spawn(proposal.clone())
        } else {
            self.dispatch_proposal(proposal, on_event).await
        }
    }

    fn reject_proposal(
        &mut self,
        proposal: &ProposalRecord,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        self.store.reject_proposal(&proposal.id)?;
        let answer = "已取消这项提案，没有创建执行任务。".to_owned();
        on_event(StreamEvent::Text(answer.clone()));
        Ok(OrchestratorResult {
            answer,
            lane_id: None,
        })
    }

    async fn continue_pending_discussion(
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
        messages.insert(1, runtime_time_message());
        messages.extend_from_slice(history);
        messages.push(Message::text(
            "user",
            format!(
                "当前提案主题：{}\n用户最新输入：{}\n已有讨论笔记：\n{}",
                discussion.topic, input, notes_text
            ),
        ));

        let reply = self
            .provider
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

    async fn classify_confirmation(
        &mut self,
        proposal: &ProposalRecord,
        input: &str,
        history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<ConfirmationDecision> {
        let mut messages = vec![Message::text("system", main_role::CONFIRMATION_PROMPT)];
        messages.insert(1, runtime_time_message());
        messages.extend_from_slice(history);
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
            .provider
            .complete_streaming(&messages, &[], &mut |event| {
                if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                    on_event(event);
                }
            })
            .await?;
        let content = reply.content.context("确认意图分析没有返回文本")?;
        let decision = parse_confirmation_decision(&content)?;
        debug!(proposal_id = %proposal.id, decision = ?decision, "用户确认意图分析完成");
        Ok(decision)
    }

    async fn plan_vertical_slices(
        &mut self,
        target: &ProposalTarget,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<SlicePlan> {
        on_event(StreamEvent::Stage(ExecutionStage::Planning));
        let project_prompt = self
            .project_root
            .as_ref()
            .map(|root| ProjectModel::discover(root).map(|model| model.prompt()))
            .transpose()?
            .unwrap_or_default();
        let messages = vec![
            Message::text("system", main_role::SLICE_PLANNER_PROMPT),
            runtime_time_message(),
            Message::text(
                "user",
                serde_json::json!({
                    "objective": target.objective,
                    "execution_input": target.execution_input,
                    "target_version": target.version,
                    "project_model": project_prompt,
                })
                .to_string(),
            ),
        ];
        let reply = self
            .provider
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

    fn slice_validation_failure(
        &self,
        contract: &SliceContract,
        work_item: &WorkItem,
    ) -> anyhow::Result<Option<String>> {
        let requires_test = contract.test_seam.is_some()
            || contract
                .acceptance_criteria
                .iter()
                .any(|criterion| criterion.contains("测试"));
        if !requires_test {
            return Ok(None);
        }
        let evidence = self.store.evidence_for_work_item(&work_item.id)?;
        if evidence.iter().any(|record| record.kind == "test_success") {
            return Ok(None);
        }
        Ok(Some(format!(
            "切片 {} 当前工作单缺少真实测试成功证据；请在最后一次代码修改后重新运行声明的测试，\
             历史工作单、最后修改前的测试或非最新失败结果均不能作为验收证据",
            contract.title
        )))
    }

    pub(crate) async fn execute_slice_with_repair(
        &mut self,
        lane_id: &str,
        contract: &SliceContract,
        target: Option<&ProposalTarget>,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        const MAX_ATTEMPTS: usize = 2;
        let mut feedback = None;
        for attempt in 1..=MAX_ATTEMPTS {
            let input = if let Some(feedback) = &feedback {
                format!(
                    "{}\n上一轮验收或执行未通过：{}\n请诊断根因、最小修复并重新验证。",
                    contract.execution_prompt(
                        target
                            .map(|target| target.objective.as_str())
                            .unwrap_or("当前工程目标")
                    ),
                    feedback
                )
            } else {
                contract.execution_prompt(
                    target
                        .map(|target| target.objective.as_str())
                        .unwrap_or("当前工程目标"),
                )
            };
            let execution = self
                .execute_lane_as(&contract.lane_type, lane_id, &input, target, on_event)
                .await;
            match execution {
                Ok((answer, work_item)) => {
                    let failure = self.slice_validation_failure(contract, &work_item)?;
                    match failure {
                        None => return Ok((answer, work_item)),
                        Some(failure) if attempt < MAX_ATTEMPTS => feedback = Some(failure),
                        Some(failure) => return Err(anyhow::anyhow!(failure)),
                    }
                }
                Err(error) if attempt < MAX_ATTEMPTS => {
                    feedback = Some(format!("{error:#}"));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("切片修复循环最多执行 MAX_ATTEMPTS 次")
    }

    async fn execute_vertical_plan(
        &mut self,
        proposal: &ProposalRecord,
        target: &ProposalTarget,
        plan: SlicePlan,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        let mut work_item_by_slice = std::collections::BTreeMap::new();
        for contract in plan.slices() {
            let lane = self
                .store
                .create_lane(&format!("{} / {}", target.objective, contract.title))?;
            let item = self
                .store
                .create_vertical_slice(&proposal.id, &lane.id, contract)?;
            work_item_by_slice.insert(contract.id.clone(), item.id.clone());
        }
        for contract in plan.slices() {
            let item_id = work_item_by_slice[&contract.id].clone();
            for dependency in &contract.dependencies {
                self.store
                    .add_work_item_dependency(&item_id, &work_item_by_slice[dependency])?;
            }
        }

        self.run_vertical_plan(&proposal.id, target, &[], on_event)
            .await
    }

    async fn resume_vertical_plan(
        &mut self,
        continuation_target: &ProposalTarget,
        lane_id: &str,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<Option<(String, WorkItem)>> {
        let Some((plan_id, recovered_slice_ids)) =
            self.store.retry_vertical_plan_for_lane(lane_id)?
        else {
            return Ok(None);
        };
        let original_target = self.store.proposal_target(&plan_id)?;
        let target = ProposalTarget {
            proposal_id: continuation_target.proposal_id.clone(),
            version: continuation_target.version,
            objective: original_target.objective,
            execution_input: format!(
                "{}\n\n恢复时用户补充：\n{}",
                original_target.execution_input, continuation_target.execution_input
            ),
            content_hash: continuation_target.content_hash.clone(),
            updated_at: continuation_target.updated_at,
        };
        let result = self
            .run_vertical_plan(&plan_id, &target, &recovered_slice_ids, on_event)
            .await?;
        Ok(Some(result))
    }

    fn slice_contract_for_execution(
        item: &WorkItem,
        recovered_slice_ids: &[String],
    ) -> anyhow::Result<SliceContract> {
        let mut contract: SliceContract = serde_json::from_value(item.input["contract"].clone())?;
        if recovered_slice_ids.contains(&item.id) {
            contract.execution_input = format!(
                "{}\n这是从失败工作单恢复的执行。请利用当前 Lane 已有对话、工具结果和证据，\
                 先诊断上次失败原因，不要重复已经成功的步骤，也不要另开任务。",
                contract.execution_input
            );
        }
        Ok(contract)
    }

    async fn run_vertical_plan(
        &mut self,
        plan_id: &str,
        target: &ProposalTarget,
        recovered_slice_ids: &[String],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        let existing = self.store.vertical_slice_items(plan_id)?;
        let mut answers = Vec::new();
        for item in existing
            .iter()
            .filter(|item| item.status == WorkStatus::Succeeded)
        {
            let contract = Self::slice_contract_for_execution(item, &[])?;
            if let Some(answer) = item
                .result
                .as_ref()
                .and_then(|result| result["answer"].as_str())
            {
                answers.push(format!("{}：{}", contract.title, answer));
            }
        }
        let mut last_work_item = None;
        loop {
            let items = self.store.vertical_slice_items(plan_id)?;
            if items
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
            {
                break;
            }
            if let Some(failed) = items.iter().find(|item| item.status == WorkStatus::Failed) {
                bail!("垂直切片 {} 执行失败；可从失败切片恢复", failed.id);
            }
            let frontier = self.store.vertical_slice_frontier(plan_id)?;
            if frontier.is_empty() {
                bail!("切片 DAG 没有可执行 frontier，但仍有未完成切片");
            }
            debug!(parallel_candidates = frontier.len(), "推进切片 frontier");
            if frontier.len() > 1
                && let Some(background) = self.background.as_ref()
            {
                let mut batch = Vec::new();
                for pending in frontier {
                    let contract =
                        Self::slice_contract_for_execution(&pending, recovered_slice_ids)?;
                    let running = self.store.start_work_item_by_id(&pending.id)?;
                    batch.push((contract, running));
                }
                let requests = batch
                    .iter()
                    .map(|(contract, running)| ParallelLaneRequest {
                        lane_id: running.lane_id.clone(),
                        contract: contract.clone(),
                        target: target.clone(),
                    })
                    .collect::<Vec<_>>();
                let results = background.execute_parallel(requests);
                let mut first_error = None;
                for ((contract, running), result) in batch.into_iter().zip(results) {
                    match result.result {
                        Ok((answer, agent_work_item)) => {
                            self.store.complete_work_item(
                                &running.id,
                                running.version,
                                serde_json::json!({
                                    "answer": answer,
                                    "agent_turn_id": agent_work_item.id,
                                    "slice_id": contract.id,
                                }),
                            )?;
                            answers.push(format!("{}：{}", contract.title, answer));
                            last_work_item = Some(agent_work_item);
                        }
                        Err(error) => {
                            let _ = self.store.transition_work_item(
                                &running.id,
                                running.version,
                                WorkStatus::Failed,
                            );
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                if let Some(error) = first_error {
                    return Err(anyhow::anyhow!(error));
                }
                continue;
            }
            for running in frontier {
                let lane_id = running.lane_id.clone();
                let contract = Self::slice_contract_for_execution(&running, recovered_slice_ids)?;
                let running = self.store.start_work_item_by_id(&running.id)?;
                let execution = self
                    .execute_slice_with_repair(&lane_id, &contract, Some(target), on_event)
                    .await;
                match execution {
                    Ok((answer, agent_work_item)) => {
                        self.store.complete_work_item(
                            &running.id,
                            running.version,
                            serde_json::json!({
                                "answer": answer,
                                "agent_turn_id": agent_work_item.id,
                                "slice_id": contract.id,
                            }),
                        )?;
                        answers.push(format!("{}：{}", contract.title, answer));
                        last_work_item = Some(agent_work_item);
                    }
                    Err(error) => {
                        let _ = self.store.transition_work_item(
                            &running.id,
                            running.version,
                            WorkStatus::Failed,
                        );
                        return Err(error);
                    }
                }
            }
        }
        let answer = answers.join("\n");
        let work_item = last_work_item.context("切片计划没有实际执行记录")?;
        Ok((answer, work_item))
    }

    pub async fn dispatch_proposal(
        &mut self,
        proposal: &ProposalRecord,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        on_event(StreamEvent::Stage(ExecutionStage::Working));
        let discussion = self.store.discussion(&proposal.discussion_id)?;
        let target = self.store.proposal_target(&proposal.id)?;
        let input = target.execution_input.clone();

        let (lane_id, answer, work_item) = match proposal.action {
            ProposalAction::NewLane => {
                if self.vertical_slicing {
                    let plan = self.plan_vertical_slices(&target, on_event).await?;
                    let (answer, work_item) = self
                        .execute_vertical_plan(proposal, &target, plan, on_event)
                        .await?;
                    (work_item.lane_id.clone(), answer, work_item)
                } else {
                    let lane = self.store.create_lane(&discussion.topic)?;
                    let (answer, work_item) = self
                        .execute_lane(&lane.id, &input, Some(&target), on_event)
                        .await?;
                    (lane.id, answer, work_item)
                }
            }
            ProposalAction::ContinueLane => {
                let lane_id = proposal
                    .target_lane_id
                    .clone()
                    .context("继续提案缺少目标 Lane")?;
                if let Some((answer, work_item)) = self
                    .resume_vertical_plan(&target, &lane_id, on_event)
                    .await?
                {
                    let result_lane_id = work_item.lane_id.clone();
                    (result_lane_id, answer, work_item)
                } else {
                    let (answer, work_item) = self
                        .execute_lane(&lane_id, &input, Some(&target), on_event)
                        .await?;
                    (lane_id, answer, work_item)
                }
            }
        };

        let evidence = self.store.evidence_for_work_item(&work_item.id)?;
        let mut facts = vec![
            format!(
                "工作单 {} 状态：{}",
                work_item.id,
                work_item.status.as_str()
            ),
            format!("执行结果：{answer}"),
        ];
        facts.extend(
            evidence
                .iter()
                .map(|record| format!("证据：{}（{}）", record.description, record.content_hash)),
        );
        let skills_used = self.store.work_item_skills(&work_item.id)?;
        if !skills_used.is_empty() {
            facts.push(format!("使用 Skill：{}", skills_used.join("、")));
        }

        self.store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::ExecutionSummary,
                title: "执行结果与证据".to_owned(),
                facts,
                content: answer.clone(),
                sources: vec![
                    format!("work_item:{}", work_item.id),
                    format!("lane:{lane_id}"),
                ],
                open_questions: Vec::new(),
            },
        )?;

        let summary = format!(
            "提案 {} 已确认并执行。结果摘要：{}",
            proposal.id,
            answer.chars().take(300).collect::<String>()
        );
        if let Err(error) = self.store.compact_discussion(&discussion.id, &summary) {
            warn!(error = %format!("{error:#}"), "讨论归档失败");
        }

        Ok(OrchestratorResult {
            answer,
            lane_id: Some(lane_id),
        })
    }

    async fn route(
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
        messages.insert(1, runtime_time_message());
        messages.extend_from_slice(history);
        messages.push(Message::text(
            "user",
            format!("用户输入：\n{input}\n\n可用 Lane：\n{lane_json}"),
        ));

        let reply = self
            .provider
            .complete_streaming(&messages, &[], &mut |event| {
                if !matches!(&event, StreamEvent::Text(_) | StreamEvent::Finished) {
                    on_event(event);
                }
            })
            .await?;
        let content = reply.content.context("路由器没有返回文本")?;
        let decision = parse_route(&content)?;

        debug!(
            action = ?decision.action,
            lane_id = decision.lane_id.as_deref(),
            "主 Agent 路由完成"
        );

        Ok(decision)
    }

    async fn answer_directly(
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
        messages.insert(1, runtime_time_message());
        messages.extend_from_slice(history);
        messages.push(Message::text(
            "user",
            format!("用户输入：\n{input}\n\n相关 Lane 摘要：\n{lane_json}"),
        ));
        let reply = self
            .provider
            .complete_streaming(&messages, &[], on_event)
            .await?;
        reply.content.context("主 Agent 没有返回文本")
    }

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

    async fn execute_lane_as(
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
            .project_root
            .as_ref()
            .map(|root| ProjectModel::discover(root).map(|model| model.prompt()))
            .transpose()?
            .unwrap_or_else(|| "未提供项目根目录；需要项目事实时使用受控工具读取。".to_owned());
        let system_prompt = lane_role::execution_prompt_for_role(
            profile.role,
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
        // Worker 回答先交给主 Agent 验收；只转发阶段和工具状态，不展示原始文本。
        let result = run_agent_with_context_and_stream_events(
            &mut self.provider,
            &mut messages,
            &lane_tools,
            self.limits,
            tool_context.clone(),
            &mut |event| {
                if matches!(
                    &event,
                    StreamEvent::Stage(_)
                        | StreamEvent::ModelStarted
                        | StreamEvent::ModelFinished { .. }
                        | StreamEvent::ToolStarted { .. }
                        | StreamEvent::ToolFinished { .. }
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

    async fn verify_lane_result(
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

            let messages = vec![
                Message::text("system", main_role::verification_prompt(&review_discipline)),
                runtime_time_message(),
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

            let reply = self
                .provider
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
}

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

fn start_work_item(
    store: &mut WorkStore,
    lane_id: &str,
    input: &str,
    target: Option<&ProposalTarget>,
) -> anyhow::Result<WorkItem> {
    let item = store.create_work_item(
        lane_id,
        "agent_turn",
        serde_json::json!({
            "input": input,
            "target_version": target.map(|target| target.version),
            "target_hash": target.map(|target| target.content_hash.as_str()),
        }),
    )?;
    let ready = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;

    let claimed = store.claim_work_item(
        &ready.id,
        ready.version,
        "lane-executor",
        std::time::Duration::from_secs(300),
    )?;

    debug!(
        work_item_id = %claimed.id,
        lane_id,
        input_chars = input.chars().count(),
        attempt = claimed.attempt,
        "Lane 工作单已领取"
    );

    Ok(claimed)
}

/// 从已经完成的合法消息链中提取工具结果，避免采用模型自述作为证据。
fn turn_evidence(lane_id: &str, messages: &[Message]) -> anyhow::Result<Vec<NewEvidence>> {
    let mut tool_results = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let Some(calls) = &message.tool_calls else {
            continue;
        };
        for call in calls {
            let output = messages[index + 1..]
                .iter()
                .find(|candidate| {
                    candidate.role == "tool"
                        && candidate.tool_call_id.as_deref() == Some(call.id.as_str())
                })
                .and_then(|message| message.content.as_deref())
                .with_context(|| format!("工具调用缺少结果：{}", call.id))?;
            tool_results.push((call, output));
        }
    }

    let last_mutation = tool_results
        .iter()
        .rposition(|(call, output)| is_successful_source_mutation(call, output));
    let last_test = tool_results
        .iter()
        .rposition(|(call, _)| is_cargo_test(&call.function.name, &call.function.arguments));
    let mut records = Vec::new();
    for (index, (call, output)) in tool_results.into_iter().enumerate() {
        let digest = Sha256::digest(output.as_bytes());
        records.push(NewEvidence {
            kind: ordered_tool_evidence_kind(
                &call.function.name,
                &call.function.arguments,
                output,
                index,
                last_mutation,
                last_test,
            )
            .to_owned(),
            artifact_location: format!("lane://{lane_id}/tool/{}", call.id),
            content_hash: format!("sha256:{}", hex::encode(digest)),
            description: format!(
                "工具 {} 返回 {} 字节；参数：{}",
                call.function.name,
                output.len(),
                call.function.arguments
            ),
        });
    }

    Ok(records)
}

/// 测试证据由宿主根据真实命令和进程首行退出状态分类，模型文本不能伪造。
fn tool_evidence_kind(tool_name: &str, arguments: &str, output: &str) -> &'static str {
    if !is_cargo_test(tool_name, arguments) {
        return "tool_result";
    }
    if command_succeeded(output) {
        "test_success"
    } else {
        "test_failure"
    }
}

/// 只有最后一次源码修改后的最后一次测试，才具有当前验收效力。
fn ordered_tool_evidence_kind(
    tool_name: &str,
    arguments: &str,
    output: &str,
    index: usize,
    last_mutation: Option<usize>,
    last_test: Option<usize>,
) -> &'static str {
    let kind = tool_evidence_kind(tool_name, arguments, output);
    if !matches!(kind, "test_success" | "test_failure") {
        return kind;
    }
    let is_current =
        last_test == Some(index) && last_mutation.is_none_or(|mutation| index > mutation);
    if is_current { kind } else { "test_stale" }
}

fn is_cargo_test(tool_name: &str, arguments: &str) -> bool {
    tool_name == "run_command"
        && serde_json::from_str::<serde_json::Value>(arguments)
            .ok()
            .is_some_and(|arguments| {
                arguments["program"] == "cargo" && arguments["args"][0] == "test"
            })
}

fn command_succeeded(output: &str) -> bool {
    output
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("进程退出状态："))
        .is_some_and(|status| status.trim() == "exit status: 0")
}

fn is_successful_source_mutation(call: &crate::model::ToolCall, output: &str) -> bool {
    if output.starts_with("工具执行失败：") || output.starts_with("内容未变化：") {
        return false;
    }
    match call.function.name.as_str() {
        "write_file" | "patch_file" => true,
        "run_command" => {
            if !command_succeeded(output) {
                return false;
            }
            serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                .ok()
                .is_some_and(|arguments| {
                    if arguments["program"] != "cargo" {
                        return false;
                    }
                    let empty = Vec::new();
                    let args = arguments["args"].as_array().unwrap_or(&empty);
                    match arguments["args"][0].as_str() {
                        Some("fmt") => !args.iter().any(|argument| argument == "--check"),
                        Some("clippy") => args.iter().any(|argument| argument == "--fix"),
                        _ => false,
                    }
                })
        }
        _ => false,
    }
}

fn parse_confirmation_decision(content: &str) -> anyhow::Result<ConfirmationDecision> {
    let trimmed = content.trim();
    let json = extract_json_object(trimmed).unwrap_or(trimmed);
    serde_json::from_str(json).context("确认意图不是有效 JSON")
}

fn parse_route(content: &str) -> anyhow::Result<RouteDecision> {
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crate::{
        model::{AssistantMessage, FunctionCall, ToolCall, ToolDefinition},
        tool::{
            CommandApprover, LoadSkillTool, PatchFileTool, ReadFileTool, RunCommandTool,
            WriteApprover,
        },
        work::WorkStatus,
    };

    use super::*;

    struct AllowCommands;

    impl CommandApprover for AllowCommands {
        fn approve(
            &self,
            _program: &str,
            _args: &[String],
            _working_dir: &std::path::Path,
        ) -> bool {
            true
        }
    }

    struct AllowWrites;

    impl WriteApprover for AllowWrites {
        fn approve(
            &self,
            _path: &std::path::Path,
            _existing: Option<&str>,
            _new_content: &str,
        ) -> bool {
            true
        }
    }

    struct ScriptedProvider {
        replies: VecDeque<AssistantMessage>,
        continue_lane: Option<String>,
    }

    impl ScriptedProvider {
        fn from_text(replies: Vec<&str>) -> Self {
            Self {
                replies: replies
                    .into_iter()
                    .map(|reply| AssistantMessage {
                        content: Some(reply.to_owned()),
                        tool_calls: None,
                    })
                    .collect(),
                continue_lane: None,
            }
        }
    }

    impl ModelProvider for ScriptedProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            if messages[0]
                .content
                .as_deref()
                .unwrap_or_default()
                .contains("真实意图")
            {
                return Ok(text_message(r#"{"decision":"confirm"}"#));
            }

            let mut reply = self.replies.pop_front().context("缺少测试响应")?;

            if let Some(content) = reply.content.as_mut()
                && content.contains("$LANE")
            {
                let lane = self.continue_lane.clone().expect("测试应已设置 Lane ID");
                *content = content.replace("$LANE", &lane);
            }

            Ok(reply)
        }
    }

    struct FallibleProvider {
        replies: VecDeque<anyhow::Result<AssistantMessage>>,
    }

    impl ModelProvider for FallibleProvider {
        async fn complete(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            self.replies.pop_front().context("缺少测试响应")?
        }
    }

    struct ObjectiveCheckingProvider;

    impl ModelProvider for ObjectiveCheckingProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            assert!(messages.iter().any(|message| {
                message
                    .content
                    .as_deref()
                    .is_some_and(|content| content.contains("修复前丢失的原始目标"))
            }));
            Ok(text_message("旧失败 Lane 已按原目标恢复"))
        }
    }

    struct SkillCheckingProvider {
        calls: usize,
    }

    impl ModelProvider for SkillCheckingProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            self.calls += 1;
            match self.calls {
                1 => Ok(text_message(
                    r#"{"action":"new","objective":"按 Skill 审查代码"}"#,
                )),
                2 => {
                    assert!(messages.iter().any(|message| {
                        message.role == "system"
                            && message.content.as_deref().is_some_and(|content| {
                                content.contains("code-review：审查代码变更")
                            })
                    }));
                    Ok(AssistantMessage {
                        content: None,
                        tool_calls: Some(vec![ToolCall {
                            id: "call_load_skill".to_owned(),
                            function: FunctionCall {
                                name: "load_skill".to_owned(),
                                arguments: r#"{"name":"code-review"}"#.to_owned(),
                            },
                        }]),
                    })
                }
                3 => {
                    assert!(messages.iter().any(|message| {
                        message.role == "tool"
                            && message
                                .content
                                .as_deref()
                                .is_some_and(|content| content.contains("先运行测试，再审查差异"))
                    }));
                    Ok(text_message("已按 Skill 完成审查"))
                }
                4 => {
                    assert!(messages.iter().any(|message| {
                        message.role == "system"
                            && message.content.as_deref().is_some_and(|content| {
                                content.contains("自动加载 code-review Skill")
                            })
                    }));
                    Ok(text_message("已按 Skill 完成审查"))
                }
                _ => panic!("Skill 测试不应产生额外模型请求"),
            }
        }
    }

    struct SlicePlanningProvider {
        calls: usize,
        executed: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl ModelProvider for SlicePlanningProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            self.calls += 1;
            if let Some(content) = messages
                .last()
                .and_then(|message| message.content.as_deref())
                && let Some(title) = content.strip_prefix("当前垂直切片：")
            {
                self.executed
                    .lock()
                    .expect("记录锁不可用")
                    .push(title.lines().next().unwrap_or_default().to_owned());
            }
            match self.calls {
                1 => Ok(text_message(
                    r#"{"action":"new","objective":"实现完整功能"}"#,
                )),
                2 => Ok(text_message(
                    r#"{"slices":[{"id":"a","title":"第一片","value":"最小可用行为","execution_input":"实现第一片","acceptance_criteria":["第一片验证通过"],"dependencies":[]},{"id":"b","title":"第二片","value":"扩展行为","execution_input":"实现第二片","acceptance_criteria":["第二片验证通过"],"dependencies":["a"]}]}"#,
                )),
                3 => Ok(text_message("第一片完成")),
                4 => Ok(text_message("第二片完成")),
                _ => Err(anyhow::anyhow!("切片测试不应产生额外模型请求")),
            }
        }
    }

    #[derive(Clone)]
    struct ParallelProvider {
        barrier: Arc<std::sync::Barrier>,
        started: Arc<AtomicUsize>,
    }

    impl ModelProvider for ParallelProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            let call = self
                .started
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            match call {
                1 => Ok(text_message(r#"{"action":"new","objective":"并行功能"}"#)),
                2 => Ok(text_message(
                    r#"{"slices":[{"id":"a","title":"并行第一片","value":"独立行为 A","execution_input":"实现 A","acceptance_criteria":["A 验证通过"],"dependencies":[]},{"id":"b","title":"并行第二片","value":"独立行为 B","execution_input":"实现 B","acceptance_criteria":["B 验证通过"],"dependencies":[]}]}"#,
                )),
                3 | 4 => {
                    self.barrier.wait();
                    let content = messages
                        .last()
                        .and_then(|message| message.content.as_deref())
                        .unwrap_or_default();
                    if content.contains("并行第二片") {
                        Ok(text_message("第二片并行完成"))
                    } else {
                        Ok(text_message("第一片并行完成"))
                    }
                }
                _ => Err(anyhow::anyhow!("并行测试不应产生额外模型请求")),
            }
        }
    }

    #[derive(Default)]
    struct ParallelRecoveryState {
        second_calls: usize,
        executed: Vec<String>,
    }

    #[derive(Clone)]
    struct ParallelRecoveryProvider {
        state: Arc<std::sync::Mutex<ParallelRecoveryState>>,
        worker_calls: Arc<AtomicUsize>,
        barrier: Arc<std::sync::Barrier>,
    }

    impl ModelProvider for ParallelRecoveryProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            let system = messages
                .first()
                .and_then(|message| message.content.as_deref())
                .unwrap_or_default();
            if system.contains("内部路由器") {
                return Ok(text_message(
                    r#"{"action":"new","objective":"并行恢复功能"}"#,
                ));
            }
            if system.contains("垂直切片规划器") {
                return Ok(text_message(
                    r#"{"slices":[{"id":"a","title":"并行成功片","value":"独立行为 A","execution_input":"实现 A","acceptance_criteria":["功能可用"],"dependencies":[]},{"id":"b","title":"并行失败片","value":"独立行为 B","execution_input":"实现 B","acceptance_criteria":["功能可用"],"dependencies":[]}]}"#,
                ));
            }

            let content = messages
                .last()
                .and_then(|message| message.content.as_deref())
                .unwrap_or_default();
            let second = content.contains("并行失败片");
            let second_call = {
                let mut state = self.state.lock().expect("恢复测试状态锁不可用");
                state.executed.push(if second {
                    "第二片".to_owned()
                } else {
                    "第一片".to_owned()
                });
                if second {
                    state.second_calls += 1;
                    Some(state.second_calls)
                } else {
                    None
                }
            };
            let worker_call = self
                .worker_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            if worker_call <= 2 {
                self.barrier.wait();
            }
            if let Some(second_call) = second_call {
                if second_call <= 2 {
                    return Err(anyhow::anyhow!("并行第二片第 {second_call} 次失败"));
                }
                assert!(content.contains("从失败工作单恢复"));
                return Ok(text_message("并行第二片恢复完成"));
            }
            Ok(text_message("并行第一片完成"))
        }
    }

    struct AutonomousSkillProvider;

    impl ModelProvider for AutonomousSkillProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            for skill in ["diagnosing-bugs", "tdd"] {
                assert!(messages.iter().any(|message| {
                    message.role == "system"
                        && message.content.as_deref().is_some_and(|content| {
                            content.contains(&format!("宿主已根据当前任务自动加载 Skill：{skill}"))
                        })
                }));
            }
            Ok(text_message("自主工程纪律已加载"))
        }
    }

    struct LaneProfileCheckingProvider {
        replies: VecDeque<AssistantMessage>,
    }

    impl ModelProvider for LaneProfileCheckingProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            let Some(system) = messages
                .first()
                .and_then(|message| message.content.as_deref())
            else {
                bail!("Lane 请求缺少系统提示词");
            };
            if system.contains("任务 Lane") {
                assert!(system.contains("代码审查智能体"));
                assert!(system.contains("code-review：审查代码变更"));
                assert!(!system.contains("tdd：测试驱动开发"));
                assert!(messages.iter().any(|message| {
                    message.role == "system"
                        && message.content.as_deref().is_some_and(|content| {
                            content.contains("宿主已根据当前任务自动加载 Skill：code-review")
                        })
                }));
                assert!(!messages.iter().any(|message| {
                    message.role == "system"
                        && message.content.as_deref().is_some_and(|content| {
                            content.contains("宿主已根据当前任务自动加载 Skill：tdd")
                        })
                }));
            }
            self.replies.pop_front().context("缺少 Lane 能力测试响应")
        }
    }

    struct TargetCheckingProvider {
        replies: VecDeque<AssistantMessage>,
    }

    impl ModelProvider for TargetCheckingProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            if messages.iter().any(|message| {
                message.role == "system"
                    && message
                        .content
                        .as_deref()
                        .is_some_and(|content| content.contains("任务 Lane"))
            }) {
                assert!(messages.iter().any(|message| {
                    message.role == "system"
                        && message
                            .content
                            .as_deref()
                            .is_some_and(|content| content.contains("目标版本：v2"))
                }));
                assert!(messages.iter().any(|message| {
                    message.role == "user"
                        && message.content.as_deref().is_some_and(|content| {
                            content.contains("实现配置热重载")
                                && content.contains("只更新文档，不修改代码")
                        })
                }));
            }
            self.replies.pop_front().context("缺少目标测试响应")
        }
    }

    struct ProjectCheckingProvider;

    impl ModelProvider for ProjectCheckingProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            assert!(messages.iter().any(|message| {
                message.role == "system"
                    && message.content.as_deref().is_some_and(|content| {
                        content.contains("项目实时工程模型")
                            && content.contains("cargo test")
                            && content.contains("必须保留现有行为")
                    })
            }));
            Ok(text_message("项目模型已注入"))
        }
    }

    struct GatedProvider {
        started: Arc<tokio::sync::Notify>,
        started_count: Arc<AtomicUsize>,
        release: Arc<tokio::sync::Notify>,
        answer: &'static str,
    }

    impl ModelProvider for GatedProvider {
        async fn complete(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            self.started_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.started.notify_one();
            self.release.notified().await;
            Ok(text_message(self.answer))
        }
    }

    fn tool_call_reply() -> AssistantMessage {
        AssistantMessage {
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_failure_test".to_owned(),
                function: FunctionCall {
                    name: "read_file".to_owned(),
                    arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                },
            }]),
        }
    }

    fn text_message(text: &str) -> AssistantMessage {
        AssistantMessage {
            content: Some(text.to_owned()),
            tool_calls: None,
        }
    }

    fn gate_contract() -> SliceContract {
        SliceContract {
            id: "gate".to_owned(),
            title: "真实功能".to_owned(),
            value: "可验证功能".to_owned(),
            execution_input: "实现并测试".to_owned(),
            acceptance_criteria: vec!["测试通过".to_owned()],
            test_seam: Some("cargo test".to_owned()),
            dependencies: Vec::new(),
            lane_type: "default".to_owned(),
        }
    }

    async fn propose_and_confirm<P: ModelProvider>(
        orchestrator: &mut Orchestrator<P>,
        input: &str,
    ) -> anyhow::Result<OrchestratorResult> {
        let _proposal = orchestrator.handle(input).await?;
        orchestrator.handle("确认").await
    }

    #[tokio::test]
    async fn shortcut_confirmation_dispatches_without_intent_model_request() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(
                    r#"{"action":"new","objective":"测试快捷键提案"}"#,
                )),
                Ok(text_message("快捷键确认执行完成")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);
        let _proposal = orchestrator.handle("测试快捷键提案").await?;
        assert!(orchestrator.pending_proposal()?.is_some());

        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert_eq!(result.answer, "快捷键确认执行完成");
        assert!(result.lane_id.is_some());
        assert!(orchestrator.pending_proposal()?.is_none());
        assert!(orchestrator.provider.replies.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn shortcut_rejection_cancels_without_another_model_request() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([Ok(text_message(
                r#"{"action":"new","objective":"不应执行的任务"}"#,
            ))]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);
        let _proposal = orchestrator.handle("创建任务").await?;

        let result = orchestrator
            .resolve_pending_proposal(false, &mut |_| {})
            .await?;
        assert!(result.answer.contains("已取消"));
        assert!(result.lane_id.is_none());
        assert!(orchestrator.pending_proposal()?.is_none());
        assert!(orchestrator.provider.replies.is_empty());
        Ok(())
    }

    #[test]
    fn test_evidence_requires_a_real_successful_cargo_test_result() {
        let cargo_test = r#"{"program":"cargo","args":["test"]}"#;
        assert_eq!(
            tool_evidence_kind(
                "run_command",
                cargo_test,
                "进程退出状态：exit status: 0\n--- stdout ---\ntest result: ok"
            ),
            "test_success"
        );
        assert_eq!(
            tool_evidence_kind(
                "run_command",
                cargo_test,
                "进程退出状态：exit status: 101\n进程退出状态：exit status: 0"
            ),
            "test_failure",
            "输出后文不能伪造首行真实退出状态"
        );
        assert_eq!(
            tool_evidence_kind(
                "run_command",
                r#"{"program":"cargo","args":["check"]}"#,
                "进程退出状态：exit status: 0"
            ),
            "tool_result"
        );
        assert_eq!(
            tool_evidence_kind("read_file", "{}", "进程退出状态：exit status: 0"),
            "tool_result"
        );
    }

    #[test]
    fn confirmation_parser_accepts_text_around_json() -> anyhow::Result<()> {
        let decision =
            parse_confirmation_decision("可以按这个方向执行。{\"decision\":\"confirm\"}")?;

        assert!(matches!(decision, ConfirmationDecision::Confirm));
        Ok(())
    }

    #[test]
    fn route_parser_accepts_text_around_json() -> anyhow::Result<()> {
        let decision =
            parse_route("根据当前讨论，建议如下：{\"action\":\"direct\"}。以上仅供参考。")?;

        assert!(matches!(decision.action, RouteAction::Direct));
        Ok(())
    }

    #[tokio::test]
    async fn automatically_creates_and_resumes_lanes_in_one_session() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = ScriptedProvider::from_text(vec![
            r#"{"action":"new","objective":"修复 add"}"#,
            "add 已修复并验证",
            r#"{"action":"new","objective":"增加流式输出"}"#,
            "流式输出已实现",
            r#"{"action":"continue","lane_id":"$LANE"}"#,
            "回到 add，继续补充溢出测试",
        ]);
        let mut orchestrator = Orchestrator::new(provider, store);

        let first = propose_and_confirm(&mut orchestrator, "修复 add 并运行测试").await?;
        let first_lane = first.lane_id.clone().unwrap();

        let second = propose_and_confirm(&mut orchestrator, "现在增加流式输出").await?;
        assert_ne!(first_lane, second.lane_id.clone().unwrap());

        orchestrator.provider.continue_lane = Some(first_lane.clone());
        let third =
            propose_and_confirm(&mut orchestrator, "回到刚才 add，再补一个溢出测试").await?;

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
        assert_eq!(WorkStatus::Pending.as_str(), "pending");
        Ok(())
    }

    #[tokio::test]
    async fn lane_runs_the_full_tool_loop_and_persists_it() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = ScriptedProvider {
            replies: VecDeque::from([
                AssistantMessage {
                    content: Some(r#"{"action":"new","objective":"读取项目配置"}"#.to_owned()),
                    tool_calls: None,
                },
                AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "call_lane_read".to_owned(),
                        function: FunctionCall {
                            name: "read_file".to_owned(),
                            arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                        },
                    }]),
                },
                AssistantMessage {
                    content: Some("已读取并分析 Cargo.toml".to_owned()),
                    tool_calls: None,
                },
                AssistantMessage {
                    content: Some("主 Agent 已依据 Evidence 复核读取结果".to_owned()),
                    tool_calls: None,
                },
            ]),
            continue_lane: None,
        };
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let mut orchestrator = Orchestrator::with_tools(provider, store, Arc::new(registry));

        let result = propose_and_confirm(&mut orchestrator, "读取 Cargo.toml 并总结").await?;
        assert_eq!(result.answer, "主 Agent 已依据 Evidence 复核读取结果");

        let messages = orchestrator
            .store
            .lane_messages(result.lane_id.as_deref().unwrap())?;
        let roles = messages
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>();

        assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);
        assert_eq!(messages[2].tool_call_id.as_deref(), Some("call_lane_read"));
        assert!(
            messages[2]
                .content
                .as_deref()
                .unwrap()
                .contains("[package]")
        );

        let lane_id = result.lane_id.as_deref().unwrap();
        let work_items = orchestrator.store.lane_work_items(lane_id)?;
        assert_eq!(work_items.len(), 1);
        assert_eq!(work_items[0].status, WorkStatus::Succeeded);

        let evidence = orchestrator
            .store
            .evidence_for_work_item(&work_items[0].id)?;
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].kind, "tool_result");
        assert!(evidence[0].content_hash.starts_with("sha256:"));
        assert!(evidence[0].artifact_location.contains("call_lane_read"));
        Ok(())
    }

    struct HistoryProvider {
        requests: Vec<Vec<Message>>,
    }

    impl ModelProvider for HistoryProvider {
        async fn complete(
            &mut self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            self.requests.push(messages.to_vec());
            Ok(text_message(r#"{"action":"direct"}"#))
        }
    }

    #[tokio::test]
    async fn restored_session_history_is_included_in_routing() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = HistoryProvider {
            requests: Vec::new(),
        };
        let mut orchestrator = Orchestrator::new(provider, store);
        let history = vec![
            Message::text("user", "我们之前在修复 add"),
            Message::text("assistant", "已经确认补丁和测试结果"),
        ];

        orchestrator
            .handle_with_context("继续那个任务", &history, &mut |_| {})
            .await?;

        let first_request = &orchestrator.provider.requests[0];
        assert!(
            first_request
                .iter()
                .any(|message| { message.content.as_deref() == Some("我们之前在修复 add") })
        );
        assert!(first_request.iter().any(|message| {
            message.content.as_deref() == Some("已经确认补丁和测试结果")
        }));

        let direct_request = orchestrator.provider.requests.last().unwrap();
        assert!(direct_request.iter().any(|message| {
            message
                .content
                .as_deref()
                .is_some_and(|content| content.contains("宿主观察时间"))
        }));
        Ok(())
    }

    #[tokio::test]
    async fn discussion_before_confirmation_preserves_notes_and_allows_later_execution()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"new","objective":"修复 add"}"#)),
                Ok(text_message(r#"{"decision":"discuss"}"#)),
                Ok(text_message("先比较减法改加法和边界测试，再决定是否修改。")),
                Ok(text_message(r#"{"decision":"confirm"}"#)),
                Ok(text_message("按讨论后的方案完成修复")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        orchestrator.handle("修复 add").await?;
        let discussion = orchestrator.handle("为什么先讨论再修改？").await?;
        assert!(discussion.answer.contains("边界测试"));
        assert!(orchestrator.store.list_lanes()?.is_empty());

        let pending = orchestrator.store.pending_proposals()?;
        assert_eq!(pending.len(), 1);
        let notes = orchestrator
            .store
            .notes_for_discussion(&pending[0].discussion_id)?;
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0].sources, vec!["user_input", "router"]);
        assert!(notes[1].sources.contains(&"user_input".to_owned()));
        assert!(notes[2].sources.contains(&"assistant".to_owned()));
        assert_eq!(orchestrator.store.list_discussions()?.len(), 1);

        let confirmed = orchestrator.handle("确认").await?;
        assert_eq!(confirmed.answer, "按讨论后的方案完成修复");
        assert_eq!(orchestrator.store.list_lanes()?.len(), 1);
        assert!(orchestrator.store.pending_proposals()?.is_empty());
        let messages = orchestrator
            .store
            .lane_messages(confirmed.lane_id.as_deref().unwrap())?;
        let input = messages[0].content.as_deref().unwrap_or_default();
        assert!(input.contains("修复 add"));
        assert!(input.contains("为什么先讨论再修改？"));
        assert!(input.contains("先比较减法改加法和边界测试"));
        Ok(())
    }

    #[tokio::test]
    async fn history_question_does_not_create_a_task_proposal() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"direct"}"#)),
                Ok(text_message("你之前修复了 add 并添加了输入历史功能。")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        let result = orchestrator.handle("我之前让你做了什么事?").await?;

        assert!(result.answer.contains("修复了 add"));
        assert!(result.lane_id.is_none());
        assert!(orchestrator.store.pending_proposals()?.is_empty());
        assert!(orchestrator.store.list_lanes()?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn expired_proposal_does_not_block_history_question() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("旧提案")?;
        let proposal = store.create_proposal(
            &discussion.id,
            crate::discussion::ProposalAction::NewLane,
            None,
            "code_change",
            Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
        )?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"direct"}"#)),
                Ok(text_message("历史任务回顾")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        let result = orchestrator.handle("我之前让你做了什么事?").await?;

        assert_eq!(result.answer, "历史任务回顾");
        assert!(orchestrator.store.pending_proposals()?.is_empty());
        assert_eq!(
            orchestrator.store.proposal(&proposal.id)?.status,
            crate::discussion::ProposalStatus::Expired
        );
        Ok(())
    }

    #[tokio::test]
    async fn direct_answer_does_not_create_a_lane() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = ScriptedProvider::from_text(vec![r#"{"action":"direct"}"#, "普通回答"]);
        let mut orchestrator = Orchestrator::new(provider, store);
        let mut output = String::new();

        let result = orchestrator
            .handle_with_events("你好", &mut |text| output.push_str(text))
            .await?;

        assert_eq!(result.answer, "普通回答");
        assert!(result.lane_id.is_none());
        assert_eq!(output, "普通回答\n");
        assert!(orchestrator.store.list_lanes()?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn rejected_proposal_never_creates_a_lane() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"new","objective":"不要执行"}"#)),
                Ok(text_message(r#"{"decision":"reject"}"#)),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        let proposal = orchestrator.handle("创建一个新任务").await?;
        assert!(proposal.lane_id.is_none());
        assert!(orchestrator.store.list_lanes()?.is_empty());

        let rejected = orchestrator.handle("不做了").await?;
        assert!(rejected.answer.contains("已取消"));
        assert!(orchestrator.store.list_lanes()?.is_empty());
        assert!(orchestrator.store.pending_proposals()?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn changing_topic_does_not_confirm_the_previous_proposal() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"new","objective":"原提案"}"#)),
                Ok(text_message(r#"{"decision":"new_topic"}"#)),
                Ok(text_message(r#"{"action":"direct"}"#)),
                Ok(text_message("新话题回答")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        orchestrator.handle("先提出一个任务").await?;
        let result = orchestrator.handle("换个话题聊点别的").await?;

        assert_eq!(result.answer, "新话题回答");
        assert!(result.lane_id.is_none());
        assert!(orchestrator.store.list_lanes()?.is_empty());
        assert!(orchestrator.store.pending_proposals()?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn verifier_failure_degrades_once_without_hiding_it() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"new","objective":"读取配置"}"#)),
                Ok(text_message(r#"{"decision":"confirm"}"#)),
                Ok(tool_call_reply()),
                Ok(text_message("Worker 原始回答")),
                Err(anyhow::anyhow!("验收服务不可用")),
            ]),
        };
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let mut orchestrator = Orchestrator::with_tools(provider, store, Arc::new(registry));
        let mut output = String::new();

        let _proposal = orchestrator
            .handle_with_events("读取 Cargo.toml", &mut |_| {})
            .await?;
        let result = orchestrator
            .handle_with_events("确认", &mut |text| output.push_str(text))
            .await?;

        assert!(result.answer.contains("Worker 原始回答"));
        assert!(result.answer.contains("未经二次验收"));
        assert_eq!(output.matches("Worker 原始回答").count(), 1);
        assert_eq!(output, result.answer);

        let items = orchestrator
            .store
            .lane_work_items(result.lane_id.as_deref().unwrap())?;
        assert_eq!(items[0].status, WorkStatus::Succeeded);
        assert_eq!(
            orchestrator
                .store
                .evidence_for_work_item(&items[0].id)?
                .len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn failed_lane_preserves_context_and_continue_resumes_the_same_lane() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(r#"{"action":"new","objective":"失败任务"}"#)),
                Ok(text_message(r#"{"decision":"confirm"}"#)),
                Err(anyhow::anyhow!("Worker 执行失败")),
                Ok(text_message("从失败处恢复成功")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        let _proposal = orchestrator.handle("执行会失败的任务").await?;
        let error = match orchestrator.handle("确认").await {
            Ok(_) => panic!("失败 Lane 不应返回成功"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("Worker 执行失败"));

        let lanes = orchestrator.store.list_lanes()?;
        assert_eq!(lanes.len(), 1);
        let lane_id = lanes[0].id.clone();
        assert_eq!(lanes[0].latest_work_status, Some(WorkStatus::Failed));
        let failed_messages = orchestrator.store.lane_messages(&lane_id)?;
        assert_eq!(failed_messages.len(), 2);
        assert!(
            failed_messages[1]
                .content
                .as_deref()
                .is_some_and(|content| content.contains("宿主失败记录"))
        );

        let _continue_proposal = orchestrator.handle("继续").await?;
        let proposal = orchestrator
            .pending_proposal()?
            .expect("继续应产生恢复提案");
        assert!(matches!(proposal.action, ProposalAction::ContinueLane));
        assert_eq!(proposal.target_lane_id.as_deref(), Some(lane_id.as_str()));
        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert_eq!(result.lane_id.as_deref(), Some(lane_id.as_str()));
        assert_eq!(result.answer, "从失败处恢复成功");

        let items = orchestrator.store.lane_work_items(&lane_id)?;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].status, WorkStatus::Failed);
        assert_eq!(items[1].status, WorkStatus::Succeeded);
        assert!(
            orchestrator
                .store
                .evidence_for_work_item(&items[0].id)?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn legacy_failed_lane_resume_reinstates_its_original_objective() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("修复前丢失的原始目标")?;
        let item = store.create_work_item(
            &lane.id,
            "agent_turn",
            serde_json::json!({"input": "原任务"}),
        )?;
        let item = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;
        let item = store.transition_work_item(&item.id, item.version, WorkStatus::Running)?;
        store.transition_work_item(&item.id, item.version, WorkStatus::Failed)?;
        let mut orchestrator = Orchestrator::new(ObjectiveCheckingProvider, store);

        orchestrator.handle("继续").await?;
        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert_eq!(result.lane_id.as_deref(), Some(lane.id.as_str()));
        assert_eq!(result.answer, "旧失败 Lane 已按原目标恢复");
        Ok(())
    }

    #[tokio::test]
    async fn tool_limit_failure_leaves_no_unanswered_tool_call() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let tool_reply = |id: &str| AssistantMessage {
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: id.to_owned(),
                function: FunctionCall {
                    name: "read_file".to_owned(),
                    arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                },
            }]),
        };
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(
                    r#"{"action":"new","objective":"达到工具上限"}"#,
                )),
                Ok(text_message(r#"{"decision":"confirm"}"#)),
                Ok(tool_reply("call_first")),
                Ok(tool_reply("call_over_limit")),
            ]),
        };
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let limits = AgentLimits {
            max_tool_calls: 1,
            ..AgentLimits::default()
        };
        let mut orchestrator =
            Orchestrator::with_limits(provider, store, Arc::new(registry), limits);

        orchestrator.handle("执行到工具上限").await?;
        let error = match orchestrator.handle("确认").await {
            Ok(_) => panic!("达到工具上限不应返回成功"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("工具调用次数超过限制"));

        let lanes = orchestrator.store.list_lanes()?;
        let messages = orchestrator.store.lane_messages(&lanes[0].id)?;
        let requested = messages
            .iter()
            .filter_map(|message| message.tool_calls.as_ref())
            .flatten()
            .map(|call| call.id.as_str())
            .collect::<HashSet<_>>();
        let answered = messages
            .iter()
            .filter_map(|message| message.tool_call_id.as_deref())
            .collect::<HashSet<_>>();
        assert_eq!(requested, HashSet::from(["call_first", "call_over_limit"]));
        assert!(requested.is_subset(&answered));
        assert!(messages.iter().any(|message| {
            message.tool_call_id.as_deref() == Some("call_over_limit")
                && message
                    .content
                    .as_deref()
                    .is_some_and(|content| content.contains("工具调用次数超过限制"))
        }));
        Ok(())
    }

    #[tokio::test]
    async fn lane_loads_skill_instructions_and_records_them_on_the_work_item() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let skill_directory = directory.path().join("skills/code-review");
        std::fs::create_dir_all(&skill_directory)?;
        std::fs::write(
            skill_directory.join("SKILL.md"),
            "---\nname: code-review\ndescription: 审查代码变更\n---\n先运行测试，再审查差异。",
        )?;
        let skills = Arc::new(SkillRegistry::new(
            directory.path(),
            &[std::path::PathBuf::from("skills")],
        ));
        skills.reload()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut tools = ToolRegistry::new();
        tools.register(LoadSkillTool::new(Arc::clone(&skills)))?;
        let provider = SkillCheckingProvider { calls: 0 };
        let mut orchestrator =
            Orchestrator::with_tools(provider, store, Arc::new(tools)).with_skill_registry(skills);

        orchestrator.handle("审查当前代码").await?;
        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert_eq!(result.answer, "已按 Skill 完成审查");
        let lane_id = result.lane_id.context("应创建 Lane")?;
        let work_items = orchestrator.store.lane_work_items(&lane_id)?;
        assert_eq!(
            orchestrator.store.work_item_skills(&work_items[0].id)?,
            vec!["code-review"]
        );
        assert_eq!(orchestrator.provider.calls, 4);
        Ok(())
    }

    #[tokio::test]
    async fn same_lane_executions_are_serialized_across_database_connections() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        let lane = WorkStore::open(&path)?.create_lane("同 Lane 并发测试")?;
        let locks = LaneExecutionLocks::default();
        let first_started = Arc::new(tokio::sync::Notify::new());
        let first_release = Arc::new(tokio::sync::Notify::new());
        let second_started = Arc::new(tokio::sync::Notify::new());
        let second_started_count = Arc::new(AtomicUsize::new(0));
        let second_release = Arc::new(tokio::sync::Notify::new());
        let mut first = Orchestrator::new(
            GatedProvider {
                started: Arc::clone(&first_started),
                started_count: Arc::new(AtomicUsize::new(0)),
                release: Arc::clone(&first_release),
                answer: "第一轮完成",
            },
            WorkStore::open(&path)?,
        )
        .with_lane_locks(locks.clone());
        let mut second = Orchestrator::new(
            GatedProvider {
                started: Arc::clone(&second_started),
                started_count: Arc::clone(&second_started_count),
                release: Arc::clone(&second_release),
                answer: "第二轮完成",
            },
            WorkStore::open(&path)?,
        )
        .with_lane_locks(locks);
        let lane_id = lane.id.clone();

        let task = async move {
            let first_lane = lane_id.clone();
            let mut first_events = |_| {};
            let mut second_events = |_| {};
            let first = first.execute_lane(&first_lane, "第一轮", None, &mut first_events);
            let second = second.execute_lane(&lane_id, "第二轮", None, &mut second_events);
            tokio::join!(first, second)
        };
        tokio::pin!(task);
        tokio::select! {
            _ = first_started.notified() => {
                assert_eq!(second_started_count.load(std::sync::atomic::Ordering::SeqCst), 0);
                first_release.notify_one();
                second_release.notify_one();
            }
            _ = &mut task => panic!("第一轮未释放前任务不应全部结束"),
        }
        let (first, second) = task.await;
        first?;
        second?;

        let messages = WorkStore::open(&path)?.lane_messages(&lane.id)?;
        let timeline = messages
            .iter()
            .map(|message| {
                (
                    message.role.as_str(),
                    message.content.as_deref().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            timeline,
            vec![
                ("user", "第一轮"),
                ("assistant", "第一轮完成"),
                ("user", "第二轮"),
                ("assistant", "第二轮完成"),
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn discussion_revision_executes_latest_target_version() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = TargetCheckingProvider {
            replies: VecDeque::from([
                text_message(r#"{"action":"new","objective":"实现配置热重载"}"#),
                text_message(r#"{"decision":"discuss"}"#),
                text_message("方案已调整为只更新文档"),
                text_message("已按最新目标完成"),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store);

        orchestrator.handle("实现配置热重载").await?;
        let proposal = orchestrator.pending_proposal()?.expect("应创建待确认提案");
        orchestrator.handle("只更新文档，不修改代码").await?;
        let target = orchestrator.store.proposal_target(&proposal.id)?;
        assert_eq!(target.version, 2);

        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert_eq!(result.answer, "已按最新目标完成");
        let items = orchestrator
            .store
            .lane_work_items(result.lane_id.as_deref().expect("应创建 Lane"))?;
        assert_eq!(items[0].input["target_version"], 2);
        assert_eq!(items[0].input["target_hash"], target.content_hash.as_str());
        Ok(())
    }

    #[tokio::test]
    async fn lane_receives_fresh_project_model_from_real_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        std::fs::write(
            directory.path().join("Cargo.toml"),
            "[package]\nname='demo'",
        )?;
        std::fs::write(directory.path().join("AGENTS.md"), "必须保留现有行为")?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut orchestrator = Orchestrator::new(ProjectCheckingProvider, store)
            .with_project_root(directory.path().to_path_buf());
        let lane = orchestrator.store.create_lane("使用项目模型")?;
        let result = orchestrator
            .execute_lane(&lane.id, "实现功能", None, &mut |_| {})
            .await?;
        assert_eq!(result.0, "项目模型已注入");
        Ok(())
    }

    #[tokio::test]
    async fn host_autonomously_loads_and_records_task_matched_skills() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        for (name, body) in [("diagnosing-bugs", "先复现缺陷"), ("tdd", "先建立回归测试")]
        {
            let skill = directory.path().join("skills").join(name);
            std::fs::create_dir_all(&skill)?;
            std::fs::write(
                skill.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name}\n---\n{body}"),
            )?;
        }
        let skills = Arc::new(SkillRegistry::new(
            directory.path(),
            &[std::path::PathBuf::from("skills")],
        ));
        skills.reload()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut orchestrator =
            Orchestrator::new(AutonomousSkillProvider, store).with_skill_registry(skills);
        let lane = orchestrator.store.create_lane("修复崩溃")?;
        let result = orchestrator
            .execute_lane(&lane.id, "修复崩溃并补充回归测试", None, &mut |_| {})
            .await?;
        assert_eq!(result.0, "自主工程纪律已加载");
        let items = orchestrator.store.lane_work_items(&lane.id)?;
        assert_eq!(
            orchestrator.store.work_item_skills(&items[0].id)?,
            vec!["diagnosing-bugs", "tdd"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn lane_profile_scopes_role_skills_and_mcp_without_mutating_globals() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        for (name, description, body) in [
            ("code-review", "审查代码变更", "只依据证据审查"),
            ("tdd", "测试驱动开发", "先建立回归测试"),
        ] {
            let skill = directory.path().join("skills").join(name);
            std::fs::create_dir_all(&skill)?;
            std::fs::write(
                skill.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {description}\n---\n{body}"),
            )?;
        }
        let skills = Arc::new(SkillRegistry::new(
            directory.path(),
            &[std::path::PathBuf::from("skills")],
        ));
        skills.reload()?;
        let provider = LaneProfileCheckingProvider {
            replies: VecDeque::from([
                AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "forbidden_mcp".to_owned(),
                        function: FunctionCall {
                            name: "mcp__remote__read".to_owned(),
                            arguments: "{}".to_owned(),
                        },
                    }]),
                },
                AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "forbidden_skill".to_owned(),
                        function: FunctionCall {
                            name: "load_skill".to_owned(),
                            arguments: r#"{"name":"tdd"}"#.to_owned(),
                        },
                    }]),
                },
                text_message("Lane 能力边界已验证"),
                text_message("Lane 能力边界已验证"),
            ]),
        };
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        registry.register(LoadSkillTool::new(Arc::clone(&skills)))?;
        registry.register_loaded(crate::tool::LoadedTool {
            name: "mcp__remote__read".to_owned(),
            description: "模拟远程读取".to_owned(),
            parameters: serde_json::json!({"type":"object"}),
            tool: Arc::new(ReadFileTool::new(std::env::current_dir()?)),
            source: "mcp:remote".to_owned(),
        })?;
        let profiles = BTreeMap::from([(
            "review".to_owned(),
            LaneProfileConfig {
                role: lane_role::LaneRole::Review,
                skills: Some(vec!["code-review".to_owned()]),
                mcp: Some(Vec::new()),
            },
        )]);
        let mut orchestrator = Orchestrator::with_tools(provider, store, Arc::new(registry))
            .with_skill_registry(Arc::clone(&skills))
            .with_lane_profiles(profiles);
        let lane = orchestrator.store.create_lane("审查项目")?;
        let contract = SliceContract {
            id: "review".to_owned(),
            title: "审查切片".to_owned(),
            value: "可信审查".to_owned(),
            execution_input: "审查项目".to_owned(),
            acceptance_criteria: vec!["完成审查".to_owned()],
            test_seam: None,
            dependencies: Vec::new(),
            lane_type: "review".to_owned(),
        };
        let result = orchestrator
            .execute_slice_with_repair(&lane.id, &contract, None, &mut |_| {})
            .await?;
        assert_eq!(result.0, "Lane 能力边界已验证");

        let tool_outputs = orchestrator
            .store
            .lane_messages(&lane.id)?
            .into_iter()
            .filter(|message| message.role == "tool")
            .filter_map(|message| message.content)
            .collect::<Vec<_>>();
        assert_eq!(tool_outputs.len(), 2);
        assert!(tool_outputs[0].contains("未知工具：mcp__remote__read"));
        assert!(tool_outputs[1].contains("未找到 Skill：tdd"));
        assert!(orchestrator.tools.contains("mcp__remote__read"));
        assert_eq!(skills.summaries().len(), 2, "全局 Skill 不应被 Lane 裁剪");
        Ok(())
    }

    #[tokio::test]
    async fn autonomous_vertical_plan_executes_dependency_graph() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let executed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = SlicePlanningProvider {
            calls: 0,
            executed: Arc::clone(&executed),
        };
        let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
        orchestrator.handle("实现一个完整功能").await?;
        let proposal = orchestrator.pending_proposal()?.expect("应创建提案");
        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert!(result.answer.contains("第一片完成"));
        assert!(result.answer.contains("第二片完成"));
        assert_eq!(
            executed.lock().expect("记录锁不可用").as_slice(),
            ["第一片", "第二片"]
        );
        let items = orchestrator.store.vertical_slice_items(&proposal.id)?;
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
        );
        Ok(())
    }

    #[tokio::test]
    async fn failed_vertical_plan_resumes_original_dag_without_new_lanes() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message(
                    r#"{"action":"new","objective":"实现完整功能"}"#,
                )),
                Ok(text_message(
                    r#"{"slices":[{"id":"a","title":"第一片","value":"最小行为","execution_input":"实现第一片","acceptance_criteria":["功能可用"],"dependencies":[]},{"id":"b","title":"第二片","value":"恢复行为","execution_input":"实现第二片","acceptance_criteria":["功能可用"],"dependencies":["a"]},{"id":"c","title":"第三片","value":"后续行为","execution_input":"实现第三片","acceptance_criteria":["功能可用"],"dependencies":["b"]}]}"#,
                )),
                Ok(text_message("第一片完成")),
                Err(anyhow::anyhow!("第二片第一次失败")),
                Err(anyhow::anyhow!("第二片第二次失败")),
                Ok(text_message("第二片从失败处恢复")),
                Ok(text_message("第三片按依赖继续完成")),
            ]),
        };
        let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
        orchestrator.handle("实现完整功能").await?;
        let original = orchestrator.pending_proposal()?.expect("应创建原提案");
        let error = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await
            .unwrap_err();
        assert!(error.to_string().contains("第二片第二次失败"));

        let lanes_before = orchestrator.store.list_lanes()?;
        let items_before = orchestrator.store.vertical_slice_items(&original.id)?;
        assert_eq!(lanes_before.len(), 3);
        assert_eq!(items_before[0].status, WorkStatus::Succeeded);
        assert_eq!(items_before[1].status, WorkStatus::Failed);
        assert_eq!(items_before[2].status, WorkStatus::Pending);
        let original_ids = items_before
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();

        let recovery = orchestrator
            .store
            .recover_interrupted_work(chrono::Utc::now())?;
        assert_eq!(recovery.reopened_proposals, 1);
        assert_eq!(
            recovery.cancelled_work_items, 1,
            "未开始切片应保留为可恢复取消状态"
        );
        let continuation = orchestrator
            .pending_proposal()?
            .expect("启动恢复应重开原提案");
        assert_eq!(continuation.id, original.id, "不应创建新的计划提案");
        assert!(matches!(continuation.action, ProposalAction::ContinueLane));
        assert_eq!(
            continuation.target_lane_id.as_deref(),
            Some(items_before[1].lane_id.as_str())
        );
        let result = orchestrator
            .resolve_pending_proposal(true, &mut |_| {})
            .await?;
        assert!(result.answer.contains("第一片完成"));
        assert!(result.answer.contains("第二片从失败处恢复"));
        assert!(result.answer.contains("第三片按依赖继续完成"));

        assert_eq!(orchestrator.store.list_lanes()?.len(), 3);
        let recovered = orchestrator.store.vertical_slice_items(&original.id)?;
        assert_eq!(
            recovered
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            original_ids
        );
        assert!(
            recovered
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
        );
        assert_eq!(recovered[0].attempt, 1, "成功前置切片不应重跑");
        assert_eq!(recovered[1].attempt, 2, "失败切片应在原工作单上重试");
        assert_eq!(recovered[2].attempt, 1);
        let recovered_turns = orchestrator.store.lane_work_items(&recovered[1].lane_id)?;
        let latest_turn = recovered_turns
            .iter()
            .rfind(|item| item.kind == "agent_turn")
            .expect("应有恢复执行记录");
        assert!(
            latest_turn.input["input"]
                .as_str()
                .is_some_and(|input| input.contains("从失败工作单恢复"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn independent_frontier_slices_execute_in_parallel() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let started = Arc::new(AtomicUsize::new(0));
        let provider = ParallelProvider {
            barrier: Arc::clone(&barrier),
            started: Arc::clone(&started),
        };
        let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
        let _events = orchestrator.enable_background();
        orchestrator.handle("实现两个可并行功能").await?;
        let proposal = orchestrator.pending_proposal()?.expect("应创建提案");

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            orchestrator.dispatch_proposal(&proposal, &mut |_| {}),
        )
        .await
        .context("两个独立切片没有并行进入执行")??;
        assert!(result.answer.contains("第一片并行完成"));
        assert!(result.answer.contains("第二片并行完成"));
        assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 4);
        let items = orchestrator.store.vertical_slice_items(&proposal.id)?;
        assert!(
            items
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
        );
        Ok(())
    }

    #[tokio::test]
    async fn parallel_partial_failure_resumes_only_the_original_failed_slice() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let state = Arc::new(std::sync::Mutex::new(ParallelRecoveryState::default()));
        let provider = ParallelRecoveryProvider {
            state: Arc::clone(&state),
            worker_calls: Arc::new(AtomicUsize::new(0)),
            barrier: Arc::new(std::sync::Barrier::new(2)),
        };
        let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
        let _events = orchestrator.enable_background();
        orchestrator.handle("实现并行恢复功能").await?;
        let original = orchestrator.pending_proposal()?.expect("应创建并行提案");
        orchestrator
            .store
            .confirm_proposal(&original.id, &original.content_hash)?;
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            orchestrator.dispatch_proposal(&original, &mut |_| {}),
        )
        .await
        .context("并行恢复测试超时")?
        .unwrap_err();
        assert!(error.to_string().contains("并行第二片第 2 次失败"));

        let before = orchestrator.store.vertical_slice_items(&original.id)?;
        assert_eq!(before[0].status, WorkStatus::Succeeded);
        assert_eq!(before[1].status, WorkStatus::Failed);
        let original_ids = before
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        orchestrator.handle("继续").await?;
        let continuation = orchestrator
            .pending_proposal()?
            .expect("应创建并行恢复提案");
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            orchestrator.dispatch_proposal(&continuation, &mut |_| {}),
        )
        .await
        .context("并行失败切片恢复超时")??;
        assert!(result.answer.contains("并行第一片完成"));
        assert!(result.answer.contains("并行第二片恢复完成"));

        let recovered = orchestrator.store.vertical_slice_items(&original.id)?;
        assert_eq!(
            recovered
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            original_ids
        );
        assert!(
            recovered
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
        );
        assert_eq!(recovered[0].attempt, 1);
        assert_eq!(recovered[1].attempt, 2);
        assert_eq!(orchestrator.store.list_lanes()?.len(), 2);
        let state = state.lock().expect("恢复测试状态锁不可用");
        assert_eq!(
            state
                .executed
                .iter()
                .filter(|title| *title == "第一片")
                .count(),
            1
        );
        assert_eq!(
            state
                .executed
                .iter()
                .filter(|title| *title == "第二片")
                .count(),
            3
        );
        Ok(())
    }

    #[tokio::test]
    async fn slice_gate_repairs_until_real_test_evidence_exists() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        std::fs::create_dir(directory.path().join("src"))?;
        std::fs::write(
            directory.path().join("Cargo.toml"),
            "[package]\nname = \"gate-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"",
        )?;
        std::fs::write(
            directory.path().join("src/lib.rs"),
            "#[cfg(test)] mod tests { #[test] fn passes() {} }",
        )?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message("实现完成但未验证")),
                Ok(AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "call_gate_test".to_owned(),
                        function: FunctionCall {
                            name: "run_command".to_owned(),
                            arguments: r#"{"program":"cargo","args":["test"]}"#.to_owned(),
                        },
                    }]),
                }),
                Ok(text_message("修复后真实测试通过")),
                Ok(text_message("修复后真实测试通过")),
            ]),
        };
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut registry = ToolRegistry::new();
        registry.register(RunCommandTool::new(
            directory.path().to_path_buf(),
            Arc::new(AllowCommands),
        ))?;
        let mut orchestrator = Orchestrator::with_tools(provider, store, Arc::new(registry));
        let lane = orchestrator.store.create_lane("验收门禁")?;
        let result = orchestrator
            .execute_slice_with_repair(&lane.id, &gate_contract(), None, &mut |_| {})
            .await?;
        assert_eq!(result.0, "修复后真实测试通过");
        let items = orchestrator.store.lane_work_items(&lane.id)?;
        assert_eq!(items.len(), 2);
        assert!(
            orchestrator
                .store
                .evidence_for_work_item(&items[1].id)?
                .iter()
                .any(|record| record.description.contains("run_command"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn slice_gate_does_not_reuse_previous_work_item_test_evidence() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        std::fs::create_dir(directory.path().join("src"))?;
        std::fs::write(
            directory.path().join("Cargo.toml"),
            "[package]\nname = \"stale-evidence-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"",
        )?;
        std::fs::write(
            directory.path().join("src/lib.rs"),
            "#[cfg(test)] mod tests { #[test] fn passes() {} }",
        )?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "old_successful_test".to_owned(),
                        function: FunctionCall {
                            name: "run_command".to_owned(),
                            arguments: r#"{"program":"cargo","args":["test"]}"#.to_owned(),
                        },
                    }]),
                }),
                Ok(text_message("历史工作单测试通过")),
                Ok(text_message("历史工作单测试通过")),
                Ok(text_message("新改动未运行测试")),
                Ok(text_message("新改动仍未运行测试")),
            ]),
        };
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut registry = ToolRegistry::new();
        registry.register(RunCommandTool::new(
            directory.path().to_path_buf(),
            Arc::new(AllowCommands),
        ))?;
        let mut orchestrator = Orchestrator::with_tools(provider, store, Arc::new(registry));
        let lane = orchestrator.store.create_lane("隔离历史测试证据")?;
        let (_, old_item) = orchestrator
            .execute_lane(&lane.id, "先完成历史测试", None, &mut |_| {})
            .await?;
        assert!(
            orchestrator
                .store
                .evidence_for_work_item(&old_item.id)?
                .iter()
                .any(|record| record.kind == "test_success")
        );

        let error = orchestrator
            .execute_slice_with_repair(&lane.id, &gate_contract(), None, &mut |_| {})
            .await
            .expect_err("新工作单不能复用旧工作单的成功测试证据");
        assert!(error.to_string().contains("当前工作单缺少真实测试成功证据"));
        let turns = orchestrator
            .store
            .lane_work_items(&lane.id)?
            .into_iter()
            .filter(|item| item.kind == "agent_turn")
            .collect::<Vec<_>>();
        assert_eq!(turns.len(), 3, "旧工作单之后应有两次无证据尝试");
        for item in turns.iter().filter(|item| item.id != old_item.id) {
            assert!(
                orchestrator
                    .store
                    .evidence_for_work_item(&item.id)?
                    .iter()
                    .all(|record| record.kind != "test_success")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn slice_gate_rejects_test_success_before_later_code_edit() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        std::fs::create_dir(directory.path().join("src"))?;
        std::fs::write(
            directory.path().join("Cargo.toml"),
            "[package]\nname = \"ordered-evidence-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"",
        )?;
        std::fs::write(
            directory.path().join("src/lib.rs"),
            "pub fn value() -> i64 { 1 }\n\
             #[cfg(test)] mod tests { use super::value; \
             #[test] fn original_behavior() { assert_eq!(value(), 1); } }",
        )?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "test_before_edit".to_owned(),
                        function: FunctionCall {
                            name: "run_command".to_owned(),
                            arguments: r#"{"program":"cargo","args":["test"]}"#.to_owned(),
                        },
                    }]),
                }),
                Ok(AssistantMessage {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "edit_after_test".to_owned(),
                        function: FunctionCall {
                            name: "patch_file".to_owned(),
                            arguments: r#"{"path":"src/lib.rs","old_string":"pub fn value() -> i64 { 1 }","new_string":"pub fn value() -> i64 { 2 }","expected_matches":1}"#.to_owned(),
                        },
                    }]),
                }),
                Ok(text_message("测试后修改了代码，没有重新验证")),
                Ok(text_message("测试后修改了代码，没有重新验证")),
                Ok(text_message("仍未重新运行测试")),
            ]),
        };
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut registry = ToolRegistry::new();
        registry.register(RunCommandTool::new(
            directory.path().to_path_buf(),
            Arc::new(AllowCommands),
        ))?;
        registry.register(PatchFileTool::new(
            directory.path().to_path_buf(),
            Arc::new(AllowWrites),
        ))?;
        let mut orchestrator = Orchestrator::with_tools(provider, store, Arc::new(registry));
        let lane = orchestrator.store.create_lane("测试后的修改必须重验")?;
        let error = orchestrator
            .execute_slice_with_repair(&lane.id, &gate_contract(), None, &mut |_| {})
            .await
            .expect_err("先测后改不能使用修改前的成功结果验收");
        assert!(error.to_string().contains("当前工作单缺少真实测试成功证据"));
        let turns = orchestrator.store.lane_work_items(&lane.id)?;
        assert_eq!(turns.len(), 2);
        let evidence = orchestrator.store.evidence_for_work_item(&turns[0].id)?;
        assert_eq!(evidence[0].kind, "test_stale");
        assert!(evidence.iter().all(|record| record.kind != "test_success"));
        Ok(())
    }

    #[test]
    fn latest_failed_test_supersedes_earlier_success() -> anyhow::Result<()> {
        let call = |id: &str| ToolCall {
            id: id.to_owned(),
            function: FunctionCall {
                name: "run_command".to_owned(),
                arguments: r#"{"program":"cargo","args":["test"]}"#.to_owned(),
            },
        };
        let messages = vec![
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![call("early_success"), call("latest_failure")]),
                tool_call_id: None,
            },
            Message::tool_result(
                "early_success".to_owned(),
                "进程退出状态：exit status: 0".to_owned(),
            ),
            Message::tool_result(
                "latest_failure".to_owned(),
                "进程退出状态：exit status: 101".to_owned(),
            ),
        ];
        let evidence = turn_evidence("ordered-lane", &messages)?;
        assert_eq!(evidence[0].kind, "test_stale");
        assert_eq!(evidence[1].kind, "test_failure");
        assert!(evidence.iter().all(|record| record.kind != "test_success"));
        Ok(())
    }

    #[tokio::test]
    async fn slice_gate_rejects_claims_after_bounded_attempts() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let provider = FallibleProvider {
            replies: VecDeque::from([
                Ok(text_message("第一次声称通过")),
                Ok(text_message("第二次仍只声称通过")),
            ]),
        };
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut orchestrator = Orchestrator::new(provider, store);
        let lane = orchestrator.store.create_lane("不能伪造验收")?;
        let error = orchestrator
            .execute_slice_with_repair(&lane.id, &gate_contract(), None, &mut |_| {})
            .await
            .unwrap_err();
        assert!(error.to_string().contains("缺少真实测试成功证据"));
        assert_eq!(orchestrator.store.lane_work_items(&lane.id)?.len(), 2);
        Ok(())
    }
}
