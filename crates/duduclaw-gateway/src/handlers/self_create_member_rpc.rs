//! RM-216: browser-only member reads, creation and self-created AI deletion.
use super::*;
use crate::company_templates as company;
use crate::member_self_create::{create, policy, settings::Settings};
use duduclaw_auth::UserStatus;
use duduclaw_core::agent_seats::AgentSeat;

pub(super) const METHODS: &[&str] = &[
    "me.self_create.status", "me.self_create.templates", "me.self_create.create", "me.self_create.list",
    "me.self_create.delete",
];

pub(super) fn owns(method: &str) -> bool {
    method.split('.').take(2).eq(["me", "self_create"])
}

fn refusal(code: &str) -> WsFrame {
    if crate::model_tier::save::SaveRefusal::decode(code).is_some() { return WsFrame::error_response("", code); }
    let code = match code {
        "self_create_confirm_required" => "self_create_confirm_required",
        "self_create_delete_pending" => "self_create_delete_pending",
        other => create::public_error(other),
    };
    let message = match code {
        "self_create_browser_only" => "請登入儀表板後操作。",
        "self_create_protected_mode" => super::isolation_employee_rpc::DIRECT_CREATE_REFUSED,
        "self_create_ineligible" => "目前帳號無法使用成員自建 AI 功能。",
        "self_create_confirm_required" => "請確認要刪除這位自建 AI 員工。",
        "self_create_delete_pending" => "AI 已刪除，後續清理尚未完成，請聯絡管理員。",
        "self_create_disabled" => "管理員尚未開啟成員自建 AI 功能。",
        "self_create_rate_limited" => "建立嘗試次數已達上限，請一小時後再試。",
        "self_create_name_invalid" => "請輸入 1 至 64 字的名稱，且不可包含控制字元或不安全的指令。",
        "self_create_template_unavailable" => "此範本目前無法使用，請重新選擇。",
        "self_create_template_changed" => "範本已變更或暫停開放，請重新載入。",
        "self_create_avatar_exists" => "你已經有 AI 分身。",
        "self_create_member_limit" => "你建立的 AI 員工已達上限，請先刪除一位或聯絡管理員。",
        "self_create_company_full" => "公司 AI 員工名額已滿，請聯絡管理員。",
        "self_create_tools_unbounded" | "self_create_policy_violation" => "此範本無法安全建立，請聯絡管理員。",
        _ => "目前無法完成操作，請稍後再試。",
    };
    let mut error = json!({"code": code, "message": message});
    if code == "self_create_protected_mode" {
        error["alternative"] = json!(super::isolation_employee_rpc::PERSONAL_EMPLOYEE_REQUEST);
    }
    WsFrame::Response { id: String::new(), ok: false, payload: None, error: Some(error) }
}

/// Protected-mode status intentionally does not read ordinary-mode quotas.
pub(super) fn protected_mode_response(method: &str, protected: bool) -> Option<WsFrame> {
    if !protected { return None; }
    Some(if method == "me.self_create.status" {
        WsFrame::ok_response("", json!({"available": false, "reason": "self_create_protected_mode",
            "alternative": super::isolation_employee_rpc::PERSONAL_EMPLOYEE_REQUEST,
            "limit": 0, "used": 0, "remaining": 0, "company_seats_full": false}))
    } else { refusal("self_create_protected_mode") })
}

/// Only reviewed metadata leaves this function. No source documents, tool names,
/// opening actor or other members' identities are serialized.
fn template_summary(template: &company::CompanyTemplate,
    opening: &duduclaw_auth::self_create::TemplateOpening, settings: &Settings) -> Option<Value> {
    if opening.revision <= 0 || template.revision != opening.revision as u64 { return None; }
    let assessment = policy::assess(template, &opening.kept_permissions);
    if !assessment.eligible { return None; }
    let context = policy::PolicyContext { template, opening_revision: opening.revision,
        kept_permissions: &opening.kept_permissions, agent_name: "sc-preview", display_name: "Preview",
        reports_to: None, account_pool: &settings.account_pool,
        monthly_limit_cents: policy::DEFAULT_MONTHLY_LIMIT_CENTS };
    let narrowed = policy::apply(template.agent_toml.parse().ok()?, &context).ok()?;
    let capabilities = narrowed.get("capabilities")?.as_table()?;
    let count = |key| capabilities.get(key).and_then(toml::Value::as_array).map_or(0, Vec::len);
    Some(json!({"template_id": format!("company:{}", template.id), "revision": template.revision,
        "name": template.name, "description": template.description,
        "skills": template.skills.keys().collect::<Vec<_>>(),
        "tools_summary": {"allowed_count": count("allowed_tools"), "denied_count": count("denied_tools")},
        "disabled": assessment.forced_off}))
}

impl MethodHandler {
    pub(crate) async fn handle_self_create_member(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        // G11 first, even for direct internal invocations that bypass dispatch.
        if let Err(code) = create::require_browser(ctx) { return refusal(code); }
        if !METHODS.contains(&method) { return refusal("self_create_ineligible"); }
        // Creation owns the complete ordered G11-G16 sequence, attempts and audit.
        // Never add a second writer, charge an attempt twice or audit pre-G13 failures.
        if method == "me.self_create.create" {
            return match self.create_member_employee(&params, ctx).await {
                Ok(value) => WsFrame::ok_response("", value),
                Err(code) if code == "enterprise_edition_required" => gates::enterprise_only_reject_frame(),
                Err(code) => refusal(&code),
            };
        }
        if self.resolve_edition_profile().await.is_personal() { return gates::enterprise_only_reject_frame(); }
        if let Some(frame) = protected_mode_response(method, crate::runtime_readiness::isolation_active()) {
            return frame;
        }
        if method == "me.self_create.delete" {
            return self.self_create_member_delete(&params, ctx).await;
        }
        match self.self_create_member_read(method, ctx).await {
            Ok(value) => WsFrame::ok_response("", value),
            Err(code) => refusal(&code),
        }
    }

    async fn self_create_member_delete(&self, params: &Value, ctx: &UserContext) -> WsFrame {
        // Disabled is valid for deletion; missing/unreadable policy is not.
        if !Settings::read(self.home_dir()).valid { return refusal("self_create_retry"); }
        let Some(db) = self.user_db().await else { return refusal("self_create_ineligible"); };
        // Repeated authoritatively in the IMMEDIATE publication transaction.
        if !matches!(db.get_user(&ctx.user_id), Ok(Some(user))
            if user.status == UserStatus::Active && !user.must_change_password
                && matches!(user.role, UserRole::Employee | UserRole::Manager)
                && user.credential_epoch == ctx.credential_epoch) {
            return refusal("self_create_ineligible");
        }
        if params.get("confirm").and_then(Value::as_bool) != Some(true) {
            return refusal("self_create_confirm_required");
        }
        let Some(agent) = params.get("agent_name").and_then(Value::as_str).filter(|id| is_valid_agent_id(id)) else {
            return refusal("self_create_ineligible");
        };
        let admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(_) => return refusal("self_create_retry"),
        };
        // Neither settings.enabled nor template opening affects existing AIs.
        let result = self.remove_self_created_under(agent, ctx, false, &db, &admission).await;
        if let WsFrame::Response { ok: true, payload, .. } = &result {
            let mut response = json!({"deleted": true});
            if payload.as_ref().and_then(|value| value.get("warning")).is_some() {
                response["warning"] = json!("self_create_cleanup_pending");
            }
            return WsFrame::ok_response("", response);
        }
        if matches!(&result, WsFrame::Response { error: Some(error), .. }
            if error.as_str() == Some("self_create_ineligible")) {
            return refusal("self_create_ineligible");
        }
        // Never forward internal cleanup errors or another member's metadata.
        let deleted = db.self_created_for(&ctx.user_id).is_ok_and(|records|
            records.iter().any(|record| record.agent_name == agent && record.deleted_at.is_some()));
        refusal(if deleted { "self_create_delete_pending" } else { "self_create_retry" })
    }

    async fn self_create_member_read(&self, method: &str, ctx: &UserContext) -> Result<Value, String> {
        let db = self.user_db().await.ok_or("self_create_ineligible")?;
        let user = db.get_user(&ctx.user_id).map_err(|_| "self_create_ineligible")?
            .ok_or("self_create_ineligible")?;
        if user.status != UserStatus::Active || user.must_change_password
            || !matches!(user.role, UserRole::Employee | UserRole::Manager) {
            return Err("self_create_ineligible".into());
        }
        let settings = Settings::read(self.home_dir());
        match method {
            "me.self_create.templates" => {
                if !settings.valid || !settings.enabled { return Err("self_create_disabled".into()); }
                let openings = db.openings().map_err(|_| "self_create_retry")?;
                let mut summaries = Vec::new();
                for opening in openings {
                    // Missing/corrupt/lapsed templates are unavailable, never partially exposed.
                    if let Ok(template) = company::get(self.home_dir(), &opening.template_key) {
                        if let Some(summary) = template_summary(&template, &opening, &settings) {
                            summaries.push(summary);
                        }
                    }
                }
                Ok(json!(summaries))
            }
            "me.self_create.status" | "me.self_create.list" => {
                let records = db.self_created_for(&user.id).map_err(|_| "self_create_retry")?;
                let seats = self.self_create_member_seats().await?;
                if method == "me.self_create.status" {
                    // Same live set as P4, including archived/unreadable seat holders.
                    let used = records.iter().filter(|r| r.deleted_at.is_none()
                        && seats.iter().any(|s| s.id == r.agent_name && s.holds_seat())).count();
                    let cap = self.effective_agent_cap().await;
                    let full = cap != 0 && seats.iter().filter(|s| s.holds_seat()).count() >= cap;
                    let available = settings.valid && settings.enabled;
                    let limit = if settings.valid { usize::from(settings.per_member_limit) } else { 0 };
                    // Quotas disable the form, not the entry to the member's existing employees.
                    let mut value = json!({"available": available, "limit": limit, "used": used,
                        "remaining": limit.saturating_sub(used), "company_seats_full": full});
                    if !available { value["reason"] = json!("self_create_disabled"); }
                    return Ok(value);
                }
                let mut list = Vec::new();
                for record in records {
                    let seat = seats.iter().find(|s| s.id == record.agent_name);
                    let status = if record.deleted_at.is_some() { "deleted" }
                        else { seat.map(|s| s.status.as_str()).unwrap_or("unavailable") };
                    let template_name = company::get(self.home_dir(), &record.template_key)
                        .map(|t| t.name).unwrap_or_else(|_| record.template_key.clone());
                    list.push(json!({"agent_name": record.agent_name,
                        "display_name": seat.map(|s| s.display_name.as_str()).unwrap_or(&record.agent_name),
                        "template_name": template_name, "created_at": record.created_at, "status": status}));
                }
                Ok(json!(list))
            }
            _ => Err("self_create_ineligible".into()),
        }
    }

    async fn self_create_member_seats(&self) -> Result<Vec<AgentSeat>, String> {
        let home = self.home_dir.clone();
        tokio::time::timeout(std::time::Duration::from_millis(500), tokio::task::spawn_blocking(move || {
            duduclaw_core::agent_seats::scan_agent_seats(&home)
        })).await.map_err(|_| "self_create_retry")?
            .map_err(|_| "self_create_retry")?.map_err(|_| "self_create_retry".into())
    }
}
