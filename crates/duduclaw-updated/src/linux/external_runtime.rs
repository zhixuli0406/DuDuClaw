//! Installation and readback of the independently acquired Claude executable.
//! The install lock serializes acquisition. Readers only see complete directories.
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

use duduclaw_isolation::{
    ids::Sha256Digest,
    update::{Architecture, InstallTarget, ReleaseArtifact, ReleaseManifest},
};

use super::{
    INSTALL_ROOT,
    bootstrap_verify::{FreshTransaction, mode_of},
    download::Downloader,
    files::{Directory, copy_artifact, verify_fd},
};
use crate::{
    Error, Result,
    publication::{CLAUDE_ENTRY, ExternalClaude, POLICY_ENTRY, fresh_policy_artifact, verified_external_claude},
};

const STORE: &str = "external-runtimes";
pub const FORWARDER: &str = "duduclaw-egress-forwarder";
pub const BRIDGE: &str = "duduclaw-mcp-bridge";

fn missing(error: &Error) -> bool {
    matches!(error, Error::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
}

pub fn artifacts(claude: &ExternalClaude, manifest: &ReleaseManifest) -> Result<[ReleaseArtifact; 3]> {
    let component = |target, name| {
        let mut matching = manifest.artifacts.iter().filter(|artifact| artifact.install_target == target);
        let artifact = matching.next().ok_or(Error::Incompatible)?;
        if matching.next().is_some() || artifact.id != name || artifact.mode != 0o755 {
            return Err(Error::Incompatible);
        }
        Ok(artifact.clone())
    };
    Ok([
        ReleaseArtifact {
            id: CLAUDE_ENTRY.into(),
            sha256: claude.sha256,
            size_bytes: claude.size_bytes,
            mode: 0o755,
            install_target: InstallTarget::RuntimeEntry { registry_id: "vendor-claude".into() },
        },
        component(InstallTarget::EgressForwarder, FORWARDER)?,
        component(InstallTarget::McpBridge, BRIDGE)?,
    ])
}

fn elf_arch(mut file: &File, arch: Architecture) -> Result<()> {
    let mut header = [0; 64];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    let machine = match arch {
        Architecture::X86_64 => 62,
        Architecture::Aarch64 => 183,
    };
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        || u16::from_le_bytes([header[18], header[19]]) != machine
        || u32::from_le_bytes([header[20], header[21], header[22], header[23]]) != 1
        || u16::from_le_bytes([header[52], header[53]]) != 64
    {
        return Err(Error::Incompatible);
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

fn identity(file: &File, artifact: &ReleaseArtifact) -> Result<FileIdentity> {
    let metadata = file.metadata()?;
    if metadata.len() != artifact.size_bytes || metadata.mode() & 0o7777 != u32::from(artifact.mode) {
        return Err(Error::Signature);
    }
    Ok(FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
        mtime: (metadata.mtime(), metadata.mtime_nsec()),
        ctime: (metadata.ctime(), metadata.ctime_nsec()),
    })
}

#[derive(PartialEq, Eq)]
struct Measurement {
    generation: Sha256Digest,
    arch: Architecture,
    digests: [Sha256Digest; 3],
    files: [FileIdentity; 3],
}

static MEASURED: Mutex<Option<Measurement>> = Mutex::new(None);

fn verify(
    directory: &Directory,
    generation: Sha256Digest,
    expected: &[ReleaseArtifact; 3],
    arch: Architecture,
) -> Result<()> {
    let names = directory.entries(expected.len())?;
    if names.len() != expected.len() || expected.iter().any(|artifact| !names.contains(&artifact.id)) {
        return Err(Error::Maintenance);
    }
    let files = [
        directory.read(&expected[0].id)?,
        directory.read(&expected[1].id)?,
        directory.read(&expected[2].id)?,
    ];
    let measured = Measurement { generation, arch, digests: expected.each_ref().map(|artifact| artifact.sha256), files: [
        identity(&files[0], &expected[0])?,
        identity(&files[1], &expected[1])?,
        identity(&files[2], &expected[2])?,
    ] };
    let mut previous = MEASURED.lock().map_err(|_| Error::Maintenance)?;
    if previous.as_ref() != Some(&measured) {
        *previous = None;
        for ((mut file, artifact), stamp) in files.into_iter().zip(expected).zip(&measured.files) {
            elf_arch(&file, arch)?;
            file.seek(SeekFrom::Start(0))?;
            let file = verify_fd(file, artifact.size_bytes, artifact.sha256)?;
            if identity(&file, artifact)? != *stamp {
                return Err(Error::Signature);
            }
        }
        // Only root-controlled, stable file identities are cached. The actual
        // runtime, bridge and forwarder are still checked on the launch mount.
        *previous = Some(measured);
    }
    Ok(())
}

fn opened_store(install: &Directory) -> Result<Directory> {
    let store = install.child(STORE)?;
    if mode_of(&store)? != 0o700 {
        return Err(Error::Maintenance);
    }
    Ok(store)
}

pub(super) fn register(tx: &FreshTransaction, downloader: &Downloader) -> Result<()> {
    use super::bootstrap_verify::FreshPhase;
    if tx.phase() != FreshPhase::Configuring {
        return Err(Error::Maintenance);
    }
    let manifest = tx.manifest();
    let policy_artifact = fresh_policy_artifact(manifest)?;
    let mut policy = Vec::new();
    tx.artifact_file(policy_artifact)?.take(policy_artifact.size_bytes + 1).read_to_end(&mut policy)?;
    let descriptor = verified_external_claude(&policy, manifest)?;
    let expected = artifacts(&descriptor, manifest)?;
    let [claude, forwarder, bridge] = &expected;
    let generation = tx.receipt().manifest_digest;
    let name = hex::encode(generation.0);
    let install = Directory::open(Path::new(INSTALL_ROOT))?;
    match install.child(STORE) {
        Ok(_) => (),
        Err(error) if missing(&error) => { install.create_child(STORE)?; }
        Err(error) => return Err(error),
    }
    let store = opened_store(&install)?;
    match store.child(&name) {
        Ok(current) => {
            if mode_of(&current)? != 0o755 { return Err(Error::Maintenance); }
            return verify(&current, generation, &expected, manifest.arch);
        }
        Err(error) if missing(&error) => (),
        Err(error) => return Err(error),
    }
    store.reserve_space(expected.iter().try_fold(0u64, |sum, artifact| {
        sum.checked_add(artifact.size_bytes).ok_or(Error::Incompatible)
    })?)?;
    let pending_name = format!("{name}.next");
    match store.remove_artifact_directory(&pending_name) {
        Ok(()) => (),
        Err(error) if missing(&error) => (),
        Err(error) => return Err(error),
    }
    let pending = store.create_child(&pending_name)?;
    downloader.claude(&descriptor)?.artifact(&mut pending.create(CLAUDE_ENTRY)?, claude)?;
    for artifact in [forwarder, bridge] {
        let mut output = pending.create(&artifact.id)?;
        copy_artifact(&mut tx.artifact_file(artifact)?, &mut output, artifact)?;
        output.set_permissions(std::fs::Permissions::from_mode(u32::from(artifact.mode)))?;
        output.sync_all()?;
    }
    verify(&pending, generation, &expected, manifest.arch)?;
    // SAFETY: this is the live root-owned staging dirfd. Only the detached
    // employee mount needs traversal. The host parent stays 0700.
    if unsafe { libc::fchmod(pending.raw_fd(), 0o755) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    pending.sync()?;
    store.rename(&pending_name, &store, &name, false)?;
    verify(&store.child(&name)?, generation, &expected, manifest.arch)
}

/// Callers obtain the digest and manifest from the verified installer or
/// committed updater. The digest binds the policy and the registry path.
pub struct RegisteredClaude {
    pub directory: PathBuf,
    pub descriptor: ExternalClaude,
}

pub fn registered(generation: Sha256Digest, manifest: &ReleaseManifest) -> Result<RegisteredClaude> {
    registered_at(Path::new(INSTALL_ROOT), generation, manifest)
}

fn registered_at(install_path: &Path, generation: Sha256Digest, manifest: &ReleaseManifest) -> Result<RegisteredClaude> {
    let name = hex::encode(generation.0);
    let install = Directory::open(install_path)?;
    if super::activation::read_current_at(&install)? != generation {
        return Err(Error::Maintenance);
    }
    let installed = install.child("generations")?.child(&name)?;
    let policy = installed.bytes(POLICY_ENTRY, 1024 * 1024)?;
    let descriptor = verified_external_claude(&policy, manifest)?;
    let expected = artifacts(&descriptor, manifest)?;
    let runtime = opened_store(&install)?.child(&name)?;
    if mode_of(&runtime)? != 0o755 {
        return Err(Error::Maintenance);
    }
    verify(&runtime, generation, &expected, manifest.arch)?;
    if super::activation::read_current_at(&install)? != generation {
        return Err(Error::Maintenance);
    }
    Ok(RegisteredClaude { directory: install_path.join(STORE).join(name), descriptor })
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use crate::publication::{artifact_name, manifest_digest, tests::manifest};

    use super::*;

    fn executable(arch: Architecture, marker: u8) -> [u8; 65] {
        let mut bytes = [0; 65];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[16] = 3;
        bytes[18] = match arch {
            Architecture::X86_64 => 62,
            Architecture::Aarch64 => 183,
        };
        bytes[20] = 1;
        bytes[52] = 64;
        bytes[64] = marker;
        bytes
    }

    fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    #[ignore = "Requires root native Linux and a writable /run; uses only synthetic local files"]
    fn root_readback_denies_missing_extra_wrong_bytes_mode_arch_and_generation() {
        assert_eq!(unsafe { libc::geteuid() }, 0);
        for (arch, other, platform) in [
            (Architecture::X86_64, Architecture::Aarch64, "linux-x64"),
            (Architecture::Aarch64, Architecture::X86_64, "linux-arm64"),
        ] {
            let temp = tempfile::Builder::new().prefix("duduclaw-rt-test-").tempdir_in("/run").unwrap();
            let root = temp.path();
            let mut manifest = manifest();
            manifest.arch = arch;
            let inputs = [
                (CLAUDE_ENTRY, executable(arch, 1)),
                (FORWARDER, executable(arch, 2)),
                (BRIDGE, executable(arch, 3)),
            ];
            for (name, contents) in &inputs[1..] {
                let artifact = manifest.artifacts.iter_mut().find(|a| a.id == *name).unwrap();
                artifact.sha256 = manifest_digest(contents);
                artifact.size_bytes = contents.len() as u64;
            }
            for target in [InstallTarget::TrampolineSelftest, InstallTarget::IsolationProbe] {
                manifest.artifacts.push(ReleaseArtifact {
                    id: artifact_name(&target).unwrap(), sha256: manifest_digest(b"fixture"),
                    size_bytes: 7, mode: 0o755, install_target: target,
                });
            }
            let claude = ExternalClaude {
                source_url: format!("https://downloads.claude.ai/claude-code-releases/2.0.0/{platform}/claude"),
                version: "2.0.0".into(), arch, size_bytes: inputs[0].1.len() as u64,
                sha256: manifest_digest(&inputs[0].1),
            };
            let binding = serde_json::to_vec(&serde_json::json!({
                "domain": "duduclaw-isolation-policy-v4", "version": 4, "external_claude": claude,
                "runtimes": [{
                    "runtime": duduclaw_isolation::execution::RuntimeKind::Claude, "pinned_version": claude.version,
                    "executable": {"kind": "elf", "entry": CLAUDE_ENTRY, "digest": claude.sha256},
                    "mcp_acceptance": {"runtime": duduclaw_isolation::execution::RuntimeKind::Claude, "version": claude.version, "runtime_digest": claude.sha256}
                }]
            })).unwrap();
            manifest.artifacts.push(ReleaseArtifact {
                id: POLICY_ENTRY.into(), sha256: manifest_digest(&binding), size_bytes: binding.len() as u64,
                mode: 0o444, install_target: InstallTarget::RuntimeEntry { registry_id: "isolation-policy-v1".into() }
            });
            let generation = manifest_digest(&serde_json::to_vec(&manifest).unwrap());
            let generation_path = format!("generations/{}", hex::encode(generation.0));
            let installed = root.join(&generation_path);
            fs::create_dir_all(&installed).unwrap();
            write_mode(&installed.join(POLICY_ENTRY), &binding, 0o444);
            let current = root.join("current");
            symlink(&generation_path, &current).unwrap();
            let store = root.join(STORE);
            fs::create_dir(&store).unwrap();
            fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
            let runtime = store.join(hex::encode(generation.0));
            fs::create_dir(&runtime).unwrap();
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
            for (name, bytes) in &inputs {
                write_mode(&runtime.join(name), bytes, 0o755);
            }

            let readback = || registered_at(root, generation, &manifest);
            assert_eq!(readback().unwrap().directory, runtime);
            let bridge = runtime.join(BRIDGE);
            fs::remove_file(&bridge).unwrap();
            assert!(readback().is_err());
            write_mode(&bridge, &executable(arch, 7), 0o755);
            assert!(readback().is_err());
            write_mode(&bridge, &inputs[2].1, 0o700);
            assert!(readback().is_err());
            write_mode(&bridge, &inputs[2].1, 0o755);
            let extra = runtime.join("unexpected");
            fs::write(&extra, b"extra").unwrap();
            assert!(readback().is_err());
            fs::remove_file(&extra).unwrap();
            let mut wrong_arch = artifacts(&claude, &manifest).unwrap();
            let wrong = executable(other, 3);
            wrong_arch[2].sha256 = manifest_digest(&wrong);
            write_mode(&bridge, &wrong, 0o755);
            assert!(verify(&Directory::open(&runtime).unwrap(), generation, &wrong_arch, arch).is_err());
            write_mode(&bridge, &inputs[2].1, 0o755);
            fs::remove_file(&current).unwrap();
            symlink(format!("generations/{}", hex::encode([0xff; 32])), &current).unwrap();
            assert!(readback().is_err());
            fs::remove_file(&current).unwrap();
            symlink(&generation_path, &current).unwrap();
            assert_eq!(readback().unwrap().descriptor, claude);
        }
    }
}
