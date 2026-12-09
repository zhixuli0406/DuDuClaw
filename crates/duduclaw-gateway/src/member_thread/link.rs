//! Fresh channel authority; persisted link rows are never authorization.
use std::path::Path;
use duduclaw_auth::{UserContext, UserDb};
use rusqlite::{Connection, OptionalExtension, params};
use crate::history_privacy::{Class, own_channel::OwnChannels};
use crate::session_origin::{OriginKind, SessionOrigin};
use super::{MemberThread, ThreadLink, configured};

pub(super) struct Authority {
    pub user: UserContext,
    channels: OwnChannels,
    users: UserDb,
    sender: Option<(String, String)>,
}

impl Authority {
    pub fn load(home: &Path, user_id: &str) -> Result<Self, String> {
        if !configured(home) || user_id.is_empty() || crate::webchat::is_widget_visitor(user_id) {
            return Err("member threads unavailable".into());
        }
        let users = UserDb::open_read_only(&home.join("users.db"))?;
        let user = users.live_user_context(user_id)?.ok_or("member threads unavailable")?;
        if user.requires_password_change() { return Err("member threads unavailable".into()); }
        let channels = OwnChannels::load(home, &user)?;
        Ok(Self { user, channels, users, sender: None })
    }

    pub fn sender(home: &Path, channel: &str, sender: &str) -> Result<Option<Self>, String> {
        let users = UserDb::open_read_only(&home.join("users.db"))?;
        let Some(id) = users.find_verified_user_id_by_channel(channel, sender)? else { return Ok(None); };
        let mut authority = Self::load(home, &id)?;
        authority.sender = Some((channel.into(), sender.into()));
        authority.recheck(home)?;
        Ok(Some(authority))
    }

    pub fn classify(&self, id: &str, origin: Option<&SessionOrigin>) -> Class {
        self.channels.classify(id, origin)
    }

    pub fn recheck(&self, home: &Path) -> Result<(), String> {
        if !configured(home) || self.users.acl_generation()? != self.user.acl_generation {
            return Err("member thread authority changed".into());
        }
        if let Some((channel, sender)) = &self.sender {
            if self.users.find_verified_user_id_by_channel(channel, sender)?.as_deref()
                != Some(self.user.user_id.as_str()) {
                return Err("member thread sender changed".into());
            }
        }
        self.channels.recheck(home, &self.user)
    }
}

pub(super) fn origin(conn: &Connection, id: &str, agent: &str) -> Result<Option<SessionOrigin>, String> {
    let matches: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sessions
        WHERE id=?1 AND agent_id=?2 AND archived_at IS NULL
        AND user_cleared_at IS NULL AND archive_reason IS NOT 'user')", params![id, agent], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !matches { return Ok(None); }
    crate::session_origin::store::read_origin(conn, id).map_err(|e| e.to_string())
}

pub(super) fn anchor_id(user: &str, agent: &str, thread: &str) -> String {
    crate::webchat::compose_session_id(
        &format!("webchat:webchat:{}:thread-{thread}", crate::webchat::webchat_owner_tag(user)),
        Some(agent), None,
    )
}

pub(super) fn anchor_owned(conn: &Connection, thread: &MemberThread) -> Result<bool, String> {
    if thread.anchor_session != anchor_id(&thread.user_id, &thread.agent_id, &thread.id) {
        return Ok(false);
    }
    Ok(origin(conn, &thread.anchor_session, &thread.agent_id)?
        == Some(SessionOrigin::webchat_user(&thread.user_id)))
}

pub(super) fn valid(conn: &Connection, authority: &Authority, thread: &MemberThread,
    link: &ThreadLink) -> Result<bool, String> {
    if link.thread_id != thread.id || authority.user.user_id != thread.user_id { return Ok(false); }
    let origin = origin(conn, &link.session_id, &thread.agent_id)?;
    Ok(matches!(authority.classify(&link.session_id, origin.as_ref()),
        Class::OwnChannel { channel, since } if channel == link.channel && since == link.since))
}

/// Only a successfully stored, visible inbound row in this incarnation may
/// refresh presence. Notifications, assistant replies and read operations cannot.
pub(super) fn inbound_at(conn: &Connection, session: &str, agent: &str, message: i64,
    generation: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT m.timestamp FROM session_messages m JOIN sessions s ON s.id=m.session_id
        WHERE m.id=?1 AND m.session_id=?2 AND s.agent_id=?3 AND s.created_at=?4
        AND s.archived_at IS NULL AND s.user_cleared_at IS NULL
        AND s.archive_reason IS NOT 'user' AND m.role='user' AND m.hidden=0
        AND m.undone_at IS NULL AND m.notice_kind IS NULL",
        params![message, session, agent, generation], |r| r.get(0))
        .optional().map_err(|e| e.to_string())
}

pub(super) fn web_owned(conn: &Connection, session: &str, agent: &str, user: &str) -> Result<bool, String> {
    Ok(crate::webchat::owns_webchat_session(session, &crate::webchat::webchat_owner_tag(user))
        && origin(conn, session, agent)? == Some(SessionOrigin::webchat_user(user)))
}

pub(super) fn is_channel(origin: &Option<SessionOrigin>) -> bool {
    origin.as_ref().is_some_and(|o| o.kind() == OriginKind::Channel)
}
