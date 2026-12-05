//! Full-mode channel annotations must not change transcript authority or scope.
use super::*;
use crate::session::SessionManager;
use duduclaw_auth::{AccessLevel, UserRole};
use rusqlite::params;

const OWN: &str = "telegram:123#agent:sales";
const OTHER: &str = "telegram:1234";
const WEB: &str = "webchat:webchat:owner:conversation";
const BEFORE: &str = "2026-01-01T00:00:00+00:00";
const AFTER: &str = "2026-12-02T02:00:00+00:00";

struct Fixture {
    home: tempfile::TempDir,
    handler: MethodHandler,
    db: Arc<UserDb>,
    sessions: Arc<SessionManager>,
    user: UserContext,
}

async fn fixture(admin: bool) -> Fixture {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::write(home.path().join("config.toml"), "[people]\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("reader@test.invalid", "Reader", "Test-Password-12345",
        if admin { UserRole::Admin } else { UserRole::Employee }).unwrap();
    db.bind_agent(&user.id, "sales", AccessLevel::Owner).unwrap();
    db.bind_channel_identity(&user.id, "telegram", "123", true).unwrap();
    let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    let verified = chrono::DateTime::parse_from_rfc3339("2026-12-02T01:00:00+00:00").unwrap().timestamp_micros();
    conn.execute("UPDATE channel_identities SET verified_at=?1", [verified]).unwrap();
    let user = db.live_user_context(&user.id).unwrap().unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"full-channel-test-secret-32-bytes!!"))).await;
    let sessions = Arc::new(SessionManager::new(&home.path().join("sessions.db")).unwrap());
    let registry = Arc::new(RwLock::new(duduclaw_agent::AgentRegistry::new(home.path().join("agents"))));
    let (tx, _) = tokio::sync::broadcast::channel(16);
    handler.set_reply_ctx(Arc::new(crate::channel_reply::ReplyContext::new(
        registry, home.path().into(), sessions.clone(), Arc::new(RwLock::new(HashMap::new())), tx,
    ))).await;
    {
        let conn = sessions.acquire().await;
        for (id, kind) in [
            (OWN, Some("channel")), (OTHER, Some("channel")),
            ("telegram:-100123", Some("channel")), ("discord:123", Some("channel")),
            ("unrecognised:123", Some("channel")), (WEB, Some("webchat_user")),
            ("telegram:123", Some("unknown")), ("telegram:999", None),
            ("cron:sales", Some("internal")),
        ] {
            conn.execute("INSERT INTO sessions(id,agent_id,last_active,created_at,origin_kind,owner_user_id,title) VALUES (?1,'sales',?2,?2,?3,?4,'保留原始標題')",
                params![id, AFTER, kind, user.user_id]).unwrap();
            for (stamp, content) in [(BEFORE, "綁定前的全文"), (AFTER, "綁定後的全文")] {
                conn.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES (?1,'user',?2,?3)",
                    params![id, content, stamp]).unwrap();
            }
        }
    }
    Fixture { home, handler, db, sessions, user }
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(body), .. } => body,
        other => panic!("expected success: {other:?}"),
    }
}

fn assert_denied(frame: WsFrame) {
    assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
}

fn row<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["sessions"].as_array().unwrap().iter().find(|row| row["session_id"] == id).unwrap()
}

async fn list(f: &Fixture, archived: bool) -> Value {
    payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales", "archived":archived}), &f.user).await)
}

async fn history(f: &Fixture, id: &str) -> Value {
    payload(f.handler.handle_chat_sessions_history(json!({"session_id":id}), &f.user).await)
}

#[tokio::test]
async fn history_question_notice_rechecks_task_audience_before_replaying_body() {
    let f = fixture(false).await;
    let store = Arc::new(TaskStore::open(f.home.path()).unwrap());
    f.handler.set_task_store(store.clone()).await;
    let mut task = TaskRow::new("question-task".into(), "Question".into(), String::new(),
        "normal".into(), "sales".into(), "system".into());
    task.source_channel = Some("webchat".into());
    task.source_chat_id = Some(WEB.into());
    store.insert_task(&task).await.unwrap();
    let packet_dir = f.home.path().join(duduclaw_core::task_packet::TEAM_PACKETS_DIR)
        .join(&task.id).join("1");
    std::fs::create_dir_all(&packet_dir).unwrap();
    let packet = |reader: &str| json!({
        "packet_id": "p", "goal_id": task.id, "round": 1,
        "from_role": "executor", "to_role": "verifier", "objective": "Review",
        "output_format": "files", "audience": [format!("user:{reader}")],
    }).to_string();
    std::fs::write(packet_dir.join("p.json"), packet(&f.user.user_id)).unwrap();
    let card = crate::session::StoredCardRef { kind: crate::webchat::CardKind::Task, id: task.id.clone() };
    f.sessions.append_message_with_card_ref(WEB, "secret question: secret option A / secret option B",
        1, Some(&card)).await.unwrap();
    let allowed = history(&f, WEB).await;
    assert!(allowed.to_string().contains("secret question"));
    assert!(allowed.to_string().contains("secret option"));
    // The conversation still belongs to this reader, but its task no longer does.
    std::fs::write(packet_dir.join("p.json"), packet("someone-else")).unwrap();
    let restricted = history(&f, WEB).await;
    assert!(!restricted.to_string().contains("secret question"));
    assert!(!restricted.to_string().contains("secret option"));
    assert!(!restricted.to_string().contains("question-task"));
    assert!(restricted.to_string().contains("綁定後的全文"), "ordinary history stays visible");
    std::fs::write(packet_dir.join("p.json"), "{").unwrap();
    assert!(!history(&f, WEB).await.to_string().contains("secret question"));
    std::fs::write(packet_dir.join("p.json"), packet(&f.user.user_id)).unwrap();
    assert!(history(&f, WEB).await.to_string().contains("secret question"));
    store.remove_task(&task.id).await.unwrap();
    assert!(!history(&f, WEB).await.to_string().contains("secret question"));
}

const HISTORY_TOKEN: &str = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
const HISTORY_ORIGINAL: &str = "history-owner@example.invalid";
const HISTORY_MASK: &str = "〔已遮蔽·EMAIL〕";

async fn redacted_history_fixture() -> (Fixture, Arc<duduclaw_redaction::RedactionManager>) {
    let mut f = fixture(false).await;
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    std::fs::create_dir_all(f.home.path().join("agents/sales")).unwrap();
    std::fs::write(f.home.path().join("agents/sales/agent.toml"), "").unwrap();
    std::fs::write(f.home.path().join("config.toml"), "[redaction]\nenabled=true\n").unwrap();
    let config = duduclaw_redaction::RedactionConfig { enabled: true, ..Default::default() };
    let manager = Arc::new(duduclaw_redaction::RedactionManager::open(
        config, duduclaw_redaction::ManagerPaths::under_home(f.home.path()),
    ).unwrap());
    manager.vault().insert_mapping(HISTORY_TOKEN, HISTORY_ORIGINAL, "sales", Some(WEB),
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, false, 24).unwrap();
    crate::redaction_sources::set_current(f.home.path(),
        crate::redaction_sources::RedactionState::Active(manager.clone()));
    f.sessions.acquire().await.execute("UPDATE session_messages SET content=?1 WHERE session_id=?2",
        params![HISTORY_TOKEN, WEB]).unwrap();
    (f, manager)
}

#[tokio::test]
async fn chat_sessions_history_restores_only_owner_and_audits_without_originals() {
    let (f, manager) = redacted_history_fixture().await;
    let body = history(&f, WEB).await;
    assert!(body["messages"].as_array().unwrap().iter().all(|m| m["content"] == HISTORY_ORIGINAL));
    let audit = std::fs::read_to_string(manager.paths().audit_log.as_ref().unwrap()).unwrap();
    let events: Vec<Value> = audit.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(events.iter().filter(|e| e["event"] == "restore_ok" && e["target"] == "history").count(), 2);
    assert!(!audit.contains(HISTORY_ORIGINAL));
    assert!(!audit.contains("<REDACT:"));
    // History display must not change the source subsequently used by the model.
    let saved: String = f.sessions.acquire().await.query_row(
        "SELECT content FROM session_messages WHERE session_id=?1 LIMIT 1", [WEB], |r| r.get(0)).unwrap();
    assert_eq!(saved, HISTORY_TOKEN);

    for role in [UserRole::Employee, UserRole::Admin] {
        let other = f.db.create_user(&format!("other-{role:?}@test.invalid"), "Other", "Test-Password-12345", role).unwrap();
        f.db.bind_agent(&other.id, "sales", AccessLevel::Owner).unwrap();
        let mut viewer = f.db.live_user_context(&other.id).unwrap().unwrap();
        viewer.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        let body = payload(f.handler.handle_chat_sessions_history(json!({"session_id":WEB}), &viewer).await);
        assert!(body["messages"].as_array().unwrap().iter().all(|m| m["content"] == HISTORY_MASK));
    }
}

#[tokio::test]
async fn chat_sessions_history_unavailable_state_key_vault_and_audit_stay_masked() {
    use crate::redaction_sources::{set_current, RedactionState};
    let (f, manager) = redacted_history_fixture().await;
    for state in [RedactionState::Poisoned, RedactionState::Disabled] {
        set_current(f.home.path(), state);
        assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    }
    set_current(f.home.path(), RedactionState::Active(manager.clone()));
    std::fs::write(f.home.path().join("config.toml"), "[broken").unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    std::fs::write(f.home.path().join("config.toml"), "[redaction]\nenabled=true\n").unwrap();
    let key = manager.paths().key_dir.join("sales.key");
    let saved = std::fs::read(&key).unwrap();
    std::fs::remove_file(&key).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    std::fs::write(&key, saved).unwrap();
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let audit = manager.paths().audit_log.as_ref().unwrap();
    if audit.exists() { std::fs::remove_file(audit).unwrap(); }
    std::fs::create_dir(audit).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    std::fs::remove_dir(audit).unwrap();
    rusqlite::Connection::open(&manager.paths().vault_db).unwrap()
        .execute_batch("DROP TABLE redaction_mappings").unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
}

#[tokio::test]
async fn chat_sessions_history_refuses_ambiguous_and_cross_employee_tokens() {
    let (f, manager) = redacted_history_fixture().await;
    manager.vault().insert_mapping(HISTORY_TOKEN, "another-value", "sales", Some("other-session"),
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, true, 24).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    let token = "<REDACT:EMAIL:abcdef0123456789abcdef0123456789>";
    manager.vault().insert_mapping(token, HISTORY_ORIGINAL, "another-agent", None,
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, true, 24).unwrap();
    f.sessions.acquire().await.execute("UPDATE session_messages SET content=?1 WHERE session_id=?2",
        params![token, WEB]).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    manager.vault().insert_mapping_with_scope(token, HISTORY_ORIGINAL, "another-agent", None,
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, true, 24, "organization").unwrap();
    // Changing an existing token's authenticated scope is a collision, not an upgrade.
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    let organization_token = "<REDACT:EMAIL:fedcba9876543210fedcba9876543210>";
    manager.vault().insert_mapping_with_scope(organization_token, HISTORY_ORIGINAL, "another-agent", None,
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, true, 24, "organization").unwrap();
    f.sessions.acquire().await.execute("UPDATE session_messages SET content=?1 WHERE session_id=?2",
        params![organization_token, WEB]).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_ORIGINAL);
}

#[tokio::test]
async fn chat_sessions_history_restore_rechecks_owner_state_and_identity() {
    for change in ["owner", "state", "identity", "acl", "generation", "key"] {
        let (f, _) = redacted_history_fixture().await;
        let mut messages = vec![json!({"content":HISTORY_TOKEN,"timestamp":AFTER})];
        let pending = f.handler.prepare_history_restore(&f.user, WEB, "sales", &mut messages, None).await;
        assert!(pending.is_some());
        match change {
            "owner" => { f.sessions.acquire().await.execute("UPDATE sessions SET owner_user_id='someone-else' WHERE id=?1", [WEB]).unwrap(); }
            "state" => crate::redaction_sources::set_current(f.home.path(), crate::redaction_sources::RedactionState::Poisoned),
            "acl" => f.db.unbind_agent(&f.user.user_id, "sales").unwrap(),
            "generation" => { f.sessions.acquire().await.execute("UPDATE sessions SET created_at=?1 WHERE id=?2", params![BEFORE, WEB]).unwrap(); }
            "key" => std::fs::remove_file(f.home.path().join("redaction/keys/sales.key")).unwrap(),
            _ => { rusqlite::Connection::open(f.home.path().join("users.db")).unwrap().execute("DELETE FROM users WHERE id=?1", [&f.user.user_id]).unwrap(); }
        }
        f.handler.finish_history_restore(&f.user, WEB, "sales", &mut messages, pending);
        assert_eq!(messages[0]["content"], HISTORY_MASK);
    }
}

#[tokio::test]
async fn chat_sessions_history_unknown_owner_and_non_dashboard_callers_stay_masked() {
    let (mut f, _) = redacted_history_fixture().await;
    // A usable API identity is still not a human dashboard display boundary.
    f.user.origin = duduclaw_auth::acl::ContextOrigin::Other;
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    f.user.origin = duduclaw_auth::acl::ContextOrigin::MemberKey;
    f.user.member_key_id = Some("member-history-key".into());
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    f.user.member_key_id = None;
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    f.sessions.acquire().await.execute("UPDATE sessions SET owner_user_id=NULL WHERE id=?1", [WEB]).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
}

#[tokio::test]
async fn chat_sessions_history_missing_expired_and_scope_denied_mappings_stay_masked() {
    let (f, manager) = redacted_history_fixture().await;
    for (scope, ttl) in [
        (duduclaw_redaction::RestoreScope::Owner, -1),
        (duduclaw_redaction::RestoreScope::AnyScope { scope: "RestrictedRead".into() }, 24),
    ] {
        // Start with no seed mapping: reinsertion preserves the first policy
        // and renews expiry with MAX, so it cannot create either negative case.
        rusqlite::Connection::open(&manager.paths().vault_db).unwrap()
            .execute("DELETE FROM redaction_mappings", []).unwrap();
        manager.vault().insert_mapping(HISTORY_TOKEN, HISTORY_ORIGINAL, "sales", Some(WEB),
            "EMAIL", "history-test", &scope, false, ttl).unwrap();
        assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
    }
    rusqlite::Connection::open(&manager.paths().vault_db).unwrap()
        .execute("DELETE FROM redaction_mappings", []).unwrap();
    assert_eq!(history(&f, WEB).await["messages"][0]["content"], HISTORY_MASK);
}

#[tokio::test]
async fn chat_sessions_history_restore_does_not_touch_process_or_nested_values() {
    let (f, _) = redacted_history_fixture().await;
    let mut messages = vec![json!({"content":HISTORY_TOKEN,"timestamp":AFTER,
        "process":{"items":[{"text":HISTORY_TOKEN}]},"artifact":{"title":HISTORY_TOKEN}})];
    let pending = f.handler.prepare_history_restore(&f.user, WEB, "sales", &mut messages, None).await;
    f.handler.finish_history_restore(&f.user, WEB, "sales", &mut messages, pending);
    assert_eq!(messages[0]["content"], HISTORY_ORIGINAL);
    assert_eq!(messages[0]["process"]["items"][0]["text"], HISTORY_TOKEN);
    assert_eq!(messages[0]["artifact"]["title"], HISTORY_TOKEN);
}

#[tokio::test]
async fn chat_sessions_history_channel_restore_obeys_binding_cutoff() {
    let (f, manager) = redacted_history_fixture().await;
    manager.vault().insert_mapping(HISTORY_TOKEN, HISTORY_ORIGINAL, "sales", Some(OWN),
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, false, 24).unwrap();
    f.sessions.acquire().await.execute("UPDATE session_messages SET content=?1 WHERE session_id=?2",
        params![HISTORY_TOKEN, OWN]).unwrap();
    let body = history(&f, OWN).await;
    assert_eq!(body["messages"][0]["content"], HISTORY_MASK);
    assert_eq!(body["messages"][1]["content"], HISTORY_ORIGINAL);
    f.db.bind_agent(&f.user.user_id, "sales", AccessLevel::Viewer).unwrap();
    let body = history(&f, OWN).await;
    assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(body["messages"][0]["content"], HISTORY_ORIGINAL);
    f.sessions.acquire().await.execute("UPDATE session_messages SET content=?1 WHERE session_id=?2",
        params![HISTORY_TOKEN, OTHER]).unwrap();
    let external = history(&f, OTHER).await;
    assert_eq!(external["privacy_mode"], "masked");
    assert_eq!(external["messages"][0]["content"], HISTORY_MASK);
    assert!(!external.to_string().contains(HISTORY_ORIGINAL));
}

#[tokio::test]
async fn chat_sessions_history_restore_rechecks_channel_binding() {
    let (f, manager) = redacted_history_fixture().await;
    manager.vault().insert_mapping(HISTORY_TOKEN, HISTORY_ORIGINAL, "sales", Some(OWN),
        "EMAIL", "history-test", &duduclaw_redaction::RestoreScope::Owner, false, 24).unwrap();
    let mut messages = vec![json!({"content":HISTORY_TOKEN,"timestamp":AFTER})];
    let pending = f.handler.prepare_history_restore(&f.user, OWN, "sales", &mut messages, None).await;
    assert!(pending.is_some());
    f.db.unbind_channel_identity("telegram", "123").unwrap();
    f.handler.finish_history_restore(&f.user, OWN, "sales", &mut messages, pending);
    assert_eq!(messages[0]["content"], HISTORY_MASK);
}

#[tokio::test]
async fn full_channel_admin_and_owner_lists_preserve_rows_and_webchat() {
    for admin in [true, false] {
        let f = fixture(admin).await;
        for archived in [false, true] {
            if archived {
                f.sessions.acquire().await.execute("UPDATE sessions SET archived_at=?1,archive_reason='retention'", [AFTER]).unwrap();
            }
            let expected = f.sessions.list_sessions_in(Some("sales"), 100, archived).await.unwrap();
            let body = list(&f, archived).await;
            let rows = body["sessions"].as_array().unwrap();
            assert_eq!(rows.len(), expected.len());
            for (actual, expected) in rows.iter().zip(expected) {
                assert_eq!(actual["session_id"], expected.id);
                assert_eq!(actual["title"], expected.title);
                assert_eq!(actual["turns"], expected.turn_count);
                assert_eq!(actual["archived"], archived);
                if archived { assert_eq!(actual["archive_reason"], "retention"); }
            }
            for id in [OWN, OTHER, "telegram:-100123", "discord:123", "unrecognised:123"] {
                let channel = row(&body, id);
                assert_eq!(channel["read_only"], true);
                assert_eq!(channel["own_channel"], id == OWN);
                assert_eq!(channel["continue_available"], id == OWN);
            }
            assert_eq!(row(&body, OWN)["channel"], "telegram");
            assert_eq!(row(&body, "discord:123")["channel"], "discord");
            assert!(row(&body, "unrecognised:123")["channel"].is_null());
            for id in [WEB, "telegram:123", "telegram:999", "cron:sales"] {
                for key in ["channel", "read_only", "own_channel", "continue_available"] {
                    assert!(row(&body, id).get(key).is_none(), "{id}: {key}");
                }
            }
            // Added metadata carries only a channel name and booleans, not a
            // binding, verification timestamp or private recipient identifier.
            assert_eq!(row(&body, OWN).as_object().unwrap().len(), if archived { 13 } else { 12 });
        }
    }
}

#[tokio::test]
async fn full_channel_history_is_read_only_without_a_binding_cutoff() {
    for admin in [true, false] {
        let f = fixture(admin).await;
        for id in [OWN, OTHER, "telegram:-100123", "discord:123", "unrecognised:123"] {
            let body = history(&f, id).await;
            assert_eq!(body["privacy_mode"], "full_channel");
            assert_eq!(body["read_only"], true);
            assert_eq!(body["own_channel"], id == OWN);
            assert_eq!(body["continue_available"], id == OWN);
            assert_eq!(body["messages"].as_array().unwrap().len(), 2);
            assert_eq!(body["messages"][0]["content"], "綁定前的全文");
            assert_eq!(body["messages"][1]["content"], "綁定後的全文");
        }
        let web = history(&f, WEB).await;
        assert_eq!(web.as_object().unwrap().len(), 3);
        assert_eq!(web["session_id"], WEB);
        assert_eq!(web["messages"].as_array().unwrap().len(), 2);
        if admin {
            let unscoped = payload(f.handler.handle_chat_sessions_list(json!({}), &f.user).await);
            assert_eq!(unscoped["sessions"].as_array().unwrap().len(), 9);
            assert_eq!(row(&unscoped, OWN)["read_only"], true);
        }
    }
}

#[tokio::test]
async fn full_channel_ownership_fails_closed_without_hiding_full_history() {
    let f = fixture(false).await;
    for config in ["[people]\nown_channel_history=false", "[people]\nown_channel_history='bad'", "[people"] {
        std::fs::write(f.home.path().join("config.toml"), config).unwrap();
        let body = list(&f, false).await;
        assert_eq!(body["sessions"].as_array().unwrap().len(), 9);
        assert_eq!(row(&body, OWN)["own_channel"], false);
        let body = history(&f, OWN).await;
        assert_eq!(body["privacy_mode"], "full_channel");
        assert_eq!(body["continue_available"], false);
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    }
    std::fs::write(f.home.path().join("config.toml"), "[people]\n").unwrap();
    assert_eq!(row(&list(&f, false).await, OWN)["own_channel"], true);
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute("UPDATE channel_identities SET verified_at=9223372036854775807", []).unwrap();
    assert_eq!(row(&list(&f, false).await, OWN)["own_channel"], false);
    conn.execute("ALTER TABLE channel_identities RENAME TO unavailable_bindings", []).unwrap();
    assert_eq!(history(&f, OWN).await["own_channel"], false);
}

#[tokio::test]
async fn full_channel_reassignment_and_revoked_authority_take_effect() {
    let f = fixture(false).await;
    let other = f.db.create_user("other@test.invalid", "Other", "Test-Password-12345", UserRole::Employee).unwrap();
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute("UPDATE channel_identities SET user_id=?1", [&other.id]).unwrap();
    assert_eq!(history(&f, OWN).await["own_channel"], false);
    f.db.set_user_status(&f.user.user_id, duduclaw_auth::UserStatus::Suspended).unwrap();
    assert_denied(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.user).await);
    assert_denied(f.handler.handle_chat_sessions_history(json!({"session_id":OWN}), &f.user).await);
}

#[tokio::test]
async fn full_channel_origin_read_error_denies_transcript() {
    let f = fixture(true).await;
    f.sessions.acquire().await.execute("ALTER TABLE sessions RENAME COLUMN origin_kind TO unavailable_origin", []).unwrap();
    assert_denied(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.user).await);
    assert_denied(f.handler.handle_chat_sessions_history(json!({"session_id":OWN}), &f.user).await);
}

fn process_fixture() -> Value {
    json!({"version":1,"agent":"sales","truncated":false,"items":[
        {"seq":1,"kind":"narration","id":"n1","started_ts":1,"text":"masked explanation"},
        {"seq":2,"kind":"thinking","id":"t1","started_ts":2,"text":"masked summary","duration_ms":42,"tokens":7,"kind_detail":"summary"},
        {"seq":3,"kind":"step","id":"s1","started_ts":3,"tool":"Read","summary":"masked path"},
        {"seq":4,"kind":"todo","id":"todo","started_ts":4,"text":"todo board"}
    ]})
}

#[test]
fn process_history_current_level_persist_and_dashboard_gate() {
    let home = tempfile::tempdir().unwrap();
    let agent = home.path().join("agents/sales");
    std::fs::create_dir_all(&agent).unwrap();
    let raw = process_fixture().to_string();
    for (level, expected) in [("summary",4), ("status",4), ("off",2)] {
        std::fs::write(home.path().join("config.toml"), format!("[thinking]\ndisplay='{level}'")).unwrap();
        let process = history_process(home.path(), WEB, "sales", Some(&raw), true).unwrap();
        let items = process["items"].as_array().unwrap();
        assert_eq!(items.len(), expected);
        if level == "summary" { assert_eq!(items[1]["text"], "masked summary"); }
        if level == "status" {
            assert!(items[1].get("text").is_none());
            assert!(items[1].get("kind_detail").is_none());
            assert_eq!(items[1]["duration_ms"],42);
            assert_eq!(items[1]["tokens"],7);
            assert_eq!(items[0]["text"],"masked explanation");
        }
        assert!(history_process(home.path(), WEB, "sales", Some(&raw), false).is_none());
    }
    std::fs::write(home.path().join("config.toml"), "[thinking]\npersist=false").unwrap();
    assert!(history_process(home.path(), WEB, "sales", Some(&raw), true).is_none());
    std::fs::write(home.path().join("config.toml"), "[thinking]\npersist='bad'").unwrap();
    assert!(history_process(home.path(), WEB, "sales", Some(&raw), true).is_none());
}

#[test]
fn process_history_answering_employee_fallback_and_bad_json() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay='summary'").unwrap();
    for (agent, ceiling) in [("sales","summary"), ("helper","status")] {
        let dir = home.path().join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[model]\nshow_thinking='{ceiling}'")).unwrap();
    }
    let mut process = process_fixture();
    process["agent"] = json!("helper");
    let projected = history_process(home.path(), WEB, "sales", Some(&process.to_string()), true).unwrap();
    assert!(projected["items"][1].get("text").is_none());
    process.as_object_mut().unwrap().remove("agent");
    let projected = history_process(home.path(), WEB, "sales", Some(&process.to_string()), true).unwrap();
    assert_eq!(projected["items"][1]["text"],"masked summary");
    for raw in ["bad json", "{}", "{\"version\":2,\"items\":[]}", "{\"version\":1,\"items\":[{}]}"] {
        assert!(history_process(home.path(), WEB, "sales", Some(raw), true).is_none());
    }
    process["agent"] = json!("../sales");
    assert!(history_process(home.path(), WEB, "sales", Some(&process.to_string()), true).is_none());
    assert!(history_process(home.path(), OWN, "sales", Some(&process_fixture().to_string()), true).is_none());
}

#[tokio::test]
async fn process_history_rpc_bad_json_preserves_row_and_valid_process_is_projected() {
    let mut f = fixture(false).await;
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    let agent = f.home.path().join("agents/sales");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(agent.join("agent.toml"), "").unwrap();
    {
        let c = f.sessions.acquire().await;
        for raw in [process_fixture().to_string(), "invalid json".into()] {
            c.execute("INSERT INTO session_messages(session_id,role,content,tokens,timestamp,process_json)
                VALUES (?1,'assistant','answer',1,?2,?3)",params![WEB,AFTER,raw]).unwrap();
        }
    }
    let body = history(&f, WEB).await;
    let rows = body["messages"].as_array().unwrap();
    assert_eq!(rows.len(),4);
    assert_eq!(rows[2]["process"]["items"][1]["text"], "masked summary");
    assert_eq!(rows[3]["content"], "answer");
    assert!(rows[3].get("process").is_none());
    f.user.origin = duduclaw_auth::acl::ContextOrigin::Other;
    let body = history(&f, WEB).await;
    assert!(body["messages"].as_array().unwrap().iter().all(|r| r.get("process").is_none()));
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    std::fs::write(f.home.path().join("config.toml"), "[thinking]\npersist=false").unwrap();
    let body = history(&f, WEB).await;
    assert_eq!(body["messages"].as_array().unwrap().len(),4);
    assert!(body["messages"].as_array().unwrap().iter().all(|r| r.get("process").is_none()));
}

#[cfg(unix)]
#[tokio::test]
async fn process_history_personal_employee_gate_refuses_whole_transcript() {
    let f = fixture(false).await;
    let other = f.db.create_user("other@test.invalid","Other","Test-Password-12345",UserRole::Employee).unwrap();
    // Remove the fixture's shared binding before assigning another user's personal employee.
    f.db.unbind_agent(&f.user.user_id, "sales").unwrap();
    crate::personal_visibility::tests::record_personal(f.home.path(), "sales", &other.id);
    f.sessions.acquire().await.execute("INSERT INTO session_messages(session_id,role,content,timestamp,process_json)
        VALUES (?1,'assistant','private answer',?2,?3)",params![WEB,AFTER,process_fixture().to_string()]).unwrap();
    // Exercise the exact gate called before any history rows are loaded,
    // with explicit protected mode (no process-global runtime flag changes).
    assert!(f.handler.personal_data_gate_under(&f.user, super::super::personal_data_gate::Target {
        method:"chat.sessions.history", category:crate::personal_visibility::DataCategory::Sessions, agent:"sales",
    }, None, true).await.is_err());
}


#[tokio::test]
async fn process_history_cross_employee_acl_revoke_omits_only_process() {
    let mut f = fixture(false).await;
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    let dir = f.home.path().join("agents/helper");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "").unwrap();
    f.db.bind_agent(&f.user.user_id, "helper", AccessLevel::Viewer).unwrap();
    let mut process = process_fixture();
    process["agent"] = json!("helper");
    let raw = process.to_string();
    f.sessions.acquire().await.execute("INSERT INTO session_messages(session_id,role,content,timestamp,process_json)
        VALUES (?1,'assistant','answer from helper',?2,?3)", params![WEB,AFTER,raw]).unwrap();
    let body = history(&f, WEB).await;
    assert_eq!(body["messages"][2]["process"]["agent"], "helper");
    let (projected, agent, mode) = f.handler.authorized_history_process(
        &f.user, WEB, "sales", Some(&raw), None, false).await.unwrap();
    // Revoke after projection, keeping the cached request identity unchanged.
    f.db.unbind_agent(&f.user.user_id, "helper").unwrap();
    let mut messages = vec![json!({"content":"answer from helper","process":projected})];
    f.handler.recheck_history_processes(&f.user, &mut messages, &[(0, agent, mode)], None, false).await;
    assert!(messages[0].get("process").is_none());
    assert_eq!(messages[0]["content"], "answer from helper");
    let body = history(&f, WEB).await;
    assert!(body["messages"][2].get("process").is_none());
    assert_eq!(body["messages"][2]["content"], "answer from helper");
    // Even Admin cannot disclose an unknown or unreadable answerer.
    let admin = fixture(true).await;
    assert!(admin.handler.history_process_access(&admin.user, "ghost", None, false).await.is_none());
    f.db.bind_agent(&f.user.user_id, "helper", AccessLevel::Viewer).unwrap();
    std::fs::write(dir.join("agent.toml"), "broken = [").unwrap();
    assert!(history(&f, WEB).await["messages"][2].get("process").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn process_history_personal_answerer_ownership_rechecked_before_return() {
    for admin in [false, true] {
        let mut f = fixture(admin).await;
        f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        let dir = f.home.path().join("agents/helper");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "").unwrap();
        crate::personal_visibility::tests::record_personal(f.home.path(), "helper", &f.user.user_id);
        let mut process = process_fixture();
        process["agent"] = json!("helper");
        let raw = process.to_string();
        let (projected, agent, mode) = f.handler.authorized_history_process(
            &f.user, WEB, "sales", Some(&raw), None, true).await.unwrap();
        let other = f.db.create_user("new-owner@test.invalid", "Other", "Test-Password-12345", UserRole::Employee).unwrap();
        let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
        // Simulate an out-of-band mirror change past the immutable-owner guard.
        // Keep the old binding: the Personal gate must override it, including Admin.
        conn.execute_batch("DROP TRIGGER isolation_personal_agents_no_update").unwrap();
        conn.execute("UPDATE isolation_personal_agents SET owner_user_id=?1 WHERE agent_name='helper'", [&other.id]).unwrap();
        let mut messages = vec![json!({"content":"answer","process":projected})];
        f.handler.recheck_history_processes(&f.user, &mut messages, &[(0, agent, mode)], None, true).await;
        assert!(messages[0].get("process").is_none());
        assert_eq!(messages[0]["content"], "answer");
        assert!(f.handler.authorized_history_process(&f.user, WEB, "sales", Some(&raw), None, true).await.is_none());
    }
}

#[tokio::test]
async fn process_history_redaction_poison_hides_saved_process_and_final_projection() {
    let mut f = fixture(false).await;
    f.user.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    let dir = f.home.path().join("agents/sales");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "").unwrap();
    let raw = process_fixture().to_string();
    f.sessions.acquire().await.execute("INSERT INTO session_messages(session_id,role,content,timestamp,process_json)
        VALUES (?1,'assistant','answer',?2,?3)", params![WEB,AFTER,raw]).unwrap();
    let (projected, agent, mode) = f.handler.authorized_history_process(
        &f.user, WEB, "sales", Some(&raw), None, false).await.unwrap();
    std::fs::write(f.home.path().join("config.toml"), "[redaction]\nenabled=true").unwrap();
    crate::redaction_sources::set_current(f.home.path(), crate::redaction_sources::RedactionState::Poisoned);
    let mut messages = vec![json!({"content":"answer","process":projected})];
    f.handler.recheck_history_processes(&f.user, &mut messages, &[(0, agent, mode)], None, false).await;
    assert!(messages[0].get("process").is_none());
    assert_eq!(messages[0]["content"], "answer");
    for state in [crate::redaction_sources::RedactionState::Poisoned, crate::redaction_sources::RedactionState::Disabled] {
        crate::redaction_sources::set_current(f.home.path(), state);
        let body = history(&f, WEB).await;
        assert!(body["messages"][2].get("process").is_none());
        assert_eq!(body["messages"][2]["content"], "answer");
    }
}

#[tokio::test]
async fn conversation_search_and_runs_mask_vault_handles_before_matching_and_capping() {
    let f = fixture(true).await;
    f.sessions.acquire().await.execute("UPDATE session_messages SET content=?1 WHERE session_id=?2",
        params![format!("find-me {HISTORY_TOKEN}"), WEB]).unwrap();
    f.sessions.acquire().await.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES (?1,'assistant',?2,?3)",
        params![WEB, format!("reply {HISTORY_TOKEN}"), AFTER]).unwrap();
    let search = payload(f.handler.handle_search_query(json!({"agent_id":"sales","q":"find-me","sources":["conversations"]}), &f.user).await);
    assert!(!search["hits"].as_array().unwrap().is_empty());
    assert!(search["hits"].to_string().contains(HISTORY_MASK));
    assert!(!search["hits"].to_string().contains("<REDACT:"));
    for q in [HISTORY_TOKEN, "0123456789abcdef", "<REDACT:"] {
        let result = payload(f.handler.handle_search_query(json!({"agent_id":"sales","q":q,"sources":["conversations"]}), &f.user).await);
        assert!(result["hits"].as_array().unwrap().is_empty());
    }
    let list = payload(f.handler.handle_runs_list(json!({"agent_id":"sales"}), &f.user).await);
    let run = list["runs"].as_array().unwrap().iter().find(|r| r["session_id"] == WEB).unwrap();
    assert!(run["preview"].as_str().unwrap().contains(HISTORY_MASK));
    assert!(!list.to_string().contains("<REDACT:"));
    let detail = payload(f.handler.handle_runs_get(json!({"run_id":run["id"]}), &f.user).await);
    assert!(detail.to_string().contains(HISTORY_MASK));
    assert!(!detail.to_string().contains("<REDACT:"));
}
