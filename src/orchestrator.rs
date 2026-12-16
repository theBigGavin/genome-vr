mod acceptance;
mod evidence;
mod lane_execution;
mod main_agent;
mod slice_execution;
#[cfg(test)]
use evidence::{tool_evidence_kind, turn_evidence};
use main_agent::{ConfirmationDecision, RouteAction, RouteDecision};
#[cfg(test)]
use main_agent::{parse_confirmation_decision, parse_route};

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::{debug, warn};

use crate::{
    agent::{AgentLimits, append_runtime_observation, run_agent_with_context_and_stream_events},
    background::{BackgroundEvent, BackgroundManager, BackgroundRunner, ParallelLaneRequest},
    config::LaneProfileConfig,
    discussion::{ProposalAction, ProposalRecord, ProposalTarget},
    execution::ExecutionScope,
    lane::LaneExecutionLocks,
    model::{ExecutionStage, Message, ModelProvider, StreamEvent},
    model_routing::ModelRole,
    plan::{PLAN_NOTE_TITLE, TaskPlan},
    project::ProjectModel,
    role::{lane as lane_role, main_agent as main_role},
    skill::SkillRegistry,
    slice::{DagBudget, FailurePolicy, SliceContract, SlicePlan, parse_slice_plan},
    tool::{ToolContext, ToolRegistry, capabilities},
    work::{LaneTurnCommit, NewEvidence, WorkItem, WorkStatus, WorkStore},
};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct OrchestratorResult {
    pub answer: String,
    pub lane_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RemoteProposalError {
    #[error("提案不存在")]
    NotFound,
    #[error("提案已处理、过期或不再等待确认")]
    NotPending,
    #[error("提案内容或版本已变化，请刷新后重新裁决")]
    ContentConflict,
}

/// 长期对话入口：主 Agent 负责路由，Lane 保存独立上下文并运行完整工具循环。
pub struct Orchestrator<P: ModelProvider> {
    provider: P,
    role_providers: BTreeMap<ModelRole, P>,
    store: WorkStore,
    tools: Arc<ToolRegistry>,
    limits: AgentLimits,
    skills: Option<Arc<SkillRegistry>>,
    project_root: Option<PathBuf>,
    workspace_scan_timeout: Duration,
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
            role_providers: BTreeMap::new(),
            store,
            tools,
            limits: AgentLimits::default(),
            skills: None,
            project_root: None,
            workspace_scan_timeout: Duration::from_secs(5),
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

    pub fn with_role_provider(mut self, role: ModelRole, provider: P) -> Self {
        self.role_providers.insert(role, provider);
        self
    }

    pub(crate) fn with_role_providers(mut self, providers: BTreeMap<ModelRole, P>) -> Self {
        self.role_providers = providers;
        self
    }

    pub(crate) fn provider_for(&mut self, role: ModelRole) -> &mut P {
        self.role_providers
            .get_mut(&role)
            .unwrap_or(&mut self.provider)
    }

    pub fn with_skill_registry(mut self, skills: Arc<SkillRegistry>) -> Self {
        self.skills = Some(skills);
        self
    }

    pub fn with_project_root(mut self, root: PathBuf) -> Self {
        self.tools = Arc::new(self.tools.scoped_for_workspace(&root));
        self.project_root = Some(root);
        self
    }

    pub fn with_workspace_scan_timeout(mut self, timeout: Duration) -> Self {
        self.workspace_scan_timeout = timeout;
        self
    }

    pub fn set_project_root(&mut self, root: PathBuf) {
        if let Some(background) = self.background.as_mut() {
            background.set_project_root(root.clone());
        }
        self.tools = Arc::new(self.tools.scoped_for_workspace(&root));
        self.project_root = Some(root);
    }

    pub async fn project_prompt(&self) -> anyhow::Result<Option<String>> {
        let Some(root) = &self.project_root else {
            return Ok(None);
        };
        let model = ProjectModel::discover_with_timeout(root, self.workspace_scan_timeout).await?;
        Ok(Some(model.prompt()))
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

    pub fn store_mut(&mut self) -> &mut WorkStore {
        &mut self.store
    }

    pub fn resolve_intervention(
        &mut self,
        lane_id: &str,
        resolution: &str,
    ) -> anyhow::Result<WorkItem> {
        self.store.resolve_needs_intervention(lane_id, resolution)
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
                .with_workspace_scan_timeout(self.workspace_scan_timeout)
                .with_vertical_slicing(self.vertical_slicing)
                .with_lane_profiles(self.lane_profiles.clone())
                .with_lane_locks(self.lane_locks.clone())
                .with_role_providers(self.role_providers.clone());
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
            | StreamEvent::ToolFinished { .. }
            | StreamEvent::ModelAttempt { .. }
            | StreamEvent::ModelMeasured { .. }
            | StreamEvent::ModelFailed { .. }
            | StreamEvent::WorkItem { .. } => {}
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
        let mut scope = ExecutionScope::new();
        let result = self
            .handle_with_context_inner(input, history, &mut |event| {
                scope.record(&event);
                on_event(event);
            })
            .await;
        let lane_id = result
            .as_ref()
            .ok()
            .and_then(|result| result.lane_id.clone());
        scope.finish(&self.store, lane_id, None);
        result
    }

    /// 显式继续指定 Lane；仍生成提案，不能把补充输入当成已获执行授权。
    pub async fn continue_lane_with_context(
        &mut self,
        lane_id: &str,
        input: &str,
        _history: &[Message],
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        if lane_id.trim().is_empty() {
            bail!("继续任务必须提供 lane_id");
        }
        let scope = ExecutionScope::new();
        let result = self
            .create_task_proposal(
                RouteDecision {
                    action: RouteAction::Continue,
                    lane_id: Some(lane_id.to_owned()),
                    objective: None,
                },
                input,
                on_event,
            )
            .await;
        let result_lane = result
            .as_ref()
            .ok()
            .and_then(|result| result.lane_id.clone());
        scope.finish(&self.store, result_lane, None);
        result
    }

    async fn handle_with_context_inner(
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
        let task_plan = if matches!(action, ProposalAction::NewLane) && self.vertical_slicing {
            Some(self.build_task_plan(&objective, input, on_event).await?)
        } else {
            None
        };
        let task_class = task_plan
            .as_ref()
            .map(|plan| plan.task_class.as_str())
            .unwrap_or("unspecified");
        let proposal = self.store.create_proposal(
            &discussion.id,
            action,
            target_lane_id,
            task_class,
            Some(chrono::Utc::now() + chrono::Duration::minutes(10)),
        )?;
        if let Some(plan) = &task_plan {
            self.store.add_structured_note(
                &discussion.id,
                crate::discussion::NewNote {
                    kind: crate::discussion::NoteKind::AssistantAnalysis,
                    title: PLAN_NOTE_TITLE.to_owned(),
                    facts: plan.facts.clone(),
                    content: serde_json::to_string_pretty(plan)?,
                    sources: vec!["planning_tools".to_owned(), "project_model".to_owned()],
                    open_questions: plan.unknowns.clone(),
                },
            )?;
        }
        self.store
            .initialize_proposal_target(&proposal.id, &objective, input)?;

        let answer = match &task_plan {
            Some(plan) => format!(
                "{}\n\n请确认是否按上述规划推进；如果需要调整或不想继续，直接说明即可。",
                plan.render_markdown()
            ),
            None => format!(
                "这件事我理解为「{objective}」。请确认是否按这个方向推进；如果需要调整或不想继续，直接说明即可。"
            ),
        };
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
        let mut scope = ExecutionScope::new();
        let result = self
            .resolve_pending_proposal_inner(approved, &mut |event| {
                scope.record(&event);
                on_event(event);
            })
            .await;
        let lane_id = result
            .as_ref()
            .ok()
            .and_then(|result| result.lane_id.clone());
        scope.finish(&self.store, lane_id, None);
        result
    }

    /// 远程提案必须绑定当前内容哈希；调用方持有 daemon 状态锁，检查与裁决串行化。
    pub async fn resolve_remote_proposal(
        &mut self,
        id: &str,
        content_hash: &str,
        approved: bool,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        let proposal = match self.store.proposal(id) {
            Ok(proposal) => proposal,
            Err(error) if error.to_string().contains("提案不存在") => {
                return Err(anyhow::anyhow!(RemoteProposalError::NotFound));
            }
            Err(error) => return Err(error),
        };
        if proposal.status != crate::discussion::ProposalStatus::Pending {
            return Err(anyhow::anyhow!(RemoteProposalError::NotPending));
        }
        let target = self.store.proposal_target(id)?;
        if proposal.content_hash != content_hash || target.content_hash != content_hash {
            return Err(anyhow::anyhow!(RemoteProposalError::ContentConflict));
        }

        let mut scope = ExecutionScope::new();
        let result = self
            .resolve_proposal_record(proposal, approved, &mut |event| {
                scope.record(&event);
                on_event(event);
            })
            .await;
        let lane_id = result
            .as_ref()
            .ok()
            .and_then(|result| result.lane_id.clone());
        scope.finish(&self.store, lane_id, None);
        result
    }

    async fn resolve_pending_proposal_inner(
        &mut self,
        approved: bool,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        let proposal = self.pending_proposal()?.context("没有等待确认的提案")?;
        self.resolve_proposal_record(proposal, approved, on_event)
            .await
    }

    async fn resolve_proposal_record(
        &mut self,
        proposal: ProposalRecord,
        approved: bool,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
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
            self.dispatch_proposal_inner(proposal, on_event).await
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

    pub async fn dispatch_proposal(
        &mut self,
        proposal: &ProposalRecord,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<OrchestratorResult> {
        let mut scope = ExecutionScope::new();
        let result = self
            .dispatch_proposal_inner(proposal, &mut |event| {
                scope.record(&event);
                on_event(event);
            })
            .await;
        let lane_id = result
            .as_ref()
            .ok()
            .and_then(|result| result.lane_id.clone());
        scope.finish(&self.store, lane_id, Some(proposal.id.clone()));
        result
    }

    async fn dispatch_proposal_inner(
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

#[cfg(test)]
mod tests;
