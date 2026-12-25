#!/usr/bin/env python3
"""Deterministic contract validator for RM-247 Google Auto-Setup trilingual docs.

Validates:
- Structural symmetry across en, zh-TW, and ja-JP feature docs (H1-H3 outline).
- Honest Pre-Release status (v1.90.0 planned; not available in v1.89.0) across
  L3 language switcher, L5 banner, L7 note, section 1 scope table, and 4 indexes.
- Zero-Exposure invariants, dual-side redaction, closed BrowserFamily contract,
  4 native Tauri IPC commands, main-window-only ACL, O_NOFOLLOW (aarch64 0x8000),
  state-machine safety edges (and forbidden bypass transitions), Personal vs.
  Enterprise fail-closed RBAC, vendor vs. customer ownership, troubleshooting,
  and honest Not-Verified disclosures.
- Visible link extraction (excluding images, multi-backtick aware), GitHub anchor
  verification, locale link isolation, and static-subset Mermaid validation.
- Context-aware Taiwan Traditional Chinese terminology and lexical safe file I/O.

Pure Python 3 standard library only; 100% ASCII source.
"""
from __future__ import annotations

from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[2]

DOC_PATHS: dict[str, Path] = {
    "en": Path("docs/features/87-google-auto-setup.md"),
    "zh-TW": Path("docs/features/zh-TW/87-google-auto-setup.md"),
    "ja-JP": Path("docs/features/ja-JP/87-google-auto-setup.md"),
}

DOC_FILENAME = "87-google-auto-setup.md"
ZH_TW_LABEL = "\u7e41\u9ad4\u4e2d\u6587"
JA_JP_LABEL = "\u65e5\u672c\u8a9e"
VENDOR_NAME_ZH = "\u561f\u561f\u6578\u4f4d\u79d1\u6280\u6709\u9650\u516c\u53f8"
VENDOR_NAME_EN = "Dudu Technology Ltd."
VENDOR_PAIR = f"{VENDOR_NAME_ZH} / {VENDOR_NAME_EN}"

DOC_SWITCHER_LINKS: dict[str, tuple[tuple[str, str], ...]] = {
    "en": (
        (ZH_TW_LABEL, "zh-TW/87-google-auto-setup.md"),
        (JA_JP_LABEL, "ja-JP/87-google-auto-setup.md"),
    ),
    "zh-TW": (
        ("English", "../87-google-auto-setup.md"),
        (JA_JP_LABEL, "../ja-JP/87-google-auto-setup.md"),
    ),
    "ja-JP": (
        ("English", "../87-google-auto-setup.md"),
        (ZH_TW_LABEL, "../zh-TW/87-google-auto-setup.md"),
    ),
}

INDEX_CONFIG: dict[Path, dict[str, object]] = {
    Path("docs/README.md"): {
        "lang": "en",
        "check_header_version": False,
        "required_links": (
            ("features/87-google-auto-setup.md", "features/87-google-auto-setup.md"),
            (ZH_TW_LABEL, "features/zh-TW/87-google-auto-setup.md"),
            (JA_JP_LABEL, "features/ja-JP/87-google-auto-setup.md"),
        ),
    },
    Path("docs/features/README.md"): {
        "lang": "en",
        "check_header_version": True,
        "required_links": ((None, "87-google-auto-setup.md"),),
    },
    Path("docs/features/zh-TW/README.md"): {
        "lang": "zh-TW",
        "check_header_version": True,
        "required_links": ((None, "87-google-auto-setup.md"),),
    },
    Path("docs/features/ja-JP/README.md"): {
        "lang": "ja-JP",
        "check_header_version": True,
        "required_links": ((None, "87-google-auto-setup.md"),),
    },
}

EXPECTED_MERMAID_TYPES = ["flowchart", "stateDiagram-v2"]
VALID_FLOWCHART_DIRECTIONS = {"TB", "TD", "LR", "RL", "BT"}

EXPECTED_IPC_COMMANDS = (
    "google_headed_browser_probe",
    "google_headed_browser_launch",
    "google_headed_browser_cdp_endpoint",
    "google_headed_browser_cleanup",
)

EXPECTED_BROWSER_FAMILIES = ("chrome", "chromium", "edge", "brave", "arc")

EXPECTED_REDIRECT_PATHS = (
    "/api/mcp/oauth/callback",
    "/api/me/google/callback",
    "/api/login/google/callback",
)

REQUIRED_STATE_EDGES = (
    ("[*]", "PreflightReuse"),
    ("PreflightReuse", "AwaitOAuthAuth"),
    ("PreflightReuse", "LaunchHeadedBrowser"),
    ("LaunchHeadedBrowser", "AwaitGoogleSignin"),
    ("AwaitGoogleSignin", "ProjectAndApis"),
    ("ProjectAndApis", "AwaitOAuthConsent"),
    ("AwaitOAuthConsent", "ZeroExposureCapture"),
    ("ZeroExposureCapture", "AwaitOAuthAuth"),
    ("AwaitOAuthAuth", "Completed"),
    ("StepCardsFallback", "SecureCleanup"),
    ("Completed", "SecureCleanup"),
    ("SecureCleanup", "[*]"),
)

FORBIDDEN_STATE_EDGES = (
    ("ZeroExposureCapture", "Completed"),
    ("AwaitGoogleSignin", "Completed"),
    ("AwaitOAuthConsent", "Completed"),
    ("LaunchHeadedBrowser", "Completed"),
    ("PreflightReuse", "Completed"),
    ("Completed", "[*]"),
    ("StepCardsFallback", "[*]"),
)

RELEASE_STATUS_RULES: dict[str, dict[str, object]] = {
    "en": {
        "l3_pattern": re.compile(
            r"^>\s*Planned for `v1\.90\.0` \(Pre-Release Specification \u2014 not available in `v1\.89\.0`\)"
            r"\s*\u00b7\s*\[" + re.escape(ZH_TW_LABEL) + r"\]\(zh-TW/87-google-auto-setup\.md\)"
            r"\s*\u00b7\s*\[" + re.escape(JA_JP_LABEL) + r"\]\(ja-JP/87-google-auto-setup\.md\)$"
        ),
        "l5_pattern": re.compile(
            r"^>\s*\*\*Status:\s*Planned and locally implemented Pre-Release specification \(`RM-247`\)\."
            r"\s*Not available in the current `v1\.89\.0` release\.\*\*$"
        ),
        "l7_required": ("`v1.89.0`", "`RM-247`", "`v1.90.0`", "release announcement"),
        "row1_status": "Shipped (`RM-247` not included)",
        "planned_row_status": "Planned / Pre-Release (not available in `v1.89.0`)",
        "index_row_pattern": re.compile(
            r"planned for `v1\.90\.0`.*not available in `v1\.89\.0`", re.IGNORECASE
        ),
        "affirmative_patterns": (
            re.compile(r"(?<!not\s)(?<!never\s)\b(?:now\s+)?available\s+in\s+(?:the\s+current\s+)?`?v1\.89\.0`?", re.IGNORECASE),
            re.compile(r"(?<!not\s)(?<!never\s)\bshipped\s+in\s+`?v1\.89\.0`?", re.IGNORECASE),
            re.compile(r"(?<!not\s)(?<!never\s)\benabled\s+in\s+`?v1\.89\.0`?", re.IGNORECASE),
            re.compile(r"\bnew\s+in\s+`?v1\.89\.0`?", re.IGNORECASE),
            re.compile(r"(?<!not\s)(?<!never\s)\bready\s+in\s+`?v1\.89\.0`?", re.IGNORECASE),
        ),
    },
    "zh-TW": {
        "l3_pattern": re.compile(
            r"^>\s*\u9810\u8a08\u65bc `v1\.90\.0` \u63d0\u4f9b\uff08\u9810\u767c\u4f48\u898f\u683c\u30fb"
            r"`v1\.89\.0` \u5c1a\u672a\u958b\u653e\uff09"
            r"\s*\u00b7\s*\[English\]\(\.\./87-google-auto-setup\.md\)"
            r"\s*\u00b7\s*\[" + re.escape(JA_JP_LABEL) + r"\]\(\.\./ja-JP/87-google-auto-setup\.md\)$"
        ),
        "l5_pattern": re.compile(
            r"^>\s*\*\*\u72c0\u614b\uff1a\u898f\u5283\u8207\u672c\u6a5f\u5b8c\u6210\u5be6\u4f5c\u4e4b"
            r"\u9810\u767c\u4f48\u898f\u683c\uff08`RM-247`\uff09\u3002"
            r"\u76ee\u524d\u5728\u73fe\u884c `v1\.89\.0` \u7248\u672c\u5c1a\u672a\u958b\u653e\u3002\*\*$"
        ),
        "l7_required": ("`v1.89.0`", "`RM-247`", "`v1.90.0`", "\u767c\u4f48\u516c\u544a"),
        "row1_status": "\u5df2\u767c\u4f48\uff08\u672a\u542b `RM-247`\uff09",
        "planned_row_status": "\u9810\u8a08\u63d0\u4f9b\uff0f\u9810\u767c\u4f48\u898f\u683c\uff08`v1.89.0` \u5c1a\u672a\u958b\u653e\uff09",
        "index_row_pattern": re.compile(
            r"\u9810\u8a08\u65bc `v1\.90\.0` \u63d0\u4f9b.*`v1\.89\.0` \u5c1a\u672a\u958b\u653e"
        ),
        "affirmative_patterns": (
            re.compile(r"`?v1\.89\.0`?\s*\u5df2\u958b\u653e"),
            re.compile(r"`?v1\.89\.0`?\s*\u5df2\u63d0\u4f9b"),
            re.compile(r"`?v1\.89\.0`?\s*\u5df2\u652f\u63f4"),
            re.compile(r"`?v1\.89\.0`?\s*\u5df2\u555f\u7528"),
            re.compile(r"\u5728\s*`?v1\.89\.0`?\s*\u53ef\u76f4\u63a5\u4f7f\u7528"),
        ),
    },
    "ja-JP": {
        "l3_pattern": re.compile(
            r"^>\s*`v1\.90\.0` \u3067\u63d0\u4f9b\u4e88\u5b9a\uff08\u30ea\u30ea\u30fc\u30b9\u524d\u4ed5\u69d8\u66f8\u30fb"
            r"`v1\.89\.0` \u3067\u306f\u5229\u7528\u4e0d\u53ef\uff09"
            r"\s*\u00b7\s*\[English\]\(\.\./87-google-auto-setup\.md\)"
            r"\s*\u00b7\s*\[" + re.escape(ZH_TW_LABEL) + r"\]\(\.\./zh-TW/87-google-auto-setup\.md\)$"
        ),
        "l5_pattern": re.compile(
            r"^>\s*\*\*\u72b6\u614b\uff1a\u8a08\u753b\u304a\u3088\u3073\u30ed\u30fc\u30ab\u30eb\u5b9f\u88c5\u6e08\u307f\u306e"
            r"\u30ea\u30ea\u30fc\u30b9\u524d\u4ed5\u69d8\u66f8\uff08`RM-247`\uff09\u3002"
            r"\u73fe\u5728\u306e `v1\.89\.0` \u30ea\u30ea\u30fc\u30b9\u3067\u306f\u5229\u7528\u3067\u304d\u307e\u305b\u3093\u3002\*\*$"
        ),
        "l7_required": ("`v1.89.0`", "`RM-247`", "`v1.90.0`", "\u30ea\u30ea\u30fc\u30b9\u6848\u5185"),
        "row1_status": "\u30ea\u30ea\u30fc\u30b9\u6e08\u307f\uff08`RM-247` \u672a\u53ce\u9332\uff09",
        "planned_row_status": "\u63d0\u4f9b\u4e88\u5b9a\uff0f\u30ea\u30ea\u30fc\u30b9\u524d\u4ed5\u69d8\uff08`v1.89.0` \u672a\u53ce\u9332\uff09",
        "index_row_pattern": re.compile(
            r"`v1\.90\.0` \u3067\u63d0\u4f9b\u4e88\u5b9a.*`v1\.89\.0` \u3067\u306f\u5229\u7528\u4e0d\u53ef"
        ),
        "affirmative_patterns": (
            re.compile(r"`?v1\.89\.0`?\s*\u3067\u5229\u7528\u53ef\u80fd"),
            re.compile(r"`?v1\.89\.0`?.*\u5229\u7528\u3067\u304d\u307e\u3059(?!\u3093)"),
            re.compile(r"`?v1\.89\.0`?\s*\u3067\u63d0\u4f9b\u6e08\u307f"),
            re.compile(r"`?v1\.89\.0`?\s*\u3067\u6709\u52b9\u5316\u6e08\u307f"),
            re.compile(r"`?v1\.89\.0`?\s*\u306b\u53ce\u9332\u6e08\u307f"),
        ),
    },
}

ZERO_EXPOSURE_PROHIBITION_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r"never returned to frontend logs.*never written to LLM conversation history.*"
        r"never persisted in `google-onboarding-state\.json`.*never collected by asking the user to paste secrets",
        re.IGNORECASE,
    ),
    "zh-TW": re.compile(
        r"\u7d55\u4e0d\u56de\u50b3\u81f3\u524d\u7aef\u65e5\u8a8c.*"
        r"\u7d55\u4e0d\u5beb\u5165 LLM \u5c0d\u8a71\u7d00\u9304.*"
        r"\u7d55\u4e0d\u5beb\u5165\u78c1\u789f\u4e0a\u7684 `google-onboarding-state\.json`.*"
        r"\u7d55\u4e0d\u900f\u904e\u63d0\u793a\u8a5e\u8981\u6c42\u4f7f\u7528\u8005\u624b\u52d5\u8cbc\u4e0a"
    ),
    "ja-JP": re.compile(
        r"\u30d5\u30ed\u30f3\u30c8\u30a8\u30f3\u30c9\u30ed\u30b0\u3078\u8fd4\u5374\u3055\u308c\u305a.*"
        r"LLM \u4f1a\u8a71\u5c65\u6b74\u3078\u66f8\u304d\u8fbc\u307e\u308c\u305a.*"
        r"`google-onboarding-state\.json`.*\u4fdd\u5b58\u3055\u308c\u305a.*"
        r"\u30d7\u30ed\u30f3\u30d7\u30c8\u3067\u30e6\u30fc\u30b6\u30fc\u306b\u79d8\u5bc6\u9375\u306e\u624b\u52d5\u8cbc\u308a\u4ed8\u3051\u3092\u6c42\u3081\u308b\u3053\u3068\u3082\u4e00\u5207\u3042\u308a\u307e\u305b\u3093"
    ),
}

NO_ARBITRARY_EXEC_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r"neither TypeScript nor Rust accepts arbitrary local executable file paths.*"
        r"`preferred_browser_executable`.*`browser_executable`.*closed `BrowserFamily` enum",
        re.IGNORECASE,
    ),
    "zh-TW": re.compile(
        r"TypeScript \u8207 Rust \u96d9\u7aef\u7d55\u4e0d\u63a5\u53d7\u4efb\u610f\u672c\u6a5f\u53ef\u57f7\u884c\u6a94\u8def\u5f91.*"
        r"`preferred_browser_executable`.*`browser_executable`.*\u5c01\u9589\u7684 `BrowserFamily` \u679a\u8209"
    ),
    "ja-JP": re.compile(
        r"TypeScript \u3068 Rust \u306e\u53cc\u65b9\u306f\u4efb\u610f\u306e\u5b9f\u884c\u30d5\u30a1\u30a4\u30eb\u30d1\u30b9\u6587\u5b57\u5217\u3092\u53d7\u3051\u4ed8\u3051\u307e\u305b\u3093.*"
        r"`preferred_browser_executable`.*`browser_executable`.*\u9589\u3058\u305f `BrowserFamily` \u5217\u6319\u578b"
    ),
}

NO_SHARED_VENDOR_CRED_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        re.escape(VENDOR_PAIR)
        + r".*does not embed shared multi-tenant OAuth client secrets",
        re.IGNORECASE,
    ),
    "zh-TW": re.compile(
        re.escape(VENDOR_PAIR)
        + r".*\u4e0d\u5728\u7522\u54c1\u5167\u5efa\u8de8\u79df\u6236\u5171\u7528\u7684 OAuth \u7528\u6236\u7aef\u6a5f\u5bc6"
    ),
    "ja-JP": re.compile(
        re.escape(VENDOR_PAIR)
        + r".*\u8907\u6570\u9867\u5ba2\u3067\u5171\u6709\u3059\u308b OAuth \u30af\u30e9\u30a4\u30a2\u30f3\u30c8\u30b7\u30fc\u30af\u30ec\u30c3\u30c8\u3092\u88fd\u54c1\u306b\u7d44\u307f\u8fbc\u307e\u305a"
    ),
}

NOT_VERIFIED_BULLET_PATTERNS: dict[str, tuple[tuple[str, re.Pattern[str]], ...]] = {
    "en": (
        ("gateway 3 targeted unit test groups", re.compile(r"google_onboarding.*personal_accounts.*model_tier::primitive_parity_tests")),
        ("live Google Workspace Enterprise Admin test", re.compile(r"Google Workspace Enterprise Admin", re.IGNORECASE)),
        ("physical Windows and Linux desktop headed browser tests", re.compile(r"Windows.*Linux.*O_NOFOLLOW\s*=\s*0x8000", re.IGNORECASE)),
        ("owner acceptance and release sign-off", re.compile(r"owner.*acceptance.*release", re.IGNORECASE)),
    ),
    "zh-TW": (
        ("gateway 3 targeted unit test groups", re.compile(r"google_onboarding.*personal_accounts.*model_tier::primitive_parity_tests")),
        ("live Google Workspace Enterprise Admin test", re.compile(r"Google Workspace \u4f01\u696d\u7ba1\u7406\u54e1")),
        ("physical Windows and Linux desktop headed browser tests", re.compile(r"Windows.*Linux.*O_NOFOLLOW\s*=\s*0x8000")),
        ("owner acceptance and release sign-off", re.compile(r"\u4e3b\u4eba.*\u9a57\u6536.*\u767c\u7248")),
    ),
    "ja-JP": (
        ("gateway 3 targeted unit test groups", re.compile(r"google_onboarding.*personal_accounts.*model_tier::primitive_parity_tests")),
        ("live Google Workspace Enterprise Admin test", re.compile(r"Google Workspace \u30a8\u30f3\u30bf\u30fc\u30d7\u30e9\u30a4\u30ba\u7ba1\u7406\u8005")),
        ("physical Windows and Linux desktop headed browser tests", re.compile(r"Windows.*Linux.*O_NOFOLLOW\s*=\s*0x8000")),
        ("owner acceptance and release sign-off", re.compile(r"\u30aa\u30fc\u30ca\u30fc.*\u53d7\u5165.*\u627f\u8a8d")),
    ),
}

# Context-aware forbidden zh-TW terms:
# - Allows "stored inside department" compound (negative lookahead on RAM term)
# - Allows "transmitted on the line" compound (negative lookahead on online term)
# - Allows "resource allocation" (explicitly targets proxy/network/file config compounds)
FORBIDDEN_ZH_TW_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    (re.compile(r"\u5185\u5b58"), "Simplified term for RAM"),
    (re.compile(r"\u5167\u5b58(?!\u653e)"), "Mainland term for RAM (excludes compound 'stored inside')"),
    (re.compile(r"\u8fdb\u7a0b"), "Simplified term for process"),
    (re.compile(r"\u9032\u7a0b"), "Mainland term for process"),
    (re.compile(r"\u670d\u52a1\u5668"), "Simplified term for server"),
    (re.compile(r"\u670d\u52d9\u5668"), "Mainland term for server"),
    (re.compile(r"\u6587\u6863"), "Simplified term for document"),
    (re.compile(r"\u6587\u6a94"), "Mainland term for document"),
    (re.compile(r"\u5bbd\u5e26"), "Simplified term for bandwidth"),
    (re.compile(r"\u5bec\u5e36"), "Mainland term for bandwidth"),
    (re.compile(r"\u914d\u7f6e\u6587\u4ef6"), "Mainland term for config file"),
    (re.compile(r"\u914d\u7f6e\u6a94"), "Mainland term for config file"),
    (re.compile(r"\u4ee3\u7406\u914d\u7f6e"), "Mainland term for proxy config (keeps 'resource allocation' allowed)"),
    (re.compile(r"\u7db2\u8def\u914d\u7f6e"), "Mainland term for network config"),
    (re.compile(r"\u8f6f\u4ef6"), "Simplified term for software"),
    (re.compile(r"\u8edf\u4ef6"), "Mainland term for software"),
    (re.compile(r"\u786c\u4ef6"), "Mainland term for hardware"),
    (re.compile(r"\u7f51\u7edc"), "Simplified term for network"),
    (re.compile(r"\u7db2\u7d61"), "Mainland term for network"),
    (re.compile(r"\u6570\u636e\u5e93"), "Simplified term for database"),
    (re.compile(r"\u6578\u64da\u5eab"), "Mainland term for database"),
    (re.compile(r"\u6570\u636e"), "Simplified term for data"),
    (re.compile(r"\u6578\u64da"), "Mainland term for data"),
    (re.compile(r"\u4fe1\u606f"), "Mainland term for information"),
    (re.compile(r"\u8d28\u91cf"), "Simplified term for quality"),
    (re.compile(r"\u8cea\u91cf"), "Mainland term for quality"),
    (re.compile(r"\u9ed8\u8ba4"), "Simplified term for default"),
    (re.compile(r"\u9ed8\u8a8d"), "Mainland term for default"),
    (re.compile(r"\u5185\u6838"), "Simplified term for kernel"),
    (re.compile(r"\u5167\u6838"), "Mainland term for kernel"),
    (re.compile(r"\u7f13\u5b58"), "Simplified term for cache"),
    (re.compile(r"\u7de9\u5b58"), "Mainland term for cache"),
    (re.compile(r"\u955c\u50cf"), "Simplified term for image"),
    (re.compile(r"\u93e1\u50cf"), "Mainland term for image"),
    (re.compile(r"\u62a5\u9519"), "Simplified term for error"),
    (re.compile(r"\u5831\u932f"), "Mainland term for error"),
    (re.compile(r"\u961f\u5217"), "Simplified term for queue"),
    (re.compile(r"\u968a\u5217"), "Mainland term for queue"),
    (re.compile(r"\u9608\u503c"), "Simplified term for threshold"),
    (re.compile(r"\u95be\u503c"), "Mainland term for threshold"),
    (re.compile(r"\u94fe\u8def"), "Simplified term for link"),
    (re.compile(r"\u93c8\u8def"), "Mainland term for link"),
    (re.compile(r"\u6821\u9a8c"), "Simplified term for verify"),
    (re.compile(r"\u6821\u9a57"), "Mainland term for verify"),
    (re.compile(r"\u7b7e\u540d"), "Simplified term for signature"),
    (re.compile(r"\u7c3d\u540d"), "Mainland term for signature"),
    (re.compile(r"\u8bc1\u4e66"), "Simplified term for certificate"),
    (re.compile(r"\u8b49\u66f8"), "Mainland term for certificate"),
    (re.compile(r"\u5e76\u53d1"), "Simplified term for concurrency"),
    (re.compile(r"\u4e26\u767c"), "Mainland term for concurrency"),
    (re.compile(r"\u5f02\u6b65"), "Simplified term for async"),
    (re.compile(r"\u7570\u6b65"), "Mainland term for async"),
    (re.compile(r"\u8c03\u5ea6"), "Simplified term for scheduling"),
    (re.compile(r"\u8abf\u5ea6"), "Mainland term for scheduling"),
    (re.compile(r"\u4ee3\u7801"), "Simplified term for code"),
    (re.compile(r"\u4ee3\u78bc"), "Mainland term for code"),
    (re.compile(r"\u63a5\u53e3"), "Mainland term for interface"),
    (re.compile(r"\u5b57\u6bb5"), "Mainland term for field"),
    (re.compile(r"\u6570\u7ec4"), "Simplified term for array"),
    (re.compile(r"\u6578\u7d44"), "Mainland term for array"),
    (re.compile(r"\u54cd\u5e94"), "Simplified term for response"),
    (re.compile(r"\u97ff\u61c9"), "Mainland term for response"),
    (re.compile(r"\u8bbf\u95ee"), "Simplified term for access"),
    (re.compile(r"\u8a2a\u554f"), "Mainland term for access"),
    (re.compile(r"\u5bc6\u94a5"), "Simplified term for secret key"),
    (re.compile(r"\u5bc6\u9470"), "Mainland term for secret key"),
    (re.compile(r"\u4ee4\u724c"), "Mainland term for token"),
    (re.compile(r"\u5d4c\u5957"), "Mainland term for nested"),
    (re.compile(r"\u5217\u767d"), "Non-idiomatic shorthand for allowlist"),
    (re.compile(r"\u5728\u7ebf"), "Simplified term for online"),
    (re.compile(r"\u5728\u7dda(?!\u8def\u4e0a)"), "Mainland term for online (excludes 'transmitted on the line')"),
)

FORBIDDEN_SIMPLIFIED_CHARS = (
    "\u8fd9", "\u4e3a", "\u4e0e", "\u5bf9", "\u4ece", "\u5c06", "\u4ec5", "\u5907",
    "\u8bbe", "\u8bc1", "\u6743", "\u50a8", "\u5f55", "\u6807", "\u7b7e", "\u53d1",
    "\u5173", "\u673a", "\u6784", "\u65f6", "\u95f4", "\u65e0", "\u8fd0", "\u7ef4",
    "\u8282", "\u7f51", "\u72b6", "\u6001", "\u68c0", "\u6d4b", "\u79bb", "\u7ebf",
    "\u8f6f", "\u6570", "\u8d28", "\u5e93", "\u4e91", "\u70b9", "\u6863", "\u62a5",
    "\u9519", "\u4e66", "\u9a8c", "\u94a5", "\u7f13", "\u8fdb", "\u5e76", "\u5f02",
    "\u8c03", "\u8bbf", "\u95ee", "\u54cd", "\u5e94", "\u7ec4", "\u961f", "\u94fe",
    "\u5bbd", "\u5e26", "\u8ba4", "\u955c", "\u7edc", "\u5185",
)

HTML_COMMENT_RE = re.compile(r"<!--.*?-->", re.DOTALL)
FENCE_RE = re.compile(r"^\s*(```+)(.*)$")
HEADING_RE = re.compile(r"^(#{1,6})\s+(.*)$")
SECTION_NUM_RE = re.compile(r"^(\d+(?:\.\d+)*)\b")
HTML_TAG_RE = re.compile(r"<\s*/?\s*[A-Za-z][A-Za-z0-9]*(?:\s[^>]*)?\s*/?>")
UNQUOTED_NODE_RE = re.compile(r"\b[A-Za-z0-9_]+\[([^\"\]\n]+)\]")
SPECIAL_MERMAID_CHARS_RE = re.compile(r"[()/:=]")
TABLE_ROW_RE = re.compile(r"^\s*\|.*\|\s*$")
TABLE_SEP_RE = re.compile(r"^\s*\|(?:\s*:?-{3,}:?\s*\|)+\s*$")
SCHEME_RE = re.compile(r"^([a-zA-Z][a-zA-Z0-9+.-]*):")

FLOWCHART_SUBGRAPH_RE = re.compile(
    r'^subgraph\s+[A-Za-z_][A-Za-z0-9_]*(?:\["[^"\n]+"\]|\[[^\]"()/:=\n]+\])?$'
)
FLOWCHART_NODE_RE = re.compile(
    r'^[A-Za-z_][A-Za-z0-9_]*(?:\["[^"\n]+"\]|\[[^\]"()/:=\n]+\])$'
)
FLOWCHART_EDGE_FULL_RE = re.compile(
    r'^[A-Za-z_][A-Za-z0-9_]*(?:\["[^"\n]+"\]|\[[^\]"()/:=\n]+\])?'
    r'\s*(?:-->|-\.->|==>)\s*(?:\|"[^"\n]+"\|\s*)?'
    r'[A-Za-z_][A-Za-z0-9_]*(?:\["[^"\n]+"\]|\[[^\]"()/:=\n]+\])?$'
)
STATE_TRANSITION_RE = re.compile(
    r"^(\[\*\]|[A-Za-z_][A-Za-z0-9_]*)\s*-->\s*(\[\*\]|[A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*(.+))?$"
)


def display_rel_path(path: Path, root: Path) -> str:
    """Return a clean lexical relative display path without touching the filesystem."""
    try:
        return path.relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def read_text_safe(path: Path, root: Path) -> tuple[str | None, str | None]:
    """Safely check and read a UTF-8 file, catching OSError and UnicodeDecodeError."""
    rel = display_rel_path(path, root)
    try:
        if not path.is_file():
            return None, f"missing file: {rel}"
        return path.read_text(encoding="utf-8"), None
    except (OSError, UnicodeDecodeError) as exc:
        return None, f"unreadable file {rel}: {exc}"


def strip_html_comments(text: str) -> str:
    """Replace HTML comments with line-preserving spaces so hidden lines cannot bypass checks."""
    return HTML_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), text)


def mask_inline_code(line: str) -> str:
    """Replace paired backtick inline code spans (single or multi-backtick) with spaces."""
    out: list[str] = []
    i = 0
    n = len(line)
    while i < n:
        if line[i] == "`":
            j = i
            while j < n and line[j] == "`":
                j += 1
            ticks = line[i:j]
            close_idx = line.find(ticks, j)
            if close_idx != -1:
                out.append(" " * (close_idx + len(ticks) - i))
                i = close_idx + len(ticks)
                continue
            out.append(ticks)
            i = j
        else:
            out.append(line[i])
            i += 1
    return "".join(out)


def parse_blocks(text: str) -> tuple[list[tuple[int, str]], list[tuple[int, list[str]]], list[str]]:
    """Split markdown into non-fenced visible lines, mermaid blocks, and fence errors."""
    stripped = strip_html_comments(text)
    outside_lines: list[tuple[int, str]] = []
    mermaid_blocks: list[tuple[int, list[str]]] = []
    fence_errors: list[str] = []

    in_fence = False
    fence_char_len = 0
    fence_lang = ""
    fence_start = 0
    current_mermaid: list[str] = []

    for lineno, raw_line in enumerate(stripped.splitlines(), 1):
        m = FENCE_RE.match(raw_line)
        if not in_fence:
            if m:
                in_fence = True
                fence_char_len = len(m.group(1))
                fence_lang = m.group(2).strip().lower()
                fence_start = lineno
                current_mermaid = []
            else:
                outside_lines.append((lineno, raw_line))
        else:
            if m and len(m.group(1)) >= fence_char_len and m.group(2).strip() == "":
                if fence_lang == "mermaid":
                    mermaid_blocks.append((fence_start, current_mermaid))
                in_fence = False
                fence_char_len = 0
                fence_lang = ""
                current_mermaid = []
            elif fence_lang == "mermaid":
                current_mermaid.append(raw_line)

    if in_fence:
        fence_errors.append(f"unclosed fenced code block starting at line {fence_start}")

    return outside_lines, mermaid_blocks, fence_errors


def extract_headings(outside_lines: list[tuple[int, str]], max_level: int = 3) -> list[tuple[int, str | None, str]]:
    """Return (level, numeric_section_id_or_none, title_text) for H1..H<max_level>."""
    headings: list[tuple[int, str | None, str]] = []
    for _, line in outside_lines:
        m = HEADING_RE.match(line)
        if not m:
            continue
        level = len(m.group(1))
        if level > max_level:
            continue
        title = m.group(2).strip()
        num_match = SECTION_NUM_RE.match(title)
        sec_num = num_match.group(1) if num_match else None
        headings.append((level, sec_num, title))
    return headings


def github_slug(heading_text: str) -> str:
    """Compute a GitHub-compatible Markdown heading anchor slug."""
    cleaned = heading_text.strip().lower()
    cleaned = re.sub(r"`+", "", cleaned)
    chars: list[str] = []
    for ch in cleaned:
        if ch.isalnum() or ch in ("_", "-", " "):
            chars.append(ch)
    slug = "".join(chars).replace(" ", "-")
    return slug.strip("-")


def extract_anchor_slugs(text: str) -> set[str]:
    """Return GitHub-style heading anchor slugs (including duplicate -1/-2 suffixes)."""
    outside_lines, _, _ = parse_blocks(text)
    slugs: set[str] = set()
    counts: dict[str, int] = {}
    for _, line in outside_lines:
        m = HEADING_RE.match(line)
        if not m:
            continue
        base = github_slug(m.group(2))
        idx = counts.get(base, 0)
        counts[base] = idx + 1
        slugs.add(base if idx == 0 else f"{base}-{idx}")
    return slugs


def extract_sections(outside_lines: list[tuple[int, str]]) -> dict[str, list[tuple[int, str]]]:
    """Group non-fenced lines by numeric H2/H3 section ID (plus 'pre' before first H2)."""
    sections: dict[str, list[tuple[int, str]]] = {"pre": []}
    current_key = "pre"
    for lineno, line in outside_lines:
        m = HEADING_RE.match(line)
        if m and len(m.group(1)) in (2, 3):
            sec_match = SECTION_NUM_RE.match(m.group(2).strip())
            if sec_match:
                current_key = sec_match.group(1)
                sections.setdefault(current_key, [])
        sections.setdefault(current_key, []).append((lineno, line))
    return sections


def _split_table_cells(line: str) -> list[str]:
    """Split a formal Markdown table row into stripped cell values (preserving escaped pipes)."""
    inner = line.strip()[1:-1]
    placeholder = "\x00PIPE\x00"
    escaped = inner.replace(r"\|", placeholder)
    return [cell.replace(placeholder, r"\|").strip() for cell in escaped.split("|")]


def extract_tables_with_rows(outside_lines: list[tuple[int, str]]) -> list[list[list[str]]]:
    """Extract formal Markdown tables (header + separator + contiguous data rows)."""
    tables: list[list[list[str]]] = []
    i = 0
    n = len(outside_lines)
    while i + 1 < n:
        _, header_line = outside_lines[i]
        _, sep_line = outside_lines[i + 1]
        if TABLE_ROW_RE.match(header_line) and TABLE_SEP_RE.match(sep_line):
            rows: list[list[str]] = [_split_table_cells(header_line)]
            i += 2
            while i < n and TABLE_ROW_RE.match(outside_lines[i][1]):
                rows.append(_split_table_cells(outside_lines[i][1]))
                i += 1
            tables.append(rows)
        else:
            i += 1
    return tables


def extract_formal_table_lines(outside_lines: list[tuple[int, str]]) -> list[tuple[int, str]]:
    """Return data lines belonging to continuous formal Markdown tables (blank lines terminate)."""
    data_lines: list[tuple[int, str]] = []
    i = 0
    n = len(outside_lines)
    while i + 1 < n:
        _, header_line = outside_lines[i]
        _, sep_line = outside_lines[i + 1]
        if TABLE_ROW_RE.match(header_line) and TABLE_SEP_RE.match(sep_line):
            i += 2
            while i < n and TABLE_ROW_RE.match(outside_lines[i][1]):
                data_lines.append(outside_lines[i])
                i += 1
        else:
            i += 1
    return data_lines


def validate_table_row_widths(
    lang: str,
    section_id: str,
    table: list[list[str]],
    expected_cols: int,
    errors: list[str],
) -> set[int]:
    """Verify every row in a table has expected_cols columns; return malformed row indices."""
    bad_rows: set[int] = set()
    for idx, row in enumerate(table):
        if len(row) != expected_cols:
            row_label = "header" if idx == 0 else f"row {idx}"
            errors.append(
                f"{lang}: section {section_id} table {row_label} expected {expected_cols} columns, got {len(row)}"
            )
            bad_rows.add(idx)
    return bad_rows


def extract_visible_links(outside_lines: list[tuple[int, str]]) -> list[tuple[int, str, str]]:
    """Extract visible Markdown inline links (lineno, label, target), excluding ![]() images."""
    links: list[tuple[int, str, str]] = []
    for lineno, line in outside_lines:
        masked = mask_inline_code(line)
        pos = 0
        n = len(masked)
        while pos < n:
            open_br = masked.find("[", pos)
            if open_br == -1:
                break
            if open_br > 0 and masked[open_br - 1] == "!":
                pos = open_br + 1
                continue
            close_br = masked.find("]", open_br + 1)
            if close_br == -1:
                break
            if close_br + 1 < n and masked[close_br + 1] == "(":
                close_paren = masked.find(")", close_br + 2)
                if close_paren != -1:
                    label = line[open_br + 1 : close_br].strip()
                    raw_target = masked[close_br + 2 : close_paren].strip()
                    target = raw_target.split()[0] if raw_target else ""
                    if target.startswith("<") and target.endswith(">"):
                        target = target[1:-1]
                    if target:
                        links.append((lineno, label, target))
                    pos = close_paren + 1
                    continue
            pos = open_br + 1
    return links


def validate_links(
    lang: str,
    rel_path: Path,
    outside_lines: list[tuple[int, str]],
    own_slugs: set[str],
    root: Path,
    slug_cache: dict[Path, set[str]],
    *,
    enforce_locale: bool,
    switcher_lineno: int | None = None,
) -> list[str]:
    """Validate relative links, anchors, case-insensitive external schemes, and locale targets."""
    errors: list[str] = []
    file_dir = (root / rel_path).parent
    try:
        resolved_root = root.resolve()
    except OSError as exc:
        return [f"{lang}: cannot resolve repository root: {exc}"]

    for lineno, _, target in extract_visible_links(outside_lines):
        scheme_match = SCHEME_RE.match(target)
        if scheme_match:
            scheme = scheme_match.group(1).lower()
            if scheme in ("http", "https", "mailto"):
                continue
            errors.append(f"{lang} line {lineno}: unsupported link scheme in {target!r}")
            continue

        if target.startswith("#"):
            anchor = target[1:]
            if anchor not in own_slugs:
                errors.append(f"{lang} line {lineno}: broken same-file anchor #{anchor}")
            continue

        path_part, _, anchor = target.partition("#")
        if not path_part:
            continue

        raw_target_path = file_dir / path_part
        try:
            resolved = raw_target_path.resolve()
            inside_root = resolved.is_relative_to(resolved_root)
        except OSError as exc:
            errors.append(f"{lang} line {lineno}: cannot resolve link target {target!r}: {exc}")
            continue

        if not inside_root:
            errors.append(f"{lang} line {lineno}: link escapes repository root: {target!r}")
            continue

        try:
            exists = resolved.is_file()
        except OSError as exc:
            errors.append(f"{lang} line {lineno}: cannot stat link target {target!r}: {exc}")
            continue

        if not exists:
            errors.append(f"{lang} line {lineno}: broken relative link {target!r}")
            continue

        if anchor:
            if resolved not in slug_cache:
                target_text, read_err = read_text_safe(resolved, resolved_root)
                if read_err is not None:
                    errors.append(f"{lang} line {lineno}: cannot read anchor target {target!r}: {read_err}")
                    continue
                slug_cache[resolved] = extract_anchor_slugs(target_text or "")
            if anchor not in slug_cache[resolved]:
                errors.append(f"{lang} line {lineno}: broken cross-file anchor {target!r}")

        if enforce_locale and lineno != switcher_lineno:
            rel_posix = display_rel_path(resolved, resolved_root)
            if lang == "en" and ("/zh-TW/" in rel_posix or "/ja-JP/" in rel_posix):
                errors.append(f"{lang} line {lineno}: body link crosses into non-English locale: {target!r}")
            elif lang == "zh-TW" and "/ja-JP/" in rel_posix:
                errors.append(f"{lang} line {lineno}: body link crosses into ja-JP locale: {target!r}")
            elif lang == "ja-JP" and "/zh-TW/" in rel_posix:
                errors.append(f"{lang} line {lineno}: body link crosses into zh-TW locale: {target!r}")
            elif lang in ("zh-TW", "ja-JP") and rel_posix.startswith("docs/guides/") and f"/{lang}/" not in rel_posix:
                errors.append(f"{lang} line {lineno}: guide link must target {lang} translation: {target!r}")

    return errors


def _has_balanced_quotes(text: str) -> bool:
    return text.count('"') % 2 == 0


def _has_balanced_brackets(text: str) -> bool:
    in_quote = False
    depth = 0
    for ch in text:
        if ch == '"':
            in_quote = not in_quote
        elif not in_quote:
            if ch == "[":
                depth += 1
            elif ch == "]":
                depth -= 1
                if depth < 0:
                    return False
    return not in_quote and depth == 0


def validate_mermaid_blocks(
    lang: str,
    mermaid_blocks: list[tuple[int, list[str]]],
) -> tuple[list[str], list[list[tuple[str, str, str]]], list[str]]:
    """Static-subset Mermaid validator (not a full parser) covering flowchart and stateDiagram-v2."""
    errors: list[str] = []
    diagram_types: list[str] = []
    state_edges_per_block: list[list[tuple[str, str, str]]] = []

    for start_line, lines in mermaid_blocks:
        non_empty = [
            (start_line + offset, line.strip())
            for offset, line in enumerate(lines, 1)
            if line.strip() and not line.strip().startswith("%%")
        ]
        if not non_empty:
            errors.append(f"{lang} line {start_line}: empty mermaid diagram block")
            continue

        header_lineno, header = non_empty[0]
        parts = header.split()
        dtype = parts[0]

        if dtype == "flowchart":
            if len(parts) != 2 or parts[1] not in VALID_FLOWCHART_DIRECTIONS:
                errors.append(f"{lang} line {header_lineno}: invalid flowchart direction in {header!r}")
            diagram_types.append(dtype)
            body = non_empty[1:]
            if not body:
                errors.append(f"{lang} line {start_line}: flowchart mermaid block has no body statements")
                continue

            subgraph_depth = 0
            edge_count = 0
            for lineno, stripped in body:
                if HTML_TAG_RE.search(stripped):
                    errors.append(f"{lang} line {lineno}: HTML tag is not allowed in mermaid block")
                if not _has_balanced_quotes(stripped):
                    errors.append(f"{lang} line {lineno}: unbalanced quotes in mermaid line")
                if not _has_balanced_brackets(stripped):
                    errors.append(f"{lang} line {lineno}: unbalanced brackets in mermaid line")
                for unquoted in UNQUOTED_NODE_RE.findall(stripped):
                    if SPECIAL_MERMAID_CHARS_RE.search(unquoted):
                        errors.append(
                            f"{lang} line {lineno}: node label with special chars must be quoted: {unquoted!r}"
                        )
                if stripped == "end":
                    if subgraph_depth <= 0:
                        errors.append(f"{lang} line {lineno}: stray 'end' without open subgraph")
                    else:
                        subgraph_depth -= 1
                elif stripped.startswith("subgraph "):
                    if not FLOWCHART_SUBGRAPH_RE.match(stripped):
                        errors.append(f"{lang} line {lineno}: invalid subgraph syntax: {stripped!r}")
                    subgraph_depth += 1
                elif FLOWCHART_EDGE_FULL_RE.match(stripped):
                    edge_count += 1
                elif FLOWCHART_NODE_RE.match(stripped):
                    continue
                else:
                    errors.append(f"{lang} line {lineno}: invalid or truncated flowchart statement: {stripped!r}")

            if subgraph_depth != 0:
                errors.append(f"{lang} line {start_line}: unclosed subgraph block in mermaid flowchart")
            if edge_count == 0:
                errors.append(f"{lang} line {start_line}: flowchart mermaid block has no edges")

        elif dtype == "stateDiagram-v2":
            if len(parts) != 1:
                errors.append(f"{lang} line {header_lineno}: unexpected token after stateDiagram-v2: {header!r}")
            diagram_types.append(dtype)
            body = non_empty[1:]
            if not body:
                errors.append(f"{lang} line {start_line}: stateDiagram-v2 block has no transitions")
                state_edges_per_block.append([])
                continue

            edges: list[tuple[str, str, str]] = []
            for lineno, stripped in body:
                if HTML_TAG_RE.search(stripped):
                    errors.append(f"{lang} line {lineno}: HTML tag is not allowed in mermaid block")
                if not _has_balanced_quotes(stripped):
                    errors.append(f"{lang} line {lineno}: unbalanced quotes in mermaid state transition")
                m = STATE_TRANSITION_RE.match(stripped)
                if not m:
                    errors.append(f"{lang} line {lineno}: invalid stateDiagram-v2 transition syntax: {stripped!r}")
                    continue
                src, dst, label = m.group(1), m.group(2), (m.group(3) or "").strip()
                if label and not (label.startswith('"') and label.endswith('"')):
                    errors.append(f"{lang} line {lineno}: stateDiagram-v2 label must be quoted: {label!r}")
                edges.append((src, dst, label))
            state_edges_per_block.append(edges)

        else:
            errors.append(f"{lang} line {header_lineno}: unsupported mermaid diagram type: {header!r}")

    return diagram_types, state_edges_per_block, errors


def validate_release_status(
    lang: str,
    sections: dict[str, list[tuple[int, str]]],
    outside_lines: list[tuple[int, str]],
) -> tuple[int | None, list[str]]:
    """Independently validate L3 switcher, L5 status banner, L7 note, and section 1 scope table."""
    errors: list[str] = []
    rules = RELEASE_STATUS_RULES[lang]

    quote_lines = [
        (lineno, line.strip())
        for lineno, line in sections.get("pre", [])
        if line.lstrip().startswith(">") and line.strip() != ">"
    ]
    switcher_lineno: int | None = None

    if len(quote_lines) < 3:
        errors.append(
            f"{lang}: top pre-release preamble must contain visible language-switcher, status banner, and scope note"
        )
    else:
        switcher_lineno, l3_line = quote_lines[0]
        l5_lineno, l5_line = quote_lines[1]
        l7_text = "\n".join(line for _, line in quote_lines[2:])

        l3_pat = rules["l3_pattern"]
        assert isinstance(l3_pat, re.Pattern)
        if not l3_pat.fullmatch(l3_line):
            errors.append(
                f"{lang} line {switcher_lineno}: L3 language-switcher line missing localized Pre-Release / not-in-v1.89.0 clause or exact links"
            )

        l5_pat = rules["l5_pattern"]
        assert isinstance(l5_pat, re.Pattern)
        if not l5_pat.fullmatch(l5_line):
            errors.append(
                f"{lang} line {l5_lineno}: L5 status callout line missing complete localized Pre-Release / not-in-v1.89.0 statement"
            )

        for tok in rules["l7_required"]:  # type: ignore[union-attr]
            if tok not in l7_text:
                errors.append(f"{lang}: status callout explanation missing required token {tok!r}")

        l3_links = [(label, target) for _, label, target in extract_visible_links([(switcher_lineno, l3_line)])]
        for req_pair in DOC_SWITCHER_LINKS[lang]:
            if req_pair not in l3_links:
                errors.append(
                    f"{lang} line {switcher_lineno}: L3 switcher missing exact link ({req_pair[0]!r} -> {req_pair[1]!r})"
                )

    sec1_tables = extract_tables_with_rows(sections.get("1", []))
    if not sec1_tables or len(sec1_tables[0]) != 4:
        errors.append(f"{lang}: section 1 release-scope table must contain header + 3 version rows")
    else:
        bad_rows = validate_table_row_widths(lang, "1", sec1_tables[0], 4, errors)
        expected_rows = (
            ("`v1.89.0`", None, rules["row1_status"]),
            ("`v1.90.0`", "WP1", rules["planned_row_status"]),
            ("`v1.90.0`", "WP5", rules["planned_row_status"]),
        )
        for idx, (ver, wp_tok, expected_status) in enumerate(expected_rows, 1):
            if idx in bad_rows:
                continue
            row = sec1_tables[0][idx]
            if ver not in row[0]:
                errors.append(f"{lang}: section 1 row {idx} version cell must contain {ver!r}")
            if wp_tok is not None and ("RM-247" not in row[1] or wp_tok not in row[1]):
                errors.append(f"{lang}: section 1 row {idx} roadmap cell must mention RM-247 and {wp_tok}")
            if row[3] != expected_status:
                errors.append(
                    f"{lang}: section 1 row {idx} status must be {expected_status!r}, got {row[3]!r}"
                )

    for lineno, line in outside_lines:
        for pat in rules["affirmative_patterns"]:  # type: ignore[union-attr]
            if pat.search(line):
                errors.append(f"{lang} line {lineno}: misleading affirmative v1.89.0 availability wording")

    return switcher_lineno, errors


def validate_section_invariants(
    lang: str,
    sections: dict[str, list[tuple[int, str]]],
    state_edges_per_block: list[list[tuple[str, str, str]]],
) -> list[str]:
    """Validate RM-247 technical, security, RBAC, vendor ownership, and Not-Verified invariants."""
    errors: list[str] = []

    sec21_text = "\n".join(line for _, line in sections.get("2.1", []))
    for tok in (
        "user-headed-oauth-builder",
        "computer_use_sessions",
        "preflight_reuse_check",
        "google_signin",
        "oauth_consent",
        "oauth_authorization",
        "degraded_to_step_cards",
        "hl=en",
        *EXPECTED_REDIRECT_PATHS,
    ):
        if tok not in sec21_text:
            errors.append(f"{lang}: section 2.1 missing required token {tok!r}")

    sec31_text = "\n".join(line for _, line in sections.get("3.1", []))
    if not ZERO_EXPOSURE_PROHIBITION_RE[lang].search(sec31_text):
        errors.append(f"{lang}: section 3.1 missing full Zero-Exposure non-exposure prohibition sentence")
    for tok in (
        "GOCSPX-",
        "Authorization",
        "Basic",
        "Bearer",
        "Cookie",
        "Set-Cookie",
        "google.client.import_json",
        "Zeroizing<String>",
        "redact_sensitive_text",
        "redactLauncherText",
    ):
        if tok not in sec31_text:
            errors.append(f"{lang}: section 3.1 missing required Zero-Exposure/redaction token {tok!r}")

    sec32_text = "\n".join(line for _, line in sections.get("3.2", []))
    if not NO_ARBITRARY_EXEC_RE[lang].search(sec32_text):
        errors.append(f"{lang}: section 3.2 missing closed-BrowserFamily / no-arbitrary-executable-path guarantee")
    for fam in EXPECTED_BROWSER_FAMILIES:
        if f"`{fam}`" not in sec32_text:
            errors.append(f"{lang}: section 3.2 missing BrowserFamily member `{fam}`")
    for tok in (
        "tauri::ipc::Request",
        "deny_unknown_fields",
        "google-headed-browser.json",
        "mascot",
        "O_NOFOLLOW",
        "0x8000",
        "0x10000",
        "O_DIRECT",
        "0x0100",
        "0x20000",
        "MAX_CONCURRENT_SESSIONS = 1",
        "RunEvent::ExitRequested",
        "secure_wipe_and_remove",
    ):
        if tok not in sec32_text:
            errors.append(f"{lang}: section 3.2 missing required Tauri security invariant token {tok!r}")

    sec32_tables = extract_tables_with_rows(sections.get("3.2", []))
    if not sec32_tables or len(sec32_tables[0]) != 5:
        errors.append(f"{lang}: section 3.2 IPC command table must contain header + 4 Tauri IPC command rows")
    else:
        bad_rows = validate_table_row_widths(lang, "3.2", sec32_tables[0], 3, errors)
        seen_cmds: list[str] = []
        for idx in range(1, len(sec32_tables[0])):
            if idx in bad_rows:
                continue
            cmd_cell = sec32_tables[0][idx][0].strip("`")
            seen_cmds.append(cmd_cell)
        if not bad_rows and tuple(seen_cmds) != EXPECTED_IPC_COMMANDS:
            errors.append(
                f"{lang}: section 3.2 IPC table commands must be {list(EXPECTED_IPC_COMMANDS)}, got {seen_cmds}"
            )

    if len(state_edges_per_block) != 1:
        errors.append(f"{lang}: expected exactly 1 stateDiagram-v2 block in section 3.3")
    else:
        edge_pairs = {(src, dst) for src, dst, _ in state_edges_per_block[0]}
        for req_edge in REQUIRED_STATE_EDGES:
            if req_edge not in edge_pairs:
                errors.append(f"{lang}: stateDiagram-v2 missing required transition {req_edge[0]} --> {req_edge[1]}")
        for bad_edge in FORBIDDEN_STATE_EDGES:
            if bad_edge in edge_pairs:
                errors.append(f"{lang}: stateDiagram-v2 contains forbidden security-bypass transition {bad_edge[0]} --> {bad_edge[1]}")

    sec41_text = "\n".join(line for _, line in sections.get("4.1", []))
    for tok in ("useAuthStore", "/me/connections", "GoogleEnterpriseHandoffCard", "return null", "isAdmin"):
        if tok not in sec41_text:
            errors.append(f"{lang}: section 4.1 missing required RBAC/handoff token {tok!r}")
    sec41_tables = extract_tables_with_rows(sections.get("4.1", []))
    if not sec41_tables or len(sec41_tables[0]) != 5:
        errors.append(f"{lang}: section 4.1 RBAC matrix must contain header + 4 role rows")
    else:
        validate_table_row_widths(lang, "4.1", sec41_tables[0], 5, errors)

    sec42_text = "\n".join(line for _, line in sections.get("4.2", []))
    if VENDOR_PAIR not in sec42_text:
        errors.append(f"{lang}: section 4.2 missing authoritative vendor identity {VENDOR_PAIR!r}")
    if not NO_SHARED_VENDOR_CRED_RE[lang].search(sec42_text):
        errors.append(f"{lang}: section 4.2 missing explicit no-shared-vendor-OAuth-credentials boundary")

    sec5_tables = extract_tables_with_rows(sections.get("5", []))
    if not sec5_tables or len(sec5_tables[0]) != 6:
        errors.append(f"{lang}: section 5 troubleshooting table must contain header + 5 failure rows")
    else:
        bad_rows = validate_table_row_widths(lang, "5", sec5_tables[0], 3, errors)
        expected_diag = (
            "browser_not_found",
            "oauth_admin_policy_enforced",
            "gcp_page_timeout",
            "oauth_access_denied",
            "MAX_CONCURRENT_SESSIONS",
        )
        for idx, token in enumerate(expected_diag, 1):
            if idx in bad_rows:
                continue
            if token not in sec5_tables[0][idx][0]:
                errors.append(f"{lang}: section 5 troubleshooting row {idx} must cover {token!r}")

    sec6_text = "\n".join(line for _, line in sections.get("6", []))
    for label, pat in NOT_VERIFIED_BULLET_PATTERNS[lang]:
        if not pat.search(sec6_text):
            errors.append(f"{lang}: section 6 missing honest Not-Verified disclosure for {label}")

    return errors


def validate_zh_tw_language(
    lines: list[tuple[int, str]],
    mermaid_blocks: list[tuple[int, list[str]]] | None = None,
    *,
    source_label: str = "zh-TW",
) -> list[str]:
    """Validate zh-TW prose and Mermaid labels against simplified/Mainland terms."""
    errors: list[str] = []
    check_lines: list[tuple[int, str]] = list(lines)
    if mermaid_blocks:
        for start_line, mlines in mermaid_blocks:
            for offset, line in enumerate(mlines, 1):
                check_lines.append((start_line + offset, line))

    for lineno, line in check_lines:
        cleaned = mask_inline_code(line)
        for pat, reason in FORBIDDEN_ZH_TW_PATTERNS:
            if pat.search(cleaned):
                errors.append(f"{source_label} line {lineno}: forbidden term ({reason})")
        for ch in FORBIDDEN_SIMPLIFIED_CHARS:
            if ch in cleaned:
                errors.append(f"{source_label} line {lineno}: simplified character U+{ord(ch):04X}")

    return errors


def validate_index_files(
    root: Path,
    slug_cache: dict[Path, set[str]],
    index_overrides: dict[Path, str] | None = None,
) -> list[str]:
    """Validate single formal continuous table row, clickable links, status, and headers in 4 indexes."""
    errors: list[str] = []

    for index_rel, cfg in INDEX_CONFIG.items():
        index_path = root / index_rel
        if index_overrides is not None and index_rel in index_overrides:
            index_text = index_overrides[index_rel]
        else:
            index_text, read_err = read_text_safe(index_path, root)
            if read_err is not None:
                errors.append(read_err)
                continue
            index_text = index_text or ""

        outside_lines, _, fence_errors = parse_blocks(index_text)
        errors.extend(f"{display_rel_path(index_path, root)}: {err}" for err in fence_errors)

        formal_table_linenos = {ln for ln, _ in extract_formal_table_lines(outside_lines)}
        visible_mentions: list[tuple[int, str, list[tuple[str, str]]]] = []
        for lineno, line in outside_lines:
            row_links = [(label, target) for _, label, target in extract_visible_links([(lineno, line)])]
            has_link_mention = any(DOC_FILENAME in target for _, target in row_links)
            has_text_mention = DOC_FILENAME in mask_inline_code(line)
            if has_link_mention or has_text_mention:
                visible_mentions.append((lineno, line, row_links))

        if len(visible_mentions) != 1:
            errors.append(
                f"{index_rel.as_posix()}: expected {DOC_FILENAME} on exactly 1 visible line, found {len(visible_mentions)} lines"
            )
            continue

        row_lineno, row_line, row_links = visible_mentions[0]
        if row_lineno not in formal_table_linenos:
            errors.append(
                f"{index_rel.as_posix()} line {row_lineno}: {DOC_FILENAME} entry must reside inside a continuous formal Markdown table"
            )
            continue

        required_links = cfg["required_links"]
        assert isinstance(required_links, tuple)
        for req_label, req_target in required_links:
            if req_label is None:
                if not any(target == req_target for _, target in row_links):
                    errors.append(
                        f"{index_rel.as_posix()} line {row_lineno}: missing clickable link to {req_target!r}"
                    )
            else:
                if (req_label, req_target) not in row_links:
                    errors.append(
                        f"{index_rel.as_posix()} line {row_lineno}: missing clickable link ({req_label!r} -> {req_target!r})"
                    )

        errors.extend(
            validate_links(
                index_rel.as_posix(),
                index_rel,
                [(row_lineno, row_line)],
                extract_anchor_slugs(index_text),
                root,
                slug_cache,
                enforce_locale=False,
            )
        )

        lang = str(cfg["lang"])
        rules = RELEASE_STATUS_RULES[lang]
        index_pat = rules["index_row_pattern"]
        assert isinstance(index_pat, re.Pattern)
        if not index_pat.search(row_line):
            errors.append(
                f"{index_rel.as_posix()} line {row_lineno}: index row missing required localized Pre-Release / not-in-v1.89.0 clause"
            )
        for pat in rules["affirmative_patterns"]:  # type: ignore[union-attr]
            if pat.search(row_line):
                errors.append(
                    f"{index_rel.as_posix()} line {row_lineno}: misleading affirmative v1.89.0 wording in index row"
                )
        if lang == "zh-TW":
            errors.extend(
                validate_zh_tw_language([(row_lineno, row_line)], source_label=index_rel.as_posix())
            )

        if cfg["check_header_version"]:
            header_slice = "\n".join(line for _, line in outside_lines[:5])
            if "v1.62.0" in header_slice or "v1.89.0" not in header_slice:
                errors.append(
                    f"{index_rel.as_posix()}: feature index header version must align with v1.89.0 baseline"
                )
            # Ensure no legacy blank-line table split between #78 and #79.
            idx_lines = [line for _, line in outside_lines]
            for pos, line in enumerate(idx_lines):
                if "78-action-claim-check.md" in line and pos + 1 < len(idx_lines):
                    if not TABLE_ROW_RE.match(idx_lines[pos + 1]):
                        errors.append(
                            f"{index_rel.as_posix()}: feature index table is broken immediately after #78"
                        )
                    break

    return errors


def check_docs(
    root: Path = ROOT,
    doc_overrides: dict[str, str] | None = None,
    index_overrides: dict[Path, str] | None = None,
) -> list[str]:
    """Run all deterministic contract checks across the 3 trilingual docs and 4 indexes."""
    errors: list[str] = []
    texts: dict[str, str] = {}
    slug_cache: dict[Path, set[str]] = {}

    for lang, rel_path in DOC_PATHS.items():
        if doc_overrides is not None and lang in doc_overrides:
            texts[lang] = doc_overrides[lang]
        else:
            content, read_err = read_text_safe(root / rel_path, root)
            if read_err is not None:
                errors.append(read_err)
                continue
            texts[lang] = content or ""

    if len(texts) != len(DOC_PATHS):
        return errors

    outlines: dict[str, list[tuple[int, str | None]]] = {}
    for lang, rel_path in DOC_PATHS.items():
        text = texts[lang]
        outside_lines, mermaid_blocks, fence_errors = parse_blocks(text)
        errors.extend(f"{lang}: {err}" for err in fence_errors)

        headings = extract_headings(outside_lines, max_level=3)
        outlines[lang] = [(lvl, sec_num) for lvl, sec_num, _ in headings]
        own_slugs = extract_anchor_slugs(text)
        try:
            slug_cache[(root / rel_path).resolve()] = own_slugs
        except OSError:
            pass

        sections = extract_sections(outside_lines)
        switcher_lineno, rel_errors = validate_release_status(lang, sections, outside_lines)
        errors.extend(rel_errors)

        errors.extend(
            validate_links(
                lang,
                rel_path,
                outside_lines,
                own_slugs,
                root,
                slug_cache,
                enforce_locale=True,
                switcher_lineno=switcher_lineno,
            )
        )

        diagram_types, state_edges_per_block, mermaid_errors = validate_mermaid_blocks(lang, mermaid_blocks)
        errors.extend(mermaid_errors)
        if diagram_types != EXPECTED_MERMAID_TYPES:
            errors.append(
                f"{lang}: expected Mermaid diagram types {EXPECTED_MERMAID_TYPES}, got {diagram_types}"
            )

        errors.extend(validate_section_invariants(lang, sections, state_edges_per_block))

        if lang == "zh-TW":
            errors.extend(validate_zh_tw_language(outside_lines, mermaid_blocks, source_label="zh-TW"))

    en_outline = outlines["en"]
    for lang in ("zh-TW", "ja-JP"):
        if outlines[lang] != en_outline:
            errors.append(
                f"{lang}: H1-H3 structural outline mismatch against en: {outlines[lang]} != {en_outline}"
            )

    errors.extend(validate_index_files(root, slug_cache, index_overrides=index_overrides))
    return errors


def check_repository(root: Path = ROOT) -> list[str]:
    """Entry point for checking the repository on disk."""
    return check_docs(root=root)


if __name__ == "__main__":
    failures = check_repository()
    if failures:
        print("\n".join(failures), file=sys.stderr)
        sys.exit(1)
    print(
        "Google Auto-Setup trilingual docs (RM-247): symmetry, Pre-Release status, "
        "Zero-Exposure, closed BrowserFamily, Mermaid subset, links, indexes, and zh-TW checks passed"
    )
