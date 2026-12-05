//! Who the sender of a message is, for deciding which employees they may
//! call. Every lookup failure narrows (fail closed): a broken identity store
//! never grants more than an unknown sender gets.
//!
//! A mapped account's callable set is its [`EffectiveAccess`] read from
//! `users.db` (`duduclaw_auth::org`): direct bindings plus, for a Manager,
//! the employees bound to anyone below them in the reporting tree. The
//! conversation's default employee and `[channels] public_trigger`
//! employees are open to every sender on top of that.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use duduclaw_agent::registry::LoadedAgent;
use duduclaw_auth::acl::PersonalRestriction;
use duduclaw_auth::{EffectiveAccess, GrantSource, UserDb, UserRole};

/// The human behind a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sender {
    /// An active dashboard Admin: may call everyone — except, in protected
    /// mode, another person's Personal employee (P1h N1). `user_id` is `None`
    /// only for a synthetic "everyone" sender (no real account).
    Admin { user_id: Option<String> },
    /// An active dashboard account and what it may call (read live).
    Account {
        user_id: String,
        access: Arc<EffectiveAccess>,
    },
    /// Nobody we can name: a messaging-app sender without a verified
    /// identity, a public web-widget visitor, or a failed lookup.
    Unmapped,
}

/// A sender, for `@` routing.
///
/// Outside WebChat, every sender may call the conversation's default
/// employee and employees opened with `[channels] public_trigger`. WebChat
/// restricts main-role and gateway-default employees to Admin or a precomputed
/// effective Enterprise person-list admission for conversations.
/// Calling anyone else needs a direct binding, a team grant (a Manager calling
/// a report's employee), a public trigger, or Admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderAccess {
    pub sender: Sender,
    pub(crate) credential_origin: duduclaw_auth::acl::ContextOrigin,
    /// Set only by WebChat; other channels retain their existing policy.
    pub webchat_scope: Option<WebChatScope>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebChatScope {
    pub default_agent: String,
    pub available: bool,
    /// Directory identities admitted for this sender's conversation only.
    main_converse: BTreeSet<String>,
    main_converse_listed: bool,
    main_assign: BTreeSet<String>,
    main_assign_listed: bool,
}

impl SenderAccess {
    /// An unmapped sender.
    pub fn unmapped() -> Self {
        Self {
            sender: Sender::Unmapped,
            credential_origin: duduclaw_auth::acl::ContextOrigin::Other,
            webchat_scope: None,
        }
    }

    /// From an effective access already loaded (an Admin role becomes
    /// [`Sender::Admin`]).
    pub fn from_effective(access: Arc<EffectiveAccess>) -> Self {
        let sender = if access.role == UserRole::Admin {
            Sender::Admin {
                user_id: Some(access.user_id.clone()),
            }
        } else {
            Sender::Account {
                user_id: access.user_id.clone(),
                access,
            }
        };
        Self { sender, credential_origin: duduclaw_auth::acl::ContextOrigin::Other, webchat_scope: None }
    }

    /// An account that may call only what everyone may (unknown, inactive
    /// or unreadable).
    pub fn no_bindings(user_id: &str) -> Self {
        Self {
            sender: Sender::Account {
                user_id: user_id.to_string(),
                access: Arc::new(empty_access(user_id, 0)),
            },
            credential_origin: duduclaw_auth::acl::ContextOrigin::Other,
            webchat_scope: None,
        }
    }

    /// Only authentication entry points may set this, never ACL lookup alone.
    pub(crate) fn with_credential_origin(mut self, origin: duduclaw_auth::acl::ContextOrigin) -> Self {
        self.credential_origin = origin;
        self.webchat_scope = None;
        self
    }

    pub(crate) fn for_webchat(mut self, default_agent: Result<String, String>) -> Self {
        let old = self.webchat_scope.take();
        let main_converse = old.as_ref().map(|s| s.main_converse.clone()).unwrap_or_default();
        let main_assign = old.as_ref().map(|s| s.main_assign.clone()).unwrap_or_default();
        let main_converse_listed = old.as_ref().is_some_and(|s| s.main_converse_listed);
        let main_assign_listed = old.is_some_and(|s| s.main_assign_listed);
        self.webchat_scope = Some(WebChatScope {
            available: default_agent.is_ok(),
            default_agent: default_agent.unwrap_or_default(),
            main_converse,
            main_converse_listed,
            main_assign,
            main_assign_listed,
        });
        self
    }

    /// Call before acquiring the registry lock. The list is never inferred from
    /// a message, a binding, a public trigger or an anonymous widget identity.
    pub(crate) async fn for_webchat_converse(self, home: &Path) -> Self {
        use crate::on_behalf_of::access::{main_access_listed, main_default_targets, main_turn_allowed, MainUse};
        let mut sender = self.for_webchat(crate::webchat::access::gateway_default_id(home).await);
        let scope = sender.webchat_scope.as_mut().expect("WebChat scope was set");
        scope.main_converse.clear();
        scope.main_converse_listed = false;
        if sender.credential_origin != duduclaw_auth::acl::ContextOrigin::DashboardSession { return sender; }
        if let Sender::Account { user_id, .. } = &sender.sender {
            scope.main_converse_listed = !crate::webchat::is_widget_visitor(user_id)
                && crate::on_behalf_of::access::main_list_refusal(home, Some(&format!("user:{user_id}")))
                    == crate::on_behalf_of::access::MAIN_TURN_REFUSAL;
            if !crate::webchat::is_widget_visitor(user_id)
                && main_access_listed(home, user_id, MainUse::Converse).unwrap_or(false)
            {
                if !scope.available { return sender; }
                if let Ok(targets) = Box::pin(main_default_targets(home)).await {
                    for target in targets {
                        if Box::pin(main_turn_allowed(home, user_id, &target, MainUse::Converse))
                            .await.unwrap_or(false)
                        {
                            scope.main_converse.insert(target);
                        }
                    }
                }
            }
        }
        sender
    }

    /// Assignment admission is precomputed separately, before the registry lock.
    pub(crate) async fn for_assign(self, home: &Path) -> Self {
        use crate::on_behalf_of::access::{main_access_listed, main_default_targets, main_turn_allowed, MainUse};
        let mut sender = self.for_webchat(crate::webchat::access::gateway_default_id(home).await);
        let scope = sender.webchat_scope.as_mut().expect("assignment scope was set");
        scope.main_assign.clear();
        scope.main_assign_listed = false;
        if sender.credential_origin != duduclaw_auth::acl::ContextOrigin::DashboardSession { return sender; }
        if let Sender::Account { user_id, .. } = &sender.sender {
            scope.main_assign_listed = !crate::webchat::is_widget_visitor(user_id)
                && crate::on_behalf_of::access::main_list_refusal(home, Some(&format!("user:{user_id}")))
                    == crate::on_behalf_of::access::MAIN_TURN_REFUSAL;
            if !crate::webchat::is_widget_visitor(user_id)
                && main_access_listed(home, user_id, MainUse::Assign).unwrap_or(false)
            {
                if !scope.available { return sender; }
                if let Ok(targets) = Box::pin(main_default_targets(home)).await {
                    for target in targets {
                        if Box::pin(main_turn_allowed(home, user_id, &target, MainUse::Assign))
                            .await.unwrap_or(false)
                        {
                            scope.main_assign.insert(target);
                        }
                    }
                }
            }
        }
        sender
    }

    pub(crate) fn main_assign_allowed(&self, agent: &LoadedAgent) -> bool {
        self.credential_origin == duduclaw_auth::acl::ContextOrigin::DashboardSession
            && matches!(self.sender, Sender::Account { .. })
            && self.webchat_scope.as_ref().is_some_and(|scope| {
                scope.available && is_main_target(scope, agent)
                    && agent.dir.file_name().and_then(|id| id.to_str())
                        .is_some_and(|id| scope.main_assign.contains(id))
                    && crate::on_behalf_of::access::loaded_access_effective(agent).unwrap_or(false)
            })
    }

    pub(crate) fn main_assign_refusal(&self, agent: &LoadedAgent) -> Option<&'static str> {
        (self.webchat_scope.as_ref().is_some_and(|scope|
            scope.main_assign_listed && is_main_target(scope, agent))
            && !self.main_assign_allowed(agent))
            .then_some(crate::on_behalf_of::access::MAIN_TURN_REFUSAL)
    }

    pub(crate) fn main_converse_refusal(&self, agent: &LoadedAgent) -> Option<&'static str> {
        (self.webchat_scope.as_ref().is_some_and(|scope|
            scope.main_converse_listed && is_main_target(scope, agent))
            && !self.main_converse_allowed(agent))
            .then_some(crate::on_behalf_of::access::MAIN_TURN_REFUSAL)
    }

    pub(crate) fn main_converse_allowed(&self, agent: &LoadedAgent) -> bool {
        self.credential_origin == duduclaw_auth::acl::ContextOrigin::DashboardSession
            && matches!(self.sender, Sender::Account { .. })
            && self.webchat_scope.as_ref().is_some_and(|scope| {
                scope.available && is_main_target(scope, agent)
                    && agent.dir.file_name().and_then(|id| id.to_str())
                        .is_some_and(|id| scope.main_converse.contains(id))
                    && crate::on_behalf_of::access::loaded_access_effective(agent).unwrap_or(false)
            })
    }

    /// Management keeps the legacy Admin-only main gate.
    pub(crate) fn webchat_allows_work(&self, agent: &LoadedAgent) -> bool {
        (matches!(self.sender, Sender::Admin { .. })
            && self.credential_origin != duduclaw_auth::acl::ContextOrigin::MemberKey)
            || self.webchat_scope.as_ref().is_none_or(|scope|
                scope.available && !is_main_target(scope, agent))
    }

    pub(crate) fn webchat_allows(&self, agent: &LoadedAgent) -> bool {
        if matches!(self.sender, Sender::Admin { .. })
            && self.credential_origin != duduclaw_auth::acl::ContextOrigin::MemberKey {
            return true;
        }
        self.webchat_allows_work(agent) || self.main_converse_allowed(agent)
    }

    /// v1.81 P1h (N1): the person this sender is, for the Personal check — a
    /// mapped account (Admin or not), `""` for an unmapped sender (no person:
    /// never an owner), `None` only for the synthetic "everyone" sender of
    /// [`crate::trigger_route::turn::calls_anyone`] (no real account; used to
    /// ask "is the bot addressed", never to route).
    fn person(&self) -> Option<&str> {
        match &self.sender {
            Sender::Admin { user_id: Some(id) } | Sender::Account { user_id: id, .. } => Some(id.as_str()),
            Sender::Admin { user_id: None } => None,
            Sender::Unmapped => Some(""),
        }
    }

    /// P1h (N1): `agent` is a Personal employee this sender does not own (or
    /// its ownership is unreadable) under `restriction`. Calling or assigning
    /// an employee makes it run work for the sender, so this is the
    /// delegation denial: owner only, an Admin's audited break-glass read
    /// never counts.
    pub(crate) fn personal_denied_under(
        &self,
        agent: &str,
        restriction: Option<&dyn PersonalRestriction>,
    ) -> bool {
        match (self.person(), restriction) {
            (Some(person), Some(restriction)) => restriction.denies_delegation(person, agent),
            _ => false,
        }
    }

    /// Why this sender may call `agent` in a conversation whose default
    /// employee is `fallback`, or `None` when they may not. A binding or a
    /// team grant is reported before the "open to everyone" sources.
    ///
    /// P1h (N1): in protected mode a Personal employee answers only its
    /// owner — not an Admin, not a binding, not the conversation default.
    /// The one exception is an owner-configured `[channels] public_trigger`
    /// on the employee itself (written only through `agents.update`, a P1e
    /// Config write: owner, or an audited Admin step-up), which opens
    /// calling — never assigning — to everyone.
    pub fn grant(&self, agent: &LoadedAgent, fallback: Option<&str>) -> Option<GrantSource> {
        self.grant_under(agent, fallback, duduclaw_auth::acl::personal_restriction())
    }

    /// [`Self::grant`] under an explicit Personal restriction (tests; the
    /// production path uses the restriction installed at gateway boot).
    pub(crate) fn grant_under(
        &self,
        agent: &LoadedAgent,
        fallback: Option<&str>,
        restriction: Option<&dyn PersonalRestriction>,
    ) -> Option<GrantSource> {
        let grant = self.grant_unrestricted(agent, fallback)?;
        if self.personal_denied_under(&agent.config.agent.name, restriction) {
            return is_public_trigger(agent).then_some(GrantSource::Public);
        }
        Some(grant)
    }

    fn grant_unrestricted(&self, agent: &LoadedAgent, fallback: Option<&str>) -> Option<GrantSource> {
        if !self.webchat_allows(agent) {
            return None;
        }
        if crate::machine_employee::requires_admin(agent)
            && !matches!(self.sender, Sender::Admin { .. })
        {
            return None;
        }
        let id = agent.config.agent.name.as_str();
        if self.main_converse_allowed(agent) {
            return Some(GrantSource::Default);
        }
        let open_here = || {
            if fallback == Some(id) {
                Some(GrantSource::Default)
            } else if is_public_trigger(agent) {
                Some(GrantSource::Public)
            } else {
                None
            }
        };
        match &self.sender {
            Sender::Admin { .. } => Some(GrantSource::Admin),
            Sender::Account { access, .. } => access
                .level(id)
                .map(|(_, source)| source)
                .or_else(open_here),
            Sender::Unmapped => open_here(),
        }
    }

    /// May this sender call `agent` in a conversation whose default employee
    /// is `fallback`?
    pub fn may_call(&self, agent: &LoadedAgent, fallback: Option<&str>) -> bool {
        self.grant(agent, fallback).is_some()
    }

    /// [`Self::may_call`] under an explicit Personal restriction (tests).
    pub(crate) fn may_call_under(
        &self,
        agent: &LoadedAgent,
        fallback: Option<&str>,
        restriction: Option<&dyn PersonalRestriction>,
    ) -> bool {
        self.grant_under(agent, fallback, restriction).is_some()
    }

    /// Stable, non-identifying label for logs and the audit trail. An
    /// unmapped sender is an HMAC of the channel id under a per-home key, so
    /// the platform id cannot be recovered from the log by guessing.
    pub fn audit_label(&self, home: &Path, channel: &str, channel_sender: &str) -> String {
        match &self.sender {
            Sender::Admin { user_id: Some(id) } => format!("user:{id}"),
            Sender::Admin { user_id: None } => "admin".to_string(),
            Sender::Account { user_id, .. } => format!("user:{user_id}"),
            Sender::Unmapped => format!(
                "unmapped:{channel}:{}",
                keyed_digest(home, channel, channel_sender)
            ),
        }
    }
}

fn is_main_target(scope: &WebChatScope, agent: &LoadedAgent) -> bool {
    agent.config.agent.role == duduclaw_core::types::AgentRole::Main
        || agent.config.agent.name == scope.default_agent
        || agent.dir.file_name().and_then(|name| name.to_str()) == Some(scope.default_agent.as_str())
}

/// No bindings, no team, never Admin.
fn empty_access(user_id: &str, generation: u64) -> EffectiveAccess {
    EffectiveAccess {
        user_id: user_id.to_string(),
        role: UserRole::Employee,
        direct: BTreeMap::new(),
        team: BTreeMap::new(),
        generation,
    }
}

/// `[channels] public_trigger = true` on this employee.
pub fn is_public_trigger(agent: &LoadedAgent) -> bool {
    agent
        .config
        .channels
        .as_ref()
        .is_some_and(|c| c.public_trigger)
}

/// A dashboard account. Unknown, inactive or unreadable accounts get no
/// bindings and are never Admin.
pub fn for_dashboard_user(home: &Path, db: &UserDb, user_id: &str) -> SenderAccess {
    match load_account(home, db, user_id) {
        Ok(Some(access)) => SenderAccess::from_effective(access),
        Ok(None) | Err(_) => SenderAccess::no_bindings(user_id),
    }
}

/// How long one channel sender's identity lookup may be reused. Every
/// authorization write bumps `auth_meta.acl_generation`, and an entry is
/// only reused at the generation it was read at, so a revoked binding or a
/// changed manager takes effect on the next message; this TTL is a backstop.
const LOOKUP_TTL: Duration = Duration::from_secs(5);
const LOOKUP_MAX: usize = 4_096;

type LookupCache = HashMap<(PathBuf, String, String), (SenderAccess, Instant, u64, crate::team_edition::EditionSnapshot)>;

fn lookup_cache() -> std::sync::MutexGuard<'static, LookupCache> {
    static CACHE: OnceLock<Mutex<LookupCache>> = OnceLock::new();
    CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// `auth_meta.acl_generation` through a read-only connection (kept per
/// home and reopened after any error), or `None` when the identity store is
/// absent or unreadable (the cache is then bypassed, never trusted).
pub(crate) fn read_generation(home: &Path) -> Option<u64> {
    type Conns = HashMap<PathBuf, crate::approval::PrivateConnection>;
    static CONNS: OnceLock<Mutex<Conns>> = OnceLock::new();
    let mut conns = CONNS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let query = |conn: &rusqlite::Connection| {
        conn.query_row(
            "SELECT value FROM auth_meta WHERE key = 'acl_generation'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .ok()
        .and_then(|v| u64::try_from(v).ok())
    };
    if let Some(conn) = conns.get(home) {
        if let Some(g) = query(conn) {
            return Some(g);
        }
        conns.remove(home);
    }
    let conn = crate::review_evidence::audience::readonly_db(&home.join("users.db")).ok()?;
    let g = query(&conn)?;
    if conns.len() >= 64 {
        conns.clear();
    }
    conns.insert(home.to_path_buf(), conn);
    Some(g)
}

/// A messaging-app sender: mapped through a **verified** `channel_identities`
/// row to an active dashboard account, else unmapped. An absent or unreadable
/// identity store, an unverified row or an inactive account all mean
/// unmapped (the least an app sender can have). Reused while the ACL
/// generation is unchanged, for a few seconds at most.
pub fn for_channel_sender(home: &Path, channel: &str, channel_user_id: &str) -> SenderAccess {
    if channel_user_id.is_empty() {
        return SenderAccess::unmapped();
    }
    let key = (
        home.to_path_buf(),
        channel.to_string(),
        channel_user_id.to_string(),
    );
    let now = Instant::now();
    // A Google Chat sender may be recognised through the person's linked
    // Google account (`googlechat_identity`), which lives outside users.db and
    // does not bump the ACL generation: never cache it, so disconnecting
    // Google stops recognition on the very next turn.
    let generation = if channel == crate::googlechat_identity::CHANNEL {
        None
    } else {
        read_generation(home)
    };
    let Ok(edition) = crate::team_edition::snapshot(home) else { return SenderAccess::unmapped(); };
    if let Some(g) = generation {
        if let Some((access, at, cached_gen, cached_edition)) = lookup_cache().get(&key) {
            if *cached_gen == g && cached_edition.is_current() && now.saturating_duration_since(*at) < LOOKUP_TTL {
                return access.clone();
            }
        }
    }
    let access = lookup_channel_sender(home, channel, channel_user_id);
    if !edition.is_current() { return SenderAccess::unmapped(); }
    // Cache only under a generation read before the lookup: a write in
    // between bumps it, so the entry is unreachable rather than stale.
    if let Some(g) = generation {
        let mut cache = lookup_cache();
        if cache.len() >= LOOKUP_MAX {
            cache.retain(|_, (_, at, cg, ce)| *cg == g && ce.is_current() && now.saturating_duration_since(*at) < LOOKUP_TTL);
            if cache.len() >= LOOKUP_MAX {
                cache.clear();
            }
        }
        cache.insert(key, (access.clone(), now, g, edition));
    }
    access
}

/// Read-only: never creates `users.db`, runs no schema initialisation and
/// takes no write reservation; absent or unreadable ⇒ unmapped. Blocking:
/// async callers run it on the blocking pool.
pub(crate) fn lookup_channel_sender(home: &Path, channel: &str, channel_user_id: &str) -> SenderAccess {
    let Ok(Some(db)) = crate::decision_notify::open_user_db_read_only(home) else {
        return SenderAccess::unmapped();
    };
    let Ok(Some(user_id)) =
        crate::googlechat_identity::verified_user_id(home, &db, channel, channel_user_id)
    else {
        return SenderAccess::unmapped();
    };
    match load_account(home, &db, &user_id) {
        Ok(Some(access)) => SenderAccess::from_effective(access),
        Ok(None) => SenderAccess::unmapped(),
        Err(e) => {
            tracing::warn!(channel, error = %e, "sender access read failed — treating the sender as unmapped");
            SenderAccess::unmapped()
        }
    }
}

/// The **active** dashboard account a messaging-app sender is bound to
/// through a **verified** `channel_identities` row; `None` for an unbound
/// sender, an unverified row, an inactive account or any lookup failure
/// (the least a sender can have). Used by the knowledge base to decide whose
/// collections a channel turn may read, and by the Google requester gate.
/// A Google Chat sender may also be recognised through the person's own
/// linked Google account; see [`crate::googlechat_identity`] (both lookups
/// here go through `googlechat_identity::verified_user_id`).
pub fn verified_user_for_channel_sender(
    home: &Path,
    channel: &str,
    channel_user_id: &str,
) -> Option<String> {
    if channel_user_id.is_empty() {
        return None;
    }
    let db = crate::decision_notify::open_user_db_read_only(home).ok().flatten()?;
    let user_id = crate::googlechat_identity::verified_user_id(home, &db, channel, channel_user_id)
        .ok()
        .flatten()?;
    load_account(home, &db, &user_id).ok().flatten().map(|_| user_id)
}

/// What an **active** account may call, read live (role, direct bindings,
/// team grants, generation); `None` when missing or inactive. The single
/// computation point for channel senders, dashboard users and WebChat.
/// Team grants are dropped unless `home` runs the Enterprise edition
/// (`team_edition.rs`).
pub(crate) fn load_account(
    home: &Path,
    db: &UserDb,
    user_id: &str,
) -> Result<Option<Arc<EffectiveAccess>>, String> {
    load_account_with_edition(home, db, user_id).map(|(access, _)| access)
}

/// The edition lease and team filtering must come from the same observation.
/// Reading a fresh epoch after gating could bless an old Enterprise grant.
pub(crate) fn load_account_with_edition(
    home: &Path,
    db: &UserDb,
    user_id: &str,
) -> Result<(Option<Arc<EffectiveAccess>>, crate::team_edition::EditionSnapshot), String> {
    let access = db.effective_access(user_id)?;
    let edition = crate::team_edition::snapshot(home)?;
    let access = access.map(|a| Arc::new(edition.gate_access(a)));
    Ok((access, edition))
}

/// An inactive account's access at `generation`: nothing but what everyone
/// may call.
pub(crate) fn inactive_access(user_id: &str, generation: u64) -> Arc<EffectiveAccess> {
    Arc::new(empty_access(user_id, generation))
}

/// File holding the per-home key for audit identifiers (32 random bytes,
/// owner-only, created once).
const AUDIT_KEY_FILE: &str = "trigger_audit.key";

fn audit_key(home: &Path) -> Option<Vec<u8>> {
    static KEYS: OnceLock<Mutex<HashMap<PathBuf, Vec<u8>>>> = OnceLock::new();
    let keys = KEYS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut keys = keys.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = keys.get(home) {
        return Some(k.clone());
    }
    let path = home.join(AUDIT_KEY_FILE);
    let key = match std::fs::read(&path) {
        Ok(k) if k.len() == 32 => k,
        Ok(_) => return None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => create_audit_key(&path)?,
        Err(_) => return None,
    };
    keys.insert(home.to_path_buf(), key.clone());
    Some(key)
}

fn create_audit_key(path: &Path) -> Option<Vec<u8>> {
    use rand::RngCore;
    use rand::rngs::OsRng;
    use std::io::Write;
    let mut key = vec![0u8; 32];
    OsRng.fill_bytes(&mut key);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(mut f) => f.write_all(&key).ok().map(|_| key),
        // Another task created it first: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::read(path).ok().filter(|k| k.len() == 32)
        }
        Err(_) => None,
    }
}

/// HMAC-SHA256(key, channel ‖ 0 ‖ id), 16 hex characters. Without a usable
/// key the identifier is withheld (`"unavailable"`), never logged raw.
pub(crate) fn keyed_digest(home: &Path, channel: &str, id: &str) -> String {
    let digest = keyed_digest_full(home, channel, id);
    duduclaw_core::truncate_bytes(&digest, 16).to_string()
}

/// Full HMAC for security audit identifiers; shares the existing per-home key.
pub(crate) fn keyed_digest_full(home: &Path, channel: &str, id: &str) -> String {
    use hmac::{Hmac, Mac};
    let Some(key) = audit_key(home) else {
        return "unavailable".to_string();
    };
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(&key) else {
        return "unavailable".to_string();
    };
    mac.update(channel.as_bytes());
    mac.update(&[0]);
    mac.update(id.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Domain-separated key for private history routing names. It is never a
/// credential or an authorization decision, and never leaves the gateway.
pub(crate) fn private_view_key(home: &Path, viewer: &str) -> Result<[u8; 32], String> {
    use hmac::{Hmac, Mac};
    let key = audit_key(home).ok_or("history unavailable")?;
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&key).map_err(|_| "history unavailable")?;
    mac.update(b"private_history_view_v1\0");
    mac.update(viewer.as_bytes());
    Ok(mac.finalize().into_bytes().into())
}


#[cfg(test)]
mod edition_cache_tests {
    use super::*;

    #[tokio::test]
    async fn inbound_telegram_member_route_honors_team_edition_snapshot_and_cache() {
        let home = tempfile::tempdir().unwrap();
        // Member routing also applies the WebChat scope: an unreadable
        // gateway config refuses even an otherwise valid primary binding.
        std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent = \"\"\n").unwrap();
        let agents = home.path().join("agents");
        crate::trigger_route::tests::write_agent(&agents, "avatar", "Avatar", "@avatar", "specialist", "");
        let mut registry = duduclaw_agent::AgentRegistry::new(agents);
        registry.scan().await.unwrap();
        let sessions = Arc::new(crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let ctx = Arc::new(crate::channel_reply::ReplyContext::new(
            Arc::new(tokio::sync::RwLock::new(registry)), home.path().to_path_buf(), sessions,
            Arc::new(tokio::sync::RwLock::new(HashMap::new())), tx,
        ));
        let db = UserDb::new(&home.path().join("users.db")).unwrap();
        let manager = db.create_user("manager@telegram.test", "Manager", "Manager-Test-12345", UserRole::Manager).unwrap();
        let report = db.create_user("report@telegram.test", "Report", "Report-Test-12345", UserRole::Employee).unwrap();
        db.set_manager(&report.id, Some(&manager.id)).unwrap();
        db.bind_agent(&report.id, "finance", duduclaw_auth::AccessLevel::Owner).unwrap();
        db.bind_agent(&manager.id, "avatar", duduclaw_auth::AccessLevel::Owner).unwrap();
        db.set_primary_agent(&manager.id, Some("avatar")).unwrap();
        db.bind_channel_identity(&manager.id, "telegram", "42", false).unwrap();
        assert!(crate::shared_app_route::member_route_under(&ctx, "telegram", "42", None).await.is_none(),
            "an unverified Telegram binding must not resolve a member route");
        db.bind_channel_identity(&manager.id, "telegram", "42", true).unwrap();
        assert_eq!(db.find_verified_user_id_by_channel("telegram", "42").unwrap().as_deref(), Some(manager.id.as_str()));
        // No recorded edition refuses team access, not a directly bound
        // primary. This also warms the cache with the unresolved edition.
        assert!(!crate::team_edition::team_grants_enabled(home.path()));
        let (unresolved, primary) = crate::shared_app_route::member_route_under(&ctx, "telegram", "42", None)
            .await.expect("a verified direct primary needs a readable gateway config");
        assert_eq!(primary, "avatar");
        let Sender::Account { access, .. } = unresolved.sender else { panic!("expected manager"); };
        assert!(access.team.is_empty());
        assert!(!access.may_call("finance"), "an absent edition must refuse team access");
        let key = (home.path().to_path_buf(), "telegram".to_owned(), "42".to_owned());
        let unresolved_edition = lookup_cache().get(&key).expect("unresolved edition cache must be warm").3.clone();
        let generation = db.acl_generation().unwrap();
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        assert!(!unresolved_edition.is_current());
        assert_eq!(db.acl_generation().unwrap(), generation);
        assert!(crate::team_edition::snapshot(home.path()).unwrap().is_current());
        let (before, primary) = crate::shared_app_route::member_route_under(&ctx, "telegram", "42", None)
            .await.expect("current Enterprise edition and verified binding must resolve the primary");
        assert_eq!(primary, "avatar");
        let Sender::Account { access, .. } = before.sender else { panic!("expected manager"); };
        assert!(access.may_call("finance"));
        let (cached_sender, cached_at, cached_generation, cached_edition) = lookup_cache().get(&key)
            .expect("the production inbound route must populate the channel lookup cache").clone();
        assert_eq!(cached_generation, generation);
        assert!(cached_edition.is_current());
        let (warm, primary) = crate::shared_app_route::member_route_under(&ctx, "telegram", "42", None)
            .await.expect("a warm current cache must preserve the member route");
        assert_eq!(primary, "avatar");
        assert_eq!(warm, cached_sender);
        assert_eq!(lookup_cache().get(&key).unwrap().1, cached_at,
            "a cache hit must reuse the entry rather than refresh its insertion time");
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Personal);
        assert!(!cached_edition.is_current());
        assert!(cached_edition.with_current(|| panic!("stale snapshot must refuse delivery")).is_err());
        assert_eq!(db.acl_generation().unwrap(), generation);
        let (after, primary) = crate::shared_app_route::member_route_under(&ctx, "telegram", "42", None).await.unwrap();
        assert_eq!(primary, "avatar", "the direct primary binding survives the downgrade");
        let Sender::Account { access, .. } = after.sender else { panic!("expected manager"); };
        assert!(access.team.is_empty());
        assert!(!access.may_call("finance"), "a stale Enterprise snapshot cannot restore team access");
        let (cached, _, cached_generation, edition) = lookup_cache().get(&key).unwrap().clone();
        assert_eq!(cached_generation, generation);
        assert!(edition.is_current());
        let Sender::Account { access, .. } = cached.sender else { panic!("expected cached manager"); };
        assert!(access.team.is_empty());
        assert!(!access.may_call("finance"), "the replacement cache must not retain Enterprise grants");
    }

    #[tokio::test]
    async fn edition_downgrade_invalidates_channel_acl_cache_without_generation_change() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let home = tempfile::tempdir().unwrap();
            let db = UserDb::new(&home.path().join("users.db")).unwrap();
            let manager = db.create_user("manager@edition.test", "Manager", "Manager-Test-12345", UserRole::Manager).unwrap();
            let report = db.create_user("report@edition.test", "Report", "Report-Test-12345", UserRole::Employee).unwrap();
            db.set_manager(&report.id, Some(&manager.id)).unwrap();
            db.bind_agent(&report.id, "finance", duduclaw_auth::AccessLevel::Owner).unwrap();
            db.bind_channel_identity(&manager.id, "line", "edition-manager", true).unwrap();
            crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
            let before = for_channel_sender(home.path(), "line", "edition-manager");
            let Sender::Account { access, .. } = before.sender else { panic!("expected manager"); };
            assert!(access.direct.is_empty());
            assert!(access.may_call("finance"));
            let key = (home.path().to_path_buf(), "line".to_owned(), "edition-manager".to_owned());
            assert!(lookup_cache().contains_key(&key), "warm cache required");
            let generation = db.acl_generation().unwrap();
            crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Personal);
            assert_eq!(db.acl_generation().unwrap(), generation);
            let after = for_channel_sender(home.path(), "line", "edition-manager");
            let Sender::Account { access, .. } = after.sender else { panic!("expected manager"); };
            assert!(access.team.is_empty());
            assert!(!access.may_call("finance"));
        }).await.expect("channel edition cache test timed out");
    }
}
