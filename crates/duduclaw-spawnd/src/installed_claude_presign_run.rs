//! Disposable launch, capture and cleanup of one private B2 run.
use super::*;
use crate::{
    admission::HostProgress,
    bootstrap::{BootstrapPlan, Trampoline},
    bootstrap_mounts::{self, RootPublicationAnchors},
    channels::{ConnectionRevoker, RevocablePair},
    egress::EgressControlClient,
    fds::{self, SnapshotAuthority},
    native_trampoline::{ForwarderProfile, NativeProfile, NativeTrampoline},
    registry::{AccountState, EmployeeAccount, Registry},
    storage::{LoopStorage, ProvisionRequest, Storage},
    systemd::{PresignMode, UnitPolicy, linux::{StartedUnit, Systemd}},
};
use duduclaw_isolation::{execution::RunOutcome, ids::EmployeeId, ipc::InputFd};
use super::capture::private::{self as live, LiveInput, PendingEvidence};
use nix::fcntl::OFlag;
use std::{
    os::{fd::{AsFd, OwnedFd}, unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt}},
    path::PathBuf,
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SCRATCH: &str = "/mnt/duduclaw-claude-presign";
const ACTIVE: &str = "active";
const PROMPT: &[u8] = b"Private launch check";
const SYSTEM_PROMPT: &[u8] = b"Wait for input.";
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(super) struct LeaseBinding {
    pub run: RunHandle,
    pub employee: EmployeeId,
    pub uid: u32,
    pub boot_id: String,
    pub policy: Sha256Digest,
}

/// A provider-specific, reviewed adapter owns credential delivery and remote
/// status checks. This interface accepts no CLI claims, files, or bearer bytes.
pub(super) trait TestLease {
    /// Returns the monotonic expiry of the verified provider grant.
    fn activate(&mut self, binding: &LeaseBinding) -> io::Result<Instant>;
    fn revoke_and_verify(&mut self, binding: &LeaseBinding) -> io::Result<()>;
}

struct PresignAccounts<'a> { probe: Option<&'a ReviewedElf> }

impl crate::accounts::InstallationEvidence for PresignAccounts<'_> {
    fn external_nss_range_reserved_and_enumerable(&self, _: duduclaw_isolation::ids::UidRange) -> io::Result<()> { Err(denied()) }
    fn no_existing_file_owner(&self, _: u32) -> io::Result<()> { Err(denied()) }
    fn ssh_public_key_and_forwarding_denied(&self, account: &str) -> io::Result<()> {
        use crate::installed::fresh_evidence::{PRESIGN_SSH_PROBE, presign_ssh_denied};
        let pin = self.probe.ok_or_else(|| io::Error::other("reviewed private SSH probe is required on an sshd host"))?;
        let path = Path::new(PRESIGN_SSH_PROBE);
        let parent = io(Directory::open(path.parent().ok_or_else(denied)?))?;
        let name = path.file_name().and_then(|name| name.to_str()).ok_or_else(denied)?;
        let arch = io(duduclaw_run::seccomp::Architecture::native())?;
        presign_ssh_denied(account, || check_elf(&parent, name, arch, pin.size_bytes, pin.sha256))
    }
}

fn verify_account(account: &EmployeeAccount, input: &ReviewedInputs) -> io::Result<()> {
    let registry = Registry { employees: vec![account.clone()], ..Registry::default() };
    registry.verify(&mut crate::accounts::LinuxAccounts {
        evidence: &PresignAccounts { probe: input.ssh_probe.as_ref() },
    })
}

extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Release);
}

fn install_signal_handlers() -> io::Result<()> {
    // This command runs as a dedicated systemd MainPID and exits after one run.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = interrupt as *const () as usize;
    unsafe { libc::sigemptyset(&mut action.sa_mask) };
    for signal in [libc::SIGTERM, libc::SIGINT] {
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn check_interrupt() -> io::Result<()> {
    if INTERRUPTED.load(Ordering::Acquire) { return Err(io::ErrorKind::Interrupted.into()); }
    Ok(())
}

struct UidFence {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl UidFence {
    fn start(uid: u32, cgroup: String, cancelled: Arc<AtomicBool>) -> io::Result<Self> {
        if !crate::accounts::unexpected_processes(uid, None)?.is_empty() {
            return Err(denied());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let timer = stop.clone();
        let worker = thread::Builder::new().name("presign-uid-fence".into()).spawn(move || {
            while !timer.load(Ordering::Acquire) {
                if INTERRUPTED.load(Ordering::Acquire)
                    || !crate::accounts::unexpected_processes(uid, Some(&cgroup)).is_ok_and(|found| found.is_empty()) {
                    cancelled.store(true, Ordering::Release);
                    break;
                }
                thread::park_timeout(Duration::from_millis(25));
            }
        })?;
        Ok(Self { stop, worker: Some(worker) })
    }
}

impl Drop for UidFence {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

trait Lifecycle {
    fn launch(&mut self) -> io::Result<()>;
    fn revoke(&mut self) -> io::Result<()>;
    fn close_bootstrap(&mut self) -> io::Result<()>;
    fn stop_and_verify(&mut self) -> io::Result<()>;
    fn release_storage(&mut self) -> io::Result<()>;
    fn clear_intent(&mut self) -> io::Result<()>;
}

fn run_lifecycle(state: &mut impl Lifecycle) -> io::Result<()> {
    let outcome = state.launch();
    let revoke = state.revoke();
    let close = state.close_bootstrap();
    let idle = state.stop_and_verify();
    // Keep the lease pinned when B2 or the kernel might still hold it.
    if close.is_ok() && idle.is_ok() {
        state.release_storage()?;
    }
    revoke?;
    close?;
    idle?;
    state.clear_intent()?;
    outcome
}

struct PrivateRun<'a> {
    input: &'a ReviewedInputs,
    policy: &'a SignedPolicy,
    programs: PresignPrograms<'a>,
    systemd: Systemd,
    storage: LoopStorage,
    roots: RootPublicationAnchors,
    state_path: PathBuf,
    employee: EmployeeAccount,
    run: RunHandle,
    provision: RequestId,
    destroy: RequestId,
    unregister: RequestId,
    client: Option<EgressControlClient>,
    registration_attempted: bool,
    revokers: Vec<ConnectionRevoker>,
    hold_until_stopped: Vec<OwnedFd>,
    trampoline: NativeTrampoline,
    cancelled: Arc<AtomicBool>,
    monitor: Option<UidFence>,
    unit_attempted: bool,
    unit: Option<StartedUnit>,
    lease: Option<&'a mut dyn TestLease>,
    binding: LeaseBinding,
    lease_attempted: bool,
    document: Option<SignedPolicyV4>,
    evidence: Option<PendingEvidence>,
}

impl Lifecycle for PrivateRun<'_> {
    fn launch(&mut self) -> io::Result<()> {
        check_interrupt()?;
        let (record, native) = claude_policy_records(self.policy)?;
        let runtime = record.to_runtime();
        let mut projection = claude_projection(record, self.input.bridge.sha256)?;
        let launch_only = self.programs.mode == PresignMode::LaunchCheck;
        if record.mcp_acceptance.is_some()
            || !matches!((self.programs.mode, self.document.is_some(), self.lease.is_some()),
                (PresignMode::LaunchCheck, false, false) | (PresignMode::Capture, true, true)) {
            return Err(denied());
        }
        let delivery = io(duduclaw_mcp_boundary::config::ClaudeBridgeV2::new(projection.registration.clone()))?;
        projection.files = vec![delivery.file().clone()];
        let [config] = projection.files.as_slice() else { return Err(denied()); };
        if duduclaw_mcp_boundary::config::projection_name(config).map_err(|_| denied())? != "mcp.json" {
            return Err(denied());
        }
        let employee = self.employee.employee;
        let uid = self.employee.uid;
        let projection_root = io(Directory::open(&self.state_path.join("projections")))?;
        let dir = io(projection_root.create_child(&employee_hex(employee)))?;
        let mut file = io(dir.create("mcp.json"))?;
        file.write_all(config.contents.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(0o444))?;
        file.sync_all()?;
        File::open(self.state_path.join("projections").join(employee_hex(employee)))?
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        io(dir.sync())?;
        io(self.storage.provision(&ProvisionRequest {
            employee, uid, operation_id: self.provision, proposal_digest: self.input.policy_sha256,
            quota: runtime.resources.disk.clone(),
        }))?;
        let storage = io(self.storage.attach(employee, uid, self.run, &runtime.resources.disk))?;
        io(storage.receipt.check(employee, self.run))?;
        for fd in [&storage.home, &storage.work] {
            if fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))?.next().transpose()?.is_some() {
                return Err(io::Error::other("private H home and work must be empty"));
            }
        }
        check_interrupt()?;
        let (mut client, profile_id, egress_process) = connect_egress(self.input, self.policy)?;
        let egress = RevocablePair::new()?;
        let mcp = RevocablePair::new()?;
        self.revokers.push(egress.revoker()?);
        self.revokers.push(mcp.revoker()?);
        let register = RequestId(crate::server::random_id()?);
        self.registration_attempted = true;
        let registered = client.register_owned(register, self.run.0, profile_id, egress.gateway);
        self.client = Some(client);
        registered?;
        if crate::installed::fresh_evidence::presign_egress_unit()? != egress_process {
            return Err(denied());
        }

        let (supervisor_uid, supervisor_gid) = crate::server::named_identity(c"duduclaw-runsup")?;
        let (gateway_uid, _) = crate::server::gateway_identity()?;
        let snapshots = bootstrap_mounts::trusted_directory(&self.state_path.join("snapshots"))?;
        let snapshot = SnapshotAuthority { gateway_uid, mount_id: fds::mount_id(snapshots.as_fd())? };
        let mut nonce = [0u8; 32];
        nonce[..16].copy_from_slice(&crate::server::random_id()?);
        nonce[16..].copy_from_slice(&crate::server::random_id()?);
        let plan = io(BootstrapPlan::from_runtime(
            self.run, employee, uid, uid, supervisor_uid, supervisor_gid, nonce, &runtime,
            false, self.prompt().len() as u64, &[InputFd::SealedMemfd { bytes: SYSTEM_PROMPT.len() as u64 }], Some(18080),
        ))?;
        let mounts = bootstrap_mounts::prepare(&plan, &storage, &self.roots)?;
        bootstrap_mounts::verify_mcp_projection(&mounts, &projection)?;
        bootstrap_mounts::verify_fresh_runtime(&mounts, &Path::new(PRIVATE_ROOT).join(RUNTIME),
            &self.input.runtime_artifacts())?;
        let measurement = {
            let runtime = File::from(mounts.executable.fd.try_clone()?);
            let bridge = bootstrap_mounts::open_verified(mounts.runtime.as_fd(), BRIDGE, self.input.bridge.sha256,
                true, Instant::now() + Duration::from_secs(15))?;
            (runtime, File::from(bridge.fd))
        };
        let forwarder = native.forwarder.as_ref().ok_or_else(denied)?;
        let profile = NativeProfile {
            runtime: native.runtime.clone(), runtime_digest: native.runtime_digest,
            forwarder: Some(ForwarderProfile {
                entry: forwarder.entry.clone(), executable_digest: forwarder.executable_digest,
                argv: io(forwarder.argv.iter().map(|arg| CString::new(arg.as_str())).collect::<std::result::Result<_, _>>())?,
                seccomp: forwarder.seccomp.clone(), seccomp_digest: forwarder.seccomp_digest,
            }),
            snapshot, tmpfs_bytes: native.tmpfs_bytes, tmpfs_inodes: native.tmpfs_inodes,
            proc_subset_pid: native.proc_subset_pid, launcher: None,
        };
        let (stdin, hold_stdin) = nix::unistd::pipe2(OFlag::O_CLOEXEC)?;
        // Claude waits for EOF before it starts the bridge. Retain only a read
        // descriptor for identity comparison. The challenge is generated later.
        if self.prompt().is_empty() || self.prompt().len() > 4096 { return Err(denied()); }
        File::from(hold_stdin).write_all(self.prompt())?;
        let live_pipes = if launch_only {
            self.hold_until_stopped.push(mcp.gateway);
            None
        } else {
            let (reader, writer) = nix::unistd::pipe2(OFlag::O_CLOEXEC)?;
            Some((stdin.try_clone()?, reader, writer, mcp.gateway))
        };
        let inputs = vec![fds::sealed_plan(self.prompt())?, fds::sealed_plan(SYSTEM_PROMPT)?];
        let sealed = io(plan.seal())?;
        let prepared = io(self.trampoline.prepare(plan, sealed, mounts, inputs, Some(stdin),
            Some(mcp.runtime), Some(egress.runtime), profile))?;
        fds::validate_bootstrap(prepared.bootstrap_for_unit.as_fd())?;
        io(self.trampoline.select_claude_bridge_v2(self.run, &measurement.1, &delivery))?;
        let unit_policy = UnitPolicy::new(self.run.0, employee, &runtime.resources, &runtime.timeouts,
            storage.receipt.device_major, storage.receipt.device_minor)?;
        let sink = fs::OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW).open("/dev/null")?;
        let metadata = sink.metadata()?;
        if !metadata.file_type().is_char_device() || libc::major(metadata.rdev()) != 1 || libc::minor(metadata.rdev()) != 3 {
            return Err(denied());
        }
        verify_account(&self.employee, self.input)?;
        let lease_deadline = if let Some(lease) = &mut self.lease {
            self.lease_attempted = true;
            let expires = lease.activate(&self.binding)?;
            let now = Instant::now();
            if expires <= now || expires > now + Duration::from_secs(300) { return Err(denied()); }
            Some(expires)
        } else { None };
        check_interrupt()?;
        self.unit_attempted = true;
        let stdout = live_pipes.as_ref().map_or(sink.as_fd(), |pipes| pipes.2.as_fd());
        self.unit = Some(self.systemd.start_presign(&unit_policy, &self.programs,
            prepared.bootstrap_for_unit.as_fd(), stdout, sink.as_fd())?);
        let unit = self.unit.as_ref().ok_or_else(denied)?;
        let cgroup = unit.cgroup.strip_prefix("/sys/fs/cgroup").map_err(|_| denied())?;
        self.monitor = Some(UidFence::start(uid, format!("/{}", cgroup.display()), self.cancelled.clone())?);
        capture::require_disposable()?;
        self.systemd.verify_presign_supervisor(self.programs.mode)?;
        check_interrupt()?;
        io(self.trampoline.bind_presign_unit(self.run, unit, self.cancelled.clone()))?;
        drop(prepared);
        drop(storage);
        let deadline = Instant::now() + Duration::from_millis(runtime.timeouts.startup_ms.min(30_000));
        loop {
            check_interrupt()?;
            if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
            match io(self.trampoline.poll(self.run))? {
                HostProgress::Running { .. } => {
                    if self.cancelled.load(Ordering::Acquire)
                        || crate::installed::fresh_evidence::presign_egress_unit()? != egress_process {
                        return Err(denied());
                    }
                    break;
                }
                HostProgress::Starting => thread::sleep(Duration::from_millis(10)),
                HostProgress::Ended(_) => return Err(io::Error::other("B2 exited before launch readback")),
            }
        }
        let bridge_ns_pid = io(self.trampoline.private_bridge_pid(self.run))?;
        let (runtime_file, bridge_file) = &measurement;
        if launch_only {
            let [channel] = self.hold_until_stopped.as_slice() else { return Err(denied()); };
            live::check_launch(live::LaunchInput {
                delivery: &delivery,
                unit, run: self.run, employee, uid, bridge_ns_pid,
                channel: channel.try_clone()?, runtime_file, bridge_file,
                deadline, cancelled: &self.cancelled,
            }, record, &projection, self.input.trampoline.sha256)?;
            check_interrupt()?;
            if !matches!(io(self.trampoline.poll(self.run))?, HostProgress::Running { .. })
                || io(self.trampoline.private_bridge_pid(self.run))? != bridge_ns_pid
                || crate::installed::fresh_evidence::presign_egress_unit()? != egress_process {
                return Err(denied());
            }
            return Ok(());
        }
        if let (Some((stdin, stdout, writer, mcp)), Some(document)) =
            (live_pipes, self.document.as_mut()) {
            drop(writer);
            let deadline = lease_deadline.ok_or_else(denied)?
                .min(Instant::now() + Duration::from_millis(runtime.timeouts.runtime_ms.min(90_000)));
            let pending = live::collect(LiveInput {
                unit, run: self.run, employee, uid, stdin, stdout, mcp,
                runtime_file, bridge_file, bridge_ns_pid, cancelled: self.cancelled.clone(), deadline,
            }, self.policy, document, self.input.bridge.sha256, self.input.trampoline.sha256)?;
            loop {
                check_interrupt()?;
                if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
                match io(self.trampoline.poll(self.run))? {
                    HostProgress::Ended(RunOutcome::Exited(0)) => break,
                    HostProgress::Ended(_) => return Err(denied()),
                    _ => thread::sleep(Duration::from_millis(10)),
                }
            }
            self.evidence = Some(pending);
        } else if self.programs.mode == PresignMode::Capture {
            return Err(denied());
        }
        Ok(())
    }

    fn revoke(&mut self) -> io::Result<()> {
        self.cancelled.store(true, Ordering::Release);
        let mut revoked = true;
        for endpoint in self.revokers.drain(..) {
            revoked &= endpoint.revoke().is_ok();
        }
        if self.registration_attempted {
            revoked &= self.client.take().is_some_and(|mut client|
                client.unregister(self.unregister, self.run.0).is_ok());
        }
        if self.lease_attempted {
            revoked &= self.lease.as_mut().is_some_and(|lease| lease.revoke_and_verify(&self.binding).is_ok());
        }
        if revoked { Ok(()) } else { Err(io::Error::other("private transport revocation is unconfirmed")) }
    }

    fn close_bootstrap(&mut self) -> io::Result<()> {
        io(self.trampoline.close(self.run))
    }

    fn stop_and_verify(&mut self) -> io::Result<()> {
        if self.unit_attempted {
            if let Some(unit) = &self.unit {
                self.systemd.kill(unit)?;
            } else {
                self.unit = self.systemd.stop_presign_run(self.run.0)?;
                if self.unit.is_none() {
                    return Err(io::Error::other("private systemd start and cleanup are unconfirmed"));
                }
            }
            if let Some(unit) = &self.unit {
                let deadline = Instant::now() + Duration::from_secs(10);
                while self.systemd.cleanup(unit)? != (true, true) {
                    if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
        self.monitor.take();
        if crate::accounts::employee_process_count(self.employee.uid, self.employee.gid)? != 0 {
            return Err(io::Error::other("private employee UID or GID remains active"));
        }
        if self.unit_attempted {
            self.systemd.finish_presign_slice(self.run.0, self.employee.employee)?;
            if let Some(unit) = &self.unit {
                self.systemd.release_reference(unit)?;
            }
        }
        self.hold_until_stopped.clear();
        Ok(())
    }

    fn release_storage(&mut self) -> io::Result<()> {
        let employee = self.employee.employee;
        for attachment in io(self.storage.attachments())? {
            io(attachment.check_identity(employee, self.run))?;
            io(self.storage.detach(&attachment))?;
        }
        io(self.storage.destroy(employee, self.destroy, self.input.policy_sha256))?;
        if !io(self.storage.attachments())?.is_empty() || !io(self.storage.traces())?.is_empty() {
            return Err(io::Error::other("private H storage release is unconfirmed"));
        }
        bootstrap_mounts::cleanup_projection(&self.roots, self.run)?;
        let projections = io(Directory::open(&self.state_path.join("projections")))?;
        let name = employee_hex(employee);
        let path = self.state_path.join("projections").join(&name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                let child = io(projections.child(&name))?;
                if io(child.entries(1))?.iter().any(|entry| entry != "mcp.json") {
                    return Err(denied());
                }
                io(projections.remove_artifact_directory(&name))?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn clear_intent(&mut self) -> io::Result<()> {
        capture::require_disposable()?;
        if crate::accounts::employee_process_count(self.employee.uid, self.employee.gid)? != 0 {
            return Err(denied());
        }
        for leaf in ["etc", "projections", "snapshots"] {
            fs::remove_dir(self.state_path.join(leaf))?;
        }
        let state = io(Directory::open(&self.state_path))?;
        io(state.remove("run.json"))?;
        fs::remove_dir(&self.state_path)?;
        File::open(SCRATCH)?.sync_all()
    }
}

impl PrivateRun<'_> {
    fn prompt(&self) -> &'static [u8] {
        if self.programs.mode == PresignMode::Capture { live::PROMPT } else { PROMPT }
    }
}

fn employee_hex(employee: EmployeeId) -> String {
    employee.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn run_check<'a>(base: &Directory, input: &'a ReviewedInputs, policy: &'a SignedPolicy,
    mode: PresignMode, lease: Option<&'a mut dyn TestLease>) -> io::Result<()> {
    install_signal_handlers()?;
    let programs = PresignPrograms {
        mode,
        trampoline: &input.trampoline,
        supervisor: input.supervisor.as_ref().ok_or_else(|| io::Error::other("reviewed private supervisor pin is required"))?,
    };
    programs.verify()?;
    let systemd = Systemd::connect()?;
    systemd.verify_presign_supervisor(mode)?;
    let document = match (mode, lease.is_some()) {
        (PresignMode::Capture, true) => {
            let candidate = read_private(base, CANDIDATE, MAX_POLICY)?;
            if manifest_digest(&candidate) != input.policy_sha256 { return Err(denied()); }
            Some(io(serde_json::from_slice::<SignedPolicyV4>(&candidate))?)
        }
        (PresignMode::LaunchCheck, false) => None,
        _ => return Err(io::Error::other("verified short-lived provider authorization and revocation are required")),
    };
    if !systemd.list_presign_runs()?.is_empty() {
        return Err(io::Error::other("existing private run requires VM recovery"));
    }
    let uid = input.employee_uid.ok_or_else(|| io::Error::other("dedicated local employee UID is required"))?;
    let employee = EmployeeAccount { employee: EmployeeId(crate::server::random_id()?), uid, gid: uid, state: AccountState::Ready };
    verify_account(&employee, input)?;
    if crate::accounts::employee_process_count(uid, uid)? != 0 {
        return Err(denied());
    }
    if !matches!(&claude_policy_records(policy)?.0.resources.disk, DiskQuota::LoopFilesystem { .. }) {
        return Err(io::Error::other("a Package H loop filesystem is required for private launch"));
    }
    let root = Path::new(SCRATCH);
    let directory = io(Directory::open(root))?;
    if File::open(root)?.metadata()?.mode() & 0o7777 != 0o700 {
        return Err(denied());
    }
    for leaf in ["images", "ledger"] {
        let dir = io(directory.child(leaf))?;
        if !io(dir.entries(1))?.is_empty() {
            return Err(io::Error::other("private launch requires freshly provisioned H directories"));
        }
    }
    let run = RunHandle(RunId(crate::server::random_id()?));
    let binding = LeaseBinding { run, employee: employee.employee, uid,
        boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim().into(), policy: input.policy_sha256 };
    let (provision, destroy, unregister) = (
        RequestId(crate::server::random_id()?), RequestId(crate::server::random_id()?),
        RequestId(crate::server::random_id()?),
    );
    check_interrupt()?;
    // Durable lockout before H opens its ledger or any transient unit can be
    // created. Existing state requires an explicit operator recovery.
    let state = directory.create_child(ACTIVE).map_err(|error| {
        if matches!(&error, duduclaw_updated::Error::Io(e) if e.kind() == io::ErrorKind::AlreadyExists) {
            io::Error::other("unfinished private launch requires VM recovery")
        } else {
            denied()
        }
    })?;
    let mut intent = io(state.create("run.json"))?;
    io(serde_json::to_writer(&mut intent, &serde_json::json!({
        "run": run, "employee": employee, "policy_sha256": input.policy_sha256,
    })))?;
    intent.sync_all()?;
    io(state.sync())?;
    for leaf in ["etc", "projections", "snapshots"] {
        io(state.create_child(leaf))?;
    }
    let state_path = root.join(ACTIVE);
    let roots = RootPublicationAnchors::new(Path::new(PRIVATE_ROOT).join(RUNTIME),
        state_path.join("etc"), state_path.join("projections"))?;
    let mut storage = io(LoopStorage::open(&root.join("images"), &root.join("ledger")))?;
    io(storage.readiness())?;
    if !io(storage.attachments())?.is_empty() || !io(storage.traces())?.is_empty() {
        return Err(io::Error::other("private H storage was not clean before launch"));
    }
    let mut private = PrivateRun {
        input, policy, programs, systemd, storage, roots, state_path, employee, run, provision, destroy, unregister,
        client: None, registration_attempted: false, revokers: Vec::new(), hold_until_stopped: Vec::new(),
        trampoline: NativeTrampoline::default(),
        cancelled: Arc::new(AtomicBool::new(false)), monitor: None, unit_attempted: false, unit: None,
        lease, binding, lease_attempted: false, document, evidence: None,
    };
    run_lifecycle(&mut private)?;
    check_interrupt()?;
    if mode == PresignMode::Capture {
        private.evidence.take().ok_or_else(denied)?.publish(run, input.bridge.sha256, input.trampoline.sha256)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fixture {
        failure: Option<&'static str>,
        steps: Vec<&'static str>,
    }

    impl Fixture {
        fn step(&mut self, stage: &'static str) -> io::Result<()> {
            self.steps.push(stage);
            if self.failure == Some(stage) {
                return if stage == "launch" { Err(io::ErrorKind::Interrupted.into()) }
                    else { Err(io::Error::other(stage)) };
            }
            Ok(())
        }
    }

    impl Lifecycle for Fixture {
        fn launch(&mut self) -> io::Result<()> { self.step("launch") }
        fn revoke(&mut self) -> io::Result<()> { self.step("revoke") }
        fn close_bootstrap(&mut self) -> io::Result<()> { self.step("close") }
        fn stop_and_verify(&mut self) -> io::Result<()> { self.step("stop") }
        fn release_storage(&mut self) -> io::Result<()> { self.step("release") }
        fn clear_intent(&mut self) -> io::Result<()> { self.step("clear") }
    }

    #[test]
    fn private_run_lifecycle_preserves_cleanup_order() {
        for failure in [None, Some("launch"), Some("revoke"), Some("close"), Some("stop"), Some("release"), Some("clear")] {
            let mut fixture = Fixture { failure, ..Fixture::default() };
            let outcome = run_lifecycle(&mut fixture);
            assert_eq!(outcome.is_ok(), failure.is_none());
            if failure == Some("launch") {
                assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::Interrupted);
            }
            assert_eq!(&fixture.steps[..4], &["launch", "revoke", "close", "stop"]);
            let expected: &[&str] = match failure {
                Some("close" | "stop") => &[],
                Some("revoke" | "release") => &["release"],
                _ => &["release", "clear"],
            };
            assert_eq!(&fixture.steps[4..], expected);
        }
    }
}
