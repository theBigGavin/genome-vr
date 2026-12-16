use std::collections::{HashSet, VecDeque};

use crate::{
    model::{AssistantMessage, FunctionCall, ToolCall, ToolDefinition},
    tool::{
        CommandApprover, LoadSkillTool, PatchFileTool, ReadFileTool, RunCommandTool, WriteApprover,
    },
    work::WorkStatus,
};

use super::*;

struct AllowCommands;

impl CommandApprover for AllowCommands {
    fn approve(&self, _program: &str, _args: &[String], _working_dir: &std::path::Path) -> bool {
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
    requests: Vec<Vec<Message>>,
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
            requests: Vec::new(),
        }
    }
}

impl ModelProvider for ScriptedProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        self.requests.push(messages.to_vec());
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

struct ProtocolProvider {
    replies: VecDeque<AssistantMessage>,
    requests: Vec<Vec<Message>>,
}

impl ProtocolProvider {
    fn from_text(replies: Vec<&str>) -> Self {
        Self {
            replies: replies
                .into_iter()
                .map(|reply| AssistantMessage {
                    content: Some(reply.to_owned()),
                    tool_calls: None,
                })
                .collect(),
            requests: Vec::new(),
        }
    }
}

impl ModelProvider for ProtocolProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        self.requests.push(messages.to_vec());
        self.replies.pop_front().context("缺少协议测试响应")
    }
}

#[derive(Clone)]
struct RoleTagProvider {
    role: ModelRole,
    calls: Arc<std::sync::Mutex<Vec<ModelRole>>>,
    replies: VecDeque<AssistantMessage>,
}

impl RoleTagProvider {
    fn new(
        role: ModelRole,
        calls: Arc<std::sync::Mutex<Vec<ModelRole>>>,
        replies: Vec<AssistantMessage>,
    ) -> Self {
        Self {
            role,
            calls,
            replies: replies.into(),
        }
    }
}

impl ModelProvider for RoleTagProvider {
    async fn complete(
        &mut self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        self.calls.lock().expect("角色记录锁").push(self.role);
        self.replies.pop_front().context("角色测试响应不足")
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
                        && message
                            .content
                            .as_deref()
                            .is_some_and(|content| content.contains("code-review：审查代码变更"))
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
                        && message
                            .content
                            .as_deref()
                            .is_some_and(|content| content.contains("自动加载 code-review Skill"))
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
            2 => {
                let request = messages
                    .last()
                    .and_then(|message| message.content.as_deref())
                    .unwrap_or_default();
                assert!(request.contains("available_lane_types"));
                assert!(request.contains("docs"));
                Ok(text_message(
                    r#"{"slices":[{"id":"a","title":"第一片","value":"最小可用行为","execution_input":"实现第一片","acceptance_criteria":["第一片验证通过"],"dependencies":[]},{"id":"b","title":"第二片","value":"扩展行为","execution_input":"实现第二片","acceptance_criteria":["第二片验证通过"],"dependencies":["a"]}]}"#,
                ))
            }
            3 => Ok(text_message("第一片完成")),
            4 => Ok(text_message("第二片完成")),
            _ => Err(anyhow::anyhow!("切片测试不应产生额外模型请求")),
        }
    }
}

struct StructuredPlanningProvider {
    calls: usize,
}

impl ModelProvider for StructuredPlanningProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> anyhow::Result<AssistantMessage> {
        self.calls += 1;
        match self.calls {
            1 => Ok(text_message(
                r#"{"action":"new","objective":"验证结构化规划"}"#,
            )),
            2 => {
                let declarations = serde_json::to_string(tools)?;
                assert!(declarations.contains("probe_capability"));
                assert!(declarations.contains("read_file"));
                assert!(!declarations.contains("write_file"));
                assert!(!declarations.contains("run_command"));
                let request = messages
                    .last()
                    .and_then(|message| message.content.as_deref())
                    .unwrap_or_default();
                assert!(request.contains("capability_inventory"));
                Ok(text_message(
                    r#"{"task_class":"code_change","summary":"先验证再实现","facts":["项目存在测试接缝"],"unknowns":[],"capability_gaps":["缺少示例能力"],"alternatives":[],"selected_approach":"交付最小闭环","slices":[{"id":"slice-1","title":"最小闭环","value":"可验证行为","execution_input":"实现最小闭环","acceptance_criteria":["最小行为已验证"],"test_seam":null,"dependencies":[],"lane_type":"default"}],"risks":[],"budget":"最多两次执行"}"#,
                ))
            }
            3 => Ok(text_message("最小闭环已实现")),
            _ => Ok(text_message("验收完成")),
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

#[derive(Clone)]
struct BoundedParallelProvider {
    active: Arc<AtomicUsize>,
    maximum_active: Arc<AtomicUsize>,
    first_window: Arc<tokio::sync::Barrier>,
}

impl ModelProvider for BoundedParallelProvider {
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
                r#"{"action":"new","objective":"限制并行功能"}"#,
            ));
        }
        if system.contains("垂直切片规划器") {
            return Ok(text_message(
                r#"{"execution_budget":{"max_parallel":2},"slices":[{"id":"a","title":"窗口第一片","value":"独立行为 A","execution_input":"实现 A","acceptance_criteria":[],"dependencies":[]},{"id":"b","title":"窗口第二片","value":"独立行为 B","execution_input":"实现 B","acceptance_criteria":[],"dependencies":[]},{"id":"c","title":"窗口第三片","value":"独立行为 C","execution_input":"实现 C","acceptance_criteria":[],"dependencies":[]}]}"#,
            ));
        }
        let active = self
            .active
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.maximum_active
            .fetch_max(active, std::sync::atomic::Ordering::SeqCst);
        let content = messages
            .last()
            .and_then(|message| message.content.as_deref())
            .unwrap_or_default();
        if content.contains("窗口第一片") || content.contains("窗口第二片") {
            self.first_window.wait().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        self.active
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if content.contains("窗口第三片") {
            Ok(text_message("第三片完成"))
        } else if content.contains("窗口第二片") {
            Ok(text_message("第二片完成"))
        } else {
            Ok(text_message("第一片完成"))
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
            assert!(system.contains("只接受当前 Lane 分配的能力"));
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
        inputs: Vec::new(),
        outputs: Vec::new(),
        exclusive_resources: Vec::new(),
        acceptance: Vec::new(),
        retry: crate::slice::RetryPolicy::default(),
        failure_policy: crate::slice::FailurePolicy::default(),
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
fn test_evidence_requires_a_real_successful_project_test_result() {
    for arguments in [
        r#"{"program":"cargo","args":["test"]}"#,
        r#"{"program":"npm","args":["test"]}"#,
        r#"{"program":"go","args":["test","./..."]}"#,
        r#"{"program":"npm","args":["run","test"]}"#,
        r#"{"program":"pytest","args":["-q"]}"#,
        r#"{"program":"python","args":["-m","pytest","-q"]}"#,
        r#"{"program":"python3","args":["-m","pytest","-q"]}"#,
    ] {
        assert_eq!(
            tool_evidence_kind(
                "run_command",
                arguments,
                "进程退出状态：exit status: 0\n--- stdout ---\ntest result: ok"
            ),
            "test_success",
            "有效项目测试应产生成功证据：{arguments}"
        );
    }
    assert_eq!(
        tool_evidence_kind(
            "run_command",
            r#"{"program":"cargo","args":["test"]}"#,
            "进程退出状态：exit status: 101\n进程退出状态：exit status: 0"
        ),
        "test_failure",
        "输出后文不能伪造首行真实退出状态"
    );
    for arguments in [
        r#"{"program":"cargo","args":["check"]}"#,
        r#"{"program":"go","args":["build","./..."]}"#,
        r#"{"program":"npm","args":["run","build"]}"#,
        r#"{"program":"npm","args":["run","test:watch"]}"#,
        r#"{"program":"python","args":["-m","http.server"]}"#,
    ] {
        assert_eq!(
            tool_evidence_kind("run_command", arguments, "进程退出状态：exit status: 0"),
            "tool_result",
            "非测试命令不能产生测试证据：{arguments}"
        );
    }
    assert_eq!(
        tool_evidence_kind("read_file", "{}", "进程退出状态：exit status: 0"),
        "tool_result"
    );
}

#[test]
fn runbook_test_step_produces_structured_test_evidence() {
    let arguments = serde_json::json!({
        "id": "verify",
        "goal": "验证",
        "max_elapsed_seconds": 60,
        "steps": [{"id": "test", "program": "pytest", "args": ["-q"], "timeout_secs": 60, "writes": [], "network": [], "env": {}}]
    })
    .to_string();
    let result = |status: crate::runbook::RunbookStatus| {
        serde_json::json!({
            "run_id": "verify",
            "status": status,
            "manifest_hash": "sha256:test",
            "verification": true,
            "can_resume": false,
            "steps": []
        })
        .to_string()
    };
    assert_eq!(
        tool_evidence_kind(
            "run_runbook",
            &arguments,
            &result(crate::runbook::RunbookStatus::Succeeded)
        ),
        "test_success"
    );
    assert_eq!(
        tool_evidence_kind(
            "run_runbook",
            &arguments,
            &result(crate::runbook::RunbookStatus::Failed)
        ),
        "test_failure"
    );
}

#[test]
fn confirmation_parser_accepts_text_around_json() -> anyhow::Result<()> {
    let decision = parse_confirmation_decision("可以按这个方向执行。{\"decision\":\"confirm\"}")?;

    assert!(matches!(decision, ConfirmationDecision::Confirm));
    Ok(())
}

#[test]
fn route_parser_accepts_text_around_json() -> anyhow::Result<()> {
    let decision = parse_route("根据当前讨论，建议如下：{\"action\":\"direct\"}。以上仅供参考。")?;

    assert!(matches!(decision.action, RouteAction::Direct));
    Ok(())
}

#[tokio::test]
async fn invalid_route_is_repaired_once_with_the_actual_error() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ProtocolProvider::from_text(vec!["not-json", r#"{"action":"direct"}"#]);
    let mut orchestrator = Orchestrator::new(provider, store);

    let decision = orchestrator.route("普通问题", &[], &mut |_| {}).await?;

    assert!(matches!(decision.action, RouteAction::Direct));
    assert_eq!(orchestrator.provider.requests.len(), 2);
    let feedback = orchestrator.provider.requests[1]
        .last()
        .and_then(|message| message.content.as_deref())
        .expect("路由修复请求必须包含反馈");
    assert!(feedback.contains("主 Agent 路由不是有效 JSON"));
    assert!(feedback.contains("只修复"));
    Ok(())
}

#[tokio::test]
async fn invalid_confirmation_is_repaired_once_with_the_actual_error() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ProtocolProvider::from_text(vec![
        r#"{"action":"new","objective":"验证确认修复"}"#,
        "not-json",
        r#"{"decision":"confirm"}"#,
        "任务已完成",
    ]);
    let mut orchestrator = Orchestrator::new(provider, store);

    orchestrator.handle("创建一个任务").await?;
    let result = orchestrator.handle("确认").await?;

    assert!(result.answer.contains("任务已完成"));
    assert_eq!(orchestrator.provider.requests.len(), 4);
    let feedback = orchestrator.provider.requests[2]
        .last()
        .and_then(|message| message.content.as_deref())
        .expect("确认修复请求必须包含反馈");
    assert!(feedback.contains("确认意图不是有效 JSON"));
    assert!(feedback.contains("不得猜测为 confirm"));
    Ok(())
}

#[tokio::test]
async fn route_protocol_repair_is_bounded_to_one_retry() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ProtocolProvider::from_text(vec!["not-json", "still-not-json"]);
    let mut orchestrator = Orchestrator::new(provider, store);

    let error = orchestrator
        .route("普通问题", &[], &mut |_| {})
        .await
        .expect_err("第二次无效路由必须失败");

    assert!(format!("{error:#}").contains("路由修复后仍不是有效 JSON"));
    assert_eq!(orchestrator.provider.requests.len(), 2);
    Ok(())
}

#[tokio::test]
async fn invalid_confirmation_never_defaults_to_confirm() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ProtocolProvider::from_text(vec![
        r#"{"action":"new","objective":"不得自动确认"}"#,
        "not-json",
        "still-not-json",
    ]);
    let mut orchestrator = Orchestrator::new(provider, store);

    orchestrator.handle("创建一个任务").await?;
    let error = orchestrator
        .handle("确认")
        .await
        .expect_err("第二次无效确认必须失败");

    assert!(format!("{error:#}").contains("确认意图修复后仍不是有效 JSON"));
    assert_eq!(orchestrator.provider.requests.len(), 3);
    assert!(orchestrator.store.list_lanes()?.is_empty());
    assert!(orchestrator.pending_proposal()?.is_some());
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
    let third = propose_and_confirm(&mut orchestrator, "回到刚才 add，再补一个溢出测试").await?;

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
        requests: Vec::new(),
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
async fn direct_answer_success_and_failure_each_commit_one_execution_report() -> anyhow::Result<()>
{
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(r#"{"action":"direct"}"#)),
            Ok(text_message("只提交一次")),
            Err(anyhow::anyhow!("模拟路由失败")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store);

    orchestrator.handle("普通问题").await?;
    let error = orchestrator
        .handle("触发失败")
        .await
        .expect_err("路由失败必须返回给调用方");
    assert!(error.to_string().contains("模拟路由失败"));

    let reports = orchestrator.store.execution_reports(10, 0)?;
    assert_eq!(reports.len(), 2, "成功和失败应各自只提交一次报告");
    assert!(
        reports
            .iter()
            .all(|stored| stored.report.lane_id.is_none() && stored.report.execution_id.is_none())
    );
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
async fn failed_lane_preserves_context_and_continue_resumes_the_same_lane() -> anyhow::Result<()> {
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
    let mut orchestrator = Orchestrator::with_limits(provider, store, Arc::new(registry), limits);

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
async fn lane_loads_skill_instructions_and_records_them_on_the_work_item() -> anyhow::Result<()> {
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
async fn same_lane_executions_are_serialized_across_database_connections() -> anyhow::Result<()> {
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
    for (name, body) in [("diagnosing-bugs", "先复现缺陷"), ("tdd", "先建立回归测试")] {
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
async fn lane_profile_scopes_role_skills_and_mcp_without_mutating_globals() -> anyhow::Result<()> {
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
            prompt: Some("你是 Genome 的代码审查智能体，只接受当前 Lane 分配的能力。".to_owned()),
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
        inputs: Vec::new(),
        outputs: Vec::new(),
        exclusive_resources: Vec::new(),
        acceptance: Vec::new(),
        retry: crate::slice::RetryPolicy::default(),
        failure_policy: crate::slice::FailurePolicy::default(),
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
    let mut orchestrator = Orchestrator::new(provider, store)
        .with_vertical_slicing(true)
        .with_lane_profiles(BTreeMap::from([(
            "docs".to_owned(),
            LaneProfileConfig::default(),
        )]));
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
async fn structured_planning_uses_read_only_tools_and_persists_plan() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = StructuredPlanningProvider { calls: 0 };
    let mut registry = ToolRegistry::new();
    registry.register(ReadFileTool::new(directory.path().to_path_buf()))?;
    let mut orchestrator =
        Orchestrator::with_tools(provider, store, Arc::new(registry)).with_vertical_slicing(true);
    let answer = orchestrator.handle("验证结构化规划").await?;
    assert!(answer.answer.contains("执行规划"));
    assert!(answer.answer.contains("能力缺口"));
    let proposal = orchestrator.pending_proposal()?.expect("应创建规划提案");
    assert_eq!(proposal.task_class, "code_change");
    let notes = orchestrator
        .store
        .notes_for_discussion(&proposal.discussion_id)?;
    let plan_note = notes
        .iter()
        .find(|note| note.title == PLAN_NOTE_TITLE)
        .expect("应保存结构化规划");
    assert!(plan_note.content.contains("先验证再实现"));
    let result = orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await?;
    assert!(result.answer.contains("最小闭环已实现"));
    assert_eq!(orchestrator.provider.calls, 3, "执行不得重复规划");
    Ok(())
}

#[tokio::test]
async fn invalid_structured_plan_is_not_silently_downgraded() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ScriptedProvider::from_text(vec![
        r#"{"action":"new","objective":"不能静默降级"}"#,
        "not-json",
        "still-not-json",
    ]);
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    let error = orchestrator.handle("生成无效规划").await.unwrap_err();
    assert!(format!("{error:#}").contains("结构化规划"));
    assert!(orchestrator.pending_proposal()?.is_none());
    assert!(orchestrator.store.list_lanes()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn invalid_structured_plan_is_repaired_once() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ScriptedProvider::from_text(vec![
        r#"{"action":"new","objective":"修复被截断的规划"}"#,
        "not-json",
        r#"{"task_class":"code_change","summary":"紧凑规划","facts":[],"unknowns":[],"capability_gaps":[],"alternatives":[],"selected_approach":"交付闭环","slices":[{"id":"slice-1","title":"最小闭环","value":"可验证行为","execution_input":"实现闭环","acceptance_criteria":["行为验证"],"test_seam":null,"dependencies":[],"lane_type":"default"}],"risks":[],"budget":"一次修复"}"#,
        "闭环已实现",
    ]);
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    let proposal = orchestrator.handle("修复被截断的规划").await?;
    assert!(proposal.answer.contains("紧凑规划"));
    let result = orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await?;
    assert!(result.answer.contains("闭环已实现"));
    Ok(())
}

#[tokio::test]
async fn invalid_plan_repair_receives_the_actual_validation_error() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = ScriptedProvider::from_text(vec![
        r#"{"action":"new","objective":"修复非法测试命令"}"#,
        r#"{"task_class":"code_change","summary":"非法规划","facts":[],"unknowns":[],"capability_gaps":[],"alternatives":[],"selected_approach":"交付闭环","slices":[{"id":"slice-1","title":"最小闭环","value":"可验证行为","execution_input":"实现闭环","acceptance_criteria":["行为验证"],"acceptance":[{"type":"test","program":"bash","args":["-c","cargo test"]}],"test_seam":null,"dependencies":[],"lane_type":"default"}],"risks":[],"budget":"一次修复"}"#,
        r#"{"task_class":"code_change","summary":"合法规划","facts":[],"unknowns":[],"capability_gaps":[],"alternatives":[],"selected_approach":"交付闭环","slices":[{"id":"slice-1","title":"最小闭环","value":"可验证行为","execution_input":"实现闭环","acceptance_criteria":["行为验证"],"acceptance":[{"type":"test","program":"cargo","args":["test"]}],"test_seam":null,"dependencies":[],"lane_type":"default"}],"risks":[],"budget":"一次修复"}"#,
        "闭环已实现",
    ]);
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    orchestrator.handle("修复非法测试命令").await?;
    let repair_request = &orchestrator.provider.requests[2];
    let feedback = repair_request
        .last()
        .and_then(|message| message.content.as_deref())
        .expect("修复请求必须包含反馈");
    assert!(feedback.contains("结构化 test 验收必须使用受支持的测试命令"));
    assert!(feedback.contains("bash -c cargo test"));
    assert!(feedback.contains("只修复"));
    assert!(feedback.contains("inputs"));
    assert!(feedback.contains("outputs"));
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
    assert_eq!(items_before[2].status, WorkStatus::Blocked);
    assert!(
        items_before[2]
            .blocked_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("上游切片失败"))
    );
    let original_ids = items_before
        .iter()
        .map(|item| item.id.clone())
        .collect::<Vec<_>>();

    let recovery = orchestrator
        .store
        .recover_interrupted_work(chrono::Utc::now())?;
    assert_eq!(recovery.reopened_proposals, 1);
    assert_eq!(
        recovery.cancelled_work_items, 0,
        "上游失败的下游切片应保留 blocked 原因，而不是改为取消"
    );
    assert_eq!(
        orchestrator.store.work_item(&items_before[2].id)?.status,
        WorkStatus::Blocked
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
async fn parallel_partial_failure_resumes_only_the_original_failed_slice() -> anyhow::Result<()> {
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
async fn frontier_uses_bounded_parallel_windows() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let active = Arc::new(AtomicUsize::new(0));
    let maximum_active = Arc::new(AtomicUsize::new(0));
    let provider = BoundedParallelProvider {
        active: Arc::clone(&active),
        maximum_active: Arc::clone(&maximum_active),
        first_window: Arc::new(tokio::sync::Barrier::new(2)),
    };
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    let _events = orchestrator.enable_background();
    orchestrator.handle("实现三个独立功能").await?;
    let proposal = orchestrator.pending_proposal()?.expect("应创建提案");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        orchestrator.dispatch_proposal(&proposal, &mut |_| {}),
    )
    .await??;
    assert!(result.answer.contains("第三片完成"));
    assert_eq!(maximum_active.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(
        orchestrator
            .store
            .vertical_slice_items(&proposal.id)?
            .iter()
            .all(|item| item.status == WorkStatus::Succeeded)
    );
    Ok(())
}

#[tokio::test]
async fn repeated_error_across_resume_enters_needs_intervention() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(r#"{"action":"new","objective":"重复失败"}"#)),
            Ok(text_message(
                r#"{"slices":[{"id":"a","title":"失败片","value":"行为","execution_input":"执行","acceptance_criteria":[],"dependencies":[]}]}"#,
            )),
            Err(anyhow::anyhow!("确定性失败")),
            Err(anyhow::anyhow!("确定性失败")),
            Err(anyhow::anyhow!("确定性失败")),
            Err(anyhow::anyhow!("确定性失败")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    orchestrator.handle("执行").await?;
    let original = orchestrator.pending_proposal()?.expect("原提案");
    orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await
        .unwrap_err();
    orchestrator.handle("继续").await?;
    let continuation = orchestrator.pending_proposal()?.expect("恢复提案");
    let error = orchestrator
        .dispatch_proposal(&continuation, &mut |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("相同错误已连续出现 2 次"));
    let items = orchestrator.store.vertical_slice_items(&original.id)?;
    assert_eq!(items[0].status, WorkStatus::NeedsIntervention);
    assert!(
        orchestrator
            .store
            .retry_vertical_plan_for_lane(&items[0].lane_id)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn slice_attempt_budget_stops_before_another_model_call() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(r#"{"action":"new","objective":"预算失败"}"#)),
            Ok(text_message(
                r#"{"execution_budget":{"max_slice_attempts":1,"max_total_slice_attempts":1,"max_repeated_errors":8},"slices":[{"id":"a","title":"预算片","value":"行为","execution_input":"执行","acceptance_criteria":[],"dependencies":[]}]}"#,
            )),
            Err(anyhow::anyhow!("第一次失败")),
            Err(anyhow::anyhow!("第二次失败")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    orchestrator.handle("执行").await?;
    let original = orchestrator.pending_proposal()?.expect("原提案");
    orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await
        .unwrap_err();
    orchestrator.handle("继续").await?;
    let continuation = orchestrator.pending_proposal()?.expect("恢复提案");
    let error = orchestrator
        .dispatch_proposal(&continuation, &mut |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("总领取次数将超过预算"));
    assert_eq!(
        orchestrator.store.vertical_slice_items(&original.id)?[0].status,
        WorkStatus::NeedsIntervention
    );
    assert_eq!(orchestrator.provider.replies.len(), 0);
    Ok(())
}

#[tokio::test]
async fn elapsed_budget_survives_resume() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(r#"{"action":"new","objective":"耗时预算"}"#)),
            Ok(text_message(
                r#"{"execution_budget":{"max_elapsed_seconds":60,"max_repeated_errors":8},"slices":[{"id":"a","title":"耗时片","value":"行为","execution_input":"执行","acceptance_criteria":[],"dependencies":[]}]}"#,
            )),
            Err(anyhow::anyhow!("第一次失败")),
            Err(anyhow::anyhow!("第二次失败")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    orchestrator.handle("执行").await?;
    let original = orchestrator.pending_proposal()?.expect("原提案");
    orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await
        .unwrap_err();
    orchestrator
        .store
        .add_plan_elapsed(&original.id, std::time::Duration::from_secs(60))?;
    orchestrator.handle("继续").await?;
    let continuation = orchestrator.pending_proposal()?.expect("恢复提案");
    let error = orchestrator
        .dispatch_proposal(&continuation, &mut |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("累计耗时预算已耗尽"));
    assert_eq!(
        orchestrator.store.vertical_slice_items(&original.id)?[0].status,
        WorkStatus::NeedsIntervention
    );
    assert_eq!(orchestrator.provider.replies.len(), 0);
    Ok(())
}

#[tokio::test]
async fn continue_independent_finishes_sibling_slices_before_reporting_failure()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(r#"{"action":"new","objective":"独立分支"}"#)),
            Ok(text_message(
                r#"{"slices":[{"id":"a","title":"成功甲","value":"A","execution_input":"执行 A","acceptance_criteria":[],"dependencies":[]},{"id":"b","title":"失败乙","value":"B","execution_input":"执行 B","acceptance_criteria":[],"failure_policy":"continue_independent","dependencies":[]},{"id":"c","title":"成功丙","value":"C","execution_input":"执行 C","acceptance_criteria":[],"dependencies":[]}]}"#,
            )),
            Ok(text_message("甲完成")),
            Err(anyhow::anyhow!("乙失败一")),
            Err(anyhow::anyhow!("乙失败二")),
            Ok(text_message("丙完成")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store).with_vertical_slicing(true);
    orchestrator.handle("执行").await?;
    let proposal = orchestrator.pending_proposal()?.expect("原提案");
    let error = orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("独立分支已执行完毕"));
    let items = orchestrator.store.vertical_slice_items(&proposal.id)?;
    assert_eq!(items[0].status, WorkStatus::Succeeded);
    assert_eq!(items[1].status, WorkStatus::Failed);
    assert_eq!(items[2].status, WorkStatus::Succeeded);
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
fn command_test_evidence_has_structured_payload_and_real_exit_code() -> anyhow::Result<()> {
    let messages = vec![
        Message {
            role: "assistant".to_owned(),
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "structured-command".to_owned(),
                function: FunctionCall {
                    name: "run_command".to_owned(),
                    arguments: r#"{
                        "args": ["test", "./..."],
                        "program": "go",
                        "timeout_secs": 60
                    }"#
                    .to_owned(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool_result(
            "structured-command".to_owned(),
            "进程退出状态：exit status: 0\n--- stdout ---\nok".to_owned(),
        ),
    ];
    let evidence = turn_evidence("structured-lane", &messages)?;
    assert_eq!(evidence[0].kind, "test_success");
    let payload = evidence[0].payload_json.as_deref().expect("结构化载荷");
    let value: serde_json::Value = serde_json::from_str(payload)?;
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["tool"], "run_command");
    assert_eq!(value["command"]["program"], "go");
    assert_eq!(
        value["command"]["args"],
        serde_json::json!(["test", "./..."])
    );
    assert_eq!(value["exit_code"], 0);
    assert!(evidence[0].description.contains("工具 run_command"));
    Ok(())
}

#[test]
fn runbook_test_evidence_preserves_final_verification_command() -> anyhow::Result<()> {
    let book = serde_json::json!({
        "id": "verify-go",
        "goal": "运行 Go 验收",
        "steps": [
            {"id": "format", "program": "gofmt", "args": ["-w", "math.go"]},
            {"id": "test", "program": "go", "args": ["test", "./..."]}
        ]
    });
    let output = serde_json::json!({
        "run_id": "verify-go",
        "status": "succeeded",
        "manifest_hash": "sha256:manifest",
        "verification": true,
        "can_resume": false,
        "steps": [
            {"id": "format", "status": "succeeded", "attempt": 1, "exit_code": 0,
             "elapsed_ms": 1, "stdout_log": "format.log", "stderr_log": "format.err"},
            {"id": "test", "status": "succeeded", "attempt": 1, "exit_code": 0,
             "elapsed_ms": 2, "stdout_log": "test.log", "stderr_log": "test.err"}
        ]
    });
    let messages = vec![
        Message {
            role: "assistant".to_owned(),
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "structured-runbook".to_owned(),
                function: FunctionCall {
                    name: "run_runbook".to_owned(),
                    arguments: serde_json::to_string(&book)?,
                },
            }]),
            tool_call_id: None,
        },
        Message::tool_result("structured-runbook".to_owned(), output.to_string()),
    ];
    let evidence = turn_evidence("runbook-lane", &messages)?;
    assert_eq!(evidence[0].kind, "test_success");
    let value: serde_json::Value =
        serde_json::from_str(evidence[0].payload_json.as_deref().expect("Runbook 载荷"))?;
    assert_eq!(value["runbook_id"], "verify-go");
    assert_eq!(value["manifest_hash"], "sha256:manifest");
    assert_eq!(value["command"]["program"], "go");
    assert_eq!(
        value["command"]["args"],
        serde_json::json!(["test", "./..."])
    );
    assert_eq!(value["exit_code"], 0);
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

#[tokio::test]
async fn named_role_providers_cover_main_planning_worker_and_verifier() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("note.txt"), "真实路由证据")?;
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider =
        |role, replies: Vec<AssistantMessage>, calls: Arc<std::sync::Mutex<Vec<ModelRole>>>| {
            RoleTagProvider::new(role, calls, replies)
        };
    let main = provider(
        ModelRole::Main,
        vec![text_message(
            r#"{"action":"new","objective":"读取并复核证据"}"#,
        )],
        Arc::clone(&calls),
    );
    let planning = provider(
        ModelRole::Planning,
        vec![text_message(
            r#"{"task_class":"code_change","summary":"读取并复核","facts":[],"unknowns":[],"capability_gaps":[],"alternatives":[],"selected_approach":"读取后复核","slices":[{"id":"slice-1","title":"读取证据","value":"真实内容","execution_input":"读取 note.txt 并回答","acceptance_criteria":["已读取并回答"],"test_seam":null,"dependencies":[],"lane_type":"default"}],"risks":[],"budget":"一次执行"}"#,
        )],
        Arc::clone(&calls),
    );
    let worker = provider(
        ModelRole::Worker,
        vec![
            AssistantMessage {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "role-read".to_owned(),
                    function: FunctionCall {
                        name: "read_file".to_owned(),
                        arguments: r#"{"path":"note.txt"}"#.to_owned(),
                    },
                }]),
            },
            text_message("Worker 已读取真实证据"),
        ],
        Arc::clone(&calls),
    );
    let verifier = provider(
        ModelRole::Verifier,
        vec![text_message("Verifier 验收通过")],
        Arc::clone(&calls),
    );
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let mut tools = ToolRegistry::new();
    tools.register(ReadFileTool::new(directory.path().to_path_buf()))?;
    let mut orchestrator = Orchestrator::with_tools(main, store, Arc::new(tools))
        .with_vertical_slicing(true)
        .with_role_provider(ModelRole::Planning, planning)
        .with_role_provider(ModelRole::Worker, worker)
        .with_role_provider(ModelRole::Verifier, verifier);

    orchestrator.handle("读取并复核证据").await?;
    let result = orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await?;
    assert!(result.answer.ends_with("Verifier 验收通过"));
    assert_eq!(
        *calls.lock().expect("角色记录锁"),
        vec![
            ModelRole::Main,
            ModelRole::Planning,
            ModelRole::Worker,
            ModelRole::Worker,
            ModelRole::Verifier,
        ]
    );
    Ok(())
}

#[tokio::test]
async fn remote_proposal_binds_current_hash_and_never_repeats_decision() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(
                r#"{"action":"new","objective":"远程拒绝测试"}"#,
            )),
            Ok(text_message(
                r#"{"action":"new","objective":"远程确认测试"}"#,
            )),
            Ok(text_message("远程确认执行完成")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store);

    orchestrator.handle("创建拒绝提案").await?;
    let pending = orchestrator.pending_proposal()?.expect("待确认提案");
    let target = orchestrator.store.proposal_target(&pending.id)?;
    let wrong = orchestrator
        .resolve_remote_proposal(&pending.id, "sha256:wrong", true, &mut |_| {})
        .await
        .unwrap_err();
    assert!(
        wrong.downcast_ref::<RemoteProposalError>() == Some(&RemoteProposalError::ContentConflict)
    );
    let rejected = orchestrator
        .resolve_remote_proposal(&pending.id, &target.content_hash, false, &mut |_| {})
        .await?;
    assert!(rejected.answer.contains("已取消"));
    let repeated = orchestrator
        .resolve_remote_proposal(&pending.id, &target.content_hash, false, &mut |_| {})
        .await
        .unwrap_err();
    assert!(
        repeated.downcast_ref::<RemoteProposalError>() == Some(&RemoteProposalError::NotPending)
    );

    orchestrator.handle("创建确认提案").await?;
    let pending = orchestrator.pending_proposal()?.expect("第二个待确认提案");
    let target = orchestrator.store.proposal_target(&pending.id)?;
    let accepted = orchestrator
        .resolve_remote_proposal(&pending.id, &target.content_hash, true, &mut |_| {})
        .await?;
    assert_eq!(accepted.answer, "远程确认执行完成");
    assert!(orchestrator.pending_proposal()?.is_none());
    let missing = orchestrator
        .resolve_remote_proposal("missing", "sha256:any", true, &mut |_| {})
        .await
        .unwrap_err();
    assert!(missing.downcast_ref::<RemoteProposalError>() == Some(&RemoteProposalError::NotFound));
    Ok(())
}

#[tokio::test]
async fn explicit_lane_follow_up_keeps_confirmation_and_target() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store = WorkStore::open(&directory.path().join("work.db"))?;
    let provider = FallibleProvider {
        replies: VecDeque::from([
            Ok(text_message(r#"{"action":"new","objective":"原任务"}"#)),
            Ok(text_message("原任务完成")),
            Ok(text_message("补充说明已完成")),
        ]),
    };
    let mut orchestrator = Orchestrator::new(provider, store);
    orchestrator.handle("创建原任务").await?;
    let original = orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await?;
    let lane_id = original.lane_id.expect("原 Lane");

    let pending = orchestrator
        .continue_lane_with_context(&lane_id, "补充一段结果说明", &[], &mut |_| {})
        .await?;
    assert!(pending.lane_id.is_none());
    let proposal = orchestrator.pending_proposal()?.expect("补充提案");
    assert_eq!(proposal.action, ProposalAction::ContinueLane);
    assert_eq!(proposal.target_lane_id.as_deref(), Some(lane_id.as_str()));
    let target = orchestrator.store.proposal_target(&proposal.id)?;
    assert!(target.execution_input.contains("补充一段结果说明"));
    let completed = orchestrator
        .resolve_remote_proposal(&proposal.id, &target.content_hash, true, &mut |_| {})
        .await?;
    assert_eq!(completed.lane_id.as_deref(), Some(lane_id.as_str()));
    assert_eq!(completed.answer, "补充说明已完成");
    let messages = orchestrator.store.lane_messages(&lane_id)?;
    assert!(messages.iter().any(|message| {
        message
            .content
            .as_deref()
            .is_some_and(|content| content.contains("补充一段结果说明"))
    }));
    Ok(())
}
