//! Strict decoding shared by company and member reads.
use serde_json::Value;
pub(super) const ACL: &str = "odoo_record_unavailable";
pub(super) type Check<T> = Result<T, &'static str>;

pub(super) fn supported(version: &str, json2: bool) -> bool {
    matches!(
        (
            version
                .strip_prefix("saas~")
                .unwrap_or(version)
                .split('.')
                .next(),
            json2
        ),
        (Some("18"), false) | (Some("19"), _)
    )
}

pub(super) fn positive(v: &Value) -> Check<i64> {
    v.as_i64().filter(|id| *id > 0).ok_or(ACL)
}

pub(super) fn relation(v: &Value) -> Check<i64> {
    match v.as_array().map(Vec::as_slice) {
        Some([id, Value::String(_)]) => positive(id),
        _ => Err(ACL),
    }
}

pub(super) fn only(rows: &Value, id: i64) -> Check<Value> {
    match rows.as_array().map(Vec::as_slice) {
        Some([row]) if row["id"].as_i64() == Some(id) && id > 0 => Ok(row.clone()),
        _ => Err(ACL),
    }
}

pub(super) fn account(user: &Value, login: &str) -> Check<Vec<i64>> {
    if user["active"] != true || user["login"].as_str() != Some(login) {
        return Err(ACL);
    }
    let mut companies = Vec::new();
    for id in user["company_ids"].as_array().ok_or(ACL)? {
        let id = positive(id)?;
        if companies.contains(&id) {
            return Err(ACL);
        }
        companies.push(id);
    }
    if companies.is_empty() {
        return Err(ACL);
    }
    Ok(companies)
}

#[derive(PartialEq, Eq)]
pub(super) struct Assignment {
    pub(super) uid: i64,
    pub(super) company: i64,
    pub(super) kind: String,
    pub(super) write: String,
}

pub(super) fn assignment(record: &Value, model: &str, company: i64) -> Check<Assignment> {
    let kind = if model == "crm.lead" { "type" } else { "state" };
    if relation(&record["company_id"])? != company {
        return Err("odoo_company_mismatch");
    }
    let kind = match (model, record[kind].as_str()) {
        ("crm.lead", Some(kind @ ("lead" | "opportunity"))) => kind,
        ("sale.order", Some(kind @ ("draft" | "sent" | "sale" | "cancel"))) => kind,
        _ => return Err(ACL),
    };
    let write = record["write_date"].as_str().ok_or(ACL)?;
    chrono::NaiveDateTime::parse_from_str(write, "%Y-%m-%d %H:%M:%S").map_err(|_| ACL)?;
    Ok(Assignment {
        uid: relation(&record["user_id"])?,
        company,
        kind: kind.into(),
        write: write.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn record() -> Value {
        json!({"id":42,"company_id":[3,"Shared"],"user_id":[8,"Alex"],
            "write_date":"2026-12-17 11:12:13","type":"lead","state":"sale"})
    }
    #[test]
    fn supported_transports() {
        assert!(supported("18.0", false));
        assert!(!supported("18.0", true));
        assert!(supported("19.0+e", false));
        assert!(supported("19.0", true));
        for version in ["", "unknown", "17.0", "20.0", "190.0"] {
            assert!(!supported(version, false));
        }
    }
    #[test]
    fn lead_opportunity_and_sale_states() {
        for (model, kind) in [
            ("crm.lead", "lead"),
            ("crm.lead", "opportunity"),
            ("sale.order", "sale"),
        ] {
            let mut r = record();
            if model == "crm.lead" {
                r["type"] = json!(kind);
            }
            let a = assignment(&r, model, 3).unwrap();
            assert_eq!((a.uid, a.company, a.kind.as_str()), (8, 3, kind));
        }
        assert!(assignment(&record(), "project.task", 3).is_err());
        let mut quote = record();
        for state in ["draft", "sent", "sale", "cancel"] {
            quote["state"] = json!(state);
            assert_eq!(assignment(&quote, "sale.order", 3).unwrap().kind, state);
        }
        quote["state"] = json!("unknown");
        assert!(assignment(&quote, "sale.order", 3).is_err());
    }
    #[test]
    fn current_user_and_company_required() {
        let mut user = json!({"login":"alex","active":true,"company_ids":[6,3]});
        assert_eq!(account(&user, "alex"), Ok(vec![6, 3]));
        assert!(account(&user, "Alex").is_err());
        user["active"] = json!(false);
        assert!(account(&user, "alex").is_err());
        assert!(assignment(&record(), "crm.lead", 4).is_err());
    }
    #[test]
    fn no_acl_or_changed_row_denies() {
        for result in [
            json!([]),
            json!([record(), record()]),
            json!([{"id":43}]),
            Value::Null,
        ] {
            assert!(only(&result, 42).is_err());
        }
        assert_eq!(only(&json!([record()]), 42).unwrap(), record());
        for key in ["company_id", "user_id", "write_date", "type"] {
            let mut r = record();
            r.as_object_mut().unwrap().remove(key);
            assert!(assignment(&r, "crm.lead", 3).is_err());
        }
    }
    #[test]
    fn display_name_cannot_hide_reassignment() {
        let first = assignment(&record(), "crm.lead", 3).unwrap();
        let mut r = record();
        r["user_id"] = json!([9, "Alex"]);
        assert!(assignment(&r, "crm.lead", 3).unwrap() != first);
        for user in [
            json!(false),
            json!(0),
            json!([0, "Alex"]),
            json!(["8", "Alex"]),
            json!([8]),
            json!([8, "Alex", 9]),
        ] {
            r["user_id"] = user;
            assert!(assignment(&r, "crm.lead", 3).is_err());
        }
    }
}
