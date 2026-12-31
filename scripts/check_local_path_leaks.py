#!/usr/bin/env python3
"""Deterministic Second-Time Rule guard against hardcoded local developer paths.

Scans public text files inside the repository for non-allowlisted OS user home
paths and private local developer volume roots using only the Python standard
library (Python 3.9+ compatible):

- LPL-01: macOS user home path (/Users/<ident> or /Users/<ident>/)
- LPL-02: Linux user home path (/home/<ident> or /home/<ident>/)
- LPL-03: Windows user profile path (C:\\Users\\<ident>\\, escaped, forward-slash, or bare)
- LPL-04: Encoded macOS project path segment (-Users-<ident> or -Users-<ident>-)
- LPL-05: Hardcoded private external build/archive volume path under /Volumes/

Security and privacy guarantees:
- All preview snippets are redacted in a single linear O(n) pass over the full
  line so same-line multi-path occurrences never leak into neighboring previews.
- No unsalted hashes or username-derived fingerprints are emitted in CLI, JSON,
  or baseline output.
- Symlinks pointing outside the repository root are never followed or read, and
  resolved absolute filesystem paths are never printed in reports or errors.
- Unreadable files, escaping explicit targets, and invalid baselines fail closed.

Exit codes:
- 0: no active (non-baselined) violations and no scan errors
- 1: one or more active violations, unreadable files, escaping targets, or
  invalid baseline/arguments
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
from typing import Iterable, Sequence


REPO_ROOT = Path(__file__).resolve().parents[1]

DEFAULT_SCAN_ROOTS: tuple[str, ...] = (
    "crates",
    "web/src",
    "docs",
    "scripts",
    ".github",
)

SKIP_DIRS: frozenset[str] = frozenset(
    {
        ".git",
        "target",
        "node_modules",
        "__pycache__",
        ".venv",
        "venv",
        "dist",
        "build",
        "artifacts",
        "commercial",
        "research",
        "wiki",
    }
)

SKIP_FILES: frozenset[str] = frozenset(
    {
        "Cargo.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
    }
)

BINARY_EXTENSIONS: frozenset[str] = frozenset(
    {
        ".png",
        ".jpg",
        ".jpeg",
        ".gif",
        ".ico",
        ".icns",
        ".webp",
        ".pdf",
        ".zip",
        ".tar",
        ".gz",
        ".bz2",
        ".xz",
        ".woff",
        ".woff2",
        ".ttf",
        ".otf",
        ".wasm",
        ".so",
        ".dylib",
        ".dll",
        ".exe",
        ".dmg",
        ".pkg",
    }
)

# Common filename suffixes used to distinguish bare synthetic fixture files
# directly under /home/<file>.<ext> (without trailing slash) from usernames.
_BARE_FILE_EXTENSIONS: frozenset[str] = frozenset(
    {
        "bak",
        "cfg",
        "conf",
        "crt",
        "csv",
        "db",
        "env",
        "ini",
        "js",
        "json",
        "jsonl",
        "key",
        "lock",
        "log",
        "md",
        "pem",
        "py",
        "rs",
        "sh",
        "sql",
        "sqlite",
        "toml",
        "ts",
        "txt",
        "xml",
        "yaml",
        "yml",
    }
)

# Auditable allowlist of neutral synthetic, placeholder, and service usernames
# used in documentation examples and unit tests. Never add a real account name.
ALLOWED_SYNTHETIC_USERS: frozenset[str] = frozenset(
    {
        # Single-letter synthetic variables used across unit tests
        "a",
        "b",
        "k",
        "s",
        "t",
        "u",
        "x",
        "y",
        "z",
        # Neutral example personas, generic roles, and service accounts
        "admin",
        "agent",
        "alex",
        "alice",
        "amy",
        "bob",
        "builder",
        "charlie",
        "ci",
        "dave",
        "default",
        "dev",
        "duduclaw",
        "employee",
        "eve",
        "example",
        "example-user",
        "guest",
        "host",
        "kai",
        "maintainer",
        "me",
        "native-test",
        "nobody",
        "old",
        "operator",
        "ops",
        "ops-alice",
        "private",
        "prod",
        "public",
        "root",
        "run",
        "runner",
        "sam",
        "secret",
        "shared",
        "someone",
        "test",
        "tester",
        "ubuntu",
        "user",
        "username",
        "worker",
        "you",
        "your-user",
        "your-username",
    }
)

# Leading boundary for POSIX absolute paths: start of line, whitespace, common
# code/markup/shell delimiters, or file:// URI prefix (excludes http(s)://host/...
# and nested segments like /tmp/dir/home/...).
_POSIX_BOUNDARY = r"""(?:^|(?<=[\s"'`=([{,;<>:|*!&+])|(?<=file://))"""

# Trailing boundary allowing either a path separator or end-of-token punctuation
# / end-of-line so bare home paths (e.g. HOME=/Users/<ident>) are also caught.
_PATH_TRAIL = r"""(?=[/\\:]|$|[\s"'`)\]},;|*!&+])"""

# POSIX/Windows login identifier starting with an ASCII alphanumeric character.
# Leading-dot dotfiles (e.g. /home/.duduclaw) and template placeholders
# (<user>, {user}, $USER, ...) are excluded naturally by this token class.
_USER_IDENT = r"([A-Za-z0-9][A-Za-z0-9._-]*)"

# Characters that terminate a single path token during linear O(n) redaction.
_TAIL_CHARS = r"""[^\s"'`()\[\]{},;<>:|*!&+]*"""

MACOS_USER_PATH_RE = re.compile(
    _POSIX_BOUNDARY + r"/Users/" + _USER_IDENT + r"(?P<sep>/)?" + _PATH_TRAIL
)
LINUX_HOME_PATH_RE = re.compile(
    _POSIX_BOUNDARY + r"/home/" + _USER_IDENT + r"(?P<sep>/|:(?=/))?" + _PATH_TRAIL
)
WINDOWS_USER_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_])[A-Za-z]:(?:\\\\|\\|/)Users(?:\\\\|\\|/)"
    + _USER_IDENT
    + r"(?P<sep>\\\\|\\|/)?"
    + _PATH_TRAIL,
    re.IGNORECASE,
)
ENCODED_MACOS_USER_RE = re.compile(
    r"(?<![A-Za-z0-9_-])-Users-([A-Za-z0-9][A-Za-z0-9._]*)"
    + r"""(?:(?P<sep>-)|(?=$|[\s"'`)\]},;|*!&+/]))"""
)
PRIVATE_VOLUME_PATH_RE = re.compile(
    _POSIX_BOUNDARY + r"/Volumes/(Build|Archive)(?P<sep>/)?" + _PATH_TRAIL,
    re.IGNORECASE,
)

# Single-pass O(n) combined redaction pattern matching all five sensitive path
# families (including any trailing subpath within the same token).
_REDACT_ALL_PATHS_RE = re.compile(
    r"(?P<macos>"
    + _POSIX_BOUNDARY
    + r"/Users/[A-Za-z0-9][A-Za-z0-9._-]*(?:/"
    + _TAIL_CHARS
    + r")?"
    + _PATH_TRAIL
    + r")"
    + r"|(?P<linux>"
    + _POSIX_BOUNDARY
    + r"/home/[A-Za-z0-9][A-Za-z0-9._-]*(?:/"
    + _TAIL_CHARS
    + r")?"
    + _PATH_TRAIL
    + r")"
    + r"|(?P<windows>(?<![A-Za-z0-9_])[A-Za-z]:(?:\\\\|\\|/)(?i:Users)(?:\\\\|\\|/)[A-Za-z0-9][A-Za-z0-9._-]*(?:(?:\\\\|\\|/)"
    + _TAIL_CHARS
    + r")?"
    + _PATH_TRAIL
    + r")"
    + r"|(?P<encoded>(?<![A-Za-z0-9_-])-Users-[A-Za-z0-9][A-Za-z0-9._]*"
    + r"""(?:-[^\s"'`()\[\]{},;<>:|*!&+/]*|(?=$|[\s"'`)\]},;|*!&+/])))"""
    + r"|(?P<volume>"
    + _POSIX_BOUNDARY
    + r"/Volumes/(?i:Build|Archive)(?:/"
    + _TAIL_CHARS
    + r")?"
    + _PATH_TRAIL
    + r")"
)


@dataclass(frozen=True)
class Violation:
    rule_id: str
    kind: str
    path: str
    line: int
    column: int
    redacted_preview: str

    def baseline_key(self) -> tuple[str, str, int, int]:
        return (self.path, self.rule_id, self.line, self.column)


@dataclass(frozen=True)
class ScanError:
    path: str
    reason: str


def is_allowlisted_user(username: str) -> bool:
    return username.lower() in ALLOWED_SYNTHETIC_USERS


def _looks_like_bare_filename(ident: str) -> bool:
    """Return True when a separator-less /home/<ident> token is a fixture filename."""
    if "." not in ident:
        return False
    parts = [part.lower() for part in ident.split(".") if part]
    if len(parts) < 2:
        return False
    return any(part in _BARE_FILE_EXTENSIONS for part in parts[1:])


def _replacement_for_redaction_match(match: re.Match[str]) -> str:
    raw = match.group(0)
    if match.group("macos") is not None:
        return "/Users/<redacted>/" if raw.count("/") >= 3 else "/Users/<redacted>"
    if match.group("linux") is not None:
        return "/home/<redacted>/" if raw.count("/") >= 3 else "/home/<redacted>"
    if match.group("windows") is not None:
        # Distinguish bare C:\Users\<name> (2 separators) vs C:\Users\<name>\...
        sep_count = raw.replace("\\\\", "\\").replace("/", "\\").count("\\")
        return "<drive>:\\Users\\<redacted>\\" if sep_count >= 3 else "<drive>:\\Users\\<redacted>"
    if match.group("encoded") is not None:
        return "-Users-<redacted>-" if raw.count("-") >= 3 else "-Users-<redacted>"
    return "/Volumes/<redacted>/" if raw.count("/") >= 3 else "/Volumes/<redacted>"


def redact_line_linear(
    line: str,
) -> tuple[str, list[int], list[int]]:
    """Redact all sensitive path patterns in a single linear O(n) pass.

    Returns (redacted_line, orig_offsets, red_offsets) so any original character
    index can be mapped into redacted_line in O(log k) without rescanning.
    """
    chunks: list[str] = []
    orig_offsets: list[int] = [0]
    red_offsets: list[int] = [0]
    cursor = 0
    red_len = 0

    for match in _REDACT_ALL_PATHS_RE.finditer(line):
        start, end = match.span()
        if start > cursor:
            segment = line[cursor:start]
            chunks.append(segment)
            red_len += len(segment)
        orig_offsets.append(start)
        red_offsets.append(red_len)

        replacement = _replacement_for_redaction_match(match)
        chunks.append(replacement)
        red_len += len(replacement)

        orig_offsets.append(end)
        red_offsets.append(red_len)
        cursor = end

    if cursor < len(line):
        chunks.append(line[cursor:])

    return "".join(chunks), orig_offsets, red_offsets


def _extract_preview_window(
    redacted_line: str,
    anchor: int,
    bare_user_re: re.Pattern[str] | None,
    max_len: int = 120,
) -> str:
    half = max_len // 2
    window_start = max(0, anchor - half)
    window_end = min(len(redacted_line), anchor + half)
    snippet = redacted_line[window_start:window_end]
    if bare_user_re is not None:
        snippet = bare_user_re.sub("<redacted>", snippet)
    snippet = snippet.strip()
    if window_start > 0:
        snippet = "..." + snippet
    if window_end < len(redacted_line):
        snippet = snippet + "..."
    return snippet


def scan_line(rel_path: str, line_no: int, line: str) -> list[Violation]:
    """Scan a single line of text and return redacted Violation records."""
    has_slash = "/" in line
    has_macos = has_slash and "/Users/" in line
    has_linux = has_slash and "/home/" in line
    has_win = (":" in line) and (
        "Users" in line or "users" in line or ("USERS" in line) or ("users" in line.lower())
    )
    has_encoded = "-Users-" in line
    has_volume = has_slash and (
        "/Volumes/" in line
        or (("/v" in line or "/V" in line) and "/volumes/" in line.lower())
    )

    if not (has_macos or has_linux or has_win or has_encoded or has_volume):
        return []

    raw_hits: list[tuple[str, str, int, int, str | None]] = []
    seen_spans: set[tuple[str, int, int]] = set()

    user_rules: tuple[tuple[bool, str, str, re.Pattern[str]], ...] = (
        (has_macos, "LPL-01", "macos_user_path", MACOS_USER_PATH_RE),
        (has_linux, "LPL-02", "linux_home_path", LINUX_HOME_PATH_RE),
        (has_win, "LPL-03", "windows_user_path", WINDOWS_USER_PATH_RE),
        (has_encoded, "LPL-04", "encoded_macos_user_path", ENCODED_MACOS_USER_RE),
    )

    for active_hint, rule_id, kind, regex in user_rules:
        if not active_hint:
            continue
        for match in regex.finditer(line):
            username = match.group(1)
            if is_allowlisted_user(username):
                continue
            if rule_id == "LPL-02" and match.group("sep") is None and _looks_like_bare_filename(username):
                continue
            span_key = (rule_id, match.start(), match.end())
            if span_key in seen_spans:
                continue
            seen_spans.add(span_key)
            raw_hits.append((rule_id, kind, match.start(), match.end(), username))

    if has_volume:
        for match in PRIVATE_VOLUME_PATH_RE.finditer(line):
            span_key = ("LPL-05", match.start(), match.end())
            if span_key in seen_spans:
                continue
            seen_spans.add(span_key)
            raw_hits.append(("LPL-05", "private_volume_path", match.start(), match.end(), None))

    if not raw_hits:
        return []

    raw_hits.sort(key=lambda item: (item[2], item[0]))
    redacted_line, orig_offsets, red_offsets = redact_line_linear(line)

    leaked_users = sorted(
        {user for _, _, _, _, user in raw_hits if user and len(user) >= 2},
        key=len,
        reverse=True,
    )
    bare_user_re: re.Pattern[str] | None = None
    if leaked_users and len(leaked_users) <= 64:
        candidate_re = re.compile(
            r"(?<![A-Za-z0-9_])(?:" + "|".join(re.escape(u) for u in leaked_users) + r")(?![A-Za-z0-9_])",
            re.IGNORECASE,
        )
        if candidate_re.search(redacted_line):
            bare_user_re = candidate_re

    violations: list[Violation] = []
    map_idx = 0
    num_offsets = len(orig_offsets)
    for rule_id, kind, start, _end, _user in raw_hits:
        while map_idx + 1 < num_offsets and orig_offsets[map_idx + 1] <= start:
            map_idx += 1
        if map_idx + 1 < num_offsets and (map_idx & 1) == 1:
            anchor = red_offsets[map_idx]
        else:
            anchor = red_offsets[map_idx] + (start - orig_offsets[map_idx])
        preview = _extract_preview_window(redacted_line, anchor, bare_user_re)
        violations.append(
            Violation(
                rule_id=rule_id,
                kind=kind,
                path=rel_path,
                line=line_no,
                column=start + 1,
                redacted_preview=preview,
            )
        )

    return violations


def _is_within_root(candidate: Path, resolved_root: Path) -> bool:
    try:
        resolved = candidate.resolve()
    except OSError:
        return False
    return resolved == resolved_root or resolved_root in resolved.parents


def _safe_error_label(entry: str, resolved_root: Path) -> str:
    """Return a non-leaking label for a CLI target path in error messages."""
    candidate = Path(entry)
    if candidate.is_absolute():
        try:
            return candidate.relative_to(resolved_root).as_posix()
        except ValueError:
            return "<external-path>"
    redacted, _, _ = redact_line_linear(entry)
    return redacted


def _logical_rel_path(file_path: Path, logical_root: Path, resolved_root: Path) -> str | None:
    """Compute a repo-relative logical POSIX path without emitting absolute paths."""
    for base in (logical_root, resolved_root):
        try:
            return file_path.relative_to(base).as_posix()
        except ValueError:
            continue
    return None


def _should_skip_file(path: Path) -> bool:
    if path.name in SKIP_FILES:
        return True
    if path.suffix.lower() in BINARY_EXTENSIONS:
        return True
    return False


def iter_target_files(
    repo_root: Path,
    targets: Sequence[str] | None,
) -> tuple[list[tuple[str, Path]], list[str], list[ScanError]]:
    """Collect candidate files strictly inside repo_root without following outside symlinks.

    Returns (sorted_pairs_of_(logical_rel_path, file_path), missing_targets, scan_errors).
    """
    logical_root = repo_root
    resolved_root = repo_root.resolve()
    raw_targets = list(targets) if targets else list(DEFAULT_SCAN_ROOTS)
    collected: dict[str, Path] = {}
    missing: list[str] = []
    errors: list[ScanError] = []

    for entry in raw_targets:
        raw_path = Path(entry)
        is_explicit = targets is not None
        candidate = raw_path if raw_path.is_absolute() else (logical_root / raw_path)

        # Distinguish missing targets vs dangling symlinks before checking exists().
        if not candidate.exists() and not candidate.is_symlink():
            if is_explicit:
                missing.append(_safe_error_label(entry, resolved_root))
            continue

        if not _is_within_root(candidate, resolved_root):
            if is_explicit:
                errors.append(
                    ScanError(
                        path=_safe_error_label(entry, resolved_root),
                        reason="target path escapes repository root or follows an external symlink",
                    )
                )
            continue

        if candidate.is_symlink():
            # Even if an explicit symlink points inside the repo, avoid reading
            # broken symlinks; otherwise derive logical repo-relative path safely.
            if not candidate.exists():
                if is_explicit:
                    errors.append(
                        ScanError(
                            path=_safe_error_label(entry, resolved_root),
                            reason="broken symlink",
                        )
                    )
                continue

        if candidate.is_file():
            if not _should_skip_file(candidate):
                rel = _logical_rel_path(candidate, logical_root, resolved_root)
                if rel is None:
                    rel = candidate.resolve().relative_to(resolved_root).as_posix()
                collected[rel] = candidate
            continue

        for dirpath, dirnames, filenames in os.walk(candidate, followlinks=False):
            current_dir = Path(dirpath)
            safe_dirs: list[str] = []
            for dirname in sorted(dirnames):
                if dirname in SKIP_DIRS:
                    continue
                sub = current_dir / dirname
                if sub.is_symlink() and not _is_within_root(sub, resolved_root):
                    continue
                safe_dirs.append(dirname)
            dirnames[:] = safe_dirs

            for filename in sorted(filenames):
                file_path = current_dir / filename
                if _should_skip_file(file_path):
                    continue
                if file_path.is_symlink():
                    # Never follow symlinks escaping the repository root; skip
                    # all symlinks during directory walks to prevent aliasing.
                    continue
                if not _is_within_root(file_path, resolved_root):
                    continue
                rel = _logical_rel_path(file_path, logical_root, resolved_root)
                if rel is None:
                    continue
                collected[rel] = file_path

    sorted_items = sorted(collected.items(), key=lambda pair: pair[0])
    return sorted_items, missing, errors


def _decode_text_bytes(raw: bytes) -> str | None:
    """Decode text bytes or return None for legitimate binary files."""
    if raw.startswith((b"\xff\xfe", b"\xfe\xff")):
        return raw.decode("utf-16", errors="replace")
    if b"\x00" in raw[:8192]:
        return None
    return raw.decode("utf-8", errors="replace")


def scan_file(
    rel_path: str,
    file_path: Path,
    resolved_root: Path | None = None,
) -> tuple[list[Violation], ScanError | None]:
    """Scan a single text file for local path leaks; fail closed on read errors."""
    if resolved_root is not None and not _is_within_root(file_path, resolved_root):
        return [], ScanError(path=rel_path, reason="file escapes repository root")

    try:
        raw = file_path.read_bytes()
    except OSError as exc:
        reason = exc.strerror or type(exc).__name__
        return [], ScanError(path=rel_path, reason=reason)

    text = _decode_text_bytes(raw)
    if text is None:
        return [], None

    found: list[Violation] = []
    for line_no, line in enumerate(text.splitlines(), start=1):
        found.extend(scan_line(rel_path, line_no, line))
    return found, None


def scan_paths(
    repo_root: Path,
    targets: Sequence[str] | None = None,
) -> tuple[list[Violation], int, list[str], list[ScanError]]:
    """Scan all target files and return (violations, file_count, missing, errors)."""
    resolved_root = repo_root.resolve()
    files, missing, errors = iter_target_files(repo_root, targets)
    violations: list[Violation] = []
    for rel_path, file_path in files:
        file_violations, scan_err = scan_file(rel_path, file_path, resolved_root)
        if scan_err is not None:
            errors.append(scan_err)
            continue
        violations.extend(file_violations)
    violations.sort(key=lambda item: (item.path, item.line, item.column, item.rule_id))
    errors.sort(key=lambda item: (item.path, item.reason))
    return violations, len(files), missing, errors


def load_baseline(baseline_path: Path) -> set[tuple[str, str, int, int]]:
    """Load structural violation keys from a JSON baseline file."""
    data = json.loads(baseline_path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or not isinstance(data.get("entries"), list):
        raise ValueError("Baseline JSON must be an object with an 'entries' list")
    keys: set[tuple[str, str, int, int]] = set()
    for entry in data["entries"]:
        if not isinstance(entry, dict):
            raise ValueError("Each baseline entry must be a JSON object")
        keys.add(
            (
                str(entry["path"]),
                str(entry["rule_id"]),
                int(entry["line"]),
                int(entry["column"]),
            )
        )
    return keys


def write_baseline(baseline_path: Path, violations: Iterable[Violation]) -> None:
    """Write structural violation keys (zero sensitive data or hashes) to JSON."""
    entries = [
        {
            "path": v.path,
            "rule_id": v.rule_id,
            "line": v.line,
            "column": v.column,
        }
        for v in violations
    ]
    payload = {
        "schema_version": 2,
        "entries": entries,
    }
    baseline_path.parent.mkdir(parents=True, exist_ok=True)
    baseline_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def apply_baseline(
    violations: Sequence[Violation],
    baseline_keys: set[tuple[str, str, int, int]],
) -> tuple[list[Violation], list[Violation], int]:
    """Partition violations into (active, baselined, stale_baseline_count)."""
    active: list[Violation] = []
    baselined: list[Violation] = []
    matched_keys: set[tuple[str, str, int, int]] = set()
    for violation in violations:
        key = violation.baseline_key()
        if key in baseline_keys:
            baselined.append(violation)
            matched_keys.add(key)
        else:
            active.append(violation)
    stale_count = len(baseline_keys - matched_keys)
    return active, baselined, stale_count


def format_text_report(
    active: Sequence[Violation],
    baselined: Sequence[Violation],
    file_count: int,
    stale_baseline_count: int = 0,
    scan_errors: Sequence[ScanError] = (),
    summary_only: bool = False,
) -> str:
    lines: list[str] = []
    if not active and stale_baseline_count == 0 and not scan_errors:
        lines.append(
            f"Local path leak check OK: 0 active violations "
            f"(scanned {file_count} files, baselined {len(baselined)})."
        )
        return "\n".join(lines)

    by_rule = Counter(v.rule_id for v in active)
    rule_summary = ", ".join(f"{rule}={count}" for rule, count in sorted(by_rule.items()))
    lines.append(
        f"Local path leak check FAILED: {len(active)} active violation(s) "
        f"(scanned {file_count} files, baselined {len(baselined)}"
        + (f", errors={len(scan_errors)}" if scan_errors else "")
        + (f", stale_baseline={stale_baseline_count}" if stale_baseline_count else "")
        + (f"; {rule_summary}" if rule_summary else "")
        + ")."
    )
    if not summary_only:
        for err in scan_errors:
            lines.append(f"  [ERROR] {err.path}: {err.reason}")
        for v in active:
            lines.append(
                f"  [{v.rule_id}:{v.kind}] {v.path}:{v.line}:{v.column} "
                f"{v.redacted_preview}"
            )
    return "\n".join(lines)


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Deterministic Second-Time Rule guard against hardcoded local "
            "developer paths and private build volume paths."
        )
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=REPO_ROOT,
        help="Repository root directory (defaults to parent of scripts/).",
    )
    parser.add_argument(
        "--paths",
        nargs="+",
        default=None,
        help=(
            "Optional file or directory paths to scan (relative to --repo-root "
            "or inside --repo-root). Defaults to crates/, web/src/, docs/, "
            "scripts/, .github/."
        ),
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Optional baseline JSON file of waived findings.",
    )
    parser.add_argument(
        "--write-baseline",
        type=Path,
        default=None,
        help="Write current findings to a baseline JSON file (no sensitive data).",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Fail when baseline contains stale entries that no longer match.",
    )
    parser.add_argument(
        "--json",
        dest="as_json",
        action="store_true",
        help="Output machine-readable JSON report (all previews redacted).",
    )
    parser.add_argument(
        "--summary-only",
        action="store_true",
        help="Print only summary counts in text mode.",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    repo_root = args.repo_root

    if not repo_root.is_dir():
        print("Local path leak check FAILED: repo root does not exist.", file=sys.stderr)
        return 1

    violations, file_count, missing, scan_errors = scan_paths(repo_root, args.paths)
    if missing:
        print(
            "Local path leak check FAILED: target path(s) not found: "
            + ", ".join(missing),
            file=sys.stderr,
        )
        return 1

    if args.write_baseline is not None:
        try:
            write_baseline(args.write_baseline, violations)
        except OSError as exc:
            reason = exc.strerror or type(exc).__name__
            print(
                f"Local path leak check FAILED: could not write baseline: {reason}",
                file=sys.stderr,
            )
            return 1

    baselined: list[Violation] = []
    stale_baseline_count = 0
    active = violations
    if args.baseline is not None:
        try:
            baseline_keys = load_baseline(args.baseline)
        except OSError as exc:
            reason = exc.strerror or type(exc).__name__
            print(
                f"Local path leak check FAILED: invalid baseline file: {reason}",
                file=sys.stderr,
            )
            return 1
        except (ValueError, KeyError, json.JSONDecodeError) as exc:
            print(
                f"Local path leak check FAILED: invalid baseline file: {exc}",
                file=sys.stderr,
            )
            return 1
        active, baselined, stale_baseline_count = apply_baseline(violations, baseline_keys)

    stale_error = args.strict and stale_baseline_count > 0
    failed = bool(active) or bool(scan_errors) or stale_error

    if args.as_json:
        payload = {
            "status": "failed" if failed else "ok",
            "scanned_files": file_count,
            "active_count": len(active),
            "baselined_count": len(baselined),
            "stale_baseline_count": stale_baseline_count,
            "error_count": len(scan_errors),
            "by_rule": dict(sorted(Counter(v.rule_id for v in active).items())),
            "errors": [asdict(err) for err in scan_errors],
            "violations": [asdict(v) for v in active],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(
            format_text_report(
                active,
                baselined,
                file_count,
                stale_baseline_count=stale_baseline_count if args.strict else 0,
                scan_errors=scan_errors,
                summary_only=args.summary_only,
            )
        )

    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
