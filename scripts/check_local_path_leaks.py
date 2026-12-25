#!/usr/bin/env python3
"""Deterministic Second-Time Rule guard against hardcoded local developer paths.

Scans public tracked text files for non-allowlisted OS user home paths and
private local developer volume roots using only the Python standard library:

- LPL-01: macOS user home path (/Users/<ident>/)
- LPL-02: Linux user home path (/home/<ident>/)
- LPL-03: Windows user profile path (C:\\Users\\<ident>\\, escaped or forward-slash)
- LPL-04: Encoded macOS project path segment (-Users-<ident>-)
- LPL-05: Hardcoded private external build/archive volume path under /Volumes/

All reported previews are redacted so raw usernames or sensitive full paths are
never echoed to stdout, stderr, JSON output, or baseline files.

Exit codes:
- 0: no active (non-baselined) violations found
- 1: one or more active violations found, or an invalid/unreadable target/baseline
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import asdict, dataclass
import hashlib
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

# Auditable allowlist of synthetic, placeholder, and service usernames used in
# documentation examples and unit tests. Never add a real developer account.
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
        # Conventional example personas and generic placeholders
        "admin",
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
        "dudu",
        "duduclaw",
        "employee",
        "eve",
        "example",
        "example-user",
        "guest",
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
# code/markup delimiters, or file:// URI prefix (excludes http(s)://host/... and
# nested segments like /tmp/dir/home/...).
_POSIX_BOUNDARY = r"""(?:^|(?<=[\s"'`=([{,;<>:])|(?<=file://))"""

# POSIX/Windows login identifier starting with an ASCII alphanumeric character.
# Leading-dot dotfiles (e.g. /home/.duduclaw) and template placeholders
# (<user>, {user}, $USER, ...) are excluded naturally by this token class.
_USER_IDENT = r"([A-Za-z0-9][A-Za-z0-9._-]*)"

MACOS_USER_PATH_RE = re.compile(_POSIX_BOUNDARY + r"/Users/" + _USER_IDENT + r"/")
LINUX_HOME_PATH_RE = re.compile(
    _POSIX_BOUNDARY + r"/home/" + _USER_IDENT + r"(?:/|:(?=/))"
)
WINDOWS_USER_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_])[A-Za-z]:(?:\\\\|\\|/)Users(?:\\\\|\\|/)"
    + _USER_IDENT
    + r"(?:\\\\|\\|/)",
    re.IGNORECASE,
)
ENCODED_MACOS_USER_RE = re.compile(
    r"(?<![A-Za-z0-9_-])-Users-([A-Za-z0-9][A-Za-z0-9._]*)-"
)
PRIVATE_VOLUME_PATH_RE = re.compile(
    _POSIX_BOUNDARY + r"/Volumes/(Build|Archive)(?:/|(?=[\s\"'`)\]},;]|$))",
    re.IGNORECASE,
)


@dataclass(frozen=True)
class Violation:
    rule_id: str
    kind: str
    path: str
    line: int
    column: int
    fingerprint: str
    redacted_preview: str

    def baseline_key(self) -> tuple[str, str, int, str]:
        return (self.path, self.rule_id, self.line, self.fingerprint)


def _fingerprint(rule_id: str, raw_match: str) -> str:
    digest = hashlib.sha256(f"{rule_id}:{raw_match}".encode("utf-8")).hexdigest()
    return digest[:12]


def _redact_text(text: str, sensitive_token: str, replacement: str) -> str:
    if not sensitive_token:
        return text
    pattern = re.compile(re.escape(sensitive_token), re.IGNORECASE)
    return pattern.sub(replacement, text)


def _redact_full_path_span(line: str, match_start: int, match_end: int) -> int:
    """Extend match_end through the remainder of the path token on the line."""
    stop_chars = set(" \t\r\n\"'`()[]{},;<>")
    end = match_end
    while end < len(line) and line[end] not in stop_chars:
        end += 1
    return end


def _build_redacted_preview(
    line: str,
    match_start: int,
    match_end: int,
    redacted_token: str,
    extra_redactions: Sequence[tuple[str, str]] = (),
    max_len: int = 120,
) -> str:
    """Extract a bounded, fully redacted preview snippet around a match.

    Replaces the entire matched path token (username plus any trailing subpath)
    and any additional occurrences of the sensitive token within the window.
    """
    path_end = _redact_full_path_span(line, match_start, match_end)
    redacted_line = line[:match_start] + redacted_token + line[path_end:]
    new_end = match_start + len(redacted_token)

    half = max_len // 2
    window_start = max(0, match_start - half)
    window_end = min(len(redacted_line), new_end + half)
    snippet = redacted_line[window_start:window_end]
    for token, replacement in extra_redactions:
        snippet = _redact_text(snippet, token, replacement)
    snippet = snippet.strip()
    if window_start > 0:
        snippet = "..." + snippet
    if window_end < len(redacted_line):
        snippet = snippet + "..."
    return snippet


def is_allowlisted_user(username: str) -> bool:
    return username.lower() in ALLOWED_SYNTHETIC_USERS


def scan_line(rel_path: str, line_no: int, line: str) -> list[Violation]:
    """Scan a single line of text and return redacted Violation records."""
    violations: list[Violation] = []
    seen_spans: set[tuple[str, int, int]] = set()

    user_rules: tuple[tuple[str, str, re.Pattern[str], str], ...] = (
        ("LPL-01", "macos_user_path", MACOS_USER_PATH_RE, "/Users/<REDACTED>/<REDACTED_PATH>"),
        ("LPL-02", "linux_home_path", LINUX_HOME_PATH_RE, "/home/<REDACTED>/<REDACTED_PATH>"),
        ("LPL-03", "windows_user_path", WINDOWS_USER_PATH_RE, "<DRIVE>:\\Users\\<REDACTED>\\<REDACTED_PATH>"),
        ("LPL-04", "encoded_macos_user_path", ENCODED_MACOS_USER_RE, "-Users-<REDACTED>-<REDACTED_PATH>"),
    )

    for rule_id, kind, regex, placeholder in user_rules:
        for match in regex.finditer(line):
            username = match.group(1)
            if is_allowlisted_user(username):
                continue
            span_key = (rule_id, match.start(), match.end())
            if span_key in seen_spans:
                continue
            seen_spans.add(span_key)
            preview = _build_redacted_preview(
                line,
                match.start(),
                match.end(),
                placeholder,
                extra_redactions=[(username, "<REDACTED>")],
            )
            violations.append(
                Violation(
                    rule_id=rule_id,
                    kind=kind,
                    path=rel_path,
                    line=line_no,
                    column=match.start() + 1,
                    fingerprint=_fingerprint(rule_id, match.group(0)),
                    redacted_preview=preview,
                )
            )

    for match in PRIVATE_VOLUME_PATH_RE.finditer(line):
        volume_name = match.group(1)
        span_key = ("LPL-05", match.start(), match.end())
        if span_key in seen_spans:
            continue
        seen_spans.add(span_key)
        has_subpath = match.group(0).endswith("/")
        placeholder = (
            "/Volumes/<REDACTED_VOLUME>/<REDACTED_PATH>"
            if has_subpath
            else "/Volumes/<REDACTED_VOLUME>"
        )
        preview = _build_redacted_preview(
            line,
            match.start(),
            match.end(),
            placeholder,
            extra_redactions=[(f"/Volumes/{volume_name}", "/Volumes/<REDACTED_VOLUME>")],
        )
        violations.append(
            Violation(
                rule_id="LPL-05",
                kind="private_volume_path",
                path=rel_path,
                line=line_no,
                column=match.start() + 1,
                fingerprint=_fingerprint("LPL-05", match.group(0).lower()),
                redacted_preview=preview,
            )
        )

    return violations


def _is_binary_bytes(raw: bytes) -> bool:
    return b"\x00" in raw[:8192]


def _should_skip_file(path: Path) -> bool:
    if path.name in SKIP_FILES:
        return True
    if path.suffix.lower() in BINARY_EXTENSIONS:
        return True
    return False


def iter_target_files(
    repo_root: Path,
    targets: Sequence[str] | None,
) -> tuple[list[Path], list[str]]:
    """Collect candidate text files under repo_root for scanning.

    Returns (sorted_files, missing_targets).
    """
    resolved_root = repo_root.resolve()
    raw_targets = list(targets) if targets else list(DEFAULT_SCAN_ROOTS)
    collected: set[Path] = set()
    missing: list[str] = []

    for entry in raw_targets:
        candidate = Path(entry)
        if not candidate.is_absolute():
            candidate = resolved_root / candidate
        if not candidate.exists():
            # Default scan roots may be absent in minimal synthetic fixtures;
            # explicit --paths targets are always checked and reported missing.
            if targets:
                missing.append(entry)
            continue
        if candidate.is_file():
            if not _should_skip_file(candidate):
                collected.add(candidate.resolve())
            continue
        for dirpath, dirnames, filenames in os.walk(candidate):
            dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
            for filename in sorted(filenames):
                file_path = Path(dirpath) / filename
                if _should_skip_file(file_path):
                    continue
                collected.add(file_path.resolve())

    return sorted(collected), missing


def scan_file(repo_root: Path, file_path: Path) -> list[Violation]:
    """Scan a single UTF-8 text file for local path leaks."""
    try:
        raw = file_path.read_bytes()
    except OSError:
        return []
    if _is_binary_bytes(raw):
        return []
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        return []

    resolved_root = repo_root.resolve()
    try:
        rel_path = file_path.resolve().relative_to(resolved_root).as_posix()
    except ValueError:
        rel_path = file_path.as_posix()

    found: list[Violation] = []
    for line_no, line in enumerate(text.splitlines(), start=1):
        found.extend(scan_line(rel_path, line_no, line))
    return found


def scan_paths(
    repo_root: Path,
    targets: Sequence[str] | None = None,
) -> tuple[list[Violation], int, list[str]]:
    """Scan all resolved target files and return (violations, file_count, missing)."""
    files, missing = iter_target_files(repo_root, targets)
    violations: list[Violation] = []
    for file_path in files:
        violations.extend(scan_file(repo_root, file_path))
    violations.sort(key=lambda item: (item.path, item.line, item.column, item.rule_id))
    return violations, len(files), missing


def load_baseline(baseline_path: Path) -> set[tuple[str, str, int, str]]:
    """Load redacted violation keys from a JSON baseline file."""
    data = json.loads(baseline_path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or not isinstance(data.get("entries"), list):
        raise ValueError("Baseline JSON must be an object with an 'entries' list")
    keys: set[tuple[str, str, int, str]] = set()
    for entry in data["entries"]:
        if not isinstance(entry, dict):
            raise ValueError("Each baseline entry must be a JSON object")
        keys.add(
            (
                str(entry["path"]),
                str(entry["rule_id"]),
                int(entry["line"]),
                str(entry["fingerprint"]),
            )
        )
    return keys


def write_baseline(baseline_path: Path, violations: Iterable[Violation]) -> None:
    """Write redacted violation keys to a JSON baseline file."""
    entries = [
        {
            "path": v.path,
            "rule_id": v.rule_id,
            "line": v.line,
            "fingerprint": v.fingerprint,
        }
        for v in violations
    ]
    payload = {
        "schema_version": 1,
        "entries": entries,
    }
    baseline_path.parent.mkdir(parents=True, exist_ok=True)
    baseline_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def apply_baseline(
    violations: Sequence[Violation],
    baseline_keys: set[tuple[str, str, int, str]],
) -> tuple[list[Violation], list[Violation], int]:
    """Partition violations into (active, baselined, stale_baseline_count)."""
    active: list[Violation] = []
    baselined: list[Violation] = []
    matched_keys: set[tuple[str, str, int, str]] = set()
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
    summary_only: bool = False,
) -> str:
    lines: list[str] = []
    if not active and stale_baseline_count == 0:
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
        + (f", stale_baseline={stale_baseline_count}" if stale_baseline_count else "")
        + (f"; {rule_summary}" if rule_summary else "")
        + ")."
    )
    if not summary_only:
        for v in active:
            lines.append(
                f"  [{v.rule_id}:{v.kind}] {v.path}:{v.line}:{v.column} "
                f"({v.fingerprint}) {v.redacted_preview}"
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
            "or absolute). Defaults to crates/, web/src/, docs/, scripts/, .github/."
        ),
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Optional redacted baseline JSON file of waived findings.",
    )
    parser.add_argument(
        "--write-baseline",
        type=Path,
        default=None,
        help="Write current findings to a redacted baseline JSON file.",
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
    repo_root = args.repo_root.resolve()

    if not repo_root.is_dir():
        print(f"Local path leak check FAILED: repo root does not exist: {repo_root}", file=sys.stderr)
        return 1

    violations, file_count, missing = scan_paths(repo_root, args.paths)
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
            print(
                f"Local path leak check FAILED: could not write baseline: {exc}",
                file=sys.stderr,
            )
            return 1

    baselined: list[Violation] = []
    stale_baseline_count = 0
    active = violations
    if args.baseline is not None:
        try:
            baseline_keys = load_baseline(args.baseline)
        except (OSError, ValueError, KeyError, json.JSONDecodeError) as exc:
            print(
                f"Local path leak check FAILED: invalid baseline file: {exc}",
                file=sys.stderr,
            )
            return 1
        active, baselined, stale_baseline_count = apply_baseline(violations, baseline_keys)

    stale_error = args.strict and stale_baseline_count > 0
    failed = bool(active) or stale_error

    if args.as_json:
        payload = {
            "status": "failed" if failed else "ok",
            "scanned_files": file_count,
            "active_count": len(active),
            "baselined_count": len(baselined),
            "stale_baseline_count": stale_baseline_count,
            "by_rule": dict(sorted(Counter(v.rule_id for v in active).items())),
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
                summary_only=args.summary_only,
            )
        )

    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
