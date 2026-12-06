//! One-time legacy migration. The protected lock serializes every opener.
use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use sha2::{Digest, Sha256};
use windows_sys::Wdk::Storage::FileSystem::FILE_CREATE;

const SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];
const CHANGED: &str = "legacy database changed during migration; stop legacy processes and retry";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Verified {
    version: u32,
    staging: [u8; 32],
    // Fixed order: main, WAL, SHM, journal. None records absence.
    legacy: [Option<LegacyMember>; 4],
    // Once dispositions may have been set, missing members can be a partial
    // deletion, not a newer complete ledger. Never rebuild from that set.
    deleting: bool,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LegacyMember {
    length: u64,
    sha256: [u8; 32],
    identity: (u32, u32, u32),
}

struct LegacyFile { suffix: &'static str, file: File }


fn failure(name: &str, error: impl std::fmt::Display) -> String {
    format!("legacy {name} database has unsafe permissions or could not be migrated; administrator must stop legacy gateway/mcp-server processes and fix its permissions or remove it before retrying: {error}")
}

fn counts(conn: &rusqlite::Connection) -> Result<Vec<(String, i64)>, String> {
    let mut statement = conn.prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
        .map_err(|e| e.to_string())?;
    let names = statement.query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    names.into_iter().map(|name| {
        let quoted = name.replace('"', "\"\"");
        let count = conn.query_row(&format!("SELECT count(*) FROM \"{quoted}\""), [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        Ok((name, count))
    }).collect()
}

fn secure_file(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<Option<File>> {
    let file = match directory.relative_secure(name, FILE_GENERIC_READ | READ_CONTROL,
        FILE_OPEN, FILE_NON_DIRECTORY_FILE, None) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    validate_entry(&file, false)?;
    validate_security(&file, user, false)?;
    Ok(Some(file))
}

fn remove_if_present(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<()> {
    if let Some(file) = secure_file(directory, name, user)? {
        drop(file);
        directory.remove_file(name)?;
    }
    Ok(())
}

fn remove_database(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<()> {
    for suffix in ["-wal", "-shm", "-journal", ""] {
        remove_if_present(directory, &format!("{name}{suffix}"), user)?;
    }
    Ok(())
}

fn hash_file(mut file: &File) -> io::Result<[u8; 32]> {
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 { break; }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().into())
}

fn secure_digest(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<[u8; 32]> {
    let file = secure_file(directory, name, user)?.ok_or_else(denied)?;
    validate_security(&file, user, true)?;
    // A verified staging database must be self-contained.
    for suffix in ["-wal", "-shm", "-journal"] {
        if directory.entry(&format!("{name}{suffix}"))?.is_some() { return Err(denied()); }
    }
    hash_file(&file)
}

fn pin_legacy(directory: &SafeDir, name: &str, user: &UserToken, deleting: bool) -> io::Result<Vec<LegacyFile>> {
    let mut boundary = false;
    for ancestor in directory.pinned_directories() {
        validate_entry(ancestor, true)?;
        if validate_legacy_security(ancestor, user)?.protected { boundary = true; break; }
    }
    if !boundary { return Err(denied()); }
    let mut files = Vec::new();
    for suffix in SUFFIXES {
        let file = match directory.migration_pin(&format!("{name}{suffix}")) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound && (deleting || !suffix.is_empty()) => continue,
            Err(e) => return Err(e),
        };
        validate_entry(&file, false)?;
        validate_legacy_security(&file, user)?;
        files.push(LegacyFile { suffix, file });
    }
    Ok(files)
}

// Hash every byte and encode absence as well. Pins deny rename/delete and
// writes, while an entry probe also detects newly created, formerly absent
// sidecars. A probe error (including a sharing violation) denies deletion.
fn legacy_members(directory: &SafeDir, name: &str, files: &[LegacyFile]) -> io::Result<[Option<LegacyMember>; 4]> {
    let mut members = [None, None, None, None];
    for (index, suffix) in SUFFIXES.into_iter().enumerate() {
        let pin = files.iter().find(|file| file.suffix == suffix);
        if directory.entry(&format!("{name}{suffix}"))?.is_some() != pin.is_some() {
            return Err(io::Error::other(CHANGED));
        }
        if let Some(pin) = pin {
            members[index] = Some(LegacyMember { length: pin.file.metadata()?.len(),
                sha256: hash_file(&pin.file)?, identity: identity(&pin.file)? });
        }
    }
    Ok(members)
}

fn remaining_match(recorded: &[Option<LegacyMember>; 4], current: &[Option<LegacyMember>; 4]) -> bool {
    recorded.iter().zip(current).all(|(recorded, current)| match (recorded, current) {
        (_, None) => true,
        (Some(recorded), Some(current)) => recorded.length == current.length && recorded.sha256 == current.sha256
            && recorded.identity == current.identity,
        (None, Some(_)) => false,
    })
}

fn same_identities(recorded: &[Option<LegacyMember>; 4], current: &[Option<LegacyMember>; 4]) -> bool {
    recorded.iter().zip(current).all(|(recorded, current)| match (recorded, current) {
        (None, None) => true,
        (Some(recorded), Some(current)) => recorded.identity == current.identity,
        _ => false,
    })
}

fn create_secure(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<File> {
    let security = descriptor(user, false)?;
    let file = directory.relative_secure(name, FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL,
        FILE_CREATE, FILE_NON_DIRECTORY_FILE, Some(&security.descriptor))?;
    validate_entry(&file, false)?;
    validate_security(&file, user, true)?;
    Ok(file)
}

// SQLite's winOpen shares READ|WRITE, not DELETE (bundled sqlite3.c).
// Therefore SQLite cannot coexist with our DELETE-capable legacy pins.
// Copy through those pins into protected scratch files, then let SQLite
// recover/read only the scratch set. No original handle is ever released.
fn snapshot(home: &Path, directory: &SafeDir, name: &str, files: &[LegacyFile], user: &UserToken)
    -> Result<(), String> {
    let staging = format!("{name}.migrating");
    let scratch = format!("{staging}.source");
    for pin in files {
        let mut source = &pin.file;
        source.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let mut target = create_secure(directory, &format!("{scratch}{}", pin.suffix), user)
            .map_err(|e| e.to_string())?;
        io::copy(&mut source, &mut target).map_err(|e| e.to_string())?;
        target.sync_all().map_err(|e| e.to_string())?;
    }
    let source = open(home, &scratch)?;
    source.execute_batch("BEGIN;").map_err(|e| e.to_string())?;
    let expected = counts(&source)?;
    let mut destination = open(home, &staging)?;
    {
        let backup = rusqlite::backup::Backup::new(&source, &mut destination).map_err(|e| e.to_string())?;
        if backup.step(-1).map_err(|e| e.to_string())? != rusqlite::backup::StepResult::Done {
            return Err("legacy database backup is busy; stop legacy writers and retry".into());
        }
    }
    let integrity: String = destination.query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if integrity != "ok" || counts(&destination)? != expected {
        return Err("legacy database integrity or row-count verification failed".into());
    }
    destination.execute_batch("PRAGMA journal_mode=DELETE;").map_err(|e| e.to_string())?;
    drop(destination);
    drop(source);
    let durable = directory.relative_secure(&staging, FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL,
        FILE_OPEN, FILE_NON_DIRECTORY_FILE, None).map_err(|e| e.to_string())?;
    validate_security(&durable, user, true).map_err(|e| e.to_string())?;
    durable.sync_all().map_err(|e| e.to_string())?;
    drop(durable);
    remove_database(directory, &scratch, user).map_err(|e| e.to_string())
}

// Set dispositions on the very handles acquired before the snapshot. Never
// reopen for deletion. Roll back all earlier marks on failure; retain the
// verified staging+marker if rollback cannot be confirmed.
enum DeleteError { Unchanged(io::Error), RollbackFailed(io::Error) }
fn delete_legacy(files: &[LegacyFile]) -> Result<(), DeleteError> {
    let disposition = |file: &File, delete: bool| -> io::Result<()> {
        let value = FILE_DISPOSITION_INFO { DeleteFile: u8::from(delete) };
        if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo,
            std::ptr::from_ref(&value).cast(), std::mem::size_of_val(&value) as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    for (marked, file) in files.iter().enumerate() {
        if let Err(error) = disposition(&file.file, true) {
            let mut rollback_error = None;
            for original in files.iter().take(marked) {
                if let Err(failure) = disposition(&original.file, false) { rollback_error = Some(failure); }
            }
            if let Some(rollback) = rollback_error {
                return Err(DeleteError::RollbackFailed(io::Error::other(
                    format!("legacy deletion rollback failed: {rollback}; original error: {error}"))));
            }
            return Err(DeleteError::Unchanged(error));
        }
    }
    Ok(())
}

fn read_marker(directory: &SafeDir, marker: &str, user: &UserToken) -> io::Result<Option<Verified>> {
    let Some(file) = secure_file(directory, marker, user)? else { return Ok(None); };
    validate_security(&file, user, true)?;
    if file.metadata()?.len() > 4096 { return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized migration marker")); }
    let value: Verified = serde_json::from_reader(file.take(4097))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if value.version != 2 || value.legacy[0].is_none() { return Err(denied()); }
    Ok(Some(value))
}

fn write_marker(home: &Path, directory: &SafeDir, marker: &str, value: &Verified, user: &UserToken) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let next = format!("{marker}.next");
    remove_if_present(directory, &next, user)?;
    let mut file = create_secure(directory, &next, user)?;
    file.write_all(&serde_json::to_vec(value).map_err(io::Error::other)?)?;
    file.sync_all()?;
    drop(file);
    let wide = |name: &str| -> Vec<u16> {
        super::super::database_path(home, name).as_os_str().encode_wide().chain(Some(0)).collect()
    };
    if unsafe { MoveFileExW(wide(&next).as_ptr(), wide(marker).as_ptr(),
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn discard(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<()> {
    // Remove the commitment first. A crash during cleanup must never leave a
    // valid-looking marker referring to a partially removed staging set.
    remove_if_present(directory, &format!("{name}.migrating.verified"), user)?;
    remove_if_present(directory, &format!("{name}.migrating.verified.next"), user)?;
    remove_if_present(directory, &format!("{name}.migrating.identity"), user)?;
    remove_if_present(directory, &format!("{name}.migrating.identity.next"), user)?;
    remove_database(directory, &format!("{name}.migrating"), user)?;
    remove_database(directory, &format!("{name}.migrating.source"), user)
}

fn publish(home: &Path, directory: &SafeDir, legacy: &SafeDir, name: &str, user: &UserToken)
    -> Result<Connection, String> {
    let verified = read_marker(directory, &format!("{name}.migrating.verified"), user)
        .map_err(|e| e.to_string())?.ok_or("missing verified migration marker")?;
    if secure_digest(directory, &format!("{name}.migrating"), user).map_err(|e| e.to_string())? != verified.staging {
        return Err("verified migration staging digest mismatch; administrator recovery required".into());
    }
    for suffix in SUFFIXES {
        if legacy.entry(&format!("{name}{suffix}")).map_err(|e| e.to_string())?.is_some() {
            return Err(CHANGED.into());
        }
    }
    remove_database(directory, &format!("{name}.migrating.source"), user).map_err(|e| e.to_string())?;
    remove_if_present(directory, &format!("{name}.migrating.verified.next"), user).map_err(|e| e.to_string())?;
    // MoveFileEx with WRITE_THROUGH makes the name publication durable before
    // removing the recovery commitment; never replace an existing final DB.
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: PathBuf| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let from = wide(super::super::database_path(home, &format!("{name}.migrating")));
    let to = wide(super::super::database_path(home, name));
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    if legacy.entry(name).map_err(|e| e.to_string())?.is_some() {
        return Err(duduclaw_core::private_sqlite::windows::split_state(name).to_string());
    }
    remove_if_present(directory, &format!("{name}.migrating.verified"), user).map_err(|e| e.to_string())?;
    remove_if_present(directory, &format!("{name}.migrating.identity"), user).map_err(|e| e.to_string())?;
    open(home, name)
}

pub(crate) fn open_migrating(home: &Path, name: &str) -> Result<Connection, String> {
    open_migrating_with(home, name, || {})
}

fn open_migrating_with(home: &Path, name: &str, before_delete: impl FnOnce()) -> Result<Connection, String> {
    if !matches!(name, "approvals.db" | "autopilot.db") {
        return Err("unsupported private database migration".into());
    }
    // Diagnostic context only; migration decisions still use the pinned state.
    let mut legacy_involved = false;
    let mut run = || -> Result<Connection, String> {
        let (home, directory, user) = private_directory(home).map_err(|e| e.to_string())?;
        let private_path = super::super::database_path(&home, name);
        let _lock = duduclaw_core::private_sqlite::windows::migration_lock(
            private_path.parent().ok_or("missing private directory")?, name)
            .map_err(|e| e.to_string())?;
        let legacy_directory = SafeDir::open_nofollow(&home, false).map_err(|e| e.to_string())?;
        let final_exists = directory.entry(name).map_err(|e| e.to_string())?.is_some();
        let legacy_exists = legacy_directory.entry(name).map_err(|e| e.to_string())?.is_some();
        legacy_involved = legacy_exists;
        if final_exists && legacy_exists {
            return Err(duduclaw_core::private_sqlite::windows::split_state(name).to_string());
        }
        let staging = format!("{name}.migrating");
        let marker = format!("{staging}.verified");
        let witness = format!("{staging}.identity");
        // A .next file has never been committed and is never recovery authority.
        for next in [format!("{marker}.next"), format!("{witness}.next")] {
            remove_if_present(&directory, &next, &user).map_err(|e| e.to_string())?;
        }
        let mut recovery_pins = None;
        let verified = match read_marker(&directory, &marker, &user) {
            Ok(value) => {
                legacy_involved |= value.is_some();
                value
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData && legacy_exists && !final_exists => {
                // The damaged marker cannot tell us whether a sidecar was
                // deleted. Require the independent pre-deletion identity
                // record and the same complete set of file identities. Bytes
                // may have changed in place; the snapshot will be rebuilt.
                let original = read_marker(&directory, &witness, &user).map_err(|e| e.to_string())?
                    .ok_or("unparsable migration marker without legacy identity record; administrator recovery required")?;
                let pins = pin_legacy(&legacy_directory, name, &user, false).map_err(|e| e.to_string())?;
                let current = legacy_members(&legacy_directory, name, &pins).map_err(|e| e.to_string())?;
                if original.deleting || !same_identities(&original.legacy, &current) {
                    return Err("unparsable migration marker with changed or incomplete legacy; administrator recovery required".into());
                }
                recovery_pins = Some(pins);
                None
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                legacy_involved = true;
                return Err(format!(
                    "unparsable migration marker without intact legacy; administrator recovery required: {error}"));
            }
            Err(error) => {
                legacy_involved = true;
                return Err(error.to_string());
            }
        };
        if final_exists {
            if let Some(verified) = verified {
                if directory.entry(&staging).map_err(|e| e.to_string())?.is_some()
                    || secure_digest(&directory, name, &user).map_err(|e| e.to_string())? != verified.staging {
                    return Err("ambiguous private database migration; administrator recovery required".into());
                }
                remove_if_present(&directory, &marker, &user).map_err(|e| e.to_string())?;
            }
            discard(&directory, name, &user).map_err(|e| e.to_string())?;
            for suffix in ["-wal", "-shm", "-journal"] {
                if legacy_directory.entry(&format!("{name}{suffix}")).map_err(|e| e.to_string())?.is_some() {
                    legacy_involved = true;
                    return Err("orphan legacy sidecar requires administrator recovery".into());
                }
            }
            return open(&home, name);
        }
        if let Some(ref verified) = verified {
            if verified.deleting {
                if secure_digest(&directory, &staging, &user).map_err(|e| e.to_string())? != verified.staging {
                    return Err("verified migration staging digest mismatch; administrator recovery required".into());
                }
                let pins = pin_legacy(&legacy_directory, name, &user, true).map_err(|e| e.to_string())?;
                before_delete();
                let current = legacy_members(&legacy_directory, name, &pins).map_err(|e| e.to_string())?;
                if !remaining_match(&verified.legacy, &current) {
                    return Err("legacy file set changed after deletion began; verified staging retained for administrator recovery".into());
                }
                // Check the entire remaining set before setting any disposition.
                // Even a successful rollback cannot restore previously lost
                // members, so every error here retains staging and the marker.
                match delete_legacy(&pins) {
                    Ok(()) => {}
                    Err(DeleteError::Unchanged(error) | DeleteError::RollbackFailed(error)) =>
                        return Err(format!("{error}; verified staging retained for administrator recovery")),
                }
                drop(pins);
                return publish(&home, &directory, &legacy_directory, name, &user);
            }
        }
        if !legacy_exists {
            for suffix in ["-wal", "-shm", "-journal"] {
                if legacy_directory.entry(&format!("{name}{suffix}")).map_err(|e| e.to_string())?.is_some() {
                    legacy_involved = true;
                    return Err("orphan legacy sidecar requires administrator recovery".into());
                }
            }
            if let Some(verified) = verified {
                if secure_digest(&directory, &staging, &user).map_err(|e| e.to_string())? != verified.staging {
                    return Err("verified migration staging digest mismatch; administrator recovery required".into());
                }
                return publish(&home, &directory, &legacy_directory, name, &user);
            }
            // Uncommitted staging is never authority. With no legacy left,
            // refuse this invocation instead of creating an empty ledger.
            for suffix in [".migrating", ".migrating-wal", ".migrating-shm", ".migrating-journal",
                ".migrating.source", ".migrating.source-wal", ".migrating.source-shm", ".migrating.source-journal",
                ".migrating.identity", "-wal", "-shm", "-journal"] {
                if directory.entry(&format!("{name}{suffix}")).map_err(|e| e.to_string())?.is_some() {
                    legacy_involved = !matches!(suffix, "-wal" | "-shm" | "-journal");
                    return Err("unverified staging or sidecar without legacy database; administrator recovery required".into());
                }
            }
            return open(&home, name);
        }
        let pins = match recovery_pins {
            Some(pins) => pins,
            None => pin_legacy(&legacy_directory, name, &user, false).map_err(|e| e.to_string())?,
        };
        let members = legacy_members(&legacy_directory, name, &pins).map_err(|e| e.to_string())?;
        let reusable = match verified {
            Some(ref verified) if verified.legacy == members => {
                secure_digest(&directory, &staging, &user).map_err(|e| e.to_string())? == verified.staging
            }
            _ => false,
        };
        if !reusable {
            discard(&directory, name, &user).map_err(|e| e.to_string())?;
            let prepare = (|| -> Result<(), String> {
                snapshot(&home, &directory, name, &pins, &user)?;
                let verified = Verified { version: 2,
                    staging: secure_digest(&directory, &staging, &user).map_err(|e| e.to_string())?,
                    legacy: legacy_members(&legacy_directory, name, &pins).map_err(|e| e.to_string())?, deleting: false };
                // This independent, durable record permits safe recovery even
                // if the final marker later becomes unreadable. Never update it
                // during deletion: it must describe the complete original set.
                write_marker(&home, &directory, &witness, &verified, &user).map_err(|e| e.to_string())?;
                write_marker(&home, &directory, &marker, &verified, &user).map_err(|e| e.to_string())
            })();
            if let Err(error) = prepare {
                discard(&directory, name, &user).map_err(|e| format!("{error}; cleanup: {e}"))?;
                return Err(error);
            }
        }
        before_delete();
        if legacy_members(&legacy_directory, name, &pins).map_or(true, |current| current != members) {
            discard(&directory, name, &user).map_err(|e| format!("{CHANGED}; cleanup: {e}"))?;
            return Err(CHANGED.into());
        }
        // Commit the deletion phase atomically. If the process dies between
        // dispositions, restart verifies each remaining member independently.
        let deleting = Verified { version: 2, legacy: members, deleting: true,
            staging: secure_digest(&directory, &staging, &user).map_err(|e| e.to_string())? };
        write_marker(&home, &directory, &marker, &deleting, &user).map_err(|e| e.to_string())?;
        if legacy_members(&legacy_directory, name, &pins).map_or(true, |current| current != deleting.legacy) {
            discard(&directory, name, &user).map_err(|e| format!("{CHANGED}; cleanup: {e}"))?;
            return Err(CHANGED.into());
        }
        match delete_legacy(&pins) {
            Ok(()) => {}
            Err(DeleteError::Unchanged(error)) => {
                discard(&directory, name, &user).map_err(|e| format!("{error}; cleanup: {e}"))?;
                return Err(error.to_string());
            }
            Err(DeleteError::RollbackFailed(error)) => return Err(format!(
                "{error}; verified staging retained for administrator recovery")),
        }
        drop(pins);
        // From this point every error retains the durable recovery commitment.
        publish(&home, &directory, &legacy_directory, name, &user)
    };
    run().map_err(|e| if legacy_involved {
        failure(name, e)
    } else {
        format!("secure {name} database failed validation; administrator must check the permissions of {}: {e}",
            home.join(duduclaw_core::private_sqlite::PRIVATE_DIRECTORY).display())
    })
}

#[cfg(test)]
#[path = "sqlite_windows_migration_tests.rs"]
mod tests;
