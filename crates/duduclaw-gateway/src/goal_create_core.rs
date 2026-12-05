//! T5/O4 — the one place an **autonomous goal** is created.
//!
//! The 2026-09-29 feature audit (§1 T5, row O4) found four MCP/RPC entry
//! points that all read as "create a task". Two of them create genuinely
//! different objects (`tasks_create` with `schedule` writes a cron row; `goals_create`
//! writes a why-chain hierarchy node), but `tasks.goal_create` — the
//! dashboard's "hand this agent a goal" RPC — had no agent-facing twin at
//! all: an agent could only create a plain board task and hope the goal loop
//! noticed. Merging the entry points therefore meant giving the MCP
//! `tasks_create` tool a `kind = "goal"` that lands on **this** function,
//! rather than on a second, drifting copy of the goal contract.
//!
//! What lives here is everything that must be identical no matter who asks:
//!
//! - priority / `outcome` / `duration_hours` validation (fail-closed — a
//!   malformed structured outcome refuses the whole create, it is never
//!   dropped),
//! - the belief-declaration teaching paragraph (`require_beliefs`),
//! - **the H9-G contract freeze**: `acceptance_criteria_baseline` is the
//!   immutable snapshot the judge reads; the mutable `acceptance_criteria`
//!   copy is display-only,
//! - I-1c `plan_first` ("想一想"): generate a narrative plan and park the task
//!   `needs_human` instead of letting the loop start — fail-closed, a planner
//!   failure parks under the `infra` pause class rather than falling through
//!   to `todo`,
//! - the Team-as-Agent role freeze and the `goal_loop.created` activity row.
//!
//! What stays at the call sites: **authorisation** (dashboard Operator ACL vs.
//! MCP delegation policy) and the response shape. Authorisation is
//! deliberately *not* folded in — the two callers answer to different
//! authorities and a single "is this allowed" flag would be a fake seam.

use std::path::Path;

use chrono::{Duration as ChronoDuration, Utc};
use tracing::warn;

use crate::task_store::{TaskRow, TaskStore};

/// Everything a caller must decide before a goal exists. Already-authorised:
/// constructing one of these does not grant permission, it only describes the
/// goal.
#[derive(Debug, Clone, Default)]
pub struct GoalCreateRequest {
    /// Agent the goal is assigned to. Callers validate the id and their own
    /// right to assign to it before calling.
    pub agent_id: String,
    /// `created_by` provenance, e.g. `goal:dashboard` or the calling agent id.
    pub created_by: String,
    /// The goal text. Truncated to 4000 chars here so both rails share one cap.
    pub description: String,
    /// Explicit acceptance criteria. `None` ⇒ the goal text itself becomes the
    /// contract (same rule as the chat `/goal` path).
    pub acceptance_criteria: Option<String>,
    /// `low` / `medium` / `high` / `urgent`. Empty ⇒ `medium`.
    pub priority: String,
    /// Structured outcome spec source text (`outcome_spec::OutcomeSpec`).
    pub outcome: Option<String>,
    /// Per-goal wall clock, 1–720 hours. `None` ⇒ deployment default.
    pub duration_hours: Option<f64>,
    /// Optional positive measured task-tree spend ceiling in cents.
    pub cost_cap_cents: Option<u64>,
    /// Optional run limit (30 s up to the deployment ceiling) for each CLI run / API request of this
    /// goal's rounds, replacing the employee's `[runtime] timeout_secs`.
    /// Callers decide who may exceed the employee's own limit (see
    /// [`check_timeout_widening`]); this only checks the range.
    pub timeout_secs: Option<u64>,
    /// Per-goal risk boundary text. `None` ⇒ `[goal_defaults] baseline_boundary`.
    pub risk_boundary: Option<String>,
    /// Require structured belief declarations during execution.
    pub require_beliefs: bool,
    /// I-1c: plan first, park for human approval instead of executing.
    pub plan_first: bool,
    /// The task this goal hangs under (P2-A H-2): for an employee creating a
    /// goal during a round, the host decides it (the round's task), so the
    /// goal lands in that run's tree — its cost is counted there and a stop
    /// of the run reaches it. `None` ⇒ a top-level goal (dashboard, chat).
    pub parent_task_id: Option<String>,
    /// Human-readable origin used in the `goal_loop.created` activity line
    /// (e.g. `儀表板` / `AI 員工`). Empty ⇒ no prefix. Display only — never a
    /// permission or routing input.
    pub source_label: String,
    /// The person the goal is handed over for (`user:<account id>`). The
    /// caller derives it from the authenticated identity, never from request
    /// input. `None` ⇒ not assigned by a person.
    pub on_behalf_of: Option<String>,
    /// Where that person assigned it (`line`, `webchat`, `dashboard`, …).
    pub created_via: Option<String>,
    /// The conversation progress notices go back to: `(channel, chat_id)`,
    /// stamped as `source_channel` / `source_chat_id`.
    pub source: Option<(String, String)>,
    /// Opaque id of the gateway-held origin proof for an AI-created `source`
    /// ([`crate::recipient_guard::origin`]), stamped as `source_origin_proof`
    /// and re-verified by id before every goal push there.
    pub source_origin_proof: Option<String>,
    /// A caller-chosen task id (a chat assignment derives it from the event,
    /// so a redelivered message creates nothing twice). `None` ⇒ random.
    pub task_id: Option<String>,
    /// Where the caller's right to assign came from (`binding`,
    /// `team:<user>:<depth>`, `admin`), for the activity row's metadata.
    pub grant_via: Option<String>,
    /// Host-owned A2A principal; never accepted from task mutation input.
    pub a2a_owner: Option<String>,
    /// A2A message id and canonical payload digest, committed with the task.
    pub a2a_request: Option<(String, String)>,
}

/// Parse the optional cost ceiling without silently accepting malformed values.
pub fn parse_cost_cap_cents(args: &serde_json::Value) -> Result<Option<u64>, String> {
    match args.get("cost_cap_cents") {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|cap| *cap > 0 && *cap <= i64::MAX as u64)
            .map(Some)
            .ok_or_else(|| {
                "cost_cap_cents must be a positive integer <= 9223372036854775807".into()
            }),
    }
}

const TIMEOUT_RANGE_ERROR: &str = "timeout_secs must be an integer between 30 and 3600 (one hour)";

/// Range check shared by every write of `tasks.timeout_secs`.
pub fn check_timeout_secs(secs: Option<u64>) -> Result<(), String> {
    match secs {
        Some(s)
            if !(crate::runtime_config::MIN_TIMEOUT_SECS..=3600)
                .contains(&s) =>
        {
            Err(TIMEOUT_RANGE_ERROR.into())
        }
        _ => Ok(()),
    }
}

/// Parse the optional per-goal run limit without silently accepting
/// malformed values (`null` counts as absent).
pub fn parse_timeout_secs(args: &serde_json::Value) -> Result<Option<u64>, String> {
    match args.get("timeout_secs") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => {
            let secs = value.as_u64().ok_or_else(|| TIMEOUT_RANGE_ERROR.to_string())?;
            check_timeout_secs(Some(secs))?;
            Ok(Some(secs))
        }
    }
}

/// Only an Admin may give a goal more time than its employee's own
/// `[runtime] timeout_secs`; anyone else may only narrow it.
pub fn check_timeout_widening(
    home_dir: &Path,
    agent_id: &str,
    secs: Option<u64>,
    may_widen: bool,
) -> Result<(), String> {
    let Some(secs) = secs else { return Ok(()) };
    check_timeout_secs(Some(secs))?;
    let global_max = crate::runtime_config::TimeoutPolicy::load(home_dir).max_secs.min(3600);
    if secs > global_max {
        return Err(format!("timeout_secs exceeds the global ceiling ({global_max} s)"));
    }
    if may_widen {
        return Ok(());
    }
    let ceiling = crate::runtime_config::employee_timeout_ceiling(home_dir, agent_id);
    if secs > ceiling {
        return Err(format!(
            "only an admin can give a goal more than the employee's own run limit ({ceiling} s)"
        ));
    }
    Ok(())
}

/// The created goal plus the flags a caller needs to render its own response.
#[derive(Debug)]
pub struct GoalCreated {
    pub task: TaskRow,
    pub plan_first: bool,
}

/// Preserve entry refusals until the transport can choose the real audience.
#[derive(Debug)]
pub(crate) enum GoalCreateError {
    Entry(crate::entry_gate::EntryRefusal),
    Other(String),
}
impl From<String> for GoalCreateError {
    fn from(error: String) -> Self { Self::Other(error) }
}
impl From<&str> for GoalCreateError {
    fn from(error: &str) -> Self { Self::Other(error.into()) }
}
impl GoalCreateError {
    fn operator_text(self) -> String {
        match self {
            Self::Entry(refusal) => refusal.user_text("dashboard:task-create", None, "task-create"),
            Self::Other(error) => error,
        }
    }
}

pub(crate) async fn create_goal_task_for_chat(
    home_dir: &Path, store: &TaskStore, req: GoalCreateRequest,
) -> Result<GoalCreated, GoalCreateError> {
    create_goal_task_inner(home_dir, store, req, None, None).await
}

/// Create one autonomous goal task. `Err` is a caller-facing message.
pub async fn create_goal_task(
    home_dir: &Path,
    store: &TaskStore,
    req: GoalCreateRequest,
) -> Result<GoalCreated, String> {
    create_goal_task_inner(home_dir, store, req, None, None).await.map_err(GoalCreateError::operator_text)
}

/// Create a goal with a caller-owned admission future, polled only after planning.
/// The shared lease spans the durable insertion, never the model call.
pub async fn create_goal_task_with_admission(
    home_dir: &Path,
    store: &TaskStore,
    req: GoalCreateRequest,
    admission: duduclaw_core::autonomy_handoff::AdmissionFuture,
) -> Result<GoalCreated, String> {
    create_goal_task_inner(home_dir, store, req, None, Some(admission)).await.map_err(GoalCreateError::operator_text)
}

/// The same goal contract, with an atomic scheduled-slot fence at insert.
pub(crate) async fn create_scheduled_goal_task(
    home_dir: &Path,
    store: &TaskStore,
    req: GoalCreateRequest,
    slot: &crate::task_store::AssignScheduleSlot<'_>,
) -> Result<GoalCreated, String> {
    create_goal_task_inner(home_dir, store, req, Some(slot), None).await.map_err(GoalCreateError::operator_text)
}

fn check_creation_assignee(home_dir: &Path, agent_id: &str) -> Result<(), GoalCreateError> {
    if let Err(message) = duduclaw_core::agent_seats::validate_task_assignee(home_dir, Some(agent_id)) {
        return Err(match crate::entry_gate::malformed_assignee_refusal(home_dir, agent_id) {
            Some(refusal) => GoalCreateError::Entry(refusal),
            None => GoalCreateError::Other(message.into()),
        });
    }
    crate::entry_gate::check_task_assignee(home_dir, agent_id)
        .map_err(GoalCreateError::Entry)?;
    Ok(())
}

async fn create_goal_task_inner(
    home_dir: &Path,
    store: &TaskStore,
    req: GoalCreateRequest,
    slot: Option<&crate::task_store::AssignScheduleSlot<'_>>,
    admission: Option<duduclaw_core::autonomy_handoff::AdmissionFuture>,
) -> Result<GoalCreated, GoalCreateError> {
    crate::machine_employee::check_target(home_dir, &req.agent_id, req.on_behalf_of.as_deref())?;
    if slot.is_some() {
        crate::on_behalf_of::access::check_main_target(
            home_dir, req.on_behalf_of.as_deref(), &req.agent_id,
        ).await?;
    } else {
        Box::pin(crate::on_behalf_of::access::check_main_target_for(
            home_dir, req.on_behalf_of.as_deref(), &req.agent_id,
            crate::on_behalf_of::access::MainUse::Assign,
        )).await?;
    }
    check_creation_assignee(home_dir, &req.agent_id)?;
    let description = req.description.trim();
    if description.is_empty() {
        return Err("description is required".into());
    }
    let description = duduclaw_core::truncate_chars(description, 4000);
    let acceptance = req
        .acceptance_criteria
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| duduclaw_core::truncate_chars(s, 4000));
    let priority = match req.priority.trim() {
        "" => "medium",
        p @ ("low" | "medium" | "high" | "urgent") => p,
        other => return Err(format!("invalid priority: {other}").into()),
    };
    // Structured outcome spec: fail-closed parse — a malformed spec refuses
    // the whole create rather than silently dropping the contract.
    let outcome_tag = match req
        .outcome
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::outcome_spec::OutcomeSpec::parse)
    {
        Some(Ok(spec)) => spec.to_tag(),
        Some(Err(e)) => return Err(format!("outcome 產出驗收格式錯誤：{e}").into()),
        None => None,
    };
    if req
        .cost_cap_cents
        .is_some_and(|cap| cap == 0 || cap > i64::MAX as u64)
    {
        return Err("cost_cap_cents must be a positive integer <= 9223372036854775807".into());
    }
    check_timeout_secs(req.timeout_secs)?;
    // Every producer, including Admins and scheduled goals, obeys the
    // deployment ceiling. Caller-specific widening is checked at admission.
    check_timeout_widening(home_dir, &req.agent_id, req.timeout_secs, true)?;
    let duration_hours = match req.duration_hours {
        None => None,
        Some(h) if (1.0..=720.0).contains(&h) => Some(h),
        Some(_) => return Err("duration_hours must be between 1 and 720".into()),
    };
    let risk_boundary = req
        .risk_boundary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| duduclaw_core::truncate_chars(s, 2000));

    let task_id = req
        .task_id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    // Title reflects the goal itself — computed from the base description
    // BEFORE the belief-declaration teaching paragraph is appended below, so
    // the 60-char truncation never crowds out the actual goal text with
    // boilerplate. Only the first non-empty line: a multi-line goal (the
    // 交辦任務 page's skill header, an appended attachment list) would
    // otherwise run its later lines into the title.
    let first_line = description
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let title = duduclaw_core::truncate_chars(first_line, 60);
    let description = if req.require_beliefs {
        format!(
            "{description}\n\n【信念申報要求】執行期間對目標相關的可量測外部指標用 \
             belief_submit 申報結構化預測（方向+信心 0-1+基準值），結果可得時用 \
             belief_settle 結算；驗收時需附申報與結算摘要。"
        )
    } else {
        description
    };
    let mut task = TaskRow::new(
        task_id.clone(),
        title,
        description.clone(),
        priority.to_string(),
        req.agent_id.clone(),
        req.created_by.clone(),
    );
    task.status = "todo".to_string();
    task.goal_mode = true;
    task.parent_task_id = req.parent_task_id.clone();
    let mut acceptance_criteria = acceptance.unwrap_or_else(|| description.clone());
    if req.require_beliefs {
        acceptance_criteria.push_str("；至少一筆 belief_submit 申報且已知結果者皆已結算");
    }
    task.acceptance_criteria = Some(acceptance_criteria.clone());
    // H9-G goal contract freeze (harness-borrowings 2026-08 WP-D): the judge
    // reads this column, never the mutable `acceptance_criteria` field.
    task.acceptance_criteria_baseline = Some(acceptance_criteria);
    // WP-G2: number the frozen baseline into a per-criterion ledger, once,
    // at the same frozen-contract moment. `[goal_loop] criteria_ledger =
    // "off"` (or an empty baseline) creates none, and a goal without a
    // ledger behaves exactly as before WP-G2.
    task.criteria_ledger = crate::goal_loop::criteria_ledger::ledger_for_new_goal(
        home_dir,
        &task_id,
        task.acceptance_criteria_baseline.as_deref(),
    );
    if let Some(tag) = &outcome_tag {
        task.tags = tag.clone();
    }
    if let Some(hours) = duration_hours {
        task.deadline_at =
            Some((Utc::now() + ChronoDuration::minutes((hours * 60.0).round() as i64)).to_rfc3339());
    }
    task.cost_cap_cents = req.cost_cap_cents;
    task.timeout_secs = req.timeout_secs;
    task.risk_boundary = risk_boundary;
    task.on_behalf_of = req.on_behalf_of.clone();
    task.a2a_owner = req.a2a_owner.clone();
    task.created_via = req.on_behalf_of.as_ref().and(req.created_via.clone());
    if let Some((channel, chat_id)) = &req.source {
        if !channel.is_empty() {
            task.source_channel = Some(channel.clone());
        }
        task.source_chat_id = Some(chat_id.clone());
        task.source_discord_guild_id = (channel == "discord")
            .then(|| crate::discord::guild_id_for_channel(home_dir, chat_id))
            .flatten();
        task.source_origin_proof = req.source_origin_proof.clone();
        if channel == crate::scheduled_webchat::CHANNEL {
            // MCP carries the gateway-stamped target; history uses the exact
            // session id. Keep even an unproven source so it cannot fall back.
            task.source_chat_id = Some(crate::scheduled_webchat::target_parts(chat_id).0.to_owned());
            if let Err(reason) = crate::recipient_guard::origin::verify_webchat_goal(home_dir, &task) {
                task.source_origin_proof = None;
                crate::goal_webchat::audit(home_dir, &task.assigned_to, &task.id,
                    task.source_chat_id.as_deref(), &format!("dropped:{}", reason.code()));
            }
        }
    }

    crate::team_composer::check_team_dispatchable(home_dir, &req.agent_id)?;

    // I-1c "想一想": generate the plan and park the task `needs_human` instead
    // of `todo` — runs synchronously, so no dispatch-engine round (not even a
    // restricted one) ever starts before a human approves. Fail-closed: a
    // planner failure never falls through to the normal `todo` path —
    // `apply_plan_first_result`'s `Err` branch still parks `needs_human`,
    // under the `infra` pause class, for a human to retry or cancel.
    if req.plan_first {
        let criteria_for_plan = task.acceptance_criteria.as_deref().unwrap_or("");
        let callers: Vec<String> = crate::autonomous_runtime::task_caller(home_dir, &task)
            .into_iter().collect();
        let (plan_result, plan_review) = crate::autonomous_runtime::scope(
            home_dir, &task.assigned_to, &callers,
            crate::goal_loop::plan_review::generate_plan_first_reviewed(home_dir, &task.description, criteria_for_plan),
        ).await;
        if let Err(e) = &plan_result {
            warn!(
                agent = %req.agent_id,
                error = %e,
                "goal plan-first: planner failed — parking needs_human (infra class) instead of auto-starting"
            );
        }
        crate::goal_plan::apply_plan_first_result(&mut task, plan_result);
        task.plan_review = plan_review;
    }

    let admission = match admission {
        Some(admission) => admission.await?,
        None => None,
    };
    check_creation_assignee(home_dir, &req.agent_id)?;
    if let Some((message_id, payload_sha256)) = &req.a2a_request {
        if slot.is_some() || req.plan_first {
            return Err("A2A does not support scheduled or planned creation".into());
        }
        duduclaw_core::agent_seats::validate_task_assignee(home_dir, Some(&req.agent_id))
            .map_err(str::to_string)?;
        if let Some(existing) = store.insert_a2a_task(&task, message_id, payload_sha256).await? {
            return Ok(GoalCreated { task: existing, plan_first: false });
        }
    } else {
        duduclaw_core::agent_seats::validate_task_assignee(home_dir, Some(&req.agent_id))
            .map_err(str::to_string)?;
        match slot {
            Some(slot) => store.insert_assign_schedule_task(&task, slot).await,
            None => store.insert_task(&task).await,
        }.map_err(|e| format!("create goal task: {e}"))?;
    }

    // Freeze the team once, at the same contract boundary as the baseline.
    // Non-fatal validation failures (e.g. same-family verifier) run Solo.
    // A fatal refusal after the precheck means config changed during creation;
    // keep the successful insert and let the goal loop park this task.
    let freeze = crate::team_composer::freeze_for_task(home_dir, store, &task_id, &req.agent_id).await;
    if let crate::team_composer::FreezeOutcome::Frozen(spec) = &freeze {
        task.team_spec_json = serde_json::to_string(spec).ok();
    }
    let _ = store
        .append_activity(&crate::task_store::ActivityRow {
            id: uuid::Uuid::new_v4().to_string(),
            event_type: "goal_loop.created".into(),
            agent_id: req.agent_id.clone(),
            task_id: Some(task_id),
            summary: if req.plan_first {
                format!(
                    "{}產生執行計畫「{}」，等待核准後才開始執行",
                    req.source_label,
                    duduclaw_core::truncate_chars(&description, 60)
                )
            } else {
                format!(
                    "{}指派目標任務「{}」",
                    req.source_label,
                    duduclaw_core::truncate_chars(&description, 60)
                )
            },
            timestamp: Utc::now().to_rfc3339(),
            metadata: req.on_behalf_of.as_ref().map(|who| {
                serde_json::json!({
                    "on_behalf_of": who,
                    "created_via": req.created_via,
                    "via": req.grant_via,
                })
                .to_string()
            }),
        })
        .await;

    drop(admission);
    Ok(GoalCreated {
        task,
        plan_first: req.plan_first,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(agent: &str) -> GoalCreateRequest {
        GoalCreateRequest {
            agent_id: agent.to_string(),
            created_by: "goal:test".to_string(),
            description: "整理報表".to_string(),
            acceptance_criteria: None,
            priority: String::new(),
            outcome: None,
            duration_hours: None,
            risk_boundary: None,
            require_beliefs: false,
            plan_first: false,
            parent_task_id: None,
            source_label: String::new(),
            ..Default::default()
        }
    }

    async fn store_in(home: &Path) -> TaskStore {
        let dir = home.join("agents/a");
        std::fs::create_dir_all(&dir).unwrap();
        if !dir.join("agent.toml").exists() {
            std::fs::write(dir.join("agent.toml"), "[agent]\nname = 'a'\nstatus = 'active'\n[model]\npreferred = 'claude-sonnet-4-6'\n").unwrap();
        }
        TaskStore::open(home).expect("open task store")
    }

    #[tokio::test]
    async fn goal_core_refuses_unavailable_actual_assignees_without_inserting() {
        let home = tempfile::tempdir().unwrap();
        let store = store_in(home.path()).await;
        for (id, profile) in [
            ("deleted", "[agent]\nstatus = 'deleted'\n[model]\npreferred = 'claude-sonnet-4-6'"),
            ("archived", "[agent]\nstatus = 'archived'\n[model]\npreferred = 'claude-sonnet-4-6'"),
            ("malformed", "[agent"),
        ] {
            let dir = home.path().join("agents").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("agent.toml"), profile).unwrap();
        }
        for id in ["deleted", "archived", "malformed", "missing"] {
            let error = create_goal_task(home.path(), &store, req(id)).await.unwrap_err();
            if id == "malformed" {
                assert!(error.contains("agent_config_unreadable"));
            } else {
                assert_eq!(error, duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_MESSAGE);
            }
            assert!(store.list_tasks(None, None, None).await.unwrap().is_empty(), "{id}");
        }
        assert!(create_goal_task(home.path(), &store, req("a")).await.is_ok());
    }

    #[tokio::test]
    async fn goal_core_rechecks_assignee_after_admission() {
        let home = tempfile::tempdir().unwrap();
        let store = store_in(home.path()).await;
        let profile = home.path().join("agents/a/agent.toml");
        let admission = Box::pin(async move {
            std::fs::write(profile, "[agent]\nname = 'a'\nstatus = 'archived'\n[model]\npreferred = 'claude-sonnet-4-6'\n").unwrap();
            Ok(None)
        });
        let error = create_goal_task_with_admission(home.path(), &store, req("a"), admission)
            .await.unwrap_err();
        assert_eq!(error, duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_MESSAGE);
        assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn listed_main_goal_is_allowed_but_scheduled_goal_is_not() {
        let home = tempfile::tempdir().unwrap();
        let store = store_in(home.path()).await;
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "main", "Main", "@main", "main",
            "[capabilities]\nallowed_tools = ['Read']\ndenied_tools = ['Bash']\n");
        std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent = 'main'\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@test.local", "Admin", "TeamPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
        let employee = db.create_user("employee@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
        let mut request = req("main");
        request.on_behalf_of = Some(format!("user:{}", employee.id));
        assert_eq!(create_goal_task(home.path(), &store, request.clone()).await.unwrap_err(),
            crate::on_behalf_of::access::MAIN_TURN_REFUSAL);
        {
            let _list = crate::on_behalf_of::access::test_list_in_effect_for(home.path());
            let created = create_goal_task(home.path(), &store, request.clone()).await;
            assert!(created.is_ok(), "{created:?}");
            let slot = crate::task_store::AssignScheduleSlot {
                id: "schedule", slot: "slot", next: None, now: Utc::now(),
            };
            assert_eq!(create_scheduled_goal_task(home.path(), &store, request, &slot).await.unwrap_err(),
                "主代理僅管理員可以使用。");
            assert_eq!(store.list_tasks(None, None, None).await.unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn goal_creation_refuses_non_admin_main_despite_record_mode_and_binding() {
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        for (id, role) in [("main", "main"), ("configured", "specialist"), ("sales", "specialist")] {
            crate::trigger_route::tests::write_agent(&agents, id, id, &format!("@{id}"), role, "");
        }
        std::fs::write(home.path().join("config.toml"),
            "[general]\ndefault_agent = \"configured\"\n[delegation]\nhuman_principal = \"record\"\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let employee = db.create_user("employee@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
        let principal = format!("user:{}", employee.id);
        let store = store_in(home.path()).await;
        for target in ["main", "configured", "default"] {
            db.bind_agent(&employee.id, target, duduclaw_auth::AccessLevel::Owner).unwrap();
            let mut request = req(target);
            request.on_behalf_of = Some(principal.clone());
            assert!(create_goal_task(home.path(), &store, request).await.is_err(), "{target}");
        }
        assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
        let mut request = req("sales");
        request.on_behalf_of = Some(principal.clone());
        let created = create_goal_task(home.path(), &store, request).await.unwrap();
        assert_eq!(created.task.on_behalf_of, Some(principal));
    }

    #[tokio::test]
    async fn refused_goal_creation_inserts_no_task() {
        for global in [false, true] {
            for body in [
                "[team]\nbroken = [",
                "[team.roles.verifier]\nruntime = \"antigravity\"\n",
                "[team.roles.verifier]\nmodel = 42\n",
            ] {
                let home = tempfile::tempdir().unwrap();
                let agent_dir = home.path().join("agents/a");
                std::fs::create_dir_all(&agent_dir).unwrap();
                let path = if global { home.path().join("config.toml") } else { agent_dir.join("agent.toml") };
                let profile = if global { body.to_string() } else {
                    format!("[agent]\nname='a'\nstatus='active'\n[model]\npreferred='claude-sonnet-4-6'\n{body}")
                };
                std::fs::write(path, profile).unwrap();
                let store = store_in(home.path()).await;
                let error = create_goal_task(home.path(), &store, req("a")).await.unwrap_err();
                assert!(!error.contains(&home.path().display().to_string()));
                assert!(!error.contains("broken"));
                let slot = crate::task_store::AssignScheduleSlot {
                    id: "schedule", slot: "slot", next: None, now: Utc::now(),
                };
                let scheduled = create_scheduled_goal_task(home.path(), &store, req("a"), &slot)
                    .await.unwrap_err();
                assert_eq!(scheduled, error, "the schedule path must refuse before its insert fence");
                let conn = rusqlite::Connection::open(home.path().join("tasks.db")).unwrap();
                let count: i64 = conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap();
                assert_eq!(count, 0);
            }
        }
    }

    #[tokio::test]
    async fn goal_create_webchat_proof_failure_keeps_task_and_refused_source() {
        let f = crate::scheduled_webchat::tests::fixture("a").await;
        // This is an ordinary employee, not an unknown/main target.
        crate::trigger_route::tests::write_agent(&f.home.path().join("agents"),
            "a", "Assistant", "@a", "specialist", "");
        std::fs::write(f.home.path().join("config.toml"), "").unwrap();
        let store = store_in(f.home.path()).await;
        let mut request = req("a");
        request.source = Some(("webchat".into(), f.target.clone()));
        request.on_behalf_of = Some(format!("user:{}", f.user));
        request.created_via = Some("agent".into());
        request.source_origin_proof = Some("invalid".into());
        let task = create_goal_task(f.home.path(), &store, request.clone()).await.unwrap().task;
        assert!(task.source_origin_proof.is_none());
        assert_eq!(task.source_chat_id.as_deref(), Some(f.session.as_str()));
        assert!(matches!(crate::goal_notify::goal_target(f.home.path(), &task),
            crate::goal_notify::GoalTarget::Refused(crate::recipient_guard::origin::OriginDenial::NoProof)));
        request.source_origin_proof = Some(f.proof.clone());
        let task = create_goal_task(f.home.path(), &store, request).await.unwrap().task;
        assert_eq!(task.source_origin_proof.as_deref(), Some(f.proof.as_str()));
        assert!(matches!(crate::goal_notify::goal_target(f.home.path(), &task),
            crate::goal_notify::GoalTarget::WebChat { .. }));
    }

    /// The contract freeze is the whole point of routing both callers here:
    /// the judge-visible baseline must exist even when the caller supplied no
    /// explicit criteria.
    #[tokio::test]
    async fn goal_create_core_freezes_the_goal_text_as_the_baseline() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;
        let created = create_goal_task(home.path(), &store, req("a"))
            .await
            .expect("create");
        assert!(created.task.goal_mode);
        assert_eq!(created.task.status, "todo");
        assert_eq!(
            created.task.acceptance_criteria_baseline.as_deref(),
            Some("整理報表")
        );
        assert_eq!(created.task.priority, "medium");
    }

    /// A multi-line goal is titled by its first non-empty line only.
    #[tokio::test]
    async fn goal_create_core_titles_by_the_first_line() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;
        let mut r = req("a");
        r.description = "\n  技能「試算表」：只看本週\n技能 ID：xlsx\n附件：…".to_string();
        let created = create_goal_task(home.path(), &store, r).await.expect("create");
        assert_eq!(created.task.title, "技能「試算表」：只看本週");
    }

    /// Round 4 (H-2a): a goal created during a round carries the parent the
    /// caller resolved (the round's task), so its spend counts toward it.
    #[tokio::test]
    async fn goal_create_core_keeps_the_parent() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;
        let parent = create_goal_task(home.path(), &store, req("a"))
            .await
            .expect("parent");
        let mut r = req("a");
        r.parent_task_id = Some(parent.task.id.clone());
        let child = create_goal_task(home.path(), &store, r).await.expect("child");
        assert_eq!(child.task.parent_task_id.as_deref(), Some(parent.task.id.as_str()));
        let stored = store.get_task(&child.task.id).await.unwrap().unwrap();
        assert_eq!(stored.parent_task_id.as_deref(), Some(parent.task.id.as_str()));
    }

    #[tokio::test]
    async fn goal_create_core_freezes_explicit_criteria() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;
        let mut r = req("a");
        r.acceptance_criteria = Some("含營收圖表".into());
        let created = create_goal_task(home.path(), &store, r).await.expect("create");
        assert_eq!(
            created.task.acceptance_criteria_baseline.as_deref(),
            Some("含營收圖表")
        );
    }

    /// WP-G2: the default mode (`report`, no config) numbers the frozen
    /// baseline into a ledger; `off` creates none.
    #[tokio::test]
    async fn goal_create_core_builds_the_criteria_ledger_unless_off() {
        use crate::goal_loop::criteria_ledger::{CriteriaLedger, CriterionStatus};
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;
        let mut r = req("a");
        r.acceptance_criteria = Some("含營收圖表\n\n寄出月報".into());
        let created = create_goal_task(home.path(), &store, r).await.expect("create");
        let stored = store.get_task(&created.task.id).await.unwrap().unwrap();
        let ledger = CriteriaLedger::from_json(stored.criteria_ledger.as_deref()).expect("ledger");
        assert_eq!(ledger.units.len(), 2);
        assert_eq!(ledger.units[1].handle, "C2");
        assert_eq!(ledger.units[1].text, "寄出月報");
        assert!(ledger.units.iter().all(|u| u.status == CriterionStatus::Planned));
        assert!(ledger.units[0].id.starts_with(&created.task.id));

        std::fs::write(
            home.path().join("config.toml"),
            "[goal_loop]\ncriteria_ledger = \"off\"\n",
        )
        .unwrap();
        let created = create_goal_task(home.path(), &store, req("a")).await.expect("create");
        let stored = store.get_task(&created.task.id).await.unwrap().unwrap();
        assert!(stored.criteria_ledger.is_none());
    }

    /// Fail-closed validation lives here so both rails reject the same inputs
    /// with the same message.
    #[tokio::test]
    async fn goal_create_core_rejects_bad_priority_outcome_and_duration() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;

        let mut r = req("a");
        r.priority = "urgentish".into();
        assert_eq!(
            create_goal_task(home.path(), &store, r).await.unwrap_err(),
            "invalid priority: urgentish"
        );

        let mut r = req("a");
        r.duration_hours = Some(0.5);
        assert_eq!(
            create_goal_task(home.path(), &store, r).await.unwrap_err(),
            "duration_hours must be between 1 and 720"
        );

        let mut r = req("a");
        r.description = "   ".into();
        assert_eq!(
            create_goal_task(home.path(), &store, r).await.unwrap_err(),
            "description is required"
        );
    }

    #[test]
    fn timeout_secs_parses_only_whole_seconds_in_range() {
        use serde_json::json;
        assert_eq!(parse_timeout_secs(&json!({})).unwrap(), None);
        assert_eq!(parse_timeout_secs(&json!({"timeout_secs": null})).unwrap(), None);
        assert_eq!(parse_timeout_secs(&json!({"timeout_secs": 1800})).unwrap(), Some(1800));
        for bad in [json!(0), json!(29), json!(14401), json!(-60), json!(90.5), json!("600")] {
            assert!(parse_timeout_secs(&json!({"timeout_secs": bad})).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_an_admin_may_exceed_the_employee_limit() {
        let home = tempfile::tempdir().expect("tempdir");
        let dir = home.path().join("agents/anna");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[runtime]\ntimeout_secs = 300\n").unwrap();
        assert!(check_timeout_widening(home.path(), "anna", Some(300), false).is_ok());
        assert!(check_timeout_widening(home.path(), "anna", Some(120), false).is_ok());
        assert!(check_timeout_widening(home.path(), "anna", Some(301), false).is_err());
        assert!(check_timeout_widening(home.path(), "anna", Some(3600), true).is_ok());
        assert!(check_timeout_widening(home.path(), "anna", None, false).is_ok());
        // Unreadable employee config ⇒ the default limit, never more.
        assert!(check_timeout_widening(home.path(), "ghost", Some(301), false).is_err());
    }

    #[tokio::test]
    async fn a_goal_keeps_its_run_limit_and_refuses_out_of_range() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = store_in(home.path()).await;
        let mut r = req("a");
        r.timeout_secs = Some(1800);
        let created = create_goal_task(home.path(), &store, r).await.expect("create");
        assert_eq!(created.task.timeout_secs, Some(1800));
        let mut bad = req("a");
        bad.timeout_secs = Some(4000);
        assert!(create_goal_task(home.path(), &store, bad).await.is_err());
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn global_ceiling_also_restricts_admin_goals() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[runtime]\nmax_timeout_secs=600\n").unwrap();
        assert!(check_timeout_widening(home.path(), "worker", Some(601), true).is_err());
        assert!(check_timeout_widening(home.path(), "worker", Some(600), true).is_ok());
    }

    #[test]
    fn global_default_and_ceiling_never_widen_non_admin_goal_authority() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[runtime]\nprovider='claude'\n").unwrap();
        std::fs::write(home.path().join("config.toml"), "[runtime]\ndefault_timeout_secs=1200\nmax_timeout_secs=7200\n").unwrap();
        assert!(check_timeout_widening(home.path(), "worker", Some(301), false).is_err());
        assert!(check_timeout_widening(home.path(), "worker", Some(300), false).is_ok());
        std::fs::write(dir.join("agent.toml"), "[runtime]\nprovider='claude'\ntimeout_secs=120\n").unwrap();
        assert!(check_timeout_widening(home.path(), "worker", Some(121), false).is_err());
    }
}

#[cfg(test)]
mod configured_timeout_tests {
    use super::*;
    #[test]
    fn goals_remain_capped_at_one_hour_with_a_larger_global_ceiling() {
        let home = tempfile::tempdir().unwrap();
        for max in [600, 7200, 14400] {
            std::fs::write(home.path().join("config.toml"), format!("[runtime]\nmax_timeout_secs={max}\n")).unwrap();
            assert!(check_timeout_widening(home.path(), "anna", Some(max.min(3600)), true).is_ok());
            assert!(check_timeout_widening(home.path(), "anna", Some(max + 1), true).is_err());
        }
        assert!(parse_timeout_secs(&serde_json::json!({"timeout_secs":7200})).unwrap_err().contains("3600 (one hour)"));
        assert!(check_timeout_widening(home.path(), "anna", Some(7200), true).unwrap_err().contains("3600 (one hour)"));
    }
}

#[cfg(test)]
#[path = "goal_create_entry_tests.rs"]
mod entry_tests;
