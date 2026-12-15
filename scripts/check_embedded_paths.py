#!/usr/bin/env python3
"""Check literal Rust embedded paths against a Docker build stage's COPY sources.

Usage: python3 scripts/check_embedded_paths.py . container/Dockerfile.server [--stage NAME] [--web-stage NAME]
"""

import argparse
import os
from pathlib import Path
import posixpath
import re
import shlex
import sys

INCLUDE = re.compile(
    r'\binclude_(?:str|bytes)!\s*\(\s*'
    r'(?:r(?P<hashes>\#*)"(?P<raw>[^"]*)"(?P=hashes)|"(?P<plain>(?:\\.|[^"\\])*)")'
    r'\s*,?\s*\)'
)
# Preserve strings and line numbers while masking comments before scanning.
RUST_TOKEN = re.compile(
    r'(?P<comment>//[^\n]*|/\*.*?\*/)|r(?P<hashes>\#*)".*?"(?P=hashes)|"(?:\\.|[^"\\])*"',
    re.DOTALL,
)
WEB_STRING = r'''"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`'''
WEB_TOKEN = re.compile(
    r'(?P<comment>//[^\n]*|/\*.*?\*/)|' + WEB_STRING, re.DOTALL,
)
WEB_IMPORT = re.compile(
    r'''\b(?:(?:import|export)\s+(?:(?![;'"`]).)*?\bfrom\s*|(?:import|require)\s*\(\s*)'''
    r'''(?P<quote>['"])(?P<spec>[^'"\n]+)(?P=quote)|''' + WEB_STRING,
    re.DOTALL,
)


def decode_path(literal):
    def unescape(match):
        value = match.group(1)
        if value.startswith("x"):
            return chr(int(value[1:], 16))
        if value.startswith("u{"):
            return chr(int(value[2:-1].replace("_", ""), 16))
        escapes = {"n": "\n", "r": "\r", "t": "\t", "0": "\0", '"': '"', "'": "'", "\\": "\\"}
        if value not in escapes:
            raise ValueError(f"Unsupported escape in include path: {literal}")
        return escapes[value]
    return re.sub(r"\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)", unescape, literal)


def copied_paths(root, dockerfile, stage, with_destinations=False):
    covered = []
    workdir = "/"
    in_builder = False
    stage_found = False
    text = re.sub(r"\\\r?\n", " ", dockerfile.read_text(encoding="utf-8"))
    for line in text.splitlines():
        words = shlex.split(line, comments=True)
        if not words:
            continue
        instruction = words[0].upper()
        if instruction == "FROM":
            in_builder = len(words) >= 4 and words[-2].upper() == "AS" and words[-1].lower() == stage.lower()
            stage_found = stage_found or in_builder
            if in_builder:
                workdir = "/"
        elif in_builder and instruction == "WORKDIR":
            workdir = posixpath.normpath(posixpath.join(workdir, words[1]))
        elif in_builder and instruction == "COPY":
            if any(word == "--from" or word.startswith("--from=") for word in words[1:]):
                continue
            sources = [word for word in words[1:-1] if not word.startswith("--")]
            for source in sources:
                path = (root / source).resolve()
                is_dir = source.endswith("/") or path.is_dir()
                if with_destinations:
                    destination = posixpath.normpath(posixpath.join(workdir, words[-1]))
                    if not is_dir and (words[-1].endswith("/") or len(sources) > 1
                                       or destination == workdir):
                        destination = posixpath.join(destination, path.name)
                    covered.append((path, is_dir, destination))
                else:
                    covered.append((path, is_dir))
    if not stage_found:
        raise ValueError(f"Docker stage not found: {stage}")
    if not covered and not with_destinations:
        raise ValueError(f"No COPY sources found in {stage} stage")
    if with_destinations:
        return covered, workdir
    return covered


def web_import_misses(root, dockerfile, stage):
    covered, workdir = copied_paths(root, dockerfile, stage, with_destinations=True)
    if posixpath.basename(workdir) != "web":
        raise ValueError(f"Expected a web WORKDIR in {stage} stage: {workdir}")
    container_root = posixpath.dirname(workdir)
    web = root / "web"
    missing = []
    for source in sorted((web / "src").rglob("*")):
        if source.suffix not in {".ts", ".tsx", ".js", ".jsx", ".mts", ".cts"} or not source.is_file():
            continue
        text = WEB_TOKEN.sub(
            lambda token: re.sub(r"[^\n]", " ", token.group())
            if token.group("comment") is not None else token.group(),
            source.read_text(encoding="utf-8"),
        )
        for match in WEB_IMPORT.finditer(text):
            spec = match.group("spec")
            if spec is None or not spec.startswith(("./", "../")):
                continue
            target = (source.parent / spec).resolve()
            if target.is_relative_to(web):
                continue
            relative = os.path.relpath(target, root)
            expected = posixpath.normpath(posixpath.join(container_root, relative))
            for path, is_dir, destination in covered:
                if target == path or (is_dir and target.is_relative_to(path)):
                    actual = posixpath.normpath(posixpath.join(destination, target.relative_to(path).as_posix()))
                    if actual == expected:
                        # A directory COPY proves the path mapping, not that a
                        # literal JSON import has a file in the build context.
                        if target.suffix == ".json" and not target.is_file():
                            line = text.count("\n", 0, match.start()) + 1
                            missing.append(f"web import source file missing: {source.relative_to(root)}:{line} -> {relative}")
                        break
            else:
                line = text.count("\n", 0, match.start()) + 1
                missing.append(f"web import not copied into {stage}: {source.relative_to(root)}:{line} -> {relative}")
    return missing


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo_root", type=Path)
    parser.add_argument("dockerfile", type=Path)
    parser.add_argument("--stage", default="rust-builder")
    parser.add_argument("--web-stage")
    args = parser.parse_args(argv)
    root = args.repo_root.resolve()
    crates = root / "crates"
    try:
        if not crates.is_dir():
            raise ValueError(f"Missing Rust source directory: {crates}")
        covered = copied_paths(root, args.dockerfile, args.stage)
        missing = []
        for source in sorted(crates.rglob("*.rs")):
            relative = source.relative_to(root)
            if ("tests" in relative.parts or source.name.endswith("_tests.rs")
                    or source.name == "tests.rs" or source.name.startswith("tests_")):
                continue
            text = source.read_text(encoding="utf-8")
            text = RUST_TOKEN.sub(
                lambda token: re.sub(r"[^\n]", " ", token.group())
                if token.group("comment") is not None else token.group(), text,
            )
            for match in INCLUDE.finditer(text):
                literal = decode_path(match.group("plain")) if match.group("plain") is not None else match.group("raw")
                if Path(literal).is_absolute():
                    continue
                target = (source.parent / literal).resolve()
                if target.is_relative_to(crates):
                    continue
                if any(target == path or (is_dir and target.is_relative_to(path))
                       for path, is_dir in covered):
                    continue
                line = text.count("\n", 0, match.start()) + 1
                missing.append(f"{relative}:{line} -> {os.path.relpath(target, root)}")
        if missing:
            print(f"Embedded path check FAILED: add a COPY line to the {args.stage} stage for each target:")
            print("\n".join(missing))
            return 1
        if args.web_stage:
            missing = web_import_misses(root, args.dockerfile, args.web_stage)
            if missing:
                print("\n".join(missing))
                return 1
    except (OSError, UnicodeError, ValueError) as error:
        print(f"Embedded path check FAILED: {error}")
        return 1
    print(f"Embedded path check OK: all external literal includes are covered by {args.stage} COPY sources.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
