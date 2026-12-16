//! 工作区产物的路径、安全和有界读取；供验收与授权下载共用。

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

pub fn resolve_workspace_file(root: &Path, location: &str) -> anyhow::Result<PathBuf> {
    if location.is_empty() || location.contains("://") || Path::new(location).is_absolute() {
        bail!("产物必须使用当前工作区内的相对普通文件路径");
    }
    let root = root.canonicalize().context("无法解析项目工作区")?;
    let file = root
        .join(location)
        .canonicalize()
        .context("验收产物不存在")?;
    if !file.starts_with(&root) {
        bail!("验收产物逃逸项目工作区");
    }
    if !file.metadata()?.is_file() {
        bail!("验收产物不是普通文件");
    }
    Ok(file)
}

pub fn hash_file(path: &Path) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
}

pub fn read_bounded(path: &Path, maximum: usize) -> anyhow::Result<Vec<u8>> {
    let metadata = path.metadata().context("无法读取产物元信息")?;
    if metadata.len() > maximum as u64 {
        bail!("产物超过 {} 字节下载上限", maximum);
    }
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(maximum as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        bail!("产物读取期间超过下载上限");
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ArtifactError {
    #[error("验收产物记录或文件不存在")]
    NotFound,
    #[error("只有验收成功且绑定工作区普通文件的产物可以下载")]
    Forbidden,
    #[error("产物超过配置的下载上限")]
    TooLarge,
    #[error("文件内容已变化，拒绝下载旧哈希对应的产物")]
    HashMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceArtifact {
    pub id: String,
    pub work_item_id: String,
    pub file_name: String,
    pub content_hash: String,
    pub bytes: Vec<u8>,
}

pub fn load_evidence_artifact(
    store: &crate::work::WorkStore,
    root: &Path,
    maximum: usize,
    id: &str,
) -> anyhow::Result<EvidenceArtifact> {
    let Some(record) = store.evidence_by_id(id)? else {
        return Err(anyhow::anyhow!(ArtifactError::NotFound));
    };
    if record.kind != "acceptance_success" {
        bail!(ArtifactError::Forbidden);
    }
    let file = resolve_workspace_file(root, &record.artifact_location).map_err(|error| {
        if error.to_string().contains("不存在") {
            anyhow::anyhow!(ArtifactError::NotFound)
        } else {
            error
        }
    })?;
    let bytes = read_bounded(&file, maximum).map_err(|error| {
        if error.to_string().contains("上限") {
            anyhow::anyhow!(ArtifactError::TooLarge)
        } else {
            error
        }
    })?;
    let content_hash = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));
    if content_hash != record.content_hash {
        bail!(ArtifactError::HashMismatch);
    }
    Ok(EvidenceArtifact {
        id: record.id,
        work_item_id: record.work_item_id,
        file_name: file
            .file_name()
            .and_then(|name| name.to_str())
            .context("产物文件名无效")?
            .to_owned(),
        content_hash,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_artifacts_are_canonical_and_bounded() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("artifact.txt"), b"real-content").unwrap();
        let file = resolve_workspace_file(directory.path(), "artifact.txt").unwrap();
        assert_eq!(read_bounded(&file, 32).unwrap(), b"real-content");
        assert_eq!(
            hash_file(&file).unwrap(),
            "sha256:7af227b174cc44f1c369b575e2b77cac4744611cd2e2bf123ce63643fee0741b"
        );
        assert!(read_bounded(&file, 3).is_err());
        assert!(resolve_workspace_file(directory.path(), "../outside").is_err());
        assert!(resolve_workspace_file(directory.path(), "lane://tool/1").is_err());
        assert!(resolve_workspace_file(directory.path(), "/etc/passwd").is_err());
        assert!(resolve_workspace_file(directory.path(), "missing").is_err());
    }

    #[test]
    fn evidence_download_checks_kind_size_and_current_hash() {
        let directory = tempfile::tempdir().unwrap();
        let store = crate::work::WorkStore::open(&directory.path().join("work.db")).unwrap();
        let lane = store.create_lane("产物测试").unwrap();
        let item = store
            .create_work_item(&lane.id, "agent_turn", serde_json::json!({}))
            .unwrap();
        std::fs::write(directory.path().join("artifact.txt"), b"real-content").unwrap();
        let hash = hash_file(&directory.path().join("artifact.txt")).unwrap();
        let record = store
            .add_evidence(
                &item.id,
                "acceptance_success",
                "artifact.txt",
                &hash,
                "真实文件",
            )
            .unwrap();

        let loaded = load_evidence_artifact(&store, directory.path(), 32, &record.id).unwrap();
        assert_eq!(loaded.bytes, b"real-content");
        assert_eq!(loaded.file_name, "artifact.txt");
        assert!(load_evidence_artifact(&store, directory.path(), 32, "missing").is_err());
        assert!(load_evidence_artifact(&store, directory.path(), 3, &record.id).is_err());

        let other = store
            .add_evidence(
                &item.id,
                "tool_result",
                "lane://tool/1",
                &hash,
                "非文件证据",
            )
            .unwrap();
        assert!(load_evidence_artifact(&store, directory.path(), 32, &other.id).is_err());
        std::fs::write(directory.path().join("artifact.txt"), b"changed").unwrap();
        assert!(load_evidence_artifact(&store, directory.path(), 32, &record.id).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"secret").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret"),
            directory.path().join("escape"),
        )
        .unwrap();
        assert!(resolve_workspace_file(directory.path(), "escape").is_err());
    }
}
