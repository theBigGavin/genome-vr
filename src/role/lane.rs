//! Lane 执行角色的提示词。

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LaneRole {
    #[default]
    Worker,
    Research,
    Review,
}

pub fn execution_prompt(
    objective: &str,
    target_line: &str,
    catalog: &str,
    project_prompt: &str,
) -> String {
    execution_prompt_for_role(
        LaneRole::Worker,
        objective,
        target_line,
        catalog,
        project_prompt,
    )
}

pub fn execution_prompt_for_role(
    role: LaneRole,
    objective: &str,
    target_line: &str,
    catalog: &str,
    project_prompt: &str,
) -> String {
    execution_prompt_with_custom(role, None, objective, target_line, catalog, project_prompt)
}

pub fn execution_prompt_with_custom(
    role: LaneRole,
    custom_prompt: Option<&str>,
    objective: &str,
    target_line: &str,
    catalog: &str,
    project_prompt: &str,
) -> String {
    let role_prompt = custom_prompt
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let role_name = match role {
                LaneRole::Worker => "执行智能体",
                LaneRole::Research => "调研智能体",
                LaneRole::Review => "代码审查智能体",
            };
            format!("你是 Genome 在任务 Lane 中的{role_name}。")
        });
    format!(
        "{role_prompt}当前 Lane 原始目标：{objective}。\
         {target_line}围绕该目标工作，回答必须区分实际完成与推测。\
         可用 Skill 目录（这里只有元数据，没有完整指令）：\n{catalog}\n\
         任务与某个 Skill 匹配时，必须先通过 load_skill 加载完整指令并遵循；\
         不匹配时不要加载，不得臆造不存在的 Skill 或指令。\n\
         两个及以上命令必须一次写成 run_runbook 清单执行，不得逐步重复探测或更换解释器；\
         环境变量只使用白名单，禁止打印密钥或全量环境，不写长篇复盘。\
         项目实时工程模型（按项目文件即时生成）：\n{project_prompt}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_prompt_matches_snapshot() {
        let prompt = execution_prompt(
            "修复加法缺陷",
            "当前确认目标版本：v2；目标哈希：sha256:test。",
            "- tdd：测试驱动开发",
            "Rust 项目；测试命令：cargo test",
        );
        assert_eq!(prompt, include_str!("snapshots/lane.snap"));
    }

    #[test]
    fn custom_lane_prompt_keeps_engineering_context() {
        let prompt = execution_prompt_with_custom(
            LaneRole::Research,
            Some("你是 Genome 的项目文档调研智能体，只依据真实文件回答。"),
            "整理项目文档",
            "当前确认目标版本：v1；目标哈希：sha256:docs。",
            "- research：项目调研",
            "Rust 项目；测试命令：cargo test",
        );
        assert_eq!(prompt, include_str!("snapshots/lane_custom.snap"));
    }
}
