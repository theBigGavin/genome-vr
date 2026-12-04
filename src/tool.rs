pub mod builtin;
mod list_dir;
pub mod mcp;
mod patch_file;
mod path;
mod process;
mod read_file;
mod run_command;
mod search_text;
mod write_file;

pub use builtin::BuiltinToolProvider;
pub use list_dir::ListDirTool;
pub use mcp::McpToolProvider;
pub use patch_file::PatchFileTool;
pub use read_file::ReadFileTool;
pub use run_command::{CommandApprover, RunCommandTool};
pub use search_text::SearchTextTool;
pub use write_file::{WriteApprover, WriteFileTool};

use std::{collections::BTreeMap, fmt, sync::Arc};

use anyhow::bail;
use tracing::{debug, info};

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
    fn name(&self) -> &str;

    fn description(&self) -> &str;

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

/// 工具发现阶段产生的完整元数据和执行器。
///
/// 名称和描述由 Registry 持有，不再依赖编译期静态字符串。
pub struct LoadedTool {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    pub tool: Arc<dyn Tool>,
}

impl fmt::Debug for LoadedTool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoadedTool")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("parameters", &self.parameters)
            .finish_non_exhaustive()
    }
}

impl LoadedTool {
    pub fn new<T: Tool + 'static>(tool: T) -> Self {
        Self::from_arc(Arc::new(tool))
    }

    pub fn from_arc(tool: Arc<dyn Tool>) -> Self {
        Self {
            name: tool.name().to_owned(),
            description: tool.description().to_owned(),
            parameters: tool.parameters(),
            tool,
        }
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::function(&self.name, &self.description, self.parameters.clone())
    }
}

/// 本地或远程工具来源。MCP Provider 将复用同一发现管线。
#[allow(async_fn_in_trait)]
pub trait ToolProvider {
    fn id(&self) -> &str;

    async fn discover(&mut self) -> anyhow::Result<Vec<LoadedTool>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolExecution {
    pub content: String,
    pub succeeded: bool,
}

/// 保存所有已注册工具，并统一生成声明和执行调用。
pub struct ToolRegistry {
    // BTreeMap 让工具按名称稳定排序，便于日志和测试。
    tools: BTreeMap<String, LoadedTool>,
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
        self.register_loaded(LoadedTool::new(tool))
    }

    pub fn register_loaded(&mut self, loaded: LoadedTool) -> anyhow::Result<()> {
        Self::validate_name(&loaded.name)?;
        if self.tools.contains_key(&loaded.name) {
            bail!("工具重复注册：{}", loaded.name);
        }

        debug!(tool = %loaded.name, "注册工具");
        self.tools.insert(loaded.name.clone(), loaded);
        Ok(())
    }

    /// 先完整发现与校验，再一次性注册，避免失败时留下半套工具。
    pub async fn load_from<P: ToolProvider>(&mut self, provider: &mut P) -> anyhow::Result<usize> {
        let provider_id = provider.id().to_owned();
        let loaded = provider.discover().await?;
        let mut names = std::collections::BTreeSet::new();

        for tool in &loaded {
            Self::validate_name(&tool.name)?;
            if self.tools.contains_key(&tool.name) || !names.insert(&tool.name) {
                bail!("工具提供方 {provider_id} 出现重复工具：{}", tool.name);
            }
        }

        let count = loaded.len();
        for tool in loaded {
            debug!(provider = provider_id, tool = %tool.name, "动态注册工具");
            self.tools.insert(tool.name.clone(), tool);
        }
        info!(provider = provider_id, count, "工具提供方加载完成");
        Ok(count)
    }

    fn validate_name(name: &str) -> anyhow::Result<()> {
        if name.trim().is_empty() {
            bail!("工具名称不能为空");
        }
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
        self.tools.values().map(LoadedTool::definition).collect()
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
            .and_then(|loaded| {
                loaded
                    .tool
                    .execute_with_context(&call.function.arguments, context)
            });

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

#[cfg(test)]
mod tests {
    use super::*;

    struct StaticProvider {
        tools: Vec<LoadedTool>,
    }

    impl ToolProvider for StaticProvider {
        fn id(&self) -> &str {
            "test"
        }

        async fn discover(&mut self) -> anyhow::Result<Vec<LoadedTool>> {
            Ok(std::mem::take(&mut self.tools))
        }
    }

    #[tokio::test]
    async fn provider_loading_is_atomic_on_duplicate_names() -> anyhow::Result<()> {
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool)?;

        let mut provider = StaticProvider {
            tools: vec![LoadedTool::new(ReadFileTool), LoadedTool::new(ListDirTool)],
        };
        let error = registry.load_from(&mut provider).await.unwrap_err();
        assert!(error.to_string().contains("重复工具"));
        assert_eq!(registry.len(), 1, "失败时不应部分加载 list_dir");
        Ok(())
    }
}
