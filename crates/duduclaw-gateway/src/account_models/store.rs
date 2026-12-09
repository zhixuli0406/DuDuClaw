//! Secret-free account model cache; atomic replacement with private permissions.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CACHE_FILE: &str = "account_models.json";
const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountModel {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_level: Option<String>,
}

impl AccountModel {
    pub(super) fn new(id: &str, label: &str) -> Self {
        Self { id: id.into(), label: label.into(), priority: None,
            reasoning_levels: Vec::new(), default_reasoning_level: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source { AccountApi, CliHelp, CliProbe, CliCatalog, CliBundled, PriceTable, Fallback }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountModels {
    pub vendor: String,
    pub source: Source,
    /// Time of the models' source. Retained when a failed probe reuses old models.
    pub fetched_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub models: Vec<AccountModel>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountModelsCache {
    pub accounts: BTreeMap<String, AccountModels>,
}

pub async fn load_cache(home: &Path) -> Option<AccountModelsCache> {
    let file = tokio::fs::File::open(home.join(CACHE_FILE)).await.ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut bytes).await.ok()?;
    if bytes.len() as u64 > MAX_CACHE_BYTES { return None; }
    serde_json::from_slice(&bytes).ok()
}

pub(super) async fn save_cache(home: &Path, cache: &AccountModelsCache) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(cache)?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "account model cache exceeds limit"));
    }
    let tmp = home.join(format!(".{CACHE_FILE}.{}.tmp", uuid::Uuid::new_v4()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let result = async {
        let mut file = options.open(&tmp).await?;
        file.write_all(&bytes).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&tmp, home.join(CACHE_FILE)).await
    }.await;
    if result.is_err() { let _ = tokio::fs::remove_file(&tmp).await; }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn store_has_no_secrets() {
        let home = tempfile::tempdir().unwrap();
        let secret = "fixture-account-secret-123";
        let body = serde_json::json!({"data": [
            {"id": "gpt-5.5", "name": format!("echo {secret}")},
            {"id": secret},
        ]}).to_string();
        let models = super::super::http::parse("openai", body.as_bytes(), secret).unwrap();
        let mut cache = AccountModelsCache::default();
        cache.accounts.insert("one".into(), AccountModels { vendor: "openai".into(), source: Source::AccountApi,
            fetched_at: "2026-12-09T00:00:00Z".into(), attempted_at: None, error: None, http_status: None,
            models });
        save_cache(home.path(), &cache).await.unwrap();
        let content = tokio::fs::read_to_string(home.path().join(CACHE_FILE)).await.unwrap();
        assert!(!content.contains(secret));
        for forbidden in ["api_key", "oauth_token", "base_url", "authorization"] { assert!(!content.contains(forbidden)); }
        assert_eq!(load_cache(home.path()).await.unwrap().accounts["one"].models[0].id, "gpt-5.5");
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(home.path().join(CACHE_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
