"""Deterministic contract and regression tests for desktop-release.yml.

Uses only the Python 3 standard library (no PyYAML) and requires zero Cargo or
Node toolchains.
"""
from __future__ import annotations

import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

THIS_DIR = Path(__file__).resolve().parent
if str(THIS_DIR) not in sys.path:
    sys.path.insert(0, str(THIS_DIR))

import check_desktop_release_workflow as checker


REPO_WORKFLOW = checker.DEFAULT_WORKFLOW


class ExpressionEvaluatorTests(unittest.TestCase):
    def test_missing_if_uses_implicit_success_and_skips_on_skipped_ancestor(self):
        self.assertTrue(
            checker.evaluate_job_condition(
                None,
                event_name="push",
                inputs={"publish_only": False},
                needs_results={"publish": "success"},
                ancestor_results={"delivery-gate": "success", "build": "success", "publish": "success"},
                workflow_cancelled=False,
            )
        )
        self.assertFalse(
            checker.evaluate_job_condition(
                None,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "success"},
                ancestor_results={"delivery-gate": "success", "build": "skipped", "publish": "success"},
                workflow_cancelled=False,
            )
        )

    def test_condition_without_status_function_still_inherits_implicit_success(self):
        expr = "${{ needs.publish.result == 'success' }}"
        self.assertFalse(
            checker.evaluate_job_condition(
                expr,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "success"},
                ancestor_results={"delivery-gate": "success", "build": "skipped", "publish": "success"},
                workflow_cancelled=False,
            )
        )

    def test_not_cancelled_suppresses_implicit_success_and_blocks_cancellation(self):
        expr = "${{ !cancelled() && needs.publish.result == 'success' }}"
        self.assertTrue(
            checker.evaluate_job_condition(
                expr,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "success"},
                ancestor_results={"delivery-gate": "success", "build": "skipped", "publish": "success"},
                workflow_cancelled=False,
            )
        )
        self.assertFalse(
            checker.evaluate_job_condition(
                expr,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "success"},
                ancestor_results={"delivery-gate": "success", "build": "skipped", "publish": "success"},
                workflow_cancelled=True,
            )
        )
        for bad_result in ("failure", "cancelled", "skipped", ""):
            with self.subTest(publish_result=bad_result):
                self.assertFalse(
                    checker.evaluate_job_condition(
                        expr,
                        event_name="workflow_dispatch",
                        inputs={"publish_only": True},
                        needs_results={"publish": bad_result},
                        ancestor_results={"delivery-gate": "success", "publish": bad_result},
                        workflow_cancelled=False,
                    )
                )

    def test_always_without_not_cancelled_runs_when_cancelled(self):
        expr = "${{ always() && needs.publish.result == 'success' }}"
        self.assertTrue(
            checker.evaluate_job_condition(
                expr,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "success"},
                ancestor_results={"delivery-gate": "success", "build": "skipped", "publish": "success"},
                workflow_cancelled=True,
            )
        )

    def test_malformed_or_unsupported_expression_raises(self):
        with self.assertRaises(checker.ExpressionError):
            checker.parse_expression("")
        for bad in (
            "${{ invalid_fn() }}",
            "${{ }}",
            "${{ unknown() }}",
            "${{ needs.publish.result == }}",
            "${{ foo.bar }}",
            "${{ (needs.publish.result == 'success' }}",
        ):
            with self.subTest(expr=bad):
                with self.assertRaises(checker.ExpressionError):
                    checker.evaluate_job_condition(
                        bad,
                        event_name="push",
                        inputs={},
                        needs_results={},
                        ancestor_results={},
                    )


class WorkflowContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workflow_text = REPO_WORKFLOW.read_text(encoding="utf-8")
        cls.workflow = checker.parse_workflow_yaml(cls.workflow_text)

    def test_repository_workflow_passes_contract(self):
        self.assertEqual(checker.check_workflow_file(REPO_WORKFLOW), [])

    def test_cli_main_succeeds_on_repository_workflow(self):
        buf = io.StringIO()
        with patch.object(sys, "stdout", buf):
            code = checker.main([str(REPO_WORKFLOW)])
        self.assertEqual(code, 0)
        self.assertIn("OK:", buf.getvalue())

    def test_cli_and_file_checker_handle_missing_and_invalid_utf8_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "does-not-exist.yml"
            errors = checker.check_workflow_file(missing)
            self.assertEqual(len(errors), 1)
            self.assertIn("cannot read workflow file", errors[0])

            bad_utf8 = Path(tmp) / "bad.yml"
            bad_utf8.write_bytes(b"\xff\xfe\xfd")
            errors = checker.check_workflow_file(bad_utf8)
            self.assertEqual(len(errors), 1)
            self.assertIn("not valid UTF-8", errors[0])

            err_buf = io.StringIO()
            with patch.object(sys, "stderr", err_buf):
                code = checker.main([str(missing)])
            self.assertEqual(code, 1)
            self.assertIn("FAIL:", err_buf.getvalue())

    def test_dag_simulation_matrix_on_live_workflow(self):
        jobs = self.workflow["jobs"]
        normal = checker.simulate_workflow_dag(jobs, event_name="push", publish_only=False)
        self.assertEqual(
            normal,
            {
                "delivery-gate": "success",
                "build-source": "success",
                "release-draft": "success",
                "build": "success",
                "publish": "success",
                "updater-manifest": "success",
            },
        )

        recovery = checker.simulate_workflow_dag(
            jobs, event_name="workflow_dispatch", publish_only=True
        )
        self.assertEqual(
            recovery,
            {
                "delivery-gate": "success",
                "build-source": "skipped",
                "release-draft": "skipped",
                "build": "skipped",
                "publish": "success",
                "updater-manifest": "success",
            },
        )

        for label, kwargs in (
            ("publish failure normal", {"event_name": "push", "publish_only": False, "outcomes": {"publish": "failure"}}),
            ("publish failure recovery", {"event_name": "workflow_dispatch", "publish_only": True, "outcomes": {"publish": "failure"}}),
            ("publish cancelled recovery", {"event_name": "workflow_dispatch", "publish_only": True, "outcomes": {"publish": "cancelled"}}),
            ("delivery-gate failure recovery", {"event_name": "workflow_dispatch", "publish_only": True, "outcomes": {"delivery-gate": "failure"}}),
            ("build failure normal", {"event_name": "push", "publish_only": False, "outcomes": {"build": "failure"}}),
            ("cancelled after publish normal", {"event_name": "push", "publish_only": False, "cancel_before": "updater-manifest"}),
            ("cancelled after publish recovery", {"event_name": "workflow_dispatch", "publish_only": True, "cancel_before": "updater-manifest"}),
        ):
            with self.subTest(case=label):
                sim = checker.simulate_workflow_dag(jobs, **kwargs)
                self.assertEqual(sim["updater-manifest"], "skipped", sim)

    def test_regression_missing_if_on_updater_manifest_fails(self):
        broken = self.workflow_text.replace(
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}\n", ""
        )
        self.assertNotEqual(broken, self.workflow_text)
        errors = checker.check_workflow_text(broken)
        self.assertTrue(any("explicit if condition" in err for err in errors), errors)
        self.assertTrue(
            any("publish_only recovery with skipped build jobs" in err for err in errors),
            errors,
        )

    def test_regression_if_without_status_function_fails(self):
        broken = self.workflow_text.replace(
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}",
            "    if: ${{ needs.publish.result == 'success' }}",
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(any("status check function" in err for err in errors), errors)
        self.assertTrue(
            any("publish_only recovery with skipped build jobs" in err for err in errors),
            errors,
        )

    def test_regression_always_without_not_cancelled_fails(self):
        broken = self.workflow_text.replace(
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}",
            "    if: ${{ always() && needs.publish.result == 'success' }}",
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(any("!cancelled()" in err for err in errors), errors)
        self.assertTrue(
            any("workflow cancelled immediately after publish success" in err for err in errors),
            errors,
        )

    def test_regression_not_cancelled_without_publish_success_fails(self):
        broken = self.workflow_text.replace(
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}",
            "    if: ${{ !cancelled() }}",
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(any("needs.publish.result" in err for err in errors), errors)
        self.assertTrue(any("publish failure" in err for err in errors), errors)

    def test_regression_publish_not_failure_allows_skipped_publish_and_fails(self):
        broken = self.workflow_text.replace(
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}",
            "    if: ${{ !cancelled() && needs.publish.result != 'failure' }}",
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(
            any("delivery-gate failure skips publish and updater-manifest" in err for err in errors),
            errors,
        )

    def test_regression_skipped_build_output_reference_in_updater_manifest_fails(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        broken = head + "  updater-manifest:\n" + tail.replace(
            "          RELEASE_TAG: ${{ github.event.inputs.tag || github.ref_name }}",
            "          RELEASE_TAG: ${{ github.event.inputs.tag || github.ref_name }}\n"
            "          LEAKED_ID: ${{ needs.release-draft.outputs.id }}",
            1,
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(
            any("skipped or non-needed job 'release-draft'" in err for err in errors),
            errors,
        )

    def test_regression_shell_interpolation_in_updater_manifest_fails(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        broken = head + "  updater-manifest:\n" + tail.replace(
            '--repo "$GITHUB_REPOSITORY"',
            '--repo "${{ github.repository }}"',
            1,
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(
            any("interpolates GitHub Actions expression directly into run shell" in err for err in errors),
            errors,
        )

    def test_regression_inputs_shell_injection_in_updater_manifest_fails(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        broken = head + "  updater-manifest:\n" + tail.replace(
            'gh release download "$RELEASE_TAG"',
            'gh release download "${{ inputs.tag }}"',
            1,
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(
            any("interpolates GitHub Actions expression directly into run shell" in err for err in errors),
            errors,
        )

    def test_regression_missing_latest_json_validation_or_wrong_order_fails(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        without_jq = head + "  updater-manifest:\n" + tail.replace("jq -e", "true # no jq")
        errors = checker.check_workflow_text(without_jq)
        self.assertTrue(any("missing required guards" in err for err in errors), errors)

        # Move upload before jq -e validation.
        upload_line = '          gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber\n'
        reordered_tail = tail.replace(upload_line, "").replace(
            "          jq -e ",
            upload_line + "          jq -e ",
            1,
        )
        reordered_errors = checker.check_workflow_text(head + "  updater-manifest:\n" + reordered_tail)
        self.assertTrue(
            any("AFTER download and BEFORE upload" in err for err in reordered_errors),
            reordered_errors,
        )

    def test_regression_widened_permissions_or_missing_tag_guard_fails(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        widened = head + "  updater-manifest:\n" + tail.replace(
            "    permissions:\n      contents: write\n",
            "    permissions:\n      contents: write\n      actions: write\n",
            1,
        )
        errors = checker.check_workflow_text(widened)
        self.assertTrue(any("updater-manifest.permissions" in err for err in errors), errors)

        no_pipefail = head + "  updater-manifest:\n" + tail.replace("set -euo pipefail", "set -e", 1)
        errors = checker.check_workflow_text(no_pipefail)
        self.assertTrue(any("set -euo pipefail" in err for err in errors), errors)

        no_tag_check = head + "  updater-manifest:\n" + tail.replace(
            '[[ "$RELEASE_TAG" =~ ^desktop-v[0-9]+\\.[0-9]+\\.[0-9]+$ ]]',
            "true",
            1,
        )
        errors = checker.check_workflow_text(no_tag_check)
        self.assertTrue(any("validate RELEASE_TAG format" in err for err in errors), errors)

    def test_regression_removing_publish_recovery_guard_fails(self):
        broken = self.workflow_text.replace("sha256sum --check --strict", "true")
        errors = checker.check_workflow_text(broken)
        self.assertTrue(any("minisign SHA256 verification" in err for err in errors), errors)


class UpdaterManifestShellHarnessTests(unittest.TestCase):
    """Execute the actual updater-manifest bash steps against an offline mock gh."""

    @classmethod
    def setUpClass(cls):
        cls.workflow = checker.parse_workflow_yaml(REPO_WORKFLOW.read_text(encoding="utf-8"))
        steps = cls.workflow["jobs"]["updater-manifest"]["steps"]
        cls.republish_run = steps[0]["run"]
        cls.restore_run = steps[1]["run"]
        cls.has_jq = shutil.which("jq") is not None

    def _run_step(self, script: str, *, env_extra: dict[str, str], manifest: str | None = None):
        mock_gh = r"""
gh() {
  printf '%s\n' "$*" >> "$GH_TRACE"
  if [[ "$1" == "release" && "$2" == "download" ]]; then
    if [[ "${MOCK_DOWNLOAD_FAIL:-0}" == "1" ]]; then
      echo "download failed" >&2
      return 1
    fi
    printf '%s' "$MOCK_MANIFEST" > latest.json
    return 0
  fi
  if [[ "$1" == "release" && "$2" == "view" && "$3" == "desktop-updater" ]]; then
    [[ "${MOCK_UPDATER_EXISTS:-1}" == "1" ]]
    return $?
  fi
  if [[ "$1" == "release" && "$2" == "view" ]]; then
    [[ "${MOCK_CLI_EXISTS:-1}" == "1" ]]
    return $?
  fi
  return 0
}
export -f gh
"""
        with tempfile.TemporaryDirectory() as tmp:
            trace = Path(tmp) / "gh.trace"
            env = dict(
                os.environ,
                GITHUB_REPOSITORY="zhixuli0406/DuDuClaw",
                RELEASE_TAG="desktop-v1.89.0",
                GH_TOKEN="mock-token",
                GH_TRACE=str(trace),
                MOCK_MANIFEST=manifest or "",
            )
            env.update(env_extra)
            result = subprocess.run(
                ["bash", "-c", mock_gh + "\n" + script],
                cwd=tmp,
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
            )
            calls = trace.read_text(encoding="utf-8").splitlines() if trace.exists() else []
            return result, calls

    def test_updater_manifest_scripts_pass_bash_syntax_check(self):
        for name, script in (
            ("republish", self.republish_run),
            ("restore_latest", self.restore_run),
        ):
            with self.subTest(step=name):
                res = subprocess.run(
                    ["bash", "-n"],
                    input=script,
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                self.assertEqual(res.returncode, 0, res.stderr)

    def test_republish_step_valid_manifest_existing_and_new_updater_release(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        valid_manifest = json.dumps(
            {
                "version": "1.89.0",
                "platforms": {
                    "darwin-aarch64": {
                        "url": "https://github.com/zhixuli0406/DuDuClaw/releases/download/desktop-v1.89.0/DuDuClaw_aarch64.app.tar.gz",
                        "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmU=",
                    },
                    "windows-x86_64": {
                        "url": "https://github.com/zhixuli0406/DuDuClaw/releases/download/desktop-v1.89.0/DuDuClaw_1.89.0_x64_en-US.msi",
                        "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmU=",
                    },
                },
            }
        )
        res, calls = self._run_step(
            self.republish_run,
            env_extra={"MOCK_UPDATER_EXISTS": "1"},
            manifest=valid_manifest,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertTrue(any("release upload desktop-updater latest.json" in c for c in calls), calls)
        self.assertFalse(any("release create desktop-updater" in c for c in calls), calls)

        res_new, calls_new = self._run_step(
            self.republish_run,
            env_extra={"MOCK_UPDATER_EXISTS": "0"},
            manifest=valid_manifest,
        )
        self.assertEqual(res_new.returncode, 0, res_new.stderr)
        self.assertTrue(any("release create desktop-updater" in c and "--prerelease" in c for c in calls_new), calls_new)
        self.assertTrue(any("release upload desktop-updater latest.json" in c for c in calls_new), calls_new)

    def test_republish_step_fails_closed_on_invalid_manifest_or_tag(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        base_url = "https://github.com/zhixuli0406/DuDuClaw/releases/download/desktop-v1.89.0/DuDuClaw.msi"
        bad_cases = (
            ("invalid tag", {"RELEASE_TAG": "v1.89.0"}, "{}"),
            ("command injection tag", {"RELEASE_TAG": "desktop-v1.89.0;id"}, "{}"),
            ("download failure", {"MOCK_DOWNLOAD_FAIL": "1"}, ""),
            ("invalid json", {}, "{not-json"),
            ("wrong version", {}, json.dumps({"version": "1.88.0", "platforms": {"windows-x86_64": {"url": base_url, "signature": "sig"}}})),
            ("empty platforms", {}, json.dumps({"version": "1.89.0", "platforms": {}})),
            ("wrong url host", {}, json.dumps({"version": "1.89.0", "platforms": {"windows-x86_64": {"url": "https://evil.example/desktop-v1.89.0/a.msi", "signature": "sig"}}})),
            ("url with query", {}, json.dumps({"version": "1.89.0", "platforms": {"windows-x86_64": {"url": base_url + "?x=1", "signature": "sig"}}})),
            ("blank signature", {}, json.dumps({"version": "1.89.0", "platforms": {"windows-x86_64": {"url": base_url, "signature": "   "}}})),
        )
        for label, extra, payload in bad_cases:
            with self.subTest(case=label):
                res, calls = self._run_step(self.republish_run, env_extra=extra, manifest=payload)
                self.assertNotEqual(res.returncode, 0, f"expected failure for {label}")
                self.assertFalse(
                    any("release upload" in c or "release create" in c for c in calls),
                    f"mutated desktop-updater on {label}: {calls}",
                )

    def test_restore_latest_step_handles_cli_present_absent_and_invalid_tag(self):
        res_cli, calls_cli = self._run_step(self.restore_run, env_extra={"MOCK_CLI_EXISTS": "1"})
        self.assertEqual(res_cli.returncode, 0, res_cli.stderr)
        self.assertIn("release edit v1.89.0 --repo zhixuli0406/DuDuClaw --latest", calls_cli)

        res_no_cli, calls_no_cli = self._run_step(self.restore_run, env_extra={"MOCK_CLI_EXISTS": "0"})
        self.assertEqual(res_no_cli.returncode, 0, res_no_cli.stderr)
        self.assertIn("release edit desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --latest=false", calls_no_cli)

        res_bad, calls_bad = self._run_step(self.restore_run, env_extra={"RELEASE_TAG": "v1.89.0"})
        self.assertNotEqual(res_bad.returncode, 0)
        self.assertEqual(calls_bad, [])


if __name__ == "__main__":
    unittest.main()
