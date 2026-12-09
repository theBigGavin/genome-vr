//! Lane 执行角色的提示词。

pub fn execution_prompt(
    objective: &str,
    target_line: &str,
    catalog: &str,
    project_prompt: &str,
) -> String {
    format!(
        "你是 Genome 在任务 Lane 中的执行智能体。当前 Lane 原始目标：{objective}。\
         {target_line}围绕该目标工作，回答必须区分实际完成与推测。\
         可用 Skill 目录（这里只有元数据，没有完整指令）：\n{catalog}\n\
         任务与某个 Skill 匹配时，必须先通过 load_skill 加载完整指令并遵循；\
         不匹配时不要加载，不得臆造不存在的 Skill 或指令。\n\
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
}
