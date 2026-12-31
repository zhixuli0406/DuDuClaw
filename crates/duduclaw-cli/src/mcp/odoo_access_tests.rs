//! RM-141 permission-mode contracts. Gateway decisions alone select the mode.
use super::odoo_access::*;
use super::odoo_identity_client::{IdentityKind, IdentityPermission, OdooIdentity};
use duduclaw_odoo::{access_policy::*, rpc::Protocol};
use serde_json::json;

fn identity(permission: IdentityPermission) -> OdooIdentity {
    OdooIdentity { kind: IdentityKind::Personal, permission, user_id: Some("alice".into()),
        url: None, db: None, server_fp: None, protocol: Some(duduclaw_odoo::rpc::Protocol::JsonRpc), odoo_uid: Some(7), login: Some("alice".into()), rev: Some(1), secret: None }
}

fn policy() -> ToolPolicy {
    ToolPolicy {
        person_key: false,
        agent_id: "bot".into(), agent: duduclaw_odoo::AgentOdooConfig::default(),
        access: OdooAccessConfig::parse_config_toml("[odoo_access]\npermission_mode='follow_odoo_account'\npermission_mode_ack={by='owner',at='2026-11-01T00:00:00Z'}\nalways_refuse=[]").unwrap(),
        global: duduclaw_odoo::OdooConfig::default(),
        identities: PossibleIdentities { avatar_has_owner: true, owner_has_personal_credential: true, ..Default::default() },
    }
}

#[test]
fn all_modes_enforce_fixed_and_admin_refusals() {
    for permission in [IdentityPermission::Follow, IdentityPermission::Engine, IdentityPermission::ReadOnly] {
        let mut p = policy();
        for model in ["ir.attachment", "ir.model.fields", "ir.model", "ir.model.access", "ir.model.data", "ir.model.constraint", "mail.template", "mail.message", "ir.rule", "res.users.apikeys"] {
            let error = p.check_call("odoo_write", &json!({"model":model}), Some(&identity(permission))).unwrap_err();
            assert!(error.starts_with("DuDuClaw 不讓 AI 做這件事："), "{error}");
        }
        p.access.always_refuse = vec!["write:res.partner".into()];
        let error = p.check_call("odoo_write", &json!({"model":"res.partner"}), Some(&identity(permission))).unwrap_err();
        assert!(error.contains("一律不允許"), "{error}");
    }
}

#[test]
fn decision_engine_never_inherits_follow_and_read_only_refuses_write() {
    let p = policy();
    let params = json!({"model":"res.partner"});
    assert!(p.check_call("odoo_write", &params, Some(&identity(IdentityPermission::Follow))).is_ok());
    assert!(p.check_call("odoo_write", &params, Some(&identity(IdentityPermission::Engine))).is_err());
    assert!(p.check_call("odoo_write", &params, Some(&identity(IdentityPermission::ReadOnly))).unwrap_err().contains("唯讀"));
}

#[test]
fn bound_preconnect_intersects_all_engine_gates_even_with_possible_follow() {
    let mut p = policy();
    let bound = |p: &ToolPolicy, tool: &str, params: &serde_json::Value| {
        p.data_preconnect_bound(tool, params, None, Protocol::JsonRpc)
    };
    // Exercise the explicit bound API without relying on an isolation task local.
    let read = json!({"model":"crm.lead","method":"read"});
    assert!(bound(&p, "odoo_execute", &read).is_ok());
    for (model, method) in [("crm.lead", "unlink"), ("res.partner", "read"),
        ("ir.model", "write"), ("res.users.apikeys", "create"), ("crm.lead", "message_post")] {
        assert!(bound(&p, "odoo_execute", &json!({"model":model,"method":method})).is_err());
    }
    p.agent.allowed_models = vec!["sale.order".into()];
    assert!(p.data_preconnect("odoo_execute", &read, None).is_ok());
    assert!(bound(&p, "odoo_execute", &read).is_err());
    p.agent.allowed_models.clear();
    p.agent.allowed_actions = vec!["write:crm.lead".into()];
    assert!(bound(&p, "odoo_execute", &read).is_err());
    p.agent.allowed_actions.clear();
    p.access.always_refuse = vec!["*:crm.lead".into()];
    assert!(bound(&p, "odoo_execute", &read).unwrap_err().contains("一律不允許"));
    p.access.always_refuse.clear();
    p.global.features_crm = false;
    assert!(bound(&p, "odoo_crm_leads", &json!({})).is_err());
    p.global.features_crm = true;
    let attach = json!({"model":"crm.lead","res_id":9,"file":"x.pdf"});
    assert!(p.data_preconnect("odoo_attachment_add", &attach, None).is_ok());
    assert!(bound(&p, "odoo_attachment_add", &attach).is_err());
    p.agent.allowed_actions = vec!["attach:crm.lead".into(), "attach:res.partner".into()];
    assert!(bound(&p, "odoo_attachment_add", &attach).is_ok());
    assert!(bound(&p, "odoo_attachment_add",
        &json!({"model":"res.partner","res_id":9,"file":"x.pdf"})).is_err());
    assert!(bound(&p, "odoo_unknown", &json!({})).is_err());
}

#[test]
fn listing_and_dispatch_share_possible_identity_matrix() {
    for personal in [false, true] {
        for own in [false, true] {
            for company in [false, true] {
                for readonly in [false, true] {
                    let mut p = policy();
                    p.identities.owner_has_personal_credential = personal;
                    p.identities.has_agent_credential = own;
                    p.access.company_key_agents = if company { vec!["bot".into()] } else { vec![] };
                    p.agent.permission_override = readonly.then(|| "read_only".into());
                    for tool in ["odoo_search", "odoo_create", "odoo_write", "odoo_execute",
                        "odoo_activity_create", "odoo_note_post", "odoo_message_send", "odoo_attachment_add"] {
                        let params = json!({"model":"res.partner", "method":"write"});
                        assert_eq!(p.listed(tool, Some(&params)), p.precheck(tool, &params, Some(Protocol::JsonRpc)).is_ok(),
                            "{tool}: personal={personal}, own={own}, company={company}, readonly={readonly}");
                    }
                    assert!(p.listed("odoo_search", None));
                    assert_eq!(p.listed("odoo_write", None), personal && !readonly);
                }
            }
        }
    }
}

#[test]
fn writeback_policy_uses_semantic_verbs_and_exact_dedicated_tokens() {
    let params = json!({"model":"crm.lead", "res_id":1, "summary":"test", "body":"test"});
    for (tool, verb) in [("odoo_activity_create", "activity"), ("odoo_note_post", "note"), ("odoo_message_send", "message"), ("odoo_attachment_add", "attach")] {
        let mut p = policy();
        assert!(p.listed(tool, None));
        assert!(p.check_call(tool, &params, Some(&identity(IdentityPermission::Follow))).is_ok());
        p.access.permission_mode = PermissionMode::Engine;
        p.agent.allowed_models = vec!["crm.lead".into()];
        for token in [verb.to_string(), format!("{verb}:*"), format!("{verb}:crm.lead.extra")] {
            p.agent.allowed_actions = vec![token];
            assert!(!p.listed(tool, None));
            assert!(p.check_call(tool, &params, Some(&identity(IdentityPermission::Engine))).is_err());
        }
        p.agent.allowed_actions = vec![format!("{verb}:crm.lead")];
        assert!(p.listed(tool, None));
        assert!(p.check_call(tool, &params, Some(&identity(IdentityPermission::Engine))).is_ok());
        assert!(p.check_call(tool, &params, Some(&identity(IdentityPermission::ReadOnly))).is_err());
        p.access.permission_mode = PermissionMode::FollowOdooAccount;
        p.access.always_refuse = vec![format!("{verb}:*")];
        assert!(!p.listed(tool, None));
        assert!(p.check_call(tool, &params, Some(&identity(IdentityPermission::Follow))).unwrap_err().contains("一律不允許"));
    }
    let p = policy();
    assert!(p.check_call("odoo_execute", &json!({"model":"crm.lead","method":"message_post"}),
        Some(&identity(IdentityPermission::Follow))).unwrap_err().contains("DuDuClaw 不讓"));
}

#[test]
fn broken_access_and_unreadable_database_fail_closed() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[odoo_access]\nalways_refuse=42").unwrap();
    assert!(ToolPolicy::load(home.path(), "bot").is_err());
    let facts = personal_facts(home.path(), "bot");
    assert!(!facts.avatar_has_owner && !facts.owner_has_personal_credential && !facts.requester_has_personal_credential);
    assert!(!home.path().join("users.db").exists());
}

#[test]
fn visitor_never_receives_operator_errors() {
    for session in ["odoolivechat:site:42", "widget-visitor:42"] {
        let value = sanitize_for_session(super::mcp_error("你的 Odoo 帳號（alice）沒有權限；請找管理員"), Some(session));
        let text = value.to_string();
        assert!(!text.contains("alice") && !text.contains("管理員"));
        assert_eq!(value["isError"], true);
    }
    assert!(sanitize_for_session(super::mcp_error("operator"), Some("webchat:owner")).to_string().contains("operator"));
}

/// Deliberately no secret_ct column: availability queries must not need it.
pub(super) fn personal_db(home: &std::path::Path, agent: &str, credential: bool) {
    let db = rusqlite::Connection::open(home.join("users.db")).unwrap();
    db.execute_batch("CREATE TABLE users(id TEXT PRIMARY KEY,status TEXT,avatar_agent_id TEXT,credential_epoch INTEGER);
        CREATE TABLE user_agent_bindings(user_id TEXT,agent_name TEXT,access_level TEXT);
        CREATE TABLE member_odoo_credentials(user_id TEXT,state TEXT,credential_epoch INTEGER);").unwrap();
    db.execute("INSERT INTO users VALUES('alice','active',?1,1)", [agent]).unwrap();
    db.execute("INSERT INTO user_agent_bindings VALUES('alice',?1,'owner')", [agent]).unwrap();
    if credential {
        db.execute("INSERT INTO member_odoo_credentials VALUES('alice','ok',1)", []).unwrap();
    }
}

#[test]
fn availability_uses_active_avatar_binding_and_credential_metadata_only() {
    let home = tempfile::tempdir().unwrap();
    personal_db(home.path(), "bot", true);
    let facts = personal_facts(home.path(), "bot");
    assert!(facts.avatar_has_owner && facts.owner_has_personal_credential);
    assert!(!facts.requester_has_personal_credential);
    let db = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    db.execute("UPDATE member_odoo_credentials SET credential_epoch=0", []).unwrap();
    assert!(!personal_facts(home.path(), "bot").owner_has_personal_credential);
    db.execute("UPDATE users SET status='suspended'", []).unwrap();
    assert!(!personal_facts(home.path(), "bot").avatar_has_owner);
}

#[test]
fn read_only_intersects_personal_policy_and_hides_execute_even_for_read_method() {
    let mut p = policy();
    p.agent.allowed_models = vec!["crm.lead".into()];
    p.agent.permission_override = Some("read_only".into());
    let read = json!({"model":"res.partner"});
    assert!(p.listed("odoo_search", Some(&read)));
    assert!(p.check_call("odoo_search", &read, Some(&identity(IdentityPermission::ReadOnly))).is_ok());
    assert!(p.check_call("odoo_execute", &json!({"model":"res.partner","method":"read"}),
        Some(&identity(IdentityPermission::ReadOnly))).is_err());
}

#[test]
fn exact_and_segment_refusals_and_feature_switches_apply_in_follow() {
    let mut p = policy();
    let follow = identity(IdentityPermission::Follow);
    let adjacent = json!({"model":"res.partnership"});
    assert!(p.check_call("odoo_write", &adjacent, Some(&follow)).is_err());
    // Enable writes in Other so the allowed sibling exercises the segment rule.
    p.access.module_permissions = Some(toml::from_str("[other]\nwrite=true").unwrap());
    p.access.always_refuse = vec!["write:res.partner.*".into()];
    for (model, allowed) in [("res.partner", true), ("res.partner.child", false), ("res.partnership", true)] {
        assert_eq!(p.check_call("odoo_write", &json!({"model":model}), Some(&follow)).is_ok(),
            allowed, "{model}");
    }
    p.access.module_permissions = None;
    assert!(p.check_call("odoo_crm_leads", &json!({}), Some(&follow)).is_ok());
    p.global.features_crm = false;
    assert!(!p.listed("odoo_crm_leads", None));
    assert!(p.check_call("odoo_crm_leads", &json!({}), Some(&identity(IdentityPermission::Follow))).is_err());
}

#[test]
fn person_policy_never_uses_employee_tables_or_engine() {
    let mut p = policy();
    p.person_key = true;
    p.agent.allowed_models = vec!["employee.only".into()];
    p.agent.allowed_actions = vec!["read:employee.only".into()];
    p.access.always_refuse = vec!["unlink:*".into()];
    for permission in [IdentityPermission::Follow, IdentityPermission::ReadOnly] {
        let decision = identity(permission);
        assert!(p.check_call("odoo_search", &json!({"model":"res.partner"}), Some(&decision)).is_ok());
        for tool in ["odoo_create", "odoo_write", "odoo_activity_create", "odoo_note_post"] {
            assert_eq!(p.check_call(tool, &json!({"model":"res.partner"}), Some(&decision)).is_ok(),
                permission == IdentityPermission::Follow, "{tool}");
        }
        assert!(p.common("res.partner", "unlink").unwrap_err().contains("一律不允許"));
        for tool in ["odoo_execute", "odoo_report", "odoo_connect", "odoo_message_send", "odoo_attachment_add"] {
            assert!(p.check_call(tool, &json!({"model":"res.partner"}), Some(&decision)).is_err());
        }
    }
    let follow = identity(IdentityPermission::Follow);
    for model in ["ir.model", "ir.model.fields", "ir.model.access", "ir.model.data", "ir.model.constraint", "mail.template", "mail.message", "ir.rule"] {
        assert!(p.check_call("odoo_write", &json!({"model":model}), Some(&follow)).unwrap_err()
            .starts_with("DuDuClaw 不讓 AI 做這件事："));
    }
    assert!(p.check_call("odoo_search", &json!({"model":"res.partner"}), None).is_err());
    assert!(p.check_call("odoo_search", &json!({"model":"res.partner"}), Some(&identity(IdentityPermission::Engine))).is_err());
}


#[test]
fn preconnect_distinguishes_member_credentials_off_from_missing_connection() {
    let mut p = policy();
    p.identities.owner_has_personal_credential = false;
    let params = json!({"model":"crm.lead"});
    assert_eq!(p.data_preconnect("odoo_search", &params, None).unwrap_err(), MEMBER_CREDENTIALS_OFF);
    p.global.member_credentials = true;
    assert_eq!(p.data_preconnect("odoo_search", &params, None).unwrap_err(),
        format!("Odoo not connected. {}", not_connected_message(true)));
    p.global.member_credentials = false;
    p.identities.avatar_has_owner = false;
    p.agent.act_as_requester = true;
    assert_eq!(p.data_preconnect("odoo_search", &params, None).unwrap_err(), MEMBER_CREDENTIALS_OFF);
    p.agent.act_as_requester = false;
    assert_eq!(p.data_preconnect("odoo_search", &params, None).unwrap_err(),
        format!("Odoo not connected. {}", not_connected_message(false)));
}

#[test]
fn selected_transport_controls_list_precheck_and_execution() {
    let write = json!({"model":"crm.lead"});
    for global in ["JSONRPC", "JSON2"] {
        let mut p = policy();
        p.global.protocol = global.into();
        p.identities.has_agent_credential = global == "JSONRPC";
        assert_eq!(p.listed("odoo_crm_create_lead", Some(&write)), global == "JSONRPC");
        p.identities.has_agent_credential = true;
        assert!(p.listed("odoo_crm_create_lead", Some(&write)));
        assert!(p.data_preconnect("odoo_crm_create_lead", &write, None).is_ok());
        p.agent.allowed_actions = vec!["read".into()];
        if global == "JSON2" {
            assert!(!p.listed("odoo_crm_create_lead", Some(&write)));
            assert!(p.data_preconnect("odoo_crm_create_lead", &write, None).is_err());
        }
        p.agent.allowed_actions.clear();
        assert!(p.listed("odoo_crm_leads", Some(&write)));

        for (kind, selected, allowed) in [
            (IdentityKind::Agent, Some(Protocol::JsonRpc), true),
            (IdentityKind::Company, Some(Protocol::Json2), false),
            (IdentityKind::Company, None, false),
            (IdentityKind::Personal, Some(Protocol::Json2), false),
            (IdentityKind::Personal, Some(Protocol::JsonRpc), true),
        ] {
            let mut decision = identity(IdentityPermission::Engine);
            decision.kind = kind;
            decision.protocol = selected;
            assert_eq!(p.listed_for("odoo_crm_create_lead", Some(&write), selected), allowed);
            if selected.is_some() {
                assert_eq!(p.precheck("odoo_crm_create_lead", &write, selected).is_ok(), allowed);
            }
            assert_eq!(p.check_call("odoo_crm_create_lead", &write, Some(&decision)).is_ok(), allowed);
            assert_eq!(p.check_call("odoo_crm_leads", &write, Some(&decision)).is_ok(), selected.is_some());
            assert_eq!(p.check_call("odoo_status", &json!({}), Some(&decision)).is_ok(), selected.is_some());
        }
        assert!(p.data_preconnect_bound("odoo_crm_create_lead", &write, None, Protocol::Json2).is_err());
        assert!(p.data_preconnect_bound("odoo_crm_create_lead", &write, None, Protocol::JsonRpc).is_ok());
    }
}

#[test]
fn module_and_read_only_guards_apply_before_mode_selection_and_to_related_targets() {
    let mut p = policy();
    p.access.module_permissions = Some(toml::from_str("[accounting]\nread=true\ncreate=true\nwrite=true").unwrap());
    let args = json!({"model":"account.move","method":"action_post","ids":"[9]"});
    assert!(p.check_call("odoo_execute", &args, Some(&identity(IdentityPermission::Engine))).is_err());
    assert!(duduclaw_odoo::check_blocklist("account.move", duduclaw_odoo::AccessKind::Mutate, &[]).is_err());
    p.agent.unblock_models = Some(vec!["account.move".into()]);
    for permission in [IdentityPermission::Engine, IdentityPermission::Follow] {
        let identity = identity(permission);
        assert!(p.check_call("odoo_execute", &args, Some(&identity)).is_ok());
        p.access.read_only_models = vec!["account.move".into()];
        assert!(p.check_call("odoo_execute", &args, Some(&identity)).is_err());
        assert!(p.check_call("odoo_attachment_add", &json!({"model":"account.move"}), Some(&identity)).is_err());
        assert!(p.common("account.move", "read").is_ok());
        p.access.read_only_models.clear();
    }
    p.agent.read_only_models = vec!["account.move.line".into()];
    assert!(p.common("account.move", "write").is_ok());
    assert!(p.common("account.move.line", "create").is_err());
    assert!(p.common("account.move.line", "write").is_err());
    p.access.module_permissions = None;
    assert!(p.check_call("odoo_execute", &args, Some(&identity(IdentityPermission::Follow))).is_err());
    assert!(p.common("x_custom_ledger", "write").is_err());
}

#[test]
fn execute_high_risk_default_cannot_be_downgraded_by_action_rules() {
    use super::approval::{OdooApprovalMode, static_gate_flags};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("agent.toml"),
        "[capabilities]\naction_rules=[{tool='odoo_execute',verdict='allow'}]").unwrap();
    for (model, method) in [
        ("account.move", "action_post"), ("account.move", "button_draft"),
        ("account.move", "button_cancel"), ("account.move", "action_confirm"),
        ("account.payment", "action_draft"), ("account.payment", "action_cancel"),
        ("account.payment", "action_validate"), ("purchase.order", "button_confirm"),
        ("purchase.order", "action_cancel"), ("sale.order", "action_cancel"),
    ] {
        let call = json!({"arguments":{"model":model,"method":method,"ids":"[9]"}});

        assert!(static_gate_flags(dir.path(), "odoo_execute", &call, OdooApprovalMode::Engine).0);
    }
}

fn standard_accounting_policy() -> ToolPolicy {
    let mut p = policy();
    p.access.permission_mode = PermissionMode::Engine;
    p.access.module_permissions = Some(toml::from_str(
        "[accounting]\nread=true\ncreate=true\nwrite=true\n[admin_settings]\nread=false",
    ).unwrap());
    p.agent.unblock_models = Some(vec!["account.move".into(), "account.move.line".into()]);
    p
}

#[test]
fn payment_confirm_permission_cannot_authorize_posting_a_move() {
    use super::approval::{OdooApprovalMode, odoo_requires_approval, reject_denied_odoo_action};
    use duduclaw_odoo::module_policy::{HighRiskActionKind, HighRiskActionPolicy, OdooHighRiskActions};

    let p = standard_accounting_policy();
    let tool = "odoo_account_move_state";
    let confirm = json!({"model":"account.move","action":"confirm","ids":[12]});
    let post = json!({"model":"account.move","action":"post","ids":[12]});
    let engine = identity(IdentityPermission::Engine);
    assert!(!p.listed_for(tool, Some(&confirm), Some(Protocol::JsonRpc)));
    assert!(p.check_call(tool, &confirm, Some(&engine)).is_err());
    assert!(reject_denied_odoo_action(std::path::Path::new(""), "bot", tool, &confirm).is_err());
    assert_eq!(high_risk_action(tool, &post), Some(HighRiskActionKind::Post));
    let mode = OdooApprovalMode::Configured {
        follow: false,
        actions: OdooHighRiskActions {
            post: HighRiskActionPolicy::RequireApproval,
            confirm: HighRiskActionPolicy::AllowAuto,
            ..Default::default()
        },
    };
    assert!(odoo_requires_approval(tool, &json!({"arguments":post}), mode));
    let payment = json!({"model":"account.payment","action":"confirm","ids":[12]});
    assert_eq!(high_risk_action(tool, &payment), Some(HighRiskActionKind::Confirm));
    assert!(!odoo_requires_approval(tool, &json!({"arguments":payment}), mode));
}

#[test]
fn accounting_host_preflights_do_not_require_admin_settings_grants() {
    let mut p = standard_accounting_policy();
    let detail = "odoo_account_move_get";
    let detail_args = json!({"move_id":12});
    let journal = "odoo_account_journal_entry_create";
    let journal_args = json!({"journal_id":5,"date":"2026-12-31","lines":[
        {"account_id":4,"debit":100,"credit":0},{"account_id":3,"debit":0,"credit":100}
    ]});
    assert!(p.common("ir.attachment", "search_read").is_err());
    assert!(p.common("res.company", "read").is_err());
    assert!(p.accounting_attachment_metadata_allowed());
    for (tool, args) in [(detail, &detail_args), (journal, &journal_args)] {
        assert!(p.listed_for(tool, None, Some(Protocol::JsonRpc)));
        assert!(p.data_preconnect_bound(tool, args, None, Protocol::JsonRpc).is_ok());
    }

    p.access.always_refuse = vec!["*:ir.attachment".into(), "*:res.company".into()];
    assert!(!p.accounting_attachment_metadata_allowed());
    assert!(p.listed_for(detail, None, Some(Protocol::JsonRpc)));
    assert!(p.data_preconnect_bound(detail, &detail_args, None, Protocol::JsonRpc).is_ok());
    assert!(!p.listed_for(journal, None, Some(Protocol::JsonRpc)));
    assert!(p.data_preconnect_bound(journal, &journal_args, None, Protocol::JsonRpc).is_err());
}

#[test]
fn using_read_only_taxes_is_allowed_on_invoice_and_bill_drafts() {
    let mut p = standard_accounting_policy();
    p.access.read_only_models = vec!["account.tax".into()];
    let create = "odoo_account_move_draft_create";
    let update = "odoo_account_move_draft_update";
    assert!(p.common("account.tax", "write").is_err());
    for kind in ["out_invoice", "in_invoice"] {
        let args = json!({"move_type":kind,"partner_id":8,"lines":[
            {"account_id":4,"quantity":1,"price_unit":100,"tax_ids":[2]}
        ]});
        assert!(p.listed_for(create, Some(&args), Some(Protocol::JsonRpc)));
        assert!(p.data_preconnect_bound(create, &args, None, Protocol::JsonRpc).is_ok());
    }
    let args = json!({"move_id":12,"invoice_line_ids":[[1,21,{"tax_ids":[2]}]]});
    assert!(p.listed_for(update, Some(&args), Some(Protocol::JsonRpc)));
    assert!(p.data_preconnect_bound(update, &args, None, Protocol::JsonRpc).is_ok());

    p.access.always_refuse = vec!["*:account.tax".into()];
    assert!(p.data_preconnect_bound(update, &args, None, Protocol::JsonRpc).is_err());
    let without_taxes = json!({"move_id":12,"ref":"INV-1"});
    assert!(p.data_preconnect_bound(update, &without_taxes, None, Protocol::JsonRpc).is_ok());
}
