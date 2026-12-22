"""Read back published GHCR images without pulling layers or running containers."""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
IMAGES = ("ghcr.io/zhixuli0406/duduclaw", "ghcr.io/zhixuli0406/duduclaw-computer-use")
ARCHES = ("amd64", "arm64")
INDEX_TYPES = {
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
}
MANIFEST_TYPES = {
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
}
SOURCE = "org.opencontainers.image.revision"
FIRST_PINNED_RELEASE = (1, 89, 0)
LAST_WITHOUT_COMPUTER_USE = (1, 66, 1)


def inspect(reference, *options):
    result = subprocess.run(
        ["docker", "buildx", "imagetools", "inspect", reference, *options],
        check=True,
        capture_output=True,
        text=True,
        timeout=45,
    )
    return json.loads(result.stdout)


def verify_index(index):
    if index.get("schemaVersion") != 2 or index.get("mediaType") not in INDEX_TYPES:
        raise ValueError("expected a versioned multi-platform image index")
    runnable = {}
    attestations = []
    for descriptor in index["manifests"]:
        platform = descriptor.get("platform") or {}
        os_name, arch = platform.get("os"), platform.get("architecture")
        digest = descriptor.get("digest", "")
        if not re.fullmatch(r"sha256:[a-f0-9]{64}", digest):
            raise ValueError("invalid image descriptor digest")
        annotation = descriptor.get("annotations") or {}
        if (os_name, arch) == ("unknown", "unknown") and annotation.get("vnd.docker.reference.type") == "attestation-manifest":
            attestations.append((digest, annotation.get("vnd.docker.reference.digest")))
            continue
        if os_name != "linux" or arch not in ARCHES or descriptor.get("mediaType") not in MANIFEST_TYPES:
            raise ValueError(f"unexpected runnable platform: {os_name}/{arch}")
        if arch in runnable:
            raise ValueError(f"duplicate runnable image for linux/{arch}")
        runnable[arch] = digest
    if set(runnable) != set(ARCHES) or len(set(runnable.values())) != len(ARCHES):
        raise ValueError("both distinct Linux architecture images are required")
    if any(digest in runnable.values() or subject not in runnable.values() for digest, subject in attestations):
        raise ValueError("attestation descriptor does not refer to a runnable platform")
    return runnable


def verify_image(image, tag, revision):
    reference = f"{image}:{tag}"
    runnable = verify_index(inspect(reference, "--raw"))
    verified = []
    for arch in ARCHES:
        digest = runnable[arch]
        config = inspect(f"{image}@{digest}", "--format", "{{json .Image}}")
        if config.get("os") != "linux" or config.get("architecture") != arch:
            raise ValueError(f"linux/{arch} descriptor and image config disagree")
        labels = config.get("config", {}).get("Labels") or {}
        if revision is not None and labels.get(SOURCE) != revision:
            raise ValueError(f"linux/{arch} image revision does not match the release tag")
        verified.append(f"{reference} linux/{arch} {digest} revision={labels.get(SOURCE, 'unrecorded')}")
    if verify_index(inspect(reference, "--raw")) != runnable:
        raise ValueError("versioned tag changed during verification")
    print("\n".join(verified))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("release version must be numeric MAJOR.MINOR.PATCH")
    tag = f"v{args.version}"
    revision = None
    version = tuple(map(int, args.version.split(".")))
    if version >= FIRST_PINNED_RELEASE:
        try:
            revision = subprocess.check_output(
                ["git", "-C", str(REPO), "rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}"],
                text=True,
                stderr=subprocess.DEVNULL,
                timeout=10,
            ).strip()
        except (OSError, subprocess.SubprocessError):
            parser.exit(1, f"Image verification requires local release tag {tag}.\n")
        if not re.fullmatch(r"[a-f0-9]{40}", revision):
            parser.exit(1, f"Invalid release commit for {tag}.\n")
    status = 0
    images = IMAGES if version > LAST_WITHOUT_COMPUTER_USE else IMAGES[:1]
    for image in images:
        try:
            verify_image(image, tag, revision)
        except (KeyError, TypeError, AttributeError, OSError, ValueError, subprocess.SubprocessError) as error:
            print(f"{image}:{tag}: verification failed: {error}", file=sys.stderr)
            status = 1
    return status


if __name__ == "__main__":
    raise SystemExit(main())
