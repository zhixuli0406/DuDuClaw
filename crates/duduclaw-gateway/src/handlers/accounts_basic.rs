//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    // ── Accounts ─────────────────────────────────────────────

    pub(crate) async fn handle_accounts_list(&self) -> WsFrame {
        let rotator = self.cached_rotator().await;
        let accounts = rotator.status().await;
        let mut accounts_json: Vec<Value> = accounts.iter().map(account_status_to_json).collect();
        self.attach_account_models(&mut accounts_json).await;
        WsFrame::ok_response("", json!({ "accounts": accounts_json }))
    }

    pub(crate) async fn handle_accounts_refresh_models(&self, params: Value) -> WsFrame {
        let only = match params.get("account_id") {
            None => None,
            Some(value) => match value.as_str().filter(|id| !id.is_empty()) {
                Some(id) => Some(id),
                None => return WsFrame::error_response("", "'account_id' must be a nonempty string"),
            },
        };
        match crate::account_models::refresh(&self.home_dir, only).await {
            Ok(cache) => WsFrame::ok_response("", json!({ "accounts": cache.accounts })),
            Err(error) => WsFrame::error_response("", error),
        }
    }

    async fn attach_account_models(&self, rows: &mut Vec<Value>) {
        let cache = crate::account_models::store::load_cache(&self.home_dir).await.unwrap_or_default();
        let settings = crate::account_models::probe_settings(&self.home_dir).await;
        for row in rows.iter_mut() {
            let id = row["id"].as_str().unwrap_or("").to_owned();
            let vendor = crate::account_models::vendor_for_account(row["provider"].as_str().unwrap_or("anthropic")).to_owned();
            row["vendor"] = json!(vendor);
            row["probe_models"] = json!(settings.get(&id).copied().unwrap_or(true));
            if let Some(models) = cache.accounts.get(&id).filter(|entry| entry.vendor == vendor) {
                row["models"] = json!(models.models);
                row["probe"] = json!({ "source": models.source, "fetched_at": models.fetched_at,
                    "attempted_at": models.attempted_at, "error": models.error, "http_status": models.http_status });
            }
        }
        for (id, models) in &cache.accounts {
            let Some((kind, _)) = id.split_once(':') else { continue; };
            if !matches!(kind, "cli" | "env") || rows.iter().any(|row| row["id"].as_str() == Some(id)) { continue; }
            rows.push(json!({ "id": id, "provider": models.vendor, "vendor": models.vendor, "read_only": true,
                "auth_method": if kind == "cli" { "oauth" } else { "apikey" },
                "models": models.models, "probe": { "source": models.source, "fetched_at": models.fetched_at,
                    "attempted_at": models.attempted_at, "error": models.error, "http_status": models.http_status } }));
        }
    }

    /// `accounts.cli_credentials` — see the dispatch comment. Presence + mtime
    /// only; never reads credential content.
    pub(crate) async fn handle_accounts_cli_credentials(&self) -> WsFrame {
        let credentials: Vec<Value> = crate::cli_auth::cli_credential_statuses()
            .into_iter()
            .map(|c| {
                json!({
                    "runtime": c.runtime.as_str(),
                    "store": c.store,
                    "installed": c.installed,
                    "present": c.present,
                    "modified_at": c.modified_epoch,
                })
            })
            .collect();
        WsFrame::ok_response("", json!({ "credentials": credentials }))
    }

    pub(crate) async fn handle_budget_summary(&self) -> WsFrame {
        let rotator = self.cached_rotator().await;
        let accounts = rotator.status().await;
        let total_budget: u64 = accounts.iter()
            .filter(|a| a.auth_method == "apikey" && a.monthly_budget_cents != u64::MAX)
            .fold(0u64, |total, a| total.saturating_add(a.monthly_budget_cents));

        let total_spent = accounts.iter().fold(0u64, |total, a| total.saturating_add(a.spent_this_month));

        // WP-A: use the same row shape as `accounts.list` (`account_status_to_json`)
        // instead of a second, narrower hand-rolled subset — the dashboard's
        // `AccountInfo` type already declared `provider`/`label`/`email`/
        // `subscription`/`total_requests`/`is_available`/`expires_at`/
        // `days_until_expiry`, but this RPC (the one `AccountsPage` actually
        // calls for its account cards) never sent them, so they always read
        // as `undefined` at runtime. Widening this to the full row fixes that
        // latent gap for free and lets `provider` reach the accounts table.
        let mut accounts_json: Vec<Value> = accounts.iter().map(account_status_to_json).collect();
        self.attach_account_models(&mut accounts_json).await;

        WsFrame::ok_response(
            "",
            json!({
                "total_budget_cents": total_budget,
                "total_spent_cents": total_spent,
                "accounts": accounts_json,
            }),
        )
    }

    pub(crate) async fn handle_accounts_rotate(&self, _params: Value) -> WsFrame {
        let rotator = self.cached_rotator().await;
        match rotator.select().await {
            Some(selected) => WsFrame::ok_response(
                "",
                json!({
                    "success": true,
                    "selected_account": selected.id,
                    "strategy": "configured",
                    "message": format!("Rotated to account '{}'", duduclaw_agent::account_rotator::account_log_id(&selected.id)),
                }),
            ),
            None => WsFrame::error_response("", "No available accounts for rotation"),
        }
    }

    pub(crate) async fn handle_accounts_health(&self) -> WsFrame {
        let rotator = self.cached_rotator().await;
        let accounts = rotator.status().await;
        let healthy_count = accounts.iter().filter(|a| a.is_healthy).count();
        let status = if accounts.is_empty() {
            "no_accounts"
        } else if healthy_count == accounts.len() {
            "healthy"
        } else if healthy_count > 0 {
            "degraded"
        } else {
            "unhealthy"
        };

        let accounts_json: Vec<Value> = accounts
            .iter()
            .map(|a| {
                json!({
                    "id": a.id,
                    "healthy": a.is_healthy,
                    "available": a.is_available,
                    "spent": a.spent_this_month,
                    "budget": a.monthly_budget_cents,
                    "requests": a.total_requests,
                })
            })
            .collect();

        WsFrame::ok_response(
            "",
            json!({
                "status": status,
                "healthy_count": healthy_count,
                "total_count": accounts.len(),
                "accounts": accounts_json,
            }),
        )
    }

    /// Get or create a cached rotator (uses the same static cache as claude_runner).
    pub(crate) async fn cached_rotator(
        &self,
    ) -> std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator> {
        // Reuse the global cache from claude_runner to avoid redundant disk reads
        match crate::claude_runner::get_rotator_cached(&self.home_dir).await {
            Ok(r) => r,
            Err(_) => {
                // Fallback: create a fresh one
                let config_content = tokio::fs::read_to_string(self.home_dir.join("config.toml"))
                    .await
                    .unwrap_or_default();
                let config_table: toml::Table = config_content.parse().unwrap_or_default();
                let rotator = duduclaw_agent::account_rotator::create_from_config(&config_table);
                let _ = rotator.load_from_config(&self.home_dir).await;
                crate::cost_telemetry::seed_account_spend(&rotator, &self.home_dir).await;
                std::sync::Arc::new(rotator)
            }
        }
    }

    /// Real month-to-date spend in **cents** across all agents, sourced from
    /// `CostTelemetry` (the persistent SQLite ledger).
    pub(crate) async fn telemetry_spent_cents_total(&self) -> u64 {
        let Some(telemetry) = crate::cost_telemetry::get_telemetry() else {
            return 0;
        };
        match telemetry.summary_global(hours_since_month_start()).await {
            // `cost_millicents` is a misnomer — `estimated_cost_millicents()`
            // produces whole CENTS (e.g. 1M output tokens @ $15/M → 1500 = $15.00),
            // so this value is already in cents. No scaling.
            Ok(summary) => summary.total_cost_millicents,
            Err(_) => 0,
        }
    }

    /// Real month-to-date spend in **cents** for a single agent, from
    /// `CostTelemetry`. See [`Self::telemetry_spent_cents_total`] for why this
    /// is preferred over the rotator counter.
    pub(crate) async fn telemetry_spent_cents_for_agent(&self, agent_id: &str) -> u64 {
        let Some(telemetry) = crate::cost_telemetry::get_telemetry() else {
            return 0;
        };
        match telemetry
            .summary_by_agent(agent_id, hours_since_month_start())
            .await
        {
            // Already in cents — see `telemetry_spent_cents_total`.
            Ok(agent) => agent.summary.total_cost_millicents,
            Err(_) => 0,
        }
    }
}
