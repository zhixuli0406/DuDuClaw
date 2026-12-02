//! RM-216 persistence only. Callers authorize actors and validate the live
//! template revision, policy, Personal ownership and seat limits before writes.

use chrono::Utc;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::user_row::bump_acl_generation;
use crate::UserDb;

pub const KEPT_PERMISSIONS: [&str; 4] = [
    "can_send_cross_agent", "can_schedule_tasks", "can_modify_own_skills", "can_modify_own_soul",
];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TemplateOpening {
    pub template_key: String,
    pub revision: i64,
    pub kept_permissions: Vec<String>,
    pub opened_by: String,
    pub opened_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SelfCreatedAgent {
    pub agent_name: String,
    pub owner_user_id: String,
    pub template_key: String,
    pub template_revision: i64,
    pub created_at: String,
    pub deleted_at: Option<String>,
}

fn store_error(error: rusqlite::Error) -> String {
    format!("self create store error: {error}")
}

/// M87-U1 / 216-P1. Additive, also safe on a v1.86 database.
pub(crate) fn migrate(conn: &Connection) -> Result<(), String> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(store_error)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS member_template_openings (
        template_key TEXT PRIMARY KEY,
        revision INTEGER NOT NULL CHECK (revision > 0),
        kept_permissions TEXT NOT NULL DEFAULT '[]',
        opened_by TEXT NOT NULL, opened_at TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS member_self_created_agents (
        agent_name TEXT PRIMARY KEY, owner_user_id TEXT NOT NULL,
        template_key TEXT NOT NULL, template_revision INTEGER NOT NULL,
        created_at TEXT NOT NULL, deleted_at TEXT);
        CREATE INDEX IF NOT EXISTS idx_self_created_owner ON member_self_created_agents(owner_user_id);
        CREATE TABLE IF NOT EXISTS member_self_create_attempts (
        user_id TEXT NOT NULL, attempted_at INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS idx_self_create_attempts ON member_self_create_attempts(user_id, attempted_at);")
        .map_err(store_error)?;
    tx.commit().map_err(store_error)
}

fn valid_permissions(values: &[String]) -> bool {
    values.iter().all(|value| KEPT_PERMISSIONS.contains(&value.as_str()))
}

fn validate_template(key: &str, revision: i64) -> Result<(), String> {
    if key.trim().is_empty() || revision <= 0 {
        return Err("invalid self create template key or revision".into());
    }
    Ok(())
}

fn audit(tx: &Transaction<'_>, actor: &str, action: &str, target: &str,
    detail: serde_json::Value, now: &str) -> Result<(), String> {
    if actor.trim().is_empty() { return Err("self create actor required".into()); }
    tx.execute("INSERT INTO auth_audit_log(user_id, action, target, detail, timestamp)
        VALUES(?1, ?2, ?3, ?4, ?5)", params![actor, action, target, detail.to_string(), now])
        .map_err(store_error)?;
    bump_acl_generation(tx).map_err(store_error)
}

/// Read in the caller's snapshot for transaction-time revision checks. Unknown
/// permission names or malformed JSON invalidate the entire opening, never a subset.
pub fn openings_in(conn: &Connection) -> Result<Vec<TemplateOpening>, String> {
    let mut stmt = conn.prepare("SELECT template_key, revision, kept_permissions, opened_by, opened_at
        FROM member_template_openings ORDER BY template_key").map_err(store_error)?;
    let rows = stmt.query_map([], |row| Ok((TemplateOpening {
        template_key: row.get(0)?, revision: row.get(1)?, kept_permissions: Vec::new(),
        opened_by: row.get(3)?, opened_at: row.get(4)?,
    }, row.get::<_, String>(2)?))).map_err(store_error)?;
    let mut result = Vec::new();
    for row in rows {
        let (mut opening, raw) = row.map_err(store_error)?;
        let Ok(permissions) = serde_json::from_str::<Vec<String>>(&raw) else { continue; };
        if !valid_permissions(&permissions) || opening.revision <= 0 { continue; }
        opening.kept_permissions = permissions;
        result.push(opening);
    }
    Ok(result)
}

/// Includes deleted records for history; quota callers also intersect undeleted
/// names with the live registry under the seat lock. Archived agents still count.
pub fn self_created_for_in(conn: &Connection, owner: &str) -> Result<Vec<SelfCreatedAgent>, String> {
    let mut stmt = conn.prepare("SELECT agent_name, owner_user_id, template_key, template_revision,
        created_at, deleted_at FROM member_self_created_agents WHERE owner_user_id=?1 ORDER BY agent_name")
        .map_err(store_error)?;
    let rows = stmt.query_map([owner], |row| Ok(SelfCreatedAgent {
        agent_name: row.get(0)?, owner_user_id: row.get(1)?, template_key: row.get(2)?,
        template_revision: row.get(3)?, created_at: row.get(4)?, deleted_at: row.get(5)?,
    })).map_err(store_error)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(store_error)
}

/// P4 must call this inside its IMMEDIATE publish transaction, after Personal +
/// Owner inserts and live policy checks. Never commits independently. On error,
/// the caller must roll back the entire transaction, including those inserts.
pub fn record_self_created_in(tx: &Transaction<'_>, record: &SelfCreatedAgent,
    reports_to: &str) -> Result<(), String> {
    validate_template(&record.template_key, record.template_revision)?;
    if record.agent_name.trim().is_empty() || record.deleted_at.is_some() {
        return Err("invalid self created agent record".into());
    }
    tx.execute("INSERT INTO member_self_created_agents
        (agent_name, owner_user_id, template_key, template_revision, created_at, deleted_at)
        VALUES(?1, ?2, ?3, ?4, ?5, NULL)", params![record.agent_name, record.owner_user_id,
        record.template_key, record.template_revision, record.created_at]).map_err(store_error)?;
    audit(tx, &record.owner_user_id, "self_create.agent_created", &record.agent_name,
        serde_json::json!({"owner_user_id": record.owner_user_id, "template_key": record.template_key,
            "revision": record.template_revision, "reports_to": reports_to}), &record.created_at)
}

fn require_admin_in(conn: &Connection, actor: &str) -> Result<(), String> {
    let active_admin: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1 AND role='admin' AND status='active')",
        [actor], |row| row.get(0)).map_err(store_error)?;
    if !active_admin { return Err("current administrator required".into()); }
    Ok(())
}

impl UserDb {
    /// Resolve only an authoritative Personal avatar, never the legacy primary.
    pub fn self_create_reports_to(&self, member: &str) -> Result<String, String> {
        self_create_reports_to_in(&self.conn(), member)
    }

    /// Seat -> org -> template/config locks -> IMMEDIATE users transaction.
    /// The caller holds the seat and org locks and compensates its own directory
    /// and org row if publication, recount or commit fails. No avatar exemption.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_self_created_under(
        &self, member: &str, agent: &str, opening: &TemplateOpening, reports_to: &str,
        live: &std::collections::BTreeSet<String>,
        admission: &duduclaw_core::agent_seats::SeatAdmission, max: usize,
        policy_check: impl FnOnce() -> Result<u8, String>,
        publish: impl FnOnce(&Connection) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.home.as_deref() != Some(admission.home()) {
            return Err("self_create_retry".into());
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(store_error)?;
        require_self_create_member_in(&tx, member)?;
        let limit = policy_check()?;
        if !(1..=20).contains(&limit) { return Err("self_create_disabled".into()); }
        require_opening_in(&tx, opening)?;
        if self_create_reports_to_in(&tx, member)? != reports_to {
            return Err("self_create_retry".into());
        }
        let used = self_created_for_in(&tx, member)?.iter()
            .filter(|record| record.deleted_at.is_none() && live.contains(&record.agent_name)).count();
        if used >= usize::from(limit) { return Err("self_create_member_limit".into()); }
        if self_create_name_used_in(&tx, agent)? {
            return Err("self_create_name_taken".into());
        }
        publish(&tx)?;
        crate::db::insert_personal_agent_in_transaction(&tx, agent, member).map_err(|e| e.to_string())?;
        let now = Utc::now().to_rfc3339();
        crate::db::bind_agent_in_transaction(&tx, member, agent, crate::AccessLevel::Owner, &now)
            .map_err(|e| e.to_string())?;
        record_self_created_in(&tx, &SelfCreatedAgent {
            agent_name: agent.into(), owner_user_id: member.into(), template_key: opening.template_key.clone(),
            template_revision: opening.revision, created_at: now, deleted_at: None,
        }, reports_to)?;
        admission.recount_in(&tx, max).map_err(|_| "self_create_company_full".to_owned())?;
        tx.commit().map_err(store_error)
    }

    pub fn self_create_name_used(&self, agent: &str) -> Result<bool, String> {
        self_create_name_used_in(&self.conn(), agent)
    }

    pub fn record_self_create_refusal(&self, member: &str, code: &str,
        template: &str, revision: Option<i64>) -> Result<(), String> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(store_error)?;
        audit(&tx, member, "self_create.refused", template,
            serde_json::json!({"code": code, "template": template, "revision": revision}),
            &Utc::now().to_rfc3339())?;
        tx.commit().map_err(store_error)
    }

    pub fn open_template(&self, actor: &str, key: &str, revision: i64,
        kept_permissions: &[String]) -> Result<(), String> {
        self.open_template_inner(actor, key, revision, kept_permissions, &[], false)
    }

    /// Admin RPC entry: recheck the active role and record explicit risk consent
    /// in the same IMMEDIATE transaction as the opening and ACL generation.
    pub fn open_template_acknowledged(&self, actor: &str, key: &str, revision: i64,
        kept_permissions: &[String], forced_off: &[String]) -> Result<(), String> {
        self.open_template_inner(actor, key, revision, kept_permissions, forced_off, true)
    }

    fn open_template_inner(&self, actor: &str, key: &str, revision: i64,
        kept_permissions: &[String], forced_off: &[String], acknowledged: bool) -> Result<(), String> {
        validate_template(key, revision)?;
        if !valid_permissions(kept_permissions) { return Err("invalid kept permissions".into()); }
        let mut permissions = kept_permissions.to_vec();
        permissions.sort();
        permissions.dedup();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(store_error)?;
        if acknowledged { require_admin_in(&tx, actor)?; }
        let now = Utc::now().to_rfc3339();
        let raw = serde_json::to_string(&permissions).map_err(|e| e.to_string())?;
        tx.execute("INSERT INTO member_template_openings(template_key, revision, kept_permissions, opened_by, opened_at)
            VALUES(?1, ?2, ?3, ?4, ?5) ON CONFLICT(template_key) DO UPDATE SET
            revision=excluded.revision, kept_permissions=excluded.kept_permissions,
            opened_by=excluded.opened_by, opened_at=excluded.opened_at",
            params![key, revision, raw, actor, now]).map_err(store_error)?;
        let mut detail = serde_json::json!({"template_key": key, "revision": revision, "kept_permissions": permissions, "forced_off": forced_off});
        if acknowledged {
            detail["acknowledged_by"] = serde_json::json!(actor);
            detail["acknowledged_at"] = serde_json::json!(now);
        }
        audit(&tx, actor, "self_create.template_opened", key, detail, &now)?;
        tx.commit().map_err(store_error)
    }

    pub fn close_template(&self, actor: &str, key: &str) -> Result<bool, String> {
        self.close_template_inner(actor, key, false)
    }

    pub fn close_template_as_admin(&self, actor: &str, key: &str) -> Result<bool, String> {
        self.close_template_inner(actor, key, true)
    }

    fn close_template_inner(&self, actor: &str, key: &str, admin: bool) -> Result<bool, String> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(store_error)?;
        if admin { require_admin_in(&tx, actor)?; }
        let changed = tx.execute("DELETE FROM member_template_openings WHERE template_key=?1", [key])
            .map_err(store_error)? != 0;
        if changed {
            audit(&tx, actor, "self_create.template_closed", key,
                serde_json::json!({"template_key": key}), &Utc::now().to_rfc3339())?;
        }
        tx.commit().map_err(store_error)?;
        Ok(changed)
    }

    /// Includes invalid rows' identities for the Admin diagnostic projection.
    /// This never grants member access; use `openings` for authorization.
    pub fn opening_keys(&self) -> Result<Vec<String>, String> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT template_key FROM member_template_openings ORDER BY template_key")
            .map_err(store_error)?;
        let rows = stmt.query_map([], |row| row.get(0)).map_err(store_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(store_error)
    }

    pub fn openings(&self) -> Result<Vec<TemplateOpening>, String> {
        openings_in(&self.conn())
    }

    /// Count failed and successful attempts alike. Commit this before trying to
    /// create, so a later creation rollback cannot refund the rate allowance.
    pub fn record_attempt(&self, user: &str, now: i64) -> Result<i64, String> {
        if now < 0 { return Err("invalid self create attempt time".into()); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(store_error)?;
        tx.execute("DELETE FROM member_self_create_attempts WHERE attempted_at < ?1",
            [now.saturating_sub(86400)]).map_err(store_error)?;
        tx.execute("INSERT INTO member_self_create_attempts(user_id, attempted_at) VALUES(?1, ?2)",
            params![user, now]).map_err(store_error)?;
        let count = tx.query_row("SELECT COUNT(*) FROM member_self_create_attempts
            WHERE user_id=?1 AND attempted_at >= ?2", params![user, now.saturating_sub(3600)], |row| row.get(0))
            .map_err(store_error)?;
        tx.commit().map_err(store_error)?;
        Ok(count)
    }

    pub fn self_created_for(&self, owner: &str) -> Result<Vec<SelfCreatedAgent>, String> {
        self_created_for_in(&self.conn(), owner)
    }

    /// Storage ownership guard only; P6 also validates Personal + Owner, avatar
    /// exclusion and explicit confirmation before removing the live employee.
    pub fn mark_deleted(&self, owner: &str, agent: &str) -> Result<bool, String> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(store_error)?;
        let now = Utc::now().to_rfc3339();
        let changed = tx.execute("UPDATE member_self_created_agents SET deleted_at=?1
            WHERE agent_name=?2 AND owner_user_id=?3 AND deleted_at IS NULL", params![now, agent, owner])
            .map_err(store_error)? != 0;
        if changed {
            audit(&tx, owner, "self_create.agent_deleted", agent,
                serde_json::json!({"owner_user_id": owner}), &now)?;
        }
        tx.commit().map_err(store_error)?;
        Ok(changed)
    }
}

pub fn require_self_create_member_in(conn: &Connection, member: &str) -> Result<(), String> {
    let eligible: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1
        AND status='active' AND role IN ('employee','manager') AND must_change_password=0)",
        [member], |row| row.get(0)).map_err(store_error)?;
    if !eligible { return Err("self_create_ineligible".into()); }
    Ok(())
}

pub fn require_opening_in(conn: &Connection, expected: &TemplateOpening) -> Result<(), String> {
    if !openings_in(conn)?.iter().any(|opening| opening == expected) {
        return Err("self_create_template_changed".into());
    }
    Ok(())
}

fn self_create_reports_to_in(conn: &Connection, member: &str) -> Result<String, String> {
    let avatar: Option<String> = conn.query_row("SELECT avatar_agent_id FROM users WHERE id=?1",
        [member], |row| row.get(0)).map_err(store_error)?;
    if let Some(agent) = avatar {
        if crate::avatar::current_personal_avatar_member_in(conn, &agent).map_err(store_error)?.as_deref() == Some(member) {
            return Ok(agent);
        }
    }
    Ok(String::new())
}

fn self_create_name_used_in(conn: &Connection, agent: &str) -> Result<bool, String> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM user_agent_bindings WHERE agent_name=?1)
        OR EXISTS(SELECT 1 FROM isolation_personal_agents WHERE agent_name=?1)
        OR EXISTS(SELECT 1 FROM users WHERE avatar_agent_id=?1)
        OR EXISTS(SELECT 1 FROM member_self_created_agents WHERE agent_name=?1)",
        [agent], |row| row.get(0)).map_err(store_error)
}

#[cfg(test)]
#[path = "self_create_tests.rs"]
mod tests;
