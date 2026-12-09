//! Cross-process check-and-execute leases for one employee conversation turn.
//! Lock files are never replaced/unlinked while the home is live. The attempt
//! marker is separate: Windows locks also exclude I/O through other handles.
use std::{fs::File, io, path::Path, time::{Duration, Instant}};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use crate::fs_safe::SafeDir;

pub struct DispatchLease { _file: File, _directory: SafeDir }

fn directory(home: &Path, agent: &str, turn: &str, create: bool) -> io::Result<Option<SafeDir>> {
    if !duduclaw_core::is_valid_agent_id(agent)
        || !crate::computer_use_sessions::turns::valid_turn_id(turn) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid dispatch identity"));
    }
    let mut dir = SafeDir::open_root(home)?;
    for (name, create) in [("agents", false), (agent, false), ("run", create), ("owner-ask", create)] {
        let Some(child) = dir.child_dir(name, create)? else {
            return if create { Err(io::ErrorKind::NotFound.into()) } else { Ok(None) };
        };
        dir = child;
    }
    // A fixed ASCII component avoids turn-id aliases and platform path limits.
    dir.child_dir(&hex::encode(Sha256::digest(turn.as_bytes())), create)
}

/// Call on a blocking worker. Every ordinary tool holds a shared lease from
/// before the pause query until execution ends. Asking holds the exclusive
/// lease through the gateway claim/response (including an uncertain failure).
pub fn acquire(home: &Path, agent: &str, turn: &str, exclusive: bool) -> io::Result<DispatchLease> {
    let dir = directory(home, agent, turn, true)?.ok_or(io::ErrorKind::NotFound)?;
    dir.create_file_new("dispatch.lock", b"")?;
    let file = dir.open_read_checked("dispatch.lock", true)?.ok_or(io::ErrorKind::NotFound)?;
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        let result = if exclusive { FileExt::try_lock_exclusive(&file) }
            else { FileExt::try_lock_shared(&file) };
        match result {
            Ok(()) => return Ok(DispatchLease { _file: file, _directory: dir }),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {},
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "owner ask dispatch barrier busy"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A lost response or cancelled request cannot reopen the turn for another
/// process. This monotonic marker supplements the gateway's authoritative pause.
pub fn attempted(home: &Path, agent: &str, turn: &str) -> io::Result<bool> {
    let Some(dir) = directory(home, agent, turn, false)? else { return Ok(false); };
    Ok(dir.open_read_checked("attempted", true)?.is_some())
}

/// Caller holds the exclusive dispatch lease. Publish before submitting Ask.
pub fn mark_attempt(home: &Path, agent: &str, turn: &str) -> io::Result<bool> {
    directory(home, agent, turn, false)?.ok_or(io::ErrorKind::NotFound)?
        .create_file_new("attempted", b"paused\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_dispatches_overlap_but_exclude_ask() {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::create_dir_all(home.path().join("agents/worker")).unwrap();
        let first = acquire(home.path(), "worker", "turn", false).unwrap();
        let second = acquire(home.path(), "worker", "turn", false).unwrap();
        let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
        let writer = dir.open_read_checked("dispatch.lock", true).unwrap().unwrap();
        assert!(FileExt::try_lock_exclusive(&writer).is_err());
        // A different turn must never wait for this question.
        let _other = acquire(home.path(), "worker", "other-turn", true).unwrap();
        drop(first);
        assert!(FileExt::try_lock_exclusive(&writer).is_err());
        drop(second);
        FileExt::try_lock_exclusive(&writer).unwrap();
    }

    #[test]
    fn dispatch_barrier_child() {
        let Some(home) = std::env::var_os("DUDUCLAW_OWNER_ASK_BARRIER_TEST_HOME") else { return; };
        let home = std::path::PathBuf::from(home);
        let dir = directory(&home, "worker", "turn", false).unwrap().unwrap();
        let contender = dir.open_read_checked("dispatch.lock", true).unwrap().unwrap();
        assert!(FileExt::try_lock_shared(&contender).is_err());
        drop(contender);
        std::fs::write(home.join("child-ready"), b"ready").unwrap();
        let _lease = acquire(&home, "worker", "turn", false).unwrap();
        assert!(attempted(&home, "worker", "turn").unwrap());
        std::fs::write(home.join("child-acquired"), b"paused").unwrap();
    }

    #[test]
    fn dispatch_barrier_and_attempt_survive_client_process_boundary() {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::create_dir_all(home.path().join("agents/worker")).unwrap();
        let lease = acquire(home.path(), "worker", "turn", true).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "owner_ask::dispatch_barrier::tests::dispatch_barrier_child"])
            .env("DUDUCLAW_OWNER_ASK_BARRIER_TEST_HOME", home.path()).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !home.path().join("child-ready").exists() {
            if Instant::now() >= deadline {
                let _ = child.kill(); let _ = child.wait();
                panic!("child never reached dispatch");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!home.path().join("child-acquired").exists());
        assert!(mark_attempt(home.path(), "worker", "turn").unwrap());
        drop(lease);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill(); let _ = child.wait();
                panic!("child did not finish after releasing the barrier");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(home.path().join("child-acquired").exists());
        assert!(!attempted(home.path(), "worker", "other-turn").unwrap());
    }
}
