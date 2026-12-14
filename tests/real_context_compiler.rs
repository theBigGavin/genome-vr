//! 真实模型长历史验收：旧工具输出压缩后仍能恢复任务所需事实。

mod common;
#[path = "common/daemon.rs"]
mod daemon;

use std::{fs, process::Command};

use common::EvaluationFixture;
use daemon::RealDaemon;
use genome_vr::work::WorkStatus;

#[tokio::test]
#[ignore = "需要真实模型服务，会产生多次 API 调用"]
async fn real_long_history_uses_compact_references_without_losing_markers() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
    fs::create_dir(root.join("notes"))?;
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"context-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn answer() -> usize { 42 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() { assert_eq!(super::answer(), 42); }\n}\n",
    )?;
    let markers = ["ALPHA-104", "BRAVO-208", "CHARLIE-316", "DELTA-432"];
    for (index, marker) in markers.iter().enumerate() {
        let content = format!("报告 {index} 的唯一标记是 {marker}。\n")
            + &"这是旧报告中的普通填充内容。".repeat(45);
        fs::write(root.join(format!("notes/{index}.txt")), content)?;
    }

    let daemon =
        RealDaemon::start_with_context(root.clone(), "notes/0.txt", &["cargo"], 20, 1_600).await?;
    daemon
        .prompt(
            "只规划一个端到端切片，规划 JSON 保持紧凑，不写长篇方案，规划阶段不要调用任何工具。执行阶段依次使用 read_file 单独读取 notes/0.txt、notes/1.txt、\
             notes/2.txt、notes/3.txt，不得并行，不修改任何文件。每次读取后先用一句简短\
             assistant 正文记录该文件的唯一标记，再读取下一份。全部读取后运行 cargo test，\
             再回答四个标记。不要猜测；旧结果若已被压缩，可根据引用中的路径重新读取。",
        )
        .await?;
    let pending = daemon.pending()?;
    let slices = daemon.confirm_and_wait(&pending.id).await?;
    anyhow::ensure!(slices.len() == 1);
    anyhow::ensure!(slices[0].status == WorkStatus::Succeeded);

    let store = daemon.store()?;
    let lane = store.list_lanes()?.into_iter().next().expect("长历史 Lane");
    let messages = store.lane_messages(&lane.id)?;
    let final_answer = messages
        .iter()
        .rev()
        .filter(|message| message.role == "assistant")
        .filter_map(|message| message.content.as_deref())
        .find(|content| markers.iter().all(|marker| content.contains(marker)))
        .expect("最终回答没有完整保留四个真实标记");
    let current_turn = store
        .lane_work_items(&lane.id)?
        .into_iter()
        .rfind(|item| item.kind == "agent_turn")
        .expect("长历史 Agent 工作单");
    anyhow::ensure!(
        store
            .evidence_for_work_item(&current_turn.id)?
            .iter()
            .any(|record| record.kind == "test_success"),
        "长历史任务缺少当前工作单的 Cargo 测试证据"
    );

    let mut log = String::new();
    for _ in 0..30 {
        log.clear();
        for entry in fs::read_dir(root.join("home/logs"))? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("agent.log") {
                log.push_str(&fs::read_to_string(entry.path())?);
            }
        }
        if log.contains("旧工具结果已压缩为可定位引用") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let observations = log
        .lines()
        .filter(|line| line.contains("模型请求上下文构造完成"))
        .collect::<Vec<_>>()
        .join("\n");
    anyhow::ensure!(
        log.contains("旧工具结果已压缩为可定位引用"),
        "真实长历史没有触发宿主压缩事件；上下文指标：{observations}"
    );
    for (index, marker) in markers.iter().enumerate() {
        let source = fs::read_to_string(root.join(format!("notes/{index}.txt")))?;
        assert!(source.contains(marker), "原始文件 {index} 被修改");
    }
    let final_test = Command::new("cargo")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立 Cargo 复验失败");
    println!("真实长历史验收通过：{final_answer}");
    Ok(())
}
