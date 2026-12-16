use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::{
    agent::AgentLimits,
    config::LaneProfileConfig,
    discussion::{ProposalRecord, ProposalTarget},
    lane::LaneExecutionLocks,
    model::{ModelProvider, StreamEvent},
    orchestrator::{Orchestrator, OrchestratorResult},
    skill::SkillRegistry,
    slice::SliceContract,
    tool::ToolRegistry,
    work::{WorkItem, WorkStore},
};

/// 后台任务完成事件。结果先落 WorkStore，再通知主循环。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackgroundResult {
    pub session_path: PathBuf,
    pub proposal_id: String,
    pub result: Result<OrchestratorResult, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum BackgroundEvent {
    Progress {
        session_path: PathBuf,
        event: StreamEvent,
    },
    Finished(BackgroundResult),
}

pub struct ParallelLaneRequest {
    pub lane_id: String,
    pub contract: SliceContract,
    pub target: ProposalTarget,
}

pub struct ParallelLaneResult {
    pub lane_id: String,
    pub result: Result<(String, WorkItem), String>,
}

/// 后台执行器接口，便于 Orchestrator 按需启用后台 Lane。
pub trait BackgroundRunner: Send {
    fn spawn(&self, proposal: ProposalRecord) -> anyhow::Result<OrchestratorResult>;

    fn execute_parallel(&self, requests: Vec<ParallelLaneRequest>) -> Vec<ParallelLaneResult>;

    fn set_work_db(&mut self, path: PathBuf);

    fn set_project_root(&mut self, root: PathBuf);

    fn activity(&self) -> Arc<AtomicUsize>;

    fn take_receiver(&mut self) -> Option<UnboundedReceiver<BackgroundEvent>>;
}

/// 每个后台执行器拥有独立的数据库连接，避免主对话与 Lane 争用 SQLite。
pub struct BackgroundManager<P: ModelProvider + Clone + Send + 'static> {
    provider: P,
    role_providers: BTreeMap<crate::model_routing::ModelRole, P>,
    work_db: PathBuf,
    tools: Arc<ToolRegistry>,
    limits: AgentLimits,
    skills: Option<Arc<SkillRegistry>>,
    project_root: Option<PathBuf>,
    workspace_scan_timeout: Duration,
    vertical_slicing: bool,
    lane_profiles: BTreeMap<String, LaneProfileConfig>,
    lane_locks: LaneExecutionLocks,
    sender: UnboundedSender<BackgroundEvent>,
    receiver: Option<UnboundedReceiver<BackgroundEvent>>,
    active: Arc<AtomicUsize>,
}

struct ActiveBackgroundGuard(Arc<AtomicUsize>);

impl Drop for ActiveBackgroundGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl<P: ModelProvider + Clone + Send + 'static> BackgroundManager<P> {
    pub fn new(provider: P, store: &WorkStore, tools: Arc<ToolRegistry>) -> Self {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        Self {
            provider,
            role_providers: BTreeMap::new(),
            work_db: store.path().to_path_buf(),
            tools,
            limits: AgentLimits::default(),
            skills: None,
            project_root: None,
            workspace_scan_timeout: Duration::from_secs(5),
            vertical_slicing: false,
            lane_profiles: BTreeMap::new(),
            lane_locks: LaneExecutionLocks::default(),
            sender,
            receiver: Some(receiver),
            active: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn with_limits(mut self, limits: AgentLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_role_providers(
        mut self,
        providers: BTreeMap<crate::model_routing::ModelRole, P>,
    ) -> Self {
        self.role_providers = providers;
        self
    }

    pub fn with_skills(mut self, skills: Arc<SkillRegistry>) -> Self {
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

    pub fn take_receiver(&mut self) -> Option<UnboundedReceiver<BackgroundEvent>> {
        self.receiver.take()
    }

    /// 在当前 frontier 内并行执行多个切片；每个线程使用独立连接和运行时。
    pub fn execute_parallel(&self, requests: Vec<ParallelLaneRequest>) -> Vec<ParallelLaneResult> {
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for request in requests {
                let provider = self.provider.clone();
                let role_providers = self.role_providers.clone();
                let work_db = self.work_db.clone();
                let tools = Arc::clone(&self.tools);
                let limits = self.limits;
                let workspace_scan_timeout = self.workspace_scan_timeout;
                let skills = self.skills.clone();
                let project_root = self.project_root.clone();
                let vertical_slicing = self.vertical_slicing;
                let lane_profiles = self.lane_profiles.clone();
                let lane_locks = self.lane_locks.clone();
                handles.push(scope.spawn(move || {
                    let lane_id = request.lane_id.clone();
                    let result = (|| -> Result<(String, WorkItem), String> {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|error| format!("无法创建并行 Lane 运行时：{error}"))?;
                        runtime.block_on(async move {
                            let store = WorkStore::open(&work_db)
                                .map_err(|error| format!("无法打开并行工作库：{error:#}"))?;
                            let mut orchestrator =
                                Orchestrator::with_limits(provider, store, tools, limits)
                                    .with_role_providers(role_providers);
                            if let Some(skills) = skills {
                                orchestrator = orchestrator.with_skill_registry(skills);
                            }
                            orchestrator = orchestrator
                                .with_workspace_scan_timeout(workspace_scan_timeout)
                                .with_lane_locks(lane_locks)
                                .with_vertical_slicing(vertical_slicing)
                                .with_lane_profiles(lane_profiles);
                            if let Some(root) = project_root {
                                orchestrator = orchestrator.with_project_root(root);
                            }
                            orchestrator
                                .execute_slice_with_repair(
                                    &request.lane_id,
                                    &request.contract,
                                    Some(&request.target),
                                    &mut |_| {},
                                )
                                .await
                                .map_err(|error| format!("并行 Lane 执行失败：{error:#}"))
                        })
                    })();
                    ParallelLaneResult { lane_id, result }
                }));
            }
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| ParallelLaneResult {
                        lane_id: String::new(),
                        result: Err("并行 Lane 线程异常退出".to_owned()),
                    })
                })
                .collect()
        })
    }

    /// 立即返回，不把 Lane 执行时间占用到主 Agent 的输入循环中。
    pub fn spawn(&self, proposal: ProposalRecord) -> anyhow::Result<OrchestratorResult> {
        let provider = self.provider.clone();
        let role_providers = self.role_providers.clone();
        let work_db = self.work_db.clone();
        WorkStore::open(&work_db).context("无法打开后台工作库")?;
        let tools = Arc::clone(&self.tools);
        let limits = self.limits;
        let workspace_scan_timeout = self.workspace_scan_timeout;
        let skills = self.skills.clone();
        let project_root = self.project_root.clone();
        let vertical_slicing = self.vertical_slicing;
        let lane_profiles = self.lane_profiles.clone();
        let lane_locks = self.lane_locks.clone();
        let sender = self.sender.clone();
        let session_path = work_db.clone();
        let proposal_id = proposal.id.clone();
        let task_proposal_id = proposal_id.clone();
        self.active.fetch_add(1, Ordering::SeqCst);
        let active = Arc::clone(&self.active);

        let spawned = std::thread::Builder::new()
            .name(format!("lane-{}", proposal.id))
            .spawn(move || {
                let _active = ActiveBackgroundGuard(active);
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = sender.send(BackgroundEvent::Finished(BackgroundResult {
                            session_path,
                            proposal_id: task_proposal_id.clone(),
                            result: Err(format!("无法创建后台运行时：{error}")),
                        }));
                        return;
                    }
                };

                runtime.block_on(async move {
                    let execution_id = proposal.id.clone();
                    tracing::info!(execution_id, "后台任务开始执行");
                    let result = async {
                        let store = WorkStore::open(&work_db)
                            .map_err(|error| format!("无法打开后台工作库：{error:#}"))?;
                        let mut orchestrator =
                            Orchestrator::with_limits(provider, store, tools, limits)
                                .with_role_providers(role_providers);
                        if let Some(skills) = skills {
                            orchestrator = orchestrator.with_skill_registry(skills);
                        }
                        orchestrator = orchestrator
                            .with_workspace_scan_timeout(workspace_scan_timeout)
                            .with_lane_locks(lane_locks);
                        if let Some(root) = project_root {
                            orchestrator = orchestrator.with_project_root(root);
                        }
                        orchestrator = orchestrator
                            .with_vertical_slicing(vertical_slicing)
                            .with_lane_profiles(lane_profiles);
                        let progress_sender = sender.clone();
                        let progress_session = session_path.clone();
                        orchestrator
                            .dispatch_proposal(&proposal, &mut |event| {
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
                                    let _ = progress_sender.send(BackgroundEvent::Progress {
                                        session_path: progress_session.clone(),
                                        event,
                                    });
                                }
                            })
                            .await
                            .map_err(|error| format!("后台 Lane 执行失败：{error:#}"))
                    }
                    .await;
                    match &result {
                        Ok(_) => tracing::info!(execution_id, "后台任务执行完成"),
                        Err(error) => {
                            tracing::warn!(execution_id, error = %error, "后台任务执行失败")
                        }
                    }

                    let _ = sender.send(BackgroundEvent::Finished(BackgroundResult {
                        session_path,
                        proposal_id: task_proposal_id,
                        result,
                    }));
                });
            });
        if let Err(error) = spawned {
            self.active.fetch_sub(1, Ordering::SeqCst);
            return Err(error.into());
        }

        Ok(OrchestratorResult {
            answer: format!(
                "后台执行任务 {proposal_id} 已受理。你可以继续聊天；完成后会在这里通知你。"
            ),
            lane_id: None,
        })
    }
}

impl<P: ModelProvider + Clone + Send + 'static> BackgroundRunner for BackgroundManager<P> {
    fn execute_parallel(&self, requests: Vec<ParallelLaneRequest>) -> Vec<ParallelLaneResult> {
        BackgroundManager::execute_parallel(self, requests)
    }

    fn set_work_db(&mut self, path: PathBuf) {
        self.work_db = path;
    }

    fn set_project_root(&mut self, root: PathBuf) {
        self.tools = Arc::new(self.tools.scoped_for_workspace(&root));
        self.project_root = Some(root);
    }

    fn spawn(&self, proposal: ProposalRecord) -> anyhow::Result<OrchestratorResult> {
        BackgroundManager::spawn(self, proposal)
    }

    fn activity(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.active)
    }

    fn take_receiver(&mut self) -> Option<UnboundedReceiver<BackgroundEvent>> {
        BackgroundManager::take_receiver(self)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use anyhow::Context;

    use super::*;
    use crate::{
        model::{AssistantMessage, FunctionCall, ToolCall, ToolDefinition, ToolOutcome},
        model_routing::ModelRole,
        tool::ReadFileTool,
    };

    #[derive(Clone)]
    struct SlowProvider {
        replies: Arc<Mutex<VecDeque<AssistantMessage>>>,
    }

    impl ModelProvider for SlowProvider {
        async fn complete(
            &mut self,
            _messages: &[crate::model::Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.replies
                .lock()
                .expect("测试回复锁不可用")
                .pop_front()
                .context("没有测试回复")
        }
    }

    #[derive(Clone)]
    struct ReviewRoleProvider {
        replies: Arc<Mutex<VecDeque<AssistantMessage>>>,
    }

    impl ModelProvider for ReviewRoleProvider {
        async fn complete(
            &mut self,
            messages: &[crate::model::Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<AssistantMessage> {
            if messages
                .first()
                .and_then(|message| message.content.as_deref())
                .is_some_and(|content| content.contains("任务 Lane"))
            {
                let system = messages[0].content.as_deref().unwrap_or_default();
                assert!(system.contains("代码审查智能体"));
            }
            self.replies
                .lock()
                .expect("测试回复锁不可用")
                .pop_front()
                .context("没有测试回复")
        }
    }

    #[tokio::test]
    async fn background_proposal_returns_before_lane_finishes() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let mut orchestrator = Orchestrator::with_tools(
            SlowProvider {
                replies: Arc::new(Mutex::new(VecDeque::from([
                    AssistantMessage {
                        content: Some(r#"{"action":"new","objective":"后台读取"}"#.into()),
                        tool_calls: None,
                    },
                    AssistantMessage {
                        content: Some(r#"{"decision":"confirm"}"#.into()),
                        tool_calls: None,
                    },
                    AssistantMessage {
                        content: None,
                        tool_calls: Some(vec![ToolCall {
                            id: "background_read".to_owned(),
                            function: FunctionCall {
                                name: "read_file".to_owned(),
                                arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
                            },
                        }]),
                    },
                    AssistantMessage {
                        content: Some("Worker 原始回答".into()),
                        tool_calls: None,
                    },
                    AssistantMessage {
                        content: Some("后台任务完成".into()),
                        tool_calls: None,
                    },
                ]))),
            },
            store,
            Arc::new(registry),
        );
        let mut receiver = orchestrator.enable_background();
        let activity = orchestrator
            .background_activity()
            .expect("应提供后台活动计数");
        assert_eq!(activity.load(Ordering::SeqCst), 0);

        let _ = orchestrator.handle("开始一个后台任务").await?;
        let immediate = orchestrator.handle("确认").await?;
        assert!(immediate.answer.contains("后台执行"));
        assert_eq!(activity.load(Ordering::SeqCst), 1);

        let (event, progress) = tokio::time::timeout(Duration::from_secs(2), async {
            let mut finished = None;
            let mut progress = Vec::new();
            while finished.is_none() {
                match receiver.recv().await {
                    Some(BackgroundEvent::Progress { event, .. }) => progress.push(event),
                    Some(BackgroundEvent::Finished(event)) => finished = Some(event),
                    None => break,
                }
            }
            (finished, progress)
        })
        .await?;
        assert!(!progress.is_empty(), "应收到后台执行进度");
        let event = event.expect("应收到后台完成事件");
        let result = event.result.expect("后台任务应成功");
        assert_eq!(result.answer, "后台任务完成");
        assert!(
            progress.iter().any(|event| matches!(
                event,
                StreamEvent::ToolFinished {
                    name,
                    outcome: ToolOutcome::Succeeded,
                    ..
                } if name == "read_file"
            )),
            "应收到后台工具完成事件，实际进度：{progress:?}"
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while activity.load(Ordering::SeqCst) != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;

        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let report = store
            .latest_execution_report()?
            .expect("后台完成后应保存执行报告");
        assert_eq!(report.lane_id, result.lane_id);
        assert!(report.execution_id.is_some());
        assert_eq!(report.tool_calls.len(), 1);
        assert_eq!(report.tool_calls[0].name, "read_file");
        Ok(())
    }

    #[tokio::test]
    async fn background_spawn_preserves_lane_role_profiles() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("后台审查")?;
        store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::UserInput,
                title: "原始目标".to_owned(),
                facts: Vec::new(),
                content: "执行后台审查".to_owned(),
                sources: vec!["user_input".to_owned()],
                open_questions: Vec::new(),
            },
        )?;
        let proposal = store.create_proposal(
            &discussion.id,
            crate::discussion::ProposalAction::NewLane,
            None,
            "review",
            None,
        )?;
        store.confirm_proposal(&proposal.id, &proposal.content_hash)?;
        let provider = ReviewRoleProvider {
            replies: Arc::new(Mutex::new(VecDeque::from([
                AssistantMessage {
                    content: Some(r#"{"slices":[{"id":"review","title":"后台审查","value":"可信审查","execution_input":"审查项目","acceptance_criteria":["完成审查"],"dependencies":[],"lane_type":"review"}]}"#.into()),
                    tool_calls: None,
                },
                AssistantMessage {
                    content: Some("后台审查角色已生效".into()),
                    tool_calls: None,
                },
            ]))),
        };
        let profiles = BTreeMap::from([(
            "review".to_owned(),
            LaneProfileConfig {
                role: crate::role::lane::LaneRole::Review,
                prompt: None,
                skills: None,
                mcp: None,
            },
        )]);
        let mut manager = BackgroundManager::new(provider, &store, Arc::new(ToolRegistry::new()))
            .with_vertical_slicing(true)
            .with_lane_profiles(profiles);
        let mut receiver = manager.take_receiver().expect("应提供后台事件接收器");
        manager.spawn(proposal)?;
        let finished = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = receiver.recv().await {
                if let BackgroundEvent::Finished(event) = event {
                    return event;
                }
            }
            panic!("后台事件通道提前关闭");
        })
        .await?;
        let result = finished.result.expect("后台角色任务应成功");
        assert!(result.answer.contains("后台审查角色已生效"));
        Ok(())
    }

    #[tokio::test]
    async fn background_spawn_preserves_worker_model_provider() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("后台模型路由")?;
        store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::UserInput,
                title: "原始目标".to_owned(),
                facts: Vec::new(),
                content: "执行后台模型路由".to_owned(),
                sources: vec!["user_input".to_owned()],
                open_questions: Vec::new(),
            },
        )?;
        let proposal = store.create_proposal(
            &discussion.id,
            crate::discussion::ProposalAction::NewLane,
            None,
            "default",
            None,
        )?;
        store.confirm_proposal(&proposal.id, &proposal.content_hash)?;
        let default_provider = SlowProvider {
            replies: Arc::new(Mutex::new(VecDeque::from([
                AssistantMessage {
                    content: Some(r#"{"slices":[{"id":"route","title":"后台路由","value":"正确执行","execution_input":"执行后台任务","acceptance_criteria":["完成执行"],"dependencies":[],"lane_type":"default"}]}"#.into()),
                    tool_calls: None,
                },
                AssistantMessage {
                    content: Some("默认 Worker 不应执行".into()),
                    tool_calls: None,
                },
            ]))),
        };
        let worker_provider = SlowProvider {
            replies: Arc::new(Mutex::new(VecDeque::from([AssistantMessage {
                content: Some("绑定 Worker 模型已执行".into()),
                tool_calls: None,
            }]))),
        };
        let mut manager =
            BackgroundManager::new(default_provider, &store, Arc::new(ToolRegistry::new()))
                .with_vertical_slicing(true)
                .with_role_providers(BTreeMap::from([(ModelRole::Worker, worker_provider)]));
        let mut receiver = manager.take_receiver().expect("应提供后台事件接收器");
        manager.spawn(proposal)?;
        let finished = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = receiver.recv().await {
                if let BackgroundEvent::Finished(event) = event {
                    return event;
                }
            }
            panic!("后台事件通道提前关闭");
        })
        .await?;
        let result = finished.result.expect("后台模型路由任务应成功");
        assert!(result.answer.contains("绑定 Worker 模型已执行"));
        Ok(())
    }

    #[tokio::test]
    async fn background_lane_enforces_configured_tool_limit() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let discussion = store.create_discussion("后台工具上限")?;
        store.add_structured_note(
            &discussion.id,
            crate::discussion::NewNote {
                kind: crate::discussion::NoteKind::UserInput,
                title: "原始用户目标".to_owned(),
                facts: Vec::new(),
                content: "连续读取两次项目配置".to_owned(),
                sources: vec!["user_input".to_owned()],
                open_questions: Vec::new(),
            },
        )?;
        let proposal = store.create_proposal(
            &discussion.id,
            crate::discussion::ProposalAction::NewLane,
            None,
            "unspecified",
            None,
        )?;
        store.confirm_proposal(&proposal.id, &proposal.content_hash)?;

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
        let provider = SlowProvider {
            replies: Arc::new(Mutex::new(VecDeque::from([
                tool_reply("background_first"),
                tool_reply("background_over_limit"),
            ]))),
        };
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;
        let mut manager =
            BackgroundManager::new(provider, &store, Arc::new(registry)).with_limits(AgentLimits {
                max_tool_calls: 1,
                ..AgentLimits::default()
            });
        let mut receiver = manager.take_receiver().expect("应提供后台事件接收器");

        let immediate = manager.spawn(proposal)?;
        assert!(immediate.answer.contains("后台执行"));
        let (finished, progress) = tokio::time::timeout(Duration::from_secs(2), async {
            let mut finished = None;
            let mut progress = Vec::new();
            while finished.is_none() {
                match receiver.recv().await {
                    Some(BackgroundEvent::Progress { event, .. }) => progress.push(event),
                    Some(BackgroundEvent::Finished(event)) => finished = Some(event),
                    None => break,
                }
            }
            (finished, progress)
        })
        .await?;

        let error = finished
            .expect("应收到后台完成事件")
            .result
            .expect_err("第二次工具调用应被上限阻止");
        assert!(error.contains("工具调用次数超过限制：1 / 1"), "{error}");
        let successful_tool_calls = progress
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    StreamEvent::ToolFinished {
                        name,
                        outcome: ToolOutcome::Succeeded,
                        ..
                    } if name == "read_file"
                )
            })
            .count();
        assert_eq!(successful_tool_calls, 1);
        Ok(())
    }
}
