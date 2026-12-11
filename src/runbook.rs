//! 结构化 Runbook：一次审批、有界步骤、可恢复执行和脱敏结果。

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sha2::Digest;

pub const MAX_STEPS: usize = 16;
pub const MAX_TIMEOUT_SECS: u64 = 600;
pub const MAX_TOTAL_TIMEOUT_SECS: u64 = 3_600;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Runbook {
    pub id: String,
    pub goal: String,
    pub steps: Vec<RunbookStep>,
    #[serde(default = "default_total_timeout")]
    pub max_elapsed_seconds: u64,
}

fn default_total_timeout() -> u64 {
    MAX_TOTAL_TIMEOUT_SECS
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RunbookStep {
    pub id: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub writes: Vec<String>,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunbookStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunbookStepResult {
    pub id: String,
    pub status: RunbookStatus,
    pub attempt: u32,
    pub exit_code: Option<i32>,
    pub elapsed_ms: u64,
    pub stdout_log: String,
    pub stderr_log: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunbookResult {
    pub run_id: String,
    pub status: RunbookStatus,
    pub manifest_hash: String,
    pub verification: bool,
    pub can_resume: bool,
    pub steps: Vec<RunbookStepResult>,
}

impl Runbook {
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_identifier("runbook id", &self.id)?;
        if self.goal.trim().is_empty() || self.goal.len() > 2_000 {
            bail!("Runbook goal 不能为空且不能超过 2000 字节");
        }
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            bail!("Runbook 必须包含 1 到 {MAX_STEPS} 个步骤");
        }
        if !(1..=MAX_TOTAL_TIMEOUT_SECS).contains(&self.max_elapsed_seconds) {
            bail!("Runbook 总超时必须在 1 到 {MAX_TOTAL_TIMEOUT_SECS} 秒之间");
        }
        let mut ids = BTreeSet::new();
        let mut total_timeout = 0_u64;
        for step in &self.steps {
            validate_identifier("step id", &step.id)?;
            if !ids.insert(step.id.clone()) {
                bail!("Runbook 步骤 ID 重复：{}", step.id);
            }
            if !matches!(
                step.program.as_str(),
                "python"
                    | "python3"
                    | "pytest"
                    | "ffmpeg"
                    | "ffprobe"
                    | "cargo"
                    | "go"
                    | "gofmt"
                    | "npm"
                    | "git"
                    | "say"
            ) {
                bail!("Runbook 不允许程序：{}", step.program);
            }
            if step.args.len() > 64 || step.args.iter().any(|arg| arg.len() > 4_096) {
                bail!("步骤 {} 参数过多或单个参数超过 4096 字节", step.id);
            }
            if matches!(step.program.as_str(), "python" | "python3")
                && step.args.first().is_some_and(|arg| arg == "-c")
            {
                bail!("Runbook 不允许 python -c，必须使用项目内 .py 文件");
            }
            if matches!(step.program.as_str(), "python" | "python3")
                && step.args.first().is_some_and(|arg| arg == "-m")
                && !crate::tool::is_project_test(&step.program, &step.args)
            {
                bail!("Runbook 只允许 python -m pytest，不允许其他模块");
            }
            let timeout = step.timeout_secs.unwrap_or(60);
            if !(1..=MAX_TIMEOUT_SECS).contains(&timeout) {
                bail!("步骤 {} 超时必须在 1 到 {MAX_TIMEOUT_SECS} 秒之间", step.id);
            }
            total_timeout = total_timeout.saturating_add(timeout);
            if total_timeout > self.max_elapsed_seconds {
                bail!("Runbook 各步骤超时之和超过总预算");
            }
            for path in &step.writes {
                validate_relative_path(path)?;
            }
            for endpoint in &step.network {
                if endpoint.len() > 255
                    || endpoint.is_empty()
                    || endpoint.contains(['/', ' ', '\t', '\r', '\n', '"', '\\'])
                {
                    bail!("无效网络端点：{endpoint}");
                }
            }
            for (name, value) in &step.env {
                if name.len() > 64
                    || !name.chars().all(|character| {
                        character.is_ascii_uppercase()
                            || character.is_ascii_digit()
                            || character == '_'
                    })
                    || !name.starts_with(|character: char| character.is_ascii_uppercase())
                    || value.len() > 4_096
                {
                    bail!("步骤 {} 包含无效环境变量 {name}", step.id);
                }
            }
        }
        Ok(())
    }

    pub fn manifest_hash(&self) -> anyhow::Result<String> {
        Ok(format!(
            "sha256:{}",
            hex::encode(sha2::Sha256::digest(serde_json::to_vec(self)?))
        ))
    }

    pub fn verification(&self) -> bool {
        self.steps
            .last()
            .is_some_and(|step| crate::tool::is_project_test(&step.program, &step.args))
    }

    pub fn approval_manifest(&self) -> anyhow::Result<String> {
        let mut redacted = self.clone();
        for step in &mut redacted.steps {
            for (name, value) in &mut step.env {
                if is_sensitive_env(name) {
                    *value = "***".to_owned();
                }
            }
        }
        serde_json::to_string(&redacted).context("无法序列化脱敏 Runbook")
    }

    pub fn redact(&self, text: &str) -> String {
        let mut output = text.to_owned();
        for step in &self.steps {
            for (name, value) in &step.env {
                if is_sensitive_env(name) && !value.is_empty() {
                    output = output.replace(value, "***");
                }
            }
        }
        output
    }
}

fn validate_identifier(label: &str, value: &str) -> anyhow::Result<()> {
    if value.is_empty()
        || value.len() > 64
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        bail!("{label} 只能包含字母、数字、点、下划线和连字符，且不能超过 64 字节");
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> anyhow::Result<()> {
    let path = std::path::Path::new(path);
    if path.is_absolute()
        || path.components().any(|part| {
            !matches!(
                part,
                std::path::Component::CurDir | std::path::Component::Normal(_)
            )
        })
    {
        bail!("写入路径必须是工作区内相对路径");
    }
    Ok(())
}

fn is_sensitive_env(name: &str) -> bool {
    !matches!(
        name,
        "PATH"
            | "HOME"
            | "LANG"
            | "LC_ALL"
            | "TMPDIR"
            | "WORKDIR"
            | "IMAGE_POOL_DIR"
            | "LLM_BASE_URL"
            | "LLM_MODEL"
            | "TTS_VOICE"
            | "TTS_RATE"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runbook() -> Runbook {
        Runbook {
            id: "video".to_owned(),
            goal: "生成视频".to_owned(),
            steps: vec![RunbookStep {
                id: "test".to_owned(),
                program: "pytest".to_owned(),
                args: vec!["-q".to_owned()],
                timeout_secs: Some(60),
                writes: Vec::new(),
                network: Vec::new(),
                env: BTreeMap::from([("LLM_API_KEY".to_owned(), "secret".to_owned())]),
            }],
            max_elapsed_seconds: 60,
        }
    }

    #[test]
    fn validates_and_redacts_manifest_and_logs() {
        let book = runbook();
        book.validate().expect("合法 Runbook");
        assert!(book.verification());
        let approval = book.approval_manifest().expect("审批清单");
        assert!(!approval.contains("secret"));
        assert_eq!(book.redact("token=secret"), "token=***");
    }

    #[test]
    fn rejects_shell_code_paths_and_bad_endpoints() {
        let mut book = runbook();
        book.steps[0].program = "python3".to_owned();
        book.steps[0].args = vec!["-c".to_owned(), "print(1)".to_owned()];
        assert!(book.validate().is_err());
        let mut book = runbook();
        book.steps[0].network = vec!["https://example.com".to_owned()];
        assert!(book.validate().is_err());
        let mut book = runbook();
        book.steps[0].writes = vec!["../outside".to_owned()];
        assert!(book.validate().is_err());
    }
}
