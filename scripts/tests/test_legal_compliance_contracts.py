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


if __name__ == "__main__":
    unittest.main()
