//! v1.68.0 — value types of the `config.toml` keys the gateway and CLI read,
//! for the raw editor's typed validation (`config.raw.set`).
//!
//! Most `config.toml` sections are read raw (`table.get(..).as_bool()`), and
//! those readers silently treat a wrong-typed value as "absent" — so
//! `port = "eighteen"` would be accepted, saved and then quietly ignored. The
//! raw editor therefore checks every key listed here against its expected
//! TOML type and refuses a mismatch with the line/column of the value.
//! Unknown sections and unknown keys stay allowed (forward compatibility,
//! operator notes); sections with a strict typed struct (`[container.sandbox]`,
//! `[computer_use]`, `[[tick.sources]]`, `[team]`, `[takeover]`,
//! `[redaction]`, `[db_sources]`, `[secret_manager]`, `[odoo_livechat]`,
//! `[memory_privacy]`) are additionally
//! deserialized by `config_raw_rpc::validate_config_table`.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Ty {
    Bool,
    Str,
    /// Non-negative integer.
    UInt,
    /// Port number 1-65535.
    Port,
    /// Float (an integer literal is accepted too).
    Float,
    StrArray,
    Table,
    /// A string that must be one of the listed values (exact match). For
    /// keys whose reader would otherwise fall back silently on a typo.
    OneOf(&'static [&'static str]),
}

/// `[dispatch] strict_reply_parsing` values (WP-G1).
const STRICT_REPLY_PARSING_VALUES: &[&str] = &["off", "shadow", "enforce"];

/// `[action_review] mode` values (2026-10).
const ACTION_REVIEW_MODE_VALUES: &[&str] = &["off", "shadow", "enforce"];

/// `[action_claims] mode` values (`channel_reply::claim_notice`).
const ACTION_CLAIMS_MODE_VALUES: &[&str] = &["notice", "shadow"];

/// `[goal_loop] criteria_ledger` values (WP-G2).
const CRITERIA_LEDGER_VALUES: &[&str] = &["off", "report", "enforce"];

impl Ty {
    fn name(self) -> String {
        match self {
            Ty::Bool => "true or false".to_string(),
            Ty::Str => "a string".to_string(),
            Ty::UInt => "a non-negative integer".to_string(),
            Ty::Port => "a port number (1-65535)".to_string(),
            Ty::Float => "a number".to_string(),
            Ty::StrArray => "an array of strings".to_string(),
            Ty::Table => "a table".to_string(),
            Ty::OneOf(values) => format!("one of \"{}\"", values.join("\", \"")),
        }
    }

    fn accepts(self, v: &toml::Value) -> bool {
        match self {
            Ty::Bool => v.is_bool(),
            Ty::Str => v.is_str(),
            Ty::UInt => v.as_integer().is_some_and(|n| n >= 0),
            Ty::Port => v.as_integer().is_some_and(|n| (1..=65_535).contains(&n)),
            Ty::Float => v.is_float() || v.is_integer(),
            Ty::StrArray => v.as_array().is_some_and(|a| a.iter().all(|x| x.is_str())),
            Ty::Table => v.is_table(),
            Ty::OneOf(values) => v.as_str().is_some_and(|s| values.contains(&s)),
        }
    }
}

use Ty::*;

/// `(section path, key, type)` for every typed key a reader consumes.
pub(crate) const CONFIG_KEY_TYPES: &[(&str, &str, Ty)] = &[
    ("googlechat", "read_attachments_as_sender", Bool),
    ("odoo", "member_credentials", Bool),
    ("odoo_access", "permission_mode", OneOf(&["engine", "follow_odoo_account"])),
    ("odoo_access", "permission_mode_ack", Table),
    ("odoo_access.permission_mode_ack", "by", Str),
    ("odoo_access.permission_mode_ack", "at", Str),
    ("odoo_access", "company_key_agents", StrArray),
    ("odoo_access", "company_key_agents_migrated", Str),
    ("odoo_access", "upgrade_notice_pending", Bool),
    ("odoo_access", "always_refuse", StrArray),
    ("odoo_access", "attachment_max_mb", UInt),
    ("security", "mail_requester_approval", Bool),
    ("auth", "mfa_enforced", Bool),
    ("approval", "skill_ttl_days", UInt),
    ("approval", "external_url", Str),
    ("product", "profile", OneOf(&["standard", "restricted"])),
    ("general", "log_level", Str),
    ("general", "default_agent", Str),
    ("general", "default_language", Str),
    ("general", "company_timezone", Str),
    ("general", "company_timezone_source", Str),
    ("general", "inference_mode", Str),
    ("general", "name", Str),
    ("gateway", "bind", Str),
    ("gateway", "port", Port),
    ("gateway", "auth_token", Str),
    ("gateway", "auth_token_enc", Str),
    ("gateway", "allowed_origins", StrArray),
    ("gateway", "auto_update", Bool),
    ("gateway", "local_auto_login", Bool),
    ("dashboard", "local_auto_login", Bool),
    ("dashboard", "public_url", Str),
    ("server", "mdns_advertise", Bool),
    ("server", "tls", Bool),
    ("rotation", "strategy", Str),
    ("rotation", "cooldown_after_rate_limit_seconds", UInt),
    ("rotation", "health_check_interval_seconds", UInt),
    ("memory", "novelty_gate", Bool),
    ("memory", "graph_embed_seed", Bool),
    ("memory", "graph_embed_seed_top_k", UInt),
    ("memory", "supersession_trust_guard", Bool),
    ("memory", "language", Str),
    ("memory", "recent_actions_enabled", Bool),
    ("memory", "recent_actions_count", UInt),
    ("memory", "working_state_enabled", Bool),
    ("memory", "working_state_handoff_max_bytes", UInt),
    // RM-039 — value rules (known categories, keyword limits) live in
    // `memory_privacy::MemoryPrivacyConfig::validate`, run by
    // `config_raw_rpc::validate_config_table`.
    ("memory_privacy", "excluded_categories", StrArray),
    ("memory_privacy", "custom_keywords", Table),
    ("notify", "daily_digest", Bool),
    ("notify", "daily_digest_at", Str),
    ("notify", "quiet_hours", Str),
    ("skills", "gap_digest_enabled", Bool),
    ("miniapp", "enabled", Bool),
    ("external_status", "enabled", Bool),
    ("knowledge", "enabled", Bool),
    ("knowledge", "owner_self_add", Bool),
    ("knowledge", "max_source_bytes", UInt),
    ("knowledge", "max_source_chars", UInt),
    ("knowledge", "max_sources_per_collection", UInt),
    ("knowledge", "max_collections", UInt),
    ("knowledge", "max_chunks_total", UInt),
    ("knowledge", "extract_timeout_secs", UInt),
    ("knowledge", "extract_memory_mb", UInt),
    ("knowledge", "access_log_retention_days", UInt),
    ("knowledge", "max_collection_bytes", UInt),
    ("knowledge", "max_total_bytes", UInt),
    ("knowledge", "extract_when_unavailable", OneOf(duduclaw_knowledge::limits::EXTRACT_WHEN_UNAVAILABLE_VALUES)),
    ("knowledge", "auto_retrieve", Bool),
    ("knowledge", "inject_budget_chars_max", UInt),
    ("knowledge", "search", Table),
    ("knowledge.search", "rerank_enabled", Bool),
    ("knowledge.search", "abstention_enabled", Bool),
    ("knowledge.search", "rerank_candidates", UInt),
    ("knowledge.search", "min_relevance_score", Float),
    ("knowledge.search", "reranker", OneOf(duduclaw_knowledge::relevance::BACKENDS)),
    ("knowledge", "embedding", Table),
    ("knowledge.embedding", "provider", OneOf(duduclaw_knowledge::embed::config::PROVIDER_VALUES)),
    ("knowledge.embedding", "local_model", Str),
    ("knowledge.embedding", "cloud_model", Str),
    ("knowledge.embedding", "cloud_account", Str),
    ("knowledge.embedding", "cloud_base_url", Str),
    ("knowledge.embedding", "allow_private_endpoint", Bool),
    ("knowledge.embedding", "batch_size", UInt),
    ("knowledge.embedding", "threads", UInt),
    ("knowledge.embedding", "max_vector_rows", UInt),
    ("knowledge.embedding", "idle_unload_minutes", UInt),
    ("knowledge.embedding", "cloud_disclosure_ack", Table),
    ("knowledge_guard", "enabled", Bool),
    ("knowledge_guard", "window_secs", UInt),
    ("knowledge_guard", "max_per_subject", UInt),
    ("topology_evolution", "enabled", Bool),
    ("topology_evolution", "lookback_days", UInt),
    ("topology_evolution", "min_samples", UInt),
    ("topology_evolution", "reject_rate_threshold", Float),
    ("topology_evolution", "observe_hours", UInt),
    ("topology_evolution", "proposal_cooldown_days", UInt),
    ("topology_evolution", "tick_secs", UInt),
    ("topology_evolution", "approval_ttl_secs", UInt),
    ("belief", "flat_band_pct", Float),
    ("belief", "tick_subject_map", Table),
    ("goal_loop", "planner_enabled", Bool),
    ("goal_loop", "iteration_cap_simple", UInt),
    ("goal_loop", "iteration_cap", UInt),
    ("goal_loop", "resume_on_restart", Str),
    ("goal_loop", "soft_cap", UInt),
    ("goal_loop", "wall_clock_hours", UInt),
    ("goal_loop", "max_concurrent", UInt),
    ("goal_loop", "tick_secs", UInt),
    ("goal_loop", "stalled_secs", UInt),
    ("goal_loop", "progress_report_minutes", UInt),
    ("goal_loop", "tool_streak_advisory", Bool),
    ("goal_loop", "criteria_ledger", OneOf(CRITERIA_LEDGER_VALUES)),
    ("dispatch", "enabled", Bool),
    ("dispatch", "policy", Str),
    ("dispatch", "judge", Str),
    ("dispatch", "judge_provider", Str),
    ("dispatch", "judge_model", Str),
    ("dispatch", "judge_command", StrArray),
    ("dispatch", "judge_timeout_secs", UInt),
    ("dispatch", "two_stage_judge", Bool),
    ("dispatch", "strict_reply_parsing", OneOf(STRICT_REPLY_PARSING_VALUES)),
    ("action_review", "mode", OneOf(ACTION_REVIEW_MODE_VALUES)),
    ("action_claims", "mode", OneOf(ACTION_CLAIMS_MODE_VALUES)),
    ("dispatch", "grounding_precheck_enabled", Bool),
    ("dispatch", "grounding_min_overlap_chars", UInt),
    ("dispatch", "admission", Str),
    ("dispatch", "queue_max_depth", UInt),
    ("dispatch", "queue_item_ttl_secs", UInt),
    ("dispatch", "ephemeral_max_active", UInt),
    ("dispatch", "personal_max_concurrent", UInt),
    ("dispatch", "concurrency_lease_ttl_secs", UInt),
    ("dispatch.team_budget", "max_spawns_per_task", UInt),
    ("dispatch.team_budget", "max_turns_per_role", UInt),
    ("dispatch.team_budget", "degrade_order", StrArray),
    ("dispatch_guard", "window_secs", UInt),
    ("dispatch_guard", "max_in_window", UInt),
    ("dispatch_guard", "role_team_max_in_window", UInt),
    ("dispatch_guard", "cooldown_secs", UInt),
    ("dispatch_guard", "max_hop_depth", UInt),
    ("backup", "schedule_enabled", Bool),
    ("backup", "interval_hours", UInt),
    ("backup", "retention_count", UInt),
    ("skill_synthesis", "auto_run", Bool),
    ("skill_synthesis", "dry_run", Bool),
    ("skill_synthesis", "interval_hours", UInt),
    ("skill_synthesis", "lookback_days", UInt),
    ("skill_synthesis", "target_agent", Str),
    ("task_forward_model", "enabled", Bool),
    ("task_forward_model", "calibration_enabled", Bool),
    ("task_forward_model", "held_out_gate_enabled", Bool),
    ("task_forward_model", "rule_induction", Bool),
    ("admin_ai", "enabled", Bool),
    ("admin_ai", "enabled_ack", Table),
    ("admin_ai.enabled_ack", "by", Str),
    ("admin_ai.enabled_ack", "at", Str),
    ("delegation", "policy", Str),
    ("delegation", "require_identity_token", Bool),
    ("delegation", "confidence_routing", Bool),
    ("mail", "enabled", Bool),
    ("mail", "gmail_enabled", Bool),
    ("mail", "gmail_query", Str),
    ("mail", "dropfolder_enabled", Bool),
    ("mail", "poll_interval_secs", UInt),
    ("mail", "default_agent", Str),
    ("mail", "auto_trigger", Bool),
    ("mail", "allowed_senders", StrArray),
    ("mail", "allowed_recipients", StrArray),
    ("mail", "max_body_chars", UInt),
    ("mail", "outbound_ttl_secs", UInt),
    ("webchat", "public_widget", Bool),
    ("webchat", "widget_key", Str),
    ("webchat", "max_total_connections", UInt),
    ("webchat", "max_connections_per_user", UInt),
    ("files", "allowed_roots", StrArray),
    ("night", "llm_enabled", Bool),
    ("tick", "enabled", Bool),
    ("tick", "allow_command_sources", Bool),
    ("tick", "dns_ttl_secs", UInt),
    ("tick", "preset", Str),
    ("acp", "trusted", Bool),
    ("telemetry", "otlp_endpoint", Str),
    ("telemetry", "otlp_protocol", Str),
    ("telemetry", "service_name", Str),
    ("telemetry", "sample_ratio", Float),
    ("telemetry", "otlp_headers", Table),
    ("logging", "format", Str),
    ("integrations", "google_workspace", Bool),
    ("integrations", "github", Bool),
    ("ccr", "enabled", Bool),
    ("ccr", "ttl_seconds", UInt),
    ("ccr", "max_entries", UInt),
    ("ccr", "min_compress_bytes", UInt),
    ("ccr", "builtin_sources", Bool),
    ("decision", "enabled", Bool),
    ("decision", "task_board_shadow", Bool),
    ("decision", "task_board_shadow_every_hours", UInt),
    ("decision", "task_board_retention_days", UInt),
    ("decision", "task_board_horizon_days", UInt),
    ("decision", "task_board_queue", Str),
    ("office", "delivery_gate", Bool),
    ("office", "undeclared_file_sweep", Table),
    ("office.undeclared_file_sweep", "telegram", Bool),
    ("office.undeclared_file_sweep", "discord", Bool),
    ("office.undeclared_file_sweep", "slack", Bool),
    ("office.undeclared_file_sweep", "whatsapp", Bool),
    ("office.undeclared_file_sweep", "feishu", Bool),
    ("office.undeclared_file_sweep", "webchat", Bool),
    ("office", "delivery_gate_placeholder_block", Bool),
    ("api", "anthropic_api_key", Str),
    ("api", "anthropic_api_key_enc", Str),
    ("runtime", "utility_provider", Str),
    ("runtime", "default_timeout_secs", UInt),
    ("runtime", "default_idle_timeout_secs", UInt),
    ("runtime", "max_timeout_secs", UInt),
    ("runtime", "default_max_turns", UInt),
    ("runtime", "max_turns_limit", UInt),
    ("goal_defaults", "assign_schedule_max_active", UInt),
    ("goal_defaults", "assign_schedule_min_interval_minutes", UInt),
    ("agent_files", "review_daily_limit", UInt),
    ("agent_files", "review_daily_limit_per_user", UInt),
    ("agent_files", "review_daily_limit_per_agent", UInt),
    ("agent_files", "checks_per_minute", UInt),
    ("agent_files", "max_pending_per_user", UInt),

    ("runtime", "utility_model", Str),
    ("proactive", "natural_timing", Bool),
    ("evolution", "fault_attribution", Bool),
    ("evolution", "eval_suites_root", Str),
    ("evolution", "eval_binary", Str),
    ("evolution", "require_causal_evidence", Bool),
    ("voice", "stt_provider", Str),
    ("voice", "stt_base_url", Str),
    ("voice", "stt_model", Str),
    ("voice", "stt_command", Str),
    ("voice", "stt_api_key", Str),
    ("voice", "stt_api_key_enc", Str),
    ("causal", "audit_ingest", Bool),
    ("account_budget", "timezone", Str),
    ("account_loading", "inherit_host_credentials", Bool),
    ("goal_defaults", "baseline_boundary", Str),
    ("task_board", "review_wip_limit", UInt),
    // RM-173 — range (0..=3650) checked by `session_retention::validate_table`.
    ("sessions", "archive_after_days", UInt),
    ("sessions", "purge_after_days", UInt),
    // RM-256: persistent cron queue and concurrency settings (ranges match CronConfig).
    ("cron", "max_concurrent", UInt),
    ("cron", "max_concurrent_cron", UInt),
    ("cron", "max_queue_wait_secs", UInt),
    ("cron", "max_queue_depth", UInt),
    ("cron", "interactive_priority", Bool),
    ("cron", "interactive_cron_concurrency", UInt),
    ("cron", "max_defer_secs", UInt),
    ("cron", "interactive_cooldown_secs", UInt),
];

/// Check every listed key that is present. `text` is the file the table was
/// parsed from, used for the line/column of the offending value.
#[cfg(test)]
pub(crate) fn check_config_types(text: &str, table: &toml::Table) -> Result<(), String> {
    check_config_types_with_stored(text, table, None)
}

pub(crate) fn check_config_types_with_stored(
    text: &str, table: &toml::Table, stored: Option<&toml::Table>,
) -> Result<(), String> {
    // These readers historically clamp legacy values. Only edits to a limit
    // opt into the new validation, so unrelated raw saves remain possible.
    let unchanged_legacy_limit = |section: &str, key: &str| {
        let legacy = matches!((section, key),
            ("goal_defaults", "assign_schedule_max_active" | "assign_schedule_min_interval_minutes")
            | ("agent_files", "review_daily_limit" | "review_daily_limit_per_user"
                | "review_daily_limit_per_agent" | "checks_per_minute" | "max_pending_per_user"));
        legacy && stored.is_some_and(|old| old.get(section).and_then(|v| v.get(key))
            == table.get(section).and_then(|v| v.get(key)))
    };
    for (section, key, ty) in CONFIG_KEY_TYPES {
        if unchanged_legacy_limit(section, key) { continue; }
        let mut cur = Some(table);
        for seg in section.split('.') {
            cur = cur.and_then(|t| t.get(seg)).and_then(|v| v.as_table());
        }
        let Some(value) = cur.and_then(|t| t.get(*key)) else { continue };
        if !ty.accepts(value) {
            return Err(format!(
                "[{section}] {key} must be {}{}",
                ty.name(),
                location(text, section, key)
            ));
        }
    }
    for (section, key, min, max) in [
        ("approval", "skill_ttl_days", 1, 30),
        ("runtime", "default_timeout_secs", 30, 14400),
        ("runtime", "max_timeout_secs", 60, 14400),
        ("runtime", "default_max_turns", 1, 10000),
        ("runtime", "max_turns_limit", 1, 10000),
        ("goal_defaults", "assign_schedule_max_active", 0, 200),
        ("goal_defaults", "assign_schedule_min_interval_minutes", 60, 10080),
        ("agent_files", "review_daily_limit", 0, 100000),
        ("agent_files", "review_daily_limit_per_user", 0, 100000),
        ("agent_files", "review_daily_limit_per_agent", 0, 100000),
        ("agent_files", "checks_per_minute", 1, 1000),
        ("agent_files", "max_pending_per_user", 1, 200),
        ("cron", "max_concurrent", 1, 64),
        ("cron", "max_concurrent_cron", 1, 64),
        ("cron", "max_queue_wait_secs", 60, 86400),
        ("cron", "max_queue_depth", 10, 2000),
        ("cron", "interactive_cron_concurrency", 0, 64),
        ("cron", "max_defer_secs", 30, 3600),
        ("cron", "interactive_cooldown_secs", 0, 60),
        ("webchat", "max_total_connections", 10, 10000),
        ("webchat", "max_connections_per_user", 1, 50),
    ] {
        if unchanged_legacy_limit(section, key) { continue; }
        if let Some(value) = table.get(section).and_then(|v| v.get(key)) {
            if !value.as_integer().is_some_and(|n| (min..=max).contains(&n)) {
                return Err(format!("[{section}] {key} must be between {min} and {max}"));
            }
        }
    }
    if let Some(cron_table) = table.get("cron").and_then(|v| v.as_table()) {
        let effective_max = cron_table
            .get("max_concurrent")
            .or_else(|| cron_table.get("max_concurrent_cron"))
            .and_then(|v| v.as_integer())
            .unwrap_or(crate::cron_config::DEFAULT_MAX_CONCURRENT as i64);
        if let Some(ic) = cron_table
            .get("interactive_cron_concurrency")
            .and_then(|v| v.as_integer())
        {
            if ic > effective_max {
                return Err(format!(
                    "[cron] interactive_cron_concurrency ({ic}) cannot exceed max_concurrent ({effective_max})"
                ));
            }
        }
        let effective_wait = cron_table
            .get("max_queue_wait_secs")
            .and_then(|v| v.as_integer())
            .unwrap_or(crate::cron_config::DEFAULT_MAX_QUEUE_WAIT_SECS as i64);
        if let Some(defer) = cron_table
            .get("max_defer_secs")
            .and_then(|v| v.as_integer())
        {
            if defer > effective_wait {
                return Err(format!(
                    "[cron] max_defer_secs ({defer}) cannot exceed max_queue_wait_secs ({effective_wait})"
                ));
            }
        }
    }
    crate::runtime_config::idle_policy_from_table(table)?;
    crate::runtime_config::TimeoutPolicy::from_table(table)?;
    duduclaw_core::turn_limits::TurnPolicy::validate(table)?;
    duduclaw_knowledge::relevance::validate_config(table)?;
    Ok(())
}

/// ` (line L, column C)` of `[section] key`'s value, from an
/// immutable `toml_edit` parse (which keeps spans); "" when not found.
fn location(text: &str, section: &str, key: &str) -> String {
    let Ok(doc) = toml_edit::ImDocument::parse(text) else { return String::new() };
    let mut cur: Option<&dyn toml_edit::TableLike> = Some(doc.as_table());
    for seg in section.split('.') {
        cur = cur.and_then(|t| t.get(seg)).and_then(|i| i.as_table_like());
    }
    let span = cur.and_then(|t| t.get(key)).and_then(|i| i.span());
    match span {
        Some(span) => {
            let before = &text[..span.start.min(text.len())];
            format!(
                " (line {}, column {})",
                before.matches('\n').count() + 1,
                before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1
            )
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_budget_timezone_requires_string() {
        check("[account_budget]\ntimezone = 'Asia/Taipei'\n").unwrap();
        let error = check("[account_budget]\ntimezone = 42\n").unwrap_err();
        assert!(error.contains("[account_budget] timezone") && error.contains("line 2"), "{error}");
    }

    #[test]
    fn odoo_member_credentials_is_boolean() {
        check("[odoo]\nmember_credentials=true\n").unwrap();
        check("[odoo]\nmember_credentials=false\n").unwrap();
        assert!(check("[odoo]\nmember_credentials='true'\n").is_err());
    }

    fn check(text: &str) -> Result<(), String> {
        check_config_types(text, &text.parse().unwrap())
    }

    #[test]
    fn knowledge_search_schema_validates_types_and_ranges() {
        check(
            "[knowledge.search]\nmin_relevance_score = 0.18\nrerank_candidates = 30\n\
             rerank_enabled = true\nabstention_enabled = false\nreranker = 'lexical'\n",
        ).unwrap();
        for (key, values) in [
            ("min_relevance_score", &["nan", "inf", "-inf", "-0.01", "1.01", "'0.18'", "true"][..]),
            ("rerank_candidates", &["-1", "0", "51", "1.5", "'30'"][..]),
            ("rerank_enabled", &["1", "'true'"][..]),
            ("abstention_enabled", &["1", "'true'"][..]),
            ("reranker", &["'unknown'", "1"][..]),
        ] {
            for value in values {
                let error = check(&format!("[knowledge.search]\n{key} = {value}\n")).unwrap_err();
                assert!(error.contains("[knowledge.search]") && error.contains(key), "{error}");
            }
        }
    }

    #[test]
    fn skill_ttl_schema_requires_integer_in_range() {
        for value in ["1", "30"] {
            check(&format!("[approval]\nskill_ttl_days = {value}\n")).unwrap();
        }
        for value in ["0", "31", "1.5", "\"7\"", "true"] {
            assert!(check(&format!("[approval]\nskill_ttl_days = {value}\n")).is_err());
        }
    }

    #[test]
    fn wrong_types_are_refused_with_a_location() {
        let e = check("[gateway]\nbind = \"127.0.0.1\"\nport = \"eighteen\"\n").unwrap_err();
        assert!(e.contains("[gateway] port") && e.contains("line 3"), "{e}");
        assert!(check("[gateway]\nlocal_auto_login = \"no\"\n").is_err());
        assert!(check("[night]\nllm_enabled = \"nah\"\n").is_err());
        assert!(check("[gateway]\nport = 70000\n").is_err());
        assert!(check("[dispatch.team_budget]\nmax_spawns_per_task = -1\n").is_err());
        // RM-064: a quoted "true" would silently read as off — refuse it.
        assert!(check("[external_status]\nenabled = \"true\"\n").is_err());
        check("[external_status]\nenabled = true\n").unwrap();
    }

    #[test]
    fn strict_reply_parsing_is_an_optional_string_enum() {
        for v in ["off", "shadow", "enforce"] {
            check(&format!("[dispatch]\nstrict_reply_parsing = \"{v}\"\n")).unwrap();
        }
        check("[dispatch]\ntwo_stage_judge = true\n").unwrap();
        let e = check("[dispatch]\nstrict_reply_parsing = \"enforced\"\n").unwrap_err();
        assert!(e.contains("strict_reply_parsing") && e.contains("\"enforce\""), "{e}");
        assert!(check("[dispatch]\nstrict_reply_parsing = true\n").is_err());
    }

    #[test]
    fn criteria_ledger_is_an_optional_string_enum() {
        for v in ["off", "report", "enforce"] {
            check(&format!("[goal_loop]\ncriteria_ledger = \"{v}\"\n")).unwrap();
        }
        let e = check("[goal_loop]\ncriteria_ledger = \"shadow\"\n").unwrap_err();
        assert!(e.contains("criteria_ledger") && e.contains("\"report\""), "{e}");
        assert!(check("[goal_loop]\ncriteria_ledger = false\n").is_err());
    }

    #[test]
    fn action_claims_mode_is_an_optional_string_enum() {
        for v in ["notice", "shadow"] {
            check(&format!("[action_claims]\nmode = \"{v}\"\n")).unwrap();
        }
        check("[action_claims]\n").unwrap();
        let e = check("[action_claims]\nmode = \"enforce\"\n").unwrap_err();
        assert!(e.contains("[action_claims] mode") && e.contains("\"notice\""), "{e}");
        assert!(check("[action_claims]\nmode = false\n").is_err());
    }

    #[test]
    fn right_types_and_unknown_keys_pass() {
        check("[gateway]\nport = 18889\nfuture_key = \"x\"\n[belief]\nflat_band_pct = 1\n[mystery]\nx = 1\n").unwrap();
    }

    #[test]
    fn unchanged_legacy_limits_do_not_block_unrelated_raw_edits() {
        let old = "[goal_defaults]\nassign_schedule_min_interval_minutes=5\n[agent_files]\nreview_daily_limit=100001\nchecks_per_minute=0\n";
        let stored: toml::Table = old.parse().unwrap();
        let text = format!("{old}[gateway]\nport=18889\n");
        check_config_types_with_stored(&text, &text.parse().unwrap(), Some(&stored)).unwrap();
        for (key, invalid, replacement) in [
            ("assign_schedule_min_interval_minutes", "5", "6"),
            ("review_daily_limit", "100001", "100002"),
            ("checks_per_minute", "0", "1001"),
        ] {
            let changed = text.replace(&format!("{key}={invalid}"), &format!("{key}={replacement}"));
            assert!(check_config_types_with_stored(&changed, &changed.parse().unwrap(), Some(&stored)).is_err(), "{key}");
        }
    }

    #[test]
    fn run_schedule_and_review_limit_ranges_are_checked() {
        for (section, key, min, max) in [
            ("runtime", "max_timeout_secs", 60, 14400),
        ("runtime", "default_max_turns", 1, 10000),
        ("runtime", "max_turns_limit", 1, 10000),
            ("goal_defaults", "assign_schedule_max_active", 0, 200),
            ("goal_defaults", "assign_schedule_min_interval_minutes", 60, 10080),
            ("agent_files", "review_daily_limit", 0, 100000),
            ("agent_files", "review_daily_limit_per_user", 0, 100000),
            ("agent_files", "review_daily_limit_per_agent", 0, 100000),
            ("agent_files", "checks_per_minute", 1, 1000),
            ("agent_files", "max_pending_per_user", 1, 200),
        ] {
            let paired = match key {
                "default_max_turns" => "max_turns_limit=10000\n",
                "max_turns_limit" => "default_max_turns=1\n",
                _ => "",
            };
            for n in [min, max] { check(&format!("[{section}]\n{key}={n}\n{paired}")).unwrap(); }
            for n in [min - 1, max + 1] { assert!(check(&format!("[{section}]\n{key}={n}\n{paired}")).is_err()); }
        }
        assert!(check("[runtime]\ndefault_timeout_secs=3601\n").is_err());
        assert!(check("[runtime]\nmax_timeout_secs=600\ndefault_timeout_secs=601\n").is_err());
    }

    #[test]
    fn cron_queue_schema_validates_types_ranges_and_cross_field_bounds() {
        check(
            "[cron]\nmax_concurrent = 8\nmax_queue_wait_secs = 1800\nmax_queue_depth = 200\n\
             interactive_priority = true\ninteractive_cron_concurrency = 2\n\
             max_defer_secs = 300\ninteractive_cooldown_secs = 5\n",
        )
        .unwrap();
        check("[cron]\nmax_concurrent_cron = 4\n").unwrap();

        for bad in [
            "[cron]\nmax_concurrent = 0\n",
            "[cron]\nmax_concurrent = 65\n",
            "[cron]\nmax_concurrent_cron = 0\n",
            "[cron]\nmax_concurrent_cron = 65\n",
            "[cron]\nmax_queue_wait_secs = 59\n",
            "[cron]\nmax_queue_wait_secs = 86401\n",
            "[cron]\nmax_queue_depth = 9\n",
            "[cron]\nmax_queue_depth = 2001\n",
            "[cron]\nmax_defer_secs = 29\n",
            "[cron]\nmax_defer_secs = 3601\n",
            "[cron]\ninteractive_cooldown_secs = 61\n",
            "[cron]\ninteractive_priority = \"yes\"\n",
            "[cron]\nmax_queue_wait_secs = 120\nmax_defer_secs = 180\n",
            "[cron]\nmax_concurrent = 2\ninteractive_cron_concurrency = 3\n",
        ] {
            assert!(check(bad).is_err(), "expected schema refusal for: {bad}");
        }
    }

    #[test]
    fn webchat_connection_limit_schema_checks_types_and_bounds() {
        check("[webchat]\nmax_total_connections = 100\nmax_connections_per_user = 5\n").unwrap();
        check("[webchat]\nmax_total_connections = 10\nmax_connections_per_user = 1\n").unwrap();
        check("[webchat]\nmax_total_connections = 10000\nmax_connections_per_user = 50\n").unwrap();
        assert!(check("[webchat]\nmax_total_connections = 9\n").is_err());
        assert!(check("[webchat]\nmax_total_connections = 10001\n").is_err());
        assert!(check("[webchat]\nmax_total_connections = \"100\"\n").is_err());
        assert!(check("[webchat]\nmax_connections_per_user = 0\n").is_err());
        assert!(check("[webchat]\nmax_connections_per_user = 51\n").is_err());
        assert!(check("[webchat]\nmax_connections_per_user = \"5\"\n").is_err());
    }

}
