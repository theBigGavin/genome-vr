#![cfg(unix)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use genome_vr::lifecycle::{
    AppPaths, ConfigInitOptions, DaemonEventReader, DaemonRequest, DaemonStreamEvent, config_init,
    copy_directory, daemon_request,
};
use sha2::{Digest, Sha256};

struct Fixture {
    _directory: tempfile::TempDir,
    paths: AppPaths,
    prefix: PathBuf,
}

impl Fixture {
    fn new() -> anyhow::Result<Self> {
        let directory = tempfile::tempdir()?;
        let paths = AppPaths::with_root(directory.path().join("home"));
        let prefix = directory.path().join("prefix");
        paths.ensure_directories()?;
        fs::create_dir_all(prefix.join("bin"))?;
        for name in ["config.base.toml", "config.advance.toml"] {
            fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR")).join(name),
                paths.root().join("config").join(name),
            )?;
        }
        copy_directory(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("skills"),
            &paths.root().join("skills"),
        )?;
        fs::copy(
            env!("CARGO_BIN_EXE_genome-vr"),
            prefix.join("bin/genome-vr"),
        )?;
        fs::copy(env!("CARGO_BIN_EXE_genomed"), prefix.join("bin/genomed"))?;
        config_init(
            &paths,
            ConfigInitOptions {
                api_key: Some("test-secret".to_owned()),
                base_url: Some("http://127.0.0.1:9/v1".to_owned()),
                model: Some("test-model".to_owned()),
            },
        )?;
        Ok(Self {
            _directory: directory,
            paths,
            prefix,
        })
    }

    fn genome(&self) -> PathBuf {
        self.prefix.join("bin/genome-vr")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.genome());
        command
            .env("GENOME_HOME", self.paths.root())
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        command
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn daemon_health_status_and_stop_work_through_the_real_socket() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut child = ChildGuard(Some(child));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let health = loop {
        if let Ok(response) = daemon_request(&fixture.paths, DaemonRequest::Health).await {
            break response;
        }
        assert!(std::time::Instant::now() < deadline, "服务启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(health.ok);

    let duplicate = fixture
        .command()
        .args(["service", "run"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    assert!(!duplicate.success(), "同一数据目录不应启动第二个服务");
    let foreground = fixture
        .command()
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    assert!(!foreground.success(), "服务运行时不应再打开独立前台宿主");

    let status = fixture.command().args(["service", "status"]).output()?;
    assert!(status.status.success(), "{status:?}");
    let doctor = fixture
        .command()
        .args(["doctor", "--require-service", "--json"])
        .output()?;
    assert!(doctor.status.success(), "{doctor:?}");
    let approvals = daemon_request(&fixture.paths, DaemonRequest::Approvals).await?;
    assert_eq!(approvals.data, serde_json::json!([]));
    let empty = daemon_request(
        &fixture.paths,
        DaemonRequest::Prompt {
            text: String::new(),
        },
    )
    .await?;
    assert!(!empty.ok);
    assert!(empty.message.contains("输入不能为空"));
    let sessions = daemon_request(&fixture.paths, DaemonRequest::Sessions).await?;
    assert!(sessions.message.contains("default"));
    let created = daemon_request(&fixture.paths, DaemonRequest::NewSession).await?;
    assert!(created.ok);
    let new_id = created.data["id"].as_str().unwrap().to_owned();
    assert_ne!(new_id, "default");
    let history = daemon_request(&fixture.paths, DaemonRequest::History).await?;
    assert!(!history.message.is_empty());
    let restored = daemon_request(
        &fixture.paths,
        DaemonRequest::UseSession {
            id: "default".to_owned(),
        },
    )
    .await?;
    assert!(restored.ok);
    let stop = daemon_request(&fixture.paths, DaemonRequest::Stop).await?;
    assert!(stop.ok);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if child.0.as_mut().unwrap().try_wait()?.is_some() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务未优雅退出");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test]
async fn prompt_failure_persists_model_attempts_and_error_kind() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _child = ChildGuard(Some(child));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if daemon_request(&fixture.paths, DaemonRequest::Health)
            .await
            .is_ok()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let response = daemon_request(
        &fixture.paths,
        DaemonRequest::Prompt {
            text: "这次连接失败必须留下请求账本".to_owned(),
        },
    )
    .await?;
    assert!(!response.ok, "不可达测试端点必须真实失败");

    let store =
        genome_vr::work::WorkStore::open(&fixture.paths.agent_dir().join("default/work.db"))?;
    let summary = store.efficiency_summary(&genome_vr::efficiency::EfficiencyFilter::default())?;
    assert_eq!(summary.requests, 1, "失败逻辑请求没有入库");
    assert_eq!(summary.retries, 2, "默认三次 HTTP 尝试没有完整记录");
    assert_eq!(summary.failed_requests, 1);
    Ok(())
}

#[tokio::test]
async fn stream_prompt_emits_model_text_and_finished_events() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 2048];
            let _ = socket.read(&mut request).await.unwrap();
            let body = if index == 0 {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"action\\\":\\\"direct\\\"}\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_owned()
            } else {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_owned()
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let fixture = Fixture::new()?;
    let mut settings = genome_vr::lifecycle::config_wizard::ModelSettings::current(&fixture.paths);
    settings.base_url = format!("http://{address}/v1");
    genome_vr::lifecycle::config_wizard::write_model_settings(&fixture.paths, &settings)?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _child = ChildGuard(Some(child));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if daemon_request(&fixture.paths, DaemonRequest::Health)
            .await
            .is_ok()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let mut reader = DaemonEventReader::connect(
        &fixture.paths,
        DaemonRequest::StreamPrompt {
            text: "hello".to_owned(),
        },
    )
    .await?;
    let mut text = String::new();
    let mut finished = false;
    while let Some(event) = reader.next().await? {
        match event {
            DaemonStreamEvent::Event(genome_vr::model::StreamEvent::Text(delta)) => {
                text.push_str(&delta);
            }
            DaemonStreamEvent::Finished { ok, message, .. } => {
                assert!(ok, "{message}");
                finished = true;
                break;
            }
            _ => {}
        }
    }
    assert!(finished);
    assert_eq!(text, "hello");
    let stop = daemon_request(&fixture.paths, DaemonRequest::Stop).await?;
    assert!(stop.ok);
    Ok(())
}

#[tokio::test]
async fn background_lane_survives_client_disconnect_and_persists_result() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (execution_started, mut execution_notification) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for index in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            if index == 2 {
                let _ = execution_started.send(());
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let content = match index {
                0 => "{\\\"action\\\":\\\"new\\\",\\\"objective\\\":\\\"断开后续跑\\\"}",
                1 => "{\\\"decision\\\":\\\"confirm\\\"}",
                _ => "background done",
            };
            let body = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let fixture = Fixture::new()?;
    let advance = fs::read_to_string(fixture.paths.advance_config())?
        .replace("vertical_slicing = true", "vertical_slicing = false");
    fs::write(fixture.paths.advance_config(), advance)?;
    let mut settings = genome_vr::lifecycle::config_wizard::ModelSettings::current(&fixture.paths);
    settings.base_url = format!("http://{address}/v1");
    genome_vr::lifecycle::config_wizard::write_model_settings(&fixture.paths, &settings)?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?;
    let _child = ChildGuard(Some(child));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if daemon_request(&fixture.paths, DaemonRequest::Health)
            .await
            .is_ok()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let proposal = daemon_request(
        &fixture.paths,
        DaemonRequest::Prompt {
            text: "实现后台断连续跑测试".to_owned(),
        },
    )
    .await?;
    assert!(proposal.ok, "{}", proposal.message);
    let confirmation = DaemonEventReader::connect(
        &fixture.paths,
        DaemonRequest::StreamPrompt {
            text: "确认".to_owned(),
        },
    )
    .await?;
    drop(confirmation);

    tokio::time::timeout(Duration::from_secs(10), execution_notification.recv())
        .await
        .expect("客户端断开后后台 Lane 未请求模型")
        .expect("后台模型请求通道提前关闭");
    let switched = daemon_request(&fixture.paths, DaemonRequest::NewSession).await?;
    assert!(switched.ok, "{}", switched.message);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let session_path = fixture.paths.sessions_dir().join("default.jsonl");
    loop {
        let work =
            genome_vr::work::WorkStore::open(&fixture.paths.agent_dir().join("default/work.db"))?;
        let persisted = fs::read_to_string(&session_path)?.contains("background done");
        // 两次前台 Prompt 与一次后台执行各自持久化报告。
        if work.execution_report_count()? == 3 && persisted {
            assert_eq!(work.list_lanes()?.len(), 1);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "后台结果未持久化：lanes={} reports={} session={}",
            work.list_lanes()?.len(),
            work.execution_report_count()?,
            fs::read_to_string(&session_path)?
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[tokio::test]
async fn background_failure_is_reported_and_persisted() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (execution_started, mut execution_notification) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for index in 0..6 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let response = if index < 3 {
                let content = match index {
                    0 => "{\\\"action\\\":\\\"new\\\",\\\"objective\\\":\\\"失败通知测试\\\"}",
                    1 => {
                        "{\\\"slices\\\":[{\\\"id\\\":\\\"slice-1\\\",\\\"title\\\":\\\"失败切片\\\",\\\"value\\\":\\\"验证失败通知\\\",\\\"execution_input\\\":\\\"执行失败切片\\\",\\\"acceptance_criteria\\\":[\\\"返回失败\\\"],\\\"dependencies\\\":[]}]}"
                    }
                    _ => "{\\\"decision\\\":\\\"confirm\\\"}",
                };
                let body = format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                if index == 3 {
                    let _ = execution_started.send(());
                }
                let body = "forced model failure";
                format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let fixture = Fixture::new()?;
    let mut settings = genome_vr::lifecycle::config_wizard::ModelSettings::current(&fixture.paths);
    settings.base_url = format!("http://{address}/v1");
    genome_vr::lifecycle::config_wizard::write_model_settings(&fixture.paths, &settings)?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _child = ChildGuard(Some(child));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if daemon_request(&fixture.paths, DaemonRequest::Health)
            .await
            .is_ok()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let proposal = daemon_request(
        &fixture.paths,
        DaemonRequest::Prompt {
            text: "触发后台失败通知".to_owned(),
        },
    )
    .await?;
    assert!(proposal.ok, "{}", proposal.message);
    let confirmation = DaemonEventReader::connect(
        &fixture.paths,
        DaemonRequest::StreamPrompt {
            text: "确认".to_owned(),
        },
    )
    .await?;
    drop(confirmation);

    tokio::time::timeout(Duration::from_secs(10), execution_notification.recv())
        .await
        .expect("客户端断开后后台任务未启动")
        .expect("后台模型请求通道提前关闭");
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let session_path = fixture.paths.sessions_dir().join("default.jsonl");
    loop {
        let work =
            genome_vr::work::WorkStore::open(&fixture.paths.agent_dir().join("default/work.db"))?;
        let persisted = fs::read_to_string(&session_path)?.contains("后台任务失败");
        // 两次前台 Prompt 与一次后台执行各自持久化报告。
        if work.execution_report_count()? == 3 && persisted {
            assert_eq!(work.list_lanes()?.len(), 1);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "后台失败未持久化：reports={} session={}",
            work.execution_report_count()?,
            fs::read_to_string(&session_path)?
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[test]
fn update_rollback_and_failed_update_recovery_preserve_user_data() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let mut local = fs::read_to_string(fixture.paths.local_config())?;
    local.push_str(
        "\n[gateway]\nenabled = true\nbind = \"127.0.0.1:18080\"\nauth_token = \"offline-update-token\"\n",
    );
    fs::write(fixture.paths.local_config(), local)?;
    let archive = release_package(&fixture, "v0.2.0", "good-marker", false)?;
    let checksums = archive.with_extension("sha256");
    let status = fixture
        .command()
        .args(["update", "--archive"])
        .arg(&archive)
        .arg("--checksums")
        .arg(&checksums)
        .status()?;
    assert!(status.success());
    assert!(fs::read_to_string(fixture.paths.base_config())?.contains("good-marker"));
    assert!(fs::read_to_string(fixture.paths.local_config())?.contains("test-secret"));

    let status = fixture.command().args(["update", "--rollback"]).status()?;
    assert!(status.success());
    assert!(!fs::read_to_string(fixture.paths.base_config())?.contains("good-marker"));

    let broken = release_package(&fixture, "v0.3.0", "broken-marker", true)?;
    let broken_checksums = broken.with_extension("sha256");
    let status = fixture
        .command()
        .args(["update", "--archive"])
        .arg(&broken)
        .arg("--checksums")
        .arg(&broken_checksums)
        .status()?;
    assert!(!status.success(), "损坏更新包不应通过验收");
    assert!(!fs::read_to_string(fixture.paths.base_config())?.contains("broken-marker"));
    assert!(fs::read_to_string(fixture.paths.local_config())?.contains("test-secret"));
    let doctor = fixture
        .command()
        .args(["doctor", "--json", "--offline"])
        .output()?;
    assert!(doctor.status.success(), "{doctor:?}");
    Ok(())
}

fn release_package(
    fixture: &Fixture,
    version: &str,
    marker: &str,
    broken_binary: bool,
) -> anyhow::Result<PathBuf> {
    let package = fixture.paths.root().join("updates").join(version);
    fs::create_dir_all(package.join("bin"))?;
    fs::create_dir_all(package.join("config"))?;
    fs::copy(fixture.genome(), package.join("bin/genome-vr"))?;
    fs::copy(
        fixture.prefix.join("bin/genomed"),
        package.join("bin/genomed"),
    )?;
    for name in ["config.base.toml", "config.advance.toml"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(name),
            package.join("config").join(name),
        )?;
    }
    fs::OpenOptions::new()
        .append(true)
        .open(package.join("config/config.base.toml"))?
        .write_all(format!("\n# {marker}\n").as_bytes())?;
    copy_directory(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("skills"),
        &package.join("skills"),
    )?;
    if broken_binary {
        fs::write(package.join("bin/genome-vr"), "#!/bin/sh\nexit 1\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                package.join("bin/genome-vr"),
                fs::Permissions::from_mode(0o755),
            )?;
        }
    }
    let archive = fixture
        .paths
        .root()
        .join("updates")
        .join(format!("genome-{version}.tar.gz"));
    let status = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&package)
        .arg(".")
        .status()?;
    assert!(status.success());
    let hash = format!("{:x}", Sha256::digest(fs::read(&archive)?));
    let name = archive.file_name().unwrap().to_string_lossy();
    fs::write(
        archive.with_extension("sha256"),
        format!("{hash}  {name}\n"),
    )?;
    Ok(archive)
}

#[cfg(target_os = "macos")]
#[test]
fn launchd_registration_and_uninstall_use_isolated_plist_and_command() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new()?;
    let launchd = fixture.paths.root().join("launchagents");
    let fake = fixture.paths.root().join("fake-launchctl");
    let log = fixture.paths.root().join("launchctl.log");
    let registered = fixture.paths.root().join("launchd-registered");
    fs::write(
        &fake,
        "#!/bin/sh\necho \"$@\" >> \"$GENOME_FAKE_LAUNCHCTL_LOG\"\nif [ \"$1\" = print ] && [ ! -f \"$GENOME_FAKE_LAUNCHCTL_REGISTERED\" ]; then\n  exit 1\nfi\nif [ \"$1\" = bootstrap ]; then\n  touch \"$GENOME_FAKE_LAUNCHCTL_REGISTERED\"\nfi\nexit 0\n",
    )?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))?;
    let mut command = fixture.command();
    let status = command
        .args(["service", "install"])
        .env("GENOME_LAUNCHD_DIR", &launchd)
        .env("GENOME_LAUNCHCTL", &fake)
        .env("GENOME_FAKE_LAUNCHCTL_LOG", &log)
        .env("GENOME_FAKE_LAUNCHCTL_REGISTERED", &registered)
        .env("GENOME_UID", "501")
        .status()?;
    assert!(status.success());
    let plist = launchd.join("ai.genome.daemon.plist");
    let content = fs::read_to_string(&plist)?;
    assert!(content.contains("ai.genome.daemon"));
    assert!(content.contains("service</string><string>run"));

    let status = fixture
        .command()
        .args(["service", "install"])
        .env("GENOME_LAUNCHD_DIR", &launchd)
        .env("GENOME_LAUNCHCTL", &fake)
        .env("GENOME_FAKE_LAUNCHCTL_LOG", &log)
        .env("GENOME_FAKE_LAUNCHCTL_REGISTERED", &registered)
        .env("GENOME_UID", "501")
        .status()?;
    assert!(status.success(), "重复安装应重启而不是再次 bootstrap");

    let status = fixture
        .command()
        .args(["service", "uninstall"])
        .env("GENOME_LAUNCHD_DIR", &launchd)
        .env("GENOME_LAUNCHCTL", &fake)
        .env("GENOME_FAKE_LAUNCHCTL_LOG", &log)
        .env("GENOME_FAKE_LAUNCHCTL_REGISTERED", &registered)
        .env("GENOME_UID", "501")
        .status()?;
    assert!(status.success());
    assert!(!plist.exists());
    let log = fs::read_to_string(log)?;
    assert!(log.contains("bootstrap"));
    assert!(log.contains("kickstart"));
    Ok(())
}

#[tokio::test]
async fn loopback_read_gateway_enforces_auth_version_pagination_and_rate_limits()
-> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let address = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut local = fs::read_to_string(fixture.paths.local_config())?;
    local.push_str(&format!(
        "\n[gateway]\nenabled = true\nbind = \"{address}\"\nauth_token = \"integration-gateway-token\"\nrequest_timeout_ms = 5000\nrequests_per_second = 1000\nburst = 1000\nmax_page_size = 2\n"
    ));
    fs::write(fixture.paths.local_config(), local)?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut child = ChildGuard(Some(child));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if daemon_request(&fixture.paths, DaemonRequest::Health)
            .await
            .is_ok()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let client = reqwest::Client::builder().no_proxy().build()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let version = loop {
        if let Ok(response) = client
            .get(format!("http://{address}/v1/version"))
            .send()
            .await
            && response.status() == reqwest::StatusCode::OK
        {
            break response.json::<serde_json::Value>().await?;
        }
        assert!(std::time::Instant::now() < deadline, "网关启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(version["protocol"], 1);
    assert_eq!(version["read_only"], true);
    assert_eq!(version["version"], env!("CARGO_PKG_VERSION"));

    let (status, _) = gateway_get(&client, address, "/v1/status", None, None).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    let (status, _) = gateway_get(
        &client,
        address,
        "/v1/status",
        Some("integration-gateway-token"),
        Some("2"),
    )
    .await?;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
    let (status, body) = gateway_get(
        &client,
        address,
        "/v1/status",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["pending_approval_count"], 0);
    assert!(body.get("pending_approvals").is_none());
    for path in [
        "/v1/lanes?limit=3",
        "/v1/lanes?cursor=invalid",
        "/v1/sessions/not-found/events",
    ] {
        let (status, _) = gateway_get(
            &client,
            address,
            path,
            Some("integration-gateway-token"),
            Some("1"),
        )
        .await?;
        assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "路径：{path}");
    }

    let mut session_ids = vec!["default".to_owned()];
    for _ in 0..2 {
        let created = daemon_request(&fixture.paths, DaemonRequest::NewSession).await?;
        session_ids.push(created.data["id"].as_str().unwrap().to_owned());
    }
    daemon_request(
        &fixture.paths,
        DaemonRequest::UseSession {
            id: "default".to_owned(),
        },
    )
    .await?;
    let session_path = fixture.paths.sessions_dir().join("default.jsonl");
    let mut session = genome_vr::session::Session::load_or_create(&session_path, "ignored")?;
    let checkpoint = session.messages().len();
    session.messages_mut().extend([
        genome_vr::model::Message::text("user", "第一条事件"),
        genome_vr::model::Message::text("assistant", "第二条事件"),
    ]);
    session.commit(checkpoint)?;

    let (_, first_sessions) = gateway_get(
        &client,
        address,
        "/v1/sessions?limit=2",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(first_sessions["items"].as_array().unwrap().len(), 2);
    assert_eq!(first_sessions["has_more"], true);
    let cursor = first_sessions["next_cursor"].as_str().unwrap();
    let (_, remaining_sessions) = gateway_get(
        &client,
        address,
        &format!("/v1/sessions?limit=2&cursor={cursor}"),
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    let mut actual_sessions = first_sessions["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    actual_sessions.extend(
        remaining_sessions["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned()),
    );
    session_ids.sort();
    actual_sessions.sort();
    assert_eq!(actual_sessions, session_ids);
    assert_eq!(remaining_sessions["has_more"], false);

    let (_, first_events) = gateway_get(
        &client,
        address,
        "/v1/sessions/default/events?limit=2",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(first_events["items"][0]["seq"], 0);
    assert_eq!(first_events["items"][1]["seq"], 1);
    assert_eq!(first_events["has_more"], true);
    let after = first_events["next_cursor"].as_u64().unwrap();
    let (_, second_events) = gateway_get(
        &client,
        address,
        &format!("/v1/sessions/default/events?limit=2&after={after}"),
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(second_events["items"].as_array().unwrap().len(), 1);
    assert_eq!(second_events["items"][0]["seq"], 2);
    assert_eq!(second_events["has_more"], false);

    let store =
        genome_vr::work::WorkStore::open(&fixture.paths.agent_dir().join("default/work.db"))?;
    let mut lane_ids = Vec::new();
    let mut work_item_id = None;
    for index in 0..3 {
        let lane = store.create_lane(&format!("网关测试 Lane {index}"))?;
        let item = store.create_work_item(
            &lane.id,
            "vertical_slice",
            serde_json::json!({"index": index}),
        )?;
        store.add_evidence(
            &item.id,
            "tool_result",
            "lane://test/0",
            "sha256:0",
            "第一条证据",
        )?;
        store.add_evidence(
            &item.id,
            "test_success",
            "test://cargo",
            "sha256:1",
            "第二条证据",
        )?;
        if index == 0 {
            work_item_id = Some(item.id);
        }
        lane_ids.push(lane.id);
    }
    let work_item_id = work_item_id.unwrap();
    // 强制纳秒时间戳相同，经过真实 HTTP 游标往返后仍不得重复或遗漏。
    rusqlite::Connection::open(fixture.paths.agent_dir().join("default/work.db"))?.execute(
        "UPDATE evidence SET created_at = ?1 WHERE work_item_id = ?2",
        rusqlite::params!["2026-12-15T10:34:10.123456789+00:00", work_item_id],
    )?;

    let (_, first_lanes) = gateway_get(
        &client,
        address,
        "/v1/lanes?limit=2",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(first_lanes["items"].as_array().unwrap().len(), 2);
    assert_eq!(first_lanes["has_more"], true);
    let cursor = first_lanes["next_cursor"].as_str().unwrap();
    let (_, second_lanes) = gateway_get(
        &client,
        address,
        &format!("/v1/lanes?limit=2&cursor={cursor}"),
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    let mut actual_lanes = first_lanes["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second_lanes["items"].as_array().unwrap())
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    lane_ids.sort();
    actual_lanes.sort();
    assert_eq!(actual_lanes, lane_ids);
    assert_eq!(second_lanes["has_more"], false);

    let (_, items) = gateway_get(
        &client,
        address,
        &format!("/v1/lanes/{}/work-items?limit=2", actual_lanes[0]),
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(items["items"].as_array().unwrap().len(), 1);
    assert_eq!(items["items"][0]["status"], "pending");
    let (_, evidence) = gateway_get(
        &client,
        address,
        &format!("/v1/work-items/{work_item_id}/evidence?limit=1"),
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(evidence["items"].as_array().unwrap().len(), 1);
    assert_eq!(evidence["has_more"], true);
    let first_evidence_id = evidence["items"][0]["id"].as_str().unwrap();
    let cursor = evidence["next_cursor"].as_str().unwrap();
    let (_, remaining_evidence) = gateway_get(
        &client,
        address,
        &format!("/v1/work-items/{work_item_id}/evidence?limit=1&cursor={cursor}"),
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_ne!(remaining_evidence["items"][0]["id"], first_evidence_id);
    let mut evidence_kinds = vec![
        evidence["items"][0]["kind"].as_str().unwrap(),
        remaining_evidence["items"][0]["kind"].as_str().unwrap(),
    ];
    evidence_kinds.sort_unstable();
    assert_eq!(evidence_kinds, ["test_success", "tool_result"]);
    assert_eq!(remaining_evidence["has_more"], false);
    assert!(remaining_evidence["items"][0].get("payload_json").is_none());

    let (_, logs) = gateway_get(
        &client,
        address,
        "/v1/logs/summary",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(logs["includes_content"], false);
    assert!(logs["total_files"].as_u64().unwrap() >= 1);

    let write = client
        .post(format!("http://{address}/v1/status"))
        .header("authorization", "Bearer integration-gateway-token")
        .header("x-genome-protocol", "1")
        .send()
        .await?;
    assert_eq!(write.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(store.list_lanes()?.len(), 3);
    let doctor = fixture
        .command()
        .args(["doctor", "--require-service", "--json"])
        .output()?;
    assert!(doctor.status.success(), "{doctor:?}");
    let doctor: serde_json::Value = serde_json::from_slice(&doctor.stdout)?;
    assert!(
        doctor["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| { check["name"] == "gateway" && check["status"] == "pass" })
    );

    let stop = daemon_request(&fixture.paths, DaemonRequest::Stop).await?;
    assert!(stop.ok);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if child.0.as_mut().unwrap().try_wait()?.is_some() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "服务未优雅退出");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test]
async fn loopback_gateway_rate_limits_authenticated_requests() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let address = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut local = fs::read_to_string(fixture.paths.local_config())?;
    local.push_str(&format!(
        "\n[gateway]\nenabled = true\nbind = \"{address}\"\nauth_token = \"integration-gateway-token\"\nrequests_per_second = 1\nburst = 1\n"
    ));
    fs::write(fixture.paths.local_config(), local)?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _child = ChildGuard(Some(child));
    let client = reqwest::Client::builder().no_proxy().build()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client
            .get(format!("http://{address}/v1/version"))
            .send()
            .await
            && response.status() == reqwest::StatusCode::OK
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "网关启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (first, _) = gateway_get(
        &client,
        address,
        "/v1/status",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(first, reqwest::StatusCode::OK);
    let (second, body) = gateway_get(
        &client,
        address,
        "/v1/status",
        Some("integration-gateway-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(second, reqwest::StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "rate_limited");
    let stop = daemon_request(&fixture.paths, DaemonRequest::Stop).await?;
    assert!(stop.ok);
    Ok(())
}

#[tokio::test]
async fn command_submission_is_disabled_by_default() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let mut config = fixture.paths.load_config()?.gateway;
    config.enabled = true;
    config.bind = "127.0.0.1:0".to_owned();
    config.auth_token = Some("disabled-command-token".to_owned());
    let (address, server) =
        genome_vr::lifecycle::access::listen(fixture.paths.clone(), config).await?;
    let task = tokio::spawn(server);
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("http://{address}/v1/commands"))
        .header("authorization", "Bearer disabled-command-token")
        .header("x-genome-protocol", "1")
        .json(&serde_json::json!({"command_id": "disabled-command", "objective": "不应提交"}))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        response.json::<serde_json::Value>().await?["error"]["code"],
        "commands_disabled"
    );
    task.abort();
    Ok(())
}

#[tokio::test]
async fn remote_approval_is_disabled_by_default() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let mut config = fixture.paths.load_config()?.gateway;
    config.enabled = true;
    config.bind = "127.0.0.1:0".to_owned();
    config.auth_token = Some("disabled-approval-token".to_owned());
    let (address, server) =
        genome_vr::lifecycle::access::listen(fixture.paths.clone(), config).await?;
    let task = tokio::spawn(server);
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .get(format!("http://{address}/v1/approvals"))
        .header("authorization", "Bearer disabled-approval-token")
        .header("x-genome-protocol", "1")
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        response.json::<serde_json::Value>().await?["error"]["code"],
        "approvals_disabled"
    );
    task.abort();
    Ok(())
}

#[tokio::test]
async fn artifact_download_is_disabled_by_default() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let mut config = fixture.paths.load_config()?.gateway;
    config.enabled = true;
    config.bind = "127.0.0.1:0".to_owned();
    config.auth_token = Some("disabled-artifact-token".to_owned());
    let (address, server) =
        genome_vr::lifecycle::access::listen(fixture.paths.clone(), config).await?;
    let task = tokio::spawn(server);
    let client = reqwest::Client::builder().no_proxy().build()?;
    let version: serde_json::Value = client
        .get(format!("http://{address}/v1/version"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(version["artifact_download"], false);
    assert!(
        !version["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item == "artifact_download")
    );
    let response = client
        .get(format!("http://{address}/v1/artifacts/unknown"))
        .header("authorization", "Bearer disabled-artifact-token")
        .header("x-genome-protocol", "1")
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        response.json::<serde_json::Value>().await?["error"]["code"],
        "artifacts_disabled"
    );
    task.abort();
    Ok(())
}

#[tokio::test]
async fn command_submission_is_idempotent_and_returns_the_original_proposal() -> anyhow::Result<()>
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let model_address = listener.local_addr()?;
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        let _ = socket.read(&mut request).await.unwrap();
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"action\\\":\\\"new\\\",\\\"objective\\\":\\\"远程幂等验收\\\"}\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });

    let fixture = Fixture::new()?;
    let advance = fs::read_to_string(fixture.paths.advance_config())?
        .replace("vertical_slicing = true", "vertical_slicing = false");
    fs::write(fixture.paths.advance_config(), advance)?;
    let gateway_address = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut local = fs::read_to_string(fixture.paths.local_config())?;
    local.push_str(&format!(
        "\n[gateway]\nenabled = true\nbind = \"{gateway_address}\"\nauth_token = \"command-integration-token\"\ncommand_submission = true\ncommand_timeout_ms = 10000\n"
    ));
    fs::write(fixture.paths.local_config(), local)?;
    let mut settings = genome_vr::lifecycle::config_wizard::ModelSettings::current(&fixture.paths);
    settings.base_url = format!("http://{model_address}/v1");
    genome_vr::lifecycle::config_wizard::write_model_settings(&fixture.paths, &settings)?;
    let child = Command::new(fixture.prefix.join("bin/genomed"))
        .env("GENOME_HOME", fixture.paths.root())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _child = ChildGuard(Some(child));
    let client = reqwest::Client::builder().no_proxy().build()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client
            .get(format!("http://{gateway_address}/v1/version"))
            .send()
            .await
            && response.status() == reqwest::StatusCode::OK
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "网关启动超时");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let payload = serde_json::json!({
        "command_id": "remote-command-idempotent-1",
        "objective": "创建远程幂等验收任务"
    });
    let first = gateway_post(&client, gateway_address, &payload).await?;
    assert_eq!(first.0, reqwest::StatusCode::OK, "{}", first.1);
    assert_eq!(
        first.1["status"], "waiting_confirmation",
        "{}",
        first.1["message"]
    );
    assert!(first.1["proposal_id"].as_str().is_some());

    let duplicate = gateway_post(&client, gateway_address, &payload).await?;
    assert_eq!(duplicate.0, reqwest::StatusCode::OK, "{}", duplicate.1);
    assert_eq!(duplicate.1["proposal_id"], first.1["proposal_id"]);
    assert_eq!(duplicate.1["status"], "waiting_confirmation");

    let other_lane = gateway_post(
        &client,
        gateway_address,
        &serde_json::json!({
            "command_id": "remote-command-idempotent-1",
            "objective": "创建远程幂等验收任务",
            "lane_id": "another-lane"
        }),
    )
    .await?;
    assert_eq!(other_lane.0, reqwest::StatusCode::CONFLICT);
    assert_eq!(other_lane.1["error"]["code"], "command_conflict");

    let conflict = gateway_post(
        &client,
        gateway_address,
        &serde_json::json!({
            "command_id": "remote-command-idempotent-1",
            "objective": "不能复用 ID 的其他目标"
        }),
    )
    .await?;
    assert_eq!(conflict.0, reqwest::StatusCode::CONFLICT);
    assert_eq!(conflict.1["error"]["code"], "command_conflict");

    let (_, stored) = gateway_get(
        &client,
        gateway_address,
        "/v1/commands/remote-command-idempotent-1",
        Some("command-integration-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(stored["proposal_id"], first.1["proposal_id"]);
    let (_, missing) = gateway_get(
        &client,
        gateway_address,
        "/v1/commands/missing-command",
        Some("command-integration-token"),
        Some("1"),
    )
    .await?;
    assert_eq!(missing["error"]["code"], "command_not_found");

    let stop = daemon_request(&fixture.paths, DaemonRequest::Stop).await?;
    assert!(stop.ok);
    Ok(())
}

async fn gateway_post(
    client: &reqwest::Client,
    address: std::net::SocketAddr,
    payload: &serde_json::Value,
) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let response = client
        .post(format!("http://{address}/v1/commands"))
        .header("authorization", "Bearer command-integration-token")
        .header("x-genome-protocol", "1")
        .json(payload)
        .send()
        .await?;
    let status = response.status();
    let body = response.json().await?;
    Ok((status, body))
}

async fn gateway_get(
    client: &reqwest::Client,
    address: std::net::SocketAddr,
    path: &str,
    token: Option<&str>,
    protocol: Option<&str>,
) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let mut request = client.get(format!("http://{address}{path}"));
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(protocol) = protocol {
        request = request.header("x-genome-protocol", protocol);
    }
    let response = request.send().await?;
    let status = response.status();
    let body = response.json().await?;
    Ok((status, body))
}

use std::io::Write;
