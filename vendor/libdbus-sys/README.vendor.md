# DuDuClaw libdbus source override

The Rust bindings and build wrapper come from libdbus-sys 0.2.7. The original Cargo archive has SHA-256 328c4789d42200f1eeec05bd86c9c13c7f091d2ba9a6ea35acdf51f31bc0f043. The vendored C files come from the upstream D-Bus 1.16.6 archive, SHA-256 b22886548ec21a2a8347b47f32f0b97ec911c4cac86c421dc1e9ac52ed4d354a, also listed by Debian for its 1.16.6 security source package.

The wrapper selects the 64-bit printf modifier for the Linux target, checks target headers for pidfd and close-range declarations, and builds the same libdbus client library statically. Missing vendored source fails the build without a git fetch.

- [D-Bus 1.16.6 source](https://dbus.freedesktop.org/releases/dbus/dbus-1.16.6.tar.xz)
- [Debian security source package](https://packages.debian.org/source/trixie/dbus)

## Licenses

The portable Linux archive and Linux desktop app resources keep these files under `share/licenses/duduclaw/vendor/libdbus-sys/`. The server image keeps them under `/usr/share/doc/duduclaw/vendor/libdbus-sys/`.

- The Rust wrapper license texts are [Apache 2.0](LICENSE-APACHE) and [MIT](LICENSE-MIT).
- D-Bus licensing terms and file-level exceptions are documented in [COPYING](vendor/dbus/COPYING). The unmodified D-Bus license texts are included for [AFL 2.1](vendor/dbus/LICENSES/AFL-2.1.txt), [GPL 2.0 or later](vendor/dbus/LICENSES/GPL-2.0-or-later.txt), [LGPL 2.1 or later](vendor/dbus/LICENSES/LGPL-2.1-or-later.txt), and [MIT](vendor/dbus/LICENSES/MIT.txt).
