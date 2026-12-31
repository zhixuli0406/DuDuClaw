//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

/// Config commits never trust the connection's cached role or a missing user DB.
/// The gateway token is not a database principal, but still requires a readable
/// authority database here; dashboard users also re-check status and token epoch.
pub(super) fn require_live_admin_at_commit(home: &Path, ctx: &UserContext) -> Result<(), String> {
    let db = crate::review_evidence::audience::readonly_db(&home.join("users.db"))
        .map_err(|_| "無法讀取帳號資料。")?;
    db.query_row("SELECT count(*) FROM users", [], |row| row.get::<_, i64>(0))
        .map_err(|_| "無法讀取帳號資料。")?;
    if crate::computer_use_sessions::live_ops::live_identity(home, ctx)
        .is_some_and(|live| live.is_admin()) {
        Ok(())
    } else {
        Err("需要目前的管理員權限。".into())
    }
}

impl MethodHandler {
    // ── System Config Update ─────────────────────────────────

    /// Update system-level config.toml fields (whitelist only).
    ///
    /// Only allows safe, non-sensitive fields: `log_level`, `rotation_strategy`.
    /// Uses atomic write (temp + rename) and never touches token/key fields.
    pub(crate) async fn handle_system_update_config(&self, mut params: Value, ctx: &UserContext) -> WsFrame {
        if params.as_object().is_some_and(|fields| fields.keys().any(|key|
            key.split('.').next() == Some("org_chart") || key == "member_scope")) {
            return WsFrame::error_response("", super::org_chart_settings_rpc::SETTINGS_ONLY);
        }
        if let Err(error) = super::redaction_consistency_rpc::refuse_generic_change(&params) {
            return WsFrame::error_response("", &error);
        }
        if params.as_object().is_some_and(|fields| fields.keys().any(|key| key.split('.').next() == Some("member_self_create"))) {
            return WsFrame::error_response("", super::self_create_admin_rpc::SETTINGS_ONLY);
        }
        if params.as_object().is_some_and(|fields| fields.keys().any(|key| key.split('.').next() == Some("skill_trust"))) {
            return WsFrame::error_response("", "請到「AI 團隊」頁的「自家技能來源」變更自動放行清單。");
        }
        if super::transcription_credentials_rpc::reject_generic_credentials(&mut params) {
            return WsFrame::error_response("", "請使用專用的會議轉錄憑證設定操作。");
        }
        if params.get("product").is_some() || params.get("product.profile").is_some() || params.get("product_profile").is_some() {
            return WsFrame::error_response("", "product.profile is installation-owned and read-only");
        }
        // v1.68: the contract names parameters after their TOML path and may
        // send them nested; map those onto the flat names this handler reads.
        let params = super::system_update_config_v168::normalize_legacy_aliases(params);
        if let Err(error) = crate::approval::confirm_policy::refuse_generic_change(&params) {
            return WsFrame::error_response("", &error);
        }
        if let Err(error) = super::standing_send_rpc::refuse_generic_change(&params) {
            return WsFrame::error_response("", &error);
        }
        let config_path = self.home_dir.join("config.toml");
        // Read the text (not just the table) so the commit below can refuse
        // to overwrite a file another writer changed in the meantime. A
        // present-but-unparsable file is refused outright: the previous
        // `read_config_table` fallback turned it into an empty table and the
        // save then replaced the whole config with the few keys it carried.
        let original_text = match super::config_commit::read_text_or_empty(&config_path) {
            Ok(t) => t,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let original_hash = super::config_commit::content_hash(&original_text);
        let mut table: toml::Table = match original_text.parse::<toml::Table>() {
            Ok(t) => t,
            Err(e) => {
                return WsFrame::error_response(
                    "",
                    &format!("config.toml is not valid TOML, refusing to rewrite it (fix it in the raw editor first): {e}"),
                );
            }
        };
        if let Err(error) = super::chat_admin_settings_rpc::refuse_generic_change(&table, &params) {
            return WsFrame::error_response("", &error);
        }
        let chat_admin_before = table.clone();
        let mut changes: Vec<String> = Vec::new();
        if let Some(value) = params.get("skill_ttl_days") {
            let Some(days) = value.as_i64().filter(|days| (1..=30).contains(days)) else {
                return WsFrame::error_response("", "approval.skill_ttl_days must be an integer from 1 to 30");
            };
            let Some(approval) = table.entry("approval")
                .or_insert_with(|| toml::Value::Table(toml::Table::new())).as_table_mut() else {
                return WsFrame::error_response("", "Invalid approval section");
            };
            approval.insert("skill_ttl_days".into(), toml::Value::Integer(days));
            changes.push(format!("approval.skill_ttl_days = {days}"));
        }
        if let Some(value) = params.get("transcription") {
            let live = match super::task_privacy::live_reader_context(&self.home_dir, ctx) {
                Ok(live) if live.is_admin() => live,
                _ => return WsFrame::error_response("", "只有管理員可以變更會議轉錄設定。"),
            };
            let _ = live;
            let candidate = match serde_json::from_value::<duduclaw_inference::transcription::config::TranscriptionConfig>(value.clone()) {
                Ok(candidate) => candidate,
                Err(_) => return WsFrame::error_response("", "會議轉錄設定格式錯誤。"),
            };
            if let Err(message) = candidate.validate() {
                return WsFrame::error_response("", &message);
            }
            if candidate.engine == duduclaw_inference::transcription::config::EngineKind::Gemini {
                let mut registry = duduclaw_llm::ModelRegistry::vendored();
                if registry.load_override(&self.home_dir.join("models.toml")).is_err()
                    || duduclaw_inference::transcription::config::resolve_gemini_model(&candidate, &registry).is_err() {
                    return WsFrame::error_response("", "請選擇登錄表中支援音訊轉錄的模型。");
                }
            }
            let section = match toml::Value::try_from(&candidate) {
                Ok(section) => section,
                Err(_) => return WsFrame::error_response("", "無法儲存會議轉錄設定。"),
            };
            table.insert("transcription".into(), section);
            changes.push("transcription".into());
        }
        if let Some(value) = params.get("auth.mfa_enforced").or_else(||params.get("auth").and_then(|v|v.get("mfa_enforced"))) {
            if let Err(e) = self.mfa_require_current_admin(ctx).await {
                return WsFrame::error_response("", &e);
            }
            let Some(value) = value.as_bool() else {
                return WsFrame::error_response("", "雙因素驗證設定必須是布林值。");
            };
            let Some(auth) = table.entry("auth").or_insert_with(||toml::Value::Table(toml::Table::new())).as_table_mut() else {
                return WsFrame::error_response("", "登入設定格式不正確。");
            };
            auth.insert("mfa_enforced".into(), toml::Value::Boolean(value));
            changes.push(format!("auth.mfa_enforced = {value}"));
        }
        let mut restart_required: Vec<String> = Vec::new();
        // Cleaned remote-access allowlist to hot-apply AFTER a successful write
        // (Some(..) iff the payload carried `allowed_origins`).
        let mut applied_origins: Option<Vec<String>> = None;

        // ── log_level ──
        if let Some(v) = params.get("log_level").and_then(|v| v.as_str()) {
            match v {
                "trace" | "debug" | "info" | "warn" | "error" => {
                    // `[general] log_level` is the key the CLI actually reads
                    // at startup (`read_log_level_from_config`, precedence
                    // RUST_LOG → config → default). Until 2026-09-06 this
                    // wrote `[logging] level`, which nothing reads — the
                    // dashboard reported success and the level never
                    // changed.
                    let general = table
                        .entry("general")
                        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                        .as_table_mut();
                    if let Some(general) = general {
                        general.insert("log_level".into(), toml::Value::String(v.into()));
                        changes.push(format!("general.log_level = \"{v}\""));
                    }
                }
                _ => {
                    return WsFrame::error_response(
                        "",
                        &format!("Invalid log_level '{v}'. Valid: trace, debug, info, warn, error"),
                    );
                }
            }
        }

        // ── rotation_strategy ──
        if let Some(v) = params.get("rotation_strategy").and_then(|v| v.as_str()) {
            match v {
                "priority" | "round_robin" | "least_cost" | "failover" => {
                    let rotation = table
                        .entry("rotation")
                        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                        .as_table_mut();
                    if let Some(rotation) = rotation {
                        rotation.insert("strategy".into(), toml::Value::String(v.into()));
                        changes.push(format!("rotation.strategy = \"{v}\""));
                    }
                }
                _ => {
                    return WsFrame::error_response(
                        "",
                        &format!(
                            "Invalid rotation_strategy '{v}'. Valid: priority, round_robin, least_cost, failover"
                        ),
                    );
                }
            }
        }

        // ── auto_update (Pro only) ──
        if let Some(v) = params.get("auto_update").and_then(|v| v.as_bool()) {
            let gateway = table
                .entry("gateway")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut();
            if let Some(gateway) = gateway {
                gateway.insert("auto_update".into(), toml::Value::Boolean(v));
                changes.push(format!("gateway.auto_update = {v}"));
            }
        }

        // ── G.1 [gateway] bind / port / auth_token (restart required) ──
        // bind/port/auth_token change the listening socket + admin token, which
        // are read once at gateway start — we persist + flag, never hot-apply.
        {
            let has_gw = ["bind", "port", "auth_token"]
                .iter()
                .any(|k| params.get(*k).is_some());
            if has_gw {
                let gateway = table
                    .entry("gateway")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .unwrap();
                if let Some(v) = params.get("bind").and_then(|v| v.as_str()) {
                    let v = v.trim();
                    // Fail-closed: only a literal IP is accepted (127.0.0.1 /
                    // 0.0.0.0 / custom). Rejects hostnames + injection strings.
                    if !is_valid_bind_addr(v) {
                        return WsFrame::error_response(
                            "",
                            "gateway.bind must be a valid IP address (e.g. 127.0.0.1 or 0.0.0.0)",
                        );
                    }
                    gateway.insert("bind".into(), toml::Value::String(v.into()));
                    changes.push(format!("gateway.bind = \"{v}\" (restart required)"));
                }
                if let Some(v) = params.get("port").and_then(|v| v.as_u64()) {
                    if v == 0 || v > 65535 {
                        return WsFrame::error_response("", "gateway.port must be 1-65535");
                    }
                    gateway.insert("port".into(), toml::Value::Integer(v as i64));
                    changes.push(format!("gateway.port = {v} (restart required)"));
                }
                if let Some(v) = params.get("auth_token").and_then(|v| v.as_str()) {
                    let v = v.trim();
                    // auth_token is the dashboard admin token — encrypt at rest.
                    // A placeholder (`«set»`, `***set***`, `****…`) keeps the
                    // stored token; the plaintext key is only dropped once the
                    // encrypted copy is in the same commit.
                    if super::config_commit::is_secret_placeholder(v) {
                        // untouched — leave existing value
                    } else if v.is_empty() {
                        gateway.remove("auth_token");
                        gateway.remove("auth_token_enc");
                        changes.push("gateway.auth_token cleared (restart required)".into());
                    } else if v.len() < 16 {
                        return WsFrame::error_response(
                            "",
                            "gateway.auth_token must be at least 16 characters",
                        );
                    } else if let Some(enc) = crate::config_crypto::encrypt_value(v, &self.home_dir)
                    {
                        gateway.insert("auth_token_enc".into(), toml::Value::String(enc));
                        gateway.remove("auth_token");
                        changes.push("gateway.auth_token = [ENCRYPTED] (restart required)".into());
                    } else {
                        return WsFrame::error_response("", "Failed to encrypt gateway.auth_token");
                    }
                }
            }
        }

        // ── G.1b [gateway] allowed_origins (remote-access allowlist, hot-applied) ──
        // Array of remote dashboard origins (host / host:port / full URL). Each
        // entry is cleaned via the gateway's normalize step (scheme + trailing
        // slash stripped, empties dropped); the cleaned list is persisted and,
        // on a successful write, hot-applied via `set_allowed_origins` (which
        // re-merges the DUDUCLAW_ALLOWED_ORIGINS env) — no restart needed.
        if let Some(arr) = params.get("allowed_origins").and_then(|v| v.as_array()) {
            let cleaned: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .filter_map(crate::server::normalize_origin_entry)
                .collect();
            let gateway = table
                .entry("gateway")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .unwrap();
            let toml_arr: Vec<toml::Value> = cleaned
                .iter()
                .map(|s| toml::Value::String(s.clone()))
                .collect();
            gateway.insert("allowed_origins".into(), toml::Value::Array(toml_arr));
            changes.push(format!(
                "gateway.allowed_origins = {} entr{}",
                cleaned.len(),
                if cleaned.len() == 1 { "y" } else { "ies" }
            ));
            applied_origins = Some(cleaned);
        }

        // ── G.2 [rotation] health_check_interval_seconds / cooldown_after_rate_limit_seconds ──
        {
            let has_rot = [
                "health_check_interval_seconds",
                "cooldown_after_rate_limit_seconds",
            ]
            .iter()
            .any(|k| params.get(*k).is_some());
            if has_rot {
                let rotation = table
                    .entry("rotation")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .unwrap();
                for key in &[
                    "health_check_interval_seconds",
                    "cooldown_after_rate_limit_seconds",
                ] {
                    if let Some(v) = params.get(*key).and_then(|v| v.as_u64()) {
                        if v == 0 || v > 86400 {
                            return WsFrame::error_response(
                                "",
                                &format!("rotation.{key} must be 1-86400"),
                            );
                        }
                        rotation.insert((*key).into(), toml::Value::Integer(v as i64));
                        changes.push(format!("rotation.{key} = {v}"));
                    }
                }
            }
        }

        // ── G.3 [general] name / default_agent / inference_mode / default_language / company_timezone ──
        {
            let has_gen = [
                "name",
                "default_agent",
                "inference_mode",
                "default_language",
                "company_timezone",
            ]
            .iter()
            .any(|k| params.get(*k).is_some());
            if has_gen {
                let general = table
                    .entry("general")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .unwrap();
                // Gateway display name = the mDNS instance name shown in the
                // desktop picker. Empty clears it (falls back to hostname).
                if let Some(v) = params.get("name").and_then(|v| v.as_str()) {
                    let v = v.trim();
                    if v.len() > 64 {
                        return WsFrame::error_response("", "general.name must be ≤ 64 chars");
                    }
                    if v.is_empty() {
                        general.remove("name");
                        changes.push("general.name cleared".into());
                    } else {
                        general.insert("name".into(), toml::Value::String(v.into()));
                        changes.push(format!("general.name = \"{v}\""));
                    }
                }
                if let Some(v) = params.get("default_agent").and_then(|v| v.as_str()) {
                    let v = v.trim();
                    if !v.is_empty() && !is_valid_agent_id(v) {
                        return WsFrame::error_response("", "Invalid default_agent id");
                    }
                    general.insert("default_agent".into(), toml::Value::String(v.into()));
                    changes.push(format!("general.default_agent = \"{v}\""));
                }
                if let Some(v) = params.get("inference_mode").and_then(|v| v.as_str()) {
                    match v {
                        "local" | "claude" | "hybrid" => {
                            general.insert("inference_mode".into(), toml::Value::String(v.into()));
                            changes.push(format!("general.inference_mode = \"{v}\""));
                        }
                        _ => {
                            return WsFrame::error_response(
                                "",
                                "Invalid inference_mode. Valid: local, claude, hybrid",
                            );
                        }
                    }
                }
                if let Some(value) = params.get("company_timezone") {
                    let Some(v) = value.as_str() else {
                        return WsFrame::error_response("", "general.company_timezone must be a string");
                    };
                    let v = v.trim();
                    if v.is_empty() {
                        general.remove("company_timezone");
                        changes.push("general.company_timezone cleared".into());
                    } else {
                        if v.parse::<chrono_tz::Tz>().is_err() {
                            return WsFrame::error_response("", "Invalid general.company_timezone");
                        }
                        general.insert("company_timezone".into(), toml::Value::String(v.into()));
                        changes.push(format!("general.company_timezone = \"{v}\""));
                    }
                    if general.remove("company_timezone_source").is_some() {
                        changes.push("general.company_timezone_source cleared".into());
                    }
                }
                // WP: global default reply language. Empty string clears it
                // (agent reverts to "follow the user's input language" — the
                // pre-existing behaviour). Not an enum: any BCP-47-ish tag is
                // accepted so operators aren't blocked on a code the
                // dashboard dropdown hasn't been updated to offer yet; the
                // prompt-injection side (`prompt_identity::language_instruction`)
                // degrades gracefully to the raw code for unrecognized values.
                if let Some(v) = params.get("default_language").and_then(|v| v.as_str()) {
                    let v = v.trim();
                    if v.is_empty() {
                        general.remove("default_language");
                        changes.push("general.default_language cleared".into());
                    } else {
                        general.insert("default_language".into(), toml::Value::String(v.into()));
                        changes.push(format!("general.default_language = \"{v}\""));
                    }
                }
            }
        }

        // ── G.3b [server] mdns_advertise (LAN discovery broadcast, restart required) ──
        // Read once at gateway start (server.rs) — persist + flag, never hot-apply.
        if let Some(v) = params.get("mdns_advertise").and_then(|v| v.as_bool()) {
            let server = table
                .entry("server")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .unwrap();
            server.insert("mdns_advertise".into(), toml::Value::Boolean(v));
            changes.push(format!("server.mdns_advertise = {v} (restart required)"));
        }

        // ── G.3c [skills] gap_digest_enabled (daily skill-gap digest, hot-applied) ──
        // Re-read from config.toml on every digest tick (skill_gap_digest.rs),
        // so persisting is enough — no restart, no hot-reload plumbing.
        if let Some(v) = params.get("gap_digest_enabled").and_then(|v| v.as_bool()) {
            let skills = table
                .entry("skills")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut();
            if let Some(skills) = skills {
                skills.insert("gap_digest_enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("skills.gap_digest_enabled = {v}"));
            } else {
                return WsFrame::error_response("", "Invalid [skills] section in config.toml");
            }
        }

        // ── [memory] novelty_gate (B1 write-time near-duplicate rejection) ──
        // NOT hot-applied like gap_digest_enabled above: `mcp.rs::
        // novelty_gate_enabled_from_config` is read once, when a `duduclaw
        // mcp-server` process starts (`maybe_with_semantic_embedder`), and
        // cached in that process's `SqliteMemoryEngine` for its lifetime.
        // Persisting here is still correct — a NEW MCP server process (the
        // next agent session under the default fresh-spawn CLI runtime picks
        // this up on its very next turn) reads the new value — but an
        // already-running long-lived session (PTY-pool mode) will not see
        // the change until it restarts. Flagged in `changes` so the caller
        // can surface the same "restart/new-session" honesty the dashboard
        // needs instead of implying instant effect.
        if let Some(v) = params.get("novelty_gate_enabled").and_then(|v| v.as_bool()) {
            let memory = table
                .entry("memory")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut();
            if let Some(memory) = memory {
                memory.insert("novelty_gate".into(), toml::Value::Boolean(v));
                changes.push(format!(
                    "memory.novelty_gate = {v} (applies to new sessions)"
                ));
            } else {
                return WsFrame::error_response("", "Invalid [memory] section in config.toml");
            }
        }

        // ── RM-039 [memory_privacy] (automatic-memory topic exclusions) ──
        // `{"memory_privacy": {"excluded_categories": [...], "custom_keywords":
        // {...}}}`. Each key given replaces that key; a key left out keeps its
        // current value (so toggling categories never wipes custom keywords).
        // Validated with the same rules as the raw editor (unknown category ⇒
        // refused). Read per write by every automatic memory writer, so it
        // applies on the next turn — no restart.
        if let Some(v) = params.get("memory_privacy") {
            let Some(obj) = v.as_object() else {
                return WsFrame::error_response("", "[memory_privacy] 必須是物件");
            };
            if let Some(k) = obj
                .keys()
                .find(|k| !matches!(k.as_str(), "excluded_categories" | "custom_keywords"))
            {
                return WsFrame::error_response("", &format!("[memory_privacy] 不支援的欄位：{k}"));
            }
            // Current section as written. When it does not parse, a partial
            // update would have to invent the keys it was not given — starting
            // from defaults would silently wipe the administrator's
            // custom_keywords — so it is refused. A request that supplies both
            // keys replaces the whole section and repairs it.
            let full_replace =
                obj.contains_key("excluded_categories") && obj.contains_key("custom_keywords");
            let mut cfg = match crate::memory_privacy::MemoryPrivacyConfig::from_table(&table) {
                Ok(c) => c,
                Err(_) if full_replace => crate::memory_privacy::MemoryPrivacyConfig::default(),
                Err(e) => {
                    return WsFrame::error_response(
                        "",
                        &format!(
                            "[memory_privacy] 目前的設定無法解析，為避免清除自訂關鍵字，未儲存這次變更。請先在 config.toml 修正此區段（{e}）"
                        ),
                    )
                }
            };
            if let Some(ex) = obj.get("excluded_categories") {
                match serde_json::from_value::<Vec<String>>(ex.clone()) {
                    Ok(list) => cfg.excluded_categories = list,
                    Err(_) => {
                        return WsFrame::error_response(
                            "",
                            "[memory_privacy] excluded_categories 必須是字串陣列",
                        )
                    }
                }
            }
            if let Some(ck) = obj.get("custom_keywords") {
                match serde_json::from_value::<std::collections::BTreeMap<String, Vec<String>>>(
                    ck.clone(),
                ) {
                    Ok(map) => cfg.custom_keywords = map,
                    Err(_) => {
                        return WsFrame::error_response(
                            "",
                            "[memory_privacy] custom_keywords 必須是「類別 → 字串陣列」的物件",
                        )
                    }
                }
            }
            if let Err(e) = cfg.validate() {
                return WsFrame::error_response("", &format!("[memory_privacy] {e}"));
            }
            match toml::Value::try_from(&cfg) {
                Ok(section) => {
                    table.insert(crate::memory_privacy::SECTION.into(), section);
                    changes.push(format!(
                        "memory_privacy.excluded_categories = [{}]",
                        cfg.excluded_categories.join(", ")
                    ));
                }
                Err(e) => {
                    return WsFrame::error_response(
                        "",
                        &format!("[memory_privacy] 無法寫入設定：{e}"),
                    )
                }
            }
        }

        // ── S20 [miniapp] enabled (Telegram Mini App approval screen) ──
        // Until 2026-09 `[miniapp] enabled` had no dashboard surface at all, so
        // the feature was only reachable by hand-editing `config.toml`. The
        // routes read the key per request (`miniapp::enabled`), so persisting
        // it here takes effect on the very next request — no restart.
        if let Some(v) = params.get("miniapp_enabled").and_then(|v| v.as_bool()) {
            let miniapp = table
                .entry("miniapp")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut();
            if let Some(miniapp) = miniapp {
                miniapp.insert("enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("miniapp.enabled = {v}"));
            } else {
                return WsFrame::error_response("", "Invalid [miniapp] section in config.toml");
            }
        }

        if let Some(value) = params.get("member_api_keys_enabled") {
            if let Err(e) = self.mfa_require_current_admin(ctx).await { return WsFrame::error_response("", &e); }
            let Some(enabled) = value.as_bool() else { return WsFrame::error_response("", "member_api_keys.enabled must be boolean"); };
            let Some(section) = table.entry("member_api_keys")
                .or_insert_with(|| toml::Value::Table(toml::Table::new())).as_table_mut() else {
                return WsFrame::error_response("", "Invalid [member_api_keys] section");
            };
            section.insert("enabled".into(), toml::Value::Boolean(enabled));
            changes.push(format!("member_api_keys.enabled = {enabled}"));
        }

        // ── RM-064 [external_status] enabled (external work-status query) ──
        // Read by the credential RPCs per request; the HTTP endpoint's short
        // cache is dropped once the write below commits, so persisting takes
        // effect on the next request. Turning it off keeps every issued
        // credential but refuses all of them.
        if let Some(v) = params.get("external_status_enabled").and_then(|v| v.as_bool()) {
            let section = table
                .entry("external_status")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut();
            if let Some(section) = section {
                section.insert("enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("external_status.enabled = {v}"));
            } else {
                return WsFrame::error_response("", "Invalid [external_status] section in config.toml");
            }
        }

        // ── W2-8 [notify] daily_digest / daily_digest_at (dashboard toggle) ──
        // Re-read from config.toml on every `DailyDigestScheduler` tick
        // (`notify_digest.rs::DigestConfig::from_home`), so persisting is
        // enough — no restart, no hot-reload plumbing (same posture as
        // gap_digest_enabled above). `daily_digest_at` is validated with the
        // SAME parser the scheduler itself uses (`notify_digest::parse_clock`)
        // so a malformed time is rejected here rather than silently falling
        // back to 09:00 hours later when the scheduler's own fail-open read
        // path hits it.
        {
            let has_notify = ["daily_digest", "daily_digest_at"]
                .iter()
                .any(|k| params.get(*k).is_some());
            if has_notify {
                let notify = table
                    .entry("notify")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut();
                let Some(notify) = notify else {
                    return WsFrame::error_response("", "Invalid [notify] section in config.toml");
                };
                if let Some(v) = params.get("daily_digest").and_then(|v| v.as_bool()) {
                    notify.insert("daily_digest".into(), toml::Value::Boolean(v));
                    changes.push(format!("notify.daily_digest = {v}"));
                }
                if let Some(v) = params.get("daily_digest_at").and_then(|v| v.as_str()) {
                    let v = v.trim();
                    if crate::notify_digest::parse_clock(v).is_none() {
                        return WsFrame::error_response(
                            "",
                            &format!(
                                "Invalid notify.daily_digest_at '{v}' (need \"HH:MM\", e.g. \"09:00\")"
                            ),
                        );
                    }
                    notify.insert("daily_digest_at".into(), toml::Value::String(v.into()));
                    changes.push(format!("notify.daily_digest_at = \"{v}\""));
                }
            }
        }

        // ── G.4 [logging] format (pretty/json) ──
        if let Some(v) = params.get("log_format").and_then(|v| v.as_str()) {
            match v {
                "pretty" | "json" => {
                    let logging = table
                        .entry("logging")
                        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                        .as_table_mut()
                        .unwrap();
                    logging.insert("format".into(), toml::Value::String(v.into()));
                    changes.push(format!("logging.format = \"{v}\""));
                }
                _ => return WsFrame::error_response("", "Invalid log_format. Valid: pretty, json"),
            }
        }

        // ── G.7 [secret_manager] backend / vault_addr / vault_token(→_enc) / vault_mount ──
        if let Some(sm) = params.get("secret_manager").and_then(|v| v.as_object()) {
            let section = table
                .entry("secret_manager")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .unwrap();
            if let Some(v) = sm.get("backend").and_then(|v| v.as_str()) {
                // Must match the real `SecretBackend` enum (secret_manager/mod.rs):
                // local | vault | env | onepassword | infisical. The prior list
                // ("config"/"keychain") named backends that do not exist and
                // rejected "local" (the default), so any valid selection failed.
                match v {
                    "local" | "vault" | "env" | "onepassword" | "infisical" => {
                        section.insert("backend".into(), toml::Value::String(v.into()));
                        changes.push(format!("secret_manager.backend = \"{v}\""));
                    }
                    _ => {
                        return WsFrame::error_response(
                            "",
                            "Invalid secret_manager.backend. Valid: local, vault, env, onepassword, infisical",
                        );
                    }
                }
            }
            // v1.68: every key the reader (`SecretManagerConfig`) knows is
            // accepted; anything else is refused by name instead of being
            // silently dropped while the rest of the payload saves.
            const PLAIN_KEYS: &[&str] = &[
                "vault_addr",
                "vault_mount",
                "onepassword_host",
                "onepassword_vault",
                "infisical_addr",
                "infisical_project_id",
                "infisical_environment",
            ];
            const SECRET_KEYS: &[&str] = &["vault_token", "onepassword_token", "infisical_token"];
            // A stored token only follows the address it was entered for:
            // changing the address while keeping the token (absent or a
            // placeholder) is refused, so the token is never sent to a host
            // chosen in this same edit.
            for (addr, token) in [
                ("vault_addr", "vault_token"),
                ("onepassword_host", "onepassword_token"),
                ("infisical_addr", "infisical_token"),
            ] {
                let new_addr = sm.get(addr).and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
                if new_addr.is_empty() || section.get(addr).and_then(|v| v.as_str()) == Some(new_addr) {
                    continue;
                }
                let stored_token = section.contains_key(&format!("{token}_enc")) || section.contains_key(token);
                let token_kept = sm
                    .get(token)
                    .and_then(|v| v.as_str())
                    .is_none_or(|t| super::config_commit::is_secret_placeholder(t.trim()));
                if stored_token && token_kept {
                    return WsFrame::error_response(
                        "",
                        &format!("secret_manager.{addr} changed — re-enter secret_manager.{token} for the new address"),
                    );
                }
            }
            if let Some(unknown) = sm
                .keys()
                .find(|k| k.as_str() != "backend" && !PLAIN_KEYS.contains(&k.as_str()) && !SECRET_KEYS.contains(&k.as_str()))
            {
                return WsFrame::error_response("", &format!("Unknown secret_manager key `{unknown}`"));
            }
            for key in PLAIN_KEYS {
                match sm.get(*key) {
                    None | Some(Value::Null) => {}
                    Some(Value::String(v)) => {
                        let v = v.trim();
                        if v.chars().any(char::is_control) || v.len() > 2048 {
                            return WsFrame::error_response("", &format!("secret_manager.{key} is not valid"));
                        }
                        if v.is_empty() {
                            section.remove(*key);
                            changes.push(format!("secret_manager.{key} cleared"));
                        } else {
                            section.insert((*key).into(), toml::Value::String(v.into()));
                            changes.push(format!("secret_manager.{key} = \"{v}\""));
                        }
                    }
                    Some(_) => {
                        return WsFrame::error_response("", &format!("secret_manager.{key} must be a string"));
                    }
                }
            }
            // Tokens → `<key>_enc` (G.7 / XC.5); never stored or echoed in
            // plaintext. A masked placeholder leaves the stored value alone.
            for key in SECRET_KEYS {
                let Some(raw) = sm.get(*key).filter(|v| !v.is_null()) else { continue };
                let Some(v) = raw.as_str().map(str::trim) else {
                    return WsFrame::error_response("", &format!("secret_manager.{key} must be a string"));
                };
                let enc_key = format!("{key}_enc");
                if super::config_commit::is_secret_placeholder(v) {
                    continue;
                }
                section.remove(*key);
                if v.is_empty() {
                    section.remove(&enc_key);
                    changes.push(format!("secret_manager.{key} cleared"));
                } else if let Some(enc) = crate::config_crypto::encrypt_value(v, &self.home_dir) {
                    section.insert(enc_key, toml::Value::String(enc));
                    changes.push(format!("secret_manager.{key} = [ENCRYPTED]"));
                } else {
                    return WsFrame::error_response(
                        "",
                        &format!("Failed to encrypt secret_manager.{key}"),
                    );
                }
            }
        }

        // ── v1.39 config knobs ─────────────────────────────────────────────
        // knowledge_guard / goal_loop / dispatch / memory / topology_evolution.
        // Sent as nested objects (like `secret_manager` / `voice`). Two classes:
        //   • "easy" per-use-read knobs (knowledge_guard.*, goal_loop.planner_enabled,
        //     memory.graph_embed_seed) — the consumer re-reads config.toml on every
        //     use, so the write alone takes effect; surfaced to the UI as `applied`.
        //   • "hard" startup-read knobs (goal_loop.iteration_cap_simple,
        //     dispatch.policy, topology_evolution.enabled) — a long-lived driver
        //     captured the value at boot, so we abort+respawn the driver after the
        //     write; surfaced as `hot_reloaded`.
        let mut applied_immediate = params.get("skill_ttl_days").is_some();
        let mut reload_goal_loop = false;
        let mut reload_topology = false;
        let mut reload_dispatch = false;

        // [knowledge_guard] enabled / window_secs / max_per_subject
        if let Some(kg) = params.get("knowledge_guard").and_then(|v| v.as_object()) {
            let section = table
                .entry("knowledge_guard")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .unwrap();
            if let Some(v) = kg.get("enabled").and_then(|v| v.as_bool()) {
                section.insert("enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("knowledge_guard.enabled = {v}"));
                applied_immediate = true;
            }
            if let Some(v) = kg.get("window_secs").and_then(|v| v.as_u64()) {
                if v == 0 || v > 604_800 {
                    return WsFrame::error_response(
                        "",
                        "knowledge_guard.window_secs must be 1-604800",
                    );
                }
                section.insert("window_secs".into(), toml::Value::Integer(v as i64));
                changes.push(format!("knowledge_guard.window_secs = {v}"));
                applied_immediate = true;
            }
            if let Some(v) = kg.get("max_per_subject").and_then(|v| v.as_u64()) {
                if v == 0 || v > 10_000 {
                    return WsFrame::error_response(
                        "",
                        "knowledge_guard.max_per_subject must be 1-10000",
                    );
                }
                section.insert("max_per_subject".into(), toml::Value::Integer(v as i64));
                changes.push(format!("knowledge_guard.max_per_subject = {v}"));
                applied_immediate = true;
            }
        }

        // [goal_loop] planner_enabled (easy) / iteration_cap_simple (hard) /
        // resume_on_restart (WP-E — boot-only read, neither hot-reloaded nor
        // "easy": `GoalLoopConfig::from_home` / `pause_inflight_on_restart`
        // are only consulted at gateway boot, never on a config hot-reload —
        // see `goal_loop.rs`'s own doc comment on that function. So this
        // write persists but deliberately does NOT set `applied_immediate`
        // or any `reload_*` flag, same posture as the G.1 gateway.bind/port
        // "restart required" fields above.
        if let Some(gl) = params.get("goal_loop").and_then(|v| v.as_object()) {
            let section = table
                .entry("goal_loop")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .unwrap();
            if let Some(v) = gl.get("planner_enabled").and_then(|v| v.as_bool()) {
                section.insert("planner_enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("goal_loop.planner_enabled = {v}"));
                applied_immediate = true;
            }
            if let Some(v) = gl.get("iteration_cap_simple").and_then(|v| v.as_u64()) {
                if !(1..=20).contains(&v) {
                    return WsFrame::error_response(
                        "",
                        "goal_loop.iteration_cap_simple must be 1-20",
                    );
                }
                section.insert(
                    "iteration_cap_simple".into(),
                    toml::Value::Integer(v as i64),
                );
                changes.push(format!("goal_loop.iteration_cap_simple = {v} (hot reload)"));
                reload_goal_loop = true;
            }
            // Fail-closed whitelist: exactly "auto" or "pause", nothing else
            // — an unrecognized value must be rejected at write time here,
            // not silently degrade later at `ResumeOnRestart::from_str_lenient`
            // read time (that lenient fallback exists for hand-edited
            // config.toml, not for a value this RPC itself just accepted).
            if let Some(v) = gl.get("resume_on_restart").and_then(|v| v.as_str()) {
                match v {
                    "auto" | "pause" => {
                        section.insert("resume_on_restart".into(), toml::Value::String(v.into()));
                        changes.push(format!(
                            "goal_loop.resume_on_restart = \"{v}\" (takes effect on next gateway restart)"
                        ));
                    }
                    _ => {
                        return WsFrame::error_response(
                            "",
                            "Invalid goal_loop.resume_on_restart. Valid: auto, pause",
                        );
                    }
                }
            }
        }

        // [dispatch] enabled (hard — gates the dispatch engine + goal-loop
        // driver) / policy (hard — captured by the goal-loop driver at boot)
        if let Some(dp) = params.get("dispatch").and_then(|v| v.as_object()) {
            if let Some(v) = dp.get("enabled").and_then(|v| v.as_bool()) {
                let section = table
                    .entry("dispatch")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .unwrap();
                section.insert("enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("dispatch.enabled = {v} (hot reload)"));
                reload_dispatch = true;
            }
            if let Some(v) = dp.get("policy").and_then(|v| v.as_str()) {
                // `role_team` is accepted by the reader
                // (`dispatch_policy.rs`) and was refused here until v1.68.
                match v {
                    "fixed_hierarchy" | "round_robin" | "llm_select" | "role_team" => {
                        let section = table
                            .entry("dispatch")
                            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                            .as_table_mut()
                            .unwrap();
                        section.insert("policy".into(), toml::Value::String(v.into()));
                        changes.push(format!("dispatch.policy = \"{v}\" (hot reload)"));
                        reload_goal_loop = true;
                    }
                    _ => {
                        return WsFrame::error_response(
                            "",
                            "Invalid dispatch.policy. Valid: fixed_hierarchy, round_robin, llm_select, role_team",
                        );
                    }
                }
            }
            // WP-5D judge seam: `[dispatch] judge` (easy — `review_goal_tasks`
            // re-reads it per reviewed task, exactly like `two_stage_judge`, so
            // no driver respawn is needed for the switch to take effect).
            //
            // Deliberately NOT settable here: `judge_command` /
            // `judge_timeout_secs`. Those name an executable, and this RPC is
            // reachable from the dashboard; keeping them file-only (where
            // `org_field_guard` already DENIES agent writes to
            // `<home>/config.toml`) means no dashboard or agent path can point
            // the judge seam at an arbitrary binary. Value set is enumerated
            // (`JudgeMode::from_config_str`); only `mav` and `external` may be
            // written. The values removed in v1.69.0 (`evaluator_only`,
            // `human_only` and their aliases) are refused with an end-user
            // message naming the replacement, and the stored value is left
            // untouched. An unknown value is refused too (the read path
            // additionally falls back to `mav`, the strongest verifier).
            if let Some(v) = dp.get("judge").and_then(|v| v.as_str()) {
                match crate::judge_mode::JudgeMode::from_config_str(v) {
                    Some(mode) if mode.is_removed() => {
                        warn!(
                            value = mode.as_str(),
                            "system.update_config refused a removed dispatch.judge value"
                        );
                        return WsFrame::error_response(
                            "",
                            crate::judge_mode::removed_mode_write_error(mode)
                                .unwrap_or("這個驗收方式已移除，請改選「標準驗收」。"),
                        );
                    }
                    Some(mode) => {
                        let section = table
                            .entry("dispatch")
                            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                            .as_table_mut()
                            .unwrap();
                        section.insert("judge".into(), toml::Value::String(mode.as_str().into()));
                        changes.push(format!(
                            "dispatch.judge = \"{}\" (hot reload)",
                            mode.as_str()
                        ));
                    }
                    None => {
                        return WsFrame::error_response(
                            "",
                            "Invalid dispatch.judge. Valid: mav, external",
                        );
                    }
                }
            }
        }

        // [memory] graph_embed_seed (easy — re-read on every memory RPC)
        if let Some(mem) = params.get("memory").and_then(|v| v.as_object()) {
            if let Some(v) = mem.get("graph_embed_seed").and_then(|v| v.as_bool()) {
                let section = table
                    .entry("memory")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .unwrap();
                section.insert("graph_embed_seed".into(), toml::Value::Boolean(v));
                changes.push(format!("memory.graph_embed_seed = {v}"));
                applied_immediate = true;
            }
        }

        // [topology_evolution] enabled (hard — gates the D5 driver at boot)
        if let Some(te) = params.get("topology_evolution").and_then(|v| v.as_object()) {
            if let Some(v) = te.get("enabled").and_then(|v| v.as_bool()) {
                let section = table
                    .entry("topology_evolution")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                    .as_table_mut()
                    .unwrap();
                section.insert("enabled".into(), toml::Value::Boolean(v));
                changes.push(format!("topology_evolution.enabled = {v} (hot reload)"));
                reload_topology = true;
            }
        }

        // [belief] flat_band_pct (easy — `BeliefConfig::from_db_path` re-reads
        // config.toml on every `belief::settle` call) / tick_subject_map (easy
        // — read by the autopilot tick-wake hook on every tick).
        if let Some(bl) = params.get("belief").and_then(|v| v.as_object()) {
            let section = table
                .entry("belief")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .unwrap();
            if let Some(v) = bl.get("flat_band_pct").and_then(|v| v.as_f64()) {
                if !(0.01..=10.0).contains(&v) {
                    return WsFrame::error_response("", "belief.flat_band_pct must be 0.01-10.0");
                }
                section.insert("flat_band_pct".into(), toml::Value::Float(v));
                changes.push(format!("belief.flat_band_pct = {v}"));
                applied_immediate = true;
            }
            if let Some(map) = bl.get("tick_subject_map").and_then(|v| v.as_object()) {
                if map.len() > 32 {
                    return WsFrame::error_response(
                        "",
                        "belief.tick_subject_map supports at most 32 entries",
                    );
                }
                let mut tsm_table = toml::map::Map::new();
                for (k, v) in map {
                    if k.trim().is_empty() || k.chars().count() > 64 {
                        return WsFrame::error_response(
                            "",
                            "belief.tick_subject_map keys must be non-empty and <= 64 chars",
                        );
                    }
                    let Some(v_str) = v.as_str() else {
                        return WsFrame::error_response(
                            "",
                            "belief.tick_subject_map values must be strings",
                        );
                    };
                    if v_str.trim().is_empty() || v_str.chars().count() > 64 {
                        return WsFrame::error_response(
                            "",
                            "belief.tick_subject_map values must be non-empty and <= 64 chars",
                        );
                    }
                    tsm_table.insert(k.clone(), toml::Value::String(v_str.to_string()));
                }
                section.insert("tick_subject_map".into(), toml::Value::Table(tsm_table));
                changes.push(format!("belief.tick_subject_map = {} entries", map.len()));
                applied_immediate = true;
            }
        }

        // ── v1.68 contract keys (takeover / mail / webchat / tick / files /
        // night / judge model / acp / telemetry / container.sandbox /
        // computer_use / memory guard / team / github / redaction purge) ──
        let v168 = match super::system_update_config_v168::apply_v168_keys(&mut table, &params) {
            Ok(o) => o,
            Err(e) => return WsFrame::error_response("", &e),
        };
        changes.extend(v168.changes.iter().cloned());
        restart_required.extend(v168.restart_required.iter().cloned());
        if v168.applied_immediate {
            applied_immediate = true;
        }
        for (flat, key) in super::system_update_config_v168::LEGACY_RESTART_KEYS {
            if params.get(*flat).is_some() && changes.iter().any(|c| c.starts_with(*key)) {
                restart_required.push((*key).to_string());
            }
        }
        if super::config_commit::param_at(&params, "goal_loop.resume_on_restart").is_some() {
            restart_required.push("goal_loop.resume_on_restart".into());
        }
        let rotation_cache_dirty = params.get("rotation_strategy").is_some()
            || params.get("cooldown_after_rate_limit_seconds").is_some();

        // ── voice (persisted to inference.toml [voice], where VoiceConfig reads it) ──
        // Track how many config.toml changes were accumulated BEFORE the voice
        // block so the early-return below stays correct for mixed payloads.
        // v1.68: `asr_provider` / `asr_language` / `voice_reply_enabled` had no
        // reader and are no longer accepted (ignored if an old client sends
        // them); speech-to-text lives in `config.toml [voice] stt_*`.
        let config_toml_changes = changes.len();
        if let Some(voice) = params.get("voice").and_then(|v| v.as_object()) {
            const VALID_TTS: &[&str] = &["auto", "kokoro", "azure", "minimax", "openai-tts", "openai", "piper", "command", "off", "none", "disabled"];

            let inference_path = self.home_dir.join("inference.toml");
            let mut inf_table = self.read_config_table(&inference_path).await;
            let mut voice_dirty = false;
            let voice_table = inf_table
                .entry("voice")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut();
            if let Some(voice_table) = voice_table {
                if let Some(v) = voice.get("tts_provider").and_then(|v| v.as_str()) {
                    if !VALID_TTS.contains(&v) {
                        return WsFrame::error_response(
                            "",
                            &format!(
                                "Invalid tts_provider '{v}'. Valid: {}",
                                VALID_TTS.join(", ")
                            ),
                        );
                    }
                    voice_table.insert("tts_provider".into(), toml::Value::String(v.into()));
                    voice_dirty = true;
                }
                if let Some(v) = voice.get("tts_voice").and_then(|v| v.as_str()) {
                    voice_table.insert("tts_voice".into(), toml::Value::String(v.into()));
                    voice_dirty = true;
                }
                if let Some(v) = voice.get("tts_command").and_then(|v| v.as_str()) {
                    if v.split_whitespace().next().is_some() && !v.split_whitespace().any(|arg| arg.contains("{output}")) {
                        return WsFrame::error_response("", "voice.tts_command must contain the {output} placeholder");
                    }
                    voice_table.insert("tts_command".into(), toml::Value::String(v.trim().into()));
                    voice_dirty = true;
                }
            }

            if voice_dirty {
                let tmp = inference_path.with_extension("toml.tmp");
                if let Err(e) = self.write_config_table(&tmp, &inf_table).await {
                    return WsFrame::error_response(
                        "",
                        &format!("Failed to write inference.toml: {e}"),
                    );
                }
                if let Err(e) = tokio::fs::rename(&tmp, &inference_path).await {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return WsFrame::error_response(
                        "",
                        &format!("Failed to commit inference.toml: {e}"),
                    );
                }
                changes.push("voice (inference.toml)".to_string());
            }

            // `voice` may be the only effective field in the payload;
            // config.toml itself is untouched in that case, so return early
            // before the config.toml write below complains about
            // "no valid fields".
            if config_toml_changes == 0 && !changes.is_empty() {
                info!(?changes, "system.update_config completed");
                duduclaw_security::audit::log_config_changed(
                    &self.home_dir,
                    &ctx.email,
                    &format!("{:?}", ctx.role).to_lowercase(),
                    &changes,
                );
                // C1 producer 甲 companion — see `security_autopilot.rs`.
                crate::security_autopilot::emit_config_changed();
                return WsFrame::ok_response(
                    "",
                    json!({ "success": true, "changes": changes, "restart_required": [] }),
                );
            }
        }

        if changes.is_empty() {
            return WsFrame::error_response(
                "",
                "No valid fields to update. Supported: approval.skill_ttl_days, log_level, log_format, rotation_strategy, auto_update, voice, allowed_origins, gateway(bind/port/auth_token), rotation(health_check_interval_seconds/cooldown_after_rate_limit_seconds), general(default_agent/inference_mode/default_language/company_timezone), secret_manager, knowledge_guard(enabled/window_secs/max_per_subject), goal_loop(planner_enabled/iteration_cap_simple/resume_on_restart), dispatch(enabled/policy), memory(graph_embed_seed), topology_evolution(enabled), belief(flat_band_pct/tick_subject_map), takeover, mail, webchat, tick, files.allowed_roots, night.llm_enabled, dispatch(judge_provider/judge_model), acp.trusted, telemetry.otlp_endpoint, container.sandbox, computer_use.image, memory.supersession_trust_guard, team, integrations.github, redaction.purge_after_expire_days",
            );
        }

        if let Err(error) = super::chat_admin_settings_rpc::refuse_subtable_change(&chat_admin_before, &table) {
            return WsFrame::error_response("", &error);
        }
        // Atomic write (temp + rename) under the cross-process config lock,
        // refused when another writer changed the file since it was read.
        let security_change = params.get("auth.mfa_enforced").or_else(||params.get("auth").and_then(|v|v.get("mfa_enforced"))).is_some();
        let db = self.user_db.read().await.clone();
        let actor = ctx.user_id.clone();
        let config_path_for_guard = config_path.clone();
        let expected_state = params.get("expected_state").and_then(Value::as_bool);
        let requires_live_admin = params.get("transcription").is_some()
            || super::config_commit::param_at(&params, "approval.external_url").is_some();
        let commit_home = self.home_dir.clone();
        let commit_actor = ctx.clone();
        let guard = move || {
                if requires_live_admin {
                    require_live_admin_at_commit(&commit_home, &commit_actor)?;
                }
                if security_change {
                    crate::mfa::require_admin(db.as_deref().ok_or("無法讀取帳號資料。")?, &actor)?;
                    let expected = expected_state
                        .ok_or("請重新整理並確認目前的雙因素驗證設定。")?;
                    // This read is inside the config lock, after the file hash CAS.
                    let current = super::config_commit::read_text_or_empty(&config_path_for_guard)?;
                    let current: toml::Table = current.parse().map_err(|_| "登入設定格式不正確。")?;
                    let actual = super::config_commit::toml_at(&current, "auth.mfa_enforced")
                        .map(|v| v.as_bool().ok_or("雙因素驗證設定必須是布林值。"))
                        .transpose()?.unwrap_or(false);
                    if actual != expected { return Err("雙因素驗證設定已變更，請重新整理後再確認。".into()); }
                }
                Ok(())
            };
        let result = if security_change {
            super::config_commit::commit_mfa_table_locked_with_guard(&config_path, original_hash, &table, ctx.user_id.clone(), guard).await
        } else {
            super::config_commit::commit_table_locked_with_guard(&config_path, original_hash, &table, guard).await
        };
        if let Err(e) = result {
            return WsFrame::error_response("", &e);
        }
        // RM-064: the status endpoint caches `[external_status] enabled` for
        // a few seconds; a committed write applies to the next request.
        crate::external_status::invalidate_enabled_cache();

        // v1.68: security-relevant keys get their own audit row with the
        // before/after value (on top of the generic `config_changed` below).
        for p in &v168.protected {
            crate::security_autopilot::audit_and_emit(
                &self.home_dir,
                &duduclaw_security::audit::AuditEvent::new(
                    "config_protected_key_changed",
                    &ctx.user_id,
                    duduclaw_security::audit::Severity::Warning,
                    json!({
                        "key": p.key,
                        "before": p.before,
                        "after": p.after,
                        "user_id": ctx.user_id,
                        "source": "system.update_config",
                    }),
                ),
            );
        }
        // `[rotation] strategy` / `cooldown_after_rate_limit_seconds` are read
        // when the account rotator is built; drop the cached one so the next
        // call rebuilds it (otherwise up to a 30-minute lag).
        if rotation_cache_dirty {
            crate::claude_runner::invalidate_rotator_cache().await;
        }

        // Hot-apply the remote-access allowlist so the dashboard save takes
        // effect immediately — no gateway restart. Only reached once the config
        // write above committed successfully.
        let origins_applied = if let Some(cleaned) = applied_origins {
            crate::server::set_allowed_origins(cleaned);
            true
        } else {
            false
        };

        // Hot reload the long-lived background drivers whose config was captured
        // at boot. abort+respawn with the freshly-written config (drivers are
        // stateless periodic pollers — durable state lives in SQLite, so an abort
        // between ticks is safe). Report which reloaded so the UI can confirm.
        let mut hot_reloaded: Vec<&'static str> = Vec::new();
        if reload_dispatch {
            // Order matters: the engine (re)constructs the shared forward-model
            // Arc when `[task_forward_model]` is enabled, and the goal-loop
            // driver respawn below picks that same Arc up for its predict hook.
            self.respawn_dispatch_engine().await;
            self.respawn_goal_loop_driver().await;
            hot_reloaded.push("dispatch");
        }
        if reload_goal_loop && !reload_dispatch {
            self.respawn_goal_loop_driver().await;
        }
        if reload_goal_loop {
            hot_reloaded.push("goal_loop");
        }
        if reload_topology {
            self.respawn_topology_driver().await;
            hot_reloaded.push("topology_evolution");
        }
        // WP-S: `[general] log_level` applies to the running logger (reload
        // handle in `crate::log`) unless RUST_LOG pins the level.
        if let Some(level) = params.get("log_level").and_then(|v| v.as_str()) {
            if crate::log::apply_log_level(level) == Ok(crate::log::LogLevelApply::Applied) {
                hot_reloaded.push("log_level");
            } else {
                // RUST_LOG pins the level, or no reload handle is installed.
                restart_required.push("general.log_level".into());
            }
        }
        if rotation_cache_dirty {
            hot_reloaded.push("rotation");
        }
        // `[tick]`: respawn the source tasks with the new config when the
        // tick runtime is installed; otherwise the change waits for a restart.
        if v168.reload_ticks {
            if self.respawn_tick_sources().await.is_some() {
                hot_reloaded.push("tick");
            } else {
                restart_required.push("tick".into());
            }
        }
        // `[redaction] purge_after_expire_days` is taken by the vault GC when
        // the pipeline is (re)built, so rebuild it the way `redaction.update`
        // does.
        if v168.reload_redaction {
            let (applied, _warning) = self.apply_redaction_hot_reload(&table).await;
            if applied {
                hot_reloaded.push("redaction");
            } else {
                restart_required.push("redaction.purge_after_expire_days".into());
            }
        }
        // RM-155: new allowed roots may sit in a macOS-protected folder —
        // probe them now rather than on the next 10-minute tick.
        if v168.reprobe_folder_access {
            crate::macos_folder_access::request_reprobe(&self.home_dir);
        }
        restart_required.sort();
        restart_required.dedup();

        info!(?changes, ?hot_reloaded, "system.update_config completed");
        // B5 (OS security line P0): every accepted `config.toml` write is now
        // auditable — same shape/spirit as `delegation.set`'s pre-existing
        // `delegation_config_changed` event below. Fired only here (and at
        // the voice-only early-return above), i.e. only once the write is
        // durably committed — a rejected/failed update never reaches this
        // point.
        duduclaw_security::audit::log_config_changed(
            &self.home_dir,
            &ctx.email,
            &format!("{:?}", ctx.role).to_lowercase(),
            &changes,
        );
        // C1 producer 甲 companion — see `security_autopilot.rs`.
        crate::security_autopilot::emit_config_changed();
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "changes": changes,
                // Signals the UI that a live-applied field took effect without a
                // restart: allowed_origins hot-apply OR an "easy" per-use-read knob.
                "applied": origins_applied || applied_immediate,
                // Drivers that were abort+respawned with the new config.
                "hot_reloaded": hot_reloaded,
                // v1.68: TOML keys (or a whole section, e.g. "tick") whose
                // new value only takes effect after a gateway restart.
                "restart_required": restart_required,
            }),
        )
    }
}

#[cfg(test)]
mod memory_privacy_toggle_tests {
    use super::*;

    /// A category toggle on top of an unparsable `[memory_privacy]` section
    /// used to start from defaults and silently drop `custom_keywords`.
    #[tokio::test]
    async fn toggle_on_an_unparsable_section_is_refused_and_keeps_the_file() {
        let home = tempfile::tempdir().unwrap();
        let original = "[memory_privacy]\nexcluded_categories = [\"religion\"]\n\n\
                        [memory_privacy.custom_keywords]\nhealth = [\"復健\"]\n";
        std::fs::write(home.path().join("config.toml"), original).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let frame = handler
            .handle_system_update_config(
                json!({ "memory_privacy": { "excluded_categories": ["health"] } }),
                &UserContext::admin_fallback(),
            )
            .await;
        match &frame {
            WsFrame::Response { ok: false, error: Some(e), .. } => {
                let e = e.as_str().unwrap_or_default();
                assert!(e.contains("memory_privacy") && e.contains("自訂關鍵字"), "{e}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            original,
            "custom_keywords survive"
        );
    }
}

#[cfg(test)]
mod company_timezone_tests {
    use super::*;

    #[tokio::test]
    async fn admin_save_clears_detected_marker() {
        for zone in ["Asia/Taipei", "Asia/Tokyo", ""] {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join("config.toml"),
                "[general]\ncompany_timezone = 'Asia/Taipei'\ncompany_timezone_source = 'detected_at_upgrade'\n").unwrap();
            std::fs::create_dir_all(home.path().join("state")).unwrap();
            let marker = home.path().join("state/company-timezone-init.json");
            std::fs::write(&marker, "{\"version\":\"1.86.0\",\"result\":\"written\"}").unwrap();
            let marker_before = std::fs::read(&marker).unwrap();
            let handler = MethodHandler::new(home.path().to_path_buf()).await;
            let frame = handler.handle_system_update_config(
                json!({"company_timezone": zone}), &UserContext::admin_fallback(),
            ).await;
            assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
            let table: toml::Table = std::fs::read_to_string(home.path().join("config.toml")).unwrap().parse().unwrap();
            assert!(table["general"].get("company_timezone_source").is_none());
            assert_eq!(table["general"].get("company_timezone").and_then(toml::Value::as_str),
                if zone.is_empty() { None } else { Some(zone) });
            assert_eq!(std::fs::read(&marker).unwrap(), marker_before);
            let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
            assert!(audit.contains("general.company_timezone_source cleared"));
        }
    }

    #[tokio::test]
    async fn admin_save_without_source_does_not_audit_source_cleared() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[general]\nname = 'test'\n").unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let frame = handler.handle_system_update_config(
            json!({"company_timezone": "Asia/Taipei"}), &UserContext::admin_fallback(),
        ).await;
        assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("general.company_timezone ="));
        assert!(!audit.contains("general.company_timezone_source cleared"));
    }

    #[tokio::test]
    async fn company_timezone_setting_writes_and_empty_clears() {
        for params in [
            json!({"company_timezone": "Asia/Taipei"}),
            json!({"general.company_timezone": "Asia/Taipei"}),
            json!({"general": {"company_timezone": "Asia/Taipei"}}),
        ] {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join("config.toml"), "[general]\nname = 'test'\n").unwrap();
            let handler = MethodHandler::new(home.path().to_path_buf()).await;
            let frame = handler.handle_system_update_config(params, &UserContext::admin_fallback()).await;
            assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
            assert_eq!(crate::autopilot_window::read_company_timezone(home.path()).unwrap(), Some(chrono_tz::Asia::Taipei));
            let frame = handler.handle_system_update_config(
                json!({"general": {"company_timezone": ""}}), &UserContext::admin_fallback(),
            ).await;
            assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
            let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
            let table: toml::Table = text.parse().unwrap();
            assert!(table["general"].get("company_timezone").is_none());
            assert_eq!(table["general"]["name"].as_str(), Some("test"));
        }
    }

    #[tokio::test]
    async fn company_timezone_setting_rejects_invalid_zone() {
        let home = tempfile::tempdir().unwrap();
        let original = "[general]\ncompany_timezone = 'Asia/Taipei'\n";
        std::fs::write(home.path().join("config.toml"), original).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        for value in [json!("Not/AZone"), json!(8), json!(null)] {
            let frame = handler.handle_system_update_config(
                json!({"general.company_timezone": value}), &UserContext::admin_fallback(),
            ).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
            assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), original);
        }
    }
}

#[cfg(test)]
mod skill_ttl_tests {
    use super::*;

    #[tokio::test]
    async fn skill_ttl_setting_accepts_bounds_in_flat_dotted_and_nested_forms() {
        for days in [1, 30] {
            for params in [
                json!({"skill_ttl_days": days}),
                json!({"approval.skill_ttl_days": days}),
                json!({"approval": {"skill_ttl_days": days}}),
            ] {
                let home = tempfile::tempdir().unwrap();
                std::fs::write(home.path().join("config.toml"), "[approval]\nother = true\n").unwrap();
                let handler = MethodHandler::new(home.path().to_path_buf()).await;
                let frame = handler.handle_system_update_config(params, &UserContext::admin_fallback()).await;
                assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
                let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
                let table: toml::Table = text.parse().unwrap();
                assert_eq!(table["approval"]["skill_ttl_days"].as_integer(), Some(days));
                assert_eq!(table["approval"]["other"].as_bool(), Some(true));
                assert_eq!(crate::skill_ttl::skill_approval_ttl_secs(home.path()), days * 86_400);
            }
        }
    }

    #[tokio::test]
    async fn skill_ttl_setting_rejects_invalid_values_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let original = "[approval]\nskill_ttl_days = 7 # preserve me\n[general]\nname = 'original'\n";
        let path = home.path().join("config.toml");
        std::fs::write(&path, original).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        for value in [json!(0), json!(31), json!(1.5), json!("7"), json!(null), json!(true)] {
            for params in [
                json!({"skill_ttl_days": value, "name": "changed"}),
                json!({"approval.skill_ttl_days": value, "name": "changed"}),
                json!({"approval": {"skill_ttl_days": value}, "name": "changed"}),
            ] {
                let frame = handler.handle_system_update_config(params, &UserContext::admin_fallback()).await;
                assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
                assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            }
        }
    }
}
