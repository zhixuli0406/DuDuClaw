//! Odoo ERP bridge (CRM / Sales / Inventory / Accounting).
//!
//! Part of the split `tools_def` registration face (O7). Every `description`
//! here is bounded by the O7 budget (<=200 bytes for a tool, <=200 bytes for a
//! parameter) and enforced by `mcp::tools_list_budget_tests` — long prose
//! belongs in `docs/guides/mcp-tools.md`, not on the wire.

use super::{ParamDef, ToolDef};

pub(super) const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "odoo_account_move_get",
        description: "Read an accounting move, journal items and attachment metadata",
        params: &[
            ParamDef { name: "move_id", description: "Move id", required: true },
        ],
    },
    ToolDef {
        name: "odoo_account_move_draft_create",
        description: "Create a draft invoice, bill or refund",
        params: &[
            ParamDef { name: "move_type", description: "out_invoice, in_invoice, out_refund or in_refund", required: true },
            ParamDef { name: "partner_id", description: "Partner id", required: true },
            ParamDef { name: "lines", description: "Array of invoice or journal line objects", required: true },
            ParamDef { name: "reversed_entry_id", description: "Reversed entry id", required: false },
            ParamDef { name: "idempotency_key", description: "Stable unique operation key containing letters, digits, hyphens or underscores", required: false },
            ParamDef { name: "invoice_date", description: "Invoice date", required: false },
            ParamDef { name: "invoice_date_due", description: "Invoice date due", required: false },
            ParamDef { name: "ref", description: "Ref", required: false },
            ParamDef { name: "narration", description: "Narration", required: false },
            ParamDef { name: "currency_id", description: "Currency id", required: false },
            ParamDef { name: "journal_id", description: "Journal id", required: false },
            ParamDef { name: "invoice_payment_term_id", description: "Invoice payment term id", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_move_draft_update",
        description: "Update a draft invoice, bill or refund",
        params: &[
            ParamDef { name: "move_id", description: "Move id", required: true },
            ParamDef { name: "invoice_date", description: "Invoice date", required: false },
            ParamDef { name: "invoice_date_due", description: "Invoice date due", required: false },
            ParamDef { name: "ref", description: "Ref", required: false },
            ParamDef { name: "narration", description: "Narration", required: false },
            ParamDef { name: "currency_id", description: "Currency id", required: false },
            ParamDef { name: "journal_id", description: "Journal id", required: false },
            ParamDef { name: "invoice_payment_term_id", description: "Invoice payment term id", required: false },
            ParamDef { name: "invoice_line_ids", description: "Controlled ORM commands: [0,0,values], [1,id,values], or [2,id,0]", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_payment_register",
        description: "Register payment on posted moves with reviewed approval",
        params: &[
            ParamDef { name: "move_ids", description: "Move ids", required: true },
            ParamDef { name: "journal_id", description: "Journal id", required: true },
            ParamDef { name: "amount", description: "Amount", required: true },
            ParamDef { name: "idempotency_key", description: "Stable unique operation key containing letters, digits, hyphens or underscores", required: true },
            ParamDef { name: "date", description: "Date", required: false },
            ParamDef { name: "payment_difference_handling", description: "open (default) or reconcile (requires a write-off account and label)", required: false },
            ParamDef { name: "writeoff_account_id", description: "Writeoff account id", required: false },
            ParamDef { name: "writeoff_label", description: "Writeoff label", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_payment_create_draft",
        description: "Create a draft prepayment",
        params: &[
            ParamDef { name: "payment_type", description: "inbound or outbound", required: true },
            ParamDef { name: "partner_type", description: "customer or supplier", required: true },
            ParamDef { name: "partner_id", description: "Partner id", required: true },
            ParamDef { name: "journal_id", description: "Journal id", required: true },
            ParamDef { name: "amount", description: "Amount", required: true },
            ParamDef { name: "date", description: "Date", required: true },
            ParamDef { name: "currency_id", description: "Currency id", required: false },
            ParamDef { name: "memo", description: "Memo", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_bank_statements",
        description: "Read Community bank statement lines",
        params: &[
            ParamDef { name: "journal_id", description: "Journal id", required: false },
            ParamDef { name: "date_from", description: "Date from", required: false },
            ParamDef { name: "date_to", description: "Date to", required: false },
            ParamDef { name: "is_reconciled", description: "Is reconciled", required: false },
            ParamDef { name: "limit", description: "Limit", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_reconcile",
        description: "Assign, reconcile or remove reconciliation with reviewed approval",
        params: &[
            ParamDef { name: "mode", description: "assign_outstanding, reconcile_lines or unreconcile", required: true },
            ParamDef { name: "move_id", description: "Move id", required: false },
            ParamDef { name: "outstanding_line_id", description: "Outstanding line id", required: false },
            ParamDef { name: "move_line_ids", description: "Move line ids", required: false },
            ParamDef { name: "partial_reconcile_id", description: "Partial reconcile id", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_journal_entry_create",
        description: "Create a balanced draft journal entry",
        params: &[
            ParamDef { name: "journal_id", description: "Journal id", required: true },
            ParamDef { name: "date", description: "Date", required: true },
            ParamDef { name: "lines", description: "Array of invoice or journal line objects", required: true },
            ParamDef { name: "ref", description: "Ref", required: false },
            ParamDef { name: "narration", description: "Narration", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_move_state",
        description: "Post, reset or cancel accounting records, or confirm payments, with reviewed approval",
        params: &[
            ParamDef { name: "model", description: "account.move or account.payment", required: true },
            ParamDef { name: "ids", description: "Ids", required: true },
            ParamDef { name: "action", description: "post, unpost, cancel, or confirm (account.payment only)", required: true },
        ],
    },
    ToolDef {
        name: "odoo_account_master_read",
        description: "Read accounts, taxes, analytic accounts, currency rates or journals",
        params: &[
            ParamDef { name: "resource", description: "accounts, taxes, analytic_accounts, currency_rates or journals", required: true },
            ParamDef { name: "query", description: "Query", required: false },
            ParamDef { name: "active", description: "Active", required: false },
            ParamDef { name: "currency_id", description: "Currency id", required: false },
            ParamDef { name: "date_from", description: "Date from", required: false },
            ParamDef { name: "date_to", description: "Date to", required: false },
            ParamDef { name: "limit", description: "Limit", required: false },
        ],
    },
    ToolDef {
        name: "odoo_account_report",
        description: "Calculate a Community financial report in company currency",
        params: &[
            ParamDef { name: "report_type", description: "aged_receivable, aged_payable, trial_balance, profit_and_loss or balance_sheet", required: true },
            ParamDef { name: "company_id", description: "Positive reporting company ID; required without a single configured company", required: false },
            ParamDef { name: "date_from", description: "Date from", required: false },
            ParamDef { name: "date_to", description: "Date to", required: false },
        ],
    },
    ToolDef {
        name: "odoo_connect",
        description: "Connect to Odoo ERP and authenticate. Must be called before using other odoo_* tools.",
        params: &[],
    },
    ToolDef {
        name: "odoo_status",
        description: "Show Odoo connection status, version, edition (CE/EE), and installed modules",
        params: &[],
    },
    ToolDef {
        name: "odoo_crm_leads",
        description: "Search CRM leads/opportunities in Odoo",
        params: &[
            ParamDef {
                name: "stage",
                description: "Filter by stage name (optional)",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Positive integer or numeric string (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_crm_create_lead",
        description: "Create a new CRM lead in Odoo",
        params: &[
            ParamDef {
                name: "name",
                description: "Lead name / subject",
                required: true,
            },
            ParamDef {
                name: "contact_name",
                description: "Contact person name",
                required: false,
            },
            ParamDef {
                name: "email",
                description: "Contact email",
                required: false,
            },
            ParamDef {
                name: "phone",
                description: "Contact phone",
                required: false,
            },
            ParamDef {
                name: "expected_revenue",
                description: "Positive number or numeric string; decimals allowed",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_crm_update_stage",
        description: "Move a CRM lead to a different stage",
        params: &[
            ParamDef {
                name: "lead_id",
                description: "Lead ID: positive integer or numeric string",
                required: true,
            },
            ParamDef {
                name: "stage_name",
                description: "Target stage name",
                required: true,
            },
        ],
    },
    ToolDef {
        name: "odoo_sale_orders",
        description: "Search sale orders in Odoo",
        params: &[
            ParamDef {
                name: "status",
                description: "Filter by status (draft/sale/done)",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Positive integer or numeric string (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_sale_create_quotation",
        description: "Create a new quotation (draft sale order) in Odoo",
        params: &[
            ParamDef {
                name: "partner_id",
                description: "Customer partner ID: positive integer or numeric string",
                required: true,
            },
            ParamDef {
                name: "product_id",
                description: "Product ID: positive integer or numeric string",
                required: true,
            },
            ParamDef {
                name: "quantity",
                description: "Positive number or numeric string (default 1); decimals allowed",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_sale_confirm",
        description: "Confirm a quotation into a sale order",
        params: &[ParamDef {
            name: "order_id",
            description: "Sale order ID to confirm: positive integer or numeric string",
            required: true,
        }],
    },
    ToolDef {
        name: "odoo_inventory_products",
        description: "Search all product types with stock levels; optionally restrict to storable products",
        params: &[
            ParamDef {
                name: "storable_only",
                description: "Boolean (default false). Only storable products when true; uses the server's available stockable field",
                required: false,
            },
            ParamDef {
                name: "query",
                description: "Product name search",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Positive integer or numeric string (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_inventory_check",
        description: "Return product name, on-hand/forecast totals, and up to 10 stock location details",
        params: &[ParamDef {
            name: "product_id",
            description: "Product ID: positive integer or numeric string",
            required: true,
        }],
    },
    ToolDef {
        name: "odoo_invoice_list",
        description: "List invoices from Odoo (draft/posted/paid)",
        params: &[
            ParamDef { name: "move_types", description: "Optional array of invoice, bill, refund or entry types", required: false },
            ParamDef {
                name: "status",
                description: "Filter: draft/posted/paid",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Positive integer or numeric string (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_payment_status",
        description: "Check payment status for an invoice",
        params: &[ParamDef {
            name: "invoice_id",
            description: "Invoice ID: positive integer or numeric string",
            required: true,
        }],
    },
    ToolDef {
        name: "odoo_search",
        description: "Generic Odoo model search (advanced). Blocked models: ir.config_parameter, res.users, ir.cron, etc.",
        params: &[
            ParamDef {
                name: "model",
                description: "Odoo model name (e.g. res.partner)",
                required: true,
            },
            ParamDef {
                name: "domain",
                description: "Search domain as JSON array",
                required: false,
            },
            ParamDef {
                name: "fields",
                description: "Comma-separated field names",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Positive integer or numeric string (default 20, max 100)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_execute",
        description: "Call a method on an Odoo model (advanced). Example: action_confirm on sale.order.",
        params: &[
            ParamDef {
                name: "model",
                description: "Odoo model name",
                required: true,
            },
            ParamDef {
                name: "method",
                description: "Method name to call",
                required: true,
            },
            ParamDef {
                name: "ids",
                description: "Record IDs as JSON array",
                required: true,
            },
        ],
    },
    ToolDef {
        name: "odoo_report",
        description: "Generate a PDF report from Odoo (e.g. invoice, quotation)",
        params: &[
            ParamDef {
                name: "report_name",
                description: "Report template name (e.g. account.report_invoice)",
                required: true,
            },
            ParamDef {
                name: "record_id",
                description: "Record ID: positive integer or numeric string",
                required: true,
            },
        ],
    },
    ToolDef {
        name: "odoo_partner_search",
        description: "Search customers/contacts in Odoo (res.partner). Read-only, returns only non-sensitive fields (name, email, phone, city, company flag, ref). Use it to find a partner_id before creating a quotation.",
        params: &[
            ParamDef {
                name: "query",
                description: "Name / email / customer ref to match (fuzzy)",
                required: false,
            },
            ParamDef {
                name: "limit",
                description: "Positive integer or numeric string (default 10, max 40)",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_schema_overview",
        description: "Browse the scanned Odoo structure within agent permissions. Optional model returns fields; query searches names and labels. x_* fields are marked custom. No business rows.",
        params: &[
            ParamDef {
                name: "model",
                description: "Optional exact model name to inspect its scanned fields",
                required: false,
            },
            ParamDef {
                name: "query",
                description: "Optional case-insensitive substring in model/field names and labels",
                required: false,
            },
        ],
    },
    ToolDef {
        name: "odoo_schema_fields",
        description: "Inspect one Odoo model's field structure (fields_get). Returns field metadata only (name, type, label, required, relation) — no records. Use it to learn a custom model's columns before querying.",
        params: &[ParamDef {
            name: "model",
            description: "Odoo model name (e.g. x_custom_model, res.partner)",
            required: true,
        }],
    },
    // RM-120: listed only when the employee's Odoo settings explicitly grant
    // `create` / `write` on at least one model (`mcp::tools_list`).
    ToolDef {
        name: "odoo_create",
        description: "Create one record in an Odoo model granted in the employee's Odoo settings. Keys must be writable fields of the scanned schema. Returns the new ID.",
        params: &[
            ParamDef {
                name: "model",
                description: "Odoo model name (e.g. crm.lead)",
                required: true,
            },
            ParamDef {
                name: "values",
                description: "Field values object, max 64 KiB. x2many fields take command lists [0,0,{..}] / [1,id,{..}] / [4,id] only (no 2/3/5/6, false or plain id lists); active cannot be set false",
                required: true,
            },
        ],
    },
    ToolDef {
        name: "odoo_write",
        description: "Update records in an Odoo model granted in the employee's Odoo settings. Keys must be writable fields of the scanned schema. Cannot delete records.",
        params: &[
            ParamDef {
                name: "model",
                description: "Odoo model name (e.g. crm.lead)",
                required: true,
            },
            ParamDef {
                name: "ids",
                description: "Record IDs: 1 to 100 positive integers",
                required: true,
            },
            ParamDef {
                name: "values",
                description: "Field values object, max 64 KiB. x2many fields take command lists [0,0,{..}] / [1,id,{..}] / [4,id] only (no 2/3/5/6, false or plain id lists); active cannot be set false",
                required: true,
            },
        ],
    },
    ToolDef {
        name: "odoo_activity_create",
        description: "Schedule an activity on a readable Odoo record. Engine mode assigns the connected account; only follow mode accepts user_id.",
        params: &[
            ParamDef { name: "model", description: "Odoo model name (e.g. crm.lead)", required: true },
            ParamDef { name: "res_id", description: "Positive target record ID", required: true },
            ParamDef { name: "summary", description: "Plain-text summary, at most 10,000 characters", required: true },
            ParamDef { name: "note", description: "Plain-text note, at most 10,000 characters; no mentions", required: false },
            ParamDef { name: "date_deadline", description: "Deadline in YYYY-MM-DD format", required: false },
            ParamDef { name: "activity_type_xmlid", description: "Activity type XML ID (default mail.mail_activity_data_todo)", required: false },
            ParamDef { name: "user_id", description: "Positive Odoo assignee ID; only accepted in follow mode", required: false },
        ],
    },
    ToolDef {
        name: "odoo_note_post",
        description: "Post an internal note on a readable Odoo record. Plain text is HTML-escaped; no mentions or explicit recipients. Engine mode requires note:model permission.",
        params: &[
            ParamDef { name: "model", description: "Odoo model name (e.g. crm.lead)", required: true },
            ParamDef { name: "res_id", description: "Positive target record ID", required: true },
            ParamDef { name: "body", description: "Plain-text body, at most 10,000 characters; no mentions", required: true },
        ],
    },
    ToolDef {
        name: "odoo_message_send",
        description: "Notify followers of a readable Odoo record with a plain-text message. Always requires single-use human approval bound to the exact content.",
        params: &[
            ParamDef { name: "model", description: "Odoo model name (e.g. crm.lead)", required: true },
            ParamDef { name: "res_id", description: "Positive target record ID", required: true },
            ParamDef { name: "body", description: "Plain-text body, at most 10,000 characters; no mentions", required: true },
        ],
    },
    ToolDef {
        name: "odoo_attachment_add",
        description: "Add a private attachment to a readable Odoo record. The file must be in the calling employee's own attachments folder; pass its relative path, not inline/base64 content.",
        params: &[
            ParamDef { name: "model", description: "Odoo model name (e.g. crm.lead)", required: true },
            ParamDef { name: "res_id", description: "Positive target record ID", required: true },
            ParamDef { name: "file", description: "Relative path within agents/<verified calling employee>/attachments/", required: true },
            ParamDef { name: "name", description: "Optional plain-text display name, at most 255 characters, without path separators or control characters; defaults to the file name", required: false },
        ],
    },
];
