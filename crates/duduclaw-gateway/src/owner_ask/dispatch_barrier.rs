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
const PAUSE_WAIT: Duration = Duration::from_secs(1);
const SWEEP_BATCH: usize = 64;

// Admission covers opening and waiting; the returned dispatch lease then
// excludes cleanup of its turn. Cleanup takes admission exclusive before its
// per-turn try-exclusive, excluding both holders and already-open waiters.
pub struct DispatchLease {
    _file: File, _intent: Option<File>, _directory: SafeDir, _root: SafeDir,
}

impl DispatchLease {
    /// Only the first writer owns the pre-admission reservation. Its own fence
    /// must not prevent submission, but a submitted/finished ask still does.
    pub fn attempted(&self) -> io::Result<bool> {
        if self._intent.is_none() { return Err(refused("writer lease required")); }
        let _catalog = root_lock(&self._root, "catalog.lock", true)?;
        submitted(&self._directory)
    }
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
    root_lock_for(root, name, exclusive, WAIT)
}
fn root_lock_for(root: &SafeDir, name: &str, exclusive: bool, timeout: Duration) -> io::Result<File> {
    root.create_file_new(name, b"")?;
    let file = open(root, name)?;
    wait(&file, exclusive, Instant::now() + timeout)?;
    verify(root, name, &file)?;
    Ok(file)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Pause { turn: String, lock: String, paused: bool }

// The stable agent-level lock protects pause openers against cleanup unlinking
// their per-turn lock. Neither lock is ever held while waiting for admission,
// catalog, intent, dispatch, a scan, or a tool. Cleanup only try-locks them.
fn with_pause<T>(home: &Path, agent: &str, turn: &str, create: bool,
    action: impl FnOnce(&SafeDir, &mut Pause) -> io::Result<T>) -> io::Result<Option<T>> {
    if !duduclaw_core::is_valid_agent_id(agent) || !crate::turn_context::valid_turn_id(turn) {
        return Err(refused("invalid pause identity"));
    }
    let Some(root) = namespace(home, create)? else { return Ok(None); };
    let Some(parent) = root.private_child_dir(agent, create)? else { return Ok(None); };
    let _guard = root_lock_for(&parent, "pause-catalog.lock", true, PAUSE_WAIT)?;
    let Some(dir) = parent.private_child_dir(&hex::encode(Sha256::digest(turn.as_bytes())), create)? else { return Ok(None); };
    let created = create && dir.create_file_new("pause.lock", b"")?;
    let lock = open(&dir, "pause.lock")?;
    wait(&lock, true, Instant::now() + PAUSE_WAIT)?;
    verify(&dir, "pause.lock", &lock)?;
    let mut pause = match dir.read_bytes_checked("pause", 4096, true)? {
        Some(bytes) => serde_json::from_slice::<Pause>(&bytes).map_err(io::Error::other)?,
        None if created => {
            let pause = Pause { turn: turn.into(), lock: identity(&lock)?, paused: false };
            save_pause(&dir, &pause)?;
            pause
        }
        None => return Err(refused("missing pause state")),
    };
    if pause.turn != turn || pause.lock != identity(&lock)? { return Err(refused("pause identity changed")); }
    action(&dir, &mut pause).map(Some)
}
fn save_pause(dir: &SafeDir, pause: &Pause) -> io::Result<()> {
    dir.write_file_atomic("pause", &serde_json::to_string(pause).map_err(io::Error::other)?)
}
fn check_pause(home: &Path, agent: &str, turn: &str, lock: &str, writer: bool) -> io::Result<()> {
    with_pause(home, agent, turn, false, |_, pause| {
        if pause.lock != lock || pause.paused != writer { return Err(refused("dispatch turn paused")); }
        Ok(())
    })?.ok_or_else(|| refused("missing pause store"))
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
    // Publish before ANY admission attempt, including the very first call in
    // a turn. A timeout/cancellation leaves a fence visible to a new process.
    let pause_lock = with_pause(home, agent, turn, true, |dir, pause| {
        if pause.paused { return Err(refused("dispatch turn paused")); }
        if exclusive { pause.paused = true; save_pause(dir, pause)?; }
        Ok(pause.lock.clone())
    })?.ok_or(io::ErrorKind::NotFound)?;
    let root = namespace(home, true)?.ok_or(io::ErrorKind::NotFound)?;
    let _admission = root_lock_for(&root, "admission.lock", false, timeout)?;
    check_pause(home, agent, turn, &pause_lock, exclusive)?;
    let dir = directory(home, agent, turn, false)?.ok_or(io::ErrorKind::NotFound)?;
    let result = (|| {
        let catalog = root_lock(&root, "catalog.lock", true)?;
        if dir.entry("state")?.is_none() {
            // Never heal an incomplete/replaced namespace into an unpaused turn.
            let (entries, more) = dir.list_bounded(3)?;
            if more || entries.iter().any(|e| !matches!(e.name.as_str(), "pause" | "pause.lock")) {
                return Err(refused("incomplete dispatch state"));
            }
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
        check_pause(home, agent, turn, &pause_lock, exclusive)?;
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
    if with_pause(home, agent, turn, false, |_, pause| Ok(pause.paused))?.unwrap_or(false) {
        return Ok(true);
    }
    let Some(root) = namespace(home, false)? else { return Ok(false); };
    let _admission = root_lock(&root, "admission.lock", false)?;
    if with_pause(home, agent, turn, false, |_, pause| Ok(pause.paused))?.unwrap_or(false) {
        return Ok(true);
    }
    let _catalog = root_lock(&root, "catalog.lock", true)?;
    let Some(dir) = directory(home, agent, turn, false)? else { return Ok(false); };
    checked_files(&dir, turn)?;
    submitted(&dir)
}
fn submitted(dir: &SafeDir) -> io::Result<bool> {
    Ok(state(dir)?.paused || dir.open_read_checked("attempted", true)?.is_some()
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
    sweep_with(home, now, || {})
}
fn sweep_with(home: &Path, now: SystemTime, mut scanning: impl FnMut()) -> io::Result<()> {
    let pending = crate::turn_context::pending_finished_dispatch_turns();
    let Some(root) = namespace(home, false)? else {
        for (agent, turn, at) in pending {
            crate::turn_context::acknowledge_finished_dispatch_turn(&agent, &turn, at);
        }
        return Ok(());
    };
    let Some(_sweep) = try_root_lock(&root, "sweep.lock")? else { return Ok(()); };
    let _catalog = root_lock(&root, "catalog.lock", true)?;
    // Persist completion even while tools are draining. No lock is removed here.
    for (agent, turn, finished) in pending.into_iter().take(SWEEP_BATCH) {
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
    // Listing (including name comparisons inside list_after) is entirely
    // outside admission/catalog. Only a bounded batch receives state reads;
    // persist the cursor so busy/large namespaces do not starve later turns.
    let mut cursor = match root.read_bytes_checked("sweep.cursor", 4096, true)? {
        Some(bytes) => serde_json::from_slice::<SweepCursor>(&bytes).map_err(io::Error::other)?,
        None => SweepCursor::default(),
    };
    let candidates = scan_candidates(&root, &mut cursor, now, &mut scanning)?;
    root.write_file_atomic("sweep.cursor", &serde_json::to_string(&cursor).map_err(io::Error::other)?)?;
    for (agent, name) in candidates {
        cleanup_candidate(&root, &agent, &name, now)?;
    }
    Ok(())
}

fn try_root_lock(dir: &SafeDir, name: &str) -> io::Result<Option<File>> {
    dir.create_file_new(name, b"")?;
    let file = open(dir, name)?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => { verify(dir, name, &file)?; Ok(Some(file)) }
        Err(e) if contended(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SweepCursor { after_agent: Option<String>, agent: Option<String>, after_turn: Option<String> }

fn expired(dir: &SafeDir, now: SystemTime) -> io::Result<bool> {
    let Some(bytes) = dir.read_bytes_checked("finished", 32, true)? else { return Ok(false); };
    let seconds = std::str::from_utf8(&bytes).ok().and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| refused("invalid dispatch completion"))?;
    let finished = UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
        .ok_or_else(|| refused("invalid completion time"))?;
    Ok(now.duration_since(finished).unwrap_or_default() >= GRACE)
}

fn scan_candidates(root: &SafeDir, cursor: &mut SweepCursor, now: SystemTime,
    scanning: &mut impl FnMut()) -> io::Result<Vec<(String, String)>> {
    let mut candidates = Vec::new();
    let mut budget = SWEEP_BATCH;
    while budget > 0 {
        if cursor.agent.is_none() {
            scanning();
            let (entries, _) = root.list_after(cursor.after_agent.as_deref(), 1)?;
            budget -= 1;
            let Some(entry) = entries.into_iter().next() else { *cursor = SweepCursor::default(); break; };
            cursor.after_agent = Some(entry.name.clone());
            if entry.kind != crate::fs_safe::EntryKind::Dir || !duduclaw_core::is_valid_agent_id(&entry.name) { continue; }
            cursor.agent = Some(entry.name);
            cursor.after_turn = None;
            if budget == 0 { break; }
        }
        let agent = cursor.agent.as_ref().unwrap();
        let Some(parent) = root.private_child_dir(agent, false)? else { cursor.agent = None; continue; };
        scanning();
        let (entries, next) = parent.list_after(cursor.after_turn.as_deref(), budget)?;
        budget -= entries.len().max(1);
        for entry in entries {
            if entry.kind != crate::fs_safe::EntryKind::Dir { continue; }
            scanning();
            let Some(dir) = parent.private_child_dir(&entry.name, false)? else { continue; };
            if expired(&dir, now)? { candidates.push((agent.clone(), entry.name)); }
        }
        cursor.after_turn = next;
        if cursor.after_turn.is_none() { cursor.agent = None; }
    }
    Ok(candidates)
}

fn cleanup_candidate(root: &SafeDir, agent: &str, name: &str, now: SystemTime) -> io::Result<()> {
    let Some(_admission) = try_root_lock(root, "admission.lock")? else { return Ok(()); };
    // Never wait for another lock while blocking namespace admission.
    let Some(_catalog) = try_root_lock(root, "catalog.lock")? else { return Ok(()); };
    let Some(parent) = root.private_child_dir(agent, false)? else { return Ok(()); };
    let Some(_pause_catalog) = try_root_lock(&parent, "pause-catalog.lock")? else { return Ok(()); };
    let Some(dir) = parent.private_child_dir(name, false)? else { return Ok(()); };
    if !expired(&dir, now)? { return Ok(()); }
    // Admission may have timed out before dispatch state was initialized.
    // Such a turn still has a trusted pause identity and can be reclaimed only
    // with the same positive completion and inactivity evidence.
    let dispatch_state = if dir.entry("state")?.is_some() { Some(state(&dir)?) } else { None };
    let bytes = dir.read_bytes_checked("pause", 4096, true)?.ok_or_else(|| refused("missing pause state"))?;
    let pause_state: Pause = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if hex::encode(Sha256::digest(pause_state.turn.as_bytes())) != name
        || dispatch_state.as_ref().is_some_and(|state| state.turn != pause_state.turn) { return Ok(()); }
    let removed = crate::turn_context::with_inactive_dispatch_turn(agent, &pause_state.turn, || -> io::Result<()> {
        let dispatch_files = if dispatch_state.is_some() {
            let (dispatch, intent) = checked_files(&dir, &pause_state.turn)?;
            if FileExt::try_lock_exclusive(&intent).is_err() || FileExt::try_lock_exclusive(&dispatch).is_err() { return Ok(()); }
            verify(&dir, "intent.lock", &intent)?;
            verify(&dir, "dispatch.lock", &dispatch)?;
            Some((dispatch, intent))
        } else {
            // Never remove a partially initialized dispatch lock domain.
            if dir.entry("dispatch.lock")?.is_some() || dir.entry("intent.lock")?.is_some() { return Ok(()); }
            None
        };
        let Some(pause) = try_root_lock(&dir, "pause.lock")? else { return Ok(()); };
        if identity(&pause)? != pause_state.lock { return Err(refused("pause identity changed")); }
        // A turn has a fixed-size file set. Unknown entries are retained;
        // cleanup must never scan an unbounded directory under admission.
        let (files, more) = dir.list_bounded(8)?;
        if more || files.iter().any(|f| !matches!(f.name.as_str(),
            "state" | "dispatch.lock" | "intent.lock" | "attempted" | "finished" | "pause.lock" | "pause")) {
            return Ok(());
        }
        // Admission pins dispatch openers; pause-catalog pins pre-admission
        // pause openers even after closing our handles for Windows deletion.
        drop(dispatch_files); drop(pause);
        for file in files { dir.remove_file(&file.name)?; }
        drop(dir);
        parent.remove_empty_dir(name)
    });
    if let Some(result) = removed { result?; }
    Ok(())
}

#[cfg(test)]
mod tests;
