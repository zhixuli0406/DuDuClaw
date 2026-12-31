//! Host-owned dispatch and authorization plan for Community accounting.

use std::path::Path;

use duduclaw_odoo::{
    OdooConnector,
    access_policy::ToolClass,
    models::{accounting::*, accounting_ops as ops, accounting_reports},
};
use serde_json::{Value, json};

type Operation = (ToolClass, Option<&'static str>, Option<&'static str>);

pub(super) fn operation(tool: &str, args: Option<&Value>) -> Option<Operation> {
    use ToolClass::{Execute, Read};
    let (class, model, method) = match tool {
        "odoo_account_move_get" => (Read, MOVE, "read"),
        "odoo_account_move_draft_create" | "odoo_account_journal_entry_create" => {
            (Execute, MOVE, "create")
        }
        "odoo_account_move_draft_update" => (Execute, MOVE, "write"),
        "odoo_account_payment_create_draft" => (Execute, PAYMENT, "create"),
        "odoo_account_payment_register" => (Execute, REGISTER, "action_create_payments"),
        "odoo_account_bank_statements" => (Read, BANK, "search_read"),
        "odoo_account_report" => (Read, LINE, "search_read"),
        "odoo_account_master_read" => (
            Read,
            args.map_or(Some("account.account"), |v| {
                ops::master_model(v["resource"].as_str().unwrap_or(""))
            })?,
            "search_read",
        ),
        "odoo_account_move_state" => {
            let model = match args.map(|v| v["model"].as_str()) {
                None | Some(Some(MOVE)) => MOVE,
                Some(Some(PAYMENT)) => PAYMENT,
                _ => return None,
            };
            let action = args.map_or(Some("post"), |v| v["action"].as_str())?;
            (Execute, model, ops::state_method(model, action)?)
        }
        "odoo_account_reconcile" => {
            let (model, method) =
                args.map_or(Some((LINE, "reconcile")), ops::reconcile_operation)?;
            (Execute, model, method)
        }
        _ => return None,
    };
    Some((class, Some(model), Some(method)))
}

pub(super) fn listing_inputs(tool: &str) -> Vec<Value> {
    match tool {
        "odoo_account_master_read" => [
            "accounts",
            "taxes",
            "analytic_accounts",
            "currency_rates",
            "journals",
        ]
        .map(|resource| json!({"resource":resource}))
        .to_vec(),
        "odoo_account_move_state" => [MOVE, PAYMENT]
            .into_iter()
            .flat_map(|model| {
                ["post", "unpost", "cancel", "confirm"]
                    .into_iter()
                    .filter(move |action| ops::state_method(model, action).is_some())
                    .map(move |action| json!({"model":model,"action":action}))
            })
            .collect(),
        "odoo_account_reconcile" => vec![
            json!({"mode":"assign_outstanding"}),
            json!({"mode":"reconcile_lines"}),
            json!({"mode":"unreconcile"}),
            json!({"mode":"unreconcile","partial_reconcile_id":1}),
        ],
        "odoo_account_report" => vec![
            json!({"report_type":"trial_balance"}),
            json!({"report_type":"aged_receivable"}),
        ],
        _ => vec![],
    }
}

pub(super) fn validate(tool: &str, args: &Value) -> Result<(), String> {
    match tool {
        "odoo_account_move_state" if operation(tool, Some(args)).is_none() => {
            return Err(
                "Invalid accounting state action. Confirm is only available for account.payment"
                    .into(),
            );
        }
        "odoo_account_move_draft_create" => {
            ops::draft_values(args, true)?;
        }
        "odoo_account_move_draft_update" => {
            ops::draft_values(args, false)?;
        }
        "odoo_account_journal_entry_create" => {
            ops::journal_values(args)?;
        }
        "odoo_account_payment_register" => {
            ops::register_values(args)?;
        }
        _ => {}
    }
    if risk(tool, args).is_some() {
        ops::review_ids(tool, args)?;
    }
    Ok(())
}

pub(super) fn risk(
    tool: &str,
    args: &Value,
) -> Option<duduclaw_odoo::module_policy::HighRiskActionKind> {
    let (_, model, method) = operation(tool, Some(args))?;
    duduclaw_odoo::module_policy::HighRiskActionKind::classify(model?, method?)
}

pub(super) fn dependencies(tool: &str, args: &Value) -> Vec<(&'static str, &'static str)> {
    let mut deps = match tool {
        "odoo_account_move_get" => vec![(LINE, "search_read")],
        "odoo_account_move_draft_create" => {
            let mut deps = vec![(LINE, "create")];
            if args.get("reversed_entry_id").is_some() || args.get("idempotency_key").is_some() {
                if args.get("reversed_entry_id").is_some() {
                    deps.push((MOVE, "read"));
                }
                if args.get("idempotency_key").is_some() {
                    deps.push((MOVE, "search_read"));
                }
            }
            deps
        }
        "odoo_account_move_draft_update" => {
            let mut deps = vec![(MOVE, "read"), (LINE, "write")];
            for command in args["invoice_line_ids"].as_array().into_iter().flatten() {
                match command[0].as_u64() {
                    Some(0) => deps.push((LINE, "create")),
                    Some(2) => deps.push((LINE, "unlink")),
                    _ => {}
                }
            }
            deps
        }
        "odoo_account_journal_entry_create" => vec![(LINE, "create"), ("account.journal", "read")],
        "odoo_account_payment_create_draft" => vec![(PAYMENT, "read")],
        "odoo_account_payment_register" => {
            let mut deps = vec![
                (MOVE, "read"),
                (LINE, "read"),
                ("account.journal", "read"),
                (PAYMENT, "read"),
                (PAYMENT, "search_read"),
                (REGISTER, "create"),
                (PAYMENT, "create"),
                (PAYMENT, "write"),
                (MOVE, "create"),
                (LINE, "create"),
                (LINE, "write"),
                ("account.partial.reconcile", "create"),
            ];
            if args["payment_difference_handling"] == "reconcile" {
                deps.push(("account.account", "read"));
            }
            deps
        }
        "odoo_account_move_state" => {
            let mut deps = vec![(MOVE, "read"), (LINE, "read"), (LINE, "write")];
            if args["model"] == PAYMENT {
                deps.extend([(PAYMENT, "read"), (MOVE, "write")]);
                if args["action"] == "post" || args["action"] == "confirm" {
                    deps.extend([(MOVE, "create"), (LINE, "create")]);
                }
            }
            deps
        }
        "odoo_account_reconcile" => {
            let mut deps = vec![(LINE, "read"), (LINE, "write"), (MOVE, "write")];
            if args["mode"] == "unreconcile" {
                deps.push(("account.partial.reconcile", "read"));
                // Reconciliation removal is a dedicated workflow write.
                deps.push(("account.partial.reconcile", "write"));
            } else {
                deps.extend([
                    ("account.account", "read"),
                    ("account.partial.reconcile", "create"),
                ]);
            }
            if reconcile_is_move(args) {
                deps.push((MOVE, "read"));
            }
            deps
        }
        "odoo_account_report"
            if matches!(
                args["report_type"].as_str(),
                Some("aged_receivable" | "aged_payable")
            ) =>
        {
            vec![
                ("account.account", "read"),
                ("account.partial.reconcile", "search_read"),
            ]
        }
        "odoo_account_report" => vec![("account.account", "read")],
        _ => vec![],
    };
    let invoice_lines = args["invoice_line_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cmd| cmd.get(2));
    let new_lines = args["lines"].as_array().into_iter().flatten();
    if invoice_lines
        .clone()
        .chain(new_lines.clone())
        .any(|line| line.get("analytic_distribution").is_some())
    {
        deps.push(("account.analytic.account", "read"));
    }
    if matches!(
        tool,
        "odoo_account_move_draft_create" | "odoo_account_move_draft_update"
    ) && invoice_lines
        .chain(new_lines)
        .any(|line| line.get("tax_ids").is_some())
    {
        deps.push(("account.tax", "read"));
    }
    deps.sort_unstable();
    deps.dedup();
    deps
}

fn reconcile_is_move(args: &Value) -> bool {
    ops::reconcile_operation(args).is_some_and(|(model, _)| model == MOVE)
}

pub(super) fn engine_verb(method: &str) -> &'static str {
    use duduclaw_odoo::access_policy::{Verb, method_verb};
    match method_verb(method) {
        Verb::Read => "search",
        Verb::Create => "create",
        Verb::Write => "write",
        Verb::Unlink => "unlink",
        _ => "execute",
    }
}

pub(super) async fn handle(
    tool: &str,
    args: &Value,
    conn: &OdooConnector,
    home: &Path,
    digest: Option<&str>,
    recheck: impl Fn() -> Result<(), String> + Send + Sync,
    attachment_metadata_allowed: bool,
    allow_aggregation: impl Fn(&str) -> bool + Send + Sync,
) -> Result<Value, String> {
    match tool {
        "odoo_account_move_get" => ops::move_get(conn, args, attachment_metadata_allowed).await,
        "odoo_account_move_draft_create" => ops::draft_create(conn, args).await,
        "odoo_account_move_draft_update" => ops::draft_update(conn, args).await,
        "odoo_account_journal_entry_create" => ops::journal_create(conn, args).await,
        "odoo_account_payment_create_draft" => ops::payment_create_draft(conn, args).await,
        "odoo_account_bank_statements" => ops::bank_statements(conn, args).await,
        "odoo_account_master_read" => ops::master_read(conn, args).await,
        "odoo_account_report" => {
            accounting_reports::report_with_aggregation(conn, args, allow_aggregation).await
        }
        "odoo_account_payment_register" | "odoo_account_move_state" | "odoo_account_reconcile" => {
            let digest = digest.ok_or("Missing host accounting review")?;
            ops::execute_reviewed_checked(conn, tool, args, digest, || {
                recheck()?;
                if tool == "odoo_account_payment_register" {
                    reserve_payment(home, conn, args)?;
                }
                Ok(())
            })
            .await
        }
        _ => Err("Unsupported accounting tool".into()),
    }
}

fn reserve_payment(home: &Path, conn: &OdooConnector, args: &Value) -> Result<(), String> {
    use duduclaw_core::private_sqlite::{Access, open};
    use duduclaw_gateway::approval::action_grant::args_digest;
    let values = ops::register_values(args)?;
    let moves = ops::review_ids("odoo_account_payment_register", args)?;
    let destination = conn.accounting_destination();
    let key = args_digest(&destination, "payment-key", &args["idempotency_key"]);
    let amount = units(&values["amount"])?.to_string();
    let recent_keys = moves.into_iter().map(|id| {
        args_digest(
            &destination,
            "payment-recent",
            &json!([id, values["journal_id"], amount]),
        )
    });
    let error = |_| "Payment idempotency ledger unavailable".to_owned();
    let mut db = open(home, "odoo-payment-claims.db", Access::Create)
        .map_err(|_| "Payment idempotency ledger unavailable")?
        .ok_or("Payment idempotency ledger unavailable")?;
    db.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(error)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS payment_claim (
        key TEXT PRIMARY KEY, expires_at INTEGER) STRICT",
    )
    .map_err(error)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(error)?;
    let now = chrono::Utc::now().timestamp();
    tx.execute("DELETE FROM payment_claim WHERE expires_at <= ?1", [now])
        .map_err(error)?;
    if tx
        .execute(
            "INSERT OR IGNORE INTO payment_claim VALUES (?1, NULL)",
            [&key],
        )
        .map_err(error)?
        != 1
    {
        return Err("Payment idempotency key was already claimed".into());
    }
    for recent_key in recent_keys {
        if tx
            .execute(
                "INSERT OR IGNORE INTO payment_claim VALUES (?1, ?2)",
                rusqlite::params![recent_key, now + 600],
            )
            .map_err(error)?
            != 1
        {
            return Err("A matching payment attempt is already registered".into());
        }
    }
    tx.commit().map_err(error)
}
