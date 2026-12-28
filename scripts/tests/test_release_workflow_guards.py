"""Offline fixtures for exact cross-job and repack publication guards."""
import base64
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import textwrap
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("workflow_guards", ROOT / "scripts/release_asset_guards.py")
GUARD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GUARD)
NOTICES = GUARD.sibling("test_linux_vendor_notices", "linux_vendor_notices.py")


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
            members = [("duduclaw", payload)]
            if name.startswith("duduclaw-linux-") and tuple(map(int, version.split("."))) >= (1, 89, 0):
                members.extend((str(NOTICES.DESTINATION / relative), data)
                               for relative, data in NOTICES.source_notices().items())
            write_tar(path, members)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        path.with_name(name + ".sha256").write_text(f"{digest}  {name}\n")
        return path

    def full_set(self, *, minisign=False, tag=GUARD.TAG):
        for name in GUARD.ARCHIVES:
            self.archive(name, version=tag[1:])
            for suffix in (".sig", ".pem"):
                (self.directory / (name + suffix)).write_text("offline fixture")
            if minisign:
                (self.directory / (name + ".minisig")).write_text(
                    f"untrusted comment: fixture\nfixture\ntrusted comment: duduclaw {tag} {name}\nfixture\n")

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

    def test_189_linux_archive_command_enforces_vendor_notice_payload(self):
        expected = [(str(NOTICES.DESTINATION / relative), data)
                    for relative, data in NOTICES.source_notices().items()]
        first, data = expected[0]
        env = dict(os.environ, DUDUCLAW_RELEASE_ASSET_TAG="v1.89.0")
        for arch in ("x64", "arm64"):
            archive = self.directory / f"duduclaw-linux-{arch}.tar.gz"
            for status, notices in (
                (0, expected),
                (1, expected[1:]),
                (1, expected + [(first, data)]),
                (1, [(first, data + b" ")] + expected[1:]),
            ):
                with self.subTest(arch=arch, status=status, count=len(notices)):
                    write_tar(archive, [("duduclaw", release_binary("1.89.0")), *notices])
                    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
                    archive.with_name(archive.name + ".sha256").write_text(f"{digest}  {archive.name}\n")
                    result = subprocess.run(
                        [sys.executable, "-I", "-B", str(ROOT / "scripts/release_asset_guards.py"),
                         "archives", str(archive)], env=env, capture_output=True, text=True, check=False,
                    )
                    self.assertEqual(result.returncode, status, result.stderr)
                    if status:
                        self.assertIn("Linux vendor notice", result.stderr)

    def test_189_rejects_previous_archive_marker_and_signature_identity(self):
        tag = "v1.89.0"
        self.full_set(minisign=True, tag=tag)
        with patch.object(GUARD.subprocess, "run") as runner:
            GUARD.verify_set(self.directory, minisign=True, tag=tag)
            self.assertEqual(runner.call_count, len(GUARD.ARCHIVES))
        name = GUARD.ARCHIVES[0]
        self.archive(name, version="1.88.0")
        with patch.object(GUARD.subprocess, "run") as runner:
            with self.assertRaisesRegex(ValueError, "does not match release tag"):
                GUARD.verify_set(self.directory, minisign=True, tag=tag)
            runner.assert_not_called()

        self.archive(name, version=tag[1:])
        signature = self.directory / (name + ".minisig")
        signature.write_text(signature.read_text().replace(tag, GUARD.TAG))
        with patch.object(GUARD.subprocess, "run") as runner:
            with self.assertRaisesRegex(ValueError, "signed minisign identity"):
                GUARD.verify_set(self.directory, minisign=True, tag=tag)
            runner.assert_not_called()

    def test_three_line_minisign_still_requires_the_expected_identity_and_verification(self):
        tag = "v1.89.0"
        archive = self.archive(GUARD.ARCHIVES[0], version=tag[1:])
        signature = archive.with_name(archive.name + ".minisig")
        signature.write_text(f"untrusted comment: fixture\nsignature\ntrusted comment: duduclaw {tag} {archive.name}\n")
        with patch.object(GUARD.subprocess, "run") as runner:
            GUARD.verify_minisign(archive, tag=tag)
            runner.assert_called_once()
            self.assertTrue(runner.call_args.kwargs["check"])
        with patch.object(GUARD.subprocess, "run") as runner:
            with self.assertRaisesRegex(ValueError, "signed minisign identity"):
                GUARD.verify_minisign(archive, tag=GUARD.TAG)
            runner.assert_not_called()

    def test_signed_gate_and_npm_classify_guarded_public_versions_consistently(self):
        workflow = (ROOT / ".github/workflows/release-delivery-gate.yml").read_text()
        marker = ">> \"$GITHUB_OUTPUT\" <<'PY'\n"
        prefix, code = workflow.split(marker, 1)
        code = textwrap.dedent(code.split("\n          PY", 1)[0])
        self.assertIn("release_delivery.py", prefix)
        self.assertIn("value: ${{ jobs.validate.outputs.asset_guard_tag }}", workflow)

        cases = (("v1.87.2", ""), ("v1.88.0", "v1.88.0"), ("v1.89.0", "v1.89.0"),
                 ("v1.100.0", "v1.100.0"), ("v2.0.0", "v2.0.0"), ("desktop-v1.89.0", ""))
        for tag, expected in cases:
            with self.subTest(tag=tag):
                output = subprocess.check_output([sys.executable, "-c", code, tag], text=True)
                self.assertEqual(output, f"asset_guard_tag={expected}\n")
                if not tag.startswith("desktop-"):
                    self.assertEqual(GUARD.guarded_tag(tag), expected)
        for invalid in ("v1.89", "v1.089.0", "v1.89.0-rc.1"):
            with self.assertRaisesRegex(ValueError, "invalid release tag"):
                GUARD.guarded_tag(invalid)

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

    def run_npm_readback(self, scenario):
        script = (ROOT / "npm/scripts/publish.sh").read_text()
        start = script.index("publish_pkg()")
        end = script.index("# Step 3: Publish platform packages", start)
        harness = r"""
set -euo pipefail
unset SECONDS
SECONDS=0
VERSION=1.89.0
DRY_RUN=
DUDUCLAW_RELEASE_ASSET_TAG=v1.89.0
NPM_DIR="$PWD/npm"
stage="$PWD/stage"
mkdir "$stage"
sleep() {
  printf 'sleep %s\n' "$1" >> events
  SECONDS=$((SECONDS + $1))
}
python3() {
  if [[ "$4" != npm-pack ]]; then "$PYTHON" "$@"; fi
}
npm() {
  case "$1" in
    pack)
      dir=${5##*/}
      printf '%s' "$dir" > "$4/package.tgz"
      ;;
    publish)
      dir=${2%/*}
      dir=${dir##*/}
      printf 'publish %s\n' "$dir" >> events
      touch "$dir.published"
      ;;
    view)
      dir=${2%@*}
      dir=${dir##*/}
      printf 'view %s\n' "$dir" >> events
      if [[ "$SCENARIO" == wrong-before && "$dir" == duduclaw ]] ||
         [[ "$SCENARIO" == wrong-after && "$dir" == linux-x64 && -e "$dir.published" ]]; then
        echo '"sha512-wrong"'
      elif [[ "$SCENARIO" == forbidden && "$dir" == linux-x64 && -e "$dir.published" ]]; then
        echo '{"error":{"code":"E403"}}'
        return 1
      elif [[ "$dir" == darwin-arm64 ]] ||
           [[ -e "$dir.published" && -e "$dir.polled" &&
              ( "$SCENARIO" != timeout || "$dir" != linux-x64 ) ]]; then
        "$PYTHON" -c 'import base64,hashlib,json,sys; print(json.dumps("sha512-" + base64.b64encode(hashlib.sha512(sys.argv[1].encode()).digest()).decode()))' "$dir"
      else
        if [[ -e "$dir.published" ]]; then touch "$dir.polled"; fi
        echo '{"error":{"code":"E404"}}'
        return 1
      fi
      ;;
    *) return 99 ;;
  esac
}
"""
        result = subprocess.run(
            ["bash", "-c", harness + script[start:end]], cwd=self.directory,
            env=dict(os.environ, SCENARIO=scenario, PYTHON=sys.executable,
                     RELEASE_ASSET_GUARD=str(ROOT / "scripts/release_asset_guards.py")),
            text=True, capture_output=True, timeout=90,
        )
        return result, (self.directory / "events").read_text().splitlines()

    def test_npm_platforms_publish_together_before_wrapper_and_skip_identical(self):
        result, events = self.run_npm_readback("success")
        self.assertEqual(result.returncode, 0, result.stderr)
        platforms = ["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64", "win32-x64"]
        self.assertEqual(events, [
            *(f"view {name}" for name in [*platforms, "duduclaw"]),
            *(f"publish {name}" for name in platforms[1:]),
            *(f"view {name}" for name in platforms),
            "sleep 15",
            *(f"view {name}" for name in platforms[1:]),
            "publish duduclaw", "view duduclaw", "sleep 15", "view duduclaw",
        ])
        self.assertIn("SKIP: @duduclaw/darwin-arm64@1.89.0", result.stdout)

    def test_npm_preflight_mismatch_stops_before_any_publish(self):
        result, events = self.run_npm_readback("wrong-before")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("differs from the checked tarball", result.stderr)
        self.assertFalse(any(event.startswith(("publish ", "sleep ")) for event in events))

    def test_npm_platform_timeout_cannot_publish_wrapper(self):
        result, events = self.run_npm_readback("timeout")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("npm readback timed out for v1.89.0 (unchecked: linux-x64)", result.stderr)
        self.assertEqual([event for event in events if event.startswith("sleep ")], ["sleep 15"] * 60)
        self.assertNotIn("publish duduclaw", events)

    def test_npm_readback_mismatch_or_registry_error_stops_before_wrapper(self):
        for scenario, message in (("wrong-after", "differs from the checked tarball"),
                                  ("forbidden", "could not establish")):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as directory:
                self.directory = Path(directory)
                result, events = self.run_npm_readback(scenario)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertNotIn("publish duduclaw", events)
                self.assertFalse(any(event.startswith("sleep ") for event in events))

    def test_computer_use_manifest_requires_named_guarded_archives(self):
        image = (ROOT / ".github/workflows/computer-use-image.yml").read_text()
        merge = image.split("  merge:", 1)[1]
        self.assertIn("needs: [build, delivery-gate]", merge)
        self.assertIn('> "${RUNNER_TEMP}/digests/$BUILD_ARCH"', image)
        self.assertIn("ref: ${{ needs.delivery-gate.outputs.commit }}", merge)
        self.assertIn("if: needs.delivery-gate.outputs.asset_guard_tag == ''",
                      merge.split("- name: Create multi-arch manifest", 1)[1].split("- name:", 1)[0])
        self.assertLess(merge.index("release_asset_guards.py image-digests"),
                        merge.index('imagetools create -t "${IMAGE}:$DUDUCLAW_RELEASE_ASSET_TAG"'))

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
        self.assertIn("tag_name: ${{ needs.delivery-gate.outputs.asset_guard_tag }}", release)
        self.assertNotIn("v1.88.0", workflow)
        self.assertEqual(build.count("if: needs.delivery-gate.outputs.asset_guard_tag != ''"), 2)
        self.assertEqual(build.count("if: needs.delivery-gate.outputs.asset_guard_tag == ''"), 1)
        for job in (sign, release, npm):
            self.assertIn("DUDUCLAW_RELEASE_ASSET_TAG: ${{ needs.delivery-gate.outputs.asset_guard_tag }}", job)
        self.assertLess(npm.index('gh release download "$DUDUCLAW_RELEASE_ASSET_TAG"'), npm.index("./npm/scripts/publish.sh"))
        script = (ROOT / "npm/scripts/publish.sh").read_text()
        self.assertLess(script.index("inventory --minisign"), script.index("npm pack --ignore-scripts"))
        self.assertLess(script.index("npm-pack"), script.index('publish_pkg "$name" "${packed[$dir]}"'))
        self.assertLess(script.index("npm-registry"), script.index('publish_pkg "$name" "${packed[$dir]}"'))
        image = (ROOT / ".github/workflows/docker-image.yml").read_text()
        self.assertIn("RELEASE_TEST_TRUST_CHECK=", image)
        self.assertLess(image.index("release_asset_guards.py image-digests"), image.index('imagetools create -t "${IMAGE}:$DUDUCLAW_RELEASE_ASSET_TAG"'))
        dockerfile = (ROOT / "container/Dockerfile.server").read_text()
        self.assertLess(dockerfile.index("COPY --from=rust-builder /build/target/release/duduclaw"),
                        dockerfile.index("refuse-test-license-build.py /usr/local/bin/duduclaw"))


if __name__ == "__main__":
    unittest.main()
