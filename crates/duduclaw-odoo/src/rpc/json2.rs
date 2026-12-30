//! Odoo 19 JSON-2 transport. Callers still own account and model policy.

use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{PERSONAL_ACCESS_ERROR_PREFIX, PERSONAL_ACCESS_ERRORS, RpcFailure, read_json};

pub const PROTOCOL: &str = "json2";
pub const READ_ONLY: &str = "Odoo JSON-2 does not support this method for the selected tool";
pub const AUTH_DENIED: &str = "Odoo JSON-2 authentication denied (HTTP 401)";
pub const ACL_DENIED: &str = "Odoo JSON-2 access denied (HTTP 403)";
pub const LOGIN_MISMATCH: &str = "Odoo JSON-2 key does not belong to the configured login";

/// Preserve stored legacy fingerprints. Bind a JSON-2 verification to its transport.
pub fn server_fingerprint(url: &str, db: &str, json2: bool) -> String {
    let prefix = if json2 { "json2-" } else { "" };
    format!(
        "{prefix}{:x}",
        Sha256::digest(format!("{prefix}{url}|{db}").as_bytes())
    )
}

pub fn fingerprint_uses_json2(fingerprint: &str) -> bool {
    fingerprint
        .split_once('-')
        .is_some_and(|(protocol, _)| protocol == PROTOCOL)
}

pub fn validate_connection(
    url: &str,
    db: &str,
    login: &str,
    auth_method: &str,
) -> Result<(), String> {
    validate_destination(url, db)?;
    if auth_method != "api_key" || !valid_login(login) {
        return Err("Odoo JSON-2 requires an API key and the Odoo login that owns it".into());
    }
    Ok(())
}

pub fn validate_destination(url: &str, db: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid Odoo JSON-2 server URL")?;
    if url != url.trim()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !crate::url_guard::is_valid_odoo_db(db)
    {
        return Err("Invalid Odoo JSON-2 server URL or database".into());
    }
    Ok(())
}

fn valid_login(login: &str) -> bool {
    !login.is_empty() && login == login.trim() && !login.chars().any(char::is_control)
}

struct Signature {
    positional: &'static [&'static str],
    optional: &'static [&'static str],
    accepts: fn(&Value) -> bool,
}

fn rows(result: &Value) -> bool {
    result.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            row.get("id")
                .and_then(Value::as_i64)
                .is_some_and(|id| id > 0)
        })
    })
}

fn ids(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|ids| ids.iter().all(|id| id.as_i64().is_some_and(|id| id > 0)))
}

fn signature(method: &str) -> Option<Signature> {
    let (positional, optional, accepts): (&[_], &[_], fn(&Value) -> bool) = match method {
        "search" => (&["domain"], &["offset", "limit", "order"], ids),
        "search_count" => (&["domain"], &["limit"], |v| {
            v.as_i64().is_some_and(|n| n >= 0)
        }),
        "search_read" => (&["domain", "fields"], &["offset", "limit", "order"], rows),
        "read" => (&["ids", "fields"], &["load"], rows),
        "fields_get" => (&["allfields"], &["attributes"], Value::is_object),
        "has_access" => (&["ids", "operation"], &[], Value::is_boolean),
        _ => return None,
    };
    Some(Signature {
        positional,
        optional,
        accepts,
    })
}

pub fn supports_method(method: &str) -> bool {
    signature(method).is_some()
}

fn parameters(signature: &Signature, args: Vec<Value>, kwargs: Value) -> Result<Value, String> {
    let invalid = "Invalid arguments for Odoo JSON-2 method";
    let mut body = match kwargs {
        Value::Object(body) => body,
        _ => return Err(invalid.into()),
    };
    if args.len() > signature.positional.len()
        || body.keys().any(|name| {
            name != "context"
                && !signature.positional.contains(&name.as_str())
                && !signature.optional.contains(&name.as_str())
        })
    {
        return Err(invalid.into());
    }
    for (&name, value) in signature.positional.iter().zip(args) {
        if body.insert(name.into(), value).is_some() {
            return Err(invalid.into());
        }
    }
    if body.get("ids").is_some_and(|value| !ids(value))
        || body.get("domain").is_some_and(|value| !value.is_array())
        || body.get("context").is_some_and(|value| !value.is_object())
    {
        return Err(invalid.into());
    }
    Ok(Value::Object(body))
}

fn accounting_signature(model: &str, method: &str) -> Option<Signature> {
    let (positional, optional, accepts): (&[_], &[_], fn(&Value) -> bool) = match (model, method) {
        ("account.move" | "account.payment" | "account.payment.register" | "ir.attachment", "create") =>
            (&["vals_list"], &[], |v| v.as_i64().is_some_and(|id| id > 0) || ids(v)),
        ("account.move", "write") => (&["ids", "vals"], &[], Value::is_boolean),
        ("account.move" | "account.payment", "action_post" | "action_confirm" | "action_validate")
        | ("account.move", "button_draft" | "button_cancel")
        | ("account.payment", "action_draft" | "action_cancel")
        | ("account.payment.register", "action_create_payments")
        | ("account.move.line", "reconcile" | "remove_move_reconcile") =>
            (&["ids"], &[], action_result),
        ("account.move", "js_assign_outstanding_line") => (&["ids", "line_id"], &[], action_result),
        ("account.move", "js_remove_outstanding_partial") => (&["ids", "partial_id"], &[], action_result),
        ("account.move.line", "read_group") =>
            (&["domain", "fields", "groupby"], &["offset", "limit", "orderby", "lazy"], Value::is_array),
        ("account.move.line", "formatted_read_group") =>
            (&["domain", "groupby", "aggregates"], &["having", "offset", "limit", "order"], Value::is_array),
        _ => return None,
    };
    Some(Signature { positional, optional, accepts })
}

fn action_result(value: &Value) -> bool {
    value.is_null() || value.is_boolean() || value.is_object() || value.is_array()
}

pub fn supports_accounting_method(model: &str, method: &str) -> bool {
    accounting_signature(model, method).is_some()
}

fn failure(message: impl Into<String>) -> RpcFailure {
    RpcFailure {
        message: message.into(),
        retryable: false,
    }
}

fn transport(error: reqwest::Error) -> RpcFailure {
    RpcFailure {
        message: "Odoo JSON-2 HTTP transport error".into(),
        retryable: error.is_timeout() || error.is_connect(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn post(
    http: &reqwest::Client,
    url: &str,
    db: &str,
    key: &str,
    model: &str,
    method: &str,
    payload: Value,
) -> Result<Value, RpcFailure> {
    // Model/method are path segments, and the method comes from a closed allowlist.
    if !model.split('.').all(crate::schema::valid_field_name)
        || !crate::schema::valid_model_name(model)
    {
        return Err(failure("Invalid Odoo JSON-2 model name"));
    }
    if key.is_empty() || key.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(failure("Invalid Odoo JSON-2 API key"));
    }
    let mut authorization = HeaderValue::from_str(&format!("Bearer {key}"))
        .map_err(|_| failure("Invalid Odoo JSON-2 API key"))?;
    authorization.set_sensitive(true);
    let url = url.trim_end_matches('/');
    let response = http
        .post(format!("{url}/json/2/{model}/{method}"))
        .header(AUTHORIZATION, authorization)
        .header("X-Odoo-Database", db)
        .json(&payload)
        .send()
        .await
        .map_err(transport)?;
    let status = response.status();
    match status.as_u16() {
        200 => read_json(response).await,
        // Error bodies can contain the submitted values, debug traces and credentials.
        401 => Err(failure(AUTH_DENIED)),
        403 if PERSONAL_ACCESS_ERRORS
            .try_with(|enabled| *enabled)
            .unwrap_or(false) =>
        {
            Err(failure(format!(
                "{PERSONAL_ACCESS_ERROR_PREFIX}{ACL_DENIED}"
            )))
        }
        403 => Err(failure(ACL_DENIED)),
        404 => Err(failure(
            "Odoo JSON-2 route, database, or ORM method unavailable (HTTP 404)",
        )),
        422 => Err(failure(
            "Odoo JSON-2 rejected the ORM parameters (HTTP 422)",
        )),
        code => Err(RpcFailure {
            message: format!("Odoo JSON-2 returned HTTP {code}"),
            retryable: super::retryable_http_status(status),
        }),
    }
}

/// The API key chooses the UID. Confirm the configured login using only the
/// current user's self-readable fields, with authority checked before each call.
pub async fn identity(
    http: &reqwest::Client,
    url: &str,
    db: &str,
    login: &str,
    key: &str,
    check: impl Fn() -> Result<(), String>,
) -> Result<(i64, String), RpcFailure> {
    if !valid_login(login) {
        return Err(failure("Invalid Odoo JSON-2 login"));
    }
    check().map_err(failure)?;
    let context = post(http, url, db, key, "res.users", "context_get", json!({})).await?;
    let invalid = || failure("Invalid Odoo JSON-2 identity response");
    let uid = context
        .get("uid")
        .and_then(Value::as_i64)
        .filter(|uid| *uid > 0)
        .ok_or_else(invalid)?;
    check().map_err(failure)?;
    let result = post(
        http,
        url,
        db,
        key,
        "res.users",
        "read",
        json!({"ids":[uid], "fields":["login","name"]}),
    )
    .await?;
    let row = result
        .as_array()
        .filter(|rows| rows.len() == 1)
        .and_then(|rows| rows.first())
        .filter(|row| row["id"].as_i64() == Some(uid))
        .ok_or_else(invalid)?;
    if row.get("login").and_then(Value::as_str) != Some(login) {
        return Err(failure(LOGIN_MISMATCH));
    }
    let name = row
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| {
            !name.is_empty()
                && name == &name.trim()
                && name.chars().count() <= 512
                && !name.chars().any(char::is_control)
                && !name.contains(key)
                && !login.contains(key)
        })
        .ok_or_else(invalid)?;
    check().map_err(failure)?;
    Ok((uid, name.to_owned()))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute(
    http: &reqwest::Client,
    url: &str,
    db: &str,
    key: &str,
    model: &str,
    method: &str,
    args: Vec<Value>,
    kwargs: Value,
) -> Result<Value, String> {
    let signature = signature(method).or_else(|| accounting_signature(model, method)).ok_or(READ_ONLY)?;
    let mut body = parameters(&signature, args, kwargs)?;
    if method == "create" && body["vals_list"].is_object() {
        body["vals_list"] = json!([body["vals_list"].take()]);
    }
    if method == "create" && !body["vals_list"].as_array()
        .is_some_and(|rows| !rows.is_empty() && rows.iter().all(Value::is_object)) {
        return Err("Expected Odoo JSON-2 create values".into());
    }
    if method == "write" && !body["vals"].is_object() {
        return Err("Expected Odoo JSON-2 write values".into());
    }
    let result = post(http, url, db, key, model, method, body)
        .await
        .map_err(|err| err.message)?;
    if !(signature.accepts)(&result) {
        return Err("Unexpected Odoo JSON-2 response type".into());
    }
    Ok(result)
}

pub(crate) async fn version(http: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = http
        .get(format!("{}/web/version", url.trim_end_matches('/')))
        .send()
        .await
        .map_err(|error| transport(error).message)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("Odoo JSON-2 version endpoint unavailable".into());
    }
    let data = read_json(response).await.map_err(|err| err.message)?;
    let version = data
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    Ok(json!({"server_version": crate::schema::safe_version(version)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_parameters_keep_record_ids_domains_and_projections_distinct() {
        let params = |method, args, kwargs| parameters(&signature(method).unwrap(), args, kwargs);
        assert_eq!(
            params("search_count", vec![json!([])], json!({"limit":2})).unwrap(),
            json!({"domain":[], "limit":2})
        );
        assert_eq!(
            params("read", vec![json!([42]), json!(["name"])], json!({})).unwrap(),
            json!({"ids":[42], "fields":["name"]})
        );
        assert_eq!(
            params(
                "fields_get",
                vec![json!([])],
                json!({"attributes":["type"]})
            )
            .unwrap(),
            json!({"allfields":[], "attributes":["type"]})
        );
        assert!(params("read", vec![json!([1])], json!({"ids":[2]})).is_err());
        assert!(params("search_read", vec![], json!({"__method__":"write"})).is_err());
        assert!(params("search", vec![], json!({"ids":[2]})).is_err());
        assert!(params("read", vec![json!([-1])], json!({})).is_err());
        for method in [
            "create",
            "write",
            "unlink",
            "action_post",
            "message_post",
            "../search",
        ] {
            assert!(!supports_method(method));
        }
    }
}

#[cfg(test)]
#[test]
fn supported_protocols_and_fingerprint_vectors_remain_stable() {
    use super::Protocol;
    for spelling in ["jsonrpc", "JSONRPC", "JsonRpc"] {
        assert_eq!(spelling.parse::<Protocol>(), Ok(Protocol::JsonRpc));
    }
    for spelling in ["json2", "JSON2", "Json2"] {
        assert_eq!(spelling.parse::<Protocol>(), Ok(Protocol::Json2));
    }
    for unknown in ["", "json-2", "xmlrpc", "soap"] {
        assert!(unknown.parse::<Protocol>().is_err());
    }
    let url = "https://fixture.example/odoo";
    let legacy = server_fingerprint(url, "fixture_db", false);
    let json2 = server_fingerprint(url, "fixture_db", true);
    assert_eq!(
        legacy,
        "68b9fcb5c087a1a54ab272b65c812fd208f7d4869242ef6bd14ea2e4acb24d2d"
    );
    assert_eq!(
        json2,
        "json2-1ab6347aece703ec24ea541526ecba13ffd35ad753e089defc7b03cb4003aca4"
    );
    assert!(!fingerprint_uses_json2(&legacy));
    assert!(fingerprint_uses_json2(&json2));
    assert!(validate_connection(url, "fixture_db", " accountant ", "api_key").is_err());
}
