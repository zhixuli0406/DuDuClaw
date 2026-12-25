//! Write-side validation and live trigger/step department containment.

use serde_json::Value;

use super::*;
use crate::autopilot_store::AutopilotRuleRow;

const DENIED: &str = "permission denied";

struct DepartmentNotifyCandidate {
    channel: String,
    chat_id: String,
    kind: &'static str,
    agent_id: Option<String>,
}

#[derive(serde::Serialize)]
pub(crate) struct DepartmentNotifyDestination {
    channel: String,
    chat_id: String,
    kind: &'static str,
    agent_id: Option<String>,
    label: String,
}

// Display only: never use this lenient projection to authorize a destination.
fn notify_agent_display_name(agent_dir: &std::path::Path) -> String {
    let info = duduclaw_core::agent_toml::load(agent_dir).agent;
    let name = info.as_ref().and_then(|info| info.display_name.as_deref())
        .map(str::trim).filter(|name| !name.is_empty()).unwrap_or("AI 員工");
    duduclaw_core::truncate_chars(name, 40)
}

pub(crate) async fn department_notify_destinations(
    h: &MethodHandler, view: Option<&DeptGrantView>, department: &str, owner: &str,
) -> Result<Vec<DepartmentNotifyDestination>, String> {
    let candidates = department_notify_candidates(h, view, department, owner).await?;
    Ok(candidates.into_iter().map(|candidate| {
        let channel_label = notify_channel_label(&candidate.channel);
        let label = if let Some(agent) = candidate.agent_id.as_deref() {
            let name = notify_agent_display_name(&h.home_dir().join("agents").join(agent));
            format!("{name} 的通知對象（{channel_label}）")
        } else {
            format!("我的 {channel_label} 私訊")
        };
        DepartmentNotifyDestination {
            channel: candidate.channel, chat_id: candidate.chat_id,
            kind: candidate.kind, agent_id: candidate.agent_id, label,
        }
    }).collect())
}

fn notify_channel_label(channel: &str) -> &'static str {
    match channel {
        "telegram" => "Telegram",
        "line" => "LINE",
        "discord" => "Discord",
        "slack" => "Slack",
        "whatsapp" => "WhatsApp",
        "feishu" => "飛書",
        "googlechat" => "Google Chat",
        "teams" => "Microsoft Teams",
        "wecom" => "企業微信",
        "dingtalk" => "釘釘",
        "webchat" => "網頁聊天",
        _ => "通知通道",
    }
}

/// The complete save-time candidate set, also used by the rule dialog.
/// `owner` is the authenticated user for the picker, or the effective rule
/// owner (`autopilot_approval::task_owner`) for updates. Never accept a
/// caller-supplied user id. Any read error discards the whole result,
/// including destinations that already matched.
async fn department_notify_candidates(
    h: &MethodHandler, view: Option<&DeptGrantView>, department: &str, owner: &str,
) -> Result<Vec<DepartmentNotifyCandidate>, String> {
    if !duduclaw_core::is_valid_department(department)
        || view.is_some_and(|v| v.is_empty()
            || !v.departments_for(GrantGroup::Automation).iter().any(|d| d == department))
    { return Err(DENIED.into()); }
    let admin_targets;
    let targets = if let Some(view) = view { view } else {
        admin_targets = DeptGrantView::load_targets(h).await.ok_or(DENIED)?;
        &admin_targets
    };
    let db = h.user_db().await.ok_or(DENIED)?;
    let own_destinations = db.verified_dm_destinations_for_user(owner).map_err(|_| DENIED)?;
    let mut destinations = Vec::new();
    let mut seen = BTreeSet::new();
    for destination in own_destinations {
        if !seen.insert((destination.channel.clone(), destination.channel_user_id.clone())) { continue; }
        destinations.push(DepartmentNotifyCandidate {
            channel: destination.channel, chat_id: destination.channel_user_id,
            kind: "self", agent_id: None,
        });
    }
    // Read ownership even for an empty registry; unreadable is never empty.
    let owners = crate::personal_visibility::personal_owners(h.home_dir()).map_err(|_| DENIED)?;
    let mut authoritative = false;
    for agent in targets.loaded_agents.keys() {
        if owners.contains_key(agent)
            || grant_target_department(targets, agent).map_err(|_| DENIED)?.as_deref() != Some(department)
        { continue; }
        authoritative = true;
        let destination = crate::goal_notify::try_agent_notify_target(h.home_dir(), agent)
            .map_err(|_| DENIED)?;
        let Some((channel, chat_id)) = destination else { continue; };
        if !seen.insert((channel.clone(), chat_id.clone())) { continue; }
        destinations.push(DepartmentNotifyCandidate {
            channel, chat_id, kind: "agent", agent_id: Some(agent.clone()),
        });
    }
    // Admin department saves require at least one authoritative employee too.
    if view.is_none() && !authoritative { return Err(DENIED.into()); }
    Ok(destinations)
}

/// `None` is the Admin path, selected only by the authenticated RPC context.
/// Apply containment to the shared builder's validated, normalized row,
/// including fields omitted by an update.
pub(crate) async fn validate_department_rule(
    h: &MethodHandler, view: Option<&DeptGrantView>, row: &AutopilotRuleRow,
) -> Result<(), String> {
    validate_department_rule_inner(h, view, row, None).await
}

/// Validate a department rule update against the previous effective owner and
/// action. Cross-owner updates may use department employee targets, may never
/// replace the notify destination with the editor's own personal DM, and may
/// preserve an unchanged personal DM only while disabling the rule and only
/// when the previous owner remains active and eligible at or below the caller's
/// privilege tier (never letting a Manager borrow an Admin's DM).
pub(crate) async fn validate_department_rule_update(
    h: &MethodHandler,
    view: Option<&DeptGrantView>,
    previous_owner: Option<&str>,
    previous_action: &str,
    row: &AutopilotRuleRow,
) -> Result<(), String> {
    validate_department_rule_inner(h, view, row, Some((previous_owner, previous_action))).await
}

async fn validate_department_rule_inner(
    h: &MethodHandler,
    view: Option<&DeptGrantView>,
    row: &AutopilotRuleRow,
    previous: Option<(Option<&str>, &str)>,
) -> Result<(), String> {
    let department = row.owner_department.as_deref().ok_or(DENIED)?;
    if !duduclaw_core::is_valid_department(department)
        || view.is_some_and(|v| v.is_empty()
            || !v.departments_for(GrantGroup::Automation).iter().any(|d| d == department))
        || !(matches!(row.trigger_event.as_str(), "task_created" | "task_updated"
            | "task_status_changed" | crate::odoo_events::assignee::TRIGGER) || crate::approval::lifecycle::is_trigger(&row.trigger_event))
        || row.sequence.is_some() || row.metadata.is_some()
    { return Err(DENIED.into()); }
    let admin_targets;
    let targets = if let Some(view) = view { view } else {
        admin_targets = DeptGrantView::load_targets(h).await.ok_or(DENIED)?;
        &admin_targets
    };
    // Unlike the caller-dependent ACL shortcut, even the personal employee's
    // own Admin/Manager cannot put it in a shared department rule.
    let owners = crate::personal_visibility::personal_owners(h.home_dir()).map_err(|_| DENIED)?;
    let target_in_department = |agent: &str| -> Result<bool, String> {
        Ok(!owners.contains_key(agent)
            && grant_target_department(targets, agent).map_err(|_| DENIED)?.as_deref() == Some(department))
    };
    if view.is_none() {
        let mut authoritative = false;
        for agent in targets.loaded_agents.keys() {
            authoritative |= target_in_department(agent)?;
        }
        if !authoritative { return Err(DENIED.into()); }
    }

    let action: Value = serde_json::from_str(&row.action).map_err(|_| DENIED)?;
    // The shared save validator has checked the normalized envelope, templates,
    // screen, window and run policy. Only department containment remains here.
    let steps = action.get("steps").and_then(Value::as_array).ok_or(DENIED)?;
    let mut notify_destinations = None;
    for step in steps {
        if step.get("type").and_then(Value::as_str) == Some("wait") { continue; }
        match step.get("type").and_then(Value::as_str) {
            Some("delegate" | "run_skill" | "create_task") => {
                let target = step.get("target_agent").and_then(Value::as_str).ok_or(DENIED)?;
                if row.trigger_event==crate::odoo_events::assignee::TRIGGER && target=="$odoo_assignee"{continue;}
                if !target_in_department(target)? || view.is_some_and(|v|
                    !department_grant_allows(v, target, GrantGroup::Automation, GrantAction::Create))
                { return Err(DENIED.into()); }
            }
            Some("notify" | "proactive_notify") => {
                let channel = step.get("channel").and_then(Value::as_str).ok_or(DENIED)?;
                let chat_id = step.get("chat_id").and_then(Value::as_str).ok_or(DENIED)?;
                if notify_destinations.is_none() {
                    let owner = crate::autopilot_approval::task_owner(row).ok_or(DENIED)?;
                    notify_destinations = Some(
                        allowed_notify_candidates(h, view, department, owner, row, &action, previous).await?
                    );
                }
                if !notify_destinations.as_ref().ok_or(DENIED)?.iter()
                    .any(|dest| dest.channel == channel && dest.chat_id == chat_id)
                { return Err(DENIED.into()); }
            }
            _ => return Err(DENIED.into()),
        }
    }
    Ok(())
}

async fn allowed_notify_candidates(
    h: &MethodHandler,
    view: Option<&DeptGrantView>,
    department: &str,
    owner: &str,
    row: &AutopilotRuleRow,
    current_action: &Value,
    previous: Option<(Option<&str>, &str)>,
) -> Result<Vec<DepartmentNotifyCandidate>, String> {
    let mut candidates = department_notify_candidates(h, view, department, owner).await?;
    let Some((previous_owner, previous_action_raw)) = previous else {
        return Ok(candidates);
    };
    let previous_action: Value = serde_json::from_str(previous_action_raw).map_err(|_| DENIED)?;
    let previous_has_foreign_dm =
        action_has_notify_outside_candidates(&previous_action, &candidates)?;
    if previous_owner == Some(owner) && !previous_has_foreign_dm {
        return Ok(candidates);
    }
    // Cross-owner updates (or rules that still carry another user's personal DM)
    // must never replace the notify destination with the editor's own DM.
    candidates.retain(|dest| dest.kind == "agent");
    if !row.enabled && current_action == &previous_action {
        if let Some(prev) = previous_owner {
            if previous_owner_dm_preservable(h, view, department, prev).await? {
                let db = h.user_db().await.ok_or(DENIED)?;
                let prev_dms = db.verified_dm_destinations_for_user(prev).map_err(|_| DENIED)?;
                for destination in prev_dms {
                    if candidates.iter().any(|dest|
                        dest.channel == destination.channel && dest.chat_id == destination.channel_user_id)
                    {
                        continue;
                    }
                    candidates.push(DepartmentNotifyCandidate {
                        channel: destination.channel,
                        chat_id: destination.channel_user_id,
                        kind: "self",
                        agent_id: None,
                    });
                }
            }
        }
    }
    Ok(candidates)
}

fn action_has_notify_outside_candidates(
    action: &Value,
    candidates: &[DepartmentNotifyCandidate],
) -> Result<bool, String> {
    let steps = action.get("steps").and_then(Value::as_array).ok_or(DENIED)?;
    for step in steps {
        if !matches!(step.get("type").and_then(Value::as_str), Some("notify" | "proactive_notify")) {
            continue;
        }
        let channel = step.get("channel").and_then(Value::as_str).ok_or(DENIED)?;
        let chat_id = step.get("chat_id").and_then(Value::as_str).ok_or(DENIED)?;
        if !candidates.iter().any(|dest| dest.channel == channel && dest.chat_id == chat_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn previous_owner_dm_preservable(
    h: &MethodHandler,
    view: Option<&DeptGrantView>,
    department: &str,
    prev: &str,
) -> Result<bool, String> {
    if prev.trim().is_empty() || prev == "system" || prev.chars().any(char::is_control) {
        return Ok(false);
    }
    let is_personal = h.resolve_edition_profile().await.is_personal();
    let db = h.user_db().await.ok_or(DENIED)?;
    let user = db.get_user(prev).map_err(|_| DENIED)?;
    let Some(user) = user else { return Ok(false); };
    if user.status != UserStatus::Active {
        return Ok(false);
    }
    match user.role {
        // A department-scoped Manager (view.is_some()) must never borrow or
        // preserve an Admin's personal DM destination.
        UserRole::Admin => Ok(view.is_none()),
        UserRole::Manager => {
            if is_personal {
                return Ok(false);
            }
            let grants = db.dept_grants_for_user(prev).map_err(|_| DENIED)?;
            Ok(grants.iter().any(|(dept, groups)|
                dept == department && groups.contains(&GrantGroup::Automation)))
        }
        UserRole::Employee => Ok(false),
    }
}


/// Fixed codes only: callers must never persist event data on a denial.
pub(crate) fn dept_rule_contained(
    home: &std::path::Path, rule: &AutopilotRuleRow, step: Option<&Value>,
    fields: &serde_json::Map<String, Value>, origin: crate::autopilot_engine::EventOrigin,
) -> Result<(), String> {
    if !origin.is_gateway() { return Err("origin_untrusted".into()); }
    let department = rule.owner_department.as_deref().ok_or("department_missing")?;
    if !duduclaw_core::is_valid_department(department) {
        return Err("department_invalid".into());
    }
    if rule.sequence.is_some() || rule.metadata.is_some() {
        return Err("trigger_unsupported".into());
    }
    let subject = match rule.trigger_event.as_str() {
        "task_created" | "task_updated" | "task_status_changed" =>
            fields.get("task").and_then(|v| v.get("assigned_to")),
        crate::odoo_events::assignee::TRIGGER=>fields.get("agent_id"),
        event if crate::approval::lifecycle::is_trigger(event) => fields.get("agent_id"),
        _ => return Err("trigger_unsupported".into()),
    }.and_then(Value::as_str).ok_or("subject_missing")?;
    if !duduclaw_core::is_valid_agent_id(subject) {
        return Err("subject_invalid".into());
    }
    if duduclaw_agent::skill_loader::try_authoritative_department(home, subject)
        .map_err(|_| "subject_unavailable")?.as_deref() != Some(department)
    {
        return Err("subject_outside_department".into());
    }
    let check=|step:&Value| {
        let mut bound=step.clone();
        if rule.trigger_event==crate::odoo_events::assignee::TRIGGER && bound["type"]!="wait" {
            if bound["target_agent"]=="$odoo_assignee" { crate::odoo_events::assignee::bind(rule,fields,&mut bound)?; }
            if bound["target_agent"]!=subject {return Err("target_invalid".into());}
        }
        contained_step(home,rule,department,&bound)
    };
    if let Some(step) = step {
        return check(step);
    }
    let action: Value = serde_json::from_str(&rule.action).map_err(|_| "action_invalid")?;
    if action.get("type").and_then(Value::as_str) != Some("steps") {
        return Err("action_invalid".into());
    }
    let steps = action.get("steps").and_then(Value::as_array).ok_or("action_invalid")?;
    if steps.is_empty() || steps.len() > 5 { return Err("action_invalid".into()); }
    for step in steps { check(step)?; }
    Ok(())
}

pub(crate) fn contained_step(
    home: &std::path::Path, rule: &AutopilotRuleRow, department: &str, step: &Value,
) -> Result<(), String> {
    let kind = step.get("type").and_then(Value::as_str).ok_or("step_unsupported")?;
    if kind == "wait" { return Ok(()); }
    if !matches!(kind, "delegate" | "run_skill" | "create_task" | "notify" | "proactive_notify") {
        return Err("step_unsupported".into());
    }
    let owners = crate::personal_visibility::personal_owners(home).map_err(|_| "targets_unavailable")?;
    let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| "targets_unavailable")?;
    let config: toml::Value = raw.parse().map_err(|_| "targets_unavailable")?;
    let general = config.get("general").map(|v| v.as_table().ok_or("targets_unavailable")).transpose()?;
    let default_id = general.and_then(|v| v.get("default_agent"))
        .map(|v| v.as_str().ok_or("targets_unavailable")).transpose()?.unwrap_or("");
    let target_in_department = |agent: &str| -> Result<bool, String> {
        if !duduclaw_core::is_valid_agent_id(agent) || matches!(agent, "main" | "default")
            || agent == default_id || owners.contains_key(agent) {
            return Ok(false);
        }
        let raw = std::fs::read_to_string(home.join("agents").join(agent).join("agent.toml"))
            .map_err(|_| "targets_unavailable")?;
        let config: toml::Value = raw.parse().map_err(|_| "targets_unavailable")?;
        let info = config.get("agent").ok_or("targets_unavailable")?;
        let role: AgentRole = info.get("role").ok_or("targets_unavailable")?.clone()
            .try_into().map_err(|_| "targets_unavailable")?;
        let name = info.get("name").and_then(toml::Value::as_str).ok_or("targets_unavailable")?;
        if role == AgentRole::Main || name == default_id { return Ok(false); }
        Ok(duduclaw_agent::skill_loader::try_authoritative_department(home, agent)
            .map_err(|_| "targets_unavailable")?.as_deref() == Some(department))
    };
    if matches!(kind, "delegate" | "run_skill" | "create_task") {
        let target = step.get("target_agent").and_then(Value::as_str).ok_or("target_invalid")?;
        return if target_in_department(target)? { Ok(()) } else { Err("target_outside_department".into()) };
    }
    let channel = step.get("channel").and_then(Value::as_str).ok_or("destination_invalid")?;
    let chat = step.get("chat_id").and_then(Value::as_str).ok_or("destination_invalid")?;
    let owner = crate::autopilot_approval::task_owner(rule).ok_or("owner_missing")?;
    let db = crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| "owner_unavailable")?.ok_or("owner_unavailable")?;
    let user = db.get_user(owner).map_err(|_| "owner_unavailable")?;
    let grants = db.dept_grants_for_user(owner).map_err(|_| "owner_unavailable")?;
    let destinations = db.verified_dm_destinations_for_user(owner).map_err(|_| "owner_unavailable")?;
    let eligible = user.is_some_and(|u| u.status == UserStatus::Active &&
        (u.role == UserRole::Admin || (u.role == UserRole::Manager && grants.iter()
            .any(|(dept, groups)| dept == department && groups.contains(&GrantGroup::Automation)))));
    let mut allowed = eligible && destinations.iter()
        .any(|d| d.channel == channel && d.channel_user_id == chat);
    // Enumerate live directory ids, never a cached registry. Read the entire
    // candidate set even after a match: unreadable authority fails closed.
    for entry in std::fs::read_dir(home.join("agents")).map_err(|_| "targets_unavailable")? {
        let entry = entry.map_err(|_| "targets_unavailable")?;
        let kind = entry.file_type().map_err(|_| "targets_unavailable")?;
        if !kind.is_dir() && !kind.is_symlink() { continue; }
        let Ok(agent) = entry.file_name().into_string() else { continue; };
        if duduclaw_core::is_internal_agent_dir(&agent) || !duduclaw_core::is_valid_agent_id(&agent) {
            continue;
        }
        if !entry.path().join("agent.toml").try_exists().map_err(|_| "targets_unavailable")? {
            continue;
        }
        if !target_in_department(&agent)? { continue; }
        let destination = crate::goal_notify::try_agent_notify_target(home, &agent)
            .map_err(|_| "targets_unavailable")?;
        allowed |= destination.is_some_and(|(ch, id)| ch == channel && id == chat);
    }
    if allowed { Ok(()) } else { Err("destination_outside_department".into()) }
}


/// Owner notices require current Automation authority, even if another employee
/// happens to share the same notification destination.
pub(crate) fn owner_notice_targets(
    home: &std::path::Path, rule: &AutopilotRuleRow, department: &str,
) -> Result<Vec<(String, String)>, String> {
    let owner = crate::autopilot_approval::task_owner(rule).ok_or("scope_denied")?;
    let db = crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| "scope_denied")?.ok_or("scope_denied")?;
    let user = db.get_user(owner).map_err(|_| "scope_denied")?.ok_or("scope_denied")?;
    let grants = db.dept_grants_for_user(owner).map_err(|_| "scope_denied")?;
    if user.status != UserStatus::Active || !(user.role == UserRole::Admin
        || (user.role == UserRole::Manager && grants.iter().any(|(dept, groups)|
            dept == department && groups.contains(&GrantGroup::Automation))))
    { return Err("scope_denied".into()); }
    let targets = db.verified_dm_destinations_for_user(owner).map_err(|_| "scope_denied")?;
    Ok(targets.into_iter().map(|d| (d.channel, d.channel_user_id)).collect())
}

#[cfg(test)]
pub(crate) mod runtime_tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn employee(home: &std::path::Path, id: &str, department: &str) {
        let dir = home.join("agents").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        if !home.join("users.db").exists() {
            duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
        }
        if !home.join("config.toml").exists() {
            std::fs::write(home.join("config.toml"), "[general]\ndefault_agent = 'main'\n").unwrap();
        }
        let path = dir.join("agent.toml");
        let mut config: toml::Value = std::fs::read_to_string(&path).unwrap_or_default().parse().unwrap();
        let info = config.as_table_mut().unwrap().entry("agent").or_insert_with(|| toml::Value::Table(Default::default()));
        let info = info.as_table_mut().unwrap();
        info.insert("name".into(), toml::Value::String(id.into()));
        info.insert("role".into(), toml::Value::String("specialist".into()));
        info.insert("status".into(), toml::Value::String("active".into()));
        info.insert("department".into(), toml::Value::String(department.into()));
        std::fs::write(path, toml::to_string(&config).unwrap()).unwrap();
        let path = home.join("org.toml");
        let mut org: toml::Value = std::fs::read_to_string(&path).unwrap_or_default().parse().unwrap();
        let agents = org.as_table_mut().unwrap().entry("agents").or_insert_with(|| toml::Value::Table(Default::default()));
        let mut entry = toml::map::Map::new();
        entry.insert("department".into(), toml::Value::String(department.into()));
        agents.as_table_mut().unwrap().insert(id.into(), toml::Value::Table(entry));
        std::fs::write(path, toml::to_string(&org).unwrap()).unwrap();
    }

    pub(crate) fn rule(step: Value) -> AutopilotRuleRow {
        serde_json::from_value(json!({
            "id":"dept", "name":"Department rule", "enabled":true,
            "trigger_event":"task_created", "conditions":"{}",
            "action":json!({"type":"steps", "steps":[step]}).to_string(),
            "created_at":"", "trigger_count":0, "owner_department":"sales",
            "created_by_user_id":"mgrA"
        })).unwrap()
    }

    #[test]
    fn notify_display_name_is_lenient_trimmed_and_capped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.toml");
        assert_eq!(notify_agent_display_name(dir.path()), "AI 員工");
        for raw in ["invalid TOML !", "[proactive]", "[agent]", "[agent]\ndisplay_name = 42",
            "[agent]\ndisplay_name = '   '"] {
            std::fs::write(&path, raw).unwrap();
            assert_eq!(notify_agent_display_name(dir.path()), "AI 員工");
        }
        std::fs::write(&path, "[agent]\ndisplay_name = '  小明  '").unwrap();
        assert_eq!(notify_agent_display_name(dir.path()), "小明");
        let name = "員🙂".repeat(25);
        std::fs::write(&path, format!("[agent]\ndisplay_name = '  {name}  '")).unwrap();
        assert_eq!(notify_agent_display_name(dir.path()), "員🙂".repeat(20));
    }

    #[tokio::test]
    async fn department_write_whitelist_requires_a_gateway_producer() {
        let f = super::super::tests::fixture().await;
        let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
        let mut row = rule(json!({"type":"delegate", "target_agent":"a2", "prompt":"work"}));
        for trigger in ["task_created", "task_updated", "task_status_changed"] {
            row.trigger_event = trigger.into();
            assert!(validate_department_rule(&f.h, Some(&view), &row).await.is_ok());
        }
        for trigger in ["activity_new", "channel_message", "agent_idle", "run_at_risk"] {
            row.trigger_event = trigger.into();
            assert!(validate_department_rule(&f.h, Some(&view), &row).await.is_err());
        }
    }

    #[test]
    fn live_subject_and_step_checks_fail_closed() {
        let dir = crate::fs_safe::gateway_test_home();
        let home = dir.path();
        employee(home, "a1", "sales");
        employee(home, "a2", "sales");
        employee(home, "b1", "mfg");
        let fields = json!({"task":{"assigned_to":"a1"}}).as_object().unwrap().clone();
        let delegate = json!({"type":"delegate","target_agent":"a2","prompt":"test"});
        let mut row = rule(delegate.clone());
        assert!(dept_rule_contained(home, &row, None, &fields, crate::autopilot_engine::EventOrigin::gateway()).is_ok());
        for (event, fields) in [



            ("task_created", json!({"task":{"assigned_to":"a1"}})),
            ("task_updated", json!({"task":{"assigned_to":"a1"}})),
            ("task_status_changed", json!({"task":{"assigned_to":"a1"}})),

        ] {
            row.trigger_event = event.into();
            assert!(dept_rule_contained(home, &row, None, fields.as_object().unwrap(), crate::autopilot_engine::EventOrigin::gateway()).is_ok());
            assert!(dept_rule_contained(home, &row, None, &Default::default(), crate::autopilot_engine::EventOrigin::gateway()).is_err());
        }
        for trigger in ["tick", "task_deleted", "security_event", "cep_trigger",
            "channel_message", "agent_idle", "run_at_risk", "activity_new"] {
            row.trigger_event = trigger.into();
            assert_eq!(dept_rule_contained(home, &row, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), Err("trigger_unsupported".into()));
        }
        row.trigger_event = "task_created".into();
        row.sequence = Some("{}".into());
        assert_eq!(dept_rule_contained(home, &row, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), Err("trigger_unsupported".into()));
        row.sequence = None;
        row.owner_department = Some("sale".into());
        assert_eq!(dept_rule_contained(home, &row, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), Err("subject_outside_department".into()));
        row.owner_department = Some("sales".into());
        assert_eq!(dept_rule_contained(home, &row, None, json!({"task":{"assigned_to":"b1"}}).as_object().unwrap(), crate::autopilot_engine::EventOrigin::gateway()),
            Err("subject_outside_department".into()));
        for step in [json!({"type":"run_skill","target_agent":"b1"}),
            json!({"type":"delegate","target_agent":"main"}), json!({"type":"unknown"})] {
            assert!(dept_rule_contained(home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_err());
        }
        employee(home, "a2", "mfg");
        assert_eq!(dept_rule_contained(home, &row, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), Err("target_outside_department".into()));
        assert!(dept_rule_contained(home, &row, Some(&json!({"type":"wait"})), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_ok());
        std::fs::write(home.join("org.toml"), "[broken").unwrap();
        assert_eq!(dept_rule_contained(home, &row, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), Err("subject_unavailable".into()));
    }

    #[tokio::test]
    async fn dept_rule_notify_skips_non_employee_directories() {
        let f = super::super::tests::fixture().await;
        f.db.bind_channel_identity("mgrA", "line", "owner-dm", true).unwrap();
        let step = json!({"type":"notify", "channel":"line", "chat_id":"owner-dm", "text":"test"});
        let row = rule(step.clone());
        let fields = json!({"task":{"assigned_to":"a1"}}).as_object().unwrap().clone();
        for name in ["_internal", "empty", "invalid name"] {
            std::fs::create_dir_all(f.home.join("agents").join(name)).unwrap();
        }
        // Internal and invalid ids are skipped even if they contain a config.
        for name in ["_internal", "invalid name"] {
            std::fs::write(f.home.join("agents").join(name).join("agent.toml"), "[broken").unwrap();
        }
        assert!(dept_rule_contained(&f.home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_ok());
        // A corrupt employee config must still fail closed after a destination match.
        std::fs::write(f.home.join("agents/empty/agent.toml"), "[broken").unwrap();
        assert_eq!(dept_rule_contained(&f.home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()),
            Err("targets_unavailable".into()));
    }

    #[tokio::test]
    async fn dept_rule_notify_owner_revoked() {
        let f = super::super::tests::fixture().await;
        f.db.bind_channel_identity("mgrA", "line", "owner-dm", true).unwrap();
        let step = json!({"type":"notify", "channel":"line", "chat_id":"owner-dm", "text":"test"});
        let row = rule(step.clone());
        let fields = json!({"task":{"assigned_to":"a1"}}).as_object().unwrap().clone();
        assert!(dept_rule_contained(&f.home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_ok());
        f.db.set_dept_grants("admin", "mgrA", "sales", &[], true).unwrap();
        assert_eq!(dept_rule_contained(&f.home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()),
            Err("destination_outside_department".into()));
        let mut admin_row = row.clone();
        admin_row.created_by_user_id = Some("admin".into());
        f.db.bind_channel_identity("admin", "line", "admin-dm", true).unwrap();
        let admin_step = json!({"type":"notify", "channel":"line", "chat_id":"admin-dm", "text":"test"});
        assert!(dept_rule_contained(&f.home, &admin_row, Some(&admin_step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_ok());
        f.db.set_user_status("admin", UserStatus::Suspended).unwrap();
        assert!(dept_rule_contained(&f.home, &admin_row, Some(&admin_step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_err());
        let path = f.home.join("agents/a2/agent.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{raw}\n[proactive]\nnotify_channel = 'line'\nnotify_chat_id = 'owner-dm'\n")).unwrap();
        assert!(dept_rule_contained(&f.home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_ok());
        employee(&f.home, "a2", "mfg");
        assert!(dept_rule_contained(&f.home, &row, Some(&step), &fields, crate::autopilot_engine::EventOrigin::gateway()).is_err());
    }

    #[tokio::test]
    async fn dept_rule_uses_last_editor_not_admin_creator_after_manager_update_and_revocation() {
        let f = super::super::tests::fixture().await;
        f.db.bind_channel_identity("admin", "line", "admin-dm", true).unwrap();
        f.db.bind_channel_identity("mgrA", "line", "mgr-dm", true).unwrap();

        let admin_dm_step = json!({"type":"notify", "channel":"line", "chat_id":"admin-dm", "text":"test"});
        let mgr_dm_step = json!({"type":"notify", "channel":"line", "chat_id":"mgr-dm", "text":"test"});
        let fields = json!({"task":{"assigned_to":"a1"}}).as_object().unwrap().clone();

        // Admin creates a sales department rule; Manager updates it.
        let mut updated_row = rule(admin_dm_step.clone());
        updated_row.created_by_user_id = Some("admin".into());
        updated_row.updated_by_user_id = Some("mgrA".into());

        // Save-time: Manager cannot borrow the original Admin creator's DM target.
        let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
        assert!(validate_department_rule(&f.h, Some(&view), &updated_row).await.is_err());

        // Save-time: Manager's own DM target is accepted while granted.
        updated_row.action = json!({"type":"steps", "steps":[mgr_dm_step.clone()]}).to_string();
        assert!(validate_department_rule(&f.h, Some(&view), &updated_row).await.is_ok());

        // Runtime while Manager still holds Automation grant: Manager's DM works,
        // Admin's DM does not, and owner_notice_targets resolves to Manager.
        assert!(contained_step(&f.home, &updated_row, "sales", &mgr_dm_step).is_ok());
        assert_eq!(
            contained_step(&f.home, &updated_row, "sales", &admin_dm_step),
            Err("destination_outside_department".into())
        );
        assert_eq!(
            owner_notice_targets(&f.home, &updated_row, "sales").unwrap(),
            vec![("line".to_string(), "mgr-dm".to_string())]
        );

        // Revoke Manager's Automation grant: even though created_by_user_id is
        // still an active Admin, both contained_step and owner_notice_targets
        // must fail closed.
        f.db.set_dept_grants("admin", "mgrA", "sales", &[], true).unwrap();
        assert_eq!(
            contained_step(&f.home, &updated_row, "sales", &mgr_dm_step),
            Err("destination_outside_department".into())
        );
        assert_eq!(
            contained_step(&f.home, &updated_row, "sales", &admin_dm_step),
            Err("destination_outside_department".into())
        );
        assert_eq!(
            dept_rule_contained(
                &f.home,
                &updated_row,
                Some(&mgr_dm_step),
                &fields,
                crate::autopilot_engine::EventOrigin::gateway()
            ),
            Err("destination_outside_department".into())
        );
        assert_eq!(
            owner_notice_targets(&f.home, &updated_row, "sales"),
            Err("scope_denied".into())
        );

        // "system" as updated_by_user_id is excluded by task_owner and fails closed.
        updated_row.updated_by_user_id = Some("system".into());
        assert_eq!(
            contained_step(&f.home, &updated_row, "sales", &admin_dm_step),
            Err("owner_missing".into())
        );
        assert_eq!(
            owner_notice_targets(&f.home, &updated_row, "sales"),
            Err("scope_denied".into())
        );
    }
}
