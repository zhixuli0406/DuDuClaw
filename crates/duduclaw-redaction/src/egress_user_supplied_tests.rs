use super::*;
use crate::{ManagerPaths, RedactionConfig, RedactionManager, RestoreScope, Source, SourceMode};
use serde_json::json;
use tempfile::TempDir;

fn setup(form: RestoreForm) -> (TempDir, RedactionManager) {
    let tmp = TempDir::new().unwrap();
    let mut cfg = RedactionConfig::default();
    cfg.enabled = true;
    cfg.profiles = vec!["general".into()];
    cfg.sources.user_input.mode = SourceMode::On;
    cfg.consistency.categories = vec!["EMAIL".into()];
    cfg.tool_egress.insert("db_select".into(), ToolEgressRule {
        restore_args: RestoreArgsMode::UserSupplied, restore_form: form, audit_reveal: false,
    });
    let manager = RedactionManager::open(cfg, ManagerPaths::under_home(tmp.path())).unwrap();
    (tmp, manager)
}

fn authority() -> crate::UserInputAuthority {
    crate::UserInputAuthority { principal_id: "user:alice".into(), conversation_incarnation: "generation-1".into() }
}
fn user() -> Source { Source::UserChannelInput { channel_id: "webchat".into(), authority: Some(authority()) } }
fn db() -> Source { Source::ToolResult { tool_name: "db_select".into() } }
fn mint(m: &RedactionManager, session: Option<&str>, text: &str, source: Source) -> String {
    let output = m.pipeline("agnes", session.map(str::to_owned)).unwrap().redact(text, &source).unwrap();
    assert_eq!(output.tokens_written.len(), 1);
    output.tokens_written[0].as_str().to_owned()
}
fn decide(m: &RedactionManager, session: Option<&str>, args: &Value) -> EgressDecision {
    m.decide_tool_call_with_context("db_select", args, "agnes", session, &Caller::agent("agnes", vec![]), Some(&authority())).unwrap()
}
fn denied(decision: EgressDecision) {
    assert!(matches!(decision, EgressDecision::Deny { .. }), "{decision:?}");
}
fn sql(tmp: &TempDir, statement: &str) {
    rusqlite::Connection::open(tmp.path().join("redaction/vault.db")).unwrap()
        .execute_batch(statement).unwrap();
}
fn restores(tmp: &TempDir) -> Vec<Value> {
    std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap().lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["event"] == "user_supplied_restore").collect()
}

#[test]
fn fixed_tools_are_read_and_names_are_exact() {
    for tool in USER_SUPPLIED_RESTORE_TOOLS {
        assert_eq!(duduclaw_core::tool_effect::effect_of_call(tool, &json!({})),
            duduclaw_core::tool_effect::ToolEffect::Read);
    }
    let (_tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    for tool in ["db_select_extra", "db_write", "evil.db_select", "duduclaw.db_select", "mcp__duduclaw__db_select", "odoo_execute"] {
        // Exercise runtime defense even if a caller skipped config validation.
        let ev = EgressEvaluator::new(HashMap::from([(tool.into(), ToolEgressRule {
            restore_args: RestoreArgsMode::UserSupplied, restore_form: RestoreForm::Original,
            audit_reveal: false,
        })]));
        denied(ev.decide(tool, &json!({"q":token}), "agnes", Some("s1"),
            &Caller::owner("agnes"), manager.vault(), manager.audit_sink().as_ref()).unwrap());
    }
}

#[test]
fn config_egress_defaults_and_validation_fail_closed() {
    let default: ToolEgressRule = serde_json::from_value(json!({})).unwrap();
    assert_eq!(default.restore_args, RestoreArgsMode::Deny);
    assert_eq!(default.restore_form, RestoreForm::Original);
    for tool in USER_SUPPLIED_RESTORE_TOOLS {
        let cfg: RedactionConfig = toml::from_str(&format!(
            "[tool_egress.\"{tool}\"]\nrestore_args = \"user_supplied\"\nrestore_form = \"normalized\""
        )).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.tool_egress[*tool].restore_form, RestoreForm::Normalized);
    }
    for tool in ["*", "odoo_*", "db_*", "crm.db_select", "duduclaw.db_select", "db_write"] {
        let cfg: RedactionConfig = serde_json::from_value(json!({"tool_egress": {
            (tool): {"restore_args":"user_supplied"}
        }})).unwrap();
        assert!(cfg.validate().is_err(), "{tool}");
    }
    for rule in [json!({"restore_args":"unknown"}), json!({"restore_form":"unknown"})] {
        assert!(serde_json::from_value::<ToolEgressRule>(rule).is_err());
    }
}

#[test]
fn original_normalized_and_every_restore_is_audited_without_plaintext() {
    for (form, expected) in [(RestoreForm::Original, "Alice@Acme.com"), (RestoreForm::Normalized, "Alice@acme.com")] {
        let (tmp, manager) = setup(form);
        let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
        for _ in 0..2 {
            let decision = decide(&manager, Some("s1"), &json!({"nested":[{"q":format!("找 {token}。") }]}));
            match decision {
                EgressDecision::Allow { args, tokens_restored } => {
                    assert_eq!(args["nested"][0]["q"], format!("找 {expected}。"));
                    assert_eq!(tokens_restored, 1);
                }
                other => panic!("{other:?}"),
            }
        }
        let events = restores(&tmp);
        assert_eq!(events.len(), 2);
        for event in events {
            assert_eq!(event["agent_id"], "agnes");
            assert_eq!(event["session_id"], "s1");
            assert_eq!(event["tool"], "db_select");
            assert_eq!(event["category"], "EMAIL");
            assert!(event.get("token").is_none());
            assert_eq!(event["token_digest"].as_str().unwrap().len(), 64);
            assert_eq!(event["count"], 1);
            assert!(!event.to_string().contains(&token));
            assert_eq!(event["form"], serde_json::to_value(form).unwrap());
            assert!(!event.to_string().contains("Acme.com"));
            assert!(!event.to_string().contains("acme.com"));
        }
    }
}

#[test]
fn missing_fallback_and_cross_conversation_or_agent_are_denied() {
    let (tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    for session in [None, Some(""), Some(" "), Some("mcp-session"), Some("s2")] {
        denied(decide(&manager, session, &json!({"q":token})));
    }
    // Even organization-visible mappings do not share user-input provenance.
    sql(&tmp, "UPDATE redaction_mappings SET token_scope = 'organization';");
    denied(manager.decide_tool_call("db_select", &json!({"q":token}), "other", Some("s1"),
        &Caller::owner("other")).unwrap());
    for session in [None, Some("mcp-session"), Some("")] {
        let token = mint(&manager, session, "Bob@Acme.com", user());
        assert!(!manager.vault().is_user_supplied(&token, "agnes", session.unwrap_or(""), &authority()).unwrap());
    }
    assert!(restores(&tmp).is_empty());
}

#[test]
fn database_tokens_and_literal_tokens_never_create_provenance() {
    let (tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", db());
    let output = manager.pipeline("agnes", Some("s1".into())).unwrap().redact(&token, &user()).unwrap();
    assert!(output.tokens_written.is_empty());
    denied(decide(&manager, Some("s1"), &json!({"q":token})));
    assert!(restores(&tmp).is_empty());
}

#[test]
fn one_bad_token_denies_whole_call_without_allowed_audits() {
    let (tmp, manager) = setup(RestoreForm::Original);
    let good = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    let bad = mint(&manager, Some("s1"), "Bob@Acme.com", db());
    for token in [bad, "<REDACT:EMAIL:11111111111111111111111111111111>".into()] {
        let args = json!({"q":[good, token]});
        denied(decide(&manager, Some("s1"), &args));
        assert_eq!(args["q"][0], good);
    }
    assert!(restores(&tmp).is_empty());
}

#[test]
fn expired_mapping_provenance_and_vault_errors_deny() {
    for statement in [
        "UPDATE redaction_mappings SET expires_at = 0;",
        "UPDATE user_supplied SET expires_at = 0;",
        "DROP TABLE user_supplied;",
        "UPDATE redaction_mappings SET original_enc = 'broken';",
    ] {
        let (tmp, manager) = setup(RestoreForm::Original);
        let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
        sql(&tmp, statement);
        denied(decide(&manager, Some("s1"), &json!({"q":token})));
        assert!(restores(&tmp).is_empty());
    }
}

#[test]
fn any_and_all_scopes_remain_required() {
    for scope in [RestoreScope::AnyScope { scope: "FinanceRead".into() },
        RestoreScope::AllScopes { scopes: vec!["FinanceRead".into(), "CrmRead".into()] }]
    {
        let (tmp, manager) = setup(RestoreForm::Original);
        let token = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
        manager.vault().insert_mapping_with_provenance(token, "Alice@Acme.com", "agnes", None,
            "EMAIL", "scope-fixture", &scope, true, 24, "employee", Some(("s1", &authority()))).unwrap();
        denied(decide(&manager, Some("s1"), &json!({"q":token})));
        assert!(restores(&tmp).is_empty());
        let allowed = manager.decide_tool_call_with_context("db_select", &json!({"q":token}), "agnes", Some("s1"),
            &Caller::agent("agnes", vec!["FinanceRead".into(), "CrmRead".into()]), Some(&authority())).unwrap();
        assert!(matches!(allowed, EgressDecision::Allow { .. }));
    }
}

#[test]
fn audit_failure_and_untrusted_transport_deny() {
    let (tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    denied(manager.decide_tool_call_with_context("db_select", &json!({"q":token}), "agnes", Some("s1"),
        &Caller::owner("agnes"), None).unwrap());
    assert!(restores(&tmp).is_empty());
    // A directory at the audit path forces a durable-write error.
    let path = tmp.path().join("redaction/audit.jsonl");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    denied(decide(&manager, Some("s1"), &json!({"q":token})));
}

#[test]
fn user_provenance_is_atomic_and_has_mapping_ttl() {
    let (tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    let conn = rusqlite::Connection::open(tmp.path().join("redaction/vault.db")).unwrap();
    let same: bool = conn.query_row("SELECT u.expires_at = m.expires_at FROM user_supplied u
        JOIN redaction_mappings m ON u.token = m.token AND u.agent_id = m.agent_id", [], |r| r.get(0)).unwrap();
    assert!(same);
    assert!(manager.vault().is_user_supplied(&token, "agnes", "s1", &authority()).unwrap());
    sql(&tmp, "DROP TABLE user_supplied;");
    let before: i64 = conn.query_row("SELECT COUNT(*) FROM redaction_mappings", [], |r| r.get(0)).unwrap();
    assert!(manager.pipeline("agnes", Some("s1".into())).unwrap().redact("Bob@Acme.com", &user()).is_err());
    let after: i64 = conn.query_row("SELECT COUNT(*) FROM redaction_mappings", [], |r| r.get(0)).unwrap();
    assert_eq!(before, after);
}

#[test]
fn native_allowlist_restores_but_wildcard_and_legacy_owner_restore_do_not() {
    let (_tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    let args = json!({"q":token});
    let caller = Caller::agent("agnes", vec![]);
    for tool in USER_SUPPLIED_RESTORE_TOOLS {
        let ev = EgressEvaluator::new(HashMap::from([((*tool).into(), ToolEgressRule {
            restore_args: RestoreArgsMode::UserSupplied, restore_form: RestoreForm::Original,
            audit_reveal: false,
        })]));
        assert!(matches!(ev.decide_with_context(tool, &args, "agnes", Some("s1"), &caller,
            manager.vault(), manager.audit_sink().as_ref(), Some(&authority())).unwrap(), EgressDecision::Allow { .. }));
    }
    for (key, mode) in [("db_*", RestoreArgsMode::UserSupplied), ("db_select", RestoreArgsMode::Restore)] {
        let ev = EgressEvaluator::new(HashMap::from([(key.into(), ToolEgressRule {
            restore_args: mode, restore_form: RestoreForm::Original, audit_reveal: false,
        })]));
        denied(ev.decide("db_select", &args, "agnes", Some("s1"), &caller,
            manager.vault(), manager.audit_sink().as_ref()).unwrap());
    }
}

#[test]
fn provenance_binds_exact_principal_and_incarnation_even_for_owner() {
    let (_tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    let args = json!({"q":token});
    for identity in [
        crate::UserInputAuthority { principal_id:"user:bob".into(), ..authority() },
        crate::UserInputAuthority { conversation_incarnation:"generation-2".into(), ..authority() },
        crate::UserInputAuthority { principal_id:String::new(), ..authority() },
        crate::UserInputAuthority { conversation_incarnation:String::new(), ..authority() },
    ] {
        for caller in [Caller::owner("agnes"), Caller::agent("agnes", vec!["RedactionAdmin".into()])] {
            denied(manager.decide_tool_call_with_context("db_select", &args, "agnes", Some("s1"),
                &caller, Some(&identity)).unwrap());
        }
    }
    // The convenience API does not infer authority from a non-empty session.
    denied(manager.decide_tool_call("db_select", &args, "agnes", Some("s1"), &Caller::owner("agnes")).unwrap());
    assert!(matches!(decide(&manager, Some("s1"), &args), EgressDecision::Allow { .. }));
}

#[test]
fn legacy_and_unattested_input_never_authorize_restore() {
    let (tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    sql(&tmp, "UPDATE user_supplied SET principal_id='', conversation_incarnation='';");
    denied(decide(&manager, Some("s1"), &json!({"q":token})));
    let token = mint(&manager, Some("s1"), "Bob@Acme.com",
        Source::UserChannelInput { channel_id:"webchat".into(), authority:None });
    denied(decide(&manager, Some("s1"), &json!({"q":token})));
}

#[test]
fn independent_suppliers_keep_independent_provenance_rows() {
    let (_tmp, manager) = setup(RestoreForm::Original);
    let token = mint(&manager, Some("s1"), "Alice@Acme.com", user());
    let bob = crate::UserInputAuthority { principal_id:"user:bob".into(), ..authority() };
    assert_eq!(token, mint(&manager, Some("s1"), "Alice@Acme.com",
        Source::UserChannelInput { channel_id:"webchat".into(), authority:Some(bob.clone()) }));
    for identity in [authority(), bob] {
        assert!(matches!(manager.decide_tool_call_with_context("db_select", &json!({"q":token}),
            "agnes", Some("s1"), &Caller::agent("agnes", vec![]), Some(&identity)).unwrap(),
            EgressDecision::Allow { .. }));
    }
}
