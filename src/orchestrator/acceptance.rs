//! 结构化验收：只根据宿主文件、受控 ffprobe 和当前工作单证据裁决。

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::slice::AcceptanceCriterion;

#[derive(Deserialize)]
struct TestEvidencePayload {
    schema_version: u32,
    command: evidence::EvidenceCommand,
    exit_code: Option<i32>,
}

fn test_payload(payload_json: Option<&str>) -> Option<TestEvidencePayload> {
    serde_json::from_str(payload_json?).ok()
}

pub(super) fn structured_acceptance_failure(
    store: &WorkStore,
    project_root: Option<&Path>,
    contract: &SliceContract,
    work_item: &WorkItem,
) -> anyhow::Result<Option<String>> {
    for criterion in &contract.acceptance {
        let check = match criterion {
            AcceptanceCriterion::Test { program, args } => {
                let evidence = store.evidence_for_work_item(&work_item.id)?;
                let location = format!("test://{program} {}", args.join(" "));
                let expected = evidence::EvidenceCommand {
                    program: program.clone(),
                    args: args.clone(),
                };
                let passed = evidence.iter().any(|record| {
                    record.kind == "test_success"
                        && test_payload(record.payload_json.as_deref()).is_some_and(|payload| {
                            payload.schema_version == 1
                                && payload.exit_code == Some(0)
                                && payload.command == expected
                        })
                });
                AcceptanceCheck {
                    location,
                    content_hash: criterion_hash(criterion)?,
                    description: if passed {
                        "当前工作单存在匹配的真实测试成功证据".to_owned()
                    } else {
                        format!(
                            "缺少当前工作单的真实测试成功证据：{program} {}；\
                             请在最后修改后以完全一致的 program/args 成功运行，并确保它是当前工作单最后一次项目测试；\
                             历史工作单、不同参数、test_stale 或失败结果均无效",
                            args.join(" ")
                        )
                    },
                    passed,
                }
            }
            AcceptanceCriterion::Artifact { path, min_bytes } => {
                let location = path.clone();
                match resolve_artifact(project_root, path).and_then(|file| {
                    let metadata = file.metadata().context("无法读取验收产物元信息")?;
                    if !metadata.is_file() {
                        bail!("验收产物不是普通文件");
                    }
                    let passed = metadata.len() >= *min_bytes;
                    let description = format!(
                        "文件 {} 实际 {} 字节，要求至少 {} 字节",
                        file.display(),
                        metadata.len(),
                        min_bytes
                    );
                    Ok((passed, description, hash_file(&file)?))
                }) {
                    Ok((passed, description, content_hash)) => AcceptanceCheck {
                        location,
                        content_hash,
                        description,
                        passed,
                    },
                    Err(error) => AcceptanceCheck {
                        location,
                        content_hash: criterion_hash(criterion)?,
                        description: format!("文件验收失败：{error:#}"),
                        passed: false,
                    },
                }
            }
            AcceptanceCriterion::Media {
                path,
                width,
                height,
                min_duration_ms,
                max_duration_ms,
                require_audio,
            } => {
                let location = path.clone();
                match probe_media(project_root, path) {
                    Ok(media) => {
                        let duration_valid =
                            (*min_duration_ms..=*max_duration_ms).contains(&media.duration_ms);
                        let size_valid = media.width == *width && media.height == *height;
                        let audio_valid = !require_audio || media.has_audio;
                        let passed = duration_valid && size_valid && audio_valid;
                        AcceptanceCheck {
                            location,
                            content_hash: media.content_hash,
                            description: format!(
                                "媒体实测 {}x{}、{}ms、音轨={}；要求 {}x{}、{}–{}ms、需要音轨={}",
                                media.width,
                                media.height,
                                media.duration_ms,
                                media.has_audio,
                                width,
                                height,
                                min_duration_ms,
                                max_duration_ms,
                                require_audio
                            ),
                            passed,
                        }
                    }
                    Err(error) => AcceptanceCheck {
                        location,
                        content_hash: criterion_hash(criterion)?,
                        description: format!("媒体验收失败：{error:#}"),
                        passed: false,
                    },
                }
            }
        };
        let passed = check.passed;
        store.add_evidence(
            &work_item.id,
            if passed {
                "acceptance_success"
            } else {
                "acceptance_failure"
            },
            &check.location,
            &check.content_hash,
            &check.description,
        )?;
        if !passed {
            return Ok(Some(check.description));
        }
    }
    Ok(None)
}

struct AcceptanceCheck {
    location: String,
    content_hash: String,
    description: String,
    passed: bool,
}

fn criterion_hash(criterion: &AcceptanceCriterion) -> anyhow::Result<String> {
    Ok(format!(
        "sha256:{}",
        hex::encode(Sha256::digest(serde_json::to_vec(criterion)?))
    ))
}

fn resolve_artifact(project_root: Option<&Path>, path: &str) -> anyhow::Result<PathBuf> {
    let root = project_root.context("未配置项目工作区，无法核验产物")?;
    let root = root.canonicalize().context("无法解析项目工作区")?;
    let file = root.join(path).canonicalize().context("验收产物不存在")?;
    if !file.starts_with(&root) {
        bail!("验收产物逃逸项目工作区");
    }
    Ok(file)
}

fn hash_file(path: &Path) -> anyhow::Result<String> {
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

struct MediaMeasurement {
    width: u32,
    height: u32,
    duration_ms: u64,
    has_audio: bool,
    content_hash: String,
}

#[derive(Deserialize)]
struct ProbeDocument {
    streams: Vec<ProbeStream>,
    format: ProbeFormat,
}

#[derive(Deserialize)]
struct ProbeStream {
    codec_type: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: String,
}

fn probe_media(project_root: Option<&Path>, path: &str) -> anyhow::Result<MediaMeasurement> {
    let file = resolve_artifact(project_root, path)?;
    let mut command = Command::new("ffprobe");
    command.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration:stream=codec_type,width,height",
        "-of",
        "json",
    ]);
    command.arg(&file);
    let output = crate::tool::process::run_bounded(
        command,
        Duration::from_secs(10),
        &crate::tool::process::CancellationToken::default(),
    )?;
    if !output.status.success() {
        bail!("ffprobe 失败：{}", String::from_utf8_lossy(&output.stderr));
    }
    let document: ProbeDocument =
        serde_json::from_slice(&output.stdout).context("ffprobe 输出不是有效 JSON")?;
    let video = document
        .streams
        .iter()
        .find(|stream| stream.codec_type == "video")
        .context("媒体没有视频流")?;
    let duration_seconds = document
        .format
        .duration
        .parse::<f64>()
        .context("媒体时长无效")?;
    if !duration_seconds.is_finite() || duration_seconds < 0.0 {
        bail!("媒体时长不是有限非负数");
    }
    Ok(MediaMeasurement {
        width: video.width.context("视频宽度缺失")?,
        height: video.height.context("视频高度缺失")?,
        duration_ms: (duration_seconds * 1_000.0).round() as u64,
        has_audio: document
            .streams
            .iter()
            .any(|stream| stream.codec_type == "audio"),
        content_hash: hash_file(&file)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> anyhow::Result<(tempfile::TempDir, WorkStore, WorkItem)> {
        let directory = tempfile::tempdir()?;
        let store = WorkStore::open(&directory.path().join("work.db"))?;
        let lane = store.create_lane("验收")?;
        let item = store.create_work_item(&lane.id, "agent_turn", serde_json::json!({}))?;
        Ok((directory, store, item))
    }

    #[test]
    fn artifact_acceptance_uses_real_file_size_and_records_outcomes() -> anyhow::Result<()> {
        let (directory, store, item) = fixture()?;
        std::fs::write(directory.path().join("artifact.txt"), "hello")?;
        let mut contract = SliceContract::single("产物", "生成产物");
        contract.acceptance = vec![AcceptanceCriterion::Artifact {
            path: "artifact.txt".to_owned(),
            min_bytes: 5,
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_none()
        );
        contract.acceptance = vec![AcceptanceCriterion::Artifact {
            path: "artifact.txt".to_owned(),
            min_bytes: 6,
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_some()
        );
        let evidence = store.evidence_for_work_item(&item.id)?;
        assert!(
            evidence
                .iter()
                .any(|record| record.kind == "acceptance_success")
        );
        assert!(
            evidence
                .iter()
                .any(|record| record.kind == "acceptance_failure")
        );
        Ok(())
    }

    #[test]
    fn test_acceptance_requires_matching_current_work_item_evidence() -> anyhow::Result<()> {
        let (directory, store, item) = fixture()?;
        store.add_evidence_with_payload(
            &item.id,
            "test_success",
            "lane://test",
            "sha256:test",
            "这段展示文本故意不参与业务判断",
            Some(
                r#"{"schema_version":1,"command":{"program":"python3","args":["-m","pytest","-q"]},"exit_code":0}"#,
            ),
        )?;
        let mut contract = SliceContract::single("测试", "运行测试");
        contract.acceptance = vec![AcceptanceCriterion::Test {
            program: "python3".to_owned(),
            args: vec!["-m".to_owned(), "pytest".to_owned(), "-q".to_owned()],
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_none()
        );
        contract.acceptance = vec![AcceptanceCriterion::Test {
            program: "cargo".to_owned(),
            args: vec!["test".to_owned()],
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn legacy_description_alone_cannot_pass_structured_test_acceptance() -> anyhow::Result<()> {
        let (directory, store, item) = fixture()?;
        store.add_evidence(
            &item.id,
            "test_success",
            "lane://legacy",
            "sha256:legacy",
            r#"工具 run_command 返回 10 字节；参数：{"program":"cargo","args":["test"]}"#,
        )?;
        let mut contract = SliceContract::single("测试", "运行测试");
        contract.acceptance = vec![AcceptanceCriterion::Test {
            program: "cargo".to_owned(),
            args: vec!["test".to_owned()],
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_some(),
            "没有结构化载荷的旧记录只能保留展示，不能通过新验收"
        );
        Ok(())
    }

    #[test]
    fn test_acceptance_parses_equivalent_json_and_rejects_different_commands() -> anyhow::Result<()>
    {
        for arguments in [
            r#"{"args":["test","./..."],"program":"go"}"#,
            r#"{
                "args": ["test", "./..."],
                "program": "go"
            }"#,
        ] {
            let (directory, store, item) = fixture()?;
            let payload = serde_json::json!({
                "schema_version": 1,
                "command": serde_json::from_str::<serde_json::Value>(arguments)?,
                "exit_code": 0,
            })
            .to_string();
            store.add_evidence_with_payload(
                &item.id,
                "test_success",
                "lane://test",
                "sha256:test",
                "仅用于展示的文本",
                Some(&payload),
            )?;
            let mut contract = SliceContract::single("测试", "运行 Go 测试");
            contract.acceptance = vec![AcceptanceCriterion::Test {
                program: "go".to_owned(),
                args: vec!["test".to_owned(), "./...".to_owned()],
            }];
            assert!(
                structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                    .is_none(),
                "等价 JSON 不应影响验收：{arguments}"
            );
            contract.acceptance = vec![AcceptanceCriterion::Test {
                program: "go".to_owned(),
                args: vec!["test".to_owned(), "-count=1".to_owned(), "./...".to_owned()],
            }];
            assert!(
                structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                    .is_some(),
                "不同测试参数不能被误接受：{arguments}"
            );
        }
        Ok(())
    }

    #[test]
    fn media_acceptance_uses_bounded_ffprobe_measurement() -> anyhow::Result<()> {
        if Command::new("ffmpeg").arg("-version").output().is_err()
            || Command::new("ffprobe").arg("-version").output().is_err()
        {
            return Ok(());
        }
        let (directory, store, item) = fixture()?;
        let output = directory.path().join("output.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x64:d=1",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-t",
                "1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&output)
            .status()?;
        assert!(status.success());
        let mut contract = SliceContract::single("媒体", "生成媒体");
        contract.acceptance = vec![AcceptanceCriterion::Media {
            path: "output.mp4".to_owned(),
            width: 64,
            height: 64,
            min_duration_ms: 500,
            max_duration_ms: 1_500,
            require_audio: true,
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_none()
        );
        contract.acceptance = vec![AcceptanceCriterion::Media {
            path: "output.mp4".to_owned(),
            width: 128,
            height: 64,
            min_duration_ms: 500,
            max_duration_ms: 1_500,
            require_audio: true,
        }];
        assert!(
            structured_acceptance_failure(&store, Some(directory.path()), &contract, &item)?
                .is_some()
        );
        Ok(())
    }
}
