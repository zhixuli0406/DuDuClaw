//! Personal remote tool accounts: identities come only from verified sessions.
use super::*;
use duduclaw_core::company_tools::{self, AuthMode, CompanyTools, SourceKind, Unreadable};
use crate::remote_mcp::{company_connect as flow, connect, member_store, store::ConnStatus};

pub(super) const METHODS: &[&str] = &["me.tools.list", "me.tools.connect_start", "me.tools.connect_finish",
    "me.tools.connect_paste", "me.tools.disconnect", "me.tools.consents.set"];
const REFUSED: &str = "請以本人帳號登入控制台後操作工具連線。";
const UNAVAILABLE: &str = "這個工具尚未開放給你可對話的 AI 員工，或公司已停用。";

pub(super) fn signed_in(db: &UserDb, ctx: &UserContext, params: &Value) -> Result<String, String> {
    if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
        || ["user_id", "member_id", "person_id", "on_behalf_of"].iter().any(|k| params.get(k).is_some()) { return Err(REFUSED.into()); }
    let session = crate::google_personal::session_for(&ctx.user_id).map_err(|_| REFUSED)?;
    validate_session(db, ctx, &session)?;
    Ok(session)
}
pub(super) fn validate_session(db: &UserDb, ctx: &UserContext, session: &str) -> Result<(), String> {
    let user = db.get_user(&ctx.user_id).map_err(|_| REFUSED)?.ok_or(REFUSED)?;
    if user.status != duduclaw_auth::UserStatus::Active || user.credential_epoch != ctx.credential_epoch
        || !db.remember_session_valid(Some(session), &ctx.user_id, chrono::Utc::now().timestamp()).map_err(|_| REFUSED)? {
        return Err(REFUSED.into());
    }
    Ok(())
}

fn registry(home: &std::path::Path) -> Result<CompanyTools, String> { CompanyTools::load(home).map_err(|_| UNAVAILABLE.into()) }
fn server(params: &Value) -> Result<&str, String> {
    params["server"].as_str().filter(|s| company_tools::is_valid_server_name(s)).ok_or_else(|| UNAVAILABLE.into())
}
fn audit(home: &std::path::Path, event: &str, user: &str, server: &str, details: Value) {
    duduclaw_security::audit::append_audit_event(home, &duduclaw_security::audit::AuditEvent::new(event, "system",
        duduclaw_security::audit::Severity::Info, json!({"user":user,"server":server,"details":details})));
}

impl MethodHandler {
    async fn member_tool_agents(&self, db: &UserDb, ctx: &UserContext, server: &str) -> Result<Vec<String>, String> {
        let registry = registry(&self.home_dir)?;
        let source = registry.source(server).map_err(|_| UNAVAILABLE)?.ok_or(UNAVAILABLE)?;
        if !source.enabled || source.kind != SourceKind::Remote || source.auth_mode != AuthMode::Member { return Err(UNAVAILABLE.into()); }
        let mut agents = Vec::new();
        for agent in registry.assigned_agents(server).map_err(|_| UNAVAILABLE)? {
            if !ctx.hides_agent(&agent) && crate::webchat::access::tool_consent_allowed(&self.home_dir, db, &self.registry, &ctx.user_id, &agent).await {
                agents.push(agent);
            }
        }
        Ok(agents)
    }

    pub(crate) async fn handle_me_tools_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if self.resolve_edition_profile().await.is_personal() { return super::gates::enterprise_only_reject_frame(); }
        if !METHODS.contains(&method) { return WsFrame::error_response("", REFUSED); }
        let Some(db) = self.user_db.read().await.clone() else { return WsFrame::error_response("", REFUSED); };
        let result: Result<Value, String> = async {
            let session = signed_in(&db, ctx, &params)?;
            if method == "me.tools.list" {
                let registry = registry(&self.home_dir)?;
                let mut rows = Vec::new();
                for source in registry.sources().map_err(|_| UNAVAILABLE)? {
                    if source.kind != SourceKind::Remote { continue; }
                    let agents = if source.enabled && source.auth_mode == AuthMode::Member { self.member_tool_agents(&db, ctx, &source.server).await? } else { Vec::new() };
                    let record = member_store::get(&self.home_dir, &ctx.user_id, &source.server).map_err(|_| UNAVAILABLE)?;
                    // Keep an existing connection visible for disconnect after access is withdrawn.
                    if agents.is_empty() && record.is_none() { continue; }
                    let consented = registry.consented_agents(&ctx.user_id, &source.server).map_err(|_| UNAVAILABLE)?;
                    let status = record.as_ref().map(|r| {
                        if member_store::open(&self.home_dir, r).is_err()
                            || (r.access_expires_at.is_some_and(|t| t <= chrono::Utc::now().timestamp()) && !r.has_refresh_token) {
                            ConnStatus::NeedsReauth
                        } else { r.status }
                    }).unwrap_or(ConnStatus::NotConnected);
                    rows.push(json!({"server":source.server,"display_name":source.display_name,"enabled":source.enabled,"auth_mode":source.auth_mode,
                        "status":status,"connected":status == ConnStatus::Connected,
                        "agents":agents.iter().map(|a| json!({"agent_id":a,"allowed":consented.contains(a)})).collect::<Vec<_>>()}));
                }
                return Ok(json!({"connections":rows}));
            }
            let server = server(&params)?;
            if method == "me.tools.disconnect" {
                // Capture metadata best-effort, then remove locally even when it cannot be decrypted.
                let (home, who, sid, server_owned, db) = (self.home_dir.clone(), ctx.clone(), session.clone(), server.to_owned(), db.clone());
                let target = tokio::task::spawn_blocking(move || company_tools::store::write(&home, |writer| {
                    validate_session(&db, &who, &sid).map_err(Unreadable)?;
                    let target = connect::member_revocation_target(&home, &who.user_id, &server_owned).ok().flatten();
                    flow::cancel(&home, Some(&who.user_id), &server_owned);
                    writer.clear_member_consents(&who.user_id, &server_owned)?;
                    connect::disconnect_member(&home, &who.user_id, &server_owned).map_err(Unreadable)?;
                    Ok(target)
                })).await.map_err(|_| flow::REFUSED)?.map_err(|_| flow::REFUSED)?;
                let outcome = flow::revoke(target).await;
                audit(&self.home_dir, "member_tool_disconnected", &ctx.user_id, server, json!({"provider_revocation":outcome}));
                return Ok(json!({"disconnected":true,"provider_revocation":outcome}));
            }
            let agents = self.member_tool_agents(&db, ctx, server).await?;
            if method == "me.tools.consents.set" {
                let agent = params["agent_id"].as_str().filter(|a| is_valid_agent_id(a)).ok_or(UNAVAILABLE)?;
                let allowed = params["allowed"].as_bool().ok_or(UNAVAILABLE)?;
                if allowed && (params["confirm_shared_access"].as_bool() != Some(true) || !agents.iter().any(|a| a == agent)) {
                    return Err("請先確認誰能透過這位員工使用你的帳號，並選擇已指派且可對話的員工。".into());
                }
                let policy = if allowed { Some(crate::webchat::access::tool_consent_policy(
                    &self.home_dir, &db, self.registry.clone(), &ctx.user_id, agent).await.map_err(|_| UNAVAILABLE)?) } else { None };
                let (home, who, sid, server_owned, agent_owned, db) = (self.home_dir.clone(), ctx.clone(), session.clone(), server.to_owned(), agent.to_owned(), db.clone());
                tokio::task::spawn_blocking(move || company_tools::store::write(&home, |writer| {
                    validate_session(&db, &who, &sid).map_err(Unreadable)?;
                    if allowed {
                        let source = writer.source(&server_owned)?.ok_or_else(|| Unreadable(UNAVAILABLE.into()))?;
                        if !source.enabled || source.auth_mode != AuthMode::Member || source.kind != SourceKind::Remote {
                            return Err(Unreadable(UNAVAILABLE.into()));
                        }
                        member_store::load_connected(&home, &who.user_id, &server_owned).map_err(Unreadable)?;
                    }
                    let mut write = || writer.set_consent(&who.user_id, &server_owned, &agent_owned,
                        allowed.then_some(chrono::Utc::now().to_rfc3339()).as_deref());
                    if let Some((generation, policy)) = policy {
                        db.with_acl_generation(generation, || policy.with_current(write))
                            .map_err(|_| Unreadable(UNAVAILABLE.into()))?.map_err(Unreadable)?
                    } else { write() }
                })).await.map_err(|_| UNAVAILABLE)?.map_err(|_| UNAVAILABLE)?;
                crate::remote_mcp::member_credential::invalidate(&self.home_dir, Some(&ctx.user_id), server);
                audit(&self.home_dir, "member_tool_consent_changed", &ctx.user_id, server, json!({"agent":agent,"allowed":allowed}));
                return Ok(json!({"agent_id":agent,"allowed":allowed}));
            }
            if agents.is_empty() { return Err(UNAVAILABLE.into()); }
            match method {
                "me.tools.connect_start" => flow::start(&self.home_dir, &ctx.user_id, &session, server, AuthMode::Member,
                    params["redirect_origin"].as_str().ok_or(flow::REFUSED)?, &crate::server::allowed_origins_snapshot()).await,
                "me.tools.connect_finish" | "me.tools.connect_paste" => {
                    let state = if method == "me.tools.connect_paste" {
                        flow::receive_paste(&self.home_dir, &ctx.user_id, &session, server, AuthMode::Member, params["url"].as_str().ok_or(flow::REFUSED)?)?
                    } else { params["state"].as_str().ok_or(flow::REFUSED)?.into() };
                    let (checked_db, who, sid) = (db.clone(), ctx.clone(), session.clone());
                    let value = flow::finish(&self.home_dir, &ctx.user_id, &session, server, AuthMode::Member, &state,
                        move || validate_session(&checked_db, &who, &sid), async {
                            if self.resolve_edition_profile().await.is_personal()
                                || self.member_tool_agents(&db, ctx, server).await?.is_empty() { return Err(UNAVAILABLE.into()); }
                            Ok(())
                        }).await?;
                    audit(&self.home_dir, "member_tool_connected", &ctx.user_id, server, json!({}));
                    Ok(value)
                }
                _ => Err(REFUSED.into()),
            }
        }.await;
        match result { Ok(value) => WsFrame::ok_response("", value), Err(error) => WsFrame::error_response("", &error) }
    }
}

#[cfg(test)]
#[path = "me_tools_rpc_tests.rs"]
mod tests;
