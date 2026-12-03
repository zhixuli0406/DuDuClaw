//! RM-028 P25: browser-only conditional mail grants and Admin settings.
use super::{MethodHandler, UserContext, UserRole, WsFrame, config_commit};
use crate::approval::{ApprovalBroker, standing_send::{Grant, State, matcher, store, issuance}};
use duduclaw_security::audit::{AuditEvent, Severity};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

const DEDICATED: &str = "請到安全設定的常設寄信授權區塊變更設定並確認風險。";
pub(super) const METHODS: &[&str] = &[
    "approvals.standing_send.get", "approvals.standing_send.set", "approvals.standing_send.list", "approvals.standing_send.revoke",
    "me.standing_sends.list", "me.standing_sends.revoke", "me.standing_sends.reauthorize",
];
pub(super) fn owns(method: &str) -> bool {
    method.split('.').take(2).eq(["approvals", "standing_send"])
        || method.split('.').take(2).eq(["me", "standing_sends"])
}
pub(super) fn minimum_role(method: &str) -> UserRole {
    match method {
        "me.standing_sends.list" | "me.standing_sends.revoke" | "me.standing_sends.reauthorize" => UserRole::Employee,
        "approvals.standing_send.get" | "approvals.standing_send.set"
        | "approvals.standing_send.list" | "approvals.standing_send.revoke" => UserRole::Admin,
        _ => UserRole::Admin,
    }
}
fn session(ctx: &UserContext) -> Result<(), String> {
    if ctx.user_id.is_empty() || ctx.user_id == "system" || ctx.member_key_id.is_some() || ctx.must_change_password {
        return Err("請登入儀表板管理常設寄信授權。".into());
    }
    crate::google_personal::session_for(&ctx.user_id).map(|_| ()).map_err(|_| "請登入儀表板。".into())
}
fn live(home: &Path, ctx: &UserContext, role: UserRole) -> Result<UserContext, String> {
    session(ctx)?;
    authority(home, ctx, role)
}
fn authority(home: &Path, ctx: &UserContext, role: UserRole) -> Result<UserContext, String> {
    let fresh = crate::review_evidence::audience::fresh_dashboard_context(home, ctx)?;
    if fresh.must_change_password { return Err("請先變更密碼。".into()); }
    duduclaw_auth::acl::require_role(&fresh, role)?;
    Ok(fresh)
}
fn fields(params: &Value, allowed: &[&str]) -> Result<(), String> {
    let obj = params.as_object().ok_or("parameters must be an object")?;
    if obj.iter().any(|(k,v)| !allowed.contains(&k.as_str()) || v.is_null()) { return Err("unsupported standing parameter".into()); }
    Ok(())
}
fn subtable(table: &toml::Table) -> Result<Option<&toml::Value>, String> {
    match table.get("approval") {
        None => Ok(None),
        Some(value) => Ok(value.as_table().ok_or("invalid approval section")?.get("standing_send")),
    }
}
pub(super) fn refuse_subtable_change(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    if subtable(before)? != subtable(after)? { return Err(DEDICATED.into()); }
    Ok(())
}
pub(super) fn without_settings(mut table: toml::Table) -> Result<toml::Table, String> {
    if let Some(value) = table.get_mut("approval") {
        let section = value.as_table_mut().ok_or("invalid approval section")?;
        section.remove("standing_send");
        if section.is_empty() { table.remove("approval"); }
    }
    Ok(table)
}
pub(super) fn refuse_generic_change(params: &Value) -> Result<(), String> {
    fn visit<'a>(value: &'a Value, path: Vec<&'a str>) -> Result<(), String> {
        if path.len() >= 2 && path[0] == "approval" && path[1] == "standing_send" { return Err(DEDICATED.into()); }
        if path.is_empty() || path == ["approval"] {
            if let Some(obj) = value.as_object() {
                for (key, value) in obj { let mut next = path.clone(); next.extend(key.split('.')); visit(value, next)?; }
            } else if path == ["approval"] { return Err(DEDICATED.into()); }
        }
        Ok(())
    }
    visit(params, vec![])
}
fn read(home: &Path) -> Result<(String, toml::Table, matcher::Settings), String> {
    let text = std::fs::read_to_string(home.join("config.toml")).map_err(|_| "settings unreadable")?;
    let table: toml::Table = text.parse().map_err(|_| "settings malformed")?;
    let cfg = matcher::parse_settings(subtable(&table)?)?;
    Ok((text, table, cfg))
}
const RISK: &str = "常設授權會讓符合指定排程、固定收件人及主旨條件的信件免逐封確認寄出。內文可能改變；寄出無法復原。每封仍通知本人，可隨時撤銷。";
fn get(home: &Path) -> Value {
    match read(home) {
        Ok((text, _, cfg)) => json!({"settings":cfg, "enabled":matcher::settings(home, chrono::Utc::now()).is_ok(),
            "readable":true, "hash":config_commit::content_hash(&text), "risk_notice":RISK,
            "enabled_by_display":cfg.enabled_ack.as_ref().and_then(|ack|
                crate::review_evidence::audience::readonly_db(&home.join("users.db")).ok().and_then(|db|
                    db.query_row("SELECT display_name FROM users WHERE id=?1", [&ack.by], |r| r.get::<_, String>(0)).ok()))
                .map(|name| crate::google_workspace::native_confirmation::card_field(&json!(name)))}),
        Err(_) => json!({"enabled":false, "readable":false, "hash":null, "risk_notice":RISK}),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetRequest {
    expected_hash: String, enabled: bool, max_daily_per_grant: u32, max_grants_per_user: u32,
    max_valid_days: u32, acknowledge_risk: Option<bool>,
}
fn set(home: &Path, ctx: &UserContext, params: Value) -> Result<Value, String> {
    fields(&params, &["expected_hash", "enabled", "max_daily_per_grant", "max_grants_per_user", "max_valid_days", "acknowledge_risk"])?;
    let req: SetRequest = serde_json::from_value(params).map_err(|_| "invalid standing settings")?;
    authority(home, ctx, UserRole::Admin)?;
    let (_, mut table, before) = read(home)?;
    // Every enable/save of enabled settings requires a fresh explicit acknowledgement.
    if req.enabled && req.acknowledge_risk != Some(true) { return Err("請閱讀風險說明並確認後再開啟。".into()); }
    let mut after = matcher::Settings { enabled:req.enabled, max_daily_per_grant:req.max_daily_per_grant,
        max_grants_per_user:req.max_grants_per_user, max_valid_days:req.max_valid_days, enabled_ack:None };
    if req.enabled { after.enabled_ack = Some(matcher::Ack { by:ctx.user_id.clone(), at:chrono::Utc::now() }); }
    // TOML has no null; omitted acknowledgement means disabled.
    let mut candidate = json!({"enabled":after.enabled, "max_daily_per_grant":after.max_daily_per_grant,
        "max_grants_per_user":after.max_grants_per_user, "max_valid_days":after.max_valid_days});
    if let Some(ack) = &after.enabled_ack { candidate["enabled_ack"] = json!(ack); }
    let value = toml::Value::try_from(&candidate).map_err(|e| e.to_string())?;
    matcher::parse_settings(Some(&value))?;
    config_commit::table_at_mut(&mut table, &["approval"])?.insert("standing_send".into(), value);
    let mut event = AuditEvent::new("standing_send_settings_changed", "dashboard", Severity::Warning,
        json!({"phase":"intent", "change_id":uuid::Uuid::new_v4().to_string(), "by":ctx.user_id,
            "before":before, "after":after, "acknowledged":req.acknowledge_risk == Some(true)}));
    issuance::audit(home, &event)?;
    let result = config_commit::commit_standing_send_table(home, &req.expected_hash, &table, || {
        authority(home, ctx, UserRole::Admin)?;
        if !home.join("config.toml").is_file() { return Err("settings unreadable".into()); }
        Ok(())
    });
    if let Err(error) = result {
        event.details["phase"] = json!(if read(home).is_ok_and(|(_,_,actual)| actual == after) { "committed_unconfirmed" } else { "aborted" });
        issuance::audit(home, &event)?;
        return Err(error);
    }
    event.details["phase"] = json!("committed");
    issuance::audit(home, &event)?;
    crate::security_autopilot::emit_config_changed();
    Ok(get(home))
}
fn may_change(ctx: &UserContext, grant: &Grant, admin: bool) -> bool {
    if admin { ctx.role == UserRole::Admin } else { grant.owner_user_id == ctx.user_id }
}
async fn grants(home: &Path, ctx: &UserContext, method: &str, params: Value) -> Result<Value, String> {
    if !matches!(method, "me.standing_sends.list" | "me.standing_sends.revoke" | "me.standing_sends.reauthorize"
        | "approvals.standing_send.list" | "approvals.standing_send.revoke") { return Err("unknown standing send method".into()); }
    let admin = method.split('.').next() == Some("approvals");
    let ctx = live(home, ctx, minimum_role(method))?;
    if matches!(method, "me.standing_sends.list" | "approvals.standing_send.list") {
        fields(&params, &[])?;
        let broker = ApprovalBroker::open(home)?;
        let rows = broker.list_standing_send_grants(if admin { None } else { Some(&ctx.user_id) }).await?;
        let mut grants = Vec::new();
        for row in &rows { grants.push(crate::approval::standing_send::ui::row(home, row)?); }
        let snapshot = get(home);
        return Ok(json!({"grants":grants, "enabled":snapshot["enabled"], "readable":snapshot["readable"], "trial_supported":false}));
    }
    fields(&params, if admin { &["grant_id", "all"] } else { &["grant_id"] })?;
    let all = params.get("all").map(|v| v.as_bool().ok_or("all must be boolean")).transpose()?.unwrap_or(false);
    let id = params.get("grant_id").map(|v| v.as_str().filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .ok_or("invalid grant_id")).transpose()?;
    if all && (!admin || id.is_some()) || !all && id.is_none() { return Err("choose grant_id or all".into()); }
    // Acquire outside the async worker: a send may hold the lease for the
    // bounded provider request. Recheck browser authority after the wait;
    // timeout still persists revocation so later sends fail their final check.
    let lease_home = home.to_path_buf();
    let authority = duduclaw_mcp_boundary::io_authority::capture();
    let lease = tokio::task::spawn_blocking(move || authority.run(|| crate::approval::standing_send::lease::SendLease::for_revocation(
        &lease_home, crate::approval::standing_send::lease::WAIT)))
        .await.map_err(|_| "standing revoke lease task failed")??;
    let mut conn = crate::approval::standing_send::lease::open_ledger(home)?;
    let transaction = crate::approval::begin_live_write(&mut conn)?;
    let mut events = (|| -> Result<Vec<AuditEvent>, String> {
        let tx = &transaction;
        let ctx = live(home, &ctx, minimum_role(method))?;
        let rows = if all { store::list_all(tx)?.into_iter().filter(|g| matches!(g.state, State::Active | State::Suspended)).collect() }
            else { vec![store::get(tx, id.ok_or("grant_id required")?)?.ok_or("grant unavailable")?] };
        let mut events = Vec::new();
        for before in rows {
            if !may_change(&ctx, &before, admin) { return Err("grant unavailable".into()); }
            let (kind, reason) = if method == "me.standing_sends.reauthorize" {
                matcher::settings(home, chrono::Utc::now())?;
                if before.state != State::Suspended || before.expires_at <= chrono::Utc::now() { return Err("only unexpired suspended grants await a sample".into()); }
                tx.execute("UPDATE standing_send_grants SET suspend_reason=?2 WHERE grant_id=?1 AND state='suspended' AND epoch=?3",
                    rusqlite::params![before.grant_id, issuance::AWAITING_SAMPLE, before.epoch]).map_err(|e| e.to_string())?;
                ("standing_send_grant_reauthorized", "awaiting_sample")
            } else {
                store::revoke(tx, &before.grant_id, before.epoch, &ctx.user_id, if all { "admin_revoke_all" } else { "user_revoke" }, chrono::Utc::now())?;
                ("standing_send_grant_revoked", if all { "admin_revoke_all" } else { "user_revoke" })
            };
            let after = store::get(tx, &before.grant_id)?.ok_or("grant missing")?;
            let event = issuance::event(kind, &ctx.user_id, Some(&before), &after, reason);
            issuance::audit(home, &event)?;
            events.push(event);
        }
        Ok(events)
    })()?;
    crate::approval::commit_live_write(transaction)?;
    drop(lease);
    for event in &mut events { event.details["phase"] = json!("committed"); issuance::audit(home, event)?; }
    Ok(json!({"success":true, "changed":events.len()}))
}
impl MethodHandler {
    pub(crate) async fn handle_standing_send_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if !METHODS.contains(&method) { return WsFrame::error_response("", "unknown standing send method"); }
        let result = async {
            let fresh = live(&self.home_dir, ctx, minimum_role(method))?;
            match method {
                "approvals.standing_send.get" => { fields(&params, &[])?; Ok(get(&self.home_dir)) }
                "approvals.standing_send.set" => {
                    let home = self.home_dir.clone();
                    tokio::task::spawn_blocking(move || set(&home, &fresh, params)).await.map_err(|_| "settings task failed")?
                }
                _ => grants(&self.home_dir, &fresh, method, params).await,
            }
        }.await;
        match result { Ok(v) => WsFrame::ok_response("", v), Err(e) => WsFrame::error_response("", &e) }
    }
}
#[cfg(test)]
#[path = "standing_send_rpc_tests.rs"]
mod tests;
