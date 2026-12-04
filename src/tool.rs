mod list_dir;
mod patch_file;
mod path;
mod process;
mod read_file;
mod run_command;
mod search_text;
mod write_file;

pub use list_dir::ListDirTool;
pub use patch_file::PatchFileTool;
pub use read_file::ReadFileTool;
pub use run_command::{CommandApprover, RunCommandTool};
pub use search_text::SearchTextTool;
pub use write_file::{WriteApprover, WriteFileTool};

use std::collections::BTreeMap;

use anyhow::bail;
use tracing::debug;

use crate::model::{ToolCall, ToolDefinition};
use process::CancellationToken;

/// 一次智能体任务共享的工具执行上下文。
#[derive(Clone, Default)]
pub struct ToolContext {
    cancellation: CancellationToken,
}

impl ToolContext {
    pub(crate) fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub(crate) fn cancel(&self) {
        self.cancellation.cancel();
    }
}

/// 一个可以被模型请求、由 Rust 实际执行的工具。
///
/// 当前 execute 是同步接口，适合小型本地工具。
/// 后续加入耗时网络请求时，再考虑异步工具接口。
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;

    fn description(&self) -> &'static str;

    fn parameters(&self) -> serde_json::Value;

    fn execute(&self, arguments: &str) -> anyhow::Result<String>;

    /// 需要支持取消的工具可覆盖此方法；其他工具保留简单同步接口。
    fn execute_with_context(
        &self,
        arguments: &str,
        _context: &ToolContext,
    ) -> anyhow::Result<String> {
        self.execute(arguments)
    }

    /// 由工具自身的信息生成模型协议声明。
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::function(self.name(), self.description(), self.parameters())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolExecution {
    pub content: String,
    pub succeeded: bool,
}

/// 保存所有已注册工具，并统一生成声明和执行调用。
pub struct ToolRegistry {
    // BTreeMap 让工具按名称稳定排序，便于日志和测试。
    tools: BTreeMap<String, Box<dyn Tool>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: BTreeMap::new(),
        }
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) -> anyhow::Result<()> {
        let name = tool.name().to_owned();

        // 静默覆盖同名工具会产生难以发现的行为变化，因此直接拒绝。
        if self.tools.contains_key(&name) {
            bail!("工具重复注册：{name}");
        }

        debug!(tool = %name, "注册工具");
        self.tools.insert(name, Box::new(tool));

        Ok(())
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// 每次模型请求都使用同一份注册表快照生成声明。
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().map(|tool| tool.definition()).collect()
    }

    /// 根据模型给出的名称找到工具。
    ///
    /// 模型只能调用注册表中明确存在的工具。
    pub fn execute(&self, call: &ToolCall, context: &ToolContext) -> String {
        self.execute_detailed(call, context).content
    }

    pub fn execute_detailed(&self, call: &ToolCall, context: &ToolContext) -> ToolExecution {
        let result = self
            .tools
            .get(&call.function.name)
            .ok_or_else(|| anyhow::anyhow!("未知工具：{}", call.function.name))
            .and_then(|tool| tool.execute_with_context(&call.function.arguments, context));

        match result {
            Ok(content) => ToolExecution {
                content,
                succeeded: true,
            },
            Err(error) => {
                let content = format!("工具执行失败：{error:#}");

                debug!(
                    call_id = %call.id,
                    tool = %call.function.name,
                    error = %format!("{error:#}"),
                    "工具执行失败，错误将作为 tool 消息返回给模型"
                );

                ToolExecution {
                    content,
                    succeeded: false,
                }
            }
        }
    }
}
