//! Durable rotation journal. The generation and root digest are committed with
//! ciphertext, including for empty vaults and token-only organization roots.
use std::fs;

use duduclaw_security::crypto::CryptoEngine;
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use super::{key, store::{VaultStore, generation, ROW_SELECT, read_row, row_aad, session_key_of}};
use crate::error::{RedactionError, Result};

fn digest(root: &[u8; 32]) -> String {
    ring::digest::digest(&ring::digest::SHA256, root).as_ref().iter()
        .map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) struct RotationGuard<'a> {
    _file: Option<duduclaw_core::fs_lock::FileLockGuard>,
    _memory: Option<std::sync::MutexGuard<'a, ()>>,
}

impl VaultStore {
    /// All processes use this lock across mint+insert, restore and rotation.
    /// Recovery is also run on live operations after another process crashes.
    pub(crate) fn rotation_guard(&self) -> Result<RotationGuard<'_>> {
        if self.memory_keys.is_some() {
            return Ok(RotationGuard { _file: None, _memory: Some(self.memory_operation.lock()
                .map_err(|_| RedactionError::vault("vault lock unavailable"))?) });
        }
        let guard = duduclaw_core::fs_lock::lock_exclusive(&self.key_dir.join("rotation"))?;
        if let Some(path) = &self.db_path {
            let meta = fs::symlink_metadata(path).map_err(|_| RedactionError::vault(key::RECOVERY_REQUIRED))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(RedactionError::vault(key::RECOVERY_REQUIRED));
            }
            fs::File::open(path).map_err(|_| RedactionError::vault(key::RECOVERY_REQUIRED))?;
        }
        self.recover_rotations()?;
        Ok(RotationGuard { _file: Some(guard), _memory: None })
    }

    pub fn agent_key(&self, agent: &str) -> Result<key::SecretKey> {
        let _guard = self.rotation_guard()?;
        self.agent_key_locked(agent)
    }

    pub fn organization_key(&self) -> Result<key::SecretKey> {
        let _guard = self.rotation_guard()?;
        self.organization_key_locked()
    }

    pub(crate) fn agent_key_locked(&self, agent: &str) -> Result<key::SecretKey> {
        if self.memory_keys.is_some() {
            if !duduclaw_core::is_valid_agent_id(agent) { return Err(RedactionError::crypto("invalid agent")); }
            return self.memory_key(&format!("agent:{agent}"), true);
        }
        let subject = format!("agent:{agent}");
        let path = key::subject_path(&subject, &self.key_dir)?;
        let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        let used: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM redaction_mappings WHERE agent_id=?1)
            OR EXISTS(SELECT 1 FROM vault_meta WHERE key=?2 OR key=?3)
            OR EXISTS(SELECT 1 FROM key_rotation WHERE subject=?4)",
            params![agent, format!("key_generation:{subject}"), format!("key_used:{subject}"), subject],
            |row| row.get(0))?;
        if used && !key::exists(&path)? { return Err(RedactionError::crypto(key::RECOVERY_REQUIRED)); }
        let root = key::load_or_generate(agent, &self.key_dir)?;
        conn.execute("INSERT OR IGNORE INTO vault_meta(key, value) VALUES (?1, '1')",
            [format!("key_used:{subject}")])?;
        Ok(root)
    }

    pub(crate) fn organization_key_locked(&self) -> Result<key::SecretKey> {
        if self.memory_keys.is_some() { return self.memory_key("organization", true); }
        let base = self.key_dir.parent().ok_or_else(|| RedactionError::crypto("missing redaction directory"))?;
        key::load_organization(base)
    }

    /// Retained generation files are used only for restoration, never minting.
    pub fn rotate_key(&self, subject: &str) -> Result<i64> {
        self.rotate_key_authorized(subject, || Ok(()))
    }

    /// Recheck live authorization after waiting for the cross-process lock.
    /// The gateway uses this to keep an expired step-up from authorizing a
    /// rotation that was queued behind another process.
    pub fn rotate_key_authorized(&self, subject: &str, authorize: impl FnOnce() -> Result<()>) -> Result<i64> {
        if self.memory_keys.is_some() { return Err(RedactionError::vault("ephemeral keys cannot rotate")); }
        let _guard = self.rotation_guard()?;
        authorize()?;
        let result = self.rotate_locked(subject, |_| Ok(()));
        if result.is_err() {
            // Before commit this rolls back staging. After commit it completes
            // the durable decision; if IO still fails the journal stays intact.
            self.recover_rotations()?;
        }
        result
    }

    fn rotate_locked(&self, subject: &str, checkpoint: impl Fn(u8) -> Result<()>) -> Result<i64> {
        let path = key::subject_path(subject, &self.key_dir)?;
        let old_root = if subject == "organization" {
            self.organization_key_locked()?
        } else { key::read_secure(&path)? };
        let current = self.current_generation(subject)?;
        let next = current.checked_add(1).ok_or_else(|| RedactionError::vault("key generation exhausted"))?;
        let archive = key::generation_path(&path, current);
        match fs::symlink_metadata(&archive) {
            Ok(_) => {
                if key::read_secure(&archive)? != old_root {
                    return Err(RedactionError::crypto("retained generation mismatch"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                key::write_key_secure(&archive, &old_root[..])?;
                key::sync_parent(&archive)?;
            }
            Err(e) => return Err(e.into()),
        }
        let mut conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        conn.execute("INSERT INTO key_rotation(subject, next_gen, started_at) VALUES (?1, ?2, ?3)",
            params![subject, next, chrono::Utc::now().timestamp()])?;
        checkpoint(0)?;
        let new_root = key::generate_next(&path)?;
        let tx = conn.transaction()?;
        if let Some(agent) = subject.strip_prefix("agent:") {
            let rows = {
                let mut stmt = tx.prepare(&format!("{ROW_SELECT} WHERE agent_id=?1"))?;
                stmt.query_map([agent], read_row)?.collect::<std::result::Result<Vec<_>, _>>()?
            };
            let new_key = key::encryption_key(&new_root, next)?;
            let new_engine = CryptoEngine::new(&new_key)
                .map_err(|_| RedactionError::crypto("rotation encryption unavailable"))?;
            for row in rows {
                let old_gen = row.key_gen;
                let root = if old_gen.max(1) == current { old_root.clone() }
                    else if old_gen >= 0 && old_gen.max(1) < current {
                        key::read_secure(&key::generation_path(&path, old_gen.max(1)))?
                    } else { return Err(RedactionError::crypto("unknown key generation")); };
                let old_key = key::encryption_key(&root, old_gen)?;
                let engine = CryptoEngine::new(&old_key)
                    .map_err(|_| RedactionError::crypto("rotation decryption unavailable"))?;
                let aad = row_aad(row.aead_version, &row.token, agent, session_key_of(&row), &row.category,
                    &row.rule_id, &row.restore_scope, row.cross_session, old_gen, &row.token_scope, row.ambiguous)?;
                let plain = Zeroizing::new(engine.decrypt_with_aad(&row.original_enc, &aad)
                    .map_err(|_| RedactionError::crypto("rotation decryption failed"))?);
                let aad = row_aad(1, &row.token, agent, session_key_of(&row), &row.category,
                    &row.rule_id, &row.restore_scope, row.cross_session, next, &row.token_scope, row.ambiguous)?;
                let encrypted = new_engine.encrypt_with_aad(&plain, &aad)
                    .map_err(|_| RedactionError::crypto("rotation encryption failed"))?;
                tx.execute("UPDATE redaction_mappings SET original_enc = ?1, key_gen = ?2, aead_version = 1
                    WHERE token = ?3 AND agent_id = ?4 AND session_id = ?5",
                    params![encrypted, next, row.token, agent, session_key_of(&row)])?;
            }
        }
        // Organization roots mint only; their mappings remain encrypted with
        // their owning employees' roots. Still commit a durable phase marker.
        tx.execute("INSERT OR REPLACE INTO vault_meta(key, value) VALUES (?1, ?2)",
            params![format!("key_generation:{subject}"), next.to_string()])?;
        tx.execute("INSERT OR REPLACE INTO vault_meta(key, value) VALUES (?1, ?2)",
            params![format!("key_digest:{subject}"), digest(&new_root)])?;
        checkpoint(1)?;
        tx.commit()?;
        checkpoint(2)?;
        fs::rename(path.with_extension("key.next"), &path)?;
        key::sync_parent(&path)?;
        checkpoint(3)?;
        conn.execute("DELETE FROM key_rotation WHERE subject = ?1", [subject])?;
        Ok(next)
    }

    pub(super) fn recover_rotations(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| RedactionError::vault("vault lock unavailable"))?;
        let pending = {
            let mut stmt = conn.prepare("SELECT subject, next_gen FROM key_rotation")?;
            stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (subject, next) in pending {
            let path = key::subject_path(&subject, &self.key_dir)?;
            let staged = path.with_extension("key.next");
            let current = generation(&conn, &subject)?;
            let staged_exists = match fs::symlink_metadata(&staged) {
                Ok(_) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(e.into()),
            };
            if next >= 2 && current == next {
                let expected: Option<String> = conn.query_row("SELECT value FROM vault_meta WHERE key = ?1",
                    [format!("key_digest:{subject}")], |row| row.get(0)).optional()?;
                let root = key::read_secure(if staged_exists { &staged } else { &path })?;
                if expected.as_deref() != Some(digest(&root).as_str()) {
                    return Err(RedactionError::crypto("committed rotation key unavailable"));
                }
                if staged_exists { fs::rename(&staged, &path)?; }
                key::sync_parent(&path)?;
            } else if next >= 2 && current == next - 1 {
                // Never touch the active root on the uncommitted path.
                key::read_secure(&path)?;
                if staged_exists { fs::remove_file(&staged)?; }
                key::sync_parent(&path)?;
            } else {
                return Err(RedactionError::vault("inconsistent rotation journal"));
            }
            conn.execute("DELETE FROM key_rotation WHERE subject = ?1", [&subject])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RedactionManager, ManagerPaths, RedactionConfig};
    use crate::config::{ConsistencyScope, OrganizationAck};
    use crate::source::{Caller, RestoreTarget, Source};
    use tempfile::TempDir;

    fn manager(home: &TempDir, organization: bool) -> RedactionManager {
        let mut config = RedactionConfig::default();
        config.enabled = true;
        config.profiles = vec!["general".into()];
        config.consistency.categories = vec!["EMAIL".into()];
        if organization {
            key::initialize_organization(&home.path().join("redaction")).unwrap();
            config.consistency.scope = ConsistencyScope::Organization;
            config.consistency.organization_ack = Some(OrganizationAck {
                by: "admin".into(), at: "2026-12-02T00:00:00Z".into(),
            });
        }
        RedactionManager::open(config, ManagerPaths::under_home(home.path())).unwrap()
    }

    fn mint(pipe: &crate::RedactionPipeline) -> String {
        pipe.redact("alice@example.com", &Source::ToolResult { tool_name: "db_select".into() })
            .unwrap().redacted_text
    }

    fn restore(pipe: &crate::RedactionPipeline, token: &str) {
        assert_eq!(pipe.restore(token, &Caller::owner("agnes"), RestoreTarget::UserChannel).unwrap(), "alice@example.com");
    }

    #[test]
    fn employee_rotation_changes_new_tokens_and_restores_old_conversations() {
        let tmp = TempDir::new().unwrap();
        let m = manager(&tmp, false);
        let pipe = m.pipeline("agnes", Some("old".into())).unwrap();
        // A second live store represents an already-running MCP process.
        let peer = manager(&tmp, false);
        let peer_pipe = peer.pipeline("agnes", Some("new".into())).unwrap();
        let old = mint(&pipe);
        assert_eq!(old, mint(&peer_pipe));
        let root = m.agent_key("agnes").unwrap();
        assert_eq!(m.rotate_key("agent:agnes").unwrap(), 2);
        let new = mint(&pipe);
        assert_ne!(new, old);
        assert_eq!(new, mint(&peer_pipe));
        restore(&pipe, &old);
        restore(&peer_pipe, &old);
        restore(&pipe, &new);
        assert_eq!(m.rotate_key("agent:agnes").unwrap(), 3);
        assert_ne!(mint(&pipe), new);
        restore(&pipe, &old);
        restore(&pipe, &new);
        let path = key::key_path("agnes", &m.paths().key_dir);
        assert_eq!(key::read_secure(&key::generation_path(&path, 1)).unwrap(), root);
        assert_eq!(m.vault().current_generation("agent:agnes").unwrap(), 3);
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            for file in [path.clone(), key::generation_path(&path, 1), key::generation_path(&path, 2)] {
                assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);
            }
        }
    }

    #[test]
    fn organization_rotation_keeps_employee_encryption_and_shared_restore() {
        let tmp = TempDir::new().unwrap();
        let m = manager(&tmp, true);
        let a = m.pipeline("agnes", Some("s1".into())).unwrap();
        let b = m.pipeline("bobby", Some("s2".into())).unwrap();
        let employee_root = m.agent_key("agnes").unwrap();
        let old = mint(&a);
        assert_eq!(old, mint(&b));
        m.rotate_key("organization").unwrap();
        let new = mint(&a);
        assert_ne!(old, new);
        assert_eq!(new, mint(&b));
        restore(&a, &old);
        restore(&a, &new);
        assert_eq!(b.restore(&old, &Caller::owner("bobby"), RestoreTarget::UserChannel).unwrap(), "alice@example.com");
        assert_eq!(m.agent_key("agnes").unwrap(), employee_root);
        assert_eq!(m.vault().current_generation("agent:agnes").unwrap(), 1);
    }

    fn crash(point: u8) {
        for organization in [false, true] {
            let tmp = TempDir::new().unwrap();
            let m = manager(&tmp, organization);
            let pipe = m.pipeline("agnes", Some("s1".into())).unwrap();
            let old = mint(&pipe);
            let subject = if organization { "organization" } else { "agent:agnes" };
            let path = key::subject_path(subject, &m.paths().key_dir).unwrap();
            let old_root = key::read_secure(&path).unwrap();
            let guard = m.vault().rotation_guard().unwrap();
            assert!(m.vault().rotate_locked(subject, |at| {
                if at == point { Err(RedactionError::vault("simulated crash")) } else { Ok(()) }
            }).is_err());
            if point <= 2 { assert_eq!(key::read_secure(&path).unwrap(), old_root); }
            assert_eq!(key::read_secure(&key::generation_path(&path, 1)).unwrap(), old_root);
            let staged = path.with_extension("key.next");
            assert_eq!(staged.exists(), point == 1 || point == 2);
            #[cfg(unix)]
            if staged.exists() {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(fs::metadata(&staged).unwrap().permissions().mode() & 0o777, 0o600);
            }
            drop(guard);
            drop(pipe);
            drop(m);
            // Startup must resolve each crash without losing old mappings.
            let reopened = manager(&tmp, organization);
            let pipe = reopened.pipeline("agnes", Some("s1".into())).unwrap();
            restore(&pipe, &old);
            let new = mint(&pipe);
            if point <= 1 { assert_eq!(new, old); } else { assert_ne!(new, old); }
            assert!(!staged.exists());
            let conn = reopened.vault().conn.lock().unwrap();
            assert_eq!(conn.query_row("SELECT count(*) FROM key_rotation", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        }
    }

    #[test]
    fn crash_before_vault_commit_rolls_back() { crash(1); }
    #[test]
    fn crash_after_commit_before_swap_finishes_swap() { crash(2); }
    #[test]
    fn crash_after_swap_finishes_journal_cleanup() { crash(3); }
    #[test]
    fn crash_before_next_file_leaves_old_key() { crash(0); }

    #[test]
    fn empty_subjects_recover_using_durable_generation() {
        for organization in [false, true] {
            for point in [1, 2, 3] {
                let tmp = TempDir::new().unwrap();
                let m = manager(&tmp, organization);
                m.agent_key("agnes").unwrap();
                let subject = if organization { "organization" } else { "agent:agnes" };
                let path = key::subject_path(subject, &m.paths().key_dir).unwrap();
                let before = key::read_secure(&path).unwrap();
                assert!(m.vault().rotate_locked(subject, |at| {
                    if at == point { Err(RedactionError::vault("crash")) } else { Ok(()) }
                }).is_err());
                drop(m);
                let reopened = manager(&tmp, organization);
                let after = key::read_secure(&path).unwrap();
                assert_eq!(before == after, point == 1);
                assert_eq!(reopened.vault().current_generation(subject).unwrap(), if point == 1 { 1 } else { 2 });
            }
        }
    }

    #[test]
    fn legacy_generation_zero_is_reencrypted_without_losing_mapping() {
        let tmp = TempDir::new().unwrap();
        let m = manager(&tmp, false);
        let pipe = m.pipeline("agnes", Some("s1".into())).unwrap();
        let old = mint(&pipe);
        let engine = CryptoEngine::new(&m.agent_key("agnes").unwrap()).unwrap();
        let ciphertext = engine.encrypt(b"alice@example.com").unwrap();
        m.vault().conn.lock().unwrap().execute("UPDATE redaction_mappings SET key_gen = 0, aead_version = 0, original_enc = ?1", [ciphertext]).unwrap();
        // Simulate a vault that has never completed the one-time AEAD upgrade.
        m.vault().conn.lock().unwrap().execute("DELETE FROM vault_meta WHERE key='aead_upgrade_version'", []).unwrap();
        drop(pipe);
        drop(m);
        let m = manager(&tmp, false);
        let pipe = m.pipeline("agnes", Some("s1".into())).unwrap();
        restore(&pipe, &old);
        m.rotate_key("agent:agnes").unwrap();
        assert_eq!(m.vault().conn.lock().unwrap().query_row("SELECT aead_version FROM redaction_mappings", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        restore(&pipe, &old);
        assert_ne!(old, mint(&pipe));
    }

    #[test]
    fn missing_committed_next_key_fails_closed() {
        let tmp = TempDir::new().unwrap();
        let m = manager(&tmp, false);
        m.agent_key("agnes").unwrap();
        assert!(m.vault().rotate_locked("agent:agnes", |at| {
            if at == 2 { Err(RedactionError::vault("crash")) } else { Ok(()) }
        }).is_err());
        fs::remove_file(m.paths().key_dir.join("agnes.key.next")).unwrap();
        let paths = m.paths().clone();
        drop(m);
        assert!(VaultStore::open(&paths.vault_db, &paths.key_dir).is_err());
    }

    #[test]
    fn invalid_subject_and_missing_key_refused_without_generation() {
        let tmp = TempDir::new().unwrap();
        let m = manager(&tmp, false);
        for subject in ["agent:../escape", "agent:", "agent:unknown", "organization", "other"] {
            assert!(m.rotate_key(subject).is_err());
        }
        assert!(!m.paths().key_dir.join("unknown.key").exists());
    }
}
