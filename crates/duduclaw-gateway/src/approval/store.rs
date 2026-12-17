//! SQLite persistence for approval records.
//! Moved verbatim out of `approval.rs` (file-size split).

use super::*;

// Keep the secure Windows wrapper (and its pinned handles) inside the store.
#[cfg(not(windows))]
pub(crate) type PrivateConnection = Connection;
#[cfg(windows)]
pub(crate) enum PrivateConnection {
    Disk(crate::fs_safe::sqlite::Connection),
    Memory(Connection),
}
#[cfg(windows)]
impl std::fmt::Debug for PrivateConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PrivateConnection") }
}
#[cfg(windows)]
impl From<Connection> for PrivateConnection {
    fn from(connection: Connection) -> Self { Self::Memory(connection) }
}
#[cfg(windows)]
impl std::ops::Deref for PrivateConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self { Self::Disk(conn) => conn, Self::Memory(conn) => conn }
    }
}
#[cfg(windows)]
impl std::ops::DerefMut for PrivateConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        match self { Self::Disk(conn) => conn, Self::Memory(conn) => conn }
    }
}

/// Open (or create) `<canonical home>/<file_name>` as an owner-only SQLite
/// database: the home is resolved first (SQLite NOFOLLOW rejects symlinked
/// parent components too, e.g. macOS /var -> /private/var), then the
/// database and its `-wal` / `-shm` side files are refused when they are
/// symlinks, the database is refused when it is not a regular file, a new
/// database is created `0600` with `O_NOFOLLOW`, and the database and any
/// existing side files are set to `0600`. The connection itself is opened
/// with `SQLITE_OPEN_NOFOLLOW`. Call [`secure_private_sidecars`] again once
/// the schema (and so the WAL) exists.
///
/// `label` names the store in errors (`"{label} database symlink refused"`).
/// Shared by `approvals.db` and (v1.82) `autopilot.db`.
pub(crate) fn open_private_sqlite(
    home_dir: &Path,
    file_name: &str,
    label: &str,
) -> Result<(PrivateConnection, PathBuf), String> {
    #[cfg(windows)]
    {
        // Never canonicalize before the no-follow Windows ancestor walk.
        let conn = crate::fs_safe::sqlite::open_migrating(home_dir, file_name)
            .map_err(|e| format!("open {label} store: {e}"))?;
        Ok((PrivateConnection::Disk(conn), crate::fs_safe::sqlite::database_path(home_dir, file_name)))
    }
    #[cfg(not(windows))]
    {
        let db_path = std::fs::canonicalize(home_dir)
            .map_err(|e| format!("resolve {label} home: {e}"))?
            .join(file_name);
        open_private_sqlite_at(db_path, label)
    }
}

#[cfg(not(windows))]
fn open_private_sqlite_at(db_path: PathBuf, label: &str) -> Result<(PrivateConnection, PathBuf), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        secure_private_sidecars(&db_path, label)?;
        match std::fs::symlink_metadata(&db_path) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!("{label} database symlink refused"));
            }
            Ok(m) if !m.is_file() => {
                return Err(format!("{label} database is not a regular file"));
            }
            _ => {}
        }
        // Never open-and-close an existing database file: closing any fd
        // on it drops every POSIX lock this process holds there, so other
        // live connections lose their WAL locks and another process may
        // checkpoint and remove the WAL under them (stale reads, then
        // "disk I/O error"; seen in workflow::resume_tests). Only create.
        if !db_path.exists() {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&db_path)
            {
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(format!("private {label} store: {e}")),
            }
        }
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    let conn = Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| format!("open {label} store: {e}"))?;
    Ok((conn, db_path))
}

/// Refuse a symlinked `-wal` / `-shm` side file of `db_path` and set any
/// existing one to `0600` (see [`open_private_sqlite`]).
pub(crate) fn secure_private_sidecars(db_path: &Path, label: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["-wal", "-shm"] {
            let path = PathBuf::from(format!("{}{suffix}", db_path.display()));
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!("{label} sidecar symlink refused"));
            }
            if path.exists() {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (db_path, label);
    Ok(())
}

impl ApprovalStore {
    /// Open (or create) the store at `<home>/approvals.db`.
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        verify_live_io()?;
        let (conn, db_path) = open_private_sqlite(
            home_dir, duduclaw_core::private_sqlite::APPROVALS_DB, "approval")?;
        Self::init_schema(&conn)?;
        secure_private_sidecars(&db_path, "approval")?;
        debug!(?db_path, "ApprovalStore initialized");
        Ok(Self {
            conn: Mutex::new(conn.into()),
            db_path: Some(db_path),
        })
    }

    /// In-memory store for tests (no file, no WAL persistence).
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open in-memory: {e}"))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn.into()),
            db_path: None,
        })
    }

    fn init_schema(connection: &Connection) -> Result<(), String> {
        verify_live_io()?;
        connection.execute_batch("PRAGMA busy_timeout=5000; PRAGMA secure_delete=ON; PRAGMA journal_mode=WAL;")
            .map_err(|e| e.to_string())?;
        verify_live_io()?;
        // Take the write lock before inspecting schema versions/columns. All
        // migrations share this transaction and must never start their own.
        let tx = rusqlite::Transaction::new_unchecked(
            connection, rusqlite::TransactionBehavior::Immediate,
        ).map_err(|e| e.to_string())?;
        let conn = &tx;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS approvals (
                 id           TEXT PRIMARY KEY,
                 agent_id     TEXT NOT NULL,
                 action_kind  TEXT NOT NULL,
                 summary      TEXT NOT NULL,
                 payload      TEXT NOT NULL DEFAULT '{}',
                 status       TEXT NOT NULL DEFAULT 'pending',
                 created_at   TEXT NOT NULL,
                 decided_at   TEXT,
                 decided_by   TEXT,
                 ttl_seconds  INTEGER NOT NULL DEFAULT 3600
             );

             CREATE INDEX IF NOT EXISTS idx_approvals_status ON approvals(status);
             CREATE INDEX IF NOT EXISTS idx_approvals_agent  ON approvals(agent_id);

             CREATE TABLE IF NOT EXISTS chat_admin_cards (
                 card_id TEXT PRIMARY KEY,
                 approval_id TEXT NOT NULL,
                 purpose TEXT NOT NULL,
                 user_id TEXT NOT NULL,
                 channel TEXT NOT NULL,
                 account TEXT NOT NULL,
                 principal TEXT NOT NULL,
                 dm TEXT NOT NULL,
                 message_id TEXT,
                 digest TEXT NOT NULL,
                 tier TEXT NOT NULL,
                 valid_until TEXT NOT NULL,
                 status TEXT NOT NULL CHECK(status IN ('live','consumed','retired','expired')),
                 sent_at TEXT NOT NULL,
                 UNIQUE(channel, account, dm, message_id)
             );
             CREATE INDEX IF NOT EXISTS idx_chat_admin_cards_approval
                 ON chat_admin_cards(approval_id, status);
             CREATE TABLE IF NOT EXISTS owner_edit_replies (
                 card_id TEXT PRIMARY KEY REFERENCES chat_admin_cards(card_id),
                 account_id TEXT NOT NULL,
                 started_at INTEGER NOT NULL,
                 deadline INTEGER NOT NULL,
                 status TEXT NOT NULL CHECK(status IN ('awaiting','claimed','finished','expired')),
                 reply_id TEXT
             );
             CREATE TABLE IF NOT EXISTS owner_decisions (
                 approval_id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL,
                 surface TEXT NOT NULL CHECK(surface IN ('web','telegram','googlechat')),
                 card_id TEXT,
                 digest TEXT NOT NULL,
                 approve INTEGER NOT NULL CHECK(approve IN (0,1)),
                 edit_note_digest TEXT,
                 decided_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS chat_admin_decisions (
                 approval_id TEXT PRIMARY KEY,
                 card_id TEXT NOT NULL,
                 user_id TEXT NOT NULL,
                 channel TEXT NOT NULL,
                 step TEXT NOT NULL CHECK(step IN ('tap','web','totp')),
                 step_required INTEGER NOT NULL CHECK(step_required IN (0,1)),
                 digest TEXT NOT NULL,
                 approve INTEGER NOT NULL CHECK(approve IN (0,1)),
                 decided_at TEXT NOT NULL
             );
             ",
        )
        .map_err(|e| format!("init approvals schema: {e}"))?;
        Self::migrate(conn)?;
        Self::init_operations(conn)?;
        Self::migrate_workflow_authority(conn)?;
        // M87-A1 / 028-P21: additive standing-send ledger; no schema version.
        Self::migrate_standing_send(conn)?;
        // L1-B5 security fix: independent, idempotent, nullable bindings.
        let columns: HashSet<String> = conn.prepare("PRAGMA table_info(standing_send_grants)")
            .map_err(|e| e.to_string())?.query_map([], |r| r.get(1))
            .map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
        for name in ["mail_binding_json", "employee_incarnation"] {
            if !columns.contains(name) {
                conn.execute_batch(&format!("ALTER TABLE standing_send_grants ADD COLUMN {name} TEXT;"))
                    .map_err(|e| e.to_string())?;
            }
        }
        conn.execute_batch("CREATE TRIGGER IF NOT EXISTS standing_send_b5_binding_immutable
            BEFORE UPDATE OF mail_binding_json, employee_incarnation ON standing_send_grants
            BEGIN SELECT RAISE(ABORT, 'standing-send B5 binding is immutable'); END;")
            .map_err(|e| e.to_string())?;
        // SR5 round 3 N2: pre-SR5 cards of tombstoned / restored employees.
        // Best effort at open (an unreadable lifecycle index must not keep
        // the store closed); consumption refuses those cards regardless.
        let home = conn.path().filter(|path| !path.is_empty()).map(Path::new).and_then(duduclaw_core::private_sqlite::database_home);
        match invalidate_unbound_cards(conn, home) {
            Ok(0) => {}
            Ok(count) => tracing::warn!(count, "invalidated approval cards without an employee incarnation"),
            Err(error) => tracing::warn!(%error, "could not check approval cards without an employee incarnation"),
        }
        // L1-B4 chat-proof revocation: NULL legacy receipts never match a proof.
        let has_proof_id = conn.prepare("PRAGMA table_info(chat_admin_cards)")
            .map_err(|e| e.to_string())?.query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?.iter().any(|name| name == "proof_id");
        if !has_proof_id {
            conn.execute("ALTER TABLE chat_admin_cards ADD COLUMN proof_id TEXT", []).map_err(|e| e.to_string())?;
        }
        super::lifecycle::install_schema(conn)?;
        commit_live_write(tx)
    }

    /// Idempotent additive migration (same shape as `task_store`): every column
    /// is nullable, so an old `approvals.db` upgrades in place and a downgrade
    /// still reads every pre-existing column.
    fn migrate(conn: &Connection) -> Result<(), String> {
        let existing: HashSet<String> = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(approvals)")
                .map_err(|e| format!("pragma approvals: {e}"))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(|e| format!("pragma query: {e}"))?;
            rows.filter_map(Result::ok).collect()
        };
        // WP20: channel push bookkeeping.
        let migrations: &[(&str, &str)] = &[
            ("notify_channel", "notify_channel TEXT"),
            ("notify_chat_id", "notify_chat_id TEXT"),
            ("reminded_at", "reminded_at TEXT"),
            // D1: ActionGuard simulation narrative (JSON text, NULL when absent).
            ("simulation", "simulation TEXT"),
            (
                "request_kind",
                "request_kind TEXT NOT NULL DEFAULT 'approval'",
            ),
            ("binding_json", "binding_json TEXT"),
            ("answer_json", "answer_json TEXT"),
            ("invalidated_reason", "invalidated_reason TEXT"),
            // The person the raising run works for (`on_behalf_of`).
            ("on_behalf_of", "on_behalf_of TEXT"),
            ("origin_session_id", "origin_session_id TEXT"),
            ("origin_turn_id", "origin_turn_id TEXT"),
            // RM-027: short exclusive decision lease (blocks the TTL sweep
            // and other deciders while a decided effect lands).
            ("lease_token", "lease_token TEXT"),
            ("lease_until", "lease_until TEXT"),
            // SR5 item 3: the confirmed incarnation of the card's employee
            // at creation (protected mode; NULL for other cards / older rows).
            // `consume_approved` refuses a card whose employee changed since.
            ("employee_incarnation", "employee_incarnation INTEGER"),
            // Source-local display record; append after older migrations so
            // fresh and upgraded stores have the same column order and SQL.
            ("execution_result", "execution_result TEXT"),
        ];
        for (col, ddl) in migrations {
            if !existing.contains(*col) {
                if let Err(error) = conn.execute(&format!("ALTER TABLE approvals ADD COLUMN {ddl}"), []) {
                    // Another process can finish this additive migration after
                    // our initial snapshot. Accept only a confirmed column.
                    let present: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('approvals') WHERE name=?1)",
                        [col], |row| row.get(0),
                    ).map_err(|e| format!("recheck column {col}: {e}"))?;
                    if !present {
                        return Err(format!("add column {col}: {error}"));
                    }
                }
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_approvals_turn_origin
                 ON approvals(origin_session_id, origin_turn_id, status);
             CREATE TABLE IF NOT EXISTS cancelled_approval_turns (
                 session_id TEXT NOT NULL,
                 turn_id TEXT NOT NULL,
                 cancelled_at TEXT NOT NULL,
                 PRIMARY KEY(session_id, turn_id)
             );
             CREATE INDEX IF NOT EXISTS idx_cancelled_approval_turns_time
                 ON cancelled_approval_turns(cancelled_at);
             CREATE TABLE IF NOT EXISTS approval_turn_origins (
                 approval_id TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 turn_id TEXT NOT NULL,
                 PRIMARY KEY(approval_id, session_id, turn_id)
             );
             CREATE INDEX IF NOT EXISTS idx_approval_turn_origins_turn
                 ON approval_turn_origins(session_id, turn_id);
             INSERT OR IGNORE INTO approval_turn_origins(approval_id, session_id, turn_id)
                 SELECT id, origin_session_id, origin_turn_id FROM approvals
                 WHERE origin_session_id IS NOT NULL AND origin_turn_id IS NOT NULL;",
        ).map_err(|e| format!("init approval turn origins: {e}"))?;
        let has_principal: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('cancelled_approval_turns') WHERE name='principal')",
            [], |row| row.get(0),
        ).map_err(|e| format!("read cancellation principal column: {e}"))?;
        if !has_principal {
            if let Err(error) = conn.execute("ALTER TABLE cancelled_approval_turns ADD COLUMN principal TEXT", []) {
                let present: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('cancelled_approval_turns') WHERE name='principal')",
                    [], |row| row.get(0),
                ).map_err(|e| format!("recheck cancellation principal column: {e}"))?;
                if !present { return Err(format!("add cancellation principal: {error}")); }
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_cancelled_turns_principal_time
             ON cancelled_approval_turns(principal, julianday(cancelled_at));",
        ).map_err(|e| format!("index cancellation principal: {e}"))?;
        Ok(())
    }


    /// M87-A1 / 028-P21. New tables only: older gateways ignore this ledger.
    /// Runs in init_schema's existing IMMEDIATE transaction.
    fn migrate_standing_send(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS standing_send_grants (
                grant_id TEXT PRIMARY KEY NOT NULL CHECK(length(trim(grant_id)) > 0),
                owner_user_id TEXT NOT NULL CHECK(length(trim(owner_user_id)) > 0),
                agent_id TEXT NOT NULL CHECK(length(trim(agent_id)) > 0),
                tool TEXT NOT NULL CHECK(tool IN ('mail_send','gmail_send_draft')),
                sender_account TEXT NOT NULL CHECK(length(trim(sender_account)) > 0),
                source_kind TEXT NOT NULL CHECK(source_kind IN ('cron','assign_schedule','autopilot_rule')),
                source_id TEXT NOT NULL CHECK(length(trim(source_id)) > 0),
                source_revision_hash TEXT NOT NULL CHECK(length(trim(source_revision_hash)) > 0),
                skill_name TEXT,
                skill_hash TEXT,
                recipients_json TEXT NOT NULL CHECK(json_valid(recipients_json)),
                subject_mode TEXT NOT NULL CHECK(subject_mode IN ('exact','prefix')),
                subject_value TEXT NOT NULL,
                attachments_allowed INTEGER NOT NULL DEFAULT 0 CHECK(attachments_allowed = 0),
                daily_cap INTEGER NOT NULL CHECK(daily_cap BETWEEN 1 AND 200),
                created_from_approval_id TEXT NOT NULL CHECK(length(trim(created_from_approval_id)) > 0),
                created_at TEXT NOT NULL CHECK(julianday(created_at) IS NOT NULL),
                expires_at TEXT NOT NULL CHECK(julianday(expires_at) IS NOT NULL
                    AND julianday(expires_at) > julianday(created_at)),
                state TEXT NOT NULL CHECK(state IN ('active','suspended','revoked','expired')),
                epoch INTEGER NOT NULL DEFAULT 1 CHECK(typeof(epoch) = 'integer' AND epoch >= 1),
                suspend_reason TEXT,
                revoked_at TEXT,
                revoked_by TEXT,
                revoke_reason TEXT,
                policy_revision TEXT NOT NULL CHECK(length(trim(policy_revision)) > 0),
                CHECK((skill_name IS NULL AND skill_hash IS NULL) OR
                    (skill_name IS NOT NULL AND length(trim(skill_name)) > 0
                     AND skill_hash IS NOT NULL AND length(trim(skill_hash)) > 0)),
                CHECK(subject_mode != 'prefix' OR (length(trim(subject_value)) > 0 AND length(subject_value) <= 200)),
                CHECK(state != 'suspended' OR (suspend_reason IS NOT NULL AND length(trim(suspend_reason)) > 0)),
                CHECK((state = 'revoked' AND revoked_at IS NOT NULL AND julianday(revoked_at) IS NOT NULL
                    AND revoked_by IS NOT NULL AND length(trim(revoked_by)) > 0
                    AND revoke_reason IS NOT NULL AND length(trim(revoke_reason)) > 0)
                    OR (state != 'revoked' AND revoked_at IS NULL AND revoked_by IS NULL AND revoke_reason IS NULL))
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_standing_send_live_source
                ON standing_send_grants(owner_user_id, agent_id, tool, source_kind, source_id)
                WHERE state IN ('active','suspended');
            CREATE INDEX IF NOT EXISTS idx_standing_send_owner
                ON standing_send_grants(owner_user_id, created_at, grant_id);
            CREATE TABLE IF NOT EXISTS standing_send_uses (
                use_id TEXT PRIMARY KEY NOT NULL CHECK(length(trim(use_id)) > 0),
                grant_id TEXT NOT NULL REFERENCES standing_send_grants(grant_id),
                epoch INTEGER NOT NULL CHECK(typeof(epoch) = 'integer' AND epoch >= 1),
                approval_id TEXT NOT NULL UNIQUE CHECK(length(trim(approval_id)) > 0),
                run_id TEXT NOT NULL CHECK(length(trim(run_id)) > 0),
                payload_digest TEXT NOT NULL CHECK(length(trim(payload_digest)) > 0),
                day_bucket TEXT NOT NULL CHECK(date(day_bucket) IS NOT NULL AND date(day_bucket) = day_bucket),
                outcome TEXT NOT NULL CHECK(outcome IN ('authorized','refused')),
                refusal TEXT,
                message_id TEXT,
                used_at TEXT NOT NULL CHECK(julianday(used_at) IS NOT NULL),
                CHECK((outcome = 'authorized' AND refusal IS NULL) OR
                    (outcome = 'refused' AND refusal IS NOT NULL AND length(trim(refusal)) > 0 AND message_id IS NULL)),
                CHECK(message_id IS NULL OR length(trim(message_id)) > 0)
            );
            CREATE INDEX IF NOT EXISTS idx_standing_send_daily_uses
                ON standing_send_uses(grant_id, day_bucket, outcome);
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_terminal
                BEFORE UPDATE ON standing_send_grants WHEN OLD.state IN ('revoked','expired')
                BEGIN SELECT RAISE(ABORT, 'standing-send terminal grant'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_transition
                BEFORE UPDATE OF state, epoch ON standing_send_grants
                WHEN NOT ((OLD.state = 'active' AND NEW.state IN ('suspended','revoked','expired'))
                    OR (OLD.state = 'suspended' AND NEW.state IN ('revoked','expired')))
                    OR NEW.epoch != OLD.epoch + CASE WHEN NEW.state = 'revoked' THEN 1 ELSE 0 END
                BEGIN SELECT RAISE(ABORT, 'invalid standing-send transition'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_binding_immutable
                BEFORE UPDATE OF grant_id, owner_user_id, agent_id, tool, sender_account, source_kind,
                    source_id, source_revision_hash, skill_name, skill_hash, recipients_json,
                    subject_mode, subject_value, attachments_allowed, daily_cap,
                    created_from_approval_id, created_at, expires_at, policy_revision ON standing_send_grants
                BEGIN SELECT RAISE(ABORT, 'standing-send binding is immutable'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_retained
                BEFORE DELETE ON standing_send_grants
                BEGIN SELECT RAISE(ABORT, 'standing-send grant is retained'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_use_immutable
                BEFORE UPDATE ON standing_send_uses
                WHEN NEW.use_id IS NOT OLD.use_id OR NEW.grant_id IS NOT OLD.grant_id
                    OR NEW.epoch IS NOT OLD.epoch OR NEW.approval_id IS NOT OLD.approval_id
                    OR NEW.run_id IS NOT OLD.run_id OR NEW.payload_digest IS NOT OLD.payload_digest
                    OR NEW.day_bucket IS NOT OLD.day_bucket OR NEW.outcome IS NOT OLD.outcome
                    OR NEW.refusal IS NOT OLD.refusal OR NEW.used_at IS NOT OLD.used_at
                    OR OLD.message_id IS NOT NULL OR NEW.message_id IS NULL OR OLD.outcome != 'authorized'
                BEGIN SELECT RAISE(ABORT, 'standing-send use is immutable'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_use_retained
                BEFORE DELETE ON standing_send_uses
                BEGIN SELECT RAISE(ABORT, 'standing-send use is retained'); END;",
        ).map_err(|e| format!("M87-A1 standing-send schema: {e}"))
    }

    pub(super) async fn insert(&self, rec: &ApprovalRecord) -> Result<(), String> {
        self.insert_row(rec, false, false).await.map(|_| ())
    }

    pub(super) async fn insert_owner(&self, rec: &ApprovalRecord) -> Result<(), String> {
        self.insert_row(rec, false, true).await.map(|_| ())
    }

    /// Insert unless a row with the same id exists. Returns true when inserted.
    pub(super) async fn insert_if_absent(&self, rec: &ApprovalRecord) -> Result<bool, String> {
        self.insert_row(rec, true, false).await
    }

    async fn insert_row(&self, rec: &ApprovalRecord, if_absent: bool, owner: bool) -> Result<bool, String> {
        require_credential_free_payload(&rec.payload)?;
        if let Some(answer) = &rec.answer {
            require_credential_free_payload(answer)?;
        }
        let mut stored_payload = rec.payload.clone();
        duduclaw_redaction::token::mask_json_tokens_for_display(&mut stored_payload);
        // A bound execution artifact cannot be rewritten without invalidating
        // its proof. Refuse instead of persisting tokens or rebinding an action.
        if rec.binding.is_some() && stored_payload != rec.payload {
            return Err("vault tokens are not accepted in persisted execution bindings".into());
        }
        let payload_text = stored_payload.to_string();
        let simulation_text = rec.simulation.as_ref().map(|v| masked_approval_value(v).to_string());
        // SR5 item 3: bind the card to its employee's current incarnation.
        let incarnation = card_incarnation(self.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home), &rec.agent_id)?;
        let origin = super::turn_origin::current_origin()?;
        // Quarantine creation must not add a post-commit emission window to
        // the existing erase/card race. Attach before starting the transaction;
        // the new invalidation and the existing card commit together.
        let quarantine_bus = if rec.action_kind == crate::wiki_ingest::ACTION_KIND_KNOWLEDGE_QUARANTINE {
            self.db_path.as_ref().and_then(|p| duduclaw_core::private_sqlite::database_home(p)).map(|home| {
                crate::events_store::EventBusStore::open(home)?;
                Ok::<_, String>(home.join("events.db"))
            }).transpose()?
        } else {
            None
        };
        let mut conn = self.conn.lock().await;
        verify_live_io()?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        if let Some(path) = &quarantine_bus {
            conn.execute("ATTACH DATABASE ?1 AS quarantine_live_events", params![path.to_string_lossy()])
                .map_err(|e| format!("attach quarantine event store: {e}"))?;
        }
        let sql = format!(
            "INSERT INTO approvals
                (id, agent_id, action_kind, summary, payload, status,
                 created_at, decided_at, decided_by, ttl_seconds,
                 notify_channel, notify_chat_id, reminded_at, simulation, request_kind, binding_json, answer_json,
                invalidated_reason, on_behalf_of, origin_session_id, origin_turn_id, execution_result)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22){}",
            if if_absent { " ON CONFLICT(id) DO NOTHING" } else { "" }
        );
        let result = (|| {
            let tx = begin_live_write(&mut conn)?;
            duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
            if if_absent {
                let existing: Option<(String, String, Option<String>, String)> = tx.query_row(
                    "SELECT agent_id, request_kind, binding_json, payload FROM approvals WHERE id=?1",
                    [rec.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                ).optional().map_err(|e| e.to_string())?;
                if let Some((agent, kind, binding, payload)) = existing {
                    // Verify the contract before recording another origin. An
                    // unrelated keyed collision must not shield the real card.
                    let same = agent == rec.agent_id && kind == rec.request_kind.as_str()
                        && binding == rec.binding.as_ref().map(|v| serde_json::to_string(v).unwrap())
                        && serde_json::from_str::<Value>(&payload).ok().as_ref() == Some(&rec.payload);
                    if same {
                        if let Some((session, turn)) = &origin {
                            tx.execute(
                                "INSERT OR IGNORE INTO approval_turn_origins(approval_id, session_id, turn_id)
                                 SELECT ?1, ?2, ?3 WHERE NOT EXISTS (
                                   SELECT 1 FROM cancelled_approval_turns WHERE session_id=?2 AND turn_id=?3)",
                                params![rec.id.as_str(), session, turn],
                            ).map_err(|e| e.to_string())?;
                            super::lifecycle::record_turn_origin(&tx, &rec.id, session, turn)?;
                        } else {
                            // A legitimate unscoped caller also owns this card;
                            // no individual turn may withdraw its shared request.
                            tx.execute("UPDATE approvals SET origin_session_id=NULL, origin_turn_id=NULL WHERE id=?1",
                                [rec.id.as_str()]).map_err(|e| e.to_string())?;
                        }
                    }
                    duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
                    commit_live_write(tx)?;
                    return Ok(false);
                }
            }
            // Count and insert under the same SQLite writer transaction, including
            // other broker instances/processes. No in-memory quota can race this.
            if rec.action_kind == crate::admin_ai::card::ACTION_KIND {
                super::admin_ai::check_rate(&tx, rec)?;
            }
            if let Some((session, turn)) = &origin {
                let cancelled: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cancelled_approval_turns WHERE session_id=?1 AND turn_id=?2)",
                    params![session, turn], |row| row.get(0),
                ).map_err(|e| format!("check approval turn: {e}"))?;
                if cancelled {
                    return Err("approval turn was cancelled".into());
                }
            }
            duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
            let inserted = tx.execute(
                &sql,
                params![
                    rec.id.as_str(),
                    rec.agent_id,
                    rec.action_kind,
                    duduclaw_security::credential_detect::mask(&duduclaw_redaction::token::mask_tokens_for_display(&rec.summary)),
                    payload_text,
                    rec.status.as_str(),
                    rec.created_at,
                    rec.decided_at,
                    rec.decided_by,
                    rec.ttl_seconds,
                    rec.notify_channel,
                    rec.notify_chat_id,
                    rec.reminded_at,
                    simulation_text,
                    rec.request_kind.as_str(),
                    rec.binding.as_ref().map(|v| serde_json::to_string(v).unwrap()),
                    rec.answer.as_ref().map(|v| masked_approval_value(v).to_string()),
                    rec.invalidated_reason.as_deref().map(duduclaw_security::credential_detect::mask),
                    rec.on_behalf_of,
                    origin.as_ref().map(|(session, _)| session),
                    origin.as_ref().map(|(_, turn)| turn),
                    rec.execution_result.as_ref().filter(|_| rec.action_kind == crate::admin_ai::card::ACTION_KIND)
                        .map(crate::admin_ai::card::execution_result_projection).map(|v| v.to_string()),
                ],
            )
            .map(|n| n == 1)
            .map_err(|e| format!("insert approval: {e}"))?;
            if inserted && let Some(incarnation) = incarnation {
                tx.execute("UPDATE approvals SET employee_incarnation=?2 WHERE id=?1",
                    params![rec.id.as_str(), i64::from(incarnation)])
                    .map_err(|e| format!("bind approval incarnation: {e}"))?;
            }
            if let Some((session, turn)) = &origin {
                tx.execute(
                    "INSERT OR IGNORE INTO approval_turn_origins(approval_id, session_id, turn_id) VALUES (?1, ?2, ?3)",
                    params![rec.id.as_str(), session, turn],
                ).map_err(|e| format!("insert approval origin: {e}"))?;
            }
            if inserted && self.db_path.is_some() {
                super::lifecycle::record_creation(&tx, rec)?;
                if let Some((session, turn)) = &origin {
                    super::lifecycle::record_turn_origin(&tx, &rec.id, session, turn)?;
                }
            }
            if inserted && quarantine_bus.is_some() {
                Self::insert_quarantine_creation_event(&tx, rec)?;
            }
            if inserted && owner {
                let home = self.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home)
                    .ok_or("standing matching requires durable owner storage")?;
                super::standing_send::matcher::decide_in_transaction(&tx, home, rec)?;
            }
            duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
            commit_live_write(tx)?;
            Ok::<_, String>(inserted)
        })();
        // Detach after both success and rollback, before reusing this connection.
        if quarantine_bus.is_some() {
            conn.execute_batch("DETACH DATABASE quarantine_live_events")
                .map_err(|e| format!("detach quarantine event store: {e}"))?;
        }
        let inserted = result?;
        let emitted = if inserted && owner {
            record_in_connection(&conn, &rec.id)?.ok_or("owner approval disappeared")?
        } else { rec.clone() };
        drop(conn);
        if inserted && quarantine_bus.is_none() {
            self.emit_lifecycle("approval.created", &emitted, emitted.status).await;
        }
        Ok(inserted)
    }

    /// WP20: record where the pending-approval push landed. Best-effort
    /// bookkeeping — never gates the approval itself.
    pub(super) async fn set_notify_target(
        &self,
        id: &ApprovalId,
        channel: &str,
        chat_id: &str,
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().await;
        verify_live_io()?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        let tx = begin_live_write(&mut conn)?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE approvals SET notify_channel = ?1, notify_chat_id = ?2 WHERE id = ?3",
            params![channel, chat_id, id.as_str()],
        )
        .map_err(|e| format!("set notify target: {e}"))?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        commit_live_write(tx)?;
        Ok(())
    }

    /// WP20: claim the once-only reminder slot. The `reminded_at IS NULL AND
    /// status = 'pending'` guard makes this the race winner — two concurrent
    /// pollers (gateway sweep + a blocked MCP process) cannot both send.
    /// Returns `true` when THIS caller won and should actually push.
    pub(super) async fn claim_reminder(&self, id: &ApprovalId, at: &str) -> Result<bool, String> {
        let mut conn = self.conn.lock().await;
        verify_live_io()?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        let tx = begin_live_write(&mut conn)?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        let n = tx
            .execute(
                "UPDATE approvals SET reminded_at = ?1
                 WHERE id = ?2 AND reminded_at IS NULL AND status = 'pending'",
                params![at, id.as_str()],
            )
            .map_err(|e| format!("claim reminder: {e}"))?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        commit_live_write(tx)?;
        Ok(n > 0)
    }

    /// Fresh push authority without writable initialization or migrations.
    pub(crate) fn get_readonly(home: &Path, id: &ApprovalId) -> Result<Option<ApprovalRecord>, String> {
        let conn = crate::review_evidence::audience::readonly_db(&duduclaw_core::private_sqlite::approvals_db_path(&home))?;
        conn.query_row(
            "SELECT id, agent_id, action_kind, summary, payload, status,
                    created_at, decided_at, decided_by, ttl_seconds,
                    notify_channel, notify_chat_id, reminded_at, simulation,
                    request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
             FROM approvals WHERE id = ?1",
            params![id.as_str()],
            row_to_record,
        )
        .optional()
        .map_err(|e| format!("get approval: {e}"))
    }

    pub(super) async fn get(&self, id: &ApprovalId) -> Result<Option<ApprovalRecord>, String> {
        let conn = self.conn.lock().await;
        verify_live_io()?;
        conn.query_row(
            "SELECT id, agent_id, action_kind, summary, payload, status,
                    created_at, decided_at, decided_by, ttl_seconds,
                    notify_channel, notify_chat_id, reminded_at, simulation,
                    request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
             FROM approvals WHERE id = ?1",
            params![id.as_str()],
            row_to_record,
        )
        .optional()
        .map_err(|e| format!("get approval: {e}"))
    }

    /// Transition a pending row to a terminal status. The
    /// `WHERE status = 'pending'` guard makes this idempotent-safe and
    /// closes the two-decider race — returns rows affected (0 = not
    /// pending / not found).
    pub(super) async fn decide_if_pending(
        &self,
        id: &ApprovalId,
        status: ApprovalStatus,
        decided_by: &str,
        decided_at: &str,
    ) -> Result<usize, String> {
        self.decide_if_pending_inner(id, status, decided_by, decided_at, None).await
    }

    /// The ledger, receipt consumption and approval status share approvals.db.
    /// Only the caller-verified ChatAdmin decision path may supply an entry.
    pub(super) async fn decide_if_pending_with_ledger(
        &self,
        id: &ApprovalId,
        approve: bool,
        entry: &chat_admin::LedgerEntry,
        decided_at: &str,
    ) -> Result<usize, String> {
        let status = if approve { ApprovalStatus::Approved } else { ApprovalStatus::Denied };
        self.decide_if_pending_inner(
            id, status, &entry.decided_by().to_string(), decided_at, Some(entry),
        ).await
    }

    /// Shared by ordinary and leased writes, inside the status transaction.
    fn validate_chat_decision(&self, rec: &ApprovalRecord, entry: &chat_admin::LedgerEntry) -> Result<(), String> {
        // Re-read classification and binding under the write lock.
        // Live Admin/proof checks belong to the decision service.
        if !matches!(chat_admin::tier(rec), chat_admin::Tier::T1 | chat_admin::Tier::T2) {
            return Err("chat-admin decisions refuse T3 approvals".into());
        }
        if rec.binding.is_some() || rec.request_kind != RequestKind::Approval {
            return Err("bound requests require authenticated decision context".into());
        }
        if entry.step_required && entry.step == chat_admin::ledger::Step::Tap {
            return Err("chat-admin decision requires step-up".into());
        }
        let digest = match self.db_path.as_ref().and_then(|path| duduclaw_core::private_sqlite::database_home(path)) {
            Some(home) => decision_digest_at(home, rec),
            None => decision_digest(rec),
        };
        if entry.digest != digest {
            return Err("approval digest mismatch; refetch the approval before deciding".into());
        }
        Ok(())
    }

    /// Bound decisions have their own gates; never relax the unbound writer.
    /// Called before and inside resolve_bound's transaction. No store re-locks.
    pub(super) fn validate_bound_chat_decision(
        &self, rec: &ApprovalRecord, entry: &chat_admin::LedgerEntry,
    ) -> Result<(), String> {
        let home = self.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home)
            .ok_or("chat-admin bound decisions require durable identity")?;
        if crate::google_identity::member_card::is_member_card(rec) {
            return Err("Only the requesting member may confirm".into());
        }
        if rec.action_kind == crate::admin_ai::card::ACTION_KIND
            && !crate::admin_ai::may_decide(home, rec, &entry.user_id.to_string()) {
            return Err(crate::admin_ai::REFUSAL.into());
        }
        // chat_tier also excludes live mail-requester-eligible egress cards.
        if !matches!(chat_admin::chat_tier(Some(home), rec), chat_admin::Tier::T1 | chat_admin::Tier::T2) {
            return Err("chat-admin decisions refuse T3 approvals".into());
        }
        if rec.binding.is_none() || rec.request_kind != RequestKind::Approval {
            return Err("chat-admin bound decisions require a bound approval".into());
        }
        if entry.step_required && entry.step == chat_admin::ledger::Step::Tap {
            return Err("chat-admin decision requires step-up".into());
        }
        // Identical to the dashboard digest: activation facts include live
        // pricing. A bare decision_digest would omit those displayed facts.
        if entry.digest != decision_digest_at(home, rec) {
            return Err("approval digest mismatch; refetch the approval before deciding".into());
        }
        Ok(())
    }

    async fn decide_if_pending_inner(
        &self,
        id: &ApprovalId,
        status: ApprovalStatus,
        decided_by: &str,
        decided_at: &str,
        ledger: Option<&chat_admin::LedgerEntry>,
    ) -> Result<usize, String> {
        let (n, rec) = {
            let mut conn = self.conn.lock().await;
            verify_live_io()?;
            duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
            let tx = begin_live_write(&mut conn)?;
            duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
            let rec = record_in_connection(&tx, id)?;
            // Check inside the same write transaction as the decision: a
            // concurrent privacy scrub cannot change the reviewed payload.
            if let Some(rec) = &rec {
                if status != ApprovalStatus::Expired {
                    if rec.status != ApprovalStatus::Pending || rec.is_stale(Utc::now()) {
                        return Ok(0);
                    }
                    check_expected_digest(rec)?;
                }
                if let Some(entry) = ledger {
                    self.validate_chat_decision(rec, entry)?;
                }
            }
            let n = tx.execute(
                &format!("UPDATE approvals
                 SET status = ?1, decided_by = ?2, decided_at = ?3
                 WHERE id = ?4 AND status = 'pending'
                 AND {live_origin}
                 AND {no_live_lease}
                AND (?1 NOT IN ('approved','denied','answered') OR
                      (julianday(created_at) IS NOT NULL
                       AND julianday(?3) < julianday(created_at) + ttl_seconds / 86400.0))",
                    live_origin = super::turn_origin::LIVE_ORIGIN_SQL,
                    no_live_lease = no_live_lease_sql("?3")),
                params![status.as_str(), decided_by, decided_at, id.as_str()],
            ).map_err(|e| format!("decide approval: {e}"))?;
            if n > 0 && let Some(entry) = ledger {
                chat_admin::ledger::insert_and_consume(&tx, id, status.is_granted(), entry, decided_at)?;
            }
            if n == 1 { super::lifecycle::record_resolution(&tx, id, status)?; }
            duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
            commit_live_write(tx)?;
            (n, rec)
        };
        if n > 0 {
            if let Some(rec) = rec {
                let event = if status == ApprovalStatus::Expired {
                    "approval.expired"
                } else {
                    "approval.decided"
                };
                self.emit_lifecycle(event, &rec, status).await;
            }
        }
        Ok(n)
    }

    /// RM-027: take the exclusive decision lease on a row that is pending,
    /// inside its TTL and not leased by anyone else (one atomic UPDATE).
    /// While the lease lives, [`Self::decide_if_pending`] — the TTL sweep,
    /// `poll`, plain deciders and `withdraw` — leaves the row alone.
    pub(super) async fn take_lease(&self, id: &ApprovalId, token: &str, now: &str, until: &str) -> Result<bool, String> {
        let conn = self.conn.lock().await;
        let n = conn
            .execute(
                &format!(
                    "UPDATE approvals SET lease_token = ?1, lease_until = ?2
                     WHERE id = ?3 AND status = 'pending'
                     AND {no_live_lease}
                     AND julianday(created_at) IS NOT NULL
                     AND julianday(?4) < julianday(created_at) + ttl_seconds / 86400.0",
                    no_live_lease = no_live_lease_sql("?4"),
                ),
                params![token, until, id.as_str(), now],
            )
            .map_err(|e| format!("take decision lease: {e}"))?;
        Ok(n > 0)
    }

    /// Extend a lease the caller still holds — only while it is live, the row
    /// is pending and the approval is still inside its TTL.
    pub(super) async fn renew_lease(&self, id: &ApprovalId, token: &str, now: &str, until: &str) -> Result<bool, String> {
        let conn = self.conn.lock().await;
        let n = conn
            .execute(
                "UPDATE approvals SET lease_until = ?1
                 WHERE id = ?2 AND status = 'pending' AND lease_token = ?3
                 AND julianday(lease_until) IS NOT NULL AND julianday(lease_until) > julianday(?4)
                 AND julianday(created_at) IS NOT NULL
                 AND julianday(?4) < julianday(created_at) + ttl_seconds / 86400.0",
                params![until, id.as_str(), token, now],
            )
            .map_err(|e| format!("renew decision lease: {e}"))?;
        Ok(n > 0)
    }

    /// RM-027 round 4: extend a lease the caller still holds **without**
    /// re-judging the TTL — only while the lease is live and the row pending.
    /// For a holder that already passed its final in-TTL check and is
    /// committing its side effect: the TTL sweep must stay off the row until
    /// the terminal decision lands ([`Self::decide_leased`] does not re-judge
    /// the TTL either).
    pub(super) async fn extend_lease(&self, id: &ApprovalId, token: &str, now: &str, until: &str) -> Result<bool, String> {
        let conn = self.conn.lock().await;
        let n = conn
            .execute(
                "UPDATE approvals SET lease_until = ?1
                 WHERE id = ?2 AND status = 'pending' AND lease_token = ?3
                 AND julianday(lease_until) IS NOT NULL AND julianday(lease_until) > julianday(?4)",
                params![until, id.as_str(), token, now],
            )
            .map_err(|e| format!("extend decision lease: {e}"))?;
        Ok(n > 0)
    }

    /// Drop a lease the caller holds (no-op when it is no longer theirs).
    pub(super) async fn release_lease(&self, id: &ApprovalId, token: &str) -> Result<(), String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE approvals SET lease_token = NULL, lease_until = NULL WHERE id = ?1 AND lease_token = ?2",
            params![id.as_str(), token],
        )
        .map_err(|e| format!("release decision lease: {e}"))?;
        Ok(())
    }

    /// Record the terminal decision under a lease the caller still holds.
    /// The TTL is not re-judged here: the lease was taken (and renewed after
    /// the caller's own wait) inside the TTL, and it kept the sweep away.
    pub(super) async fn decide_leased(
        &self,
        id: &ApprovalId,
        token: &str,
        status: ApprovalStatus,
        decided_by: &str,
        decided_at: &str,
    ) -> Result<usize, String> {
        self.decide_leased_inner(id, token, status, decided_by, decided_at, None).await
    }

    pub(super) async fn decide_leased_with_ledger(
        &self, id: &ApprovalId, token: &str, approve: bool,
        entry: &chat_admin::LedgerEntry, decided_at: &str,
    ) -> Result<usize, String> {
        let status = if approve { ApprovalStatus::Approved } else { ApprovalStatus::Denied };
        self.decide_leased_inner(id, token, status, &entry.decided_by().to_string(), decided_at, Some(entry)).await
    }

    async fn decide_leased_inner(
        &self, id: &ApprovalId, token: &str, status: ApprovalStatus,
        decided_by: &str, decided_at: &str, ledger: Option<&chat_admin::LedgerEntry>,
    ) -> Result<usize, String> {
        let (n, rec) = {
            let mut conn = self.conn.lock().await;
            let tx = begin_live_write(&mut conn)?;
            let rec = record_in_connection(&tx, id)?;
            match &rec {
                Some(r) if r.status == ApprovalStatus::Pending => {
                    check_expected_digest(r)?;
                    if let Some(entry) = ledger { self.validate_chat_decision(r, entry)?; }
                }
                _ => return Ok(0),
            }
            let n = tx.execute(
                &format!("UPDATE approvals
                 SET status = ?1, decided_by = ?2, decided_at = ?3, lease_token = NULL, lease_until = NULL
                 WHERE id = ?4 AND status = 'pending' AND lease_token = ?5
                 AND julianday(lease_until) IS NOT NULL AND julianday(?3) < julianday(lease_until)
                 AND {live_origin}",
                    live_origin = super::turn_origin::LIVE_ORIGIN_SQL),
                params![status.as_str(), decided_by, decided_at, id.as_str(), token],
            ).map_err(|e| format!("decide leased approval: {e}"))?;
            if n > 0 && let Some(entry) = ledger {
                chat_admin::ledger::insert_and_consume(&tx, id, status.is_granted(), entry, decided_at)?;
            }
            if n == 1 { super::lifecycle::record_resolution(&tx, id, status)?; }
            commit_live_write(tx)?;
            (n, rec)
        };
        if n > 0 && let Some(rec) = rec {
            self.emit_lifecycle("approval.decided", &rec, status).await;
        }
        Ok(n)
    }

    /// Every approval of one `action_kind`, any status (GDPR scrub).
    pub(super) async fn list_by_kind(&self, kind: &str) -> Result<Vec<ApprovalRecord>, String> {
        let conn = self.conn.lock().await;
        verify_live_io()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, agent_id, action_kind, summary, payload, status,
                        created_at, decided_at, decided_by, ttl_seconds,
                        notify_channel, notify_chat_id, reminded_at, simulation,
                        request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
                 FROM approvals WHERE action_kind = ?1 ORDER BY created_at ASC",
            )
            .map_err(|e| format!("prepare list_by_kind: {e}"))?;
        let rows = stmt
            .query_map(params![kind], row_to_record)
            .map_err(|e| format!("query list_by_kind: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect list_by_kind: {e}"))?;
        Ok(rows)
    }

    /// SR5 item 3: ids of every card of `agent_id` (exact) that is still open
    /// or approved-but-unconsumed (`pending` / `approved`), any kind.
    pub(super) async fn list_open_ids_for_agent(&self, agent_id: &str) -> Result<Vec<ApprovalId>, String> {
        let conn = self.conn.lock().await;
        verify_live_io()?;
        let mut stmt = conn
            .prepare("SELECT id FROM approvals WHERE agent_id = ?1 AND status IN ('pending','approved') ORDER BY created_at ASC")
            .map_err(|e| format!("prepare list_open_ids_for_agent: {e}"))?;
        let rows = stmt
            .query_map(params![agent_id], |row| row.get::<_, String>(0))
            .map_err(|e| format!("query list_open_ids_for_agent: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect list_open_ids_for_agent: {e}"))?;
        Ok(rows.into_iter().map(ApprovalId::from).collect())
    }

    /// Replace an approval's summary and payload (GDPR scrub). Status,
    /// decision and timestamps are untouched.
    pub(super) async fn replace_text(
        &self,
        id: &ApprovalId,
        summary: &str,
        payload: &Value,
    ) -> Result<usize, String> {
        require_credential_free_payload(payload)?;
        // End the transaction and connection guard's scope before any async readback.
        let result = {
            let mut connection = self.conn.lock().await;
            let conn = begin_live_write(&mut connection)?;
            verify_live_io()?;
            let result = conn.execute(
                "UPDATE approvals SET summary = ?1, payload = ?2, simulation = NULL,
                 status = CASE WHEN binding_json IS NOT NULL THEN 'invalidated' ELSE status END,
                 invalidated_reason = CASE WHEN binding_json IS NOT NULL THEN 'payload_scrubbed' ELSE invalidated_reason
                    END WHERE id = ?3",
                params![duduclaw_security::credential_detect::mask(&duduclaw_redaction::token::mask_tokens_for_display(summary)), masked_approval_value(payload).to_string(), id.as_str()],
            )
            .map_err(|e| format!("scrub approval: {e}"))?;
            commit_live_write(conn)?;
            result
        };
        if result > 0 && let Some(home) = self.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home) {
            match self.get(id).await {
                Ok(Some(rec)) if rec.status == ApprovalStatus::Invalidated => {
                    chat_admin::sync::spawn_expire(home.to_path_buf(), rec);
                }
                Ok(_) => (),
                Err(_) => warn!("chat-admin scrubbed card snapshot unavailable"),
            }
        }
        Ok(result)
    }

    /// Store only the first outcome, on the exact admin-AI card.
    pub(super) async fn set_execution_result_once(&self, id: &ApprovalId, result: &Value) -> Result<bool, String> {
        let mut conn = self.conn.lock().await;
        let tx = begin_live_write(&mut conn)?;
        let n = tx.execute(
            "UPDATE approvals SET execution_result=?1
             WHERE id=?2 AND action_kind=?3 AND execution_result IS NULL",
            params![result.to_string(), id.as_str(), crate::admin_ai::card::ACTION_KIND],
        ).map_err(|e| format!("store approval execution result: {e}"))?;
        commit_live_write(tx)?;
        Ok(n == 1)
    }

    pub(super) async fn list_decided(
        &self, agent_id: Option<&str>, action_kind: Option<&str>, limit: u32,
    ) -> Result<Vec<ApprovalRecord>, String> {
        if !(1..=100).contains(&limit) { return Err("invalid limit".into()); }
        let conn = self.conn.lock().await;
        verify_live_io()?;
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, action_kind, summary, payload, status,
                    created_at, decided_at, decided_by, ttl_seconds,
                    notify_channel, notify_chat_id, reminded_at, simulation,
                    request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
             FROM approvals WHERE status != 'pending'
               AND (?1 IS NULL OR agent_id=?1) AND (?2 IS NULL OR action_kind=?2)
             ORDER BY julianday(decided_at) DESC, created_at DESC, id DESC LIMIT ?3",
        ).map_err(|e| format!("prepare list_decided: {e}"))?;
        let rows = stmt.query_map(params![agent_id, action_kind, limit], row_to_record)
            .map_err(|e| format!("query list_decided: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect list_decided: {e}"))?;
        Ok(rows)
    }

    pub(super) async fn list_pending(
        &self,
        agent_id: Option<&str>,
    ) -> Result<Vec<ApprovalRecord>, String> {
        let conn = self.conn.lock().await;
        verify_live_io()?;
        match agent_id {
            Some(aid) => {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, agent_id, action_kind, summary, payload, status,
                                created_at, decided_at, decided_by, ttl_seconds,
                                notify_channel, notify_chat_id, reminded_at, simulation,
                                request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
                         FROM approvals
                         WHERE status = 'pending' AND agent_id = ?1
                         ORDER BY created_at ASC",
                    )
                    .map_err(|e| format!("prepare list_pending: {e}"))?;
                let rows = stmt
                    .query_map(params![aid], row_to_record)
                    .map_err(|e| format!("query list_pending: {e}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("collect list_pending: {e}"))?;
                Ok(rows)
            }
            None => {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, agent_id, action_kind, summary, payload, status,
                                created_at, decided_at, decided_by, ttl_seconds,
                                notify_channel, notify_chat_id, reminded_at, simulation,
                                request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
                         FROM approvals
                         WHERE status = 'pending'
                         ORDER BY created_at ASC",
                    )
                    .map_err(|e| format!("prepare list_pending: {e}"))?;
                let rows = stmt
                    .query_map([], row_to_record)
                    .map_err(|e| format!("query list_pending: {e}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("collect list_pending: {e}"))?;
                Ok(rows)
            }
        }
    }
}

fn row_to_record(row: &rusqlite::Row) -> rusqlite::Result<ApprovalRecord> {
    let payload_text: String = row.get(4)?;
    let payload: Value = serde_json::from_str(&payload_text).unwrap_or(Value::Null);
    let status_text: String = row.get(5)?;
    let simulation_text: Option<String> = row.get(13)?;
    let simulation = simulation_text.and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let binding = row
        .get::<_, Option<String>>(15)?
        .map(|s| {
            serde_json::from_str::<ExecutionBinding>(&s).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    15,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()?;
    let action_kind: String = row.get(2)?;
    if action_kind.starts_with("bound_") && binding.is_none() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(ApprovalRecord {
        id: ApprovalId::from(row.get::<_, String>(0)?),
        agent_id: row.get(1)?,
        action_kind: row.get(2)?,
        summary: row.get(3)?,
        payload,
        status: ApprovalStatus::from_db(&status_text),
        created_at: row.get(6)?,
        decided_at: row.get(7)?,
        decided_by: row.get(8)?,
        ttl_seconds: row.get(9)?,
        notify_channel: row.get(10)?,
        notify_chat_id: row.get(11)?,
        reminded_at: row.get(12)?,
        simulation,
        request_kind: RequestKind::from_db(&row.get::<_, String>(14)?),
        binding,
        answer: row
            .get::<_, Option<String>>(16)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        invalidated_reason: row.get(17)?,
        on_behalf_of: row.get(18)?,
        execution_result: row.get::<_, Option<String>>(19)?.map(|text| {
            serde_json::from_str(&text).map_err(|e| rusqlite::Error::FromSqlConversionFailure(
                19, rusqlite::types::Type::Text, Box::new(e)))
        }).transpose()?,
    })
}

/// RM-027: "nobody holds a live decision lease on this row at `now_param`"
/// (an unparseable `lease_until` counts as no lease).
fn no_live_lease_sql(now_param: &str) -> String {
    format!(
        "(lease_until IS NULL OR julianday(lease_until) IS NULL OR julianday(lease_until) <= julianday({now_param}))"
    )
}

// ── Broker ──────────────────────────────────────────────────

/// Read under the caller's transaction for an atomic expected-digest check.
pub(super) fn record_in_connection(conn: &Connection, id: &ApprovalId) -> Result<Option<ApprovalRecord>, String> {
    conn.query_row(
        "SELECT id, agent_id, action_kind, summary, payload, status,
                created_at, decided_at, decided_by, ttl_seconds,
                notify_channel, notify_chat_id, reminded_at, simulation,
                request_kind, binding_json, answer_json, invalidated_reason, on_behalf_of, execution_result
         FROM approvals WHERE id = ?1",
        params![id.as_str()],
        row_to_record,
    ).optional().map_err(|e| format!("read approval for decision: {e}"))
}

// ── SR5 item 3: cards bound to an employee incarnation ─────────────────

/// Refusal of a card whose employee was tombstoned (and maybe restored as a
/// new incarnation) since the card was created.
pub(crate) const INCARNATION_CHANGED: &str = "employee_incarnation_changed";

/// The confirmed incarnation of `agent` to store on a new card: protected
/// mode only (the F6h switch), `None` for an in-memory store, an agent
/// without a confirmed row (system, ephemeral, legacy) or outside protected
/// mode. A disabled (tombstoned) row still yields its incarnation, so a card
/// filed against it can never be consumed by a later restore. An unreadable
/// lifecycle index refuses the card (fail closed).
pub(crate) fn card_incarnation(home: Option<&Path>, agent: &str) -> Result<Option<u32>, String> {
    if !crate::isolation_label_stores::protected_active() {
        return Ok(None);
    }
    let Some(home) = home else { return Ok(None) };
    crate::isolation_label_stores::confirmed_incarnation(home, agent)
        .map(|row| row.map(|(incarnation, _disabled)| incarnation))
        .map_err(|_| crate::isolation_label_stores::LABEL_STATE_UNAVAILABLE.to_owned())
}

/// A card stored with incarnation `stored` may be consumed only while its
/// employee's confirmed row is live at that same incarnation. Checked
/// whenever a card carries one (regardless of the current mode).
pub(crate) fn card_incarnation_current(home: Option<&Path>, agent: &str, stored: i64) -> Result<(), String> {
    let home = home.ok_or_else(|| INCARNATION_CHANGED.to_owned())?;
    match crate::isolation_label_stores::confirmed_incarnation(home, agent) {
        Ok(Some((incarnation, false))) if i64::from(incarnation) == stored => Ok(()),
        Ok(_) => Err(INCARNATION_CHANGED.to_owned()),
        Err(_) => Err(crate::isolation_label_stores::LABEL_STATE_UNAVAILABLE.to_owned()),
    }
}

/// SR5 round 3 N2: refusal of a card without an incarnation (created before
/// SR5 or outside protected mode) for an employee that now has a confirmed
/// row while protected mode is on.
pub(crate) const INCARNATION_MISSING: &str = "employee_incarnation_missing";

/// SR5 round 3 N1/N2: the one consumption-time incarnation rule, used by all
/// three consumers of an approved card (`consume_approved`,
/// `action_grant::verify_and_consume`, the workflow `bound_human_approval`
/// operation authority).
///
/// - a stored incarnation: [`card_incarnation_current`];
/// - NULL, protected mode on and the employee has a confirmed row (live or
///   disabled): refused ([`INCARNATION_MISSING`]) — never fail-open;
/// - NULL otherwise (unprotected install, system / ephemeral / legacy agent,
///   in-memory store): allowed as before. An unreadable lifecycle index in
///   protected mode refuses.
///
/// `Err((reason, message))`: `reason` is what the card is invalidated with.
pub(crate) fn card_consumable(home: Option<&Path>, agent: &str, stored: Option<i64>)
    -> Result<(), (&'static str, String)> {
    if let Some(stored) = stored {
        return card_incarnation_current(home, agent, stored).map_err(|message| (INCARNATION_CHANGED, message));
    }
    if !crate::isolation_label_stores::protected_active() {
        return Ok(());
    }
    let Some(home) = home else { return Ok(()) };
    match crate::isolation_label_stores::confirmed_incarnation(home, agent) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err((INCARNATION_MISSING, INCARNATION_MISSING.to_owned())),
        Err(_) => Err((INCARNATION_MISSING, crate::isolation_label_stores::LABEL_STATE_UNAVAILABLE.to_owned())),
    }
}

/// SR5 round 3 N2: one-shot, idempotent invalidation of pre-SR5 cards. In
/// protected mode, every `pending` / `approved` card WITHOUT an incarnation
/// whose employee's confirmed row is disabled or has incarnation > 0 (the
/// card may predate a tombstone or restore it can no longer be tied to) is
/// invalidated with [`INCARNATION_MISSING`]. Re-running finds nothing more
/// (new cards of confirmed employees always carry an incarnation), so it is
/// safe at every store open; consumption-time [`card_consumable`] covers the
/// remaining (live, incarnation 0) NULL cards. Runs inside the caller's
/// schema transaction; touches no schema (the importer catalog is exact).
/// Returns the number of cards invalidated.
pub(crate) fn invalidate_unbound_cards(conn: &Connection, home: Option<&Path>) -> Result<usize, String> {
    if !crate::isolation_label_stores::protected_active() {
        return Ok(0);
    }
    let Some(home) = home else { return Ok(0) };
    let agents: Vec<String> = {
        let mut statement = conn.prepare(
            "SELECT DISTINCT agent_id FROM approvals
              WHERE employee_incarnation IS NULL AND status IN ('pending','approved') ORDER BY agent_id")
            .map_err(|e| format!("read unbound approvals: {e}"))?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| format!("read unbound approvals: {e}"))?;
        rows.collect::<Result<_, _>>().map_err(|e| format!("read unbound approvals: {e}"))?
    };
    let mut invalidated = 0;
    for agent in agents {
        let stale = match crate::isolation_label_stores::confirmed_incarnation(home, &agent) {
            Ok(Some((incarnation, disabled))) => disabled || incarnation > 0,
            Ok(None) => false,
            Err(_) => return Err(crate::isolation_label_stores::LABEL_STATE_UNAVAILABLE.to_owned()),
        };
        if stale {
            invalidated += conn.execute(
                "UPDATE approvals SET status='invalidated', invalidated_reason=?1
                  WHERE agent_id=?2 AND employee_incarnation IS NULL AND status IN ('pending','approved')",
                params![INCARNATION_MISSING, agent],
            ).map_err(|e| format!("invalidate unbound approvals: {e}"))?;
        }
    }
    Ok(invalidated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_proof_receipt_migration_upgrades_v186_shape_and_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        // The released approvals schema predates RM-028 receipt proof ids.
        conn.execute_batch("CREATE TABLE approvals (
            id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, action_kind TEXT NOT NULL,
            summary TEXT NOT NULL, payload TEXT NOT NULL DEFAULT '{}', status TEXT NOT NULL DEFAULT 'pending',
            created_at TEXT NOT NULL, decided_at TEXT, decided_by TEXT, ttl_seconds INTEGER NOT NULL DEFAULT 3600);").unwrap();
        ApprovalStore::init_schema(&conn).unwrap();
        // Also cover an unreleased receipt written before this fix.
        conn.execute("ALTER TABLE chat_admin_cards DROP COLUMN proof_id", []).unwrap();
        conn.execute("INSERT INTO chat_admin_cards
            (card_id,approval_id,purpose,user_id,channel,account,principal,dm,message_id,digest,tier,valid_until,status,sent_at)
            VALUES('legacy','request','rm028','user','telegram','telegram','123','123','42','digest','owner','2999','live','2026')", []).unwrap();
        for _ in 0..2 {
            ApprovalStore::init_schema(&conn).unwrap();
            let proof: Option<String> = conn.query_row("SELECT proof_id FROM chat_admin_cards WHERE card_id='legacy'", [], |r| r.get(0)).unwrap();
            assert!(proof.is_none());
        }
        conn.execute("UPDATE chat_admin_cards SET proof_id='new-proof' WHERE card_id='legacy'", []).unwrap();
        ApprovalStore::init_schema(&conn).unwrap();
        assert_eq!(conn.query_row("SELECT proof_id FROM chat_admin_cards WHERE card_id='legacy'", [], |r| r.get::<_, String>(0)).unwrap(), "new-proof");
    }

    #[test]
    fn migration_adds_nullable_execution_result_to_existing_approvals() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE approvals (
            id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, action_kind TEXT NOT NULL,
            summary TEXT NOT NULL, payload TEXT NOT NULL DEFAULT '{}',
            status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL,
            decided_at TEXT, decided_by TEXT, ttl_seconds INTEGER NOT NULL DEFAULT 3600);
            INSERT INTO approvals(id,agent_id,action_kind,summary,created_at)
            VALUES('old','a','mcp_call','old','2026-01-01T00:00:00Z');").unwrap();
        ApprovalStore::init_schema(&conn).unwrap();
        ApprovalStore::init_schema(&conn).unwrap();
        let rec = record_in_connection(&conn, &ApprovalId::from("old".to_owned())).unwrap().unwrap();
        assert_eq!(rec.summary, "old");
        assert_eq!(rec.execution_result, None);
    }

    #[test]
    fn schema_migration_failure_rolls_back_all_schema_changes() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE approval_authority_schema(version INTEGER NOT NULL);
            INSERT INTO approval_authority_schema VALUES(2);").unwrap();
        let error = ApprovalStore::init_schema(&conn).unwrap_err();
        assert!(error.contains("unsupported approval authority schema"), "{error}");
        assert!(conn.is_autocommit());
        let tables: Vec<String> = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
        ).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(tables, vec!["approval_authority_schema"]);
        conn.execute("UPDATE approval_authority_schema SET version=1", []).unwrap();
        ApprovalStore::init_schema(&conn).unwrap();
        ApprovalStore::init_schema(&conn).unwrap();
        assert!(conn.is_autocommit());
    }
}
