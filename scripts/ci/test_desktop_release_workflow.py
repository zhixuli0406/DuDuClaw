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


def build_nine_platform_manifest(
    version: str, *, repo: str = "zhixuli0406/DuDuClaw"
) -> dict:
    """Build a realistic 9-platform Tauri latest.json matching production shape."""
    tag = f"desktop-v{version}"
    base = f"https://github.com/{repo}/releases/download/{tag}"
    sig = "dW50cnVzdGVkIGNvbW1lbnQ6IGZpeHR1cmUgc2lnbmF0dXJlIGZvciB0ZXN0aW5n"
    return {
        "version": version,
        "notes": "",
        "pub_date": "2026-12-25T10:25:51.023Z",
        "platforms": {
            "darwin-aarch64": {"url": f"{base}/DuDuClaw_aarch64.app.tar.gz", "signature": sig},
            "darwin-aarch64-app": {"url": f"{base}/DuDuClaw_aarch64.app.tar.gz", "signature": sig},
            "darwin-x86_64": {"url": f"{base}/DuDuClaw_x64.app.tar.gz", "signature": sig},
            "darwin-x86_64-app": {"url": f"{base}/DuDuClaw_x64.app.tar.gz", "signature": sig},
            "windows-x86_64": {"url": f"{base}/DuDuClaw_{version}_x64_en-US.msi", "signature": sig},
            "windows-x86_64-msi": {"url": f"{base}/DuDuClaw_{version}_x64_en-US.msi", "signature": sig},
            "linux-x86_64": {"url": f"{base}/DuDuClaw_{version}_amd64.AppImage", "signature": sig},
            "linux-x86_64-appimage": {"url": f"{base}/DuDuClaw_{version}_amd64.AppImage", "signature": sig},
            "linux-x86_64-deb": {"url": f"{base}/DuDuClaw_{version}_amd64.deb", "signature": sig},
        },
    }


class YamlSubsetParserTests(unittest.TestCase):
    def test_folded_scalars_quotes_and_unicode_escapes(self):
        doc = (
            "name: desktop-release\n"
            "folded: >-\n"
            "  first line\n"
            "  second line\n"
            "single: 'it''s ok'\n"
            'double: "line1\\n\\u0041"\n'
            "inline: [a, 'b', \"c\"]\n"
        )
        parsed = checker.parse_workflow_yaml(doc)
        self.assertEqual(parsed["folded"], "first line second line")
        self.assertEqual(parsed["single"], "it's ok")
        self.assertEqual(parsed["double"], "line1\nA")
        self.assertEqual(parsed["inline"], ["a", "b", "c"])

    def test_duplicate_keys_fail_closed(self):
        doc = (
            "jobs:\n"
            "  updater-manifest:\n"
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}\n"
            "    if: ${{ always() }}\n"
        )
        with self.assertRaisesRegex(checker.WorkflowParseError, "duplicate mapping key 'if'"):
            checker.parse_workflow_yaml(doc)

        seq_dup = (
            "steps:\n"
            "  - name: first\n"
            "    name: second\n"
        )
        with self.assertRaisesRegex(checker.WorkflowParseError, "duplicate mapping key 'name'"):
            checker.parse_workflow_yaml(seq_dup)

    def test_unclosed_quotes_trailing_content_and_unsupported_scalars_fail(self):
        cases = (
            ("unclosed single quote", "a: 'unterminated\n", "unclosed single-quoted"),
            ("unclosed double quote", 'a: "unterminated\n', "unclosed double-quoted"),
            ("unclosed inline list", "needs: [a, b\n", "unclosed inline list"),
            ("undefined alias", "a: *missing\n", "undefined YAML alias"),
            ("multiline plain scalar", "a: hello\n  continued\n", "unexpected indented continuation"),
            ("trailing sequence at root", "a: 1\n- trailing\n", "unconsumed trailing content"),
        )
        for label, doc, pattern in cases:
            with self.subTest(case=label):
                with self.assertRaisesRegex(checker.WorkflowParseError, pattern):
                    checker.parse_workflow_yaml(doc)

    def test_wrong_types_return_structured_errors_without_crashing(self):
        workflow_text = REPO_WORKFLOW.read_text(encoding="utf-8")

        # 1. updater-manifest.needs as a mapping instead of string/list.
        needs_map = workflow_text.replace(
            "  updater-manifest:\n    needs: publish\n",
            "  updater-manifest:\n    needs:\n      publish: true\n",
            1,
        )
        errors = checker.check_workflow_text(needs_map)
        self.assertTrue(any("field 'needs' must be a string or list" in e for e in errors), errors)

        # 2. updater-manifest.if as a sequence instead of string.
        if_seq = workflow_text.replace(
            "    if: ${{ !cancelled() && needs.publish.result == 'success' }}\n",
            "    if:\n      - !cancelled()\n",
            1,
        )
        errors = checker.check_workflow_text(if_seq)
        self.assertTrue(any("field 'if' must be a string" in e for e in errors), errors)

        # 3. Extra needs on updater-manifest.
        extra_needs = workflow_text.replace(
            "  updater-manifest:\n    needs: publish\n",
            "  updater-manifest:\n    needs: [publish, build]\n",
            1,
        )
        errors = checker.check_workflow_text(extra_needs)
        self.assertTrue(any("updater-manifest.needs must be ['publish']" in e for e in errors), errors)


class ExpressionEvaluatorTests(unittest.TestCase):
    def test_unary_not_binds_tighter_than_equality_and_rejects_mixed_types(self):
        # Official GitHub Actions precedence: (!needs.publish.result) != 'success'.
        ast = checker.parse_expression("!needs.publish.result != 'success'")
        self.assertEqual(ast.kind, "!=")
        self.assertIsNotNone(ast.left)
        self.assertEqual(ast.left.kind, "not")
        with self.assertRaisesRegex(checker.ExpressionError, "mixed-type comparison"):
            checker.evaluate_job_condition(
                "${{ !cancelled() && !needs.publish.result != 'success' }}",
                event_name="push",
                inputs={},
                needs_results={"publish": "success"},
                ancestor_results={"publish": "success"},
                workflow_cancelled=False,
            )

    def test_string_equality_is_case_insensitive(self):
        expr = "${{ !cancelled() && needs.publish.result == 'SUCCESS' }}"
        self.assertTrue(
            checker.evaluate_job_condition(
                expr,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "success"},
                ancestor_results={"build": "skipped", "publish": "success"},
                workflow_cancelled=False,
            )
        )
        self.assertFalse(
            checker.evaluate_job_condition(
                expr,
                event_name="workflow_dispatch",
                inputs={"publish_only": True},
                needs_results={"publish": "FAILURE"},
                ancestor_results={"build": "skipped", "publish": "failure"},
                workflow_cancelled=False,
            )
        )

    def test_missing_if_uses_implicit_success_and_skips_on_skipped_ancestor(self):
        self.assertTrue(
            checker.evaluate_job_condition(
                None,
                event_name="push",
                inputs={},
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

    def test_live_updater_if_across_all_three_entries_four_publish_states_and_cancelled(self):
        workflow = checker.parse_workflow_yaml(REPO_WORKFLOW.read_text(encoding="utf-8"))
        live_if = workflow["jobs"]["updater-manifest"]["if"]
        entries = (
            ("push", {}, {"delivery-gate": "success", "build": "success"}),
            ("workflow_dispatch", {"publish_only": False}, {"delivery-gate": "success", "build": "success"}),
            ("workflow_dispatch", {"publish_only": True}, {"delivery-gate": "success", "build": "skipped"}),
        )
        for event_name, inputs, ancestors in entries:
            for pub_result in ("success", "failure", "cancelled", "skipped"):
                for cancelled in (False, True):
                    with self.subTest(
                        event=event_name, inputs=inputs, publish=pub_result, cancelled=cancelled
                    ):
                        expected = (not cancelled) and (pub_result == "success")
                        actual = checker.evaluate_job_condition(
                            live_if,
                            event_name=event_name,
                            inputs=inputs,
                            needs_results={"publish": pub_result},
                            ancestor_results=dict(ancestors, publish=pub_result),
                            workflow_cancelled=cancelled,
                        )
                        self.assertEqual(actual, expected)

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
            "${{ 'a' == 'b' == 'c' }}",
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
        normal_push = checker.simulate_workflow_dag(jobs, event_name="push")
        self.assertEqual(normal_push["updater-manifest"], "success")
        normal_dispatch = checker.simulate_workflow_dag(
            jobs, event_name="workflow_dispatch", publish_only=False
        )
        self.assertEqual(normal_dispatch["updater-manifest"], "success")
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

    def test_regression_step_level_if_continue_on_error_swapped_and_duplicate_steps(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)

        # Step-level if skipping republish under publish_only.
        with_step_if = head + "  updater-manifest:\n" + tail.replace(
            "      - name: Republish latest.json under the desktop-updater tag\n",
            "      - name: Republish latest.json under the desktop-updater tag\n"
            "        if: ${{ !inputs.publish_only }}\n",
            1,
        )
        errors = checker.check_workflow_text(with_step_if)
        self.assertTrue(any("forbidden execution keys ['if']" in e for e in errors), errors)

        # continue-on-error on republish.
        with_coe = head + "  updater-manifest:\n" + tail.replace(
            "      - name: Republish latest.json under the desktop-updater tag\n",
            "      - name: Republish latest.json under the desktop-updater tag\n"
            "        continue-on-error: true\n",
            1,
        )
        errors = checker.check_workflow_text(with_coe)
        self.assertTrue(any("continue-on-error" in e for e in errors), errors)

        # Swapped step order.
        steps_marker = "    steps:\n"
        before_steps, steps_body = tail.split(steps_marker, 1)
        second_marker = '      - name: Restore the CLI release as the repo\'s "Latest"\n'
        first_chunk, second_chunk = steps_body.split(second_marker, 1)
        # Drop comment lines attached before second step cleanly by reassembling steps.
        first_step_only = first_chunk.split("\n      # A desktop-v* release", 1)[0] + "\n"
        swapped = (
            head
            + "  updater-manifest:\n"
            + before_steps
            + steps_marker
            + second_marker
            + second_chunk
            + "\n"
            + first_step_only
        )
        errors = checker.check_workflow_text(swapped)
        self.assertTrue(any("exact names and order" in e for e in errors), errors)

        # Duplicate step names.
        duplicated = (
            head
            + "  updater-manifest:\n"
            + tail
            + "\n"
            + first_step_only
        )
        errors = checker.check_workflow_text(duplicated)
        self.assertTrue(any("duplicate step names" in e for e in errors), errors)

    def test_regression_missing_concurrency_on_updater_manifest_fails(self):
        broken = self.workflow_text.replace(
            "    concurrency:\n      group: desktop-updater-shared-pointers\n      cancel-in-progress: false\n",
            "",
        )
        errors = checker.check_workflow_text(broken)
        self.assertTrue(any("updater-manifest.concurrency" in e for e in errors), errors)

    def test_regression_if_condition_variants_fail(self):
        variants = (
            ("missing if", "", "explicit if condition"),
            ("no status function", "    if: ${{ needs.publish.result == 'success' }}\n", "status check function"),
            ("always without !cancelled", "    if: ${{ always() && needs.publish.result == 'success' }}\n", "!cancelled()"),
            ("missing publish success", "    if: ${{ !cancelled() }}\n", "needs.publish.result"),
            ("not failure allows skipped", "    if: ${{ !cancelled() && needs.publish.result != 'failure' }}\n", "delivery-gate failure"),
            ("wrong precedence", "    if: ${{ !cancelled() && !needs.publish.result != 'success' }}\n", "mixed-type comparison"),
        )
        orig = "    if: ${{ !cancelled() && needs.publish.result == 'success' }}\n"
        for label, replacement, expected_err in variants:
            with self.subTest(case=label):
                broken = self.workflow_text.replace(orig, replacement, 1)
                errors = checker.check_workflow_text(broken)
                self.assertTrue(any(expected_err in e for e in errors), errors)

    def test_regression_dot_and_bracket_skipped_output_references_fail(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        for label, expr in (
            ("dot notation", "${{ needs.release-draft.outputs.id }}"),
            ("bracket single quotes", "${{ needs['build-source'].outputs.commit }}"),
            ("bracket double outputs", '${{ needs["build"]["outputs"]["x"] }}'),
        ):
            with self.subTest(case=label):
                broken = head + "  updater-manifest:\n" + tail.replace(
                    "          RELEASE_TAG: ${{ github.event.inputs.tag || github.ref_name }}",
                    f"          RELEASE_TAG: {expr}",
                    1,
                )
                errors = checker.check_workflow_text(broken)
                self.assertTrue(any("skipped or non-needed job" in e for e in errors), errors)

    def test_regression_commented_out_upload_and_wrong_latest_flag_fail(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)

        commented_upload = head + "  updater-manifest:\n" + tail.replace(
            '          gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber',
            '          # gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber',
            1,
        )
        errors = checker.check_workflow_text(commented_upload)
        self.assertTrue(any("missing effective guards" in e for e in errors), errors)

        # Turning --latest into --latest=false must not match standalone --latest.
        wrong_latest = head + "  updater-manifest:\n" + tail.replace(
            'gh release edit "$target_cli_tag" --repo "$GITHUB_REPOSITORY" --latest',
            'gh release edit "$target_cli_tag" --repo "$GITHUB_REPOSITORY" --latest=false',
            1,
        )
        errors = checker.check_workflow_text(wrong_latest)
        self.assertTrue(any("standalone '--latest'" in e for e in errors), errors)

    def test_regression_shell_interpolation_jq_without_slurp_and_permissions_fail(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)

        interp = head + "  updater-manifest:\n" + tail.replace(
            '--repo "$GITHUB_REPOSITORY"',
            '--repo "${{ github.repository }}"',
            1,
        )
        self.assertTrue(
            any("interpolates GitHub Actions expression" in e for e in checker.check_workflow_text(interp))
        )

        no_slurp = head + "  updater-manifest:\n" + tail.replace("jq -se ", "jq -e ", 1)
        self.assertTrue(
            any("missing effective guards" in e for e in checker.check_workflow_text(no_slurp))
        )

        widened = head + "  updater-manifest:\n" + tail.replace(
            "    permissions:\n      contents: write\n",
            "    permissions:\n      contents: write\n      actions: write\n",
            1,
        )
        self.assertTrue(
            any("updater-manifest.permissions" in e for e in checker.check_workflow_text(widened))
        )


class UpdaterManifestShellHarnessTests(unittest.TestCase):
    """Execute actual updater-manifest bash steps against a strict default-deny mock gh."""

    @classmethod
    def setUpClass(cls):
        cls.workflow = checker.parse_workflow_yaml(REPO_WORKFLOW.read_text(encoding="utf-8"))
        steps = cls.workflow["jobs"]["updater-manifest"]["steps"]
        cls.republish_run = steps[0]["run"]
        cls.restore_run = steps[1]["run"]
        cls.has_jq = shutil.which("jq") is not None

    def _run_step(self, script: str, *, env_extra: dict[str, str]):
        # Strict default-deny mock gh: validates exact subcommands, flags, and arg counts.
        mock_gh = r"""
gh() {
  printf '%s\n' "$*" >> "$GH_TRACE"
  if [[ "$1" == "release" && "$2" == "download" ]]; then
    if [[ "$#" -ne 9 || "$4" != "--repo" || "$5" != "$GITHUB_REPOSITORY" || \
          "$6" != "--pattern" || "$7" != "latest.json" || \
          "$8" != "--output" || "$9" != "latest.json" ]]; then
      echo "unexpected gh release download args: $*" >&2
      return 99
    fi
    if [[ "${MOCK_DOWNLOAD_FAIL:-0}" == "1" ]]; then
      echo "gh: Not Found (HTTP 404)" >&2
      return 1
    fi
    printf '%s' "$MOCK_MANIFEST" > latest.json
    return 0
  fi

  if [[ "$1" == "api" && "$2" == "repos/$GITHUB_REPOSITORY/releases/tags/desktop-updater" && "$#" -eq 2 ]]; then
    case "${MOCK_UPDATER_STATUS:-200}" in
      200)
        printf '%s' "$MOCK_UPDATER_RELEASE_JSON"
        return 0
        ;;
      404)
        echo "gh: Not Found (HTTP 404)" >&2
        return 1
        ;;
      500)
        echo "gh: Internal Server Error (HTTP 500)" >&2
        return 1
        ;;
      403)
        echo "gh: Forbidden (HTTP 403)" >&2
        return 1
        ;;
      *)
        return 98
        ;;
    esac
  fi

  if [[ "$1" == "api" && "$2" == "-H" && "$3" == "Accept: application/octet-stream" && \
        "$4" == "repos/$GITHUB_REPOSITORY/releases/assets/"* && "$#" -eq 4 ]]; then
    if [[ "${MOCK_CURRENT_ASSET_FAIL:-0}" == "1" ]]; then
      echo "gh: Internal Server Error (HTTP 500)" >&2
      return 1
    fi
    printf '%s' "$MOCK_CURRENT_MANIFEST"
    return 0
  fi

  if [[ "$1" == "release" && "$2" == "create" && "$3" == "desktop-updater" ]]; then
    if [[ "$#" -ne 10 || "$4" != "--repo" || "$5" != "$GITHUB_REPOSITORY" || \
          "$6" != "--prerelease" || "$7" != "--title" || "$9" != "--notes" ]]; then
      echo "unexpected gh release create args: $*" >&2
      return 99
    fi
    if [[ "${MOCK_CREATE_FAIL:-0}" == "1" ]]; then
      echo "gh: create failed (HTTP 500)" >&2
      return 1
    fi
    return 0
  fi

  if [[ "$1" == "release" && "$2" == "upload" && "$3" == "desktop-updater" ]]; then
    if [[ "$#" -ne 7 || "$4" != "latest.json" || "$5" != "--repo" || \
          "$6" != "$GITHUB_REPOSITORY" || "$7" != "--clobber" ]]; then
      echo "unexpected gh release upload args: $*" >&2
      return 99
    fi
    if [[ "${MOCK_UPLOAD_FAIL:-0}" == "1" ]]; then
      echo "gh: upload failed (HTTP 500)" >&2
      return 1
    fi
    return 0
  fi

  if [[ "$1" == "api" && "$2" == "repos/$GITHUB_REPOSITORY/releases/latest" && "$#" -eq 2 ]]; then
    case "${MOCK_LATEST_STATUS:-200}" in
      200)
        printf '%s' "$MOCK_LATEST_JSON"
        return 0
        ;;
      404)
        echo "gh: Not Found (HTTP 404)" >&2
        return 1
        ;;
      500)
        echo "gh: Internal Server Error (HTTP 500)" >&2
        return 1
        ;;
      *)
        return 98
        ;;
    esac
  fi

  if [[ "$1" == "api" && "$2" == "--paginate" && "$3" == "--slurp" && \
        "$4" == "repos/$GITHUB_REPOSITORY/releases?per_page=100" && "$#" -eq 4 ]]; then
    if [[ "${MOCK_RELEASES_FAIL:-0}" == "1" ]]; then
      echo "gh: Internal Server Error (HTTP 500)" >&2
      return 1
    fi
    printf '%s' "$MOCK_RELEASES_JSON"
    return 0
  fi

  if [[ "$1" == "release" && "$2" == "edit" ]]; then
    if [[ "$#" -ne 6 || "$4" != "--repo" || "$5" != "$GITHUB_REPOSITORY" || \
          ( "$6" != "--latest" && "$6" != "--latest=false" ) ]]; then
      echo "unexpected gh release edit args: $*" >&2
      return 99
    fi
    return 0
  fi

  echo "denied unknown gh command: $*" >&2
  return 99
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
                MOCK_MANIFEST="",
                MOCK_UPDATER_RELEASE_JSON=json.dumps(
                    {"assets": [{"id": 777, "name": "latest.json", "state": "uploaded"}]}
                ),
                MOCK_CURRENT_MANIFEST="",
                MOCK_LATEST_JSON=json.dumps({"tag_name": "desktop-v1.89.0"}),
                MOCK_RELEASES_JSON=json.dumps([[]]),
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

    def test_delayed_older_release_after_newer_preserves_desktop_and_cli_pointers(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        manifest_a = json.dumps(build_nine_platform_manifest("1.89.0"))
        manifest_b = json.dumps(build_nine_platform_manifest("1.90.0"))

        res1, calls1 = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": manifest_a,
                "MOCK_UPDATER_STATUS": "200",
                "MOCK_CURRENT_MANIFEST": manifest_b,
            },
        )
        self.assertEqual(res1.returncode, 0, res1.stderr)
        self.assertIn("Preserving newer desktop-updater manifest v1.90.0 over delayed v1.89.0", res1.stdout)
        self.assertEqual(
            calls1,
            [
                "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                "api repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
            ],
        )

        res2, calls2 = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_LATEST_STATUS": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "v1.90.0"}),
            },
        )
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertIn("preserving current Latest", res2.stdout)
        self.assertEqual(calls2, ["api repos/zhixuli0406/DuDuClaw/releases/latest"])

    def test_cli_ahead_only_updates_desktop_manifest_and_preserves_cli_latest(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        manifest_cur = json.dumps(build_nine_platform_manifest("1.88.0"))
        manifest_new = json.dumps(build_nine_platform_manifest("1.89.0"))

        res1, calls1 = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": manifest_new,
                "MOCK_UPDATER_STATUS": "200",
                "MOCK_CURRENT_MANIFEST": manifest_cur,
            },
        )
        self.assertEqual(res1.returncode, 0, res1.stderr)
        self.assertEqual(
            calls1,
            [
                "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                "api repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
                "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
            ],
        )

        res2, calls2 = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_LATEST_STATUS": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "v1.90.0"}),
            },
        )
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertEqual(calls2, ["api repos/zhixuli0406/DuDuClaw/releases/latest"])

    def test_same_version_rerun_numeric_upgrade_and_initial_404_creation(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")

        # Same-version rerun (1.89.0 -> 1.89.0) must allow --clobber.
        m189 = json.dumps(build_nine_platform_manifest("1.89.0"))
        res_same, calls_same = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": m189,
                "MOCK_UPDATER_STATUS": "200",
                "MOCK_CURRENT_MANIFEST": m189,
            },
        )
        self.assertEqual(res_same.returncode, 0, res_same.stderr)
        self.assertEqual(
            calls_same[-1],
            "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
        )

        # Numeric semver upgrade (1.9.0 -> 1.10.0) must NOT treat "1.10.0" < "1.9.0".
        m19 = json.dumps(build_nine_platform_manifest("1.9.0"))
        m110 = json.dumps(build_nine_platform_manifest("1.10.0"))
        res_num, calls_num = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.10.0",
                "MOCK_MANIFEST": m110,
                "MOCK_UPDATER_STATUS": "200",
                "MOCK_CURRENT_MANIFEST": m19,
            },
        )
        self.assertEqual(res_num.returncode, 0, res_num.stderr)
        self.assertEqual(
            calls_num[-1],
            "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
        )

        # Numeric semver delayed downgrade (1.9.0 < 1.10.0) must preserve 1.10.0.
        res_delay_num, calls_delay_num = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.9.0",
                "MOCK_MANIFEST": m19,
                "MOCK_UPDATER_STATUS": "200",
                "MOCK_CURRENT_MANIFEST": m110,
            },
        )
        self.assertEqual(res_delay_num.returncode, 0, res_delay_num.stderr)
        self.assertIn("Preserving newer desktop-updater manifest v1.10.0 over delayed v1.9.0", res_delay_num.stdout)
        self.assertFalse(any("release upload" in c for c in calls_delay_num), calls_delay_num)

        # Existing desktop-updater release with 0 assets uploads directly.
        res_empty, calls_empty = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": m189,
                "MOCK_UPDATER_STATUS": "200",
                "MOCK_UPDATER_RELEASE_JSON": json.dumps({"assets": []}),
            },
        )
        self.assertEqual(res_empty.returncode, 0, res_empty.stderr)
        self.assertEqual(
            calls_empty,
            [
                "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                "api repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
            ],
        )

        # Explicit HTTP 404 creates --prerelease desktop-updater then uploads.
        res_404, calls_404 = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": m189,
                "MOCK_UPDATER_STATUS": "404",
            },
        )
        self.assertEqual(res_404.returncode, 0, res_404.stderr)
        self.assertEqual(len(calls_404), 4, calls_404)
        self.assertTrue(
            calls_404[2].startswith("release create desktop-updater --repo zhixuli0406/DuDuClaw --prerelease "),
            calls_404,
        )
        self.assertEqual(
            calls_404[3],
            "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
        )

    def test_republish_fails_closed_on_double_json_api_errors_and_bad_manifests(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        valid_obj = build_nine_platform_manifest("1.89.0")
        valid_json = json.dumps(valid_obj)
        double_json = valid_json + "\n" + valid_json
        bad_url_obj = build_nine_platform_manifest("1.89.0")
        bad_url_obj["platforms"]["linux-x86_64-deb"]["url"] += "?evil=1"
        blank_sig_obj = build_nine_platform_manifest("1.89.0")
        blank_sig_obj["platforms"]["darwin-aarch64"]["signature"] = "   "

        bad_cases = (
            ("invalid tag prefix", {"RELEASE_TAG": "v1.89.0", "MOCK_MANIFEST": valid_json}),
            ("leading zero tag", {"RELEASE_TAG": "desktop-v1.089.0", "MOCK_MANIFEST": valid_json}),
            ("download failure", {"MOCK_DOWNLOAD_FAIL": "1"}),
            ("concatenated double json new", {"MOCK_MANIFEST": double_json, "MOCK_UPDATER_STATUS": "404"}),
            ("wrong version new", {"MOCK_MANIFEST": json.dumps(build_nine_platform_manifest("1.88.0")), "MOCK_UPDATER_STATUS": "404"}),
            ("empty platforms", {"MOCK_MANIFEST": json.dumps({"version": "1.89.0", "platforms": {}}), "MOCK_UPDATER_STATUS": "404"}),
            ("query in platform url", {"MOCK_MANIFEST": json.dumps(bad_url_obj), "MOCK_UPDATER_STATUS": "404"}),
            ("blank signature", {"MOCK_MANIFEST": json.dumps(blank_sig_obj), "MOCK_UPDATER_STATUS": "404"}),
            ("desktop-updater HTTP 500", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "500"}),
            ("desktop-updater HTTP 403", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "403"}),
            ("create desktop-updater HTTP 500", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "404", "MOCK_CREATE_FAIL": "1"}),
            ("upload latest.json HTTP 500", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "200", "MOCK_UPDATER_RELEASE_JSON": json.dumps({"assets": []}), "MOCK_UPLOAD_FAIL": "1"}),
            ("current asset download 500", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "200", "MOCK_CURRENT_ASSET_FAIL": "1"}),
            ("current manifest corrupt json", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "200", "MOCK_CURRENT_MANIFEST": "{bad"}),
            ("current manifest double json", {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_STATUS": "200", "MOCK_CURRENT_MANIFEST": double_json}),
            (
                "multiple latest.json assets",
                {
                    "MOCK_MANIFEST": valid_json,
                    "MOCK_UPDATER_STATUS": "200",
                    "MOCK_UPDATER_RELEASE_JSON": json.dumps(
                        {
                            "assets": [
                                {"id": 1, "name": "latest.json", "state": "uploaded"},
                                {"id": 2, "name": "latest.json", "state": "uploaded"},
                            ]
                        }
                    ),
                },
            ),
        )
        for label, extra in bad_cases:
            with self.subTest(case=label):
                res, calls = self._run_step(self.republish_run, env_extra=extra)
                self.assertNotEqual(res.returncode, 0, f"expected failure for {label}")
                if label == "create desktop-updater HTTP 500":
                    self.assertFalse(any("release upload" in c for c in calls), calls)
                elif label != "upload latest.json HTTP 500":
                    self.assertFalse(
                        any("release upload" in c or "release create" in c for c in calls),
                        f"mutated desktop-updater on {label}: {calls}",
                    )

    def test_restore_latest_step_handoff_highest_cli_unmark_and_fail_closed(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")

        # 1. Desktop holds Latest; highest published CLI is v1.10.0 (ignoring draft v1.99.0 and prerelease v2.0.0).
        releases_pages = [
            [
                {"tag_name": "v1.9.0", "draft": False, "prerelease": False},
                {"tag_name": "v1.99.0", "draft": True, "prerelease": False},
            ],
            [
                {"tag_name": "v1.10.0", "draft": False, "prerelease": False},
                {"tag_name": "v2.0.0", "draft": False, "prerelease": True},
                {"tag_name": "desktop-v1.9.0", "draft": False, "prerelease": False},
            ],
        ]
        res_hi, calls_hi = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.9.0",
                "MOCK_LATEST_STATUS": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "desktop-v1.9.0"}),
                "MOCK_RELEASES_JSON": json.dumps(releases_pages),
            },
        )
        self.assertEqual(res_hi.returncode, 0, res_hi.stderr)
        self.assertEqual(
            calls_hi,
            [
                "api repos/zhixuli0406/DuDuClaw/releases/latest",
                "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                "release edit v1.10.0 --repo zhixuli0406/DuDuClaw --latest",
            ],
        )

        # 2. Desktop holds Latest; no published CLI exists -> unmark desktop release.
        res_none, calls_none = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_LATEST_STATUS": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "desktop-v1.89.0"}),
                "MOCK_RELEASES_JSON": json.dumps(
                    [[{"tag_name": "v1.89.0", "draft": True, "prerelease": False}]]
                ),
            },
        )
        self.assertEqual(res_none.returncode, 0, res_none.stderr)
        self.assertEqual(
            calls_none[-1],
            "release edit desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --latest=false",
        )

        # 3. /releases/latest returns HTTP 404 -> no mutation, exits 0.
        res_404, calls_404 = self._run_step(
            self.restore_run,
            env_extra={"MOCK_LATEST_STATUS": "404"},
        )
        self.assertEqual(res_404.returncode, 0, res_404.stderr)
        self.assertEqual(calls_404, ["api repos/zhixuli0406/DuDuClaw/releases/latest"])

        # 4. Non-404 /releases/latest error or /releases failure -> fail closed, no edit.
        for label, extra in (
            ("latest HTTP 500", {"MOCK_LATEST_STATUS": "500"}),
            ("latest double json", {"MOCK_LATEST_STATUS": "200", "MOCK_LATEST_JSON": '{"tag_name":"desktop-v1.89.0"}\n{"tag_name":"desktop-v1.89.0"}'}),
            ("releases list HTTP 500", {"MOCK_LATEST_STATUS": "200", "MOCK_RELEASES_FAIL": "1"}),
            ("invalid tag", {"RELEASE_TAG": "v1.89.0"}),
        ):
            with self.subTest(case=label):
                res_err, calls_err = self._run_step(self.restore_run, env_extra=extra)
                self.assertNotEqual(res_err.returncode, 0, f"expected failure for {label}")
                self.assertFalse(any("release edit" in c for c in calls_err), calls_err)


if __name__ == "__main__":
    unittest.main()
