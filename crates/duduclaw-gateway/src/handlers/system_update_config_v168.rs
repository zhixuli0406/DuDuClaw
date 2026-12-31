//! v1.68.0 — the keys `system.update_config` gained from the dashboard
//! switch audit (`commercial/docs/plans/TODO-dashboard-switches-v1.68-2026-10.md`,
//! RPC contract table).
//!
//! Pure: [`apply_v168_keys`] mutates a parsed `config.toml` table and reports
//! what it did; the handler owns IO, the commit lock, the audit rows and the
//! hot reloads. Every parameter is named after its TOML path and may be sent
//! nested or flat (see `config_commit::param_at`). A present parameter with
//! the wrong type or an out-of-range value rejects the whole update.
//!
//! Hot vs restart, as verified against each reader (cited in the report):
//! everything here is re-read per use except `telemetry.otlp_endpoint`
//! (OTLP exporter built once at logger init) and `[tick]` (source tasks
//! spawned at boot — respawned by the handler when the tick runtime is
//! installed, otherwise reported in `restart_required`).

#[allow(unused_imports)]
use super::*;

use super::config_commit::{
    bool_param, is_plain_text, is_secret_placeholder, param_at, str_array_param, str_param,
    table_at_mut, toml_at, toml_at_json, u64_param,
};

/// A change to a key that widens what the system may do. Each one becomes a
/// `config_protected_key_changed` security-audit row after the commit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProtectedChange {
    pub key: String,
    pub before: Value,
    pub after: Value,
}

/// What [`apply_v168_keys`] did to the table.
#[derive(Debug, Default)]
pub(crate) struct V168Outcome {
    pub changes: Vec<String>,
    /// Keys whose new value takes effect only after a gateway restart.
    pub restart_required: Vec<String>,
    /// At least one key whose reader re-reads `config.toml` per use.
    pub applied_immediate: bool,
    /// A `[tick]` key changed: the handler respawns the tick source tasks.
    pub reload_ticks: bool,
    /// `[redaction] purge_after_expire_days` changed: the handler rebuilds
    /// the redaction pipeline (which restarts the vault GC with it).
    pub reload_redaction: bool,
    /// RM-155: `[files] allowed_roots` changed — the handler asks the macOS
    /// folder-access watcher to probe the new roots.
    pub reprobe_folder_access: bool,
    pub protected: Vec<ProtectedChange>,
}

/// Keys whose change is audited as `config_protected_key_changed`: each
/// widens delegation, execution or memory-trust reach.
const PROTECTED_KEYS: &[&str] = &[
    "computer_use.profiles.enabled",
    "acp.trusted",
    "tick.allow_command_sources",
    "container.sandbox.when_unavailable",
    "container.sandbox.script_when_unavailable",
    "memory.supersession_trust_guard",
    // 2026-10: turning the action review off removes a gate.
    "action_review.mode",
    "security.egress_guard",
    "security.recipient_guard",
    "security.mail_requester_approval",
    "knowledge.owner_self_add",
    "security.chat_credentials",
    // RM-129: decides where OAuth providers send authorization codes.
    "dashboard.public_url",
    "approval.external_url",
    "dashboard.task_webchat_writeback",
    "thinking.persist",
    "people.own_channel_history",
    "people.member_threads",
];

/// Team role slots. The dashboard contract says `synthesizer`; the config
/// key (`TeamRoles`) is `utility` — both spellings land on `utility`.
const TEAM_ROLES: &[(&str, &str)] = &[
    ("planner", "planner"),
    ("executor", "executor"),
    ("verifier", "verifier"),
    ("utility", "utility"),
    ("synthesizer", "utility"),
];

const SANDBOX_INT_KEYS: &[&str] = &[
    "memory_bytes",
    "pids",
    "cpu_millis",
    "tmp_bytes",
    "workspace_bytes",
    "max_turns",
];

/// Translate nested / contract spellings of the pre-1.68 parameters into the
/// flat names the original handler reads (`general.log_level` → `log_level`,
/// `rotation.strategy` → `rotation_strategy`, `logging.format` →
/// `log_format` …). A flat name already present wins. Moves the request map.
pub(crate) fn normalize_legacy_aliases(params: Value) -> Value {
    const ALIASES: &[(&str, &str)] = &[
        ("general.log_level", "log_level"),
        ("general.name", "name"),
        ("general.default_agent", "default_agent"),
        ("general.inference_mode", "inference_mode"),
        ("general.default_language", "default_language"),
        ("general.company_timezone", "company_timezone"),
        ("approval.skill_ttl_days", "skill_ttl_days"),
        ("rotation.strategy", "rotation_strategy"),
        ("rotation.cooldown_after_rate_limit_seconds", "cooldown_after_rate_limit_seconds"),
        ("rotation.health_check_interval_seconds", "health_check_interval_seconds"),
        ("gateway.bind", "bind"),
        ("gateway.port", "port"),
        ("gateway.auth_token", "auth_token"),
        ("gateway.allowed_origins", "allowed_origins"),
        ("gateway.auto_update", "auto_update"),
        ("server.mdns_advertise", "mdns_advertise"),
        ("notify.daily_digest", "daily_digest"),
        ("notify.daily_digest_at", "daily_digest_at"),
        ("memory.novelty_gate", "novelty_gate_enabled"),
        ("miniapp.enabled", "miniapp_enabled"),
        ("external_status.enabled", "external_status_enabled"),
        ("member_api_keys.enabled", "member_api_keys_enabled"),
        ("skills.gap_digest_enabled", "gap_digest_enabled"),
        ("logging.format", "log_format"),
    ];
    let mut out = params;
    if !out.is_object() { return out; }
    for (path, flat) in ALIASES {
        if out.get(*flat).is_some() {
            continue;
        }
        // Skill TTL rejects every present non-integer, including explicit null.
        // Other legacy aliases retain param_at's null-as-absent convention.
        let value = if *path == "approval.skill_ttl_days" {
            out.get("approval").and_then(|v| v.get("skill_ttl_days"))
                .or_else(|| out.get(*path))
        } else {
            param_at(&out, path)
        };
        if let Some(v) = value {
            // `logging.format` is `plain|json` in the contract; the original
            // handler (and the reader, which treats non-json as plain) spells
            // the plain value `pretty`.
            let v = match (*flat, v.as_str()) {
                ("log_format", Some("plain")) => Value::String("pretty".into()),
                _ => v.clone(),
            };
            out.as_object_mut().unwrap().insert((*flat).to_string(), v);
        }
    }
    out
}

/// Keys among the pre-1.68 parameters that only take effect after a restart,
/// as `(flat param, TOML key)`. `log_level` is handled by the caller: it is
/// hot when the reload handle applies it.
pub(crate) const LEGACY_RESTART_KEYS: &[(&str, &str)] = &[
    ("bind", "gateway.bind"),
    ("port", "gateway.port"),
    ("auth_token", "gateway.auth_token"),
    ("health_check_interval_seconds", "rotation.health_check_interval_seconds"),
    // The name is read per request by `/healthz` and the picker, but the
    // mDNS advertisement is built once at boot.
    ("name", "general.name"),
    ("mdns_advertise", "server.mdns_advertise"),
    ("log_format", "logging.format"),
];

/// Apply every v1.68 contract key present in `params` to `table`.
pub(crate) fn apply_v168_keys(table: &mut toml::Table, params: &Value) -> Result<V168Outcome, String> {
    let before = table.clone();
    let mut out = V168Outcome::default();

    apply_takeover(table, params, &mut out)?;
    apply_mail(table, params, &mut out)?;
    apply_webchat(table, params, &mut out)?;
    apply_tick(table, params, &mut out)?;
    apply_files(table, params, &mut out)?;
    apply_simple_bools(table, params, &mut out)?;
    apply_judge_model(table, params, &mut out)?;
    apply_global_utility(table, params, &mut out)?;
    apply_run_review_limits(table, params, &mut out)?;
    apply_telemetry(table, params, &mut out)?;
    apply_sandbox(table, params, &mut out)?;
    apply_computer_use(table, params, &mut out)?;
    apply_team(table, params, &mut out)?;
    apply_redaction_purge(table, params, &mut out)?;
    apply_dashboard_public_url(table, params, &mut out)?;
    apply_approval_external_url(table, params, &mut out)?;
    apply_dashboard_task_entries(table, params, &mut out)?;
    // Q24: shipped default-on relaxations, editable only by dashboard Admins.
    for (section, key) in [
        ("dashboard", "task_webchat_writeback"),
        ("thinking", "persist"),
        ("people", "own_channel_history"),
        ("people", "member_threads"),
    ] {
        if let Some(value) = bool_param(params, &format!("{section}.{key}"))? {
            set_bool(table, &[section], key, value, &mut out)?;
            out.applied_immediate = true;
        }
    }

    for key in PROTECTED_KEYS {
        let (b, a) = (toml_at_json(&before, key), toml_at_json(table, key));
        if b != a {
            let (before, after) = if *key == "approval.external_url" {
                (crate::deep_link::external_approval_audit_value(&b), crate::deep_link::external_approval_audit_value(&a))
            } else {
                (b, a)
            };
            out.protected.push(ProtectedChange { key: (*key).to_string(), before, after });
        }
    }
    Ok(out)
}

fn set_bool(table: &mut toml::Table, path: &[&str], key: &str, v: bool, out: &mut V168Outcome) -> Result<(), String> {
    table_at_mut(table, path)?.insert(key.into(), toml::Value::Boolean(v));
    out.changes.push(format!("{}.{key} = {v}", path.join(".")));
    Ok(())
}

fn set_int(table: &mut toml::Table, path: &[&str], key: &str, v: u64, out: &mut V168Outcome) -> Result<(), String> {
    let n = i64::try_from(v).map_err(|_| format!("{}.{key} is too large", path.join(".")))?;
    table_at_mut(table, path)?.insert(key.into(), toml::Value::Integer(n));
    out.changes.push(format!("{}.{key} = {v}", path.join(".")));
    Ok(())
}

/// `""` removes the key; anything else is written verbatim.
fn set_or_clear_str(table: &mut toml::Table, path: &[&str], key: &str, v: &str, out: &mut V168Outcome) -> Result<(), String> {
    let section = table_at_mut(table, path)?;
    if v.is_empty() {
        section.remove(key);
        out.changes.push(format!("{}.{key} cleared", path.join(".")));
    } else {
        section.insert(key.into(), toml::Value::String(v.into()));
        out.changes.push(format!("{}.{key} = \"{v}\"", path.join(".")));
    }
    Ok(())
}

fn apply_global_utility(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    for key in ["utility_provider", "utility_model"] {
        let value = params.get("runtime").and_then(|r| r.get(key))
            .or_else(|| params.get(format!("runtime.{key}")));
        if value.is_some_and(Value::is_null) {
            return Err(format!("runtime.{key} must be a string"));
        }
    }
    if let Some(v) = str_param(params, "runtime.utility_provider")? {
        if let Some(removed) = duduclaw_core::runtime_catalog::removed_runtime(v) {
            return Err(removed.refusal("config.toml runtime.utility_provider"));
        }
        let provider = duduclaw_core::types::RuntimeType::parse(v.trim())
            .ok_or_else(|| format!("runtime.utility_provider must be one of: {}", duduclaw_core::types::RuntimeType::valid_values()))?;
        set_or_clear_str(table, &["runtime"], "utility_provider", provider.as_str(), out)?;
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "runtime.utility_model")? {
        set_or_clear_str(table, &["runtime"], "utility_model", if v.trim().is_empty() { "" } else { v }, out)?;
        out.applied_immediate = true;
    }
    Ok(())
}

fn apply_run_review_limits(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    for (section, key, min, max) in [
        ("runtime", "default_idle_timeout_secs", 0, 14_400),
        ("runtime", "max_timeout_secs", 60, 14_400),
        ("runtime", "default_max_turns", 1, 10_000),
        ("runtime", "max_turns_limit", 1, 10_000),
        ("goal_defaults", "assign_schedule_max_active", 0, 200),
        ("goal_defaults", "assign_schedule_min_interval_minutes", 60, 10_080),
        ("agent_files", "review_daily_limit", 0, 100_000),
        ("agent_files", "review_daily_limit_per_user", 0, 100_000),
        ("agent_files", "review_daily_limit_per_agent", 0, 100_000),
        ("agent_files", "checks_per_minute", 1, 1_000),
        ("agent_files", "max_pending_per_user", 1, 200),
    ] {
        if let Some(v) = u64_param(params, &format!("{section}.{key}"), min, max)? {
            set_int(table, &[section], key, v, out)?;
            out.applied_immediate = true;
        }
    }
    let key = "runtime.default_timeout_secs";
    if params.get("runtime").and_then(|r| r.get("default_timeout_secs")).or_else(|| params.get(key)).is_some_and(Value::is_null) {
        table_at_mut(table, &["runtime"])?.remove("default_timeout_secs");
        out.changes.push(format!("{key} cleared"));
        out.applied_immediate = true;
    } else if let Some(v) = u64_param(params, key, 30, 14_400)? {
        set_int(table, &["runtime"], "default_timeout_secs", v, out)?;
        out.applied_immediate = true;
    }
    crate::runtime_config::TimeoutPolicy::from_table(table)?;
    crate::runtime_config::idle_policy_from_table(table)?;
    duduclaw_core::turn_limits::TurnPolicy::validate(table)?;
    Ok(())
}

fn apply_takeover(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    let cap = duduclaw_core::takeover_state::HARD_MAX_DURATION_MINUTES as u64;
    if let Some(v) = bool_param(params, "takeover.enabled")? {
        set_bool(table, &["takeover"], "enabled", v, out)?;
        out.applied_immediate = true;
    }
    for key in ["duration_minutes", "max_duration_minutes"] {
        if let Some(v) = u64_param(params, &format!("takeover.{key}"), 1, cap)? {
            set_int(table, &["takeover"], key, v, out)?;
            out.applied_immediate = true;
        }
    }
    let dur = toml_at(table, "takeover.duration_minutes").and_then(|v| v.as_integer());
    let max = toml_at(table, "takeover.max_duration_minutes").and_then(|v| v.as_integer());
    if let (Some(d), Some(m)) = (dur, max)
        && d > m
    {
        return Err(format!(
            "takeover.duration_minutes ({d}) must not exceed takeover.max_duration_minutes ({m})"
        ));
    }
    Ok(())
}

fn apply_mail(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    for key in ["enabled", "gmail_enabled", "dropfolder_enabled", "auto_trigger"] {
        if let Some(v) = bool_param(params, &format!("mail.{key}"))? {
            set_bool(table, &["mail"], key, v, out)?;
            out.applied_immediate = true;
        }
    }
    if let Some(v) = str_param(params, "mail.default_agent")? {
        let v = v.trim();
        if !v.is_empty() && !duduclaw_core::is_valid_agent_id(v) {
            return Err(format!("mail.default_agent '{v}' is not a valid agent id"));
        }
        set_or_clear_str(table, &["mail"], "default_agent", v, out)?;
        out.applied_immediate = true;
    }
    Ok(())
}

/// The widget key ships inside the public page, so it is not a secret in the
/// usual sense, but it is never echoed back either: the dashboard gets only
/// whether one is set.
fn apply_webchat(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    if let Some(value) = params.get("webchat").and_then(|v| v.get("stream_reply"))
        .or_else(|| params.get("webchat.stream_reply")) {
        let enabled = value.as_bool().ok_or("webchat.stream_reply must be a boolean")?;
        set_bool(table, &["webchat"], "stream_reply", enabled, out)?;
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "webchat.widget_key")? {
        let v = v.trim();
        if is_secret_placeholder(v) {
            // untouched
        } else if v.is_empty() {
            table_at_mut(table, &["webchat"])?.remove("widget_key");
            out.changes.push("webchat.widget_key cleared".into());
            out.applied_immediate = true;
        } else {
            if v.len() < 16 || v.len() > 256 {
                return Err("webchat.widget_key must be 16-256 characters".into());
            }
            if !v.chars().all(|c| c.is_ascii_graphic()) {
                return Err("webchat.widget_key may contain only visible ASCII characters (no spaces)".into());
            }
            table_at_mut(table, &["webchat"])?.insert("widget_key".into(), toml::Value::String(v.into()));
            out.changes.push("webchat.widget_key = [SET]".into());
            out.applied_immediate = true;
        }
    }
    if let Some(v) = bool_param(params, "webchat.public_widget")? {
        set_bool(table, &["webchat"], "public_widget", v, out)?;
        out.applied_immediate = true;
    }
    let widget_on = toml_at(table, "webchat.public_widget").and_then(|v| v.as_bool()) == Some(true);
    let key_ok = toml_at(table, "webchat.widget_key")
        .and_then(|v| v.as_str())
        .is_some_and(|k| k.len() >= 16);
    let touched = param_at(params, "webchat.public_widget").is_some()
        || param_at(params, "webchat.widget_key").is_some();
    if touched && widget_on && !key_ok {
        return Err("webchat.public_widget needs a widget_key of at least 16 characters".into());
    }
    Ok(())
}

fn apply_tick(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    for key in ["enabled", "allow_command_sources"] {
        if let Some(v) = bool_param(params, &format!("tick.{key}"))? {
            set_bool(table, &["tick"], key, v, out)?;
            out.reload_ticks = true;
        }
    }
    if let Some(v) = str_param(params, "tick.preset")? {
        let v = v.trim();
        if !v.is_empty() && crate::tick_config::TickPreset::parse(v).is_none() {
            return Err("tick.preset must be \"conservative\", \"aggressive\" or \"\" (none)".into());
        }
        set_or_clear_str(table, &["tick"], "preset", v, out)?;
        out.reload_ticks = true;
    }
    if let Some(v) = u64_param(params, "tick.dns_ttl_secs", 0, 86_400)? {
        set_int(table, &["tick"], "dns_ttl_secs", v, out)?;
        out.reload_ticks = true;
    }
    Ok(())
}

const MAX_ALLOWED_ROOTS: usize = 64;

/// `[files] allowed_roots`: absolute paths only (the reader drops relative
/// ones silently, so they are refused here), never a filesystem root.
fn apply_files(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    let Some(roots) = str_array_param(params, "files.allowed_roots")? else {
        return Ok(());
    };
    if roots.len() > MAX_ALLOWED_ROOTS {
        return Err(format!("files.allowed_roots supports at most {MAX_ALLOWED_ROOTS} entries"));
    }
    let mut cleaned: Vec<String> = Vec::with_capacity(roots.len());
    for r in roots {
        if r.is_empty() {
            continue;
        }
        let p = std::path::Path::new(&r);
        if r.len() > 4096 || r.contains('\0') || !p.is_absolute() {
            return Err(format!("files.allowed_roots entry '{r}' must be an absolute path"));
        }
        if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            return Err(format!("files.allowed_roots entry '{r}' may not contain `..`"));
        }
        // A symlink (or `/./`) can still resolve to the root.
        let canonical_root = std::fs::canonicalize(p).ok().is_some_and(|c| c.parent().is_none());
        if p.parent().is_none() || canonical_root {
            return Err(format!("files.allowed_roots entry '{r}' is a filesystem root, which would expose every file"));
        }
        if !cleaned.contains(&r) {
            cleaned.push(r);
        }
    }
    let n = cleaned.len();
    table_at_mut(table, &["files"])?.insert(
        "allowed_roots".into(),
        toml::Value::Array(cleaned.into_iter().map(toml::Value::String).collect()),
    );
    out.changes.push(format!("files.allowed_roots = [{n} entries]"));
    out.applied_immediate = true;
    out.reprobe_folder_access = true;
    Ok(())
}

/// Plain booleans whose readers re-read `config.toml` per use.
fn apply_simple_bools(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    const KEYS: &[(&str, &[&str], &str)] = &[
        ("security.mail_requester_approval", &["security"], "mail_requester_approval"),
        ("knowledge.owner_self_add", &["knowledge"], "owner_self_add"),
        ("night.llm_enabled", &["night"], "llm_enabled"),
        ("acp.trusted", &["acp"], "trusted"),
        ("integrations.github", &["integrations"], "github"),
        // P2-A: both default off, both re-read on every driver tick / RPC.
        ("responsibilities.enabled", &["responsibilities"], "enabled"),
        ("goal_loop.steering_enabled", &["goal_loop"], "steering_enabled"),
    ];
    for (path, section, key) in KEYS {
        if let Some(v) = bool_param(params, path)? {
            set_bool(table, section, key, v, out)?;
            out.applied_immediate = true;
        }
    }
    if let Some(v) = str_param(params, "security.chat_credentials")? {
        if !matches!(v, "audit" | "mask") {
            return Err("security.chat_credentials must be audit or mask".into());
        }
        table_at_mut(table, &["security"])?.insert("chat_credentials".into(), toml::Value::String(v.into()));
        out.changes.push(format!("security.chat_credentials = \"{v}\""));
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "security.egress_guard")? {
        if duduclaw_core::egress_guard::Mode::parse(v).is_none() {
            return Err("security.egress_guard must be one of: off, shadow, ask, block".into());
        }
        table_at_mut(table, &["security"])?.insert("egress_guard".into(), toml::Value::String(v.into()));
        out.changes.push(format!("security.egress_guard = \"{v}\""));
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "security.recipient_guard")? {
        if !matches!(v, "off" | "shadow" | "ask") {
            return Err("security.recipient_guard must be one of: off, shadow, ask".into());
        }
        table_at_mut(table, &["security"])?.insert("recipient_guard".into(), toml::Value::String(v.into()));
        out.changes.push(format!("security.recipient_guard = \"{v}\""));
        out.applied_immediate = true;
    }
    // 2026-10: `[action_review] mode`, read on every tool call.
    if let Some(v) = str_param(params, "action_review.mode")? {
        let v = v.trim().to_ascii_lowercase();
        if !matches!(v.as_str(), "off" | "shadow" | "enforce") {
            return Err("action_review.mode must be one of: off, shadow, enforce".into());
        }
        table_at_mut(table, &["action_review"])?.insert("mode".into(), toml::Value::String(v.clone()));
        out.changes.push(format!("action_review.mode = \"{v}\""));
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "memory.language")? {
        let v = v.trim();
        if !duduclaw_core::profile_sections::is_valid_reply_language(v) {
            return Err("memory.language must be one of: auto, zh-TW, zh-CN, en, ja-JP".into());
        }
        table_at_mut(table, &["memory"])?.insert("language".into(), toml::Value::String(v.into()));
        out.changes.push(format!("memory.language = {v}"));
        out.applied_immediate = true;
    }
    // Read when a memory engine is built, i.e. by the next agent session.
    if let Some(v) = bool_param(params, "memory.supersession_trust_guard")? {
        table_at_mut(table, &["memory"])?.insert("supersession_trust_guard".into(), toml::Value::Boolean(v));
        out.changes.push(format!("memory.supersession_trust_guard = {v} (applies to new sessions)"));
    }
    Ok(())
}

fn apply_judge_model(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    if let Some(v) = str_param(params, "dispatch.judge_provider")? {
        if let Some(removed) = duduclaw_core::runtime_catalog::removed_runtime(v) {
            return Err(removed.refusal("config.toml [dispatch] judge_provider"));
        }
        let v = v.trim();
        let canonical = if v.is_empty() {
            String::new()
        } else {
            duduclaw_core::types::RuntimeType::parse(v)
                .map(|rt| rt.as_str().to_string())
                .ok_or_else(|| {
                    format!(
                        "dispatch.judge_provider '{v}' is not a runtime id. Valid: {}",
                        duduclaw_core::types::RuntimeType::valid_values()
                    )
                })?
        };
        set_or_clear_str(table, &["dispatch"], "judge_provider", &canonical, out)?;
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "dispatch.judge_model")? {
        let v = v.trim();
        if !v.is_empty() && !is_plain_text(v, 200) {
            return Err("dispatch.judge_model must be at most 200 characters with no control characters".into());
        }
        set_or_clear_str(table, &["dispatch"], "judge_model", v, out)?;
        out.applied_immediate = true;
    }
    Ok(())
}

fn apply_telemetry(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    let Some(v) = str_param(params, "telemetry.otlp_endpoint")? else {
        return Ok(());
    };
    let v = v.trim();
    if !v.is_empty() {
        let ok = url::Url::parse(v)
            .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
            .unwrap_or(false);
        if !ok || v.len() > 2048 {
            return Err("telemetry.otlp_endpoint must be an http(s) URL".into());
        }
    }
    set_or_clear_str(table, &["telemetry"], "otlp_endpoint", v, out)?;
    out.restart_required.push("telemetry.otlp_endpoint".into());
    Ok(())
}

/// `[container.sandbox]` is validated as a whole section by the same parser
/// the task sandbox uses per task (`task_sandbox::settings::parse`), after the
/// incoming keys are applied — so `tmp_bytes + workspace_bytes <=
/// memory_bytes` and every bound is checked against the resulting section,
/// not key by key. The two escape hatches are additionally held to their two
/// legal values here (the runtime parser degrades an unknown value to
/// `fail` with a warning; a dashboard write should never rely on that).
fn apply_sandbox(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    let mut touched = false;
    if let Some(v) = str_param(params, "container.sandbox.image")? {
        let v = v.trim();
        set_or_clear_str(table, &["container", "sandbox"], "image", v, out)?;
        touched = true;
    }
    for key in ["when_unavailable", "script_when_unavailable"] {
        if let Some(v) = str_param(params, &format!("container.sandbox.{key}"))? {
            if !matches!(v, "fail" | "run_unsandboxed") {
                return Err(format!("container.sandbox.{key} must be \"fail\" or \"run_unsandboxed\""));
            }
            set_or_clear_str(table, &["container", "sandbox"], key, v, out)?;
            touched = true;
        }
    }
    for key in SANDBOX_INT_KEYS {
        if let Some(v) = u64_param(params, &format!("container.sandbox.{key}"), 1, u64::MAX >> 1)? {
            set_int(table, &["container", "sandbox"], key, v, out)?;
            touched = true;
        }
    }
    if touched {
        crate::task_sandbox::settings::parse(table).map_err(|e| format!("invalid sandbox settings: {e}"))?;
        out.applied_immediate = true;
    }
    Ok(())
}

fn apply_computer_use(
    table: &mut toml::Table,
    params: &Value,
    out: &mut V168Outcome,
) -> Result<(), String> {
    if let Some(v) = str_param(params, "computer_use.image")? {
        set_or_clear_str(table, &["computer_use"], "image", v.trim(), out)?;
        crate::computer_use_image::parse(table)
            .map_err(|e| format!("invalid computer_use.image: {e}"))?;
        out.applied_immediate = true;
    }
    let before = out.changes.len();
    if let Some(v) = bool_param(params, "computer_use.profiles.enabled")? {
        set_bool(table, &["computer_use", "profiles"], "enabled", v, out)?;
    }
    for (key, lo, hi) in [
        (
            "max_bytes",
            1024 * 1024,
            crate::computer_profiles::HARD_MAX_BYTES,
        ),
        ("retention_days", 0, 3650),
    ] {
        if let Some(v) = u64_param(params, &format!("computer_use.profiles.{key}"), lo, hi)? {
            set_int(table, &["computer_use", "profiles"], key, v, out)?;
        }
    }
    if out.changes.len() > before {
        crate::computer_profiles::ProfilesConfig::parse(table)?;
        out.applied_immediate = true;
    }
    Ok(())
}

/// `[team]` — read per task (`team_composer::read_global_team_config`), so a
/// change applies to the next goal. Field-level validation only: whether the
/// resulting roles form a valid team (family de-correlation) is decided per
/// task and a refusal there falls back to Solo, which is not a write error.
fn apply_team(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    if let Some(v) = bool_param(params, "team.enabled")? {
        set_bool(table, &["team"], "enabled", v, out)?;
        out.applied_immediate = true;
    }
    if let Some(v) = str_param(params, "team.gate")? {
        let v = v.trim();
        let canonical = if v.is_empty() {
            String::new()
        } else {
            v.parse::<duduclaw_core::types::TeamGateMode>()
                .map(|m| m.as_str().to_string())
                .map_err(|_| "team.gate must be \"auto\", \"always_solo\" or \"always_team\"".to_string())?
        };
        set_or_clear_str(table, &["team"], "gate", &canonical, out)?;
        out.applied_immediate = true;
    }
    apply_team_roles(table, params, "team.roles", &["team", "roles"], out)
}

/// Shared by the global `[team.roles]` and the per-agent one.
pub(crate) fn apply_team_roles(
    table: &mut toml::Table,
    params: &Value,
    param_prefix: &str,
    table_path: &[&str],
    out: &mut V168Outcome,
) -> Result<(), String> {
    for (wire, key) in TEAM_ROLES {
        let base = format!("{param_prefix}.{wire}");
        let mut path: Vec<&str> = table_path.to_vec();
        path.push(key);
        if let Some(v) = str_param(params, &format!("{base}.runtime"))? {
            if let Some(removed) = duduclaw_core::runtime_catalog::removed_runtime(v) {
                return Err(removed.refusal(&format!("{base}.runtime")));
            }
            let v = v.trim();
            let canonical = if v.is_empty() {
                String::new()
            } else {
                duduclaw_core::types::RuntimeType::parse(v)
                    .map(|rt| rt.as_str().to_string())
                    .ok_or_else(|| format!("{base}.runtime '{v}' is not a runtime id"))?
            };
            set_or_clear_str(table, &path, "runtime", &canonical, out)?;
            out.applied_immediate = true;
        }
        if let Some(v) = str_param(params, &format!("{base}.model"))? {
            let v = v.trim();
            if !v.is_empty() && !is_plain_text(v, 200) {
                return Err(format!("{base}.model must be at most 200 characters"));
            }
            set_or_clear_str(table, &path, "model", v, out)?;
            out.applied_immediate = true;
        }
        if let Some(v) = str_param(params, &format!("{base}.effort"))? {
            let v = v.trim();
            let canonical = if v.is_empty() {
                String::new()
            } else {
                v.parse::<duduclaw_core::effort::Effort>()
                    .map(|e| e.as_str().to_string())
                    .map_err(|_| format!("{base}.effort must be low, medium, high, xhigh or max"))?
            };
            set_or_clear_str(table, &path, "effort", &canonical, out)?;
            out.applied_immediate = true;
        }
        prune_empty_table(table, &path);
    }
    prune_empty_table(table, table_path);
    Ok(())
}

/// Remove the table at `path` when it ended up empty (a cleared role must not
/// leave `[team.roles.planner]` behind).
fn prune_empty_table(table: &mut toml::Table, path: &[&str]) {
    let Some((last, parents)) = path.split_last() else { return };
    let mut cur = table;
    for seg in parents {
        match cur.get_mut(*seg).and_then(|v| v.as_table_mut()) {
            Some(t) => cur = t,
            None => return,
        }
    }
    if cur.get(*last).and_then(|v| v.as_table()).is_some_and(|t| t.is_empty()) {
        cur.remove(*last);
    }
}

/// `[dashboard] public_url` (RM-129): the externally reachable dashboard
/// address, sub-path included, used for OAuth callback / return URLs and
/// deep links. Validated with the same rule the OAuth builder applies
/// (`deep_link::valid_oauth_public_base`) so a value saved here can never
/// make sign-in fail closed later. `""` clears it. Read per use.
fn apply_dashboard_public_url(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    let Some(v) = str_param(params, "dashboard.public_url")? else { return Ok(()) };
    let v = v.trim();
    if !v.is_empty() && (v.len() > 2048 || crate::deep_link::valid_oauth_public_base(v).is_none()) {
        return Err("dashboard.public_url must use HTTPS, such as https://example.com/agents/ (HTTP only for localhost, 127.0.0.0/8 or ::1; no user name, query, fragment or `..`)".into());
    }
    set_or_clear_str(table, &["dashboard"], "public_url", v, out)?;
    out.applied_immediate = true;
    Ok(())
}

fn apply_approval_external_url(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    let Some(value) = str_param(params, "approval.external_url")? else { return Ok(()); };
    let base = if value.trim().is_empty() {
        String::new()
    } else {
        crate::deep_link::valid_external_approval_base(value)
            .ok_or(crate::deep_link::INVALID_EXTERNAL_APPROVAL_BASE)?
    };
    let approval = table_at_mut(table, &["approval"])?;
    if base.is_empty() {
        approval.remove("external_url");
    } else {
        approval.insert("external_url".into(), toml::Value::String(base));
    }
    out.changes.push("approval.external_url".into());
    out.applied_immediate = true;
    Ok(())
}

/// Navigation only; the RPC dispatch requires Admin and audits the commit.
fn apply_dashboard_task_entries(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    if let Some(v) = bool_param(params, "dashboard.task_entries")? {
        set_bool(table, &["dashboard"], "task_entries", v, out)?;
        out.applied_immediate = true;
    }
    Ok(())
}

fn apply_redaction_purge(table: &mut toml::Table, params: &Value, out: &mut V168Outcome) -> Result<(), String> {
    if let Some(v) = u64_param(params, "redaction.purge_after_expire_days", 0, 3650)? {
        set_int(table, &["redaction"], "purge_after_expire_days", v, out)?;
        out.reload_redaction = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(params: Value) -> Result<(toml::Table, V168Outcome), String> {
        let mut t = toml::Table::new();
        let o = apply_v168_keys(&mut t, &params)?;
        Ok((t, o))
    }

    #[test]
    fn webchat_stream_reply_accepts_only_booleans_and_applies_immediately() {
        for enabled in [false, true] {
            for params in [json!({"webchat": {"stream_reply": enabled}}), json!({"webchat.stream_reply": enabled})] {
                let (table, out) = apply(params).unwrap();
                assert_eq!(toml_at(&table, "webchat.stream_reply").and_then(toml::Value::as_bool), Some(enabled));
                assert!(out.applied_immediate && out.restart_required.is_empty());
                assert!(out.changes.iter().any(|line| line == &format!("webchat.stream_reply = {enabled}")));
            }
        }
        for bad in [json!(null), json!("true"), json!(1), json!([]), json!({})] {
            for params in [json!({"webchat": {"stream_reply": bad}}), json!({"webchat.stream_reply": bad})] {
                assert!(apply(params).is_err());
            }
        }
    }

    #[tokio::test]
    async fn update_config_webchat_stream_reply_admin_only_commits_and_preserves_config() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        std::fs::write(&path, "[general]\nname = 'Keep me'\n[webchat]\npublic_widget = false\n").unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        for role in [UserRole::Employee, UserRole::Manager] {
            let before = std::fs::read_to_string(&path).unwrap();
            let mut ctx = UserContext::admin_fallback();
            ctx.role = role;
            let frame = handler.handle("system.update_config", json!({"webchat.stream_reply": false}), &ctx).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        }
        for enabled in [false, true] {
            let frame = handler.handle("system.update_config", json!({"webchat": {"stream_reply": enabled}}), &UserContext::admin_fallback()).await;
            assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
            let table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            assert_eq!(toml_at(&table, "webchat.stream_reply").and_then(toml::Value::as_bool), Some(enabled));
            assert_eq!(toml_at(&table, "general.name").and_then(toml::Value::as_str), Some("Keep me"));
            assert_eq!(toml_at(&table, "webchat.public_widget").and_then(toml::Value::as_bool), Some(false));
            assert_eq!(crate::thinking::policy::company_answer_stream_enabled(home.path()), enabled);
        }
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("webchat.stream_reply = false"));
        assert!(audit.contains("webchat.stream_reply = true"));
    }

    #[test]
    fn task_entries_is_boolean_immediate_and_audited() {
        for params in [json!({"dashboard.task_entries": true}), json!({"dashboard": {"task_entries": false}})] {
            let (table, out) = apply(params).unwrap();
            assert!(toml_at(&table, "dashboard.task_entries").unwrap().is_bool());
            assert!(out.applied_immediate && out.restart_required.is_empty());
            assert!(out.changes.iter().any(|c| c.starts_with("dashboard.task_entries = ")));
        }
        for bad in [json!("true"), json!(1), json!([])] {
            assert!(apply(json!({"dashboard": {"task_entries": bad}})).is_err());
        }
    }

    #[tokio::test]
    async fn update_config_task_entries_admin_only() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        for role in [UserRole::Employee, UserRole::Manager] {
            let mut ctx = UserContext::admin_fallback();
            ctx.role = role;
            let frame = handler.handle("system.update_config", json!({"dashboard.task_entries": true}), &ctx).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
            assert!(!home.path().join("config.toml").exists());
        }
        let frame = handler.handle("system.update_config", json!({"dashboard": {"task_entries": true}}), &UserContext::admin_fallback()).await;
        assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
        let table: toml::Table = std::fs::read_to_string(home.path().join("config.toml")).unwrap().parse().unwrap();
        assert_eq!(toml_at(&table, "dashboard.task_entries").and_then(toml::Value::as_bool), Some(true));
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("dashboard.task_entries = true"));
    }

    #[tokio::test]
    async fn update_config_task_webchat_writeback_admin_only() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        for role in [UserRole::Employee, UserRole::Manager] {
            let mut ctx = UserContext::admin_fallback();
            ctx.role = role;
            let frame = handler.handle("system.update_config",
                json!({"dashboard.task_webchat_writeback": false}), &ctx).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
            assert!(!home.path().join("config.toml").exists());
        }
        let frame = handler.handle("system.update_config",
            json!({"dashboard": {"task_webchat_writeback": false}}), &UserContext::admin_fallback()).await;
        assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
        assert!(!crate::goal_webchat::enabled(home.path()));
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("dashboard.task_webchat_writeback = false"));
    }

    #[test]
    fn task_webchat_writeback_boolean_and_protected_change() {
        for params in [json!({"dashboard.task_webchat_writeback": false}),
            json!({"dashboard": {"task_webchat_writeback": false}})] {
            let (table, outcome) = apply(params).unwrap();
            assert_eq!(toml_at(&table, "dashboard.task_webchat_writeback").unwrap().as_bool(), Some(false));
            assert!(outcome.applied_immediate);
            assert!(outcome.protected.iter().any(|change| change.key == "dashboard.task_webchat_writeback"));
        }
        assert!(apply(json!({"dashboard.task_webchat_writeback": "true"})).is_err());
        assert!(apply(json!({"dashboard.task_webchat_writeback": 1})).is_err());
    }

    #[test]
    fn dashboard_relaxations_require_booleans_and_record_protected_changes() {
        for key in ["thinking.persist", "people.own_channel_history", "people.member_threads", "dashboard.task_webchat_writeback"] {
            let (section, name) = key.split_once('.').unwrap();
            for value in [false, true] {
                for params in [json!({(key): value}), json!({(section): {(name): value}})] {
                    let (table, outcome) = apply(params).unwrap();
                    assert_eq!(toml_at(&table, key).and_then(toml::Value::as_bool), Some(value));
                    assert!(outcome.applied_immediate && outcome.restart_required.is_empty());
                    assert!(outcome.protected.iter().any(|change| change.key == key && change.after == json!(value)));
                }
            }
            for bad in [json!("true"), json!(1), json!([])] {
                assert!(apply(json!({(key): bad})).is_err());
            }
        }
    }

    #[tokio::test]
    async fn dashboard_relaxations_commit_round_trip_preserves_config_and_audits() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let original = "# Keep this header\n[general]\nlog_level = 'info' # Keep this comment\n";
        std::fs::write(&path, original).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let admin = db.create_user("admin@example.test", "Admin", "password-test", UserRole::Admin).unwrap();
        let ctx = db.live_user_context(&admin.id).unwrap().unwrap();
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
        for (email, role) in [("employee@example.test", UserRole::Employee), ("manager@example.test", UserRole::Manager)] {
            let user = db.create_user(email, "Member", "password-test", role).unwrap();
            let denied = db.live_user_context(&user.id).unwrap().unwrap();
            for key in ["thinking.persist", "people.own_channel_history", "people.member_threads", "dashboard.task_webchat_writeback"] {
                let frame = handler.handle("system.update_config", json!({(key): false}), &denied).await;
                assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
                assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            }
        }
        for key in ["thinking.persist", "people.own_channel_history", "people.member_threads", "dashboard.task_webchat_writeback"] {
            let frame = handler.handle("system.update_config", json!({(key): "false"}), &ctx).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
        for enabled in [false, true] {
            let frame = handler.handle("system.update_config", json!({
                "thinking": {"persist": enabled}, "people": {"own_channel_history": enabled, "member_threads": enabled},
                "dashboard": {"task_webchat_writeback": enabled},
            }), &ctx).await;
            assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.starts_with(original), "{raw}");
            let table: toml::Table = raw.parse().unwrap();
            for key in ["thinking.persist", "people.own_channel_history", "people.member_threads", "dashboard.task_webchat_writeback"] {
                assert_eq!(toml_at(&table, key).and_then(toml::Value::as_bool), Some(enabled));
                let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
                assert!(audit.contains(&format!("{key} = {enabled}")));
                assert!(audit.contains("config_protected_key_changed"));
            }
            assert_eq!(crate::thinking::policy::ThinkingConfig::from_home(home.path()).persist, enabled);
            assert_eq!(crate::goal_webchat::enabled(home.path()), enabled);
            assert_eq!(crate::history_privacy::own_channel_configured(home.path()), enabled);
            assert_eq!(crate::member_thread::configured(home.path()), enabled);
        }
        // A stale editor snapshot must not undo any of these settings.
        let table: toml::Table = original.parse().unwrap();
        let error = super::super::config_commit::commit_table_locked(&path,
            super::super::config_commit::content_hash(original), &table).await.unwrap_err();
        assert!(error.contains("changed on disk"));
    }

    #[test]
    fn takeover_and_mail_round_trip() {
        let (t, o) = apply(json!({
            "takeover": { "enabled": true, "duration_minutes": 30, "max_duration_minutes": 120 },
            "mail.default_agent": "dudu",
            "mail": { "enabled": true, "auto_trigger": false },
        }))
        .unwrap();
        assert_eq!(toml_at(&t, "takeover.duration_minutes").unwrap().as_integer(), Some(30));
        assert_eq!(toml_at(&t, "mail.default_agent").unwrap().as_str(), Some("dudu"));
        assert!(o.applied_immediate && o.restart_required.is_empty());
    }

    #[test]
    fn takeover_duration_above_max_is_refused() {
        assert!(apply(json!({"takeover": {"duration_minutes": 200, "max_duration_minutes": 100}})).is_err());
        assert!(apply(json!({"takeover": {"duration_minutes": 0}})).is_err());
        assert!(apply(json!({"takeover": {"enabled": "yes"}})).is_err());
    }

    #[test]
    fn widget_key_rules() {
        assert!(apply(json!({"webchat": {"widget_key": "short"}})).is_err());
        assert!(apply(json!({"webchat": {"public_widget": true}})).is_err(), "widget without key");
        let (t, o) = apply(json!({"webchat": {"public_widget": true, "widget_key": "0123456789abcdef"}})).unwrap();
        assert_eq!(toml_at(&t, "webchat.public_widget").unwrap().as_bool(), Some(true));
        assert!(o.changes.iter().all(|c| !c.contains("0123456789abcdef")), "key never in changes");
        // The placeholder leaves the stored key alone.
        let mut t2 = t.clone();
        apply_v168_keys(&mut t2, &json!({"webchat": {"widget_key": "«set»"}})).unwrap();
        assert_eq!(toml_at(&t2, "webchat.widget_key").unwrap().as_str(), Some("0123456789abcdef"));
    }

    #[test]
    fn allowed_roots_must_be_absolute_and_not_root() {
        assert!(apply(json!({"files": {"allowed_roots": ["relative/dir"]}})).is_err());
        assert!(apply(json!({"files": {"allowed_roots": ["/"]}})).is_err());
        assert!(apply(json!({"files": {"allowed_roots": ["/srv/../etc"]}})).is_err());
        assert!(apply(json!({"files": {"allowed_roots": ["/./"]}})).is_err());
        // `/srv/a` has no drive letter, so it is not absolute on Windows.
        let abs = if cfg!(windows) { r"C:\srv\a" } else { "/srv/a" };
        let (t, out) = apply(json!({"files": {"allowed_roots": [abs, abs, ""]}})).unwrap();
        assert_eq!(toml_at(&t, "files.allowed_roots").unwrap().as_array().unwrap().len(), 1);
        assert!(out.reprobe_folder_access, "saving roots must re-probe macOS folder access");
        let (_, untouched) = apply(json!({"takeover": {"enabled": true}})).unwrap();
        assert!(!untouched.reprobe_folder_access);
        if cfg!(windows) {
            assert!(apply(json!({"files": {"allowed_roots": [r"C:\"]}})).is_err(), "drive root");
        }
    }

    #[test]
    fn tick_keys_request_a_respawn() {
        let (t, o) = apply(json!({"tick": {"enabled": true, "preset": "conservative", "dns_ttl_secs": 0}})).unwrap();
        assert!(o.reload_ticks);
        assert_eq!(toml_at(&t, "tick.preset").unwrap().as_str(), Some("conservative"));
        assert!(apply(json!({"tick": {"preset": "turbo"}})).is_err());
        let (t, _) = apply(json!({"tick": {"preset": ""}})).unwrap();
        assert!(toml_at(&t, "tick.preset").is_none());
    }

    #[test]
    fn sandbox_section_is_validated_as_a_whole() {
        // tmp + workspace above memory
        assert!(apply(json!({"container": {"sandbox": {"memory_bytes": 1000, "tmp_bytes": 600, "workspace_bytes": 600}}})).is_err());
        assert!(apply(json!({"container.sandbox.when_unavailable": "maybe"})).is_err());
        assert!(apply(json!({"container.sandbox.image": "--privileged"})).is_err());
        let (t, o) = apply(json!({"container": {"sandbox": {"when_unavailable": "run_unsandboxed", "pids": 64}}})).unwrap();
        assert_eq!(toml_at(&t, "container.sandbox.pids").unwrap().as_integer(), Some(64));
        assert_eq!(o.protected.len(), 1);
        assert_eq!(o.protected[0].key, "container.sandbox.when_unavailable");
    }

    #[test]
    fn acp_trusted_is_protected_and_unchanged_value_is_not() {
        let (mut t, o) = apply(json!({"acp": {"trusted": true}})).unwrap();
        assert_eq!(o.protected, vec![ProtectedChange { key: "acp.trusted".into(), before: Value::Null, after: json!(true) }]);
        let o2 = apply_v168_keys(&mut t, &json!({"acp": {"trusted": true}})).unwrap();
        assert!(o2.protected.is_empty());
    }

    #[test]
    fn judge_provider_is_canonicalised_or_refused() {
        for removed in duduclaw_core::runtime_catalog::REMOVED_RUNTIMES {
            let err = apply(json!({"dispatch": {"judge_provider": removed.id, "judge_model": "x"}})).unwrap_err();
            assert!(err.contains(removed.removed_in), "{err}");
        }
        assert!(apply(json!({"dispatch": {"judge_provider": "not-a-runtime"}})).is_err());
    }

    #[test]
    fn telemetry_is_restart_only() {
        let (_, o) = apply(json!({"telemetry": {"otlp_endpoint": "http://127.0.0.1:4317"}})).unwrap();
        assert_eq!(o.restart_required, vec!["telemetry.otlp_endpoint".to_string()]);
        assert!(apply(json!({"telemetry": {"otlp_endpoint": "ftp://x"}})).is_err());
    }

    #[test]
    fn team_roles_accept_synthesizer_and_clear_cleanly() {
        let (mut t, _) = apply(json!({"team": {"enabled": true, "gate": "always-solo",
            "roles": {"synthesizer": {"runtime": "claude", "effort": "HIGH"}}}}))
        .unwrap();
        assert_eq!(toml_at(&t, "team.gate").unwrap().as_str(), Some("always_solo"));
        assert_eq!(toml_at(&t, "team.roles.utility.effort").unwrap().as_str(), Some("high"));
        apply_v168_keys(&mut t, &json!({"team": {"roles": {"utility": {"runtime": "", "effort": ""}}}})).unwrap();
        assert!(toml_at(&t, "team.roles").is_none(), "{t:?}");
        assert!(apply(json!({"team": {"roles": {"planner": {"effort": "huge"}}}})).is_err());
    }

    #[test]
    fn aliases_map_contract_names_to_legacy_params() {
        let p = normalize_legacy_aliases(json!({
            "general": {"log_level": "info"},
            "rotation": {"strategy": "failover"},
            "logging": {"format": "plain"},
            "rotation_strategy": "priority"
        }));
        assert_eq!(p["log_level"], "info");
        assert_eq!(p["rotation_strategy"], "priority", "flat name wins");
        assert_eq!(p["log_format"], "pretty");
    }
    #[test]
    fn owner_self_add_setting_is_boolean_immediate_and_audited() {
        for enabled in [true, false] {
            let (table, outcome) = apply(json!({"knowledge": {"owner_self_add": enabled}})).unwrap();
            assert_eq!(table["knowledge"]["owner_self_add"].as_bool(), Some(enabled));
            assert!(outcome.applied_immediate);
            assert!(outcome.protected.iter().any(|c| c.key == "knowledge.owner_self_add"));
        }
        for invalid in [json!("true"), json!(1), json!([])] {
            assert!(apply(json!({"knowledge.owner_self_add": invalid})).is_err());
        }
    }

    #[test]
    fn mail_requester_approval_setting_is_boolean_and_immediate() {
        for enabled in [true, false] {
            let (table, outcome) = apply(json!({"security.mail_requester_approval": enabled})).unwrap();
            assert_eq!(table["security"]["mail_requester_approval"].as_bool(), Some(enabled));
            assert!(outcome.applied_immediate);
        }
        for invalid in [json!("true"), json!(1), json!([])] {
            assert!(apply(json!({"security.mail_requester_approval": invalid})).is_err());
        }
    }

    #[test]
    fn approval_url_is_validated_and_audited_without_its_value() {
        let (mut table, out) = apply(json!({"approval": {"external_url": "https://workbench.example/review/"}})).unwrap();
        assert_eq!(toml_at(&table, "approval.external_url").and_then(|v| v.as_str()), Some("https://workbench.example/review"));
        assert!(out.applied_immediate);
        assert!(out.restart_required.is_empty());
        assert_eq!(out.protected[0].key, "approval.external_url");
        assert_eq!(out.protected[0].after, json!(true));
        assert_eq!(out.changes, ["approval.external_url"]);
        for bad in [json!(true), json!("https://workbench.example/review?x=1"), json!("https://u:p@workbench.example")] {
            let error = apply(json!({"approval.external_url": bad})).unwrap_err();
            assert!(!error.contains("workbench.example"));
        }
        let out = apply_v168_keys(&mut table, &json!({"approval.external_url": ""})).unwrap();
        assert_eq!(out.protected[0].after, json!(false));
        assert!(toml_at(&table, "approval.external_url").is_none());
    }

    #[test]
    fn dashboard_public_url_is_validated_audited_and_clearable() {
        let (mut t, o) = apply(json!({"dashboard.public_url": " https://example.com/agents/ "})).unwrap();
        assert_eq!(toml_at(&t, "dashboard.public_url").unwrap().as_str(), Some("https://example.com/agents/"));
        assert!(o.applied_immediate);
        assert_eq!(o.protected.len(), 1);
        assert_eq!(o.protected[0].key, "dashboard.public_url");
        for bad in ["/agents", "ftp://example.com", "https://u:p@example.com/a", "https://example.com/a?x=1",
            "https://example.com/a#f", "https://example.com/a/../b", "not a url",
            "http://dashboard.example/agents", "http://192.168.1.20/agents"] {
            assert!(apply(json!({"dashboard": {"public_url": bad}})).is_err(), "{bad}");
        }
        for good in ["http://localhost:18889/agents", "http://127.42.3.4/agents", "http://[::1]/agents", "https://dashboard.example/agents"] {
            assert!(apply(json!({"dashboard": {"public_url": good}})).is_ok(), "{good}");
        }
        assert!(apply(json!({"dashboard": {"public_url": 1}})).is_err());
        apply_v168_keys(&mut t, &json!({"dashboard": {"public_url": ""}})).unwrap();
        assert!(toml_at(&t, "dashboard.public_url").is_none());
    }

    #[test]
    fn recipient_guard_setting_accepts_only_known_modes() {
        for mode in ["off", "shadow", "ask"] {
            let (table, outcome) = apply(json!({"security.recipient_guard": mode})).unwrap();
            assert_eq!(table["security"]["recipient_guard"].as_str(), Some(mode));
            assert!(outcome.applied_immediate);
        }
        for mode in [json!("block"), json!("typo"), json!(true)] {
            assert!(apply(json!({"security.recipient_guard":mode})).is_err());
        }
    }

}

#[cfg(test)]
mod chat_credential_config_tests {
    use super::*;

    #[test]
    fn chat_credential_mode_is_validated_and_hot_applied() {
        for mode in ["audit", "mask"] {
            let mut table = toml::Table::new();
            let result = apply_v168_keys(&mut table, &json!({"security.chat_credentials":mode})).unwrap();
            assert!(result.applied_immediate);
            assert_eq!(toml_at(&table, "security.chat_credentials").and_then(|v| v.as_str()), Some(mode));
        }
        for value in [json!("off"), json!(true), json!(1)] {
            assert!(apply_v168_keys(&mut toml::Table::new(), &json!({"security.chat_credentials":value})).is_err());
        }
    }

    #[test]
    fn run_limits_write_only_requested_keys_and_reject_short_schedules() {
        let mut table = toml::Table::new();
        let out = apply_v168_keys(&mut table, &json!({"goal_defaults": {
            "assign_schedule_max_active": 30, "assign_schedule_min_interval_minutes": 120
        }, "agent_files": {"max_pending_per_user": 2}, "runtime": {"max_timeout_secs": 7200, "default_timeout_secs": 600}})).unwrap();
        assert!(out.applied_immediate);
        assert_eq!(table["goal_defaults"]["assign_schedule_min_interval_minutes"].as_integer(), Some(120));
        assert_eq!(table["agent_files"]["max_pending_per_user"].as_integer(), Some(2));
        apply_v168_keys(&mut table, &json!({"runtime":{"default_timeout_secs":null}})).unwrap();
        assert!(table["runtime"].get("default_timeout_secs").is_none());
        for params in [json!({"goal_defaults.assign_schedule_min_interval_minutes":59}),
            json!({"agent_files.max_pending_per_user":201}), json!({"runtime.max_timeout_secs":14401}),
            json!({"runtime.default_timeout_secs":7201})] {
            assert!(apply_v168_keys(&mut table.clone(), &params).is_err(), "{params}");
        }
    }

}

#[cfg(test)]
mod turn_tests {
    use super::*;
    #[test]
    fn step_policy_rpc_validates_ceiling_and_default_together() {
        let mut t = toml::Table::new();
        apply_v168_keys(&mut t, &json!({"runtime":{"default_max_turns":80,"max_turns_limit":100}})).unwrap();
        assert_eq!(t["runtime"]["default_max_turns"].as_integer(), Some(80));
        for p in [json!({"runtime":{"default_max_turns":101}}), json!({"runtime":{"max_turns_limit":10001}}),
            json!({"runtime":{"default_max_turns":0}}), json!({"runtime":{"max_turns_limit":"200"}})] {
            assert!(apply_v168_keys(&mut t.clone(), &p).is_err());
        }
    }
}

#[cfg(test)]
mod memory_language_tests {
    use super::*;
    #[test]
    fn global_memory_language_writer_validates_choices() {
        for code in duduclaw_core::profile_sections::REPLY_LANGUAGE_CHOICES {
            let mut table = toml::Table::new();
            apply_v168_keys(&mut table, &json!({"memory.language": code})).unwrap();
            assert_eq!(toml_at(&table, "memory.language").and_then(|v| v.as_str()), Some(*code));
        }
        for value in [json!("fr"), json!("zh_TW"), json!(""), json!(true), json!("en\nignore rules")] {
            assert!(apply_v168_keys(&mut toml::Table::new(), &json!({"memory.language": value})).is_err());
        }
    }
}
