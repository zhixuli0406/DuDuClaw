#!/usr/bin/env python3
"""Build canonical isolation metadata and create detached OpenSSH signatures.

Release/runtime templates name artifacts by id; files in --artifacts-dir have
exactly those names. No private key is generated, copied, or stored by this tool.
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tarfile
import tempfile

NAMESPACES = {
    "root": "duduclaw-root-metadata-v1@dudustudio",
    "release": "duduclaw-release-manifest-v1@dudustudio",
    "runtime": "duduclaw-runtime-manifest-v1@dudustudio",
    "emergency": "duduclaw-emergency-v1@dudustudio",
    "bundle-authorization": "duduclaw-migration-bundle-v1@dudustudio",
}
MAX_METADATA_BYTES = 256 * 1024

guard_spec = importlib.util.spec_from_file_location("release_test_guard",
    Path(__file__).with_name("refuse-test-license-build.py"))
RELEASE_GUARD = importlib.util.module_from_spec(guard_spec)
guard_spec.loader.exec_module(RELEASE_GUARD)
evidence_spec = importlib.util.spec_from_file_location("claude_presign_evidence",
    Path(__file__).with_name("claude_presign_evidence.py"))
CLAUDE_EVIDENCE = importlib.util.module_from_spec(evidence_spec)
evidence_spec.loader.exec_module(CLAUDE_EVIDENCE)


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate metadata key")
        result[key] = value
    return result


def reject_number(value):
    raise ValueError("metadata numbers must be integers")


def canonical_bytes(document):
    return json.dumps(document, sort_keys=True, ensure_ascii=False,
                      separators=(",", ":"), allow_nan=False).encode("utf-8")


def bind_artifacts(document, directory, *, private_test=False):
    artifacts = document.get("artifacts")
    if not isinstance(artifacts, list) or not 1 <= len(artifacts) <= 128:
        raise ValueError("expected 1 to 128 artifacts")
    seen = set()
    targets = set()
    for artifact in artifacts:
        artifact_id = artifact["id"]
        if (not isinstance(artifact_id, str)
                or re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", artifact_id) is None
                or artifact_id in (".", "..") or artifact_id in seen):
            raise ValueError("invalid or duplicate artifact id")
        seen.add(artifact_id)
        target = canonical_bytes(artifact["install_target"])
        if target in targets:
            raise ValueError("duplicate install target")
        targets.add(target)
        mode = artifact["mode"]
        if not isinstance(mode, int) or isinstance(mode, bool) or mode & ~0o755 or not mode & 0o400:
            raise ValueError("invalid artifact mode")
        fd = os.open(directory / artifact_id, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as source:
            before = os.fstat(source.fileno())
            if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_size == 0:
                raise ValueError("artifact must be a nonempty, unlinked regular file")
            if not private_test:
                RELEASE_GUARD.reject_binary_stream(source, artifact_id)
            digest = hashlib.sha256()
            length = 0
            while chunk := source.read(1024 * 1024):
                digest.update(chunk)
                length += len(chunk)
            after = os.fstat(source.fileno())
            if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
                    after.st_size, after.st_mtime_ns, after.st_ctime_ns) or length != before.st_size:
                raise ValueError("artifact changed during hashing")
        artifact["sha256"] = list(digest.digest())
        artifact["size_bytes"] = length


POLICY_DOMAIN_V2 = "duduclaw-isolation-policy-v2"
POLICY_DOMAIN_V4 = "duduclaw-isolation-policy-v4"
HELPER_BINDING_KEYS = {"profile", "slot", "seccomp", "seccomp_digest", "self_only", "memory_bytes", "tasks",
                       "cpu_quota_percent", "open_files", "file_size_bytes", "timeout_ms", "filesystem", "egress"}
HELPER_FS = {"work", "work_recordings", "system_ro"}
PRCTL_SELF_ONLY = {1, 2, 3, 4, 7, 16, 21, 27, 30, 38, 39, 42}
MCP_ACCEPTANCE_DIGESTS = {"runtime_digest", "bridge_digest", "projection_digest", "launch_policy_digest",
                          "transcript_digest"}
MCP_ACCEPTANCE_EXITS = {"initialize_exit", "parent_exec_exit", "mcp_child_exec_exit", "exclusive_config_exit"}
CLAUDE_PLATFORMS = {"x86_64": "linux-x64", "aarch64": "linux-arm64"}
MAX_CLAUDE_BYTES = 512 * 1024 * 1024
FRESH_PROGRAMS = {
    "gateway": "duduclaw", "spawnd": "duduclaw-spawnd", "trampoline": "duduclaw-run",
    "trampoline_selftest": "duduclaw-run-selftest", "isolation_probe": "duduclaw-isolation-probe",
    "egress": "duduclaw-egress", "egress_forwarder": "duduclaw-egress-forwarder",
    "mcp_bridge": "duduclaw-mcp-bridge", "parse_worker": "duduclaw-parse-worker",
    "importer": "duduclaw-import", "migration": "duduclaw-migrate", "update_slot": "duduclaw-updated",
}
FRESH_POLICY = "runtime-isolation-policy-v1"


def _integer(value, low, high):
    return isinstance(value, int) and not isinstance(value, bool) and low <= value <= high


def _digest(value):
    return (isinstance(value, list) and len(value) == 32 and any(value)
            and all(_integer(byte, 0, 255) for byte in value))


def validate_dns_probe_name(name):
    if not isinstance(name, str) or len(name) > 253:
        raise ValueError("invalid signed DNS probe name")
    labels = name.split(".")
    if (len(labels) < 2 or any(re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label) is None
                               for label in labels)
            or labels[-1].isdigit() or name.endswith((".local", ".internal", ".localhost"))):
        raise ValueError("invalid signed DNS probe name")


def validate_external_claude(descriptor, arch, version, sha256):
    if (not isinstance(descriptor, dict)
            or set(descriptor) != {"source_url", "version", "arch", "size_bytes", "sha256"}
            or not isinstance(arch, str) or arch not in CLAUDE_PLATFORMS or descriptor["arch"] != arch
            or descriptor["version"] != version or not isinstance(version, str)
            or re.fullmatch(r"(?:0|[1-9][0-9]{0,9})(?:\.(?:0|[1-9][0-9]{0,9})){2}", version) is None
            or any(int(part) >= 2**32 for part in version.split("."))
            or not _integer(descriptor["size_bytes"], 64, MAX_CLAUDE_BYTES - 1)
            or not _digest(sha256) or not any(sha256) or descriptor["sha256"] != sha256
            or not _digest(descriptor["sha256"])
            or descriptor["source_url"] !=
               f"https://downloads.claude.ai/claude-code-releases/{version}/{CLAUDE_PLATFORMS[arch]}/claude"):
        raise ValueError("invalid official Claude source, version, architecture, size or digest")
    return descriptor


def validate_policy_document(document, *, fresh_arch=None):
    """Offline shape check of the signed isolation policy artifact.

    spawnd re-runs every publication check (HX D8 revision section 2.3) on the
    bytes; this only stops a malformed template before it is bound by the
    release manifest. v2 carries its domain and version in the signed bytes;
    v1 has neither a domain nor a launcher.
    """
    if not isinstance(document, dict) or not _integer(document.get("version"), 1, 4):
        raise ValueError("policy must be an object")
    version = document.get("version")
    if version == 1:
        if set(document) != {"version", "runtimes", "native"}:
            raise ValueError("v1 policy has exactly version/runtimes/native")
    elif version == 2:
        if set(document) != {"domain", "version", "runtimes", "native"} or document["domain"] != POLICY_DOMAIN_V2:
            raise ValueError("v2 policy requires its signed domain")
    elif version == 4:
        keys = {"domain", "version", "runtimes", "native", "dns_probe_name"}
        if (set(document) not in (keys, keys | {"external_claude"}) or document["domain"] != POLICY_DOMAIN_V4):
            raise ValueError("v4 policy requires its signed domain and DNS probe name")
        validate_dns_probe_name(document["dns_probe_name"])
    else:
        raise ValueError("unsupported policy version")
    if fresh_arch is not None and (version != 4 or "external_claude" not in document):
        raise ValueError("fresh protected policy requires the signed external Claude descriptor")
    native = document.get("native")
    if not isinstance(native, list) or not isinstance(document.get("runtimes"), list) \
            or len(native) != len(document["runtimes"]):
        raise ValueError("one native record per runtime")
    if version == 4:
        if len(native) != 1 or not isinstance(native[0], dict) or not isinstance(document["runtimes"][0], dict):
            raise ValueError("v4 policy requires one Claude runtime and native record")
        runtime = document["runtimes"][0]
        executable = runtime.get("executable")
        network = runtime.get("network")
        acceptance = runtime.get("mcp_acceptance")
        if (runtime.get("runtime") != {"kind": "claude"} or runtime.get("mcp") is not True
                or runtime.get("pty_allowed") is not False or "turn_limit" in runtime
                or not isinstance(executable, dict) or executable.get("kind") != "elf"
                or executable.get("entry") != "runtime-vendor-claude"
                or not _digest(runtime.get("profile")) or not _digest(executable.get("digest"))
                or runtime.get("profile") != native[0].get("profile")
                or not isinstance(network, dict) or network.get("kind") != "egress"
                or not isinstance(native[0].get("forwarder"), dict) or native[0].get("vendor_digest") is not None
                or not isinstance(acceptance, dict)):
            raise ValueError("v4 policy requires the accepted native Claude profile")
        v2 = CLAUDE_EVIDENCE.capture_format(acceptance) == CLAUDE_EVIDENCE.FORMAT_V2
        if v2 and "external_claude" not in document:
            raise ValueError("V2 requires the signed external Claude descriptor")
        fields = MCP_ACCEPTANCE_DIGESTS | MCP_ACCEPTANCE_EXITS | {"runtime", "version", "delivery" if v2 else "inherited_fd"}
        if (set(acceptance) != fields
                or acceptance["runtime"] != {"kind": "claude"} or not isinstance(acceptance["version"], str)
                or acceptance["version"] != runtime.get("pinned_version")
                or not all(_integer(acceptance[field], 0, 0) for field in MCP_ACCEPTANCE_EXITS)
                or not all(_digest(acceptance[field]) for field in MCP_ACCEPTANCE_DIGESTS)
                or acceptance["runtime_digest"] != executable["digest"]):
            raise ValueError("invalid Claude MCP acceptance binding")
        if "external_claude" in document:
            descriptor = document["external_claude"]
            arch = fresh_arch if fresh_arch is not None else (
                descriptor.get("arch") if isinstance(descriptor, dict) else None)
            validate_external_claude(descriptor, arch, runtime["pinned_version"], executable["digest"])
            CLAUDE_EVIDENCE.verify_claude_projection(acceptance)
    for record in native:
        launcher = record.get("launcher") if isinstance(record, dict) else None
        if launcher is None:
            continue
        if version != 2:
            raise ValueError("launcher requires policy v2")
        if not isinstance(launcher, dict) or set(launcher) != {"reserve", "helpers", "helper_tmpfs_bytes"}:
            raise ValueError("invalid launcher record")
        if not _integer(launcher["helper_tmpfs_bytes"], 1, record.get("tmpfs_bytes", 0)):
            raise ValueError("helper tmpfs exceeds the parent tmpfs budget")
        helpers = launcher["helpers"]
        if not isinstance(helpers, list) or not 1 <= len(helpers) <= 16:
            raise ValueError("1 to 16 helper bindings")
        profiles = set()
        for binding in helpers:
            if not isinstance(binding, dict) or not set(binding) <= HELPER_BINDING_KEYS \
                    or not (HELPER_BINDING_KEYS - {"self_only"}) <= set(binding):
                raise ValueError("invalid helper binding fields")
            profile = canonical_bytes(binding["profile"])
            if profile in profiles or binding["profile"] == record.get("profile"):
                raise ValueError("duplicate or self helper binding")
            profiles.add(profile)
            recording = binding["slot"] == "recording"
            if binding["slot"] not in ("foreground", "recording") or binding["egress"] is not recording:
                raise ValueError("recording slot iff egress helper")
            grants = binding["filesystem"]
            if not isinstance(grants, list) or not grants or len(set(grants)) != len(grants) \
                    or not set(grants) <= HELPER_FS or ("work" in grants) == recording \
                    or ("work_recordings" in grants) != recording:
                raise ValueError("invalid helper filesystem grants")
            if not _integer(binding["timeout_ms"], 1, 300_000):
                raise ValueError("helper timeout must be 1..300000 ms")
            for key in ("memory_bytes", "tasks", "cpu_quota_percent", "open_files", "file_size_bytes"):
                if not _integer(binding[key], 1, 2 ** 64 - 1):
                    raise ValueError("helper limits must be positive integers")
            for call in binding.get("self_only", []):
                if call == {"kind": "prlimit64_self_only"}:
                    continue
                options = call.get("options") if isinstance(call, dict) and set(call) == {"kind", "options"} \
                    and call.get("kind") == "prctl" else None
                if not isinstance(options, list) or not options or len(set(options)) != len(options) \
                        or not all(_integer(o, 0, 2 ** 32 - 1) and o in PRCTL_SELF_ONLY for o in options):
                    raise ValueError("invalid self-only seccomp exception")
    return document


def fresh_targets(document):
    expected = {name: ({"kind": kind}, 0o755) for kind, name in FRESH_PROGRAMS.items()}
    expected[FRESH_POLICY] = ({"kind": "runtime_entry", "registry_id": "isolation-policy-v1"}, 0o444)
    artifacts = document["artifacts"]
    actual = {artifact["id"]: (artifact["install_target"], artifact["mode"]) for artifact in artifacts}
    if actual != expected or len(artifacts) != len(expected) or document.get("migrations") != []:
        raise ValueError("fresh protected signing accepts only DuDuClaw artifacts and the signed policy")
    return expected


def validate_fresh_artifacts(document, directory):
    expected = fresh_targets(document)
    artifacts = document["artifacts"]
    if {path.name for path in directory.iterdir()} != set(expected):
        raise ValueError("unexpected files in fresh protected signing inputs")
    fd = os.open(directory / FRESH_POLICY, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
            raise ValueError("invalid fresh protected policy file")
        raw = source.read(1024 * 1024 + 1)
    if len(raw) > 1024 * 1024:
        raise ValueError("fresh protected policy exceeds its size limit")
    policy = json.loads(raw, object_pairs_hook=unique_object, parse_float=reject_number, parse_constant=reject_number)
    validate_policy_document(policy, fresh_arch=document["arch"])
    artifact = next(artifact for artifact in artifacts if artifact["id"] == FRESH_POLICY)
    if len(raw) != artifact["size_bytes"] or list(hashlib.sha256(raw).digest()) != artifact["sha256"]:
        raise ValueError("fresh protected policy differs from the target manifest")
    descriptor = policy["external_claude"]
    if any(artifact["sha256"] == descriptor["sha256"] for artifact in artifacts):
        raise ValueError("third-party Claude bytes are forbidden as release artifacts")
    return descriptor


def validate_authorized_bundle(document, path, *, root_pin=None):
    if path.suffix != ".tar":
        raise ValueError("bundle authorization needs the exact protected USTAR")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        before = os.fstat(source.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_size != document["bundle_size"]:
            raise ValueError("bundle bytes differ from the authorization template")
        with tarfile.open(fileobj=source, mode="r:") as archive:
            RELEASE_GUARD.reject_tar(archive, path, tuple(RELEASE_GUARD.markers().values()))
            if CLAUDE_EVIDENCE.required(document.get("version")):
                measured = bundle_capture_inputs(archive, document, root_pin)
            else:
                measured = None
        source.seek(0)
        sha = hashlib.sha256()
        while chunk := source.read(1024 * 1024):
            sha.update(chunk)
        after = os.fstat(source.fileno())
        if (list(sha.digest()) != document["bundle_sha256"]
                or (before.st_mtime_ns, before.st_ctime_ns, before.st_size)
                != (after.st_mtime_ns, after.st_ctime_ns, after.st_size)):
            raise ValueError("bundle bytes differ from the authorization template")
        return measured


def bundle_capture_inputs(archive, authorization, root_pin):
    def member(name, limit):
        entry = archive.getmember(name)
        if not entry.isfile() or not 0 < entry.size <= limit:
            raise ValueError("invalid protected bundle evidence input")
        return archive.extractfile(entry)

    with member("manifest.json", MAX_METADATA_BYTES) as stream:
        manifest_raw = stream.read()
    manifest = CLAUDE_EVIDENCE.document(manifest_raw)
    if canonical_bytes(manifest) != manifest_raw:
        raise ValueError("bundle target manifest must be canonical")
    with member("root.json", MAX_METADATA_BYTES) as stream:
        if CLAUDE_EVIDENCE.sha(stream.read()) != CLAUDE_EVIDENCE.digest(root_pin):
            raise ValueError("bundle root differs from the independently reviewed pin")
    if (any(manifest.get(key) != authorization[key] for key in ("version", "arch", "product"))
            or manifest.get("channel") != "stable"):
        raise ValueError("bundle target differs from its authorization")
    required = fresh_targets(manifest)
    artifacts = manifest["artifacts"]
    inventory = {"root.json", "root.json.signatures.json", "manifest.json", "manifest.json.signatures.json"}
    inventory.update(f"artifacts/{name}" for name in required)
    if set(archive.getnames()) != inventory or len(archive.getnames()) != len(inventory):
        raise ValueError("unexpected or duplicate protected bundle member")
    for item in artifacts:
        name = item["id"]
        with member(f"artifacts/{name}", 512 * 1024 * 1024) as stream:
            observed = hashlib.sha256()
            length = 0
            while chunk := stream.read(1024 * 1024):
                length += len(chunk)
                observed.update(chunk)
        if length != item["size_bytes"] or list(observed.digest()) != item["sha256"]:
            raise ValueError("actual bundle component differs from its target manifest")
    with member(f"artifacts/{FRESH_POLICY}", 1024 * 1024) as stream:
        policy = CLAUDE_EVIDENCE.document(stream.read())
    validate_policy_document(policy, fresh_arch=manifest["arch"])
    if any(item["sha256"] == policy["external_claude"]["sha256"] for item in artifacts):
        raise ValueError("third-party Claude bytes are forbidden as release artifacts")
    return manifest, policy


def authorize_claude_evidence(manifest, policy, files, approval, *, tool_sha=None):
    if not CLAUDE_EVIDENCE.required(manifest["version"]):
        return None
    if files is None or approval is None:
        raise ValueError("Claude presign evidence: independently approved presign review SHA-256 is required")
    if manifest["channel"] != approval.review["channel"]:
        raise ValueError("Claude presign evidence: target manifest belongs to another trust lane")
    return CLAUDE_EVIDENCE.authorize(files, approval, arch=manifest["arch"],
        manifest_sha=CLAUDE_EVIDENCE.sha(canonical_bytes(manifest)),
        artifacts=CLAUDE_EVIDENCE.component_digests(manifest["artifacts"]),
        acceptance=policy["runtimes"][0]["mcp_acceptance"], descriptor=policy["external_claude"], tool_sha=tool_sha)


def cli_presign_approval(args):
    return CLAUDE_EVIDENCE.read_approval(args.claude_presign_review, args.claude_presign_review_sha256,
        version="1.88.0", source_commit=args.source_commit, channel="stable", root_pin=args.protected_root_pin)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kind", choices=NAMESPACES, default="release")
    parser.add_argument("--template", type=Path, required=True)
    parser.add_argument("--artifacts-dir", type=Path)
    parser.add_argument("--bundle", type=Path, help="exact USTAR named by a formal bundle authorization")
    parser.add_argument("--claude-evidence-dir", type=Path, help="private native capture and policy replay")
    parser.add_argument("--claude-presign-review", type=Path)
    parser.add_argument("--claude-presign-review-sha256", help="review digest received independently from the owner")
    parser.add_argument("--protected-root-pin", help="independently reviewed release root for protected evidence")
    parser.add_argument("--source-commit", help="independently reviewed source commit for the protected candidate")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--key", type=Path, action="append", required=True,
                        help="offline signing key; repeat for root threshold signatures")
    parser.add_argument("--ssh-keygen", default="ssh-keygen",
                        help="use Homebrew OpenSSH for FIDO2 support on macOS")
    args = parser.parse_args()
    if (args.bundle is not None) != (args.kind == "bundle-authorization"):
        parser.error("--bundle is required for bundle authorization only")
    raw = args.template.read_bytes()
    if len(raw) > MAX_METADATA_BYTES:
        parser.error("template exceeds metadata limit")
    document = json.loads(raw, object_pairs_hook=unique_object,
                          parse_float=reject_number, parse_constant=reject_number)
    RELEASE_GUARD.check_environment()
    RELEASE_GUARD.release_metadata(document, args.kind)
    if args.kind in ("release", "runtime"):
        if args.artifacts_dir is None:
            parser.error("--artifacts-dir is required for release/runtime metadata")
        bind_artifacts(document, args.artifacts_dir)
        if args.kind == "release" and any(artifact["install_target"].get("kind") in
                {"trampoline_selftest", "isolation_probe"} for artifact in document["artifacts"]):
            validate_fresh_artifacts(document, args.artifacts_dir)
            if CLAUDE_EVIDENCE.required(document["version"]):
                policy_raw = CLAUDE_EVIDENCE.bounded(args.artifacts_dir / FRESH_POLICY, 1024 * 1024)
                if CLAUDE_EVIDENCE.sha(policy_raw) != CLAUDE_EVIDENCE.component_digests(document["artifacts"])[FRESH_POLICY]:
                    raise ValueError("fresh protected policy changed before presign verification")
                policy = CLAUDE_EVIDENCE.document(policy_raw)
                approval = cli_presign_approval(args)
                authorize_claude_evidence(document, policy, CLAUDE_EVIDENCE.read_directory(args.claude_evidence_dir),
                                          approval)
    if not 1 <= len(args.key) <= 6 or len(set(args.key)) != len(args.key):
        parser.error("use 1 to 6 distinct signing keys")
    if args.kind == "bundle-authorization":
        if os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
            parser.error("bundle authorization requires offline root signatures")
        if not 2 <= len(args.key) == len({key.resolve() for key in args.key}) <= 6 or args.artifacts_dir is not None:
            parser.error("bundle authorization requires distinct root keys and no artifact directory")
        if (not isinstance(document, dict) or set(document) != {"schema_version", "product", "version", "arch",
                "bundle_sha256", "bundle_size", "expires_at_unix"} or document["schema_version"] != 1
                or document["product"] != "duduclaw" or document["arch"] not in ("x86_64", "aarch64")
                or not _integer(document["bundle_size"], 1, 2 * 1024 * 1024 * 1024)
                or not _integer(document["expires_at_unix"], 1, 2 ** 64 - 1)
                or not isinstance(document["version"], dict) or set(document["version"]) != {"major", "minor", "patch"}
                or not all(_integer(part, 0, 2 ** 32 - 1) for part in document["version"].values())
                or not isinstance(document["bundle_sha256"], list) or len(document["bundle_sha256"]) != 32
                or not all(_integer(byte, 0, 255) for byte in document["bundle_sha256"])):
            parser.error("invalid bundle authorization template")
        approval = cli_presign_approval(args) if CLAUDE_EVIDENCE.required(document["version"]) else None
        measured = validate_authorized_bundle(document, args.bundle, root_pin=args.protected_root_pin)
        if measured is not None:
            manifest, policy = measured
            authorize_claude_evidence(manifest, policy, CLAUDE_EVIDENCE.read_directory(args.claude_evidence_dir), approval)
    payload = canonical_bytes(document)
    if len(payload) > MAX_METADATA_BYTES:
        parser.error("canonical metadata exceeds limit")
    # No output is published until every signer succeeds. Existing outputs are
    # never overwritten; release operators publish the resulting pair together.
    with tempfile.TemporaryDirectory(prefix="duduclaw-sign-") as temporary:
        stage = Path(temporary) / "metadata.json"
        stage.write_bytes(payload)
        signatures = []
        for key in args.key:
            subprocess.run([args.ssh_keygen, "-Y", "sign", "-f", str(key), "-n",
                            NAMESPACES[args.kind], "-O", "hashalg=sha512", str(stage)], check=True)
            detached = Path(str(stage) + ".sig")
            signatures.append(detached.read_text(encoding="ascii"))
            detached.unlink()
        signature_output = Path(str(args.output) + ".signatures.json")
        if args.output.exists() or signature_output.exists():
            parser.error("output already exists")
        with args.output.open("xb") as output:
            output.write(payload)
        with signature_output.open("x", encoding="ascii") as output:
            json.dump(signatures, output, separators=(",", ":"))
    print(hashlib.sha256(payload).hexdigest())


if __name__ == "__main__":
    main()
