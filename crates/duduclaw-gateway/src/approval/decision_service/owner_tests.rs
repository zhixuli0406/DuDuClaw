use super::*;
use crate::approval::{mail_requester::tests::Fixture, owner_confirm};
use duduclaw_auth::AccessLevel;

const SESSION: &str = "00000000-0000-4000-8000-000000000001";
fn env(f: &Fixture) -> DecisionEnv {
    DecisionEnv { home:f.home.path().to_path_buf(), registry:None, users:Some(Arc::new(UserDb::new(&f.home.path().join("users.db")).unwrap())), broker:f.broker.clone() }
}
async fn record(f: &Fixture) -> ApprovalRecord {
    let (id, _) = f.request("mail_send").await;
    f.broker.get(&id).await.unwrap().unwrap()
}
fn proof(f: &Fixture, rec: &ApprovalRecord) -> Decider {
    let ctx = f.db.live_user_context(&f.uid).unwrap().unwrap();
    Decider::Owner(owner_confirm::eligible(f.home.path(), rec).unwrap()
        .for_web_decision(rec, &ctx, true, Some(&super::super::decision_digest_at(f.home.path(), rec)), None).unwrap())
}
fn conn(f: &Fixture) -> rusqlite::Connection {
    rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.home.path())).unwrap()
}
fn count(f: &Fixture, id: &ApprovalId) -> i64 {
    conn(f).query_row("SELECT count(*) FROM owner_decisions WHERE approval_id=?1",
        [id.as_str()], |r| r.get(0)).unwrap()
}

#[test]
fn owner_marker_full_split_and_exact_surface() {
    use owner_confirm::ledger::DecidedBy;
    let uid = uuid::Uuid::new_v4().to_string();
    for surface in ["web", "telegram", "googlechat"] {
        let value = format!("owner:{uid}:{surface}");
        assert_eq!(value.parse::<DecidedBy>().unwrap().to_string(), value);
    }
    for value in [format!("dashboard:{uid}:web"), format!("chat-admin:{uid}:web"),
        format!("owner:{uid}:web:extra"), format!("owner:{uid}:web:"), format!("owner:{uid}:Web"),
        format!("owner:{uid}:web.evil"), format!("owner:{uid}:line"), format!("owner:{uid}"),
        "owner::web".into(), "owner:system:web".into(), format!(" owner:{uid}:web")] {
        assert!(value.parse::<DecidedBy>().is_err(), "{value}");
    }
}

#[tokio::test]
async fn owner_requires_authenticated_decision_proof() {
    let f = Fixture::new();
    let rec = record(&f).await;
    let by = Decider::Owner(owner_confirm::eligible(f.home.path(), &rec).unwrap());
    assert!(decide(&env(&f), &rec.id, true, "", &by).await.is_err());
    assert_eq!(count(&f, &rec.id), 0);
}

#[tokio::test]
async fn owner_eligibility_rechecked_after_waiting_for_decision_lock() {
    let f = Fixture::new();
    let rec = record(&f).await;
    crate::google_personal::DASHBOARD_SESSION.scope(Some((f.uid.clone(), SESSION.into())), async {
        let by = proof(&f, &rec);
        let env = env(&f);
        let lock = decision_lock(rec.id.as_str());
        let guard = lock.lock().await;
        let decision = decide(&env, &rec.id, true, "", &by);
        tokio::pin!(decision);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), decision.as_mut()).await.is_err());
        f.db.bind_agent(&f.uid, "alice", AccessLevel::Viewer).unwrap();
        drop(guard);
        assert!(decision.await.is_err());
    }).await;
    assert_eq!(count(&f, &rec.id), 0);
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
}

#[tokio::test]
async fn owner_decision_revalidates_transaction_snapshot_and_identity() {
    let f = Fixture::new();
    let rec = record(&f).await;
    crate::google_personal::DASHBOARD_SESSION.scope(Some((f.uid.clone(), SESSION.into())), async {
        let Decider::Owner(proof) = proof(&f, &rec) else { unreachable!() };
        let mut conn = conn(&f);
        let tx = conn.transaction().unwrap();
        assert!(owner_confirm::ledger::validate_in_transaction(f.home.path(), &tx, &rec, &proof, true).is_ok());
        // An uncommitted RM-143 receipt must be seen on this same connection,
        // not through a second read-only connection with an older snapshot.
        tx.execute("INSERT INTO chat_admin_cards
            (card_id,approval_id,purpose,user_id,channel,account,principal,dm,digest,tier,valid_until,status,sent_at)
            VALUES ('receipt',?1,'rm143',?2,'telegram','bot','human','human','digest','T2',?3,'live',?3)",
            rusqlite::params![rec.id.as_str(), f.uid, chrono::Utc::now().to_rfc3339()]).unwrap();
        assert!(owner_confirm::ledger::validate_in_transaction(f.home.path(), &tx, &rec, &proof, true).is_err());
        tx.rollback().unwrap();
        rusqlite::Connection::open(f.home.path().join("users.db")).unwrap()
            .execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&f.uid]).unwrap();
        assert!(decide(&env(&f), &rec.id, true, "", &Decider::Owner(proof)).await.is_err());
    }).await;
    assert_eq!(count(&f, &rec.id), 0);
}

#[tokio::test]
async fn owner_ledger_failure_rolls_back_status_and_answer() {
    let f = Fixture::new();
    let rec = record(&f).await;
    conn(&f).execute_batch("CREATE TRIGGER fail_owner_ledger BEFORE INSERT ON owner_decisions
        BEGIN SELECT RAISE(ABORT, 'forced owner ledger failure'); END;").unwrap();
    crate::google_personal::DASHBOARD_SESSION.scope(Some((f.uid.clone(), SESSION.into())), async {
        let ctx = f.db.live_user_context(&f.uid).unwrap().unwrap();
        let proof = owner_confirm::eligible(f.home.path(), &rec).unwrap()
            .for_web_decision(&rec, &ctx, false, Some(&crate::approval::decision_digest_at(f.home.path(), &rec)), Some("改成下週一")).unwrap();
        assert!(decide(&env(&f), &rec.id, false, "", &Decider::Owner(proof)).await.is_err());
    }).await;
    let saved = f.broker.get(&rec.id).await.unwrap().unwrap();
    assert_eq!(saved.status, ApprovalStatus::Pending);
    assert_eq!(saved.answer, None);
    assert_eq!(saved.decided_by, None);
    assert_eq!(saved.decided_at, None);
    assert_eq!(count(&f, &rec.id), 0);
}

#[tokio::test]
async fn owner_ledger_acceptance_rechecks_eligibility_and_all_evidence() {
    let f = Fixture::new();
    let rec = record(&f).await;
    crate::google_personal::DASHBOARD_SESSION.scope(Some((f.uid.clone(), SESSION.into())), async {
        decide(&env(&f), &rec.id, true, "", &proof(&f, &rec)).await.unwrap();
    }).await;
    let saved = f.broker.get(&rec.id).await.unwrap().unwrap();
    let mut conn = conn(&f);
    let tx = conn.transaction().unwrap();
    assert!(owner_confirm::accepts(&tx, &saved));
    for sql in ["UPDATE owner_decisions SET user_id='other'", "UPDATE owner_decisions SET surface='telegram'",
        "UPDATE owner_decisions SET card_id='fake'", "UPDATE owner_decisions SET digest='changed'",
        "UPDATE owner_decisions SET approve=0", "UPDATE owner_decisions SET edit_note_digest='fake'",
        "UPDATE owner_decisions SET decided_at='2000-01-01T00:00:00Z'", "DELETE FROM owner_decisions"] {
        tx.execute_batch("SAVEPOINT evidence").unwrap();
        tx.execute(sql, []).unwrap();
        assert!(!owner_confirm::accepts(&tx, &saved), "{sql}");
        tx.execute_batch("ROLLBACK TO evidence; RELEASE evidence;").unwrap();
    }
    let mut changed = saved.clone();
    changed.summary = "different reviewed content".into();
    assert!(!owner_confirm::accepts(&tx, &changed));
    f.db.bind_agent(&f.uid, "alice", AccessLevel::Viewer).unwrap();
    assert!(!owner_confirm::accepts(&tx, &saved));
    f.db.bind_agent(&f.uid, "alice", AccessLevel::Operator).unwrap();
    assert!(owner_confirm::accepts(&tx, &saved));
    std::fs::write(f.home.path().join("config.toml"), "[approval.confirm_policy]\nmail_external='approver'\n").unwrap();
    assert!(!owner_confirm::accepts(&tx, &saved));
    tx.rollback().unwrap();
}

#[tokio::test]
async fn owner_proof_cannot_decide_an_admin_kind_or_another_card() {
    let f = Fixture::new();
    let rec = record(&f).await;
    let other = record(&f).await;
    crate::google_personal::DASHBOARD_SESSION.scope(Some((f.uid.clone(), SESSION.into())), async {
        let ctx = f.db.live_user_context(&f.uid).unwrap().unwrap();
        let denial = owner_confirm::eligible(f.home.path(), &rec).unwrap()
            .for_web_decision(&rec, &ctx, false, Some(&crate::approval::decision_digest_at(f.home.path(), &rec)), None).unwrap();
        assert!(decide(&env(&f), &rec.id, true, "", &Decider::Owner(denial)).await.is_err());
        let by = proof(&f, &rec);
        assert!(decide(&env(&f), &other.id, true, "", &by).await.is_err());
        let mut activation = rec.clone();
        activation.payload["kind"] = json!(crate::approval::WORKFLOW_ACTIVATION_KIND);
        activation.payload["action_grant"] = crate::approval::action_grant::ActionGrant::build(
            &activation.agent_id, "mail_send", &activation.payload).to_json();
        activation.binding.as_mut().unwrap().payload_hash = crate::approval::payload_hash(&activation.payload);
        assert!(owner_confirm::eligible(f.home.path(), &activation).is_none());
        conn(&f).execute("UPDATE approvals SET action_kind='db_source_grant' WHERE id=?1", [rec.id.as_str()]).unwrap();
        assert!(decide(&env(&f), &rec.id, true, "", &by).await.is_err());
    }).await;
    assert_eq!(count(&f, &rec.id), 0);
    assert_eq!(count(&f, &other.id), 0);
}
