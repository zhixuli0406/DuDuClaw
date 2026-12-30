//! Browser-only per-employee Odoo consent, separate from connection secrets.
use super::*;
use super::odoo_access_rpc::access_error_response;
use duduclaw_odoo::{AgentOdooConfig, access_policy::OdooAccessConfig};
use duduclaw_odoo::module_policy::{HighRiskActionPolicy, OdooHighRiskActions, OdooModulePermissions, deserialize_amount_cap};
use duduclaw_security::audit::{AuditEvent, Severity, try_append_audit_event};
use serde::Deserialize;

const LOGIN: &str = "請以管理員帳號登入瀏覽器後管理 Odoo 權限。";
const INVALID: &str = "AI 的 Odoo 權限參數無效。";
const RISK: &str = "放寬 AI 的 Odoo 權限或使用請求者帳號，須確認已了解風險。";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetAgentAccess {
    agent_id: String,
    permission_override: Option<String>,
    act_as_requester: Option<bool>,
    module_permissions: Option<OdooModulePermissions>,
    read_only_models: Option<Vec<String>>,
    high_risk_actions: Option<HighRiskPatch>,
    #[serde(default)]
    acknowledge_risk: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HighRiskPatch {
    #[serde(default, deserialize_with = "present_policy")]
    post: Option<HighRiskActionPolicy>,
    #[serde(default, deserialize_with = "present_policy")]
    unpost: Option<HighRiskActionPolicy>,
    #[serde(default, deserialize_with = "present_policy")]
    confirm: Option<HighRiskActionPolicy>,
    #[serde(default, deserialize_with = "present_cap")]
    auto_approve_max_amount: Option<Option<f64>>,
}

fn present_policy<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<HighRiskActionPolicy>, D::Error> {
    HighRiskActionPolicy::deserialize(d).map(Some)
}

fn present_cap<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    deserialize_amount_cap(d).map(Some)
}

pub(super) fn summary(agent: &AgentOdooConfig, company: &OdooAccessConfig) -> Value {
    json!({
        "permission_override":agent.permission_override.as_deref().unwrap_or("inherit"),
        "act_as_requester":agent.act_as_requester,
        "module_permissions":agent.module_permissions,
        "effective_module_permissions":OdooModulePermissions::effective(company.module_permissions, agent.module_permissions),
        "read_only_models":agent.read_only_models,
        "effective_read_only_models":company.effective_read_only_models(agent),
        "high_risk_actions":{
            "post":agent.high_risk_actions.post,
            "unpost":agent.high_risk_actions.unpost,
            "confirm":agent.high_risk_actions.confirm,
            "auto_approve_max_amount":agent.high_risk_actions.auto_approve_max_amount,
        },
    })
}

pub(super) fn widens(before: &AgentOdooConfig, after: &AgentOdooConfig) -> bool {
    (after.act_as_requester && !before.act_as_requester)
        || after.permission_override_mode().restriction_rank() < before.permission_override_mode().restriction_rank()
        || OdooModulePermissions::widens(before.module_permissions, after.module_permissions)
        || before.read_only_models.iter().any(|model| !after.read_only_models.contains(model))
        || before.high_risk_actions.widens(after.high_risk_actions)
}

fn parse_agent(table: &toml::Table) -> Result<AgentOdooConfig, String> {
    Ok(AgentOdooConfig::from_table(table)?.unwrap_or_default())
}

fn require_ack(before: &AgentOdooConfig, after: &AgentOdooConfig, company: &OdooAccessConfig,
    acknowledged: bool,
) -> Result<(), String> {
    let mut inherited = before.clone();
    inherited.module_permissions = before.module_permissions.or(company.module_permissions);
    let mut next = after.clone();
    next.module_permissions = after.module_permissions.or(company.module_permissions);
    if !acknowledged && widens(&inherited, &next) { return Err(RISK.into()); }
    Ok(())
}

fn read_company(home: &Path) -> Result<OdooAccessConfig, String> {
    let raw = super::config_commit::read_text_or_empty(&home.join("config.toml"))?;
    OdooAccessConfig::parse_config_toml(&raw)
}

impl MethodHandler {
    pub(crate) async fn handle_odoo_agent_access_set(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let result = self.set_odoo_agent_access(params, ctx).await;
        match result {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => access_error_response(&error),
        }
    }

    async fn set_odoo_agent_access(&self, params: Value, ctx: &UserContext) -> Result<Value, String> {
        // An AI/internal context or an API key cannot manufacture browser
        // provenance by supplying a session id in RPC parameters.
        if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession {
            return Err(LOGIN.into());
        }
        let session = crate::google_personal::session_for(&ctx.user_id).map_err(|_| LOGIN.to_owned())?;
        let db = self.user_db.read().await.clone().ok_or(LOGIN)?;
        super::odoo_access_rpc::fresh(&db, ctx, &session)?;
        if params.as_object().is_some_and(|p| p.values().any(Value::is_null)) {
            return Err(INVALID.into());
        }
        let args: SetAgentAccess = serde_json::from_value(params).map_err(|_| INVALID.to_owned())?;
        if !is_valid_agent_id(&args.agent_id)
            || (args.permission_override.is_none() && args.act_as_requester.is_none()
                && args.module_permissions.is_none() && args.read_only_models.is_none() && args.high_risk_actions.is_none())
            || args.permission_override.as_deref().is_some_and(|s| !matches!(s, "inherit" | "engine" | "read_only"))
        {
            return Err(INVALID.into());
        }
        let path = crate::agent_files::file_path(&self.home_dir, &args.agent_id, &crate::agent_files::FileKey::AgentToml)?;
        {
            let registry = self.registry.read().await;
            let agent = registry.get(&args.agent_id).ok_or("Agent not found")?;
            if agent.dir.join("agent.toml") != path { return Err("Agent directory mismatch".into()); }
        }
        let raw = super::config_commit::read_regular_config(&path).map_err(|_| INVALID.to_owned())?;
        let mut table: toml::Table = raw.parse().map_err(|_| INVALID.to_owned())?;
        let before = parse_agent(&table)?;
        let section = super::config_commit::table_at_mut(&mut table, &["odoo"])?;
        if let Some(mode) = &args.permission_override {
            section.insert("permission_override".into(), toml::Value::String(mode.clone()));
        }
        if let Some(requester) = args.act_as_requester {
            section.insert("act_as_requester".into(), toml::Value::Boolean(requester));
        }
        if let Some(permissions) = args.module_permissions {
            section.insert("module_permissions".into(), toml::Value::try_from(permissions).map_err(|_| INVALID)?);
        }
        if let Some(models) = &args.read_only_models {
            section.insert("read_only_models".into(), toml::Value::try_from(models).map_err(|_| INVALID)?);
        }
        if let Some(patch) = args.high_risk_actions {
            let old = before.high_risk_actions;
            let next = OdooHighRiskActions {
                post: patch.post.unwrap_or(old.post),
                unpost: patch.unpost.unwrap_or(old.unpost),
                confirm: patch.confirm.unwrap_or(old.confirm),
                auto_approve_max_amount: patch.auto_approve_max_amount.unwrap_or(old.auto_approve_max_amount),
            };
            section.insert("high_risk_actions".into(), toml::Value::try_from(next).map_err(|_| INVALID)?);
        }
        let after = parse_agent(&table)?;
        let company = read_company(&self.home_dir)?;
        require_ack(&before, &after, &company, args.acknowledge_risk)?;
        let hash = super::config_commit::content_hash(&raw);
        let commit = crate::agent_files::writer::Commit {
            home: &self.home_dir,
            agent_id: &args.agent_id,
            key: crate::agent_files::FileKey::AgentToml,
            expected_hash: Some(&hash),
            meta: crate::agent_files::writer::CommitMeta::new(&ctx.user_id, "odoo.agent_access_set"),
            baseline: crate::agent_files::writer::Baseline::Accept,
        };
        let outcome = crate::agent_files::writer::commit_odoo_agent_access(
            &self.registry, commit, &table, |current, rendered| {
                let actor = super::odoo_access_rpc::fresh(&db, ctx, &session)?;
                crate::agent_files::file_path(&self.home_dir, &args.agent_id, &crate::agent_files::FileKey::AgentToml)?;
                // Audit the actual artifact validated by the writer under its
                // lock, never merely the caller's proposed table.
                let before = parse_agent(&current.parse::<toml::Table>().map_err(|_| INVALID.to_owned())?)?;
                let after = parse_agent(&rendered.parse::<toml::Table>().map_err(|_| INVALID.to_owned())?)?;
                let company = read_company(&self.home_dir)?;
                require_ack(&before, &after, &company, args.acknowledge_risk)?;
                let before = summary(&before, &company);
                let after = summary(&after, &company);
                try_append_audit_event(&self.home_dir, &AuditEvent::new(
                    "odoo_agent_access_changed", &args.agent_id, Severity::Info,
                    json!({"actor_user_id":actor.user_id,"agent_id":args.agent_id,
                        "before":before,"after":after,"acknowledged":args.acknowledge_risk,"phase":"before_commit"}),
                )).map_err(|_| "無法寫入 Odoo 權限稽核，這次沒有變更設定。".to_owned())
            },
            || {
                super::odoo_access_rpc::fresh(&db, ctx, &session)?;
                crate::agent_files::file_path(&self.home_dir, &args.agent_id, &crate::agent_files::FileKey::AgentToml)?;
                Ok(())
            },
        ).await.map_err(|e| e.message())?;
        if outcome.registry_reloaded && !outcome.unchanged {
            let _ = crate::channel_reply::agent_config_events().send(args.agent_id.clone());
        }
        let mut response = summary(&after, &company);
        response["success"] = json!(true);
        response["agent_id"] = json!(args.agent_id);
        response["hot_reloaded"] = json!(outcome.registry_reloaded);
        Ok(response)
    }
}
