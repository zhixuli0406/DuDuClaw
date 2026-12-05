use super::*;
use std::sync::Arc;

fn fixture() -> (tempfile::TempDir, Arc<UserDb>, UserContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"),
        "# preserve\n[approval]\nskill_ttl_days=7 # sibling\n[channels]\ntelegram_bot_token='secret-canary'\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("admin@example.test", "Admin", "password-test", UserRole::Admin).unwrap();
    let ctx = db.live_user_context(&user.id).unwrap().unwrap();
    (home, db, ctx)
}

fn params(home: &Path, policy: Value, ack: bool) -> Value {
    json!({"expected_hash": config_commit::content_hash(&std::fs::read_to_string(home.join("config.toml")).unwrap()),
        "policy": policy, "acknowledge_risk": ack})
}

fn write(home: &Path, db: &UserDb, ctx: &UserContext, policy: Value, ack: bool) -> Result<Value, String> {
    set(home, db, ctx, request(params(home, policy, ack))?)
}

fn audits(home: &Path) -> Vec<Value> {
    std::fs::read_to_string(home.join("security_audit.jsonl")).unwrap().lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["event_type"] == "approval_confirm_policy_changed").collect()
}

#[test]
fn loosen_requires_ack() {
    let (home, db, ctx) = fixture();
    write(home.path(), &db, &ctx, json!({"mail_external":"approver"}), false).unwrap();
    let original = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    for policy in [json!({"mail_external":"owner"}), json!({}),
        json!({"mail_external":"approver", "agents":{"alice":{"mail_external":"owner"}}})] {
        assert!(write(home.path(), &db, &ctx, policy, false).is_err());
        assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), original);
    }
    write(home.path(), &db, &ctx, json!({"mail_external":"owner"}), true).unwrap();
    let cfg = confirm_policy::load(home.path());
    assert_eq!(cfg.loosened_ack.as_ref().unwrap().by, ctx.user_id);
    assert_eq!(cfg.mode("alice", Category::MailExternal), ConfirmMode::Owner);
}

#[test]
fn tighten_without_ack() {
    let (home, db, ctx) = fixture();
    let result = write(home.path(), &db, &ctx, json!({"mail_external":"approver"}), false).unwrap();
    let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert_eq!(result["hash"], config_commit::content_hash(&text));
    assert!(text.contains("# preserve") && text.contains("# sibling"));
    let cfg = confirm_policy::load(home.path());
    assert_eq!(cfg.mode("alice", Category::MailExternal), ConfirmMode::Approver);
    assert!(cfg.loosened_ack.is_none());
    let view = get(home.path());
    assert_eq!(view["policy"]["mail_internal"], "owner");
    assert_eq!(view["effective"]["mail_external"], "approver");
    assert!(!view.to_string().contains("secret-canary"));
}

#[test]
fn inherited_relaxation_and_domain_changes_require_ack() {
    let (home, db, ctx) = fixture();
    write(home.path(), &db, &ctx, json!({"agents":{"alice":{"mail_external":"approver"}}}), false).unwrap();
    assert!(write(home.path(), &db, &ctx, json!({}), false).is_err());
    write(home.path(), &db, &ctx, json!({"mail_external":"approver", "mail_internal":"owner"}), false).unwrap();
    assert!(write(home.path(), &db, &ctx, json!({"mail_external":"approver", "internal_domains":["example.com"]}), false).is_err());
    write(home.path(), &db, &ctx, json!({"mail_external":"approver", "internal_domains":["example.com"]}), true).unwrap();
    // Moving those recipients back to the stricter external category is narrowing.
    write(home.path(), &db, &ctx, json!({"mail_external":"approver"}), false).unwrap();
}

#[test]
fn masked_relaxation_still_requires_ack() {
    let (home, db, ctx) = fixture();
    std::fs::write(home.path().join("config.toml"),
        "[security]\nmail_requester_approval=false\n[approval.confirm_policy]\nmail_external='approver'\n").unwrap();
    assert!(write(home.path(), &db, &ctx, json!({}), false).is_err());
    write(home.path(), &db, &ctx, json!({}), true).unwrap();
    let view = get(home.path());
    assert_eq!(view["policy"]["mail_external"], "owner");
    assert_eq!(view["effective"]["mail_external"], "approver");
    assert_eq!(view["mail_requester_approval"], false);
}

#[test]
fn raw_editor_cannot_write_confirm_policy() {
    let (home, _, _) = fixture();
    let path = home.path().join("config.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    for suffix in ["[approval.confirm_policy]\nmail_external='owner'\n",
        "[approval.confirm_policy.agents.alice]\nmail_external='owner'\n"] {
        assert!(config_commit::commit_text_locked(&path, &config_commit::content_hash(&original),
            &format!("{original}\n{suffix}")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
}

#[test]
fn audit_before_after() {
    let (home, db, ctx) = fixture();
    write(home.path(), &db, &ctx, json!({"odoo_message":"owner"}), true).unwrap();
    let rows = audits(home.path());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["details"]["phase"], "intent");
    assert_eq!(rows[1]["details"]["phase"], "committed");
    assert_eq!(rows[0]["details"]["change_id"], rows[1]["details"]["change_id"]);
    for row in rows {
        assert_eq!(row["details"]["by"], ctx.user_id);
        assert_eq!(row["details"]["before"]["odoo_message"], "approver");
        assert_eq!(row["details"]["after"]["odoo_message"], "owner");
        assert_eq!(row["details"]["acknowledged"], true);
        assert!(!row.to_string().contains("secret-canary"));
    }
}

#[test]
fn invalid_policy_repairs_require_ack_and_unreadable_fails_closed() {
    let (home, db, ctx) = fixture();
    let path = home.path().join("config.toml");
    std::fs::write(&path, "[approval.confirm_policy]\nunknown='owner'\n").unwrap();
    let view = get(home.path());
    assert_eq!(view["readable"], false);
    assert!(view["hash"].is_string());
    for key in ["mail_external", "mail_internal", "chat_on_behalf", "odoo_message"] {
        assert_eq!(view["effective"][key], "approver");
    }
    assert!(write(home.path(), &db, &ctx, json!({}), false).is_err());
    write(home.path(), &db, &ctx, json!({}), true).unwrap();
    assert_eq!(get(home.path())["readable"], true);
    std::fs::write(&path, "[broken").unwrap();
    assert!(write(home.path(), &db, &ctx, json!({}), true).is_err());
    assert!(get(home.path())["hash"].is_null());
    std::fs::remove_file(&path).unwrap();
    assert_eq!(get(home.path())["readable"], false);
    assert!(set(home.path(), &db, &ctx, request(json!({"expected_hash":"", "policy":{}})).unwrap()).is_err());
}

#[test]
fn unknown_keys_fixed_categories_and_forged_ack_refused() {
    let (home, db, ctx) = fixture();
    for policy in [json!({"unknown":"owner"}), json!({"drive_write":"owner"}),
        json!({"external_api":"owner"}), json!({"delete":"owner"}), json!({"purchase":"owner"}),
        json!({"agents":{"alice":{"delete":"owner"}}}), json!({"agents":{"../alice":{}}}),
        json!({"agents":{"alice":{"unknown":"owner"}}}), json!({"mail_external":"invalid"}),
        json!({"loosened_ack":{"by":"forged", "at":"2026-12-02T00:00:00Z"}}),
        json!({"internal_domains":["https://example.com"]}), json!({"mail_external":null})] {
        assert!(write(home.path(), &db, &ctx, policy.clone(), true).is_err(), "{policy}");
    }
    for value in [json!({"policy":{}}), json!({"expected_hash":"", "policy":{}, "extra":true}),
        json!({"expected_hash":"", "policy":{}, "acknowledge_risk":"true"})] {
        assert!(request(value).is_err());
    }
}

#[test]
fn internal_domains_are_normalized_before_publication() {
    let (home, db, ctx) = fixture();
    write(home.path(), &db, &ctx, json!({"internal_domains":["EXAMPLE.com.", "bücher.example"]}), false).unwrap();
    assert_eq!(get(home.path())["policy"]["internal_domains"], json!(["example.com", "xn--bcher-kva.example"]));
    let saved: toml::Table = std::fs::read_to_string(home.path().join("config.toml")).unwrap().parse().unwrap();
    assert_eq!(saved["approval"]["confirm_policy"]["internal_domains"].as_array().unwrap(),
        &vec![toml::Value::String("example.com".into()), toml::Value::String("xn--bcher-kva.example".into())]);
}

#[test]
fn stale_hash_audit_failure_and_unrelated_writes_refused() {
    let (home, db, ctx) = fixture();
    let path = home.path().join("config.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    let req = request(params(home.path(), json!({}), false)).unwrap();
    std::fs::write(&path, format!("{original}\n# concurrent\n")).unwrap();
    assert!(set(home.path(), &db, &ctx, req).is_err());
    let current = std::fs::read_to_string(&path).unwrap();
    let mut table: toml::Table = current.parse().unwrap();
    table.insert("unrelated".into(), toml::Value::Boolean(true));
    assert!(config_commit::commit_confirm_policy_table(home.path(), &config_commit::content_hash(&current),
        &table, |_| panic!("scope guard must refuse first")).is_err());
    std::fs::create_dir(home.path().join("security_audit.jsonl")).unwrap();
    assert!(write(home.path(), &db, &ctx, json!({"odoo_message":"owner"}), true).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), current);
}

#[tokio::test]
async fn only_live_admin_dashboard_sessions_can_read_or_write() {
    let (home, db, ctx) = fixture();
    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    handler.set_user_db(db.clone(), Arc::new(duduclaw_auth::JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
    for method in ["approvals.confirm_policy.get", "approvals.confirm_policy.set", "approvals.confirm_policy.future"] {
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        assert!(super::super::member_contract::member_key_method(method).is_none());
    }
    for method in ["approvals.confirm_policy.get", "approvals.confirm_policy.set"] {
        let value = if method.ends_with(".get") { json!({}) } else { params(home.path(), json!({}), false) };
        assert!(!matches!(handler.handle_confirm_policy_rpc(method, value.clone(), &ctx).await, WsFrame::Response { ok: true, .. }));
        for role in [UserRole::Employee, UserRole::Manager] {
            // Dispatch reloads roles from users.db, not from the supplied context.
            let user = db.create_user(&format!("{method}-{role}@example.test"), "Non-admin", "password-test", role).unwrap();
            let mut denied = db.live_user_context(&user.id).unwrap().unwrap();
            denied.role = UserRole::Admin; // A forged/stale role must not elevate the live account.
            let frame = crate::google_personal::DASHBOARD_SESSION.scope(Some((user.id.clone(), "00000000-0000-4000-8000-000000000001".into())),
                handler.handle(method, value.clone(), &denied)).await;
            assert!(!matches!(frame, WsFrame::Response { ok: true, .. }));
        }
        let mut stale = ctx.clone(); stale.credential_epoch += 1;
        let frame = crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), "00000000-0000-4000-8000-000000000001".into())),
            handler.handle(method, value.clone(), &stale)).await;
        assert!(!matches!(frame, WsFrame::Response { ok: true, .. }));
        let mut key = ctx.clone(); key.member_key_id = Some("key".into());
        assert!(require_session(&key).is_err());
    }
    let frame = crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), "00000000-0000-4000-8000-000000000001".into())),
        handler.handle("approvals.confirm_policy.get", json!({}), &ctx)).await;
    assert!(matches!(frame, WsFrame::Response { ok: true, .. }));
    let frame = crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), "00000000-0000-4000-8000-000000000001".into())),
        handler.handle("approvals.confirm_policy.set", params(home.path(), json!({"mail_external":"approver"}), false), &ctx)).await;
    assert!(matches!(frame, WsFrame::Response { ok: true, .. }));
    let frame = crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), "00000000-0000-4000-8000-000000000001".into())),
        handler.handle("approvals.confirm_policy.future", json!({}), &ctx)).await;
    assert!(!matches!(frame, WsFrame::Response { ok: true, .. }));
    db.update_user(&ctx.user_id, None, Some(UserRole::Employee), None).unwrap();
    let frame = crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), "00000000-0000-4000-8000-000000000001".into())),
        handler.handle_confirm_policy_rpc("approvals.confirm_policy.get", json!({}), &ctx)).await;
    assert!(!matches!(frame, WsFrame::Response { ok: true, .. }));
}

#[test]
fn dedicated_writer_rechecks_admin_under_lock() {
    let (home, db, ctx) = fixture();
    let (text, mut table) = read(home.path()).unwrap();
    let value: toml::Value = "mail_external='approver'".parse().unwrap();
    config_commit::table_at_mut(&mut table, &["approval"]).unwrap().insert("confirm_policy".into(), value);
    db.update_user(&ctx.user_id, None, Some(UserRole::Employee), None).unwrap();
    assert!(config_commit::commit_confirm_policy_table(home.path(), &config_commit::content_hash(&text),
        &table, |_| require_live(&db, &ctx)).is_err());
    assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), text);
    assert!(config_commit::commit_confirm_policy_table(home.path(), "stale", &table,
        |_| panic!("CAS must refuse before the guard")).is_err());
}
