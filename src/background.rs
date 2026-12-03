use std::{path::PathBuf, sync::Arc};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::{
    discussion::ProposalRecord,
    model::ModelProvider,
    orchestrator::{Orchestrator, OrchestratorResult},
    tool::ToolRegistry,
    work::WorkStore,
};

/// 后台任务完成事件。结果先落 WorkStore，再通知主循环。
pub struct BackgroundResult {
    pub session_path: PathBuf,
    pub result: Result<OrchestratorResult, String>,
}

/// 后台执行器接口，便于 Orchestrator 按需启用后台 Lane。
pub trait BackgroundRunner: Send {
    fn spawn(&self, proposal: ProposalRecord) -> anyhow::Result<OrchestratorResult>;

    fn set_work_db(&mut self, path: PathBuf);

    fn take_receiver(&mut self) -> Option<UnboundedReceiver<BackgroundResult>>;
}

/// 每个后台执行器拥有独立的数据库连接，避免主对话与 Lane 争用 SQLite。
pub struct BackgroundManager<P: ModelProvider + Clone + Send + 'static> {
    provider: P,
    work_db: PathBuf,
    tools: Arc<ToolRegistry>,
    sender: UnboundedSender<BackgroundResult>,
    receiver: Option<UnboundedReceiver<BackgroundResult>>,
}

impl<P: ModelProvider + Clone + Send + 'static> BackgroundManager<P> {
    pub fn new(provider: P, store: &WorkStore, tools: Arc<ToolRegistry>) -> Self {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        Self {
            provider,
            work_db: store.path().to_path_buf(),
            tools,
            sender,
            receiver: Some(receiver),
        }
    }

    pub fn take_receiver(&mut self) -> Option<UnboundedReceiver<BackgroundResult>> {
        self.receiver.take()
    }

    /// 立即返回，不把 Lane 执行时间占用到主 Agent 的输入循环中。
    pub fn spawn(&self, proposal: ProposalRecord) -> anyhow::Result<OrchestratorResult> {
        let provider = self.provider.clone();
        let work_db = self.work_db.clone();
        let tools = Arc::clone(&self.tools);
        let sender = self.sender.clone();
        let session_path = work_db.clone();
        let proposal_id = proposal.id.clone();

        std::thread::Builder::new()
            .name(format!("lane-{}", proposal.id))
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = sender.send(BackgroundResult {
                            session_path,
                            result: Err(format!("无法创建后台运行时：{error}")),
                        });
                        return;
                    }
                };

                runtime.block_on(async move {
                    let result = async {
                        let store = WorkStore::open(&work_db)
                            .map_err(|error| format!("无法打开后台工作库：{error:#}"))?;
                        let mut orchestrator = Orchestrator::with_tools(provider, store, tools);
                        orchestrator
                            .dispatch_proposal(&proposal, &mut |_| {})
                            .await
                            .map_err(|error| format!("后台 Lane 执行失败：{error:#}"))
                    }
                    .await;

                    let _ = sender.send(BackgroundResult {
                        session_path,
                        result,
                    });
                });
            })?;

        Ok(OrchestratorResult {
            answer: format!(
                "已创建后台执行任务 {proposal_id}。你可以继续聊天；完成后会在这里通知你。"
            ),
            lane_id: None,
        })
    }
}

impl<P: ModelProvider + Clone + Send + 'static> BackgroundRunner for BackgroundManager<P> {
    fn set_work_db(&mut self, path: PathBuf) {
        self.work_db = path;
    }

    fn spawn(&self, proposal: ProposalRecord) -> anyhow::Result<OrchestratorResult> {
        BackgroundManager::spawn(self, proposal)
    }

    fn take_receiver(&mut self) -> Option<UnboundedReceiver<BackgroundResult>> {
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
    use crate::model::{AssistantMessage, ToolDefinition};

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
            tokio::time::sleep(Duration::from_millis(50)).await;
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
        let mut orchestrator = Orchestrator::new(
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
                        content: Some("后台任务完成".into()),
                        tool_calls: None,
                    },
                ]))),
            },
            store,
        );
        let mut receiver = orchestrator.enable_background();

        let _ = orchestrator.handle("开始一个后台任务").await?;
        let immediate = orchestrator.handle("确认").await?;
        assert!(immediate.answer.contains("后台执行"));

        let event = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
            .await?
            .expect("应收到后台完成事件");
        let result = event.result.expect("后台任务应成功");
        assert_eq!(result.answer, "后台任务完成");
        Ok(())
    }
}
