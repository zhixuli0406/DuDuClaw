#!/usr/bin/env python3
"""Prepare or independently check a private two-architecture presign review."""

import argparse
from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path


spec = spec_from_file_location("isolation_release_signer", Path(__file__).with_name("sign-isolation-manifest.py"))
SIGNER = module_from_spec(spec)
spec.loader.exec_module(SIGNER)
EVIDENCE = SIGNER.CLAUDE_EVIDENCE
RECEIPT_LIMIT = 1024 * 1024


def read_observations(directory, arch):
    observed = EVIDENCE.document(EVIDENCE.bounded(directory / f"{arch}.json", EVIDENCE.OBSERVATION_LIMIT))
    for kind in ("authorization", "revocation", "cleanup"):
        receipt = EVIDENCE.bounded(directory / arch / f"{kind}.receipt", RECEIPT_LIMIT)
        EVIDENCE.require(EVIDENCE.sha(receipt) == EVIDENCE.digest(observed[kind]["receipt_sha256"]),
                         f"{arch} {kind} receipt differs from its observation")
    return observed


def prepare(prepared, observations, *, version, source_commit, root_pin, channel):
    """Replay staged evidence and emit a proposal. This function grants no approval."""
    suffix = "-TEST" if channel == "test" else ""
    rows = {}
    for arch in EVIDENCE.ARCHITECTURES:
        directory = prepared / f"protected-linux-{arch}{suffix}"
        build = EVIDENCE.document(EVIDENCE.bounded(directory / EVIDENCE.BUILD, EVIDENCE.OBSERVATION_LIMIT))
        EVIDENCE.keys(build, ("domain", "arch", "version", "channel", "source_commit", "root_sha256", "policy_tool_sha256"))
        EVIDENCE.require(build == {"domain": EVIDENCE.BUILD_DOMAIN, "arch": arch, "version": version,
            "channel": channel, "source_commit": source_commit, "root_sha256": root_pin,
            "policy_tool_sha256": EVIDENCE.digest(build["policy_tool_sha256"])},
            "native preparation belongs to another source, architecture or trust lane")
        raw = EVIDENCE.bounded(directory / "target-manifest.json", SIGNER.MAX_METADATA_BYTES)
        manifest = EVIDENCE.document(raw)
        EVIDENCE.require(manifest["version"] == EVIDENCE.VERSION and manifest["channel"] == channel
            and manifest["arch"] == arch and manifest["os"] == "linux" and manifest["product"] == "duduclaw",
            "incorrect target architecture, release or trust lane")
        artifacts = directory / "target-artifacts"
        SIGNER.fresh_targets(manifest)
        SIGNER.bind_artifacts(manifest, artifacts, private_test=channel == "test")
        EVIDENCE.require(SIGNER.canonical_bytes(manifest) == raw, "prepared manifest or artifacts differ")
        SIGNER.validate_fresh_artifacts(manifest, artifacts)
        policy_raw = EVIDENCE.bounded(artifacts / SIGNER.FRESH_POLICY, 1024 * 1024)
        digests = EVIDENCE.component_digests(manifest["artifacts"])
        EVIDENCE.require(EVIDENCE.sha(policy_raw) == digests[SIGNER.FRESH_POLICY], "prepared policy changed")
        policy = EVIDENCE.document(policy_raw)
        observed = read_observations(observations, arch)
        rows[arch] = EVIDENCE.prepare_row(EVIDENCE.read_directory(directory), arch, digests,
            policy["runtimes"][0]["mcp_acceptance"], policy["external_claude"], EVIDENCE.sha(raw),
            build["policy_tool_sha256"], observed)
    review = EVIDENCE.canonical({"domain": EVIDENCE.DOMAIN, "source_commit": source_commit, "version": version,
                                "channel": channel, "root_sha256": root_pin, "architectures": rows})
    EVIDENCE.check_review(review, version=version, source_commit=source_commit, root_pin=root_pin, channel=channel)
    return review


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "check"))
    parser.add_argument("--prepared", type=Path, required=True)
    parser.add_argument("--observations", type=Path, required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--root-pin", required=True)
    parser.add_argument("--version", required=True, choices=("1.88.0",))
    parser.add_argument("--channel", choices=("stable", "test"), required=True)
    parser.add_argument("--review", type=Path, required=True)
    parser.add_argument("--review-sha256")
    args = parser.parse_args()
    if (args.command == "check") != (args.review_sha256 is not None):
        parser.error("only check requires an independently supplied --review-sha256")
    expected = dict(version=args.version, root_pin=args.root_pin, source_commit=args.source_commit, channel=args.channel)
    try:
        staged = prepare(args.prepared, args.observations, **expected)
        if args.command == "prepare":
            with open(args.review, "xb", opener=private_file) as output:
                output.write(staged)
            print(f"UNAPPROVED proposal SHA-256 {EVIDENCE.sha(staged)}")
        else:
            raw = EVIDENCE.bounded(args.review, EVIDENCE.REVIEW_LIMIT)
            EVIDENCE.approve(raw, args.review_sha256, **expected)
            EVIDENCE.require(staged == raw, "current native preparation or observations differ from the approved review")
            print("Native preparation and observation bytes match the independently supplied approval.")
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"Claude presign review refused: {error}\n")


def private_file(path, flags):
    return os.open(path, flags, 0o600)


if __name__ == "__main__":
    main()
