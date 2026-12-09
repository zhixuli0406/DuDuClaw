//! Credential recipients must be the native executable, inside the live run
//! tree (checked by run_identity). Merely knowing a proof as a sibling MCP
//! process is insufficient. No client-supplied PID/path participates here.
use duduclaw_core::run_credential::RootProcess;
use std::path::{Path, PathBuf};

pub(crate) fn trusted_peer(peer: &RootProcess) -> bool {
    if !peer.is_current() || peer.identity().pid == std::process::id() { return false; }
    let expected = duduclaw_core::resolve_duduclaw_bin();
    let Ok(actual) = executable(peer) else { return false; };
    same_file(&actual, &expected) && peer.is_current()
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}
#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b, _ => false,
    }
}
#[cfg(target_os = "linux")]
fn executable(peer: &RootProcess) -> std::io::Result<PathBuf> {
    // stat the kernel executable link itself, so replacement of its old path
    // cannot make a different running image appear to be our executable.
    Ok(PathBuf::from(format!("/proc/{}/exe", peer.identity().pid)))
}
#[cfg(target_os = "macos")]
fn executable(peer: &RootProcess) -> std::io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: bounded writable buffer and kernel-derived PID.
    let len = unsafe { libc::proc_pidpath(peer.identity().pid as i32, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    if len <= 0 { return Err(std::io::Error::last_os_error()); }
    bytes.truncate(len as usize);
    while bytes.last() == Some(&0) { bytes.pop(); }
    Ok(std::ffi::OsString::from_vec(bytes).into())
}
#[cfg(windows)]
fn executable(peer: &RootProcess) -> std::io::Result<PathBuf> {
    use std::os::windows::{io::{FromRawHandle, AsRawHandle, OwnedHandle}, ffi::OsStringExt};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, peer.identity().pid) };
    if raw.is_null() { return Err(std::io::Error::last_os_error()); }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut bytes = vec![0u16; 32768];
    let mut len = bytes.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.as_raw_handle(), 0, bytes.as_mut_ptr(), &mut len) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    bytes.truncate(len as usize);
    Ok(std::ffi::OsString::from_wide(&bytes).into())
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn executable(_: &RootProcess) -> std::io::Result<PathBuf> {
    Err(std::io::ErrorKind::Unsupported.into())
}
