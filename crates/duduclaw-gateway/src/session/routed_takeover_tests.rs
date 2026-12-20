use std::sync::{Arc, atomic::AtomicUsize};

use duduclaw_auth::{AccessLevel, UserDb};
use duduclaw_core::types::RuntimeType;

use super::*;

const CONVERSATION: &str = "telegram:123:4";
const OTHER_CONVERSATION: &str = "telegram:322";
const APP: &str = "telegram|9000";
const OTHER_APP: &str = "telegram|9001";
const SENDER: &str = "42";
const OTHER_SENDER: &str = "43";

struct Fixture {
    home: tempfile::TempDir,
    ctx: ReplyContext,
    manager: String,
    _registry: crate::runtime_dispatch::testing::RegistryGuard,
    calls: Arc<AtomicUsize>,
}

impl Fixture {
    async fn new() -> Self {
        let (home, ctx, registry, calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(RuntimeType::Codex).await;
        std::fs::write(
            home.path().join("config.toml"),
            "[takeover]\nenabled = true\nduration_minutes = 10\n",
        )
        .unwrap();
        let users = UserDb::new(&home.path().join("users.db")).unwrap();
        let manager = users
            .create_user(
                "routed-manager@example.test",
                "Manager",
                "Synthetic-234567",
                UserRole::Manager,
            )
            .unwrap();
        let other = users
            .create_user(
                "routed-other@example.test",
                "Member",
                "Synthetic-234567",
                UserRole::Employee,
            )
            .unwrap();
        for (user, sender) in [(&manager, SENDER), (&other, OTHER_SENDER)] {
            users
                .bind_channel_identity(&user.id, "telegram", sender, true)
                .unwrap();
            users
                .bind_agent(&user.id, "worker", AccessLevel::Operator)
                .unwrap();
        }
        let state = Self {
            home,
            ctx,
            manager: manager.id,
            _registry: registry,
            calls,
        };
        state.set_routes(
            "initial-route",
            &[
                (
                    "telegram",
                    APP,
                    CONVERSATION,
                    SENDER,
                    &state.manager,
                    "worker",
                ),
                (
                    "telegram",
                    OTHER_APP,
                    CONVERSATION,
                    SENDER,
                    &state.manager,
                    "worker",
                ),
                (
                    "telegram",
                    APP,
                    CONVERSATION,
                    OTHER_SENDER,
                    &other.id,
                    "worker",
                ),
                (
                    "telegram",
                    APP,
                    OTHER_CONVERSATION,
                    OTHER_SENDER,
                    &other.id,
                    "worker",
                ),
            ],
        );
        state
            .ctx
            .session_manager
            .acquire()
            .await
            .execute_batch(SCHEMA)
            .unwrap();
        state
    }

    fn set_routes(&self, operation: &str, bindings: &[(&str, &str, &str, &str, &str, &str)]) {
        let (path, digest) = channel_routes::fixture_plan(self.home.path(), operation, bindings);
        assert_eq!(
            channel_routes::apply(self.home.path(), &path, &digest).unwrap()["state"],
            "current"
        );
    }

    async fn route(&self, account: &str, conversation: &str, sender: &str) -> InboundRoute {
        let route = channel_routes::admit(&self.ctx, "telegram", account, conversation, sender)
            .await
            .expect("verified fixture route");
        assert_eq!(route.agent(), "worker");
        route
    }

    fn scoped<'a>(&'a self, route: &'a InboundRoute, row: &'a Session) -> ScopedSession<'a> {
        ScopedSession::verified(
            &self.ctx,
            route,
            row,
            ("telegram", APP, CONVERSATION, SENDER),
        )
        .unwrap()
    }

    async fn message_count(&self, session: &str) -> usize {
        self.ctx
            .session_manager
            .get_messages(session)
            .await
            .unwrap()
            .len()
    }

    async fn receipts(&self) -> i64 {
        self.ctx
            .session_manager
            .acquire()
            .await
            .query_row(
                "SELECT COUNT(*) FROM routed_takeover_events_v1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }
}

#[tokio::test]
async fn commits_once_and_only_controls_or_expires_the_current_window() {
    let fixture = Fixture::new().await;
    let route = fixture.route(APP, CONVERSATION, SENDER).await;
    let row = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    let exact = fixture.scoped(&route, &row);

    assert_eq!(
        exact
            .apply("opening", 100, Action::Ordinary("first text"))
            .await
            .unwrap(),
        Applied::Recorded
    );
    let state = exact.current().await.unwrap().unwrap();
    assert!(state.active(699));
    assert!(!state.active(700));
    assert_eq!(
        exact
            .apply("opening", 110, Action::Ordinary("replayed text"))
            .await
            .unwrap(),
        Applied::AlreadyRecorded
    );
    assert!(
        exact
            .apply("opening", 115, Action::End(&state.window))
            .await
            .is_err()
    );
    assert_eq!(fixture.message_count(&route.session_id()).await, 1);
    assert_eq!(fixture.receipts().await, 1);
    assert!(!duduclaw_core::takeover_state::is_target_paused(
        fixture.home.path(),
        "telegram",
        "123"
    ));
    assert!(!duduclaw_core::takeover_state::state_path(fixture.home.path()).exists());

    let token = exact.claim_notice("opening", 111).await.unwrap().unwrap();
    assert!(exact.notice_current("opening", &token, 112).await.unwrap());
    assert!(
        exact
            .finish_notice("opening", &token, SendResult::Sent)
            .await
            .unwrap()
    );
    assert!(exact.claim_notice("opening", 113).await.unwrap().is_none());

    assert_eq!(
        exact
            .apply("extend", 120, Action::Extend(&state.window, 2))
            .await
            .unwrap(),
        Applied::Recorded
    );
    assert_eq!(exact.current().await.unwrap().unwrap().deadline, Some(820));
    assert_eq!(
        exact
            .apply("early-expiry", 123, Action::Expire(&state.window))
            .await
            .unwrap(),
        Applied::NoMatchingWindow
    );
    assert_eq!(
        exact
            .apply("end", 125, Action::End(&state.window))
            .await
            .unwrap(),
        Applied::Recorded
    );
    assert!(!exact.current().await.unwrap().unwrap().active(125));
    let handback = exact.claim_notice("end", 126).await.unwrap().unwrap();
    assert!(exact.notice_current("end", &handback, 127).await.unwrap());

    assert_eq!(
        exact
            .apply("second", 130, Action::Ordinary("second text"))
            .await
            .unwrap(),
        Applied::Recorded
    );
    assert!(!exact.notice_current("end", &handback, 131).await.unwrap());
    assert_eq!(
        exact
            .apply("old-end", 131, Action::End(&state.window))
            .await
            .unwrap(),
        Applied::NoMatchingWindow
    );
    let second = exact.current().await.unwrap().unwrap();
    assert!(second.active(729));
    assert!(!second.active(730));
    assert_eq!(
        exact
            .apply("expire", 731, Action::Expire(&second.window))
            .await
            .unwrap(),
        Applied::Recorded
    );
    assert!(exact.claim_notice("second", 732).await.unwrap().is_none());
    let token = exact.claim_notice("expire", 732).await.unwrap().unwrap();
    assert!(exact.notice_current("expire", &token, 733).await.unwrap());
    assert_eq!(fixture.message_count(&route.session_id()).await, 2);
    assert_eq!(fixture.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn refuses_foreign_app_sender_stale_session_and_revoked_epoch_without_writes() {
    let fixture = Fixture::new().await;
    let route = fixture.route(APP, CONVERSATION, SENDER).await;
    // Same agent and provider id alone do not prove ownership.
    let legacy_row = fixture
        .ctx
        .session_manager
        .get_or_create(CONVERSATION, "worker")
        .await
        .unwrap();
    assert!(
        ScopedSession::verified(
            &fixture.ctx,
            &route,
            &legacy_row,
            ("telegram", APP, CONVERSATION, SENDER),
        )
        .is_err()
    );
    assert_eq!(fixture.message_count(&route.session_id()).await, 0);
    assert_eq!(fixture.receipts().await, 0);
    let row = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    let exact = fixture.scoped(&route, &row);
    let foreign_app = fixture.route(OTHER_APP, CONVERSATION, SENDER).await;
    let foreign_sender = fixture.route(APP, CONVERSATION, OTHER_SENDER).await;
    assert!(
        ScopedSession::verified(
            &fixture.ctx,
            &route,
            &row,
            ("telegram", OTHER_APP, CONVERSATION, SENDER)
        )
        .is_err()
    );
    assert!(
        ScopedSession::verified(
            &fixture.ctx,
            &route,
            &row,
            ("telegram", APP, CONVERSATION, OTHER_SENDER)
        )
        .is_err()
    );

    // A legacy hold on the same conversation has no proof of app or sender.
    duduclaw_core::takeover_state::begin(
        fixture.home.path(),
        &duduclaw_core::takeover_state::BeginRequest {
            conversation: CONVERSATION.into(),
            agent_id: "worker".into(),
            holder_user_id: OTHER_SENDER.into(),
            holder_display: "Legacy holder".into(),
        },
        &TakeoverConfig::from_home(fixture.home.path()),
        chrono::Utc::now(),
    )
    .unwrap();
    let legacy_path = duduclaw_core::takeover_state::state_path(fixture.home.path());
    let legacy = std::fs::read(&legacy_path).unwrap();
    assert!(exact.current().await.unwrap().is_none());
    assert_eq!(
        exact
            .apply("start", 100, Action::Ordinary("owned text"))
            .await
            .unwrap(),
        Applied::Recorded
    );
    let state = exact.current().await.unwrap().unwrap();
    let attempt = exact.claim_notice("start", 101).await.unwrap().unwrap();

    for (other, account, sender) in [
        (&foreign_app, OTHER_APP, SENDER),
        (&foreign_sender, APP, OTHER_SENDER),
    ] {
        assert!(
            ScopedSession::verified(
                &fixture.ctx,
                other,
                &row,
                ("telegram", account, CONVERSATION, sender),
            )
            .is_err()
        );
        let foreign_row = other
            .open_turn_session(&fixture.ctx, CONVERSATION)
            .await
            .unwrap();
        assert_ne!(row.id, foreign_row.id);
        let foreign = ScopedSession::verified(
            &fixture.ctx,
            other,
            &foreign_row,
            ("telegram", account, CONVERSATION, sender),
        )
        .unwrap();
        assert!(foreign.current().await.unwrap().is_none());
        let end = foreign
            .apply("foreign-end", 107, Action::End(&state.window))
            .await;
        if sender == SENDER {
            // The manager's other app can act only on its own scope.
            assert_eq!(end.unwrap(), Applied::NoMatchingWindow);
            assert!(foreign.claim_notice("start", 108).await.unwrap().is_none());
        } else {
            assert_eq!(end.unwrap_err(), "takeover requires a current manager");
            // An admitted employee is denied before any notice lookup.
            assert_eq!(
                foreign.claim_notice("start", 108).await.unwrap_err(),
                "takeover requires a current manager",
            );
        }
        assert_eq!(fixture.message_count(&foreign_row.id).await, 0);
    }
    let member = fixture.route(APP, OTHER_CONVERSATION, OTHER_SENDER).await;
    let member_row = member
        .open_turn_session(&fixture.ctx, OTHER_CONVERSATION)
        .await
        .unwrap();
    let member = ScopedSession::verified(
        &fixture.ctx,
        &member,
        &member_row,
        ("telegram", APP, OTHER_CONVERSATION, OTHER_SENDER),
    )
    .unwrap();
    assert!(
        member
            .apply("member", 109, Action::Ordinary("needs manager"))
            .await
            .is_err()
    );

    assert_eq!(fixture.message_count(&route.session_id()).await, 1);
    assert_eq!(fixture.receipts().await, 1);
    assert_eq!(legacy, std::fs::read(&legacy_path).unwrap());
    assert!(
        fixture
            .ctx
            .session_manager
            .clear_for_user(&row.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(exact.notice_current("start", &attempt, 110).await.is_err());
    let replacement = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    assert_ne!(row.created_at, replacement.created_at);
    let replacement = fixture.scoped(&route, &replacement);
    assert!(replacement.current().await.unwrap().is_none());
    assert!(
        replacement
            .apply("start", 112, Action::Ordinary("replay into new row"))
            .await
            .is_err()
    );

    fixture.set_routes("revoke-route", &[]);
    assert!(
        exact
            .finish_notice("start", &attempt, SendResult::Uncertain)
            .await
            .unwrap()
    );
    assert!(
        !exact
            .finish_notice("start", &attempt, SendResult::Sent)
            .await
            .unwrap()
    );
    assert!(
        replacement
            .apply("late", 120, Action::Ordinary("revoked"))
            .await
            .is_err()
    );
    fixture.set_routes(
        "regrant-route",
        &[(
            "telegram",
            APP,
            CONVERSATION,
            SENDER,
            &fixture.manager,
            "worker",
        )],
    );
    let fresh = fixture.route(APP, CONVERSATION, SENDER).await;
    let fresh_row = fresh
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    assert_ne!(fresh_row.id, row.id);
    let fresh = fixture.scoped(&fresh, &fresh_row);
    assert!(fresh.current().await.unwrap().is_none());
    assert!(
        fresh
            .apply("start", 122, Action::Ordinary("replay after regrant"))
            .await
            .is_err()
    );
    assert_eq!(fixture.message_count(&route.session_id()).await, 0);
    assert_eq!(fixture.receipts().await, 1);
    assert_eq!(legacy, std::fs::read(&legacy_path).unwrap());
    assert_eq!(fixture.message_count(&legacy_row.id).await, 0);
}

#[tokio::test]
async fn durable_commit_failure_rolls_back_transcript_pause_and_notice() {
    let fixture = Fixture::new().await;
    let route = fixture.route(APP, CONVERSATION, SENDER).await;
    let row = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    let exact = fixture.scoped(&route, &row);
    {
        let db = fixture.ctx.session_manager.acquire().await;
        db.execute_batch(
            "CREATE TABLE takeover_test_parent (id INTEGER PRIMARY KEY);
             CREATE TABLE takeover_test_child (
                 parent INTEGER REFERENCES takeover_test_parent(id) DEFERRABLE INITIALLY DEFERRED
             );
             CREATE TRIGGER takeover_test_fail_commit AFTER INSERT ON routed_takeover_events_v1
             BEGIN INSERT INTO takeover_test_child(parent) VALUES (99); END;",
        )
        .unwrap();
    }

    // Both inserts run; SQLite itself rejects COMMIT on the deferred FK.
    let failed = exact
        .apply("start", 100, Action::Ordinary("transaction fails"))
        .await;
    assert!(failed.unwrap_err().contains("FOREIGN KEY"));
    assert_eq!(fixture.receipts().await, 0);
    assert_eq!(fixture.message_count(&route.session_id()).await, 0);
    assert!(exact.current().await.unwrap().is_none());
    assert!(exact.claim_notice("start", 100).await.unwrap().is_none());

    fixture
        .ctx
        .session_manager
        .acquire()
        .await
        .execute_batch("DROP TRIGGER takeover_test_fail_commit")
        .unwrap();
    assert_eq!(
        exact
            .apply("start", 102, Action::Ordinary("same event retry"))
            .await
            .unwrap(),
        Applied::Recorded
    );
    assert_eq!(fixture.receipts().await, 1);
    assert_eq!(fixture.message_count(&route.session_id()).await, 1);
}

#[tokio::test]
async fn notice_retry_requires_positive_no_send_evidence_and_survives_reopen() {
    let fixture = Fixture::new().await;
    let route = fixture.route(APP, CONVERSATION, SENDER).await;
    let row = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    let exact = fixture.scoped(&route, &row);
    exact
        .apply("start", 100, Action::Ordinary("only one transcript"))
        .await
        .unwrap();

    let (a, b) = tokio::join!(
        exact.claim_notice("start", 101),
        exact.claim_notice("start", 101),
    );
    let first = match (a.unwrap(), b.unwrap()) {
        (Some(token), None) | (None, Some(token)) => token,
        _ => panic!("one notice attempt must have exactly one owner"),
    };
    assert!(
        exact
            .finish_notice("start", &first, SendResult::DefinitelyNotSent)
            .await
            .unwrap()
    );
    let second = exact.claim_notice("start", 102).await.unwrap().unwrap();
    assert_ne!(first, second);
    assert!(
        !exact
            .finish_notice("start", &first, SendResult::Sent)
            .await
            .unwrap()
    );
    let sessions = Arc::new(SessionManager::new(&fixture.home.path().join("sessions.db")).unwrap());
    let status = Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new()));
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let reopened = ReplyContext::new(
        fixture.ctx.registry.clone(),
        fixture.home.path().to_owned(),
        sessions,
        status,
        tx,
    );
    let recovery = ScopedSession::verified(
        &reopened,
        &route,
        &row,
        ("telegram", APP, CONVERSATION, SENDER),
    )
    .unwrap();

    // A lost worker may have sent already. Merely reopening the DB cannot
    // claim the attempted notice again.
    assert!(recovery.claim_notice("start", 103).await.unwrap().is_none());
    assert!(
        recovery
            .finish_notice("start", &second, SendResult::Uncertain)
            .await
            .unwrap()
    );
    assert!(recovery.claim_notice("start", 104).await.unwrap().is_none());
    assert!(recovery.current().await.unwrap().unwrap().active(104));
    assert_eq!(fixture.message_count(&route.session_id()).await, 1);
    assert_eq!(fixture.receipts().await, 1);
}

#[tokio::test]
async fn takeover_revokes_only_that_routes_in_flight_ordinary_reply() {
    let fixture = Fixture::new().await;
    let route = fixture.route(APP, CONVERSATION, SENDER).await;
    let other = fixture.route(OTHER_APP, CONVERSATION, SENDER).await;
    let row = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    let other_row = other
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    assert_ne!(row.id, other_row.id);

    let old = ordinary_delivery_lease(fixture.home.path(), route.clone()).await;
    let unaffected = ordinary_delivery_lease(fixture.home.path(), other.clone()).await;
    assert!(old.still_valid().await);
    assert!(unaffected.still_valid().await);

    let now = chrono::Utc::now().timestamp();
    let exact = fixture.scoped(&route, &row);
    assert_eq!(
        exact
            .apply("start-fence", now, Action::Ordinary("manager text"))
            .await
            .unwrap(),
        Applied::Recorded,
    );
    assert!(!old.still_valid().await);
    assert!(unaffected.still_valid().await);
    assert!(!allows_ordinary(fixture.home.path(), &route).await);
    assert!(allows_ordinary(fixture.home.path(), &other).await);

    let current = exact.current().await.unwrap().unwrap();
    assert_eq!(
        exact
            .apply("end-fence", now, Action::End(&current.window))
            .await
            .unwrap(),
        Applied::Recorded,
    );
    assert!(allows_ordinary(fixture.home.path(), &route).await);
    assert!(!old.still_valid().await);
    assert!(
        ordinary_delivery_lease(fixture.home.path(), route)
            .await
            .still_valid()
            .await
    );
    assert!(unaffected.still_valid().await);
    assert_eq!(fixture.message_count(&row.id).await, 1);
    assert_eq!(fixture.message_count(&other_row.id).await, 0);
    assert_eq!(fixture.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn takeover_notice_stops_known_pre_send_retries_at_the_bound() {
    let fixture = Fixture::new().await;
    let route = fixture.route(APP, CONVERSATION, SENDER).await;
    let row = route
        .open_turn_session(&fixture.ctx, CONVERSATION)
        .await
        .unwrap();
    let exact = fixture.scoped(&route, &row);
    assert_eq!(
        exact
            .apply("bounded", 100, Action::Ordinary("synthetic"))
            .await
            .unwrap(),
        Applied::Recorded,
    );
    for _ in 0..5 {
        let ticket = exact.claim_notice("bounded", 101).await.unwrap().unwrap();
        assert!(
            exact
                .finish_notice("bounded", &ticket, SendResult::DefinitelyNotSent)
                .await
                .unwrap()
        );
    }
    assert!(exact.claim_notice("bounded", 102).await.unwrap().is_none());
    let conn = fixture.ctx.session_manager.acquire().await;
    let (notice, count): (String, i64) = conn
        .query_row(
            "SELECT notice,attempts FROM routed_takeover_events_v1 e
         JOIN routed_takeover_notice_attempts_v2 a ON a.scope=e.scope AND a.event=e.event",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((notice.as_str(), count), ("review", 5));
}
