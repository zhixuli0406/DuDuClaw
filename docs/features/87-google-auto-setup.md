# Google Account Auto-Setup & Step-Card Guided Onboarding (Planned for v1.90.0)

> Planned for `v1.90.0` (Pre-Release Specification — not available in `v1.89.0`) · [繁體中文](zh-TW/87-google-auto-setup.md) · [日本語](ja-JP/87-google-auto-setup.md)

> **Status: Planned and locally implemented Pre-Release specification (`RM-247`). Not available in the current `v1.89.0` release.**
>
> The current mainline release is `v1.89.0`. The headed browser auto-setup flow, step-card fallback, Enterprise handoff card, and native Tauri launcher described in this document belong to `RM-247`, scheduled for `v1.90.0`. These capabilities are not enabled in `v1.89.0`; official availability is governed by the `v1.90.0` release announcement and completed acceptance testing.

Google Account Auto-Setup (`RM-247`) streamlines connecting DuDuClaw to a customer-owned Google Cloud OAuth Client App. Instead of navigating dozens of Google Cloud Console menus by hand, desktop users run a locally isolated headed Chromium-family browser that automates project selection, API enablement, and OAuth client creation while handing control back to the human for Google sign-in, two-factor authentication (2FA), OAuth consent/policy acceptance, and final OAuth authorization. Server and headless deployments receive a synchronized step-by-step card guide with a Zero-Exposure `client_secret_*.json` dropzone.

For current `v1.89.0` Google integration procedures, see [Google setup SOP](../guides/google-setup.md), [Google Workspace integration](../guides/google-workspace.md), [Enterprise personal Google connections](../guides/google-personal-connections.md), and [Personal vs. Enterprise editions](../guides/editions.md).

## 1. Document Status & Release Scope

All routes, RPC namespaces, state transitions, and Tauri IPC commands documented below reflect the locally reviewed `RM-247` implementation targeting `v1.90.0` and are not available in `v1.89.0`.

| Target Version | Roadmap ID | Scope | Current Status |
|---|---|---|---|
| `v1.89.0` | Current mainline | Existing manual Google OAuth setup wizard, Enterprise personal connections, Service Account delegation, and Apps Script bridge | Shipped (`RM-247` not included) |
| `v1.90.0` | `RM-247` (WP1–WP4) | Persistent 8-step gateway onboarding state (`google.onboarding.*`, `google.client.import_json`, `google.personal_accounts.*`), 3-path entry cards, headed browser auto-builder with 3 human checkpoints, Zero-Exposure JSON dropzone, and fail-closed Enterprise handoff card | Planned / Pre-Release (not available in `v1.89.0`) |
| `v1.90.0` | `RM-247` (WP5) | Native Tauri desktop headed browser launcher (`google_headed_browser_*` 4 IPC commands), closed `BrowserFamily` enum, `main`-window-only ACL, normalized URL allowlist, and Unix `O_NOFOLLOW` secure wipe | Planned / Pre-Release (not available in `v1.89.0`) |

## 2. Design Goals & Headed Browser Onboarding Flow

### 2.1 Three-Path Entry & Pre-Flight Reuse

Setting up Google Workspace OAuth manually requires creating or selecting a Google Cloud project, enabling 8–10 APIs, configuring the Google Auth Platform consent screen, registering three exact callback Redirect URIs, and importing a `client_secret_*.json` file. `RM-247` reduces manual effort without ever asking an AI model or remote server to touch Google credentials:

- **Pre-flight reuse (`preflight_reuse_check`)**: Before opening a browser, the wizard checks whether a valid OAuth client is already stored in the gateway. When an app already exists, users can reuse it directly for OAuth authorization or adding another Personal account instead of creating duplicate Google Cloud projects.
- **Path 1 — Desktop Headed Browser Auto-Setup**: On the DuDuClaw Desktop app, a dedicated headed Chromium-family session runs in the `user-headed-oauth-builder` isolation domain—physically isolated from AI employee `computer_use_sessions`, Docker sandboxes, and LLM vision loops. Automation locks the dynamic GCP Project ID before creation, enables the 8 core Google Workspace APIs (`gmail.googleapis.com`, `calendar-json.googleapis.com`, `sheets.googleapis.com`, `drive.googleapis.com`, `docs.googleapis.com`, `slides.googleapis.com`, `forms.googleapis.com`, `tasks.googleapis.com`, plus optional `chat.googleapis.com` and `meet.googleapis.com`), forces `hl=en` on the OAuth client creation page for deterministic selectors, selects the AI-powered agent option, and registers all three required callback Redirect URIs (`/api/mcp/oauth/callback`, `/api/me/google/callback`, `/api/login/google/callback`).
- **Three human-only checkpoints**: The auto-builder pauses and hands control to the human only at `google_signin` (account sign-in, 2FA, and any billing or organization prompts), `oauth_consent` (Google Auth Platform policy and audience confirmation), and `oauth_authorization` (final live OAuth consent, decoupled from credential import so stored credentials are never misreported as connected).
- **Path 2 — External Step-Card Guide & JSON Dropzone**: On self-hosted or headless web servers—or whenever the headed builder degrades to step cards (`degraded_to_step_cards`)—the wizard presents synchronized step-by-step cards with pre-built Google Cloud Console links and a drag-and-drop Zero-Exposure `client_secret_*.json` importer.
- **Path 3 — Enterprise Non-OAuth Paths**: Enterprise administrators can still choose Service Account domain-wide delegation or the Apps Script bridge directly from the entry cards when company policy prohibits user-interactive OAuth clients.

### 2.2 End-to-End Architecture & Control Flow

```mermaid
flowchart TB
    subgraph HUMAN["Human Operator (3 Human-Only Checkpoints)"]
        U["Sign-in, 2FA, OAuth Consent, and Final OAuth Approval"]
    end

    subgraph DESKTOP["DuDuClaw Desktop App (main Window Only)"]
        UI["GoogleSetupWizard & Step-Card Fallback"]
        SM["Auto-Builder State Machine (Zero-Exposure Capture)"]
        IPC["Tauri Native Launcher (4 google_headed_browser_* IPC Commands)"]
    end

    subgraph BROWSER["Isolated Headed Browser (user-headed-oauth-builder)"]
        CDP["Loopback CDP (127.0.0.1 ephemeral port >= 1024)"]
        DIR["Atomic 0700 Temp Profile & Download Dir"]
    end

    subgraph GATEWAY["DuDuClaw Gateway (/api/google/onboarding/*)"]
        API["Admin REST & RPC Gate (google.onboarding.*, google.client.import_json)"]
        STORE["Encrypted Credential Store & 0600 Onboarding State"]
    end

    U -->|"Interactive auth & policy confirmation"| BROWSER
    UI -->|"Selects auto-setup or step cards"| SM
    SM -->|"Closed BrowserFamily enum only"| IPC
    IPC -->|"Command::new argv (no shell)"| BROWSER
    SM -->|"Loopback ws://127.0.0.1 control"| CDP
    DIR -->|"Reads client_secret JSON then wipes"| SM
    SM -->|"Encrypted HTTPS/loopback import (masked response)"| API
    UI -->|"External JSON dropzone fallback"| API
    API -->|"Zeroizing parse & encrypted save"| STORE
```

## 3. Zero-Exposure Security Model & Tauri Native Launcher Defenses

### 3.1 Zero-Exposure Invariants & Dual-Side Secret Redaction

`RM-247` enforces strict Zero-Exposure boundaries across the browser driver, frontend, Tauri desktop shell, and Rust gateway:

- **Strict secret non-exposure**: Plaintext OAuth `client_secret` values (including `GOCSPX-...`), Refresh/Access Tokens (`1//...`), `Authorization` headers (including `Basic` and `Bearer`), `Proxy-Authorization`, `Cookie`, and `Set-Cookie` headers are never returned to frontend logs, never written to LLM conversation history, never persisted in `google-onboarding-state.json` (`0600`), and never collected by asking the user to paste secrets into chat prompts.
- **Compile-time driver prohibition**: The headed browser driver types `screenshot`, `snapshot`, and raw DOM text-reading methods as `never` so visual or raw-text capture paths cannot accidentally expose a one-time OAuth secret.
- **Zeroizing gateway import**: `google.client.import_json` (`POST /api/google/onboarding/import-json`) enforces a 64 KiB raw JSON size limit, pins `auth_uri` and `token_uri` to official Google HTTPS endpoints, rejects Service Account JSON with guidance to the delegation path, wraps `client_secret` in `Zeroizing<String>`, blocks imports while an uncertain-revoke safety lock is active, and returns only masked metadata (`secretLast4` / `client_secret_masked`) with `Cache-Control: no-store`.
- **Dual-side redaction & wire guard**: Both TypeScript (`containsSensitiveWireData` and `redactLauncherText`) and Rust (`redact_sensitive_text`) reject sensitive wire keys fail-closed and redact `GOCSPX-`, `Bearer`, `Authorization: Basic`, `Proxy-Authorization:`, multi-pair `Cookie:`, `Set-Cookie:`, `1//` refresh tokens, and JSON secret string fields before returning errors or writing diagnostics.

### 3.2 Closed Browser Launch Contract & Four Native Tauri IPC Commands

To eliminate arbitrary local executable injection, neither TypeScript nor Rust accepts arbitrary local executable file paths—`preferred_browser_executable` and `browser_executable` are permanently forbidden and removed from the wire contract. Callers may only pass the closed `BrowserFamily` enum (`chrome`, `chromium`, `edge`, `brave`, `arc`), and the Rust launcher resolves binaries strictly from OS-fixed standard install paths using direct `Command::new` argument arrays with zero shell invocation (`sh -c` and `cmd /C` are never used).

| Tauri IPC Command | Accepted Input Contract | Security Gates Enforced |
|---|---|---|
| `google_headed_browser_probe` | Empty JSON object `{}` or `null` (`HeadedBrowserProbeRequest`) | `main`-window-only ACL (`main` webview only, `mascot` excluded); `tauri::ipc::Request` with runtime `deny_unknown_fields`; read-only probe returning family/platform without local executable paths |
| `google_headed_browser_launch` | `initial_url`, `isolation_domain`, `headless`, `enforce_dir_mode_0700`, `preferred_browser_family` (closed `BrowserFamily` enum) | `main`-window-only ACL; runtime `deny_unknown_fields`; requires `isolation_domain == "user-headed-oauth-builder"` and `headless == false`; normalized HTTPS URL allowlist (`console.cloud.google.com` or approved `accounts.google.com` paths, no non-default ports, no userinfo/`@`, no surrounding whitespace); `MAX_CONCURRENT_SESSIONS = 1`; loopback-only CDP (`127.0.0.1`, port `>= 1024`, no query/fragment) |
| `google_headed_browser_cdp_endpoint` | `session_id` (`HeadedBrowserCdpEndpointRequest`) | `main`-window-only ACL; runtime `deny_unknown_fields`; exact `session_id` verification (rejects `..` traversal); verifies active loopback `ws://127.0.0.1:<port>/devtools/...` endpoint without query, fragment, or credentials |
| `google_headed_browser_cleanup` | `session_id`, `cleanup_mode`, `reason` (`HeadedBrowserCleanupRequest`) | `main`-window-only ACL; runtime `deny_unknown_fields`; requires `cleanup_mode == "secure_wipe_and_remove"`; terminates child process; two-pass random + zero overwrite and unlink with Unix `O_NOFOLLOW` and `dev`/`ino` checks; also hooked into `RunEvent::ExitRequested` and `Drop` |

Additional launcher hardening invariants:

- **Capability & window boundary**: `src-tauri/capabilities/google-headed-browser.json` scopes all four permissions strictly to `"windows": ["main"]`, reinforced by Rust-side `window.label() != "main"` fail-closed checks.
- **Strict IPC deserialization**: Every command inspects `tauri::ipc::Request` directly, rejecting `InvokeBody::Raw` binary payloads and any unknown, path, or secret field via `#[serde(deny_unknown_fields)]`.
- **Platform-accurate `O_NOFOLLOW` & honest wipe accounting**: Unix symlink protection uses exact target ABI flags—macOS `0x0100`, Linux `x86_64`/`x86` `0x20000`, and Linux `aarch64` `0x8000` (not `0x10000`, which is `O_DIRECT` on arm64 Linux)—with `compile_error!` fail-closed on unlisted Unix targets. Atomic `0700` directory creation (`DirBuilderExt::mode(0o700)`) prevents umask exposure, and `files_wiped` counts a file only when both overwrite passes, `sync_all`, and `unlink` succeed.

### 3.3 Auto-Setup & Step-Card State Lifecycle

```mermaid
stateDiagram-v2
    [*] --> PreflightReuse: "Inspect stored OAuth client"
    PreflightReuse --> AwaitOAuthAuth: "Reuse existing client"
    PreflightReuse --> LaunchHeadedBrowser: "Start new setup with closed BrowserFamily"
    LaunchHeadedBrowser --> AwaitGoogleSignin: "Loopback CDP and 0700 dir ready"
    LaunchHeadedBrowser --> StepCardsFallback: "Browser missing or launch denied"
    AwaitGoogleSignin --> ProjectAndApis: "Human finishes sign-in and 2FA"
    AwaitGoogleSignin --> StepCardsFallback: "Sign-in timeout or policy block"
    AwaitGoogleSignin --> SecureCleanup: "User cancels"
    ProjectAndApis --> AwaitOAuthConsent: "Project ID locked and APIs enabled"
    ProjectAndApis --> StepCardsFallback: "Quota exceeded or selector drift"
    AwaitOAuthConsent --> ZeroExposureCapture: "Human confirms OAuth consent"
    AwaitOAuthConsent --> StepCardsFallback: "Consent timeout or policy block"
    AwaitOAuthConsent --> SecureCleanup: "User cancels"
    ZeroExposureCapture --> AwaitOAuthAuth: "Masked upload and local secret wiped"
    ZeroExposureCapture --> StepCardsFallback: "Download missed or import rejected"
    AwaitOAuthAuth --> Completed: "Live OAuth verification succeeded"
    AwaitOAuthAuth --> StepCardsFallback: "OAuth timeout or access denied"
    AwaitOAuthAuth --> SecureCleanup: "User cancels"
    StepCardsFallback --> SecureCleanup: "Release browser and wipe temp dir"
    Completed --> SecureCleanup: "Close headed session and wipe temp dir"
    SecureCleanup --> [*]: "Process terminated and temp dir removed"
```

Note that `ZeroExposureCapture` never transitions directly to `Completed`: credential import and live OAuth authorization remain strictly decoupled so `credentials_stored_awaiting_oauth` is never falsely reported as `connected`. Every cancellation, degradation, and completion path passes through `SecureCleanup` (`google_headed_browser_cleanup` plus exit/`Drop` hooks).

## 4. Personal vs. Enterprise Role Boundaries & Ownership

### 4.1 Edition RBAC & Enterprise Handoff Matrix

`RM-247` enforces strict separation between Personal self-service onboarding and Enterprise administrator-managed handoff, with fail-closed role verification on both the gateway and the frontend (`useAuthStore`):

| Edition / Role | Permitted Onboarding Actions | Primary UI Entry & Routes | Credential & Handoff Visibility | Fail-Closed Guard |
|---|---|---|---|---|
| **Personal Edition (Owner)** | Self-service Desktop auto-setup, External step cards, Zero-Exposure JSON dropzone (`web` or `installed` client JSON), multi-account management (`google.personal_accounts.*`) | Onboarding wizard & personal account switcher | Sees only masked `client_id` / `secretLast4`; never sees plaintext `client_secret` in UI or logs | `GoogleEnterpriseHandoffCard` returns `null` when `edition !== "enterprise"`; rejects unknown RPC methods |
| **Enterprise Edition (Admin)** | Creates or imports the shared company `web` OAuth client (`installed` JSON rejected fail-closed), locks the shared GCP Project ID, copies the member onboarding link, and hands off to Google Chat setup (`/manage/channels?channel=googlechat&projectId=...`) | Admin setup wizard, Enterprise Handoff Card, `/manage/channels` | Sees masked client metadata, locked Project ID, and GCP Console links restricted to `https://console.cloud.google.com`; never receives plaintext secret back | Requires authenticated `user.role === "admin"`; REST/RPC endpoints enforce admin session and reject `personal_accounts.*` |
| **Enterprise Edition (Member / Manager)** | Authorizes their own Google account against the company's configured OAuth client and confirms per-purpose consent scopes | Read-only member handoff card & `/me/connections` (plus `/google-authorization` ticket flow) | Sees read-only connection instructions and personal connection status; **never** receives admin GCP credentials, admin links, or client JSON management actions | `isAdmin = user.role === "admin" && isAdminProp !== false`; passing `isAdmin={true}` can never escalate `employee` or `manager` |
| **Unauthenticated (`user === null`)** | None | Login screen only | Zero Enterprise readiness status, zero Project IDs, zero `/me/connections` handoff cards | `if (edition !== "enterprise" \|\| !user) return null` (strict fail-closed rendering) |

### 4.2 Vendor vs. Customer Google Cloud Project Ownership

DuDuClaw is developed and maintained by **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** When users or Enterprise administrators run `RM-247`, every Google Cloud project, OAuth Client App, consent screen, and API quota created or selected lives exclusively inside the customer's or enterprise's own Google account.

- **No shared vendor OAuth credentials**: **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** does not embed shared multi-tenant OAuth client secrets into DuDuClaw and never proxies customer Google refresh tokens through vendor servers.
- **Customer sovereignty & blast-radius isolation**: Each individual or enterprise controls its own Google Cloud IAM permissions, OAuth audience (Internal vs. External), revocation, and audit logs directly inside Google Cloud Console.

## 5. Troubleshooting Common Failures

| Symptom / Diagnostic Code | Likely Cause | Recommended Action |
|---|---|---|
| `browser_not_found` or `unsupported_platform` | No supported Chromium-family browser (`chrome`, `chromium`, `edge`, `brave`, `arc`) is installed at a standard OS location, or the gateway is running on a headless web server. | Install a supported desktop browser and retry probe, or switch directly to the External Step-Card Guide + Zero-Exposure `client_secret_*.json` dropzone. |
| `oauth_admin_policy_enforced`, `gcp_project_quota_exceeded`, or `gcp_project_inaccessible` | Google Workspace organization policies restrict unverified apps or GCP project creation, or the account reached its project quota. | Ask the Google Workspace Admin to trust the app or grant project-creation permission, select an existing approved GCP Project ID, or use the Enterprise Service Account delegation path. |
| `gcp_page_timeout` or `gcp_account_mismatch` | Google sign-in, 2FA challenge, or account selection timed out, or the user signed into a different Google account than expected. | The builder automatically degrades to Step Cards (`degraded_to_step_cards`) and runs `google_headed_browser_cleanup`. Confirm the target Google account (`authuser`) and resume from the saved step without recreating the project. |
| `oauth_access_denied`, `oauth_invalid_scope`, or Testing user cap | The OAuth consent screen is in External Testing mode without the user listed as a Test User, or one of the three required Redirect URIs is missing. | Add the account under Google Auth Platform Audience test users (or set Internal for Google Workspace), verify all three callback URIs (`/api/mcp/oauth/callback`, `/api/me/google/callback`, `/api/login/google/callback`), and re-authorize. |
| Flow cancelled mid-way or `MAX_CONCURRENT_SESSIONS` busy | The user cancelled onboarding or closed the window before completion. | `google_headed_browser_cleanup` (`secure_wipe_and_remove`), `RunEvent::ExitRequested`, and `Drop` terminate the browser and securely wipe the `0700` temp directory. Confirm `process_terminated`, `temp_dir_removed`, and `files_wiped` before starting a new session. |

## 6. Honest Verification Status & Not-Verified Items

The `RM-247` code branch (`feat/v190-rm247-wp5-tauri-launcher` @ `17063972f`) has passed cross-vendor blind security reviews (`GO`), TypeScript type checking (`tsc --noEmit`), 30 Vitest suites (374/374 tests), frontend production build, `check_spawn_inventory.py`, `gitleaks`, and this trilingual documentation contract suite.

The following items are **Not Verified** yet and must be completed before any `v1.90.0` release sign-off:

1. **Deferred `duduclaw-gateway` and `src-tauri` Cargo execution**: The three targeted `duduclaw-gateway` unit test groups (`google_onboarding`, `personal_accounts`, `model_tier::primitive_parity_tests`) and `src-tauri` Cargo check/test (`google_headed_browser::tests`) have not yet been executed in this zero-Cargo documentation pass and await cloud CI or single-slot local Cargo verification.
2. **Live Google Workspace Enterprise Admin end-to-end test**: End-to-end onboarding and member handoff have not yet been live-tested against an isolated real Google Workspace Enterprise Admin test tenant.
3. **Physical Windows and Linux desktop headed browser tests**: Native browser discovery, loopback CDP launch, process termination, and secure temp-directory wiping (including real Linux `aarch64` `O_NOFOLLOW = 0x8000` and Windows file-handle release) have not yet been verified on physical Windows and Linux desktop hosts.
4. **Owner hands-on acceptance and release sign-off**: The product owner has not yet performed hands-on acceptance testing or approved `v1.90.0` for release.
