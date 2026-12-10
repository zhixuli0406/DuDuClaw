//! Installation-local authority, deliberately excluded from backup/import.
//! Readers briefly take INTENT exclusively; writers hold it shared while
//! draining RESOURCE. EPOCH serializes the initialization tombstone separately.
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use super::{unreadable, Unreadable};
use crate::authority_coordinator::namespace::{Namespace, INTENT, RESOURCE, EPOCH};

const DIRECTORY: &str = ".company-tools-authority";

pub struct RegistryLease {
    _lock: crate::owner_lock::OwnerLock,
    _intent: Option<crate::owner_lock::OwnerLock>,
    _namespace: Arc<Namespace>,
}

fn namespace(home: &Path) -> Result<Arc<Namespace>, Unreadable> {
    let namespace = Arc::new(Namespace::open_named(home, DIRECTORY).map_err(unreadable)?);
    if namespace.epoch_created {
        let file = namespace.file(EPOCH).map_err(unreadable)?;
        let _lock = crate::fs_lock::lock_handle_within(file, std::time::Duration::from_secs(2)).map_err(unreadable)?;
        let mut epoch = _lock.file();
        if epoch.metadata().map_err(unreadable)?.len() == 0 {
            epoch.write_all(b"0").map_err(unreadable)?;
            epoch.sync_all().map_err(unreadable)?;
            namespace.sync().map_err(unreadable)?;
        }
    }
    Ok(namespace)
}

/// Readers hold INTENT exclusively only while taking RESOURCE shared, so two
/// concurrent readers (pipelined requests on one bridge or proxy) can collide;
/// a writer holds INTENT shared for its whole drain. Retrying in short steps
/// for this bounded window lets reader/reader collisions clear while a waiting
/// writer still denies admission.
const READER_INTENT_RETRY: std::time::Duration = std::time::Duration::from_millis(50);
const READER_INTENT_POLL: std::time::Duration = std::time::Duration::from_micros(200);
const WRITER_POLL: std::time::Duration = std::time::Duration::from_millis(5);

/// Near-nonblocking admission: writer contention denies after at most
/// `READER_INTENT_RETRY`, never waiting on the async executor for as long as a
/// revocation that needs that executor could take. (Creating the namespace and
/// the readiness read still take the EPOCH lock with their own 2 s bound.)
pub fn transport_lease(home: &Path) -> Result<RegistryLease, Unreadable> {
    let namespace = namespace(home)?;
    let intent = namespace.file(INTENT).map_err(unreadable)?;
    wait_until(std::time::Instant::now() + READER_INTENT_RETRY, READER_INTENT_POLL,
        || fs2::FileExt::try_lock_exclusive(&intent))?;
    let intent = crate::owner_lock::OwnerLock::new(intent);
    let file = namespace.file(RESOURCE).map_err(unreadable)?;
    fs2::FileExt::try_lock_shared(&file).map_err(unreadable)?;
    let lease = RegistryLease { _lock: crate::owner_lock::OwnerLock::new(file), _intent: None, _namespace: namespace };
    // Admitted: a writer now waits for RESOURCE, so INTENT can go before the
    // readiness read and other readers are not held behind it.
    drop(intent);
    require_migration_ready(home)?;
    Ok(lease)
}

/// Call from a blocking worker; revocation may wait for active transports.
pub fn rebuild_lease(home: &Path) -> Result<RegistryLease, Unreadable> { write_lease(home) }

pub(crate) fn write_lease(home: &Path) -> Result<RegistryLease, Unreadable> {
    let namespace = namespace(home)?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(35);
    let until = crate::fs_lock::current_lock_deadline().map_or(until, |old| old.min(until));
    let intent = namespace.file(INTENT).map_err(unreadable)?;
    wait_until(until, WRITER_POLL, || fs2::FileExt::try_lock_shared(&intent))?;
    let intent = crate::owner_lock::OwnerLock::new(intent);
    // Shared writer intent allows every waiting writer to close admission.
    // Readers cannot join while even one writer is waiting for old leases.
    let file = namespace.file(RESOURCE).map_err(unreadable)?;
    wait_until(until, WRITER_POLL, || fs2::FileExt::try_lock_exclusive(&file))?;
    Ok(RegistryLease { _lock: crate::owner_lock::OwnerLock::new(file), _intent: Some(intent), _namespace: namespace })
}

fn wait_until(until: std::time::Instant, poll: std::time::Duration,
    mut attempt: impl FnMut() -> std::io::Result<()>) -> Result<(), Unreadable> {
    loop {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                if std::time::Instant::now() >= until { return Err(unreadable("registry lock wait timed out")); }
                std::thread::sleep(poll);
            }
            Err(e) => return Err(unreadable(e)),
        }
    }
}

// The definition generation shares the protected, backup-excluded tombstone.
// Old numeric tombstones have no migration authority and are never ready.
#[derive(Clone, Copy)]
struct State { generation: u64, definitions: u64, ready: bool, success_audit_recorded: bool }

fn state<T>(home: &Path, change: impl FnOnce(&mut State) -> Result<T, Unreadable>) -> Result<T, Unreadable> {
    let namespace = namespace(home)?;
    let file = namespace.file(EPOCH).map_err(unreadable)?;
    let _lock = crate::fs_lock::lock_handle_within(file, std::time::Duration::from_secs(2)).map_err(unreadable)?;
    let mut epoch = _lock.file();
    if epoch.metadata().map_err(unreadable)?.len() > 96 { return Err(unreadable("invalid initialization tombstone")); }
    let mut text = String::new();
    epoch.read_to_string(&mut text).map_err(unreadable)?;
    let parts: Vec<_> = text.split(':').collect();
    let parse = |s: &str| s.parse::<u64>().map_err(|_| unreadable("invalid initialization tombstone"));
    let mut value = match parts.as_slice() {
        [generation] => State { generation: parse(generation)?, definitions: 0, ready: false, success_audit_recorded: false },
        [generation, definitions, ready] if matches!(*ready, "0" | "1") =>
            State { generation: parse(generation)?, definitions: parse(definitions)?, ready: *ready == "1", success_audit_recorded: false },
        [generation, definitions, ready, audited] if matches!(*ready, "0" | "1") && matches!(*audited, "0" | "1") =>
            State { generation: parse(generation)?, definitions: parse(definitions)?, ready: *ready == "1", success_audit_recorded: *audited == "1" },
        _ => return Err(unreadable("invalid initialization tombstone")),
    };
    if value.definitions > 1 || (value.ready && (value.definitions != 1 || value.generation == 0)) {
        return Err(unreadable("invalid definition migration state"));
    }
    let original = (value.generation, value.definitions, value.ready, value.success_audit_recorded);
    // Readiness is valid only when the durable success audit belongs to this
    // migration state. Older states have no audit acknowledgement. Persist the
    // fail-closed normalization before the caller can return an error.
    if value.ready && !value.success_audit_recorded { value.ready = false; }
    let normalized = (value.generation, value.definitions, value.ready, value.success_audit_recorded);
    let persist = |value: &State, epoch: &std::fs::File| -> Result<(), Unreadable> {
        let bytes = format!("{}:{}:{}:{}", value.generation, value.definitions, u8::from(value.ready), u8::from(value.success_audit_recorded));
        let mut file = epoch;
        file.seek(SeekFrom::Start(0)).map_err(unreadable)?;
        file.write_all(bytes.as_bytes()).map_err(unreadable)?;
        file.set_len(bytes.len() as u64).map_err(unreadable)?;
        file.sync_all().map_err(unreadable)?;
        namespace.sync().map_err(unreadable)?;
        Ok(())
    };
    if original != normalized { persist(&value, epoch)?; }
    let result = change(&mut value)?;
    if normalized != (value.generation, value.definitions, value.ready, value.success_audit_recorded) {
        persist(&value, epoch)?;
    }
    Ok(result)
}

pub fn initialized(home: &Path) -> Result<bool, Unreadable> {
    state(home, |s| Ok(s.generation != 0))
}

pub fn record_initialized(home: &Path) -> Result<(), Unreadable> {
    state(home, |s| { if s.generation == 0 { s.generation = 1; } Ok(()) })
}

pub fn record_rebuild(home: &Path) -> Result<(), Unreadable> {
    state(home, |s| {
        s.generation = s.generation.checked_add(1).ok_or_else(|| unreadable("generation exhausted"))?;
        // Discarding a registry permanently forfeits any remaining legacy grant,
        // even if rebuilding or the later config commit fails.
        s.definitions = 1;
        s.success_audit_recorded = false;
        s.ready = false;
        Ok(())
    })
}

/// The audit acknowledgement belongs to this installation-local rebuild generation.
pub fn success_audit_state(home: &Path) -> Result<(u64, bool), Unreadable> {
    state(home, |s| Ok((s.generation, s.success_audit_recorded)))
}

/// Call only after the success event has been durably recorded.
pub fn record_success_audit(home: &Path, generation: u64) -> Result<(), Unreadable> {
    state(home, |s| {
        if generation == 0 || s.generation != generation { return Err(unreadable("audit generation changed")); }
        s.success_audit_recorded = true;
        Ok(())
    })
}

pub fn require_migration_ready(home: &Path) -> Result<(), Unreadable> {
    state(home, |s| if s.ready && s.success_audit_recorded { Ok(()) } else { Err(unreadable("company tools migration not ready")) })
}

/// Caller holds the registry write lease. Only an explicit upgrade transaction
/// may consume the one-time legacy import. Consume BEFORE decrypting/committing:
/// crashes and failed imports must never reopen a legacy acceptance window.
pub(crate) fn begin_migration(home: &Path, legacy_upgrade: bool) -> Result<bool, Unreadable> {
    state(home, |s| {
        let legacy = legacy_upgrade && s.generation != 0 && s.definitions == 0;
        if legacy { s.definitions = 1; }
        s.ready = false;
        Ok(legacy)
    })
}

/// Closing admission only narrows authority, so it does not need to drain
/// existing leases. Also covers failures before a migration transaction starts.
pub fn fail_migration(home: &Path) -> Result<(), Unreadable> {
    state(home, |s| { s.ready = false; Ok(()) })
}

/// Publish only after the entire gateway migration (including config) commits.
pub fn complete_migration(home: &Path) -> Result<(), Unreadable> {
    let _lease = write_lease(home)?;
    state(home, |s| {
        if s.generation == 0 { return Err(unreadable("registry not initialized")); }
        if !s.success_audit_recorded { return Err(unreadable("success audit not recorded")); }
        s.definitions = 1;
        s.ready = true;
        Ok(())
    })
}

fn marker(text: &str) -> Result<Option<bool>, Unreadable> {
    let table: toml::Table = text.parse().map_err(unreadable)?;
    let Some(section) = table.get("company_tools") else { return Ok(None); };
    let section = section.as_table().ok_or_else(|| unreadable("invalid company_tools section"))?;
    section.get("registry_initialized").map(|value| value.as_bool()
        .ok_or_else(|| unreadable("invalid initialization marker"))).transpose()
}

/// The common final-artifact guard. All writers, including boot/import/restore,
/// must call under the config lock before replacing config.toml.
pub fn guard_config_write(home: &Path, before: &str, after: &str) -> Result<(), Unreadable> {
    let old = marker(before)?;
    let new = marker(after)?;
    if old == Some(true) { record_initialized(home)?; }
    if (old == Some(true) || initialized(home)?) && new != Some(true) {
        return Err(unreadable("registry initialization cannot be removed or downgraded"));
    }
    if new == Some(false) { return Err(unreadable("registry initialization cannot be false")); }
    if new == Some(true) { record_initialized(home)?; }
    Ok(())
}

pub fn config_initialized(home: &Path, text: &str) -> Result<bool, Unreadable> {
    let value = marker(text)?;
    if value == Some(false) { return Err(unreadable("invalid initialization marker")); }
    if value == Some(true) { record_initialized(home)?; }
    initialized(home)
}
