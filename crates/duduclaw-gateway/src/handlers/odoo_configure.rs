//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    /// Save Odoo configuration to config.toml `[odoo]` section.
    ///
    /// Encrypts api_key/password/webhook_secret before storing.
    /// Refuses to store credentials if encryption is unavailable.
    /// Uses atomic write (temp + rename).
    pub(crate) async fn handle_odoo_configure(&self, params: Value) -> WsFrame {
        // Admin switch: the value sent with this save wins, else the stored one.
        let config_path = self.home_dir.join("config.toml");
        let original=match super::config_commit::read_text_or_empty(&config_path) {
            Ok(raw)=>raw,Err(e)=>return WsFrame::error_response("",&format!("Failed to write config: {e}")),
        };
        let config_expected_hash=super::config_commit::content_hash(&original);
        let mut table=original.parse::<toml::Table>().unwrap_or_default();
        let stored = duduclaw_odoo::OdooConfig::from_toml(&table);
        let (connection, supplied_credential) = match super::odoo_config::connection_input(&params, &stored) {
            Ok(input) => input,
            Err(error) => return WsFrame::error_response("", &error),
        };
        let reuse = match super::odoo_config::credential_admission(&table, &stored, &connection, supplied_credential) {
            Ok(reuse) => reuse,
            Err(error) => return WsFrame::error_response("", error),
        };

        // Build the [odoo] section
        let mut odoo = toml::map::Map::new();
        // This dedicated switch is changed only through its audited RPC (or
        // explicit config editing), never reset by the connection form.
        if let Some(value) = table.get("odoo").and_then(|v| v.get("member_credentials")) {
            odoo.insert("member_credentials".into(), toml::Value::Boolean(value.as_bool() == Some(true)));
        }
        odoo.insert("allow_private_network".into(), toml::Value::Boolean(connection.allow_private_network));
        for (key, value) in [("url", &connection.url), ("db", &connection.db),
            ("protocol", &connection.protocol), ("auth_method", &connection.auth_method),
            ("username", &connection.username)]
        {
            odoo.insert(key.into(), toml::Value::String(value.clone()));
        }

        let (plain_slot, selected_slot) = match connection.credential_fields() {
            Ok(fields) => fields,
            Err(error) => return WsFrame::error_response("", error),
        };
        if reuse && let Some(saved) = table.get("odoo") {
            for slot in ["api_key_enc", "password_enc"] {
                if let Some(value) = saved.get(slot).and_then(toml::Value::as_str) {
                    odoo.insert(slot.into(), toml::Value::String(value.into()));
                }
            }
        }
        let credential_to_encrypt = supplied_credential.or_else(|| {
            if !reuse || odoo.contains_key(selected_slot) { return None; }
            table.get("odoo")?.get(plain_slot)?.as_str().filter(|secret| !secret.is_empty())
        });
        if let Some(secret) = credential_to_encrypt {
            match crate::config_crypto::encrypt_value(secret, &self.home_dir) {
                Some(enc) => { odoo.insert(selected_slot.into(), toml::Value::String(enc)); }
                None => return WsFrame::error_response("", "Could not encrypt Odoo credential"),
            }
        }

        // Polling config
        odoo.insert(
            "poll_enabled".into(),
            toml::Value::Boolean(
                params
                    .get("poll_enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            ),
        );
        odoo.insert(
            "poll_interval_seconds".into(),
            toml::Value::Integer(
                params
                    .get("poll_interval_seconds")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(300)
                    .clamp(60, 86400),
            ),
        );
        if let Some(models) = params.get("poll_models").and_then(|v| v.as_array()) {
            let arr: Vec<toml::Value> = models
                .iter()
                .take(50) // cap at 50 models to prevent oversized config
                .filter_map(|v| {
                    v.as_str()
                        .filter(|s| Self::is_valid_odoo_model(s))
                        .map(|s| toml::Value::String(s.into()))
                })
                .collect();
            odoo.insert("poll_models".into(), toml::Value::Array(arr));
        }

        // Global unblock list: models the operator explicitly releases from the
        // built-in security block list (per-agent [odoo].unblock_models still
        // overrides). Absent param preserves the stored list so older dashboard
        // builds can't silently wipe it.
        if let Some(models) = params.get("unblock_models").and_then(|v| v.as_array()) {
            let arr: Vec<toml::Value> = models
                .iter()
                .take(50)
                .filter_map(|v| {
                    v.as_str()
                        .filter(|s| Self::is_valid_odoo_model(s))
                        .map(|s| toml::Value::String(s.into()))
                })
                .collect();
            odoo.insert("unblock_models".into(), toml::Value::Array(arr));
        } else if let Some(existing) = table
            .get("odoo")
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("unblock_models"))
        {
            odoo.insert("unblock_models".into(), existing.clone());
        }

        // Webhook config
        odoo.insert(
            "webhook_enabled".into(),
            toml::Value::Boolean(
                params
                    .get("webhook_enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            ),
        );
        if let Some(secret) = params
            .get("webhook_secret")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            match crate::config_crypto::encrypt_value(secret, &self.home_dir) {
                Some(enc) => {
                    odoo.insert("webhook_secret_enc".into(), toml::Value::String(enc));
                }
                None => {
                    return WsFrame::error_response(
                        "",
                        "Could not encrypt webhook secret — keyfile write failed (disk full or permission denied). See gateway log.",
                    );
                }
            }
        } else {
            // Preserve existing webhook secret
            if let Some(existing) = table
                .get("odoo")
                .and_then(|v| v.as_table())
                .and_then(|t| t.get("webhook_secret_enc"))
                .and_then(|v| v.as_str())
            {
                odoo.insert(
                    "webhook_secret_enc".into(),
                    toml::Value::String(existing.into()),
                );
            }
        }

        // Feature toggles
        for feature in &[
            "features_crm",
            "features_sale",
            "features_inventory",
            "features_accounting",
            "features_project",
            "features_hr",
        ] {
            if let Some(v) = params.get(*feature).and_then(|v| v.as_bool()) {
                odoo.insert((*feature).into(), toml::Value::Boolean(v));
            }
        }

        table.insert("odoo".into(), toml::Value::Table(odoo));

        // Atomic write: temp + rename
        if let Err(e)=super::config_commit::commit_table_locked(&config_path,config_expected_hash,&table).await {
            return WsFrame::error_response("",&format!("Failed to write config: {e}"));
        }

        // The gateway periodic worker prepares every effective saved identity.
        info!("odoo.configure completed");
        WsFrame::ok_response("", json!({ "success": true }))
    }
}
