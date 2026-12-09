//! Encrypted native material and content-free mapping/ownership records.
//! Runtime adapters own call guards; they pass their completed call directory
//! here and remove that plaintext directory on every exit path.
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use zeroize::Zeroizing;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};

use super::seal::{EpochKey, OVERHEAD};
use crate::runtime::codex::owned_home;

pub(crate) const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const DATABASE: &str = "threads.db";
const MIGRATION: &str = "m188_native_threads_v1";
const MAX_DEPTH: usize = 32;

/// No DuDuClaw session id or generation is persisted. Native CLI UUIDs are
/// intentionally present, as required by the mapping and Grok ownership ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct NativeThreadRow {
    pub runtime: String,
    pub agent_id: String,
    pub session_key: String,
    pub native_id: String,
    pub gateway_epoch: Vec<u8>,
    pub base_digest: Vec<u8>,
    pub exec_digest: Vec<u8>,
    pub model: String,
    pub effort: String,
    pub cli_version: String,
    pub last_user_message_id: i64,
    pub last_assistant_message_id: i64,
    pub last_assistant_digest: Vec<u8>,
    pub summarized_through_turn: i64,
    pub created_at: String,
    pub last_used_at: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SealOutcome { Sealed, SkippedSizeCap }

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct GrokSpawnedSession {
    pub uuid: String,
    pub encoded_cwd: String,
    pub created_at: String,
}

pub(crate) struct OpenedSession {
    pub row: NativeThreadRow,
    // Authenticated, decompressed tar. Never write this intermediate to disk.
    archive: Zeroizing<Vec<u8>>,
}

impl OpenedSession {
    /// The destination must be a new/isolated call directory. Files are created
    /// exclusively; links, special entries and traversal paths are refused.
    /// On any error the caller must discard its entire call directory.
    pub(crate) fn restore(&self, destination: &Path) -> Result<(), String> {
        let root = Directory::open(destination)?;
        let mut tar = tar::Archive::new(self.archive.as_slice());
        let mut extracted_bytes = 0usize;
        for entry in tar.entries().map_err(io_error)? {
            let mut entry = entry.map_err(io_error)?;
            let path = entry.path().map_err(io_error)?.into_owned();
            let parts = archive_parts(&path)?;
            if excluded(&self.row.runtime, &path) { return Err("excluded native archive entry".into()); }
            let mut parent: Option<Directory> = None;
            for part in &parts[..parts.len() - 1] {
                parent = Some(parent.as_ref().unwrap_or(&root).child(part, true)?);
            }
            let parent = parent.as_ref().unwrap_or(&root);
            let name = parts.last().ok_or("invalid native archive entry")?;
            if entry.header().entry_type().is_dir() {
                parent.child(name, true)?;
            } else if entry.header().entry_type().is_file() {
                let mut file = parent.create_file(name)?;
                let mut chunk = [0u8; 8192];
                loop {
                    let count = entry.read(&mut chunk).map_err(io_error)?;
                    if count == 0 { break; }
                    extracted_bytes = extracted_bytes.checked_add(count)
                        .filter(|total| *total <= MAX_ARCHIVE_BYTES)
                        .ok_or("native archive exceeds size cap")?;
                    file.write_all(&chunk[..count]).map_err(io_error)?;
                }
                file.sync_all().map_err(io_error)?;
            } else { return Err("native archive contains a link or special entry".into()); }
        }
        root.verify()?;
        Ok(())
    }
}

// Connection and the epoch are kept private so writes cannot bypass the lock
// gate and callers cannot import keys from a tool-controlled source.
pub(crate) struct NativeSessionStore {
    home: PathBuf,
    root: Directory,
    pub(super) db: crate::fs_safe::sqlite::Connection,
    key: Arc<EpochKey>,
}

impl NativeSessionStore {
    pub(crate) fn open(home: &Path) -> Result<Self, String> {
        require_gateway(home)?;
        Self::open_with_epoch(home, EpochKey::gateway()?)
    }

    fn open_with_epoch(home: &Path, key: Arc<EpochKey>) -> Result<Self, String> {
        require_gateway(home)?;
        let root = Directory::open(home)?.child("run", true)?.child("native", true)?;
        #[cfg(unix)]
        let db = crate::fs_safe::sqlite::open(&root.path, DATABASE)?;
        #[cfg(not(unix))]
        let db = {
            // Keep the mandated path (not the generic Windows secure-db layout).
            // The existing opener pins and validates the local ACL chain.
            match root.create_file(DATABASE) {
                Ok(_) => {},
                Err(_) if root.regular_file_exists(DATABASE)? => {},
                Err(error) => return Err(error),
            }
            crate::fs_safe::sqlite::open_existing(&root.path, DATABASE,
                crate::fs_safe::sqlite::Access::ReadWrite)?
        };
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(db_error)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;")
            .map_err(db_error)?;
        m188_native_threads_v1(&db)?;
        root.verify()?;
        Ok(Self { home: home.to_owned(), root, db, key })
    }

    pub(crate) fn gateway_epoch(&self) -> &[u8; 32] { self.key.epoch() }

    pub(crate) fn session_key(&self, session: &str, generation: &str) -> Result<String, String> {
        self.key.session_key(session, generation)
    }

    pub(super) fn check(&self) -> Result<(), String> {
        require_gateway(&self.home)?;
        self.root.verify()
    }

    /// Replaces a successful turn. Even a failed/oversized replacement first
    /// invalidates the old row: a later turn must not silently resume stale state.
    /// session_key and gateway_epoch are always overwritten from trusted memory.
    pub(crate) fn save(&self, session: &str, generation: &str, row: NativeThreadRow,
        source: &Path) -> Result<SealOutcome, String> {
        let revision = super::sweep::revision(&self.home)?;
        self.save_guarded(session, generation, row, source, revision)
    }

    pub(crate) fn save_guarded(&self, session: &str, generation: &str, mut row: NativeThreadRow,
        source: &Path, revision: i64) -> Result<SealOutcome, String> {
        let _serial = super::sweep::serial()?;
        let requests = super::sweep::request_db(&self.home)?;
        let tx = requests.unchecked_transaction().map_err(db_error)?;
        // A write transaction serializes even an offline CLI forget request
        // with publication. Never seal a turn admitted before deletion.
        tx.execute("UPDATE native_cleanup_state SET revision=revision WHERE id=1", []).map_err(db_error)?;
        super::sweep::check_revision(&tx, revision)?;
        self.check()?;
        validate_identity(&row.runtime, &row.agent_id)?;
        validate_uuid(&row.native_id)?;
        row.session_key = self.key.session_key(session, generation)?;
        row.gateway_epoch = self.key.epoch().to_vec();
        self.remove_key_unlocked(&row.runtime, &row.agent_id, &row.session_key)?;
        self.db.execute("INSERT OR REPLACE INTO native_thread_sessions(runtime,agent_id,session_key,session_tag)
            VALUES (?1,?2,?3,?4)", params![row.runtime, row.agent_id, row.session_key,
                super::sweep::session_tag(session)]).map_err(db_error)?;
        let Some(archive) = pack(source, &row.runtime)? else { return Ok(SealOutcome::SkippedSizeCap); };
        let result = self.save_archive(row, &archive)?;
        tx.commit().map_err(db_error)?;
        Ok(result)
    }

    /// The runtime seals before chat delivery assigns an assistant row id.
    /// Bind that id only after the chat layer verifies the exact persisted
    /// user/assistant pair and digest. Re-authenticate all metadata in memory.
    pub(crate) fn bind_assistant(&self, opened: &mut OpenedSession, assistant_id: i64) -> Result<(), String> {
        let _serial = super::sweep::serial()?;
        let requests = super::sweep::request_db(&self.home)?;
        let tx = requests.unchecked_transaction().map_err(db_error)?;
        tx.execute("UPDATE native_cleanup_state SET revision=revision WHERE id=1", []).map_err(db_error)?;
        let revision = tx.query_row("SELECT revision FROM native_cleanup_state WHERE id=1", [], |r| r.get(0)).map_err(db_error)?;
        super::sweep::check_revision(&tx, revision)?;
        self.check()?;
        let still_present: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM native_threads
            WHERE runtime=?1 AND agent_id=?2 AND session_key=?3 AND native_id=?4
            AND last_user_message_id=?5)", params![opened.row.runtime, opened.row.agent_id,
                opened.row.session_key, opened.row.native_id, opened.row.last_user_message_id],
            |r| r.get(0)).map_err(db_error)?;
        if !still_present { return Err("native session was deleted".into()); }
        if opened.row.last_assistant_message_id != 0 || assistant_id <= opened.row.last_user_message_id
            || opened.row.last_assistant_digest.len() != 32 { return Err("invalid native assistant anchor".into()); }
        let mut row = opened.row.clone();
        row.last_assistant_message_id = assistant_id;
        self.save_archive(row.clone(), &opened.archive)?;
        opened.row = row;
        tx.commit().map_err(db_error)?;
        Ok(())
    }

    fn save_archive(&self, row: NativeThreadRow, archive: &[u8]) -> Result<SealOutcome, String> {
        // Store the tar archive with gzip; the size cap applies to its uncompressed contents.
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(archive).map_err(io_error)?;
        let compressed = Zeroizing::new(encoder.finish().map_err(io_error)?);
        if compressed.len() > MAX_ARCHIVE_BYTES { return Ok(SealOutcome::SkippedSizeCap); }
        let blob = self.key.seal(&row.aad()?, &compressed)?;
        self.check()?;
        let dir = self.root.child(&row.runtime, true)?.child(&row.agent_id, true)?;
        let name = format!("{}.seal", row.session_key);
        dir.publish(&name, &blob)?;
        // Publishing before the row leaves at most an orphan encrypted file on
        // failure/crash. It can never publish a row pointing to partial plaintext.
        self.db.execute("INSERT OR REPLACE INTO native_threads
            (runtime, agent_id, session_key, native_id, gateway_epoch, base_digest, exec_digest,
             model, effort, cli_version, last_user_message_id, last_assistant_message_id,
             last_assistant_digest, summarized_through_turn, created_at, last_used_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![row.runtime, row.agent_id, row.session_key, row.native_id, row.gateway_epoch,
                row.base_digest, row.exec_digest, row.model, row.effort, row.cli_version,
                row.last_user_message_id, row.last_assistant_message_id, row.last_assistant_digest,
                row.summarized_through_turn, row.created_at, row.last_used_at]).map_err(db_error)?;
        Ok(SealOutcome::Sealed)
    }

    /// Returns metadata only together with its authenticated archive. No caller
    /// should use an unauthenticated SQLite row to make an eligibility decision.
    pub(crate) fn load(&self, runtime: &str, agent: &str, session: &str,
        generation: &str) -> Result<Option<OpenedSession>, String> {
        self.check()?;
        validate_identity(runtime, agent)?;
        let requests = super::sweep::request_db(&self.home)?;
        super::sweep::check_revision(&requests, super::sweep::revision(&self.home)?)?;
        let key = self.key.session_key(session, generation)?;
        let row = self.db.query_row("SELECT runtime,agent_id,session_key,native_id,gateway_epoch,
            base_digest,exec_digest,model,effort,cli_version,last_user_message_id,
            last_assistant_message_id,last_assistant_digest,summarized_through_turn,created_at,last_used_at
            FROM native_threads WHERE runtime=?1 AND agent_id=?2 AND session_key=?3",
            params![runtime, agent, key], NativeThreadRow::from_sql).optional().map_err(db_error)?;
        let Some(row) = row else { return Ok(None); };
        if row.gateway_epoch.as_slice() != self.key.epoch().as_slice() { return Ok(None); }
        validate_uuid(&row.native_id)?;
        let dir = self.root.child(runtime, false)?.child(agent, false)?;
        let file = dir.open_file(&format!("{key}.seal"))?;
        let blob = read_bounded(file, MAX_ARCHIVE_BYTES + OVERHEAD)?
            .ok_or("native session seal exceeds size cap")?;
        let compressed = self.key.open(&row.aad()?, &blob)?;
        // Bound decompression before parsing tar to protect against gzip bombs.
        let decoder = GzDecoder::new(compressed.as_slice());
        let archive = read_bounded(decoder, MAX_ARCHIVE_BYTES)?.ok_or("native archive exceeds size cap")?;
        self.check()?;
        Ok(Some(OpenedSession { row, archive }))
    }

    /// Preserve the closed epoch/seal failure distinction for resume telemetry.
    pub(crate) fn load_for_resume(&self, runtime: &str, agent: &str, session: &str,
        generation: &str) -> Result<Option<OpenedSession>, super::MismatchReason> {
        use super::MismatchReason as R;
        self.check().map_err(|_| R::SealInvalid)?;
        let key = self.session_key(session, generation).map_err(|_| R::SealInvalid)?;
        let epoch: Option<Vec<u8>> = self.db.query_row(
            "SELECT gateway_epoch FROM native_threads WHERE runtime=?1 AND agent_id=?2 AND session_key=?3",
            params![runtime, agent, key], |r| r.get(0)).optional().map_err(|_| R::SealInvalid)?;
        if epoch.as_ref().is_some_and(|epoch| epoch.as_slice() != self.gateway_epoch()) {
            return Err(R::EpochChanged);
        }
        self.load(runtime, agent, session, generation).map_err(|_| R::SealInvalid)
    }

    pub(crate) fn record_resume(&self, agent: &str, decision: super::ResumeDecision) -> Result<(), String> {
        self.check()?;
        safe_component(agent)?;
        let resumed = i64::from(decision == super::ResumeDecision::Resumed);
        self.db.execute("INSERT INTO native_resume_daily(agent_id,day,resumed,restarted,reason,count)
            VALUES (?1,?2,?3,?4,?5,1) ON CONFLICT(agent_id,day,reason) DO UPDATE SET
            resumed=resumed+excluded.resumed,restarted=restarted+excluded.restarted,count=count+1",
            params![agent, chrono::Utc::now().format("%Y-%m-%d").to_string(), resumed, 1-resumed, decision.labels().1])
            .map_err(db_error)?;
        Ok(())
    }

    pub(crate) fn resume_stats(&self, agent: &str) -> Result<super::NativeResumeStats, String> {
        self.check()?;
        let since = (chrono::Utc::now().date_naive() - chrono::Duration::days(6)).to_string();
        let mut stmt = self.db.prepare("SELECT reason,SUM(count),SUM(resumed) FROM native_resume_daily
            WHERE agent_id=?1 AND day>=?2 GROUP BY reason ORDER BY SUM(count) DESC,reason")
            .map_err(db_error)?;
        let mut stats = super::NativeResumeStats::default();
        let rows = stmt.query_map(params![agent, since], |r| Ok((r.get::<_, String>(0)?,
            r.get::<_, u64>(1)?, r.get::<_, u64>(2)?))).map_err(db_error)?;
        for row in rows {
            let (reason, count, resumed) = row.map_err(db_error)?;
            stats.turns += count;
            stats.resumed += resumed;
            if !reason.is_empty() {
                let reason = serde_json::from_value(serde_json::Value::String(reason)).map_err(|_| "invalid native counter reason")?;
                stats.top_reasons.push(super::types::ReasonCount { reason, count });
            }
        }
        Ok(stats)
    }

    /// Hashed-key form also serves the later retention sweep without storing
    /// session ids. Only fixed runtime/agent components and lowercase HMACs pass.
    pub(crate) fn remove_key(&self, runtime: &str, agent: &str, key: &str) -> Result<(), String> {
        let _serial = super::sweep::serial()?;
        self.remove_key_unlocked(runtime, agent, key)
    }

    pub(super) fn remove_key_unlocked(&self, runtime: &str, agent: &str, key: &str) -> Result<(), String> {
        self.check()?;
        validate_identity(runtime, agent)?;
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err("invalid native session key".into());
        }
        self.db.execute("DELETE FROM native_threads WHERE runtime=?1 AND agent_id=?2 AND session_key=?3",
            params![runtime, agent, key]).map_err(db_error)?;
        if let Some(runtime_dir) = self.root.child_if_exists(runtime)? {
            if let Some(dir) = runtime_dir.child_if_exists(agent)? {
                dir.unlink(&format!("{key}.seal"))?;
            }
        }
        Ok(())
    }

    pub(crate) fn record_grok_spawn(&self, uuid: &str, encoded_cwd: &str) -> Result<(), String> {
        self.check()?;
        validate_uuid(uuid)?;
        safe_component(encoded_cwd)?;
        self.db.execute("INSERT OR IGNORE INTO grok_spawned_sessions(uuid,encoded_cwd,created_at)
            VALUES (?1,?2,?3)", params![uuid, encoded_cwd, chrono::Utc::now().to_rfc3339()]).map_err(db_error)?;
        Ok(())
    }

    pub(crate) fn grok_spawned_sessions(&self) -> Result<Vec<GrokSpawnedSession>, String> {
        self.check()?;
        let mut query = self.db.prepare("SELECT uuid,encoded_cwd,created_at FROM grok_spawned_sessions")
            .map_err(db_error)?;
        let rows = query.query_map([], |r| Ok(GrokSpawnedSession {
            uuid: r.get(0)?, encoded_cwd: r.get(1)?, created_at: r.get(2)?,
        })).map_err(db_error)?.collect::<Result<Vec<_>, _>>().map_err(db_error)?;
        for row in &rows { validate_uuid(&row.uuid)?; safe_component(&row.encoded_cwd)?; }
        Ok(rows)
    }

    pub(crate) fn forget_grok_spawn(&self, uuid: &str, encoded_cwd: &str) -> Result<(), String> {
        self.check()?;
        validate_uuid(uuid)?;
        safe_component(encoded_cwd)?;
        self.db.execute("DELETE FROM grok_spawned_sessions WHERE uuid=?1 AND encoded_cwd=?2",
            params![uuid, encoded_cwd]).map_err(db_error)?;
        Ok(())
    }
}

impl NativeThreadRow {
    fn aad(&self) -> Result<Vec<u8>, String> {
        // JSON's string boundaries make the tuple unambiguous. Authenticate
        // eligibility metadata too: a writable mapping must not forge digests.
        serde_json::to_vec(&("duduclaw/native/v1", self)).map_err(|_| "invalid native metadata".into())
    }

    fn from_sql(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self { runtime:r.get(0)?, agent_id:r.get(1)?, session_key:r.get(2)?, native_id:r.get(3)?,
            gateway_epoch:r.get(4)?, base_digest:r.get(5)?, exec_digest:r.get(6)?, model:r.get(7)?,
            effort:r.get(8)?, cli_version:r.get(9)?, last_user_message_id:r.get(10)?,
            last_assistant_message_id:r.get(11)?, last_assistant_digest:r.get(12)?,
            summarized_through_turn:r.get(13)?, created_at:r.get(14)?, last_used_at:r.get(15)? })
    }
}

fn m188_native_threads_v1(db: &rusqlite::Connection) -> Result<(), String> {
    let tx = db.unchecked_transaction().map_err(db_error)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS native_threads (
        runtime TEXT NOT NULL, agent_id TEXT NOT NULL, session_key TEXT NOT NULL,
        native_id TEXT NOT NULL, gateway_epoch BLOB NOT NULL, base_digest BLOB NOT NULL,
        exec_digest BLOB NOT NULL, model TEXT NOT NULL, effort TEXT NOT NULL, cli_version TEXT NOT NULL,
        last_user_message_id INTEGER NOT NULL, last_assistant_message_id INTEGER NOT NULL,
        last_assistant_digest BLOB NOT NULL, summarized_through_turn INTEGER NOT NULL,
        created_at TEXT NOT NULL, last_used_at TEXT NOT NULL, PRIMARY KEY(runtime,agent_id,session_key));
        CREATE TABLE IF NOT EXISTS native_thread_sessions (
            runtime TEXT NOT NULL, agent_id TEXT NOT NULL, session_key TEXT NOT NULL,
            session_tag TEXT NOT NULL, PRIMARY KEY(runtime,agent_id,session_key));
        CREATE INDEX IF NOT EXISTS native_thread_sessions_tag ON native_thread_sessions(session_tag);
        CREATE TABLE IF NOT EXISTS grok_spawned_sessions (
            uuid TEXT NOT NULL, encoded_cwd TEXT NOT NULL, created_at TEXT NOT NULL,
            PRIMARY KEY(uuid,encoded_cwd));
        CREATE TABLE IF NOT EXISTS native_resume_daily (
            agent_id TEXT NOT NULL, day TEXT NOT NULL, resumed INTEGER NOT NULL,
            restarted INTEGER NOT NULL, reason TEXT NOT NULL, count INTEGER NOT NULL,
            PRIMARY KEY(agent_id,day,reason));
        CREATE TABLE IF NOT EXISTS native_schema_migrations (name TEXT PRIMARY KEY);")
        .map_err(db_error)?;
    tx.execute("INSERT OR IGNORE INTO native_schema_migrations(name) VALUES (?1)", [MIGRATION])
        .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

fn require_gateway(home: &Path) -> Result<(), String> {
    if duduclaw_core::gateway_instance::held(home) { Ok(()) }
    else { Err("native store requires the gateway lock".into()) }
}

fn validate_identity(runtime: &str, agent: &str) -> Result<(), String> {
    if !matches!(runtime, "codex" | "grok") { return Err("unsupported native runtime".into()); }
    safe_component(agent)
}

fn validate_uuid(value: &str) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(value).map_err(|_| "invalid native UUID")?;
    if uuid.hyphenated().to_string() != value { return Err("invalid native UUID".into()); }
    Ok(())
}

fn safe_component(value: &str) -> Result<(), String> {
    // Apply the same portable component rules on every platform, including
    // Win32 aliases/ADS, so an archive cannot acquire a new meaning on restore.
    let stem = value.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix)
            .is_some_and(|tail| matches!(tail, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")));
    if value.is_empty() || value.len() > 255 || matches!(value, "." | "..")
        || value.ends_with(['.', ' ']) || device
        || value.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
        return Err("invalid native path component".into());
    }
    Ok(())
}

// Never include a path, SQL value, session id or plaintext in an error.
fn io_error(_: io::Error) -> String { "native session filesystem operation failed".into() }
fn db_error(_: rusqlite::Error) -> String { "native session database operation failed".into() }

fn read_bounded(reader: impl Read, cap: usize) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    let mut bytes = Zeroizing::new(Vec::new());
    reader.take(cap as u64 + 1).read_to_end(&mut bytes).map_err(io_error)?;
    Ok((bytes.len() <= cap).then_some(bytes))
}

fn excluded(runtime: &str, path: &Path) -> bool {
    runtime == "codex" && path.file_name().and_then(OsStr::to_str).is_some_and(|name|
        matches!(name, "auth.json" | "AGENTS.md" | owned_home::LOCK_FILE)
            || path.extension() == Some(OsStr::new("lock")))
}

fn archive_parts(path: &Path) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        let Component::Normal(part) = component else { return Err("invalid native archive path".into()); };
        let part = part.to_str().ok_or("invalid native archive path")?;
        safe_component(part)?;
        parts.push(part);
    }
    if parts.is_empty() || parts.len() > MAX_DEPTH { return Err("invalid native archive depth".into()); }
    Ok(parts)
}

struct CappedTar { bytes: Zeroizing<Vec<u8>>, exceeded: bool }
impl Write for CappedTar {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_ARCHIVE_BYTES.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::other("native archive size cap"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn pack(source: &Path, runtime: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    let dir = Directory::open(source)?;
    let mut buffer = CappedTar { bytes: Zeroizing::new(Vec::new()), exceeded: false };
    let result = {
        let mut tar = tar::Builder::new(&mut buffer);
        pack_dir(&dir, Path::new(""), runtime, &mut tar, 0).and_then(|()| tar.finish().map_err(io_error))
    };
    if buffer.exceeded { return Ok(None); }
    result?;
    Ok(Some(buffer.bytes))
}

fn pack_dir(dir: &Directory, prefix: &Path, runtime: &str, tar: &mut tar::Builder<&mut CappedTar>,
    depth: usize) -> Result<(), String> {
    if depth >= MAX_DEPTH { return Err("native archive nesting limit".into()); }
    for name in dir.list()? {
        safe_component(&name)?;
        let path = prefix.join(&name);
        if excluded(runtime, &path) { continue; }
        if dir.is_directory(&name)? {
            let child = dir.child(&name, false)?;
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0); header.set_mode(0o700); header.set_cksum();
            tar.append_data(&mut header, &path, io::empty()).map_err(io_error)?;
            pack_dir(&child, &path, runtime, tar, depth + 1)?;
        } else {
            let mut file = dir.open_file(&name)?;
            let size = file.metadata().map_err(io_error)?.len();
            if size > MAX_ARCHIVE_BYTES as u64 {
                tar.get_mut().exceeded = true;
                return Err("native archive size cap".into());
            }
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(size); header.set_mode(0o600); header.set_cksum();
            tar.append_data(&mut header, &path, (&mut file).take(size)).map_err(io_error)?;
            if file.metadata().map_err(io_error)?.len() != size {
                return Err("native archive changed while packing".into());
            }
        }
    }
    dir.verify()
}

/// Unix operations are relative to pinned directory descriptors. Windows
/// retains the existing owned_home path checks, including reparse refusal.
struct Directory {
    path: PathBuf,
    #[cfg(unix)]
    fd: owned_home::at::Dir,
    identity: duduclaw_core::path_compare::FileIdentity,
}

impl Directory {
    fn open(path: &Path) -> Result<Self, String> {
        check_ancestors(path)?;
        #[cfg(unix)]
        let fd = owned_home::at::Dir::open(path, false).map_err(io_error)?;
        let identity = duduclaw_core::path_compare::file_identity(path).map_err(io_error)?;
        let dir = Self { path: path.to_owned(), #[cfg(unix)] fd, identity };
        dir.verify()?;
        Ok(dir)
    }

    fn verify(&self) -> Result<(), String> {
        check_ancestors(&self.path)?;
        let identity = duduclaw_core::path_compare::file_identity(&self.path).map_err(io_error)?;
        if !identity.is_strong() || identity != self.identity { return Err("native directory changed".into()); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let live = std::fs::symlink_metadata(&self.path).map_err(io_error)?;
            let held = self.fd.file().metadata().map_err(io_error)?;
            if live.dev() != held.dev() || live.ino() != held.ino() {
                return Err("native directory changed".into());
            }
        }
        Ok(())
    }

    fn child(&self, name: &str, create: bool) -> Result<Self, String> {
        safe_component(name)?;
        self.verify()?;
        #[cfg(unix)]
        let fd = if create { owned_home::private_child(&self.fd, name).map_err(|_| "unsafe native directory")? }
            else { self.fd.child(OsStr::new(name)).map_err(io_error)? };
        let path = self.path.join(name);
        #[cfg(not(unix))]
        if create { owned_home::ensure_private_dir(&path).map_err(|_| "unsafe native directory")?; }
        check_ancestors(&path)?;
        let identity = duduclaw_core::path_compare::file_identity(&path).map_err(io_error)?;
        let dir = Self { path, #[cfg(unix)] fd, identity };
        dir.verify()?;
        Ok(dir)
    }

    fn child_if_exists(&self, name: &str) -> Result<Option<Self>, String> {
        safe_component(name)?;
        self.verify()?;
        match std::fs::symlink_metadata(self.path.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_error(e)),
            Ok(_) => self.child(name, false).map(Some),
        }
    }

    fn list(&self) -> Result<Vec<String>, String> {
        self.verify()?;
        #[cfg(unix)]
        let names = self.fd.list().map_err(io_error)?;
        #[cfg(not(unix))]
        let names = std::fs::read_dir(&self.path).map_err(io_error)?
            .map(|e| e.map(|e| e.file_name())).collect::<Result<Vec<_>, _>>().map_err(io_error)?;
        names.into_iter().map(|s| s.into_string().map_err(|_| "invalid native filename".into())).collect()
    }

    fn is_directory(&self, name: &str) -> Result<bool, String> {
        safe_component(name)?;
        self.verify()?;
        #[cfg(unix)]
        {
            let stat = self.fd.lstat(OsStr::new(name)).map_err(io_error)?;
            match stat.st_mode & libc::S_IFMT {
                libc::S_IFDIR => Ok(true), libc::S_IFREG => Ok(false),
                _ => Err("native material contains a link or special file".into()),
            }
        }
        #[cfg(not(unix))]
        {
            let meta = std::fs::symlink_metadata(self.path.join(name)).map_err(io_error)?;
            reject_reparse(&meta)?;
            if meta.is_dir() { Ok(true) } else { regular_file(&meta)?; Ok(false) }
        }
    }

    #[cfg(not(unix))]
    fn regular_file_exists(&self, name: &str) -> Result<bool, String> {
        self.verify()?;
        match std::fs::symlink_metadata(self.path.join(name)) {
            Ok(m) => { regular_file(&m)?; Ok(true) },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io_error(e)),
        }
    }

    fn open_file(&self, name: &str) -> Result<File, String> {
        safe_component(name)?;
        self.verify()?;
        #[cfg(unix)]
        let file = self.fd.open_file(OsStr::new(name)).map_err(io_error)?;
        #[cfg(not(unix))]
        let file = {
            regular_file(&std::fs::symlink_metadata(self.path.join(name)).map_err(io_error)?)?;
            File::open(self.path.join(name)).map_err(io_error)?
        };
        regular_file(&file.metadata().map_err(io_error)?)?;
        Ok(file)
    }

    fn create_file(&self, name: &str) -> Result<File, String> {
        safe_component(name)?;
        self.verify()?;
        #[cfg(unix)]
        let file = self.fd.create_file(OsStr::new(name), 0o600).map_err(io_error)?;
        #[cfg(not(unix))]
        let file = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(self.path.join(name)).map_err(io_error)?;
        Ok(file)
    }

    fn unlink(&self, name: &str) -> Result<(), String> {
        safe_component(name)?;
        self.verify()?;
        // unlink never follows a final symlink; never recurse into a directory.
        #[cfg(unix)]
        let result = self.fd.unlink(OsStr::new(name), false);
        #[cfg(not(unix))]
        let result = std::fs::remove_file(self.path.join(name));
        match result { Ok(()) => Ok(()), Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error(e)) }
    }

    fn publish(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        safe_component(name)?;
        let temporary = format!("{}.tmp", uuid::Uuid::new_v4());
        let result = (|| {
            let mut file = self.create_file(&temporary)?;
            file.write_all(bytes).map_err(io_error)?;
            file.sync_all().map_err(io_error)?;
            drop(file);
            self.verify()?;
            #[cfg(unix)]
            {
                self.fd.rename(OsStr::new(&temporary), OsStr::new(name)).map_err(io_error)?;
                self.fd.file().sync_all().map_err(io_error)?;
            }
            #[cfg(not(unix))]
            std::fs::rename(self.path.join(&temporary), self.path.join(name)).map_err(io_error)?;
            Ok(())
        })();
        if result.is_err() { let _ = self.unlink(&temporary); }
        result
    }
}

fn regular_file(meta: &Metadata) -> Result<(), String> {
    reject_reparse(meta)?;
    if !meta.is_file() { return Err("native material is not a regular file".into()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.uid() != nix::unistd::geteuid().as_raw() {
            return Err("unsafe native file owner or link count".into());
        }
    }
    Ok(())
}

fn reject_reparse(meta: &Metadata) -> Result<(), String> {
    if meta.file_type().is_symlink() { return Err("native store refuses symbolic links".into()); }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return Err("native store refuses reparse points".into()); }
    }
    Ok(())
}

fn check_ancestors(path: &Path) -> Result<(), String> {
    let absolute = std::path::absolute(path).map_err(io_error)?;
    for ancestor in absolute.ancestors() {
        let meta = std::fs::symlink_metadata(ancestor).map_err(io_error)?;
        #[cfg(target_os = "macos")]
        if matches!(ancestor.to_str(), Some("/tmp" | "/var" | "/etc")) {
            use std::os::unix::fs::MetadataExt;
            let target = Path::new("/private").join(ancestor.file_name().ok_or("invalid system alias")?);
            if meta.uid() == 0 && std::fs::canonicalize(ancestor).map_err(io_error)? == target { continue; }
        }
        reject_reparse(&meta)?;
        if !meta.is_dir() { return Err("native store parent is not a directory".into()); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "telegram:private:秘密-session-211-plaintext-sentinel#agent:employee";
    const GENERATION: &str = "2026-12-09T12:00:00Z";
    const NATIVE_ID: &str = "98d58135-4de4-46a5-863d-3bfcc4ca72b4";

    fn home() -> crate::fs_safe::GatewayTestHome {
        let home = crate::fs_safe::gateway_test_home();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        home
    }

    fn row() -> NativeThreadRow {
        NativeThreadRow {
            runtime: "codex".into(), agent_id: "employee".into(), session_key: String::new(),
            native_id: NATIVE_ID.into(), gateway_epoch: Vec::new(), base_digest: vec![1; 32],
            exec_digest: vec![2; 32], model: "test-model".into(), effort: "medium".into(),
            cli_version: "test-cli".into(), last_user_message_id: 1, last_assistant_message_id: 2,
            last_assistant_digest: vec![3; 32], summarized_through_turn: 0,
            created_at: GENERATION.into(), last_used_at: GENERATION.into(),
        }
    }

    fn source() -> tempfile::TempDir {
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("sessions")).unwrap();
        std::fs::write(source.path().join("sessions/turn.jsonl"), "private 對話 🌏\n").unwrap();
        std::fs::write(source.path().join("index.json"), "native index").unwrap();
        source
    }

    fn sealed_path(store: &NativeSessionStore) -> PathBuf {
        store.root.path.join("codex/employee")
            .join(format!("{}.seal", store.session_key(SESSION, GENERATION).unwrap()))
    }

    #[test]
    fn seal_roundtrip() {
        let home = home();
        let source = source();
        std::fs::write(source.path().join("auth.json"), "credential must not be archived").unwrap();
        std::fs::write(source.path().join("AGENTS.md"), "stale instructions").unwrap();
        std::fs::write(source.path().join(owned_home::LOCK_FILE), "lock").unwrap();
        std::fs::write(source.path().join("index.lock"), "lock").unwrap();
        let store = NativeSessionStore::open(home.path()).unwrap();
        assert_eq!(store.save(SESSION, GENERATION, row(), source.path()).unwrap(), SealOutcome::Sealed);
        let opened = store.load("codex", "employee", SESSION, GENERATION).unwrap().unwrap();
        assert_eq!(opened.row.gateway_epoch.as_slice(), store.gateway_epoch().as_slice());
        assert_eq!(opened.row.native_id, NATIVE_ID);
        let destination = tempfile::tempdir().unwrap();
        opened.restore(destination.path()).unwrap();
        assert_eq!(std::fs::read_to_string(destination.path().join("sessions/turn.jsonl")).unwrap(), "private 對話 🌏\n");
        assert_eq!(std::fs::read_to_string(destination.path().join("index.json")).unwrap(), "native index");
        for name in ["auth.json", "AGENTS.md", owned_home::LOCK_FILE, "index.lock"] {
            assert!(!destination.path().join(name).exists());
        }
        let key = store.session_key(SESSION, GENERATION).unwrap();
        drop(store);
        let reopened = NativeSessionStore::open(home.path()).unwrap();
        assert_eq!(reopened.session_key(SESSION, GENERATION).unwrap(), key);
        assert!(reopened.load("codex", "employee", SESSION, GENERATION).unwrap().is_some());
        let mut grok = row();
        grok.runtime = "grok".into();
        assert_eq!(reopened.save(SESSION, GENERATION, grok, source.path()).unwrap(), SealOutcome::Sealed);
        assert!(reopened.load("grok", "employee", SESSION, GENERATION).unwrap().is_some());
    }

    #[test]
    fn seal_rejects_tampered_blob() {
        let home = home();
        let source = source();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.save(SESSION, GENERATION, row(), source.path()).unwrap();
        let path = sealed_path(&store);
        let blob = std::fs::read(&path).unwrap();
        for index in [0, 8, 20, blob.len() - 1] {
            let mut corrupt = blob.clone();
            corrupt[index] ^= 1;
            std::fs::write(&path, corrupt).unwrap();
            assert!(store.load("codex", "employee", SESSION, GENERATION).is_err());
        }
        std::fs::write(&path, &blob[..12]).unwrap();
        assert!(store.load("codex", "employee", SESSION, GENERATION).is_err());
    }

    #[test]
    fn seal_rejects_other_session_aad() {
        let key = EpochKey::generate().unwrap();
        let mut original = row();
        original.session_key = key.session_key(SESSION, GENERATION).unwrap();
        original.gateway_epoch = key.epoch().to_vec();
        let blob = key.seal(&original.aad().unwrap(), b"private native material").unwrap();
        assert_eq!(key.open(&original.aad().unwrap(), &blob).unwrap().as_slice(), b"private native material");
        let mut variants = vec![original.clone(); 6];
        variants[0].runtime = "grok".into();
        variants[1].agent_id = "other-employee".into();
        variants[2].session_key = key.session_key("other-session", GENERATION).unwrap();
        variants[3].native_id = uuid::Uuid::new_v4().to_string();
        variants[4].session_key = key.session_key(SESSION, "new-generation").unwrap();
        variants[5].exec_digest[0] ^= 1;
        for altered in variants { assert!(key.open(&altered.aad().unwrap(), &blob).is_err()); }
        assert!(key.session_key("a\0b", "c").is_err());
        assert!(key.session_key("a", "b\0c").is_err());
    }

    #[test]
    fn epoch_change_invalidates() {
        let home = home();
        let source = source();
        let old_key = Arc::new(EpochKey::generate().unwrap());
        let old = NativeSessionStore::open_with_epoch(home.path(), old_key.clone()).unwrap();
        old.save(SESSION, GENERATION, row(), source.path()).unwrap();
        let opened = old.load("codex", "employee", SESSION, GENERATION).unwrap().unwrap();
        let blob = std::fs::read(sealed_path(&old)).unwrap();
        let old_hash = opened.row.session_key.clone();
        drop(old);
        let new_key = Arc::new(EpochKey::generate().unwrap());
        let new = NativeSessionStore::open_with_epoch(home.path(), new_key.clone()).unwrap();
        assert_ne!(old_key.epoch(), new.gateway_epoch());
        assert_ne!(old_hash, new.session_key(SESSION, GENERATION).unwrap());
        assert!(new.load("codex", "employee", SESSION, GENERATION).unwrap().is_none());
        assert!(new_key.open(&opened.row.aad().unwrap(), &blob).is_err());
        // Even rewriting the row's epoch cannot authenticate an old blob.
        let mut forged = opened.row;
        forged.gateway_epoch = new.gateway_epoch().to_vec();
        assert!(new_key.open(&forged.aad().unwrap(), &blob).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn store_refuses_symlinked_parent() {
        use std::os::unix::fs::symlink;
        for parent in ["run", "run/native", "run/native/codex", "run/native/codex/employee"] {
            let home = home();
            let outside = tempfile::tempdir().unwrap();
            let link = home.path().join(parent);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(outside.path(), &link).unwrap();
            let opened = NativeSessionStore::open(home.path());
            if matches!(parent, "run" | "run/native") {
                assert!(opened.is_err(), "{parent}");
            } else {
                let store = opened.unwrap();
                assert!(store.save(SESSION, GENERATION, row(), source().path()).is_err(), "{parent}");
            }
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn store_size_cap_skips_seal() {
        let home = home();
        let source = source();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.save(SESSION, GENERATION, row(), source.path()).unwrap();
        let large = File::create(source.path().join("sessions/oversized")).unwrap();
        large.set_len(MAX_ARCHIVE_BYTES as u64 + 1).unwrap();
        assert_eq!(store.save(SESSION, GENERATION, row(), source.path()).unwrap(), SealOutcome::SkippedSizeCap);
        assert!(!sealed_path(&store).exists());
        assert!(store.load("codex", "employee", SESSION, GENERATION).unwrap().is_none());
        let count: i64 = store.db.query_row("SELECT count(*) FROM native_threads", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn threads_db_migration_idempotent() {
        let home = home();
        let source = source();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.save(SESSION, GENERATION, row(), source.path()).unwrap();
        store.record_grok_spawn(NATIVE_ID, "-workspace-employee").unwrap();
        for _ in 0..3 { m188_native_threads_v1(&store.db).unwrap(); }
        let count: i64 = store.db.query_row("SELECT count(*) FROM native_schema_migrations WHERE name=?1",
            [MIGRATION], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
        let mode: String = store.db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        assert!(store.load("codex", "employee", SESSION, GENERATION).unwrap().is_some());
        let ledger = store.grok_spawned_sessions().unwrap();
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger[0].uuid, NATIVE_ID);
        store.forget_grok_spawn(NATIVE_ID, "wrong-cwd").unwrap();
        assert_eq!(store.grok_spawned_sessions().unwrap().len(), 1);
        store.forget_grok_spawn(NATIVE_ID, "-workspace-employee").unwrap();
        assert!(store.grok_spawned_sessions().unwrap().is_empty());
    }

    #[test]
    fn session_id_never_stored_plain() {
        let home = home();
        let source = source();
        // Even a native CLI file containing the host identity stays encrypted.
        std::fs::write(source.path().join("sessions/session.json"), SESSION).unwrap();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.save(SESSION, GENERATION, row(), source.path()).unwrap();
        fn inspect(path: &Path) {
            assert!(!path.to_string_lossy().contains(SESSION));
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { inspect(&path); } else {
                    let bytes = std::fs::read(path).unwrap();
                    assert!(!bytes.windows(SESSION.len()).any(|w| w == SESSION.as_bytes()));
                }
            }
        }
        // Inspect live WAL and SHM as well as the checkpointed main database.
        inspect(&store.root.path);
        store.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        inspect(&store.root.path);
        let mut query = store.db.prepare("PRAGMA table_info(native_threads)").unwrap();
        let names = query.query_map([], |r| r.get::<_, String>(1)).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap();
        assert!(!names.iter().any(|name| matches!(name.as_str(), "session_id" | "generation")));
        let key = store.session_key(SESSION, GENERATION).unwrap();
        assert_eq!(key.len(), 64);
        assert_eq!(sealed_path(&store).file_stem().unwrap(), key.as_str());
    }

    #[test]
    fn store_requires_gateway_lock() {
        let home = crate::fs_safe::gateway_test_home();
        assert!(NativeSessionStore::open(home.path()).is_err());
        assert!(!home.path().join("run/native").exists());
    }

    #[test]
    fn store_rejects_mapping_tampering() {
        let home = home();
        let source = source();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.save(SESSION, GENERATION, row(), source.path()).unwrap();
        store.db.execute("UPDATE native_threads SET exec_digest=?1", [vec![9u8; 32]]).unwrap();
        assert!(store.load("codex", "employee", SESSION, GENERATION).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn store_refuses_symlinked_database_and_sidecars() {
        use std::os::unix::fs::symlink;
        for name in ["threads.db", "threads.db-wal", "threads.db-shm", "threads.db-journal"] {
            let home = home();
            let outside = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(outside.path(), b"untouched").unwrap();
            let native = home.path().join("run/native");
            std::fs::create_dir_all(&native).unwrap();
            symlink(outside.path(), native.join(name)).unwrap();
            assert!(NativeSessionStore::open(home.path()).is_err(), "{name}");
            assert_eq!(std::fs::read(outside.path()).unwrap(), b"untouched");
        }
    }

    #[cfg(unix)]
    #[test]
    fn store_refuses_linked_archive_material_and_restore_parent() {
        use std::os::unix::fs::symlink;
        let home = home();
        let source = source();
        let outside = tempfile::tempdir().unwrap();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.save(SESSION, GENERATION, row(), source.path()).unwrap();
        let opened = store.load("codex", "employee", SESSION, GENERATION).unwrap().unwrap();
        let destination = tempfile::tempdir().unwrap();
        symlink(outside.path(), destination.path().join("sessions")).unwrap();
        assert!(opened.restore(destination.path()).is_err());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        symlink(outside.path(), source.path().join("linked")).unwrap();
        assert!(store.save(SESSION, GENERATION, row(), source.path()).is_err());
        assert!(store.load("codex", "employee", SESSION, GENERATION).unwrap().is_none());
    }
}
