pub mod builtin;
mod capability;
mod list_dir;
mod load_skill;
pub mod mcp;
mod patch_file;
mod path;
pub(crate) mod process;
mod read_file;
mod run_command;
mod run_runbook;
mod search_text;
mod test_command;
mod write_file;

pub use builtin::BuiltinToolProvider;
pub use capability::{CapabilityProbeTool, capabilities};
pub use list_dir::ListDirTool;
pub use load_skill::LoadSkillTool;
pub use mcp::{McpApprover, McpToolProvider};
pub use patch_file::PatchFileTool;
pub use path::{WorkspaceRoot, workspace_root};
pub use read_file::ReadFileTool;
pub use run_command::{CommandApprover, RunCommandTool};
pub use run_runbook::RunRunbookTool;
pub use search_text::SearchTextTool;
pub(crate) use test_command::is_project_test;
pub use write_file::{WriteApprover, WriteFileTool};

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use anyhow::bail;
use tracing::{debug, info};

use crate::{
    model::{ToolCall, ToolDefinition},
    skill::SkillRegistry,
};
use process::CancellationToken;

#[derive(Clone, Default)]
pub struct SkillUsageTracker {
    used: Arc<Mutex<BTreeSet<String>>>,
}

impl SkillUsageTracker {
    pub fn record(&self, name: &str) {
        if let Ok(mut used) = self.used.lock() {
            used.insert(name.to_owned());
        }
    }

    pub fn used(&self) -> Vec<String> {
        self.used
            .lock()
            .map(|used| used.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// 一次智能体任务共享的工具执行上下文。
#[derive(Clone, Default)]
pub struct ToolContext {
    cancellation: CancellationToken,
    skill_usage: SkillUsageTracker,
}

impl ToolContext {
    pub(crate) fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub(crate) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(crate) fn child(&self) -> Self {
        Self {
            cancellation: self.cancellation.child(),
            skill_usage: self.skill_usage.clone(),
        }
    }

    pub fn record_skill_use(&self, name: &str) {
        self.skill_usage.record(name);
    }

    pub fn skills_used(&self) -> Vec<String> {
        self.skill_usage.used()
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

    /// 本地文件工具必须创建独立工作区实例，不能修改原工具的根目录。
    /// MCP 不经过工作区克隆，远程连接继续共享。
    fn clone_for_workspace(&self, _root: &WorkspaceRoot) -> Arc<dyn Tool> {
        panic!("本地工具必须实现独立工作区克隆")
    }

    /// 审批型工具可覆盖为 broker 的等待上限；None 使用 Agent 的普通工具超时。
    fn execution_timeout(&self) -> Option<Duration> {
        None
    }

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
    pub source: String,
}

impl fmt::Debug for LoadedTool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoadedTool")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("parameters", &self.parameters)
            .field("source", &self.source)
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
            source: "manual".to_owned(),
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
    // 读写锁让重载可以原子替换一个 Provider，同时保留其他来源。
    tools: RwLock<BTreeMap<String, LoadedTool>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) -> anyhow::Result<()> {
        self.register_loaded(LoadedTool::new(tool))
    }

    pub fn register_loaded(&mut self, loaded: LoadedTool) -> anyhow::Result<()> {
        Self::validate_name(&loaded.name)?;
        let mut tools = self
            .tools
            .write()
            .map_err(|_| anyhow::anyhow!("工具注册表写锁已损坏"))?;
        if tools.contains_key(&loaded.name) {
            bail!("工具重复注册：{}", loaded.name);
        }

        debug!(tool = %loaded.name, "注册工具");
        tools.insert(loaded.name.clone(), loaded);
        Ok(())
    }

    /// 先完整发现与校验，再一次性注册，避免失败时留下半套工具。
    pub async fn load_from<P: ToolProvider>(&self, provider: &mut P) -> anyhow::Result<usize> {
        let provider_id = provider.id().to_owned();
        let loaded = provider.discover().await?;
        let mut names = std::collections::BTreeSet::new();

        {
            let existing = self
                .tools
                .read()
                .map_err(|_| anyhow::anyhow!("工具注册表读锁已损坏"))?;
            for tool in &loaded {
                Self::validate_name(&tool.name)?;
                if existing.contains_key(&tool.name) || !names.insert(&tool.name) {
                    bail!("工具提供方 {provider_id} 出现重复工具：{}", tool.name);
                }
            }
        }

        let count = loaded.len();
        let mut tools = self
            .tools
            .write()
            .map_err(|_| anyhow::anyhow!("工具注册表写锁已损坏"))?;
        for mut tool in loaded {
            debug!(provider = provider_id, tool = %tool.name, "动态注册工具");
            tool.source = provider_id.clone();
            tools.insert(tool.name.clone(), tool);
        }
        info!(provider = provider_id, count, "工具提供方加载完成");
        Ok(count)
    }

    /// 仅替换指定 Provider 的工具，其他来源和失败前的旧表保持不变。
    pub async fn reload_from<P: ToolProvider>(&self, provider: &mut P) -> anyhow::Result<usize> {
        let provider_id = provider.id().to_owned();
        let loaded = provider.discover().await?;
        let mut names = std::collections::BTreeSet::new();

        {
            let existing = self
                .tools
                .read()
                .map_err(|_| anyhow::anyhow!("工具注册表读锁已损坏"))?;
            for tool in &loaded {
                Self::validate_name(&tool.name)?;
                if !names.insert(&tool.name) {
                    bail!("工具提供方 {provider_id} 出现重复工具：{}", tool.name);
                }
                if existing.iter().any(|(name, existing_tool)| {
                    name == &tool.name && existing_tool.source != provider_id
                }) {
                    bail!("工具名称与其他提供方冲突：{}", tool.name);
                }
            }
        }

        let count = loaded.len();
        let mut tools = self
            .tools
            .write()
            .map_err(|_| anyhow::anyhow!("工具注册表写锁已损坏"))?;
        tools.retain(|_, tool| tool.source != provider_id);
        for mut tool in loaded {
            tool.source = provider_id.clone();
            tools.insert(tool.name.clone(), tool);
        }
        info!(provider = provider_id, count, "工具提供方热重载完成");
        Ok(count)
    }

    fn validate_name(name: &str) -> anyhow::Result<()> {
        if name.trim().is_empty() {
            bail!("工具名称不能为空");
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.tools.read().map(|tools| tools.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, name: &str) -> bool {
        self.tools
            .read()
            .map(|tools| tools.contains_key(name))
            .unwrap_or(false)
    }

    /// 为单个 Orchestrator 或后台执行器创建独立的工作区根目录快照。
    pub fn scoped_for_workspace(&self, root: &std::path::Path) -> Self {
        let source = self.tools.read().expect("工具注册表读锁已损坏");
        let root = workspace_root(root.to_path_buf());
        let mut scoped = Self::new();
        for loaded in source.values() {
            let tool = if loaded.source.starts_with("mcp:") {
                Arc::clone(&loaded.tool)
            } else {
                loaded.tool.clone_for_workspace(&root)
            };
            scoped
                .register_loaded(LoadedTool {
                    name: loaded.name.clone(),
                    description: loaded.description.clone(),
                    parameters: loaded.parameters.clone(),
                    tool,
                    source: loaded.source.clone(),
                })
                .expect("工作区工具快照注册失败");
        }
        scoped
    }

    /// 规划阶段仅暴露无副作用读取工具；未知副作用的 MCP 默认不开放。
    pub fn scoped_for_planning(&self) -> anyhow::Result<Self> {
        let source = self
            .tools
            .read()
            .map_err(|_| anyhow::anyhow!("工具注册表读锁已损坏"))?;
        let mut scoped = Self::new();
        for loaded in source.values() {
            if !matches!(
                loaded.name.as_str(),
                "read_file" | "list_dir" | "search_text"
            ) {
                continue;
            }
            scoped.register_loaded(LoadedTool {
                name: loaded.name.clone(),
                description: loaded.description.clone(),
                parameters: loaded.parameters.clone(),
                tool: Arc::clone(&loaded.tool),
                source: loaded.source.clone(),
            })?;
        }
        scoped.register(CapabilityProbeTool::default())?;
        Ok(scoped)
    }

    /// 按 Lane 过滤 MCP Server，并可选替换为受限 Skill 注册表。
    pub fn scoped_for_lane(
        &self,
        mcp_servers: Option<&[String]>,
        skills: Option<Arc<SkillRegistry>>,
    ) -> anyhow::Result<Self> {
        let source = self
            .tools
            .read()
            .map_err(|_| anyhow::anyhow!("工具注册表读锁已损坏"))?;
        let mut scoped = Self::new();
        for loaded in source.values() {
            if let Some(server) = loaded.source.strip_prefix("mcp:")
                && mcp_servers
                    .is_some_and(|allowed| !allowed.iter().any(|allowed| allowed == server))
            {
                continue;
            }
            if loaded.name == "load_skill"
                && let Some(skills) = &skills
            {
                if skills.summaries().is_empty() {
                    continue;
                }
                scoped.register_loaded(LoadedTool {
                    name: loaded.name.clone(),
                    description: loaded.description.clone(),
                    parameters: loaded.parameters.clone(),
                    tool: Arc::new(LoadSkillTool::new(Arc::clone(skills))),
                    source: loaded.source.clone(),
                })?;
                continue;
            }
            scoped.register_loaded(LoadedTool {
                name: loaded.name.clone(),
                description: loaded.description.clone(),
                parameters: loaded.parameters.clone(),
                tool: Arc::clone(&loaded.tool),
                source: loaded.source.clone(),
            })?;
        }
        Ok(scoped)
    }

    /// 每次模型请求都使用同一份注册表快照生成声明。
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .read()
            .map(|tools| tools.values().map(LoadedTool::definition).collect())
            .unwrap_or_default()
    }

    pub fn execution_timeout(&self, call: &ToolCall, default: Duration) -> Duration {
        match self.tools.read() {
            Ok(tools) => tools
                .get(&call.function.name)
                .and_then(|loaded| loaded.tool.execution_timeout())
                .unwrap_or(default),
            Err(_) => default,
        }
    }

    /// 根据模型给出的名称找到工具。
    ///
    /// 模型只能调用注册表中明确存在的工具。
    pub fn execute(&self, call: &ToolCall, context: &ToolContext) -> String {
        self.execute_detailed(call, context).content
    }

    pub fn execute_detailed(&self, call: &ToolCall, context: &ToolContext) -> ToolExecution {
        let result = match self.tools.read() {
            Ok(tools) => tools
                .get(&call.function.name)
                .ok_or_else(|| anyhow::anyhow!("未知工具：{}", call.function.name))
                .and_then(|loaded| {
                    loaded
                        .tool
                        .execute_with_context(&call.function.arguments, context)
                }),
            Err(_) => Err(anyhow::anyhow!("工具注册表读锁已损坏")),
        };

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

    struct DenyWrite;
    impl WriteApprover for DenyWrite {
        fn approve(
            &self,
            _path: &std::path::Path,
            _existing: Option<&str>,
            _new_content: &str,
        ) -> bool {
            false
        }
    }

    struct StaticProvider {
        id: String,
        tools: Vec<LoadedTool>,
    }

    impl StaticProvider {
        fn new(id: &str, tools: Vec<LoadedTool>) -> Self {
            Self {
                id: id.to_owned(),
                tools,
            }
        }
    }

    impl ToolProvider for StaticProvider {
        fn id(&self) -> &str {
            &self.id
        }

        async fn discover(&mut self) -> anyhow::Result<Vec<LoadedTool>> {
            Ok(std::mem::take(&mut self.tools))
        }
    }

    #[tokio::test]
    async fn provider_loading_is_atomic_on_duplicate_names() -> anyhow::Result<()> {
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(std::env::current_dir()?))?;

        let mut provider = StaticProvider::new(
            "test",
            vec![
                LoadedTool::new(ReadFileTool::new(std::env::current_dir()?)),
                LoadedTool::new(ListDirTool::new(std::env::current_dir()?)),
            ],
        );
        let error = registry.load_from(&mut provider).await.unwrap_err();
        assert!(error.to_string().contains("重复工具"));
        assert_eq!(registry.len(), 1, "失败时不应部分加载 list_dir");
        Ok(())
    }

    #[tokio::test]
    async fn reload_replaces_only_its_own_provider_and_preserves_on_failure() -> anyhow::Result<()>
    {
        let registry = ToolRegistry::new();
        registry
            .load_from(&mut StaticProvider::new(
                "alpha",
                vec![LoadedTool::new(ReadFileTool::new(std::env::current_dir()?))],
            ))
            .await?;
        registry
            .load_from(&mut StaticProvider::new(
                "beta",
                vec![LoadedTool::new(ListDirTool::new(std::env::current_dir()?))],
            ))
            .await?;

        registry
            .reload_from(&mut StaticProvider::new(
                "alpha",
                vec![LoadedTool::new(WriteFileTool::new(
                    std::env::current_dir()?,
                    Arc::new(DenyWrite),
                ))],
            ))
            .await?;
        assert!(!registry.contains("read_file"));
        assert!(registry.contains("write_file"));
        assert!(registry.contains("list_dir"));

        let error = registry
            .reload_from(&mut StaticProvider::new(
                "alpha",
                vec![LoadedTool::new(ListDirTool::new(std::env::current_dir()?))],
            ))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("冲突"));
        assert!(registry.contains("write_file"));
        assert!(registry.contains("list_dir"));
        Ok(())
    }

    #[test]
    fn workspace_clones_do_not_share_or_mutate_roots() -> anyhow::Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        std::fs::write(first.path().join("fact.txt"), "first")?;
        std::fs::write(second.path().join("fact.txt"), "second")?;
        let mut registry = ToolRegistry::new();
        registry.register(ReadFileTool::new(first.path().to_path_buf()))?;
        let first_scoped = registry.scoped_for_workspace(first.path());
        let second_scoped = registry.scoped_for_workspace(second.path());
        let call = ToolCall {
            id: "read-fact".to_owned(),
            function: crate::model::FunctionCall {
                name: "read_file".to_owned(),
                arguments: r#"{"path":"fact.txt"}"#.to_owned(),
            },
        };
        assert_eq!(
            first_scoped.execute(&call, &ToolContext::default()),
            "first"
        );
        assert_eq!(
            second_scoped.execute(&call, &ToolContext::default()),
            "second"
        );
        assert_eq!(registry.execute(&call, &ToolContext::default()), "first");
        Ok(())
    }
}
