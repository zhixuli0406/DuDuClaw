//! Evidence from inherited live pipes and one run's real MCP connection.
use super::*;
#[path = "installed_claude_discovery.rs"]
mod discovery;
#[path = "installed_claude_launch_check.rs"]
mod launch_check;
pub(in crate::installed::claude_policy) use launch_check::{check_launch, LaunchInput};
use crate::systemd::linux::StartedUnit;
use std::{
    os::fd::{AsFd, OwnedFd},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
};

const MAX_MODEL_BYTES: usize = 256 * 1024;
const MAX_MODEL_LINE: usize = 64 * 1024;
const EVIDENCE_ROOT: &str = "/run/duduclaw-claude-presign-evidence";
pub(in crate::installed::claude_policy) const PROMPT: &[u8] =
    b"Call mcp__duduclaw__release_acceptance_nonce exactly once with empty arguments. Reply with only the returned text.";

pub(in crate::installed::claude_policy) struct LiveInput<'a> {
    pub unit: &'a StartedUnit,
    pub run: RunHandle,
    pub employee: EmployeeId,
    pub uid: u32,
    pub bridge_ns_pid: u32,
    pub stdin: OwnedFd,
    pub stdout: OwnedFd,
    pub mcp: OwnedFd,
    pub runtime_file: &'a File,
    pub bridge_file: &'a File,
    pub cancelled: Arc<AtomicBool>,
    pub deadline: Instant,
}

pub(in crate::installed::claude_policy) struct PendingEvidence {
    transcript: Vec<u8>,
    policy: Vec<u8>,
}

impl PendingEvidence {
    fn recheck(&self, bridge: Sha256Digest, trampoline: Sha256Digest) -> io::Result<()> {
        let policy = parse_policy(&self.policy)?;
        let (runtime, native) = claude_policy_records(&policy)?;
        let expected = runtime.mcp_acceptance.as_ref().ok_or_else(denied)?;
        let actual = readback_scoped(&self.transcript, runtime, native, bridge, trampoline, true)?;
        if io(serde_json::to_vec(expected))? != io(serde_json::to_vec(&actual))? {
            return Err(denied());
        }
        validate_claude_presign(&policy, bridge)
    }

    // Called only after the bound provider revocation and B2/H cleanup.
    pub(in crate::installed::claude_policy) fn publish(self, run: RunHandle, bridge: Sha256Digest, trampoline: Sha256Digest) -> io::Result<()> {
        require_disposable()?;
        self.recheck(bridge, trampoline)?;
        let transcript: Transcript = io(serde_json::from_slice(&self.transcript))?;
        let proof = transcript.private.as_ref().filter(|proof| proof.run == run).ok_or_else(denied)?;
        let parent = io(Directory::open(Path::new(EVIDENCE_ROOT)))?;
        let anchor = File::from(crate::bootstrap_mounts::trusted_directory(Path::new(EVIDENCE_ROOT))?);
        if anchor.metadata()?.mode() & 0o7777 != 0o700
            || super::super::presign::filesystem(anchor.as_raw_fd())? != libc::TMPFS_MAGIC as libc::c_long {
            return Err(denied());
        }
        let group = private_group(proof.employee, run);
        let name = group.rsplit('/').next().ok_or_else(denied)?;
        let temporary = format!(".{name}.next");
        let staging = io(parent.create_child(&temporary))?;
        let result = (|| {
            for (name, bytes) in [
                ("transcript.json", &self.transcript),
                ("runtime-isolation-policy-v1", &self.policy),
            ] {
                let mut file = io(staging.create(name))?;
                file.write_all(bytes)?;
                file.sync_all()?;
                if io(staging.bytes(name, bytes.len()))?.as_slice() != bytes.as_slice() { return Err(denied()); }
            }
            io(staging.sync())?;
            io(parent.rename(&temporary, &parent, name, false))
        })();
        if result.is_err() {
            let _ = parent.remove_artifact_directory(&temporary);
        }
        result
    }
}

pub(in crate::installed::claude_policy) fn collect(
    input: LiveInput<'_>,
    policy: &SignedPolicy,
    document: &mut SignedPolicyV4,
    bridge: Sha256Digest,
    trampoline: Sha256Digest,
) -> io::Result<PendingEvidence> {
    require_disposable()?;
    let group = private_group(input.employee, input.run);
    if input.unit.presign_run() != Some(input.run.0)
        || input.unit.cgroup != Path::new("/sys/fs/cgroup").join(&group) {
        return Err(denied());
    }
    let cgroup_anchor = crate::bootstrap_mounts::trusted_directory(&input.unit.cgroup)?;
    let cgroup_meta = File::from(cgroup_anchor).metadata()?;
    let cgroup_id = (cgroup_meta.dev(), cgroup_meta.ino());
    let verify_group = || {
        let cgroup = fs::symlink_metadata(&input.unit.cgroup)?;
        if !cgroup.is_dir() || (cgroup.dev(), cgroup.ino()) != cgroup_id { return Err(denied()); }
        Ok(())
    };
    let stdin = File::from(input.stdin);
    let stdout = File::from(input.stdout);
    let mut proof = PrivateProof {
        run: input.run, employee: input.employee, uid: input.uid,
        cgroup: cgroup_id,
        stdin: pipe_identity(&stdin.metadata()?)?, stdout: pipe_identity(&stdout.metadata()?)?,
        final_nonce_sha256: Sha256Digest([0; 32]),
    };
    if proof.stdin == proof.stdout { return Err(denied()); }
    let (runtime, native) = claude_policy_records(policy)?;
    if runtime.mcp_acceptance.is_some() { return Err(denied()); }
    let mut projection = claude_projection(runtime, bridge)?;
    let delivery = io(duduclaw_mcp_boundary::config::ClaudeBridgeV2::new(projection.registration.clone()))?;
    projection.files = vec![delivery.file().clone()];
    let nonce: String = crate::server::random_id()?.iter().map(|byte| format!("{byte:02x}")).collect();
    let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim().to_string();
    let scope = WitnessScope::Private(&group, &proof);
    let runtime_pid = wait_for_pid(&input.unit.cgroup, input.runtime_file, input.uid, &scope, input.deadline, &input.cancelled)?;
    if pipe_identity(&fs::metadata(format!("/proc/{runtime_pid}/fd/0"))?)? != proof.stdin
        || pipe_identity(&fs::metadata(format!("/proc/{runtime_pid}/fd/1"))?)? != proof.stdout {
        return Err(denied());
    }
    let runtime_start = proc_stat(runtime_pid)?.1;
    let mut socket = UnixStream::from(input.mcp);
    io(duduclaw_mcp_boundary::socket::validate(&socket))?;
    let host_inode = File::from(socket.as_fd().try_clone_to_owned()?).metadata()?.ino();
    let mut mcp_input = BufReader::new(socket.try_clone()?);
    let tool_released = AtomicBool::new(false);
    let (witness, exchanges, final_hash) = std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            let result = read_final(stdout.into(), input.deadline, &input.cancelled, &nonce, &tool_released);
            if result.is_err() { input.cancelled.store(true, Ordering::Release); }
            result
        });
        let exchanged = (|| {
            check_live(input.deadline, &input.cancelled)?;
            let mut observations = Vec::with_capacity(4);
            let mut ids = Vec::with_capacity(3);
            let mut witness = None;
            for index in 0..4 {
                check_live(input.deadline, &input.cancelled)?;
                let mut line = read_live_line(&mut mcp_input, input.deadline, &input.cancelled)?;
                if index == 0 {
                    if let Some(rejection) = discovery::unsupported(&line)? {
                        check_live(input.deadline, &input.cancelled)?;
                        socket.set_write_timeout(Some(input.deadline.checked_duration_since(Instant::now()).ok_or_else(denied)?))?;
                        ids.push(rejection["id"].clone());
                        io(serde_json::to_writer(&mut socket, &rejection))?;
                        socket.write_all(b"\n")?;
                        line = read_live_line(&mut mcp_input, input.deadline, &input.cancelled)?;
                    }
                }
                let response = reply(index, &line, &nonce)?;
                let value: Value = io(serde_json::from_str(&line))?;
                if let Some(id) = value.get("id") {
                    if ids.contains(id) { return Err(denied()); }
                    ids.push(id.clone());
                }
                if index == 0 || index == 3 {
                    verify_group()?;
                    let bridge_pid = wait_for_pid(&input.unit.cgroup, input.bridge_file, input.uid, &scope, input.deadline, &input.cancelled)?;
                    launch_check::verify_handoff(runtime_pid, bridge_pid, input.bridge_ns_pid)?;
                    let observed = runtime_witness(runtime, &projection, trampoline, runtime_pid, bridge_pid, host_inode, &scope)?;
                    if observed.runtime_started != runtime_start || witness.as_ref().is_some_and(|prior| prior != &observed) {
                        return Err(denied());
                    }
                    witness = Some(observed);
                }
                if let Some(response) = &response {
                    socket.set_write_timeout(Some(input.deadline.checked_duration_since(Instant::now()).ok_or_else(denied)?))?;
                    // The secret-free prompt and stdin never contain this random value.
                    // Only the validated tool response releases it to the model.
                    if index == 3 { tool_released.store(true, Ordering::Release); }
                    io(serde_json::to_writer(&mut socket, response))?;
                    socket.write_all(b"\n")?;
                }
                observations.push(normalized_exchange(index, &value, &nonce)?);
            }
            await_mcp_eof(&mut mcp_input, input.deadline, &input.cancelled)?;
            Ok((witness.ok_or_else(denied)?, observations))
        })();
        if exchanged.is_err() { input.cancelled.store(true, Ordering::Release); }
        let answer = worker.join().map_err(|_| denied())?;
        let (witness, exchanges) = exchanged?;
        Ok::<_, io::Error>((witness, exchanges, answer?))
    })?;
    require_disposable()?;
    check_live(input.deadline, &input.cancelled)?;
    if fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim() != boot_id {
        return Err(denied());
    }
    proof.final_nonce_sha256 = final_hash;
    let transcript = Transcript {
        handoff: Some(SocketHandoff {
            status: duduclaw_isolation::claude_bridge::STATUS, bridge_pid: witness.bridge_pid,
            bridge_ns_pid: input.bridge_ns_pid, runtime_fd: 3, bridge_fd: 3,
            socket_inode: witness.runtime_socket,
        }),
        format: PRIVATE_V2.into(), arch: std::env::consts::ARCH.into(), boot_id,
        trampoline, runtime: projection.registration.runtime_digest, bridge,
        projection: delivery.digest(), launch: launch_policy_digest(runtime, native)?,
        nonce, witness: Some(witness), exchanges, private: Some(proof),
    };
    let transcript = io(serde_json::to_vec(&transcript))?;
    let [record] = document.runtimes.as_mut_slice() else { return Err(denied()); };
    record.mcp_acceptance = Some(readback_scoped(&transcript, runtime, native, bridge, trampoline, true)?);
    let pending = PendingEvidence { transcript, policy: io(serde_json::to_vec(document))? };
    pending.recheck(bridge, trampoline)?;
    Ok(pending)
}

fn normalized_exchange(index: usize, message: &Value, nonce: &str) -> io::Result<Exchange> {
    // Keep only the wire semantics needed for acceptance. Never persist a
    // clientInfo, extension field, original request ID, model frame or stderr.
    let mut request = json!({"jsonrpc": "2.0", "method": message["method"]});
    if index != 1 { request["id"] = json!(index); }
    match index {
        0 => request["params"] = json!({"protocolVersion": message["params"]["protocolVersion"]}),
        3 => request["params"] = json!({"name": TOOL, "arguments": {}}),
        _ => (),
    }
    let query = io(serde_json::to_string(&request))?;
    Ok(Exchange { response: reply(index, &query, nonce)?, query })
}

fn check_live(deadline: Instant, cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) { return Err(io::ErrorKind::Interrupted.into()); }
    if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
    Ok(())
}

fn read_live_line(input: &mut BufReader<UnixStream>, deadline: Instant, cancelled: &AtomicBool) -> io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        check_live(deadline, cancelled)?;
        input.get_ref().set_read_timeout(Some(Duration::from_millis(100)))?;
        let chunk = match input.fill_buf() {
            Ok(chunk) => chunk,
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(error) => return Err(error),
        };
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(chunk.len(), |index| index + 1);
        if count == 0 || bytes.len() + count > MAX_LINE { return Err(denied()); }
        bytes.extend_from_slice(&chunk[..count]);
        input.consume(count);
        if end.is_some() { return io(String::from_utf8(bytes)); }
    }
}

fn await_mcp_eof(input: &mut BufReader<UnixStream>, deadline: Instant, cancelled: &AtomicBool) -> io::Result<()> {
    loop {
        check_live(deadline, cancelled)?;
        match input.fill_buf() {
            Ok(bytes) if bytes.is_empty() => return Ok(()),
            Ok(_) => return Err(denied()),
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => (),
            Err(error) => return Err(error),
        }
    }
}

fn wait_for_pid(cgroup: &Path, executable: &File, uid: u32, scope: &WitnessScope<'_>,
    deadline: Instant, cancelled: &AtomicBool) -> io::Result<u32> {
    let expected = executable.metadata()?;
    loop {
        check_live(deadline, cancelled)?;
        let processes = proc_text(cgroup.join("cgroup.procs").to_str().ok_or_else(denied)?, 16 * 1024)?;
        let mut found = None;
        for pid in processes.lines() {
            let pid: u32 = io(pid.parse())?;
            if pid <= 1 { return Err(denied()); }
            let meta = match fs::metadata(format!("/proc/{pid}/exe")) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if (meta.dev(), meta.ino()) == (expected.dev(), expected.ino()) {
                scope.group(pid)?;
                if !private_process(pid, uid)? || found.replace(pid).is_some() { return Err(denied()); }
            }
        }
        if let Some(pid) = found { return Ok(pid); }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Default)]
struct FinalResult {
    seen: Option<Sha256Digest>,
}

#[derive(Deserialize)]
struct ModelFrame {
    #[serde(rename = "type")]
    kind: String,
    subtype: Option<Value>,
    is_error: Option<Value>,
    result: Option<Value>,
}

impl FinalResult {
    fn line(&mut self, bytes: &[u8], nonce: &str, tool_released: bool) -> io::Result<()> {
        if self.seen.is_some() { return Err(denied()); }
        let frame: ModelFrame = io(serde_json::from_slice(bytes))?;
        if frame.kind != "result" { return Ok(()); }
        if !tool_released || frame.subtype.as_ref().and_then(Value::as_str) != Some("success")
            || frame.is_error.as_ref().and_then(Value::as_bool) != Some(false)
            || frame.result.as_ref().and_then(Value::as_str) != Some(nonce) {
            return Err(denied());
        }
        self.seen = Some(Sha256Digest(Sha256::digest(nonce.as_bytes()).into()));
        Ok(())
    }
}

fn read_final(fd: OwnedFd, deadline: Instant, cancelled: &AtomicBool, nonce: &str,
    tool_released: &AtomicBool) -> io::Result<Sha256Digest> {
    let mut file = File::from(fd);
    let mut total = 0usize;
    let mut line = Vec::new();
    let mut input = [0; 4096];
    let mut result = FinalResult::default();
    loop {
        check_live(deadline, cancelled)?;
        let mut poll = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut poll, 1, 50) };
        if ready < 0 { return Err(io::Error::last_os_error()); }
        if ready == 0 { continue; }
        if poll.revents & (libc::POLLIN | libc::POLLHUP) == 0 { return Err(denied()); }
        let count = file.read(&mut input)?;
        if count == 0 {
            if !line.is_empty() { return Err(denied()); }
            return result.seen.ok_or_else(denied);
        }
        total += count;
        if total > MAX_MODEL_BYTES { return Err(denied()); }
        for part in input[..count].split_inclusive(|byte| *byte == b'\n') {
            if line.len() + part.len() > MAX_MODEL_LINE { return Err(denied()); }
            line.extend_from_slice(part);
            if part.last() == Some(&b'\n') {
                result.line(&line, nonce, tool_released.load(Ordering::Acquire))?;
                line.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_result_requires_one_success_with_the_live_tool_nonce() {
        let nonce = "af09c1a2118382ceae9386fdeab90312";
        let result = |answer: &str, ok: bool| json!({"type": "result", "subtype": "success", "is_error": !ok, "result": answer});
        let valid = serde_json::to_vec(&result(nonce, true)).unwrap();
        assert!(FinalResult::default().line(&valid, nonce, false).is_err());
        let duplicate = format!(r#"{{"type":"result","subtype":"success","is_error":true,"is_error":false,"result":"{nonce}"}}"#);
        assert!(FinalResult::default().line(duplicate.as_bytes(), nonce, true).is_err());
        for invalid in [result("prompt echo", true), result("a different run", true), result(nonce, false),
            result(&format!("answer: {nonce}"), true)] {
            assert!(FinalResult::default().line(&serde_json::to_vec(&invalid).unwrap(), nonce, true).is_err());
        }
        let mut parsed = FinalResult::default();
        parsed.line(br#"{"type":"assistant","message":"ignored"}"#, nonce, true).unwrap();
        assert!(parsed.seen.is_none());
        parsed.line(&valid, nonce, true).unwrap();
        assert_eq!(parsed.seen, Some(Sha256Digest(Sha256::digest(nonce.as_bytes()).into())));
        assert!(parsed.line(&valid, nonce, true).is_err());
    }

    #[test]
    fn private_transcript_normalizes_client_metadata_and_ids() {
        let raw = json!({"jsonrpc":"2.0","method":"initialize","id":"private metadata",
            "params":{"protocolVersion":"2025-03-26","clientInfo":{"name":"private client"}}});
        let exchange = normalized_exchange(0, &raw, "fixture").unwrap();
        assert!(!exchange.query.contains("private"));
        assert_eq!(exchange.response.unwrap()["id"], 0);
        assert_eq!(serde_json::from_str::<Value>(&exchange.query).unwrap()["params"], json!({"protocolVersion":"2025-03-26"}));
    }

    #[test]
    fn private_group_matches_only_the_measured_run_and_employee_slice() {
        use duduclaw_isolation::ids::RunId;
        let employee = EmployeeId([3; 16]);
        let run = RunHandle(RunId([7; 16]));
        let group = private_group(employee, run);
        assert!(matches_private_group(&group, &group));
        assert!(!matches_private_group(&format!("{group}/sibling"), &group));
        assert!(!matches_private_group(&private_group(employee, RunHandle(RunId([8; 16]))), &group));
        assert!(!matches_private_group(&private_group(EmployeeId([4; 16]), run), &group));
        assert!(crate::systemd::parse_run_unit(group.rsplit('/').next().unwrap()).is_none());
    }

    #[test]
    fn private_mcp_rejects_traffic_after_the_single_call() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let stop = AtomicBool::new(false);
        (&sender).write_all(b"second request\n").unwrap();
        assert!(await_mcp_eof(&mut BufReader::new(receiver), deadline, &stop).is_err());
        let (sender, receiver) = UnixStream::pair().unwrap();
        drop(sender);
        assert!(await_mcp_eof(&mut BufReader::new(receiver), deadline, &stop).is_ok());
    }
}
