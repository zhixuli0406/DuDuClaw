//! Creation core: the browser RPC delegates to this ordered gate sequence.
use duduclaw_auth::{acl::ContextOrigin, UserContext, UserRole, UserStatus};
use serde_json::{json, Value};
use crate::{company_templates as company,
    google_signin::{config, avatar::{AvatarCreation, SigninAvatarError, SigninAvatarRequest}},
    handlers::MethodHandler, protocol::WsFrame};
use super::{policy, settings::Settings};

pub(crate) fn enabled_settings(home: &std::path::Path) -> Result<Settings, String> {
    let settings = Settings::read(home);
    if !settings.valid || !settings.enabled { return Err("self_create_disabled".into()); }
    Ok(settings)
}

pub(crate) fn require_browser(ctx: &UserContext) -> Result<(), &'static str> {
    if ctx.origin != ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
        || ctx.user_id == "system" || ctx.user_id.is_empty()
        || ctx.user_id.split_once(':').is_some_and(|(kind, _)| matches!(kind, "agent" | "ai" | "system")) {
        return Err("self_create_browser_only");
    }
    Ok(())
}

impl MethodHandler {
    /// Rust-only entry point; takes the server's context, never an actor in JSON.
    /// Returns fixed codes only. The P5 adapter adds the protected-mode alternative.
    pub(crate) async fn create_member_employee(&self, params: &Value, ctx: &UserContext) -> Result<Value, String> {
        // G11, edition, G14, current member, enabled settings, G15: no refusal audit.
        require_browser(ctx)?;
        if self.resolve_edition_profile().await.is_personal() { return Err("enterprise_edition_required".into()); }
        if crate::runtime_readiness::isolation_active() { return Err("self_create_protected_mode".into()); }
        let db = self.user_db().await.ok_or("self_create_ineligible")?;
        let user = db.get_user(&ctx.user_id).map_err(|_| "self_create_ineligible")?
            .ok_or("self_create_ineligible")?;
        if user.status != UserStatus::Active || user.must_change_password
            || !matches!(user.role, UserRole::Employee | UserRole::Manager) {
            return Err("self_create_ineligible".into());
        }
        let settings = enabled_settings(self.home_dir())?;
        let attempts = db.record_attempt(&user.id, chrono::Utc::now().timestamp())
            .map_err(|_| "self_create_rate_limited")?;
        if attempts > i64::from(settings.hourly_create_limit) { return Err("self_create_rate_limited".into()); }
        // G13 onward: exactly one refusal audit, including failed staging/commit.
        let result = self.create_member_after_attempt(params, &user.id, &db, &settings).await;
        if let Err(code) = &result {
            let tier = crate::model_tier::save::SaveRefusal::decode(code);
            db.record_self_create_refusal(&user.id, tier.as_ref().map(|e| e.refusal.code()).unwrap_or(code),
                params.get("template_id").and_then(Value::as_str).unwrap_or(""),
                params.get("revision").and_then(Value::as_i64)).map_err(|_| "self_create_retry")?;
        }
        result
    }

    async fn create_member_after_attempt(&self, params: &Value, member: &str,
        db: &duduclaw_auth::UserDb, settings: &Settings) -> Result<Value, String> {
        let display = params.get("display_name").and_then(Value::as_str).unwrap_or("").trim();
        let scan = duduclaw_security::input_guard::scan_input(display, 1);
        if display.is_empty() || display.chars().count() > 64 || display.chars().any(char::is_control)
            || scan.blocked || !scan.matched_rules.is_empty() {
            return Err("self_create_name_invalid".into());
        }
        // D15 before D3; neither templates nor errors expose source documents.
        let key = params.get("template_id").and_then(Value::as_str)
            .and_then(|id| id.strip_prefix("company:")).filter(|id| company::identifier(id))
            .ok_or("self_create_template_unavailable")?;
        let template = company::get(self.home_dir(), key).map_err(|_| "self_create_template_unavailable")?;
        if template.premium || !template.members.is_empty() || template.parent_index.is_some() {
            return Err("self_create_template_unavailable".into());
        }
        let revision = params.get("revision").and_then(Value::as_i64).filter(|r| *r > 0)
            .ok_or("self_create_template_changed")?;
        let opening = db.openings().map_err(|_| "self_create_template_changed")?.into_iter()
            .find(|o| o.template_key == key && o.revision == revision && template.revision == revision as u64)
            .ok_or("self_create_template_changed")?;
        // Only the server's configured company template grants avatar authority.
        // Never accept avatar flags, a member ID or permission overrides in JSON.
        let (avatar_settings, config_hash) = config::read_with_hash(self.home_dir())
            .map_err(|_| "self_create_retry")?;
        if avatar_settings.avatar_template == config::AvatarTemplate::Invalid {
            return Err("self_create_template_unavailable".into());
        }
        if let config::AvatarTemplate::Company { key: avatar_key, revision: avatar_revision } =
            &avatar_settings.avatar_template {
            if avatar_key == key {
                if *avatar_revision != template.revision { return Err("self_create_template_changed".into()); }
                if db.avatar_agent(member).map_err(|_| "self_create_retry")?.is_some() {
                    return Err("self_create_avatar_exists".into());
                }
                return self.create_member_template_avatar(member, display, &opening,
                    &avatar_settings.avatar_template, &config_hash, db).await;
            }
        }
        let reports_to = db.self_create_reports_to(member).map_err(|_| "self_create_retry")?;
        let policy_check = || {
            if crate::runtime_readiness::isolation_active() { return Err("self_create_protected_mode".into()); }
            let current = enabled_settings(self.home_dir())?;
            if current.account_pool != settings.account_pool { return Err("self_create_retry".into()); }
            Ok(current.per_member_limit)
        };
        for _ in 0..5 {
            let suffix: String = uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect();
            let name = format!("sc-{suffix}");
            let target = self.registry().read().await.agents_dir().join(&name);
            match std::fs::symlink_metadata(&target) {
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                Err(_) => return Err("self_create_retry".into()),
            }
            if db.self_create_name_used(&name).map_err(|_| "self_create_retry")? { continue; }
            let bindings = duduclaw_core::preset::load_bindings_checked(self.home_dir())
                .map_err(|_| "self_create_retry")?;
            if bindings.contains(&name) { continue; }
            let context = policy::PolicyContext { template: &template, opening_revision: opening.revision,
                kept_permissions: &opening.kept_permissions, agent_name: &name, display_name: display,
                reports_to: if reports_to.is_empty() { None } else { Some(&reports_to) },
                account_pool: &settings.account_pool, monthly_limit_cents: policy::DEFAULT_MONTHLY_LIMIT_CENTS };
            let avatar = AvatarCreation::MemberSelfCreate { member, opening: &opening, context: &context,
                policy_check: &policy_check };
            let role = crate::premium_templates::AssembledRole {
                role_id: format!("company:{key}"), kind: crate::premium_templates::RoleKind::Worker,
                name: name.clone(), display_name: display.into(), trigger: String::new(),
                reports_to: reports_to.clone(), summary: template.description.clone(),
                agent_toml: template.agent_toml.clone(), soul_md: template.soul_md.clone(),
                contract_toml: template.contract_toml.clone(), extras_dir: None,
            };
            let frame = self.create_template_with_skills_inner(&json!({}), None,
                &self.home_dir().join("company_templates"), &role.role_id, &role, Some(&template.skills),
                false, false, &template.disabled_skills, None, avatar).await;
            match frame {
                WsFrame::Response { ok: true, payload: Some(value), .. } => return Ok(value),
                WsFrame::Response { error: Some(error), .. } => {
                    if let Some(encoded) = error.get("tier_refusal").and_then(Value::as_str) {
                        if crate::model_tier::save::SaveRefusal::decode(encoded).is_some() { return Err(encoded.into()); }
                    }
                    let code = error.as_str().unwrap_or("self_create_retry");
                    if code == "self_create_name_taken" { continue; }
                    return Err(public_error(code).into());
                }
                _ => return Err("self_create_retry".into()),
            }
        }
        Err("self_create_retry".into())
    }

    async fn create_member_template_avatar(&self, member: &str, display: &str,
        opening: &duduclaw_auth::self_create::TemplateOpening, template: &config::AvatarTemplate,
        config_hash: &str, db: &duduclaw_auth::UserDb) -> Result<Value, String> {
        // This callback runs inside avatar publication's IMMEDIATE transaction.
        // Database eligibility and the opening are checked by AvatarActor there.
        let policy_check = || {
            if crate::runtime_readiness::isolation_active() { return Err("self_create_protected_mode".into()); }
            enabled_settings(self.home_dir())?;
            let (current, hash) = config::read_with_hash(self.home_dir()).map_err(|_| "self_create_retry")?;
            if hash != config_hash || &current.avatar_template != template {
                return Err("self_create_template_changed".into());
            }
            let current = company::get(self.home_dir(), &opening.template_key)
                .map_err(|_| "self_create_template_changed")?;
            if current.revision != opening.revision as u64 || current.premium
                || !current.members.is_empty() || current.parent_index.is_some() {
                return Err("self_create_template_changed".into());
            }
            Ok(())
        };
        for _ in 0..5 {
            let suffix: String = uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect();
            let name = format!("avatar-{suffix}");
            if db.self_create_name_used(&name).map_err(|_| "self_create_retry")? { continue; }
            let req = SigninAvatarRequest { member_id: member.into(), agent_name: name.clone(),
                display_name: display.into(), template: template.clone(), settings_revision: config_hash.into() };
            let avatar = AvatarCreation::MemberTemplate { member, opening, policy_check: &policy_check };
            let frame = match self.create_policy_avatar(&req, avatar).await {
                Ok(frame) => frame,
                Err(SigninAvatarError::NameTaken) => continue,
                Err(SigninAvatarError::TemplateChanged) => return Err("self_create_template_changed".into()),
                Err(SigninAvatarError::TemplateInvalid) => return Err("self_create_template_unavailable".into()),
                Err(SigninAvatarError::ProtectedMode) => return Err("self_create_protected_mode".into()),
                Err(_) => return Err("self_create_retry".into()),
            };
            match frame {
                WsFrame::Response { ok: true, .. } => return Ok(json!({
                    "success": true, "agent_name": name, "display_name": display,
                })),
                WsFrame::Response { error: Some(error), .. } => {
                    if error.is_object() {
                        return Err(if error.get("code").and_then(Value::as_str)
                            == Some(duduclaw_core::agent_seats::SEAT_LIMIT_ERROR_CODE) {
                            "self_create_company_full"
                        } else { "self_create_retry" }.into());
                    }
                    let code = error.as_str().unwrap_or("");
                    let code = code.strip_prefix("AI 員工沒有建立：").unwrap_or(code);
                    if code == duduclaw_core::agent_seats::AVATAR_SEAT_REFUSAL {
                        return Err("self_create_company_full".into());
                    }
                    return Err(public_error(code).into());
                }
                _ => return Err("self_create_retry".into()),
            }
        }
        Err("self_create_retry".into())
    }
}

pub(crate) fn public_error(code: &str) -> &'static str {
    match code {
        "self_create_browser_only" => "self_create_browser_only",
        "self_create_rate_limited" => "self_create_rate_limited",
        "self_create_name_invalid" => "self_create_name_invalid",
        "enterprise_edition_required" => "enterprise_edition_required",
        "self_create_disabled" => "self_create_disabled",
        "self_create_ineligible" => "self_create_ineligible",
        "self_create_template_changed" => "self_create_template_changed",
        "self_create_template_unavailable" => "self_create_template_unavailable",
        "self_create_tools_unbounded" => "self_create_tools_unbounded",
        "self_create_policy_violation" => "self_create_policy_violation",
        "self_create_avatar_exists" => "self_create_avatar_exists",
        "self_create_member_limit" => "self_create_member_limit",
        "self_create_company_full" => "self_create_company_full",
        "self_create_protected_mode" => "self_create_protected_mode",
        "self_create_name_taken" => "self_create_name_taken",
        _ => "self_create_retry",
    }
}
