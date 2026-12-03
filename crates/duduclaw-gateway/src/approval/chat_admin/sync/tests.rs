use super::*;
use super::super::deliver::tests::Recording;
use serde_json::json;

async fn fixture() -> (crate::fs_safe::GatewayTestHome, ApprovalStore, ApprovalRecord, Receipt) {
    let home = crate::fs_safe::gateway_test_home();
    let store = ApprovalStore::open_in_memory().unwrap();
    let rec: ApprovalRecord = serde_json::from_value(json!({
        "id":uuid::Uuid::new_v4().to_string(), "agent_id":"alice", "action_kind":"mail_send",
        "summary":"private subject", "payload":{"body":"private body"}, "status":"pending",
        "created_at":Utc::now().to_rfc3339(), "ttl_seconds":3600,
        "decided_at":null, "decided_by":null,
    })).unwrap();
    store.insert(&rec).await.unwrap();
    let receipt = Receipt {
        proof_id: Some("fixture-proof".into()),
        card_id:uuid::Uuid::new_v4().to_string(), approval_id:rec.id.to_string(), purpose:"rm028".into(),
        user_id:uuid::Uuid::new_v4().to_string(), channel:"telegram".into(), account:"telegram:alice".into(),
        principal:"123".into(), dm:"123".into(), message_id:Some("42".into()),
        digest:crate::approval::decision_digest_at(home.path(), &rec), tier:"owner".into(),
        valid_until:rec.deadline_rfc3339().unwrap(), status:"live".into(), sent_at:Utc::now().to_rfc3339(),
    };
    receipts::insert(&store, &receipt).await.unwrap();
    (home, store, rec, receipt)
}

async fn state(store: &ApprovalStore, rec: &ApprovalRecord, status: &str, answer: Option<&str>) -> ApprovalRecord {
    store.conn.lock().await.execute(
        "UPDATE approvals SET status=?1, decided_by=?2, decided_at=?3, answer_json=?4 WHERE id=?5",
        rusqlite::params![status, format!("owner:{}:web", uuid::Uuid::new_v4()), Utc::now().to_rfc3339(),
            answer.map(|note| json!(note).to_string()), rec.id.as_str()],
    ).unwrap();
    store.get(&rec.id).await.unwrap().unwrap()
}

#[tokio::test]
async fn web_decision_rewrites_channel_card() {
    let (home, store, rec, receipt) = fixture().await;
    // A second delivery of another approval must never receive this state.
    let mut other = receipt.clone();
    other.card_id = uuid::Uuid::new_v4().to_string(); other.approval_id = ApprovalId::new().to_string();
    other.dm = "456".into(); other.message_id = Some("99".into());
    receipts::insert(&store, &other).await.unwrap();
    let rec = state(&store, &rec, "approved", None).await;
    let sender = Recording::new(&store);
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    assert_eq!(*sender.edit_destinations.lock().unwrap(), vec![("123".into(), "42".into())]);
    let edits = sender.edits.lock().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].0, "telegram:alice");
    assert_eq!(edits[0].1.as_deref(), Some("alice"));
    assert!(!edits[0].2.contains("private"));
    assert_eq!(receipts::live_owner_cards(&store).await.unwrap(), vec![other]);
    assert_eq!(store.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
}

#[tokio::test]
async fn expiry_rewrites_rm028_card() {
    let (home, store, rec, _) = fixture().await;
    let rec = state(&store, &rec, "expired", None).await;
    let sender = Recording::new(&store);
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    assert_eq!(sender.edits.lock().unwrap().len(), 1);
    let status: String = store.conn.lock().await.query_row(
        "SELECT status FROM chat_admin_cards", [], |r| r.get(0)).unwrap();
    assert_eq!(status, "expired");
}

#[tokio::test]
async fn edited_revoked_and_changed_cards_only_reveal_state() {
    for mode in ["edit", "withdraw", "change", "proof_revoked"] {
        let (home, store, mut rec, _) = fixture().await;
        match mode {
            "edit" => rec = state(&store, &rec, "denied", Some("private edit note")).await,
            "withdraw" => {
                rec = state(&store, &rec, "denied", None).await;
                store.conn.lock().await.execute("UPDATE approvals SET decided_by='system:withdraw'", []).unwrap();
                rec = store.get(&rec.id).await.unwrap().unwrap();
            }
            "change" => {
                store.conn.lock().await.execute("UPDATE approvals SET summary='changed private subject'", []).unwrap();
                rec = store.get(&rec.id).await.unwrap().unwrap();
            }
            _ => (), // No live proof: fail closed and retire the old buttons.
        }
        let sender = Recording::new(&store);
        sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
        let edits = sender.edits.lock().unwrap();
        assert_eq!(edits.len(), 1, "{mode}");
        assert!(!edits[0].2.contains("private"));
        assert!(receipts::live_owner_cards(&store).await.unwrap().is_empty());
    }
}

struct FailedEdit(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl Sender for FailedEdit {
    async fn supports(&self, _: &Target) -> bool { panic!("sync must not discover targets") }
    async fn send(&self, _: &Target, _: &card::ChatCard, _: &str) -> Result<Option<PushedMessage>, ()> {
        panic!("sync must not send new cards")
    }
    async fn replace(&self, _: &Target, _: Option<&PushedMessage>) -> bool { panic!("sync must edit receipts only") }
    async fn remind(&self, _: &Target, _: Option<&str>, _: &str) -> bool { panic!("sync must not notify others") }
    async fn edit(&self, _: &Target, _: &PushedMessage, _: &str) -> bool {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        false
    }
}

#[tokio::test]
async fn failed_edit_is_terminal_and_does_not_block_decision() {
    let (home, store, rec, _) = fixture().await;
    let rec = state(&store, &rec, "approved", None).await;
    let sender = FailedEdit(std::sync::atomic::AtomicUsize::new(0));
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    assert_eq!(sender.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(receipts::live_owner_cards(&store).await.unwrap().is_empty());
    assert_eq!(store.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
}

#[tokio::test]
async fn consumed_channel_card_is_left_to_the_press_adapter() {
    let (home, store, rec, _) = fixture().await;
    store.conn.lock().await.execute("UPDATE chat_admin_cards SET status='consumed'", []).unwrap();
    let rec = state(&store, &rec, "approved", None).await;
    let sender = Recording::new(&store);
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    assert!(sender.edits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pending_owner_receipt_expires_without_admin_feature() {
    let (home, store, rec, _) = fixture().await;
    store.conn.lock().await.execute("UPDATE chat_admin_cards SET valid_until='2000-01-01T00:00:00Z'", []).unwrap();
    let sender = Recording::new(&store);
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    assert_eq!(sender.edits.lock().unwrap().len(), 1);
    assert!(receipts::live_owner_cards(&store).await.unwrap().is_empty());
}

#[tokio::test]
async fn stale_sync_snapshot_cannot_retire_new_decision() {
    let (home, store, rec, _) = fixture().await;
    let current = state(&store, &rec, "approved", None).await;
    let sender = Recording::new(&store);
    sync_owner_with_sender(home.path(), &store, &rec, &sender).await;
    assert!(sender.edits.lock().unwrap().is_empty());
    assert_eq!(receipts::live_owner_cards(&store).await.unwrap().len(), 1);
    sync_owner_with_sender(home.path(), &store, &current, &sender).await;
    assert_eq!(sender.edits.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn elapsed_edit_windows_rewrite_retired_cards_without_reply() {
    for status in ["awaiting", "claimed", "expired"] {
        let (home, store, rec, receipt) = fixture().await;
        {
            let conn = store.conn.lock().await;
            conn.execute("UPDATE chat_admin_cards SET status='retired' WHERE card_id=?1", [&receipt.card_id]).unwrap();
            conn.execute("INSERT INTO owner_edit_replies(card_id,account_id,started_at,deadline,status)
                VALUES(?1,'telegram',?2,?3,?4)", rusqlite::params![receipt.card_id,
                    Utc::now().timestamp_millis()-600_001, Utc::now().timestamp_millis()-1, status]).unwrap();
        }
        let sender = Recording::new(&store);
        expire_owner_edits_with_sender(home.path(), &store, &sender).await;
        expire_owner_edits_with_sender(home.path(), &store, &sender).await;
        let edits = sender.edits.lock().unwrap();
        assert_eq!(edits.len(), 1);
        assert!(!edits[0].2.contains("private"));
        assert!(!edits[0].2.contains("10"));
        assert!(edits[0].2.contains("網頁") || edits[0].2.contains("web") || edits[0].2.contains("Web"));
        drop(edits);
        let conn = store.conn.lock().await;
        assert_eq!(conn.query_row("SELECT status FROM owner_edit_replies WHERE card_id=?1",
            [&receipt.card_id], |r| r.get::<_, String>(0)).unwrap(), "expired");
        assert_eq!(receipts::owner_in_connection(&conn, &receipt.card_id).unwrap().status, "expired");
        drop(conn);
        assert_eq!(store.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
    }
}

#[tokio::test]
async fn content_change_racing_owner_sync_keeps_card_live_for_next_pass() {
    let (home, store, rec, receipt) = fixture().await;
    store.conn.lock().await.execute("UPDATE approvals SET summary='changed private content' WHERE id=?1",
        [rec.id.as_str()]).unwrap();
    assert!(!receipts::mark_owner_sync(&store, &receipt.card_id, TerminalStatus::Retired, home.path(), &rec).await.unwrap());
    assert_eq!(receipts::live_owner_cards(&store).await.unwrap().len(), 1);
    let current = store.get(&rec.id).await.unwrap().unwrap();
    let sender = Recording::new(&store);
    sync_owner_with_sender(home.path(), &store, &current, &sender).await;
    assert!(receipts::live_owner_cards(&store).await.unwrap().is_empty());
    assert_eq!(sender.edits.lock().unwrap().len(), 1);
}
