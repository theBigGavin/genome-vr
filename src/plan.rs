use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::slice::{DagBudget, SliceContract, SlicePlan};

pub const PLAN_NOTE_TITLE: &str = "结构化执行规划";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanAlternative {
    pub name: String,
    pub tradeoff: String,
}

/// 确认前的结构化执行规划；原始 JSON 同时保存在讨论笔记中，供执行与恢复使用。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskPlan {
    #[serde(default = "default_task_class")]
    pub task_class: String,
    #[serde(default = "default_plan_summary")]
    pub summary: String,
    #[serde(default)]
    pub facts: Vec<String>,
    #[serde(default)]
    pub unknowns: Vec<String>,
    #[serde(default)]
    pub capability_gaps: Vec<String>,
    #[serde(default)]
    pub alternatives: Vec<PlanAlternative>,
    #[serde(default = "default_selected_approach")]
    pub selected_approach: String,
    pub slices: Vec<SliceContract>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default = "default_plan_budget")]
    pub budget: String,
    #[serde(default)]
    pub execution_budget: DagBudget,
}

fn default_task_class() -> String {
    "unspecified".to_owned()
}

fn default_plan_summary() -> String {
    "按已确认目标执行".to_owned()
}

fn default_selected_approach() -> String {
    "按切片依赖执行并保留真实证据".to_owned()
}

fn default_plan_budget() -> String {
    "遵循宿主默认步骤、工具调用和修复上限".to_owned()
}

impl TaskPlan {
    pub fn validate(&self) -> anyhow::Result<()> {
        for (name, value) in [
            ("task_class", &self.task_class),
            ("summary", &self.summary),
            ("selected_approach", &self.selected_approach),
            ("budget", &self.budget),
        ] {
            if value.trim().is_empty() {
                bail!("规划字段 {name} 不能为空");
            }
        }
        SlicePlan::new_with_budget(self.slices.clone(), self.execution_budget.clone())
            .context("规划切片无效")?;
        Ok(())
    }

    pub fn render_markdown(&self) -> String {
        let mut output = format!("### 执行规划\n\n{}\n", self.summary);
        push_list(&mut output, "已核查事实", &self.facts);
        push_list(&mut output, "未决问题", &self.unknowns);
        push_list(&mut output, "能力缺口", &self.capability_gaps);
        if !self.alternatives.is_empty() {
            output.push_str("\n**备选方案**\n");
            for alternative in &self.alternatives {
                output.push_str(&format!(
                    "- {}：{}\n",
                    alternative.name, alternative.tradeoff
                ));
            }
        }
        output.push_str(&format!(
            "\n**推荐路径**\n{}\n\n**资源预算**\n{}\n\n**宿主执行预算**\n```json\n{}\n```\n",
            self.selected_approach,
            self.budget,
            serde_json::to_string_pretty(&self.execution_budget)
                .unwrap_or_else(|_| "预算序列化失败".to_owned())
        ));
        push_list(&mut output, "风险与恢复边界", &self.risks);
        output.push_str("\n**垂直切片**\n");
        for slice in &self.slices {
            let dependencies = if slice.dependencies.is_empty() {
                "无".to_owned()
            } else {
                slice.dependencies.join("、")
            };
            output.push_str(&format!(
                "- `{}` {}（Lane：{}；依赖：{}）\n  价值：{}\n  验收：{}\n",
                slice.id,
                slice.title,
                slice.lane_type,
                dependencies,
                slice.value,
                if slice.acceptance_criteria.is_empty() {
                    "提供真实验证证据".to_owned()
                } else {
                    slice.acceptance_criteria.join("；")
                }
            ));
        }
        output
    }
}

fn push_list(output: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    output.push_str(&format!("\n**{title}**\n"));
    for item in items {
        output.push_str(&format!("- {item}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_validates_and_renders_execution_contract() -> anyhow::Result<()> {
        let plan = TaskPlan {
            task_class: "code_change".to_owned(),
            summary: "先验证环境，再交付最小视频闭环".to_owned(),
            facts: vec!["尚未安装 ffmpeg".to_owned()],
            unknowns: vec!["TTS 模型位置待确认".to_owned()],
            capability_gaps: vec!["需要安装 ffmpeg".to_owned()],
            alternatives: vec![PlanAlternative {
                name: "直接生成".to_owned(),
                tradeoff: "快但无法验证".to_owned(),
            }],
            selected_approach: "先补齐能力再实现".to_owned(),
            slices: vec![SliceContract::single("视频闭环", "生成并验证 3 秒视频")],
            risks: vec!["外部模型不可用则保留失败".to_owned()],
            budget: "最多 2 次模型修复".to_owned(),
            execution_budget: DagBudget::default(),
        };
        plan.validate()?;
        let rendered = plan.render_markdown();
        assert!(rendered.contains("能力缺口"));
        assert!(rendered.contains("slice-1"));
        let restored: TaskPlan = serde_json::from_str(&serde_json::to_string(&plan)?)?;
        assert_eq!(restored, plan);
        Ok(())
    }
}
