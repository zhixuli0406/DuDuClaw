//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    /// The owner gateway alone performs periodic, identity-isolated scans.
    pub(crate) async fn run_odoo_schema_background(&self) {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1800));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if !duduclaw_core::gateway_instance::held(&self.home_dir) { continue; }
            let _ = self.scan_effective_odoo_connections(true).await;
        }
    }

    pub(crate) async fn handle_odoo_schema_scan(&self) -> WsFrame {
        let _manual = match duduclaw_odoo::schema::claim_manual_scan(
            &self.home_dir, "default", chrono::Utc::now().timestamp(),
        ) {
            Ok(lock) => lock,
            Err(e) => return WsFrame::ok_response("", json!({"success":false,"message":e})),
        };
        WsFrame::ok_response("", self.scan_effective_odoo_connections(false).await)
    }

    /// Enumerate every employee, including inherited connections. A bad override
    /// produces an explicit failure and never falls back to another identity.
    pub(crate) async fn effective_odoo_scan_targets(&self) -> (Vec<OdooScanTarget>, Vec<Value>) {
        let global = match tokio::fs::read_to_string(self.home_dir.join("config.toml")).await
            .ok().and_then(|s| s.parse::<toml::Table>().ok()) {
            Some(table) => table,
            None => return (Vec::new(), vec![scan_failure("default", "Odoo not configured or configuration unavailable")]),
        };
        let ids: Vec<String> = self.registry.read().await.list().iter()
            .map(|a| a.config.agent.name.clone()).collect();
        let mut targets = Vec::new();
        let mut failures = Vec::new();
        for id in std::iter::once("default".to_string()).chain(ids) {
            let agent = if id == "default" { Ok(toml::Table::new()) }
                else { self.read_agent_toml_table(&id).await };
            let result: Result<OdooScanTarget, String> = async {
                let agent = agent?;
                let (cfg, over, source) = super::odoo_config::agent_connection_source(&global, &agent, None)?;
                let source = source.table();
                if !cfg.is_configured() { return Err("Odoo not configured — save the connection settings first".into()); }
                let fields = cfg.credential_fields()?;
                let credential = if let Some(reference) = source.get("odoo").and_then(|section| section.get(fields.1))
                    .and_then(toml::Value::as_str).filter(|value| value.starts_with("secret://"))
                {
                    use duduclaw_security::secret_ref::{Secret, SecretRef};
                    let config = duduclaw_security::secret_manager::SecretManagerConfig::load_from_home(&self.home_dir).await;
                    SecretRef::from_single(reference).resolve(&config, &self.home_dir).await.map(Secret::expose_owned)
                } else {
                    self.resolve_odoo_credential_fields(source, fields)
                }.ok_or("Odoo credential unavailable")?;
                Ok(OdooScanTarget {
                    employee: id.clone(), cfg, credential,
                    profile: over.as_ref().map(|o| o.profile_or_default()).unwrap_or("default").to_string(),
                    company_ids: over.as_ref().map(|o| o.company_ids.iter().map(|&id| id as i64).collect()).unwrap_or_default(),
                })
            }.await;
            match result {
                Ok(target) => targets.push(target),
                Err(e) => failures.push(scan_failure(&id, &Self::scrub_odoo_error(&e))),
            }
        }
        (targets, failures)
    }

    async fn scan_effective_odoo_connections(&self, automatic: bool) -> Value {
        let (targets, mut results) = self.effective_odoo_scan_targets().await;
        // The semaphore is shared by manual and periodic jobs in this process.
        // Connect in bounded batches, then deduplicate authenticated identities.
        // Each group also carries the visibility policy its scan is filtered
        // with (Daybreak (a)): blocked / switched-off models are never probed.
        let mut groups: std::collections::BTreeMap<String, (duduclaw_odoo::OdooConnector, duduclaw_odoo::schema::ScanPolicy, Vec<(String, String)>)> = Default::default();
        for chunk in targets.chunks(2) {
            let connect = async |target: Option<&OdooScanTarget>| {
                let target = target?;
                let _permit = duduclaw_odoo::schema::scan_semaphore().acquire().await.ok()?;
                let result = tokio::time::timeout(std::time::Duration::from_secs(60),
                    duduclaw_odoo::OdooConnector::connect(&target.cfg, &target.credential)).await
                    .map_err(|_| "Odoo connection timed out".to_string())
                    .and_then(|r| r).map(|conn| conn.with_company_ids(target.company_ids.clone()));
                let policy = duduclaw_odoo::schema::ScanPolicy::from_config(&target.cfg);
                Some((target.employee.clone(), target.profile.clone(), policy, result))
            };
            let (a, b) = tokio::join!(connect(chunk.first()), connect(chunk.get(1)));
            for (employee, label, policy, result) in [a, b].into_iter().flatten() {
                match result {
                    Ok(conn) => {
                        let identity = conn.connection_identity();
                        let profile = conn.schema_profile(&label);
                        match groups.entry(identity) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                slot.insert((conn, policy, vec![(employee.clone(), profile)]));
                            }
                            std::collections::btree_map::Entry::Occupied(mut slot) => {
                                // Members of one identity share a snapshot: keep the
                                // strictest policy so no member widens another's view.
                                let group = slot.get_mut();
                                group.1 = group.1.intersect(&policy);
                                group.2.push((employee.clone(), profile));
                            }
                        }
                    }
                    Err(e) => results.push(scan_failure(&employee, &Self::scrub_odoo_error(&e))),
                }
            }
        }
        let effective: std::collections::BTreeSet<String> = groups.values()
            .flat_map(|(conn, _, users)| std::iter::once(conn.schema_profile("default"))
                .chain(users.iter().map(|(_, p)| p.clone()))).collect();
        // If any identity is unknowable, keep old snapshots rather than deleting
        // a still-effective employee's metadata after a transient login failure.
        let can_cleanup = results.is_empty();
        let groups: Vec<_> = groups.into_values().collect();
        let mut saved = false;
        for chunk in groups.chunks(2) {
            let scan = async |group: Option<&(duduclaw_odoo::OdooConnector, duduclaw_odoo::schema::ScanPolicy, Vec<(String, String)>)>| {
                let (conn, policy, users) = group?;
                let _permit = duduclaw_odoo::schema::scan_semaphore().acquire().await.ok()?;
                let profile_key = conn.schema_profile("default");
                let profile = &profile_key;
                let outcome = if automatic {
                    duduclaw_odoo::schema::auto_scan(conn, &self.home_dir, profile, policy).await
                } else {
                    duduclaw_odoo::schema::scan_and_save(conn, &self.home_dir, profile, policy).await.map(|_| true)
                };
                let did_save = outcome.as_ref().is_ok_and(|saved| *saved);
                let mut rows = Vec::new();
                for (employee, alias) in users {
                    let result = outcome.clone().and_then(|_| {
                        if alias != profile {
                            let _lock = duduclaw_odoo::schema::acquire_scan_lock(&self.home_dir, alias)?;
                            let snapshot = duduclaw_odoo::schema::load_snapshot(&self.home_dir, profile)?
                                .ok_or("Odoo schema snapshot unavailable")?;
                            duduclaw_odoo::schema::save_snapshot(&self.home_dir, alias, &snapshot)?;
                        }
                        Ok(())
                    });
                    match result {
                        Ok(()) => rows.push(json!({"employee":employee,"status":"ok",
                            "schema":duduclaw_odoo::schema::load_scan_status(&self.home_dir, alias)})),
                        Err(e) => rows.push(scan_failure(employee, &Self::scrub_odoo_error(&e))),
                    }
                }
                Some((rows, did_save))
            };
            let (a, b) = tokio::join!(scan(chunk.first()), scan(chunk.get(1)));
            for (rows, did_save) in [a, b].into_iter().flatten() {
                saved |= did_save;
                results.extend(rows);
            }
        }
        if saved && can_cleanup {
            if let Err(e) = duduclaw_odoo::schema::cleanup_stale_profiles(&self.home_dir, &effective) {
                warn!(error=%e, "Odoo stale schema cleanup failed");
            }
        }
        let success = !results.is_empty() && results.iter().all(|r| r["status"] == "ok");
        let default = results.iter().find(|r| r["employee"] == "default");
        json!({"success":success,
            "message": if success { Value::Null } else {
                results.iter().find_map(|r| r.get("message").cloned()).unwrap_or(json!("Odoo schema scan failed"))
            },
            "schema":default.and_then(|r| r.get("schema")),
            "diff":default.and_then(|r| r.get("schema")).and_then(|s| s.get("diff")),
            "results":results})
    }

    /// An empty request tests the saved connection. A form can reuse its
    /// selected credential only while the credential scope remains unchanged.
    pub(crate) async fn handle_odoo_test(&self, params: Value) -> WsFrame {
        let config_path = self.home_dir.join("config.toml");
        let table = self.read_config_table(&config_path).await;
        let test_input = || -> Result<_, String> {
            let saved = duduclaw_odoo::OdooConfig::from_toml(&table);
            let inline = params.as_object().ok_or("Invalid Odoo connection parameters")?;
            if inline.is_empty() {
                if !saved.is_configured() {
                    return Err("Odoo not configured. Fill in the URL and database first".into());
                }
                let credential = self.resolve_odoo_credential(&table).ok_or("No Odoo credential configured")?;
                return Ok((saved, credential));
            }
            let (config, supplied) = super::odoo_config::connection_input(&params, &saved)?;
            let reuse = super::odoo_config::credential_admission(&table, &saved, &config, supplied)?;
            let credential = supplied.map(str::to_owned)
                .or_else(|| if reuse { self.resolve_odoo_credential(&table) } else { None })
                .ok_or("No Odoo credential configured. Enter the selected credential to test")?;
            Ok((config, credential))
        };
        let (odoo_cfg, credential) = match test_input() {
            Ok(input) => input,
            Err(message) => return WsFrame::ok_response("", json!({"success": false, "message": message})),
        };

        match duduclaw_odoo::OdooConnector::connect(&odoo_cfg, &credential).await {
            Ok(conn) => {
                let st = conn.status();
                WsFrame::ok_response(
                    "",
                    json!({
                        "success": true,
                        "message": format!("Connected — {} {}", st.edition, st.version),
                    }),
                )
            }
            Err(e) => {
                warn!("Odoo test connection failed");
                WsFrame::ok_response(
                    "",
                    json!({
                        "success": false,
                        "message": format!("Connection failed: {}", Self::scrub_odoo_error(&e)),
                    }),
                )
            }
        }
    }

    /// `odoo.discover_schema` — connect with the stored config, introspect the
    /// model/field schema, write a summary to the shared wiki, and return a
    /// lightweight model list to the dashboard. Metadata only — no business
    /// rows are read or returned. Honours the `.scope.toml` policy for the
    /// `odoo` namespace: a locked namespace skips the wiki write (fail-safe)
    /// but still returns the discovered models.
    pub(crate) async fn handle_odoo_discover_schema(&self, params: Value) -> WsFrame {
        let max_models = params
            .get("max_models")
            .and_then(|v| v.as_u64())
            .map(|n| (n as usize).clamp(10, 1000))
            .unwrap_or(300);

        // Build connector from the stored global config (same path as status).
        let config_path = self.home_dir.join("config.toml");
        let table = self.read_config_table(&config_path).await;
        let odoo_cfg = duduclaw_odoo::OdooConfig::from_toml(&table);
        if !odoo_cfg.is_configured() {
            return WsFrame::ok_response(
                "",
                json!({
                    "success": false,
                    "message": "Odoo not configured — fill URL and database, then save first",
                }),
            );
        }
        let credential = match self.resolve_odoo_credential(&table) {
            Some(c) if !c.is_empty() => c,
            _ => {
                return WsFrame::ok_response(
                    "",
                    json!({
                        "success": false,
                        "message": "No API key or password configured",
                    }),
                );
            }
        };

        // Both dashboard endpoints reserve the same persisted slot and hold
        // its lock through connection, metadata reads and wiki persistence.
        let _manual_scan = match duduclaw_odoo::schema::claim_manual_scan(
            &self.home_dir, "default", chrono::Utc::now().timestamp(),
        ) {
            Ok(lock) => lock,
            Err(e) => return WsFrame::ok_response("", json!({ "success": false, "message": e })),
        };

        let conn = match duduclaw_odoo::OdooConnector::connect(&odoo_cfg, &credential).await {
            Ok(c) => c,
            Err(e) => {
                warn!("Odoo discover_schema connect failed");
                return WsFrame::ok_response(
                    "",
                    json!({
                        "success": false,
                        "message": format!("Connection failed: {}", Self::scrub_odoo_error(&e)),
                    }),
                );
            }
        };

        // Also exclude automatic snapshot scans for the same connection.
        let _scan = match duduclaw_odoo::schema::acquire_scan_lock(
            &self.home_dir, &conn.schema_profile("default"),
        ) {
            Ok(lock) => lock,
            Err(e) => return WsFrame::ok_response("", json!({ "success": false, "message": e })),
        };

        // Same visibility rules as the snapshot scan: blocked / switched-off
        // models are never queried, returned or written to the wiki.
        let policy = conn.effective_scan_policy(&duduclaw_odoo::schema::ScanPolicy::from_config(&odoo_cfg));
        let mut report = match conn.introspect_schema(max_models, &policy).await {
            Ok(r) => r,
            Err(e) => {
                warn!("Odoo introspect_schema failed");
                return WsFrame::ok_response(
                    "",
                    json!({
                        "success": false,
                        "message": format!("Schema scan failed: {}", Self::scrub_odoo_error(&e)),
                    }),
                );
            }
        };

        // Defence in depth: filter again at the dashboard boundary.
        policy.retain_report(&mut report);

        // Lightweight model list for the UI (no field payload — that lives in
        // the wiki / odoo_schema_fields).
        let models: Vec<Value> = report
            .models
            .iter()
            .map(|m| {
                json!({
                    "model": m.model,
                    "name": m.name,
                    "custom": m.custom,
                    "field_count": m.field_count,
                })
            })
            .collect();

        // Write schema to the shared wiki, honouring the .scope.toml policy.
        let (wiki_written, wiki_note) = self.write_odoo_schema_wiki(&report, &policy).await;

        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "models": models,
                "invalid_models_dropped": report.invalid_models_dropped,
                "invalid_fields_dropped": report.invalid_fields_dropped,
                "total_models": report.total_models,
                "truncated": report.truncated,
                "wiki_written": wiki_written,
                "wiki_note": wiki_note,
            }),
        )
    }

    /// Persist an introspected schema to the shared wiki as two pages, both
    /// in the `deep` (search/reference-only) layer so nothing is auto-injected
    /// into an employee's context: `odoo/schema` (compact summary) and
    /// `odoo/schema-fields` (full field tables). Both renderers re-apply
    /// `policy`, so blocked / switched-off models never reach the wiki.
    /// Returns `(written, note)`. Skips the write (fail-safe) when the `odoo`
    /// namespace is locked by `.scope.toml`.
    pub(crate) async fn write_odoo_schema_wiki(
        &self, report: &duduclaw_odoo::SchemaReport, policy: &duduclaw_odoo::schema::ScanPolicy,
    ) -> (bool, String) {
        // .scope.toml policy for the `odoo` namespace.
        let scope_path = self
            .home_dir
            .join("shared")
            .join("wiki")
            .join(".scope.toml");
        if let Err(error) = check_odoo_wiki_scope(&scope_path) {
            return (false, error);
        }

        let store = duduclaw_memory::WikiStore::new_shared(&self.home_dir);
        if let Err(e) = store.ensure_scaffold() {
            return (false, format!("wiki scaffold failed: {e}"));
        }

        // Both pages are reference-only; never auto-inject Odoo metadata into
        // an employee's context.
        let summary = render_odoo_schema_summary(report, policy);
        let details = render_odoo_schema_details(report, policy);

        if let Err(e) = store.write_page("odoo/schema.md", &summary) {
            return (false, format!("wiki write failed: {e}"));
        }
        if let Err(e) = store.write_page("odoo/schema-fields.md", &details) {
            // Summary landed; report the partial state honestly.
            return (true, format!("summary written; field detail failed: {e}"));
        }
        (
            true,
            "schema pages written; odoo/schema and odoo/schema-fields are deep/reference-only".into(),
        )
    }

    /// Build a transient `OdooConfig` + credential from RPC params for the
    /// "test before save" flow. Applies the same validation rules as
    /// `handle_odoo_configure` so the test path can't be used to bypass them.
    ///
    /// Returns `(config, Some(credential))` when params include an api_key /
    /// password, or `(config, None)` when the caller wants the handler to fall
    /// back to the stored credential.
    #[cfg(test)]
    pub(crate) fn build_test_config_from_params(
        params: &Value,
        stored_allow_private: bool,
    ) -> Result<(duduclaw_odoo::OdooConfig, Option<String>), String> {
        let saved = duduclaw_odoo::OdooConfig { allow_private_network: stored_allow_private, ..Default::default() };
        let (config, credential) = super::odoo_config::connection_input(params, &saved)?;
        Ok((config, credential.map(str::to_owned)))
    }

    /// Strip identifiers that an attacker could weaponize from a connector
    /// error before forwarding it to the dashboard.
    ///
    /// The reqwest error includes the full URL (with any query string), and may
    /// echo embedded userinfo (`user:pass@host`) or `?api_key=…` query params on
    /// failure. We redact those first, then cap the length. M19: truncation
    /// alone leaked the URL/token on short errors, so scrubbing must happen
    /// regardless of length. We keep the high-level reason so the user can act.
    pub(crate) fn scrub_odoo_error(raw: &str) -> String {
        let scrubbed = scrub_secrets_from_text(raw);
        // Cap to avoid pushing megabyte HTML error pages back to the client.
        const MAX_LEN: usize = 240;
        let mut out = String::with_capacity(scrubbed.len().min(MAX_LEN));
        for ch in scrubbed.chars().take(MAX_LEN) {
            out.push(ch);
        }
        if scrubbed.chars().count() > MAX_LEN {
            out.push_str("…");
        }
        out
    }

    /// Resolve the Odoo credential from config.toml (encrypted or plaintext).
    ///
    /// Returns `None` if decryption fails — never returns raw ciphertext (CRIT-2).
    pub(crate) fn resolve_odoo_credential(&self, table: &toml::Table) -> Option<String> {
        let cfg = duduclaw_odoo::OdooConfig::from_toml(table);
        self.resolve_odoo_credential_fields(table, cfg.credential_fields().ok()?)
    }

    pub(super) fn resolve_odoo_credential_fields(&self, table: &toml::Table,
        (plain_field, enc_field): (&str, &str)) -> Option<String>
    {
        let odoo_section = table.get("odoo")?.as_table()?;
        // Try encrypted first
        let encrypted = match odoo_section.get(enc_field) {
            Some(value) => Some(value.as_str()?),
            None => None,
        };
        if let Some(enc_val) = encrypted.filter(|value| !value.is_empty()) {
            if let Some(key) = crate::config_crypto::load_keyfile_public(&self.home_dir) {
                if let Ok(engine) = duduclaw_security::crypto::CryptoEngine::new(&key) {
                    if let Ok(decrypted) = engine.decrypt_string(enc_val) {
                        return if decrypted.is_empty() { None } else { Some(decrypted) };
                    }
                }
            }
            // Decryption failed — do NOT return raw ciphertext as credential
            warn!("Failed to decrypt Odoo credential — keyfile may have changed");
            return None;
        }

        // Fallback to plaintext field (legacy / dev environments)
        let plain = odoo_section
            .get(plain_field)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        if plain.is_some() {
            warn!(
                field = plain_field,
                "Odoo credential stored in plaintext — re-save config to encrypt"
            );
        }
        plain
    }
}

/// Never serialize this target: it contains a resolved credential.
pub(crate) struct OdooScanTarget {
    pub(crate) employee: String,
    pub(crate) cfg: duduclaw_odoo::OdooConfig,
    credential: String,
    profile: String,
    company_ids: Vec<i64>,
}
fn scan_failure(employee: &str, message: &str) -> Value {
    json!({"employee":employee,"status":"failed","message":message})
}

fn check_odoo_wiki_scope(path: &Path) -> Result<(), String> {
    let policy = duduclaw_core::scope_policy::load(path).map_err(|e| e.to_string())?;
    let entry = policy.namespace("odoo").map_err(|e| e.to_string())?;
    let mode = entry.and_then(|entry| entry.get("mode")).and_then(|v| v.as_str()).unwrap_or("agent_writable");
    if mode != "agent_writable" {
        return Err(format!("wiki 'odoo' namespace is '{mode}' — schema not written"));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn rm209_odoo_writer_policy_matrix() {
    let home = tempfile::tempdir().unwrap();
    let wiki = home.path().join("shared/wiki");
    std::fs::create_dir_all(&wiki).unwrap();
    let path = wiki.join(".scope.toml");
    let allowed = || { check_odoo_wiki_scope(&path).is_ok() };
    assert!(allowed(), "missing file retains no-policy behavior");
    for raw in ["not [ valid toml", "namespaces = 42", "[namespaces.notes]\nvisible_to_departments = [7]", "[namespaces.notes]\nmode = false"] {
        std::fs::write(&path, raw).unwrap();
        assert!(!allowed(), "malformed policy must deny: {raw}");
    }
    std::fs::write(&path, "").unwrap();
    assert!(allowed(), "empty valid policy");
    std::fs::remove_file(&path).unwrap();
    let target = home.path().join("target.toml");
    std::fs::write(&target, "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &path).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&target, &path) {
        eprintln!("RM-209: skipping link cases: Windows symlink permission unavailable: {error}");
        return;
    }
    #[cfg(any(unix, windows))]
    {
        assert!(!allowed(), "valid symlink must deny");
        std::fs::remove_file(&target).unwrap();
        assert!(!allowed(), "dangling symlink must deny");
    }
}
