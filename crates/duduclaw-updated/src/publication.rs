//! Publication policy shared by offline bootstrap staging and normal updates.
//! Staging verified bytes does not activate services or establish readiness.
use duduclaw_isolation::{execution::RuntimeKind, ids::Sha256Digest, update::*};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::{Error, Result};

/// Kept below the generic updater's 768 MiB cap; bounds a staged artifact.
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

pub const CLAUDE_ENTRY: &str = "runtime-vendor-claude";
pub const POLICY_ENTRY: &str = "runtime-isolation-policy-v1";

/// Signed by reference: the target manifest authenticates the policy bytes.
/// The supplier's executable is never a release artifact.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalClaude {
    pub source_url: String,
    pub version: String,
    pub arch: Architecture,
    pub size_bytes: u64,
    pub sha256: Sha256Digest,
}

impl ExternalClaude {
    pub fn validate(&self, arch: Architecture, version: &str, sha256: Sha256Digest) -> Result<()> {
        let platform = match arch {
            Architecture::X86_64 => "linux-x64",
            Architecture::Aarch64 => "linux-arm64",
        };
        if self.arch != arch || self.version != version || self.sha256 != sha256
            || sha256.0 == [0; 32] || !(64..MAX_ARTIFACT_BYTES).contains(&self.size_bytes)
            || crate::version_text(crate::parse_version(version)?) != version
            || self.source_url != format!(
                "https://downloads.claude.ai/claude-code-releases/{version}/{platform}/claude"
            )
        {
            return Err(Error::Incompatible);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct FreshPolicyBinding {
    domain: String,
    version: u16,
    external_claude: ExternalClaude,
    runtimes: [FreshRuntimeBinding; 1],
}

#[derive(Deserialize)]
struct FreshRuntimeBinding {
    runtime: RuntimeKind,
    pinned_version: String,
    executable: FreshExecutableBinding,
    mcp_acceptance: FreshAcceptanceBinding,
}

#[derive(Deserialize)]
struct FreshExecutableBinding {
    kind: String,
    entry: String,
    digest: Sha256Digest,
}

#[derive(Deserialize)]
struct FreshAcceptanceBinding {
    runtime: RuntimeKind,
    version: String,
    runtime_digest: Sha256Digest,
}

pub fn fresh_policy_artifact(manifest: &ReleaseManifest) -> Result<&ReleaseArtifact> {
    manifest.artifacts.iter().find(|artifact| artifact.id == POLICY_ENTRY
        && matches!(&artifact.install_target, InstallTarget::RuntimeEntry { registry_id }
            if registry_id == "isolation-policy-v1"))
        .ok_or(Error::Incompatible)
}

pub fn verified_external_claude(policy: &[u8], manifest: &ReleaseManifest) -> Result<ExternalClaude> {
    validate_fresh_manifest(manifest)?;
    let artifact = fresh_policy_artifact(manifest)?;
    if policy.len() as u64 != artifact.size_bytes || manifest_digest(policy) != artifact.sha256 {
        return Err(Error::Signature);
    }
    let binding: FreshPolicyBinding = serde_json::from_slice(policy)?;
    let [runtime] = binding.runtimes;
    let descriptor = binding.external_claude;
    descriptor.validate(manifest.arch, &runtime.pinned_version, runtime.executable.digest)?;
    if binding.version != 4 || binding.domain != "duduclaw-isolation-policy-v4"
        || runtime.runtime != RuntimeKind::Claude || runtime.executable.kind != "elf"
        || runtime.executable.entry != CLAUDE_ENTRY || runtime.mcp_acceptance.runtime != RuntimeKind::Claude
        || runtime.mcp_acceptance.version != descriptor.version
        || runtime.mcp_acceptance.runtime_digest != descriptor.sha256
        || manifest.artifacts.iter().any(|artifact| artifact.sha256 == descriptor.sha256)
    {
        return Err(Error::Incompatible);
    }
    Ok(descriptor)
}

pub fn artifact_name(target: &InstallTarget) -> Result<String> {
    Ok(match target {
        InstallTarget::Gateway => "duduclaw".into(),
        InstallTarget::Spawnd => "duduclaw-spawnd".into(),
        InstallTarget::Trampoline => "duduclaw-run".into(),
        InstallTarget::TrampolineSelftest => "duduclaw-run-selftest".into(),
        InstallTarget::IsolationProbe => "duduclaw-isolation-probe".into(),
        InstallTarget::Egress => "duduclaw-egress".into(),
        InstallTarget::EgressForwarder => "duduclaw-egress-forwarder".into(),
        InstallTarget::McpBridge => "duduclaw-mcp-bridge".into(),
        InstallTarget::ParseWorker => "duduclaw-parse-worker".into(),
        InstallTarget::Importer => "duduclaw-import".into(),
        InstallTarget::Migration => "duduclaw-migrate".into(),
        InstallTarget::UpdateSlot => "duduclaw-updated".into(),
        InstallTarget::RuntimeEntry { registry_id } => {
            if registry_id.is_empty() || matches!(registry_id.as_str(), "." | "..") || registry_id.len() > 128 || !registry_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) { return Err(Error::Invalid); }
            format!("runtime-{registry_id}")
        },
    })
}

/// The fresh-install contract adds the host acceptance programs and one exact
/// native Claude policy. Legacy updater generations use their existing schema.
pub(crate) fn validate_fresh_manifest(manifest: &ReleaseManifest) -> Result<()> {
    let additions = [InstallTarget::TrampolineSelftest, InstallTarget::IsolationProbe,
        InstallTarget::RuntimeEntry { registry_id: "isolation-policy-v1".into() }];
    if !manifest.migrations.is_empty()
        || manifest.artifacts.len() != 13
        || additions.iter().any(|target| !manifest.artifacts.iter().any(|artifact| &artifact.install_target == target)) {
        return Err(Error::Incompatible);
    }
    for artifact in &manifest.artifacts {
        let name = artifact_name(&artifact.install_target)?;
        let mode = if name == POLICY_ENTRY { 0o444 } else { 0o755 };
        if matches!(&artifact.install_target, InstallTarget::RuntimeEntry { .. }) && name != POLICY_ENTRY {
            return Err(Error::Incompatible);
        }
        if artifact.id != name || artifact.mode != mode || artifact.size_bytes >= MAX_ARTIFACT_BYTES {
            return Err(Error::Incompatible);
        }
    }
    Ok(())
}

/// Validate a complete installer generation after authenticating its manifest.
/// Runtime registrations are a separate signed operation, never guessed here.
pub fn validate_bootstrap_manifest(manifest: &ReleaseManifest, arch: Architecture) -> Result<()> {
    manifest.validate()?;
    if manifest.product != Product::Duduclaw || manifest.arch != arch { return Err(Error::Incompatible); }
    let p = &manifest.protocols;
    if [p.gateway, p.spawnd, p.trampoline, p.egress, p.updated, p.mcp_bridge, p.parse_worker, p.importer]
        .iter().any(|value| *value != 1) { return Err(Error::Incompatible); }
    let required = [InstallTarget::Gateway, InstallTarget::Spawnd, InstallTarget::Trampoline,
        InstallTarget::Egress, InstallTarget::EgressForwarder, InstallTarget::McpBridge,
        InstallTarget::ParseWorker, InstallTarget::Importer, InstallTarget::Migration, InstallTarget::UpdateSlot];
    if manifest.artifacts.len() < required.len() || manifest.artifacts.len() > 128 { return Err(Error::Incompatible); }
    for artifact in &manifest.artifacts {
        if let InstallTarget::RuntimeEntry { registry_id } = &artifact.install_target {
            artifact_name(&artifact.install_target)?;
            let mode = if registry_id == "isolation-policy-v1" { 0o444 } else { 0o755 };
            if artifact.mode != mode || artifact.size_bytes == 0 || artifact.size_bytes >= MAX_ARTIFACT_BYTES
                || registry_id == "isolation-policy-v1" && artifact.size_bytes > 1024 * 1024 { return Err(Error::Incompatible); }
        }
    }
    for target in required {
        if !manifest.artifacts.iter().any(|artifact| artifact.install_target == target
            && artifact.mode == 0o755 && artifact.size_bytes > 0 && artifact.size_bytes < MAX_ARTIFACT_BYTES) {
            return Err(Error::Incompatible);
        }
    }
    Ok(())
}

/// The pin argument comes only from the independently authenticated verifier's
/// compiled constant. The public CLI never accepts a pin or trust file path.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn authenticate(root_bytes: &[u8], root_signatures: &[String], pin: Sha256Digest,
    manifest_bytes: &[u8], signatures: &[String], arch: Architecture, now: u64) -> Result<ReleaseManifest> {
    let root = crate::trust::verify_root(root_bytes, root_signatures, pin, now)?;
    if signatures.len() != 1 { return Err(Error::Signature); }
    let manifest = crate::trust::verify_release(&root, manifest_bytes, &signatures[0], now)?;
    validate_bootstrap_manifest(&manifest, arch)?;
    Ok(manifest)
}

pub fn manifest_digest(bytes: &[u8]) -> Sha256Digest { Sha256Digest(Sha256::digest(bytes).into()) }

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{metadata::canonical_bytes, sshsig::test_support::sign, trust_store::tests::{root, root_sign}};

    pub(crate) fn manifest() -> ReleaseManifest {
        let targets = [InstallTarget::Gateway, InstallTarget::Spawnd, InstallTarget::Trampoline,
            InstallTarget::Egress, InstallTarget::EgressForwarder, InstallTarget::McpBridge,
            InstallTarget::ParseWorker, InstallTarget::Importer, InstallTarget::Migration, InstallTarget::UpdateSlot];
        ReleaseManifest { schema_version: 1, product: Product::Duduclaw,
            version: ReleaseVersion { major: 1, minor: 80, patch: 0 },
            minimum_version: ReleaseVersion { major: 1, minor: 79, patch: 3 }, serial: 1,
            channel: ReleaseChannel::Stable, os: OperatingSystem::Linux, arch: Architecture::X86_64,
            created_at_unix: 100, expires_at_unix: 500,
            artifacts: targets.into_iter().map(|target| ReleaseArtifact {
                id: artifact_name(&target).unwrap(), sha256: manifest_digest(b"fixture"), size_bytes: 7,
                mode: 0o755, install_target: target }).collect(),
            protocols: ProtocolCompatibility { gateway: 1, spawnd: 1, trampoline: 1, egress: 1,
                updated: 1, mcp_bridge: 1, parse_worker: 1, importer: 1 }, migrations: vec![] }
    }
    #[test]
    fn fresh_policy_uses_spawnd_runtime_kind_in_both_bindings() {
        let mut manifest = manifest();
        for target in [InstallTarget::TrampolineSelftest, InstallTarget::IsolationProbe,
            InstallTarget::RuntimeEntry { registry_id: "isolation-policy-v1".into() }] {
            manifest.artifacts.push(ReleaseArtifact {
                id: artifact_name(&target).unwrap(), sha256: Sha256Digest([1; 32]), size_bytes: 64,
                mode: if matches!(target, InstallTarget::RuntimeEntry { .. }) { 0o444 } else { 0o755 },
                install_target: target,
            });
        }
        let descriptor = ExternalClaude {
            source_url: "https://downloads.claude.ai/claude-code-releases/2.1.346/linux-x64/claude".into(),
            version: "2.1.346".into(), arch: manifest.arch, size_bytes: 128, sha256: Sha256Digest([2; 32]),
        };
        let policy = serde_json::json!({
            "domain": "duduclaw-isolation-policy-v4", "version": 4, "external_claude": descriptor,
            "runtimes": [{
                "runtime": RuntimeKind::Claude, "pinned_version": descriptor.version,
                "executable": {"kind": "elf", "entry": CLAUDE_ENTRY, "digest": descriptor.sha256},
                "mcp_acceptance": {"runtime": RuntimeKind::Claude, "version": descriptor.version,
                    "runtime_digest": descriptor.sha256}
            }]
        });
        let mut verify = |value: &serde_json::Value| {
            let bytes = serde_json::to_vec(value).unwrap();
            let artifact = manifest.artifacts.last_mut().unwrap();
            artifact.sha256 = manifest_digest(&bytes);
            artifact.size_bytes = bytes.len() as u64;
            verified_external_claude(&bytes, &manifest)
        };
        assert_eq!(verify(&policy).unwrap(), descriptor);
        for path in ["/runtimes/0/runtime", "/runtimes/0/mcp_acceptance/runtime"] {
            assert_eq!(policy.pointer(path).unwrap(), &serde_json::json!({"kind": "claude"}));
            for wrong in [serde_json::json!("claude"), serde_json::json!(RuntimeKind::Codex),
                serde_json::json!({"kind": "claude", "extra": true})] {
                let mut other = policy.clone();
                *other.pointer_mut(path).unwrap() = wrong;
                assert!(verify(&other).is_err());
            }
        }
    }

    #[test]
    fn bootstrap_complete_generation_exact_modes_sizes_and_architecture() {
        let good = manifest();
        validate_bootstrap_manifest(&good, Architecture::X86_64).unwrap();
        assert!(validate_bootstrap_manifest(&good, Architecture::Aarch64).is_err());
        for index in 0..good.artifacts.len() {
            let mut bad = good.clone(); bad.artifacts.remove(index);
            assert!(validate_bootstrap_manifest(&bad, Architecture::X86_64).is_err());
            for mode in [0o644, 0o700, 0o775, 0o4755] {
                let mut bad = good.clone(); bad.artifacts[index].mode = mode;
                assert!(validate_bootstrap_manifest(&bad, Architecture::X86_64).is_err());
            }
            let mut bad = good.clone(); bad.artifacts[index].size_bytes = MAX_ARTIFACT_BYTES;
            assert!(validate_bootstrap_manifest(&bad, Architecture::X86_64).is_err());
        }
        let mut bad = good; bad.protocols.importer = 2;
        assert!(validate_bootstrap_manifest(&bad, Architecture::X86_64).is_err());
    }
    #[test]
    fn bootstrap_accepts_signed_runtime_policy_and_elf_entries_with_exact_modes() {
        let mut manifest = manifest();
        for (id, mode) in [("isolation-policy-v1", 0o444), ("api-worker-v1", 0o755), ("native-adapter-v1", 0o755), ("vendor-codex", 0o755)] {
            manifest.artifacts.push(ReleaseArtifact { id: id.into(), sha256: manifest_digest(b"fixture"),
                size_bytes: 7, mode, install_target: InstallTarget::RuntimeEntry { registry_id: id.into() } });
        }
        validate_bootstrap_manifest(&manifest, Architecture::X86_64).unwrap();
        let mut bad = manifest.clone(); bad.artifacts[10].mode = 0o755;
        assert!(validate_bootstrap_manifest(&bad, Architecture::X86_64).is_err());
        let mut bad = manifest; bad.artifacts[11].mode = 0o444;
        assert!(validate_bootstrap_manifest(&bad, Architecture::X86_64).is_err());
    }
    #[test]
    fn bootstrap_requires_independent_root_pin_threshold_and_target_signature() {
        let (root, keys, target) = root(7);
        let root_bytes = canonical_bytes(&root).unwrap();
        let roots = root_sign(&root, &keys, &root_bytes, ROOT_SSHSIG_NAMESPACE);
        let bytes = canonical_bytes(&manifest()).unwrap();
        let sig = vec![sign(&target, &root.target_key, RELEASE_SSHSIG_NAMESPACE, &bytes, 5)];
        let pin = manifest_digest(&root_bytes);
        authenticate(&root_bytes, &roots, pin, &bytes, &sig, Architecture::X86_64, 100).unwrap();
        assert!(authenticate(&root_bytes, &roots, Sha256Digest([0;32]), &bytes, &sig, Architecture::X86_64, 100).is_err());
        assert!(authenticate(&root_bytes, &roots[..1], pin, &bytes, &sig, Architecture::X86_64, 100).is_err());
        assert!(authenticate(&root_bytes, &roots, pin, &bytes, &[], Architecture::X86_64, 100).is_err());
        assert!(authenticate(&root_bytes, &roots, pin, &bytes, &[sig[0].clone(), sig[0].clone()], Architecture::X86_64, 100).is_err());
        assert!(authenticate(&root_bytes, &roots, pin, &bytes, &sig, Architecture::X86_64, 500).is_err());
        let forged = vec![sign(&keys[1], &root.root_keys[1], RELEASE_SSHSIG_NAMESPACE, &bytes, 5)];
        assert!(authenticate(&root_bytes, &roots, pin, &bytes, &forged, Architecture::X86_64, 100).is_err());
    }
    #[test]
    fn publication_names_match_shipped_executables() {
        assert_eq!(artifact_name(&InstallTarget::ParseWorker).unwrap(), "duduclaw-parse-worker");
        assert_eq!(artifact_name(&InstallTarget::Migration).unwrap(), "duduclaw-migrate");
        let names: std::collections::BTreeSet<_> = manifest().artifacts.into_iter()
            .map(|artifact| artifact_name(&artifact.install_target).unwrap()).collect();
        assert_eq!(names.len(), 10);
    }
}
