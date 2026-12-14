//! 真实命名 profile 路由验收：模型可相同，账本必须证明角色路由生效。

mod common;
#[path = "common/daemon.rs"]
mod daemon;

use std::{fs, process::Command};

use common::EvaluationFixture;
use daemon::RealDaemon;
use genome_vr::{config::Config, work::WorkStatus};

#[tokio::test]
#[ignore = "需要真实模型服务，会产生多次 API 调用"]
async fn real_named_profile_routes_all_roles_and_preserves_usage() -> anyhow::Result<()> {
    let fixture = EvaluationFixture::from_current_test()?;
    let root = fixture.root.clone();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"routing-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn routed() -> bool { true }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() { assert!(super::routed()); }\n}\n",
    )?;
    let current = Config::load()?;
    let routing = format!(
        "[models.routed]\nmodel = {}\n\n[routing]\nmain = \"routed\"\nplanning = \"routed\"\nworker = \"routed\"\nverifier = \"routed\"\n",
        serde_json::to_string(&current.model)?
    );
    let daemon =
        RealDaemon::start_with_routing(root.clone(), "Cargo.toml", &["cargo"], &routing).await?;
    daemon
        .prompt(
            "只规划一个端到端切片，规划 JSON 保持紧凑，规划阶段不要调用工具。执行阶段使用\
             read_file 读取 Cargo.toml，记录项目真实名称，再运行 cargo test。不要修改任何文件。\
             最后回答项目名和测试结果。",
        )
        .await?;
    let pending = daemon.pending()?;
    let slices = daemon.confirm_and_wait(&pending.id).await?;
    anyhow::ensure!(slices.len() == 1 && slices[0].status == WorkStatus::Succeeded);

    let store = daemon.store()?;
    let profiles = store.profile_usage()?;
    anyhow::ensure!(profiles.len() == 1 && profiles[0].0 == "routed");
    anyhow::ensure!(profiles[0].1 > 0, "命名 profile 没有真实 Token 账本");
    let history = daemon.history().await?;
    anyhow::ensure!(history.contains("routing-fixture"), "未返回真实项目名");

    let final_test = Command::new("cargo")
        .arg("test")
        .current_dir(&root)
        .output()?;
    anyhow::ensure!(final_test.status.success(), "宿主独立 Cargo 复验失败");
    println!("真实命名模型路由验收通过：{:?}", profiles);
    Ok(())
}
