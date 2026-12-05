use super::*;
use chrono::{Duration, Utc};
use serde_json::json;
use crate::approval::{ApprovalBroker, ApprovalStatus, action_grant::{ActionGrant, verify_and_consume}};

pub(crate) fn mail_binding() -> mime::MailBinding {
    mime::MailBinding { from:"owner@example.com".into(), reply_to:None, sender:None,
        in_reply_to:vec![], references:vec![], thread_id:None, shape:"new".into() }
}

pub(super) struct Fixture {
    pub(super) home: crate::fs_safe::GatewayTestHome,
    pub(super) agent: String,
    pub(super) owner: String,
    pub(super) source: crate::execution_source::ExecutionSource,
    pub(super) broker: ApprovalBroker,
    _turn: crate::turn_context::TurnGuard,
}

impl Fixture {
    pub(super) async fn new(cap: u32) -> Self {
        let home = crate::fs_safe::gateway_private_test_home();
        let agent = format!("standing-{}", uuid::Uuid::new_v4().simple());
        let dir = home.path().join("agents").join(&agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[agent]\nid='{agent}'\n")).unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@example.com", "Admin", "test-password", duduclaw_auth::UserRole::Admin).unwrap();
        let owner = db.create_user("owner@example.com", "Owner", "test-password", duduclaw_auth::UserRole::Employee).unwrap().id;
        db.bind_agent(&owner, &agent, duduclaw_auth::AccessLevel::Operator).unwrap();
        db.ensure_google_employee_nonce(&agent).unwrap();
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
            mail_binding:Some(mail_binding()), employee_incarnation:Some(lifecycle::employee_incarnation(self.home.path(), &self.agent).unwrap()),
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
                "subject":"每日報告🙂", "attachments":[], "mime_has_attachments":false,
                "mail_binding":mail_binding(), "employee_incarnation":lifecycle::employee_incarnation(self.home.path(), &self.agent).unwrap(), "recipients":["mail:recipient@example.com"],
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


mismatch!(alias_from_mismatch, |_, r, _| r.payload["arguments"]["mail_binding"]["from"] = json!("alias@example.com"));
mismatch!(reply_to_added, |_, r, _| r.payload["arguments"]["mail_binding"]["reply_to"] = json!("other@example.com"));
mismatch!(reply_to_changed, |g, r, _| {
    g.mail_binding.as_mut().unwrap().reply_to = Some("one@example.com".into());
    r.payload["arguments"]["mail_binding"]["reply_to"] = json!("two@example.com");
});
mismatch!(sender_changed, |_, r, _| r.payload["arguments"]["mail_binding"]["sender"] = json!("other@example.com"));
mismatch!(reply_shape_changed, |_, r, _| r.payload["arguments"]["mail_binding"]["shape"] = json!("reply"));
mismatch!(forward_shape_changed, |_, r, _| r.payload["arguments"]["mail_binding"]["shape"] = json!("forward"));
mismatch!(thread_changed, |_, r, _| r.payload["arguments"]["mail_binding"]["thread_id"] = json!("123abc"));
mismatch!(reply_target_changed, |_, r, _| r.payload["arguments"]["mail_binding"]["in_reply_to"] = json!(["<reply@example.com>"]));
mismatch!(references_changed, |_, r, _| r.payload["arguments"]["mail_binding"]["references"] = json!(["<reply@example.com>"]));
mismatch!(legacy_binding_refused, |g, _, _| g.mail_binding = None);
mismatch!(legacy_nonce_refused, |g, _, _| g.employee_incarnation = None);
mismatch!(unproven_raw_headers_refused, |_, r, _| r.payload["arguments"]["mail_binding"] = json!(null));
mismatch!(unnamed_mime_attachment_refused, |_, r, _| r.payload["arguments"]["mime_has_attachments"] = json!(true));

fn raw_mail(headers: &str) -> (Vec<u8>, serde_json::Value) {
    let rows: Vec<_> = headers.lines().map(|line| {
        let (name, value) = line.split_once(':').unwrap();
        json!({"name":name,"value":value.trim()})
    }).collect();
    (format!("{headers}\r\n\r\nReport body").into_bytes(),
        json!({"payload":{"mimeType":"text/plain","headers":rows}}))
}
const RAW_HEADERS: &str = "From: OWNER@Example.com\r\nTo: recipient@example.com\r\nSubject: Report";

#[test]
fn raw_mime_identity_is_normalized_without_guessing_mailboxes() {
    let (raw, message) = raw_mail(RAW_HEADERS);
    assert_eq!(mime::from_raw(&raw, &message).unwrap(), mail_binding());
    for extra in ["From: second@example.com", "Reply-To: a@example.com\r\nReply-To: b@example.com",
        "To: hidden@example.com", "Cc: a@example.com\r\nCc: b@example.com",
        "Bcc: a@example.com\r\nBcc: b@example.com", "Sender: a@example.com\r\nSender: b@example.com",
        "References: <a@example.com>\r\nReferences: <b@example.com>",
        "Subject: Different", "Reply-To: Friends: a@example.com;", "Reply-To: malformed",
        "Resent-From: attacker@example.com", "X-Unknown-Routing: hidden@example.com",
        "In-Reply-To: unknown"] {
        let (raw, message) = raw_mail(&format!("{RAW_HEADERS}\r\n{extra}"));
        assert!(mime::from_raw(&raw, &message).is_err(), "{extra}");
    }
    for field in ["From: OWNER@Example.com", "To: recipient@example.com"] {
        let (raw, message) = raw_mail(&RAW_HEADERS.replace(field, &format!("{}: Group: owner@example.com;", field.split(':').next().unwrap())));
        assert!(mime::from_raw(&raw, &message).is_err());
    }
    let (raw, message) = raw_mail(&format!("{RAW_HEADERS}\r\nReply-To: route@example.com\r\nSender: sender@example.com"));
    let binding = mime::from_raw(&raw, &message).unwrap();
    assert_eq!(binding.reply_to.as_deref(), Some("route@example.com"));
    assert_eq!(binding.sender.as_deref(), Some("sender@example.com"));
    let (raw, message) = raw_mail(&format!("{RAW_HEADERS}\r\nIn-Reply-To: <a@example.com>\r\nReferences: <b@example.com> <a@example.com>"));
    let binding = mime::from_raw(&raw, &message).unwrap();
    assert_eq!(binding.shape, "reply");
    assert_eq!(binding.references.len(), 2);
    let (raw, message) = raw_mail(&RAW_HEADERS.replace("Subject: Report", "Subject: Fwd: Report"));
    assert_eq!(mime::from_raw(&raw, &message).unwrap().shape, "forward");
}

#[test]
fn attachment_tree_refuses_unnamed_ids_and_inline_cid_parts() {
    let text = json!({"mimeType":"text/plain","filename":"","headers":[],"body":{"data":"cmVwb3J0"}});
    assert!(!mime::has_attachments(&text));
    let parts = [
        json!({"mimeType":"application/pdf","filename":"","headers":[]}),
        json!({"mimeType":"text/plain","headers":[],"body":{"attachmentId":"opaque"}}),
        json!({"mimeType":"text/plain","headers":[{"name":"Content-Disposition","value":"attachment"}]}),
        json!({"mimeType":"text/html","headers":[{"name":"Content-Disposition","value":"INLINE"}]}),
        json!({"mimeType":"image/png","headers":[{"name":"Content-ID","value":"<logo>"}]}),
        json!({"mimeType":"text/plain","filename":"report.txt","headers":[]}),
    ];
    for part in parts {
        let tree = json!({"mimeType":"multipart/mixed","headers":[],"parts":[text,
            {"mimeType":"multipart/related","headers":[],"parts":[part]}]});
        assert!(mime::has_attachments(&tree));
    }
}

#[tokio::test]
async fn audit_projection_never_contains_addresses_subject_or_body() {
    let f = Fixture::new(2).await;
    let mut grant = f.grant(2);
    grant.recipients.cc.push("private-cc@example.com".into());
    grant.recipients.bcc.push("private-bcc@example.com".into());
    grant.mail_binding.as_mut().unwrap().reply_to = Some("private-route@example.com".into());
    for kind in ["standing_send_grant_created", "standing_send_grant_revoked", "standing_send_grant_reauthorized"] {
        let event = issuance::event(kind, &f.owner, Some(&grant), &grant, "owner_sample");
        issuance::audit(f.home.path(), &event).unwrap();
        assert_eq!(event.details["after"]["recipient_counts"], json!({"to":1,"cc":1,"bcc":1}));
        assert!(event.details["after"]["digest"].as_str().is_some_and(|s| s.len() == 64));
        let other = issuance::event(kind, &f.owner, Some(&grant), &grant, "owner_sample");
        assert_ne!(event.details["after"]["digest"], other.details["after"]["digest"]);
    }
    let audit = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    for forbidden in ["@", "sender_account", "subject", "body", "每日報告🙂", "private-route", "private-bcc"] {
        assert!(!audit.contains(forbidden), "audit leaked {forbidden}");
    }
}

fn revoke_race_grant(home: &std::path::Path, by: &str) {
    let mut conn = lease::open_ledger(home).unwrap();
    let tx = crate::approval::begin_live_write(&mut conn).unwrap();
    store::revoke(&tx, "grant-1", 1, by, "race", Utc::now()).unwrap();
    crate::approval::commit_live_write(tx).unwrap();
}

pub(super) fn independent_approval_write(home: &std::path::Path) {
    let mut conn = lease::open_ledger(home).unwrap();
    conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    let tx = crate::approval::begin_live_write(&mut conn)
        .expect("a standing send must not retain the approvals.db writer lock");
    assert!(tx.execute("UPDATE approvals SET summary=summary", []).unwrap() > 0);
    crate::approval::commit_live_write(tx).unwrap();
}

// This callback stands in for the provider POST, immediately after the same
// consumed-approval gate used by native_confirmed_program. A failed lease or
// revocation must prevent the callback, not merely hide its result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_lease_first_prevents_provider_post() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    let writer = lease::SendLease::acquire(f.home.path()).unwrap();
    revoke_race_grant(f.home.path(), "owner");
    let broker = f.broker.clone();
    let posts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sent = posts.clone();
    let send = tokio::spawn(async move {
        if let Ok(_lease) = matcher::recheck_consumed(&broker, &rec.id).await {
            sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    tokio::task::yield_now().await;
    assert!(!send.is_finished());
    drop(writer);
    send.await.unwrap();
    assert_eq!(posts.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_lease_first_revoke_waits_until_provider_submission() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    let sending = matcher::recheck_consumed(&f.broker, &rec.id).await.unwrap();
    assert!(sending.is_some());
    assert!(f.home.path().join("locks/standing_send.lock").is_file());
    independent_approval_write(f.home.path());
    let home = f.home.path().to_path_buf();
    let (attempted, waiting) = tokio::sync::oneshot::channel();
    let revoke = tokio::task::spawn_blocking(move || {
        // A second file handle contends on the shared advisory lock.
        let _ = attempted.send(());
        let writer = lease::SendLease::acquire(&home).unwrap();
        revoke_race_grant(&home, "owner");
        drop(writer);
    });
    waiting.await.unwrap();
    assert!(!revoke.is_finished());
    let provider_posts = std::sync::atomic::AtomicUsize::new(0);
    let submit = || provider_posts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    submit(); // The provider callback runs while the send still owns the lease.
    drop(sending);
    revoke.await.unwrap();
    assert_eq!(provider_posts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(store::get(&*f.broker.store.conn.lock().await, "grant-1").unwrap().unwrap().state, State::Revoked);
    assert!(matcher::recheck_consumed(&f.broker, &rec.id).await.is_err());
}


#[test]
fn cross_process_revoke_worker() {
    let Some(home) = std::env::var_os("DUDUCLAW_B5_REVOKE_TEST_HOME") else { return; };
    let home = std::path::PathBuf::from(home);
    // This approval write must finish while the parent owns the send lease.
    independent_approval_write(&home);
    std::fs::write(home.join("revoke-attempted"), "ready").unwrap();
    let writer = lease::SendLease::acquire(&home).unwrap();
    // The parent must have submitted while it owned the send lease.
    assert_eq!(std::fs::read_to_string(home.join("provider-submitted")).unwrap(), "submitted");
    revoke_race_grant(&home, "process");
    drop(writer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_lease_excludes_revoke_in_another_process() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    let sending = matcher::recheck_consumed(&f.broker, &rec.id).await.unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "approval::standing_send::tests::cross_process_revoke_worker", "--nocapture"])
        .env("DUDUCLAW_B5_REVOKE_TEST_HOME", f.home.path()).spawn().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !f.home.path().join("revoke-attempted").exists() {
            assert!(child.try_wait().unwrap().is_none(), "worker did not reach the lease");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(child.try_wait().unwrap().is_none());
    std::fs::write(f.home.path().join("provider-submitted"), "submitted").unwrap();
    drop(sending);
    let status = tokio::task::spawn_blocking(move || child.wait().unwrap()).await.unwrap();
    assert!(status.success());
    assert_eq!(store::get(&*f.broker.store.conn.lock().await, "grant-1").unwrap().unwrap().state, State::Revoked);
}

#[tokio::test]
async fn provider_timeout_releases_send_lease() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    {
        let _sending = matcher::recheck_consumed(&f.broker, &rec.id).await.unwrap();
        assert!(tokio::time::timeout(std::time::Duration::from_millis(1), std::future::pending::<()>()).await.is_err());
    }
    let writer = lease::SendLease::acquire(f.home.path()).unwrap();
    revoke_race_grant(f.home.path(), &f.owner);
    drop(writer);
}

#[tokio::test]
async fn revoke_lease_timeout_still_persists_and_blocks_later_send() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    let sending = matcher::recheck_consumed(&f.broker, &rec.id).await.unwrap();
    duduclaw_core::fs_lock::with_lock_deadline(
        std::time::Instant::now() + std::time::Duration::from_millis(30), || {
            let revoke = lease::SendLease::for_revocation(f.home.path(), lease::WAIT).unwrap();
            assert!(revoke.is_none());
            revoke_race_grant(f.home.path(), &f.owner);
        });
    assert_eq!(store::get(&*f.broker.store.conn.lock().await, "grant-1").unwrap().unwrap().state, State::Revoked);
    drop(sending);
    assert!(matcher::recheck_consumed(&f.broker, &rec.id).await.is_err());
}

#[tokio::test]
async fn unavailable_send_lease_prevents_provider_post() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    // Refuse a malformed lock path instead of falling back to SQLite locking.
    std::fs::remove_file(f.home.path().join("locks/standing_send.lock")).unwrap();
    std::fs::create_dir_all(f.home.path().join("locks/standing_send.lock")).unwrap();
    let posts = std::sync::atomic::AtomicUsize::new(0);
    if let Ok(_lease) = matcher::recheck_consumed(&f.broker, &rec.id).await {
        posts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    assert_eq!(posts.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn send_lease_wait_is_bounded() {
    let home = tempfile::tempdir().unwrap();
    let _held = lease::SendLease::acquire(home.path()).unwrap();
    let started = std::time::Instant::now();
    duduclaw_core::fs_lock::with_lock_deadline(started + std::time::Duration::from_millis(30), || {
        assert!(lease::SendLease::acquire(home.path()).is_err());
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}


#[tokio::test]
async fn trial_sample_never_uses_existing_standing_grant() {
    let f = Fixture::new(2).await;
    let mut source = f.source.clone();
    source.trial = true;
    let _trial_turn = crate::execution_source::scope(&f.agent, Some(source.clone()),
        duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("standing-session".into()), async {
            crate::turn_context::register(&f.agent, "standing-turn", "scheduled:daily-report").unwrap()
        })).await;
    let rec = f.card(f.payload()).await;
    assert_eq!(rec.status, ApprovalStatus::Pending);
    assert_eq!(crate::execution_source::source_for_approval(f.home.path(), &rec), Some(source));
    let conn = f.broker.store.conn.lock().await;
    assert!(store::use_for_approval(&conn, rec.id.as_str()).unwrap().is_none());
    assert!(!matcher::accepts(&conn, &rec));
}

#[tokio::test]
async fn sample_source_rechecked_before_issuance() {
    let f = Fixture::new(2).await;
    let grant = f.grant(2);
    lifecycle::validate_sample_source(f.home.path(), &grant).unwrap();
    let cron = crate::cron_store::CronStore::open(f.home.path()).unwrap();
    // Disabling the actual row after sample preparation must deny issuance.
    cron.set_enabled(&f.source.id, false).await.unwrap();
    assert!(lifecycle::validate_sample_source(f.home.path(), &grant).is_err());
}

#[tokio::test]
async fn ledger_and_lifecycle_fences_use_the_real_approval_store() {
    for core_fence in [false, true] {
        let f = Fixture::new(2).await;
        let path = duduclaw_core::private_sqlite::approvals_db_path(f.home.path());
        assert_eq!(path, duduclaw_core::private_sqlite::approvals_db_path(f.home.path()));
        assert!(path.is_file());
        #[cfg(windows)]
        assert!(!crate::fs_safe::sqlite::database_path(f.home.path(), "approvals.db").exists());
        let conn = lease::open_ledger(f.home.path()).unwrap();
        assert_eq!(store::get(&conn, "grant-1").unwrap().unwrap().state, State::Active);
        drop(conn);
        if core_fence {
            duduclaw_core::employee_incarnation::deleted(f.home.path(), &f.agent).unwrap();
        } else {
            lifecycle::invalidate(f.home.path(), "agent", &f.agent, "regression fence").unwrap();
        }
        let conn = f.broker.store.conn.lock().await;
        assert_eq!(store::get(&conn, "grant-1").unwrap().unwrap().state, State::Suspended);
    }
}

#[tokio::test]
async fn ordinary_confirmed_gmail_recheck_does_not_require_a_standing_ledger() {
    let broker = ApprovalBroker::new(std::sync::Arc::new(
        crate::approval::ApprovalStore::open_in_memory().unwrap()));
    let id = broker.request("assistant", "mcp_call", "Confirmed Gmail send",
        json!({"name":"gmail_send_draft", "native_google_confirmation":true}), 300).await.unwrap();
    {
        let conn = broker.store.conn.lock().await;
        conn.execute("UPDATE approvals SET status='invalidated', decided_by='owner:user', invalidated_reason=?1 WHERE id=?2",
            rusqlite::params![format!("{}{}", crate::approval::action_grant::CONSUMED_PREFIX, uuid::Uuid::new_v4()),
                id.as_str()]).unwrap();
    }
    assert!(broker.home_dir().is_none());
    assert!(matcher::recheck_consumed(&broker, &id).await.unwrap().is_none());
    // A standing marker must still require the durable ledger; the early
    // return cannot become a fallback for unavailable standing authority.
    broker.store.conn.lock().await.execute(
        "UPDATE approvals SET decided_by='standing:grant-1' WHERE id=?1", [id.as_str()]).unwrap();
    assert!(matcher::recheck_consumed(&broker, &id).await.is_err());
}
