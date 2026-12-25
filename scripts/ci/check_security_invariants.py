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
USE_STMT_RE = re.compile(r"\buse\s+([^;]+);")
TYPE_ALIAS_RE = re.compile(r"\btype\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*([^;]+);")
REQWEST_HINT_RE = re.compile(r"\breqwest\b")

# ── STR-02: Department rule owner consistency guard ─────────────────────────

STR02_STORE_EXEMPT_PREFIXES: tuple[str, ...] = (
    "crates/duduclaw-gateway/src/autopilot_store.rs",
    "crates/duduclaw-gateway/src/autopilot_store/",
)
CREATED_BY_READ_RE = re.compile(r"\.\s*created_by_user_id\b(?!\s*=(?!=))")
CREATED_BY_DESTRUCTURE_RE = re.compile(
    r"\b(?:AutopilotRuleRow|Self)\s*\{([^}]*)\}\s*="
)
UPDATED_FALLBACK_CREATED_RE = re.compile(
    r"\.\s*updated_by_user_id\b[\s\S]{0,200}?\.\s*(?:or|or_else)\s*\([\s\S]{0,160}?\.\s*created_by_user_id\b"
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
    r"\bTODO\s*\(\s*v(\d+)\.(\d+)(?:\.(\d+))?([^)]*)\)",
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
    r"(?:TODO\s*\(|practical|feasible|expensive|protection|acceptable|good|skip)",
    re.IGNORECASE,
)
COMMENT_PREFIX_RE = re.compile(r"^\s*(?:/\*+!?|//+!?|\*+/?|\*/)\s*")
COMMENT_SUFFIX_RE = re.compile(r"\s*\*+/\s*$")

EXPLICIT_TEST_HELPER_STEMS: frozenset[str] = frozenset(
    {
        "tests",
        "test_support",
        "test_fixtures",
        "test_channel_provider",
        "test_exec",
    }
)
CARGO_NON_PROD_SUBDIRS: frozenset[str] = frozenset({"tests", "benches", "examples"})


class ScanError(RuntimeError):
    """Fail-closed operational error (missing scan root/dirs or unreadable files)."""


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
    """Return True when a repository-relative Rust path is test-only.

    Avoids broad singular ``test_*`` / ``*_test`` filename matching so real
    production modules such as ``test_runner.rs``, ``channels_test.rs``, and
    ``test_hooks.rs`` are always scanned (with inline ``#[cfg(test)]`` items
    stripped by ``mask_cfg_test_items``).
    """
    path = Path(rel_path)
    parts = path.parts
    if len(parts) >= 3 and parts[0] == "crates" and parts[2] in CARGO_NON_PROD_SUBDIRS:
        return True
    if "tests" in parts:
        return True
    stem = path.stem
    return (
        stem in EXPLICIT_TEST_HELPER_STEMS
        or stem.endswith("_tests")
        or stem.startswith("tests_")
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


IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
BLOCK_ITEM_KEYWORDS: frozenset[str] = frozenset(
    {"fn", "mod", "impl", "struct", "enum", "union", "trait", "macro_rules"}
)
SEMI_ITEM_KEYWORDS: frozenset[str] = frozenset({"use", "static", "type", "let"})


def _skip_ws(code: str, idx: int) -> int:
    length = len(code)
    while idx < length and code[idx].isspace():
        idx += 1
    return idx


def _skip_balanced(code: str, idx: int, open_ch: str, close_ch: str) -> int:
    length = len(code)
    depth = 0
    while idx < length:
        ch = code[idx]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return idx + 1
        idx += 1
    return length


def _classify_cfg_test_target(code: str, idx: int) -> str:
    """Classify the Rust construct starting at ``idx`` after ``#[cfg(test)]``.

    Returns ``"block_item"`` for item declarations whose body may be a ``{...}``
    block (or ``;``), ``"semi_item"`` for semicolon-terminated declarations
    (``use``/``const``/``static``/``type``/``let``), or ``"expr_or_field"`` for
    struct fields, initializers, function parameters, match arms, or expressions.
    """
    pos = _skip_ws(code, idx)
    length = len(code)

    # Consume optional visibility (`pub` or `pub(...)`) and item qualifiers.
    saw_const = False
    while pos < length:
        match = IDENT_RE.match(code, pos)
        if not match:
            break
        word = match.group(0)
        next_pos = _skip_ws(code, match.end())
        if word == "pub":
            pos = next_pos
            if pos < length and code[pos] == "(":
                pos = _skip_ws(code, _skip_balanced(code, pos, "(", ")"))
            continue
        if word in {"default", "async", "unsafe"}:
            pos = next_pos
            continue
        if word == "const":
            saw_const = True
            pos = next_pos
            continue
        if word == "extern":
            pos = next_pos
            # `extern crate ...;` is semicolon-terminated; `extern "C" fn ...` continues.
            crate_match = IDENT_RE.match(code, pos)
            if crate_match and crate_match.group(0) == "crate":
                return "semi_item"
            continue
        if word in BLOCK_ITEM_KEYWORDS:
            return "block_item"
        if word in SEMI_ITEM_KEYWORDS:
            return "semi_item"
        if saw_const:
            return "semi_item"
        return "expr_or_field"

    if saw_const:
        return "semi_item"
    return "expr_or_field"


def mask_cfg_test_items(code_only: str) -> str:
    """Mask ``#[cfg(test)]`` and ``#[test]`` items while preserving newlines.

    Handles both top-level items (``mod``, ``fn``, ``impl``, ``struct``, ``enum``,
    ``use``, ``const``, etc.) and inline targets (struct fields, struct
    initializers, function parameters, match arms, and statements) without
    escaping the enclosing production delimiter.
    """
    masked = list(code_only)
    length = len(code_only)
    search_pos = 0

    while search_pos < length:
        match = CFG_TEST_ATTR_RE.search(code_only, search_pos)
        if not match:
            break
        start = match.start()
        idx = match.end()

        # Skip subsequent attributes stacked on the same target.
        while idx < length:
            idx = _skip_ws(code_only, idx)
            if idx + 1 < length and code_only[idx] == "#" and code_only[idx + 1] == "[":
                idx = _skip_balanced(code_only, idx + 1, "[", "]")
            else:
                break

        kind = _classify_cfg_test_target(code_only, idx)
        end = _scan_cfg_test_end(code_only, idx, kind)

        for j in range(start, min(end, length)):
            if masked[j] != "\n":
                masked[j] = " "
        search_pos = max(end, match.end())

    return "".join(masked)


def _is_generic_angle_open(code: str, angle_pos: int, scan_start: int) -> bool:
    """Return True when ``code[angle_pos] == '<'`` opens a generic/turbofish list.

    Distinguishes generic type arguments and turbofish (``HashMap<K, V>``,
    ``foo::<A, B>()``) from bare less-than comparisons (``n < 10``) so a
    comparison inside a ``#[cfg(test)]`` initializer never swallows sibling
    production fields.
    """
    length = len(code)
    if angle_pos + 1 < length and code[angle_pos + 1] in {"=", "<"}:
        return False

    # Condition A: attached immediately to an identifier (`Type<`) or turbofish (`::<`).
    attached_ident = angle_pos > scan_start and (
        code[angle_pos - 1].isalnum() or code[angle_pos - 1] == "_"
    )
    prev_non_ws = angle_pos - 1
    while prev_non_ws >= scan_start and code[prev_non_ws].isspace():
        prev_non_ws -= 1
    is_turbofish = prev_non_ws >= scan_start + 1 and code[prev_non_ws - 1 : prev_non_ws + 1] == "::"
    if not attached_ident and not is_turbofish:
        return False

    # Condition B: balanced lookahead confirms a matching `>` before expression/block terminators.
    depth = 1
    paren = 0
    bracket = 0
    pos = angle_pos + 1
    while pos < length:
        ch = code[pos]
        if ch == "(":
            paren += 1
        elif ch == ")":
            if paren == 0:
                return False
            paren -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            if bracket == 0:
                return False
            bracket -= 1
        elif paren == 0 and bracket == 0:
            if ch in {";", "{", "}"}:
                return False
            if ch == ":" and code[pos - 1 : pos + 1] != "::" and code[pos : pos + 2] != "::":
                # Standalone `:` (e.g. next struct field `other: x > 5`) cannot appear in generics.
                return False
            if ch in {"&", "|"} and pos + 1 < length and code[pos + 1] == ch:
                return False
            if ch == "<":
                next_ch = code[pos + 1] if pos + 1 < length else ""
                if next_ch in {"=", "<"}:
                    return False
                depth += 1
            elif ch == ">":
                prev_ch = code[pos - 1]
                next_ch = code[pos + 1] if pos + 1 < length else ""
                if prev_ch not in {"-", "="} and next_ch != "=":
                    depth -= 1
                    if depth == 0:
                        return True
        pos += 1
    return False


def _scan_cfg_test_end(code: str, idx: int, kind: str) -> int:
    length = len(code)
    paren_depth = 0
    bracket_depth = 0
    brace_depth = 0
    angle_depth = 0
    end = idx

    if kind == "block_item":
        found_body = False
        while end < length:
            ch = code[end]
            if ch == "(":
                paren_depth += 1
            elif ch == ")":
                if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
                    break
                paren_depth = max(0, paren_depth - 1)
            elif ch == "[":
                bracket_depth += 1
            elif ch == "]":
                if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
                    break
                bracket_depth = max(0, bracket_depth - 1)
            elif ch == "{":
                brace_depth += 1
                if paren_depth == 0 and bracket_depth == 0:
                    found_body = True
            elif ch == "}":
                if brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                    break
                if brace_depth > 0:
                    brace_depth -= 1
                    if brace_depth == 0 and found_body and paren_depth == 0 and bracket_depth == 0:
                        end += 1
                        break
            elif ch == ";" and brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                end += 1
                break
            end += 1
        return end

    if kind == "semi_item":
        while end < length:
            ch = code[end]
            if ch == "(":
                paren_depth += 1
            elif ch == ")":
                if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
                    break
                paren_depth = max(0, paren_depth - 1)
            elif ch == "[":
                bracket_depth += 1
            elif ch == "]":
                if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
                    break
                bracket_depth = max(0, bracket_depth - 1)
            elif ch == "{":
                brace_depth += 1
            elif ch == "}":
                if brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                    break
                brace_depth = max(0, brace_depth - 1)
            elif ch == ";" and brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                end += 1
                break
            end += 1
        return end

    # expr_or_field: struct field/initializer, fn param, match arm, or statement.
    while end < length:
        ch = code[end]
        if ch == "(":
            paren_depth += 1
            end += 1
            continue
        if ch == ")":
            if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
                break
            paren_depth = max(0, paren_depth - 1)
            end += 1
            continue
        if ch == "[":
            bracket_depth += 1
            end += 1
            continue
        if ch == "]":
            if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
                break
            bracket_depth = max(0, bracket_depth - 1)
            end += 1
            continue
        if ch == "{":
            if brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                end = _skip_balanced(code, end, "{", "}")
                after = _skip_ws(code, end)
                # Continue over `else` branches (`#[cfg(test)] if c { ... } else { ... }`).
                else_match = IDENT_RE.match(code, after)
                if else_match and else_match.group(0) == "else":
                    end = else_match.end()
                    continue
                if after < length and code[after] in {",", ";"}:
                    return after + 1
                return end
            brace_depth += 1
            end += 1
            continue
        if ch == "}":
            if brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                break
            brace_depth = max(0, brace_depth - 1)
            end += 1
            continue
        if paren_depth == 0 and bracket_depth == 0 and brace_depth == 0:
            if ch == "<":
                next_ch = code[end + 1] if end + 1 < length else ""
                if next_ch in {"=", "<"}:
                    end += 1
                elif _is_generic_angle_open(code, end, idx):
                    angle_depth += 1
            elif ch == ">":
                prev_ch = code[end - 1] if end > idx else ""
                next_ch = code[end + 1] if end + 1 < length else ""
                if prev_ch not in {"-", "="} and next_ch != "=" and angle_depth > 0:
                    angle_depth -= 1
            elif ch == ";":
                return end + 1
            elif ch == "," and angle_depth == 0:
                return end + 1
        end += 1

    return end


def _require_directory(path: Path, description: str) -> None:
    if not path.is_dir():
        raise ScanError(f"Required {description} does not exist or is not a directory: {path}")


def _raise_walk_error(exc: OSError) -> None:
    raise ScanError(f"Failed to traverse scan directory: {exc}") from exc


def _iter_files_pruned(
    base_dir: Path,
    suffix: str | None = None,
    description: str = "scan directory",
) -> Iterable[Path]:
    _require_directory(base_dir, description)
    for dirpath, dirnames, filenames in os.walk(base_dir, onerror=_raise_walk_error):
        dirnames[:] = sorted(d for d in dirnames if d not in STR05_SKIP_DIRS)
        current = Path(dirpath)
        for filename in sorted(filenames):
            if suffix is not None and not filename.endswith(suffix):
                continue
            yield current / filename


def _iter_rust_files(root: Path, base_dir: Path, description: str) -> Iterable[Path]:
    _require_directory(root, "repository root")
    return _iter_files_pruned(base_dir, suffix=".rs", description=description)


def _read_rust_source(path: Path, rel_path: str) -> str:
    """Read a Rust source file fail-closed; never swallow OSError or invalid UTF-8."""
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise ScanError(f"Failed to read Rust source '{rel_path}': {exc}") from exc


def _read_public_text_file(path: Path, rel_path: str) -> str | None:
    """Read a public tree file for STR-05.

    Binary files (non-UTF-8) return ``None``, while filesystem ``OSError``
    failures raise ``ScanError`` (fail-closed).
    """
    try:
        return path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        return None
    except OSError as exc:
        raise ScanError(f"Failed to read file '{rel_path}': {exc}") from exc


# ── Rule STR-01 ─────────────────────────────────────────────────────────────


def _split_top_level_commas(text: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    start = 0
    for idx, ch in enumerate(text):
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            item = text[start:idx].strip()
            if item:
                parts.append(item)
            start = idx + 1
    tail = text[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def _expand_use_tree(tree: str, prefix: tuple[str, ...] = ()) -> list[tuple[tuple[str, ...], str | None]]:
    """Expand a Rust ``use`` tree into ``(path_segments, alias)`` entries."""
    cleaned = tree.strip()
    if not cleaned:
        return []

    brace_idx = cleaned.find("{")
    if brace_idx >= 0 and cleaned.endswith("}"):
        head = cleaned[:brace_idx].strip()
        inner = cleaned[brace_idx + 1 : -1].strip()
        head_segments = tuple(
            seg.strip() for seg in head.split("::") if seg.strip()
        )
        results: list[tuple[tuple[str, ...], str | None]] = []
        for branch in _split_top_level_commas(inner):
            results.extend(_expand_use_tree(branch, prefix + head_segments))
        return results

    as_match = re.search(r"\s+as\s+([A-Za-z_][A-Za-z0-9_]*)\s*$", cleaned)
    alias: str | None = None
    if as_match:
        alias = as_match.group(1)
        cleaned = cleaned[: as_match.start()].strip()

    segments = tuple(seg.strip() for seg in cleaned.split("::") if seg.strip())
    if not segments:
        return []
    return [(prefix + segments, alias)]


def _extract_reqwest_redirect_bindings(code_only: str) -> tuple[set[str], set[str]]:
    """Return ``(policy_aliases, redirect_module_aliases)`` imported in a file."""
    use_entries: list[tuple[tuple[str, ...], str | None]] = []
    for use_match in USE_STMT_RE.finditer(code_only):
        use_entries.extend(_expand_use_tree(use_match.group(1)))

    reqwest_crates: set[str] = {"reqwest"}
    for segments, alias in use_entries:
        if segments == ("reqwest",) and alias:
            reqwest_crates.add(alias)

    policy_aliases: set[str] = set()
    module_aliases: set[str] = set()
    for segments, alias in use_entries:
        if not segments or segments[0] not in reqwest_crates:
            continue
        rest = segments[1:]
        if rest == ("redirect",) or rest == ("redirect", "self"):
            module_aliases.add(alias or "redirect")
        elif rest == ("redirect", "*"):
            policy_aliases.add("Policy")
        elif rest == ("redirect", "Policy"):
            policy_aliases.add(alias or "Policy")

    # Resolve local type aliases pointing at reqwest::redirect::Policy or aliases.
    policy_targets = {
        "reqwest::redirect::Policy",
        "redirect::Policy",
        *(f"{mod}::Policy" for mod in module_aliases),
        *policy_aliases,
    }
    for type_match in TYPE_ALIAS_RE.finditer(code_only):
        alias_name = type_match.group(1)
        rhs = re.sub(r"\s+", "", type_match.group(2)).lstrip(":")
        if rhs in policy_targets:
            policy_aliases.add(alias_name)

    return policy_aliases, module_aliases


def check_str_01_text(source: str, rel_path: str) -> list[Violation]:
    """Check one Rust source file against STR-01."""
    if rel_path in ALLOWED_REDIRECT_WRAPPER_FILES or is_test_rust_path(rel_path):
        return []
    if "custom" not in source and "limited" not in source:
        return []

    code_only, _ = parse_rust_source(source)
    prod_code = mask_cfg_test_items(code_only)
    if "custom" not in prod_code and "limited" not in prod_code:
        return []

    lines = source.splitlines()
    violations: list[Violation] = []
    seen_lines: set[tuple[int, str]] = set()

    def record(line_no: int, method: str, label: str) -> None:
        key = (line_no, method)
        if key in seen_lines:
            return
        seen_lines.add(key)
        violations.append(
            Violation(
                rule="STR-01",
                path=rel_path,
                line=line_no,
                message=(
                    f"Direct {label}::{method} in production code; "
                    "use Policy::none() with manual re-pinned hops or the shared safe redirect wrapper"
                ),
                snippet=_snippet_at(lines, line_no),
            )
        )

    for match in QUALIFIED_REDIRECT_POLICY_RE.finditer(prod_code):
        record(
            _line_number_at(prod_code, match.start()),
            match.group(1),
            "reqwest::redirect::Policy",
        )

    policy_aliases, module_aliases = _extract_reqwest_redirect_bindings(prod_code)
    if module_aliases:
        mod_pattern = re.compile(
            r"(?<![A-Za-z0-9_:])(?:"
            + "|".join(re.escape(mod) for mod in sorted(module_aliases))
            + r")\s*::\s*Policy\s*::\s*(custom|limited)\s*\("
        )
        for match in mod_pattern.finditer(prod_code):
            record(
                _line_number_at(prod_code, match.start()),
                match.group(1),
                "aliased reqwest::redirect::Policy",
            )

    if policy_aliases or (REQWEST_HINT_RE.search(prod_code) and "redirect::Policy" in prod_code):
        candidate_aliases = policy_aliases | (
            {"Policy"} if "redirect::Policy" in prod_code else set()
        )
        if candidate_aliases:
            alias_pattern = re.compile(
                r"(?<![A-Za-z0-9_:])(?:"
                + "|".join(re.escape(alias) for alias in sorted(candidate_aliases))
                + r")\s*::\s*(custom|limited)\s*\("
            )
            for match in alias_pattern.finditer(prod_code):
                record(
                    _line_number_at(prod_code, match.start()),
                    match.group(1),
                    "imported reqwest redirect Policy",
                )

    return sorted(violations, key=lambda v: (v.path, v.line, v.message))


def check_str_01(root: Path) -> list[Violation]:
    """Scan crates/ non-test production Rust code for STR-01 violations."""
    violations: list[Violation] = []
    for path in _iter_rust_files(root, root / "crates", "STR-01 crates/ directory"):
        rel_path = path.relative_to(root).as_posix()
        text = _read_rust_source(path, rel_path)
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
    """Return the enclosing Rust statement around ``pos``.

    Steps outward past single closure blocks ``|| { ... }`` so fallback idioms
    like ``rule.updated_by_user_id.as_deref().or_else(|| { rule.created_by_user_id.as_deref() })``
    remain in one window.
    """
    cursor = pos
    start = 0
    while cursor > 0:
        left = max(
            code.rfind(";", 0, cursor),
            code.rfind("{", 0, cursor),
            code.rfind("}", 0, cursor),
        )
        if left < 0:
            start = 0
            break
        if code[left] == "{":
            before = code[:left].rstrip()
            if before.endswith("|"):
                # Inside a closure body `|...| { ... }`; keep scanning past the closure opener.
                cursor = left
                continue
        start = left + 1
        break

    candidates = [idx for idx in (code.find(";", pos), code.find("}", pos)) if idx >= 0]
    end = min(candidates) + 1 if candidates else len(code)
    return code[start:end]


def _is_dual_revision_serialization(
    source_lines: Sequence[str],
    prod_lines: Sequence[str],
    line_no: int,
) -> bool:
    """Allow paired JSON/hash serialization of created_by_user_id and updated_by_user_id.

    Verifies that both the current line and the nearby ``updated_by_user_id``
    serialization line contain active (non-commented) production code.
    """
    if not (1 <= line_no <= len(source_lines) and line_no <= len(prod_lines)):
        return False
    if not DUAL_JSON_CREATED_RE.search(source_lines[line_no - 1]):
        return False
    if "created_by_user_id" not in prod_lines[line_no - 1]:
        return False

    window_start = max(0, line_no - 3)
    window_end = min(len(source_lines), line_no + 3)
    for idx in range(window_start, window_end):
        if idx == line_no - 1:
            continue
        if (
            DUAL_JSON_UPDATED_RE.search(source_lines[idx])
            and "updated_by_user_id" in prod_lines[idx]
        ):
            return True
    return False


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
    prod_lines = prod_code.splitlines()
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
        if _is_dual_revision_serialization(lines, prod_lines, line_no):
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

    for match in CREATED_BY_DESTRUCTURE_RE.finditer(prod_code):
        fields_body = match.group(1)
        if not re.search(r"\bcreated_by_user_id\b", fields_body):
            continue
        if re.search(r"\bupdated_by_user_id\b", fields_body):
            continue
        line_no = _line_number_at(prod_code, match.start())
        if line_no in seen_lines:
            continue
        seen_lines.add(line_no)
        violations.append(
            Violation(
                rule="STR-02",
                path=rel_path,
                line=line_no,
                message=(
                    "Destructuring created_by_user_id without updated_by_user_id "
                    "bypasses task_owner; resolve effective owner via "
                    "autopilot_approval::task_owner(rule)"
                ),
                snippet=_snippet_at(lines, line_no),
            )
        )

    return sorted(violations, key=lambda v: (v.path, v.line, v.message))


def check_str_02(root: Path) -> list[Violation]:
    """Scan dept_grants/ and autopilot_* authorization paths for STR-02 violations."""
    violations: list[Violation] = []
    gateway_src = root / "crates/duduclaw-gateway/src"
    for path in _iter_rust_files(root, gateway_src, "STR-02 gateway src directory"):
        rel_path = path.relative_to(root).as_posix()
        if not _is_str02_target(rel_path):
            continue
        text = _read_rust_source(path, rel_path)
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
    _require_directory(root, "repository root")
    violations: list[Violation] = []
    for rel_dir in STR05_SCAN_ROOTS:
        scan_dir = root / rel_dir
        for path in _iter_files_pruned(scan_dir, description=f"STR-05 {rel_dir}/ directory"):
            rel_path = path.relative_to(root).as_posix()
            text = _read_public_text_file(path, rel_path)
            if text is None:
                continue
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


def _normalize_comment_block(block: CommentBlock) -> tuple[str, list[tuple[int, int, int]]]:
    """Strip comment prefixes and join lines into one searchable string.

    Returns ``(normalized_text, spans)`` where each span is
    ``(start_offset, end_offset, original_line_no)`` so cross-line phrase
    matches map accurately back to the starting line number.
    """
    parts: list[str] = []
    spans: list[tuple[int, int, int]] = []
    offset = 0
    for line_no, raw_line in block.lines:
        cleaned = COMMENT_PREFIX_RE.sub("", raw_line)
        cleaned = COMMENT_SUFFIX_RE.sub("", cleaned).strip()
        if not cleaned:
            continue
        if parts:
            parts.append(" ")
            offset += 1
        start = offset
        parts.append(cleaned)
        offset += len(cleaned)
        spans.append((start, offset, line_no))
    return "".join(parts), spans


def _line_for_normalized_offset(
    spans: Sequence[tuple[int, int, int]],
    offset: int,
    fallback_line: int,
) -> int:
    for start, end, line_no in spans:
        if start <= offset < end:
            return line_no
    return fallback_line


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
        normalized, spans = _normalize_comment_block(block)
        if not normalized:
            continue
        fallback_line = block.lines[0][0]
        block_has_security_context = bool(SECURITY_CONTEXT_RE.search(normalized))

        for uncond in UNCONDITIONAL_RATIONALIZATION_RE.finditer(normalized):
            line_no = _line_for_normalized_offset(spans, uncond.start(), fallback_line)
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
            for contextual in CONTEXTUAL_RATIONALIZATION_RE.finditer(normalized):
                line_no = _line_for_normalized_offset(spans, contextual.start(), fallback_line)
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

        todo_matches = list(VERSIONED_TODO_RE.finditer(normalized))
        for idx, todo_match in enumerate(todo_matches):
            todo_ver = (int(todo_match.group(1)), int(todo_match.group(2)))
            if todo_ver < current_version:
                clause_end = (
                    todo_matches[idx + 1].start()
                    if idx + 1 < len(todo_matches)
                    else len(normalized)
                )
                # Inspect the TODO clause through the remainder of the same
                # comment block (up to any subsequent TODO) so tracking tickets
                # placed on continuation lines are recognized while earlier
                # unrelated ticket references in the same block do not exempt it.
                todo_clause = normalized[todo_match.start() : clause_end]
                if not TRACKING_TICKET_RE.search(todo_clause):
                    line_no = _line_for_normalized_offset(
                        spans, todo_match.start(), fallback_line
                    )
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
    _require_directory(root, "repository root")
    _require_directory(root / "crates", "STR-06 crates/ directory")

    resolved_version = current_version
    if resolved_version is None:
        try:
            resolved_version = read_workspace_version(root)
        except OSError as exc:
            raise ScanError(f"Failed to read Cargo.toml: {exc}") from exc
        except (ValueError, tomllib.TOMLDecodeError) as exc:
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
    for path in _iter_rust_files(root, root / "crates", "STR-06 crates/ directory"):
        rel_path = path.relative_to(root).as_posix()
        text = _read_rust_source(path, rel_path)
        violations.extend(check_str_06_text(text, rel_path, resolved_version))
    return violations


# ── Orchestrator & CLI ──────────────────────────────────────────────────────


def run_checks(
    root: Path,
    rules: Sequence[str] = ALL_RULES,
    current_version: tuple[int, int] | None = None,
) -> list[Violation]:
    """Run the selected Second-Time Rule checks against ``root``."""
    _require_directory(root, "repository root")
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

    try:
        violations = run_checks(args.root, rules=rules, current_version=current_version)
    except ScanError as exc:
        if args.json:
            payload = {
                "rules": list(rules),
                "error": str(exc),
                "violation_count": None,
                "counts_by_rule": {},
                "violations": [],
            }
            print(json.dumps(payload, indent=2, ensure_ascii=False))
        else:
            print(f"Security invariants ERROR: {exc}", file=sys.stderr)
        return 2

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
