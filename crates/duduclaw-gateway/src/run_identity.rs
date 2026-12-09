//! Gateway-owned run registry with kernel-authenticated local IPC peers.
//! Run proofs authorize a process tree; member grants require an exact bridge capability.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use duduclaw_core::run_credential::{RootProcess, ipc};
use rand::RngCore;
use serde::Serialize;
use sha2::{Digest, Sha256};
use duduclaw_core::run_credential::{ENV_IDENTITY_URL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER, ENV_RUN_CREDENTIAL, RunCredential, SpawnBinding};
use duduclaw_core::run_credential::discovery::DiscoveryDirectory;
#[cfg(test)]
use duduclaw_core::run_credential::IDENTITY_ENDPOINT_FILE;
use duduclaw_knowledge::requester::RequesterIdentity;

pub const MEMBER_CREDENTIAL_ROUTE: &str = "/api/internal/remote-mcp/member-credential";
pub const TOOL_REFS_ROUTE: &str = "/api/internal/identity/tool-reference";
pub const ROUTE: &str = "/api/internal/identity/introspect";
const MAX_RUNS: usize = 8192;
const MAX_TTL: u64 = 6 * 60 * 60;
const RATE_PER_MINUTE: usize = 600;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Principal {
    Human { user_id: String },
    Background { kind: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct RunRecord {
    pub agent_id: String,
    #[serde(skip_serializing)]
    pub employee_id: Option<String>,
    #[serde(skip_serializing)]
    pub incarnation: Option<u64>,
    pub principal: Principal,
    pub session_id: Option<String>,
    pub turn_id: String,
    pub task_id: Option<String>,
    pub runtime: String,
    #[serde(skip_serializing)]
    pub(crate) bridge_explore: bool,
    #[serde(skip_serializing)]
    pub(crate) bridge_egress_turn: Option<String>,
    pub issued_at: u64,
    #[serde(skip_serializing)]
    pub(crate) issued_at_exact: chrono::DateTime<chrono::Utc>,
    pub expires_at: u64,
}

struct Entry { binding: SpawnBinding, record: RunRecord, deadline: Instant, rate: (Instant, usize) }

pub struct Registry {
    // The only credential material retained here is its SHA-256 digest.
    runs: Mutex<HashMap<[u8; 32], Entry>>,
    invalid_rate: Mutex<(Instant, usize)>,
    member_rate: Mutex<(Instant, usize)>,
    member_junk: Mutex<HashMap<Option<(u32, u64)>, (Instant, usize)>>,
    bridges: Mutex<HashMap<[u8; 32], bridge::BridgeEntry>>,
    bridge_slots: tokio::sync::Semaphore,
    endpoint: Mutex<Option<String>>,
    #[cfg(test)]
    lookups: std::sync::atomic::AtomicUsize,
}

impl Default for Registry {
    fn default() -> Self {
        Self { runs: Mutex::new(HashMap::new()), invalid_rate: Mutex::new((Instant::now(), 0)),
            endpoint: Mutex::new(None), member_rate: Mutex::new((Instant::now(), 0)),
            member_junk: Mutex::new(HashMap::new()), bridges: Mutex::new(HashMap::new()),
            bridge_slots: tokio::sync::Semaphore::new(MAX_CONNECTIONS / 2),
            #[cfg(test)]
            lookups: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

fn registry() -> &'static Arc<Registry> {
    static REGISTRY: OnceLock<Arc<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(Registry::default()))
}

fn unix_now() -> Result<u64, String> {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs())
        .map_err(|_| "Run identity clock unavailable".to_string())
}

fn digest(credential: &RunCredential) -> [u8; 32] {
    Sha256::digest(credential.expose().as_bytes()).into()
}

/// Held by the same future that owns the child: every return, error, panic
/// unwind or cancellation removes the digest. Detached tools lose validity.
pub struct RunGuard {
    registry: Arc<Registry>,
    hash: [u8; 32],
    credential: RunCredential,
    identity_endpoint: Option<String>,
    identity_server: String,
    binding: SpawnBinding,
}

impl std::fmt::Debug for RunGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunGuard([REDACTED])")
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.binding.revoke();
        // A poisoned registry already denies every lookup and issuance.
        if let Ok(mut runs) = self.registry.runs.lock() { runs.remove(&self.hash); }
    }
}

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
mod issuer;
pub(crate) mod bridge;
pub use issuer::RunIssuer;

impl RunGuard {
    pub fn spawn_binding(&self) -> SpawnBinding { self.binding.clone() }

    pub fn apply(&self, cmd: &mut tokio::process::Command) {
        cmd.env(ENV_RUN_CREDENTIAL, self.credential.expose());
        cmd.env_remove(ENV_IDENTITY_URL);
        cmd.env_remove(ENV_IDENTITY_ENDPOINT);
        cmd.env(ENV_IDENTITY_SERVER, &self.identity_server);
        if let Some(url) = &self.identity_endpoint { cmd.env(ENV_IDENTITY_ENDPOINT, url); }
    }

    pub fn apply_pty(&self, env: &mut HashMap<String, String>) {
        env.retain(|key, _| !key.eq_ignore_ascii_case(ENV_RUN_CREDENTIAL)
            && !key.eq_ignore_ascii_case(ENV_IDENTITY_URL) && !key.eq_ignore_ascii_case(ENV_IDENTITY_ENDPOINT) && !key.eq_ignore_ascii_case(ENV_IDENTITY_SERVER));
        env.insert(ENV_IDENTITY_SERVER.into(), self.identity_server.clone());
        env.insert(ENV_RUN_CREDENTIAL.to_string(), self.credential.expose().to_string());
        if let Some(url) = &self.identity_endpoint { env.insert(ENV_IDENTITY_ENDPOINT.into(), url.clone()); }
    }
}

impl duduclaw_core::run_credential::RunLease for RunGuard {
    fn credential(&self) -> &RunCredential { &self.credential }
    fn spawn_binding(&self) -> SpawnBinding { self.binding.clone() }
    fn identity_endpoint(&self) -> Option<&str> { self.identity_endpoint.as_deref() }
    fn identity_server(&self) -> Option<&str> { Some(&self.identity_server) }
}

pub fn install_background_issuer() -> Result<(), String> {
    duduclaw_core::run_credential::install_background_issuer(Box::new(|home, agent, runtime, kind, timeout| {
        if !matches!(kind, "heartbeat") { return Err("Unknown background identity kind".into()); }
        // A lower-layer scheduler has no channel task-locals. Establish an
        // explicit gateway registration and scope it for synchronous issuance.
        let run = uuid::Uuid::new_v4().to_string();
        let _requester = crate::knowledge::turn_requesters::register_run(agent, &run, kind)
            .ok_or("Cannot register background identity")?;
        let guard = crate::memory_provenance::DISPATCH_RUN.sync_scope(
            Some((format!("{kind}:{agent}"), run)), || issue(home, agent, runtime, timeout))?;
        Ok(Box::new(guard))
    }))
}

impl Registry {
    fn issue(self: &Arc<Self>, record: RunRecord, timeout: u64) -> Result<RunGuard, String> {
        self.issue_until(record, timeout, None)
    }

    fn issue_until(self: &Arc<Self>, mut record: RunRecord, timeout: u64, limit: Option<Instant>) -> Result<RunGuard, String> {
        let now = unix_now()?;
        let ttl = timeout.saturating_add(60).min(MAX_TTL);
        record.issued_at = now;
        record.issued_at_exact = chrono::Utc::now();
        record.expires_at = if limit.is_some() { record.expires_at.min(now.saturating_add(ttl)) } else { now.saturating_add(ttl) };
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.try_fill_bytes(&mut *bytes)
            .map_err(|_| "Run identity randomness unavailable".to_string())?;
        let credential = RunCredential::from_bytes(&bytes);
        let hash = digest(&credential);
        let mut runs = self.runs.lock().map_err(|_| "Run identity registry unavailable".to_string())?;
        runs.retain(|_, entry| entry.record.expires_at > now && entry.deadline > Instant::now());
        if runs.len() >= MAX_RUNS || runs.contains_key(&hash) {
            return Err("Run identity registry full".into());
        }
        let identity_server = ipc::encode_server_identity(
            duduclaw_core::run_credential::ProcessIdentity::read(std::process::id())
                .map_err(|_| "Run identity server process unavailable")?);
        let identity_endpoint = self.endpoint.lock().map_err(|_| "Run identity listener unavailable")?.clone();
        let deadline = Instant::now() + Duration::from_secs(ttl);
        let deadline = limit.map_or(deadline, |limit| limit.min(deadline));
        let binding = SpawnBinding::pending(deadline);
        runs.insert(hash, Entry { binding: binding.clone(), record, deadline, rate: (Instant::now(), 0) });
        Ok(RunGuard { registry: self.clone(), hash, credential, identity_endpoint, identity_server, binding })
    }

    #[cfg(test)]
    fn lookup(&self, credential: &RunCredential) -> Option<RunRecord> {
        self.lookup_hash(digest(credential), true, false, RootProcess::capture(std::process::id()).ok().as_ref()).ok().flatten()
    }

    fn lookup_hash(&self, hash: [u8; 32], well_formed: bool, rate_limit: bool, peer: Option<&RootProcess>) -> Result<Option<RunRecord>, ()> {
        #[cfg(test)]
        self.lookups.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = unix_now().map_err(|_| ())?;
        let mut runs = self.runs.lock().map_err(|_| ())?;
        // Malformed and unknown requests both reach this fixed-size digest
        // lookup. No plaintext prefix participates in credential comparison.
        let Some((key, entry)) = runs.get_key_value(&hash) else { return Ok(None); };
        ring::constant_time::verify_slices_are_equal(key, &hash).map_err(|_| ())?;
        if entry.record.expires_at <= now || entry.deadline <= Instant::now() {
            entry.binding.revoke();
            runs.remove(&hash);
            return Ok(None);
        }
        if !well_formed { return Ok(None); }
        let Some(root) = entry.binding.root() else { return Ok(None); };
        let Some(peer) = peer else { return Ok(None); };
        if !duduclaw_core::run_credential::is_descendant(peer, root)
            || entry.binding.root() != Some(root) || entry.deadline <= Instant::now()
            || entry.record.expires_at <= unix_now().map_err(|_| ())? { return Ok(None); }
        let entry = runs.get_mut(&hash).ok_or(())?;
        if rate_limit && !allow_bucket(&mut entry.rate) { return Err(()); }
        Ok(Some(entry.record.clone()))
    }

    fn query(&self, credential: Option<&RunCredential>, peer: Option<&RootProcess>) -> Option<RunRecord> {
        // Always hash and look up one credential, even if parsing failed.
        let dummy = RunCredential::from_bytes(&[0; 32]);
        let hash = digest(credential.unwrap_or(&dummy));
        match self.lookup_hash(hash, credential.is_some(), true, peer) {
            Ok(Some(record)) => Some(record),
            Ok(None) => {
                let Ok(mut rate) = self.invalid_rate.lock() else { return None; };
                if !allow_bucket(&mut rate) { return None; }
                None
            }
            // An exhausted valid bucket never consumes the junk bucket.
            Err(()) => None,
        }
    }
}

fn allow_bucket(rate: &mut (Instant, usize)) -> bool {
    allow_bucket_limit(rate, RATE_PER_MINUTE)
}

fn allow_bucket_limit(rate: &mut (Instant, usize), limit: usize) -> bool {
    if rate.0.elapsed() >= Duration::from_secs(60) { *rate = (Instant::now(), 0); }
    if rate.1 >= limit { return false; }
    rate.1 += 1;
    true
}

fn principal(who: RequesterIdentity, fallback: &str) -> Principal {
    match who {
        RequesterIdentity::ChannelUser { channel, .. }
            if duduclaw_knowledge::requester::is_public_visitor_channel(&channel) =>
                Principal::Background { kind: "public_visitor".into() },
        RequesterIdentity::DashboardUser { user_id }
        | RequesterIdentity::ChannelUser { user_id: Some(user_id), .. }
            if !user_id.is_empty() => Principal::Human { user_id },
        // Scheduled work remains background, even if an older delegation
        // registration records an on_behalf_of hint. It grants no admin role.
        RequesterIdentity::System { kind, .. } if !kind.is_empty() => Principal::Background { kind },
        _ => Principal::Background { kind: fallback.to_string() },
    }
}

/// Capture only gateway task-locals and its live registration. Neither the
/// process environment, model text, tool arguments nor cwd is consulted.
pub fn issue(home: &Path, agent: &str, runtime: &str, timeout: u64) -> Result<RunGuard, String> {
    if duduclaw_core::execution_gate::isolation_required() {
        return Err("Protected execution does not issue host run credentials".into());
    }
    if !duduclaw_core::is_valid_agent_id(agent) || runtime.is_empty() {
        return Err("Run identity has no valid agent or runtime".into());
    }
    let turn = duduclaw_memory::feedback::CURRENT_TURN_ID.try_with(Clone::clone).ok().flatten();
    let dispatch = crate::memory_provenance::DISPATCH_RUN.try_with(Clone::clone).ok().flatten();
    let who = dispatch.as_ref().and_then(|(_, run)| crate::knowledge::turn_requesters::lookup(agent, run))
        .or_else(|| turn.as_deref().and_then(|turn| crate::knowledge::turn_requesters::lookup(agent, turn)))
        .unwrap_or_else(crate::knowledge::turn_requesters::current_requester);
    let (employee_id, incarnation) = match duduclaw_core::identity_token::token_binding(home, agent, false)
        .map_err(|_| "Run identity employee registry unavailable".to_string())? {
        duduclaw_core::identity_token::TokenBinding::V1 => (None, None),
        duduclaw_core::identity_token::TokenBinding::V2(binding) =>
            (Some(binding.employee.iter().map(|b| format!("{b:02x}")).collect()), Some(binding.incarnation)),
        duduclaw_core::identity_token::TokenBinding::Refused => return Err("Run identity employee inactive".into()),
    };
    let record = RunRecord {
        agent_id: agent.to_string(), employee_id, incarnation,
        principal: principal(who, crate::runtime_dispatch::identity_background_kind()),
        session_id: duduclaw_memory::feedback::CURRENT_SESSION_ID.try_with(Clone::clone).ok().flatten()
            .or_else(|| dispatch.as_ref().map(|(session, _)| session.clone())),
        turn_id: turn.or_else(|| dispatch.map(|(_, run)| run)).unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        task_id: crate::runtime::round_task_env().map(|(_, task)| task),
        runtime: runtime.to_string(), bridge_explore: crate::explore_lane::in_explore(),
        bridge_egress_turn: crate::runtime_turn::current(), issued_at: 0, issued_at_exact: chrono::Utc::now(), expires_at: 0,
    };
    registry().issue(record, timeout)
}

/// Owned by gateway startup after acquiring gateway.lock. Abort also drops all
/// in-flight connections; revoke existing bindings immediately on shutdown.
pub struct IdentityListener {
    task: tokio::task::JoinHandle<()>,
    discovery: DiscoveryDirectory,
    registry: Arc<Registry>,
    #[cfg(unix)]
    _socket_directory: unix::SocketDirectory,
}

impl Drop for IdentityListener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = self.discovery.remove();
        if let Ok(mut endpoint) = self.registry.endpoint.lock() { *endpoint = None; }
        if let Ok(runs) = self.registry.runs.lock() {
            for entry in runs.values() { entry.binding.revoke(); }
        }
    }
}

pub async fn start_listener(home: &Path) -> Result<IdentityListener, String> {
    start_listener_with(home, registry().clone()).await
}

const MAX_CONNECTIONS: usize = 64;

async fn start_listener_with(home: &Path, registry: Arc<Registry>) -> Result<IdentityListener, String> {
    if !duduclaw_core::gateway_instance::held(home) {
        return Err("Run identity listener requires the gateway lock".into());
    }
    let sessions = Arc::new(crate::session::SessionManager::new(&home.join("sessions.db"))
        .map_err(|_| "Cannot open conversation reference store")?);
    let mut endpoint = registry.endpoint.lock().map_err(|_| "Run identity listener unavailable")?;
    if endpoint.is_some() { return Err("Run identity listener already started".into()); }
    let discovery = DiscoveryDirectory::open(home, true).map_err(|_| "Unsafe identity run directory")?;
    #[cfg(unix)]
    let (listener, descriptor, socket_directory) = unix::SocketDirectory::bind(home, &discovery)
        .map_err(|_| "Cannot bind local identity socket")?;
    #[cfg(windows)]
    let name = format!(r"\\.\pipe\duduclaw-identity-{}", uuid::Uuid::new_v4().simple());
    #[cfg(windows)]
    let listener = windows::create(&name, true).map_err(|_| "Cannot bind private identity pipe")?;
    #[cfg(windows)]
    let descriptor = format!("pipe:v1:{name}");
    discovery.write(&descriptor).map_err(|_| "Cannot publish identity discovery file")?;
    *endpoint = Some(descriptor);
    drop(endpoint);
    let state = registry.clone();
    let home = home.to_path_buf();
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        #[cfg(windows)]
        let mut listener = listener;
        loop {
            // A fixed cap on accepted connections/tasks, with no unbounded waiters.
            if connections.len() >= MAX_CONNECTIONS {
                connections.join_next().await;
                continue;
            }
            tokio::select! {
                _ = connections.join_next(), if !connections.is_empty() => {},
                accepted = accept_local(&listener) => {
                    #[cfg(unix)]
                    let stream = match accepted { Ok(stream) => stream, Err(_) => break };
                    #[cfg(windows)]
                    let stream = {
                        if accepted.is_err() { break; }
                        // Create the replacement before dropping the connected instance;
                        // there is never an unowned pipe-name gap.
                        let next = match windows::create(&name, false) { Ok(pipe) => pipe, Err(_) => break };
                        std::mem::replace(&mut listener, next)
                    };
                    let registry = state.clone();
                    let sessions = sessions.clone();
                    let home = home.clone();
                    connections.spawn(async move {
                        serve_connection(stream, registry, sessions, &home).await;
                    });
                }
            }
        }
        if let Ok(mut endpoint) = state.endpoint.lock() { *endpoint = None; }
        if let Ok(runs) = state.runs.lock() { for entry in runs.values() { entry.binding.revoke(); } }
        tracing::error!("Local run identity listener stopped");
    });
    Ok(IdentityListener { task, discovery, registry, #[cfg(unix)] _socket_directory: socket_directory })
}

#[cfg(unix)]
async fn accept_local(listener: &tokio::net::UnixListener) -> std::io::Result<tokio::net::UnixStream> {
    listener.accept().await.map(|(stream, _)| stream)
}
#[cfg(windows)]
async fn accept_local(listener: &tokio::net::windows::named_pipe::NamedPipeServer) -> std::io::Result<()> {
    listener.connect().await
}

#[cfg(unix)]
type LocalStream = tokio::net::UnixStream;
#[cfg(windows)]
type LocalStream = tokio::net::windows::named_pipe::NamedPipeServer;

async fn serve_connection(mut stream: LocalStream, registry: Arc<Registry>, sessions: Arc<crate::session::SessionManager>, home: &Path) {
    #[cfg(unix)]
    let peer = {
        use std::os::fd::{AsRawFd, BorrowedFd};
        // SAFETY: stream owns the descriptor throughout peer capture.
        RootProcess::unix_peer(unsafe { BorrowedFd::borrow_raw(stream.as_raw_fd()) }).ok()
    };
    #[cfg(windows)]
    let peer = {
        use std::os::windows::io::{AsRawHandle, BorrowedHandle};
        RootProcess::pipe_peer(unsafe { BorrowedHandle::borrow_raw(stream.as_raw_handle()) }).ok()
    };
    let value = match tokio::time::timeout(ipc::TIMEOUT, ipc::read_frame(&mut stream, ipc::MAX_REQUEST)).await {
        Ok(value) => value.unwrap_or(serde_json::Value::Null),
        Err(_) => return,
    };
    if value.get("operation").and_then(serde_json::Value::as_str) == Some(bridge::SPAWN_ROUTE) {
        if bridge::serve(&mut stream, &registry, peer.as_ref(), value, home).await.is_err() {
            let _ = tokio::time::timeout(ipc::TIMEOUT,
                ipc::write_frame(&mut stream, &serde_json::json!({"active":false}), ipc::MAX_RESPONSE)).await;
        }
        return;
    }
    // Keep revocation serialized through the actual credential write, not just
    // the authorization proposal. Admission is nonblocking and fails closed.
    let member_request = value.get("operation").and_then(serde_json::Value::as_str) == Some(MEMBER_CREDENTIAL_ROUTE);
    let lease = member_request.then(|| duduclaw_core::company_tools::authority::transport_lease(home));
    let mut response = if lease.as_ref().is_some_and(Result::is_err) {
        serde_json::json!({"active": false})
    } else {
        tokio::time::timeout(Duration::from_secs(30),
            dispatch(&registry, &sessions, peer.as_ref(), value, Some(home))).await
            .unwrap_or_else(|_| serde_json::json!({"active":false}))
    };
    if matches!(tokio::time::timeout(ipc::TIMEOUT, ipc::write_frame(&mut stream, &response, ipc::MAX_RESPONSE)).await, Ok(Ok(()))) {
        use tokio::io::AsyncReadExt;
        // Not another request: bounded receipt acknowledgement for named-pipe drain.
        let _ = tokio::time::timeout(ipc::TIMEOUT, stream.read_u8()).await;
    }
    if let Some(serde_json::Value::String(secret)) = response.get_mut("authorization") {
        zeroize::Zeroize::zeroize(secret);
    }
    drop(lease);
    // Exactly one frame. Dropping closes the stream, including after malformed input.
}

async fn dispatch(registry: &Registry, sessions: &crate::session::SessionManager,
    peer: Option<&RootProcess>, mut value: serde_json::Value, home: Option<&Path>) -> serde_json::Value
{
    let inactive = || serde_json::json!({"active": false});
    if value.get("operation").and_then(serde_json::Value::as_str) == Some(MEMBER_CREDENTIAL_ROUTE) {
        return bridge::dispatch_member(registry, peer, value, home).await;
    }
    let credential = value.get_mut("credential").map(serde_json::Value::take)
        .and_then(|raw| match raw { serde_json::Value::String(raw) => RunCredential::parse(raw), _ => None });
    let Some(run) = registry.query(credential.as_ref(), peer) else { return inactive(); };
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) { return inactive(); }
    match value.get("operation").and_then(serde_json::Value::as_str) {
        Some("introspect") => {
            let Ok(mut response) = serde_json::to_value(run) else { return inactive(); };
            response["active"] = serde_json::json!(true);
            response
        },
        Some("tool-reference") => {
            let reference = value.get_mut("reference").map(serde_json::Value::take)
                .and_then(|value| serde_json::from_value(value).ok());
            let Some(reference) = reference else { return inactive(); };
            if !matches!(sessions.record_run_tool_reference(&run, reference).await, Ok(true)) { return inactive(); }
            // The asynchronous store operation must not extend the root/run lifetime.
            let Some(credential) = credential.as_ref() else { return inactive(); };
            if !matches!(registry.lookup_hash(digest(credential), true, false, peer), Ok(Some(_))) { return inactive(); }
            serde_json::json!({"active": true})
        },
        _ => inactive(),
    }
}

#[cfg(test)]
pub(crate) fn assert_command_identity(command: &tokio::process::Command, issued: bool) -> RunCredential {
    let value = command.as_std().get_envs()
        .find(|(name, _)| *name == ENV_RUN_CREDENTIAL)
        .and_then(|(_, value)| value).and_then(|value| value.to_str()).expect("run credential env missing");
    let credential = RunCredential::parse(value.to_string()).expect("malformed run credential");
    assert_eq!(registry().runs.lock().unwrap().contains_key(&digest(&credential)), issued);
    assert!(registry().lookup(&credential).is_none(), "unspawned command must remain inactive");
    assert!(!command.as_std().get_args().any(|arg| arg.to_string_lossy().contains(value)));
    credential
}

#[cfg(test)]
mod tests;

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod ipc_tests;

/// Isolated native-child fixture: no production/global registry mutation.
#[cfg(test)]
pub(crate) fn bridge_test_lease(runtime: &str) -> RunGuard {
    let registry = Arc::new(Registry::default());
    #[cfg(unix)]
    let endpoint = "unix:v1:/tmp/duduclaw-fixture-socket";
    #[cfg(windows)]
    let endpoint = r"pipe:v1:\\.\pipe\duduclaw-identity-abcdef";
    *registry.endpoint.lock().unwrap() = Some(endpoint.into());
    let mut record = tests::record();
    record.runtime = runtime.into();
    registry.issue(record, 60).unwrap()
}
