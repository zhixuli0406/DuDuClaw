//! Community ORM operations. The MCP host supplies authorization and approval.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::accounting::*;
use crate::OdooConnector;

pub const MOVE_FIELDS: &[&str] = &[
    "id",
    "display_name",
    "write_date",
    "state",
    "move_type",
    "amount_total",
    "amount_total_signed",
    "amount_residual",
    "payment_state",
    "partner_id",
    "currency_id",
    "company_currency_id",
    "company_id",
    "journal_id",
    "date",
    "invoice_date",
    "line_ids",
];
pub const LINE_FIELDS: &[&str] = &[
    "id",
    "write_date",
    "account_id",
    "name",
    "debit",
    "credit",
    "balance",
    "amount_residual",
    "amount_residual_currency",
    "parent_state",
    "reconciled",
    "matched_debit_ids",
    "matched_credit_ids",
    "company_id",
    "company_currency_id",
    "currency_id",
    "partner_id",
    "move_id",
    "quantity",
    "price_unit",
    "discount",
    "tax_ids",
    "analytic_distribution",
    "amount_currency",
    "date_maturity",
];
pub const PAYMENT_FIELDS: &[&str] = &[
    "id",
    "display_name",
    "write_date",
    "state",
    "amount",
    "partner_id",
    "currency_id",
    "date",
    "company_id",
    "company_currency_id",
    "journal_id",
    "move_id",
    "is_reconciled",
    "is_matched",
];

pub fn master_model(resource: &str) -> Option<&'static str> {
    Some(match resource {
        "accounts" => "account.account",
        "taxes" => "account.tax",
        "analytic_accounts" => "account.analytic.account",
        "currency_rates" => "res.currency.rate",
        "journals" => "account.journal",
        _ => return None,
    })
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name]
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 512)
        .ok_or_else(|| format!("Expected nonempty {name}"))
}

fn nonempty_rows(value: &Value, min: usize) -> Result<&[Value]> {
    value
        .as_array()
        .filter(|rows| (min..=200).contains(&rows.len()) && rows.iter().all(Value::is_object))
        .map(Vec::as_slice)
        .ok_or_else(|| format!("Expected {min} to 200 accounting lines"))
}

fn copy_fields(input: &Value, output: &mut Value, allowed: &[&str]) -> Result<()> {
    for &key in allowed {
        let Some(value) = input.get(key) else {
            continue;
        };
        match key {
            "date" | "invoice_date" | "invoice_date_due" => {
                date(value)?;
            }
            key if key.ends_with("_id") => {
                id(value)?;
            }
            _ if !value.as_str().is_some_and(|v| v.len() <= 4096) => {
                return Err(format!("Expected text for {key}"));
            }
            _ => {}
        }
        output[key] = value.clone();
    }
    Ok(())
}

const DRAFT_FIELDS: &[&str] = &[
    "invoice_date",
    "invoice_date_due",
    "ref",
    "narration",
    "currency_id",
    "journal_id",
    "invoice_payment_term_id",
];

fn analytic(value: &Value) -> Result<&Map<String, Value>> {
    let entries = value
        .as_object()
        .filter(|entries| !entries.is_empty() && entries.len() <= 100)
        .ok_or("Expected analytic_distribution object with at most 100 allocations")?;
    for (key, percentage) in entries {
        if !key
            .parse::<i64>()
            .is_ok_and(|id| id > 0 && id.to_string() == *key)
            || !(1..=100_000_000).contains(&units(percentage)?)
        {
            return Err("Invalid analytic distribution ID or percentage".into());
        }
    }
    Ok(entries)
}

async fn check_analytics(conn: &OdooConnector, commands: &Value) -> Result<()> {
    let mut ids = BTreeSet::new();
    for command in commands.as_array().into_iter().flatten() {
        if let Some(distribution) = command[2].get("analytic_distribution") {
            for key in analytic(distribution)?.keys() {
                ids.insert(key.parse::<i64>().map_err(|_| "Invalid analytic account")?);
            }
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    if ids.len() > 200 {
        return Err("At most 200 distinct analytic accounts are supported".into());
    }
    let accounts = read_rows(
        conn,
        "account.analytic.account",
        &ids.into_iter().collect::<Vec<_>>(),
        &["id", "root_plan_id", "plan_id"],
    )
    .await?;
    let plans = accounts
        .iter()
        .map(|row| {
            let plan = related_id(&row["root_plan_id"])
                .or_else(|| related_id(&row["plan_id"]))
                .ok_or("Cannot verify analytic plan")?;
            Ok((id(&row["id"])?.to_string(), plan))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    for command in commands.as_array().into_iter().flatten() {
        if let Some(distribution) = command[2].get("analytic_distribution") {
            let mut totals = BTreeMap::new();
            for (key, value) in analytic(distribution)? {
                *totals.entry(plans[key]).or_insert(0) += units(value)?;
            }
            if totals.values().any(|total| *total > 100_000_000) {
                return Err("Analytic allocations exceed 100 percent in one plan".into());
            }
        }
    }
    Ok(())
}

fn invoice_line(input: &Value, partial: bool) -> Result<Value> {
    let mut values = json!({});
    copy_fields(input, &mut values, &["name", "product_id", "account_id"])?;
    for field in ["quantity", "price_unit", "discount"] {
        if let Some(value) = input.get(field) {
            let n = value
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or("Invalid invoice line number")?;
            if (field == "quantity" && n <= 0.0)
                || (field == "discount" && !(0.0..=100.0).contains(&n))
            {
                return Err(format!("Invalid {field}"));
            }
            values[field] = value.clone();
        }
    }
    if !partial
        && (values.get("quantity").is_none()
            || values.get("price_unit").is_none()
            || (values.get("product_id").is_none() && values.get("account_id").is_none()))
    {
        return Err("Invoice lines require quantity, price_unit and a product or account".into());
    }
    if let Some(taxes) = input.get("tax_ids") {
        values["tax_ids"] = json!([[6, 0, ids(taxes, 0, 100)?]]);
    }
    if let Some(value) = input.get("analytic_distribution") {
        analytic(value)?;
        values["analytic_distribution"] = value.clone();
    }
    Ok(values)
}

pub fn draft_values(args: &Value, create: bool) -> Result<Value> {
    let mut values = json!({});
    copy_fields(args, &mut values, DRAFT_FIELDS)?;
    if create {
        let kind = text(args, "move_type")?;
        if !INVOICE_TYPES.contains(&kind) {
            return Err("Unsupported invoice or refund type".into());
        }
        values["move_type"] = json!(kind);
        values["state"] = json!("draft");
        values["partner_id"] = json!(id(&args["partner_id"])?);
        copy_fields(args, &mut values, &["reversed_entry_id"])?;
        values["invoice_line_ids"] = json!(
            nonempty_rows(&args["lines"], 1)?
                .iter()
                .map(|line| Ok(json!([0, 0, invoice_line(line, false)?])))
                .collect::<Result<Vec<_>>>()?
        );
    } else if let Some(commands) = args.get("invoice_line_ids") {
        let commands = commands
            .as_array()
            .filter(|v| (1..=200).contains(&v.len()))
            .ok_or("Expected 1 to 200 invoice line commands")?;
        values["invoice_line_ids"] = json!(
            commands
                .iter()
                .map(|command| {
                    let parts = command
                        .as_array()
                        .ok_or("Expected invoice line command array")?;
                    match parts.as_slice() {
                        [verb, target, fields]
                            if verb.as_u64() == Some(0) && target.as_u64() == Some(0) =>
                        {
                            Ok(json!([0, 0, invoice_line(fields, false)?]))
                        }
                        [verb, target, fields]
                            if verb.as_u64() == Some(1) && fields.is_object() =>
                        {
                            Ok(json!([1, id(target)?, invoice_line(fields, true)?]))
                        }
                        [verb, target, zero]
                            if verb.as_u64() == Some(2) && zero.as_u64() == Some(0) =>
                        {
                            Ok(json!([2, id(target)?, 0]))
                        }
                        _ => Err(
                            "Only controlled invoice line create, update and delete are supported"
                                .into(),
                        ),
                    }
                })
                .collect::<Result<Vec<_>>>()?
        );
    }
    if values.as_object().is_none_or(Map::is_empty) {
        return Err("No draft changes supplied".into());
    }
    Ok(values)
}

fn operation_key(args: &Value) -> Result<Option<&str>> {
    args.get("idempotency_key")
        .map(|_| {
            let key = text(args, "idempotency_key")?;
            if !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(
                    "Use an alphanumeric idempotency key with optional hyphens or underscores"
                        .into(),
                );
            }
            Ok(key)
        })
        .transpose()
}

pub async fn draft_create(conn: &OdooConnector, args: &Value) -> Result<Value> {
    let mut values = draft_values(args, true)?;
    if let Some(original) = related_id(&values["reversed_entry_id"]) {
        let rows = read_rows(conn, MOVE, &[original], &["id", "move_type", "partner_id"]).await?;
        let original_type = match values["move_type"].as_str() {
            Some("out_refund") => "out_invoice",
            Some("in_refund") => "in_invoice",
            _ => return Err("Only a refund can reference an original invoice".into()),
        };
        if rows[0]["move_type"] != original_type
            || related_id(&rows[0]["partner_id"]) != related_id(&values["partner_id"])
        {
            return Err("Original invoice type or partner does not match the refund".into());
        }
    }
    check_analytics(conn, &values["invoice_line_ids"]).await?;
    if let Some(key) = operation_key(args)? {
        let marker = format!("[duduclaw:{key}]");
        let reference = values["ref"].as_str().unwrap_or("");
        let pattern = marker.replace('_', r"\_").replace('%', r"\%");
        let previous = rows(
            conn.search_read(
                MOVE,
                vec![
                    json!(["ref", "ilike", pattern]),
                    json!(["partner_id", "=", values["partner_id"]]),
                    json!(["move_type", "=", values["move_type"]]),
                ],
                &["id", "ref"],
                20,
            )
            .await?,
        )?;
        if let Some(previous) = previous
            .iter()
            .find(|row| row["ref"].as_str().is_some_and(|r| r.ends_with(&marker)))
        {
            return Ok(json!({"move_id":previous["id"], "duplicate":true}));
        }
        values["ref"] = json!(format!("{reference} {marker}").trim());
    }
    Ok(json!({"move_id":conn.create(MOVE, values).await?, "state":"draft"}))
}

pub async fn draft_update(conn: &OdooConnector, args: &Value) -> Result<Value> {
    let move_id = id(&args["move_id"])?;
    let values = draft_values(args, false)?;
    let moves = read_rows(
        conn,
        MOVE,
        &[move_id],
        &["id", "state", "move_type", "invoice_line_ids"],
    )
    .await?;
    let record = &moves[0];
    if record["state"] != "draft"
        || !record["move_type"]
            .as_str()
            .is_some_and(|kind| INVOICE_TYPES.contains(&kind))
    {
        return Err("Only draft invoices, bills and refunds can be updated".into());
    }
    for command in values["invoice_line_ids"].as_array().into_iter().flatten() {
        if command[0] != 0
            && !record["invoice_line_ids"]
                .as_array()
                .is_some_and(|ids| ids.contains(&command[1]))
        {
            return Err("Invoice line does not belong to this draft".into());
        }
    }
    check_analytics(conn, &values["invoice_line_ids"]).await?;
    if !conn.write(MOVE, &[move_id], values).await? {
        return Err("Odoo declined the draft update".into());
    }
    Ok(json!({"move_id":move_id, "state":"draft"}))
}

pub fn journal_values(args: &Value) -> Result<Value> {
    let lines = nonempty_rows(&args["lines"], 2)?;
    balanced_lines(lines)?;
    let mut values = json!({"move_type":"entry", "state":"draft", "journal_id":id(&args["journal_id"])?,
        "date":date(&args["date"])?.to_string()});
    copy_fields(args, &mut values, &["ref", "narration"])?;
    values["line_ids"] = json!(lines.iter().map(|line| {
        let mut fields = json!({"account_id":id(&line["account_id"])?, "debit":line["debit"], "credit":line["credit"]});
        copy_fields(line, &mut fields, &["name", "partner_id", "currency_id"])?;
        if let Some(distribution) = line.get("analytic_distribution") {
            analytic(distribution)?;
            fields["analytic_distribution"] = distribution.clone();
        }
        Ok(json!([0, 0, fields]))
    }).collect::<Result<Vec<_>>>()?);
    Ok(values)
}

pub async fn journal_create(conn: &OdooConnector, args: &Value) -> Result<Value> {
    let values = journal_values(args)?;
    let journal = read_rows(
        conn,
        "account.journal",
        &[id(&values["journal_id"])?],
        &["id", "company_id"],
    )
    .await?;
    let company = related_id(&journal[0]["company_id"]).ok_or("Cannot verify journal company")?;
    let companies = read_rows(
        conn,
        "res.company",
        &[company],
        &[
            "id",
            "fiscalyear_lock_date",
            "hard_lock_date",
            "sale_lock_date",
            "purchase_lock_date",
        ],
    )
    .await
    .map_err(|_| "Cannot verify company lock dates")?;
    let mut found = false;
    for field in [
        "fiscalyear_lock_date",
        "hard_lock_date",
        "sale_lock_date",
        "purchase_lock_date",
    ] {
        if let Some(lock) = companies[0].get(field) {
            found = true;
            if lock != &Value::Bool(false) && date(&values["date"])? <= date(lock)? {
                return Err(format!(
                    "Accounting date is blocked by the company lock ({field})"
                ));
            }
        }
    }
    if !found {
        return Err("Cannot verify company lock dates".into());
    }
    check_analytics(conn, &values["line_ids"]).await?;
    Ok(json!({"move_id":conn.create(MOVE, values).await?, "state":"draft"}))
}

pub fn register_values(args: &Value) -> Result<Value> {
    ids(&args["move_ids"], 1, 50)?;
    let journal = id(&args["journal_id"])?;
    if units(&args["amount"])? <= 0 {
        return Err("Payment amount must be positive".into());
    }
    let key = operation_key(args)?.ok_or("Payment registration requires idempotency_key")?;
    let difference = args
        .get("payment_difference_handling")
        .map(|v| v.as_str().unwrap_or(""))
        .unwrap_or("open");
    let mut values = json!({"journal_id":journal, "amount":args["amount"], "group_payment":true,
        "communication":format!("duduclaw-payment:{key}"), "payment_difference_handling":difference});
    match difference {
        "open" => {}
        "reconcile" => {
            values["writeoff_account_id"] = json!(id(&args["writeoff_account_id"])?);
            values["writeoff_label"] = json!(text(args, "writeoff_label")?);
        }
        _ => return Err("Invalid payment_difference_handling".into()),
    }
    if let Some(value) = args.get("date") {
        values["payment_date"] = json!(date(value)?.to_string());
    }
    Ok(values)
}

pub async fn payment_create_draft(conn: &OdooConnector, args: &Value) -> Result<Value> {
    let mut values = json!({});
    copy_fields(
        args,
        &mut values,
        &["partner_id", "journal_id", "currency_id", "date"],
    )?;
    for field in ["partner_id", "journal_id", "date"] {
        if values.get(field).is_none() {
            return Err(format!("Missing {field}"));
        }
    }
    if !matches!(args["payment_type"].as_str(), Some("inbound" | "outbound"))
        || !matches!(args["partner_type"].as_str(), Some("customer" | "supplier"))
        || units(&args["amount"])? <= 0
    {
        return Err("Invalid draft payment direction, partner type or amount".into());
    }
    for field in ["payment_type", "partner_type", "amount"] {
        values[field] = args[field].clone();
    }
    if args.get("memo").is_some() {
        let fields = conn
            .compatible_fields(PAYMENT, &["memo".into(), "ref".into()])
            .await?;
        values[&fields[0]] = json!(text(args, "memo")?);
    }
    let id = conn.create(PAYMENT, values).await?;
    payment_result(conn, id).await
}

async fn payment_result(conn: &OdooConnector, id: i64) -> Result<Value> {
    let payments = read_rows(conn, PAYMENT, &[id], &["id", "state", "move_id"]).await?;
    Ok(
        json!({"payment_id":id, "move_id":related_id(&payments[0]["move_id"]), "state":payments[0]["state"]}),
    )
}

pub async fn move_get(conn: &OdooConnector, args: &Value, attachments: bool) -> Result<Value> {
    let move_id = id(&args["move_id"])?;
    let fields = [MOVE_FIELDS, &["amount_tax", "invoice_payments_widget"]].concat();
    let mut moves = read_rows(conn, MOVE, &[move_id], &fields).await?;
    let mut output = json!({"move":moves.remove(0),
        "lines":conn.search_read(LINE, vec![json!(["move_id", "=", move_id])], LINE_FIELDS, 501).await?});
    if output["lines"]
        .as_array()
        .is_none_or(|lines| lines.len() > 500)
    {
        return Err("Move detail exceeds 500 journal items".into());
    }
    output["attachments"] = json!([]);
    if attachments {
        let fields = ["id", "name", "mimetype", "file_size"];
        let result = conn
            .raw_execute_kw(
                "ir.attachment",
                "search_read",
                vec![json!([["res_model", "=", MOVE], ["res_id", "=", move_id]])],
                json!({"fields": fields, "limit": 100}),
            )
            .await;
        let mut attachments = match result {
            Ok(data) => rows(data)?,
            Err(error)
                if error == crate::rpc::RECORD_ACCESS_DENIED
                    || error == crate::rpc::json2::ACL_DENIED
                    || error.starts_with(
                        "Odoo HTTP access gate denied this request (HTTP 403 Forbidden).",
                    )
                    || error.starts_with(crate::rpc::PERSONAL_ACCESS_ERROR_PREFIX) =>
            {
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        for row in &mut attachments {
            if let Some(fields_map) = row.as_object_mut() {
                fields_map.retain(|name, _| fields.contains(&name.as_str()));
            }
        }
        output["attachments"] = json!(attachments);
    }
    Ok(output)
}

fn date_domain(args: &Value, field: &str, domain: &mut Vec<Value>) -> Result<()> {
    for (key, op) in [("date_from", ">="), ("date_to", "<=")] {
        if let Some(value) = args.get(key) {
            domain.push(json!([field, op, date(value)?.to_string()]));
        }
    }
    if let (Some(from), Some(to)) = (args.get("date_from"), args.get("date_to")) {
        if date(from)? > date(to)? {
            return Err("date_from follows date_to".into());
        }
    }
    Ok(())
}

pub(super) fn limit(args: &Value, default: usize, cap: usize) -> Result<usize> {
    args.get("limit").map_or(
        Ok(default),
        |v| Ok((id(v)? as u64).min(cap as u64) as usize),
    )
}

pub async fn bank_statements(conn: &OdooConnector, args: &Value) -> Result<Value> {
    let mut domain = Vec::new();
    date_domain(args, "date", &mut domain)?;
    if let Some(value) = args.get("journal_id") {
        domain.push(json!(["journal_id", "=", id(value)?]));
    }
    if let Some(value) = args.get("is_reconciled") {
        domain.push(json!([
            "is_reconciled",
            "=",
            value.as_bool().ok_or("Expected is_reconciled boolean")?
        ]));
    }
    conn.search_read(
        BANK,
        domain,
        &[
            "id",
            "date",
            "payment_ref",
            "partner_id",
            "amount",
            "currency_id",
            "is_reconciled",
            "move_id",
        ],
        limit(args, 20, 100)?,
    )
    .await
}

pub async fn master_read(conn: &OdooConnector, args: &Value) -> Result<Value> {
    let model = master_model(text(args, "resource")?).ok_or("Unknown accounting resource")?;
    let fields: &[&str] = match model {
        "account.account" => &[
            "id",
            "code",
            "name",
            "account_type",
            "company_ids",
            "company_id",
            "reconcile",
            "deprecated",
            "active",
            "currency_id",
        ],
        "account.tax" => &[
            "id",
            "name",
            "amount",
            "amount_type",
            "type_tax_use",
            "price_include",
            "price_include_override",
            "active",
        ],
        "account.analytic.account" => &[
            "id",
            "name",
            "code",
            "plan_id",
            "company_id",
            "active",
            "currency_id",
        ],
        "res.currency.rate" => &["id", "name", "rate", "company_id", "currency_id"],
        _ => &[
            "id",
            "name",
            "code",
            "type",
            "company_id",
            "currency_id",
            "active",
        ],
    };
    let selected = conn
        .compatible_fields(
            model,
            &fields.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
        )
        .await?;
    let has = |field: &str| selected.iter().any(|name| name == field);
    let mut domain = Vec::new();
    if args.get("query").is_some() {
        if model == "res.currency.rate" {
            return Err("Filter currency rates by currency_id and date".into());
        }
        domain.push(json!(["name", "ilike", text(args, "query")?]));
    }
    if let Some(value) = args.get("active") {
        let active = value.as_bool().ok_or("Expected active boolean")?;
        if has("active") {
            domain.push(json!(["active", "=", active]));
        } else if has("deprecated") {
            domain.push(json!(["deprecated", "=", !active]));
        } else {
            return Err("This resource does not support an active filter".into());
        }
    }
    if let Some(value) = args.get("currency_id") {
        if !has("currency_id") {
            return Err("This resource does not support a currency filter".into());
        }
        domain.push(json!(["currency_id", "=", id(value)?]));
    }
    if model == "res.currency.rate" {
        date_domain(args, "name", &mut domain)?;
    } else if args.get("date_from").is_some() || args.get("date_to").is_some() {
        return Err("Date filters apply to currency rates".into());
    }
    let mut records = rows(conn.execute_kw(model, "search_read", vec![json!(domain)], json!({
        "fields":selected, "limit":limit(args, 20, 200)?, "context":{"active_test":args.get("active").is_none()},
    })).await?)?;
    for record in &mut records {
        if model == "account.tax" {
            match record["price_include_override"].as_str() {
                Some("tax_included") => record["price_include"] = json!(true),
                Some("tax_excluded") => record["price_include"] = json!(false),
                _ => {}
            }
        }
        if model == "account.account" && record.get("company_ids").is_none() {
            record["company_ids"] = json!(
                related_id(&record["company_id"])
                    .into_iter()
                    .collect::<Vec<_>>()
            );
        }
    }
    Ok(json!({"model":model, "records":records}))
}

pub fn state_method(model: &str, action: &str) -> Option<&'static str> {
    Some(match (model, action) {
        (MOVE | PAYMENT, "post") => "action_post",
        (MOVE, "unpost") => "button_draft",
        (MOVE, "cancel") => "button_cancel",
        (PAYMENT, "unpost") => "action_draft",
        (PAYMENT, "cancel") => "action_cancel",
        (PAYMENT, "confirm") => "action_validate",
        _ => return None,
    })
}

pub fn reconcile_operation(args: &Value) -> Option<(&'static str, &'static str)> {
    Some(match args["mode"].as_str()? {
        "assign_outstanding" => (MOVE, "js_assign_outstanding_line"),
        "reconcile_lines" => (LINE, "reconcile"),
        "unreconcile" if args.get("partial_reconcile_id").is_some() => {
            (MOVE, "js_remove_outstanding_partial")
        }
        "unreconcile" => (LINE, "remove_move_reconcile"),
        _ => return None,
    })
}

pub fn review_ids(tool: &str, args: &Value) -> Result<Vec<i64>> {
    match tool {
        "odoo_account_move_state" => ids(&args["ids"], 1, 20),
        "odoo_account_payment_register" => ids(&args["move_ids"], 1, 50),
        "odoo_account_reconcile" => {
            match reconcile_operation(args).ok_or("Unknown reconcile mode")? {
                (MOVE, _) => Ok(vec![id(&args["move_id"])?]),
                (_, "reconcile") => ids(&args["move_line_ids"], 2, 100),
                _ => ids(&args["move_line_ids"], 1, 100),
            }
        }
        _ => Err("Unknown accounting review".into()),
    }
}

#[derive(Debug)]
pub struct AccountingReview {
    pub records: Vec<Value>,
    pub lines: Vec<Value>,
    pub extra: Value,
}

fn required_equal(rows: &[Value], field: &str) -> Result<i64> {
    let first = rows
        .first()
        .and_then(|row| related_id(&row[field]))
        .ok_or_else(|| format!("Missing {field} for accounting operation"))?;
    if rows
        .iter()
        .any(|row| related_id(&row[field]) != Some(first))
    {
        return Err(format!("All records must have the same {field}"));
    }
    Ok(first)
}

fn posted_lines(lines: &[Value]) -> Result<()> {
    if lines.iter().any(|row| {
        row["parent_state"] != "posted"
            || !row["reconciled"].is_boolean()
            || !row["matched_debit_ids"].is_array()
            || !row["matched_credit_ids"].is_array()
    }) {
        return Err(
            "Expected posted journal items with complete reconciliation information".into(),
        );
    }
    Ok(())
}

fn has_matches(row: &Value) -> bool {
    ["matched_debit_ids", "matched_credit_ids"]
        .into_iter()
        .any(|key| row[key].as_array().is_some_and(|ids| !ids.is_empty()))
}

async fn move_lines(conn: &OdooConnector, records: &[Value]) -> Result<Vec<Value>> {
    let mut line_ids = Vec::new();
    for row in records {
        line_ids.extend(ids(&row["line_ids"], 1, 500)?);
    }
    if line_ids.len() > 500 {
        return Err("Review at most 500 journal items".into());
    }
    read_rows(conn, LINE, &line_ids, LINE_FIELDS).await
}

pub async fn review(conn: &OdooConnector, tool: &str, args: &Value) -> Result<AccountingReview> {
    let ids = review_ids(tool, args)?;
    let mut extra = Value::Null;
    let (records, lines) = match tool {
        "odoo_account_move_state" if args["model"] == PAYMENT => {
            let action = text(args, "action")?;
            state_method(PAYMENT, action).ok_or("Invalid payment action")?;
            let records = read_rows(conn, PAYMENT, &ids, PAYMENT_FIELDS).await?;
            for row in &records {
                let state = row["state"].as_str().ok_or("Missing payment state")?;
                if matches!(action, "post" | "confirm") && state != "draft" {
                    return Err("Only draft payments can be posted or confirmed".into());
                }
                if matches!(action, "unpost" | "cancel")
                    && (row["is_reconciled"] != false || row["is_matched"] != false)
                {
                    return Err("Unreconcile the payment before changing its state".into());
                }
            }
            let move_ids = records
                .iter()
                .filter_map(|row| related_id(&row["move_id"]))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let lines = if move_ids.is_empty() {
                vec![]
            } else {
                let moves = read_rows(conn, MOVE, &move_ids, MOVE_FIELDS).await?;
                let lines = move_lines(conn, &moves).await?;
                extra = json!(moves);
                lines
            };
            (records, lines)
        }
        "odoo_account_move_state" if args["model"] == MOVE => {
            let action = text(args, "action")?;
            state_method(MOVE, action).ok_or("Invalid move action")?;
            let records = read_rows(conn, MOVE, &ids, MOVE_FIELDS).await?;
            let lines = move_lines(conn, &records).await?;
            for row in &records {
                if action == "post" {
                    if row["state"] != "draft" {
                        return Err("Only draft moves can be posted".into());
                    }
                    let mut financial = Vec::new();
                    for line in lines
                        .iter()
                        .filter(|line| related_id(&line["move_id"]) == related_id(&row["id"]))
                    {
                        if units(&line["debit"])? != 0 || units(&line["credit"])? != 0 {
                            financial.push(line.clone());
                        }
                    }
                    balanced_lines(&financial)?;
                } else {
                    if !matches!(row["state"].as_str(), Some("draft" | "posted" | "cancel"))
                        || !row["payment_state"].is_string()
                        || matches!(
                            row["payment_state"].as_str(),
                            Some("paid" | "partial" | "in_payment")
                        )
                        || lines.iter().any(|line| {
                            !line["matched_debit_ids"].is_array()
                                || !line["matched_credit_ids"].is_array()
                                || has_matches(line)
                        })
                    {
                        return Err("Unreconcile the move before resetting or cancelling it".into());
                    }
                }
            }
            (records, lines)
        }
        "odoo_account_payment_register" => {
            let values = register_values(args)?;
            let records = read_rows(conn, MOVE, &ids, MOVE_FIELDS).await?;
            let company = required_equal(&records, "company_id")?;
            required_equal(&records, "currency_id")?;
            required_equal(&records, "partner_id")?;
            let kind = records[0]["move_type"]
                .as_str()
                .filter(|kind| INVOICE_TYPES.contains(kind))
                .ok_or("Payment registration requires invoices, bills or refunds")?;
            let mut total = 0;
            for row in &records {
                let remaining = units(&row["amount_residual"])?;
                if row["state"] != "posted"
                    || row["move_type"] != kind
                    || remaining <= 0
                    || !row["payment_state"].is_string()
                    || row["payment_state"] == "paid"
                {
                    return Err(
                        "Payment registration requires posted unpaid moves of the same type".into(),
                    );
                }
                total += remaining;
            }
            let requested = units(&values["amount"])?;
            if requested > total {
                return Err("Payment exceeds the outstanding amount".into());
            }
            let journal = read_rows(
                conn,
                "account.journal",
                &[id(&values["journal_id"])?],
                &["id", "company_id", "currency_id", "type", "display_name"],
            )
            .await?;
            if related_id(&journal[0]["company_id"]) != Some(company)
                || !matches!(
                    journal[0]["type"].as_str(),
                    Some("bank" | "cash" | "credit")
                )
            {
                return Err("Payment journal must support payments for the move company".into());
            }
            let invoice_currency = required_equal(&records, "currency_id")?;
            let journal_currency = related_id(&journal[0]["currency_id"])
                .or_else(|| related_id(&records[0]["company_currency_id"]));
            if journal_currency != Some(invoice_currency) {
                return Err("Payment journal and invoice currency must match".into());
            }
            let writeoff = if let Some(account) = related_id(&values["writeoff_account_id"]) {
                read_rows(
                    conn,
                    "account.account",
                    &[account],
                    &["id", "display_name", "code", "account_type"],
                )
                .await?
            } else {
                vec![]
            };
            let lines = move_lines(conn, &records).await?;
            extra = json!({"journal":journal, "writeoff":writeoff, "writeoff_amount":amount(total-requested)});
            (records, lines)
        }
        "odoo_account_reconcile" => {
            match reconcile_operation(args).ok_or("Invalid reconcile mode")? {
                (MOVE, method) => {
                    let records = read_rows(conn, MOVE, &ids, MOVE_FIELDS).await?;
                    let mut lines = move_lines(conn, &records).await?;
                    posted_lines(&lines)?;
                    if records[0]["state"] != "posted" {
                        return Err("Move must be posted".into());
                    }
                    if method == "js_assign_outstanding_line" {
                        let outstanding = read_rows(
                            conn,
                            LINE,
                            &[id(&args["outstanding_line_id"])?],
                            LINE_FIELDS,
                        )
                        .await?;
                        posted_lines(&outstanding)?;
                        let item = &outstanding[0];
                        let residual = units(&item["amount_residual"])?;
                        if item["reconciled"] != false
                            || residual == 0
                            || ["company_id", "currency_id", "partner_id"].into_iter().any(
                                |field| {
                                    related_id(&item[field]).is_none()
                                        || related_id(&item[field])
                                            != related_id(&records[0][field])
                                },
                            )
                            || related_id(&item["move_id"]) == related_id(&records[0]["id"])
                        {
                            return Err("Outstanding item must be open and match company, partner and currency".into());
                        }
                        let account =
                            related_id(&item["account_id"]).ok_or("Missing outstanding account")?;
                        let accounts =
                            read_rows(conn, "account.account", &[account], &["id", "reconcile"])
                                .await?;
                        let mut opposite = false;
                        for line in &lines {
                            if related_id(&line["account_id"]) == Some(account)
                                && line["reconciled"] == false
                                && units(&line["amount_residual"])? * residual < 0
                            {
                                opposite = true;
                            }
                        }
                        if accounts[0]["reconcile"] != true || !opposite {
                            return Err(
                                "Outstanding item has no opposite open journal item on the invoice"
                                    .into(),
                            );
                        }
                        extra = json!(accounts);
                        lines.extend(outstanding);
                    } else {
                        let partial = id(&args["partial_reconcile_id"])?;
                        if !lines.iter().any(|row| {
                            ["matched_debit_ids", "matched_credit_ids"]
                                .into_iter()
                                .any(|field| {
                                    row[field]
                                        .as_array()
                                        .is_some_and(|values| values.contains(&json!(partial)))
                                })
                        }) {
                            return Err(
                                "Partial reconciliation does not belong to this move".into()
                            );
                        }
                        extra = json!(
                            read_rows(
                                conn,
                                "account.partial.reconcile",
                                &[partial],
                                &[
                                    "id",
                                    "write_date",
                                    "debit_move_id",
                                    "credit_move_id",
                                    "amount"
                                ]
                            )
                            .await?
                        );
                    }
                    (records, lines)
                }
                (_, method) => {
                    let lines = read_rows(conn, LINE, &ids, LINE_FIELDS).await?;
                    posted_lines(&lines)?;
                    required_equal(&lines, "company_id")?;
                    if method == "reconcile" {
                        let account = required_equal(&lines, "account_id")?;
                        let accounts =
                            read_rows(conn, "account.account", &[account], &["id", "reconcile"])
                                .await?;
                        let mut debit = false;
                        let mut credit = false;
                        for row in &lines {
                            let outstanding = units(&row["amount_residual"])?;
                            debit |= outstanding > 0;
                            credit |= outstanding < 0;
                            if row["reconciled"] != false || outstanding == 0 {
                                return Err("Reconcile open lines only".into());
                            }
                        }
                        if accounts[0]["reconcile"] != true || !debit || !credit {
                            return Err("Reconciliation requires open debit and credit on a reconcilable account".into());
                        }
                        extra = json!(accounts);
                    } else if !lines.iter().any(has_matches) {
                        return Err("No reconciliation to remove".into());
                    }
                    let records = lines
                        .iter()
                        .map(|line| {
                            let mut row = line.clone();
                            row["display_name"] = line["move_id"][1].clone();
                            row["state"] = line["parent_state"].clone();
                            row
                        })
                        .collect();
                    (records, lines)
                }
            }
        }
        _ => return Err("Unknown accounting review operation".into()),
    };
    if records
        .iter()
        .chain(&lines)
        .any(|row| !row["write_date"].is_string())
    {
        return Err("Accounting review is missing record revision information".into());
    }
    Ok(AccountingReview {
        records,
        lines,
        extra,
    })
}

impl AccountingReview {
    pub fn digest(&self, conn: &OdooConnector, tool: &str, args: &Value) -> String {
        use sha2::{Digest, Sha256};
        let mut binding = json!([
            conn.connection_identity(),
            conn.uses_json2(),
            tool,
            args,
            self.records,
            self.lines,
            self.extra
        ]);
        binding.sort_all_objects();
        format!("{:x}", Sha256::digest(binding.to_string().as_bytes()))
    }
}

async fn verify_review(conn: &OdooConnector, tool: &str, args: &Value, digest: &str) -> Result<()> {
    if review(conn, tool, args).await?.digest(conn, tool, args) != digest {
        return Err(
            "The reviewed Odoo records or connection changed. Request approval again".into(),
        );
    }
    Ok(())
}

pub async fn execute_reviewed(
    conn: &OdooConnector,
    tool: &str,
    args: &Value,
    digest: &str,
) -> Result<Value> {
    execute_reviewed_checked(conn, tool, args, digest, || Ok(())).await
}

pub async fn execute_reviewed_checked(
    conn: &OdooConnector,
    tool: &str,
    args: &Value,
    digest: &str,
    before_action: impl FnOnce() -> Result<()> + Send,
) -> Result<Value> {
    let ids = review_ids(tool, args)?;
    let (model, method, positional) = match tool {
        "odoo_account_move_state" => {
            let model = text(args, "model")?;
            (
                model,
                state_method(model, text(args, "action")?).ok_or("Invalid state action")?,
                vec![json!(ids)],
            )
        }
        "odoo_account_reconcile" => {
            let (model, method) = reconcile_operation(args).ok_or("Invalid reconcile mode")?;
            let mut positional = vec![json!(ids)];
            match method {
                "js_assign_outstanding_line" => {
                    positional.push(json!(id(&args["outstanding_line_id"])?))
                }
                "js_remove_outstanding_partial" => {
                    positional.push(json!(id(&args["partial_reconcile_id"])?))
                }
                _ => {}
            }
            (model, method, positional)
        }
        "odoo_account_payment_register" => {
            return payment_register(conn, args, &ids, digest, before_action).await;
        }
        _ => return Err("Unknown accounting execution".into()),
    };
    verify_review(conn, tool, args, digest).await?;
    before_action()?;
    let result = conn
        .execute_kw(model, method, positional, json!({}))
        .await?;
    if result == false {
        return Err("Odoo declined the accounting action".into());
    }
    Ok(json!({"ids":ids, "method":method, "applied":true}))
}

async fn payment_register(
    conn: &OdooConnector,
    args: &Value,
    move_ids: &[i64],
    digest: &str,
    before_action: impl FnOnce() -> Result<()> + Send,
) -> Result<Value> {
    let values = register_values(args)?;
    verify_review(conn, "odoo_account_payment_register", args, digest).await?;
    let memo_fields = conn
        .compatible_fields(PAYMENT, &["memo".into(), "ref".into()])
        .await?;
    let memo = &memo_fields[0];
    let existing = rows(
        conn.search_read(
            PAYMENT,
            vec![json!([memo, "=", values["communication"]])],
            &["id"],
            2,
        )
        .await?,
    )?;
    if !existing.is_empty() {
        return Err("Payment idempotency key was already used".into());
    }
    let linked = conn
        .compatible_fields(
            PAYMENT,
            &["invoice_ids".into(), "reconciled_invoice_ids".into()],
        )
        .await?;
    let recent = (chrono::Utc::now() - chrono::Duration::minutes(10))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let existing = rows(
        conn.search_read(
            PAYMENT,
            vec![
                json!([linked[0], "in", move_ids]),
                json!(["amount", "=", values["amount"]]),
                json!(["journal_id", "=", values["journal_id"]]),
                json!(["create_date", ">=", recent]),
                json!(["state", "not in", ["draft", "canceled", "cancel"]]),
            ],
            &["id"],
            1,
        )
        .await?,
    )?;
    if !existing.is_empty() {
        return Err("A matching payment was recently registered".into());
    }

    // Both wizard calls need the same trusted active-record context.
    let context = json!({"context":{"active_model":MOVE, "active_ids":move_ids}});
    let wizard = conn
        .execute_kw(REGISTER, "create", vec![json!([values])], context.clone())
        .await?;
    let wizard_id = related_id(&wizard).ok_or("Odoo returned an invalid payment wizard ID")?;
    verify_review(conn, "odoo_account_payment_register", args, digest).await?;
    before_action()?;
    let result = conn
        .execute_kw(
            REGISTER,
            "action_create_payments",
            vec![json!([wizard_id])],
            context,
        )
        .await?;
    if result["res_model"] == PAYMENT
        && let Some(payment) = related_id(&result["res_id"])
    {
        return payment_result(conn, payment).await;
    }
    let payments = rows(
        conn.search_read(
            PAYMENT,
            vec![json!([memo, "=", values["communication"]])],
            &["id", "state", "move_id"],
            51,
        )
        .await?,
    )?;
    if payments.is_empty() || payments.len() > 50 {
        return Err("Payment outcome could not be verified; inspect Odoo before retrying".into());
    }
    let payments = payments
        .into_iter()
        .map(|row| {
            json!({"payment_id":row["id"],
        "move_id":related_id(&row["move_id"]), "state":row["state"]})
        })
        .collect::<Vec<_>>();
    if let [payment] = payments.as_slice() {
        return Ok(payment.clone());
    }
    Ok(json!({"payments":payments}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::mocked_connector;

    fn entry() -> Value {
        json!({"journal_id":5, "date":"2026-12-31", "lines":[
            {"account_id":4,"debit":100.0,"credit":0},
            {"account_id":3,"debit":0,"credit":100.0},
        ]})
    }

    fn fields(names: &[&str]) -> Value {
        Value::Object(
            names
                .iter()
                .map(|name| ((*name).to_owned(), json!({"type":"fixture"})))
                .collect(),
        )
    }

    #[tokio::test]
    async fn only_post_can_transition_a_draft_move_to_posted() {
        use crate::module_policy::{HighRiskActionKind, HighRiskActionPolicy, OdooHighRiskActions};

        let actions = OdooHighRiskActions {
            post: HighRiskActionPolicy::RequireApproval,
            confirm: HighRiskActionPolicy::AllowAuto,
            ..Default::default()
        };
        let policy = |model, action| {
            let method = state_method(model, action)?;
            let kind = HighRiskActionKind::classify(model, method)?;
            Some(actions.decision(kind, None))
        };
        assert_eq!(
            policy(MOVE, "post"),
            Some(HighRiskActionPolicy::RequireApproval)
        );
        assert_eq!(
            policy(PAYMENT, "confirm"),
            Some(HighRiskActionPolicy::AllowAuto)
        );
        assert_eq!(state_method(MOVE, "confirm"), None);
        let conn = mocked_connector(vec![]);
        let args = json!({"model":MOVE,"action":"confirm","ids":[12]});
        let tool = "odoo_account_move_state";
        assert!(review(&conn, tool, &args).await.is_err());
        assert!(
            execute_reviewed(&conn, tool, &args, "unused")
                .await
                .is_err()
        );
        assert!(conn.mocked_requests().is_empty());
    }

    #[tokio::test]
    async fn move_attachment_metadata_is_fixed_scoped_and_optional() {
        let attachment = json!({"id":22,"name":"ledger.pdf","mimetype":"application/pdf","file_size":5,
            "datas":"do-not-return"});
        for (enabled, response, expected) in [
            (
                true,
                Some(Ok(json!([attachment]))),
                json!([{"id":22,"name":"ledger.pdf","mimetype":"application/pdf","file_size":5}]),
            ),
            (
                true,
                Some(Err(crate::rpc::RECORD_ACCESS_DENIED.to_owned())),
                json!([]),
            ),
            (
                true,
                Some(Err(crate::rpc::json2::ACL_DENIED.to_owned())),
                json!([]),
            ),
            (false, None, json!([])),
        ] {
            let mut responses = vec![
                Ok(fields(&["id"])),
                Ok(json!([{"id":12}])),
                Ok(fields(&["id"])),
                Ok(json!([])),
            ];
            responses.extend(response);
            let conn = mocked_connector(responses);
            let detail = move_get(&conn, &json!({"move_id":12}), enabled)
                .await
                .unwrap();
            assert_eq!(detail["attachments"], expected);
            let requests = conn.mocked_requests();
            if enabled {
                assert_eq!(requests.len(), 5);
                assert_eq!(
                    requests[4],
                    (
                        "ir.attachment".to_owned(),
                        "search_read".to_owned(),
                        vec![json!([["res_model", "=", MOVE], ["res_id", "=", 12]])],
                        json!({"fields":["id","name","mimetype","file_size"],"limit":100})
                    )
                );
            } else {
                assert_eq!(requests.len(), 4);
            }
        }
    }

    #[tokio::test]
    async fn move_attachment_transport_errors_still_fail_the_request() {
        let conn = mocked_connector(vec![
            Ok(fields(&["id"])),
            Ok(json!([{"id":12}])),
            Ok(fields(&["id"])),
            Ok(json!([])),
            Err("Odoo JSON-2 HTTP transport error".into()),
        ]);
        assert_eq!(
            move_get(&conn, &json!({"move_id":12}), true)
                .await
                .unwrap_err(),
            "Odoo JSON-2 HTTP transport error",
        );
    }

    #[tokio::test]
    async fn draft_idempotency_search_escapes_the_marker_and_reuses_the_exact_match() {
        let conn = mocked_connector(vec![
            Ok(fields(&["id", "ref"])),
            Ok(json!([{"id":13,"ref":"An exact [duduclaw:key_1]"}])),
        ]);
        let args = json!({"move_type":"out_invoice","partner_id":8,"idempotency_key":"key_1",
            "lines":[{"account_id":4,"quantity":1,"price_unit":100}]});
        assert_eq!(
            draft_create(&conn, &args).await.unwrap(),
            json!({"move_id":13,"duplicate":true})
        );
        let requests = conn.mocked_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].2[0][0],
            json!(["ref", "ilike", r"[duduclaw:key\_1]"])
        );
    }

    #[tokio::test]
    async fn invalid_debits_and_unbalanced_entries_make_no_rpc() {
        for (field, invalid) in [
            ("debit", json!(1)),
            ("credit", json!(99.99)),
            ("credit", json!(-1)),
            ("credit", json!(f64::NAN)),
            ("credit", json!(f64::INFINITY)),
            ("credit", json!("Infinity")),
            ("credit", json!(99.9999999)),
        ] {
            let mut args = entry();
            args["lines"][1][field] = invalid;
            let conn = mocked_connector(vec![]);
            assert!(journal_create(&conn, &args).await.is_err());
            assert!(conn.mocked_requests().is_empty());
        }
        assert_eq!(units(&json!(1e-6)).unwrap(), 1);
        assert_eq!(
            units(&json!(0.1)).unwrap() + units(&json!(0.2)).unwrap(),
            units(&json!(0.3)).unwrap()
        );
    }

    #[tokio::test]
    async fn journal_lock_date_refuses_before_create() {
        let conn = mocked_connector(vec![
            Ok(fields(&["id", "company_id"])),
            Ok(json!([{"id":5,"company_id":[1,"Company"]}])),
            Ok(fields(&["id", "hard_lock_date"])),
            Ok(json!([{"id":1,"hard_lock_date":"2026-12-31"}])),
        ]);
        let error = journal_create(&conn, &entry()).await.unwrap_err();
        assert!(error.contains("hard_lock_date"));
        assert!(!error.contains("2026-12-31"));
        assert!(
            conn.mocked_requests()
                .iter()
                .all(|(_, method, _, _)| method != "create")
        );
    }

    #[tokio::test]
    async fn valid_journal_is_draft_and_keeps_analytic_allocations() {
        let mut args = entry();
        args["lines"][0]["analytic_distribution"] = json!({"8":60,"9":40,"10":100});
        let conn = mocked_connector(vec![
            Ok(fields(&["id", "company_id"])),
            Ok(json!([{"id":5,"company_id":[1,"Company"]}])),
            Ok(fields(&["id", "hard_lock_date"])),
            Ok(json!([{"id":1,"hard_lock_date":false}])),
            Ok(fields(&["id", "root_plan_id", "plan_id"])),
            Ok(json!([
                {"id":8,"root_plan_id":[1,"Cost center"]},
                {"id":9,"root_plan_id":[1,"Cost center"]},
                {"id":10,"root_plan_id":[2,"Branch"]},
            ])),
            Ok(json!([99])),
        ]);
        assert_eq!(
            journal_create(&conn, &args).await.unwrap(),
            json!({"move_id":99,"state":"draft"})
        );
        let requests = conn.mocked_requests();
        let (model, method, positional, _) = requests.last().unwrap();
        assert_eq!((model.as_str(), method.as_str()), (MOVE, "create"));
        assert_eq!(positional[0][0]["state"], "draft");
        assert_eq!(
            positional[0][0]["line_ids"][0][2]["analytic_distribution"],
            args["lines"][0]["analytic_distribution"]
        );
    }

    #[tokio::test]
    async fn draft_write_refuses_posted_cancelled_and_foreign_lines() {
        for state in ["posted", "cancel", "draft"] {
            let conn = mocked_connector(vec![
                Ok(fields(&["id", "state", "move_type", "invoice_line_ids"])),
                Ok(
                    json!([{"id":9,"state":state,"move_type":"out_invoice","invoice_line_ids":[12]}]),
                ),
            ]);
            let args = json!({"move_id":9,"invoice_line_ids":[[1,13,{"quantity":2}]]});
            assert!(draft_update(&conn, &args).await.is_err());
            assert!(
                conn.mocked_requests()
                    .iter()
                    .all(|(_, method, _, _)| method != "write")
            );
        }
    }

    #[tokio::test]
    async fn invalid_difference_and_missing_idempotency_key_make_no_rpc() {
        let conn = mocked_connector(vec![]);
        let mut args = json!({"move_ids":[1], "journal_id":2, "amount":10, "idempotency_key":"fixture",
            "payment_difference_handling":"reconcile"});
        let tool = "odoo_account_payment_register";
        assert!(
            execute_reviewed(&conn, tool, &args, "unused")
                .await
                .is_err()
        );
        args["writeoff_account_id"] = json!(4);
        assert!(
            execute_reviewed(&conn, tool, &args, "unused")
                .await
                .is_err()
        );
        args["writeoff_label"] = json!("Fee");
        assert!(register_values(&args).is_ok());
        args.as_object_mut().unwrap().remove("idempotency_key");
        assert!(
            execute_reviewed(&conn, tool, &args, "unused")
                .await
                .is_err()
        );
        assert!(conn.mocked_requests().is_empty());
    }

    fn move_snapshot(total: i64) -> Value {
        json!([{"id":1, "display_name":"INV/FIXTURE", "write_date":"2026-12-31 10:00:00", "state":"draft",
            "move_type":"out_invoice", "amount_total":total, "amount_total_signed":total, "line_ids":[20,21]}])
    }

    fn journal_snapshot(total: i64, label: &str) -> Value {
        json!([
            {"id":20,"move_id":[1,"INV/FIXTURE"],"debit":total,"credit":0,"name":label,"write_date":"2026-12-31 10:00:00"},
            {"id":21,"move_id":[1,"INV/FIXTURE"],"debit":0,"credit":total,"name":"Revenue","write_date":"2026-12-31 10:00:00"},
        ])
    }

    #[tokio::test]
    async fn reviewed_post_refuses_amount_or_line_change_before_workflow_rpc() {
        let args = json!({"model":MOVE,"ids":[1],"action":"post"});
        let tool = "odoo_account_move_state";
        for (total, label) in [(100_000, "Receivable"), (1_000, "Changed line")] {
            let conn = mocked_connector(vec![
                Ok(fields(MOVE_FIELDS)),
                Ok(move_snapshot(1_000)),
                Ok(fields(LINE_FIELDS)),
                Ok(journal_snapshot(1_000, "Receivable")),
                Ok(move_snapshot(total)),
                Ok(journal_snapshot(total, label)),
            ]);
            let approved = review(&conn, tool, &args)
                .await
                .unwrap()
                .digest(&conn, tool, &args);
            assert!(
                execute_reviewed(&conn, tool, &args, &approved)
                    .await
                    .unwrap_err()
                    .contains("changed")
            );
            assert!(
                conn.mocked_requests()
                    .iter()
                    .all(|(_, method, _, _)| method != "action_post")
            );
        }
    }

    #[tokio::test]
    async fn reviewed_post_with_unchanged_entries_sends_only_the_fixed_action() {
        let args = json!({"model":MOVE,"ids":[1],"action":"post"});
        let tool = "odoo_account_move_state";
        let conn = mocked_connector(vec![
            Ok(fields(MOVE_FIELDS)),
            Ok(move_snapshot(1_000)),
            Ok(fields(LINE_FIELDS)),
            Ok(journal_snapshot(1_000, "Receivable")),
            Ok(move_snapshot(1_000)),
            Ok(journal_snapshot(1_000, "Receivable")),
            Ok(json!(true)),
        ]);
        let approved = review(&conn, tool, &args)
            .await
            .unwrap()
            .digest(&conn, tool, &args);
        assert_eq!(
            execute_reviewed(&conn, tool, &args, &approved)
                .await
                .unwrap()["applied"],
            true
        );
        let requests = conn.mocked_requests();
        assert_eq!(
            requests.last().unwrap(),
            &(
                MOVE.into(),
                "action_post".into(),
                vec![json!([1])],
                json!({})
            )
        );
    }

    #[tokio::test]
    async fn nullable_payment_move_id_and_duplicate_marker_are_handled() {
        let conn = mocked_connector(vec![
            Ok(fields(&["id", "state", "move_id"])),
            Ok(json!([{"id":3,"state":"in_process","move_id":false}])),
        ]);
        assert_eq!(
            payment_result(&conn, 3).await.unwrap(),
            json!({"payment_id":3,"state":"in_process","move_id":null})
        );

        let tool = "odoo_account_payment_register";
        let args =
            json!({"move_ids":[1],"journal_id":2,"amount":30,"idempotency_key":"fixture-016"});
        let mut posted = move_snapshot(100);
        for (key, value) in [
            ("state", json!("posted")),
            ("payment_state", json!("not_paid")),
            ("company_id", json!([1, "Company"])),
            ("partner_id", json!([6, "Customer"])),
            ("currency_id", json!([3, "TWD"])),
            ("company_currency_id", json!([3, "TWD"])),
            ("amount_residual", json!(100)),
        ] {
            posted[0][key] = value;
        }
        let journal = json!([{"id":2,"company_id":[1,"Company"],"currency_id":false,"type":"bank","display_name":"Bank"}]);
        let conn = mocked_connector(vec![
            Ok(fields(MOVE_FIELDS)),
            Ok(posted.clone()),
            Ok(fields(&[
                "id",
                "company_id",
                "currency_id",
                "type",
                "display_name",
            ])),
            Ok(journal.clone()),
            Ok(fields(LINE_FIELDS)),
            Ok(journal_snapshot(100, "Receivable")),
            Ok(posted),
            Ok(journal),
            Ok(journal_snapshot(100, "Receivable")),
            Ok(fields(&["id", "memo"])),
            Ok(json!([{"id":100}])),
        ]);
        let approved = review(&conn, tool, &args)
            .await
            .unwrap()
            .digest(&conn, tool, &args);
        assert!(
            execute_reviewed(&conn, tool, &args, &approved)
                .await
                .unwrap_err()
                .contains("already used")
        );
        assert!(
            conn.mocked_requests()
                .iter()
                .all(|(model, _, _, _)| model != REGISTER)
        );
    }
}
