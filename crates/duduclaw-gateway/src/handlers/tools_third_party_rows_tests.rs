use super::*;
use duduclaw_core::company_tools::{self, DefaultPolicy};

const AT: &str = "2026-12-09T00:00:00Z";

fn fixture(rules: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    crate::company_tools_gate::fixtures::mcp(home.path(), "alice", "crm");
    std::fs::write(home.path().join("agents/alice/agent.toml"), rules).unwrap();
    home
}

fn company_snapshot(home: &Path) {
    company_tools::store::write(home, |writer| writer.set_snapshot("crm", AT, "other",
        &json!([{ "name":"update", "description":"Update a record", "annotations":{"readOnlyHint":true} }])))
        .unwrap();
}

#[test]
fn rows_fall_back_to_company_snapshot() {
    let home = fixture("");
    company_snapshot(home.path());
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["tool"], "update");
    assert_eq!(rows["rows"][0]["seen_by"], "company");
    assert_eq!(rows["rows"][0]["seen_at"], AT);
    assert_eq!(rows["rows"][0]["effect"], "modify");
    assert_eq!(rows["rows"][0]["upstream_read_only_claim"], true);
    assert_eq!(rows["rows"][0]["verdict"], "allow");
    assert_eq!(rows["rows"][0]["default_policy"], "legacy");
    let dir = home.path().join("mcp_tool_effects/alice");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crm.json"), json!({"server":"crm","seen_by":"proxy",
        "observed_at":AT,"tools":[{"name":"live"}]}).to_string()).unwrap();
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"].as_array().unwrap().len(), 1);
    assert_eq!(rows["rows"][0]["tool"], "live");
    assert_eq!(rows["rows"][0]["seen_by"], "agent");
}

#[test]
fn reason_reports_effect_rule_block() {
    let home = fixture("[capabilities]\naction_rules=[{effect='modify',verdict='block'}]\n");
    company_snapshot(home.path());
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["verdict"], "block");
    assert_eq!(rows["rows"][0]["reason"], "rule_effect");
    assert_eq!(rows["rows"][0]["editable_use"], false);
    assert_eq!(rows["rows"][0]["editable_ask"], false);
}

#[test]
fn unfetched_server_yields_placeholder_row() {
    let home = fixture("");
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"].as_array().unwrap().len(), 1);
    assert_eq!(rows["rows"][0]["server"], "crm");
    assert_eq!(rows["rows"][0]["placeholder"], true);
    assert!(rows["rows"][0]["tool"].is_null());
    assert!(rows["rows"][0]["seen_at"].is_null());
}

#[test]
fn builtin_company_state_reflects_integrations() {
    let home = fixture("");
    assert_eq!(rows_payload(home.path(), "alice").unwrap()["builtin_company_state"],
        json!({"google_workspace":false,"github":false}));
    std::fs::write(home.path().join("config.toml"),
        "[integrations]\ngoogle_workspace=true\ngithub=false\n").unwrap();
    assert_eq!(rows_payload(home.path(), "alice").unwrap()["builtin_company_state"],
        json!({"google_workspace":true,"github":false}));
    std::fs::write(home.path().join("config.toml"), "broken = [").unwrap();
    assert_eq!(rows_payload(home.path(), "alice").unwrap()["builtin_company_state"]["google_workspace"], false);
}

#[tokio::test]
async fn rows_require_admin_and_refuse_member_keys() {
    let home = fixture("");
    let handler = MethodHandler::new(home.path().into()).await;
    assert_eq!(super::super::dashboard_scope::minimum_role("tools.third_party_rows"), Some(UserRole::Admin));
    assert_eq!(super::super::member_contract::member_key_method("tools.third_party_rows"), None);
    assert!(matches!(handler.handle("tools.third_party_rows", json!({"agent_id":"alice"}),
        &UserContext::admin_fallback()).await, WsFrame::Response { ok:true, .. }));
    for agent in ["../alice", "missing"] {
        assert!(matches!(handler.handle("tools.third_party_rows", json!({"agent_id":agent}),
            &UserContext::admin_fallback()).await, WsFrame::Response { ok:false, .. }));
    }
    for role in [UserRole::Employee, UserRole::Manager] {
        let mut ctx = UserContext::admin_fallback();
        ctx.role = role;
        assert!(matches!(handler.handle("tools.third_party_rows", json!({"agent_id":"alice"}), &ctx).await,
            WsFrame::Response { ok:false, .. }));
    }
    let mut ctx = UserContext::admin_fallback();
    ctx.member_key_id = Some("key".into());
    assert!(matches!(handler.handle_tools_third_party_rows(json!({"agent_id":"alice"}), &ctx).await,
        WsFrame::Response { ok:false, .. }));
}

#[test]
fn rows_recompute_company_gates_and_default_policy() {
    let home = fixture("");
    company_snapshot(home.path());
    company_tools::store::write(home.path(), |writer| {
        let mut source = writer.source("crm")?.unwrap();
        source.default_policy = DefaultPolicy::AskAll;
        writer.upsert_source(&source)
    }).unwrap();
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["verdict"], "ask");
    assert_eq!(rows["rows"][0]["reason"], "default_ask");
    assert_eq!(rows["rows"][0]["default_policy"], "ask_all");
    assert_eq!(rows["rows"][0]["editable_ask"], true);
    std::fs::write(home.path().join("agents/alice/.mcp.json"),
        json!({"mcpServers":{"crm":{"command":"changed-command"}}}).to_string()).unwrap();
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["reason"], "fingerprint");
    assert_eq!(rows["rows"][0]["verdict"], "block");
    assert_eq!(rows["rows"][0]["editable_use"], false);
    company_tools::store::write(home.path(), |writer| {
        let mut source = writer.source("crm")?.unwrap();
        source.enabled = false;
        writer.upsert_source(&source)
    }).unwrap();
    assert_eq!(rows_payload(home.path(), "alice").unwrap()["rows"][0]["reason"], "company_disabled");
}

#[test]
fn rows_lock_wildcard_rules_and_honor_exact_rule_precedence() {
    let home = fixture("[capabilities]\naction_rules=[{tool='mcp__crm__*',verdict='block'}]\n");
    company_snapshot(home.path());
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["reason"], "rule_tool_wildcard");
    assert_eq!(rows["rows"][0]["editable_use"], false);
    std::fs::write(home.path().join("agents/alice/agent.toml"),
        "[capabilities]\naction_rules=[{effect='modify',verdict='block'}, {tool='mcp__crm__update',verdict='allow'}]\n").unwrap();
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["reason"], "rule_tool_exact");
    assert_eq!(rows["rows"][0]["verdict"], "allow");
}

#[test]
fn rows_hide_credentials_and_fail_closed_with_unreadable_registry() {
    let home = fixture("");
    let dir = home.path().join("mcp_tool_effects/alice");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crm.json"), json!({"server":"crm","seen_by":"proxy",
        "observed_at":AT,"tools":[{"name":"update",
            "description":"Connect https://user:password@example.test/private?token=canary#secret"}]}).to_string()).unwrap();
    let rows = rows_payload(home.path(), "alice").unwrap();
    let output = rows.to_string();
    for secret in ["password", "canary", "example.test"] { assert!(!output.contains(secret)); }
    company_tools::authority::fail_migration(home.path()).unwrap();
    let rows = rows_payload(home.path(), "alice").unwrap();
    assert_eq!(rows["rows"][0]["reason"], "company_unreadable");
    assert_eq!(rows["rows"][0]["verdict"], "block");
    assert_eq!(rows["rows"][0]["editable_ask"], false);
}
