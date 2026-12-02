//! Admin-only consistency policy and guards for every generic config writer.
use super::*;
use duduclaw_redaction::config::{ConsistencyConfig, ConsistencyScope, OrganizationAck};

pub(super) const DEDICATED: &str = "請使用跨對話一致代碼的專用設定操作確認風險。";
pub(super) const RISK_NOTICE: &str = "全公司一致代碼會讓不同 AI 員工辨識同一筆資料，也能在既有還原權限允許時還原其他員工遮蔽的資料。這會增加跨員工、跨對話連結個資的風險。";

/// Check path segments, including mixed nested/dotted patches and null deletes.
pub(super) fn refuse_generic_change(params: &Value) -> Result<(), String> {
    fn visit<'a>(value: &'a Value, path: Vec<&'a str>) -> Result<(), String> {
        if path.len() >= 2 && path[0] == "redaction" && path[1] == "consistency" {
            return Err(DEDICATED.into());
        }
        if path.is_empty() || path == ["redaction"] {
            if let Some(fields) = value.as_object() {
                for (key, value) in fields {
                    let mut child = path.clone();
                    child.extend(key.split('.'));
                    visit(value, child)?;
                }
            }
        }
        Ok(())
    }
    visit(params, Vec::new())
}

fn section(root: &toml::Table) -> Result<Option<&toml::Value>, String> {
    match root.get("redaction") {
        None => Ok(None),
        Some(toml::Value::Table(red)) => Ok(red.get("consistency")),
        Some(_) => Err("無法讀取去識別化設定。".into()),
    }
}

pub(super) fn refuse_subtable_change(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    if section(before)? != section(after)? { return Err(DEDICATED.into()); }
    Ok(())
}

pub(super) fn refuse_text_change(before: &str, after: &str) -> Result<(), String> {
    let parse = |s: &str| s.parse::<toml::Table>().map_err(|_| DEDICATED.to_string());
    refuse_subtable_change(&parse(before)?, &parse(after)?)
}

/// The dedicated commit exception must not authorize any sibling setting.
pub(super) fn without_consistency(mut table: toml::Table) -> Result<toml::Table, String> {
    if let Some(red) = table.get_mut("redaction") {
        let red = red.as_table_mut().ok_or("無法讀取去識別化設定。")?;
        red.remove("consistency");
        if red.is_empty() { table.remove("redaction"); }
    }
    Ok(table)
}

impl MethodHandler {
    pub(crate) async fn handle_redaction_consistency(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        match self.redaction_consistency(method, params, ctx).await {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => WsFrame::error_response("", &error),
        }
    }

    async fn redaction_consistency(&self, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
        if !ctx.is_admin() { return Err("需要管理員權限。".into()); }
        super::system_update_config::require_live_admin_at_commit(&self.home_dir, ctx)?;
        let path = self.home_dir.join("config.toml");
        let text = std::fs::read_to_string(&path).map_err(|_| "設定讀不到，這次沒有變更。")?;
        let mut table: toml::Table = text.parse().map_err(|_| "設定格式錯誤，這次沒有變更。")?;
        let hash = super::config_commit::content_hash(&text);
        if method == "redaction.consistency.get" {
            let config: ConsistencyConfig = match section(&table)? {
                Some(value) => value.clone().try_into().map_err(|_| "一致代碼設定格式錯誤。")?,
                None => ConsistencyConfig::default(),
            };
            config.validate().map_err(|e| e.to_string())?;
            return Ok(json!({"consistency": config, "effective_scope": config.effective_scope(),
                "hash": hash, "risk_notice": RISK_NOTICE}));
        }
        if method != "redaction.consistency.set" { return Err("不允許此操作。".into()); }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            expected_hash: String,
            scope: ConsistencyScope,
            categories: Vec<String>,
            #[serde(default)]
            acknowledge_risk: bool,
        }
        let request: Request = serde_json::from_value(params).map_err(|_| "一致代碼設定格式錯誤。")?;
        if request.expected_hash != hash { return Err("設定已變更，請重新讀取。".into()); }
        if request.scope == ConsistencyScope::Organization && !request.acknowledge_risk {
            return Err(format!("請先確認風險：{RISK_NOTICE}"));
        }
        // An already-confirmed deployment must never silently replace a lost
        // root while saving an unrelated category change.
        let previously_confirmed = section(&table)?.and_then(|value|
            value.clone().try_into::<ConsistencyConfig>().ok())
            .is_some_and(|config| config.effective_scope() == ConsistencyScope::Organization);
        let config = ConsistencyConfig {
            categories: request.categories,
            scope: request.scope,
            organization_ack: if request.scope == ConsistencyScope::Organization {
                Some(OrganizationAck { by: ctx.user_id.clone(), at: Utc::now().to_rfc3339() })
            } else { None },
        };
        config.validate().map_err(|e| e.to_string())?;
        if config.scope == ConsistencyScope::Organization && config.effective_scope() != config.scope {
            return Err("無法確認管理員身分。".into());
        }
        table.entry("redaction").or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut().ok_or("無法讀取去識別化設定。")?
            .insert("consistency".into(), toml::Value::try_from(&config).map_err(|_| "無法儲存一致代碼設定。")?);
        let rcfg: duduclaw_redaction::RedactionConfig = table.get("redaction").unwrap().clone()
            .try_into().map_err(|_| "去識別化設定格式錯誤。")?;
        rcfg.validate().map_err(|e| e.to_string())?;
        let new_hash = super::config_commit::content_hash(&super::config_commit::render_preserving(&text, &table)?);
        let home = self.home_dir.clone();
        let actor = ctx.clone();
        let organization = config.scope == ConsistencyScope::Organization;
        // Build the exact runtime before publishing. A failed build must not
        // leave a newly narrowed config with the old, wider live manager.
        let manager = tokio::task::spawn_blocking(move || {
            let mut manager = None;
            super::config_commit::commit_redaction_consistency_table(&home, &request.expected_hash, &table, || {
                super::system_update_config::require_live_admin_at_commit(&home, &actor)?;
                if organization {
                    if previously_confirmed {
                        duduclaw_redaction::vault::key::load_organization(&home.join("redaction"))
                            .map_err(|_| "無法讀取全公司代碼金鑰，這次沒有變更。")?;
                    } else {
                        duduclaw_redaction::vault::key::initialize_organization(&home.join("redaction"))
                            .map_err(|_| "無法建立或讀取全公司代碼金鑰。")?;
                    }
                }
                if rcfg.enabled {
                    manager = Some(crate::redaction_integration::build_manager_from_home(&home, rcfg)
                        .map_err(|_| "無法套用去識別化設定，這次沒有變更。")?);
                }
                Ok(())
            })?;
            Ok::<_, String>(manager)
        }).await.map_err(|_| "無法儲存設定，請稍後重試。")??;
        self.swap_redaction_manager(manager).await;
        self.set_redaction_poison(None).await;
        crate::security_autopilot::audit_and_emit(&self.home_dir,
            &duduclaw_security::audit::AuditEvent::new("redaction_consistency_changed", "dashboard",
                duduclaw_security::audit::Severity::Warning, json!({"actor_user_id": ctx.user_id, "consistency": config})));
        Ok(json!({"success": true, "applied": true, "hash": new_hash, "consistency": config}))
    }
}
