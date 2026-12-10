use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail};

const MAX_MODEL_CHARS: usize = 12_000;
const MAX_DOCUMENT_CHARS: usize = 3_000;
const MAX_TEST_SEAMS: usize = 24;
const MAX_SCAN_ENTRIES: usize = 256;
const MAX_SCAN_DEPTH: usize = 4;

#[derive(Clone, Debug, Default)]
pub struct ProjectCommands {
    pub build: Vec<String>,
    pub test: Vec<String>,
    pub typecheck: Vec<String>,
    pub format: Vec<String>,
}

#[derive(Clone, Debug)]
struct ProjectDocument {
    path: String,
    content: String,
}

/// 从真实项目文件派生的轻量工程模型；原始文件始终是事实来源。
#[derive(Clone, Debug)]
pub struct ProjectModel {
    root: PathBuf,
    technologies: Vec<String>,
    manifests: Vec<String>,
    commands: ProjectCommands,
    documents: Vec<ProjectDocument>,
    domain_documents: Vec<String>,
    test_seams: Vec<String>,
}

impl ProjectModel {
    pub fn discover(root: &Path) -> anyhow::Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("无法解析项目根目录：{}", root.display()))?;
        let mut model = Self {
            root,
            technologies: Vec::new(),
            manifests: Vec::new(),
            commands: ProjectCommands::default(),
            documents: Vec::new(),
            domain_documents: Vec::new(),
            test_seams: Vec::new(),
        };
        model.detect_commands();
        model.read_project_documents();
        model.discover_domain_documents();
        model.discover_test_seams();
        Ok(model)
    }

    /// 在独立阻塞工作线程中扫描；超时后宿主任务立即失败，不再占用 Lane 的执行生命周期。
    /// 操作系统目录调用本身无法被安全强杀，因此不会宣称后台 I/O 已被强制取消。
    pub async fn discover_with_timeout(root: &Path, timeout: Duration) -> anyhow::Result<Self> {
        let root = root.to_path_buf();
        let display = root.display().to_string();
        let timeout_ms = timeout.as_millis();
        if timeout.is_zero() {
            bail!("项目扫描超过 0ms：{display}；请检查工作区目录或挂载点");
        }
        let task = tokio::task::spawn_blocking(move || Self::discover(&root));
        match tokio::time::timeout(timeout, task).await {
            Ok(result) => result.context("项目扫描工作线程失败")?,
            Err(_) => bail!("项目扫描超过 {timeout_ms}ms：{display}；请检查工作区目录或挂载点"),
        }
    }

    pub fn prompt(&self) -> String {
        let mut output = String::from(
            "以下是从项目真实文件即时生成的工程模型，不是猜测；优先复用已有规范和测试接缝。",
        );
        push_line(&mut output, "技术栈", &self.technologies);
        push_line(&mut output, "构建入口", &self.manifests);
        push_line(&mut output, "构建命令", &self.commands.build);
        push_line(&mut output, "测试命令", &self.commands.test);
        push_line(&mut output, "类型检查", &self.commands.typecheck);
        push_line(&mut output, "格式命令", &self.commands.format);
        push_line(&mut output, "现有测试接缝", &self.test_seams);
        push_line(&mut output, "术语与 ADR", &self.domain_documents);

        for document in &self.documents {
            let section = format!("\n### {}\n{}", document.path, document.content);
            if output.chars().count() + section.chars().count() > MAX_MODEL_CHARS {
                output.push_str("\n… 项目文档已达到上下文预算，剩余内容按需通过工具读取。");
                break;
            }
            output.push_str(&section);
        }
        output
    }

    fn detect_commands(&mut self) {
        if self.root.join("Cargo.toml").is_file() {
            self.technologies.push("Rust".to_owned());
            self.manifests.push("Cargo.toml".to_owned());
            self.commands.build.push("cargo build".to_owned());
            self.commands.test.push("cargo test".to_owned());
            self.commands.typecheck.push("cargo check".to_owned());
            self.commands.clippy();
        }
        if self.root.join("go.mod").is_file() {
            self.technologies.push("Go".to_owned());
            self.manifests.push("go.mod".to_owned());
            self.commands.build.push("go build ./...".to_owned());
            self.commands.test.push("go test ./...".to_owned());
            self.commands.typecheck.push("go vet ./...".to_owned());
            self.commands.format.push("gofmt -l .".to_owned());
        }
        self.detect_node_commands();
        self.detect_python_commands();
        if self.root.join("pom.xml").is_file() {
            self.technologies.push("Maven/Java".to_owned());
            self.manifests.push("pom.xml".to_owned());
            self.commands.build.push("mvn package".to_owned());
            self.commands.test.push("mvn test".to_owned());
        }
        if self.root.join("gradlew").is_file()
            || self.root.join("build.gradle").is_file()
            || self.root.join("build.gradle.kts").is_file()
        {
            self.technologies.push("Gradle/JVM".to_owned());
            self.manifests.push("Gradle build".to_owned());
            let command = if self.root.join("gradlew").is_file() {
                "./gradlew"
            } else {
                "gradle"
            };
            self.commands.test.push(format!("{command} test"));
            self.commands.build.push(format!("{command} build"));
        }
    }

    fn detect_node_commands(&mut self) {
        let path = self.root.join("package.json");
        if !path.is_file() {
            return;
        }
        self.technologies.push("Node.js".to_owned());
        self.manifests.push("package.json".to_owned());
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        let Ok(package) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(scripts) = package
            .get("scripts")
            .and_then(serde_json::Value::as_object)
        else {
            return;
        };
        for script in scripts.keys() {
            let command = format!("npm run {script}");
            match script.as_str() {
                "build" | "compile" => self.commands.build.push(command),
                "test" | "test:unit" | "test:integration" => self.commands.test.push(command),
                "typecheck" | "type-check" | "check" => self.commands.typecheck.push(command),
                "format" | "fmt" | "format:check" => self.commands.format.push(command),
                _ => {}
            }
        }
    }

    fn detect_python_commands(&mut self) {
        let path = self.root.join("pyproject.toml");
        if !path.is_file() {
            return;
        }
        self.technologies.push("Python".to_owned());
        self.manifests.push("pyproject.toml".to_owned());
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        if text.contains("pytest") {
            self.commands.test.push("python -m pytest".to_owned());
        }
        if text.contains("mypy") {
            self.commands.typecheck.push("python -m mypy .".to_owned());
        }
        if text.contains("ruff") {
            self.commands
                .format
                .push("ruff format --check .".to_owned());
        }
    }

    fn read_project_documents(&mut self) {
        for name in [
            "AGENTS.md",
            "CLAUDE.md",
            "CODING_STANDARDS.md",
            "CONTRIBUTING.md",
            "GLOSSARY.md",
            "README.md",
        ] {
            let path = self.root.join(name);
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let content = text.chars().take(MAX_DOCUMENT_CHARS).collect::<String>();
            let suffix = if text.chars().count() > MAX_DOCUMENT_CHARS {
                "\n… 文档摘录已截断，需要时通过工具继续读取。"
            } else {
                ""
            };
            self.documents.push(ProjectDocument {
                path: name.to_owned(),
                content: format!("{content}{suffix}"),
            });
        }
    }

    fn discover_domain_documents(&mut self) {
        for path in ["GLOSSARY.md", "docs/ARCHITECTURE.md", "docs/GLOSSARY.md"] {
            if self.root.join(path).is_file() {
                self.domain_documents.push(path.to_owned());
            }
        }
        for directory in ["docs/adr", "docs/decisions"] {
            let root = self.root.join(directory);
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten().take(24) {
                let path = entry.path();
                if path.extension().and_then(|extension| extension.to_str()) == Some("md") {
                    self.domain_documents.push(relative_path(&self.root, &path));
                }
            }
        }
    }

    fn discover_test_seams(&mut self) {
        let mut counter = ScanCounter::default();
        let mut directories = vec![self.root.clone()];
        while let Some(directory) = directories.pop() {
            if counter.entries >= MAX_SCAN_ENTRIES || self.test_seams.len() >= MAX_TEST_SEAMS {
                break;
            }
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                counter.entries += 1;
                let path = entry.path();
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_dir() {
                    let name = entry.file_name();
                    if !ignored_directory(&name.to_string_lossy())
                        && depth_of(&self.root, &path) < MAX_SCAN_DEPTH
                    {
                        directories.push(path);
                    }
                    continue;
                }
                if is_test_file(&path) {
                    self.test_seams.push(relative_path(&self.root, &path));
                    if self.test_seams.len() >= MAX_TEST_SEAMS {
                        break;
                    }
                }
            }
        }
        if self.test_seams.is_empty() && self.root.join("Cargo.toml").is_file() {
            self.test_seams
                .push("Rust 模块内 #[cfg(test)] 测试（按模块发现）".to_owned());
        }
        self.test_seams.sort();
        self.test_seams.dedup();
    }
}

impl ProjectCommands {
    fn clippy(&mut self) {
        self.typecheck
            .push("cargo clippy --all-targets -- -D warnings".to_owned());
        self.format.push("cargo fmt --check".to_owned());
    }
}

#[derive(Default)]
struct ScanCounter {
    entries: usize,
}

fn push_line(output: &mut String, label: &str, values: &[String]) {
    if !values.is_empty() {
        output.push_str(&format!("\n{label}：{}", values.join("；")));
    }
}

fn ignored_directory(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".agent"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | ".venv"
            | "venv"
            | "sessions"
    )
}

fn depth_of(root: &Path, path: &Path) -> usize {
    path.strip_prefix(root)
        .map(|relative| relative.components().count())
        .unwrap_or(MAX_SCAN_DEPTH)
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_test_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let path_text = path.to_string_lossy();
    let in_test_directory = path_text.contains("/tests/")
        || path_text.contains("/test/")
        || path_text.contains("/__tests__/");
    in_test_directory || name.starts_with("test_") || name.ends_with("_test.rs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_real_project_rules_commands_and_test_seams() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(
            directory.path().join("Cargo.toml"),
            "[package]\nname='demo'",
        )?;
        fs::write(directory.path().join("AGENTS.md"), "所有修改必须保留兼容。")?;
        fs::write(directory.path().join("GLOSSARY.md"), "Lane 是任务上下文。")?;
        fs::create_dir(directory.path().join("tests"))?;
        fs::write(
            directory.path().join("tests/recovery.rs"),
            "#[test] fn works() {}",
        )?;
        fs::create_dir(directory.path().join("target"))?;
        fs::write(directory.path().join("target/ignored_test.rs"), "ignored")?;

        let model = ProjectModel::discover(directory.path())?;
        let prompt = model.prompt();
        assert!(prompt.contains("Rust"));
        assert!(prompt.contains("cargo test"));
        assert!(prompt.contains("cargo clippy"));
        assert!(prompt.contains("所有修改必须保留兼容"));
        assert!(prompt.contains("tests/recovery.rs"));
        assert!(prompt.contains("GLOSSARY.md"));
        assert!(!prompt.contains("ignored_test.rs"));
        Ok(())
    }

    #[test]
    fn rediscovery_observes_changed_rules_without_manual_setup() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("AGENTS.md");
        fs::write(&path, "旧规则")?;
        let first = ProjectModel::discover(directory.path())?;
        assert!(first.prompt().contains("旧规则"));

        fs::write(&path, "新规则")?;
        let second = ProjectModel::discover(directory.path())?;
        assert!(second.prompt().contains("新规则"));
        assert!(!second.prompt().contains("旧规则"));
        Ok(())
    }

    #[test]
    fn node_commands_use_actual_package_scripts() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(
            directory.path().join("package.json"),
            r#"{"scripts":{"test":"vitest","typecheck":"tsc --noEmit","custom":"do-not-run"}}"#,
        )?;
        let model = ProjectModel::discover(directory.path())?;
        let prompt = model.prompt();
        assert!(prompt.contains("npm run test"));
        assert!(prompt.contains("npm run typecheck"));
        assert!(!prompt.contains("npm run custom"));
        Ok(())
    }

    #[tokio::test]
    async fn discovery_timeout_returns_an_explicit_error() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let error = ProjectModel::discover_with_timeout(directory.path(), Duration::ZERO)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("项目扫描超过"));
        Ok(())
    }
}
