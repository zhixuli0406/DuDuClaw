use super::*;
use std::{ffi::CString, fs::File, os::unix::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}, io::{AsRawFd, FromRawFd}, process::CommandExt}, path::Component};

#[path = "cwd_mounts.rs"]
mod mounts;

#[derive(Debug)]
pub(super) struct Directory {
    cwd: File,
    // Keep reference identities alive, including across rename/unlink.
    _home: File,
    _owner: File,
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let metadata = file.metadata()?;
    if !metadata.is_dir() { return Err(denied()); }
    Ok((metadata.dev(), metadata.ino()))
}

fn child(parent: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    let name = CString::new(name.as_bytes()).map_err(|_| denied())?;
    // Same fd-relative no-follow walk as gateway::fs_safe::SafeDir; that
    // gateway-private type is unavailable to core and the llm/CLI callers.
    // TrustedHome::resolve permits user-owned links, which cwd must refuse.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: openat returned a fresh, exclusively owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_path(path: &Path) -> io::Result<File> {
    if !path.is_absolute() { return Err(denied()); }
    // Match SafeDir's narrowly trusted macOS system aliases. Never resolve an
    // employee-controlled component before the O_NOFOLLOW walk.
    #[cfg(target_os = "macos")]
    let path = macos_system_path(path)?;
    let mut directory = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {},
            Component::Normal(name) => directory = child(&directory, name)?,
            Component::ParentDir => directory = child(&directory, std::ffi::OsStr::new(".."))?,
            _ => return Err(denied()),
        }
    }
    Ok(directory)
}

#[cfg(target_os = "macos")]
fn macos_system_path(path: &Path) -> io::Result<std::borrow::Cow<'_, Path>> {
    for (alias, target) in [("/var", "/private/var"), ("/tmp", "/private/tmp"), ("/etc", "/private/etc")] {
        if let Ok(tail) = path.strip_prefix(alias) {
            let metadata = std::fs::symlink_metadata(alias)?;
            if metadata.file_type().is_symlink() && metadata.uid() == 0
                && Path::new("/").join(std::fs::read_link(alias)?) == Path::new(target) {
                return Ok(std::borrow::Cow::Owned(Path::new(target).join(tail)));
            }
            break;
        }
    }
    Ok(std::borrow::Cow::Borrowed(path))
}

fn owned_or_outside(cwd: &File, home: &File, owner: &File) -> io::Result<bool> {
    let home_id = identity(home)?;
    let owner_id = identity(owner)?;
    let mut directory = cwd.try_clone()?;
    let mut inside_owner = false;
    let mut inside_home = false;
    // Bound races/cycles/depth; incomplete ancestry must never mean outside.
    for _ in 0..4096 {
        let id = identity(&directory)?;
        inside_owner |= id == owner_id;
        inside_home |= id == home_id;
        let parent = child(&directory, std::ffi::OsStr::new(".."))?;
        if identity(&parent)? == id {
            if inside_owner { return Ok(true); }
            if inside_home { return Ok(false); }
            mounts::approve_outside(cwd)?;
            return Ok(true);
        }
        directory = parent;
    }
    Err(denied())
}

impl Directory {
    pub(super) fn open(home: &Path, agent: &str, path: &Path) -> io::Result<(Self, PathBuf)> {
        let home = open_path(home)?;
        let agents = child(&home, std::ffi::OsStr::new("agents"))?;
        let owner = child(&agents, std::ffi::OsStr::new(agent))?;
        let cwd = open_path(path)?;
        if !owned_or_outside(&cwd, &home, &owner)? { return Err(denied()); }
        // Only the fingerprint uses a path. Require its no-follow reopening to
        // identify the held object; the command will still use the original fd.
        let canonical = path.canonicalize()?;
        if identity(&open_path(&canonical)?)? != identity(&cwd)? { return Err(denied()); }
        Ok((Self { cwd, _home: home, _owner: owner }, canonical))
    }
}

pub(super) fn apply(directory: Arc<Directory>, command: &mut Command) -> io::Result<()> {
    // SAFETY: the hook owns the fd until exec; fchdir and errno retrieval are
    // async-signal-safe. No allocation, locking, pathname lookup or Rust drop
    // runs in the child hook. CLOEXEC closes the fd on successful exec.
    unsafe { command.pre_exec(move || {
        if libc::fchdir(directory.cwd.as_raw_fd()) == 0 { Ok(()) }
        else { Err(io::Error::last_os_error()) }
    }); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestry_identity_recognizes_symlink_parent_and_dotdot_aliases() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let alice = home.join("agents/alice");
        let bob = home.join("agents/bob");
        std::fs::create_dir_all(alice.join("work")).unwrap();
        std::fs::create_dir_all(bob.join("work")).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        let home_fd = open_path(&home).unwrap();
        let owner = open_path(&alice).unwrap();
        // Deliberately hand the identity checker an aliased handle, simulating
        // an alias invisible to path-prefix checks. Production opens refuse links.
        for path in [alias.join("agents/bob/work"), bob.join("work/..")] {
            let fd = File::open(path).unwrap();
            assert!(!owned_or_outside(&fd, &home_fd, &owner).unwrap());
        }
        assert!(owned_or_outside(&File::open(alias.join("agents/alice/work/..")).unwrap(), &home_fd, &owner).unwrap());
        assert!(!owned_or_outside(&File::open(&alias).unwrap(), &home_fd, &owner).unwrap());
        assert!(open_path(&alias.join("agents/alice")).is_err());
    }
}
