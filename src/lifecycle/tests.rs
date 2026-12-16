use super::*;

fn installed_fixture() -> anyhow::Result<(tempfile::TempDir, AppPaths)> {
    let directory = tempfile::tempdir()?;
    let paths = AppPaths::with_root(directory.path().join("genome"));
    paths.ensure_directories()?;
    for name in ["config.base.toml", "config.advance.toml"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(name),
            paths.root().join("config").join(name),
        )?;
    }
    Ok((directory, paths))
}

#[test]
fn installed_layout_keeps_managed_config_and_user_data_separate() -> anyhow::Result<()> {
    let (_directory, paths) = installed_fixture()?;
    assert_eq!(
        paths.base_config(),
        paths.root().join("config/config.base.toml")
    );
    assert_eq!(
        paths.local_config(),
        paths.root().join("config/config.extends.toml")
    );
    assert_eq!(paths.socket_path(), paths.root().join("run/genomed.sock"));
    assert!(!paths.is_development());
    Ok(())
}

#[test]
fn legacy_local_config_is_migrated_into_the_config_directory() -> anyhow::Result<()> {
    let (_directory, paths) = installed_fixture()?;
    fs::write(
        paths.legacy_local_config(),
        "[model]\napi_key = \"legacy-secret\"\n",
    )?;
    let config = paths.load_config()?;
    assert_eq!(config.api_key, "legacy-secret");
    assert!(paths.local_config().is_file());
    assert!(!paths.legacy_local_config().exists());
    assert_eq!(paths.config_layers().len(), 3);
    assert_eq!(
        paths.config_layers().last().unwrap(),
        &paths.root().join("config/config.extends.toml")
    );
    Ok(())
}

#[tokio::test]
async fn config_init_and_doctor_validate_a_real_installation() -> anyhow::Result<()> {
    let (_directory, paths) = installed_fixture()?;
    let local = config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("test-secret".to_owned()),
            base_url: Some("https://example.invalid/v1".to_owned()),
            model: Some("test-model".to_owned()),
        },
    )?;
    assert!(local.is_file());
    let report = doctor::run(&paths, doctor::DoctorOptions::default()).await?;
    assert!(report.healthy, "{report:?}");
    let service = report
        .checks
        .iter()
        .find(|check| check.name == "service")
        .unwrap();
    assert_eq!(service.status, doctor::CheckStatus::Warn);
    let config = paths.load_config()?;
    assert_eq!(config.model, "test-model");
    assert_eq!(config.api_key, "test-secret");
    Ok(())
}

#[tokio::test]
async fn offline_doctor_skips_gateway_network_probe_but_checks_local_state() -> anyhow::Result<()> {
    let (_directory, paths) = installed_fixture()?;
    config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("test-secret".to_owned()),
            base_url: Some("https://example.invalid/v1".to_owned()),
            model: Some("test-model".to_owned()),
        },
    )?;
    let mut local = fs::read_to_string(paths.local_config())?;
    local.push_str(
        "\n[gateway]\nenabled = true\nbind = \"127.0.0.1:18080\"\nauth_token = \"offline-doctor-token\"\n",
    );
    fs::write(paths.local_config(), local)?;
    let report = doctor::run(
        &paths,
        doctor::DoctorOptions {
            offline: true,
            ..Default::default()
        },
    )
    .await?;
    assert!(report.healthy, "{report:?}");
    let gateway = report
        .checks
        .iter()
        .find(|check| check.name == "gateway")
        .unwrap();
    assert_eq!(gateway.status, doctor::CheckStatus::Warn);
    assert!(gateway.message.contains("离线模式"));
    Ok(())
}

#[test]
fn service_version_mismatch_requires_a_restart() {
    let outdated = DaemonResponse {
        ok: true,
        message: "Genome 服务健康 · v0.0.1".to_owned(),
        data: serde_json::json!({"version": "0.0.1"}),
    };
    let issue = doctor::service_version_issue(&outdated).unwrap();
    assert!(issue.contains("服务进程版本与当前二进制不一致"));
    assert!(issue.contains("service restart"));
    let current = DaemonResponse {
        ok: true,
        message: "Genome 服务健康".to_owned(),
        data: serde_json::json!({"version": env!("CARGO_PKG_VERSION")}),
    };
    assert!(doctor::service_version_issue(&current).is_none());
}

#[tokio::test]
async fn model_doctor_includes_http_details_and_redacts_the_key() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        let body = r#"{"message":"invalid api key","echo":"test-secret"}"#;
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let (_directory, paths) = installed_fixture()?;
    config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("test-secret".to_owned()),
            base_url: Some(format!("http://{address}/v1")),
            model: Some("test-model".to_owned()),
        },
    )?;
    let report = doctor::run(
        &paths,
        doctor::DoctorOptions {
            check_model: true,
            ..doctor::DoctorOptions::default()
        },
    )
    .await?;
    let model = report
        .checks
        .iter()
        .find(|check| check.name == "model")
        .unwrap();
    assert_eq!(model.status, doctor::CheckStatus::Fail);
    assert!(model.message.contains("HTTP 401 Unauthorized"));
    assert!(model.message.contains("invalid api key"));
    assert!(model.message.contains("/v1/chat/completions"));
    assert!(!model.message.contains("test-secret"));
    Ok(())
}

#[tokio::test]
async fn model_doctor_accepts_a_real_chat_completion() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 2048];
        let count = socket.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..count]);
        assert!(request.starts_with("POST /v1/chat/completions"));
        assert!(request.contains("test-model"));
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"pong"}}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();

        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let count = socket.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..count]);
        assert!(request.starts_with("GET /v1/models"));
        let body = r#"{"data":[{"id":"test-model","object":"model"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let (_directory, paths) = installed_fixture()?;
    config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("test-secret".to_owned()),
            base_url: Some(format!("http://{address}/v1")),
            model: Some("test-model".to_owned()),
        },
    )?;
    let report = doctor::run(
        &paths,
        doctor::DoctorOptions {
            check_model: true,
            ..doctor::DoctorOptions::default()
        },
    )
    .await?;
    assert!(report.healthy, "{report:?}");
    let model = report
        .checks
        .iter()
        .find(|check| check.name == "model")
        .unwrap();
    assert_eq!(model.status, doctor::CheckStatus::Pass);
    assert!(model.message.contains("实际模型推理请求成功：test-model"));
    let catalog = report
        .checks
        .iter()
        .find(|check| check.name == "model_catalog")
        .unwrap();
    assert_eq!(catalog.status, doctor::CheckStatus::Pass);
    assert!(catalog.message.contains("模型目录包含：test-model"));
    Ok(())
}

#[tokio::test]
async fn model_catalog_failure_is_only_a_warning_after_real_inference_passes() -> anyhow::Result<()>
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            let (status, body) = if index == 0 {
                (
                    "200 OK",
                    r#"{"choices":[{"message":{"role":"assistant","content":"pong"}}]}"#,
                )
            } else {
                ("502 Bad Gateway", "temporary gateway failure")
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let (_directory, paths) = installed_fixture()?;
    config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("test-secret".to_owned()),
            base_url: Some(format!("http://{address}/v1")),
            model: Some("test-model".to_owned()),
        },
    )?;
    let report = doctor::run(
        &paths,
        doctor::DoctorOptions {
            check_model: true,
            ..doctor::DoctorOptions::default()
        },
    )
    .await?;
    assert!(report.healthy, "{report:?}");
    let catalog = report
        .checks
        .iter()
        .find(|check| check.name == "model_catalog")
        .unwrap();
    assert_eq!(catalog.status, doctor::CheckStatus::Warn);
    assert!(catalog.message.contains("502 Bad Gateway"));
    Ok(())
}

#[test]
fn config_init_inherits_base_model_defaults() -> anyhow::Result<()> {
    let (_directory, paths) = installed_fixture()?;
    config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("test-secret".to_owned()),
            ..ConfigInitOptions::default()
        },
    )?;
    let config = paths.load_config()?;
    let base: toml::Value = toml::from_str(&fs::read_to_string(paths.base_config())?)?;
    assert_eq!(
        Some(config.base_url.as_str()),
        base.get("model")
            .and_then(|model| model.get("base_url"))
            .and_then(toml::Value::as_str)
    );
    assert_eq!(
        Some(config.model.as_str()),
        base.get("model")
            .and_then(|model| model.get("model"))
            .and_then(toml::Value::as_str)
    );
    Ok(())
}

#[test]
fn config_edit_backups_are_atomic_and_summary_hides_keys() -> anyhow::Result<()> {
    let (_directory, paths) = installed_fixture()?;
    config_init(
        &paths,
        ConfigInitOptions {
            api_key: Some("old-secret".to_owned()),
            ..ConfigInitOptions::default()
        },
    )?;
    let mut existing = fs::read_to_string(paths.local_config())?;
    existing.push_str(
        "\n[models.routed]\nmodel = \"preserved-model\"\n\n[routing]\nworker = \"routed\"\n\n[gateway]\nenabled = true\nauth_token = \"gateway-secret-0123456789\"\n",
    );
    fs::write(paths.local_config(), existing)?;
    config_wizard::write_model_settings(
        &paths,
        &config_wizard::ModelSettings {
            base_url: "https://example.invalid/v1".to_owned(),
            model: "edited-model".to_owned(),
            api_key: "new-secret".to_owned(),
            max_tokens: 8192,
            max_steps: 20,
            max_tool_calls: 48,
            max_context_chars: 32_000,
            compact_tool_results: false,
            model_content_log: false,
            request_timeout_ms: 240_000,
            proxy: crate::config::ProxyConfig::default(),
        },
    )?;
    assert_eq!(fs::read_dir(paths.backups_dir())?.count(), 1);
    assert!(!paths.local_config().with_extension("toml.tmp").exists());
    let config = paths.load_config()?;
    assert_eq!(config.model, "edited-model");
    assert_eq!(config.max_tokens, 8192);
    assert_eq!(config.max_steps, 20);
    assert_eq!(config.max_tool_calls, 48);
    assert_eq!(config.max_context_chars, 32_000);
    assert!(!config.logging.model_content);
    assert!(!config.compact_tool_results);
    assert!(config.models.contains_key("routed"));
    assert_eq!(
        config
            .for_role(crate::model_routing::ModelRole::Worker)?
            .model,
        "preserved-model"
    );
    assert_eq!(config.request_timeout_ms, 240_000);
    let summary = config_wizard::config_summary(&paths)?;
    assert!(summary.contains("edited-model"));
    assert!(summary.contains("max_context_chars：32000"));
    assert!(summary.contains("旧工具结果压缩：false"));
    assert!(summary.contains("模型内容日志：false"));
    assert!(summary.contains("routed"));
    assert!(summary.contains("角色 worker：routed"));
    assert!(summary.contains("API Key：已配置（隐藏）"));
    assert!(summary.contains("只读网关：true"));
    assert!(summary.contains("网关认证：已配置（隐藏）"));
    assert!(!summary.contains("old-secret"));
    assert!(!summary.contains("new-secret"));
    assert!(!summary.contains("gateway-secret-0123456789"));
    Ok(())
}

#[test]
fn service_approval_requires_an_explicit_client_decision() {
    let hub = daemon::ApprovalHub::default();
    let waiting = hub.clone();
    let worker = std::thread::spawn(move || waiting.request("command", "测试命令".to_owned()));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let requests = loop {
        let requests = hub.list();
        if !requests.is_empty() {
            break requests;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(hub.resolve(&requests[0].id, true));
    assert!(worker.join().expect("审批线程异常"));
    assert!(hub.list().is_empty());
}

#[test]
fn remote_approval_binds_content_and_never_repeats_a_decision() {
    let hub = daemon::ApprovalHub::default();
    let waiting = hub.clone();
    let worker = std::thread::spawn(move || waiting.request("command", "原命令内容".to_owned()));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let requests = loop {
        let requests = hub.list();
        if !requests.is_empty() {
            break requests;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    let request = &requests[0];
    assert!(!request.content_hash.is_empty());
    assert_eq!(
        hub.resolve_bound(&request.id, false, "sha256:wrong"),
        Err(daemon::RemoteApprovalError::ContentConflict)
    );
    assert!(!worker.is_finished(), "错误内容不得唤醒原请求");
    hub.resolve_bound(&request.id, true, &request.content_hash)
        .expect("原内容应批准成功");
    assert!(worker.join().expect("审批线程异常"));
    let repeated = hub.resolve_bound(&request.id, false, &request.content_hash);
    assert!(matches!(
        repeated,
        Err(daemon::RemoteApprovalError::AlreadyDecided | daemon::RemoteApprovalError::NotFound)
    ));
    assert!(hub.list().is_empty());
}
