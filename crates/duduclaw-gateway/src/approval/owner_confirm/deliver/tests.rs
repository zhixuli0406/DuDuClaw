use super::*;
use std::sync::Mutex;
use crate::approval::{DecisionContext, mail_requester::tests::Fixture};
use crate::decision_card::PushedMessage;

fn fixture() -> Fixture {
    let f = Fixture::new();
    std::fs::write(f.home.path().join("config.toml"),
        "[channels]\ntelegram_bot_token='fixture-token'\ngooglechat_project_number='123456789012'\ngooglechat_service_account_json_enc='fixture'\n").unwrap();
    f
}

fn prove(f: &Fixture, uid: &str, channel: &str, principal: &str, dm: &str, account: &str) {
    f.db.bind_channel_identity(uid, channel, principal, true).unwrap();
    rusqlite::Connection::open(f.home.path().join("users.db")).unwrap().execute(
        "UPDATE channel_identities SET proof_id='fixture-proof',proof_method='chat_handshake',proof_user_id=user_id,
        proof_account=?1,proof_dm=?2,proven_at=?3 WHERE user_id=?4 AND channel=?5 AND channel_user_id=?6",
        rusqlite::params![account,dm,Utc::now().timestamp(),uid,channel,principal]).unwrap();
}

async fn record(f: &Fixture, context: Option<DecisionContext>, group: bool) -> (ApprovalRecord, crate::turn_context::TurnGuard) {
    let (id, _) = f.request("mail_send").await;
    let mut rec = f.broker.get(&id).await.unwrap().unwrap();
    let binding = rec.binding.as_mut().unwrap();
    binding.run_id = uuid::Uuid::new_v4().to_string();
    if let Some(context) = context { binding.decision_context = context; }
    binding.conversation_audience = if group { ConversationAudience::MultiParty } else { ConversationAudience::Private };
    let context = binding.decision_context.clone();
    let target = TrustedReplyTarget::new(context.clone(), "fixture-token".into(), context.conversation_id.clone(), None)
        .unwrap().with_chat_type(Some(if group { "group" } else { "user" }));
    // LINE's private marker is "user"; Telegram's is "private".
    let target = if !group && context.channel == "telegram" { target.with_chat_type(Some("private")) } else { target };
    let turn = crate::approval::scope_trusted_reply(Ok(target), async {
        crate::turn_context::register(&rec.agent_id, &binding.run_id,
            &format!("{}:{}", context.channel, context.conversation_id)).unwrap()
    }).await;
    f.broker.store.conn.lock().await.execute("UPDATE approvals SET binding_json=?1 WHERE id=?2",
        rusqlite::params![serde_json::to_string(&rec.binding).unwrap(), rec.id.as_str()]).unwrap();
    (rec, turn)
}

#[derive(Default)]
struct Recording {
    sent: Mutex<Vec<(String, String, String)>>,
    replaced: Mutex<usize>,
    fail: bool,
    no_message: bool,
    revoke: Option<(std::path::PathBuf, String)>,
}

#[async_trait::async_trait]
impl OwnerSender for Recording {
    async fn supports_owner(&self, _: &Target) -> bool { true }
    async fn send_owner(&self, target: &Target, card: &card::ChatCard, _: &ApprovalRecord,
        check: &(dyn Fn() -> bool + Send + Sync)) -> Result<Option<PushedMessage>, ()> {
        if let Some((home, uid)) = &self.revoke {
            duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap()
                .clear_approval_proof(uid, &target.proof.channel, &target.proof.channel_user_id).unwrap();
        }
        if !check() { return Err(()); }
        self.sent.lock().unwrap().push((target.user_id.clone(), target.proof.proof_dm.clone(), card.body.clone()));
        if self.fail { return Err(()); }
        if self.no_message { return Ok(None); }
        Ok(Some(PushedMessage { edit_chat_id:target.proof.proof_dm.clone(), message_id:"42".into() }))
    }
    async fn replace_owner(&self, _: &Target, _: Option<&PushedMessage>) -> bool {
        *self.replaced.lock().unwrap() += 1; true
    }
}

#[tokio::test]
async fn owner_card_only_to_proven_dm() {
    let f = fixture();
    let other = f.db.create_user("other@example.com", "Requester", "test-password", duduclaw_auth::UserRole::Admin).unwrap();
    prove(&f, &other.id, "telegram", "456", "456", "telegram");
    f.db.bind_channel_identity(&f.uid, "telegram", "123", true).unwrap();
    let (rec, _turn) = record(&f, None, false).await;
    assert!(prepare(f.home.path(), &rec).unwrap().targets.is_empty(), "manual binding and equal display names are not proof");
    for dm in ["-100123", "456", "0"] {
        prove(&f, &f.uid, "telegram", "123", dm, "telegram");
        assert!(prepare(f.home.path(), &rec).unwrap().targets.is_empty());
    }
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    let sender = Recording::default();
    let result = run(f.home.path(), &f.broker.store, &rec, prepare(f.home.path(), &rec).unwrap(), &sender).await;
    assert_eq!(result.first, Some(("telegram".into(), "123".into())));
    assert!(result.failure.is_none());
    let sent = sender.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, f.uid);
    assert!(!sent[0].2.contains("memory_read"));
    assert!(!sent[0].2.contains("action_grant"));
    assert!(!sent[0].2.contains(&other.id));
    drop(sent);
    assert!(receipts::has_owner_for_approval(&f.broker.store, &rec.id).await.unwrap());
    assert!(!receipts::has_for_approval(&f.broker.store, &rec.id).await.unwrap());
}

#[tokio::test]
async fn same_ingress_dm_is_the_only_destination() {
    let f = fixture();
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    prove(&f, &f.uid, "googlechat", "users/123", "spaces/dm", "googlechat");
    let context = DecisionContext { channel:"telegram".into(), account_id:"telegram".into(),
        conversation_id:"123".into(), principal_id:"123".into() };
    let (rec, _turn) = record(&f, Some(context), false).await;
    let plan = prepare(f.home.path(), &rec).unwrap();
    assert_eq!(plan.targets.len(), 1);
    assert_eq!(plan.targets[0].proof.channel, "telegram");
    let sender = Recording { fail:true, ..Default::default() };
    assert_eq!(run(f.home.path(), &f.broker.store, &rec, plan, &sender).await.failure, Some("send_failed"));
    assert_eq!(sender.sent.lock().unwrap().len(), 1, "no alternate DM when the ingress is itself proven");
}

#[tokio::test]
async fn group_origin_gets_notice_only() {
    let f = fixture();
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    let context = DecisionContext { channel:"line".into(), account_id:"bot".into(),
        conversation_id:"group".into(), principal_id:"human".into() };
    let (rec, _turn) = record(&f, Some(context.clone()), true).await;
    assert!(super::super::eligible(f.home.path(), &rec).is_none(), "group never gains owner authority");
    let sent = std::sync::Arc::new(Mutex::new(Vec::new()));
    let result = crate::notify_push::TEST_EXACT_CONFIRMATIONS.scope(sent.clone(), try_push(f.home.path(), &rec)).await.unwrap();
    assert!(result.first.is_none(), "a notice is not a delivered decision card");
    assert_eq!(*sent.lock().unwrap(), vec![(context, GROUP_NOTICE.into())]);
    assert!(!receipts::has_owner_for_approval(&f.broker.store, &rec.id).await.unwrap());
}

#[tokio::test]
async fn revoked_proof_stale_content_or_ended_turn_never_sends() {
    let f = fixture();
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    let (rec, turn) = record(&f, None, false).await;
    let plan = prepare(f.home.path(), &rec).unwrap();
    let sender = Recording { revoke:Some((f.home.path().into(), f.uid.clone())), ..Default::default() };
    assert!(run(f.home.path(), &f.broker.store, &rec, plan, &sender).await.first.is_none());
    assert!(sender.sent.lock().unwrap().is_empty());
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    let plan = prepare(f.home.path(), &rec).unwrap();
    f.broker.store.conn.lock().await.execute("UPDATE approvals SET summary='changed' WHERE id=?1", [rec.id.as_str()]).unwrap();
    let sender = Recording::default();
    assert_eq!(run(f.home.path(), &f.broker.store, &rec, plan, &sender).await.failure, Some("authority_changed"));
    assert!(sender.sent.lock().unwrap().is_empty());
    drop(turn);
    assert_eq!(prepare(f.home.path(), &rec).err(), Some("origin_unavailable"));
}

#[tokio::test]
async fn failed_delivery_is_visible_and_receipt_failure_replaces_card() {
    let f = fixture();
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    let (rec, _turn) = record(&f, None, false).await;
    for missing in [false, true] {
        let sender = Recording { fail:!missing, no_message:missing, ..Default::default() };
        let result = run(f.home.path(), &f.broker.store, &rec, prepare(f.home.path(), &rec).unwrap(), &sender).await;
        assert!(result.first.is_none());
        assert!(!receipts::has_owner_for_approval(&f.broker.store, &rec.id).await.unwrap());
        record_outcome(f.home.path(), &rec, Some(&f.uid), result.failure.unwrap()).await;
        assert!(!f.db.query_audit_log(Some(&f.uid), Some("approval.owner_delivery"), 10).unwrap().is_empty());
    }
    let plan = prepare(f.home.path(), &rec).unwrap();
    f.broker.store.conn.lock().await.execute_batch("CREATE TRIGGER reject_owner_receipt BEFORE INSERT ON chat_admin_cards
        BEGIN SELECT RAISE(FAIL, 'fixture'); END;").unwrap();
    let sender = Recording::default();
    let result = run(f.home.path(), &f.broker.store, &rec, plan, &sender).await;
    assert_eq!(result.failure, Some("receipt_write_failed"));
    assert_eq!(*sender.replaced.lock().unwrap(), 1);
    assert!(!receipts::has_owner_for_approval(&f.broker.store, &rec.id).await.unwrap());
}

#[tokio::test]
async fn delivered_owner_card_never_uses_legacy_channel_decisions() {
    let f = fixture();
    prove(&f, &f.uid, "telegram", "123", "123", "telegram");
    let (rec, _turn) = record(&f, None, false).await;
    let sender = Recording::default();
    assert!(run(f.home.path(), &f.broker.store, &rec, prepare(f.home.path(), &rec).unwrap(), &sender).await.first.is_some());
    let context = &rec.binding.as_ref().unwrap().decision_context;
    for approve in [false, true] { assert!(f.broker.decide_bound(&rec.id, context, approve).await.is_err()); }
    for verb in ["確認", "取消"] {
        assert!(crate::decision_notify::route_bound_text(f.home.path(), context,
            &format!("{verb} {}", rec.id)).await.unwrap().is_err());
    }
    assert!(crate::decision_notify::route_bound_text(f.home.path(), context, "確認").await.is_none());
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
    let again = try_push(f.home.path(), &rec).await.unwrap();
    assert!(again.first.is_none(), "repeat push does not duplicate a card");
}

#[tokio::test]
async fn googlechat_requires_handshake_and_current_http_account() {
    let f = fixture();
    let (rec, _turn) = record(&f, None, false).await;
    f.db.bind_channel_identity(&f.uid, "googlechat", "users/123", true).unwrap();
    assert!(prepare(f.home.path(), &rec).unwrap().targets.is_empty());
    prove(&f, &f.uid, "googlechat", "users/123", "spaces/dm", "googlechat");
    let plan = prepare(f.home.path(), &rec).unwrap();
    assert_eq!(plan.targets.len(), 1);
    assert_eq!(plan.targets[0].proof.channel, "googlechat");
    let sender = Recording::default();
    let result = run(f.home.path(), &f.broker.store, &rec, plan, &sender).await;
    assert_eq!(result.first, Some(("googlechat".into(), "spaces/dm".into())));
    prove(&f, &f.uid, "googlechat", "users/123", "spaces/dm", "googlechat:missing-agent");
    assert_eq!(prepare(f.home.path(), &rec).err(), Some("account_unavailable"));
    prove(&f, &f.uid, "googlechat", "users/123", "spaces/dm", "googlechat");
    std::fs::write(f.home.path().join("config.toml"), "[channels]\ngooglechat_connection='pubsub'\n").unwrap();
    // The policy revision may also invalidate the card; neither case can send.
    assert!(prepare(f.home.path(), &rec).map_or(true, |plan| plan.targets.is_empty()));
}
