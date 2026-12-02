use super::*;
use crate::approval::standing_send::tests::Fixture;
use crate::approval::{ApprovalStatus, action_grant::{ActionGrant, verify_and_consume}};

async fn state(f: &Fixture) -> State {
    let conn = f.broker.store.conn.lock().await;
    store::get(&conn, "grant-1").unwrap().unwrap().state
}

async fn refresh_fixture(f: &Fixture) {
    let conn = f.broker.store.conn.lock().await;
    refresh(&conn, f.home.path()).unwrap();
}

fn direct_policy(f: &Fixture, external: &str, domains: &[&str]) {
    let path = f.home.path().join("config.toml");
    let mut config: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    config.get_mut("approval").unwrap().as_table_mut().unwrap().insert("confirm_policy".into(),
        format!("mail_external='{external}'\nmail_internal='owner'\ninternal_domains={}",
            serde_json::json!(domains)).parse::<toml::Value>().unwrap());
    // Intentionally bypass config_commit/file_change lifecycle notifications.
    std::fs::write(path, toml::to_string(&config).unwrap()).unwrap();
}

#[tokio::test]
async fn direct_external_policy_tightening_refuses_consumption_durably() {
    let f = Fixture::new(2).await;
    direct_policy(&f, "owner", &[]);
    let rec = f.card(f.payload()).await;
    assert_eq!(rec.status, ApprovalStatus::Approved);
    direct_policy(&f, "approver", &[]);
    assert_eq!(crate::approval::policy_revision(f.home.path(), &f.agent).unwrap(),
        rec.binding.as_ref().unwrap().policy_revision);
    assert!(super::super::matcher::live(f.home.path(), &rec).is_err());
    let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
    assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_err());
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
    direct_policy(&f, "owner", &[]);
    assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_err());
}

#[tokio::test]
async fn direct_external_policy_tightening_preserves_internal_grant() {
    let f = Fixture::new(2).await;
    direct_policy(&f, "owner", &["example.com"]);
    let rec = f.card(f.payload()).await;
    assert_eq!(rec.status, ApprovalStatus::Approved);
    direct_policy(&f, "approver", &["example.com"]);
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Active);
    let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
    verify_and_consume(&f.broker, &rec.id, &grant).await.unwrap();
    super::super::matcher::recheck_consumed(&f.broker, &rec.id).await.unwrap();
}

#[tokio::test]
async fn direct_internal_domain_removal_refuses_consumption_and_provider_recheck() {
    for consumed in [false, true] {
        let f = Fixture::new(2).await;
        direct_policy(&f, "approver", &["example.com"]);
        let rec = f.card(f.payload()).await;
        assert_eq!(rec.status, ApprovalStatus::Approved);
        let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
        if consumed { verify_and_consume(&f.broker, &rec.id, &grant).await.unwrap(); }
        direct_policy(&f, "approver", &[]);
        if consumed {
            assert!(super::super::matcher::recheck_consumed(&f.broker, &rec.id).await.is_err());
        } else {
            assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_err());
        }
        refresh_fixture(&f).await;
        assert_eq!(state(&f).await, State::Suspended);
    }
}

#[tokio::test]
async fn schedule_edit_suspends_grant() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    assert_eq!(rec.status, ApprovalStatus::Approved);
    let cron = crate::cron_store::CronStore::open(f.home.path()).unwrap();
    let before = cron.get(&f.source.id).await.unwrap().unwrap();
    cron.update_fields(&before.id, &before.name, &before.agent_id, &before.cron, "changed recipients", true).await.unwrap();
    assert_eq!(state(&f).await, State::Suspended);
    // Restoring source bytes never restores authority, including across restart.
    cron.update_fields(&before.id, &before.name, &before.agent_id, &before.cron, &before.task, true).await.unwrap();
    let reopened = crate::approval::ApprovalBroker::open(f.home.path()).unwrap();
    let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
    assert!(verify_and_consume(&reopened, &rec.id, &grant).await.is_err());
    assert_eq!(f.card(f.payload()).await.status, ApprovalStatus::Pending);
}

#[tokio::test]
async fn skill_change_suspends_grant() {
    let f = Fixture::new(2).await;
    let dir = f.home.path().join("agents").join(&f.agent).join("SKILLS");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("daily.md");
    std::fs::write(&path, "old skill").unwrap();
    file_change(&path, "old skill", "new skill").unwrap();
    std::fs::write(&path, "new skill").unwrap();
    assert_eq!(state(&f).await, State::Suspended);
    file_change(&path, "new skill", "old skill").unwrap();
    std::fs::write(&path, "old skill").unwrap();
    assert_eq!(f.card(f.payload()).await.status, ApprovalStatus::Pending);
}

#[tokio::test]
async fn owner_deactivated_suspends() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let db = duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap();
    db.set_user_status(&f.owner, duduclaw_auth::UserStatus::Suspended).unwrap();
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
    db.set_user_status(&f.owner, duduclaw_auth::UserStatus::Active).unwrap();
    let conn = f.broker.store.conn.lock().await;
    assert!(!super::super::accepts(&conn, &rec));
}

#[tokio::test]
async fn global_off_suspends_all() {
    let f = Fixture::new(2).await;
    {
        let mut second = f.grant(2);
        second.grant_id = "grant-2".into();
        second.tool = crate::approval::standing_send::Tool::MailSend;
        let mut conn = f.broker.store.conn.lock().await;
        let tx = crate::approval::begin_live_write(&mut conn).unwrap();
        store::create(&tx, &second).unwrap();
        crate::approval::commit_live_write(tx).unwrap();
    }
    let path = f.home.path().join("config.toml");
    let before = std::fs::read_to_string(&path).unwrap();
    let after = before.replace("enabled=true", "enabled=false");
    file_change(&path, &before, &after).unwrap();
    std::fs::write(&path, after).unwrap();
    assert_eq!(state(&f).await, State::Suspended);
    {
        let conn = f.broker.store.conn.lock().await;
        assert_eq!(store::get(&conn, "grant-2").unwrap().unwrap().state, State::Suspended);
    }
    std::fs::write(&path, before).unwrap();
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
}

#[tokio::test]
async fn credential_epoch_change_refuses_consumption_durably() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let db = duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap();
    let before = db.get_user(&f.owner).unwrap().unwrap().credential_epoch;
    // Legacy accounts at epoch zero keep zero on password changes. Exercise
    // an actual credential-epoch change, independent of MFA enrollment state.
    rusqlite::Connection::open(f.home.path().join("users.db")).unwrap().execute(
        "UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&f.owner]).unwrap();
    assert_eq!(db.get_user(&f.owner).unwrap().unwrap().credential_epoch, before + 1);
    let grant = ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload);
    assert!(verify_and_consume(&f.broker, &rec.id, &grant).await.is_err());
    // The consumer's transaction can roll back, but the journal cannot.
    let conn = journal(f.home.path(), false).unwrap();
    assert_eq!(conn.query_row("SELECT count(*) FROM invalidations WHERE grant_id='grant-1'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
}

#[tokio::test]
async fn access_loss_and_employee_change_suspend() {
    let f = Fixture::new(2).await;
    let db = duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap();
    db.unbind_agent(&f.owner, &f.agent).unwrap();
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
    db.bind_agent(&f.owner, &f.agent, duduclaw_auth::AccessLevel::Operator).unwrap();
    assert_eq!(f.card(f.payload()).await.status, ApprovalStatus::Pending);

    let f = Fixture::new(2).await;
    std::fs::remove_file(f.home.path().join("agents").join(&f.agent).join("agent.toml")).unwrap();
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
}

#[tokio::test]
async fn deleted_source_refuses_already_created_card() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let cron = crate::cron_store::CronStore::open(f.home.path()).unwrap();
    cron.delete(&f.source.id).await.unwrap();
    assert_eq!(state(&f).await, State::Suspended);
    let conn = f.broker.store.conn.lock().await;
    assert!(!super::super::accepts(&conn, &rec));
}

#[tokio::test]
async fn unreadable_invalidation_state_fails_closed() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    let path = crate::fs_safe::sqlite::database_path(f.home.path(), JOURNAL);
    std::fs::remove_file(&path).unwrap();
    let conn = f.broker.store.conn.lock().await;
    assert!(!super::super::accepts(&conn, &rec));
    assert!(refresh(&conn, f.home.path()).is_err());
    assert!(!path.exists());
}

#[tokio::test]
async fn recipient_edit_is_a_durable_fence_and_audited() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    invalidate(f.home.path(), "cron", &f.source.id, "收件人名單已編輯").unwrap();
    invalidate(f.home.path(), "cron", &f.source.id, "收件人名單已編輯").unwrap();
    assert_eq!(state(&f).await, State::Suspended);
    let conn = journal(f.home.path(), false).unwrap();
    let reason: String = conn.query_row("SELECT reason FROM invalidations WHERE grant_id='grant-1'", [], |r| r.get(0)).unwrap();
    assert_eq!(reason, "收件人名單已編輯");
    let conn = f.broker.store.conn.lock().await;
    assert!(!super::super::accepts(&conn, &rec));
}

#[tokio::test]
async fn expiry_is_persisted_and_terminal() {
    let f = Fixture::new(2).await;
    let mut expired = f.grant(2);
    expired.grant_id = "expired-grant".into();
    expired.created_at = Utc::now() - chrono::Duration::days(2);
    expired.expires_at = Utc::now() - chrono::Duration::days(1);
    let mut conn = f.broker.store.conn.lock().await;
    let tx = crate::approval::begin_live_write(&mut conn).unwrap();
    store::revoke(&tx, "grant-1", 1, &f.owner, "replace", Utc::now()).unwrap();
    store::create(&tx, &expired).unwrap();
    crate::approval::commit_live_write(tx).unwrap();
    refresh(&conn, f.home.path()).unwrap();
    assert_eq!(store::get(&conn, &expired.grant_id).unwrap().unwrap().state, State::Expired);
    assert!(conn.execute("UPDATE standing_send_grants SET state='active' WHERE grant_id=?1", [&expired.grant_id]).is_err());
}

#[tokio::test]
async fn disable_after_consumption_refuses_native_send() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    verify_and_consume(&f.broker, &rec.id, &ActionGrant::build(&f.agent, "gmail_send_draft", &rec.payload)).await.unwrap();
    invalidate(f.home.path(), "all", "*", "總開關已關閉").unwrap();
    assert!(crate::approval::standing_send::matcher::recheck_consumed(&f.broker, &rec.id).await.is_err());
}

#[tokio::test]
async fn invalidation_notifies_owner_and_retains_audit() {
    let f = Fixture::new(2).await;
    invalidate(f.home.path(), "owner", &f.owner, "存取權已變更").unwrap();
    deliver_pending(f.home.path()).await.unwrap();
    let notices = crate::notify_push::person_notice_test::take(f.home.path());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, f.owner);
    assert!(notices[0].1.contains("已暫停"));
    assert!(notices[0].1.contains("我的連線"));
    let conn = journal(f.home.path(), false).unwrap();
    assert_eq!(conn.query_row("SELECT count(*) FROM events WHERE notified=1", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    let details: String = conn.query_row("SELECT details FROM events WHERE grant_id='grant-1'", [], |r| r.get(0)).unwrap();
    let details: serde_json::Value = serde_json::from_str(&details).unwrap();
    for field in ["grant_id", "owner", "agent", "tool", "source", "by", "reason"] { assert!(!details[field].is_null()); }
    let audit = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("standing_send_grant_suspended"));
    assert!(conn.execute("DELETE FROM events", []).is_err());
    assert!(conn.execute("UPDATE invalidations SET reason='changed'", []).is_err());
}

#[tokio::test]
async fn live_source_drift_suspends_without_trusting_old_receipt() {
    let f = Fixture::new(2).await;
    let rec = f.card(f.payload()).await;
    // Simulate a writer outside the gateway; the immutable run receipt still
    // describes the old source, so consumption must read the current row too.
    let conn = Connection::open(f.home.path().join("cron_tasks.db")).unwrap();
    conn.execute("UPDATE cron_tasks SET task='changed' WHERE id=?1", [&f.source.id]).unwrap();
    let conn = f.broker.store.conn.lock().await;
    assert!(!super::super::accepts(&conn, &rec));
    assert_eq!(store::get(&conn, "grant-1").unwrap().unwrap().state, State::Suspended);
}

#[tokio::test]
async fn policy_change_and_malformed_settings_suspend() {
    let f = Fixture::new(2).await;
    let path = f.home.path().join("agents").join(&f.agent).join("CONTRACT.toml");
    std::fs::write(path, "[changed]\nenabled=true\n").unwrap();
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
    let f = Fixture::new(2).await;
    std::fs::write(f.home.path().join("config.toml"), "[invalid").unwrap();
    refresh_fixture(&f).await;
    assert_eq!(state(&f).await, State::Suspended);
}
