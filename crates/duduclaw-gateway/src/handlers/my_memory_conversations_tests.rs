use super::*;
use duduclaw_auth::AccessLevel;
use rusqlite::{Connection, params};

const SINCE: &str = "2026-01-01T00:00:00.123456Z";
const SOURCE: &str = "telegram:123#agent:sales";

struct Fixture {
    home: tempfile::TempDir,
    handler: MethodHandler,
    db: Arc<UserDb>,
    sessions: crate::session::SessionManager,
    reader: UserContext,
    other: UserContext,
}

async fn fixture() -> Fixture {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::write(home.path().join("config.toml"), "[people]\n[member_api_keys]\nenabled=true\n").unwrap();
    crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let mut readers = Vec::new();
    for (name, channel_id) in [("reader", "123"), ("other", "456")] {
        let user = db.create_user(&format!("{name}@test.invalid"), name,
            "Test-Password-12345", UserRole::Employee).unwrap();
        db.bind_agent(&user.id, "sales", AccessLevel::Viewer).unwrap();
        db.bind_channel_identity(&user.id, "telegram", channel_id, true).unwrap();
        Connection::open(home.path().join("users.db")).unwrap().execute(
            "UPDATE channel_identities SET verified_at=?1 WHERE user_id=?2",
            params![chrono::DateTime::parse_from_rfc3339(SINCE).unwrap().timestamp_micros(), user.id]).unwrap();
        readers.push(db.live_user_context(&user.id).unwrap().unwrap());
    }
    let reader = readers.remove(0);
    let other = readers.remove(0);
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"memory-test-secret-32-bytes!!!!!!"))).await;
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    use crate::session_origin::{OriginKind, SessionOrigin};
    for id in [SOURCE, "telegram:456", "telegram:-100123", "discord:123", "telegram:123#agent:unbound"] {
        let agent = if id.ends_with("#agent:unbound") { "unbound" } else { "sales" };
        sessions.get_or_create_with_origin(id, agent, &SessionOrigin::of_kind(OriginKind::Channel)).await.unwrap();
    }
    for (id, owner) in [("webchat:own", &reader.user_id), ("webchat:other", &other.user_id)] {
        sessions.get_or_create_with_origin(id, "sales", &SessionOrigin::webchat_user(owner)).await.unwrap();
    }
    drop(SqliteMemoryEngine::new(&home.path().join("memory.db")).unwrap());
    let conn = Connection::open(home.path().join("memory.db")).unwrap();
    for (id, session, at, agent) in [
        ("own-a", SOURCE, SINCE, "sales"), ("own-b", SOURCE, SINCE, "sales"),
        ("before", SOURCE, "2026-01-01T00:00:00.123455Z", "sales"),
        ("other", "telegram:456", SINCE, "sales"),
        ("group", "telegram:-100123", SINCE, "sales"),
        ("discord", "discord:123", SINCE, "sales"),
        ("web-own", "webchat:own", SINCE, "sales"),
        ("web-other", "webchat:other", SINCE, "sales"),
        ("no-access", "telegram:123#agent:unbound", SINCE, "unbound"),
    ] {
        conn.execute("INSERT INTO memories(id,agent_id,content,timestamp) VALUES (?1,?2,?1,?3)",
            params![id, agent, SINCE]).unwrap();
        conn.execute("INSERT INTO memory_origins(memory_store,memory_id,agent_id,source_kind,
            source_session,source_observed_at,role,created_at)
            VALUES ('memories',?1,?2,'channel_message',?3,?4,'direct',?4)",
            params![id, agent, session, at]).unwrap();
    }
    Fixture { home, handler, db, sessions, reader, other }
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}
fn denied(frame: WsFrame) {
    assert!(matches!(frame, WsFrame::Response { ok: false, payload: None, .. }), "{frame:?}");
}
async fn call(f: &Fixture, params: Value) -> Value {
    payload(f.handler.handle_my_memory_rpc(METHOD, params, &f.reader).await)
}

#[tokio::test]
async fn conversation_memory_only_own_after_cutoff_and_audits_every_read() {
    let f = fixture().await;
    let response = payload(f.handler.handle(METHOD, json!({"limit":500}), &f.reader).await);
    assert_eq!(response["facts"].as_array().unwrap().len(), 2);
    assert_eq!(response["facts"][0]["content"], "own-b");
    assert_eq!(response["facts"][1]["content"], "own-a");
    for fact in response["facts"].as_array().unwrap() {
        assert_eq!(fact["channel"], "telegram");
        assert_eq!(fact["agent_id"], "sales");
        assert!(fact["id"].as_str().unwrap().starts_with("view:v1:ref:"));
        assert!(fact.get("source_session").is_none());
    }
    assert!(response["next_cursor"].is_null());
    assert!(!response.to_string().contains(SOURCE));
    assert_eq!(call(&f, json!({})).await, response);
    let audit = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(audit.lines().filter(|line| line.contains("own_channel_memory_listed")).count(), 2);
    assert!(!audit.contains("own-a") && !audit.contains(SOURCE));
    let other = payload(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.other).await);
    assert_eq!(other["facts"].as_array().unwrap().len(), 1);
    assert_eq!(other["facts"][0]["content"], "other");
    // Full mode never expands this endpoint's verified-source set.
    f.db.bind_agent(&f.reader.user_id, "sales", AccessLevel::Owner).unwrap();
    assert_eq!(call(&f, json!({})).await, response);
}

#[tokio::test]
async fn conversation_memory_cursor_is_opaque_bound_to_user_and_domain() {
    let mut f = fixture().await;
    let first = call(&f, json!({"limit":1})).await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = call(&f, json!({"limit":1,"cursor":cursor})).await;
    assert_eq!(second["facts"][0]["content"], "own-a");
    assert!(second["next_cursor"].is_null());
    assert_ne!(first["facts"][0]["id"], second["facts"][0]["id"]);
    denied(f.handler.handle_my_memory_rpc(METHOD, json!({"cursor":cursor}), &f.other).await);
    let foreign_domain = handles::issue_cursor(f.home.path(), &f.reader.user_id, "[\"other.rpc\",{}]").unwrap();
    for forged in [json!("raw|other"), json!(format!("{cursor}a")), json!(foreign_domain), json!(42),
        json!("[\"me.memory.from_conversations\",{\"observed_micros\":0,\"store\":\"memories\",\"id\":\"other\"}]")] {
        denied(f.handler.handle_my_memory_rpc(METHOD, json!({"cursor":forged}), &f.reader).await);
    }
    f.db.unbind_channel_identity("telegram", "123").unwrap();
    // Unbinding revokes the old login as well as the conversation authority.
    denied(f.handler.handle_my_memory_rpc(METHOD, json!({"cursor":cursor}), &f.reader).await);
    f.reader = f.db.live_user_context(&f.reader.user_id).unwrap().unwrap();
    assert!(call(&f, json!({"cursor":cursor})).await["facts"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn conversation_memory_keys_settings_accounts_and_audit_fail_closed() {
    let f = fixture().await;
    assert!(super::super::member_contract::MEMBER_KEY_CONVERSATION_METHODS.contains(&METHOD));
    assert!(super::super::member_contract::member_key_method(METHOD).is_none());
    assert_eq!(super::super::my_memory_rpc::minimum_role(METHOD), Some(UserRole::Employee));
    for include in [false, true] {
        let issued = f.db.member_key_create(&f.reader.user_id, "memory", 1,
            f.reader.credential_epoch, include, &[]).unwrap();
        let key = crate::member_keys::authenticate(f.home.path(), &f.db, &issued.secret).unwrap();
        denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &key).await);
        denied(f.handler.handle(METHOD, json!({}), &key).await);
    }
    for config in ["[people]\nown_channel_history=false", "[people]\nown_channel_history='bad'", "[broken"] {
        std::fs::write(f.home.path().join("config.toml"), config).unwrap();
        denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
    }
    std::fs::remove_file(f.home.path().join("config.toml")).unwrap();
    denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
    std::fs::write(f.home.path().join("config.toml"), "[people]").unwrap();
    let conn = Connection::open(f.home.path().join("users.db")).unwrap();
    for update in ["must_change_password=1", "must_change_password=0,status='suspended'"] {
        conn.execute(&format!("UPDATE users SET {update} WHERE id=?1"), [&f.reader.user_id]).unwrap();
        denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
    }
    let f = fixture().await;
    // Initialization already writes audit events; replace the file to make appending fail.
    std::fs::remove_file(f.home.path().join("security_audit.jsonl")).unwrap();
    std::fs::create_dir(f.home.path().join("security_audit.jsonl")).unwrap();
    denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
}

#[tokio::test]
async fn conversation_memory_recheck_detects_binding_acl_and_source_changes() {
    let f = fixture().await;
    let initial = authority(f.home.path(), &f.reader).unwrap();
    f.sessions.acquire().await.execute("UPDATE sessions SET user_cleared_at=?1 WHERE id=?2", params![SINCE, SOURCE]).unwrap();
    assert_eq!(recheck(f.home.path(), &f.reader, &initial).unwrap_err(), CHANGED);
    assert!(call(&f, json!({})).await["facts"].as_array().unwrap().is_empty());
    f.sessions.acquire().await.execute("UPDATE sessions SET user_cleared_at=NULL WHERE id=?1", [SOURCE]).unwrap();
    Connection::open(f.home.path().join("users.db")).unwrap().execute(
        "UPDATE channel_identities SET verified_at=verified_at+1 WHERE user_id=?1", [&f.reader.user_id]).unwrap();
    assert_eq!(recheck(f.home.path(), &f.reader, &initial).unwrap_err(), CHANGED);
    let initial = authority(f.home.path(), &f.reader).unwrap();
    f.db.bind_agent(&f.reader.user_id, "sales", AccessLevel::Owner).unwrap();
    assert_eq!(recheck(f.home.path(), &f.reader, &initial).unwrap_err(), CHANGED);
}

#[tokio::test]
async fn conversation_memory_foreign_and_invalid_sessions_do_not_exhaust_own_cap() {
    let f = fixture().await;
    {
        let conn = f.sessions.acquire().await;
        // Sort before the caller's session, reproducing the old global LIMIT.
        conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10001)
            INSERT INTO sessions(id,agent_id,origin_kind,last_active,created_at) SELECT 'telegram:100'||x,'sales','channel',?1,?1 FROM n", [SINCE]).unwrap();
        // These enter the SQL candidate range but fail final classification.
        conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10001)
            INSERT INTO sessions(id,agent_id,origin_kind,last_active,created_at) SELECT 'telegram:123#agent:bad#'||x,'sales','channel',?1,?1 FROM n", [SINCE]).unwrap();
    }
    let page = call(&f, json!({})).await;
    let contents: Vec<_> = page["facts"].as_array().unwrap().iter().map(|fact| fact["content"].as_str().unwrap()).collect();
    assert_eq!(contents, ["own-b", "own-a"]);
}

#[tokio::test]
async fn conversation_memory_own_source_overflow_refuses_partial_facts() {
    let f = fixture().await;
    f.sessions.acquire().await.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10001)
         INSERT INTO sessions(id,agent_id,origin_kind,last_active,created_at) SELECT 'telegram:123#agent:bucket_'||x,'sales','channel',?1,?1 FROM n", [SINCE]).unwrap();
    denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
}

#[tokio::test]
async fn conversation_memory_missing_stores_do_not_return_partial_facts() {
    let f = fixture().await;
    std::fs::remove_file(f.home.path().join("memory.db")).unwrap();
    assert!(call(&f, json!({})).await["facts"].as_array().unwrap().is_empty());
    assert!(!f.home.path().join("memory.db").exists());
    std::fs::write(f.home.path().join("memory.db"), "broken").unwrap();
    denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
    // The fixture and handler retain UserDb connections. Only Unix can
    // simulate losing this database while those connections remain open.
    #[cfg(unix)]
    {
        std::fs::remove_file(f.home.path().join("users.db")).unwrap();
        denied(f.handler.handle_my_memory_rpc(METHOD, json!({}), &f.reader).await);
    }
}

#[tokio::test]
async fn conversation_memory_recheck_reuses_sources_but_detects_source_replacement() {
    let f = fixture().await;
    let initial = authority(f.home.path(), &f.reader).unwrap();
    // An unrelated/new source cannot add data to the query already performed.
    f.sessions.acquire().await.execute("INSERT INTO sessions(id,agent_id,origin_kind,last_active,created_at)
        VALUES ('telegram:123#agent:another','sales','channel',?1,?1)", [SINCE]).unwrap();
    recheck(f.home.path(), &f.reader, &initial).unwrap();
    for update in ["origin_kind='unknown'", "agent_id='other'", "created_at='replacement'"] {
        let conn = f.sessions.acquire().await;
        conn.execute(&format!("UPDATE sessions SET {update} WHERE id=?1"), [SOURCE]).unwrap();
        drop(conn);
        assert_eq!(recheck(f.home.path(), &f.reader, &initial).unwrap_err(), CHANGED);
        f.sessions.acquire().await.execute("UPDATE sessions SET origin_kind='channel',agent_id='sales',created_at=?1 WHERE id=?2",
            params![initial.created_at[SOURCE], SOURCE]).unwrap();
    }
}
