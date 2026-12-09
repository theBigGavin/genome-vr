use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SliceContract {
    pub id: String,
    pub title: String,
    pub value: String,
    #[serde(alias = "input")]
    pub execution_input: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub test_seam: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default = "default_lane_type")]
    pub lane_type: String,
}

fn default_lane_type() -> String {
    "default".to_owned()
}

impl SliceContract {
    pub fn single(objective: &str, input: &str) -> Self {
        Self {
            id: "slice-1".to_owned(),
            title: objective.to_owned(),
            value: objective.to_owned(),
            execution_input: input.to_owned(),
            acceptance_criteria: vec!["满足当前目标，并提供真实验证证据".to_owned()],
            test_seam: None,
            dependencies: Vec::new(),
            lane_type: default_lane_type(),
        }
    }

    pub fn execution_prompt(&self, objective: &str) -> String {
        let acceptance = if self.acceptance_criteria.is_empty() {
            "满足切片价值并提供验证证据".to_owned()
        } else {
            self.acceptance_criteria.join("；")
        };
        format!(
            "当前垂直切片：{}\n切片价值：{}\n执行内容：\n{}\n验收条件：{}\n测试接缝：{}\n\
             该切片必须独立实现、验证和审查；不要把它退化为只完成某个技术层。\n原始目标：{}",
            self.title,
            self.value,
            self.execution_input,
            acceptance,
            self.test_seam
                .as_deref()
                .unwrap_or("优先复用项目现有测试接缝"),
            objective
        )
    }
}

#[derive(Clone, Debug)]
pub struct SlicePlan {
    slices: Vec<SliceContract>,
}

impl SlicePlan {
    pub fn new(slices: Vec<SliceContract>) -> anyhow::Result<Self> {
        if slices.is_empty() {
            bail!("至少需要一个垂直切片");
        }
        let mut ids = BTreeSet::new();
        for slice in &slices {
            if slice.id.trim().is_empty() || slice.title.trim().is_empty() {
                bail!("切片 ID 和标题不能为空");
            }
            if slice.value.trim().is_empty() || slice.execution_input.trim().is_empty() {
                bail!("切片 {} 缺少价值或执行内容", slice.id);
            }
            if !ids.insert(slice.id.clone()) {
                bail!("切片 ID 重复：{}", slice.id);
            }
            if slice
                .dependencies
                .iter()
                .any(|dependency| dependency == &slice.id)
            {
                bail!("切片不能依赖自己：{}", slice.id);
            }
        }
        for slice in &slices {
            for dependency in &slice.dependencies {
                if !ids.contains(dependency) {
                    bail!("切片 {} 依赖不存在的切片 {}", slice.id, dependency);
                }
            }
        }
        let plan = Self { slices };
        plan.validate_acyclic()?;
        Ok(plan)
    }

    pub fn single(objective: &str, input: &str) -> Self {
        Self {
            slices: vec![SliceContract::single(objective, input)],
        }
    }

    pub fn slices(&self) -> &[SliceContract] {
        &self.slices
    }

    pub fn frontier(&self, completed: &BTreeSet<String>) -> Vec<SliceContract> {
        self.slices
            .iter()
            .filter(|slice| !completed.contains(&slice.id))
            .filter(|slice| {
                slice
                    .dependencies
                    .iter()
                    .all(|dependency| completed.contains(dependency))
            })
            .cloned()
            .collect()
    }

    fn validate_acyclic(&self) -> anyhow::Result<()> {
        let dependencies = self
            .slices
            .iter()
            .map(|slice| (slice.id.clone(), slice.dependencies.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        for slice in &self.slices {
            visit(&slice.id, &dependencies, &mut visiting, &mut visited)?;
        }
        Ok(())
    }
}

fn visit(
    id: &str,
    dependencies: &BTreeMap<String, Vec<String>>,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> anyhow::Result<()> {
    if visited.contains(id) {
        return Ok(());
    }
    if !visiting.insert(id.to_owned()) {
        bail!("切片依赖存在环：{id}");
    }
    for dependency in dependencies.get(id).into_iter().flatten() {
        visit(dependency, dependencies, visiting, visited)?;
    }
    visiting.remove(id);
    visited.insert(id.to_owned());
    Ok(())
}

#[derive(Deserialize)]
struct SlicePlanDocument {
    slices: Vec<SliceContract>,
}

pub fn parse_slice_plan(content: &str) -> anyhow::Result<SlicePlan> {
    let trimmed = content.trim();
    let without_fence = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .unwrap_or(trimmed)
        .trim_start();
    let without_fence = without_fence
        .strip_suffix("```")
        .unwrap_or(without_fence)
        .trim();
    let document: SlicePlanDocument =
        serde_json::from_str(without_fence).with_context(|| "垂直切片规划不是有效 JSON")?;
    SlicePlan::new(document.slices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(id: &str, dependencies: &[&str]) -> SliceContract {
        SliceContract {
            id: id.to_owned(),
            title: format!("切片 {id}"),
            value: "可验证价值".to_owned(),
            execution_input: "完成端到端行为".to_owned(),
            acceptance_criteria: vec!["测试通过".to_owned()],
            test_seam: Some("现有测试".to_owned()),
            dependencies: dependencies.iter().map(|id| (*id).to_owned()).collect(),
            lane_type: default_lane_type(),
        }
    }

    #[test]
    fn frontier_follows_dependencies_and_exposes_parallel_slices() -> anyhow::Result<()> {
        let plan = SlicePlan::new(vec![
            slice("a", &[]),
            slice("b", &["a"]),
            slice("c", &["a"]),
            slice("d", &["b", "c"]),
        ])?;
        assert_eq!(plan.frontier(&BTreeSet::new())[0].id, "a");
        let frontier = plan.frontier(&BTreeSet::from(["a".to_owned()]));
        assert_eq!(
            frontier
                .iter()
                .map(|slice| slice.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "c"]
        );
        assert!(
            plan.frontier(&BTreeSet::from([
                "a".to_owned(),
                "b".to_owned(),
                "c".to_owned()
            ]))[0]
                .id
                == "d"
        );
        Ok(())
    }

    #[test]
    fn unknown_dependencies_and_cycles_are_rejected() {
        assert!(SlicePlan::new(vec![slice("a", &["missing"])]).is_err());
        assert!(SlicePlan::new(vec![slice("a", &["b"]), slice("b", &["a"])]).is_err());
    }

    #[test]
    fn parses_real_json_plan() -> anyhow::Result<()> {
        let plan = parse_slice_plan(
            r#"```json
            {"slices":[{"id":"one","title":"端到端行为","value":"可用功能","input":"实现并测试","acceptance_criteria":["测试通过"],"dependencies":[]}]}
            ```"#,
        )?;
        assert_eq!(plan.slices().len(), 1);
        assert!(
            plan.slices()[0]
                .execution_prompt("目标")
                .contains("垂直切片")
        );
        Ok(())
    }
}
