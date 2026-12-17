//! Only the gateway can attach an ingress snapshot. No webhook data, employee
//! name, credential or display label is projected into an automation prompt.
use super::*;
use crate::approval::payload_hash;
use crate::autopilot_store::AutopilotRuleRow;
use crate::odoo_identity::server::{Server, company_server_from_document};
use duduclaw_auth::odoo_credentials::OdooAssignee;
use serde_json::Map;

pub(crate) const TRIGGER: &str = "odoo_assignee";
const DENIED: &str = "odoo_assignee_denied";
pub(crate) mod consent;
mod policy;
mod scan;
pub(crate) use scan::scan;
const RETRY: &str = "odoo_read_retry";
static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
use policy::*;
const CHANGED: &str = "odoo_assignment_changed";
type Fields = Map<String, Value>;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    section: String,
    poll_connection: Option<String>,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OdooSource")
    }
}

impl Source {
    // Preserve the database identity across credential rotation, transport
    // changes and poll settings. This namespace only denies duplicate ingress.
    pub(crate) fn replay_namespace(home: &Path) -> Option<(String, String)> {
        let doc = toml::Value::Table(read_config_table(home)?);
        let section = payload_hash(&json!(doc.get("odoo")?));
        let server = company_server_from_document(&doc).ok()??;
        let scope = payload_hash(&json!([
            "odoo-database-v1",
            server.destination.trim_end_matches('/'),
            server.db
        ]));
        Some((section, scope))
    }

    pub(crate) fn webhook_source(&self) -> Self {
        Self {
            section: self.section.clone(),
            poll_connection: None,
        }
    }

    pub(crate) fn matches_section(&self, section: &str) -> bool {
        self.section == section
    }

    pub(crate) fn current(&self, home: &Path) -> bool {
        read_config_table(home)
            .and_then(|t| t.get("odoo").cloned())
            .is_some_and(|v| payload_hash(&json!(v)) == self.section)
    }
    pub(crate) fn polled(&self) -> bool {
        self.poll_connection.is_some()
    }

    pub(super) fn new(section: &toml::Value, poll: Option<&OdooConnector>) -> Self {
        Self {
            section: payload_hash(&json!(section)),
            poll_connection: poll.map(|conn| payload_hash(&json!(conn.connection_identity()))),
        }
    }
}

struct Snapshot {
    section: toml::Value,
    config: OdooConfig,
    server: Server,
}

fn snapshot(home: &Path, model: &str, id: i64) -> Check<Snapshot> {
    if !matches!(model, "crm.lead" | "sale.order")
        || id <= 0
        || crate::license_runtime::boot_edition_profile()
            != Some(duduclaw_core::EditionProfile::Enterprise)
    {
        return Err(DENIED);
    }
    let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| DENIED)?;
    duduclaw_odoo::access_policy::OdooAccessConfig::parse_config_toml(&raw).map_err(|_| DENIED)?;
    let doc: toml::Value = toml::from_str(&raw).map_err(|_| DENIED)?;
    let config = OdooConfig::from_toml(doc.as_table().ok_or(DENIED)?);
    let server = company_server_from_document(&doc)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    if !config.member_credentials
        || config.url != server.url
        || config.db != server.db
        || config.uses_json2() != server.json2
        || config.feature_allows_model(model).is_err()
        || !(config.webhook_enabled
            || (polling_active(&config)
                && effective_poll_models(&config).iter().any(|m| m == model)))
    {
        return Err(DENIED);
    }
    Ok(Snapshot {
        section: doc.get("odoo").ok_or(DENIED)?.clone(),
        config,
        server,
    })
}

fn mapping(home: &Path, fp: &str, uid: i64) -> Check<OdooAssignee> {
    crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?
        .odoo_assignee(fp, uid)
        .map_err(|_| DENIED)?
        .ok_or("odoo_member_missing_ambiguous_or_unbound")
}

fn target_allowed(
    home: &Path,
    member: &OdooAssignee,
    model: &str,
    company: i64,
    server: &Server,
) -> Check<()> {
    let target = &member.target;
    if !duduclaw_core::is_valid_agent_id(target)
        || duduclaw_core::is_internal_agent_dir(target)
        || crate::machine_employee::requires_admin_for_id(home, target)
        || crate::personal_visibility::live_personal_owner(home, target)
            .map_err(|_| DENIED)?
            .is_some_and(|owner| owner != member.member)
        || !duduclaw_core::agent_seats::resolve_agent_seat(home, target)
            .map_err(|_| DENIED)?
            .is_some_and(|seat| {
                seat.id == *target
                    && seat.name.as_deref() == Some(target.as_str())
                    && seat.status == "active"
            })
    {
        return Err(DENIED);
    }
    crate::entry_gate::check_task_assignee(home, target).map_err(|_| DENIED)?;
    duduclaw_core::autonomy_gate::check(
        home,
        target,
        duduclaw_core::autonomy_gate::AutonomyPath::Autopilot,
    )
    .map_err(|_| DENIED)?;
    let raw = std::fs::read_to_string(home.join("agents").join(target).join("agent.toml"))
        .map_err(|_| DENIED)?;
    let agent = duduclaw_odoo::AgentOdooConfig::parse_agent_toml(&raw)
        .map_err(|_| DENIED)?
        .unwrap_or_default();
    if !agent.permits_model(model)
        || !agent.permits("read", model)
        || agent
            .url
            .as_ref()
            .is_some_and(|url| !url.is_empty() && url != &server.url)
        || agent
            .db
            .as_ref()
            .is_some_and(|db| !db.is_empty() && db != &server.db)
        || (!agent.company_ids.is_empty()
            && !agent.company_ids.iter().any(|&id| i64::from(id) == company))
    {
        return Err(DENIED);
    }
    Ok(())
}

async fn row(
    conn: &OdooConnector,
    model: &str,
    id: i64,
    fields: &[&str],
    companies: &[i64],
) -> Check<Value> {
    let mut domain = vec![json!(["id", "=", id])];
    let mut kwargs = json!({"fields":fields,"limit":2});
    if !companies.is_empty() {
        kwargs["context"] = json!({"allowed_company_ids":companies});
        if let [company] = companies {
            kwargs["context"]["company_id"] = json!(company);
            domain.push(json!(["company_id", "=", company]));
        }
    }
    let rows = conn
        .execute_kw(model, "search_read", vec![json!(domain)], kwargs)
        .await
        .map_err(remote_error)?;
    conn.verify_io().map_err(|_| CHANGED)?;
    only(&rows, id)
}

async fn read(
    conn: &OdooConnector,
    login: &str,
    model: &str,
    id: i64,
    expected: Option<i64>,
) -> Check<Assignment> {
    let uid = conn.uid.filter(|n| *n > 0).ok_or(ACL)?;
    let user = row(
        conn,
        "res.users",
        uid,
        &["id", "company_ids", "active", "login"],
        &[],
    )
    .await?;
    let allowed = account(&user, login)?;
    let kind = if model == "crm.lead" { "type" } else { "state" };
    let fields = ["id", "user_id", "company_id", "write_date", kind];
    // Discovery uses only this login's active memberships. The authoritative
    // read is always narrowed to the single company on the actual record.
    let company = match expected {
        Some(id) => id,
        None if allowed.len() == 1 => allowed[0],
        None => relation(&row(conn, model, id, &fields, &allowed).await?["company_id"])?,
    };
    if !allowed.contains(&company) {
        return Err("odoo_company_mismatch");
    }
    let record = row(conn, model, id, &fields, &[company]).await?;
    assignment(&record, model, company)
}

fn remote_error(message: String) -> &'static str {
    use duduclaw_odoo::rpc::json2;
    match message.as_str() {
        json2::AUTH_DENIED | json2::LOGIN_MISMATCH | json2::ACL_DENIED => ACL,
        _ => RETRY,
    }
}

// Persist only non-secret identity and policy attributes. A rotated key
// must authenticate again as the same reader, never as a new principal.
fn reader_scope(config: &OdooConfig, fp: &str) -> String {
    payload_hash(&json!([
        fp,
        config.username,
        config.auth_method,
        config.allow_private_network,
        config.poll_enabled,
        config.webhook_enabled,
        config.poll_models,
        config.unblock_models
    ]))
}

fn binding(fp: &str, member: &OdooAssignee) -> String {
    payload_hash(&json!([
        fp,
        member.member,
        member.login,
        member.epoch,
        member.rev,
        member.verified_at,
        member.target,
        member.fallback
    ]))
}

async fn resolve(
    home: &Path,
    model: &str,
    id: i64,
    ingress: Option<(&Source, &str, bool)>,
    rule: &AutopilotRuleRow,
    max_grant: i64,
    frozen: Option<&Fields>,
) -> Check<Fields> {
    let Snapshot {
        section,
        mut config,
        server,
    } = snapshot(home, model, id)?;
    let source = ingress.map(|(source, _, _)| source);
    if let Some(source) = source {
        if source.section != payload_hash(&json!(section))
            || (source.poll_connection.is_none() && !config.webhook_enabled)
            || (source.poll_connection.is_some()
                && (!polling_active(&config)
                    || !effective_poll_models(&config).iter().any(|m| m == model)))
        {
            return Err(CHANGED);
        }
    }
    if let Some(fields) = frozen {
        check_authority(home, rule, fields)?;
    }
    let authority = poll_io_authority(home.to_owned(), section.clone());
    let table = read_config_table(home)
        .filter(|t| t.get("odoo") == Some(&section))
        .ok_or(CHANGED)?;
    let credential = resolve_snapshot_credential(home, &table, &config)
        .await
        .ok_or(DENIED)?;
    let company = OdooConnector::connect_checked(&config, &credential, authority.clone())
        .await
        .map_err(remote_error)?;
    if source
        .and_then(|s| s.poll_connection.as_ref())
        .is_some_and(|key| key != &payload_hash(&json!(company.connection_identity())))
    {
        return Err(CHANGED);
    }
    if !supported(&company.edition_gate.odoo_version, server.json2) {
        return Err(ACL);
    }
    let a = read(&company, &config.username, model, id, None).await?;
    // A webhook timestamp can narrow the authenticated read, never supply
    // the salesperson or company. R2 already stored UUIDs for webhook hints.
    if let Some((source, version, observe_only)) = ingress {
        if observe_only {
            // This receipt can never reach member lookup, consent or dispatch,
            // even if a different consumer installed the witness meanwhile.
            company.verify_io().map_err(|_| CHANGED)?;
            crate::autopilot_store::odoo::observe(home, source, model, id, &a.write)
                .map_err(|_| "odoo_assignment_storage_unavailable")?;
            return Err("odoo_upgrade_baseline");
        }
        let legacy = !source.polled() && uuid::Uuid::parse_str(version).is_ok();
        if !legacy && a.write != version {
            return Err("record_superseded");
        }
    }
    let member = mapping(home, &server.fp, a.uid)?;
    target_allowed(home, &member, model, a.company, &server)?;
    let mut fields = json!({
        "event_id":payload_hash(&json!([server.fp, a.company, model, id, a.write, a.uid])),
        "event":TRIGGER,"section":payload_hash(&json!(section)),"source":reader_scope(&config,&server.fp),
        "model":model,"record_id":id,"kind":a.kind,"write_date":a.write,"company_id":a.company,
        "salesperson":a.uid,"reader":company.uid,"agent_id":member.target,"binding":binding(&server.fp,&member)
    }).as_object().ok_or(ACL)?.clone();
    let conditions: Value = serde_json::from_str(&rule.conditions).map_err(|_| DENIED)?;
    if crate::handlers::validate_autopilot_conditions(&conditions).is_err()
        || !crate::autopilot_engine::evaluate(&conditions, &public_fields(&fields))
    {
        return Err("conditions_unmatched");
    }
    check_target(home, rule, &fields, &member)?;
    if let Some(auth) =
        consent::proof(home, rule, &server.fp, &member, max_grant, frozen.is_none())?
    {
        fields.insert("authorization".into(), auth);
    }
    check_authority(home, rule, &fields)?;
    if frozen.is_some_and(|old| old != &fields) {
        return Err(CHANGED);
    }

    // A company account seeing a row does not prove the member can see it.
    // Authenticate the original personal key, preserving the same server,
    // transport and explicit record company. No principal is inherited.
    let sealer = crate::odoo_credentials::Sealer::load(home).map_err(|_| DENIED)?;
    let key = crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?
        .odoo_assignee_secret(&server.fp, a.uid, &member, &sealer)
        .map_err(|_| DENIED)?;
    config.username = member.login.clone();
    config.auth_method = "api_key".into();
    let path = home.to_owned();
    let expected = fields.clone();
    let current = rule.clone();
    let guard =
        Arc::new(move || authority() && check_authority(&path, &current, &expected).is_ok());
    let personal = OdooConnector::connect_checked(&config, key.as_str(), guard)
        .await
        .map_err(remote_error)?;
    if personal.uid != Some(a.uid)
        || personal.edition_gate.odoo_version != company.edition_gate.odoo_version
        || read(&personal, &member.login, model, id, Some(a.company)).await? != a
    {
        return Err(CHANGED);
    }
    personal.verify_io().map_err(|_| CHANGED)?;
    Ok(fields)
}

fn check_authority(home: &Path, rule: &AutopilotRuleRow, fields: &Fields) -> Check<()> {
    if !crate::autopilot_store::odoo::same_rule(home, rule)
        .map_err(|_| "odoo_assignment_storage_unavailable")?
    {
        return Err(CHANGED);
    }
    let data = |key: &str| fields.get(key).ok_or(DENIED);
    let model = data("model")?.as_str().ok_or(DENIED)?;
    let s = snapshot(home, model, positive(data("record_id")?)?)?;
    if data("section")? != &json!(payload_hash(&json!(s.section)))
        || data("source")? != &json!(reader_scope(&s.config, &s.server.fp))
    {
        return Err(CHANGED);
    }
    let member = mapping(home, &s.server.fp, positive(data("salesperson")?)?)?;
    if data("binding")? != &json!(binding(&s.server.fp, &member))
        || data("agent_id")? != &json!(member.target)
    {
        return Err(CHANGED);
    }
    check_target(home, rule, fields, &member)?;
    if consent::proof(home, rule, &s.server.fp, &member, i64::MAX, false)?.as_ref()
        != fields.get("authorization")
    {
        return Err(CHANGED);
    }
    target_allowed(
        home,
        &member,
        model,
        positive(data("company_id")?)?,
        &s.server,
    )
}

pub(crate) async fn recheck(home: &Path, fields: &Fields, rule: &AutopilotRuleRow) -> Check<()> {
    let model = fields.get("model").and_then(Value::as_str).ok_or(DENIED)?;
    let id = positive(fields.get("record_id").ok_or(DENIED)?)?;
    let _permit = READS.acquire().await.map_err(|_| RETRY)?;
    tokio::time::timeout(
        Duration::from_secs(15),
        resolve(home, model, id, None, rule, i64::MAX, Some(fields)),
    )
    .await
    .map_err(|_| RETRY)?
    .map(|_| ())
}

pub(crate) fn validate(rule: &AutopilotRuleRow, action: &Value) -> Result<(), String> {
    if rule.sequence.is_some()
        || rule.metadata.is_some()
        || action["type"] != "steps"
        || !action["steps"].as_array().is_some_and(|steps| {
            (1..=5).contains(&steps.len())
                && steps.iter().any(|s| s["type"] != "wait")
                && steps.iter().all(|s| {
                    s["type"] == "wait"
                        || (matches!(s["type"].as_str(), Some("delegate" | "run_skill"))
                            && s["target_agent"] == "$odoo_assignee")
                })
        })
    {
        return Err("Odoo requires queued $odoo_assignee actions or waits".into());
    }
    Ok(())
}

pub(crate) fn authorized(
    home: &Path,
    rule: &AutopilotRuleRow,
) -> Check<duduclaw_auth::UserContext> {
    let owner = rule
        .updated_by_user_id
        .as_deref()
        .or(rule.created_by_user_id.as_deref())
        .filter(|id| *id != "system")
        .ok_or(DENIED)?;
    let db = crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    let reader = db
        .live_user_context(owner)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    let action: Value = serde_json::from_str(&rule.action).map_err(|_| DENIED)?;
    if !rule.enabled
        || rule.trigger_event != TRIGGER
        || (!reader.is_admin()
            && (reader.role != duduclaw_auth::UserRole::Manager
                || !db
                    .dept_grants_for_user(owner)
                    .map_err(|_| DENIED)?
                    .iter()
                    .any(|(dept, groups)| {
                        Some(dept.as_str()) == rule.owner_department.as_deref()
                            && groups.contains(&crate::dept_grants::GrantGroup::Automation)
                    })))
        || reader.requires_password_change()
        || db.acl_generation().map_err(|_| DENIED)? != reader.acl_generation
        || crate::handlers::validate_rule_action(&action, rule).is_err()
        || validate(rule, &action).is_err()
    {
        return Err(DENIED);
    }
    Ok(reader)
}

pub(crate) fn scope(
    home: &Path,
    rule: &AutopilotRuleRow,
    fields: &Fields,
    origin: crate::autopilot_engine::EventOrigin,
) -> Result<(), String> {
    if !origin.is_gateway() {
        return Err("origin_untrusted".into());
    }
    check_authority(home, rule, fields).map_err(str::to_string)
}

fn check_target(
    home: &Path,
    rule: &AutopilotRuleRow,
    fields: &Fields,
    member: &OdooAssignee,
) -> Check<()> {
    let reader = authorized(home, rule)?;
    let personal = crate::personal_visibility::live_personal_owner(home, &member.target)
        .map_err(|_| DENIED)?;
    if rule.owner_department.is_some() {
        crate::dept_grants::rules::dept_rule_contained(
            home,
            rule,
            None,
            fields,
            crate::autopilot_engine::EventOrigin::gateway(),
        )
        .map_err(|_| DENIED)?;
        let principal = format!("user:{}", reader.user_id);
        if personal.is_some()
            || reader.owner_only_denied(&member.target)
            || crate::machine_employee::check_target(home, &member.target, Some(&principal))
                .is_err()
        {
            return Err(DENIED);
        }
    } else if personal.is_none()
        && (reader.owner_only_denied(&member.target)
            || !reader.has_agent_access(&member.target, duduclaw_auth::AccessLevel::Operator))
    {
        return Err(DENIED);
    }
    Ok(())
}

pub(crate) fn principal(home: &Path, target: &str) -> Result<Option<String>, String> {
    crate::personal_visibility::live_personal_owner(home, target)
        .map(|owner| owner.map(|user| format!("user:{user}")))
        .map_err(|_| DENIED.to_string())
}

pub(crate) fn bind(
    rule: &AutopilotRuleRow,
    fields: &Fields,
    step: &mut Value,
) -> Result<(), String> {
    if rule.trigger_event == TRIGGER && step["type"] != "wait" {
        if step["target_agent"] != "$odoo_assignee" {
            return Err(DENIED.into());
        }
        step["target_agent"] = fields
            .get("agent_id")
            .filter(|id| id.is_string())
            .ok_or(DENIED)?
            .clone();
    }
    Ok(())
}

pub(crate) async fn lookup(
    home: &Path,
    model: &str,
    id: i64,
    source: (&Source, &str, bool),
    rule: &AutopilotRuleRow,
    max_grant: i64,
    frozen: Option<&Fields>,
) -> Check<Fields> {
    let _permit = READS.acquire().await.map_err(|_| RETRY)?;
    tokio::time::timeout(
        Duration::from_secs(15),
        resolve(home, model, id, Some(source), rule, max_grant, frozen),
    )
    .await
    .map_err(|_| RETRY)?
}

// A company approval may authorize this operation, never the owner's avatar,
// its skill body or its output. The card commits to exact rendered bytes.
// The dispatch path compares it again after owner/skill/rule revalidation.
pub(crate) fn for_card(
    action: &crate::autopilot_approval::FrozenAction,
    fields: &Fields,
) -> Result<crate::autopilot_approval::FrozenAction, String> {
    use crate::autopilot_approval::FrozenAction;
    if !fields.contains_key("authorization") {
        return Ok(action.clone());
    }
    if !crate::autopilot_approval::credential_free(&json!(action)) {
        return Err(DENIED.into());
    }
    let mut public = action.clone();
    if let FrozenAction::RunSkill { skill_hash, .. } = &mut public {
        *skill_hash = None;
    }
    let seal = payload_hash(&json!([fields.get("event_id"), action]));
    match &mut public {
        FrozenAction::Delegate {
            target_agent,
            prompt,
            ..
        }
        | FrozenAction::RunSkill {
            target_agent,
            prompt,
            ..
        } => {
            *target_agent = "$odoo_assignee".into();
            *prompt = format!(
                "Odoo {} #{} · 本人已授權的指派（內容摘要 {seal}）",
                fields.get("model").and_then(Value::as_str).ok_or(DENIED)?,
                fields
                    .get("record_id")
                    .and_then(Value::as_i64)
                    .ok_or(DENIED)?
            );
        }
        _ => return Err(DENIED.into()),
    }
    Ok(public)
}

pub(crate) fn public_fields(fields: &Fields) -> Fields {
    fields
        .iter()
        .filter(|(k, _)| {
            matches!(
                k.as_str(),
                "model" | "record_id" | "kind" | "write_date" | "company_id"
            )
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn personal_card_is_opaque_and_binds_the_exact_skill() {
        use crate::autopilot_approval::FrozenAction;
        let fields = json!({"model":"crm.lead","record_id":42,"authorization":["owner","generation"],"agent_id":"private-avatar"});
        let action = |body: &str| FrozenAction::RunSkill {
            target_agent: "private-avatar".into(),
            skill_name: "sales".into(),
            skill_hash: Some("private-source".into()),
            prompt: body.into(),
            lane: None,
        };
        let first = for_card(&action("private-body"), fields.as_object().unwrap()).unwrap();
        assert!(!json!(first).to_string().contains("private-"));
        assert_ne!(
            first,
            for_card(&action("other-body"), fields.as_object().unwrap()).unwrap()
        );
        assert_eq!(
            json!(public_fields(fields.as_object().unwrap())),
            json!({"model":"crm.lead","record_id":42})
        );
    }

    #[test]
    fn only_dynamic_steps_may_bind_a_target() {
        let mut rule: AutopilotRuleRow = serde_json::from_value(json!({
            "id":"r","name":"sales","enabled":true,"trigger_event":TRIGGER,
            "conditions":"{}","action":"{}","created_at":"","trigger_count":0
        }))
        .unwrap();
        for kind in ["delegate", "run_skill"] {
            let mut action =
                json!({"type":"steps","steps":[{"type":kind,"target_agent":"$odoo_assignee"}]});
            assert!(validate(&rule, &action).is_ok());
            assert!(bind(&rule, &Map::new(), &mut action["steps"][0]).is_err());
            let fields = json!({"agent_id":"sales"});
            bind(&rule, fields.as_object().unwrap(), &mut action["steps"][0]).unwrap();
            assert_eq!(action["steps"][0]["target_agent"], "sales");
            assert!(validate(&rule, &action).is_err());
        }
        rule.owner_department = Some("sales".into());
        let action = json!({"type":"steps","screen":{},"steps":[{"type":"wait","minutes":1},
            {"type":"delegate","require_approval":true,"target_agent":"$odoo_assignee"}]});
        assert!(validate(&rule, &action).is_ok());
    }
}
