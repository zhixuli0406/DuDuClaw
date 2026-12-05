//! Windows SQLite guards. No existing owner or ACL is ever repaired.
use std::{fs::{File, OpenOptions}, io, os::windows::{fs::OpenOptionsExt,
    io::AsRawHandle}, path::{Component, Path, PathBuf, Prefix}};
use windows_sys::Win32::{Security::TokenUser,
    Storage::FileSystem::*, System::{WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_RAMDISK}}};
use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_OPEN_IF, FILE_NON_DIRECTORY_FILE};
use crate::fs_safe::SafeDir;
#[cfg(test)]
use std::ptr::null_mut;
#[cfg(test)]
use windows_sys::Win32::Security::{*, Authorization::*};

// Fields drop in declaration order: SQLite closes (including its journals)
// before the no-delete-sharing DB handle and the pinned ancestor chain.
pub(crate) struct Connection {
    connection: rusqlite::Connection,
    _file: File,
    _directory: SafeDir,
}
impl std::ops::Deref for Connection {
    type Target = rusqlite::Connection;
    fn deref(&self) -> &Self::Target { &self.connection }
}
impl std::ops::DerefMut for Connection {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.connection }
}
impl std::borrow::Borrow<rusqlite::Connection> for Connection {
    fn borrow(&self) -> &rusqlite::Connection { &self.connection }
}

use duduclaw_core::windows_sqlite_security::*;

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
        crate::fs_safe::check_name(name.to_str().ok_or_else(denied)?)?;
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

fn verify_journals(directory: &SafeDir, name: &str, user: &UserToken) -> io::Result<()> {
    for suffix in ["-journal", "-wal", "-shm"] {
        if let Some(file) = directory.open_read_checked(&format!("{name}{suffix}"), true)? {
            validate_entry(&file, false)?;
            // SQLite creates these with the directory's inherited ACL. They
            // need not be protected, but must still grant only trusted SIDs.
            validate_security(&file, user, false)?;
        }
    }
    Ok(())
}

pub(super) fn open(home: &Path, name: &str) -> Result<Connection, String> {
    open_inner(home, name).map_err(|_| "secure database open unavailable".into())
}

pub(super) fn open_existing(directory: &Path, name: &str, access: super::Access) -> Result<Connection, String> {
    open_existing_inner(directory, name, access).map_err(|_| "secure database open unavailable".into())
}

pub(super) fn check_home_boundary(home: &Path) -> Result<(), String> {
    (|| -> io::Result<()> {
        let path = local_home(home)?;
        let directory = SafeDir::open_nofollow(&path, false)?;
        let user = token_information(TokenUser)?;
        validate_boundary(&directory, &user)
    })().map_err(|_| "home directory ACL boundary unavailable".into())
}

fn validate_boundary(directory: &SafeDir, user: &UserToken) -> io::Result<()> {
    // Pinning protects names, not descriptors. Validate through the nearest
    // already protected DACL so no untrusted ancestor can later grant access
    // to the database or sidecars SQLite opens lazily. Pins above it stay held.
    // The boundary must be protected from creation, normally by the OS when
    // creating the user profile. Never promote an existing directory here.
    for ancestor in directory.pinned_directories() {
        validate_entry(ancestor, true)?;
        if validate_security(ancestor, user, false)?.protected { return Ok(()); }
    }
    Err(denied())
}

// Accepted trust boundary: processes with the same user SID, including lower-
// integrity processes, are trusted, as with the same euid on Unix and the
// existing secure-db open_inner. Mandatory integrity labels are not checked.
fn open_existing_inner(directory: &Path, name: &str, access: super::Access) -> io::Result<Connection> {
    open_existing_policy(directory, name, access, false)
}

fn open_existing_policy(directory: &Path, name: &str, access: super::Access, legacy: bool) -> io::Result<Connection> {
    crate::fs_safe::check_name(name)?;
    let path = local_home(directory)?;
    let directory = SafeDir::open_nofollow(&path, false)?;
    let user = token_information(TokenUser)?;
    if legacy {
        let mut protected = false;
        for ancestor in directory.pinned_directories() {
            validate_entry(ancestor, true)?;
            if validate_legacy_security(ancestor, &user)?.protected { protected = true; break; }
        }
        if !protected { return Err(denied()); }
    } else { validate_boundary(&directory, &user)?; }
    let validate = |file: &File| -> io::Result<()> {
        if legacy { validate_legacy_security(file, &user)?; }
        else { validate_security(file, &user, false)?; }
        Ok(())
    };
    let journals = || -> io::Result<()> {
        for suffix in ["-journal", "-wal", "-shm"] {
            if let Some(file) = directory.open_read_checked(&format!("{name}{suffix}"), true)? {
                validate_entry(&file, false)?;
                validate(&file)?;
            }
        }
        Ok(())
    };
    let (access_mask, flags) = match access {
        super::Access::ReadOnly => (FILE_GENERIC_READ | READ_CONTROL,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY),
        super::Access::ReadWrite => (FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE),
    };
    let file = directory.relative_secure(name, access_mask, FILE_OPEN, FILE_NON_DIRECTORY_FILE, None)?;
    validate_entry(&file, false)?;
    validate(&file)?;
    journals()?;
    let path = path.join(name);
    let connection = rusqlite::Connection::open_with_flags(&path,
        flags | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|_| denied())?;
    // The main file and all ancestors remain pinned across SQLite's path open
    // and its later lazy journal opens. Never detach the connection from them.
    let fresh = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&path)?;
    validate_entry(&fresh, false)?;
    validate(&fresh)?;
    if identity(&file)? != identity(&fresh)? { return Err(denied()); }
    journals()?;
    Ok(Connection { connection, _file: file, _directory: directory })
}

fn private_directory(home: &Path) -> io::Result<(PathBuf, SafeDir, UserToken)> {
    let home = local_home(home)?;
    // Never canonicalize an untrusted home: walk every component no-follow.
    let directory = SafeDir::open_nofollow(&home, false)?;
    let user = token_information(TokenUser)?;
    // Home may inherit public read grants. The protected child blocks future
    // inheritance changes from home or its ancestors, including for sidecars
    // SQLite creates after this open. Never repair an existing child's ACL.
    let security = descriptor(&user, true)?;
    let directory = directory.child_dir_secure(super::PRIVATE_DIRECTORY, &security.descriptor)?;
    validate_entry(directory.directory_file(), true)?;
    validate_security(directory.directory_file(), &user, true)?;
    Ok((home, directory, user))
}

pub(super) fn private_exists(home: &Path, name: &str) -> io::Result<bool> {
    crate::fs_safe::check_name(name)?;
    let home = local_home(home)?;
    let directory = match SafeDir::open_nofollow(&home, false) {
        Ok(directory) => directory,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let user = token_information(TokenUser)?;
    if let Some(private) = directory.child_dir(super::PRIVATE_DIRECTORY, false)? {
        validate_entry(private.directory_file(), true)?;
        validate_security(private.directory_file(), &user, true)?;
        if let Some(file) = private.open_read_checked(name, true)? {
            validate_entry(&file, false)?;
            validate_security(&file, &user, true)?;
            verify_journals(&private, name, &user)?;
            return Ok(true);
        }
    }
    if directory.entry(name)?.is_some() {
        return Err(io::Error::other("legacy private database requires secure migration before this operation"));
    }
    Ok(false)
}

fn open_inner(home: &Path, name: &str) -> io::Result<Connection> {
    crate::fs_safe::check_name(name)?;
    let (home, directory, user) = private_directory(home)?;
    let security = descriptor(&user, false)?;
    let file = directory.relative_secure(name, FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL,
        FILE_OPEN_IF, FILE_NON_DIRECTORY_FILE, Some(&security.descriptor))?;
    validate_entry(&file, false)?;
    validate_security(&file, &user, true)?;
    verify_journals(&directory, name, &user)?;
    let path = super::database_path(&home, name);
    let connection = rusqlite::Connection::open_with_flags(&path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|_| denied())?;
    // The main file and every ancestor have denied delete sharing since before
    // SQLite reopened the path. Check that path resolution still names our file.
    let fresh = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&path)?;
    validate_entry(&fresh, false)?;
    validate_security(&fresh, &user, true)?;
    if identity(&file)? != identity(&fresh)? { return Err(denied()); }
    verify_journals(&directory, name, &user)?;
    Ok(Connection { connection, _file: file, _directory: directory })
}

#[cfg(test)]
#[path = "sqlite_windows_tests.rs"]
pub(super) mod tests;

#[path = "sqlite_windows_migration.rs"]
mod migration;
pub(super) use migration::open_migrating;
