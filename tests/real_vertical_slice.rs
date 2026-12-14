//! 真实模型驱动的端到端垂直切片验收。
//!
//! 运行：cargo test --test real_vertical_slice -- --ignored --nocapture
//! 连接信息从 config.extends.toml 读取；默认测试套件不会访问真实模型服务。

mod common;
#[path = "common/daemon.rs"]
mod daemon;

use std::{fs, process::Command};

use anyhow::Context;
use common::EvaluationFixture;
use daemon::RealDaemon;
use genome_vr::work::WorkStatus;

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务，并会产生 API 调用"]
async fn repairs_a_failing_project_and_persists_real_test_evidence() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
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

    let daemon = RealDaemon::start(root.clone(), "src/lib.rs", &["cargo"], 16).await?;
    daemon
        .prompt(
            "这是一个真实工程修复任务。src/lib.rs 中 add 的实现有缺陷，现有测试已经失败。\
             请先运行 cargo test 复现，再只修改 src/lib.rs 做最小修复，保留原测试不变，\
             最后重新运行 cargo test 验证。必须交付可运行且测试通过的加法行为。",
        )
        .await?;
    let pending = daemon.pending()?;
    let slices = daemon
        .confirm_and_wait(&pending.id)
        .await
        .context("真实模型未能通过 daemon 完成垂直切片修复")?;
    anyhow::ensure!(!slices.is_empty(), "没有持久化垂直切片工作单");
    anyhow::ensure!(
        slices
            .iter()
            .all(|item| item.status == WorkStatus::Succeeded),
        "仍有未成功验收的切片：{slices:?}"
    );
    let lane_id = slices[0].lane_id.clone();
    let store = daemon.store()?;
    let messages = store.lane_messages(&lane_id)?;
    anyhow::ensure!(
        has_real_test_success(&messages),
        "Lane 中没有真实测试成功证据"
    );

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

    println!(
        "真实 daemon 垂直切片验收通过：\n{}",
        daemon.history().await?
    );
    Ok(())
}

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务，并会产生多轮 API 调用"]
async fn real_failure_resumes_same_slice_after_restart() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"real-recovery-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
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

    let mut daemon = RealDaemon::start(root.clone(), "src/lib.rs", &["cargo"], 1).await?;
    daemon
        .prompt(
            "修复 src/lib.rs 中 add 的实现缺陷。只规划一个端到端垂直切片，不要拆分复现与修复。\
             先读取文件并运行 cargo test 复现，只做最小修复，保留原测试，\
             最后重新运行 cargo test 验证。",
        )
        .await?;
    let original = daemon.pending().context("失败演练没有创建原提案")?;
    let original_slices = daemon.confirm_and_wait(&original.id).await?;
    anyhow::ensure!(original_slices.len() == 1, "失败演练应只有一个切片");
    anyhow::ensure!(original_slices[0].status == WorkStatus::Failed);
    let original_slice_id = original_slices[0].id.clone();
    let lane_id = original_slices[0].lane_id.clone();
    let store = daemon.store()?;
    let history_before = store.lane_messages(&lane_id)?.len();
    let failed_turns = store
        .lane_work_items(&lane_id)?
        .into_iter()
        .filter(|item| item.kind == "agent_turn" && item.status == WorkStatus::Failed)
        .count();
    anyhow::ensure!(failed_turns == 2, "有界修复应留下两次失败工作单");

    // 停止并重启真实 daemon：启动恢复必须重新打开同一提案、Lane 和切片。
    daemon.restart_with_limits(16).await?;
    let continuation = daemon.pending().context("启动后没有待确认恢复提案")?;
    anyhow::ensure!(continuation.id == original.id, "恢复时不应创建新计划");
    anyhow::ensure!(
        continuation.target_lane_id.as_deref() == Some(lane_id.as_str()),
        "恢复提案没有指向原 Lane"
    );
    let recovered = daemon
        .confirm_and_wait(&original.id)
        .await
        .context("真实模型未能通过 daemon 从失败切片恢复")?;

    let store = daemon.store()?;
    anyhow::ensure!(store.list_lanes()?.len() == 1, "恢复创建了新 Lane");
    anyhow::ensure!(recovered.len() == 1 && recovered[0].id == original_slice_id);
    anyhow::ensure!(recovered[0].status == WorkStatus::Succeeded);
    anyhow::ensure!(recovered[0].attempt == 2, "没有在原工作单上增加尝试次数");
    let messages = store.lane_messages(&lane_id)?;
    anyhow::ensure!(messages.len() > history_before, "恢复没有续写原 Lane 历史");
    anyhow::ensure!(
        messages.iter().any(|message| {
            message
                .content
                .as_deref()
                .is_some_and(|content| content.contains("宿主失败记录"))
        }),
        "原失败现场没有保留"
    );
    anyhow::ensure!(
        has_real_test_success(&messages),
        "恢复后没有真实测试成功证据"
    );

    let source = fs::read_to_string(root.join("src/lib.rs"))?;
    anyhow::ensure!(source.contains("left + right"), "恢复后仍未正确修复 add");
    anyhow::ensure!(source.contains("assert_eq!(add(2, 3), 5);"), "原测试被改动");
    let final_test = Command::new("cargo")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立复验仍然失败");

    println!(
        "真实 daemon 失败恢复验收通过：\n{}",
        daemon.history().await?
    );
    Ok(())
}

fn has_real_test_success(messages: &[genome_vr::model::Message]) -> bool {
    messages.iter().enumerate().any(|(index, message)| {
        message.tool_calls.as_ref().is_some_and(|calls| {
            calls.iter().any(|call| {
                messages[index + 1..].iter().any(|candidate| {
                    if candidate.role != "tool"
                        || candidate.tool_call_id.as_deref() != Some(call.id.as_str())
                    {
                        return false;
                    }
                    let Some(content) = candidate.content.as_deref() else {
                        return false;
                    };
                    match call.function.name.as_str() {
                        "run_command" => {
                            call.function.arguments.to_lowercase().contains("test")
                                && content.contains("exit status: 0")
                        }
                        "run_runbook" => {
                            let Ok(book) = serde_json::from_str::<genome_vr::runbook::Runbook>(
                                &call.function.arguments,
                            ) else {
                                return false;
                            };
                            let Ok(result) =
                                serde_json::from_str::<genome_vr::runbook::RunbookResult>(content)
                            else {
                                return false;
                            };
                            book.verification()
                                && result.verification
                                && result.status == genome_vr::runbook::RunbookStatus::Succeeded
                                && result.steps.last().is_some_and(|step| {
                                    step.exit_code == Some(0)
                                        && book
                                            .steps
                                            .last()
                                            .is_some_and(|expected| step.id == expected.id)
                                })
                        }
                        _ => false,
                    }
                })
            })
        })
    })
}

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务和本机 Node/npm，会产生 API 调用"]
async fn real_node_slice_generates_npm_test_evidence() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(root.join("test"))?;
    fs::write(
        root.join("package.json"),
        r#"{"name":"real-node-slice","private":true,"scripts":{"test":"node --test"}}"#,
    )?;
    fs::write(
        root.join("src/math.js"),
        "function add(left, right) {\n  return left - right;\n}\n\nmodule.exports = { add };\n",
    )?;
    fs::write(
        root.join("test/math.test.js"),
        r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { add } = require('../src/math');

test('adds two numbers', () => {
  assert.equal(add(2, 3), 5);
});
"#,
    )?;
    let initial = Command::new("npm")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(!initial.status.success(), "Node 测试夹具一开始就应该失败");

    let daemon = RealDaemon::start(root.clone(), "src/math.js", &["npm"], 16).await?;
    daemon
        .prompt(
            "修复 src/math.js 中 add 的实现缺陷。先运行 npm test 复现失败，\
             只修改 src/math.js 做最小修复，保留 test/math.test.js 不变，\
             最后重新运行 npm test 验证。不要安装依赖或修改 package.json。",
        )
        .await?;
    let pending = daemon.pending().context("Node 工程测试没有创建任务提案")?;
    let slices = daemon
        .confirm_and_wait(&pending.id)
        .await
        .context("真实模型未能通过 daemon 完成 Node 垂直切片")?;
    anyhow::ensure!(!slices.is_empty());
    anyhow::ensure!(
        slices
            .iter()
            .all(|item| item.status == WorkStatus::Succeeded),
        "Node 切片未通过验收：{slices:?}"
    );
    let lane_id = slices[0].lane_id.clone();
    let store = daemon.store()?;
    let agent_turn = store
        .lane_work_items(&lane_id)?
        .into_iter()
        .rfind(|item| item.kind == "agent_turn")
        .context("Node 切片缺少 Agent 工作单")?;
    let evidence = store.evidence_for_work_item(&agent_turn.id)?;
    anyhow::ensure!(
        evidence.iter().any(|record| record.kind == "test_success"),
        "当前 Node 工作单没有 test_success"
    );
    let messages = store.lane_messages(&lane_id)?;
    anyhow::ensure!(
        has_real_test_success(&messages),
        "Lane 中没有 npm 测试成功输出"
    );

    let source = fs::read_to_string(root.join("src/math.js"))?;
    anyhow::ensure!(source.contains("left + right"), "Node add 实现未正确修复");
    let test_source = fs::read_to_string(root.join("test/math.test.js"))?;
    anyhow::ensure!(
        test_source.contains("assert.equal(add(2, 3), 5);"),
        "Node 原测试被改动"
    );
    let final_test = Command::new("npm")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立复验 Node 测试失败");

    println!("真实 daemon Node 验收通过：\n{}", daemon.history().await?);
    Ok(())
}

#[tokio::test]
#[ignore = "需要 config.extends.toml 中的真实模型服务和本机 Go，会产生 API 调用"]
async fn real_go_slice_generates_go_test_evidence() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
    fs::write(root.join("go.mod"), "module real-go-slice\n\ngo 1.22\n")?;
    fs::write(
        root.join("math.go"),
        "package math\n\nfunc Add(left, right int) int {\n\treturn left - right\n}\n",
    )?;
    fs::write(
        root.join("math_test.go"),
        "package math\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(2, 3) != 5 {\n\t\tt.Fatalf(\"Add(2, 3) = %d, want 5\", Add(2, 3))\n\t}\n}\n",
    )?;
    let initial = Command::new("go")
        .args(["test", "./..."])
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(!initial.status.success(), "Go 测试夹具一开始就应该失败");

    let daemon = RealDaemon::start(root.clone(), "math.go", &["go", "gofmt"], 16).await?;
    daemon
        .prompt(
            "修复 math.go 中 Add 的实现缺陷。先运行 go test ./... 复现失败，\
             只修改 math.go 做最小修复，保留 math_test.go 不变，\
             最后重新运行 go test ./... 验证。不要新增依赖或修改 go.mod。",
        )
        .await?;
    let pending = daemon.pending().context("Go 工程测试没有创建任务提案")?;
    let slices = daemon
        .confirm_and_wait(&pending.id)
        .await
        .context("真实模型未能通过 daemon 完成 Go 垂直切片")?;
    anyhow::ensure!(!slices.is_empty());
    anyhow::ensure!(
        slices
            .iter()
            .all(|item| item.status == WorkStatus::Succeeded),
        "Go 切片未通过验收：{slices:?}"
    );
    let lane_id = slices[0].lane_id.clone();
    let store = daemon.store()?;
    let agent_turn = store
        .lane_work_items(&lane_id)?
        .into_iter()
        .rfind(|item| item.kind == "agent_turn")
        .context("Go 切片缺少 Agent 工作单")?;
    let evidence = store.evidence_for_work_item(&agent_turn.id)?;
    anyhow::ensure!(
        evidence.iter().any(|record| record.kind == "test_success"),
        "当前 Go 工作单没有 test_success"
    );
    let messages = store.lane_messages(&lane_id)?;
    anyhow::ensure!(
        has_real_test_success(&messages),
        "Lane 中没有 Go 测试成功输出"
    );

    let source = fs::read_to_string(root.join("math.go"))?;
    anyhow::ensure!(source.contains("left + right"), "Go Add 实现未正确修复");
    let test_source = fs::read_to_string(root.join("math_test.go"))?;
    anyhow::ensure!(test_source.contains("if Add(2, 3) != 5"), "Go 原测试被改动");
    let final_test = Command::new("go")
        .args(["test", "./..."])
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立复验 Go 测试失败");

    println!("真实 daemon Go 验收通过：\n{}", daemon.history().await?);
    Ok(())
}
