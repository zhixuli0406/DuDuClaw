//! Per-agent root key — generated on first use, persisted to
//! `<key_dir>/<agent_id>.key` with mode `0o600`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ring::rand::{SecureRandom, SystemRandom};
use ring::hkdf;
use zeroize::Zeroizing;

use crate::error::{RedactionError, Result};

/// Raw key length (32 bytes for AES-256-GCM).
pub const KEY_LEN: usize = 32;

/// Secret material is erased on drop and never included in diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey(Zeroizing<[u8; KEY_LEN]>);
impl std::ops::Deref for SecretKey {
    type Target = [u8; KEY_LEN];
    fn deref(&self) -> &Self::Target { &self.0 }
}
impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey([redacted])")
    }
}

/// Ephemeral root material; never reads or writes a key file.
pub(crate) fn generate_in_memory() -> Result<SecretKey> {
    let mut root = Zeroizing::new([0u8; KEY_LEN]);
    SystemRandom::new().fill(root.as_mut())
        .map_err(|_| RedactionError::crypto("random key generation failed"))?;
    Ok(SecretKey(root))
}

pub(crate) const RECOVERY_REQUIRED: &str = "redaction key or vault missing/unreadable; administrator must restore the vault and matching keys from backup";

/// Inspect existence without treating permission errors or dangling links as absence.
pub(crate) fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(RedactionError::crypto(RECOVERY_REQUIRED)),
    }
}

/// Publish a durable, non-secret first-use marker before creating an artifact.
/// Callers hold the relevant cross-process initialization lock. A crash leaves
/// evidence that requires recovery, never permission to silently start over.
pub(crate) fn mark_used(path: &Path) -> Result<()> {
    if exists(path)? {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() || meta.file_type().is_symlink() || fs::read(path)? != b"version = 1\n" {
            return Err(RedactionError::crypto(RECOVERY_REQUIRED));
        }
        return Ok(());
    }
    let staged = path.with_extension("pending");
    write_key_secure(&staged, b"version = 1\n")?;
    fs::rename(&staged, path)?;
    sync_parent(path)
}

fn key_evidence(path: &Path) -> Result<bool> {
    let prefix = format!("{}.", path.file_name().unwrap().to_string_lossy());
    for entry in fs::read_dir(path.parent().unwrap())? {
        let name = entry?.file_name();
        if name.to_string_lossy().starts_with(&prefix) && !name.to_string_lossy().ends_with(".lock") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Initial HKDF generation; later generations use newly rotated roots.
pub const CURRENT_KEY_GEN: i64 = 1;

/// Derive the encryption-only sub-key without changing token HMAC salts.
pub fn encryption_key(root: &[u8; KEY_LEN], key_gen: i64) -> Result<SecretKey> {
    match key_gen {
        0 => Ok(SecretKey(Zeroizing::new(*root))),
        1.. => {
            let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"duduclaw-redaction-v3");
            let prk = salt.extract(root);
            let okm = prk.expand(&[b"enc"], hkdf::HKDF_SHA256)
                .map_err(|_| RedactionError::crypto("HKDF expansion failed"))?;
            let mut derived = Zeroizing::new([0u8; KEY_LEN]);
            okm.fill(&mut *derived)
                .map_err(|_| RedactionError::crypto("HKDF output failed"))?;
            Ok(SecretKey(derived))
        }
        _ => Err(RedactionError::crypto("unsupported encryption key generation")),
    }
}

/// Load an existing root. Reads must never create a replacement for a lost key.
pub fn load(agent_id: &str, key_dir: &Path) -> Result<SecretKey> {
    if !is_safe_agent_id(agent_id) {
        return Err(RedactionError::crypto("unsafe agent id"));
    }
    read_secure(&key_path(agent_id, key_dir)).map_err(|_| RedactionError::crypto(RECOVERY_REQUIRED))
}

pub(crate) fn read_secure(path: &Path) -> Result<SecretKey> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(RedactionError::crypto("invalid key file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            return Err(RedactionError::crypto("key file requires mode 0600"));
        }
    }
    let bytes = Zeroizing::new(fs::read(path)?);
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    if bytes.len() != KEY_LEN {
        return Err(RedactionError::crypto("invalid root key length"));
    }
    key.copy_from_slice(&bytes);
    Ok(SecretKey(key))
}

/// Explicit first-use initialization; a missing previously-used root is fatal.
/// Store callers also check database generation/mapping evidence before this call.
pub fn load_or_generate(agent_id: &str, key_dir: &Path) -> Result<SecretKey> {
    if !is_safe_agent_id(agent_id) {
        return Err(RedactionError::crypto("unsafe agent id"));
    }
    fs::create_dir_all(key_dir)?;
    let path = key_path(agent_id, key_dir);
    let _guard = duduclaw_core::fs_lock::lock_exclusive(&path)?;
    let marker = path.with_extension("key.used");
    if exists(&path)? {
        let root = load(agent_id, key_dir)?;
        mark_used(&marker)?;
        return Ok(root);
    }
    if key_evidence(&path)? {
        return Err(RedactionError::crypto(RECOVERY_REQUIRED));
    }
    mark_used(&marker)?;
    let mut root = Zeroizing::new([0u8; KEY_LEN]);
    SystemRandom::new().fill(&mut *root)
        .map_err(|_| RedactionError::crypto("key generation failed"))?;
    write_key_secure(&path, &root[..])?;
    sync_parent(&path)?;
    Ok(SecretKey(root))
}

/// Load the existing company token root. Runtime reads never regenerate it.
pub fn load_organization(redaction_dir: &Path) -> Result<SecretKey> {
    let dir = redaction_dir.join("org");
    let path = dir.join("token.key");
    let dir_meta = fs::symlink_metadata(&dir)?;
    let meta = fs::symlink_metadata(&path)?;
    if !dir_meta.is_dir() || dir_meta.file_type().is_symlink()
        || !meta.is_file() || meta.file_type().is_symlink() || meta.len() != KEY_LEN as u64
    {
        return Err(RedactionError::crypto("invalid organization token key file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            return Err(RedactionError::crypto("organization token key requires mode 0600"));
        }
    }
    load("token", &dir)
}

/// Only the dedicated, acknowledged Admin operation initializes this root.
/// Serialize competing gateway processes so they cannot observe a partial key.
pub fn initialize_organization(redaction_dir: &Path) -> Result<()> {
    let dir = redaction_dir.join("org");
    fs::create_dir_all(&dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(RedactionError::crypto("invalid organization token directory"));
    }
    let path = dir.join("token.key");
    duduclaw_core::with_file_lock(&path, || Ok((|| -> Result<()> {
        match fs::symlink_metadata(&path) {
            Ok(_) => { load_organization(redaction_dir)?; mark_used(&path.with_extension("key.used"))?; }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if key_evidence(&path)? { return Err(RedactionError::crypto(RECOVERY_REQUIRED)); }
                mark_used(&path.with_extension("key.used"))?;
                let mut root = Zeroizing::new([0u8; KEY_LEN]);
                SystemRandom::new().fill(&mut *root)
                    .map_err(|_| RedactionError::crypto("organization key generation failed"))?;
                write_key_secure(&path, &root[..])?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    })()))?
}

/// Resolve only canonical subjects; organization keys never share the agent namespace.
pub fn subject_path(subject: &str, key_dir: &Path) -> Result<PathBuf> {
    if subject == "organization" {
        let base = key_dir.parent().ok_or_else(|| RedactionError::crypto("missing redaction directory"))?;
        return Ok(base.join("org/token.key"));
    }
    if let Some(agent) = subject.strip_prefix("agent:") {
        if is_safe_agent_id(agent) { return Ok(key_path(agent, key_dir)); }
    }
    Err(RedactionError::crypto("invalid rotation subject"))
}

pub(crate) fn generation_path(path: &Path, generation: i64) -> PathBuf {
    path.with_extension(format!("key.gen-{generation}"))
}

pub(crate) fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path.parent().ok_or_else(|| RedactionError::crypto("missing key directory"))?)?.sync_all()?;
    Ok(())
}

pub(crate) fn generate_next(path: &Path) -> Result<SecretKey> {
    let mut root = Zeroizing::new([0; KEY_LEN]);
    SystemRandom::new().fill(&mut *root)
        .map_err(|_| RedactionError::crypto("key generation failed"))?;
    write_key_secure(&path.with_extension("key.next"), &root[..])?;
    sync_parent(path)?;
    Ok(SecretKey(root))
}

/// Compute the key file path for an agent.
pub fn key_path(agent_id: &str, key_dir: &Path) -> PathBuf {
    key_dir.join(format!("{agent_id}.key"))
}

/// WP-5B (2026-08): previously a hand-rolled duplicate of the same character
/// class as [`duduclaw_core::is_valid_agent_id`] but with a 128-char cap
/// instead of 64. Git history shows the 128 was never deliberate — this file
/// was introduced whole-cloth in the RFC-23 redaction feature (2026-05-14)
/// and never touched again, with no commit message, comment, or design doc
/// explaining the wider bound. Every caller (`vault::store` /
/// `RedactionManager::agent_key`) passes the same `agent_id` used everywhere
/// else on the platform, which is itself capped at 64 chars at creation time
/// by `is_valid_new_agent_id` — so no vault key file can legitimately have
/// ever been minted with an agent_id longer than 64 chars, and tightening
/// this bound carries no migration risk. Delegates to
/// [`duduclaw_core::is_valid_agent_id`] (`duduclaw-redaction` already depends
/// on `duduclaw-core`), the single authoritative "safe for path/log" check.
fn is_safe_agent_id(agent_id: &str) -> bool {
    duduclaw_core::is_valid_agent_id(agent_id)
}

#[cfg(unix)]
pub(crate) fn write_key_secure(path: &Path, key: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(key)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn write_key_secure(path: &Path, key: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(key)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn organization_key_separate_secure_persistent_and_fail_closed() {
        let tmp = TempDir::new().unwrap();
        assert!(load_organization(tmp.path()).is_err());
        initialize_organization(tmp.path()).unwrap();
        let first = load_organization(tmp.path()).unwrap();
        initialize_organization(tmp.path()).unwrap();
        assert_eq!(load_organization(tmp.path()).unwrap(), first);
        let employee = load_or_generate("organization", &tmp.path().join("keys")).unwrap();
        assert_ne!(first, employee);
        let path = tmp.path().join("org/token.key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load_organization(tmp.path()).is_err());
            assert!(initialize_organization(tmp.path()).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        fs::write(&path, b"invalid").unwrap();
        assert!(load_organization(tmp.path()).is_err());
        assert!(initialize_organization(tmp.path()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
    }

    #[test]
    fn organization_key_concurrent_initialization() {
        let tmp = TempDir::new().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| initialize_organization(tmp.path()).unwrap());
            }
        });
        assert!(load_organization(tmp.path()).is_ok());
    }

    #[test]
    fn lost_root_requires_recovery_and_debug_is_redacted() {
        let tmp = TempDir::new().unwrap();
        let root = load_or_generate("agnes", tmp.path()).unwrap();
        assert_eq!(format!("{root:?}"), "SecretKey([redacted])");
        fs::remove_file(key_path("agnes", tmp.path())).unwrap();
        assert!(load_or_generate("agnes", tmp.path()).is_err());
        assert!(!key_path("agnes", tmp.path()).exists());
    }

    #[test]
    fn generates_then_reads_back() {
        let tmp = TempDir::new().unwrap();
        let k1 = load_or_generate("agnes", tmp.path()).unwrap();
        let k2 = load_or_generate("agnes", tmp.path()).unwrap();
        assert_eq!(k1, k2);
    }

    #[test]
    fn different_agents_get_different_keys() {
        let tmp = TempDir::new().unwrap();
        let k1 = load_or_generate("agnes", tmp.path()).unwrap();
        let k2 = load_or_generate("bobby", tmp.path()).unwrap();
        assert_ne!(k1, k2);
    }

    #[test]
    fn unsafe_agent_id_rejected() {
        let tmp = TempDir::new().unwrap();
        assert!(load_or_generate("../etc/passwd", tmp.path()).is_err());
        assert!(load_or_generate("", tmp.path()).is_err());
        assert!(load_or_generate("agent with space", tmp.path()).is_err());
    }

    /// WP-5B: `is_safe_agent_id` now delegates to
    /// `duduclaw_core::is_valid_agent_id`, tightening the length cap from
    /// 128 to 64. A legitimate platform agent id is always ≤64 chars
    /// (enforced at creation by `is_valid_new_agent_id`), so this is a
    /// behavior change only for ids that could never have been minted
    /// through the normal agent-creation path.
    #[test]
    fn agent_id_length_cap_matches_core() {
        let tmp = TempDir::new().unwrap();
        let id_64 = "a".repeat(64);
        let id_65 = "a".repeat(65);
        assert!(load_or_generate(&id_64, tmp.path()).is_ok());
        assert!(load_or_generate(&id_65, tmp.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn key_file_has_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        load_or_generate("agnes", tmp.path()).unwrap();
        let meta = fs::metadata(key_path("agnes", tmp.path())).unwrap();
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
