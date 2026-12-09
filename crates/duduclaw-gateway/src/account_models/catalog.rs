//! Public model rows assembled from engine discovery and current account state.

use super::{store::AccountModelsCache, vendor_for_account};
use crate::runtime_models::RuntimeModelsCache;
use serde_json::{json, Value};
use std::{collections::{BTreeMap, BTreeSet}, path::Path};

/// Internal join key only; account identifiers must never reach model rows.
#[derive(Clone)]
struct Offering {
    id: String,
    vendor: String,
    runtime: String,
    available: bool,
    engine_fallback: bool,
}

fn runtime_for_vendor(vendor: &str) -> String {
    duduclaw_core::runtime_catalog::runtimes_for_vendor(vendor)
        .next().map(|s| s.id).unwrap_or("openai_compat").into()
}

fn managed_runtime(vendor: &str, cli_use: bool) -> String {
    if matches!(vendor, "openai" | "xai") && !cli_use {
        "openai_compat".into()
    } else { runtime_for_vendor(vendor) }
}

/// Read current state on each request: a deleted, disabled or exhausted account
/// cannot remain usable merely because its discovery cache still exists.
pub(crate) async fn merged_models(home: &Path, engines: &RuntimeModelsCache) -> Vec<Value> {
    let accounts = super::store::load_cache(home).await.unwrap_or_default();
    let mut offerings = Vec::new();
    if let Ok(text) = tokio::fs::read_to_string(home.join("config.toml")).await {
        if let Ok(table) = text.parse::<toml::Table>() {
            if duduclaw_agent::account_rotator::validate_account_config(&table).is_ok() {
                if let Ok(inherit) = duduclaw_agent::account_rotator::host_credentials_policy(&table) {
                    if let Ok(rotator) = crate::claude_runner::get_rotator_cached(home).await {
                        let statuses = rotator.status().await;
                        for status in statuses {
                            let vendor = vendor_for_account(&status.provider).to_owned();
                            let row = table.get("accounts").and_then(|v| v.as_array())
                                .and_then(|rows| rows.iter().find(|row| row.get("id").and_then(|v| v.as_str()) == Some(status.id.as_str())));
                            // These CLI runtimes only consume managed API keys
                            // when explicitly opted in; API-only accounts stay
                            // visible through openai_compat instead.
                            let cli_use = row.and_then(|r| r.get("cli_use")).and_then(|v| v.as_bool()) == Some(true);
                            let runtime = managed_runtime(&vendor, cli_use);
                            let legacy_api = row.is_none() && status.id == "main";
                            // The rotator's historical Anthropic env row and the
                            // probe cache describe the same inherited account.
                            let id = if row.is_none() && status.id == "env" {
                                format!("env:{vendor}")
                            } else { status.id };
                            offerings.push(Offering { id, vendor, runtime,
                                available: status.is_available,
                                engine_fallback: status.auth_method == "oauth" || legacy_api });
                        }
                        if inherit {
                            for status in crate::cli_auth::cli_credential_statuses() {
                                if !status.installed || !status.present { continue; }
                                let runtime = status.runtime.as_str();
                                if let Some(vendor) = duduclaw_core::runtime_catalog::vendor_for_runtime(runtime) {
                                    let id = format!("cli:{runtime}");
                                    if !offerings.iter().any(|o| o.id == id) {
                                        offerings.push(Offering { id, vendor: vendor.into(), runtime: runtime.into(),
                                            available: true, engine_fallback: true });
                                    }
                                }
                            }
                            for provider in duduclaw_core::provider_env::KNOWN_PROVIDER_IDS {
                                let vendor = vendor_for_account(provider);
                                let id = format!("env:{vendor}");
                                if offerings.iter().any(|o| o.id == id)
                                    || duduclaw_core::provider_env::resolve_env_key(provider).is_none() { continue; }
                                offerings.push(Offering { id, vendor: vendor.into(), runtime: runtime_for_vendor(vendor),
                                    available: true, engine_fallback: true });
                            }
                        }
                    }
                }
            }
        }
    }
    merge(engines, &accounts, &offerings)
}

fn newer(candidate: &str, current: &str) -> bool {
    match (chrono::DateTime::parse_from_rfc3339(candidate), chrono::DateTime::parse_from_rfc3339(current)) {
        (Ok(a), Ok(b)) => a > b,
        (Ok(_), Err(_)) => true,
        _ => false,
    }
}

fn merge(engines: &RuntimeModelsCache, accounts: &AccountModelsCache, offerings: &[Offering]) -> Vec<Value> {
    // Preserve runtime/vendor identity even when two providers expose the same id.
    let mut rows: BTreeMap<(String, String, String), Value> = BTreeMap::new();
    let mut providers: BTreeMap<(String, String, String), BTreeSet<String>> = BTreeMap::new();
    for (runtime, engine) in &engines.providers {
        if duduclaw_core::runtime_catalog::removed_runtime(runtime).is_some() { continue; }
        for model in &engine.models {
            let vendor = match duduclaw_core::runtime_catalog::vendor_for_runtime(&model.provider) {
                Some(vendor) => vendor, None => vendor_for_account(&model.provider),
            };
            let key = (model.provider.clone(), vendor.to_owned(), model.id.clone());
            rows.entry(key).or_insert_with(|| json!({"id": model.id, "label": model.label,
                "provider": model.provider, "vendor": vendor, "type": "cloud",
                "source": engine.source.as_str(), "fetched_at": engine.fetched_at}));
        }
    }
    let engine_keys: Vec<_> = rows.keys().cloned().collect();
    for offering in offerings {
        let cached = accounts.accounts.get(&offering.id).filter(|a| a.vendor == offering.vendor);
        if let Some(account) = cached {
            for model in &account.models {
                let key = (offering.runtime.clone(), offering.vendor.clone(), model.id.clone());
                let row = rows.entry(key.clone()).or_insert_with(|| json!({"id": model.id, "label": model.label,
                    "provider": offering.runtime, "vendor": offering.vendor, "type": "cloud",
                    "source": account.source, "fetched_at": account.fetched_at}));
                if newer(&account.fetched_at, row["fetched_at"].as_str().unwrap_or("")) {
                    row["label"] = json!(model.label);
                    row["source"] = json!(account.source);
                    row["fetched_at"] = json!(account.fetched_at);
                }
                if offering.available && account.error.as_deref() != Some("auth") {
                    providers.entry(key).or_default().insert(offering.id.clone());
                }
            }
        } else if offering.available && offering.engine_fallback {
            // A CLI login is already usable before its first per-account probe.
            for key in engine_keys.iter().filter(|(runtime, vendor, _)| runtime == &offering.runtime && vendor == &offering.vendor) {
                providers.entry(key.clone()).or_default().insert(offering.id.clone());
            }
        }
    }
    rows.into_iter().map(|(key, mut row)| {
        let count = providers.get(&key).map_or(0, |ids| ids.len());
        row["has_account"] = json!(count > 0);
        row["account_count"] = json!(count);
        row["tier"] = Value::Null;
        // RM-217 adds within_cap only after checking Viewer access.
        row
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{account_models::store::{AccountModel, AccountModels, Source}, runtime_models::{ProviderModels, DiscoverySource}};

    fn engines() -> RuntimeModelsCache {
        RuntimeModelsCache { fetched_at: "2026-12-09T00:00:00Z".into(), providers: BTreeMap::from([
            ("codex".into(), ProviderModels { models: crate::runtime_models::fallback_for("codex"),
                source: DiscoverySource::Fallback, fetched_at: "2026-12-09T00:00:00Z".into() })]) }
    }
    fn offering(id: &str, runtime: &str) -> Offering {
        Offering { id: id.into(), vendor: "openai".into(), runtime: runtime.into(), available: true, engine_fallback: true }
    }
    fn probed(id: &str, at: &str) -> AccountModels {
        AccountModels { vendor: "openai".into(), source: Source::AccountApi, fetched_at: at.into(),
            attempted_at: None, error: None, http_status: None, models: vec![AccountModel::new(id, "Probed model")] }
    }

    #[test]
    fn has_account_for_codex_counts_cli_login_and_cli_use_only() {
        let engines = engines();
        let id = engines.providers["codex"].models[0].id.clone();
        let accounts = AccountModelsCache { accounts: BTreeMap::from([
            ("api-only".into(), probed(&id, "2026-12-10T00:00:00Z")),
            ("cli-key".into(), probed(&id, "2026-12-10T00:00:00Z")),
            ("env:openai".into(), probed(&id, "2026-12-10T00:00:00Z")),
        ]) };
        let rows = merge(&engines, &accounts, &[
            offering("cli:codex", "codex"), offering("env:openai", "codex"),
            offering("api-only", &managed_runtime("openai", false)),
            offering("cli-key", &managed_runtime("openai", true)),
        ]);
        let row = rows.iter().find(|r| r["provider"] == "codex" && r["id"] == id).unwrap();
        assert_eq!(row["account_count"], 3);
        assert_eq!(row["has_account"], true);
        assert_eq!(managed_runtime("xai", false), "openai_compat");
        assert_eq!(managed_runtime("xai", true), "grok");
    }

    #[test]
    fn has_account_false_without_accounts() {
        let mut cache = AccountModelsCache::default();
        cache.accounts.insert("deleted".into(), probed("gpt-deleted", "2026-12-10T00:00:00Z"));
        let rows = merge(&engines(), &cache, &[]);
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|r| r["has_account"] == false && r["account_count"] == 0));
        assert!(!rows.iter().any(|r| r["id"] == "gpt-deleted"));
    }

    #[test]
    fn merges_account_only_models_latest_source_and_unavailable_accounts() {
        let engines = engines();
        let id = engines.providers["codex"].models[0].id.clone();
        let accounts = AccountModelsCache { accounts: BTreeMap::from([
            ("older".into(), probed(&id, "2026-12-08T00:00:00Z")),
            ("newer".into(), probed(&id, "2026-12-10T00:00:00Z")),
            ("available".into(), probed("gpt-available-only", "2026-12-10T00:00:00Z")),
            ("unavailable".into(), probed("gpt-account-only", "2026-12-10T00:00:00Z")),
        ]) };
        let mut unavailable = offering("unavailable", "codex");
        unavailable.available = false;
        let rows = merge(&engines, &accounts, &[offering("older", "codex"), offering("newer", "codex"), offering("available", "codex"), unavailable]);
        let row = rows.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(row["source"], "account_api");
        assert_eq!(row["account_count"], 2);
        let only = rows.iter().find(|r| r["id"] == "gpt-account-only").unwrap();
        assert_eq!(only["has_account"], false);
        let available = rows.iter().find(|r| r["id"] == "gpt-available-only").unwrap();
        assert_eq!(available["has_account"], true);
        assert_eq!(available["account_count"], 1);
    }

    #[test]
    fn account_ids_not_exposed() {
        let rows = merge(&engines(), &AccountModelsCache::default(), &[offering("private-account-id", "codex")]);
        let json = serde_json::to_string(&rows).unwrap();
        assert!(!json.contains("private-account-id"));
        assert!(!json.contains("account_ids"));
        assert!(rows.iter().all(|r| r["tier"].is_null() && r.get("within_cap").is_none()));
    }
}
