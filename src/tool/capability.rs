use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, bail};
use serde::Deserialize;

use super::{Tool, WorkspaceRoot};

const MAX_PROBE_NAMES: usize = 16;

/// 只查询可执行文件位置，不启动目标程序，也不产生外部副作用。
#[derive(Default)]
pub struct CapabilityProbeTool {
    cache: Mutex<BTreeMap<String, Option<PathBuf>>>,
}

#[derive(Deserialize)]
struct ProbeArgs {
    names: Vec<String>,
}

impl Tool for CapabilityProbeTool {
    fn name(&self) -> &'static str {
        "probe_capability"
    }

    fn description(&self) -> &'static str {
        "只读查询 PATH 中程序是否存在及其实际路径，用于规划前能力核查；不执行被查询程序"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "names": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": MAX_PROBE_NAMES,
                    "description": "程序名，例如 ffmpeg、ffprobe、python3"
                }
            },
            "required": ["names"]
        })
    }

    fn execute(&self, arguments: &str) -> anyhow::Result<String> {
        let args: ProbeArgs =
            serde_json::from_str(arguments).context("probe_capability 参数不是有效 JSON")?;
        if args.names.is_empty() || args.names.len() > MAX_PROBE_NAMES {
            bail!("names 必须包含 1 到 {MAX_PROBE_NAMES} 个程序名");
        }
        let mut output = Vec::new();
        for name in args.names {
            validate_name(&name)?;
            if let Some(cached) = self
                .cache
                .lock()
                .map_err(|_| anyhow::anyhow!("能力查询缓存锁已损坏"))?
                .get(&name)
                .cloned()
            {
                output.push((name, cached));
                continue;
            }
            let found = find_executable_in(std::env::var_os("PATH").as_deref(), &name);
            self.cache
                .lock()
                .map_err(|_| anyhow::anyhow!("能力查询缓存锁已损坏"))?
                .insert(name.clone(), found.clone());
            output.push((name, found));
        }
        Ok(serde_json::to_string_pretty(
            &output
                .into_iter()
                .map(|(name, path)| {
                    serde_json::json!({
                        "name": name,
                        "available": path.is_some(),
                        "path": path.map(|path| path.display().to_string()),
                    })
                })
                .collect::<Vec<_>>(),
        )?)
    }

    fn clone_for_workspace(&self, _root: &WorkspaceRoot) -> Arc<dyn Tool> {
        Arc::new(Self::default())
    }
}

pub fn capabilities(names: &[&str]) -> serde_json::Value {
    names
        .iter()
        .map(|name| {
            let path = find_executable_in(std::env::var_os("PATH").as_deref(), name);
            serde_json::json!({
                "name": name,
                "available": path.is_some(),
                "path": path.map(|path| path.display().to_string()),
            })
        })
        .collect()
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty()
        || !name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        bail!("程序名只能包含 ASCII 字母、数字、-、_ 和 .");
    }
    Ok(())
}

fn find_executable_in(path: Option<&std::ffi::OsStr>, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path?).find_map(|directory| {
        let candidate = directory.join(name);
        if is_executable(&candidate) {
            Some(candidate)
        } else {
            None
        }
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_finds_only_real_executables() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("video-tool");
        std::fs::write(&executable, "#!/bin/sh\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))?;
        }
        let path = std::env::join_paths([directory.path()])?;
        assert_eq!(
            find_executable_in(Some(&path), "video-tool"),
            Some(executable)
        );
        assert_eq!(find_executable_in(Some(&path), "missing-tool"), None);
        assert!(validate_name("../ffmpeg").is_err());
        Ok(())
    }

    #[test]
    fn tool_reports_availability_without_starting_programs() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("video-tool");
        std::fs::write(&executable, "#!/bin/sh\nexit 99\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))?;
        }
        let path = std::env::join_paths([directory.path()])?;
        assert!(find_executable_in(Some(&path), "video-tool").is_some());
        let output = CapabilityProbeTool::default().execute("{\"names\":[\"missing-tool\"]}")?;
        assert!(output.contains("\"available\": false"));
        Ok(())
    }
}
