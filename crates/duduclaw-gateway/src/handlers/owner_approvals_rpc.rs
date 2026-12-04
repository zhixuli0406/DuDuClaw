//! RM-028: JWT-only decisions by the live owner of an eligible bound card.
use super::{MethodHandler, UserContext, WsFrame};
use crate::approval::{ApprovalBroker, ApprovalId, ApprovalRecord,
    decision_service::{self, Decider, DecisionEnv}, owner_confirm};
use serde_json::{Value, json};
use std::path::Path;
#[cfg(test)]
use crate::approval::decision_digest_at;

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

async fn project_card(home: &Path, rec: &ApprovalRecord, owner: &str) -> Value {
    let mut card = owner_confirm::card::project(home, rec);
    card["standing_offer"] = crate::approval::standing_send::ui::offer(home, rec, owner).await.unwrap_or(Value::Null);
    crate::approval::masked_approval_value(&card)
}

async fn run_inner(env: &DecisionEnv, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
    session(ctx)?;
    let live = crate::review_evidence::audience::fresh_dashboard_context(&env.home, ctx).map_err(|_| LOGIN)?;
    if live.must_change_password { return Err(LOGIN.into()); }
    match method {
        "me.approvals.list" => {
            fields(&params, &[])?;
            let rows = env.broker.list_pending(None).await?;
            let mut approvals = Vec::new();
            for rec in rows.iter().filter(|rec| !rec.is_stale(chrono::Utc::now()) && owned(&env.home, rec, &live).is_some()) {
                approvals.push(project_card(&env.home, rec, &live.user_id).await);
            }
            Ok(json!({"approvals":approvals}))
        }
        "me.approvals.get" | "me.approvals.decide" => {
            fields(&params, if method == "me.approvals.get" { &["id"] }
                else { &["id", "approve", "expected_digest", "edit_note", "standing"] })?;
            let id = params["id"].as_str().filter(|id| !id.is_empty()).ok_or("id is required")?;
            let id = ApprovalId::from(id.to_owned());
            let rec = env.broker.get(&id).await?.ok_or(FORBIDDEN)?;
            if method == "me.approvals.get" {
                owned(&env.home, &rec, &live).ok_or(FORBIDDEN)?;
                return Ok(project_card(&env.home, &rec, &live.user_id).await);
            }
            let approve = params["approve"].as_bool().ok_or("approve must be a boolean")?;
            let digest = params.get("expected_digest").map(|v| v.as_str().ok_or("expected_digest must be text")).transpose()?;
            owner_confirm::ledger::required_web_digest(digest)?;
            let proof = owned(&env.home, &rec, &live).ok_or(FORBIDDEN)?;
            let note = params.get("edit_note").map(|v| v.as_str().ok_or("edit_note must be text")).transpose()?;
            let proof = proof.for_web_decision(&rec, &live, approve, digest, note)?;
            let by = Decider::Owner(proof);
            let decision = decision_service::decide(env, &id, approve, "", &by);
            let result = if let Some(standing) = params.get("standing") {
                if !approve || note.is_some() { return Err("standing requires approval without edit_note".into()); }
                let grant = crate::approval::standing_send::issuance::prepare(&env.home, &rec, &live.user_id, standing.clone()).await?;
                crate::approval::standing_send::issuance::SAMPLE_GRANT.scope(grant, decision).await
            } else { decision.await };
            result.map(|outcome| outcome.value).map_err(|e| e.dashboard_text())
        }
        _ => Err("unknown owner confirmation method".into()),
    }
}

pub(super) async fn run(env: &DecisionEnv, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
    let id = params["id"].as_str().map(str::to_owned);
    let result = run_inner(env, method, params, ctx).await;
    if result.is_err() && method == "me.approvals.decide" {
        owner_confirm::audit::refused(&env.home, &ctx.user_id, id.as_deref()).await;
    }
    result
}

pub(super) fn coded_error(code: &str, message: &str) -> WsFrame {
    WsFrame::Response { id:String::new(), ok:false, payload:None,
        error:Some(json!({"code":code, "message":message})) }
}

fn refusal_frame(message: &str) -> WsFrame {
    let code = match message {
        LOGIN => "login_required",
        FORBIDDEN | "沒有權限決定這張卡，或確認資格已變更。" => "permission_denied",
        "approval digest mismatch; refetch the approval before deciding" => "digest_mismatch",
        _ => return WsFrame::error_response("", message),
    };
    coded_error(code, message)
}

impl MethodHandler {
    pub(crate) async fn handle_owner_approvals_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(error) = session(ctx) {
            if method == "me.approvals.decide" {
                owner_confirm::audit::refused(&self.home_dir, &ctx.user_id, params["id"].as_str()).await;
            }
            return refusal_frame(&error);
        }
        let broker = match ApprovalBroker::open(&self.home_dir) {
            Ok(broker) => broker, Err(_) => return WsFrame::error_response("", "目前無法讀取確認卡片。"),
        };
        let env = DecisionEnv { home:self.home_dir.clone(), registry:Some(self.registry.clone()),
            broker, users:self.user_db.read().await.clone() };
        match run(&env, method, params, ctx).await {
            Ok(value) => WsFrame::ok_response("", crate::approval::masked_approval_value(&value)),
            Err(error) => refusal_frame(&error),
        }
    }
}

#[cfg(test)]
#[path = "owner_approvals_rpc_tests.rs"]
mod tests;
