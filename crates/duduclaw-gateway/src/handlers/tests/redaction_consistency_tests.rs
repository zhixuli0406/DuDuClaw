//! 195-P5: dedicated consent, live Admin identity, and generic-write refusals.
use super::*;
use duduclaw_redaction::config::{ConsistencyConfig, ConsistencyScope};

async fn fixture() -> (tempfile::TempDir, MethodHandler, Arc<UserDb>, UserContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled=true\nprofiles=['general']\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("consistency@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
    let ctx = db.live_user_context(&user.id).unwrap().unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"consistency-test-secret-1234567890"))).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    (home, handler, db, ctx)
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
    let (home, h, _db, ctx) = fixture().await;
    let get = payload(h.handle("redaction.consistency.get", json!({}), &ctx).await);
    assert_eq!(get["effective_scope"], "employee");
    assert!(get["risk_notice"].as_str().unwrap().contains("跨員工"));
    let mut set = json!({"expected_hash":get["hash"], "scope":"organization", "categories":["EMAIL"]});
    denied(h.handle("redaction.consistency.set", set.clone(), &ctx).await);
    assert!(!home.path().join("redaction/org/token.key").exists());
    set["acknowledge_risk"] = true.into();
    let saved = payload(h.handle("redaction.consistency.set", set.clone(), &ctx).await);
    assert_eq!(saved["applied"], true);
    let cfg = current(home.path());
    assert_eq!(cfg.effective_scope(), ConsistencyScope::Organization);
    assert_eq!(cfg.organization_ack.unwrap().by, ctx.user_id);
    assert!(home.path().join("redaction/org/token.key").is_file());
    denied(h.handle("redaction.consistency.set", set, &ctx).await);
    std::fs::remove_file(home.path().join("redaction/org/token.key")).unwrap();
    denied(h.handle("redaction.consistency.set", json!({
        "expected_hash":saved["hash"], "scope":"organization", "categories":["EMAIL","TW_MOBILE"],
        "acknowledge_risk":true
    }), &ctx).await);
    assert!(!home.path().join("redaction/org/token.key").exists());
    let narrowed = payload(h.handle("redaction.consistency.set", json!({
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
    let get = payload(h.handle("redaction.consistency.get", json!({}), &ctx).await);
    let set = json!({"expected_hash":get["hash"],"scope":"organization","categories":["EMAIL"],"acknowledge_risk":true});
    let member = db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
    let member_ctx = db.live_user_context(&member.id).unwrap().unwrap();
    for method in ["redaction.consistency.get", "redaction.consistency.set"] {
        denied(h.handle(method, set.clone(), &member_ctx).await);
    }
    let mut forged_role = member_ctx.clone();
    forged_role.role = UserRole::Admin;
    denied(h.handle_redaction_consistency("redaction.consistency.set", set.clone(), &forged_role).await);
    for (field, value) in [("organization_ack", json!({"by":"someone","at":"2026-12-02T00:00:00Z"})),
        ("categories", json!(["email"])), ("scope", json!("tenant")), ("categories", json!(vec!["EMAIL"; 33]))] {
        let mut invalid = set.clone(); invalid[field] = value;
        denied(h.handle("redaction.consistency.set", invalid, &ctx).await);
    }
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    std::fs::create_dir_all(home.path().join("redaction/org")).unwrap();
    std::fs::write(home.path().join("redaction/org/token.key"), b"corrupt").unwrap();
    denied(h.handle("redaction.consistency.set", set, &ctx).await);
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
