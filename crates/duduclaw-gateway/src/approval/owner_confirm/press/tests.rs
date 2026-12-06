use super::*;
use crate::approval::{mail_requester::tests::Fixture, action_grant::{ActionGrant, verify_and_consume}};
use crate::approval::chat_admin::press::tests::{reply_context, PRIVATE};
use rusqlite::params;

pub(crate) struct PressFixture {
    pub(crate) f: Fixture,
    pub(crate) ctx: ReplyContext,
    pub(crate) context: DecisionContext,
    pub(crate) origin: PressOrigin,
    pub(crate) row: ApprovalRecord,
    pub(crate) receipt: receipts::Receipt,
    pub(crate) grant: ActionGrant,
}

impl PressFixture {
    pub(crate) async fn new(channel: &str) -> Self {
        let f = Fixture::new();
        std::fs::write(f.home.path().join("config.toml"),
            "[channels]\ntelegram_bot_token='fixture-token'\ngooglechat_project_number='123456789012'\ngooglechat_service_account_json_enc='fixture'\n").unwrap();
        let (principal, dm, message) = match channel {
            "telegram" => ("123", "123", "42"),
            "googlechat" => ("users/123", "spaces/dm", "spaces/dm/messages/42"),
            _ => unreachable!(),
        };
        f.db.bind_channel_identity(&f.uid, channel, principal, true).unwrap();
        rusqlite::Connection::open(f.home.path().join("users.db")).unwrap().execute(
            "UPDATE channel_identities SET proof_id='fixture-proof',proof_method='chat_handshake',proof_user_id=user_id,
            proof_account=?1,proof_dm=?2,proven_at=?3 WHERE user_id=?4 AND channel=?1",
            params![channel,dm,Utc::now().timestamp(),f.uid]).unwrap();
        let (id, grant) = f.request("mail_send").await;
        let row = f.broker.get(&id).await.unwrap().unwrap();
        let receipt = receipts::Receipt {
            proof_id: Some("fixture-proof".into()),
            card_id:uuid::Uuid::new_v4().to_string(), approval_id:id.to_string(), purpose:"rm028".into(),
            user_id:f.uid.clone(), channel:channel.into(), account:channel.into(), principal:principal.into(),
            dm:dm.into(), message_id:Some(message.into()), digest:crate::approval::decision_digest_at(f.home.path(), &row),
            tier:"owner".into(), valid_until:row.deadline_rfc3339().unwrap(), status:"live".into(), sent_at:Utc::now().to_rfc3339(),
        };
        receipts::insert(&f.broker.store, &receipt).await.unwrap();
        let env = DecisionEnv { home:f.home.path().into(), registry:None, broker:f.broker.clone(),
            users:Some(Arc::new(duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap())) };
        let ctx = reply_context(&env);
        let context = DecisionContext { channel:channel.into(), account_id:"verified-transport-account".into(),
            conversation_id:dm.into(), principal_id:principal.into() };
        let origin = PressOrigin { private:true, account:channel.into(), dm:dm.into(), message_id:Some(message.into()) };
        Self { f, ctx, context, origin, row, receipt, grant }
    }
    fn wire(&self, act: &str) -> String { format!("duduclaw:decide:own:{act}:{}", self.row.id) }
    pub(crate) async fn press(&self, act: &str) -> PressOutcome {
        crate::decision_notify::route_verified_bound_press(&self.ctx, &self.context, &self.wire(act), PRIVATE, &self.origin)
            .await.expect("owner namespace must be intercepted")
    }
    pub(crate) async fn pending(&self) {
        assert_eq!(self.f.broker.get(&self.row.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
        let conn = self.f.broker.store.conn.lock().await;
        assert_eq!(conn.query_row("SELECT count(*) FROM owner_decisions WHERE approval_id=?1",
            [self.row.id.as_str()], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
    async fn refused(&self, act: &str) {
        let outcome = self.press(act).await;
        assert!(outcome.refused_reason.is_some());
        assert_eq!(outcome.reply, crate::channel_decision_route::DECISION_REFUSED);
        assert!(outcome.card_text.is_none());
        self.pending().await;
    }
}

#[test]
fn owner_wire_requires_exact_action_and_full_uuid() {
    let id = uuid::Uuid::new_v4();
    for (act, expected) in [("ok", Act::Approve), ("edit", Act::Edit), ("no", Act::Deny)] {
        let wire = format!("duduclaw:decide:own:{act}:{id}");
        assert_eq!(parse(&wire), Some(Action { act:expected, id:id.to_string() }));
        assert!(wire.len() <= crate::decision_action::MAX_ACTION_ID_BYTES);
    }
    for wire in [format!("duduclaw:decide:own:ok:{}", id.simple()),
        format!("duduclaw:decide:own:ok:{id}:extra"), format!("duduclaw:decide:own:ok:{id} "),
        format!("duduclaw:decide:own:OK:{id}"), format!("duduclaw:decide:own:retry:{id}"),
        format!("duduclaw:decide:apv:ok:{id}"), format!("prefix:duduclaw:decide:own:ok:{id}"),
        "duduclaw:decide:own:ok:中文".into(), "duduclaw:decide:own:ok:12345678".into()] {
        assert!(parse(&wire).is_none(), "{wire}");
    }
    assert!(!is_owner("duduclaw:decide:owner:ok:any"));
    assert!(!is_owner("x:duduclaw:decide:own:ok:any"));
}

#[tokio::test]
async fn press_on_unreceipted_message_refused() {
    for channel in ["telegram", "googlechat"] {
        let mut f = PressFixture::new(channel).await;
        f.origin.message_id = Some("forwarded-copy".into());
        f.refused("ok").await;
        f.origin.message_id = None;
        f.refused("no").await;
    }
}

#[tokio::test]
async fn press_by_other_principal_refused() {
    let mut f = PressFixture::new("telegram").await;
    for principal in ["456", "", "1087968824", "136817688", "777000"] {
        f.context.principal_id = principal.into();
        f.refused("ok").await;
    }
}

#[tokio::test]
async fn group_press_refused() {
    for channel in ["telegram", "googlechat"] {
        let mut f = PressFixture::new(channel).await;
        f.origin.private = false;
        f.refused("ok").await;
    }
}

#[tokio::test]
async fn other_bot_dm_and_receipt_owner_refused() {
    let mut f = PressFixture::new("telegram").await;
    f.origin.account = "telegram:other".into();
    f.refused("ok").await;
    f.origin.account = f.receipt.account.clone();
    f.origin.dm = "456".into();
    f.refused("ok").await;
    f.origin.dm = f.receipt.dm.clone();
    f.f.broker.store.conn.lock().await.execute("UPDATE chat_admin_cards SET user_id=?1 WHERE card_id=?2",
        params![uuid::Uuid::new_v4().to_string(), f.receipt.card_id]).unwrap();
    f.refused("ok").await;
}

#[tokio::test]
async fn expired_retired_revoked_and_tightened_refused() {
    for mutation in ["expired", "retired", "revoked", "access", "policy"] {
        let f = PressFixture::new("telegram").await;
        match mutation {
            "expired" => { f.f.broker.store.conn.lock().await.execute(
                "UPDATE chat_admin_cards SET valid_until='2000-01-01T00:00:00Z' WHERE card_id=?1", [&f.receipt.card_id]).unwrap(); }
            "retired" => { receipts::retire_owner(&f.f.broker.store, &f.receipt.card_id).await.unwrap(); }
            "revoked" => { f.f.db.clear_approval_proof(&f.f.uid, "telegram", "123").unwrap(); }
            "access" => { f.f.db.bind_agent(&f.f.uid, "alice", duduclaw_auth::AccessLevel::Viewer).unwrap(); }
            "policy" => { std::fs::write(f.f.home.path().join("config.toml"), "[approval]\nforbid_self_approval=true\n").unwrap(); }
            _ => unreachable!(),
        }
        f.refused("no").await;
    }
}

#[tokio::test]
async fn digest_drift_resends() {
    for sent in [true, false] {
        let f = PressFixture::new("telegram").await;
        f.f.broker.store.conn.lock().await.execute("UPDATE approvals SET summary='changed' WHERE id=?1", [f.row.id.as_str()]).unwrap();
        let called = std::sync::atomic::AtomicBool::new(false);
        let result = handle_with_resend(&f.ctx, &f.context, &f.wire("ok"), &f.origin, PRIVATE,
            |_, broker, row, receipt| {
                let (called, f) = (&called, &f);
                async move {
                    called.store(true, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(row.id, f.row.id);
                    assert_eq!(receipt.card_id, f.receipt.card_id);
                    let conn = broker.store.conn.lock().await;
                    assert_eq!(receipts::owner_in_connection(&conn, &receipt.card_id).unwrap().status, "retired");
                    sent
                }
            }).await;
        assert!(called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(result.refused_reason, Some("digest_mismatch"));
        assert!(result.card_text.is_some());
        f.pending().await;
        f.refused("ok").await;
    }
}

#[tokio::test]
async fn strict_text_never_decides_rm028() {
    let mut f = PressFixture::new("telegram").await;
    for verb in ["確認", "取消", "approve", "deny"] {
        let reply = crate::decision_notify::route_bound_text(f.f.home.path(), &f.context,
            &format!("{verb} {}", f.row.id)).await.unwrap().unwrap_err();
        assert!(reply.contains("按鈕"));
        f.pending().await;
    }
    f.context.principal_id = "456".into();
    let foreign = crate::decision_notify::route_bound_text(f.f.home.path(), &f.context,
        &format!("確認 {}", f.row.id)).await.unwrap().unwrap_err();
    let unknown = crate::decision_notify::route_bound_text(f.f.home.path(), &f.context,
        &format!("確認 {}", uuid::Uuid::new_v4())).await.unwrap().unwrap_err();
    assert_eq!(foreign, unknown);
}

#[tokio::test]
async fn owner_press_decides_once_and_consumes_once_on_both_channels() {
    for channel in ["telegram", "googlechat"] {
        let f = PressFixture::new(channel).await;
        let result = f.press("ok").await;
        assert_eq!(result.refused_reason, None, "{}", result.reply);
        let row = f.f.broker.get(&f.row.id).await.unwrap().unwrap();
        assert_eq!(row.decided_by, Some(format!("owner:{}:{channel}", f.f.uid)));
        let conn = f.f.broker.store.conn.lock().await;
        assert_eq!(receipts::owner_in_connection(&conn, &f.receipt.card_id).unwrap().status, "consumed");
        assert!(super::super::accepts(&conn, &row));
        drop(conn);
        assert_eq!(f.press("ok").await.reply, crate::channel_decision_route::DECISION_REFUSED);
        assert_eq!(f.press("no").await.reply, crate::channel_decision_route::DECISION_REFUSED);
        verify_and_consume(&f.f.broker, &f.row.id, &f.grant).await.unwrap();
        assert!(verify_and_consume(&f.f.broker, &f.row.id, &f.grant).await.is_err());
    }
}

#[tokio::test]
async fn cancel_consumes_receipt_but_never_authorizes_execution() {
    let f = PressFixture::new("telegram").await;
    assert!(f.press("no").await.refused_reason.is_none());
    assert_eq!(f.f.broker.get(&f.row.id).await.unwrap().unwrap().status, ApprovalStatus::Denied);
    assert!(verify_and_consume(&f.f.broker, &f.row.id, &f.grant).await.is_err());
    assert_eq!(f.press("ok").await.reply, crate::channel_decision_route::DECISION_REFUSED);
}

#[tokio::test]
async fn edit_retires_buttons_and_does_not_decide() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
    let f = PressFixture::new("googlechat").await;
    let result = f.press("edit").await;
    assert!(result.refused_reason.is_none());
    assert!(result.card_text.unwrap().contains("10 分鐘"));
    f.pending().await;
    let conn = f.f.broker.connection_for_tests().lock().await;
    assert_eq!(receipts::owner_in_connection(&*conn, &f.receipt.card_id).unwrap().status, "retired");
    drop(conn);
    f.refused("ok").await;
    f.refused("edit").await;
    }).await.expect("edit and refused presses must finish without holding the store lock");
}

#[tokio::test]
async fn receipt_rechecked_inside_decision_transaction() {
    let f = PressFixture::new("telegram").await;
    let proof = super::super::eligible(f.f.home.path(), &f.row).unwrap()
        .for_channel_decision(&f.row, &f.receipt, true).unwrap();
    receipts::retire_owner(&f.f.broker.store, &f.receipt.card_id).await.unwrap();
    let mut conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(f.f.home.path())).unwrap();
    let tx = conn.transaction().unwrap();
    assert!(super::super::ledger::validate_in_transaction(f.f.home.path(), &tx, &f.row, &proof, true).is_err());
    drop(tx);
    f.pending().await;
}

#[tokio::test]
async fn alternate_namespace_cannot_bypass_owner_receipt() {
    let f = PressFixture::new("telegram").await;
    let data = format!("duduclaw:decide:apv:ok:{}", f.row.id);
    let result = crate::decision_notify::route_verified_bound_press(&f.ctx, &f.context, &data, PRIVATE, &f.origin).await.unwrap();
    assert_eq!(result.reply, crate::channel_decision_route::DECISION_REFUSED);
    f.pending().await;
}

#[tokio::test]
async fn unknown_and_other_owner_cards_have_identical_refusals() {
    let mut f = PressFixture::new("telegram").await;
    let unknown = format!("duduclaw:decide:own:ok:{}", uuid::Uuid::new_v4());
    let missing = crate::decision_notify::route_verified_bound_press(&f.ctx, &f.context, &unknown, PRIVATE, &f.origin).await.unwrap();
    f.context.principal_id = "456".into();
    assert_eq!(f.press("ok").await.reply, missing.reply);
    f.pending().await;
}

#[tokio::test]
async fn concurrent_presses_decide_only_once() {
    let f = PressFixture::new("telegram").await;
    let (a, b) = tokio::join!(f.press("ok"), f.press("no"));
    assert_ne!(a.refused_reason.is_none(), b.refused_reason.is_none());
    let conn = f.f.broker.store.conn.lock().await;
    assert_eq!(conn.query_row("SELECT count(*) FROM owner_decisions WHERE approval_id=?1",
        [f.row.id.as_str()], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[tokio::test]
async fn failed_receipt_consumption_rolls_back_decision_and_ledger() {
    let f = PressFixture::new("telegram").await;
    f.f.broker.store.conn.lock().await.execute_batch("CREATE TRIGGER reject_consume BEFORE UPDATE ON chat_admin_cards
        WHEN NEW.status='consumed' BEGIN SELECT RAISE(FAIL, 'fixture'); END;").unwrap();
    f.refused("ok").await;
    let conn = f.f.broker.store.conn.lock().await;
    assert_eq!(receipts::owner_in_connection(&conn, &f.receipt.card_id).unwrap().status, "live");
}

#[tokio::test]
async fn revoked_channel_proof_prevents_consumption() {
    let f = PressFixture::new("telegram").await;
    assert!(f.press("ok").await.refused_reason.is_none());
    f.f.db.clear_approval_proof(&f.f.uid, "telegram", "123").unwrap();
    assert!(verify_and_consume(&f.f.broker, &f.row.id, &f.grant).await.is_err());
}

#[tokio::test]
async fn owner_eligibility_rechecked_after_decision_lock_wait() {
    let f = PressFixture::new("telegram").await;
    let env = DecisionEnv { home:f.f.home.path().into(), registry:None, broker:f.f.broker.clone(),
        users:Some(Arc::new(duduclaw_auth::UserDb::new(&f.f.home.path().join("users.db")).unwrap())) };
    let proof = super::super::eligible(f.f.home.path(), &f.row).unwrap()
        .for_channel_decision(&f.row, &f.receipt, true).unwrap();
    let by = Decider::Owner(proof);
    let lock = decision_service::decision_lock(f.row.id.as_str());
    let guard = lock.lock().await;
    let decision = decision_service::decide(&env, &f.row.id, true, "", &by);
    tokio::pin!(decision);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), decision.as_mut()).await.is_err());
    f.f.db.clear_approval_proof(&f.f.uid, "telegram", "123").unwrap();
    drop(guard);
    assert!(decision.await.is_err());
    f.pending().await;
}

#[tokio::test]
async fn revoked_proof_cannot_revive_old_cards_but_new_proof_cards_work() {
    use duduclaw_auth::chat_link;
    for channel in ["telegram", "googlechat"] {
        for action in ["member", "admin", "policy"] {
            let mut f = PressFixture::new(channel).await;
            let admin = f.f.db.create_user("admin@example.com", "Admin", "test-password", duduclaw_auth::UserRole::Admin).unwrap();
            chat_link::set_member_policy(&f.f.db, &admin.id, admin.credential_epoch, 0, true, true).unwrap();
            if action == "member" {
                assert!(f.f.db.clear_approval_proof(&f.f.uid, channel, &f.receipt.principal).unwrap());
            } else if action == "admin" {
                assert!(f.f.db.unbind_channel_identity_authorized(&f.f.uid, channel, &f.receipt.principal, &admin.id).unwrap());
            } else {
                let update = chat_link::set_member_policy(&f.f.db, &admin.id, admin.credential_epoch, 1, false, false).unwrap();
                assert_eq!(update.revoked_members, 1);
                assert_eq!(update.revoked_user_ids, vec![f.f.uid.clone()]);
            }
            assert!(!super::super::deliver::receipt_identity(f.f.home.path(), &f.row, &f.receipt));
            for act in ["ok", "no", "edit"] { f.refused(act).await; }
            let home = f.f.home.path().to_path_buf();
            let user = f.f.uid.clone();
            tokio::task::spawn_blocking(move || receipts::retire_revoked_proofs(&home, &user)).await.unwrap().unwrap();
            assert_eq!(receipts::owner_in_connection(&*f.f.broker.store.conn.lock().await, &f.receipt.card_id).unwrap().status, "retired");
            if action == "policy" {
                chat_link::set_member_policy(&f.f.db, &admin.id, admin.credential_epoch, 2, true, true).unwrap();
            }
            let handshake = chat_link::start(&f.f.db, &f.f.uid, channel, "new-session").unwrap();
            assert_eq!(chat_link::match_code(&f.f.db, channel, &chat_link::parse_code(&handshake.code).unwrap(),
                &f.receipt.principal, &f.receipt.account, &f.receipt.dm, "Member", true).unwrap(), chat_link::MatchOutcome::Matched);
            let fresh = chat_link::confirm(&f.f.db, &f.f.uid, &handshake.handshake_id, "new-session").unwrap();
            assert_ne!(fresh.proof_id, f.receipt.proof_id);
            for act in ["ok", "no", "edit"] { f.refused(act).await; }
            // Even if retirement was interrupted, a live old receipt cannot match.
            f.f.broker.store.conn.lock().await.execute("UPDATE chat_admin_cards SET status='live' WHERE card_id=?1",
                [&f.receipt.card_id]).unwrap();
            f.refused("ok").await;
            assert!(!super::super::deliver::receipt_identity(f.f.home.path(), &f.row, &f.receipt));
            receipts::retire_owner(&f.f.broker.store, &f.receipt.card_id).await.unwrap();
            f.receipt.card_id = uuid::Uuid::new_v4().to_string();
            f.receipt.proof_id = fresh.proof_id;
            let message = if channel == "telegram" { "43" } else { "spaces/dm/messages/43" };
            f.receipt.message_id = Some(message.into());
            f.origin.message_id = Some(message.into());
            receipts::insert(&f.f.broker.store, &f.receipt).await.unwrap();
            assert!(f.press("ok").await.refused_reason.is_none());
        }
    }
}

#[tokio::test]
async fn legacy_owner_receipt_without_proof_id_is_refused() {
    let f = PressFixture::new("telegram").await;
    f.f.broker.store.conn.lock().await.execute("UPDATE chat_admin_cards SET proof_id=NULL WHERE card_id=?1",
        [&f.receipt.card_id]).unwrap();
    for act in ["ok", "no", "edit"] { f.refused(act).await; }
}
