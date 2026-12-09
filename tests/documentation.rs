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
