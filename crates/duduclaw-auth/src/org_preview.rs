//! RM-215 P4: simulate reporting-line edits in a transaction that is always
//! rolled back. The digest is recomputed under the real writer's SQLite lock.

use std::collections::{BTreeMap, BTreeSet};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Serialize;

use super::{overseen_reports_on, team_grants_on, OrgError, MAX_ORG_DEPTH};
use crate::{UserDb, UserRole, UserStatus, AccessLevel};
use crate::org_write::{validate_manager, write_manager};
use crate::user_row::{load_user, read_acl_generation};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreviewCallAccess {
    pub user_id: String,
    pub agent_name: String,
    pub level: AccessLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct PreviewHistoryAccess {
    pub viewer_user_id: String,
    pub user_id: String,
    pub agent_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewChanges<T> {
    pub gained: Vec<T>,
    pub lost: Vec<T>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewHistoryOversight {
    pub enabled: bool,
    pub gained: Vec<PreviewHistoryAccess>,
    pub lost: Vec<PreviewHistoryAccess>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewDepartment {
    pub before: Option<String>,
    pub after: Option<String>,
    pub approval_routing_note: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ManagerChangePreview {
    pub digest: String,
    pub call_access: PreviewChanges<PreviewCallAccess>,
    pub history_oversight: PreviewHistoryOversight,
    pub department: PreviewDepartment,
}

fn db_error(e: rusqlite::Error) -> OrgError { OrgError::Db(e.to_string()) }

fn clean_department(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The presence bits distinguish "leave unchanged" from an explicit clear.
/// Canonical JSON prevents ambiguous concatenations, including Unicode input.
pub(crate) fn manager_change_digest_on(
    conn: &Connection,
    user_id: &str,
    manager: Option<Option<&str>>,
    department: Option<Option<&str>>,
    history_enabled: bool,
) -> Result<String, OrgError> {
    if manager.is_none() && department.is_none() {
        return Err(OrgError::Db("a manager or department change is required".into()));
    }
    let user = load_user(conn, user_id)?.ok_or(OrgError::UserNotFound)?;
    let generation = read_acl_generation(conn)?;
    let bytes = serde_json::to_vec(&serde_json::json!({
        "user_id": user_id,
        "manager_present": manager.is_some(),
        "manager_user_id": manager.unwrap_or(user.manager_user_id.as_deref()),
        "department_present": department.is_some(),
        "department": department.map(clean_department).unwrap_or(user.department.as_deref()),
        "updated_at": user.updated_at,
        "acl_generation": generation,
        "history_oversight_enabled": history_enabled,
    })).map_err(|e| OrgError::Db(e.to_string()))?;
    Ok(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref().iter()
        .map(|byte| format!("{byte:02x}")).collect())
}

/// Load both chains strictly, including inactive ancestors (they can relay a
/// chain but receive no grants). Missing/corrupt rows never become empty trees.
fn add_ancestors(conn: &Connection, start: Option<&str>, viewers: &mut BTreeSet<String>) -> Result<(), OrgError> {
    let mut cursor = start.map(str::to_owned);
    let mut visited = BTreeSet::new();
    while let Some(id) = cursor {
        if !visited.insert(id.clone()) { return Err(OrgError::Cycle); }
        if visited.len() > usize::from(MAX_ORG_DEPTH) { return Err(OrgError::TooDeep); }
        let user = load_user(conn, &id)?.ok_or(OrgError::ManagerNotFound)?;
        if !user.role.at_least(UserRole::Manager) { return Err(OrgError::ManagerRoleTooLow); }
        if user.status == UserStatus::Active { viewers.insert(id); }
        cursor = user.manager_user_id;
    }
    Ok(())
}

type Calls = BTreeMap<(String, String), AccessLevel>;
type Histories = BTreeSet<PreviewHistoryAccess>;

fn snapshot(conn: &Connection, viewers: &BTreeSet<String>, history: bool) -> Result<(Calls, Histories), OrgError> {
    let mut calls = BTreeMap::new();
    let mut histories = BTreeSet::new();
    for viewer in viewers {
        // Runtime grant readers narrow corrupt rows. A preview must instead
        // refuse an incomplete explanation of the proposed authority change.
        let sql = format!("{} SELECT u.role, u.status, b.access_level FROM team t
            JOIN users u ON u.id=t.id LEFT JOIN user_agent_bindings b ON b.user_id=t.id",
            super::TEAM_CTE);
        let mut stmt = conn.prepare(&sql).map_err(db_error)?;
        let rows = stmt.query_map(params![viewer, MAX_ORG_DEPTH], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?
        ))).map_err(db_error)?;
        for row in rows {
            let (role, status, level) = row.map_err(db_error)?;
            role.parse::<UserRole>().map_err(OrgError::Db)?;
            status.parse::<UserStatus>().map_err(OrgError::Db)?;
            if let Some(level) = level { level.parse::<AccessLevel>().map_err(OrgError::Db)?; }
        }
        for (agent, grant) in team_grants_on(conn, viewer)? {
            if history {
                for report in overseen_reports_on(conn, viewer, &agent)? {
                    histories.insert(PreviewHistoryAccess {
                        viewer_user_id: viewer.clone(), user_id: report.user_id, agent_name: agent.clone(),
                    });
                }
            }
            calls.insert((viewer.clone(), agent), grant.level);
        }
    }
    Ok((calls, histories))
}

fn call_difference(left: &Calls, right: &Calls) -> Vec<PreviewCallAccess> {
    left.iter().filter(|(key, level)| right.get(*key) != Some(*level))
        .map(|((user_id, agent_name), level)| PreviewCallAccess {
            user_id: user_id.clone(), agent_name: agent_name.clone(), level: *level,
        }).collect()
}

impl UserDb {
    /// Admin RPC callers supply the strictly read team-history setting. This
    /// method changes no persistent user, audit, timestamp or generation row.
    pub fn manager_change_preview(
        &self,
        user_id: &str,
        manager: Option<Option<&str>>,
        department: Option<Option<&str>>,
        history_enabled: bool,
    ) -> Result<ManagerChangePreview, OrgError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
        let user = load_user(&tx, user_id)?.ok_or(OrgError::UserNotFound)?;
        let digest = manager_change_digest_on(&tx, user_id, manager, department, history_enabled)?;
        if let Some(Some(manager)) = manager { validate_manager(&tx, Some(user_id), manager)?; }
        let mut viewers = BTreeSet::new();
        add_ancestors(&tx, user.manager_user_id.as_deref(), &mut viewers)?;
        add_ancestors(&tx, manager.unwrap_or(user.manager_user_id.as_deref()), &mut viewers)?;
        let (before_calls, before_history) = snapshot(&tx, &viewers, history_enabled)?;
        if let Some(manager) = manager { write_manager(&tx, user_id, manager)?; }
        if let Some(department) = department {
            tx.execute("UPDATE users SET department=?1 WHERE id=?2",
                params![clean_department(department), user_id]).map_err(db_error)?;
        }
        let (after_calls, after_history) = snapshot(&tx, &viewers, history_enabled)?;
        let after_department = department.map(clean_department).unwrap_or(user.department.as_deref()).map(str::to_owned);
        tx.rollback().map_err(db_error)?;
        Ok(ManagerChangePreview {
            digest,
            call_access: PreviewChanges {
                gained: call_difference(&after_calls, &before_calls),
                lost: call_difference(&before_calls, &after_calls),
            },
            history_oversight: PreviewHistoryOversight {
                enabled: history_enabled,
                gained: after_history.difference(&before_history).cloned().collect(),
                lost: before_history.difference(&after_history).cloned().collect(),
            },
            department: PreviewDepartment {
                before: user.department, after: after_department,
                approval_routing_note: "變更部門會影響安裝申請的簽核路由；不會變更部門主管授權或 AI 委派權限。",
            },
        })
    }
}
