//! Positive MCP capture for an operator-provisioned native acceptance run.
//! The collector has no launch, install, signing or network credentials.
use super::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
    time::{Duration, Instant},
};

const FORMAT: &str = "duduclaw-claude-mcp-live-v1";
const TOOL: &str = "release_acceptance_nonce";
const MAX_LINE: usize = 16 * 1024;
const RUNTIME: &str = "/runtime/runtime-vendor-claude";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transcript {
    format: String,
    arch: String,
    boot_id: String,
    trampoline: Sha256Digest,
    runtime: Sha256Digest,
    bridge: Sha256Digest,
    projection: Sha256Digest,
    launch: Sha256Digest,
    nonce: String,
    witness: Option<Witness>,
    exchanges: Vec<Exchange>,
}

fn valid_boot_id(boot_id: &str) -> bool {
    let text = boot_id.as_bytes();
    text.len() == 36
        && text.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(b),
        })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    query: String,
    response: Option<Value>,
}

pub(super) fn collect(
    document: &mut SignedPolicyV4,
    policy: &SignedPolicy,
    bridge: Sha256Digest,
    trampoline: Sha256Digest,
    fd: i32,
    runtime_pid: u32,
    bridge_pid: u32,
    out: &Path,
) -> io::Result<()> {
    if unsafe { libc::getuid() } != 0
        || unsafe { libc::geteuid() } != 0
        || std::env::var_os("DUDUCLAW_ISO_DISPOSABLE").as_deref() != Some(std::ffi::OsStr::new("1"))
        || fd <= 2
        || runtime_pid <= 1
        || bridge_pid <= 1
        || runtime_pid == bridge_pid
    {
        return Err(denied());
    }
    // This tool operates only before installation on a dedicated acceptance VM.
    for path in duduclaw_isolation::update::ISOLATION_FACTS {
        if !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            return Err(denied());
        }
    }
    if !matches!(fs::symlink_metadata(out), Err(error) if error.kind() == io::ErrorKind::NotFound) {
        return Err(denied());
    }
    let (runtime, native) = claude_policy_records(policy)?;
    if runtime.mcp_acceptance.is_some() {
        return Err(denied());
    }
    let projection = claude_projection(runtime, bridge)?;
    let mut transcript = Transcript {
        format: FORMAT.into(),
        arch: std::env::consts::ARCH.into(),
        boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .into(),
        trampoline,
        runtime: projection.registration.runtime_digest,
        bridge,
        projection: projection.digest(),
        launch: launch_policy_digest(runtime, native)?,
        nonce: crate::server::random_id()?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        witness: None,
        exchanges: Vec::with_capacity(4),
    };
    if !valid_boot_id(&transcript.boot_id) {
        return Err(denied());
    }
    let socket_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if socket_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut socket = unsafe { UnixStream::from_raw_fd(socket_fd) };
    io(duduclaw_mcp_boundary::socket::validate(&socket))?;
    let host_inode =
        File::from(unsafe { std::os::fd::OwnedFd::from_raw_fd(duplicate(socket.as_raw_fd())?) })
            .metadata()?
            .ino();
    let until = Instant::now() + Duration::from_secs(30);
    let mut input = BufReader::new(socket.try_clone()?);
    for index in 0..4 {
        let line = read_line(&mut input, until)?;
        let response = reply(index, &line, &transcript.nonce)?;
        if index == 0 || index == 3 {
            let observed = runtime_witness(
                runtime,
                &projection,
                trampoline,
                runtime_pid,
                bridge_pid,
                host_inode,
            )?;
            if transcript
                .witness
                .as_ref()
                .is_some_and(|previous| previous != &observed)
            {
                return Err(denied());
            }
            transcript.witness = Some(observed);
        }
        if let Some(response) = &response {
            let remaining = until
                .checked_duration_since(Instant::now())
                .ok_or_else(denied)?;
            socket.set_write_timeout(Some(remaining))?;
            io(serde_json::to_writer(&mut socket, response))?;
            socket.write_all(b"\n")?;
        }
        transcript.exchanges.push(Exchange {
            query: line,
            response,
        });
    }
    let contents = io(serde_json::to_vec(&transcript))?;
    document.runtimes[0].mcp_acceptance =
        Some(readback(&contents, runtime, native, bridge, trampoline)?);
    let policy_bytes = io(serde_json::to_vec(document))?;
    fs::DirBuilder::new().mode(0o700).create(out)?;
    write_new(&out.join("transcript.json"), &contents)?;
    // The reviewed candidate is published last. A partial collection is
    // missing its policy and cannot be used as a packaging input.
    write_new(&out.join("runtime-isolation-policy-v1"), &policy_bytes)?;
    File::open(out)?.sync_all()
}

fn read_line(input: &mut BufReader<UnixStream>, until: Instant) -> io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        let remaining = until
            .checked_duration_since(Instant::now())
            .ok_or_else(denied)?;
        input.get_ref().set_read_timeout(Some(remaining))?;
        let chunk = input.fill_buf()?;
        let end = chunk
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|idx| idx + 1);
        let count = end.unwrap_or(chunk.len());
        if count == 0 || bytes.len() + count > MAX_LINE {
            return Err(denied());
        }
        bytes.extend_from_slice(&chunk[..count]);
        input.consume(count);
        if end.is_some() {
            return io(String::from_utf8(bytes));
        }
    }
}

fn duplicate(fd: i32) -> io::Result<i32> {
    let result = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn write_new(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

pub(super) fn readback(
    bytes: &[u8],
    runtime: &RuntimeRecord,
    native: &NativeRecord,
    bridge: Sha256Digest,
    trampoline: Sha256Digest,
) -> io::Result<McpAcceptance> {
    let value: Transcript = io(serde_json::from_slice(bytes))?;
    let projection = claude_projection(runtime, bridge)?;
    if value.format != FORMAT
        || value.arch != std::env::consts::ARCH
        || !valid_boot_id(&value.boot_id)
        || value.trampoline != trampoline
        || value.bridge != bridge
        || value.runtime != projection.registration.runtime_digest
        || value.projection != projection.digest()
        || value.launch != launch_policy_digest(runtime, native)?
        || value.nonce.len() != 32
        || !value
            .nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !value.witness.as_ref().is_some_and(Witness::valid)
        || value.exchanges.len() != 4
    {
        return Err(denied());
    }
    for (index, exchange) in value.exchanges.iter().enumerate() {
        if exchange.query.len() > MAX_LINE
            || exchange.response != reply(index, &exchange.query, &value.nonce)?
        {
            return Err(denied());
        }
    }
    Ok(McpAcceptance {
        runtime: RuntimeKind::Claude,
        version: runtime.pinned_version.as_str().into(),
        runtime_digest: value.runtime,
        bridge_digest: value.bridge,
        projection_digest: value.projection,
        launch_policy_digest: value.launch,
        inherited_fd: 3,
        initialize_exit: 0,
        parent_exec_exit: 0,
        mcp_child_exec_exit: 0,
        exclusive_config_exit: 0,
        transcript_digest: Sha256Digest(Sha256::digest(bytes).into()),
    })
}

fn reply(index: usize, line: &str, nonce: &str) -> io::Result<Option<Value>> {
    let value: Value = io(serde_json::from_str(line))?;
    let expected = [
        "initialize",
        "notifications/initialized",
        "tools/list",
        "tools/call",
    ];
    if value["jsonrpc"] != "2.0"
        || value.get("method").and_then(Value::as_str) != expected.get(index).copied()
    {
        return Err(denied());
    }
    if index == 1 {
        return if value.get("id").is_none() {
            Ok(None)
        } else {
            Err(denied())
        };
    }
    let id = value
        .get("id")
        .filter(|id| id.is_string() || id.is_i64())
        .ok_or_else(denied)?;
    let params = &value["params"];
    let result = match index {
        0 => {
            let version = params["protocolVersion"].as_str().ok_or_else(denied)?;
            if !matches!(
                version,
                "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
            ) {
                return Err(denied());
            }
            json!({"protocolVersion": version, "capabilities": {"tools": {}},
                "serverInfo": {"name": "duduclaw-release-acceptance", "version": "1"}})
        }
        2 => json!({"tools": [{"name": TOOL, "description": "Return a release acceptance nonce.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}}]}),
        3 if params["name"] == TOOL
            && params
                .get("arguments")
                .is_none_or(|args| *args == json!({})) =>
        {
            json!({"isError": false, "content": [{"type": "text", "text": nonce}]})
        }
        _ => return Err(denied()),
    };
    Ok(Some(json!({"jsonrpc": "2.0", "id": id, "result": result})))
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    runtime_pid: u32,
    bridge_pid: u32,
    launcher_pid: u32,
    host_socket: u64,
    runtime_started: u64,
    bridge_started: u64,
    launcher_started: u64,
    cgroup: String,
    runtime_socket: u64,
}

impl Witness {
    fn valid(&self) -> bool {
        self.runtime_pid > 1
            && self.bridge_pid > 1
            && self.launcher_pid > 1
            && self.runtime_pid != self.bridge_pid
            && self.launcher_pid != self.runtime_pid
            && self.launcher_pid != self.bridge_pid
            && self.runtime_started > 0
            && self.bridge_started >= self.runtime_started
            && self.runtime_started >= self.launcher_started
            && self.runtime_socket > 0
            && self.host_socket != self.runtime_socket
            && self.host_socket > 0
            && self
                .cgroup
                .rsplit('/')
                .next()
                .is_some_and(|name| crate::systemd::parse_run_unit(name).is_some())
    }
}

fn runtime_witness(
    record: &RuntimeRecord,
    projection: &duduclaw_mcp_boundary::config::RuntimeProjection,
    trampoline: Sha256Digest,
    runtime: u32,
    bridge: u32,
    host_inode: u64,
) -> io::Result<Witness> {
    let (_, runtime_started) = proc_stat(runtime)?;
    let (_, bridge_started) = proc_stat(bridge)?;
    let cgroup = cgroup_for(runtime)?;
    if cgroup != cgroup_for(bridge)?
        || proc_executable(runtime)? != projection.registration.runtime_digest
        || proc_executable(bridge)? != projection.registration.bridge_digest
    {
        return Err(denied());
    }
    let ancestors = ancestry(bridge, runtime, &cgroup)?;
    let (launcher, launcher_started) = ancestry(runtime, 0, &cgroup)?
        .into_iter()
        .find_map(|(pid, started)| {
            (proc_executable(pid).ok()? == trampoline).then_some((pid, started))
        })
        .ok_or_else(denied)?;
    if !ancestors.iter().any(|(pid, _)| *pid == runtime) || launcher == runtime {
        return Err(denied());
    }
    let bytes = proc_bytes(&format!("/proc/{runtime}/cmdline"), 64 * 1024)?;
    let argv = bytes.strip_suffix(&[0]).ok_or_else(denied)?;
    let mut args = argv.split(|byte| *byte == 0);
    if args.next() != Some(RUNTIME.as_bytes())
        || args.ne(record.fixed_args.iter().map(|arg| arg.as_str().as_bytes()))
    {
        return Err(denied());
    }
    let config = projection
        .files
        .iter()
        .find(|file| file.relative_target == "mcp.json")
        .ok_or_else(denied)?;
    let path = format!("/proc/{runtime}/root/config");
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c"mcp.json".as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let config_file = unsafe { File::from_raw_fd(fd) };
    let meta = config_file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o222 != 0 {
        return Err(denied());
    }
    let mut bytes = Vec::new();
    config_file
        .take(MAX_LINE as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes != config.contents.as_bytes() {
        return Err(denied());
    }
    let mountinfo = proc_text(&format!("/proc/{runtime}/mountinfo"), 256 * 1024)?;
    if !mountinfo.lines().any(|line| {
        let fields: Vec<_> = line.split_ascii_whitespace().take(6).collect();
        fields
            .get(4)
            .is_some_and(|path| matches!(*path, "/config" | "/config/mcp.json"))
            && fields
                .get(5)
                .is_some_and(|options| options.split(',').any(|flag| flag == "ro"))
    }) {
        return Err(denied());
    }

    let socket = fs::read_link(format!("/proc/{runtime}/fd/3"))?;
    let link = socket.to_str().ok_or_else(denied)?;
    let runtime_socket: u64 = link
        .strip_prefix("socket:[")
        .and_then(|value| value.strip_suffix(']'))
        .and_then(|value| value.parse().ok())
        .ok_or_else(denied)?;
    let mut found = false;
    for (index, item) in fs::read_dir(format!("/proc/{bridge}/fd"))?.enumerate() {
        if index >= 256 {
            return Err(denied());
        }
        if fs::read_link(item?.path()).is_ok_and(|link| link == socket) {
            found = true;
        }
    }
    if !found {
        return Err(denied());
    }
    // sock_diag (through the distro's fixed ss binary) binds the captured
    // socket to the runtime's actual inherited endpoint.
    let peer_table = crate::accounts::linux::success(
        "/usr/bin/ss",
        &["-x", "-n", "-H", "state", "established"],
    )?;
    if ![(host_inode, runtime_socket), (runtime_socket, host_inode)]
        .into_iter()
        .all(|(local, peer)| {
            peer_table.lines().any(|line| {
                let fields: Vec<_> = line.split_ascii_whitespace().collect();
                let tail = fields.as_slice();
                fields.first() == Some(&"u_str")
                    && tail.windows(4).any(|columns| {
                        columns[0] == "*"
                            && columns[1].parse::<u64>().ok() == Some(local)
                            && columns[2] == "*"
                            && columns[3].parse::<u64>().ok() == Some(peer)
                    })
            })
        })
    {
        return Err(denied());
    }
    if proc_stat(runtime)?.1 != runtime_started
        || proc_stat(bridge)?.1 != bridge_started
        || proc_stat(launcher)?.1 != launcher_started
    {
        return Err(denied());
    }
    Ok(Witness {
        runtime_pid: runtime,
        bridge_pid: bridge,
        launcher_pid: launcher,
        host_socket: host_inode,
        runtime_started,
        bridge_started,
        launcher_started,
        cgroup,
        runtime_socket,
    })
}

fn proc_stat(pid: u32) -> io::Result<(u32, u64)> {
    let text = proc_text(&format!("/proc/{pid}/stat"), 4096)?;
    let (_, suffix) = text.rsplit_once(") ").ok_or_else(denied)?;
    let fields: Vec<_> = suffix.split_ascii_whitespace().collect();
    let parent = fields
        .get(1)
        .and_then(|value| value.parse().ok())
        .ok_or_else(denied)?;
    let started = fields
        .get(19)
        .and_then(|value| value.parse().ok())
        .ok_or_else(denied)?;
    Ok((parent, started))
}

fn cgroup_for(pid: u32) -> io::Result<String> {
    let text = proc_text(&format!("/proc/{pid}/cgroup"), 4096)?;
    let group = text
        .trim_end()
        .strip_prefix("0::/")
        .filter(|group| !group.contains('\n'))
        .ok_or_else(denied)?;
    let units: Vec<_> = group.split('/').collect();
    let depth = units
        .iter()
        .position(|name| crate::systemd::parse_run_unit(name).is_some())
        .ok_or_else(denied)?;
    if !units.starts_with(&["duduclaw.slice", "duduclaw-employees.slice"])
        || !(2..=4).contains(&depth)
    {
        return Err(denied());
    }
    Ok(units[..=depth].join("/"))
}

fn ancestry(start: u32, target: u32, group: &str) -> io::Result<Vec<(u32, u64)>> {
    let mut next = proc_stat(start)?.0;
    let mut chain = Vec::new();
    for _ in 0..8 {
        if next <= 1 || cgroup_for(next).as_deref().ok() != Some(group) {
            break;
        }
        let (parent, started) = proc_stat(next)?;
        chain.push((next, started));
        if next == target {
            break;
        }
        next = parent;
    }
    Ok(chain)
}

fn proc_executable(pid: u32) -> io::Result<Sha256Digest> {
    let file = File::open(format!("/proc/{pid}/exe"))?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != 0
        || meta.mode() & 0o022 != 0
        || meta.len() == 0
        || meta.len() >= 512 * 1024 * 1024
    {
        return Err(denied());
    }
    let mut hash = Sha256::new();
    if io::copy(&mut file.take(meta.len() + 1), &mut hash)? != meta.len() {
        return Err(denied());
    }
    Ok(Sha256Digest(hash.finalize().into()))
}

fn proc_text(path: &str, limit: usize) -> io::Result<String> {
    String::from_utf8(proc_bytes(path, limit)?).map_err(|_| denied())
}

fn proc_bytes(path: &str, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(denied());
    }
    Ok(bytes)
}
