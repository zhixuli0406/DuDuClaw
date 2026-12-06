use super::*;
use crate::approval::{ApprovalRecord, ApprovalStatus, decision_digest_at, decision_service::DecisionEnv,
    standing_send::{SourceKind, SubjectMode, Tool}, action_grant::ActionGrant};
use chrono::Utc;

const SESSION: &str = "00000000-0000-4000-8000-000000000025";
struct Fixture {
    home: crate::fs_safe::GatewayTestHome, db: std::sync::Arc<duduclaw_auth::UserDb>, owner: UserContext,
    admin: UserContext, agent: String, broker: ApprovalBroker, _turn: crate::turn_context::TurnGuard,
}
impl Fixture {
    async fn new() -> Self {
        let home = crate::fs_safe::gateway_test_home();
        let agent = format!("standing-rpc-{}", uuid::Uuid::new_v4().simple());
        let dir = home.path().join("agents").join(&agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[agent]\nid='{agent}'\n")).unwrap();
        let db = std::sync::Arc::new(duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap());
        let a = db.create_user("admin@example.com", "Admin", "test-password", UserRole::Admin).unwrap();
        let u = db.create_user("owner@example.com", "Owner", "test-password", UserRole::Employee).unwrap();
        db.bind_agent(&u.id, &agent, duduclaw_auth::AccessLevel::Operator).unwrap();
        db.ensure_google_employee_nonce(&agent).unwrap();
        let admin = db.live_user_context(&a.id).unwrap().unwrap();
        let owner = db.live_user_context(&u.id).unwrap().unwrap();
        std::fs::write(home.path().join("config.toml"), format!(
            "[approval.standing_send]\nenabled=true\nmax_grants_per_user=1\nenabled_ack={{by='{}',at='{}'}}\n",
            a.id, Utc::now().to_rfc3339())).unwrap();
        let cron = crate::cron_store::CronStore::open(home.path()).unwrap();
        rusqlite::Connection::open(home.path().join("cron_tasks.db")).unwrap().execute(
            "INSERT INTO cron_tasks(id,name,agent_id,cron,task,created_at,updated_at,on_behalf_of,scoped_by_user_id)
             VALUES('daily-report','Report',?1,'0 9 * * *','Report',?2,?2,?3,?4)",
            rusqlite::params![agent, Utc::now().to_rfc3339(), format!("user:{}",u.id), u.id]).unwrap();
        let source = crate::execution_source::cron(&cron.get("daily-report").await.unwrap().unwrap()).unwrap();
        let turn = crate::execution_source::scope(&agent, Some(source),
            duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("standing-session".into()), async {
                crate::turn_context::register(&agent, "standing-turn", "scheduled:daily-report").unwrap()
            })).await;
        let broker = ApprovalBroker::open(home.path()).unwrap();
        Self { home, db, owner, admin, agent, broker, _turn:turn }
    }
    async fn card(&self) -> ApprovalRecord {
        let mut payload = json!({"name":"gmail_send_draft", "native_google_confirmation":true,
            "arguments":{"account":"Owner@Example.com", "to":"Recipient@Example.com", "cc":"", "bcc":"",
                "subject":"每日報告🙂", "attachments":[], "mime_has_attachments":false,
                "mail_binding":{"from":"owner@example.com","reply_to":null,"sender":null,
                    "in_reply_to":[],"references":[],"thread_id":null,"shape":"new"},
                "employee_incarnation":self.db.google_employee_nonce(&self.agent).unwrap().unwrap(), "recipients":["mail:recipient@example.com"],
                "content_hash":"b".repeat(64), "draft_id":"draft-1"}});
        payload["action_grant"] = ActionGrant::build(&self.agent, "gmail_send_draft", &payload).to_json();
        let id = crate::egress_guard::mail_approval::create_owner_bound(self.home.path(), &self.agent,
            crate::egress_guard::mail_approval::OwnerRequest { turn_id:"standing-turn".into(), summary:"Scheduled mail".into(),
                payload, ttl_seconds:300, simulation:None }).await.unwrap().unwrap();
        self.broker.get(&id).await.unwrap().unwrap()
    }
    async fn decide(&self, rec: &ApprovalRecord, standing: Value) -> Result<Value, String> {
        let env = DecisionEnv { home:self.home.path().into(), broker:self.broker.clone(), users:Some(self.db.clone()), registry:None };
        crate::google_personal::DASHBOARD_SESSION.scope(Some((self.owner.user_id.clone(), SESSION.into())),
            super::super::owner_approvals_rpc::run(&env, "me.approvals.decide", json!({"id":rec.id.as_str(),
                "approve":true, "expected_digest":decision_digest_at(self.home.path(), rec), "standing":standing}), &self.owner)).await
    }
    async fn call(&self, ctx: &UserContext, method: &str, params: Value) -> Result<Value, String> {
        crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), SESSION.into())),
            grants(self.home.path(), ctx, method, params)).await
    }
    async fn rows(&self) -> Vec<Grant> { store::list_for_owner(&*self.broker.connection_for_tests().lock().await, &self.owner.user_id).unwrap() }
    fn audits(&self) -> Vec<Value> {
        std::fs::read_to_string(self.home.path().join("security_audit.jsonl")).unwrap().lines()
            .map(|line| serde_json::from_str(line).unwrap()).collect()
    }
}
fn request() -> Value { json!({"subject_mode":"exact", "daily_cap":2, "valid_days":1}) }

#[tokio::test]
async fn create_only_from_scheduled_card() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    let mut interactive = rec.clone();
    interactive.binding.as_mut().unwrap().run_origin_kind = "ingress".into();
    assert!(issuance::prepare(f.home.path(), &interactive, &f.owner.user_id, request()).await.is_err());
    f.decide(&rec, request()).await.unwrap();
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source_kind, SourceKind::Cron);
    assert_eq!(rows[0].subject_mode, SubjectMode::Exact);
    assert_eq!(rows[0].tool, Tool::GmailSendDraft);
    assert_eq!(rows[0].recipients.to, ["recipient@example.com"]);
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
    assert!(f.audits().iter().any(|e| e["event_type"] == "standing_send_grant_created" && e["details"]["phase"] == "committed"));
    let interactive = crate::approval::mail_requester::tests::Fixture::new();
    let (id, _) = interactive.request("mail_send").await;
    let rec = interactive.broker.get(&id).await.unwrap().unwrap();
    assert!(issuance::prepare(interactive.home.path(), &rec, &interactive.uid, request()).await.is_err());
}
#[tokio::test]
async fn create_refused_when_disabled() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    std::fs::write(f.home.path().join("config.toml"), "[approval.standing_send]\nenabled=false").unwrap();
    assert!(f.decide(&rec, request()).await.is_err());
    assert!(f.rows().await.is_empty());
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
}
#[tokio::test]
async fn grant_limit_per_user() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    let mut other = issuance::prepare(f.home.path(), &rec, &f.owner.user_id, request()).await.unwrap();
    other.grant_id = uuid::Uuid::new_v4().to_string();
    other.source_id = "other-schedule".into();
    f.broker.with_live_write(|tx| store::create(tx, &other)).await.unwrap();
    assert!(f.decide(&rec, request()).await.unwrap_err().contains("limit"));
    assert_eq!(f.rows().await.len(), 1);
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
}
#[tokio::test]
async fn member_revokes_own_only() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    f.decide(&rec, request()).await.unwrap();
    let id = f.rows().await[0].grant_id.clone();
    let other = f.db.create_user("other@example.com", "Other", "test-password", UserRole::Employee).unwrap();
    let ctx = f.db.live_user_context(&other.id).unwrap().unwrap();
    assert_eq!(f.call(&ctx, "me.standing_sends.list", json!({})).await.unwrap()["grants"], json!([]));
    assert!(f.call(&ctx, "me.standing_sends.revoke", json!({"grant_id":id})).await.is_err());
    assert!(f.call(&f.owner, "approvals.standing_send.revoke", json!({"all":true})).await.is_err());
    f.call(&f.owner, "me.standing_sends.revoke", json!({"grant_id":id})).await.unwrap();
    assert_eq!(f.rows().await[0].state, State::Revoked);
    assert_eq!(f.rows().await[0].epoch, 2);
}
#[tokio::test]
async fn admin_revoke_all_audited() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    f.decide(&rec, request()).await.unwrap();
    f.call(&f.admin, "approvals.standing_send.revoke", json!({"all":true})).await.unwrap();
    let events = f.audits();
    let e = events.iter().find(|e| e["event_type"] == "standing_send_grant_revoked" && e["details"]["phase"] == "committed").unwrap();
    assert_eq!(e["details"]["by"], f.admin.user_id);
    assert_eq!(e["details"]["before"]["state"], "active");
    assert_eq!(e["details"]["after"]["state"], "revoked");
    let encoded = serde_json::to_string(&events).unwrap();
    for forbidden in ["owner@example.com", "recipient@example.com", "每日報告🙂", "sender_account", "subject", "body"] {
        assert!(!encoded.contains(forbidden), "audit leaked {forbidden}");
    }
}
#[test]
fn raw_editor_cannot_enable() {
    let before = toml::Table::new();
    for raw in ["[approval.standing_send]\nenabled=true", "approval.standing_send.enabled=true",
        "[approval.standing_send]\nmax_daily_per_grant=200"] {
        let after = raw.parse::<toml::Table>().unwrap();
        assert!(refuse_subtable_change(&before, &after).is_err());
    }
    for value in [json!({"approval.standing_send.enabled":true}), json!({"approval":{"standing_send":{"enabled":true}}}),
        json!({"approval":null})] { assert!(refuse_generic_change(&value).is_err()); }
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    assert!(config_commit::commit_rendered_locked(&home.path().join("config.toml"), &config_commit::content_hash(""),
        |_| Ok("[approval.standing_send]\nenabled=true".into())).is_err());
}
#[tokio::test]
async fn reauthorize_only_waits_for_new_sample() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    f.decide(&rec, request()).await.unwrap();
    let id = f.rows().await[0].grant_id.clone();
    {
        f.broker.with_live_write(|tx| store::suspend(tx, &id, 1, "schedule_changed")).await.unwrap();
    }
    f.call(&f.owner, "me.standing_sends.reauthorize", json!({"grant_id":id})).await.unwrap();
    let rows = f.rows().await;
    assert_eq!(rows[0].state, State::Suspended);
    assert_eq!(rows[0].suspend_reason.as_deref(), Some(issuance::AWAITING_SAMPLE));
    let rec = f.card().await;
    assert_eq!(rec.status, ApprovalStatus::Pending);
    f.decide(&rec, request()).await.unwrap();
    let rows = f.rows().await;
    assert!(rows.iter().any(|g| g.grant_id == id && g.state == State::Revoked));
    assert_eq!(rows.iter().filter(|g| g.state == State::Active).count(), 1);
}
fn settings_request(f: &Fixture) -> Value {
    json!({"expected_hash":get(f.home.path())["hash"], "enabled":true, "max_daily_per_grant":20,
        "max_grants_per_user":10, "max_valid_days":90, "acknowledge_risk":true})
}
#[tokio::test]
async fn settings_require_ack_limits_admin_and_cas() {
    let f = Fixture::new().await;
    let original = std::fs::read_to_string(f.home.path().join("config.toml")).unwrap();
    for (key,value) in [("acknowledge_risk",json!(false)), ("enabled_ack",json!({"by":f.admin.user_id})),
        ("max_daily_per_grant",json!(0)), ("max_daily_per_grant",json!(201)),
        ("max_grants_per_user",json!(51)), ("max_valid_days",json!(366)), ("max_valid_days",json!(0)),
        ("max_daily_per_grant",json!(1.5)), ("enabled",json!(null)), ("expected_hash",json!("stale"))] {
        let mut req = settings_request(&f); req[key] = value;
        assert!(set(f.home.path(), &f.admin, req).is_err(), "{key}");
        assert_eq!(std::fs::read_to_string(f.home.path().join("config.toml")).unwrap(), original);
    }
    assert!(set(f.home.path(), &f.owner, settings_request(&f)).is_err());
    set(f.home.path(), &f.admin, settings_request(&f)).unwrap();
    assert_eq!(get(f.home.path())["enabled"], true);
    let events = f.audits();
    let e = events.iter().find(|e| e["event_type"] == "standing_send_settings_changed" && e["details"]["phase"] == "committed").unwrap();
    assert_eq!(e["details"]["acknowledged"], true);
    assert_eq!(e["details"]["after"]["enabled_ack"]["by"], f.admin.user_id);
    assert_eq!(e["details"]["before"]["max_grants_per_user"], 1);
}
#[tokio::test]
async fn strict_sample_fields_source_and_transaction_rollback() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    for (key,value) in [("daily_cap",json!(0)), ("daily_cap",json!(201)), ("valid_days",json!(0)),
        ("valid_days",json!(366)), ("subject_mode",json!("direct_execute")), ("recipients",json!(["evil@example.com"])),
        ("valid_days",json!(null)), ("source_id",json!("other"))] {
        let mut req = request(); req[key] = value;
        assert!(f.decide(&rec, req).await.is_err());
    }
    assert!(f.rows().await.is_empty());
    // The actual named schedule must still exist and match its stamped revision.
    rusqlite::Connection::open(f.home.path().join("cron_tasks.db")).unwrap()
        .execute("UPDATE cron_tasks SET task='changed' WHERE id='daily-report'", []).unwrap();
    assert!(f.decide(&rec, request()).await.is_err());
    rusqlite::Connection::open(f.home.path().join("cron_tasks.db")).unwrap()
        .execute("UPDATE cron_tasks SET task='Report' WHERE id='daily-report'", []).unwrap();
    f.broker.connection_for_tests().lock().await.execute_batch(
        "CREATE TRIGGER refuse_grant BEFORE INSERT ON standing_send_grants BEGIN SELECT RAISE(ABORT,'forced failure'); END;").unwrap();
    assert!(f.decide(&rec, request()).await.is_err());
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
    let conn = f.broker.connection_for_tests().lock().await;
    let count: i64 = conn.query_row("SELECT count(*) FROM owner_decisions WHERE approval_id=?1", [rec.id.as_str()], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn session_only_scope_and_key_exclusion() {
    let f = Fixture::new().await;
    for method in METHODS {
        assert!(super::super::member_contract::member_key_method(method).is_none());
        let role = if method.split('.').next() == Some("me") { UserRole::Employee } else { UserRole::Admin };
        assert_eq!(minimum_role(method), role);
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(role));
        assert!(live(f.home.path(), &f.owner, role).is_err());
    }
    for method in ["me.standing_sends.future", "approvals.standing_send.future"] {
        assert_eq!(minimum_role(method), UserRole::Admin);
        assert!(!METHODS.contains(&method));
        assert!(super::super::member_contract::member_key_method(method).is_none());
    }
    let mut key = f.owner.clone(); key.member_key_id = Some("member-key".into());
    assert!(f.call(&key, "me.standing_sends.list", json!({})).await.is_err());
    assert!(f.call(&UserContext::admin_fallback(), "approvals.standing_send.list", json!({})).await.is_err());
}
#[tokio::test]
async fn unreadable_config_and_audit_fail_closed() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    let audit_path = f.home.path().join("security_audit.jsonl");
    if audit_path.is_file() { std::fs::remove_file(&audit_path).unwrap(); }
    std::fs::create_dir(&audit_path).unwrap();
    assert!(f.decide(&rec, request()).await.is_err());
    assert!(f.rows().await.is_empty());
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
    assert!(set(f.home.path(), &f.admin, settings_request(&f)).is_err());
    std::fs::write(f.home.path().join("config.toml"), "[broken").unwrap();
    assert_eq!(get(f.home.path())["enabled"], false);
    assert_eq!(get(f.home.path())["readable"], false);
    assert!(set(f.home.path(), &f.admin, settings_request(&f)).is_err());
}


#[tokio::test]
async fn trial_sample_grant_requires_real_owner_confirmation() {
    let f = Fixture::new().await;
    let cron = crate::cron_store::CronStore::open(f.home.path()).unwrap();
    let mut source = crate::execution_source::cron(&cron.get("daily-report").await.unwrap().unwrap()).unwrap();
    source.trial = true;
    let _trial_turn = crate::execution_source::scope(&f.agent, Some(source.clone()),
        duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("standing-session".into()), async {
            crate::turn_context::register(&f.agent, "standing-turn", "scheduled:daily-report").unwrap()
        })).await;
    let rec = f.card().await;
    assert_eq!(rec.status, ApprovalStatus::Pending);
    assert!(f.rows().await.is_empty());
    f.decide(&rec, request()).await.unwrap();
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source_revision_hash, source.revision_hash);
    assert_eq!(rows[0].created_from_approval_id, rec.id.as_str());
    assert_eq!(rows[0].employee_incarnation, f.db.google_employee_nonce(&f.agent).unwrap());
    assert!(rows[0].mail_binding.is_some());
    assert!(!rows[0].attachments_allowed);
}

#[tokio::test]
async fn changed_source_between_prepare_and_decision_cannot_issue() {
    let f = Fixture::new().await;
    let rec = f.card().await;
    let grant = issuance::prepare(f.home.path(), &rec, &f.owner.user_id, request()).await.unwrap();
    rusqlite::Connection::open(f.home.path().join("cron_tasks.db")).unwrap()
        .execute("UPDATE cron_tasks SET task='changed after prepare' WHERE id='daily-report'", []).unwrap();
    let mut conn = f.broker.connection_for_tests().lock().await;
    let tx = crate::approval::begin_live_write(&mut conn).unwrap();
    let result = issuance::SAMPLE_GRANT.scope(grant, async {
        issuance::in_transaction(f.home.path(), &tx, &rec, &f.owner.user_id, true)
    }).await;
    assert!(result.is_err());
    drop(tx);
    drop(conn);
    assert!(f.rows().await.is_empty());
    assert_eq!(f.broker.get(&rec.id).await.unwrap().unwrap().status, ApprovalStatus::Pending);
}
