use super::*;
use chrono::{Duration, Utc};
use serde_json::json;
use crate::approval::{ApprovalBroker, ApprovalStatus, action_grant::{ActionGrant, verify_and_consume}};

pub(super) struct Fixture {
    pub(super) home: tempfile::TempDir,
    pub(super) agent: String,
    pub(super) owner: String,
    pub(super) source: crate::execution_source::ExecutionSource,
    pub(super) broker: ApprovalBroker,
    _turn: crate::turn_context::TurnGuard,
}

impl Fixture {
    pub(super) async fn new(cap: u32) -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        let agent = format!("standing-{}", uuid::Uuid::new_v4().simple());
        let dir = home.path().join("agents").join(&agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[agent]\nid='{agent}'\n")).unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@example.com", "Admin", "test-password", duduclaw_auth::UserRole::Admin).unwrap();
        let owner = db.create_user("owner@example.com", "Owner", "test-password", duduclaw_auth::UserRole::Employee).unwrap().id;
        db.bind_agent(&owner, &agent, duduclaw_auth::AccessLevel::Operator).unwrap();
        std::fs::write(home.path().join("config.toml"), format!(
            "[general]\ncompany_timezone='Asia/Taipei'\n[dashboard]\npublic_url='https://dashboard.example.test'\n[approval.standing_send]\nenabled=true\nenabled_ack={{by='{}',at='{}'}}\n",
            admin.id, Utc::now().to_rfc3339())).unwrap();
        let cron = crate::cron_store::CronStore::open(home.path()).unwrap();
        let mut row = crate::cron_store::CronTaskRow::new("daily-report".into(), "Daily".into(),
            agent.clone(), "0 9 * * *".into(), "report".into());
        row.on_behalf_of = Some(format!("user:{owner}"));
        row.created_by_user_id = Some(owner.clone());
        row.scoped_by_user_id = Some(owner.clone());
        cron.insert(&row).await.unwrap();
        let source = crate::execution_source::cron(&row).unwrap();
        let turn = crate::execution_source::scope(&agent, Some(source.clone()),
            duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("standing-session".into()), async {
                crate::turn_context::register(&agent, "standing-turn", "scheduled:daily-report").unwrap()
            })).await;
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let f = Self { home, agent, owner, source, broker, _turn:turn };
        let grant = f.grant(cap);
        let mut conn = f.broker.store.conn.lock().await;
        let tx = crate::approval::begin_live_write(&mut conn).unwrap();
        store::create(&tx, &grant).unwrap();
        crate::approval::commit_live_write(tx).unwrap();
        drop(conn);
        f
    }

    pub(super) fn grant(&self, cap: u32) -> Grant {
        Grant { grant_id:"grant-1".into(), owner_user_id:self.owner.clone(), agent_id:self.agent.clone(),
            tool:Tool::GmailSendDraft, sender_account:"owner@example.com".into(), source_kind:SourceKind::Cron,
            source_id:self.source.id.clone(), source_revision_hash:self.source.revision_hash.clone(),
            skill_name:None, skill_hash:None, recipients:Recipients { to:vec!["recipient@example.com".into()], cc:vec![], bcc:vec![] },
            subject_mode:SubjectMode::Exact, subject_value:"每日報告🙂".into(), attachments_allowed:false,
            daily_cap:cap, created_from_approval_id:"sample".into(), created_at:Utc::now()-Duration::minutes(1),
            expires_at:Utc::now()+Duration::days(1), state:State::Active, epoch:1, suspend_reason:None,
            revoked_at:None, revoked_by:None, revoke_reason:None,
            policy_revision:crate::approval::policy_revision(self.home.path(), &self.agent).unwrap() }
    }

    pub(super) fn payload(&self) -> serde_json::Value {
        json!({"name":"gmail_send_draft", "native_google_confirmation":true,
            "arguments":{"account":"Owner@Example.com", "to":"Recipient@Example.com", "cc":"", "bcc":"",
                "subject":"每日報告🙂", "attachments":[], "recipients":["mail:recipient@example.com"],
                "content_hash":"b".repeat(64), "draft_id":"draft-1"}})
    }

    pub(super) async fn card(&self, mut payload: serde_json::Value) -> crate::approval::ApprovalRecord {
        payload["action_grant"] = ActionGrant::build(&self.agent, payload["name"].as_str().unwrap(), &payload).to_json();
        let id = crate::egress_guard::mail_approval::create_owner_bound(self.home.path(), &self.agent,
            crate::egress_guard::mail_approval::OwnerRequest { turn_id:"standing-turn".into(), summary:"Scheduled mail".into(),
                payload, ttl_seconds:300, simulation:None }).await.unwrap().unwrap();
        self.broker.get(&id).await.unwrap().unwrap()
    }
}

#[tokio::test]
async fn daily_cap_exact() {
    let f = Fixture::new(2).await;
    for status in [ApprovalStatus::Approved, ApprovalStatus::Approved, ApprovalStatus::Pending] {
        let rec = f.card(f.payload()).await;
        assert_eq!(rec.status, status);
        let conn = f.broker.store.conn.lock().await;
        let entry = store::use_for_approval(&conn, rec.id.as_str()).unwrap().unwrap();
        assert_eq!(entry.outcome, if status == ApprovalStatus::Approved { Outcome::Authorized } else { Outcome::Refused });
        if status == ApprovalStatus::Pending { assert!(rec.summary.contains("這次內容和授權的格式不同")); }
    }
}

#[tokio::test]
async fn revoked_between_create_and_send_refused() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    assert_eq!(rec.status, ApprovalStatus::Approved);
    {
        let mut conn = f.broker.store.conn.lock().await;
        let tx = crate::approval::begin_live_write(&mut conn).unwrap();
        store::revoke(&tx, "grant-1", 1, &f.owner, "cancel", Utc::now()).unwrap();
        crate::approval::commit_live_write(tx).unwrap();
    }
    let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
    assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_err());
}

#[tokio::test]
async fn consumption_is_single_use_and_payload_bound() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let mut changed = rec.payload.clone();
    changed["arguments"]["content_hash"] = json!("changed MIME");
    assert!(verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &changed)).await.is_err());
    let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
    assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_ok());
    assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_err());
}

#[tokio::test]
async fn company_timezone_day_bucket() {
    let f = Fixture::new(2).await;
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-02T16:00:00Z").unwrap().with_timezone(&Utc);
    assert_eq!(matcher::day_bucket(f.home.path(), at).unwrap().to_string(), "2026-12-03");
    std::fs::write(f.home.path().join("config.toml"), "[general]\ncompany_timezone='invalid'\n").unwrap();
    assert!(matcher::day_bucket(f.home.path(), at).is_err());
}

#[tokio::test]
async fn notify_every_send() {
    let f = Fixture::new(2).await;
    for message in ["message-1", "message-2"] {
        let rec = f.card(f.payload()).await;
        let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
        verify_and_consume(&f.broker, &rec.id, &grant).await.unwrap();
        matcher::sent(&f.broker, &rec.id, message).await.unwrap();
        matcher::sent(&f.broker, &rec.id, message).await.unwrap();
    }
    let notices = crate::notify_push::person_notice_test::take(f.home.path());
    assert_eq!(notices.len(), 2);
    for (owner, text) in notices {
        assert_eq!(owner, f.owner);
        for field in [f.agent.as_str(), "recipient@example.com", "每日報告🙂", "https://dashboard.example.test/my-connections"] { assert!(text.contains(field)); }
    }
}

async fn field_mismatch(change: impl FnOnce(&mut Grant, &mut crate::approval::ApprovalRecord, &mut crate::execution_source::ExecutionSource)) {
    let f = Fixture::new(2).await;
    let mut rec = f.card(f.payload()).await;
    let mut grant = f.grant(2);
    let mut source = f.source.clone();
    assert!(matcher::match_fields(&grant, &rec, &source, Utc::now(), 20).is_ok());
    change(&mut grant, &mut rec, &mut source);
    assert!(matcher::match_fields(&grant, &rec, &source, Utc::now(), 20).is_err());
}

macro_rules! mismatch {
    ($name:ident, $change:expr) => {
        #[tokio::test]
        async fn $name() { field_mismatch($change).await; }
    };
}
mismatch!(owner_mismatch, |g, _, _| g.owner_user_id = "other".into());
mismatch!(agent_mismatch, |g, _, _| g.agent_id = "other".into());
mismatch!(tool_mismatch, |g, _, _| g.tool = Tool::MailSend);
mismatch!(sender_mismatch, |g, _, _| g.sender_account = "other@example.com".into());
mismatch!(source_kind_mismatch, |g, _, _| g.source_kind = SourceKind::AssignSchedule);
mismatch!(source_id_mismatch, |g, _, _| g.source_id.push_str("-other"));
mismatch!(source_revision_mismatch, |g, _, _| g.source_revision_hash = "c".repeat(64));
mismatch!(skill_name_mismatch, |g, _, s| {
    g.skill_name = Some("report".into()); g.skill_hash = Some("c".repeat(64));
    s.skill = Some(("other".into(), "c".repeat(64)));
});
mismatch!(skill_hash_mismatch, |g, _, s| {
    g.skill_name = Some("report".into()); g.skill_hash = Some("c".repeat(64));
    s.skill = Some(("report".into(), "d".repeat(64)));
});
mismatch!(missing_skill_mismatch, |g, _, _| {
    g.skill_name = Some("report".into()); g.skill_hash = Some("c".repeat(64));
});
mismatch!(to_mismatch, |_, r, _| r.payload["arguments"]["to"] = json!("recipient@example.com.evil.test"));
mismatch!(cc_mismatch, |_, r, _| r.payload["arguments"]["cc"] = json!("other@example.com"));
mismatch!(bcc_mismatch, |_, r, _| r.payload["arguments"]["bcc"] = json!("other@example.com"));
mismatch!(recipient_role_mismatch, |_, r, _| {
    r.payload["arguments"]["to"] = json!(""); r.payload["arguments"]["bcc"] = json!("recipient@example.com");
});
mismatch!(recipient_wildcard_refused, |g, r, _| {
    g.recipients.to = vec!["*@example.com".into()]; r.payload["arguments"]["to"] = json!("*@example.com");
});
mismatch!(hidden_provider_recipient_refused, |_, r, _| r.payload["arguments"]["recipients"] = json!(["mail:recipient@example.com", "mail:hidden@example.com"]));
mismatch!(subject_exact_mismatch, |_, r, _| r.payload["arguments"]["subject"] = json!("每日報告🙂 changed"));
mismatch!(subject_prefix_mismatch, |g, r, _| {
    g.subject_mode = SubjectMode::Prefix; r.payload["arguments"]["subject"] = json!("prefix 每日報告🙂");
});
mismatch!(subject_prefix_limit, |g, r, _| {
    g.subject_mode = SubjectMode::Prefix; r.payload["arguments"]["subject"] = json!(format!("{}{}", g.subject_value, "🙂".repeat(201)));
});
mismatch!(attachments_refused, |_, r, _| r.payload["arguments"]["attachments"] = json!([{"filename":"report.csv"}]));
mismatch!(attachments_missing_refused, |_, r, _| { r.payload["arguments"].as_object_mut().unwrap().remove("attachments"); });
mismatch!(grant_attachments_refused, |g, _, _| g.attachments_allowed = true);
mismatch!(expired_mismatch, |g, _, _| g.expires_at = Utc::now());
mismatch!(not_yet_valid_mismatch, |g, _, _| g.created_at = Utc::now()+Duration::days(1));
mismatch!(suspended_mismatch, |g, _, _| g.state = State::Suspended);
mismatch!(policy_revision_mismatch, |g, _, _| g.policy_revision = "other".into());
mismatch!(configured_daily_cap_mismatch, |g, _, _| g.daily_cap = 21);
mismatch!(missing_provider_snapshot_refused, |_, r, _| r.payload["native_google_confirmation"] = json!(false));
mismatch!(unattested_mail_sender_refused, |g, r, _| { g.tool = Tool::MailSend; r.payload["name"] = json!("mail_send"); });

#[tokio::test]
async fn normalized_recipients_and_unicode_subject_prefix() {
    let f = Fixture::new(2).await;
    let mut rec = f.card(f.payload()).await;
    let mut grant = f.grant(2);
    grant.subject_mode = SubjectMode::Prefix;
    rec.payload["arguments"]["subject"] = json!(format!("{}{}", grant.subject_value, "🙂".repeat(195)));
    rec.payload["arguments"]["to"] = json!([" RECIPIENT@example.com ", "recipient@example.com"]);
    assert_eq!(rec.payload["arguments"]["subject"].as_str().unwrap().chars().count(), 200);
    assert!(matcher::match_fields(&grant, &rec, &f.source, Utc::now(), 20).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_daily_cap_is_atomic() {
    let f = std::sync::Arc::new(Fixture::new(1).await);
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let f = f.clone();
        let barrier = barrier.clone();
        tasks.push(tokio::spawn(async move { barrier.wait().await; f.card(f.payload()).await.status }));
    }
    let mut approved = 0;
    for task in tasks { approved += usize::from(task.await.unwrap() == ApprovalStatus::Approved); }
    assert_eq!(approved, 1);
    let conn = f.broker.store.conn.lock().await;
    let count: u32 = conn.query_row("SELECT count(*) FROM standing_send_uses WHERE outcome='authorized'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn disabled_or_missing_ack_falls_back_and_cannot_consume() {
    for replacement in ["", "[approval.standing_send]\nenabled=true\n",
        "[approval.standing_send]\nenabled=false\n",
        "[approval.standing_send]\nenabled=true\nenabled_ack={by='missing',at='2026-01-01T00:00:00Z'}\n"] {
        let f = Fixture::new(2).await;
        let approved = f.card(f.payload()).await;
        std::fs::write(f.home.path().join("config.toml"), replacement).unwrap();
        let conn = f.broker.store.conn.lock().await;
        assert!(!accepts(&conn, &approved));
        drop(conn);
        let rec = f.card(f.payload()).await;
        assert_eq!(rec.status, ApprovalStatus::Pending);
        assert_eq!(store::use_for_approval(&*f.broker.store.conn.lock().await, rec.id.as_str()).unwrap().unwrap().outcome, Outcome::Refused);
    }
}

#[tokio::test]
async fn malformed_marker_and_payload_drift_refused() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let conn = f.broker.store.conn.lock().await;
    assert!(accepts(&conn, &rec));
    for marker in ["standing", "standing:grant-1", "standing:grant-1:01", "standing:grant-1:1:extra", "standing:other:1"] {
        let mut changed = rec.clone(); changed.decided_by = Some(marker.into());
        assert!(!accepts(&conn, &changed), "{marker}");
    }
    let mut changed = rec.clone();
    changed.payload["arguments"]["content_hash"] = json!("c".repeat(64));
    assert!(!accepts(&conn, &changed));
}

#[tokio::test]
async fn revoked_after_consume_before_provider_send_refused() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    matcher::recheck_consumed(&f.broker, &rec.id).await.unwrap();
    {
        let mut conn = f.broker.store.conn.lock().await;
        let tx = crate::approval::begin_live_write(&mut conn).unwrap();
        store::revoke(&tx, "grant-1", 1, &f.owner, "cancel", Utc::now()).unwrap();
        crate::approval::commit_live_write(tx).unwrap();
    }
    assert!(matcher::recheck_consumed(&f.broker, &rec.id).await.is_err());
    // A provider receipt may arrive after revocation; retain it and notify.
    matcher::sent(&f.broker, &rec.id, "sent-before-revoke").await.unwrap();
    assert_eq!(crate::notify_push::person_notice_test::take(f.home.path()).len(), 1);
}

#[tokio::test]
async fn owner_must_remain_active_and_operator() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let db = duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap();
    db.bind_agent(&f.owner, &f.agent, duduclaw_auth::AccessLevel::Viewer).unwrap();
    assert!(!accepts(&*f.broker.store.conn.lock().await, &rec));
    db.bind_agent(&f.owner, &f.agent, duduclaw_auth::AccessLevel::Operator).unwrap();
    // Restoring access never revives the durably suspended authorization.
    assert!(!accepts(&*f.broker.store.conn.lock().await, &rec));
    assert_eq!(store::get(&*f.broker.store.conn.lock().await, "grant-1").unwrap().unwrap().state, State::Suspended);
    assert_eq!(f.card(f.payload()).await.status, ApprovalStatus::Pending);
    // Check inactivity independently of the suspension caused by access loss.
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let db = duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap();
    db.set_user_status(&f.owner, duduclaw_auth::UserStatus::Suspended).unwrap();
    assert!(!accepts(&*f.broker.store.conn.lock().await, &rec));
}

#[tokio::test]
async fn expired_between_create_and_send_refused() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    {
        let mut conn = f.broker.store.conn.lock().await;
        let tx = crate::approval::begin_live_write(&mut conn).unwrap();
        store::expire(&tx, "grant-1", 1, Utc::now()+Duration::days(2)).unwrap();
        crate::approval::commit_live_write(tx).unwrap();
    }
    assert!(verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.is_err());
}

#[tokio::test]
async fn failed_use_write_rolls_back_card_and_decision() {
    let f = Fixture::new(2).await;
    f.broker.store.conn.lock().await.execute_batch("CREATE TRIGGER refuse_use BEFORE INSERT ON standing_send_uses
        BEGIN SELECT RAISE(ABORT, 'test ledger failure'); END;").unwrap();
    let mut payload = f.payload();
    payload["action_grant"] = ActionGrant::build(&f.agent, "gmail_send_draft", &payload).to_json();
    let result = crate::egress_guard::mail_approval::create_owner_bound(f.home.path(), &f.agent,
        crate::egress_guard::mail_approval::OwnerRequest { turn_id:"standing-turn".into(), summary:"Mail".into(),
            payload, ttl_seconds:300, simulation:None }).await;
    assert!(result.is_err());
    let conn = f.broker.store.conn.lock().await;
    let count: u32 = conn.query_row("SELECT count(*) FROM approvals", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn no_source_or_use_receipt_never_authorizes() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let mut other = rec.clone();
    other.id = crate::approval::ApprovalId::new();
    assert!(!accepts(&*f.broker.store.conn.lock().await, &other));
    drop(f._turn);
    assert!(!accepts(&*f.broker.store.conn.lock().await, &rec));
}
