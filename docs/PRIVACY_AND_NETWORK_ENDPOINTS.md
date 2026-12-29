# Privacy and Outbound Network Endpoints

This technical reference documents every outbound network connection that
DuDuClaw may initiate to Dudu Technology Ltd. infrastructure or release feeds,
what fields are transmitted, how often connections occur, and how operators can
disable optional transmissions. It serves as the in-repository engineering
reference for aligning external privacy notices with actual runtime behavior.

---

## 1. OpenSource Edition (Zero Phone-Home)

When no commercial `license.json` file is installed (`OpenSource` tier, the
default), the DuDuClaw gateway makes **zero** outbound connections to
`api.duduclaw.dudustudio.monster`:

- License refresh, CRL polling, revision probing, distributor notice/brand
  fetching, and the managed MFA email relay are all inactive.
- No usage telemetry, analytics, crash reports, prompts, or conversation data
  are transmitted to Dudu Technology Ltd.
- Outbound traffic in OpenSource mode is limited to services explicitly
  configured or invoked by the operator (such as AI model providers, messaging
  channels, external MCP servers, or on-demand model/skill downloads).

---

## 2. Paid License Control-Plane Endpoints (`https://api.duduclaw.dudustudio.monster`)

When a paid `license.json` is installed (and unless overridden by an operator-
configured issuer via `DUDUCLAW_CONTROL_URL`), the gateway communicates with
the licensing control plane over HTTPS (`TLS`, pinned public-IP transport,
no redirects).

### 2.1 Automatic Background Endpoints (5 Gateway Endpoints)

| # | Method & Path | Cadence | Purpose | Transmitted Fields |
|---|---|---|---|---|
| 1 | `POST /v1/license/refresh` | Per tier policy in `features.toml` (default: every **7 days** for paid tiers); also triggered when `/v1/license/rev` detects a revision change or via manual sync | Renew the Ed25519-signed license payload and verify subscription status | `subscription_id`, `machine_fingerprint`; optionally one-time macOS `migration_proof` (see §4) |
| 2 | `GET /v1/license/crl` | Every **24 hours** | Fetch the issuer-signed Certificate Revocation List (CRL) | None (standard HTTPS `GET`) |
| 3 | `POST /v1/license/rev` | First probe 2–5 min after start, then every **30 minutes** (±5 min jitter); 24 h retry on `404`; exponential backoff up to 6 h on transient errors | Advisory unsigned revision-hint probe to detect license updates early without sending full license payloads | `subscription_id`, `machine_fingerprint` |
| 4 | `POST /v1/license/distributor-notice` | 60 s after start, then every **6 hours** | Fetch the Ed25519-signed distributor notice shown on the Dashboard About page | License proof + random nonce |
| 5 | `POST /v1/license/distributor-brand` | 60 s after start, then every **6 hours** | Fetch the Ed25519-signed distributor product name and logo assets for distributor-issued subscriptions | License proof + random nonce |

*Note on graceful degradation*: All background license loops are best-effort.
If the control plane is unreachable, the existing signed license continues to
operate through its offline grace period; upon expiration, commercial modules
deactivate while the Apache-2.0 core continues running without interruption.

### 2.2 Operator-Initiated CLI Endpoints (Never Polled Automatically)

- `POST /v1/license/rebind` — Invoked only when an operator runs
  `duduclaw license rebind` to transfer a license binding to a new machine
  fingerprint.
- `GET` / `POST /v1/license/status` — Invoked only when an operator runs
  `duduclaw license status` to inspect remote subscription status.

---

## 3. Managed Email MFA Relay (`https://api.duduclaw.dudustudio.monster`)

For eligible paid, non-NFR deployments that enable email-based MFA without
configuring their own SMTP server, the gateway can deliver one-time MFA codes
through the managed relay (`crates/duduclaw-gateway/src/mfa_email/transport.rs`):

- **Transport hardening**: Hard-pinned to
  `https://api.duduclaw.dudustudio.monster` on TCP port 443 with public-IP DNS
  verification, `no_proxy`, and redirects disabled. Environment variables such
  as `DUDUCLAW_CONTROL_URL` and `HTTPS_PROXY` are ignored.
- **Endpoints**:
  1. `POST /api/v1/relay/enroll/challenge` — Obtain a one-time enrollment
     challenge for the subscription.
  2. `POST /api/v1/relay/enroll` — Submit the signed license,
     `machine_fingerprint`, challenge, timestamp, and Ed25519 installation-key
     signature (rate-limited to 1 enrollment attempt per hour, persisted across
     restarts). Resulting relay credentials are stored owner-only in
     `<home>/state/mfa-relay.json` (Unix `0600`, macOS extended ACLs rejected,
     Windows private DACL).
  3. `POST /api/v1/relay/mfa-email` — Deliver a one-time code email. Request
     body contains only recipient email address, OTP code, and locale, signed
     via HMAC (the license file is not re-transmitted).
- **Opt-out**: Configure your own SMTP server or disable email MFA; the relay
  is never contacted when operator SMTP is configured or MFA email is unused.

---

## 4. macOS Legacy Fingerprint Migration (`hostname` / `IOPlatformUUID`) and `auto_binding_update`

- **Current macOS fingerprint format**: `macos-uuid-v2:<32 hex chars>`, derived
  solely from `IOPlatformUUID` via one-way hashing (does **not** include the
  machine hostname).
- **Legacy migration proof**: Installations migrating from an older
  hostname-based binding may transmit a one-time migration proof containing the
  Mac's `IOPlatformUUID` and `hostname` over HTTPS to `/v1/license/refresh`
  solely to prove machine continuity during that request. The client does not
  write these raw fields to logs or disk, and the control plane does not retain
  them after verification.
- **How to disable (`auto_binding_update`)**: Set the following in
  `~/.duduclaw/config.toml`:

  ```toml
  [license]
  auto_binding_update = false
  ```

  This setting is **fail-closed** and re-read on every request without
  restarting the gateway: if `config.toml` is missing, unreadable, contains
  invalid TOML, or sets `auto_binding_update` to a non-boolean value, the
  migration proof is **not** transmitted and the installation uses the manual
  rebind/approval workflow instead.

---

## 5. Desktop Application Updater (`src-tauri`)

The optional Tauri desktop wrapper (`src-tauri/tauri.conf.json` and
`src-tauri/src/updater.rs`) checks for signed desktop shell updates:

- **Endpoint**:
  `https://github.com/zhixuli0406/DuDuClaw/releases/download/desktop-updater/latest.json`
- **Cadence**: Checked shortly after desktop app launch, then every
  **6 hours**, and on demand when the user clicks "Check for Updates" in the
  system tray menu.
- **Data transmitted**: Standard HTTPS `GET` to GitHub Releases (no license
  key, no machine fingerprint, no user data). Downloaded update bundles are
  verified against the embedded minisign public key before staging.
- **How to disable**: The standalone CLI/gateway binary (`duduclaw`) does not
  run the Tauri updater. For the desktop shell, air-gapped or high-sensitivity
  deployments can completely disable the 30-second startup check, 6-hour
  background polling/downloads, and quit-time auto-install using any of:
  1. Environment variable `DUDUCLAW_DISABLE_AUTO_UPDATE=1` (highest precedence;
     accepts `1`, `true`, `yes`, or `on`);
  2. `~/.duduclaw/desktop.json` containing `"auto_update": false`; or
  3. `~/.duduclaw/config.toml` under `[desktop]` with `auto_update = false`.

---

## 6. Operator-Triggered Optional Endpoints

The following external endpoints are contacted **only** when explicitly enabled
or invoked by the operator:

- **AI model providers & messaging channels**: Only the APIs and webhooks
  configured by the operator in `config.toml` / Dashboard.
- **Local model & TTS asset downloads**: On-demand downloads of pinned open-
  source weights (for example Kokoro-82M TTS or ONNX NER models from
  HuggingFace) only when explicitly requested.
- **Skill Hub search (`clawhub.ai`)**: Contacted only when the operator invokes
  skill discovery against the remote hub.

---

## 7. Privacy & Security Contacts

- **General & Privacy Inquiries**: `info@dudustudio.monster`
- **Security Vulnerability Reports**: `security@dudustudio.monster` (see
  [SECURITY.md](../SECURITY.md))
