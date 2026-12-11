use super::*;
use crate::session::SessionManager;
use crate::session_origin::{OriginKind, SessionOrigin};
use duduclaw_auth::{AccessLevel, UserRole};

const SOURCE: &str = "telegram:123#agent:sales";
const SINCE: &str = "2026-12-02T01:00:00.123456+00:00";

struct Fixture {
    home: tempfile::TempDir,
    handler: MethodHandler,
    db: Arc<UserDb>,
    sessions: Arc<SessionManager>,
    user: UserContext,
    other: UserContext,
}

impl Fixture {
    async fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[people]\n[member_api_keys]\nenabled=true\n").unwrap();
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user("threads@test.invalid", "Member", "Test-Password-12345", UserRole::Employee).unwrap();
        let other = db.create_user("threads-admin@test.invalid", "Other", "Test-Password-12345", UserRole::Admin).unwrap();
        db.bind_agent(&user.id, "sales", AccessLevel::Operator).unwrap();
        db.bind_channel_identity(&user.id, "telegram", "123", true).unwrap();
        Connection::open(home.path().join("users.db")).unwrap().execute(
            "UPDATE channel_identities SET verified_at=?1 WHERE user_id=?2",
            params![chrono::DateTime::parse_from_rfc3339(SINCE).unwrap().timestamp_micros(), user.id]).unwrap();
        let mut user = db.live_user_context(&user.id).unwrap().unwrap();
        let mut other = db.live_user_context(&other.id).unwrap().unwrap();
        user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        other.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"thread-test-secret-at-least-32-bytes"))).await;
        let sessions = Arc::new(SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let agents = home.path().join("agents");
        crate::trigger_route::tests::write_agent(&agents, "sales", "Sales", "@sales", "specialist", "");
        let mut registry = duduclaw_agent::AgentRegistry::new(agents);
        registry.scan().await.unwrap();
        let (tx, _) = tokio::sync::broadcast::channel(16);
        handler.set_reply_ctx(Arc::new(crate::channel_reply::ReplyContext::new(
            Arc::new(RwLock::new(registry)), home.path().into(), sessions.clone(),
            Arc::new(RwLock::new(HashMap::new())), tx,
        ))).await;
        Self { home, handler, db, sessions, user, other }
    }

    async fn call(&self, method: &str, params: Value) -> WsFrame {
        self.handler.handle(method, params, &self.user).await
    }

    async fn open(&self) -> Value {
        payload(self.call("chat.threads.open", json!({"agent_id":"sales"})).await)
    }

    async fn history(&self, thread: &Value) -> Value {
        payload(self.call("chat.threads.history", json!({"thread_id":thread["thread_id"]})).await)
    }

    async fn link(&self) {
        let row = self.sessions.get_or_create_with_origin(SOURCE, "sales",
            &SessionOrigin::of_kind(OriginKind::Channel)).await.unwrap();
        let id = self.message(SOURCE, "visible-channel", SINCE, false, false).await;
        member_thread::record_turn(self.home.path(), &self.sessions, SOURCE, "sales", "123", id, Some(&row.created_at)).await;
    }

    async fn message(&self, session: &str, content: &str, at: &str, hidden: bool, undone: bool) -> i64 {
        let conn = self.sessions.acquire().await;
        conn.execute("INSERT INTO session_messages(session_id,role,content,timestamp,hidden,undone_at)
            VALUES (?1,'user',?2,?3,?4,?5)", params![session, content, at, hidden, undone.then_some(at)]).unwrap();
        conn.last_insert_rowid()
    }
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}

fn error(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: false, error: Some(error), .. } => error,
        other => panic!("expected denial: {other:?}"),
    }
}

#[tokio::test]
async fn threads_open_creates_once_per_user_agent() {
    let f = Fixture::new().await;
    let first = f.open().await;
    assert_eq!(first, f.open().await);
    let session = first["session_id"].as_str().unwrap();
    assert!(crate::webchat::owns_webchat_session(session, &crate::webchat::webchat_owner_tag(&f.user.user_id)));
    assert_eq!(f.sessions.session_origin(session).await.unwrap(), Some(SessionOrigin::webchat_user(&f.user.user_id)));
    assert_eq!(f.sessions.acquire().await.query_row("SELECT COUNT(*) FROM member_threads", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    let audit = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("member_thread_opened"));
    assert!(!audit.contains(session));
    let listed = payload(f.call("chat.threads.list", json!({})).await);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["thread_id"], first["thread_id"]);
    assert_eq!(listed[0]["surfaces"][0]["channel"], "webchat");
}

#[tokio::test]
async fn threads_history_respects_since() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    f.message(SOURCE, "BEFORE SECRET", "2026-12-02T01:00:00.123455Z", false, false).await;
    f.message(SOURCE, "HIDDEN SECRET", SINCE, true, false).await;
    f.message(SOURCE, "UNDONE SECRET", SINCE, false, true).await;
    let anchor = thread["session_id"].as_str().unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    f.message(anchor, "workbench", &now, false, false).await;
    let history = f.history(&thread).await;
    let rows = history["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["content"], "visible-channel");
    assert_eq!(rows[0]["surface"], "telegram");
    assert_eq!(rows[0]["read_only"], true);
    assert_eq!(rows[0]["history_from"], timestamp(SINCE).unwrap());
    assert_eq!(rows[1]["surface"], "webchat");
    assert_eq!(rows[1]["read_only"], false);
    assert!(rows.iter().all(|row| row.get("notice_kind").is_some()));
    assert!(!history.to_string().contains("SECRET"));
    assert!(!history.to_string().contains(SOURCE));
    assert!(std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap().contains("member_thread_viewed"));
}

#[tokio::test]
async fn threads_history_rechecks_binding() {
    let mut f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    assert_eq!(f.history(&thread).await["messages"].as_array().unwrap().len(), 1);
    f.db.unbind_channel_identity("telegram", "123").unwrap();
    f.db.bind_channel_identity(&f.other.user_id, "telegram", "123", true).unwrap();
    // Unbinding revokes the old credential; history is checked after a fresh login.
    assert_eq!(error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"]})).await),
        "登入憑證已失效，請重新登入。");
    f.user = f.db.live_user_context(&f.user.user_id).unwrap().unwrap();
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    let history = f.history(&thread).await;
    assert_eq!(history["messages"], json!([]));
    assert_eq!(history["surfaces"].as_array().unwrap().len(), 1);
    assert_eq!(f.sessions.acquire().await.query_row("SELECT COUNT(*) FROM member_thread_links", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[tokio::test]
async fn threads_history_orders_sources_and_rejects_foreign_cursors() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    // Insert out of chronological order, including sub-millisecond times.
    f.message(SOURCE, "later", "2026-12-02T01:00:00.123458Z", false, false).await;
    f.message(SOURCE, "middle", "2026-12-02T09:00:00.123457+08:00", false, false).await;
    let history = f.history(&thread).await;
    let contents: Vec<_> = history["messages"].as_array().unwrap().iter().map(|r| r["content"].as_str().unwrap()).collect();
    assert_eq!(contents, ["visible-channel", "middle", "later"]);
    let other = payload(f.handler.handle("chat.threads.open", json!({"agent_id":"sales"}), &f.other).await);
    let id = f.message(other["session_id"].as_str().unwrap(), "foreign", &chrono::Utc::now().to_rfc3339(), false, false).await;
    assert_eq!(error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"],"before":id.to_string()})).await),
        "invalid thread cursor");
}

#[tokio::test]
async fn threads_users_db_error_denies_reads() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    Connection::open(f.home.path().join("users.db")).unwrap()
        .execute_batch("DROP TABLE verified_googlechat_dms").unwrap();
    error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"]})).await);
    error(f.call("chat.threads.list", json!({})).await);
}

#[tokio::test]
async fn threads_rejects_member_key() {
    let f = Fixture::new().await;
    let mut key = f.user.clone();
    key.member_key_id = Some("member-key".into());
    for method in METHODS {
        assert!(super::super::member_contract::member_key_method(method).is_none());
        error(f.handler.handle(method, json!({}), &key).await);
        assert_eq!(error(f.handler.handle_chat_threads(method, json!({}), &key).await), "member keys cannot use member threads");
    }
    key.member_key_id = None;
    key.origin = duduclaw_auth::acl::ContextOrigin::MemberKey;
    error(f.handler.handle_chat_threads("chat.threads.list", json!({}), &key).await);
    assert!(super::super::member_contract::member_key_method("chat.threads.future").is_none());
}

#[tokio::test]
async fn threads_rejects_other_user() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    // A real Admin account has no cross-member read or open override.
    assert_eq!(payload(f.handler.handle("chat.threads.list", json!({}), &f.other).await), json!([]));
    let missing = error(f.handler.handle("chat.threads.history", json!({"thread_id":"missing"}), &f.other).await);
    for id in [thread["thread_id"].as_str().unwrap(), thread["session_id"].as_str().unwrap(), SOURCE] {
        assert_eq!(error(f.handler.handle("chat.threads.history", json!({"thread_id":id}), &f.other).await), missing);
    }
    error(f.handler.handle("chat.threads.open", json!({"agent_id":"sales","user_id":f.user.user_id}), &f.other).await);
    let own = payload(f.handler.handle("chat.threads.open", json!({"agent_id":"sales"}), &f.other).await);
    assert_ne!(own["thread_id"], thread["thread_id"]);
}

#[tokio::test]
async fn audit_failure_denies_read() {
    let f = Fixture::new().await;
    std::fs::remove_file(f.home.path().join("security_audit.jsonl")).unwrap();
    std::fs::create_dir(f.home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(error(f.call("chat.threads.open", json!({"agent_id":"sales"})).await), "audit_unavailable");
    assert_eq!(f.sessions.acquire().await.query_row("SELECT COUNT(*) FROM member_threads", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    std::fs::remove_dir(f.home.path().join("security_audit.jsonl")).unwrap();
    let thread = f.open().await;
    std::fs::remove_file(f.home.path().join("security_audit.jsonl")).unwrap();
    std::fs::create_dir(f.home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"]})).await), "audit_unavailable");
    assert_eq!(error(f.call("chat.threads.list", json!({})).await), "audit_unavailable");
}

#[tokio::test]
async fn threads_disabled_or_unreadable_config_denies_every_rpc() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    for config in ["[people]\nmember_threads=false", "[people]\nown_channel_history=false", "broken=["] {
        std::fs::write(f.home.path().join("config.toml"), config).unwrap();
        for (method, params) in [("chat.threads.list", json!({})), ("chat.threads.open", json!({"agent_id":"sales"})),
            ("chat.threads.history", json!({"thread_id":thread["thread_id"]}))] {
            assert_eq!(error(f.handler.handle_chat_threads(method, params, &f.user).await), "member threads disabled");
        }
    }
    std::fs::remove_file(f.home.path().join("config.toml" )).unwrap();
    assert_eq!(error(f.handler.handle_chat_threads("chat.threads.list", json!({}), &f.user).await), "member threads disabled");
}

#[tokio::test]
async fn threads_history_paginates_by_time_and_id_without_repeating_turns() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    for i in 0..54 {
        f.message(SOURCE, &format!("turn-{i}"), SINCE, false, false).await;
    }
    let first = f.history(&thread).await;
    assert_eq!(first["messages"].as_array().unwrap().len(), 50);
    let second = payload(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"],"before":first["next_before"]})).await);
    assert_eq!(second["messages"].as_array().unwrap().len(), 5);
    assert!(second["next_before"].is_null());
    let ids: std::collections::BTreeSet<i64> = first["messages"].as_array().unwrap().iter()
        .chain(second["messages"].as_array().unwrap()).map(|r| r["id"].as_i64().unwrap()).collect();
    assert_eq!(ids.len(), 55);
    error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"],"limit":51})).await);
    error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"],"before":"999999"})).await);
}

#[tokio::test]
async fn threads_rejects_spoofed_anchor_and_channel_origins() {
    let f = Fixture::new().await;
    let thread = f.open().await;
    f.link().await;
    f.sessions.acquire().await.execute("UPDATE sessions SET origin_kind='unknown' WHERE id=?1", [SOURCE]).unwrap();
    assert_eq!(f.history(&thread).await["messages"], json!([]));
    f.sessions.acquire().await.execute("UPDATE sessions SET owner_user_id=?1 WHERE id=?2",
        params![f.other.user_id, thread["session_id"].as_str().unwrap()]).unwrap();
    error(f.call("chat.threads.history", json!({"thread_id":thread["thread_id"]})).await);
    error(f.call("chat.threads.open", json!({"agent_id":"sales"})).await);
}

#[tokio::test]
async fn threads_open_requires_live_target_permission() {
    let f = Fixture::new().await;
    f.db.bind_agent(&f.user.user_id, "sales", AccessLevel::Viewer).unwrap();
    error(f.call("chat.threads.open", json!({"agent_id":"sales"})).await);
    error(f.call("chat.threads.open", json!({"agent_id":"missing"})).await);
    assert_eq!(f.sessions.acquire().await.query_row("SELECT COUNT(*) FROM member_threads", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn threads_scope_is_explicit_and_future_methods_fail_closed() {
    for method in METHODS {
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Employee));
    }
    for method in ["chat.threads", "chat.threads.future", "chat.threads.history.extra"] {
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        assert!(super::super::member_contract::member_key_method(method).is_none());
    }
}

#[tokio::test]
async fn threads_namespace_never_reaches_extensions() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Probe(Arc<AtomicUsize>);
    #[async_trait::async_trait]
    impl GatewayExtension for Probe {
        fn rpc_methods(&self) -> Vec<String> { vec!["chat.threads.list".into(), "chat.threads.future".into()] }
        async fn handle_method(&self, _: &str, _: Value, _: &UserContext) -> Option<WsFrame> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(WsFrame::ok_response("", json!({"extension":true})))
        }
    }
    let f = Fixture::new().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = MethodHandler::with_extension(f.home.path().into(), Arc::new(Probe(calls.clone()))).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    handler.set_user_db(f.db.clone(), Arc::new(JwtConfig::new(b"thread-test-secret-at-least-32-bytes"))).await;
    for user in [&f.user, &f.other] {
        for method in ["chat.threads.list", "chat.threads.future"] {
            error(handler.handle(method, json!({}), user).await);
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
