//! Read-only inputs for the combined organization chart.
//!
//! These connection-level readers do not authorize a viewer. The gateway must
//! re-read the viewer's live identity/department, apply the dedicated chart
//! settings RPC's scope (unreadable settings mean own), and filter people before
//! emitting them. Ownership/responsibility ids may only name visible people.
//! Read errors must deny the response, never become an empty ownership map.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::models::{UserRole, UserStatus};
use crate::org::MAX_ORG_DEPTH;

/// The complete person projection: no email, credentials or binding details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChartPerson {
    pub id: String,
    pub display_name: String,
    pub role: UserRole,
    pub department: Option<String>,
    pub manager_id: Option<String>,
    pub status: UserStatus,
    /// Initially false; the authorized caller marks its own id after filtering.
    pub is_self: bool,
}

/// Out-of-scope ancestors expose only these three fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChartPersonStub {
    pub id: String,
    pub display_name: String,
    pub role: UserRole,
}

/// All non-offboarded people; scope selection belongs to the chart RPC.
/// Unknown roles/statuses and unreadable rows fail the entire read closed.
pub fn chart_people(conn: &Connection) -> Result<Vec<ChartPerson>, String> {
    let mut stmt = conn.prepare("SELECT id, display_name, role, department,
        manager_user_id, COALESCE(status, 'active') FROM users WHERE status <> 'offboarded' OR status IS NULL
        ORDER BY id").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |r| Ok((
        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
        r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?,
    ))).map_err(|e| e.to_string())?;
    rows.map(|row| {
        let (id, display_name, role, department, manager_id, status) = row.map_err(|e| e.to_string())?;
        Ok(ChartPerson { id, display_name, role: role.parse()?, department, manager_id,
            status: status.parse()?, is_self: false })
    }).collect()
}

/// Agent name -> Personal owner id, in every runtime mode. These ids are
/// internal join data; callers must omit owners outside the visible people set.
pub fn personal_owner_map(conn: &Connection) -> Result<BTreeMap<String, String>, String> {
    let mut stmt = conn.prepare("SELECT agent_name, owner_user_id FROM isolation_personal_agents
        ORDER BY agent_name").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())
}

/// Agent name -> member id for current valid Personal avatars. Reuse RM-212
/// authority so suspended members, conflicting pointers, mismatched owners and
/// missing Owner bindings cannot classify an agent as an avatar.
pub fn current_avatar_map(conn: &Connection) -> Result<BTreeMap<String, String>, String> {
    let mut stmt = conn.prepare("SELECT DISTINCT avatar_agent_id FROM users
        WHERE avatar_agent_id IS NOT NULL ORDER BY avatar_agent_id").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    let mut avatars = BTreeMap::new();
    for row in rows {
        let agent = row.map_err(|e| e.to_string())?;
        if let Some(member) = crate::avatar::current_personal_avatar_member_in(conn, &agent)
            .map_err(|e| e.to_string())? {
            avatars.insert(agent, member);
        }
    }
    // Check required authority tables even when there are no avatar pointers.
    conn.prepare("SELECT agent_name, owner_user_id FROM isolation_personal_agents")
        .map_err(|e| e.to_string())?;
    conn.prepare("SELECT user_id, agent_name, access_level FROM user_agent_bindings")
        .map_err(|e| e.to_string())?;
    Ok(avatars)
}

/// Undeleted self-created agent names. A missing RM-216 table is an error.
pub fn self_created_set(conn: &Connection) -> Result<BTreeSet<String>, String> {
    let mut stmt = conn.prepare("SELECT agent_name FROM member_self_created_agents
        WHERE deleted_at IS NULL ORDER BY agent_name").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())
}

/// Follow the ancestors of already-authorized person ids, excluding those ids
/// from the result. Use depth 1 for own scope's direct manager, MAX_ORG_DEPTH
/// for department scope; larger requests are capped at 8. Missing/offboarded
/// ancestors terminate a branch. Cycles terminate without repeating a person.
pub fn people_chain_stubs(
    conn: &Connection,
    ids: &[String],
    depth: u8,
) -> Result<Vec<ChartPersonStub>, String> {
    let visible: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let mut stubs = BTreeMap::new();
    let mut stmt = conn.prepare("SELECT display_name, role, manager_user_id, COALESCE(status, 'active') FROM users
        WHERE id = ?1").map_err(|e| e.to_string())?;
    for id in ids {
        let mut next = Some(id.clone());
        let mut visited = BTreeSet::new();
        for level in 0..=depth.min(MAX_ORG_DEPTH) {
            let Some(current) = next.take() else { break; };
            if !visited.insert(current.clone()) { break; }
            let row = stmt.query_row([&current], |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?,
            ))).optional().map_err(|e| e.to_string())?;
            let Some((display_name, role, manager, status)) = row else { break; };
            let status: UserStatus = status.parse()?;
            if status == UserStatus::Offboarded { break; }
            let role = role.parse()?;
            if level > 0 && !visible.contains(current.as_str()) {
                stubs.insert(current.clone(), ChartPersonStub { id: current, display_name, role });
            }
            next = manager;
        }
    }
    Ok(stubs.into_values().collect())
}

#[cfg(test)]
#[path = "org_chart_tests.rs"]
mod tests;
