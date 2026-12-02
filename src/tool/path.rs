use std::path::{Path, PathBuf};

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
