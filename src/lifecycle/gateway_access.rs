//! 设备级网关凭据：只把哈希写入本地配置，变更后重启现有服务使其生效。

use anyhow::{Context, bail};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};
use uuid::Uuid;

use crate::lifecycle::{AppPaths, DaemonRequest, daemon_request, service, set_private_permissions};

pub fn token_hash(token: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(token.as_bytes())))
}

fn new_token() -> String {
    format!("gnm_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn validate_device_id(id: &str) -> anyhow::Result<()> {
    if !(2..=64).contains(&id.len())
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        bail!("设备 ID 须为 2–64 位字母、数字、短横线或下划线");
    }
    Ok(())
}

fn document(paths: &AppPaths) -> anyhow::Result<toml::Value> {
    let path = paths.local_config();
    if !path.is_file() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }
    let text = fs::read_to_string(&path)
        .with_context(|| format!("无法读取本地配置：{}", path.display()))?;
    toml::from_str(&text).context("本地配置不是有效 TOML")
}

fn gateway_table(
    document: &mut toml::Value,
) -> anyhow::Result<&mut toml::map::Map<String, toml::Value>> {
    let root = document.as_table_mut().context("本地配置根节点必须是表")?;
    let gateway = root
        .entry("gateway".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    gateway.as_table_mut().context("gateway 必须是表")
}

fn write_document(paths: &AppPaths, document: &toml::Value) -> anyhow::Result<PathBuf> {
    let local = paths.local_config();
    if let Some(parent) = local.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = local.with_extension("toml.tmp");
    let text = toml::to_string_pretty(document).context("无法生成网关配置")?;
    fs::write(&temporary, text)
        .with_context(|| format!("无法写入临时配置：{}", temporary.display()))?;
    set_private_permissions(&temporary)?;

    let layers = vec![
        paths.base_config(),
        paths.advance_config(),
        temporary.clone(),
    ];
    crate::config::Config::load_layers(&layers).context("新设备凭据配置未通过校验")?;

    fs::create_dir_all(paths.backups_dir())?;
    if local.is_file() {
        let backup = paths.backups_dir().join(format!(
            "config-gateway-{}-{}.toml",
            Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
            Uuid::new_v4().simple()
        ));
        fs::copy(&local, &backup).context("无法备份原网关配置")?;
        set_private_permissions(&backup)?;
    }
    fs::rename(&temporary, &local).context("无法原子替换网关配置")?;
    set_private_permissions(&local)?;
    Ok(local)
}

async fn restart_if_running(paths: &AppPaths) -> anyhow::Result<()> {
    if daemon_request(paths, DaemonRequest::Status).await.is_ok() {
        service::run(paths, service::ServiceAction::Restart)
            .await
            .context("设备凭据已保存，但服务重启失败；请检查服务状态")?;
    }
    Ok(())
}

pub async fn issue(paths: &AppPaths, id: &str) -> anyhow::Result<String> {
    validate_device_id(id)?;
    let mut document = document(paths)?;
    let token = new_token();
    let gateway = gateway_table(&mut document)?;
    let clients = gateway
        .entry("clients".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("gateway.clients 必须是表")?;
    if clients
        .get(id)
        .and_then(toml::Value::as_table)
        .is_some_and(|client| client.get("revoked").and_then(toml::Value::as_bool) != Some(true))
    {
        bail!("设备 {id} 已有有效凭据；如需换发请先 revoke");
    }
    clients.insert(
        id.to_owned(),
        toml::Value::Table(toml::map::Map::from_iter([
            (
                "token_hash".to_owned(),
                toml::Value::String(token_hash(&token)),
            ),
            (
                "issued_at".to_owned(),
                toml::Value::String(Utc::now().to_rfc3339()),
            ),
            ("revoked".to_owned(), toml::Value::Boolean(false)),
        ])),
    );
    write_document(paths, &document)?;
    restart_if_running(paths).await?;
    Ok(token)
}

pub async fn revoke(paths: &AppPaths, id: &str) -> anyhow::Result<()> {
    validate_device_id(id)?;
    let mut document = document(paths)?;
    let gateway = gateway_table(&mut document)?;
    let client = gateway
        .get_mut("clients")
        .and_then(toml::Value::as_table_mut)
        .and_then(|clients| clients.get_mut(id))
        .and_then(toml::Value::as_table_mut)
        .with_context(|| format!("设备 {id} 不存在"))?;
    if client.get("revoked").and_then(toml::Value::as_bool) == Some(true) {
        bail!("设备 {id} 已吊销，无需重复操作");
    }
    client.insert("revoked".to_owned(), toml::Value::Boolean(true));
    client.insert(
        "revoked_at".to_owned(),
        toml::Value::String(Utc::now().to_rfc3339()),
    );
    write_document(paths, &document)?;
    restart_if_running(paths).await
}

pub async fn rotate_owner(paths: &AppPaths) -> anyhow::Result<String> {
    let mut document = document(paths)?;
    let token = new_token();
    gateway_table(&mut document)?
        .insert("auth_token".to_owned(), toml::Value::String(token.clone()));
    write_document(paths, &document)?;
    restart_if_running(paths).await?;
    Ok(token)
}

pub fn list(paths: &AppPaths) -> anyhow::Result<String> {
    let clients = paths.load_config()?.gateway.clients;
    let items = clients
        .into_iter()
        .map(|(id, client)| {
            serde_json::json!({
                "id": id,
                "issued_at": client.issued_at,
                "revoked": client.revoked,
                "revoked_at": client.revoked_at,
            })
        })
        .collect::<Vec<_>>();
    Ok(serde_json::to_string_pretty(&items)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> anyhow::Result<(tempfile::TempDir, AppPaths)> {
        let directory = tempfile::tempdir()?;
        let paths = AppPaths::with_root(directory.path().join("genome"));
        fs::create_dir_all(paths.local_config().parent().unwrap())?;
        for name in ["config.base.toml", "config.advance.toml"] {
            fs::copy(name, paths.root().join("config").join(name))?;
        }
        crate::lifecycle::config_init(
            &paths,
            crate::lifecycle::ConfigInitOptions {
                api_key: Some("test-key".to_owned()),
                ..Default::default()
            },
        )?;
        let mut local = fs::read_to_string(paths.local_config())?;
        local.push_str("\n[gateway]\nenabled = true\nauth_token = \"owner-token-0123456789\"\n");
        fs::write(paths.local_config(), local)?;
        Ok((directory, paths))
    }

    #[tokio::test]
    async fn issue_revoke_and_reissue_are_device_scoped() -> anyhow::Result<()> {
        let (_directory, paths) = fixture()?;
        let first = issue(&paths, "zte").await?;
        let other = issue(&paths, "office").await?;
        let text = fs::read_to_string(paths.local_config())?;
        assert!(!text.contains(&first));
        assert!(text.contains(&token_hash(&first)));
        let listed = list(&paths)?;
        assert!(!listed.contains(&first));
        assert!(!listed.contains("token_hash"));

        revoke(&paths, "zte").await?;
        let config = paths.load_config()?;
        assert!(config.gateway.clients["zte"].revoked);
        assert!(config.gateway.clients["zte"].revoked_at.is_some());
        assert!(!config.gateway.clients["office"].revoked);
        assert_eq!(
            config.gateway.auth_token.as_deref(),
            Some("owner-token-0123456789")
        );

        let replacement = issue(&paths, "zte").await?;
        assert_ne!(first, replacement);
        assert!(!paths.load_config()?.gateway.clients["zte"].revoked);
        assert!(revoke(&paths, "missing").await.is_err());
        assert!(issue(&paths, "bad/id").await.is_err());
        assert!(other.starts_with("gnm_"));
        Ok(())
    }

    #[tokio::test]
    async fn owner_rotation_does_not_revoke_devices() -> anyhow::Result<()> {
        let (_directory, paths) = fixture()?;
        let device = issue(&paths, "zte").await?;
        let owner = rotate_owner(&paths).await?;
        assert_ne!(owner, "owner-token-0123456789");
        let config = paths.load_config()?;
        assert_eq!(config.gateway.auth_token.as_deref(), Some(owner.as_str()));
        assert!(!config.gateway.clients["zte"].revoked);
        assert_eq!(
            config.gateway.clients["zte"].token_hash,
            token_hash(&device)
        );
        let text = fs::read_to_string(paths.local_config())?;
        assert!(!text.contains(&device));
        Ok(())
    }
}
