//! Pinned catalogs for the legacy stores whose schema changed between the
//! releases a migration may start from (sessions, tasks, cron, memory,
//! approvals).
//!
//! A source is accepted only when its complete `sqlite_schema` is equal to one
//! pinned catalog; the matching version then selects that version's own column
//! mapping. There is no "close enough": the closest catalog is used solely to
//! name the differences in the refusal report. Names in the report come from
//! the trusted catalogs, except unexpected object names, which are shown only
//! when they are short plain identifiers. No SQL text or row content is ever
//! part of a report.
use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, fmt};
use rusqlite::Connection;
use crate::{Error, Result, sqlite::{schema, SchemaRow}};

pub(crate) const SESSION_V1793: &str = include_str!("session-v1793.sql");
pub(crate) const SESSION_V180: &str = include_str!("session-v180.sql");
pub(crate) const SESSION_V181: &str = include_str!("session-v181.sql");
pub(crate) const SESSION_V181_UPGRADED: &str = include_str!("session-v181-upgraded.sql");
/// v1.82 sessions.db = the v1.81 shape it started from plus the
/// gateway-owned `schedule_origin_proofs` table (a separate object, so it is
/// the same text on a fresh and on an upgraded store).
#[cfg(test)]
pub(crate) const SESSION_ORIGIN_PROOFS_V182: &str = include_str!("session-origin-proofs-v182.sql");
pub(crate) const SESSION_V182: &str = concat!(include_str!("session-v181.sql"), include_str!("session-origin-proofs-v182.sql"));
pub(crate) const SESSION_V182_UPGRADED: &str =
    concat!(include_str!("session-v181-upgraded.sql"), include_str!("session-origin-proofs-v182.sql"));
// RM-182 adds a pin timestamp and bounded references; neither is imported.
pub(crate) const SESSION_V185: &str = concat!(include_str!("session-v185.sql"),
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"));
pub(crate) const SESSION_V185_UPGRADED: &str = concat!(include_str!("session-v185-upgraded.sql"),
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"));
pub(crate) const SESSION_V185_FROM_V181_UPGRADED: &str = concat!(include_str!("session-v181-upgraded.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"));
pub(crate) const SESSION_V185_FROM_V181: &str = concat!(include_str!("session-v181.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"));
pub(crate) const TASKS_V1793: &str = include_str!("tasks-v1793.sql");
pub(crate) const TASKS_V180: &str = include_str!("tasks-v180.sql");
pub(crate) const TASKS_V181: &str = include_str!("tasks-v181.sql");
/// v1.82 tasks.db = v1.81 plus one additive, nullable column (the opaque id
/// of the gateway-held origin proof of an AI-created goal's source
/// conversation; the proof itself lives in sessions.db). `ALTER TABLE …
/// ADD COLUMN` appends to the stored `CREATE TABLE` text wherever it runs, so
/// appending it to the v1.81 catalog yields the exact fresh-store schema.
pub(crate) const TASKS_V182: &str = concat!(
    include_str!("tasks-v181.sql"),
    "ALTER TABLE tasks ADD COLUMN source_origin_proof TEXT;\n"
);
/// v1.86 adds only the employee task listing index; retain the v1.80 reader.
pub(crate) const TASKS_V186: &str = concat!(
    include_str!("tasks-v181.sql"),
    "ALTER TABLE tasks ADD COLUMN source_origin_proof TEXT;\n",
    include_str!("tasks-employee-created-v186.sql")
);
pub(crate) const CRON_V1793: &str = include_str!("cron-v1793.sql");
pub(crate) const CRON_V180: &str = include_str!("cron-v180.sql");
pub(crate) const CRON_V182: &str = include_str!("cron-v182.sql");
pub(crate) const CRON_V189: &str = concat!(
    include_str!("cron-v182.sql"),
    include_str!("cron-routed-sources-v189.sql"),
);
pub(crate) const CRON_V190: &str = concat!(
    include_str!("cron-v182.sql"),
    include_str!("cron-routed-sources-v189.sql"),
    include_str!("cron-run-queue-v190.sql"),
);
pub(crate) const MEMORY_V1793: &str = include_str!("memory-v1793.sql");
pub(crate) const MEMORY_V180: &str = include_str!("memory-v180.sql");
pub(crate) const MEMORY_V187: &str = include_str!("memory-v187.sql");
pub(crate) const APPROVALS_V1793: &str = include_str!("approvals-v1793.sql");
pub(crate) const APPROVALS_V180: &str = include_str!("approvals-v180.sql");
pub(crate) const APPROVALS_V181: &str = include_str!("approvals-v181.sql");
pub(crate) const APPROVALS_V186: &str = include_str!("approvals-v186.sql");
// The additive result column changes no imported fields. Preserve the older
// exact pin and recognize only this complete new shape alongside it.
pub(crate) const APPROVALS_V186_EXECUTION_RESULT: &str = concat!(
    include_str!("approvals-v186.sql"),
    "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n"
);
// M87-A1: recognize the complete ledger, including its indexes/triggers, but
// never read grants or uses. Installation-local authority must be re-established.
pub(crate) const APPROVALS_V187: &str = concat!(include_str!("approvals-v186.sql"),
    "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n",
    include_str!("approvals-standing-send-v187.sql"),
    include_str!("approvals-owner-decisions-v187.sql"));
// Wave integration adds turn correlation. Recognize the exact schema without
// giving the importer read authority over its runtime-only rows.
pub(crate) const APPROVALS_V187_W6: &str = concat!(include_str!("approvals-v186.sql"),
    "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n",
    include_str!("approvals-standing-send-v187.sql"),
    include_str!("approvals-owner-decisions-v187.sql"),
    include_str!("approvals-turn-origins-v187.sql"));
// Owner reply claims are also source-local authority. Keep the earlier wave
// pin intact and recognize only the complete schema including the new table.
pub(crate) const APPROVALS_V187_OWNER_EDIT: &str = concat!(include_str!("approvals-v186.sql"),
    "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n",
    include_str!("approvals-standing-send-v187.sql"),
    include_str!("approvals-owner-decisions-v187.sql"),
    include_str!("approvals-turn-origins-v187.sql"),
    include_str!("approvals-owner-edit-replies-v187.sql"));
// L1-B5 MIME/incarnation bindings and L1-B4 receipt proofs are local authority, never imported.
pub(crate) const APPROVALS_V187_SECURITY: &str = concat!(include_str!("approvals-v186.sql"),
    "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n",
    include_str!("approvals-standing-send-v187.sql"),
    include_str!("approvals-owner-decisions-v187.sql"),
    include_str!("approvals-turn-origins-v187.sql"),
    include_str!("approvals-owner-edit-replies-v187.sql"),
    include_str!("approvals-standing-send-b5-v187.sql"));
macro_rules! approval_v189_catalog {
    ($($sql:literal),+ $(,)?) => {
        concat!(
            include_str!("approvals-v186.sql"),
            "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n",
            include_str!("approvals-standing-send-v187.sql"),
            include_str!("approvals-owner-decisions-v187.sql"),
            include_str!("approvals-turn-origins-v187.sql"),
            include_str!("approvals-owner-edit-replies-v187.sql"),
            include_str!("approvals-standing-send-b5-v187.sql"),
            "ALTER TABLE approvals ADD COLUMN lifecycle_generation TEXT;\n",
            $(include_str!($sql),)+
        )
    };
}
const APPROVALS_V189_PREVIEW: &str = approval_v189_catalog!("approvals-lifecycle-v189.sql");
const APPROVALS_V189_FIRST_AUTHORITY: &str = approval_v189_catalog!("approvals-lifecycle-authority-v189.sql");
const APPROVALS_V189_FROM_PREVIEW: &str = approval_v189_catalog!(
    "approvals-lifecycle-v189.sql", "approvals-lifecycle-authority-v189.sql");
pub(crate) const APPROVALS_V189_LIFECYCLE: &str = approval_v189_catalog!(
    "approvals-lifecycle-authority-v189.sql", "approvals-lifecycle-strict-v189.sql");
const APPROVALS_V189_STRICT_FROM_PREVIEW: &str = approval_v189_catalog!(
    "approvals-lifecycle-v189.sql", "approvals-lifecycle-authority-v189.sql", "approvals-lifecycle-strict-v189.sql");
// M87-S1: receipt columns are routing state, not transferable conversation data.
// Keep all four column-order histories pinned; notice_kind already exists in
// every older pin and is carried only as quoted message metadata (never trust).
pub(crate) const SESSION_V187: &str = concat!(include_str!("session-v185.sql"),
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"));
pub(crate) const SESSION_V187_UPGRADED: &str = concat!(include_str!("session-v185-upgraded.sql"),
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"));
pub(crate) const SESSION_V187_FROM_V181: &str = concat!(include_str!("session-v181.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"));
pub(crate) const SESSION_V187_FROM_V181_UPGRADED: &str = concat!(include_str!("session-v181-upgraded.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"));
// Wave-5 retains older pins. Live questions, cards, continuation pointers and
// incarnation heads are recognized only; the import authorizers cannot read them.
pub(crate) const TASKS_V187: &str = include_str!("tasks-v187.sql");
pub(crate) const TASKS_V187_UPGRADED: &str = concat!(include_str!("tasks-v181.sql"),
    "ALTER TABLE tasks ADD COLUMN source_origin_proof TEXT;\n",
    include_str!("tasks-employee-created-v186.sql"),
    "ALTER TABLE tasks ADD COLUMN source_turn_id TEXT;\n",
    "ALTER TABLE tasks ADD COLUMN pending_question_json TEXT;\n");
pub(crate) const TASKS_V189: &str = concat!(include_str!("tasks-v187.sql"),
    include_str!("tasks-autopilot-receipts-v189.sql"));
pub(crate) const TASKS_V189_UPGRADED: &str = concat!(include_str!("tasks-v181.sql"),
    "ALTER TABLE tasks ADD COLUMN source_origin_proof TEXT;\n",
    include_str!("tasks-employee-created-v186.sql"),
    "ALTER TABLE tasks ADD COLUMN source_turn_id TEXT;\n",
    "ALTER TABLE tasks ADD COLUMN pending_question_json TEXT;\n",
    include_str!("tasks-autopilot-receipts-v189.sql"));
pub(crate) const USERS_V187_SECURITY: &str = concat!(include_str!("users-v187.sql"),
    include_str!("users-incarnation-v187.sql"),
    "ALTER TABLE channel_identities ADD COLUMN proof_id TEXT;\n");
pub(crate) const SESSION_V187_W5: &str = concat!(include_str!("session-v187.sql"),
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"));
pub(crate) const SESSION_V187_W5_UPGRADED: &str = concat!(include_str!("session-v185-upgraded.sql"),
    "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"));
pub(crate) const SESSION_V187_W5_FROM_V185: &str = concat!(include_str!("session-v185.sql"),
    "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"));
pub(crate) const SESSION_V187_W5_FROM_V181: &str = concat!(include_str!("session-v181.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"));
pub(crate) const SESSION_V187_W5_FROM_V181_UPGRADED: &str = concat!(include_str!("session-v181-upgraded.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"));
// Current stores also carry source-local goal delivery receipts.
pub(crate) const SESSION_V187_W6: &str = concat!(include_str!("session-v187.sql"),
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"),
    include_str!("session-goal-receipts-v187.sql"));
pub(crate) const SESSION_V187_W6_UPGRADED: &str = concat!(include_str!("session-v185-upgraded.sql"),
    "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"),
    include_str!("session-goal-receipts-v187.sql"));
pub(crate) const SESSION_V187_W6_FROM_V185: &str = concat!(include_str!("session-v185.sql"),
    "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"),
    include_str!("session-goal-receipts-v187.sql"));
pub(crate) const SESSION_V187_W6_FROM_V181: &str = concat!(include_str!("session-v181.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"),
    include_str!("session-goal-receipts-v187.sql"));
pub(crate) const SESSION_V187_W6_FROM_V181_UPGRADED: &str = concat!(include_str!("session-v181-upgraded.sql"),
    "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n",
    include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
    include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"),
    include_str!("session-goal-receipts-v187.sql"));
// v1.88 adds member thread metadata. v1.89 adds installation-local
// notification receipts. Neither extends the approved session reader.
macro_rules! member_session_catalog {
    ($base:literal, $columns:literal $(, $extension:literal)?) => {
        concat!(include_str!($base), $columns,
            include_str!("session-origin-proofs-v182.sql"), include_str!("session-tool-refs-v185.sql"),
            include_str!("session-receipts-v187.sql"), include_str!("session-live-state-v187.sql"),
            include_str!("session-goal-receipts-v187.sql"), include_str!("session-member-threads-v188.sql"),
            $(include_str!($extension))?)
    };
}
pub(crate) const SESSION_V188: &str = member_session_catalog!("session-v187.sql", "");
pub(crate) const SESSION_V188_UPGRADED: &str = member_session_catalog!("session-v185-upgraded.sql", "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n");
pub(crate) const SESSION_V188_FROM_V185: &str = member_session_catalog!("session-v185.sql", "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n");
pub(crate) const SESSION_V188_FROM_V181: &str = member_session_catalog!("session-v181.sql", "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n");
pub(crate) const SESSION_V188_FROM_V181_UPGRADED: &str = member_session_catalog!("session-v181-upgraded.sql", "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n");
pub(crate) const SESSION_V189: &str = member_session_catalog!("session-v187.sql", "", "session-member-notifications-v189.sql");
pub(crate) const SESSION_V189_UPGRADED: &str = member_session_catalog!("session-v185-upgraded.sql", "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n", "session-member-notifications-v189.sql");
pub(crate) const SESSION_V189_FROM_V185: &str = member_session_catalog!("session-v185.sql", "ALTER TABLE sessions ADD COLUMN continued_from TEXT;\n", "session-member-notifications-v189.sql");
pub(crate) const SESSION_V189_FROM_V181: &str = member_session_catalog!("session-v181.sql", "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n", "session-member-notifications-v189.sql");
pub(crate) const SESSION_V189_FROM_V181_UPGRADED: &str = member_session_catalog!("session-v181-upgraded.sql", "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;\nALTER TABLE sessions ADD COLUMN continued_from TEXT;\n", "session-member-notifications-v189.sql");
pub(crate) const USERS_V188: &str = concat!(include_str!("users-v187.sql"),
    include_str!("users-incarnation-v187.sql"),
    "ALTER TABLE channel_identities ADD COLUMN proof_id TEXT;\n",
    include_str!("users-model-tiers-v188.sql"),
    include_str!("users-password-only-step-up-v188.sql"));
pub(crate) const USERS_V190: &str = concat!(include_str!("users-v187.sql"),
    include_str!("users-incarnation-v187.sql"),
    "ALTER TABLE channel_identities ADD COLUMN proof_id TEXT;\n",
    include_str!("users-model-tiers-v188.sql"),
    include_str!("users-password-only-step-up-v188.sql"),
    include_str!("users-api-refresh-v190.sql"));
pub(crate) const ROUTED_REMINDER_CALLBACK_SCHEMA_V189: &str =
    include_str!("session-routed-reminder-callback-v189.sql");
pub(crate) const ROUTED_SESSION_SCHEMA_V189: &str = concat!(
    include_str!("session-routed-takeover-v189.sql"),
    include_str!("session-routed-delivery-v189.sql"),
    include_str!("session-routed-cron-v189.sql"),
    include_str!("session-routed-origin-proofs-v189.sql"),
);
const MAX_REPORTED: usize = 16;

/// A legacy store with more than one accepted schema version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store { Sessions, Tasks, Cron, Memory, Approvals, GoogleChatInbox, Users }
impl Store {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Sessions => "sessions.db", Self::Tasks => "tasks.db", Self::Cron => "cron_tasks.db",
            Self::Memory => "memory.db", Self::Approvals => "approvals.db",
            Self::GoogleChatInbox => "googlechat_inbox.db",
            Self::Users => "users.db",
        }
    }
}

/// Known source releases. v1.80.0 and v1.80.1 share one catalog (1.80.1 had
/// no store change). `V181` is a distinct mapping only for sessions.db (the
/// RM-173 user-clear exclusion); the v1.81 tasks and approvals catalogs add
/// nothing their readers read, so they still map as `V180`, and no other
/// store ever yields `V181` (their readers refuse it: fail closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SchemaVersion { V1793, V180, V181 }
impl SchemaVersion {
    pub fn label(self) -> &'static str { match self { Self::V1793 => "v1.79.3", Self::V180 => "v1.80.x", Self::V181 => "v1.81" } }
}

struct Catalog { version: SchemaVersion, sql: &'static str, label: &'static str }
impl Catalog {
    const fn new(version: SchemaVersion, sql: &'static str) -> Self {
        Catalog { version, sql, label: match version { SchemaVersion::V1793 => "v1.79.3", SchemaVersion::V180 => "v1.80.x", SchemaVersion::V181 => "v1.81" } }
    }
}
// Ordered oldest first; every new shape needs an exact pin. A new reader
// mapping needs a version variant; additive unread fields retain the old mapping.
// Sessions v1.81 = v1.80.x plus the RM-173 `sessions.archive_reason` and
// `sessions.user_cleared_at` columns and the `session_migrations` marker
// table, in two pinned shapes: a fresh store (the columns after
// `archived_at`) and a store upgraded from v1.80.x or v1.79.3 (ALTER TABLE
// appends them after `origin_at`). Both map as V181: the reader excludes
// user-cleared conversations and never reads the marker table. Before v1.81
// both a user clear and the inactivity task set `archived_at`, so the
// V1793/V180 readers import an archived conversation only when the shared
// legacy rule classifies it as an inactivity archive.
// Sessions v1.82 = either v1.81 shape plus the gateway-owned
// `schedule_origin_proofs` table, which the reader never reads (its
// authorizer denies it), so both map as V181.
static SESSIONS: [Catalog; 34] = [Catalog::new(SchemaVersion::V1793, SESSION_V1793), Catalog::new(SchemaVersion::V180, SESSION_V180),
    Catalog::new(SchemaVersion::V181, SESSION_V181), Catalog::new(SchemaVersion::V181, SESSION_V181_UPGRADED),
    Catalog { version: SchemaVersion::V181, sql: SESSION_V182, label: "v1.82" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V182_UPGRADED, label: "v1.82" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V185, label: "v1.85" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V185_UPGRADED, label: "v1.85" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V185_FROM_V181, label: "v1.85" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V185_FROM_V181_UPGRADED, label: "v1.85" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187, label: "v1.87" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_UPGRADED, label: "v1.87" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_FROM_V181, label: "v1.87" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_FROM_V181_UPGRADED, label: "v1.87" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W5, label: "v1.87 wave-5" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W5_UPGRADED, label: "v1.87 wave-5" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W5_FROM_V185, label: "v1.87 wave-5" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W5_FROM_V181, label: "v1.87 wave-5" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W5_FROM_V181_UPGRADED, label: "v1.87 wave-5" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W6, label: "v1.87 wave-6" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W6_UPGRADED, label: "v1.87 wave-6" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W6_FROM_V185, label: "v1.87 wave-6" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W6_FROM_V181, label: "v1.87 wave-6" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V187_W6_FROM_V181_UPGRADED, label: "v1.87 wave-6" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V188, label: "v1.88" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V188_UPGRADED, label: "v1.88" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V188_FROM_V185, label: "v1.88" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V188_FROM_V181, label: "v1.88" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V188_FROM_V181_UPGRADED, label: "v1.88" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V189, label: "v1.89" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V189_UPGRADED, label: "v1.89" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V189_FROM_V185, label: "v1.89" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V189_FROM_V181, label: "v1.89" },
    Catalog { version: SchemaVersion::V181, sql: SESSION_V189_FROM_V181_UPGRADED, label: "v1.89" },
];
// Tasks: the v1.81 catalog is the v1.80.x one plus the `task_store_markers`
// table of the goal-creator backfill. It has no readable content for the
// importer (the authorizer denies that table), so it maps as V180.
// Tasks v1.82 adds `tasks.source_origin_proof`, routing provenance the reader
// never selects or imports, so it also maps as V180.
static TASKS: [Catalog; 9] = [Catalog::new(SchemaVersion::V1793, TASKS_V1793), Catalog::new(SchemaVersion::V180, TASKS_V180),
    Catalog { version: SchemaVersion::V180, sql: TASKS_V181, label: "v1.81" },
    Catalog { version: SchemaVersion::V180, sql: TASKS_V182, label: "v1.82" },
    Catalog { version: SchemaVersion::V180, sql: TASKS_V186, label: "v1.86" },
    Catalog { version: SchemaVersion::V180, sql: TASKS_V187, label: "v1.87" },
    Catalog { version: SchemaVersion::V180, sql: TASKS_V187_UPGRADED, label: "v1.87 upgraded" },
    Catalog { version: SchemaVersion::V180, sql: TASKS_V189, label: "v1.89" },
    Catalog { version: SchemaVersion::V180, sql: TASKS_V189_UPGRADED, label: "v1.89 upgraded" }];
// v1.82 adds routing provenance and delivery state, never imported as authority.
// v1.89 adds routed source bindings and their generation trigger. Neither is read.
// v1.90 adds a local execution queue. The schedule reader never reads queue rows.
static CRON: [Catalog; 5] = [Catalog::new(SchemaVersion::V1793, CRON_V1793), Catalog::new(SchemaVersion::V180, CRON_V180),
    Catalog { version: SchemaVersion::V180, sql: CRON_V182, label: "v1.82" },
    Catalog { version: SchemaVersion::V180, sql: CRON_V189, label: "v1.89" },
    Catalog { version: SchemaVersion::V180, sql: CRON_V190, label: "v1.90" }];
// v1.87 adds installation-local display projections and FTS erasure state.
// These rows are never imported; the content reader retains the v1.80 mapping.
static MEMORY: [Catalog; 3] = [Catalog::new(SchemaVersion::V1793, MEMORY_V1793), Catalog::new(SchemaVersion::V180, MEMORY_V180),
    Catalog { version: SchemaVersion::V180, sql: MEMORY_V187, label: "v1.87" }];
// Approvals v1.81 = v1.80.x plus the SR5 `approvals.employee_incarnation`
// column; the reader never authorizes it, so it maps as V180.
// v1.86 adds installation-local receipts and decisions, never authorized for reading.
// Execution results also stay on the source; both exact v1.86 shapes map as V180.
static APPROVALS: [Catalog; 14] = [Catalog::new(SchemaVersion::V1793, APPROVALS_V1793), Catalog::new(SchemaVersion::V180, APPROVALS_V180),
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V181, label: "v1.81" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V186, label: "v1.86" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V186_EXECUTION_RESULT, label: "v1.86" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V187, label: "v1.87" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V187_W6, label: "v1.87 wave-6" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V187_OWNER_EDIT, label: "v1.87 owner edit replies" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V187_SECURITY, label: "v1.87 security fixes" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V189_PREVIEW, label: "v1.89 approval preview" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V189_FIRST_AUTHORITY, label: "v1.89 first lifecycle authority" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V189_FROM_PREVIEW, label: "v1.89 upgraded approval lifecycle" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V189_LIFECYCLE, label: "v1.89 approval lifecycle" },
    Catalog { version: SchemaVersion::V180, sql: APPROVALS_V189_STRICT_FROM_PREVIEW, label: "v1.89 strict lifecycle from preview" }];
// Recovery state is fingerprinted for schema inventory, never imported or replayed.
const GOOGLECHAT_INBOX_V182: &str = include_str!("googlechat-inbox-v182.sql");
const GOOGLECHAT_INBOX_V183_V1: &str = concat!(include_str!("googlechat-inbox-v182.sql"), include_str!("googlechat-placeholders-v183.sql"));
const GOOGLECHAT_INBOX_V183: &str = concat!(include_str!("googlechat-inbox-v182.sql"), include_str!("googlechat-placeholders-v183.sql"), include_str!("googlechat-placeholder-state-v183.sql"));
static GOOGLECHAT_INBOX: [Catalog; 3] = [
    Catalog { version: SchemaVersion::V181, sql: GOOGLECHAT_INBOX_V182, label: "v1.82" },
    Catalog { version: SchemaVersion::V181, sql: GOOGLECHAT_INBOX_V183_V1, label: "v1.83" },
    Catalog { version: SchemaVersion::V181, sql: GOOGLECHAT_INBOX_V183, label: "v1.83" },
];
// M87-U1 / 028-P16: recognize self-create tables and chat-link policy without
// authorizing reads. Like department/seat grants, openings and ownership must
// be confirmed afresh; attempts, handshakes and policy state are not archived.
// MFA restore email codes join the exact pin for recognition only; their secrets are never carried.
// Existing users and bindings still produce only inactive authority proposals.
// API refresh families, legacy upgrade records, and role fences are recognized only.
static USERS: [Catalog; 5] = [
    Catalog::new(SchemaVersion::V1793, include_str!("users-v1793.sql")),
    Catalog { version: SchemaVersion::V1793, sql: include_str!("users-v187.sql"), label: "v1.87" },
    Catalog { version: SchemaVersion::V1793, sql: USERS_V187_SECURITY, label: "v1.87 security fixes" },
    Catalog { version: SchemaVersion::V1793, sql: USERS_V188, label: "v1.88" },
    Catalog { version: SchemaVersion::V1793, sql: USERS_V190, label: "v1.90" },
];
fn catalogs(store: Store) -> &'static [Catalog] {
    match store {
        Store::Sessions => &SESSIONS, Store::Tasks => &TASKS, Store::Cron => &CRON,
        Store::Memory => &MEMORY, Store::Approvals => &APPROVALS,
        Store::GoogleChatInbox => &GOOGLECHAT_INBOX,
        Store::Users => &USERS,
    }
}

/// The exact catalog a source matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Detected { pub(crate) version: SchemaVersion, pub(crate) extension: bool }

/// One named difference between a source and the closest known catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Difference {
    /// An object of the catalog is absent from the source.
    Missing { object: String, name: String },
    /// The source has an object the catalog does not have.
    Unexpected { object: String, name: String },
    /// Same object, different definition. `missing_columns` lists catalog
    /// columns whose name does not occur in the source definition.
    Changed { object: String, name: String, missing_columns: Vec<String> },
}
impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { object, name } => write!(f, "missing {object} {name}"),
            Self::Unexpected { object, name } => write!(f, "unexpected {object} {name}"),
            Self::Changed { object, name, missing_columns } if missing_columns.is_empty() => write!(f, "changed {object} {name}"),
            Self::Changed { object, name, missing_columns } => write!(f, "changed {object} {name} (missing column {})", missing_columns.join(", ")),
        }
    }
}

/// Why a source of a multi-version store was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaRefusal {
    pub store: Store,
    /// The known catalog with the fewest differences; it was NOT accepted.
    pub closest: SchemaVersion,
    /// Whether the closest catalog included the reviewed extension
    /// (channel settings in sessions.db).
    pub closest_extension: bool,
    pub differences: Vec<Difference>,
    /// Differences beyond the reported bound.
    pub omitted: usize,
}
impl fmt::Display for SchemaRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // One label per release, although a release may pin several shapes.
        let mut known = catalogs(self.store).iter().map(|c| c.label).collect::<Vec<_>>();
        known.dedup();
        let known = known.join(", ");
        write!(f, "unsupported {} schema: it matches none of the known catalogs ({known}); differences from the closest ({}{}): ",
            self.store.file_name(), self.closest.label(), if self.closest_extension { " with channel settings" } else { "" })?;
        if self.differences.is_empty() { write!(f, "catalog rows differ")?; }
        for (index, difference) in self.differences.iter().enumerate() {
            if index > 0 { write!(f, "; ")?; }
            write!(f, "{difference}")?;
        }
        if self.omitted > 0 { write!(f, "; and {} more", self.omitted)?; }
        Ok(())
    }
}

thread_local! {
    // The worker is single-threaded and handles one source per process; the
    // report is only diagnostics and never feeds a decision.
    static LAST_REFUSAL: RefCell<Option<SchemaRefusal>> = const { RefCell::new(None) };
}
/// The refusal report of the last multi-version schema check on this thread
/// that returned `Error::Schema`. Taking it clears it.
pub fn take_schema_refusal() -> Option<SchemaRefusal> { LAST_REFUSAL.with(|last| last.borrow_mut().take()) }
pub(crate) fn clear_schema_refusal() { LAST_REFUSAL.with(|last| *last.borrow_mut() = None); }

fn catalog_connection(sql: &str, extension: Option<&str>) -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(sql)?;
    if let Some(extension) = extension { conn.execute_batch(extension)?; }
    Ok(conn)
}

/// Accept the source only if its catalog equals one pinned catalog exactly
/// (optionally with the exact reviewed `extension`). Otherwise refuse with
/// `Error::Schema` and record a report naming the differences.
pub(crate) fn detect(conn: &Connection, store: Store, extension: Option<&str>) -> Result<Detected> {
    clear_schema_refusal();
    let actual = schema(conn)?;
    let mut closest: Option<(SchemaVersion, bool, Vec<Difference>)> = None;
    for catalog in catalogs(store) {
        for with_extension in [false, true] {
            let ext = if with_extension { match extension { Some(ext) => Some(ext), None => continue } } else { None };
            let expected_conn = catalog_connection(catalog.sql, ext)?;
            let expected = schema(&expected_conn)?;
            if actual == expected { return Ok(Detected { version: catalog.version, extension: with_extension }); }
            // This column is a gateway-local ownership witness. Recognize
            // precisely the current migration of each pinned release shape,
            // without projecting the witness into imported authority.
            if store == Store::Sessions && matches!(catalog.label, "v1.88" | "v1.89") {
                expected_conn.execute_batch("SAVEPOINT route_owner; ALTER TABLE sessions ADD COLUMN inbound_route_owner TEXT")?;
                if actual == schema(&expected_conn)? {
                    return Ok(Detected { version: catalog.version, extension: with_extension });
                }
                if catalog.label == "v1.89" {
                    expected_conn.execute_batch(ROUTED_SESSION_SCHEMA_V189)?;
                    if actual == schema(&expected_conn)? {
                        return Ok(Detected { version: catalog.version, extension: with_extension });
                    }
                    expected_conn.execute_batch(ROUTED_REMINDER_CALLBACK_SCHEMA_V189)?;
                    if actual == schema(&expected_conn)? {
                        return Ok(Detected { version: catalog.version, extension: with_extension });
                    }
                }
                expected_conn.execute_batch("ROLLBACK TO route_owner; RELEASE route_owner")?;
            }
            let found = differences(&actual, &expected, &expected_conn)?;
            // Fewest differences wins; ties keep the earlier (older) catalog.
            if closest.as_ref().is_none_or(|(_, _, best)| found.len() < best.len()) {
                closest = Some((catalog.version, with_extension, found));
            }
        }
    }
    if let Some((version, with_extension, mut differences)) = closest {
        let omitted = differences.len().saturating_sub(MAX_REPORTED);
        differences.truncate(MAX_REPORTED);
        let refusal = SchemaRefusal { store, closest: version, closest_extension: with_extension, differences, omitted };
        LAST_REFUSAL.with(|last| *last.borrow_mut() = Some(refusal));
    }
    Err(Error::Schema)
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;

fn printable(value: &str) -> String {
    if !value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        value.to_owned()
    } else {
        "<unprintable name>".to_owned()
    }
}

/// Identifier-like tokens of a definition. Used only to test whether a
/// trusted catalog column name occurs; tokens themselves are never reported.
fn tokens(sql: &str) -> BTreeSet<String> {
    sql.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty()).map(str::to_ascii_lowercase).collect()
}

fn differences(actual: &[SchemaRow], expected: &[SchemaRow], expected_conn: &Connection) -> Result<Vec<Difference>> {
    // (type, name) is unique in sqlite_schema; the value is (tbl_name, sql).
    fn index(rows: &[SchemaRow]) -> BTreeMap<(&str, &str), (&str, Option<&str>)> {
        rows.iter().map(|(kind, name, table, sql)| ((kind.as_str(), name.as_str()), (table.as_str(), sql.as_deref()))).collect()
    }
    let (actual_index, expected_index) = (index(actual), index(expected));
    let mut result = Vec::new();
    for (&(kind, name), &definition) in &expected_index {
        match actual_index.get(&(kind, name)) {
            None => result.push(Difference::Missing { object: kind.to_owned(), name: name.to_owned() }),
            Some(&found) if found != definition => {
                let mut missing_columns = Vec::new();
                if kind == "table" {
                    let present = tokens(found.1.unwrap_or(""));
                    let mut statement = expected_conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
                    let columns = statement.query_map([name], |row| row.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
                    missing_columns = columns.into_iter().filter(|column| !present.contains(&column.to_ascii_lowercase())).collect();
                }
                result.push(Difference::Changed { object: kind.to_owned(), name: name.to_owned(), missing_columns });
            }
            Some(_) => {}
        }
    }
    for &(kind, name) in actual_index.keys() {
        if !expected_index.contains_key(&(kind, name)) {
            result.push(Difference::Unexpected { object: printable(kind), name: printable(name) });
        }
    }
    Ok(result)
}
