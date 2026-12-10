//! Exercise real disclosure/continuation gates, not a duplicate policy function.
use super::*;
use crate::handlers::MethodHandler;
use crate::protocol::WsFrame;
use crate::session_origin::OriginKind;
use duduclaw_auth::{AccessLevel, JwtConfig, UserDb, UserRole, acl::ContextOrigin};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::RwLock;

const SINCE: &str = "2026-12-01T00:00:00+00:00";
const MARKER: &str = "matrix-visible-source";

#[derive(Clone, Copy, Debug)]
enum Kind { Webchat, Direct, Group, Background }

#[derive(Clone, Copy, Debug)]
enum Action { List, Read, Continue, LiveSubscribe }

// List/read mean disclosure of this source in the member thread, not whether
// an otherwise valid request can return an empty list/history. Continue is the
// separate chat.sessions.continue operation, whose source must be a verified DM.
const CASES: &[(Kind, [bool; 4])] = &[
    (Kind::Webchat, [true, true, false, true]),
    (Kind::Direct, [true, true, true, true]),
    (Kind::Group, [false, false, false, false]),
    (Kind::Background, [false, false, false, false]),
];
const ACTIONS: [Action; 4] = [Action::List, Action::Read, Action::Continue, Action::LiveSubscribe];

struct Fixture {
    home: tempfile::TempDir,
    handler: MethodHandler,
    db: Arc<UserDb>,
    sessions: Arc<SessionManager>,
    owner: UserContext,
    other: UserContext,
    thread: MemberThread,
    source: String,
    surface: &'static str,
}

impl Fixture {
    async fn new(role: UserRole, kind: Kind) -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[people]\n[member_api_keys]\nenabled=true\nallow_conversation_content=true\n").unwrap();
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let owner = db.create_user("matrix-owner@test.invalid", "Owner", "Test-Password-12345", role.clone()).unwrap();
        let other = db.create_user("matrix-other@test.invalid", "Other", "Test-Password-12345", role).unwrap();
        for user in [&owner, &other] {
            db.bind_agent(&user.id, "sales", AccessLevel::Operator).unwrap();
        }
        db.bind_channel_identity(&owner.id, "telegram", "123", true).unwrap();
        Connection::open(home.path().join("users.db")).unwrap().execute(
            "UPDATE channel_identities SET verified_at=?1 WHERE user_id=?2",
            params![chrono::DateTime::parse_from_rfc3339(SINCE).unwrap().timestamp_micros(), owner.id]).unwrap();
        let mut owner = db.live_user_context(&owner.id).unwrap().unwrap();
        let mut other = db.live_user_context(&other.id).unwrap().unwrap();
        owner.origin = ContextOrigin::DashboardSession;
        other.origin = ContextOrigin::DashboardSession;
        let sessions = Arc::new(SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let thread = open(home.path(), &sessions, &owner, "sales").await.unwrap();
        let (source, surface, origin) = match kind {
            Kind::Webchat => (thread.anchor_session.clone(), "webchat", SessionOrigin::webchat_user(&owner.user_id)),
            Kind::Direct => ("telegram:123#agent:sales".into(), "telegram", SessionOrigin::of_kind(OriginKind::Channel)),
            Kind::Group => ("telegram:-100123#agent:sales".into(), "telegram", SessionOrigin::of_kind(OriginKind::Channel)),
            Kind::Background => ("cron:matrix#agent:sales".into(), "cron", SessionOrigin::of_kind(OriginKind::Internal)),
        };
        let row = sessions.get_or_create_with_origin(&source, "sales", &origin).await.unwrap();
        let message = sessions.append_message_with_id(&source, "user", MARKER, 1).await.unwrap();
        crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(owner.user_id.clone(),
            record_turn(home.path(), &sessions, &source, "sales", "123", message, Some(&row.created_at))).await;
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"matrix-test-secret-at-least-32-bytes"))).await;
        let agents = home.path().join("agents");
        crate::trigger_route::tests::write_agent(&agents, "sales", "Sales", "@sales", "specialist", "");
        let mut registry = duduclaw_agent::AgentRegistry::new(agents);
        registry.scan().await.unwrap();
        let (tx, _) = tokio::sync::broadcast::channel(16);
        handler.set_reply_ctx(Arc::new(crate::channel_reply::ReplyContext::new(
            Arc::new(RwLock::new(registry)), home.path().into(), sessions.clone(),
            Arc::new(RwLock::new(HashMap::new())), tx,
        ))).await;
        Self { home, handler, db, sessions, owner, other, thread, source, surface }
    }

    async fn allows(&self, user: &UserContext, action: Action) -> bool {
        if let Action::LiveSubscribe = action {
            // Subscription is owner-addressed; queued updates must additionally
            // pass the same delivery gate used by the dashboard socket.
            let (_bus, mut rx) = live::subscribe(self.home.path(), &user.user_id);
            live::changed(self.home.path(), &self.sessions, &self.source).await;
            let emitted = rx.try_recv().is_ok();
            let update = live::Update { thread_id: self.thread.id.clone(), agent_id: "sales".into(), session_id: self.source.clone() };
            let visible = self.handler.thread_update_visible(user, &update).await;
            // Member keys may share a user-addressed internal bus, but the
            // transport must reject delivery even when an update is queued.
            if visible { assert!(emitted, "authorized update was not emitted"); }
            return visible;
        }
        let (method, params) = match action {
            Action::List => ("chat.threads.list", json!({})),
            Action::Read => ("chat.threads.history", json!({"thread_id":self.thread.id})),
            Action::Continue => ("chat.sessions.continue", json!({"session_id":self.source,"carry":"transcript"})),
            Action::LiveSubscribe => unreachable!(),
        };
        let response = self.handler.handle(method, params, user).await;
        match response {
            WsFrame::Response { ok: true, payload: Some(payload), .. } => match action {
                Action::List => payload.as_array().unwrap().iter().any(|thread|
                    thread["thread_id"] == self.thread.id && thread["surfaces"].as_array().unwrap().iter()
                        .any(|surface| surface["channel"] == self.surface)),
                Action::Read => payload["messages"].as_array().unwrap().iter().any(|row| row["content"] == MARKER),
                Action::Continue => payload["session_id"].as_str().is_some_and(|id| id != self.source),
                Action::LiveSubscribe => unreachable!(),
            },
            WsFrame::Response { ok: false, error: Some(error), .. } => {
                // A quota/infrastructure failure must never masquerade as an
                // expected access denial in the matrix.
                let text = error.as_str().unwrap_or("");
                assert!(matches!(text, "thread not found" | "session not found" | "member threads disabled"
                    | "member keys cannot use member threads") || error["code"] == "member_key_forbidden", "unexpected failure: {error}");
                false
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }
}

#[tokio::test]
async fn role_session_action_matrix_enforces_personal_ownership() {
    for (role, member_key) in [(UserRole::Admin, false), (UserRole::Manager, false),
        (UserRole::Employee, false), (UserRole::Employee, true)] {
        for &(kind, expected) in CASES {
            let f = Fixture::new(role.clone(), kind).await;
            for (own, mut user) in [(true, f.owner.clone()), (false, f.other.clone())] {
                if member_key {
                    let issued = f.db.member_key_create(&user.user_id, "matrix", 1, user.credential_epoch, true, &[]).unwrap();
                    user = crate::member_keys::authenticate(f.home.path(), &f.db, &issued.secret).unwrap();
                }
                for (action, allowed) in ACTIONS.into_iter().zip(expected) {
                    assert_eq!(f.allows(&user, action).await, allowed && own && !member_key,
                        "role={role:?} member_key={member_key} kind={kind:?} action={action:?} own={own}");
                }
            }
        }
    }
}

#[tokio::test]
async fn disabled_or_invalid_settings_stop_thread_disclosure_and_live_delivery() {
    let f = Fixture::new(UserRole::Employee, Kind::Direct).await;
    for raw in ["[people]\nmember_threads=false", "[people]\nmember_threads='true'",
        "[people]\nmember_threads=1", "[people]\nown_channel_history=false", "broken=["] {
        std::fs::write(f.home.path().join("config.toml"), raw).unwrap();
        for action in [Action::List, Action::Read, Action::LiveSubscribe] {
            assert!(!f.allows(&f.owner, action).await, "{raw}: {action:?}");
        }
        let frame = f.handler.handle("chat.threads.open", json!({"agent_id":"sales"}), &f.owner).await;
        assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{raw}: {frame:?}");
    }
    // This switch controls shared threads. The separate one-time continuation
    // remains available when personal history itself is still enabled.
    std::fs::write(f.home.path().join("config.toml"), "[people]\nmember_threads=false").unwrap();
    assert!(f.allows(&f.owner, Action::Continue).await);
}
