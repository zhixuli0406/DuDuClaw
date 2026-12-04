//! 195-P10: Admin-only canary controls, summary and audited acknowledgment.
use super::*;

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}
fn denied(frame: WsFrame) {
    assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
}

#[tokio::test]
async fn redaction_status_admin_controls_summary_and_live_identity() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled=true\nprofiles=['general']\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("checks@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
    let admin = db.live_user_context(&user.id).unwrap().unwrap();
    let member = db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
    let member = db.live_user_context(&member.id).unwrap().unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"model-checks-test-secret-1234567890"))).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    for method in ["redaction.canaries.list", "redaction.canaries.set", "redaction.canaries.acknowledge", "redaction.model_checks.summary"] {
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        denied(handler.handle(method, json!({}), &member).await);
        let mut forged = member.clone();
        forged.role = UserRole::Admin;
        denied(handler.handle_redaction_model_checks(method, json!({}), &forged).await);
    }
    payload(handler.handle("redaction.canaries.set", json!({"values":["fake-canary"]}), &admin).await);
    let metadata = payload(handler.handle("redaction.canaries.list", json!({}), &admin).await);
    use sha2::{Digest, Sha256};
    assert_eq!(metadata, json!({"count":1,"ids":[hex::encode(Sha256::digest(b"fake-canary"))]}));
    assert!(metadata.get("values").is_none());
    assert!(!metadata.to_string().contains("fake-canary"));
    denied(handler.handle("redaction.canaries.set", json!({"values":["bad"]}), &admin).await);
    let cfg: duduclaw_redaction::RedactionConfig = toml::from_str("enabled=true\nprofiles=['general']").unwrap();
    let manager = Arc::new(duduclaw_redaction::RedactionManager::open(cfg,
        duduclaw_redaction::ManagerPaths::under_home(home.path())).unwrap());
    handler.swap_redaction_manager(Some(manager.clone())).await;
    assert_eq!(crate::redaction_sources::redact_text(Some(&manager), "a", Some("s"), "fake-canary",
        &duduclaw_redaction::Source::UserChannelInput { channel_id: "webchat".into(), authority: None }).unwrap(),
        duduclaw_redaction::model_bound::WITHHELD_PLACEHOLDER);
    let summary = payload(handler.handle("redaction.model_checks.summary", json!({}), &admin).await);
    assert_eq!(summary["last_24_hours"]["canary"], 1);
    assert_eq!(summary["banner"]["active"], false);
    // User input is withheld locally. Only tool-result canaries create the
    // global incident that an administrator can acknowledge.
    assert!(crate::redaction_sources::redact_text(Some(&manager), "a", Some("s"), "fake-canary",
        &duduclaw_redaction::Source::ToolResult { tool_name: "db_select".into() }).is_err());
    let summary = payload(handler.handle("redaction.model_checks.summary", json!({}), &admin).await);
    assert_eq!(summary["last_24_hours"]["canary"], 2);
    assert_eq!(summary["banner"]["active"], true);
    payload(handler.handle("redaction.canaries.acknowledge", json!({"incident_id":summary["banner"]["incident_id"]}), &admin).await);
    assert_eq!(payload(handler.handle("redaction.model_checks.summary", json!({}), &admin).await)["banner"]["active"], false);
    let audit = std::fs::read_to_string(home.path().join("redaction/audit.jsonl")).unwrap();
    assert!(audit.contains("canary_acknowledged"));
    assert!(!audit.contains("fake-canary"));
    let actions = db.query_audit_log(Some(&admin.user_id), Some("redaction.canaries.set_requested"), 10).unwrap();
    assert_eq!(actions.len(), 1);
    assert!(!actions[0].detail.as_deref().unwrap().contains("fake-canary"));
    std::fs::write(home.path().join("redaction/canaries.toml"), "invalid").unwrap();
    denied(handler.handle("redaction.canaries.list", json!({}), &admin).await);
    std::fs::write(home.path().join("redaction/audit.jsonl"), "invalid").unwrap();
    denied(handler.handle("redaction.model_checks.summary", json!({}), &admin).await);
}
