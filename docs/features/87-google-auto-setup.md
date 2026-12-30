# Google Account Auto-Setup & Step-Card Guided Onboarding (Planned for v1.90.0)

> Planned for `v1.90.0` (Pre-Release Specification — not available in `v1.89.0`) · [繁體中文](zh-TW/87-google-auto-setup.md) · [日本語](ja-JP/87-google-auto-setup.md)

> **Status: Planned Pre-Release specification (`RM-247`); underlying components are implemented on an independent branch, while default desktop wizard wiring (`autoBuilderRuntime`) and acceptance remain pending. Not available in the current `v1.89.0` release.**
>
> The current mainline release is `v1.89.0`. The underlying `RM-247` components—four native Tauri IPC commands (`google_headed_browser_*`), `tauriHeadedLauncher`, `autoBuilderRuntime`, gateway onboarding handlers, and the Enterprise handoff card—are implemented on an independent branch targeting `v1.90.0`, whereas the default desktop entry (`GoogleIntegrationPage` opening `GoogleSetupWizard`) has not yet injected `autoBuilderRuntime` (it defaults to the legacy bridge and shows a preview when unavailable). These capabilities are not enabled in `v1.89.0`; official availability awaits default desktop entry wiring, completed acceptance testing, and the `v1.90.0` release announcement.

Google Account Auto-Setup (`RM-247`) streamlines connecting DuDuClaw to a customer-owned Google Cloud OAuth Client App. Instead of navigating dozens of Google Cloud Console menus by hand, desktop users—once the default desktop entry is wired—can run a locally isolated headed Chromium-family browser that automates project selection, API enablement, and OAuth client creation while handing control back to the operator for Google sign-in, two-factor authentication (2FA), OAuth consent/policy acceptance, any billing or organization confirmation, and final OAuth authorization. Server and headless deployments receive a synchronized step-by-step card guide with a Zero-Exposure `client_secret_*.json` dropzone.

For current `v1.89.0` Google integration procedures, see [Google setup SOP](../guides/google-setup.md), [Google Workspace integration](../guides/google-workspace.md), [Enterprise personal Google connections](../guides/google-personal-connections.md), and [Personal vs. Enterprise editions](../guides/editions.md).

## 1. Document Status & Release Scope

All routes, RPC namespaces, state transitions, and Tauri IPC commands documented below describe the `RM-247` architecture implemented on an independent branch targeting `v1.90.0` (with default desktop wizard `autoBuilderRuntime` injection still pending) and are not available in `v1.89.0`.

| Target Version | Roadmap ID | Scope | Current Status |
|---|---|---|---|
| `v1.89.0` | Current mainline | Existing manual Google OAuth setup wizard, Enterprise personal connections, Service Account delegation, and Apps Script bridge | Shipped (`RM-247` not included) |
| `v1.90.0` | `RM-247` (WP1–WP4) | Persistent 8-step gateway onboarding state (`google.onboarding.*`, `google.client.import_json`, `google.personal_accounts.*`), 3 `entryMode` entry cards, headed browser auto-builder with 3 human checkpoints, JSON dropzone, and fail-closed Enterprise handoff card (default `GoogleIntegrationPage` -> `GoogleSetupWizard` `autoBuilderRuntime` wiring pending) | Planned / Pre-Release (not available in `v1.89.0`) |
| `v1.90.0` | `RM-247` (WP5) | Native Tauri desktop headed browser launcher (`google_headed_browser_*` 4 IPC commands), closed `BrowserFamily` enum, `main`-window-only ACL, normalized URL allowlist, and Unix `O_NOFOLLOW` downloads wipe | Planned / Pre-Release (not available in `v1.89.0`) |

## 2. Design Goals & Headed Browser Onboarding Flow

### 2.1 Entry Modes, Callback Rules & Desktop Wiring Status

Setting up Google Workspace OAuth manually requires creating or selecting a Google Cloud project, enabling 8–10 APIs, configuring the Google Auth Platform consent screen, registering callback Redirect URIs, and importing a `client_secret_*.json` file. `RM-247` automates repetitive steps locally without ever sending Google credentials to vendor servers or LLM conversations:

- **Entry mode 1 — `reuse_existing` (`preflight_reuse_check`)**: Before launching a browser, the wizard checks whether a valid OAuth client is already stored in the customer's gateway. When an app already exists, users reuse it directly for OAuth authorization or adding another Personal account instead of creating duplicate Google Cloud projects.
- **Entry mode 2 — `desktop_auto` (Desktop Headed Browser Auto-Setup)**: When `autoBuilderRuntime` is injected into `GoogleSetupWizard` on DuDuClaw Desktop, a dedicated headed Chromium-family session runs in the `user-headed-oauth-builder` isolation domain—physically isolated from AI employee `computer_use_sessions`, Docker sandboxes, and LLM vision loops. Note that in the current implementation branch, `GoogleIntegrationPage` opens `GoogleSetupWizard` without injecting `autoBuilderRuntime` yet (defaulting to the legacy `google-onboarding-bridge.ts` probe and showing a preview when unavailable); wiring the default desktop entry remains a pending convergence item. Automation locks the dynamic GCP Project ID before creation, enables the 8 core Google Workspace APIs (`gmail.googleapis.com`, `calendar-json.googleapis.com`, `sheets.googleapis.com`, `drive.googleapis.com`, `docs.googleapis.com`, `slides.googleapis.com`, `forms.googleapis.com`, `tasks.googleapis.com`, plus optional `chat.googleapis.com` and `meet.googleapis.com`), forces `hl=en` on the OAuth client creation page for deterministic selectors, selects the AI-powered agent option, and registers all three callback Redirect URIs (`/api/mcp/oauth/callback`, `/api/me/google/callback`, `/api/login/google/callback`).
- **Three human-only checkpoints**: The auto-builder pauses and hands control to the human only at `google_signin` (account sign-in, 2FA, and any billing or organization prompts), `oauth_consent` (Google Auth Platform policy and audience confirmation), and `oauth_authorization` (final live OAuth consent, decoupled from credential import so stored credentials are never misreported as connected).
- **Entry mode 3 — `external_stepper` (External Step-Card Guide & JSON Dropzone)**: On self-hosted or headless web servers—or when the headed builder degrades to step cards (`degraded_to_step_cards`) or the user switches manually after a failure—the wizard presents synchronized step-by-step cards with pre-built Google Cloud Console links and a `client_secret_*.json` dropzone (with an optional paste-JSON textarea). For manual `web` JSON import, the Home callback (`/api/mcp/oauth/callback`) is always required, the member callback (`/api/me/google/callback`) is required in Enterprise edition, and the company Sign-In callback (`/api/login/google/callback`) is required in Enterprise edition when a `public_url` is configured (other callbacks are recommended to pre-register). Manual `installed` JSON import is accepted only in Personal edition when `public_url` is unset or blank with no config error, running on loopback with `allow_installed` enabled and loopback redirect URIs.
- **Secondary non-OAuth Enterprise alternatives**: Separately from the three OAuth `entryMode` paths, Enterprise administrators can choose Service Account domain-wide delegation or the Apps Script bridge from secondary entry options when company policy prohibits interactive OAuth clients.

### 2.2 End-to-End Architecture & Control Flow

```mermaid
flowchart TB
    subgraph HUMAN["Human Operator (3 Human-Only Checkpoints)"]
        U["Sign-in, 2FA, OAuth Consent, and Final OAuth Approval"]
    end

    subgraph DESKTOP["DuDuClaw Desktop App (main Window Only)"]
        UI["GoogleSetupWizard (when autoBuilderRuntime is wired) & Step Cards"]
        SM["Auto-Builder State Machine (Zero-Exposure Capture)"]
        IPC["Tauri Native Launcher (4 google_headed_browser_* IPC Commands)"]
    end

    subgraph BROWSER["Isolated Headed Browser (user-headed-oauth-builder)"]
        CDP["Loopback CDP (127.0.0.1 ephemeral port >= 1024)"]
        DIR["Atomic 0700 Temp Profile & Downloads Dir"]
    end

    subgraph GATEWAY["Customer-Owned Trusted Gateway (/api/google/onboarding/*)"]
        API["Admin REST & RPC Gate (google.onboarding.*, google.client.import_json)"]
        STORE["Encrypted Credential Store & 0600 Onboarding State"]
    end

    U -->|"Interactive auth & policy confirmation"| BROWSER
    UI -->|"Selects desktop_auto, external_stepper, or reuse_existing"| SM
    SM -->|"Closed BrowserFamily enum only"| IPC
    IPC -->|"Command::new argv (no shell)"| BROWSER
    SM -->|"Loopback ws://127.0.0.1 control"| CDP
    DIR -->|"Reads client_secret JSON then wipes downloads"| SM
    SM -->|"Loopback HTTP or customer HTTPS import (masked summary returned)"| API
    UI -->|"External JSON dropzone import to customer gateway"| API
    API -->|"Zeroizing parse & encrypted save"| STORE
```

## 3. Zero-Exposure Security Model & Tauri Native Launcher Defenses

### 3.1 Zero-Exposure Trust Boundaries & Dual-Side Secret Redaction

`RM-247` enforces clear separation between three trust boundaries—(a) vendor servers and LLM conversations, (b) the customer-owned trusted Gateway, and (c) response summaries, persisted state, and diagnostic logs:

- **Strict non-exposure to vendor servers, LLM history, logs, and state files**: Plaintext OAuth `client_secret` values (including `GOCSPX-...`), Refresh/Access Tokens (`1//...`), `Authorization` headers (including `Basic` and `Bearer`), `Proxy-Authorization`, `Cookie`, and `Set-Cookie` headers are never sent to vendor servers, never returned to frontend logs, never written to LLM conversation history, never persisted in `google-onboarding-state.json` (`0600`), and never collected by asking the user to paste secrets into chat prompts.
- **Customer-owned trusted Gateway import & UI exceptions**: During import (`google.client.import_json` / `POST /api/google/onboarding/import-json`), the TypeScript client reads `payload.clientSecret`, serializes it as `client_secret` inside the JSON, and sends it as `json_content` to the customer's own trusted Gateway (over loopback HTTP or customer-hosted HTTPS). The gateway enforces a 64 KiB raw JSON size cap, pins `auth_uri` and `token_uri` to official Google HTTPS endpoints, rejects Service Account JSON with guidance to delegation, wraps `client_secret` in `Zeroizing<String>`, rejects imports without writing credentials while an uncertain-revoke safety lock is active, and encrypts the secret at rest only after all checks pass. Import responses return `Cache-Control: no-store` with the full public `client_id` (also displayed in the Dropzone UI) and `client_secret_masked`, from which the frontend derives `secretLast4`; only when a user explicitly expands the optional paste-JSON field in `GoogleClientJsonDropzone` does the input box show the raw JSON they paste in.
- **Compile-time driver prohibition**: The headed browser `BrowserDriver` interface types `screenshot`, `captureScreenshot`, `capturePageSnapshot`, `getOuterHtml`, and `readDomText` as `never` so visual or raw-text capture paths cannot accidentally read a one-time OAuth secret.
- **Dual-side redaction & wire guard**: Both TypeScript (`containsSensitiveWireData` and `redactLauncherText`) and Rust (`redact_sensitive_text`) reject sensitive wire keys fail-closed and redact `GOCSPX-`, `Bearer`, `Authorization: Basic`, `Proxy-Authorization:`, multi-pair `Cookie:`, `Set-Cookie:`, `1//` refresh tokens, and JSON secret string fields before returning errors or writing diagnostics.

### 3.2 Closed Browser Launch Contract & Four Native Tauri IPC Commands

To eliminate arbitrary local executable injection, neither TypeScript nor Rust accepts arbitrary local executable file paths: `preferred_browser_executable` and `browser_executable` are permanently forbidden and removed from the wire contract. Callers may only pass the closed `BrowserFamily` enum (`chrome`, `chromium`, `edge`, `brave`, `arc`), and the Rust launcher resolves binaries strictly from OS-fixed standard install paths using direct `Command::new` argument arrays with zero shell invocation (`sh -c` and `cmd /C` are never used).

| Tauri IPC Command | Accepted Input Contract | Security Gates Enforced |
|---|---|---|
| `google_headed_browser_probe` | Empty JSON object `{}` or `null` (`HeadedBrowserProbeRequest`) | `main`-window-only ACL (`window.label() == "main"`, `mascot` excluded); `tauri::ipc::Request` with runtime `deny_unknown_fields`; read-only probe returning `supported`, `browser_family`, `platform`, and `reason` without local executable paths |
| `google_headed_browser_launch` | `initial_url`, `isolation_domain`, `headless`, `enforce_dir_mode_0700`, `preferred_browser_family` (closed `BrowserFamily` enum) | `main`-window-only ACL (`mascot` excluded); runtime `deny_unknown_fields`; enforces `isolation_domain == "user-headed-oauth-builder"` and `headless == false`; normalized HTTPS URL allowlist (`console.cloud.google.com` or approved `accounts.google.com` paths, no non-default ports, no userinfo/`@`, no surrounding whitespace); `MAX_CONCURRENT_SESSIONS = 1` (`session_limit_reached`); loopback-only CDP (`127.0.0.1`, port `>= 1024`, no query/fragment) |
| `google_headed_browser_cdp_endpoint` | `session_id` (`HeadedBrowserCdpEndpointRequest`) | `main`-window-only ACL (`mascot` excluded); runtime `deny_unknown_fields`; exact `session_id` verification (rejects `..` traversal); verifies active loopback `ws://127.0.0.1:<port>/devtools/...` endpoint without query, fragment, or credentials |
| `google_headed_browser_cleanup` | `session_id`, optional `cleanup_mode`, optional `reason` (`HeadedBrowserCleanupRequest`; TypeScript standard caller always sends `cleanup_mode = "secure_wipe_and_remove"`) | `main`-window-only ACL (`mascot` excluded); runtime `deny_unknown_fields`; Rust validates `cleanup_mode == "secure_wipe_and_remove"` whenever any non-`null` `Some` value is supplied (including empty string, which is rejected); terminates child process; two-pass overwrite + `sync_all` on non-empty regular files under `downloads/` (0-byte files unlinked directly) with Unix `O_NOFOLLOW` and `dev`/`ino` checks, plus `remove_dir_all` on the remaining session root/profile; also hooked into `RunEvent::ExitRequested` and `Drop` |

Additional launcher hardening and cleanup boundaries:

- **Capability & window boundary**: `src-tauri/capabilities/google-headed-browser.json` scopes all four permissions strictly to `"windows": ["main"]` (excluding `"mascot"`), reinforced by Rust-side `window.label() != "main"` fail-closed checks.
- **Strict IPC deserialization**: Every command inspects `tauri::ipc::Request` directly, rejecting `InvokeBody::Raw` binary payloads and any unknown, path, or secret field via `#[serde(deny_unknown_fields)]`.
- **Platform-accurate `O_NOFOLLOW`, `downloads/` wipe scope & honest accounting**: Unix symlink protection uses exact target ABI flags—macOS `0x0100`, Linux `x86_64`/`x86` `0x20000`, and Linux `aarch64` `0x8000` (not `0x10000`, which is `O_DIRECT` on arm64 Linux)—with `compile_error!` fail-closed on unlisted Unix targets. Atomic `0700` directory creation (`DirBuilderExt::mode(0o700)`) prevents umask exposure. In the state machine `finally` block, `driver.close()` runs only when `browserLaunched` is true and never overwrites the primary run outcome; native launch failures after temp-dir creation (such as CDP port reservation or spawn failure), launcher CDP connection failures calling `cleanup`, and `RunEvent::ExitRequested` / `Drop` hooks handle cleanup separately. Two-pass overwrite + `sync_all` covers non-empty regular files in `downloads/` (empty files unlink directly and increment `files_wiped`), while the remaining session directory (including browser `profile/`) is removed with `remove_dir_all`. Accordingly, `files_wiped` counts successfully wiped/unlinked download files and does not by itself guarantee two-pass overwrite of the entire root directory.

### 3.3 Auto-Setup & Step-Card State Lifecycle

```mermaid
stateDiagram-v2
    [*] --> PreflightReuse: "Inspect stored OAuth client"
    PreflightReuse --> AwaitOAuthAuth: "Reuse existing client (no browser launched)"
    PreflightReuse --> LaunchHeadedBrowser: "Start new setup with closed BrowserFamily"
    LaunchHeadedBrowser --> AwaitGoogleSignin: "Loopback CDP and 0700 dir ready"
    LaunchHeadedBrowser --> StepCardsFallback: "Auto-degrade when fallback handler is wired and autoDegraded = true"
    LaunchHeadedBrowser --> Failed: "Unconverted launch error (no fallback callback or general launch Error)"
    AwaitGoogleSignin --> ProjectAndApis: "Human finishes sign-in and 2FA"
    AwaitGoogleSignin --> StepCardsFallback: "Auto-degrade on sign-in timeout"
    AwaitGoogleSignin --> SecureCleanup: "User cancels"
    ProjectAndApis --> AwaitOAuthConsent: "Project ID locked and APIs enabled"
    ProjectAndApis --> StepCardsFallback: "Auto-degrade on quota exceeded or selector drift"
    ProjectAndApis --> Failed: "Unexpected project or API failure"
    AwaitOAuthConsent --> ZeroExposureCapture: "Human confirms OAuth consent"
    AwaitOAuthConsent --> StepCardsFallback: "Auto-degrade on consent timeout"
    AwaitOAuthConsent --> SecureCleanup: "User cancels"
    ZeroExposureCapture --> AwaitOAuthAuth: "Imported to customer gateway (masked summary) and downloads wiped"
    ZeroExposureCapture --> Failed: "ZeroExposureError such as DOWNLOAD_TIMEOUT"
    AwaitOAuthAuth --> Completed: "Live OAuth verification succeeded"
    AwaitOAuthAuth --> StepCardsFallback: "Auto-degrade on OAuth timeout"
    AwaitOAuthAuth --> SecureCleanup: "User cancels"
    Failed --> StepCardsFallback: "User manually switches to step cards"
    Failed --> SecureCleanup: "Close browser if launched"
    StepCardsFallback --> SecureCleanup: "Close browser if launched"
    Completed --> SecureCleanup: "Close browser if launched (no-op on reuse)"
    SecureCleanup --> [*]: "Confirm cleanup result (process_terminated, temp_dir_removed, files_wiped)"
```

`ZeroExposureCapture` never transitions directly to `Completed`: credential import and live OAuth authorization remain strictly decoupled so `credentials_stored_awaiting_oauth` is never falsely reported as `connected`. Only explicit `autoDegraded == true` errors (such as human timeouts or quota blocks) automatically transition to `StepCardsFallback`, whereas general `ZeroExposureError` failures (such as `DOWNLOAD_TIMEOUT`) or unconverted launch errors enter `Failed` and offer a manual switch to step cards. In the state machine `finally` block, `driver.close()` runs when `browserLaunched` is true without overwriting the primary result, while native launch failures, launcher CDP connection failures, and exit/`Drop` hooks invoke cleanup separately.

## 4. Personal vs. Enterprise Role Boundaries & Ownership

### 4.1 Edition RBAC & Enterprise Handoff Matrix

`RM-247` enforces strict separation between Personal self-service onboarding and Enterprise administrator-managed handoff, with fail-closed role verification on both the gateway and the frontend (`useAuthStore`):

| Edition / Role | Permitted Onboarding Actions | Primary UI Entry & Routes | Credential & Handoff Visibility | Fail-Closed Guard |
|---|---|---|---|---|
| **Personal Edition (Owner)** | Self-service Desktop auto-setup, External step cards, JSON dropzone (`web` JSON, or `installed` JSON only when `public_url` is unset or blank with no config error, on loopback with `allow_installed` and loopback redirect URIs), multi-account management (`google.personal_accounts.*`) | Onboarding wizard & personal account switcher | Sees full public `client_id` and masked `secretLast4` / `client_secret_masked`; never sees plaintext `client_secret` in responses or logs (optional paste box displays only user-pasted text) | `GoogleEnterpriseHandoffCard` returns `null` when `edition !== "enterprise"`; rejects unknown RPC methods |
| **Enterprise Edition (Admin)** | Creates or imports the shared company `web` OAuth client (`installed` JSON rejected fail-closed), locks the shared GCP Project ID, reads the enterprise account view via `google.personal_accounts.list` (`GET /api/google/onboarding/accounts`), copies the member onboarding link, and hands off to Google Chat setup (`/manage/channels?channel=googlechat&projectId=...`) | Admin setup wizard, Enterprise Handoff Card, `/manage/channels` | Sees public `client_id`, masked `secretLast4`, locked Project ID, and GCP Console links restricted to `https://console.cloud.google.com`; never receives plaintext secret back | Requires authenticated `user.role === "admin"`; `google.personal_accounts.list` returns an enterprise view, while write branches (`connect_start`, `set_default`, `bind_agent`, `remove`) are blocked by `!is_personal` (`personal_edition_only`) |
| **Enterprise Edition (Member / Manager)** | Authorizes their own Google account against the company's configured OAuth client and confirms per-purpose consent scopes | Read-only member handoff card, `/me/connections`, and `/me/google/authorize` ticket flow | Sees read-only connection instructions and personal connection status; **never** receives admin GCP credentials, admin links, or client JSON management actions | `isAdmin = user.role === "admin" && isAdminProp !== false`; passing `isAdmin={true}` can never escalate `employee` or `manager` to administrator |
| **Unauthenticated (`user === null`)** | None | Login screen only | Zero Enterprise readiness status, zero Project IDs, zero `/me/connections` handoff cards | `if (edition !== "enterprise" \|\| !user) return null` (strict fail-closed rendering) |

### 4.2 Vendor vs. Customer Google Cloud Project Ownership

DuDuClaw is developed and maintained by **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** When users or Enterprise administrators run `RM-247`, every Google Cloud project, OAuth Client App, consent screen, and API quota created or selected lives exclusively inside the customer's or enterprise's own Google account.

- **No shared vendor OAuth credentials**: **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** does not embed shared multi-tenant OAuth client secrets into DuDuClaw and never proxies customer Google refresh tokens through vendor servers.
- **Customer sovereignty & blast-radius isolation**: Each individual or enterprise controls its own Google Cloud IAM permissions, OAuth audience (Internal vs. External), revocation, and audit logs directly inside Google Cloud Console.

## 5. Troubleshooting Common Failures

| Symptom / Diagnostic Code | Likely Cause | Recommended Action |
|---|---|---|
| `browser_not_found` or `unsupported_platform` | No supported Chromium-family browser (`chrome`, `chromium`, `edge`, `brave`, `arc`) is installed at a standard OS location, or the gateway is running on a headless web server. | Install a supported desktop browser and retry probe, or switch directly to `external_stepper` (External Step-Card Guide + `client_secret_*.json` dropzone). |
| `oauth_admin_policy_enforced`, `gcp_project_quota_exceeded`, or `gcp_project_inaccessible` | Google Workspace organization policies restrict unverified apps or GCP project creation, or the account reached its project quota. | Ask the Google Workspace Admin to trust the app or grant project-creation permission, select an existing approved GCP Project ID, or use the secondary Enterprise Service Account delegation path. |
| `gcp_page_timeout`, `gcp_account_mismatch`, or `DOWNLOAD_TIMEOUT` | Google sign-in or 2FA timed out, a different Google account was signed in, or `client_secret_*.json` download timed out (`ZeroExposureError`). | Human-checkpoint timeouts (`autoDegraded == true`) automatically degrade to Step Cards (`degraded_to_step_cards`); general `ZeroExposureError` failures (such as `DOWNLOAD_TIMEOUT`) enter `failed` and let you manually switch to Step Cards. Confirm `authuser` and continue with the saved Project ID where available. |
| `oauth_access_denied`, `oauth_invalid_scope`, or Testing user cap | The OAuth consent screen is in External Testing mode without the user listed as a Test User, or a required Redirect URI for the current edition/deployment mode is missing. | Add the account under Google Auth Platform Audience test users (or set Internal for Google Workspace), verify required callback URIs (Home `/api/mcp/oauth/callback`; plus Enterprise `/api/me/google/callback` and `public_url` `/api/login/google/callback`), and re-authorize. |
| Flow cancelled mid-way or `session_limit_reached` | The user cancelled onboarding or closed the window while the single active headed browser slot (`MAX_CONCURRENT_SESSIONS = 1`) was still occupied. | `google_headed_browser_cleanup` (TS passes `secure_wipe_and_remove`), `RunEvent::ExitRequested`, and `Drop` terminate the browser, wipe `downloads/` files, and remove the `0700` session root. Check `process_terminated`, `temp_dir_removed`, and `files_wiped` before starting a new session. |

## 6. Honest Verification Status & Not-Verified Items

Verification evidence is strictly separated by commit and branch: (a) WP5 R2 (`d3da64395` on `feat/v190-rm247-wp5-tauri-launcher`) recorded TypeScript type checking (`tsc --noEmit`), 30 Vitest suites (374/374 tests), frontend production build, `check_spawn_inventory.py`, and `gitleaks`; (b) WP5 R3 (`17063972f`) received cross-vendor blind static diff review (`GO`) covering only its 2-file diff and diff `gitleaks` scan (and does not contain these documentation scripts); (c) this independent documentation branch (`docs/v190-rm247-google-auto-setup-trilingual-docs`) is verified by the pure-Python contract checker and regression test suite under zero-Cargo and zero-Node rules.

The following items are **Not Verified** yet and must be completed before any `v1.90.0` release sign-off:

1. **Deferred `duduclaw-gateway` targeted Cargo unit tests**: The three targeted `duduclaw-gateway` unit test groups (`google_onboarding`, `personal_accounts`, `model_tier::primitive_parity_tests`) have not yet been executed and await cloud CI or single-slot local Cargo verification.
2. **Deferred `src-tauri` Cargo compile and unit tests**: `cargo check --tests` and `google_headed_browser::tests` under `src-tauri/` have not yet been executed in this zero-Cargo pass and await single-slot Cargo verification.
3. **Live Google Workspace Enterprise Admin end-to-end test**: End-to-end onboarding and member handoff have not yet been live-tested against an isolated real Google Workspace Enterprise Admin test tenant.
4. **Default desktop wizard entry wiring & physical Windows/Linux desktop headed browser tests**: Injecting `autoBuilderRuntime` into the default `GoogleIntegrationPage` -> `GoogleSetupWizard` desktop entry has not yet been wired or end-to-end verified, and physical Windows/Linux desktop headed browser discovery, loopback CDP launch, process termination, and secure `downloads/` wiping (including real Linux `aarch64` `O_NOFOLLOW = 0x8000` and Windows file-handle release) have not yet been verified on physical hosts.
5. **Owner hands-on acceptance and release sign-off**: The product owner has not yet performed hands-on acceptance testing or approved `v1.90.0` for release.
