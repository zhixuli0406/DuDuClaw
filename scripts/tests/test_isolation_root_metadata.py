"""Initial root public metadata and offline checks with disposable fixtures."""

import base64
import hashlib
import importlib.util
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/isolation-root-metadata.py"
SPEC = importlib.util.spec_from_file_location("isolation_root_metadata", SCRIPT)
META = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(META)
SK = b"sk-ssh-ed25519@openssh.com"
ED = b"ssh-ed25519"
NOW = 1_800_000_000
EXPIRY = 4_000_000_000


def ssh_string(raw):
    return struct.pack(">I", len(raw)) + raw


def public_line(algorithm, raw, role=None):
    blob = ssh_string(algorithm) + ssh_string(raw)
    if role is not None:
        blob += ssh_string(role.encode("ascii"))
    return algorithm + b" " + base64.b64encode(blob) + b" fixture-public\n"


def signature_fixture(key, *, namespace=META.SIGNER.NAMESPACES["root"], flags=5):
    """Create an inert envelope to exercise structure, with no cryptographic signature."""
    public = bytes(key["public_blob"])
    algorithm = next(wire for wire, name in META.ALGORITHMS.items() if name == key["algorithm"])
    signature = ssh_string(algorithm) + ssh_string(b"\xA5" * 64)
    if algorithm == SK:
        signature += bytes([flags]) + b"\0\0\0\1"
    envelope = b"SSHSIG\0\0\0\1" + b"".join(ssh_string(field) for field in
        (public, namespace.encode("ascii"), b"", b"sha512", signature))
    encoded = base64.b64encode(envelope).decode("ascii")
    body = "\n".join(encoded[index:index + 70] for index in range(0, len(encoded), 70))
    return f"-----BEGIN SSH SIGNATURE-----\n{body}\n-----END SSH SIGNATURE-----\n"


class InitialRootTests(unittest.TestCase):
    def setUp(self):
        self.root_lines = [public_line(SK, b"\x01" * 32, META.ROOT_APPLICATION),
                           public_line(ED, b"\x02" * 32), public_line(ED, b"\x03" * 32)]
        self.target_line = public_line(SK, b"\x04" * 32, META.TARGET_APPLICATION)
        self.roots = [META.parse_public_key(raw, META.ROOT_APPLICATION) for raw in self.root_lines]
        self.target = META.parse_public_key(self.target_line, META.TARGET_APPLICATION)
        self.document = META.build_root(self.roots, self.target, 1, EXPIRY, now=NOW)
        self.raw = META.SIGNER.canonical_bytes(self.document)
        self.pin = hashlib.sha256(self.raw).hexdigest()

    def test_exact_canonical_initial_root_metadata(self):
        self.assertEqual(META.check_root(self.raw, self.pin, now=NOW), self.document)
        self.assertEqual(self.document["root_keys"], self.roots)
        self.assertEqual(self.document["target_key"], self.target)
        self.assertEqual(self.document["root_threshold"], 2)
        self.assertEqual(self.document["version"], 1)
        self.assertEqual(self.document["root_keys"][0]["key_id"],
                         list(hashlib.sha256(bytes(self.roots[0]["public_blob"])).digest()))
        self.assertEqual(self.raw, META.SIGNER.canonical_bytes(json.loads(self.raw)))

    def test_synthetic_p256_roles_are_distinct_and_require_uv(self):
        fixtures = ROOT / "crates/duduclaw-updated/tests/fixtures"
        r1 = META.parse_public_key((fixtures / "synthetic-p256-root.pub").read_bytes(), META.ROOT_APPLICATION)
        target = META.parse_public_key((fixtures / "synthetic-p256-release.pub").read_bytes(), META.TARGET_APPLICATION)
        self.assertEqual(r1["algorithm"], "sk_ecdsa_sha2_nistp256")
        roots = [r1, *self.roots[1:]]
        doc = META.build_root(roots, target, 1, EXPIRY, now=NOW)
        self.assertEqual(doc["root_threshold"], 2)
        self.assertEqual(len(doc["root_keys"]), 3)
        blob = bytes(r1["public_blob"])
        sig = (fixtures / "synthetic-p256-root.sig").read_text()
        self.assertEqual(META.signature_signer(sig, {blob: r1["algorithm"]}), blob)
        raw = base64.b64decode("".join(sig.splitlines()[1:-1]))
        for flags in (0, 1, 4, 7, 0x85):
            data = raw[:-5] + bytes([flags]) + raw[-4:]
            enc = base64.b64encode(data).decode()
            changed = "\n".join([sig.splitlines()[0], *[enc[i:i+70] for i in range(0,len(enc),70)], sig.splitlines()[-1]])
            with self.assertRaisesRegex(ValueError, "presence"):
                META.signature_signer(changed, {blob: r1["algorithm"]})

    def test_p256_rejects_wrong_curve_role_and_duplicate_point(self):
        file = ROOT / "crates/duduclaw-updated/tests/fixtures/synthetic-p256-root.pub"
        key = META.parse_public_key(file.read_bytes(), META.ROOT_APPLICATION)
        fields = META.ssh_strings(bytes(key["public_blob"]), 4)
        with self.assertRaisesRegex(ValueError, "application"):
            META.parse_public_key(file.read_bytes(), META.TARGET_APPLICATION)
        def other(curve, point):
            data = b"".join(map(ssh_string, [META.SK_P256, curve, point, META.TARGET_APPLICATION.encode()]))
            return META.public_key(data, META.TARGET_APPLICATION, META.SK_P256)[0]
        duplicate = other(fields[1], fields[2])
        with self.assertRaisesRegex(ValueError, "distinct"):
            META.build_root([key, *self.roots[1:]], duplicate, 1, EXPIRY, now=NOW)
        for curve, point in ((b"nistp384", fields[2]), (fields[1], b"\x04" + bytes(64)),
                             (fields[1], b"\x02" + fields[2][1:33])):
            with self.assertRaises(ValueError):
                other(curve, point)

    def test_duplicate_root_and_reused_ed25519_point(self):
        with self.assertRaisesRegex(ValueError, "all be distinct"):
            META.build_root([*self.roots[:2], self.roots[1]], self.target, 1, EXPIRY, now=NOW)
        reused = META.parse_public_key(public_line(SK, b"\x01" * 32, META.TARGET_APPLICATION), META.TARGET_APPLICATION)
        with self.assertRaisesRegex(ValueError, "all be distinct"):
            META.build_root(self.roots, reused, 1, EXPIRY, now=NOW)

    def test_role_separation_and_hardware_roster(self):
        with self.assertRaisesRegex(ValueError, "application"):
            META.parse_public_key(self.root_lines[0], META.TARGET_APPLICATION)
        with self.assertRaisesRegex(ValueError, "application"):
            META.parse_public_key(self.target_line, META.ROOT_APPLICATION)
        with self.assertRaisesRegex(ValueError, "target role requires"):
            META.parse_public_key(self.root_lines[1], META.TARGET_APPLICATION)
        with self.assertRaisesRegex(ValueError, "at least one root key"):
            software = META.parse_public_key(public_line(ED, b"\x05" * 32), META.ROOT_APPLICATION)
            META.build_root([*self.roots[1:], software], self.target, 1, EXPIRY, now=NOW)

    def test_unsupported_key_trailing_bytes_and_multiple_lines(self):
        with self.assertRaisesRegex(ValueError, "unsupported"):
            META.parse_public_key(public_line(b"ssh-rsa", b"\x04" * 32), META.ROOT_APPLICATION)
        with self.assertRaisesRegex(ValueError, "unexpected SSH trailing bytes"):
            line = ED + b" " + base64.b64encode(bytes(self.roots[1]["public_blob"]) + b"extra")
            META.parse_public_key(line, META.ROOT_APPLICATION)
        with self.assertRaisesRegex(ValueError, "one ASCII"):
            META.parse_public_key(self.root_lines[0] + self.root_lines[1], META.ROOT_APPLICATION)

    def test_expiry_boundary_and_initial_version(self):
        with self.assertRaisesRegex(ValueError, "expired"):
            META.check_root(self.raw, self.pin, now=EXPIRY)
        with self.assertRaisesRegex(ValueError, "version must be 1"):
            META.build_root(self.roots, self.target, 2, EXPIRY, now=NOW)
        with self.assertRaisesRegex(ValueError, "invalid Unix expiry"):
            META.build_root(self.roots, self.target, 1, 2**64, now=NOW)

    def test_pin_and_canonical_bytes(self):
        for payload, pin in ((self.raw, "1" * 64), (self.raw + b"\n", self.pin)):
            with self.subTest(payload=payload[-1:]), self.assertRaisesRegex(ValueError, "approved pin"):
                META.check_root(payload, pin, now=NOW)
        changed = self.raw + b"\n"
        with self.assertRaisesRegex(ValueError, "canonical initial root"):
            META.check_root(changed, hashlib.sha256(changed).hexdigest(), now=NOW)
        wrong_id = self.roots[0] | {"key_id": [1] * 32}
        changed = META.SIGNER.canonical_bytes(self.document | {"root_keys": [wrong_id, *self.roots[1:]]})
        with self.assertRaisesRegex(ValueError, "differs from its SSH public blob"):
            META.check_root(changed, hashlib.sha256(changed).hexdigest(), now=NOW)

    def test_rejects_test_schema_and_noninitial_trust_state(self):
        for override, reason in (({"schema_version": 2}, "production root schema"),
                                 ({"root_threshold": 1}, "two-of-three"),
                                 ({"frozen": True}, "no freeze"),
                                 ({"revoked_key_ids": [[1] * 32]}, "no freeze")):
            raw = META.SIGNER.canonical_bytes(self.document | override)
            with self.subTest(override=override), self.assertRaisesRegex(ValueError, reason):
                META.check_root(raw, hashlib.sha256(raw).hexdigest(), now=NOW)

    def test_threshold_distinct_known_root_and_role_envelopes(self):
        one, two = (signature_fixture(key) for key in self.roots[:2])
        structures = (([one], "two distinct"), ([one, one], "duplicate root signer"),
                      ([one, signature_fixture(self.target)], "not a root role"),
                      ([one, signature_fixture(self.roots[1], namespace=META.SIGNER.NAMESPACES["release"])],
                       "production root SSHSIG"),
                      ([one, signature_fixture(self.roots[1], namespace="duduclaw-TEST-root-metadata-v1@dudustudio")],
                       "production root SSHSIG"),
                      ([signature_fixture(self.roots[0], flags=1), two], "presence and verification"))
        self.assertEqual(META.check_signature_structure(META.SIGNER.canonical_bytes([one, two]), self.document), 2)
        for envelopes, reason in structures:
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                META.check_signature_structure(META.SIGNER.canonical_bytes(envelopes), self.document)

    def test_prepare_cli_proposes_without_overwriting_or_approving(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            command = [sys.executable, str(SCRIPT), "prepare", "--version", "1", "--expires-at-unix", str(EXPIRY)]
            for index, public in enumerate(self.root_lines):
                path = directory / f"root{index}.pub"
                path.write_bytes(public)
                command.extend(["--root-key", str(path)])
            target = directory / "target.pub"
            target.write_bytes(self.target_line)
            output = directory / "root.unsigned.json"
            command.extend(["--target-key", str(target), "--output", str(output)])
            result = subprocess.run(command, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output.read_bytes(), self.raw)
            self.assertIn(b"UNAPPROVED", result.stdout)
            self.assertIn(self.pin.encode("ascii"), result.stdout)
            self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)

    def test_public_input_requires_bounded_unlinked_regular_file(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            original = base / "key.pub"
            link = base / "linked.pub"
            original.write_bytes(self.target_line)
            link.symlink_to(original)
            with self.assertRaises(OSError):
                META.read_public_file(link, META.MAX_PUBLIC_FILE_BYTES)
            with self.assertRaisesRegex(ValueError, "invalid public input"):
                META.read_public_file(original, 1)

    def test_software_fixture_root_signatures_with_real_openssh(self):
        # The SK public keys here are format-only. Only R2 and R3 fixture
        # software keys sign, and nothing claims to exercise a hardware device.
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            keys = [directory / role for role in ("r2", "r3")]
            roots = self.roots[:1]
            for key in keys:
                subprocess.run(["/usr/bin/ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
                roots.append(META.parse_public_key(Path(f"{key}.pub").read_bytes(), META.ROOT_APPLICATION))
            root = META.build_root(roots, self.target, 1, EXPIRY, now=NOW)
            template = directory / "root.unsigned.json"
            raw = META.SIGNER.canonical_bytes(root)
            template.write_bytes(raw)
            output = directory / "root.json"
            sign = subprocess.run([sys.executable, str(ROOT / "scripts/sign-isolation-manifest.py"), "--kind", "root",
                                   "--template", str(template), "--output", str(output),
                                   "--key", str(keys[0]), "--key", str(keys[1])], capture_output=True)
            self.assertEqual(sign.returncode, 0, sign.stderr)
            self.assertEqual(output.read_bytes(), raw)
            sidecar = Path(f"{output}.signatures.json")
            approved = hashlib.sha256(raw).hexdigest()
            check = [sys.executable, str(SCRIPT), "check-structure", "--root", str(output), "--signatures", str(sidecar)]
            self.assertNotEqual(subprocess.run(check, capture_output=True).returncode, 0)
            readback = subprocess.run([*check, "--approved-pin", approved], capture_output=True)
            self.assertEqual(readback.returncode, 0, readback.stderr)
            self.assertIn(b"STRUCTURE ONLY", readback.stdout)
            signatures = json.loads(sidecar.read_bytes())
            for key, armor in zip(keys, signatures):
                allowed = directory / "allowed"
                allowed.write_bytes(b"root-fixture " + Path(f"{key}.pub").read_bytes())
                detached = directory / "signature"
                detached.write_text(armor)
                verify = ["/usr/bin/ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "root-fixture",
                          "-n", META.SIGNER.NAMESPACES["root"], "-s", str(detached)]
                valid = subprocess.run(verify, input=raw, capture_output=True)
                self.assertEqual(valid.returncode, 0, valid.stderr)
                self.assertNotEqual(subprocess.run(verify, input=raw + b"\n", capture_output=True).returncode, 0)


if __name__ == "__main__":
    unittest.main()
