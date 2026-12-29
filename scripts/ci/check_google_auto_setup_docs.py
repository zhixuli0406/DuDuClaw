#!/usr/bin/env python3
"""Deterministic contract validator for RM-247 Google Auto-Setup trilingual docs.

Validates:
- Structural symmetry across en, zh-TW, and ja-JP feature docs (H1-H3 outline).
- Honest Pre-Release status (v1.90.0 planned; default desktop autoBuilderRuntime
  wiring pending; not available in v1.89.0) across L3, L5, L7, section 1, and 4 indexes.
- Zero-Exposure trust boundaries (vendor/LLM non-exposure vs customer-owned trusted
  Gateway import & Dropzone UI), exact BrowserDriver never-methods, dual-side redaction.
- Closed BrowserFamily 5-member contract, zero arbitrary executable path prohibition,
  per-row validation of all 4 native Tauri IPC commands, main-window-only ACL,
  TS vs Rust cleanup_mode semantics, downloads/ wipe scope, and O_NOFOLLOW ABI flags.
- Complete exact-set stateDiagram-v2 transition validation (no missing/extra/duplicate
  edges) and OAuth verification completion-label lock.
- Per-row Personal vs Enterprise RBAC matrix (including personal_accounts.list vs
  !is_personal write guards, /me/connections, /me/google/authorize, and fail-closed
  isAdmin narrowing direction) and vendor vs customer project ownership.
- Verification evidence attribution (d3da64395 vs 17063972f vs this docs branch) and
  negative-semantics lock on all 5 Not-Verified items.
- CommonMark exact-run inline-code masking, visible link extraction (excluding images),
  bidirectional cross-locale link blocking, GitHub anchor validation, contiguous-line
  formal table validation, whole-index contradiction scanning, and lexical safe I/O.

Pure Python 3 standard library only; 100% ASCII source.
"""
from __future__ import annotations

import os
from pathlib import Path
import re
import sys

# Pure lexical default root (zero Path.resolve() calls at module import time).
ROOT = Path(os.path.abspath(__file__)).parents[2]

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
        "expected_cols": 2,
        "expected_row_num": None,
        "expected_link_count": 3,
        "required_links": (
            ("features/87-google-auto-setup.md", "features/87-google-auto-setup.md"),
            (ZH_TW_LABEL, "features/zh-TW/87-google-auto-setup.md"),
            (JA_JP_LABEL, "features/ja-JP/87-google-auto-setup.md"),
        ),
    },
    Path("docs/features/README.md"): {
        "lang": "en",
        "check_header_version": True,
        "expected_cols": 3,
        "expected_row_num": "87",
        "expected_link_count": 1,
        "required_links": ((None, "87-google-auto-setup.md"),),
    },
    Path("docs/features/zh-TW/README.md"): {
        "lang": "zh-TW",
        "check_header_version": True,
        "expected_cols": 3,
        "expected_row_num": "87",
        "expected_link_count": 1,
        "required_links": ((None, "87-google-auto-setup.md"),),
    },
    Path("docs/features/ja-JP/README.md"): {
        "lang": "ja-JP",
        "check_header_version": True,
        "expected_cols": 3,
        "expected_row_num": "87",
        "expected_link_count": 1,
        "required_links": ((None, "87-google-auto-setup.md"),),
    },
}

INDEX_FEATURE_MENTION_RE = re.compile(
    r"RM-247|87-google-auto-setup\.md|Google Account Auto-Setup|"
    r"Google \u5e33\u865f\u81ea\u52d5\u5efa\u7f6e|"
    r"Google \u30a2\u30ab\u30a6\u30f3\u30c8\u81ea\u52d5\u30bb\u30c3\u30c8\u30a2\u30c3\u30d7",
    re.IGNORECASE,
)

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

EXPECTED_DRIVER_NEVER_METHODS = (
    "screenshot",
    "captureScreenshot",
    "capturePageSnapshot",
    "getOuterHtml",
    "readDomText",
)

# Complete authoritative transition set for section 3.3 stateDiagram-v2.
# Any missing, extra, or duplicate transition is rejected fail-closed.
EXPECTED_STATE_EDGES: tuple[tuple[str, str], ...] = (
    ("[*]", "PreflightReuse"),
    ("PreflightReuse", "AwaitOAuthAuth"),
    ("PreflightReuse", "LaunchHeadedBrowser"),
    ("LaunchHeadedBrowser", "AwaitGoogleSignin"),
    ("LaunchHeadedBrowser", "StepCardsFallback"),
    ("LaunchHeadedBrowser", "Failed"),
    ("AwaitGoogleSignin", "ProjectAndApis"),
    ("AwaitGoogleSignin", "StepCardsFallback"),
    ("AwaitGoogleSignin", "SecureCleanup"),
    ("ProjectAndApis", "AwaitOAuthConsent"),
    ("ProjectAndApis", "StepCardsFallback"),
    ("ProjectAndApis", "Failed"),
    ("AwaitOAuthConsent", "ZeroExposureCapture"),
    ("AwaitOAuthConsent", "StepCardsFallback"),
    ("AwaitOAuthConsent", "SecureCleanup"),
    ("ZeroExposureCapture", "AwaitOAuthAuth"),
    ("ZeroExposureCapture", "Failed"),
    ("AwaitOAuthAuth", "Completed"),
    ("AwaitOAuthAuth", "StepCardsFallback"),
    ("AwaitOAuthAuth", "SecureCleanup"),
    ("Failed", "StepCardsFallback"),
    ("Failed", "SecureCleanup"),
    ("StepCardsFallback", "SecureCleanup"),
    ("Completed", "SecureCleanup"),
    ("SecureCleanup", "[*]"),
)

OAUTH_COMPLETED_LABEL_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r'^"Live OAuth verification succeeded"$'),
    "zh-TW": re.compile(r'^"\u5373\u6642 OAuth \u6388\u6b0a\u9a57\u8b49\u901a\u904e"$'),
    "ja-JP": re.compile(r'^"\u5b9f OAuth \u8a8d\u53ef\u306e\u691c\u8a3c\u5b8c\u4e86"$'),
}

LAUNCH_DEGRADE_LABEL_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r'^"Auto-degrade when fallback handler is wired and autoDegraded = true"$'),
    "zh-TW": re.compile(
        r'^"\u5df2\u63a5\u901a\u964d\u7d1a\u8655\u7406\u4e14\u6536\u5230\u660e\u78ba\u81ea\u52d5\u964d\u7d1a\u4e8b\u4ef6\uff08autoDegraded = true\uff09"$'
    ),
    "ja-JP": re.compile(
        r'^"\u964d\u683c\u30cf\u30f3\u30c9\u30e9\u63a5\u7d9a\u6e08\u307f\u304b\u3064\u660e\u793a\u7684\u81ea\u52d5\u964d\u683c\u30a4\u30d9\u30f3\u30c8\uff08autoDegraded = true\uff09\u53d7\u4fe1\u6642"$'
    ),
}

LAUNCH_FAILED_LABEL_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r'^"Unconverted launch error \(no fallback callback or general launch Error\)"$'),
    "zh-TW": re.compile(
        r'^"\u672a\u8f49\u63db\u4e4b\u555f\u52d5\u932f\u8aa4\uff08\u672a\u63a5\u964d\u7d1a\u56de\u547c\u6216\u62cb\u51fa\u4e00\u822c\u555f\u52d5\u932f\u8aa4\uff09"$'
    ),
    "ja-JP": re.compile(
        r'^"\u672a\u5909\u63db\u306e\u8d77\u52d5\u30a8\u30e9\u30fc\uff08\u964d\u683c\u30b3\u30fc\u30eb\u30d0\u30c3\u30af\u672a\u63a5\u7d9a\u307e\u305f\u306f\u4e00\u822c\u8d77\u52d5\u30a8\u30e9\u30fc\uff09"$'
    ),
}

RELEASE_STATUS_RULES: dict[str, dict[str, object]] = {
    "en": {
        "l3_pattern": re.compile(
            r"^>\s*Planned for `v1\.90\.0` \(Pre-Release Specification \u2014 not available in `v1\.89\.0`\)"
            r"\s*\u00b7\s*\[" + re.escape(ZH_TW_LABEL) + r"\]\(zh-TW/87-google-auto-setup\.md\)"
            r"\s*\u00b7\s*\[" + re.escape(JA_JP_LABEL) + r"\]\(ja-JP/87-google-auto-setup\.md\)$"
        ),
        "l5_pattern": re.compile(
            r"^>\s*\*\*Status:\s*Planned Pre-Release specification \(`RM-247`\);\s*"
            r"underlying components are implemented on an independent branch,\s*"
            r"while default desktop wizard wiring \(`autoBuilderRuntime`\) and acceptance remain pending\.\s*"
            r"Not available in the current `v1\.89\.0` release\.\*\*$"
        ),
        "l7_required": (
            "`v1.89.0`",
            "`RM-247`",
            "`v1.90.0`",
            "`GoogleIntegrationPage`",
            "`GoogleSetupWizard`",
            "`autoBuilderRuntime`",
            "release announcement",
        ),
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
            r"^>\s*\*\*\u72c0\u614b\uff1a\u898f\u5283\u4e2d\u4e4b\u9810\u767c\u4f48\u898f\u683c\uff08`RM-247`\uff09\uff1b"
            r"\u5e95\u5c64\u5143\u4ef6\u5df2\u65bc\u7368\u7acb\u5206\u652f\u5b8c\u6210\u5be6\u4f5c\uff0c"
            r"\u9810\u8a2d\u684c\u9762\u7cbe\u9748\u5165\u53e3\uff08`autoBuilderRuntime`\uff09\u4e32\u63a5\u8207\u9a57\u6536\u5c1a\u5f85\u5b8c\u6210\u3002"
            r"\u73fe\u884c `v1\.89\.0` \u7248\u672c\u5c1a\u672a\u958b\u653e\u3002\*\*$"
        ),
        "l7_required": (
            "`v1.89.0`",
            "`RM-247`",
            "`v1.90.0`",
            "`GoogleIntegrationPage`",
            "`GoogleSetupWizard`",
            "`autoBuilderRuntime`",
            "\u767c\u4f48\u516c\u544a",
        ),
        "row1_status": "\u5df2\u767c\u4f48\uff08\u672a\u542b `RM-247`\uff09",
        "planned_row_status": "\u9810\u8a08\u63d0\u4f9b\uff0f\u9810\u767c\u4f48\u898f\u683c\uff08`v1.89.0` \u5c1a\u672a\u958b\u653e\uff09",
        "index_row_pattern": re.compile(
            r"\u9810\u8a08\u65bc `v1\.90\.0` \u63d0\u4f9b.*`v1\.89\.0` \u5c1a\u672a\u958b\u653e"
        ),
        "affirmative_patterns": (
            re.compile(r"`?v1\.89\.0`?\s*(?:\u7248\u672c)?\s*(?:\u5df2\u958b\u653e|\u5df2\u63d0\u4f9b|\u5df2\u652f\u63f4|\u5df2\u555f\u7528|\u5df2\u4e0a\u7dda)"),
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
            r"^>\s*\*\*\u72b6\u614b\uff1a\u8a08\u753b\u4e2d\u306e\u30ea\u30ea\u30fc\u30b9\u524d\u4ed5\u69d8\u66f8\uff08`RM-247`\uff09\u3002"
            r"\u57fa\u76e4\u30b3\u30f3\u30dd\u30fc\u30cd\u30f3\u30c8\u306f\u72ec\u7acb\u30d6\u30e9\u30f3\u30c1\u3067\u5b9f\u88c5\u6e08\u307f\u3067\u3059\u304c\u3001"
            r"\u65e2\u5b9a\u30c7\u30b9\u30af\u30c8\u30c3\u30d7\u30a6\u30a3\u30b6\u30fc\u30c9\u5165\u53e3\uff08`autoBuilderRuntime`\uff09\u306e\u63a5\u7d9a\u3068\u53d7\u5165\u691c\u8a3c\u306f\u672a\u5b8c\u4e86\u3067\u3059\u3002"
            r"\u73fe\u5728\u306e `v1\.89\.0` \u30ea\u30ea\u30fc\u30b9\u3067\u306f\u5229\u7528\u3067\u304d\u307e\u305b\u3093\u3002\*\*$"
        ),
        "l7_required": (
            "`v1.89.0`",
            "`RM-247`",
            "`v1.90.0`",
            "`GoogleIntegrationPage`",
            "`GoogleSetupWizard`",
            "`autoBuilderRuntime`",
            "\u30ea\u30ea\u30fc\u30b9\u6848\u5185",
        ),
        "row1_status": "\u30ea\u30ea\u30fc\u30b9\u6e08\u307f\uff08`RM-247` \u672a\u53ce\u9332\uff09",
        "planned_row_status": "\u63d0\u4f9b\u4e88\u5b9a\uff0f\u30ea\u30ea\u30fc\u30b9\u524d\u4ed5\u69d8\uff08`v1.89.0` \u672a\u53ce\u9332\uff09",
        "index_row_pattern": re.compile(
            r"`v1\.90\.0` \u3067\u63d0\u4f9b\u4e88\u5b9a.*`v1\.89\.0` \u3067\u306f\u5229\u7528\u4e0d\u53ef"
        ),
        "affirmative_patterns": (
            re.compile(r"`?v1\.89\.0`?\s*(?:\u3067\u306f?\u5229\u7528\u53ef\u80fd|\u3067\u63d0\u4f9b\u6e08\u307f|\u3067\u6709\u52b9\u5316\u6e08\u307f|\u306b\u53ce\u9332\u6e08\u307f)"),
            re.compile(r"`?v1\.89\.0`?.*\u5229\u7528\u3067\u304d\u307e\u3059(?!\u3093)"),
        ),
    },
}

# Full-bullet Zero-Exposure prohibition (locks complete object set + negative verbs in one bullet).
ZERO_EXPOSURE_PROHIBITION_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r"Plaintext OAuth `client_secret` values \(including `GOCSPX-\.\.\.`\),\s*"
        r"Refresh/Access Tokens \(`1//\.\.\.`\),\s*"
        r"`Authorization` headers \(including `Basic` and `Bearer`\),\s*"
        r"`Proxy-Authorization`,\s*`Cookie`,\s*and `Set-Cookie` headers\s+"
        r"are never sent to vendor servers,\s*"
        r"never returned to frontend logs,\s*"
        r"never written to LLM conversation history,\s*"
        r"never persisted in `google-onboarding-state\.json` \(`0600`\),\s*"
        r"and never collected by asking the user to paste secrets into chat prompts\."
    ),
    "zh-TW": re.compile(
        r"\u660e\u6587 OAuth `client_secret`\uff08\u542b `GOCSPX-\.\.\.`\uff09\u3001"
        r"Refresh\uff0fAccess Token\uff08`1//\.\.\.`\uff09\u3001"
        r"`Authorization`\uff08\u542b `Basic` \u8207 `Bearer`\uff09\u3001"
        r"`Proxy-Authorization`\u3001`Cookie` \u8207 `Set-Cookie` \u6a19\u982d"
        r"\u7d55\u4e0d\u9001\u5f80\u539f\u5ee0\u4f3a\u670d\u5668\u3001"
        r"\u7d55\u4e0d\u56de\u50b3\u81f3\u524d\u7aef\u65e5\u8a8c\u3001"
        r"\u7d55\u4e0d\u5beb\u5165 LLM \u5c0d\u8a71\u7d00\u9304\u3001"
        r"\u7d55\u4e0d\u5beb\u5165\u78c1\u789f\u4e0a\u7684 `google-onboarding-state\.json`\uff08`0600`\uff09\uff0c"
        r"\u4e5f\u7d55\u4e0d\u900f\u904e\u63d0\u793a\u8a5e\u8981\u6c42\u4f7f\u7528\u8005\u624b\u52d5\u8cbc\u4e0a\u91d1\u9470\u3002"
    ),
    "ja-JP": re.compile(
        r"\u5e73\u6587\u306e OAuth `client_secret`\uff08`GOCSPX-\.\.\.` \u3092\u542b\u3080\uff09\u3001"
        r"\u30ea\u30d5\u30ec\u30c3\u30b7\u30e5\uff0f\u30a2\u30af\u30bb\u30b9\u30c8\u30fc\u30af\u30f3\uff08`1//\.\.\.`\uff09\u3001"
        r"`Authorization`\uff08`Basic`\u30fb`Bearer` \u3092\u542b\u3080\uff09\u3001"
        r"`Proxy-Authorization`\u3001`Cookie`\u3001`Set-Cookie` \u30d8\u30c3\u30c0\u30fc\u306f\u3001"
        r"\u958b\u767a\u5143\u30b5\u30fc\u30d0\u30fc\u3078\u9001\u4fe1\u3055\u308c\u305a\u3001"
        r"\u30d5\u30ed\u30f3\u30c8\u30a8\u30f3\u30c9\u30ed\u30b0\u3078\u8fd4\u5374\u3055\u308c\u305a\u3001"
        r"LLM \u4f1a\u8a71\u5c65\u6b74\u3078\u66f8\u304d\u8fbc\u307e\u308c\u305a\u3001"
        r"`google-onboarding-state\.json`\uff08`0600`\uff09\u3078\u4fdd\u5b58\u3055\u308c\u305a\u3001"
        r"\u30d7\u30ed\u30f3\u30d7\u30c8\u3067\u30e6\u30fc\u30b6\u30fc\u306b\u79d8\u5bc6\u9375\u306e\u624b\u52d5\u8cbc\u308a\u4ed8\u3051\u3092\u6c42\u3081\u308b\u3053\u3068\u3082\u4e00\u5207\u3042\u308a\u307e\u305b\u3093\u3002"
    ),
}

# Exact prohibition of arbitrary local executable paths (forbids flipping to permitted).
NO_ARBITRARY_EXEC_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r"neither TypeScript nor Rust accepts arbitrary local executable file paths:\s*"
        r"`preferred_browser_executable` and `browser_executable` are permanently forbidden and removed from the wire contract\."
    ),
    "zh-TW": re.compile(
        r"TypeScript \u8207 Rust \u96d9\u7aef\u7d55\u4e0d\u63a5\u53d7\u4efb\u610f\u672c\u6a5f\u53ef\u57f7\u884c\u6a94\u8def\u5f91\uff1a"
        r"`preferred_browser_executable` \u8207 `browser_executable` \u5df2\u5f9e\u50b3\u8f38\u5951\u7d04\u5fb9\u5e95\u79fb\u9664\u4e26\u6c38\u4e45\u7981\u6b62\u3002"
    ),
    "ja-JP": re.compile(
        r"TypeScript \u3068 Rust \u306e\u53cc\u65b9\u306f\u4efb\u610f\u306e\u5b9f\u884c\u30d5\u30a1\u30a4\u30eb\u30d1\u30b9\u6587\u5b57\u5217\u3092\u53d7\u3051\u4ed8\u3051\u307e\u305b\u3093\u3002"
        r"`preferred_browser_executable` \u3068 `browser_executable` \u306f\u30ef\u30a4\u30e4\u5951\u7d04\u304b\u3089\u5b8c\u5168\u306b\u524a\u9664\u30fb\u7981\u6b62\u3055\u308c\u3066\u3044\u307e\u3059\u3002"
    ),
}

BROWSER_FAMILY_CLAUSE_RE = re.compile(
    r"`BrowserFamily`[^\n(\uff08]*[\(\uff08]([^)\uff09\n]+)[\)\uff09]"
)

# Full-consumption exact list pattern for the 5 lowercase backticked BrowserFamily members.
BROWSER_FAMILY_EXACT_LIST_RE = re.compile(
    r"^`chrome`(?:,\s*|\u3001)`chromium`(?:,\s*|\u3001)`edge`(?:,\s*|\u3001)`brave`(?:,\s*|\u3001)`arc`$"
)

# Exact closed sets of backtick-quoted tokens permitted in each IPC input cell (rows 1..4).
EXPECTED_IPC_INPUT_TOKEN_SETS: tuple[frozenset[str], ...] = (
    frozenset({"{}", "null", "HeadedBrowserProbeRequest"}),
    frozenset(
        {
            "initial_url",
            "isolation_domain",
            "headless",
            "enforce_dir_mode_0700",
            "preferred_browser_family",
            "BrowserFamily",
        }
    ),
    frozenset({"session_id", "HeadedBrowserCdpEndpointRequest"}),
    frozenset(
        {
            "session_id",
            "cleanup_mode",
            "reason",
            "HeadedBrowserCleanupRequest",
            'cleanup_mode = "secure_wipe_and_remove"',
        }
    ),
)

STRAY_SNAKE_IDENT_RE = re.compile(r"\b[a-z][a-z0-9]*(?:_[a-z0-9]+)+\b")

# Exact full-cell match for all 4 IPC input cells per locale (blocks unquoted single-word,
# camelCase, and CJK-adjacent extra fields in addition to backtick-set diagnostics).
EXPECTED_IPC_INPUT_CELLS: dict[str, tuple[str, str, str, str]] = {
    "en": (
        "Empty JSON object `{}` or `null` (`HeadedBrowserProbeRequest`)",
        "`initial_url`, `isolation_domain`, `headless`, `enforce_dir_mode_0700`, `preferred_browser_family` (closed `BrowserFamily` enum)",
        "`session_id` (`HeadedBrowserCdpEndpointRequest`)",
        '`session_id`, optional `cleanup_mode`, optional `reason` (`HeadedBrowserCleanupRequest`; TypeScript standard caller always sends `cleanup_mode = "secure_wipe_and_remove"`)',
    ),
    "zh-TW": (
        "\u7a7a JSON \u7269\u4ef6 `{}` \u6216 `null`\uff08`HeadedBrowserProbeRequest`\uff09",
        "`initial_url`\u3001`isolation_domain`\u3001`headless`\u3001`enforce_dir_mode_0700`\u3001`preferred_browser_family`\uff08\u5c01\u9589 `BrowserFamily` \u679a\u8209\uff09",
        "`session_id`\uff08`HeadedBrowserCdpEndpointRequest`\uff09",
        '`session_id`\u3001\u9078\u586b `cleanup_mode`\u3001\u9078\u586b `reason`\uff08`HeadedBrowserCleanupRequest`\uff1bTS \u6a19\u6e96\u547c\u53eb\u56fa\u5b9a\u50b3\u5165 `cleanup_mode = "secure_wipe_and_remove"`\uff09',
    ),
    "ja-JP": (
        "\u7a7a\u306e JSON \u30aa\u30d6\u30b8\u30a7\u30af\u30c8 `{}` \u307e\u305f\u306f `null`\uff08`HeadedBrowserProbeRequest`\uff09",
        "`initial_url`\u3001`isolation_domain`\u3001`headless`\u3001`enforce_dir_mode_0700`\u3001`preferred_browser_family`\uff08\u9589\u3058\u305f `BrowserFamily` \u5217\u6319\u578b\uff09",
        "`session_id`\uff08`HeadedBrowserCdpEndpointRequest`\uff09",
        '`session_id`\u3001\u4efb\u610f\u306e `cleanup_mode`\u3001\u4efb\u610f\u306e `reason`\uff08`HeadedBrowserCleanupRequest`\u3002TS \u6a19\u6e96\u547c\u3073\u51fa\u3057\u306f\u5e38\u306b `cleanup_mode = "secure_wipe_and_remove"` \u3092\u9001\u4fe1\uff09',
    ),
}

# Bounded full-clause CDP traversal rejection patterns (both parentheses included).
CDP_REJECTS_DOTDOT_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r"\(rejects `\.\.` traversal\)"),
    "zh-TW": re.compile(r"\uff08\u62d2\u6536 `\.\.` \u8def\u5f91\u904d\u6b77\uff09"),
    "ja-JP": re.compile(r"\uff08`\.\.` \u3092\u62d2\u5426\uff09"),
}

# Section 3.1 L77 separation of uncertain-revoke lock refusal vs post-validation encrypted save.
REVOKE_LOCK_SEPARATION_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r"rejects imports without writing credentials while an uncertain-revoke safety lock is active,\s*"
        r"and encrypts the secret at rest only after all checks pass\."
    ),
    "zh-TW": re.compile(
        r"\u64a4\u92b7\u72c0\u614b\u672a\u78ba\u5b9a\u4e14\u5b89\u5168\u9396\u751f\u6548\u6642\uff0c"
        r"\u9598\u9053\u62d2\u7d55\u532f\u5165\uff0c\u4e0d\u5beb\u5165\u6191\u8b49\uff1b"
        r"\u901a\u904e\u6aa2\u67e5\u5f8c\u624d\u52a0\u5bc6\u4fdd\u5b58\u3002"
    ),
    "ja-JP": re.compile(
        r"\u5931\u52b9\u72b6\u614b\u304c\u672a\u78ba\u5b9a\u3067\u30ed\u30c3\u30af\u4e2d\u306e\u5834\u5408\u306f\u3001"
        r"\u53d6\u308a\u8fbc\u307f\u3092\u62d2\u5426\u3057\u3001\u8a8d\u8a3c\u60c5\u5831\u3092\u4fdd\u5b58\u3057\u307e\u305b\u3093\u3002"
        r"\u691c\u8a3c\u306b\u5408\u683c\u3057\u305f\u5834\u5408\u306e\u307f\u6697\u53f7\u5316\u3057\u3066\u4fdd\u5b58\u3057\u307e\u3059\u3002"
    ),
}

EXPECTED_RBAC_ROLE_LABELS: dict[str, tuple[str, str, str, str]] = {
    "en": (
        "**Personal Edition (Owner)**",
        "**Enterprise Edition (Admin)**",
        "**Enterprise Edition (Member / Manager)**",
        "**Unauthenticated (`user === null`)**",
    ),
    "zh-TW": (
        "**\u500b\u4eba\u7248\uff08\u64c1\u6709\u8005\uff09**",
        "**\u4f01\u696d\u7248\uff08\u7ba1\u7406\u54e1\uff09**",
        "**\u4f01\u696d\u7248\uff08\u4e00\u822c\u6210\u54e1\uff0f\u4e3b\u7ba1\uff09**",
        "**\u672a\u767b\u5165\u72c0\u614b\uff08`user === null`\uff09**",
    ),
    "ja-JP": (
        "**\u500b\u4eba\u7248\uff08\u30aa\u30fc\u30ca\u30fc\uff09**",
        "**\u30a8\u30f3\u30bf\u30fc\u30d7\u30e9\u30a4\u30ba\u7248\uff08\u7ba1\u7406\u8005\uff09**",
        "**\u30a8\u30f3\u30bf\u30fc\u30d7\u30e9\u30a4\u30ba\u7248\uff08\u4e00\u822c\u30e1\u30f3\u30d0\u30fc\uff0f\u30de\u30cd\u30fc\u30b8\u30e3\u30fc\uff09**",
        "**\u672a\u30ed\u30b0\u30a4\u30f3\uff08`user === null`\uff09**",
    ),
}

ADMIN_WRITE_BLOCKED_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r";\s*`google\.personal_accounts\.list` returns an enterprise view,\s*"
        r"while write branches \(`connect_start`, `set_default`, `bind_agent`, `remove`\) "
        r"are blocked by `!is_personal` \(`personal_edition_only`\)$"
    ),
    "zh-TW": re.compile(
        r"\uff1b`google\.personal_accounts\.list` \u56de\u50b3\u4f01\u696d\u6aa2\u8996\uff0c"
        r"\u800c\u5beb\u5165\u5206\u652f\uff08`connect_start`\u3001`set_default`\u3001`bind_agent`\u3001`remove`\uff09"
        r"\u7531 `!is_personal` \u5c01\u9396\uff08`personal_edition_only`\uff09$"
    ),
    "ja-JP": re.compile(
        r"\uff1b`google\.personal_accounts\.list` \u306f\u30a8\u30f3\u30bf\u30fc\u30d7\u30e9\u30a4\u30ba\u30d3\u30e5\u30fc\u3092\u8fd4\u3057\u3001"
        r"\u66f8\u304d\u8fbc\u307f\u5206\u5c90\uff08`connect_start`\u30fb`set_default`\u30fb`bind_agent`\u30fb`remove`\uff09"
        r"\u306f `!is_personal`\uff08`personal_edition_only`\uff09\u3067\u62d2\u5426$"
    ),
}

# Per-locale main-window-only + mascot-excluded check for every IPC table row.
MAIN_WINDOW_ONLY_ROW_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r"`main`-window-only ACL \([^;\n]*`mascot` excluded\)"),
    "zh-TW": re.compile(r"\u9650 `main` \u8996\u7a97 ACL\uff08[^;\uff1b\n]*\u6392\u9664 `mascot`\uff09"),
    "ja-JP": re.compile(r"`main` \u30a6\u30a3\u30f3\u30c9\u30a6\u9650\u5b9a ACL\uff08[^;\uff1b\n]*`mascot` \u9664\u5916\uff09"),
}

ADMIN_INSTALLED_REJECTED_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r"`installed` JSON rejected fail-closed"),
    "zh-TW": re.compile(r"Fail-Closed \u62d2\u6536 `installed` JSON"),
    "ja-JP": re.compile(r"`installed` JSON \u306f Fail-Closed \u62d2\u5426"),
}

MEMBER_NO_ADMIN_CREDS_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(r"\*\*never\*\* receives admin GCP credentials"),
    "zh-TW": re.compile(r"\*\*\u7d55\u4e0d\*\*\u63ed\u9732\u7ba1\u7406\u54e1 GCP \u6191\u8b49"),
    "ja-JP": re.compile(r"\u7ba1\u7406\u8005\u306e GCP \u8a8d\u8a3c\u60c5\u5831.*\*\*\u4e00\u5207\u9732\u51fa\u3057\u306a\u3044\*\*"),
}

# Per-locale non-escalation direction lock for section 4.1 row 3.
MEMBER_NO_ESCALATION_RE: dict[str, re.Pattern[str]] = {
    "en": re.compile(
        r"`isAdmin = user\.role === \"admin\" && isAdminProp !== false`;\s*"
        r"passing `isAdmin=\{true\}` can never escalate `employee` or `manager` to administrator"
    ),
    "zh-TW": re.compile(
        r"`isAdmin = user\.role === \"admin\" && isAdminProp !== false`\uff1b"
        r"\u5916\u90e8\u50b3\u5165 `isAdmin=\{true\}` \u7d55\u4e0d\u53ef\u628a `employee` \u6216 `manager` \u63d0\u6b0a\u70ba\u7ba1\u7406\u54e1"
    ),
    "ja-JP": re.compile(
        r"`isAdmin = user\.role === \"admin\" && isAdminProp !== false`\uff1b"
        r"`isAdmin=\{true\}` \u3092\u6e21\u3057\u3066\u3082 `employee`\u30fb`manager` \u3092\u7ba1\u7406\u8005\u306b\u6607\u683c\u3055\u305b\u308b\u3053\u3068\u306f\u3067\u304d\u307e\u305b\u3093"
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

# Section 6 Not-Verified items: lock BOTH subject AND negative/unverified wording per numbered item.
NOT_VERIFIED_ITEM_PATTERNS: dict[str, tuple[tuple[str, re.Pattern[str]], ...]] = {
    "en": (
        (
            "gateway 3 targeted unit test groups",
            re.compile(
                r"^1\.\s+.*google_onboarding.*personal_accounts.*model_tier::primitive_parity_tests.*"
                r"have not yet been executed"
            ),
        ),
        (
            "src-tauri Cargo compile and tests",
            re.compile(
                r"^2\.\s+.*cargo check --tests.*google_headed_browser::tests.*src-tauri/.*"
                r"have not yet been executed"
            ),
        ),
        (
            "live Google Workspace Enterprise Admin test",
            re.compile(
                r"^3\.\s+.*have not yet been live-tested.*Google Workspace Enterprise Admin"
            ),
        ),
        (
            "default desktop wiring & physical Windows/Linux desktop tests",
            re.compile(
                r"^4\.\s+.*autoBuilderRuntime.*GoogleIntegrationPage.*GoogleSetupWizard.*"
                r"has not yet been wired.*Windows/Linux.*O_NOFOLLOW\s*=\s*0x8000.*have not yet been verified"
            ),
        ),
        (
            "owner acceptance and release sign-off",
            re.compile(
                r"^5\.\s+.*owner has not yet performed hands-on acceptance testing or approved `v1\.90\.0`"
            ),
        ),
    ),
    "zh-TW": (
        (
            "gateway 3 targeted unit test groups",
            re.compile(
                r"^1\.\s+.*google_onboarding.*personal_accounts.*model_tier::primitive_parity_tests.*"
                r"\u5c1a\u672a\u57f7\u884c"
            ),
        ),
        (
            "src-tauri Cargo compile and tests",
            re.compile(
                r"^2\.\s+.*src-tauri/.*cargo check --tests.*google_headed_browser::tests.*"
                r"\u5c1a\u672a\u57f7\u884c"
            ),
        ),
        (
            "live Google Workspace Enterprise Admin test",
            re.compile(
                r"^3\.\s+.*\u5c1a\u672a\u4ee5\u771f\u5be6 Google Workspace \u4f01\u696d"
            ),
        ),
        (
            "default desktop wiring & physical Windows/Linux desktop tests",
            re.compile(
                r"^4\.\s+.*GoogleIntegrationPage.*GoogleSetupWizard.*autoBuilderRuntime.*"
                r"\u5c1a\u672a\u6b63\u5f0f\u4e32\u63a5.*O_NOFOLLOW\s*=\s*0x8000.*\u5c1a\u672a\u65bc\u5be6\u9ad4 Windows\uff0fLinux"
            ),
        ),
        (
            "owner acceptance and release sign-off",
            re.compile(
                r"^5\.\s+.*\u5c1a\u672a\u7d93\u904e\u4e3b\u4eba\u5be6\u6a5f\u64cd\u4f5c\u9a57\u6536\uff0c\u4ea6\u5c1a\u672a\u6838\u51c6 `v1\.90\.0` \u767c\u7248"
            ),
        ),
    ),
    "ja-JP": (
        (
            "gateway 3 targeted unit test groups",
            re.compile(
                r"^1\.\s+.*google_onboarding.*personal_accounts.*model_tier::primitive_parity_tests.*"
                r"\u672a\u5b9f\u884c"
            ),
        ),
        (
            "src-tauri Cargo compile and tests",
            re.compile(
                r"^2\.\s+.*src-tauri/.*cargo check --tests.*google_headed_browser::tests.*"
                r"\u672a\u5b9f\u884c"
            ),
        ),
        (
            "live Google Workspace Enterprise Admin test",
            re.compile(
                r"^3\.\s+.*Google Workspace.*\u672a\u5b9f\u65bd"
            ),
        ),
        (
            "default desktop wiring & physical Windows/Linux desktop tests",
            re.compile(
                r"^4\.\s+.*GoogleIntegrationPage.*GoogleSetupWizard.*autoBuilderRuntime.*"
                r"\u63a5\u7d9a\u30fbE2E \u691c\u8a3c\u3055\u308c\u3066\u304a\u3089\u305a.*O_NOFOLLOW\s*=\s*0x8000.*\u672a\u691c\u8a3c"
            ),
        ),
        (
            "owner acceptance and release sign-off",
            re.compile(
                r"^5\.\s+.*\u30d7\u30ed\u30c0\u30af\u30c8\u30aa\u30fc\u30ca\u30fc.*`v1\.90\.0` \u30ea\u30ea\u30fc\u30b9\u627f\u8a8d\u306f\u307e\u3060\u5b8c\u4e86\u3057\u3066\u3044\u307e\u305b\u3093"
            ),
        ),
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
    """Safely check and read a UTF-8 file, catching OSError, RuntimeError, and UnicodeDecodeError."""
    rel = display_rel_path(path, root)
    try:
        if not path.is_file():
            return None, f"missing file: {rel}"
        return path.read_text(encoding="utf-8"), None
    except (OSError, RuntimeError, UnicodeDecodeError) as exc:
        return None, f"unreadable file {rel}: {exc}"


def strip_html_comments(text: str) -> str:
    """Replace HTML comments with line-preserving newlines so hidden lines cannot bypass checks."""
    return HTML_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), text)


def mask_inline_code(line: str) -> str:
    """Mask CommonMark inline code spans by matching exact backtick-run lengths."""
    out: list[str] = []
    i = 0
    n = len(line)
    while i < n:
        if line[i] == "`":
            j = i
            while j < n and line[j] == "`":
                j += 1
            tick_len = j - i
            # Search for an exact-length run of backticks (not part of a longer run).
            k = j
            close_start = -1
            while k < n:
                if line[k] == "`":
                    run_end = k
                    while run_end < n and line[run_end] == "`":
                        run_end += 1
                    if run_end - k == tick_len:
                        close_start = k
                        break
                    k = run_end
                else:
                    k += 1
            if close_start != -1:
                span_end = close_start + tick_len
                out.append(" " * (span_end - i))
                i = span_end
                continue
            out.append(line[i:j])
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
    """Extract formal Markdown tables with contiguous original line numbers."""
    tables: list[list[list[str]]] = []
    i = 0
    n = len(outside_lines)
    while i + 1 < n:
        h_ln, header_line = outside_lines[i]
        s_ln, sep_line = outside_lines[i + 1]
        if s_ln == h_ln + 1 and TABLE_ROW_RE.match(header_line) and TABLE_SEP_RE.match(sep_line):
            rows: list[list[str]] = [_split_table_cells(header_line)]
            prev_ln = s_ln
            i += 2
            while i < n and outside_lines[i][0] == prev_ln + 1 and TABLE_ROW_RE.match(outside_lines[i][1]):
                rows.append(_split_table_cells(outside_lines[i][1]))
                prev_ln = outside_lines[i][0]
                i += 1
            tables.append(rows)
        else:
            i += 1
    return tables


def extract_formal_table_lines(outside_lines: list[tuple[int, str]]) -> list[tuple[int, str]]:
    """Return data lines in continuous formal Markdown tables (adjacent original line numbers required)."""
    data_lines: list[tuple[int, str]] = []
    i = 0
    n = len(outside_lines)
    while i + 1 < n:
        h_ln, header_line = outside_lines[i]
        s_ln, sep_line = outside_lines[i + 1]
        if s_ln == h_ln + 1 and TABLE_ROW_RE.match(header_line) and TABLE_SEP_RE.match(sep_line):
            prev_ln = s_ln
            i += 2
            while i < n and outside_lines[i][0] == prev_ln + 1 and TABLE_ROW_RE.match(outside_lines[i][1]):
                data_lines.append(outside_lines[i])
                prev_ln = outside_lines[i][0]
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
    """Validate relative links, anchors, case-insensitive schemes, and bidirectional locale isolation."""
    errors: list[str] = []
    file_dir = (root / rel_path).parent
    try:
        resolved_root = root.resolve()
    except (OSError, RuntimeError) as exc:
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
        except (OSError, RuntimeError) as exc:
            errors.append(f"{lang} line {lineno}: cannot resolve link target {target!r}: {exc}")
            continue

        if not inside_root:
            errors.append(f"{lang} line {lineno}: link escapes repository root: {target!r}")
            continue

        try:
            exists = resolved.is_file()
        except (OSError, RuntimeError) as exc:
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
            parts = rel_posix.split("/")
            if len(parts) >= 3 and parts[0] == "docs" and parts[1] in ("features", "guides"):
                sub_dir = parts[2]
                if lang == "en" and sub_dir in ("zh-TW", "ja-JP"):
                    errors.append(
                        f"{lang} line {lineno}: body link crosses into non-English locale: {target!r}"
                    )
                elif lang == "zh-TW" and sub_dir != "zh-TW":
                    errors.append(
                        f"{lang} line {lineno}: body link crosses out of zh-TW locale: {target!r}"
                    )
                elif lang == "ja-JP" and sub_dir != "ja-JP":
                    errors.append(
                        f"{lang} line {lineno}: body link crosses out of ja-JP locale: {target!r}"
                    )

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
                f"{lang} line {l5_lineno}: L5 status callout line missing complete localized Pre-Release / pending-wiring / not-in-v1.89.0 statement"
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


def _validate_ipc_table(lang: str, table: list[list[str]], errors: list[str]) -> None:
    """Validate each of the 4 native Tauri IPC command rows individually."""
    bad_rows = validate_table_row_widths(lang, "3.2", table, 3, errors)
    if bad_rows:
        return

    seen_cmds = tuple(table[i][0].strip("`") for i in range(1, len(table)))
    if seen_cmds != EXPECTED_IPC_COMMANDS:
        errors.append(
            f"{lang}: section 3.2 IPC table commands must be {list(EXPECTED_IPC_COMMANDS)}, got {list(seen_cmds)}"
        )
        return

    # Enforce closed input field sets and main-window-only ACL (mascot excluded) on all 4 IPC rows.
    for row_idx in range(1, 5):
        cmd_name = seen_cmds[row_idx - 1]
        inp_cell = table[row_idx][1]
        found_tokens = set(re.findall(r"`([^`]+)`", inp_cell))
        expected_tokens = EXPECTED_IPC_INPUT_TOKEN_SETS[row_idx - 1]
        if found_tokens != expected_tokens:
            extra_toks = sorted(found_tokens - expected_tokens)
            missing_toks = sorted(expected_tokens - found_tokens)
            errors.append(
                f"{lang}: IPC row {row_idx} ({cmd_name}) input field set mismatch: missing={missing_toks}, extra={extra_toks}"
            )
        # Reject any stray unquoted snake_case field (e.g. unquoted browser_executable) in input cell.
        unquoted_input = mask_inline_code(inp_cell)
        stray_idents = STRAY_SNAKE_IDENT_RE.findall(unquoted_input)
        if stray_idents:
            errors.append(
                f"{lang}: IPC row {row_idx} ({cmd_name}) input cell contains unexpected unquoted field(s): {stray_idents}"
            )
        # Full-cell exact match prevents unquoted single-word, camelCase, or CJK-adjacent extra inputs.
        expected_full_cell = EXPECTED_IPC_INPUT_CELLS[lang][row_idx - 1]
        if inp_cell != expected_full_cell:
            errors.append(
                f"{lang}: IPC row {row_idx} ({cmd_name}) input cell fullmatch failed: expected {expected_full_cell!r}, got {inp_cell!r}"
            )
        if not MAIN_WINDOW_ONLY_ROW_RE[lang].search(table[row_idx][2]):
            errors.append(
                f"{lang}: IPC row {row_idx} ({cmd_name}) must enforce main-window-only ACL excluding mascot"
            )

    # Row 1: google_headed_browser_probe
    _, _, gate1 = table[1]
    for tok in ('`window.label() == "main"`', "`mascot`", "`tauri::ipc::Request`", "`deny_unknown_fields`", "`supported`", "`browser_family`", "`platform`", "`reason`"):
        if tok not in gate1:
            errors.append(f"{lang}: IPC row 1 (probe) security gate missing {tok!r}")

    # Row 2: google_headed_browser_launch
    _, _, gate2 = table[2]
    for tok in (
        "`main`",
        "`mascot`",
        "`deny_unknown_fields`",
        '`isolation_domain == "user-headed-oauth-builder"`',
        "`headless == false`",
        "`MAX_CONCURRENT_SESSIONS = 1`",
        "`session_limit_reached`",
        "`127.0.0.1`",
        "`>= 1024`",
    ):
        if tok not in gate2:
            errors.append(f"{lang}: IPC row 2 (launch) security gate missing {tok!r}")
    if "isolation_domain !=" in gate2 or "headless == true" in gate2:
        errors.append(f"{lang}: IPC row 2 (launch) contains inverted security predicate")

    # Row 3: google_headed_browser_cdp_endpoint
    _, _, gate3 = table[3]
    for tok in ("`main`", "`mascot`", "`deny_unknown_fields`", "`..`", "`ws://127.0.0.1:<port>/devtools/...`"):
        if tok not in gate3:
            errors.append(f"{lang}: IPC row 3 (cdp_endpoint) security gate missing {tok!r}")
    if not CDP_REJECTS_DOTDOT_RE[lang].search(gate3):
        errors.append(f"{lang}: IPC row 3 (cdp_endpoint) must explicitly reject '..' path traversal")

    # Row 4: google_headed_browser_cleanup
    _, _, gate4 = table[4]
    for tok in (
        "`main`",
        "`mascot`",
        "`deny_unknown_fields`",
        "`null`",
        "`Some`",
        '`cleanup_mode == "secure_wipe_and_remove"`',
        "`downloads/`",
        "`O_NOFOLLOW`",
        "`dev`/`ino`",
        "`remove_dir_all`",
        "`RunEvent::ExitRequested`",
        "`Drop`",
    ):
        if tok not in gate4:
            errors.append(f"{lang}: IPC row 4 (cleanup) security gate missing {tok!r}")
    if "cleanup_mode !=" in gate4:
        errors.append(f"{lang}: IPC row 4 (cleanup) contains inverted cleanup_mode predicate")


def _validate_rbac_table(lang: str, table: list[list[str]], errors: list[str]) -> None:
    """Validate each of the 4 role rows in section 4.1 RBAC matrix (role label + position double lock)."""
    bad_rows = validate_table_row_widths(lang, "4.1", table, 5, errors)
    if bad_rows:
        return

    expected_labels = EXPECTED_RBAC_ROLE_LABELS[lang]
    for idx, expected_label in enumerate(expected_labels, 1):
        actual_label = table[idx][0]
        if actual_label != expected_label:
            errors.append(
                f"{lang}: section 4.1 row {idx} role label mismatch: expected {expected_label!r}, got {actual_label!r}"
            )

    # Row 1: Personal Owner
    r1_all = " ".join(table[1])
    for tok in ("`web`", "`installed`", "`public_url`", "`allow_installed`", "`google.personal_accounts.*`", "`client_id`", "`secretLast4`", "`GoogleEnterpriseHandoffCard`", '`edition !== "enterprise"`'):
        if tok not in r1_all:
            errors.append(f"{lang}: section 4.1 row 1 (Personal) missing {tok!r}")

    # Row 2: Enterprise Admin
    r2_all = " ".join(table[2])
    if not ADMIN_INSTALLED_REJECTED_RE[lang].search(table[2][1]):
        errors.append(f"{lang}: section 4.1 row 2 (Enterprise Admin) must explicitly reject installed JSON fail-closed")
    if not ADMIN_WRITE_BLOCKED_RE[lang].search(table[2][4]):
        errors.append(
            f"{lang}: section 4.1 row 2 (Enterprise Admin) guard must explicitly block personal write branches via !is_personal"
        )
    for tok in (
        "`web`",
        "`installed`",
        "`google.personal_accounts.list`",
        "`GET /api/google/onboarding/accounts`",
        "`/manage/channels?channel=googlechat&projectId=...`",
        "`https://console.cloud.google.com`",
        '`user.role === "admin"`',
    ):
        if tok not in r2_all:
            errors.append(f"{lang}: section 4.1 row 2 (Enterprise Admin) missing {tok!r}")

    # Row 3: Enterprise Member / Manager
    r3_routes = table[3][2]
    r3_vis = table[3][3]
    r3_guard = table[3][4]
    if not MEMBER_NO_ADMIN_CREDS_RE[lang].search(r3_vis):
        errors.append(f"{lang}: section 4.1 row 3 (Member/Manager) visibility must explicitly forbid admin GCP credentials")
    for tok in ("`/me/connections`", "`/me/google/authorize`"):
        if tok not in r3_routes:
            errors.append(f"{lang}: section 4.1 row 3 (Member/Manager) routes missing {tok!r}")
    if not MEMBER_NO_ESCALATION_RE[lang].search(r3_guard):
        errors.append(f"{lang}: section 4.1 row 3 (Member/Manager) missing strict non-escalation fail-closed guard")

    # Row 4: Unauthenticated
    r4_all = " ".join(table[4])
    for tok in ("`user === null`", "`/me/connections`", 'if (edition !== "enterprise" \\|\\| !user) return null'):
        if tok not in r4_all:
            errors.append(f"{lang}: section 4.1 row 4 (Unauthenticated) missing {tok!r}")


def validate_section_invariants(
    lang: str,
    full_text: str,
    sections: dict[str, list[tuple[int, str]]],
    state_edges_per_block: list[list[tuple[str, str, str]]],
) -> list[str]:
    """Validate RM-247 technical, security, RBAC, vendor ownership, and Not-Verified invariants."""
    errors: list[str] = []

    if "/google-authorization" in full_text:
        errors.append(f"{lang}: stale route '/google-authorization' found; must use '/me/google/authorize'")

    sec21_text = "\n".join(line for _, line in sections.get("2.1", []))
    for tok in (
        "`reuse_existing`",
        "`desktop_auto`",
        "`external_stepper`",
        "`GoogleIntegrationPage`",
        "`GoogleSetupWizard`",
        "`autoBuilderRuntime`",
        "`google-onboarding-bridge.ts`",
        "user-headed-oauth-builder",
        "computer_use_sessions",
        "preflight_reuse_check",
        "google_signin",
        "oauth_consent",
        "oauth_authorization",
        "degraded_to_step_cards",
        "`allow_installed`",
        "`public_url`",
        "hl=en",
        *EXPECTED_REDIRECT_PATHS,
    ):
        if tok not in sec21_text:
            errors.append(f"{lang}: section 2.1 missing required token {tok!r}")

    sec31_lines = [line for _, line in sections.get("3.1", [])]
    sec31_text = "\n".join(sec31_lines)
    if not any(ZERO_EXPOSURE_PROHIBITION_RE[lang].search(line) for line in sec31_lines):
        errors.append(f"{lang}: section 3.1 missing full Zero-Exposure non-exposure bullet with complete secret list")
    if not any(REVOKE_LOCK_SEPARATION_RE[lang].search(line) for line in sec31_lines):
        errors.append(
            f"{lang}: section 3.1 must clearly separate uncertain-revoke lock refusal from post-validation encrypted save"
        )
    for tok in (
        "`google.client.import_json`",
        "`POST /api/google/onboarding/import-json`",
        "`payload.clientSecret`",
        "`json_content`",
        "`client_id`",
        "`client_secret_masked`",
        "`secretLast4`",
        "`Cache-Control: no-store`",
        "`GoogleClientJsonDropzone`",
        "`Zeroizing<String>`",
        "`redact_sensitive_text`",
        "`redactLauncherText`",
        *EXPECTED_DRIVER_NEVER_METHODS,
    ):
        if tok not in sec31_text:
            errors.append(f"{lang}: section 3.1 missing required Zero-Exposure/redaction token {tok!r}")

    sec32_text = "\n".join(line for _, line in sections.get("3.2", []))
    if not NO_ARBITRARY_EXEC_RE[lang].search(sec32_text):
        errors.append(f"{lang}: section 3.2 missing strict prohibition of preferred_browser_executable and browser_executable")

    fam_match = BROWSER_FAMILY_CLAUSE_RE.search(sec32_text)
    if fam_match is None:
        errors.append(f"{lang}: section 3.2 missing explicit BrowserFamily enum list")
    else:
        raw_fam_list = fam_match.group(1).strip()
        if not BROWSER_FAMILY_EXACT_LIST_RE.fullmatch(raw_fam_list):
            errors.append(
                f"{lang}: section 3.2 BrowserFamily members must be exactly {list(EXPECTED_BROWSER_FAMILIES)} with no extra text, got {raw_fam_list!r}"
            )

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
        "browserLaunched",
        "driver.close()",
        "downloads/",
        "profile/",
        "remove_dir_all",
        "files_wiped",
    ):
        if tok not in sec32_text:
            errors.append(f"{lang}: section 3.2 missing required Tauri security/cleanup token {tok!r}")

    sec32_tables = extract_tables_with_rows(sections.get("3.2", []))
    if not sec32_tables or len(sec32_tables[0]) != 5:
        errors.append(f"{lang}: section 3.2 IPC command table must contain header + 4 Tauri IPC command rows")
    else:
        _validate_ipc_table(lang, sec32_tables[0], errors)

    # Exact-set stateDiagram-v2 transition validation (no missing, extra, or duplicate edges).
    if len(state_edges_per_block) != 1:
        errors.append(f"{lang}: expected exactly 1 stateDiagram-v2 block in section 3.3")
    else:
        edges = state_edges_per_block[0]
        seen_pairs: list[tuple[str, str]] = [(src, dst) for src, dst, _ in edges]
        edge_set = set(seen_pairs)
        expected_set = set(EXPECTED_STATE_EDGES)

        if len(seen_pairs) != len(edge_set):
            dups = sorted({p for p in seen_pairs if seen_pairs.count(p) > 1})
            errors.append(f"{lang}: stateDiagram-v2 contains duplicate transitions: {dups}")
        missing_edges = sorted(expected_set - edge_set)
        if missing_edges:
            errors.append(f"{lang}: stateDiagram-v2 missing required transitions: {missing_edges}")
        extra_edges = sorted(edge_set - expected_set)
        if extra_edges:
            errors.append(f"{lang}: stateDiagram-v2 contains unexpected/unapproved transitions: {extra_edges}")

        for src, dst, label in edges:
            if (src, dst) == ("AwaitOAuthAuth", "Completed"):
                if not OAUTH_COMPLETED_LABEL_RE[lang].fullmatch(label):
                    errors.append(
                        f"{lang}: stateDiagram-v2 AwaitOAuthAuth --> Completed label must require live OAuth verification, got {label!r}"
                    )
            elif (src, dst) == ("LaunchHeadedBrowser", "StepCardsFallback"):
                if not LAUNCH_DEGRADE_LABEL_RE[lang].fullmatch(label):
                    errors.append(
                        f"{lang}: stateDiagram-v2 LaunchHeadedBrowser --> StepCardsFallback label must scope to wired autoDegraded=true, got {label!r}"
                    )
            elif (src, dst) == ("LaunchHeadedBrowser", "Failed"):
                if not LAUNCH_FAILED_LABEL_RE[lang].fullmatch(label):
                    errors.append(
                        f"{lang}: stateDiagram-v2 LaunchHeadedBrowser --> Failed label must cover unconverted launch errors, got {label!r}"
                    )

    sec41_text = "\n".join(line for _, line in sections.get("4.1", []))
    if "`useAuthStore`" not in sec41_text:
        errors.append(f"{lang}: section 4.1 missing `useAuthStore`")
    sec41_tables = extract_tables_with_rows(sections.get("4.1", []))
    if not sec41_tables or len(sec41_tables[0]) != 5:
        errors.append(f"{lang}: section 4.1 RBAC matrix must contain header + 4 role rows")
    else:
        _validate_rbac_table(lang, sec41_tables[0], errors)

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
            "DOWNLOAD_TIMEOUT",
            "oauth_access_denied",
            "session_limit_reached",
        )
        for idx, token in enumerate(expected_diag, 1):
            if idx in bad_rows:
                continue
            if token not in sec5_tables[0][idx][0]:
                errors.append(f"{lang}: section 5 troubleshooting row {idx} must cover {token!r}")

    sec6_lines = [line.strip() for _, line in sections.get("6", [])]
    sec6_text = "\n".join(sec6_lines)
    for tok in ("`d3da64395`", "`17063972f`", "`docs/v190-rm247-google-auto-setup-trilingual-docs`"):
        if tok not in sec6_text:
            errors.append(f"{lang}: section 6 missing explicit evidence attribution token {tok!r}")
    for label, pat in NOT_VERIFIED_ITEM_PATTERNS[lang]:
        if not any(pat.search(line) for line in sec6_lines):
            errors.append(f"{lang}: section 6 missing honest Not-Verified negative item for {label}")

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
    """Validate continuous formal table rows, exact links, headers/dates, and whole-index contradictions."""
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

        lang = str(cfg["lang"])
        rules = RELEASE_STATUS_RULES[lang]

        # Whole-file scan: reject any misleading affirmative v1.89.0 wording on ANY line mentioning RM-247/feature.
        for lineno, line in outside_lines:
            if INDEX_FEATURE_MENTION_RE.search(line):
                for pat in rules["affirmative_patterns"]:  # type: ignore[union-attr]
                    if pat.search(line):
                        errors.append(
                            f"{index_rel.as_posix()} line {lineno}: misleading affirmative v1.89.0 wording in index"
                        )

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

        cells = _split_table_cells(row_line)
        expected_cols = int(cfg["expected_cols"])  # type: ignore[arg-type]
        if len(cells) != expected_cols:
            errors.append(
                f"{index_rel.as_posix()} line {row_lineno}: expected {expected_cols} columns, got {len(cells)}"
            )
        expected_row_num = cfg["expected_row_num"]
        if expected_row_num is not None and cells and cells[0] != expected_row_num:
            errors.append(
                f"{index_rel.as_posix()} line {row_lineno}: expected feature row number {expected_row_num!r}, got {cells[0]!r}"
            )

        expected_link_count = int(cfg["expected_link_count"])  # type: ignore[arg-type]
        if len(row_links) != expected_link_count:
            errors.append(
                f"{index_rel.as_posix()} line {row_lineno}: expected exactly {expected_link_count} clickable link(s), got {len(row_links)}"
            )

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

        index_pat = rules["index_row_pattern"]
        assert isinstance(index_pat, re.Pattern)
        if not index_pat.search(row_line):
            errors.append(
                f"{index_rel.as_posix()} line {row_lineno}: index row missing required localized Pre-Release / not-in-v1.89.0 clause"
            )
        if lang == "zh-TW":
            errors.extend(
                validate_zh_tw_language([(row_lineno, row_line)], source_label=index_rel.as_posix())
            )

        if cfg["check_header_version"]:
            header_slice = "\n".join(line for _, line in outside_lines[:5])
            if "v1.62.0" in header_slice or "v1.89.0" not in header_slice or "2026-12-25" not in header_slice:
                errors.append(
                    f"{index_rel.as_posix()}: feature index header must specify v1.89.0 and date 2026-12-25"
                )
            for pos, (ln, line) in enumerate(outside_lines):
                if "78-action-claim-check.md" in line and pos + 1 < len(outside_lines):
                    next_ln, next_line = outside_lines[pos + 1]
                    if next_ln != ln + 1 or not TABLE_ROW_RE.match(next_line):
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
        except (OSError, RuntimeError):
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

        errors.extend(validate_section_invariants(lang, text, sections, state_edges_per_block))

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
        "Zero-Exposure boundaries, closed BrowserFamily, IPC & RBAC matrices, "
        "exact Mermaid transitions, links, indexes, and zh-TW checks passed"
    )
