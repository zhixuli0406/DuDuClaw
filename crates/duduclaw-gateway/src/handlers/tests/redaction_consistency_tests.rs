//! 195-P7: dedicated consent, live Admin identity, and generic-write refusals.
use super::*;
use duduclaw_redaction::config::{ConsistencyConfig, ConsistencyScope};
use sha2::{Digest, Sha256};

const SESSION: &str = "19500000-0000-4000-8000-000000000001";
const CSRF: [u8; 32] = [7; 32];

async fn fixture() -> (tempfile::TempDir, MethodHandler, Arc<UserDb>, UserContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled=true\nprofiles=['general']\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("consistency@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    raw.execute("INSERT INTO mfa_credentials(user_id,secret_enc,last_step) VALUES(?1,'test-only-unusable-secret',0)", [&user.id]).unwrap();
    let ctx = db.live_user_context(&user.id).unwrap().unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"consistency-test-secret-1234567890"))).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    raw.execute("INSERT INTO migration_dashboard_proofs(user_id,session_hash,epoch,verified_at,csrf)
        VALUES(?1,?2,?3,?4,?5)", rusqlite::params![ctx.user_id, format!("{:x}", Sha256::digest(SESSION.as_bytes())),
        ctx.credential_epoch, Utc::now().timestamp(), CSRF.as_slice()]).unwrap();
    (home, handler, db, ctx)
}

async fn raw_call(h: &MethodHandler, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
    crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), SESSION.into())),
        h.handle(method, params, ctx)).await
}
async fn call(h: &MethodHandler, method: &str, mut params: Value, ctx: &UserContext) -> WsFrame {
    if method == "redaction.consistency.set" { params["step_up_csrf"] = json!(CSRF.to_vec()); }
    raw_call(h, method, params, ctx).await
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}
fn denied(frame: WsFrame) {
    assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
}
fn current(home: &Path) -> ConsistencyConfig {
    let root: toml::Table = std::fs::read_to_string(home.join("config.toml")).unwrap().parse().unwrap();
    root["redaction"]["consistency"].clone().try_into().unwrap()
}

#[tokio::test]
async fn redaction_consistency_admin_ack_cas_and_hot_reload() {
    let (home, h, db, ctx) = fixture().await;
    let get = payload(call(&h,"redaction.consistency.get", json!({}), &ctx).await);
    assert_eq!(get["effective_scope"], "employee");
    assert!(get["risk_notice"].as_str().unwrap().contains("跨員工"));
    let mut set = json!({"expected_hash":get["hash"], "scope":"organization", "categories":["EMAIL"]});
    denied(call(&h,"redaction.consistency.set", set.clone(), &ctx).await);
    assert!(!home.path().join("redaction/org/token.key").exists());
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    for ack in [json!(true), json!("我了解"), json!(""), json!(null)] {
        set["acknowledge_risk"] = ack;
        denied(call(&h,"redaction.consistency.set", set.clone(), &ctx).await);
        assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), before);
    }
    set["acknowledge_risk"] = get["risk_notice"].clone();
    let saved = payload(call(&h,"redaction.consistency.set", set.clone(), &ctx).await);
    assert_eq!(saved["applied"], true);
    let cfg = current(home.path());
    assert_eq!(cfg.effective_scope(), ConsistencyScope::Organization);
    assert_eq!(cfg.organization_ack.unwrap().by, ctx.user_id);
    assert!(home.path().join("redaction/org/token.key").is_file());
    let rows = db.query_audit_log(Some(&ctx.user_id), Some("consistency_changed"), 10).unwrap();
    assert_eq!(rows.len(), 1);
    let detail: Value = serde_json::from_str(rows[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["by"], ctx.user_id);
    assert_eq!(detail["before"], Value::Null);
    assert_eq!(detail["after"]["scope"], "organization");
    assert_eq!(detail["after"]["organization_ack"]["by"], ctx.user_id);
    let audit = std::fs::read_to_string(home.path().join("redaction/audit.jsonl")).unwrap();
    assert!(audit.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|row| row["event"] == "consistency_changed" && row["after"] == detail["after"]));
    denied(call(&h,"redaction.consistency.set", set, &ctx).await);
    std::fs::remove_file(home.path().join("redaction/org/token.key")).unwrap();
    denied(call(&h,"redaction.consistency.set", json!({
        "expected_hash":saved["hash"], "scope":"organization", "categories":["EMAIL","TW_MOBILE"],
        "acknowledge_risk":get["risk_notice"]
    }), &ctx).await);
    assert!(!home.path().join("redaction/org/token.key").exists());
    let narrowed = payload(call(&h,"redaction.consistency.set", json!({
        "expected_hash":saved["hash"], "scope":"employee", "categories":[]
    }), &ctx).await);
    assert_eq!(narrowed["applied"], true);
    assert_eq!(current(home.path()).effective_scope(), ConsistencyScope::Employee);
    assert!(current(home.path()).organization_ack.is_none());
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.lines().filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .any(|v| v["event_type"] == "redaction_consistency_changed"));
}

#[tokio::test]
async fn redaction_consistency_rejects_nonadmin_forged_ack_invalid_config_and_key() {
    let (home, h, db, ctx) = fixture().await;
    let get = payload(call(&h,"redaction.consistency.get", json!({}), &ctx).await);
    let set = json!({"expected_hash":get["hash"],"scope":"organization","categories":["EMAIL"],"acknowledge_risk":get["risk_notice"]});
    let member = db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
    let member_ctx = db.live_user_context(&member.id).unwrap().unwrap();
    for method in ["redaction.consistency.get", "redaction.consistency.set"] {
        denied(call(&h,method, set.clone(), &member_ctx).await);
    }
    let mut forged_role = member_ctx.clone();
    forged_role.role = UserRole::Admin;
    denied(h.handle_redaction_consistency("redaction.consistency.set", set.clone(), &forged_role).await);
    for (field, value) in [("organization_ack", json!({"by":"someone","at":"2026-12-02T00:00:00Z"})),
        ("categories", json!(["email"])), ("scope", json!("tenant")), ("categories", json!(vec!["EMAIL"; 33]))] {
        let mut invalid = set.clone(); invalid[field] = value;
        denied(call(&h,"redaction.consistency.set", invalid, &ctx).await);
    }
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    std::fs::create_dir_all(home.path().join("redaction/org")).unwrap();
    std::fs::write(home.path().join("redaction/org/token.key"), b"corrupt").unwrap();
    denied(call(&h,"redaction.consistency.set", set, &ctx).await);
    assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), before);
    assert_eq!(std::fs::read(home.path().join("redaction/org/token.key")).unwrap(), b"corrupt");
}

#[tokio::test]
async fn redaction_consistency_generic_rpc_writers_refuse_all_patch_shapes() {
    let (home, h, _db, ctx) = fixture().await;
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    for params in [json!({"redaction.consistency.scope":"organization"}),
        json!({"redaction":{"consistency":{}}}), json!({"redaction.consistency":null}),
        json!({"redaction":{"consistency.organization_ack":{"by":"admin"}}})] {
        denied(h.handle_system_update_config(params.clone(), &ctx).await);
        denied(h.handle_redaction_update(params).await);
    }
    for params in [json!({"consistency":null}), json!({"consistency.scope":"employee"}),
        json!({"enabled":false,"consistency":{"scope":"organization"}})] {
        denied(h.handle_redaction_update(params).await);
    }
    assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), before);
}

#[test]
fn redaction_consistency_boot_invalid_policy_poisoned_unacknowledged_narrowed() {
    use crate::redaction_integration::{BootOutcome, classify_redaction_boot};
    for invalid in ["scope='unknown'", "categories=['email']", "categories=true", "unknown=true"] {
        let text = format!("[redaction]\nenabled=true\n[redaction.consistency]\n{invalid}");
        assert!(matches!(classify_redaction_boot(Some(&text)), BootOutcome::Poisoned(_)), "{invalid}");
    }
    for ack in ["", "organization_ack={by='admin',at='invalid'}", "organization_ack=true"] {
        let text = format!("[redaction]\nenabled=true\n[redaction.consistency]\nscope='organization'\n{ack}");
        let BootOutcome::Enabled(config) = classify_redaction_boot(Some(&text)) else { panic!("expected narrowed config"); };
        assert_eq!(config.consistency.effective_scope(), ConsistencyScope::Employee);
    }
}

#[test]
fn redaction_consistency_query_settings_fixed_allowlist_and_round_trip() {
    use duduclaw_redaction::egress::USER_SUPPLIED_RESTORE_TOOLS;
    for tool in USER_SUPPLIED_RESTORE_TOOLS {
        for form in ["original", "normalized"] {
            let mut table = toml::Table::new();
            apply_redaction_to_table(&mut table, &json!({"tool_egress": {
                (*tool): {"restore_args":"user_supplied", "restore_form":form, "audit_reveal":false}
            }})).unwrap();
            let config: duduclaw_redaction::RedactionConfig = table["redaction"].clone().try_into().unwrap();
            config.validate().unwrap();
            let wire = redaction_table_to_response(&table);
            assert_eq!(wire["tool_egress"][*tool]["restore_args"], "user_supplied");
            assert_eq!(wire["tool_egress"][*tool]["restore_form"], form);
        }
    }
    for tool in ["db_delete", "db_select_evil", "duduclaw.db_select", "server.db_select", "*", "DB_SELECT", " db_select "] {
        let mut table = toml::Table::new();
        assert!(apply_redaction_to_table(&mut table, &json!({"tool_egress": {
            (tool): {"restore_args":"user_supplied"}
        }})).is_err(), "{tool}");
    }
    for rule in [json!({"restore_args":"unknown"}), json!({"restore_args":null}),
        json!({"restore_args":true}), json!({"restore_form":"unknown"}),
        json!({"restore_form":null}), json!({"audit_reveal":"false"}),
        json!({"restore_args":"user_supplied", "allowed_tools":["anything"]})] {
        assert!(apply_redaction_to_table(&mut toml::Table::new(),
            &json!({"tool_egress":{"db_select":rule}})).is_err(), "{rule}");
    }
}

#[tokio::test]
async fn redaction_consistency_audit_failure_does_not_publish() {
    let (home, h, db, ctx) = fixture().await;
    let get = payload(call(&h,"redaction.consistency.get", json!({}), &ctx).await);
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_consistency_audit BEFORE INSERT ON auth_audit_log BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END;").unwrap();
    denied(call(&h,"redaction.consistency.set", json!({
        "expected_hash":get["hash"], "scope":"employee", "categories":["EMAIL"]
    }), &ctx).await);
    assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), before);
    assert!(db.query_audit_log(None, Some("consistency_changed"), 10).unwrap().is_empty());
}

#[test]
fn redaction_consistency_scope_and_role_tables_enumerate_admin() {
    for method in ["redaction.consistency.get", "redaction.consistency.set"] {
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        assert_eq!(duduclaw_core::mcp_tool_scope::tool_requires_scope(method),
            Some(duduclaw_core::mcp_tool_scope::Scope::Admin));
    }
}

#[tokio::test]
async fn consistency_set_requires_current_session_bound_step_up() {
    let (home, h, _db, ctx) = fixture().await;
    let get = payload(call(&h, "redaction.consistency.get", json!({}), &ctx).await);
    let params = json!({"expected_hash":get["hash"], "scope":"employee", "categories":["EMAIL"]});
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    denied(raw_call(&h, "redaction.consistency.set", params.clone(), &ctx).await);
    let mut invalid = params.clone();
    invalid["step_up_csrf"] = json!([8u8; 32].to_vec());
    denied(raw_call(&h, "redaction.consistency.set", invalid, &ctx).await);
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    raw.execute("UPDATE migration_dashboard_proofs SET verified_at=?1", [Utc::now().timestamp()-301]).unwrap();
    denied(call(&h, "redaction.consistency.set", params.clone(), &ctx).await);
    assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), before);
    raw.execute("UPDATE migration_dashboard_proofs SET verified_at=?1", [Utc::now().timestamp()]).unwrap();
    let mut valid = params.clone(); valid["step_up_csrf"] = json!(CSRF.to_vec());
    denied(crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), "other-session".into())),
        h.handle("redaction.consistency.set", valid, &ctx)).await);
    assert_eq!(payload(call(&h, "redaction.consistency.set", params, &ctx).await)["applied"], true);
}

#[tokio::test]
async fn consistency_set_reloads_proof_before_commit() {
    let (home, h, _db, ctx) = fixture().await;
    let get = payload(call(&h, "redaction.consistency.get", json!({}), &ctx).await);
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    // Expire a previously valid proof during the locked pre-commit work.
    raw.execute_batch("CREATE TRIGGER expire_consistency_proof AFTER INSERT ON auth_audit_log
        WHEN NEW.action='consistency_changed' BEGIN UPDATE migration_dashboard_proofs SET verified_at=0; END;").unwrap();
    denied(call(&h, "redaction.consistency.set", json!({"expected_hash":get["hash"],
        "scope":"employee", "categories":["EMAIL"]}), &ctx).await);
    assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), before);
}
