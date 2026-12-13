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
    let doctor = fixture.command().args(["doctor", "--json"]).output()?;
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

use std::io::Write;
