//! 设计文档和唯一配置入口的结构检查。

use std::{fs, path::Path};

const REQUIRED_DOCUMENTS: &[&str] = &[
    "README.md",
    "AGENTS.md",
    "docs/genome-design.md",
    "docs/architecture.md",
    "docs/access.md",
    "docs/configuration.md",
    "docs/capabilities.md",
    "docs/execution-and-evidence.md",
    "docs/development.md",
    "docs/evaluation.md",
    "docs/installation.md",
    "docs/mobile-clients.md",
    "docs/maintenance.md",
    "docs/decisions.md",
    "docs/scenarios/app-cluster.md",
];

#[test]
fn required_design_documents_and_readme_links_exist() {
    for path in REQUIRED_DOCUMENTS {
        assert!(Path::new(path).is_file(), "缺少设计文档：{path}");
    }
    let readme = fs::read_to_string("README.md").expect("无法读取 README");
    for target in readme.split("](docs/").skip(1) {
        let target = target
            .split(')')
            .next()
            .expect("README 文档链接缺少结束括号");
        assert!(
            Path::new("docs").join(target).is_file(),
            "README 链接指向不存在的文档：docs/{target}"
        );
    }
}

#[test]
fn overall_design_baseline_separates_current_target_and_deferred() {
    let design = fs::read_to_string("docs/genome-design.md").expect("缺少总体设计基线");
    for expected in [
        "**当前**",
        "**目标**",
        "**暂缓**",
        "统一概念模型",
        "防止继续拼凑的工程门禁",
        "M0：设计一致性",
        "手机 App",
        "frps",
    ] {
        assert!(design.contains(expected), "总体设计缺少：{expected}");
    }
    let readme = fs::read_to_string("README.md").expect("无法读取 README");
    assert!(readme.contains("](docs/genome-design.md)"));
    let architecture = fs::read_to_string("docs/architecture.md").expect("无法读取架构");
    assert!(!architecture.contains("确认后，规划器"));
    assert!(!readme.contains("模型规划协议失败会降级为单个完整切片"));
}

#[test]
fn app_cluster_scenario_separates_readonly_from_remote_execution() {
    let scenario = fs::read_to_string("docs/scenarios/app-cluster.md").expect("缺少 App 集群场景");
    assert!(scenario.contains("跨机执行和分布式调度尚未实现"));
    assert!(scenario.contains("产物切片已实现"));
    assert!(scenario.contains("NodeRegistry"));
    assert!(scenario.contains("双节点长期修复任务"));
    assert!(scenario.contains("远程审批"));
    assert!(scenario.contains("WorkStore"));
    assert!(scenario.contains("手机 App 内嵌 frpc"));
    assert!(scenario.contains("STCP visitor"));
    assert!(scenario.contains("serverName"));
    assert!(scenario.contains("secretKey"));
    assert!(scenario.contains("bindAddr"));
    assert!(scenario.contains("不引入 Tailscale 或其他 VPN"));
}

#[test]
fn canonical_config_has_no_parallel_entrypoint() {
    assert!(Path::new("config.base.toml").is_file());
    assert!(Path::new("config.advance.toml").is_file());
    let ignore = fs::read_to_string(".gitignore").expect("无法读取 .gitignore");
    assert!(ignore.lines().any(|line| line == "config.extends.toml"));

    for path in REQUIRED_DOCUMENTS {
        let text = fs::read_to_string(path).expect("无法读取设计文档");
        assert!(
            !text.contains("config.example.toml"),
            "{path} 引用了旧示例入口"
        );
        assert!(
            !text.contains("extends = ["),
            "{path} 仍描述递归 extends 继承"
        );
    }
}

#[test]
fn release_check_is_available_and_targets_test_only_symbols() {
    let script = fs::read_to_string("scripts/check_release.py").expect("缺少发布检查脚本");
    assert!(script.contains("cargo\", \"build\", \"--release"));
    for symbol in [
        "slice_gate_",
        "approved_go_project_commands",
        "real_failure_resumes",
        "FallibleProvider",
        "MockProvider",
    ] {
        assert!(script.contains(symbol), "发布检查遗漏测试符号：{symbol}");
    }
}

#[test]
fn release_lifecycle_assets_and_recovery_tests_exist() {
    for path in [
        "scripts/install.sh",
        "scripts/verify_installed_service.sh",
        "scripts/package_release.sh",
        ".github/workflows/release.yml",
        "docs/installation.md",
        "src/lifecycle/config_wizard.rs",
        "tests/lifecycle_e2e.rs",
    ] {
        assert!(Path::new(path).is_file(), "缺少生命周期资产：{path}");
    }
    let release = fs::read_to_string(".github/workflows/release.yml").unwrap();
    for platform in ["darwin-arm64", "darwin-x86_64", "SHA256SUMS"] {
        assert!(release.contains(platform), "Release 工作流缺少：{platform}");
    }
    assert!(release.contains("github.workspace }}/genome-tmp"));
    assert!(release.contains("mkdir -p \"$TMPDIR\""));
    let installer = fs::read_to_string("scripts/install.sh").unwrap();
    for expected in [
        ".zshenv",
        ".zprofile",
        ".zshrc",
        ".bash_profile",
        ".bashrc",
        "configure_path",
        "Genome PATH",
        "GENOME_NO_PATH",
        "HOMEBREW_BIN",
        "/opt/homebrew/bin",
        "/usr/local/bin",
    ] {
        assert!(
            installer.contains(expected),
            "安装器 PATH 配置缺少：{expected}"
        );
    }
    let service_acceptance = fs::read_to_string("scripts/verify_installed_service.sh").unwrap();
    for expected in [
        "genomed.sock",
        "--require-service",
        "approvals",
        "approve",
        "RUNBOOK_ID",
        "acceptance.json",
        "GENOME_ACCEPTANCE_DIR",
        "doctor-final.json",
    ] {
        assert!(
            service_acceptance.contains(expected),
            "服务实机验收缺少：{expected}"
        );
    }
    let package = fs::read_to_string("scripts/package_release.sh").unwrap();
    for expected in [
        "NOTARY_PROFILE",
        "notary.zip",
        "--keychain-profile",
        "spctl",
    ] {
        assert!(package.contains(expected), "签名公证流程缺少：{expected}");
    }
    let recovery = fs::read_to_string("tests/lifecycle_e2e.rs").unwrap();
    for scenario in [
        "update_rollback",
        "failed_update_recovery",
        "daemon_health_status",
    ] {
        assert!(
            recovery.contains(scenario),
            "生命周期端到端测试缺少：{scenario}"
        );
    }
}

#[test]
fn workstore_facade_and_host_assembly_keep_domain_boundaries() {
    for path in [
        "src/work/lanes.rs",
        "src/work/dag.rs",
        "src/work/recovery.rs",
        "src/work/evidence.rs",
        "src/work/runbook.rs",
        "src/work/telemetry.rs",
        "src/work/efficiency.rs",
        "src/approvals.rs",
        "src/host.rs",
    ] {
        assert!(Path::new(path).is_file(), "缺少已拆分模块：{path}");
    }
    let facade = fs::read_to_string("src/work.rs").expect("无法读取 WorkStore facade");
    for forbidden in [
        "pub fn create_vertical_plan(",
        "pub fn recover_interrupted_work(",
        "pub fn add_evidence(",
        "pub fn save_execution_report(",
        "pub fn list_lanes(",
    ] {
        assert!(
            !facade.contains(forbidden),
            "领域实现重新合并进 WorkStore facade：{forbidden}"
        );
    }
    let main = fs::read_to_string("src/main.rs").expect("无法读取主程序");
    assert!(!main.contains("struct CliWriteApprover"));
    assert!(!main.contains("let config = paths.load_config()?"));
    let host = fs::read_to_string("src/host.rs").expect("无法读取宿主装配");
    assert!(host.contains("pub(super) async fn bootstrap("));
}

#[test]
fn linux_tui_check_is_documented_and_uses_isolated_caches() {
    let script = fs::read_to_string("scripts/check_tui_linux.sh").expect("缺少 Linux TUI 复验脚本");
    for expected in [
        "--user",
        "/src:ro",
        "CARGO_HOME=/cargo",
        "CARGO_TARGET_DIR=/target",
        "TEST_FILTER=\"${1:-tui::}\"",
        "cargo test --locked --lib \"$TEST_FILTER\"",
    ] {
        assert!(script.contains(expected), "Linux TUI 复验缺少：{expected}");
    }
    let development = fs::read_to_string("docs/development.md").expect("无法读取开发指南");
    assert!(development.contains("scripts/check_tui_linux.sh"));
}

#[test]
fn ci_workflow_covers_quality_gates_without_real_model_calls() {
    let workflow = fs::read_to_string(".github/workflows/ci.yml").expect("缺少 CI 工作流");
    for expected in [
        "cargo fmt --check",
        "cargo test --locked",
        "::error title=Remaining library tests failed::",
        "failed_tests=$(",
        "cargo clippy --all-targets -- -D warnings",
        "cargo test --test documentation",
        "cargo test --locked --test lifecycle_e2e",
        "go test -tags noweb ./...",
        "working-directory: apps/genome-ios/frp-mobile",
        "ios-core:",
        "xcrun swiftc -swift-version 5",
        "python3 scripts/check_release.py",
        "git diff --check",
    ] {
        assert!(workflow.contains(expected), "CI 缺少质量门禁：{expected}");
    }
    assert!(!workflow.contains("--ignored"), "CI 不应调用真实模型测试");
}

#[test]
fn ci_workflow_quotes_yaml_mapping_colons_in_run_commands() {
    let workflow = fs::read_to_string(".github/workflows/ci.yml").expect("缺少 CI 工作流");
    for (index, line) in workflow.lines().enumerate() {
        let Some(command) = line.trim_start().strip_prefix("run: ") else {
            continue;
        };
        if !command.contains(": ") && !command.contains(":\t") {
            continue;
        }
        let double_quoted = command.starts_with('"') && command.ends_with('"');
        let single_quoted = command.starts_with('\'') && command.ends_with('\'');
        assert!(
            double_quoted || single_quoted,
            ".github/workflows/ci.yml:{} 的 run 命令包含 YAML 映射冒号，必须整体加引号：{command}",
            index + 1
        );
    }
}

#[test]
fn loopback_access_documents_authentication_and_opt_in_commands() {
    let document = fs::read_to_string("docs/access.md").expect("缺少节点访问文档");
    for expected in [
        "enabled = true",
        "auth_token",
        "X-Genome-Protocol: 1",
        "next_cursor",
        "has_more",
        "不包含日志正文",
        "command_submission = false",
        "command_timeout_ms",
        "remote_approval = false",
        "approvals_disabled",
        "content_hash",
        "command_conflict",
        "不自动重放",
    ] {
        assert!(document.contains(expected), "节点访问文档缺少：{expected}");
    }
    let implementation = fs::read_to_string("src/lifecycle/access.rs").expect("缺少访问层实现");
    assert!(implementation.contains("DaemonRequest::Status"));
    assert!(implementation.contains("DaemonRequest::SessionEvents"));
    assert!(implementation.contains("DaemonRequest::SubmitCommand"));
    assert!(implementation.contains("DaemonRequest::CommandStatus"));
    assert!(implementation.contains("DaemonRequest::RemoteApprove"));
    assert!(!implementation.contains("DaemonRequest::Approve {"));

    let work = fs::read_to_string("src/work/commands.rs").expect("缺少远程命令存储");
    assert!(work.contains("ON CONFLICT(id) DO NOTHING"));
    assert!(work.contains("objective_hash"));
    let config = fs::read_to_string("config.base.toml").unwrap();
    assert!(config.contains("command_submission = false"));
    assert!(config.contains("remote_approval = false"));
    assert!(config.contains("command_timeout_ms = 600000"));
}

#[test]
fn mobile_clients_share_design_tokens_and_android_core_ci() {
    for path in [
        "apps/genome-ios/Genome/DesignTokens.swift",
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/DesignTokens.kt",
        "apps/genome-android/core/src/main/java/com/thebiggavin/genome/NodeClient.kt",
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/FrpVisitor.kt",
        "docs/mobile-clients.md",
    ] {
        assert!(Path::new(path).is_file(), "缺少双端客户端文件：{path}");
    }
    let tokens: serde_json::Value = serde_json::from_str(
        &fs::read_to_string("apps/design-tokens.json").expect("缺少双端设计 token"),
    )
    .expect("设计 token 不是有效 JSON");
    let swift = fs::read_to_string("apps/genome-ios/Genome/DesignTokens.swift").unwrap();
    let android = fs::read_to_string(
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/DesignTokens.kt",
    )
    .unwrap();
    for (name, value) in tokens["color"].as_object().unwrap() {
        let hex = value["light"].as_str().unwrap().trim_start_matches('#');
        assert!(
            swift.contains(&format!("static let {name}")),
            "iOS 缺少颜色 {name}"
        );
        assert!(
            android.contains(&format!("fun {name}()")),
            "Android 缺少颜色 {name}"
        );
        assert!(swift.contains(hex), "iOS 颜色 {name} 数值不一致");
        assert!(android.contains(hex), "Android 颜色 {name} 数值不一致");
    }
    for (name, kotlin_name) in [
        ("small", "smallSpacing"),
        ("medium", "mediumSpacing"),
        ("row", "rowSpacing"),
        ("screen", "screenPadding"),
        ("section", "sectionSpacing"),
    ] {
        let value = tokens["spacing"][name].as_i64().unwrap();
        assert!(swift.contains(&format!("{kotlin_name}: CGFloat = {value}")));
        assert!(android.contains(&format!("{kotlin_name} = {value}.dp")));
    }
    let manifest = fs::read_to_string("apps/genome-android/app/src/main/AndroidManifest.xml")
        .expect("缺少 Android Manifest");
    for expected in [
        "android:icon=\"@mipmap/ic_launcher\"",
        "android:roundIcon=\"@mipmap/ic_launcher_round\"",
        "android.intent.action.MAIN",
        "android.intent.category.LAUNCHER",
    ] {
        assert!(
            manifest.contains(expected),
            "Android 启动入口缺少：{expected}"
        );
    }
    for path in [
        "apps/genome-android/app/src/main/res/mipmap-anydpi-v26/ic_launcher.xml",
        "apps/genome-android/app/src/main/res/mipmap-anydpi-v26/ic_launcher_round.xml",
        "apps/genome-android/app/src/main/res/drawable/ic_launcher_foreground.xml",
        "apps/genome-android/app/src/androidTest/java/com/thebiggavin/genome/NodeFlowTest.kt",
        "apps/genome-android/app/src/androidTest/java/com/thebiggavin/genome/PortConflictTest.kt",
    ] {
        assert!(Path::new(path).is_file(), "缺少 Android 验收资源：{path}");
    }
    let workflow = fs::read_to_string(".github/workflows/ci.yml").expect("缺少 CI 工作流");
    for expected in ["android-core:", "./gradlew :core:test --no-daemon"] {
        assert!(
            workflow.contains(expected),
            "CI 缺少 Android 核心门禁：{expected}"
        );
    }
}

#[test]
fn ios_real_node_ui_acceptance_is_wired_and_fails_loudly() {
    let project = fs::read_to_string("apps/genome-ios/Genome.xcodeproj/project.pbxproj")
        .expect("缺少 iOS Xcode 工程");
    for expected in [
        "NodeFlowUITests.swift in Sources",
        "com.apple.product-type.bundle.ui-testing",
        "com.thebiggavin.genome.uitests",
        "TEST_TARGET_NAME = Genome",
    ] {
        assert!(
            project.contains(expected),
            "iOS UI 测试目标缺少：{expected}"
        );
    }

    let test = fs::read_to_string("apps/genome-ios/GenomeUITests/NodeFlowUITests.swift")
        .expect("缺少 iOS 真实节点 UI 验收");
    for expected in [
        "GENOME_TEST_GATEWAY",
        "GENOME_TEST_FRPC_SECRET",
        "GENOME_TEST_FRPS_TOKEN",
        "save-node-button",
        "已同步",
        "app.launchEnvironment[name]",
        "testForegroundBackgroundRefresh",
        "testRefreshSavedRealNode",
        ".runningBackground",
        "refreshAndWaitForUpdate",
        "MissingEnvironmentVariable",
    ] {
        assert!(test.contains(expected), "iOS 真实节点验收缺少：{expected}");
    }
    assert!(
        !test.contains("XCTSkip"),
        "真实节点验收不得跳过缺少凭据的失败"
    );

    let content =
        fs::read_to_string("apps/genome-ios/Genome/ContentView.swift").expect("缺少 iOS 主界面");
    assert!(content.contains("if case .failed(let message) = model.nodes.phase"));
    assert!(content.contains("displayedConnectionError"));
    assert!(content.contains("connection-error"));

    let settings = fs::read_to_string("apps/genome-ios/Genome/NodeSettingsView.swift")
        .expect("缺少 iOS 节点设置界面");
    assert!(settings.contains("#if DEBUG"));
    assert!(settings.contains("environment[\"GENOME_TEST_GATEWAY\"]"));

    let development = fs::read_to_string("docs/development.md").expect("缺少开发指南");
    assert!(development.contains("defaultOptions.environmentVariableEntries"));
    assert!(development.contains("GenomeUITests/NodeFlowUITests.swift"));
}

#[test]
fn multi_node_registry_is_consistent_and_prevents_cross_node_stale_state() {
    let swift_models = fs::read_to_string("apps/genome-ios/Genome/Models.swift").unwrap();
    let kotlin_models = fs::read_to_string(
        "apps/genome-android/core/src/main/java/com/thebiggavin/genome/Models.kt",
    )
    .unwrap();
    for (name, source) in [("iOS", swift_models), ("Android", kotlin_models)] {
        for expected in [
            "NodeRegistry",
            "selectedNodeID",
            "serverName",
            "visitorPort",
        ] {
            assert!(
                source.contains(expected),
                "{name} 多节点注册表缺少 {expected}"
            );
        }
    }
    assert!(
        Path::new(
            "apps/genome-android/core/src/test/java/com/thebiggavin/genome/NodeRegistryTest.kt"
        )
        .is_file()
    );

    let swift_app = fs::read_to_string("apps/genome-ios/Genome/AppModel.swift").unwrap();
    assert!(swift_app.contains("nodes.clear()"));
    assert!(swift_app.contains("func selectNode"));
    let kotlin_app = fs::read_to_string(
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/AppViewModel.kt",
    )
    .unwrap();
    assert!(kotlin_app.contains("fun selectNode"));
    assert!(kotlin_app.contains("lanes = emptyList()"));

    let swift_ui = fs::read_to_string("apps/genome-ios/Genome/ContentView.swift").unwrap();
    assert!(swift_ui.contains("node-switcher"));
    assert!(swift_ui.contains("add-node-button"));
    let kotlin_ui = fs::read_to_string(
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/MainScreen.kt",
    )
    .unwrap();
    assert!(kotlin_ui.contains("node-switcher"));
    assert!(kotlin_ui.contains("add-node-button"));

    let ios_test =
        fs::read_to_string("apps/genome-ios/GenomeUITests/NodeFlowUITests.swift").unwrap();
    assert!(ios_test.contains("testSecondRealNodeAndSwitchBack"));
    let android_test = fs::read_to_string(
        "apps/genome-android/app/src/androidTest/java/com/thebiggavin/genome/NodeFlowTest.kt",
    )
    .unwrap();
    assert!(android_test.contains("registersSecondRealNodeAndSwitchesBothWays"));
    assert!(android_test.contains("select-node-mini1"));
}

#[test]
fn mobile_command_submission_is_capability_gated_and_persistent() {
    for path in [
        "apps/genome-ios/Genome/CommandView.swift",
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/CommandDialog.kt",
    ] {
        assert!(Path::new(path).is_file(), "缺少双端命令界面：{path}");
    }
    for path in [
        "apps/genome-ios/Genome/NodeClient.swift",
        "apps/genome-android/core/src/main/java/com/thebiggavin/genome/NodeClient.kt",
    ] {
        let source = fs::read_to_string(path).unwrap();
        assert!(source.contains("/v1/commands"));
        assert!(source.contains("submitCommand"));
        assert!(source.contains("commandStatus"));
    }
    let ios = fs::read_to_string("apps/genome-ios/Genome/AppModel.swift").unwrap();
    assert!(ios.contains("commandDrafts.save(draft)"));
    assert!(ios.contains("nodes.commandSubmission"));
    let android = fs::read_to_string(
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/AppViewModel.kt",
    )
    .unwrap();
    assert!(android.contains("commandDrafts.save(draft)"));
    assert!(android.contains("state.commandSubmission"));
}

#[test]
fn remote_approval_is_separately_gated_and_content_bound() {
    let daemon = fs::read_to_string("src/lifecycle/daemon.rs").expect("缺少审批 broker");
    assert!(daemon.contains("content_hash: String"));
    assert!(daemon.contains("resolve_bound"));
    assert!(daemon.contains("ConstantTimeEq"));
    let lifecycle = fs::read_to_string("src/lifecycle.rs").unwrap();
    assert!(lifecycle.contains("RemoteApprove"));
    assert!(lifecycle.contains("content_hash: String"));

    for path in [
        "apps/genome-ios/Genome/ApprovalsView.swift",
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/ApprovalsDialog.kt",
    ] {
        assert!(Path::new(path).is_file(), "缺少双端审批界面：{path}");
    }
    let ios = fs::read_to_string("apps/genome-ios/Genome/AppModel.swift").unwrap();
    assert!(ios.contains("contentHash: approval.contentHash"));
    assert!(ios.contains("approvals.removeAll"));
    let android = fs::read_to_string(
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/AppViewModel.kt",
    )
    .unwrap();
    assert!(android.contains("approval.contentHash"));
    assert!(android.contains("filterNot"));
}

#[test]
fn artifact_download_is_bounded_evidence_bound_and_dual_platform() {
    let artifact = fs::read_to_string("src/artifact.rs").unwrap();
    assert!(artifact.contains("acceptance_success"));
    assert!(artifact.contains("HashMismatch"));
    assert!(artifact.contains("read_bounded"));
    let access = fs::read_to_string("src/lifecycle/access.rs").unwrap();
    assert!(access.contains("artifacts_disabled"));
    assert!(access.contains("/v1/artifacts/{id}"));
    for path in [
        "apps/genome-ios/Genome/ArtifactsView.swift",
        "apps/genome-ios/Genome/ArtifactSaver.swift",
        "apps/genome-android/app/src/main/java/com/thebiggavin/genome/ArtifactsDialog.kt",
        "apps/genome-android/core/src/main/java/com/thebiggavin/genome/ArtifactSaver.kt",
    ] {
        assert!(Path::new(path).is_file(), "缺少双端产物实现：{path}");
    }
    let ios = fs::read_to_string("apps/genome-ios/Genome/ArtifactSaver.swift").unwrap();
    assert!(ios.contains("CryptoKit"));
    assert!(ios.contains("hashMismatch"));
    let android = fs::read_to_string(
        "apps/genome-android/core/src/main/java/com/thebiggavin/genome/ArtifactSaver.kt",
    )
    .unwrap();
    assert!(android.contains("SHA-256"));
    assert!(android.contains("不一致，未保存"));
}
