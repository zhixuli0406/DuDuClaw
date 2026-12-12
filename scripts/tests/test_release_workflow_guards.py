"""Offline fixtures for v1.88.0 cross-job and repack publication guards."""
import base64
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("workflow_guards", ROOT / "scripts/release_asset_guards.py")
GUARD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GUARD)


def release_binary(version=GUARD.TAG[1:]):
    return b"fixture" + GUARD.VERSION.HEADER + version.encode() + GUARD.VERSION.SUFFIX


def write_tar(path, members):
    with tarfile.open(path, "w:gz") as tar:
        for name, payload in members:
            item = tarfile.TarInfo(name)
            item.size = len(payload)
            tar.addfile(item, io.BytesIO(payload))


class ReleaseWorkflowGuardsTests(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.directory = Path(workspace.name)

    def archive(self, name, *, version=GUARD.TAG[1:], extra=b""):
        path = self.directory / name
        payload = release_binary(version) + extra
        if name.endswith(".zip"):
            executable = "DuDuClaw Gateway.app/Contents/MacOS/duduclaw" if name.endswith(".app.zip") else "duduclaw.exe"
            with zipfile.ZipFile(path, "w") as data:
                data.writestr(executable, payload)
        else:
            write_tar(path, [("duduclaw", payload)])
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        path.with_name(name + ".sha256").write_text(f"{digest}  {name}\n")
        return path

    def full_set(self, *, minisign=False):
        for name in GUARD.ARCHIVES:
            self.archive(name)
            for suffix in (".sig", ".pem"):
                (self.directory / (name + suffix)).write_text("offline fixture")
            if minisign:
                (self.directory / (name + ".minisig")).write_text(
                    f"untrusted comment: fixture\nfixture\ntrusted comment: duduclaw {GUARD.TAG} {name}\nfixture\n")

    def test_archive_rejects_wrong_tag_test_marker_or_sidecar_for_other_name(self):
        name = "duduclaw-linux-arm64.tar.gz"
        archive = self.archive(name)
        GUARD.verify_archive(archive)
        checksum = archive.with_name(name + ".sha256")
        checksum.write_text(checksum.read_text().replace(name, "duduclaw-linux-x64.tar.gz"))
        with self.assertRaisesRegex(ValueError, "exact archive"):
            GUARD.verify_archive(archive)
        with self.assertRaisesRegex(ValueError, "does not match release tag"):
            GUARD.verify_archive(self.archive(name, version="1.87.0"))
        marker = GUARD.GUARD.markers()["TEST_LICENSE_BUILD_MARKER"]
        with self.assertRaisesRegex(ValueError, "TEST trust build"):
            GUARD.verify_archive(self.archive(name, extra=marker))

    def test_cross_job_inventory_fails_on_missing_and_extra_files(self):
        self.full_set()
        GUARD.verify_set(self.directory)
        cert = self.directory / (GUARD.ARCHIVES[-1] + ".pem")
        cert.unlink()
        with self.assertRaisesRegex(ValueError, "inventory"):
            GUARD.verify_set(self.directory)
        cert.write_text("fixture")
        (self.directory / "duduclaw-shadow.zip").write_bytes(b"fixture")
        with self.assertRaisesRegex(ValueError, "inventory"):
            GUARD.verify_set(self.directory)

    def test_npm_sources_require_successful_minisign_on_each_exact_archive(self):
        self.full_set(minisign=True)
        with patch.object(GUARD.subprocess, "run") as runner:
            GUARD.verify_set(self.directory, minisign=True)
            self.assertEqual(set(GUARD.ARCHIVES), {Path(call.args[0][4]).name for call in runner.mock_calls})
            runner.side_effect = subprocess.CalledProcessError(1, "minisign")
            with self.assertRaises(subprocess.CalledProcessError):
                GUARD.verify_set(self.directory, minisign=True)
        signature = self.directory / (GUARD.ARCHIVES[0] + ".minisig")
        signature.write_text(signature.read_text().replace(GUARD.TAG, "v1.87.0"))
        with patch.object(GUARD.subprocess, "run") as runner, self.assertRaisesRegex(ValueError, "signed minisign identity"):
            GUARD.verify_set(self.directory, minisign=True)
        runner.assert_not_called()

    def test_exact_npm_pack_rejects_absent_extra_tampered_and_test_payloads(self):
        stage = self.directory / "stage"
        stage.mkdir()
        (stage / "package.json").write_bytes(b"{}")
        (stage / "duduclaw").write_bytes(b"clean")
        archive = self.directory / "duduclaw.tgz"
        clean = [("package/package.json", b"{}"), ("package/duduclaw", b"clean")]
        write_tar(archive, clean)
        GUARD.verify_npm_pack(archive, stage)
        marker = GUARD.GUARD.markers()["TEST_ISOLATION_BUILD_MARKER"]
        for entries, error in (
            (clean[:-1], "missing checked staging"),
            (clean + [("package/foreign", b"bytes")], "unexpected"),
            (clean[:1] + [("package/duduclaw", b"changed")], "differs"),
            (clean + [("package/renamed", marker)], "TEST trust build"),
        ):
            with self.subTest(error=error):
                write_tar(archive, entries)
                with self.assertRaisesRegex(ValueError, error):
                    GUARD.verify_npm_pack(archive, stage)

    def test_server_manifest_requires_two_named_distinct_verified_digests(self):
        amd64 = self.directory / "amd64"
        amd64.write_text("sha256:" + "a" * 64 + "\n")
        with self.assertRaisesRegex(ValueError, "both verified"):
            GUARD.image_digests(self.directory)
        arm64 = self.directory / "arm64"
        arm64.write_text(amd64.read_text())
        with self.assertRaisesRegex(ValueError, "cannot share"):
            GUARD.image_digests(self.directory)
        arm64.write_text("sha256:" + "b" * 64 + "\n")
        self.assertEqual(GUARD.image_digests(self.directory), [amd64.read_text().strip(), arm64.read_text().strip()])
        (self.directory / "foreign").write_text(amd64.read_text())
        with self.assertRaisesRegex(ValueError, "both verified"):
            GUARD.image_digests(self.directory)

    def test_npm_rerun_only_skips_identical_registry_integrity(self):
        archive = self.directory / "package.tgz"
        archive.write_bytes(b"fixture tarball")
        response = self.directory / "view.json"
        expected = "sha512-" + base64.b64encode(hashlib.sha512(archive.read_bytes()).digest()).decode()
        response.write_text(json.dumps(expected))
        self.assertEqual(GUARD.npm_registry_status(archive, response, 0), "identical")
        response.write_text('"sha512-different"')
        with self.assertRaisesRegex(ValueError, "differs"):
            GUARD.npm_registry_status(archive, response, 0)
        response.write_text('{"error":{"code":"E404"}}')
        self.assertEqual(GUARD.npm_registry_status(archive, response, 1), "missing")
        response.write_text('{"error":{"code":"ECONNRESET"}}')
        with self.assertRaisesRegex(ValueError, "could not establish"):
            GUARD.npm_registry_status(archive, response, 1)

    def test_workflows_guard_the_consumed_inputs_before_signing_and_publication(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        build, sign, release, npm = (workflow.split("  sign:", 1)[0],
            workflow.split("  sign:", 1)[1].split("  release:", 1)[0],
            workflow.split("  release:", 1)[1].split("  kb-model-bundles:", 1)[0],
            workflow.split("  npm-publish:", 1)[1].split("  pypi-publish:", 1)[0])
        self.assertLess(build.index("release_asset_guards.py archives"), build.index("Upload only the checked"))
        self.assertLess(sign.index("release_asset_guards.py"), sign.index("retry cosign sign-blob"))
        self.assertLess(release.index("cosign verify-blob"), release.index("minisign -S"))
        self.assertLess(release.index("inventory --minisign release-assets"), release.index("Publish the verified"))
        self.assertIn("files: release-assets/*", release)
        self.assertLess(npm.index("gh release download v1.88.0"), npm.index("./npm/scripts/publish.sh"))
        script = (ROOT / "npm/scripts/publish.sh").read_text()
        self.assertLess(script.index("inventory --minisign"), script.index("npm pack --ignore-scripts"))
        self.assertLess(script.index("npm-pack"), script.index('publish_pkg "$name" "${packed[$dir]}"'))
        self.assertLess(script.index("npm-registry"), script.index('publish_pkg "$name" "${packed[$dir]}"'))
        image = (ROOT / ".github/workflows/docker-image.yml").read_text()
        self.assertIn("RELEASE_TEST_TRUST_CHECK=", image)
        self.assertLess(image.index("release_asset_guards.py image-digests"), image.index('imagetools create -t "${IMAGE}:v1.88.0"'))
        dockerfile = (ROOT / "container/Dockerfile.server").read_text()
        self.assertLess(dockerfile.index("COPY --from=rust-builder /build/target/release/duduclaw"),
                        dockerfile.index("refuse-test-license-build.py /usr/local/bin/duduclaw"))


if __name__ == "__main__":
    unittest.main()
