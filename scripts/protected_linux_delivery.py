#!/usr/bin/env python3
"""Verify both private protected Linux candidates and freeze only public assets."""

import argparse
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import subprocess
import tempfile

from importlib.util import module_from_spec, spec_from_file_location


def sibling(name, filename):
    spec = spec_from_file_location(name, Path(__file__).with_name(filename))
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PACKAGE = sibling("linux_release_package", "package-linux-release.py")
SIGNER = sibling("isolation_release_signer", "sign-isolation-manifest.py")
PRESIGN = SIGNER.CLAUDE_EVIDENCE
ARCHITECTURES = ("x86_64", "aarch64")
JSON_LIMIT = 256 * 1024
EVIDENCE_LIMIT = 16 * 1024 * 1024
PRIVATE_EVIDENCE = (
    "claude-policy-readback.json", "claude-mcp-transcript.json", "postsign-acceptance.json",
    "bootstrap-verify.log", "service-readiness.log", "claude-shim.log",
    "claude-webchat.log", "entitlement-revoked.log",
)
CHECKS = ("bootstrap_verify", "service_readiness", "claude_shim", "claude_webchat", "entitlement_revoked")
ARTIFACTS = (set(PACKAGE.INSTALL_BINARIES.values()) | set(PACKAGE.PROTECTED_PROGRAMS.values())
             | {"duduclaw-egress-forwarder"}
             | {f"runtime-{name}" for name in PACKAGE.PROTECTED_RUNTIME_IDS})


def document(raw):
    value = json.loads(raw, object_pairs_hook=SIGNER.unique_object,
                       parse_float=SIGNER.reject_number, parse_constant=SIGNER.reject_number)
    if not isinstance(value, dict):
        raise ValueError("expected a JSON object")
    return value


def exact_keys(value, keys):
    if not isinstance(value, dict) or set(value) != set(keys):
        raise ValueError("unexpected or incomplete delivery inventory")
    return value


def public_names(arch, version):
    bootstrap = f"duduclaw-bootstrap-linux-{arch}"
    bundle = f"duduclaw-isolated-linux-{arch}-{version}.tar"
    return (bootstrap, f"{bootstrap}.sha256", bundle, f"{bundle}.sha256",
            f"{bundle}.minisig", f"{bundle}.authorization.json",
            f"{bundle}.authorization.json.signatures.json")

def sha_text(value):
    if not isinstance(value, str):
        raise ValueError("expected a SHA-256 digest")
    return PACKAGE.validate_pin(value)


def digest_bytes(value):
    if (not isinstance(value, list) or len(value) != 32
            or any(type(byte) is not int or not 0 <= byte <= 255 for byte in value)):
        raise ValueError("expected a binary SHA-256 digest")
    return sha_text(bytes(value).hex())


def load_review(raw, *, version, source_commit, root_pin):
    fields = ("schema_version", "version", "source_commit", "root_sha256", "verifier_sha256", "architectures")
    if PRESIGN.required(version):
        fields += ("claude_presign_review_sha256",)
    review = exact_keys(document(raw), fields)
    if (type(review["schema_version"]) is not int or review["schema_version"] != 1
            or review["version"] != version or review["source_commit"] != source_commit
            or review["root_sha256"] != root_pin):
        raise ValueError("approved review differs from the release version, source or root pin")
    sha_text(review["verifier_sha256"])
    if PRESIGN.required(version):
        sha_text(review["claude_presign_review_sha256"])
    rows = exact_keys(review["architectures"], ARCHITECTURES)
    for arch, row in rows.items():
        exact_keys(row, ("generation_sha256", "files"))
        sha_text(row["generation_sha256"])
        names = (*public_names(arch, version), *PRIVATE_EVIDENCE)
        for digest in exact_keys(row["files"], names).values():
            sha_text(digest)
    if rows["x86_64"]["generation_sha256"] == rows["aarch64"]["generation_sha256"]:
        raise ValueError("native architectures must have distinct signed manifest digests")
    return review


def file_limit(name):
    if name.endswith(".tar"):
        return PACKAGE.MAX_BUNDLE_BYTES
    if name.startswith("duduclaw-bootstrap-") and "." not in name:
        return PACKAGE.MAX_BINARY_BYTES - 1
    return PRESIGN.LIMITS.get(name, EVIDENCE_LIMIT if name in PRIVATE_EVIDENCE else JSON_LIMIT)


def freeze(source, destination, limit, digest, *, executable=False):
    """Hash the actual copied bytes. A pathname is never reused for verification."""
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(source, flags), "rb") as incoming:
        before = os.fstat(incoming.fileno())
        if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= limit
                or executable and not before.st_mode & 0o111):
            raise ValueError(f"invalid delivery file {source.name}")
        observed = hashlib.sha256()
        length = 0
        with (destination.open("xb") if destination is not None else nullcontext()) as outgoing:
            while chunk := incoming.read(1024 * 1024):
                length += len(chunk)
                if length > before.st_size:
                    raise ValueError(f"delivery file grew: {source.name}")
                if outgoing is not None:
                    outgoing.write(chunk)
                observed.update(chunk)
            after = os.fstat(incoming.fileno())
            if (length != before.st_size or observed.hexdigest() != digest
                    or before.st_mtime_ns != after.st_mtime_ns or before.st_ctime_ns != after.st_ctime_ns):
                raise ValueError(f"approved digest differs for {source.name}")
            if outgoing is not None:
                os.fchmod(outgoing.fileno(), 0o500 if executable else 0o400)
                outgoing.flush()
                os.fsync(outgoing.fileno())


def verify_bundle(verifier, arch, directory):
    result = subprocess.run([str(verifier), arch, str(directory)], check=True, capture_output=True,
                            env={"PATH": "/usr/bin:/bin", "LANG": "C"}, timeout=180)
    if result.stderr or len(result.stdout) > JSON_LIMIT:
        raise ValueError(f"{arch} delivery verifier returned unexpected output")
    return document(result.stdout)


def expected_digest_file(directory, name, digest):
    raw = PACKAGE.bounded_bytes(directory / f"{name}.sha256", 512)
    if raw != f"{digest}  {name}\n".encode("ascii"):
        raise ValueError(f"wrong published checksum for {name}")


def check_evidence(directory, arch, version, source_commit, root_pin, row, verified, *, presign=None):
    names = public_names(arch, version)
    bootstrap, bundle = names[0], names[2]
    files = row["files"]
    generation = row["generation_sha256"]
    exact_keys(verified, ("schema_version", "arch", "version", "root_sha256", "bundle_sha256",
                          "generation_sha256", "artifacts", "claude_acceptance", "external_claude"))
    if (type(verified["schema_version"]) is not int or verified["schema_version"] != 1
            or verified["arch"] != arch or verified["version"] != version
            or verified["root_sha256"] != root_pin or verified["bundle_sha256"] != files[bundle]
            or verified["generation_sha256"] != generation):
        raise ValueError(f"{arch} signed verification differs from the approved delivery")
    digests = exact_keys(verified["artifacts"], ARTIFACTS)
    for digest in digests.values():
        sha_text(digest)
    expected_digest_file(directory, bootstrap, files[bootstrap])
    expected_digest_file(directory, bundle, files[bundle])

    acceptance = document(PACKAGE.bounded_bytes(directory / "postsign-acceptance.json", JSON_LIMIT))
    expected = {"schema_version": 1, "os": "linux", "native_arch": arch, "version": version,
                "source_commit": source_commit, "bootstrap_sha256": files[bootstrap], "bundle_sha256": files[bundle],
                "generation_sha256": generation, "checks": {check: "passed" for check in CHECKS}}
    if type(acceptance.get("schema_version")) is not int or acceptance != expected:
        raise ValueError(f"{arch} lacks successful native acceptance for these exact signed bytes")
    verification_log = PACKAGE.bounded_bytes(directory / "bootstrap-verify.log", 512)
    if verification_log != f"bundle sha256 {files[bundle]}\ngeneration sha256 {generation}\n".encode("ascii"):
        raise ValueError(f"{arch} native bootstrap readback differs")

    readback = document(PACKAGE.bounded_bytes(directory / PRESIGN.READBACK, JSON_LIMIT))
    legacy = ("arch", "policy_sha256", "trampoline_sha256", "acceptance", "external_claude")
    current = (*legacy, "capture_format", "forwarder_sha256")
    exact_keys(readback, current if PRESIGN.required(version) or set(readback) == set(current) else legacy)
    capture = readback["acceptance"]
    if (not isinstance(capture, dict) or capture != verified["claude_acceptance"]
            or capture.get("runtime") != {"kind": "claude"}
            or readback["arch"] != arch
            or readback["external_claude"] != verified["external_claude"]
            or digest_bytes(readback["policy_sha256"]) != digests["runtime-isolation-policy-v1"]
            or digest_bytes(readback["trampoline_sha256"]) != digests["duduclaw-run"]
            or digest_bytes(capture.get("bridge_digest")) != digests["duduclaw-mcp-bridge"]
            or digest_bytes(capture.get("transcript_digest")) != files["claude-mcp-transcript.json"]):
        raise ValueError(f"{arch} presign Claude evidence differs from the signed generation")
    descriptor = SIGNER.validate_external_claude(verified["external_claude"], arch,
                                                 capture.get("version"), capture.get("runtime_digest"))
    runtime_sha = digest_bytes(descriptor["sha256"])
    runtime_readback = f"registered Claude {descriptor['version']} {runtime_sha} generation {generation}".encode()
    readiness = PACKAGE.bounded_bytes(directory / "service-readiness.log", EVIDENCE_LIMIT)
    if readiness.splitlines().count(runtime_readback) != 1:
        raise ValueError(f"{arch} service readiness lacks the signed Claude registry readback")
    measured = None
    if PRESIGN.required(version):
        measured = PRESIGN.authorize(PRESIGN.read_directory(directory), presign, arch=arch, artifacts=digests,
            acceptance=capture, descriptor=descriptor, manifest_sha=generation)
    return descriptor, set(digests.values()) | {files[name] for name in names}, measured


def handoff(candidate_dir, review_path, review_sha256, verifier, version, source_commit, root_pin, output, *,
            check_only=False, presign_path=None, presign_sha256=None):
    SIGNER.RELEASE_GUARD.check_environment()
    PACKAGE.checked_protected_version(version)
    if re.fullmatch(r"[0-9a-f]{40}", source_commit) is None or source_commit == "0" * 40:
        raise ValueError("expected an explicit reviewed source commit")
    sha_text(root_pin)
    sha_text(review_sha256)
    # Keep the output under a caller-controlled parent. Verified files remain
    # private until the entire two-architecture check succeeds.
    parent = output.absolute().parent.resolve(strict=True)
    metadata = parent.stat()
    if metadata.st_uid != os.geteuid() or metadata.st_mode & 0o022 or not stat.S_ISDIR(metadata.st_mode):
        raise ValueError("output parent must be a private operator-controlled directory")
    output = parent / output.name
    if check_only:
        existing = output.lstat()
        if (not stat.S_ISDIR(existing.st_mode) or existing.st_uid != os.geteuid()
                or stat.S_IMODE(existing.st_mode) != 0o700):
            raise ValueError("delivery output must be the private handoff directory")
    elif os.path.lexists(output):
        raise ValueError("delivery output already exists")

    with tempfile.TemporaryDirectory(prefix=".protected-delivery-", dir=parent) as temporary:
        scratch = Path(temporary)
        review_file = scratch / "review.json"
        freeze(review_path, review_file, JSON_LIMIT, review_sha256)
        review = load_review(PACKAGE.bounded_bytes(review_file, JSON_LIMIT), version=version,
                             source_commit=source_commit, root_pin=root_pin)
        presign = None
        if PRESIGN.required(version):
            presign = PRESIGN.read_approval(presign_path, presign_sha256, version=version,
                source_commit=source_commit, root_pin=root_pin, channel="stable")
            if presign_sha256 != review["claude_presign_review_sha256"]:
                raise ValueError("final review differs from independent presign approval")
        verified_tool = scratch / PACKAGE.DELIVERY_VERIFIER
        freeze(verifier, verified_tool, PACKAGE.MAX_BINARY_BYTES - 1, review["verifier_sha256"], executable=True)
        SIGNER.RELEASE_GUARD.reject_paths([verified_tool])
        machine = platform.machine()
        if platform.system() != "Linux" or machine not in ARCHITECTURES:
            raise ValueError("the offline delivery verifier requires native Linux")
        PACKAGE.validate_native_elf(verified_tool, machine)

        publish = scratch / "publish"
        publish.mkdir(mode=0o700)
        sums = []
        descriptors = []
        measurements = []
        delivery_digests = set()
        for arch in ARCHITECTURES:
            row = review["architectures"][arch]
            source = candidate_dir / f"protected-linux-{arch}"
            frozen = scratch / arch
            frozen.mkdir(mode=0o700)
            names = public_names(arch, version)
            for name, digest in row["files"].items():
                freeze(source / name, frozen / name, file_limit(name), digest, executable=name == names[0])
            PACKAGE.validate_native_elf(frozen / names[0], arch)
            SIGNER.RELEASE_GUARD.reject_paths(frozen / name for name in names)
            verified = verify_bundle(verified_tool, arch, frozen)
            descriptor, verified_digests, measured = check_evidence(frozen, arch, version, source_commit, root_pin,
                row, verified, presign=presign)
            descriptors.append(descriptor)
            if measured is not None:
                measurements.append(measured)
            delivery_digests.update(verified_digests)
            for name in names:
                (frozen / name).rename(publish / name)
                sums.append(f"{row['files'][name]}  {name}\n")
        if len({descriptor["version"] for descriptor in descriptors}) != 1:
            raise ValueError("protected architectures require the same approved Claude version")
        if PRESIGN.required(version):
            PRESIGN.require_distinct_runs(measurements)
        vendor_digests = {digest_bytes(descriptor["sha256"]) for descriptor in descriptors}
        if len(vendor_digests) != len(ARCHITECTURES) or vendor_digests & delivery_digests:
            raise ValueError("third-party Claude bytes are forbidden in protected delivery")

        if check_only:
            wanted = {"SHA256SUMS"}
            for arch in ARCHITECTURES:
                names = public_names(arch, version)
                wanted.update(names)
                for name in names:
                    freeze(output / name, None, file_limit(name),
                           review["architectures"][arch]["files"][name], executable=name == names[0])
            if {entry.name for entry in output.iterdir()} != wanted:
                raise ValueError("handoff directory contains unexpected files")
            if PACKAGE.bounded_bytes(output / "SHA256SUMS", 8192) != "".join(sums).encode("ascii"):
                raise ValueError("handoff checksum inventory changed")
            return output

        # Re-read the exact bytes designated for publication. The resulting
        # directory contains only the approved customer assets and checksums.
        for line in sums:
            digest, name = line.rstrip("\n").split("  ", 1)
            if PACKAGE.sha256(publish / name) != digest:
                raise ValueError(f"delivery changed before handoff: {name}")
        with (publish / "SHA256SUMS").open("x", encoding="ascii") as stream:
            stream.writelines(sums)
            stream.flush()
            os.fchmod(stream.fileno(), 0o400)
            os.fsync(stream.fileno())
        publish.rename(output)
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidates", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--root-pin", required=True)
    parser.add_argument("--review", type=Path, required=True)
    parser.add_argument("--review-sha256", required=True, help="approved review digest from the release owner")
    parser.add_argument("--claude-presign-review", type=Path)
    parser.add_argument("--claude-presign-review-sha256", help="independently approved presign review digest")
    parser.add_argument("--verifier", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--check-only", action="store_true", help="recheck the existing handoff directory")
    args = parser.parse_args()
    try:
        output = handoff(args.candidates, args.review, args.review_sha256, args.verifier,
                         args.version, args.source_commit, args.root_pin, args.output_dir, check_only=args.check_only,
                         presign_path=args.claude_presign_review, presign_sha256=args.claude_presign_review_sha256)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Protected delivery refused: {error}\n")
    print(f"Verified protected Linux handoff: {output}")


if __name__ == "__main__":
    main()
