"""Offline TEST-lane refusal probes use only synthetic local files."""
import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
import zipfile

SCRIPT = Path(__file__).resolve().parents[1] / "refuse-test-license-build.py"
SPEC = importlib.util.spec_from_file_location("test_license_guard", SCRIPT)
GUARD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GUARD)


class TestTrustRefusalTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_binary_markers_cannot_hide_across_chunks_or_under_other_names(self):
        path = self.root / "externally-built"
        for marker in GUARD.markers().values():
            path.write_bytes(b"a" * (1024 * 1024 - 8) + marker)
            with self.assertRaisesRegex(ValueError, "TEST trust build refused"):
                GUARD.reject_paths([path])
        path.write_bytes(b"production fixture")
        GUARD.reject_paths([path])

    def test_protected_tar_rejects_test_root_and_test_channel_without_binary_markers(self):
        path = self.root / "protected.tar"
        for name, metadata in (("root.json", b'{"schema_version":2}'), ("manifest.json", b'{"channel":"test"}')):
            with self.subTest(name=name):
                with tarfile.open(path, "w") as archive:
                    member = tarfile.TarInfo(name)
                    member.size = len(metadata)
                    archive.addfile(member, io.BytesIO(metadata))
                with self.assertRaisesRegex(ValueError, "TEST trust metadata refused"):
                    GUARD.reject_paths([path])

    def test_checks_all_archived_members_and_refuses_links(self):
        path = self.root / "release.zip"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("renamed/mixed-gateway", GUARD.markers()["TEST_LICENSE_BUILD_MARKER"])
        with self.assertRaisesRegex(ValueError, "TEST trust build refused"):
            GUARD.reject_paths([path])
        path = self.root / "release.tar.gz"
        with tarfile.open(path, "w:gz") as archive:
            member = tarfile.TarInfo("link")
            member.type = tarfile.SYMTYPE
            member.linkname = "/foreign"
            archive.addfile(member)
        with self.assertRaisesRegex(ValueError, "unsupported release archive member"):
            GUARD.reject_paths([path])

    def test_private_claude_preflight_cannot_enter_release_archive(self):
        path = self.root / "release.tar.gz"
        marker = GUARD.markers()["PRIVATE_CLAUDE_PRESIGN_MARKER"]
        with tarfile.open(path, "w:gz") as archive:
            member = tarfile.TarInfo("renamed-program")
            member.size = len(marker)
            archive.addfile(member, io.BytesIO(marker))
        with self.assertRaisesRegex(ValueError, "renamed-program"):
            GUARD.reject_paths([path])

    def test_test_config_env_and_indirect_compiler_inputs_are_refused(self):
        baseline = {"CARGO_HOME": str(self.root)}
        GUARD.check_environment(baseline, [self.root])
        for changes in (
            {"CARGO_ENCODED_RUSTFLAGS": "--cfg\x1fduduclaw_test_root"},
            {"CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS": "@fixture.args"},
            {"CARGO_BUILD_RUSTC_WRAPPER": "/compiler"},
            {"DUDUCLAW_BOOTSTRAP_TEST_ROOT_SHA256": ""},
        ):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, "TEST build setting"):
                GUARD.check_environment(baseline | changes, [self.root])
        for config in ('[build]\nrustc-wrapper = "/fixture"\n', 'include = "elsewhere.toml"\n',
                       '[target.fixture]\nrustflags = ["--cfg", "duduclaw_test_root"]\n'):
            (self.root / "config.toml").write_text(config)
            with self.assertRaisesRegex(ValueError, "TEST settings"):
                GUARD.check_environment(baseline, [self.root])


if __name__ == "__main__":
    unittest.main()
