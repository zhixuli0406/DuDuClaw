//! Intake and infrastructure checks for the disposable signing-preparation VM.
use super::*;
use duduclaw_isolation::update::ReleaseArtifact;
use duduclaw_isolation::{egress::{DnsRoute, EgressControlResponse}, ids::{RequestId, RunId}};
use duduclaw_updated::linux::external_runtime::{BRIDGE, FORWARDER};
use duduclaw_updated::publication::manifest_digest;
use std::{
    os::fd::{AsRawFd, RawFd},
    path::PathBuf,
    process::{Command, Stdio},
};

#[used]
static PRIVATE_CLAUDE_PRESIGN_MARKER: &[u8] = b"DUDUCLAW-PRIVATE-CLAUDE-PRESIGN";
const PRIVATE_ROOT: &str = "/run/duduclaw-claude-presign";
const TRAMPOLINE: &str = "duduclaw-run";
const CANDIDATE: &str = "candidate.json";
const INPUT: &str = "input.json";
const RUNTIME: &str = "runtime";
const MAX_INPUT: usize = 16 * 1024;

#[path = "installed_claude_presign_run.rs"]
mod run;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewedInputs {
    policy_sha256: Sha256Digest,
    external_claude: ExternalClaude,
    bridge: ReviewedElf,
    forwarder: ReviewedElf,
    trampoline: ReviewedElf,
    egress: Option<ReviewedElf>,
    supervisor: Option<ReviewedElf>,
    employee_uid: Option<u32>,
    ssh_probe: Option<ReviewedElf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewedElf {
    size_bytes: u64,
    sha256: Sha256Digest,
}

pub(crate) struct PresignPrograms<'a> {
    pub(crate) mode: crate::systemd::PresignMode,
    trampoline: &'a ReviewedElf,
    supervisor: &'a ReviewedElf,
}

impl PresignPrograms<'_> {
    pub(crate) fn verify(&self) -> io::Result<()> {
        use crate::systemd::{PRESIGN_SUPERVISOR, PRESIGN_TRAMPOLINE};

        verify_vm()?;
        let arch = io(duduclaw_run::seccomp::Architecture::native())?;
        for (path, pin) in [(PRESIGN_TRAMPOLINE, self.trampoline), (PRESIGN_SUPERVISOR, self.supervisor)] {
            let path = Path::new(path);
            let parent = io(Directory::open(path.parent().ok_or_else(denied)?))?;
            let name = path.file_name().and_then(|name| name.to_str()).ok_or_else(denied)?;
            check_elf(&parent, name, arch, pin.size_bytes, pin.sha256)?;
        }
        if fs::read_link("/proc/self/exe")? != Path::new(PRESIGN_SUPERVISOR)
            || elf_digest_fd(File::open("/proc/self/exe")?, arch)? != self.supervisor.sha256 {
            return Err(denied());
        }
        Ok(())
    }

    pub(crate) fn verify_running_trampoline(&self, pid: u32) -> io::Result<()> {
        let path = PathBuf::from(format!("/proc/{pid}/exe"));
        if pid <= 1 || fs::read_link(&path)? != Path::new(crate::systemd::PRESIGN_TRAMPOLINE) {
            return Err(denied());
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        let arch = io(duduclaw_run::seccomp::Architecture::native())?;
        if metadata.uid() != 0 || metadata.gid() != 0 || metadata.mode() & 0o7777 != 0o755
            || metadata.len() != self.trampoline.size_bytes || elf_digest_fd(file, arch)? != self.trampoline.sha256 {
            return Err(denied());
        }
        Ok(())
    }
}

impl ReviewedInputs {
    fn runtime_artifacts(&self) -> [ReleaseArtifact; 3] {
        let claude = &self.external_claude;
        [
            (CLAUDE_ENTRY, claude.size_bytes, claude.sha256, InstallTarget::RuntimeEntry { registry_id: "vendor-claude".into() }),
            (FORWARDER, self.forwarder.size_bytes, self.forwarder.sha256, InstallTarget::EgressForwarder),
            (BRIDGE, self.bridge.size_bytes, self.bridge.sha256, InstallTarget::McpBridge),
        ].map(|(id, size_bytes, sha256, install_target)| ReleaseArtifact {
            id: id.into(), size_bytes, sha256, mode: 0o755, install_target,
        })
    }
}

fn check_members(directory: &Directory, expected: &[&str]) -> io::Result<()> {
    let actual = io(directory.entries(expected.len()))?;
    if actual.len() != expected.len()
        || actual.iter().any(|name| !expected.contains(&name.as_str()))
    {
        return Err(io::Error::other("private input directory has unexpected members"));
    }
    Ok(())
}

fn read_private(directory: &Directory, name: &str, limit: usize) -> io::Result<Vec<u8>> {
    let file = io(directory.read(name))?;
    let metadata = file.metadata()?;
    if metadata.mode() & 0o7777 != 0o600 || metadata.len() == 0 || metadata.len() > limit as u64 {
        return Err(denied());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != metadata.len() {
        return Err(denied());
    }
    Ok(bytes)
}

fn check_elf(
    directory: &Directory,
    name: &str,
    arch: duduclaw_run::seccomp::Architecture,
    size: u64,
    sha256: Sha256Digest,
) -> io::Result<()> {
    let file = io(directory.read(name))?;
    let metadata = file.metadata()?;
    if !nonzero(sha256) || metadata.len() != size || metadata.mode() & 0o7777 != 0o755
        || elf_digest_fd(file, arch)? != sha256 {
        return Err(io::Error::other(format!("private ELF measurement differs for {name}")));
    }
    Ok(())
}

fn verify_candidate(base: &Directory) -> io::Result<(ReviewedInputs, SignedPolicy)> {
    check_members(base, &[CANDIDATE, INPUT, RUNTIME, TRAMPOLINE])?;
    let input: ReviewedInputs = io(serde_json::from_slice(&read_private(base, INPUT, MAX_INPUT)?))?;
    let candidate = read_private(base, CANDIDATE, MAX_POLICY)?;
    if manifest_digest(&candidate) != input.policy_sha256 {
        return Err(io::Error::other("reviewed candidate policy digest differs"));
    }
    let policy = parse_policy(&candidate)?;
    let (runtime, _) = claude_policy_records(&policy)?;
    if runtime.mcp_acceptance.is_some() || policy.dns_probe_name.is_none() {
        return Err(denied());
    }
    let arch = io(duduclaw_run::seccomp::Architecture::native())?;
    let descriptor = check_inputs(
        &policy,
        arch,
        input.external_claude.sha256,
        input.external_claude.size_bytes,
        input.forwarder.sha256,
    )?;
    if *descriptor != input.external_claude {
        return Err(io::Error::other("reviewed official Claude descriptor differs"));
    }
    claude_projection(runtime, input.bridge.sha256)?;
    let dir = io(base.child(RUNTIME))?;
    check_members(&dir, &[CLAUDE_ENTRY, FORWARDER, BRIDGE])?;
    check_elf(&dir, CLAUDE_ENTRY, arch, descriptor.size_bytes, descriptor.sha256)?;
    for (directory, name, input) in [
        (&dir, FORWARDER, &input.forwarder),
        (&dir, BRIDGE, &input.bridge),
        (base, TRAMPOLINE, &input.trampoline),
    ] {
        check_elf(directory, name, arch, input.size_bytes, input.sha256)?;
    }
    crate::bootstrap_mounts::verify_presign_runtime(&Path::new(PRIVATE_ROOT).join(RUNTIME), &input.runtime_artifacts())?;
    Ok((input, policy))
}

fn verify_vm() -> io::Result<()> {
    capture::require_disposable()?;
    // Require a native systemd boot, its real v2 cgroup filesystem and a
    // recognized VM. The operator still attests native CPU execution.
    let init = fs::read_link("/proc/1/exe")?;
    let cgroup = crate::bootstrap_mounts::trusted_directory(Path::new("/sys/fs/cgroup"))?;
    if init.file_name() != Some(std::ffi::OsStr::new("systemd"))
        || filesystem(cgroup.as_raw_fd())? != libc::CGROUP2_SUPER_MAGIC as libc::c_long
        || std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS").is_some()
        || virtualization("--vm")? != Some(0)
        || virtualization("--container")? != Some(1)
        || !crate::systemd::linux::Systemd::connect()?.list_runs()?.is_empty()
    {
        return Err(io::Error::other("private intake requires native systemd, cgroup v2 and no existing runs"));
    }
    Ok(())
}

fn virtualization(kind: &str) -> io::Result<Option<i32>> {
    let path = Path::new("/usr/bin/systemd-detect-virt");
    crate::bootstrap_mounts::trusted_directory(Path::new("/usr/bin"))?;
    let binary = open(path)?.metadata()?;
    if binary.uid() != 0 || binary.mode() & 0o022 != 0 {
        return Err(denied());
    }
    Ok(Command::new(path)
        .args([kind, "--quiet"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .code())
}

pub(super) fn filesystem(fd: RawFd) -> io::Result<libc::c_long> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() }.f_type)
}

fn connect_egress(input: &ReviewedInputs, policy: &SignedPolicy)
    -> io::Result<(crate::egress::EgressControlClient, ProfileId, (u32, u64))> {
    use crate::installed::fresh_evidence::{PRESIGN_EGRESS, presign_egress_unit};

    let reviewed = input.egress.as_ref().ok_or_else(|| io::Error::other("reviewed egress binary pin is required"))?;
    let arch = io(duduclaw_run::seccomp::Architecture::native())?;
    let path = Path::new(PRESIGN_EGRESS);
    let parent = io(Directory::open(path.parent().ok_or_else(denied)?))?;
    let name = path.file_name().and_then(|name| name.to_str()).ok_or_else(denied)?;
    check_elf(&parent, name, arch, reviewed.size_bytes, reviewed.sha256)?;
    let before = presign_egress_unit()?;
    let mut status = String::new();
    File::open(format!("/proc/{}/status", before.0))?.take(16 * 1024 + 1).read_to_string(&mut status)?;
    let (uid, gid) = crate::server::named_identity(c"duduclaw-egress")?;
    if status.len() > 16 * 1024 || crate::accounts::process_uids(&status)? != [uid; 4]
        || crate::accounts::process_gids(&status)? != [gid; 4] {
        return Err(denied());
    }
    let process = File::open(format!("/proc/{}/exe", before.0))?;
    let metadata = process.metadata()?;
    if metadata.uid() != 0 || metadata.gid() != 0 || metadata.mode() & 0o7777 != 0o755
        || metadata.len() != reviewed.size_bytes || elf_digest_fd(process, arch)? != reviewed.sha256 {
        return Err(denied());
    }
    let dns = policy.dns_probe_name.clone().ok_or_else(denied)?;
    let (runtime, _) = claude_policy_records(policy)?;
    let NetworkPolicy::Egress(profile) = runtime.network else { return Err(denied()); };
    let mut client = crate::egress::EgressControlClient::connect()?;
    let request = || crate::server::random_id().map(RequestId);
    if !matches!(client.probe_dns(request()?, dns)?,
        EgressControlResponse::DnsProbed { route: DnsRoute::ResolvedVarlink, resolved: true, public_addresses: 1..=64 }) {
        return Err(io::Error::other("private egress DNS readback failed"));
    }
    if presign_egress_unit()? != before {
        return Err(denied());
    }
    Ok((client, profile, before))
}

fn check_egress(input: &ReviewedInputs, policy: &SignedPolicy) -> io::Result<()> {
    let (mut client, profile, before) = connect_egress(input, policy)?;
    let request = || crate::server::random_id().map(RequestId);
    let run = RunId(crate::server::random_id()?);
    let pair = crate::channels::RevocablePair::new()?;
    let revoke = pair.revoker()?;
    // Keep the runtime endpoint private. No application process receives it.
    // Generate both request IDs before registering so cleanup needs no entropy.
    let (register, unregister) = (request()?, request()?);
    let result = client.register_owned(register, run, profile, pair.gateway)
        .and_then(|()| client.unregister(unregister, run));
    let revoked = revoke.revoke();
    result?;
    revoked?;
    if crate::installed::fresh_evidence::presign_egress_unit()? != before {
        return Err(denied());
    }
    capture::require_disposable()?;
    Ok(())
}

pub fn preflight(arguments: &[OsString]) -> io::Result<()> {
    let [mode] = arguments else {
        return Err(io::Error::other("usage: duduclaw-claude-presign preflight | egress-check | launch-check | capture-check"));
    };
    if mode != "preflight" && mode != "egress-check" && mode != "launch-check" && mode != "capture-check" {
        return Err(io::Error::other("private presign launch is unavailable"));
    }
    // The linked marker has no authorization semantics.
    std::hint::black_box(PRIVATE_CLAUDE_PRESIGN_MARKER);
    verify_vm()?;
    let path = Path::new(PRIVATE_ROOT);
    let pinned = crate::bootstrap_mounts::trusted_directory(path)?;
    if File::from(pinned).metadata()?.mode() & 0o7777 != 0o700 {
        return Err(denied());
    }
    let base = io(Directory::open(path))?;
    let (input, policy) = verify_candidate(&base)?;
    capture::require_disposable()?;
    if mode == "capture-check" {
        // No released provider adapter can prove both active authorization and
        // revocation. Files, ambient credentials and operator flags cannot fill it.
        run::run_check(&base, &input, &policy, crate::systemd::PresignMode::Capture, None)?;
    } else if mode == "launch-check" {
        run::run_check(&base, &input, &policy, crate::systemd::PresignMode::LaunchCheck, None)?;
        println!("Private B2 launch and cleanup verified. MCP evidence remains pending.");
    } else if mode == "egress-check" {
        check_egress(&input, &policy)?;
        println!("Private egress DNS, registration and revocation verified. Launch and MCP evidence are pending.");
    } else {
        println!("Private input measurements match for {}. Launch and MCP evidence are pending.", input.external_claude.version);
    }
    Ok(())
}
