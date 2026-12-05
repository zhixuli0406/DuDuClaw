//! VaultStore — encrypted, TTL-aware, per-agent-keyed mapping store.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use duduclaw_security::crypto::CryptoEngine;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use zeroize::Zeroizing;
use serde::{Deserialize, Serialize};

use crate::error::{RedactionError, Result};
use crate::rules::RestoreScope;
use crate::vault::{key, schema};

/// Normalise an optional session id into the non-null key form used by the
/// composite primary key `(token, agent_id, session_id)`. `None` (a
/// cross-session / sessionless entry) maps to the empty string because SQLite
/// treats NULLs as distinct in a PRIMARY KEY, which would otherwise allow
/// duplicate sessionless rows for the same token.
fn session_key(session_id: Option<&str>) -> &str {
    session_id.unwrap_or("")
}

fn validate_token_scope(scope: &str) -> Result<()> {
    match scope {
        "" | "employee" | "organization" => Ok(()),
        _ => Err(RedactionError::vault("unsupported token scope")),
    }
}

/// Version 1: domain separator then u64 big-endian length + bytes per field,
/// in this fixed order. Booleans are one byte; generations are i64 big-endian.
#[allow(clippy::too_many_arguments)]
pub(super) fn row_aad(version: i64, token: &str, agent: &str, session: &str,
    category: &str, rule: &str, scope: &str, cross: bool, generation: i64,
    token_scope: &str, ambiguous: bool) -> Result<Vec<u8>>
{
    if version != 1 { return Err(RedactionError::vault("unsupported AEAD version")); }
    let mut aad = b"duduclaw-redaction-row-v1".to_vec();
    for field in [token.as_bytes(), agent.as_bytes(), session.as_bytes(), category.as_bytes(),
        rule.as_bytes(), scope.as_bytes(), &[u8::from(cross)], &generation.to_be_bytes(),
        token_scope.as_bytes(), &[u8::from(ambiguous)]]
    {
        aad.extend_from_slice(&(field.len() as u64).to_be_bytes());
        aad.extend_from_slice(field);
    }
    Ok(aad)
}

/// One row in the vault, decrypted.
#[derive(Clone)]
pub struct VaultEntry {
    pub token: String,
    pub original: Option<String>, // None if expired (we keep the row but mask the cleartext)
    pub category: String,
    pub rule_id: String,
    pub agent_id: String,
    pub session_id: Option<String>,
    pub restore_scope: RestoreScope,
    pub cross_session: bool,
    pub created_at: i64,
    pub expires_at: i64,
    pub reveal_count: i64,
    pub last_reveal_at: Option<i64>,
    pub expired_marker: bool,
}

/// Opaque metadata receipt for a set of encrypted alias mappings. It never
/// contains decrypted values, ciphertext, keys or a restorable token payload.
#[derive(Clone, PartialEq, Eq)]
pub struct MappingReceipt([u8; 32]);
impl std::fmt::Debug for MappingReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MappingReceipt([opaque])")
    }
}

/// Stats for dashboard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VaultStats {
    pub total: i64,
    pub active: i64,
    pub expired: i64,
    pub by_category: Vec<(String, i64)>,
}

/// Encrypted mapping store. One process holds a single [`VaultStore`]
/// instance (shared via `Arc`); the inner `Connection` is serialised
/// behind a `Mutex` for write safety. WAL mode is enabled at open.
pub struct VaultStore {
    pub(super) conn: Mutex<Connection>,
    pub(super) key_dir: PathBuf,
    pub(super) db_path: Option<PathBuf>,
    pub(super) memory_keys: Option<Mutex<std::collections::HashMap<String, key::SecretKey>>>,
    pub(super) memory_operation: Mutex<()>,
}

impl VaultStore {
    /// Initialize only a first-ever vault; existing files are opened without CREATE.
    pub fn open<P: AsRef<Path>>(db_path: P, key_dir: P) -> Result<Self> {
        let db_path = db_path.as_ref().to_path_buf();
        let key_dir = key_dir.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() { std::fs::create_dir_all(parent)?; }
        std::fs::create_dir_all(&key_dir)?;
        let guard = duduclaw_core::fs_lock::lock_exclusive(&key_dir.join("rotation"))?;
        let marker = db_path.with_extension("state.toml");
        let existing = key::exists(&db_path)?;
        if !existing {
            let mut used = key::exists(&marker)? || key::exists(&marker.with_extension("pending"))?
                || key::exists(&db_path.with_extension("db-wal"))?
                || key::exists(&db_path.with_extension("db-shm"))?;
            for entry in std::fs::read_dir(&key_dir)? {
                let name = entry?.file_name();
                if name != "rotation.lock" { used = true; }
            }
            if used { return Err(RedactionError::vault(key::RECOVERY_REQUIRED)); }
            key::mark_used(&marker)?;
        } else {
            let meta = std::fs::symlink_metadata(&db_path)?;
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() == 0 {
                return Err(RedactionError::vault(key::RECOVERY_REQUIRED));
            }
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | if existing { OpenFlags::empty() }
            else { OpenFlags::SQLITE_OPEN_CREATE };
        let conn = Connection::open_with_flags(&db_path, flags)
            .map_err(|_| RedactionError::vault(key::RECOVERY_REQUIRED))?;
        if existing {
            schema::current_version(&conn).map_err(|_| RedactionError::vault(key::RECOVERY_REQUIRED))?;
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        schema::migrate(&conn)?;
        key::mark_used(&marker)?;
        key::sync_parent(&db_path)?;
        let store = VaultStore { conn: Mutex::new(conn), key_dir, db_path: Some(db_path), memory_keys: None, memory_operation: Mutex::new(()) };
        store.recover_rotations()?;
        store.upgrade_legacy_aead()?;
        drop(guard);
        Ok(store)
    }

    /// Ephemeral vault and key provider. No path can be supplied and SQLite
    /// temporary storage is memory-only, including sorting and journals.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA journal_mode=MEMORY;")?;
        schema::migrate(&conn)?;
        conn.execute("INSERT OR REPLACE INTO vault_meta(key,value) VALUES ('aead_upgrade_version','1')", [])?;
        Ok(Self { conn: Mutex::new(conn), key_dir: PathBuf::new(), db_path: None,
            memory_keys: Some(Mutex::new(std::collections::HashMap::new())),
            memory_operation: Mutex::new(()) })
    }

    pub(super) fn memory_key(&self, subject: &str, generate: bool) -> Result<key::SecretKey> {
        let mut keys = self.memory_keys.as_ref()
            .ok_or_else(|| RedactionError::crypto("not an ephemeral vault"))?
            .lock().map_err(|_| RedactionError::crypto("key lock unavailable"))?;
        if !keys.contains_key(subject) && generate {
            keys.insert(subject.to_owned(), key::generate_in_memory()?);
        }
        keys.get(subject).cloned().ok_or_else(|| RedactionError::crypto("missing ephemeral key"))
    }

    /// Diagnostic enumeration is deliberately limited to ephemeral vaults.
    pub fn in_memory_originals(&self) -> Result<std::collections::BTreeMap<String, String>> {
        if self.memory_keys.is_none() { return Err(RedactionError::vault("not an ephemeral vault")); }
        let _guard = self.rotation_guard()?;
        let rows = {
            let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
            let mut stmt = conn.prepare(ROW_SELECT)?;
            let rows = stmt.query_map([], read_row)?.collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        let mut originals = std::collections::BTreeMap::new();
        for row in rows {
            let plain = self.decrypt_row(&row)?;
            let plain = std::str::from_utf8(&plain).map_err(|_| RedactionError::crypto("invalid utf-8"))?;
            originals.insert(row.token, plain.to_owned());
        }
        Ok(originals)
    }

    /// In-memory SQLite with disk-backed keys, for persistence tests only.
    #[cfg(test)]
    pub fn in_memory(key_dir: PathBuf) -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        schema::migrate(&conn)?;
        std::fs::create_dir_all(&key_dir)?;
        let store = VaultStore { conn: Mutex::new(conn), key_dir, db_path: None, memory_keys: None, memory_operation: Mutex::new(()) };
        let guard = store.rotation_guard()?;
        store.upgrade_legacy_aead()?;
        drop(guard);
        Ok(store)
    }

    /// Called only during open, under the rotation lock and after recovery.
    /// Ciphertext and completion commit together; any missing key or decrypt
    /// failure rolls back every row. Once completed, v0 is a downgrade, even
    /// on a later open (including writes made by an unsupported old binary).
    fn upgrade_legacy_aead(&self) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let completed: Option<String> = tx.query_row(
            "SELECT value FROM vault_meta WHERE key='aead_upgrade_version'", [], |row| row.get(0),
        ).optional()?;
        let invalid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM redaction_mappings WHERE aead_version NOT IN (0,1))",
            [], |row| row.get(0),
        )?;
        if invalid || completed.as_deref().is_some_and(|version| version != "1") {
            return Err(RedactionError::vault("unsupported AEAD version"));
        }
        let rows = {
            let mut stmt = tx.prepare(&format!("{ROW_SELECT} WHERE aead_version=0 ORDER BY token, agent_id, session_id"))?;
            stmt.query_map([], read_row)?.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if completed.is_some() && !rows.is_empty() {
            return Err(RedactionError::vault("AEAD downgrade; administrator recovery required"));
        }
        for row in rows {
            validate_token_scope(&row.token_scope)?;
            let _: RestoreScope = serde_json::from_str(&row.restore_scope)?;
            let subject = format!("agent:{}", row.agent_id);
            let current = generation(&tx, &subject)?;
            let root_gen = row.key_gen.max(1);
            let path = key::subject_path(&subject, &self.key_dir)?;
            let root = if root_gen == current {
                key::read_secure(&path)?
            } else if root_gen < current {
                key::read_secure(&key::generation_path(&path, root_gen))?
            } else { return Err(RedactionError::crypto("unknown key generation")); };
            let key_bytes = key::encryption_key(&root, row.key_gen)?;
            let engine = CryptoEngine::new(&key_bytes)
                .map_err(|_| RedactionError::crypto("upgrade encryption unavailable"))?;
            // Empty AAD is confined to this one-time migration boundary.
            let plain = Zeroizing::new(engine.decrypt_with_aad(&row.original_enc, &[])
                .map_err(|_| RedactionError::crypto("upgrade decryption failed"))?);
            let aad = row_aad(1, &row.token, &row.agent_id, session_key_of(&row), &row.category,
                &row.rule_id, &row.restore_scope, row.cross_session, row.key_gen,
                &row.token_scope, row.ambiguous)?;
            let encrypted = engine.encrypt_with_aad(&plain, &aad)
                .map_err(|_| RedactionError::crypto("upgrade encryption failed"))?;
            tx.execute("UPDATE redaction_mappings SET original_enc=?1, aead_version=1
                WHERE token=?2 AND agent_id=?3 AND session_id=?4",
                params![encrypted, row.token, row.agent_id, session_key_of(&row)])?;
        }
        tx.execute("INSERT OR IGNORE INTO vault_meta(key,value) VALUES ('aead_upgrade_version','1')", [])?;
        tx.commit()?;
        Ok(())
    }

    fn with_engine<R>(
        &self,
        agent_id: &str,
        key_gen: i64,
        generate: bool,
        f: impl FnOnce(&CryptoEngine) -> Result<R>,
    ) -> Result<R> {
        let subject = format!("agent:{agent_id}");
        let current = self.current_generation(&subject)?;
        let root_generation = key_gen.max(1);
        let root = if self.memory_keys.is_some() {
            if root_generation != 1 { return Err(RedactionError::crypto("unknown ephemeral generation")); }
            self.memory_key(&subject, generate)?
        } else if root_generation < current {
            key::read_secure(&key::generation_path(&key::subject_path(&subject, &self.key_dir)?, root_generation))?
        } else if root_generation != current {
            return Err(RedactionError::crypto("unknown key generation"));
        } else if generate {
            self.agent_key_locked(agent_id)?
        } else {
            key::load(agent_id, &self.key_dir)?
        };
        let key_bytes = key::encryption_key(&root, key_gen)?;
        let engine = CryptoEngine::new(&key_bytes)
            .map_err(|_| RedactionError::crypto("encryption engine unavailable"))?;
        f(&engine)
    }

    pub(super) fn current_generation(&self, subject: &str) -> Result<i64> {
        let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        generation(&conn, subject)
    }

    /// Insert a new (token → original) mapping. Returns `Err` and writes
    /// nothing on any failure — pipeline relies on this for fail-closed.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_mapping(
        &self,
        token: &str,
        original: &str,
        agent_id: &str,
        session_id: Option<&str>,
        category: &str,
        rule_id: &str,
        restore_scope: &RestoreScope,
        cross_session: bool,
        ttl_hours: i64,
    ) -> Result<()> {
        self.insert_mapping_with_scope(
            token, original, agent_id, session_id, category, rule_id,
            restore_scope, cross_session, ttl_hours,
            if cross_session { "employee" } else { "" },
        )
    }

    /// Insert with an explicit token scope: `""`, `employee`, or `organization`.
    /// The pipeline is responsible for authorizing organization scope before
    /// using this API. The encryption key always belongs to `agent_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_mapping_with_scope(
        &self,
        token: &str,
        original: &str,
        agent_id: &str,
        session_id: Option<&str>,
        category: &str,
        rule_id: &str,
        restore_scope: &RestoreScope,
        cross_session: bool,
        ttl_hours: i64,
        token_scope: &str,
    ) -> Result<()> {
        self.insert_mapping_with_provenance(
            token, original, agent_id, session_id, category, rule_id,
            restore_scope, cross_session, ttl_hours, token_scope, None,
        )
    }

    /// Atomically persist mapping and optional user-input provenance with one TTL.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_mapping_with_provenance(
        &self,
        token: &str,
        original: &str,
        agent_id: &str,
        session_id: Option<&str>,
        category: &str,
        rule_id: &str,
        restore_scope: &RestoreScope,
        cross_session: bool,
        ttl_hours: i64,
        token_scope: &str,
        user_session: Option<(&str, &crate::UserInputAuthority)>,
    ) -> Result<()> {
        let _guard = self.rotation_guard()?;
        self.insert_mapping_locked(token, original, agent_id, session_id, category, rule_id,
            restore_scope, cross_session, ttl_hours, token_scope, user_session)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_mapping_locked(
        &self,
        token: &str,
        original: &str,
        agent_id: &str,
        session_id: Option<&str>,
        category: &str,
        rule_id: &str,
        restore_scope: &RestoreScope,
        cross_session: bool,
        ttl_hours: i64,
        token_scope: &str,
        user_session: Option<(&str, &crate::UserInputAuthority)>,
    ) -> Result<()> {
        if user_session.is_some_and(|(session, authority)| !crate::egress::is_real_conversation(Some(session)) || !authority.is_valid()) {
            return Err(RedactionError::vault("user input requires a real conversation"));
        }
        validate_token_scope(token_scope)?;
        if !token_scope.is_empty() && !cross_session {
            return Err(RedactionError::vault("stable token scope requires cross_session"));
        }
        let key_gen = self.current_generation(&format!("agent:{agent_id}"))?;
        let scope_wire = serde_json::to_string(restore_scope)?;
        let session_key = session_key(session_id);
        // The rotation lock spans comparison and commit across all writers.
        // Never replace the first original or silently choose among collisions.
        let rows = {
            let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
            let sql = format!("{ROW_SELECT} WHERE token=?1 AND
                ((agent_id=?2 AND (session_id=?3 OR cross_session=1 OR ?4=1))
                 OR token_scope='organization' OR ?5='organization') LIMIT 1025");
            let mut stmt = conn.prepare(&sql)?;
            stmt.query_map(params![token, agent_id, session_key, cross_session as i64, token_scope], read_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        if rows.len() > 1024 { return Err(RedactionError::vault("too many alias bindings")); }
        let mut collision = rows.iter().any(|row| row.ambiguous);
        let mut originals = Vec::new();
        for row in &rows {
            let plain = self.decrypt_row(row)?;
            if plain.as_slice() != original.as_bytes() || row.restore_scope != scope_wire
                || row.category != category || row.token_scope != token_scope
            { collision = true; }
            originals.push(plain);
        }
        let mut updates = Vec::new();
        if collision {
            for (row, plain) in rows.iter().zip(&originals) {
                let aad = row_aad(1, &row.token, &row.agent_id, session_key_of(row), &row.category,
                    &row.rule_id, &row.restore_scope, row.cross_session, row.key_gen, &row.token_scope, true)?;
                let encrypted = self.with_engine(&row.agent_id, row.key_gen, false, |eng|
                    eng.encrypt_with_aad(plain, &aad).map_err(|_| RedactionError::crypto("encrypt failed")))?;
                updates.push((row, encrypted));
            }
        }
        let aad = row_aad(1, token, agent_id, session_key, category, rule_id, &scope_wire,
            cross_session, key_gen, token_scope, collision)?;
        let encrypted = self.with_engine(agent_id, key_gen, true, |eng| {
            eng.encrypt_with_aad(original.as_bytes(), &aad)
                .map_err(|_| RedactionError::crypto("encrypt failed"))
        })?;
        let now = Utc::now().timestamp();
        let expires_at = now + ttl_hours * 3600;

        let mut conn = self.conn.lock().map_err(|e| RedactionError::vault(e.to_string()))?;
        let tx = conn.transaction()?;
        for (row, encrypted) in updates {
            tx.execute("UPDATE redaction_mappings SET original_enc=?1, ambiguous=1, aead_version=1
                WHERE token=?2 AND agent_id=?3 AND session_id=?4",
                params![encrypted, row.token, row.agent_id, session_key_of(row)])?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO redaction_mappings
                (token, original_enc, category, rule_id, agent_id, session_id,
                 restore_scope, cross_session, created_at, expires_at,
                 reveal_count, last_reveal_at, expired_marker, key_gen, token_scope, aead_version, ambiguous)
             VALUES
                (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, NULL, 0, ?11, ?12, 1, ?13)",
            params![
                token,
                encrypted,
                category,
                rule_id,
                agent_id,
                session_key,
                scope_wire,
                cross_session as i64,
                now,
                expires_at,
                key_gen,
                token_scope,
                collision as i64,
            ],
        )?;
        if !collision {
            // Renew identical values without changing their authenticated
            // identity, original, counters or first-use timestamp.
            tx.execute("UPDATE redaction_mappings SET expires_at=MAX(expires_at,?1), expired_marker=0
                WHERE token=?2 AND agent_id=?3 AND session_id=?4 AND ambiguous=0",
                params![expires_at, token, agent_id, session_key])?;
        }
        if let Some((user_session, authority)) = user_session {
            tx.execute(
                "INSERT OR REPLACE INTO user_supplied
                 (token, agent_id, session_id, principal_id, conversation_incarnation, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![token, agent_id, user_session, authority.principal_id, authority.conversation_incarnation, now, expires_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn decrypt_row(&self, row: &RawRow) -> Result<Zeroizing<Vec<u8>>> {
        let aad = row_aad(row.aead_version, &row.token, &row.agent_id, session_key_of(row),
            &row.category, &row.rule_id, &row.restore_scope, row.cross_session,
            row.key_gen, &row.token_scope, row.ambiguous)?;
        self.with_engine(&row.agent_id, row.key_gen, false, |eng| {
            eng.decrypt_with_aad(&row.original_enc, &aad).map(Zeroizing::new)
                .map_err(|_| RedactionError::crypto("decrypt failed"))
        })
    }

    /// Exact, live provenance only; stable tokens never widen this session gate.
    pub(crate) fn is_user_supplied(&self, token: &str, agent_id: &str, session_id: &str, authority: &crate::UserInputAuthority) -> Result<bool> {
        if !authority.is_valid() { return Ok(false); }
        let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM user_supplied
             WHERE token = ?1 AND agent_id = ?2 AND session_id = ?3 AND expires_at > ?4
             AND principal_id = ?5 AND conversation_incarnation = ?6)",
            params![token, agent_id, session_id, Utc::now().timestamp(), authority.principal_id, authority.conversation_incarnation],
            |row| row.get(0),
        )?)
    }

    /// Look up a token. Returns `None` if not found OR if the token exists
    /// but the `(agent_id, session_id)` doesn't match (unless the entry
    /// is `cross_session` for that agent, or has `organization` token scope).
    ///
    /// On expired entries, returns `Some(VaultEntry { original: None, expired_marker: true, .. })`
    /// — the caller can render a "[expired PII]" placeholder.
    pub fn lookup_mapping(
        &self,
        token: &str,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> Result<Option<VaultEntry>> {
        let _guard = self.rotation_guard()?;
        let row_opt = {
            let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
            matching_rows(&conn, token, agent_id, session_id, false)?.into_iter().next()
        };

        let Some(row) = row_opt else { return Ok(None) };

        let restore_scope: RestoreScope = serde_json::from_str(&row.restore_scope)?;
        validate_token_scope(&row.token_scope)?;

        // Expired entries are returned with `original = None`.
        let now = Utc::now().timestamp();
        let is_expired = row.expired_marker || row.expires_at <= now;
        let original = if is_expired {
            None
        } else {
            let decrypted = self.decrypt_row(&row)?;
            Some(std::str::from_utf8(&decrypted)
                .map_err(|_| RedactionError::crypto("invalid utf-8"))?.to_owned())
        };

        Ok(Some(VaultEntry {
            token: row.token,
            original,
            category: row.category,
            rule_id: row.rule_id,
            agent_id: row.agent_id,
            // `''` is the stored sentinel for "no session"; surface it as None.
            session_id: row.session_id.filter(|s| !s.is_empty()),
            restore_scope,
            cross_session: row.cross_session,
            created_at: row.created_at,
            expires_at: row.expires_at,
            reveal_count: row.reveal_count,
            last_reveal_at: row.last_reveal_at,
            expired_marker: is_expired,
        }))
    }

    /// Pin encrypted mapping identity before an approval without moving
    /// plaintext restoration before that approval. Reject missing, expired,
    /// oversized or ambiguous matches. Uses the same selection as restoration.
    pub fn mapping_receipt(
        &self,
        args: &serde_json::Value,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> Result<MappingReceipt> {
        let mut tokens = crate::egress::collect_tokens(args);
        tokens.sort();
        tokens.dedup();
        if tokens.len() > 128 {
            return Err(RedactionError::vault("too many alias bindings"));
        }
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let initial = serde_json::to_vec(&(agent_id, session_key(session_id), args))?;
        hash.update(&initial);
        let conn = self
            .conn
            .lock()
            .map_err(|_| RedactionError::vault("mapping receipt unavailable"))?;
        for token in tokens {
            let rows = matching_rows(&conn, token.as_str(), agent_id, session_id, true)?;
            if rows.is_empty() {
                return Err(RedactionError::vault("alias mapping is missing"));
            }
            // Pin the entire ordered organization set. A new, removed, expired
            // or replaced employee row invalidates the approval receipt. No
            // plaintext is decrypted and no key is loaded before approval.
            hash.update(&(rows.len() as u64).to_le_bytes());
            for row in rows {
                if row.expires_at <= Utc::now().timestamp() || row.expired_marker {
                    return Err(RedactionError::vault("alias mapping expired"));
                }
                let bytes = serde_json::to_vec(&(
                    &row.token, &row.original_enc, &row.category, &row.rule_id,
                    &row.agent_id, &row.session_id, &row.restore_scope,
                    row.cross_session, row.created_at, row.expires_at,
                    row.expired_marker, row.key_gen, &row.token_scope, row.aead_version, row.ambiguous,
                ))?;
                hash.update(&(bytes.len() as u64).to_le_bytes());
                hash.update(&bytes);
            }
        }
        let digest = hash.finish();
        let mut result = [0u8; 32];
        result.copy_from_slice(digest.as_ref());
        Ok(MappingReceipt(result))
    }

    /// Bump the reveal counter for the same row selected by lookup, including
    /// a shared organization mapping owned by another agent.
    pub fn record_reveal(
        &self,
        token: &str,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().timestamp();
        let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        if let Some(row) = matching_rows(&conn, token, agent_id, session_id, false)?.into_iter().next() {
            conn.execute(
                "UPDATE redaction_mappings SET reveal_count = reveal_count + 1, last_reveal_at = ?1
                 WHERE token = ?2 AND agent_id = ?3 AND session_id = ?4",
                params![now, token, row.agent_id, session_key(row.session_id.as_deref())],
            )?;
        }
        Ok(())
    }

    /// Mark all entries whose TTL has passed as `expired_marker = 1`.
    /// Also delete expired user-supplied provenance. Returns the number of
    /// mapping rows updated (provenance is not counted). Idempotent.
    pub fn mark_expired(&self) -> Result<usize> {
        let now = Utc::now().timestamp();
        let conn = self.conn.lock().map_err(|e| RedactionError::vault(e.to_string()))?;
        let tx = conn.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE redaction_mappings
                SET expired_marker = 1
              WHERE expired_marker = 0 AND expires_at <= ?1",
            params![now],
        )?;
        tx.execute("DELETE FROM user_supplied WHERE expires_at <= ?1", params![now])?;
        tx.commit()?;
        Ok(n)
    }

    /// Permanently delete entries that have been expired for at least
    /// `after_days` days. Returns the number deleted.
    pub fn purge_expired(&self, after_days: u32) -> Result<usize> {
        let cutoff = Utc::now().timestamp() - (after_days as i64) * 86_400;
        let conn = self.conn.lock().map_err(|e| RedactionError::vault(e.to_string()))?;
        let tx = conn.unchecked_transaction()?;
        let n = tx.execute(
            "DELETE FROM redaction_mappings WHERE expired_marker = 1 AND expires_at <= ?1",
            params![cutoff],
        )?;
        tx.execute(
            "DELETE FROM user_supplied WHERE expires_at <= ?1",
            params![Utc::now().timestamp()],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// Aggregate stats for the dashboard.
    pub fn stats(&self) -> Result<VaultStats> {
        let now = Utc::now().timestamp();
        let conn = self.conn.lock().map_err(|e| RedactionError::vault(e.to_string()))?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM redaction_mappings",
            [],
            |row| row.get(0),
        )?;
        let expired: i64 = conn.query_row(
            "SELECT COUNT(*) FROM redaction_mappings WHERE expired_marker = 1 OR expires_at <= ?1",
            params![now],
            |row| row.get(0),
        )?;
        let active = total - expired;

        let mut by_cat = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT category, COUNT(*) FROM redaction_mappings GROUP BY category",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            by_cat.push((row.get::<_, String>(0)?, row.get::<_, i64>(1)?));
        }
        Ok(VaultStats { total, active, expired, by_category: by_cat })
    }
}

pub(super) fn generation(conn: &Connection, subject: &str) -> Result<i64> {
    let value: Option<String> = conn.query_row(
        "SELECT value FROM vault_meta WHERE key = ?1", [format!("key_generation:{subject}")],
        |row| row.get(0),
    ).optional()?;
    match value {
        None => Ok(key::CURRENT_KEY_GEN),
        Some(value) => value.parse::<i64>().ok().filter(|generation| *generation >= 1)
            .ok_or_else(|| RedactionError::vault("invalid key generation")),
    }
}

/// One selection contract for restoration, receipts and reveal counters.
/// Multiple rows are legitimate only for the same organization token with
/// identical category and restore policy, stored once per employee (no session).
/// Differing rule IDs and ciphertext are expected: original formatting and
/// encryption roots can differ. Token HMAC identity binds the normalized value.
fn matching_rows(conn: &Connection, token: &str, agent_id: &str, session_id: Option<&str>, receipt: bool) -> Result<Vec<RawRow>> {
    let mut stmt = conn.prepare(
        "SELECT token, CASE WHEN ?4=0 OR length(original_enc)<=65536 THEN original_enc ELSE NULL END,
                category, rule_id, agent_id, session_id, restore_scope, cross_session,
                created_at, expires_at, reveal_count, last_reveal_at, expired_marker, key_gen, token_scope, aead_version, ambiguous
         FROM redaction_mappings
         WHERE token = ?1 AND ((agent_id = ?2 AND (session_id = ?3 OR cross_session = 1))
             OR token_scope = 'organization')
         ORDER BY (agent_id = ?2 AND session_id = ?3) DESC, created_at DESC, agent_id, session_id
         LIMIT 1025")?;
    let rows = stmt.query_map(params![token, agent_id, session_key(session_id), receipt as i64], read_row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() > 1024 { return Err(RedactionError::vault("too many organization bindings")); }
    for row in &rows {
        if row.ambiguous { return Err(RedactionError::vault("[ambiguous redaction token: restore refused]")); }
        if row.aead_version != 1 { return Err(RedactionError::vault("unsupported AEAD version")); }
        validate_token_scope(&row.token_scope)?;
        let _: RestoreScope = serde_json::from_str(&row.restore_scope)?;
        if row.key_gen < 0 || row.key_gen > generation(conn, &format!("agent:{}", row.agent_id))? {
            return Err(RedactionError::vault("unsupported encryption key generation"));
        }
        if row.token_scope == "organization"
            && (!row.cross_session || !session_key(row.session_id.as_deref()).is_empty())
        {
            return Err(RedactionError::vault("invalid organization binding"));
        }
    }
    if let Some(first) = rows.first() {
        if rows.len() > 1 && rows.iter().any(|row|
            row.token_scope != "organization" || row.category != first.category
                || row.restore_scope != first.restore_scope)
        {
            return Err(RedactionError::vault("alias mapping is ambiguous"));
        }
    }
    Ok(rows)
}

pub(super) const ROW_SELECT: &str = "SELECT token, original_enc, category, rule_id, agent_id, session_id,
    restore_scope, cross_session, created_at, expires_at, reveal_count, last_reveal_at,
    expired_marker, key_gen, token_scope, aead_version, ambiguous FROM redaction_mappings";

pub(super) fn session_key_of(row: &RawRow) -> &str { session_key(row.session_id.as_deref()) }

fn read_bool(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<bool> {
    match row.get::<_, i64>(index)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(rusqlite::Error::IntegralValueOutOfRange(index, row.get(index)?)),
    }
}

pub(super) fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok(RawRow {
        token: row.get(0)?, original_enc: row.get(1)?, category: row.get(2)?,
        rule_id: row.get(3)?, agent_id: row.get(4)?, session_id: row.get(5)?,
        restore_scope: row.get(6)?, cross_session: read_bool(row, 7)?,
        created_at: row.get(8)?, expires_at: row.get(9)?, reveal_count: row.get(10)?,
        last_reveal_at: row.get(11)?, expired_marker: row.get::<_, i64>(12)? != 0,
        key_gen: row.get(13)?, token_scope: row.get(14)?,
        aead_version: row.get(15)?, ambiguous: read_bool(row, 16)?,
    })
}

pub(super) struct RawRow {
    pub(super) token: String,
    pub(super) original_enc: Vec<u8>,
    pub(super) category: String,
    pub(super) rule_id: String,
    pub(super) agent_id: String,
    pub(super) session_id: Option<String>,
    pub(super) restore_scope: String,
    pub(super) cross_session: bool,
    pub(super) created_at: i64,
    pub(super) expires_at: i64,
    pub(super) reveal_count: i64,
    pub(super) last_reveal_at: Option<i64>,
    pub(super) expired_marker: bool,
    pub(super) key_gen: i64,
    pub(super) token_scope: String,
    pub(super) aead_version: i64,
    pub(super) ambiguous: bool,
}

#[cfg(test)]
#[path = "v3_tests.rs"]
mod v3_tests;

#[cfg(test)]
#[path = "v4_tests.rs"]
mod v4_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn fresh_store() -> (VaultStore, TempDir) {
        let tmp = TempDir::new().unwrap();
        let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
        (store, tmp)
    }

    #[test]
    fn round_trip_insert_lookup() {
        let (store, _tmp) = fresh_store();
        store
            .insert_mapping(
                "<REDACT:EMAIL:abcdef01>",
                "alice@acme.com",
                "agnes",
                Some("s1"),
                "EMAIL",
                "email_rule",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();

        let entry = store
            .lookup_mapping("<REDACT:EMAIL:abcdef01>", "agnes", Some("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(entry.original.as_deref(), Some("alice@acme.com"));
        assert_eq!(entry.category, "EMAIL");
        assert!(!entry.expired_marker);
    }

    #[test]
    fn lookup_misses_across_sessions() {
        let (store, _tmp) = fresh_store();
        store
            .insert_mapping(
                "<REDACT:E:abcdef01>",
                "alice@a.com",
                "agnes",
                Some("session-A"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();

        let entry = store
            .lookup_mapping("<REDACT:E:abcdef01>", "agnes", Some("session-B"))
            .unwrap();
        assert!(entry.is_none(), "cross-session lookup must miss by default");
    }

    #[test]
    fn cross_session_flag_allows_lookup() {
        let (store, _tmp) = fresh_store();
        store
            .insert_mapping(
                "<REDACT:CODE:abcdef01>",
                "Project Falcon",
                "agnes",
                Some("session-A"),
                "CODE",
                "r",
                &RestoreScope::Owner,
                true,
                24,
            )
            .unwrap();

        let entry = store
            .lookup_mapping("<REDACT:CODE:abcdef01>", "agnes", Some("session-B"))
            .unwrap()
            .unwrap();
        assert_eq!(entry.original.as_deref(), Some("Project Falcon"));
    }

    #[test]
    fn lookup_misses_across_agents() {
        let (store, _tmp) = fresh_store();
        store
            .insert_mapping(
                "<REDACT:E:abcdef01>",
                "x",
                "agnes",
                Some("s1"),
                "E",
                "r",
                &RestoreScope::Owner,
                true,
                24,
            )
            .unwrap();
        let entry = store
            .lookup_mapping("<REDACT:E:abcdef01>", "bobby", Some("s1"))
            .unwrap();
        assert!(entry.is_none());
    }

    #[test]
    fn mark_expired_then_lookup_returns_expired() {
        let (store, _tmp) = fresh_store();
        // TTL 0 → already expired by the time mark_expired runs.
        store
            .insert_mapping(
                "<REDACT:E:abcdef01>",
                "x",
                "agnes",
                Some("s1"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                0,
            )
            .unwrap();

        // Sleep a hair so `expires_at <= now` is unambiguous.
        std::thread::sleep(std::time::Duration::from_millis(1100));

        let n = store.mark_expired().unwrap();
        assert!(n >= 1);

        let entry = store
            .lookup_mapping("<REDACT:E:abcdef01>", "agnes", Some("s1"))
            .unwrap()
            .unwrap();
        assert!(entry.expired_marker);
        assert!(entry.original.is_none());
    }

    #[test]
    fn purge_removes_old_expired_entries() {
        let (store, _tmp) = fresh_store();
        store
            .insert_mapping(
                "<REDACT:E:abcdef01>",
                "x",
                "agnes",
                Some("s1"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                0,
            )
            .unwrap();
        // Hand-set expires_at to 60 days ago.
        {
            let conn = store.conn.lock().unwrap();
            let sixty_days_ago = Utc::now().timestamp() - 60 * 86_400;
            conn.execute(
                "UPDATE redaction_mappings SET expires_at = ?1, expired_marker = 1",
                params![sixty_days_ago],
            )
            .unwrap();
        }

        let deleted = store.purge_expired(30).unwrap();
        assert_eq!(deleted, 1);

        let entry = store
            .lookup_mapping("<REDACT:E:abcdef01>", "agnes", Some("s1"))
            .unwrap();
        assert!(entry.is_none());
    }

    #[test]
    fn stats_aggregates_correctly() {
        let (store, _tmp) = fresh_store();
        for (tok, cat) in [
            ("<REDACT:E:11111111>", "EMAIL"),
            ("<REDACT:E:22222222>", "EMAIL"),
            ("<REDACT:P:33333333>", "PHONE"),
        ] {
            store
                .insert_mapping(
                    tok,
                    "x",
                    "agnes",
                    Some("s1"),
                    cat,
                    "r",
                    &RestoreScope::Owner,
                    false,
                    24,
                )
                .unwrap();
        }
        let s = store.stats().unwrap();
        assert_eq!(s.total, 3);
        assert_eq!(s.active, 3);
        assert_eq!(s.expired, 0);
        let email_count = s
            .by_category
            .iter()
            .find(|(c, _)| c == "EMAIL")
            .map(|(_, n)| *n);
        assert_eq!(email_count, Some(2));
    }

    #[test]
    fn record_reveal_bumps_counter() {
        let (store, _tmp) = fresh_store();
        store
            .insert_mapping(
                "<REDACT:E:abcdef01>",
                "x",
                "agnes",
                Some("s1"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        store.record_reveal("<REDACT:E:abcdef01>", "agnes", Some("s1")).unwrap();
        store.record_reveal("<REDACT:E:abcdef01>", "agnes", Some("s1")).unwrap();

        let e = store
            .lookup_mapping("<REDACT:E:abcdef01>", "agnes", Some("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(e.reveal_count, 2);
        assert!(e.last_reveal_at.is_some());
    }

    #[test]
    fn colliding_token_across_sessions_does_not_clobber() {
        // Two different sessions of the same agent end up with the SAME token
        // string (simulating a hash collision) but different plaintext. With
        // the composite primary key, neither must overwrite the other.
        let (store, _tmp) = fresh_store();
        let token = "<REDACT:EMAIL:abcdef01>"; // deliberately short/colliding
        store
            .insert_mapping(
                token, "alice@a.com", "agnes", Some("session-A"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();
        store
            .insert_mapping(
                token, "bob@b.com", "agnes", Some("session-B"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();

        // Each session resolves to its OWN plaintext — no clobbering.
        let a = store
            .lookup_mapping(token, "agnes", Some("session-A"))
            .unwrap()
            .unwrap();
        assert_eq!(a.original.as_deref(), Some("alice@a.com"));
        let b = store
            .lookup_mapping(token, "agnes", Some("session-B"))
            .unwrap()
            .unwrap();
        assert_eq!(b.original.as_deref(), Some("bob@b.com"));
    }

    #[test]
    fn colliding_token_across_agents_does_not_clobber() {
        // Same token string, same session label, but two different agents.
        let (store, _tmp) = fresh_store();
        let token = "<REDACT:EMAIL:abcdef01>";
        store
            .insert_mapping(
                token, "alice@a.com", "agnes", Some("s1"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();
        store
            .insert_mapping(
                token, "carol@c.com", "bobby", Some("s1"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();

        assert_eq!(
            store
                .lookup_mapping(token, "agnes", Some("s1"))
                .unwrap()
                .unwrap()
                .original
                .as_deref(),
            Some("alice@a.com")
        );
        assert_eq!(
            store
                .lookup_mapping(token, "bobby", Some("s1"))
                .unwrap()
                .unwrap()
                .original
                .as_deref(),
            Some("carol@c.com")
        );

        // Three distinct rows can coexist under one colliding token.
        assert_eq!(store.stats().unwrap().total, 2);
    }

    #[test]
    fn same_key_collision_preserves_first_and_refuses_restore() {
        // A colliding primary key retains the first original and permanently
        // refuses restoration, including after another insertion.
        let (store, _tmp) = fresh_store();
        let token = "<REDACT:EMAIL:abcdef01>";
        store
            .insert_mapping(
                token, "old@a.com", "agnes", Some("s1"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();
        store
            .insert_mapping(
                token, "new@a.com", "agnes", Some("s1"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();

        assert_eq!(store.stats().unwrap().total, 1);
        assert!(store.lookup_mapping(token, "agnes", Some("s1")).err().unwrap().to_string().contains("ambiguous"));
        let conn = store.conn.lock().unwrap();
        let row = conn.query_row(ROW_SELECT, [], read_row).unwrap();
        drop(conn);
        assert_eq!(store.decrypt_row(&row).unwrap().as_slice(), b"old@a.com");
    }

    #[test]
    fn sessionless_entries_dedup_under_composite_key() {
        // Two cross-session (session_id = None) inserts of the same token for
        // the same agent must collapse to one row, not create duplicate NULL
        // primary-key rows.
        let (store, _tmp) = fresh_store();
        let token = "<REDACT:CODE:abcdef01>";
        store
            .insert_mapping(
                token, "Falcon", "agnes", None, "CODE", "r",
                &RestoreScope::Owner, true, 24,
            )
            .unwrap();
        store
            .insert_mapping(
                token, "Falcon", "agnes", None, "CODE", "r",
                &RestoreScope::Owner, true, 24,
            )
            .unwrap();

        assert_eq!(store.stats().unwrap().total, 1);
        let e = store
            .lookup_mapping(token, "agnes", Some("any-session"))
            .unwrap()
            .unwrap();
        assert_eq!(e.original.as_deref(), Some("Falcon"));
        assert!(e.session_id.is_none(), "cross-session entry surfaces None");
    }

    #[test]
    fn record_reveal_only_bumps_matching_session() {
        // A colliding token shared by two sessions: revealing one must not
        // bump the other's counter.
        let (store, _tmp) = fresh_store();
        let token = "<REDACT:EMAIL:abcdef01>";
        store
            .insert_mapping(
                token, "alice@a.com", "agnes", Some("session-A"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();
        store
            .insert_mapping(
                token, "bob@b.com", "agnes", Some("session-B"), "EMAIL", "r",
                &RestoreScope::Owner, false, 24,
            )
            .unwrap();

        store.record_reveal(token, "agnes", Some("session-A")).unwrap();

        let a = store
            .lookup_mapping(token, "agnes", Some("session-A"))
            .unwrap()
            .unwrap();
        let b = store
            .lookup_mapping(token, "agnes", Some("session-B"))
            .unwrap()
            .unwrap();
        assert_eq!(a.reveal_count, 1);
        assert_eq!(b.reveal_count, 0);
    }

    #[test]
    fn ciphertext_does_not_contain_plaintext() {
        let (store, _tmp) = fresh_store();
        let secret = "SUPER_SECRET_TOKEN_xyz123";
        store
            .insert_mapping(
                "<REDACT:S:abcdef01>",
                secret,
                "agnes",
                Some("s1"),
                "S",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let conn = store.conn.lock().unwrap();
        let blob: Vec<u8> = conn
            .query_row(
                "SELECT original_enc FROM redaction_mappings WHERE token = ?1",
                params!["<REDACT:S:abcdef01>"],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!blob.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
    #[test]
    fn mapping_receipt_reads_no_key_and_rejects_mutation_ambiguity_and_expiry() {
        let (store, tmp) = fresh_store();
        let token = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
        // Deliberately invalid ciphertext: a metadata receipt must not try to
        // decrypt it or create an agent key merely to pin the mapping.
        store.conn.lock().unwrap().execute("INSERT INTO redaction_mappings(token,original_enc,category,rule_id,agent_id,session_id,restore_scope,cross_session,created_at,expires_at,expired_marker,aead_version) VALUES(?1,?2,'EMAIL','unit','external','s1',?4,0,1,?3,0,1)",params![token,vec![1u8,2,3],Utc::now().timestamp()+3600,serde_json::to_string(&RestoreScope::AllScopes {scopes:vec![]}).unwrap()]).unwrap();
        let args = serde_json::json!({"message_id":token});
        let receipt = store
            .mapping_receipt(&args, "external", Some("s1"))
            .unwrap();
        assert!(!tmp.path().join("external.key").exists());
        store.record_reveal(token, "external", Some("s1")).unwrap();
        assert_eq!(
            receipt,
            store
                .mapping_receipt(&args, "external", Some("s1"))
                .unwrap()
        );
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE redaction_mappings SET original_enc=?1 WHERE token=?2",
                params![vec![4u8, 5, 6], token],
            )
            .unwrap();
        assert_ne!(
            receipt,
            store
                .mapping_receipt(&args, "external", Some("s1"))
                .unwrap()
        );
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE redaction_mappings SET expires_at=1 WHERE token=?1",
                [token],
            )
            .unwrap();
        assert!(
            store
                .mapping_receipt(&args, "external", Some("s1"))
                .is_err()
        );
    }
    #[test]
    fn mapping_receipt_refuses_ambiguous_cross_session_matches() {
        let (store, _tmp) = fresh_store();
        let token = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
        let scope = RestoreScope::AllScopes { scopes: vec![] };
        for session in ["s1", "s2"] {
            store
                .insert_mapping(
                    token,
                    "fixture-value",
                    "external",
                    Some(session),
                    "EMAIL",
                    "unit",
                    &scope,
                    true,
                    24,
                )
                .unwrap();
        }
        assert!(
            store
                .mapping_receipt(
                    &serde_json::json!({"message_id":token}),
                    "external",
                    Some("s1")
                )
                .is_err()
        );
    }
}
