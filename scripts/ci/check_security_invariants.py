#!/usr/bin/env python3
"""Deterministic Second-Time Rule security invariant guards for CI.

This module implements zero-dependency static security checks derived from the
2026-12-25 v1.89 security and QA audit (Section 6, Second-Time Rule):

- STR-01: SSRF redirect policy guard (forbids direct production calls to
  ``reqwest::redirect::Policy::custom`` or ``Policy::limited`` outside a
  canonical shared safe redirect wrapper module).
- STR-02: Department rule owner consistency guard (forbids reading
  ``.created_by_user_id`` directly as an authorization subject in
  ``dept_grants/`` or ``autopilot_*`` authorization paths instead of using
  ``task_owner`` / ``updated_by_user_id``).
- STR-05: Local developer path and private project name leak guard (scans
  public L1 trees ``crates/``, ``docs/``, ``scripts/``, and ``web/src/`` for
  non-allowlisted ``/Users/<name>/`` paths and internal private project names).
- STR-06: Rationalized security workaround and stale untracked versioned
  ``TODO(vX.Y)`` comment guard across ``crates/``.

Exit code is 0 when no violations are found and 1 otherwise.
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import asdict, dataclass
import json
import os
from pathlib import Path
import re
import sys
import tomllib
from typing import Iterable, Sequence


ROOT = Path(__file__).resolve().parents[2]
ALL_RULES: tuple[str, ...] = ("STR-01", "STR-02", "STR-05", "STR-06")

# ── Shared Rust lexical patterns ────────────────────────────────────────────

RAW_LITERAL_RE = re.compile(r'(?:br|cr|r)(#*)"')
CHAR_LITERAL_RE = re.compile(
    r"'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'"
)
RUST_LEX_START_RE = re.compile(r'//|/\*|(?:br|cr|r)#*"|"|\'')
CFG_TEST_ATTR_RE = re.compile(
    r"#\s*\[\s*(?:cfg\s*\(\s*test\s*\)|(?:tokio\s*::\s*)?test(?:\s*\([^)]*\))?)\s*\]"
)

# ── STR-01: SSRF redirect policy guard ──────────────────────────────────────

ALLOWED_REDIRECT_WRAPPER_FILES: frozenset[str] = frozenset(
    {
        "crates/duduclaw-core/src/safe_redirect.rs",
        "crates/duduclaw-core/src/http_redirect.rs",
    }
)
QUALIFIED_REDIRECT_POLICY_RE = re.compile(
    r"\b(?:reqwest\s*::\s*)?redirect\s*::\s*Policy\s*::\s*(custom|limited)\s*\("
)
POLICY_USE_IMPORT_RE = re.compile(
    r"\buse\s+[^;]*\breqwest\s*::\s*redirect\s*::\s*([^;]+);"
)
POLICY_ALIAS_RE = re.compile(r"\bPolicy(?:\s+as\s+([A-Za-z_][A-Za-z0-9_]*))?\b")
REQWEST_HINT_RE = re.compile(r"\breqwest\b")

# ── STR-02: Department rule owner consistency guard ─────────────────────────

STR02_STORE_EXEMPT_PREFIXES: tuple[str, ...] = (
    "crates/duduclaw-gateway/src/autopilot_store.rs",
    "crates/duduclaw-gateway/src/autopilot_store/",
)
CREATED_BY_READ_RE = re.compile(r"\.\s*created_by_user_id\b(?!\s*=(?!=))")
UPDATED_FALLBACK_CREATED_RE = re.compile(
    r"\.\s*updated_by_user_id\b[\s\S]{0,160}?\.\s*(?:or|or_else)\s*\([\s\S]{0,120}?\.\s*created_by_user_id\b"
)
JOINT_NONE_CHECK_RE = re.compile(
    r"(?:\.\s*created_by_user_id\s*\.\s*is_none\s*\(\s*\)[\s\S]{0,80}?\.\s*updated_by_user_id\s*\.\s*is_none\s*\(\s*\))"
    r"|(?:\.\s*updated_by_user_id\s*\.\s*is_none\s*\(\s*\)[\s\S]{0,80}?\.\s*created_by_user_id\s*\.\s*is_none\s*\(\s*\))"
)
DUAL_JSON_CREATED_RE = re.compile(
    r"""\[\s*["']created_by_user_id["']\s*\]\s*=\s*json!\s*\([^)]*\.\s*created_by_user_id\b"""
)
DUAL_JSON_UPDATED_RE = re.compile(
    r"""\[\s*["']updated_by_user_id["']\s*\]\s*=\s*json!\s*\([^)]*\.\s*updated_by_user_id\b"""
)

# ── STR-05: Local developer path & private project name leak guard ──────────

STR05_SCAN_ROOTS: tuple[str, ...] = ("crates", "docs", "scripts", "web/src")
STR05_SKIP_DIRS: frozenset[str] = frozenset(
    {".git", "target", "node_modules", "__pycache__", ".venv", "dist", "build"}
)
MACOS_USERS_PATH_RE = re.compile(r"(?<![A-Za-z0-9._-])/Users/([A-Za-z0-9._-]+)/")
ALLOWED_SYNTHETIC_USERS: frozenset[str] = frozenset(
    {
        "a",
        "alex",
        "alice",
        "amy",
        "bob",
        "example",
        "k",
        "kai",
        "me",
        "operator",
        "ops",
        "private",
        "prod",
        "s",
        "sam",
        "someone",
        "test",
        "u",
        "user",
        "x",
        "you",
    }
)
# Build private project patterns via string concatenation so this guard file
# does not trigger self-matches when scanning scripts/.
PRIVATE_PROJECT_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "private project name",
        re.compile(r"\bxianwen" + r"-online\b", re.IGNORECASE),
    ),
    (
        "private commercial worktree name",
        re.compile(r"\bcommercial" + r"-wt-[A-Za-z0-9._-]*", re.IGNORECASE),
    ),
)
STR05_PREFILTER_RE = re.compile(
    r"/Users/[A-Za-z0-9._-]+/|\bxianwen" + r"-online\b|\bcommercial" + r"-wt-",
    re.IGNORECASE,
)

# ── STR-06: Rationalized security workaround & stale TODO guard ─────────────

UNCONDITIONAL_RATIONALIZATION_RE = re.compile(
    r"\b(?:"
    r"reasonable\s+protection"
    r"|sufficient\s+protection"
    r"|adequate\s+protection"
    r"|acceptable\s+risk"
    r"|good\s+enough\s+for\s+security"
    r"|skip(?:ping)?\s+(?:ssrf|auth|authentication|authorization|dns|re-?pinning|validation|security\s+check)"
    r")\b",
    re.IGNORECASE,
)
CONTEXTUAL_RATIONALIZATION_RE = re.compile(
    r"\b(?:"
    r"not\s+practical"
    r"|impractical"
    r"|not\s+feasible"
    r"|too\s+expensive\s+to\s+(?:validate|verify|re-?pin|check)"
    r")\b",
    re.IGNORECASE,
)
SECURITY_CONTEXT_RE = re.compile(
    r"\b(?:"
    r"ssrf|dns|re-?pin(?:ning|ned)?|redirect(?:s|ed|ing)?|internal\s+ip(?:s)?|"
    r"private\s+(?:ip(?:s)?|range(?:s)?)|protection|security|"
    r"auth(?:entication|orization)?|permission(?:s)?|acl(?:s)?|sandbox|"
    r"tls|cert(?:ificate)?(?:s)?|pinning|validat(?:e|ed|ing|ion)|"
    r"sanitiz(?:e|ed|ing|ation)|bypass|token(?:s)?|secret(?:s)?|credential(?:s)?"
    r")\b",
    re.IGNORECASE,
)
VERSIONED_TODO_RE = re.compile(
    r"\bTODO\s*\(\s*v(\d+)\.(\d+)(?:\.(\d+))?([^)]*)\)(.*)",
    re.IGNORECASE,
)
TRACKING_TICKET_RE = re.compile(
    r"(?:"
    r"#\d+"
    r"|\b(?:RM|GH|ISSUE|ITEM|SEC|CVE)[-_ ]?\d+\b"
    r"|https?://github\.com/[^\s)]+/issues/\d+"
    r")",
    re.IGNORECASE,
)
SEMVER_RE = re.compile(r"^\s*v?(\d+)\.(\d+)(?:\.(\d+))?")
STR06_PREFILTER_RE = re.compile(
    r"(?:TODO\s*\(\s*v\d|practical|feasible|expensive|protection|acceptable\s+risk|good\s+enough|skip(?:ping)?\s+)",
    re.IGNORECASE,
)


@dataclass(frozen=True)
class Violation:
    """Single deterministic invariant violation."""

    rule: str
    path: str
    line: int
    message: str
    snippet: str

    def format_line(self) -> str:
        return f"{self.rule} {self.path}:{self.line}: {self.message} | {self.snippet}"


@dataclass(frozen=True)
class CommentBlock:
    """Contiguous Rust comment block (line comment run or block comment)."""

    lines: tuple[tuple[int, str], ...]

    @property
    def text(self) -> str:
        return "\n".join(text for _, text in self.lines)


def _line_number_at(source: str, offset: int) -> int:
    return source.count("\n", 0, offset) + 1


def _snippet_at(lines: Sequence[str], line_no: int) -> str:
    if 1 <= line_no <= len(lines):
        return lines[line_no - 1].strip()
    return ""


def is_test_rust_path(rel_path: str) -> bool:
    """Return True when a repository-relative Rust path is test-only."""
    path = Path(rel_path)
    if "tests" in path.parts:
        return True
    stem = path.stem
    return (
        stem in {"tests", "test", "test_support"}
        or stem.endswith("_tests")
        or stem.endswith("_test")
        or stem.startswith("tests_")
        or stem.startswith("test_")
    )


def parse_rust_source(source: str) -> tuple[str, list[CommentBlock]]:
    """Split Rust source into literal/comment-masked code and comment blocks.

    The returned ``code_only`` string preserves exact character offsets and
    newlines while replacing comments and string/char literal contents with
    spaces. Returned ``CommentBlock`` instances group contiguous ``//`` lines
    and keep each ``/* ... */`` block together with 1-indexed line numbers.
    """
    masked = list(source)
    comment_blocks: list[CommentBlock] = []
    pending_line_comments: list[tuple[int, str]] = []
    last_comment_line = -1

    def flush_pending() -> None:
        nonlocal pending_line_comments, last_comment_line
        if pending_line_comments:
            comment_blocks.append(CommentBlock(tuple(pending_line_comments)))
            pending_line_comments = []
            last_comment_line = -1

    i = 0
    length = len(source)
    line_no = 1
    while i < length:
        match = RUST_LEX_START_RE.search(source, i)
        if not match:
            if source[i:].strip():
                flush_pending()
            break

        token_start = match.start()
        if token_start > i:
            gap = source[i:token_start]
            if gap.strip():
                flush_pending()
            line_no += gap.count("\n")

        token = match.group(0)
        if token == "//":
            end = source.find("\n", token_start)
            if end < 0:
                end = length
            comment_text = source[token_start:end]
            if pending_line_comments and line_no == last_comment_line + 1:
                pending_line_comments.append((line_no, comment_text))
            else:
                flush_pending()
                pending_line_comments = [(line_no, comment_text)]
            last_comment_line = line_no
            for j in range(token_start, end):
                masked[j] = " "
            i = end
            continue

        if token == "/*":
            flush_pending()
            start_line = line_no
            depth = 1
            end = token_start + 2
            while end < length and depth > 0:
                if source.startswith("/*", end):
                    depth += 1
                    end += 2
                elif source.startswith("*/", end):
                    depth -= 1
                    end += 2
                else:
                    if source[end] == "\n":
                        line_no += 1
                    end += 1
            block_text = source[token_start:end]
            block_lines = tuple(
                (start_line + idx, text)
                for idx, text in enumerate(block_text.splitlines())
            )
            if block_lines:
                comment_blocks.append(CommentBlock(block_lines))
            for j in range(token_start, min(end, length)):
                if masked[j] != "\n":
                    masked[j] = " "
            i = end
            continue

        # Any literal token breaks a contiguous line-comment block.
        flush_pending()

        if token.endswith('"') and len(token) > 1:
            raw = RAW_LITERAL_RE.match(source, token_start)
            if raw:
                closing = '"' + raw.group(1)
                pos = source.find(closing, token_start + len(raw.group()))
                end = length if pos < 0 else pos + len(closing)
                line_no += source.count("\n", token_start, end)
                for j in range(token_start, end):
                    if masked[j] != "\n":
                        masked[j] = " "
                i = end
                continue

        if token == '"':
            end = token_start + 1
            while end < length:
                if source[end] == "\\":
                    if end + 1 < length and source[end + 1] == "\n":
                        line_no += 1
                    end += 2
                elif source[end] == '"':
                    end += 1
                    break
                else:
                    if source[end] == "\n":
                        line_no += 1
                    end += 1
            for j in range(token_start, min(end, length)):
                if masked[j] != "\n":
                    masked[j] = " "
            i = end
            continue

        if token == "'":
            char_match = CHAR_LITERAL_RE.match(source, token_start)
            if char_match:
                end = token_start + len(char_match.group())
                for j in range(token_start, end):
                    if masked[j] != "\n":
                        masked[j] = " "
                i = end
                continue
            i = token_start + 1
            continue

        i = token_start + 1

    flush_pending()
    return "".join(masked), comment_blocks


def mask_cfg_test_items(code_only: str) -> str:
    """Mask ``#[cfg(test)]`` and ``#[test]`` items while preserving newlines."""
    masked = list(code_only)
    length = len(code_only)
    search_pos = 0

    while search_pos < length:
        match = CFG_TEST_ATTR_RE.search(code_only, search_pos)
        if not match:
            break
        start = match.start()
        idx = match.end()

        # Skip subsequent attributes stacked on the same item.
        while idx < length:
            while idx < length and code_only[idx].isspace():
                idx += 1
            if idx + 1 < length and code_only[idx] == "#" and code_only[idx + 1] == "[":
                bracket_depth = 0
                while idx < length:
                    if code_only[idx] == "[":
                        bracket_depth += 1
                    elif code_only[idx] == "]":
                        bracket_depth -= 1
                        if bracket_depth == 0:
                            idx += 1
                            break
                    idx += 1
            else:
                break

        # Advance to the item body's matching brace pair or terminating semicolon.
        brace_depth = 0
        end = idx
        found_body = False
        while end < length:
            ch = code_only[end]
            if ch == "{":
                brace_depth += 1
                found_body = True
            elif ch == "}":
                if brace_depth > 0:
                    brace_depth -= 1
                    if brace_depth == 0 and found_body:
                        end += 1
                        break
            elif ch == ";" and brace_depth == 0:
                end += 1
                break
            end += 1

        for j in range(start, min(end, length)):
            if masked[j] != "\n":
                masked[j] = " "
        search_pos = max(end, match.end())

    return "".join(masked)


def _iter_files_pruned(base_dir: Path, suffix: str | None = None) -> Iterable[Path]:
    if not base_dir.exists():
        return
    for dirpath, dirnames, filenames in os.walk(base_dir):
        dirnames[:] = sorted(d for d in dirnames if d not in STR05_SKIP_DIRS)
        current = Path(dirpath)
        for filename in sorted(filenames):
            if suffix is not None and not filename.endswith(suffix):
                continue
            yield current / filename


def _iter_rust_files(root: Path, base_dir: Path) -> Iterable[Path]:
    del root
    return _iter_files_pruned(base_dir, suffix=".rs")


def _read_text_utf8(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        return None


# ── Rule STR-01 ─────────────────────────────────────────────────────────────


def _extract_redirect_policy_aliases(code_only: str) -> set[str]:
    aliases: set[str] = set()
    for use_match in POLICY_USE_IMPORT_RE.finditer(code_only):
        imported = use_match.group(1)
        for alias_match in POLICY_ALIAS_RE.finditer(imported):
            aliases.add(alias_match.group(1) or "Policy")
    return aliases


def check_str_01_text(source: str, rel_path: str) -> list[Violation]:
    """Check one Rust source file against STR-01."""
    if rel_path in ALLOWED_REDIRECT_WRAPPER_FILES or is_test_rust_path(rel_path):
        return []
    if "Policy" not in source:
        return []

    code_only, _ = parse_rust_source(source)
    prod_code = mask_cfg_test_items(code_only)
    if "Policy" not in prod_code and "reqwest" not in prod_code:
        return []

    lines = source.splitlines()
    violations: list[Violation] = []
    seen_lines: set[tuple[int, str]] = set()

    for match in QUALIFIED_REDIRECT_POLICY_RE.finditer(prod_code):
        method = match.group(1)
        line_no = _line_number_at(prod_code, match.start())
        key = (line_no, method)
        if key in seen_lines:
            continue
        seen_lines.add(key)
        violations.append(
            Violation(
                rule="STR-01",
                path=rel_path,
                line=line_no,
                message=(
                    f"Direct reqwest::redirect::Policy::{method} in production code; "
                    "use Policy::none() with manual re-pinned hops or the shared safe redirect wrapper"
                ),
                snippet=_snippet_at(lines, line_no),
            )
        )

    aliases = _extract_redirect_policy_aliases(prod_code)
    if aliases or REQWEST_HINT_RE.search(prod_code):
        candidate_aliases = aliases | ({"Policy"} if "redirect::Policy" in prod_code else set())
        if candidate_aliases:
            alias_pattern = re.compile(
                r"(?<![A-Za-z0-9_:])(?:"
                + "|".join(re.escape(alias) for alias in sorted(candidate_aliases))
                + r")\s*::\s*(custom|limited)\s*\("
            )
            for match in alias_pattern.finditer(prod_code):
                method = match.group(1)
                line_no = _line_number_at(prod_code, match.start())
                key = (line_no, method)
                if key in seen_lines:
                    continue
                seen_lines.add(key)
                violations.append(
                    Violation(
                        rule="STR-01",
                        path=rel_path,
                        line=line_no,
                        message=(
                            f"Direct imported reqwest redirect Policy::{method} in production code; "
                            "use Policy::none() with manual re-pinned hops or the shared safe redirect wrapper"
                        ),
                        snippet=_snippet_at(lines, line_no),
                    )
                )

    return sorted(violations, key=lambda v: (v.path, v.line, v.message))


def check_str_01(root: Path) -> list[Violation]:
    """Scan crates/ non-test production Rust code for STR-01 violations."""
    violations: list[Violation] = []
    for path in _iter_rust_files(root, root / "crates"):
        rel_path = path.relative_to(root).as_posix()
        text = _read_text_utf8(path)
        if text is None:
            continue
        violations.extend(check_str_01_text(text, rel_path))
    return violations


# ── Rule STR-02 ─────────────────────────────────────────────────────────────


def _is_str02_target(rel_path: str) -> bool:
    if is_test_rust_path(rel_path):
        return False
    if any(rel_path == p or rel_path.startswith(p) for p in STR02_STORE_EXEMPT_PREFIXES):
        return False
    if rel_path.startswith("crates/duduclaw-gateway/src/dept_grants/"):
        return True
    if rel_path.startswith("crates/duduclaw-gateway/src/autopilot"):
        return True
    if rel_path.startswith("crates/duduclaw-gateway/src/handlers/autopilot"):
        return True
    return False


def _extract_statement_window(code: str, pos: int) -> str:
    """Return the enclosing Rust statement around ``pos`` (bounded by ';' or braces)."""
    left = max(
        code.rfind(";", 0, pos),
        code.rfind("{", 0, pos),
        code.rfind("}", 0, pos),
    )
    start = 0 if left < 0 else left + 1
    candidates = [idx for idx in (code.find(";", pos), code.find("}", pos)) if idx >= 0]
    end = min(candidates) + 1 if candidates else len(code)
    return code[start:end]


def _is_dual_revision_serialization(source_lines: Sequence[str], line_no: int) -> bool:
    """Allow paired JSON/hash serialization of created_by_user_id and updated_by_user_id."""
    current = source_lines[line_no - 1] if 1 <= line_no <= len(source_lines) else ""
    if not DUAL_JSON_CREATED_RE.search(current):
        return False
    window_start = max(0, line_no - 3)
    window_end = min(len(source_lines), line_no + 3)
    nearby = "\n".join(source_lines[window_start:window_end])
    return bool(DUAL_JSON_UPDATED_RE.search(nearby))


def check_str_02_text(source: str, rel_path: str) -> list[Violation]:
    """Check one Rust source file against STR-02."""
    if not _is_str02_target(rel_path):
        return []
    if "created_by_user_id" not in source:
        return []

    code_only, _ = parse_rust_source(source)
    prod_code = mask_cfg_test_items(code_only)
    if "created_by_user_id" not in prod_code:
        return []

    lines = source.splitlines()
    violations: list[Violation] = []
    seen_lines: set[int] = set()

    for match in CREATED_BY_READ_RE.finditer(prod_code):
        line_no = _line_number_at(prod_code, match.start())
        if line_no in seen_lines:
            continue
        statement = _extract_statement_window(prod_code, match.start())
        if UPDATED_FALLBACK_CREATED_RE.search(statement):
            continue
        if JOINT_NONE_CHECK_RE.search(statement):
            continue
        if _is_dual_revision_serialization(lines, line_no):
            continue
        seen_lines.add(line_no)
        violations.append(
            Violation(
                rule="STR-02",
                path=rel_path,
                line=line_no,
                message=(
                    "Direct read of .created_by_user_id bypasses task_owner / "
                    "updated_by_user_id; resolve effective owner via "
                    "autopilot_approval::task_owner(rule)"
                ),
                snippet=_snippet_at(lines, line_no),
            )
        )

    return violations


def check_str_02(root: Path) -> list[Violation]:
    """Scan dept_grants/ and autopilot_* authorization paths for STR-02 violations."""
    violations: list[Violation] = []
    gateway_src = root / "crates/duduclaw-gateway/src"
    for path in _iter_rust_files(root, gateway_src):
        rel_path = path.relative_to(root).as_posix()
        if not _is_str02_target(rel_path):
            continue
        text = _read_text_utf8(path)
        if text is None:
            continue
        violations.extend(check_str_02_text(text, rel_path))
    return violations


# ── Rule STR-05 ─────────────────────────────────────────────────────────────


def check_str_05_text(text: str, rel_path: str) -> list[Violation]:
    """Check one public text file against STR-05."""
    if not STR05_PREFILTER_RE.search(text):
        return []
    violations: list[Violation] = []
    for line_no, raw_line in enumerate(text.splitlines(), start=1):
        snippet = raw_line.strip()
        seen_users: set[str] = set()
        for match in MACOS_USERS_PATH_RE.finditer(raw_line):
            username = match.group(1)
            lowered = username.lower()
            if lowered in ALLOWED_SYNTHETIC_USERS or lowered in seen_users:
                continue
            seen_users.add(lowered)
            violations.append(
                Violation(
                    rule="STR-05",
                    path=rel_path,
                    line=line_no,
                    message=(
                        f"Non-allowlisted local developer home path '/Users/{username}/' "
                        "in public L1 tree; replace with an allowlisted synthetic user "
                        "(e.g. alice, bob, user, test)"
                    ),
                    snippet=snippet,
                )
            )
        for label, pattern in PRIVATE_PROJECT_PATTERNS:
            private_match = pattern.search(raw_line)
            if private_match:
                violations.append(
                    Violation(
                        rule="STR-05",
                        path=rel_path,
                        line=line_no,
                        message=(
                            f"Internal {label} '{private_match.group(0)}' leaked in public L1 tree"
                        ),
                        snippet=snippet,
                    )
                )
    return violations


def check_str_05(root: Path) -> list[Violation]:
    """Scan crates/, docs/, scripts/, and web/src/ for STR-05 leaks."""
    violations: list[Violation] = []
    for rel_dir in STR05_SCAN_ROOTS:
        scan_dir = root / rel_dir
        for path in _iter_files_pruned(scan_dir):
            text = _read_text_utf8(path)
            if text is None:
                continue
            rel_path = path.relative_to(root).as_posix()
            violations.extend(check_str_05_text(text, rel_path))
    return violations


# ── Rule STR-06 ─────────────────────────────────────────────────────────────


def parse_version_tuple(version_str: str) -> tuple[int, int]:
    """Parse ``MAJOR.MINOR[.PATCH]`` into a ``(major, minor)`` tuple."""
    match = SEMVER_RE.match(version_str)
    if not match:
        raise ValueError(f"Invalid semantic version: {version_str!r}")
    return int(match.group(1)), int(match.group(2))


def read_workspace_version(root: Path) -> tuple[int, int] | None:
    """Read ``[workspace.package].version`` from ``Cargo.toml``."""
    cargo_toml = root / "Cargo.toml"
    if not cargo_toml.is_file():
        return None
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    version = data.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str):
        return None
    return parse_version_tuple(version)


def check_str_06_text(
    source: str,
    rel_path: str,
    current_version: tuple[int, int],
) -> list[Violation]:
    """Check Rust comments in one source file against STR-06."""
    if not STR06_PREFILTER_RE.search(source):
        return []
    _, comment_blocks = parse_rust_source(source)
    lines = source.splitlines()
    violations: list[Violation] = []
    seen: set[tuple[int, str]] = set()

    for block in comment_blocks:
        block_has_security_context = bool(SECURITY_CONTEXT_RE.search(block.text))
        for line_no, comment_line in block.lines:
            uncond = UNCONDITIONAL_RATIONALIZATION_RE.search(comment_line)
            if uncond:
                key = (line_no, "rationalization")
                if key not in seen:
                    seen.add(key)
                    violations.append(
                        Violation(
                            rule="STR-06",
                            path=rel_path,
                            line=line_no,
                            message=(
                                f"Rationalized security workaround phrase '{uncond.group(0)}' "
                                "in comment; fix the security control instead of rationalizing a bypass"
                            ),
                            snippet=_snippet_at(lines, line_no),
                        )
                    )

            if block_has_security_context:
                contextual = CONTEXTUAL_RATIONALIZATION_RE.search(comment_line)
                if contextual:
                    key = (line_no, "rationalization")
                    if key not in seen:
                        seen.add(key)
                        violations.append(
                            Violation(
                                rule="STR-06",
                                path=rel_path,
                                line=line_no,
                                message=(
                                    f"Rationalized security workaround phrase '{contextual.group(0)}' "
                                    "in security-related comment"
                                ),
                                snippet=_snippet_at(lines, line_no),
                            )
                        )

            todo_match = VERSIONED_TODO_RE.search(comment_line)
            if todo_match:
                todo_ver = (int(todo_match.group(1)), int(todo_match.group(2)))
                if todo_ver < current_version:
                    todo_clause = f"{todo_match.group(4)} {todo_match.group(5)}"
                    if not TRACKING_TICKET_RE.search(todo_clause):
                        key = (line_no, "stale_todo")
                        if key not in seen:
                            seen.add(key)
                            cur_label = f"v{current_version[0]}.{current_version[1]}"
                            todo_label = f"v{todo_ver[0]}.{todo_ver[1]}"
                            violations.append(
                                Violation(
                                    rule="STR-06",
                                    path=rel_path,
                                    line=line_no,
                                    message=(
                                        f"Stale untracked TODO({todo_label}) older than workspace "
                                        f"{cur_label}; resolve it or reference a tracking issue "
                                        "(e.g. #123 or RM-123)"
                                    ),
                                    snippet=_snippet_at(lines, line_no),
                                )
                            )

    return sorted(violations, key=lambda v: (v.path, v.line, v.message))


def check_str_06(
    root: Path,
    current_version: tuple[int, int] | None = None,
) -> list[Violation]:
    """Scan Rust comments under crates/ for STR-06 violations."""
    resolved_version = current_version
    if resolved_version is None:
        try:
            resolved_version = read_workspace_version(root)
        except (OSError, ValueError, tomllib.TOMLDecodeError) as exc:
            return [
                Violation(
                    rule="STR-06",
                    path="Cargo.toml",
                    line=1,
                    message=f"Failed to parse workspace version (fail-closed): {exc}",
                    snippet="",
                )
            ]
    if resolved_version is None:
        return [
            Violation(
                rule="STR-06",
                path="Cargo.toml",
                line=1,
                message=(
                    "Workspace version missing from Cargo.toml (fail-closed); "
                    "pass --current-version for synthetic fixtures"
                ),
                snippet="",
            )
        ]

    violations: list[Violation] = []
    for path in _iter_rust_files(root, root / "crates"):
        rel_path = path.relative_to(root).as_posix()
        text = _read_text_utf8(path)
        if text is None:
            continue
        violations.extend(check_str_06_text(text, rel_path, resolved_version))
    return violations


# ── Orchestrator & CLI ──────────────────────────────────────────────────────


def run_checks(
    root: Path,
    rules: Sequence[str] = ALL_RULES,
    current_version: tuple[int, int] | None = None,
) -> list[Violation]:
    """Run the selected Second-Time Rule checks against ``root``."""
    selected = tuple(dict.fromkeys(rules))
    unknown = [rule for rule in selected if rule not in ALL_RULES]
    if unknown:
        raise ValueError(f"Unknown security invariant rules: {', '.join(unknown)}")

    violations: list[Violation] = []
    if "STR-01" in selected:
        violations.extend(check_str_01(root))
    if "STR-02" in selected:
        violations.extend(check_str_02(root))
    if "STR-05" in selected:
        violations.extend(check_str_05(root))
    if "STR-06" in selected:
        violations.extend(check_str_06(root, current_version=current_version))

    return sorted(violations, key=lambda v: (v.rule, v.path, v.line, v.message))


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Second-Time Rule deterministic security invariant CI guard.",
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=ROOT,
        help="Repository root directory to scan (default: workspace root).",
    )
    parser.add_argument(
        "--rule",
        action="append",
        choices=ALL_RULES,
        dest="rules",
        help="Run only the specified rule(s); repeatable. Defaults to all rules.",
    )
    parser.add_argument("--str-01", action="store_true", help="Run STR-01 (SSRF redirect policy guard).")
    parser.add_argument("--str-02", action="store_true", help="Run STR-02 (dept/autopilot owner consistency guard).")
    parser.add_argument("--str-05", action="store_true", help="Run STR-05 (local developer path & private project leak guard).")
    parser.add_argument("--str-06", action="store_true", help="Run STR-06 (rationalized workaround & stale TODO guard).")
    parser.add_argument(
        "--current-version",
        type=str,
        default=None,
        help="Override workspace MAJOR.MINOR version for STR-06 stale TODO checks.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output on stdout.",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)

    selected: list[str] = list(args.rules or [])
    if args.str_01:
        selected.append("STR-01")
    if args.str_02:
        selected.append("STR-02")
    if args.str_05:
        selected.append("STR-05")
    if args.str_06:
        selected.append("STR-06")
    rules = tuple(dict.fromkeys(selected)) if selected else ALL_RULES

    current_version: tuple[int, int] | None = None
    if args.current_version is not None:
        try:
            current_version = parse_version_tuple(args.current_version)
        except ValueError as exc:
            print(str(exc), file=sys.stderr)
            return 2

    violations = run_checks(args.root, rules=rules, current_version=current_version)
    counts = Counter(v.rule for v in violations)

    if args.json:
        payload = {
            "rules": list(rules),
            "violation_count": len(violations),
            "counts_by_rule": {rule: counts.get(rule, 0) for rule in rules},
            "violations": [asdict(v) for v in violations],
        }
        print(json.dumps(payload, indent=2, ensure_ascii=False))
        return 1 if violations else 0

    if violations:
        for violation in violations:
            print(violation.format_line(), file=sys.stderr)
        summary = ", ".join(f"{rule}={counts.get(rule, 0)}" for rule in rules)
        print(
            f"Security invariants FAILED: {len(violations)} violation(s) ({summary})",
            file=sys.stderr,
        )
        return 1

    print(f"Security invariants OK: 0 violations across {', '.join(rules)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
