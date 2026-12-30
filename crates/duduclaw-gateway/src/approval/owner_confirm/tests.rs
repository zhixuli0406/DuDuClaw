use super::*;
use super::super::{ApprovalRecord, ConversationAudience, RequestKind, action_grant::ActionGrant,
    mail_requester::tests::Fixture, payload_hash, policy_revision};
use duduclaw_auth::{AccessLevel, UserStatus};
use duduclaw_knowledge::requester::RequesterIdentity;
use serde_json::json;

fn record(tool: &str) -> ApprovalRecord {
    serde_json::from_value(json!({
        "id":uuid::Uuid::new_v4().to_string(), "agent_id":"alice", "action_kind":"bound_action",
        "summary":"test", "payload":{"name":tool, "arguments":{}}, "status":"pending",
        "created_at":chrono::Utc::now().to_rfc3339(), "ttl_seconds":300,
        "decided_at":null, "decided_by":null,
    })).unwrap()
}

// A readable config without the new table uses the company factory values.
fn fixture() -> Fixture {
    let f = Fixture::new();
    std::fs::write(f.home.path().join("config.toml"), "").unwrap();
    f
}

async fn bound(f: &Fixture, tool: &str) -> ApprovalRecord {
    let (id, _) = f.request(tool).await;
    f.broker.get(&id).await.unwrap().unwrap()
}

fn rebind(f: &Fixture, rec: &mut ApprovalRecord) {
    let tool = rec.payload["name"].as_str().unwrap();
    rec.payload["action_grant"] = ActionGrant::build(&rec.agent_id, tool, &rec.payload).to_json();
    let binding = rec.binding.as_mut().unwrap();
    binding.payload_hash = payload_hash(&rec.payload);
    binding.policy_revision = policy_revision(f.home.path(), &rec.agent_id).unwrap();
}

#[test]
fn category_table_exact_action_and_tool_pairs() {
    let f = fixture();
    use Category::*;
    for (tool, expected) in [
        ("mail_send", MailExternal), ("gmail_send_draft", MailExternal),
        ("google_chat_send", ChatOnBehalf), ("odoo_message_send", OdooMessage),
        ("drive_create_file", DriveWrite), ("drive_copy_file", DriveWrite),
        ("drive_update_file", DriveWrite), ("docs_insert_text", DriveWrite),
        ("docs_format", DriveWrite), ("sheets_add_sheet", DriveWrite),
        ("sheets_add_note", DriveWrite), ("drive_move_file", DriveWrite), ("drive_trash_file", DriveWrite),
        ("agent_remove", Delete), ("delete_cron_task", Delete), ("cancel_reminder", Delete),
        ("shared_wiki_delete", Delete), ("memory_invalidate_by_origin", Delete),
        ("calendar_delete_event", Delete), ("odoo_sale_confirm", OdooAccounting),
        ("odoo_account_move_state", OdooAccounting), ("odoo_account_payment_register", OdooAccounting),
        ("odoo_account_reconcile", OdooAccounting),
    ] {
        for kind in ["bound_action", "mcp_call"] {
            let mut rec = record(tool);
            rec.action_kind = kind.into();
            assert_eq!(category(f.home.path(), &rec), Some(expected), "{kind}/{tool}");
        }
    }
    for kind in ["bound_action", "mcp_call"] {
        for (model, method) in [
            ("account.move", "action_post"), ("account.payment", "action_draft"),
            ("account.payment", "action_cancel"), ("account.payment", "action_validate"),
            ("sale.order", "action_cancel"), ("purchase.order", "button_confirm"),
        ] {
            let mut rec = record("odoo_execute");
            rec.action_kind = kind.into();
            rec.payload["arguments"] = json!({"model":model,"method":method});
            assert_eq!(category(f.home.path(), &rec), Some(OdooAccounting), "{kind}/{model}/{method}");
        }
    }
    for tool in ["", "unknown", "mail_send_extra", "gmail_send_draft.evil", "MAIL_SEND",
        "mcp__duduclaw__mail_send", "mcp__third_party__send", "send_message",
        "odoo_create", "odoo_write", "odoo_execute", "docs_append", "gmail_create_draft"] {
        assert_eq!(category(f.home.path(), &record(tool)), None, "{tool}");
    }
    for kind in ["unknown", "bound_question", "mcp_install", "bound_action_extra", "MCP_CALL"] {
        let mut rec = record("mail_send");
        rec.action_kind = kind.into();
        assert_eq!(category(f.home.path(), &rec), None, "{kind}");
    }
    let mut rec = record("mail_send");
    rec.payload["name"] = json!(["mail_send"]);
    assert_eq!(category(f.home.path(), &rec), None);
}

#[tokio::test]
async fn factory_defaults_allow_mail_chat_but_not_odoo_message() {
    let f = fixture();
    for tool in ["mail_send", "gmail_send_draft", "google_chat_send"] {
        let rec = bound(&f, tool).await;
        let proof = eligible(f.home.path(), &rec).unwrap();
        assert_eq!(proof.user_id(), f.uid);
        assert_eq!(Some(proof.category()), category(f.home.path(), &rec));
    }
    for tool in ["odoo_message_send", "odoo_write", "odoo_sale_confirm", "calendar_delete_event",
        "mcp__external__send", "drive_create_file", "drive_copy_file", "drive_update_file",
        "docs_insert_text", "docs_format", "sheets_add_sheet", "sheets_add_note",
        "drive_move_file", "drive_trash_file"] {
        assert!(eligible(f.home.path(), &bound(&f, tool).await).is_none(), "{tool}");
    }
}

#[tokio::test]
async fn forbid_self_approval_routes_to_approver() {
    let f = fixture();
    for tool in ["mail_send", "gmail_send_draft", "google_chat_send"] {
        let mut rec = bound(&f, tool).await;
        for enabled in [false, true] {
            std::fs::write(f.home.path().join("config.toml"),
                format!("[approval]\nforbid_self_approval={enabled}\n")).unwrap();
            rebind(&f, &mut rec);
            assert_eq!(eligible(f.home.path(), &rec).is_some(), !enabled, "{tool}");
            if tool == "mail_send" {
                let binding = rec.binding.as_mut().unwrap();
                binding.environment_hash = super::super::mail_requester::environment_hash(
                    f.home.path(), &rec.agent_id, &binding.run_id).unwrap();
                assert_eq!(super::super::mail_requester::eligible(f.home.path(), &rec), !enabled);
            }
        }
    }
}

#[tokio::test]
async fn widget_session_never_private() {
    let f = fixture();
    let mut rec = bound(&f, "gmail_send_draft").await;
    let binding = rec.binding.as_mut().unwrap();
    binding.run_id = uuid::Uuid::new_v4().to_string();
    binding.decision_context.channel = "webchat".into();
    binding.decision_context.principal_id = f.uid.clone();
    let turn = binding.run_id.clone();
    assert!(eligible(f.home.path(), &rec).is_none(), "unregistered webchat");
    for who in [RequesterIdentity::Unknown,
        RequesterIdentity::DashboardUser { user_id:"someone-else".into() },
        RequesterIdentity::ChannelUser { channel:"webchat".into(), chat:"visitor".into(),
            sender:f.uid.clone(), user_id:Some(f.uid.clone()), attested_private:true }] {
        let _guard = crate::knowledge::turn_requesters::register(&rec.agent_id, &turn, who).unwrap();
        assert!(eligible(f.home.path(), &rec).is_none());
    }
    let _guard = crate::knowledge::turn_requesters::register(&rec.agent_id, &turn,
        RequesterIdentity::DashboardUser { user_id:f.uid.clone() }).unwrap();
    assert!(eligible(f.home.path(), &rec).is_some());
    rec.binding.as_mut().unwrap().conversation_audience = ConversationAudience::MultiParty;
    assert!(eligible(f.home.path(), &rec).is_none());
    rec.binding.as_mut().unwrap().conversation_audience = ConversationAudience::Private;
    rec.binding.as_mut().unwrap().decision_context.channel = "widget".into();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[tokio::test]
async fn on_behalf_mismatch_refused() {
    let f = fixture();
    let original = bound(&f, "mail_send").await;
    for principal in [None, Some("user:someone-else".into()), Some(f.uid.clone()), Some("system".into())] {
        let mut rec = original.clone();
        rec.on_behalf_of = principal;
        assert!(eligible(f.home.path(), &rec).is_none());
    }
}

#[tokio::test]
async fn dashboard_only_kind_never_owner() {
    let f = fixture();
    let original = bound(&f, "mail_send").await;
    let kinds = ["db_source_grant", crate::wiki_ingest::ACTION_KIND_KNOWLEDGE_QUARANTINE,
        crate::knowledge::add_source_approval::ACTION_KIND, super::super::WORKFLOW_ACTIVATION_KIND,
        crate::expert_skills::SKILLS_ACTION_KIND, crate::agent_files::approval::ACTION_KIND,
        crate::isolation_background::PERSONAL_DELEGATION_KIND, crate::org_change_approval::ACTION_KIND,
        crate::autopilot_approval::ACTION_KIND, crate::admin_ai::card::ACTION_KIND,
        super::super::cli_egress::KIND];
    for kind in kinds.into_iter().chain(super::super::operator_cli_gate::OPERATOR_CLI_KINDS.iter().map(|s| s.kind)) {
        let mut rec = original.clone();
        rec.action_kind = kind.into();
        assert!(eligible(f.home.path(), &rec).is_none(), "{kind}");
    }
}

#[tokio::test]
async fn rm143_receipt_never_owner() {
    use super::super::chat_admin::receipts::{self, Receipt};
    let f = fixture();
    let rec = bound(&f, "gmail_send_draft").await;
    assert!(eligible(f.home.path(), &rec).is_some());
    receipts::insert(&f.broker.store, &Receipt {
        proof_id: None,
        card_id:uuid::Uuid::new_v4().to_string(), approval_id:rec.id.to_string(), purpose:"rm143".into(),
        user_id:f.uid.clone(), channel:"telegram".into(), account:"bot".into(), principal:"human".into(),
        dm:"human".into(), message_id:Some("message".into()), digest:"digest".into(), tier:"T2".into(),
        status:"live".into(), valid_until:rec.deadline_rfc3339().unwrap(), sent_at:chrono::Utc::now().to_rfc3339(),
    }).await.unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    f.broker.store.conn.lock().await.execute("UPDATE chat_admin_cards SET status='retired'", []).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[tokio::test]
async fn unreadable_users_db_refused() {
    let f = fixture();
    let rec = bound(&f, "gmail_send_draft").await;
    assert!(eligible(f.home.path(), &rec).is_some());
    drop(f.db);
    let path = f.home.path().join("users.db");
    std::fs::remove_file(&path).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    assert!(!path.exists(), "eligibility must not create users.db");
    std::fs::write(&path, "not a sqlite database").unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[tokio::test]
async fn live_identity_and_access_are_required() {
    let f = fixture();
    let rec = bound(&f, "gmail_send_draft").await;
    f.db.bind_channel_identity(&f.uid, "line", "human", false).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    f.db.bind_channel_identity(&f.uid, "line", "human", true).unwrap();
    f.db.bind_agent(&f.uid, "alice", AccessLevel::Viewer).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    f.db.bind_agent(&f.uid, "alice", AccessLevel::Operator).unwrap();
    assert!(eligible(f.home.path(), &rec).is_some());
    f.db.set_user_status(&f.uid, UserStatus::Suspended).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[tokio::test]
async fn binding_and_grant_must_match() {
    let f = fixture();
    let original = bound(&f, "gmail_send_draft").await;
    for case in 0..12 {
        let mut rec = original.clone();
        match case {
            0 => rec.binding = None,
            1 => rec.request_kind = RequestKind::Question,
            2 => rec.binding.as_mut().unwrap().run_origin_kind = "workflow".into(),
            3 => rec.binding.as_mut().unwrap().actor_principal = "other".into(),
            4 => rec.binding.as_mut().unwrap().conversation_audience = ConversationAudience::MultiParty,
            5 => rec.payload["arguments"]["to"] = json!("changed@example.com"),
            6 => { // Even a recomputed payload hash cannot conceal a stale ActionGrant.
                rec.payload["arguments"]["to"] = json!("changed@example.com");
                rec.binding.as_mut().unwrap().payload_hash = payload_hash(&rec.payload);
            }
            7 => rec.payload["action_grant"] = json!(null),
            8 => rec.binding.as_mut().unwrap().expires_at = "2000-01-01T00:00:00Z".into(),
            9 => rec.binding.as_mut().unwrap().decision_context.principal_id = "other".into(),
            10 => rec.binding.as_mut().unwrap().policy_revision = "stale".into(),
            _ => rec.binding.as_mut().unwrap().run_origin_kind = "scheduled".into(),
        }
        assert!(eligible(f.home.path(), &rec).is_none(), "case {case}");
    }
}

async fn scheduled(f: &Fixture) -> (ApprovalRecord, crate::turn_context::TurnGuard,
    crate::execution_source::ExecutionSource) {
    let mut rec = bound(f, "mail_send").await;
    let mut row = crate::cron_store::CronTaskRow::new("owner-mail-cron".into(), "Report".into(),
        rec.agent_id.clone(), "0 9 * * 1".into(), "Send report".into());
    row.on_behalf_of = rec.on_behalf_of.clone();
    row.created_by_user_id = Some(f.uid.clone());
    let source = crate::execution_source::cron(&row).unwrap();
    let binding = rec.binding.as_mut().unwrap();
    binding.run_id = uuid::Uuid::new_v4().to_string();
    binding.run_origin_kind = "scheduled".into();
    binding.conversation_audience = ConversationAudience::MultiParty;
    binding.decision_context = super::super::DecisionContext {
        channel:"webchat".into(), account_id:"gateway".into(),
        conversation_id:format!("scheduled:{}:{}", source.kind, source.id), principal_id:f.uid.clone(),
    };
    let turn = binding.run_id.clone();
    let guard = crate::execution_source::scope(&rec.agent_id, Some(source.clone()), async {
        crate::turn_context::register(&rec.agent_id, &turn, "runtime:cron").unwrap()
    }).await;
    // Even a live source is insufficient without the gateway's exact receipt.
    assert!(eligible(f.home.path(), &rec).is_none());
    crate::execution_source::record_approval(f.home.path(), &rec, &source).await;
    assert!(eligible(f.home.path(), &rec).is_some());
    (rec, guard, source)
}

#[tokio::test]
async fn scheduled_with_attestation_is_owner_eligible() {
    let f = fixture();
    let (rec, _guard, _) = scheduled(&f).await;
    let proof = eligible(f.home.path(), &rec).unwrap();
    assert_eq!(proof.user_id(), f.uid);
    assert_eq!(proof.category(), Category::MailExternal);
}

#[tokio::test]
async fn scheduled_attestation_refuses_mismatched_employee_and_payload() {
    let f = fixture();
    let (rec, _guard, source) = scheduled(&f).await;
    let mut changed = rec.clone();
    changed.payload["arguments"]["body"] = json!("Different report 🐾");
    rebind(&f, &mut changed);
    assert!(changed.binding.as_ref().unwrap().validate(&changed.payload).is_ok());
    assert!(eligible(f.home.path(), &changed).is_none(), "even a newly hashed payload needs its own receipt");

    std::fs::create_dir_all(f.home.path().join("agents/other")).unwrap();
    std::fs::write(f.home.path().join("agents/other/agent.toml"), "[capabilities]\n").unwrap();
    f.db.bind_agent(&f.uid, "other", AccessLevel::Operator).unwrap();
    let mut changed = rec.clone();
    changed.agent_id = "other".into();
    changed.binding.as_mut().unwrap().actor_principal = "other".into();
    rebind(&f, &mut changed);
    let turn = changed.binding.as_ref().unwrap().run_id.clone();
    let _other = crate::execution_source::scope("other", Some(source), async {
        crate::turn_context::register("other", &turn, "runtime:cron").unwrap()
    }).await;
    assert!(changed.binding.as_ref().unwrap().validate(&changed.payload).is_ok());
    assert!(eligible(f.home.path(), &changed).is_none(), "another live employee cannot borrow the receipt");
    assert!(eligible(f.home.path(), &rec).is_some());
}

#[tokio::test]
async fn scheduled_attestation_refuses_replaced_or_ended_run() {
    let f = fixture();
    let (rec, guard, mut source) = scheduled(&f).await;
    source.revision_hash = crate::execution_source::skill_hash(b"changed definition");
    let turn = rec.binding.as_ref().unwrap().run_id.clone();
    let replacement = crate::execution_source::scope(&rec.agent_id, Some(source), async {
        crate::turn_context::register(&rec.agent_id, &turn, "runtime:cron").unwrap()
    }).await;
    assert!(eligible(f.home.path(), &rec).is_none(), "source revision must still match");
    drop(replacement);
    assert!(eligible(f.home.path(), &rec).is_some());
    drop(guard);
    assert!(eligible(f.home.path(), &rec).is_none(), "receipt cannot revive an ended run");
}

#[tokio::test]
async fn scheduled_attestation_refuses_expired_or_unreadable_receipt() {
    let f = fixture();
    let (rec, _guard, _) = scheduled(&f).await;
    let conn = crate::fs_safe::sqlite::open(f.home.path(), "execution_sources.db").unwrap();
    conn.execute("UPDATE execution_sources SET recorded_at=0", []).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    drop(conn);
    let path = crate::fs_safe::sqlite::database_path(f.home.path(), "execution_sources.db");
    std::fs::remove_file(&path).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
    assert!(!path.exists(), "eligibility never recreates receipt storage");
    std::fs::write(&path, "unreadable receipt").unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[tokio::test]
async fn unreadable_config_and_unsupported_policy_refused() {
    let f = fixture();
    let rec = bound(&f, "gmail_send_draft").await;
    let path = f.home.path().join("config.toml");
    for config in ["[broken", "approval=false", "[approval]\nforbid_self_approval='false'",
        "security=false", "[security]\nmail_requester_approval='true'",
        "[security]\nmail_requester_approval=false", "[approval.confirm_policy]\nmail_external='approver'",
        "[approval.confirm_policy]\nunknown='owner'"] {
        std::fs::write(&path, config).unwrap();
        assert!(eligible(f.home.path(), &rec).is_none(), "{config}");
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn dangling_config_symlink_is_not_a_default() {
    let f = fixture();
    let rec = bound(&f, "google_chat_send").await;
    std::fs::remove_file(f.home.path().join("config.toml")).unwrap();
    std::os::unix::fs::symlink(f.home.path().join("missing.toml"), f.home.path().join("config.toml")).unwrap();
    assert!(eligible(f.home.path(), &rec).is_none());
}

#[tokio::test]
async fn drive_write_keeps_existing_policy() {
    use crate::google_workspace::drive_write_policy::{self as policy, ApprovalMode, DriveWritePolicy};
    let f = fixture();
    let mut rec = bound(&f, "drive_create_file").await;
    for mode in [ApprovalMode::Member, ApprovalMode::MemberAndAdmin, ApprovalMode::None] {
        let mut drive = DriveWritePolicy::all_off();
        drive.create = true;
        drive.approval.create = mode;
        let ack = policy::sign(&drive, "admin-id", "admin@example.com", chrono::Utc::now());
        let mut config: toml::Table = "[integrations]\ngoogle_workspace=true\n[google]\n".parse().unwrap();
        config.get_mut("google").unwrap().as_table_mut().unwrap().insert("drive_write".into(), policy::render_section(&drive, &ack));
        std::fs::write(f.home.path().join("config.toml"), toml::to_string(&config).unwrap()).unwrap();
        rebind(&f, &mut rec);
        assert_eq!(eligible(f.home.path(), &rec).is_some(), mode == ApprovalMode::Member);
    }
}

#[tokio::test]
async fn company_and_agent_confirm_policy_revalidated() {
    let f = fixture();
    let mut rec = bound(&f, "gmail_send_draft").await;
    for (config, expected) in [
        ("[approval.confirm_policy]\nmail_external='approver'", false),
        ("[approval.confirm_policy]\nmail_external='approver'\n[approval.confirm_policy.agents.alice]\nmail_external='owner'", true),
        ("[approval.confirm_policy]\n[approval.confirm_policy.agents.bob]\nmail_external='approver'", true),
        ("[security]\nmail_requester_approval=false\n[approval.confirm_policy.agents.alice]\nmail_external='owner'", false),
        ("[approval.confirm_policy]\n[approval.confirm_policy.agents.bob]\nunknown='owner'", false),
    ] {
        std::fs::write(f.home.path().join("config.toml"), config).unwrap();
        rebind(&f, &mut rec);
        assert_eq!(eligible(f.home.path(), &rec).is_some(), expected, "{config}");
    }
    std::fs::remove_file(f.home.path().join("config.toml")).unwrap();
    rebind(&f, &mut rec);
    assert!(eligible(f.home.path(), &rec).is_some());
}

#[tokio::test]
async fn odoo_message_requires_explicit_owner_policy() {
    let f = fixture();
    let mut rec = bound(&f, "odoo_message_send").await;
    assert!(eligible(f.home.path(), &rec).is_none());
    std::fs::write(f.home.path().join("config.toml"),
        "[approval.confirm_policy]\nodoo_message='owner'").unwrap();
    rebind(&f, &mut rec);
    assert!(eligible(f.home.path(), &rec).is_some());
}

#[tokio::test]
async fn classified_mail_policy_applies_to_owner_and_legacy_decisions() {
    let f = fixture();
    for tool in ["mail_send", "gmail_send_draft"] {
        let mut rec = bound(&f, tool).await;
        rec.payload["arguments"]["to"] = json!("a@example.com");
        rec.payload["arguments"]["recipients"] = json!(["mail:a@example.com"]);
        for (inside, outside) in [("owner", "approver"), ("approver", "owner")] {
            std::fs::write(f.home.path().join("config.toml"), format!(
                "[approval.confirm_policy]\ninternal_domains=['example.com']\nmail_internal='{inside}'\nmail_external='{outside}'\n")).unwrap();
            rebind(&f, &mut rec);
            let binding = rec.binding.as_mut().unwrap();
            binding.environment_hash = super::super::mail_requester::environment_hash(
                f.home.path(), &rec.agent_id, &binding.run_id).unwrap();
            let proof = eligible(f.home.path(), &rec);
            assert_eq!(proof.is_some(), inside == "owner", "{tool}");
            if let Some(proof) = proof { assert_eq!(proof.category(), Category::MailInternal); }
            if tool == "mail_send" {
                assert_eq!(super::super::mail_requester::eligible(f.home.path(), &rec), inside == "owner");
            }
        }
        // Restore factory defaults for the next bound request.
        std::fs::write(f.home.path().join("config.toml"), "").unwrap();
    }
}
