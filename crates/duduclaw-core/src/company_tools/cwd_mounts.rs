//! Additional evidence required before treating an opened cwd as outside home.
use super::*;

#[cfg(target_os = "linux")]
pub(super) fn approve_outside(cwd: &File) -> io::Result<()> {
    let dev = cwd.metadata().map_err(|_| denied())?.dev() as libc::dev_t;
    // Use the held object, not the caller's spelling. Deleted/detached objects
    // and procfs failures cannot supply sufficient outside-home evidence.
    let path = std::fs::read_link(format!("/proc/self/fd/{}", cwd.as_raw_fd()))
        .map_err(|_| denied())?;
    if identity(&super::open_path(&path).map_err(|_| denied())?)? != identity(cwd)? {
        return Err(denied());
    }
    approve_mountinfo(&path, (libc::major(dev), libc::minor(dev)),
        std::fs::read("/proc/self/mountinfo"))
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
struct Mount {
    device: (u32, u32),
    root: PathBuf,
    point: PathBuf,
}

#[cfg(any(target_os = "linux", test))]
fn decimal(field: &[u8]) -> io::Result<u32> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) { return Err(denied()); }
    std::str::from_utf8(field).map_err(|_| denied())?
        .parse().map_err(|_| denied())
}

#[cfg(any(target_os = "linux", test))]
fn unescape(field: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoded = Vec::with_capacity(field.len());
    let mut bytes = field.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            if byte == 0 || byte.is_ascii_whitespace() { return Err(denied()); }
            decoded.push(byte);
            continue;
        }
        let mut value = 0u16;
        for _ in 0..3 {
            let digit = bytes.next().ok_or_else(denied)?;
            if !(b'0'..=b'7').contains(&digit) { return Err(denied()); }
            value = value * 8 + u16::from(digit - b'0');
        }
        if value == 0 || value > 255 { return Err(denied()); }
        decoded.push(value as u8);
    }
    Ok(decoded)
}

#[cfg(any(target_os = "linux", test))]
fn mount_path(field: &[u8]) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_vec(unescape(field)?));
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(denied());
    }
    Ok(path)
}

#[cfg(any(target_os = "linux", test))]
fn parse_mountinfo(input: &[u8]) -> io::Result<Vec<Mount>> {
    // proc emits complete newline-terminated records; an empty or truncated
    // snapshot must not be interpreted as an absence of subtree mounts.
    let body = input.strip_suffix(b"\n").ok_or_else(denied)?;
    let mut mounts = Vec::new();
    for line in body.split(|b| *b == b'\n') {
        let fields: Vec<_> = line.split(|b| *b == b' ').collect();
        let separator = fields.iter().position(|f| *f == b"-").ok_or_else(denied)?;
        if separator < 6 || fields.len() != separator + 4 || fields.iter().any(|f| f.is_empty()) {
            return Err(denied());
        }
        decimal(fields[0])?;
        decimal(fields[1])?;
        let mut device = fields[2].split(|b| *b == b':');
        let major = decimal(device.next().ok_or_else(denied)?)?;
        let minor = decimal(device.next().ok_or_else(denied)?)?;
        if device.next().is_some() { return Err(denied()); }
        // Validate every field, including unrelated mounts and optional tags.
        // Unknown optional tags are valid per the mountinfo format.
        for field in &fields { unescape(field)?; }
        mounts.push(Mount { device: (major, minor),
            root: mount_path(fields[3])?, point: mount_path(fields[4])? });
    }
    Ok(mounts)
}

#[cfg(any(target_os = "linux", test))]
fn approve_mountinfo(path: &Path, device: (u32, u32), input: io::Result<Vec<u8>>) -> io::Result<()> {
    if !path.is_absolute() { return Err(denied()); }
    let mounts = parse_mountinfo(&input.map_err(|_| denied())?)?;
    let mut matched = false;
    for mount in mounts {
        // Path::strip_prefix compares whole components, not string prefixes.
        if path.strip_prefix(&mount.point).is_ok() {
            matched |= mount.device == device;
            // mountinfo does not label bind mounts explicitly. Any non-root
            // filesystem subtree is insufficient evidence, including subvolumes.
            // Check across devices: a nested filesystem can hide an outer bind.
            if mount.root != Path::new("/") { return Err(denied()); }
        }
    }
    if matched { Ok(()) } else { Err(denied()) }
}

#[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
fn filesystem_type(directory: &File) -> io::Result<Vec<u8>> {
    #[cfg(not(target_os = "netbsd"))]
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    #[cfg(target_os = "netbsd")]
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: fstatfs initializes stat on success and never retains the pointer.
    #[cfg(not(target_os = "netbsd"))]
    let result = unsafe { libc::fstatfs(directory.as_raw_fd(), stat.as_mut_ptr()) };
    // NetBSD exposes the same filesystem name through its statvfs interface.
    // SAFETY: fstatvfs initializes stat on success and retains no pointer.
    #[cfg(target_os = "netbsd")]
    let result = unsafe { libc::fstatvfs(directory.as_raw_fd(), stat.as_mut_ptr()) };
    if result != 0 { return Err(denied()); }
    let stat = unsafe { stat.assume_init() };
    let end = stat.f_fstypename.iter().position(|c| *c == 0).ok_or_else(denied)?;
    if end == 0 { return Err(denied()); }
    Ok(stat.f_fstypename.iter().take(end).map(|c| *c as u8).collect())
}

#[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly", test))]
fn approve_filesystem(device: u64, parent_device: u64, filesystem: io::Result<Vec<u8>>) -> io::Result<()> {
    let filesystem = filesystem.map_err(|_| denied())?;
    if filesystem.is_empty() { return Err(denied()); }
    // The fuse family prefix is the explicit filesystem-type policy, not a
    // pathname or host allowlist match.
    let alias = filesystem == b"nullfs" || filesystem == b"bindfs"
        || filesystem.get(..4) == Some(b"fuse".as_slice());
    if device != parent_device && alias { Err(denied()) } else { Ok(()) }
}

#[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
pub(super) fn approve_outside(cwd: &File) -> io::Result<()> {
    let mut directory = cwd.try_clone().map_err(|_| denied())?;
    // Check ancestor boundaries too: a cwd below a nullfs mount has the same
    // device as its immediate parent but still aliases the source subtree.
    for _ in 0..4096 {
        let id = identity(&directory).map_err(|_| denied())?;
        let parent = child(&directory, std::ffi::OsStr::new("..")).map_err(|_| denied())?;
        let parent_id = identity(&parent).map_err(|_| denied())?;
        approve_filesystem(id.0, parent_id.0, filesystem_type(&directory))?;
        if id == parent_id { return Ok(()); }
        directory = parent;
    }
    Err(denied())
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly")))]
pub(super) fn approve_outside(_: &File) -> io::Result<()> {
    // No supported fd-based filesystem-type evidence on this Unix target.
    Err(denied())
}

#[cfg(test)]
#[path = "cwd_mounts_tests.rs"]
mod tests;
