//! The MCP tool registration face — what `tools/list` advertises.
//!
//! ## Why this is split by family (O7, 2026-09-29)
//!
//! This used to be one 4,252-line `const TOOLS: &[ToolDef]` literal. Every
//! entry here is a **fixed per-spawn prompt cost**: the CLI reads `tools/list`
//! once per session and the whole payload lands in the model's context before
//! the first user token, so the table is both a registry and a budget. Splitting
//! it by tool family keeps each file reviewable and makes the budget visible
//! per area instead of buried in a single wall of text.
//!
//! The groups are **contiguous slices of the original registration order** —
//! `tools/list` order is unchanged from the single-literal version, which keeps
//! the golden byte budget in `mcp::tools_list_budget_tests` comparable across
//! the split.
//!
//! ## Description budget
//!
//! A tool `description` is capped at 200 bytes and a `ParamDef` description at
//! 200 bytes, enforced by `mcp::tools_list_budget_tests`. Long prose — worked
//! examples, full JSON schemas, rationale — belongs in
//! `docs/guides/mcp-tools.md` (or the tool's own spec page, e.g.
//! `docs/spec/task-packet.md`), referenced from the description.
//!
//! ## Adding a tool
//!
//! 1. Add the `ToolDef` to the matching family file (create a new one and
//!    register it in [`TOOL_GROUPS`] if no family fits).
//! 2. Add the enforced scope arm in `mcp_auth::tool_requires_scope`.
//! 3. Add the catalog row in `crate::tool_catalog` (person-only tools use
//!    `crate::mcp_person_tools` instead and never enter employee pickers) — the drift tests
//!    (`tool_catalog_covers_all_advertised_tools`,
//!    `test_catalog_scopes_match_tool_requires_scope`) fail otherwise.
//! 4. If the tool is gated by a per-agent capability, add it to the matching
//!    list in `duduclaw_cli::mcp::tools_list` so *discoverable ⇔ callable* holds.

use serde_json::Value;

pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub params: &'static [ParamDef],
}

pub struct ParamDef {
    pub name: &'static str,
    pub description: &'static str,
    pub required: bool,
}

mod agents;
mod annotations;
mod channels;
mod data;
mod exec;
mod fork;
mod google;
mod inference;
mod integrations;
mod knowledge;
mod memory;
mod odoo;
mod ops;
mod os;
mod recording;
mod skills;
mod tasks;
mod wiki;

/// Every tool family, in registration order. The concatenation of these slices
/// is exactly the old single `TOOLS` literal.
///
/// A `const` slice-of-slices rather than a `LazyLock<Vec<_>>` on purpose: the
/// table is static data and must not cost a heap allocation or a one-time lock
/// on the `tools/list` path.
pub const TOOL_GROUPS: &[&[ToolDef]] = &[
    channels::TOOLS,
    memory::TOOLS,
    agents::TOOLS,
    skills::TOOLS,
    ops::TOOLS,
    inference::TOOLS,
    odoo::TOOLS,
    google::TOOLS,
    integrations::TOOLS,
    wiki::TOOLS,
    exec::TOOLS,
    tasks::TOOLS,
    fork::TOOLS,
    data::TOOLS,
    os::TOOLS,
    recording::TOOLS,
    knowledge::TOOLS,
];

/// Every advertised tool, in registration order.
///
/// Replaces the old `TOOLS.iter()`: Rust cannot concatenate `const` slices, so
/// the flattening lives here instead of at each call site.
pub fn tools() -> impl Iterator<Item = &'static ToolDef> + Clone {
    TOOL_GROUPS.iter().copied().flatten()
}

// ── External tool whitelist (W19-P0 BUG-QA-001) ─────────────
/// Tools visible to external MCP clients (`principal.is_external = true`).
/// Exactly 7 tools are exposed; all others are hidden to reduce attack surface.
pub const EXTERNAL_TOOLS_WHITELIST: &[&str] = &[
    "memory_search",
    "memory_store",
    "memory_read",
    "wiki_read",
    "wiki_write",
    "wiki_search",
    "send_message",
];

// ── Parameter types ──────────────────────────────────────────

/// JSON Schema types of the parameters that are not strings, as
/// `(tool, param, type)`. Every other parameter renders as `"string"`; an
/// `"array"` row renders as an array of strings.
///
/// An overlay rather than a field on `ParamDef`: the table holds ~530
/// `ParamDef` literals that are all strings, and a field would have to be
/// spelled out on every one of them. `param_types_name_real_params` keeps
/// each row pointing at a parameter that exists.
pub const PARAM_TYPES: &[(&str, &str, &str)] = &[
    ("drive_create_file", "folder", "boolean"),
    ("docs_format", "operations", "array"),
    ("my_tasks_list", "limit", "integer"),
    ("admin_settings_read", "agent_ids", "array"),
    ("admin_settings_read", "sections", "array"),
    ("admin_settings_propose", "items", "array"),
    ("docs_replace_text", "match_case", "boolean"),
    ("calendar_update_event", "notify_attendees", "boolean"),
    ("calendar_delete_event", "notify_attendees", "boolean"),
    ("calendar_update_event", "attendees", "array"),
    ("sheets_create", "sheet_names", "array"),
    ("sheets_update", "values", "array"),
    ("odoo_inventory_products", "storable_only", "boolean"),
    ("odoo_crm_leads", "limit", "integer"),
    ("odoo_crm_create_lead", "expected_revenue", "number"),
    ("odoo_crm_update_stage", "lead_id", "integer"),
    ("odoo_sale_orders", "limit", "integer"),
    ("odoo_sale_create_quotation", "partner_id", "integer"),
    ("odoo_sale_create_quotation", "product_id", "integer"),
    ("odoo_sale_create_quotation", "quantity", "number"),
    ("odoo_sale_confirm", "order_id", "integer"),
    ("odoo_inventory_products", "limit", "integer"),
    ("odoo_inventory_check", "product_id", "integer"),
    ("odoo_invoice_list", "limit", "integer"),
    ("odoo_payment_status", "invoice_id", "integer"),
    ("odoo_account_move_get", "move_id", "integer"),
    ("odoo_account_move_draft_create", "partner_id", "integer"),
    ("odoo_account_move_draft_create", "lines", "array"),
    ("odoo_account_move_draft_create", "reversed_entry_id", "integer"),
    ("odoo_account_move_draft_create", "currency_id", "integer"),
    ("odoo_account_move_draft_create", "journal_id", "integer"),
    ("odoo_account_move_draft_create", "invoice_payment_term_id", "integer"),
    ("odoo_account_move_draft_update", "move_id", "integer"),
    ("odoo_account_move_draft_update", "currency_id", "integer"),
    ("odoo_account_move_draft_update", "journal_id", "integer"),
    ("odoo_account_move_draft_update", "invoice_payment_term_id", "integer"),
    ("odoo_account_move_draft_update", "invoice_line_ids", "array"),
    ("odoo_account_payment_register", "move_ids", "array"),
    ("odoo_account_payment_register", "journal_id", "integer"),
    ("odoo_account_payment_register", "amount", "number"),
    ("odoo_account_payment_register", "writeoff_account_id", "integer"),
    ("odoo_account_payment_create_draft", "partner_id", "integer"),
    ("odoo_account_payment_create_draft", "journal_id", "integer"),
    ("odoo_account_payment_create_draft", "amount", "number"),
    ("odoo_account_payment_create_draft", "currency_id", "integer"),
    ("odoo_account_bank_statements", "journal_id", "integer"),
    ("odoo_account_bank_statements", "is_reconciled", "boolean"),
    ("odoo_account_bank_statements", "limit", "integer"),
    ("odoo_account_reconcile", "move_id", "integer"),
    ("odoo_account_reconcile", "outstanding_line_id", "integer"),
    ("odoo_account_reconcile", "move_line_ids", "array"),
    ("odoo_account_reconcile", "partial_reconcile_id", "integer"),
    ("odoo_account_journal_entry_create", "journal_id", "integer"),
    ("odoo_account_journal_entry_create", "lines", "array"),
    ("odoo_account_move_state", "ids", "array"),
    ("odoo_account_master_read", "active", "boolean"),
    ("odoo_account_master_read", "currency_id", "integer"),
    ("odoo_account_master_read", "limit", "integer"),
    ("odoo_account_report", "company_id", "integer"),
    ("odoo_invoice_list", "move_types", "array"),
    ("odoo_search", "limit", "integer"),
    ("odoo_report", "record_id", "integer"),
    ("odoo_partner_search", "limit", "integer"),
    ("odoo_activity_create", "res_id", "integer"),
    ("odoo_activity_create", "user_id", "integer"),
    ("odoo_note_post", "res_id", "integer"),
    ("odoo_attachment_add", "res_id", "integer"),
    ("odoo_message_send", "res_id", "integer"),
    ("odoo_create", "values", "object"),
    ("odoo_write", "ids", "array"),
    ("odoo_write", "values", "object"),
    ("group_history_read", "limit", "integer"),
    ("group_history_read", "before", "integer"),
    ("tasks_create", "cost_cap_cents", "integer"),
    ("tasks_update", "cost_cap_cents", "integer"),
    ("tasks_create", "timeout_secs", "integer"),
    ("knowledge_search", "collections", "array"),
    ("knowledge_search", "limit", "integer"),
    ("knowledge_get_passage", "chunk_id", "integer"),
    ("knowledge_get_passage", "context", "integer"),
    ("computer_click", "x", "integer"),
    ("computer_click", "y", "integer"),
    ("computer_click", "double", "boolean"),
    ("computer_scroll", "x", "integer"),
    ("computer_scroll", "y", "integer"),
    ("computer_scroll", "amount", "integer"),
    ("computer_session_start", "width", "integer"),
    ("computer_session_start", "height", "integer"),
    ("computer_workspace_write", "expected_revision", "integer"),
    // Standalone-profile tools (2026-10, Glama TDQS): handlers read these
    // through `crate::mcp_args`, which also accepts the stringified form.
    ("code_map", "max_files", "integer"),
    ("code_map", "chat_files", "array"),
    ("memory_fetch_batch", "ids", "array"),
    ("memory_fetch_batch", "include_metadata", "boolean"),
    ("google_chat_spaces", "limit", "integer"),
    ("google_chat_messages", "limit", "integer"),
    ("memory_improve", "limit", "integer"),
    ("memory_search", "limit", "integer"),
    ("memory_search", "tags", "array"),
    ("memory_store", "tags", "array"),
    ("user_profile_record", "origin_trust", "number"),
    ("wiki_graph", "depth", "integer"),
    ("wiki_search", "limit", "integer"),
    ("wiki_search", "min_trust", "number"),
    ("wiki_search", "expand", "boolean"),
    ("wiki_write", "update_index", "boolean"),
    ("meeting_transcribe", "write_wiki", "boolean"),
];

/// The JSON Schema type of one parameter (see [`PARAM_TYPES`]).
pub fn param_type(tool: &str, param: &str) -> &'static str {
    PARAM_TYPES
        .iter()
        .find(|(t, p, _)| *t == tool && *p == param)
        .map(|(_, _, ty)| *ty)
        .unwrap_or("string")
}

// ── JSON-RPC helpers ─────────────────────────────────────────

pub fn build_tool_schema(tool: &ToolDef) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();

    for param in tool.params {
        let ty = param_type(tool.name, param.name);
        let mut prop = serde_json::json!({ "type": ty, "description": param.description });
        if ty == "array" {
            // Record-id lists are integers; every other array holds strings.
            let item = match (tool.name, param.name) {
                ("odoo_write" | "odoo_account_move_state", "ids")
                | ("odoo_account_payment_register", "move_ids")
                | ("odoo_account_reconcile", "move_line_ids") => "integer",
                ("odoo_account_move_draft_create" | "odoo_account_journal_entry_create", "lines") => "object",
                ("odoo_account_move_draft_update", "invoice_line_ids") => "array",
                _ => "string",
            };
            prop["items"] = serde_json::json!({ "type": item });
        }
        properties.insert(param.name.to_string(), prop);
        if param.required {
            required.push(Value::String(param.name.to_string()));
        }
    }

    let writeback = matches!(tool.name, "odoo_activity_create" | "odoo_note_post" | "odoo_message_send" | "odoo_attachment_add");
    if writeback {
        for name in ["res_id", "user_id"] {
            if let Some(prop) = properties.get_mut(name) { prop["minimum"] = serde_json::json!(1); }
        }
        for name in ["body", "summary", "note"] {
            if let Some(prop) = properties.get_mut(name) { prop["maxLength"] = serde_json::json!(10_000); }
        }
        if let Some(prop) = properties.get_mut("date_deadline") {
            prop["pattern"] = serde_json::json!("^[0-9]{4}-[0-9]{2}-[0-9]{2}$");
            prop["format"] = serde_json::json!("date");
        }
    }
    if tool.name == "odoo_attachment_add" {
        properties.get_mut("name").unwrap()["maxLength"] = serde_json::json!(255);
        properties.get_mut("file").unwrap()["minLength"] = serde_json::json!(1);
    }
    agents::admin_settings_properties(tool.name, &mut properties);

    if tool.name == "sheets_update" {
        properties.get_mut("values").unwrap()["items"] = serde_json::json!({
            "type":"array", "items":{"type":["string","number","boolean","null"]}
        });
        properties.get_mut("value_input_option").unwrap()["enum"] = serde_json::json!(["RAW","USER_ENTERED"]);
    }
    if matches!(tool.name, "tasks_create" | "tasks_update") {
        properties.insert("cost_cap_cents".into(), serde_json::json!({
            "type": "integer", "minimum": 1, "maximum": i64::MAX,
            "description": tool.params.iter().find(|p| p.name == "cost_cap_cents").map(|p| p.description).unwrap_or("")
        }));
    }
    if tool.name == "tasks_create" {
        properties.insert("timeout_secs".into(), serde_json::json!({
            "type": "integer", "minimum": 30, "maximum": 3600,
            "description": tool.params.iter().find(|p| p.name == "timeout_secs").map(|p| p.description).unwrap_or("")
        }));
        properties.insert("kind".into(),serde_json::json!({"type":"string","enum":["task","goal","discovery"],"default":"task"}));
        properties.insert("discovery".into(),serde_json::json!({
            "type":"object","additionalProperties":false,
            "properties":{
                "approved_root_id":{"type":"string"},"evaluator":{"type":"string"},
                "runtime":{"type":"string"},"model":{"type":"string"},
                "branch_count":{"type":"integer","minimum":1},
                "refine_count":{"type":"integer","minimum":0},
                "max_parallelism":{"type":"integer","minimum":1},
                "direction":{"type":"string","enum":["max","min"],"default":"max"},
                "budget":{"type":"object","additionalProperties":false,"properties":{
                    "max_agent_calls":{"type":"integer","minimum":1},
                    "max_usd":{"type":"number","exclusiveMinimum":0},
                    "max_wall_secs":{"type":"integer","minimum":1},
                    "max_rounds":{"type":"integer","minimum":1}},
                    "required":["max_agent_calls","max_usd","max_wall_secs","max_rounds"]}
            },"required":["approved_root_id","evaluator","runtime","model","branch_count","refine_count","max_parallelism","budget"]
        }));
    }
    if matches!(tool.name, "google_chat_spaces" | "google_chat_messages") {
        let spaces = tool.name == "google_chat_spaces";
        properties.insert("limit".into(), serde_json::json!({
            "type":"integer", "minimum":1, "maximum":if spaces { 50 } else { 100 },
            "default":if spaces { 20 } else { 30 },
        }));
        if spaces {
            properties.get_mut("filter").unwrap()["enum"] = serde_json::json!(["SPACE", "GROUP_CHAT", "DIRECT_MESSAGE"]);
        }
    }
    if tool.name == "group_history_read" {
        properties.insert("limit".into(), serde_json::json!({
            "type":"integer", "minimum":1, "maximum":100, "default":50,
        }));
    }
    if tool.name == "discovery_list" {
        properties.insert(
            "limit".into(),
            serde_json::json!({"type":"integer","minimum":1,"maximum":100,"default":20}),
        );
    }
    let mut input_schema = serde_json::json!({"type":"object","properties":properties,"required":required});
    google::drive_write_schema(tool.name, &mut input_schema);
    if tool.name == "ask_owner" {
        input_schema["properties"]["question"] = serde_json::json!({"type":"string","minLength":1,"maxLength":1000});
        input_schema["properties"]["options"] = serde_json::json!({"type":"array","minItems":2,"maxItems":4,
            "items":{"type":"string","minLength":1,"maxLength":60}});
        input_schema["properties"]["default_option"] = serde_json::json!({"type":"integer","minimum":0,"maximum":3});
        input_schema["properties"]["wait_mins"] = serde_json::json!({"type":"integer","minimum":0});
        input_schema["additionalProperties"] = serde_json::json!(false);
    }
    if tool.name == "goal_ask" {
        input_schema["properties"]["question"] = serde_json::json!({"type":"string","minLength":1,"maxLength":1000});
        input_schema["properties"]["options"] = serde_json::json!({"type":"array","maxItems":4,
            "items":{"type":"string","minLength":1,"maxLength":60}});
        input_schema["properties"]["ttl_secs"] = serde_json::json!({"type":"integer","minimum":1,"default":86400});
        input_schema["additionalProperties"] = serde_json::json!(false);
    }
    let mut schema = serde_json::json!({
        "name": tool.name,
        "description": tool.description,
        "inputSchema": input_schema,
        "annotations": annotations::tool_annotations(tool.name)
    });
    if writeback { schema["inputSchema"]["additionalProperties"] = serde_json::json!(false); }
    if matches!(tool.name, "admin_settings_read" | "admin_settings_propose") {
        schema["inputSchema"]["additionalProperties"] = serde_json::json!(false);
    }
    schema
}

#[cfg(test)]
mod registration_tests {
    use super::{build_tool_schema, tools, EXTERNAL_TOOLS_WHITELIST, PARAM_TYPES, TOOL_GROUPS};

    #[test]
    fn company_timezone_schedule_and_reminder_descriptions() {
        let description = |tool: &str, param: &str| {
            tools().find(|t| t.name == tool).unwrap().params.iter()
                .find(|p| p.name == param).unwrap().description
        };
        let schedule = description("tasks_create", "schedule");
        assert!(schedule.contains("company time zone"));
        assert!(schedule.contains("RFC3339 instant with an offset"));
        let zone = description("tasks_create", "cron_timezone");
        for rule in ["administrator's company time zone", "UTC if unset", "member-origin", "daylight saving", "Explicit zones kept", "member DST zones refused"] {
            assert!(zone.contains(rule), "{zone}");
        }
        let reminder = description("create_reminder", "time");
        assert!(reminder.contains("with an offset"));
        assert!(reminder.contains("company time zone local time"));
        for text in [schedule, zone, reminder] {
            assert!(text.len() <= 200, "description exceeds prompt budget: {text}");
        }
        assert!(tools().find(|t| t.name == "create_reminder").unwrap().description.len() <= 200);
    }

    #[test]
    fn mcp_odoo_attachment_schema_and_effects() {
        let tool = tools().find(|t| t.name == "odoo_attachment_add").unwrap();
        let schema = build_tool_schema(tool);
        let input = &schema["inputSchema"];
        assert_eq!(input["additionalProperties"], false);
        assert_eq!(input["required"], serde_json::json!(["model", "res_id", "file"]));
        assert_eq!(input["properties"].as_object().unwrap().len(), 4);
        assert_eq!(input["properties"]["res_id"]["type"], "integer");
        assert_eq!(input["properties"]["res_id"]["minimum"], 1);
        assert_eq!(input["properties"]["file"]["type"], "string");
        assert_eq!(input["properties"]["file"]["minLength"], 1);
        assert_eq!(input["properties"]["name"]["maxLength"], 255);
        assert!(input["properties"].get("content").is_none());
        assert_eq!(crate::effect_of(tool.name), crate::ToolEffect::Modify);
        assert_eq!(crate::tool_effect::reads_private(tool.name), Some(true));
        assert_eq!(crate::tool_effect::egress_capable(tool.name), Some(true));
        assert!(!EXTERNAL_TOOLS_WHITELIST.contains(&tool.name));
    }

    #[test]
    fn mcp_odoo_writeback_schemas_and_effects() {
        for (name, effect) in [("odoo_activity_create", crate::ToolEffect::Modify),
            ("odoo_note_post", crate::ToolEffect::Modify), ("odoo_message_send", crate::ToolEffect::Send)] {
            let tool = tools().find(|t| t.name == name).unwrap();
            let schema = build_tool_schema(tool);
            let input = &schema["inputSchema"];
            assert_eq!(input["additionalProperties"], false);
            assert_eq!(input["properties"]["res_id"]["type"], "integer");
            assert_eq!(input["properties"]["res_id"]["minimum"], 1);
            let text = if name == "odoo_activity_create" { "summary" } else { "body" };
            assert_eq!(input["properties"][text]["maxLength"], 10_000);
            assert_eq!(input["required"], serde_json::json!(["model", "res_id", text]));
            assert_eq!(crate::effect_of(name), effect);
            assert_eq!(crate::tool_effect::reads_private(name), Some(false));
        }
        let tool = tools().find(|t| t.name == "odoo_activity_create").unwrap();
        let schema = build_tool_schema(tool);
        assert_eq!(schema["inputSchema"]["properties"]["user_id"]["type"], "integer");
        assert_eq!(schema["inputSchema"]["properties"]["date_deadline"]["format"], "date");
    }

    #[test]
    fn odoo_schemas_declare_numeric_and_boolean_parameters() {
        for (tool, param, ty) in PARAM_TYPES.iter().filter(|(tool, _, _)| tool.starts_with("odoo_")) {
            let definition = tools().find(|definition| definition.name == *tool).unwrap();
            assert_eq!(build_tool_schema(definition)["inputSchema"]["properties"][*param]["type"], *ty);
        }
    }

    #[test]
    fn param_types_name_real_params() {
        for (tool, param, ty) in PARAM_TYPES {
            let def = tools()
                .find(|t| t.name == *tool)
                .unwrap_or_else(|| panic!("{tool} not registered"));
            assert!(
                def.params.iter().any(|p| p.name == *param),
                "{tool}.{param} does not exist"
            );
            assert!(
                matches!(*ty, "integer" | "boolean" | "number" | "array" | "object"),
                "{tool}.{param}: {ty}"
            );
        }
    }

    #[test]
    fn task_cost_cap_schemas_declare_positive_integer() {
        for name in ["tasks_create", "tasks_update"] {
            let schema = build_tool_schema(tools().find(|t| t.name == name).unwrap());
            let cap = &schema["inputSchema"]["properties"]["cost_cap_cents"];
            assert_eq!(cap["type"], "integer");
            assert_eq!(cap["minimum"], 1);
            assert_eq!(cap["maximum"], i64::MAX);
            assert!(!schema["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == "cost_cap_cents"));
        }
    }

    #[test]
    fn computer_tool_schemas_declare_integer_and_boolean_params() {
        let schema = |name: &str| build_tool_schema(tools().find(|t| t.name == name).unwrap());
        let click = schema("computer_click");
        let props = &click["inputSchema"]["properties"];
        assert_eq!(props["x"]["type"], "integer");
        assert_eq!(props["y"]["type"], "integer");
        assert_eq!(props["double"]["type"], "boolean");
        assert_eq!(props["button"]["type"], "string");
        assert_eq!(
            click["inputSchema"]["required"],
            serde_json::json!(["x", "y"])
        );
        let scroll = schema("computer_scroll");
        assert_eq!(
            scroll["inputSchema"]["properties"]["amount"]["type"],
            "integer"
        );
        let start = schema("computer_session_start");
        assert_eq!(
            start["inputSchema"]["properties"]["width"]["type"],
            "integer"
        );
        assert_eq!(start["inputSchema"]["required"], serde_json::json!([]));
        // Other tools are untouched.
        let other = schema("memory_get_at");
        for (_, p) in other["inputSchema"]["properties"].as_object().unwrap() {
            assert_eq!(p["type"], "string");
        }
    }

    #[test]
    fn standalone_tool_schemas_declare_real_json_types() {
        let schema = |name: &str| build_tool_schema(tools().find(|t| t.name == name).unwrap());
        let batch = schema("memory_fetch_batch");
        let ids = &batch["inputSchema"]["properties"]["ids"];
        assert_eq!(ids["type"], "array");
        assert_eq!(ids["items"]["type"], "string");
        assert_eq!(
            batch["inputSchema"]["properties"]["include_metadata"]["type"],
            "boolean"
        );
        let search = schema("memory_search");
        assert_eq!(
            search["inputSchema"]["properties"]["limit"]["type"],
            "integer"
        );
        assert_eq!(
            search["inputSchema"]["required"],
            serde_json::json!(["query"])
        );
        assert_eq!(
            schema("wiki_search")["inputSchema"]["properties"]["min_trust"]["type"],
            "number"
        );
        // A string parameter carries no `items`.
        assert!(search["inputSchema"]["properties"]["query"]
            .get("items")
            .is_none());
    }

    #[test]
    fn every_tool_schema_carries_annotations() {
        for t in tools() {
            let s = build_tool_schema(t);
            assert!(s["annotations"]["readOnlyHint"].is_boolean(), "{}", t.name);
        }
    }

    #[test]
    fn user_code_profile_tool_registered() {
        let tool = tools()
            .find(|t| t.name == "user_code_profile")
            .expect("user_code_profile must be registered in TOOLS");
        assert!(tool.params.is_empty(), "user_code_profile takes no params");
        // Internal-only: must NOT be on the external whitelist.
        assert!(!EXTERNAL_TOOLS_WHITELIST.contains(&"user_code_profile"));
    }

    /// The split must not have duplicated or dropped an entry: a tool name is
    /// the dispatch key, so two rows with the same name would advertise one
    /// schema and dispatch the other.
    #[test]
    fn tool_names_are_unique_across_groups() {
        let mut seen = std::collections::HashSet::new();
        for t in tools() {
            assert!(
                seen.insert(t.name),
                "duplicate tool registration: {}",
                t.name
            );
        }
        assert_eq!(
            seen.len(),
            TOOL_GROUPS.iter().map(|g| g.len()).sum::<usize>(),
            "group lengths disagree with the de-duplicated name count"
        );
    }
}

// Shared master-switch tool groups, used by discovery and dispatch.
pub const OS_NATIVE_TOOLS: &[&str] = &[
    "os_notify",
    "os_watch_status",
    "os_open",
    "os_frontmost",
    "os_spotlight_search",
    "os_calendar_today",
];
pub const RECORDING_TOOLS: &[&str] = &[
    "browser_record_start",
    "browser_record_stop",
    "desktop_record_start",
    "desktop_record_stop",
    "skill_from_recording",
];
pub const SYSTEM_OPERATOR_TOOLS: &[&str] = &[
    "os_device_status",
    "os_system_status",
    "os_check_update",
    "os_backup_list",
    "os_network_info",
    "os_wifi_status",
    "os_wifi_scan",
    "os_wifi_connect",
    "os_apply_update",
    "os_boot_assessment",
    "os_update_rollback",
    "os_backup_create",
    "os_power",
    "os_factory_reset",
    "os_doctor_repair",
    "os_display_get",
    "os_display_set",
    // Y10-1: agent→audio bridge (wpctl volume/mute/output) — same
    // deny-by-default tier as os_display_get/set.
    "os_audio_get",
    "os_audio_set",
];
pub const CODRIVE_TOOLS: &[&str] = &["codrive_run", "codrive_status"];
pub const DB_SOURCE_TOOLS: &[&str] = &["db_sources", "db_tables", "db_select", "db_query"];
pub const COMPUTER_USE_TOOLS: &[&str] = &[
    "computer_screenshot",
    "computer_click",
    "computer_type",
    "computer_login",
    "computer_key",
    "computer_scroll",
    "computer_session_start",
    "computer_session_stop",
    "computer_navigate",
];
pub const COMPUTER_WORKSPACE_TOOLS: &[&str] = &[
    "computer_workspace_list",
    "computer_workspace_read",
    "computer_workspace_write",
];
pub const FORK_TOOLS: &[&str] = &[
    "fork_run",
    "inspect_branches",
    "diff_branches",
    "merge_or_select",
    "terminate_branch",
    "fork_cost",
];

#[cfg(test)]
mod google_schema_tests {
    use super::*;
    #[test]
    fn new_google_tools_declare_native_json_types() {
        let schema = |name: &str| build_tool_schema(tools().find(|tool| tool.name == name).unwrap());
        assert_eq!(schema("sheets_update")["inputSchema"]["properties"]["values"]["items"]["type"], "array");
        assert_eq!(schema("sheets_create")["inputSchema"]["properties"]["sheet_names"]["items"]["type"], "string");
        assert_eq!(schema("calendar_update_event")["inputSchema"]["properties"]["notify_attendees"]["type"], "boolean");
        assert_eq!(schema("docs_replace_text")["inputSchema"]["properties"]["match_case"]["type"], "boolean");
    }
}
