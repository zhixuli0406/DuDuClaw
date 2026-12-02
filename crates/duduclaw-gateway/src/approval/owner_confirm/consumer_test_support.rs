//! Owner consumer fixtures: real decisions, and deliberately forged T3 rows.
use std::path::Path;
use crate::approval::{ApprovalBroker, ApprovalId, decision_service::{self, Decider, DecisionEnv}};

pub(crate) async fn approve(home: &Path, broker: &ApprovalBroker, id: &ApprovalId, uid: &str) {
    let db = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
    let ctx = db.live_user_context(uid).unwrap().unwrap();
    let rec = broker.get(id).await.unwrap().unwrap();
    let env = DecisionEnv { home:home.into(), broker:broker.clone(), registry:None, users:Some(std::sync::Arc::new(db)) };
    crate::google_personal::DASHBOARD_SESSION.scope(Some((uid.into(),
        "00000000-0000-4000-8000-000000000005".into())), async {
        let proof = super::eligible(home, &rec).unwrap().for_web_decision(&rec, &ctx, true,
            Some(&crate::approval::decision_digest_at(home, &rec)), None).unwrap();
        decision_service::decide(&env, id, true, "", &Decider::Owner(proof)).await.unwrap();
    }).await;
}

/// Bypass ingress intentionally; even matching evidence cannot authorize T3.
pub(crate) fn install(conn: &rusqlite::Connection, id: &str, ledger: bool) {
    let uid = "3f2afc12-4f13-4a28-8b7f-df31eadbb013";
    let at = chrono::Utc::now().to_rfc3339();
    conn.execute("UPDATE approvals SET status='approved',decided_by=?2,decided_at=?3 WHERE id=?1",
        rusqlite::params![id, format!("owner:{uid}:web"), at]).unwrap();
    if ledger {
        let mut rec = super::super::store::record_in_connection(conn, &ApprovalId::from(id.to_owned()))
            .unwrap().unwrap();
        rec.status = crate::approval::ApprovalStatus::Pending;
        rec.decided_by = None;
        rec.decided_at = None;
        rec.answer = None;
        conn.execute("INSERT INTO owner_decisions
            (approval_id,user_id,surface,card_id,digest,approve,edit_note_digest,decided_at)
            VALUES (?1,?2,'web',NULL,?3,1,NULL,?4)",
            rusqlite::params![id, uid, crate::approval::decision_digest(&rec), at]).unwrap();
    }
}
