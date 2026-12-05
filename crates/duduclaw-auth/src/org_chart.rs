//! Read-only inputs for the combined organization chart.
//!
//! These connection-level readers do not authorize a viewer. The gateway must
//! re-read the viewer's live identity/department, apply the dedicated chart
//! settings RPC's scope (unreadable settings mean own), and filter people before
//! emitting them. Ownership/responsibility ids may only name visible people.
//! Read errors must deny the response, never become an empty ownership map.

use std::collections::{BTreeMap, BTreeSet};

use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::Serialize;

use crate::models::{UserRole, UserStatus};
use crate::org::MAX_ORG_DEPTH;

pub const MAX_CHART_NODES: usize = 2000;
pub const CHART_TOO_LARGE: &str = "org_chart_too_large";
pub const CHART_TIMEOUT: &str = "org_chart_timeout";

pub fn chart_deadline() -> Instant { Instant::now() + Duration::from_millis(500) }

pub fn check_deadline(deadline: Instant) -> Result<(), String> {
    if Instant::now() >= deadline { Err(CHART_TIMEOUT.into()) } else { Ok(()) }
}

/// Keep SQLite VM work within the snapshot's existing deadline, including
/// preparation and sorting before the first row. Install before beginning the
/// transaction, on an exclusively borrowed connection with no existing hook.
/// The caller must also disable busy waits on its dedicated snapshot connection:
/// SQLite does not run progress callbacks while waiting for a database lock.
pub struct ChartSqlDeadline<'a> {
    conn: &'a mut Connection,
}

impl<'a> ChartSqlDeadline<'a> {
    pub fn install(conn: &'a mut Connection, deadline: Instant) -> Result<Self, String> {
        check_deadline(deadline)?;
        // Construct the guard first so even a failed installation clears the hook.
        let guard = Self { conn };
        guard.conn.progress_handler(1000, Some(move || Instant::now() >= deadline))
            .map_err(chart_sqlite_error)?;
        check_deadline(deadline)?;
        Ok(guard)
    }

    pub fn connection(&mut self) -> &mut Connection { self.conn }
}

impl Drop for ChartSqlDeadline<'_> {
    fn drop(&mut self) {
        // rusqlite 0.41 disables the SQLite callback before its fallible
        // client-data cleanup, so even a cleanup error leaves no active hook.
        if let Err(error) = self.conn.progress_handler(0, None::<fn() -> bool>) {
            tracing::warn!(%error, "Failed to clean up organization chart progress handler");
        }
    }
}

/// Interrupts must retain the RPC's stable timeout code, never a partial result.
pub fn chart_sqlite_error(error: rusqlite::Error) -> String {
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
        CHART_TIMEOUT.into()
    } else {
        error.to_string()
    }
}

/// Each SQL reader must also use LIMIT 2001, including before any deduplication.
/// Snapshot callers hold ChartSqlDeadline across all readers and the transaction.
fn bounded_rows<T>(conn: &Connection, sql: &str, deadline: Instant,
    mut read: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    check_deadline(deadline)?;
    let mut stmt = conn.prepare(sql).map_err(chart_sqlite_error)?;
    check_deadline(deadline)?;
    let mut rows = stmt.query([]).map_err(chart_sqlite_error)?;
    let mut values = Vec::new();
    loop {
        check_deadline(deadline)?;
        let row = rows.next().map_err(chart_sqlite_error)?;
        check_deadline(deadline)?;
        let Some(row) = row else { break; };
        if values.len() == MAX_CHART_NODES { return Err(CHART_TOO_LARGE.into()); }
        values.push(read(row).map_err(chart_sqlite_error)?);
    }
    Ok(values)
}

/// Internal database row; never serialized into a member response.
#[derive(Debug, Clone)]
pub struct ChartPersonRow {
    pub id: String,
    pub display_name: String,
    pub role: UserRole,
    pub department: Option<String>,
    pub manager_id: Option<String>,
    pub status: UserStatus,
}

/// Public person projection: no account status or private account details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChartPerson {
    pub id: String,
    pub display_name: String,
    pub role: UserRole,
    pub department: Option<String>,
    pub manager_id: Option<String>,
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

/// Active people only; scope selection belongs to the chart RPC.
/// Non-active statuses are excluded; malformed active rows fail the read closed.
pub fn chart_people(conn: &Connection) -> Result<Vec<ChartPersonRow>, String> {
    chart_people_until(conn, chart_deadline())
}

pub fn chart_people_until(conn: &Connection, deadline: Instant) -> Result<Vec<ChartPersonRow>, String> {
    let rows = bounded_rows(conn, "SELECT id, display_name, role, department,
        manager_user_id, status FROM users WHERE status = 'active' ORDER BY id LIMIT 2001",
        deadline, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
            r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?)))?;
    rows.into_iter().map(|(id, display_name, role, department, manager_id, status)| {
        check_deadline(deadline)?;
        Ok(ChartPersonRow { id, display_name, role: role.parse()?, department,
            manager_id, status: status.parse()? })
    }).collect()
}

/// Agent name -> Personal owner id; never deduplicate before enforcing the cap.
pub fn personal_owner_map(conn: &Connection) -> Result<BTreeMap<String, String>, String> {
    personal_owner_map_until(conn, chart_deadline())
}

pub fn personal_owner_map_until(conn: &Connection, deadline: Instant) -> Result<BTreeMap<String, String>, String> {
    let map = bounded_rows(conn, "SELECT agent_name, owner_user_id FROM isolation_personal_agents
        ORDER BY agent_name LIMIT 2001", deadline,
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.into_iter().collect();
    check_deadline(deadline)?;
    Ok(map)
}

pub fn chart_bindings_until(conn: &Connection, deadline: Instant) -> Result<Vec<(String, String, String)>, String> {
    bounded_rows(conn, "SELECT user_id, agent_name, access_level FROM user_agent_bindings LIMIT 2001",
        deadline, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
}

/// Reuse bounded authority inputs; no per-avatar queries or unbounded DISTINCT.
pub fn current_avatar_map(conn: &Connection) -> Result<BTreeMap<String, String>, String> {
    let deadline = chart_deadline();
    let personal = personal_owner_map_until(conn, deadline)?;
    let bindings = chart_bindings_until(conn, deadline)?;
    current_avatar_map_until(conn, &personal, &bindings, deadline)
}

pub fn current_avatar_map_until(conn: &Connection, personal: &BTreeMap<String, String>,
    bindings: &[(String, String, String)], deadline: Instant,
) -> Result<BTreeMap<String, String>, String> {
    check_deadline(deadline)?;
    if personal.len() > MAX_CHART_NODES || bindings.len() > MAX_CHART_NODES {
        return Err(CHART_TOO_LARGE.into());
    }
    let mut owners = BTreeSet::new();
    for (user, agent, level) in bindings {
        check_deadline(deadline)?;
        if level == "owner" { owners.insert((user.as_str(), agent.as_str())); }
    }
    let pointers = bounded_rows(conn, "SELECT id, avatar_agent_id, status FROM users
        WHERE avatar_agent_id IS NOT NULL LIMIT 2001", deadline,
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))?;
    let mut seen = BTreeSet::new();
    let mut conflicts = BTreeSet::new();
    let mut avatars = BTreeMap::new();
    for (member, agent, status) in pointers {
        check_deadline(deadline)?;
        if !seen.insert(agent.clone()) { conflicts.insert(agent.clone()); }
        if status.as_deref() == Some("active") && personal.get(&agent) == Some(&member)
            && owners.contains(&(member.as_str(), agent.as_str())) {
            avatars.insert(agent, member);
        }
    }
    for agent in conflicts {
        check_deadline(deadline)?;
        avatars.remove(&agent);
    }
    check_deadline(deadline)?;
    Ok(avatars)
}

/// Undeleted self-created names and owners, fetched together in one query.
pub fn self_created_owner_map_until(conn: &Connection, deadline: Instant) -> Result<BTreeMap<String, String>, String> {
    let map = bounded_rows(conn, "SELECT agent_name, owner_user_id FROM member_self_created_agents
        WHERE deleted_at IS NULL ORDER BY agent_name LIMIT 2001", deadline,
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.into_iter().collect();
    check_deadline(deadline)?;
    Ok(map)
}

/// Undeleted self-created agent names. A missing RM-216 table is an error.
pub fn self_created_set(conn: &Connection) -> Result<BTreeSet<String>, String> {
    Ok(self_created_owner_map_until(conn, chart_deadline())?.into_keys().collect())
}

/// Follow the ancestors of already-authorized person ids, excluding those ids
/// from the result. Use depth 1 for own scope's direct manager, MAX_ORG_DEPTH
/// for department scope; larger requests are capped at 8. Missing/non-active
/// ancestors terminate a branch. Cycles terminate without repeating a person.
pub fn people_chain_stubs(
    conn: &Connection,
    ids: &[String],
    depth: u8,
) -> Result<Vec<ChartPersonStub>, String> {
    let deadline = chart_deadline();
    let people = chart_people_until(conn, deadline)?;
    people_chain_stubs_from_rows_until(&people, ids, depth, deadline)
}

/// Walk a single prebuilt active-person map, with no per-person SQL queries.
pub fn people_chain_stubs_from_rows(
    people: &[ChartPersonRow], ids: &[String], depth: u8,
) -> Result<Vec<ChartPersonStub>, String> {
    people_chain_stubs_from_rows_until(people, ids, depth, chart_deadline())
}

pub fn people_chain_stubs_from_rows_until(
    people: &[ChartPersonRow], ids: &[String], depth: u8, deadline: Instant,
) -> Result<Vec<ChartPersonStub>, String> {
    check_deadline(deadline)?;
    if people.len() > MAX_CHART_NODES || ids.len() > MAX_CHART_NODES {
        return Err(CHART_TOO_LARGE.into());
    }
    let parents: BTreeMap<_, _> = people.iter().filter(|p| p.status == UserStatus::Active)
        .map(|p| (p.id.as_str(), p)).collect();
    let visible: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let mut stubs = BTreeMap::new();
    for id in ids {
        check_deadline(deadline)?;
        let mut next = Some(id.as_str());
        let mut visited = BTreeSet::new();
        for level in 0..=depth.min(MAX_ORG_DEPTH) {
            check_deadline(deadline)?;
            let Some(current) = next.take() else { break; };
            if !visited.insert(current) { break; }
            let Some(person) = parents.get(current) else { break; };
            if level > 0 && !visible.contains(current) {
                stubs.insert(current, ChartPersonStub { id: person.id.clone(),
                    display_name: person.display_name.clone(), role: person.role });
            }
            next = person.manager_id.as_deref();
        }
    }
    check_deadline(deadline)?;
    Ok(stubs.into_values().collect())
}

#[cfg(test)]
#[path = "org_chart_tests.rs"]
mod tests;
