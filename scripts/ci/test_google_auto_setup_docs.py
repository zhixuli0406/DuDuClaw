#!/usr/bin/env python3
"""Regression tests for scripts/ci/check_google_auto_setup_docs.py.

Pure Python 3 stdlib unittest suite; 100% ASCII source.
"""
from __future__ import annotations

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
            "> **Status: Planned and locally implemented Pre-Release specification (`RM-247`). Not available in the current `v1.89.0` release.**",
            "<!-- > **Status: Planned and locally implemented Pre-Release specification (`RM-247`). Not available in the current `v1.89.0` release.** -->\n> **Status: Ready now.**",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("L5 status callout" in e for e in errors), errors)

    def test_05_affirmative_v189_wording_rejected_all_locales(self) -> None:
        samples = {
            "en": "\nThis feature is now available in `v1.89.0`.\n",
            "zh-TW": "\n\u6b64\u529f\u80fd\u5728 `v1.89.0` \u5df2\u958b\u653e\u4f7f\u7528\u3002\n",
            "ja-JP": "\n\u3053\u306e\u6a5f\u80fd\u306f `v1.89.0` \u3067\u5229\u7528\u53ef\u80fd\u3067\u3059\u3002\n",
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
            "| `v1.90.0` | `RM-247` (WP5) | Native Tauri desktop headed browser launcher (`google_headed_browser_*` 4 IPC commands), closed `BrowserFamily` enum, `main`-window-only ACL, normalized URL allowlist, and Unix `O_NOFOLLOW` secure wipe | Planned / Pre-Release (not available in `v1.89.0`) |",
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

    def test_08_zero_exposure_prohibition_removal_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "never written to LLM conversation history",
            "occasionally logged for debugging",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("Zero-Exposure non-exposure prohibition" in e for e in errors), errors)

    def test_09_arbitrary_exec_path_removal_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["zh-TW"] = mutated["zh-TW"].replace(
            "TypeScript \u8207 Rust \u96d9\u7aef\u7d55\u4e0d\u63a5\u53d7\u4efb\u610f\u672c\u6a5f\u53ef\u57f7\u884c\u6a94\u8def\u5f91",
            "TypeScript \u8207 Rust \u53ef\u81ea\u7531\u6307\u5b9a\u57f7\u884c\u6a94\u8def\u5f91",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("no-arbitrary-executable-path guarantee" in e for e in errors), errors)

    def test_10_missing_ipc_command_in_section32_table_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            "`google_headed_browser_cleanup`",
            "`google_headed_browser_destroy`",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("section 3.2 IPC table commands" in e for e in errors), errors)

    def test_11_state_diagram_forbidden_security_bypass_edge_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            '    ZeroExposureCapture --> AwaitOAuthAuth: "Masked upload and local secret wiped"',
            '    ZeroExposureCapture --> AwaitOAuthAuth: "Masked upload and local secret wiped"\n'
            '    ZeroExposureCapture --> Completed: "Skip OAuth verification"',
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("forbidden security-bypass transition ZeroExposureCapture --> Completed" in e for e in errors), errors)

    def test_12_mermaid_truncated_edge_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(
            '    U -->|"Interactive auth & policy confirmation"| BROWSER',
            "    U -->",
            1,
        )
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("invalid or truncated flowchart statement" in e for e in errors), errors)

    def test_13_mermaid_html_tag_and_unclosed_subgraph_rejected(self) -> None:
        _, _, errs = mod.validate_mermaid_blocks(
            "en",
            [(10, ["flowchart TB", 'subgraph G["A<br/>B"]', 'A["One"]', "A --> B"])],
        )
        self.assertTrue(any("HTML tag is not allowed" in e for e in errs), errs)
        self.assertTrue(any("unclosed subgraph" in e for e in errs), errs)

    def test_14_mermaid_unclosed_fence_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"] + "\n```mermaid\nflowchart TB\nA --> B\n"
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("unclosed fenced code block" in e for e in errors), errors)

    def test_15_vendor_ownership_boundary_locked(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace(mod.VENDOR_PAIR, "Acme Corp")
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("authoritative vendor identity" in e for e in errors), errors)

    def test_16_not_verified_disclosure_locked(self) -> None:
        mutated = dict(self.base_docs)
        mutated["en"] = mutated["en"].replace("model_tier::primitive_parity_tests", "other_tests")
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("section 6 missing honest Not-Verified disclosure" in e for e in errors), errors)

    def test_17_extract_visible_links_excludes_images_and_handles_multi_backticks(self) -> None:
        sample = [
            (1, "See ![diagram](missing.png) and ``[fake](missing.md)`` and [real](../guides/google-setup.md)"),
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

    def test_19_cross_locale_body_link_rejected(self) -> None:
        mutated = dict(self.base_docs)
        mutated["zh-TW"] = mutated["zh-TW"] + "\n\u53c3\u95b1 [\u65e5\u6587](../../guides/ja-JP/google-setup.md)\u3002\n"
        errors = mod.check_docs(doc_overrides=mutated)
        self.assertTrue(any("crosses into ja-JP locale" in e for e in errors), errors)

    def test_20_zh_tw_context_aware_glossary_positive_and_negative(self) -> None:
        # Allowed Taiwan compounds must pass without false positives:
        # stored-inside-department, transmitted-on-the-line, resource-allocation
        allowed_lines = [
            (1, "\u90e8\u9580\u5167\u5b58\u653e\u6a94\u6848\uff0c\u8cc7\u6599\u5728\u7dda\u8def\u4e0a\u50b3\u8f38\uff0c\u4e26\u4f9d\u8cc7\u6e90\u914d\u7f6e\u6392\u7a0b\u3002"),
        ]
        self.assertEqual(mod.validate_zh_tw_language(allowed_lines), [])

        # Mainland / non-idiomatic terms must be rejected:
        # document, proxy-config, online-node, nested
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

    def test_21_index_blank_line_split_table_rejected(self) -> None:
        target_idx = Path("docs/features/README.md")
        mutated_indexes = dict(self.base_indexes)
        mutated_indexes[target_idx] = mutated_indexes[target_idx].replace(
            "| 87 | [Google Account Auto-Setup",
            "\n| 87 | [Google Account Auto-Setup",
            1,
        )
        errors = mod.check_docs(index_overrides=mutated_indexes)
        self.assertTrue(any("continuous formal Markdown table" in e for e in errors), errors)

    def test_22_index_duplicate_row_without_trailing_pipe_rejected(self) -> None:
        target_idx = Path("docs/README.md")
        mutated_indexes = dict(self.base_indexes)
        mutated_indexes[target_idx] = (
            mutated_indexes[target_idx]
            + "\n| [features/87-google-auto-setup.md](features/87-google-auto-setup.md) | duplicate missing pipe\n"
        )
        errors = mod.check_docs(index_overrides=mutated_indexes)
        self.assertTrue(any("expected 87-google-auto-setup.md on exactly 1 visible line, found 2" in e for e in errors), errors)

    def test_23_index_zh_tw_mainland_term_rejected(self) -> None:
        target_idx = Path("docs/features/zh-TW/README.md")
        mutated_indexes = dict(self.base_indexes)
        mutated_indexes[target_idx] = mutated_indexes[target_idx].replace(
            "\u6a5f\u5bc6\u906e\u853d",
            "\u6587\u6a94\u906e\u853d",
            1,
        )
        errors = mod.check_docs(index_overrides=mutated_indexes)
        self.assertTrue(any("forbidden term (Mainland term for document)" in e for e in errors), errors)

    def test_24_index_stale_header_version_rejected(self) -> None:
        target_idx = Path("docs/features/ja-JP/README.md")
        mutated_indexes = dict(self.base_indexes)
        mutated_indexes[target_idx] = mutated_indexes[target_idx].replace("v1.89.0", "v1.62.0", 1)
        errors = mod.check_docs(index_overrides=mutated_indexes)
        self.assertTrue(any("header version must align with v1.89.0" in e for e in errors), errors)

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

    def test_26_read_text_safe_handles_oserror_and_unicode_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            bad_utf8 = root / "bad.md"
            bad_utf8.write_bytes(b"\xff\xfe\xfd")
            content, err = mod.read_text_safe(bad_utf8, root)
            self.assertIsNone(content)
            self.assertIsNotNone(err)
            self.assertIn("unreadable file bad.md", err or "")

            missing = root / "missing.md"
            content2, err2 = mod.read_text_safe(missing, root)
            self.assertIsNone(content2)
            self.assertEqual(err2, "missing file: missing.md")

            with mock.patch.object(Path, "is_file", side_effect=PermissionError("denied")):
                content3, err3 = mod.read_text_safe(bad_utf8, root)
                self.assertIsNone(content3)
                self.assertIn("unreadable file bad.md", err3 or "")

    def test_27_validate_links_handles_resolve_oserror_gracefully(self) -> None:
        with mock.patch.object(Path, "resolve", side_effect=OSError("symlink loop")):
            errs = mod.validate_links(
                "en",
                mod.DOC_PATHS["en"],
                [(1, "See [setup](../guides/google-setup.md)")],
                set(),
                mod.ROOT,
                {},
                enforce_locale=True,
            )
            self.assertTrue(any("cannot resolve" in e for e in errs), errs)

    def test_28_display_rel_path_is_purely_lexical(self) -> None:
        root = Path("/virtual/repo/root")
        inside = Path("/virtual/repo/root/docs/features/87-google-auto-setup.md")
        outside = Path("/other/place/file.md")
        self.assertEqual(mod.display_rel_path(inside, root), "docs/features/87-google-auto-setup.md")
        self.assertEqual(mod.display_rel_path(outside, root), "/other/place/file.md")

    def test_29_index_out_of_table_contradictory_mention_rejected(self) -> None:
        target_idx = Path("docs/features/README.md")
        mutated_indexes = dict(self.base_indexes)
        mutated_indexes[target_idx] = (
            mutated_indexes[target_idx]
            + "\nNote: [Google auto-setup](87-google-auto-setup.md) is now available in v1.89.0.\n"
        )
        errors = mod.check_docs(index_overrides=mutated_indexes)
        self.assertTrue(any("expected 87-google-auto-setup.md on exactly 1 visible line, found 2" in e for e in errors), errors)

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


if __name__ == "__main__":
    unittest.main()
