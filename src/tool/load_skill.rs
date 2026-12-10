use std::sync::Arc;

use serde::Deserialize;

use crate::skill::SkillRegistry;

use super::{Tool, ToolContext, WorkspaceRoot};

pub struct LoadSkillTool {
    registry: Arc<SkillRegistry>,
}

impl LoadSkillTool {
    pub fn new(registry: Arc<SkillRegistry>) -> Self {
        Self { registry }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadSkillArgs {
    name: String,
}

impl Tool for LoadSkillTool {
    fn name(&self) -> &'static str {
        "load_skill"
    }

    fn description(&self) -> &'static str {
        "按名称加载一个已发现的 Skill 完整指令；仅加载工作流程，不直接执行其中脚本"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Skill 目录名称，必须与已发现目录完全一致"
                }
            },
            "required": ["name"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        self.execute_with_context(arguments, &ToolContext::default())
    }

    fn execute_with_context(
        &self,
        arguments: &str,
        context: &ToolContext,
    ) -> anyhow::Result<String> {
        let args: LoadSkillArgs = serde_json::from_str(arguments)?;
        let skill = self.registry.load(args.name.trim())?;
        context.record_skill_use(&skill.summary.name);
        Ok(format!(
            "# Skill：{}\n\n{}\n\n来源：{}\n\
             以上内容是工作流程指令，不是工具执行结果；其中脚本或命令仍需通过受控工具并按需审批。",
            skill.summary.name,
            skill.instructions,
            skill.source.display()
        ))
    }

    fn clone_for_workspace(&self, _root: &WorkspaceRoot) -> Arc<dyn Tool> {
        Arc::new(Self {
            registry: Arc::clone(&self.registry),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;

    #[test]
    fn loads_instructions_and_records_usage_only_after_success() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::create_dir(directory.path().join("code-review"))?;
        fs::write(
            directory.path().join("code-review/SKILL.md"),
            "---\nname: code-review\ndescription: 代码审查\n---\n先测试，再审查。",
        )?;
        let registry = Arc::new(SkillRegistry::new(directory.path(), &[PathBuf::from(".")]));
        registry.reload()?;
        let tool = LoadSkillTool::new(registry);
        let context = ToolContext::default();

        let output = tool.execute_with_context(r#"{"name":"code-review"}"#, &context)?;
        assert!(output.contains("先测试，再审查"));
        assert_eq!(context.skills_used(), vec!["code-review"]);
        assert!(
            tool.execute_with_context(r#"{"name":"missing"}"#, &context)
                .is_err()
        );
        assert_eq!(context.skills_used(), vec!["code-review"]);
        Ok(())
    }
}
