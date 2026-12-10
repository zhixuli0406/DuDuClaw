use super::*;

pub(crate) fn clean() -> (NativeTurnRef, NativeThreadRow) {
    let turn = NativeTurnRef {
        home: "/home/native-test".into(), agent_dir: "/home/native-test/agents/worker".into(),
        agent_id: "worker".into(), session_id: "webchat:test".into(), generation: "generation".into(),
        cleanup_revision: 0,
        session_key: "a".repeat(64), runtime: RuntimeType::Codex, gateway_epoch: vec![1; 32],
        enabled: true, protected: false, explore: false, team_role: false, sandboxed: true,
        seal_valid: true, load_failure: None, failover: false, history_valid: true,
        retry_after_failure: false, notice_inserted: false, foreign_turns: false, compressed: false,
        user_message_id: 3, previous_assistant_id: 2, previous_assistant_digest: digest("reply"),
        summarized_through_turn: 0, base_digest: digest("base"), exec_digest: vec![2; 96],
        model: "test-model".into(), effort: "medium".into(), cli_version: "test-cli".into(),
        config_digest: vec![4; 32], base: "base".into(), volatile: "\nknowledge".into(),
        full_system: "base\nknowledge".into(), current: PreparedPrompt::data("next"),
        outcome: Arc::new(Mutex::new(ResumeDecision::Restarted { reason: R::Unguarded })),
        attempted: Arc::new(std::sync::atomic::AtomicBool::new(false)), finalized: false,
    };
    let row = NativeThreadRow {
        runtime: "codex".into(), agent_id: turn.agent_id.clone(), session_key: turn.session_key.clone(),
        native_id: "98d58135-4de4-46a5-863d-3bfcc4ca72b4".into(), gateway_epoch: turn.gateway_epoch.clone(),
        base_digest: turn.base_digest.clone(), exec_digest: turn.exec_digest.clone(), model: turn.model.clone(),
        effort: turn.effort.clone(), cli_version: turn.cli_version.clone(), last_user_message_id: 1,
        last_assistant_message_id: 2, last_assistant_digest: turn.previous_assistant_digest.clone(),
        summarized_through_turn: 0, created_at: "now".into(), last_used_at: "now".into(),
    };
    (turn, row)
}

pub(crate) fn context(turn: &NativeTurnRef) -> RuntimeContext {
    RuntimeContext {
        native: None, home_dir: turn.home.clone(), agent_dir: Some(turn.agent_dir.clone()),
        agent_id: turn.agent_id.clone(), system_prompt: turn.full_system.clone(), model: turn.model.clone(),
        max_tokens: 64, preferred_provider: None, capabilities: None, account_pool: vec![], effort: None,
        effort_by_runtime: Default::default(), explicit_effort: false, default_effort: None,
        allow_cross_family_failover: true, conversation_history: vec![crate::runtime::ConversationTurn {
            trusted_notice: false, role: "assistant".into(), content: "old history sentinel".into(),
        }],
    }
}

#[test]
fn eligibility_accepts_clean_followup() {
    let (mut turn, mut row) = clean();
    for runtime in [RuntimeType::Codex, RuntimeType::Grok] {
        turn.runtime = runtime;
        row.runtime = runtime.as_str().into();
        assert_eq!(eligibility(&turn, Some(&row)), Ok(()));
    }
}

macro_rules! rejects {
    ($name:ident, $reason:ident, $change:expr) => {
        #[test]
        fn $name() {
            let (mut turn, row) = clean();
            ($change)(&mut turn);
            assert_eq!(eligibility(&turn, Some(&row)), Err(R::$reason));
        }
    };
}
rejects!(eligibility_rejects_disabled, Disabled, |t: &mut NativeTurnRef| t.enabled = false);
rejects!(eligibility_rejects_unsupported_runtime, UnsupportedRuntime, |t: &mut NativeTurnRef| t.runtime = RuntimeType::Claude);
rejects!(eligibility_rejects_protected_mode, ProtectedMode, |t: &mut NativeTurnRef| t.protected = true);
rejects!(eligibility_rejects_explore_lane, ExploreLane, |t: &mut NativeTurnRef| t.explore = true);
rejects!(eligibility_rejects_team_role, TeamRole, |t: &mut NativeTurnRef| t.team_role = true);
rejects!(eligibility_rejects_epoch_changed, EpochChanged, |t: &mut NativeTurnRef| t.gateway_epoch[0] ^= 1);
rejects!(eligibility_rejects_seal_invalid, SealInvalid, |t: &mut NativeTurnRef| t.seal_valid = false);
rejects!(eligibility_rejects_failover, Failover, |t: &mut NativeTurnRef| t.runtime = RuntimeType::Grok);
rejects!(eligibility_rejects_history_diverged, HistoryDiverged, |t: &mut NativeTurnRef| t.previous_assistant_digest = digest("edited reply"));
rejects!(eligibility_rejects_retry_after_failure, RetryAfterFailure, |t: &mut NativeTurnRef| t.retry_after_failure = true);
rejects!(eligibility_rejects_notice_inserted, NoticeInserted, |t: &mut NativeTurnRef| t.notice_inserted = true);
rejects!(eligibility_rejects_thread_foreign_turns, ThreadForeignTurns, |t: &mut NativeTurnRef| t.foreign_turns = true);
rejects!(eligibility_rejects_compressed, Compressed, |t: &mut NativeTurnRef| t.summarized_through_turn += 1);
rejects!(eligibility_rejects_instructions_changed, InstructionsChanged, |t: &mut NativeTurnRef| t.base_digest = digest("new base"));
rejects!(eligibility_rejects_permissions_changed, PermissionsChanged, |t: &mut NativeTurnRef| t.exec_digest[32] ^= 1);
rejects!(eligibility_rejects_workdir_changed, WorkdirChanged, |t: &mut NativeTurnRef| t.exec_digest[0] ^= 1);
rejects!(eligibility_rejects_model_changed, ModelChanged, |t: &mut NativeTurnRef| t.model.push_str("-other"));
rejects!(eligibility_rejects_cli_changed, CliChanged, |t: &mut NativeTurnRef| t.cli_version.push_str("-other"));
rejects!(eligibility_rejects_unguarded, Unguarded, |t: &mut NativeTurnRef| t.sandboxed = false);

#[test]
fn eligibility_rejects_no_thread() {
    assert_eq!(eligibility(&clean().0, None), Err(R::NoThread));
}

#[test]
fn eligibility_rejects_cross_agent_session_and_missing_evidence() {
    let changes: [fn(&mut NativeTurnRef); 4] = [
        |t: &mut NativeTurnRef| t.agent_id.push_str("other"),
        |t: &mut NativeTurnRef| t.session_key.push('b'),
        |t: &mut NativeTurnRef| t.previous_assistant_id += 1,
        |t: &mut NativeTurnRef| t.history_valid = false,
    ];
    for change in changes {
        let (mut turn, row) = clean();
        change(&mut turn);
        assert_eq!(eligibility(&turn, Some(&row)), Err(R::HistoryDiverged));
    }
    let (mut turn, mut row) = clean();
    turn.exec_digest.clear();
    row.exec_digest.clear();
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::PermissionsChanged));
    let (mut turn, row) = clean();
    turn.exec_digest[64] ^= 1;
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::Failover));
    let (mut turn, row) = clean();
    turn.effort = "high".into();
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::ModelChanged));
}

#[tokio::test]
async fn non_chat_callers_have_no_native_ref() {
    let (turn, _) = clean();
    let ctx = context(&turn);
    let prompt = turn.current.clone();
    assert!(ctx.native.is_none());
    assert!(super::super::chat::take(&ctx, &prompt, true).is_none());
    super::super::chat::scope(Some(turn), async {
        assert!(super::super::chat::take(&ctx, &prompt, false).is_none());
        let mut other = ctx.clone();
        other.agent_id = "other".into();
        assert!(super::super::chat::take(&other, &prompt, true).is_none());
        assert!(super::super::chat::take(&ctx, &prompt, true).is_some());
        assert!(super::super::chat::take(&ctx, &prompt, true).is_none());
    }).await;
}

#[test]
fn base_digest_excludes_volatile_sections_and_invalid_layout_denies() {
    use crate::runtime::prompt_budget::{PromptLayout, PromptSection as P};
    let split = |tail: &str| {
        let mut layout = PromptLayout::default();
        layout.mark(P::Base, "基本🙂");
        let prompt = format!("基本🙂{tail}");
        layout.mark(P::KnowledgeRules, &prompt);
        let layout = layout.finish(&prompt).unwrap();
        assert!(layout.native_sections("rewritten").is_none());
        layout.native_sections(&prompt).unwrap()
    };
    let a = split("\nknowledge A");
    let b = split("\nknowledge B");
    assert_eq!(digest(a.0), digest(b.0));
    assert_ne!(a.1, b.1);
    let mut invalid = PromptLayout::default();
    invalid.mark(P::Base, "base");
    invalid.invalidate();
    assert!(invalid.finish("base").is_none());
}

#[tokio::test]
async fn history_checks_hidden_failures_undo_edits_and_extra_users() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let (mut turn, mut row) = clean();
    let session = sessions.get_or_create(&turn.session_id, &turn.agent_id).await.unwrap();
    turn.generation = session.created_at;
    sessions.append_message_with_id(&turn.session_id, "user", "first", 1).await.unwrap();
    row.last_assistant_message_id = sessions.append_message_with_id(&turn.session_id, "assistant", "reply", 1).await.unwrap();
    turn.user_message_id = sessions.append_message_with_id(&turn.session_id, "user", "next", 1).await.unwrap();
    super::super::chat::history(&mut turn, &sessions, Some(&row)).await.unwrap();
    assert!(turn.history_valid);
    assert_eq!(eligibility(&turn, Some(&row)), Ok(()));
    sessions.acquire().await.execute("UPDATE session_messages SET content='edited' WHERE id=?1", [row.last_assistant_message_id]).unwrap();
    super::super::chat::history(&mut turn, &sessions, Some(&row)).await.unwrap();
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::HistoryDiverged));
    sessions.acquire().await.execute("UPDATE session_messages SET content='reply',undone_at='now' WHERE id=?1", [row.last_assistant_message_id]).unwrap();
    super::super::chat::history(&mut turn, &sessions, Some(&row)).await.unwrap();
    assert!(!turn.history_valid);
    sessions.acquire().await.execute("UPDATE session_messages SET undone_at=NULL WHERE id=?1", [row.last_assistant_message_id]).unwrap();
    let failure = sessions.append_message_with_id(&turn.session_id, "assistant", "failure", 1).await.unwrap();
    sessions.acquire().await.execute("UPDATE session_messages SET hidden=1,notice_kind='turn_failure' WHERE id=?1", [failure]).unwrap();
    super::super::chat::history(&mut turn, &sessions, Some(&row)).await.unwrap();
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::RetryAfterFailure));
    sessions.acquire().await.execute("UPDATE session_messages SET hidden=0,notice_kind='reminder' WHERE id=?1", [failure]).unwrap();
    super::super::chat::history(&mut turn, &sessions, Some(&row)).await.unwrap();
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::NoticeInserted));
    sessions.acquire().await.execute("UPDATE session_messages SET role='user',notice_kind=NULL WHERE id=?1", [failure]).unwrap();
    super::super::chat::history(&mut turn, &sessions, Some(&row)).await.unwrap();
    assert_eq!(eligibility(&turn, Some(&row)), Err(R::HistoryDiverged));
}

#[test]
fn native_resume_daily_counts_closed_reasons() {
    let home = crate::fs_safe::gateway_test_home();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let store = NativeSessionStore::open(home.path()).unwrap();
    store.record_resume("worker", ResumeDecision::Resumed).unwrap();
    for _ in 0..2 { store.record_resume("worker", ResumeDecision::Restarted { reason: R::PermissionsChanged }).unwrap(); }
    store.record_resume("other", ResumeDecision::Resumed).unwrap();
    let stats = store.resume_stats("worker").unwrap();
    assert_eq!((stats.turns, stats.resumed), (3, 1));
    assert_eq!(stats.top_reasons, vec![crate::native_sessions::types::ReasonCount { reason: R::PermissionsChanged, count: 2 }]);
}

#[test]
fn finalize_binds_actual_permissions_and_rereads_settings() {
    let home = crate::fs_safe::gateway_test_home();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    let dir = home.path().join("agents/worker");
    std::fs::create_dir_all(&dir).unwrap();
    let config = "[runtime]\nprovider='codex'\nnative_resume=true\n";
    std::fs::write(dir.join("agent.toml"), config).unwrap();
    let (mut turn, mut row) = clean();
    turn.home = home.path().into();
    turn.agent_dir = dir.clone();
    turn.config_digest = super::super::chat::effective_config(home.path(), &dir).unwrap().2;
    let store = NativeSessionStore::open(home.path()).unwrap();
    turn.session_key = store.session_key(&turn.session_id, &turn.generation).unwrap();
    turn.gateway_epoch = store.gateway_epoch().to_vec();
    let ctx = context(&turn);
    let mut execution = NativeExecution {
        runtime: RuntimeType::Codex, model: turn.model.clone(), effort: turn.effort.clone(),
        cli_version: turn.cli_version.clone(), sandboxed: true,
        permissions: Some(b"applied sandbox, egress, and MCP artifacts".to_vec()),
        workdir: Some(dir.clone()), account: Some("account-fingerprint".into()), failover: false,
    };
    let (fresh, archive) = turn.finalize(&ctx, &execution).unwrap();
    assert!(archive.is_none());
    assert_eq!(fresh.decision(), ResumeDecision::Restarted { reason: R::NoThread });
    row.exec_digest = fresh.exec_digest;
    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir(source.path().join("sessions")).unwrap();
    std::fs::write(source.path().join("sessions/native.jsonl"), "native state").unwrap();
    store.save(&turn.session_id, &turn.generation, row, source.path()).unwrap();
    let (resumed, archive) = turn.finalize(&ctx, &execution).unwrap();
    assert!(archive.is_some());
    assert_eq!(resumed.decision(), ResumeDecision::Resumed);
    assert!(resumed.resume_input(&ctx).is_some());
    assert!(turn.resume_input(&ctx).is_none()); // Shared telemetry does not authorize the original clone.
    execution.permissions = Some(b"narrower applied permissions".to_vec());
    let (restarted, archive) = turn.finalize(&ctx, &execution).unwrap();
    assert!(archive.is_none());
    assert_eq!(restarted.decision(), ResumeDecision::Restarted { reason: R::PermissionsChanged });
    execution.permissions = None;
    assert!(matches!(turn.finalize(&ctx, &execution), Err(R::PermissionsChanged)));
    execution.permissions = Some(b"applied sandbox, egress, and MCP artifacts".to_vec());
    std::fs::write(dir.join("agent.toml"), config.replace("true", "false")).unwrap();
    assert!(matches!(turn.finalize(&ctx, &execution), Err(R::Disabled)));
    std::fs::write(dir.join("agent.toml"), "[broken").unwrap();
    assert!(matches!(turn.finalize(&ctx, &execution), Err(R::Disabled)));
}

#[tokio::test]
async fn repeated_chat_attempt_cannot_reuse_native_authorization() {
    let (turn, row) = clean();
    let ctx = context(&turn);
    let prompt = turn.current.clone();
    super::super::chat::scope(Some(turn.clone()), async {
        assert!(super::super::chat::take(&ctx, &PreparedPrompt::data("different"), true).is_none());
        let first = super::super::chat::take(&ctx, &prompt, true).unwrap();
        assert!(!first.retry_after_failure);
    }).await;
    super::super::chat::scope(Some(turn), async {
        let retry = super::super::chat::take(&ctx, &prompt, true).unwrap();
        assert_eq!(eligibility(&retry, Some(&row)), Err(R::RetryAfterFailure));
    }).await;
}
