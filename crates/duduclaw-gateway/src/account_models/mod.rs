//! Per-account discovery, independent of credential health and budget selection.

mod cli;
pub(crate) mod catalog;
pub(crate) mod http;
pub mod store;

use futures_util::{stream, StreamExt};
use std::{collections::{BTreeMap, BTreeSet}, path::Path};
use store::{AccountModel, AccountModels, AccountModelsCache, Source};

// Serialize snapshot -> probe -> commit. Prevent a periodic refresh from replacing
// a newer per-account result, and bound all refresh entry points to four probes.
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Account providers may also be historical CLI ids. Unknown names stay unknown;
/// they must never select an official endpoint by substring or guessed prefix.
pub fn vendor_for_account(provider: &str) -> &str {
    match provider {
        "google" => "gemini",
        "github" => "copilot",
        _ => duduclaw_core::runtime_catalog::vendor_for_runtime(provider).unwrap_or(provider),
    }
}

// Intentionally neither Debug nor Serialize: the key exists only for this refresh.
struct Target {
    id: String,
    vendor: String,
    probe_models: bool,
    key: String,
    runtime: Option<String>,
    has_custom_endpoint: bool,
}

/// Absent means enabled; malformed values fail closed, never silently re-enable.
pub(crate) fn probe_enabled(row: &toml::Table) -> Result<bool, &'static str> {
    match row.get("probe_models") {
        None => Ok(true),
        Some(v) => v.as_bool().ok_or("Invalid account probe_models setting"),
    }
}

fn runtime_for_account(provider: &str) -> Option<String> {
    if let Some(spec) = duduclaw_core::runtime_catalog::spec_for(provider) {
        if !spec.binary.is_empty() { return Some(spec.id.into()); }
    }
    duduclaw_core::runtime_catalog::runtimes_for_vendor(vendor_for_account(provider))
        .find(|spec| !spec.binary.is_empty()).map(|spec| spec.id.into())
}

async fn targets(home: &Path, table: &toml::Table, only: Option<&str>) -> Result<Vec<Target>, &'static str> {
    duduclaw_agent::account_rotator::validate_account_config(table).map_err(|_| "Invalid account configuration")?;
    let inherit = duduclaw_agent::account_rotator::host_credentials_policy(table).map_err(|_| "Invalid account loading policy")?;
    let policy = crate::product_policy::load(home).map_err(|_| "Product policy unavailable")?;
    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(rows) = table.get("accounts").and_then(|v| v.as_array()) {
        // Validate every opt-out before resolving any credential.
        for row in rows { probe_enabled(row.as_table().ok_or("Invalid account configuration")?)?; }
        for row in rows {
            let row = row.as_table().ok_or("Invalid account configuration")?;
            let id = row.get("id").and_then(|v| v.as_str()).unwrap_or("unnamed");
            if !seen.insert(id.to_owned()) { return Err("Duplicate account id"); }
            if only.is_some_and(|wanted| wanted != id) { continue; }
            let provider = row.get("provider").and_then(|v| v.as_str()).unwrap_or("anthropic");
            let vendor = vendor_for_account(provider);
            if policy.require_provider(provider).is_err() || policy.require_provider(vendor).is_err() { continue; }
            let oauth = row.get("type").and_then(|v| v.as_str()) == Some("oauth");
            let enabled = probe_enabled(row)?;
            // Custom destinations belong to P4. Do not send their credentials to
            // an official vendor merely because the account also names a preset.
            let custom = row.contains_key("base_url");
            let key = if enabled && !oauth && !custom {
                duduclaw_agent::account_rotator::resolve_api_key(home, row).await
            } else { String::new() };
            let runtime = if oauth { runtime_for_account(provider) } else { None };
            targets.push(Target { id: id.into(), vendor: vendor.into(), probe_models: enabled,
                key, runtime, has_custom_endpoint: custom });
        }
    }
    if inherit && only.is_none_or(|id| !seen.contains(id)) {
        // The native status helper only reads credential presence/mtime. It does
        // not forward any OAuth token to HTTP model endpoints.
        for status in crate::cli_auth::cli_credential_statuses() {
            let runtime = status.runtime.as_str();
            let id = format!("cli:{runtime}");
            if !status.installed || !status.present || only.is_some_and(|wanted| wanted != id) { continue; }
            let Some(vendor) = duduclaw_core::runtime_catalog::vendor_for_runtime(runtime) else { continue; };
            if policy.require_runtime(runtime).is_err() || policy.require_provider(vendor).is_err() { continue; }
            if seen.insert(id.clone()) {
                targets.push(Target { id, vendor: vendor.into(), probe_models: true, key: String::new(),
                    runtime: Some(runtime.into()), has_custom_endpoint: false });
            }
        }
        // Claude's keychain login is represented by the rotator's oauth-default.
        if only.is_none_or(|id| id == "oauth-default") && !seen.contains("oauth-default")
            && policy.require_provider("anthropic").is_ok()
        {
            if let Ok(rotator) = crate::claude_runner::get_rotator_cached(home).await {
                if rotator.status().await.iter().any(|a| a.id == "oauth-default" && a.auth_method == "oauth") {
                    targets.push(Target { id: "oauth-default".into(), vendor: "anthropic".into(), probe_models: true,
                        key: String::new(), runtime: Some("claude".into()), has_custom_endpoint: false });
                }
            }
        }
        let mut vendors = BTreeSet::new();
        for provider in duduclaw_core::provider_env::KNOWN_PROVIDER_IDS {
            let vendor = vendor_for_account(provider);
            if !vendors.insert(vendor) || policy.require_provider(vendor).is_err() { continue; }
            let id = format!("env:{vendor}");
            if only.is_some_and(|wanted| wanted != id) || seen.contains(&id) { continue; }
            if let Some(key) = duduclaw_core::provider_env::resolve_env_key(provider) {
                targets.push(Target { id, vendor: vendor.into(), probe_models: true, key,
                    runtime: None, has_custom_endpoint: false });
            }
        }
    }
    Ok(targets)
}

fn price_table(vendor: &str) -> AccountModels {
    let mut models: Vec<_> = crate::cost_telemetry::model_registry().models()
        .filter(|m| vendor_for_account(&m.provider) == vendor)
        .map(|m| AccountModel::new(&m.id, &duduclaw_core::truncate_chars(&m.id, 80))).collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    AccountModels { vendor: vendor.into(), source: Source::PriceTable, fetched_at: chrono::Utc::now().to_rfc3339(),
        attempted_at: None, error: None, http_status: None, models }
}

fn failed(vendor: &str, previous: Option<&AccountModels>, error: http::ProbeError) -> AccountModels {
    let mut result = previous.filter(|p| p.vendor == vendor).cloned().unwrap_or_else(|| price_table(vendor));
    result.attempted_at = Some(chrono::Utc::now().to_rfc3339());
    result.error = Some(error.kind.into());
    result.http_status = error.status;
    result
}

async fn discover(home: &Path, target: &Target, previous: Option<&AccountModels>) -> AccountModels {
    if !target.probe_models { return price_table(&target.vendor); }
    if let Some(runtime) = &target.runtime {
        if crate::product_policy::require_runtime(home, runtime).is_err() {
            return failed(&target.vendor, previous, http::ProbeError::new("policy"));
        }
        let result = cli::discover(home, runtime).await;
        return if result.error.is_some() && previous.is_some() {
            failed(&target.vendor, previous, http::ProbeError::new("cli"))
        } else { result };
    }
    let result = if target.has_custom_endpoint {
        Err(http::ProbeError::new("unsupported_endpoint"))
    } else { http::probe(&target.vendor, &target.key).await };
    match result {
        Ok(models) => AccountModels { vendor: target.vendor.clone(), source: Source::AccountApi,
            fetched_at: chrono::Utc::now().to_rfc3339(), attempted_at: None, error: None, http_status: None, models },
        Err(error) => failed(&target.vendor, previous, error),
    }
}

async fn config_text(home: &Path) -> Result<String, &'static str> {
    match tokio::fs::read_to_string(home.join("config.toml")).await {
        Ok(text) => Ok(text),
        Err(_) => Err("Account configuration unreadable"),
    }
}

/// Refresh all accounts or exactly one account. Does not call the rotator's
/// selection, on_success, on_error or credential-health mutation APIs.
pub async fn refresh(home: &Path, only: Option<&str>) -> Result<AccountModelsCache, &'static str> {
    let _guard = REFRESH_LOCK.lock().await;
    let text = config_text(home).await?;
    let table: toml::Table = text.parse().map_err(|_| "Invalid account configuration")?;
    let targets = targets(home, &table, only).await?;
    if only.is_some() && targets.is_empty() { return Err("Account not found or unavailable under policy"); }
    let mut cache = store::load_cache(home).await.unwrap_or_default();
    let active: BTreeSet<_> = targets.iter().map(|t| t.id.clone()).collect();
    if only.is_none() { cache.accounts.retain(|id, _| active.contains(id)); }
    let previous = &cache.accounts;
    let results: Vec<_> = stream::iter(targets.into_iter().map(|target| async move {
        let result = discover(home, &target, previous.get(&target.id)).await;
        (target.id, result)
    })).buffer_unordered(4).collect().await;
    // An edit that happened in flight invalidates this snapshot, including an
    // opt-out or key replacement. Never publish a result for the old settings.
    if config_text(home).await? != text { return Err("Account configuration changed during discovery"); }
    for (id, result) in results {
        if let Some(error) = &result.error {
            tracing::warn!(account = %duduclaw_agent::account_rotator::account_log_id(&id), error, status = ?result.http_status, "account model probe failed");
        } else {
            tracing::info!(account = %duduclaw_agent::account_rotator::account_log_id(&id), source = ?result.source, count = result.models.len(), "account models refreshed");
        }
        cache.accounts.insert(id, result);
    }
    store::save_cache(home, &cache).await.map_err(|_| "Could not save account model cache")?;
    Ok(cache)
}

pub(crate) async fn refresh_background(home: &Path) {
    if let Err(error) = refresh(home, None).await { tracing::warn!(error, "account model refresh failed"); }
}

pub(crate) fn schedule_refresh(home: std::path::PathBuf, id: String) {
    // Existing account-RPC unit tests use fixture secrets; they must not enqueue
    // real external traffic. The refresh path is exercised directly with fixtures.
    #[cfg(not(test))]
    tokio::spawn(async move {
        if let Err(error) = refresh(&home, Some(&id)).await { tracing::warn!(error, "account model refresh failed"); }
    });
    #[cfg(test)]
    let _ = (home, id);
}

/// Read only the per-account switches; no credential field is returned.
pub(crate) async fn probe_settings(home: &Path) -> BTreeMap<String, bool> {
    let Ok(text) = config_text(home).await else { return BTreeMap::new(); };
    let Ok(table) = text.parse::<toml::Table>() else { return BTreeMap::new(); };
    table.get("accounts").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|row| {
        let row = row.as_table()?;
        Some((row.get("id")?.as_str()?.into(), probe_enabled(row).unwrap_or(false)))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_models_false_uses_price_table() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::write(home.path().join("config.toml"), r#"
[account_loading]
inherit_host_credentials = false
[[accounts]]
id = "off"
provider = "openai"
api_key_enc = "unreadable-credential-is-not-resolved"
probe_models = false
"#).await.unwrap();
        let cache = refresh(home.path(), Some("off")).await.unwrap();
        assert_eq!(cache.accounts["off"].source, Source::PriceTable);
        assert!(!cache.accounts["off"].models.is_empty());
        assert!(cache.accounts["off"].error.is_none());
        for model in &cache.accounts["off"].models {
            assert_eq!(crate::cost_telemetry::model_registry().get(&model.id).unwrap().provider, "openai");
        }
    }

    #[tokio::test]
    async fn auth_error_recorded_not_applied_to_rotator() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::write(home.path().join("config.toml"), r#"
[account_loading]
inherit_host_credentials = false
[[accounts]]
id = "one"
provider = "openai"
api_key = "fixture-account-key"
"#).await.unwrap();
        let rotator = duduclaw_agent::account_rotator::create_from_config(&toml::Table::new());
        rotator.load_from_config(home.path()).await.unwrap();
        let before = rotator.status().await;
        let old = AccountModels { vendor: "openai".into(), source: Source::AccountApi, fetched_at: "old-time".into(),
            attempted_at: None, error: None, http_status: None, models: vec![AccountModel::new("gpt-5.5", "GPT")] };
        let failed = failed("openai", Some(&old), http::ProbeError { kind: "auth", status: Some(403) });
        assert_eq!(failed.error.as_deref(), Some("auth"));
        assert_eq!(failed.source, Source::AccountApi);
        assert_eq!(failed.fetched_at, "old-time");
        assert_eq!(failed.models, old.models);
        assert!(failed.attempted_at.is_some());
        let after = rotator.status().await;
        assert_eq!(before[0].credential_state, after[0].credential_state);
        assert_eq!(before[0].is_available, after[0].is_available);
        assert_eq!(before[0].spent_this_month, after[0].spent_this_month);
    }

    #[tokio::test]
    async fn account_own_keys_and_opt_out_are_isolated() {
        let home = tempfile::tempdir().unwrap();
        let table: toml::Table = r#"
[account_loading]
inherit_host_credentials = false
[[accounts]]
id = "one"
provider = "openai"
api_key = "first-fixture-key"
[[accounts]]
id = "two"
provider = "openai"
api_key = "second-fixture-key"
[[accounts]]
id = "off"
provider = "openai"
api_key = "never-read-this-key"
probe_models = false
"#.parse().unwrap();
        let found = targets(home.path(), &table, None).await.unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].key, "first-fixture-key");
        assert_eq!(found[1].key, "second-fixture-key");
        assert!(found[2].key.is_empty());
        let only = targets(home.path(), &table, Some("two")).await.unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].key, "second-fixture-key");
    }

    #[tokio::test]
    async fn custom_url_never_receives_or_resolves_key() {
        let home = tempfile::tempdir().unwrap();
        let table: toml::Table = r#"
[account_loading]
inherit_host_credentials = false
[[accounts]]
id = "custom"
provider = "openai"
api_key = "must-not-be-sent"
base_url = "http://169.254.169.254/?secret=private"
"#.parse().unwrap();
        let targets = targets(home.path(), &table, None).await.unwrap();
        assert!(targets[0].key.is_empty());
        let result = discover(home.path(), &targets[0], None).await;
        assert_eq!(result.error.as_deref(), Some("unsupported_endpoint"));
        let serialized = serde_json::to_string(&result).unwrap();
        assert!(!serialized.contains("must-not-be-sent"));
        assert!(!serialized.contains("169.254"));
    }

    #[tokio::test]
    async fn single_account_refresh_preserves_other_cached_results() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::write(home.path().join("config.toml"), r#"
[account_loading]
inherit_host_credentials = false
[[accounts]]
id = "one"
provider = "openai"
probe_models = false
[[accounts]]
id = "two"
provider = "anthropic"
probe_models = false
"#).await.unwrap();
        let all = refresh(home.path(), None).await.unwrap();
        let old = serde_json::to_value(&all.accounts["two"]).unwrap();
        let updated = refresh(home.path(), Some("one")).await.unwrap();
        assert_eq!(serde_json::to_value(&updated.accounts["two"]).unwrap(), old);
        assert_eq!(updated.accounts.len(), 2);
    }

    #[tokio::test]
    async fn missing_config_refuses_discovery() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(refresh(home.path(), None).await.unwrap_err(), "Account configuration unreadable");
        assert!(!home.path().join("account_models.json").exists());
    }

    #[test]
    fn malformed_opt_out_fails_closed_and_vendor_aliases_match() {
        let row: toml::Table = "probe_models = 'false'".parse().unwrap();
        assert!(probe_enabled(&row).is_err());
        assert_eq!(vendor_for_account("google"), "gemini");
        assert_eq!(vendor_for_account("github"), "copilot");
        assert_eq!(vendor_for_account("kimi"), "moonshot");
        assert_eq!(vendor_for_account("openai.evil"), "openai.evil");
    }
}
