use super::*;
use crate::approval::{mail_requester::tests::Fixture, owner_confirm::consumer_test_support::approve};
use rusqlite::params;
use serde_json::json;

async fn approved_google_chat_task(f: &Fixture) -> (ApprovalId, ActionGrant) {
    let store = crate::task_store::TaskStore::open(f.home.path()).unwrap();
    let mut task = crate::task_store::TaskRow::new(
        "owner-chat-task".into(), "Send update".into(), "Send the approved update".into(),
        "medium".into(), "alice".into(), "manager".into(),
    );
    task.status = "pending".into();
    store.insert_task(&task).await.unwrap();
    let task = store.get_task(&task.id).await.unwrap().unwrap();
    let (id, grant) = f.request_with_task("google_chat_send", Some(&task)).await;
    approve(f.home.path(), &f.broker, &id, &f.uid).await;
    (id, grant)
}

async fn assert_google_chat_task_change_refused(sql: &str) {
    let f = Fixture::new();
    let (id, grant) = approved_google_chat_task(&f).await;
    let tasks = rusqlite::Connection::open(f.home.path().join("tasks.db")).unwrap();
    assert_eq!(tasks.execute(sql, ["owner-chat-task"]).unwrap(), 1);
    let before = f.broker.get(&id).await.unwrap().unwrap();
    let approvals = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.home.path())).unwrap();
    // The owner's decision is still valid; task authority must independently
    // prevent consumption after a manager edits, reassigns or closes the task.
    assert!(crate::approval::owner_confirm::accepts(&approvals, &before));
    assert!(matches!(verify_and_consume(&f.broker, &id, &grant).await,
        Err(GrantRefusal::Store(reason)) if reason.contains("task")));
    let after = f.broker.get(&id).await.unwrap().unwrap();
    assert_eq!(after.status, ApprovalStatus::Approved);
    assert_eq!(after.invalidated_reason, None);
    assert_eq!(after.decided_by, before.decided_by);
    assert_eq!(after.decided_at, before.decided_at);
}

#[tokio::test]
async fn owner_google_chat_task_contract_changed_refuses_unconsumed() {
    assert_google_chat_task_change_refused(
        "UPDATE tasks SET description='Changed authority contract' WHERE id=?1",
    ).await;
}

#[tokio::test]
async fn owner_google_chat_task_reassigned_refuses_unconsumed() {
    assert_google_chat_task_change_refused(
        "UPDATE tasks SET assigned_to='bob' WHERE id=?1",
    ).await;
}

#[tokio::test]
async fn owner_google_chat_task_closed_refuses_unconsumed() {
    assert_google_chat_task_change_refused(
        "UPDATE tasks SET status='done' WHERE id=?1",
    ).await;
}

#[tokio::test]
async fn owner_google_chat_task_unchanged_consumed_once() {
    let f = Fixture::new();
    let (id, grant) = approved_google_chat_task(&f).await;
    let other = ApprovalBroker::open(f.home.path()).unwrap();
    let (a, b) = tokio::join!(verify_and_consume(&f.broker, &id, &grant), verify_and_consume(&other, &id, &grant));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert_eq!(verify_and_consume(&f.broker, &id, &grant).await, Err(GrantRefusal::NotApproved));
    let rec = f.broker.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.status, ApprovalStatus::Invalidated);
    assert!(rec.invalidated_reason.unwrap().starts_with(CONSUMED_PREFIX));
}

#[tokio::test]
async fn owner_decided_mail_consumed_once() {
    let f = Fixture::new();
    let (id, grant) = f.request("mail_send").await;
    approve(f.home.path(), &f.broker, &id, &f.uid).await;
    let other = ApprovalBroker::open(f.home.path()).unwrap();
    let (a, b) = tokio::join!(verify_and_consume(&f.broker, &id, &grant), verify_and_consume(&other, &id, &grant));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(verify_and_consume(&f.broker, &id, &grant).await.is_err());
    let rec = f.broker.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.status, ApprovalStatus::Invalidated);
    assert!(rec.invalidated_reason.unwrap().strip_prefix(CONSUMED_PREFIX).is_some());
    let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.home.path())).unwrap();
    let linked: i64 = conn.query_row("SELECT count(*) FROM owner_decisions d JOIN approvals a ON a.id=d.approval_id
        WHERE a.id=?1 AND a.status='invalidated' AND d.user_id=?2 AND d.approve=1 AND a.decided_at=d.decided_at",
        params![id.as_str(), f.uid], |row| row.get(0)).unwrap();
    assert_eq!(linked, 1);
}

#[tokio::test]
async fn owner_prefix_without_ledger_refused() {
    let f = Fixture::new();
    // Both the legacy mail fallback and generic ActionGrant path must refuse.
    for tool in ["mail_send", "gmail_send_draft", "odoo_message_send"] {
        for marker in [format!("owner:{}:web", f.uid), format!("owner:{}:web:extra", f.uid)] {
            let (id, grant) = f.request(tool).await;
            let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.home.path())).unwrap();
            conn.execute("UPDATE approvals SET status='approved',decided_by=?1,decided_at=?2 WHERE id=?3",
                params![marker, chrono::Utc::now().to_rfc3339(), id.as_str()]).unwrap();
            assert_eq!(verify_and_consume(&f.broker, &id, &grant).await, Err(GrantRefusal::Mismatch));
            assert_eq!(f.broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
        }
    }
}

#[tokio::test]
async fn owner_consumption_rechecks_payload_ledger_expiry_and_revocation() {
    for change in ["arguments", "grant", "rebound", "summary", "answer", "binding_expiry", "expiry", "revoked",
        "policy", "self_approval", "malformed_policy", "missing_users", "identity", "ledger", "ledger_denied", "ledger_unreadable"] {
        let f = Fixture::new();
        let (id, grant) = f.request("mail_send").await;
        approve(f.home.path(), &f.broker, &id, &f.uid).await;
        let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.home.path())).unwrap();
        let rec = f.broker.get(&id).await.unwrap().unwrap();
        match change {
            "arguments" | "grant" | "rebound" => {
                let mut payload = rec.payload.clone();
                if change == "grant" { payload["action_grant"]["args_digest"] = json!("forged"); }
                else { payload["arguments"]["to"] = json!("other@example.com"); }
                let mut binding = rec.binding.clone().unwrap();
                if change == "rebound" {
                    payload["action_grant"] = ActionGrant::build("alice", "mail_send", &payload).to_json();
                    binding.payload_hash = crate::approval::payload_hash(&payload);
                }
                conn.execute("UPDATE approvals SET payload=?1,binding_json=?2 WHERE id=?3",
                    params![payload.to_string(), serde_json::to_string(&binding).unwrap(), id.as_str()]).unwrap();
                // Even a newly computed grant cannot reuse the old decision.
                let edited = ActionGrant::build("alice", "mail_send", &payload);
                assert!(verify_and_consume(&f.broker, &id, &edited).await.is_err(), "{change}");
            }
            "summary" => { conn.execute("UPDATE approvals SET summary='edited' WHERE id=?1", [id.as_str()]).unwrap(); }
            "answer" => { conn.execute("UPDATE approvals SET answer_json='\"edit requested\"' WHERE id=?1", [id.as_str()]).unwrap(); }
            "binding_expiry" => {
                let mut binding = rec.binding.unwrap(); binding.expires_at = "2000-01-01T00:00:00Z".into();
                conn.execute("UPDATE approvals SET binding_json=?1 WHERE id=?2",
                    params![serde_json::to_string(&binding).unwrap(), id.as_str()]).unwrap();
            }
            "expiry" => { conn.execute("UPDATE approvals SET created_at='2000-01-01T00:00:00Z' WHERE id=?1", [id.as_str()]).unwrap(); }
            "revoked" => { conn.execute("UPDATE approvals SET status='invalidated',invalidated_reason='revoked' WHERE id=?1", [id.as_str()]).unwrap(); }
            "policy" => { std::fs::write(f.home.path().join("config.toml"), "[approval.confirm_policy]\nmail_external='approver'\n").unwrap(); }
            "self_approval" => { std::fs::write(f.home.path().join("config.toml"), "[approval]\nforbid_self_approval=true\n").unwrap(); }
            "malformed_policy" => { std::fs::write(f.home.path().join("config.toml"), "[approval").unwrap(); }
            "missing_users" => { drop(f.db); std::fs::rename(f.home.path().join("users.db"), f.home.path().join("users.revoked.db")).unwrap(); }
            "identity" => { f.db.bind_agent(&f.uid, "alice", duduclaw_auth::AccessLevel::Viewer).unwrap(); }
            "ledger" => { conn.execute("DELETE FROM owner_decisions WHERE approval_id=?1", [id.as_str()]).unwrap(); }
            "ledger_denied" => { conn.execute("UPDATE owner_decisions SET approve=0 WHERE approval_id=?1", [id.as_str()]).unwrap(); }
            "ledger_unreadable" => { conn.execute_batch("DROP TABLE owner_decisions").unwrap(); }
            _ => unreachable!(),
        }
        assert!(verify_and_consume(&f.broker, &id, &grant).await.is_err(), "{change}");
        assert!(!f.broker.get(&id).await.unwrap().unwrap().invalidated_reason
            .is_some_and(|reason| reason.strip_prefix(CONSUMED_PREFIX).is_some()), "{change}");
    }
}

#[tokio::test]
async fn owner_odoo_grant_requires_explicit_policy_and_consumes_once() {
    let f = Fixture::new();
    std::fs::write(f.home.path().join("config.toml"), "[approval.confirm_policy]\nodoo_message='owner'\n").unwrap();
    let (id, grant) = f.request("odoo_message_send").await;
    approve(f.home.path(), &f.broker, &id, &f.uid).await;
    verify_and_consume(&f.broker, &id, &grant).await.unwrap();
    assert!(verify_and_consume(&f.broker, &id, &grant).await.is_err());
}

#[tokio::test]
async fn owner_edit_denial_cannot_be_consumed() {
    use crate::approval::{owner_confirm, decision_service::{self, Decider, DecisionEnv}};
    let f = Fixture::new();
    let (id, grant) = f.request("mail_send").await;
    let rec = f.broker.get(&id).await.unwrap().unwrap();
    let ctx = f.db.live_user_context(&f.uid).unwrap().unwrap();
    let env = DecisionEnv { home:f.home.path().into(), broker:f.broker.clone(), registry:None, users:Some(std::sync::Arc::new(
        duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap())) };
    crate::google_personal::DASHBOARD_SESSION.scope(Some((f.uid.clone(),
        "00000000-0000-4000-8000-000000000005".into())), async {
        let proof = owner_confirm::eligible(f.home.path(), &rec).unwrap()
            .for_web_decision(&rec, &ctx, false, Some(&crate::approval::decision_digest_at(f.home.path(), &rec)), Some("請改成明天寄出")).unwrap();
        decision_service::decide(&env, &id, false, "", &Decider::Owner(proof)).await.unwrap();
    }).await;
    assert_eq!(verify_and_consume(&f.broker, &id, &grant).await, Err(GrantRefusal::NotApproved));
}
