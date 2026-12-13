"""Offline capture and existing SSHSIG trust with disposable fixture keys."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import test_package_linux_release as base


PACKAGE = base.PACKAGE
SIGNER = base.DELIVERY.SIGNER
EVIDENCE = SIGNER.CLAUDE_EVIDENCE
SOURCE = "8" * 40
POLICY_TOOL = "9" * 64
ROOT_DOCUMENT = b'{"schema_version":1}'
PIN = EVIDENCE.sha(ROOT_DOCUMENT)
EXPECTED = {"version": "1.88.0", "source_commit": SOURCE, "channel": "stable", "root_pin": PIN}
PREPARE_TOOL = base.ROOT / "scripts/claude-presign-review.py"
SIGN_TOOL = base.ROOT / "scripts/sign-isolation-manifest.py"
SPEC = importlib.util.spec_from_file_location("prepare_presign", PREPARE_TOOL)
PREPARE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PREPARE)


def digest_bytes(text):
    return list(bytes.fromhex(EVIDENCE.sha(text)))


def fixture(arch, *, version="2.1.346", seed="", socket_v2=False):
    label = (arch + seed).encode()
    run = digest_bytes(b"run" + label)[:16]
    employee = digest_bytes(b"employee" + label)[:16]
    nonce = EVIDENCE.sha(b"nonce" + label)[:32]
    boot = EVIDENCE.sha(b"boot" + label)
    boot = f"{boot[:8]}-{boot[8:12]}-{boot[12:16]}-{boot[16:20]}-{boot[20:32]}"
    vendor = base.claude_fixture(arch)
    runtime = digest_bytes(vendor)
    targets = PACKAGE.INSTALL_BINARIES | PACKAGE.PROTECTED_PROGRAMS | {
        "egress_forwarder": "duduclaw-egress-forwarder", "runtime_entry": PACKAGE.POLICY_ENTRY}
    inputs = {name: label + kind.encode() for kind, name in targets.items()}
    bridge = digest_bytes(inputs["duduclaw-mcp-bridge"])
    trampoline = digest_bytes(inputs["duduclaw-run"])
    responses = [
        {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}},
         "serverInfo": {"name": "duduclaw-release-acceptance", "version": "1"}},
        None,
        {"tools": [{"name": EVIDENCE.TOOL, "description": "Return a release acceptance nonce.",
                    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}]},
        {"isError": False, "content": [{"type": "text", "text": nonce}]},
    ]
    exchanges = []
    for index, method in enumerate(EVIDENCE.METHODS):
        request = {"jsonrpc": "2.0", "method": method}
        if index != 1:
            request["id"] = index
        if index == 0:
            request["params"] = {"protocolVersion": "2025-03-26"}
        if index == 3:
            request["params"] = {"name": EVIDENCE.TOOL, "arguments": {}}
        response = None if index == 1 else {"jsonrpc": "2.0", "id": index, "result": responses[index]}
        exchanges.append({"query": json.dumps(request), "response": response})
    group = (f"duduclaw.slice/duduclaw-employees.slice/duduclaw-employees-{bytes(employee).hex()}.slice/"
             f"duduclaw-presign-run-{bytes(run).hex()}.service")
    transcript = {"format": EVIDENCE.FORMAT, "arch": arch, "boot_id": boot, "trampoline": trampoline,
                  "runtime": runtime, "bridge": bridge, "launch": runtime,
                  "projection": EVIDENCE.claude_projection_digest(version, runtime, bridge),
                  "nonce": nonce, "exchanges": exchanges,
                  "witness": {"runtime_pid": 22, "bridge_pid": 23, "launcher_pid": 21,
                              "runtime_started": 3, "bridge_started": 4, "launcher_started": 2,
                              "host_socket": 10, "runtime_socket": 11, "cgroup": group},
                  "private": {"run": run, "employee": employee, "uid": 70000,
                              "cgroup": [0, 7], "stdin": [1, 8], "stdout": [1, 9],
                              "final_nonce_sha256": digest_bytes(nonce.encode())}}
    if socket_v2:
        transcript["format"] = EVIDENCE.FORMAT_V2
        transcript["projection"] = EVIDENCE.claude_projection_digest(version, runtime, bridge, socket_v2=True)
        transcript["handoff"] = {"status": 10, "bridge_pid": 23, "bridge_ns_pid": 4,
                                 "runtime_fd": 3, "bridge_fd": 3, "socket_inode": 11}
    raw = EVIDENCE.canonical(transcript)
    policy = base.claude_policy_fixture(arch, vendor, version=version, bridge=bridge,
                                         transcript=digest_bytes(raw))
    if socket_v2:
        binding = policy["runtimes"][0]["mcp_acceptance"]
        del binding["inherited_fd"]
        binding.update(delivery=EVIDENCE.SOCKET_V2, projection_digest=transcript["projection"])
    inputs[PACKAGE.POLICY_ENTRY] = EVIDENCE.canonical(policy)
    artifacts = []
    for kind, name in targets.items():
        install = {"kind": kind}
        if kind == "runtime_entry":
            install["registry_id"] = "isolation-policy-v1"
        artifacts.append({"id": name, "size_bytes": len(inputs[name]), "sha256": digest_bytes(inputs[name]),
                          "install_target": install, "mode": 0o444 if kind == "runtime_entry" else 0o755})
    acceptance = policy["runtimes"][0]["mcp_acceptance"]
    descriptor = policy["external_claude"]
    readback = {"arch": arch, "capture_format": transcript["format"], "acceptance": acceptance,
                "external_claude": descriptor, "policy_sha256": digest_bytes(inputs[PACKAGE.POLICY_ENTRY]),
                "trampoline_sha256": trampoline, "forwarder_sha256": digest_bytes(inputs["duduclaw-egress-forwarder"])}
    files = {EVIDENCE.TRANSCRIPT: raw, EVIDENCE.READBACK: EVIDENCE.canonical(readback) + b"\n"}
    measured = EVIDENCE.inspect(files, arch, EVIDENCE.component_digests(artifacts), acceptance, descriptor)
    binding = {name: measured[name] for name in ("run", "employee", "uid", "boot_id", "nonce_sha256")}
    binding["policy_sha256"] = measured["components"][EVIDENCE.COMPONENTS[0]]
    observation = {"domain": EVIDENCE.OBSERVATION_DOMAIN, "binding": binding, "capture_at": 110,
                   "authorization": {"receipt_sha256": EVIDENCE.sha(label + b"grant"), "issued_at": 100, "expires_at": 130},
                   "revocation": {"receipt_sha256": EVIDENCE.sha(label + b"revoke"), "observed_at": 120},
                   "cleanup": dict.fromkeys(EVIDENCE.CLEANUP, True) |
                              {"b2_exit": 0, "receipt_sha256": EVIDENCE.sha(label + b"cleanup"), "observed_at": 125}}
    manifest = {"arch": arch, "os": "linux", "channel": "stable", "product": "duduclaw",
                "version": {"major": 1, "minor": 88, "patch": 0}, "artifacts": artifacts,
                "schema_version": 1, "migrations": [], "serial": 1, "created_at_unix": 1800000000,
                "expires_at_unix": 1900000000, "minimum_version": {"major": 1, "minor": 87, "patch": 0},
                "protocols": dict.fromkeys(("gateway", "spawnd", "trampoline", "egress", "updated",
                                            "mcp_bridge", "parse_worker", "importer"), 1)}
    return manifest, policy, files, inputs, vendor, observation


class ProjectionTests(unittest.TestCase):
    def test_v2_handoff_cannot_be_rebound_or_relabelled(self):
        for arch in EVIDENCE.ARCHITECTURES:
            for field, bad in (("status", 9), ("bridge_pid", 22), ("bridge_ns_pid", 1),
                               ("bridge_ns_pid", 4194305), ("runtime_fd", 4), ("bridge_fd", 0),
                               ("socket_inode", 10), ("extra", True), ("bridge_fd", None),
                               ("handoff", None), ("format", EVIDENCE.FORMAT), ("projection", None),
                               ("capture_format", EVIDENCE.FORMAT)):
                with self.subTest(arch=arch, field=field, bad=bad):
                    manifest, policy, files, _, _, _ = fixture(arch, socket_v2=True)
                    binding = policy["runtimes"][0]["mcp_acceptance"]
                    transcript = EVIDENCE.document(files[EVIDENCE.TRANSCRIPT])
                    readback = EVIDENCE.document(files[EVIDENCE.READBACK])
                    if field == "projection":
                        binding["projection_digest"] = transcript[field] = EVIDENCE.claude_projection_digest(
                            binding["version"], binding["runtime_digest"], binding["bridge_digest"])
                    elif field == "capture_format":
                        readback[field] = bad
                    elif field in ("handoff", "format"):
                        transcript[field] = bad
                    else:
                        transcript["handoff"][field] = bad
                    files[EVIDENCE.TRANSCRIPT] = EVIDENCE.canonical(transcript)
                    binding["transcript_digest"] = digest_bytes(files[EVIDENCE.TRANSCRIPT])
                    readback["acceptance"] = binding
                    readback["policy_sha256"] = digest_bytes(EVIDENCE.canonical(policy))
                    files[EVIDENCE.READBACK] = EVIDENCE.canonical(readback)
                    artifacts = EVIDENCE.component_digests(manifest["artifacts"])
                    artifacts[PACKAGE.POLICY_ENTRY] = EVIDENCE.raw_hex(readback["policy_sha256"])
                    with self.assertRaises(ValueError):
                        EVIDENCE.inspect(files, arch, artifacts, binding, policy["external_claude"])

    def test_v2_policy_never_uses_legacy_inheritance(self):
        for arch in EVIDENCE.ARCHITECTURES:
            _, policy, *_ = fixture(arch, socket_v2=True)
            SIGNER.validate_policy_document(policy, fresh_arch=arch)
            runtime = policy["runtimes"][0]
            binding = runtime["mcp_acceptance"]
            for change in ({"inherited_fd": 3}, {"inherited_fd": None}, {"delivery": None},
                           {"delivery": {"claude_mcp_socket_v2": None}}, {"delivery": "fallback"},
                           {"delivery": True}, {"mcp_child_exec_exit": 1}):
                runtime["mcp_acceptance"] = binding | change
                with self.assertRaises(ValueError):
                    SIGNER.validate_policy_document(policy, fresh_arch=arch)
            runtime["mcp_acceptance"] = binding
            del binding["delivery"]
            with self.assertRaises(ValueError):
                SIGNER.validate_policy_document(policy, fresh_arch=arch)
            binding["inherited_fd"] = 3
            with self.assertRaises(ValueError):
                SIGNER.validate_policy_document(policy, fresh_arch=arch)
            with self.assertRaises(ValueError):
                fixture(arch, version="2.1.345", socket_v2=True)

    def test_matches_rust_projection_vector(self):
        expected = "fcc4123a6b66e3fc7e802df1ff295fba3de3da946dc044d7853e14f35f1b768f"
        actual = EVIDENCE.claude_projection_digest("2.1.346", [1] * 32, [2] * 32)
        self.assertEqual(bytes(actual).hex(), expected)

    def test_consistently_rebound_projection_is_not_an_inheritance_receipt(self):
        for arch in EVIDENCE.ARCHITECTURES:
            manifest, policy, files, _, _, _ = fixture(arch)
            acceptance = policy["runtimes"][0]["mcp_acceptance"]
            runtime, bridge = acceptance["runtime_digest"], acceptance["bridge_digest"]
            for label, substitute in (
                    ("arbitrary", digest_bytes(b"unexpected configuration")),
                    ("another version", EVIDENCE.claude_projection_digest("2.1.345", runtime, bridge)),
                    ("changed runtime", EVIDENCE.claude_projection_digest("2.1.346", [3] * 32, bridge)),
                    ("changed bridge", EVIDENCE.claude_projection_digest("2.1.346", runtime, [4] * 32))):
                with self.subTest(arch=arch, change=label):
                    transcript = EVIDENCE.document(files[EVIDENCE.TRANSCRIPT])
                    transcript["projection"] = acceptance["projection_digest"] = substitute
                    files[EVIDENCE.TRANSCRIPT] = EVIDENCE.canonical(transcript)
                    acceptance["transcript_digest"] = digest_bytes(files[EVIDENCE.TRANSCRIPT])
                    readback = EVIDENCE.document(files[EVIDENCE.READBACK])
                    readback["acceptance"] = acceptance
                    readback["policy_sha256"] = digest_bytes(EVIDENCE.canonical(policy))
                    files[EVIDENCE.READBACK] = EVIDENCE.canonical(readback)
                    artifacts = EVIDENCE.component_digests(manifest["artifacts"])
                    artifacts[PACKAGE.POLICY_ENTRY] = EVIDENCE.raw_hex(readback["policy_sha256"])
                    with self.assertRaisesRegex(ValueError, "fixed Claude FD3"):
                        SIGNER.validate_policy_document(policy, fresh_arch=arch)
                    with self.assertRaisesRegex(ValueError, "fixed Claude FD3"):
                        EVIDENCE.inspect(files, arch, artifacts, acceptance, policy["external_claude"])


class ClaudePresignTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # Both signing fixtures target 1.88 even before the final version bump.
        # Do not replace the script root or the protected-version comparison.
        for module in (PACKAGE, base.DELIVERY.PACKAGE):
            version = patch.object(module, "workspace_version",
                                   return_value={"major": 1, "minor": 88, "patch": 0})
            version.start()
            self.addCleanup(version.stop)
        self.prepared = self.root / "prepared"
        self.observations = self.root / "observations"
        self.observations.mkdir()
        self.rows = {arch: self.stage(arch) for arch in EVIDENCE.ARCHITECTURES}
        self.review_raw = self.proposal()
        self.review = self.root / EVIDENCE.REVIEW_NAME
        self.review.write_bytes(self.review_raw)
        self.approved_sha = EVIDENCE.sha(self.review_raw)

    def test_reject_different_release_workspace(self):
        for module in (PACKAGE, base.DELIVERY.PACKAGE):
            with self.assertRaisesRegex(ValueError, "must match the release source workspace"):
                module.checked_protected_version("1.87.0")

    def stage(self, arch, *, version="2.1.346", seed="", socket_v2=False):
        row = fixture(arch, version=version, seed=seed, socket_v2=socket_v2)
        manifest, _, files, inputs, _, observed = row
        directory = self.prepared / f"protected-linux-{arch}"
        artifacts = directory / "target-artifacts"
        artifacts.mkdir(parents=True, exist_ok=True)
        for name, data in inputs.items():
            (artifacts / name).write_bytes(data)
        for name, data in files.items():
            (directory / name).write_bytes(data)
        (directory / "target-manifest.json").write_bytes(EVIDENCE.canonical(manifest))
        (directory / EVIDENCE.BUILD).write_bytes(EVIDENCE.canonical(
            {"domain": EVIDENCE.BUILD_DOMAIN, "arch": arch, "version": "1.88.0", "source_commit": SOURCE,
             "root_sha256": PIN, "channel": "stable", "policy_tool_sha256": POLICY_TOOL}))
        receipts = self.observations / arch
        receipts.mkdir(exist_ok=True)
        for kind, prefix in (("authorization", b"grant"), ("revocation", b"revoke"), ("cleanup", b"cleanup")):
            (receipts / f"{kind}.receipt").write_bytes((arch + seed).encode() + prefix)
        (self.observations / f"{arch}.json").write_bytes(EVIDENCE.canonical(observed))
        return row

    def proposal(self):
        return PREPARE.prepare(self.prepared, self.observations, **EXPECTED)

    def approved(self):
        return EVIDENCE.approve(self.review_raw, self.approved_sha, **EXPECTED)

    def authorize(self, arch="x86_64", *, approval=None, tool=POLICY_TOOL):
        manifest, policy, files, *_ = self.rows[arch]
        return SIGNER.authorize_claude_evidence(manifest, policy, files, approval, tool_sha=tool)

    def observation_failure(self, change, reason):
        path = self.observations / "x86_64.json"
        value = EVIDENCE.document(path.read_bytes())
        change(value)
        path.write_bytes(EVIDENCE.canonical(value))
        with self.assertRaisesRegex(ValueError, reason):
            self.proposal()

    def test_proposal_is_not_approved_without_independent_digest(self):
        with self.assertRaisesRegex(ValueError, "independently approved presign"):
            self.authorize()
        with self.assertRaisesRegex(ValueError, "independently approved presign"):
            EVIDENCE.approve(self.review_raw, None, **EXPECTED)
        with self.assertRaisesRegex(ValueError, "differs from independent approval"):
            EVIDENCE.approve(self.review_raw, "1" * 64, **EXPECTED)

    def test_command_prepare_writes_unapproved_bytes_and_check_requires_separate_digest(self):
        out = self.root / "proposal.json"
        args = ["--prepared", str(self.prepared), "--observations", str(self.observations),
                "--source-commit", SOURCE, "--root-pin", PIN, "--version", "1.88.0",
                "--channel", "stable", "--review", str(out)]
        proposed = subprocess.run([sys.executable, str(PREPARE_TOOL), "prepare", *args], capture_output=True)
        self.assertEqual(proposed.returncode, 0, proposed.stderr)
        self.assertIn(b"UNAPPROVED", proposed.stdout)
        self.assertEqual(out.read_bytes(), self.review_raw)
        self.assertEqual(out.stat().st_mode & 0o777, 0o600)
        missing = subprocess.run([sys.executable, str(PREPARE_TOOL), "check", *args], capture_output=True)
        self.assertNotEqual(missing.returncode, 0)
        checked = subprocess.run([sys.executable, str(PREPARE_TOOL), "check", *args,
                                  "--review-sha256", self.approved_sha], capture_output=True)
        self.assertEqual(checked.returncode, 0, checked.stderr)
        changed = subprocess.run([sys.executable, str(PREPARE_TOOL), "prepare", *args], capture_output=True)
        self.assertNotEqual(changed.returncode, 0)
        self.assertEqual(out.read_bytes(), self.review_raw)

    def test_approved_same_run_and_wrong_native_policy_tool(self):
        approval = self.approved()
        self.assertEqual(self.authorize(approval=approval)["claude_version"], "2.1.346")
        with self.assertRaisesRegex(ValueError, "native verifier binary differs"):
            self.authorize(approval=approval, tool="1" * 64)

    def test_review_binds_source_root_and_trust_lane(self):
        for field, value in (("source_commit", "a" * 40), ("root_pin", "1" * 64), ("channel", "test")):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "another source, release, trust root or lane"):
                EVIDENCE.approve(self.review_raw, self.approved_sha, **(EXPECTED | {field: value}))

    def test_changed_review_rejected_even_if_observations_are_structurally_valid(self):
        path = self.observations / "x86_64.json"
        observation = EVIDENCE.document(path.read_bytes())
        observation["revocation"]["observed_at"] += 1
        path.write_bytes(EVIDENCE.canonical(observation))
        alternate = self.proposal()
        with self.assertRaisesRegex(ValueError, "differs from independent approval"):
            EVIDENCE.approve(alternate, self.approved_sha, **EXPECTED)

    def test_wrong_arch_review_row_and_cross_run_receipt(self):
        approved = self.approved()
        manifest, policy, _, *_ = self.rows["x86_64"]
        other_files = self.rows["aarch64"][2]
        with self.assertRaisesRegex(ValueError, "architecture differs"):
            SIGNER.authorize_claude_evidence(manifest, policy, other_files, approved)
        foreign = fixture("x86_64", seed="other session")[-1]
        self.observation_failure(lambda row: row.update(binding=foreign["binding"]), "another run")

    def test_modified_exact_target_manifest_and_staged_artifact(self):
        approved = self.approved()
        self.rows["x86_64"][0]["serial"] += 1
        with self.assertRaisesRegex(ValueError, "target manifest differs"):
            self.authorize(approval=approved)
        (self.prepared / "protected-linux-x86_64/target-artifacts/duduclaw-run").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "manifest or artifacts differ"):
            self.proposal()

    def test_old_format_is_not_admissible(self):
        files = self.rows["x86_64"][2]
        transcript = EVIDENCE.document(files[EVIDENCE.TRANSCRIPT])
        transcript["format"] = "duduclaw-claude-mcp-v1"
        del transcript["private"]
        files[EVIDENCE.TRANSCRIPT] = EVIDENCE.canonical(transcript)
        with self.assertRaisesRegex(ValueError, "requires the private same-run capture format"):
            self.authorize(approval=self.approved())

    def test_missing_credential_proof(self):
        self.observation_failure(lambda value: value["authorization"].pop("issued_at"), "unexpected or missing fields")
        receipt = self.observations / "x86_64/authorization.receipt"
        receipt.unlink()
        with self.assertRaises(FileNotFoundError):
            self.proposal()

    def test_edited_observation_receipt_rejected_before_review(self):
        (self.observations / "x86_64/cleanup.receipt").write_bytes(b"another or stale cleanup report")
        with self.assertRaisesRegex(ValueError, "cleanup receipt differs"):
            self.proposal()

    def test_invalid_revocation_order(self):
        self.observation_failure(lambda value: value["revocation"].update(observed_at=109), "verified revocation")

    def test_incomplete_cleanup(self):
        self.observation_failure(lambda value: value["cleanup"].update(cgroup_empty=False), "cleanup incomplete")

    def test_inconsistent_dual_arch_approval(self):
        self.stage("aarch64", version="2.1.345")
        with self.assertRaisesRegex(ValueError, "same reviewed Claude version"):
            self.proposal()
        self.stage("aarch64")
        grant = self.rows["x86_64"][-1]["authorization"]["receipt_sha256"]
        (self.observations / "aarch64/authorization.receipt").write_bytes(b"x86_64grant")
        path = self.observations / "aarch64.json"
        observed = EVIDENCE.document(path.read_bytes())
        observed["authorization"]["receipt_sha256"] = grant
        path.write_bytes(EVIDENCE.canonical(observed))
        with self.assertRaisesRegex(ValueError, "distinct live runs"):
            self.proposal()

    def test_v2_signatures_and_handoff_require_same_protocol_on_both_targets(self):
        self.rows["aarch64"] = self.stage("aarch64", socket_v2=True)
        with self.assertRaisesRegex(ValueError, "same reviewed Claude"):
            self.proposal()
        self.rows["x86_64"] = self.stage("x86_64", socket_v2=True)
        self.review_raw = self.proposal()
        self.review.write_bytes(self.review_raw)
        self.approved_sha = EVIDENCE.sha(self.review_raw)
        for arch in EVIDENCE.ARCHITECTURES:
            row = self.authorize(arch, approval=self.approved())
            self.assertEqual(row["delivery"], EVIDENCE.SOCKET_V2)
        self.exercise_signatures()
        for arch in EVIDENCE.ARCHITECTURES:
            self.exercise_handoff(arch)

    def signer_arguments(self, arch):
        return ["--source-commit", SOURCE, "--protected-root-pin", PIN,
                "--claude-evidence-dir", str(self.prepared / f"protected-linux-{arch}"),
                "--claude-presign-review", str(self.review), "--claude-presign-review-sha256", self.approved_sha]

    def test_actual_existing_target_and_root_signatures_and_dual_arch_tar_inventory(self):
        self.exercise_signatures()

    def exercise_signatures(self):
        keys = {}
        for role in ("target", "root-one", "root-two"):
            key = self.root / role
            subprocess.run(["/usr/bin/ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
            keys[role] = key
        for target, (arch, _) in PACKAGE.TARGETS.items():
            with self.subTest(arch=arch):
                self.exercise_signed_candidate(arch, target, keys)

    def exercise_signed_candidate(self, arch, target, keys):
        manifest, _, files, binaries, vendor, _ = self.rows[arch]
        directory = self.prepared / f"protected-linux-{arch}"
        inbox = self.root / arch
        inbox.mkdir()
        target_output = inbox / "manifest.json"
        args = [sys.executable, str(SIGN_TOOL), "--kind", "release",
                "--template", str(directory / "target-manifest.json"), "--artifacts-dir", str(directory / "target-artifacts"),
                "--key", str(keys["target"]), "--output", str(target_output), *self.signer_arguments(arch)]
        denied = subprocess.run(args[:-2], capture_output=True)
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn(b"independently approved presign", denied.stderr)
        wrong = subprocess.run([*args[:-2], "--claude-presign-review-sha256", "1" * 64], capture_output=True)
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn(b"differs from independent approval", wrong.stderr)
        self.assertFalse(target_output.exists())
        success = subprocess.run(args, capture_output=True)
        self.assertEqual(success.returncode, 0, success.stderr)
        self.verify_signature(target_output, "target", keys["target"], "release", 0, True)
        self.verify_signature(target_output, "root-one", keys["root-one"], "release", 0, False)
        self.verify_signature(target_output, "target", keys["target"], "bundle-authorization", 0, False)
        self.verify_signature(target_output, "target", keys["target"], "release", 0, False,
                              payload=target_output.read_bytes() + b" ")
        artifacts = inbox / "artifacts"
        artifacts.mkdir()
        for name, data in binaries.items():
            (artifacts / name).write_bytes(data)
        (inbox / "root.json").write_bytes(ROOT_DOCUMENT)
        (inbox / "root.json.signatures.json").write_bytes(b'["fixture root, not bootstrap verification"]')
        with self.assertRaisesRegex(ValueError, "independently approved presign"):
            PACKAGE.protected_inbox_tar(inbox, inbox, target, PIN, manifest)
        bundle = PACKAGE.protected_inbox_tar(inbox, inbox, target, PIN, manifest,
                                              presign=(files, self.approved(), POLICY_TOOL))
        with tarfile.open(bundle) as archive:
            self.assertEqual(set(archive.getnames()), set(PACKAGE.BUNDLE_METADATA) |
                             {f"artifacts/{name}" for name in binaries})
            for entry in archive:
                data = archive.extractfile(entry).read()
                self.assertNotIn(vendor, data)
                self.assertNotIn(self.review_raw, data)
                self.assertNotIn(files[EVIDENCE.TRANSCRIPT], data)
        authorization = PACKAGE.write_authorization_template(bundle, manifest, {"expires_at_unix": 1900000000}, 1850000000)
        output = inbox / "authorization.json"
        signing = [sys.executable, str(SIGN_TOOL), "--kind", "bundle-authorization",
                   "--template", str(authorization), "--bundle", str(bundle), "--output", str(output),
                   "--key", str(keys["root-one"]), "--key", str(keys["root-two"]), *self.signer_arguments(arch)]
        wrong_source = SIGNER.CLAUDE_EVIDENCE.document(authorization.read_bytes())
        wrong_source["arch"] = "aarch64" if arch == "x86_64" else "x86_64"
        incorrect_auth = inbox / "wrong-authorization.json"
        incorrect_auth.write_bytes(EVIDENCE.canonical(wrong_source))
        bad_args = list(signing)
        bad_args[bad_args.index("--template") + 1] = str(incorrect_auth)
        rejected = subprocess.run(bad_args, capture_output=True)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn(b"target differs from its authorization", rejected.stderr)
        signed = subprocess.run(signing, capture_output=True)
        self.assertEqual(signed.returncode, 0, signed.stderr)
        self.verify_signature(output, "root-one", keys["root-one"], "bundle-authorization", 0, True)
        self.verify_signature(output, "root-two", keys["root-two"], "bundle-authorization", 1, True)
        self.verify_signature(output, "target", keys["target"], "bundle-authorization", 0, False)

    def verify_signature(self, path, principal, key, role, index, accepted, *, payload=None):
        signatures = json.loads(Path(str(path) + ".signatures.json").read_bytes())
        with tempfile.TemporaryDirectory(dir=self.root) as temporary:
            scratch = Path(temporary)
            detached = scratch / "signature"
            detached.write_text(signatures[index])
            allowed = scratch / "allowed"
            allowed.write_text(f"{principal} " + Path(f"{key}.pub").read_text())
            result = subprocess.run(["/usr/bin/ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", principal,
                                     "-n", SIGNER.NAMESPACES[role], "-s", str(detached)],
                                    input=path.read_bytes() if payload is None else payload, capture_output=True)
        self.assertEqual(result.returncode == 0, accepted, result.stderr)

    def test_handoff_rechecks_same_preapproved_signed_generation(self):
        self.exercise_handoff("x86_64")

    def exercise_handoff(self, arch):
        delivery = base.DELIVERY
        version = EXPECTED["version"]
        manifest, policy, files, *_ = self.rows[arch]
        names = delivery.public_names(arch, version)
        bootstrap, _, bundle, *_ = names
        generation = EVIDENCE.sha(EVIDENCE.canonical(manifest))
        digests = dict.fromkeys(names, "4" * 64) | {bundle: "5" * 64,
                   EVIDENCE.TRANSCRIPT: EVIDENCE.sha(files[EVIDENCE.TRANSCRIPT])}
        row = {"files": digests, "generation_sha256": generation}
        descriptor = policy["external_claude"]
        capture = policy["runtimes"][0]["mcp_acceptance"]
        verified = {"schema_version": 1, "arch": arch, "version": version, "root_sha256": PIN,
                    "bundle_sha256": digests[bundle], "generation_sha256": generation,
                    "artifacts": EVIDENCE.component_digests(manifest["artifacts"]),
                    "claude_acceptance": capture, "external_claude": descriptor}
        for name, data in files.items():
            (self.root / name).write_bytes(data)
        for name in (bootstrap, bundle):
            (self.root / f"{name}.sha256").write_text(f"{digests[name]}  {name}\n")
        (self.root / "postsign-acceptance.json").write_bytes(EVIDENCE.canonical(
            {"schema_version": 1, "os": "linux", "native_arch": arch, "version": version,
             "source_commit": SOURCE, "bootstrap_sha256": digests[bootstrap], "bundle_sha256": digests[bundle],
             "generation_sha256": generation, "checks": dict.fromkeys(delivery.CHECKS, "passed")}))
        (self.root / "bootstrap-verify.log").write_text(f"bundle sha256 {digests[bundle]}\ngeneration sha256 {generation}\n")
        (self.root / "service-readiness.log").write_text(
            f"registered Claude {descriptor['version']} {EVIDENCE.raw_hex(descriptor['sha256'])} generation {generation}\n")
        args = (self.root, arch, version, SOURCE, PIN, row, verified)
        with self.assertRaisesRegex(ValueError, "independently approved presign"):
            delivery.check_evidence(*args)
        _, _, measured = delivery.check_evidence(*args, presign=self.approved())
        self.assertEqual(measured["claude_version"], descriptor["version"])
        changed = self.approved().review
        changed["architectures"][arch]["manifest_sha256"] = "a" * 64
        raw = EVIDENCE.canonical(changed)
        presign = EVIDENCE.approve(raw, EVIDENCE.sha(raw), **EXPECTED)
        with self.assertRaisesRegex(ValueError, "target manifest differs"):
            delivery.check_evidence(*args, presign=presign)

    def test_final_approval_cannot_reference_another_presign_review(self):
        delivery = base.DELIVERY
        rows = {}
        for arch in EVIDENCE.ARCHITECTURES:
            names = (*delivery.public_names(arch, "1.88.0"), *delivery.PRIVATE_EVIDENCE)
            rows[arch] = {"generation_sha256": EVIDENCE.sha(arch.encode()), "files": dict.fromkeys(names, "2" * 64)}
        final = self.root / "release-review.json"
        final.write_bytes(EVIDENCE.canonical({"schema_version": 1, "version": "1.88.0", "source_commit": SOURCE,
            "root_sha256": PIN, "verifier_sha256": "3" * 64, "claude_presign_review_sha256": "4" * 64,
            "architectures": rows}))
        with self.assertRaisesRegex(ValueError, "final review differs from independent presign approval"):
            delivery.handoff(self.prepared, final, EVIDENCE.sha(final.read_bytes()), self.root / "verifier",
                             "1.88.0", SOURCE, PIN, self.root / "handoff", presign_path=self.review,
                             presign_sha256=self.approved_sha)


if __name__ == "__main__":
    unittest.main()
