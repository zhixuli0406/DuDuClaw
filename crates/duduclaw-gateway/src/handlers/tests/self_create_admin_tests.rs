use super::*;
use crate::{company_templates as company, member_self_create::settings::Settings};
use std::collections::BTreeMap;

const METHODS: &[&str] = &["templates.self_create.get", "templates.self_create.set_settings",
    "templates.self_create.preview", "templates.self_create.open", "templates.self_create.close"];

async fn fixture() -> (tempfile::TempDir, MethodHandler, Arc<UserDb>, UserContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[general]\nlog_level='info'\n").unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("admin@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"self-create-admin-test-secret-12345"))).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    let mut ctx = UserContext::admin_fallback();
    ctx.user_id = user.id;
    ctx.email = user.email;
    (home, handler, db, ctx)
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}
fn denied(frame: WsFrame) { assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}"); }

fn template(home: &Path) -> company::CompanyTemplate {
    let source = include_str!("../../../../../templates/evaluator/agent.toml");
    let mut table: toml::Table = source.parse().unwrap();
    table.entry("capabilities").or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut().unwrap().insert("allowed_tools".into(), toml::Value::Array(vec!["Read".into()]));
    company::create(home, "自建範本", "測試", &toml::to_string(&table).unwrap(), "# Role", "", BTreeMap::new(), false, vec![]).unwrap()
}

#[tokio::test]
async fn self_create_admin_settings_ack_lowering_cas_and_audit() {
    let (home, h, _db, ctx) = fixture().await;
    let before = payload(h.handle(METHODS[0], json!({}), &ctx).await);
    assert_eq!(before["settings"]["enabled"], false);
    assert_eq!(before["settings"]["per_member_limit"], 1);
    assert_eq!(before["settings"]["hourly_create_limit"], 3);
    let enable = json!({"expected_hash": before["hash"], "enabled": true, "per_member_limit": 4});
    denied(h.handle(METHODS[1], enable.clone(), &ctx).await);
    let mut acknowledged = enable.clone(); acknowledged["acknowledge_risk"] = true.into();
    let saved = payload(h.handle(METHODS[1], acknowledged, &ctx).await);
    denied(h.handle(METHODS[1], enable, &ctx).await);
    let lower = payload(h.handle(METHODS[1], json!({"expected_hash": saved["hash"],
        "enabled": false, "per_member_limit": 1, "hourly_create_limit": 1}), &ctx).await);
    assert!(lower["hash"].is_string());
    assert!(!Settings::read(home.path()).enabled);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    let events: Vec<Value> = audit.lines().map(|line| serde_json::from_str(line).unwrap())
        .filter(|event: &Value| event["event_type"] == "member_self_create_settings_changed").collect();
    assert_eq!(events.len(), 2);
    assert!(events.iter().any(|event| event["details"]["acknowledged_by"] == ctx.user_id));
    assert!(events.iter().any(|event| event["details"].get("acknowledged_by").is_none()));
}

#[tokio::test]
async fn self_create_admin_invalid_settings_fail_closed() {
    let (home, h, _db, ctx) = fixture().await;
    for text in ["[member_self_create]\nenabled=true\nper_member_limit=0\n",
        "[member_self_create]\nenabled=true\nhourly_create_limit=21\n",
        "[member_self_create]\nenabled=true\naccount_pool=['missing']\n",
        "[member_self_create]\nenabled='true'\n", "invalid toml ["] {
        std::fs::write(home.path().join("config.toml"), text).unwrap();
        let result = payload(h.handle(METHODS[0], json!({}), &ctx).await);
        assert_eq!(result["settings"]["valid"], false);
        assert_eq!(result["settings"]["enabled"], false);
    }
    std::fs::remove_file(home.path().join("config.toml")).unwrap();
    assert!(!Settings::read(home.path()).valid);
    assert_eq!(payload(h.handle(METHODS[0], json!({}), &ctx).await)["settings"]["enabled"], false);
}

#[tokio::test]
async fn self_create_admin_open_assesses_revision_lapses_and_closes() {
    let (home, h, db, ctx) = fixture().await;
    let t = template(home.path());
    let id = format!("company:{}", t.id);
    let preview = payload(h.handle(METHODS[2], json!({"template_id": id}), &ctx).await);
    assert_eq!(preview["eligible"], true);
    assert!(preview["risk_notice"].is_string());
    let open = json!({"template_id": id, "revision": 1, "kept_permissions": []});
    denied(h.handle(METHODS[3], open.clone(), &ctx).await);
    let mut open = open; open["acknowledge_risk"] = true.into();
    let mut stale = open.clone(); stale["revision"] = 2.into();
    denied(h.handle(METHODS[3], stale, &ctx).await);
    payload(h.handle(METHODS[3], open.clone(), &ctx).await);
    assert_eq!(db.openings().unwrap()[0].revision, 1);
    let audit = db.query_audit_log(Some(&ctx.user_id), Some("self_create.template_opened"), 10).unwrap();
    let detail: Value = serde_json::from_str(audit[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["forced_off"], preview["forced_off"]);
    assert_eq!(detail["acknowledged_by"], ctx.user_id);
    assert_eq!(payload(h.handle(METHODS[0], json!({}), &ctx).await)["openings"][0]["status"], "open");
    let mut next = t.clone(); next.revision = 2;
    std::fs::write(home.path().join("company_templates").join(format!("{}.json", t.id)), serde_json::to_vec(&next).unwrap()).unwrap();
    assert_eq!(payload(h.handle(METHODS[0], json!({}), &ctx).await)["openings"][0]["status"], "lapsed");
    denied(h.handle(METHODS[3], open, &ctx).await);
    payload(h.handle(METHODS[4], json!({"template_id": id}), &ctx).await);
    assert!(db.openings().unwrap().is_empty());
    for kind in ["empty", "premium", "team"] {
        let mut bad = next.clone();
        if kind == "empty" {
            let mut table: toml::Table = bad.agent_toml.parse().unwrap();
            table["capabilities"].as_table_mut().unwrap().insert("allowed_tools".into(), toml::Value::Array(vec![]));
            bad.agent_toml = toml::to_string(&table).unwrap();
        } else if kind == "premium" { bad.premium = true; }
        else {
            bad = company::draft_team("Team", "", vec![next.clone()]).unwrap();
        }
        std::fs::write(home.path().join("company_templates").join(format!("{}.json", bad.id)), serde_json::to_vec(&bad).unwrap()).unwrap();
        let preview = payload(h.handle(METHODS[2], json!({"template_id": format!("company:{}", bad.id)}), &ctx).await);
        assert_eq!(preview["eligible"], false, "{kind}");
        denied(h.handle(METHODS[3], json!({"template_id": format!("company:{}", bad.id),
            "revision": bad.revision, "kept_permissions": [], "acknowledge_risk": true}), &ctx).await);
        assert!(db.openings().unwrap().is_empty());
    }
}

#[tokio::test]
async fn self_create_admin_edition_and_current_role_gate() {
    let (_home, h, db, ctx) = fixture().await;
    h.set_test_edition(Some(duduclaw_core::EditionProfile::Personal)).await;
    for method in METHODS { denied(h.handle(method, json!({}), &ctx).await); }
    h.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    for role in [UserRole::Manager, UserRole::Employee] {
        db.update_user(&ctx.user_id, None, Some(role), None).unwrap();
        for method in METHODS {
            assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
            denied(h.handle(method, json!({}), &ctx).await);
        }
    }
}

#[tokio::test]
async fn self_create_admin_pool_validation_and_limit_increases_need_consent() {
    let (home, h, _db, ctx) = fixture().await;
    std::fs::write(home.path().join("config.toml"), "[[accounts]]\nid='main'\n[[accounts]]\nid='backup'\n").unwrap();
    let initial = payload(h.handle(METHODS[0], json!({}), &ctx).await);
    for patch in [json!({"per_member_limit": 2}), json!({"hourly_create_limit": 4}),
        json!({"per_member_limit": 21}), json!({"hourly_create_limit": 0}),
        json!({"account_pool": ["missing"]}), json!({"enabled": null})] {
        let mut patch = patch; patch["expected_hash"] = initial["hash"].clone();
        denied(h.handle(METHODS[1], patch, &ctx).await);
    }
    let narrowed = payload(h.handle(METHODS[1], json!({"expected_hash": initial["hash"],
        "account_pool": ["main"]}), &ctx).await);
    denied(h.handle(METHODS[1], json!({"expected_hash": narrowed["hash"], "account_pool": []}), &ctx).await);
    let opened = payload(h.handle(METHODS[1], json!({"expected_hash": narrowed["hash"],
        "account_pool": [], "acknowledge_risk": true}), &ctx).await);
    assert!(opened["hash"].is_string());
    assert!(Settings::read(home.path()).account_pool.is_empty());
}

#[tokio::test]
async fn self_create_admin_corrupt_opening_is_invalid_and_closable() {
    let (home, h, db, ctx) = fixture().await;
    let t = template(home.path());
    db.open_template_acknowledged(&ctx.user_id, &t.id, 1, &[], &crate::member_self_create::policy::assess(&t, &[]).forced_off).unwrap();
    let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    conn.execute("UPDATE member_template_openings SET kept_permissions='[\"future_permission\"]'", []).unwrap();
    assert!(db.openings().unwrap().is_empty());
    let result = payload(h.handle(METHODS[0], json!({}), &ctx).await);
    assert_eq!(result["openings"][0]["status"], "invalid");
    payload(h.handle(METHODS[4], json!({"template_id": format!("company:{}", t.id)}), &ctx).await);
    assert!(db.opening_keys().unwrap().is_empty());
}

fn settings_only_refusal(frame: WsFrame) {
    match frame {
        WsFrame::Response { ok: false, error: Some(error), .. } =>
            assert_eq!(error.as_str(), Some(super::super::self_create_admin_rpc::SETTINGS_ONLY)),
        other => panic!("expected dedicated-settings refusal: {other:?}"),
    }
}

fn assert_no_settings_change_audit(home: &Path) {
    // Edition initialization may audit team-history transitions independently
    // of a refused config write. Only the dedicated settings RPC may emit this.
    let audit = match std::fs::read_to_string(home.join("security_audit.jsonl")) {
        Ok(audit) => audit,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => panic!("failed to read security audit: {error}"),
    };
    for line in audit.lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        assert_ne!(event["event_type"], "member_self_create_settings_changed");
    }
}

#[tokio::test]
async fn self_create_admin_system_update_refuses_nested_flat_and_null_settings() {
    let (home, h, _db, ctx) = fixture().await;
    let path = home.path().join("config.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    for params in [json!({"member_self_create": {"enabled": true}}),
        json!({"member_self_create.per_member_limit": 20}),
        json!({"member_self_create": null}),
        json!({"member_self_create": {"enabled": false}, "acknowledge_risk": true})] {
        settings_only_refusal(h.handle("system.update_config", params, &ctx).await);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
    assert_no_settings_change_audit(home.path());
}

#[tokio::test]
async fn self_create_admin_raw_editor_refuses_settings_add_change_and_delete() {
    let (home, h, _db, ctx) = fixture().await;
    let path = home.path().join("config.toml");
    let absent = "[general]\nlog_level='info'\n";
    let off = "[general]\nlog_level='info'\n[member_self_create]\nenabled=false\nper_member_limit=1\n";
    let on = "[general]\nlog_level='info'\n[member_self_create]\nenabled=true\nper_member_limit=20\n";
    let higher_cap = "[general]\nlog_level='info'\n[member_self_create]\nenabled=false\nper_member_limit=20\n";
    let faster = "[general]\nlog_level='info'\n[member_self_create]\nenabled=false\nper_member_limit=1\nhourly_create_limit=20\n";
    for (before, after) in [(absent, on), (off, on), (off, higher_cap), (off, faster), (on, off), (on, absent)] {
        std::fs::write(&path, before).unwrap();
        let got = payload(h.handle("config.raw.get", json!({"file": "config"}), &ctx).await);
        settings_only_refusal(h.handle("config.raw.set", json!({"file": "config", "content": after,
            "base_hash": got["hash"], "acknowledge_risk": true}), &ctx).await);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
    assert_no_settings_change_audit(home.path());
}
