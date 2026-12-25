"""Contract tests for Wave 2 Batch 1 legal and open-source compliance artifacts."""

import json
from pathlib import Path
import re
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[2]


class LegalComplianceContractsTests(unittest.TestCase):
    def test_license_and_notice_files_declare_dudu_technology(self):
        for rel in ("LICENSE", "clients/vscode/LICENSE"):
            text = (ROOT / rel).read_text(encoding="utf-8")
            self.assertIn("Copyright 2025-2026 Dudu Technology Ltd.", text, rel)
            self.assertNotIn("Copyright 2025-2026 Louis Li", text, rel)

        notice = (ROOT / "NOTICE").read_text(encoding="utf-8")
        self.assertIn("DuDuClaw", notice)
        self.assertIn("Copyright 2025-2026 Dudu Technology Ltd.", notice)
        self.assertIn("THIRD_PARTY_NOTICES.md", notice)

    def test_package_manifests_use_corporate_author_and_email(self):
        pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
        self.assertEqual(
            pyproject["project"]["authors"],
            [{"name": "Dudu Technology Ltd.", "email": "info@dudustudio.monster"}],
        )

        pkg = json.loads((ROOT / "npm/duduclaw/package.json").read_text(encoding="utf-8"))
        self.assertEqual(pkg["author"]["name"], "Dudu Technology Ltd.")
        self.assertEqual(pkg["author"]["email"], "info@dudustudio.monster")

        winget = (
            ROOT
            / "distribution/winget/manifests/z/ZhixuLi/DuDuClaw/1.56.0/ZhixuLi.DuDuClaw.locale.en-US.yaml"
        ).read_text(encoding="utf-8")
        self.assertIn("Publisher: Dudu Technology Ltd.", winget)
        self.assertNotIn("DuDu Digital", winget)

    def test_deny_toml_blocks_strong_copyleft_and_parses_cleanly(self):
        deny = tomllib.loads((ROOT / "deny.toml").read_text(encoding="utf-8"))
        allowed = set(deny["licenses"]["allow"])
        required = {
            "Apache-2.0",
            "Apache-2.0 WITH LLVM-exception",
            "MIT",
            "MIT-0",
            "BSD-2-Clause",
            "BSD-3-Clause",
            "0BSD",
            "ISC",
            "MPL-2.0",
            "Unicode-3.0",
            "Zlib",
            "BSL-1.0",
            "CC0-1.0",
            "CDLA-Permissive-2.0",
            "Unlicense",
        }
        self.assertTrue(required.issubset(allowed), f"missing expected SPDX ids: {required - allowed}")
        forbidden_pattern = re.compile(r"(?:^|-)(?:A?GPL|LGPL|SSPL)", re.IGNORECASE)
        for spdx_id in allowed:
            self.assertIsNone(
                forbidden_pattern.search(spdx_id),
                f"forbidden copyleft license must not be allowlisted: {spdx_id}",
            )
        self.assertIs(deny["licenses"]["private"]["ignore"], True)

    def test_third_party_notices_cover_mpl_and_vendored_components(self):
        text = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        for expected in (
            "@novnc/novnc",
            "base64urlsafedata",
            "cssparser",
            "cssparser-macros",
            "dtoa-short",
            "ece",
            "option-ext",
            "selectors",
            "webauthn-attestation-ca",
            "webauthn-rs",
            "webauthn-rs-core",
            "webauthn-rs-proto",
            "vendor/libdbus-sys",
            "D-Bus 1.16.6",
            "AFL-2.1",
            "vendor/serenity",
            "src-tauri/vendor/glib",
            "ring",
            "Kokoro-82M",
        ):
            self.assertIn(expected, text)

    def test_privacy_doc_and_security_and_licensing_emails(self):
        privacy = (ROOT / "docs/PRIVACY_AND_NETWORK_ENDPOINTS.md").read_text(encoding="utf-8")
        for needle in (
            "api.duduclaw.dudustudio.monster",
            "/v1/license/refresh",
            "/v1/license/crl",
            "/v1/license/rev",
            "/v1/license/distributor-notice",
            "/v1/license/distributor-brand",
            "/api/v1/relay/mfa-email",
            "auto_binding_update",
            "IOPlatformUUID",
            "desktop-updater/latest.json",
        ):
            self.assertIn(needle, privacy)

        self.assertIn("PRIVACY_AND_NETWORK_ENDPOINTS.md", (ROOT / "docs/README.md").read_text(encoding="utf-8"))
        self.assertIn("security@dudustudio.monster", (ROOT / "SECURITY.md").read_text(encoding="utf-8"))
        self.assertNotIn("louis.li@dudustudio.monster", (ROOT / "SECURITY.md").read_text(encoding="utf-8"))
        self.assertIn("info@dudustudio.monster", (ROOT / "LICENSING.md").read_text(encoding="utf-8"))
        self.assertNotIn("louis.li@dudustudio.monster", (ROOT / "LICENSING.md").read_text(encoding="utf-8"))

    def test_release_script_has_no_hardcoded_private_gcp_project_and_no_stray_binary(self):
        release_sh = (ROOT / "scripts/release.sh").read_text(encoding="utf-8")
        self.assertNotIn("louis-460302", release_sh)
        self.assertFalse((ROOT / "web/rust_out").exists())

    def test_workspace_crates_and_subpackages_declare_apache2_license(self):
        workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(workspace["workspace"]["package"]["license"], "Apache-2.0")
        self.assertEqual(workspace["workspace"]["package"]["authors"], ["Dudu Technology Ltd."])
        for member in workspace["workspace"]["members"]:
            manifest = tomllib.loads((ROOT / member / "Cargo.toml").read_text(encoding="utf-8"))
            self.assertEqual(
                manifest["package"].get("license"),
                {"workspace": True},
                f"workspace member missing license.workspace = true: {member}",
            )

        stub = tomllib.loads(
            (ROOT / "third_party/sqlx-sqlite-stub/Cargo.toml").read_text(encoding="utf-8")
        )
        self.assertEqual(stub["package"].get("license"), "Apache-2.0")

        tauri_cargo = tomllib.loads((ROOT / "src-tauri/Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(tauri_cargo["package"]["license"], "Apache-2.0")
        self.assertEqual(tauri_cargo["package"]["authors"], ["Dudu Technology Ltd."])

        for rel in (
            "clients/obsidian/duduclaw/package.json",
            "clients/streamdeck/package.json",
            "adapters/paperclip-adapter/package.json",
        ):
            pkg = json.loads((ROOT / rel).read_text(encoding="utf-8"))
            self.assertEqual(pkg.get("license"), "Apache-2.0", rel)

    def test_desktop_auto_update_opt_out_and_tauri_description(self):
        tauri_conf = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
        long_desc = tauri_conf["bundle"]["longDescription"]
        self.assertNotIn("Your data never leaves", long_desc)

        updater_rs = (ROOT / "src-tauri/src/updater.rs").read_text(encoding="utf-8")
        self.assertIn("DUDUCLAW_DISABLE_AUTO_UPDATE", updater_rs)
        self.assertIn("pub fn auto_update_disabled()", updater_rs)
        self.assertIn("parse_desktop_auto_update_from_toml", updater_rs)

        main_rs = (ROOT / "src-tauri/src/main.rs").read_text(encoding="utf-8")
        self.assertIn("updater::auto_update_disabled()", main_rs)

        picker_rs = (ROOT / "src-tauri/src/gateway_picker.rs").read_text(encoding="utf-8")
        self.assertIn("pub auto_update: Option<bool>", picker_rs)
        self.assertIn("auto_update: prev.auto_update", picker_rs)

    def test_segmentation_pins_immutable_birefnet_commit_and_rust_sources_sanitized(self):
        seg_rs = (ROOT / "crates/duduclaw-pets/src/segmentation.rs").read_text(encoding="utf-8")
        self.assertIn("de15b22ba131738a16dff04aab8bdf8dc32e3ac1", seg_rs)
        self.assertNotIn("/resolve/main/onnx/model.onnx", seg_rs)

        for rel in (
            "crates/duduclaw-core/src/agent_guard.rs",
            "crates/duduclaw-cli/src/migrate_from/claude_code_transcript.rs",
            "crates/duduclaw-license/src/fingerprint.rs",
            "crates/duduclaw-tui/src/pty/tests.rs",
            "crates/duduclaw-redaction/src/dashboard.rs",
            "crates/duduclaw-redaction/src/toggle.rs",
        ):
            text = (ROOT / rel).read_text(encoding="utf-8")
            lower = text.lower()
            self.assertNotIn("/users/lizhixu", lower, rel)
            self.assertNotIn("xianwen-online", lower, rel)
            self.assertNotIn("d0:11:e5:db:58:67", lower, rel)
            self.assertNotIn("0xd0, 0x11, 0xe5, 0xdb, 0x58, 0x67", lower, rel)
            self.assertNotIn("42:79:95:f6:e2:b7", lower, rel)


if __name__ == "__main__":
    unittest.main()
