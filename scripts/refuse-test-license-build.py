#!/usr/bin/env python3
"""Fail closed on TEST trust inputs before signing, packaging or handing off."""
import argparse
import json
import os
from pathlib import Path
import re
import stat
import sys
import tarfile
import zipfile

try:
    import tomllib
except ImportError:
    tomllib = None

ROOT = Path(__file__).resolve().parents[1]
MARKER_SOURCES = {
    "TEST_LICENSE_BUILD_MARKER": ROOT / "crates/duduclaw-gateway/src/license_runtime.rs",
    "TEST_ISOLATION_BUILD_MARKER": ROOT / "crates/duduclaw-updated/src/linux/bootstrap_verify.rs",
    "PRIVATE_CLAUDE_PRESIGN_MARKER": ROOT / "crates/duduclaw-spawnd/src/installed_claude_presign.rs",
}
TEST_ENV = {
    "DUDUCLAW_TEST_LICENSE_ISSUER_PUBKEY",
    "DUDUCLAW_BOOTSTRAP_TEST_ROOT_SHA256",
    "DUDUCLAW_BOOTSTRAP_TEST_MINISIGN_KEY",
}
FLAG_ENV = re.compile(r"(?:CARGO_)?(?:[A-Z0-9_]*_)?RUST(?:DOC)?FLAGS")
WRAPPER_ENV = re.compile(r"(?:CARGO_)?(?:[A-Z0-9_]*_)?RUSTC(?:_WRAPPER|_WORKSPACE_WRAPPER)?")
TEST_CFG = "duduclaw_test_root"
COMPILER_SETTINGS = {"rustc", "rustc-wrapper", "rustc-workspace-wrapper", "include"}


def markers():
    # The private Linux bridge and runner can be packaged separately from
    # the presign executable. Their lab-only CLI switch survives renaming.
    values = {"PRIVATE_CLAUDE_HANDOFF_V1": b"--private-claude-handoff-v1"}
    for name, path in MARKER_SOURCES.items():
        pattern = rb'^static ' + name.encode() + rb': &\[u8\] = b"([A-Z0-9_-]{16,})";\r?$'
        found = re.findall(pattern, path.read_bytes(), re.MULTILINE)
        if len(found) != 1:
            raise ValueError(f"cannot establish TEST marker {name}")
        values[name] = found[0]
    return values


def stream_has_marker(source, signatures):
    keep = max(map(len, signatures)) - 1
    tail = b""
    while chunk := source.read(1024 * 1024):
        window = tail + chunk
        if any(signature in window for signature in signatures):
            return True
        tail = window[-keep:]
    return False


def has_marker(path, marker_name):
    with Path(path).open("rb") as source:
        return stream_has_marker(source, (markers()[marker_name],))


def reject_stream(source, label, signatures):
    if stream_has_marker(source, signatures):
        raise ValueError(f"TEST trust build refused: {label}")


def reject_binary_stream(source, label):
    reject_stream(source, label, tuple(markers().values()))
    source.seek(0)


def reject_tar(archive, path, signatures):
    for member in archive:
        if member.isdir():
            continue
        if not member.isreg():
            raise ValueError(f"unsupported release archive member: {member.name}")
        with archive.extractfile(member) as source:
            kind = {"root.json": "root", "manifest.json": "release"}.get(member.name)
            if path.suffix == ".tar" and kind is not None:
                metadata = source.read(256 * 1024 + 1)
                if len(metadata) > 256 * 1024:
                    raise ValueError("protected bundle metadata exceeds limit")
                release_metadata(json.loads(metadata), kind)
                source.seek(0)
            reject_stream(source, f"{path}:{member.name}", signatures)


def reject_paths(paths):
    signatures = tuple(markers().values()) + (b"mfa-setup-code-test",)
    for path in map(Path, paths):
        if not stat.S_ISREG(path.lstat().st_mode):
            raise ValueError(f"release input isn't a regular file: {path}")
        if path.name.lower().endswith((".tar", ".tar.gz", ".tgz")):
            with tarfile.open(path, "r:*") as archive:
                reject_tar(archive, path, signatures)
        elif path.name.lower().endswith(".zip"):
            with zipfile.ZipFile(path) as archive:
                for member in archive.infolist():
                    if member.is_dir():
                        continue
                    if stat.S_IFMT(member.external_attr >> 16) not in (0, stat.S_IFREG):
                        raise ValueError(f"unsupported release archive member: {member.filename}")
                    with archive.open(member) as source:
                        reject_stream(source, f"{path}:{member.filename}", signatures)
        else:
            with path.open("rb") as source:
                reject_stream(source, path, signatures)


def indirect_flags(text):
    return TEST_CFG in text or any(token.lstrip("'\"").startswith("@")
                                  for token in text.replace("\x1f", " ").split())


def unsafe_config(config):
    for key, value in config.items():
        if (key in COMPILER_SETTINGS or key in TEST_ENV or WRAPPER_ENV.fullmatch(key)
                or TEST_CFG in key):
            return True
        if isinstance(value, dict) and unsafe_config(value):
            return True
        if isinstance(value, (str, list)) and (key in {"rustflags", "rustdocflags"} or FLAG_ENV.fullmatch(key)):
            text = " ".join(value) if isinstance(value, list) and all(isinstance(item, str) for item in value) else value
            if not isinstance(text, str) or indirect_flags(text):
                return True
    return False


def check_environment(environment=None, cargo_dirs=None):
    environment = os.environ if environment is None else environment
    for key, value in environment.items():
        if key in TEST_ENV or WRAPPER_ENV.fullmatch(key) or (FLAG_ENV.fullmatch(key) and indirect_flags(value)):
            raise ValueError(f"unsupported compiler or TEST build setting: {key}")
    directories = {Path(environment.get("CARGO_HOME") or Path.home() / ".cargo")}
    for path in cargo_dirs if cargo_dirs is not None else (ROOT, Path.cwd()):
        path = Path(path).resolve()
        directories.update(parent / ".cargo" for parent in (path, *path.parents))
    for directory in directories:
        for name in ("config", "config.toml"):
            path = directory / name
            try:
                raw = path.read_text(encoding="utf-8")
            except FileNotFoundError:
                continue
            suspicious = indirect_flags(raw) or re.search(r"(?:\\u|\\U|\[\[include)", raw)
            if tomllib is not None:
                suspicious = suspicious or unsafe_config(tomllib.loads(raw))
            else:
                suspicious = suspicious or re.search(
                    r"(?im)^\s*[^#\n]*(?:rustc(?:[-_](?:workspace[-_])?wrapper)?|include|TEST_[A-Z_]+)[\"']?\s*=", raw)
            if suspicious:
                raise ValueError(f"unsupported compiler or TEST settings in {path}")


def release_metadata(document, kind):
    if not isinstance(document, dict):
        raise ValueError("invalid release metadata")
    if document.get("channel") == "test" or (kind in {"root", "bundle-authorization"} and document.get("schema_version") == 2):
        raise ValueError("TEST trust metadata refused")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-environment", action="store_true")
    parser.add_argument("paths", type=Path, nargs="*")
    args = parser.parse_args()
    if not args.check_environment and not args.paths:
        parser.error("an environment check or at least one input is required")
    try:
        if args.check_environment:
            check_environment()
        reject_paths(args.paths)
    except (OSError, ValueError, EOFError, tarfile.TarError, zipfile.BadZipFile) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
