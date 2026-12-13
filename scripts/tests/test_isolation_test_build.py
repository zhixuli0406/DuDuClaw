"""Check the TEST kit layout with inert files and no Cargo or signing tools."""
import base64
import hashlib
import importlib.util
import os
from pathlib import Path
import stat
import tempfile
import unittest
from unittest import mock

SCRIPT = Path(__file__).resolve().parents[1] / "isolation-test-build.py"
SPEC = importlib.util.spec_from_file_location("isolation_test_build", SCRIPT)
KIT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(KIT)


class TestKitLayoutTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.work = Path(temporary.name).resolve() / "kit"
        self.work.mkdir(mode=0o700)
        self.cargo = self.work / "TEST-cargo-target"
        root = KIT.SIGNER.canonical_bytes({"schema_version": 2, "expires_at_unix": 2000000000})
        files = {
            "TEST-root.json": root,
            "TEST-root.sha256": hashlib.sha256(root).hexdigest().encode() + b"\n",
            "TEST-root.json.signatures.json": b"inert signatures fixture",
            "TEST-minisign": b"inert minisign fixture",
            "TEST-minisign.pub": base64.b64encode(bytes(range(42))) + b"\n",
            "TEST-license-issuer.seed": b"inert issuer fixture",
            "TEST-license-issuer.pub": b"ab" * 32 + b"\n",
        }
        for role in (*KIT.ROOT_ROLES, "target"):
            files[f"TEST-{role}"] = f"inert {role} fixture".encode()
            files[f"TEST-{role}.pub"] = f"inert public {role} fixture".encode()
        for name, content in files.items():
            path = self.work / name
            path.write_bytes(content)
            path.chmod(0o644 if name.endswith(".pub") else 0o600)
        self.kit_files = tuple(files)
        for name in ("TEST-prepared", "TEST-output"):
            (self.work / name).mkdir(mode=0o700)
        self.formal = self.work.parent / "production-target"
        self.formal.mkdir()

    def key_state(self):
        result = {}
        for name in self.kit_files:
            path = self.work / name
            result[name] = (path.read_bytes(), stat.S_IMODE(path.lstat().st_mode))
        return result

    def test_complete_layout_keeps_keys_and_reuses_only_the_private_cache(self):
        initial_keys = self.key_state()
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": str(self.formal)}):
            for target in KIT.PACKAGE.TARGETS:
                with self.subTest(target=target):
                    environment = KIT.test_env(self.work, trust=True)
                    self.assertEqual(environment["CARGO_TARGET_DIR"], str(self.cargo))
                    self.assertEqual(stat.S_IMODE(self.cargo.lstat().st_mode), 0o700)
                    self.assertEqual(environment["RUSTFLAGS"], "--cfg duduclaw_test_root")
                    built = KIT.binaries(self.work, target)
                    self.assertEqual(built, self.cargo / target / "release")
                    built.mkdir(parents=True)
                    binary = built / "duduclaw-test-license"
                    binary.write_bytes(b"inert Cargo output")
                    self.assertEqual(KIT.test_env(self.work, trust=True), environment)
                    self.assertEqual((KIT.binaries(self.work, target) / binary.name).read_bytes(),
                                     b"inert Cargo output")
            self.assertEqual(os.environ["CARGO_TARGET_DIR"], str(self.formal))
        self.assertEqual(self.key_state(), initial_keys)
        for directory in (self.formal, self.work / "TEST-prepared", self.work / "TEST-output"):
            self.assertEqual(list(directory.iterdir()), [])

    def assert_refused(self):
        with self.assertRaisesRegex(ValueError, "TEST build directory must be private and independent"):
            KIT.test_env(self.work, trust=True)
        with self.assertRaisesRegex(ValueError, "TEST build directory must be private and independent"):
            KIT.binaries(self.work, next(iter(KIT.PACKAGE.TARGETS)))

    def test_refuses_cache_file_and_shared_directory(self):
        self.cargo.write_bytes(b"unrelated existing data")
        self.assert_refused()
        self.assertEqual(self.cargo.read_bytes(), b"unrelated existing data")
        self.cargo.unlink()
        self.cargo.mkdir(mode=0o700)
        self.cargo.chmod(0o755)
        self.assert_refused()
        self.assertEqual(stat.S_IMODE(self.cargo.lstat().st_mode), 0o755)

    def test_refuses_existing_or_dangling_link(self):
        for destination in (self.formal, self.work / "TEST-target", self.work / "missing"):
            with self.subTest(destination=destination):
                initial_keys = self.key_state()
                self.cargo.symlink_to(destination)
                self.assert_refused()
                self.assertTrue(self.cargo.is_symlink())
                self.assertEqual(self.cargo.readlink(), destination)
                self.assertEqual(self.key_state(), initial_keys)
                self.cargo.unlink()

    def test_refuses_link_in_cargo_architecture_or_profile(self):
        KIT.test_env(self.work, trust=True)
        target = next(iter(KIT.PACKAGE.TARGETS))
        architecture = self.cargo / target
        architecture.symlink_to(self.formal)
        self.assert_refused()
        architecture.unlink()
        architecture.mkdir()
        (architecture / "release").symlink_to(self.formal)
        self.assert_refused()
        self.assertEqual(list(self.formal.iterdir()), [])

    def test_packager_receives_private_binaries_without_changing_cargo_environment(self):
        for target in KIT.PACKAGE.TARGETS:
            with self.subTest(target=target):
                built = KIT.binaries(self.work, target)
                built.mkdir(parents=True)
                for name in KIT.PACKAGE.BIN_PACKAGES:
                    binary = built / name
                    binary.write_bytes(b"inert Cargo output")
                    binary.chmod(0o700)

                def prepare(staged, args, output, **options):
                    self.assertEqual(args.policy_tool, built / KIT.PACKAGE.POLICY_TOOL)
                    self.assertEqual(options, {"private_test": True, "cargo_binary_dir": built})
                    self.assertEqual((staged / "duduclaw").read_bytes(), b"inert Cargo output")
                    candidate = output / target
                    candidate.mkdir(parents=True)
                    return candidate

                with (mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": str(self.formal)}),
                      mock.patch.object(KIT, "tool", return_value="unused-ssh-keygen"),
                      mock.patch.object(KIT, "confirm_build"),
                      mock.patch.object(KIT.PACKAGE, "protected_candidate", side_effect=prepare)):
                    KIT.package(self.work, target, self.work, self.work, self.work,
                                None, None, None, prepare_only=True)
                    self.assertEqual(os.environ["CARGO_TARGET_DIR"], str(self.formal))
                self.assertTrue((self.work / "TEST-prepared" / target).is_dir())
