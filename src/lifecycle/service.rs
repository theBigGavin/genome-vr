use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail};

use crate::lifecycle::{AppPaths, DaemonRequest, SERVICE_LABEL, daemon_request};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Install,
    Start,
    Stop,
    Restart,
    Status,
    Logs,
    Uninstall,
}

pub async fn run(paths: &AppPaths, action: ServiceAction) -> anyhow::Result<()> {
    match action {
        ServiceAction::Install => install(paths).await,
        ServiceAction::Start => start(paths).await,
        ServiceAction::Stop => stop(paths).await,
        ServiceAction::Restart => {
            stop(paths).await?;
            start(paths).await
        }
        ServiceAction::Status => status(paths).await,
        ServiceAction::Logs => logs(paths),
        ServiceAction::Uninstall => uninstall(paths).await,
    }
}

fn plist_path() -> anyhow::Result<PathBuf> {
    if let Some(directory) = env::var_os("GENOME_LAUNCHD_DIR") {
        return Ok(PathBuf::from(directory).join(format!("{SERVICE_LABEL}.plist")));
    }
    let home = env::var_os("HOME").context("无法确定 HOME，不能注册 launchd 服务")?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{SERVICE_LABEL}.plist")))
}

async fn install(paths: &AppPaths) -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("service install 当前仅支持 macOS launchd；Linux 请使用服务容器或自行配置进程管理器");
    }
    paths.ensure_directories()?;
    let executable = env::current_exe().context("无法定位 genome-vr 可执行文件")?;
    let project_root = env::current_dir().context("无法获取服务项目目录")?;
    let plist = plist_path()?;
    if let Some(parent) = plist.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{SERVICE_LABEL}</string>
  <key>ProgramArguments</key><array>
    <string>{}</string><string>service</string><string>run</string>
  </array>
  <key>WorkingDirectory</key><string>{}</string>
  <key>EnvironmentVariables</key><dict>
    <key>GENOME_HOME</key><string>{}</string>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardOutPath</key><string>{}</string>
  <key>StandardErrorPath</key><string>{}</string>
</dict></plist>
"#,
        xml(&executable.display().to_string()),
        xml(&project_root.display().to_string()),
        xml(&paths.root().display().to_string()),
        xml(&paths
            .log_dir()
            .join("genomed.stdout.log")
            .display()
            .to_string()),
        xml(&paths
            .log_dir()
            .join("genomed.stderr.log")
            .display()
            .to_string()),
    );
    fs::write(&plist, content).with_context(|| format!("无法写入 {}", plist.display()))?;
    let validation = Command::new("plutil")
        .arg("-lint")
        .arg(&plist)
        .output()
        .context("无法使用 plutil 校验服务配置")?;
    if !validation.status.success() {
        bail!(
            "服务 plist 格式错误：{}{}",
            String::from_utf8_lossy(&validation.stdout),
            String::from_utf8_lossy(&validation.stderr)
        );
    }
    if launchctl_print().is_ok() {
        launchctl(&[
            "kickstart",
            "-k",
            &format!("gui/{}/{}", uid()?, SERVICE_LABEL),
        ])?;
        println!("Genome 服务已注册，已使用新配置重启：{}", plist.display());
    } else {
        bootstrap(&plist)?;
        println!("已注册并启动 Genome 服务：{}", plist.display());
    }
    Ok(())
}

async fn start(paths: &AppPaths) -> anyhow::Result<()> {
    let plist = plist_path()?;
    if !plist.is_file() {
        bail!("服务尚未安装，请先执行 genome-vr service install");
    }
    if let Err(error) = bootstrap(&plist) {
        launchctl(&[
            "kickstart",
            "-k",
            &format!("gui/{}/{}", uid()?, SERVICE_LABEL),
        ])?;
        if launchctl_print().is_err() {
            return Err(error);
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match status(paths).await {
            Ok(()) => return Ok(()),
            Err(error) if std::time::Instant::now() >= deadline => {
                return Err(error).context("服务启动后 30 秒内未就绪");
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
        }
    }
}

async fn stop(paths: &AppPaths) -> anyhow::Result<()> {
    if daemon_request(paths, DaemonRequest::Stop).await.is_ok() {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    let plist = plist_path()?;
    if plist.is_file() && launchctl_print().is_ok() {
        launchctl(&["bootout", &format!("gui/{}/{}", uid()?, SERVICE_LABEL)])?;
    }
    println!("Genome 服务已停止");
    Ok(())
}

async fn status(paths: &AppPaths) -> anyhow::Result<()> {
    match daemon_request(paths, DaemonRequest::Status).await {
        Ok(response) => {
            println!("{}", response.message);
            if !response.data.is_null() {
                println!("{}", serde_json::to_string_pretty(&response.data)?);
            }
            Ok(())
        }
        Err(error) => {
            let detail = launchctl_print()
                .map(|output| output.lines().take(20).collect::<Vec<_>>().join("\n"))
                .unwrap_or_else(|_| "launchd 中也没有运行记录".to_owned());
            bail!("Genome 服务不可用：{error:#}\n{detail}")
        }
    }
}

fn logs(paths: &AppPaths) -> anyhow::Result<()> {
    let path = paths.log_dir().join("genomed.stderr.log");
    let text = fs::read_to_string(&path)
        .with_context(|| format!("无法读取服务日志：{}", path.display()))?;
    let lines = text.lines().collect::<Vec<_>>();
    let start = lines.len().saturating_sub(100);
    println!("{}", lines[start..].join("\n"));
    Ok(())
}

async fn uninstall(paths: &AppPaths) -> anyhow::Result<()> {
    stop(paths).await?;
    let plist = plist_path()?;
    if plist.exists() {
        fs::remove_file(&plist)?;
    }
    println!("已移除服务注册；配置、Session 和工作数据均保留");
    Ok(())
}

fn bootstrap(plist: &Path) -> anyhow::Result<()> {
    launchctl(&[
        "bootstrap",
        &format!("gui/{}", uid()?),
        &plist.display().to_string(),
    ])
}

fn launchctl(arguments: &[&str]) -> anyhow::Result<()> {
    let output =
        Command::new(env::var_os("GENOME_LAUNCHCTL").unwrap_or_else(|| "launchctl".into()))
            .args(arguments)
            .output()
            .context("无法执行 launchctl")?;
    if output.status.success() {
        Ok(())
    } else {
        bail!(
            "launchctl {} 失败：{}{}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }
}

fn launchctl_print() -> anyhow::Result<String> {
    let output =
        Command::new(env::var_os("GENOME_LAUNCHCTL").unwrap_or_else(|| "launchctl".into()))
            .args(["print", &format!("gui/{}/{}", uid()?, SERVICE_LABEL)])
            .output()
            .context("无法查询 launchd 服务")?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        bail!("服务未注册或未运行")
    }
}

fn uid() -> anyhow::Result<String> {
    if let Some(uid) = env::var_os("GENOME_UID") {
        return Ok(uid.to_string_lossy().into_owned());
    }
    let output = Command::new("id")
        .arg("-u")
        .output()
        .context("无法获取用户 ID")?;
    if !output.status.success() {
        bail!("id -u 执行失败");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
