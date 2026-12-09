use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::RwLock,
};

use anyhow::{Context, bail};
use tracing::{debug, info};

const MAX_SKILL_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub model_invocable: bool,
}

#[derive(Clone, Debug)]
pub struct SkillDocument {
    pub summary: SkillSummary,
    pub instructions: String,
    pub source: PathBuf,
}

/// 目录中的 Skill 元数据和全文缓存；重载先完整校验，再原子替换。
pub struct SkillRegistry {
    project_root: PathBuf,
    configured_paths: Vec<PathBuf>,
    skills: RwLock<BTreeMap<String, SkillDocument>>,
}

impl SkillRegistry {
    pub fn new(project_root: &Path, configured_paths: &[PathBuf]) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            configured_paths: configured_paths.to_vec(),
            skills: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn reload(&self) -> anyhow::Result<usize> {
        let discovered = self.discover()?;
        let count = discovered.len();
        let mut skills = self
            .skills
            .write()
            .map_err(|_| anyhow::anyhow!("Skill 注册表写锁已损坏"))?;
        *skills = discovered;
        info!(count, "Skill 注册表热重载完成");
        Ok(count)
    }

    pub fn summaries(&self) -> Vec<SkillSummary> {
        self.skills
            .read()
            .map(|skills| skills.values().map(|skill| skill.summary.clone()).collect())
            .unwrap_or_default()
    }

    pub fn catalog_prompt(&self) -> String {
        self.summaries()
            .into_iter()
            .filter(|skill| skill.model_invocable)
            .map(|skill| format!("- {}：{}", skill.name, skill.description))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn load(&self, name: &str) -> anyhow::Result<SkillDocument> {
        self.skills
            .read()
            .map_err(|_| anyhow::anyhow!("Skill 注册表读锁已损坏"))?
            .get(name)
            .cloned()
            .with_context(|| format!("未找到 Skill：{name}；请先通过 /skills 查看可用目录"))
    }

    pub fn load_for_model(&self, name: &str) -> anyhow::Result<SkillDocument> {
        let skill = self.load(name)?;
        if !skill.summary.model_invocable {
            bail!("Skill {name} 被标记为用户专用，模型不能自动调用");
        }
        Ok(skill)
    }

    /// 为单个 Lane 创建能力快照，不改变全局注册表或其他并行 Lane。
    pub fn scoped(&self, allowed: &[String]) -> anyhow::Result<Self> {
        let skills = self
            .skills
            .read()
            .map_err(|_| anyhow::anyhow!("Skill 注册表读锁已损坏"))?;
        let mut scoped = BTreeMap::new();
        for name in allowed {
            let skill = skills
                .get(name)
                .with_context(|| format!("Lane 配置了不存在的 Skill：{name}"))?;
            scoped.insert(name.clone(), skill.clone());
        }
        Ok(Self {
            project_root: self.project_root.clone(),
            configured_paths: self.configured_paths.clone(),
            skills: RwLock::new(scoped),
        })
    }

    /// 根据当前任务自主组合工程纪律；只选择已注册且允许模型调用的 Skill。
    pub fn automatic_for_task(&self, input: &str) -> anyhow::Result<Vec<SkillDocument>> {
        let text = input.to_lowercase();
        let summaries = self.summaries();
        let mut selected = Vec::new();
        let mut select = |name: &str| {
            if !selected.iter().any(|selected_name| selected_name == name) {
                selected.push(name.to_owned());
            }
        };
        // 用户或目标明确点名时优先，不要求用户知道任何命令。
        for skill in &summaries {
            if skill.model_invocable && text.contains(&skill.name.to_lowercase()) {
                select(&skill.name);
            }
        }
        for (name, keywords) in [
            (
                "diagnosing-bugs",
                &[
                    "修复", "缺陷", "错误", "失败", "异常", "崩溃", "诊断", "排查", "bug", "debug",
                ][..],
            ),
            (
                "tdd",
                &[
                    "实现",
                    "开发",
                    "增加",
                    "新增",
                    "添加",
                    "修改",
                    "重构",
                    "修复",
                    "支持",
                    "implement",
                    "add ",
                    "fix",
                    "refactor",
                ][..],
            ),
            (
                "research",
                &["调研", "研究", "调查", "查资料", "research", "investigate"][..],
            ),
            ("code-review", &["审查", "评审", "review"][..]),
        ] {
            if keywords.iter().any(|keyword| text.contains(keyword)) {
                select(name);
            }
        }

        selected
            .into_iter()
            .filter(|name| {
                summaries
                    .iter()
                    .any(|skill| skill.model_invocable && skill.name == *name)
            })
            .take(4)
            .map(|name| self.load_for_model(&name))
            .collect()
    }

    fn discover(&self) -> anyhow::Result<BTreeMap<String, SkillDocument>> {
        let mut discovered = BTreeMap::new();
        for configured in &self.configured_paths {
            let root = if configured.is_absolute() {
                configured.clone()
            } else {
                self.project_root.join(configured)
            };
            if !root.exists() {
                debug!(path = %root.display(), "Skill 目录不存在，跳过");
                continue;
            }
            let root = root
                .canonicalize()
                .with_context(|| format!("无法解析 Skill 目录：{}", root.display()))?;
            if !root.is_dir() {
                bail!("Skill 路径不是目录：{}", root.display());
            }

            let mut entries = fs::read_dir(&root)
                .with_context(|| format!("无法读取 Skill 目录：{}", root.display()))?
                .collect::<Result<Vec<_>, _>>()?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let file_type = entry.file_type()?;
                if !file_type.is_dir() {
                    continue;
                }
                let path = entry.path().join("SKILL.md");
                if !path.is_file() {
                    continue;
                }
                let skill = parse_skill_file(&path)?;
                if skill.summary.name != entry.file_name().to_string_lossy() {
                    bail!(
                        "Skill 名称 {} 与目录名 {} 不一致：{}",
                        skill.summary.name,
                        entry.file_name().to_string_lossy(),
                        path.display()
                    );
                }
                if discovered.contains_key(&skill.summary.name) {
                    bail!("Skill 重复注册：{}", skill.summary.name);
                }
                debug!(name = %skill.summary.name, source = %path.display(), "发现 Skill");
                discovered.insert(skill.summary.name.clone(), skill);
            }
        }
        Ok(discovered)
    }
}

fn parse_skill_file(path: &Path) -> anyhow::Result<SkillDocument> {
    let metadata =
        fs::metadata(path).with_context(|| format!("无法读取 Skill 元数据：{}", path.display()))?;
    if metadata.len() > MAX_SKILL_BYTES {
        bail!("Skill 文件超过 64 KiB：{}", path.display());
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("无法读取 Skill：{}", path.display()))?
        .replace("\r\n", "\n");
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let frontmatter = normalized
        .strip_prefix("---\n")
        .context("SKILL.md 必须以 YAML frontmatter --- 开始")?;
    let end = frontmatter
        .find("\n---")
        .context("SKILL.md 缺少 frontmatter 结束标记 ---")?;
    let header = &frontmatter[..end];
    let after = &frontmatter[end + 4..];
    let instructions = after.strip_prefix('\n').unwrap_or(after).trim().to_owned();
    if instructions.is_empty() {
        bail!("Skill 正文不能为空：{}", path.display());
    }

    let mut name = None;
    let mut description = None;
    let mut disable_model_invocation = false;
    let mut invocation = None;
    for line in header.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            bail!("无法解析 Skill frontmatter 行：{line}");
        };
        let value = value.trim().trim_matches(['\'', '"']).to_owned();
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            "disable-model-invocation" => {
                disable_model_invocation = value
                    .parse::<bool>()
                    .context("disable-model-invocation 必须是 true 或 false")?;
            }
            "invocation" => invocation = Some(value),
            // 允许版本、作者等扩展元数据，不把未知字段当作指令。
            _ => {}
        }
    }
    let name = name.context("Skill 缺少 name")?;
    validate_name(&name)?;
    let description = description.context("Skill 缺少 description")?;
    if description.trim().is_empty() {
        bail!("Skill description 不能为空");
    }

    let model_invocable = match invocation.as_deref() {
        Some("user" | "user-invoked") => false,
        Some("model" | "model-invoked" | "both") | None => true,
        Some(other) => bail!("未知 Skill invocation：{other}"),
    } && !disable_model_invocation;

    Ok(SkillDocument {
        summary: SkillSummary {
            name,
            description,
            model_invocable,
        },
        instructions,
        source: path.to_path_buf(),
    })
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    let valid = !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
        && name
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric());
    if !valid {
        bail!("Skill 名称只能包含小写字母、数字、- 和 _，且必须以字母或数字开头：{name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &Path, name: &str, description: &str, body: &str) {
        let directory = root.join(name);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn discovers_metadata_and_loads_full_instructions() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        write_skill(
            directory.path(),
            "code-review",
            "代码审查",
            "先运行测试，再审查差异。",
        );
        let registry = SkillRegistry::new(directory.path(), &[PathBuf::from(".")]);
        assert_eq!(registry.reload()?, 1);
        assert_eq!(registry.catalog_prompt(), "- code-review：代码审查");
        let skill = registry.load("code-review")?;
        assert_eq!(skill.instructions, "先运行测试，再审查差异。");
        assert!(registry.load("missing").is_err());
        Ok(())
    }

    #[test]
    fn invalid_reload_preserves_the_previous_registry() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        write_skill(directory.path(), "code-review", "代码审查", "旧指令");
        let registry = SkillRegistry::new(directory.path(), &[PathBuf::from(".")]);
        registry.reload()?;
        fs::write(
            directory.path().join("code-review/SKILL.md"),
            "not frontmatter",
        )?;
        assert!(registry.reload().is_err());
        assert_eq!(registry.load("code-review")?.instructions, "旧指令");
        Ok(())
    }

    #[test]
    fn duplicate_names_and_directory_mismatch_are_rejected() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        write_skill(directory.path(), "one", "第一个", "一");
        write_skill(directory.path(), "two", "第二个", "二");
        fs::create_dir(directory.path().join("other"))?;
        fs::write(
            directory.path().join("other/SKILL.md"),
            "---\nname: one\ndescription: 重复\n---\n重复",
        )?;
        let registry = SkillRegistry::new(directory.path(), &[PathBuf::from(".")]);
        assert!(registry.reload().is_err());

        fs::write(
            directory.path().join("other/SKILL.md"),
            "---\nname: different\ndescription: 不匹配\n---\n不匹配",
        )?;
        assert!(registry.reload().is_err());
        Ok(())
    }

    #[test]
    fn autonomous_selection_composes_engineering_disciplines_and_respects_policy()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        write_skill(directory.path(), "tdd", "测试驱动", "先写失败测试");
        write_skill(directory.path(), "diagnosing-bugs", "缺陷诊断", "先复现");
        let custom = directory.path().join("orchestrate");
        fs::create_dir(&custom)?;
        fs::write(
            custom.join("SKILL.md"),
            "---\nname: orchestrate\ndescription: 人工编排\ndisable-model-invocation: true\n---\n仅人工使用",
        )?;
        let registry = SkillRegistry::new(directory.path(), &[PathBuf::from(".")]);
        registry.reload()?;

        let selected = registry.automatic_for_task("修复这个崩溃")?;
        let names = selected
            .iter()
            .map(|skill| skill.summary.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["diagnosing-bugs", "tdd"]);
        assert!(!registry.catalog_prompt().contains("orchestrate"));
        assert!(registry.load_for_model("orchestrate").is_err());
        assert!(registry.automatic_for_task("只做编排")?.is_empty());
        Ok(())
    }
}
