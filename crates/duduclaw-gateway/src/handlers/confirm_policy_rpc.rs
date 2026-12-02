//! RM-028 P14: Admin session settings with acknowledged widening and durable CAS.
use super::{config_commit, MethodHandler, UserContext, UserDb, UserRole, WsFrame};
use crate::approval::{confirm_policy::{self, ConfirmMode, ConfirmPolicy}, owner_confirm::Category};
use duduclaw_security::audit::{AuditEvent, Severity};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

const LOGIN: &str = "請使用管理員帳號登入儀表板後，再設定確認方式。";
const UNREADABLE: &str = "目前無法讀取設定，請先修復設定檔再儲存。";
const INVALID: &str = "確認方式設定包含不支援的欄位或格式。";
const CATEGORIES: [Category; 7] = [Category::MailExternal, Category::MailInternal,
    Category::ChatOnBehalf, Category::OdooMessage, Category::ExternalApi,
    Category::Delete, Category::Purchase];

pub(super) fn minimum_role(method: &str) -> Option<UserRole> {
    match method {
        "approvals.confirm_policy.get" | "approvals.confirm_policy.set" => Some(UserRole::Admin),
        _ => None,
    }
}

fn require_session(ctx: &UserContext) -> Result<(), String> {
    if ctx.user_id.is_empty() || ctx.user_id == "system" || ctx.member_key_id.is_some()
        || ctx.role != UserRole::Admin || ctx.must_change_password {
        return Err(LOGIN.into());
    }
    crate::google_personal::session_for(&ctx.user_id).map_err(|_| LOGIN)?;
    Ok(())
}

fn require_live(db: &UserDb, ctx: &UserContext) -> Result<(), String> {
    let live = db.live_user_context(&ctx.user_id).map_err(|_| LOGIN)?.ok_or(LOGIN)?;
    if live.role != UserRole::Admin || live.must_change_password
        || live.credential_epoch != ctx.credential_epoch { return Err(LOGIN.into()); }
    Ok(())
}

fn read(home: &Path) -> Result<(String, toml::Table), String> {
    let text = std::fs::read_to_string(home.join("config.toml")).map_err(|_| UNREADABLE)?;
    let table = text.parse().map_err(|_| UNREADABLE)?;
    Ok((text, table))
}

// Compare configured authority, even if a legacy switch currently masks it.
fn configured(cfg: &ConfirmPolicy, agent: &str, category: Category) -> ConfirmMode {
    cfg.agents.get(agent).and_then(|p| p.get(category))
        .or_else(|| cfg.company.get(category)).unwrap_or(ConfirmMode::Approver)
}

fn settings(cfg: &ConfirmPolicy) -> Value {
    let mut company = serde_json::to_value(&cfg.company).expect("policy serialization");
    for mode in company.as_object_mut().expect("company object").values_mut() {
        if mode.is_null() { *mode = json!("approver"); }
    }
    company["agents"] = json!(cfg.agents.iter().map(|(id, policy)| {
        let mut value = serde_json::to_value(policy).expect("policy serialization");
        value.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        (id.clone(), value)
    }).collect::<serde_json::Map<String, Value>>());
    company["internal_domains"] = json!(cfg.internal_domains);
    if let Some(ack) = &cfg.loosened_ack { company["loosened_ack"] = json!(ack); }
    company
}

fn effective(cfg: &ConfirmPolicy) -> Value {
    let mut result = settings(cfg);
    for (key, category) in ["mail_external", "mail_internal", "chat_on_behalf", "odoo_message",
        "external_api", "delete", "purchase"].into_iter().zip(CATEGORIES) {
        result[key] = json!(cfg.mode("", category));
        for id in cfg.agents.keys() { result["agents"][id][key] = json!(cfg.mode(id, category)); }
    }
    result
}

fn get(home: &Path) -> Value {
    let snapshot = read(home);
    let hash = snapshot.as_ref().ok().map(|(text, _)| config_commit::content_hash(text));
    let parsed = snapshot.as_ref().ok().and_then(|(_, table)| confirm_policy::parse_root(table).ok());
    let readable = parsed.is_some();
    let cfg = parsed.unwrap_or_else(ConfirmPolicy::closed);
    json!({"readable": readable, "hash": hash, "policy": settings(&cfg),
        "effective": effective(&cfg), "mail_requester_approval": cfg.mail_enabled,
        "forbid_self_approval": cfg.forbid_self_approval,
        "fixed_categories": ["external_api", "delete", "purchase"]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetRequest {
    expected_hash: String,
    policy: Value,
    acknowledge_risk: Option<bool>,
}

fn request(params: Value) -> Result<SetRequest, String> {
    fn has_null(value: &Value) -> bool {
        match value {
            Value::Null => true,
            Value::Object(fields) => fields.values().any(has_null),
            Value::Array(items) => items.iter().any(has_null),
            _ => false,
        }
    }
    if has_null(&params) { return Err(INVALID.into()); }
    let req: SetRequest = serde_json::from_value(params).map_err(|_| INVALID)?;
    if !req.policy.is_object() || req.policy.get("loosened_ack").is_some() {
        return Err(INVALID.into());
    }
    Ok(req)
}

fn loosens(before: &ConfirmPolicy, after: &ConfirmPolicy) -> bool {
    let agents = std::iter::once("").chain(before.agents.keys().map(String::as_str))
        .chain(after.agents.keys().map(String::as_str));
    for agent in agents {
        let widens = |old, new| configured(before, agent, old) == ConfirmMode::Approver
            && configured(after, agent, new) == ConfirmMode::Owner;
        if CATEGORIES.into_iter().any(|category| widens(category, category)) { return true; }
        // Domain edits may move recipients between categories without editing a row.
        for domain in before.internal_domains.iter().chain(&after.internal_domains) {
            let old = if before.internal_domains.contains(domain) { Category::MailInternal } else { Category::MailExternal };
            let new = if after.internal_domains.contains(domain) { Category::MailInternal } else { Category::MailExternal };
            if widens(old, new) { return true; }
        }
    }
    false
}

fn set(home: &Path, db: &UserDb, ctx: &UserContext, req: SetRequest) -> Result<Value, String> {
    require_live(db, ctx)?;
    let (text, mut table) = read(home)?;
    if config_commit::content_hash(&text) != req.expected_hash {
        return Err("設定已變更，請重新整理後再試。".into());
    }
    // Valid TOML with an invalid policy can be repaired. Its effective baseline
    // is all approver, so restoring any owner row requires a new acknowledgement.
    let before = confirm_policy::parse_root(&table).unwrap_or_else(|_| ConfirmPolicy::closed());
    let value = toml::Value::try_from(&req.policy).map_err(|_| INVALID)?;
    let mut after = confirm_policy::parse(Some(&value)).map_err(|_| INVALID)?;
    let loosened = loosens(&before, &after);
    if loosened && req.acknowledge_risk != Some(true) {
        return Err("改成本人確認前，請確認已了解風險。".into());
    }
    after.loosened_ack = if loosened {
        Some(confirm_policy::LoosenedAck { by: ctx.user_id.clone(), at: chrono::Utc::now().to_rfc3339() })
    } else { before.loosened_ack.clone() };
    let mut policy = settings(&after);
    if after.loosened_ack.is_none() { policy.as_object_mut().unwrap().remove("loosened_ack"); }
    let value = toml::Value::try_from(&policy).map_err(|_| INVALID)?;
    config_commit::table_at_mut(&mut table, &["approval"])?.insert("confirm_policy".into(), value);
    let expected = confirm_policy::parse_root(&table).map_err(|_| INVALID)?;
    let mut event = AuditEvent::new("approval_confirm_policy_changed", "dashboard", Severity::Warning,
        json!({"phase": "intent", "change_id": uuid::Uuid::new_v4().to_string(),
            "by": ctx.user_id, "before": settings(&before), "after": settings(&expected),
            "acknowledged": req.acknowledge_risk == Some(true)}));
    let mut intent_written = false;
    let published = config_commit::commit_confirm_policy_table(home, &req.expected_hash, &table, |artifact| {
        require_live(db, ctx)?;
        if confirm_policy::parse_root(artifact).map_err(|_| INVALID)? != expected { return Err(INVALID.into()); }
        // Audit must be durable before publication. Never audit raw config/secrets.
        duduclaw_security::audit::try_append_audit_event(home, &event)
            .map_err(|_| "稽核紀錄寫入失敗，設定未儲存。")?;
        intent_written = true;
        Ok(())
    });
    let saved_hash = match published {
        Ok(hash) => hash,
        Err(error) => {
            // A rename may precede a durability error. Reconcile the artifact.
            if intent_written {
                event.details["phase"] = json!(if read(home).is_ok_and(|(_, actual)| actual == table) {
                    "committed_unconfirmed"
                } else { "aborted" });
                let _ = duduclaw_security::audit::try_append_audit_event(home, &event);
            }
            return Err(error);
        }
    };
    event.details["phase"] = json!("committed");
    duduclaw_security::audit::try_append_audit_event(home, &event)
        .map_err(|_| "設定已儲存，但稽核紀錄寫入失敗，請重新整理並聯絡管理員。")?;
    crate::security_autopilot::emit_config_changed();
    Ok(json!({"success": true, "hash": saved_hash}))
}

impl MethodHandler {
    pub(crate) async fn handle_confirm_policy_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(error) = require_session(ctx) { return WsFrame::error_response("", &error); }
        let req = match method {
            "approvals.confirm_policy.get" if params.as_object().is_some_and(|p| p.is_empty()) => None,
            "approvals.confirm_policy.set" => match request(params) {
                Ok(req) => Some(req), Err(error) => return WsFrame::error_response("", &error),
            },
            _ => return WsFrame::error_response("", INVALID),
        };
        let Some(db) = self.user_db.read().await.clone() else { return WsFrame::error_response("", LOGIN); };
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        match tokio::task::spawn_blocking(move || {
            require_live(&db, &ctx)?;
            match req { None => Ok(get(&home)), Some(req) => set(&home, &db, &ctx, req) }
        }).await {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(error)) => WsFrame::error_response("", &error),
            Err(_) => WsFrame::error_response("", UNREADABLE),
        }
    }
}

#[cfg(test)]
#[path = "confirm_policy_rpc_tests.rs"]
mod tests;
