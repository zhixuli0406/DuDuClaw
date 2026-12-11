//! Company-owned third-party MCP registry. Readers never create or repair it.
//! Load for each gate decision; errors and malformed rows confer no authority.
//! Only the gateway may call the writer API in [`store`].

pub mod authority;
pub mod cwd;
pub mod fingerprint;
pub mod store;

use std::path::{Path, PathBuf};
use std::time::Duration;
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use crate::private_sqlite::{self, Access};

pub const DATABASE: &str = "company_tools.db";
pub const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("company tools registry unreadable: {0}")]
pub struct Unreadable(pub String);

pub(super) fn unreadable(error: impl std::fmt::Display) -> Unreadable {
    Unreadable(error.to_string())
}

macro_rules! registry_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $value)] $variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $value),+ } }
            fn parse(value: &str) -> Result<Self, Unreadable> {
                match value { $($value => Ok(Self::$variant),)+ _ => Err(unreadable(concat!("invalid ", stringify!($name)))) }
            }
        }
    };
}
registry_enum!(SourceKind { Stdio => "stdio", Remote => "remote", External => "external" });
registry_enum!(AuthMode { Company => "company", Member => "member", None => "none" });
registry_enum!(DefaultPolicy { Legacy => "legacy", AskAll => "ask_all", Allow => "allow" });
registry_enum!(Origin {
    Migrated => "migrated", Catalog => "catalog", Registry => "registry",
    Import => "import", Manual => "manual", Remote => "remote",
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSource {
    pub server: String,
    pub kind: SourceKind,
    pub display_name: Option<String>,
    pub enabled: bool,
    pub auth_mode: AuthMode,
    pub default_policy: DefaultPolicy,
    pub origin: Origin,
    pub added_at: String,
    pub added_by: String,
    pub updated_at: String,
    pub updated_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    Enabled { auth_mode: AuthMode, default_policy: DefaultPolicy },
    Disabled,
    NotRegistered,
}

/// Per-employee authority, read afresh for each listing/call. No error grants access.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompanySourceView {
    #[default]
    Unreadable,
    NotRegistered,
    Disabled,
    Unassigned,
    FingerprintChanged,
    Enabled { default_policy: DefaultPolicy },
}

impl CompanySourceView {
    pub fn denial_reason(self) -> Option<&'static str> {
        match self {
            Self::Unreadable => Some("registry_unreadable"),
            Self::NotRegistered => Some("not_registered"),
            Self::Disabled => Some("disabled"),
            Self::Unassigned => Some("not_assigned"),
            Self::FingerprintChanged => Some("fingerprint"),
            Self::Enabled { .. } => None,
        }
    }
}

/// Same syntax as the MCP scanner, with the built-in slot excluded.
pub fn is_valid_server_name(server: &str) -> bool {
    is_valid_mcp_server_name(server) && server != "duduclaw"
}

/// Shared with the gateway scanner so registration cannot drift from installation.
pub fn is_valid_mcp_server_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn database_path(home: &Path) -> PathBuf {
    private_sqlite::private_db_path(home, DATABASE)
}

#[cfg(not(windows))]
pub(super) type PrivateConnection = Connection;
#[cfg(windows)]
pub(super) type PrivateConnection = private_sqlite::windows::Connection;

pub(super) fn open(home: &Path, access: Access) -> Result<PrivateConnection, Unreadable> {
    #[cfg(not(windows))]
    let connection = private_sqlite::open(home, DATABASE, access).map_err(unreadable)?;
    #[cfg(windows)]
    let connection = private_sqlite::windows::open_company_tools(home, access).map_err(unreadable)?;
    let connection = connection.ok_or_else(|| unreadable("database missing"))?;
    connection.busy_timeout(Duration::from_secs(2)).map_err(unreadable)?;
    Ok(connection)
}

pub(super) const SOURCE_COLUMNS: &str = "server, kind, display_name, enabled, auth_mode, default_policy, origin, added_at, added_by, updated_at, updated_by";

pub(super) fn check_schema(conn: &Connection) -> Result<(), Unreadable> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(unreadable)?;
    if version != SCHEMA_VERSION { return Err(unreadable("unknown schema version")); }
    // Preparing every projection detects missing tables/columns even in an empty registry.
    for sql in [
        format!("SELECT {SOURCE_COLUMNS} FROM tool_sources LIMIT 0"),
        "SELECT server, fingerprint, approved_at, approved_by FROM tool_fingerprints LIMIT 0".into(),
        "SELECT server, agent_id, assigned_at, assigned_by FROM tool_assignments LIMIT 0".into(),
        "SELECT server, observed_at, seen_by, tools_json FROM tool_snapshots LIMIT 0".into(),
        "SELECT user_id, server, agent_id, granted_at FROM member_consents LIMIT 0".into(),
        "SELECT key, value FROM meta LIMIT 0".into(),
    ] {
        conn.prepare(&sql).map_err(unreadable)?;
    }
    Ok(())
}

fn text(row: &Row<'_>, index: usize) -> Result<String, Unreadable> {
    row.get(index).map_err(unreadable)
}

pub(super) fn nonempty(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains('\0')
}

pub(super) fn valid_time(value: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(value).is_ok()
}

impl ToolSource {
    pub(super) fn validate(&self) -> Result<(), Unreadable> {
        if !is_valid_server_name(&self.server) || !valid_time(&self.added_at)
            || !valid_time(&self.updated_at) || !nonempty(&self.added_by) || !nonempty(&self.updated_by)
            || (self.auth_mode == AuthMode::Member && self.kind != SourceKind::Remote)
        { return Err(unreadable("invalid source row")); }
        Ok(())
    }

    fn from_row(row: &Row<'_>) -> Result<Self, Unreadable> {
        let source = Self {
            server: text(row, 0)?, kind: SourceKind::parse(&text(row, 1)?)?,
            display_name: row.get(2).map_err(unreadable)?,
            enabled: match row.get::<_, i64>(3).map_err(unreadable)? {
                0 => false, 1 => true, _ => return Err(unreadable("invalid enabled flag")),
            },
            auth_mode: AuthMode::parse(&text(row, 4)?)?,
            default_policy: DefaultPolicy::parse(&text(row, 5)?)?,
            origin: Origin::parse(&text(row, 6)?)?,
            added_at: text(row, 7)?, added_by: text(row, 8)?,
            updated_at: text(row, 9)?, updated_by: text(row, 10)?,
        };
        source.validate()?;
        Ok(source)
    }
}

fn read_source(conn: &Connection, server: &str) -> Result<Option<ToolSource>, Unreadable> {
    if !is_valid_server_name(server) { return Err(unreadable("invalid server name")); }
    let mut statement = conn.prepare(&format!("SELECT {SOURCE_COLUMNS} FROM tool_sources WHERE server=?1"))
        .map_err(unreadable)?;
    let mut rows = statement.query([server]).map_err(unreadable)?;
    let source = rows.next().map_err(unreadable)?.map(ToolSource::from_row).transpose()?;
    if rows.next().map_err(unreadable)?.is_some() { return Err(unreadable("duplicate source")); }
    Ok(source)
}

/// This handle holds only the home, never cached authority or an open database.
/// Each read reopens the current file: deletion, replacement and revocation take
/// effect even when the caller retains a CompanyTools handle across requests.
#[derive(Debug, Clone)]
pub struct CompanyTools { home: PathBuf }

/// Historical discovery data only; never grants runtime authority.
#[derive(Debug, Clone)]
pub struct CompanyToolSnapshot {
    pub observed_at: String,
    pub tools: serde_json::Value,
}

impl CompanyTools {
    /// Final admission. Keep the returned lease until transport creation and
    /// initial credential/initialize delivery finish; writers use its exclusive side.
    pub fn lease_for_source(&self, server: &str, agent: &str, fingerprint: &str)
        -> Result<authority::RegistryLease, Unreadable>
    {
        let lease = authority::transport_lease(&self.home)?;
        if let Some(reason) = self.source_view(server, agent, Some(fingerprint)).denial_reason() {
            return Err(unreadable(reason));
        }
        Ok(lease)
    }

    /// State, assignment and optional definition approval in one transaction.
    /// Spawn/transport callers must supply the actual upstream fingerprint.
    pub fn source_view(&self, server: &str, agent: &str, fingerprint: Option<&str>) -> CompanySourceView {
        self.checked_view(server, agent, fingerprint).unwrap_or(CompanySourceView::Unreadable)
    }

    fn checked_view(&self, server: &str, agent: &str, fingerprint: Option<&str>)
        -> Result<CompanySourceView, Unreadable>
    {
        if !crate::is_valid_agent_id(agent) { return Err(unreadable("invalid employee")); }
        let mut conn = self.reader()?;
        let tx = conn.transaction().map_err(unreadable)?;
        let Some(source) = read_source(&tx, server)? else { return Ok(CompanySourceView::NotRegistered); };
        if !source.enabled { return Ok(CompanySourceView::Disabled); }
        let assignment: Option<(String, String)> = tx.query_row(
            "SELECT assigned_at, assigned_by FROM tool_assignments WHERE server=?1 AND agent_id=?2",
            [server, agent], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(unreadable)?;
        match assignment {
            None => return Ok(CompanySourceView::Unassigned),
            Some((at, by)) if valid_time(&at) && nonempty(&by) => {},
            _ => return Err(unreadable("invalid assignment")),
        }
        if let Some(fp) = fingerprint {
            if !fingerprint::is_valid(fp) { return Ok(CompanySourceView::FingerprintChanged); }
            let approval: Option<(String, String)> = tx.query_row(
                "SELECT approved_at, approved_by FROM tool_fingerprints WHERE server=?1 AND fingerprint=?2",
                [server, fp], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().map_err(unreadable)?;
            match approval {
                None => return Ok(CompanySourceView::FingerprintChanged),
                Some((at, by)) if valid_time(&at) && nonempty(&by) => {},
                _ => return Err(unreadable("invalid approval")),
            }
        }
        Ok(CompanySourceView::Enabled { default_policy: source.default_policy })
    }

    /// Boot/recovery only: schema readability is not runtime authority.
    pub fn check_storage(home: &Path) -> Result<(), Unreadable> {
        let conn = open(home, Access::ReadOnly)?;
        check_schema(&conn)
    }

    /// Recovery inventory only, never runtime authority. Reads no definitions,
    /// credentials, approvals or assignments; every returned source is disabled.
    /// The gateway must hold its rebuild lease while reading and replacing it.
    pub fn recovery_placeholders(home: &Path) -> Result<Vec<ToolSource>, Unreadable> {
        let conn = open(home, Access::ReadOnly)?;
        check_schema(&conn)?;
        let mut statement = conn.prepare(&format!("SELECT {SOURCE_COLUMNS} FROM tool_sources ORDER BY server"))
            .map_err(unreadable)?;
        let mut rows = statement.query([]).map_err(unreadable)?;
        let mut sources = Vec::new();
        while let Some(row) = rows.next().map_err(unreadable)? {
            let mut source = ToolSource::from_row(row)?;
            source.enabled = false;
            source.default_policy = DefaultPolicy::AskAll;
            sources.push(source);
        }
        Ok(sources)
    }

    pub fn load(home: &Path) -> Result<Self, Unreadable> {
        let registry = Self { home: home.to_path_buf() };
        registry.reader()?;
        Ok(registry)
    }

    fn reader(&self) -> Result<PrivateConnection, Unreadable> {
        authority::require_migration_ready(&self.home)?;
        let conn = open(&self.home, Access::ReadOnly)?;
        check_schema(&conn)?;
        Ok(conn)
    }

    pub fn source(&self, server: &str) -> Result<Option<ToolSource>, Unreadable> {
        let conn = self.reader()?;
        read_source(&conn, server)
    }

    /// Admin projections still use the private, read-only, schema-checked opener.
    pub fn sources(&self) -> Result<Vec<ToolSource>, Unreadable> {
        let conn = self.reader()?;
        let mut statement = conn.prepare(&format!("SELECT {SOURCE_COLUMNS} FROM tool_sources ORDER BY server"))
            .map_err(unreadable)?;
        let mut rows = statement.query([]).map_err(unreadable)?;
        let mut sources = Vec::new();
        while let Some(row) = rows.next().map_err(unreadable)? { sources.push(ToolSource::from_row(row)?); }
        Ok(sources)
    }

    pub fn assigned_agents(&self, server: &str) -> Result<Vec<String>, Unreadable> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT agent_id, assigned_at, assigned_by FROM tool_assignments WHERE server=?1 ORDER BY agent_id")
            .map_err(unreadable)?;
        let mut rows = statement.query([server]).map_err(unreadable)?;
        let mut agents = Vec::new();
        while let Some(row) = rows.next().map_err(unreadable)? {
            let agent = text(row, 0)?;
            if !crate::is_valid_agent_id(&agent) || !valid_time(&text(row, 1)?) || !nonempty(&text(row, 2)?) {
                return Err(unreadable("invalid assignment"));
            }
            agents.push(agent);
        }
        Ok(agents)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>, Unreadable> {
        self.reader()?.query_row("SELECT value FROM meta WHERE key=?1", [key], |row| row.get(0))
            .optional().map_err(unreadable)
    }

    pub fn consented_agents(&self, user: &str, server: &str) -> Result<Vec<String>, Unreadable> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT agent_id, granted_at FROM member_consents WHERE user_id=?1 AND server=?2 ORDER BY agent_id")
            .map_err(unreadable)?;
        let mut rows = statement.query(rusqlite::params![user, server]).map_err(unreadable)?;
        let mut agents = Vec::new();
        while let Some(row) = rows.next().map_err(unreadable)? {
            let agent = text(row, 0)?;
            if !crate::is_valid_agent_id(&agent) || !valid_time(&text(row, 1)?) {
                return Err(unreadable("invalid consent"));
            }
            agents.push(agent);
        }
        Ok(agents)
    }

    pub fn snapshot_summary(&self, server: &str) -> Result<Option<(String, usize)>, Unreadable> {
        let conn = self.reader()?;
        let row: Option<(String, String)> = conn.query_row(
            "SELECT observed_at, tools_json FROM tool_snapshots WHERE server=?1", [server],
            |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(unreadable)?;
        row.map(|(at, tools)| {
            let tools: serde_json::Value = serde_json::from_str(&tools).map_err(unreadable)?;
            let tools = tools.as_array().ok_or_else(|| unreadable("invalid snapshot"))?;
            if !valid_time(&at) || tools.len() > 500 { return Err(unreadable("invalid snapshot")); }
            Ok((at, tools.len()))
        }).transpose()
    }

    /// Read tool metadata for an employee who has not discovered this server.
    /// Use the same private, readiness-checked reader as every registry projection.
    pub fn snapshot(&self, server: &str) -> Result<Option<CompanyToolSnapshot>, Unreadable> {
        let row: Option<(String, String)> = self.reader()?.query_row(
            "SELECT observed_at, tools_json FROM tool_snapshots WHERE server=?1", [server],
            |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(unreadable)?;
        row.map(|(observed_at, raw)| {
            let tools: serde_json::Value = serde_json::from_str(&raw).map_err(unreadable)?;
            let items = tools.as_array().ok_or_else(|| unreadable("invalid snapshot"))?;
            if !valid_time(&observed_at) || items.len() > 500 { return Err(unreadable("invalid snapshot")); }
            for tool in items {
                if !tool.get("name").and_then(serde_json::Value::as_str).is_some_and(nonempty)
                    || tool.get("description").is_some_and(|v| !v.is_string()) {
                    return Err(unreadable("invalid snapshot tool"));
                }
                if let Some(annotations) = tool.get("annotations") {
                    serde_json::from_value::<crate::ToolAnnotations>(annotations.clone()).map_err(unreadable)?;
                }
            }
            Ok(CompanyToolSnapshot { observed_at, tools })
        }).transpose()
    }

    pub fn state_of(&self, server: &str) -> SourceState {
        match self.source(server) {
            Ok(Some(source)) if source.enabled => SourceState::Enabled {
                auth_mode: source.auth_mode, default_policy: source.default_policy,
            },
            Ok(Some(_)) => SourceState::Disabled,
            Ok(None) | Err(_) => SourceState::NotRegistered,
        }
    }

    /// Check state and approval in one read transaction. Gate callers should
    /// use this method, so an enabled name alone never authorizes a definition.
    pub fn state_for_fingerprint(&self, server: &str, fingerprint: &str) -> SourceState {
        self.checked_state(server, fingerprint).unwrap_or(SourceState::NotRegistered)
    }

    pub fn fingerprint_ok(&self, server: &str, fingerprint: &str) -> bool {
        matches!(self.state_for_fingerprint(server, fingerprint), SourceState::Enabled { .. })
    }

    /// Administrative approval projection, independent of the enable switch.
    /// Runtime admission must continue to use fingerprint_ok/source_view.
    pub fn fingerprint_approved(&self, server: &str, fingerprint: &str) -> Result<bool, Unreadable> {
        if !fingerprint::is_valid(fingerprint) { return Err(unreadable("invalid fingerprint")); }
        let conn = self.reader()?;
        let approval: Option<(String, String)> = conn.query_row(
            "SELECT approved_at, approved_by FROM tool_fingerprints WHERE server=?1 AND fingerprint=?2",
            [server, fingerprint], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(unreadable)?;
        match approval {
            None => Ok(false),
            Some((at, by)) if valid_time(&at) && nonempty(&by) => Ok(true),
            _ => Err(unreadable("invalid approval")),
        }
    }

    fn checked_state(&self, server: &str, fingerprint: &str) -> Result<SourceState, Unreadable> {
        if !fingerprint::is_valid(fingerprint) { return Err(unreadable("invalid fingerprint")); }
        let mut conn = self.reader()?;
        let tx = conn.transaction().map_err(unreadable)?;
        let Some(source) = read_source(&tx, server)? else { return Ok(SourceState::NotRegistered); };
        if !source.enabled { return Ok(SourceState::Disabled); }
        let approval: Option<(String, String)> = tx.query_row(
            "SELECT approved_at, approved_by FROM tool_fingerprints WHERE server=?1 AND fingerprint=?2",
            [server, fingerprint], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(unreadable)?;
        match approval {
            Some((at, by)) if valid_time(&at) && nonempty(&by) => Ok(SourceState::Enabled {
                auth_mode: source.auth_mode, default_policy: source.default_policy,
            }),
            _ => Ok(SourceState::NotRegistered),
        }
    }
}

#[cfg(test)]
mod tests;
