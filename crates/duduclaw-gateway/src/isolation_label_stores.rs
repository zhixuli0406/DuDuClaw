//! Label-keyed state outside `agents/<label>` (native Linux isolation v1.81,
//! F6 design r5 §3.3, §3.6, §3.10 step 7, §3.12; task F6h: H4, H5, R7, S7,
//! S9, S10).
//!
//! - [`LABEL_KEYED_STORES`]: the one registry (S9). Tombstone marks and
//!   strips, purge, re-key and the label-free check iterate it, never a
//!   hand-written list. Each entry has `count_under`, an idempotent `rekey`
//!   and `purge`.
//! - The writer gate ([`check_label_writable`] and its store adapters):
//!   memory, sessions, tasks and cron writes for a tombstoned or quarantined
//!   label are refused; an unreadable lifecycle index refuses (fail closed).
//!   Active only in protected mode ([`protected_active`]); elsewhere every
//!   adapter returns `Ok` before any I/O.
//! - [`tombstone_effects`]: §3.2 step 4 (S9): global routes to the label are
//!   stripped into `stripped`, label-keyed work is paused, store marks are
//!   recorded in the quarantine row. Website grants and `reports_to` edges
//!   are held for a same-id restore (`stripped.restore`, never deleted);
//!   `isolation_label_restore` re-applies them (F6c) or purges them (F6i).
//! - [`channel_bot_allowed`]: a protected employee's own bot starts only with
//!   a live lifecycle and an active catalog channel route (H5, A11); a bot
//!   already running is stopped by the tombstone (`isolation_label_bots`).
//! - [`check_label_not_quarantined`]: `LABEL_QUARANTINED` (R7) for staging,
//!   approving or applying an Employee proposal on a held label.
//!
//! Labels and keys are compared by exact equality only, never by substring.
//! `[channels.*]` and `[capabilities] db_sources` live inside the employee
//! tree and are stripped by the F6a tombstone ([`IN_TREE_STRIPPED`]).
//! Everything here is blocking (SQLite, filesystem) except the async bot
//! gate wrapper.
use std::path::Path;

use duduclaw_isolation::ids::EmployeeId;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Map, Value};

use crate::fs_safe::sqlite::Access;

/// R7 refusal shown to the admin (proposal) or returned to a writer.
pub(crate) const LABEL_QUARANTINED: &str = "此員工代號仍保留給已註銷的員工：在該員工的資料清除或由新員工接手之前，\
    不能用於新的員工，也不能再寫入資料。";
/// The lifecycle index or a store could not be read: refused (fail closed).
pub(crate) const LABEL_STATE_UNAVAILABLE: &str = "無法確認這個員工代號目前的狀態，已拒絕操作。";
const NOT_LIVE: &str = "這位員工已停用，不能再寫入資料。";

/// Quarantine states that no longer hold the label (S7). A `purging` row
/// purged from `adopted` is closed too ([`label_hold`], F6 b3 N1).
pub(crate) const CLOSED_STATES: [&str; 3] = ["purged", "adopted", "restored"];
/// Label-keyed grants inside the tree, stripped by the F6a tombstone (H5).
pub(crate) const IN_TREE_STRIPPED: [&str; 2] = ["agent.toml [channels.*]", "agent.toml [capabilities] db_sources"];
/// §3.3 global routes this build does not yet model (listed in `stripped`).
pub(crate) const DEFERRED_ROUTES: [&str; 3] = ["webhook_automation_routes", "global_heartbeat_definitions",
    "channel_settings_agent_keys"];
/// Fence group written by [`tombstone_effects`] (H2 grouping).
pub(crate) const STORE_FENCE_GROUP: &str = "stores:";

const APPLY_DIR: &str = "migration-authority";
const APPLY_DB: &str = "apply.db";
/// Column names that hold an agent label in the SQLite stores. Discovery is
/// by exact column name over every table, so a table added later is covered
/// without editing this module.
/// `owner_agent_id`: tasks.db `responsibilities` (P2-A).
pub(crate) const AGENT_COLUMNS: [&str; 6] = ["agent_id", "assigned_to", "owner_agent_id", "agent", "agent_name", "agent_label"];

/// Database-local label columns and write rules, shared by lifecycle and triggers.
fn sqlite_gate_rules(db: &Connection) -> duduclaw_memory::label_gate::GateRules<'static> {
    use duduclaw_memory::label_gate::GateRules;
    if db.path().and_then(|path| Path::new(path).file_name()).is_some_and(|file| file == "sessions.db") {
        return GateRules {
            table_labels: &[("member_notifications", "source_agent")],
            // The producer can still revoke a reminder on a held label.
            close_once: &[("member_notifications", "canceled_at")],
            ..GateRules::default()
        };
    }
    GateRules::default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreError {
    /// The store exists but could not be read or written. Never zero.
    Unavailable,
}

/// Why a write, a bot start or a proposal on a label is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GateRefusal {
    /// A quarantine row on the label is not closed (S7), or a purged label
    /// still holds state (S10).
    Quarantined,
    /// The confirmed row of the label is disabled.
    NotLive,
    /// The lifecycle index or a store could not be read.
    Unavailable,
}

impl GateRefusal {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Quarantined => LABEL_QUARANTINED,
            Self::NotLive => NOT_LIVE,
            Self::Unavailable => LABEL_STATE_UNAVAILABLE,
        }
    }
}

// ── Protected mode ──────────────────────────────────────────────────────

/// Protected mode as the neighbouring isolation code detects it: SR5 round 3
/// N3, the durable latch ([`duduclaw_core::protected_mode::active`]: the
/// environment flag OR a host-owned durable fact) on a host where the
/// isolation architecture is installed (`runtime_readiness::isolation_active`).
/// Tests force it per thread through [`TEST_PROTECTED`].
pub(crate) fn protected_active() -> bool {
    #[cfg(test)]
    if let Some(forced) = TEST_PROTECTED.with(std::cell::Cell::get) { return forced; }
    crate::runtime_readiness::isolation_active()
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PROTECTED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

// ── What apply.db says about a label ────────────────────────────────────

/// The lifecycle index view of one label.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LabelHold {
    /// `Some(disabled)` when a confirmed row holds the label.
    pub(crate) confirmed: Option<bool>,
    /// Quarantine rows on the label that are not closed: `(hex, incarnation, seal)`.
    pub(crate) open_rows: Vec<(String, u32, String)>,
    /// Quarantine rows on the label in state `purged`.
    pub(crate) purged: usize,
    /// Quarantine rows on the label in any closed state (S7: `purged`,
    /// `adopted`, `restored`; and `purging` from `adopted`, N1).
    pub(crate) closed: usize,
}

fn open_apply(home: &Path, access: Access) -> Result<crate::fs_safe::sqlite::Connection, StoreError> {
    let db = crate::fs_safe::sqlite::open_existing(&home.join(APPLY_DIR), APPLY_DB, access)
        .map_err(|_| StoreError::Unavailable)?;
    db.busy_timeout(std::time::Duration::from_secs(5)).map_err(|_| StoreError::Unavailable)?;
    Ok(db)
}

fn table_exists(db: &Connection, table: &str) -> Result<bool, StoreError> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [table], |r| r.get(0))
        .map_err(|_| StoreError::Unavailable)
}

/// Read the label's hold. No apply.db (nothing was ever confirmed or
/// quarantined) is an empty hold; an unsafe, unreadable or future-schema
/// store, or a corrupt row, is `Unavailable`.
pub(crate) fn label_hold(home: &Path, label: &str) -> Result<LabelHold, StoreError> {
    match std::fs::symlink_metadata(home.join(APPLY_DIR).join(APPLY_DB)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(LabelHold::default()),
        Err(_) => return Err(StoreError::Unavailable),
        Ok(_) => {}
    }
    let db = open_apply(home, Access::ReadOnly)?;
    crate::isolation_quarantine::check_readable(&db).map_err(|_| StoreError::Unavailable)?;
    let mut hold = LabelHold::default();
    if table_exists(&db, "confirmed_employees")? {
        let encoded: Option<String> = db.query_row("SELECT receipt FROM confirmed_employees WHERE label=?1", [label],
            |r| r.get(0)).optional().map_err(|_| StoreError::Unavailable)?;
        if let Some(encoded) = encoded {
            let receipt: duduclaw_migration::allocation::Receipt =
                serde_json::from_str(&encoded).map_err(|_| StoreError::Unavailable)?;
            if receipt.label != label { return Err(StoreError::Unavailable); }
            hold.confirmed = Some(receipt.disabled);
        }
    }
    if table_exists(&db, "employee_quarantine")? {
        let journal = table_exists(&db, "employee_purge_journal")?;
        let mut query = db.prepare(
            "SELECT employee_hex,incarnation,seal FROM employee_quarantine WHERE label=?1 ORDER BY employee_hex,incarnation")
            .map_err(|_| StoreError::Unavailable)?;
        let rows = query.query_map([label], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))
            .map_err(|_| StoreError::Unavailable)?.collect::<Result<Vec<_>, _>>().map_err(|_| StoreError::Unavailable)?;
        for (hex, incarnation, seal) in rows {
            let incarnation = u32::try_from(incarnation).map_err(|_| StoreError::Unavailable)?;
            if seal == "purged" { hold.purged += 1; }
            let closed = CLOSED_STATES.contains(&seal.as_str())
                || (seal == "purging" && journal && purging_adopted(&db, &hex, incarnation)?);
            if closed { hold.closed += 1; } else { hold.open_rows.push((hex, incarnation, seal)); }
        }
    }
    Ok(hold)
}

/// SR5 item 3: the confirmed row of `label` as `(incarnation, disabled)`.
/// `None` = no apply.db / no confirmed row. A store without the
/// `incarnation` column reads 0 (F6m rule). Unsafe / unreadable store or a
/// corrupt receipt: `Unavailable`.
pub(crate) fn confirmed_incarnation(home: &Path, label: &str) -> Result<Option<(u32, bool)>, StoreError> {
    match std::fs::symlink_metadata(home.join(APPLY_DIR).join(APPLY_DB)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(StoreError::Unavailable),
        Ok(_) => {}
    }
    let db = open_apply(home, Access::ReadOnly)?;
    crate::isolation_quarantine::check_readable(&db).map_err(|_| StoreError::Unavailable)?;
    if !table_exists(&db, "confirmed_employees")? {
        return Ok(None);
    }
    let with_incarnation = crate::isolation_quarantine::has_incarnation(&db).map_err(|_| StoreError::Unavailable)?;
    let sql = if with_incarnation {
        "SELECT receipt,incarnation FROM confirmed_employees WHERE label=?1"
    } else {
        "SELECT receipt,0 FROM confirmed_employees WHERE label=?1"
    };
    let row: Option<(String, i64)> = db.query_row(sql, [label], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional().map_err(|_| StoreError::Unavailable)?;
    let Some((encoded, incarnation)) = row else { return Ok(None) };
    let receipt: duduclaw_migration::allocation::Receipt =
        serde_json::from_str(&encoded).map_err(|_| StoreError::Unavailable)?;
    if receipt.label != label { return Err(StoreError::Unavailable); }
    let incarnation = u32::try_from(incarnation).map_err(|_| StoreError::Unavailable)?;
    Ok(Some((incarnation, receipt.disabled)))
}

/// SR5 item 2: `(label, owner)` of every OPEN Personal quarantine row (not
/// `purged` / `adopted` / `restored`, nor `purging` from `adopted` — the same
/// closed rule as [`label_hold`]), oldest incarnation first so a later row
/// wins. The tombstone removes the users.db owner mirror while the sealed
/// data is kept for the retention window; `personal_visibility` adds these
/// owners so the Personal privacy rules hold until purge or adoption. No
/// apply.db: empty. Unsafe / unreadable / future-schema store or corrupt row:
/// `Unavailable` (callers refuse).
pub(crate) fn open_personal_owners(home: &Path) -> Result<Vec<(String, String)>, StoreError> {
    match std::fs::symlink_metadata(home.join(APPLY_DIR).join(APPLY_DB)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(StoreError::Unavailable),
        Ok(_) => {}
    }
    let db = open_apply(home, Access::ReadOnly)?;
    crate::isolation_quarantine::check_readable(&db).map_err(|_| StoreError::Unavailable)?;
    if !table_exists(&db, "employee_quarantine")? {
        return Ok(Vec::new());
    }
    let journal = table_exists(&db, "employee_purge_journal")?;
    let mut query = db.prepare(
        "SELECT employee_hex,incarnation,label,owner_user_id,seal FROM employee_quarantine
         WHERE kind='personal' ORDER BY incarnation,employee_hex")
        .map_err(|_| StoreError::Unavailable)?;
    let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?)))
        .map_err(|_| StoreError::Unavailable)?.collect::<Result<Vec<_>, _>>().map_err(|_| StoreError::Unavailable)?;
    let mut owners = Vec::new();
    for (hex, incarnation, label, owner, seal) in rows {
        let incarnation = u32::try_from(incarnation).map_err(|_| StoreError::Unavailable)?;
        let closed = CLOSED_STATES.contains(&seal.as_str())
            || (seal == "purging" && journal && purging_adopted(&db, &hex, incarnation)?);
        if closed { continue; }
        // The schema CHECK ties `personal` to a non-NULL owner; a blank one
        // is a corrupt row (fail closed).
        let owner = owner.filter(|owner| !owner.trim().is_empty()).ok_or(StoreError::Unavailable)?;
        owners.push((label, owner));
    }
    Ok(owners)
}

/// F6 b3 N1: a `purging` row whose purge journal records `prior_seal =
/// 'adopted'` stays closed. Its label already belongs to the live employee
/// that adopted it (the purge removes only the row's sealed remainder and
/// row-keyed stores, never the label's), so that employee keeps writing
/// while the purge runs and after a refused or incomplete one. The journal
/// is written in the same transaction that marks the row `purging`
/// (`isolation_purge::mark_started`); a `purging` row without a journal
/// stays open (fail closed). Purge and recovery still see the seal
/// `purging` (`check_purgeable`, `recover_purges` read the seal, not this).
fn purging_adopted(db: &Connection, hex: &str, incarnation: u32) -> Result<bool, StoreError> {
    let prior: Option<String> = db.query_row(
        "SELECT prior_seal FROM employee_purge_journal WHERE employee_hex=?1 AND incarnation=?2",
        params![hex, incarnation], |r| r.get(0)).optional().map_err(|_| StoreError::Unavailable)?;
    Ok(prior.as_deref() == Some("adopted"))
}

/// The key a label's rows are re-keyed under at adoption (§3.3, N1).
pub(crate) fn quarantine_key(employee: EmployeeId, incarnation: u32) -> String {
    format!("quarantine:{}-{incarnation}", hex::encode(employee.0))
}

// ── Writer gate (H4) ────────────────────────────────────────────────────

/// Memory namespaces are the label itself or `agent:<label>` (exact token).
fn subject_label(key: &str) -> &str { key.strip_prefix("agent:").unwrap_or(key) }

/// The writer gate for one label: refuses while a quarantine row on it is
/// open or its confirmed row is disabled; refuses when the lifecycle index
/// cannot be read. Outside protected mode: `Ok` without I/O.
pub(crate) fn check_label_writable(home: &Path, label: &str) -> Result<(), GateRefusal> {
    if !protected_active() { return Ok(()); }
    hold_allows_write(home, label)
}

/// SR5 round 3 N5: the refusal of a write-side member binding to `label`
/// (`users.bind_agent`, `users.create_members`, the offboarding transfer).
/// The auth crate's Personal guards read only the users.db owner mirror,
/// which the tombstone removes while the sealed data is retained; this reads
/// the lifecycle index: a quarantined label (open quarantine row), a
/// tombstoned one, or an unreadable index is refused before auth is called.
/// Protected mode only (`None` elsewhere, without I/O).
pub(crate) fn bind_refusal(home: &Path, label: &str) -> Option<&'static str> {
    check_label_writable(home, label).err().map(GateRefusal::message)
}

/// The writer gate's decision, without the protected-mode switch.
fn hold_allows_write(home: &Path, label: &str) -> Result<(), GateRefusal> {
    let hold = label_hold(home, subject_label(label)).map_err(|_| GateRefusal::Unavailable)?;
    if !hold.open_rows.is_empty() { return Err(GateRefusal::Quarantined); }
    if hold.confirmed == Some(true) { return Err(GateRefusal::NotLive); }
    Ok(())
}

/// Set once an isolated MCP dispatcher was created in this process
/// (F6fb2 item 5): from then on [`memory_write_gate`] is active regardless of
/// the protected-mode environment flag (dispatchers exist only for protected
/// runs, so failing closed costs nothing there).
static ISOLATED_DISPATCHER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn mark_isolated_dispatcher() {
    ISOLATED_DISPATCHER.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn isolated_dispatcher_seen() -> bool { ISOLATED_DISPATCHER.load(std::sync::atomic::Ordering::SeqCst) }

/// F6fb item 2: the memory gate for an isolated MCP dispatcher
/// (`duduclaw-cli` `mcp_isolation.rs`), which opens the home's memory.db
/// itself; always active. F6fb2 item 5: that dispatcher runs inside the
/// gateway process (gateway uid, which reads apply.db), where the boot gate
/// [`memory_write_gate`] is installed first and stays — this one is used
/// only by a host without the gateway boot. An in-memory database is no
/// home store (nothing label-keyed persists): `Ok`.
pub(crate) fn isolated_process_write_gate(file: Option<&Path>, namespace: &str) -> Result<(), String> {
    let Some(file) = file else { return Ok(()) };
    let home = file.parent().ok_or_else(|| GateRefusal::Unavailable.message().to_owned())?;
    hold_allows_write(home, namespace).map_err(|refusal| refusal.message().to_owned())
}

/// The writer gate on a store connection: the home is the directory of the
/// connection's database file (protected stores are never in-memory, so an
/// unknown file refuses).
pub(crate) fn check_label_writable_at(db: &Connection, label: &str) -> Result<(), String> {
    if !protected_active() { return Ok(()); }
    let home = db.path().filter(|path| !path.is_empty()).and_then(|path| duduclaw_core::private_sqlite::database_home(Path::new(path)))
        .ok_or_else(|| GateRefusal::Unavailable.message().to_owned())?;
    check_label_writable(home, label).map_err(|refusal| refusal.message().to_owned())
}

/// Sessions writer gate for a message append: the session's agent decides.
/// An unknown session is left to the insert (it fails on its own).
pub(crate) fn check_session_writable(db: &Connection, session: &str) -> Result<(), String> {
    if !protected_active() { return Ok(()); }
    let agent: Option<String> = db.query_row("SELECT agent_id FROM sessions WHERE id=?1", [session], |r| r.get(0))
        .optional().map_err(|_| GateRefusal::Unavailable.message().to_owned())?;
    match agent { Some(agent) => check_label_writable_at(db, &agent), None => Ok(()) }
}

/// The memory crate's gate ([`duduclaw_memory::install_label_write_gate`]).
pub(crate) fn memory_write_gate(file: Option<&Path>, namespace: &str) -> Result<(), String> {
    if !protected_active() && !isolated_dispatcher_seen() { return Ok(()); }
    let home = file.and_then(Path::parent).ok_or_else(|| GateRefusal::Unavailable.message().to_owned())?;
    hold_allows_write(home, namespace).map_err(|refusal| refusal.message().to_owned())
}

/// Install the memory gate once per process (gateway boot).
pub(crate) fn install_memory_gate() {
    let _ = duduclaw_memory::install_label_write_gate(memory_write_gate);
}

/// F6fb item 2: the writer gate on every write of one store connection
/// (`duduclaw_memory::label_gate::install_write_triggers`): INSERT carrying a
/// refused label aborts, a widening UPDATE of a refused label's row is
/// skipped (clearing to NULL still runs; DELETE is not gated). The
/// label columns are the registry's ([`AGENT_COLUMNS`]); child rows are gated
/// through the registered parent (sessions: `session_id → sessions.agent_id`).
/// The decision is [`memory_write_gate`] (home = the database file's
/// directory; `Ok` outside protected mode). Call once the schema exists.
pub(crate) fn install_store_gate(db: &Connection, store: &str) -> rusqlite::Result<usize> {
    use duduclaw_memory::label_gate::{install_write_triggers, ParentKey};
    let parent = LABEL_KEYED_STORES.iter().find(|entry| entry.name == store).and_then(|entry| match &entry.backend {
        Backend::Sqlite { parent: Some(parent) } =>
            Some(ParentKey { table: parent.table, id: parent.id, label: parent.label, child: parent.child }),
        _ => None,
    });
    install_write_triggers(db, memory_write_gate, &AGENT_COLUMNS, parent, sqlite_gate_rules(db))
}

// ── Registry (S9) ───────────────────────────────────────────────────────

/// What the tombstone does with a store (§3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TombstoneAction {
    /// Covered by the quarantine digest (`org:<label>`, H4); left in place.
    Digest,
    /// Writer gate; marks recorded.
    Gate,
    /// Writer gate, marks recorded, and the label's work paused (`enabled = 0`).
    Pause,
    /// Stripped, names kept in `stripped` (S9); a store with a `hold` keeps
    /// its exact entries for a restore (`stripped.restore`).
    Strip,
    /// The users.db principal side (member bindings, Personal mirror): removed
    /// by the tombstone's own users.db step (§3.2 step 5, members kept in the
    /// principal snapshot), never re-keyed or carried (a new id writes its
    /// own at apply). Registered so the S10 positive zero count covers it.
    Principal,
}

/// Purge removes these child rows first: rows of `parent` whose `label`
/// column is the label are referenced by `child` columns in other tables.
pub(crate) struct Parent {
    pub(crate) table: &'static str,
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) child: &'static str,
}

pub(crate) enum Backend {
    /// A home SQLite database; the label columns are discovered by name
    /// ([`AGENT_COLUMNS`]) in every table or by exact database/table/column.
    Sqlite { parent: Option<Parent> },
    /// A config map: `count` and `detach` (strip / remove / re-root), used by
    /// purge. `hold` (when present) is the tombstone and re-key form: it
    /// detaches the label but keeps what a restore needs under the row key
    /// (`isolation_label_restore`); without it re-key also detaches.
    Config {
        count: fn(&Path, &str) -> Result<u64, StoreError>,
        detach: fn(&Path, &str) -> Result<Vec<String>, StoreError>,
        hold: Option<crate::isolation_label_restore::HoldFn>,
    },
}

pub(crate) struct LabelStore {
    pub(crate) name: &'static str,
    /// Home-relative file holding the store.
    pub(crate) source: &'static str,
    pub(crate) action: TombstoneAction,
    pub(crate) backend: Backend,
}

/// Every store keyed by an agent label outside the employee tree (§3.3).
pub(crate) static LABEL_KEYED_STORES: &[LabelStore] = &[
    LabelStore { name: "org_entry", source: "org.toml", action: TombstoneAction::Digest,
        backend: Backend::Config { count: org_entry_count, detach: org_entry_remove, hold: None } },
    LabelStore { name: "memory", source: "memory.db", action: TombstoneAction::Gate,
        backend: Backend::Sqlite { parent: None } },
    LabelStore { name: "sessions", source: "sessions.db", action: TombstoneAction::Gate,
        backend: Backend::Sqlite { parent: Some(Parent { table: "sessions", id: "id", label: "agent_id", child: "session_id" }) } },
    LabelStore { name: "tasks", source: "tasks.db", action: TombstoneAction::Gate,
        backend: Backend::Sqlite { parent: Some(Parent { table: "tasks", id: "id", label: "assigned_to", child: "task_id" }) } },
    LabelStore { name: "cron", source: "cron_tasks.db", action: TombstoneAction::Pause,
        backend: Backend::Sqlite { parent: Some(Parent { table: "cron_tasks", id: "id", label: "agent_id", child: "cron_id" }) } },
    LabelStore { name: "website_credentials", source: "secrets/website_credentials.enc", action: TombstoneAction::Strip,
        backend: Backend::Config { count: website_count, detach: crate::isolation_label_restore::website_purge,
            hold: Some(crate::isolation_label_restore::website_hold) } },
    LabelStore { name: "channel_routes", source: "agent_bindings.json", action: TombstoneAction::Strip,
        backend: Backend::Config { count: channel_route_count, detach: channel_route_strip, hold: None } },
    LabelStore { name: "delegation_targets", source: "org.toml", action: TombstoneAction::Strip,
        backend: Backend::Config { count: delegation_count, detach: delegation_reroot,
            hold: Some(crate::isolation_label_restore::delegation_hold) } },
    // F6fb: users.db `user_agent_bindings` (and the Personal mirror) of the
    // label. A binding left by a failed tombstone step 5 or a half-rolled-back
    // Shared adoption would otherwise be inherited by the next employee on
    // the label (or make its `bind_members` fail).
    LabelStore { name: "member_bindings", source: "users.db", action: TombstoneAction::Principal,
        backend: Backend::Config { count: member_binding_count, detach: member_binding_purge, hold: None } },
];

impl LabelStore {
    /// Rows or entries under `label`. A missing store is a positive 0; an
    /// unreadable one is `Err` (never zero, S10).
    pub(crate) fn count_under(&self, home: &Path, label: &str) -> Result<u64, StoreError> {
        match &self.backend {
            Backend::Sqlite { .. } => sqlite::count(home, self.source, label),
            Backend::Config { count, .. } => count(home, label),
        }
    }

    /// The store mark under `label` (tombstone record, restore re-check):
    /// [`Self::count_under`] without the GDPR erasure record (F6 b3 N6,
    /// [`sqlite::count_marks`]).
    pub(crate) fn mark_under(&self, home: &Path, label: &str) -> Result<u64, StoreError> {
        match &self.backend {
            Backend::Sqlite { .. } => sqlite::count_marks(home, self.source, label),
            Backend::Config { count, .. } => count(home, label),
        }
    }

    /// Move everything under `old` to `new` (adoption, §3.10 step 5).
    /// Idempotent: a store already moved is a no-op (`Ok(0)`). Config maps
    /// with a `hold` keep `old`'s entries under `new` (website grants held
    /// for the row, purged with it); others detach `old` (pointing them at a
    /// new id is an explicit admin edit).
    pub(crate) fn rekey(&self, home: &Path, old: &str, new: &str) -> Result<u64, StoreError> {
        if old == new || old.is_empty() || new.is_empty() { return Err(StoreError::Unavailable); }
        // The principal side is never moved (the new id's own bindings may
        // already be on the label during an adoption's recovery); its count
        // gates the commit instead (S10).
        if self.action == TombstoneAction::Principal { return Ok(0); }
        match &self.backend {
            Backend::Sqlite { .. } => sqlite::rekey(home, self.source, old, new),
            Backend::Config { hold: Some(hold), .. } => {
                let held = hold(home, old, new)?;
                if !held.complete { return Err(StoreError::Unavailable); }
                Ok(held.names.len() as u64)
            }
            Backend::Config { detach, .. } => detach(home, old).map(|names| names.len() as u64),
        }
    }

    /// The tombstone form of a `Strip` store: `hold` under the row key when
    /// the store has one, else `detach` (names only).
    pub(crate) fn hold(&self, home: &Path, label: &str, key: &str) -> Result<crate::isolation_label_restore::Held, StoreError> {
        match &self.backend {
            Backend::Config { hold: Some(hold), .. } => hold(home, label, key),
            Backend::Config { detach, .. } => detach(home, label).map(crate::isolation_label_restore::Held::names_only),
            Backend::Sqlite { .. } => Err(StoreError::Unavailable),
        }
    }

    /// Remove everything under `label` (F6i purge, §3.8). Idempotent. Under a
    /// row key this also deletes the website grants held for that row (and
    /// a credential left with no grant) for good.
    pub(crate) fn purge(&self, home: &Path, label: &str) -> Result<u64, StoreError> {
        if label.is_empty() { return Err(StoreError::Unavailable); }
        match &self.backend {
            Backend::Sqlite { parent } => sqlite::purge(home, self.source, parent.as_ref(), label),
            Backend::Config { detach, .. } => detach(home, label).map(|names| names.len() as u64),
        }
    }
}

/// Per-store counts under `label` (diagnostics, store marks).
pub(crate) fn counts_under(home: &Path, label: &str) -> Vec<(&'static str, Result<u64, StoreError>)> {
    LABEL_KEYED_STORES.iter().map(|store| (store.name, store.count_under(home, label))).collect()
}

/// S10: the label holds nothing only with a **positive** zero count from
/// every registered store; an unreadable store is `Err`, never free.
pub(crate) fn label_free(home: &Path, label: &str) -> Result<bool, StoreError> {
    label_free_where(home, label, |_| true)
}

/// [`label_free`] over the stores `include` selects (every store is read;
/// an unreadable selected store is `Err`).
fn label_free_where(home: &Path, label: &str, include: impl Fn(&LabelStore) -> bool) -> Result<bool, StoreError> {
    let mut free = true;
    for store in LABEL_KEYED_STORES.iter().filter(|store| include(store)) {
        if store.count_under(home, label)? != 0 { free = false; }
    }
    Ok(free)
}

/// Re-key every registered store (adoption; F6g calls it before its commit
/// and in `adopting` recovery). Stops at the first failing store.
pub(crate) fn rekey_all(home: &Path, old: &str, new: &str) -> Result<Vec<(&'static str, u64)>, (&'static str, StoreError)> {
    LABEL_KEYED_STORES.iter().map(|store| store.rekey(home, old, new).map(|n| (store.name, n)).map_err(|e| (store.name, e)))
        .collect()
}

/// Purge every registered store (F6i). Stops at the first failing store.
pub(crate) fn purge_all(home: &Path, label: &str) -> Result<Vec<(&'static str, u64)>, (&'static str, StoreError)> {
    duduclaw_core::employee_incarnation::deleted(home, label)
        .map_err(|_| ("google_employee_incarnation", StoreError::Unavailable))?;
    LABEL_KEYED_STORES.iter().map(|store| store.purge(home, label).map(|n| (store.name, n)).map_err(|e| (store.name, e)))
        .collect()
}

// ── Config map stores ───────────────────────────────────────────────────

fn org_entry_count(home: &Path, label: &str) -> Result<u64, StoreError> {
    let store = duduclaw_core::org_store::load_for_write(home).map_err(|_| StoreError::Unavailable)?;
    Ok(u64::from(store.contains(label)))
}

fn org_entry_remove(home: &Path, label: &str) -> Result<Vec<String>, StoreError> {
    if org_entry_count(home, label)? == 0 { return Ok(Vec::new()); }
    duduclaw_core::org_store::with_org_lock(home, |guard| duduclaw_core::org_store::remove(guard, label))
        .map_err(|_| StoreError::Unavailable)
        .map(|removed| if removed { vec![format!("org:{label}")] } else { Vec::new() })
}

/// S9 "other employees' delegation targets": delegation follows the org
/// tree, so an employee whose `reports_to` is the label would be delegated
/// to by whoever later holds the label.
fn delegation_count(home: &Path, label: &str) -> Result<u64, StoreError> {
    let store = duduclaw_core::org_store::load_for_write(home).map_err(|_| StoreError::Unavailable)?;
    Ok(store.iter().filter(|(id, entry)| id.as_str() != label && entry.reports_to == label).count() as u64)
}

/// Re-root every employee reporting to the label (purge form: names only;
/// the tombstone uses `delegation_hold`, which also records the edges).
fn delegation_reroot(home: &Path, label: &str) -> Result<Vec<String>, StoreError> {
    let held = crate::isolation_label_restore::delegation_hold(home, label, "")?;
    if !held.complete { return Err(StoreError::Unavailable); }
    Ok(held.names)
}

/// Grants of the label, or grants held under a row key.
fn website_count(home: &Path, label: &str) -> Result<u64, StoreError> {
    crate::website_credentials::agent_grant_count(home, label).map_err(|_| StoreError::Unavailable)
}

fn channel_route_count(home: &Path, label: &str) -> Result<u64, StoreError> {
    crate::agent_binding::label_route_count(&home.join("agent_bindings.json"), label).map_err(|_| StoreError::Unavailable)
}

fn channel_route_strip(home: &Path, label: &str) -> Result<Vec<String>, StoreError> {
    crate::agent_binding::strip_label_routes(&home.join("agent_bindings.json"), label).map_err(|_| StoreError::Unavailable)
}

/// users.db member bindings plus the Personal mirror row of `label`. A
/// missing users.db is a positive 0; an unreadable one is `Err`.
fn member_binding_count(home: &Path, label: &str) -> Result<u64, StoreError> {
    let Some(db) = sqlite::open(home, "users.db", Access::ReadOnly)? else { return Ok(0) };
    let mut total = 0u64;
    for (table, column) in [("user_agent_bindings", "agent_name"), ("isolation_personal_agents", "agent_name")] {
        if !table_exists(&db, table)? { continue; }
        let rows: i64 = db.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1"), [label], |r| r.get(0))
            .map_err(|_| StoreError::Unavailable)?;
        total = total.saturating_add(u64::try_from(rows).map_err(|_| StoreError::Unavailable)?);
    }
    Ok(total)
}

/// Purge form (F6i, no live row holds the label): every Shared member
/// binding goes in one users.db transaction with an ACL bump
/// (`remove_shared_bindings_in_transaction`). A Personal mirror is never
/// removed here (only the lifecycle's own paths may, `db.rs` contract):
/// `Err`, so the label stays held until the tombstone's step 5 retry.
fn member_binding_purge(home: &Path, label: &str) -> Result<Vec<String>, StoreError> {
    // Lock order: seat admission -> authority writer lease -> users.db transaction.
    let admission = duduclaw_core::agent_seats::SeatAdmission::acquire(home).map_err(|_| StoreError::Unavailable)?;
    let _authority = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home)
        .write().map_err(|_| StoreError::Unavailable)?;
    if member_binding_count(home, label)? == 0 { return Ok(Vec::new()); }
    let before = duduclaw_core::agent_seats::seat_holders(admission.home()).map_err(|_| StoreError::Unavailable)?.len();
    let Some(mut db) = sqlite::open(home, "users.db", Access::ReadWrite)? else { return Ok(Vec::new()) };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| StoreError::Unavailable)?;
    let users: Vec<String> = {
        let mut query = tx.prepare("SELECT user_id FROM user_agent_bindings WHERE agent_name = ?1 ORDER BY user_id")
            .map_err(|_| StoreError::Unavailable)?;
        let users = query.query_map([label], |r| r.get::<_, String>(0)).map_err(|_| StoreError::Unavailable)?
            .collect::<Result<Vec<_>, _>>().map_err(|_| StoreError::Unavailable)?;
        users
    };
    duduclaw_auth::db::remove_shared_bindings_in_transaction(&tx, label).map_err(|_| StoreError::Unavailable)?;
    let after = duduclaw_core::agent_seats::seat_holders_in(admission.home(), &tx).map_err(|_| StoreError::Unavailable)?.len();
    if after > before { return Err(StoreError::Unavailable); }
    tx.commit().map_err(|_| StoreError::Unavailable)?;
    Ok(users.into_iter().map(|user| format!("binding:{user}")).collect())
}

// ── SQLite stores ───────────────────────────────────────────────────────

pub(crate) mod sqlite {
    //! Generic label-column operations over one home SQLite database.
    use super::{Parent, StoreError, AGENT_COLUMNS, sqlite_gate_rules};
    use crate::fs_safe::sqlite::Access;
    use rusqlite::{Connection, TransactionBehavior};
    use std::path::Path;

    fn quoted(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

    /// `None` when the store file does not exist (positive zero).
    pub(super) fn open(home: &Path, file: &str, access: Access) -> Result<Option<crate::fs_safe::sqlite::Connection>, StoreError> {
        match std::fs::symlink_metadata(home.join(file)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreError::Unavailable),
            Ok(_) => {}
        }
        let db = crate::fs_safe::sqlite::open_existing(home, file, access).map_err(|_| StoreError::Unavailable)?;
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(|_| StoreError::Unavailable)?;
        // Any read proves the file is a database (a non-database file errors here).
        db.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).map_err(|_| StoreError::Unavailable)?;
        Ok(Some(db))
    }

    fn tables(db: &Connection) -> Result<Vec<String>, StoreError> {
        let mut query = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .map_err(|_| StoreError::Unavailable)?;
        let names = query.query_map([], |r| r.get::<_, String>(0)).map_err(|_| StoreError::Unavailable)?
            .collect::<Result<Vec<_>, _>>().map_err(|_| StoreError::Unavailable);
        names
    }

    fn columns(db: &Connection, table: &str) -> Result<Vec<String>, StoreError> {
        let mut query = db.prepare("SELECT name FROM pragma_table_info(?1)").map_err(|_| StoreError::Unavailable)?;
        let names = query.query_map([table], |r| r.get::<_, String>(0)).map_err(|_| StoreError::Unavailable)?
            .collect::<Result<Vec<_>, _>>().map_err(|_| StoreError::Unavailable);
        names
    }

    /// Every registered `(table, column)` on this database.
    pub(crate) fn keyed_columns(db: &Connection) -> Result<Vec<(String, String)>, StoreError> {
        let rules = sqlite_gate_rules(db);
        let mut keyed = Vec::new();
        for table in tables(db)? {
            for column in columns(db, &table)? {
                if rules.is_label_column(&AGENT_COLUMNS, &table, &column) { keyed.push((table.clone(), column)); }
            }
        }
        Ok(keyed)
    }

    /// Every table (other than `except`) carrying a column named `column`.
    fn tables_with(db: &Connection, column: &str, except: &str) -> Result<Vec<String>, StoreError> {
        let mut found = Vec::new();
        for table in tables(db)? {
            if table != except && columns(db, &table)?.iter().any(|name| name == column) { found.push(table); }
        }
        Ok(found)
    }

    pub(crate) fn count(home: &Path, file: &str, label: &str) -> Result<u64, StoreError> {
        count_where(home, file, label, false)
    }

    /// `memories.source_event` of the GDPR erasure record (`duduclaw_memory::gdpr_erase`).
    pub(crate) const ERASURE_SOURCE: &str = "gdpr_erasure";

    /// F6 b3 N6: [`count`] for **store marks** only: the GDPR erasure record
    /// (a `memories` row with `source_event = 'gdpr_erasure'`, and its
    /// `memories_fts` row) is not counted, so writing it — the one insert the
    /// writer gate admits on a quarantined label (`label_gate::narrowing_write`)
    /// — does not turn a same-id restore into `STORES_CHANGED`. Rows the
    /// erasure deleted still change the marks (by design: the restored
    /// employee would not get back what it had). The S10 zero count
    /// ([`count`]) still counts the record: it is label-keyed state.
    pub(crate) fn count_marks(home: &Path, file: &str, label: &str) -> Result<u64, StoreError> {
        count_where(home, file, label, true)
    }

    fn count_where(home: &Path, file: &str, label: &str, marks: bool) -> Result<u64, StoreError> {
        let Some(db) = open(home, file, Access::ReadOnly)? else { return Ok(0) };
        let erasure = marks && columns(&db, "memories")?.iter().any(|column| column == "source_event")
            && columns(&db, "memories")?.iter().any(|column| column == "id");
        let fts_linked = erasure && columns(&db, "memories_fts")?.iter().any(|column| column == "memory_id");
        let mut total = 0u64;
        for (table, column) in keyed_columns(&db)? {
            let filter = match table.as_str() {
                "memories" if erasure => format!(" AND source_event IS NOT '{ERASURE_SOURCE}'"),
                "memories_fts" if fts_linked =>
                    format!(" AND memory_id NOT IN (SELECT id FROM memories WHERE source_event = '{ERASURE_SOURCE}')"),
                _ => String::new(),
            };
            let rows: i64 = db.query_row(&format!("SELECT COUNT(*) FROM {} WHERE {} = ?1{filter}", quoted(&table), quoted(&column)),
                [label], |r| r.get(0)).map_err(|_| StoreError::Unavailable)?;
            total = total.saturating_add(u64::try_from(rows).map_err(|_| StoreError::Unavailable)?);
        }
        Ok(total)
    }

    pub(crate) fn rekey(home: &Path, file: &str, old: &str, new: &str) -> Result<u64, StoreError> {
        let Some(mut db) = open(home, file, Access::ReadWrite)? else { return Ok(0) };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| StoreError::Unavailable)?;
        let mut moved = 0u64;
        for (table, column) in keyed_columns(&tx)? {
            let changed = tx.execute(&format!("UPDATE {} SET {col} = ?2 WHERE {col} = ?1", quoted(&table), col = quoted(&column)),
                [old, new]).map_err(|_| StoreError::Unavailable)?;
            moved += changed as u64;
        }
        tx.commit().map_err(|_| StoreError::Unavailable)?;
        Ok(moved)
    }

    /// F6fb2 item 4: full-text tables kept in step with a base table by key,
    /// `(fts, fts key, base, base key)`; the base table's label column decides.
    /// `key_facts_fts` has no label column (rowid-linked), so without this a
    /// purge left the label's fact text searchable; `memories_fts` is also
    /// keyed by its own `agent_id`, removed by the generic pass below.
    pub(crate) const FTS_COMPANIONS: [(&str, &str, &str, &str); 2] =
        [("key_facts_fts", "rowid", "key_facts", "rowid"), ("memories_fts", "memory_id", "memories", "id")];

    /// Delete the FTS rows of the base rows under `label` (before the base
    /// rows, in the purge transaction).
    fn purge_fts(tx: &Connection, label: &str) -> Result<u64, StoreError> {
        let present = |table: &str| tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table], |r| r.get::<_, bool>(0)).map_err(|_| StoreError::Unavailable);
        let mut removed = 0u64;
        for (fts, fts_key, base, base_key) in FTS_COMPANIONS {
            if !present(fts)? || !present(base)? { continue; }
            let base_columns = columns(tx, base)?;
            for column in base_columns.iter().filter(|column| AGENT_COLUMNS.contains(&column.as_str())) {
                let sql = format!("DELETE FROM {} WHERE {} IN (SELECT {} FROM {} WHERE {} = ?1)", quoted(fts), fts_key,
                    base_key, quoted(base), quoted(column));
                removed += tx.execute(&sql, [label]).map_err(|_| StoreError::Unavailable)? as u64;
            }
        }
        Ok(removed)
    }

    pub(crate) fn purge(home: &Path, file: &str, parent: Option<&Parent>, label: &str) -> Result<u64, StoreError> {
        let Some(mut db) = open(home, file, Access::ReadWrite)? else { return Ok(0) };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| StoreError::Unavailable)?;
        // FTS rows go with their base rows (same transaction). Not counted in
        // `removed`: they are index rows, not label-keyed state.
        purge_fts(&tx, label)?;
        let mut removed = 0u64;
        if let Some(parent) = parent {
            for table in tables_with(&tx, parent.child, parent.table)? {
                let sql = format!("DELETE FROM {} WHERE {} IN (SELECT {} FROM {} WHERE {} = ?1)", quoted(&table),
                    quoted(parent.child), quoted(parent.id), quoted(parent.table), quoted(parent.label));
                match tx.execute(&sql, [label]) {
                    Ok(changed) => removed += changed as u64,
                    // Append-only tombstone tables (e.g. task authority
                    // epochs) refuse deletes by trigger; they hold no label
                    // and no content, so they stay.
                    Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => {
                        tracing::info!(table = %table, "label purge: append-only child rows kept");
                    }
                    Err(_) => return Err(StoreError::Unavailable),
                }
            }
        }
        for (table, column) in keyed_columns(&tx)? {
            let changed = tx.execute(&format!("DELETE FROM {} WHERE {} = ?1", quoted(&table), quoted(&column)), [label])
                .map_err(|_| StoreError::Unavailable)?;
            removed += changed as u64;
        }
        tx.commit().map_err(|_| StoreError::Unavailable)?;
        Ok(removed)
    }

    /// Pause the label's enabled rows of `table` (`enabled = 1 → 0`), returning
    /// their ids. Used for cron at tombstone (reason `employee_tombstoned`).
    pub(crate) fn pause(home: &Path, file: &str, parent: &Parent, label: &str) -> Result<Vec<String>, StoreError> {
        let Some(mut db) = open(home, file, Access::ReadWrite)? else { return Ok(Vec::new()) };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| StoreError::Unavailable)?;
        let (table, id, column) = (quoted(parent.table), quoted(parent.id), quoted(parent.label));
        let ids = {
            let mut query = tx.prepare(&format!("SELECT {id} FROM {table} WHERE {column} = ?1 AND enabled = 1 ORDER BY {id}"))
                .map_err(|_| StoreError::Unavailable)?;
            let ids = query.query_map([label], |r| r.get::<_, String>(0)).map_err(|_| StoreError::Unavailable)?
                .collect::<Result<Vec<_>, _>>().map_err(|_| StoreError::Unavailable)?;
            ids
        };
        tx.execute(&format!("UPDATE {table} SET enabled = 0, last_error = 'employee_tombstoned' WHERE {column} = ?1 AND enabled = 1"),
            [label]).map_err(|_| StoreError::Unavailable)?;
        tx.commit().map_err(|_| StoreError::Unavailable)?;
        Ok(ids)
    }
}

// ── Tombstone (§3.2 step 4, S9) ─────────────────────────────────────────

/// Run every store's tombstone action for `label` and record the result in
/// the quarantine row `(employee, incarnation)`: `Strip` stores are detached
/// (names merged into `stripped.global_routes`; stores with a hold keep
/// their exact entries in `stripped.restore` and, for website grants, held
/// under the row key — nothing is deleted), `Pause` stores paused,
/// `Gate`/`Pause` stores counted into `store_marks`. A store that fails
/// becomes a `stores:` pending fence (blocks every restore until a retry
/// clears it). Idempotent: a retry merges names and entries and keeps the
/// first marks. Returns the audit summary.
pub(crate) fn tombstone_effects(home: &Path, label: &str, employee: EmployeeId, incarnation: u32) -> Value {
    let (mut marks, mut routes, mut paused, mut fences) = (Map::new(), Map::new(), Map::new(), Vec::new());
    let mut restore = Map::new();
    let key = quarantine_key(employee, incarnation);
    for store in LABEL_KEYED_STORES {
        match store.action {
            // Principal: the tombstone's users.db step (§3.2 step 5) removes it.
            TombstoneAction::Digest | TombstoneAction::Principal => {}
            TombstoneAction::Strip => match store.hold(home, label, &key) {
                Ok(held) => {
                    if !held.complete { fences.push(format!("{STORE_FENCE_GROUP}{}:strip_unavailable", store.name)); }
                    routes.insert(store.name.into(), json!(held.names));
                    if !held.restore.is_empty() { restore.insert(store.name.into(), Value::Array(held.restore)); }
                }
                Err(_) => fences.push(format!("{STORE_FENCE_GROUP}{}:strip_unavailable", store.name)),
            },
            TombstoneAction::Gate | TombstoneAction::Pause => {
                if let (TombstoneAction::Pause, Backend::Sqlite { parent: Some(parent) }) = (store.action, &store.backend) {
                    match sqlite::pause(home, store.source, parent, label) {
                        Ok(ids) => { paused.insert(store.name.into(), json!(ids)); }
                        Err(_) => fences.push(format!("{STORE_FENCE_GROUP}{}:pause_unavailable", store.name)),
                    }
                }
                match store.mark_under(home, label) {
                    Ok(count) => { marks.insert(store.name.into(), json!(count)); }
                    Err(_) => fences.push(format!("{STORE_FENCE_GROUP}{}:unreadable", store.name)),
                }
            }
        }
    }
    fences.sort();
    fences.dedup();
    let effects = Effects { marks: &marks, routes: &routes, paused: &paused, restore: &restore, fences: &fences };
    let recorded = record_effects(home, employee, incarnation, &effects).is_ok();
    if !recorded { tracing::warn!(agent = label, "tombstone: label store effects not recorded on the quarantine row"); }
    // Restore entries carry credential ids only; the audit gets the counts.
    let restorable: Map<String, Value> = restore.iter()
        .map(|(store, items)| (store.clone(), json!(items.as_array().map_or(0, Vec::len)))).collect();
    json!({"store_marks": marks, "global_routes": routes, "paused": paused, "restorable": restorable,
        "fences": fences, "recorded": recorded})
}

fn merge_names(existing: Option<&Value>, new: &Value) -> Value {
    let mut all: Vec<String> = existing.and_then(Value::as_array).into_iter().flatten()
        .chain(new.as_array().into_iter().flatten()).filter_map(|v| v.as_str().map(str::to_owned)).collect();
    all.sort();
    all.dedup();
    json!(all)
}

/// Restore entries (objects): the recorded ones first, new ones appended
/// unless already present (a retry records nothing twice).
fn merge_entries(existing: Option<&Value>, new: &Value) -> Value {
    let mut all: Vec<Value> = existing.and_then(Value::as_array).cloned().unwrap_or_default();
    for entry in new.as_array().into_iter().flatten() {
        if !all.contains(entry) { all.push(entry.clone()); }
    }
    Value::Array(all)
}

struct Effects<'a> {
    marks: &'a Map<String, Value>,
    routes: &'a Map<String, Value>,
    paused: &'a Map<String, Value>,
    restore: &'a Map<String, Value>,
    fences: &'a [String],
}

fn record_effects(home: &Path, employee: EmployeeId, incarnation: u32, effects: &Effects<'_>) -> Result<(), StoreError> {
    let Effects { marks, routes, paused, restore, fences } = *effects;
    let mut db = open_apply(home, Access::ReadWrite)?;
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| StoreError::Unavailable)?;
        let row: Option<(String, Option<String>)> = tx.query_row(
            "SELECT stripped,store_marks FROM employee_quarantine WHERE employee_hex=?1 AND incarnation=?2",
            params![hex::encode(employee.0), incarnation], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional().map_err(|_| StoreError::Unavailable)?;
        let (stripped, stored_marks) = row.ok_or(StoreError::Unavailable)?;
        let mut stripped: Value = serde_json::from_str(&stripped).map_err(|_| StoreError::Unavailable)?;
        let mut stored_marks: Map<String, Value> = match stored_marks {
            Some(text) => serde_json::from_str(&text).map_err(|_| StoreError::Unavailable)?,
            None => Map::new(),
        };
        let object = stripped.as_object_mut().ok_or(StoreError::Unavailable)?;
        for (key, names) in [("global_routes", routes), ("paused_work", paused)] {
            let mut merged = object.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
            for (store, new) in names { let value = merge_names(merged.get(store), new); merged.insert(store.clone(), value); }
            object.insert(key.into(), Value::Object(merged));
        }
        // Exact entries a same-id restore re-applies (`isolation_label_restore`).
        let mut merged = object.get("restore").and_then(Value::as_object).cloned().unwrap_or_default();
        for (store, new) in restore { let value = merge_entries(merged.get(store), new); merged.insert(store.clone(), value); }
        object.insert("restore".into(), Value::Object(merged));
        object.insert("deferred".into(), json!(DEFERRED_ROUTES));
        object.insert("in_tree".into(), json!(IN_TREE_STRIPPED));
        // The first readable mark of each store is kept (writes are gated since).
        for (store, mark) in marks { stored_marks.entry(store.clone()).or_insert_with(|| mark.clone()); }
        tx.execute("UPDATE employee_quarantine SET stripped=?3,store_marks=?4 WHERE employee_hex=?1 AND incarnation=?2",
            params![hex::encode(employee.0), incarnation, stripped.to_string(), Value::Object(stored_marks).to_string()])
            .map_err(|_| StoreError::Unavailable)?;
        tx.commit().map_err(|_| StoreError::Unavailable)?;
    }
    crate::isolation_quarantine::replace_fence_group(&mut db, employee, incarnation, STORE_FENCE_GROUP, fences)
        .map_err(|_| StoreError::Unavailable)
}

// ── Proposals (R7, §3.10 step 7) ────────────────────────────────────────

/// Staging, approving or applying an Employee proposal for `label` refuses
/// `Quarantined` while a quarantine row on it is not closed (S7), unless it
/// is the row `adopting` names (the adoption proposal of that row, F6g). A
/// label that has **any** closed row (purged, adopted, or restored and since
/// closed — S7) and that no live confirmed row holds frees only with a
/// positive zero count from every store (S10, §3.6 "finish the purge
/// first"), except the `Digest` store: the org entry is the one the proposal
/// itself states (the propose flow writes it before staging).
pub(crate) fn check_label_not_quarantined(home: &Path, label: &str, adopting: Option<(EmployeeId, u32)>)
    -> Result<(), GateRefusal> {
    let hold = label_hold(home, label).map_err(|_| GateRefusal::Unavailable)?;
    let adopted = adopting.map(|(employee, incarnation)| (hex::encode(employee.0), incarnation));
    if hold.open_rows.iter().any(|(hex, incarnation, _)| adopted.as_ref() != Some(&(hex.clone(), *incarnation))) {
        return Err(GateRefusal::Quarantined);
    }
    if hold.closed > 0 && hold.confirmed != Some(false) {
        match label_free_where(home, label, |store| store.action != TombstoneAction::Digest) {
            Ok(true) => {}
            Ok(false) => return Err(GateRefusal::Quarantined),
            Err(_) => return Err(GateRefusal::Unavailable),
        }
    }
    Ok(())
}

/// The RPC form: the refusal text for `prepare_propose` / `stage_prepared`.
pub(crate) fn proposal_refusal(home: &Path, label: &str) -> Result<(), &'static str> {
    check_label_not_quarantined(home, label, None).map_err(GateRefusal::message)
}

// ── Channel bots (H5, A11) ──────────────────────────────────────────────

/// Whether a per-employee bot of `label` on `channel` may start. Outside
/// protected mode: always (unchanged). In protected mode: no open quarantine
/// row, a live lifecycle and an active catalog route (provider `channel`)
/// whose C6 detail names this employee, this label, this channel and the
/// employee's own token. Any read failure refuses.
pub(crate) async fn channel_bot_allowed(home: &Path, label: &str, channel: &'static str) -> bool {
    if !protected_active() { return true; }
    let (home, label) = (home.to_path_buf(), label.to_owned());
    tokio::task::spawn_blocking(move || bot_gate(&home, &label, channel, &crate::isolation_lifecycle::RootAllocator))
        .await.unwrap_or(false)
}

/// The protected-mode decision of [`channel_bot_allowed`] (blocking).
pub(crate) fn bot_gate(home: &Path, label: &str, channel: &str, root: &dyn crate::isolation_lifecycle::RootAllocation) -> bool {
    match label_hold(home, label) {
        Ok(hold) if hold.open_rows.is_empty() => {}
        _ => return false,
    }
    let Ok(lifecycle) = crate::isolation_lifecycle::read_lifecycle_with(home, label, root) else { return false };
    live_channel_route(home, &lifecycle, channel).unwrap_or(false)
}

fn live_channel_route(home: &Path, lifecycle: &crate::isolation_lifecycle::EmployeeLifecycle, channel: &str) -> Result<bool, ()> {
    use crate::isolation_connector_details::{ChannelTokenRef, DetailReference};
    use crate::isolation_connectors::{ConnectorCatalog, CATALOG_FILE};
    match std::fs::symlink_metadata(home.join(CATALOG_FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(()),
        Ok(_) => {}
    }
    let catalog = ConnectorCatalog::open(home).map_err(|_| ())?;
    for route in catalog.active_routes_for(&lifecycle.binding).map_err(|_| ())? {
        if route.provider != "channel" { continue; }
        let Some((current, Some(record))) = catalog.route_details(&route.account).map_err(|_| ())? else { continue };
        if !current.active || current.generation != route.generation { continue; }
        if record.employee != lifecycle.employee || record.agent != lifecycle.label { continue; }
        if let DetailReference::Channel { channel: kind, token: ChannelTokenRef::Agent, .. } = &record.reference {
            if kind == channel { return Ok(true); }
        }
    }
    Ok(false)
}

// These protected-mode fixtures exercise Unix filesystem permissions.
// Windows authority opens have separate coverage in fs_safe.
#[cfg(all(test, unix))]
#[path = "isolation_label_stores_tests.rs"]
mod tests;
