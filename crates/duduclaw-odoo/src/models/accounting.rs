//! Accounting model mappers — account.move, account.payment.
//!
//! [O-3c] Maps Odoo accounting data to DuDuClaw types.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::common::extract_many2one_name;

/// Invoice / Bill / Journal Entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invoice {
    pub id: i64,
    pub number: String,
    pub partner: String,
    pub move_type: String,
    pub status: String,
    pub total: f64,
    pub balance_due: f64,
    pub payment_status: String,
    pub date: String,
}

pub fn map_invoice(v: &Value) -> Invoice {
    Invoice {
        id: v["id"].as_i64().unwrap_or(0),
        number: v["name"].as_str().unwrap_or("").to_string(),
        partner: extract_many2one_name(&v["partner_id"]),
        move_type: v["move_type"].as_str().unwrap_or("").to_string(),
        status: v["state"].as_str().unwrap_or("").to_string(),
        total: v["amount_total"].as_f64().unwrap_or(0.0),
        balance_due: v["amount_residual"].as_f64().unwrap_or(0.0),
        payment_status: v["payment_state"].as_str().unwrap_or("").to_string(),
        date: v["invoice_date"].as_str().unwrap_or("").to_string(),
    }
}

pub const INVOICE_FIELDS: &[&str] = &[
    "id",
    "name",
    "partner_id",
    "move_type",
    "state",
    "amount_total",
    "amount_residual",
    "payment_state",
    "invoice_date",
];

pub const INVOICE_TYPES: &[&str] = &["out_invoice", "in_invoice", "out_refund", "in_refund"];
pub const MOVE: &str = "account.move";
pub const LINE: &str = "account.move.line";
pub const PAYMENT: &str = "account.payment";
pub const REGISTER: &str = "account.payment.register";
pub const BANK: &str = "account.bank.statement.line";

pub(super) type Result<T> = std::result::Result<T, String>;

pub fn related_id(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.get(0)?.as_i64())
        .filter(|id| *id > 0)
}

pub(super) fn id(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| "Expected a positive integer ID".into())
}

pub fn ids(value: &Value, min: usize, max: usize) -> Result<Vec<i64>> {
    let values = value
        .as_array()
        .filter(|v| (min..=max).contains(&v.len()))
        .ok_or_else(|| format!("Expected {min} to {max} record IDs"))?;
    let ids = values.iter().map(id).collect::<Result<Vec<_>>>()?;
    if ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len() {
        return Err("Record IDs must be distinct".into());
    }
    Ok(ids)
}

pub(super) fn date(value: &Value) -> Result<chrono::NaiveDate> {
    value
        .as_str()
        .filter(|text| text.len() == 10)
        .and_then(|text| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
        .ok_or_else(|| "Expected a calendar date in YYYY-MM-DD format".into())
}

// Parse the JSON decimal representation, including exponent notation. Amounts
// with more than six significant fractional digits are rejected, never rounded.
pub fn units(value: &Value) -> Result<i128> {
    let error = || "Expected a finite decimal amount with at most six decimal places".to_owned();
    let value = value.as_number().ok_or_else(error)?.to_string();
    let (mantissa, exponent) = match value.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().map_err(|_| error())?),
        None => (value.as_str(), 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let significand = format!("{whole}{fraction}")
        .parse::<i128>()
        .map_err(|_| error())?;
    let scale = 6 + exponent - fraction.len() as i32;
    let factor = 10_i128
        .checked_pow(scale.unsigned_abs())
        .ok_or_else(error)?;
    let amount = if scale >= 0 {
        significand.checked_mul(factor).ok_or_else(error)?
    } else {
        if significand % factor != 0 {
            return Err(error());
        }
        significand / factor
    };
    // Leave headroom for aggregations over the maximum supported row count.
    if amount.unsigned_abs() > i64::MAX as u128 {
        return Err(error());
    }
    Ok(amount)
}

pub fn balanced_lines(lines: &[Value]) -> Result<i128> {
    let mut debit = 0;
    let mut credit = 0;
    for line in lines {
        let d = units(&line["debit"])?;
        let c = units(&line["credit"])?;
        if !matches!((d, c), (1.., 0) | (0, 1..)) {
            return Err("Each journal item needs exactly one positive debit or credit".into());
        }
        debit += d;
        credit += c;
    }
    if debit == 0 || debit != credit {
        return Err("Journal entry debit and credit must balance exactly".into());
    }
    Ok(debit)
}

pub(super) fn amount(units: i128) -> f64 {
    units as f64 / 1_000_000.0
}

pub(super) fn rows(value: Value) -> Result<Vec<Value>> {
    match value {
        Value::Array(rows) if rows.iter().all(|row| row.is_object()) => Ok(rows),
        _ => Err("Invalid Odoo accounting rows".into()),
    }
}

pub(super) async fn read_rows(
    conn: &crate::OdooConnector,
    model: &str,
    ids: &[i64],
    fields: &[&str],
) -> Result<Vec<Value>> {
    read_rows_with_context(conn, model, ids, fields, None).await
}

pub(super) async fn read_rows_with_context(
    conn: &crate::OdooConnector,
    model: &str,
    ids: &[i64],
    fields: &[&str],
    context: Option<Value>,
) -> Result<Vec<Value>> {
    let kwargs = context.map_or_else(
        || serde_json::json!({}),
        |context| serde_json::json!({"context":context}),
    );
    let result = conn
        .execute_kw(
            model,
            "read",
            vec![serde_json::json!(ids), serde_json::json!(fields)],
            kwargs,
        )
        .await?;
    let mut result = rows(result)?;
    result.sort_by_key(|row| row["id"].as_i64());
    let mut expected = ids.to_vec();
    expected.sort_unstable();
    if result
        .iter()
        .map(|row| row["id"].as_i64())
        .ne(expected.into_iter().map(Some))
    {
        return Err(format!("Odoo {model} records are missing or inaccessible"));
    }
    Ok(result)
}
