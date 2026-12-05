//! One-time legacy migration. The protected lock serializes every opener.
use super::*;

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

fn remove_if_present(directory: &SafeDir, name: &str) -> io::Result<()> {
    match directory.remove_file(name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_database(directory: &SafeDir, name: &str) -> io::Result<()> {
    for suffix in ["-wal", "-shm", "-journal", ""] {
        remove_if_present(directory, &format!("{name}{suffix}"))?;
    }
    Ok(())
}

// Prepare every deletion before marking any file. Pin each original identity
// and clear pending dispositions if one marking fails, preserving the source.
enum DeleteError { Unchanged(io::Error), RollbackFailed(io::Error) }
impl From<io::Error> for DeleteError {
    fn from(error: io::Error) -> Self { Self::Unchanged(error) }
}

fn delete_legacy(directory: &SafeDir, name: &str, originals: &[(String, (u32, u32, u32))], user: &UserToken)
    -> Result<(), DeleteError> {
    let mut files = Vec::new();
    for (suffix, expected) in originals {
        let file = directory.relative_secure(&format!("{name}{suffix}"),
            DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL, FILE_OPEN, FILE_NON_DIRECTORY_FILE, None)?;
        validate_entry(&file, false)?;
        validate_legacy_security(&file, user)?;
        if identity(&file)? != *expected { return Err(denied().into()); }
        files.push(file);
    }
    let disposition = |file: &File, delete: bool| -> io::Result<()> {
        let value = FILE_DISPOSITION_INFO { DeleteFile: u8::from(delete) };
        if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo,
            std::ptr::from_ref(&value).cast(), std::mem::size_of_val(&value) as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    for (marked, file) in files.iter().enumerate() {
        if let Err(error) = disposition(file, true) {
            let mut rollback_error = None;
            // Attempt every rollback even if one fails; do not strand later
            // handles in delete-pending state through an early return.
            for original in files.iter().take(marked) {
                if let Err(failure) = disposition(original, false) { rollback_error = Some(failure); }
            }
            if let Some(rollback) = rollback_error {
                return Err(DeleteError::RollbackFailed(io::Error::other(
                    format!("legacy deletion rollback failed: {rollback}; original error: {error}"))));
            }
            return Err(error.into());
        }
    }
    // All deletions are prepared before any original handle is released.
    drop(files);
    Ok(())
}

pub(crate) fn open_migrating(home: &Path, name: &str) -> Result<Connection, String> {
    if !matches!(name, "approvals.db" | "autopilot.db") {
        return Err("unsupported private database migration".into());
    }
    let (home, directory, user) = private_directory(home).map_err(|e| failure(name, e))?;
    let security = descriptor(&user, false).map_err(|e| failure(name, e))?;
    let lock = directory.relative_secure(&format!("{name}.migration.lock"),
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL, FILE_OPEN_IF, FILE_NON_DIRECTORY_FILE,
        Some(&security.descriptor)).map_err(|e| failure(name, e))?;
    validate_entry(&lock, false).map_err(|e| failure(name, e))?;
    validate_security(&lock, &user, true).map_err(|e| failure(name, e))?;
    let _lock = duduclaw_core::fs_lock::lock_handle_within(lock, std::time::Duration::from_secs(30))
        .map_err(|e| failure(name, e))?;
    if directory.entry(name).map_err(|e| failure(name, e))?.is_some() {
        return open(&home, name);
    }
    let legacy_directory = SafeDir::open_nofollow(&home, false).map_err(|e| failure(name, e))?;
    if legacy_directory.entry(name).map_err(|e| failure(name, e))?.is_none() {
        return open(&home, name);
    }
    // This existing-only read validates the complete legacy ACL boundary,
    // owner, single-link/non-reparse main file and every existing sidecar.
    // Read grants may be inherited; foreign write/control grants are refused.
    // Exclude legacy writers for the whole backup. SQLite's read-only main
    // handle can coexist; an old gateway with a writable handle must stop.
    let legacy_read_pin = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(home.join(name)).map_err(|e| failure(name, e))?;
    validate_entry(&legacy_read_pin, false).map_err(|e| failure(name, e))?;
    validate_legacy_security(&legacy_read_pin, &user).map_err(|e| failure(name, e))?;
    let source = open_existing_policy(&home, name, super::super::Access::ReadOnly, true)
        .map_err(|e| failure(name, e))?;
    let mut originals = Vec::new();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        if let Some(file) = legacy_directory.open_read_checked(&format!("{name}{suffix}"), true)
            .map_err(|e| failure(name, e))? {
            validate_legacy_security(&file, &user).map_err(|e| failure(name, e))?;
            originals.push((suffix.to_owned(), identity(&file).map_err(|e| failure(name, e))?));
        }
    }
    // A crash can leave staging bytes, but never a partially populated final
    // database. Only validated staging objects may be cleaned up on retry.
    let staging = format!("{name}.migrating");
    if directory.entry(&staging).map_err(|e| failure(name, e))?.is_some() {
        drop(open(&home, &staging)?);
        remove_database(&directory, &staging).map_err(|e| failure(name, e))?;
    }
    let mut published = false;
    let mut retain_verified_copy = false;
    let result = (|| -> Result<Connection, String> {
        let mut destination = open(&home, &staging)?;
        source.execute_batch("PRAGMA query_only=ON; BEGIN;").map_err(|e| e.to_string())?;
        // Establish one source snapshot for both counts and the online backup.
        let expected = counts(&source)?;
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
        // Fold any copied WAL mode into the main file before publication.
        destination.execute_batch("PRAGMA journal_mode=DELETE;").map_err(|e| e.to_string())?;
        drop(destination);
        source.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
        Ok(open(&home, &staging)?)
    })();
    // SQLite and its pins must close before source deletion or staging rename.
    drop(source);
    drop(legacy_read_pin);
    let result = result.and_then(|destination| {
        drop(destination);
        std::fs::rename(super::super::database_path(&home, &staging), super::super::database_path(&home, name))
            .map_err(|e| e.to_string())?;
        published = true;
        let connection = open(&home, name)?;
        match delete_legacy(&legacy_directory, name, &originals, &user) {
            Ok(()) => {}
            Err(DeleteError::Unchanged(error)) => return Err(error.to_string()),
            Err(DeleteError::RollbackFailed(error)) => {
                // Never destroy the verified copy if the filesystem cannot
                // undo source deletion. This open still refuses to proceed.
                retain_verified_copy = true;
                return Err(format!("{error}; verified secure-db copy retained for administrator recovery"));
            }
        }
        Ok(connection)
    });
    match result {
        Ok(connection) => {
            tracing::info!(database = name, "migrated legacy private database to secure-db");
            Ok(connection)
        }
        Err(error) => {
            if retain_verified_copy { return Err(failure(name, error)); }
            let cleanup = remove_database(&directory, if published { name } else { &staging });
            Err(failure(name, match cleanup {
                Ok(()) => error,
                Err(cleanup) => format!("{error}; staging cleanup failed: {cleanup}"),
            }))
        }
    }
}
