//! WP3 — task-scoped, revocable capability grants (PORTICO, arXiv:2606.22504).
//!
//! ## What this is
//!
//! A *tool-name × task* grant ledger. An agent listed in
//! `agent.toml [capabilities] scoped_tools = [...]` loses the static right to
//! call those tools: each call is **denied unless the agent currently holds an
//! active grant** for that tool. A grant is minted by a human approval
//! (`capability_request` MCP tool) or atomically at a goal-loop kickoff, and is
//! **revoked when the task phase ends** (accept / reject / needs_human / cancel)
//! or when its hard TTL elapses — whichever comes first. This is the PORTICO
//! thesis applied at the v1.41 granularity: authorization does not outlive the
//! subgoal it was granted for.
//!
//! ## Relationship to [`crate::capability`]
//!
//! [`crate::capability`] (`CapabilityBroker`) is an earlier, **unwired**
//! bearer-handle design: a tool must present a `handle_id` at invoke time and
//! the check is keyed by an opaque epoch. That model does not fit the MCP
//! dispatch gate, where the LLM simply *names* a tool — there is no handle to
//! present. This module answers the question the dispatch gate actually asks:
//! *"does agent A currently hold an active grant for tool T?"* — keyed by
//! `(agent_id, tool)`, not by a bearer handle.
//!
//! The two modules share the `approvals.db` file (WAL → concurrent
//! connections) but own **different tables**: `crate::capability` owns
//! `capability_grants` (+ `capability_closed_scopes`); this module owns
//! `capability_task_grants`. They must never share a table name — the columns
//! are incompatible.
//!
//! ## Fail-closed conventions
//!
//! - A DB that will not open, a query error, or an unparseable `expires_at` all
//!   resolve to **no active grant** (deny). There is no retry-into-allow.
//! - Tool-name matching is **token-anchored** (base name before an optional
//!   `(` qualifier, case-insensitive) — never a substring test (project
//!   convention 2).
//! - `scoped_tools` / `grant_ttl_secs` parsing is fail-safe *empty / default*
//!   like the sibling `[capabilities]` parsers in [`crate::approval`]: the
//!   deny happens at the grant check, so a malformed toml must not brick the
//!   agent by making every tool look scoped.

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use tokio::sync::Mutex;
use tracing::{info, warn};

// ── Constants ───────────────────────────────────────────────

/// Default grant TTL when the agent does not override it. 1 hour. A grant is a
/// backstop-bounded lease; the primary revocation is the task-phase-end sweep.
pub const DEFAULT_GRANT_TTL_SECS: i64 = 3600;

/// `granted_by` marker for a grant minted via the `capability_request` MCP tool.
pub const GRANTED_BY_REQUEST: &str = "capability_request";

/// `granted_by` marker for a grant minted atomically at goal-loop kickoff.
pub const GRANTED_BY_KICKOFF: &str = "kickoff_approval";

/// `revoke_reason` stamped by [`CapabilityGrantStore::expire_stale`].
pub const REVOKE_REASON_TTL: &str = "ttl_expired";

/// `revoke_reason` stamped when a task phase closes.
pub const REVOKE_REASON_PHASE_END: &str = "task_phase_end";

// ── Tool-name matching (token-anchored, never substring) ────

/// Base name of a tool entry: the part before an optional `(` qualifier,
/// trimmed. `Bash(git:*)` → `Bash`. Mirrors `CapabilitiesConfig::write_tools_allowed`.
fn tool_base(entry: &str) -> &str {
    entry.split('(').next().unwrap_or(entry).trim()
}

/// True when two tool names refer to the same tool (base name, case-insensitive).
pub fn tool_token_matches(a: &str, b: &str) -> bool {
    tool_base(a).eq_ignore_ascii_case(tool_base(b))
}

/// True when `tool` is present in `set`: the shared anchored matcher
/// (`tool_catalog::tool_entry_matches` — wildcard rules, server-aware), or
/// the historical case-insensitive base-name match.
pub fn set_contains_tool(set: &HashSet<String>, tool: &str) -> bool {
    set.iter()
        .any(|e| duduclaw_core::tool_catalog::tool_entry_matches(e, tool) || tool_token_matches(e, tool))
}

/// Purchase and deletion always need call-specific authority, including for
/// grants stored before this restriction was introduced. Normalize exactly
/// as the historical grant matcher does before checking the effect class.
pub fn standing_grant_allowed(tool: &str) -> bool {
    !matches!(
        duduclaw_core::effect_of(&tool_base(tool).to_ascii_lowercase()),
        duduclaw_core::ToolEffect::Purchase | duduclaw_core::ToolEffect::Delete
    )
}

// ── Grant row ───────────────────────────────────────────────

/// One row of `capability_task_grants`.
#[derive(Debug, Clone)]
pub struct GrantRow {
    pub id: String,
    pub agent_id: String,
    /// `None` ⇒ agent-level (session) grant — the fallback when the MCP layer
    /// cannot associate a current task.
    pub task_id: Option<String>,
    pub tool: String,
    pub granted_at: String,
    pub granted_by: String,
    pub expires_at: String,
    pub revoked_at: Option<String>,
    pub revoke_reason: Option<String>,
}

impl GrantRow {
    /// Parsed expiry instant. `None` (⇒ treated as expired, fail-closed) if the
    /// timestamp cannot be parsed.
    fn expires_at_dt(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.expires_at)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    }

    /// True when the row is a live, unrevoked, unexpired grant at `now`.
    fn is_active(&self, now: DateTime<Utc>) -> bool {
        if self.revoked_at.is_some() {
            return false;
        }
        match self.expires_at_dt() {
            Some(exp) => now < exp,
            None => false, // unparseable ⇒ fail closed (inactive)
        }
    }
}

fn row_to_grant(row: &rusqlite::Row) -> rusqlite::Result<GrantRow> {
    Ok(GrantRow {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        task_id: row.get(2)?,
        tool: row.get(3)?,
        granted_at: row.get(4)?,
        granted_by: row.get(5)?,
        expires_at: row.get(6)?,
        revoked_at: row.get(7)?,
        revoke_reason: row.get(8)?,
    })
}

// ── Schema (shared by async store + sync spawn helper) ──────

fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA busy_timeout=5000;

         CREATE TABLE IF NOT EXISTS capability_task_grants (
             id            TEXT PRIMARY KEY,
             agent_id      TEXT NOT NULL,
             task_id       TEXT,
             tool          TEXT NOT NULL,
             granted_at    TEXT NOT NULL,
             granted_by    TEXT NOT NULL,
             expires_at    TEXT NOT NULL,
             revoked_at    TEXT,
             revoke_reason TEXT
         );

         CREATE INDEX IF NOT EXISTS idx_captg_agent ON capability_task_grants(agent_id);
         CREATE INDEX IF NOT EXISTS idx_captg_task  ON capability_task_grants(task_id);",
    )
    .map_err(|e| format!("init capability_task_grants schema: {e}"))?;
    Ok(())
}

/// SELECT all not-yet-revoked grant rows for one agent. Shared by the async
/// store and the sync spawn helper so the query lives in one place. Expiry is
/// filtered in Rust (parses `expires_at`, fail-closed) rather than a lexical SQL
/// compare, so an offset-format quirk can never keep an expired grant alive.
fn select_nonrevoked_for_agent(conn: &Connection, agent_id: &str) -> Result<Vec<GrantRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, agent_id, task_id, tool, granted_at, granted_by,
                    expires_at, revoked_at, revoke_reason
             FROM capability_task_grants
             WHERE agent_id = ?1 AND revoked_at IS NULL",
        )
        .map_err(|e| format!("prepare select_nonrevoked: {e}"))?;
    let rows = stmt
        .query_map(params![agent_id], row_to_grant)
        .map_err(|e| format!("query select_nonrevoked: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("collect select_nonrevoked: {e}"))?;
    Ok(rows)
}

// ── Async store ─────────────────────────────────────────────

/// SQLite-backed store for task-scoped capability grants. Mirrors the
/// `ApprovalStore` / `CapabilityStore` idioms: `Mutex<Connection>`, WAL,
/// `busy_timeout`, self-healing schema, parameterized SQL only.
pub struct CapabilityGrantStore {
    conn: Mutex<crate::approval::PrivateConnection>,
}

impl CapabilityGrantStore {
    /// Open (or create) the store at `<home>/approvals.db` (shared file, own
    /// table). Fail-closed: any open error propagates so callers can deny.
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        #[cfg(not(windows))]
        let db_path = home_dir.join("approvals.db");
        #[cfg(not(windows))]
        let conn =
            Connection::open(&db_path).map_err(|e| format!("open capability grant store: {e}"))?;
        #[cfg(windows)]
        let (conn, _) = crate::approval::open_private_sqlite(home_dir,
            duduclaw_core::private_sqlite::APPROVALS_DB, "capability grant")?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn.into()),
        })
    }

    /// In-memory store for tests.
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open in-memory: {e}"))?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn.into()),
        })
    }

    /// Mint a grant. `task_id = None` records an agent-level (session) grant.
    /// A non-positive `ttl_seconds` falls back to [`DEFAULT_GRANT_TTL_SECS`]
    /// (a zero/negative TTL would silently expire immediately — a footgun).
    /// Returns the new grant id.
    pub async fn grant(
        &self,
        agent_id: &str,
        task_id: Option<&str>,
        tool: &str,
        granted_by: &str,
        ttl_seconds: i64,
    ) -> Result<String, String> {
        if !standing_grant_allowed(tool) {
            return Err("Purchase and Delete tools cannot receive standing grants".into());
        }
        let ttl = if ttl_seconds > 0 {
            ttl_seconds
        } else {
            DEFAULT_GRANT_TTL_SECS
        };
        let now = Utc::now();
        let id = uuid::Uuid::new_v4().to_string();
        let expires_at = (now + chrono::Duration::seconds(ttl)).to_rfc3339();
        {
            let conn = self.conn.lock().await;
            conn.execute(
                "INSERT INTO capability_task_grants
                    (id, agent_id, task_id, tool, granted_at, granted_by, expires_at,
                     revoked_at, revoke_reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL)",
                params![
                    id,
                    agent_id,
                    task_id,
                    tool,
                    now.to_rfc3339(),
                    granted_by,
                    expires_at,
                ],
            )
            .map_err(|e| format!("insert grant: {e}"))?;
        }
        info!(
            grant_id = %id,
            agent_id,
            task_id = task_id.unwrap_or("<agent-level>"),
            tool,
            granted_by,
            ttl_seconds = ttl,
            "capability grant minted (task-scoped)"
        );
        Ok(id)
    }

    /// All currently-active (unrevoked, unexpired) grants for an agent.
    /// Errors bubble up so the caller can fail closed.
    pub async fn active_grants(&self, agent_id: &str) -> Result<Vec<GrantRow>, String> {
        let now = Utc::now();
        let conn = self.conn.lock().await;
        let rows = select_nonrevoked_for_agent(&conn, agent_id)?;
        Ok(rows
            .into_iter()
            .filter(|r| r.is_active(now) && standing_grant_allowed(&r.tool))
            .collect())
    }

    /// True when the agent currently holds an active grant for `tool`.
    /// **Fail-closed:** any store/query error resolves to `false` (deny).
    /// Tool match is token-anchored, never substring.
    pub async fn has_active_grant(&self, agent_id: &str, tool: &str) -> bool {
        if !standing_grant_allowed(tool) {
            return false;
        }
        match self.active_grants(agent_id).await {
            Ok(rows) => rows.iter().any(|r| tool_token_matches(&r.tool, tool)),
            Err(e) => {
                warn!(agent_id, tool, error = %e, "capability grant lookup failed — denying (fail-closed)");
                false
            }
        }
    }

    /// Revoke every live grant bound to a task. Returns the number revoked.
    /// Idempotent (a second call revokes 0). Used at task-phase-end.
    pub async fn revoke_for_task(&self, task_id: &str, reason: &str) -> Result<u64, String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        let n = conn
            .execute(
                "UPDATE capability_task_grants
                 SET revoked_at = ?1, revoke_reason = ?2
                 WHERE task_id = ?3 AND revoked_at IS NULL",
                params![now, reason, task_id],
            )
            .map_err(|e| format!("revoke_for_task: {e}"))?;
        if n > 0 {
            info!(
                task_id,
                reason,
                revoked = n,
                "capability grants revoked (task phase end)"
            );
        }
        Ok(n as u64)
    }

    /// Sweep: stamp `revoked_at` on every unrevoked grant past its TTL (or with
    /// an unparseable expiry — fail-closed). Returns the number swept. Active
    /// lookups already exclude expired rows; this keeps the table tidy and
    /// makes expiry auditable. Housekeeping only — safe to call periodically.
    pub async fn expire_stale(&self) -> Result<u64, String> {
        let now = Utc::now();
        let now_s = now.to_rfc3339();
        let conn = self.conn.lock().await;
        // Collect unrevoked rows (any agent), decide expiry in Rust.
        let mut stmt = conn
            .prepare(
                "SELECT id, agent_id, task_id, tool, granted_at, granted_by,
                        expires_at, revoked_at, revoke_reason
                 FROM capability_task_grants
                 WHERE revoked_at IS NULL",
            )
            .map_err(|e| format!("prepare expire_stale: {e}"))?;
        let rows = stmt
            .query_map([], row_to_grant)
            .map_err(|e| format!("query expire_stale: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect expire_stale: {e}"))?;
        let mut swept = 0u64;
        for r in rows {
            if !r.is_active(now) {
                let n = conn
                    .execute(
                        "UPDATE capability_task_grants
                         SET revoked_at = ?1, revoke_reason = ?2
                         WHERE id = ?3 AND revoked_at IS NULL",
                        params![now_s, REVOKE_REASON_TTL, r.id],
                    )
                    .map_err(|e| format!("expire_stale update: {e}"))?;
                swept += n as u64;
            }
        }
        if swept > 0 {
            info!(count = swept, "capability grants expired by TTL");
        }
        Ok(swept)
    }
}

// ── agent.toml [capabilities] parsers ───────────────────────

/// Parse `agent.toml [capabilities] scoped_tools = [...]` — the third,
/// orthogonal tool list (alongside allowed/denied). Listed tools require an
/// active task-scoped grant to run.
///
/// **Fail-safe empty** (documented): a missing file/key or malformed toml
/// returns an empty set. The deny is enforced at the grant check; a malformed
/// toml must NOT make every tool look scoped and brick the agent. Mirrors the
/// `approval_required_tools` fail-safe.
/// Reads through the shared typed parse point ([`duduclaw_core::agent_toml`])
/// since the R2 schema unification — `[capabilities]` used to straddle both
/// schemas, with `computer_use`/`allowed_tools`/… typed and this key read
/// straight off the file. The fail-safe-empty behavior below is unchanged:
/// a missing file, a missing key, a wrong-typed value, and unparseable TOML
/// all still yield an empty set.
pub fn scoped_tools(agent_dir: &Path) -> HashSet<String> {
    duduclaw_core::agent_toml::load(agent_dir)
        .capabilities
        .scoped_tools
        .into_iter()
        .collect()
}

/// Parse `agent.toml [capabilities] grant_ttl_secs`. Absent / malformed / a
/// non-positive value all fall back to [`DEFAULT_GRANT_TTL_SECS`].
pub fn grant_ttl_secs(agent_dir: &Path) -> i64 {
    // The `> 0` filter stays here rather than moving into the schema: a
    // written `grant_ttl_secs = 0` has always meant "fall back to the
    // default", not "expire immediately", and collapsing that into a serde
    // default would quietly change which of the two a zero means.
    duduclaw_core::agent_toml::load(agent_dir)
        .capabilities
        .grant_ttl_secs
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_GRANT_TTL_SECS)
}

// ── Spawn-layer helper (sync, defense-in-depth) ─────────────

/// The tools an agent's spawned CLI should have added to `--disallowedTools`
/// because they are `scoped_tools` **without** an active grant. Both the bare
/// tool name and its `mcp__duduclaw__<name>` namespaced form are returned, so
/// the disallow matches whether the tool is a native CLI tool or a DuDuClaw MCP
/// tool (extra non-matching entries are harmless no-ops).
///
/// This is the *auxiliary* enforcement layer — the MCP dispatch gate is the
/// primary, complete-mediation choke point. It is a sync helper (opening a
/// fresh short-lived rusqlite connection) so it can be called from the sync
/// `prepare_claude_cmd` as well as the async PTY spawn path.
///
/// **Fail-closed:** if the grant store cannot be opened/queried, *every*
/// scoped tool is disallowed (all scoped, no grant honored). An empty
/// `scoped_tools` returns an empty vec with zero DB work (the common path).
pub fn scoped_disallow_for_agent_dir(agent_dir: &Path) -> Vec<String> {
    let scoped = scoped_tools(agent_dir);
    if scoped.is_empty() {
        return Vec::new(); // zero-overhead common path
    }
    // Derive home_dir + agent_id from `<home>/agents/<agent_id>`.
    let agent_id = agent_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let home_dir = agent_dir.parent().and_then(|p| p.parent());

    // Set of tools the agent currently has an active grant for. On ANY failure
    // → empty set (⇒ all scoped tools disallowed, fail-closed).
    let granted: HashSet<String> = match home_dir {
        Some(home) if !agent_id.is_empty() => {
            active_grant_tools_sync(home, agent_id).unwrap_or_default()
        }
        _ => HashSet::new(),
    };

    // RM-103 S3 (Daybreak round 2 #1): a team role member inherits the
    // employee's `scoped_tools` complete. A `--disallowedTools` entry cannot
    // carve the member's intrinsic (`team_handoff`) out of `*` / `team_*` /
    // `mcp__duduclaw__*`, so for a verified member such an entry is expanded
    // into every OTHER tool it covers (Claude built-ins and DuDuClaw MCP
    // tools) instead of being passed through or dropped.
    let member = crate::ephemeral::is_verified_role_member_dir(agent_dir);
    let mut out = Vec::new();
    for tool in scoped {
        let has_grant = granted.iter().any(|g| tool_token_matches(g, &tool));
        if has_grant {
            continue;
        }
        if member && scoped_entry_covers_intrinsic(&tool) {
            for covered in member_scoped_expansion(&tool) {
                if !granted.iter().any(|g| tool_token_matches(g, &covered)) {
                    if duduclaw_core::tool_effect::CLAUDE_CLI_BUILTIN_TOOLS.contains(&covered.as_str()) {
                        out.push(covered);
                    } else {
                        out.push(format!("mcp__duduclaw__{covered}"));
                        out.push(covered);
                    }
                }
            }
            continue;
        }
        out.push(format!("mcp__duduclaw__{tool}"));
        out.push(tool);
    }
    out.sort();
    out.dedup();
    out
}

/// Does the `scoped_tools` entry cover a team intrinsic
/// ([`crate::ephemeral::TEAM_INTRINSIC_TOOLS`]), bare or
/// `mcp__duduclaw__`-qualified, by the grant gate's own matcher?
fn scoped_entry_covers_intrinsic(entry: &str) -> bool {
    let set: HashSet<String> = std::iter::once(entry.to_string()).collect();
    crate::ephemeral::TEAM_INTRINSIC_TOOLS.iter().any(|tool| {
        set_contains_tool(&set, tool) || set_contains_tool(&set, &format!("mcp__duduclaw__{tool}"))
    })
}

/// Every Claude built-in and DuDuClaw MCP tool (bare names) the `scoped_tools`
/// entry covers, except the team intrinsics.
///
/// RM-103 S3 (round 3 #2): a server-qualified entry (`mcp__duduclaw__*`,
/// `mcp__duduclaw`, `mcp__x__foo`) names MCP tools only — as a raw
/// `--disallowedTools` entry it never reaches a Claude built-in — so it
/// expands into MCP tools only. `tool_entry_matches` reads a bare built-in
/// name (`Bash`) as a duduclaw tool, which would otherwise turn an inherited
/// `mcp__duduclaw__*` into a refusal of every built-in. Same prefix test as
/// `CapabilitiesConfig::native_tool_constraints`.
fn member_scoped_expansion(entry: &str) -> Vec<String> {
    let set: HashSet<String> = std::iter::once(entry.to_string()).collect();
    let server_qualified = tool_base(entry).starts_with("mcp__");
    let covers = |name: &str| {
        set_contains_tool(&set, name) || set_contains_tool(&set, &format!("mcp__duduclaw__{name}"))
    };
    let intrinsic = |name: &str| {
        crate::ephemeral::TEAM_INTRINSIC_TOOLS
            .iter()
            .any(|t| t.eq_ignore_ascii_case(name))
    };
    duduclaw_core::tool_effect::CLAUDE_CLI_BUILTIN_TOOLS
        .iter()
        .copied()
        .filter(|name| !server_qualified && set_contains_tool(&set, name))
        .chain(
            duduclaw_core::mcp_tool_defs::tools()
                .map(|def| def.name)
                .filter(|name| !intrinsic(*name) && covers(*name)),
        )
        .map(str::to_string)
        .collect()
}

/// Synchronous read of the set of tools an agent currently holds an active
/// grant for. Opens a fresh short-lived connection to the shared `approvals.db`
/// (WAL → coexists with the async store). Returns `Err` on any store failure so
/// the caller can fail closed.
fn active_grant_tools_sync(home_dir: &Path, agent_id: &str) -> Result<HashSet<String>, String> {
    #[cfg(not(windows))]
    let db_path = home_dir.join("approvals.db");
    #[cfg(not(windows))]
    let conn = Connection::open(&db_path)
        .map_err(|e| format!("open capability grant store (sync): {e}"))?;
    #[cfg(windows)]
    let (conn, _) = crate::approval::open_private_sqlite(home_dir,
        duduclaw_core::private_sqlite::APPROVALS_DB, "capability grant")?;
    // busy_timeout for the WAL-shared file; fail closed if it cannot be set.
    conn.busy_timeout(std::time::Duration::from_millis(5000))
        .map_err(|e| format!("set capability grant store busy timeout (sync): {e}"))?;
    init_schema(&conn)?;
    let now = Utc::now();
    let rows = select_nonrevoked_for_agent(&conn, agent_id)?;
    Ok(rows
        .into_iter()
        .filter(|r| r.is_active(now) && standing_grant_allowed(&r.tool))
        .map(|r| r.tool)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn purchase_and_delete_grants_cannot_be_created() {
        let store = CapabilityGrantStore::open_in_memory().unwrap();
        for tool in [
            "odoo_sale_confirm",
            "agent_remove",
            "shared_wiki_delete",
            "MCP__DUDUCLAW__DELETE_CRON_TASK",
            "cancel_reminder(*)",
        ] {
            assert!(store.grant("alice", None, tool, GRANTED_BY_REQUEST, 60).await.is_err());
        }
        let conn = store.conn.lock().await;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM capability_task_grants", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn purchase_and_delete_grants_are_filtered_without_migration() {
        let home = tempfile::tempdir().unwrap();
        let store = CapabilityGrantStore::open(home.path()).unwrap();
        for tool in [
            "odoo_sale_confirm",
            "agent_remove",
            "shared_wiki_delete",
            "MCP__DUDUCLAW__DELETE_CRON_TASK",
            "cancel_reminder(*)",
            "send_message",
        ] {
            // Seed historical rows directly: new restricted grants are refused.
            let conn = store.conn.lock().await;
            conn.execute(
                "INSERT INTO capability_task_grants
                 (id, agent_id, task_id, tool, granted_at, granted_by, expires_at)
                 VALUES (?1, 'alice', NULL, ?2, ?3, ?4, ?5)",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    tool,
                    Utc::now().to_rfc3339(),
                    GRANTED_BY_REQUEST,
                    (Utc::now() + chrono::Duration::seconds(60)).to_rfc3339(),
                ],
            ).unwrap();
        }
        let active = store.active_grants("alice").await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].tool, "send_message");
        assert!(store.has_active_grant("alice", "send_message").await);
        for tool in [
            "odoo_sale_confirm",
            "agent_remove",
            "shared_wiki_delete",
            "MCP__DUDUCLAW__DELETE_CRON_TASK",
            "cancel_reminder",
        ] {
            assert!(!store.has_active_grant("alice", tool).await, "{tool}");
        }
        assert_eq!(
            active_grant_tools_sync(home.path(), "alice").unwrap(),
            HashSet::from(["send_message".into()])
        );
        let conn = store.conn.lock().await;
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM capability_task_grants", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 6, "stored grants remain untouched");
    }

    fn store() -> CapabilityGrantStore {
        CapabilityGrantStore::open_in_memory().unwrap()
    }

    fn tmp_agent_dir() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("duduclaw-capgrant-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    // ── grant / active / has_active ─────────────────────────

    #[tokio::test(flavor = "current_thread")]
    async fn grant_then_has_active() {
        let s = store();
        s.grant(
            "agent-x",
            Some("task-1"),
            "send_message",
            GRANTED_BY_REQUEST,
            60,
        )
        .await
        .unwrap();
        assert!(s.has_active_grant("agent-x", "send_message").await);
        // A different tool is not granted.
        assert!(!s.has_active_grant("agent-x", "execute_program").await);
        // A different agent does not inherit the grant.
        assert!(!s.has_active_grant("agent-y", "send_message").await);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tool_match_is_token_anchored_not_substring() {
        let s = store();
        s.grant("a", Some("t"), "send", GRANTED_BY_REQUEST, 60)
            .await
            .unwrap();
        // "send" must NOT match "send_message" (substring would; token-anchored won't).
        assert!(!s.has_active_grant("a", "send_message").await);
        assert!(s.has_active_grant("a", "send").await);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn qualified_tool_matches_base_name() {
        let s = store();
        s.grant("a", Some("t"), "Bash", GRANTED_BY_REQUEST, 60)
            .await
            .unwrap();
        // A qualified query resolves to the base name.
        assert!(s.has_active_grant("a", "Bash(git:*)").await);
    }

    // ── TTL expiry ──────────────────────────────────────────

    #[tokio::test(flavor = "current_thread")]
    async fn grant_expires_by_ttl() {
        let s = store();
        // Insert an already-expired grant directly.
        {
            let conn = s.conn.lock().await;
            conn.execute(
                "INSERT INTO capability_task_grants
                    (id, agent_id, task_id, tool, granted_at, granted_by, expires_at, revoked_at, revoke_reason)
                 VALUES ('g1','agent-x','task-1','send_message', ?1, 'capability_request', ?2, NULL, NULL)",
                params![
                    (Utc::now() - chrono::Duration::seconds(600)).to_rfc3339(),
                    (Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
                ],
            )
            .unwrap();
        }
        // Expired ⇒ not active (fail-closed).
        assert!(!s.has_active_grant("agent-x", "send_message").await);
        // expire_stale stamps it revoked.
        assert_eq!(s.expire_stale().await.unwrap(), 1);
        let rows = {
            let conn = s.conn.lock().await;
            let mut stmt = conn
                .prepare("SELECT revoke_reason FROM capability_task_grants WHERE id='g1'")
                .unwrap();
            stmt.query_row([], |r| r.get::<_, Option<String>>(0))
                .unwrap()
        };
        assert_eq!(rows.as_deref(), Some(REVOKE_REASON_TTL));
        // Second sweep is a no-op.
        assert_eq!(s.expire_stale().await.unwrap(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unparseable_expiry_is_inactive() {
        let s = store();
        {
            let conn = s.conn.lock().await;
            conn.execute(
                "INSERT INTO capability_task_grants
                    (id, agent_id, task_id, tool, granted_at, granted_by, expires_at, revoked_at, revoke_reason)
                 VALUES ('g2','a','t','send_message', ?1, 'x', 'not-a-timestamp', NULL, NULL)",
                params![Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        assert!(!s.has_active_grant("a", "send_message").await);
    }

    // ── revoke_for_task ─────────────────────────────────────

    #[tokio::test(flavor = "current_thread")]
    async fn revoke_for_task_kills_grants() {
        let s = store();
        s.grant(
            "a",
            Some("task-1"),
            "send_message",
            GRANTED_BY_REQUEST,
            3600,
        )
        .await
        .unwrap();
        s.grant(
            "a",
            Some("task-1"),
            "execute_program",
            GRANTED_BY_REQUEST,
            3600,
        )
        .await
        .unwrap();
        s.grant(
            "a",
            Some("task-2"),
            "send_message",
            GRANTED_BY_REQUEST,
            3600,
        )
        .await
        .unwrap();
        assert!(s.has_active_grant("a", "send_message").await);

        let n = s
            .revoke_for_task("task-1", REVOKE_REASON_PHASE_END)
            .await
            .unwrap();
        assert_eq!(n, 2);
        // task-1's send_message is gone, but task-2 still holds one.
        assert!(s.has_active_grant("a", "send_message").await); // task-2 grant remains
        assert!(!s.has_active_grant("a", "execute_program").await);

        // Kill task-2 too.
        assert_eq!(
            s.revoke_for_task("task-2", REVOKE_REASON_PHASE_END)
                .await
                .unwrap(),
            1
        );
        assert!(!s.has_active_grant("a", "send_message").await);
        // Idempotent.
        assert_eq!(
            s.revoke_for_task("task-1", REVOKE_REASON_PHASE_END)
                .await
                .unwrap(),
            0
        );
    }

    // ── fail-closed: unreadable store ───────────────────────

    #[test]
    fn grant_store_unreadable_denies_via_sync_helper() {
        // Point at a home whose approvals.db path is actually a directory →
        // Connection::open fails → the sync helper returns Err → scoped_disallow
        // treats every scoped tool as ungranted (disallowed).
        let dir = tmp_agent_dir();
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\nscoped_tools = [\"send_message\"]\n",
        )
        .unwrap();
        // Make <home>/approvals.db a directory so open() fails.
        let home = dir.parent().unwrap();
        let bad_db = duduclaw_core::private_sqlite::approvals_db_path(home);
        // Only create the blocker if it doesn't already exist as a file.
        if !bad_db.exists() {
            crate::fs_safe::sqlite::ensure_private_directory_for_tests(home);
            std::fs::create_dir_all(&bad_db).unwrap();
        }
        let disallow = scoped_disallow_for_agent_dir(&dir);
        // Fail-closed: the scoped tool is disallowed (both forms present).
        assert!(disallow.contains(&"send_message".to_string()));
        assert!(disallow.contains(&"mcp__duduclaw__send_message".to_string()));
        let _ = std::fs::remove_dir_all(home.join(dir.file_name().unwrap()));
        let _ = std::fs::remove_dir_all(&bad_db);
    }

    /// RM-103 S3 (Daybreak round 2 #1): a verified role member's inherited
    /// wildcard `scoped_tools` entry is expanded for `--disallowedTools`
    /// into every covered tool except the intrinsic — never passed through
    /// (it would block `team_handoff`) and never dropped (it would unscope
    /// everything else). A non-member keeps the raw entry.
    #[test]
    fn spawn_disallow_expands_a_role_members_intrinsic_covering_wildcard() {
        let home = tempfile::tempdir().unwrap();
        let dir = home
            .path()
            .join("agents")
            .join(crate::ephemeral::EPHEMERAL_DIR_NAME)
            .join("eph-boss-r1-executor-ab12cd");
        std::fs::create_dir_all(&dir).unwrap();
        let member_toml = |scoped: &str| {
            format!(
                "[agent]\nname = \"eph-boss-r1-executor-ab12cd\"\n\
                 [team_member]\nrole = \"executor\"\ntask_id = \"t\"\nround = 1\nparent = \"boss\"\n\
                 [capabilities]\nscoped_tools = [{scoped}]\n"
            )
        };
        std::fs::write(
            dir.join("ephemeral.toml"),
            "parent = \"boss\"\ntier = \"standard\"\n\
             created_at = \"2026-11-08T00:00:00Z\"\nexpires_at = \"2099-01-01T00:00:00Z\"\n",
        )
        .unwrap();
        for scoped in ["\"*\"", "\"mcp__duduclaw__*\"", "\"team_*\"", "\"team_handoff\", \"memory_search\""] {
            std::fs::write(dir.join("agent.toml"), member_toml(scoped)).unwrap();
            assert!(crate::ephemeral::is_verified_role_member_dir(&dir));
            let d = scoped_disallow_for_agent_dir(&dir);
            for forbidden in ["team_handoff", "mcp__duduclaw__team_handoff", "*", "mcp__duduclaw__*", "team_*"] {
                assert!(!d.contains(&forbidden.to_string()), "{scoped}: {forbidden} in {d:?}");
            }
            if scoped != "\"team_*\"" {
                assert!(d.contains(&"mcp__duduclaw__memory_search".to_string()), "{scoped}: {d:?}");
            }
            if scoped == "\"*\"" {
                assert!(d.contains(&"Bash".to_string()), "{d:?}");
                assert!(d.contains(&"Write".to_string()), "{d:?}");
            }
        }

        // Round 3 #2: a server-qualified entry names MCP tools only — it is
        // never read as covering the Claude built-ins.
        for scoped in ["\"mcp__duduclaw__*\"", "\"mcp__duduclaw\"", "\"mcp__duduclaw__team_*\""] {
            std::fs::write(dir.join("agent.toml"), member_toml(scoped)).unwrap();
            let d = scoped_disallow_for_agent_dir(&dir);
            for builtin in duduclaw_core::tool_effect::CLAUDE_CLI_BUILTIN_TOOLS {
                assert!(!d.contains(&builtin.to_string()), "{scoped}: built-in {builtin} in {d:?}");
            }
            assert!(!d.contains(&"mcp__duduclaw__team_handoff".to_string()), "{scoped}: {d:?}");
            if scoped != "\"mcp__duduclaw__team_*\"" {
                assert!(d.contains(&"mcp__duduclaw__memory_search".to_string()), "{scoped}: {d:?}");
            }
        }

        // Not a verified member: the wildcard passes through unchanged.
        std::fs::write(
            dir.join("agent.toml"),
            member_toml("\"*\"").replace("[team_member]", "[not_a_member]"),
        )
        .unwrap();
        assert!(!crate::ephemeral::is_verified_role_member_dir(&dir));
        assert!(scoped_disallow_for_agent_dir(&dir).contains(&"*".to_string()));
    }

    // ── scoped_tools parser ─────────────────────────────────

    #[test]
    fn scoped_tools_parse_present_absent_malformed() {
        let dir = tmp_agent_dir();
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\nscoped_tools = [\"send_message\", \"execute_program\"]\n",
        )
        .unwrap();
        let set = scoped_tools(&dir);
        assert!(set.contains("send_message"));
        assert!(set.contains("execute_program"));
        assert!(set_contains_tool(&set, "send_message"));
        assert!(!set_contains_tool(&set, "memory_search"));
        std::fs::remove_dir_all(&dir).unwrap();

        // Absent key → empty.
        let dir2 = tmp_agent_dir();
        std::fs::write(
            dir2.join("agent.toml"),
            "[capabilities]\nallowed_tools = []\n",
        )
        .unwrap();
        assert!(scoped_tools(&dir2).is_empty());
        std::fs::remove_dir_all(&dir2).unwrap();

        // Malformed → empty (fail-safe, never panic).
        let dir3 = tmp_agent_dir();
        std::fs::write(dir3.join("agent.toml"), "not = valid [[[").unwrap();
        assert!(scoped_tools(&dir3).is_empty());
        std::fs::remove_dir_all(&dir3).unwrap();

        // Missing file → empty.
        let dir4 = tmp_agent_dir();
        std::fs::remove_dir_all(&dir4).unwrap();
        assert!(scoped_tools(&dir4).is_empty());
    }

    #[test]
    fn grant_ttl_secs_parse() {
        let dir = tmp_agent_dir();
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\ngrant_ttl_secs = 120\n",
        )
        .unwrap();
        assert_eq!(grant_ttl_secs(&dir), 120);
        std::fs::remove_dir_all(&dir).unwrap();

        // Non-positive / absent → default.
        let dir2 = tmp_agent_dir();
        std::fs::write(
            dir2.join("agent.toml"),
            "[capabilities]\ngrant_ttl_secs = 0\n",
        )
        .unwrap();
        assert_eq!(grant_ttl_secs(&dir2), DEFAULT_GRANT_TTL_SECS);
        std::fs::remove_dir_all(&dir2).unwrap();

        let dir3 = tmp_agent_dir();
        std::fs::write(dir3.join("agent.toml"), "[capabilities]\n").unwrap();
        assert_eq!(grant_ttl_secs(&dir3), DEFAULT_GRANT_TTL_SECS);
        std::fs::remove_dir_all(&dir3).unwrap();
    }

    // ── R5 default-direction locks ──────────────────────────
    //
    // These two keys moved from a raw `toml::Value` walk onto the typed
    // `[capabilities]` section. Their missing-key directions are deliberately
    // NOT the fail-closed choice a fresh design would pick, and that is
    // historical fact preserved on purpose:
    //
    //   scoped_tools  absent ⇒ EMPTY (nothing is scoped) — fail-*safe*, not
    //                 fail-closed. Defaulting to "everything is scoped" would
    //                 brick an agent whose config failed to parse, which is a
    //                 worse outcome than the grant check it bypasses; the real
    //                 deny lives at the grant check itself.
    //   grant_ttl_secs absent OR 0 OR negative ⇒ DEFAULT_GRANT_TTL_SECS. Zero
    //                 means "use the default", never "expire immediately".
    //
    // Changing either direction must be a deliberate decision with its own
    // reasoning — not a side effect of touching this file.

    #[test]
    fn default_direction_scoped_tools_absent_is_empty_not_everything() {
        for body in [
            "",                                    // no sections at all
            "[agent]\nname = \"a\"\n",             // no [capabilities]
            "[capabilities]\n",                    // section, no key
            "[capabilities]\nscoped_tools = []\n", // explicit empty
        ] {
            let dir = tmp_agent_dir();
            std::fs::write(dir.join("agent.toml"), body).unwrap();
            assert!(
                scoped_tools(&dir).is_empty(),
                "scoped_tools must stay fail-safe empty for: {body:?}"
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }

        // Missing file entirely — same direction.
        let dir = tmp_agent_dir();
        assert!(scoped_tools(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_direction_scoped_tools_survives_wrong_types() {
        // The old `.and_then(|t| t.as_array())` ignored a non-array, and
        // `filter_map(as_str)` dropped non-string elements without failing.
        // Typing the section must not turn either into a hard parse error.
        let dir = tmp_agent_dir();
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\nscoped_tools = \"send_message\"\n",
        )
        .unwrap();
        assert!(
            scoped_tools(&dir).is_empty(),
            "non-array ⇒ empty, not error"
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let dir2 = tmp_agent_dir();
        std::fs::write(
            dir2.join("agent.toml"),
            "[capabilities]\nscoped_tools = [\"a\", 7, \"b\"]\n",
        )
        .unwrap();
        let set = scoped_tools(&dir2);
        assert_eq!(set.len(), 2, "non-string elements are dropped, not fatal");
        assert!(set.contains("a") && set.contains("b"));
        std::fs::remove_dir_all(&dir2).unwrap();
    }

    #[test]
    fn default_direction_grant_ttl_zero_means_default_not_immediate() {
        for (body, why) in [
            ("[capabilities]\ngrant_ttl_secs = 0\n", "0 ⇒ default"),
            (
                "[capabilities]\ngrant_ttl_secs = -5\n",
                "negative ⇒ default",
            ),
            (
                "[capabilities]\ngrant_ttl_secs = \"600\"\n",
                "wrong type ⇒ default",
            ),
            ("", "absent ⇒ default"),
        ] {
            let dir = tmp_agent_dir();
            std::fs::write(dir.join("agent.toml"), body).unwrap();
            assert_eq!(grant_ttl_secs(&dir), DEFAULT_GRANT_TTL_SECS, "{why}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn default_direction_capability_keys_coexist_with_typed_siblings() {
        // The point of the unification: `scoped_tools` (formerly untyped) and
        // `os_native` (already typed) now come out of ONE parse of ONE
        // section. Before, a file could satisfy one reader and not the other.
        let dir = tmp_agent_dir();
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\nos_native = true\nscoped_tools = [\"x\"]\ngrant_ttl_secs = 90\n",
        )
        .unwrap();
        let sections = duduclaw_core::agent_toml::load(&dir);
        assert!(sections.capabilities.os_native);
        assert_eq!(sections.capabilities.scoped_tools, vec!["x".to_string()]);
        assert!(scoped_tools(&dir).contains("x"));
        assert_eq!(grant_ttl_secs(&dir), 90);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ── spawn-layer disallow synthesis ──────────────────────

    #[test]
    fn non_scoped_agent_has_empty_disallow() {
        // No scoped_tools → zero-overhead empty (byte-identical to legacy).
        let dir = tmp_agent_dir();
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\nallowed_tools = []\n",
        )
        .unwrap();
        assert!(scoped_disallow_for_agent_dir(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn spawn_disallow_reflects_active_grant() {
        // Build a real <home>/agents/<id> layout so the sync helper can derive
        // home + agent_id and read the shared approvals.db.
        let home = std::env::temp_dir().join(format!("duduclaw-caphome-{}", uuid::Uuid::new_v4()));
        let agent_id = "agent-z";
        let agent_dir = home.join("agents").join(agent_id);
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("agent.toml"),
            "[capabilities]\nscoped_tools = [\"send_message\", \"execute_program\"]\n",
        )
        .unwrap();

        // No grants yet → both scoped tools disallowed (bare + namespaced).
        let d0 = scoped_disallow_for_agent_dir(&agent_dir);
        assert!(d0.contains(&"send_message".to_string()));
        assert!(d0.contains(&"mcp__duduclaw__send_message".to_string()));
        assert!(d0.contains(&"execute_program".to_string()));

        // Grant send_message via the on-disk store (same approvals.db).
        let s = CapabilityGrantStore::open(&home).unwrap();
        s.grant(
            agent_id,
            Some("task-1"),
            "send_message",
            GRANTED_BY_REQUEST,
            3600,
        )
        .await
        .unwrap();

        let d1 = scoped_disallow_for_agent_dir(&agent_dir);
        // Granted tool drops out of the disallow list; ungranted stays.
        assert!(!d1.contains(&"send_message".to_string()));
        assert!(!d1.contains(&"mcp__duduclaw__send_message".to_string()));
        assert!(d1.contains(&"execute_program".to_string()));

        // Close the store before cleanup — Windows locks approvals.db while a
        // connection is open (remove_dir_all fails with error 32), and temp-dir
        // cleanup is best-effort anyway.
        drop(s);
        let _ = std::fs::remove_dir_all(&home);
    }
}
