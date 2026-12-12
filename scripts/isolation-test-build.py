#!/usr/bin/env python3
"""Private native TEST build and signing kit for a disposable Linux VM."""
import argparse
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
import time
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]
PACKAGE_SPEC = importlib.util.spec_from_file_location("linux_package", ROOT / "scripts/package-linux-release.py")
PACKAGE = importlib.util.module_from_spec(PACKAGE_SPEC)
PACKAGE_SPEC.loader.exec_module(PACKAGE)
SIGNER = PACKAGE.load_signer()
ROOT_ROLES = ("root1", "root2", "root3")
TTL = 2 * 24 * 60 * 60


def run(args, *, environment=None, capture=False):
    return subprocess.run(args, cwd=ROOT, env=environment, check=True, capture_output=capture)


def tool(name):
    return shutil.which(name) or fail(f"{name} is required")


def fail(message):
    raise ValueError(message)


def workspace(directory, *, create=False):
    if os.geteuid() == 0 or directory.is_symlink():
        fail("the TEST kit is run unprivileged from a dedicated private directory")
    directory = directory.resolve()
    if directory.is_relative_to(ROOT):
        fail("keep TEST key material and build outputs outside the source tree")
    if create:
        directory.mkdir(mode=0o700)
    metadata = directory.stat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid() or stat.S_IMODE(metadata.st_mode) != 0o700:
        fail("expected an owner-only TEST directory")
    return directory


def write_new(path, data):
    with path.open("xb") as output:
        output.write(data)


def read_pin(work):
    root = (work / "TEST-root.json").read_bytes()
    pin = PACKAGE.validate_pin((work / "TEST-root.sha256").read_text().strip())
    if PACKAGE.sha256(work / "TEST-root.json") != pin or json.loads(root)["schema_version"] != 2:
        fail("the private TEST root pin does not match the TEST root")
    return pin


def test_target_dir(work):
    target_dir = work / "TEST-cargo-target"
    try:
        target_dir.mkdir(mode=0o700)
    except FileExistsError:
        pass
    metadata = target_dir.lstat()
    if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid()
            or stat.S_IMODE(metadata.st_mode) != 0o700):
        fail("the TEST build directory must be private and independent")
    for directory in (target_dir, *(target_dir / triple for triple in PACKAGE.TARGETS)):
        for path in (directory, directory / "debug", directory / "release"):
            try:
                metadata = path.lstat()
            except FileNotFoundError:
                continue
            if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or stat.S_IMODE(metadata.st_mode) & 0o022):
                fail("the TEST build directory must be private and independent")
    return target_dir


def test_env(work, *, trust=False):
    environment = {"PATH": os.environ["PATH"], "HOME": os.environ["HOME"], "LC_ALL": "C",
                   "CARGO_TARGET_DIR": str(test_target_dir(work)),
                   "RUSTFLAGS": "--cfg duduclaw_test_root"}
    for setting in ("CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"):
        if setting in os.environ:
            environment[setting] = os.environ[setting]
    if trust:
        public = (work / "TEST-license-issuer.pub").read_text().strip()
        minisign = (work / "TEST-minisign.pub").read_text().splitlines()[-1]
        if re.fullmatch(r"[0-9a-f]{64}", public) is None or len(base64.b64decode(minisign, validate=True)) != 42:
            fail("invalid public inputs in the TEST key set")
        environment.update(DUDUCLAW_BOOTSTRAP_TEST_ROOT_SHA256=read_pin(work),
                           DUDUCLAW_TEST_LICENSE_ISSUER_PUBKEY=public,
                           DUDUCLAW_BOOTSTRAP_TEST_MINISIGN_KEY=minisign)
    return environment


def signature(work, kind, role, data):
    key = work / f"TEST-{role}"
    namespace = SIGNER.NAMESPACES[kind].replace("duduclaw-", "duduclaw-TEST-", 1)
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        content = Path(temporary) / "TEST-canonical.json"
        content.write_bytes(data)
        run([tool("ssh-keygen"), "-Y", "sign", "-f", str(key), "-n", namespace, "-O", "hashalg=sha512", str(content)])
        return content.with_suffix(".json.sig").read_text(encoding="ascii")


def root_public(work, role):
    algorithm, encoded, *_ = (work / f"TEST-{role}.pub").read_text().split()
    if algorithm != "ssh-ed25519":
        fail("expected an independent disposable Ed25519 signing key")
    blob = base64.b64decode(encoded, validate=True)
    return {"algorithm": "ed25519", "application": None, "key_id": list(hashlib.sha256(blob).digest()),
            "public_blob": list(blob)}


def initialize(work, target):
    for role in (*ROOT_ROLES, "target"):
        run([tool("ssh-keygen"), "-q", "-t", "ed25519", "-N", "", "-f", str(work / f"TEST-{role}")])
    run([tool("minisign"), "-G", "-W", "-s", str(work / "TEST-minisign"), "-p", str(work / "TEST-minisign.pub")])
    root = {"schema_version": 2, "version": 1, "expires_at_unix": int(time.time()) + TTL, "root_threshold": 2,
            "root_keys": [root_public(work, role) for role in ROOT_ROLES], "target_key": root_public(work, "target"),
            "revoked_key_ids": [], "frozen": False}
    canonical = SIGNER.canonical_bytes(root)
    write_new(work / "TEST-root.json", canonical)
    write_new(work / "TEST-root.json.signatures.json", SIGNER.canonical_bytes(
        [signature(work, "root", role, canonical) for role in ROOT_ROLES[:2]]))
    write_new(work / "TEST-root.sha256", f"{hashlib.sha256(canonical).hexdigest()}\n".encode())
    run([tool("cargo"), "build", "--locked", "--offline", "--release", "--target", target,
         "-p", "duduclaw-license", "--features", "disposable-test-issuer", "--bin", "duduclaw-test-license"],
        environment=test_env(work))
    run([str(binaries(work, target) / "duduclaw-test-license"), "keygen", str(work)])


def binaries(work, target):
    return test_target_dir(work) / target / "release"


def build(work, target):
    # Build from a controlled environment and new target directory, never from
    # the normal release's prebuilt artifacts or production trust inputs.
    environment = test_env(work, trust=True)
    if target == "x86_64-unknown-linux-gnu":
        environment["RUSTFLAGS"] += " -C link-arg=-Wl,--version-script=scripts/linux/duduclaw-exports.map"
    run([*PACKAGE.build_command(target, tool("cargo"), protected=True), "--offline"], environment=environment)
    confirm_build(work, target, environment)


def confirm_build(work, target, environment):
    built = binaries(work, target)
    guard = SIGNER.RELEASE_GUARD
    for name in (PACKAGE.BOOTSTRAP, "duduclaw-updated", "duduclaw"):
        marker = "TEST_LICENSE_BUILD_MARKER" if name == "duduclaw" else "TEST_ISOLATION_BUILD_MARKER"
        if not guard.has_marker(built / name, marker):
            fail(f"missing TEST trust marker in {name}")
    checks = [(PACKAGE.BOOTSTRAP, "--print-root-pin", f"TEST {read_pin(work)}"),
              ("duduclaw", "print-license-issuer", f"TEST-LICENSE {environment['DUDUCLAW_TEST_LICENSE_ISSUER_PUBKEY']}")]
    for name, flag, expected in checks:
        result = run([str(built / name), flag], environment=environment, capture=True)
        if result.stdout != (expected + "\n").encode() or result.stderr:
            fail(f"compiled TEST identity differs for {name}")


def package(work, target, template, runtime, transcript, review, review_sha, source_commit, *, prepare_only=False):
    environment = test_env(work, trust=True)
    confirm_build(work, target, environment)
    built = binaries(work, target)
    expiry = json.loads((work / "TEST-root.json").read_text())["expires_at_unix"]
    args = SimpleNamespace(target=target, protected_root_pin=read_pin(work),
        protected_version=".".join(str(value) for value in PACKAGE.workspace_version().values()),
        manifest_template=template.resolve(), platform_artifacts_dir=None, policy_tool=built / PACKAGE.POLICY_TOOL,
        runtime_artifacts_dir=runtime.resolve(), claude_transcript=transcript.resolve(), signing_key=None,
        ssh_keygen=tool("ssh-keygen"), bootstrap_root=work / "TEST-root.json",
        bootstrap_root_signatures=work / "TEST-root.json.signatures.json",
        bundle_expires_at_unix=expiry, prepare_protected_target=True, signed_target_signatures=None,
        claude_presign_review=review, claude_presign_review_sha256=review_sha, source_commit=source_commit)
    guard = SIGNER.CLAUDE_EVIDENCE
    approval = None
    if guard.required(args.protected_version) and not prepare_only:
        approval = guard.read_approval(review, review_sha, version=args.protected_version, source_commit=source_commit,
                                       root_pin=args.protected_root_pin, channel="test")
    output = work / "TEST-output"
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        stage = Path(temporary)
        snapshot = stage / "binaries"
        snapshot.mkdir()
        for name in PACKAGE.BIN_PACKAGES:
            PACKAGE.stage_cargo_binary(built / name, snapshot / name)
        prepared = PACKAGE.protected_candidate(snapshot, args, stage / "prepare", private_test=True, cargo_binary_dir=built)
        prepared_manifest = prepared / "target-manifest.json"
        if prepare_only:
            destination = work / "TEST-prepared"
            destination.mkdir(mode=0o700, exist_ok=True)
            workspace(destination)
            if (destination / prepared.name).exists():
                fail("the TEST preparation already exists")
            prepared.rename(destination / prepared.name)
            return
        if approval is not None:
            manifest = guard.document(prepared_manifest.read_bytes())
            captured = guard.read_directory(prepared)
            policy = guard.document(guard.bounded(prepared / "target-artifacts" / SIGNER.FRESH_POLICY, 1024 * 1024))
            build = guard.document(guard.bounded(prepared / guard.BUILD, guard.OBSERVATION_LIMIT))
            SIGNER.authorize_claude_evidence(manifest, policy, captured, approval, tool_sha=build["policy_tool_sha256"])
        detached = stage / "TEST-target.signatures.json"
        write_new(detached, SIGNER.canonical_bytes([signature(work, "release", "target", prepared_manifest.read_bytes())]))
        args.manifest_template = prepared_manifest
        args.prepare_protected_target = False
        args.signed_target_signatures = detached
        candidate = PACKAGE.protected_candidate(snapshot, args, stage / "assembled", private_test=True, cargo_binary_dir=built)
        bundle, = candidate.glob("*-TEST.tar")
        authorization = Path(str(bundle) + ".authorization-template.json").read_bytes()
        write_new(Path(str(bundle) + ".authorization.json"), authorization)
        write_new(Path(str(bundle) + ".authorization.json.signatures.json"), SIGNER.canonical_bytes(
            [signature(work, "bundle-authorization", role, authorization) for role in ROOT_ROLES[:2]]))
        run([tool("minisign"), "-S", "-s", str(work / "TEST-minisign"), "-m", str(bundle),
             "-x", str(bundle) + ".minisig", "-t", f"duduclaw TEST v{args.protected_version} {bundle.name}"])
        output.mkdir(mode=0o700, exist_ok=True)
        workspace(output)
        if (output / candidate.name).exists():
            fail("the TEST candidate already exists")
        candidate.rename(output / candidate.name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--target", required=True, choices=PACKAGE.TARGETS)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init")
    commands.add_parser("build")
    commands.add_parser("license").add_argument("fingerprint")
    for operation in ("prepare", "package"):
        packer = commands.add_parser(operation)
        packer.add_argument("manifest_template", type=Path)
        packer.add_argument("private_measurement", type=Path)
        packer.add_argument("claude_transcript", type=Path)
        packer.add_argument("--source-commit")
        if operation == "package":
            packer.add_argument("--claude-presign-review", type=Path)
            packer.add_argument("--claude-presign-review-sha256")
    args = parser.parse_args()
    try:
        if os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
            fail("the TEST kit is for private operator work only")
        PACKAGE.native_arch(args.target)
        SIGNER.RELEASE_GUARD.check_environment()
        os.umask(0o077)
        work = workspace(args.work, create=args.command == "init")
        if args.command == "init":
            initialize(work, args.target)
        elif args.command == "build":
            build(work, args.target)
        elif args.command == "license":
            run([str(binaries(work, args.target) / "duduclaw-test-license"), "issue", str(work), args.fingerprint])
        else:
            package(work, args.target, args.manifest_template, args.private_measurement, args.claude_transcript,
                    getattr(args, "claude_presign_review", None), getattr(args, "claude_presign_review_sha256", None),
                    args.source_commit, prepare_only=args.command == "prepare")
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"TEST operation refused: {error}\n")


if __name__ == "__main__":
    main()
