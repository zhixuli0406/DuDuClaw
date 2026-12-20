//! The single department containment seam for automation admission and steps.

use std::path::Path;
use crate::odoo_events::assignee;
use serde_json::{Map, Value};
use crate::autopilot_store::AutopilotRuleRow;

pub(crate) const APPROVAL_QUEUE_PREFIX: &str = "ap-approval:";

pub(crate) fn is_protected_trigger(trigger: &str) -> bool {
    trigger == assignee::TRIGGER || crate::approval::lifecycle::is_trigger(trigger)
        || trigger == crate::autopilot_store::budget_events::TRIGGER
        || trigger == crate::autopilot_store::delivery_failures::TRIGGER
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScopeDecision {
    Allow,
    Deny { reason: String },
}

pub fn check(
    home: &Path,
    rule: &AutopilotRuleRow,
    step: Option<&Value>,
    fields: &Map<String, Value>,
    origin: crate::autopilot_engine::EventOrigin,
) -> ScopeDecision {
    if is_protected_trigger(&rule.trigger_event) {
        if let Err(reason) = protected_rule_scope(home, rule, step, fields, origin) {
            return ScopeDecision::Deny { reason };
        }
    }
    if rule.owner_department.is_none() {
        return ScopeDecision::Allow;
    }
    match crate::dept_grants::rules::dept_rule_contained(home, rule, step, fields, origin) {
        Ok(()) => ScopeDecision::Allow,
        Err(reason) => ScopeDecision::Deny { reason },
    }
}

/// This increment admits only durable queue steps. An approval event is data,
/// so a rule must not propagate the original grant or file another card itself.
pub(crate) fn validate_protected_rule(rule: &AutopilotRuleRow, action: &Value) -> Result<(), String> {
    if rule.trigger_event == assignee::TRIGGER { return assignee::validate(rule, action); }
    if !is_protected_trigger(&rule.trigger_event) {
        return Ok(());
    }
    let budget = rule.trigger_event == crate::autopilot_store::budget_events::TRIGGER;
    let delivery = rule.trigger_event == crate::autopilot_store::delivery_failures::TRIGGER;
    if (budget || delivery)
        && (rule.owner_department.is_some() || action.get("screen").is_some())
    {
        return Err(if budget { "vendor budget rules require company scope and cannot use screening" }
            else { "delivery failure rules require company scope and cannot use screening" }.into());
    }
    let steps = action.get("steps").and_then(Value::as_array);
    if rule.sequence.is_some() || rule.metadata.is_some()
        || action.get("type").and_then(Value::as_str) != Some("steps")
        || !steps.is_some_and(|steps| !steps.is_empty() && steps.iter().all(|step|
            matches!(step.get("type").and_then(Value::as_str), Some("wait" | "delegate" | "run_skill"))
                && !crate::approval::rule_requires_approval(step)))
    {
        return Err(if budget { "vendor budget triggers require ordinary queued employee steps" }
            else if delivery { "delivery failure triggers require ordinary queued employee steps" }
            else { "approval triggers require ordinary queued employee steps" }.into());
    }
    Ok(())
}

fn protected_rule_scope(
    home: &Path, rule: &AutopilotRuleRow, step: Option<&Value>, fields: &Map<String, Value>,
    origin: crate::autopilot_engine::EventOrigin,
) -> Result<(), String> {
    if rule.trigger_event == assignee::TRIGGER { return assignee::scope(home, rule, fields, origin); }
    use crate::dept_grants::GrantGroup;
    use duduclaw_auth::{AccessLevel, UserRole};
    const DENIED: &str = "approval_scope_denied";
    if !origin.is_gateway() { return Err("origin_untrusted".into()); }
    let db = crate::decision_notify::open_user_db_read_only(home).map_err(|_| DENIED)?.ok_or(DENIED)?;
    // A Manager editing a rule created by an Admin must use their own access.
    let owner = rule.updated_by_user_id.as_deref().or(rule.created_by_user_id.as_deref())
        .filter(|id| *id != "system").ok_or(DENIED)?;
    let reader = db.live_user_context(owner).map_err(|_| DENIED)?.ok_or(DENIED)?;
    let department = rule.owner_department.as_deref();
    let budget = rule.trigger_event == crate::autopilot_store::budget_events::TRIGGER;
    let delivery = rule.trigger_event == crate::autopilot_store::delivery_failures::TRIGGER;
    if (budget || delivery) && (!reader.is_admin() || department.is_some()) {
        return Err(DENIED.into());
    }
    if !reader.is_admin() && (reader.role != UserRole::Manager
        || !db.dept_grants_for_user(owner).map_err(|_| DENIED)?.iter()
            .any(|(dept, groups)| Some(dept.as_str()) == department && groups.contains(&GrantGroup::Automation)))
    {
        return Err(DENIED.into());
    }
    let employee_is_admissible = |id: &str| {
        duduclaw_core::is_valid_agent_id(id) && !duduclaw_core::is_internal_agent_dir(id)
            && crate::personal_visibility::live_personal_owner(home, id).is_ok_and(|owner| owner.is_none())
            && duduclaw_core::agent_seats::resolve_agent_seat(home, id).ok().flatten()
                .is_some_and(|seat| seat.id == id && seat.name.as_deref() == Some(id) && seat.status == "active")
    };
    if delivery {
        let (source_owner, subject) = crate::autopilot_store::delivery_failures::current_owner(home, fields)
            .map_err(|error| {
                if fields.get("source").and_then(Value::as_str) == Some(crate::autopilot_store::delivery_failures::CRON)
                    && error == crate::cron_scheduler::DELIVERY_ORIGIN_UNREADABLE
                {
                    error
                } else {
                    DENIED.into()
                }
            })?.ok_or(DENIED)?;
        if source_owner != owner || !employee_is_admissible(&subject)
            || !reader.has_agent_access(&subject, AccessLevel::Operator)
        {
            return Err(DENIED.into());
        }
    } else if budget {
        if !crate::autopilot_store::budget_events::current_receipt(home, fields).map_err(|_| DENIED)? {
            return Err(DENIED.into());
        }
    } else {
        let subject = fields.get("agent_id").and_then(Value::as_str).ok_or(DENIED)?;
        if !employee_is_admissible(subject) { return Err(DENIED.into()); }
        let card = crate::approval::lifecycle::live_card(home, &rule.trigger_event, fields).ok_or(DENIED)?;
        let owner_department = db.get_user(owner).map_err(|_| DENIED)?.ok_or(DENIED)?.department;
        let visibility = crate::handlers::approval_visibility::ApprovalVisibility::load(home, &card, &reader);
        if !visibility.may_read(&card, &reader, owner_department.as_deref()) {
            return Err(DENIED.into());
        }
    }
    let action: Value = serde_json::from_str(&rule.action).map_err(|_| DENIED)?;
    crate::handlers::validate_autopilot_action(&action).map_err(|_| DENIED)?;
    validate_protected_rule(rule, &action).map_err(|_| DENIED)?;
    let steps = match step {
        Some(step) => std::slice::from_ref(step),
        None => action["steps"].as_array().ok_or(DENIED)?.as_slice(),
    };
    for step in steps {
        if step["type"] == "wait" { continue; }
        let target = step.get("target_agent").and_then(Value::as_str).ok_or(DENIED)?;
        if !employee_is_admissible(target) || !reader.has_agent_access(target, AccessLevel::Operator)
            || (!reader.is_admin() && crate::machine_employee::requires_admin_for_id(home, target))
        {
            return Err(DENIED.into());
        }
    }
    if db.acl_generation().map_err(|_| DENIED)? != reader.acl_generation {
        return Err(DENIED.into());
    }
    Ok(())
}

/// A queue tag only narrows authority, regardless of sender, lane or payload.
pub(crate) async fn queued_work_allowed(
    home: &Path, message: &crate::message_queue::QueueMessage,
) -> bool {
    if message.id.starts_with(APPROVAL_QUEUE_PREFIX) {
        return approval_queue_gate(home, message, None).await.is_ok_and(|gate| gate == QueueGate::Ready);
    }
    let Some(department) = message.autopilot_department.as_deref() else {
        let Some(rule_id) = message.autopilot_rule_id.as_deref() else { return true; };
        let Ok(store) = crate::autopilot_store::AutopilotStore::open(home) else { return false; };
        return store.get_rule(rule_id).await.is_ok_and(|rule| rule.is_some_and(|rule|
            rule.enabled && rule.owner_department.is_none()
                && !is_protected_trigger(&rule.trigger_event)));
    };
    if !duduclaw_core::is_valid_department(department) { return false; }
    let Some(rule_id) = message.autopilot_rule_id.as_deref() else { return false; };
    let Ok(store) = crate::autopilot_store::AutopilotStore::open(home) else { return false; };
    let Ok(Some(rule)) = store.get_rule(rule_id).await else { return false; };
    rule.enabled && !is_protected_trigger(&rule.trigger_event)
        && rule.owner_department.as_deref() == Some(department)
        && crate::dept_grants::rules::contained_step(home, &rule, department,
            &serde_json::json!({"type":"delegate", "target_agent":message.target})).is_ok()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QueueGate {
    Ready,
    Wait,
    Denied,
    Claimed,
    Dispatch(crate::autopilot_store::approval_queue::ActiveClaim),
}

/// A pending snapshot can be preflighted, but only an exact acknowledged row
/// can acquire the durable claim and the runtime activity token.
pub(crate) async fn approval_queue_gate(
    home: &Path, message: &crate::message_queue::QueueMessage,
    dispatcher: Option<&crate::message_queue::MessageQueue>,
) -> Result<QueueGate, String> {
    use crate::autopilot_store::AutopilotStore;
    use crate::message_queue::MessageStatus;
    if !duduclaw_core::gateway_instance::held(home) { return Ok(QueueGate::Denied); }
    let Some(rule_id) = message.autopilot_rule_id.as_deref() else { return Ok(QueueGate::Denied); };
    let store = AutopilotStore::open(home)?;
    let fence = store.writer_fence().await?;
    let Some(receipt) = fence.approval_queue_receipt(&message.id)? else { return Ok(QueueGate::Denied); };
    // Never wait on Odoo while holding the Autopilot or queue writer.
    // Compare a fresh receipt under the reacquired fence before claiming.
    let (fence, receipt) = if receipt.run.event_name == assignee::TRIGGER
        && dispatcher.is_some() && !receipt.claimed && receipt.awaiting_handoff() {
        if !receipt.matches_message(message) { return Ok(QueueGate::Denied); }
        let Some(rule) = fence.read_rule(rule_id)? else { return Ok(QueueGate::Denied); };
        if assignee::authorized(home, &rule).is_err()
            || crate::autopilot_approval::rule_revision_hash(&rule) != receipt.run.rule_hash
        { return Ok(QueueGate::Denied); }
        fence.release()?;
        let fields = serde_json::from_str(&receipt.run.fields_json).map_err(|_| "invalid Odoo receipt")?;
        match assignee::recheck(home, &fields, &rule).await {
            Err("odoo_read_retry"|"odoo_assignment_storage_unavailable")=>return Ok(QueueGate::Wait),
            Err(_)=>return Ok(QueueGate::Denied),
            Ok(())=>{}
        }
        let fence = store.writer_fence().await?;
        let Some(current) = fence.approval_queue_receipt(&message.id)? else { return Ok(QueueGate::Denied); };
        if current.run.run_id != receipt.run.run_id || current.run.event_name != receipt.run.event_name
            || current.run.fields_json != receipt.run.fields_json || current.run.rule_hash != receipt.run.rule_hash
            || current.step_index != receipt.step_index || current.projection != receipt.projection
        { return Ok(QueueGate::Denied); }
        (fence, current)
    } else { (fence, receipt) };
    let evaluate = |actual: &crate::message_queue::QueueMessage| {
        if !receipt.matches_message(actual) { return Ok(QueueGate::Denied); }
        if receipt.claimed {
            return Ok(if receipt.is_claimed_handoff() { QueueGate::Claimed } else { QueueGate::Denied });
        }
        // The engine owns the sealed enqueue window. The dispatcher never
        // treats an in-progress delivery as eligible for runtime or rejection.
        if receipt.enqueue_in_progress() { return Ok(QueueGate::Wait); }
        if !receipt.awaiting_handoff() { return Ok(QueueGate::Denied); }
        let Some(rule) = fence.read_rule(rule_id)? else { return Ok(QueueGate::Denied); };
        let run = &receipt.run;
        let projection = &receipt.projection;
        if !rule.enabled || rule.trigger_event != run.event_name || rule.owner_department != run.owner_department
            || crate::autopilot_approval::rule_revision_hash(&rule) != run.rule_hash
        {
            return Ok(QueueGate::Denied);
        }
        let action: Value = serde_json::from_str(&rule.action).map_err(|_| "invalid queued approval rule")?;
        let Some(step) = usize::try_from(receipt.step_index).ok()
            .and_then(|index| action["steps"].as_array()?.get(index)) else { return Ok(QueueGate::Denied); };
        let fields: Map<String, Value> = serde_json::from_str(&run.fields_json).map_err(|_| "invalid approval event projection")?;
        let mut bound = step.clone();
        if assignee::bind(&rule, &fields, &mut bound).is_err() { return Ok(QueueGate::Denied); }
        let step = &bound;
        if run.event_name==assignee::TRIGGER && actual.on_behalf_of!=assignee::principal(home,&actual.target)? {
            return Ok(QueueGate::Denied);
        }
        if step["type"].as_str() != Some(projection.kind.as_str())
            || step["target_agent"].as_str() != Some(actual.target.as_str())
            || run.event_ref != crate::autopilot_approval::event_ref(&run.event_name, &fields)
            || !queue_skill_is_current(home, &actual.target, projection, step)
            || check(home, &rule, Some(step), &fields, run.event_origin()) != ScopeDecision::Allow
        {
            return Ok(QueueGate::Denied);
        }
        if dispatcher.is_none() { return Ok(QueueGate::Ready); }
        if actual.status != MessageStatus::Acked { return Ok(QueueGate::Wait); }
        let claim = || {
            let claim = fence.claim_approval_queue_receipt(&actual.id)?;
            fence.release()?;
            Ok(claim)
        };
        let claimed = if crate::approval::lifecycle::is_trigger(&run.event_name) {
            crate::approval::lifecycle::with_dispatch_authority(home, &run.event_name, &fields, claim)?
        } else {
            // The budget receipt shares the Autopilot writer fence already held here.
            Some(claim()?)
        };
        match claimed {
            Some(Some(token)) => Ok(QueueGate::Dispatch(token)),
            Some(None) => Ok(QueueGate::Claimed),
            None => Ok(QueueGate::Denied),
        }
    };
    match dispatcher {
        Some(queue) => queue.with_approval_row(message, |_, actual| evaluate(&actual)).await
            .map(|gate| gate.unwrap_or(QueueGate::Denied)),
        None => evaluate(message),
    }
}

fn queue_skill_is_current(
    home: &Path, target: &str, projection: &crate::autopilot_store::approval_queue::Projection, step: &Value,
) -> bool {
    let Some((name, hash)) = &projection.skill else { return projection.kind == "delegate"; };
    if projection.kind != "run_skill" || step["skill_name"].as_str() != Some(name.as_str())
        || duduclaw_agent::skill_state::validate_skill_name(name).is_err()
        || duduclaw_agent::skill_state::read_disabled(home, target).is_disabled(name)
    {
        return false;
    }
    let dir = home.join("agents").join(target).join("SKILLS");
    let Ok(canonical_dir) = dir.canonicalize() else { return false; };
    let Ok(path) = dir.join(format!("{name}.md")).canonicalize() else { return false; };
    path.starts_with(canonical_dir)
        && std::fs::read(path).is_ok_and(|data| crate::execution_source::skill_hash(&data) == *hash)
}

/// Re-read authority before any outbox Activity or push. A department notice
/// goes only to its eligible owner's verified DMs, never the global Admin list.
/// `None` retains the company notice destination; errors never fall back to it.
pub(crate) async fn notice_targets(
    home: &Path, store: &crate::autopilot_store::AutopilotStore, rule_id: &str,
    department: Option<&str>,
) -> Result<Option<Vec<(String, String)>>, String> {
    let rule = store.get_rule(rule_id).await.map_err(|_| "scope_denied")?
        .ok_or("scope_denied")?;
    if rule.owner_department.as_deref() != department { return Err("scope_denied".into()); }
    let Some(department) = department else { return Ok(None); };
    if !rule.enabled || !duduclaw_core::is_valid_department(department) {
        return Err("scope_denied".into());
    }
    crate::dept_grants::rules::owner_notice_targets(home, &rule, department).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_rule_allowed_department_requires_event_subject() {
        let mut rule: AutopilotRuleRow = serde_json::from_value(serde_json::json!({
            "id": "r", "name": "rule", "enabled": true, "trigger_event": "task_created",
            "conditions": "{}", "action": "{}", "created_at": "", "trigger_count": 0
        })).unwrap();
        let fields = Map::new();
        assert_eq!(check(Path::new("."), &rule, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), ScopeDecision::Allow);
        rule.owner_department = Some("sales".into());
        assert_eq!(check(Path::new("."), &rule, None, &fields, crate::autopilot_engine::EventOrigin::gateway()), ScopeDecision::Deny {
            reason: "subject_missing".into(),
        });
    }
}
