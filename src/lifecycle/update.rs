use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, bail};
use chrono::Utc;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::lifecycle::{
    AppPaths, DEFAULT_REPOSITORY, copy_directory,
    service::{self, ServiceAction},
};

#[derive(Clone, Debug, Default)]
pub struct UpdateOptions {
    pub check: bool,
    pub version: Option<String>,
    pub rollback: bool,
    pub repository: Option<String>,
    pub archive: Option<PathBuf>,
    pub checksums: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub async fn run(paths: &AppPaths, options: UpdateOptions) -> anyhow::Result<()> {
    if options.rollback {
        return rollback(paths).await;
    }
    if let Some(archive) = options.archive {
        let checksums = options
            .checksums
            .context("本地更新包需要同时提供 --checksums")?;
        return install_archive(paths, &archive, &checksums, "local").await;
    }

    let repository = options
        .repository
        .unwrap_or_else(|| DEFAULT_REPOSITORY.to_owned());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(format!("genome-vr/{}", env!("CARGO_PKG_VERSION")))
        .build()?;
    let release_url = if let Some(version) = &options.version {
        format!("https://api.github.com/repos/{repository}/releases/tags/{version}")
    } else {
        format!("https://api.github.com/repos/{repository}/releases/latest")
    };
    let release = client
        .get(release_url)
        .send()
        .await
        .context("无法查询 GitHub Release")?
        .error_for_status()
        .context("GitHub Release 查询失败")?
        .json::<Release>()
        .await
        .context("无法解析 GitHub Release")?;
    println!(
        "当前版本：{}，Release：{}",
        env!("CARGO_PKG_VERSION"),
        release.tag_name
    );
    if options.check {
        for asset in &release.assets {
            println!("  {}", asset.name);
        }
        return Ok(());
    }

    let asset_name = release_asset_name(&release.tag_name)?;
    let archive_asset = release
        .assets
        .iter()
        .find(|asset| asset.name == asset_name)
        .with_context(|| format!("Release 缺少当前平台安装包：{asset_name}"))?;
    let checksum_asset = release
        .assets
        .iter()
        .find(|asset| asset.name == "SHA256SUMS")
        .context("Release 缺少 SHA256SUMS")?;
    let staging = paths.root().join("updates").join(
        Utc::now()
            .timestamp_nanos_opt()
            .unwrap_or_default()
            .to_string(),
    );
    fs::create_dir_all(&staging)?;
    let archive = staging.join(&archive_asset.name);
    let checksums = staging.join("SHA256SUMS");
    download(&client, &archive_asset.browser_download_url, &archive).await?;
    download(&client, &checksum_asset.browser_download_url, &checksums).await?;
    install_archive(paths, &archive, &checksums, &release.tag_name).await
}

async fn download(client: &reqwest::Client, url: &str, path: &Path) -> anyhow::Result<()> {
    let bytes = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("无法下载：{url}"))?
        .error_for_status()?
        .bytes()
        .await?;
    fs::write(path, bytes).with_context(|| format!("无法写入：{}", path.display()))?;
    Ok(())
}

fn release_asset_name(version: &str) -> anyhow::Result<String> {
    let platform = match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x86_64",
        (os, arch) => bail!("暂不支持 {os}-{arch} 的自动更新包"),
    };
    Ok(format!("genome-{version}-{platform}.tar.gz"))
}

async fn install_archive(
    paths: &AppPaths,
    archive: &Path,
    checksums: &Path,
    version: &str,
) -> anyhow::Result<()> {
    if paths.is_development() {
        bail!("源码运行目录不能通过 update 替换；请在安装后的 Genome 上执行更新");
    }
    verify_checksum(archive, checksums)?;
    paths.ensure_directories()?;
    let staging = archive
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("extracted");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let extraction = Command::new("tar")
        .args(["-xzf"])
        .arg(archive)
        .arg("-C")
        .arg(&staging)
        .output()
        .context("无法解压 Release 包")?;
    if !extraction.status.success() {
        bail!(
            "Release 包解压失败：{}",
            String::from_utf8_lossy(&extraction.stderr)
        );
    }
    let executable = env::current_exe().context("无法定位当前 genome-vr")?;
    let new_executable = staging.join("bin/genome-vr");
    if !new_executable.is_file() {
        bail!("Release 包缺少 bin/genome-vr");
    }
    for config in ["config.base.toml", "config.advance.toml"] {
        if !staging.join("config").join(config).is_file() {
            bail!("Release 包缺少 config/{config}");
        }
    }

    let was_running =
        crate::lifecycle::daemon_request(paths, crate::lifecycle::DaemonRequest::Health)
            .await
            .is_ok();
    if was_running {
        service::run(paths, ServiceAction::Stop).await?;
    }
    let backup = match create_backup(paths, &executable, version) {
        Ok(backup) => backup,
        Err(error) => {
            if was_running {
                let _ = service::run(paths, ServiceAction::Start).await;
            }
            return Err(error).context("更新备份失败，未修改现有安装");
        }
    };
    let mut result = install_files(paths, &staging, &executable);
    if result.is_ok() && was_running {
        result = service::run(paths, ServiceAction::Start).await;
    }
    if result.is_ok() {
        result = verify_install(paths, &executable, was_running).await;
    }
    if let Err(error) = result {
        let restore = restore_backup(paths, &backup, &executable);
        if was_running {
            let _ = service::run(paths, ServiceAction::Start).await;
        }
        restore.context("更新失败后的自动恢复也失败，请检查备份目录")?;
        return Err(error).context("更新或服务重启失败，已恢复更新前版本和数据");
    }
    println!("更新完成：{version}；备份位于 {}", backup.display());
    Ok(())
}

fn verify_checksum(archive: &Path, checksums: &Path) -> anyhow::Result<()> {
    let expected_text = fs::read_to_string(checksums)
        .with_context(|| format!("无法读取校验文件：{}", checksums.display()))?;
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .context("安装包名称无效")?;
    let expected = expected_text
        .lines()
        .find_map(|line| {
            let (hash, file) = line
                .split_whitespace()
                .next()
                .zip(line.split_whitespace().nth(1))?;
            (file.trim_start_matches('*') == name).then(|| hash.to_owned())
        })
        .context("SHA256SUMS 中没有当前安装包")?;
    let actual = format!("{:x}", Sha256::digest(fs::read(archive)?));
    if actual != expected {
        bail!("安装包 SHA256 不匹配：期望 {expected}，实际 {actual}");
    }
    Ok(())
}

fn create_backup(paths: &AppPaths, executable: &Path, version: &str) -> anyhow::Result<PathBuf> {
    let backup = paths.backups_dir().join(format!(
        "{}-{}",
        Utc::now().format("%Y%m%dT%H%M%S%9fZ"),
        version.replace(['/', '\\'], "-")
    ));
    fs::create_dir_all(&backup)?;
    fs::copy(executable, backup.join("genome-vr"))?;
    let genomed = executable.with_file_name("genomed");
    if genomed.is_file() {
        fs::copy(genomed, backup.join("genomed"))?;
    }
    for (name, path) in [
        ("config.extends.toml", paths.local_config()),
        ("sessions", paths.sessions_dir()),
        (".agent", paths.agent_dir()),
        ("config", paths.root().join("config")),
    ] {
        if path.is_dir() {
            copy_directory(&path, &backup.join(name))?;
        } else if path.is_file() {
            fs::copy(path, backup.join(name))?;
        }
    }
    Ok(backup)
}

fn install_files(paths: &AppPaths, staging: &Path, executable: &Path) -> anyhow::Result<()> {
    let replacement = executable.with_extension("new");
    fs::copy(staging.join("bin/genome-vr"), &replacement)?;
    fs::rename(&replacement, executable).context("无法原子替换 genome-vr")?;
    let genomed = executable.with_file_name("genomed");
    if staging.join("bin/genomed").is_file() {
        let replacement = genomed.with_extension("new");
        fs::copy(staging.join("bin/genomed"), &replacement)?;
        fs::rename(&replacement, &genomed).context("无法原子替换 genomed")?;
    }
    for config in ["config.base.toml", "config.advance.toml"] {
        fs::copy(
            staging.join("config").join(config),
            paths.root().join("config").join(config),
        )?;
    }
    if staging.join("skills").is_dir() {
        copy_directory(&staging.join("skills"), &paths.root().join("skills"))?;
    }
    Ok(())
}

async fn verify_install(paths: &AppPaths, executable: &Path, online: bool) -> anyhow::Result<()> {
    if !online {
        return verify_install_once(paths, executable, false);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match verify_install_once(paths, executable, true) {
            Ok(()) => return Ok(()),
            Err(error) if std::time::Instant::now() >= deadline => {
                return Err(error).context("新二进制服务与网关在 30 秒内未通过验收");
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
}

fn verify_install_once(paths: &AppPaths, executable: &Path, online: bool) -> anyhow::Result<()> {
    let mut command = Command::new(executable);
    command.args(["doctor", "--json"]);
    if online {
        command.arg("--require-service");
    } else {
        command.arg("--offline");
    }
    let output = command
        .env("GENOME_HOME", paths.root())
        .output()
        .context("无法执行新二进制的 doctor 验收")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!("新二进制 doctor 返回 {}：{stdout}{stderr}", output.status);
    }
    let report: serde_json::Value =
        serde_json::from_str(&stdout).context("新二进制 doctor 没有返回有效 JSON")?;
    if report.get("healthy").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(())
    } else {
        bail!("新二进制的 doctor 检查未通过：{stdout}")
    }
}

async fn rollback(paths: &AppPaths) -> anyhow::Result<()> {
    let latest = fs::read_dir(paths.backups_dir())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .max_by_key(|path| path.file_name().map(|name| name.to_owned()))
        .context("没有可回滚的备份")?;
    let was_running =
        crate::lifecycle::daemon_request(paths, crate::lifecycle::DaemonRequest::Health)
            .await
            .is_ok();
    if was_running {
        service::run(paths, ServiceAction::Stop).await?;
    }
    let executable = env::current_exe()?;
    restore_backup(paths, &latest, &executable)?;
    if was_running {
        service::run(paths, ServiceAction::Start).await?;
    }
    verify_install(paths, &executable, was_running).await?;
    println!("已从备份回滚：{}", latest.display());
    Ok(())
}

fn restore_backup(paths: &AppPaths, backup: &Path, executable: &Path) -> anyhow::Result<()> {
    let replacement = executable.with_extension("rollback");
    fs::copy(backup.join("genome-vr"), &replacement)?;
    fs::rename(replacement, executable)?;
    let genomed = executable.with_file_name("genomed");
    if backup.join("genomed").is_file() {
        let replacement = genomed.with_extension("rollback");
        fs::copy(backup.join("genomed"), &replacement)?;
        fs::rename(replacement, genomed)?;
    }
    for (name, path) in [
        ("config.extends.toml", paths.local_config()),
        ("sessions", paths.sessions_dir()),
        (".agent", paths.agent_dir()),
        ("config", paths.root().join("config")),
    ] {
        let source = backup.join(name);
        if source.is_dir() {
            if path.exists() {
                fs::remove_dir_all(&path)?;
            }
            copy_directory(&source, &path)?;
        } else if source.is_file() {
            fs::copy(source, path)?;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn online_verification_retries_transient_doctor_failures() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let paths = AppPaths::with_root(directory.path().join("genome"));
        let executable = directory.path().join("genome-vr");
        let attempts = directory.path().join("attempts");
        fs::write(
            &executable,
            format!(
                r#"#!/bin/sh
count=$(cat "{}" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "{}"
if [ "$count" -lt 3 ]; then
  echo '{{"healthy":false,"checks":[]}}'
  exit 1
fi
echo '{{"healthy":true,"checks":[]}}'
"#,
                attempts.display(),
                attempts.display()
            ),
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;

        verify_install(&paths, &executable, true).await?;
        assert_eq!(fs::read_to_string(attempts)?.trim(), "3");
        Ok(())
    }
}
