# Third-Party Notices

This file lists third-party open-source components that are vendored,
redistributed, statically linked, or subject to weak-copyleft (MPL-2.0) or
attribution notice obligations across the DuDuClaw workspace, desktop shell,
and web dashboard.

DuDuClaw itself is licensed under the Apache License, Version 2.0 (see
[LICENSE](LICENSE) and [NOTICE](NOTICE)).

---

## 1. Weak-Copyleft Components (MPL-2.0)

Under Section 3.2 of the Mozilla Public License 2.0 (MPL-2.0), the following
components are used as unmodified upstream dependencies. Their source code is
publicly available from the upstream repositories listed below.

### 1.1 Web Dashboard (`web/package-lock.json`)

| Package | Version | License | Role | Upstream Source |
| --- | --- | --- | --- | --- |
| `@novnc/novnc` | 1.7.0 | MPL-2.0 | Browser VNC client for computer-use live view (bundled in dashboard) | [github.com/novnc/noVNC](https://github.com/novnc/noVNC) |
| `lightningcss` (and platform packages) | 1.32.0, 1.33.0 | MPL-2.0 | Build-time CSS parser/minifier used by Vite / Tailwind | [github.com/parcel-bundler/lightningcss](https://github.com/parcel-bundler/lightningcss) |

### 1.2 Rust Workspace (`Cargo.lock`, 11 unique crates / 13 locked versions)

| Crate | Version(s) | License | Upstream Source |
| --- | --- | --- | --- |
| `base64urlsafedata` | 0.5.5 | MPL-2.0 | [github.com/kanidm/webauthn-rs](https://github.com/kanidm/webauthn-rs) |
| `cssparser` | 0.34.0, 0.37.0 | MPL-2.0 | [github.com/servo/rust-cssparser](https://github.com/servo/rust-cssparser) |
| `cssparser-macros` | 0.6.1, 0.7.1 | MPL-2.0 | [github.com/servo/rust-cssparser](https://github.com/servo/rust-cssparser) |
| `dtoa-short` | 0.3.5 | MPL-2.0 | [github.com/upsuper/dtoa-short](https://github.com/upsuper/dtoa-short) |
| `ece` | 2.4.2 | MPL-2.0 | [github.com/mozilla/rust-ece](https://github.com/mozilla/rust-ece) |
| `option-ext` | 0.2.0 | MPL-2.0 | [github.com/soc/option-ext](https://github.com/soc/option-ext) |
| `selectors` | 0.26.0 | MPL-2.0 | [github.com/servo/stylo](https://github.com/servo/stylo) |
| `webauthn-attestation-ca` | 0.5.5 | MPL-2.0 | [github.com/kanidm/webauthn-rs](https://github.com/kanidm/webauthn-rs) |
| `webauthn-rs` | 0.5.5 | MPL-2.0 | [github.com/kanidm/webauthn-rs](https://github.com/kanidm/webauthn-rs) |
| `webauthn-rs-core` | 0.5.5 | MPL-2.0 | [github.com/kanidm/webauthn-rs](https://github.com/kanidm/webauthn-rs) |
| `webauthn-rs-proto` | 0.5.5 | MPL-2.0 | [github.com/kanidm/webauthn-rs](https://github.com/kanidm/webauthn-rs) |

### 1.3 Desktop Shell (`src-tauri/Cargo.lock`, 5 crates)

| Crate | Version | License | Upstream Source |
| --- | --- | --- | --- |
| `cssparser` | 0.36.0 | MPL-2.0 | [github.com/servo/rust-cssparser](https://github.com/servo/rust-cssparser) |
| `cssparser-macros` | 0.6.1 | MPL-2.0 | [github.com/servo/rust-cssparser](https://github.com/servo/rust-cssparser) |
| `dtoa-short` | 0.3.5 | MPL-2.0 | [github.com/upsuper/dtoa-short](https://github.com/upsuper/dtoa-short) |
| `option-ext` | 0.2.0 | MPL-2.0 | [github.com/soc/option-ext](https://github.com/soc/option-ext) |
| `selectors` | 0.36.1 | MPL-2.0 | [github.com/servo/stylo](https://github.com/servo/stylo) |

---

## 2. Vendored Components

### 2.1 `vendor/libdbus-sys` (`libdbus-sys` 0.2.7 + D-Bus 1.16.6)

- **Rust FFI bindings (`libdbus-sys` 0.2.7)**: Copyright David Henningsson and contributors. Dual-licensed under **Apache-2.0 OR MIT** (`vendor/libdbus-sys/LICENSE-APACHE`, `vendor/libdbus-sys/LICENSE-MIT`). Upstream: [github.com/diwic/dbus-rs](https://github.com/diwic/dbus-rs).
- **Vendored C client library (D-Bus 1.16.6)**: Dual-licensed under **AFL-2.1 OR GPL-2.0-or-later** (elected under **AFL-2.1**), with individual files under **MIT** (and unmodified upstream license texts retained in `vendor/libdbus-sys/vendor/dbus/LICENSES/`). See `vendor/libdbus-sys/vendor/dbus/COPYING` and `vendor/libdbus-sys/README.vendor.md`. Upstream: [dbus.freedesktop.org/releases/dbus/dbus-1.16.6.tar.xz](https://dbus.freedesktop.org/releases/dbus/dbus-1.16.6.tar.xz).
- **Redistribution**: Portable Linux archives and Linux desktop app resources include the full license tree under `share/licenses/duduclaw/vendor/libdbus-sys/`; container images include it under `/usr/share/doc/duduclaw/vendor/libdbus-sys/`.

### 2.2 `vendor/serenity` (`serenity` 0.12.5, security-patched)

- **Copyright**: Copyright (c) 2016, Serenity Contributors.
- **License**: **ISC** (`vendor/serenity/LICENSE.md`).
- **Modifications**: Security backport moving TLS transport onto `rustls` 0.23; provenance verified by `vendor/serenity/SECURITY-PATCH.json`.
- **Upstream**: [github.com/serenity-rs/serenity](https://github.com/serenity-rs/serenity).

### 2.3 `src-tauri/vendor/glib` (`glib` 0.18.5, security-patched)

- **Copyright**: Copyright The gtk-rs Project Developers (`src-tauri/vendor/glib/COPYRIGHT`).
- **License**: **MIT** (`src-tauri/vendor/glib/LICENSE`).
- **Modifications**: Security backport; provenance verified by `src-tauri/vendor/glib/SECURITY-PATCH.json`.
- **Upstream**: [github.com/gtk-rs/gtk-rs-core](https://github.com/gtk-rs/gtk-rs-core).
- **Dynamic linking note**: On Linux, the desktop shell dynamically links against the host operating system's `libglib-2.0` (LGPL-2.1-or-later) and does not bundle GLib libraries.

### 2.4 `src-tauri/vendor/tauri-plugin-updater` (`tauri-plugin-updater` 2.10.1, security-patched)

- **Copyright**: Copyright Tauri Programme within The Commons Conservancy.
- **License**: **Apache-2.0 OR MIT** (`src-tauri/vendor/tauri-plugin-updater/LICENSE.spdx`, `LICENSE_APACHE-2.0`, `LICENSE_MIT`).
- **Modifications**: Security backport; provenance verified by `src-tauri/vendor/tauri-plugin-updater/SECURITY-PATCH.json`.
- **Upstream**: [github.com/tauri-apps/plugins-workspace](https://github.com/tauri-apps/plugins-workspace).

---

## 3. Notable Cryptographic, ISC, and Certificate-Data Attributions

| Component | Version(s) | License | Upstream Source |
| --- | --- | --- | --- |
| `ring` | 0.17.14 | Apache-2.0 AND ISC (includes BoringSSL/OpenSSL-derived code notices per upstream `LICENSE`) | [github.com/briansmith/ring](https://github.com/briansmith/ring) |
| `aws-lc-rs` / `aws-lc-sys` | 1.18.1 / 0.45.0 | ISC AND (Apache-2.0 OR ISC) / multi-permissive (ISC, Apache-2.0, MIT, BSD-3-Clause, MIT-0) | [github.com/aws/aws-lc-rs](https://github.com/aws/aws-lc-rs) |
| `rustls-webpki` | 0.103.16 | ISC | [github.com/rustls/webpki](https://github.com/rustls/webpki) |
| `untrusted` | 0.7.1, 0.9.0 | ISC | [github.com/briansmith/untrusted](https://github.com/briansmith/untrusted) |
| `libloading` | 0.7.4, 0.8.9, 0.9.0, 0.9.1 | ISC | [github.com/nagisa/rust_libloading](https://github.com/nagisa/rust_libloading) |
| `inotify` / `inotify-sys` | 0.11.4 / 0.1.8 | ISC | [github.com/hannobraun/inotify-rs](https://github.com/hannobraun/inotify-rs) |
| `ego-tree` / `scraper` | 0.10.0 / 0.22.0 | ISC | [github.com/rust-scraper/ego-tree](https://github.com/rust-scraper/ego-tree), [github.com/causal-agent/scraper](https://github.com/causal-agent/scraper) |
| `json5` | 0.4.1 | ISC | [github.com/callum-oakley/json5-rs](https://github.com/callum-oakley/json5-rs) |
| `simple_asn1` | 0.6.4 | ISC | [github.com/acw/simple_asn1](https://github.com/acw/simple_asn1) |
| `webpki-roots` / `webpki-root-certs` | 0.26.11, 1.0.10 / 1.0.10 | CDLA-Permissive-2.0 | [github.com/rustls/webpki-roots](https://github.com/rustls/webpki-roots) |

---

## 4. Third-Party Notices for Local Speech Synthesis (Kokoro TTS)

Kokoro assets are downloaded only when requested. No model weights or voice
embeddings are redistributed in the DuDuClaw binary.

| Component | Copyright / author | License | Use |
| --- | --- | --- | --- |
| Kokoro-82M v1.1-zh weights and voice embeddings | hexgrad | Apache-2.0 | Request download from the pinned onnx-community conversion, revision `6cc0f0d2ebe369a68b0df87c2b65c1af8c0ac3e3` |
| misaki | hexgrad | Apache-2.0 | Modified Rust ports of `zh.py`, `zh_frontend.py`, and `tone_sandhi.py`; model vocabulary; request-downloaded English `us_gold.json`, revision `fba1236595f2d2bf21d414ba6e57d25256afada3` |
| PaddleSpeech | Copyright (c) 2021 PaddlePaddle Authors. All Rights Reserved. | Apache-2.0 | Modified frontend and tone-sandhi algorithms, via misaki |
| jieba-rs 0.11.0 | messense and contributors | MIT | Chinese word segmentation; MIT dictionary downloaded on request, pinned revision `c6092233987bc6b25efb87f9685226456e8d987b` |
| pinyin 0.10.0 | mozillazg and contributors | MIT | Character-to-pinyin conversion |
| ort 2.0.0-rc.12 | pyke.io and contributors | MIT OR Apache-2.0 | Existing workspace dependency, now also used directly by gateway |

Upstream sources:

- [Kokoro-82M v1.1-zh](https://huggingface.co/hexgrad/Kokoro-82M-v1.1-zh)
- [Pinned ONNX conversion](https://huggingface.co/onnx-community/Kokoro-82M-v1.1-zh-ONNX/tree/6cc0f0d2ebe369a68b0df87c2b65c1af8c0ac3e3)
- [misaki](https://github.com/hexgrad/misaki)
- [PaddleSpeech](https://github.com/PaddlePaddle/PaddleSpeech)
- [jieba-rs](https://github.com/messense/jieba-rs)
- [pinyin](https://github.com/mozillazg/rust-pinyin)

The ported Rust files identify their sources and modifications in their headers.
The Apache-2.0 license text is included at
`crates/duduclaw-gateway/src/tts_kokoro/LICENSE-APACHE`.

---

## 5. On-Demand Image Segmentation Models (`duduclaw-pets`)

Segmentation model weights are downloaded only when requested by the user and
are verified against pinned SHA-256 digests (`crates/duduclaw-pets/src/segmentation.rs`).
No model weights are redistributed in the DuDuClaw binary.

| Component | Upstream | License | Pinned Source |
| --- | --- | --- | --- |
| BiRefNet-general-lite (`birefnet-general-lite.onnx`) | Peng Zheng et al. (`ZhengPeng7/BiRefNet`) / `onnx-community/BiRefNet_lite` | MIT | HuggingFace commit `de15b22ba131738a16dff04aab8bdf8dc32e3ac1` |
| silueta (`silueta.onnx`) | Daniel Gatis (`danielgatis/rembg`, U^2-Net) | Apache-2.0 | GitHub release tag `v0.0.0` |
