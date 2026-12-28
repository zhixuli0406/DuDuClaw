"""Verify PyPI wheel and source archive against the exact CI build."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import sys
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import urlopen

PROJECT = "duduclaw"


def local_distributions(version, directory):
    filenames = {f"{PROJECT}-{version}-py3-none-any.whl", f"{PROJECT}-{version}.tar.gz"}
    if {path.name for path in directory.iterdir()} != filenames:
        raise ValueError("build must produce exactly the versioned wheel and source archive")
    result = {}
    for name in filenames:
        path = directory / name
        metadata = path.lstat()
        if not stat.S_ISREG(metadata.st_mode) or not metadata.st_size:
            raise ValueError(f"invalid local distribution: {name}")
        with path.open("rb") as handle:
            result[name] = (metadata.st_size, hashlib.file_digest(handle, "sha256").hexdigest())
    return result


def registry_metadata(version, timeout=15):
    try:
        with urlopen(f"https://pypi.org/pypi/{PROJECT}/{version}/json", timeout=timeout) as response:
            return json.load(response)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise


def distribution_url(url):
    parsed = urlsplit(url)
    if parsed.scheme != "https" or parsed.netloc != "files.pythonhosted.org":
        raise ValueError("PyPI distribution URL must refer to files.pythonhosted.org over HTTPS")
    return url


def matching_files(version, expected, metadata):
    if metadata is None:
        return {}
    if metadata["info"]["name"] != PROJECT or metadata["info"]["version"] != version:
        raise ValueError("registry metadata refers to a different package or version")
    matches = {}
    for record in metadata["urls"]:
        name = record["filename"]
        if name not in expected or name in matches:
            raise ValueError(f"unexpected or duplicate PyPI distribution: {name}")
        size, checksum = expected[name]
        if record["yanked"] or record["size"] != size or record["digests"]["sha256"] != checksum:
            raise ValueError(f"existing PyPI distribution differs from the checked build: {name}")
        matches[name] = distribution_url(record["url"])
    return matches


def verify_download(url, size, expected_sha):
    digest = hashlib.sha256()
    remaining = size
    with urlopen(distribution_url(url), timeout=15) as response:
        distribution_url(response.geturl())
        while remaining:
            chunk = response.read(min(remaining, 65536))
            if not chunk:
                raise ValueError("published PyPI distribution ended early")
            digest.update(chunk)
            remaining -= len(chunk)
        if response.read(1) or digest.hexdigest() != expected_sha:
            raise ValueError("published PyPI bytes differ from the checked build")


def wait_for_distributions(version, expected):
    deadline = time.monotonic() + 300
    matches = {}
    while (now := time.monotonic()) < deadline:
        matches = matching_files(version, expected, registry_metadata(version, min(15, deadline - now)))
        if matches.keys() == expected.keys():
            break
        delay = min(now + 10, deadline) - time.monotonic()
        if delay > 0:
            time.sleep(delay)
    return matches


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("dist", type=Path)
    parser.add_argument("phase", choices=("before", "after"))
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("expected numeric release version")
    try:
        expected = local_distributions(args.version, args.dist)
        if args.phase == "after":
            matches = wait_for_distributions(args.version, expected)
        else:
            matches = matching_files(args.version, expected, registry_metadata(args.version))
        missing = sorted(expected.keys() - matches.keys())
        if args.phase == "after" and missing:
            raise ValueError(f"PyPI is missing checked distributions: {', '.join(missing)}")
        if args.phase == "after":
            for name, url in sorted(matches.items()):
                verify_download(url, *expected[name])
                print(f"PyPI verified {name} sha256:{expected[name][1]}")
        else:
            print(f"PyPI preflight: {len(matches)} identical distribution(s), {len(missing)} available to publish")
    except (OSError, ValueError, TypeError, KeyError) as error:
        print(f"PyPI release verification failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
