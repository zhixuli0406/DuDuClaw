"""Exercise release staging, legacy size boundaries and offline signing locally."""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/package-linux-release.py"
SPEC = importlib.util.spec_from_file_location("linux_release", SCRIPT)
PACKAGE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PACKAGE)
NOTICE_SPEC = importlib.util.spec_from_file_location("linux_vendor_notices", ROOT / "scripts/linux_vendor_notices.py")
NOTICES = importlib.util.module_from_spec(NOTICE_SPEC)
NOTICE_SPEC.loader.exec_module(NOTICES)
DELIVERY_SPEC = importlib.util.spec_from_file_location("protected_linux_delivery", ROOT / "scripts/protected_linux_delivery.py")
DELIVERY = importlib.util.module_from_spec(DELIVERY_SPEC)
DELIVERY_SPEC.loader.exec_module(DELIVERY)
TARGET = "x86_64-unknown-linux-gnu"
LEGACY_VERSION = {"major": 1, "minor": 87, "patch": 0}


def claude_fixture(arch):
    header = bytearray(64)
    header[:7] = bytes.fromhex("7f454c46020101")
    header[16:18] = (3).to_bytes(2, "little")
    header[18:20] = PACKAGE.ELF_MACHINE[arch].to_bytes(2, "little")
    header[20:24] = (1).to_bytes(4, "little")
    header[52:54] = (64).to_bytes(2, "little")
    return bytes(header) + f"{arch} private vendor ELF fixture only".encode()


def claude_policy_fixture(arch, vendor, *, version="2.0.0", bridge=None, transcript=None):
    digest = list(hashlib.sha256(vendor).digest())
    acceptance = {name: digest for name in DELIVERY.SIGNER.MCP_ACCEPTANCE_DIGESTS}
    acceptance.update({name: 0 for name in DELIVERY.SIGNER.MCP_ACCEPTANCE_EXITS})
    acceptance.update(runtime={"kind": "claude"}, version=version, inherited_fd=3)
    if bridge is not None:
        acceptance["bridge_digest"] = bridge
    if transcript is not None:
        acceptance["transcript_digest"] = transcript
    acceptance["projection_digest"] = DELIVERY.SIGNER.CLAUDE_EVIDENCE.claude_projection_digest(
        version, digest, acceptance["bridge_digest"])
    platform = DELIVERY.SIGNER.CLAUDE_PLATFORMS[arch]
    external = {"version": version, "arch": arch, "size_bytes": len(vendor), "sha256": digest,
                "source_url": f"https://downloads.claude.ai/claude-code-releases/{version}/{platform}/claude"}
    runtime = {"runtime": {"kind": "claude"}, "mcp": True, "pty_allowed": False,
               "pinned_version": version, "mcp_acceptance": acceptance,
               "profile": digest, "network": {"kind": "egress"},
               "executable": {"kind": "elf", "entry": "runtime-vendor-claude", "digest": digest}}
    return {"domain": DELIVERY.SIGNER.POLICY_DOMAIN_V4, "version": 4, "dns_probe_name": "example.org",
            "external_claude": external, "runtimes": [runtime], "native": [{"profile": digest, "forwarder": {}}]}


class LinuxReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.binaries = self.root / "bin"
        self.binaries.mkdir()
        for name in PACKAGE.BIN_PACKAGES:
            binary = self.binaries / name
            binary.write_bytes(b"\x7fELF\x00GLIBC_2.17\x00" + name.encode())
            binary.chmod(0o755)
        self.python = self.root / "python"
        self.python.mkdir()
        (self.python / "example.py").write_text("print('fixture')\n")
        self.output = self.root / "out"

    def package(self, target=TARGET):
        return PACKAGE.create_archive(self.binaries, self.python, target, self.output)

    def test_both_archives_have_every_binary_regular_executable_and_sdk(self):
        for target in PACKAGE.TARGETS:
            archive = self.package(target)
            with tarfile.open(archive) as bundle:
                for name in [*PACKAGE.BIN_PACKAGES, *PACKAGE.ARCHIVE_ALIASES]:
                    entry = bundle.getmember(name)
                    self.assertTrue(entry.isfile(), name)
                    self.assertEqual(entry.mode, 0o755)
                    source = PACKAGE.ARCHIVE_ALIASES.get(name, name)
                    self.assertEqual(bundle.extractfile(entry).read(), (self.binaries / source).read_bytes())
                self.assertIn("python/example.py", bundle.getnames())
                prefix = str(NOTICES.DESTINATION) + "/"
                self.assertEqual({name for name in bundle.getnames() if name.startswith(prefix)},
                                 {prefix + name for name in NOTICES.FILES})
                for name, data in NOTICES.source_notices().items():
                    member = bundle.getmember(prefix + name)
                    self.assertTrue(member.isfile())
                    self.assertEqual(bundle.extractfile(member).read(), data)
                self.assertFalse(any("fixture" in name for name in bundle.getnames()))
            NOTICES.verify_archive(archive)
            self.assertEqual(Path(str(archive) + ".sha256").read_text(),
                             f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n")

    def test_vendor_notice_guard_refuses_missing_duplicate_and_changed_members(self):
        notices = NOTICES.source_notices()
        first = NOTICES.FILES[0]
        for reason in ("missing", "duplicate", "changed"):
            with self.subTest(reason=reason):
                archive = self.root / f"{reason}.tar.gz"
                with tarfile.open(archive, "w:gz") as bundle:
                    NOTICES.add_to_archive(bundle, {
                        name: data + b" " if name == first and reason == "changed" else data
                        for name, data in notices.items() if name != first or reason != "missing"
                    })
                    if reason == "duplicate":
                        NOTICES.add_to_archive(bundle, {first: notices[first]})
                with self.assertRaises(ValueError):
                    NOTICES.verify_archive(archive)

    def test_release_archive_refuses_external_prebuilt_test_gateway(self):
        gateway = self.binaries / "duduclaw"
        marker = DELIVERY.SIGNER.RELEASE_GUARD.markers()["TEST_LICENSE_BUILD_MARKER"]
        gateway.write_bytes(gateway.read_bytes() + marker)
        with self.assertRaisesRegex(ValueError, "TEST trust build refused"):
            self.package()
        self.assertFalse((self.output / "duduclaw-linux-x64.tar.gz").exists())

    @patch.object(PACKAGE, "workspace_version", return_value=LEGACY_VERSION)
    def test_protected_bundle_binds_exact_architecture_and_signed_members(self, _version):
        for target, (arch, _) in PACKAGE.TARGETS.items():
            with self.subTest(arch=arch):
                inbox = self.root / arch
                (inbox / "artifacts").mkdir(parents=True)
                names = PACKAGE.INSTALL_BINARIES | PACKAGE.PROTECTED_PROGRAMS
                names = names | {"egress_forwarder": "duduclaw-egress-forwarder"}
                artifacts = [{"id": name, "mode": 0o755, "install_target": {"kind": kind}}
                             for kind, name in names.items()]
                for registry in sorted(PACKAGE.PROTECTED_RUNTIME_IDS):
                    artifacts.append({"id": "runtime-" + registry,
                                      "mode": 0o444 if registry == "isolation-policy-v1" else 0o755,
                                      "install_target": {"kind": "runtime_entry", "registry_id": registry}})
                for entry in artifacts:
                    data = f"{arch}:{entry['id']}".encode()
                    if entry["id"] == PACKAGE.POLICY_ENTRY:
                        data = json.dumps(claude_policy_fixture(arch, claude_fixture(arch))).encode()
                    (inbox / "artifacts" / entry["id"]).write_bytes(data)
                    entry.update(sha256=list(hashlib.sha256(data).digest()), size_bytes=len(data))
                manifest = {"arch": arch, "version": PACKAGE.workspace_version(), "artifacts": artifacts,
                            "migrations": [], "created_at_unix": 10, "expires_at_unix": 90}
                PACKAGE.protected_targets(manifest)
                with self.assertRaises(ValueError):
                    PACKAGE.protected_targets(dict(manifest, artifacts=artifacts[:-1]))
                for name in PACKAGE.BUNDLE_METADATA:
                    (inbox / name).write_bytes(b"fixture")
                (inbox / "root.json").write_text('{"schema_version":1}')
                (inbox / "manifest.json").write_text(json.dumps(manifest))
                pin = PACKAGE.sha256(inbox / "root.json")
                candidate = PACKAGE.protected_inbox_tar(inbox, self.root, target, pin, manifest)
                with tarfile.open(candidate, "r:") as bundle:
                    self.assertEqual(bundle.getnames(), list(PACKAGE.BUNDLE_METADATA)
                                     + ["artifacts/" + entry["id"] for entry in artifacts])
                    self.assertTrue(all(entry.isreg() and entry.mode == 0o600 for entry in bundle))
                    for member in bundle:
                        self.assertNotIn(claude_fixture(arch), bundle.extractfile(member).read())
                    policy_data = json.load(bundle.extractfile("artifacts/" + PACKAGE.POLICY_ENTRY))
                    self.assertEqual(policy_data["external_claude"]["arch"], arch)
                for unexpected in ("runtime-vendor-claude", "renamed-helper"):
                    extra = inbox / "artifacts" / unexpected
                    extra.write_bytes(claude_fixture(arch))
                    with self.assertRaisesRegex(ValueError, "unexpected files"):
                        PACKAGE.protected_inbox_tar(inbox, self.root, target, pin, manifest)
                    extra.unlink()
                authorization = PACKAGE.write_authorization_template(candidate, manifest, {"expires_at_unix": 80}, 70)
                document = json.loads(authorization.read_bytes())
                self.assertEqual(document["arch"], arch)
                self.assertEqual(document["bundle_sha256"], list(bytes.fromhex(PACKAGE.sha256(candidate))))
                self.assertEqual(document["bundle_size"], candidate.stat().st_size)
                with self.assertRaises(ValueError):
                    PACKAGE.write_authorization_template(candidate, manifest, {"expires_at_unix": 80}, 81)
                other = next(key for key in PACKAGE.TARGETS if key != target)
                with self.assertRaises(ValueError):
                    PACKAGE.protected_inbox_tar(inbox, self.root, other, pin, manifest)
                test_manifest = dict(manifest, channel="test")
                (inbox / "manifest.json").write_text(json.dumps(test_manifest))
                (inbox / "root.json").write_text('{"schema_version":2,"expires_at_unix":80}')
                test_pin = PACKAGE.sha256(inbox / "root.json")
                with self.assertRaisesRegex(ValueError, "TEST trust metadata refused"):
                    PACKAGE.protected_inbox_tar(inbox, self.root, target, test_pin, test_manifest)
                test_bundle = PACKAGE.protected_inbox_tar(inbox, self.root, target, test_pin, test_manifest, private_test=True)
                self.assertTrue(test_bundle.name.endswith("-TEST.tar"))
                with self.assertRaisesRegex(ValueError, "TEST trust metadata refused"):
                    DELIVERY.SIGNER.RELEASE_GUARD.reject_paths([test_bundle])
                test_auth = PACKAGE.write_authorization_template(test_bundle, test_manifest,
                    {"schema_version": 2, "expires_at_unix": 80}, 70)
                self.assertEqual(json.loads(test_auth.read_text())["schema_version"], 2)

    def test_protected_build_selects_acceptance_tools_for_both_architectures(self):
        for target in PACKAGE.TARGETS:
            with self.subTest(target=target):
                ordinary = PACKAGE.build_command(target, "cargo")
                protected = PACKAGE.build_command(target, "cargo", protected=True)
                for name in (PACKAGE.BOOTSTRAP, PACKAGE.POLICY_TOOL, PACKAGE.DELIVERY_VERIFIER,
                             *PACKAGE.PROTECTED_PROGRAMS.values()):
                    self.assertNotIn(name, ordinary)
                    self.assertIn(name, protected)
                self.assertIn("duduclaw-spawnd/policy-tool", protected)
        for pin in ("", "0" * 64, "A" * 64):
            with self.assertRaises(ValueError):
                PACKAGE.validate_pin(pin)

    def test_missing_component_refused_before_archive_output(self):
        for name in PACKAGE.BIN_PACKAGES:
            with self.subTest(name=name):
                binary = self.binaries / name
                content = binary.read_bytes()
                binary.unlink()
                with self.assertRaises(FileNotFoundError):
                    self.package()
                self.assertFalse(self.output.exists())
                binary.write_bytes(content)
                binary.chmod(0o755)

    def test_legacy_exact_size_boundary_and_empty_files(self):
        binary = self.binaries / "duduclaw"
        for size in (0, PACKAGE.MAX_BINARY_BYTES, PACKAGE.MAX_BINARY_BYTES + 1):
            with binary.open("wb") as output:
                output.truncate(size)
            with self.assertRaises(ValueError):
                PACKAGE.validate_binary(binary)
        with binary.open("wb") as output:
            output.truncate(PACKAGE.MAX_BINARY_BYTES - 1)
        PACKAGE.validate_binary(binary)

    def test_symlink_hardlink_and_nonexecutable_refused(self):
        source = self.binaries / "duduclaw"
        linked = self.root / "link"
        linked.symlink_to(source)
        with self.assertRaises(ValueError):
            PACKAGE.validate_binary(linked)
        linked.unlink()
        os.link(source, linked)
        with self.assertRaises(ValueError):
            PACKAGE.validate_binary(source)
        linked.unlink()
        source.chmod(0o644)
        with self.assertRaises(ValueError):
            PACKAGE.validate_binary(source)

    def cargo_layout(self):
        """Mimic Cargo: release/<bin> is a hard link to release/deps/<bin>-<hash>."""
        release = self.root / "cargo" / TARGET / "release"
        (release / "deps").mkdir(parents=True)
        for name in PACKAGE.BIN_PACKAGES:
            os.link(self.binaries / name, release / "deps" / (name + "-0123abcd"))
            os.link(release / "deps" / (name + "-0123abcd"), release / name)
            # Drop the original so only the Cargo pair of links remains.
        for name in PACKAGE.BIN_PACKAGES:
            (self.binaries / name).unlink()
        return release

    def run_main(self, release, calls):
        def fake_run(command, **kwargs):
            calls.append([str(part) for part in command])
            return subprocess.CompletedProcess(command, 0)
        argv = ["package-linux-release.py", "--target", TARGET, "--skip-build",
                "--output-dir", str(self.output)]
        with patch.object(PACKAGE, "release_binary_dir", return_value=release), \
                patch.object(PACKAGE.subprocess, "run", fake_run), \
                patch.object(sys, "argv", argv), \
                patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}), \
                contextlib.redirect_stdout(io.StringIO()):
            PACKAGE.main()

    def test_hardlinked_cargo_output_packages_via_private_staging_copy(self):
        release = self.cargo_layout()
        self.assertEqual((release / "duduclaw").stat().st_nlink, 2)
        with self.assertRaises(ValueError):
            PACKAGE.validate_binary(release / "duduclaw")  # direct check is still strict
        calls = []
        self.run_main(release, calls)
        archive = self.output / "duduclaw-linux-x64.tar.gz"
        self.assertTrue(archive.is_file())
        checked = [Path(call[-1]) for call in calls if call[1:2] and call[1].endswith("check_glibc.py")]
        self.assertEqual(len(checked), len(PACKAGE.BIN_PACKAGES))
        for path in checked:
            self.assertNotEqual(path.parent, release)
            self.assertEqual(path.parent.name[:len("linux-release-inputs-")], "linux-release-inputs-")
        with tarfile.open(archive) as bundle:
            for name in PACKAGE.BIN_PACKAGES:
                self.assertEqual(bundle.extractfile(name).read(), (release / name).read_bytes())

    def test_staged_copy_is_independent_private_nlink_one(self):
        release = self.cargo_layout()
        staging = Path(tempfile.mkdtemp(dir=self.root))
        staging.chmod(0o700)
        staged = staging / "duduclaw"
        PACKAGE.stage_cargo_binary(release / "duduclaw", staged)
        metadata = staged.lstat()
        self.assertEqual(metadata.st_nlink, 1)
        self.assertEqual(metadata.st_mode & 0o7777, 0o755)
        self.assertNotEqual(metadata.st_ino, (release / "duduclaw").stat().st_ino)
        before = staged.read_bytes()
        (release / "duduclaw").write_bytes(b"\x7fELFmutated")  # writes through the Cargo links
        self.assertEqual(staged.read_bytes(), before)

    def test_staging_refuses_symlinked_and_nonregular_inputs(self):
        source = self.binaries / "duduclaw"
        linked = self.root / "link"
        linked.symlink_to(source)
        staging = Path(tempfile.mkdtemp(dir=self.root))
        with self.assertRaises(ValueError):
            PACKAGE.stage_cargo_binary(linked, staging / "duduclaw")
        self.assertFalse((staging / "duduclaw").exists())
        with self.assertRaises(ValueError):
            PACKAGE.stage_cargo_binary(self.binaries, staging / "dir")
        source.chmod(0o644)
        with self.assertRaises(ValueError):
            PACKAGE.stage_cargo_binary(source, staging / "duduclaw")

    def test_symlinked_cargo_output_refused_by_main(self):
        release = self.cargo_layout()
        target = self.root / "elsewhere"
        shutil.copyfile(release / "duduclaw", target)
        target.chmod(0o755)
        (release / "duduclaw").unlink()
        (release / "duduclaw").symlink_to(target)
        with self.assertRaises(ValueError):
            self.run_main(release, [])
        self.assertFalse(self.output.exists())

    def test_output_is_not_overwritten(self):
        archive = self.package()
        before = archive.read_bytes()
        with self.assertRaises(ValueError):
            self.package()
        self.assertEqual(before, archive.read_bytes())

    def test_explicit_production_build_includes_parser_engine(self):
        command = PACKAGE.build_command(TARGET, "cross")
        self.assertEqual(command[:2], ["cross", "build"])
        self.assertIn("--locked", command)
        self.assertNotIn("--bins", command)
        self.assertNotIn("duduclaw-run-root-fixture", command)
        for name in PACKAGE.BIN_PACKAGES:
            self.assertIn(name, [command[i + 1] for i, part in enumerate(command) if part == "--bin"])
        self.assertIn("duduclaw-parse-worker/engine", command[command.index("--features") + 1])

    def test_build_only_restricts_x64_exports_in_single_build_from_workspace(self):
        rustflags = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        for target in PACKAGE.TARGETS:
            for tool in ("cargo", "cross"):
                with self.subTest(target=target, tool=tool), \
                        patch.dict(os.environ, {"PATH": "/fixture/bin"}, clear=True), \
                        patch.object(sys, "argv", [str(SCRIPT), "--target", target,
                                                  "--build-tool", tool, "--build-only"]), \
                        patch.object(PACKAGE.subprocess, "run") as run:
                    PACKAGE.main()
                    run.assert_called_once()
                    self.assertEqual(run.call_args.args[0], PACKAGE.build_command(target, tool))
                    self.assertNotIn("rustc", run.call_args.args[0])
                    expected_env = {"PATH": "/fixture/bin"}
                    if target == TARGET:
                        expected_env[rustflags] = (
                            "-C link-arg=-Wl,--version-script=scripts/linux/duduclaw-exports.map -C opt-level=z")
                    self.assertEqual(run.call_args.kwargs,
                                     {"cwd": ROOT, "check": True, "env": expected_env})
                    self.assertNotIn(rustflags, os.environ)
        self.assertIn("{ local: *; };", (ROOT / "scripts/linux/duduclaw-exports.map").read_text())

    def test_x64_build_refuses_existing_target_rustflags(self):
        rustflags = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        for value in ("", "-C opt-level=2"):
            with self.subTest(value=value), \
                    patch.dict(os.environ, {rustflags: value}, clear=True), \
                    patch.object(sys, "argv", [str(SCRIPT), "--target", TARGET, "--build-only"]), \
                    patch.object(PACKAGE.subprocess, "run") as run, \
                    contextlib.redirect_stderr(io.StringIO()) as stderr:
                with self.assertRaises(SystemExit) as error:
                    PACKAGE.main()
                self.assertEqual(error.exception.code, 2)
                self.assertIn(f"{rustflags} is already set", stderr.getvalue())
                self.assertIn("unset it", stderr.getvalue())
                run.assert_not_called()
                self.assertEqual(os.environ[rustflags], value)

    def test_arm64_build_preserves_existing_x64_target_rustflags(self):
        rustflags = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        with patch.dict(os.environ, {rustflags: "-C opt-level=2"}, clear=True), \
                patch.object(sys, "argv", [str(SCRIPT), "--target", "aarch64-unknown-linux-gnu",
                                          "--build-only"]), \
                patch.object(PACKAGE.subprocess, "run") as run:
            PACKAGE.main()
            run.assert_called_once()
            self.assertEqual(run.call_args.kwargs["env"], {rustflags: "-C opt-level=2"})

    def test_f_publication_names_and_packaged_component_ids_agree(self):
        source = (ROOT / "crates/duduclaw-updated/src/publication.rs").read_text()
        variants = {"gateway": "Gateway", "spawnd": "Spawnd", "trampoline": "Trampoline",
            "egress": "Egress", "egress_forwarder": "EgressForwarder", "mcp_bridge": "McpBridge",
            "parse_worker": "ParseWorker", "importer": "Importer", "migration": "Migration", "update_slot": "UpdateSlot"}
        for kind, variant in variants.items():
            match = re.search(r'InstallTarget::' + variant + r' => "([^"]+)"', source)
            self.assertIsNotNone(match, kind)
            filename = match[1]
            self.assertEqual(PACKAGE.ARCHIVE_ALIASES.get(filename, filename), PACKAGE.INSTALL_BINARIES[kind])
        self.assertEqual(PACKAGE.ARCHIVE_ALIASES["duduclaw-updated-launch"], "duduclaw-updated")

    def test_relative_target_dir_matches_cargo_working_directory(self):
        original = Path.cwd()
        try:
            os.chdir(self.root)
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": "build"}):
                self.assertEqual(PACKAGE.release_binary_dir(TARGET), ROOT / "build" / TARGET / "release")
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(self.binaries)}):
                self.assertEqual(PACKAGE.release_binary_dir(TARGET), self.binaries / TARGET / "release")
        finally:
            os.chdir(original)

    def test_absent_offline_key_is_explicit_skip(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(PACKAGE.sign_release(self.binaries, TARGET, self.output,
                             None, None, "ssh-keygen"), [])
        self.assertIn("SKIP protected release manifest", output.getvalue())
        self.assertFalse(self.output.exists())

    def test_ci_refuses_signing_before_reading_key(self):
        with patch.dict(os.environ, {"CI": "true"}):
            with self.assertRaisesRegex(ValueError, "never be used in CI"):
                PACKAGE.sign_release(self.binaries, TARGET, self.output,
                                     self.root / "missing", self.root / "key", "ssh-keygen")

    def bootstrap_inputs(self):
        self.output.mkdir()
        manifest = self.manifest()
        for artifact in manifest["artifacts"]:
            content = (self.binaries / PACKAGE.INSTALL_BINARIES[artifact["install_target"]["kind"]]).read_bytes()
            (self.output / ("isolated-linux-x86_64-" + artifact["id"])).write_bytes(content)
            artifact["sha256"] = list(hashlib.sha256(content).digest())
            artifact["size_bytes"] = len(content)
        canonical = lambda value: json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
        (self.output / "isolated-linux-x86_64-manifest.json").write_bytes(canonical(manifest))
        (self.output / "isolated-linux-x86_64-manifest.json.signatures.json").write_text('["target-fixture"]')
        root = self.root / "root.json"
        root.write_bytes(canonical({"schema_version": 1, "version": 1}))
        signatures = self.root / "root.signatures.json"
        signatures.write_text('["root-fixture-a","root-fixture-b"]')
        return root, signatures

    def test_bootstrap_inbox_matches_verifier_layout_without_active_state(self):
        root, signatures = self.bootstrap_inputs()
        inbox = PACKAGE.create_bootstrap_inbox(TARGET, self.output, root, signatures)
        self.assertEqual({path.name for path in inbox.iterdir()}, {
            "root.json", "root.json.signatures.json", "manifest.json", "manifest.json.signatures.json", "artifacts"})
        self.assertEqual((inbox / "root.json").read_bytes(), root.read_bytes())
        self.assertEqual(len(list((inbox / "artifacts").iterdir())), len(PACKAGE.REQUIRED_TARGETS))
        for path in (inbox / "artifacts").iterdir():
            self.assertEqual(path.stat().st_mode & 0o7777, 0o600)
        with self.assertRaisesRegex(ValueError, "already exists"):
            PACKAGE.create_bootstrap_inbox(TARGET, self.output, root, signatures)

    def test_bootstrap_inbox_refuses_changed_signed_bytes_before_publication(self):
        root, signatures = self.bootstrap_inputs()
        (self.output / "isolated-linux-x86_64-gateway").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed"):
            PACKAGE.create_bootstrap_inbox(TARGET, self.output, root, signatures)
        self.assertFalse((self.output / "isolated-linux-x86_64-bootstrap-inbox").exists())

    def test_bootstrap_inbox_refuses_missing_root_threshold_and_incomplete_generation(self):
        root, signatures = self.bootstrap_inputs()
        signatures.write_text('["one-key"]')
        with self.assertRaisesRegex(ValueError, "threshold"):
            PACKAGE.create_bootstrap_inbox(TARGET, self.output, root, signatures)
        signatures.write_text('["first","second"]')
        path = self.output / "isolated-linux-x86_64-manifest.json"
        manifest = json.loads(path.read_text())
        manifest["artifacts"] = [a for a in manifest["artifacts"] if a["install_target"]["kind"] != "migration"]
        path.write_text(json.dumps(manifest, sort_keys=True, separators=(",", ":")))
        with self.assertRaisesRegex(ValueError, "incomplete"):
            PACKAGE.create_bootstrap_inbox(TARGET, self.output, root, signatures)

    def test_bootstrap_flags_require_offline_signer_before_build(self):
        result = subprocess.run([sys.executable, str(SCRIPT), "--target", TARGET,
            "--bootstrap-root", str(self.root / "missing"), "--skip-build"], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bootstrap inbox requires", result.stderr)

    def manifest(self):
        return {"schema_version": 1, "product": "duduclaw", "channel": "stable",
                "os": "linux", "arch": "x86_64",
                "version": PACKAGE.workspace_version(),
                "minimum_version": {"major": 1, "minor": 79, "patch": 3},
                "serial": 1, "created_at_unix": 1793808000, "expires_at_unix": 1893456000,
                "protocols": {name: 1 for name in ("gateway", "spawnd", "trampoline", "egress",
                              "updated", "mcp_bridge", "parse_worker", "importer")},
                "migrations": [], "artifacts": [{"id": name, "mode": 0o755,
                "install_target": {"kind": kind}} for kind, name in
                ((kind, kind) for kind in PACKAGE.INSTALL_BINARIES)]}

    def test_signed_runtime_targets_are_distinct_and_have_fixed_sources_and_modes(self):
        document = self.manifest()
        for registry, mode in [("isolation-policy-v1", 0o444), ("api-worker-v1", 0o755),
                               ("native-adapter-v1", 0o755), ("vendor-codex", 0o755), ("vendor-grok", 0o755)]:
            document["artifacts"].append({"id": registry, "mode": mode,
                "install_target": {"kind": "runtime_entry", "registry_id": registry}})
        PACKAGE.validate_targets(document["artifacts"])
        self.assertEqual(PACKAGE.runtime_source(document["artifacts"][11], self.binaries, None),
                         self.binaries / "duduclaw-api-worker")
        with self.assertRaises(ValueError):
            PACKAGE.runtime_source(document["artifacts"][10], self.binaries, None)
        self.assertEqual(PACKAGE.runtime_source(document["artifacts"][10], self.binaries, self.root),
                         self.root / "runtime-isolation-policy-v1")
        duplicate = document["artifacts"] + [document["artifacts"][-1]]
        with self.assertRaises(ValueError):
            PACKAGE.validate_targets(duplicate)
        for registry, mode in [("../vendor", 0o755), ("vendor-grok", 0o444), ("isolation-policy-v1", 0o755)]:
            bad = {"mode": mode, "install_target": {"kind": "runtime_entry", "registry_id": registry}}
            with self.assertRaises(ValueError):
                PACKAGE.runtime_target(bad)

    def test_wrong_arch_product_version_and_incomplete_template_refused(self):
        template = self.root / "template.json"
        for field, value in (("arch", "aarch64"), ("product", "duduclaw_pro"),
                             ("version", {"major": 0, "minor": 0, "patch": 0}), ("artifacts", [])):
            document = self.manifest()
            document[field] = value
            template.write_text(json.dumps(document))
            with patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}):
                with self.assertRaises(ValueError):
                    PACKAGE.sign_release(self.binaries, TARGET, self.output, template,
                                         self.root / "key", "ssh-keygen")

    @unittest.skipUnless(shutil.which("ssh-keygen"), "requires OpenSSH")
    def test_offline_signer_generates_matching_assets_and_verified_signature(self):
        key = self.root / "test-key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
        template = self.root / "template.json"
        document = self.manifest()
        # Valid IDs can collide with another ID's publication prefix. Raw
        # artifacts must stay intact while publication names are constructed.
        document["artifacts"][1]["id"] = "isolated-linux-x86_64-gateway"
        template.write_text(json.dumps(document))
        with patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}):
            outputs = PACKAGE.sign_release(self.binaries, TARGET, self.output, template, key, "ssh-keygen")
        self.assertEqual(len(outputs), 12)
        manifest = self.output / "isolated-linux-x86_64-manifest.json"
        document = json.loads(manifest.read_bytes())
        for artifact in document["artifacts"]:
            payload = (self.output / ("isolated-linux-x86_64-" + artifact["id"])).read_bytes()
            self.assertEqual(artifact["sha256"], list(hashlib.sha256(payload).digest()))
            self.assertEqual(artifact["size_bytes"], len(payload))
        signatures = json.loads(Path(str(manifest) + ".signatures.json").read_text())
        detached = self.root / "signature"
        detached.write_text(signatures[0])
        allowed = self.root / "allowed"
        allowed.write_text("release " + Path(str(key) + ".pub").read_text())
        result = subprocess.run(["ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "release",
            "-n", "duduclaw-release-manifest-v1@dudustudio", "-s", str(detached)],
            input=manifest.read_bytes(), capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    @unittest.skipUnless(shutil.which("ssh-keygen"), "requires OpenSSH")
    def test_signed_runtime_policy_and_worker_publish_through_bootstrap_inbox(self):
        key = self.root / "runtime-test-key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
        runtime_dir = self.root / "runtime"
        runtime_dir.mkdir()
        (runtime_dir / "runtime-isolation-policy-v1").write_text(
            '{"domain":"duduclaw-isolation-policy-v2","version":2,"runtimes":[],"native":[]}')
        (runtime_dir / "runtime-vendor-codex").write_bytes(b"\x7fELF-test-only-vendor")
        (runtime_dir / "runtime-vendor-codex").chmod(0o755)
        document = self.manifest()
        for registry, mode in [("isolation-policy-v1", 0o444), ("api-worker-v1", 0o755),
                               ("native-adapter-v1", 0o755), ("vendor-codex", 0o755)]:
            document["artifacts"].append({"id":registry,"mode":mode,
                "install_target":{"kind":"runtime_entry","registry_id":registry}})
        template = self.root / "runtime-template.json"
        template.write_text(json.dumps(document))
        with patch.dict(os.environ, {"CI":"", "GITHUB_ACTIONS":""}):
            outputs = PACKAGE.sign_release(self.binaries,TARGET,self.output,template,key,"ssh-keygen",runtime_dir)
        self.assertEqual(len(outputs),16)
        canonical = lambda value: json.dumps(value,sort_keys=True,separators=(",", ":")).encode()
        root = self.root / "root.json"
        root.write_bytes(canonical({"schema_version":1,"version":1}))
        signatures = self.root / "root.signatures.json"
        signatures.write_text('["root-fixture-a","root-fixture-b"]')
        inbox = PACKAGE.create_bootstrap_inbox(TARGET,self.output,root,signatures)
        manifest = json.loads((inbox / "manifest.json").read_bytes())
        self.assertEqual(len(list((inbox / "artifacts").iterdir())),14)
        for artifact in manifest["artifacts"]:
            payload = (inbox / "artifacts" / artifact["id"]).read_bytes()
            self.assertEqual(artifact["sha256"],list(hashlib.sha256(payload).digest()))
            self.assertEqual(artifact["size_bytes"],len(payload))

    def test_release_entrypoint_and_workflow_share_helper(self):
        result = subprocess.run(["bash", str(ROOT / "scripts/release.sh"), "linux-assets", "--help"],
                                cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--signing-key", result.stdout)
        for workflow in ("release.yml", "release-cache-warm.yml"):
            body = (ROOT / ".github/workflows" / workflow).read_text()
            self.assertIn("package-linux-release.py --target ${{ matrix.target }} --build-only", body)


    @patch.object(PACKAGE, "workspace_version", return_value=LEGACY_VERSION)
    def test_prepare_then_assemble_exact_detached_target_without_signer(self, _version):
        manifest = self.manifest()
        names = PACKAGE.INSTALL_BINARIES | PACKAGE.PROTECTED_PROGRAMS | {"egress_forwarder": "duduclaw-egress-forwarder"}
        manifest["artifacts"] = [
            {"id": name, "mode": 0o755, "install_target": {"kind": kind}}
            for kind, name in names.items()
        ]
        for program in PACKAGE.PROTECTED_PROGRAMS.values():
            (self.binaries / program).write_bytes(b"acceptance-component-fixture")
            (self.binaries / program).chmod(0o755)
        for registry in sorted(PACKAGE.PROTECTED_RUNTIME_IDS):
            manifest["artifacts"].append({"id": f"runtime-{registry}",
                    "mode": 0o444 if registry == "isolation-policy-v1" else 0o755,
                    "install_target": {"kind": "runtime_entry", "registry_id": registry}})
        vendor = self.root / "runtime-vendor-claude"
        vendor.write_bytes(claude_fixture("x86_64"))
        vendor.chmod(0o755)
        policy = claude_policy_fixture("x86_64", vendor.read_bytes())
        (self.root / "runtime-isolation-policy-v1").write_text(json.dumps(policy))
        template = self.root / "template.json"
        template.write_text(json.dumps(manifest))
        prepared = self.root / "prepare"
        detached = self.root / "signed.signatures.json"
        detached.write_text('["detached-fixture"]')
        with patch.object(PACKAGE.subprocess, "run") as subprocess_run:
            [frozen] = PACKAGE.sign_release(self.binaries, TARGET, prepared, template, None,
                                            "ssh-keygen", self.root, protected=True, prepare=True)
            published = PACKAGE.sign_release(self.binaries, TARGET, self.output, frozen, None,
                                             "ssh-keygen", self.root, protected=True, detached=detached)
            self.assertEqual(published[0].read_bytes(), frozen.read_bytes())
            self.assertEqual(published[1].read_bytes(), detached.read_bytes())
            for path in [*(prepared / "target-artifacts").iterdir(), *published]:
                self.assertNotIn(vendor.read_bytes(), path.read_bytes())
                self.assertNotIn("runtime-vendor-claude", path.name)
            (self.binaries / "duduclaw").write_bytes(b"\x7fELF changed component")
            with self.assertRaisesRegex(ValueError, "staged artifact bytes"):
                PACKAGE.sign_release(self.binaries, TARGET, self.root / "refused", frozen, None,
                                     "ssh-keygen", self.root, protected=True, detached=detached)
            subprocess_run.assert_not_called()

    def test_prepare_refuses_private_vendor_bytes_under_a_product_artifact_name(self):
        arch = "x86_64"
        vendor = claude_fixture(arch)
        (self.binaries / "duduclaw").write_bytes(vendor)
        names = PACKAGE.INSTALL_BINARIES | PACKAGE.PROTECTED_PROGRAMS | {"egress_forwarder": "duduclaw-egress-forwarder"}
        manifest = self.manifest()
        manifest["artifacts"] = [{"id": name, "mode": 0o755, "install_target": {"kind": kind}}
                                 for kind, name in names.items()]
        manifest["artifacts"].append({"id": PACKAGE.POLICY_ENTRY, "mode": 0o444,
            "install_target": {"kind": "runtime_entry", "registry_id": "isolation-policy-v1"}})
        for name in PACKAGE.PROTECTED_PROGRAMS.values():
            (self.binaries / name).write_bytes(b"\x7fELF component fixture")
            (self.binaries / name).chmod(0o755)
        (self.root / PACKAGE.POLICY_ENTRY).write_text(json.dumps(claude_policy_fixture(arch, vendor)))
        template = self.root / "template.json"
        template.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(ValueError, "forbidden as release artifacts"):
            PACKAGE.sign_release(self.binaries, TARGET, self.output, template, None, "ssh-keygen", self.root,
                                 protected=True, prepare=True)
        self.assertFalse((self.output / "target-artifacts").exists())


class ProtectedDeliveryTests(unittest.TestCase):
    def setUp(self):
        # Historical delivery fixtures exercise pre-attestation versions.
        for module in (PACKAGE, DELIVERY.PACKAGE):
            version = patch.object(module, "workspace_version", return_value=LEGACY_VERSION)
            version.start()
            self.addCleanup(version.stop)
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.version = ".".join(str(part) for part in PACKAGE.workspace_version().values())
        self.commit = "9" * 40
        self.pin = "f" * 64
        self.review_path = self.root / "release-review.json"
        self.output = self.root / "handoff"
        self.verifier = self.root / PACKAGE.DELIVERY_VERIFIER
        self.write_elf(self.verifier, "x86_64")
        self.readbacks = {}
        self.rows = {}
        for arch in DELIVERY.ARCHITECTURES:
            self.make_candidate(arch)

    def sha(self, data):
        return hashlib.sha256(data).hexdigest()

    def write_elf(self, path, arch):
        header = bytearray(64)
        header[:7] = bytes.fromhex("7f454c46020101")
        header[16:18] = (3).to_bytes(2, "little")
        header[18:20] = PACKAGE.ELF_MACHINE[arch].to_bytes(2, "little")
        path.write_bytes(header)
        path.chmod(0o755)

    def write_json(self, path, value):
        path.write_text(json.dumps(value, sort_keys=True))

    def make_candidate(self, arch, *, claude_version="2.0.0"):
        directory = self.root / f"protected-linux-{arch}"
        directory.mkdir(mode=0o700, exist_ok=True)
        names = DELIVERY.public_names(arch, self.version)
        bootstrap, bundle = names[0], names[2]
        self.write_elf(directory / bootstrap, arch)
        for name in (*names[4:], *[name for name in DELIVERY.PRIVATE_EVIDENCE if name.endswith(".log")]):
            (directory / name).write_text(f"{name} {arch} fixture")
        transcript_path = directory / "claude-mcp-transcript.json"
        transcript_path.write_text(f"{arch}: synthetic unit-test input")
        with tempfile.TemporaryDirectory(dir=self.root) as temporary:
            inbox = Path(temporary)
            artifacts_dir = inbox / "artifacts"
            artifacts_dir.mkdir()
            (inbox / "root.json").write_text('{"schema_version":1}')
            (inbox / "root.json.signatures.json").write_text('["fixture"]')
            (inbox / "manifest.json.signatures.json").write_text('["fixture"]')
            policy = claude_policy_fixture(arch, claude_fixture(arch), version=claude_version,
                bridge=list(hashlib.sha256(f"{arch}:mcp_bridge".encode()).digest()),
                transcript=list(bytes.fromhex(PACKAGE.sha256(transcript_path))))
            artifacts = []
            for kind, name in (PACKAGE.INSTALL_BINARIES | PACKAGE.PROTECTED_PROGRAMS | {
                    "egress_forwarder": "duduclaw-egress-forwarder", "runtime_entry": PACKAGE.POLICY_ENTRY}).items():
                target = {"kind": kind}
                content = f"{arch}:{kind}".encode()
                if kind == "runtime_entry":
                    target["registry_id"] = "isolation-policy-v1"
                    content = json.dumps(policy).encode()
                (artifacts_dir / name).write_bytes(content)
                artifacts.append({"id": name, "mode": 0o444 if kind == "runtime_entry" else 0o755,
                    "install_target": target, "size_bytes": len(content), "sha256": list(hashlib.sha256(content).digest())})
            manifest = {"version": PACKAGE.workspace_version(), "arch": arch, "artifacts": artifacts, "migrations": []}
            self.write_json(inbox / "manifest.json", manifest)
            generation = PACKAGE.sha256(inbox / "manifest.json")
            (directory / bundle).unlink(missing_ok=True)
            target = next(key for key, value in PACKAGE.TARGETS.items() if value[0] == arch)
            PACKAGE.protected_inbox_tar(inbox, directory, target, PACKAGE.sha256(inbox / "root.json"), manifest)
        bootstrap_sha = PACKAGE.sha256(directory / bootstrap)
        bundle_sha = PACKAGE.sha256(directory / bundle)
        for name, digest in ((bootstrap, bootstrap_sha), (bundle, bundle_sha)):
            (directory / f"{name}.sha256").write_text(f"{digest}  {name}\n")
        (directory / "bootstrap-verify.log").write_text(
            f"bundle sha256 {bundle_sha}\ngeneration sha256 {generation}\n")
        self.write_json(directory / "postsign-acceptance.json",
                        {"schema_version": 1, "os": "linux", "native_arch": arch, "version": self.version,
                         "source_commit": self.commit, "bootstrap_sha256": bootstrap_sha,
                         "bundle_sha256": bundle_sha, "generation_sha256": generation,
                         "checks": {check: "passed" for check in DELIVERY.CHECKS}})
        digests = {artifact["id"]: bytes(artifact["sha256"]).hex() for artifact in artifacts}
        capture = policy["runtimes"][0]["mcp_acceptance"]
        descriptor = policy["external_claude"]
        (directory / "service-readiness.log").write_text(
            f"registered Claude {descriptor['version']} {bytes(descriptor['sha256']).hex()} generation {generation}\n")
        self.write_json(directory / "claude-policy-readback.json", {
            "arch": arch, "policy_sha256": list(bytes.fromhex(digests["runtime-isolation-policy-v1"])),
            "trampoline_sha256": list(bytes.fromhex(digests["duduclaw-run"])), "acceptance": capture,
            "external_claude": descriptor})
        self.readbacks[arch] = {"schema_version": 1, "arch": arch, "version": self.version,
                                "root_sha256": self.pin, "bundle_sha256": bundle_sha,
                                "generation_sha256": generation, "artifacts": digests,
                                "claude_acceptance": capture, "external_claude": descriptor}
        self.rows[arch] = {"generation_sha256": generation,
                           "files": {name: PACKAGE.sha256(directory / name)
                                     for name in (*names, *DELIVERY.PRIVATE_EVIDENCE)}}

    def review(self):
        self.write_json(self.review_path, {"schema_version": 1, "version": self.version,
                        "source_commit": self.commit, "root_sha256": self.pin,
                        "verifier_sha256": PACKAGE.sha256(self.verifier), "architectures": self.rows})
        return PACKAGE.sha256(self.review_path)

    def handoff(self, *, review_sha=None, check_only=False, verify=None):
        if review_sha is None:
            review_sha = self.review()
        # Mock only the native verifier boundary. Crypto remains the production
        # compiled-pin verifier's responsibility and is not asserted by this test.
        if verify is None:
            verify = lambda _, arch, __: self.readbacks[arch]
        with (patch.object(DELIVERY.platform, "system", return_value="Linux"),
              patch.object(DELIVERY.platform, "machine", return_value="x86_64"),
              patch.object(DELIVERY, "verify_bundle", side_effect=verify)):
            return DELIVERY.handoff(self.root, self.review_path, review_sha, self.verifier, self.version,
                                    self.commit, self.pin, self.output, check_only=check_only)

    def test_handoff_exports_both_exact_original_sets_and_detects_changed_export(self):
        output = self.handoff()
        self.assertEqual(output.stat().st_mode & 0o777, 0o700)
        names = {"SHA256SUMS"}
        for arch in DELIVERY.ARCHITECTURES:
            for name in DELIVERY.public_names(arch, self.version):
                names.add(name)
                self.assertEqual((output / name).read_bytes(),
                                 (self.root / f"protected-linux-{arch}" / name).read_bytes())
                self.assertNotIn(claude_fixture("x86_64"), (output / name).read_bytes())
                self.assertNotIn(claude_fixture("aarch64"), (output / name).read_bytes())
            tar_name = DELIVERY.public_names(arch, self.version)[2]
            with tarfile.open(output / tar_name, "r:") as archive:
                self.assertEqual(set(archive.getnames()), set(PACKAGE.BUNDLE_METADATA)
                                 | {f"artifacts/{name}" for name in DELIVERY.ARTIFACTS})
                for member in archive:
                    payload = archive.extractfile(member).read()
                    self.assertNotIn(claude_fixture("x86_64"), payload)
                    self.assertNotIn(claude_fixture("aarch64"), payload)
        self.assertEqual({path.name for path in output.iterdir()}, names)
        self.assertEqual(self.handoff(check_only=True), output)
        changed = output / DELIVERY.public_names("aarch64", self.version)[2]
        changed.chmod(0o600)
        changed.write_text("changed after validation")
        with self.assertRaisesRegex(ValueError, "approved digest differs"):
            self.handoff(check_only=True)

    def test_missing_architecture_or_official_signature_blocks_entire_handoff(self):
        row = self.rows.pop("aarch64")
        with self.assertRaisesRegex(ValueError, "incomplete delivery"):
            self.handoff()
        self.assertFalse(self.output.exists())
        self.rows["aarch64"] = row
        path = self.root / "protected-linux-aarch64" / DELIVERY.public_names("aarch64", self.version)[-1]
        path.unlink()
        with self.assertRaises(FileNotFoundError):
            self.handoff()
        self.assertFalse(self.output.exists())

    def test_refuses_signature_verifier_failure_even_if_approved_bytes_are_present(self):
        def verify(_, arch, __):
            if arch == "aarch64":
                raise subprocess.CalledProcessError(1, PACKAGE.DELIVERY_VERIFIER)
            return self.readbacks[arch]

        with self.assertRaises(subprocess.CalledProcessError):
            self.handoff(verify=verify)
        self.assertFalse(self.output.exists())

    def test_refuses_test_verifier_or_bootstrap_even_if_review_approves_its_digest(self):
        marker = DELIVERY.SIGNER.RELEASE_GUARD.markers()["TEST_ISOLATION_BUILD_MARKER"]
        original = self.verifier.read_bytes()
        self.verifier.write_bytes(original + marker)
        with self.assertRaisesRegex(ValueError, "TEST trust build refused"):
            self.handoff()
        self.assertFalse(self.output.exists())
        self.verifier.write_bytes(original)

        arch = "x86_64"
        directory = self.root / f"protected-linux-{arch}"
        name = DELIVERY.public_names(arch, self.version)[0]
        path = directory / name
        path.write_bytes(path.read_bytes() + marker)
        self.rows[arch]["files"][name] = PACKAGE.sha256(path)
        with self.assertRaisesRegex(ValueError, "TEST trust build refused"):
            self.handoff()
        self.assertFalse(self.output.exists())

    def test_refuses_version_mismatch_even_with_matching_files_and_review(self):
        self.readbacks["aarch64"]["version"] = "1.83.0"
        with self.assertRaisesRegex(ValueError, "signed verification differs"):
            self.handoff()
        self.assertFalse(self.output.exists())

    def test_refuses_transcript_or_owner_review_digest_changes(self):
        original = self.review()
        self.review_path.write_text(self.review_path.read_text() + " ")
        with self.assertRaisesRegex(ValueError, "approved digest differs"):
            self.handoff(review_sha=original)
        path = self.root / "protected-linux-aarch64" / "claude-mcp-transcript.json"
        path.write_text("different transcript")
        self.rows["aarch64"]["files"][path.name] = PACKAGE.sha256(path)
        with self.assertRaisesRegex(ValueError, "presign Claude evidence differs"):
            self.handoff()
        self.assertFalse(self.output.exists())

    def test_refuses_failed_native_acceptance_even_with_correct_file_digests(self):
        path = self.root / "protected-linux-aarch64" / "postsign-acceptance.json"
        evidence = json.loads(path.read_text())
        evidence["checks"]["claude_webchat"] = "failed"
        self.write_json(path, evidence)
        self.rows["aarch64"]["files"][path.name] = PACKAGE.sha256(path)
        with self.assertRaisesRegex(ValueError, "lacks successful native acceptance"):
            self.handoff()
        self.assertFalse(self.output.exists())

    def test_refuses_missing_or_drifted_external_registration_even_with_approved_log_digest(self):
        directory = self.root / "protected-linux-aarch64"
        path = directory / "service-readiness.log"
        expected = path.read_text()
        for record in ("services healthy\n", expected.replace("2.0.0", "2.0.1"),
                       expected.replace(self.rows["aarch64"]["generation_sha256"], "ab" * 32)):
            with self.subTest(record=record):
                path.write_text(record)
                self.rows["aarch64"]["files"][path.name] = PACKAGE.sha256(path)
                with self.assertRaisesRegex(ValueError, "lacks the signed Claude registry readback"):
                    self.handoff()
                self.assertFalse(self.output.exists())

    def test_refuses_mixed_approved_claude_versions(self):
        self.make_candidate("aarch64", claude_version="2.0.1")
        with self.assertRaisesRegex(ValueError, "same approved Claude version"):
            self.handoff()
        self.assertFalse(self.output.exists())

    def test_release_owner_entry_has_readonly_recheck_mode(self):
        result = subprocess.run(["bash", str(ROOT / "scripts/release.sh"), "protected-linux-handoff", "--help"],
                                cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        for arg in ("--review-sha256", "--check-only", "--source-commit"):
            self.assertIn(arg, result.stdout)


if __name__ == "__main__":
    unittest.main()
