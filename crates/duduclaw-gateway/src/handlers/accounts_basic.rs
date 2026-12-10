//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    // ── Accounts ─────────────────────────────────────────────

    pub(crate) async fn handle_vendor_budget_set(
        &self, params: Value, ctx: &UserContext, conn: crate::power_local::RpcConnInfo,
    ) -> WsFrame {
        let guard = super::accounts_add_rpc::CredentialWriteGuard::new(&self.home_dir, ctx, conn);
        if guard.verify_admin().is_err() { return WsFrame::error_response("", "permission denied"); }
        let actor = guard.user_id.clone();
        let users_db = self.home_dir.join("users.db");
        let Some(vendor) = params.get("vendor").and_then(Value::as_str)
            .filter(|id| duduclaw_agent::account_rotator::vendor::valid_vendor(id)) else {
            return WsFrame::error_response("", "Invalid vendor");
        };
        let cents = match params.get("monthly_cents") {
            Some(Value::Null) => None,
            Some(value) => match value.as_u64().filter(|n| *n <= i64::MAX as u64) {
                Some(n) => Some(n),
                None => return WsFrame::error_response("", "Invalid monthly_cents"),
            },
            None => return WsFrame::error_response("", "monthly_cents is required (null clears the cap)"),
        };
        let path = self.home_dir.join("config.toml");
        let result = async {
            let raw = config_commit::read_text_or_empty(&path).map_err(|_| "Vendor settings unreadable")?;
            let mut table: toml::Table = raw.parse().map_err(|_| "Vendor settings unreadable")?;
            let old_cents = duduclaw_agent::account_rotator::vendor::configured_caps(&table)
                .map_err(|_| "Vendor settings unreadable")?.get(vendor).copied();
            let hash = config_commit::content_hash(&raw);
            if params.get("expected_hash").is_some_and(|v| v.as_str() != Some(hash.as_str())) {
                return Err("Settings changed; reload and retry".to_owned());
            }
            let vendors = config_commit::table_at_mut(&mut table, &["vendor_budgets"])?;
            match cents {
                Some(cents) => {
                    vendors.insert(vendor.into(), toml::Value::Table(toml::Table::from_iter([
                        ("monthly_cents".into(), toml::Value::Integer(cents as i64))
                    ])));
                }
                None => { vendors.remove(vendor); }
            }
            config_commit::commit_table_locked_with_guard(&path, hash, &table, move || guard.verify_admin()).await?;
            if old_cents != cents {
                let details = json!({"vendor": vendor, "old_cents": old_cents, "new_cents": cents});
                duduclaw_auth::UserDb::new(&users_db)
                    .and_then(|db| db.log_action(Some(&actor), "vendor_budget_changed", Some(vendor), Some(&details.to_string()), None))
                    .map_err(|_| "廠商預算已儲存，但變更稽核寫入失敗".to_string())?;
            }
            Ok(())
        }.await;
        match result {
            Ok(()) => {
                crate::claude_runner::invalidate_rotator_cache().await;
                WsFrame::ok_response("", json!({"vendor": vendor, "monthly_cents": cents}))
            }
            Err(error) if error == "廠商預算已儲存，但變更稽核寫入失敗" => WsFrame::error_response("", &error),
            Err(_) => WsFrame::error_response("", "無法儲存廠商預算，請確認權限與設定後重試。"),
        }
    }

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
        let summary = match crate::vendor_budget::summary(&self.home_dir, &accounts).await {
            Ok(summary) => summary,
            Err(_) => return WsFrame::error_response("", "廠商預算或帳本無法讀取，請通知管理員。"),
        };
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
        for account in &mut accounts_json {
            if let Some(id) = account.get("id").and_then(Value::as_str) {
                // Managed attribution is hashed; host attribution uses the
                // explicit cli:/env: ids attached by attach_account_models.
                let ledger_id = if account.get("read_only").and_then(Value::as_bool) == Some(true) {
                    id.to_owned()
                } else { duduclaw_agent::account_rotator::account_log_id(id) };
                account["tokens_this_month"] = summary.tokens_by_account.get(&ledger_id).copied().unwrap_or(0).into();
                account["month_key"] = summary.month_key.clone().into();
            }
        }
        // The page can discover an installed CLI before its model cache exists.
        let host_tokens: std::collections::BTreeMap<_, _> = summary.tokens_by_account.iter()
            .filter(|(id, _)| id.split_once(':').is_some_and(|(kind, _)| matches!(kind, "cli" | "env")))
            .map(|(id, tokens)| (id.clone(), *tokens)).collect();

        WsFrame::ok_response(
            "",
            json!({
                "vendors": summary.vendors,
                "budget_timezone": summary.budget_timezone,
                "month_key": summary.month_key,
                "host_tokens_this_month": host_tokens,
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

#[cfg(test)]
mod vendor_budget_tests {
    use super::*;

    #[tokio::test]
    async fn budget_summary_returns_account_tokens_timezone_and_zero_usage() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[account_loading]\ninherit_host_credentials = false\n[account_budget]\ntimezone = 'Asia/Taipei'\n[[accounts]]\nid = 'key'\nprovider = 'openai'\napi_key = 'fixture'\n[[accounts]]\nid = 'unused'\nprovider = 'openai'\napi_key = 'fixture'\n[[accounts]]\nid = 'subscription'\ntype = 'oauth'\nprovider = 'openai'\n").unwrap();
        std::fs::write(home.path().join("account_models.json"), json!({"accounts": {
            "cli:codex": {"vendor":"openai", "source":"cli_catalog", "fetched_at":"2026-12-10T00:00:00Z", "models":[]},
            "env:openai": {"vendor":"openai", "source":"account_api", "fetched_at":"2026-12-10T00:00:00Z", "models":[]}
        }}).to_string()).unwrap();
        let _telemetry = crate::cost_telemetry::CostTelemetry::new(&home.path().join("cost_telemetry.db")).unwrap();
        let conn = rusqlite::Connection::open(home.path().join("cost_telemetry.db")).unwrap();
        for (id, billing, tokens) in [
            (duduclaw_agent::account_rotator::account_log_id("key"), "metered", 123),
            (duduclaw_agent::account_rotator::account_log_id("subscription"), "subscription", 456),
            ("cli:codex".into(), "subscription", 789), ("env:openai".into(), "metered", 42),
        ] {
            conn.execute("INSERT INTO token_usage (agent_id, request_type, account_id, billing, vendor, input_tokens, created_at)
                VALUES ('worker', 'chat', ?1, ?2, 'openai', ?3, ?4)",
                rusqlite::params![id, billing, tokens, chrono::Utc::now().to_rfc3339()]).unwrap();
        }
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let WsFrame::Response { ok: true, payload: Some(payload), .. } = handler.handle_budget_summary().await
            else { panic!("summary should succeed"); };
        assert_eq!(payload["budget_timezone"], "Asia/Taipei");
        assert_eq!(payload["host_tokens_this_month"]["cli:codex"], 789);
        assert_eq!(payload["host_tokens_this_month"]["env:openai"], 42);
        assert_eq!(payload["host_tokens_this_month"].as_object().unwrap().len(), 2);
        let month = duduclaw_agent::account_rotator::BudgetMonth::at(chrono::Utc::now(), Some(chrono_tz::Asia::Taipei));
        assert_eq!(payload["month_key"], month.month_key);
        let rows = payload["accounts"].as_array().unwrap();
        for (id, expected) in [("key", 123), ("subscription", 456), ("unused", 0), ("cli:codex", 789), ("env:openai", 42)] {
            let row = rows.iter().find(|r| r["id"] == id).unwrap();
            assert_eq!(row["tokens_this_month"], expected, "{id}");
            assert_eq!(row["month_key"], month.month_key);
        }
        drop(conn);
        drop(_telemetry);
        std::fs::write(home.path().join("cost_telemetry.db"), "corrupt").unwrap();
        assert!(matches!(handler.handle_budget_summary().await, WsFrame::Response { ok: false, .. }));
    }

    #[tokio::test]
    async fn vendor_budget_set_is_admin_only_and_preserves_accounts() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        std::fs::write(&path, "# keep comment\n[[accounts]]\nid = 'existing'\napi_key = 'fixture'\n").unwrap();
        let db = UserDb::new(&home.path().join("users.db")).unwrap();
        let user = db.create_user("budget-admin@test.invalid", "Admin", "isolated-test-password", UserRole::Admin).unwrap();
        let admin = UserContext {
            origin: duduclaw_auth::acl::ContextOrigin::Other, member_key_id: None, credential_epoch: 0,
            user_id: user.id.clone(), email: user.email, role: UserRole::Admin,
            agent_access: Default::default(), must_change_password: false, team_access: Default::default(), acl_generation: 0,
        };
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let before = std::fs::read_to_string(&path).unwrap().parse::<toml::Table>().unwrap()["accounts"].clone();
        let method = "accounts.vendor_budget.set";
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        assert!(matches!(handler.handle(method, json!({"vendor":"openai", "monthly_cents":100}), &admin).await,
            WsFrame::Response { ok: true, .. }));
        let raw = std::fs::read_to_string(&path).unwrap();
        let table: toml::Table = raw.parse().unwrap();
        assert!(raw.contains("# keep comment"));
        assert_eq!(table["accounts"], before);
        assert_eq!(table["vendor_budgets"]["openai"]["monthly_cents"].as_integer(), Some(100));
        assert!(matches!(handler.handle(method, json!({"vendor":"openai", "monthly_cents":100}), &admin).await,
            WsFrame::Response { ok: true, .. }));
        let audit = |action_rows: Vec<duduclaw_auth::AuditEntry>| -> Vec<(Option<u64>, Option<u64>)> {
            action_rows.into_iter().map(|row| {
                assert_eq!(row.user_id.as_deref(), Some(admin.user_id.as_str()));
                assert_eq!(row.action, "vendor_budget_changed");
                assert_eq!(row.target.as_deref(), Some("openai"));
                let detail: serde_json::Value = serde_json::from_str(row.detail.as_deref().unwrap()).unwrap();
                assert_eq!(detail["vendor"], "openai");
                (detail["old_cents"].as_u64(), detail["new_cents"].as_u64())
            }).collect()
        };
        let rows = audit(db.query_audit_log(Some(&admin.user_id), Some("vendor_budget_changed"), 10).unwrap());
        assert_eq!(rows, vec![(None, Some(100))]);
        assert!(matches!(handler.handle(method, json!({"vendor":"openai", "monthly_cents":-1}), &admin).await,
            WsFrame::Response { ok: false, .. }));
        assert!(matches!(handler.handle(method, json!({"vendor":"openai", "monthly_cents":null}), &admin).await,
            WsFrame::Response { ok: true, .. }));
        let table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert!(duduclaw_agent::account_rotator::vendor::configured_caps(&table).unwrap().is_empty());
        let rows = audit(db.query_audit_log(Some(&admin.user_id), Some("vendor_budget_changed"), 10).unwrap());
        assert_eq!(rows.len(), 2);
        assert!(rows.contains(&(None, Some(100))));
        assert!(rows.contains(&(Some(100), None)));
        db.update_user(&admin.user_id, None, Some(UserRole::Manager), None).unwrap();
        let original = std::fs::read_to_string(&path).unwrap();
        assert!(matches!(handler.handle(method, json!({"vendor":"openai", "monthly_cents":1}), &admin).await,
            WsFrame::Response { ok: false, .. }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert_eq!(db.query_audit_log(Some(&admin.user_id), Some("vendor_budget_changed"), 10).unwrap().len(), 2);
    }
}
