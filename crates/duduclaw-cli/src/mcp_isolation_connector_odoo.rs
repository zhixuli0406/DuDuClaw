//! Account-bound Odoo execution retains the original MCP business policy.
use std::{future::Future, pin::Pin, sync::Arc};
use duduclaw_gateway::{isolation_connector_odoo::OdooConnectorProvider,
    isolation_connectors::{BoundConnectorExecutor, SelectedConnector}};
use duduclaw_mcp_boundary::{tool_policy::AuthorizedToolCall, VerificationError};
use serde_json::Value;

/// Exact tools handled by the retained Odoo business dispatcher.
pub const ODOO_EXECUTOR_TOOLS: &[&str] = &[
    "odoo_account_move_get",
    "odoo_account_move_draft_create",
    "odoo_account_move_draft_update",
    "odoo_account_payment_register",
    "odoo_account_payment_create_draft",
    "odoo_account_bank_statements",
    "odoo_account_reconcile",
    "odoo_account_journal_entry_create",
    "odoo_account_move_state",
    "odoo_account_master_read",
    "odoo_account_report",
    "odoo_connect", "odoo_status", "odoo_crm_leads", "odoo_crm_create_lead", "odoo_crm_update_stage",
    "odoo_sale_orders", "odoo_sale_create_quotation", "odoo_sale_confirm", "odoo_inventory_products",
    "odoo_inventory_check", "odoo_invoice_list", "odoo_payment_status", "odoo_search", "odoo_execute",
    "odoo_report", "odoo_partner_search", "odoo_schema_overview", "odoo_schema_fields",
    // RM-120: every gate of `odoo_generic_write` runs on the bound connector.
    "odoo_create", "odoo_write",
    "odoo_attachment_add",
    "odoo_activity_create", "odoo_note_post", "odoo_message_send",
];

pub struct OdooBoundExecutor { provider: Arc<OdooConnectorProvider> }
impl OdooBoundExecutor {
    pub fn new(provider: Arc<OdooConnectorProvider>) -> Self { Self { provider } }
}
impl BoundConnectorExecutor for OdooBoundExecutor {
    fn supports(&self, tool: &str) -> bool { ODOO_EXECUTOR_TOOLS.contains(&tool) }
    fn execute<'a>(&'a self, selected: SelectedConnector, call: AuthorizedToolCall)
        -> Pin<Box<dyn Future<Output = Result<Value, VerificationError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.supports(call.name()) { return Err(VerificationError::Unavailable); }
            let protocol = self.provider.selected_protocol(&selected, &call)?;
            if let Err(error) = crate::mcp::odoo_bound_preconnect(
                self.provider.home(), self.provider.agent(), call.name(), call.arguments(), protocol)
            {
                return Ok(serde_json::json!({"isError":true,"content":[{"type":"text","text":error}]}));
            }
            // Reject disallowed operations before credential resolution or an
            // authentication handshake. The handler repeats these same gates.
            let generic_write = crate::mcp::generic_write_verb(call.name()).is_some();
            let operation = if generic_write {
                crate::mcp::classify_generic_write_call(call.name(), call.arguments())
            } else {
                crate::mcp::classify_odoo_call(call.name(), call.arguments())
            };
            self.provider.check_operation(operation)?;
            // RM-120: explicit grant + per-table opt-in, never-writable list,
            // module / block list and the local argument checks (x2many
            // commands, archiving, ids) refuse here, before any credential.
            if generic_write
                && let Err(refused) = crate::mcp::generic_write_local_gate(call.name(), call.arguments(),
                    self.provider.home(), self.provider.agent(), protocol)
            {
                return Ok(refused);
            }
            if matches!(call.name(), "odoo_activity_create" | "odoo_note_post" | "odoo_message_send") {
                if let Err(error) = crate::mcp::odoo_writeback_precheck(
                    self.provider.home(), self.provider.agent(), call.name(), call.arguments(), protocol)
                {
                    return Ok(serde_json::json!({"isError":true,"content":[{"type":"text","text":error}]}));
                }
            }
            let attachment = if call.name() == "odoo_attachment_add" {
                match crate::mcp::validate_attachment(
                    self.provider.home(), self.provider.agent(), call.arguments()).await
                {
                    Ok(attachment) => Some(attachment),
                    Err(error) => return Ok(serde_json::json!({"isError":true,"content":[{"type":"text","text":error}]})),
                }
            } else { None };
            let prepared = self.provider.prepare(selected, &call).await?;
            let pool = Arc::new(crate::odoo_pool::OdooConnectorPool::new(prepared.global));
            if let Some(config) = prepared.agent {
                pool.register_agent(self.provider.agent(), config).await;
            }
            prepared.connector.verify_io().map_err(|_| VerificationError::Unavailable)?;
            let connector = prepared.connector.clone();
            let execution_arguments = crate::mcp_redaction::execution_arguments(call.name(), call.arguments()).await
                .map_err(|_| VerificationError::BindingMismatch)?;
            let result = crate::mcp::handle_bound_odoo_tool(call.name(), execution_arguments.as_ref().unwrap_or(call.arguments()), self.provider.home(),
                &pool, self.provider.agent(), prepared.connector, attachment).await;
            if connector.verify_io().is_err() {
                return Ok(serde_json::json!({"isError":true,"content":[{"type":"text", "text":
                    "無法確認 Odoo 操作的結果；若有寫入，請先到 Odoo 檢查，勿直接重試。"}]}));
            }
            Ok(result)
        })
    }
}
