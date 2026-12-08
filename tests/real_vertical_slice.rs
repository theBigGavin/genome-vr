//! 真实模型驱动的端到端垂直切片验收。
//!
//! 运行：cargo test --test real_vertical_slice -- --ignored --nocapture
//! 连接信息从 config.toml 读取；默认测试套件不会访问真实模型服务。

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use genome_vr::{
    config::Config,
    model::HttpProvider,
    orchestrator::Orchestrator,
    tool::{BuiltinToolProvider, CommandApprover, ToolRegistry, WriteApprover},
    work::{WorkStatus, WorkStore},
};

struct FixtureApproval {
    root: PathBuf,
}

impl WriteApprover for FixtureApproval {
    fn approve(&self, path: &Path, _existing: Option<&str>, _new_content: &str) -> bool {
        path == self.root.join("src/lib.rs")
    }
}

impl CommandApprover for FixtureApproval {
    fn approve(&self, program: &str, _args: &[String], working_dir: &Path) -> bool {
        program == "cargo" && working_dir == self.root
    }
}

#[tokio::test]
#[ignore = "需要 config.toml 中的真实模型服务，并会产生 API 调用"]
async fn repairs_a_failing_project_and_persists_real_test_evidence() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"real-slice-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    fs::write(
        root.join("src/lib.rs"),
        r#"pub fn add(left: i64, right: i64) -> i64 {
    left - right
}

#[cfg(test)]
mod tests {
    use super::add;

    #[test]
    fn adds_two_numbers() {
        assert_eq!(add(2, 3), 5);
    }
}
"#,
    )?;

    let initial = Command::new("cargo")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(!initial.status.success(), "测试夹具一开始就应该失败");

    let config = Config::load("config.toml")?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let provider = HttpProvider::new(client, config.clone());
    let limits = provider.agent_limits();
    let tools = Arc::new(ToolRegistry::new());
    let approval = Arc::new(FixtureApproval { root: root.clone() });
    let mut builtin =
        BuiltinToolProvider::new(root.clone(), approval.clone(), approval, config.tools);
    tools.load_from(&mut builtin).await?;

    let store = WorkStore::open(&root.join("work.db"))?;
    let mut orchestrator = Orchestrator::with_limits(provider, store, tools, limits)
        .with_project_root(root.clone())
        .with_vertical_slicing(true);
    let proposal = orchestrator
        .handle(
            "这是一个真实工程修复任务。src/lib.rs 中 add 的实现有缺陷，现有测试已经失败。\
             请先运行 cargo test 复现，再只修改 src/lib.rs 做最小修复，保留原测试不变，\
             最后重新运行 cargo test 验证。必须交付可运行且测试通过的加法行为。",
        )
        .await?;
    anyhow::ensure!(proposal.lane_id.is_none(), "执行前应先获得用户确认");
    let pending = orchestrator
        .pending_proposal()?
        .context("真实模型没有创建任务提案")?;

    let result = orchestrator
        .resolve_pending_proposal(true, &mut |_| {})
        .await
        .context("真实模型未能完成垂直切片修复")?;
    let lane_id = result.lane_id.context("执行结果没有关联 Lane")?;
    let slices = orchestrator.store().vertical_slice_items(&pending.id)?;
    anyhow::ensure!(!slices.is_empty(), "没有持久化垂直切片工作单");
    anyhow::ensure!(
        slices
            .iter()
            .all(|item| item.status == WorkStatus::Succeeded),
        "仍有未成功验收的切片：{slices:?}"
    );

    let messages = orchestrator.store().lane_messages(&lane_id)?;
    let has_real_test_success = messages.iter().enumerate().any(|(index, message)| {
        message.tool_calls.as_ref().is_some_and(|calls| {
            calls.iter().any(|call| {
                if call.function.name != "run_command"
                    || !call.function.arguments.contains("\"test\"")
                {
                    return false;
                }
                messages[index + 1..].iter().any(|candidate| {
                    candidate.role == "tool"
                        && candidate.tool_call_id.as_deref() == Some(call.id.as_str())
                        && candidate
                            .content
                            .as_deref()
                            .is_some_and(|content| content.contains("exit status: 0"))
                })
            })
        })
    });
    anyhow::ensure!(has_real_test_success, "Lane 中没有真实测试成功证据");

    let source = fs::read_to_string(root.join("src/lib.rs"))?;
    anyhow::ensure!(source.contains("left + right"), "add 实现没有被正确修复");
    anyhow::ensure!(
        source.contains("assert_eq!(add(2, 3), 5);"),
        "原有验收测试被改动"
    );
    let final_test = Command::new("cargo")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立复验仍然失败");

    println!("真实垂直切片验收通过：\n{}", result.answer);
    Ok(())
}
