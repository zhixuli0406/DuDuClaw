//! Offline policy preparation, live native capture and acceptance readback.
use super::*;
use std::{
    ffi::OsString,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

#[path = "installed_claude_capture.rs"]
mod capture;
#[cfg(all(feature = "claude-presign", debug_assertions))]
#[path = "installed_claude_presign.rs"]
mod presign;
#[cfg(all(feature = "claude-presign", debug_assertions))]
pub use presign::preflight;
#[cfg(all(feature = "claude-presign", debug_assertions))]
pub(crate) use presign::PresignPrograms;

const MAX_POLICY: usize = 1024 * 1024;
const MAX_EVIDENCE: usize = 16 * 1024 * 1024;

fn open(path: &Path) -> io::Result<File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(denied());
    }
    Ok(file)
}

fn bytes(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open(path)?.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() > limit {
        return Err(denied());
    }
    Ok(data)
}

fn elf_digest(path: &Path, arch: duduclaw_run::seccomp::Architecture) -> io::Result<Sha256Digest> {
    elf_digest_fd(open(path)?, arch)
}

fn elf_digest_fd(mut file: File, arch: duduclaw_run::seccomp::Architecture) -> io::Result<Sha256Digest> {
    let metadata = file.metadata()?;
    if metadata.mode() & 0o111 == 0 || metadata.len() >= 512 * 1024 * 1024 {
        return Err(denied());
    }
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let machine = match arch {
        duduclaw_run::seccomp::Architecture::X86_64 => 62,
        duduclaw_run::seccomp::Architecture::Aarch64 => 183,
    };
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        || u16::from_le_bytes([header[18], header[19]]) != machine
    {
        return Err(denied());
    }
    let mut hash = Sha256::new();
    hash.update(header);
    let read = io::copy(&mut file.take(metadata.len() - 64 + 1), &mut hash)?;
    if read != metadata.len() - 64 {
        return Err(denied());
    }
    Ok(Sha256Digest(hash.finalize().into()))
}

fn check_inputs(
    policy: &SignedPolicy,
    arch: duduclaw_run::seccomp::Architecture,
    claude: Sha256Digest,
    claude_size: u64,
    forwarder: Sha256Digest,
) -> io::Result<&ExternalClaude> {
    let (runtime, native) = claude_policy_records(policy)?;
    let release_arch = match arch {
        duduclaw_run::seccomp::Architecture::X86_64 => duduclaw_isolation::update::Architecture::X86_64,
        duduclaw_run::seccomp::Architecture::Aarch64 => duduclaw_isolation::update::Architecture::Aarch64,
    };
    let descriptor = policy.external_claude.as_ref().ok_or_else(denied)?;
    io(descriptor.validate(release_arch, runtime.pinned_version.as_str(), claude))?;
    if descriptor.size_bytes != claude_size {
        return Err(denied());
    }
    let profile = native.forwarder.as_ref().ok_or_else(denied)?;
    if !matches!(runtime.executable, ExecutableRecord::Elf { digest, .. } if digest == claude)
        || profile.entry != "duduclaw-egress-forwarder"
        || profile.executable_digest != forwarder
        || profile.argv.first().map(String::as_str) != Some("/runtime/duduclaw-egress-forwarder")
        || native.tmpfs_bytes == 0
        || native.tmpfs_inodes == 0
    {
        return Err(denied());
    }
    io(duduclaw_run::seccomp::runtime(arch, &native.runtime, native.runtime_digest))?;
    io(duduclaw_run::seccomp::runtime(arch, &profile.seccomp, profile.seccomp_digest))?;
    io(RootPolicy::from_verified_publication(vec![runtime.to_runtime()], vec![]))?;
    Ok(descriptor)
}

/// `prepare` derives the argv from the gateway contract and writes a candidate
/// without acceptance. `verify` checks an operator-reviewed production policy
/// against the native ELF inputs and the previously collected raw transcript.
pub fn run(args: &[OsString]) -> io::Result<()> {
    let [mode, policy, artifacts, input, output, rest @ ..] = args else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: duduclaw-isolation-policy prepare SOURCE ARTIFACTS MODEL OUTPUT | verify POLICY ARTIFACTS TRANSCRIPT TRAMPOLINE | collect CANDIDATE ARTIFACTS TRAMPOLINE OUTPUT_DIR SOCKET_FD CLAUDE_PID BRIDGE_PID",
        ));
    };
    if (mode == "collect" && rest.len() != 3) || (mode != "collect" && !rest.is_empty()) {
        return Err(denied());
    }
    let raw = bytes(Path::new(policy), MAX_POLICY)?;
    let arch = io(duduclaw_run::seccomp::Architecture::native())?;
    let artifacts = Path::new(artifacts);
    let claude_path = artifacts.join(CLAUDE_ENTRY);
    let claude = elf_digest(&claude_path, arch)?;
    let bridge = elf_digest(&artifacts.join("duduclaw-mcp-bridge"), arch)?;
    let forwarder = elf_digest(&artifacts.join("duduclaw-egress-forwarder"), arch)?;
    let mut document: SignedPolicyV4 = io(serde_json::from_slice(&raw))?;
    if mode == "prepare" {
        let [runtime] = document.runtimes.as_mut_slice() else {
            return Err(denied());
        };
        if runtime.mcp_acceptance.is_some() || !runtime.fixed_args.is_empty() {
            return Err(denied());
        }
        let model = input.to_str().ok_or_else(denied)?;
        runtime.fixed_args = io(io(crate::gateway_plan::claude_arguments(model))?
            .into_iter()
            .map(Text::new)
            .collect::<std::result::Result<Vec<_>, _>>())?;
    } else if mode != "verify" && mode != "collect" {
        return Err(denied());
    }
    let policy_bytes = io(serde_json::to_vec(&document))?;
    let policy = parse_policy(&policy_bytes)?;
    let descriptor = check_inputs(&policy, arch, claude, open(&claude_path)?.metadata()?.len(), forwarder)?;
    let (runtime, native) = claude_policy_records(&policy)?;
    if mode == "collect" {
        let [socket, runtime, child] = rest else {
            return Err(denied());
        };
        let parse = |arg: &OsString| {
            arg.to_str()
                .and_then(|arg| arg.parse::<u32>().ok())
                .ok_or_else(denied)
        };
        let fd = i32::try_from(parse(socket)?).map_err(|_| denied())?;
        let trampoline = elf_digest(Path::new(input), arch)?;
        return capture::collect(
            &mut document,
            &policy,
            bridge,
            trampoline,
            fd,
            parse(runtime)?,
            parse(child)?,
            Path::new(output),
        );
    }
    if mode == "verify" {
        validate_claude_acceptance(runtime, native, bridge)?;
        let transcript = bytes(Path::new(input), MAX_EVIDENCE)?;
        let acceptance = runtime.mcp_acceptance.as_ref().ok_or_else(denied)?;
        let trampoline = elf_digest(Path::new(output), arch)?;
        let (captured, format) = capture::inspect(&transcript, runtime, native, bridge, trampoline)?;
        if io(serde_json::to_vec(acceptance))? != io(serde_json::to_vec(&captured))? {
            return Err(denied());
        }
        println!(
            "{}",
            serde_json::json!({
                "arch": std::env::consts::ARCH,
                "policy_sha256": Sha256Digest(Sha256::digest(raw).into()),
                "trampoline_sha256": trampoline,
                "capture_format": format,
                "forwarder_sha256": forwarder,
                "acceptance": acceptance,
                "external_claude": descriptor,
            })
        );
    } else {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(output)?;
        file.write_all(&policy_bytes)?;
        file.sync_all()?;
    }
    Ok(())
}
