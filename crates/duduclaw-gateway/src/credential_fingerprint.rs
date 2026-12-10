//! Credential-only revisions shared by the rotator cache and background retry lanes.
//! Digests are internal state, never log fields or user-facing diagnostics.
use std::path::{Path, PathBuf};
use sha2::{Digest, Sha256};

pub(crate) const ACCOUNT_CONFIG_UNAVAILABLE: &str =
    "account_config_unavailable: account configuration could not be loaded";

/// Anchored gateway error codes: provider prose is never searched for a match.
pub(crate) fn account_refusal_code(error: &str) -> Option<&'static str> {
    let error = error.strip_prefix("All accounts exhausted. Last error: ").unwrap_or(error);
    match error.split_once(':').map(|(code, _)| code) {
        Some("account_config_unavailable") => Some("account_config_unavailable"),
        Some("no_usable_account") => Some("no_usable_account"),
        _ => None,
    }
}

pub(crate) fn account_config_unavailable(error: &str) -> bool {
    account_refusal_code(error) == Some("account_config_unavailable")
}

pub(crate) fn account_refusal_message(error: &str) -> Option<&'static str> {
    match account_refusal_code(error) {
        Some("account_config_unavailable") => Some("帳號設定無法讀取或格式錯誤，已停止回覆。請管理員修正帳號設定後重試；系統不會改用這台機器的登入。"),
        Some("no_usable_account") => Some("沒有可用帳號，已停止回覆。請管理員檢查帳號與主機憑證繼承設定。"),
        _ => None,
    }
}

pub(crate) fn credential_source_fingerprint(home: &Path) -> Result<[u8; 32], &'static str> {
    fingerprint_with_host(home, dirs::home_dir().as_deref(), std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).as_deref())
}

/// The rotator resolves secret references once per load; only its digest escapes.
pub(crate) async fn credential_fingerprint(home: &Path) -> Result<[u8; 32], String> {
    let rotator = crate::claude_runner::get_rotator_cached(home).await?;
    let resolved = rotator.credential_fingerprint().ok_or("credential material unavailable")?;
    let home = home.to_owned();
    let source = tokio::task::spawn_blocking(move || credential_source_fingerprint(&home))
        .await.map_err(|_| "credential fingerprint unavailable")??;
    let mut hash = Sha256::new();
    feed(&mut hash, b"duduclaw/effective-credentials/v2");
    feed(&mut hash, &source);
    feed(&mut hash, &resolved);
    Ok(hash.finalize().into())
}

/// External secret stores cannot be validated from the reference text or TTL.
/// Reload those accounts, resolving each secret only in the loader, then compare
/// digests before deciding whether the cached health/cooldown state is reusable.
pub(crate) fn has_secret_references(config: &toml::Table) -> bool {
    fn contains(value: &toml::Value) -> bool {
        match value {
            toml::Value::String(s) => s.starts_with("secret://"),
            toml::Value::Array(values) => values.iter().any(contains),
            toml::Value::Table(table) => table.values().any(contains),
            _ => false,
        }
    }
    ["accounts", "api"].iter().any(|key| config.get(*key).is_some_and(contains))
}

fn read_optional(path: &Path) -> Result<Vec<u8>, &'static str> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err("credential files unavailable"),
    }
}

fn feed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

/// Runtime requires config.toml: cmd_run_server creates it on first run, and
/// start_gateway restores it via ensure_internal_mcp_key_for_gateway -> commit_boot_config.
/// Missing or unreadable policy must never enable default host credentials.
pub(crate) fn account_config_bytes(home: &Path) -> std::io::Result<Vec<u8>> {
    std::fs::read(home.join("config.toml"))
}

fn fingerprint_with_host(home: &Path, host: Option<&Path>, ambient: Option<&Path>) -> Result<[u8; 32], &'static str> {
    let bytes = account_config_bytes(home).map_err(|_| "account configuration unavailable")?;
    let config: toml::Table = std::str::from_utf8(&bytes).map_err(|_| "invalid account configuration")?
        .parse().map_err(|_| "invalid account configuration")?;
    let mut hash = Sha256::new();
    feed(&mut hash, b"duduclaw/credential-sources/v2");
    let mut relevant = toml::Table::new();
    for key in ["account_loading", "secret_manager"] {
        if let Some(value) = config.get(key) { relevant.insert(key.into(), value.clone()); }
    }
    let mut dirs = std::collections::BTreeSet::new();
    if let Some(host) = host { dirs.insert(host.join(".claude")); }
    if let Some(ambient) = ambient { dirs.insert(ambient.to_owned()); }
    if let Some(accounts) = config.get("accounts").and_then(|v| v.as_array()) {
        let mut selected = Vec::new();
        for account in accounts {
            let table = account.as_table().ok_or("invalid account configuration")?;
            let mut fields = toml::Table::new();
            for key in ["id", "label", "tags", "type", "provider", "profile", "expires_at", "base_url", "allow_private_network", "cli_use",
                "anthropic_api_key", "anthropic_api_key_enc", "api_key", "api_key_enc", "oauth_token", "oauth_token_enc"] {
                if let Some(value) = table.get(key) { fields.insert(key.into(), value.clone()); }
            }
            if let Some(host) = host {
                let profile = table.get("profile").and_then(|v| v.as_str()).unwrap_or("default");
                if !profile.is_empty() && profile != "default" {
                    dirs.insert(host.join(".claude/profiles").join(profile));
                }
            }
            selected.push(toml::Value::Table(fields));
        }
        relevant.insert("accounts".into(), toml::Value::Array(selected));
    }
    if let Some(api) = config.get("api").and_then(|v| v.as_table()) {
        let fields: toml::Table = api.iter().filter(|(k, _)| k.ends_with("api_key") || k.ends_with("api_key_enc"))
            .map(|(k, v)| (k.clone(), v.clone())).collect();
        relevant.insert("api".into(), toml::Value::Table(fields));
    }
    feed(&mut hash, relevant.to_string().as_bytes());
    feed(&mut hash, &read_optional(&home.join(".keyfile"))?);
    for name in duduclaw_core::spawn_env::CLAUDE_CREDENTIAL_SELECTORS {
        feed(&mut hash, name.as_bytes());
        feed(&mut hash, std::env::var_os(name).unwrap_or_default().as_encoded_bytes());
    }
    for dir in dirs {
        feed(&mut hash, dir.as_os_str().as_encoded_bytes());
        feed(&mut hash, &read_optional(&dir.join(".credentials.json"))?);
        // Claude's config also contains ordinary preferences and usage state.
        // Only auth fields may release background-job backoff.
        let config_path = if host.is_some_and(|host| dir == host.join(".claude")) {
            host.unwrap().join(".claude.json")
        } else { dir.join(".claude.json") };
        let bytes = read_optional(&config_path)?;
        let config: serde_json::Value = if bytes.is_empty() { serde_json::Value::Null } else {
            serde_json::from_slice(&bytes).map_err(|_| "invalid Claude credentials")?
        };
        for key in ["oauthAccount", "primaryApiKey", "apiKeyHelper"] {
            feed(&mut hash, config.get(key).unwrap_or(&serde_json::Value::Null).to_string().as_bytes());
        }
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn missing_or_invalid_account_config_refuses() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        assert_eq!(account_config_bytes(home.path()).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!(fingerprint_with_host(home.path(), None, None), Err("account configuration unavailable"));
        std::fs::write(&path, "").unwrap();
        assert!(fingerprint_with_host(home.path(), None, None).is_ok());
        std::fs::write(&path, [0xff]).unwrap();
        assert!(fingerprint_with_host(home.path(), None, None).is_err());
        std::fs::write(&path, "[broken").unwrap();
        assert!(fingerprint_with_host(home.path(), None, None).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(fingerprint_with_host(home.path(), None, None).is_err());
        #[cfg(unix)]
        {
            std::fs::remove_dir(&path).unwrap();
            std::os::unix::fs::symlink(home.path().join("missing-config"), &path).unwrap();
            assert!(account_config_bytes(home.path()).is_err());
            assert!(fingerprint_with_host(home.path(), None, None).is_err());
        }
    }

#[derive(Clone)]
pub(crate) struct SelectionLogCapture(pub(crate) std::sync::Arc<std::sync::Mutex<String>>);
impl tracing::Subscriber for SelectionLogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool { true }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id { tracing::span::Id::from_u64(1) }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Visitor<'a>(&'a mut String);
        impl tracing::field::Visit for Visitor<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(self.0, "{}={value:?};", field.name());
            }
        }
        event.record(&mut Visitor(&mut self.0.lock().unwrap()));
    }
}


    #[test]
    fn fingerprint_ignores_unrelated_config_and_detects_credentials_policy_and_files() {
        let home = tempfile::tempdir().unwrap();
        let host = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let base = "[account_loading]\ninherit_host_credentials=false\n[[accounts]]\nid='a'\ntype='api_key'\napi_key='fixture-a'\n";
        std::fs::write(&path, base).unwrap();
        let fingerprint = || fingerprint_with_host(home.path(), Some(host.path()), None).unwrap();
        let initial = fingerprint();
        std::fs::write(&path, format!("{base}\n[dashboard]\ntheme='dark'\n")).unwrap();
        assert!(initial == fingerprint());
        std::fs::write(&path, base.replace("fixture-a", "fixture-b")).unwrap();
        assert!(initial != fingerprint());
        std::fs::write(&path, base.replace("false", "true")).unwrap();
        assert!(initial != fingerprint());
        std::fs::write(&path, base).unwrap();
        std::fs::create_dir(host.path().join(".claude")).unwrap();
        std::fs::write(host.path().join(".claude/.credentials.json"), "fixture-auth").unwrap();
        assert!(initial != fingerprint());
        let with_file = fingerprint();
        std::fs::write(host.path().join(".claude.json"), r#"{"theme":"dark"}"#).unwrap();
        let with_preferences = fingerprint();
        std::fs::write(host.path().join(".claude.json"), r#"{"theme":"light"}"#).unwrap();
        assert!(with_preferences == fingerprint());
        std::fs::write(host.path().join(".claude/.credentials.json"), "fixture-refreshed").unwrap();
        assert!(with_file != fingerprint());
    }
}

#[cfg(test)]
mod resolved_backoff_tests {
    #[test]
    fn external_secret_rotation_releases_summary_and_title_backoff() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "credential_fingerprint::resolved_backoff_tests::resolved_env_reference_backoff_child"])
            .env("DUDUCLAW_RM233_GATEWAY_CHILD", "1")
            .env("DUDUCLAW_RM233_GATEWAY_SECRET", "fixture-first")
            .output().unwrap();
        assert!(output.status.success(), "isolated gateway credential revision regression failed");
    }

    #[test]
    fn resolved_env_reference_backoff_child() {
        if std::env::var("DUDUCLAW_RM233_GATEWAY_CHILD").as_deref() != Ok("1") { return; }
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let home = tempfile::tempdir().unwrap();
            let config = "[account_loading]\ninherit_host_credentials=false\n[[accounts]]\nid='fixture'\napi_key='secret://env/DUDUCLAW_RM233_GATEWAY_SECRET'\n";
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            let first = super::credential_fingerprint(home.path()).await.unwrap();
            let original = crate::claude_runner::get_rotator_cached(home.path()).await.unwrap();
            original.on_rate_limited("fixture").await;
            let same = crate::claude_runner::get_rotator_cached(home.path()).await.unwrap();
            assert!(std::sync::Arc::ptr_eq(&original, &same));
            assert!(same.select().await.is_none());
            for lane in ["async", "title"] {
                crate::session_summarizer::summary_attempt_finished_async(home.path(), "session", lane,
                    Some(crate::session_summarizer::SummaryFailure::Utility)).await;
                assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), "session", lane).await);
            }
            std::fs::write(home.path().join("config.toml"), format!("{config}\n[dashboard]\ntheme='dark'\n")).unwrap();
            assert!(first == super::credential_fingerprint(home.path()).await.unwrap());
            for lane in ["async", "title"] {
                assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), "session", lane).await);
            }
            // SAFETY: isolated child, private fixture variable, no concurrent readers.
            unsafe { std::env::set_var("DUDUCLAW_RM233_GATEWAY_SECRET", "fixture-second"); }
            assert!(first != super::credential_fingerprint(home.path()).await.unwrap());
            for lane in ["async", "title"] {
                assert!(crate::session_summarizer::summary_retry_ready_async(home.path(), "session", lane).await);
            }
            unsafe { std::env::remove_var("DUDUCLAW_RM233_GATEWAY_SECRET"); }
            assert!(super::credential_fingerprint(home.path()).await.is_err());
            assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), "session", "title").await);
            let persisted = std::fs::read_to_string(home.path().join("session_summary_retry.json")).unwrap();
            for private in ["fixture-first", "fixture-second", "secret://env/"] {
                assert!(!persisted.contains(private));
            }
        });
    }
}
