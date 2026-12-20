//! Predict the session that will receive the next channel reply.

use std::path::{Path, PathBuf};
use duduclaw_agent::registry::AgentRegistry;
use rusqlite::{Connection, OptionalExtension};
use super::OutboundSkip;

/// Historical forwarding candidates, most specific first. The dispatcher
/// only appends to existing rows; outbound notices apply stricter uniqueness
/// and current transport-key rules in `outbound_candidates`.
pub(crate) fn candidate_session_ids(
    channel_type: &str,
    channel_id: &str,
    thread_id: Option<&str>,
) -> Vec<String> {
    match channel_type {
        "discord" => {
            // Could be either `discord:<id>` or `discord:thread:<id>` —
            // try thread form first since the information was lost on insert.
            vec![
                format!("discord:thread:{channel_id}"),
                format!("discord:{channel_id}"),
            ]
        }
        "telegram" => {
            if let Some(tid) = thread_id {
                vec![format!("telegram:{channel_id}:{tid}")]
            } else {
                vec![format!("telegram:{channel_id}")]
            }
        }
        "slack" => {
            if let Some(ts) = thread_id {
                vec![format!("slack:{channel_id}:{ts}")]
            } else {
                vec![format!("slack:{channel_id}")]
            }
        }
        // Generic `<channel>:<id>[:<thread_id>]`
        _ => {
            if let Some(tid) = thread_id {
                vec![
                    format!("{channel_type}:{channel_id}:{tid}"),
                    format!("{channel_type}:{channel_id}"),
                ]
            } else {
                vec![format!("{channel_type}:{channel_id}")]
            }
        }
    }
}

/// `candidates` with each agent's bucket (`<sid>#agent:<id>`) tried first.
pub(crate) fn with_agent_buckets<'a>(
    candidates: Vec<String>,
    agents: impl Iterator<Item = &'a str> + Clone,
) -> Vec<String> {
    let mut out = Vec::new();
    for sid in candidates {
        for agent in agents.clone().filter(|a| duduclaw_core::is_valid_agent_id(a)) {
            out.push(crate::trigger_route::called_session(&sid, agent));
        }
        out.push(sid);
    }
    out
}

/// Host-resolved target; callers cannot supply their own session/owner/generation.
#[derive(Debug, Clone)]
pub(crate) struct Landing {
    pub(super) home: PathBuf,
    pub(super) channel: String,
    pub(super) chat_id: String,
    pub(super) conversation: String,
    pub(super) session: String,
    pub(super) owner: String,
    pub(super) generation: Option<String>,
    pub(super) sending_agent: String,
    pub(super) alternatives: Vec<String>,
    member_route: Option<MemberRoute>,
}

/// None at Landing level means an employee bot or non-member transport.
/// An empty shared route is still captured, so a new binding invalidates it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MemberRoute {
    principal: Option<String>,
    account: Option<String>,
    avatar: Option<String>,
    acl_generation: Option<u64>,
    access: Option<crate::trigger_route::SenderAccess>,
}

fn member_generation(home: &Path) -> Result<Option<u64>, OutboundSkip> {
    crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| OutboundSkip::NoLanding)?
        .map(|db| db.acl_generation().map_err(|_| OutboundSkip::NoLanding)).transpose()
}

fn member_route(home: &Path, channel: &str, chat: &str) -> Result<MemberRoute, OutboundSkip> {
    let generation = member_generation(home)?;
    let principal = if channel == "googlechat" { googlechat_member(home, chat)? }
        else { Some(chat.to_owned()) };
    let member = principal.as_deref().map(|principal|
        crate::shared_app_route::member_identity_in(home, channel, principal)
            .map_err(|_| OutboundSkip::NoLanding)).transpose()?.flatten();
    let (access, account, avatar) = match member {
        Some((access, avatar)) => {
            let account = match &access.sender {
                crate::trigger_route::Sender::Admin { user_id: Some(id) }
                | crate::trigger_route::Sender::Account { user_id: id, .. } => id.clone(),
                _ => return Err(OutboundSkip::NoLanding),
            };
            (Some(access), Some(account), Some(avatar))
        },
        None => (None, None, None),
    };
    if member_generation(home)? != generation { return Err(OutboundSkip::NoLanding); }
    Ok(MemberRoute { principal, account, avatar, acl_generation: generation, access })
}

/// Fence both an existing binding store and its absence until session commit.
pub(super) struct MemberRouteGuard {
    _reservation: Option<Connection>,
    _creation_lock: Option<duduclaw_core::agent_seats::SeatAdmission>,
}

/// Acquire BEFORE any sessions.db transaction (the auth layer's lock order).
/// Dropping the connection rolls back its read-only BEGIN IMMEDIATE. When
/// users.db was absent, hold the same creation lock that UserDb::new takes
/// before opening/migrating it, so a new binding cannot race persistence.
pub(super) fn revalidate_member_route(landing: &Landing) -> Result<Option<MemberRouteGuard>, OutboundSkip> {
    let Some(expected) = &landing.member_route else { return Ok(None) };
    let guard = if expected.acl_generation.is_some() {
        let conn = Connection::open_with_flags(landing.home.join("users.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|_| OutboundSkip::NoLanding)?;
        conn.busy_timeout(duduclaw_auth::db::ACL_DELIVERY_WAIT).map_err(|_| OutboundSkip::NoLanding)?;
        conn.execute_batch("BEGIN IMMEDIATE").map_err(|_| OutboundSkip::NoLanding)?;
        MemberRouteGuard { _reservation: Some(conn), _creation_lock: None }
    } else {
        let lock = duduclaw_core::agent_seats::SeatAdmission::acquire_within(
            &landing.home, duduclaw_auth::db::ACL_DELIVERY_WAIT)
            .map_err(|_| OutboundSkip::NoLanding)?;
        MemberRouteGuard { _reservation: None, _creation_lock: Some(lock) }
    };
    if member_route(&landing.home, &landing.channel, &landing.chat_id)? != *expected {
        return Err(OutboundSkip::NoLanding);
    }
    Ok(Some(guard))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionState {
    pub(super) owner: String,
    pub(super) generation: String,
    pub(super) cleared: bool,
}

pub(super) fn state(conn: &Connection, sid: &str) -> Result<Option<SessionState>, OutboundSkip> {
    conn.query_row(&format!("SELECT agent_id, created_at, {} FROM sessions WHERE id=?1",
        crate::session::STUCK_USER_CLEAR), [sid], |r| Ok(SessionState {
            owner: r.get(0)?, generation: r.get(1)?, cleared: r.get(2)?,
        })).optional().map_err(|_| OutboundSkip::Db)
}

fn read_states(home: &Path, ids: &[String]) -> Result<Vec<Option<SessionState>>, OutboundSkip> {
    match std::fs::metadata(home.join("sessions.db")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![None; ids.len()]),
        Err(_) => return Err(OutboundSkip::Db),
        Ok(_) => {}
    }
    let conn = Connection::open_with_flags(home.join("sessions.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| OutboundSkip::Db)?;
    ids.iter().map(|id| state(&conn, id)).collect()
}

/// Google Chat delivery names a space, whereas member routing names a user.
/// Authenticated DM observations bridge them. Account ids are service-account
/// emails; without a configured app id, require one principal across all apps.
fn googlechat_member(home: &Path, space: &str) -> Result<Option<String>, OutboundSkip> {
    if crate::decision_notify::open_user_db_read_only(home).map_err(|_| OutboundSkip::NoLanding)?.is_none() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(home.join("users.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| OutboundSkip::NoLanding)?;
    // Check all observations before filtering inactive/unverified bindings:
    // a conflicting principal must never silently become a base-session write.
    let mut stmt = conn.prepare("SELECT d.principal_id,
            MAX(i.user_id IS NOT NULL AND u.id IS NOT NULL)
        FROM verified_googlechat_dms d
        LEFT JOIN channel_identities i ON i.user_id=d.user_id AND i.channel='googlechat'
            AND i.channel_user_id=d.principal_id AND i.verified=1
        LEFT JOIN users u ON u.id=d.user_id AND u.status='active'
        WHERE d.space_id=?1 GROUP BY d.principal_id LIMIT 2")
        .map_err(|_| OutboundSkip::NoLanding)?;
    let principals = stmt.query_map([space], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
        .map_err(|_| OutboundSkip::NoLanding)?
        .collect::<Result<Vec<_>, _>>().map_err(|_| OutboundSkip::NoLanding)?;
    match principals.as_slice() {
        [] => Ok(None),
        [(principal, true)] => Ok(Some(principal.clone())),
        [(_, false)] => Ok(None),
        _ => Err(OutboundSkip::NoLanding),
    }
}

/// Unlike forwarding's historical candidate list, a notice must have exactly
/// one provable destination. Never try a less-specific session after a clear.
fn outbound_candidates(channel: &str, chat: &str, thread: Option<&str>) -> Result<Vec<String>, OutboundSkip> {
    if !matches!(channel, "telegram" | "googlechat" | "line" | "slack" | "discord"
        | "whatsapp" | "feishu" | "teams" | "wecom" | "dingtalk")
        || [Some(chat), thread].into_iter().flatten()
            .any(|s| s.is_empty() || s.chars().any(|c| c.is_control() || c == '#'))
    {
        return Err(OutboundSkip::NoLanding);
    }
    if channel == "googlechat" {
        let sid = match thread {
            Some(thread) => format!("googlechat:{chat}:thread:{thread}"),
            None => format!("googlechat:{chat}"),
        };
        if crate::googlechat_conversation::space_from_session(&sid) != Some(chat) {
            return Err(OutboundSkip::NoLanding);
        }
        return Ok(vec![sid]);
    }
    if channel == "slack" {
        // Incoming Slack turns are keyed by the DM user or shared channel,
        // not by the delivery thread timestamp. A D… conversation id alone
        // cannot prove the user whose session should receive the notice.
        if !chat.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(OutboundSkip::NoLanding);
        }
        return match chat.chars().next() {
            Some('U' | 'W') => Ok(vec![format!("slack:{chat}")]),
            Some('C' | 'G') => Ok(vec![format!("slack:group:{chat}")]),
            _ => Err(OutboundSkip::NoLanding),
        };
    }
    if channel == "discord" {
        if let Some(thread) = thread { return Ok(vec![format!("discord:thread:{thread}")]); }
    }
    Ok(candidate_session_ids(channel, chat, thread))
}

/// Capture before sending without creating or stamping a conversation row.
/// A later clear/purge or a newly created row invalidates this handle.
/// Identity/config/DB read errors never select another person's bucket.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_landing(
    home: &Path, channel: &str, chat_id: &str, thread_id: Option<&str>,
    sender_agent: Option<&str>, sending_agent: &str, registry: Option<&AgentRegistry>,
) -> Result<Landing, OutboundSkip> {
    resolve_inner(home, channel, chat_id, thread_id, sender_agent, sending_agent, registry)
        .await.map_err(OutboundSkip::observed)
}

#[allow(clippy::too_many_arguments)]
async fn resolve_inner(
    home: &Path, channel: &str, chat_id: &str, thread_id: Option<&str>,
    sender_agent: Option<&str>, sending_agent: &str, registry: Option<&AgentRegistry>,
) -> Result<Landing, OutboundSkip> {
    if !super::config::record_outbound_notices(home) { return Err(OutboundSkip::Disabled); }
    // A chat ID and the legacy Landing cannot prove a current Telegram route.
    if channel == "telegram" {
        return Err(OutboundSkip::NoLanding);
    }
    if !duduclaw_core::is_valid_agent_id(sending_agent)
        || sender_agent.is_some_and(|a| !duduclaw_core::is_valid_agent_id(a))
        || crate::takeover::is_target_paused(home, channel, chat_id)
    { return Err(OutboundSkip::NoLanding); }
    let bases = outbound_candidates(channel, chat_id, thread_id)?;
    let home = home.canonicalize().map_err(|_| OutboundSkip::Db)?;
    let lookup_home = home.clone();
    let ch = channel.to_owned();
    let chat = chat_id.to_owned();
    let shared_private = sender_agent.is_none() && match channel {
        "telegram" => bases.iter().all(|sid| duduclaw_core::sensitivity::is_private_session(sid, chat_id)),
        "googlechat" => true, // Requires the unambiguous verified DM lookup below.
        _ => false,
    };
    let member_route = tokio::task::spawn_blocking(move || {
        if !shared_private { return Ok(None); }
        member_route(&lookup_home, &ch, &chat).map(Some)
    }).await.map_err(|_| OutboundSkip::Db)??;
    let mut bucket = sender_agent.map(str::to_owned);
    if bucket.is_none() {
        if let Some(route) = &member_route {
            if let (Some(access), Some(primary)) = (&route.access, &route.avatar) {
                if !duduclaw_core::is_valid_agent_id(primary) { return Err(OutboundSkip::NoLanding); }
                let usable = match registry {
                    Some(reg) => {
                        let access = access.clone().for_webchat_converse(&home).await;
                        crate::shared_app_route::member_candidate_under(reg, &access, primary,
                            duduclaw_auth::acl::personal_restriction())
                    },
                    None => true, // Existing bucket only, enforced below.
                };
                if usable { bucket = Some(primary.clone()); }
            }
        }
    }
    let ids: Vec<String> = bases.iter().map(|base| bucket.as_ref().map_or_else(
        || base.clone(), |agent| crate::trigger_route::called_session(base, agent))).collect();
    let lookup_home = home.clone();
    let lookup_ids = ids.clone();
    let states = tokio::task::spawn_blocking(move || read_states(&lookup_home, &lookup_ids))
        .await.map_err(|_| OutboundSkip::Db)??;
    let existing: Vec<usize> = states.iter().enumerate().filter_map(|(i, s)| s.as_ref().map(|_| i)).collect();
    let index = match existing.as_slice() {
        [i] => *i,
        [] if ids.len() == 1 => 0,
        _ => return Err(OutboundSkip::NoLanding),
    };
    let observed = states[index].clone();
    if observed.as_ref().is_some_and(|s| s.cleared) { return Err(OutboundSkip::Cleared); }
    // Without a registry, a mapped member still must not fall through into
    // the shared base if their bucket does not already exist.
    if sender_agent.is_none() && bucket.is_some() && registry.is_none() && observed.is_none() {
        return Err(OutboundSkip::NoLanding);
    }
    let owner = if let Some(owner) = bucket {
        if observed.as_ref().is_some_and(|s| s.owner != owner) { return Err(OutboundSkip::NoLanding); }
        owner
    } else if let Some(s) = &observed {
        s.owner.clone()
    } else {
        let reg = registry.ok_or(OutboundSkip::NoLanding)?;
        crate::channel_reply::resolve_fallback_agent_in(&home, reg, &bases[index], chat_id).await
            .filter(|a| a.config.agent.status.is_operational())
            .map(|a| a.config.agent.name.clone()).ok_or(OutboundSkip::NoLanding)?
    };
    if !duduclaw_core::is_valid_agent_id(&owner) { return Err(OutboundSkip::NoLanding); }
    let landing = Landing { home, channel: channel.into(), chat_id: chat_id.into(),
        conversation: bases[index].clone(), session: ids[index].clone(), owner,
        generation: None, member_route, sending_agent: sending_agent.into(),
        alternatives: ids.iter().filter(|sid| *sid != &ids[index]).cloned().collect() };
    tokio::task::spawn_blocking(move || finish_landing(landing, observed))
        .await.map_err(|_| OutboundSkip::Db)?
}

fn finish_landing(mut landing: Landing, observed: Option<SessionState>) -> Result<Landing, OutboundSkip> {
    let _binding_guard = revalidate_member_route(&landing)?;
    let db = landing.home.join("sessions.db");
    if !db.exists() {
        // Do not initialise an existing DB: startup migration repairs stuck
        // clears, which this path must refuse rather than revive.
        if observed.is_some() { return Err(OutboundSkip::Cleared); }
        crate::session::SessionManager::new(&db).map_err(|_| OutboundSkip::Db)?;
    }
    let mut conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| OutboundSkip::Db)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|_| OutboundSkip::Db)?;
    if crate::takeover::is_target_paused(&landing.home, &landing.channel, &landing.chat_id) {
        return Err(OutboundSkip::NoLanding);
    }
    if !super::config::record_outbound_notices(&landing.home) { return Err(OutboundSkip::Disabled); }
    if state(&tx, &landing.session)? != observed { return Err(OutboundSkip::Cleared); }
    for alternative in &landing.alternatives {
        if state(&tx, alternative)?.is_some() { return Err(OutboundSkip::NoLanding); }
    }
    crate::isolation_label_stores::check_label_writable_at(&tx, &landing.owner).map_err(|_| OutboundSkip::NoLanding)?;
    // Keep absence distinct from an existing generation. Creation/stamping is
    // atomic with the notice append after delivery, never a pre-send side effect.
    landing.generation = observed.map(|s| s.generation);
    tx.commit().map_err(|_| OutboundSkip::Db)?;
    Ok(landing)
}
