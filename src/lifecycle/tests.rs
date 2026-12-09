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
        paths.root().join("config.extends.toml")
    );
    assert_eq!(paths.socket_path(), paths.root().join("run/genomed.sock"));
    assert!(!paths.is_development());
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
