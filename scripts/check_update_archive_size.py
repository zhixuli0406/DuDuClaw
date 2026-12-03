#!/usr/bin/env python3
"""Reject release archives that cannot be installed by legacy self-updaters."""

import argparse
from pathlib import Path
import sys
import tarfile
import zipfile

# <=1.79.2 rejects an extracted binary at >=200 MiB, even when the NEW
# updater has a larger limit. Keep this until upgrades from those versions
# are no longer supported (or require an explicit manual bridge upgrade).
LEGACY_BINARY_LIMIT = 209_715_200
BUDGET_WARN_BYTES = 180 * 1024 * 1024
BUDGET_FAIL_BYTES = 195 * 1024 * 1024
BINARY_NAMES = {"duduclaw", "duduclaw.exe", "duduclaw-pro", "duduclaw-pro.exe"}


# Load by path so these standalone scripts also work under importlib-based tests.
import importlib.util
_bundle_spec = importlib.util.spec_from_file_location(
    "macos_bundle_archive", Path(__file__).with_name("macos_bundle_archive.py"))
_bundle = importlib.util.module_from_spec(_bundle_spec)
_bundle_spec.loader.exec_module(_bundle)


def check_member(name: str, size: int, regular: bool, is_dir: bool = False) -> bool:
    # Validate every member, including files the updater would otherwise skip.
    parts = name.replace("\\", "/").split("/")
    if name.startswith(("/", "\\")) or ".." in parts or (
        len(name) >= 2 and name[0].isalpha() and name[1] == ":"
    ):
        raise ValueError(f"{name}: unsafe archive member path")
    # Zip directory entries carry a trailing slash; drop it before the basename test.
    while len(parts) > 1 and parts[-1] == "":
        parts.pop()
    if parts[-1] not in BINARY_NAMES:
        return False
    # Releases put binaries at the root; tar commonly prefixes them with './'.
    nested = "\\" in name or any(part != "." for part in parts[:-1])
    if nested and is_dir:
        # e.g. the bundled Python package directory python/duduclaw/ is not a binary.
        return False
    if nested:
        raise ValueError(f"{name}: update binary must be at archive root")
    if not regular:
        raise ValueError(f"{name}: update binary must be a regular file")
    if size >= LEGACY_BINARY_LIMIT:
        raise ValueError(
            f"{name}: {size:,} bytes must be < {LEGACY_BINARY_LIMIT:,} bytes "
            "for <=1.79.2 updaters; strip symbols or reduce the binary before release"
        )
    if size >= BUDGET_FAIL_BYTES:
        raise ValueError(f"{name}: {size:,} bytes reaches the 195 MiB release budget")
    if size >= BUDGET_WARN_BYTES:
        print(f"::warning::{name}: {size:,} bytes reaches the 180 MiB release budget")
    return True


def check_binary(path: Path) -> int:
    size = path.stat().st_size
    check_member(path.name, size, True)
    return size


def append_summary(path: Path, name: str, size: int) -> None:
    distance = LEGACY_BINARY_LIMIT - size
    status = "FAIL" if size >= BUDGET_FAIL_BYTES else "WARN" if size >= BUDGET_WARN_BYTES else "OK"
    with path.open("a", encoding="utf-8") as summary:
        summary.write(
            f"| {name} | {size} | {size / (1024 * 1024):.2f} | {distance} | {status} |\n"
        )


def check_archive(path: Path) -> None:
    found = False
    if path.name.endswith(".tar.gz"):
        with tarfile.open(path, "r:gz") as archive:
            for entry in archive:
                found = check_member(
                    entry.name, entry.size, entry.isfile(), entry.isdir()
                ) or found
            # tar stops at the end marker before gzip's trailer. Verify that too.
            while archive.fileobj.read(64 * 1024):
                pass
    elif path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            if path.name.endswith(".app.zip"):
                _bundle.bundle_executable(archive, path.name)
                return
            for entry in archive.infolist():
                mode = (entry.external_attr >> 16) & 0o170000
                regular = not entry.is_dir() and mode in (0, 0o100000)
                found = check_member(
                    entry.filename, entry.file_size, regular, entry.is_dir()
                ) or found
    else:
        raise ValueError(f"unsupported update archive: {path}")
    if not found:
        raise ValueError(f"{path}: no duduclaw update binary found")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", type=Path, nargs="*")
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--archive-name", help="label the --binary row as its package archive")
    parser.add_argument("--summary", type=Path)
    args = parser.parse_args()
    try:
        if not args.archives and not args.binary:
            parser.error("provide an archive or --binary")
        for path in args.archives:
            check_archive(path)
            if args.summary:
                members = []
                if path.name.endswith(".tar.gz"):
                    with tarfile.open(path, "r:gz") as archive:
                        members = [(entry.name, entry.size) for entry in archive
                                   if entry.isfile()]
                else:
                    with zipfile.ZipFile(path) as archive:
                        members = [(entry.filename, entry.file_size) for entry in archive.infolist()
                                   if not entry.is_dir()]
                for name, size in members:
                    normalized = name.replace("\\", "/")
                    if normalized.split("/")[-1] in BINARY_NAMES and (
                        "/" not in normalized or normalized.startswith("./") and normalized.count("/") == 1
                    ):
                        append_summary(args.summary, path.name, size)
                        break
        if args.binary:
            size = check_binary(args.binary)
            if args.summary:
                append_summary(args.summary, args.archive_name or args.binary.name, size)
    except (OSError, EOFError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
