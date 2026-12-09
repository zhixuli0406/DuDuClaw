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

/// Nonblocking admission: contention or unreadable state denies, never waits
/// on the async executor while a revocation needs that executor to finish.
pub fn transport_lease(home: &Path) -> Result<RegistryLease, Unreadable> {
    let namespace = namespace(home)?;
    let intent = namespace.file(INTENT).map_err(unreadable)?;
    fs2::FileExt::try_lock_exclusive(&intent).map_err(unreadable)?;
    let _intent = crate::owner_lock::OwnerLock::new(intent);
    let file = namespace.file(RESOURCE).map_err(unreadable)?;
    fs2::FileExt::try_lock_shared(&file).map_err(unreadable)?;
    Ok(RegistryLease { _lock: crate::owner_lock::OwnerLock::new(file), _intent: None, _namespace: namespace })
}

/// Call from a blocking worker; revocation may wait for active transports.
pub fn rebuild_lease(home: &Path) -> Result<RegistryLease, Unreadable> { write_lease(home) }

pub(crate) fn write_lease(home: &Path) -> Result<RegistryLease, Unreadable> {
    let namespace = namespace(home)?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(35);
    let until = crate::fs_lock::current_lock_deadline().map_or(until, |old| old.min(until));
    let intent = namespace.file(INTENT).map_err(unreadable)?;
    wait_until(until, || fs2::FileExt::try_lock_shared(&intent))?;
    let intent = crate::owner_lock::OwnerLock::new(intent);
    // Shared writer intent allows every waiting writer to close admission.
    // Readers cannot join while even one writer is waiting for old leases.
    let file = namespace.file(RESOURCE).map_err(unreadable)?;
    wait_until(until, || fs2::FileExt::try_lock_exclusive(&file))?;
    Ok(RegistryLease { _lock: crate::owner_lock::OwnerLock::new(file), _intent: Some(intent), _namespace: namespace })
}

fn wait_until(until: std::time::Instant, mut attempt: impl FnMut() -> std::io::Result<()>) -> Result<(), Unreadable> {
    loop {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                if std::time::Instant::now() >= until { return Err(unreadable("registry writer wait timed out")); }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(unreadable(e)),
        }
    }
}

fn generation(home: &Path, advance: bool) -> Result<u64, Unreadable> {
    let namespace = namespace(home)?;
    let file = namespace.file(EPOCH).map_err(unreadable)?;
    let _lock = crate::fs_lock::lock_handle_within(file, std::time::Duration::from_secs(2)).map_err(unreadable)?;
    let mut epoch = _lock.file();
    let mut text = String::new();
    (&mut epoch).take(32).read_to_string(&mut text).map_err(unreadable)?;
    let value = if text.is_empty() && namespace.epoch_created { 0 }
        else { text.parse::<u64>().map_err(|_| unreadable("invalid initialization tombstone"))? };
    let next = if advance { value.checked_add(1).ok_or_else(|| unreadable("generation exhausted"))? } else { value };
    if text.is_empty() || advance {
        epoch.seek(SeekFrom::Start(0)).map_err(unreadable)?;
        let bytes = next.to_string();
        epoch.write_all(bytes.as_bytes()).map_err(unreadable)?;
        epoch.set_len(bytes.len() as u64).map_err(unreadable)?;
        epoch.sync_all().map_err(unreadable)?;
        namespace.sync().map_err(unreadable)?;
    }
    Ok(next)
}

pub fn initialized(home: &Path) -> Result<bool, Unreadable> { Ok(generation(home, false)? != 0) }

/// Publish before the DB/config commit. A failed initialization requires
/// explicit recovery rather than risking automatic reimport on next boot.
pub fn record_initialized(home: &Path) -> Result<(), Unreadable> {
    if !initialized(home)? { generation(home, true)?; }
    Ok(())
}

/// Called only by the confirmed Admin recovery path, with its write lease.
/// Recovery advances the tombstone; it never opens an uninitialized window.
pub fn record_rebuild(home: &Path) -> Result<(), Unreadable> { generation(home, true).map(|_| ()) }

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
