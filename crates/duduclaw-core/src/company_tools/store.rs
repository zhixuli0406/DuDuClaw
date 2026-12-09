//! Gateway-only registry mutations. Core cannot authenticate a process role;
//! callers must enforce Admin authorization before entering these functions.
//! Readers must never call `initialize` to recover a missing registry. The
//! gateway owns the persistent initialization marker and explicit rebuild flow.

use rusqlite::{params, Transaction, TransactionBehavior};
use serde_json::Value;
use super::*;

const COMPANY_TOOLS_V1_INIT: &str = "
CREATE TABLE tool_sources(
    server TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('stdio','remote','external')),
    display_name TEXT,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
    auth_mode TEXT NOT NULL CHECK(auth_mode IN ('company','member','none')),
    default_policy TEXT NOT NULL CHECK(default_policy IN ('legacy','ask_all','allow')),
    origin TEXT NOT NULL CHECK(origin IN ('migrated','catalog','registry','import','manual','remote')),
    added_at TEXT NOT NULL, added_by TEXT NOT NULL, updated_at TEXT NOT NULL, updated_by TEXT NOT NULL
);
CREATE TABLE tool_fingerprints(server TEXT NOT NULL, fingerprint TEXT NOT NULL,
    approved_at TEXT NOT NULL, approved_by TEXT NOT NULL, PRIMARY KEY(server, fingerprint));
CREATE TABLE tool_assignments(server TEXT NOT NULL, agent_id TEXT NOT NULL,
    assigned_at TEXT NOT NULL, assigned_by TEXT NOT NULL, PRIMARY KEY(server, agent_id));
CREATE TABLE tool_snapshots(server TEXT PRIMARY KEY NOT NULL, observed_at TEXT NOT NULL,
    seen_by TEXT NOT NULL, tools_json TEXT NOT NULL);
CREATE TABLE member_consents(user_id TEXT NOT NULL, server TEXT NOT NULL, agent_id TEXT NOT NULL,
    granted_at TEXT NOT NULL, PRIMARY KEY(user_id, server, agent_id));
CREATE TABLE meta(key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
PRAGMA user_version = 1;
";

/// Named schema migration, run inside the same transaction as the initial data.
/// A version-zero database with existing tables is refused, never adopted.
fn company_tools_v1_init(tx: &Transaction<'_>) -> Result<(), Unreadable> {
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(unreadable)?;
    match version {
        0 => {
            let objects: i64 = tx.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0)).map_err(unreadable)?;
            if objects != 0 { return Err(unreadable("unversioned database is not empty")); }
            tx.execute_batch(COMPANY_TOOLS_V1_INIT).map_err(unreadable)?;
        },
        SCHEMA_VERSION => {},
        _ => return Err(unreadable("unknown schema version")),
    }
    check_schema(tx)
}

/// Explicit initialization/schema upgrade, only after the gateway has checked
/// its registry_initialized marker. Schema, initial rows and meta commit together.
/// On failure an empty version-zero file can remain; it grants no authority.
pub fn initialize<T>(home: &Path, write: impl FnOnce(&mut RegistryWriter<'_>) -> Result<T, Unreadable>)
    -> Result<T, Unreadable>
{
    crate::identity_token::ensure_key(home).map_err(unreadable)?;
    let fresh = !super::authority::initialized(home)?;
    if !fresh { super::authority::require_migration_ready(home)?; }
    let result = transaction(home, Access::Create, write)?;
    if fresh { super::authority::complete_migration(home)?; }
    Ok(result)
}

/// Existing registry only. Missing/corrupt databases are never recreated here.
/// Async callers must use spawn_blocking: writers wait for active leases.
pub fn write<T>(home: &Path, write: impl FnOnce(&mut RegistryWriter<'_>) -> Result<T, Unreadable>)
    -> Result<T, Unreadable>
{
    let _lease = super::authority::write_lease(home)?;
    super::authority::require_migration_ready(home)?;
    transaction_locked(home, Access::ReadWrite, write)
}

fn transaction<T>(home: &Path, access: Access,
    write: impl FnOnce(&mut RegistryWriter<'_>) -> Result<T, Unreadable>) -> Result<T, Unreadable>
{
    let _lease = super::authority::write_lease(home)?;
    transaction_locked(home, access, write)
}

/// Gateway boot/recovery only; ordinary mutations must use `write`.
/// Readiness stays closed until the gateway commits all migration steps.
pub fn migrate<T>(home: &Path, legacy_upgrade: bool,
    write: impl FnOnce(&mut RegistryWriter<'_>, bool) -> Result<T, Unreadable>) -> Result<T, Unreadable>
{
    let _lease = super::authority::write_lease(home)?;
    let allow_legacy = super::authority::begin_migration(home, legacy_upgrade)?;
    crate::identity_token::ensure_key(home).map_err(unreadable)?;
    transaction_locked(home, Access::Create, |writer| write(writer, allow_legacy))
}

fn transaction_locked<T>(home: &Path, access: Access,
    write: impl FnOnce(&mut RegistryWriter<'_>) -> Result<T, Unreadable>) -> Result<T, Unreadable>
{
    // Secure open first: on Windows this also creates and pins secure-db with
    // the same protected, inheritable DACL used by the approval ledger.
    let mut conn = open(home, access)?;
    let path = database_path(home);
    crate::with_file_lock(&path, || {
        let result = (|| {
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(unreadable)?;
            if access != Access::Create || version != 0 { check_schema(&conn)?; }
            let journal: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).map_err(unreadable)?;
            if journal != "wal" { return Err(unreadable("WAL unavailable")); }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(unreadable)?;
            if access == Access::Create { company_tools_v1_init(&tx)?; }
            else { check_schema(&tx)?; }
            let result = write(&mut RegistryWriter { tx: &tx })?;
            super::authority::record_initialized(home)?;
            tx.commit().map_err(unreadable)?;
            Ok(result)
        })();
        // Preserve typed errors from the transaction; only lock IO becomes a
        // new Unreadable below. Dropping the transaction rolls back on any error.
        Ok(result)
    }).map_err(unreadable)?
}

pub struct RegistryWriter<'a> { tx: &'a Transaction<'a> }

impl RegistryWriter<'_> {
    /// Read under the same write transaction, so concurrent installs cannot
    /// replace an existing source's policy with a new-install default.
    pub fn source(&self, server: &str) -> Result<Option<ToolSource>, Unreadable> {
        read_source(self.tx, server)
    }

    pub fn upsert_source(&mut self, source: &ToolSource) -> Result<(), Unreadable> {
        source.validate()?;
        self.tx.execute("INSERT INTO tool_sources
            (server, kind, display_name, enabled, auth_mode, default_policy, origin, added_at, added_by, updated_at, updated_by)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
            ON CONFLICT(server) DO UPDATE SET kind=excluded.kind, display_name=excluded.display_name,
            enabled=excluded.enabled, auth_mode=excluded.auth_mode, default_policy=excluded.default_policy,
            updated_at=excluded.updated_at, updated_by=excluded.updated_by",
            params![source.server, source.kind.as_str(), source.display_name, source.enabled,
                source.auth_mode.as_str(), source.default_policy.as_str(), source.origin.as_str(),
                source.added_at, source.added_by, source.updated_at, source.updated_by]).map_err(unreadable)?;
        Ok(())
    }

    fn require_source(&self, server: &str) -> Result<(), Unreadable> {
        read_source(self.tx, server)?.ok_or_else(|| unreadable("source not registered"))?;
        Ok(())
    }

    pub fn approve_fingerprint(&mut self, server: &str, fingerprint: &str, at: &str, actor: &str)
        -> Result<(), Unreadable>
    {
        self.require_source(server)?;
        if !fingerprint::is_valid(fingerprint) || !valid_time(at) || !nonempty(actor) {
            return Err(unreadable("invalid fingerprint approval"));
        }
        self.tx.execute("INSERT INTO tool_fingerprints VALUES (?1,?2,?3,?4)
            ON CONFLICT(server, fingerprint) DO UPDATE SET approved_at=excluded.approved_at, approved_by=excluded.approved_by",
            params![server, fingerprint, at, actor]).map_err(unreadable)?;
        Ok(())
    }

    pub fn assign(&mut self, server: &str, agent_id: &str, at: &str, actor: &str) -> Result<(), Unreadable> {
        self.require_source(server)?;
        if !crate::is_valid_agent_id(agent_id) || !valid_time(at) || !nonempty(actor) {
            return Err(unreadable("invalid assignment"));
        }
        self.tx.execute("INSERT INTO tool_assignments VALUES (?1,?2,?3,?4)
            ON CONFLICT(server, agent_id) DO UPDATE SET assigned_at=excluded.assigned_at, assigned_by=excluded.assigned_by",
            params![server, agent_id, at, actor]).map_err(unreadable)?;
        Ok(())
    }

    /// Removing an assignment also removes consents for that employee, so a
    /// later reassignment cannot silently revive a member's old consent.
    pub fn unassign(&mut self, server: &str, agent_id: &str) -> Result<(), Unreadable> {
        self.require_source(server)?;
        self.tx.execute("DELETE FROM member_consents WHERE server=?1 AND agent_id=?2",
            [server, agent_id]).map_err(unreadable)?;
        self.tx.execute("DELETE FROM tool_assignments WHERE server=?1 AND agent_id=?2",
            [server, agent_id]).map_err(unreadable)?;
        Ok(())
    }

    /// The gateway additionally verifies member identity and chat access.
    /// Storage requires a live assignment before persisting a grant.
    pub fn set_consent(&mut self, user_id: &str, server: &str, agent_id: &str, granted_at: Option<&str>)
        -> Result<(), Unreadable>
    {
        self.require_source(server)?;
        if !nonempty(user_id) || !crate::is_valid_agent_id(agent_id) {
            return Err(unreadable("invalid consent identity"));
        }
        if let Some(at) = granted_at {
            if !valid_time(at) { return Err(unreadable("invalid consent timestamp")); }
            let assignment: Option<(String, String)> = self.tx.query_row(
                "SELECT assigned_at, assigned_by FROM tool_assignments WHERE server=?1 AND agent_id=?2",
                [server, agent_id], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional().map_err(unreadable)?;
            if !assignment.is_some_and(|(at, by)| valid_time(&at) && nonempty(&by)) {
                return Err(unreadable("consent requires an assignment"));
            }
            self.tx.execute("INSERT INTO member_consents VALUES (?1,?2,?3,?4)
                ON CONFLICT(user_id, server, agent_id) DO UPDATE SET granted_at=excluded.granted_at",
                params![user_id, server, agent_id, at]).map_err(unreadable)?;
        } else {
            self.tx.execute("DELETE FROM member_consents WHERE user_id=?1 AND server=?2 AND agent_id=?3",
                params![user_id, server, agent_id]).map_err(unreadable)?;
        }
        Ok(())
    }

    pub fn clear_server_consents(&mut self, server: &str) -> Result<(), Unreadable> {
        self.tx.execute("DELETE FROM member_consents WHERE server=?1", [server]).map_err(unreadable)?;
        Ok(())
    }

    pub fn clear_member_consents(&mut self, user: &str, server: &str) -> Result<(), Unreadable> {
        self.tx.execute("DELETE FROM member_consents WHERE user_id=?1 AND server=?2", params![user, server])
            .map_err(unreadable)?;
        Ok(())
    }

    pub fn remove_source(&mut self, server: &str) -> Result<(), Unreadable> {
        if !is_valid_server_name(server) { return Err(unreadable("invalid server name")); }
        for table in ["tool_fingerprints", "tool_assignments", "tool_snapshots", "member_consents", "tool_sources"] {
            self.tx.execute(&format!("DELETE FROM {table} WHERE server=?1"), [server]).map_err(unreadable)?;
        }
        self.tx.execute("DELETE FROM meta WHERE key=?1", [format!("definition:{server}")]).map_err(unreadable)?;
        Ok(())
    }

    /// Snapshot JSON is the ToolsSnapshot.tools array, never the surrounding
    /// per-agent envelope. Annotations retain their existing wire shape.
    pub fn set_snapshot(&mut self, server: &str, at: &str, seen_by: &str, tools: &Value) -> Result<(), Unreadable> {
        self.require_source(server)?;
        let tools = tools.as_array().ok_or_else(|| unreadable("snapshot must be an array"))?;
        if tools.len() > 500 || !valid_time(at) || !nonempty(seen_by) {
            return Err(unreadable("invalid snapshot"));
        }
        for tool in tools {
            if !tool.get("name").and_then(Value::as_str).is_some_and(nonempty)
                || tool.get("description").is_some_and(|v| !v.is_string())
            { return Err(unreadable("invalid snapshot tool")); }
            if let Some(annotations) = tool.get("annotations") {
                serde_json::from_value::<crate::tool_effect::ToolAnnotations>(annotations.clone()).map_err(unreadable)?;
            }
        }
        let json = serde_json::to_string(tools).map_err(unreadable)?;
        self.tx.execute("INSERT INTO tool_snapshots VALUES (?1,?2,?3,?4)
            ON CONFLICT(server) DO UPDATE SET observed_at=excluded.observed_at, seen_by=excluded.seen_by, tools_json=excluded.tools_json",
            params![server, at, seen_by, json]).map_err(unreadable)?;
        Ok(())
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>, Unreadable> {
        self.tx.query_row("SELECT value FROM meta WHERE key=?1", [key], |row| row.get(0))
            .optional().map_err(unreadable)
    }

    /// Migration reads must share the transaction that replaces the ciphertext.
    pub fn definition_templates(&self) -> Result<Vec<(String, SourceKind, String)>, Unreadable> {
        let mut stmt = self.tx.prepare("SELECT s.server, s.kind, m.value FROM meta m
            LEFT JOIN tool_sources s ON m.key = 'definition:' || s.server
            WHERE substr(m.key,1,11) = 'definition:'").map_err(unreadable)?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?,
            row.get::<_, String>(1)?, row.get::<_, String>(2)?))).map_err(unreadable)?;
        rows.map(|row| {
            let (server, kind, sealed) = row.map_err(unreadable)?;
            Ok((server, SourceKind::parse(&kind)?, sealed))
        }).collect()
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<(), Unreadable> {
        if !nonempty(key) { return Err(unreadable("invalid metadata key")); }
        self.tx.execute("INSERT INTO meta VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value]).map_err(unreadable)?;
        Ok(())
    }
}
