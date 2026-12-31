use super::*;

fn fixture(kind: SourceKind, auth: AuthMode) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    std::fs::create_dir_all(home.path().join("agents/alice")).unwrap();
    std::fs::write(home.path().join("agents/alice/agent.toml"), "").unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    crate::company_tools_migrate::initialize_fixture(home.path(), |writer| {
        writer.upsert_source(&ToolSource {
            server:"crm".into(),kind,display_name:Some("CRM".into()),enabled:true,auth_mode:auth,
            default_policy:company_tools::DefaultPolicy::AskAll,origin:Origin::Manual,
            added_at:now.clone(),added_by:"admin".into(),updated_at:now.clone(),updated_by:"admin".into(),
        })?;
        writer.assign("crm", "alice", &now, "admin")
    }).unwrap();
    home
}

fn call(home: &Path, method: &str, params: Value) -> Result<Value, String> {
    mutate(home, method, &params, &UserContext::admin_fallback(), false)
}

fn write_mcp(home: &Path, definition: Value) {
    std::fs::write(home.join("agents/alice/.mcp.json"),
        serde_json::to_vec(&json!({"mcpServers":{"crm":definition}})).unwrap()).unwrap();
}

fn success(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok:true, payload:Some(value), .. } => value,
        other => panic!("unexpected frame: {other:?}"),
    }
}

fn assert_refusal(frame: WsFrame, expected: &str) {
    match frame {
        WsFrame::Response { ok: false, error: Some(error), .. } => assert_eq!(error, json!(expected)),
        other => panic!("expected refusal, got {other:?}"),
    }
}

#[test]
fn server_param_rejects_builtin_slots() {
    let instance_slot = duduclaw_core::mcp_server_key();
    for server in ["duduclaw", "duduclaw-pro", instance_slot.as_str(), ".", ".."] {
        assert!(server_param(&json!({"server":server})).is_err(), "{server}");
    }
    assert_eq!(server_param(&json!({"server":"inventory-tools"})), Ok("inventory-tools"));
}

#[tokio::test]
async fn every_company_tools_method_requires_admin() {
    let home = fixture(SourceKind::Stdio, AuthMode::Company);
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    for role in [UserRole::Employee, UserRole::Manager] {
        let mut ctx = UserContext::admin_fallback(); ctx.role = role;
        for method in METHODS.iter().copied().chain(["company_tools.future", "company_tools"]) {
            assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
            assert!(matches!(handler.handle(method, json!({}), &ctx).await,
                WsFrame::Response { ok:false, .. }), "{method}");
            assert!(matches!(handler.handle_company_tools_rpc(method, json!({}), &ctx).await,
                WsFrame::Response { ok:false, .. }), "direct {method}");
        }
    }
    assert!(registry(home.path()).unwrap().source("crm").unwrap().unwrap().enabled);
}

#[test]
fn set_auth_mode_to_company_requires_acknowledgement() {
    let home = fixture(SourceKind::Remote, AuthMode::Member);
    save_company_definition(home.path(), AuthMode::Member);
    for ack in [Value::Null, json!(false), json!("true"), json!(1)] {
        assert!(call(home.path(), "company_tools.set_auth_mode",
            json!({"server":"crm","auth_mode":"company","acknowledge_shared_risk":ack})).is_err());
        assert_eq!(source(home.path(), "crm").unwrap().auth_mode, AuthMode::Member);
    }
    call(home.path(), "company_tools.set_auth_mode",
        json!({"server":"crm","auth_mode":"company","acknowledge_shared_risk":true})).unwrap();
    assert_eq!(source(home.path(), "crm").unwrap().auth_mode, AuthMode::Company);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("company_tool_shared_risk_acknowledged"));
    assert!(audit.contains("company_tool_auth_mode_changed"));
    assert!(audit.contains("\"acknowledge_shared_risk\":true"));
}

#[test]
fn shared_auth_acknowledgement_audit_failure_denies_change() {
    let home = fixture(SourceKind::Remote, AuthMode::Member);
    save_company_definition(home.path(), AuthMode::Member);
    std::fs::rename(home.path().join("security_audit.jsonl"), home.path().join("security_audit.saved.jsonl")).unwrap();
    std::fs::create_dir(home.path().join("security_audit.jsonl")).unwrap();
    assert!(call(home.path(), "company_tools.set_auth_mode",
        json!({"server":"crm","auth_mode":"company","acknowledge_shared_risk":true})).is_err());
    assert_eq!(source(home.path(), "crm").unwrap().auth_mode, AuthMode::Member);
}

#[tokio::test]
async fn personal_edition_forces_company_auth() {
    let home = fixture(SourceKind::Remote, AuthMode::Company);
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Personal)).await;
    let ctx = UserContext::admin_fallback();
    assert!(matches!(handler.handle("company_tools.set_auth_mode",
        json!({"server":"crm","auth_mode":"member"}), &ctx).await, WsFrame::Response { ok:false, .. }));
    assert_eq!(source(home.path(), "crm").unwrap().auth_mode, AuthMode::Company);
    assert!(success(handler.handle("company_tools.list", json!({}), &ctx).await)["sources"][0]
        .get("member_connected_count").is_none());
    assert!(super::super::gates::is_enterprise_only_method("me.tools.list"));
    assert!(!super::super::gates::is_enterprise_only_method("company_tools.list"));
}

#[test]
fn list_reports_registry_state() {
    let home = tempfile::tempdir().unwrap();
    let ctx = UserContext::admin_fallback();
    assert_eq!(list(home.path(), false, vec![], &ctx).unwrap()["registry_state"], "missing");
    crate::company_tools_migrate::initialize_fixture(home.path(), |_| Ok(())).unwrap();
    assert_eq!(list(home.path(), false, vec![], &ctx).unwrap()["registry_state"], "ok");
    std::fs::remove_file(company_tools::database_path(home.path())).unwrap();
    std::fs::write(company_tools::database_path(home.path()), b"not a registry").unwrap();
    assert_eq!(list(home.path(), false, vec![], &ctx).unwrap()["registry_state"], "unreadable");
    let failed = tempfile::tempdir().unwrap();
    std::fs::write(failed.path().join("config.toml"), "invalid = [").unwrap();
    crate::company_tools_migrate::initialize_on_boot(failed.path());
    assert_eq!(list(failed.path(), false, vec![], &ctx).unwrap()["registry_state"], "migration_failed");
}

#[tokio::test]
async fn list_never_returns_endpoint_or_credentials() {
    let home = fixture(SourceKind::Stdio, AuthMode::Company);
    write_mcp(home.path(), json!({"command":"npx","args":["https://user:pass@example.com/private-secret?token=query-secret#fragment-secret"],
        "env":{"API_KEY":"literal-env-secret"},"headers":{"X-Key":"header-secret"},"bearer_token":"bearer-secret"}));
    let item = json!({"id":"fixture","name":"Fixture","description":"Fixture","category":"test","author":"test",
        "requires_oauth":true,"required_env":["API_KEY"],"default_def":{"command":"tool",
        "args":["catalog-argv-secret"],"env":{"API_KEY":"catalog-env-secret"}},
        "remote":{"url_hint":"https://example.com/catalog-path-secret?token=catalog-query-secret",
            "auth":"bearer","docs_url":"https://example.com/docs"}});
    std::fs::write(home.path().join("marketplace.json"), serde_json::to_vec(&json!({"servers":[item]})).unwrap()).unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    let value = success(handler.handle("company_tools.list", json!({}), &UserContext::admin_fallback()).await);
    let raw = value.to_string();
    for secret in ["private-secret", "query-secret", "fragment-secret", "literal-env-secret", "header-secret", "bearer-secret",
        "catalog-argv-secret", "catalog-env-secret", "catalog-path-secret", "catalog-query-secret", "user:pass"] {
        assert!(!raw.contains(secret), "leaked {secret}");
    }
    assert_eq!(value["sources"][0]["definition"]["headers"], "reference");
    assert!(value["catalog"].as_array().unwrap().iter().any(|item| item["id"] == "fixture"));
}

#[test]
fn reconfirm_requires_current_fingerprint_and_preserves_disable() {
    let home = fixture(SourceKind::Stdio, AuthMode::Company);
    write_mcp(home.path(), json!({"command":"fixture","args":[],"env":{},
        "cwd":home.path().join("agents/alice").canonicalize().unwrap()}));
    call(home.path(), "company_tools.disable", json!({"server":"crm"})).unwrap();
    let fp = current_fingerprint(home.path(), "alice", "crm", SourceKind::Stdio).unwrap();
    assert!(call(home.path(), "company_tools.reconfirm", json!({"server":"crm","agent_id":"alice","fingerprint":"stale"})).is_err());
    call(home.path(), "company_tools.reconfirm", json!({"server":"crm","agent_id":"alice","fingerprint":fp})).unwrap();
    let registry = registry(home.path()).unwrap();
    assert!(registry.fingerprint_approved("crm", &fp).unwrap());
    assert!(!registry.source("crm").unwrap().unwrap().enabled);
    assert_eq!(list(home.path(), false, vec![], &UserContext::admin_fallback()).unwrap()["sources"][0]["fingerprint_mismatch_agents"], json!([]));
}

#[test]
fn cwd_review_can_only_approve_owned_directory() {
    let home = fixture(SourceKind::Stdio, AuthMode::Company);
    std::fs::create_dir_all(home.path().join("agents/bob")).unwrap();
    write_mcp(home.path(), json!({"command":"fixture","args":[],"env":{},"cwd":home.path().join("agents/bob")}));
    let value = list(home.path(), false, vec![], &UserContext::admin_fallback()).unwrap();
    assert_eq!(value["sources"][0]["cwd_needs_admin_review"], json!(["alice"]));
    assert_eq!(call(home.path(), "company_tools.approve_cwd", json!({"server":"crm","agent_id":"alice","fingerprint":"bad"})).unwrap_err(), CWD_REVIEW);
    write_mcp(home.path(), json!({"command":"fixture","args":[],"env":{},"cwd":home.path().join("agents/alice")}));
    let fp = current_fingerprint(home.path(), "alice", "crm", SourceKind::Stdio).unwrap();
    call(home.path(), "company_tools.approve_cwd", json!({"server":"crm","agent_id":"alice","fingerprint":fp})).unwrap();
    assert!(registry(home.path()).unwrap().fingerprint_ok("crm", &fp));
}

#[test]
fn enable_disable_assign_unassign_and_confirmed_remove() {
    let home = fixture(SourceKind::Stdio, AuthMode::Company);
    call(home.path(), "company_tools.enable", json!({"server":"new","kind":"stdio",
        "definition":{"command":"fixture","args":[],"env":{"API_KEY":"fixture-secret"}}})).unwrap();
    assert_eq!(source(home.path(), "new").unwrap().default_policy, company_tools::DefaultPolicy::AskAll);
    call(home.path(), "company_tools.assign", json!({"server":"new","agent_id":"alice"})).unwrap();
    let raw = std::fs::read_to_string(home.path().join("agents/alice/.mcp.json")).unwrap();
    assert!(!raw.contains("fixture-secret"));
    assert_eq!(registry(home.path()).unwrap().assigned_agents("new").unwrap(), vec!["alice"]);
    call(home.path(), "company_tools.unassign", json!({"server":"new","agent_id":"alice"})).unwrap();
    assert!(registry(home.path()).unwrap().assigned_agents("new").unwrap().is_empty());
    assert!(call(home.path(), "company_tools.remove", json!({"server":"new"})).is_err());
    call(home.path(), "company_tools.remove", json!({"server":"new","confirmed":true})).unwrap();
    assert!(registry(home.path()).unwrap().source("new").unwrap().is_none());
    assert!(registry(home.path()).unwrap().meta("definition:new").unwrap().is_none());
}

#[test]
fn corrupt_member_store_prevents_claiming_successful_removal() {
    let home = fixture(SourceKind::Remote, AuthMode::Member);
    let dir = home.path().join("remote_mcp"); std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("member_servers.json");
    std::fs::write(&path, "encrypted-member-token-fixture").unwrap();
    assert_eq!(call(home.path(), "company_tools.remove", json!({"server":"crm","confirmed":true})).unwrap_err(), REGISTRY_ERROR);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "encrypted-member-token-fixture");
    assert!(registry(home.path()).unwrap().source("crm").unwrap().is_some());
}

#[test]
fn remove_deletes_legacy_remote_tokens_and_reports_provider_limit() {
    use crate::remote_mcp::store::{self, RemoteServerRecord, RemoteSecrets, AuthKind, ConnStatus};
    let home = fixture(SourceKind::Remote, AuthMode::Company);
    let at = store::now_rfc3339();
    let secrets = RemoteSecrets { url:"https://example.com/private-token".into(),bearer:Some("fixture-token".into()), ..Default::default() };
    store::upsert(home.path(), RemoteServerRecord {
        agent_id:"alice".into(),server:"crm".into(),auth:AuthKind::Bearer,host:"example.com".into(),
        status:ConnStatus::Connected,created_at:at.clone(),updated_at:at,access_expires_at:None,
        has_refresh_token:false,server_stream:false,header_names:vec![],secret_enc:store::seal(home.path(), &secrets).unwrap(),
    }).unwrap();
    let result = call(home.path(), "company_tools.remove", json!({"server":"crm","confirmed":true})).unwrap();
    assert!(store::get(home.path(), "alice", "crm").unwrap().is_none());
    assert_eq!(result["provider_revocation"], "local_only_unknown_grant");
    assert!(registry(home.path()).unwrap().source("crm").unwrap().is_none());
}

#[test]
fn member_auth_switch_strips_shared_credentials() {
    let home = fixture(SourceKind::Remote, AuthMode::Company);
    save_company_definition(home.path(), AuthMode::Company);
    call(home.path(), "company_tools.set_auth_mode", json!({"server":"crm","auth_mode":"member"})).unwrap();
    assert_eq!(source(home.path(), "crm").unwrap().auth_mode, AuthMode::Member);
    assert!(crate::remote_mcp::company_store::load_company_credentials(home.path(), "crm", AuthMode::Member).is_err());
    assert_eq!(crate::remote_mcp::company_store::get(home.path(), "crm").unwrap().unwrap().auth_mode, AuthMode::Member);
}

#[test]
fn unassign_removes_external_source_and_materialized_artifact() {
    let home = fixture(SourceKind::External, AuthMode::None);
    let raw = "# keep comment\n[[mcp.external]]\nname='crm'\ncommand='fixture'\n[[mcp.external]]\nname='keep'\ncommand='fixture'\n";
    std::fs::write(home.path().join("agents/alice/agent.toml"), raw).unwrap();
    let resolved = duduclaw_core::preset::agent_resolved_path(home.path(), "alice");
    std::fs::create_dir_all(resolved.parent().unwrap()).unwrap();
    std::fs::write(&resolved, raw).unwrap();
    call(home.path(), "company_tools.unassign", json!({"server":"crm","agent_id":"alice"})).unwrap();
    for path in [home.path().join("agents/alice/agent.toml"), resolved] {
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("keep comment")); assert!(!text.contains("'crm'")); assert!(text.contains("'keep'"));
    }
}

#[tokio::test]
async fn rebuild_requires_confirmation() {
    let home = tempfile::tempdir().unwrap();
    duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    assert_refusal(
        handler.handle("company_tools.rebuild", json!({}), &UserContext::admin_fallback()).await,
        "\u{91cd}\u{65b0}\u{5efa}\u{7acb}\u{53ef}\u{80fd}\u{91cd}\u{65b0}\u{555f}\u{7528}\u{65e2}\u{6709}\u{5de5}\u{5177}\u{ff0c}\u{8acb}\u{518d}\u{6b21}\u{78ba}\u{8a8d}\u{3002}",
    );
    assert!(!company_tools::database_path(home.path()).exists());
}

#[tokio::test]
async fn discard_rebuild_requires_separate_explicit_confirmation() {
    let home = tempfile::tempdir().unwrap();
    duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let confirm_discard = "Confirm discarding the old company tools registry separately.";
    for (params, error) in [
        (json!({"confirmed":true,"discard_old_registry":true}), confirm_discard),
        (json!({"confirmed":true,"discard_old_registry":true,"discard_confirmed":false}), confirm_discard),
        (json!({"confirmed":true,"discard_old_registry":true,"discard_confirmed":"true"}), confirm_discard),
        (json!({"confirmed":false,"discard_old_registry":true,"discard_confirmed":true}),
            "\u{91cd}\u{65b0}\u{5efa}\u{7acb}\u{53ef}\u{80fd}\u{91cd}\u{65b0}\u{555f}\u{7528}\u{65e2}\u{6709}\u{5de5}\u{5177}\u{ff0c}\u{8acb}\u{518d}\u{6b21}\u{78ba}\u{8a8d}\u{3002}"),
        (json!({"confirmed":true,"discard_old_registry":"true","discard_confirmed":true}),
            "\u{653e}\u{68c4}\u{820a}\u{6e05}\u{55ae}\u{7684}\u{9078}\u{9805}\u{7121}\u{6548}\u{3002}"),
    ] {
        assert_refusal(handler.handle("company_tools.rebuild", params, &UserContext::admin_fallback()).await, error);
        assert!(!company_tools::database_path(home.path()).exists());
    }
}

fn save_company_definition(home: &Path, mode: AuthMode) {
    use crate::remote_mcp::{company_store::*, store::{AuthKind,ConnStatus}, member_store::MemberSecrets};
    use zeroize::Zeroizing;
    let mut record = CompanyServerRecord::new("crm",mode,AuthKind::Oauth);
    let tokens = if mode == AuthMode::Company {
        record.status = ConnStatus::Connected;
        Some(MemberSecrets { access_token:Zeroizing::new("shared-fixture".into()), ..Default::default() })
    } else { None };
    upsert(home,record,&CompanySecrets { definition:CompanyDefinition {
        url:Zeroizing::new("https://example.com/mcp".into()),headers:vec![],oauth:Some(OAuthClientDefinition {
            issuer:Zeroizing::new("https://example.com".into()),token_endpoint:Zeroizing::new("https://example.com/token".into()),
            client_id:Zeroizing::new("client-fixture".into()),client_secret:None,token_endpoint_auth:"none".into(),
            resource:Zeroizing::new("https://example.com/mcp".into()),scope:None,revocation_endpoint:None,
            redirect_uri:Some("http://localhost:18889/oauth/company-tool/callback".into()),
        }) },bearer:None,oauth_tokens:tokens }).unwrap();
}

#[test]
fn remove_revokes_member_tokens() {
    use crate::remote_mcp::{company_store, member_store};
    use zeroize::Zeroizing;
    let home = fixture(SourceKind::Remote, AuthMode::Member);
    save_company_definition(home.path(), AuthMode::Member);
    for (user,server) in [("alice","crm"),("bob","crm"),("alice","keep")] {
        member_store::upsert(home.path(),member_store::MemberServerRecord::new(user,server,None),&member_store::MemberSecrets {
            access_token:Zeroizing::new(format!("{user}-{server}-access")),..Default::default()
        }).unwrap();
    }
    let now = chrono::Utc::now().to_rfc3339();
    company_tools::store::write(home.path(),|w| w.set_consent("alice","crm","alice",Some(&now))).unwrap();
    call(home.path(),"company_tools.remove",json!({"server":"crm","confirmed":true})).unwrap();
    assert!(company_store::get(home.path(),"crm").unwrap().is_none());
    for user in ["alice","bob"] { assert!(member_store::get(home.path(),user,"crm").unwrap().is_none()); }
    assert!(member_store::get(home.path(),"alice","keep").unwrap().is_some());
    assert!(registry(home.path()).unwrap().consented_agents("alice","crm").unwrap().is_empty());
}

#[test]
fn list_reports_platform_and_authenticated_member_count() {
    use crate::remote_mcp::member_store;
    let home = fixture(SourceKind::Remote,AuthMode::Member);
    member_store::upsert(home.path(),member_store::MemberServerRecord::new("alice","crm",None),&member_store::MemberSecrets {
        access_token:zeroize::Zeroizing::new("fixture-private-token".into()),..Default::default()
    }).unwrap();
    let value = list(home.path(),false,vec![],&UserContext::admin_fallback()).unwrap();
    assert_eq!(value["sources"][0]["member_connected_count"],1);
    assert!(value["sources"][0]["platform_supported"].is_boolean());
    assert!(!value.to_string().contains("fixture-private-token"));
}

#[tokio::test]
async fn external_add_assign_protects_secrets_and_approves_effective_artifact() {
    let home = fixture(SourceKind::Stdio,AuthMode::Company);
    call(home.path(),"company_tools.enable",json!({"server":"external","kind":"external",
        "definition":{"command":"fixture-mcp","args":[],"env":{"API_KEY":"external-secret-marker"}}})).unwrap();
    call(home.path(),"company_tools.assign",json!({"server":"external","agent_id":"alice"})).unwrap();
    let raw = std::fs::read_to_string(home.path().join("agents/alice/agent.toml")).unwrap();
    assert!(!raw.contains("external-secret-marker"));
    assert!(raw.contains("secret://mcp/external/"));
    let ext = crate::mcp_external::load_external_mcp_servers_resolved(&home.path().join("agents/alice"),home.path()).await.remove(0);
    assert_eq!(ext.env.iter().find(|(k,_)| k == "API_KEY").unwrap().1,"external-secret-marker");
    let fp = crate::company_tools_gate::external_fingerprint(home.path(),"alice",&ext).unwrap();
    assert!(registry(home.path()).unwrap().source_view("external","alice",Some(&fp)).denial_reason().is_none());
}


#[test]
fn stdio_template_transplant_and_legacy_domain_are_refused_by_assignment() {
    let home = fixture(SourceKind::Stdio, AuthMode::Company);
    for server in ["one", "two"] {
        call(home.path(), "company_tools.enable", json!({"server":server,"kind":"stdio",
            "definition":{"command":"fixture","args":[],"env":{"API_KEY":"fixture-secret"}}})).unwrap();
    }
    let sealed = registry(home.path()).unwrap().meta("definition:one").unwrap().unwrap();
    company_tools::store::write(home.path(), |w| w.set_meta("definition:two", &sealed)).unwrap();
    assert!(call(home.path(), "company_tools.assign", json!({"server":"two","agent_id":"alice"})).is_err());
    assert!(registry(home.path()).unwrap().assigned_agents("two").unwrap().is_empty());
    let legacy = crate::config_crypto::encrypt_value(r#"{"command":"fixture","args":[],"env":{}}"#, home.path()).unwrap();
    company_tools::store::write(home.path(), |w| w.set_meta("definition:one", &legacy)).unwrap();
    assert!(call(home.path(), "company_tools.assign", json!({"server":"one","agent_id":"alice"})).is_err());
    assert!(!home.path().join("agents/alice/.mcp.json").exists());
}
