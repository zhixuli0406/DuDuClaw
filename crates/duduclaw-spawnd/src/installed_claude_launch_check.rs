//! Private launch check only. No model, tool result, transcript or signature.
use super::*;

pub(in crate::installed::claude_policy) struct LaunchInput<'a> {
    pub unit: &'a StartedUnit,
    pub delivery: &'a duduclaw_mcp_boundary::config::ClaudeBridgeV2,
    pub run: RunHandle,
    pub employee: EmployeeId,
    pub uid: u32,
    pub bridge_ns_pid: u32,
    pub channel: OwnedFd,
    pub runtime_file: &'a File,
    pub bridge_file: &'a File,
    pub deadline: Instant,
    pub cancelled: &'a AtomicBool,
}

fn verify_namespace(status: &str, host: u32, child: u32) -> io::Result<()> {
    let mut rows = status
        .lines()
        .filter_map(|line| line.strip_prefix("NSpid:"));
    let values = rows
        .next()
        .ok_or_else(denied)?
        .split_ascii_whitespace()
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| denied())?;
    if rows.next().is_some()
        || values.len() < 2
        || !values.iter().all(|v| *v > 0)
        || host < 2
        || child < 2
        || values.first() != Some(&host)
        || values.last() != Some(&child)
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn verify_handoff(runtime: u32, bridge: u32, bridge_ns_pid: u32) -> io::Result<()> {
    if !(2..=4_194_304).contains(&bridge_ns_pid) { return Err(denied()); }
    use duduclaw_isolation::claude_bridge::{COMMAND, FLAG};
    if proc_stat(bridge)?.0 != runtime
        || proc_bytes(&format!("/proc/{bridge}/cmdline"), 4096)? != format!("{COMMAND}\0{FLAG}\0").as_bytes()
        || fs::read_link(format!("/proc/{bridge}/fd/3"))? != fs::read_link(format!("/proc/{runtime}/fd/3"))?
    {
        return Err(denied());
    }
    verify_namespace(
        &proc_text(&format!("/proc/{bridge}/status"), 16 * 1024)?,
        bridge,
        bridge_ns_pid,
    )?;
    Ok(())
}

// Only answer the optional discovery request and initialize. Never announce
// tools or release the model challenge from this unauthenticated launch check.
fn initialize(channel: UnixStream, deadline: Instant, cancelled: &AtomicBool) -> io::Result<()> {
    io(duduclaw_mcp_boundary::socket::validate(&channel))?;
    let mut input = BufReader::new(channel);
    let send = |out: &mut UnixStream, msg: &Value| -> io::Result<()> {
        check_live(deadline, cancelled)?;
        out.set_write_timeout(Some(
            deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(denied)?,
        ))?;
        let mut data = io(serde_json::to_vec(msg))?;
        data.push(b'\n');
        out.write_all(&data)
    };
    let mut line = read_live_line(&mut input, deadline, cancelled)?;
    let mut previous = None;
    if let Some(unsupported) = discovery::unsupported(&line)? {
        previous = Some(unsupported["id"].clone());
        send(input.get_mut(), &unsupported)?;
        line = read_live_line(&mut input, deadline, cancelled)?;
    }
    let response = reply(0, &line, "")?.ok_or_else(denied)?;
    if previous.as_ref() == response.get("id") {
        return Err(denied());
    }
    send(input.get_mut(), &response)?;
    let notification = read_live_line(&mut input, deadline, cancelled)?;
    if reply(1, &notification, "")?.is_some() {
        return Err(denied());
    }
    check_live(deadline, cancelled)
}

pub(in crate::installed::claude_policy) fn check_launch(
    input: LaunchInput<'_>,
    record: &RuntimeRecord,
    projection: &duduclaw_mcp_boundary::config::RuntimeProjection,
    trampoline: Sha256Digest,
) -> io::Result<()> {
    require_disposable()?;
    let group = private_group(input.employee, input.run);
    if input.delivery.registration() != &projection.registration
        || input.delivery.arguments() != projection.arguments.as_slice()
        || std::slice::from_ref(input.delivery.file()) != projection.files.as_slice()
        || input.unit.presign_run() != Some(input.run.0)
        || input.unit.cgroup != Path::new("/sys/fs/cgroup").join(&group)
        || record.mcp_acceptance.is_some()
        || !crate::storage::valid_employee_uid(input.uid)
    {
        return Err(denied());
    }
    let anchor = File::from(crate::bootstrap_mounts::trusted_directory(
        &input.unit.cgroup,
    )?);
    let directory = anchor.metadata()?;
    let scope = WitnessScope::PrivateLaunch(&group);
    let socket = UnixStream::from(input.channel);
    let host_inode = File::from(socket.as_fd().try_clone_to_owned()?)
        .metadata()?
        .ino();
    let snapshot = || -> io::Result<Witness> {
        check_live(input.deadline, input.cancelled)?;
        let now = fs::symlink_metadata(&input.unit.cgroup)?;
        if !now.is_dir() || (now.dev(), now.ino()) != (directory.dev(), directory.ino()) {
            return Err(denied());
        }
        let process = |file: &File| {
            wait_for_pid(
                &input.unit.cgroup,
                file,
                input.uid,
                &scope,
                input.deadline,
                input.cancelled,
            )
        };
        let runtime = process(input.runtime_file)?;
        let bridge = process(input.bridge_file)?;
        verify_handoff(runtime, bridge, input.bridge_ns_pid)?;
        let witness = runtime_witness(
            record, projection, trampoline, runtime, bridge, host_inode, &scope,
        )?;
        if !witness.valid_identities() {
            return Err(denied());
        }
        check_live(input.deadline, input.cancelled)?;
        Ok(witness)
    };
    let before = snapshot()?;
    initialize(socket, input.deadline, input.cancelled)?;
    if snapshot()? != before {
        return Err(denied());
    }
    Ok(())
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    #[test]
    fn private_handoff_namespace_identity() {
        verify_namespace("Name: bridge\nNSpid:\t3728\t28\t17\n", 3728, 17).unwrap();
        for input in [
            "NSpid: 3728",
            "NSpid: 3728 16",
            "NSpid: 18 17",
            "NSpid: 3728 0 17",
            "NSpid: 3728 17\nNSpid: 3728 17",
            "Pid: 3728 17",
            "NSpid: 3728 x 17",
        ] {
            assert!(verify_namespace(input, 3728, 17).is_err());
        }
    }

    fn exchange(lines: &[&str], cancel: bool) -> (bool, Vec<Value>) {
        let (a, mut b) = UnixStream::pair().unwrap();
        for line in lines {
            writeln!(b, "{line}").unwrap();
        }
        b.shutdown(std::net::Shutdown::Write).unwrap();
        let result = initialize(
            a,
            Instant::now() + Duration::from_secs(1),
            &AtomicBool::new(cancel),
        );
        let mut out = Vec::new();
        let mut reader = BufReader::new(b);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => out.push(serde_json::from_str(&line).unwrap()),
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => break,
                _ => panic!("unexpected socket read"),
            }
        }
        (result.is_ok(), out)
    }
    const INIT: &str = r#"{"jsonrpc":"2.0","method":"initialize","id":0,"params":{"protocolVersion":"2025-11-25"}}"#;
    const NEXT: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    const CALL: &str = r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"release_acceptance_nonce"}}"#;
    const PROBE: &str = r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"dummy"},"io.modelcontextprotocol/clientCapabilities":{"roots":{}}}}}"#;
    #[test]
    fn private_handoff_initialize_and_stop_without_releasing_tools() {
        for lines in [&[INIT, NEXT][..], &[PROBE, INIT, NEXT][..]] {
            let (ok, replies) = exchange(lines, false);
            assert!(ok);
            assert_eq!(replies.len(), lines.len() - 1);
            assert_eq!(
                replies.last().unwrap()["result"]["protocolVersion"],
                "2025-11-25"
            );
            if lines.len() == 3 {
                assert_eq!(replies[0]["error"]["code"], -32601);
            }
            assert!(!serde_json::to_string(&replies)
                .unwrap()
                .contains("release_acceptance_nonce"));
        }
    }
    #[test]
    fn private_handoff_refuses_cancellation_replay_wrong_methods_and_eof() {
        assert_eq!(exchange(&[INIT, NEXT], true), (false, vec![]));
        for lines in [
            &[INIT][..],
            &[NEXT, INIT][..],
            &[CALL][..],
            &[INIT, CALL][..],
            &[PROBE, PROBE, INIT, NEXT][..],
            &[INIT, INIT][..],
        ] {
            assert!(!exchange(lines, false).0);
        }
        let duplicate = INIT.replace("\"id\":0", "\"id\":\"server-discover-probe-1\"");
        assert!(!exchange(&[PROBE, &duplicate, NEXT], false).0);
    }
}
