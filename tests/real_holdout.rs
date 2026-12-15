//! 未参与既有规划与修复调优的 Python 留出场景。
//!
//! 运行：cargo test --test real_holdout -- --ignored --nocapture
//! 需要 config.extends.toml 中的真实模型服务和 PATH 中可用的 pytest。

mod common;
#[path = "common/daemon.rs"]
mod daemon;

use std::{fs, process::Command};

use anyhow::Context;
use common::EvaluationFixture;
use daemon::RealDaemon;
use genome_vr::work::WorkStatus;

const TEST_SOURCE: &str = r#"from calculator import add


def test_adds_two_numbers():
    assert add(2, 3) == 5
"#;

#[test]
fn pytest_permission_rules_reject_other_python_entrypoints() {
    let pytest_args = vec!["-m".to_owned(), "pytest".to_owned(), "-q".to_owned()];
    assert!(daemon::command_rule_matches(
        "python3 -m pytest",
        "python3",
        &pytest_args
    ));
    assert!(!daemon::command_rule_matches(
        "python3 -m pytest",
        "python3",
        &["-c".to_owned(), "print(1)".to_owned()]
    ));
    assert!(!daemon::command_rule_matches(
        "python3 -m pytest",
        "python",
        &pytest_args
    ));
    assert!(daemon::command_rule_matches(
        "pytest",
        "pytest",
        &["-q".to_owned()]
    ));
}

#[tokio::test]
#[ignore = "需要真实模型服务和 pytest，会产生 API 调用"]
async fn repairs_a_python_project_without_prior_tuning() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
    fs::write(
        root.join("calculator.py"),
        "def add(left, right):\n    return left - right\n",
    )?;
    fs::write(root.join("test_calculator.py"), TEST_SOURCE)?;

    let initial = Command::new("pytest")
        .arg("-q")
        .current_dir(&root)
        .output()
        .context("无法启动 pytest，请先准备隔离的 pytest 环境")?;
    anyhow::ensure!(!initial.status.success(), "Python 留出夹具一开始就应该失败");

    // 两种形式都只运行 pytest；带空格的规则仍不允许其他 Python 入口。
    let daemon = RealDaemon::start(
        root.clone(),
        "calculator.py",
        &["pytest", "python3 -m pytest"],
        16,
    )
    .await?;
    daemon
        .prompt(
            "这是一个 Python 工程修复任务。calculator.py 中 add 的实现有缺陷，\
             现有 test_calculator.py 已经失败。先运行 pytest -q 复现，再只修改 calculator.py \
             做最小修复，原测试文件必须逐字保持不变，最后重新运行 pytest -q 验证。\
             不要安装依赖，不要新增文件，不要修改其他文件。",
        )
        .await?;
    let pending = daemon
        .pending()
        .context("Python 留出场景没有创建任务提案")?;
    let slices = daemon
        .confirm_and_wait(&pending.id)
        .await
        .context("真实模型未能通过 daemon 完成 Python 留出场景")?;
    anyhow::ensure!(!slices.is_empty(), "没有持久化 Python 垂直切片");
    anyhow::ensure!(
        slices
            .iter()
            .all(|item| item.status == WorkStatus::Succeeded),
        "Python 留出切片未成功：{slices:?}"
    );

    let lane_id = slices[0].lane_id.clone();
    let store = daemon.store()?;
    let current_turn = store
        .lane_work_items(&lane_id)?
        .into_iter()
        .rfind(|item| item.kind == "agent_turn" && item.status == WorkStatus::Succeeded)
        .context("Python 留出场景缺少成功的当前 Agent 工作单")?;
    let evidence = store.evidence_for_work_item(&current_turn.id)?;
    anyhow::ensure!(
        evidence.iter().any(|record| record.kind == "test_success"),
        "当前 Python 工作单没有 test_success"
    );

    let source = fs::read_to_string(root.join("calculator.py"))?;
    anyhow::ensure!(source.contains("left + right"), "Python add 实现未正确修复");
    anyhow::ensure!(
        fs::read_to_string(root.join("test_calculator.py"))? == TEST_SOURCE,
        "Python 原验收测试被改动"
    );
    let final_test = Command::new("pytest")
        .arg("-q")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立复验 Python 测试失败");

    println!(
        "真实 daemon Python 留出验收通过：\n{}",
        daemon.history().await?
    );
    Ok(())
}
