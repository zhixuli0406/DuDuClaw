#!/usr/bin/env python3
"""Read the packaged vendor notices without running the desktop installer."""
import argparse
import importlib.util
from pathlib import Path
import stat
import struct
import subprocess
import tempfile

SPEC = importlib.util.spec_from_file_location(
    "linux_vendor_notices", Path(__file__).with_name("linux_vendor_notices.py"),
)
NOTICES = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(NOTICES)


def appimage_offset(path):
    with path.open("rb") as source:
        header = source.read(64)
        if len(header) != 64 or header[:6] != b"\x7fELF\x02\x01" or header[8:11] != b"AI\x02":
            raise ValueError("expected a little-endian ELF64 type-2 AppImage")
        table = struct.unpack_from("<Q", header, 40)[0]
        width, count = struct.unpack_from("<HH", header, 58)
        table_end = table + width * count
        if width != 64 or count < 1 or table < 64 or table_end > path.stat().st_size:
            raise ValueError("invalid AppImage ELF section table")
        source.seek(table_end - width)
        last_section = source.read(width)
        start, length = struct.unpack_from("<QQ", last_section, 24)
        offset = max(table_end, start + length)
        if offset + 4 > path.stat().st_size:
            raise ValueError("AppImage does not contain a SquashFS payload")
        source.seek(offset)
        if source.read(4) != b"hsqs":
            raise ValueError("AppImage does not contain a SquashFS payload")
        return offset


def verify_installer(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f"expected a regular desktop installer: {path}")
    with tempfile.TemporaryDirectory(prefix="duduclaw-desktop-notices-") as temporary:
        root = Path(temporary) / "payload"
        if path.suffix == ".deb":
            command = ["dpkg-deb", "--extract", str(path), str(root)]
        elif path.suffix == ".AppImage":
            command = ["unsquashfs", "-strict-errors", "-no-progress", "-no-xattrs",
                       "-processors", "1", "-offset", str(appimage_offset(path)),
                       "-dest", str(root), str(path), f"usr/lib/*/{NOTICES.DESTINATION}"]
        else:
            raise ValueError(f"unexpected Linux desktop installer: {path}")
        subprocess.run(command, check=True, timeout=120, stdout=subprocess.DEVNULL)
        candidates = list(root.glob(f"usr/lib/*/{NOTICES.DESTINATION}"))
        if len(candidates) != 1:
            raise ValueError(f"expected one packaged Linux vendor notice directory in {path.name}")
        directory = candidates[0]
        if any(parent.is_symlink() for parent in directory.parents if parent.is_relative_to(root)):
            raise ValueError(f"symlink in packaged notice directory path: {path.name}")
        NOTICES.verify_directory(directory)
    print(f"Linux desktop vendor notices verified: {path.name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--deb", required=True, type=Path)
    parser.add_argument("--appimage", required=True, type=Path)
    args = parser.parse_args()
    if args.deb.suffix != ".deb" or args.appimage.suffix != ".AppImage":
        parser.error("expected a .deb and an .AppImage")
    try:
        for installer in (args.deb, args.appimage):
            verify_installer(installer.absolute())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
