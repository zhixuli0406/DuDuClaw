//! Authenticated ordinary task creation from a persisted automation step.

use duduclaw_core::authority_coordinator::AuthorityCoordinator;

use super::*;
use crate::autopilot_approval::{task_owner, FrozenAction};
use crate::autopilot_store::AutopilotRunRow;
use crate::task_store::TaskIntent;
use crate::task_store::{AutopilotTaskReceipt, TaskRow};

pub(super) fn intent(action: &FrozenAction, gated: bool) -> Result<TaskIntent, String> {
    let FrozenAction::CreateTask { owner_user_id, target_agent, title, description } = action else {
        return Err("invalid automation task action".into());
    };
    Ok(TaskIntent::new(owner_user_id, gated, target_agent, title, description))
}

pub(crate) struct TaskAuthority {
    _lease: duduclaw_core::authority_coordinator::SharedLease,
    db: duduclaw_auth::UserDb,
    edition: crate::team_edition::EditionSnapshot,
    generation: u64,
}

impl TaskAuthority {
    pub(super) fn dashboard_admin(&self, actor: Option<&str>) -> bool {
        let Some(id) = actor.and_then(|s| s.strip_prefix("dashboard:")).filter(|s| !s.is_empty()) else {
            return false;
        };
        self.db.effective_access(id).ok().flatten().is_some_and(|a|
            a.generation == self.generation && a.role == duduclaw_auth::UserRole::Admin)
            && self.db.get_user(id).ok().flatten().is_some_and(|u| !u.must_change_password)
    }

    /// Both the durable step transition and the one-shot HTTP enqueue enter
    /// here with only the shared home lease. Acquire users.db first, then
    /// edition, then the nonblocking rule writer. Drop in reverse order,
    /// including on denial or commit failure. No await, network, credentials,
    /// other store calls or retries inside this reservation.
    pub(super) fn with_rule<T, E>(
        &self, store: &AutopilotStore, id: &str,
        decide: impl FnOnce(&crate::autopilot_store::RuleFence<'_>, AutopilotRuleRow) -> Result<Result<T, E>, String>,
    ) -> Result<Result<T, E>, String> {
        self.db.with_acl_generation(self.generation, || self.edition.with_current(|| {
            let fence = store.try_authorized_rule()?;
            let current = fence.read_rule(id)?.ok_or("rule removed before publication")?;
            let result = decide(&fence, current)?;
            if result.is_ok() { fence.release()?; }
            Ok(result)
        }))??
    }

    /// The destination already holds its write transaction. Only its final
    /// synchronous commit runs inside the bounded account and edition fences.
    pub(crate) fn publish<T>(&self, commit: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.db.with_acl_generation(self.generation, || self.edition.with_current(commit))??
    }
}

#[derive(Debug)]
pub(super) enum AccessFailure {
    Denied(String),
    Retry(String),
}

impl From<&str> for AccessFailure {
    fn from(reason: &str) -> Self { Self::Denied(reason.to_owned()) }
}

impl AutopilotEngine {
    /// Acquire one home lease and one account snapshot for all targets.
    /// No rule fence or other SQLite write lock may be held on entry.
    pub(super) async fn task_authority(
        &self, rule: &AutopilotRuleRow, steps: &[Value], index: i64, include_current: bool,
    ) -> Result<Option<TaskAuthority>, AccessFailure> {
        let index = usize::try_from(index).map_err(|_| "invalid task step index")?;
        let count = index.checked_add(usize::from(include_current)).ok_or("invalid task step range")?;
        let mut draft = false;
        let mut targets = std::collections::BTreeSet::new();
        for step in steps.get(..count).ok_or("invalid task step range")? {
            draft |= step["type"] == "draft_mail";
            if matches!(step["type"].as_str(), Some("create_task" | "draft_mail")) {
                targets.insert(step["target_agent"].as_str().ok_or("missing task target")?);
            }
        }
        let webhook = include_current && steps.get(index).is_some_and(|s| s["type"] == "webhook");
        if targets.is_empty() && !webhook { return Ok(None); }
        let owner = task_owner(rule).ok_or("automation task owner required")?;
        let principal = format!("user:{owner}");
        let agents = if targets.is_empty() {
            Vec::new()
        } else {
            let registry = self.registry.as_ref().ok_or("automation task registry unavailable")?;
            let registry = registry.read().await;
            targets.into_iter().map(|target| {
                registry.get(target).cloned().map(|agent| (target, agent))
                    .ok_or("automation task target unavailable")
            }).collect::<Result<Vec<_>, _>>()?
        };
        // UserDb::new would reacquire seat admission under the shared lease.
        let path = self.home_dir.join("users.db");
        if !path.is_file() { return Err("automation task identity unavailable".into()); }
        let seat = duduclaw_core::agent_seats::SeatAdmission::try_acquire(&self.home_dir)
            .map_err(|e| AccessFailure::Retry(e.to_string()))?
            .ok_or_else(|| AccessFailure::Retry("seat admission busy".into()))?;
        #[cfg(test)]
        {
            let hook = self.before_task_lease_hook.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(hook) = hook { hook(); }
        }
        let authority = AuthorityCoordinator::new(&self.home_dir);
        let _lease = authority
            .shared()
            .await
            .map_err(|e| AccessFailure::Retry(e.to_string()))?;
        let db = duduclaw_auth::UserDb::new_under_admission(&path, &seat).map_err(AccessFailure::Retry)?;
        drop(seat);
        let (access, edition) =
            crate::trigger_route::access::load_account_with_edition(&self.home_dir, &db, owner).map_err(AccessFailure::Retry)?;
        let access = access.ok_or("automation task owner unavailable")?;
        let user = db
            .get_user(owner).map_err(AccessFailure::Retry)?
            .filter(|user| !user.must_change_password)
            .ok_or("automation task owner unavailable")?;
        if draft && (rule.owner_department.is_some() || access.role != duduclaw_auth::UserRole::Admin) {
            return Err("company mail draft requires an active administrator".into());
        }
        if webhook && (rule.owner_department.is_some() || access.role != duduclaw_auth::UserRole::Admin
            || user.role != duduclaw_auth::UserRole::Admin)
        {
            return Err("webhook administrator unavailable".into());
        }
        for (target_agent, agent) in agents {
            if !access.may_assign(target_agent)
                || (access.role != duduclaw_auth::UserRole::Admin
                    && crate::machine_employee::requires_admin_for_id(&self.home_dir, target_agent))
                || crate::personal_visibility::fire_time_refusal(
                    &self.home_dir,
                    crate::runtime_readiness::isolation_active(),
                    &[Some(principal.as_str())],
                    None,
                    target_agent,
                )
                .is_some()
            {
                return Err("automation task assignment denied".into());
            }
            if let Some(department) = rule.owner_department.as_deref() {
                crate::dept_grants::rules::contained_step(
                    &self.home_dir,
                    rule,
                    department,
                    &serde_json::json!({"type": "create_task", "target_agent": target_agent}),
                ).map_err(AccessFailure::Denied)?;
                if access.role != duduclaw_auth::UserRole::Admin
                    && (user.role != duduclaw_auth::UserRole::Manager
                        || !db
                            .dept_grants_for_user(owner).map_err(AccessFailure::Retry)?
                            .iter()
                            .any(|(name, groups)| {
                                name == department
                                    && groups.contains(&crate::dept_grants::GrantGroup::Automation)
                            }))
                {
                    return Err("automation task department access denied".into());
                }
            }
            crate::on_behalf_of::access::check_loaded_main_target_for(
                &self.home_dir,
                Some(&principal),
                &agent,
                crate::on_behalf_of::access::MainUse::Assign,
            )
            .await
            .map_err(|_| "automation task target denied")?;
            let seat = duduclaw_core::agent_seats::resolve_agent_seat(&self.home_dir, target_agent)
                .map_err(|_| "automation task target unavailable")?
                .filter(|seat| seat.id == target_agent && seat.status == "active");
            if seat.is_none() {
                return Err("automation task target unavailable".into());
            }
            crate::entry_gate::check_task_assignee(&self.home_dir, target_agent)
                .map_err(|_| "automation task target unavailable")?;
            duduclaw_core::autonomy_gate::check(
                &self.home_dir,
                target_agent,
                duduclaw_core::autonomy_gate::AutonomyPath::Autopilot,
            )
            .map_err(|_| "automation task target paused")?;
        }
        let proof = TaskAuthority { _lease, db, edition, generation: access.generation };
        #[cfg(test)]
        {
            let hook = self.after_task_authority_hook.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(hook) = hook { hook(); }
        }
        Ok(Some(proof))
    }

    fn task_row(rule: &AutopilotRuleRow, run: &AutopilotRunRow, action: &FrozenAction)
        -> Result<TaskRow, String> {
        let FrozenAction::CreateTask { owner_user_id, target_agent, title, description } = action else {
            return Err("invalid automation task action".into());
        };
        if task_owner(rule) != Some(owner_user_id.as_str())
            || run.rule_id != rule.id || run.rule_hash != crate::autopilot_approval::rule_revision_hash(rule)
        {
            return Err("automation task owner or revision changed".into());
        }
        let owner = owner_user_id.as_str();
        let principal = format!("user:{owner}");
        let mut task = TaskRow::new(
            uuid::Uuid::new_v4().to_string(),
            title.clone(),
            description.clone(),
            "medium".into(),
            target_agent.clone(),
            owner.into(),
        );
        task.created_via = Some("autopilot".into());
        task.on_behalf_of = Some(principal);
        Ok(task)
    }

    pub(super) fn publish_approved_task(
        &self, rule: &AutopilotRuleRow, run: &AutopilotRunRow, action: &FrozenAction,
        authority: &TaskAuthority, approval: rusqlite::Transaction<'_>,
    ) -> Result<String, String> {
        let task = Self::task_row(rule, run, action)?;
        self.task_store.insert_approved_task(run, &intent(action, true)?, &task, &authority.db,
            &authority.edition, authority.generation, || crate::approval::commit_live_write(approval))
            .map(|receipt| receipt.task_id)
    }

    pub(super) async fn perform_task_step(
        &self, rule: &AutopilotRuleRow, run: &AutopilotRunRow, action: &FrozenAction,
        authority: &TaskAuthority,
    ) -> Result<AutopilotTaskReceipt, String> {
        let task = Self::task_row(rule, run, action)?;
        // Serialize final publication with edits, cancellation and lease
        // reclamation in other processes. No writes use the rule connection.
        let intent = intent(action, false)?;
        let binding = serde_json::to_string(&intent).map_err(|e| e.to_string())?;
        let (fence, current) = self.store.fence_rule(&run.rule_id).await?;
        if !current.is_some_and(|row| row.enabled
            && crate::autopilot_approval::rule_revision_hash(&row) == run.rule_hash)
            || !fence.matches_task_intent(run, &binding)?
        {
            return Err("automation task rule or step changed before commit".into());
        }
        let result = self.task_store
            .insert_autopilot_task(run, &intent, &task, &authority.db,
                &authority.edition, authority.generation)
            .await;
        drop(fence);
        result
    }
}

pub(super) fn prepare_task_action(
    rule: &AutopilotRuleRow,
    action: &Value,
    fields: &serde_json::Map<String, Value>,
    banner: Option<&str>,
) -> Result<FrozenAction, String> {
    let target_agent = action["target_agent"]
        .as_str()
        .filter(|id| is_safe_agent_id(id))
        .ok_or("automation task target required")?;
    let title = render_template(
        action["title"]
            .as_str()
            .ok_or("automation task title required")?,
        fields,
    );
    let description = with_perception_banner(
        banner.or_else(|| event_data_banner(fields)),
        render_template(action["description"].as_str().unwrap_or_default(), fields),
    );
    validate_content(&title, &description, 0)?;
    Ok(FrozenAction::CreateTask {
        owner_user_id: task_owner(rule).ok_or("automation task owner required")?.into(),
        target_agent: target_agent.into(),
        title: title.trim().into(),
        description,
    })
}

pub(crate) fn validate_task_template(title: &str, description: &str, event: Option<&str>) -> Result<(), String> {
    let banner = match event {
        Some("mcp_event") => Some(MCP_EVENT_BANNER),
        Some("drive_file") | None => Some(EVENT_DATA_BANNER),
        _ => legacy_banner_for(event),
    };
    validate_content(title, description, banner.map_or(0, |text| text.len() + "\n\n".len()))
}

fn validate_content(title: &str, description: &str, reserved: usize) -> Result<(), String> {
    if title.trim().is_empty()
        || title.chars().any(char::is_control)
        || title.len() > 400
        || description.len() > 16_000 - reserved
    {
        return Err("automation task content exceeds its limits or is invalid".into());
    }
    Ok(())
}
