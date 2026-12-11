//! Existing approval ledger reader for core lifecycle fences. Never creates files.
use std::{fs::{File, OpenOptions}, io, os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf, Prefix}};
use windows_sys::Win32::{Security::TokenUser, Storage::FileSystem::*,
    System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_RAMDISK}};
use crate::windows_sqlite_security::*;

fn invalid(message: String) -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, message) }

// SQLite must close before any pinned object is released.
pub struct Connection {
    connection: rusqlite::Connection,
    _file: File,
    _directories: Vec<File>,
}
impl std::ops::Deref for Connection {
    type Target = rusqlite::Connection;
    fn deref(&self) -> &Self::Target { &self.connection }
}
impl std::ops::DerefMut for Connection {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.connection }
}

fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(invalid(format!("invalid path component {name:?}")));
    }
    #[cfg(windows)]
    {
        let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|suffix|
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")));
        if name.contains([':', '<', '>', '"', '|', '?', '*']) || name.chars().any(|c| c.is_ascii_control())
            || name.ends_with(['.', ' ']) || device {
            return Err(invalid(format!("invalid Windows path component {name:?}")));
        }
    }
    Ok(())
}

pub(crate) fn local_home(home: &Path) -> io::Result<PathBuf> {
    let mut parts = home.components();
    let drive = match parts.next() {
        // canonicalize() returns VerbatimDisk on Windows. Only that precise
        // local-drive spelling is accepted, never UNC or device namespaces.
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) if drive.is_ascii_alphabetic() => drive,
            _ => return Err(denied()),
        },
        _ => return Err(denied()),
    };
    if parts.next() != Some(Component::RootDir) { return Err(denied()); }
    // components() normalizes interior '.', so inspect the raw spelling too.
    if home.to_str().ok_or_else(denied)?.split(['\\', '/']).any(|s| s == "." || s == "..") {
        return Err(denied());
    }
    let mut path = PathBuf::from(format!("{}:\\", drive as char));
    let root: Vec<u16> = path.to_str().ok_or_else(denied)?.encode_utf16().chain(Some(0)).collect();
    // A drive-letter mapping can still be a network drive.
    if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
        return Err(denied());
    }
    for part in parts {
        let Component::Normal(name) = part else { return Err(denied()); };
        check_name(name.to_str().ok_or_else(denied)?)?;
        path.push(name);
    }
    Ok(path)
}

pub(crate) fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}


/// Pin every existing component before inspecting the next one. A missing
/// component is distinguished from a reparse point or any validation failure.
pub(crate) fn pin_directories(path: &Path) -> io::Result<Option<Vec<File>>> {
    pin_directories_with(path, FILE_READ_ATTRIBUTES | READ_CONTROL)
}

/// Like `pin_directories`, but every handle also holds FILE_LIST_DIRECTORY.
/// NTFS does not record or check share access for an open that asks only for
/// attribute or security access, so the missing FILE_SHARE_DELETE in
/// `pin_directories` does not stop another opener from renaming or deleting
/// the directory. Holding a data access right makes the deny-delete share
/// mode bind until the handles are dropped.
pub(crate) fn pin_directories_against_rename(path: &Path) -> io::Result<Option<Vec<File>>> {
    pin_directories_with(path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL)
}

fn pin_directories_with(path: &Path, access: u32) -> io::Result<Option<Vec<File>>> {
    let mut current = PathBuf::new();
    let mut directories = Vec::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) { continue; }
        let file = match OpenOptions::new().access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(&current) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        validate_entry(&file, true)?;
        directories.push(file);
    }
    Ok(Some(directories))
}

fn checked_file(path: &Path, user: &UserToken, protected: bool) -> io::Result<Option<File>> {
    let file = match OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    validate_entry(&file, false)?;
    validate_security(&file, user, protected)?;
    Ok(Some(file))
}

/// Caller must retain the validated directory pins for this lock's lifetime.
/// Creation uses a protected descriptor, identical to the gateway lock.
pub fn migration_lock(directory: &Path, name: &str) -> io::Result<crate::fs_lock::FileLockGuard> {
    migration_lock_within(directory, name, std::time::Duration::from_secs(30))
}

fn migration_lock_within(directory: &Path, name: &str, wait: std::time::Duration)
    -> io::Result<crate::fs_lock::FileLockGuard> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, Security::SECURITY_ATTRIBUTES};
    check_name(name)?;
    let user = token_information(TokenUser)?;
    let security = descriptor(&user, false)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::from_ref(&security.descriptor).cast_mut().cast(),
        bInheritHandle: 0,
    };
    let path: Vec<u16> = directory.join(format!("{name}.migration.lock")).as_os_str()
        .encode_wide().chain(Some(0)).collect();
    let raw = unsafe { CreateFileW(path.as_ptr(), FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL,
        FILE_SHARE_READ | FILE_SHARE_WRITE, &attributes, OPEN_ALWAYS,
        FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
    if raw == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
    let file = unsafe { File::from_raw_handle(raw) };
    validate_entry(&file, false)?;
    validate_security(&file, &user, true)?;
    crate::fs_lock::lock_handle_within(file, wait)
}

pub fn split_state(name: &str) -> io::Error {
    io::Error::other(format!("both a legacy and a secure {} database exist; an administrator must remove the stale one",
        name.strip_suffix(".db").unwrap_or(name)))
}

fn present(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

struct CheckedStore {
    path: PathBuf,
    file: File,
    directories: Vec<File>,
    _lock: Option<crate::fs_lock::FileLockGuard>,
}

// Openers always supply a wait and retain the migration lock. Only the status
// fallback uses None: it may report a validated, settled Present, never Absent.
// It does not authorize a SQLite open; that still takes the lock and rechecks.
fn checked_store(home: &Path, name: &str, wait: Option<std::time::Duration>) -> io::Result<Option<CheckedStore>> {
    if !matches!(name, "approvals.db" | "autopilot.db" | "company_tools.db") { return Err(denied()); }
    let home = local_home(home)?;
    let Some(mut directories) = pin_directories(&home)? else { return Ok(None); };
    let path = super::private_db_path(&home, name);
    let directory_path = path.parent().ok_or_else(denied)?;
    let private = match OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(directory_path) {
        Ok(file) => Some(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let user = token_information(TokenUser)?;
    let has_private_directory = private.is_some();
    let lock = if let Some(private) = private {
        validate_entry(&private, true)?;
        validate_security(&private, &user, true)?;
        directories.push(private);
        wait.map(|wait| migration_lock_within(directory_path, name, wait)).transpose()?
    } else { None };
    let legacy = present(&home.join(name))?;
    let secure = has_private_directory && present(&path)?;
    if legacy && secure { return Err(split_state(name)); }
    if legacy { return Err(io::Error::other("legacy private database requires secure migration before this operation")); }
    for suffix in ["-wal", "-shm", "-journal"] {
        if present(&home.join(format!("{name}{suffix}")))? { return Err(denied()); }
    }
    if !has_private_directory { return Ok(None); }
    for suffix in [".migrating", ".migrating.verified", ".migrating.verified.next", ".migrating.source",
        ".migrating.identity", ".migrating.identity.next",
        ".migrating-wal", ".migrating-shm", ".migrating-journal",
        ".migrating.source-wal", ".migrating.source-shm", ".migrating.source-journal"] {
        if present(&directory_path.join(format!("{name}{suffix}")))? {
            return Err(io::Error::other("private database migration requires recovery before this operation"));
        }
    }
    let file = checked_file(&path, &user, true)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        if checked_file(&directory_path.join(format!("{name}{suffix}")), &user, false)?.is_some()
            && file.is_none() { return Err(denied()); }
    }
    Ok(file.map(|file| CheckedStore { path, file, directories, _lock: lock }))
}

pub fn store_status(home: &Path, name: &str) -> super::StoreStatus {
    // Status is also called on async workers: never wait for a migration.
    match checked_store(home, name, Some(std::time::Duration::ZERO)) {
        Ok(Some(_)) => super::StoreStatus::Present,
        Ok(None) => super::StoreStatus::Absent,
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            // Ordinary reopens hold the migration lock too, including the
            // detached card sync immediately after an AG-UI decision. Do not
            // turn that benign overlap into a cancellation-fence denial.
            // All path, ACL, legacy/debris and sidecar checks still apply.
            // Missing state without the lock is NEVER proof of absence.
            match checked_store(home, name, None) {
                Ok(Some(_)) => super::StoreStatus::Present,
                Ok(None) => super::StoreStatus::Unavailable("migration in progress".into()),
                Err(error) => super::StoreStatus::Unavailable(error.to_string()),
            }
        }
        Err(error) => super::StoreStatus::Unavailable(error.to_string()),
    }
}

/// Gateway existing-only readers share the same state check and keep its
/// migration lock and pins until their own secure SQLite open finishes.
pub fn with_existing_store<T>(home: &Path, name: &str, open: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let _store = checked_store(home, name, Some(std::time::Duration::from_secs(30)))?.ok_or_else(denied)?;
    open()
}

/// Only verified absence returns None. Retain the migration lock through the
/// SQLite open and both identity/sidecar checks.
pub fn open_approvals(home: &Path) -> io::Result<Option<Connection>> {
    let Some(store) = checked_store(home, super::APPROVALS_DB, Some(std::time::Duration::from_secs(30)))?
        else { return Ok(None); };
    open_checked(store, super::APPROVALS_DB, super::Access::ReadWrite).map(Some)
}

fn open_checked(store: CheckedStore, name: &str, access: super::Access) -> io::Result<Connection> {
    let user = token_information(TokenUser)?;
    let access = match access {
        super::Access::ReadOnly => rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        super::Access::ReadWrite | super::Access::Create => rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    };
    let connection = rusqlite::Connection::open_with_flags(&store.path,
        access | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(io::Error::other)?;
    let fresh = checked_file(&store.path, &user, true)?.ok_or_else(denied)?;
    if identity(&store.file)? != identity(&fresh)? { return Err(denied()); }
    for suffix in ["-wal", "-shm", "-journal"] {
        checked_file(&store.path.with_file_name(format!("{name}{suffix}")), &user, false)?;
    }
    Ok(Connection { connection, _file: store.file, _directories: store.directories })
}

/// New registries start in secure-db; legacy root files and migration debris
/// are refused. Readers never create directories or a database. Keep the same
/// owner/DACL, no-reparse and pinned-handle rules as the approval ledger.
pub fn open_company_tools(home: &Path, access: super::Access) -> io::Result<Option<Connection>> {
    let name = "company_tools.db";
    let wait = Some(std::time::Duration::from_secs(2));
    if let Some(store) = checked_store(home, name, wait)? {
        return open_checked(store, name, access).map(Some);
    }
    if access != super::Access::Create { return Ok(None); }
    create_company_tools(home)?;
    let store = checked_store(home, name, wait)?.ok_or_else(denied)?;
    open_checked(store, name, access).map(Some)
}

fn create_company_tools(home: &Path) -> io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{Foundation::{ERROR_ALREADY_EXISTS, INVALID_HANDLE_VALUE}, Security::SECURITY_ATTRIBUTES};
    let home = local_home(home)?;
    let mut directories = pin_directories(&home)?.ok_or_else(denied)?;
    let user = token_information(TokenUser)?;
    let security = descriptor(&user, true)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::from_ref(&security.descriptor).cast_mut().cast(),
        bInheritHandle: 0,
    };
    let directory = home.join(super::PRIVATE_DIRECTORY);
    let wide: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
    // Ancestors are already pinned. Existing directories are validated below,
    // never repaired or granted a new ACL.
    if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) { return Err(error); }
    }
    let private = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(&directory)?;
    validate_entry(&private, true)?;
    validate_security(&private, &user, true)?;
    directories.push(private);
    let _lock = migration_lock_within(&directory, "company_tools.db", std::time::Duration::from_secs(2))?;
    // Recheck legacy/sidecar state after acquiring the creation lock.
    for base in [&home, &directory] {
        for suffix in ["-wal", "-shm", "-journal"] {
            if present(&base.join(format!("company_tools.db{suffix}")))? { return Err(denied()); }
        }
    }
    if present(&home.join("company_tools.db"))? { return Err(denied()); }
    let security = descriptor(&user, false)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::from_ref(&security.descriptor).cast_mut().cast(),
        bInheritHandle: 0,
    };
    let path: Vec<u16> = directory.join("company_tools.db").as_os_str().encode_wide().chain(Some(0)).collect();
    let raw = unsafe { CreateFileW(path.as_ptr(), FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL,
        FILE_SHARE_READ | FILE_SHARE_WRITE, &attributes, OPEN_ALWAYS,
        FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
    if raw == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
    let file = unsafe { File::from_raw_handle(raw) };
    validate_entry(&file, false)?;
    validate_security(&file, &user, true)?;
    Ok(())
}
