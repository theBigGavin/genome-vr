//! 设计文档和唯一配置入口的结构检查。

use std::{fs, path::Path};

const REQUIRED_DOCUMENTS: &[&str] = &[
    "README.md",
    "AGENTS.md",
    "docs/architecture.md",
    "docs/configuration.md",
    "docs/execution-and-evidence.md",
    "docs/development.md",
    "docs/maintenance.md",
    "docs/decisions.md",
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
