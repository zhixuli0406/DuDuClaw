//! Browser-only, live-admin Odoo policy editing with write-ahead audit.
use super::*;
use duduclaw_odoo::access_policy::{DEFAULT_ALWAYS_REFUSE, FixedRefusal, OdooAccessConfig, PermissionMode, RefuseRule};
use duduclaw_security::audit::{AuditEvent, Severity, try_append_audit_event};
use serde::Deserialize;
use duduclaw_odoo::module_policy::OdooModulePermissions;
use crate::odoo_access_migration::{Employee, access_employees, employees};

const INVALID: &str = "[odoo_access] 權限設定無效，請管理員修正設定後再試。";
const UNREADABLE: &str = "Odoo 權限設定讀不到或格式有誤。目前所有 Odoo 工具都會拒絕執行；請檢查設定後重新儲存。";
const LOGIN: &str = "請以管理員帳號登入瀏覽器後管理 Odoo 權限。";
const STORE: &str = "無法儲存 Odoo 權限設定，請重新整理後再試。";
const FOLLOW_RISK: &str = "依 Odoo 帳號模式會略過員工的引擎權限表與模型封鎖；一律不允許清單、固定拒絕與必要核准仍生效。請確認已了解風險。";
const REFUSE_RISK: &str = "移除一律不允許項目會讓 AI 可以嘗試原本禁止的操作。請確認已了解風險。";
const COMPANY_RISK: &str = "新增 AI 會允許該 AI 使用全公司 Odoo 帳號。請確認已了解風險。";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetAccess {
    #[serde(rename = "expected_hash")]
    _expected_hash: String,
    permission_mode: Option<PermissionMode>,
    #[serde(default)]
    acknowledge_risk: bool,
    company_key_agents: Option<Vec<String>>,
    always_refuse: Option<Vec<String>>,
    attachment_max_mb: Option<u8>,
    module_permissions: Option<OdooModulePermissions>,
    read_only_models: Option<Vec<String>>,
    #[serde(default)]
    dismiss_upgrade_notice: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

pub(super) fn access_error_response(error: &str) -> WsFrame {
    if error == LOGIN {
        return browser_admin_required();
    }
    WsFrame::error_response("", error)
}

pub(super) fn browser_admin_required() -> WsFrame {
    WsFrame::Response {
        id: String::new(),
        ok: false,
        payload: None,
        error: Some(json!({"code":"browser_admin_required","message":LOGIN})),
    }
}

pub(super) fn fresh(db: &UserDb, ctx: &UserContext, session: &str) -> Result<UserContext, String> {
    if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession
        || ctx.member_key_id.is_some() || ctx.user_id == "system" { return Err(LOGIN.into()); }
    let live = db.live_user_context(&ctx.user_id).map_err(|_| LOGIN.to_owned())?
        .filter(|u| u.credential_epoch == ctx.credential_epoch && !u.must_change_password)
        .ok_or(LOGIN)?;
    acl::require_role(&live, UserRole::Admin).map_err(|_| LOGIN.to_owned())?;
    if !db.remember_session_valid(Some(session), &live.user_id, Utc::now().timestamp())
        .map_err(|_| LOGIN.to_owned())? {
        return Err(LOGIN.into());
    }
    Ok(live)
}

fn summary(access: &OdooAccessConfig) -> Value {
    json!({
        "permission_mode":match access.permission_mode {
            PermissionMode::Engine => "engine", PermissionMode::FollowOdooAccount => "follow_odoo_account",
        },
        "permission_mode_ack":access.permission_mode_ack.as_ref().map(|a| json!({"by":a.by,"at":a.at})),
        "company_key_agents":access.company_key_agents,
        "company_key_agents_migrated":access.company_key_agents_migrated,
        "always_refuse":access.always_refuse,
        "attachment_max_mb":access.attachment_max_mb,
        "module_permissions":access.module_permissions,
        "read_only_models":access.read_only_models,
        "upgrade_notice_pending":access.upgrade_notice_pending,
    })
}
fn follow_mode_impact(db: &UserDb, rows: &[Employee]) -> Value {
    // Advisory only: an unavailable count is unknown, never zero or a write gate.
    // Reuse the handler's database instead of reopening a possibly symlinked path.
    let Ok(avatars) = db.odoo_credential_count_active_avatars() else { return Value::Null; };
    json!({"avatars_with_personal_credentials":avatars,
        "agents_acting_as_requester":rows.iter().filter(|row| row.act_as_requester).count()})
}

fn response(access: &OdooAccessConfig, rows: &[Employee], impact: Value, hash: &str) -> Value {
    let fixed: Vec<_> = [FixedRefusal::F1, FixedRefusal::F2, FixedRefusal::F3, FixedRefusal::F4, FixedRefusal::F5]
        .into_iter().map(|f| json!({"code":f.code(),"reason":f.reason()})).collect();
    json!({"readable":true,"hash":hash,"follow_mode_impact":impact,
        "config":summary(access),"defaults":{"always_refuse":DEFAULT_ALWAYS_REFUSE},
        "fixed_refusals":fixed,"upgrade_notice_pending":access.upgrade_notice_pending,"employees":rows,
        "risk_text":{"permission_mode":FOLLOW_RISK,"always_refuse":REFUSE_RISK,"company_key_agents":COMPANY_RISK}})
}

fn apply(table: &mut toml::Table, args: &SetAccess, actor: &str, rows: &[Employee]) -> Result<OdooAccessConfig, String> {
    let before = OdooAccessConfig::from_table(table).map_err(|_| INVALID.to_owned())?;
    if let Some(ids) = &args.company_key_agents {
        if ids.iter().any(|id| !duduclaw_core::is_valid_agent_id(id) || !rows.iter().any(|e| &e.id == id)) {
            return Err("請選擇存在的正式 AI 員工。".into());
        }
        if !args.acknowledge_risk && ids.iter().any(|id| !before.company_key_agents.contains(id)) {
            return Err(COMPANY_RISK.into());
        }
    }
    if let Some(rules) = &args.always_refuse {
        for rule in rules { RefuseRule::parse(rule)?; }
        if !args.acknowledge_risk && before.always_refuse.iter().any(|r| !rules.contains(r)) {
            return Err(REFUSE_RISK.into());
        }
    }
    if args.attachment_max_mb.is_some_and(|n| !(1..=25).contains(&n)) {
        return Err("附件大小必須介於 1 到 25 MB。".into());
    }
    if args.permission_mode == Some(PermissionMode::FollowOdooAccount) && !args.acknowledge_risk {
        return Err(FOLLOW_RISK.into());
    }
    let section = super::config_commit::table_at_mut(table, &["odoo_access"])?;
    if let Some(mode) = args.permission_mode {
        let value = match mode {
            PermissionMode::Engine => {
                section.remove("permission_mode_ack");
                "engine"
            }
            PermissionMode::FollowOdooAccount => {
                let mut ack = toml::Table::new();
                ack.insert("by".into(), toml::Value::String(actor.into()));
                ack.insert("at".into(), toml::Value::String(Utc::now().to_rfc3339()));
                section.insert("permission_mode_ack".into(), toml::Value::Table(ack));
                "follow_odoo_account"
            }
        };
        section.insert("permission_mode".into(), toml::Value::String(value.into()));
    }
    if let Some(ids) = &args.company_key_agents {
        let mut ids = ids.clone();
        ids.sort();
        ids.dedup();
        section.insert("company_key_agents".into(), toml::Value::Array(ids.into_iter().map(toml::Value::String).collect()));
    }
    if let Some(rules) = &args.always_refuse {
        section.insert("always_refuse".into(), toml::Value::Array(rules.iter().cloned().map(toml::Value::String).collect()));
    }
    if let Some(n) = args.attachment_max_mb {
        section.insert("attachment_max_mb".into(), toml::Value::Integer(i64::from(n)));
    }
    if args.dismiss_upgrade_notice {
        section.insert("upgrade_notice_pending".into(), toml::Value::Boolean(false));
    }
    if let Some(permissions) = args.module_permissions {
        section.insert("module_permissions".into(), toml::Value::try_from(permissions).map_err(|_| INVALID)?);
    }
    if let Some(models) = &args.read_only_models {
        section.insert("read_only_models".into(), toml::Value::try_from(models).map_err(|_| INVALID)?);
    }
    let after = OdooAccessConfig::from_table(table).map_err(|_| INVALID.to_owned())?;
    if !args.acknowledge_risk && (OdooModulePermissions::widens(before.module_permissions, after.module_permissions)
        || before.read_only_models.iter().any(|model| !after.read_only_models.contains(model)))
    {
        return Err(REFUSE_RISK.into());
    }
    Ok(after)
}

impl MethodHandler {
    pub(crate) async fn handle_odoo_access_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if ctx.member_key_id.is_some() || ctx.user_id == "system" { return access_error_response(LOGIN); }
        let session = match crate::google_personal::session_for(&ctx.user_id) {
            Ok(session) => session, Err(_) => return access_error_response(LOGIN),
        };
        let Some(db) = self.user_db.read().await.clone() else { return access_error_response(LOGIN); };
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        let method = method.to_owned();
        let result = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            let live = fresh(&db, &ctx, &session)?;
            let path = home.join("config.toml");
            match method.as_str() {
                "odoo.access_get" => {
                    serde_json::from_value::<Empty>(params).map_err(|_| "此操作不接受參數。".to_owned())?;
                    let access = std::fs::read_to_string(&path).ok()
                        .and_then(|raw| OdooAccessConfig::parse_config_toml(&raw).ok()
                            .map(|access| (access, super::config_commit::content_hash(&raw))));
                    let Some((access, hash)) = access else {
                        return Ok(json!({"readable":false,"message":UNREADABLE}));
                    };
                    let rows = access_employees(&home)?;
                    let impact = follow_mode_impact(&db, &rows);
                    Ok(response(&access, &rows, impact, &hash))
                }
                "odoo.access_set" => {
                    let expected_hash = params.get("expected_hash").and_then(Value::as_str)
                        .ok_or("設定頁的資料已過期，請重新整理後再儲存。")?.to_owned();
                    let raw = std::fs::read_to_string(&path).map_err(|_| INVALID.to_owned())?;
                    if super::config_commit::content_hash(&raw) != expected_hash {
                        return Err("設定已被其他人變更，請重新整理後再儲存。".into());
                    }
                    let mut table: toml::Table = raw.parse().map_err(|_| INVALID.to_owned())?;
                    let before = OdooAccessConfig::from_table(&table).map_err(|_| INVALID.to_owned())?;
                    let rows = access_employees(&home)?;
                    if params.as_object().is_some_and(|p| p.values().any(Value::is_null)) {
                        return Err("Odoo 權限參數不能是 null。".into());
                    }
                    let args: SetAccess = serde_json::from_value(params).map_err(|_| "Odoo 權限參數無效。".to_owned())?;
                    let after = apply(&mut table, &args, &live.user_id, &rows)?;
                    let before_summary = summary(&before);
                    let after_summary = summary(&after);
                    let hash = super::config_commit::commit_odoo_table(
                        &home, &expected_hash, &table, super::config_commit::OdooWrite::Access, || {
                            let actor = fresh(&db, &ctx, &session)?;
                            // Recheck employee existence immediately before publication.
                            if let Some(ids) = &args.company_key_agents {
                                let current = employees(&home)?;
                                if ids.iter().any(|id| !current.iter().any(|e| &e.id == id)) {
                                    return Err("AI 員工清單已變更，請重新整理。".into());
                                }
                            }
                            try_append_audit_event(&home, &AuditEvent::new(
                                "odoo_access_changed", "", Severity::Info,
                                json!({"actor_user_id":actor.user_id,"before":before_summary,"after":after_summary,
                                    "acknowledged":args.acknowledge_risk,"phase":"before_commit"}),
                            )).map_err(|_| STORE.to_owned())?;
                            fresh(&db, &ctx, &session).map(|_| ())
                        },
                    ).map_err(|error| if error == LOGIN {
                        error
                    } else if super::config_commit::is_hash_conflict(&path, &error) {
                        "設定已被其他人變更，請重新整理後再儲存。".to_owned()
                    } else { STORE.to_owned() })?;
                    Ok(response(&after, &rows, follow_mode_impact(&db, &rows), &hash))
                }
                _ => Err("沒有這項 Odoo 權限操作。".into()),
            }
        }).await;
        match result {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(error)) => access_error_response(&error),
            Err(_) => WsFrame::error_response("", STORE),
        }
    }
}

#[cfg(test)]
#[path = "tests/odoo_access_rpc_tests.rs"]
mod tests;
