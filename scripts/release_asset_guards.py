#!/usr/bin/env python3
"""Verify exact release archive bytes and digest handoffs before publication."""
import argparse
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[1]
TAG = "v1.88.0"
ARCHIVES = (
    "duduclaw-darwin-arm64.tar.gz", "duduclaw-darwin-arm64.app.zip",
    "duduclaw-darwin-x64.tar.gz", "duduclaw-darwin-x64.app.zip",
    "duduclaw-linux-x64.tar.gz", "duduclaw-linux-arm64.tar.gz", "duduclaw-windows-x64.zip",
)
CONTAINER_ARCHES = ("amd64", "arm64")


def sibling(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


GUARD = sibling("release_test_guard", "refuse-test-license-build.py")
VERSION = sibling("release_version_guard", "verify_release_marker.py")


def guarded_tag(tag):
    if not tag.startswith("v") or not VERSION.plain_version(tag[1:]):
        raise ValueError("invalid release tag")
    version = tuple(map(int, tag[1:].split(".")))
    return tag if version >= (1, 88, 0) else ""


def regular(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f"expected a regular release file: {path}")
    return path


def bounded(path, limit=65536):
    with regular(path).open("rb") as source:
        data = source.read(limit + 1)
    if not data or len(data) > limit:
        raise ValueError(f"invalid release sidecar size: {path.name}")
    return data


def digest(source):
    value = hashlib.sha256()
    while chunk := source.read(1024 * 1024):
        value.update(chunk)
    return value.hexdigest()


def verify_archive(archive, *, tag=TAG):
    if archive.name not in ARCHIVES:
        raise ValueError(f"unexpected release archive: {archive.name}")
    with regular(archive).open("rb") as source:
        expected = f"{digest(source)}  {archive.name}\n".encode("ascii")
    checksum = archive.with_name(archive.name + ".sha256")
    # Existing shasum output is LF; Windows uses CRLF.
    if bounded(checksum, 512).replace(b"\r\n", b"\n") != expected:
        raise ValueError(f"checksum does not identify the exact archive: {archive.name}")
    GUARD.reject_paths([archive])
    VERSION.verify_archive(archive, tag[1:])
    if archive.name.startswith("duduclaw-linux-") and tuple(map(int, tag[1:].split("."))) >= (1, 89, 0):
        sibling("linux_vendor_notices", "linux_vendor_notices.py").verify_archive(archive)


def official_public_key():
    source = (ROOT / "crates/duduclaw-isolation/src/update.rs").read_text()
    keys = re.findall(r'^pub const LEGACY_RELEASE_MINISIGN_KEY: &str = "([A-Za-z0-9+/=]+)";$', source, re.MULTILINE)
    if len(keys) != 1:
        raise ValueError("missing independent production minisign public key")
    return keys[0]


def verify_minisign(archive, *, tag=TAG):
    path = archive.with_name(archive.name + ".minisig")
    lines = bounded(path).splitlines()
    comment = f"trusted comment: duduclaw {tag} {archive.name}".encode()
    # Minisign 2 produces three lines; legacy signatures have four.
    # The verifier, below, still authenticates the exact trusted comment.
    if len(lines) not in (3, 4) or lines[2] != comment:
        raise ValueError(f"wrong signed minisign identity: {archive.name}")
    subprocess.run(["minisign", "-V", "-q", "-m", str(archive), "-x", str(path),
                    "-P", official_public_key()], check=True)


def verify_set(directory, *, minisign=False, tag=TAG):
    sidecars = (".sha256", ".sig", ".pem", ".minisig") if minisign else (".sha256", ".sig", ".pem")
    expected = {name + suffix for name in ARCHIVES for suffix in ("", *sidecars)}
    if {path.name for path in directory.iterdir()} != expected:
        raise ValueError(f"incomplete or unexpected {tag} release inventory")
    for name in ARCHIVES:
        archive = directory / name
        verify_archive(archive, tag=tag)
        for suffix in sidecars:
            bounded(directory / (name + suffix))
        if minisign:
            verify_minisign(archive, tag=tag)


def verify_npm_pack(archive, directory):
    GUARD.reject_paths([archive])
    expected = {}
    for path in directory.rglob("*"):
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode):
            continue
        with regular(path).open("rb") as source:
            expected[f"package/{path.relative_to(directory).as_posix()}"] = (digest(source), mode & 0o111)
    with tarfile.open(archive, "r:gz") as package:
        for member in package:
            if member.isdir():
                continue
            checked = expected.pop(member.name, None)
            if checked is None or not member.isreg():
                raise ValueError(f"unexpected or duplicate npm member: {member.name}")
            checksum, executable = checked
            if (member.mode & executable) != executable:
                raise ValueError(f"npm payload is missing executable permissions: {member.name}")
            with package.extractfile(member) as source:
                if digest(source) != checksum:
                    raise ValueError(f"npm payload differs from verified staging: {member.name}")
    if expected:
        raise ValueError("npm tar is missing checked staging files")


def npm_registry_status(archive, response, status):
    observed = json.loads(bounded(response))
    if status != 0:
        if isinstance(observed, dict) and isinstance(observed.get("error"), dict) and observed["error"].get("code") == "E404":
            return "missing"
        raise ValueError("could not establish whether the npm version exists")
    with regular(archive).open("rb") as source:
        checksum = hashlib.sha512()
        while chunk := source.read(1024 * 1024):
            checksum.update(chunk)
    expected = "sha512-" + base64.b64encode(checksum.digest()).decode("ascii")
    if observed != expected:
        raise ValueError("existing npm version differs from the checked tarball")
    return "identical"


def image_digests(directory):
    if {path.name for path in directory.iterdir()} != set(CONTAINER_ARCHES):
        raise ValueError("both verified server image architectures are required")
    values = []
    for arch in CONTAINER_ARCHES:
        value = bounded(directory / arch, 72).decode("ascii")
        if re.fullmatch(r"sha256:[a-f0-9]{64}\n", value) is None:
            raise ValueError(f"invalid verified server image digest: {arch}")
        values.append(value.rstrip("\n"))
    if len(set(values)) != len(CONTAINER_ARCHES):
        raise ValueError("server image architectures cannot share a digest")
    return values


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("guarded-tag").add_argument("release_tag")
    commands.add_parser("archives").add_argument("paths", metavar="ARCHIVE", type=Path, nargs="+")
    inventory = commands.add_parser("inventory")
    inventory.add_argument("path", type=Path)
    inventory.add_argument("--minisign", action="store_true")
    pack = commands.add_parser("npm-pack")
    pack.add_argument("archive", type=Path)
    pack.add_argument("directory", type=Path)
    registry = commands.add_parser("npm-registry")
    registry.add_argument("archive", type=Path)
    registry.add_argument("response", type=Path)
    registry.add_argument("status", type=int)
    commands.add_parser("image-digests").add_argument("path", type=Path)
    args = parser.parse_args()
    tag = TAG
    try:
        if args.command == "guarded-tag":
            print(guarded_tag(args.release_tag))
            return
        tag = os.environ.get("DUDUCLAW_RELEASE_ASSET_TAG", TAG)
        if not guarded_tag(tag):
            raise ValueError("release tag predates exact asset validation")
        if args.command == "archives":
            for path in args.paths:
                verify_archive(path, tag=tag)
        elif args.command == "inventory":
            verify_set(args.path, minisign=args.minisign, tag=tag)
        elif args.command == "npm-pack":
            verify_npm_pack(args.archive, args.directory)
        elif args.command == "npm-registry":
            print(npm_registry_status(args.archive, args.response, args.status))
        else:
            print("\n".join(image_digests(args.path)))
    except (OSError, ValueError, EOFError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Release asset verification failed: {error}\n")


if __name__ == "__main__":
    main()
