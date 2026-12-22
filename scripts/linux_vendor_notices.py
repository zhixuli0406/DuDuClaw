"""Copy and verify the notices shipped with the vendored Linux D-Bus client."""
import argparse
import io
import json
from pathlib import Path, PurePosixPath
import stat
import tarfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "vendor/libdbus-sys"
DESTINATION = PurePosixPath("share/licenses/duduclaw/vendor/libdbus-sys")
FILES = (
    "README.vendor.md",
    "LICENSE-APACHE",
    "LICENSE-MIT",
    "vendor/dbus/COPYING",
    "vendor/dbus/LICENSES/AFL-2.1.txt",
    "vendor/dbus/LICENSES/GPL-2.0-or-later.txt",
    "vendor/dbus/LICENSES/LGPL-2.1-or-later.txt",
    "vendor/dbus/LICENSES/MIT.txt",
)


def regular_notice(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or not 0 < info.st_size <= 64 * 1024:
        raise ValueError(f"invalid Linux vendor notice: {path}")
    return path.read_bytes()


def source_notices():
    return {name: regular_notice(SOURCE / name) for name in FILES}


def add_to_archive(bundle, notices):
    for name, data in notices.items():
        entry = tarfile.TarInfo(str(DESTINATION / name))
        entry.mode = 0o644
        entry.size = len(data)
        bundle.addfile(entry, io.BytesIO(data))


def verify_archive(archive):
    expected = {str(DESTINATION / name): data for name, data in source_notices().items()}
    seen = set()
    with tarfile.open(archive, "r|gz") as bundle:
        for member in bundle:
            member_path = PurePosixPath(member.name)
            if member_path.is_absolute() or ".." in member_path.parts:
                raise ValueError(f"unsafe Linux archive member: {member.name}")
            name = member_path.as_posix()
            if name != str(DESTINATION) and not name.startswith(f"{DESTINATION}/"):
                continue
            if name != member.name or name not in expected or name in seen:
                raise ValueError(f"unexpected Linux vendor notice archive member: {member.name}")
            data = expected[name]
            if not member.isfile() or member.size != len(data) or bundle.extractfile(member).read() != data:
                raise ValueError(f"Linux vendor notice archive member differs: {member.name}")
            seen.add(name)
    if seen != expected.keys():
        raise ValueError(f"missing Linux vendor notices: {sorted(expected.keys() - seen)}")


def verify_directory(directory):
    expected = source_notices()
    actual = set()
    if not directory.is_dir() or directory.is_symlink():
        raise ValueError(f"expected a real notice directory: {directory}")
    for path in directory.rglob("*"):
        relative = path.relative_to(directory).as_posix()
        if path.is_dir() and not path.is_symlink():
            if not any(name.startswith(f"{relative}/") for name in expected):
                raise ValueError(f"unexpected Linux vendor notice directory: {relative}")
            continue
        if relative not in expected or regular_notice(path) != expected[relative]:
            raise ValueError(f"unexpected Linux vendor notice: {relative}")
        actual.add(relative)
    if actual != expected.keys():
        raise ValueError(f"missing Linux vendor notices: {sorted(expected.keys() - actual)}")


def verify_desktop_config(config):
    source_notices()
    expected = {f"../vendor/libdbus-sys/{name}": str(DESTINATION / name) for name in FILES}
    if json.loads(config.read_bytes()).get("bundle", {}).get("resources") != expected:
        raise ValueError("Linux desktop notice resources differ from the expected mapping")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    targets = parser.add_mutually_exclusive_group(required=True)
    targets.add_argument("--directory", type=Path)
    targets.add_argument("--desktop-config", type=Path)
    args = parser.parse_args()
    try:
        if args.directory is not None:
            verify_directory(args.directory)
        else:
            verify_desktop_config(args.desktop_config)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
