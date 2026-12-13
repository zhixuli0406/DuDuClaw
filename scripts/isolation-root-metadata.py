#!/usr/bin/env python3
"""Prepare an unsigned production initial root, or check public material offline.

The structure check does not verify SSHSIG cryptography. Use the reviewed
duduclaw-verify-protected-delivery --verify-initial-root binary separately.
"""

import argparse
import base64
import binascii
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import struct
import time

ROOT_APPLICATION = "ssh:duduclaw-root"
TARGET_APPLICATION = "ssh:duduclaw-target"
SK_P256 = b"sk-ecdsa-sha2-nistp256@openssh.com"
ALGORITHMS = {b"ssh-ed25519": "ed25519", b"sk-ssh-ed25519@openssh.com": "sk_ed25519",
              SK_P256: "sk_ecdsa_sha2_nistp256"}
HARDWARE = frozenset(("sk_ed25519", ALGORITHMS[SK_P256]))
MAX_KEY_BLOB_BYTES = 4096
MAX_PUBLIC_FILE_BYTES = 16 * 1024
MAX_SIGNATURES_BYTES = 64 * 1024
MAX_SIGNATURE_BYTES = 16 * 1024

spec = importlib.util.spec_from_file_location("isolation_signer", Path(__file__).with_name("sign-isolation-manifest.py"))
SIGNER = importlib.util.module_from_spec(spec)
spec.loader.exec_module(SIGNER)


def read_public_file(path, limit):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        before = os.fstat(source.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= limit:
            raise ValueError("invalid public input file")
        raw = source.read(limit + 1)
        after = os.fstat(source.fileno())
        if len(raw) != before.st_size or (before.st_mtime_ns, before.st_ctime_ns) != (after.st_mtime_ns, after.st_ctime_ns):
            raise ValueError("public input changed while reading")
        return raw


def ssh_strings(blob, count):
    fields = []
    for _ in range(count):
        if len(blob) < 4:
            raise ValueError("truncated SSH field")
        (length,) = struct.unpack(">I", blob[:4])
        if length > len(blob) - 4:
            raise ValueError("truncated SSH field contents")
        fields.append(blob[4:4 + length])
        blob = blob[4 + length:]
    if blob:
        raise ValueError("unexpected SSH trailing bytes")
    return fields


def decode_base64(encoded):
    try:
        blob = base64.b64decode(encoded, validate=True)
    except (binascii.Error, ValueError) as error:
        raise ValueError("expected canonical SSH base64") from error
    if not blob or base64.b64encode(blob) != encoded:
        raise ValueError("expected canonical SSH base64")
    return blob


def public_key(blob, role, declared_algorithm):
    if not 0 < len(blob) <= MAX_KEY_BLOB_BYTES or declared_algorithm not in ALGORITHMS:
        raise ValueError("unsupported public key algorithm or size")
    hardware = ALGORITHMS[declared_algorithm] in HARDWARE
    p256 = declared_algorithm == SK_P256
    fields = ssh_strings(blob, 4 if p256 else 3 if hardware else 2)
    raw = fields[2] if p256 else fields[1]
    if fields[0] != declared_algorithm:
        raise ValueError("public key algorithm mismatch")
    if p256:
        if fields[1] != b"nistp256" or len(raw) != 65 or raw[0] != 4:
            raise ValueError("expected an uncompressed P-256 point")
        # SEC 2 secp256r1 has cofactor 1. Reject non-canonical or off-curve points.
        x, y = int.from_bytes(raw[1:33], "big"), int.from_bytes(raw[33:], "big")
        prime = (1 << 256) - (1 << 224) + (1 << 192) + (1 << 96) - 1
        b = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
        if x >= prime or y >= prime or (y*y - x*x*x + 3*x - b) % prime:
            raise ValueError("invalid P-256 public point")
    elif len(raw) != 32:
        raise ValueError("malformed Ed25519 public key blob or algorithm mismatch")
    if hardware and fields[-1] != role.encode("ascii"):
        raise ValueError(f"security-key application must be {role}")
    if not hardware and role != ROOT_APPLICATION:
        raise ValueError("the target role requires a hardware key")
    document = {"algorithm": ALGORITHMS[declared_algorithm], "application": role if hardware else None,
                "key_id": list(hashlib.sha256(blob).digest()), "public_blob": list(blob)}
    return document, raw


def parse_public_key(raw, role):
    line = raw.removesuffix(b"\n")
    if not line or any(byte < 32 and byte != 9 or byte >= 127 for byte in line):
        raise ValueError("public key file must contain one ASCII OpenSSH public-key line")
    parts = line.split(maxsplit=2)
    if len(parts) < 2:
        raise ValueError("expected an OpenSSH public key and base64 blob")
    return public_key(decode_base64(parts[1]), role, parts[0])[0]


def key_fields(value, role):
    if not isinstance(value, dict) or set(value) != {"algorithm", "application", "key_id", "public_blob"}:
        raise ValueError("invalid signing key metadata")
    wire = next((wire for wire, name in ALGORITHMS.items() if value["algorithm"] == name), None)
    blob = value["public_blob"]
    if not isinstance(blob, list) or not 0 < len(blob) <= MAX_KEY_BLOB_BYTES or any(
            type(byte) is not int or not 0 <= byte <= 255 for byte in blob):
        raise ValueError("invalid signing key blob")
    key, raw = public_key(bytes(blob), role, wire)
    if SIGNER.canonical_bytes(key) != SIGNER.canonical_bytes(value):
        raise ValueError("signing key metadata differs from its SSH public blob")
    return key, raw


def build_root(roots, target, version, expiry, *, now):
    if type(version) is not int or version != 1:
        raise ValueError("initial root metadata version must be 1")
    if type(expiry) is not int or not now < expiry < 2**64:
        raise ValueError("root metadata is expired or has an invalid Unix expiry")
    if not isinstance(roots, list) or len(roots) != 3:
        raise ValueError("exactly three root public keys are required")
    checked = [key_fields(value, ROOT_APPLICATION) for value in roots]
    target_key, target_raw = key_fields(target, TARGET_APPLICATION)
    if not any(key["algorithm"] in HARDWARE for key, _ in checked):
        raise ValueError("at least one root key must be hardware")
    if len({raw for _, raw in checked} | {target_raw}) != 4:
        raise ValueError("root and target public keys must all be distinct")
    return {"schema_version": 1, "version": version, "expires_at_unix": expiry, "root_threshold": 2,
            "root_keys": [key for key, _ in checked], "target_key": target_key, "revoked_key_ids": [], "frozen": False}


def document(raw):
    return json.loads(raw, object_pairs_hook=SIGNER.unique_object,
                      parse_float=SIGNER.reject_number, parse_constant=SIGNER.reject_number)


def check_root(raw, approved_pin, *, now):
    if not re.fullmatch(r"[0-9a-f]{64}", approved_pin) or approved_pin == "0" * 64:
        raise ValueError("expected independently approved lowercase root SHA-256")
    if hashlib.sha256(raw).hexdigest() != approved_pin:
        raise ValueError("root bytes differ from independently approved pin")
    root = document(raw)
    if not isinstance(root, dict) or type(root.get("schema_version")) is not int or root["schema_version"] != 1:
        raise ValueError("expected production root schema 1")
    required = {"schema_version", "version", "expires_at_unix", "root_threshold", "root_keys",
                "target_key", "revoked_key_ids", "frozen"}
    if set(root) != required:
        raise ValueError("unexpected or missing initial root metadata")
    expected = build_root(root["root_keys"], root["target_key"], root["version"], root["expires_at_unix"], now=now)
    if raw != SIGNER.canonical_bytes(expected):
        raise ValueError("expected exact canonical initial root with two-of-three threshold and no freeze or revocations")
    return expected


def signature_signer(armor, roots):
    if not isinstance(armor, str) or not armor.isascii() or len(armor) > MAX_SIGNATURE_BYTES:
        raise ValueError("invalid SSHSIG armor")
    lines = armor.removesuffix("\n").split("\n")
    if (len(lines) < 3 or lines[0] != "-----BEGIN SSH SIGNATURE-----"
            or lines[-1] != "-----END SSH SIGNATURE-----"
            or any(not 0 < len(line) <= 76 for line in lines[1:-1])):
        raise ValueError("invalid SSHSIG armor")
    envelope = decode_base64("".join(lines[1:-1]).encode("ascii"))
    if not envelope.startswith(b"SSHSIG\0\0\0\1"):
        raise ValueError("expected SSHSIG envelope version 1")
    blob, namespace, reserved, digest, signature = ssh_strings(envelope[10:], 5)
    if namespace != SIGNER.NAMESPACES["root"].encode("ascii") or reserved or digest != b"sha512":
        raise ValueError("expected production root SSHSIG namespace and sha512")
    if blob not in roots:
        raise ValueError("signature key is not a root role")
    algorithm = roots[blob]
    if algorithm in HARDWARE:
        if len(signature) < 5 or signature[-5] != 5:
            raise ValueError("security-key signature must carry both presence and verification flags")
        signature = signature[:-5]
    wire, value = ssh_strings(signature, 2)
    if ALGORITHMS.get(wire) != algorithm:
        raise ValueError("signature algorithm mismatch")
    if wire == SK_P256:
        order = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
        for component in ssh_strings(value, 2):
            if (not 1 <= len(component) <= 33 or component[0] >= 128
                    or (component[0] == 0 and (len(component) == 1 or component[1] < 128))
                    or not 0 < int.from_bytes(component, "big") < order):
                raise ValueError("invalid P-256 signature component")
    elif len(value) != 64:
        raise ValueError("invalid Ed25519 SSHSIG payload")
    return blob


def check_signature_structure(raw, root):
    signatures = document(raw)
    if not isinstance(signatures, list) or not 2 <= len(signatures) <= 3:
        raise ValueError("two distinct root signatures are required")
    roots = {bytes(key["public_blob"]): key["algorithm"] for key in root["root_keys"]}
    signers = {signature_signer(armor, roots) for armor in signatures}
    if len(signers) != len(signatures):
        raise ValueError("duplicate root signer")
    return len(signers)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    prepare = commands.add_parser("prepare", help="draft an unsigned production initial root")
    prepare.add_argument("--root-key", type=Path, action="append", required=True, help="three public files in reviewed order")
    prepare.add_argument("--target-key", type=Path, required=True, help="independent hardware target public key")
    prepare.add_argument("--version", type=int, required=True, choices=(1,), help="initial root metadata version")
    prepare.add_argument("--expires-at-unix", type=int, required=True)
    prepare.add_argument("--output", type=Path, required=True, help="new unsigned draft path")
    check = commands.add_parser("check-structure", help="compare an independent pin and inspect publicly signed material")
    check.add_argument("--root", type=Path, required=True)
    check.add_argument("--signatures", type=Path, required=True)
    check.add_argument("--approved-pin", required=True)
    args = parser.parse_args()
    now = int(time.time())
    try:
        if args.command == "prepare":
            roots = [parse_public_key(read_public_file(path, MAX_PUBLIC_FILE_BYTES), ROOT_APPLICATION)
                     for path in args.root_key]
            target = parse_public_key(read_public_file(args.target_key, MAX_PUBLIC_FILE_BYTES), TARGET_APPLICATION)
            payload = SIGNER.canonical_bytes(build_root(roots, target, args.version, args.expires_at_unix, now=now))
            with args.output.open("xb") as output:
                output.write(payload)
            print(f"UNAPPROVED initial root proposal SHA-256 {hashlib.sha256(payload).hexdigest()}")
        else:
            root = check_root(read_public_file(args.root, SIGNER.MAX_METADATA_BYTES), args.approved_pin, now=now)
            count = check_signature_structure(read_public_file(args.signatures, MAX_SIGNATURES_BYTES), root)
            print(f"STRUCTURE ONLY: approved pin matched; {count} distinct root signer envelopes.")
            print("Required next: compiled-pin Linux verifier --verify-initial-root for SSHSIG cryptography.")
    except (OSError, ValueError) as error:
        parser.exit(1, f"Initial root metadata refused: {error}\n")


if __name__ == "__main__":
    main()
