//! One-shot intake of the root launcher's key. No filesystem/config fallback.
//! Call only from gateway hardening, before any employee process is started.

use std::sync::{Mutex, OnceLock};
use zeroize::{Zeroize, Zeroizing};

pub const KEY_PATH: &str = "/var/lib/duduclaw-protected/root.key";
/// EX_TEMPFAIL: systemd must run the root launcher for a fresh intake.
pub const RECOVERY_RESTART_EXIT_CODE: i32 = 75;
#[path = "root_key_recovery.rs"]
pub mod recovery;
#[path = "root_key_policy.rs"]
pub mod policy;
#[path = "root_key_recovery_files.rs"]
mod state_files;

#[derive(Debug)]
pub(super) struct Refusal { reason: &'static str, detail: Option<String> }
impl From<&'static str> for Refusal {
    fn from(reason: &'static str) -> Self { Self { reason, detail: None } }
}

const FD_ENV: &str = "DUDUCLAW_ROOT_KEY_FD";
pub const MODE_ENV: &str = "DUDUCLAW_PROTECTED_KEY_MODE";

#[path = "root_key_native.rs"]
mod native;
#[path = "root_key_version.rs"]
mod version;
pub use version::check_protected_version;
pub use native::{CgroupState, ExecutableState, NativeInputs, initial_user_namespace_map};
#[cfg(target_os = "linux")]
pub use native::native_host_check;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttestationMode { Container, NativeSystemd, Invalid }

/// Container detection always wins; an environment value cannot relax its rules.
pub fn attestation_mode(containerized: bool, mode: Option<&std::ffi::OsStr>) -> AttestationMode {
    if containerized { AttestationMode::Container }
    else if mode == Some(std::ffi::OsStr::new("native-systemd")) { AttestationMode::NativeSystemd }
    else { AttestationMode::Invalid }
}

#[cfg(target_os = "linux")]
pub(crate) fn offered() -> bool { std::env::var_os(FD_ENV).is_some() }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind { NotOffered, Held, Refused }

enum State {
    NotOffered,
    // The allocation stays at the same address after mlock and for process life.
    Held(Box<Zeroizing<[u8; 32]>>),
    Refused(&'static str),
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn locked_state() -> Option<std::sync::MutexGuard<'static, State>> {
    let state = STATE.get()?;
    Some(match state.lock() {
        Ok(state) => state,
        Err(poisoned) => {
            let mut state = poisoned.into_inner();
            revoke_state(&mut state, "key_state_poisoned");
            state
        }
    })
}

fn revoke_state(state: &mut State, reason: &'static str) {
    if let State::Held(key) = state { key.as_mut().zeroize(); }
    *state = State::Refused(reason);
    recovery::record_refusal(reason, None);
    policy::observe(policy::EngineSocketAction::Revoke, None);
}

// Called with the state lock held: the Held check and zeroization are one transition.
#[cfg(any(target_os = "linux", test))]
fn revoke_if_held(state: &mut State, reason: &'static str) -> bool {
    if !matches!(state, State::Held(_)) { return false; }
    revoke_state(state, reason);
    true
}

#[cfg(target_os = "linux")]
fn revoke(reason: &'static str) {
    if let Some(mut state) = locked_state() { revoke_if_held(&mut state, reason); }
    tracing::warn!(reason, "Protected root key revoked; personal accounts unavailable until restart");
}

pub fn state_kind() -> StateKind {
    match locked_state().as_deref() {
        Some(State::Held(_)) => StateKind::Held,
        Some(State::Refused(_)) => StateKind::Refused,
        _ => StateKind::NotOffered,
    }
}

pub fn refused_reason() -> Option<&'static str> {
    match locked_state().as_deref() { Some(State::Refused(reason)) => Some(*reason), _ => None }
}

pub fn is_held() -> bool { state_kind() == StateKind::Held }

/// Install a synthetic key in an isolated test process. Never available in release builds.
#[cfg(all(feature = "test-root-key", debug_assertions))]
#[doc(hidden)]
pub fn test_hold_root_key() {
    assert!(STATE.set(Mutex::new(State::Held(Box::new(Zeroizing::new([0u8; 32]))))).is_ok(),
        "root-key test requires a fresh process");
}

/// Borrow the key for one operation; the storage itself is never handed out.
pub fn with_key<T>(f: impl FnOnce(&[u8; 32]) -> T) -> Option<T> {
    match locked_state().as_deref() { Some(State::Held(key)) => Some(f(key)), _ => None }
}

/// PID 1 facts readable even when the init is non-dumpable. Never inspect its exe link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitParentFacts {
    /// Real, effective, saved and filesystem IDs, in that order.
    pub uids: [u32; 4],
    pub gids: [u32; 4],
    pub no_new_privs: u64,
    pub capabilities: [u64; 5],
    pub comm: String,
}

#[cfg(any(target_os = "linux", test))]
fn parse_init_parent_stat_comm(stat: &str) -> Option<&str> {
    let (pid, rest) = stat.split_once('(')?;
    let (comm, fields) = rest.rsplit_once(')')?;
    if pid.trim() != "1" || comm.is_empty() || !fields.starts_with(' ')
        || fields.trim().is_empty() { return None; }
    Some(comm)
}

#[cfg(any(target_os = "linux", test))]
fn parse_init_parent_facts(status: &str, stat: &str) -> Option<InitParentFacts> {
    let field = |name: &str| -> Option<&str> {
        let mut values = status.lines().filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key == name).then_some(value.trim())
        });
        let value = values.next()?;
        if values.next().is_some() { return None; }
        Some(value)
    };
    let ids = |name| -> Option<[u32; 4]> {
        let mut values = field(name)?.split_ascii_whitespace();
        let mut ids = [0; 4];
        for id in &mut ids {
            let value = values.next()?;
            if !value.bytes().all(|b| b.is_ascii_digit()) { return None; }
            *id = value.parse().ok()?;
        }
        if values.next().is_some() { return None; }
        Some(ids)
    };
    let number = |name, radix| -> Option<u64> {
        let value = field(name)?;
        if value.is_empty() || !value.chars().all(|c| c.is_digit(radix)) { return None; }
        u64::from_str_radix(value, radix).ok()
    };
    Some(InitParentFacts {
        uids: ids("Uid")?, gids: ids("Gid")?,
        no_new_privs: number("NoNewPrivs", 10)?,
        capabilities: [number("CapInh", 16)?, number("CapPrm", 16)?,
            number("CapEff", 16)?, number("CapBnd", 16)?, number("CapAmb", 16)?],
        comm: parse_init_parent_stat_comm(stat)?.to_owned(),
    })
}

/// Facts gathered from the kernel, kept separate for cross-platform tests.
#[derive(Debug, Clone)]
pub struct AttestationInputs {
    pub mode: AttestationMode,
    pub native: NativeInputs,
    pub pid: u32,
    pub ppid: u32,
    /// True only for the exact environment value DUDUCLAW_PID1_CHILD=1.
    pub pid1_child: bool,
    /// None includes any read or parse failure in /proc/1/status or /proc/1/stat.
    pub init_parent: Option<InitParentFacts>,
    pub uids: Option<[u32; 3]>,
    pub gids: Option<[u32; 3]>,
    pub no_new_privs: Option<u64>,
    /// Inheritable, permitted, effective, bounding and ambient, in that order.
    pub capabilities: [Option<u64>; 5],
    pub dumpable: i32,
    pub key_path_denied: bool,
    /// False also means the socket paths or mount table could not be inspected.
    pub sockets_absent: bool,
    pub docker_host_absent: bool,
}

pub fn attest(i: &AttestationInputs) -> Result<(), &'static str> {
    attest_with_policy(i, policy::EngineSocketAction::Revoke)
}

pub fn attest_with_policy(i: &AttestationInputs, action: policy::EngineSocketAction) -> Result<(), &'static str> {
    match i.mode {
        AttestationMode::Container if i.pid != 1 => {
            if i.ppid != 1 || !i.pid1_child { return Err("not_pid_one"); }
            let parent = i.init_parent.as_ref().ok_or("init_parent")?;
            let same_nonroot_ids = |parent: [u32; 4], own: Option<[u32; 3]>| {
                own.is_some_and(|own| own[0] != 0 && parent == [own[0]; 4])
            };
            if !same_nonroot_ids(parent.uids, i.uids) || !same_nonroot_ids(parent.gids, i.gids)
                || parent.no_new_privs != 1 || parent.capabilities != [0; 5]
                || parent.comm != "duduclaw" { return Err("init_parent"); }
        }
        AttestationMode::NativeSystemd => {
            let mut native = i.native.clone();
            if action == policy::EngineSocketAction::Warn && native.engine_scan_complete {
                native.engine_sockets_denied = true;
            }
            native::attest(&native)?;
        }
        AttestationMode::Invalid => return Err("mode"),
        AttestationMode::Container => (),
    }
    let equal_nonroot = |ids: Option<[u32; 3]>| {
        ids.is_some_and(|[real, effective, saved]| real != 0 && real == effective && real == saved)
    };
    if !equal_nonroot(i.uids) { return Err("user_ids"); }
    if !equal_nonroot(i.gids) { return Err("group_ids"); }
    if i.no_new_privs.is_none() || i.capabilities.iter().any(Option::is_none) {
        return Err("proc_status");
    }
    if i.no_new_privs != Some(1) { return Err("no_new_privs"); }
    for (value, reason) in i.capabilities.iter().zip(["cap_inh", "cap_prm", "cap_eff", "cap_bnd", "cap_amb"]) {
        if *value != Some(0) { return Err(reason); }
    }
    if i.dumpable != 0 { return Err("dumpable"); }
    if !i.key_path_denied { return Err("key_path_accessible"); }
    if i.mode == AttestationMode::Container && !i.sockets_absent { return Err("engine_socket"); }
    if !i.docker_host_absent { return Err("docker_host"); }
    Ok(())
}

/// `hardening_failure` also closes the offered descriptor without reading it.
pub(crate) fn intake(hardening_failure: Option<&'static str>) {
    STATE.get_or_init(|| Mutex::new(intake_state(hardening_failure)));
    #[cfg(target_os = "linux")]
    if (is_held() || refused_reason().is_some_and(recovery::recoverable)) && std::env::var_os(MODE_ENV).as_deref() == Some(std::ffi::OsStr::new("native-systemd")) {
        static MONITOR: OnceLock<()> = OnceLock::new();
        MONITOR.get_or_init(|| {
            let uid = unsafe { libc::getuid() };
            if std::thread::Builder::new().name("protected-key-check".into()).spawn(move || {
                let mut counter = recovery::ConsecutivePasses::default();
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    let Some(mut state) = locked_state() else { break; };
                    // Keep key borrowers out through the probe and zeroization.
                    let action = policy::read().action;
                    let probe = native::reattest(uid);
                    let warning = probe.as_ref().err().filter(|f| f.reason == "engine_socket_reachable")
                        .and_then(|f| f.detail.clone());
                    let result = native::periodic_decision(probe, action);
                    if let Err(failure) = &result {
                        let was_held = revoke_if_held(&mut state, failure.reason);
                        // A new non-transient failure permanently stops recovery,
                        // even if its probe passes again later in this process.
                        let newly_non_transient = matches!(*state, State::Refused(reason) if recovery::recoverable(reason))
                            && !recovery::recoverable(failure.reason);
                        if newly_non_transient { revoke_state(&mut state, failure.reason); }
                        if was_held || newly_non_transient {
                            recovery::record_refusal(failure.reason, failure.detail.as_deref());
                            tracing::warn!(reason = failure.reason, detail = ?failure.detail.as_deref().map(recovery::sanitize_diagnostic),
                                "Protected root key revoked; personal accounts paused");
                        }
                    }
                    let (kind, reason) = match &*state {
                        State::Held(_) => (StateKind::Held, None),
                        State::Refused(reason) => (StateKind::Refused, Some(*reason)),
                        State::NotOffered => (StateKind::NotOffered, None),
                    };
                    policy::observe(action, if kind == StateKind::Held && action == policy::EngineSocketAction::Warn && result.is_ok() {
                        warning.as_deref()
                    } else { None });
                    recovery::tick(kind, reason, result.is_ok(), &mut counter);
                }
            }).is_err() { revoke("reattest_unavailable"); }
        });
    }
}

fn intake_state(hardening_failure: Option<&'static str>) -> State {
        let Some(offered) = std::env::var_os(FD_ENV) else { return State::NotOffered; };
        #[cfg(target_os = "linux")]
        let result = linux::take(&offered, hardening_failure);
        #[cfg(not(target_os = "linux"))]
        let result: Result<Box<Zeroizing<[u8; 32]>>, Refusal> = {
            let _ = (offered, hardening_failure);
            #[cfg(unix)]
            unsafe { libc::close(3); }
            Err("inactive".into())
        };
        match result {
            Ok(key) => State::Held(key),
            Err(failure) => {
                let reason = failure.reason;
                if reason == "mount_scan_incomplete" {
                    tracing::warn!("Mount table or mount points could not be inspected");
                }
                recovery::record_refusal(reason, failure.detail.as_deref());
                tracing::warn!(reason, detail = ?failure.detail.as_deref().map(recovery::sanitize_diagnostic), "Protected root key refused; personal accounts remain disabled");
                State::Refused(reason)
            }
        }
}

/// Mountinfo escapes whitespace and backslashes in path fields with octal codes.
/// Inspect the source root (bind mounts retain it) and the source after `-` as
/// well as the destination. Abstract Unix sockets have no filesystem entry and
/// cannot be detected here, nor can sockets inside mounted directories. This
/// synchronous check runs once at key intake.
#[cfg(any(target_os = "linux", test))]
fn check_mountinfo(
    mountinfo: Option<&str>,
    mut inspect: impl FnMut(&std::path::Path) -> std::io::Result<(bool, bool)>,
) -> Result<(), &'static str> {
    let mountinfo = mountinfo.ok_or("mount_scan_incomplete")?;
    let mut has_mount = false;
    for line in mountinfo.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let separator = fields.iter().position(|field| *field == "-")
            .ok_or("mount_scan_incomplete")?;
        if separator < 6 || fields.len() != separator + 4
            || fields[0].parse::<u64>().is_err() || fields[1].parse::<u64>().is_err() {
            return Err("mount_scan_incomplete");
        }
        let root = mountinfo_path(fields[3]).ok_or("mount_scan_incomplete")?;
        let path = mountinfo_path(fields[4]).ok_or("mount_scan_incomplete")?;
        let source = mountinfo_path(fields[separator + 2]).ok_or("mount_scan_incomplete")?;
        if !path.starts_with('/') || !root.starts_with('/') {
            return Err("mount_scan_incomplete");
        }
        if path.ends_with(".sock") || engine_directory(&path) {
            return Err("engine_socket");
        }
        match inspect(std::path::Path::new(&path)) {
            Ok((true, _)) => return Err("engine_socket"),
            // Docker's /etc/hosts, hostname and resolv.conf file binds can
            // originate under /var/lib/docker/containers; they expose no
            // directory. Source directory names matter for directory mounts.
            Ok((false, true)) if engine_source_directory(&root) || engine_source_directory(&source) => {
                return Err("engine_socket");
            }
            Ok((false, _)) => (),
            Err(_) => return Err("mount_scan_incomplete"),
        }
        has_mount = true;
    }
    if !has_mount { return Err("mount_scan_incomplete"); }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn engine_directory(path: &str) -> bool {
    path.split('/').any(|part| {
        ["docker", "podman", "containerd"].iter().any(|engine| {
            part == *engine || part.strip_prefix(*engine)
                .is_some_and(|suffix| suffix.starts_with('.') || suffix.starts_with('-'))
        })
    })
}

// Docker-managed data volumes and container configuration files are not engine
// control directories. Only the remaining source components are checked.
#[cfg(any(target_os = "linux", test))]
fn engine_source_directory(path: &str) -> bool {
    let path = path.strip_prefix("/var/lib/docker/volumes/")
        .or_else(|| path.strip_prefix("/var/lib/docker/containers/"))
        .unwrap_or(path);
    engine_directory(path)
}

#[cfg(any(target_os = "linux", test))]
fn mountinfo_path(field: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(field.len());
    let mut bytes = field.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            if byte == 0 { return None; }
            decoded.push(byte);
            continue;
        }
        decoded.push(match [bytes.next()?, bytes.next()?, bytes.next()?] {
            [b'0', b'4', b'0'] => b' ',
            [b'0', b'1', b'1'] => b'\t',
            [b'0', b'1', b'2'] => b'\n',
            [b'1', b'3', b'4'] => b'\\',
            _ => return None,
        });
    }
    String::from_utf8(decoded).ok()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{ffi::OsStr, io, os::unix::fs::FileTypeExt};

    // Never retry close on Linux: the descriptor may already have been reused.
    struct CloseOffer;
    impl Drop for CloseOffer {
        fn drop(&mut self) { unsafe { libc::close(3); } }
    }

    pub(super) fn take(offered: &OsStr, failure: Option<&'static str>) -> Result<Box<Zeroizing<[u8; 32]>>, Refusal> {
        let _close = CloseOffer;
        if offered != "3" { return Err("fd_contract".into()); }
        if let Some(reason) = failure { return Err(reason.into()); }
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: valid writable stat storage; fd 3 is the fixed intake contract.
        if unsafe { libc::fstat(3, stat.as_mut_ptr()) } != 0 { return Err("fd_stat".into()); }
        let stat = unsafe { stat.assume_init() };
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG { return Err("fd_type".into()); }
        if stat.st_uid != 0 { return Err("fd_owner".into()); }
        if stat.st_mode & 0o7777 != 0o400 { return Err("fd_mode".into()); }
        if stat.st_nlink != 1 { return Err("fd_links".into()); }
        if stat.st_size != 32 { return Err("fd_size".into()); }
        // Allocate before reading: no non-zeroizing temporary copy of the key.
        let mut key = Box::new(Zeroizing::new([0u8; 32]));
        let mut read = 0;
        while read < 32 {
            let remaining = &mut key[read..];
            let n = unsafe { libc::read(3, remaining.as_mut_ptr().cast(), remaining.len()) };
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
            if n <= 0 { return Err("fd_read".into()); }
            read += n as usize;
        }
        let inputs = gather()?;
        let action = if inputs.mode == AttestationMode::NativeSystemd { policy::read().action }
            else { policy::EngineSocketAction::Revoke };
        if let Err(reason) = attest_with_policy(&inputs, action) {
            return Err(Refusal { reason, detail: if matches!(reason, "engine_socket_reachable" | "engine_socket_probe_failed") {
                inputs.native.engine_socket_detail
            } else { None } });
        }
        if inputs.mode == AttestationMode::NativeSystemd {
            policy::observe(action, if action == policy::EngineSocketAction::Warn && !inputs.native.engine_sockets_denied {
                inputs.native.engine_socket_detail.as_deref()
            } else { None });
        }
        // Best effort only: cap_drop ALL usually prevents locking large regions.
        unsafe { libc::mlock(key.as_ptr().cast(), 32); }
        Ok(key)
    }

    fn gather() -> Result<AttestationInputs, &'static str> {
        let (mut ruid, mut euid, mut suid) = (0, 0, 0);
        let (mut rgid, mut egid, mut sgid) = (0, 0, 0);
        let uids = (unsafe { libc::getresuid(&mut ruid, &mut euid, &mut suid) } == 0)
            .then_some([ruid, euid, suid]);
        let gids = (unsafe { libc::getresgid(&mut rgid, &mut egid, &mut sgid) } == 0)
            .then_some([rgid, egid, sgid]);
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let field = |name: &str, radix| -> Option<u64> {
            let mut values = status.lines().filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key == name).then_some(value.trim())
            });
            let value = u64::from_str_radix(values.next()?, radix).ok()?;
            if values.next().is_some() { return None; }
            Some(value)
        };
        let key_path_denied = std::fs::File::open(KEY_PATH).err()
            .is_some_and(|e| e.raw_os_error() == Some(libc::EACCES));
        let sockets_absent = ["/var/run/docker.sock", "/run/docker.sock", "/run/podman/podman.sock"]
            .iter().all(|p| matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound));
        if std::env::var_os(MODE_ENV).as_deref() == Some(OsStr::new("native-systemd")) {
            native::native_host_check()?;
        }
        let mode = attestation_mode(crate::ns_guard::is_containerized(),
            std::env::var_os(MODE_ENV).as_deref());
        if mode == AttestationMode::Container {
            check_mountinfo(
                std::fs::read_to_string("/proc/self/mountinfo").ok().as_deref(),
                |path| std::fs::symlink_metadata(path).map(|metadata| (metadata.file_type().is_socket(), metadata.is_dir())),
            )?;
        }
        let native = if mode == AttestationMode::NativeSystemd { native::gather(ruid) }
            else { NativeInputs::default() };
        let pid = unsafe { libc::getpid() } as u32;
        let ppid = unsafe { libc::getppid() } as u32;
        let pid1_child = std::env::var_os("DUDUCLAW_PID1_CHILD").as_deref() == Some(OsStr::new("1"));
        let init_parent = if mode == AttestationMode::Container && pid != 1 && ppid == 1 && pid1_child {
            // Non-dumpable PID 1 denies /proc/1/exe; status and stat remain readable.
            std::fs::read_to_string("/proc/1/status").ok().and_then(|status| {
                let stat = std::fs::read_to_string("/proc/1/stat").ok()?;
                parse_init_parent_facts(&status, &stat)
            })
        } else { None };
        Ok(AttestationInputs {
            mode, native,
            pid, ppid, pid1_child, init_parent,
            uids, gids,
            no_new_privs: field("NoNewPrivs", 10),
            capabilities: ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"].map(|name| field(name, 16)),
            dumpable: unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) },
            key_path_denied, sockets_absent,
            docker_host_absent: std::env::var_os("DOCKER_HOST").is_none(),
        })
    }
}

#[cfg(test)]
#[path = "root_key_tests.rs"]
mod tests;
