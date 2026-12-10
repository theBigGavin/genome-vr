use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

/// 同一执行器共享的工作区根目录快照；不同 Session 和后台执行器互不修改。
pub type WorkspaceRoot = Arc<RwLock<PathBuf>>;

pub fn workspace_root(root: PathBuf) -> WorkspaceRoot {
    Arc::new(RwLock::new(root))
}

use anyhow::{Context, bail};
use tracing::debug;

/// 解析一个已经存在的路径，并确认它位于工具根目录内。
///
/// canonicalize 会解析 .. 和符号链接，因此检查的是最终路径，
/// 而不是模型提交的原始字符串。
///
/// 这属于应用层边界检查，不是操作系统沙箱。
pub(super) fn resolve_existing(root: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    debug!(
        root = %root.display(),
        requested_path = requested,
        "开始解析工具路径"
    );

    let root = root.canonicalize().context("无法解析工具根目录")?;

    // 目标必须已经存在，否则 canonicalize 会失败。
    // 将来实现 write_file 时，应单独解析其父目录。
    let path = root
        .join(requested)
        .canonicalize()
        .with_context(|| format!("无法找到路径：{requested}"))?;

    // 同时阻止 ../ 路径逃逸和指向根目录之外的符号链接。
    if !path.starts_with(&root) {
        bail!("禁止访问当前项目目录之外的路径");
    }

    debug!(
        canonical_path = %path.display(),
        "工具路径安全检查通过"
    );

    Ok(path)
}

/// 解析一个准备写入的目标路径。
///
/// 已存在目标必须解析后仍位于 root 内；新目标的父目录必须已经存在。
/// 该函数不会自动创建目录，也不会跟随指向项目外的符号链接。
pub(super) fn resolve_for_write(root: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    if requested.trim().is_empty() {
        bail!("写入路径不能为空");
    }

    let root = root.canonicalize().context("无法解析工具根目录")?;
    let candidate = root.join(requested);

    if candidate.exists() {
        let path = candidate
            .canonicalize()
            .with_context(|| format!("无法解析写入目标：{requested}"))?;

        if !path.starts_with(&root) {
            bail!("禁止写入当前项目目录之外的路径");
        }

        if !path.is_file() {
            bail!("写入目标不是普通文件：{}", path.display());
        }

        return Ok(path);
    }

    let parent = candidate
        .parent()
        .context("写入目标缺少父目录")?
        .canonicalize()
        .with_context(|| format!("写入目标的父目录不存在：{requested}"))?;

    if !parent.starts_with(&root) {
        bail!("禁止写入当前项目目录之外的路径");
    }

    let file_name = candidate.file_name().context("写入目标缺少文件名")?;

    debug!(
        canonical_parent = %parent.display(),
        requested_path = requested,
        "新文件写入路径检查通过"
    );

    Ok(parent.join(file_name))
}
