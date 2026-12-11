//! An admitted cwd is an open directory, never a path to reopen at spawn.
use std::{io, path::{Path, PathBuf}, process::Command, sync::Arc};

#[cfg(unix)]
#[path = "cwd_unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "cwd_windows.rs"]
mod platform;

#[derive(Debug)]
pub struct AuthorizedCwd {
    path: PathBuf,
    directory: Arc<platform::Directory>,
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, super::fingerprint::CWD_NEEDS_ADMIN_REVIEW)
}

impl AuthorizedCwd {
    pub(super) fn open(home: &Path, agent: &str, path: &Path) -> io::Result<Self> {
        let (directory, path) = platform::Directory::open(home, agent, path)?;
        Ok(Self { path, directory: Arc::new(directory) })
    }

    /// For fingerprinting/display only. Spawn must use `apply`, not this path.
    pub fn fingerprint_path(&self) -> &Path { &self.path }

    /// Keep `self` alive through spawn (including asynchronous backend work).
    /// Unix additionally transfers an Arc into the native command's hook.
    pub fn apply(&self, command: &mut Command) -> io::Result<()> {
        // Protected backends serialize commands and cannot carry directory
        // handles/pre_exec hooks. Refuse instead of losing the cwd pin.
        crate::execution_gate::check_local(crate::execution_gate::ExecutionClass::ThirdPartyMcp)?;
        if command.get_current_dir().is_some() { return Err(denied()); }
        platform::apply(self.directory.clone(), command)
    }
}

// The Windows policy is equality of volume + file ID, never a path prefix.
// Kept platform-independent so the policy can be tested on Unix CI too.
#[cfg(any(windows, test))]
fn windows_owner_matches(candidate: (u32, u32, u32), owner: (u32, u32, u32)) -> bool {
    candidate == owner
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::*;
    #[derive(Debug)]
    pub struct Directory;
    impl Directory {
        pub fn open(_: &Path, _: &str, _: &Path) -> io::Result<(Self, PathBuf)> { Err(denied()) }
    }
    pub fn apply(_: Arc<Directory>, _: &mut Command) -> io::Result<()> { Err(denied()) }
}

#[cfg(test)]
#[path = "cwd_tests.rs"]
mod tests;
