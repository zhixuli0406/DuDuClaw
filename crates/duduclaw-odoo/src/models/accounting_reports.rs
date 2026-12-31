//! Company-currency reports over posted Community journal items.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde_json::{Value, json};

use super::accounting::*;
use crate::OdooConnector;

const CAP: usize = 20_000;
const PAGE: usize = 500;

const PNL_INCOME: &[&str] = &["income", "income_other"];
const PNL_EXPENSE: &[&str] = &["expense", "expense_depreciation", "expense_direct_cost"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Report {
    Receivable,
    Payable,
    Trial,
    Profit,
    Balance,
}

impl Report {
    fn parse(value: &Value) -> Result<Self> {
        match value.as_str() {
            Some("aged_receivable") => Ok(Self::Receivable),
            Some("aged_payable") => Ok(Self::Payable),
            Some("trial_balance") => Ok(Self::Trial),
            Some("profit_and_loss") => Ok(Self::Profit),
            Some("balance_sheet") => Ok(Self::Balance),
            _ => Err("Unsupported accounting report_type".into()),
        }
    }
}

fn truncated() -> Value {
    json!({"truncated":true, "message":"More than 20,000 records. Narrow the reporting period or scope."})
}

async fn paged(
    conn: &OdooConnector,
    model: &str,
    domain: &[Value],
    fields: &[&str],
) -> Result<Option<Vec<Value>>> {
    let mut result = Vec::new();
    let mut cursor = 0;
    loop {
        let mut page_domain = domain.to_vec();
        page_domain.push(json!(["id", ">", cursor]));
        let limit = PAGE.min(CAP + 1 - result.len());
        let page = rows(
            conn.execute_kw(
                model,
                "search_read",
                vec![json!(page_domain)],
                json!({"fields":fields, "limit":limit, "order":"id asc"}),
            )
            .await?,
        )?;
        let short = page.len() < limit;
        for row in &page {
            let next = id(&row["id"])?;
            if next <= cursor {
                return Err("Odoo report pagination did not advance".into());
            }
            cursor = next;
        }
        result.extend(page);
        if result.len() > CAP {
            return Ok(None);
        }
        if short {
            return Ok(Some(result));
        }
    }
}

fn sum_totals(lines: &[Value], grouped: bool) -> Result<BTreeMap<i64, [i128; 2]>> {
    let mut totals = BTreeMap::new();
    for row in lines {
        let account = related_id(&row["account_id"]).ok_or("Report line is missing an account")?;
        let aggregate = |field: &str| -> Result<i128> {
            if grouped {
                let key = format!("{field}:sum");
                units(row.get(&key).unwrap_or(&row[field]))
            } else {
                units(&row[field])
            }
        };
        let [debit, credit] = totals.entry(account).or_insert([0, 0]);
        *debit += aggregate("debit")?;
        *credit += aggregate("credit")?;
    }
    Ok(totals)
}

async fn totals(
    conn: &OdooConnector,
    domain: &[Value],
    allow: impl Fn(&str) -> bool,
) -> Result<Option<BTreeMap<i64, [i128; 2]>>> {
    if allow("search_count") && conn.count(LINE, domain.to_vec()).await? > CAP as i64 {
        return Ok(None);
    }
    let version = conn.status().version;
    let formatted = version
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .is_some_and(|n| n >= 19)
        || conn.uses_json2();
    let methods = if formatted {
        &["formatted_read_group", "read_group"][..]
    } else {
        &["read_group"][..]
    };
    for &method in methods.iter().filter(|method| allow(method)) {
        let args = if method == "formatted_read_group" {
            vec![
                json!(domain),
                json!(["account_id"]),
                json!(["debit:sum", "credit:sum", "__count"]),
            ]
        } else {
            vec![
                json!(domain),
                json!(["account_id", "debit:sum", "credit:sum"]),
                json!(["account_id"]),
            ]
        };
        let kwargs = if method == "read_group" {
            json!({"lazy":false, "limit":CAP+1})
        } else {
            json!({"limit":CAP+1})
        };
        if let Ok(response) = conn.execute_kw(LINE, method, args, kwargs).await
            && let Ok(grouped) = rows(response)
            && let Some(count) = grouped.iter().try_fold(0_i64, |total, row| {
                let count = row
                    .get("__count")
                    .or_else(|| row.get("account_id_count"))?
                    .as_i64()?;
                total.checked_add(count)
            })
        {
            if count > CAP as i64 || grouped.len() > CAP {
                return Ok(None);
            }
            if let Ok(totals) = sum_totals(&grouped, true) {
                return Ok(Some(totals));
            }
        }
    }
    let Some(lines) = paged(conn, LINE, domain, &["id", "account_id", "debit", "credit"]).await?
    else {
        return Ok(None);
    };
    Ok(Some(sum_totals(&lines, false)?))
}

async fn account_rows(
    conn: &OdooConnector,
    company: i64,
    ids: impl IntoIterator<Item = i64>,
) -> Result<BTreeMap<i64, Value>> {
    let ids: Vec<_> = ids.into_iter().collect();
    let mut result = BTreeMap::new();
    for batch in ids.chunks(PAGE) {
        let accounts = read_rows_with_context(
            conn,
            "account.account",
            batch,
            &["id", "code", "name", "account_type"],
            Some(json!({"allowed_company_ids":[company]})),
        )
        .await?;
        for account in accounts {
            result.insert(id(&account["id"])?, account);
        }
    }
    Ok(result)
}

fn financial_output(
    report: Report,
    totals: &BTreeMap<i64, [i128; 2]>,
    accounts: &BTreeMap<i64, Value>,
) -> Result<Value> {
    let (
        mut total_debit,
        mut total_credit,
        mut revenue,
        mut expense,
        mut assets,
        mut liabilities,
        mut equity,
    ) = (0, 0, 0, 0, 0, 0, 0);
    let mut lines = Vec::new();
    for (&account, &[debit, credit]) in totals {
        let record = accounts
            .get(&account)
            .ok_or("Report account is unavailable")?;
        let kind = record["account_type"]
            .as_str()
            .ok_or("Report account is missing account_type")?;
        total_debit += debit;
        total_credit += credit;
        let balance = debit - credit;
        let category = if PNL_INCOME.contains(&kind) {
            revenue -= balance;
            "income"
        } else if PNL_EXPENSE.contains(&kind) {
            expense += balance;
            "expense"
        } else if kind.starts_with("asset_") {
            assets += balance;
            "asset"
        } else if kind.starts_with("liability_") {
            liabilities -= balance;
            "liability"
        } else if kind == "equity" || kind == "equity_unaffected" {
            equity -= balance;
            "equity"
        } else if kind == "off_balance" || report == Report::Trial {
            "other"
        } else {
            return Err(format!(
                "Unsupported account type in financial report: {kind}"
            ));
        };
        if report == Report::Trial
            || (report == Report::Profit && matches!(category, "income" | "expense"))
            || (report == Report::Balance && matches!(category, "asset" | "liability" | "equity"))
        {
            lines.push(
                json!({"account_id":account, "name":record["name"], "code":record["code"],
                "account_type":kind, "category":category, "debit":amount(debit),
                "credit":amount(credit), "balance":amount(balance)}),
            );
        }
    }
    let profit = revenue - expense;
    Ok(match report {
        Report::Trial => {
            json!({"lines":lines, "total_debit":amount(total_debit), "total_credit":amount(total_credit),
            "balanced":total_debit == total_credit, "imbalance":amount(total_debit-total_credit)})
        }
        Report::Profit => {
            json!({"lines":lines, "revenue":amount(revenue), "expenses":amount(expense), "net_income":amount(profit)})
        }
        Report::Balance => {
            let equity = equity + profit;
            let imbalance = assets - liabilities - equity;
            json!({"lines":lines, "assets":amount(assets), "liabilities":amount(liabilities),
                "equity":amount(equity), "unclosed_earnings":amount(profit), "balanced":imbalance == 0,
                "imbalance":amount(imbalance)})
        }
        _ => return Err("Expected a financial totals report".into()),
    })
}

fn aging_output(
    lines: &[Value],
    partials: &[Value],
    cutoff: NaiveDate,
    payable: bool,
) -> Result<Value> {
    let mut residuals = BTreeMap::new();
    for line in lines {
        residuals.insert(id(&line["id"])?, units(&line["balance"])?);
    }
    for row in partials {
        let amount = units(&row["amount"])?;
        if amount < 0 {
            return Err("Invalid partial reconciliation amount".into());
        }
        if amount == 0 {
            continue;
        }
        if let Some(debit) = related_id(&row["debit_move_id"]).and_then(|id| residuals.get_mut(&id))
        {
            *debit -= amount;
        }
        if let Some(credit) =
            related_id(&row["credit_move_id"]).and_then(|id| residuals.get_mut(&id))
        {
            *credit += amount;
        }
    }
    let mut partners = BTreeMap::<i64, (Value, [i128; 5])>::new();
    for row in lines {
        let value = residuals[&id(&row["id"])?];
        if value == 0 {
            continue;
        }
        let due = if row["date_maturity"].is_null() || row["date_maturity"] == false {
            date(&row["date"])?
        } else {
            date(&row["date_maturity"])?
        };
        let index = match cutoff.signed_duration_since(due).num_days() {
            ..=0 => 0,
            1..=30 => 1,
            31..=60 => 2,
            61..=90 => 3,
            _ => 4,
        };
        let partner = &row["partner_id"];
        let (_, buckets) = partners
            .entry(related_id(partner).unwrap_or(0))
            .or_insert((partner.clone(), [0; 5]));
        buckets[index] += if payable { -value } else { value };
    }
    let mut total = [0; 5];
    let lines = partners.into_values().map(|(partner, buckets)| {
        for (total, bucket) in total.iter_mut().zip(buckets) { *total += bucket; }
        json!({"partner":partner, "buckets":buckets.map(amount), "total":amount(buckets.iter().sum())})
    }).collect::<Vec<_>>();
    Ok(
        json!({"lines":lines, "buckets":["not_due","1_30","31_60","61_90","91_plus"],
        "totals":total.map(amount), "total":amount(total.iter().sum())}),
    )
}

async fn aging(
    conn: &OdooConnector,
    mut domain: Vec<Value>,
    cutoff: NaiveDate,
    payable: bool,
) -> Result<Value> {
    let account_type = if payable {
        "liability_payable"
    } else {
        "asset_receivable"
    };
    domain.push(json!(["account_id.account_type", "=", account_type]));
    let Some(lines) = paged(
        conn,
        LINE,
        &domain,
        &["id", "partner_id", "balance", "date", "date_maturity"],
    )
    .await?
    else {
        return Ok(truncated());
    };
    let ids = lines
        .iter()
        .map(|line| id(&line["id"]))
        .collect::<Result<Vec<_>>>()?;
    let mut partials = BTreeMap::new();
    for batch in ids.chunks(PAGE) {
        let domain = vec![
            json!(["max_date", "<=", cutoff.to_string()]),
            json!("|"),
            json!(["debit_move_id", "in", batch]),
            json!(["credit_move_id", "in", batch]),
        ];
        let Some(rows) = paged(
            conn,
            "account.partial.reconcile",
            &domain,
            &["id", "debit_move_id", "credit_move_id", "amount"],
        )
        .await?
        else {
            return Ok(truncated());
        };
        for row in rows {
            partials.insert(id(&row["id"])?, row);
        }
        if partials.len() > CAP {
            return Ok(truncated());
        }
    }
    aging_output(
        &lines,
        &partials.into_values().collect::<Vec<_>>(),
        cutoff,
        payable,
    )
}

pub async fn report(conn: &OdooConnector, args: &Value) -> Result<Value> {
    report_with_aggregation(conn, args, |_| true).await
}

pub async fn report_with_aggregation(
    conn: &OdooConnector,
    args: &Value,
    allow: impl Fn(&str) -> bool + Send + Sync,
) -> Result<Value> {
    let report = Report::parse(&args["report_type"])?;
    let company = match args.get("company_id") {
        Some(value) => id(value)?,
        None => match conn.company_ids() {
            [id] => *id,
            _ => return Err("Choose one reporting company_id".into()),
        },
    };
    if !conn.company_ids().is_empty() && !conn.company_ids().contains(&company) {
        return Err("Company is outside the connector company scope".into());
    }
    let cutoff = args
        .get("date_to")
        .map(date)
        .transpose()?
        .unwrap_or_else(|| chrono::Utc::now().date_naive());
    let mut domain = vec![
        json!(["parent_state", "=", "posted"]),
        json!(["company_id", "=", company]),
        json!(["date", "<=", cutoff.to_string()]),
    ];
    if let Some(start) = args.get("date_from") {
        let start = date(start)?;
        if start > cutoff {
            return Err("date_from follows date_to".into());
        }
        if !matches!(report, Report::Trial | Report::Profit) {
            return Err("Point-in-time reports use date_to only".into());
        }
        domain.push(json!(["date", ">=", start.to_string()]));
    }
    let result = if matches!(report, Report::Receivable | Report::Payable) {
        aging(conn, domain, cutoff, report == Report::Payable).await?
    } else {
        let Some(totals) = totals(conn, &domain, allow).await? else {
            return Ok(truncated());
        };
        let accounts = account_rows(
            conn,
            company,
            totals.keys().copied().collect::<BTreeSet<_>>(),
        )
        .await?;
        financial_output(report, &totals, &accounts)?
    };
    if result["truncated"] == true {
        return Ok(result);
    }
    let mut result = result;
    result["truncated"] = json!(false);
    result["company_id"] = json!(company);
    result["date_to"] = json!(cutoff.to_string());
    result["report_type"] = args["report_type"].clone();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::mocked_connector;

    #[test]
    fn trial_profit_and_balance_sheet_use_community_account_types() {
        let accounts = [
            (1, "asset_cash"),
            (2, "liability_payable"),
            (3, "equity"),
            (4, "income"),
            (5, "expense_direct_cost"),
        ]
        .into_iter()
        .map(|(id, kind)| (id, json!({"name":kind,"account_type":kind})))
        .collect();
        let totals = BTreeMap::from([
            (1, [200_000_000, 0]),
            (2, [0, 35_000_000]),
            (3, [0, 100_000_000]),
            (4, [0, 100_000_000]),
            (5, [35_000_000, 0]),
        ]);
        let trial = financial_output(Report::Trial, &totals, &accounts).unwrap();
        assert_eq!(trial["balanced"], true);
        assert_eq!(trial["imbalance"], 0.0);
        let profit = financial_output(Report::Profit, &totals, &accounts).unwrap();
        assert_eq!(profit["net_income"], 65.0);
        let balance = financial_output(Report::Balance, &totals, &accounts).unwrap();
        assert_eq!(balance["balanced"], true);
        assert_eq!(balance["assets"], 200.0);
        assert_eq!(balance["liabilities"], 35.0);
        assert_eq!(balance["equity"], 165.0);
        let unbalanced = BTreeMap::from([(1, [10_000_000, 0])]);
        for report in [Report::Trial, Report::Balance] {
            let output = financial_output(report, &unbalanced, &accounts).unwrap();
            assert_eq!(output["balanced"], false);
            assert_eq!(output["imbalance"], 10.0);
        }
    }

    #[test]
    fn aging_subtracts_only_partials_in_the_as_of_input_and_uses_due_dates() {
        let cutoff = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let receivable = json!({"id":1,"balance":100,"partner_id":[19,"Buyer"],
            "date":"2026-09-01","date_maturity":"2026-11-15"});
        let payable = json!({"id":2,"balance":-200,"partner_id":[21,"Seller"],
            "date":"2026-12-01","date_maturity":null});
        let partials = [
            json!({"debit_move_id":[1,"Bill"],"credit_move_id":[3,"Payment"],"amount":25}),
            json!({"debit_move_id":[4,"Payment"],"credit_move_id":[2,"Invoice"],"amount":50}),
            json!({"debit_move_id":[4,"Payment"],"credit_move_id":[2,"Invoice"],"amount":0}),
        ];
        let ar = aging_output(&[receivable], &partials, cutoff, false).unwrap();
        assert_eq!(ar["totals"], json!([0.0, 0.0, 75.0, 0.0, 0.0]));
        let ap = aging_output(&[payable], &partials, cutoff, true).unwrap();
        assert_eq!(ap["totals"], json!([0.0, 150.0, 0.0, 0.0, 0.0]));
    }

    #[tokio::test]
    async fn capped_report_returns_no_partial_totals() {
        let conn = mocked_connector(vec![Ok(json!(20_001))]);
        let result = report(
            &conn,
            &json!({"report_type":"trial_balance","company_id":1}),
        )
        .await
        .unwrap();
        assert_eq!(result["truncated"], true);
        assert!(result.get("total_debit").is_none());
        assert_eq!(conn.mocked_requests().len(), 1);
    }

    #[tokio::test]
    async fn version_nineteen_prefers_formatted_read_group() {
        let conn = mocked_connector(vec![
            Ok(json!({"server_version":"19.0"})),
            Ok(json!(1)),
            Ok(json!([{"account_id":[1,"Cash"],"debit:sum":100,"credit:sum":0,"__count":1}])),
        ]);
        conn.version().await.unwrap();
        let result = totals(&conn, &[], |_| true).await.unwrap().unwrap();
        assert_eq!(result[&1], [100_000_000, 0]);
        assert_eq!(
            conn.mocked_requests().last().unwrap().1,
            "formatted_read_group"
        );
    }

    #[tokio::test]
    async fn unsupported_aggregates_fall_back_to_bounded_community_rows() {
        let conn = mocked_connector(vec![
            Ok(json!({"server_version":"19.0"})),
            Ok(json!(1)),
            Err("Method unavailable".into()),
            Err("Method unavailable".into()),
            Ok(json!({"id":{},"account_id":{},"debit":{},"credit":{}})),
            Ok(json!([{"id":1,"account_id":[1,"Cash"],"debit":100,"credit":0}])),
        ]);
        conn.version().await.unwrap();
        let result = totals(&conn, &[], |_| true).await.unwrap().unwrap();
        assert_eq!(result[&1], [100_000_000, 0]);
        assert_eq!(conn.mocked_requests().last().unwrap().1, "search_read");
    }

    #[tokio::test]
    async fn legacy_read_group_returns_verified_totals() {
        let conn = mocked_connector(vec![
            Ok(json!(2)),
            Ok(
                json!([{"account_id":[1,"Cash"],"debit":100,"credit":0,"account_id_count":1},
                {"account_id":[2,"Equity"],"debit":0,"credit":100,"account_id_count":1}]),
            ),
            Ok(json!({"id":{},"name":{},"code":{},"account_type":{}})),
            Ok(
                json!([{"id":1,"name":"Cash","code":"100","account_type":"asset_cash"},
                {"id":2,"name":"Equity","code":"300","account_type":"equity"}]),
            ),
        ]);
        let result = report(
            &conn,
            &json!({"report_type":"trial_balance","company_id":1}),
        )
        .await
        .unwrap();
        assert_eq!(result["balanced"], true);
        assert_eq!(result["total_debit"], 100.0);
        let requests = conn.mocked_requests();
        assert_eq!(requests[1].0, LINE);
        assert_eq!(requests[1].1, "read_group");
        assert!(
            requests
                .iter()
                .all(|(model, _, _, _)| model == LINE || model == "account.account")
        );
    }
}
