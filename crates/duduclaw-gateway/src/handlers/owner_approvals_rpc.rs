//! RM-028: JWT-only decisions by the live owner of an eligible bound card.
use super::{MethodHandler, UserContext, WsFrame};
use crate::approval::{ApprovalBroker, ApprovalId, ApprovalRecord,
    decision_digest_at, decision_service::{self, Decider, DecisionEnv}, owner_confirm};
use serde_json::{Value, json};
use std::path::Path;

const FORBIDDEN: &str = "沒有權限檢視或決定這張卡。";
const LOGIN: &str = "請登入後再確認自己的卡片。";

fn session(ctx: &UserContext) -> Result<(), String> {
    if ctx.user_id.is_empty() || ctx.user_id == "system" || ctx.member_key_id.is_some()
        || ctx.must_change_password { return Err(LOGIN.into()); }
    crate::google_personal::session_for(&ctx.user_id).map(|_| ()).map_err(|_| LOGIN.into())
}

fn fields(params: &Value, allowed: &[&str]) -> Result<(), String> {
    let object = params.as_object().ok_or("parameters must be an object")?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("unsupported owner confirmation parameter".into());
    }
    Ok(())
}

fn owned(home: &Path, rec: &ApprovalRecord, ctx: &UserContext) -> Option<owner_confirm::OwnerProof> {
    let proof = owner_confirm::eligible(home, rec)?;
    (proof.user_id() == ctx.user_id).then_some(proof)
}

/// Explicit, sanitized projection only. Never serialize execution bindings,
/// channel identities, source receipts, grants, or the unrestricted payload.
fn project(home: &Path, rec: &ApprovalRecord) -> Value {
    use owner_confirm::ledger::escape;
    let safe = |value: &Value| {
        let value = duduclaw_security::credential_protection::sanitize_output_value(value.clone());
        let text = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
        escape(&duduclaw_core::truncate_bytes(&text.replace(['\r', '\n'], " "), 2000))
    };
    let args = &rec.payload["arguments"];
    let mut display = json!({});
    match owner_confirm::category(rec) {
        Some(owner_confirm::Category::MailExternal | owner_confirm::Category::MailInternal) => {
            for key in ["account", "from", "to", "cc", "bcc", "subject", "body_preview", "attachments"] {
                if let Some(value) = args.get(key) { display[key] = json!(safe(value)); }
            }
            if let Some(body) = args["body"].as_str() {
                display["body_preview"] = json!(safe(&json!(crate::google_workspace::native_confirmation::body_preview(body))));
            }
        }
        Some(owner_confirm::Category::ChatOnBehalf) => {
            let value = crate::google_identity::chat_send::confirmation_display(rec);
            if let Some(fields) = value.as_object() {
                for (key, value) in fields { display[key] = json!(safe(value)); }
            }
        }
        Some(owner_confirm::Category::DriveWrite) => {
            display = crate::google_identity::drive_write::approval::confirmation_display(rec);
        }
        // Detailed Odoo labels/relations are projected by the follow-up card
        // package. Keep the gateway-created summary, never expose raw RPC data.
        _ => (),
    }
    json!({"id":rec.id.as_str(), "agent_id":safe(&json!(rec.agent_id)),
        "summary":safe(&json!(rec.summary)), "status":rec.status.as_str(),
        "expires_at":rec.deadline_rfc3339(), "display":display,
        "answer":rec.answer.as_ref().map(safe), "digest":decision_digest_at(home, rec)})
}

async fn run_inner(env: &DecisionEnv, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
    session(ctx)?;
    let live = crate::review_evidence::audience::fresh_dashboard_context(&env.home, ctx).map_err(|_| LOGIN)?;
    if live.must_change_password { return Err(LOGIN.into()); }
    match method {
        "me.approvals.list" => {
            fields(&params, &[])?;
            let rows = env.broker.list_pending(None).await?;
            let approvals: Vec<_> = rows.iter().filter(|rec| !rec.is_stale(chrono::Utc::now())
                && owned(&env.home, rec, &live).is_some()).map(|rec| project(&env.home, rec)).collect();
            Ok(json!({"approvals":approvals}))
        }
        "me.approvals.get" | "me.approvals.decide" => {
            fields(&params, if method == "me.approvals.get" { &["id"] }
                else { &["id", "approve", "expected_digest", "edit_note"] })?;
            let id = params["id"].as_str().filter(|id| !id.is_empty()).ok_or("id is required")?;
            let id = ApprovalId::from(id.to_owned());
            let rec = env.broker.get(&id).await?.ok_or(FORBIDDEN)?;
            let proof = owned(&env.home, &rec, &live).ok_or(FORBIDDEN)?;
            if method == "me.approvals.get" { return Ok(project(&env.home, &rec)); }
            let approve = params["approve"].as_bool().ok_or("approve must be a boolean")?;
            let digest = params.get("expected_digest").map(|v| v.as_str().ok_or("expected_digest must be text")).transpose()?;
            let note = params.get("edit_note").map(|v| v.as_str().ok_or("edit_note must be text")).transpose()?;
            let proof = proof.for_web_decision(&rec, &live, approve, digest, note)?;
            decision_service::decide(env, &id, approve, "", &Decider::Owner(proof)).await
                .map(|outcome| outcome.value).map_err(|e| e.dashboard_text())
        }
        _ => Err("unknown owner confirmation method".into()),
    }
}

async fn run(env: &DecisionEnv, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
    let id = params["id"].as_str().map(str::to_owned);
    let result = run_inner(env, method, params, ctx).await;
    if result.is_err() && method == "me.approvals.decide" {
        owner_confirm::audit::refused(&env.home, &ctx.user_id, id.as_deref()).await;
    }
    result
}

impl MethodHandler {
    pub(crate) async fn handle_owner_approvals_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(error) = session(ctx) {
            if method == "me.approvals.decide" {
                owner_confirm::audit::refused(&self.home_dir, &ctx.user_id, params["id"].as_str()).await;
            }
            return WsFrame::error_response("", &error);
        }
        let broker = match ApprovalBroker::open(&self.home_dir) {
            Ok(broker) => broker, Err(_) => return WsFrame::error_response("", "目前無法讀取確認卡片。"),
        };
        let env = DecisionEnv { home:self.home_dir.clone(), registry:Some(self.registry.clone()),
            broker, users:self.user_db.read().await.clone() };
        match run(&env, method, params, ctx).await {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => WsFrame::error_response("", &error),
        }
    }
}

#[cfg(test)]
#[path = "owner_approvals_rpc_tests.rs"]
mod tests;
