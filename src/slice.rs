use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AcceptanceCriterion {
    Test {
        program: String,
        #[serde(default)]
        args: Vec<String>,
    },
    Artifact {
        path: String,
        #[serde(default = "default_min_artifact_bytes")]
        min_bytes: u64,
    },
    Media {
        path: String,
        width: u32,
        height: u32,
        min_duration_ms: u64,
        max_duration_ms: u64,
        #[serde(default)]
        require_audio: bool,
    },
}

fn default_min_artifact_bytes() -> u64 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetryPolicy {
    #[serde(default = "default_attempts_per_dispatch")]
    pub max_attempts_per_dispatch: u32,
}

fn default_attempts_per_dispatch() -> u32 {
    2
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts_per_dispatch: default_attempts_per_dispatch(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    #[default]
    FailFast,
    ContinueIndependent,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DagBudget {
    #[serde(default = "default_max_slices")]
    pub max_slices: usize,
    #[serde(default = "default_max_parallel")]
    pub max_parallel: usize,
    #[serde(default = "default_max_slice_attempts")]
    pub max_slice_attempts: u32,
    #[serde(default = "default_max_total_slice_attempts")]
    pub max_total_slice_attempts: u32,
    #[serde(default = "default_max_elapsed_seconds")]
    pub max_elapsed_seconds: u64,
    #[serde(default = "default_max_resume_count")]
    pub max_resume_count: u32,
    #[serde(default = "default_max_repeated_errors")]
    pub max_repeated_errors: u32,
}

fn default_max_slices() -> usize {
    16
}
fn default_max_parallel() -> usize {
    4
}
fn default_max_slice_attempts() -> u32 {
    4
}
fn default_max_total_slice_attempts() -> u32 {
    32
}
fn default_max_elapsed_seconds() -> u64 {
    7_200
}
fn default_max_resume_count() -> u32 {
    8
}
fn default_max_repeated_errors() -> u32 {
    2
}

impl Default for DagBudget {
    fn default() -> Self {
        Self {
            max_slices: default_max_slices(),
            max_parallel: default_max_parallel(),
            max_slice_attempts: default_max_slice_attempts(),
            max_total_slice_attempts: default_max_total_slice_attempts(),
            max_elapsed_seconds: default_max_elapsed_seconds(),
            max_resume_count: default_max_resume_count(),
            max_repeated_errors: default_max_repeated_errors(),
        }
    }
}

impl DagBudget {
    fn validate(&self) -> anyhow::Result<()> {
        if !(1..=64).contains(&self.max_slices) {
            bail!("max_slices 必须在 1 到 64 之间");
        }
        if !(1..=16).contains(&self.max_parallel) || self.max_parallel > self.max_slices {
            bail!("max_parallel 必须在 1 到 16 之间且不能超过 max_slices");
        }
        if !(1..=16).contains(&self.max_slice_attempts) {
            bail!("max_slice_attempts 必须在 1 到 16 之间");
        }
        if !(self.max_slice_attempts..=256).contains(&self.max_total_slice_attempts) {
            bail!("max_total_slice_attempts 必须不小于单切片上限且不能超过 256");
        }
        if !(60..=86_400).contains(&self.max_elapsed_seconds) {
            bail!("max_elapsed_seconds 必须在 60 到 86400 之间");
        }
        if self.max_resume_count > 32 || !(1..=8).contains(&self.max_repeated_errors) {
            bail!("max_resume_count 不能超过 32，max_repeated_errors 必须在 1 到 8 之间");
        }
        Ok(())
    }
}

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
    pub acceptance: Vec<AcceptanceCriterion>,
    #[serde(default)]
    pub test_seam: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub exclusive_resources: Vec<String>,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default)]
    pub failure_policy: FailurePolicy,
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
            acceptance: Vec::new(),
            test_seam: None,
            dependencies: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            exclusive_resources: Vec::new(),
            retry: RetryPolicy::default(),
            failure_policy: FailurePolicy::default(),
            lane_type: default_lane_type(),
        }
    }

    pub fn execution_prompt(&self, objective: &str) -> String {
        let acceptance = if self.acceptance_criteria.is_empty() {
            "满足切片价值并提供验证证据".to_owned()
        } else {
            self.acceptance_criteria.join("；")
        };
        let machine_contract = serde_json::json!({
            "inputs": self.inputs,
            "outputs": self.outputs,
            "exclusive_resources": self.exclusive_resources,
            "acceptance": self.acceptance,
            "retry": self.retry,
            "failure_policy": self.failure_policy,
        });
        format!(
            "当前垂直切片：{}\n切片价值：{}\n执行内容：\n{}\n验收条件：{}\n测试接缝：{}\n\
             结构化执行合同：{}\n\
             若 acceptance 包含 test，必须在当前工作单的最后修改之后，以完全一致的 program/args 成功运行它，\
             并将它保持为当前工作单的最后一次项目测试；其他测试必须排在它之前，恢复或补充读取后仍需重跑。\
             历史工作单、不同参数或 test_stale 均不能验收。\n\
             该切片必须独立实现、验证和审查；不要把它退化为只完成某个技术层。\n原始目标：{}",
            self.title,
            self.value,
            self.execution_input,
            acceptance,
            self.test_seam
                .as_deref()
                .unwrap_or("优先复用项目现有测试接缝"),
            machine_contract,
            objective
        )
    }
}

#[derive(Clone, Debug)]
pub struct SlicePlan {
    slices: Vec<SliceContract>,
    budget: DagBudget,
}

impl SlicePlan {
    pub fn new(slices: Vec<SliceContract>) -> anyhow::Result<Self> {
        Self::new_with_budget(slices, DagBudget::default())
    }

    pub fn new_with_budget(
        mut slices: Vec<SliceContract>,
        budget: DagBudget,
    ) -> anyhow::Result<Self> {
        budget.validate()?;
        if slices.is_empty() {
            bail!("至少需要一个垂直切片");
        }
        if slices.len() > budget.max_slices {
            bail!("切片数量 {} 超过预算 {}", slices.len(), budget.max_slices);
        }
        let mut ids = BTreeSet::new();
        for slice in &slices {
            if slice.id.trim().is_empty() || slice.title.trim().is_empty() {
                bail!("切片 ID 和标题不能为空");
            }
            if slice.value.trim().is_empty() || slice.execution_input.trim().is_empty() {
                bail!("切片 {} 缺少价值或执行内容", slice.id);
            }
            if !(1..=4).contains(&slice.retry.max_attempts_per_dispatch) {
                bail!("切片 {} 单轮执行次数必须在 1 到 4 之间", slice.id);
            }
            if !ids.insert(slice.id.clone()) {
                bail!("切片 ID 重复：{}", slice.id);
            }
            for (field, values) in [
                ("inputs", &slice.inputs),
                ("outputs", &slice.outputs),
                ("exclusive_resources", &slice.exclusive_resources),
            ] {
                if values.iter().any(|value| value.trim().is_empty()) {
                    bail!("切片 {} 的 {field} 不能包含空名称", slice.id);
                }
            }
            for criterion in &slice.acceptance {
                validate_acceptance(criterion)?;
            }
        }

        let mut producers = BTreeMap::new();
        for (index, slice) in slices.iter().enumerate() {
            for output in &slice.outputs {
                if producers.insert(output.clone(), index).is_some() {
                    bail!("产物 {output} 由多个切片输出，无法确定依赖");
                }
            }
        }
        let mut resource_users = BTreeMap::<String, usize>::new();
        for index in 0..slices.len() {
            for input in slices[index].inputs.clone() {
                if let Some(producer) = producers.get(&input).copied() {
                    if producer == index {
                        bail!("切片 {} 不能消费自己的产物 {input}", slices[index].id);
                    }
                    let dependency = slices[producer].id.clone();
                    if !slices[index].dependencies.contains(&dependency) {
                        slices[index].dependencies.push(dependency);
                    }
                }
            }
            for resource in slices[index].exclusive_resources.clone() {
                if let Some(previous) = resource_users.insert(resource.clone(), index) {
                    let dependency = slices[previous].id.clone();
                    if !slices[index].dependencies.contains(&dependency) {
                        slices[index].dependencies.push(dependency);
                    }
                }
            }
        }
        for slice in &slices {
            for dependency in &slice.dependencies {
                if dependency == &slice.id {
                    bail!("切片不能依赖自己：{}", slice.id);
                }
                if !ids.contains(dependency) {
                    bail!("切片 {} 依赖不存在的切片 {}", slice.id, dependency);
                }
            }
        }
        let plan = Self { slices, budget };
        plan.validate_acyclic()?;
        Ok(plan)
    }

    pub fn single(objective: &str, input: &str) -> Self {
        Self {
            slices: vec![SliceContract::single(objective, input)],
            budget: DagBudget::default(),
        }
    }

    pub fn slices(&self) -> &[SliceContract] {
        &self.slices
    }

    pub fn budget(&self) -> &DagBudget {
        &self.budget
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

fn validate_acceptance(criterion: &AcceptanceCriterion) -> anyhow::Result<()> {
    match criterion {
        AcceptanceCriterion::Test { program, args } => {
            if !crate::tool::is_project_test(program, args) {
                bail!(
                    "结构化 test 验收必须使用受支持的测试命令：{program} {}",
                    args.join(" ")
                );
            }
        }
        AcceptanceCriterion::Artifact { path, min_bytes } => {
            validate_artifact_path(path)?;
            if *min_bytes == 0 {
                bail!("artifact.min_bytes 必须大于零");
            }
        }
        AcceptanceCriterion::Media {
            path,
            width,
            height,
            min_duration_ms,
            max_duration_ms,
            ..
        } => {
            validate_artifact_path(path)?;
            if *width == 0
                || *height == 0
                || *min_duration_ms == 0
                || min_duration_ms > max_duration_ms
            {
                bail!("媒体验收的尺寸和时长范围无效");
            }
        }
    }
    Ok(())
}

fn validate_artifact_path(path: &str) -> anyhow::Result<()> {
    let path = std::path::Path::new(path);
    if path.is_absolute()
        || path.components().any(|part| {
            !matches!(
                part,
                std::path::Component::CurDir | std::path::Component::Normal(_)
            )
        })
    {
        bail!("验收产物必须是工作区内的相对路径");
    }
    Ok(())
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
    #[serde(default)]
    execution_budget: DagBudget,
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
    SlicePlan::new_with_budget(document.slices, document.execution_budget)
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
            acceptance: Vec::new(),
            test_seam: Some("现有测试".to_owned()),
            dependencies: dependencies.iter().map(|id| (*id).to_owned()).collect(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            exclusive_resources: Vec::new(),
            retry: RetryPolicy::default(),
            failure_policy: FailurePolicy::default(),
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
        let prompt = plan.slices()[0].execution_prompt("目标");
        assert!(prompt.contains("垂直切片"));
        assert!(prompt.contains("完全一致的 program/args"));
        assert!(prompt.contains("最后一次项目测试"));
        assert!(prompt.contains("test_stale"));
        Ok(())
    }

    #[test]
    fn artifact_and_exclusive_resource_dependencies_are_inferred() -> anyhow::Result<()> {
        let mut consumer = slice("consumer", &[]);
        consumer.inputs = vec!["report.md".to_owned()];
        consumer.exclusive_resources = vec!["workspace".to_owned()];
        let mut producer = slice("producer", &[]);
        producer.outputs = vec!["report.md".to_owned()];
        let mut later = slice("later", &[]);
        later.exclusive_resources = vec!["workspace".to_owned()];
        let plan = SlicePlan::new(vec![consumer, producer, later])?;
        assert_eq!(plan.slices()[0].dependencies, vec!["producer"]);
        assert_eq!(plan.slices()[2].dependencies, vec!["consumer"]);
        Ok(())
    }

    #[test]
    fn duplicate_artifacts_and_invalid_machine_acceptance_are_rejected() {
        let mut first = slice("first", &[]);
        first.outputs = vec!["same.mp4".to_owned()];
        let mut second = slice("second", &[]);
        second.outputs = vec!["same.mp4".to_owned()];
        assert!(SlicePlan::new(vec![first, second]).is_err());

        let mut invalid = slice("invalid", &[]);
        invalid.acceptance = vec![AcceptanceCriterion::Test {
            program: "python3".to_owned(),
            args: vec!["pipeline.py".to_owned()],
        }];
        assert!(SlicePlan::new(vec![invalid]).is_err());
    }

    #[test]
    fn slice_count_and_parallel_budget_are_enforced() {
        let budget = DagBudget {
            max_slices: 1,
            max_parallel: 1,
            ..DagBudget::default()
        };
        assert!(
            SlicePlan::new_with_budget(vec![slice("a", &[]), slice("b", &[])], budget).is_err()
        );
        let invalid = DagBudget {
            max_parallel: 17,
            ..DagBudget::default()
        };
        assert!(SlicePlan::new_with_budget(vec![slice("a", &[])], invalid).is_err());
    }
}
