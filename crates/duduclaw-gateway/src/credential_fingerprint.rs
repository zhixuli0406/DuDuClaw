//! Credential-only revisions shared by the rotator cache and background retry lanes.
//! Digests are internal state, never log fields or user-facing diagnostics.
use std::path::{Path, PathBuf};
use sha2::{Digest, Sha256};

pub(crate) fn credential_fingerprint(home: &Path) -> Result<[u8; 32], &'static str> {
    fingerprint_with_host(home, dirs::home_dir().as_deref(), std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).as_deref())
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

fn fingerprint_with_host(home: &Path, host: Option<&Path>, ambient: Option<&Path>) -> Result<[u8; 32], &'static str> {
    let bytes = read_optional(&home.join("config.toml"))?;
    let config: toml::Table = std::str::from_utf8(&bytes).map_err(|_| "invalid account configuration")?
        .parse().map_err(|_| "invalid account configuration")?;
    let mut hash = Sha256::new();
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
            for key in ["id", "label", "tags", "type", "provider", "profile", "expires_at",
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
mod tests {
    use super::*;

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
