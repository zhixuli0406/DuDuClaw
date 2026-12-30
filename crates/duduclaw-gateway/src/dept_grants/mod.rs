//! Request-local department authority. No existing binding or routing gate is widened here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use duduclaw_auth::acl::ContextOrigin;
use duduclaw_auth::{UserContext, UserRole, UserStatus};
use duduclaw_core::types::AgentRole;

use crate::handlers::MethodHandler;

pub(crate) use duduclaw_auth::dept_grants::GrantGroup;

pub(crate) mod methods;
pub(crate) mod reach;
pub(crate) mod rules;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantAction {
    Read, Create, Edit, Toggle, Remove, Restore, RunNow, RequestInstall, Decide,
}

impl GrantAction {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Create => "create",
            Self::Edit => "edit",
            Self::Toggle => "toggle",
            Self::Remove => "remove",
            Self::Restore => "restore",
            Self::RunNow => "run_now",
            Self::RequestInstall => "request_install",
            Self::Decide => "decide",
        }
    }
}

const WARN_THROTTLE_WINDOW: Duration = Duration::from_secs(300);
const WARN_THROTTLE_MAX_ENTRIES: usize = 256;
const WARN_KEY_USER_MAX_CHARS: usize = 64;
const USER_REF_MAX_CHARS: usize = 8;

/// Format a non-PII, log-safe short identifier for diagnostic warnings.
/// Strips control and bidi characters via `plain_line` and caps at 8 chars.
fn deidentified_user_ref(user_id: &str) -> String {
    let cleaned = duduclaw_core::plain_line(user_id, USER_REF_MAX_CHARS);
    if cleaned.is_empty() {
        "<empty>".to_owned()
    } else {
        cleaned
    }
}

#[derive(Debug, Clone, Copy)]
struct WarnThrottleEntry {
    last_emitted: Instant,
    suppressed: u64,
}

#[derive(Debug)]
struct WarnThrottle {
    window: Duration,
    max_entries: usize,
    entries: BTreeMap<(String, &'static str), WarnThrottleEntry>,
}

impl WarnThrottle {
    fn new(window: Duration, max_entries: usize) -> Self {
        Self {
            window,
            max_entries,
            entries: BTreeMap::new(),
        }
    }

    /// Record a warning occurrence for `(user_id, reason)`.
    /// Returns `Some(suppressed)` when a warning should be emitted now, or
    /// `None` when suppressed within the active window.
    fn record(&mut self, user_id: &str, reason: &'static str, now: Instant) -> Option<u64> {
        if self.max_entries == 0 {
            return Some(0);
        }
        let key = (
            duduclaw_core::truncate_chars(user_id, WARN_KEY_USER_MAX_CHARS),
            reason,
        );
        if let Some(entry) = self.entries.get_mut(&key) {
            if now.saturating_duration_since(entry.last_emitted) < self.window {
                entry.suppressed = entry.suppressed.saturating_add(1);
                return None;
            }
            let suppressed = entry.suppressed;
            entry.last_emitted = now;
            entry.suppressed = 0;
            return Some(suppressed);
        }
        if self.entries.len() >= self.max_entries {
            self.entries.retain(|_, entry| {
                now.saturating_duration_since(entry.last_emitted) < self.window
            });
            if self.entries.len() >= self.max_entries {
                let oldest_key = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_emitted)
                    .map(|(k, _)| k.clone());
                if let Some(oldest_key) = oldest_key {
                    self.entries.remove(&oldest_key);
                }
            }
        }
        self.entries.insert(
            key,
            WarnThrottleEntry {
                last_emitted: now,
                suppressed: 0,
            },
        );
        Some(0)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

static DENY_WARN_THROTTLE: OnceLock<Mutex<WarnThrottle>> = OnceLock::new();

fn deny_warn_throttle() -> &'static Mutex<WarnThrottle> {
    DENY_WARN_THROTTLE.get_or_init(|| {
        Mutex::new(WarnThrottle::new(
            WARN_THROTTLE_WINDOW,
            WARN_THROTTLE_MAX_ENTRIES,
        ))
    })
}

enum AccountGrantLoad {
    Granted(Vec<(String, Vec<GrantGroup>)>),
    SilentEmpty(&'static str),
    Denied { reason: &'static str, grant_count: usize },
}

/// Build again for each RPC; never cache this view on a connection.
#[derive(Default)]
pub(crate) struct DeptGrantView {
    grants: Vec<(String, Vec<GrantGroup>)>,
    home: PathBuf,
    ctx: Option<UserContext>,
    default_id: String,
    main_agents: BTreeSet<String>,
    loaded_agents: BTreeMap<String, String>,
}

impl DeptGrantView {
    pub(crate) async fn load(h: &MethodHandler, ctx: &UserContext) -> Self {
        if ctx.origin != ContextOrigin::DashboardSession
            || ctx.member_key_id.is_some()
            || ctx.user_id == "system"
        {
            return Self::silent_empty("ineligible_authentication_provenance");
        }
        if h.resolve_edition_profile().await.is_personal() {
            return Self::silent_empty("personal_edition");
        }
        let Some(db) = h.user_db().await else {
            return Self::denied(&ctx.user_id, "user_store_unavailable", 0);
        };
        let user_id = ctx.user_id.clone();
        let epoch = ctx.credential_epoch;
        let result = tokio::task::spawn_blocking(move || {
            let user = match db.get_user(&user_id) {
                Ok(Some(user)) => user,
                Ok(None) => {
                    return AccountGrantLoad::Denied {
                        reason: "account_missing",
                        grant_count: 0,
                    };
                }
                Err(_) => {
                    return AccountGrantLoad::Denied {
                        reason: "account_read_failed",
                        grant_count: 0,
                    };
                }
            };
            let grants = match db.dept_grants_for_user(&user_id) {
                Ok(grants) => grants,
                Err(_) => {
                    return AccountGrantLoad::Denied {
                        reason: "grant_read_failed",
                        grant_count: 0,
                    };
                }
            };
            let grant_count: usize = grants.iter().map(|(_, groups)| groups.len()).sum();
            if user.role != UserRole::Manager {
                if grant_count == 0 {
                    return AccountGrantLoad::SilentEmpty("non_manager_without_grants");
                }
                return AccountGrantLoad::Denied {
                    reason: "non_manager_with_residual_grants",
                    grant_count,
                };
            }
            if user.status != UserStatus::Active {
                return AccountGrantLoad::Denied {
                    reason: "account_inactive",
                    grant_count,
                };
            }
            if user.must_change_password {
                return AccountGrantLoad::Denied {
                    reason: "must_change_password",
                    grant_count,
                };
            }
            if !duduclaw_auth::mfa::credential_epoch_matches(epoch, user.credential_epoch) {
                return AccountGrantLoad::Denied {
                    reason: "credential_epoch_mismatch",
                    grant_count,
                };
            }
            if grant_count == 0 {
                return AccountGrantLoad::SilentEmpty("manager_without_grants");
            }
            AccountGrantLoad::Granted(grants)
        })
        .await;
        let grants = match result {
            Ok(AccountGrantLoad::Granted(grants)) => grants,
            Ok(AccountGrantLoad::SilentEmpty(reason)) => return Self::silent_empty(reason),
            Ok(AccountGrantLoad::Denied { reason, grant_count }) => {
                return Self::denied(&ctx.user_id, reason, grant_count);
            }
            Err(_) => return Self::denied(&ctx.user_id, "account_read_task_failed", 0),
        };
        let grant_count: usize = grants.iter().map(|(_, groups)| groups.len()).sum();

        let Some(mut view) = Self::load_targets(h).await else {
            return Self::denied(&ctx.user_id, "agent_targets_unavailable", grant_count);
        };
        view.grants = grants;
        view.ctx = Some(ctx.clone());
        view
    }

    /// Broker/push readers have no MethodHandler. Require the actual session
    /// provenance and re-read identity, epoch, grants and disk targets each time.
    pub(crate) fn load_session_home(home: &std::path::Path, ctx: &UserContext) -> Self {
        if ctx.origin != ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
            || ctx.user_id == "system" {
            return Self::empty();
        }
        Self::load_home_account(home, &ctx.user_id, Some(ctx)).unwrap_or_default()
    }

    /// Notification eligibility only. This never manufactures a dashboard session.
    pub(crate) fn notification_allows(home: &std::path::Path, user: &str, agent: &str) -> bool {
        Self::load_home_account(home, user, None).is_some_and(|view|
            department_grant_allows(&view, agent, GrantGroup::EgressReview, GrantAction::Read))
    }

    /// Only for an approver already resolved through a verified channel binding
    /// or a durable decision attributed to that authenticated account.
    pub(crate) fn load_verified_approver(home: &std::path::Path, user: &str) -> Self {
        Self::load_home_account(home, user, None).unwrap_or_default()
    }

    fn load_home_account(home: &std::path::Path, user: &str, session: Option<&UserContext>) -> Option<Self> {
        if !crate::team_edition::team_grants_enabled(home) { return None; }
        let db = crate::decision_notify::open_user_db_read_only(home).ok()??;
        let account = db.get_user(user).ok()??;
        if account.status != UserStatus::Active || account.role != UserRole::Manager
            || account.must_change_password { return None; }
        if session.is_some_and(|ctx|
            !duduclaw_auth::mfa::credential_epoch_matches(ctx.credential_epoch, account.credential_epoch)) {
            return None;
        }
        let grants = db.dept_grants_for_user(user).ok()?;
        let mut ctx = db.live_user_context(user).ok()??;
        if let Some(session) = session { ctx.origin = session.origin; }
        let raw = std::fs::read_to_string(home.join("config.toml")).ok()?;
        let default_id = crate::webchat::access::parse_gateway_default(&raw).ok()?;
        let mut view = Self { home: home.to_path_buf(), grants, ctx: Some(ctx), default_id,
            ..Self::default() };
        for entry in std::fs::read_dir(home.join("agents")).ok()? {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_dir() { continue; }
            let id = entry.file_name().into_string().ok()?;
            if duduclaw_core::is_internal_agent_dir(&id)
                || !duduclaw_core::is_valid_agent_id(&id) { continue; }
            let raw = match std::fs::read_to_string(entry.path().join("agent.toml")) {
                Ok(raw) => raw,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            let config: toml::Value = toml::from_str(&raw).ok()?;
            let info = config.get("agent")?;
            let name = info.get("name")?.as_str()?;
            let role: AgentRole = info.get("role")?.clone().try_into().ok()?;
            if role == AgentRole::Main || name == view.default_id || id == view.default_id {
                view.main_agents.insert(id.clone());
                view.main_agents.insert(name.to_owned());
            }
            view.loaded_agents.insert(id, name.to_owned());
        }
        Some(view)
    }

    async fn load_targets(h: &MethodHandler) -> Option<Self> {
        let home = h.home_dir().to_path_buf();
        let default_id = crate::webchat::access::gateway_default_id(&home).await.ok()?;
        let mut main_agents = BTreeSet::new();
        let mut loaded_agents = BTreeMap::new();
        {
            let registry = h.registry().read().await;
            for agent in registry.list() {
                let dir_id = agent.dir.file_name().and_then(|name| name.to_str());
                if agent.config.agent.role == AgentRole::Main
                    || agent.config.agent.name == default_id
                    || dir_id == Some(default_id.as_str())
                {
                    let Some(dir_id) = dir_id else {
                        return None;
                    };
                    main_agents.insert(agent.config.agent.name.clone());
                    main_agents.insert(dir_id.to_owned());
                }
                if let Some(dir_id) = dir_id {
                    loaded_agents.insert(dir_id.to_owned(), agent.config.agent.name.clone());
                }
            }
        }
        Some(Self { home, default_id, main_agents, loaded_agents, ..Self::default() })
    }

    fn silent_empty(reason: &'static str) -> Self {
        tracing::debug!(reason, "department grant view empty");
        Self::empty()
    }

    // Only fixed, non-sensitive reasons and de-identified summaries reach logs;
    // never include email, display names, tokens, or database error text.
    fn denied(user_id: &str, reason: &'static str, grant_count: usize) -> Self {
        let suppressed = match deny_warn_throttle().lock() {
            Ok(mut throttle) => throttle.record(user_id, reason, Instant::now()),
            Err(poisoned) => poisoned.into_inner().record(user_id, reason, Instant::now()),
        };
        let user_ref = deidentified_user_ref(user_id);
        if let Some(suppressed) = suppressed {
            tracing::warn!(
                user_ref = user_ref.as_str(),
                reason,
                grant_count,
                suppressed,
                "department grant view denied"
            );
        } else {
            tracing::debug!(
                user_ref = user_ref.as_str(),
                reason,
                grant_count,
                "department grant view denied (throttled)"
            );
        }
        Self::empty()
    }

    pub(crate) fn empty() -> Self { Self::default() }

    pub(crate) fn is_empty(&self) -> bool {
        self.ctx.is_none() || self.grants.iter().all(|(_, groups)| groups.is_empty())
    }

    pub(crate) fn departments_for(&self, g: GrantGroup) -> Vec<String> {
        self.grants.iter().filter(|(_, groups)| groups.contains(&g))
            .map(|(department, _)| department.clone()).collect()
    }
}

pub(crate) fn department_grant_allows(
    v: &DeptGrantView, agent: &str, g: GrantGroup, a: GrantAction,
) -> bool {
    if v.is_empty() { return false; }
    let Some(ctx) = v.ctx.as_ref() else { return false; };
    if ctx.owner_only_denied(agent) { return false; }
    let Ok(Some(department)) = grant_target_department(v, agent) else { return false; };
    // A present user principal never parses as Background. load admits only
    // live Managers in non-Personal editions, not the machine Admin shortcut.
    let principal = format!("user:{}", ctx.user_id);
    if crate::machine_employee::check_target(&v.home, agent, Some(&principal)).is_err() {
        return false;
    }
    v.grants.iter().any(|(name, groups)| name == &department && groups.contains(&g))
        && action_allowed(g, a)
}

/// Shared target checks for authorization and display. Errors stay unknown for
/// display callers; authorization always denies them.
fn grant_target_department(v: &DeptGrantView, agent: &str) -> Result<Option<String>, ()> {
    if !duduclaw_core::is_valid_agent_id(agent) || agent == v.default_id
        || v.main_agents.contains(agent) || !v.loaded_agents.contains_key(agent)
    { return Ok(None); }
    // Personal employees never inherit department grants, including for their
    // owner. Explicit Owner bindings remain the authority for owner operations.
    let owners = crate::personal_visibility::personal_owners(&v.home).map_err(|_| ())?;
    if owners.contains_key(agent) { return Ok(None); }
    // Registry roles can be stale; only exact loaded directory ids qualify.
    let raw = std::fs::read_to_string(v.home.join("agents").join(agent).join("agent.toml"))
        .map_err(|_| ())?;
    let config: toml::Value = toml::from_str(&raw).map_err(|_| ())?;
    let role: AgentRole = config.get("agent").and_then(|info| info.get("role"))
        .ok_or(())?.clone().try_into().map_err(|_| ())?;
    if role == AgentRole::Main { return Ok(None); }
    duduclaw_agent::skill_loader::try_authoritative_department(&v.home, agent)
}

/// DISPLAY ONLY: never use this cache or its results to authorize any operation.
/// One fresh users.db snapshot per distinct creator per list request; target
/// metadata and the registry/default/main snapshot are shared by all rows.
/// No session/origin requirement: this describes an account, not a login.
pub(crate) struct DisplayCreatorAccessCache {
    db: Option<std::sync::Arc<duduclaw_auth::UserDb>>,
    targets: Option<DeptGrantView>,
    grants_enabled: bool,
    creators: BTreeMap<String, Result<Option<duduclaw_auth::dept_grants::DisplayCreatorAccess>, String>>,
    departments: BTreeMap<String, Result<Option<String>, ()>>,
    machine_restricted: BTreeMap<String, Option<bool>>,
}

impl DisplayCreatorAccessCache {
    pub(crate) async fn load(h: &MethodHandler) -> Self {
        Self {
            db: h.user_db().await,
            targets: DeptGrantView::load_targets(h).await,
            grants_enabled: !h.resolve_edition_profile().await.is_personal(),
            creators: BTreeMap::new(), departments: BTreeMap::new(),
            machine_restricted: BTreeMap::new(),
        }
    }

    /// DISPLAY ONLY. None means unknown (serialize as null), never permission.
    pub(crate) fn display_creator_access_lost(&mut self, user_id: Option<&str>, agent: &str) -> Option<bool> {
        let Some(user_id) = user_id.filter(|id| !id.is_empty()) else { return Some(false); };
        let db = self.db.as_ref()?;
        let record = self.creators.entry(user_id.to_owned())
            .or_insert_with(|| db.display_creator_access(user_id));
        let record = record.as_ref().ok()?;
        let Some(record) = record else { return Some(true); };
        if record.user.status != UserStatus::Active { return Some(true); }
        if record.user.role == UserRole::Admin { return Some(false); }
        if record.bindings.get(agent).is_some_and(|level| level.at_least(duduclaw_auth::AccessLevel::Operator)) {
            return Some(false);
        }
        if !self.grants_enabled || record.user.role != UserRole::Manager
            || !record.grants.iter().any(|(_, groups)| groups.contains(&GrantGroup::Schedules))
            || !action_allowed(GrantGroup::Schedules, GrantAction::Toggle)
        { return Some(true); }
        let targets = self.targets.as_ref()?;
        let department = self.departments.entry(agent.to_owned())
            .or_insert_with(|| grant_target_department(targets, agent)).as_ref().ok()?;
        let Some(department) = department else { return Some(true); };
        if !record.grants.iter().any(|(name, groups)| name == department && groups.contains(&GrantGroup::Schedules)) {
            return Some(true);
        }
        if duduclaw_auth::acl::personal_restriction()
            .is_some_and(|r| r.denies_delegation(user_id, agent))
        {
            // This API conflates ownership denial with unreadable ownership.
            // Do not present that ambiguous result as a confirmed revocation.
            return None;
        }
        // Preserve unknown preset reads; do not re-read the creator via check_target.
        let restricted = *self.machine_restricted.entry(agent.to_owned())
            .or_insert_with(|| crate::machine_employee::restriction_known(&targets.home, agent));
        restricted
    }

    pub(crate) fn display_creator_name(&self, user_id: &str) -> Option<&str> {
        let name = self.creators.get(user_id)?.as_ref().ok()?.as_ref()?.user.display_name.trim();
        (!name.is_empty()).then_some(name)
    }
}

/// DISPLAY ONLY: rule ownership is department-based, never an agent binding.
/// Batch all rows through one request-local cache, reading each creator once.
pub(crate) struct DisplayAutopilotCreatorAccessCache {
    db: Option<std::sync::Arc<duduclaw_auth::UserDb>>,
    grants_enabled: bool,
    creators: BTreeMap<String, Result<Option<duduclaw_auth::dept_grants::DisplayCreatorAccess>, String>>,
}

impl DisplayAutopilotCreatorAccessCache {
    pub(crate) async fn load(h: &MethodHandler) -> Self {
        Self {
            db: h.user_db().await,
            grants_enabled: !h.resolve_edition_profile().await.is_personal(),
            creators: BTreeMap::new(),
        }
    }

    /// None is unknown and must become JSON null. Never use this to authorize.
    pub(crate) fn display_creator_access_lost(
        &mut self, user_id: Option<&str>, owner_department: Option<&str>,
    ) -> Option<bool> {
        let Some(user_id) = user_id else { return Some(false); };
        let db = self.db.as_ref()?;
        let record = self.creators.entry(user_id.to_owned())
            .or_insert_with(|| db.display_creator_access(user_id));
        let Some(record) = record.as_ref().ok()? else { return Some(true); };
        if record.user.status != UserStatus::Active { return Some(true); }
        if record.user.role == UserRole::Admin { return Some(false); }
        let Some(department) = owner_department else { return Some(true); };
        Some(!self.grants_enabled || record.user.role != UserRole::Manager
            || !record.grants.iter().any(|(name, groups)|
                name == department && groups.contains(&GrantGroup::Automation)))
    }
}

/// Exhaustive on both axes: every new group or action requires an explicit decision.
pub(crate) fn action_allowed(g: GrantGroup, a: GrantAction) -> bool {
    use GrantAction::*;
    match g {
        GrantGroup::Schedules => match a {
            Read | Create | Edit | Toggle | Remove | RunNow => true,
            Restore | RequestInstall | Decide => false,
        },
        GrantGroup::Automation => match a {
            Read | Create | Edit | Toggle | Remove => true,
            Restore | RunNow | RequestInstall | Decide => false,
        },
        GrantGroup::Skills => match a {
            Read | Toggle | Remove | Restore | RequestInstall => true,
            Create | Edit | RunNow | Decide => false,
        },
        GrantGroup::SkillsInstall => match a {
            Read | Create | Decide => true,
            Edit | Toggle | Remove | Restore | RunNow | RequestInstall => false,
        },
        GrantGroup::Cost => match a {
            Read => true,
            Create | Edit | Toggle | Remove | Restore | RunNow | RequestInstall | Decide => false,
        },
        GrantGroup::EgressReview => match a {
            Read | Decide => true,
            Create | Edit | Toggle | Remove | Restore | RunNow | RequestInstall => false,
        },
    }
}

/// Call only after a successful grant-backed mutation. Reads are never audited.
pub(crate) async fn record_grant_use(
    h: &MethodHandler, ctx: &UserContext, agent: &str, g: GrantGroup, a: GrantAction, method: &str,
) {
    if a == GrantAction::Read { return; }
    let Some(db) = h.user_db().await else {
        tracing::warn!("department grant audit failed: user store unavailable");
        return;
    };
    let actor = ctx.user_id.clone();
    let agent = agent.to_owned();
    let method = method.to_owned();
    match tokio::task::spawn_blocking(move || {
        db.record_dept_grant_use(&actor, &agent, g, a.as_str(), &method)
    }).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => tracing::warn!("department grant audit write failed"),
        Err(_) => tracing::warn!("department grant audit task failed"),
    }
}

#[cfg(test)]
pub(crate) mod tests;
