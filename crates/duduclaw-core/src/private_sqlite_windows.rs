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

fn local_home(home: &Path) -> io::Result<PathBuf> {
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

fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}


/// Pin every existing component before inspecting the next one. A missing
/// component is distinguished from a reparse point or any validation failure.
fn pin_directories(path: &Path) -> io::Result<Option<Vec<File>>> {
    let mut current = PathBuf::new();
    let mut directories = Vec::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) { continue; }
        let file = match OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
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

/// Only true absence returns None. An unmigrated legacy ledger must stop
/// identity changes too: opening ApprovalStore first performs the migration.
pub fn open_approvals(home: &Path) -> io::Result<Option<Connection>> {
    let home = local_home(home)?;
    let Some(mut directories) = pin_directories(&home)? else { return Ok(None); };
    let path = super::approvals_db_path(&home);
    let directory_path = path.parent().ok_or_else(denied)?;
    let private = match OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(directory_path) {
        Ok(file) => Some(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let user = token_information(TokenUser)?;
    if let Some(private) = private {
        validate_entry(&private, true)?;
        validate_security(&private, &user, true)?;
        directories.push(private);
        if let Some(file) = checked_file(&path, &user, true)? {
            let verify = || -> io::Result<()> {
                for suffix in ["-wal", "-shm", "-journal"] {
                    checked_file(&directory_path.join(format!("{}{suffix}", super::APPROVALS_DB)), &user, false)?;
                }
                Ok(())
            };
            verify()?;
            let connection = rusqlite::Connection::open_with_flags(&path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(io::Error::other)?;
            let fresh = checked_file(&path, &user, true)?.ok_or_else(denied)?;
            if identity(&file)? != identity(&fresh)? { return Err(denied()); }
            verify()?;
            return Ok(Some(Connection { connection, _file: file, _directories: directories }));
        }
    }
    match std::fs::symlink_metadata(home.join(super::APPROVALS_DB)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other("legacy approvals database requires secure migration before identity changes")),
    }
}
