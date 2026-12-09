//! Gateway-spawned member bridges. A run proof can request a mediated MCP
//! transport, but only its exact native child receives the member capability.
use super::*;
use crate::remote_mcp::member_credential::{self, Request};
use duduclaw_core::run_credential::ProcessIdentity;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

pub(crate) const SPAWN_ROUTE: &str = "remote-bridge-spawn";
pub(crate) const BOOTSTRAP_ENV: &str = "DUDUCLAW_BRIDGE_BOOTSTRAP";
const CIRCUIT_PER_MINUTE: usize = 60_000;
const MAX_JUNK_PEERS: usize = 4096;

pub(super) struct BridgeEntry {
    run: [u8; 32],
    binding: SpawnBinding,
    peer: ProcessIdentity,
    agent: String,
    server: String,
}

pub(super) struct BridgeGuard<'a> { registry: &'a Registry, hash: [u8; 32], binding: SpawnBinding }
impl Drop for BridgeGuard<'_> {
    fn drop(&mut self) {
        self.binding.revoke();
        if let Ok(mut bridges) = self.registry.bridges.lock() { bridges.remove(&self.hash); }
    }
}

impl Registry {
    pub(super) fn bridge_capability(&self, run_hash: [u8; 32], binding: SpawnBinding, server: &str)
        -> Result<(RunCredential, BridgeGuard<'_>), ()>
    {
        let runs = self.runs.lock().map_err(|_| ())?;
        let run = runs.get(&run_hash).filter(|run| run_live(run)).ok_or(())?;
        let peer = binding.root().ok_or(())?;
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.try_fill_bytes(&mut *bytes).map_err(|_| ())?;
        let credential = RunCredential::from_bytes(&bytes);
        let hash = digest(&credential);
        let mut bridges = self.bridges.lock().map_err(|_| ())?;
        bridges.retain(|_, bridge| runs.get(&bridge.run).is_some_and(run_live) && bridge.binding.root().is_some());
        if bridges.len() >= MAX_RUNS || bridges.contains_key(&hash) { return Err(()); }
        bridges.insert(hash, BridgeEntry { run:run_hash, binding:binding.clone(), peer,
            agent:run.record.agent_id.clone(), server:server.into() });
        Ok((credential, BridgeGuard { registry:self, hash, binding }))
    }

    fn bridge_lookup(&self, credential: &RunCredential, peer: &RootProcess, request: &Request, charge: bool)
        -> Result<Option<RunRecord>, ()>
    {
        let mut runs = self.runs.lock().map_err(|_| ())?;
        let bridges = self.bridges.lock().map_err(|_| ())?;
        let hash = digest(credential);
        let Some((key, bridge)) = bridges.get_key_value(&hash) else { return Ok(None); };
        ring::constant_time::verify_slices_are_equal(key, &hash).map_err(|_| ())?;
        // Exact PID AND process birth, never ancestry or a client-supplied PID.
        if bridge.peer != peer.identity() || !peer.is_current()
            || bridge.binding.root() != Some(bridge.peer)
            || bridge.agent != request.agent || bridge.server != request.server { return Ok(None); }
        let Some(run) = runs.get_mut(&bridge.run).filter(|run| run_live(run)) else { return Ok(None); };
        if run.record.agent_id != bridge.agent { return Ok(None); }
        if charge && !allow_bucket(&mut run.rate) { return Err(()); }
        Ok(Some(run.record.clone()))
    }

    fn charge_member_junk(&self, peer: Option<&RootProcess>) -> bool {
        // A bounded map keyed by kernel process generation, never attacker text.
        let key = peer.map(|peer| (peer.identity().pid, peer.identity().birth));
        let Ok(mut junk) = self.member_junk.lock() else { return false; };
        junk.retain(|_, rate| rate.0.elapsed() < Duration::from_secs(60));
        if !junk.contains_key(&key) && junk.len() >= MAX_JUNK_PEERS { return false; }
        allow_bucket(junk.entry(key).or_insert((Instant::now(), 0)))
    }

    fn member_circuit(&self) -> bool {
        self.member_rate.lock().is_ok_and(|mut rate| allow_bucket_limit(&mut rate, CIRCUIT_PER_MINUTE))
    }
}

fn run_live(entry: &Entry) -> bool {
    entry.deadline > Instant::now() && unix_now().is_ok_and(|now| entry.record.expires_at > now)
        && entry.binding.root().is_some()
}
fn take_proof(value: &mut Value) -> Option<RunCredential> {
    match value.get_mut("credential").map(Value::take)? {
        Value::String(raw) => RunCredential::parse(raw), _ => None,
    }
}

pub(super) async fn dispatch_member(registry: &Registry, peer: Option<&RootProcess>, mut value: Value, home: Option<&Path>) -> Value {
    let inactive = || json!({"active":false});
    let credential = take_proof(&mut value);
    let request = value.get_mut("params").map(Value::take).and_then(|v| serde_json::from_value::<Request>(v).ok());
    let authenticated = match (credential.as_ref(), peer, request.as_ref()) {
        (Some(cap), Some(peer), Some(request)) if value["version"] == 1 => registry.bridge_lookup(cap, peer, request, true),
        _ => Ok(None),
    };
    let run = match authenticated {
        Ok(Some(run)) => run,
        Ok(None) => {
            // Repeated junk from one peer stops at its own bucket; it cannot
            // debit any valid run and only admitted junk reaches the circuit.
            if registry.charge_member_junk(peer) { registry.member_circuit(); }
            return inactive();
        },
        Err(()) => return inactive(),
    };
    if !registry.member_circuit() { return inactive(); }
    let (Some(home), Some(peer), Some(cap), Some(request)) = (home, peer, credential.as_ref(), request) else { return inactive(); };
    let check = Request { agent:request.agent.clone(), server:request.server.clone(), force_refresh:false, seen_digest:None };
    let live = || matches!(registry.bridge_lookup(cap, peer, &check, false), Ok(Some(_)));
    match member_credential::deliver(home, &run, request, &live).await {
        Ok(grant) if live() => json!({"active":true,"authorization":grant.authorization.as_str(),"expires_at":grant.expires_at}),
        _ => inactive(),
    }
}

/// Fixed native executable/argv/env. The caller can select an assigned server,
/// never an executable, PID, capability, environment or bootstrap payload.
pub(super) async fn serve(stream: &mut LocalStream, registry: &Registry, peer: Option<&RootProcess>, mut value: Value, home: &Path) -> Result<(), ()> {
    if duduclaw_core::protected_mode::active() || duduclaw_core::execution_gate::isolation_required() { return Err(()); }
    // Long-lived relays must leave listener slots for credential requests.
    let _slot = registry.bridge_slots.try_acquire().map_err(|_| ())?;
    let proof = take_proof(&mut value).ok_or(())?;
    let run = registry.query(Some(&proof), peer).ok_or(())?;
    if value["version"] != 1 || value["agent"].as_str() != Some(run.agent_id.as_str())
        || !matches!(run.principal, Principal::Human { .. }) { return Err(()); }
    let server = value["server"].as_str().ok_or(())?;
    member_credential::authorize(home, &run, &Request { agent:run.agent_id.clone(), server:server.into(), force_refresh:false, seen_digest:None })
        .map_err(|_| ())?;
    let hash = digest(&proof);
    let deadline = registry.runs.lock().map_err(|_| ())?.get(&hash).ok_or(())?.deadline;
    let binding = SpawnBinding::pending(deadline);
    let mut cmd = native_command(home, &run, server)?;
    // Hold the registry's transport admission through spawn and bootstrap.
    let lease = duduclaw_core::company_tools::authority::transport_lease(home).map_err(|_| ())?;
    let gate = crate::third_party_tools::ThirdPartyGate::with_lane(home, &run.agent_id, server, "bridge",
        if run.bridge_explore { duduclaw_core::ProcessLane::Explore } else { duduclaw_core::ProcessLane::Normal });
    let args = ["mcp-remote-bridge".into(), "--agent".into(), run.agent_id.clone(), "--server".into(), server.into()];
    if !gate.registered_for_spawn() || !gate.matches_upstream(&duduclaw_core::resolve_duduclaw_bin().to_string_lossy(), &args, &json!({})) { return Err(()); }
    let mut child = duduclaw_core::execution_gate::with_runtime(
        duduclaw_core::execution_gate::RuntimeKind::Registered(
            duduclaw_core::execution_gate::Text::new("member-bridge".into()).map_err(|_| ())?),
        duduclaw_core::process_tree::BackendChild::spawn_class_bound(&mut cmd,
            duduclaw_core::execution_gate::ExecutionClass::ToolLoopMcp, Some(binding.clone())))
        .await.map_err(|_| ())?;
    let mut stdin = child.child().stdin.take().ok_or(())?;
    let mut stdout = child.child().stdout.take().ok_or(())?;
    let (capability, _guard) = registry.bridge_capability(hash, binding, server)?;
    let endpoint = registry.endpoint.lock().map_err(|_| ())?.clone().ok_or(())?;
    let pin = ipc::encode_server_identity(ProcessIdentity::read(std::process::id()).map_err(|_| ())?);
    let mut bootstrap = json!({"credential":capability.expose(),"endpoint":endpoint,"server_identity":pin});
    let sent = tokio::time::timeout(ipc::TIMEOUT, ipc::write_frame(&mut stdin, &bootstrap, ipc::MAX_REQUEST)).await;
    if let Some(Value::String(secret)) = bootstrap.get_mut("credential") { zeroize::Zeroize::zeroize(secret); }
    if !matches!(sent, Ok(Ok(()))) { return Err(()); }
    drop(capability);
    drop(lease);
    tokio::time::timeout(ipc::TIMEOUT, ipc::write_frame(stream, &json!({"active":true}), ipc::MAX_RESPONSE))
        .await.map_err(|_| ())?.map_err(|_| ())?;
    let (mut read, mut write) = tokio::io::split(stream);
    let inbound = async { tokio::io::copy(&mut read, &mut stdin).await?; stdin.shutdown().await };
    let outbound = async { tokio::io::copy(&mut stdout, &mut write).await?; write.flush().await };
    let revoked = async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if registry.runs.lock().map_or(true, |runs| !runs.get(&hash).is_some_and(run_live)) { break; }
        }
    };
    tokio::select! { _ = inbound => {}, _ = outbound => {}, _ = revoked => {} }
    child.kill_and_reap().await;
    Ok(())
}

fn native_command(home: &Path, run: &RunRecord, server: &str) -> Result<tokio::process::Command, ()> {
    let exe = duduclaw_core::resolve_duduclaw_bin();
    if !exe.is_absolute() { return Err(()); }
    let mut cmd = tokio::process::Command::new(exe);
    cmd.env_clear();
    for (key, value) in duduclaw_core::spawn_env::agent_cli_spawn_env_pairs() {
        if !duduclaw_core::mcp_proxy_rewrite::is_proxy_private_env_key(key) { cmd.env(key, value); }
    }
    duduclaw_core::ns_guard::guard_command(&mut cmd);
    cmd.args(["mcp-remote-bridge", "--agent", &run.agent_id, "--server", server])
        .env("DUDUCLAW_HOME", home).env(BOOTSTRAP_ENV, "1")
        .envs(duduclaw_core::identity_token::agent_identity_env_vars(home, &run.agent_id))
        .env(duduclaw_core::ENV_TRUST_TURN_ID, &run.turn_id)
        .env_remove(duduclaw_core::ENV_LANE)
        .env_remove(duduclaw_core::egress_guard::ENV_TURN_ALIAS)
        .env_remove(duduclaw_core::ENV_TASK_ID)
        .env_remove(duduclaw_core::ENV_TRUST_SESSION_ID)
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null()).kill_on_drop(true);
    if let Some(turn) = &run.bridge_egress_turn { cmd.env(duduclaw_core::egress_guard::ENV_TURN_ALIAS, turn); }
    if let Some(task) = &run.task_id { cmd.env(duduclaw_core::ENV_TASK_ID, task); }
    if let Some(session) = &run.session_id { cmd.env(duduclaw_core::ENV_TRUST_SESSION_ID, session); }
    if run.bridge_explore { cmd.env(duduclaw_core::ENV_LANE, duduclaw_core::LANE_EXPLORE); }
    Ok(cmd)
}

#[cfg(test)]
mod tests;
