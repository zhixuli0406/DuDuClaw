//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

use super::users_org::{ManagerChange, org_error_frame, parse_manager_change};
#[allow(unused_imports)]
use super::*;


/// Reject the entire request before any side effects, including invitations.
pub(super) fn setting_error(key: &str, message: &str) -> WsFrame {
    WsFrame::Response { id: String::new(), ok: false, payload: None,
        error: Some(json!({"code": "invalid_setting", "key": key, "message": format!("{key}: {message}")})) }
}

pub(super) fn validate_settings(params: &Value, allowed: &[&str]) -> Result<(), WsFrame> {
    let object = params.as_object().ok_or_else(|| setting_error("params", "must be an object"))?;
    for (key, value) in object {
        if !allowed.contains(&key.as_str()) { return Err(setting_error(key, "unsupported key")); }
        let valid = match key.as_str() {
            "invite" | "confirm" | "delete_avatar" => value.is_boolean(),
            "department" | "manager_user_id" | "agent_id" => value.is_string() || value.is_null(),
            _ => value.is_string(),
        };
        if !valid { return Err(setting_error(key, "invalid value type")); }
        if let Some(text) = value.as_str() {
            let valid = match key.as_str() {
                "user_id" | "agent_name" => !text.trim().is_empty() && text.len() <= 256,
                "display_name" => !text.trim().is_empty() && text.len() <= 200,
                "password" => (8..=1024).contains(&text.len()),
                "department" => text.trim().is_empty() || duduclaw_core::is_valid_department(text.trim()),
                "preview_digest" => text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()),
                _ => true,
            };
            if !valid { return Err(setting_error(key, "invalid value")); }
        }
        if key == "role" && value.as_str().and_then(|r| r.parse::<UserRole>().ok()).is_none() {
            return Err(setting_error(key, "unrecognised role"));
        }
    }
    Ok(())
}

fn avatar_error(code: &str) -> WsFrame {
    if code == duduclaw_core::agent_seats::AVATAR_SEAT_REFUSAL {
        return super::agents_basic::seat_refusal_frame(json!({
            "code": duduclaw_core::agent_seats::SEAT_LIMIT_ERROR_CODE, "message": code,
        }));
    }
    let (code, zh, en) = match code {
        "avatar_primary_locked" => ("avatar_primary_locked", "已有 AI 分身，請聯絡管理員變更。", "An AI avatar is assigned. Contact an administrator to change it."),
        "avatar_agent_in_use" => ("avatar_agent_in_use", "這位 AI 已是其他成員的分身。", "This AI is already another member's avatar."),
        "avatar_admin_required" => ("avatar_admin_required", "只有管理員可以設定 AI 分身。", "Only administrators can assign AI avatars."),
        "avatar_binding_required" => ("avatar_binding_required", "請選擇此成員可操作的 AI 員工。", "Choose an AI employee with an Owner or Operator binding for this active member."),
        _ => ("avatar_unavailable", "無法讀取或設定 AI 分身，請稍後再試。", "Unable to read or assign the AI avatar. Try again later."),
    };
    WsFrame::Response { id: String::new(), ok: false, payload: None,
        error: Some(json!({"code": code, "message": format!("{zh} {en}"), "message_zh_TW": zh, "message_en": en})) }
}

impl MethodHandler {
    // ── User management handlers (admin only) ────────────────

    pub(crate) async fn handle_users_list(&self, ctx: &UserContext) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };
        match db.list_users() {
            Ok(users) => {
                let links = match db.google_signin_summaries() {
                    Ok(value) => value,
                    Err(_) => return WsFrame::error_response("", "無法讀取 Google 登入連結。"),
                };
                let passwords = match db.local_password_statuses() {
                    Ok(value) => value,
                    Err(_) => return WsFrame::error_response("", "無法讀取密碼狀態。"),
                };
                let avatars = match db.signin_avatar_summaries() {
                    Ok(value) => value,
                    Err(_) => return WsFrame::error_response("", "無法讀取登入分身狀態。"),
                };
                let mut result: Vec<Value> = Vec::new();
                for u in &users {
                    let link = links.get(&u.id);
                    let has_password = match passwords.get(&u.id) {
                        Some(value) => *value,
                        None => return WsFrame::error_response("", "無法讀取密碼狀態。"),
                    };
                    let bindings = match db.get_user_agents(&u.id) {
                        Ok(value) => value,
                        Err(_) => return WsFrame::error_response("", "unable to read bindings"),
                    };
                    let primary = match db.configured_primary_agent(&u.id) {
                        Ok(value) => value,
                        Err(_) => return WsFrame::error_response("", "unable to read primary agent"),
                    };
                    let mut assignable_primary_agents = Vec::new();
                    let mut primary_personal_excluded = false;
                    for binding in &bindings {
                        if !matches!(binding.access_level, AccessLevel::Owner | AccessLevel::Operator) { continue; }
                        let denied = if crate::runtime_readiness::isolation_active() {
                            match crate::personal_visibility::personal_owner(&self.home_dir, &binding.agent_name) {
                                Ok(owner) => owner.is_some_and(|owner| owner != ctx.user_id),
                                Err(_) => return WsFrame::error_response("", "unable to read Personal ownership"),
                            }
                        } else { false };
                        if denied { primary_personal_excluded = true; }
                        else { assignable_primary_agents.push(binding.agent_name.clone()); }
                    }
                    let invite_eligible = match db.user_invite_eligible(&u.id) {
                        Ok(eligible) => eligible,
                        Err(_) => return super::user_invites_rpc::invite_error("invite_unavailable"),
                    };
                    result.push(json!({
                        "id": u.id,
                        "email": u.email,
                        "display_name": u.display_name,
                        "role": u.role,
                        "status": u.status,
                        "department": u.department,
                        "manager_user_id": u.manager_user_id,
                        "created_at": u.created_at,
                        "updated_at": u.updated_at,
                        "last_login": u.last_login,
                        "google_signin_linked": link.is_some(),
                        "google_signin_linked_at": link.map(|value| &value.linked_at),
                        "google_signin_last_signin_at": link.and_then(|value| value.last_signin_at.as_ref()),
                        "has_password": has_password,
                        "signin_avatar": avatars.get(&u.id),
                        "invite_eligible": invite_eligible,
                        "bindings": bindings,
                        "primary_agent_id": primary,
                        "avatar_agent_id": u.avatar_agent_id,
                        "assignable_primary_agents": assignable_primary_agents,
                        "primary_personal_excluded": primary_personal_excluded,
                    }));
                }
                WsFrame::ok_response("", json!({ "users": result }))
            }
            Err(e) => WsFrame::error_response("", &format!("failed to list users: {e}")),
        }
    }

    pub(crate) async fn handle_users_create(&self, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(frame) = validate_settings(&params, &["email", "display_name", "password", "role", "department", "manager_user_id", "invite", "public_url"]) { return frame; }
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        if params.get("department").is_some_and(Value::is_null) {
            return setting_error("department", "must be a string");
        }
        let invite = match params.get("invite") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return WsFrame::error_response("", "invite must be a boolean"),
        };
        let invite_base = if invite {
            if !super::user_invites_rpc::live_admin(&db, ctx) {
                return WsFrame::error_response("", "permission denied");
            }
            match self.invitation_base(&params).await {
                Ok(base) => Some(base),
                Err(frame) => return frame,
            }
        } else { None };

        let email = params.get("email").and_then(|v| v.as_str()).unwrap_or("");
        let display_name = params
            .get("display_name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let password = params
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let role_str = params
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("employee");

        for (key, missing) in [("email", email.is_empty()), ("display_name", display_name.is_empty()), ("password", !invite && password.is_empty())] {
            if missing { return setting_error(key, "required"); }
        }
        // Email format validation (MEDIUM fix)
        if !email.contains('@') || email.len() > 254 {
            return setting_error("email", "invalid email format");
        }
        // Display name length limit
        if display_name.len() > 200 {
            return setting_error("display_name", "display_name too long (max 200 chars)");
        }
        if !invite && password.len() < 8 {
            return setting_error("password", "password must be at least 8 characters");
        }
        if !invite && password.len() > 1024 {
            return setting_error("password", "password too long");
        }

        let role: UserRole = match role_str.parse() {
            Ok(r) => r,
            Err(e) => return WsFrame::error_response("", &e),
        };

        // Optional department (install-approval routing). Validate the slug
        // if present; empty / absent ⇒ no department.
        let department = params
            .get("department")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        if let Some(d) = department {
            if !duduclaw_core::is_valid_department(d) {
                return setting_error(
                    "department",
                    "invalid department name (1-64 bytes, no path separators / whitespace / control chars)",
                );
            }
        }

        // Optional direct manager: created in the same transaction as the
        // account, so a refused manager leaves no account behind.
        let manager = match parse_manager_change(&params) {
            Ok(change) => change.target().map(str::to_string),
            Err(_) => return setting_error("manager_user_id", "invalid manager id"),
        };

        // Argon2 + SQLite: off the runtime workers.
        let created = {
            let db = db.clone();
            let (email, display_name, password) =
                (email.to_string(), display_name.to_string(), password.to_string());
            let (department, manager) = (department.map(str::to_string), manager.clone());
            let actor = ctx.user_id.clone();
            tokio::task::spawn_blocking(move || {
                let new = duduclaw_auth::NewUser {
                    email: &email,
                    display_name: &display_name,
                    password: &password,
                    role,
                    department: department.as_deref(),
                    manager: manager.as_deref(),
                };
                // F6 S2: the admin eligibility log records the creator.
                db.create_user_as(Some(actor.as_str()), &new, invite)
            })
            .await
        };
        match created {
            Ok(Ok(user)) => {
                if let Some(m) = &manager {
                    let _ = db.log_action(
                        Some(&ctx.user_id),
                        "user.set_manager",
                        Some(&user.id),
                        Some(&format!("manager={m}")),
                        None,
                    );
                }
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    "user.create",
                    Some(&user.id),
                    Some(&format!("email={email}")),
                    None,
                );
                if let Some(base) = invite_base {
                    match self.create_and_send_invitation(&db, &user.id, ctx, &base).await {
                        Ok(invite) => WsFrame::ok_response("", json!({ "user": user, "invite": invite })),
                        Err(frame) => frame,
                    }
                } else {
                    WsFrame::ok_response("", json!({ "user": user }))
                }
            }
            Ok(Err(duduclaw_auth::UserWriteError::Org(e))) => org_error_frame(&e),
            Ok(Err(duduclaw_auth::UserWriteError::Other(e))) => WsFrame::error_response("", &e),
            Err(_) => WsFrame::error_response("", "failed to create user"),
        }
    }

    pub(crate) async fn handle_users_manager_change_preview(&self, params: Value, ctx: &UserContext) -> WsFrame {
        if ctx.role != UserRole::Admin { return WsFrame::error_response("", "admin required"); }
        if let Err(frame) = validate_settings(&params, &["user_id", "manager_user_id", "department"]) { return frame; }
        let Some(user_id) = params.get("user_id").and_then(Value::as_str) else {
            return setting_error("user_id", "user_id is required");
        };
        if params.get("manager_user_id").is_none() && params.get("department").is_none() {
            return setting_error("params", "a manager or department change is required");
        }
        let manager = match parse_manager_change(&params) {
            Ok(manager) => manager,
            Err(_) => return setting_error("manager_user_id", "invalid manager id"),
        };
        let department = params.get("department").map(|value| value.as_str()
            .map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned));
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };
        let user_id = user_id.to_owned();
        let home = self.home_dir.clone();
        let result = tokio::task::spawn_blocking(move || {
            let history = crate::team_oversight::configured_checked(&home).map_err(duduclaw_auth::OrgError::Db)?;
            let manager = match &manager {
                ManagerChange::Unchanged => None,
                ManagerChange::Clear => Some(None),
                ManagerChange::Set(id) => Some(Some(id.as_str())),
            };
            db.manager_change_preview(&user_id, manager, department.as_ref().map(|d| d.as_deref()), history)
        }).await;
        match result {
            Ok(Ok(preview)) => WsFrame::ok_response("", json!(preview)),
            Ok(Err(error)) => org_error_frame(&error),
            Err(_) => org_error_frame(&duduclaw_auth::OrgError::Db("preview task failed".into())),
        }
    }

    pub(crate) async fn handle_users_update(&self, params: Value, ctx: &UserContext) -> WsFrame {
        if ctx.role != UserRole::Admin { return WsFrame::error_response("", "admin required"); }
        if let Err(frame) = validate_settings(&params, &["user_id", "display_name", "role", "password", "department", "manager_user_id", "preview_digest"]) { return frame; }
        let preview_digest = params.get("preview_digest").and_then(Value::as_str);
        if preview_digest.is_some() {
            if params.get("manager_user_id").is_none() && params.get("department").is_none() {
                return setting_error("preview_digest", "a manager or department change is required");
            }
            if params.get("role").is_some() {
                return setting_error("role", "change roles separately from a placement preview");
            }
            if let Err(error) = crate::team_oversight::configured_checked(&self.home_dir) {
                return org_error_frame(&duduclaw_auth::OrgError::Db(error));
            }
        }
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let user_id = match params.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return setting_error("user_id", "user_id is required"),
        };

        let display_name = params.get("display_name").and_then(|v| v.as_str());
        let role = match params.get("role") {
            None => None,
            Some(value) => match value.as_str().and_then(|r| r.parse::<UserRole>().ok()) {
                Some(role) => Some(role),
                None => return setting_error("role", "unrecognised role"),
            },
        };
        let password = params.get("password").and_then(|v| v.as_str());

        if let Some(pw) = password {
            if pw.len() < 8 {
                return setting_error("password", "password must be at least 8 characters");
            }
            if pw.len() > 1024 {
                return setting_error("password", "password too long");
            }
        }
        if let Some(name) = display_name {
            if name.len() > 200 {
                return setting_error("display_name", "display_name too long (max 200 chars)");
            }
        }

        // Department update: an explicit "" clears it; a non-empty value is
        // validated. Absent key ⇒ leave unchanged.
        let department_change: Option<Option<String>> = match params.get("department") {
            Some(Value::String(s)) if s.trim().is_empty() => Some(None),
            Some(Value::String(s)) => {
                let d = s.trim();
                if !duduclaw_core::is_valid_department(d) {
                    return setting_error(
                        "department",
                        "invalid department name (1-64 bytes, no path separators / whitespace / control chars)",
                    );
                }
                Some(Some(d.to_string()))
            }
            Some(Value::Null) => Some(None),
            _ => None,
        };

        let manager_change = match parse_manager_change(&params) {
            Ok(change) => change,
            Err(_) => return setting_error("manager_user_id", "invalid manager id"),
        };

        // Every field of this request commits together or not at all: a
        // refused manager or demotion leaves the name, password and
        // department as they were.
        if role.is_some() || password.is_some() || department_change.is_some()
            || !matches!(&manager_change, ManagerChange::Unchanged) {
            if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
                &self.home_dir, "owner", user_id, "帳號、憑證或存取權已變更",
            ) { return WsFrame::error_response("", &error); }
        }
        let applied = {
            let db = db.clone();
            let user_id = user_id.to_string();
            let display_name = display_name.map(str::to_string);
            let password = password.map(str::to_string);
            let manager_change = manager_change.clone();
            let preview_digest = preview_digest.map(str::to_owned);
            let home = self.home_dir.clone();
            let actor = ctx.user_id.clone();
            tokio::task::spawn_blocking(move || {
                let manager = match &manager_change {
                    ManagerChange::Unchanged => None,
                    ManagerChange::Clear => Some(None),
                    ManagerChange::Set(m) => Some(Some(m.as_str())),
                };
                db.apply_user_update_as_with_history(
                    Some(actor.as_str()),
                    &user_id,
                    &duduclaw_auth::UserUpdate {
                        display_name: display_name.as_deref(),
                        role,
                        password: password.as_deref(),
                        department: department_change.as_ref().map(|d| d.as_deref()),
                        manager,
                        preview_digest: preview_digest.as_deref(),
                        preview_history_enabled: None,
                    },
                    || crate::team_oversight::configured_checked(&home).map(Some),
                ).map(|revoked_user| {
                    if let Some(user) = revoked_user {
                        if let Err(error) = crate::approval::chat_admin::receipts::retire_revoked_proofs(&home, &user) {
                            // Auth committed already; live proof matching fails closed
                            // until the maintenance sweep retries receipt cleanup.
                            tracing::warn!(user_id = %user, %error,
                                "admin demoted and self-link revoked, but receipt retirement failed");
                        }
                    }
                })
            })
            .await
        };
        match applied {
            Ok(Ok(())) => {
                WsFrame::ok_response("", json!({"status": "updated"}))
            }
            Ok(Err(duduclaw_auth::UserWriteError::Org(e))) => org_error_frame(&e),
            Ok(Err(duduclaw_auth::UserWriteError::Other(e))) if e == "role_requires_local_password" => {
                super::google_signin_rpc::signin_error(&e)
            }
            Ok(Err(duduclaw_auth::UserWriteError::Other(e))) => {
                WsFrame::error_response("", &format!("failed to update user: {e}"))
            }
            Err(_) => WsFrame::error_response("", "failed to update user"),
        }
    }

    pub(crate) async fn handle_users_remove(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let seat_admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        let seat_cap = self.effective_agent_cap().await;
        let user_id = match params.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return setting_error("user_id", "user_id is required"),
        };

        let google_affected_agents = crate::google_personal::lifecycle::affected_agents(&self.home_dir, &db, user_id);
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "owner", user_id, "帳號、憑證或存取權已變更",
        ) { return WsFrame::error_response("", &error); }
        match db.set_user_status_as_under(Some(ctx.user_id.as_str()), user_id, duduclaw_auth::UserStatus::Suspended, Some((&seat_admission, seat_cap))) {
            Ok(()) => {
                let cleanup_error = crate::google_personal::lifecycle::disconnect(&self.home_dir, &db, user_id, &ctx.user_id, true).await.err();
                if let Ok(agents) = &google_affected_agents { crate::google_personal::lifecycle::notify_affected(&self.home_dir, &ctx.user_id, agents); }
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    "user.suspend",
                    Some(user_id),
                    None,
                    None,
                );
                WsFrame::ok_response("", json!({"status": "suspended", "google_cleanup_error":cleanup_error,"google_affected_agents":google_affected_agents.ok()}))
            }
            Err(e) => WsFrame::error_response("", &format!("failed to suspend user: {e}")),
        }
    }

    pub(crate) async fn handle_users_bind_agent(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        self.bind_user_agent_under(params, ctx, &admission).await
    }

    pub(super) async fn bind_user_agent_under(&self, params: Value, ctx: &UserContext,
        seat_admission: &duduclaw_core::agent_seats::SeatAdmission) -> WsFrame {
        if let Err(frame) = validate_settings(&params, &["user_id", "agent_name", "access_level"]) { return frame; }
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let seat_cap = self.effective_agent_cap().await;
        let user_id = match params.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return setting_error("user_id", "user_id is required"),
        };
        let agent_name = match params.get("agent_name").and_then(|v| v.as_str()) {
            Some(n) if !n.trim().is_empty() => n,
            _ => return setting_error("agent_name", "agent_name is required"),
        };
        let access_level_str = match params.get("access_level") {
            None => "operator",
            Some(Value::String(level)) => level.as_str(),
            Some(_) => return setting_error("access_level", "invalid access_level"),
        };
        let access_level: AccessLevel = match access_level_str.parse() {
            Ok(l) => l,
            Err(e) => return setting_error("access_level", &e),
        };
        // SR5 round 3 N5: a quarantined / tombstoned label is refused from the
        // lifecycle index, not only from the users.db mirror auth reads.
        if let Some(refusal) = crate::isolation_label_stores::bind_refusal(&self.home_dir, agent_name) {
            return WsFrame::error_response("", refusal);
        }

        // Verify agent exists
        let reg = self.registry.read().await;
        if reg.get(agent_name).is_none() {
            return WsFrame::error_response("", &format!("agent not found: {agent_name}"));
        }
        if reg.get(agent_name).is_some_and(crate::machine_employee::requires_admin)
            && !crate::on_behalf_of::access::system_operation_permitted(
                &self.home_dir, Some(&format!("user:{user_id}")),
            )
        {
            return WsFrame::error_response("", crate::machine_employee::REFUSAL);
        }
        drop(reg);

        let was_owner = match db.check_agent_access(user_id, agent_name) {
            Ok(value) => value == Some(AccessLevel::Owner),
            Err(_) => return WsFrame::error_response("", "無法確認原有負責人，未變更綁定。"),
        };
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "owner", user_id, "帳號、憑證或存取權已變更",
        ) { return WsFrame::error_response("", &error); }
        match db.bind_agent_as_under(&ctx.user_id, user_id, agent_name, access_level, Some((seat_admission, seat_cap))) {
            Ok(()) => {
                if was_owner || access_level == AccessLevel::Owner {
                    if let Err(error) =
                        crate::computer_use_sessions::workspace_admin::admin_sessions(
                            &self.home_dir,
                        )
                        .forget_login(agent_name, "owner_changed")
                        .await
                    {
                        tracing::warn!(agent = %agent_name, error = %error, "browser login cleanup pending after handover");
                    }
                }
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    "user.bind_agent",
                    Some(agent_name),
                    Some(&format!("user={user_id}, level={access_level}")),
                    None,
                );
                WsFrame::ok_response("", json!({"status": "bound"}))
            }
            Err(e) => WsFrame::error_response("", &format!("failed to bind agent: {e}")),
        }
    }

    pub(crate) async fn handle_users_unbind_agent(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let seat_admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        let seat_cap = self.effective_agent_cap().await;
        let user_id = match params.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return setting_error("user_id", "user_id is required"),
        };
        let agent_name = match params.get("agent_name").and_then(|v| v.as_str()) {
            Some(n) if !n.trim().is_empty() => n,
            _ => return setting_error("agent_name", "agent_name is required"),
        };

        let was_owner = match db.check_agent_access(user_id, agent_name) {
            Ok(value) => value == Some(AccessLevel::Owner),
            Err(_) => return WsFrame::error_response("", "無法確認原有負責人，未變更綁定。"),
        };
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "owner", user_id, "帳號、憑證或存取權已變更",
        ) { return WsFrame::error_response("", &error); }
        match db.unbind_agent_under(user_id, agent_name, Some((&seat_admission, seat_cap))) {
            Ok(()) => {
                if was_owner {
                    if let Err(error) =
                        crate::computer_use_sessions::workspace_admin::admin_sessions(
                            &self.home_dir,
                        )
                        .forget_login(agent_name, "owner_changed")
                        .await
                    {
                        tracing::warn!(agent = %agent_name, error = %error, "browser login cleanup pending after handover");
                    }
                }
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    "user.unbind_agent",
                    Some(agent_name),
                    Some(&format!("user={user_id}")),
                    None,
                );
                WsFrame::ok_response("", json!({"status": "unbound"}))
            }
            Err(e) => WsFrame::error_response("", &format!("failed to unbind agent: {e}")),
        }
    }

    pub(crate) async fn handle_users_offboard(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let seat_admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        let seat_cap = self.effective_agent_cap().await;
        let user_id = match params.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return setting_error("user_id", "user_id is required"),
        };
        let transfer_to = params
            .get("transfer_to")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty());

        // One transaction: status, the leaver's reports (moved to
        // `transfer_to`, else to the leaver's manager, each re-checked and
        // audited as `user.reparent`) and, with `transfer_to`, the bindings.
        // SR5 round 3 N5: a transfer never re-binds a quarantined / tombstoned
        // label (checked from the lifecycle index before auth moves bindings).
        if transfer_to.is_some() {
            let agents = match db.get_user_agents(user_id) {
                Ok(bindings) => bindings,
                Err(_) => return WsFrame::error_response("", crate::isolation_label_stores::LABEL_STATE_UNAVAILABLE),
            };
            if let Some(refusal) = agents.iter()
                .find_map(|binding| crate::isolation_label_stores::bind_refusal(&self.home_dir, &binding.agent_name))
            {
                return WsFrame::error_response("", refusal);
            }
        }
        let google_affected_agents = crate::google_personal::lifecycle::affected_agents(&self.home_dir, &db, user_id);
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "owner", user_id, "帳號、憑證或存取權已變更",
        ) { return WsFrame::error_response("", &error); }
        let outcome = match db.offboard_user_under(user_id, transfer_to, Some(&ctx.user_id), Some((&seat_admission, seat_cap))) {
            Ok(outcome) => outcome,
            Err(duduclaw_auth::OrgError::UserNotFound) => {
                return WsFrame::error_response("", "failed to offboard user: user not found");
            }
            Err(e) => return org_error_frame(&e),
        };
        let transferred = outcome.transferred_agents;
        let google_cleanup_error = crate::google_personal::lifecycle::disconnect(&self.home_dir, &db, user_id, &ctx.user_id, true).await.err();
        if let Ok(agents) = &google_affected_agents { crate::google_personal::lifecycle::notify_affected(&self.home_dir, &ctx.user_id, agents); }
        let reparented: Vec<Value> = outcome
            .reparented
            .iter()
            .map(|r| json!({ "user_id": r.user_id, "manager_user_id": r.to }))
            .collect();

        let _ = db.log_action(
            Some(&ctx.user_id),
            "user.offboard",
            Some(user_id),
            Some(&format!(
                "transferred_agents={transferred:?}, transfer_to={transfer_to:?}, reparented={}",
                reparented.len()
            )),
            None,
        );

        WsFrame::ok_response(
            "",
            json!({
                "status": "offboarded",
                "google_cleanup_error": google_cleanup_error,
                "google_affected_agents": google_affected_agents.ok(),
                "transferred_agents": transferred,
                "reparented": reparented,
            }),
        )
    }

    pub(crate) async fn handle_users_set_avatar(&self, params: Value, ctx: &UserContext) -> WsFrame {
        self.handle_users_set_avatar_in_mode(params, ctx, crate::runtime_readiness::isolation_active()).await
    }

    pub(super) async fn handle_users_set_avatar_in_mode(&self, params: Value, ctx: &UserContext, protected: bool) -> WsFrame {
        if let Err(frame) = validate_settings(&params, &["user_id", "agent_id", "delete_avatar", "step_up_csrf"]) { return frame; }
        let Some(target) = params.get("user_id").and_then(Value::as_str) else {
            return setting_error("user_id", "required");
        };
        let agent = match params.get("agent_id") {
            Some(Value::Null) => None,
            Some(Value::String(id)) if duduclaw_core::is_valid_agent_id(id) => Some(id.as_str()),
            _ => return setting_error("agent_id", "must be an agent id or null"),
        };
        let Some(db) = self.user_db.read().await.clone() else { return avatar_error("avatar_unavailable"); };
        if !super::user_invites_rpc::live_admin(&db, ctx) { return avatar_error("avatar_admin_required"); }
        let seat_admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        let seat_cap = self.effective_agent_cap().await;
        let delete_avatar = match params.get("delete_avatar") {
            None | Some(Value::Bool(false)) => false,
            Some(Value::Bool(true)) if agent.is_none() => true,
            _ => return setting_error("delete_avatar", "must be boolean; deletion requires agent_id: null"),
        };
        if delete_avatar {
            let current = match db.avatar_agent(target) {
                Ok(Some(id)) => id,
                _ => return avatar_error("avatar_unavailable"),
            };
            // Full normal deletion (credentials, incarnation and lifecycle),
            // sharing this admission. A deleted AI consumes no extra seat.
            let mut deletion = json!({"agent_id": current});
            if let Some(csrf) = params.get("step_up_csrf") { deletion["step_up_csrf"] = csrf.clone(); }
            // Direct delegation must retain the same Personal write gate as
            // dispatching agents.remove (including native Admin step-up).
            if let Err(frame) = self.personal_gates_for_params("agents.remove", &mut deletion, ctx).await { return frame; }
            let removed = self.remove_agent_under(deletion, &seat_admission).await;
            if !matches!(removed, WsFrame::Response { ok: true, .. }) { return removed; }
        }
        let registry = self.registry.read().await;
        if let Some(id) = agent {
            if registry.get(id).is_none() { return setting_error("agent_id", "AI employee does not exist"); }
            if protected {
                match crate::personal_visibility::personal_owner(&self.home_dir, id) {
                    Ok(Some(owner)) if owner != target => return avatar_error("avatar_binding_required"),
                    Err(_) => return avatar_error("avatar_unavailable"),
                    _ => {}
                }
            }
        }
        match db.set_avatar_as_under(&ctx.user_id, target, agent, Some((&seat_admission, seat_cap))) {
            Ok(()) => WsFrame::ok_response("", json!({"avatar_agent_id": agent})),
            Err(error) => avatar_error(&error),
        }
    }

    pub(crate) async fn handle_users_avatar_conflicts(&self, ctx: &UserContext) -> WsFrame {
        let Some(db) = self.user_db.read().await.clone() else { return avatar_error("avatar_unavailable"); };
        if !super::user_invites_rpc::live_admin(&db, ctx) { return avatar_error("avatar_admin_required"); }
        match db.avatar_conflicts() {
            Ok(conflicts) => WsFrame::ok_response("", json!({"conflicts": conflicts})),
            Err(_) => avatar_error("avatar_unavailable"),
        }
    }

    pub(crate) async fn handle_users_set_primary_agent(&self, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(frame) = validate_settings(&params, &["user_id", "agent_id"]) { return frame; }
        let agent = match params.get("agent_id") {
            Some(Value::Null) => None,
            Some(Value::String(id)) if !id.trim().is_empty() && id.len() <= 256 => Some(id.as_str()),
            _ => return setting_error("agent_id", "must be a non-empty string or null"),
        };
        let target = params.get("user_id").and_then(Value::as_str).unwrap_or(&ctx.user_id);
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };
        if target != ctx.user_id && !super::user_invites_rpc::live_admin(&db, ctx) {
            return WsFrame::error_response("", "permission denied");
        }
        match db.set_primary_agent_as(&ctx.user_id, target, agent) {
            Ok(()) => WsFrame::ok_response("", json!({ "primary_agent_id": agent })),
            Err(error) if error == "avatar_primary_locked" => avatar_error(&error),
            Err(error) if error == "agent requires an Owner or Operator binding" => setting_error("agent_id", "requires an active user and an Owner or Operator binding"),
            Err(_) => WsFrame::error_response("", "unable to save primary AI; no change was written"),
        }
    }

    pub(crate) async fn handle_users_repair_primary_agents(&self, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(frame) = validate_settings(&params, &["preview_digest"]) { return frame; }
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };
        if !super::user_invites_rpc::live_admin(&db, ctx) {
            return WsFrame::error_response("", "permission denied");
        }
        let expected = params.get("preview_digest").and_then(Value::as_str);
        if expected.is_some_and(|digest| digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit())) {
            return setting_error("preview_digest", "must be a preview digest");
        }
        let protected = crate::runtime_readiness::isolation_active();
        match db.repair_primary_agents(&ctx.user_id, expected, |agent| {
            if !protected { return Ok(false); }
            // Same ownership authority as the Personal gate, including open
            // quarantine rows; no break-glass exemption for batch repair.
            crate::personal_visibility::personal_owner(&self.home_dir, agent)
                .map(|owner| owner.is_some()).map_err(|_| "Personal ownership unavailable".to_string())
        }) {
            Ok(preview) => WsFrame::ok_response("", json!({
                "members": preview.members, "preview_digest": preview.preview_digest,
                "excluded_personal_count": preview.excluded_personal_count, "changed": expected.is_some(),
            })),
            Err(error) => {
                tracing::warn!(error = %error, "primary AI repair refused");
                WsFrame::Response { id: String::new(), ok: false, payload: None,
                    error: Some(json!({"code": "primary_repair_refused", "message": "Unable to repair primary AI; preview again. No change was written."})) }
            }
        }
    }

    pub(crate) async fn handle_users_me(&self, ctx: &UserContext) -> WsFrame {
        let view = crate::dept_grants::DeptGrantView::load(self, ctx).await;
        let dept_grants = super::dept_grants_rpc::effective_grants(&view);
        // Informational in P13: conversation/assignment entry points still use
        // the existing Admin-only gate until their later integration packages.
        let main_agent_access = if ctx.origin == duduclaw_auth::acl::ContextOrigin::DashboardSession
            && ctx.member_key_id.is_none() && ctx.user_id != "system"
        {
            let agents: Vec<_> = self.registry.read().await.list().into_iter().cloned().collect();
            Box::pin(crate::on_behalf_of::access::main_entry_available(
                &self.home_dir, &ctx.user_id, &agents,
            )).await.unwrap_or(false)
        } else { false };
        let home = self.home_dir.clone();
        let org_caller = ctx.clone();
        let org_people_count = match tokio::task::spawn_blocking(move ||
            super::org_chart_rpc::org_people_count(&home, &org_caller)).await {
            Ok(Ok(count)) => Some(count),
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "unable to read organization people count for users.me");
                None
            }
            Err(error) => {
                tracing::warn!(error = %error, "organization people count task failed for users.me");
                None
            }
        };
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => {
                // No user DB — return context from JWT
                return WsFrame::ok_response(
                    "",
                    json!({
                        "user": {
                            "id": ctx.user_id,
                            "primary_agent_id": null,
                            "avatar_agent_id": null,
                            "email": ctx.email,
                            "role": ctx.role.to_string(),
                        },
                        "bindings": [],
                        "dept_grants": dept_grants,
                        "main_agent_access": main_agent_access,
                        "org_people_count": org_people_count,
                    }),
                );
            }
        };

        match db.get_user(&ctx.user_id) {
            Ok(Some(user)) => {
                let bindings = db.get_user_agents(&user.id).unwrap_or_default();
                let primary = match db.primary_agent(&user.id) {
                    Ok(value) => value,
                    Err(_) => return WsFrame::error_response("", "unable to read user preference"),
                };
                let setup = self.email_setup_state(&db, &user).await;
                let mut user = json!(user);
                user["primary_agent_id"] = json!(primary);
                WsFrame::ok_response(
                    "",
                    json!({
                        "user": user,
                        "bindings": bindings,
                        "dept_grants": dept_grants,
                        "main_agent_access": main_agent_access,
                        "org_people_count": org_people_count,
                        "email_setup": {
                            "placeholder": setup.placeholder,
                            "password_required": setup.password_required,
                        },
                    }),
                )
            }
            _ => WsFrame::ok_response(
                "",
                json!({
                    "user": {
                        "id": ctx.user_id,
                            "primary_agent_id": null,
                            "avatar_agent_id": null,
                        "email": ctx.email,
                        "role": ctx.role.to_string(),
                    },
                    "bindings": [],
                    "dept_grants": dept_grants,
                    "main_agent_access": main_agent_access,
                    "org_people_count": org_people_count,
                }),
            ),
        }
    }

    /// How the caller's own email can be changed.
    ///
    /// `placeholder`: the caller is the bootstrap owner still on
    /// `admin@local` (the Personal-edition implicit claim, or a claim that set
    /// no email), so the dashboard offers to set a real address.
    ///
    /// `password_required`: changing the email or the password needs the
    /// current password, except for the bootstrap owner on a Personal install
    /// with local auto-login on. There the owner never chose a password (the
    /// implicit claim discards a random one) and anyone at the machine already
    /// gets this session without one, so asking for it would only lock the
    /// owner out — including out of setting a password before turning
    /// auto-login off.
    async fn email_setup_state(
        &self,
        db: &duduclaw_auth::UserDb,
        user: &duduclaw_auth::User,
    ) -> EmailSetupState {
        let is_owner = matches!(db.get_bootstrap_owner(), Ok(Some(ref o)) if o.id == user.id);
        // `must_change_password` still set means the implicit claim never ran:
        // the owner holds the one-time bootstrap password and must prove it.
        let passwordless_owner = is_owner
            && !user.must_change_password
            && crate::local_session::auto_login_enabled(&self.home_dir)
            && self.resolve_edition_profile().await.is_personal();
        EmailSetupState {
            placeholder: is_owner && user.email == duduclaw_auth::db::BOOTSTRAP_PLACEHOLDER_EMAIL,
            password_required: !passwordless_owner,
        }
    }

    /// Self-service email change for the logged-in user. Like
    /// `users.change_password`, it only ever touches the caller's own account
    /// (`ctx.user_id`) and needs no admin role. The current password is
    /// required unless [`Self::email_setup_state`] says otherwise. The caller's
    /// tokens keep the old email until refreshed; the dashboard refreshes them
    /// right after.
    pub(crate) async fn handle_users_change_email(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };
        let raw = params.get("email").and_then(|v| v.as_str()).unwrap_or("");
        let email = match duduclaw_auth::db::validate_account_email(raw) {
            Ok(e) => e,
            Err(reason) => return WsFrame::error_response("", reason),
        };
        let user = match db.get_user(&ctx.user_id) {
            Ok(Some(u)) => u,
            _ => return WsFrame::error_response("", "user not found"),
        };
        if self.email_setup_state(&db, &user).await.password_required {
            let current = params
                .get("current_password")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if db.verify_password(&user.email, current).is_err() {
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    "email.change_failed",
                    Some(&ctx.user_id),
                    None,
                    None,
                );
                return WsFrame::error_response("", "current password is incorrect");
            }
        }
        if email == user.email {
            return WsFrame::ok_response("", json!({"status": "unchanged", "email": email}));
        }
        // F6d (Q3): the session user is the account; stamped owner-authenticated.
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "owner", &ctx.user_id, "帳號、憑證或存取權已變更",
        ) { return WsFrame::error_response("", &error); }
        match db.change_own_email(&ctx.user_id, email) {
            Ok(()) => {
                // The audit row keeps both addresses: it is the only record of
                // which login name the account used before.
                let detail = format!("{} -> {}", user.email, email);
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    "email.change",
                    Some(&ctx.user_id),
                    Some(&detail),
                    None,
                );
                // SR4 item 2(iv): an address that is now a designated Google
                // service mailbox or a delegate subject stays refused at use
                // time; the collision is surfaced to Admins as an audit event.
                if crate::runtime_readiness::is_protected_linux() {
                    let (home, user_id, address) = (self.home_dir.clone(), ctx.user_id.clone(), email.to_owned());
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::google_identity::tenant_source::audit_email_conflict(&home, &user_id, &address)
                    }).await;
                }
                WsFrame::ok_response("", json!({"status": "changed", "email": email}))
            }
            Err(e) if e == duduclaw_auth::db::EMAIL_IN_USE => WsFrame::error_response("", &e),
            Err(e) => WsFrame::error_response("", &format!("failed to change email: {e}")),
        }
    }

    /// Self-service password change for the logged-in user. Available in every
    /// edition: the personal/single-owner edition hides the multi-user Users
    /// page, so this is the only way the sole admin can rotate their own
    /// password. No admin role required — it only ever mutates the caller's own
    /// account (identified by `ctx.user_id`). Verifies the current password
    /// first, unless [`Self::email_setup_state`] says none is needed; on
    /// success `update_user` also clears any `must_change_password`.
    pub(crate) async fn handle_users_change_password(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let current = params
            .get("current_password")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let new_password = match params.get("new_password").and_then(|v| v.as_str()) {
            Some(p) => p,
            None => return WsFrame::error_response("", "new_password is required"),
        };
        if new_password.len() < 8 {
            return WsFrame::error_response("", "new password must be at least 8 characters");
        }
        if new_password.len() > 1024 {
            return WsFrame::error_response("", "new password too long");
        }

        // Resolve the caller's own account; the stored email is needed to verify
        // the current password.
        let user = match db.get_user(&ctx.user_id) {
            Ok(Some(u)) => u,
            _ => return WsFrame::error_response("", "user not found"),
        };

        // Verify the current password (timing-safe inside verify_password).
        let password_required = self.email_setup_state(&db, &user).await.password_required;
        if password_required && !db.verify_password(&user.email, current).is_ok_and(|verified| {
            verified.id == ctx.user_id && verified.credential_epoch == ctx.credential_epoch
        }) {
            let _ = db.log_action(
                Some(&ctx.user_id),
                "password.change_failed",
                Some(&ctx.user_id),
                None,
                None,
            );
            return WsFrame::error_response("", "current password is incorrect");
        }

        if password_required && current == new_password {
            return WsFrame::error_response("", "new password must differ from the current one");
        }

        let session = crate::google_personal::session_for(&ctx.user_id).ok();
        let proof = duduclaw_auth::api_refresh::PasswordChangeProof {
            expected_epoch: ctx.credential_epoch,
            expected_session_id: session.as_deref(),
            expected_iat: crate::google_personal::dashboard_iat(),
            access_expires_at: crate::mfa::ACCESS_EXPIRY.try_with(|exp| *exp).ok().flatten(),
            current_password_verified: password_required,
        };
        // Only a verified current password earns the F6d owner stamp.
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "owner", &ctx.user_id, "帳號、憑證或存取權已變更",
        ) { return WsFrame::error_response("", &error); }
        let jwt = self.jwt_config.read().await.clone();
        let now = chrono::Utc::now().timestamp();
        let outcome = if let Some(jwt) = jwt {
            let policy = crate::auth_config::load_from_home(&self.home_dir);
            db.change_own_password_and_issue_api_session(
                &ctx.user_id,
                new_password,
                proof,
                duduclaw_auth::api_refresh::ApiSessionMeta {
                    label: "Dashboard",
                    ip: None,
                    now,
                },
                &policy,
                |updated, access, sid| {
                    crate::auth_config::issue_access_with_policy(
                        &jwt, &policy, updated, access, sid, now, None,
                    )
                },
            )
            .map(Some)
        } else {
            db.change_own_password_without_issuer(&ctx.user_id, new_password, proof, now).map(|()| None)
        };
        match outcome {
            Ok(tokens) => {
                let _ = db.log_action(
                    Some(&ctx.user_id),
                    if password_required { "password.change" } else { "password.set_local_owner" },
                    Some(&ctx.user_id),
                    None,
                    None,
                );
                let mut payload = json!({"status": "changed"});
                if let Some(tokens) = tokens {
                    payload["access_token"] = json!(tokens.access_token);
                    payload["refresh_token"] = json!(tokens.refresh_token);
                    payload["session_id"] = json!(tokens.session_id);
                    payload["idle_expires_at"] = json!(tokens.idle_expires_at);
                    payload["absolute_expires_at"] = json!(tokens.absolute_expires_at);
                }
                WsFrame::ok_response("", payload)
            }
            Err(e) => WsFrame::error_response("", &format!("failed to change password: {e}")),
        }
    }

    pub(crate) async fn handle_users_audit_log(&self, params: Value) -> WsFrame {
        let db = match self.user_db.read().await.as_ref() {
            Some(db) => db.clone(),
            None => return WsFrame::error_response("", "user system not initialized"),
        };

        let user_id = params.get("user_id").and_then(|v| v.as_str());
        let action = params.get("action").and_then(|v| v.as_str());
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(100)
            .min(1000) as u32;

        match db.query_audit_log(user_id, action, limit) {
            Ok(entries) => WsFrame::ok_response("", json!({ "entries": entries })),
            Err(e) => WsFrame::error_response("", &format!("failed to query audit log: {e}")),
        }
    }
}

/// See [`MethodHandler::email_setup_state`].
struct EmailSetupState {
    placeholder: bool,
    password_required: bool,
}

#[cfg(test)]
mod signin_fields_tests {
    use super::*;

    async fn fixture() -> (tempfile::TempDir, Arc<UserDb>, MethodHandler, UserContext, String, String) {
        let home = crate::fs_safe::private_test_home().unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let admin = db.create_user("admin@company.test", "Admin", "password123", UserRole::Admin).unwrap();
        let normal = db.create_user("normal@company.test", "Normal", "password123", UserRole::Employee).unwrap();
        let jit = db.create_user("jit@company.test", "JIT", "password123", UserRole::Employee).unwrap();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute("UPDATE users SET password_hash='' WHERE id=?1", [&jit.id]).unwrap();
        conn.execute("INSERT INTO google_signin_links(user_id,google_sub,hd,email_at_link,linked_via,linked_by,linked_at,last_signin_at)
            VALUES(?1,'123456789','company.test','jit@company.test','jit_direct','actor',1700000000,1700000060)", [&jit.id]).unwrap();
        conn.execute("INSERT INTO user_onboarding(user_id,source,avatar,avatar_error)
            VALUES(?1,'google_signin','waiting_admin','seats_full') ON CONFLICT(user_id) DO UPDATE SET
            source=excluded.source,avatar=excluded.avatar,avatar_error=excluded.avatar_error", [&jit.id]).unwrap();
        conn.execute("DELETE FROM user_onboarding WHERE user_id=?1", [&normal.id]).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"users-list-signin-test-secret-32-bytes"))).await;
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        let ctx = db.live_user_context(&admin.id).unwrap().unwrap();
        (home, db, handler, ctx, jit.id, normal.id)
    }

    #[tokio::test]
    async fn users_list_signin_fields_are_exact_and_admin_only() {
        let (_home, db, handler, admin, jit, normal) = fixture().await;
        let frame = handler.handle("users.list", json!({}), &admin).await;
        let WsFrame::Response { ok: true, payload: Some(payload), .. } = frame else { panic!("users.list failed: {frame:?}"); };
        let users = payload["users"].as_array().unwrap();
        let row = |id: &str| users.iter().find(|row| row["id"] == id).unwrap();
        let fields = |value: &Value| json!({
            "google_signin_linked": value["google_signin_linked"],
            "google_signin_linked_at": value["google_signin_linked_at"],
            "google_signin_last_signin_at": value["google_signin_last_signin_at"],
            "has_password": value["has_password"], "signin_avatar": value["signin_avatar"],
        });
        assert_eq!(fields(row(&jit)), json!({"google_signin_linked": true,
            "google_signin_linked_at": "2023-11-14T22:13:20+00:00",
            "google_signin_last_signin_at": "2023-11-14T22:14:20+00:00",
            "has_password": false,
            "signin_avatar": {"state": "waiting_admin", "reason": "seats_full", "retry_allowed": true}}));
        assert_eq!(fields(row(&normal)), json!({"google_signin_linked": false,
            "google_signin_linked_at": null, "google_signin_last_signin_at": null,
            "has_password": true, "signin_avatar": null}));
        for user in users {
            for secret in ["google_sub", "linked_by", "email_at_link", "password_hash"] {
                assert!(user.get(secret).is_none());
            }
            for field in ["google_signin_linked", "google_signin_linked_at", "google_signin_last_signin_at", "has_password", "signin_avatar"] {
                assert!(user.get(field).is_some());
            }
        }
        let employee = db.live_user_context(&normal).unwrap().unwrap();
        assert!(matches!(handler.handle("users.list", json!({}), &employee).await,
            WsFrame::Response { ok: false, .. }));
    }

    #[tokio::test]
    async fn users_list_signin_batch_read_errors_refuse_partial_payload() {
        for table in ["google_signin_links", "user_onboarding", "password"] {
            let (home, _db, handler, admin, _, _) = fixture().await;
            let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
            match table {
                "password" => conn.execute("ALTER TABLE users RENAME COLUMN password_hash TO unavailable", []).unwrap(),
                "user_onboarding" => conn.execute("DROP TABLE user_onboarding", []).unwrap(),
                _ => conn.execute("DROP TABLE google_signin_links", []).unwrap(),
            };
            assert!(matches!(handler.handle_users_list(&admin).await,
                WsFrame::Response { ok: false, payload: None, .. }));
        }
    }
}
