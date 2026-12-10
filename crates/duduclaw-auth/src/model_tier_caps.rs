//! Authorization ceilings. Missing/unreadable storage is an error, never no cap.
//! Tier order belongs to the gateway config; callers supply its checked lookup.
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::acl::ContextOrigin;
use crate::user_row::{bump_acl_generation, load_user};
use crate::{UserContext, UserDb, UserRole, UserStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapScope { User, Department }
impl CapScope {
    pub fn as_str(self) -> &'static str {
        match self { Self::User => "user", Self::Department => "department" }
    }
    fn parse(value: &str) -> Result<Self, CapError> {
        match value { "user" => Ok(Self::User), "department" => Ok(Self::Department), _ => Err(CapError::Unreadable) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapError { Unreadable, Invalid, Permission, UnknownLevel }
impl std::fmt::Display for CapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unreadable => "model tier caps unavailable",
            Self::Invalid => "invalid model tier cap subject or level",
            Self::Permission => "model tier cap permission denied",
            Self::UnknownLevel => "model tier cap references an unknown level",
        })
    }
}
impl std::error::Error for CapError {}
fn db_error(_: rusqlite::Error) -> CapError { CapError::Unreadable }

#[derive(Debug, Clone, Serialize)]
pub struct ModelTierCap {
    pub scope: CapScope,
    pub subject: String,
    pub level_id: String,
    pub set_by: String,
    pub set_at: String,
    /// Distinct agents with an active, non-Admin Owner affected by this row.
    pub affected_agent_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberModelCaps {
    pub user_cap: Option<String>,
    pub department_cap: Option<String>,
}
impl MemberModelCaps {
    /// Lower indices are stricter. Validate BOTH references, even when one
    /// already wins, so a dangling cap never silently becomes unrestricted.
    pub fn effective_cap(&self, level_index: impl Fn(&str) -> Option<usize>) -> Result<Option<String>, CapError> {
        let mut best: Option<(usize, &str)> = None;
        for id in [self.user_cap.as_deref(), self.department_cap.as_deref()].into_iter().flatten() {
            let index = level_index(id).ok_or(CapError::UnknownLevel)?;
            if best.is_none_or(|(old, _)| index < old) { best = Some((index, id)); }
        }
        Ok(best.map(|(_, id)| id.to_owned()))
    }
}

/// Check the live actor on the writer's connection, while revocation is locked
/// out. `system` is accepted only with server-established AdminToken provenance.
/// This takes a trusted authentication context, never RPC-supplied identity.
pub fn require_cap_admin(conn: &Connection, actor: &UserContext) -> Result<(), CapError> {
    require_cap_role(conn, actor, UserRole::Admin)
}

pub fn require_cap_role(conn: &Connection, actor: &UserContext, minimum_role: UserRole) -> Result<(), CapError> {
    if actor.member_key_id.is_some() || actor.origin == ContextOrigin::MemberKey || actor.must_change_password {
        return Err(CapError::Permission);
    }
    if actor.user_id == "system" {
        return if actor.origin == ContextOrigin::AdminToken && actor.is_admin() { Ok(()) }
            else { Err(CapError::Permission) };
    }
    let live = load_user(conn, &actor.user_id).map_err(|_| CapError::Unreadable)?.ok_or(CapError::Permission)?;
    if live.status != UserStatus::Active || !live.role.at_least(minimum_role) || live.must_change_password
        || !crate::mfa::credential_epoch_matches(actor.credential_epoch, live.credential_epoch) {
        return Err(CapError::Permission);
    }
    Ok(())
}

/// Refuse views and absent tables, including on read-only, pre-migration DBs.
pub fn require_caps_table(conn: &Connection) -> Result<(), CapError> {
    let kind: Option<String> = conn.query_row("SELECT type FROM sqlite_schema WHERE name='model_tier_caps'",
        [], |row| row.get(0)).optional().map_err(db_error)?;
    if kind.as_deref() != Some("table") { return Err(CapError::Unreadable); }
    conn.prepare("SELECT scope, subject, level_id, set_by, set_at FROM model_tier_caps LIMIT 0").map_err(db_error)?;
    Ok(())
}

pub fn list_model_tier_caps(conn: &Connection) -> Result<Vec<ModelTierCap>, CapError> {
    require_caps_table(conn)?;
    let mut stmt = conn.prepare(
        "SELECT c.scope, c.subject, c.level_id, c.set_by, c.set_at,
          (SELECT COUNT(DISTINCT b.agent_name) FROM user_agent_bindings b JOIN users u ON u.id=b.user_id
           WHERE b.access_level='owner' AND u.status='active' AND u.role IN ('manager','employee')
             AND ((c.scope='user' AND u.id=c.subject) OR (c.scope='department' AND u.department=c.subject)))
         FROM model_tier_caps c ORDER BY c.scope, c.subject").map_err(db_error)?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
        row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, u64>(5)?)))
        .map_err(db_error)?;
    rows.map(|row| {
        let (scope, subject, level_id, set_by, set_at, affected_agent_count) = row.map_err(db_error)?;
        if subject.is_empty() || level_id.is_empty() || set_by.is_empty() || set_at.is_empty() { return Err(CapError::Unreadable); }
        Ok(ModelTierCap { scope: CapScope::parse(&scope)?, subject, level_id, set_by, set_at, affected_agent_count })
    }).collect()
}

/// One SQL snapshot reads the live identity, department and both caps. Admins
/// are exempt (M5); an absent/inactive/unknown identity is never unrestricted.
pub fn member_model_caps(conn: &Connection, user_id: &str) -> Result<MemberModelCaps, CapError> {
    require_caps_table(conn)?;
    let row: Option<(String, String, Option<String>, Option<String>)> = conn.query_row(
        "SELECT u.role, u.status, m.level_id, d.level_id FROM users u
         LEFT JOIN model_tier_caps m ON m.scope='user' AND m.subject=u.id
         LEFT JOIN model_tier_caps d ON d.scope='department' AND d.subject=u.department
         WHERE u.id=?1", [user_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .optional().map_err(db_error)?;
    let (role, status, user_cap, department_cap) = row.ok_or(CapError::Permission)?;
    let role: UserRole = role.parse().map_err(|_| CapError::Unreadable)?;
    let status: UserStatus = status.parse().map_err(|_| CapError::Unreadable)?;
    if status != UserStatus::Active { return Err(CapError::Permission); }
    if role == UserRole::Admin { return Ok(MemberModelCaps { user_cap: None, department_cap: None }); }
    Ok(MemberModelCaps { user_cap, department_cap })
}

/// Caller must hold an IMMEDIATE transaction through validation and commit.
/// The validator reads the current tier config (and authoritative department
/// existence for a new department cap) under this reservation. It must not
/// acquire a config write lock: tier publication locks config before users.db.
pub fn write_model_tier_cap_in_transaction(
    conn: &Connection, actor: &UserContext, scope: CapScope, subject: &str,
    level_id: Option<&str>, validate: impl FnOnce() -> Result<(), CapError>,
) -> Result<(), CapError> {
    if conn.is_autocommit() { return Err(CapError::Unreadable); }
    require_cap_admin(conn, actor)?;
    require_caps_table(conn)?;
    if subject.is_empty() || subject.trim() != subject || level_id.is_some_and(|id| id.is_empty() || id.trim() != id) {
        return Err(CapError::Invalid);
    }
    match scope {
        CapScope::User => { load_user(conn, subject).map_err(|_| CapError::Unreadable)?.ok_or(CapError::Invalid)?; }
        CapScope::Department if !duduclaw_core::is_valid_department(subject) => return Err(CapError::Invalid),
        CapScope::Department => {}
    }
    validate()?;
    let old: Option<String> = conn.query_row("SELECT level_id FROM model_tier_caps WHERE scope=?1 AND subject=?2",
        params![scope.as_str(), subject], |row| row.get(0)).optional().map_err(db_error)?;
    let now = Utc::now().to_rfc3339();
    if let Some(level) = level_id {
        conn.execute("INSERT INTO model_tier_caps(scope, subject, level_id, set_by, set_at) VALUES (?1,?2,?3,?4,?5)
            ON CONFLICT(scope,subject) DO UPDATE SET level_id=excluded.level_id, set_by=excluded.set_by, set_at=excluded.set_at",
            params![scope.as_str(), subject, level, actor.user_id, now]).map_err(db_error)?;
    } else {
        conn.execute("DELETE FROM model_tier_caps WHERE scope=?1 AND subject=?2", params![scope.as_str(), subject]).map_err(db_error)?;
    }
    let action = if level_id.is_some() { "model_tier_cap_set" } else { "model_tier_cap_cleared" };
    let detail = serde_json::json!({"scope":scope, "subject":subject, "old":old, "new":level_id}).to_string();
    conn.execute("INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp) VALUES(?1,?2,?3,?4,NULL,?5)",
        params![actor.user_id, action, subject, detail, now]).map_err(db_error)?;
    bump_acl_generation(conn).map_err(db_error)?;
    Ok(())
}

impl UserDb {
    pub fn list_model_tier_caps(&self) -> Result<Vec<ModelTierCap>, CapError> { list_model_tier_caps(&self.conn()) }
    pub fn member_model_caps(&self, user_id: &str) -> Result<MemberModelCaps, CapError> { member_model_caps(&self.conn(), user_id) }
    pub fn effective_model_tier_cap(&self, user_id: &str, level_index: impl Fn(&str) -> Option<usize>) -> Result<Option<String>, CapError> {
        self.member_model_caps(user_id)?.effective_cap(level_index)
    }

    pub fn set_model_tier_cap(&self, actor: &UserContext, scope: CapScope, subject: &str, level_id: &str,
        validate: impl FnOnce() -> Result<(), CapError>) -> Result<(), CapError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
        write_model_tier_cap_in_transaction(&tx, actor, scope, subject, Some(level_id), validate)?;
        tx.commit().map_err(db_error)
    }
    pub fn clear_model_tier_cap(&self, actor: &UserContext, scope: CapScope, subject: &str) -> Result<(), CapError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
        write_model_tier_cap_in_transaction(&tx, actor, scope, subject, None, || Ok(()))?;
        tx.commit().map_err(db_error)
    }
}

#[cfg(test)]
mod tests;
