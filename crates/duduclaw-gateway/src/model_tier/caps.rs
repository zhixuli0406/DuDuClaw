//! Read Owner identities and ceilings from one read-only SQLite snapshot.
use std::path::Path;

use duduclaw_auth::model_tier_caps::{member_model_caps, MemberModelCaps};
use duduclaw_auth::{AccessLevel, UserRole, UserStatus};

use super::gate::TierRefusal;

pub(super) struct OwnerCaps {
    pub members: Vec<MemberModelCaps>,
}

/// Only an absent database means there are no Owner bindings. Metadata errors
/// and dangling symlinks must not turn unreadable authority into an exemption.
pub(super) fn database_missing(home: &Path) -> Result<bool, TierRefusal> {
    match std::fs::symlink_metadata(home.join("users.db")) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(_) => Err(TierRefusal::CapsUnreadable),
    }
}

pub(super) fn read(home: &Path, agent_id: &str) -> Result<OwnerCaps, TierRefusal> {
    // None is the only background-job exemption; an invalid identity is not
    // evidence that the employee has no Owner. Never normalize routing IDs.
    if !duduclaw_core::is_valid_agent_id(agent_id) {
        return Err(TierRefusal::CapsUnreadable);
    }
    if database_missing(home)? { return Ok(OwnerCaps { members: Vec::new() }); }
    let conn = crate::review_evidence::audience::readonly_db(&home.join("users.db"))
        .map_err(|_| TierRefusal::CapsUnreadable)?;
    let tx = conn.unchecked_transaction().map_err(|_| TierRefusal::CapsUnreadable)?;
    read_in(&tx, agent_id)
}

pub(super) fn read_in(tx: &rusqlite::Connection, agent_id: &str) -> Result<OwnerCaps, TierRefusal> {
    duduclaw_auth::model_tier_caps::require_caps_table(tx)
        .map_err(|_| TierRefusal::CapsUnreadable)?;
    let mut stmt = tx.prepare(
        "SELECT b.user_id, b.access_level, u.role, u.status
         FROM user_agent_bindings b LEFT JOIN users u ON u.id=b.user_id
         WHERE b.agent_name=?1 ORDER BY b.user_id")
        .map_err(|_| TierRefusal::CapsUnreadable)?;
    let rows = stmt.query_map([agent_id], |row| Ok((row.get::<_, String>(0)?,
        row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?)))
        .map_err(|_| TierRefusal::CapsUnreadable)?;
    let mut members = Vec::new();
    for row in rows {
        let (id, access, role, status) = row.map_err(|_| TierRefusal::CapsUnreadable)?;
        let access: AccessLevel = access.parse().map_err(|_| TierRefusal::CapsUnreadable)?;
        if access != AccessLevel::Owner { continue; }
        // LEFT JOIN preserves orphan bindings so a missing identity denies.
        let role: UserRole = role.ok_or(TierRefusal::CapsUnreadable)?.parse()
            .map_err(|_| TierRefusal::CapsUnreadable)?;
        let status: UserStatus = status.ok_or(TierRefusal::CapsUnreadable)?.parse()
            .map_err(|_| TierRefusal::CapsUnreadable)?;
        if status != UserStatus::Active || role == UserRole::Admin { continue; }
        members.push(member_model_caps(tx, &id).map_err(|_| TierRefusal::CapsUnreadable)?);
    }
    Ok(OwnerCaps { members })
}

/// Absence is an explicit authority state, rechecked at publication/handoff.
/// An existing but unreadable database never falls back to that state.
pub(super) fn epoch(home: &Path) -> Result<Option<duduclaw_auth::model_tier_epoch::AuthorityEpoch>, TierRefusal> {
    if database_missing(home)? { return Ok(None); }
    let conn = crate::review_evidence::audience::readonly_db(&home.join("users.db"))
        .map_err(|_| TierRefusal::CapsUnreadable)?;
    duduclaw_auth::model_tier_epoch::read(&conn).map(Some).map_err(|_| TierRefusal::AuthorityRecoveryRequired)
}
