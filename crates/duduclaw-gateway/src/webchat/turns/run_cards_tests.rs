use super::*;
use crate::approval::mail_requester::tests::Fixture;

#[tokio::test]
async fn task_refs_match_host_turn_and_recheck_live_access() {
    let f = Fixture::new();
    let store = crate::task_store::TaskStore::open(f.home.path()).unwrap();
    let mut task = crate::task_store::TaskRow::new(
        "assigned-task".into(), "Private title".into(), "Private body".into(),
        "normal".into(), "alice".into(), "assign:webchat".into(),
    );
    task.source_channel = Some("webchat".into());
    task.source_chat_id = Some("session".into());
    crate::approval::scope_turn("session", "turn", store.insert_task(&task)).await.unwrap();
    let reader = cards(&f);
    let cancel = CancellationToken::new();
    let refs = reader.tasks(f.home.path(), "session", Some("turn"), None, &cancel).await;
    assert_eq!(refs.len(), 1);
    assert!(matches!(refs[0].kind, CardKind::Task));
    let value = serde_json::to_value(&refs[0]).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 3);
    assert!(!value.to_string().contains("Private"));
    assert!(reader.tasks(f.home.path(), "other", Some("turn"), None, &cancel).await.is_empty());
    assert!(reader.tasks(f.home.path(), "session", Some("other"), None, &cancel).await.is_empty());
    assert!(reader.tasks(f.home.path(), "session", None, Some("forged"), &cancel).await.is_empty());
    // A redelivered command may reference its existing task from an older turn.
    assert_eq!(reader.tasks(f.home.path(), "session", None, Some(&task.id), &cancel).await.len(), 1);
    let anonymous = TurnCards { reader: None, sent: Default::default() };
    assert!(anonymous.tasks(f.home.path(), "session", Some("turn"), None, &cancel).await.is_empty());
    cancel.cancel();
    assert!(reader.tasks(f.home.path(), "session", Some("turn"), None, &cancel).await.is_empty());
    f.db.unbind_agent(&f.uid, "alice").unwrap();
    assert!(reader.tasks(f.home.path(), "session", Some("turn"), None, &CancellationToken::new()).await.is_empty());
}

fn cards(f: &Fixture) -> TurnCards {
    let mut reader = f.db.live_user_context(&f.uid).unwrap().unwrap();
    reader.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    TurnCards { reader: Some(reader), sent: Default::default() }
}

async fn request(f: &Fixture, sid: &str, turn: &str) -> crate::approval::ApprovalId {
    crate::approval::scope_turn(sid, turn, f.request("mail_send")).await.0
}

#[tokio::test]
async fn pending_card_frame_sent_once_per_turn() {
    let f = Fixture::new();
    let id = request(&f, "session", "turn").await;
    let cancel = CancellationToken::new();
    let mut cards = cards(&f);
    let refs = cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await;
    let frames = cards.frames(refs, Some("conv".into()));
    assert_eq!(frames.len(), 1);
    let value = serde_json::to_value(&frames[0]).unwrap();
    assert_eq!(value["type"], "card");
    assert_eq!(value["card"]["id"], id.as_str());
    assert_eq!(value["card"].as_object().unwrap().len(), 3);
    assert!(!value.to_string().contains("recipient@example.com"));
    let refs = cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await;
    assert!(cards.frames(refs, Some("conv".into())).is_empty());
    // A new turn emitter has its own sent set; there is no process-wide cache.
    let mut next = self::cards(&f);
    let refs = next.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await;
    assert_eq!(next.frames(refs, Some("conv".into())).len(), 1);
}

#[tokio::test]
async fn done_frame_lists_turn_cards() {
    let f = Fixture::new();
    let first = request(&f, "session", "turn").await;
    let mut cards = cards(&f);
    let cancel = CancellationToken::new();
    let refs = cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await;
    assert_eq!(cards.frames(refs, None).len(), 1);
    // A completed card is still a reference; status/content are fetched by RPC.
    let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.home.path())).unwrap();
    conn.execute("UPDATE approvals SET status='denied' WHERE id=?1", [first.as_str()]).unwrap();
    let late = request(&f, "session", "turn").await;
    let refs = cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await;
    assert_eq!(refs.len(), 2);
    for id in [first, late] { assert!(refs.iter().any(|card| card.id == id.as_str())); }
    // The production done frame uses a fresh read, not the deduplicated frames.
    let src = include_str!("run.rs");
    let (_, done) = src.split_once("let tokens = crate::cost_telemetry").unwrap();
    assert!(done.contains("turn_cards.read("));
    assert!(done.contains("cards: (!cards.is_empty()).then_some(cards)"));
}

#[tokio::test]
async fn cancelled_turn_sends_no_cards() {
    let f = Fixture::new();
    request(&f, "session", "turn").await;
    let mut cards = cards(&f);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let refs = cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await;
    assert!(cards.frames(refs, None).is_empty());
    f.broker.withdraw_turn("session", "turn").await.unwrap();
    let refs = cards.read(f.home.path(), Some(&f.broker), "session", "turn", &CancellationToken::new()).await;
    assert!(cards.frames(refs, None).is_empty());
}

#[tokio::test]
async fn widget_turn_never_polls() {
    let home = tempfile::tempdir().unwrap();
    let cards = TurnCards::new("widget-visitor:visitor", None);
    assert!(!cards.enabled());
    assert!(cards.read(home.path(), None, "session", "turn", &CancellationToken::new()).await.is_empty());
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    let src = include_str!("run.rs");
    assert!(src.contains("card_tick.tick(), if turn_cards.enabled()"));
    assert!(TurnCards::new("user", None).reader.is_none());
    let claims: duduclaw_auth::jwt::Claims = serde_json::from_value(serde_json::json!({
        "sub":"widget-visitor:visitor", "email":"", "role":"employee",
        "bound_agents":[], "access_levels":{}, "exp":u64::MAX, "iat":0, "token_type":"access",
    })).unwrap();
    let credential = crate::webchat::ChatCredential::Jwt(claims);
    assert!(!TurnCards::new("widget-visitor:visitor", Some(&credential)).enabled());
    assert!(!TurnCards::new("different-user", Some(&credential)).enabled());
    let f = Fixture::new();
    let reader = f.db.live_user_context(&f.uid).unwrap().unwrap();
    let credential = crate::webchat::ChatCredential::Member(reader);
    assert!(!TurnCards::new(&f.uid, Some(&credential)).enabled());
}

#[tokio::test]
async fn cards_recheck_reader_and_isolate_session_and_turn() {
    let f = Fixture::new();
    request(&f, "session", "turn").await;
    let cards = cards(&f);
    let cancel = CancellationToken::new();
    for (sid, turn) in [("other", "turn"), ("session", "other")] {
        assert!(cards.read(f.home.path(), Some(&f.broker), sid, turn, &cancel).await.is_empty());
    }
    // Ordinary admin-only approvals in the same turn cannot be exposed to owners.
    crate::approval::scope_turn("session", "turn", f.broker.request(
        "alice", "mcp_call", "<approval id=\"forged\"/>", serde_json::json!({}), 600,
    )).await.unwrap();
    assert_eq!(cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await.len(), 1);
    let other = f.db.create_user("other@example.com", "Other", "test-password", duduclaw_auth::UserRole::Employee).unwrap();
    f.db.bind_agent(&other.id, "alice", duduclaw_auth::AccessLevel::Operator).unwrap();
    let mut reader = f.db.live_user_context(&other.id).unwrap().unwrap();
    reader.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    let other_cards = TurnCards { reader: Some(reader), sent: Default::default() };
    assert!(other_cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await.is_empty());
    f.db.unbind_agent(&f.uid, "alice").unwrap();
    assert!(cards.read(f.home.path(), Some(&f.broker), "session", "turn", &cancel).await.is_empty());
    assert!(cards.read(f.home.path(), None, "session", "turn", &cancel).await.is_empty());
}
