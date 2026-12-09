//! Host-owned, cross-process check-and-execute leases for one turn.
//! Employee file tools cannot write <home>/run; same-user Bash remains a
//! documented speed bump, not an OS security boundary. Persisted identities
//! detect replaced turn locks even when replacement precedes a new opener.
use std::{fs::File, io, path::Path, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use crate::fs_safe::{SafeDir, refused};

const WAIT: Duration = Duration::from_secs(35);
const GRACE: Duration = Duration::from_secs(3600);

// Admission covers opening and waiting; the returned dispatch lease then
// excludes cleanup of its turn. Cleanup takes admission exclusive before its
// per-turn try-exclusive, excluding both holders and already-open waiters.
pub struct DispatchLease {
    _file: File, _intent: Option<File>, _directory: SafeDir, _root: SafeDir,
}

fn namespace(home: &Path, create: bool) -> io::Result<Option<SafeDir>> {
    let root = SafeDir::open_root(home)?;
    let Some(run) = root.child_dir("run", create)? else { return Ok(None); };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = run.metadata()?;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
            return Err(refused("host-owned run directory required"));
        }
    }
    run.private_child_dir("owner-ask", create)
}

fn directory(home: &Path, agent: &str, turn: &str, create: bool) -> io::Result<Option<SafeDir>> {
    if !duduclaw_core::is_valid_agent_id(agent)
        || !crate::turn_context::valid_turn_id(turn) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid dispatch identity"));
    }
    let Some(root) = namespace(home, create)? else { return Ok(None); };
    let Some(agent) = root.private_child_dir(agent, create)? else { return Ok(None); };
    agent.private_child_dir(&hex::encode(Sha256::digest(turn.as_bytes())), create)
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    if m.nlink() != 1 { return Err(refused("unlinked or aliased dispatch file")); }
    Ok(format!("{}:{}", m.dev(), m.ino()))
}
#[cfg(windows)]
fn identity(file: &File) -> io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.nNumberOfLinks != 1 { return Err(refused("aliased dispatch file")); }
    Ok(format!("{}:{}:{}", info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}
#[cfg(not(any(unix, windows)))]
fn identity(_: &File) -> io::Result<String> { Err(refused("dispatch identity unavailable")) }

fn open(dir: &SafeDir, name: &str) -> io::Result<File> {
    dir.open_read_checked(name, true)?.ok_or_else(|| refused("missing dispatch file"))
}
fn verify(dir: &SafeDir, name: &str, file: &File) -> io::Result<()> {
    if identity(file)? != identity(&open(dir, name)?)? {
        return Err(refused("dispatch file replaced"));
    }
    Ok(())
}
fn contended(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock
        || e.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}
fn wait(file: &File, exclusive: bool, until: Instant) -> io::Result<()> {
    loop {
        match if exclusive { FileExt::try_lock_exclusive(file) } else { FileExt::try_lock_shared(file) } {
            Ok(()) => return Ok(()),
            Err(e) if contended(&e) => {},
            Err(e) => return Err(e),
        }
        if Instant::now() >= until {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "owner ask dispatch barrier busy"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn root_lock(root: &SafeDir, name: &str, exclusive: bool) -> io::Result<File> {
    root.create_file_new(name, b"")?;
    let file = open(root, name)?;
    wait(&file, exclusive, Instant::now() + WAIT)?;
    verify(root, name, &file)?;
    Ok(file)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct State { turn: String, dispatch: String, intent: String, paused: bool }
fn state(dir: &SafeDir) -> io::Result<State> {
    let bytes = dir.read_bytes_checked("state", 4096, true)?.ok_or_else(|| refused("missing dispatch state"))?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
fn save(dir: &SafeDir, state: &State) -> io::Result<()> {
    dir.write_file_atomic("state", &serde_json::to_string(state).map_err(io::Error::other)?)
}
fn checked_files(dir: &SafeDir, turn: &str) -> io::Result<(File, File)> {
    let state = state(dir)?;
    let dispatch = open(dir, "dispatch.lock")?;
    let intent = open(dir, "intent.lock")?;
    if state.turn != turn || state.dispatch != identity(&dispatch)? || state.intent != identity(&intent)? {
        return Err(refused("dispatch identity changed"));
    }
    Ok((dispatch, intent))
}

/// Blocking worker only. Readers briefly take intent exclusively, then take
/// dispatch shared. Writers hold intent shared while waiting AND executing,
/// preventing subsequent readers from overtaking any registered writer.
pub fn acquire(home: &Path, agent: &str, turn: &str, exclusive: bool) -> io::Result<DispatchLease> {
    acquire_for(home, agent, turn, exclusive, WAIT)
}
fn acquire_for(home: &Path, agent: &str, turn: &str, exclusive: bool, timeout: Duration) -> io::Result<DispatchLease> {
    acquire_with(home, agent, turn, exclusive, timeout, || {}, || {})
}
fn acquire_with(home: &Path, agent: &str, turn: &str, exclusive: bool, timeout: Duration,
    before_lock: impl FnOnce(), after_intent: impl FnOnce()) -> io::Result<DispatchLease> {
    let root = namespace(home, true)?.ok_or(io::ErrorKind::NotFound)?;
    let _admission = root_lock(&root, "admission.lock", false)?;
    let dir = directory(home, agent, turn, true)?.ok_or(io::ErrorKind::NotFound)?;
    let result = (|| {
        let catalog = root_lock(&root, "catalog.lock", true)?;
        if dir.entry("state")?.is_none() {
            // Never heal an incomplete/replaced namespace into an unpaused turn.
            if !dir.list()?.is_empty() { return Err(refused("incomplete dispatch state")); }
            dir.create_file_new("dispatch.lock", b"")?;
            dir.create_file_new("intent.lock", b"")?;
            save(&dir, &State { turn: turn.into(), dispatch: identity(&open(&dir, "dispatch.lock")?)?,
                intent: identity(&open(&dir, "intent.lock")?)?, paused: false })?;
        }
        let files = checked_files(&dir, turn);
        drop(catalog);
        before_lock();
        if dir.entry("finished")?.is_some() { return Err(refused("dispatch turn finished")); }
        let (file, intent) = files?;
        let until = Instant::now() + timeout;
        wait(&intent, !exclusive, until)?;
        verify(&dir, "intent.lock", &intent)?;
        after_intent();
        wait(&file, exclusive, until)?;
        // Reopen AFTER locking: a waiter must never use a detached inode.
        verify(&dir, "dispatch.lock", &file)?;
        verify(&dir, "intent.lock", &intent)?;
        checked_files(&dir, turn)?;
        if exclusive { Ok((file, Some(intent))) } else { drop(intent); Ok((file, None)) }
    })();
    match result {
        Ok((file, intent)) => Ok(DispatchLease {
            _file: file, _intent: intent, _directory: dir, _root: root,
        }),
        Err(error) => {
            // In particular, a timed-out writer must pause every client even
            // though it never obtained dispatch exclusive. Existing tools can
            // finish; no later tool is admitted past the pause query.
            if exclusive {
                // Admission still pins this directory against cleanup. Publish
                // without catalog first: even catalog contention must leave a
                // durable fence before attempting the duplicate sticky bit.
                dir.write_file_atomic("attempted", "paused\n")?;
                mark_in(&root, &dir)?;
            }
            Err(error)
        }
    }
}

/// The duplicate monotonic bit in state makes removal/recreation of attempted
/// fail closed across processes. A missing/corrupt state is always an error.
pub fn attempted(home: &Path, agent: &str, turn: &str) -> io::Result<bool> {
    let Some(root) = namespace(home, false)? else { return Ok(false); };
    let _admission = root_lock(&root, "admission.lock", false)?;
    let _catalog = root_lock(&root, "catalog.lock", true)?;
    let Some(dir) = directory(home, agent, turn, false)? else { return Ok(false); };
    checked_files(&dir, turn)?;
    Ok(state(&dir)?.paused || dir.open_read_checked("attempted", true)?.is_some()
        || dir.entry("finished")?.is_some())
}
fn mark_in(root: &SafeDir, dir: &SafeDir) -> io::Result<bool> {
    let _catalog = root_lock(root, "catalog.lock", true)?;
    let mut state = state(dir)?;
    let first = !state.paused && dir.open_read_checked("attempted", true)?.is_none();
    state.paused = true;
    // Publish the sticky bit first; a crash or marker write failure still pauses.
    save(dir, &state)?;
    dir.write_file_atomic("attempted", "paused\n")?;
    Ok(first)
}

/// Normal caller holds exclusive dispatch. The failure path may publish while
/// readers still drain; publication only narrows authority.
pub fn mark_attempt(home: &Path, agent: &str, turn: &str) -> io::Result<bool> {
    let root = namespace(home, false)?.ok_or(io::ErrorKind::NotFound)?;
    let _admission = root_lock(&root, "admission.lock", false)?;
    let dir = directory(home, agent, turn, false)?.ok_or(io::ErrorKind::NotFound)?;
    mark_in(&root, &dir)
}

/// Only the gateway instance holder calls this from periodic maintenance.
/// A completion receipt comes from the last TurnGuard, never client input or
/// mere absence in the live registry. Crash-orphaned turns remain conservative.
pub(crate) fn maintenance(home: &Path) -> io::Result<()> {
    if !duduclaw_core::gateway_instance::held(home) { return Ok(()); }
    sweep(home, SystemTime::now())
}
fn sweep(home: &Path, now: SystemTime) -> io::Result<()> {
    let pending = crate::turn_context::pending_finished_dispatch_turns();
    let Some(root) = namespace(home, false)? else {
        for (agent, turn, at) in pending {
            crate::turn_context::acknowledge_finished_dispatch_turn(&agent, &turn, at);
        }
        return Ok(());
    };
    let _catalog = root_lock(&root, "catalog.lock", true)?;
    // Persist completion even while tools are draining. No lock is removed here.
    for (agent, turn, finished) in pending {
        let persisted = crate::turn_context::with_inactive_dispatch_turn(&agent, &turn, || -> io::Result<()> {
            if let Some(dir) = directory(home, &agent, &turn, false)? {
                let seconds = finished.duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_secs();
                dir.write_file_atomic("finished", &seconds.to_string())?;
            }
            Ok(())
        });
        if let Some(result) = persisted {
            result?;
            crate::turn_context::acknowledge_finished_dispatch_turn(&agent, &turn, finished);
        }
    }
    drop(_catalog);
    let admission = open(&root, "admission.lock")?;
    match FileExt::try_lock_exclusive(&admission) {
        Ok(()) => {}, Err(e) if contended(&e) => return Ok(()), Err(e) => return Err(e),
    }
    verify(&root, "admission.lock", &admission)?;
    let _catalog = root_lock(&root, "catalog.lock", true)?;
    for agent in root.list()? {
        if agent.kind != crate::fs_safe::EntryKind::Dir || !duduclaw_core::is_valid_agent_id(&agent.name) { continue; }
        let Some(parent) = root.private_child_dir(&agent.name, false)? else { continue; };
        for entry in parent.list()? {
            if entry.kind != crate::fs_safe::EntryKind::Dir { continue; }
            let Some(dir) = parent.private_child_dir(&entry.name, false)? else { continue; };
            let Some(bytes) = dir.read_bytes_checked("finished", 32, true)? else { continue; };
            let seconds = std::str::from_utf8(&bytes).ok().and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| refused("invalid dispatch completion"))?;
            let finished = UNIX_EPOCH.checked_add(Duration::from_secs(seconds)).ok_or_else(|| refused("invalid completion time"))?;
            if now.duration_since(finished).unwrap_or_default() < GRACE { continue; }
            let state = state(&dir)?;
            if hex::encode(Sha256::digest(state.turn.as_bytes())) != entry.name { continue; }
            let removed = crate::turn_context::with_inactive_dispatch_turn(&agent.name, &state.turn, || -> io::Result<()> {
                let (dispatch, intent) = checked_files(&dir, &state.turn)?;
                // Defense in depth, including non-protocol holders. Never wait.
                if FileExt::try_lock_exclusive(&intent).is_err() || FileExt::try_lock_exclusive(&dispatch).is_err() { return Ok(()); }
                verify(&dir, "intent.lock", &intent)?;
                verify(&dir, "dispatch.lock", &dispatch)?;
                // No compliant opener can enter until admission is released.
                // Close our own handles first (Windows denies delete sharing).
                drop(dispatch); drop(intent);
                for file in dir.list()? { dir.remove_file(&file.name)?; }
                drop(dir);
                parent.remove_empty_dir(&entry.name)
            });
            if let Some(result) = removed { result?; }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
