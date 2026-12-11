use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, bail};
use tracing::warn;

use crate::{
    config::ToolsConfig,
    skill::SkillRegistry,
    tool::{
        CommandApprover, ListDirTool, LoadSkillTool, LoadedTool, PatchFileTool, ReadFileTool,
        RunCommandTool, RunRunbookTool, SearchTextTool, ToolProvider, WriteApprover, WriteFileTool,
    },
};

/// 根据配置和宿主环境发现编译进二进制的本地工具。
pub struct BuiltinToolProvider {
    project_root: PathBuf,
    write_approver: Arc<dyn WriteApprover>,
    command_approver: Arc<dyn CommandApprover>,
    config: ToolsConfig,
    skills: Option<Arc<SkillRegistry>>,
    work_db: Option<PathBuf>,
}

impl BuiltinToolProvider {
    pub fn new(
        project_root: PathBuf,
        write_approver: Arc<dyn WriteApprover>,
        command_approver: Arc<dyn CommandApprover>,
        config: ToolsConfig,
    ) -> Self {
        Self {
            project_root,
            write_approver,
            command_approver,
            config,
            skills: None,
            work_db: None,
        }
    }

    pub fn with_skills(mut self, skills: Arc<SkillRegistry>) -> Self {
        self.skills = Some(skills);
        self
    }

    pub fn with_work_db(mut self, path: PathBuf) -> Self {
        self.work_db = Some(path);
        self
    }
}

impl ToolProvider for BuiltinToolProvider {
    fn id(&self) -> &str {
        "builtin"
    }

    async fn discover(&mut self) -> anyhow::Result<Vec<LoadedTool>> {
        let mut loaded = Vec::new();
        for name in &self.config.builtin {
            match name.as_str() {
                "read_file" => loaded.push(LoadedTool::new(ReadFileTool::new(
                    self.project_root.clone(),
                ))),
                "list_dir" => {
                    loaded.push(LoadedTool::new(ListDirTool::new(self.project_root.clone())))
                }
                "write_file" => loaded.push(LoadedTool::new(WriteFileTool::new(
                    self.project_root.clone(),
                    Arc::clone(&self.write_approver),
                ))),
                "patch_file" => loaded.push(LoadedTool::new(PatchFileTool::new(
                    self.project_root.clone(),
                    Arc::clone(&self.write_approver),
                ))),
                "run_command" => loaded.push(LoadedTool::new(RunCommandTool::new(
                    self.project_root.clone(),
                    Arc::clone(&self.command_approver),
                ))),
                "run_runbook" => {
                    let work_db = self
                        .work_db
                        .clone()
                        .context("Runbook 需要 WorkStore 路径")?;
                    loaded.push(LoadedTool::new(RunRunbookTool::new(
                        self.project_root.clone(),
                        Arc::clone(&self.command_approver),
                        work_db,
                    )))
                }
                "search_text" => match SearchTextTool::detect(self.project_root.clone()) {
                    Ok(search) => loaded.push(LoadedTool::new(search)),
                    Err(error) => {
                        warn!(error = %format!("{error:#}"), "rg 不可用，search_text 未加载");
                    }
                },
                "load_skill" => {
                    if let Some(registry) = &self.skills {
                        loaded.push(LoadedTool::new(LoadSkillTool::new(Arc::clone(registry))));
                    } else {
                        warn!("Skill 已禁用，load_skill 未加载");
                    }
                }
                unknown => bail!("未知内置工具：{unknown}"),
            }
        }
        Ok(loaded)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    struct DenyWrite;
    impl WriteApprover for DenyWrite {
        fn approve(&self, _path: &Path, _existing: Option<&str>, _new_content: &str) -> bool {
            false
        }
    }

    struct DenyCommand;
    impl CommandApprover for DenyCommand {
        fn approve(&self, _program: &str, _args: &[String], _working_dir: &Path) -> bool {
            false
        }
    }

    fn provider(config: ToolsConfig) -> BuiltinToolProvider {
        BuiltinToolProvider::new(
            PathBuf::from("."),
            Arc::new(DenyWrite),
            Arc::new(DenyCommand),
            config,
        )
    }

    #[tokio::test]
    async fn discovers_only_configured_builtins() -> anyhow::Result<()> {
        let mut provider = provider(ToolsConfig {
            builtin: vec!["read_file".to_owned(), "list_dir".to_owned()],
        });
        let loaded = provider.discover().await?;
        let names = loaded
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["read_file", "list_dir"]);
        Ok(())
    }

    #[tokio::test]
    async fn unknown_builtin_is_rejected() {
        let mut provider = provider(ToolsConfig {
            builtin: vec!["not_a_tool".to_owned()],
        });
        let error = provider.discover().await.unwrap_err();
        assert!(error.to_string().contains("未知内置工具"));
    }
}
