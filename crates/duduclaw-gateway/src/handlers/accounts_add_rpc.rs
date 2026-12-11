//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

fn account_table_for_edit(path: &Path) -> Result<(toml::Table, String), String> {
    let text = super::config_commit::read_text_or_empty(path)?;
    let table = if text.trim().is_empty() {
        toml::Table::new()
    } else {
        text.parse::<toml::Table>()
            .map_err(|e| format!("Invalid config.toml; refusing account edit: {e}"))?
    };
    Ok((table, super::config_commit::content_hash(&text)))
}

/// TOML stores signed integers; reject overflow rather than wrapping a cap.
fn account_budget_param(value: Option<&Value>) -> Result<Option<u64>, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().filter(|n| *n <= i64::MAX as u64).map(Some)
            .ok_or("'monthly_budget_cents' must be a non-negative integer or null"),
    }
}

#[derive(Clone)]
pub(crate) struct CredentialWriteGuard {
    home: PathBuf,
    user_id: String,
    legacy_admin_authenticated: bool,
}

impl CredentialWriteGuard {
    pub(crate) fn new(home: &Path, ctx: &UserContext, conn: crate::power_local::RpcConnInfo) -> Self {
        Self {
            home: home.to_path_buf(),
            user_id: ctx.user_id.clone(),
            legacy_admin_authenticated: conn.legacy_admin_authenticated,
        }
    }

    pub(crate) fn verify_admin(&self) -> Result<(), String> {
        if self.user_id == "system" && self.legacy_admin_authenticated {
            return Ok(());
        }
        let live = crate::review_evidence::audience::trusted_dashboard_principal(&self.home, &self.user_id)
            .map_err(|_| "permission denied".to_string())?;
        if live.is_admin() { Ok(()) } else { Err("permission denied".to_string()) }
    }
}

async fn commit_account_edit(
    path: &Path,
    hash: String,
    table: &toml::Table,
    guard: Option<CredentialWriteGuard>,
) -> Result<(), String> {
    if let Some(guard) = guard {
        let before = super::config_commit::read_text_or_empty(path)?;
        let old = before.parse::<toml::Table>().unwrap_or_default();
        let verify = guard.clone();
        super::config_commit::commit_table_locked_with_guard(path, hash, table, move || verify.verify_admin()).await?;
        let rows = |table: &toml::Table| -> Vec<toml::Table> {
            table.get("accounts").and_then(|v| v.as_array()).into_iter().flatten()
                .filter_map(|v| v.as_table().cloned()).collect()
        };
        let old_rows = rows(&old);
        let cli_flag = |row: &toml::Table| row.get("cli_use").and_then(|v| v.as_bool()).unwrap_or(false);
        for row in rows(table) {
            let id = row.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let previous = old_rows.iter().find(|r| r.get("id") == row.get("id"));
            if previous.and_then(|r| r.get("base_url")) != row.get("base_url")
                || previous.and_then(|r| r.get("allow_private_network")) != row.get("allow_private_network") {
                let host = |value: Option<&toml::Value>| value.and_then(|v| v.as_str())
                    .and_then(|s| reqwest::Url::parse(s).ok()).and_then(|u| u.host_str().map(str::to_owned));
                let details = json!({"account_id": id,
                    "old_host": host(previous.and_then(|r| r.get("base_url"))), "new_host": host(row.get("base_url")),
                    "allow_private_network": row.get("allow_private_network").and_then(|v| v.as_bool()).unwrap_or(false)});
                duduclaw_auth::UserDb::new(&guard.home.join("users.db"))
                    .and_then(|db| db.log_action(Some(&guard.user_id), "account_base_url_changed", Some(id), Some(&details.to_string()), None))
                    .map_err(|_| "帳號已儲存，但端點變更稽核寫入失敗".to_string())?;
            }
            let old_cli = previous.map(cli_flag).unwrap_or(false);
            let new_cli = cli_flag(&row);
            if !id.is_empty() && old_cli != new_cli {
                let details = json!({"account_id": id, "old": old_cli, "new": new_cli});
                duduclaw_auth::UserDb::new(&guard.home.join("users.db"))
                    .and_then(|db| db.log_action(Some(&guard.user_id), "account_cli_use_changed", Some(id), Some(&details.to_string()), None))
                    .map_err(|_| "帳號已儲存，但 CLI 使用變更稽核寫入失敗".to_string())?;
            }
        }
        Ok(())
    } else {
        super::config_commit::commit_table_locked(path, hash, table).await
    }
}

async fn validate_endpoint_for_save(account: &toml::Table) -> Result<(), String> {
    duduclaw_agent::account_rotator::validate_cli_use_config(account)?;
    duduclaw_core::base_url_policy::validate_account_endpoint(account).map_err(str::to_owned)?;
    if let Some(base) = account.get("base_url").and_then(|v| v.as_str()) {
        let allow = account.get("allow_private_network").and_then(|v| v.as_bool()).unwrap_or(false);
        duduclaw_core::base_url_policy::validate_resolved_base_url(base, allow).await.map_err(str::to_owned)?;
    }
    Ok(())
}

fn apply_endpoint_fields(account: &mut toml::Table, params: &Value) -> Result<(), String> {
    if let Some(value) = params.get("cli_use") {
        account.insert("cli_use".into(), toml::Value::Boolean(
            value.as_bool().ok_or("cli_use must be a boolean")?));
    }
    if let Some(value) = params.get("base_url") {
        let raw = value.as_str().ok_or("base_url must be a string")?.trim();
        if raw.is_empty() { account.remove("base_url"); }
        else { account.insert("base_url".into(), toml::Value::String(raw.into())); }
    }
    if let Some(value) = params.get("allow_private_network") {
        account.insert("allow_private_network".into(), toml::Value::Boolean(
            value.as_bool().ok_or("allow_private_network must be a boolean")?));
    }
    Ok(())
}

impl MethodHandler {
    /// Add a new account to config.toml [[accounts]] array.
    ///
    /// Encrypts the API key before storing. Supports `api_key` and `oauth` types.
    ///
    /// WP-A: accepts an optional `provider` (one of
    /// `duduclaw_core::provider_env::KNOWN_PROVIDER_IDS`; defaults to
    /// `"anthropic"` for back-compat with every pre-WP-A caller). An unknown
    /// provider id is rejected fail-closed rather than silently accepted —
    /// `resolve_env_key`/`select_for_provider` would otherwise treat it as a
    /// pool nothing ever selects, a confusing way to fail.
    pub(crate) async fn handle_accounts_add(&self, params: Value) -> WsFrame {
        self.handle_accounts_add_with_probe_base_guard(
            params,
            duduclaw_agent::credential_probe::ANTHROPIC_API_BASE,
            None,
        )
        .await
    }

    pub(crate) async fn handle_accounts_add_authorized(
        &self,
        params: Value,
        ctx: &UserContext,
        conn: crate::power_local::RpcConnInfo,
    ) -> WsFrame {
        self.handle_accounts_add_with_probe_base_guard(
            params,
            duduclaw_agent::credential_probe::ANTHROPIC_API_BASE,
            Some(CredentialWriteGuard::new(&self.home_dir, ctx, conn)),
        ).await
    }

    /// `accounts.add` with an injectable probe base URL (D6).
    ///
    /// Production always calls this with the real Anthropic API base via
    /// [`handle_accounts_add`](Self::handle_accounts_add); tests point it at a
    /// local listener so write-time verification is exercised without a
    /// network round-trip (and without ever sending a fixture "secret"
    /// anywhere).
    pub(crate) async fn handle_accounts_add_with_probe_base(
        &self,
        params: Value,
        probe_base: &str,
    ) -> WsFrame {
        self.handle_accounts_add_with_probe_base_guard(params, probe_base, None).await
    }

    pub(crate) async fn handle_accounts_add_with_probe_base_guard(
        &self,
        params: Value,
        probe_base: &str,
        guard: Option<CredentialWriteGuard>,
    ) -> WsFrame {
        if let Some(guard) = &guard {
            if let Err(e) = guard.verify_admin() { return WsFrame::error_response("", &e); }
        }
        let id = match params.get("id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id,
            _ => return WsFrame::error_response("", "Missing 'id' parameter"),
        };
        let auth_type = params
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("api_key");
        if auth_type != "api_key" && auth_type != "oauth" {
            return WsFrame::error_response(
                "",
                &format!("Invalid 'type' parameter '{auth_type}' (must be 'api_key' or 'oauth')"),
            );
        }
        let provider = params
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("anthropic");
        if let Err(e) = crate::product_policy::require_provider(&self.home_dir, provider) {
            return WsFrame::error_response("", &e);
        }
        if !duduclaw_core::provider_env::KNOWN_PROVIDER_IDS.contains(&provider) {
            return WsFrame::error_response(
                "",
                &format!(
                    "Unknown 'provider' parameter '{provider}' (must be one of: {})",
                    duduclaw_core::provider_env::KNOWN_PROVIDER_IDS.join(", ")
                ),
            );
        }
        let mut endpoint = toml::Table::new();
        endpoint.insert("provider".into(), toml::Value::String(provider.into()));
        endpoint.insert("type".into(), toml::Value::String(auth_type.into()));
        if let Some(label) = params.get("label") {
            let Some(label) = label.as_str() else { return WsFrame::error_response("", "label must be a string"); };
            endpoint.insert("label".into(), toml::Value::String(label.trim().into()));
        }
        if let Err(e) = apply_endpoint_fields(&mut endpoint, &params) {
            return WsFrame::error_response("", &e);
        }
        if let Err(e) = validate_endpoint_for_save(&endpoint).await {
            return WsFrame::error_response("", &e);
        }
        let key = match params.get("key").and_then(|v| v.as_str()) {
            Some(k) if !k.trim().is_empty() => k,
            _ => return WsFrame::error_response("", "Missing 'key' parameter"),
        };
        let probe_models = match params.get("probe_models") {
            None => true,
            Some(value) => match value.as_bool() {
                Some(enabled) => enabled,
                None => return WsFrame::error_response("", "'probe_models' must be a boolean"),
            },
        };
        let budget_value = params.get("monthly_budget_cents")
            .filter(|v| !v.as_str().is_some_and(|s| s.trim().is_empty()));
        let budget_cents = match account_budget_param(budget_value) {
            Ok(value) => value.unwrap_or(u64::MAX),
            Err(error) => return WsFrame::error_response("", error),
        };
        let priority = params.get("priority").and_then(|v| v.as_u64()).unwrap_or(1);

        let config_path = self.home_dir.join("config.toml");
        let (mut table, config_hash) = match account_table_for_edit(&config_path) {
            Ok(v) => v,
            Err(e) => return WsFrame::error_response("", &e),
        };

        // Ensure [[accounts]] array exists
        let accounts = table
            .entry("accounts")
            .or_insert_with(|| toml::Value::Array(Vec::new()));
        let arr = match accounts.as_array_mut() {
            Some(a) => a,
            None => {
                return WsFrame::error_response("", "Invalid 'accounts' section in config.toml");
            }
        };

        // Check for duplicate id
        if arr.iter().any(|a| {
            a.as_table()
                .and_then(|t| t.get("id").and_then(|v| v.as_str()))
                == Some(id)
        }) {
            return WsFrame::error_response("", &format!("Account '{id}' already exists"));
        }

        // D6 (2026-09 credential hardening): verify BEFORE persisting.
        //
        // On 2026-09-08 an operator pasted a short-lived `sk-ant-at01-` access
        // token into this form. It was accepted, encrypted, written, and every
        // scheduled job in the install failed for 18 hours. A credential the
        // dashboard has never authenticated must not be presented to the user
        // as a working account.
        //
        // Three-way outcome, mirroring `CredentialProbe`'s own honesty split:
        // a *conclusive* rejection (401/403) refuses the write; a *proven*
        // credential is saved with `verified: true`; an inconclusive probe
        // (offline install, rate-limited probe) still saves — configuring an
        // account must work without connectivity — but says so honestly with
        // `verified: false`. Non-Anthropic providers have no probe endpoint
        // here at all (D8) and report `verified: null`.
        //
        // Runs after every id/type/provider/duplicate check (a rejected call
        // still costs zero network) and before the encrypt/write.
        let verified: Option<bool> = if provider == "anthropic" {
            use duduclaw_agent::credential_probe::{
                CredentialKind, CredentialProbe, looks_like_access_token,
                probe_anthropic_credential_at,
            };
            // Shape check first: no network call can improve on knowing the
            // paste is the wrong *kind* of token (a fresh at01 authenticates
            // fine right now and dies in a few hours — probing it would
            // cheerfully return 200 and enshrine the incident).
            if auth_type == "oauth" && looks_like_access_token(key) {
                return WsFrame::error_response(
                    "",
                    "這是短效 access token（sk-ant-at01-），幾小時就會失效；請在終端執行 \
                     `claude setup-token` 取得 sk-ant-oat01- 開頭的 token 再貼上",
                );
            }
            let kind = if auth_type == "oauth" {
                CredentialKind::OAuthToken
            } else {
                CredentialKind::ApiKey
            };
            match probe_anthropic_credential_at(probe_base, kind, key).await {
                CredentialProbe::Valid => Some(true),
                CredentialProbe::InvalidCredential => {
                    return WsFrame::error_response(
                        "",
                        "憑證無效（401）：Anthropic 拒絕了這個 token/key，請確認是否貼錯或已撤銷",
                    );
                }
                CredentialProbe::OrgDisabled => {
                    return WsFrame::error_response(
                        "",
                        "此組織已停用 Claude Code 訂閱存取（403）：請改用 API key 帳號，或請組織管理員在 Anthropic 後台開啟",
                    );
                }
                // Inconclusive — says nothing about the credential, so it must
                // not block the write. `detail` is secret-redacted at the
                // source (`credential_probe::unknown_detail`).
                other => {
                    let detail = match &other {
                        CredentialProbe::Unknown(d) => d.as_str(),
                        _ => "rate limited",
                    };
                    warn!(
                        account = %duduclaw_agent::account_rotator::account_log_id(id),
                        detail,
                        "credential could not be verified (network/rate limit) — saved unverified"
                    );
                    Some(false)
                }
            }
        } else {
            None
        };

        // Encrypt the key
        let encrypted = crate::config_crypto::encrypt_value(key, &self.home_dir);

        let mut entry = build_account_entry(
            id,
            auth_type,
            provider,
            budget_cents,
            priority,
            key,
            encrypted.as_deref(),
        );
        if entry.plaintext_fallback {
            warn!(
                account = %duduclaw_agent::account_rotator::account_log_id(id),
                field = entry.key_field,
                "could not encrypt account credential (no writable keyfile) — storing it as \
                 plaintext in config.toml; run `duduclaw doctor` after fixing the keyfile"
            );
        }
        if params.get("probe_models").is_some() {
            entry.table.insert("probe_models".into(), toml::Value::Boolean(probe_models));
        }
        entry.table.extend(endpoint);
        arr.push(toml::Value::Table(entry.table));

        if let Err(e) = commit_account_edit(&config_path, config_hash, &table, guard).await {
            return WsFrame::error_response("", &e);
        }

        // Credentials doctrine P2 (WP-8A): invalidate-on-write, not the old
        // 5-minute rotator TTL — the new account is visible to the very next
        // dispatch/channel-reply call instead of up to 5 minutes later.
        crate::claude_runner::invalidate_rotator_cache().await;

        crate::account_models::schedule_refresh(self.home_dir.clone(), id.to_owned());
        info!(account = %duduclaw_agent::account_rotator::account_log_id(id), auth_type, provider, verified, "accounts.add completed");
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "id": id,
                "type": auth_type,
                "provider": provider,
                // D6: `true` = authenticated just now, `false` = saved but the
                // probe could not reach a verdict, `null` = not probe-able
                // (non-Anthropic provider). The dashboard renders all three.
                "verified": verified,
            }),
        )
    }

    /// Update the monthly budget for a specific account in config.toml.
    pub(crate) async fn handle_accounts_update_budget(&self, params: Value) -> WsFrame {
        self.handle_accounts_update_budget_guard(params, None).await
    }

    pub(crate) async fn handle_accounts_update_budget_authorized(&self, params: Value, ctx: &UserContext, conn: crate::power_local::RpcConnInfo) -> WsFrame {
        self.handle_accounts_update_budget_guard(params, Some(CredentialWriteGuard::new(&self.home_dir, ctx, conn))).await
    }

    async fn handle_accounts_update_budget_guard(&self, params: Value, guard: Option<CredentialWriteGuard>) -> WsFrame {
        let account_id = match params.get("account_id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id,
            _ => return WsFrame::error_response("", "Missing 'account_id' parameter"),
        };
        let budget_cents = match params.get("monthly_budget_cents").and_then(|v| v.as_u64()) {
            Some(v) => v,
            None => {
                return WsFrame::error_response(
                    "",
                    "Missing 'monthly_budget_cents' parameter (integer)",
                );
            }
        };

        let config_path = self.home_dir.join("config.toml");
        let (mut table, config_hash) = match account_table_for_edit(&config_path) {
            Ok(v) => v,
            Err(e) => return WsFrame::error_response("", &e),
        };

        // Find the target account in [[accounts]] array
        let accounts = match table.get_mut("accounts").and_then(|v| v.as_array_mut()) {
            Some(arr) => arr,
            None => return WsFrame::error_response("", "No [[accounts]] section in config.toml"),
        };

        let target = accounts.iter_mut().find(|a| {
            a.as_table()
                .and_then(|t| t.get("id").and_then(|v| v.as_str()))
                == Some(account_id)
        });

        match target {
            Some(account) => {
                if let Some(t) = account.as_table_mut() {
                    t.insert(
                        "monthly_budget_cents".into(),
                        toml::Value::Integer(budget_cents as i64),
                    );
                }
            }
            None => {
                return WsFrame::error_response("", &format!("Account not found: {account_id}"));
            }
        }

        if let Err(e) = commit_account_edit(&config_path, config_hash, &table, guard).await {
            return WsFrame::error_response("", &e);
        }

        // Credentials doctrine P2 (WP-8A): the cached rotator holds the whole
        // parsed [[accounts]] row including budget — invalidate so budget
        // enforcement sees the new ceiling on the next call, not up to 5
        // minutes later.
        crate::claude_runner::invalidate_rotator_cache().await;

        info!(account = %duduclaw_agent::account_rotator::account_log_id(account_id), budget_cents, "accounts.update_budget completed");
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "account_id": account_id,
                "monthly_budget_cents": budget_cents,
            }),
        )
    }

    /// `accounts.update` — general edit of a `[[accounts]]` entry (G.5).
    /// Params: `{ account_id, priority?, tags?[], profile?, email?,
    /// subscription?, label?, monthly_budget_cents?, probe_models?, base_url?,
    /// allow_private_network?, cli_use?, key? }`. A destination change requires a new key.
    /// Atomic write; endpoint validation precedes commit.
    pub(crate) async fn handle_accounts_update(&self, params: Value) -> WsFrame {
        self.handle_accounts_update_guard(params, None).await
    }

    pub(crate) async fn handle_accounts_update_authorized(&self, params: Value, ctx: &UserContext, conn: crate::power_local::RpcConnInfo) -> WsFrame {
        self.handle_accounts_update_guard(params, Some(CredentialWriteGuard::new(&self.home_dir, ctx, conn))).await
    }

    async fn handle_accounts_update_guard(&self, params: Value, guard: Option<CredentialWriteGuard>) -> WsFrame {
        if let Some(guard) = &guard {
            if let Err(e) = guard.verify_admin() { return WsFrame::error_response("", &e); }
        }
        let account_id = match params.get("account_id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return WsFrame::error_response("", "Missing 'account_id' parameter"),
        };

        let config_path = self.home_dir.join("config.toml");
        let (mut table, config_hash) = match account_table_for_edit(&config_path) {
            Ok(v) => v,
            Err(e) => return WsFrame::error_response("", &e),
        };

        let accounts = match table.get_mut("accounts").and_then(|v| v.as_array_mut()) {
            Some(arr) => arr,
            None => return WsFrame::error_response("", "No [[accounts]] section in config.toml"),
        };
        let target = accounts.iter_mut().find(|a| {
            a.as_table()
                .and_then(|t| t.get("id").and_then(|v| v.as_str()))
                == Some(account_id.as_str())
        });
        let account = match target.and_then(|a| a.as_table_mut()) {
            Some(t) => t,
            None => {
                return WsFrame::error_response("", &format!("Account not found: {account_id}"));
            }
        };

        let old_base = account.get("base_url").cloned();
        if let Err(e) = apply_endpoint_fields(account, &params) { return WsFrame::error_response("", &e); }
        let mut changes: Vec<String> = Vec::new();
        if params.get("cli_use").is_some() { changes.push("cli_use".into()); }
        if old_base.as_ref() != account.get("base_url") {
            if params.get("allow_private_network").is_none() {
                account.remove("allow_private_network");
            }
            // A destination edit never silently forwards the previous credential.
            let Some(key) = params.get("key").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else {
                return WsFrame::error_response("", "服務網址已變更，請重新輸入此端點的 API 金鑰");
            };
            let Some(encrypted) = crate::config_crypto::encrypt_value(key, &self.home_dir) else {
                return WsFrame::error_response("", "無法安全儲存金鑰");
            };
            account.remove("api_key");
            account.remove("anthropic_api_key");
            account.remove("anthropic_api_key_enc");
            account.insert("api_key_enc".into(), toml::Value::String(encrypted));
            changes.push("base_url".into());
        }
        if params.get("allow_private_network").is_some() { changes.push("allow_private_network".into()); }

        if let Some(value) = params.get("probe_models") {
            let Some(enabled) = value.as_bool() else {
                return WsFrame::error_response("", "'probe_models' must be a boolean");
            };
            account.insert("probe_models".into(), toml::Value::Boolean(enabled));
            changes.push(format!("probe_models = {enabled}"));
        }
        if let Some(v) = params.get("priority").and_then(|v| v.as_u64()) {
            account.insert("priority".into(), toml::Value::Integer(v as i64));
            changes.push(format!("priority = {v}"));
        }
        if let Some(value) = params.get("monthly_budget_cents") {
            match account_budget_param(Some(value)) {
                Ok(Some(cents)) => {
                    account.insert("monthly_budget_cents".into(), toml::Value::Integer(cents as i64));
                    changes.push(format!("monthly_budget_cents = {cents}"));
                }
                Ok(None) => {
                    account.remove("monthly_budget_cents");
                    changes.push("monthly_budget_cents = unlimited".into());
                }
                Err(error) => return WsFrame::error_response("", error),
            }
        }
        for key in &["profile", "email", "subscription", "label"] {
            if let Some(v) = params.get(*key).and_then(|v| v.as_str()) {
                account.insert((*key).into(), toml::Value::String(v.trim().into()));
                changes.push(format!("{key} = \"{}\"", v.trim()));
            }
        }
        if let Some(arr) = params.get("tags").and_then(|v| v.as_array()) {
            let tags: Vec<toml::Value> = arr
                .iter()
                .filter_map(|v| {
                    v.as_str()
                        .filter(|s| !s.is_empty())
                        .map(|s| toml::Value::String(s.into()))
                })
                .collect();
            account.insert("tags".into(), toml::Value::Array(tags.clone()));
            changes.push(format!("tags = [{} entries]", tags.len()));
        }

        if let Err(e) = validate_endpoint_for_save(account).await { return WsFrame::error_response("", &e); }
        if changes.is_empty() {
            return WsFrame::error_response(
                "",
                "No valid fields to update (priority/tags/profile/email/subscription/label/monthly_budget_cents/probe_models/cli_use)",
            );
        }

        if let Err(e) = commit_account_edit(&config_path, config_hash, &table, guard).await {
            return WsFrame::error_response("", &e);
        }

        // Credentials doctrine P2 (WP-8A): priority/tags/profile changes also
        // land in the cached rotator's parsed account list — invalidate so
        // rotation strategy reflects them on the next call.
        crate::claude_runner::invalidate_rotator_cache().await;

        crate::account_models::schedule_refresh(self.home_dir.clone(), account_id.clone());
        info!(account = %duduclaw_agent::account_rotator::account_log_id(&account_id), changed_fields = changes.len(), "accounts.update completed");
        WsFrame::ok_response(
            "",
            json!({ "success": true, "account_id": account_id, "changes": changes }),
        )
    }

    /// Remove one configured account and its stored credential. The CLI's own
    /// credential store is separate and is not affected by this RPC.
    pub(crate) async fn handle_accounts_remove(&self, params: Value) -> WsFrame {
        self.handle_accounts_remove_guard(params, None).await
    }

    pub(crate) async fn handle_accounts_remove_authorized(&self, params: Value, ctx: &UserContext, conn: crate::power_local::RpcConnInfo) -> WsFrame {
        self.handle_accounts_remove_guard(params, Some(CredentialWriteGuard::new(&self.home_dir, ctx, conn))).await
    }

    async fn handle_accounts_remove_guard(&self, params: Value, guard: Option<CredentialWriteGuard>) -> WsFrame {
        let account_id = match params.get("account_id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id,
            _ => return WsFrame::error_response("", "Missing 'account_id' parameter"),
        };
        let config_path = self.home_dir.join("config.toml");
        let (mut table, config_hash) = match account_table_for_edit(&config_path) {
            Ok(v) => v,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let Some(accounts) = table
            .get_mut("accounts")
            .and_then(toml::Value::as_array_mut)
        else {
            return WsFrame::error_response("", "No [[accounts]] section in config.toml");
        };
        let matches: Vec<usize> = accounts
            .iter()
            .enumerate()
            .filter_map(|(index, account)| {
                (account.as_table()?.get("id")?.as_str()? == account_id).then_some(index)
            })
            .collect();
        if matches.len() != 1 {
            let message = if matches.is_empty() {
                format!("Account not found: {account_id}")
            } else {
                "Duplicate account id in config.toml; resolve it before deleting".to_string()
            };
            return WsFrame::error_response("", &message);
        }
        accounts.remove(matches[0]);
        if let Err(e) = commit_account_edit(&config_path, config_hash, &table, guard).await {
            return WsFrame::error_response("", &e);
        }
        crate::claude_runner::invalidate_rotator_cache().await;
        info!(account = %duduclaw_agent::account_rotator::account_log_id(account_id), "accounts.remove completed");
        WsFrame::ok_response("", json!({ "success": true, "account_id": account_id }))
    }
}
