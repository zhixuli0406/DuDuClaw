//! Secret-free native runtime projections and the A/B publication seam.
use std::path::{Component, Path, PathBuf};
use duduclaw_isolation::{execution::{RunHandle, RuntimeKind}, ids::{EmployeeId, Sha256Digest}};
use sha2::{Digest, Sha256};
use crate::VerificationError;

pub const MCP_FD: i32 = 3;

/// HX5 (Q5 = A): every runtime's MCP tool-call timeout in the signed projection.
/// In-run helpers may run 300 s (`ipc::MAX_HELPER_TIMEOUT_MS`); the boundary
/// answers within 300 s + 4 s, so a 305 s client timeout sees every result.
/// Part of the projection digest: changing it re-runs MCP acceptance per runtime.
pub const CLI_TOOL_TIMEOUT_MS: u64 = 305_000;
const _: () = assert!(CLI_TOOL_TIMEOUT_MS >= duduclaw_isolation::ipc::MAX_HELPER_TIMEOUT_MS + 5_000);

/// The tool timeout each runtime's projection expresses, or `None` where the
/// runtime has no projected config key (DuDuClaw's own API worker bounds a
/// tool call only by its whole-request `timeout_secs`; registered generic-CLI
/// adapters read the bridge from `mcp.json` and keep their adapter default,
/// which MCP acceptance must prove ≥ 305 s or the helper tools stay hidden).
pub fn projected_tool_timeout_ms(runtime: &RuntimeKind) -> Option<u64> {
    match runtime {
        RuntimeKind::Claude | RuntimeKind::Codex | RuntimeKind::Grok => Some(CLI_TOOL_TIMEOUT_MS),
        RuntimeKind::OpenAiCompat | RuntimeKind::Registered(_) => None,
    }
}

pub fn api_worker_arguments() -> Vec<String> {
    ["--duduclaw-protocol", "openai-compat-v1", "--mcp-config", "/config/mcp.json"]
        .into_iter().map(str::to_owned).collect()
}

/// Registered generic adapters use a versioned stdin JSON protocol. The root
/// publication must pin an adapter implementing this protocol, not a vendor
/// binary accepting arbitrary print-mode arguments. Unknown registrations deny.
pub fn registered_cli_name(runtime: &RuntimeKind) -> Option<&str> {
    let RuntimeKind::Registered(name) = runtime else { return None; };
    let id = name.as_str().strip_prefix("generic-cli-v1.")?;
    if id.is_empty() || id.len() > 40 || !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return None;
    }
    Some(id)
}

pub fn registered_cli_arguments(runtime: &RuntimeKind) -> Result<Vec<String>, VerificationError> {
    let id = registered_cli_name(runtime).ok_or(VerificationError::Unavailable)?;
    Ok(vec!["--duduclaw-protocol".into(), "generic-cli-v1".into(), "--runtime".into(), id.into(),
        "--mcp-config".into(), "/config/mcp.json".into()])
}

/// Exact ELF adapter protocol; vendor argv is constructed only inside the run.
pub fn native_cli_arguments(runtime: &RuntimeKind) -> Result<Vec<String>, VerificationError> {
    let protocol = match runtime { RuntimeKind::Codex => "codex-v1", RuntimeKind::Grok => "grok-v1",
        _ => return Err(VerificationError::Invalid) };
    Ok(vec!["--duduclaw-protocol".into(), protocol.into()])
}

/// Closed publication names prevent a projection destination becoming a path.
pub fn projection_name(file: &ProjectionFile) -> Result<&'static str, VerificationError> {
    match (&file.destination, file.relative_target) {
        (ConfigDestination::RunConfig, "mcp.json") => Ok("mcp.json"),
        (ConfigDestination::RuntimeHome, ".codex/config.toml") => Ok("codex-home.toml"),
        (ConfigDestination::RuntimeHome, ".grok/config.toml") => Ok("grok-home.toml"),
        (ConfigDestination::WorkingDirectory, ".grok/config.toml") => Ok("grok-project.toml"),
        (ConfigDestination::WorkingDirectory, ".mcp.json") => Ok("project-mcp.json"),
        _ => Err(VerificationError::Invalid),
    }
}

/// The root registry verifies this executable against the release manifest.
/// This helper checks syntax only; `prepare_runtime_bridge` also requires a
/// matching publication and runtime inheritance receipt from the registry.
pub fn bridge_server_config(registered_executable: &Path) -> Result<serde_json::Value, VerificationError> {
    let command = registered_executable.to_str().ok_or(VerificationError::Invalid)?;
    if !registered_executable.is_absolute() || command.len() > 4096
        || command.chars().any(char::is_control)
        || registered_executable.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || registered_executable.file_name().and_then(|name| name.to_str()) != Some("duduclaw-mcp-bridge") {
        return Err(VerificationError::Invalid);
    }
    Ok(serde_json::json!({"command": command, "args": []}))
}

/// Host-derived, exact manifest identity. Never deserialize this from MCP data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeRegistration {
    pub runtime: RuntimeKind,
    pub version: String,
    pub runtime_digest: Sha256Digest,
    pub bridge_digest: Sha256Digest,
    pub bridge_executable: PathBuf,
}

/// The relative target is fixed by D; B publishes each file under a root-owned
/// projection and mounts it read-only at the runtime's corresponding config
/// location. No merge with employee-controlled configuration is permitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionFile {
    pub destination: ConfigDestination,
    pub relative_target: &'static str,
    pub contents: String,
}

/// Resolve these locations from B's root registry, never from tool arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigDestination { RunConfig, RuntimeHome, WorkingDirectory }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeProjection {
    pub registration: RuntimeRegistration,
    pub files: Vec<ProjectionFile>,
    /// Fixed runtime arguments, checked by A and independently required in B's
    /// signed runtime registry; StartRun carries no argv. These never contain
    /// tokens, identity, host directories or caller-provided args.
    pub arguments: Vec<String>,
    pub inherited_mcp_fd: i32,
    /// HX5: the MCP tool timeout rendered into `files` (`projected_tool_timeout_ms`).
    pub tool_timeout_ms: Option<u64>,
}
impl RuntimeProjection {
    /// Digest covers exact bytes, targets, argv, versions and both binaries.
    /// Local seam encoding only; this does not change the isolation wire format.
    pub fn digest(&self) -> Sha256Digest {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "domain": "duduclaw-runtime-mcp-projection-v1",
            "runtime": self.registration.runtime,
            "version": self.registration.version,
            "runtime_digest": self.registration.runtime_digest,
            "bridge_digest": self.registration.bridge_digest,
            "bridge_executable": self.registration.bridge_executable,
            "files": self.files.iter().map(|file| serde_json::json!({
                "destination": format!("{:?}", file.destination),
                "target": file.relative_target, "contents": file.contents,
            })).collect::<Vec<_>>(),
            "arguments": self.arguments, "mcp_fd": self.inherited_mcp_fd,
            "tool_timeout_ms": self.tool_timeout_ms,
        })).expect("projection has only JSON-compatible fields");
        Sha256Digest(Sha256::digest(bytes).into())
    }
}

/// Explicit opt-in configuration for delivery after child exec. No conversion
/// to RuntimeProjection or FdInheritanceReceipt is exposed. V1 remains unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeBridgeV2(RuntimeProjection);

impl ClaudeBridgeV2 {
    pub fn new(registration: RuntimeRegistration) -> Result<Self, VerificationError> {
        use duduclaw_isolation::claude_bridge::{COMMAND, FLAG, VERSION};
        if registration.runtime != RuntimeKind::Claude || registration.version != VERSION
            || registration.bridge_executable.as_os_str() != COMMAND
            || registration.runtime_digest == registration.bridge_digest {
            return Err(VerificationError::BindingMismatch);
        }
        let mut projection = runtime_projection(registration)?;
        let [file] = projection.files.as_mut_slice() else { return Err(VerificationError::Invalid); };
        let mut config = serde_json::json!({"mcpServers": {"duduclaw": {
            "command": COMMAND, "args": [FLAG], "timeout": CLI_TOOL_TIMEOUT_MS,
        }}});
        config.sort_all_objects();
        file.contents = config.to_string();
        Ok(Self(projection))
    }

    pub fn registration(&self) -> &RuntimeRegistration { &self.0.registration }
    pub fn file(&self) -> &ProjectionFile { &self.0.files[0] }
    pub fn arguments(&self) -> &[String] { &self.0.arguments }

    /// Distinct receipt domain even if the outer commands ever converge.
    pub fn digest(&self) -> Sha256Digest {
        let mut h = Sha256::new();
        h.update(b"duduclaw-claude-mcp-socket-v2\0");
        h.update(self.0.digest().0);
        Sha256Digest(h.finalize().into())
    }
}

/// Acceptance must exercise the exact runtime's real MCP-child spawn, including
/// its sandbox/profile. A runtime version is not accepted merely because the
/// bridge works when directly launched. Root owns these records; no defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FdInheritanceReceipt {
    pub registration: RuntimeRegistration,
    pub projection_digest: Sha256Digest,
    pub inherited_fd: i32,
    pub initializes_mcp: bool,
    pub survives_parent_exec: bool,
    pub survives_mcp_child_exec: bool,
    pub config_is_exclusive: bool,
}

/// Selection comes from a single signed record, never a CLI hint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgePlan {
    Inherited(RuntimeProjection),
    SocketV2(ClaudeBridgeV2),
}
impl BridgePlan {
    pub fn registration(&self) -> &RuntimeRegistration {
        match self { Self::Inherited(p) => &p.registration, Self::SocketV2(p) => p.registration() }
    }
    pub fn digest(&self) -> Sha256Digest {
        match self { Self::Inherited(p) => p.digest(), Self::SocketV2(p) => p.digest() }
    }
    pub fn arguments(&self) -> &[String] {
        match self { Self::Inherited(p) => &p.arguments, Self::SocketV2(p) => p.arguments() }
    }
    pub fn files(&self) -> &[ProjectionFile] {
        match self { Self::Inherited(p) => &p.files, Self::SocketV2(p) => std::slice::from_ref(p.file()) }
    }
    pub fn sealed_stdin(&self) -> bool { matches!(self, Self::SocketV2(_)) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryProof {
    Inherited(FdInheritanceReceipt),
    SocketV2 { bridge_ns_pid: u32, transcript_digest: Sha256Digest },
}

/// Publication readback must come from B's authenticated root-owned registry.
/// It binds the readonly projection and descriptor plan to this particular run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionReceipt {
    pub run: RunHandle,
    pub employee: EmployeeId,
    pub projection_digest: Sha256Digest,
    pub recursive_readonly: bool,
    pub root_owned_ancestors: bool,
    pub delivery: DeliveryProof,
}

/// A/B integration seam. Implementations verify manifests, publish atomically,
/// read back mounts and fd plan, and load exact-version native CLI acceptance.
/// An unavailable, unknown or untested runtime must return Unavailable. No
/// registry supplied by default and no gateway-uid or legacy MCP fallback.
pub trait RuntimeBridgeRegistry: Send + Sync {
    fn registration(&self, runtime: &RuntimeKind) -> Result<RuntimeRegistration, VerificationError>;
    fn plan(&self, runtime: &RuntimeKind) -> Result<BridgePlan, VerificationError> {
        runtime_projection(self.registration(runtime)?).map(BridgePlan::Inherited)
    }
    fn publish_for_run(&self, run: RunHandle, employee: EmployeeId,
        projection: &BridgePlan) -> Result<ProjectionReceipt, VerificationError>;
}

/// Prepared value has no public constructor: only a fully matched post-start
/// root readback permits D to activate the run's actual MCP endpoint.
pub struct PreparedRuntimeBridge { projection: BridgePlan, receipt: ProjectionReceipt }
impl PreparedRuntimeBridge {
    pub fn projection(&self) -> &BridgePlan { &self.projection }
    pub fn receipt(&self) -> &ProjectionReceipt { &self.receipt }
}

pub fn prepare_runtime_bridge(registry: &dyn RuntimeBridgeRegistry, runtime: &RuntimeKind,
    run: RunHandle, employee: EmployeeId) -> Result<PreparedRuntimeBridge, VerificationError> {
    if !cfg!(target_os = "linux") { return Err(VerificationError::Unavailable); }
    prepare(registry, runtime, run, employee)
}

fn prepare(registry: &dyn RuntimeBridgeRegistry, runtime: &RuntimeKind,
    run: RunHandle, employee: EmployeeId) -> Result<PreparedRuntimeBridge, VerificationError> {
    let projection = registry.plan(runtime)?;
    if &projection.registration().runtime != runtime { return Err(VerificationError::BindingMismatch); }
    let receipt = registry.publish_for_run(run, employee, &projection)?;
    if receipt.run != run || receipt.employee != employee || receipt.projection_digest != projection.digest()
        || !receipt.recursive_readonly || !receipt.root_owned_ancestors {
        return Err(VerificationError::BindingMismatch);
    }
    match (&projection, &receipt.delivery) {
        (BridgePlan::Inherited(p), DeliveryProof::Inherited(h))
            if h.registration == p.registration && h.projection_digest == p.digest()
                && h.inherited_fd == MCP_FD && h.initializes_mcp && h.survives_parent_exec
                && h.survives_mcp_child_exec && h.config_is_exclusive => {}
        (BridgePlan::SocketV2(_), DeliveryProof::SocketV2 { bridge_ns_pid, transcript_digest })
            if (2..=4_194_304).contains(bridge_ns_pid) && transcript_digest.0 != [0; 32] => {}
        _ => return Err(VerificationError::BindingMismatch),
    }
    Ok(PreparedRuntimeBridge { projection, receipt })
}

/// Builds complete fresh files. B maps relative targets under the immutable
/// config projection and A selects that projection as the runtime config root.
/// In particular Grok must have no writable/global config overlay, and Codex
/// must not load a project config on top. The receipt proves those conditions.
pub fn runtime_projection(registration: RuntimeRegistration) -> Result<RuntimeProjection, VerificationError> {
    if registration.version.is_empty() || registration.version.len() > 128
        || registration.version.chars().any(char::is_control)
        || registration.runtime_digest.0 == [0; 32] || registration.bridge_digest.0 == [0; 32] {
        return Err(VerificationError::Invalid);
    }
    let server = bridge_server_config(&registration.bridge_executable)?;
    let command = serde_json::to_string(server["command"].as_str().ok_or(VerificationError::Invalid)?)
        .map_err(|_| VerificationError::Invalid)?;
    let tool_timeout_ms = projected_tool_timeout_ms(&registration.runtime);
    let timeout_sec = tool_timeout_ms.map_or(0, |ms| ms.div_ceil(1000));
    let (files, arguments) = match registration.runtime {
        // Per-server `timeout` (ms) next to the bridge entry (inferred, verify
        // in MCP acceptance; Claude Code also honours `MCP_TOOL_TIMEOUT`).
        RuntimeKind::Claude => (vec![ProjectionFile {
            destination: ConfigDestination::RunConfig, relative_target: "mcp.json",
            contents: serde_json::json!({"mcpServers": {"duduclaw": {"command": server["command"],
                "args": server["args"], "timeout": tool_timeout_ms}}}).to_string(),
        }], vec!["--strict-mcp-config".into(), "--mcp-config".into(),
            "/config/mcp.json".into()]),
        // Codex default is 60 s (`tool_timeout_sec`).
        RuntimeKind::Codex => (vec![ProjectionFile {
            destination: ConfigDestination::RuntimeHome, relative_target: ".codex/config.toml",
            contents: format!("[mcp_servers.duduclaw]\ncommand = {command}\nargs = []\nenv_vars = []\ndefault_tools_approval_mode = \"auto\"\ntool_timeout_sec = {timeout_sec}\n"),
        }], native_cli_arguments(&RuntimeKind::Codex)?),
        RuntimeKind::Grok => {
            // Same key as Codex (inferred, verify in MCP acceptance).
            let contents = format!("[mcp_servers.duduclaw]\ncommand = {command}\nargs = []\nenabled = true\nenv = {{}}\ntool_timeout_sec = {timeout_sec}\n");
            (vec![ProjectionFile {
                destination: ConfigDestination::RuntimeHome, relative_target: ".grok/config.toml", contents: contents.clone(),
            }, ProjectionFile {
                destination: ConfigDestination::WorkingDirectory, relative_target: ".grok/config.toml", contents,
            }, ProjectionFile { destination: ConfigDestination::WorkingDirectory, relative_target: ".mcp.json",
                contents: serde_json::json!({"mcpServers": {"duduclaw": server}}).to_string(),
            }], native_cli_arguments(&RuntimeKind::Grok)?)
        },
        // A's API tool loop starts the bridge itself with the explicit fd handoff.
        RuntimeKind::OpenAiCompat => (vec![ProjectionFile {
            destination: ConfigDestination::RunConfig, relative_target: "mcp.json",
            contents: serde_json::json!({"mcpServers": {"duduclaw": server}}).to_string(),
        }], api_worker_arguments()),
        RuntimeKind::Registered(_) => {
            let arguments = registered_cli_arguments(&registration.runtime)?;
            (vec![ProjectionFile {
                destination: ConfigDestination::RunConfig, relative_target: "mcp.json",
                contents: serde_json::json!({"mcpServers": {"duduclaw": server}}).to_string(),
            }], arguments)
        },
    };
    Ok(RuntimeProjection { registration, files, arguments, inherited_mcp_fd: MCP_FD, tool_timeout_ms })
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;

#[cfg(target_os = "linux")]
#[path = "config_fd.rs"]
pub mod fd;
