#!/usr/bin/env python3
"""Build/package the complete native Linux release; offline signing is optional.

The caller builds web/dist first. Without --signing-key this produces the normal
tarball and SHA-256 only. Offline operators may supply a reviewed F release
template and their external target key; no key is copied and CI cannot sign.
"""
import argparse
import errno
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TARGETS = {
    "x86_64-unknown-linux-gnu": ("x86_64", "duduclaw-linux-x64"),
    "aarch64-unknown-linux-gnu": ("aarch64", "duduclaw-linux-arm64"),
}
# Select explicit production bins; --bins would also select root-test fixtures.
BIN_PACKAGES = {
    "duduclaw": "duduclaw-cli",
    "duduclaw-spawnd": "duduclaw-spawnd",
    "duduclaw-run": "duduclaw-run",
    "duduclaw-egress": "duduclaw-egress",
    "duduclaw-updated": "duduclaw-updated",
    "duduclaw-parse-worker": "duduclaw-parse-worker",
    "duduclaw-import": "duduclaw-import",
    "duduclaw-migrate": "duduclaw-migration",
    "duduclaw-mcp-bridge": "duduclaw-mcp-boundary",
    "duduclaw-api-worker": "duduclaw-api-worker",
    "duduclaw-runtime-adapter": "duduclaw-api-worker",
}
INSTALL_BINARIES = {
    "gateway": "duduclaw", "spawnd": "duduclaw-spawnd",
    "trampoline": "duduclaw-run", "egress": "duduclaw-egress",
    "egress_forwarder": "duduclaw-egress", "mcp_bridge": "duduclaw-mcp-bridge",
    "parse_worker": "duduclaw-parse-worker", "importer": "duduclaw-import",
    "migration": "duduclaw-migrate", "update_slot": "duduclaw-updated",
}
REQUIRED_TARGETS = set(INSTALL_BINARIES)
# Fixed argv selects the launcher/forwarder entrypoint of these same ELFs.
ARCHIVE_ALIASES = {
    "duduclaw-egress-forwarder": "duduclaw-egress",
    "duduclaw-updated-launch": "duduclaw-updated",
}
# Kept below the generic updater's 768 MiB cap (duduclaw-gateway updater.rs).
MAX_BINARY_BYTES = 512 * 1024 * 1024
BOOTSTRAP = "duduclaw-bootstrap"
POLICY_TOOL = "duduclaw-isolation-policy"
DELIVERY_VERIFIER = "duduclaw-verify-protected-delivery"
ROOT_PIN_ENV = "DUDUCLAW_BOOTSTRAP_ROOT_SHA256"
PROTECTED_RUNTIME_IDS = {"isolation-policy-v1"}
POLICY_ENTRY = "runtime-isolation-policy-v1"
PROTECTED_PROGRAMS = {
    "trampoline_selftest": "duduclaw-run-selftest",
    "isolation_probe": "duduclaw-isolation-probe",
}
BUNDLE_METADATA = ("root.json", "root.json.signatures.json", "manifest.json", "manifest.json.signatures.json")
ELF_MACHINE = {"x86_64": 62, "aarch64": 183}
MAX_BUNDLE_BYTES = 2 * 1024 * 1024 * 1024


def load_signer():
    spec = importlib.util.spec_from_file_location("isolation_signer", ROOT / "scripts/sign-isolation-manifest.py")
    signer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(signer)
    return signer


def workspace_version():
    # Only this stable, literal workspace field is consumed; avoid requiring
    # Python 3.11's tomllib on supported Ubuntu 22.04 build hosts.
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"(?ms)^\[workspace\.package\][ \t]*\n(.*?)(?=^\[|\Z)", text)
    version = re.search(r'^version[ \t]*=[ \t]*"([0-9]+\.[0-9]+\.[0-9]+)"[ \t]*(?:#.*)?$',
                        section[1] if section else "", re.MULTILINE)
    if version is None:
        raise ValueError("workspace has no literal stable version")
    return dict(zip(("major", "minor", "patch"), map(int, version[1].split("."))))


def checked_protected_version(value):
    parts = workspace_version()
    expected = ".".join(str(parts[name]) for name in ("major", "minor", "patch"))
    if value != expected:
        raise ValueError("explicit protected version must match the release source workspace")
    return expected


def build_command(target, tool, protected=False):
    command = [tool, "build", "--locked", "--release", "--target", target,
               "--no-default-features", "--features",
               "duduclaw-gateway/dashboard,duduclaw-cli/dashboard,"
               "duduclaw-gateway/vendored-openssl,duduclaw-gateway/managed-webhook-keychain,"
               "duduclaw-parse-worker/engine,"
               "duduclaw-api-worker/native-tls"]
    for package in dict.fromkeys([*BIN_PACKAGES.values(), "duduclaw-gateway"]):
        command.extend(["-p", package])
    for name in BIN_PACKAGES:
        command.extend(["--bin", name])
    if protected:
        command.extend(["--features", "duduclaw-spawnd/policy-tool", "--bin", POLICY_TOOL,
                        "--bin", BOOTSTRAP, "--bin", DELIVERY_VERIFIER])
        command.extend(["-p", "duduclaw-isolation"])
        for program in PROTECTED_PROGRAMS.values():
            command.extend(["--bin", program])
    return command


def native_arch(target):
    arch = TARGETS[target][0]
    if platform.system() != "Linux" or platform.machine() != arch:
        raise ValueError(f"protected inputs require native Linux {arch}")
    return arch


def validate_pin(pin):
    if re.fullmatch(r"[0-9a-f]{64}", pin) is None or pin == "0" * 64:
        raise ValueError("expected an explicit production root SHA-256")
    return pin


def validate_native_elf(path, arch):
    validate_binary(path)
    with path.open("rb") as source:
        header = source.read(64)
    if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
            or int.from_bytes(header[16:18], "little") not in (2, 3)
            or int.from_bytes(header[18:20], "little") != ELF_MACHINE[arch]):
        raise ValueError(f"unexpected ELF architecture for {path.name}")


def bounded_bytes(path, limit):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(path, flags), "rb") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1 or not 0 < metadata.st_size <= limit:
            raise ValueError(f"invalid input file {path.name}")
        data = source.read(limit + 1)
        if len(data) != metadata.st_size:
            raise ValueError(f"input changed while reading {path.name}")
    return data


def release_binary_dir(target):
    directory = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    if not directory.is_absolute():
        directory = ROOT / directory
    return directory / target / "release"


def validate_binary(path):
    metadata = path.lstat()
    if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
            or not metadata.st_mode & 0o111):
        raise ValueError(f"expected executable regular file with one link: {path.name}")
    if not 0 < metadata.st_size < MAX_BINARY_BYTES:
        raise ValueError(
            f"binary {path.name} is {metadata.st_size} bytes; must be nonempty and "
            f"smaller than {MAX_BINARY_BYTES // (1024 * 1024)} MiB ({MAX_BINARY_BYTES} bytes)")


def stage_cargo_binary(source, destination):
    """Byte-copy a Cargo output into private staging, then validate the copy.

    Cargo hard-links target/<triple>/release/<bin> to release/deps/<bin>-<hash>,
    so the source legitimately has st_nlink == 2. The one-link rule is enforced
    on the private copy, which no other path can modify. Symlinks and non-regular
    files are still refused at the source (opened O_NOFOLLOW, no TOCTOU follow).
    """
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)
    try:
        descriptor = os.open(source, flags)
    except OSError as error:
        if error.errno in (errno.ELOOP, errno.EMLINK):
            raise ValueError(f"expected executable regular file with one link: {source.name}") from error
        raise
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or not metadata.st_mode & 0o111:
            raise ValueError(f"expected executable regular file with one link: {source.name}")
    except BaseException:
        os.close(descriptor)
        raise
    with os.fdopen(descriptor, "rb") as reader:
        with destination.open("xb") as writer:
            shutil.copyfileobj(reader, writer)
    destination.chmod(0o755)
    validate_binary(destination)


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def create_archive(binary_dir, python_dir, target, output_dir):
    spec = importlib.util.spec_from_file_location("linux_vendor_notices", ROOT / "scripts/linux_vendor_notices.py")
    notices = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(notices)
    vendor_notices = notices.source_notices()
    # Validate the whole set before creating any release output.
    for name in BIN_PACKAGES:
        validate_binary(binary_dir / name)
    archive = output_dir / (TARGETS[target][1] + ".tar.gz")
    checksum = Path(str(archive) + ".sha256")
    if archive.exists() or checksum.exists():
        raise ValueError("release output already exists")
    if not python_dir.is_dir():
        raise ValueError("Python SDK directory is missing")
    output_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="linux-release-", dir=output_dir) as temporary:
        stage = Path(temporary)
        for name in BIN_PACKAGES:
            shutil.copyfile(binary_dir / name, stage / name)
            (stage / name).chmod(0o755)
            validate_binary(stage / name)
        for name, source in ARCHIVE_ALIASES.items():
            shutil.copyfile(stage / source, stage / name)
            (stage / name).chmod(0o755)
        load_signer().RELEASE_GUARD.reject_paths(stage / name for name in (*BIN_PACKAGES, *ARCHIVE_ALIASES))
        staged_archive = stage / archive.name
        with tarfile.open(staged_archive, "w:gz", dereference=False) as bundle:
            for name in [*BIN_PACKAGES, *ARCHIVE_ALIASES]:
                bundle.add(stage / name, arcname=name)
            bundle.add(python_dir, arcname="python")
            notices.add_to_archive(bundle, vendor_notices)
        digest = sha256(staged_archive)
        # Exclusive creation avoids silently replacing a previously signed file.
        with archive.open("xb") as destination, staged_archive.open("rb") as source:
            shutil.copyfileobj(source, destination)
        with checksum.open("x", encoding="ascii") as destination:
            destination.write(f"{digest}  {archive.name}\n")
    return archive


def runtime_target(artifact):
    target = artifact.get("install_target", {})
    if target.get("kind") != "runtime_entry":
        raise ValueError("expected runtime entry")
    registry_id = target.get("registry_id")
    if (not isinstance(registry_id, str) or re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", registry_id) is None
            or registry_id in (".", "..") or set(target) != {"kind", "registry_id"}):
        raise ValueError("invalid runtime registry identifier")
    mode = 0o444 if registry_id == "isolation-policy-v1" else 0o755
    if artifact.get("mode") != mode:
        raise ValueError("invalid runtime artifact mode")
    return registry_id


def validate_targets(artifacts, protected=False):
    required_targets = REQUIRED_TARGETS | (set(PROTECTED_PROGRAMS) if protected else set())
    if not isinstance(artifacts, list) or not len(required_targets) <= len(artifacts) <= 128:
        raise ValueError("incomplete bootstrap component set")
    identities = set()
    required = set()
    for artifact in artifacts:
        kind = artifact.get("install_target", {}).get("kind")
        if kind == "runtime_entry":
            identity = (kind, runtime_target(artifact))
        elif kind in required_targets and artifact.get("mode") == 0o755:
            identity = (kind,)
            required.add(kind)
        else:
            raise ValueError("unknown release target or mode")
        if identity in identities:
            raise ValueError("duplicate release target")
        identities.add(identity)
    if required != required_targets:
        raise ValueError("incomplete bootstrap component set")


def runtime_source(artifact, binary_dir, runtime_dir):
    registry = runtime_target(artifact)
    builtin = {"api-worker-v1": "duduclaw-api-worker", "native-adapter-v1": "duduclaw-runtime-adapter"}
    if registry in builtin:
        return binary_dir / builtin[registry]
    if runtime_dir is None:
        raise ValueError("signed vendor/config artifacts require --runtime-artifacts-dir")
    return runtime_dir / ("runtime-" + registry)


def protected_targets(document):
    artifacts = document["artifacts"]
    validate_targets(artifacts, protected=True)
    runtimes = {runtime_target(artifact) for artifact in artifacts
                if artifact["install_target"]["kind"] == "runtime_entry"}
    if runtimes != PROTECTED_RUNTIME_IDS or document.get("migrations") != []:
        raise ValueError("fresh protected release permits only the signed policy runtime entry")
    for artifact in artifacts:
        kind = artifact["install_target"]["kind"]
        expected = ("runtime-" + runtime_target(artifact) if kind == "runtime_entry"
                    else (INSTALL_BINARIES | PROTECTED_PROGRAMS)[kind])
        if kind == "egress_forwarder":
            expected = "duduclaw-egress-forwarder"
        if artifact.get("id") != expected:
            raise ValueError("protected artifact name differs from its installed target")


def protected_inbox_tar(inbox, output_dir, target, pin, manifest, *, private_test=False, presign=None):
    arch = TARGETS[target][0]
    protected_targets(manifest)
    if manifest.get("arch") != arch or manifest.get("version") != workspace_version():
        raise ValueError("protected bundle manifest differs from the selected build")
    version = ".".join(str(manifest["version"][field]) for field in ("major", "minor", "patch"))
    lane = "-TEST" if private_test else ""
    destination = output_dir / f"duduclaw-isolated-linux-{arch}-{version}{lane}.tar"
    if sha256(inbox / "root.json") != pin:
        raise ValueError("bootstrap root differs from the independent production pin")
    if json.loads((inbox / "manifest.json").read_bytes()) != manifest:
        raise ValueError("protected inbox manifest differs from the reviewed inventory")
    members = {name: inbox / name for name in BUNDLE_METADATA}
    for artifact in manifest["artifacts"]:
        name = artifact["id"]
        path = inbox / "artifacts" / name
        if path.stat().st_size != artifact["size_bytes"] or list(bytes.fromhex(sha256(path))) != artifact["sha256"]:
            raise ValueError(f"protected bundle artifact changed: {name}")
        members[f"artifacts/{name}"] = path
    signer = load_signer()
    signer.validate_fresh_artifacts(manifest, inbox / "artifacts")
    if presign is not None and presign[1].review["root_sha256"] != pin:
        raise ValueError("protected bundle root differs from the approved review")
    verify_presign_inputs(signer, manifest, inbox / "artifacts", presign)
    if private_test:
        if manifest.get("channel") != "test" or json.loads((inbox / "root.json").read_bytes()).get("schema_version") != 2:
            raise ValueError("expected the private TEST root and manifest")
    else:
        signer.RELEASE_GUARD.release_metadata(manifest, "release")
        signer.RELEASE_GUARD.release_metadata(json.loads((inbox / "root.json").read_bytes()), "root")
        signer.RELEASE_GUARD.reject_paths(members.values())
    if sum(path.stat().st_size + 1024 for path in members.values()) + 10240 > MAX_BUNDLE_BYTES:
        raise ValueError("protected bundle exceeds the bootstrap size limit")
    with tarfile.open(destination, "x", format=tarfile.USTAR_FORMAT) as archive:
        for name, path in members.items():
            entry = tarfile.TarInfo(name)
            entry.size = path.stat().st_size
            entry.mode = 0o600
            with path.open("rb") as source:
                archive.addfile(entry, source)
    return destination


def write_authorization_template(bundle, manifest, root, expiry):
    if not manifest["created_at_unix"] < expiry <= min(manifest["expires_at_unix"], root["expires_at_unix"]):
        raise ValueError("bundle authorization expiry exceeds the reviewed trust or target validity")
    document = {
        "schema_version": root.get("schema_version", 1),
        "product": "duduclaw",
        "version": manifest["version"],
        "arch": manifest["arch"],
        "bundle_sha256": list(bytes.fromhex(sha256(bundle))),
        "bundle_size": bundle.stat().st_size,
        "expires_at_unix": expiry,
    }
    output = Path(f"{bundle}.authorization-template.json")
    with output.open("x", encoding="utf-8") as stream:
        json.dump(document, stream, sort_keys=True, separators=(",", ":"))
    return output


def protected_candidate(binary_dir, args, output_dir, *, private_test=False, cargo_binary_dir=None):
    arch = native_arch(args.target)
    pin = validate_pin(args.protected_root_pin)
    version = checked_protected_version(args.protected_version)
    signer = load_signer()
    guard = signer.CLAUDE_EVIDENCE
    modern = guard.required(version)
    approval = None
    channel = "test" if private_test else "stable"
    if modern:
        guard.digest(getattr(args, "source_commit", None), 40)
        if not args.prepare_protected_target:
            approval = guard.read_approval(
                getattr(args, "claude_presign_review", None), getattr(args, "claude_presign_review_sha256", None),
                version=version, source_commit=args.source_commit, channel=channel, root_pin=pin)
    if not private_test:
        signer.RELEASE_GUARD.check_environment()
        signer.RELEASE_GUARD.reject_paths(binary_dir / name for name in BIN_PACKAGES)
    lane = "-TEST" if private_test else ""
    destination = output_dir / f"protected-linux-{arch}{lane}"
    output_dir.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise ValueError("protected candidate output already exists")
    template = bounded_bytes(args.manifest_template, 256 * 1024)
    # Use the signer's strict JSON deserializer again when signing the identical frozen bytes.
    protected_targets(json.loads(template))
    with tempfile.TemporaryDirectory(prefix="protected-release-", dir=output_dir) as temporary:
        stage = Path(temporary)
        candidate = stage / "candidate"
        candidate.mkdir(mode=0o700)
        built = cargo_binary_dir if cargo_binary_dir is not None else release_binary_dir(args.target)
        bootstrap = candidate / f"duduclaw-bootstrap-linux-{arch}{lane}"
        stage_cargo_binary(built / BOOTSTRAP, bootstrap)
        validate_native_elf(bootstrap, arch)
        if not private_test:
            signer.RELEASE_GUARD.reject_paths([bootstrap])
        pin_kind = "TEST" if private_test else "PRODUCTION"
        for flag, expected in (("--print-root-pin", f"{pin_kind} {pin}"), ("--version", f"{BOOTSTRAP} {version}")):
            probe = subprocess.run([str(bootstrap.resolve()), flag], check=True, text=True,
                                   capture_output=True, timeout=10, env={"PATH": "/usr/bin:/bin", "LANG": "C"})
            if probe.stdout != expected + "\n" or probe.stderr:
                raise ValueError("compiled production bootstrap pin or version differs")
        runtime_inputs = stage / "private-measurement"
        runtime_inputs.mkdir()
        for name in PROTECTED_PROGRAMS.values():
            executable = binary_dir / name
            source = args.platform_artifacts_dir or built
            stage_cargo_binary(source / name, executable)
            validate_native_elf(executable, arch)
            if args.platform_artifacts_dir is not None and sha256(executable) != sha256(built / name):
                raise ValueError("reviewed platform archive input must match its DuDuClaw build")
        for name in ("duduclaw-mcp-bridge", "duduclaw-egress-forwarder"):
            shutil.copy2(binary_dir / ARCHIVE_ALIASES.get(name, name), runtime_inputs / name)
        vendor = runtime_inputs / "runtime-vendor-claude"
        stage_cargo_binary(args.runtime_artifacts_dir / vendor.name, vendor)
        policy = runtime_inputs / POLICY_ENTRY
        policy.write_bytes(bounded_bytes(args.runtime_artifacts_dir / policy.name, 1024 * 1024))
        document = json.loads(policy.read_bytes())
        load_signer().validate_policy_document(document, fresh_arch=arch)
        descriptor = document["external_claude"]
        validate_native_elf(vendor, arch)
        if (vendor.stat().st_size != descriptor["size_bytes"]
                or list(bytes.fromhex(sha256(vendor))) != descriptor["sha256"]):
            raise ValueError("private Claude ELF differs from the signed descriptor")
        if list(bytes.fromhex(sha256(bootstrap))) == descriptor["sha256"]:
            raise ValueError("third-party Claude bytes are forbidden as a bootstrap")
        transcript = stage / "claude-mcp-transcript"
        transcript.write_bytes(bounded_bytes(args.claude_transcript, 16 * 1024 * 1024))
        for name in INSTALL_BINARIES.values():
            validate_native_elf(binary_dir / name, arch)
        tool = stage / POLICY_TOOL
        stage_cargo_binary(args.policy_tool, tool)
        validate_native_elf(tool, arch)
        if not private_test:
            signer.RELEASE_GUARD.reject_paths([tool])
        probe = subprocess.run(
            [str(tool.resolve()), "verify", str(policy), str(runtime_inputs), str(transcript),
             str(binary_dir / "duduclaw-run")],
            check=True, capture_output=True, timeout=30, env={"PATH": "/usr/bin:/bin", "LANG": "C"},
        )
        if len(probe.stdout) > 64 * 1024 or probe.stderr:
            raise ValueError("unexpected native policy readback")
        evidence = json.loads(probe.stdout)
        runtime = document["runtimes"][0]
        if (evidence.get("arch") != arch
                or evidence.get("policy_sha256") != list(bytes.fromhex(sha256(policy)))
                or evidence.get("trampoline_sha256") != list(bytes.fromhex(sha256(binary_dir / "duduclaw-run")))
                or evidence.get("acceptance") != runtime["mcp_acceptance"]
                or evidence.get("external_claude") != descriptor):
            raise ValueError("native policy readback differs from the candidate bytes")
        presign = None
        if modern:
            files = {guard.TRANSCRIPT: transcript.read_bytes(), guard.READBACK: probe.stdout}
            tool_sha = sha256(tool)
            guard.require(evidence.get("capture_format") == guard.capture_format(runtime["mcp_acceptance"]),
                          "v1.88.0 requires private same-run capture")
            if approval is not None:
                presign = (files, approval, tool_sha)
        root = stage / "root.json"
        root.write_bytes(bounded_bytes(args.bootstrap_root, 256 * 1024))
        if sha256(root) != pin:
            raise ValueError("bootstrap root differs from the independent production pin")
        signatures = stage / "root.json.signatures.json"
        signatures_raw = bounded_bytes(args.bootstrap_root_signatures, 64 * 1024)
        signatures.write_bytes(signatures_raw)
        root_document = json.loads(root.read_bytes())
        if root_document.get("schema_version") != (2 if private_test else 1):
            raise ValueError("root metadata does not match the release trust lane")
        root_signatures = json.loads(signatures_raw)
        if not isinstance(root_signatures, list) or not 2 <= len(root_signatures) <= 6 or any(
                not isinstance(armor, str) or not armor for armor in root_signatures):
            raise ValueError("expected offline root threshold signatures")
        metadata = json.loads(template)
        if not metadata["created_at_unix"] < args.bundle_expires_at_unix <= min(
                metadata["expires_at_unix"], root_document["expires_at_unix"]):
            raise ValueError("bundle authorization expiry exceeds the reviewed trust or target validity")
        frozen_template = stage / "template.json"
        frozen_template.write_bytes(template)
        (candidate / "claude-policy-readback.json").write_bytes(probe.stdout)
        shutil.copyfile(transcript, candidate / "claude-mcp-transcript.json")
        if modern and args.prepare_protected_target:
            (candidate / guard.BUILD).write_bytes(guard.canonical(
                {"domain": guard.BUILD_DOMAIN, "arch": arch, "version": version, "channel": channel,
                 "source_commit": args.source_commit, "root_sha256": pin, "policy_tool_sha256": tool_sha}))
        delivery_inputs = stage / "delivery-inputs"
        delivery_inputs.mkdir()
        shutil.copyfile(policy, delivery_inputs / POLICY_ENTRY)
        sign_release(binary_dir, args.target, candidate, frozen_template, args.signing_key, args.ssh_keygen,
                     delivery_inputs, protected=True, prepare=args.prepare_protected_target,
                     detached=args.signed_target_signatures, private_test=private_test, presign=presign)
        if args.prepare_protected_target:
            if modern:
                bootstrap.unlink()
            candidate.rename(destination)
            print(f"Private target preparation only: {destination}")
            return destination
        inbox = create_bootstrap_inbox(args.target, candidate, root, signatures, protected=True, private_test=private_test)
        manifest = json.loads((inbox / "manifest.json").read_bytes())
        protected_targets(manifest)
        bundle = protected_inbox_tar(inbox, candidate, args.target, pin, manifest, private_test=private_test, presign=presign)
        write_authorization_template(bundle, manifest, root_document, args.bundle_expires_at_unix)
        (candidate / f"{bootstrap.name}.sha256").write_text(f"{sha256(bootstrap)}  {bootstrap.name}\n", encoding="ascii")
        (candidate / f"{bundle.name}.sha256").write_text(f"{sha256(bundle)}  {bundle.name}\n", encoding="ascii")
        candidate.rename(destination)
    print(f"Protected candidate {destination} needs offline bundle authorization and native acceptance.")
    return destination


def verify_presign_inputs(signer, document, raw_artifacts, presign):
    if signer.CLAUDE_EVIDENCE.required(document["version"]):
        policy = signer.CLAUDE_EVIDENCE.document(bounded_bytes(raw_artifacts / POLICY_ENTRY, 1024 * 1024))
        files, approval, tool_sha = presign or (None, None, None)
        signer.authorize_claude_evidence(document, policy, files, approval, tool_sha=tool_sha)


def sign_release(binary_dir, target, output_dir, template, key, ssh_keygen, runtime_dir=None, *,
                 protected=False, prepare=False, detached=None, private_test=False, presign=None):
    if private_test and (not protected or key is not None or not (prepare or detached is not None)):
        raise ValueError("TEST inputs must use private detached signing")
    if (prepare or detached is not None) and (not protected or key is not None or (prepare and detached is not None)):
        raise ValueError("private preparation and detached signing inputs are exclusive protected modes")
    if key is None and not prepare and detached is None:
        if template is not None:
            raise ValueError("--manifest-template requires an offline --signing-key")
        print("SKIP protected release manifest: offline target signing key not supplied; "
              "archive signing remains unchanged. Protected updates require separately signed metadata.")
        return []
    if key is not None and (os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS")):
        raise ValueError("offline isolation signing keys must never be used in CI")
    if template is None:
        raise ValueError("--signing-key requires a reviewed --manifest-template")
    signer = load_signer()
    raw = template.read_bytes()
    if len(raw) > signer.MAX_METADATA_BYTES:
        raise ValueError("release template exceeds metadata limit")
    document = json.loads(raw, object_pairs_hook=signer.unique_object,
                          parse_float=signer.reject_number, parse_constant=signer.reject_number)
    arch = TARGETS[target][0]
    if document.get("arch") != arch or document.get("os") != "linux":
        raise ValueError("release template architecture/OS does not match build target")
    expected_version = workspace_version()
    if (document.get("version") != expected_version or document.get("product") != "duduclaw"
            or document.get("schema_version") != 1 or document.get("channel") != ("test" if private_test else "stable")):
        raise ValueError("release template must match this workspace version/product/schema/channel")
    artifacts = document.get("artifacts", [])
    if protected:
        protected_targets(document)
    else:
        validate_targets(artifacts)
    prefix = f"isolated-linux-{arch}-"
    output_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="isolation-release-", dir=output_dir) as temporary:
        stage = Path(temporary)
        raw_artifacts = stage / "artifacts"
        raw_artifacts.mkdir()
        for artifact in artifacts:
            name = artifact.get("id")
            # Reuse the signer's identifier rule before using an ID as a path.
            if (not isinstance(name, str) or signer.re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", name) is None
                    or name in (".", "..")):
                raise ValueError("invalid release artifact ID/mode")
            kind = artifact["install_target"]["kind"]
            source = (runtime_source(artifact, binary_dir, runtime_dir) if kind == "runtime_entry"
                      else binary_dir / (INSTALL_BINARIES | PROTECTED_PROGRAMS)[kind])
            if artifact["mode"] == 0o755:
                validate_binary(source)
            else:
                metadata = source.lstat()
                if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
                        or not 0 < metadata.st_size <= 1024 * 1024):
                    raise ValueError("invalid signed runtime policy file")
                # Shape-check the policy (v2 domain/version, helper launcher
                # bindings) before its digest is bound; spawnd re-checks all of it.
                policy_document = json.loads(source.read_bytes(),
                    object_pairs_hook=signer.unique_object, parse_float=signer.reject_number,
                    parse_constant=signer.reject_number)
                signer.validate_policy_document(policy_document, fresh_arch=arch if protected else None)
                if not protected and "external_claude" in policy_document:
                    raise ValueError("external Claude policy requires fresh protected packaging")
            # The signer rechecks immutable staged bytes, hashes and sizes. No
            # acceptance or policy is inferred from the local build outputs.
            shutil.copyfile(source, raw_artifacts / name)
        manifest_name = prefix + "manifest.json"
        names = [manifest_name, manifest_name + ".signatures.json"] + [prefix + a["id"] for a in artifacts]
        if len(set(names)) != len(names) or any((output_dir / name).exists() for name in names):
            raise ValueError("isolation release output already exists or collides")
        if protected or prepare or detached is not None:
            signer.bind_artifacts(document, raw_artifacts, private_test=private_test)
            if protected:
                signer.validate_fresh_artifacts(document, raw_artifacts)
                if not prepare:
                    verify_presign_inputs(signer, document, raw_artifacts, presign)
        if prepare or detached is not None:
            payload = signer.canonical_bytes(document)
            if len(payload) > signer.MAX_METADATA_BYTES:
                raise ValueError("canonical target metadata exceeds size limit")
            if prepare:
                with (output_dir / "target-manifest.json").open("xb") as output:
                    output.write(payload)
                shutil.copytree(raw_artifacts, output_dir / "target-artifacts")
                return [output_dir / "target-manifest.json"]
            # Reject changes between native preparation and detached signing.
            # Cryptographic authentication is performed by the bootstrap
            # verifier and the final handoff gate, both with the compiled pin.
            if raw != payload:
                raise ValueError("signed target manifest differs from the native staged artifact bytes")
            signature_bytes = bounded_bytes(detached, 16 * 1024)
            signatures = json.loads(signature_bytes)
            if not isinstance(signatures, list) or len(signatures) != 1 or not isinstance(signatures[0], str):
                raise ValueError("expected one detached target signature")
            (stage / manifest_name).write_bytes(payload)
            (stage / (manifest_name + ".signatures.json")).write_bytes(signature_bytes)
        else:
            # The signing helper checks exactly the template bytes read above.
            staged_template = stage / "release-template.json"
            staged_template.write_bytes(raw)
            command = [sys.executable, str(ROOT / "scripts/sign-isolation-manifest.py"),
                            "--kind", "release", "--template", str(staged_template),
                            "--artifacts-dir", str(raw_artifacts), "--output", str(stage / manifest_name),
                            "--key", str(key.resolve()), "--ssh-keygen", ssh_keygen]
            if protected and presign is not None:
                files, approval, _ = presign
                evidence_dir = stage / "evidence"
                evidence_dir.mkdir(mode=0o700)
                for name, contents in files.items():
                    (evidence_dir / name).write_bytes(contents)
                review_path = stage / signer.CLAUDE_EVIDENCE.REVIEW_NAME
                review_path.write_bytes(approval.raw)
                command.extend(["--claude-evidence-dir", str(evidence_dir),
                                "--claude-presign-review", str(review_path),
                                "--claude-presign-review-sha256", approval.sha256,
                                "--protected-root-pin", approval.review["root_sha256"],
                                "--source-commit", approval.review["source_commit"]])
            subprocess.run(command, check=True)
        publication = [(manifest_name, stage / manifest_name),
                       (manifest_name + ".signatures.json", stage / (manifest_name + ".signatures.json"))]
        publication.extend((prefix + artifact["id"], raw_artifacts / artifact["id"]) for artifact in artifacts)
        for name, source_path in publication:
            with (output_dir / name).open("xb") as destination, source_path.open("rb") as source:
                shutil.copyfileobj(source, destination)
        return [output_dir / name for name in names]


def create_bootstrap_inbox(target, output_dir, root_path, root_signatures_path, *, protected=False, private_test=False):
    """Assemble only data for the compiled-pin verifier; never install or trust it.

    Inputs are externally signed metadata. The Rust --bootstrap-stage entrypoint
    checks the independent compiled pin, root threshold and target signatures.
    This helper deliberately cannot certify the legacy transition dual signature.
    """
    prefix = f"isolated-linux-{TARGETS[target][0]}-"
    destination = output_dir / (prefix + "bootstrap-inbox")
    if destination.exists():
        raise ValueError("bootstrap inbox output already exists")
    signer = load_signer()
    def metadata(path, limit):
        with path.open("rb") as source:
            raw = source.read(limit + 1)
        if not raw or len(raw) > limit:
            raise ValueError("bootstrap metadata exceeds limit or is empty")
        value = json.loads(raw, object_pairs_hook=signer.unique_object,
                           parse_float=signer.reject_number, parse_constant=signer.reject_number)
        return raw, value
    root_bytes, root = metadata(root_path, signer.MAX_METADATA_BYTES)
    root_signatures_bytes, root_signatures = metadata(root_signatures_path, 64 * 1024)
    if (signer.canonical_bytes(root) != root_bytes or not isinstance(root_signatures, list)
            or not 2 <= len(root_signatures) <= 6 or any(not isinstance(value, str) for value in root_signatures)):
        raise ValueError("expected canonical root metadata and threshold signatures")
    manifest_path = output_dir / (prefix + "manifest.json")
    manifest_bytes, manifest = metadata(manifest_path, signer.MAX_METADATA_BYTES)
    if not private_test:
        signer.RELEASE_GUARD.release_metadata(root, "root")
        signer.RELEASE_GUARD.release_metadata(manifest, "release")
    signature_bytes, signatures = metadata(Path(str(manifest_path) + ".signatures.json"), 16 * 1024)
    if (signer.canonical_bytes(manifest) != manifest_bytes or manifest.get("arch") != TARGETS[target][0]
            or not isinstance(signatures, list) or len(signatures) != 1 or not isinstance(signatures[0], str)):
        raise ValueError("expected canonical signed target manifest")
    artifacts = manifest.get("artifacts", [])
    validate_targets(artifacts, protected=protected)
    with tempfile.TemporaryDirectory(prefix="bootstrap-inbox-", dir=output_dir) as temporary:
        stage = Path(temporary) / "inbox"
        stage.mkdir(mode=0o700)
        (stage / "artifacts").mkdir(mode=0o700)
        for artifact in artifacts:
            name = artifact.get("id")
            if (not isinstance(name, str) or re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", name) is None
                    or name in (".", "..")):
                raise ValueError("invalid bootstrap artifact ID")
            source = output_dir / (prefix + name)
            copied = stage / "artifacts" / name
            with source.open("rb") as src, copied.open("xb") as dst:
                shutil.copyfileobj(src, dst)
            if copied.stat().st_size != artifact["size_bytes"] or list(bytes.fromhex(sha256(copied))) != artifact["sha256"]:
                raise ValueError("signed artifact changed before bootstrap assembly")
            copied.chmod(0o600)
        if not private_test:
            signer.RELEASE_GUARD.reject_paths((stage / "artifacts").iterdir())
        for name, payload in [("root.json", root_bytes), ("root.json.signatures.json", root_signatures_bytes),
                              ("manifest.json", manifest_bytes), ("manifest.json.signatures.json", signature_bytes)]:
            (stage / name).write_bytes(payload)
            (stage / name).chmod(0o600)
        stage.rename(destination)
    print(f"Bootstrap inbox data: {destination}; root fingerprint {hashlib.sha256(root_bytes).hexdigest()}. "
          "Not activated; compiled-pin verification and legacy transition authorization remain required.")
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=TARGETS, required=True)
    parser.add_argument("--output-dir", type=Path, default=Path("dist-linux"))
    parser.add_argument("--build-tool", choices=("cargo", "cross"), default="cross")
    parser.add_argument("--build-only", action="store_true")
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--manifest-template", type=Path)
    parser.add_argument("--runtime-artifacts-dir", type=Path,
                        help="reviewed runtime ELF/policy files; Claude ELF is private measurement input for a protected candidate")
    parser.add_argument("--signing-key", type=Path)
    parser.add_argument("--ssh-keygen", default="ssh-keygen")
    parser.add_argument("--bootstrap-root", type=Path, help="externally signed canonical root metadata for an inactive bootstrap inbox")
    parser.add_argument("--bootstrap-root-signatures", type=Path, help="root threshold signature JSON paired with --bootstrap-root")
    parser.add_argument("--protected-version", help="explicit stable version of the protected release source")
    parser.add_argument("--prepare-protected-target", action="store_true",
                        help="freeze canonical native target inputs for an external signer")
    parser.add_argument("--signed-target-signatures", type=Path,
                        help="detached target signature JSON for an already signed --manifest-template")
    parser.add_argument("--protected-root-pin", help="explicit independent production root SHA-256 for a native protected candidate")
    parser.add_argument("--policy-tool", type=Path, help="native duduclaw-isolation-policy built from this source")
    parser.add_argument("--claude-transcript", type=Path, help="raw native MCP acceptance transcript bound by the Claude policy")
    parser.add_argument("--claude-presign-review", type=Path)
    parser.add_argument("--claude-presign-review-sha256", help="review digest independently approved by the release owner")
    parser.add_argument("--source-commit", help="reviewed source commit for the protected candidate")
    parser.add_argument("--platform-artifacts-dir", type=Path, help="reviewed copies matching the built native self-test and SSH probe")
    parser.add_argument("--bundle-expires-at-unix", type=int, help="explicit expiry for the offline root authorization template")
    args = parser.parse_args()
    load_signer().RELEASE_GUARD.check_environment()
    if args.build_only and args.skip_build:
        parser.error("--build-only and --skip-build are mutually exclusive")
    if args.signing_key and (os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS")):
        parser.error("offline isolation signing keys must never be used in CI")
    if bool(args.bootstrap_root) != bool(args.bootstrap_root_signatures):
        parser.error("bootstrap inbox requires both root metadata files")
    if not args.protected_root_pin and args.bootstrap_root and not args.signing_key:
        parser.error("bootstrap inbox requires both root metadata files and the offline target signing key")
    if args.protected_root_pin:
        native_arch(args.target)
        validate_pin(args.protected_root_pin)
        checked_protected_version(args.protected_version)
        if not args.skip_build and args.build_tool != "cargo":
            parser.error("native protected builds require --build-tool cargo")
        modes = sum(bool(item) for item in (args.prepare_protected_target, args.signed_target_signatures, args.signing_key))
        if not args.build_only and (modes != 1 or not all((args.manifest_template, args.runtime_artifacts_dir,
                args.bootstrap_root, args.bootstrap_root_signatures, args.policy_tool, args.claude_transcript,
                args.bundle_expires_at_unix))):
            parser.error("protected candidates require exactly one target mode, native policy evidence and offline trust inputs")
        if args.build_only and (args.prepare_protected_target or args.signed_target_signatures):
            parser.error("target input modes package an existing build")
        if args.prepare_protected_target and (args.claude_presign_review or args.claude_presign_review_sha256):
            parser.error("target preparation produces review inputs and takes no approval")
    elif (args.policy_tool or args.claude_transcript or args.platform_artifacts_dir
          or args.claude_presign_review or args.claude_presign_review_sha256 or args.source_commit
          or args.bundle_expires_at_unix is not None or args.protected_version is not None
          or args.prepare_protected_target or args.signed_target_signatures):
        parser.error("native policy evidence requires --protected-root-pin")
    if not args.skip_build:
        build_env = os.environ.copy()
        if args.protected_root_pin:
            build_env[ROOT_PIN_ENV] = args.protected_root_pin
        if args.target == "x86_64-unknown-linux-gnu":
            rustflags = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
            if rustflags in build_env:
                parser.error(f"{rustflags} is already set; unset it before building the Linux x64 release")
            # Restrict all x64 release binaries in this single build; no workspace
            # crate is a cdylib. With --target, target-scoped flags do not affect
            # host build scripts/proc-macros. Cargo runs rustc/linker for workspace
            # members from the workspace root, so the relative map path resolves.
            # Cross.toml forwards this variable into cross's default container.
            # Try the size-focused target optimization for the legacy loader budget.
            build_env[rustflags] = "-C link-arg=-Wl,--version-script=scripts/linux/duduclaw-exports.map -C opt-level=z"
        subprocess.run(build_command(args.target, args.build_tool, bool(args.protected_root_pin)),
                       cwd=ROOT, check=True, env=build_env)
    if args.build_only:
        return
    binary_dir = release_binary_dir(args.target)
    # Freeze a single input set for both the tarball and separately signed raw
    # assets; a concurrent build must not make these two outputs disagree.
    with tempfile.TemporaryDirectory(prefix="linux-release-inputs-") as temporary:
        snapshot = Path(temporary)
        snapshot.chmod(0o700)  # mkdtemp already creates 0700; keep it explicit
        for name in BIN_PACKAGES:
            stage_cargo_binary(binary_dir / name, snapshot / name)
            subprocess.run([sys.executable, str(ROOT / "scripts/check_glibc.py"),
                            str(snapshot / name)], check=True)
        if args.protected_root_pin:
            protected_candidate(snapshot, args, args.output_dir)
            return
        signed = sign_release(snapshot, args.target, args.output_dir,
                              args.manifest_template, args.signing_key, args.ssh_keygen, args.runtime_artifacts_dir)
        archive = create_archive(snapshot, ROOT / "python", args.target, args.output_dir)
        if args.bootstrap_root:
            create_bootstrap_inbox(args.target, args.output_dir, args.bootstrap_root, args.bootstrap_root_signatures)
    print(f"Packaged {archive}; {len(signed)} protected update assets generated.")


if __name__ == "__main__":
    main()
