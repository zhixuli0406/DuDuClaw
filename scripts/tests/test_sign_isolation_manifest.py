"""Offline release-tool tests. All private keys live only in temporary folders."""
import importlib.util
import hashlib
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "sign-isolation-manifest.py"
SPEC = importlib.util.spec_from_file_location("sign_isolation", SCRIPT)
SIGN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SIGN)


class ManifestSigningTests(unittest.TestCase):
    def test_canonical_json_and_ambiguous_input(self):
        self.assertEqual(SIGN.canonical_bytes({"z": {"b": 2, "a": "員工"}, "a": 1}),
                         '{"a":1,"z":{"a":"員工","b":2}}'.encode())
        for raw in ['{"a":1,"a":2}', '{"a":1.0}', '{"a":NaN}']:
            with self.assertRaises(ValueError):
                json.loads(raw, object_pairs_hook=SIGN.unique_object,
                           parse_float=SIGN.reject_number, parse_constant=SIGN.reject_number)

    def test_v4_claude_policy_requires_explicit_dns_and_runtime_shape(self):
        acceptance = {field: [1] * 32 for field in SIGN.MCP_ACCEPTANCE_DIGESTS}
        acceptance.update({field: 0 for field in SIGN.MCP_ACCEPTANCE_EXITS})
        acceptance.update(runtime={"kind": "claude"}, version="2.0.0", inherited_fd=3)
        acceptance["projection_digest"] = SIGN.CLAUDE_EVIDENCE.claude_projection_digest(
            "2.0.0", acceptance["runtime_digest"], acceptance["bridge_digest"])
        runtime = {"runtime": {"kind": "claude"}, "mcp": True, "pty_allowed": False, "mcp_acceptance": acceptance,
                   "profile": [1] * 32, "pinned_version": "2.0.0", "network": {"kind": "egress", "profile": [2] * 32},
                   "executable": {"kind": "elf", "entry": "runtime-vendor-claude", "digest": [1] * 32}}
        policy = {"domain": SIGN.POLICY_DOMAIN_V4, "version": 4, "dns_probe_name": "api.example.com",
                  "runtimes": [runtime], "native": [{"profile": runtime["profile"], "forwarder": {}}]}
        SIGN.validate_policy_document(policy)
        for wrong in ("claude", {"kind": "codex"}, {"kind": "claude", "extra": True}):
            for change in ({"runtime": wrong}, {"mcp_acceptance": acceptance | {"runtime": wrong}}):
                with self.subTest(change=change), self.assertRaises(ValueError):
                    SIGN.validate_policy_document(dict(policy, runtimes=[runtime | change]))
        for name in (None, "api.local", "127.0.0.1", "API.example.com", "-api.example.com", "api.example.com."):
            with self.subTest(name=name), self.assertRaises(ValueError):
                SIGN.validate_policy_document(dict(policy, dns_probe_name=name))
        for change in ({"pty_allowed": True}, {"runtime": "open_ai_compat"}, {"mcp_acceptance": None}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                SIGN.validate_policy_document(dict(policy, runtimes=[runtime | change]))
        with self.assertRaisesRegex(ValueError, "signed external Claude descriptor"):
            SIGN.validate_policy_document(policy, fresh_arch="x86_64")
        for arch, platform in SIGN.CLAUDE_PLATFORMS.items():
            url = f"https://downloads.claude.ai/claude-code-releases/2.0.0/{platform}/claude"
            descriptor = {"arch": arch, "version": "2.0.0", "source_url": url,
                          "size_bytes": 100, "sha256": [1] * 32}
            fresh = dict(policy, external_claude=descriptor)
            SIGN.validate_policy_document(fresh, fresh_arch=arch)
            for change in ({"source_url": url.replace("https://", "http://")},
                           {"source_url": url.replace("downloads.claude.ai", "downloads.claude.ai.example.org")},
                           {"source_url": url + "?mirror=1"}, {"source_url": url.replace("/2.0.0/", "/stable/")},
                           {"source_url": url.replace("/2.0.0/", "/2.0.1/")}, {"version": "2.0.1"},
                           {"arch": "aarch64" if arch == "x86_64" else "x86_64"},
                           {"size_bytes": 63}, {"size_bytes": True}, {"size_bytes": SIGN.MAX_CLAUDE_BYTES},
                           {"sha256": [2] * 32}, {"payload": [99]}):
                with self.subTest(arch=arch, change=change), self.assertRaisesRegex(ValueError, "invalid official Claude"):
                    SIGN.validate_policy_document(dict(fresh, external_claude=descriptor | change), fresh_arch=arch)

    def test_artifact_digest_size_and_path_rejection(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            data = b"test artifact"
            (directory / "gateway").write_bytes(data)
            document = {"artifacts": [{"id": "gateway", "mode": 0o755,
                                       "install_target": {"kind": "gateway"}}]}
            SIGN.bind_artifacts(document, directory)
            self.assertEqual(document["artifacts"][0]["sha256"], list(hashlib.sha256(data).digest()))
            self.assertEqual(document["artifacts"][0]["size_bytes"], len(data))
            for artifact_id in ("../gateway", ".", "..", "/gateway", "x" * 129):
                document["artifacts"][0]["id"] = artifact_id
                with self.assertRaises(ValueError):
                    SIGN.bind_artifacts(document, directory)

    def test_formal_metadata_and_external_artifact_boundary_reject_test_lane(self):
        for metadata, kind in [({"schema_version": 2}, "root"), ({"channel": "test"}, "release"),
                               ({"schema_version": 2}, "bundle-authorization")]:
            with self.subTest(kind=kind), self.assertRaisesRegex(ValueError, "TEST trust metadata refused"):
                SIGN.RELEASE_GUARD.release_metadata(metadata, kind)
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            marker = SIGN.RELEASE_GUARD.markers()["TEST_LICENSE_BUILD_MARKER"]
            (directory / "renamed").write_bytes(b"external build" + marker)
            document = {"artifacts": [{"id": "renamed", "mode": 0o755,
                                       "install_target": {"kind": "gateway"}}]}
            with self.assertRaisesRegex(ValueError, "TEST trust build refused"):
                SIGN.bind_artifacts(document, directory)

    def test_formal_authorization_rejects_test_bundle_even_with_matching_digest(self):
        with tempfile.TemporaryDirectory() as temporary:
            bundle = Path(temporary) / "renamed-production.tar"
            for schema in (1, 2):
                metadata = json.dumps({"schema_version": schema}).encode()
                with tarfile.open(bundle, "w", format=tarfile.USTAR_FORMAT) as archive:
                    member = tarfile.TarInfo("root.json")
                    member.size = len(metadata)
                    archive.addfile(member, io.BytesIO(metadata))
                raw = bundle.read_bytes()
                authorization = {"bundle_sha256": list(hashlib.sha256(raw).digest()), "bundle_size": len(raw)}
                if schema == 1:
                    SIGN.validate_authorized_bundle(authorization, bundle)
                else:
                    with self.assertRaisesRegex(ValueError, "TEST trust metadata refused"):
                        SIGN.validate_authorized_bundle(authorization, bundle)

    @unittest.skipUnless(hasattr(__import__("os"), "O_NOFOLLOW"), "requires nofollow open")
    def test_symlink_artifact_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            (directory / "source").write_bytes(b"data")
            (directory / "gateway").symlink_to("source")
            document = {"artifacts": [{"id": "gateway", "mode": 0o755,
                                       "install_target": {"kind": "gateway"}}]}
            with self.assertRaises(OSError):
                SIGN.bind_artifacts(document, directory)

    def test_policy_template_version_domain_and_launcher_shape(self):
        binding = {"profile": [2] * 32, "slot": "foreground", "seccomp": {"allowed_syscalls": [0, 231, 322]},
                   "seccomp_digest": [3] * 32, "memory_bytes": 1, "tasks": 1, "cpu_quota_percent": 1,
                   "open_files": 64, "file_size_bytes": 1, "timeout_ms": 300_000,
                   "filesystem": ["system_ro", "work"], "egress": False,
                   "self_only": [{"kind": "prlimit64_self_only"}, {"kind": "prctl", "options": [1, 4, 38]}]}
        launcher = {"reserve": {"memory_bytes": 1, "tasks": 1, "cpu_quota_percent": 1},
                    "helpers": [binding], "helper_tmpfs_bytes": 4096}
        def policy(version=2, domain=SIGN.POLICY_DOMAIN_V2, launcher=launcher):
            document = {"version": version, "runtimes": [{}],
                        "native": [{"profile": [1] * 32, "tmpfs_bytes": 4096, "launcher": launcher}]}
            if domain is not None:
                document["domain"] = domain
            return document
        SIGN.validate_policy_document(policy())
        SIGN.validate_policy_document(policy(version=1, domain=None, launcher=None))
        bad = [policy(version=1, domain=None), policy(version=1), policy(domain=None),
               policy(domain="duduclaw-isolation-policy-v1"), policy(version=3)]
        for change in [("timeout_ms", 300_001), ("filesystem", ["work", "home"]), ("filesystem", ["work_recordings"]),
                       ("egress", True), ("slot", "background"), ("self_only", [{"kind": "prctl", "options": [22]}]),
                       ("self_only", [{"kind": "prlimit64_any"}]), ("tasks", 0), ("extra", 1)]:
            wide = dict(binding)
            wide[change[0]] = change[1]
            bad.append(policy(launcher=dict(launcher, helpers=[wide])))
        bad.append(policy(launcher=dict(launcher, helpers=[binding] * 17)))
        bad.append(policy(launcher=dict(launcher, helper_tmpfs_bytes=8192)))
        for document in bad:
            with self.assertRaises(ValueError):
                SIGN.validate_policy_document(document)

    @unittest.skipUnless(shutil.which("ssh-keygen"), "requires system OpenSSH")
    def test_real_ssh_keygen_round_trip_and_no_overwrite(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            key = directory / "key"
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
            template = directory / "template.json"
            template.write_text('{"z":2,"a":1}')
            output = directory / "root.json"
            command = [sys.executable, str(SCRIPT), "--kind", "root", "--template", str(template),
                       "--output", str(output), "--key", str(key)]
            subprocess.run(command, check=True, capture_output=True)
            payload = output.read_bytes()
            self.assertEqual(payload, b'{"a":1,"z":2}')
            signatures = json.loads(Path(str(output) + ".signatures.json").read_text())
            detached = directory / "signature"
            detached.write_text(signatures[0])
            allowed = directory / "allowed"
            allowed.write_text("root " + Path(str(key) + ".pub").read_text())
            verification = subprocess.run(["ssh-keygen", "-Y", "verify", "-f", str(allowed),
                "-I", "root", "-n", SIGN.NAMESPACES["root"], "-s", str(detached)],
                input=payload, capture_output=True)
            self.assertEqual(verification.returncode, 0, verification.stderr)
            self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)
            self.assertEqual(output.read_bytes(), payload)


if __name__ == "__main__":
    unittest.main()
