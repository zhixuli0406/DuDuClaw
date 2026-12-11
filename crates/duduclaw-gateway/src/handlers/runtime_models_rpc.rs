//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    // ── Models ──────────────────────────────────────────────

    /// Detect which AI runtime CLIs are installed and whether Claude OAuth is
    /// available — drives the dashboard onboarding "choose your AI backend"
    /// step so we can flag detected vs. not-installed backends. Viewer-level:
    /// returns only presence booleans + subscription tier, never any secret.
    pub(crate) async fn handle_runtime_detect(&self) -> WsFrame {
        let policy = match crate::product_policy::load(&self.home_dir) {
            Ok(p) => p, Err(e) => return WsFrame::error_response("", &e),
        };
        // `which_runtime_in_home` expects the OS USER home (`~`) — its
        // candidates are `~/.bun/bin`, `~/.nvm/...`, etc. Passing
        // `self.home_dir` (`~/.duduclaw`) here made every HOME-rooted install
        // invisible; only the fixed absolute paths (Homebrew) could ever hit.
        // PATH-first so terminal-launched gateways see what the user sees.
        let user_home = std::path::PathBuf::from(duduclaw_core::platform::home_dir());

        // WP-B: one loop over `runtime_catalog` replaces five hand-written
        // `which_*` probes. Every runtime gets a boolean keyed by its catalog
        // id, plus a `runtimes` array carrying the metadata the wizard needs to
        // render a row (display name, install channel, login method, ToS note)
        // without a second RPC or a duplicated table in the web client.
        let mut flags = serde_json::Map::new();
        let mut rows: Vec<Value> = Vec::new();
        let mut claude_bin: Option<String> = None;
        // M1: the same shape as `runtime::host_detection` (installed id → path).
        let mut detected = std::collections::BTreeMap::new();
        for spec in duduclaw_core::runtime_catalog::cli_specs_for_profile(policy) {
            if policy.require_runtime(spec.id).is_err() { continue; }
            let found = crate::runtime_readiness::detect_runtime(spec.id, &user_home);
            if let Some(path) = found.as_ref() {
                detected.insert(spec.id.to_string(), path.clone());
            }
            if spec.id == "claude" {
                claude_bin = found.clone();
            }
            flags.insert(spec.id.to_string(), Value::Bool(found.is_some()));
            let cred_present = spec
                .auth
                .credential_paths
                .first()
                .map(|rel| Value::Bool(user_home.join(rel).exists()));
            let version = if spec.id == "codex" {
                if let Some(bin) = found.as_deref() {
                    crate::runtime::codex::probe_codex_version_output(bin).await
                } else { None }
            } else { None };
            let mut row = runtime_detect_row(spec, found.as_deref(), cred_present, version.as_deref());
            if crate::runtime_readiness::is_protected_linux() && found.is_none() {
                row["repair_hint"] = Value::String(crate::runtime_readiness::protected_runtime_guidance(spec.binary));
                if spec.id == "claude" {
                    row["install_command"] = Value::String("cd / && sudo -H npm install -g --prefix /usr @anthropic-ai/claude-code@<ver>".into());
                }
            }
            rows.push(row);
        }
        let (claude_oauth, claude_subscription) = detect_claude_oauth(claude_bin.as_deref()).await;

        // Use the same cache accessor as accounts_basic::cached_rotator, but
        // fail closed instead of using its best-effort fallback on read errors.
        let claude_account_ready = match crate::claude_runner::get_rotator_cached(&self.home_dir).await {
            Ok(rotator) => any_usable_claude_oauth(&rotator.status().await),
            Err(_) => false,
        };

        // Legacy key kept verbatim: the dashboard onboarding wizard and the
        // OOBE shell both read `claude_cli`, and renaming it would break both
        // for zero gain. Every other runtime is keyed by its catalog id
        // (`codex`, `grok`, … ) exactly as before.
        flags.insert("claude_cli".to_string(), Value::Bool(claude_bin.is_some()));
        flags.insert("claude_oauth".to_string(), Value::Bool(claude_oauth));
        flags.insert(
            "claude_account_ready".to_string(),
            Value::Bool(claude_account_ready),
        );
        flags.insert(
            "claude_subscription".to_string(),
            claude_subscription
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        flags.insert("runtimes".to_string(), Value::Array(rows));

        // RM-181: what this page shows as installed is what dispatch uses.
        // M1: any signed-in user may call this, so it only drops THIS home's
        // registry, only when the detection differs from what that registry
        // was built from, and at most once a minute per home.
        crate::runtime_dispatch::note_runtime_detection(&self.home_dir, &detected);

        WsFrame::ok_response("", Value::Object(flags))
    }

    /// **WP2 / D16** — install a missing AI CLI on the user's behalf so the
    /// onboarding wizard never has to say "go open a terminal".
    ///
    /// Pure dispatch: all policy (the provider→command whitelist, platform
    /// support, prerequisite checks, concurrency guard, timeout, audit trail)
    /// lives in [`crate::runtime_install`]. The only accepted parameter is
    /// `provider`; an unrecognised value is an error, never a default.
    ///
    /// Progress streams as `runtime.install.output` / `runtime.install.status`
    /// events — the same shape the one-click login uses for
    /// `auth.cli_login.*`, so the dashboard reuses its transcript component.
    ///
    /// The caller's identity is threaded into the audit trail: running an
    /// installer mutates the host, so `security_audit.jsonl` must record which
    /// admin did it rather than a generic `"system"` actor.
    pub(crate) async fn handle_runtime_install(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let provider = params
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if let Some(removed) = duduclaw_core::runtime_catalog::removed_runtime(provider) {
            return WsFrame::error_response("", &removed.refusal("runtime.install provider"));
        }
        if let Err(e) = crate::product_policy::require_runtime(&self.home_dir, provider) {
            return WsFrame::error_response("", &e);
        }
        let Some(spec) = crate::runtime_install::spec_for(provider) else {
            // Fail closed: unknown / malformed provider resolves to nothing.
            // The accepted list comes from the catalog, so it cannot go stale.
            return WsFrame::error_response(
                "",
                &format!(
                    "unsupported provider ({})",
                    duduclaw_core::runtime_catalog::id_list_pipe()
                ),
            );
        };
        let event_tx = self.event_tx.read().await.clone();
        let actor = crate::runtime_install::Actor::new(ctx.user_id.as_str(), ctx.email.as_str());
        let outcome =
            crate::runtime_install::start_install(spec, self.home_dir.clone(), actor, event_tx)
                .await;
        WsFrame::ok_response("", outcome.to_payload(spec))
    }

    /// List all available models (cloud + local GGUF files).
    ///
    /// Cloud models come from the [`crate::runtime_models`] discovery cache —
    /// probed live from each installed CLI / API on a 12h background refresh —
    /// **not** a hard-coded list. Each cloud entry carries `provider` / `source`
    /// / `fetched_at` so the UI can show "updated N ago" and flag entries whose
    /// `source` is `fallback` (live discovery failed → stale static list).
    pub(crate) async fn handle_models_list(&self) -> WsFrame {
        let cache = crate::runtime_models::load_or_refresh(&self.home_dir).await;
        self.build_models_response(&cache).await
    }

    /// Force a live re-probe of every provider, persist the cache, and return
    /// the fresh list. Manager-only at dispatch: probing providers triggers
    /// network requests and updates the shared discovery cache.
    pub(crate) async fn handle_models_refresh(&self) -> WsFrame {
        let cache = crate::runtime_models::refresh_and_save(&self.home_dir).await;
        self.build_models_response(&cache).await
    }

    /// Shared assembler: merge the deduped cloud discovery + local GGUF scan +
    /// `inference.toml` default into the `models.list` payload shape.
    pub(crate) async fn build_models_response(
        &self,
        cache: &crate::runtime_models::RuntimeModelsCache,
    ) -> WsFrame {
        // Cloud models: deduped across providers, each tagged provider/source/
        // fetched_at. Codex sources include cli_catalog and cli_bundled; keep
        // the source on each row so consumers can label both discovery paths.
        let policy = match crate::product_policy::load(&self.home_dir) {
            Ok(p) => p, Err(e) => return WsFrame::error_response("", &e),
        };
        let mut models = crate::account_models::catalog::merged_models(&self.home_dir, cache).await;
        models.retain(|model| {
            let provider = model.get("provider").and_then(|v| v.as_str()).unwrap_or("");
            policy.require_runtime(provider).is_ok() && policy.require_provider(provider).is_ok()
                && model["vendor"].as_str().is_some_and(|vendor| policy.require_provider(vendor).is_ok())
        });

        // Local models: scan ~/.duduclaw/models/ for GGUF files
        let models_dir = self.home_dir.join("models");
        if let Ok(mut entries) = tokio::fs::read_dir(&models_dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("gguf") {
                    continue;
                }
                let name = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let size = entry.metadata().await.map(|m| m.len()).unwrap_or(0);
                let size_gb = size as f64 / (1024.0 * 1024.0 * 1024.0);
                models.push(json!({
                    "id": format!("local:{name}"),
                    "label": format!("{name} ({size_gb:.1}GB)"),
                    "type": "local",
                    "vendor": "local", "has_account": true, "account_count": 0, "tier": null,
                    "file": name,
                    "size_bytes": size,
                }));
            }
        }

        add_output_prices(&self.home_dir, &mut models);

        // Also read default_model from inference.toml if it exists
        let inf_path = self.home_dir.join("inference.toml");
        let default_model = if let Ok(content) = tokio::fs::read_to_string(&inf_path).await {
            content
                .parse::<toml::Table>()
                .ok()
                .and_then(|t| t.get("default_model")?.as_str().map(|s| s.to_string()))
        } else {
            None
        };

        // Dashboard capabilities come from the same effort implementation used at spawn.
        let runtime_capabilities: Vec<Value> = duduclaw_core::runtime_catalog::all_ids()
            .filter(|id| policy.require_runtime(id).is_ok())
            .filter_map(|id| {
                let runtime = duduclaw_core::types::RuntimeType::parse(id)?;
                let levels: Vec<&str> = duduclaw_core::effort::Effort::ALL.iter()
                    .filter(|level| duduclaw_core::effort::Effort::ceiling_for(runtime)
                        .is_some_and(|ceiling| **level <= ceiling))
                    .map(|level| level.as_str()).collect();
                Some(json!({ "id": id, "effort_levels": levels }))
            }).collect();

        WsFrame::ok_response(
            "",
            json!({
                "models": models,
                "default_local": default_model,
                "discovered_at": cache.fetched_at,
                "brain_catalog": {
                    "runtimes": runtime_capabilities,
                    // Same limit enforced by RuntimeSection::validate_fallbacks.
                    "max_fallback_hops": 3,
                },
            }),
        )
    }
}

/// Registry rates are USD millicents per million tokens (100,000 mc = $1).
/// An unreadable override leaves prices unknown rather than advertising stale rates.
fn add_output_prices(home: &Path, models: &mut [Value]) {
    let mut registry = duduclaw_llm::ModelRegistry::vendored();
    let readable = registry.load_override(&home.join("models.toml")).is_ok();
    for model in models {
        let price = model.get("id").and_then(Value::as_str)
            .filter(|id| readable && !id.starts_with("local:"))
            .and_then(|id| registry.get(id.strip_prefix("compat:").unwrap_or(id)))
            .map(|info| json!({
                "per_million_tokens": info.output_mc as f64 / 100_000.0,
                "currency": "USD",
            }))
            .unwrap_or(Value::Null);
        model["output_price"] = price;
    }
}

#[cfg(test)]
mod output_price_tests {
    use super::*;

    #[test]
    fn model_list_output_prices_use_registry_units_and_null_for_unknown() {
        let home = tempfile::tempdir().unwrap();
        let mut models = vec![
            json!({"id": "claude-sonnet-5"}),
            json!({"id": "compat:anthropic/claude-sonnet-5"}),
            json!({"id": "unknown/model"}),
            json!({"id": "local:claude-sonnet-5"}),
            json!({"id": "unknown/claude-sonnet-5"}),
        ];
        add_output_prices(home.path(), &mut models);
        let registry = duduclaw_llm::ModelRegistry::vendored();
        let expected = registry.get("anthropic/claude-sonnet-5").unwrap().output_mc as f64 / 100_000.0;
        assert_eq!(models[0]["output_price"], json!({"per_million_tokens": expected, "currency": "USD"}));
        assert_eq!(models[1]["output_price"], models[0]["output_price"]);
        for model in &models[2..] {
            assert_eq!(model["output_price"], Value::Null);
        }
    }

    #[test]
    fn model_list_output_prices_honor_overrides_including_zero() {
        let home = tempfile::tempdir().unwrap();
        let override_path = home.path().join("models.toml");
        let mut models = vec![json!({"id": "anthropic/claude-sonnet-5"})];
        for (output_mc, expected) in [(123456, 1.23456), (0, 0.0)] {
            std::fs::write(&override_path, format!(
                "[[models]]\nid = \"claude-sonnet-5\"\nprovider = \"anthropic\"\ncontext_window = 1000\nmax_output_tokens = 100\ninput_mc = 0\noutput_mc = {output_mc}\n"
            )).unwrap();
            add_output_prices(home.path(), &mut models);
            assert_eq!(models[0]["output_price"], json!({"per_million_tokens": expected, "currency": "USD"}));
        }
        std::fs::write(&override_path, "broken [").unwrap();
        add_output_prices(home.path(), &mut models);
        assert_eq!(models[0]["output_price"], Value::Null);
    }
}

/// One `runtime.detect` row. Pure (no probing) so its shape is unit-testable.
pub(crate) fn runtime_detect_row(
    spec: &duduclaw_core::runtime_catalog::RuntimeSpec,
    found: Option<&str>,
    cred_present: Option<Value>,
    version_output: Option<&str>,
) -> Value {
    let dep = spec.deprecation;
    json!({
        "id": spec.id,
        "display_name": spec.display_name,
        "binary": spec.binary,
        "installed": found.is_some(),
        "path": found,
        "version": if spec.id == "codex" { version_output.and_then(crate::runtime::codex::display_version) } else { None },
        "minimum_version": if spec.id == "codex" { Some(crate::runtime::codex::EMPLOYEE_MINIMUM_VERSION) } else { None },
        "update_required": crate::runtime::codex::required_update(spec.id, found.is_some(), version_output),
        "install_channel": spec.install.kind(),
        "install_command": spec.install.command_display(),
        "login_method": spec.auth.login.kind(),
        "login_remote_safe": spec.auth.login.remote_safe(),
        "api_key_env": spec.auth.api_key_env,
        "credential_present": cred_present,
        "mcp": spec.mcp,
        "headless_verified": spec.verified,
        "vendor_url": spec.vendor_url,
        "tos_note": spec.auth.tos_note.map(|t| json!({
            "en": t.en, "zh-TW": t.zh_tw, "ja-JP": t.ja_jp,
        })),
        // R1 (2026-10): catalog deprecation window, so the dashboard
        // can label a saved deprecated runtime instead of offering it.
        "deprecated": dep.is_some(),
        "replacement": dep.map(|d| d.replacement),
        "remove_in": dep.map(|d| d.remove_in),
    })
}

/// Subscription readiness is independent of CLI login and API-key accounts.
fn any_usable_claude_oauth(rows: &[duduclaw_agent::account_rotator::AccountStatus]) -> bool {
    rows.iter().any(|row| {
        row.provider == "anthropic"
            && row.auth_method == "oauth"
            && row.is_healthy
            && row.auth_dead_strikes == 0
            && row.probe_failures == 0
    })
}

#[cfg(test)]
mod claude_account_ready_tests {
    use super::any_usable_claude_oauth;
    use duduclaw_agent::account_rotator::AccountStatus;

    fn healthy_oauth() -> AccountStatus {
        AccountStatus {
            provider: "anthropic".into(),
            auth_method: "oauth".into(),
            is_healthy: true,
            ..Default::default()
        }
    }

    #[test]
    fn healthy_oauth_is_ready() {
        assert!(any_usable_claude_oauth(&[healthy_oauth()]));
    }

    #[test]
    fn auth_dead_is_not_ready() {
        let row = AccountStatus {
            auth_dead_strikes: 1,
            ..healthy_oauth()
        };
        assert!(!any_usable_claude_oauth(&[row]));
    }

    #[test]
    fn probe_failure_is_not_ready() {
        let row = AccountStatus {
            probe_failures: 1,
            ..healthy_oauth()
        };
        assert!(!any_usable_claude_oauth(&[row]));
    }

    #[test]
    fn unhealthy_is_not_ready() {
        let row = AccountStatus {
            is_healthy: false,
            ..healthy_oauth()
        };
        assert!(!any_usable_claude_oauth(&[row]));
    }

    #[test]
    fn api_key_is_not_ready() {
        let row = AccountStatus {
            auth_method: "apikey".into(),
            ..healthy_oauth()
        };
        assert!(!any_usable_claude_oauth(&[row]));
    }

    #[test]
    fn other_provider_oauth_is_not_ready() {
        let row = AccountStatus {
            provider: "openai".into(),
            ..healthy_oauth()
        };
        assert!(!any_usable_claude_oauth(&[row]));
    }

    #[test]
    fn empty_pool_is_not_ready() {
        assert!(!any_usable_claude_oauth(&[]));
    }

    #[test]
    fn one_usable_account_is_enough() {
        let unhealthy = AccountStatus {
            is_healthy: false,
            ..healthy_oauth()
        };
        assert!(any_usable_claude_oauth(&[unhealthy, healthy_oauth()]));
    }
}

#[cfg(test)]
mod model_source_tests {
    #[tokio::test]
    async fn models_list_preserves_codex_catalog_source() {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::write(home.path().join("config.toml"), "[account_loading]\ninherit_host_credentials = false\n").await.unwrap();
        // The public assembler adds account metadata while preserving discovery.

        for source in ["cli_catalog", "cli_bundled", "fallback"] {
            let cache: crate::runtime_models::RuntimeModelsCache = serde_json::from_value(serde_json::json!({
                "providers": {"codex": {"models": [
                    {"id": "gpt-new", "label": "New GPT", "provider": "codex"}
                ], "source": source, "fetched_at": "now"}}, "fetched_at": "now"
            })).unwrap();
            let models = crate::account_models::catalog::merged_models(home.path(), &cache).await;
            assert_eq!(models[0]["source"], source);
            assert_eq!(models[0]["vendor"], "openai");
            assert_eq!(models[0]["has_account"], false);
            assert_eq!(models[0]["account_count"], 0);
            assert!(models[0].get("within_cap").is_none());
        }
    }
}
