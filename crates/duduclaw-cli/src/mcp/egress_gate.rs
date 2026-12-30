//! Deterministic, host-owned egress decision shared by the dispatcher and proxy.
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

#[cfg(test)]
pub(crate) use duduclaw_gateway::egress_gate::check;

pub(crate) fn model_visible_payload(response: &Value) -> bool {
    fn carries_data(value: &Value) -> bool {
        ["data", "content", "structuredContent"].iter().any(|key| value.get(key).is_some())
    }
    response.get("result").is_some_and(|result| result.is_object()
        && (result.get("isError").is_none() || result.get("isError") == Some(&Value::Bool(false))
            || carries_data(result)))
        || response.get("error").is_some_and(carries_data)
}

/// Positive, exact-name attestation of the built-in handler's completion
/// contract. These handlers map typed transport/local failures to isError=true.
/// Local queue/file tools attest durable admission, not later employee work.
/// Never infer completion from arbitrary content or a generic success shape:
/// search aggregators and background launchers can hide unfinished effects.
pub(crate) fn confirmed_sink_completion(tool: &str, response: &Value) -> bool {
    // The gateway reports Drive writes as confirmed only with an explicit ok.
    // Refusals and uncertain transport outcomes must not clear egress taint.
    if duduclaw_core::google_identity::is_drive_write_tool(tool) {
        return response.get("error").is_none() && response.get("result").is_some_and(|result|
            result.get("ok") == Some(&Value::Bool(true))
                && result.get("isError") != Some(&Value::Bool(true)));
    }
    let terminal_contract = matches!(tool,
        "send_message" | "send_photo" | "send_sticker" | "web_search"
        | "web_fetch_cached" | "web_extract"
        | "notion_search" | "notion_page_read" | "notion_page_append"
        | "github_search_issues" | "github_issue_read" | "github_pr_read" | "github_issue_comment"
        | "odoo_crm_create_lead" | "odoo_crm_leads" | "odoo_crm_update_stage"
        | "odoo_execute" | "odoo_inventory_check" | "odoo_inventory_products"
        | "odoo_invoice_list" | "odoo_partner_search" | "odoo_payment_status" | "odoo_report"
        | "odoo_account_move_get"
        | "odoo_account_move_draft_create"
        | "odoo_account_move_draft_update"
        | "odoo_account_payment_register"
        | "odoo_account_payment_create_draft"
        | "odoo_account_bank_statements"
        | "odoo_account_reconcile"
        | "odoo_account_journal_entry_create"
        | "odoo_account_move_state"
        | "odoo_account_master_read"
        | "odoo_account_report"
        | "odoo_sale_confirm" | "odoo_sale_create_quotation" | "odoo_sale_orders"
        | "odoo_schema_fields" | "odoo_search" | "odoo_create" | "odoo_write"
        | "transcribe_audio" | "meeting_transcribe" | "synthesize_speech" | "db_query" | "db_select" | "db_tables"
        | "calendar_create_event" | "calendar_list_events" | "docs_append" | "docs_create" | "docs_replace_text" | "sheets_create" | "sheets_update" | "gmail_send_draft" | "calendar_delete_event" | "calendar_update_event" | "docs_read"
        | "drive_read" | "drive_search" | "forms_get" | "forms_list_responses"
        | "google_chat_spaces" | "google_chat_messages" | "google_chat_send"
        | "gmail_create_draft" | "gmail_read" | "gmail_search" | "gtasks_complete"
        | "gtasks_create" | "gtasks_list" | "sheets_append" | "sheets_read" | "slides_read"
        | "mail_send" | "wiki_write" | "wiki_share" | "shared_skill_share"
        | "tasks_create" | "update_cron_task" | "create_reminder"
        | "send_to_agent" | "spawn_agent" | "team_handoff" | "responsibility_ask" | "ask_owner" | "goal_ask"
        | "skill_hub_install" | "knowledge_add_source" | "computer_navigate" | "computer_type" | "computer_login" | "os_notify"
    );
    terminal_contract && response.get("error").is_none()
        && response.get("result").is_some_and(|result| {
            result.is_object() && (result.get("isError").is_none()
                || result.get("isError") == Some(&Value::Bool(false)))
        })
}

/// A rejected/prepared call has not entered its private-data handler.
pub(crate) async fn cancel_before_dispatch(
    read: Option<duduclaw_gateway::egress_client::PrivateRead>, response: Value,
) -> Value {
    if let Some(read) = read { let _ = read.finish(false).await; }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn egress_error_payloads_taint_but_payloadless_failures_do_not() {
        for response in [
            json!({"result":{"content":[]}}),
            json!({"result":{"isError":true,"content":[{"text":"secret"}]}}),
            json!({"result":{"isError":true,"structuredContent":{"secret":42}}}),
            json!({"error":{"code":-1,"data":{"secret":42}}}),
        ] { assert!(model_visible_payload(&response)); }
        for response in [json!({"error":{"code":-1}}), json!({"result":{"isError":true}}), json!({"result":null})] {
            assert!(!model_visible_payload(&response));
        }
    }

    /// RM-130: the empty-error reason must be filled in only after this gate
    /// has counted the reply. Filling it into a content-less error would make
    /// it look payload-bearing, which is exactly why it runs last.
    #[test]
    fn egress_accounting_unchanged_for_empty_errors() {
        let raw = json!({"id":1,"result":{"isError":true}});
        let counted = model_visible_payload(&raw);
        assert!(!counted);
        let finished = crate::mcp_dispatch::finalize_tool_reply("db_query", false, raw.clone());
        assert_ne!(finished, raw, "the employee sees a reason");
        assert!(model_visible_payload(&finished), "so it must never be fed back into the gate");
        // The host-built helpers keep their accounting: an empty JSON-RPC
        // error stays payload-free, an empty tool_error already had `content`.
        assert!(!model_visible_payload(&crate::mcp_dispatch::jsonrpc_error(&json!(1), -1, "")));
        assert!(!model_visible_payload(&super::super::jsonrpc_error(&json!(1), -1, "")));
        let empty_tool_error = super::super::tool_error("");
        assert!(empty_tool_error["content"][0]["text"].as_str().unwrap().contains("no error message"));
        assert!(model_visible_payload(&json!({"result": super::super::tool_error("")})));
        assert!(model_visible_payload(&json!({"result": {"isError":true,"content":[{"type":"text","text":""}]}})));
    }
}

/// A host-owned immediate return before network or durable queue admission.
pub(crate) fn pre_dispatch_error(message: &str) -> Value {
    duduclaw_gateway::egress_client::builtin_not_dispatched();
    super::tool_error(message)
}

#[cfg(test)]
mod dispatch_observation_tests {
    use super::*;
    use duduclaw_gateway::egress_client::observe_builtin_dispatch;

    #[tokio::test]
    async fn egress_builtin_local_failures_attest_not_dispatched() {
        let home = tempfile::tempdir().unwrap();
        let http = reqwest::Client::new();
        for channel in ["telegram", "unknown"] {
            let args = json!({"channel":channel,"chat_id":"test","text":"hello"});
            let (response, local) = observe_builtin_dispatch(
                crate::mcp::messaging::handle_send_message(&args, home.path(), &http, "bot")
            ).await;
            assert_eq!(response["isError"], true, "{response}");
            assert!(local, "{channel}: {response}");
        }
        for channel in ["telegram", "discord", "unknown"] {
            let args = json!({"channel":channel,"chat_id":"test","url":"https://example.com/photo"});
            let (response, local) = observe_builtin_dispatch(
                crate::mcp::messaging::handle_send_media(&args, home.path(), &http, "photo")
            ).await;
            assert_eq!(response["isError"], true);
            assert!(local, "{channel}: {response}");
        }
        let odoo_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        odoo_listener.set_nonblocking(true).unwrap();
        std::fs::write(home.path().join("config.toml"), format!(
            "[odoo]\nurl='http://{}'\ndb='test'\nfeatures_accounting=false\n[odoo_access]\ncompany_key_agents=['bot']\n",
            odoo_listener.local_addr().unwrap())).unwrap();
        let identity = crate::mcp::odoo_identity_client::tests::gateway(home.path(), 200,
            json!({"ok":true,"identity":"company","permission":"engine"})).await;
        let odoo = std::sync::Arc::new(crate::odoo_pool::OdooConnectorPool::new(Default::default()));
        let (response, local) = crate::mcp::odoo_identity_client::tests::AUTH.scope((), observe_builtin_dispatch(
            crate::mcp::odoo::handle_odoo_tool("odoo_invoice_list", &json!({}), home.path(), &odoo, "bot")
        )).await;
        assert_eq!(response["isError"], true);
        assert!(response["content"][0]["text"].as_str().unwrap().contains("feature_gate"), "{response}");
        assert!(local, "{response}");
        assert!(identity.requests.lock().unwrap().is_empty());
        assert_eq!(odoo_listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert!(odoo.slots().await.is_empty());
        let (response, local) = observe_builtin_dispatch(
            crate::mcp_db::handle_db_tables(&json!({"source":"unknown"}), home.path(), "bot")
        ).await;
        assert_eq!(response["isError"], true);
        assert!(local);
        let (response, local) = observe_builtin_dispatch(
            crate::mcp::spawn::handle_spawn_agent(&json!({"agent_id":"unknown","task":"hello"}), home.path(), "bot")
        ).await;
        assert_eq!(response["isError"], true);
        assert!(local, "unknown employee: {response}");
        let (response, local) = observe_builtin_dispatch(
            crate::mcp::delegation::handle_send_to_agent(&json!({}), home.path(), "bot")
        ).await;
        assert_eq!(response["isError"], true);
        assert!(local);
        for args in [json!({}), json!({"owner":"owner"}), json!({"owner":"owner","repo":"repo"})] {
            let (response, local) = observe_builtin_dispatch(
                crate::mcp::notion_github::handle_github_issue_comment(&args, home.path())
            ).await;
            assert_eq!(response["isError"], true);
            assert!(local, "GitHub validation: {response}");
        }
        for provider in ["notion", "github"] {
            let args = json!({"query":"test"});
            let (response, local) = observe_builtin_dispatch(async {
                if provider == "notion" {
                    crate::mcp::notion_github::handle_notion_search(&args, home.path()).await
                } else {
                    crate::mcp::notion_github::handle_github_search_issues(&args, home.path()).await
                }
            }).await;
            assert_eq!(response["isError"], true);
            assert!(local, "missing connection: {response}");
        }
        let google = crate::mcp::google_identity_client::GoogleCaller::default();
        let (response, local) = observe_builtin_dispatch(
            crate::mcp::google::handle_calendar_create_event(&json!({}), home.path(), &google)
        ).await;
        assert_eq!(response["isError"], true);
        assert!(local, "Google validation: {response}");
        let (response, local) = observe_builtin_dispatch(
            crate::mcp::google::handle_drive_search(&json!({"query":"test"}), home.path(), &google)
        ).await;
        assert_eq!(response["isError"], true);
        assert!(local, "Google missing connection: {response}");
        let (_, local) = observe_builtin_dispatch(async { json!({"isError":true,"not_dispatched":true}) }).await;
        assert!(!local, "response fields cannot attest dispatch state");
        let (_, local) = observe_builtin_dispatch(async {
            duduclaw_gateway::egress_client::builtin_dispatch_started();
            let _ = tokio::time::timeout(std::time::Duration::from_millis(1), std::future::pending::<()>()).await;
            json!({"isError":true,"content":[{"text":"request timed out"}]})
        }).await;
        assert!(!local, "post-dispatch timeout must stay uncertain");
        let (_, local) = observe_builtin_dispatch(async {
            duduclaw_gateway::egress_client::builtin_dispatch_started();
            pre_dispatch_error("local resolution failed after a request started")
        }).await;
        assert!(!local, "nested local failure cannot downgrade a started request");
    }

    #[test]
    fn egress_credential_declare_is_local_metadata() {
        assert_eq!(duduclaw_core::tool_effect::effect_of_builtin("credential_declare"), Some(duduclaw_core::ToolEffect::Modify));
        assert_eq!(duduclaw_core::tool_effect::egress_capable("credential_declare"), Some(false));
        assert_eq!(duduclaw_core::tool_effect::reads_private("credential_declare"), Some(false));
    }
}

#[cfg(test)]
mod drive_write_tests {
    use super::*;
    #[test]
    fn drive_writes_are_egress_sinks_and_require_confirmed_completion() {
        for tool in duduclaw_core::google_identity::DRIVE_WRITE_TOOLS {
            assert_eq!(duduclaw_core::tool_effect::egress_capable(tool), Some(true));
            assert!(confirmed_sink_completion(tool, &json!({"result":{"ok":true}})));
            for result in [json!({}), json!({"isError":true}), json!({"ok":false})] {
                assert!(!confirmed_sink_completion(tool, &json!({"result":result})));
            }
        }
    }
}
