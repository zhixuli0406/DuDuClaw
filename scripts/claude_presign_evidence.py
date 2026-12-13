"""Replay private capture evidence and bind it to an independently approved review."""
import hashlib
import json
import os
import re
import stat
from typing import NamedTuple

FORMAT = "duduclaw-claude-mcp-private-v1"
FORMAT_V2 = "duduclaw-claude-mcp-private-v2"
SOCKET_V2 = "claude_mcp_socket_v2"
SOCKET_VERSION = "2.1.346"
DOMAIN = "duduclaw-claude-presign-review-v1"
BUILD_DOMAIN = "duduclaw-claude-presign-build-v1"
OBSERVATION_DOMAIN = "duduclaw-claude-presign-observations-v1"
ARCHITECTURES = ("x86_64", "aarch64")
TRANSCRIPT = "claude-mcp-transcript.json"
READBACK = "claude-policy-readback.json"
BUILD = "claude-native-build.json"
FILES = (TRANSCRIPT, READBACK)
LIMITS = {TRANSCRIPT: 16 * 1024 * 1024, READBACK: 64 * 1024}
REVIEW_LIMIT = 256 * 1024
OBSERVATION_LIMIT = 64 * 1024
REVIEW_NAME = "claude-presign-review.json"
VERSION = {"major": 1, "minor": 88, "patch": 0}
COMPONENTS = ("runtime-isolation-policy-v1", "duduclaw-run", "duduclaw-mcp-bridge",
              "duduclaw-egress-forwarder", "duduclaw-egress")
EXITS = ("initialize_exit", "parent_exec_exit", "mcp_child_exec_exit", "exclusive_config_exit")
CLEANUP = ("unit_inactive", "cgroup_empty", "uid_gid_absent", "egress_revoked", "storage_released")
METHODS = ("initialize", "notifications/initialized", "tools/list", "tools/call")
PROTOCOLS = ("2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25")
TOOL = "release_acceptance_nonce"


class Approval(NamedTuple):
    raw: bytes
    sha256: str

    @property
    def review(self):
        return document(self.raw)


def required(version):
    return version in ("1.88.0", VERSION)


def require(condition, detail):
    if not condition:
        raise ValueError(f"Claude presign evidence: {detail}")


def keys(value, expected):
    require(isinstance(value, dict) and set(value) == set(expected), "unexpected or missing fields")
    return value


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "duplicate JSON field")
        result[key] = value
    return result


def invalid_number(_):
    raise ValueError("Claude presign evidence: non-integer JSON number")


def document(raw):
    return json.loads(raw, object_pairs_hook=unique, parse_float=invalid_number, parse_constant=invalid_number)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode()


def integer(value, low=0, high=2**64 - 1):
    return type(value) is int and low <= value <= high


def digest(value, length=64):
    require(isinstance(value, str) and re.fullmatch(f"[0-9a-f]{{{length}}}", value)
            and value != "0" * length, "invalid SHA or identity encoding")
    return value


def raw_hex(value, size=32):
    require(isinstance(value, list) and len(value) == size
            and all(integer(byte, 0, 255) for byte in value), "invalid binary digest or run identity")
    return digest(bytes(value).hex(), size * 2)


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def capture_format(acceptance):
    """Select from signed fields only. Explicit nulls and hybrid modes are invalid."""
    require(isinstance(acceptance, dict), "missing Claude acceptance")
    if "delivery" in acceptance:
        require("inherited_fd" not in acceptance and acceptance["delivery"] == SOCKET_V2
                and acceptance.get("version") == SOCKET_VERSION, "invalid Claude socket delivery")
        return FORMAT_V2
    require(integer(acceptance.get("inherited_fd"), 3, 3), "missing Claude FD3 inheritance")
    return FORMAT


def claude_projection_digest(version, runtime_digest, bridge_digest, *, socket_v2=False):
    """Rebuild the fixed Linux FD3 projection independently of the submitted evidence."""
    require(isinstance(version, str) and 0 < len(version.encode()) <= 128
            and not any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in version),
            "invalid projection version")
    raw_hex(runtime_digest)
    raw_hex(bridge_digest)
    command = "/runtime/duduclaw-mcp-bridge"
    timeout_ms = 305_000
    if socket_v2:
        require(version == SOCKET_VERSION and runtime_digest != bridge_digest, "invalid V2 registration")
    config = canonical({"mcpServers": {"duduclaw": {
        "command": command, "args": ["--claude-mcp-socket-v2"] if socket_v2 else [], "timeout": timeout_ms}}})
    # Match RuntimeProjection::digest, including the exact embedded file bytes.
    projection = {
        "domain": "duduclaw-runtime-mcp-projection-v1", "runtime": {"kind": "claude"},
        "version": version, "runtime_digest": runtime_digest, "bridge_digest": bridge_digest,
        "bridge_executable": command, "mcp_fd": 3, "tool_timeout_ms": timeout_ms,
        "files": [{"destination": "RunConfig", "target": "mcp.json", "contents": config.decode()}],
        "arguments": ["--strict-mcp-config", "--mcp-config", "/config/mcp.json"],
    }
    inner = hashlib.sha256(canonical(projection)).digest()
    if socket_v2:
        return list(hashlib.sha256(b"duduclaw-claude-mcp-socket-v2\0" + inner).digest())
    return list(inner)


def verify_claude_projection(acceptance):
    expected = claude_projection_digest(acceptance["version"], acceptance["runtime_digest"],
                                        acceptance["bridge_digest"], socket_v2=capture_format(acceptance) == FORMAT_V2)
    require(raw_hex(acceptance["projection_digest"]) == bytes(expected).hex(),
            "projection differs from the fixed Claude FD3 configuration")


def bounded(path, size):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        before = os.fstat(source.fileno())
        require(stat.S_ISREG(before.st_mode) and before.st_nlink == 1 and 0 < before.st_size <= size,
                f"invalid private file {path.name}")
        data = source.read(size + 1)
        after = os.fstat(source.fileno())
        require(len(data) == before.st_size
                and (before.st_size, before.st_mtime_ns, before.st_ctime_ns)
                == (after.st_size, after.st_mtime_ns, after.st_ctime_ns),
                f"private file changed: {path.name}")
        return data


def read_directory(directory):
    require(directory is not None, "private native replay and transcript are required")
    files = {}
    for name in FILES:
        try:
            files[name] = bounded(directory / name, LIMITS[name])
        except FileNotFoundError as error:
            raise ValueError(f"Claude presign evidence: missing private file {name}") from error
    return files


def component_digests(artifacts):
    return {item["id"]: raw_hex(item["sha256"]) for item in artifacts}


def exchanges(value, nonce):
    require(isinstance(value, list) and len(value) == 4, "expected the four live MCP exchanges")
    results = (
        {"protocolVersion": None, "capabilities": {"tools": {}},
         "serverInfo": {"name": "duduclaw-release-acceptance", "version": "1"}},
        None,
        {"tools": [{"name": TOOL, "description": "Return a release acceptance nonce.",
                    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}]},
        {"isError": False, "content": [{"type": "text", "text": nonce}]},
    )
    for index, (exchange, method, result) in enumerate(zip(value, METHODS, results)):
        keys(exchange, ("query", "response"))
        line = exchange["query"]
        require(isinstance(line, str) and len(line.encode()) <= 16 * 1024, "invalid MCP record size")
        query = document(line)
        expected = {"jsonrpc": "2.0", "method": method}
        if index != 1:
            expected["id"] = index
        if index == 0:
            version = keys(query.get("params") if isinstance(query, dict) else None, ("protocolVersion",))["protocolVersion"]
            require(version in PROTOCOLS, "unsupported MCP protocol")
            expected["params"] = {"protocolVersion": version}
            result["protocolVersion"] = version
        elif index == 3:
            expected["params"] = {"name": TOOL, "arguments": {}}
        response = None if result is None else {"jsonrpc": "2.0", "id": index, "result": result}
        require(canonical(query) == canonical(expected) and canonical(exchange["response"]) == canonical(response),
                "MCP request or response differs from the canonical live exchange")


def inspect(files, arch, artifacts, acceptance, descriptor):
    raw = files[TRANSCRIPT]
    transcript = document(raw)
    selected = capture_format(acceptance)
    v2 = selected == FORMAT_V2
    require(isinstance(transcript, dict) and transcript.get("format") == selected,
            "v1.88.0 requires the private same-run capture format")
    keys(transcript, ("format", "arch", "boot_id", "trampoline", "runtime", "bridge", "projection",
                      "launch", "nonce", "witness", "exchanges", "private") + (("handoff",) if v2 else ()))
    readback = keys(document(files[READBACK]), ("arch", "capture_format", "policy_sha256", "trampoline_sha256",
                    "forwarder_sha256", "acceptance", "external_claude"))
    require(arch in ("x86_64", "aarch64") and transcript["arch"] == readback["arch"] == descriptor["arch"] == arch,
            "architecture differs")
    require(readback["capture_format"] == selected and canonical(readback["acceptance"]) == canonical(acceptance)
            and canonical(readback["external_claude"]) == canonical(descriptor), "native policy replay differs")
    keys(acceptance, (*EXITS, "runtime", "version", "runtime_digest", "bridge_digest", "projection_digest",
                     "launch_policy_digest", "transcript_digest", "delivery" if v2 else "inherited_fd"))
    require(acceptance["runtime"] == {"kind": "claude"} and acceptance["version"] == descriptor["version"]
            and all(integer(acceptance[key], 0, 0) for key in EXITS),
            "invalid policy acceptance fields")
    components = {name: digest(artifacts[name]) for name in COMPONENTS}
    require(raw_hex(readback["policy_sha256"]) == components[COMPONENTS[0]]
            and raw_hex(readback["trampoline_sha256"]) == raw_hex(transcript["trampoline"]) == components[COMPONENTS[1]]
            and raw_hex(transcript["bridge"]) == raw_hex(acceptance["bridge_digest"]) == components[COMPONENTS[2]]
            and raw_hex(readback["forwarder_sha256"]) == components[COMPONENTS[3]], "measured component or policy changed")
    for key, value in (("runtime", "runtime_digest"), ("projection", "projection_digest"), ("launch", "launch_policy_digest")):
        require(raw_hex(transcript[key]) == raw_hex(acceptance[value]), "runtime, projection or launch binding differs")
    require(raw_hex(transcript["runtime"]) == raw_hex(descriptor["sha256"])
            and sha(raw) == raw_hex(acceptance["transcript_digest"]), "runtime or transcript digest differs")
    verify_claude_projection(acceptance)
    nonce = digest(transcript["nonce"], 32)
    boot = transcript["boot_id"]
    require(isinstance(boot, str) and re.fullmatch("[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", boot)
            and boot != "00000000-0000-0000-0000-000000000000",
            "invalid boot identity")
    proof = keys(transcript["private"], ("run", "employee", "uid", "cgroup", "stdin", "stdout", "final_nonce_sha256"))
    run = raw_hex(proof["run"], 16)
    employee = raw_hex(proof["employee"], 16)
    require(integer(proof["uid"], 70000, 99999)
            and raw_hex(proof["final_nonce_sha256"]) == sha(nonce.encode()), "final model nonce or employee UID differs")
    for tag in ("cgroup", "stdin", "stdout"):
        value = proof[tag]
        require(isinstance(value, list) and len(value) == 2 and integer(value[0]) and integer(value[1], 1),
                "invalid cgroup or pipe witness")
    require(proof["stdin"] != proof["stdout"], "stdin and stdout must be distinct")
    witness = keys(transcript["witness"], ("runtime_pid", "bridge_pid", "launcher_pid", "host_socket", "runtime_socket",
                   "runtime_started", "bridge_started", "launcher_started", "cgroup"))
    group = f"duduclaw.slice/duduclaw-employees.slice/duduclaw-employees-{employee}.slice/duduclaw-presign-run-{run}.service"
    pids = [witness[key] for key in ("runtime_pid", "bridge_pid", "launcher_pid")]
    ticks = [witness[key] for key in ("launcher_started", "runtime_started", "bridge_started")]
    require(witness["cgroup"] == group and all(integer(pid, 2, 2**32 - 1) for pid in pids) and len(set(pids)) == 3
            and all(integer(tick, 1) for tick in ticks) and ticks == sorted(ticks)
            and integer(witness["host_socket"], 1) and integer(witness["runtime_socket"], 1)
            and witness["host_socket"] != witness["runtime_socket"], "B2 or socket witness differs")
    if v2:
        handoff = keys(transcript["handoff"], ("status", "bridge_pid", "bridge_ns_pid", "runtime_fd",
                                               "bridge_fd", "socket_inode"))
        require(integer(handoff["bridge_ns_pid"], 2, 4_194_304)
                and integer(handoff["status"], 10, 10)
                and integer(handoff["runtime_fd"], 3, 3) and integer(handoff["bridge_fd"], 3, 3)
                and integer(handoff["bridge_pid"]) and handoff["bridge_pid"] == witness["bridge_pid"]
                and integer(handoff["socket_inode"]) and handoff["socket_inode"] == witness["runtime_socket"],
                "V2 socket handoff differs from the process witness")
    exchanges(transcript["exchanges"], nonce)
    return {"run": run, "employee": employee, "boot_id": boot, "uid": proof["uid"],
            "nonce_sha256": sha(nonce.encode()), "components": components, "runtime_sha256": raw_hex(descriptor["sha256"]),
            "claude_version": descriptor["version"], "transcript_sha256": sha(raw),
            "native_readback_sha256": sha(files[READBACK])} | ({"delivery": SOCKET_V2} if v2 else {})


def validate_observations(observations, measured):
    keys(observations, ("domain", "binding", "authorization", "capture_at", "revocation", "cleanup"))
    binding = {name: measured[name] for name in ("run", "employee", "uid", "boot_id", "nonce_sha256")}
    binding["policy_sha256"] = measured["components"][COMPONENTS[0]]
    require(observations["domain"] == OBSERVATION_DOMAIN
            and canonical(observations["binding"]) == canonical(binding), "observations belong to another run")
    grant = keys(observations["authorization"], ("receipt_sha256", "issued_at", "expires_at"))
    revoked = keys(observations["revocation"], ("receipt_sha256", "observed_at"))
    cleanup = keys(observations["cleanup"], (*CLEANUP, "b2_exit", "receipt_sha256", "observed_at"))
    receipts = [digest(row["receipt_sha256"]) for row in (grant, revoked, cleanup)]
    require(len(set(receipts)) == 3, "distinct authorization, revocation and cleanup observations are required")
    times = (grant["issued_at"], observations["capture_at"], grant["expires_at"], revoked["observed_at"])
    require(all(integer(value, 1) for value in times), "invalid provider lease times")
    issued, capture, expiry, revoked_at = times
    require(issued <= capture < expiry and capture <= revoked_at,
            "provider lease did not cover capture and verified revocation")
    require(all(cleanup[key] is True for key in CLEANUP) and integer(cleanup["b2_exit"], 0, 0)
            and integer(cleanup["observed_at"], revoked_at), "program, network or storage cleanup incomplete")
    return dict(zip(("authorization_sha256", "revocation_sha256", "cleanup_sha256"), receipts))


def prepare_row(files, arch, artifacts, acceptance, descriptor, manifest_sha, tool_sha, observations):
    measured = inspect(files, arch, artifacts, acceptance, descriptor)
    validate_observations(observations, measured)
    return {"manifest_sha256": digest(manifest_sha), "policy_tool_sha256": digest(tool_sha),
            "measurement": measured, "observations": observations}


def check_review(raw, *, version, source_commit, channel, root_pin):
    review = keys(document(raw), ("domain", "version", "source_commit", "channel", "root_sha256", "architectures"))
    require(review["domain"] == DOMAIN and version == review["version"] == "1.88.0"
            and digest(source_commit, 40) == review["source_commit"]
            and channel == review["channel"] and channel in ("stable", "test")
            and digest(root_pin) == review["root_sha256"], "review belongs to another source, release, trust root or lane")
    require(raw == canonical(review), "review was not canonical")
    rows = keys(review["architectures"], ARCHITECTURES)
    verified = []
    for row in rows.values():
        keys(row, ("manifest_sha256", "policy_tool_sha256", "measurement", "observations"))
        digest(row["manifest_sha256"])
        digest(row["policy_tool_sha256"])
        require(isinstance(row["measurement"], dict), "invalid measurement")
        v2 = "delivery" in row["measurement"]
        measured = keys(row["measurement"], ("run", "employee", "uid", "boot_id", "nonce_sha256",
                        "components", "runtime_sha256", "claude_version", "transcript_sha256", "native_readback_sha256")
                        + (("delivery",) if v2 else ()))
        if v2:
            require(measured["delivery"] == SOCKET_V2 and measured["claude_version"] == SOCKET_VERSION,
                    "invalid V2 review")
        verified.append({**measured, **validate_observations(row["observations"], measured)})
    require_distinct_runs(verified)
    require(rows["x86_64"]["manifest_sha256"] != rows["aarch64"]["manifest_sha256"],
            "architectures require distinct target manifests")
    return review


def approve(raw, approved_sha, **expected):
    require(approved_sha is not None, "independently approved presign review SHA-256 is required")
    require(sha(raw) == digest(approved_sha), "presign review differs from independent approval")
    check_review(raw, **expected)
    return Approval(raw, approved_sha)


def read_approval(path, approved_sha, **expected):
    require(path is not None and approved_sha is not None, "independently approved presign review SHA-256 is required")
    return approve(bounded(path, REVIEW_LIMIT), approved_sha, **expected)


def authorize(files, approval, *, arch, artifacts, acceptance, descriptor, manifest_sha, tool_sha=None):
    require(approval is not None, "independently approved presign review SHA-256 is required")
    row = approval.review["architectures"][arch]
    require(digest(manifest_sha) == row["manifest_sha256"], "target manifest differs from the approved review")
    require(tool_sha is None or row["policy_tool_sha256"] == tool_sha, "native verifier binary differs")
    measured = inspect(files, arch, artifacts, acceptance, descriptor)
    require(canonical(row["measurement"]) == canonical(measured), "reviewed capture belongs to another run or build")
    return {**measured, **validate_observations(row["observations"], measured)}


def require_distinct_runs(measurements):
    require(len(measurements) == 2
            and all(len({row[key] for row in measurements}) == 2
                    for key in ("boot_id", "run", "nonce_sha256", "transcript_sha256", "runtime_sha256",
                                "authorization_sha256", "revocation_sha256", "cleanup_sha256"))
            and len({row["claude_version"] for row in measurements}) == 1
            and len({row.get("delivery") for row in measurements}) == 1,
            "architectures require distinct live runs and the same reviewed Claude version and delivery")
