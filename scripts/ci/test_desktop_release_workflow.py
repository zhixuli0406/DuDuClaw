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
            'double: "line1\\n\\u0041\\U00000042"\n'
            "inline: [a, 'b', \"c\"]\n"
        )
        parsed = checker.parse_workflow_yaml(doc)
        self.assertEqual(parsed["folded"], "first line second line")
        self.assertEqual(parsed["single"], "it's ok")
        self.assertEqual(parsed["double"], "line1\nAB")
        self.assertEqual(parsed["inline"], ["a", "b", "c"])

    def test_out_of_range_and_surrogate_unicode_escapes_return_structured_error(self):
        for label, doc in (
            ("above 0x10FFFF", 'name: "\\U00110000"\n'),
            ("surrogate codepoint", 'name: "\\uD800"\n'),
        ):
            with self.subTest(case=label):
                with self.assertRaisesRegex(checker.WorkflowParseError, "out-of-range or surrogate"):
                    checker.parse_workflow_yaml(doc)
                errors = checker.check_workflow_text(doc)
                self.assertEqual(len(errors), 1)
                self.assertIn("out-of-range or surrogate", errors[0])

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

    def test_wrong_types_including_list_step_name_return_structured_errors(self):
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

        # 3. updater-manifest step.name as a list must NOT raise TypeError in set().
        list_name = workflow_text.replace(
            "      - name: Republish latest.json under the desktop-updater tag\n",
            "      - name: [republish]\n",
            1,
        )
        errors = checker.check_workflow_text(list_name)
        self.assertTrue(any("steps[0].name must be a string" in e for e in errors), errors)

        # 4. Extra needs on updater-manifest.
        extra_needs = workflow_text.replace(
            "  updater-manifest:\n    needs: publish\n",
            "  updater-manifest:\n    needs: [publish, build]\n",
            1,
        )
        errors = checker.check_workflow_text(extra_needs)
        self.assertTrue(any("updater-manifest.needs must be ['publish']" in e for e in errors), errors)


class ExpressionEvaluatorTests(unittest.TestCase):
    def test_unary_not_binds_tighter_than_equality_and_rejects_mixed_types(self):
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

    def test_null_mixed_type_comparisons_are_rejected_and_null_eq_null_is_true(self):
        self.assertTrue(
            checker.evaluate_job_condition(
                "${{ !cancelled() && null == null }}",
                event_name="push",
                inputs={},
                needs_results={},
                ancestor_results={},
                workflow_cancelled=False,
            )
        )
        for expr in (
            "${{ !cancelled() && null == false }}",
            "${{ !cancelled() && null == 'null' }}",
            "${{ !cancelled() && null == '' }}",
            "${{ !cancelled() && inputs.publish_only == false }}",
        ):
            with self.subTest(expr=expr):
                with self.assertRaisesRegex(checker.ExpressionError, "mixed-type comparison"):
                    checker.evaluate_job_condition(
                        expr,
                        event_name="push",
                        inputs={},
                        needs_results={},
                        ancestor_results={},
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

        with_step_if = head + "  updater-manifest:\n" + tail.replace(
            "      - name: Republish latest.json under the desktop-updater tag\n",
            "      - name: Republish latest.json under the desktop-updater tag\n"
            "        if: ${{ !inputs.publish_only }}\n",
            1,
        )
        errors = checker.check_workflow_text(with_step_if)
        self.assertTrue(any("forbidden execution keys ['if']" in e for e in errors), errors)

        with_coe = head + "  updater-manifest:\n" + tail.replace(
            "      - name: Republish latest.json under the desktop-updater tag\n",
            "      - name: Republish latest.json under the desktop-updater tag\n"
            "        continue-on-error: true\n",
            1,
        )
        errors = checker.check_workflow_text(with_coe)
        self.assertTrue(any("continue-on-error" in e for e in errors), errors)

        steps_marker = "    steps:\n"
        before_steps, steps_body = tail.split(steps_marker, 1)
        second_marker = '      - name: Restore the CLI release as the repo\'s "Latest"\n'
        first_chunk, second_chunk = steps_body.split(second_marker, 1)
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

        duplicated = head + "  updater-manifest:\n" + tail + "\n" + first_step_only
        errors = checker.check_workflow_text(duplicated)
        self.assertTrue(any("duplicate step names" in e for e in errors), errors)

    def test_regression_concurrency_missing_no_queue_and_single_queue_fail(self):
        full_block = (
            "    concurrency:\n"
            "      group: desktop-updater-shared-pointers\n"
            "      cancel-in-progress: false\n"
            "      queue: max\n"
        )
        for label, replacement in (
            ("missing concurrency block", ""),
            (
                "missing queue field",
                "    concurrency:\n"
                "      group: desktop-updater-shared-pointers\n"
                "      cancel-in-progress: false\n",
            ),
            (
                "queue downgraded to single",
                "    concurrency:\n"
                "      group: desktop-updater-shared-pointers\n"
                "      cancel-in-progress: false\n"
                "      queue: single\n",
            ),
        ):
            with self.subTest(case=label):
                broken = self.workflow_text.replace(full_block, replacement, 1)
                self.assertNotEqual(broken, self.workflow_text)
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

    def test_regression_upload_before_validation_and_minisign_pin_removal_fail(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)
        upload_line = '          gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber\n'
        reordered = head + "  updater-manifest:\n" + tail.replace(upload_line, "").replace(
            "          jq -se ",
            upload_line + "          jq -se ",
            1,
        )
        errors = checker.check_workflow_text(reordered)
        self.assertTrue(
            any("must order download -> jq -se validation" in e for e in errors),
            errors,
        )

        no_minisign = self.workflow_text.replace("sha256sum --check --strict", "true")
        errors = checker.check_workflow_text(no_minisign)
        self.assertTrue(any("minisign SHA256 verification" in e for e in errors), errors)

    def test_regression_commented_out_upload_and_wrong_latest_flag_fail(self):
        head, tail = self.workflow_text.split("  updater-manifest:\n", 1)

        commented_upload = head + "  updater-manifest:\n" + tail.replace(
            '          gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber',
            '          # gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber',
            1,
        )
        errors = checker.check_workflow_text(commented_upload)
        self.assertTrue(any("missing effective guards" in e for e in errors), errors)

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

    def _run_step(
        self,
        script: str,
        *,
        env_extra: dict[str, str],
        extra_prelude: str = "",
    ):
        # Strict default-deny mock gh: validates exact subcommands, flags, and arg values.
        mock_gh = r"""
gh() {
  printf '%s\n' "$*" >> "$GH_TRACE"
  if [[ "$1" == "release" && "$2" == "download" ]]; then
    if [[ "$#" -ne 9 || "$3" != "$RELEASE_TAG" || "$4" != "--repo" || \
          "$5" != "$GITHUB_REPOSITORY" || "$6" != "--pattern" || \
          "$7" != "latest.json" || "$8" != "--output" || "$9" != "latest.json" ]]; then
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

  if [[ "$1" == "api" && "$2" == "--include" && "$3" == "repos/$GITHUB_REPOSITORY/releases/tags/desktop-updater" && "$#" -eq 3 ]]; then
    case "${MOCK_UPDATER_MODE:-200}" in
      200)
        printf 'HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n%s' "$MOCK_UPDATER_RELEASE_JSON"
        return 0
        ;;
      100_then_200)
        printf 'HTTP/1.1 100 Continue\r\n\r\nHTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n%s' "$MOCK_UPDATER_RELEASE_JSON"
        return 0
        ;;
      404)
        printf 'HTTP/2.0 404 Not Found\r\nContent-Type: application/json\r\n\r\n{"message":"Not Found"}'
        echo "gh: Not Found (HTTP 404)" >&2
        return 1
        ;;
      500_mentions_404)
        printf 'HTTP/2.0 500 Internal Server Error\r\nContent-Type: application/json\r\n\r\n{"message":"upstream HTTP 404"}'
        echo "gh: upstream HTTP 404 (HTTP 500)" >&2
        return 1
        ;;
      500_spoofed_status_in_body)
        printf 'HTTP/2.0 500 Internal Server Error\r\nContent-Type: text/plain\r\n\r\nHTTP/1.1 404 Not Found\r\n'
        echo "gh: Internal Server Error (HTTP 500)" >&2
        return 1
        ;;
      403)
        printf 'HTTP/2.0 403 Forbidden\r\nContent-Type: application/json\r\n\r\n{"message":"Forbidden"}'
        echo "gh: Forbidden (HTTP 403)" >&2
        return 1
        ;;
      transport_fail)
        echo "dial tcp: lookup api.github.com: no such host" >&2
        return 1
        ;;
      *)
        echo "unknown MOCK_UPDATER_MODE: ${MOCK_UPDATER_MODE}" >&2
        return 98
        ;;
    esac
  fi

  if [[ "$1" == "api" && "$2" == "-H" && "$3" == "Accept: application/octet-stream" && \
        "$4" == "repos/$GITHUB_REPOSITORY/releases/assets/${MOCK_EXPECTED_ASSET_ID:-777}" && "$#" -eq 4 ]]; then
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

  if [[ "$1" == "api" && "$2" == "--include" && "$3" == "repos/$GITHUB_REPOSITORY/releases/latest" && "$#" -eq 3 ]]; then
    local idx=0
    if [[ -f "$GH_LATEST_COUNT" ]]; then
      idx=$(cat "$GH_LATEST_COUNT")
    fi
    printf '%s' "$((idx + 1))" > "$GH_LATEST_COUNT"
    local mode="${MOCK_LATEST_MODE:-200}"
    local body="$MOCK_LATEST_JSON"
    if [[ "$idx" -ge 1 && -n "${MOCK_LATEST_MODE_SECOND:-}" ]]; then
      mode="$MOCK_LATEST_MODE_SECOND"
    fi
    if [[ "$idx" -ge 1 && -n "${MOCK_LATEST_JSON_SECOND:-}" ]]; then
      body="$MOCK_LATEST_JSON_SECOND"
    fi
    case "$mode" in
      200)
        printf 'HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n%s' "$body"
        return 0
        ;;
      404)
        printf 'HTTP/2.0 404 Not Found\r\nContent-Type: application/json\r\n\r\n{"message":"Not Found"}'
        echo "gh: Not Found (HTTP 404)" >&2
        return 1
        ;;
      500_mentions_404)
        printf 'HTTP/2.0 500 Internal Server Error\r\nContent-Type: application/json\r\n\r\n{"message":"upstream HTTP 404"}'
        echo "gh: upstream HTTP 404 (HTTP 500)" >&2
        return 1
        ;;
      transport_fail)
        echo "dial tcp: lookup api.github.com: no such host" >&2
        return 1
        ;;
      *)
        echo "unknown MOCK_LATEST_MODE: $mode" >&2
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
    if [[ "${MOCK_EDIT_FAIL:-0}" == "1" ]]; then
      echo "gh: edit failed (HTTP 500)" >&2
      return 1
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
            latest_count = Path(tmp) / "latest.count"
            env = dict(
                os.environ,
                GITHUB_REPOSITORY="zhixuli0406/DuDuClaw",
                RELEASE_TAG="desktop-v1.89.0",
                GH_TOKEN="mock-token",
                GH_TRACE=str(trace),
                GH_LATEST_COUNT=str(latest_count),
                MOCK_MANIFEST="",
                MOCK_UPDATER_RELEASE_JSON=json.dumps(
                    {
                        "tag_name": "desktop-updater",
                        "assets": [{"id": 777, "name": "latest.json", "state": "uploaded"}],
                    }
                ),
                MOCK_CURRENT_MANIFEST="",
                MOCK_LATEST_JSON=json.dumps({"tag_name": "desktop-v1.89.0"}),
                MOCK_RELEASES_JSON=json.dumps([[]]),
            )
            env.update(env_extra)
            result = subprocess.run(
                ["bash", "-c", mock_gh + "\n" + extra_prelude + "\n" + script],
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
                "MOCK_UPDATER_MODE": "200",
                "MOCK_CURRENT_MANIFEST": manifest_b,
            },
        )
        self.assertEqual(res1.returncode, 0, res1.stderr)
        self.assertIn("Preserving newer desktop-updater manifest v1.90.0 over delayed v1.89.0", res1.stdout)
        self.assertEqual(
            calls1,
            [
                "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                "api --include repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
            ],
        )

        res2, calls2 = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_LATEST_MODE": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "v1.90.0"}),
            },
        )
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertIn("preserving current Latest", res2.stdout)
        self.assertEqual(calls2, ["api --include repos/zhixuli0406/DuDuClaw/releases/latest"])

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
                "MOCK_UPDATER_MODE": "100_then_200",
                "MOCK_CURRENT_MANIFEST": manifest_cur,
            },
        )
        self.assertEqual(res1.returncode, 0, res1.stderr)
        self.assertEqual(
            calls1,
            [
                "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                "api --include repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
                "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
            ],
        )

        res2, calls2 = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_LATEST_MODE": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "v1.90.0"}),
            },
        )
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertEqual(calls2, ["api --include repos/zhixuli0406/DuDuClaw/releases/latest"])

    def test_same_version_rerun_numeric_upgrade_delay_and_initial_404_creation(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")

        m189 = json.dumps(build_nine_platform_manifest("1.89.0"))
        res_same, calls_same = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": m189,
                "MOCK_UPDATER_MODE": "200",
                "MOCK_CURRENT_MANIFEST": m189,
            },
        )
        self.assertEqual(res_same.returncode, 0, res_same.stderr)
        self.assertEqual(
            calls_same[-1],
            "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
        )

        m19 = json.dumps(build_nine_platform_manifest("1.9.0"))
        m110 = json.dumps(build_nine_platform_manifest("1.10.0"))
        res_num, calls_num = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.10.0",
                "MOCK_MANIFEST": m110,
                "MOCK_UPDATER_MODE": "200",
                "MOCK_CURRENT_MANIFEST": m19,
            },
        )
        self.assertEqual(res_num.returncode, 0, res_num.stderr)
        self.assertEqual(
            calls_num[-1],
            "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
        )

        res_delay_num, calls_delay_num = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.9.0",
                "MOCK_MANIFEST": m19,
                "MOCK_UPDATER_MODE": "200",
                "MOCK_CURRENT_MANIFEST": m110,
            },
        )
        self.assertEqual(res_delay_num.returncode, 0, res_delay_num.stderr)
        self.assertIn("Preserving newer desktop-updater manifest v1.10.0 over delayed v1.9.0", res_delay_num.stdout)
        self.assertFalse(any("release upload" in c for c in calls_delay_num), calls_delay_num)

        res_404, calls_404 = self._run_step(
            self.republish_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_MANIFEST": m189,
                "MOCK_UPDATER_MODE": "404",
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

    def test_republish_fails_closed_on_missing_empty_corrupt_assets_and_jq_compare_error(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        valid_json = json.dumps(build_nine_platform_manifest("1.89.0"))
        valid_cur = json.dumps(build_nine_platform_manifest("1.88.0"))

        # F2: empty assets after interrupted clobber, missing assets key, starter state,
        # wrong tag_name, and multiple assets must ALL fail closed with zero upload/create.
        f2_cases = (
            (
                "empty assets after interrupted clobber",
                {"tag_name": "desktop-updater", "assets": []},
                "exactly one uploaded latest.json asset",
            ),
            (
                "missing assets field",
                {"tag_name": "desktop-updater"},
                "invalid desktop-updater release response",
            ),
            (
                "wrong release tag_name",
                {"tag_name": "other-tag", "assets": [{"id": 777, "name": "latest.json", "state": "uploaded"}]},
                "invalid desktop-updater release response",
            ),
            (
                "starter incomplete asset state",
                {"tag_name": "desktop-updater", "assets": [{"id": 777, "name": "latest.json", "state": "starter"}]},
                "exactly one uploaded latest.json asset",
            ),
            (
                "multiple latest.json assets",
                {
                    "tag_name": "desktop-updater",
                    "assets": [
                        {"id": 1, "name": "latest.json", "state": "uploaded"},
                        {"id": 2, "name": "latest.json", "state": "uploaded"},
                    ],
                },
                "exactly one uploaded latest.json asset",
            ),
        )
        for label, release_obj, diag in f2_cases:
            with self.subTest(case=label):
                res, calls = self._run_step(
                    self.republish_run,
                    env_extra={
                        "MOCK_MANIFEST": valid_json,
                        "MOCK_UPDATER_MODE": "200",
                        "MOCK_UPDATER_RELEASE_JSON": json.dumps(release_obj),
                    },
                )
                self.assertNotEqual(res.returncode, 0)
                self.assertNotEqual(res.returncode, 99, res.stderr)
                self.assertIn(diag, res.stderr)
                self.assertEqual(
                    calls,
                    [
                        "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                        "api --include repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                    ],
                )

        # F2: jq version comparison error must NOT fall through to upload.
        jq_fail_prelude = r"""
jq() {
  if [[ "$1" == "-rn" ]]; then
    echo "simulated jq comparison failure" >&2
    return 5
  fi
  command jq "$@"
}
export -f jq
"""
        res_jq, calls_jq = self._run_step(
            self.republish_run,
            env_extra={
                "MOCK_MANIFEST": valid_json,
                "MOCK_UPDATER_MODE": "200",
                "MOCK_CURRENT_MANIFEST": valid_cur,
            },
            extra_prelude=jq_fail_prelude,
        )
        self.assertEqual(res_jq.returncode, 5)
        self.assertIn("simulated jq comparison failure", res_jq.stderr)
        self.assertFalse(any("release upload" in c for c in calls_jq), calls_jq)

    def test_republish_fails_closed_on_invalid_tags_http_errors_and_bad_manifests(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")
        valid_json = json.dumps(build_nine_platform_manifest("1.89.0"))
        double_json = valid_json + "\n" + valid_json

        # F7: Invalid tags (including leading-zero 1.089.0 paired with matching 1.089.0 manifest)
        # must fail immediately with ZERO gh calls.
        for label, bad_tag, manifest_ver in (
            ("invalid tag prefix", "v1.89.0", "1.89.0"),
            ("leading zero tag with matching manifest", "desktop-v1.089.0", "1.089.0"),
            ("shell metachar tag", "desktop-v1.89.0;id", "1.89.0"),
        ):
            with self.subTest(case=label):
                res, calls = self._run_step(
                    self.republish_run,
                    env_extra={
                        "RELEASE_TAG": bad_tag,
                        "MOCK_MANIFEST": json.dumps(build_nine_platform_manifest(manifest_ver)),
                    },
                )
                self.assertNotEqual(res.returncode, 0)
                self.assertNotEqual(res.returncode, 99, res.stderr)
                self.assertEqual(calls, [], f"expected zero gh calls for {label}, got {calls}")

        bad_host_obj = build_nine_platform_manifest("1.89.0")
        bad_host_obj["platforms"]["windows-x86_64"]["url"] = (
            "https://evil.example/zhixuli0406/DuDuClaw/releases/download/desktop-v1.89.0/DuDuClaw.msi"
        )
        bad_url_obj = build_nine_platform_manifest("1.89.0")
        bad_url_obj["platforms"]["linux-x86_64-deb"]["url"] += "?evil=1"
        blank_sig_obj = build_nine_platform_manifest("1.89.0")
        blank_sig_obj["platforms"]["darwin-aarch64"]["signature"] = "   "

        # Manifest validation failures must stop right after download (1 gh call).
        for label, payload in (
            ("concatenated double json new", double_json),
            ("wrong version new", json.dumps(build_nine_platform_manifest("1.88.0"))),
            ("empty platforms", json.dumps({"version": "1.89.0", "platforms": {}})),
            ("wrong url host", json.dumps(bad_host_obj)),
            ("query in platform url", json.dumps(bad_url_obj)),
            ("blank signature", json.dumps(blank_sig_obj)),
        ):
            with self.subTest(case=label):
                res, calls = self._run_step(
                    self.republish_run,
                    env_extra={"MOCK_MANIFEST": payload, "MOCK_UPDATER_MODE": "404"},
                )
                self.assertNotEqual(res.returncode, 0)
                self.assertNotEqual(res.returncode, 99, res.stderr)
                self.assertEqual(
                    calls,
                    [
                        "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json"
                    ],
                )

        # F4: HTTP 500 mentioning HTTP 404, spoofed body status line, 403, and transport failure.
        for label, mode, expected_err in (
            ("500 with HTTP 404 text in body and stderr", "500_mentions_404", "Unexpected HTTP status 500"),
            ("500 with spoofed HTTP/1.1 404 line in body", "500_spoofed_status_in_body", "Unexpected HTTP status 500"),
            ("HTTP 403 forbidden", "403", "Unexpected HTTP status 403"),
            ("transport failure with no status line", "transport_fail", "no such host"),
        ):
            with self.subTest(case=label):
                res, calls = self._run_step(
                    self.republish_run,
                    env_extra={"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_MODE": mode},
                )
                self.assertNotEqual(res.returncode, 0)
                self.assertNotEqual(res.returncode, 99, res.stderr)
                self.assertIn(expected_err, res.stderr)
                self.assertEqual(
                    calls,
                    [
                        "release download desktop-v1.89.0 --repo zhixuli0406/DuDuClaw --pattern latest.json --output latest.json",
                        "api --include repos/zhixuli0406/DuDuClaw/releases/tags/desktop-updater",
                    ],
                )

        # Current manifest download / parse errors and create / upload errors.
        for label, extra, expected_last in (
            (
                "current asset download 500",
                {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_MODE": "200", "MOCK_CURRENT_ASSET_FAIL": "1"},
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
            ),
            (
                "current manifest corrupt json",
                {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_MODE": "200", "MOCK_CURRENT_MANIFEST": "{bad"},
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
            ),
            (
                "current manifest double json",
                {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_MODE": "200", "MOCK_CURRENT_MANIFEST": double_json},
                "api -H Accept: application/octet-stream repos/zhixuli0406/DuDuClaw/releases/assets/777",
            ),
            (
                "create desktop-updater HTTP 500",
                {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_MODE": "404", "MOCK_CREATE_FAIL": "1"},
                "release create desktop-updater",
            ),
            (
                "upload latest.json HTTP 500",
                {"MOCK_MANIFEST": valid_json, "MOCK_UPDATER_MODE": "404", "MOCK_UPLOAD_FAIL": "1"},
                "release upload desktop-updater latest.json --repo zhixuli0406/DuDuClaw --clobber",
            ),
        ):
            with self.subTest(case=label):
                res, calls = self._run_step(self.republish_run, env_extra=extra)
                self.assertNotEqual(res.returncode, 0)
                self.assertNotEqual(res.returncode, 99, res.stderr)
                self.assertTrue(calls and calls[-1].startswith(expected_last), calls)

    def test_restore_latest_step_reread_race_validation_edit_failure_and_http_errors(self):
        if not self.has_jq:
            self.skipTest("jq not available in PATH")

        # 1. Desktop holds Latest; highest published CLI is v1.10.0; re-read confirms unchanged.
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
                "MOCK_LATEST_MODE": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "desktop-v1.9.0"}),
                "MOCK_RELEASES_JSON": json.dumps(releases_pages),
            },
        )
        self.assertEqual(res_hi.returncode, 0, res_hi.stderr)
        self.assertEqual(
            calls_hi,
            [
                "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                "release edit v1.10.0 --repo zhixuli0406/DuDuClaw --latest",
            ],
        )

        # 2. F3: Latest changes during pagination (concurrent CLI v1.11.0) -> preserve, zero edit calls.
        res_race, calls_race = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.9.0",
                "MOCK_LATEST_MODE": "200",
                "MOCK_LATEST_JSON": json.dumps({"tag_name": "desktop-v1.9.0"}),
                "MOCK_LATEST_MODE_SECOND": "200",
                "MOCK_LATEST_JSON_SECOND": json.dumps({"tag_name": "v1.11.0"}),
                "MOCK_RELEASES_JSON": json.dumps(releases_pages),
            },
        )
        self.assertEqual(res_race.returncode, 0, res_race.stderr)
        self.assertIn("Repository Latest changed to v1.11.0 during lookup", res_race.stdout)
        self.assertEqual(
            calls_race,
            [
                "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
            ],
        )

        # 3. Desktop holds Latest; no published CLI exists -> unmark desktop release.
        res_none, calls_none = self._run_step(
            self.restore_run,
            env_extra={
                "RELEASE_TAG": "desktop-v1.89.0",
                "MOCK_LATEST_MODE": "200",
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

        # 4. /releases/latest returns real HTTP 404 -> no mutation, exits 0.
        res_404, calls_404 = self._run_step(
            self.restore_run,
            env_extra={"MOCK_LATEST_MODE": "404"},
        )
        self.assertEqual(res_404.returncode, 0, res_404.stderr)
        self.assertEqual(calls_404, ["api --include repos/zhixuli0406/DuDuClaw/releases/latest"])

        # 5. F3 + F4 + F7 failure cases: non-array page [null], missing fields, edit failure,
        #    500 mentioning HTTP 404, transport failure, double JSON, invalid tag.
        fail_cases = (
            (
                "invalid tag zero gh calls",
                {"RELEASE_TAG": "v1.89.0"},
                [],
                "",
            ),
            (
                "latest 500 with HTTP 404 text",
                {"MOCK_LATEST_MODE": "500_mentions_404"},
                ["api --include repos/zhixuli0406/DuDuClaw/releases/latest"],
                "Unexpected HTTP status 500",
            ),
            (
                "latest transport failure",
                {"MOCK_LATEST_MODE": "transport_fail"},
                ["api --include repos/zhixuli0406/DuDuClaw/releases/latest"],
                "no such host",
            ),
            (
                "latest double json",
                {
                    "MOCK_LATEST_MODE": "200",
                    "MOCK_LATEST_JSON": '{"tag_name":"desktop-v1.89.0"}\n{"tag_name":"desktop-v1.89.0"}',
                },
                ["api --include repos/zhixuli0406/DuDuClaw/releases/latest"],
                "invalid /releases/latest response",
            ),
            (
                "non-array page [null]",
                {"MOCK_LATEST_MODE": "200", "MOCK_RELEASES_JSON": "[null]"},
                [
                    "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                    "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                ],
                "invalid /releases response",
            ),
            (
                "missing draft/prerelease fields in release entry",
                {"MOCK_LATEST_MODE": "200", "MOCK_RELEASES_JSON": '[[{"tag_name":"v1.89.0"}]]'},
                [
                    "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                    "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                ],
                "invalid release entry",
            ),
            (
                "releases list HTTP 500",
                {"MOCK_LATEST_MODE": "200", "MOCK_RELEASES_FAIL": "1"},
                [
                    "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                    "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                ],
                "HTTP 500",
            ),
            (
                "gh release edit fails",
                {
                    "RELEASE_TAG": "desktop-v1.9.0",
                    "MOCK_LATEST_MODE": "200",
                    "MOCK_LATEST_JSON": json.dumps({"tag_name": "desktop-v1.9.0"}),
                    "MOCK_RELEASES_JSON": json.dumps(releases_pages),
                    "MOCK_EDIT_FAIL": "1",
                },
                [
                    "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                    "api --paginate --slurp repos/zhixuli0406/DuDuClaw/releases?per_page=100",
                    "api --include repos/zhixuli0406/DuDuClaw/releases/latest",
                    "release edit v1.10.0 --repo zhixuli0406/DuDuClaw --latest",
                ],
                "edit failed",
            ),
        )
        for label, extra, expected_calls, expected_diag in fail_cases:
            with self.subTest(case=label):
                res_err, calls_err = self._run_step(self.restore_run, env_extra=extra)
                self.assertNotEqual(res_err.returncode, 0, f"expected failure for {label}")
                self.assertNotEqual(res_err.returncode, 99, res_err.stderr)
                self.assertEqual(calls_err, expected_calls, calls_err)
                if expected_diag:
                    self.assertIn(expected_diag, res_err.stderr)


if __name__ == "__main__":
    unittest.main()
