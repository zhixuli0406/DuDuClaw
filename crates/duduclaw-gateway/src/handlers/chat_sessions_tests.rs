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
        // Keep the old binding: the Personal gate must override it, including Admin.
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
