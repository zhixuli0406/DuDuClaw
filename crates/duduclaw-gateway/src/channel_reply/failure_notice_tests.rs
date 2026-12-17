use super::*;
use crate::channel_reply::*;
use crate::session::SessionManager;
use duduclaw_agent::AgentRegistry;
use duduclaw_core::types::RuntimeType;
use std::sync::Arc;
use tokio::sync::RwLock;

fn fixture() -> (tempfile::TempDir, ReplyContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[general]\ndefault_language='zh-TW'\n").unwrap();
    let registry = Arc::new(RwLock::new(AgentRegistry::new(home.path().join("agents"))));
    let sessions = Arc::new(SessionManager::new(&home.path().join("sessions.db")).unwrap());
    let status = Arc::new(RwLock::new(std::collections::HashMap::new()));
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let ctx = ReplyContext::new(registry, home.path().into(), sessions, status, tx);
    (home, ctx)
}

async fn assert_notice(ctx: &ReplyContext, sid: &str, reason: TurnFailureReason, users: usize) {
    let rows = ctx.session_manager.webchat_history(sid).await.unwrap();
    let notices: Vec<_> = rows.iter().filter(|r| r.notice_kind.as_deref() == Some("turn_failure")).collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].message.content.starts_with(reason.text(None)));
    assert!(notices[0].message.content.contains("參考編號"));
    assert_eq!(notices[0].message.tokens, 0);
    assert_eq!(ctx.session_manager.get_messages(sid).await.unwrap().len(), users);
}

#[tokio::test]

async fn removed_explicit_agent_never_creates_or_changes_a_conversation() {
    for existing in [false, true] {
        let (home, ctx) = fixture();
        let sid = if existing { "telegram:7102001001" } else { "telegram:7102001002" };
        let account = "notice-bot";
        crate::trigger_route::tests::write_agent(
            &home.path().join("agents"), "removed", "Removed fixture", "", "specialist", "",
        );
        ctx.registry.write().await.scan().await.unwrap();
        crate::channel_reply::entry_gate_test_helpers::bind_fixture_channel_route(
            home.path(), "telegram", account, sid, "sender", "removed",
        );
        let route = crate::channel_routes::admit(&ctx, "telegram", account, sid, "sender").await.unwrap();
        assert!(route.matches("telegram", account, sid, "sender"));
        assert!(route.current(&ctx).await);
        assert_eq!(route.agent(), "removed");
        let stored_session = route.session_id();
        if existing {
            ctx.session_manager.get_or_create(sid, "default").await.unwrap();
            ctx.session_manager.append_message(sid, "user", "old question", 1).await.unwrap();
            ctx.session_manager.append_message(sid, "assistant", "old answer", 1).await.unwrap();
        }
        std::fs::remove_file(home.path().join("agents/removed/agent.toml")).unwrap();
        assert!(!route.current(&ctx).await, "a removed profile must invalidate its route");
        let before = ctx.session_manager.webchat_history(sid).await.unwrap();
        let (reply, failed) = track_failure(crate::channel_routes::scope(Some(route.clone()),
            super::super::inner::build_reply_with_session_inner(
                "question", &ctx, Some("removed"), sid, "sender", None,
            ),
        )).await;
        assert!(!failed, "a display notice must not change the transport failure signal");
        assert_eq!(ctx.session_manager.webchat_history(sid).await.unwrap().len(), before.len());
        assert_eq!(ctx.session_manager.session_agent(sid).await.unwrap().as_deref(), existing.then_some("default"));
        assert!(ctx.session_manager.session_agent(&stored_session).await.unwrap().is_none());
        // The removed profile has already invalidated the exact route. The
        // inner setup text is not a transport authorization or a named reply.
        assert_eq!(reply, crate::channel_routes::SETUP_NOTICE);
        assert!(!reply.contains(SELECTED_AGENT_UNAVAILABLE));
        let guarded = crate::channel_routes::guarded(
            &ctx, Some(&route), account,
            build_guarded_reply_for_agent("question", &ctx, "removed", sid, "sender", None),
        ).await;
        assert!(guarded.text.is_empty());
        assert!(!guarded.still_valid().await);
    }
}

#[tokio::test]
async fn pre_persist_gates_and_silent_drops_leave_no_notice() {
    let (home, ctx) = fixture();
    let sid = "line:early";
    ctx.session_manager.get_or_create(sid, "worker").await.unwrap();
    ctx.session_manager.append_message(sid, "user", "old question", 1).await.unwrap();
    ctx.session_manager.append_message(sid, "assistant", "old answer", 1).await.unwrap();
    std::fs::write(home.path().join("KILLSWITCH.toml"), "[triggers]\nmax_replies_per_minute = 1\n").unwrap();
    assert!(crate::killswitch_triggers::gate_before_reply(&ctx, sid, "sender", "worker").await.is_none());
    assert_eq!(crate::killswitch_triggers::gate_before_reply(&ctx, sid, "sender", "worker").await, Some(String::new()));
    assert!(model_alignment_gate(&ctx, sid, "worker", "t1", "gpt-5.4", RuntimeType::Claude, None).await.is_err());
    assert_eq!(ctx.session_manager.webchat_history(sid).await.unwrap().len(), 2);
    assert!(ctx.session_manager.webchat_history(sid).await.unwrap().iter().all(|r| r.notice_kind.is_none()));
}

async fn bound<F: std::future::Future>(sid: &str, generation: &str, work: F) -> F::Output {
    FAILURE_SESSION.scope(Arc::new(std::sync::Mutex::new(Some((sid.into(), generation.into(), "worker".into())))), work).await
}

#[tokio::test]
async fn late_model_alignment_failure_stays_with_the_stored_user_turn() {
    let (_home, ctx) = fixture();
    let session = ctx.session_manager.get_or_create("slack:late", "worker").await.unwrap();
    ctx.session_manager.append_message("slack:late", "user", "question", 1).await.unwrap();
    bound("slack:late", &session.created_at, async {
    for _ in 0..2 {
        assert!(model_alignment_gate(&ctx, "slack:late", "worker", "t1", "gpt-5.4", RuntimeType::Claude, Some(&session.created_at)).await.is_err());
    }
    }).await;
    assert_notice(&ctx, "slack:late", TurnFailureReason::ModelProviderMismatch, 1).await;
}

#[tokio::test]
async fn active_provider_read_failure_writes_one_fixed_notice() {
    let (home, ctx) = fixture();
    let agent_dir = home.path().join("invalid-private-path");
    std::fs::create_dir(&agent_dir).unwrap();
    std::fs::write(agent_dir.join("agent.toml"), "[invalid TOML").unwrap();
    let session = ctx.session_manager.get_or_create("teams:late", "worker").await.unwrap();
    ctx.session_manager.append_message("teams:late", "user", "question", 1).await.unwrap();
    bound("teams:late", &session.created_at, async {
    for _ in 0..2 {
        assert!(active_provider_gate(&ctx, "teams:late", "worker", "t1", &agent_dir, Some(&session.created_at)).await.is_err());
    }
    }).await;
    assert_notice(&ctx, "teams:late", TurnFailureReason::Unavailable, 1).await;
}

#[tokio::test]
async fn public_widget_always_uses_generic_vocabulary_and_odoo_keeps_notice_suppression() {
    let (_home, ctx) = fixture();
    let sid = "webchat:widget";
    let origin = crate::session_origin::SessionOrigin::of_kind(crate::session_origin::OriginKind::WebchatVisitor);
    ctx.session_manager.get_or_create_with_origin(sid, "worker", &origin).await.unwrap();
    ctx.session_manager.append_message(sid, "user", "question", 1).await.unwrap();
    for reason in [TurnFailureReason::Timeout, TurnFailureReason::Unavailable, TurnFailureReason::SafetyGate] {
        ctx.session_manager.record_turn_failure(sid, "t1", reason, None, None).await.unwrap();
    }
    assert_notice(&ctx, sid, TurnFailureReason::Unknown, 1).await;
    ctx.session_manager.record_turn_failure("odoolivechat:visitor", "t1", TurnFailureReason::Unavailable, None, None).await.unwrap();
    assert!(ctx.session_manager.webchat_history("odoolivechat:visitor").await.unwrap().is_empty());
}

#[tokio::test]
async fn terminal_notices_are_idempotent_across_managers_and_do_not_enter_model_history() {
    let (home, ctx) = fixture();
    let sid = "discord:failure";
    let session = ctx.session_manager.get_or_create(sid, "worker").await.unwrap();
    ctx.session_manager.append_message(sid, "user", "question", 1).await.unwrap();
    let other = SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let (a, b) = tokio::join!(
        ctx.session_manager.record_turn_failure(sid, "t1", TurnFailureReason::Timeout, None, Some(&session.created_at)),
        other.record_turn_failure(sid, "t1", TurnFailureReason::Internal, None, Some(&session.created_at)),
    );
    a.unwrap(); b.unwrap();
    assert_notice(&ctx, sid, TurnFailureReason::Timeout, 1).await;
    // A different turn can settle independently; a stale generation cannot.
    other.record_turn_failure(sid, "t2", TurnFailureReason::Unknown, None, Some("stale-generation")).await.unwrap();
    assert_notice(&ctx, sid, TurnFailureReason::Timeout, 1).await;
    other.record_turn_failure(sid, "t2", TurnFailureReason::Unknown, None, Some(&session.created_at)).await.unwrap();
    assert_eq!(ctx.session_manager.webchat_history(sid).await.unwrap().len(), 3);
    assert_eq!(ctx.session_manager.get_messages(sid).await.unwrap()[0].role, "user");
    assert_eq!(ctx.session_manager.read_last_n_turns_text(sid, 10).await.unwrap(), "user: question\n");
}

#[test]
fn closed_vocabulary_covers_every_reason_and_falls_back_to_traditional_chinese() {
    let reasons = [TurnFailureReason::Timeout, TurnFailureReason::Unavailable, TurnFailureReason::Quota,
        TurnFailureReason::Cancelled, TurnFailureReason::SafetyGate, TurnFailureReason::Internal, TurnFailureReason::Unknown,
        TurnFailureReason::ModelProviderMismatch, TurnFailureReason::AgentConfigUnreadable];
    for language in ["zh-TW", "zh-CN", "zh_CN", "en", "en-US", "en_US", "ja", "ja-JP", "ja_JP"] {
        let words: std::collections::HashSet<_> = reasons.iter().map(|reason| reason.text(Some(language))).collect();
        assert_eq!(words.len(), reasons.len());
        if language.starts_with("zh") {
            assert!(words.iter().all(|text| !text.contains([',', '.']) && text.contains('，') && text.ends_with('。')));
        }
        assert!(words.iter().all(|text| !text.contains("/login") && !text.contains("provider") && !text.contains("stack")));
    }
    for reason in reasons {
        assert_eq!(reason.text(Some("unknown-language")), reason.text(None));
    }
    for reason in reasons {
        assert_eq!(reason.text(Some("en-US")), reason.text(Some("en")));
        assert_eq!(reason.text(Some("ja")), reason.text(Some("ja-JP")));
        assert_eq!(reason.text(Some("zh_CN")), reason.text(Some("zh-CN")));
    }
    assert_eq!(TurnFailureReason::from(FailureReason::Unknown), TurnFailureReason::Unknown);
    assert_eq!(TurnFailureReason::from(FailureReason::Billing), TurnFailureReason::Quota);
}

#[tokio::test]
async fn notice_language_follows_the_existing_global_fixed_message_setting() {
    let (home, ctx) = fixture();
    for language in ["en", "en-US", "ja", "ja-JP", "zh-TW", "zh-CN"] {
        std::fs::write(home.path().join("config.toml"), format!("[general]\ndefault_language='{language}'\n")).unwrap();
        let sid = format!("telegram:{language}");
        let session = ctx.session_manager.get_or_create(&sid, "worker").await.unwrap();
        ctx.session_manager.append_message(&sid, "user", "question", 1).await.unwrap();
        bound(&sid, &session.created_at, persist_failure_notice(&ctx, &sid, "worker", "t1", TurnFailureReason::Timeout, Some(&session.created_at))).await;
        let rows = ctx.session_manager.webchat_history(&sid).await.unwrap();
        assert!(rows[1].message.content.starts_with(TurnFailureReason::Timeout.text(Some(language))));
    }
}

#[tokio::test]
async fn ordinary_unbound_channels_refuse_before_the_failure_notice_seam() {
    for channel in ["line", "telegram", "discord"] {
        let (home, ctx) = fixture();
        crate::trigger_route::tests::write_agent(
            &home.path().join("agents"),
            "worker",
            "Worker",
            "@worker",
            "main",
            "",
        );
        ctx.registry.write().await.scan().await.unwrap();
        let users = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let user = users
            .create_user(
                "unbound-notice@example.test",
                "Unbound member",
                "Synthetic-234567",
                duduclaw_auth::UserRole::Employee,
            )
            .unwrap();
        users
            .bind_channel_identity(&user.id, channel, "sender", true)
            .unwrap();
        users
            .bind_agent(&user.id, "worker", duduclaw_auth::AccessLevel::Operator)
            .unwrap();
        let mut seam = crate::agent_channels::e2e_seam::arm_waiting(home.path());
        let sid = format!("{channel}:unbound");
        assert!(
            crate::channel_routes::admit(&ctx, channel, "unbound-notice-app", &sid, "sender")
                .await
                .is_none()
        );
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            build_guarded_reply_for_agent("question", &ctx, "worker", &sid, "sender", None),
        )
        .await
        .unwrap_or_else(|_| panic!("{channel}: an unbound turn did not stop before the seam"));
        assert!(
            reply.text.starts_with(crate::channel_routes::SETUP_NOTICE),
            "{channel}: {}",
            reply.text
        );
        assert!(
            matches!(
                seam.entered.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "{channel}"
        );
        assert!(
            ctx.session_manager
                .session_agent(&sid)
                .await
                .unwrap()
                .is_none(),
            "{channel}"
        );
        assert!(
            ctx.session_manager
                .webchat_history(&sid)
                .await
                .unwrap()
                .is_empty(),
            "{channel}"
        );
    }
}

#[tokio::test]
async fn all_channels_record_post_contract_empty_output_and_adapter_panic_once() {
    use futures_util::FutureExt;
    for channel in ["line", "telegram", "discord", "webchat"] {
        for panic in [false, true] {
            let (home, ctx) = fixture();
            crate::trigger_route::tests::write_agent(
                &home.path().join("agents"),
                "worker",
                "Worker",
                "@worker",
                "main",
                "",
            );
            std::fs::write(
                home.path().join("config.toml"),
                "[general]\ndefault_agent='worker'\n",
            )
            .unwrap();
            ctx.registry.write().await.scan().await.unwrap();
            let mut seam = crate::agent_channels::e2e_seam::arm_waiting(home.path());
            crate::agent_channels::e2e_seam::empty_or_panicking_reply(home.path(), panic);
            let sid = match channel {
                "telegram" | "discord" => format!("{channel}:7102001003"),
                _ => format!("{channel}:adapter"),
            };
            let account = format!("{channel}-notice-app");
            let route = if channel != "webchat" {
                crate::channel_reply::entry_gate_test_helpers::bind_fixture_channel_route(
                    home.path(),
                    channel,
                    &account,
                    &sid,
                    "sender",
                    "worker",
                );
                let route = crate::channel_routes::admit(&ctx, channel, &account, &sid, "sender")
                    .await
                    .unwrap();
                assert!(route.matches(channel, &account, &sid, "sender"));
                assert!(route.current(&ctx).await);
                assert_eq!(route.agent(), "worker");
                Some(route)
            } else {
                None
            };
            let stored_session = route.as_ref().map_or_else(
                || sid.clone(), crate::channel_routes::InboundRoute::session_id,
            );
            // Both public guarded entry points cover the full adapter scope.
            let work = crate::channel_routes::scope(route, async {
                if channel == "line" {
                    build_guarded_reply_with_session("question", &ctx, &sid, "sender", None).await
                } else {
                    build_guarded_reply_for_agent("question", &ctx, "worker", &sid, "sender", None)
                        .await
                }
            });
            let mut work = Box::pin(std::panic::AssertUnwindSafe(work).catch_unwind());
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                let entered = tokio::select! {
                    received = seam.entered.recv() => received.expect("model seam closed before entry"),
                    _ = work.as_mut() => panic!("{channel}, panic={panic}: finished before entering the seam"),
                };
                assert_eq!(entered.session_id, stored_session);
                entered.release.send(()).unwrap();
                work.await
            }).await.unwrap_or_else(|_| panic!("{channel}, panic={panic}: empty/panic seam did not settle"));
            assert_eq!(result.is_err(), panic);
            match result {
                Ok(reply) => assert!(reply.text.is_empty()),
                Err(payload) => assert_eq!(
                    payload.downcast_ref::<&str>().copied(),
                    Some("adapter panic after user persistence"),
                ),
            }
            assert_notice(&ctx, &stored_session, TurnFailureReason::Internal, 1).await;
            let model_history = ctx.session_manager.get_messages(&stored_session).await.unwrap();
            if stored_session != sid {
                assert!(ctx.session_manager.webchat_history(&sid).await.unwrap().is_empty());
            }
            assert_eq!(model_history.len(), 1, "{channel}, panic={panic}");
            assert_eq!(model_history[0].role, "user");
            assert_eq!(model_history[0].content, "Hello");
        }
    }
}

#[tokio::test]
async fn persisted_notice_does_not_change_the_transport_failure_signal() {
    let (_home, ctx) = fixture();
    let sid = "webchat:live";
    let session = ctx.session_manager.get_or_create(sid, "worker").await.unwrap();
    ctx.session_manager.append_message(sid, "user", "question", 1).await.unwrap();
    let (_, failed) = track_failure(bound(sid, &session.created_at,
        persist_failure_notice(&ctx, sid, "worker", "turn", TurnFailureReason::Quota, Some(&session.created_at)),
    )).await;
    assert!(!failed);
    assert_notice(&ctx, sid, TurnFailureReason::Quota, 1).await;
}

#[tokio::test]
async fn notice_rejects_a_session_owned_by_another_employee() {
    let (_home, ctx) = fixture();
    let sid = "line:other-owner";
    let session = ctx.session_manager.get_or_create(sid, "other").await.unwrap();
    ctx.session_manager.append_message(sid, "user", "old question", 1).await.unwrap();
    bound(sid, &session.created_at, persist_failure_notice(&ctx, sid, "worker", "turn", TurnFailureReason::Internal, Some(&session.created_at))).await;
    assert_eq!(ctx.session_manager.webchat_history(sid).await.unwrap().len(), 1);
    assert_eq!(ctx.session_manager.session_agent(sid).await.unwrap().as_deref(), Some("other"));
}

async fn failed_webchat_reply(ctx: &ReplyContext, sid: &str, reason: FailureReason) -> GuardedReply {
    let session = ctx.session_manager.get_or_create(sid, "worker").await.unwrap();
    ctx.session_manager.append_message(sid, "user", "question", 1).await.unwrap();
    let delivery = Arc::new(super::super::ccr_delivery::CcrTurnDelivery::default());
    super::super::ccr_delivery::CCR_TURN_DELIVERY.scope(delivery.clone(), bound(sid, &session.created_at, async {
        super::super::record_turn_generation(Some(&session.created_at));
        persist_failure_notice(ctx, sid, "worker", "failed-turn", reason.into(), Some(&session.created_at)).await;
        // Repeated terminal handling must still leave only one notice.
        persist_failure_notice(ctx, sid, "worker", "failed-turn", reason.into(), Some(&session.created_at)).await;
    })).await;
    let live = format_fallback_message("Worker", reason, &ctx.home_dir);
    GuardedReply::new(live, None, Vec::new(), Some(super::super::ccr_delivery::TurnRollback {
        delivery, session_mgr: ctx.session_manager.clone(),
    })).await
}

#[tokio::test]
async fn spawn_failure_webchat_persists_one_notice_without_ordinary_legacy_reply() {
    let (home, ctx) = fixture();
    for reason in [FailureReason::SpawnError, FailureReason::BinaryMissing, FailureReason::AuthFailed,
        FailureReason::Timeout, FailureReason::Unknown] {
        let sid = format!("webchat:{}", reason.as_str());
        let reply = failed_webchat_reply(&ctx, &sid, reason).await;
        if reason == FailureReason::SpawnError {
            assert!(reply.text.contains("子程序失敗"));
            assert!(reply.text.contains("~/.duduclaw/debug.log"));
        }
        let live = reply.text.clone();
        reply.persist_webchat(&ctx.session_manager, &sid, &live).await.unwrap();
        let users = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        reply.publish_webchat(&ctx.session_manager, &sid, &users, users.acl_generation().unwrap(),
            &crate::webchat::access::TargetPolicy::test_admin(), &tokio_util::sync::CancellationToken::new()).await.unwrap();
        assert_eq!(reply.text, live, "live diagnostic delivery must remain unchanged");
        assert_eq!(ctx.session_manager.webchat_history(&sid).await.unwrap().len(), 2);
        assert_notice(&ctx, &sid, reason.into(), 1).await;
        let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        let rows: Vec<(i64, Option<String>)> = conn.prepare(
            "SELECT hidden, notice_kind FROM session_messages WHERE session_id=?1 AND role='assistant'",
        ).unwrap().query_map([&sid], |row| Ok((row.get(0)?, row.get(1)?))).unwrap()
            .collect::<Result<_, _>>().unwrap();
        assert_eq!(rows, vec![(1, Some("turn_failure".into()))]);
    }
}

#[tokio::test]
async fn follow_up_history_excludes_spawn_failure_legacy_text() {
    let (_home, ctx) = fixture();
    let sid = "webchat:spawn-follow-up";
    let reply = failed_webchat_reply(&ctx, sid, FailureReason::SpawnError).await;
    reply.persist_webchat(&ctx.session_manager, sid, &reply.text).await.unwrap();
    ctx.session_manager.append_message(sid, "user", "follow-up", 1).await.unwrap();
    let history = ctx.session_manager.get_messages(sid).await.unwrap();
    assert_eq!(history.iter().map(|m| (m.role.as_str(), m.content.as_str())).collect::<Vec<_>>(),
        vec![("user", "question"), ("user", "follow-up")]);
    assert_eq!(ctx.session_manager.read_last_n_turns_text(sid, 10).await.unwrap(),
        "user: question\nuser: follow-up\n");
}

#[tokio::test]
async fn notice_only_webchat_delivery_rejects_recreated_session_before_persist_or_publish() {
    for clear_before_persist in [true, false] {
        let (home, ctx) = fixture();
        let sid = "webchat:notice-cleared";
        let reply = failed_webchat_reply(&ctx, sid, FailureReason::SpawnError).await;
        assert_notice(&ctx, sid, TurnFailureReason::Internal, 1).await;
        let verdict = reply.rollback.as_ref().unwrap().delivery.subscribe();
        let old_generation = ctx.session_manager.turn_generation(sid).await.unwrap().unwrap();
        if !clear_before_persist {
            reply.persist_webchat(&ctx.session_manager, sid, &reply.text).await.unwrap();
        }
        ctx.session_manager.clear_for_user(sid).await.unwrap().expect("cleared");
        let fresh = ctx.session_manager.get_or_create(sid, "worker").await.unwrap();
        assert_ne!(fresh.created_at, old_generation);
        if clear_before_persist {
            assert!(reply.persist_webchat(&ctx.session_manager, sid, &reply.text).await.is_err());
        }
        let users = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        assert!(reply.publish_webchat(&ctx.session_manager, sid, &users, users.acl_generation().unwrap(),
            &crate::webchat::access::TargetPolicy::test_admin(), &tokio_util::sync::CancellationToken::new()).await.is_err());
        assert!(!reply.still_valid().await, "the stale delivery must latch refusal");
        drop(reply);
        assert_eq!(verdict.await, Ok(false), "no successful publication verdict");
        assert!(ctx.session_manager.webchat_history(sid).await.unwrap().is_empty());
        let rows: i64 = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap()
            .query_row("SELECT COUNT(*) FROM session_messages WHERE session_id=?1", [sid], |row| row.get(0)).unwrap();
        assert_eq!(rows, 0, "no diagnostic or notice may enter the fresh conversation");
    }
}

#[tokio::test]
async fn notice_only_webchat_delivery_still_rejects_stale_acl_and_cancellation() {
    let (home, ctx) = fixture();
    let users_path = home.path().join("users.db");
    let users = duduclaw_auth::UserDb::new(&users_path).unwrap();
    let generation = users.acl_generation().unwrap();
    rusqlite::Connection::open(&users_path).unwrap().execute(
        "UPDATE auth_meta SET value=value+1 WHERE key='acl_generation'", [],
    ).unwrap();
    for cancelled in [false, true] {
        let sid = format!("webchat:fenced-{cancelled}");
        let reply = failed_webchat_reply(&ctx, &sid, FailureReason::SpawnError).await;
        reply.persist_webchat(&ctx.session_manager, &sid, &reply.text).await.unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let generation = if cancelled { cancel.cancel(); users.acl_generation().unwrap() } else { generation };
        assert!(reply.publish_webchat(&ctx.session_manager, &sid, &users, generation,
            &crate::webchat::access::TargetPolicy::test_admin(), &cancel).await.is_err());
        assert_notice(&ctx, &sid, TurnFailureReason::Internal, 1).await;
    }
}

#[test]
fn notice_suffix_has_stable_code_and_bounded_reference_but_visitors_only_reference() {
    let id = "12345678-rest-of-full-id";
    for language in ["zh-TW", "en", "ja-JP", "zh-CN"] {
        let normal = TurnFailureReason::MaxTurns.render(Some(language), id, false);
        assert!(normal.ends_with("12345678）"));
        assert!(normal.contains("max_turns"));
        let visitor = TurnFailureReason::MaxTurns.render(Some(language), id, true);
        assert!(!visitor.contains("max_turns"));
        assert!(!visitor.contains("繼續"));
        assert!(visitor.ends_with("12345678）"));
    }
}

#[test]
fn fallback_audit_jsonl_preserves_full_reference_and_reason_code() {
    let home = tempfile::tempdir().unwrap();
    let reference = "12345678-完整參考編號";
    let mut audit = serde_json::json!({"event":"channel_reply_fallback"});
    attach_failure_reference(&mut audit, "max_turns", reference);
    crate::trajectory_guard::append_anomaly(home.path(), &audit).unwrap();
    let line = std::fs::read_to_string(home.path().join("channel_failures.jsonl")).unwrap();
    let stored: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(stored["event"], "channel_reply_fallback");
    assert_eq!(stored["reason_code"], "max_turns");
    assert_eq!(stored["reference_id"], reference);
}

#[tokio::test]
async fn work_partial_is_assistant_context_and_budget_notice_is_display_only() {
    let (_home, ctx) = fixture();
    let sid = "telegram:partial";
    let session = ctx.session_manager.get_or_create(sid, "worker").await.unwrap();
    ctx.session_manager.append_message(sid, "user", "做兩份報表", 1).await.unwrap();
    let outcome = crate::work_outcome::WorkOutcome::MaxTurns { limit:17, partial:"第一份已完成".into() };
    bound(sid, &session.created_at, FAILURE_DETAILS.scope(("max_turns", Some(outcome.clone())), async {
        assert!(persist_work_partial(&ctx, sid, "worker", outcome.partial(), Some(&session.created_at)).await);
        persist_failure_notice(&ctx, sid, "worker", "12345678-full", TurnFailureReason::MaxTurns, Some(&session.created_at)).await;
        assert!(!persist_work_partial(&ctx, sid, "worker", "stale", Some("wrong-generation")).await);
    })).await;
    let context = ctx.session_manager.get_messages(sid).await.unwrap();
    assert_eq!(context.len(), 2);
    assert_eq!(context[1].role, "assistant");
    assert_eq!(context[1].content, "第一份已完成");
    let display = ctx.session_manager.webchat_history(sid).await.unwrap();
    let notice = display.iter().find(|r| r.notice_kind.as_deref() == Some("turn_failure")).unwrap();
    assert!(notice.message.content.contains("17"));
    assert!(notice.message.content.ends_with("（原因代碼：max_turns｜參考編號：12345678）"));
}

#[tokio::test]
async fn model_alignment_refusal_has_a_specific_live_reason_code() {
    let (_home, ctx) = fixture();
    let error = model_alignment_gate(&ctx, "webchat:new", "worker", "turn", "grok-4",
        RuntimeType::Codex, None).await.unwrap_err();
    assert!(error.contains("model_provider_mismatch"), "{error}");
    assert!(error.contains("模型與執行引擎設定不相容"), "{error}");
    assert!(!error.contains("unknown"));
}

#[tokio::test]
async fn unreadable_agent_config_refusal_has_a_specific_code_and_no_detail() {
    let text = crate::entry_gate::EntryRefusal::Config(crate::runtime_config::RuntimeSettingsError::Unreadable)
        .user_text("webchat:operator", Some("zh-TW"), "12345678-turn");
    assert_eq!(TurnFailureReason::AgentConfigUnreadable.code(), "agent_config_unreadable");
    assert!(text.starts_with("無法讀取這位員工的設定"), "{text}");
    assert!(text.ends_with("（原因代碼：agent_config_unreadable｜參考編號：12345678）"), "{text}");
    assert!(!text.contains("agent.toml") && !text.contains('/'), "{text}");
    for language in ["en", "ja-JP", "zh-CN", "zh-TW"] {
        assert!(!TurnFailureReason::AgentConfigUnreadable.text(Some(language)).is_empty());
    }
}
