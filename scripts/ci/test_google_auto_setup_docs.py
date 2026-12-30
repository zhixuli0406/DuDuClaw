#!/usr/bin/env python3
"""Regression tests for scripts/ci/check_google_auto_setup_docs.py.

Pure Python 3 stdlib unittest suite; 100% ASCII source.
Covers positive baseline plus all P1-1..P1-7 and P2-1..P2-7 adversarial cases.
"""
from __future__ import annotations

import importlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_google_auto_setup_docs as mod  # noqa: E402


class TestGoogleAutoSetupDocsContract(unittest.TestCase):
    """Positive and negative regression coverage for RM-247 trilingual docs."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.base_docs = {
            lang: (mod.ROOT / rel_path).read_text(encoding="utf-8")
            for lang, rel_path in mod.DOC_PATHS.items()
        }
        cls.base_indexes = {
            rel_path: (mod.ROOT / rel_path).read_text(encoding="utf-8")
            for rel_path in mod.INDEX_CONFIG
        }

    def test_01_live_repository_passes(self) -> None:
        self.assertEqual(mod.check_repository(), [])

    def test_02_source_scripts_are_pure_ascii(self) -> None:
        for script_name in ("check_google_auto_setup_docs.py", "test_google_auto_setup_docs.py"):
            raw = (Path(__file__).resolve().parent / script_name).read_bytes()
            self.assertTrue(raw.isascii(), f"{script_name} must be 100% ASCII")

    def test_03_l3_switcher_missing_prerelease_clause_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "> Planned for `v1.90.0` (Pre-Release Specification \u2014 not available in `v1.89.0`)",
            "> Planned for `v1.90.0`",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("L3 language-switcher" in e for e in errors), errors)

    def test_04_l5_banner_html_comment_bypass_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "> **Status: Planned Pre-Release specification (`RM-247`); underlying components are implemented on an independent branch, while default desktop wizard wiring (`autoBuilderRuntime`) and acceptance remain pending. Not available in the current `v1.89.0` release.**",
            "<!-- > **Status: Planned Pre-Release specification (`RM-247`); underlying components are implemented on an independent branch, while default desktop wizard wiring (`autoBuilderRuntime`) and acceptance remain pending. Not available in the current `v1.89.0` release.** -->\n> **Status: Ready now.**",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("L5 status callout" in e for e in errors), errors)

    def test_05_affirmative_v189_wording_rejected_all_locales(self) -> None:
        samples = {
            "en": "\nThis feature is now available in `v1.89.0`.\n",
            "zh-TW": "\n\u6b64\u529f\u80fd\u5728 `v1.89.0` \u5df2\u958b\u653e\u4f7f\u7528\u3002\n",
            "ja-JP": "\n\u3053\u306e\u6a5f\u80fd\u306f `v1.89.0` \u3067\u5229\u7528\u3067\u304d\u307e\u3059\u3002\n",
        }
        for lang, extra in samples.items():
            with self.subTest(lang=lang):
                mutated = dict(self.base_docs)
                mutated[lang] = mutated[lang] + extra
                errors = mod.check_docs(doc_overrides=mutated)
                self.assertTrue(any("misleading affirmative v1.89.0" in e for e in errors), errors)

    def test_06_section1_short_table_row_reports_error_without_index_error(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "| `v1.90.0` | `RM-247` (WP5) | Native Tauri desktop headed browser launcher (`google_headed_browser_*` 4 IPC commands), closed `BrowserFamily` enum, `main`-window-only ACL, normalized URL allowlist, and Unix `O_NOFOLLOW` downloads wipe | Planned / Pre-Release (not available in `v1.89.0`) |",
            "| `v1.90.0` | `RM-247` (WP5) |",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("section 1 table row 3 expected 4 columns, got 2" in e for e in errors), errors)

    def test_07_outline_symmetry_mismatch_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["ja-JP"] = mutated["ja-JP"] + "\n## 7. Extra Section\n\nExtra.\n"
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("H1-H3 structural outline mismatch" in e for e in errors), errors)

    def test_08_zero_exposure_single_object_substitution_rejected(self) -> None:
        # P1-6: replacing Refresh/Access Tokens with Public IDs or dropping Proxy-Authorization must fail
        # even when other bullets still mention those terms.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace("Refresh/Access Tokens (`1//...`)", "Public IDs (`1//...`)", 1)
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("Zero-Exposure non-exposure bullet" in e for e in errors), errors)

        mutated2 = dict(self.base_docs)
        mutated2["en"] = mutated2["en"].replace("`Proxy-Authorization`, ", "", 1)
        errors2 = mod.check_docs(doc_overrides=mutated2)
        self.assertTrue(any("Zero-Exposure non-exposure bullet" in e for e in errors2), errors2)

    def test_09_arbitrary_exec_path_flipped_to_permitted_rejected(self) -> None:
        # P1-6: flipping 'permanently forbidden and removed' to 'explicitly permitted' must fail.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "permanently forbidden and removed",
            "explicitly permitted",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("strict prohibition of preferred_browser_executable" in e for e in errors), errors)

    def test_10_browser_family_extra_or_missing_member_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "(`chrome`, `chromium`, `edge`, `brave`, `arc`)",
            "(`chrome`, `chromium`, `edge`, `brave`, `arc`, `safari`)",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("BrowserFamily members must be exactly" in e for e in errors), errors)

    def test_11_ipc_row_inverted_predicates_and_missing_probe_fields_rejected(self) -> None:
        # P1-6: flipping cleanup_mode == to != must fail.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            '`cleanup_mode == "secure_wipe_and_remove"`',
            '`cleanup_mode != "secure_wipe_and_remove"`',
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("IPC row 4 (cleanup)" in e for e in errors), errors)

        # P2-7: removing `supported` from probe row must fail.
        mutated2 = dict(self.base_docs)
        mutated2["en"] = mutated2["en"].replace("`supported`, `browser_family`", "`browser_family`", 1)
        errors2 = mod.check_docs(doc_overrides=mutated2)
        self.assertTrue(any("IPC row 1 (probe) security gate missing '`supported`'" in e for e in errors2), errors2)

    def test_12_rbac_is_admin_flip_and_ja_escalation_reversal_rejected(self) -> None:
        # P1-6: flipping isAdminProp !== false to === true must fail.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace("isAdminProp !== false", "isAdminProp === true", 1)
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("strict non-escalation fail-closed guard" in e for e in errors), errors)

        # P1-4: reversed Japanese escalation wording must fail.
        mutated_ja = dict(self.base_docs)
        mutated_ja["ja-JP"] = mutated_ja["ja-JP"].replace(
            "`employee`\u30fb`manager` \u3092\u7ba1\u7406\u8005\u306b\u6607\u683c\u3055\u305b\u308b\u3053\u3068\u306f\u3067\u304d\u307e\u305b\u3093",
            "`employee`\u30fb`manager` \u3078\u306e\u6a29\u9650\u6607\u683c\u306f\u4e0d\u53ef",
            1,
        )
        errors_ja = mod.check_docs(doc_overrides=mutated_ja)
        self.assertTrue(any("strict non-escalation fail-closed guard" in e for e in errors_ja), errors_ja)

        # P1-4: stale /google-authorization route must fail.
        mutated_route = dict(self.base_docs)
        mutated_route["en"] = mutated_route["en"].replace("/me/google/authorize", "/google-authorization", 1)
        errors_route = mod.check_docs(doc_overrides=mutated_route)
        self.assertTrue(any("stale route '/google-authorization'" in e for e in errors_route), errors_route)

    def test_13_state_diagram_extra_edge_deleted_failure_and_inverted_label_rejected(self) -> None:
        # P1-7: extra transition ProjectAndApis --> Completed must fail.
        mutated_extra = dict(self.base_docs)
        mutated_extra["en"] = mutated_extra["en"].replace(
            '    ProjectAndApis --> Failed: "Unexpected project or API failure"',
            '    ProjectAndApis --> Failed: "Unexpected project or API failure"\n'
            '    ProjectAndApis --> Completed: "Skip consent and OAuth"',
            1,
        )
        errors_extra = mod.check_docs(doc_overrides=mutated_extra)
        self.assertTrue(any("unexpected/unapproved transitions" in e for e in errors_extra), errors_extra)

        # P1-7: deleting a failure branch must fail.
        mutated_del = dict(self.base_docs)
        mutated_del["en"] = mutated_del["en"].replace(
            '    ZeroExposureCapture --> Failed: "ZeroExposureError such as DOWNLOAD_TIMEOUT"\n',
            "",
            1,
        )
        errors_del = mod.check_docs(doc_overrides=mutated_del)
        self.assertTrue(any("missing required transitions" in e for e in errors_del), errors_del)

        # P1-7: inverting AwaitOAuthAuth --> Completed label must fail.
        mutated_lbl = dict(self.base_docs)
        mutated_lbl["en"] = mutated_lbl["en"].replace(
            '    AwaitOAuthAuth --> Completed: "Live OAuth verification succeeded"',
            '    AwaitOAuthAuth --> Completed: "OAuth verification skipped"',
            1,
        )
        errors_lbl = mod.check_docs(doc_overrides=mutated_lbl)
        self.assertTrue(any("AwaitOAuthAuth --> Completed label" in e for e in errors_lbl), errors_lbl)

    def test_14_mermaid_truncated_edge_html_and_unclosed_fence_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            '    U -->|"Interactive auth & policy confirmation"| BROWSER',
            "    U -->",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("invalid or truncated flowchart statement" in e for e in errors), errors)

        _, _, errs_html = mod.validate_mermaid_blocks(
            "en",
            [(10, ["flowchart TB", 'subgraph G["A<br/>B"]', 'A["One"]', "A --> B"])],
        )
        self.assertTrue(any("HTML tag is not allowed" in e for e in errs_html), errs_html)
        self.assertTrue(any("unclosed subgraph" in e for e in errs_html), errs_html)

        mutated_fence = dict(self.base_docs)
        mutated_fence["en"] = mutated_fence["en"] + "\n```mermaid\nflowchart TB\nA --> B\n"
        errors_fence = mod.check_docs(doc_overrides=mutated_fence)
        self.assertTrue(any("unclosed fenced code block" in e for e in errors_fence), errors_fence)

    def test_15_vendor_ownership_boundary_locked(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(mod.VENDOR_PAIR, "Acme Corp")
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("authoritative vendor identity" in e for e in errors), errors)

    def test_16_not_verified_negative_semantics_and_missing_tauri_rejected(self) -> None:
        # P2-5: flipping owner item to affirmative 'has performed' must fail.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "The product owner has not yet performed hands-on acceptance testing or approved `v1.90.0`",
            "The product owner has performed hands-on acceptance testing and approved `v1.90.0`",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("Not-Verified negative item for owner acceptance" in e for e in errors), errors)

        # P2-5: removing src-tauri test disclosure must fail.
        mutated2 = dict(self.base_docs)
        mutated2["en"] = mutated2["en"].replace("google_headed_browser::tests", "other_tests", 1)
        errors2 = mod.check_docs(doc_overrides=mutated2)
        self.assertTrue(any("Not-Verified negative item for src-tauri Cargo" in e for e in errors2), errors2)

    def test_17_mask_inline_code_mixed_backtick_runs_and_image_exclusion(self) -> None:
        # P2-4: double backtick span containing triple backticks must not close early.
        sample = [
            (1, "See ![diagram](missing.png) and ``code ``` [fake](missing.md)`` and [real](../guides/google-setup.md)"),
            (2, "External [Google](HTTPS://console.cloud.google.com) and [Mail](MAILTO:ops@example.com)"),
        ]
        extracted = mod.extract_visible_links(sample)
        targets = [t for _, _, t in extracted]
        self.assertEqual(
            targets,
            ["../guides/google-setup.md", "HTTPS://console.cloud.google.com", "MAILTO:ops@example.com"],
        )

    def test_18_broken_same_file_and_cross_file_anchors_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"] + "\nSee [bad self](#nonexistent-anchor) and [bad cross](../guides/google-setup.md#no-such-heading).\n"
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("broken same-file anchor #nonexistent-anchor" in e for e in errors), errors)
        self.assertTrue(any("broken cross-file anchor" in e for e in errors), errors)

    def test_19_bidirectional_cross_locale_body_links_rejected(self) -> None:
        # P2-4: zh-TW linking back to English feature doc in body (outside L3 switcher) must fail!
        mutated_zh_to_en = dict(self.base_docs)
        mutated_zh_to_en["zh-TW"] = mutated_zh_to_en["zh-TW"] + "\n\u53c3\u95b1 [English](../87-google-auto-setup.md)\u3002\n"
        errors1 = mod.check_docs(doc_overrides=mutated_zh_to_en)
        self.assertTrue(any("crosses out of zh-TW locale" in e for e in errors1), errors1)

        # P2-4: ja-JP linking to English feature doc in body must fail!
        mutated_ja_to_en = dict(self.base_docs)
        mutated_ja_to_en["ja-JP"] = mutated_ja_to_en["ja-JP"] + "\n\u53c2\u7167 [English](../87-google-auto-setup.md)\u3002\n"
        errors2 = mod.check_docs(doc_overrides=mutated_ja_to_en)
        self.assertTrue(any("crosses out of ja-JP locale" in e for e in errors2), errors2)

        # P2-4: en linking to zh-TW guide in body must fail!
        mutated_en_to_zh = dict(self.base_docs)
        mutated_en_to_zh["en"] = mutated_en_to_zh["en"] + "\nSee [zh](../guides/zh-TW/google-setup.md).\n"
        errors3 = mod.check_docs(doc_overrides=mutated_en_to_zh)
        self.assertTrue(any("crosses into non-English locale" in e for e in errors3), errors3)

    def test_20_zh_tw_context_aware_glossary_positive_and_negative(self) -> None:
        allowed_lines = [
            (1, "\u90e8\u9580\u5167\u5b58\u653e\u6a94\u6848\uff0c\u8cc7\u6599\u5728\u7dda\u8def\u4e0a\u50b3\u8f38\uff0c\u4e26\u4f9d\u8cc7\u6e90\u914d\u7f6e\u6392\u7a0b\u3002"),
        ]
        self.assertEqual(mod.validate_zh_tw_language(allowed_lines), [])

        forbidden_cases = [
            ("\u9019\u4efd\u6587\u6a94\u5df2\u66f4\u65b0\u3002", "document"),
            ("\u8acb\u6aa2\u67e5\u4ee3\u7406\u914d\u7f6e\u3002", "proxy config"),
            ("\u6aa2\u67e5\u5728\u7dda\u7bc0\u9ede\u3002", "online"),
            ("\u907f\u514d\u5d4c\u5957\u7d50\u69cb\u3002", "nested"),
        ]
        for text, expected_reason in forbidden_cases:
            with self.subTest(expected_reason=expected_reason):
                errs = mod.validate_zh_tw_language([(1, text)])
                self.assertTrue(any(expected_reason in e for e in errs), errs)

    def test_21_index_blank_line_and_fenced_block_split_table_rejected(self) -> None:
        target_idx = Path("docs/features/README.md")
        # Blank line split
        mutated_blank = dict(self.base_indexes)
        mutated_blank[target_idx] = mutated_blank[target_idx].replace(
            "| 87 | [Google Account Auto-Setup",
            "\n| 87 | [Google Account Auto-Setup",
            1,
        )
        errors1 = mod.check_docs(index_overrides=mutated_blank)
        self.assertTrue(any("continuous formal Markdown table" in e for e in errors1), errors1)

        # P2-3: Fenced code block inserted between row 85 and row 87 without blank lines!
        mutated_fence = dict(self.base_indexes)
        mutated_fence[target_idx] = mutated_fence[target_idx].replace(
            "| 87 | [Google Account Auto-Setup",
            "```text\nsplit\n```\n| 87 | [Google Account Auto-Setup",
            1,
        )
        errors2 = mod.check_docs(index_overrides=mutated_fence)
        self.assertTrue(any("continuous formal Markdown table" in e for e in errors2), errors2)

    def test_22_index_whole_file_rm247_contradiction_without_filename_rejected(self) -> None:
        # P2-3: out-of-table contradiction mentioning RM-247 without filename must fail!
        target_idx = Path("docs/features/README.md")
        mutated = dict(self.base_indexes)
        mutated[target_idx] = (
            mutated[target_idx]
            + "\nNote: RM-247 Google Account Auto-Setup is now available in v1.89.0.\n"
        )
        errors = mod.check_docs(index_overrides=mutated)
        self.assertTrue(any("misleading affirmative v1.89.0 wording in index" in e for e in errors), errors)

    def test_23_index_wrong_row_number_stale_date_and_extra_link_rejected(self) -> None:
        target_idx = Path("docs/features/ja-JP/README.md")
        # P2-3: row number changed from 87 to 88 must fail.
        mutated_num = dict(self.base_indexes)
        mutated_num[target_idx] = mutated_num[target_idx].replace("| 87 | [Google ", "| 88 | [Google ", 1)
        errors1 = mod.check_docs(index_overrides=mutated_num)
        self.assertTrue(any("expected feature row number '87', got '88'" in e for e in errors1), errors1)

        # P2-3: stale header date with v1.89.0 must fail.
        mutated_date = dict(self.base_indexes)
        mutated_date[target_idx] = mutated_date[target_idx].replace("2026-12-25", "2026-09-04", 1)
        errors2 = mod.check_docs(index_overrides=mutated_date)
        self.assertTrue(any("must specify v1.89.0 and date 2026-12-25" in e for e in errors2), errors2)

        # P2-3: extra clickable link on feature index row must fail.
        mutated_links = dict(self.base_indexes)
        mutated_links[target_idx] = mutated_links[target_idx].replace(
            "(87-google-auto-setup.md) | ",
            "(87-google-auto-setup.md) [extra](85-answer-streaming.md) | ",
            1,
        )
        errors3 = mod.check_docs(index_overrides=mutated_links)
        self.assertTrue(any("expected exactly 1 clickable link(s), got 2" in e for e in errors3), errors3)

    def test_24_index_duplicate_row_without_trailing_pipe_and_zh_term_rejected(self) -> None:
        target_master = Path("docs/README.md")
        mutated = dict(self.base_indexes)
        mutated[target_master] = (
            mutated[target_master]
            + "\n| [features/87-google-auto-setup.md](features/87-google-auto-setup.md) | duplicate missing pipe\n"
        )
        errors = mod.check_docs(index_overrides=mutated)
        self.assertTrue(any("expected 87-google-auto-setup.md on exactly 1 visible line, found 2" in e for e in errors), errors)

        target_zh = Path("docs/features/zh-TW/README.md")
        mutated_zh = dict(self.base_indexes)
        mutated_zh[target_zh] = mutated_zh[target_zh].replace("\u6a5f\u5bc6\u906e\u853d", "\u6587\u6a94\u906e\u853d", 1)
        errors_zh = mod.check_docs(index_overrides=mutated_zh)
        self.assertTrue(any("forbidden term (Mainland term for document)" in e for e in errors_zh), errors_zh)

    def test_25_index_master_label_target_mismatch_rejected(self) -> None:
        target_idx = Path("docs/README.md")
        mutated_indexes = dict(self.base_indexes)
        mutated_indexes[target_idx] = mutated_indexes[target_idx].replace(
            f"[{mod.JA_JP_LABEL}](features/ja-JP/87-google-auto-setup.md)",
            f"[{mod.JA_JP_LABEL}](features/zh-TW/87-google-auto-setup.md)",
            1,
        )
        errors = mod.check_docs(index_overrides=mutated_indexes)
        self.assertTrue(any("missing clickable link" in e for e in errors), errors)

    def test_26_read_text_safe_handles_oserror_runtime_and_unicode_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            bad_utf8 = root / "bad.md"
            bad_utf8.write_bytes(b"\xff\xfe\xfd")
            content, err = mod.read_text_safe(bad_utf8, root)
            self.assertIsNone(content)
            self.assertIn("unreadable file bad.md", err or "")

            missing = root / "missing.md"
            content2, err2 = mod.read_text_safe(missing, root)
            self.assertIsNone(content2)
            self.assertEqual(err2, "missing file: missing.md")

            with mock.patch.object(Path, "is_file", side_effect=PermissionError("denied")):
                content3, err3 = mod.read_text_safe(bad_utf8, root)
                self.assertIsNone(content3)
                self.assertIn("unreadable file bad.md", err3 or "")

    def test_27_module_reload_does_not_call_path_resolve(self) -> None:
        # P2-6: module import must compute default ROOT lexically without Path.resolve().
        with mock.patch.object(Path, "resolve", side_effect=OSError("resolve forbidden at import")):
            reloaded = importlib.reload(mod)
            self.assertTrue(reloaded.ROOT.is_absolute())

    def test_28_validate_links_root_and_target_resolve_oserror_and_runtime_error(self) -> None:
        # P2-6: root resolve failure
        with mock.patch.object(Path, "resolve", side_effect=OSError("root unreachable")):
            errs_root = mod.validate_links(
                "en",
                mod.DOC_PATHS["en"],
                [(1, "See [setup](../guides/google-setup.md)")],
                set(),
                mod.ROOT,
                {},
                enforce_locale=True,
            )
            self.assertTrue(any("cannot resolve repository root" in e for e in errs_root), errs_root)

        # P2-6: target resolve OSError (root resolves, target fails)
        real_resolve = Path.resolve
        calls = {"n": 0}

        def fail_on_second_oserror(self_path: Path, *args: object, **kwargs: object) -> Path:
            calls["n"] += 1
            if calls["n"] == 1:
                return real_resolve(self_path, *args, **kwargs)
            raise OSError("target stat error")

        with mock.patch.object(Path, "resolve", fail_on_second_oserror):
            errs_target_os = mod.validate_links(
                "en",
                mod.DOC_PATHS["en"],
                [(1, "See [setup](../guides/google-setup.md)")],
                set(),
                mod.ROOT,
                {},
                enforce_locale=True,
            )
            self.assertTrue(any("cannot resolve link target" in e for e in errs_target_os), errs_target_os)

        # P2-6: target resolve RuntimeError (symlink loop)
        calls["n"] = 0

        def fail_on_second_runtime(self_path: Path, *args: object, **kwargs: object) -> Path:
            calls["n"] += 1
            if calls["n"] == 1:
                return real_resolve(self_path, *args, **kwargs)
            raise RuntimeError("Symlink loop from target")

        with mock.patch.object(Path, "resolve", fail_on_second_runtime):
            errs_target_rt = mod.validate_links(
                "en",
                mod.DOC_PATHS["en"],
                [(1, "See [setup](../guides/google-setup.md)")],
                set(),
                mod.ROOT,
                {},
                enforce_locale=True,
            )
            self.assertTrue(any("cannot resolve link target" in e for e in errs_target_rt), errs_target_rt)

    def test_29_display_rel_path_is_purely_lexical(self) -> None:
        root = Path("/virtual/repo/root")
        inside = Path("/virtual/repo/root/docs/features/87-google-auto-setup.md")
        outside = Path("/other/place/file.md")
        self.assertEqual(mod.display_rel_path(inside, root), "docs/features/87-google-auto-setup.md")
        self.assertEqual(mod.display_rel_path(outside, root), "/other/place/file.md")

    def test_30_l3_switcher_swapped_locale_target_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            f"[{mod.ZH_TW_LABEL}](zh-TW/87-google-auto-setup.md) \u00b7 [{mod.JA_JP_LABEL}](ja-JP/87-google-auto-setup.md)",
            f"[{mod.ZH_TW_LABEL}](ja-JP/87-google-auto-setup.md) \u00b7 [{mod.JA_JP_LABEL}](zh-TW/87-google-auto-setup.md)",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("L3 language-switcher" in e for e in errors), errors)
        self.assertTrue(any("L3 switcher missing exact link" in e for e in errors), errors)

    def test_31_ipc_row_non_main_window_allowance_and_admin_installed_flip_rejected(self) -> None:
        # P1-6: allowing mascot or non-main window on an IPC row must fail.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "`main`-window-only ACL (`mascot` excluded)",
            "`main` and `mascot` windows allowed",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("must enforce main-window-only ACL excluding mascot" in e for e in errors), errors)

        # P1-6: allowing installed JSON for Enterprise Admin must fail.
        mutated2 = dict(self.base_docs)
        mutated2["en"] = mutated2["en"].replace(
            "`installed` JSON rejected fail-closed",
            "`installed` JSON accepted",
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated2)
        self.assertTrue(any("must explicitly reject installed JSON fail-closed" in e for e in errors2), errors2)

    def test_32_ipc_launch_input_extra_field_and_cdp_allows_dotdot_rejected(self) -> None:
        # P1-6: smuggling `browser_executable` (backticked or unquoted) into launch input cell must fail.
        mutated_quoted = dict(self.base_docs)
        mutated_quoted["en"] = mutated_quoted["en"].replace(
            "`preferred_browser_family` (closed `BrowserFamily` enum)",
            "`preferred_browser_family` (closed `BrowserFamily` enum), `browser_executable`",
            1,
        )
        errors1 = mod.check_docs(doc_overrides=mutated_quoted)
        self.assertTrue(any("IPC row 2 (google_headed_browser_launch) input field set mismatch" in e for e in errors1), errors1)

        mutated_unquoted = dict(self.base_docs)
        mutated_unquoted["en"] = mutated_unquoted["en"].replace(
            "`preferred_browser_family` (closed `BrowserFamily` enum)",
            "`preferred_browser_family` (closed `BrowserFamily` enum), browser_executable",
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated_unquoted)
        self.assertTrue(any("unexpected unquoted field(s): ['browser_executable']" in e for e in errors2), errors2)

        # P1-6: flipping cdp_endpoint 'rejects `..`' to 'allows `..`' must fail.
        mutated_cdp = dict(self.base_docs)
        mutated_cdp["en"] = mutated_cdp["en"].replace("rejects `..` traversal", "allows `..` traversal", 1)
        errors3 = mod.check_docs(doc_overrides=mutated_cdp)
        self.assertTrue(any("must explicitly reject '..' path traversal" in e for e in errors3), errors3)

    def test_33_rbac_swapped_role_labels_and_admin_write_allowed_rejected(self) -> None:
        # P1-6: swapping column-0 role labels between Enterprise Admin and Member/Manager must fail.
        mutated_swap = dict(self.base_docs)
        mutated_swap["en"] = (
            mutated_swap["en"]
            .replace("| **Enterprise Edition (Admin)** |", "| __TEMP_ADMIN__ |", 1)
            .replace("| **Enterprise Edition (Member / Manager)** |", "| **Enterprise Edition (Admin)** |", 1)
            .replace("| __TEMP_ADMIN__ |", "| **Enterprise Edition (Member / Manager)** |", 1)
        )
        errors1 = mod.check_docs(doc_overrides=mutated_swap)
        self.assertTrue(any("section 4.1 row 2 role label mismatch" in e for e in errors1), errors1)
        self.assertTrue(any("section 4.1 row 3 role label mismatch" in e for e in errors1), errors1)

        # P1-6: flipping 'are blocked by `!is_personal`' to 'are allowed by `!is_personal`' must fail.
        mutated_allow = dict(self.base_docs)
        mutated_allow["en"] = mutated_allow["en"].replace(
            "are blocked by `!is_personal`",
            "are allowed by `!is_personal`",
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated_allow)
        self.assertTrue(any("must explicitly block personal write branches via !is_personal" in e for e in errors2), errors2)

    def test_34_browser_family_unquoted_and_capitalized_extra_member_rejected(self) -> None:
        # P1-6: appending unquoted Safari or capitalized `Safari` must fail full-consumption check.
        mutated_unquoted = dict(self.base_docs)
        mutated_unquoted["en"] = mutated_unquoted["en"].replace(
            "(`chrome`, `chromium`, `edge`, `brave`, `arc`)",
            "(`chrome`, `chromium`, `edge`, `brave`, `arc`, Safari)",
            1,
        )
        errors1 = mod.check_docs(doc_overrides=mutated_unquoted)
        self.assertTrue(any("BrowserFamily members must be exactly" in e for e in errors1), errors1)

        mutated_cap = dict(self.base_docs)
        mutated_cap["en"] = mutated_cap["en"].replace(
            "(`chrome`, `chromium`, `edge`, `brave`, `arc`)",
            "(`chrome`, `chromium`, `edge`, `brave`, `arc`, `Safari`)",
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated_cap)
        self.assertTrue(any("BrowserFamily members must be exactly" in e for e in errors2), errors2)

    def test_35_state_diagram_duplicate_edge_rejected(self) -> None:
        # P1-7 / P1-6: duplicate transition must fail.
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            '    Completed --> SecureCleanup: "Close browser if launched (no-op on reuse)"',
            '    Completed --> SecureCleanup: "Close browser if launched (no-op on reuse)"\n'
            '    Completed --> SecureCleanup: "Duplicate cleanup transition"',
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("stateDiagram-v2 contains duplicate transitions" in e for e in errors), errors)

    def test_36_state_diagram_launch_degrade_and_failed_labels_locked(self) -> None:
        # P2-D: L106 reverting to unconditional auto-degrade must fail.
        mutated_l106 = dict(self.base_docs)
        mutated_l106["en"] = mutated_l106["en"].replace(
            '    LaunchHeadedBrowser --> StepCardsFallback: "Auto-degrade when fallback handler is wired and autoDegraded = true"',
            '    LaunchHeadedBrowser --> StepCardsFallback: "Auto-degrade on missing browser or denied launch"',
            1,
        )
        errors1 = mod.check_docs(doc_overrides=mutated_l106)
        self.assertTrue(any("LaunchHeadedBrowser --> StepCardsFallback label" in e for e in errors1), errors1)

        # P2-D: L107 dropping unconverted launch error wording must fail.
        mutated_l107 = dict(self.base_docs)
        mutated_l107["en"] = mutated_l107["en"].replace(
            '    LaunchHeadedBrowser --> Failed: "Unconverted launch error (no fallback callback or general launch Error)"',
            '    LaunchHeadedBrowser --> Failed: "Unexpected launch error"',
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated_l107)
        self.assertTrue(any("LaunchHeadedBrowser --> Failed label" in e for e in errors2), errors2)

    def test_37_ipc_launch_input_unquoted_single_word_camel_and_cjk_adjacent_rejected(self) -> None:
        # P1-6: unquoted single word ', executable' and camelCase ', browserExecutable' must fail full-cell match.
        mutated_word = dict(self.base_docs)
        mutated_word["en"] = mutated_word["en"].replace(
            "`preferred_browser_family` (closed `BrowserFamily` enum)",
            "`preferred_browser_family` (closed `BrowserFamily` enum), executable",
            1,
        )
        errors1 = mod.check_docs(doc_overrides=mutated_word)
        self.assertTrue(any("IPC row 2 (google_headed_browser_launch) input cell fullmatch failed" in e for e in errors1), errors1)

        mutated_camel = dict(self.base_docs)
        mutated_camel["en"] = mutated_camel["en"].replace(
            "`preferred_browser_family` (closed `BrowserFamily` enum)",
            "`preferred_browser_family` (closed `BrowserFamily` enum), browserExecutable",
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated_camel)
        self.assertTrue(any("IPC row 2 (google_headed_browser_launch) input cell fullmatch failed" in e for e in errors2), errors2)

        # P1-6: CJK-adjacent unquoted field in zh-TW launch input cell must fail full-cell match.
        mutated_cjk = dict(self.base_docs)
        mutated_cjk["zh-TW"] = mutated_cjk["zh-TW"].replace(
            "`preferred_browser_family`\uff08\u5c01\u9589 `BrowserFamily` \u679a\u8209\uff09",
            "`preferred_browser_family`\uff08\u5c01\u9589 `BrowserFamily` \u679a\u8209\uff09\u3001\u53e6\u5141\u8a31browser_executable",
            1,
        )
        errors3 = mod.check_docs(doc_overrides=mutated_cjk)
        self.assertTrue(any("IPC row 2 (google_headed_browser_launch) input cell fullmatch failed" in e for e in errors3), errors3)

    def test_38_cdp_endpoint_zh_and_ja_negated_rejection_rejected(self) -> None:
        # P1-6: zh-TW flipping reject to do-not-reject must fail bounded clause check.
        mutated_zh = dict(self.base_docs)
        mutated_zh["zh-TW"] = mutated_zh["zh-TW"].replace(
            "\uff08\u62d2\u6536 `..` \u8def\u5f91\u904d\u6b77\uff09",
            "\uff08\u4e0d\u62d2\u6536 `..` \u8def\u5f91\u904d\u6b77\uff09",
            1,
        )
        errors1 = mod.check_docs(doc_overrides=mutated_zh)
        self.assertTrue(any("must explicitly reject '..' path traversal" in e for e in errors1), errors1)

        # P1-6: ja-JP flipping reject to do-not-reject must fail bounded clause check.
        mutated_ja = dict(self.base_docs)
        mutated_ja["ja-JP"] = mutated_ja["ja-JP"].replace(
            "\uff08`..` \u3092\u62d2\u5426\uff09",
            "\uff08`..` \u3092\u62d2\u5426\u3057\u306a\u3044\uff09",
            1,
        )
        errors2 = mod.check_docs(doc_overrides=mutated_ja)
        self.assertTrue(any("must explicitly reject '..' path traversal" in e for e in errors2), errors2)

    def test_39_rbac_ja_admin_write_negated_denial_rejected(self) -> None:
        # P1-6: ja-JP Enterprise Admin trailing denial flipped to do-not-deny must fail end-anchored match.
        mutated_ja = dict(self.base_docs)
        mutated_ja["ja-JP"] = mutated_ja["ja-JP"].replace(
            "`!is_personal`\uff08`personal_edition_only`\uff09\u3067\u62d2\u5426 |",
            "`!is_personal`\uff08`personal_edition_only`\uff09\u3067\u62d2\u5426\u3057\u306a\u3044 |",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated_ja)
        self.assertTrue(any("must explicitly block personal write branches via !is_personal" in e for e in errors), errors)

    def test_40_revoke_lock_refusal_and_encrypted_save_separation_locked(self) -> None:
        # P2: regressing L77 back to combined reject-and-save wording must fail across all 3 locales.
        mutated_zh = dict(self.base_docs)
        mutated_zh["zh-TW"] = mutated_zh["zh-TW"].replace(
            "\u64a4\u92b7\u72c0\u614b\u672a\u78ba\u5b9a\u4e14\u5b89\u5168\u9396\u751f\u6548\u6642\uff0c"
            "\u9598\u9053\u62d2\u7d55\u532f\u5165\uff0c\u4e0d\u5beb\u5165\u6191\u8b49\uff1b"
            "\u901a\u904e\u6aa2\u67e5\u5f8c\u624d\u52a0\u5bc6\u4fdd\u5b58\u3002",
            "\u65bc\u64a4\u92b7\u4e0d\u78ba\u5b9a\u5b89\u5168\u9396\u751f\u6548\u6642\u62d2\u6536\u4e26\u52a0\u5bc6\u4fdd\u5b58\u3002",
            1,
        )
        errors_zh = mod.check_docs(doc_overrides=mutated_zh)
        self.assertTrue(any("separate uncertain-revoke lock refusal" in e for e in errors_zh), errors_zh)

        mutated_ja = dict(self.base_docs)
        mutated_ja["ja-JP"] = mutated_ja["ja-JP"].replace(
            "\u5931\u52b9\u72b6\u614b\u304c\u672a\u78ba\u5b9a\u3067\u30ed\u30c3\u30af\u4e2d\u306e\u5834\u5408\u306f\u3001"
            "\u53d6\u308a\u8fbc\u307f\u3092\u62d2\u5426\u3057\u3001\u8a8d\u8a3c\u60c5\u5831\u3092\u4fdd\u5b58\u3057\u307e\u305b\u3093\u3002"
            "\u691c\u8a3c\u306b\u5408\u683c\u3057\u305f\u5834\u5408\u306e\u307f\u6697\u53f7\u5316\u3057\u3066\u4fdd\u5b58\u3057\u307e\u3059\u3002",
            "\u5931\u52b9\u672a\u78ba\u5b9a\u30ed\u30c3\u30af\u4e2d\u306f\u62d2\u5426\u3057\u305f\u3046\u3048\u3067\u6697\u53f7\u5316\u4fdd\u5b58\u3057\u307e\u3059\u3002",
            1,
        )
        errors_ja = mod.check_docs(doc_overrides=mutated_ja)
        self.assertTrue(any("separate uncertain-revoke lock refusal" in e for e in errors_ja), errors_ja)

        mutated_en = dict(self.base_docs)
        mutated_en["en"] = mutated_en["en"].replace(
            "rejects imports without writing credentials while an uncertain-revoke safety lock is active, and encrypts the secret at rest only after all checks pass.",
            "blocks imports while an uncertain-revoke safety lock is active, and encrypts the secret at rest.",
            1,
        )
        errors_en = mod.check_docs(doc_overrides=mutated_en)
        self.assertTrue(any("separate uncertain-revoke lock refusal" in e for e in errors_en), errors_en)


if __name__ == "__main__":
    unittest.main()
