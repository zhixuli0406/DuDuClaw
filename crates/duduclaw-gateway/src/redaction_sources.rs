//! `[redaction.sources]` wiring for the sources other than tool results.
//!
//! The redaction crate decides per [`Source`] whether to redact (`on` /
//! `off` / `selective` / `inherit`). Until v1.68.0 only `ToolResult` was
//! ever constructed on a live path, so the dashboard's 資料來源保護 rows for
//! user messages, the system prompt and cron context did nothing. This
//! module is the one place those call sites go through:
//!
//! - user messages → [`Source::UserChannelInput`] (channel reply, before the
//!   prompt is built);
//! - the assembled system prompt → [`Source::SystemPrompt`] (channel reply);
//! - a cron task's trigger context → [`Source::CronContext`] (cron scheduler);
//! - a delegated agent's reply written into the delegating agent's session
//!   history → [`Source::SubAgentReply`] (dispatcher,
//!   `append_subagent_reply_to_parent_session`). That is the one path where
//!   one agent's output becomes another agent's model context verbatim:
//!   `send_to_agent`, `spawn_agent` and `spawn_ephemeral` replies all return
//!   through it. The pass runs under the agent that owns the session (the
//!   direct parent, or the chain root on a relayed append) and that session
//!   id, so the owner's channel reply restores the tokens like any other.
//!   The copy delivered to the user's channel is the user's own view and is
//!   not redacted. Default mode `inherit` = passthrough (the child already
//!   ran under the same `[redaction]` config); `on` applies the parent's
//!   rules. Replies an agent fetches itself with `check_responses` arrive as
//!   a tool result and follow `tool_results`, not this source.
//!
//! - delivered notices → [`Source::OutboundNotice`], re-redacted under the
//!   landing session's owner before persistence (the channel copy is plaintext).
//!
//! Fail closed: a redaction error means the raw text must not reach the model.
//! Notices return a fixed placeholder; other callers handle the error.

use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, LazyLock, RwLock}};

use duduclaw_redaction::{RedactionManager, Source};

/// Explicit state shared by every source, including callers without ReplyContext.
#[derive(Clone)]
pub enum RedactionState {
    Disabled,
    Active(Arc<RedactionManager>),
    Poisoned,
}

impl RedactionState {
    pub fn from_status(manager: Option<Arc<RedactionManager>>, poisoned: bool) -> Self {
        if poisoned { Self::Poisoned }
        else { manager.map(Self::Active).unwrap_or(Self::Disabled) }
    }

    pub fn manager(&self) -> Result<Option<&Arc<RedactionManager>>, String> {
        match self {
            Self::Disabled => Ok(None),
            Self::Active(manager) => Ok(Some(manager)),
            Self::Poisoned => Err("redaction unavailable".into()),
        }
    }
}

impl From<&RedactionState> for RedactionState {
    fn from(state: &RedactionState) -> Self { state.clone() }
}

// Explicit manager injection is used by isolated tests and source-specific adapters.
impl From<Option<&Arc<RedactionManager>>> for RedactionState {
    fn from(manager: Option<&Arc<RedactionManager>>) -> Self {
        Self::from_status(manager.cloned(), false)
    }
}

// Scope live state to its home: isolated handlers must never borrow another
// gateway's Disabled state or manager. Missing state is resolved fail closed.
static CURRENT: LazyLock<RwLock<HashMap<PathBuf, RedactionState>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn home_key(home: &Path) -> PathBuf {
    home.canonicalize().unwrap_or_else(|_| home.to_owned())
}

pub fn set_current(home: &Path, state: RedactionState) {
    CURRENT.write().unwrap_or_else(|e| e.into_inner()).insert(home_key(home), state);
}

pub fn current(home: &Path) -> RedactionState {
    let Ok(states) = CURRENT.read() else { return RedactionState::Poisoned };
    if let Some(state) = states.get(&home_key(home)) { return state.clone(); }
    drop(states);
    // No installed manager is safe only when the boot classifier confirms off.
    let raw = match std::fs::read_to_string(home.join("config.toml")) {
        Ok(raw) => Some(raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return RedactionState::Poisoned,
    };
    match crate::redaction_integration::classify_redaction_boot(raw.as_deref()) {
        crate::redaction_integration::BootOutcome::Disabled => RedactionState::Disabled,
        crate::redaction_integration::BootOutcome::Enabled(_)
        | crate::redaction_integration::BootOutcome::Poisoned(_) => RedactionState::Poisoned,
    }
}

/// Redact `text` from `source` for `(agent_id, session_id)`. Disabled ⇒
/// the text unchanged; poisoned ⇒ error. `Err` ⇒ the caller must not send the text onward.
pub fn redact_text(
    state: impl Into<RedactionState>,
    agent_id: &str,
    session_id: Option<&str>,
    text: &str,
    source: &Source,
) -> Result<String, String> {
    let state = state.into();
    let manager = state.manager()?;
    let Some(manager) = manager else {
        return Ok(text.to_string());
    };
    let pipeline = manager
        .pipeline(agent_id, session_id.map(str::to_string))
        .map_err(|e| format!("redaction pipeline unavailable: {e}"))?;
    let redacted = pipeline.redact(text, source)
        .map_err(|_| "redaction failed".to_string())?.redacted_text;
    let outcome = manager.check_model_bound(
        &serde_json::Value::String(redacted.clone()), source, None, agent_id, session_id,
    ).map_err(|_| "model-bound check unavailable".to_string())?;
    // Non-tool canary hits are local: keep the conversation alive with a
    // fixed placeholder, while the manager records metadata without a banner.
    if !outcome.canary.is_empty() && !matches!(source, Source::ToolResult { .. }) {
        return Ok(duduclaw_redaction::model_bound::WITHHELD_PLACEHOLDER.into());
    }
    if outcome.action != duduclaw_redaction::model_bound::ModelBoundAction::Audit {
        return Err("model-bound content withheld".into());
    }
    Ok(redacted)
}

/// The body placed into a parent's session instead of a sub-agent reply whose
/// `sub_agent` redaction pass failed (fail closed: the raw text is dropped).
pub const SUB_AGENT_REPLY_WITHHELD: &str =
    "[子代理回覆未載入：去識別化處理失敗，原文已依安全設定擋下]";

/// Redact a delegated agent's reply before it enters the session owned by
/// `owner_agent` (`[redaction.sources] sub_agent`). The pass runs under the
/// owner's agent id and `session_id` so restore on the owner's way out finds
/// the mapping; the audit row's source detail names `responder_agent`.
/// `Err` ⇒ the caller must not place the raw reply into that context.
///
/// Only mode `on` builds a pipeline: every other mode passes the text
/// through in the pipeline too, and checking first keeps the default
/// (`inherit`) byte-identical to the pre-wiring path even when the owner's
/// vault key cannot be loaded.
pub fn redact_sub_agent_reply(
    state: impl Into<RedactionState>,
    owner_agent: &str,
    session_id: &str,
    responder_agent: &str,
    text: &str,
) -> Result<String, String> {
    let state = state.into();
    let manager = state.manager()?;
    let Some(m) = manager else {
        return Ok(text.to_string());
    };
    if m.source_policy().sub_agent.mode != duduclaw_redaction::config::SourceMode::On {
        return Ok(text.to_string());
    }
    redact_text(
        manager,
        owner_agent,
        Some(session_id),
        text,
        &Source::SubAgentReply {
            agent_id: responder_agent.to_string(),
        },
    )
}

/// Safe history body when re-redacting an outbound notice fails.
pub const OUTBOUND_NOTICE_WITHHELD: &str =
    "[通知內容未載入：去識別化處理失敗，原文已依安全設定擋下]";

/// Prepare an already-delivered notice for persistence. Only the landing
/// owner's vault/session receives mappings; the sender is audit metadata.
/// All errors are replaced here so callers can never fall back to plaintext.
/// Only confirmed Disabled or explicit source Off permits plaintext.
/// Poisoned or unsupported non-redacting modes withhold the restored content.
pub fn redact_outbound_notice(
    state: impl Into<RedactionState>,
    landing_owner_agent: &str,
    landing_session: &str,
    sending_agent: &str,
    text: &str,
) -> String {
    let state = state.into();
    let manager = match state.manager() {
        Ok(manager) => manager,
        Err(_) => return OUTBOUND_NOTICE_WITHHELD.to_string(),
    };
    let Some(m) = manager else {
        return text.to_string();
    };
    if m.source_policy().outbound_notice.mode == duduclaw_redaction::config::SourceMode::Off {
        return text.to_string();
    }
    // Inherit/selective cannot guarantee a redaction pass for restored text.
    if m.source_policy().outbound_notice.mode != duduclaw_redaction::config::SourceMode::On {
        return OUTBOUND_NOTICE_WITHHELD.to_string();
    }
    match redact_text(
        manager,
        landing_owner_agent,
        Some(landing_session),
        text,
        &Source::OutboundNotice { agent_id: sending_agent.to_string() },
    ) {
        Ok(redacted) => redacted,
        Err(_) => {
            // Do not log error details: a detector/storage error may contain PII.
            tracing::warn!(reason = "redaction_failed", "Outbound notice content withheld");
            OUTBOUND_NOTICE_WITHHELD.to_string()
        }
    }
}

/// Re-key foreign context into the asking session's vault before prompt
/// encoding. Poisoned state never falls back to restored plaintext.
pub(crate) fn redact_thread_turn(state: &RedactionState, agent: &str,
    source_session: &str, target_session: &str, text: &str) -> String {
    let manager = match state.manager() {
        Ok(manager) => manager,
        Err(_) => return OUTBOUND_NOTICE_WITHHELD.to_owned(),
    };
    let restored = restore_for_user(manager, agent, Some(source_session), text.to_owned());
    redact_outbound_notice(state, agent, target_session, agent, &restored)
}

/// Restore tokens in text bound for the end user's channel (owner caller).
/// Errors return the text unchanged (tokens stay opaque, which is safe).
pub fn restore_for_user(
    manager: Option<&Arc<RedactionManager>>,
    agent_id: &str,
    session_id: Option<&str>,
    text: String,
) -> String {
    let Some(manager) = manager else { return text };
    if !text.contains(duduclaw_redaction::token::TOKEN_PREFIX) {
        return text;
    }
    let Ok(pipeline) = manager.pipeline(agent_id, session_id.map(str::to_string)) else {
        return text;
    };
    pipeline
        .restore(
            &text,
            &duduclaw_redaction::Caller::owner(agent_id),
            duduclaw_redaction::RestoreTarget::UserChannel,
        )
        .unwrap_or(text)
}

/// The GC settings a manager's config asks for (`purge_after_expire_days`
/// from `[redaction]`; intervals stay at the crate defaults).
pub fn gc_config_for(manager: &RedactionManager) -> duduclaw_redaction::GcConfig {
    duduclaw_redaction::GcConfig {
        purge_after_expire_days: manager.purge_after_expire_days(),
        ..duduclaw_redaction::GcConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(home: &std::path::Path, sources: &str, extra: &str) -> Arc<RedactionManager> {
        let src = format!(
            "enabled = true\nprofiles = [\"general\"]\n{extra}\n[sources]\n{sources}\n"
        );
        let cfg: duduclaw_redaction::RedactionConfig = toml::from_str(&src).unwrap();
        Arc::new(
            RedactionManager::open(cfg, duduclaw_redaction::ManagerPaths::under_home(home))
                .unwrap(),
        )
    }

    /// Like [`manager`] but with extra tables after `[sources]`.
    fn manager_with_rules(
        home: &std::path::Path,
        sources: &str,
        tables: &str,
    ) -> Arc<RedactionManager> {
        let src = format!(
            "enabled = true\nprofiles = [\"general\"]\n[sources]\n{sources}\n{tables}"
        );
        let cfg: duduclaw_redaction::RedactionConfig = toml::from_str(&src).unwrap();
        Arc::new(
            RedactionManager::open(cfg, duduclaw_redaction::ManagerPaths::under_home(home))
                .unwrap(),
        )
    }

    #[test]
    fn redaction_sources_canary_is_withheld_locally_even_when_input_redaction_is_off() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "user_input='off'\nsub_agent='on'\noutbound_notice='on'", "");
        std::fs::write(tmp.path().join("redaction/canaries.toml"), "values=['fake-canary']").unwrap();
        for source in [Source::UserChannelInput { channel_id: "webchat".into(), authority: None },
            Source::SystemPrompt { component: "test".into() }, Source::CronContext] {
            assert_eq!(redact_text(Some(&m), "main", Some("s"), "fake-canary", &source).unwrap(),
                duduclaw_redaction::model_bound::WITHHELD_PLACEHOLDER);
        }
        assert_eq!(redact_sub_agent_reply(Some(&m), "main", "s", "child", "fake-canary").unwrap(),
            duduclaw_redaction::model_bound::WITHHELD_PLACEHOLDER);
        assert_eq!(redact_outbound_notice(Some(&m), "main", "s", "child", "fake-canary"),
            duduclaw_redaction::model_bound::WITHHELD_PLACEHOLDER);
        assert!(!tmp.path().join("redaction/canary-alert.json").exists());
        std::fs::write(tmp.path().join("redaction/canaries.toml"), "broken").unwrap();
        assert!(redact_text(Some(&m), "main", Some("s"), "hello", &Source::CronContext).is_err());
    }

    const EMAIL_TEXT: &str = "請寄給 alice@example.com 謝謝";

    #[test]
    fn n1sec_missing_live_manager_distinguishes_boot_poison_from_disabled() {
        for config in ["[redaction]\nenabled=true\nprofiles=['missing']\n", "[redaction\nenabled=true"] {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            let state = current(home.path());
            assert!(matches!(state, RedactionState::Poisoned));
            assert_eq!(redact_outbound_notice(&state, "owner", "s", "sender", EMAIL_TEXT), OUTBOUND_NOTICE_WITHHELD);
            assert!(redact_sub_agent_reply(&state, "owner", "s", "child", EMAIL_TEXT).is_err());
            for source in [Source::CronContext, Source::UserChannelInput { channel_id: "telegram".into(), authority: None },
                Source::SystemPrompt { component: "test".into() }] {
                assert!(redact_text(&state, "owner", Some("s"), EMAIL_TEXT, &source).is_err());
            }
        }
        let home = tempfile::tempdir().unwrap();
        assert!(matches!(current(home.path()), RedactionState::Disabled));
        std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled=false\n").unwrap();
        assert!(matches!(current(home.path()), RedactionState::Disabled));
    }

    #[test]
    fn n1sec_poison_dominates_manager_and_non_redacting_notice_modes_withhold() {
        let home = tempfile::tempdir().unwrap();
        let m = manager(home.path(), "outbound_notice='off'", "");
        let state = RedactionState::from_status(Some(m), true);
        assert_eq!(redact_outbound_notice(&state, "owner", "s", "sender", EMAIL_TEXT), OUTBOUND_NOTICE_WITHHELD);
        for mode in ["inherit", "selective"] {
            let home = tempfile::tempdir().unwrap();
            let m = manager(home.path(), &format!("outbound_notice='{mode}'"), "");
            assert_eq!(redact_outbound_notice(Some(&m), "owner", "s", "sender", EMAIL_TEXT), OUTBOUND_NOTICE_WITHHELD);
        }
    }

    #[test]
    fn outbound_notice_redacts_restored_text_under_landing_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "", "");
        let original = redact_text(
            Some(&m), "sender", Some("cron:1"), EMAIL_TEXT, &Source::CronContext,
        ).unwrap();
        let delivered = restore_for_user(Some(&m), "sender", Some("cron:1"), original);
        assert_eq!(delivered, EMAIL_TEXT);
        let stored = redact_outbound_notice(
            Some(&m), "agnes", "telegram:1", "sender", &delivered,
        );
        assert!(!stored.contains("alice@example.com"), "{stored}");
        assert!(stored.contains(duduclaw_redaction::token::TOKEN_PREFIX));
        assert_eq!(
            restore_for_user(Some(&m), "agnes", Some("telegram:1"), stored),
            EMAIL_TEXT,
        );
        let audit = std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap();
        let notice: serde_json::Value = audit.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|row| row["source_category"] == "outbound_notice").unwrap();
        assert_eq!(notice["agent_id"], "agnes");
        assert_eq!(notice["session_id"], "telegram:1");
        assert_eq!(notice["source_detail"], "sender");
    }

    #[test]
    fn foreign_turn_redaction_restores_in_target_session() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "", "");
        let source = redact_text(Some(&m), "sales", Some("telegram:123"), EMAIL_TEXT, &Source::CronContext).unwrap();
        let state = RedactionState::Active(m.clone());
        let target = redact_thread_turn(&state, "sales", "telegram:123", "webchat:thread", &source);
        assert!(!target.contains("alice@example.com"));
        assert!(target.contains(duduclaw_redaction::token::TOKEN_PREFIX));
        assert_eq!(restore_for_user(Some(&m), "sales", Some("webchat:thread"), target), EMAIL_TEXT);
        assert_eq!(redact_thread_turn(&RedactionState::Poisoned, "sales", "source", "target", EMAIL_TEXT),
            OUTBOUND_NOTICE_WITHHELD);
    }

    #[test]
    fn outbound_notice_failure_returns_only_placeholder() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "", "");
        let keys = tmp.path().join("redaction/keys");
        std::fs::create_dir_all(&keys).unwrap();
        std::fs::write(keys.join("agnes.key"), b"short").unwrap();
        assert_eq!(
            redact_outbound_notice(Some(&m), "agnes", "telegram:1", "sender", EMAIL_TEXT),
            OUTBOUND_NOTICE_WITHHELD,
        );
    }

    #[test]
    fn n1sec_outbound_notice_only_disabled_and_explicit_off_pass_through() {
        assert_eq!(
            redact_outbound_notice(None, "agnes", "telegram:1", "sender", EMAIL_TEXT),
            EMAIL_TEXT,
        );
        for mode in ["off"] {
            let tmp = tempfile::tempdir().unwrap();
            let m = manager(tmp.path(), &format!("outbound_notice = \"{mode}\""), "");
            let keys = tmp.path().join("redaction/keys");
            std::fs::create_dir_all(&keys).unwrap();
            std::fs::write(keys.join("agnes.key"), b"short").unwrap();
            assert_eq!(
                redact_outbound_notice(Some(&m), "agnes", "telegram:1", "sender", EMAIL_TEXT),
                EMAIL_TEXT,
            );
        }
    }

    #[test]
    fn user_input_follows_its_toggle() {
        let tmp = tempfile::tempdir().unwrap();
        let user = Source::UserChannelInput {
            channel_id: "telegram".into(), authority: None
        };
        // Default `off` ⇒ unchanged.
        let m = manager(tmp.path(), "", "");
        let out = redact_text(Some(&m), "main", Some("telegram:1"), EMAIL_TEXT, &user).unwrap();
        assert_eq!(out, EMAIL_TEXT);
        // `on` ⇒ the e-mail becomes a token, and restores for the owner.
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "user_input = \"on\"", "");
        let out = redact_text(Some(&m), "main", Some("telegram:1"), EMAIL_TEXT, &user).unwrap();
        assert!(!out.contains("alice@example.com"), "{out}");
        assert!(out.contains(duduclaw_redaction::token::TOKEN_PREFIX));
        let back = restore_for_user(Some(&m), "main", Some("telegram:1"), out);
        assert_eq!(back, EMAIL_TEXT);
    }

    #[test]
    fn cron_context_default_on_and_can_be_switched_off() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "", "");
        let out =
            redact_text(Some(&m), "main", Some("cron:1"), EMAIL_TEXT, &Source::CronContext).unwrap();
        assert!(!out.contains("alice@example.com"));
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "cron_context = \"off\"", "");
        let out =
            redact_text(Some(&m), "main", Some("cron:1"), EMAIL_TEXT, &Source::CronContext).unwrap();
        assert_eq!(out, EMAIL_TEXT);
    }

    #[test]
    fn system_prompt_selective_skips_rules_not_marked_for_it() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "", "");
        let sp = Source::SystemPrompt {
            component: "channel_reply".into(),
        };
        // `general` rules are not `apply_to_system_prompt` ⇒ untouched.
        assert_eq!(
            redact_text(Some(&m), "main", None, EMAIL_TEXT, &sp).unwrap(),
            EMAIL_TEXT
        );
        // A rule marked `apply_to_system_prompt` fires under `selective`…
        let marked = "[rules.sp_email]\ntype = \"regex\"\npattern = '[a-z]+@example\\.com'\ncategory = \"EMAIL\"\npriority = 60\napply_to_system_prompt = true\n";
        let tmp = tempfile::tempdir().unwrap();
        let m = manager_with_rules(tmp.path(), "", marked);
        assert!(!redact_text(Some(&m), "main", None, EMAIL_TEXT, &sp)
            .unwrap()
            .contains("alice@example.com"));
        // …and not when the source is switched off.
        let tmp = tempfile::tempdir().unwrap();
        let m = manager_with_rules(tmp.path(), "system_prompt = \"off\"", marked);
        assert_eq!(
            redact_text(Some(&m), "main", None, EMAIL_TEXT, &sp).unwrap(),
            EMAIL_TEXT
        );
    }

    #[test]
    fn sub_agent_inherit_and_off_are_byte_identical() {
        // Default (`inherit`) and explicit `off` both pass the reply through.
        for sources in ["", "sub_agent = \"off\"", "sub_agent = \"inherit\""] {
            let tmp = tempfile::tempdir().unwrap();
            let m = manager(tmp.path(), sources, "");
            let out =
                redact_sub_agent_reply(Some(&m), "agnes", "telegram:1", "tl", EMAIL_TEXT).unwrap();
            assert_eq!(out.as_bytes(), EMAIL_TEXT.as_bytes(), "sources={sources:?}");
        }
        assert_eq!(
            redact_sub_agent_reply(None, "agnes", "telegram:1", "tl", EMAIL_TEXT).unwrap(),
            EMAIL_TEXT
        );
    }

    #[test]
    fn sub_agent_on_redacts_under_owner_and_restores_for_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "sub_agent = \"on\"", "");
        let out =
            redact_sub_agent_reply(Some(&m), "agnes", "telegram:1", "tl", EMAIL_TEXT).unwrap();
        assert!(!out.contains("alice@example.com"), "{out}");
        assert!(out.contains(duduclaw_redaction::token::TOKEN_PREFIX));
        // The owner (parent) restores it on its way out to the user...
        let back = restore_for_user(Some(&m), "agnes", Some("telegram:1"), out.clone());
        assert_eq!(back, EMAIL_TEXT);
        // ...and the audit row names the source and the responding agent.
        let audit = std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap();
        assert!(audit.contains("sub_agent_reply"), "{audit}");
        assert!(audit.contains("\"tl\""), "{audit}");
    }

    #[test]
    fn sub_agent_on_fails_closed_when_the_pipeline_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "sub_agent = \"on\"", "");
        // A key file of the wrong length makes the owner's pipeline unbuildable.
        let keys = tmp.path().join("redaction/keys");
        std::fs::create_dir_all(&keys).unwrap();
        std::fs::write(keys.join("agnes.key"), b"short").unwrap();
        let err = redact_sub_agent_reply(Some(&m), "agnes", "telegram:1", "tl", EMAIL_TEXT);
        assert!(err.is_err(), "{err:?}");
        // The same broken key does not affect the default mode.
        let tmp2 = tempfile::tempdir().unwrap();
        let m2 = manager(tmp2.path(), "", "");
        let keys2 = tmp2.path().join("redaction/keys");
        std::fs::create_dir_all(&keys2).unwrap();
        std::fs::write(keys2.join("agnes.key"), b"short").unwrap();
        assert_eq!(
            redact_sub_agent_reply(Some(&m2), "agnes", "telegram:1", "tl", EMAIL_TEXT).unwrap(),
            EMAIL_TEXT
        );
    }

    #[test]
    fn no_manager_is_passthrough_and_gc_reads_purge_days() {
        assert_eq!(
            redact_text(None, "main", None, EMAIL_TEXT, &Source::CronContext).unwrap(),
            EMAIL_TEXT
        );
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), "", "purge_after_expire_days = 7");
        assert_eq!(gc_config_for(&m).purge_after_expire_days, 7);
    }
}
