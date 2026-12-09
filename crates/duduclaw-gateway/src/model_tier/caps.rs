//! Read Owner identities and ceilings from one read-only SQLite snapshot.
use std::path::Path;

use duduclaw_auth::model_tier_caps::{member_model_caps, MemberModelCaps};
use duduclaw_auth::{AccessLevel, UserRole, UserStatus};

use super::gate::TierRefusal;

pub(super) struct OwnerCaps {
    pub generation: Option<u64>,
    pub members: Vec<MemberModelCaps>,
}

pub(super) fn read(home: &Path, agent_id: &str) -> Result<OwnerCaps, TierRefusal> {
    // None is the only background-job exemption; an invalid identity is not
    // evidence that the employee has no Owner. Never normalize routing IDs.
    if agent_id.is_empty() || agent_id.trim() != agent_id || agent_id.chars().any(char::is_control) {
        return Err(TierRefusal::CapsUnreadable);
    }
    let conn = crate::review_evidence::audience::readonly_db(&home.join("users.db"))
        .map_err(|_| TierRefusal::CapsUnreadable)?;
    let tx = conn.unchecked_transaction().map_err(|_| TierRefusal::CapsUnreadable)?;
    // A missing/broken cache generation disables caching, not the live lookup.
    let generation = tx.query_row("SELECT value FROM auth_meta WHERE key='acl_generation'", [],
        |row| row.get::<_, i64>(0)).ok().filter(|value| *value >= 0).map(|value| value as u64);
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
        members.push(member_model_caps(&tx, &id).map_err(|_| TierRefusal::CapsUnreadable)?);
    }
    Ok(OwnerCaps { generation, members })
}
