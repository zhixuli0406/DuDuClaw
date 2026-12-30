//! Tool effect classes, per-employee action rules and the read-only explore
//! lane.
//!
//! ## Why classify by effect
//!
//! Until 2026-10 every per-employee tool gate was keyed by tool NAME
//! (`[capabilities] approval_required_tools` / `irreversible_tools` /
//! `maybe_irreversible_tools` / `denied_tools` / `allowed_tools`). An operator
//! who wanted "ask me before anything leaves the building" had to enumerate
//! every sending tool by hand and keep the list current as tools were added.
//! [`ToolEffect`] gives each DuDuClaw MCP tool one side-effect class, and
//! [`ActionRules`] lets `agent.toml [capabilities] action_rules` say
//! `allow` / `ask` / `block` per class (or per tool).
//!
//! ## What a rule can and cannot do
//!
//! Rules only ever NARROW. `ask` adds an ApprovalBroker request, `block`
//! refuses; `allow` is the absence of friction from this layer and never
//! removes an approval or a denial that the name lists impose (the dispatch
//! gate combines the two layers take-the-stricter).
//!
//! ## Classification table
//!
//! [`effect_of_builtin`] classifies every DuDuClaw MCP tool by exact name
//! (coding convention 2: never a prefix or substring test). A tool whose
//! effect depends on its arguments (e.g. `wiki_write` with `scope`) carries
//! the stricter class. A name the table does not know resolves to
//! [`ToolEffect::Admin`] through [`effect_of`] (fail closed); `duduclaw-cli`
//! carries a test that walks every advertised `ToolDef` and requires an
//! explicit entry, so a new tool cannot ship unclassified.

use std::fmt;
use std::str::FromStr;

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The side effect one tool call has on the world.
///
/// There is no strictness order between classes: an operator writes one
/// verdict per class. [`Self::is_side_effecting`] separates the two classes
/// that leave nothing behind outside the reply (`read`, `draft`) from the
/// rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolEffect {
    /// Reads or computes; changes nothing.
    Read,
    /// Produces something for a person to review (a draft, a canvas, a
    /// staged proposal) without delivering it anywhere.
    Draft,
    /// Delivers a message to a person or another employee (chat, mail,
    /// desktop notification, delegation, calendar invitation).
    Send,
    /// Makes content visible beyond its author (shared wiki, public
    /// comment, shared skill pool).
    Publish,
    /// Commits money or a commercial obligation.
    Purchase,
    /// Removes or retires a record.
    Delete,
    /// Changes stored state the employee or the business relies on.
    Modify,
    /// Changes who can do what, installs capabilities, or operates the host.
    Admin,
}

impl ToolEffect {
    /// Every class, in display order.
    pub const ALL: [ToolEffect; 8] = [
        ToolEffect::Read,
        ToolEffect::Draft,
        ToolEffect::Send,
        ToolEffect::Publish,
        ToolEffect::Purchase,
        ToolEffect::Delete,
        ToolEffect::Modify,
        ToolEffect::Admin,
    ];

    /// The lowercase token used in `agent.toml` and on the wire.
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolEffect::Read => "read",
            ToolEffect::Draft => "draft",
            ToolEffect::Send => "send",
            ToolEffect::Publish => "publish",
            ToolEffect::Purchase => "purchase",
            ToolEffect::Delete => "delete",
            ToolEffect::Modify => "modify",
            ToolEffect::Admin => "admin",
        }
    }

    /// Anything other than `read` and `draft`.
    pub fn is_side_effecting(&self) -> bool {
        !matches!(self, ToolEffect::Read | ToolEffect::Draft)
    }
}

impl fmt::Display for ToolEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ToolEffect {
    type Err = String;

    /// Exact token, ASCII case-insensitive after trimming.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        ToolEffect::ALL
            .into_iter()
            .find(|e| e.as_str().eq_ignore_ascii_case(t))
            .ok_or_else(|| format!("unknown tool effect `{t}`"))
    }
}

/// The class of a DuDuClaw MCP tool, or `None` when the table has no entry.
///
/// Exact names only. Review notes for the less obvious rows:
/// - `mail_send` only files a draft a person must approve, but the effect it
///   leads to is a send, so it is `send`; `gmail_create_draft` never sends
///   and is `draft`.
/// - `wiki_write` defaults to `modify`; `effect_of_call` classifies shared
///   scope as `publish`, like `wiki_share`.
/// - `memory_invalidate_by_origin` expires rather than deletes, but it takes
///   facts out of use in bulk, so it is `delete`.
/// - `odoo_sale_confirm` turns a quotation into a binding order (`purchase`);
///   `odoo_execute` can call any model method and is `admin`.
/// - `execute_program` runs code in an offline sandbox; it changes nothing
///   outside the container but is arbitrary execution, so it is `admin`.
/// - `send_to_agent`, `spawn_agent`, `team_handoff` hand work to another
///   employee (`send`); `create_agent`, `spawn_ephemeral` create one (`admin`).
/// - `calendar_create_event` notifies attendees (`send`).
/// - `calendar_update_event` always uses `send`: even `sendUpdates=none`
///   can change attendees' calendars. Notification preferences do not narrow it.
/// - `os_notify` shows a desktop notification to a person (`send`).
/// - `odoo_connect` stays `read`: it re-reads the operator's `[odoo]` config,
///   replaces only the caller's own pooled connection and authenticates with
///   credentials already configured. It writes no file and no Odoo record,
///   and every Odoo read tool needs it first, so a `read`-only lane or rule
///   that allows Odoo reads must allow it too.
/// - `odoo_schema_overview` returns private ERP model and field metadata, but
///   takes no destination arguments and cannot send data outside the system.
/// - `os_doctor_repair` is `admin`, not `read`: besides reporting, its MCP
///   cold-start probe mints the `gateway-internal` MCP key on a fresh home
///   and rotates it once it is past its age limit (the same provisioning as
///   gateway boot), and spawns an `mcp-server` child. Rotating a credential
///   is host operation.
pub fn effect_of_builtin(tool_name: &str) -> Option<ToolEffect> {
    use ToolEffect::*;
    let effect = match tool_name {
        // ── read ────────────────────────────────────────────────────────
        "my_tasks_list" | "my_agents_status" => Read,
        "activity_list" | "agent_status" | "audit_trail_query" | "autopilot_list"
        | "belief_stats" | "group_history_read" | "channel_config_list" | "channel_status" | "check_responses"
        | "code_map" | "codrive_status" | "computer_screenshot" | "computer_workspace_list"
        | "computer_workspace_read" | "cost_agents" | "cost_multi_vs_single" | "cost_recent"
        | "cost_summary" | "cost_users" | "csv_read" | "db_query" | "db_select" | "db_sources"
        | "db_tables" | "decision_list" | "diff_branches" | "docs_read" | "drive_read"
        | "drive_search" | "evolution_status" | "file_read" | "fork_cost" | "forms_get"
        | "forms_list_responses" | "github_issue_read" | "github_pr_read"
        | "github_search_issues" | "github_status" | "gmail_read" | "gmail_search" | "google_chat_spaces" | "google_chat_messages"
        | "goals_list" | "google_status" | "gtasks_list" | "gtasks_lists" | "hardware_info"
        | "identity_resolve" | "inference_mode" | "inference_status" | "inspect_branches"
        | "knowledge_get_passage" | "knowledge_list_collections" | "knowledge_search"
        | "list_agents" | "list_cron_tasks" | "list_reminders" | "llamafile_list" | "mail_list"
        | "mail_read" | "memory_alias_list" | "memory_consolidation_status"
        | "memory_episodic_pressure" | "memory_fetch_batch" | "memory_get_at"
        | "memory_get_history" | "memory_improve" | "memory_read" | "memory_search"
        | "memory_search_by_layer" | "memory_successful_conversations" | "model_list"
        | "model_recommend" | "model_search" | "notion_page_read" | "notion_search"
        | "notion_status" | "odoo_connect" | "odoo_crm_leads" | "odoo_inventory_check"
        | "odoo_inventory_products" | "odoo_invoice_list" | "odoo_partner_search"
        | "odoo_payment_status" | "odoo_report" | "odoo_sale_orders" | "odoo_schema_fields"
        | "odoo_account_move_get"
        | "odoo_account_bank_statements"
        | "odoo_account_master_read"
        | "odoo_account_report"
        | "odoo_schema_overview" | "odoo_search" | "odoo_status" | "os_audio_get" | "os_backup_list"
        | "os_boot_assessment" | "os_calendar_today" | "os_check_update" | "os_device_status"
        | "os_display_get" | "os_frontmost" | "os_network_info"
        | "os_spotlight_search" | "os_system_status" | "os_watch_status" | "os_wifi_scan"
        | "os_wifi_status" | "plan_get" | "reliability_summary" | "responsibility_get"
        | "route_query" | "session_restore_context" | "shared_skill_list" | "sheets_read"
        | "skill_gaps" | "skill_list" | "skill_search" | "skill_security_scan"
        | "skill_synthesis_status" | "slides_read" | "task_status" | "tasks_list"
        | "transcribe_audio" | "user_code_profile" | "user_profile_get" | "web_extract"
        | "web_fetch_cached" | "web_search" | "wiki_dedup" | "wiki_graph" | "wiki_lint"
        | "wiki_ls" | "wiki_namespace_status" | "wiki_read" | "wiki_search" | "wiki_stats"
        | "wiki_trust_audit" | "wiki_trust_history" | "working_state_get" | "xlsx_read"
        | "calendar_list_events" | "discovery_catalog" | "discovery_list" | "discovery_tree"
        | "discovery_artifact" | "meeting_transcribe_status" | "admin_settings_read" => Read,

        // ── draft ───────────────────────────────────────────────────────
        "ask_owner" | "goal_ask" | "gmail_create_draft" | "canvas_push" | "plan_start" | "skill_from_recording"
        | "synthesize_speech" | "meeting_transcribe" | "meeting_upload_link" => Draft,

        // ── send ────────────────────────────────────────────────────────
        "send_message" | "send_photo" | "send_sticker" | "mail_send" | "send_to_agent"
        | "spawn_agent" | "team_handoff" | "create_reminder" | "responsibility_ask"
        | "odoo_message_send" | "calendar_create_event" | "calendar_update_event" | "gmail_send_draft" | "google_chat_send" | "os_notify" => Send,

        // ── publish ─────────────────────────────────────────────────────
        // `knowledge_add_source` only files a proposal; a person decides in
        // the dashboard. Classified as publishing to a shared store.
        "wiki_share" | "github_issue_comment" | "shared_skill_share" | "knowledge_add_source" | "drive_create_file" | "drive_copy_file" | "drive_move_file" => {
            Publish
        }

        // ── purchase ────────────────────────────────────────────────────
        "odoo_sale_confirm"
        | "odoo_account_payment_register"
        | "odoo_account_reconcile"
        | "odoo_account_move_state" => Purchase,

        // ── delete ──────────────────────────────────────────────────────
        "agent_remove" | "delete_cron_task" | "cancel_reminder" | "shared_wiki_delete"
        | "memory_invalidate_by_origin" | "calendar_delete_event" | "drive_trash_file" => Delete,

        // ── modify ──────────────────────────────────────────────────────
        "meeting_transcribe_cancel" | "activity_post" | "belief_settle" | "belief_submit" | "browser_record_start"
        | "browser_record_stop" | "canvas_clear" | "computer_click" | "computer_key"
        | "computer_navigate" | "computer_scroll" | "computer_session_start"
        | "computer_session_stop" | "computer_type" | "computer_login" | "credential_declare" | "computer_workspace_write"
        | "create_task" | "decision_resolve" | "desktop_record_start" | "desktop_record_stop"
        | "docs_append" | "docs_create" | "docs_replace_text" | "sheets_create" | "sheets_update" | "drive_update_file" | "docs_insert_text" | "docs_format" | "sheets_add_sheet" | "sheets_add_note" | "fork_run" | "goals_create" | "gtasks_complete" | "gtasks_create"
        | "memory_alias_add" | "memory_store" | "merge_or_select" | "notion_page_append"
        | "odoo_crm_create_lead" | "odoo_crm_update_stage" | "odoo_sale_create_quotation"
        | "odoo_create" | "odoo_write" | "odoo_activity_create" | "odoo_note_post" | "odoo_attachment_add"
        | "odoo_account_move_draft_create"
        | "odoo_account_move_draft_update"
        | "odoo_account_payment_create_draft"
        | "odoo_account_journal_entry_create"
        | "office_script" | "os_audio_set" | "os_backup_create" | "os_display_set" | "os_open"
        | "pause_cron_task" | "plan_update_step" | "responsibility_followup" | "run_cron_task"
        | "sheets_append" | "skill_bank_feedback" | "skill_extract"
        | "submit_feedback" | "tasks_block" | "tasks_claim" | "tasks_complete"
        | "tasks_create" | "tasks_renew" | "tasks_update" | "terminate_branch"
        | "update_cron_task" | "user_profile_record" | "wiki_export" | "wiki_rebuild_fts"
        | "wiki_write" | "working_state_clear" | "working_state_handoff"
        | "working_state_set" | "discovery_cancel" => Modify,

        // ── admin ───────────────────────────────────────────────────────
        "admin_settings_propose" | "agent_update" | "agent_update_soul" | "capability_request" | "channel_config"
        | "codrive_run" | "create_agent" | "evolution_toggle" | "execute_program"
        | "llamafile_start" | "llamafile_stop" | "model_download" | "model_load"
        | "model_unload" | "odoo_execute" | "os_apply_update" | "os_doctor_repair"
        | "os_factory_reset"
        | "os_power" | "os_update_rollback" | "os_wifi_connect" | "pairing_manage"
        | "shared_skill_adopt" | "skill_graduate" | "skill_hub_install"
        | "skill_synthesis_run" | "spawn_ephemeral" => Admin,

        _ => return None,
    };
    Some(effect)
}

/// Whether a successful MCP result can bring private user or business data
/// into context. Both sides are explicit: adding a tool requires a decision.
/// Unknown names must be treated as private by the caller (`unwrap_or(true)`).
/// Metadata, local configuration, arbitrary execution results and mutations
/// that return existing records count as private too. A write acknowledgement
/// or a public model-catalog search does not introduce private data.
pub fn reads_private(tool_name: &str) -> Option<bool> {
    if tool_name == "admin_settings_read" { return Some(true); }
    if tool_name == "admin_settings_propose" { return Some(false); }
    if matches!(tool_name, "my_tasks_list" | "my_agents_status") { return Some(true); }
    if matches!(tool_name, "gmail_send_draft" | "calendar_delete_event") { return Some(true); }
    match tool_name {
        "meeting_upload_link" => Some(false),
        "activity_list" | "agent_status" | "audit_trail_query" | "autopilot_list"
        | "belief_settle" | "belief_stats" | "calendar_list_events" | "channel_config"
        | "group_history_read" | "channel_config_list" | "channel_status" | "check_responses" | "code_map"
        | "codrive_run" | "codrive_status" | "computer_screenshot" | "computer_session_start"
        | "computer_workspace_list" | "computer_workspace_read" | "cost_agents"
        | "cost_multi_vs_single" | "cost_recent" | "cost_summary" | "cost_users" | "csv_read"
        | "db_query" | "db_select" | "db_sources" | "db_tables" | "decision_list"
        | "decision_resolve" | "diff_branches" | "discovery_artifact" | "discovery_catalog"
        | "discovery_list" | "discovery_tree" | "docs_read" | "drive_read" | "drive_search"
        | "evolution_status" | "execute_program" | "file_read" | "fork_cost" | "fork_run"
        | "forms_get" | "forms_list_responses" | "github_issue_read" | "github_pr_read"
        | "github_search_issues" | "github_status" | "gmail_read" | "gmail_search" | "google_chat_spaces" | "google_chat_messages"
        | "goals_list" | "google_status" | "gtasks_list" | "gtasks_lists" | "hardware_info"
        | "identity_resolve" | "inference_mode" | "inference_status" | "inspect_branches"
        | "knowledge_get_passage" | "knowledge_list_collections" | "knowledge_search"
        | "list_agents" | "list_cron_tasks" | "list_reminders" | "llamafile_list" | "mail_list"
        | "mail_read" | "memory_alias_list" | "memory_consolidation_status"
        | "memory_episodic_pressure" | "memory_fetch_batch" | "memory_get_at"
        | "memory_get_history" | "memory_improve" | "memory_read" | "memory_search"
        | "memory_search_by_layer" | "memory_successful_conversations" | "merge_or_select"
        | "model_list" | "model_recommend" | "notion_page_read" | "notion_search"
        | "notion_status" | "odoo_connect" | "odoo_crm_leads" | "odoo_execute"
        | "odoo_inventory_check" | "odoo_inventory_products" | "odoo_invoice_list"
        | "odoo_partner_search" | "odoo_payment_status" | "odoo_report" | "odoo_sale_confirm"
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
        | "odoo_sale_orders" | "odoo_schema_fields" | "odoo_schema_overview" | "odoo_search"
        | "odoo_status"
        | "office_script" | "os_audio_get" | "os_backup_list" | "os_boot_assessment"
        | "os_calendar_today" | "os_check_update" | "os_device_status" | "os_display_get"
        | "os_doctor_repair" | "os_frontmost" | "os_network_info" | "os_spotlight_search"
        | "os_system_status" | "os_watch_status" | "os_wifi_scan" | "os_wifi_status"
        | "pairing_manage" | "plan_get" | "plan_update_step" | "reliability_summary"
        | "responsibility_get" | "route_query" | "run_cron_task" | "session_restore_context"
        | "shared_skill_list" | "sheets_read" | "skill_extract"
        | "skill_from_recording" | "skill_gaps" | "skill_list" | "skill_search"
        | "skill_security_scan" | "skill_synthesis_run" | "skill_synthesis_status"
        | "slides_read" | "task_status" | "tasks_claim" | "tasks_list" | "tasks_update"
        | "transcribe_audio" | "meeting_transcribe" | "meeting_transcribe_status" | "meeting_transcribe_cancel" | "user_code_profile" | "user_profile_get" | "web_extract"
        | "web_fetch" | "web_fetch_cached" | "web_search" | "wiki_dedup" | "wiki_graph"
        | "wiki_lint" | "wiki_ls" | "wiki_namespace_status" | "wiki_read" | "wiki_search"
        | "wiki_stats" | "wiki_trust_audit" | "wiki_trust_history" | "working_state_get"
        | "xlsx_read" | "odoo_attachment_add" => Some(true),
        "activity_post" | "agent_remove" | "agent_update" | "agent_update_soul"
        | "belief_submit" | "browser_record_start" | "browser_record_stop"
        | "google_chat_send" | "calendar_create_event" | "cancel_reminder" | "canvas_clear" | "canvas_push"
        | "capability_request" | "computer_click" | "computer_key" | "computer_navigate"
        | "computer_scroll" | "computer_session_stop" | "computer_type" | "computer_login"
        | "credential_declare" | "computer_workspace_write" | "create_agent" | "create_reminder" | "create_task"
        | "delete_cron_task" | "desktop_record_start" | "desktop_record_stop"
        | "discovery_cancel" | "docs_append" | "docs_create" | "docs_replace_text" | "sheets_create" | "sheets_update" | "drive_create_file" | "drive_copy_file" | "drive_update_file" | "drive_move_file" | "drive_trash_file" | "docs_insert_text" | "docs_format" | "sheets_add_sheet" | "sheets_add_note" | "calendar_update_event" | "evolution_toggle" | "github_issue_comment"
        | "ask_owner" | "goal_ask" | "gmail_create_draft" | "goals_create" | "gtasks_complete" | "gtasks_create"
        | "knowledge_add_source" | "llamafile_start" | "llamafile_stop" | "mail_send" | "odoo_message_send"
        | "memory_alias_add" | "memory_invalidate_by_origin" | "memory_store" | "model_download"
        | "model_load" | "model_search" | "model_unload" | "notion_page_append"
        | "odoo_crm_create_lead" | "odoo_crm_update_stage" | "odoo_sale_create_quotation"
        | "odoo_create" | "odoo_write" | "odoo_activity_create" | "odoo_note_post"
        | "os_apply_update" | "os_audio_set" | "os_backup_create" | "os_display_set"
        | "os_factory_reset" | "os_notify" | "os_open" | "os_power" | "os_update_rollback"
        | "os_wifi_connect" | "pause_cron_task" | "plan_start" | "responsibility_ask"
        | "responsibility_followup" | "send_message" | "send_photo" | "send_sticker"
        | "send_to_agent" | "shared_skill_adopt" | "shared_skill_share" | "shared_wiki_delete"
        | "sheets_append" | "skill_bank_feedback" | "skill_graduate" | "skill_hub_install"
        | "spawn_agent" | "spawn_ephemeral" | "submit_feedback"
        | "synthesize_speech" | "tasks_block" | "tasks_complete" | "tasks_create"
        | "tasks_renew" | "team_handoff" | "terminate_branch" | "update_cron_task"
        | "user_profile_record" | "wiki_export" | "wiki_rebuild_fts" | "wiki_share"
        | "wiki_write" | "working_state_clear" | "working_state_handoff" | "working_state_set" => Some(false),
        _ => None,
    }
}

/// Calls that can carry arguments to a remote service or an argument-chosen
/// destination, even when their effect is classified as read or draft.
/// Search strings and remote record IDs can carry data too. Scheduled
/// notification destinations and browser navigation are included regardless
/// of their effect class. `web_fetch` is retained as a conservative alias.
pub const EGRESS_CAPABLE_READS: &[&str] = &[
    "browser_record_start",
    "calendar_create_event",
    "calendar_list_events",
    "codrive_run",
    "computer_navigate",
    "computer_type",
    "computer_login",
    "db_query",
    "db_select",
    "db_tables",
    "docs_append",
    "docs_create",
    "docs_replace_text",
    "sheets_create",
    "sheets_update",
    "drive_create_file",
    "drive_copy_file",
    "drive_update_file",
    "drive_move_file",
    "drive_trash_file",
    "docs_insert_text",
    "docs_format",
    "sheets_add_sheet",
    "sheets_add_note",
    "calendar_update_event",
    "calendar_delete_event",
    "gmail_send_draft",
    "docs_read",
    "drive_read",
    "drive_search",
    "forms_get",
    "forms_list_responses",
    "github_issue_comment",
    "github_issue_read",
    "github_pr_read",
    "github_search_issues",
    "gmail_create_draft",
    "google_chat_send",
    "gmail_read",
    "google_chat_spaces",
    "google_chat_messages",
    "gmail_search",
    "gtasks_complete",
    "gtasks_create",
    "gtasks_list",
    "knowledge_add_source",
    "model_download",
    "model_search",
    "notion_page_append",
    "notion_page_read",
    "notion_search",
    "odoo_attachment_add",
    "odoo_activity_create",
    "odoo_note_post",
    "odoo_message_send",
    "odoo_create",
    "odoo_crm_create_lead",
    "odoo_crm_leads",
    "odoo_crm_update_stage",
    "odoo_execute",
    "odoo_inventory_check",
    "odoo_inventory_products",
    "odoo_invoice_list",
    "odoo_partner_search",
    "odoo_payment_status",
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
    "odoo_report",
    "odoo_sale_confirm",
    "odoo_sale_create_quotation",
    "odoo_sale_orders",
    "odoo_schema_fields",
    "odoo_search",
    "odoo_write",
    "os_open",
    "sheets_append",
    "sheets_read",
    "skill_hub_install",
    "skill_search",
    "slides_read",
    "synthesize_speech",
    "tasks_create",
    "transcribe_audio",
    "meeting_transcribe",
    "update_cron_task",
    "web_extract",
    "web_fetch",
    "web_fetch_cached",
    "web_search",
];

/// Explicit egress classification for every advertised MCP tool. Keep the
/// negative entries independent of the private-read table, so completeness
/// tests require a separate egress decision whenever a tool is added.
pub fn egress_capable(tool_name: &str) -> Option<bool> {
    if matches!(tool_name, "admin_settings_read" | "admin_settings_propose") { return Some(false); }
    if matches!(tool_name, "my_tasks_list" | "my_agents_status") { return Some(false); }
    if EGRESS_CAPABLE_READS.contains(&tool_name) {
        return Some(true);
    }
    match tool_name {
        "meeting_upload_link" => Some(false),
        "meeting_transcribe_status" | "meeting_transcribe_cancel" => Some(false),
        "activity_list" | "activity_post" | "agent_remove" | "agent_status" | "agent_update"
        | "agent_update_soul" | "audit_trail_query" | "autopilot_list" | "belief_settle"
        | "belief_stats" | "belief_submit" | "browser_record_stop" | "cancel_reminder"
        | "canvas_clear" | "canvas_push" | "capability_request" | "channel_config"
        | "group_history_read" | "channel_config_list" | "channel_status" | "check_responses" | "code_map"
        | "codrive_status" | "computer_click" | "computer_key" | "computer_screenshot"
        | "computer_scroll" | "computer_session_start" | "computer_session_stop"
        | "computer_workspace_list" | "computer_workspace_read" | "credential_declare" | "computer_workspace_write"
        | "cost_agents" | "cost_multi_vs_single" | "cost_recent" | "cost_summary" | "cost_users"
        | "create_agent" | "create_reminder" | "create_task" | "csv_read" | "db_sources"
        | "decision_list" | "decision_resolve" | "delete_cron_task" | "desktop_record_start"
        | "desktop_record_stop" | "diff_branches" | "discovery_artifact" | "discovery_cancel"
        | "discovery_catalog" | "discovery_list" | "discovery_tree" | "evolution_status"
        | "evolution_toggle" | "execute_program" | "file_read" | "fork_cost" | "fork_run"
        | "ask_owner" | "goal_ask" | "github_status" | "goals_create" | "goals_list" | "google_status" | "gtasks_lists"
        | "hardware_info" | "identity_resolve" | "inference_mode" | "inference_status"
        | "inspect_branches" | "knowledge_get_passage" | "knowledge_list_collections"
        | "knowledge_search" | "list_agents" | "list_cron_tasks" | "list_reminders"
        | "llamafile_list" | "llamafile_start" | "llamafile_stop" | "mail_list" | "mail_read"
        | "mail_send" | "memory_alias_add" | "memory_alias_list" | "memory_consolidation_status"
        | "memory_episodic_pressure" | "memory_fetch_batch" | "memory_get_at"
        | "memory_get_history" | "memory_improve" | "memory_invalidate_by_origin"
        | "memory_read" | "memory_search" | "memory_search_by_layer" | "memory_store"
        | "memory_successful_conversations" | "merge_or_select" | "model_list" | "model_load"
        | "model_recommend" | "model_unload" | "notion_status" | "odoo_connect"
        | "odoo_schema_overview" | "odoo_status"
        | "office_script" | "os_apply_update" | "os_audio_get" | "os_audio_set"
        | "os_backup_create" | "os_backup_list" | "os_boot_assessment" | "os_calendar_today"
        | "os_check_update" | "os_device_status" | "os_display_get" | "os_display_set"
        | "os_doctor_repair" | "os_factory_reset" | "os_frontmost" | "os_network_info"
        | "os_notify" | "os_power" | "os_spotlight_search" | "os_system_status"
        | "os_update_rollback" | "os_watch_status" | "os_wifi_connect" | "os_wifi_scan"
        | "os_wifi_status" | "pairing_manage" | "pause_cron_task" | "plan_get" | "plan_start"
        | "plan_update_step" | "reliability_summary" | "responsibility_ask"
        | "responsibility_followup" | "responsibility_get" | "route_query" | "run_cron_task"
        | "send_message" | "send_photo" | "send_sticker" | "send_to_agent"
        | "session_restore_context" | "shared_skill_adopt" | "shared_skill_list"
        | "shared_skill_share" | "shared_wiki_delete" | "skill_bank_feedback"
        | "skill_extract" | "skill_from_recording" | "skill_gaps"
        | "skill_graduate" | "skill_list" | "skill_security_scan"
        | "skill_synthesis_run" | "skill_synthesis_status" | "spawn_agent" | "spawn_ephemeral"
        | "submit_feedback" | "task_status" | "tasks_block" | "tasks_claim" | "tasks_complete"
        | "tasks_list" | "tasks_renew" | "tasks_update" | "team_handoff" | "terminate_branch"
        | "user_code_profile" | "user_profile_get" | "user_profile_record" | "wiki_dedup"
        | "wiki_export" | "wiki_graph" | "wiki_lint" | "wiki_ls" | "wiki_namespace_status"
        | "wiki_read" | "wiki_rebuild_fts" | "wiki_search" | "wiki_share" | "wiki_stats"
        | "wiki_trust_audit" | "wiki_trust_history" | "wiki_write" | "working_state_clear"
        | "working_state_get" | "working_state_handoff" | "working_state_set" | "xlsx_read" => Some(false),
        _ => None,
    }
}

/// Classify the final call arguments using the catalog's compatibility mapping.
pub fn effect_of_call(tool_name: &str, args: &serde_json::Value) -> ToolEffect {
    let bare = tool_name.strip_prefix("mcp__duduclaw__").unwrap_or(tool_name);
    match crate::tool_catalog::removed_name_for_call(bare, args) {
        Some("shared_wiki_write") => ToolEffect::Publish,
        // Other mapped calls retain their conservative existing class:
        // shared wiki reads/lint, scheduled tasks, and skill-bank search.
        _ => effect_of(tool_name),
    }
}

/// The class of a native Claude Code tool by exact name, or `None` for a
/// name this table does not know (see [`effect_of_cli_builtin`]).
pub fn effect_of_native(tool_name: &str) -> Option<ToolEffect> {
    use ToolEffect::*;
    Some(match tool_name {
        "Read" | "Glob" | "Grep" | "WebFetch" | "WebSearch" => Read,
        "TodoWrite" => Draft,
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => Modify,
        "Bash" | "PowerShell" | "Task" | "Agent" => Admin,
        _ => return None,
    })
}

/// The Claude Code built-in tools [`ActionRules::builtins_refused`] judges
/// at spawn. Names outside [`effect_of_native`] are classed `admin`.
pub const CLAUDE_CLI_BUILTIN_TOOLS: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Bash",
    "PowerShell",
    "BashOutput",
    "KillShell",
    "Task",
    "Agent",
    "SlashCommand",
    "ExitPlanMode",
];

/// The class of a Claude Code built-in tool: the [`effect_of_native`] entry,
/// or [`ToolEffect::Admin`] for any other name (fail closed).
pub fn effect_of_cli_builtin(tool_name: &str) -> ToolEffect {
    effect_of_native(tool_name).unwrap_or(ToolEffect::Admin)
}

/// The class a gate applies to `tool_name`: the table entry, or
/// [`ToolEffect::Admin`] for a name the table does not know (fail closed).
/// Accepts the bare name or the Claude CLI form `mcp__duduclaw__<name>`.
pub fn effect_of(tool_name: &str) -> ToolEffect {
    let bare = tool_name
        .strip_prefix("mcp__duduclaw__")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(tool_name);
    effect_of_builtin(bare).unwrap_or(ToolEffect::Admin)
}

// ── Action rules ─────────────────────────────────────────────────────────

/// What one action rule decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionVerdict {
    /// No friction from this layer.
    Allow,
    /// Ask a person (ApprovalBroker) before the call runs.
    Ask,
    /// Refuse the call.
    Block,
}

impl ActionVerdict {
    /// The lowercase token used in `agent.toml`.
    pub fn as_str(&self) -> &'static str {
        match self {
            ActionVerdict::Allow => "allow",
            ActionVerdict::Ask => "ask",
            ActionVerdict::Block => "block",
        }
    }
}

impl FromStr for ActionVerdict {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(ActionVerdict::Allow),
            "ask" => Ok(ActionVerdict::Ask),
            "block" => Ok(ActionVerdict::Block),
            other => Err(format!("unknown action verdict `{other}`")),
        }
    }
}

/// What a rule matches: one effect class, or one tool (a
/// `[capabilities]`-list style entry, see
/// [`crate::tool_catalog::tool_entry_matches`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionTarget {
    Effect(ToolEffect),
    Tool(String),
}

/// One valid `action_rules` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRule {
    pub target: ActionTarget,
    pub verdict: ActionVerdict,
}

/// `agent.toml [capabilities] action_rules`.
///
/// Parsing never fails the surrounding config: a malformed list or entry is
/// kept verbatim (so a round-trip write does not drop it) and sets
/// [`Self::malformed`]. A malformed rule list is treated fail-closed:
/// every side-effecting call is at least `ask` (a valid `block` rule still
/// blocks). See [`Self::resolve`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionRules {
    /// The valid entries, in file order.
    pub rules: Vec<ActionRule>,
    /// The key was present but the value, or at least one entry, could not
    /// be read.
    pub malformed: bool,
    /// The value as written, re-emitted verbatim on serialization. `None`
    /// when the key was absent.
    raw: Option<serde_json::Value>,
}

impl ActionRules {
    /// No key in the file.
    pub fn is_absent(&self) -> bool {
        self.raw.is_none()
    }

    /// Rules read from an unreadable source: treated like a malformed list.
    pub fn unreadable() -> Self {
        Self {
            rules: Vec::new(),
            malformed: true,
            raw: None,
        }
    }

    /// Build from a JSON value (the shape the dashboard sends).
    pub fn from_value(value: serde_json::Value) -> Self {
        let mut out = Self {
            rules: Vec::new(),
            malformed: false,
            raw: Some(value.clone()),
        };
        let Some(items) = value.as_array() else {
            out.malformed = true;
            return out;
        };
        for item in items {
            match parse_rule(item) {
                Some(rule) => out.rules.push(rule),
                None => out.malformed = true,
            }
        }
        out
    }

    /// The verdict for one call, or `None` when no rule applies.
    ///
    /// A `tool` rule beats an `effect` rule; within one specificity the
    /// strictest verdict wins. A malformed list raises any side-effecting
    /// call to at least `ask`, whatever the valid rules say.
    pub fn resolve(&self, tool_name: &str, effect: ToolEffect) -> Option<ActionVerdict> {
        let strictest = |pred: &dyn Fn(&ActionTarget) -> bool| {
            self.rules
                .iter()
                .filter(|r| pred(&r.target))
                .map(|r| r.verdict)
                .max()
        };
        let by_tool = strictest(&|t| match t {
            ActionTarget::Tool(entry) => crate::tool_catalog::tool_entry_matches(entry, tool_name),
            ActionTarget::Effect(_) => false,
        });
        let verdict = by_tool.or_else(|| {
            strictest(&|t| matches!(t, ActionTarget::Effect(e) if *e == effect))
        });
        if self.malformed && effect.is_side_effecting() {
            return Some(verdict.map_or(ActionVerdict::Ask, |v| v.max(ActionVerdict::Ask)));
        }
        verdict
    }

    /// The strictest verdict among the `tool` rules naming `tool_name`
    /// (effect rules ignored). Used for a rule written for a removed tool
    /// name, which keeps gating the call that replaced it
    /// ([`crate::tool_catalog::removed_name_for_call`]).
    pub fn tool_rule_verdict(&self, tool_name: &str) -> Option<ActionVerdict> {
        self.rules
            .iter()
            .filter(|r| match &r.target {
                ActionTarget::Tool(entry) => {
                    crate::tool_catalog::tool_entry_matches(entry, tool_name)
                }
                ActionTarget::Effect(_) => false,
            })
            .map(|r| r.verdict)
            .max()
    }

    /// The verdict for one call with its arguments: [`Self::resolve`] for the
    /// tool, raised by any `tool` rule written for the removed name this
    /// call replaces (`wiki_write` with `scope = "shared"` is still
    /// `shared_wiki_write`). Only ever stricter than [`Self::resolve`].
    pub fn resolve_for_call(
        &self,
        tool_name: &str,
        effect: ToolEffect,
        args: &serde_json::Value,
    ) -> Option<ActionVerdict> {
        let mapped = crate::tool_catalog::removed_name_for_call(tool_name, args);
        let mut own = self.resolve(tool_name, effect);
        if mapped == Some("shared_wiki_write") {
            // Reclassification may narrow policy, never remove an existing
            // Modify restriction on shared writes.
            own = [own, self.resolve(tool_name, ToolEffect::Modify),
                self.resolve(tool_name, ToolEffect::Publish)].into_iter().flatten().max();
        }
        let legacy = mapped.and_then(|legacy| self.tool_rule_verdict(legacy));
        match (own, legacy) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Host-owned evidence for the rules that require approval for this call.
    /// Uses the same precedence and removed-name matching as the resolver;
    /// this is display metadata, never an additional authorization input.
    pub fn approval_matches_for_call(
        &self,
        tool_name: &str,
        effect: ToolEffect,
        args: &serde_json::Value,
    ) -> Vec<serde_json::Value> {
        let Some(verdict) = self.resolve_for_call(tool_name, effect, args)
            .filter(|v| *v >= ActionVerdict::Ask) else {
            return Vec::new();
        };
        let by_tool = self.tool_rule_verdict(tool_name);
        let legacy = crate::tool_catalog::removed_name_for_call(tool_name, args);
        let mut matches = Vec::new();
        for rule in &self.rules {
            if rule.verdict != verdict {
                continue;
            }
            match &rule.target {
                ActionTarget::Tool(entry) if
                    crate::tool_catalog::tool_entry_matches(entry, tool_name)
                    || legacy.is_some_and(|name| crate::tool_catalog::tool_entry_matches(entry, name)) => {
                    matches.push(serde_json::json!({"tool": entry, "verdict": verdict}));
                }
                ActionTarget::Effect(target) if by_tool.is_none() && (*target == effect
                    || (legacy == Some("shared_wiki_write") && matches!(target, ToolEffect::Modify | ToolEffect::Publish))) => {
                    matches.push(serde_json::json!({"effect": target.as_str(), "verdict": verdict}));
                }
                _ => {}
            }
        }
        if self.malformed && effect.is_side_effecting() && verdict == ActionVerdict::Ask {
            matches.push(serde_json::json!({"malformed": true, "verdict": "ask"}));
        }
        matches
    }

    /// The Claude Code built-in tools these rules keep away from a spawned
    /// Claude CLI (`--disallowedTools`). A built-in call never reaches the
    /// ApprovalBroker, so `ask` is treated as `block` here (fail closed);
    /// built-ins are classed by [`effect_of_cli_builtin`] (unknown ⇒
    /// `admin`). Empty when the key is absent.
    pub fn builtins_refused(&self) -> Vec<String> {
        if self.is_absent() && !self.malformed {
            return Vec::new();
        }
        CLAUDE_CLI_BUILTIN_TOOLS
            .iter()
            .filter(|name| {
                self.resolve(name, effect_of_cli_builtin(name))
                    .is_some_and(|v| v >= ActionVerdict::Ask)
            })
            .map(|name| (*name).to_string())
            .collect()
    }
}

fn parse_rule(item: &serde_json::Value) -> Option<ActionRule> {
    let obj = item.as_object()?;
    // Only the three known keys; anything else is a typo we refuse to guess at.
    if obj.keys().any(|k| !matches!(k.as_str(), "effect" | "tool" | "verdict")) {
        return None;
    }
    let verdict: ActionVerdict = obj.get("verdict")?.as_str()?.parse().ok()?;
    let target = match (obj.get("effect"), obj.get("tool")) {
        (Some(e), None) => ActionTarget::Effect(e.as_str()?.parse().ok()?),
        (None, Some(t)) => {
            let t = t.as_str()?.trim();
            if t.is_empty() {
                return None;
            }
            ActionTarget::Tool(normalize_tool_rule(t))
        }
        _ => return None,
    };
    Some(ActionRule { target, verdict })
}

impl<'de> Deserialize<'de> for ActionRules {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Format-agnostic and infallible: anything that is not representable
        // as JSON (never the case for TOML) is kept as malformed.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Any {
            Json(serde_json::Value),
            Other(IgnoredAny),
        }
        Ok(match Any::deserialize(d)? {
            Any::Json(v) => ActionRules::from_value(v),
            Any::Other(_) => ActionRules {
                rules: Vec::new(),
                malformed: true,
                raw: Some(serde_json::Value::Null),
            },
        })
    }
}

impl Serialize for ActionRules {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.raw {
            Some(v) => v.serialize(s),
            None => serde_json::Value::Array(Vec::new()).serialize(s),
        }
    }
}

/// A tool rule may name a third-party tool as `<server>.<tool>` (the form
/// `duduclaw mcp-proxy` and the redaction rules use) or as the Claude CLI
/// form `mcp__<server>__<tool>`; the first is rewritten into the second so
/// one matcher serves both. DuDuClaw's own tool names never contain a dot, so
/// a dotted name can only mean a third-party tool. `<server>.*` names every
/// tool of that server.
fn normalize_tool_rule(t: &str) -> String {
    if t.starts_with("mcp__") {
        return t.to_string();
    }
    match t.split_once('.') {
        Some((server, tool)) if !server.is_empty() && !tool.is_empty() => {
            format!("mcp__{server}__{tool}")
        }
        _ => t.to_string(),
    }
}

// ── Third-party MCP tools (2026-10-08) ───────────────────────────────────

/// The `annotations` an MCP server declares for one tool in `tools/list`
/// (MCP 2025-03-26 and later). Every field is a *hint* the server makes
/// about itself: nothing checks it. A value that is not a JSON boolean
/// counts as absent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAnnotations {
    #[serde(rename = "readOnlyHint", skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(rename = "destructiveHint", skip_serializing_if = "Option::is_none")]
    pub destructive: Option<bool>,
    #[serde(rename = "idempotentHint", skip_serializing_if = "Option::is_none")]
    pub idempotent: Option<bool>,
    #[serde(rename = "openWorldHint", skip_serializing_if = "Option::is_none")]
    pub open_world: Option<bool>,
}

impl ToolAnnotations {
    /// Read the `annotations` object of one `tools/list` entry.
    pub fn from_tool(tool: &serde_json::Value) -> Self {
        let Some(a) = tool.get("annotations").and_then(|a| a.as_object()) else {
            return Self::default();
        };
        let flag = |k: &str| a.get(k).and_then(|v| v.as_bool());
        Self {
            read_only: flag("readOnlyHint"),
            destructive: flag("destructiveHint"),
            idempotent: flag("idempotentHint"),
            open_world: flag("openWorldHint"),
        }
    }
}

/// The name action rules see for a third-party tool:
/// `mcp__<server>__<tool>`, the Claude CLI's form, so `tool =
/// "mcp__github__*"`, `tool = "github.create_issue"` and a bare server rule
/// `tool = "mcp__github"` all match it (see [`ActionRules::resolve`]).
pub fn third_party_tool_ref(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

/// Upstream annotations may raise the default Modify classification, never lower it.
/// `destructiveHint: true` raises it to Delete, even with a read-only claim.
/// The legacy trust argument is retained for API compatibility and ignored.
/// A server-wide trust list cannot authorize a read exception.
pub fn effect_from_annotations(ann: &ToolAnnotations, _trust_read_hint: bool) -> ToolEffect {
    if ann.destructive == Some(true) {
        return ToolEffect::Delete;
    }
    ToolEffect::Modify
}

/// Why a third-party tool is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThirdPartyBlock {
    /// Company registration, assignment or definition approval is unavailable.
    Company,
    /// An `action_rules` entry says `block`.
    Rule,
    /// The process runs in the explore lane and the tool is not `read`.
    Lane,
}

impl ThirdPartyBlock {
    /// Audit token.
    pub fn as_str(&self) -> &'static str {
        match self {
            ThirdPartyBlock::Company => "company_registry",
            ThirdPartyBlock::Rule => "action_rule",
            ThirdPartyBlock::Lane => "explore_lane",
        }
    }
}

/// What the proxy / bridge does with one third-party tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThirdPartyDecision {
    /// Listed and forwarded.
    Allow,
    /// Listed; each call waits for an ApprovalBroker decision.
    Ask,
    /// Hidden from `tools/list`; a call is answered with a JSON-RPC error.
    Block(ThirdPartyBlock),
}

/// One employee's policy for tools of servers other than DuDuClaw's own:
/// company authority, `action_rules`, and an inert legacy trust list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThirdPartyPolicy {
    pub company: crate::company_tools::CompanySourceView,
    pub rules: ActionRules,
    /// Retained for config compatibility; never authorizes an annotation downgrade.
    pub trusted_read_hint_servers: Vec<String>,
}

impl ThirdPartyPolicy {
    /// Legacy compatibility query: upstream read-only claims are never trusted.
    pub fn trusts_read_hint(&self, _server: &str) -> bool {
        false
    }

    /// The class this employee gives `server`'s `tool`.
    pub fn effect(&self, server: &str, ann: &ToolAnnotations) -> ToolEffect {
        effect_from_annotations(ann, self.trusts_read_hint(server))
    }

    /// Whether employee action rules are present. Company and lane gates apply independently.
    pub fn has_rules(&self) -> bool {
        !self.rules.is_absent() || self.rules.malformed
    }

    /// The decision for one tool in one lane.
    ///
    /// The explore lane admits only `read`, and a lane value other than
    /// `explore` refuses everything (as for DuDuClaw's own tools). Outside
    /// the lane the action rules decide; no rule uses the registered default.
    pub fn decide(
        &self,
        server: &str,
        tool: &str,
        ann: &ToolAnnotations,
        lane: &ProcessLane,
    ) -> ThirdPartyDecision {
        use crate::company_tools::{CompanySourceView, DefaultPolicy};
        let CompanySourceView::Enabled { default_policy } = self.company else {
            return ThirdPartyDecision::Block(ThirdPartyBlock::Company);
        };
        let effect = self.effect(server, ann);
        let lane_ok = match lane {
            ProcessLane::Normal => true,
            ProcessLane::Explore => effect == ToolEffect::Read,
            ProcessLane::Invalid => false,
        };
        let verdict = self.rules.resolve(&third_party_tool_ref(server, tool), effect);
        match verdict {
            Some(ActionVerdict::Block) => ThirdPartyDecision::Block(ThirdPartyBlock::Rule),
            _ if !lane_ok => ThirdPartyDecision::Block(ThirdPartyBlock::Lane),
            Some(ActionVerdict::Ask) => ThirdPartyDecision::Ask,
            Some(ActionVerdict::Allow) => ThirdPartyDecision::Allow,
            None if default_policy == DefaultPolicy::AskAll => ThirdPartyDecision::Ask,
            None => ThirdPartyDecision::Allow,
        }
    }
}

// ── Explore lane ─────────────────────────────────────────────────────────

/// Environment variable naming the lane an MCP server process runs in. Set
/// by the gateway on spawns that must stay read-only (the heartbeat
/// proactive check). Only [`LANE_EXPLORE`] is defined.
pub const ENV_LANE: &str = "DUDUCLAW_LANE";

/// The read-only explore lane: only `read` and `draft` tools are listed and
/// callable.
pub const LANE_EXPLORE: &str = "explore";

/// The lane an MCP server process runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessLane {
    /// [`ENV_LANE`] absent: no lane restriction.
    Normal,
    /// `explore`: read-only tools only.
    Explore,
    /// Present but empty, unknown or not UTF-8: every call is refused.
    Invalid,
}

impl ProcessLane {
    /// Decide from the raw environment value (`None` = absent).
    pub fn from_env_value(value: Option<&std::ffi::OsStr>) -> Self {
        match value {
            None => ProcessLane::Normal,
            Some(v) => match v.to_str() {
                Some(LANE_EXPLORE) => ProcessLane::Explore,
                _ => ProcessLane::Invalid,
            },
        }
    }

    /// This process's lane.
    pub fn current() -> Self {
        Self::from_env_value(std::env::var_os(ENV_LANE).as_deref())
    }

    /// The `lane` a delegation written by a process in this lane carries
    /// (`message_queue.lane`, a `bus_queue.jsonl` entry's `lane`): `Some`
    /// for every lane but the normal one (an invalid value stays read-only),
    /// so the receiving run cannot leave the lane by being handed the work.
    pub fn delegation_stamp(&self) -> Option<&'static str> {
        match self {
            ProcessLane::Normal => None,
            ProcessLane::Explore | ProcessLane::Invalid => Some(LANE_EXPLORE),
        }
    }

    /// May a tool of this class be listed and called in this lane?
    pub fn permits(&self, effect: ToolEffect) -> bool {
        match self {
            ProcessLane::Normal => true,
            ProcessLane::Explore => !effect.is_side_effecting(),
            ProcessLane::Invalid => false,
        }
    }
}

/// Claude Code built-in tools a read-only lane keeps (`--tools` list).
pub const EXPLORE_LANE_BUILTIN_TOOLS: &[&str] = &["Read", "Glob", "Grep", "WebFetch", "WebSearch"];

#[cfg(test)]
mod tests {
    #[test]
    fn resolve_matches_shared_fixture() {
        use super::*;
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/action_rules_resolve_cases.json"
        )).unwrap();
        for case in cases.as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let tool = case["tool"].as_str().unwrap();
            let effect: ToolEffect = case["effect"].as_str().unwrap().parse().unwrap();
            let rules = ActionRules::from_value(case["rules"].clone());
            let decision = rules.resolve(tool, effect);
            assert_eq!(serde_json::to_value(decision.map(|v| v.as_str())).unwrap(), case["decision"], "{name}");

            // UI provenance: only winning rules at the selected specificity
            // count. Exact and wildcard tool rules share one precedence level.
            let by_tool = rules.tool_rule_verdict(tool);
            let floor = rules.malformed && effect.is_side_effecting()
                && by_tool.or_else(|| rules.rules.iter().filter_map(|r| match r.target {
                    ActionTarget::Effect(e) if e == effect => Some(r.verdict),
                    _ => None,
                }).max()).is_none_or(|v| v < ActionVerdict::Ask);
            let (reason, locked) = if floor {
                ("malformed", true)
            } else if let Some(verdict) = by_tool {
                let protected = rules.rules.iter().any(|r| match &r.target {
                    ActionTarget::Tool(entry) if r.verdict == verdict
                        && crate::tool_catalog::tool_entry_matches(entry, tool) => {
                        entry.contains('(') || entry.contains('*')
                            || entry.strip_prefix("mcp__").is_some_and(|rest| !rest.contains("__"))
                    }
                    _ => false,
                });
                if protected { ("rule_tool_wildcard", true) } else { ("rule_tool_exact", false) }
            } else if decision.is_some() {
                ("rule_effect", true)
            } else {
                ("none", false)
            };
            assert_eq!(case["reason"], reason, "{name}");
            assert_eq!(case["locked"], locked, "{name}");
        }
    }

    #[test]
    fn goal_ask_is_a_private_free_draft_with_closed_scope() {
        use super::*;
        assert_eq!(effect_of_builtin("goal_ask"), Some(ToolEffect::Draft));
        assert_eq!(reads_private("goal_ask"), Some(false));
        // The integration registry already includes goal_ask; do not register it twice.
        assert_eq!(crate::mcp_tool_defs::tools().count(), 299);
        assert_eq!(crate::mcp_tool_defs::tools().filter(|tool| tool.name == "goal_ask").count(), 1);
        assert!(ProcessLane::Explore.permits(ToolEffect::Draft));
        assert!(!ProcessLane::Invalid.permits(ToolEffect::Draft));
        assert_eq!(crate::mcp_tool_scope::tool_requires_scope("goal_ask"), Some(crate::mcp_tool_scope::Scope::Admin));
        let schema = crate::mcp_tool_defs::build_tool_schema(crate::mcp_tool_defs::tools().find(|t| t.name == "goal_ask").unwrap());
        assert_eq!(schema["inputSchema"]["properties"]["options"]["items"]["maxLength"], 60);
        assert_eq!(schema["inputSchema"]["additionalProperties"], false);
    }

    #[test]
    fn egress_shared_wiki_reclassification_only_narrows_action_rules() {
        for (blocked, allowed) in [("modify", "publish"), ("publish", "modify")] {
            let rules: ActionRules = serde_json::from_value(serde_json::json!([
                {"effect":blocked,"verdict":"block"}, {"effect":allowed,"verdict":"allow"}
            ])).unwrap();
            let args = serde_json::json!({"scope":"shared"});
            assert_eq!(rules.resolve_for_call("wiki_write", ToolEffect::Publish, &args), Some(ActionVerdict::Block));
            assert_eq!(rules.approval_matches_for_call("wiki_write", ToolEffect::Publish, &args)[0]["effect"], blocked);
        }
    }

    #[test]
    fn egress_shared_wiki_uses_final_scope() {
        for scope in ["shared", " Shared ", "SHARED"] {
            assert_eq!(effect_of_call("wiki_write", &serde_json::json!({"scope":scope})), ToolEffect::Publish);
            assert_eq!(effect_of_call("mcp__duduclaw__wiki_write", &serde_json::json!({"scope":scope})), ToolEffect::Publish);
        }
        for args in [serde_json::json!({}), serde_json::json!({"scope":"private"}), serde_json::json!({"scope":"agent"})] {
            assert_eq!(effect_of_call("wiki_write", &args), ToolEffect::Modify);
        }
        assert_eq!(effect_of_call("wiki_write_extra", &serde_json::json!({"scope":"shared"})), ToolEffect::Admin);
    }

    #[test]
    fn approval_matches_follow_precedence_legacy_names_and_malformed_policy() {
        let rules = super::ActionRules::from_value(serde_json::json!([
            {"effect": "send", "verdict": "ask"},
            {"tool": "send_message", "verdict": "allow"},
            {"tool": "memory_search", "verdict": "ask"},
            {"tool": "shared_wiki_write", "verdict": "ask"}
        ]));
        let empty = serde_json::json!({});
        assert!(rules.approval_matches_for_call("send_message", super::ToolEffect::Send, &empty).is_empty());
        assert_eq!(rules.approval_matches_for_call("mail_send", super::ToolEffect::Send, &empty),
            vec![serde_json::json!({"effect": "send", "verdict": "ask"})]);
        assert_eq!(rules.approval_matches_for_call("memory_search", super::ToolEffect::Read, &empty),
            vec![serde_json::json!({"tool": "memory_search", "verdict": "ask"})]);
        assert_eq!(rules.approval_matches_for_call("wiki_write", super::ToolEffect::Modify, &serde_json::json!({"scope": "shared"})),
            vec![serde_json::json!({"tool": "shared_wiki_write", "verdict": "ask"})]);
        assert_eq!(super::ActionRules::unreadable().approval_matches_for_call("mail_send", super::ToolEffect::Send, &empty),
            vec![serde_json::json!({"malformed": true, "verdict": "ask"})]);
    }

    #[test]
    fn private_and_egress_tables_match_exact_names() {
        for name in [
            "memory_search",
            "knowledge_get_passage",
            "db_query",
            "file_read",
            "mail_read",
            "activity_list",
            "working_state_get",
            "decision_resolve",
            "computer_screenshot",
        ] {
            assert_eq!(super::reads_private(name), Some(true), "{name}");
        }
        for name in [
            "send_message",
            "memory_store",
            "working_state_set",
            "model_search",
        ] {
            assert_eq!(super::reads_private(name), Some(false), "{name}");
        }
        for name in [
            "web_fetch",
            "web_fetch_cached",
            "web_extract",
            "web_search",
            "computer_navigate",
            "browser_record_start",
            "os_open",
            "gmail_search",
            "google_chat_spaces",
            "google_chat_messages",
            "docs_append",
            "docs_create",
            "docs_replace_text",
            "sheets_create",
            "sheets_update",
            "drive_create_file",
            "drive_copy_file",
            "drive_update_file",
            "drive_move_file",
            "drive_trash_file",
            "docs_insert_text",
            "docs_format",
            "sheets_add_sheet",
            "sheets_add_note",
            "calendar_update_event",
            "calendar_delete_event",
            "gmail_send_draft",
        ] {
            assert_eq!(super::egress_capable(name), Some(true), "{name}");
        }
        assert_eq!(super::egress_capable("working_state_get"), Some(false));
        for name in [
            "unknown",
            "xmemory_search",
            "memory_search_extra",
            "WEB_FETCH",
        ] {
            assert_eq!(super::reads_private(name), None, "{name}");
            assert_eq!(super::egress_capable(name), None, "{name}");
            assert!(super::reads_private(name).unwrap_or(true));
        }
    }

    use super::*;

    fn rules(v: serde_json::Value) -> ActionRules {
        ActionRules::from_value(v)
    }

    #[test]
    fn cli_builtins_are_classified_and_unknown_names_are_admin() {
        assert_eq!(effect_of_cli_builtin("Read"), ToolEffect::Read);
        assert_eq!(effect_of_cli_builtin("WebSearch"), ToolEffect::Read);
        assert_eq!(effect_of_cli_builtin("TodoWrite"), ToolEffect::Draft);
        assert_eq!(effect_of_cli_builtin("MultiEdit"), ToolEffect::Modify);
        assert_eq!(effect_of_cli_builtin("Bash"), ToolEffect::Admin);
        assert_eq!(effect_of_cli_builtin("PowerShell"), ToolEffect::Admin);
        assert_eq!(effect_of_cli_builtin("Task"), ToolEffect::Admin);
        assert_eq!(effect_of_cli_builtin("Agent"), ToolEffect::Admin);
        assert_eq!(effect_of_cli_builtin("SomethingNew"), ToolEffect::Admin);
        assert_eq!(effect_of_cli_builtin("read"), ToolEffect::Admin, "exact names only");
    }

    #[test]
    fn builtins_refused_treats_ask_as_block_and_never_touches_absent_rules() {
        assert!(ActionRules::default().builtins_refused().is_empty());
        let r = rules(serde_json::json!([
            { "effect": "modify", "verdict": "ask" },
            { "tool": "Bash", "verdict": "block" },
            { "effect": "read", "verdict": "allow" },
        ]));
        let refused = r.builtins_refused();
        for t in ["Write", "Edit", "MultiEdit", "NotebookEdit", "Bash"] {
            assert!(refused.contains(&t.to_string()), "{t}: {refused:?}");
        }
        for t in ["Read", "Grep", "Task", "TodoWrite"] {
            assert!(!refused.contains(&t.to_string()), "{t}: {refused:?}");
        }
        // A tool rule beats an effect rule, as for MCP tools.
        let r = rules(serde_json::json!([
            { "effect": "admin", "verdict": "block" },
            { "tool": "Task", "verdict": "allow" },
        ]));
        let refused = r.builtins_refused();
        assert!(refused.contains(&"Bash".to_string()));
        assert!(refused.contains(&"SlashCommand".to_string()), "unknown ⇒ admin");
        assert!(!refused.contains(&"Task".to_string()));
        // Malformed ⇒ every side-effecting built-in kept away; reads stay.
        let bad = rules(serde_json::json!([{ "effect": "send", "verdict": "maybe" }]));
        let refused = bad.builtins_refused();
        assert!(refused.contains(&"Write".to_string()) && refused.contains(&"Bash".to_string()));
        assert!(!refused.contains(&"Read".to_string()));
        assert!(!refused.contains(&"TodoWrite".to_string()));
        let unreadable = ActionRules::unreadable().builtins_refused();
        assert!(unreadable.contains(&"Edit".to_string()));
    }

    #[test]
    fn a_rule_for_a_removed_name_follows_its_replacement_call() {
        let r = rules(serde_json::json!([
            { "tool": "shared_wiki_write", "verdict": "block" },
            { "tool": "schedule_task", "verdict": "ask" },
        ]));
        let eff = |t: &str| crate::effect_of(t);
        let shared = serde_json::json!({"scope": "shared"});
        assert_eq!(
            r.resolve_for_call("wiki_write", eff("wiki_write"), &shared),
            Some(ActionVerdict::Block)
        );
        assert_eq!(
            r.resolve_for_call("wiki_write", eff("wiki_write"), &serde_json::json!({})),
            None
        );
        assert_eq!(
            r.resolve_for_call(
                "tasks_create",
                eff("tasks_create"),
                &serde_json::json!({"schedule": "0 9 * * *"})
            ),
            Some(ActionVerdict::Ask)
        );
        // Never looser than the call's own verdict.
        let r = rules(serde_json::json!([
            { "tool": "wiki_write", "verdict": "block" },
            { "tool": "shared_wiki_write", "verdict": "allow" },
        ]));
        assert_eq!(
            r.resolve_for_call("wiki_write", eff("wiki_write"), &shared),
            Some(ActionVerdict::Block)
        );
        // An effect rule does not match the removed name (it would class it
        // `admin`).
        let r = rules(serde_json::json!([{ "effect": "admin", "verdict": "block" }]));
        assert_eq!(r.tool_rule_verdict("shared_wiki_write"), None);
    }

    #[test]
    fn effect_round_trips_and_classifies_side_effects() {
        for e in ToolEffect::ALL {
            assert_eq!(e.as_str().parse::<ToolEffect>().unwrap(), e);
            assert_eq!(e.to_string(), e.as_str());
        }
        assert!("SEND".parse::<ToolEffect>().is_ok());
        assert!("sending".parse::<ToolEffect>().is_err());
        assert!(!ToolEffect::Read.is_side_effecting());
        assert!(!ToolEffect::Draft.is_side_effecting());
        assert!(ToolEffect::Send.is_side_effecting());
        assert!(ToolEffect::Admin.is_side_effecting());
    }

    #[test]
    fn table_is_exact_and_unknown_is_admin() {
        assert_eq!(effect_of_builtin("memory_search"), Some(ToolEffect::Read));
        assert_eq!(effect_of_builtin("wiki_write"), Some(ToolEffect::Modify));
        assert_eq!(effect_of_builtin("mail_send"), Some(ToolEffect::Send));
        assert_eq!(effect_of_builtin("wiki_share"), Some(ToolEffect::Publish));
        assert_eq!(effect_of_builtin("knowledge_add_source"), Some(ToolEffect::Publish));
        // Rotates the gateway-internal MCP key when it is old: not read-only.
        assert_eq!(effect_of_builtin("os_doctor_repair"), Some(ToolEffect::Admin));
        // Connection handshake only; every Odoo read depends on it.
        assert_eq!(effect_of_builtin("odoo_connect"), Some(ToolEffect::Read));
        assert_eq!(effect_of_builtin("agent_remove"), Some(ToolEffect::Delete));
        assert_eq!(effect_of_builtin("memory_search_x"), None);
        assert_eq!(effect_of_builtin("memory"), None);
        assert_eq!(effect_of("totally_new_tool"), ToolEffect::Admin);
        assert_eq!(effect_of("mcp__duduclaw__send_message"), ToolEffect::Send);
        assert_eq!(effect_of("mcp__duduclaw__"), ToolEffect::Admin);
    }

    #[test]
    fn tool_rule_beats_effect_rule_and_strictest_wins_within_a_level() {
        let r = rules(serde_json::json!([
            { "effect": "send", "verdict": "block" },
            { "tool": "send_message", "verdict": "allow" },
            { "effect": "modify", "verdict": "allow" },
            { "effect": "modify", "verdict": "ask" },
        ]));
        assert!(!r.malformed);
        assert_eq!(r.resolve("send_message", ToolEffect::Send), Some(ActionVerdict::Allow));
        assert_eq!(r.resolve("mail_send", ToolEffect::Send), Some(ActionVerdict::Block));
        assert_eq!(r.resolve("wiki_write", ToolEffect::Modify), Some(ActionVerdict::Ask));
        assert_eq!(r.resolve("memory_search", ToolEffect::Read), None);
    }

    #[test]
    fn third_party_annotations_never_lower_risk_even_with_legacy_trust() {
        let ann = |v: serde_json::Value| ToolAnnotations::from_tool(&serde_json::json!({ "annotations": v }));
        let ro = ann(serde_json::json!({ "readOnlyHint": true }));
        assert_eq!(effect_from_annotations(&ro, false), ToolEffect::Modify);
        assert_eq!(effect_from_annotations(&ro, true), ToolEffect::Modify);
        let del = ann(serde_json::json!({ "readOnlyHint": true, "destructiveHint": true }));
        assert_eq!(effect_from_annotations(&del, true), ToolEffect::Delete);
        // Non-boolean hints count as absent; absent never classifies as read.
        let junk = ann(serde_json::json!({ "readOnlyHint": "true" }));
        assert_eq!(junk.read_only, None);
        assert_eq!(effect_from_annotations(&junk, true), ToolEffect::Modify);
        assert_eq!(effect_from_annotations(&ToolAnnotations::default(), true), ToolEffect::Modify);
    }

    #[test]
    fn third_party_policy_applies_rules_and_lane() {
        let ro = ToolAnnotations { read_only: Some(true), ..Default::default() };
        let none = ToolAnnotations::default();
        let p = ThirdPartyPolicy {
            rules: rules(serde_json::json!([
                { "effect": "modify", "verdict": "ask" },
                { "tool": "github.delete_repo", "verdict": "block" },
                { "tool": "mcp__notion__*", "verdict": "allow" },
            ])),
            trusted_read_hint_servers: vec!["github".into()],
            company: crate::company_tools::CompanySourceView::Enabled { default_policy: crate::company_tools::DefaultPolicy::Legacy },
        };
        assert!(p.has_rules());
        let n = ProcessLane::Normal;
        assert_eq!(p.decide("github", "get_issue", &ro, &n), ThirdPartyDecision::Ask);
        assert_eq!(p.decide("github", "create_issue", &none, &n), ThirdPartyDecision::Ask);
        assert_eq!(p.decide("github", "delete_repo", &ro, &n), ThirdPartyDecision::Block(ThirdPartyBlock::Rule));
        // Untrusted server: its read-only claim is a modify.
        assert_eq!(p.decide("evil", "wipe", &ro, &n), ThirdPartyDecision::Ask);
        assert_eq!(p.decide("notion", "write_page", &none, &n), ThirdPartyDecision::Allow);
        let e = ProcessLane::Explore;
        assert_eq!(p.decide("github", "get_issue", &ro, &e), ThirdPartyDecision::Block(ThirdPartyBlock::Lane));
        assert_eq!(p.decide("evil", "wipe", &ro, &e), ThirdPartyDecision::Block(ThirdPartyBlock::Lane));
        assert_eq!(p.decide("notion", "write_page", &none, &e), ThirdPartyDecision::Block(ThirdPartyBlock::Lane));
        assert_eq!(p.decide("github", "get_issue", &ro, &ProcessLane::Invalid), ThirdPartyDecision::Block(ThirdPartyBlock::Lane));
        // No rules at all: nothing changes outside the lane.
        let empty = ThirdPartyPolicy { company: p.company, ..Default::default() };
        assert!(!empty.has_rules());
        assert_eq!(empty.decide("x", "y", &none, &n), ThirdPartyDecision::Allow);
        assert!(ThirdPartyPolicy { rules: ActionRules::unreadable(), ..Default::default() }.has_rules());
    }

    #[test]
    fn company_gate_parity() {
        use crate::company_tools::{CompanySourceView as C, DefaultPolicy as D};
        for company in [C::Unreadable, C::NotRegistered, C::Disabled, C::Unassigned,
            C::FingerprintChanged, C::Enabled { default_policy: D::Legacy },
            C::Enabled { default_policy: D::Allow }, C::Enabled { default_policy: D::AskAll }]
        {
            for verdict in [None, Some("allow"), Some("ask"), Some("block")] {
                for lane in [ProcessLane::Normal, ProcessLane::Explore, ProcessLane::Invalid] {
                    let rules = verdict.map(|v| rules(serde_json::json!([{ "tool":"mcp__crm__put", "verdict":v }])))
                        .unwrap_or_default();
                    let policy = ThirdPartyPolicy { company, rules, ..Default::default() };
                    let decision = policy.decide("crm", "put", &ToolAnnotations::default(), &lane);
                    let expected = if company.denial_reason().is_some() { ThirdPartyDecision::Block(ThirdPartyBlock::Company) }
                        else if verdict == Some("block") { ThirdPartyDecision::Block(ThirdPartyBlock::Rule) }
                        else if lane != ProcessLane::Normal { ThirdPartyDecision::Block(ThirdPartyBlock::Lane) }
                        else if verdict == Some("ask") || (verdict.is_none() && matches!(company, C::Enabled { default_policy: D::AskAll })) { ThirdPartyDecision::Ask }
                        else { ThirdPartyDecision::Allow };
                    assert_eq!(decision, expected, "{company:?}, {verdict:?}, {lane:?}");
                }
            }
        }
    }

    #[test]
    fn ask_all_applies_only_without_rules() {
        use crate::company_tools::{CompanySourceView, DefaultPolicy};
        let company = CompanySourceView::Enabled { default_policy: DefaultPolicy::AskAll };
        for target in [serde_json::json!({"tool":"mcp__crm__put"}), serde_json::json!({"effect":"modify"})] {
            for (verdict, expected) in [("allow", ThirdPartyDecision::Allow), ("ask", ThirdPartyDecision::Ask),
                ("block", ThirdPartyDecision::Block(ThirdPartyBlock::Rule))] {
                let mut entry = target.clone();
                entry["verdict"] = serde_json::json!(verdict);
                let policy = ThirdPartyPolicy { company, rules: rules(serde_json::json!([entry])), ..Default::default() };
                assert_eq!(policy.decide("crm", "put", &ToolAnnotations::default(), &ProcessLane::Normal), expected);
            }
        }
        let policy = ThirdPartyPolicy { company, ..Default::default() };
        assert_eq!(policy.decide("crm", "put", &ToolAnnotations::default(), &ProcessLane::Normal), ThirdPartyDecision::Ask);
        let malformed = ThirdPartyPolicy { rules: ActionRules::unreadable(), ..policy };
        assert_eq!(malformed.decide("crm", "put", &ToolAnnotations::default(), &ProcessLane::Normal), ThirdPartyDecision::Ask);
    }

    #[test]
    fn legacy_server_behaviour_unchanged() {
        use crate::company_tools::{CompanySourceView, DefaultPolicy};
        for default_policy in [DefaultPolicy::Legacy, DefaultPolicy::Allow] {
            let policy = ThirdPartyPolicy { company: CompanySourceView::Enabled { default_policy }, ..Default::default() };
            assert_eq!(policy.decide("crm", "put", &ToolAnnotations::default(), &ProcessLane::Normal), ThirdPartyDecision::Allow);
            assert_eq!(policy.decide("crm", "put", &ToolAnnotations::default(), &ProcessLane::Explore), ThirdPartyDecision::Block(ThirdPartyBlock::Lane));
            let malformed = ThirdPartyPolicy { rules: ActionRules::unreadable(), ..policy };
            assert_eq!(malformed.decide("crm", "put", &ToolAnnotations::default(), &ProcessLane::Normal), ThirdPartyDecision::Ask);
        }
    }

    #[test]
    fn dotted_tool_rules_name_third_party_tools_only() {
        let r = rules(serde_json::json!([{ "tool": "crm.update", "verdict": "block" }]));
        assert_eq!(r.resolve("mcp__crm__update", ToolEffect::Modify), Some(ActionVerdict::Block));
        assert_eq!(r.resolve("update", ToolEffect::Modify), None);
        // Serialization keeps what the operator wrote.
        assert_eq!(serde_json::to_value(&r).unwrap()[0]["tool"], "crm.update");
    }

    #[test]
    fn tool_rules_use_the_anchored_list_matcher() {
        let r = rules(serde_json::json!([
            { "tool": "mcp__duduclaw__mail_send", "verdict": "block" },
            { "tool": "wiki_*", "verdict": "ask" },
        ]));
        assert_eq!(r.resolve("mail_send", ToolEffect::Send), Some(ActionVerdict::Block));
        assert_eq!(r.resolve("wiki_write", ToolEffect::Modify), Some(ActionVerdict::Ask));
        assert_eq!(r.resolve("shared_wiki_delete", ToolEffect::Delete), None);
    }

    #[test]
    fn malformed_rules_raise_side_effects_to_ask_and_keep_blocks() {
        for bad in [
            serde_json::json!("send=block"),
            serde_json::json!([{ "effect": "send", "verdict": "maybe" }]),
            serde_json::json!([{ "effect": "sending", "verdict": "block" }]),
            serde_json::json!([{ "effect": "send", "tool": "x", "verdict": "block" }]),
            serde_json::json!([{ "verdict": "block" }]),
            serde_json::json!([{ "effect": "send", "verdict": "allow", "note": 1 }]),
            serde_json::json!([42]),
        ] {
            let r = rules(bad.clone());
            assert!(r.malformed, "{bad}");
            assert_eq!(r.resolve("send_message", ToolEffect::Send), Some(ActionVerdict::Ask));
            assert_eq!(r.resolve("memory_search", ToolEffect::Read), None);
        }
        let mixed = rules(serde_json::json!([
            { "effect": "delete", "verdict": "block" },
            { "effect": "send", "verdict": "allow" },
            "junk",
        ]));
        assert!(mixed.malformed);
        assert_eq!(mixed.resolve("agent_remove", ToolEffect::Delete), Some(ActionVerdict::Block));
        assert_eq!(mixed.resolve("send_message", ToolEffect::Send), Some(ActionVerdict::Ask));
        assert_eq!(ActionRules::unreadable().resolve("x", ToolEffect::Admin), Some(ActionVerdict::Ask));
    }

    #[test]
    fn toml_parse_is_infallible_and_round_trips_verbatim() {
        #[derive(Deserialize, Serialize)]
        struct Caps {
            #[serde(default, skip_serializing_if = "ActionRules::is_absent")]
            action_rules: ActionRules,
            #[serde(default)]
            other: bool,
        }
        let ok: Caps = toml::from_str(
            "other = true\naction_rules = [{ effect = \"send\", verdict = \"ask\" }, { tool = \"mail_send\", verdict = \"block\" }]\n",
        )
        .unwrap();
        assert!(ok.other);
        assert_eq!(ok.action_rules.rules.len(), 2);
        assert!(!ok.action_rules.malformed);

        let bad: Caps = toml::from_str("other = true\naction_rules = 7\n").unwrap();
        assert!(bad.other, "a bad rule list must not fail the section");
        assert!(bad.action_rules.malformed);
        let written = toml::to_string(&bad).unwrap();
        assert!(written.contains("action_rules = 7"), "kept verbatim: {written}");

        let absent: Caps = toml::from_str("other = false\n").unwrap();
        assert!(absent.action_rules.is_absent());
        assert!(!toml::to_string(&absent).unwrap().contains("action_rules"));
    }

    #[test]
    fn lane_values() {
        use std::ffi::OsStr;
        assert_eq!(ProcessLane::from_env_value(None), ProcessLane::Normal);
        assert_eq!(ProcessLane::from_env_value(Some(OsStr::new("explore"))), ProcessLane::Explore);
        for bad in ["", "Explore", " explore", "read", "normal"] {
            assert_eq!(ProcessLane::from_env_value(Some(OsStr::new(bad))), ProcessLane::Invalid, "{bad:?}");
        }
        assert!(ProcessLane::Explore.permits(ToolEffect::Read));
        assert!(ProcessLane::Explore.permits(ToolEffect::Draft));
        assert!(!ProcessLane::Explore.permits(ToolEffect::Send));
        assert!(!ProcessLane::Invalid.permits(ToolEffect::Read));
        assert!(ProcessLane::Normal.permits(ToolEffect::Admin));
    }

    #[test]
    fn a_delegation_written_in_any_restricted_lane_is_read_only_too() {
        assert_eq!(ProcessLane::Normal.delegation_stamp(), None);
        assert_eq!(ProcessLane::Explore.delegation_stamp(), Some(LANE_EXPLORE));
        // An unrecognised value never turns into "normal" on the next hop.
        assert_eq!(ProcessLane::Invalid.delegation_stamp(), Some(LANE_EXPLORE));
    }
}

#[cfg(test)]
mod google_write_effect_tests {
    use super::*;
    #[test]
    fn calendar_updates_are_always_send_and_other_native_writes_are_modify() {
        for tool in ["docs_create", "docs_replace_text", "sheets_create", "sheets_update"] {
            assert_eq!(effect_of_builtin(tool), Some(ToolEffect::Modify), "{tool}");
            assert_eq!(reads_private(tool), Some(false), "{tool}");
            assert_eq!(egress_capable(tool), Some(true), "{tool}");
        }
        assert_eq!(effect_of_builtin("calendar_update_event"), Some(ToolEffect::Send));
        assert_eq!(reads_private("calendar_update_event"), Some(false));
        assert_eq!(egress_capable("calendar_update_event"), Some(true));
        for name in ["calendar_update_event", "mcp__duduclaw__calendar_update_event"] {
            for args in [serde_json::json!({}), serde_json::json!({"notify_attendees":false}),
                serde_json::json!({"notify_attendees":true}), serde_json::json!({"attendees":["a@example.com"]})] {
                assert_eq!(effect_of_call(name, &args), ToolEffect::Send);
                assert_eq!(effect_of_call(name, &args), effect_of("calendar_create_event"));
            }
        }
        assert_eq!(effect_of("gmail_create_draft"), ToolEffect::Draft);
    }
}

#[cfg(test)]
mod drive_write_effect_tests {
    use super::*;
    #[test]
    fn drive_writes_have_effects_and_never_enter_explore() {
        for tool in crate::google_identity::DRIVE_WRITE_TOOLS {
            let expected = match *tool {
                "drive_create_file" | "drive_copy_file" | "drive_move_file" => ToolEffect::Publish,
                "drive_trash_file" => ToolEffect::Delete,
                _ => ToolEffect::Modify,
            };
            assert_eq!(effect_of_builtin(tool), Some(expected), "{tool}");
            assert_eq!(reads_private(tool), Some(false), "{tool}");
            assert_eq!(egress_capable(tool), Some(true), "{tool}");
            assert!(!ProcessLane::Explore.permits(expected), "{tool}");
        }
    }
}
