mod main_agent;
use main_agent::{ConfirmationDecision, RouteAction, RouteDecision};
#[cfg(test)]
use main_agent::{parse_confirmation_decision, parse_route};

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

#[cfg(test)]
mod tests;
