//! RM-216 Admin policy and revision-pinned template openings.
use super::*;
use crate::company_templates as company;
use crate::member_self_create::{policy, settings::{Settings, widens}};
use super::config_commit::{content_hash, render_preserving};

pub(super) const SETTINGS_ONLY: &str = "請使用成員自建 AI 的專用設定操作確認風險。";

pub(super) fn refuse_settings_change(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    if before.get("member_self_create") != after.get("member_self_create") {
        return Err(SETTINGS_ONLY.into());
    }
    Ok(())
}

const METHODS: &[&str] = &[
    "templates.self_create.get", "templates.self_create.set_settings",
    "templates.self_create.preview", "templates.self_create.open", "templates.self_create.close",
];
const RISK_NOTICE: &str = "開啟後，同仁可使用已開放範本建立由本人負責的 AI 員工，會使用公司名額與帳號額度。保留權限會讓 AI 執行相應操作；帳號池是優先使用設定，無可用帳號時可能改用其他公司帳號。";

fn template_key(params: &Value) -> Result<&str, String> {
    params.get("template_id").and_then(Value::as_str)
        .and_then(|id| id.strip_prefix("company:"))
        .filter(|key| company::identifier(key))
        .ok_or_else(|| "self_create_template_unavailable".into())
}

fn kept_permissions(params: &Value, required: bool) -> Result<Vec<String>, String> {
    match params.get("kept_permissions") {
        None if !required => Ok(vec![]),
        Some(value) => {
            let values: Vec<String> = serde_json::from_value(value.clone())
                .map_err(|_| "self_create_policy_violation")?;
            if values.iter().any(|v| !policy::KEEPABLE_PERMISSIONS.contains(&v.as_str())) {
                return Err("self_create_policy_violation".into());
            }
            Ok(values)
        }
        _ => Err("self_create_policy_violation".into()),
    }
}

fn require_ack(params: &Value) -> Result<(), String> {
    if params.get("acknowledge_risk").and_then(Value::as_bool) != Some(true) {
        return Err(format!("請先確認風險：{RISK_NOTICE}"));
    }
    Ok(())
}

impl MethodHandler {
    pub(crate) async fn handle_self_create_admin(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        let result = self.self_create_admin(method, params, ctx).await;
        match result {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => WsFrame::error_response("", &error),
        }
    }

    async fn self_create_admin(&self, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
        if !METHODS.contains(&method) || !ctx.is_admin() { return Err("需要管理員權限。".into()); }
        if self.resolve_edition_profile().await.is_personal() { return Err("此功能僅限企業版。".into()); }
        let db = self.user_db.read().await.clone().ok_or("無法讀取成員資料。")?;
        crate::mfa::require_admin(&db, &ctx.user_id)?;
        match method {
            "templates.self_create.get" => self.self_create_admin_get(&db).await,
            "templates.self_create.set_settings" => self.self_create_admin_settings(&db, &params, ctx).await,
            "templates.self_create.preview" => {
                let template = company::get(&self.home_dir, template_key(&params)?)
                    .map_err(|_| "self_create_template_unavailable")?;
                let assessment = policy::assess(&template, &kept_permissions(&params, false)?);
                Ok(json!({"eligible": assessment.eligible,
                    "refusals": assessment.refusals.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "forced_off": assessment.forced_off, "forced_denied_tools_count": assessment.forced_denied_tools_count,
                    "kept_permissions": assessment.kept_permissions,
                    "budget_monthly_limit_cents": assessment.budget_monthly_limit_cents,
                    "revision": template.revision, "risk_notice": RISK_NOTICE}))
            }
            "templates.self_create.open" => {
                require_ack(&params)?;
                let key = template_key(&params)?.to_owned();
                let revision = params.get("revision").and_then(Value::as_i64)
                    .filter(|r| *r > 0).ok_or("self_create_template_changed")?;
                let kept = kept_permissions(&params, true)?;
                let home = self.home_dir.clone();
                let actor = ctx.user_id.clone();
                tokio::task::spawn_blocking(move || company::with_current(&home, &key, |template| {
                    if template.revision != revision as u64 { return Err("self_create_template_changed".into()); }
                    let assessment = policy::assess(&template, &kept);
                    if !assessment.eligible {
                        return Err(assessment.refusals.first().map(ToString::to_string)
                            .unwrap_or_else(|| "self_create_policy_violation".into()));
                    }
                    db.open_template_acknowledged(&actor, &key, revision, &assessment.kept_permissions, &assessment.forced_off)?;
                    Ok(json!({"template_key": key, "revision": revision}))
                })).await.map_err(|_| "無法開放範本，請稍後再試。".to_owned())?
            }
            "templates.self_create.close" => {
                let key = template_key(&params)?.to_owned();
                let actor = ctx.user_id.clone();
                tokio::task::spawn_blocking(move || db.close_template_as_admin(&actor, &key))
                    .await.map_err(|_| "無法關閉範本，請稍後再試。".to_owned())??;
                Ok(json!({"closed": true}))
            }
            _ => Err("不允許此操作。".into()),
        }
    }

    async fn self_create_admin_get(&self, db: &UserDb) -> Result<Value, String> {
        let path = self.home_dir.join("config.toml");
        let text = std::fs::read_to_string(path).ok();
        let settings = text.as_ref().and_then(|s| s.parse::<toml::Table>().ok())
            .map(|table| Settings::from_table(&table)).unwrap_or_else(Settings::invalid);
        let valid_openings = db.openings()?;
        let mut openings = vec![];
        for key in db.opening_keys()? {
            let opening = valid_openings.iter().find(|o| o.template_key == key);
            let template = company::get(&self.home_dir, &key).ok();
            let status = match (opening, template.as_ref()) {
                (Some(o), Some(t)) if t.revision != o.revision as u64 => "lapsed",
                (Some(o), Some(t)) if policy::assess(t, &o.kept_permissions).eligible => "open",
                _ => "invalid",
            };
            openings.push(json!({"template_key": key, "revision": opening.map(|o| o.revision),
                "current_revision": template.as_ref().map(|t| t.revision), "status": status,
                "kept_permissions": opening.map(|o| &o.kept_permissions),
                "opened_by": opening.map(|o| &o.opened_by), "opened_at": opening.map(|o| &o.opened_at)}));
        }
        let names = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            let mut registry = self.registry.write().await;
            registry.scan().await.map_err(|_| "無法讀取 AI 員工清單。")?;
            Ok::<_, String>(registry.list().iter().map(|agent| agent.config.agent.name.clone())
                .collect::<std::collections::BTreeSet<_>>())
        }).await.map_err(|_| "AI 員工清單暫時無法使用。")??;
        let mut usage = vec![];
        for user in db.list_users()? {
            let count = db.self_created_for(&user.id)?.iter()
                .filter(|record| record.deleted_at.is_none() && names.contains(&record.agent_name)).count();
            usage.push(json!({"user_id": user.id, "count": count}));
        }
        Ok(json!({"settings": settings, "hash": text.as_ref().map(|s| content_hash(s)),
            "openings": openings, "usage": usage, "risk_notice": RISK_NOTICE}))
    }

    async fn self_create_admin_settings(&self, db: &Arc<UserDb>, params: &Value, ctx: &UserContext) -> Result<Value, String> {
        let path = self.home_dir.join("config.toml");
        let text = std::fs::read_to_string(&path).map_err(|_| "設定讀不到，這次沒有變更。")?;
        let expected = params.get("expected_hash").and_then(Value::as_str).ok_or("請重新讀取設定。")?;
        if expected != content_hash(&text) { return Err("設定已變更，請重新讀取。".into()); }
        let mut table: toml::Table = text.parse().map_err(|_| "設定格式錯誤，這次沒有變更。")?;
        let before = Settings::from_table(&table);
        let mut section = table.get("member_self_create").and_then(toml::Value::as_table)
            .cloned().unwrap_or_default();
        for key in ["enabled", "per_member_limit", "hourly_create_limit", "account_pool"] {
            if let Some(value) = params.get(key) {
                let value = toml::Value::try_from(value).map_err(|_| "設定值格式錯誤。")?;
                section.insert(key.into(), value);
            }
        }
        table.insert("member_self_create".into(), toml::Value::Table(section));
        let after = Settings::from_table(&table);
        if !after.valid { return Err("設定值無效，請確認上限介於 1 至 20 且帳號已設定。".into()); }
        let widening = widens(&before, &after);
        if widening { require_ack(params)?; }
        let db = db.clone();
        let actor = ctx.user_id.clone();
        // Shared CAS + advisory lock. Recheck identity while the write lock is
        // held, and hash the exact preserved text that will take effect.
        let rendered = render_preserving(&text, &table)?;
        let hash = content_hash(&rendered);
        super::config_commit::commit_member_self_create_table(&self.home_dir, expected.to_owned(), &table,
            move || crate::mfa::require_admin(&db, &actor)).await?;
        let mut details = json!({"actor_user_id": ctx.user_id, "before": before, "after": after});
        if widening {
            details["acknowledged_by"] = json!(ctx.user_id);
            details["acknowledged_at"] = json!(chrono::Utc::now().to_rfc3339());
        }
        crate::security_autopilot::audit_and_emit(&self.home_dir,
            &duduclaw_security::audit::AuditEvent::new("member_self_create_settings_changed", "dashboard",
                duduclaw_security::audit::Severity::Warning, details));
        Ok(json!({"hash": hash}))
    }
}
