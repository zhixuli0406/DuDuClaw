//! Native headed Chromium/Chrome launcher for RM-247 Google OAuth onboarding.
//!
//! Security & isolation invariants:
//! 1. Main-window-only boundary: every Tauri IPC command rejects calls outside
//!    the `"main"` webview window (defense-in-depth alongside capability ACLs).
//! 2. Physical isolation: enforces `isolation_domain == "user-headed-oauth-builder"`
//!    and `headless == false`; never touches Docker `computer_use_sessions` or
//!    any user default browser profile.
//! 3. Strict Google URL allowlist: only HTTPS URLs on allowlisted Google hosts
//!    and approved Cloud Console / OAuth paths are accepted; userinfo, fragments,
//!    control chars, traversal tokens, non-default ports, and sensitive tokens
//!    are rejected fail-closed.
//! 4. Zero-shell-injection process launch: spawns locally discovered browser
//!    binaries directly via `std::process::Command::new` with an explicit
//!    argument array — never `sh -c` or `cmd /C`. Callers may ONLY supply an
//!    optional closed `BrowserFamily` enum (never a filesystem path string).
//! 5. Loopback-only CDP & `0700` isolated temp dir: binds remote debugging
//!    exclusively to `127.0.0.1` on an ephemeral unprivileged port (`>= 1024`),
//!    tracks bounded sessions (`MAX_CONCURRENT_SESSIONS = 1`), and securely
//!    overwrites + removes the isolated directory on cleanup, exit, or `Drop`.
//! 6. Zero-Exposure: exposes zero screenshot, DOM-read, or arbitrary-file-read
//!    commands; never handles or logs `client_secret` / OAuth tokens; redacts
//!    any accidental secret patterns before returning errors or logging.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::ipc::{InvokeBody, Request as IpcRequest};
use tauri::{State, WebviewWindow};
use url::Url;

/// Authoritative isolation domain matching WP3/WP4 TypeScript `ISOLATION_DOMAIN`.
pub const ISOLATION_DOMAIN: &str = "user-headed-oauth-builder";
/// Required cleanup mode matching WP4 TypeScript `TauriHeadedBrowserLauncher`.
pub const CLEANUP_MODE_SECURE_WIPE: &str = "secure_wipe_and_remove";
/// Hard upper bound on simultaneous headed OAuth browser sessions.
pub const MAX_CONCURRENT_SESSIONS: usize = 1;

const MAIN_WINDOW_LABEL: &str = "main";
const MIN_UNPRIVILEGED_PORT: u16 = 1024;
const CDP_READY_TIMEOUT: Duration = Duration::from_secs(5);
const CDP_POLL_INTERVAL: Duration = Duration::from_millis(100);
const LOOPBACK_HTTP_TIMEOUT: Duration = Duration::from_millis(400);
const MAX_CDP_VERSION_RESPONSE_BYTES: usize = 16 * 1024;
const WIPE_CHUNK_SIZE: usize = 8192;

const ALLOWED_GOOGLE_HOSTS: &[&str] = &[
    "console.cloud.google.com",
    "accounts.google.com",
    "myaccount.google.com",
];

const ALLOWED_CONSOLE_EXACT_PATHS: &[&str] = &[
    "/projectcreate",
    "/apis/enableflow",
    "/apis/credentials",
    "/apis/library",
    "/home/dashboard",
    "/iam-admin/serviceaccounts",
];

const ALLOWED_CONSOLE_PREFIX_PATHS: &[&str] = &[
    "/auth/",
    "/apis/library/",
    "/apis/api/chat.googleapis.com/",
    "/iam-admin/serviceaccounts/",
];

const ALLOWED_LAUNCH_HOSTS: &[&str] = &[
    "console.cloud.google.com",
    "accounts.google.com",
];

const ALLOWED_ACCOUNTS_PATH_PREFIXES: &[&str] = &[
    "/o/oauth2/",
    "/ServiceLogin",
    "/v3/signin/",
    "/signin/",
    "/AccountChooser",
];

const SENSITIVE_SUBSTRINGS_LOWER: &[&str] = &[
    "gocspx-",
    "bearer ",
    "authorization:",
    "proxy-authorization:",
    "cookie:",
    "set-cookie:",
    "client_secret=",
    "\"client_secret\"",
    "refresh_token=",
    "\"refresh_token\"",
    "access_token=",
    "\"access_token\"",
    "session_token=",
    "\"session_token\"",
    "cookie=",
    "\"cookie\"",
    "password=",
    "\"password\"",
];

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Wire request structure for `google_headed_browser_probe` (rejects any unknown keys).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeadedBrowserProbeRequest {}

/// Wire response for `google_headed_browser_probe`.
/// Field names match WP4/WP5 `TauriHeadedProbeWireResponse` exactly (never exposes local paths).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeadedBrowserProbeResponse {
    pub supported: bool,
    pub browser_family: Option<String>,
    pub platform: Option<String>,
    pub reason: Option<String>,
}

/// Wire request structure for `google_headed_browser_launch` (strict closed enum, zero path strings).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeadedBrowserLaunchRequest {
    pub initial_url: String,
    pub isolation_domain: String,
    pub headless: bool,
    pub enforce_dir_mode_0700: bool,
    #[serde(default)]
    pub preferred_browser_family: Option<BrowserFamily>,
}

/// Wire response for `google_headed_browser_launch`.
/// Field names match WP4/WP5 `TauriHeadedLaunchWireResponse` exactly (never exposes local paths).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeadedBrowserLaunchResponse {
    pub session_id: String,
    pub cdp_port: u16,
    pub cdp_ws_url: String,
    pub isolated_download_dir: String,
    pub browser_family: Option<String>,
    pub pid: Option<u32>,
}

/// Wire request structure for `google_headed_browser_cdp_endpoint`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeadedBrowserCdpEndpointRequest {
    pub session_id: String,
}

/// Wire response for `google_headed_browser_cdp_endpoint`.
/// Field names match WP4 `TauriCdpEndpointWireResponse` exactly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeadedBrowserCdpEndpointResponse {
    pub session_id: String,
    pub running: bool,
    pub cdp_port: u16,
    pub cdp_ws_url: String,
}

/// Wire request structure for `google_headed_browser_cleanup`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeadedBrowserCleanupRequest {
    pub session_id: String,
    #[serde(default)]
    pub cleanup_mode: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Wire response for `google_headed_browser_cleanup`.
/// Field names match WP4 `TauriHeadedCleanupWireResponse` exactly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeadedBrowserCleanupResponse {
    pub session_id: String,
    pub process_terminated: bool,
    pub temp_dir_removed: bool,
    pub files_wiped: u32,
}

/// Closed enum of supported Chromium-family desktop browsers (zero path strings).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BrowserFamily {
    Chrome,
    Chromium,
    Edge,
    Brave,
    Arc,
}

impl BrowserFamily {
    /// Map to the wire string union expected by WP4/WP5 `TauriHeadedProbeWireResponse`.
    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Edge => "edge",
            Self::Brave => "brave",
            Self::Arc => "arc",
        }
    }
}

/// A locally discovered Chromium-family browser binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredBrowser {
    pub executable: PathBuf,
    pub family: BrowserFamily,
}

/// Parameters passed to a `BrowserProcessLauncher` after all security gates pass.
#[derive(Debug, Clone)]
pub struct BrowserSpawnSpec {
    pub browser: DiscoveredBrowser,
    pub initial_url: String,
    pub cdp_port: u16,
    pub profile_dir: PathBuf,
    pub download_dir: PathBuf,
}

/// Running browser process handle returned by `BrowserProcessLauncher::spawn_browser`.
pub struct SpawnedBrowserHandle {
    pub process: Box<dyn ManagedBrowserProcess>,
    pub cdp_port: u16,
    pub cdp_ws_url: String,
}

/// Minimal process lifecycle handle for deterministic unit testing and safe cleanup.
pub trait ManagedBrowserProcess: Send {
    fn pid(&self) -> Option<u32>;
    fn is_running(&mut self) -> bool;
    fn terminate(&mut self) -> bool;
}

/// Dependency-injection seam for browser discovery and direct OS process spawning.
pub trait BrowserProcessLauncher: Send + Sync {
    fn discover_browsers(&self) -> Vec<DiscoveredBrowser>;
    fn spawn_browser(&self, spec: &BrowserSpawnSpec) -> Result<SpawnedBrowserHandle, String>;
}

struct SystemBrowserProcess {
    child: Child,
}

impl ManagedBrowserProcess for SystemBrowserProcess {
    fn pid(&self) -> Option<u32> {
        Some(self.child.id())
    }

    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn terminate(&mut self) -> bool {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let _ = self.child.kill();
        self.child.wait().is_ok()
    }
}

/// Production launcher using direct `std::process::Command::new` with zero shell invocation.
#[derive(Debug, Default)]
pub struct SystemBrowserLauncher;

impl BrowserProcessLauncher for SystemBrowserLauncher {
    fn discover_browsers(&self) -> Vec<DiscoveredBrowser> {
        discover_installed_browsers()
    }

    fn spawn_browser(&self, spec: &BrowserSpawnSpec) -> Result<SpawnedBrowserHandle, String> {
        let args = build_chromium_launch_args(spec);
        let child = Command::new(&spec.browser.executable)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| redact_sensitive_text(&format!("browser_spawn_failed: {e}")))?;

        let mut proc_handle = SystemBrowserProcess { child };
        let cdp_result = wait_for_loopback_cdp_endpoint(
            &mut proc_handle,
            &spec.profile_dir,
            spec.cdp_port,
            CDP_READY_TIMEOUT,
        );

        match cdp_result {
            Ok((port, ws_url)) => Ok(SpawnedBrowserHandle {
                process: Box::new(proc_handle),
                cdp_port: port,
                cdp_ws_url: ws_url,
            }),
            Err(err) => {
                let _ = proc_handle.terminate();
                Err(redact_sensitive_text(&err))
            }
        }
    }
}

/// Build the explicit Chromium argument array (zero shell interpolation).
pub fn build_chromium_launch_args(spec: &BrowserSpawnSpec) -> Vec<String> {
    vec![
        format!("--user-data-dir={}", spec.profile_dir.to_string_lossy()),
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--remote-debugging-port={}", spec.cdp_port),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-default-apps".to_string(),
        "--disable-sync".to_string(),
        "--new-window".to_string(),
        spec.initial_url.clone(),
    ]
}

struct ActiveSession {
    session_id: String,
    cdp_port: u16,
    cdp_ws_url: String,
    root_temp_dir: PathBuf,
    download_dir: PathBuf,
    process: Box<dyn ManagedBrowserProcess>,
}

/// Thread-safe manager tracking bounded headed OAuth browser sessions.
pub struct HeadedBrowserManager {
    launcher: Arc<dyn BrowserProcessLauncher>,
    temp_base_dir: PathBuf,
    sessions: Mutex<HashMap<String, ActiveSession>>,
}

impl Default for HeadedBrowserManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadedBrowserManager {
    pub fn new() -> Self {
        Self::with_launcher(Arc::new(SystemBrowserLauncher), std::env::temp_dir())
    }

    pub fn with_launcher(
        launcher: Arc<dyn BrowserProcessLauncher>,
        temp_base_dir: PathBuf,
    ) -> Self {
        Self {
            launcher,
            temp_base_dir,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Probe locally installed Chromium-family browsers without spawning any process.
    pub fn probe(&self) -> HeadedBrowserProbeResponse {
        let browsers = self.launcher.discover_browsers();
        if let Some(first) = browsers.into_iter().next() {
            HeadedBrowserProbeResponse {
                supported: true,
                browser_family: Some(first.family.as_wire_str().to_string()),
                platform: Some(current_platform_name().to_string()),
                reason: None,
            }
        } else {
            HeadedBrowserProbeResponse {
                supported: false,
                browser_family: None,
                platform: Some(current_platform_name().to_string()),
                reason: Some("browser_not_found".to_string()),
            }
        }
    }

    /// Validate all security invariants, allocate an isolated `0700` directory,
    /// launch the headed browser on a loopback CDP port, and register the session.
    pub fn launch_sync(
        &self,
        request: HeadedBrowserLaunchRequest,
    ) -> Result<HeadedBrowserLaunchResponse, String> {
        let validated_url = validate_launch_request(&request)?;

        let browsers = self.launcher.discover_browsers();
        if browsers.is_empty() {
            return Err("browser_not_found: no supported Chromium/Chrome browser found".to_string());
        }

        let selected_browser = select_trusted_browser(&browsers, request.preferred_browser_family)?;

        // Reap exited sessions before enforcing the bounded concurrency cap.
        {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| "session_lock_poisoned".to_string())?;
            reap_exited_sessions(&mut guard);
            if guard.len() >= MAX_CONCURRENT_SESSIONS {
                return Err(format!(
                    "session_limit_reached: maximum {MAX_CONCURRENT_SESSIONS} active headed browser session allowed"
                ));
            }
        }

        let session_id = generate_session_id();
        let (root_temp_dir, profile_dir, download_dir) =
            create_isolated_session_dirs(&self.temp_base_dir, &session_id)?;

        let cdp_port = match reserve_ephemeral_loopback_port() {
            Ok(port) => port,
            Err(err) => {
                let _ = secure_wipe_and_remove_dir(&root_temp_dir, &download_dir);
                return Err(err);
            }
        };

        let spec = BrowserSpawnSpec {
            browser: selected_browser.clone(),
            initial_url: validated_url.as_str().to_string(),
            cdp_port,
            profile_dir,
            download_dir: download_dir.clone(),
        };

        let mut spawned = match self.launcher.spawn_browser(&spec) {
            Ok(handle) => handle,
            Err(err) => {
                let _ = secure_wipe_and_remove_dir(&root_temp_dir, &download_dir);
                return Err(redact_sensitive_text(&err));
            }
        };

        // Fail closed if the launcher returned a non-loopback or mismatched CDP URL.
        if validate_loopback_cdp_ws_url(&spawned.cdp_ws_url, spawned.cdp_port).is_err() {
            let _ = spawned.process.terminate();
            let _ = secure_wipe_and_remove_dir(&root_temp_dir, &download_dir);
            return Err("invalid_cdp_endpoint: blocked non-loopback or invalid CDP URL".to_string());
        }

        let pid = spawned.process.pid();
        let response = HeadedBrowserLaunchResponse {
            session_id: session_id.clone(),
            cdp_port: spawned.cdp_port,
            cdp_ws_url: spawned.cdp_ws_url.clone(),
            isolated_download_dir: download_dir.to_string_lossy().into_owned(),
            browser_family: Some(selected_browser.family.as_wire_str().to_string()),
            pid,
        };

        let active = ActiveSession {
            session_id: session_id.clone(),
            cdp_port: spawned.cdp_port,
            cdp_ws_url: spawned.cdp_ws_url,
            root_temp_dir: root_temp_dir.clone(),
            download_dir: download_dir.clone(),
            process: spawned.process,
        };

        let mut guard = match self.sessions.lock() {
            Ok(g) => g,
            Err(_) => {
                let mut leaked = active;
                let _ = leaked.process.terminate();
                let _ = secure_wipe_and_remove_dir(&root_temp_dir, &download_dir);
                return Err("session_lock_poisoned".to_string());
            }
        };
        reap_exited_sessions(&mut guard);
        if guard.len() >= MAX_CONCURRENT_SESSIONS {
            let mut rejected = active;
            let _ = rejected.process.terminate();
            let _ = secure_wipe_and_remove_dir(&root_temp_dir, &download_dir);
            return Err(format!(
                "session_limit_reached: maximum {MAX_CONCURRENT_SESSIONS} active headed browser session allowed"
            ));
        }
        guard.insert(session_id, active);

        Ok(response)
    }

    /// Query the loopback CDP endpoint and live running status of an active session.
    pub fn query_cdp_endpoint(
        &self,
        session_id: &str,
    ) -> Result<HeadedBrowserCdpEndpointResponse, String> {
        validate_session_id(session_id)?;
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "session_lock_poisoned".to_string())?;
        let Some(session) = guard.get_mut(session_id) else {
            return Err("unknown_session_id".to_string());
        };
        let running = session.process.is_running();
        validate_loopback_cdp_ws_url(&session.cdp_ws_url, session.cdp_port)?;
        Ok(HeadedBrowserCdpEndpointResponse {
            session_id: session.session_id.clone(),
            running,
            cdp_port: session.cdp_port,
            cdp_ws_url: session.cdp_ws_url.clone(),
        })
    }

    /// Terminate the session's browser process and securely wipe & remove its
    /// isolated temporary directory. Unknown sessions fail closed unless already
    /// cleaned; callers receive structured cleanup counts.
    pub fn cleanup_session(
        &self,
        session_id: &str,
        cleanup_mode: Option<&str>,
        reason: Option<&str>,
    ) -> Result<HeadedBrowserCleanupResponse, String> {
        validate_session_id(session_id)?;
        if let Some(mode) = cleanup_mode {
            if mode != CLEANUP_MODE_SECURE_WIPE {
                return Err("invalid_cleanup_mode".to_string());
            }
        }
        if let Some(note) = reason {
            if contains_control_chars(note) || contains_sensitive_material(note) {
                return Err("invalid_cleanup_reason".to_string());
            }
        }

        let removed = {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| "session_lock_poisoned".to_string())?;
            guard.remove(session_id)
        };

        let Some(mut session) = removed else {
            return Err("unknown_session_id".to_string());
        };

        let process_terminated = session.process.terminate();
        let (temp_dir_removed, files_wiped) =
            secure_wipe_and_remove_dir(&session.root_temp_dir, &session.download_dir);

        Ok(HeadedBrowserCleanupResponse {
            session_id: session.session_id,
            process_terminated,
            temp_dir_removed,
            files_wiped,
        })
    }

    /// Terminate and securely wipe every active session (called on app quit & `Drop`).
    pub fn cleanup_all(&self, reason: &str) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sessions: Vec<ActiveSession> = guard.drain().map(|(_, s)| s).collect();
        drop(guard);
        for mut session in sessions {
            let _ = session.process.terminate();
            let _ = secure_wipe_and_remove_dir(&session.root_temp_dir, &session.download_dir);
            tracing::info!(
                session_id = %session.session_id,
                reason = %redact_sensitive_text(reason),
                "cleaned up headed OAuth browser session"
            );
        }
    }

    /// Return the count of currently tracked sessions (used in tests/diagnostics).
    #[cfg(test)]
    pub fn active_session_count(&self) -> usize {
        self.sessions.lock().map(|g| g.len()).unwrap_or(0)
    }
}

impl Drop for HeadedBrowserManager {
    fn drop(&mut self) {
        self.cleanup_all("manager_dropped");
    }
}

fn reap_exited_sessions(sessions: &mut HashMap<String, ActiveSession>) {
    let exited_ids: Vec<String> = sessions
        .iter_mut()
        .filter_map(|(id, session)| (!session.process.is_running()).then_some(id.clone()))
        .collect();
    for id in exited_ids {
        if let Some(mut session) = sessions.remove(&id) {
            let _ = session.process.terminate();
            let _ = secure_wipe_and_remove_dir(&session.root_temp_dir, &session.download_dir);
        }
    }
}

fn ensure_main_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != MAIN_WINDOW_LABEL {
        return Err("forbidden_window_context".to_string());
    }
    Ok(())
}

/// Strictly deserialize a JSON IPC payload into a `#[serde(deny_unknown_fields)]`
/// request type so unknown/arbitrary keys are rejected fail-closed at runtime.
pub fn parse_strict_json_value<T: serde::de::DeserializeOwned>(
    value: &serde_json::Value,
) -> Result<T, String> {
    serde_json::from_value::<T>(value.clone())
        .map_err(|e| redact_sensitive_text(&format!("invalid_ipc_payload: {e}")))
}

/// Strictly validate an empty probe payload (`null` or `{}` only; any key fails closed).
pub fn parse_strict_probe_value(value: &serde_json::Value) -> Result<HeadedBrowserProbeRequest, String> {
    if value.is_null() {
        return Ok(HeadedBrowserProbeRequest {});
    }
    parse_strict_json_value::<HeadedBrowserProbeRequest>(value)
}

fn parse_strict_invoke_json<T: serde::de::DeserializeOwned>(
    raw_request: &IpcRequest<'_>,
) -> Result<T, String> {
    match raw_request.body() {
        InvokeBody::Json(value) => parse_strict_json_value::<T>(value),
        InvokeBody::Raw(_) => {
            Err("invalid_ipc_payload: raw binary payloads are not supported".to_string())
        }
    }
}

/// Probe locally installed Chromium/Chrome browsers for guided Google OAuth setup.
#[tauri::command]
pub fn google_headed_browser_probe(
    window: WebviewWindow,
    state: State<'_, Arc<HeadedBrowserManager>>,
    raw_request: IpcRequest<'_>,
) -> Result<HeadedBrowserProbeResponse, String> {
    ensure_main_window(&window)?;
    match raw_request.body() {
        InvokeBody::Json(value) => {
            let _ = parse_strict_probe_value(value)?;
        }
        InvokeBody::Raw(_) => {
            return Err("invalid_ipc_payload: raw binary payloads are not supported".to_string());
        }
    }
    Ok(state.probe())
}

/// Launch a headed Chromium/Chrome session in an isolated `0700` temp directory
/// bound to a loopback-only CDP port. Deserializes `HeadedBrowserLaunchRequest`
/// with `#[serde(deny_unknown_fields)]` at runtime (zero arbitrary path fields).
#[tauri::command]
pub async fn google_headed_browser_launch(
    window: WebviewWindow,
    state: State<'_, Arc<HeadedBrowserManager>>,
    raw_request: IpcRequest<'_>,
) -> Result<HeadedBrowserLaunchResponse, String> {
    ensure_main_window(&window)?;
    let request: HeadedBrowserLaunchRequest = parse_strict_invoke_json(&raw_request)?;
    let manager = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || manager.launch_sync(request))
        .await
        .map_err(|e| redact_sensitive_text(&format!("launch_task_failed: {e}")))?
}

/// Query the active loopback CDP endpoint and running state for a tracked session.
#[tauri::command]
pub fn google_headed_browser_cdp_endpoint(
    window: WebviewWindow,
    state: State<'_, Arc<HeadedBrowserManager>>,
    raw_request: IpcRequest<'_>,
) -> Result<HeadedBrowserCdpEndpointResponse, String> {
    ensure_main_window(&window)?;
    let request: HeadedBrowserCdpEndpointRequest = parse_strict_invoke_json(&raw_request)?;
    state.query_cdp_endpoint(&request.session_id)
}

/// Terminate the headed browser process and securely wipe its isolated temp dir.
#[tauri::command]
pub fn google_headed_browser_cleanup(
    window: WebviewWindow,
    state: State<'_, Arc<HeadedBrowserManager>>,
    raw_request: IpcRequest<'_>,
) -> Result<HeadedBrowserCleanupResponse, String> {
    ensure_main_window(&window)?;
    let request: HeadedBrowserCleanupRequest = parse_strict_invoke_json(&raw_request)?;
    state.cleanup_session(
        &request.session_id,
        request.cleanup_mode.as_deref(),
        request.reason.as_deref(),
    )
}

// ---------------------------------------------------------------------------
// Security validators, Zero-Exposure redaction & URL allowlist
// ---------------------------------------------------------------------------

/// Validate a GCP Project ID strictly against `^[a-z][a-z0-9-]{4,28}[a-z0-9]$`.
pub fn is_valid_gcp_project_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 6 || bytes.len() > 30 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Safely construct a parameterized `console.cloud.google.com` URL enforcing `hl=en`.
pub fn build_gcp_console_url(
    path: &str,
    project_id: Option<&str>,
    auth_user: Option<&str>,
) -> Result<String, String> {
    if !path.starts_with('/') || contains_control_chars(path) || has_traversal_tokens(path) {
        return Err("invalid_console_path".to_string());
    }
    let mut url = Url::parse("https://console.cloud.google.com")
        .map_err(|_| "invalid_console_base".to_string())?;
    url.set_path(path);
    {
        let mut pairs = url.query_pairs_mut();
        if let Some(pid) = project_id {
            if !is_valid_gcp_project_id(pid) {
                return Err("invalid_gcp_project_id".to_string());
            }
            pairs.append_pair("project", pid);
        }
        if let Some(user) = auth_user {
            let trimmed = user.trim();
            if trimmed.is_empty()
                || trimmed.chars().any(char::is_whitespace)
                || contains_control_chars(trimmed)
                || contains_sensitive_material(trimmed)
            {
                return Err("invalid_auth_user".to_string());
            }
            pairs.append_pair("authuser", trimmed);
        }
        pairs.append_pair("hl", "en");
    }
    validate_allowed_google_url(url.as_str()).map(|u| u.to_string())
}

/// Strictly validate an outbound Google Cloud / OAuth URL (fail-closed).
pub fn validate_allowed_google_url(raw_url: &str) -> Result<Url, String> {
    if raw_url.is_empty()
        || raw_url != raw_url.trim()
        || contains_control_chars(raw_url)
        || has_traversal_tokens(raw_url)
    {
        return Err(
            "invalid_initial_url: empty, surrounding whitespace, control chars, or path traversal rejected"
                .to_string(),
        );
    }
    if contains_sensitive_material(raw_url) {
        return Err("zero_exposure_violation: sensitive material rejected in URL".to_string());
    }
    // Reject any `@` inside the authority section (including empty userinfo `https://@host/...`).
    if let Some(after_scheme) = raw_url.strip_prefix("https://") {
        let authority = after_scheme
            .split(&['/', '?', '#'][..])
            .next()
            .unwrap_or("");
        if authority.contains('@') {
            return Err("invalid_initial_url: userinfo delimiter '@' is forbidden in authority".to_string());
        }
    }

    let parsed = Url::parse(raw_url)
        .map_err(|_| "invalid_initial_url: malformed URL".to_string())?;

    if parsed.scheme() != "https" {
        return Err("invalid_initial_url: only https URLs are allowed".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("invalid_initial_url: embedded credentials are forbidden".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("invalid_initial_url: URL fragments are forbidden".to_string());
    }
    if parsed.port().is_some() {
        return Err("invalid_initial_url: non-default ports are forbidden".to_string());
    }

    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .ok_or_else(|| "invalid_initial_url: missing host".to_string())?;
    if !ALLOWED_GOOGLE_HOSTS.contains(&host.as_str()) {
        return Err("invalid_initial_url: host is not in the Google allowlist".to_string());
    }

    if host == "console.cloud.google.com" {
        let path = parsed.path();
        let allowed_path = ALLOWED_CONSOLE_EXACT_PATHS.contains(&path)
            || ALLOWED_CONSOLE_PREFIX_PATHS
                .iter()
                .any(|prefix| path.starts_with(prefix));
        if !allowed_path {
            return Err("invalid_initial_url: unapproved Google Cloud Console path".to_string());
        }
        for (key, value) in parsed.query_pairs() {
            if key == "project" && !is_valid_gcp_project_id(&value) {
                return Err("invalid_initial_url: invalid GCP project query parameter".to_string());
            }
        }
    } else if host == "accounts.google.com" {
        let path = parsed.path();
        let allowed_path = ALLOWED_ACCOUNTS_PATH_PREFIXES
            .iter()
            .any(|prefix| path == *prefix || path.starts_with(prefix));
        if !allowed_path {
            return Err("invalid_initial_url: unapproved Google Accounts path".to_string());
        }
    }

    Ok(parsed)
}

/// Strictly validate a loopback-only CDP WebSocket URL (`ws://127.0.0.1:<port>/devtools/...`).
pub fn validate_loopback_cdp_ws_url(raw_url: &str, expected_port: u16) -> Result<Url, String> {
    if raw_url.is_empty() || contains_control_chars(raw_url) || has_traversal_tokens(raw_url) {
        return Err("invalid_cdp_endpoint: empty, control chars, or traversal rejected".to_string());
    }
    if expected_port < MIN_UNPRIVILEGED_PORT {
        return Err("invalid_cdp_endpoint: privileged port rejected".to_string());
    }
    let parsed = Url::parse(raw_url)
        .map_err(|_| "invalid_cdp_endpoint: malformed URL".to_string())?;
    if parsed.scheme() != "ws" {
        return Err("invalid_cdp_endpoint: only ws:// loopback endpoints are allowed".to_string());
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("invalid_cdp_endpoint: credentials, queries, and fragments are forbidden".to_string());
    }
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .ok_or_else(|| "invalid_cdp_endpoint: missing host".to_string())?;
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1") {
        return Err("invalid_cdp_endpoint: non-loopback host rejected".to_string());
    }
    let port = parsed
        .port()
        .ok_or_else(|| "invalid_cdp_endpoint: missing port".to_string())?;
    if port < MIN_UNPRIVILEGED_PORT || port != expected_port {
        return Err("invalid_cdp_endpoint: port mismatch or privileged port".to_string());
    }
    if !parsed.path().starts_with("/devtools/") {
        return Err("invalid_cdp_endpoint: unexpected CDP path".to_string());
    }
    Ok(parsed)
}

/// Validate all fields of `HeadedBrowserLaunchRequest` and return the normalized
/// Google `Url` to be passed to the browser process.
pub fn validate_launch_request(request: &HeadedBrowserLaunchRequest) -> Result<Url, String> {
    if request.isolation_domain != ISOLATION_DOMAIN {
        return Err("isolation_violation: invalid isolation domain".to_string());
    }
    if request.headless {
        return Err("isolation_violation: headless mode is forbidden".to_string());
    }
    if !request.enforce_dir_mode_0700 {
        return Err("isolation_violation: 0700 directory isolation is mandatory".to_string());
    }
    let parsed = validate_allowed_google_url(&request.initial_url)?;
    let host = parsed.host_str().map(|h| h.to_ascii_lowercase()).unwrap_or_default();
    if !ALLOWED_LAUNCH_HOSTS.contains(&host.as_str()) {
        return Err("invalid_initial_url: launch host restricted to Google Cloud Console or Accounts".to_string());
    }
    Ok(parsed)
}

/// Validate a session ID strictly against `^[A-Za-z0-9._-]{1,128}$`.
pub fn validate_session_id(session_id: &str) -> Result<(), String> {
    if session_id.is_empty() || session_id.len() > 128 {
        return Err("invalid_session_id".to_string());
    }
    if !session_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("invalid_session_id".to_string());
    }
    if session_id.contains("..") {
        return Err("invalid_session_id".to_string());
    }
    Ok(())
}

pub fn contains_control_chars(value: &str) -> bool {
    value.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn has_traversal_tokens(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("..")
        || lower.contains("%2e")
        || lower.contains("%5c")
        || value.contains('\\')
}

/// Detect accidental `client_secret`, OAuth token, cookie, or password material.
pub fn contains_sensitive_material(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if SENSITIVE_SUBSTRINGS_LOWER
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return true;
    }
    value.contains("1//")
}

/// Redact `GOCSPX-*`, `Bearer`, `Authorization:`, `Proxy-Authorization:`,
/// `Cookie:`, `Set-Cookie:`, `1//*`, JSON secret fields, and key-value secrets
/// before surfacing errors or logs.
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = redact_prefixed_token(input, "GOCSPX-");
    out = redact_prefixed_token(&out, "1//");
    for header in [
        "proxy-authorization:",
        "authorization:",
        "set-cookie:",
        "cookie:",
    ] {
        out = redact_header_value(&out, header);
    }
    for json_key in [
        "client_secret",
        "refresh_token",
        "access_token",
        "session_token",
        "password",
        "cookie",
        "set_cookie",
        "authorization",
    ] {
        out = redact_json_string_field(&out, json_key);
    }
    out = redact_key_value(&out, "Bearer ");
    for key in [
        "client_secret=",
        "refresh_token=",
        "access_token=",
        "session_token=",
        "password=",
        "cookie=",
    ] {
        out = redact_key_value(&out, key);
    }
    out
}

fn redact_prefixed_token(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let prefix_lower = prefix.to_ascii_lowercase();
    while let Some(pos) = rest.to_ascii_lowercase().find(&prefix_lower) {
        result.push_str(&rest[..pos]);
        result.push_str("[REDACTED_SECRET]");
        let after = &rest[pos + prefix.len()..];
        let token_len = after
            .char_indices()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .map(|(idx, _)| idx)
            .unwrap_or(after.len());
        rest = &after[token_len..];
    }
    result.push_str(rest);
    result
}

/// Redact standard HTTP headers (`Authorization: Basic ...`, `Cookie: a=1; b=2`,
/// `Set-Cookie: ...`, `Proxy-Authorization: ...`) skipping horizontal whitespace
/// after `:` and masking through end-of-line or enclosing quote boundary.
fn redact_header_value(input: &str, header_colon: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let needle = header_colon.to_ascii_lowercase();
    while let Some(pos) = rest.to_ascii_lowercase().find(&needle) {
        let key_end = pos + header_colon.len();
        result.push_str(&rest[..key_end]);
        let after_colon = &rest[key_end..];
        let ws_len = after_colon
            .char_indices()
            .find(|(_, c)| !matches!(c, ' ' | '\t'))
            .map(|(idx, _)| idx)
            .unwrap_or(after_colon.len());
        result.push_str(&after_colon[..ws_len]);
        result.push_str("[REDACTED_SECRET]");
        let value_part = &after_colon[ws_len..];
        let val_len = value_part
            .char_indices()
            .find(|(_, c)| matches!(c, '\r' | '\n' | '"' | '\''))
            .map(|(idx, _)| idx)
            .unwrap_or(value_part.len());
        rest = &value_part[val_len..];
    }
    result.push_str(rest);
    result
}

/// Redact JSON string fields (`"client_secret": "..."`) regardless of secret prefix.
fn redact_json_string_field(input: &str, field_name: &str) -> String {
    let quoted_key = format!("\"{}\"", field_name.to_ascii_lowercase());
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.to_ascii_lowercase().find(&quoted_key) {
        let after_key = &rest[pos + quoted_key.len()..];
        let mut cursor = 0usize;
        let bytes = after_key.as_bytes();
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t' | b'\r' | b'\n') {
            cursor += 1;
        }
        if cursor >= bytes.len() || bytes[cursor] != b':' {
            result.push_str(&rest[..pos + quoted_key.len()]);
            rest = after_key;
            continue;
        }
        cursor += 1;
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t' | b'\r' | b'\n') {
            cursor += 1;
        }
        if cursor >= bytes.len() || bytes[cursor] != b'"' {
            result.push_str(&rest[..pos + quoted_key.len() + cursor]);
            rest = &after_key[cursor..];
            continue;
        }
        // Include opening quote of the value, then redact up to the unescaped closing quote.
        let val_start = cursor + 1;
        result.push_str(&rest[..pos + quoted_key.len() + val_start]);
        result.push_str("[REDACTED_SECRET]");
        let val_slice = &after_key[val_start..];
        let mut escaped = false;
        let mut val_end = val_slice.len();
        for (idx, ch) in val_slice.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                val_end = idx;
                break;
            }
        }
        rest = &val_slice[val_end..];
    }
    result.push_str(rest);
    result
}

fn redact_key_value(input: &str, key_eq: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let key_lower = key_eq.to_ascii_lowercase();
    while let Some(pos) = rest.to_ascii_lowercase().find(&key_lower) {
        result.push_str(&rest[..pos + key_eq.len()]);
        let after_eq = &rest[pos + key_eq.len()..];
        let ws_len = after_eq
            .char_indices()
            .find(|(_, c)| !matches!(c, ' ' | '\t'))
            .map(|(idx, _)| idx)
            .unwrap_or(after_eq.len());
        result.push_str(&after_eq[..ws_len]);
        result.push_str("[REDACTED_SECRET]");
        let value_part = &after_eq[ws_len..];
        let val_len = value_part
            .char_indices()
            .find(|(_, c)| c.is_ascii_whitespace() || matches!(c, '&' | '"' | '\'' | ';' | ','))
            .map(|(idx, _)| idx)
            .unwrap_or(value_part.len());
        rest = &value_part[val_len..];
    }
    result.push_str(rest);
    result
}

// ---------------------------------------------------------------------------
// Trusted browser discovery (zero shell, OS standard install paths only)
// ---------------------------------------------------------------------------

fn select_trusted_browser(
    discovered: &[DiscoveredBrowser],
    preferred: Option<BrowserFamily>,
) -> Result<DiscoveredBrowser, String> {
    let Some(wanted) = preferred else {
        return discovered
            .first()
            .cloned()
            .ok_or_else(|| "browser_not_found".to_string());
    };

    discovered
        .iter()
        .find(|candidate| candidate.family == wanted)
        .cloned()
        .ok_or_else(|| format!("browser_not_found: requested family {} is not installed", wanted.as_wire_str()))
}

fn current_platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Discover installed Chromium-family browsers from standard OS locations.
pub fn discover_installed_browsers() -> Vec<DiscoveredBrowser> {
    let mut candidates: Vec<(PathBuf, BrowserFamily)> = Vec::new();

    #[cfg(target_os = "macos")]
    {
        candidates.extend([
            (
                PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                BrowserFamily::Chrome,
            ),
            (
                PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
                BrowserFamily::Chromium,
            ),
            (
                PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
                BrowserFamily::Edge,
            ),
            (
                PathBuf::from("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"),
                BrowserFamily::Brave,
            ),
            (
                PathBuf::from("/Applications/Arc.app/Contents/MacOS/Arc"),
                BrowserFamily::Arc,
            ),
        ]);
    }

    #[cfg(target_os = "windows")]
    {
        for env_key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Ok(base) = std::env::var(env_key) {
                let root = PathBuf::from(base);
                candidates.extend([
                    (
                        root.join("Google\\Chrome\\Application\\chrome.exe"),
                        BrowserFamily::Chrome,
                    ),
                    (
                        root.join("Microsoft\\Edge\\Application\\msedge.exe"),
                        BrowserFamily::Edge,
                    ),
                    (
                        root.join("BraveSoftware\\Brave-Browser\\Application\\brave.exe"),
                        BrowserFamily::Brave,
                    ),
                    (
                        root.join("Chromium\\Application\\chrome.exe"),
                        BrowserFamily::Chromium,
                    ),
                ]);
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.extend([
            (PathBuf::from("/usr/bin/google-chrome"), BrowserFamily::Chrome),
            (
                PathBuf::from("/usr/bin/google-chrome-stable"),
                BrowserFamily::Chrome,
            ),
            (PathBuf::from("/usr/bin/chromium"), BrowserFamily::Chromium),
            (
                PathBuf::from("/usr/bin/chromium-browser"),
                BrowserFamily::Chromium,
            ),
            (PathBuf::from("/usr/bin/microsoft-edge"), BrowserFamily::Edge),
            (PathBuf::from("/usr/bin/brave-browser"), BrowserFamily::Brave),
            (PathBuf::from("/snap/bin/chromium"), BrowserFamily::Chromium),
        ]);
    }

    let mut found = Vec::new();
    for (path, family) in candidates {
        if is_regular_executable_file(&path) {
            found.push(DiscoveredBrowser {
                executable: path,
                family,
            });
        }
    }
    found
}

fn is_regular_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

// ---------------------------------------------------------------------------
// Loopback CDP discovery & isolated 0700 directory management
// ---------------------------------------------------------------------------

fn generate_session_id() -> String {
    let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u32(std::process::id());
    h1.write_u64(seq);
    h1.write_u128(nanos);
    let part1 = h1.finish();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(part1);
    h2.write_u64(seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let part2 = h2.finish();

    format!("ghb-{part1:016x}{part2:016x}")
}

fn reserve_ephemeral_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| format!("cdp_port_bind_failed: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("cdp_port_addr_failed: {e}"))?
        .port();
    drop(listener);
    if port < MIN_UNPRIVILEGED_PORT {
        return Err("cdp_port_privileged_rejected".to_string());
    }
    Ok(port)
}

fn wait_for_loopback_cdp_endpoint(
    process: &mut SystemBrowserProcess,
    profile_dir: &Path,
    expected_port: u16,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let deadline = Instant::now() + timeout;
    let active_port_file = profile_dir.join("DevToolsActivePort");

    while Instant::now() < deadline {
        if !process.is_running() {
            return Err("browser_exited_before_cdp_ready".to_string());
        }
        if let Some((port, ws_url)) = read_devtools_active_port(&active_port_file, expected_port) {
            return Ok((port, ws_url));
        }
        if let Some(ws_url) = query_loopback_json_version(expected_port) {
            if validate_loopback_cdp_ws_url(&ws_url, expected_port).is_ok() {
                return Ok((expected_port, ws_url));
            }
        }
        std::thread::sleep(CDP_POLL_INTERVAL);
    }

    Err("cdp_ready_timeout: browser did not expose a loopback CDP endpoint in time".to_string())
}

fn read_devtools_active_port(path: &Path, expected_port: u16) -> Option<(u16, String)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 2048 {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    let mut lines = content.lines();
    let port_line = lines.next()?.trim();
    let path_line = lines.next()?.trim();
    let port: u16 = port_line.parse().ok()?;
    if port != expected_port || port < MIN_UNPRIVILEGED_PORT {
        return None;
    }
    let ws_url = format!("ws://127.0.0.1:{port}{path_line}");
    validate_loopback_cdp_ws_url(&ws_url, expected_port).ok()?;
    Some((port, ws_url))
}

fn query_loopback_json_version(port: u16) -> Option<String> {
    if port < MIN_UNPRIVILEGED_PORT {
        return None;
    }
    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, LOOPBACK_HTTP_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(LOOPBACK_HTTP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(LOOPBACK_HTTP_TIMEOUT));

    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut raw = Vec::new();
    let mut limited = stream.take(MAX_CDP_VERSION_RESPONSE_BYTES as u64);
    limited.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (_, body) = text.split_once("\r\n\r\n")?;
    let parsed: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    parsed
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
}

/// Create isolated `0700` session root, `profile`, and `downloads` directories
/// atomically (using `DirBuilderExt::mode(0o700)` on Unix to avoid umask windows).
pub fn create_isolated_session_dirs(
    temp_base: &Path,
    session_id: &str,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    validate_session_id(session_id)?;
    let root = temp_base.join(format!("duduclaw-headed-oauth-{session_id}"));
    let profile = root.join("profile");
    let downloads = root.join("downloads");

    create_dir_0700_atomic(&root).map_err(|e| format!("create_isolated_root_failed: {e}"))?;

    for sub in [&profile, &downloads] {
        if let Err(e) = create_dir_0700_atomic(sub) {
            let _ = fs::remove_dir_all(&root);
            return Err(format!("create_isolated_subdir_failed: {e}"));
        }
    }

    for dir in [&root, &profile, &downloads] {
        let meta = fs::symlink_metadata(dir)
            .map_err(|e| format!("verify_isolated_dir_failed: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            let _ = fs::remove_dir_all(&root);
            return Err("isolated_dir_symlink_rejected".to_string());
        }
    }

    Ok((root, profile, downloads))
}

fn create_dir_0700_atomic(path: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Securely overwrite files inside `downloads_dir` (and remove the whole session
/// temp tree) without ever following symlinks.
pub fn secure_wipe_and_remove_dir(root_dir: &Path, downloads_dir: &Path) -> (bool, u32) {
    let Ok(root_meta) = fs::symlink_metadata(root_dir) else {
        return (true, 0);
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return (false, 0);
    }

    let files_wiped = wipe_tree_no_follow(downloads_dir);
    let removed = fs::remove_dir_all(root_dir).is_ok();
    (removed, files_wiped)
}

fn wipe_tree_no_follow(dir: &Path) -> u32 {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return 0;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };

    let mut wiped = 0u32;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(entry_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if entry_meta.file_type().is_symlink() {
            // Never open or overwrite symlink targets; remove only the link itself.
            let _ = fs::remove_file(&path);
            continue;
        }
        if entry_meta.is_dir() {
            wiped = wiped.saturating_add(wipe_tree_no_follow(&path));
        } else if entry_meta.is_file() && secure_overwrite_and_unlink(&path) {
            wiped = wiped.saturating_add(1);
        }
    }
    wiped
}

// Verified against libc-0.2.191 & macOS SDK fcntl.h:
// - macOS:        O_NOFOLLOW = 0x0100
// - Linux x86_64: O_NOFOLLOW = 0x20000 (0400000 octal)
// - Linux aarch64:O_NOFOLLOW = 0x8000  (0100000 octal; 0x10000 is O_DIRECT!)
// - Linux x86:    O_NOFOLLOW = 0x20000 (0400000 octal)
#[cfg(target_os = "macos")]
pub(crate) const UNIX_O_NOFOLLOW: i32 = 0x0100;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
pub(crate) const UNIX_O_NOFOLLOW: i32 = 0x20000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) const UNIX_O_NOFOLLOW: i32 = 0x8000;
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "x86")))
))]
compile_error!("Unsupported Unix architecture: define verified UNIX_O_NOFOLLOW constant for this target");

fn secure_overwrite_and_unlink(path: &Path) -> bool {
    let Ok(lstat) = fs::symlink_metadata(path) else {
        return false;
    };
    if lstat.file_type().is_symlink() || !lstat.is_file() {
        return false;
    }

    let size = lstat.len() as usize;
    let mut overwrite_ok = size == 0;
    if size > 0 {
        let mut opts = OpenOptions::new();
        opts.write(true);
        #[cfg(unix)]
        {
            opts.custom_flags(UNIX_O_NOFOLLOW);
        }

        if let Ok(mut file) = opts.open(path) {
            let safe_target = match file.metadata() {
                Ok(fstat) => {
                    #[cfg(unix)]
                    {
                        fstat.is_file() && fstat.dev() == lstat.dev() && fstat.ino() == lstat.ino()
                    }
                    #[cfg(not(unix))]
                    {
                        fstat.is_file()
                    }
                }
                Err(_) => false,
            };

            if safe_target {
                let mut buf = vec![0u8; size.min(WIPE_CHUNK_SIZE)];
                // Pass 1: pseudo-random overwrite
                fill_overwrite_bytes(&mut buf);
                let mut pass1_ok = true;
                let mut remaining = size;
                while remaining > 0 {
                    let n = remaining.min(buf.len());
                    if file.write_all(&buf[..n]).is_err() {
                        pass1_ok = false;
                        break;
                    }
                    remaining -= n;
                }
                if pass1_ok {
                    pass1_ok = file.sync_all().is_ok();
                }

                // Pass 2: zero overwrite
                let mut pass2_ok = false;
                if pass1_ok {
                    buf.fill(0);
                    if file.seek(SeekFrom::Start(0)).is_ok() {
                        pass2_ok = true;
                        let mut remaining = size;
                        while remaining > 0 {
                            let n = remaining.min(buf.len());
                            if file.write_all(&buf[..n]).is_err() {
                                pass2_ok = false;
                                break;
                            }
                            remaining -= n;
                        }
                        if pass2_ok {
                            pass2_ok = file.sync_all().is_ok();
                        }
                    }
                }
                overwrite_ok = pass1_ok && pass2_ok;
            }
        }
    }

    let unlinked = fs::remove_file(path).is_ok();
    overwrite_ok && unlinked
}

fn fill_overwrite_bytes(buf: &mut [u8]) {
    #[cfg(unix)]
    if let Ok(mut urandom) = fs::File::open("/dev/urandom") {
        if urandom.read_exact(buf).is_ok() {
            return;
        }
    }

    let mut state = RandomState::new().build_hasher().finish() ^ 0xa5a5_5a5a_f0f0_0f0f;
    for chunk in buf.chunks_mut(8) {
        // SplitMix64 mixing for portable non-zero overwrite bytes.
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        let bytes = z.to_le_bytes();
        let len = chunk.len();
        chunk.copy_from_slice(&bytes[..len]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct FakeProcess {
        pid: u32,
        running: Arc<AtomicBool>,
        terminated: Arc<AtomicBool>,
    }

    impl ManagedBrowserProcess for FakeProcess {
        fn pid(&self) -> Option<u32> {
            Some(self.pid)
        }

        fn is_running(&mut self) -> bool {
            self.running.load(Ordering::SeqCst)
        }

        fn terminate(&mut self) -> bool {
            self.running.store(false, Ordering::SeqCst);
            self.terminated.store(true, Ordering::SeqCst);
            true
        }
    }

    struct FakeLauncher {
        browsers: Vec<DiscoveredBrowser>,
        ws_override: Option<String>,
        running_flag: Arc<AtomicBool>,
        terminated_flag: Arc<AtomicBool>,
        last_spawn_url: Arc<Mutex<Option<String>>>,
    }

    impl FakeLauncher {
        fn with_chrome() -> Self {
            Self {
                browsers: vec![DiscoveredBrowser {
                    executable: PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                    family: BrowserFamily::Chrome,
                }],
                ws_override: None,
                running_flag: Arc::new(AtomicBool::new(true)),
                terminated_flag: Arc::new(AtomicBool::new(false)),
                last_spawn_url: Arc::new(Mutex::new(None)),
            }
        }
    }

    impl BrowserProcessLauncher for FakeLauncher {
        fn discover_browsers(&self) -> Vec<DiscoveredBrowser> {
            self.browsers.clone()
        }

        fn spawn_browser(&self, spec: &BrowserSpawnSpec) -> Result<SpawnedBrowserHandle, String> {
            self.running_flag.store(true, Ordering::SeqCst);
            self.terminated_flag.store(false, Ordering::SeqCst);
            *self.last_spawn_url.lock().unwrap() = Some(spec.initial_url.clone());
            let ws_url = self.ws_override.clone().unwrap_or_else(|| {
                format!("ws://127.0.0.1:{}/devtools/browser/test-guid", spec.cdp_port)
            });
            Ok(SpawnedBrowserHandle {
                process: Box::new(FakeProcess {
                    pid: 4242,
                    running: Arc::clone(&self.running_flag),
                    terminated: Arc::clone(&self.terminated_flag),
                }),
                cdp_port: spec.cdp_port,
                cdp_ws_url: ws_url,
            })
        }
    }

    fn make_test_base_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "duduclaw-wp5-test-{label}-{}",
            generate_session_id()
        ));
        fs::create_dir_all(&dir).expect("create test base dir");
        dir
    }

    #[test]
    fn google_url_allowlist_accepts_approved_urls_and_rejects_malicious_inputs() {
        let valid = [
            "https://console.cloud.google.com/projectcreate?hl=en",
            "https://console.cloud.google.com/apis/enableflow?apiid=gmail.googleapis.com&project=corp-shared-482913&hl=en",
            "https://console.cloud.google.com/auth/clients/create?project=corp-shared-482913&hl=en",
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=test.apps.googleusercontent.com",
            "https://myaccount.google.com/permissions",
        ];
        for url in valid {
            assert!(
                validate_allowed_google_url(url).is_ok(),
                "expected valid URL to pass: {url}"
            );
        }

        let malicious = [
            "",
            "http://console.cloud.google.com/projectcreate",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<h1>x</h1>",
            "https://user:pass@console.cloud.google.com/projectcreate",
            "https://console.cloud.google.com.evil.example/projectcreate",
            "https://evil.example/projectcreate",
            "https://console.cloud.google.com:8443/projectcreate",
            "https://console.cloud.google.com/projectcreate#evil-fragment",
            "https://console.cloud.google.com/projectcreate\r\nX-Inject: 1",
            "https://console.cloud.google.com/auth/../secret",
            "https://console.cloud.google.com/auth/%2e%2e/secret",
            "https://console.cloud.google.com/unapproved/path",
            "https://console.cloud.google.com/projectcreate?project=BAD_PROJECT",
            "https://console.cloud.google.com/projectcreate?client_secret=GOCSPX-canary",
        ];
        for bad in malicious {
            assert!(
                validate_allowed_google_url(bad).is_err(),
                "expected malicious URL to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn gcp_project_id_validation_enforces_exact_boundaries() {
        assert!(is_valid_gcp_project_id("abcdef"));
        assert!(is_valid_gcp_project_id("corp-shared-482913"));
        assert!(is_valid_gcp_project_id("a12345678901234567890123456789"));

        assert!(!is_valid_gcp_project_id("abcde"));
        assert!(!is_valid_gcp_project_id("a123456789012345678901234567890"));
        assert!(!is_valid_gcp_project_id("1starts-with-digit"));
        assert!(!is_valid_gcp_project_id("ends-with-dash-"));
        assert!(!is_valid_gcp_project_id("Upper-Case-123"));
        assert!(!is_valid_gcp_project_id("bad_underscore"));
        assert!(!is_valid_gcp_project_id("evil;rm-rf"));

        let built = build_gcp_console_url(
            "/auth/clients/create",
            Some("corp-shared-482913"),
            Some("admin@corp.example"),
        )
        .expect("valid console URL");
        assert!(built.contains("project=corp-shared-482913"));
        assert!(built.contains("authuser=admin%40corp.example"));
        assert!(built.contains("hl=en"));
        assert!(build_gcp_console_url("/auth/clients/create", Some("BAD_ID"), None).is_err());
    }

    #[test]
    fn session_lifecycle_concurrency_limit_and_drop_cleanup() {
        let base = make_test_base_dir("lifecycle");
        let launcher = Arc::new(FakeLauncher::with_chrome());
        let terminated_flag = Arc::clone(&launcher.terminated_flag);
        let mgr = HeadedBrowserManager::with_launcher(launcher, base.clone());

        let probe = mgr.probe();
        assert!(probe.supported);
        assert_eq!(probe.browser_family.as_deref(), Some("chrome"));

        let req = HeadedBrowserLaunchRequest {
            initial_url: "https://console.cloud.google.com/projectcreate?hl=en".to_string(),
            isolation_domain: ISOLATION_DOMAIN.to_string(),
            headless: false,
            enforce_dir_mode_0700: true,
            preferred_browser_family: Some(BrowserFamily::Chrome),
        };
        let launched = mgr.launch_sync(req.clone()).expect("first session launches");
        assert_eq!(mgr.active_session_count(), 1);
        assert!(launched.cdp_port >= MIN_UNPRIVILEGED_PORT);
        assert!(launched.cdp_ws_url.starts_with("ws://127.0.0.1:"));

        // Isolated downloads directory exists with 0700 on Unix.
        let download_path = PathBuf::from(&launched.isolated_download_dir);
        assert!(download_path.is_dir());
        #[cfg(unix)]
        {
            let mode = fs::metadata(&download_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }

        // Write a synthetic credential file inside downloads_dir to verify secure wipe count.
        let synthetic_file = download_path.join("client_secret_test.json");
        fs::write(&synthetic_file, b"{\"web\":{\"client_id\":\"x\"}}").unwrap();

        // Concurrency cap rejects a second concurrent session.
        let second = mgr.launch_sync(req.clone());
        assert!(second.is_err());
        assert!(second.unwrap_err().contains("session_limit_reached"));

        // Endpoint status query succeeds for active session and rejects unknown session_id.
        let ep = mgr
            .query_cdp_endpoint(&launched.session_id)
            .expect("query active session");
        assert!(ep.running);
        assert_eq!(ep.cdp_port, launched.cdp_port);
        assert!(mgr.query_cdp_endpoint("nonexistent-session").is_err());

        // Cleanup terminates child, wipes file, removes temp dir, and frees slot.
        let cleaned = mgr
            .cleanup_session(
                &launched.session_id,
                Some(CLEANUP_MODE_SECURE_WIPE),
                Some("test_done"),
            )
            .expect("cleanup succeeds");
        assert!(cleaned.process_terminated);
        assert!(cleaned.temp_dir_removed);
        assert_eq!(cleaned.files_wiped, 1);
        assert!(terminated_flag.load(Ordering::SeqCst));
        assert!(!download_path.exists());
        assert_eq!(mgr.active_session_count(), 0);

        // Relaunch and verify Drop automatically cleans up temp directory and terminates child.
        let launched2 = mgr.launch_sync(req).expect("second launch after cleanup");
        let download_path2 = PathBuf::from(&launched2.isolated_download_dir);
        assert!(download_path2.is_dir());
        drop(mgr);
        assert!(!download_path2.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fails_closed_on_isolation_violation_missing_family_and_non_loopback_cdp() {
        let base = make_test_base_dir("failclosed");
        let launcher = Arc::new(FakeLauncher::with_chrome());
        let mgr = HeadedBrowserManager::with_launcher(launcher, base.clone());

        // Wrong isolation domain
        let err = mgr
            .launch_sync(HeadedBrowserLaunchRequest {
                initial_url: "https://console.cloud.google.com/projectcreate?hl=en".to_string(),
                isolation_domain: "computer_use_sessions".to_string(),
                headless: false,
                enforce_dir_mode_0700: true,
                preferred_browser_family: None,
            })
            .unwrap_err();
        assert!(err.contains("isolation_violation"));

        // Headless mode forbidden
        let err = mgr
            .launch_sync(HeadedBrowserLaunchRequest {
                initial_url: "https://console.cloud.google.com/projectcreate?hl=en".to_string(),
                isolation_domain: ISOLATION_DOMAIN.to_string(),
                headless: true,
                enforce_dir_mode_0700: true,
                preferred_browser_family: None,
            })
            .unwrap_err();
        assert!(err.contains("isolation_violation"));

        // Uninstalled requested browser family fails closed cleanly
        let err = mgr
            .launch_sync(HeadedBrowserLaunchRequest {
                initial_url: "https://console.cloud.google.com/projectcreate?hl=en".to_string(),
                isolation_domain: ISOLATION_DOMAIN.to_string(),
                headless: false,
                enforce_dir_mode_0700: true,
                preferred_browser_family: Some(BrowserFamily::Brave),
            })
            .unwrap_err();
        assert!(err.contains("browser_not_found"));

        // myaccount.google.com is not allowed as initial launch target
        let err = mgr
            .launch_sync(HeadedBrowserLaunchRequest {
                initial_url: "https://myaccount.google.com/permissions".to_string(),
                isolation_domain: ISOLATION_DOMAIN.to_string(),
                headless: false,
                enforce_dir_mode_0700: true,
                preferred_browser_family: None,
            })
            .unwrap_err();
        assert!(err.contains("invalid_initial_url"));

        // CDP endpoint with query string is rejected
        assert!(validate_loopback_cdp_ws_url(
            "ws://127.0.0.1:49222/devtools/browser/abc?token=leak",
            49222
        )
        .is_err());

        // Non-loopback CDP endpoint rolls back process & temp dir
        let evil_launcher = Arc::new(FakeLauncher {
            browsers: vec![DiscoveredBrowser {
                executable: PathBuf::from("/usr/bin/chromium"),
                family: BrowserFamily::Chromium,
            }],
            ws_override: Some("ws://evil.example:9222/devtools/browser/pwn".to_string()),
            running_flag: Arc::new(AtomicBool::new(true)),
            terminated_flag: Arc::new(AtomicBool::new(false)),
            last_spawn_url: Arc::new(Mutex::new(None)),
        });
        let evil_terminated = Arc::clone(&evil_launcher.terminated_flag);
        let evil_mgr = HeadedBrowserManager::with_launcher(evil_launcher, base.clone());
        let err = evil_mgr
            .launch_sync(HeadedBrowserLaunchRequest {
                initial_url: "https://console.cloud.google.com/projectcreate?hl=en".to_string(),
                isolation_domain: ISOLATION_DOMAIN.to_string(),
                headless: false,
                enforce_dir_mode_0700: true,
                preferred_browser_family: None,
            })
            .unwrap_err();
        assert!(err.contains("invalid_cdp_endpoint"));
        assert!(evil_terminated.load(Ordering::SeqCst));
        assert_eq!(evil_mgr.active_session_count(), 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unix_o_nofollow_constant_matches_target_abi() {
        #[cfg(target_os = "macos")]
        assert_eq!(UNIX_O_NOFOLLOW, 0x0100);
        #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
        assert_eq!(UNIX_O_NOFOLLOW, 0x20000);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            assert_eq!(UNIX_O_NOFOLLOW, 0x8000);
            assert_ne!(UNIX_O_NOFOLLOW, 0x10000); // 0x10000 is O_DIRECT on arm64 Linux
        }
    }

    #[test]
    fn launch_sync_passes_normalized_url_and_rejects_whitespace_or_empty_userinfo() {
        // Surrounding whitespace and empty userinfo `@` are rejected fail-closed.
        assert!(validate_allowed_google_url(" https://console.cloud.google.com/projectcreate?hl=en").is_err());
        assert!(validate_allowed_google_url("https://console.cloud.google.com/projectcreate?hl=en ").is_err());
        assert!(validate_allowed_google_url("https://@console.cloud.google.com/projectcreate?hl=en").is_err());
        assert!(validate_allowed_google_url("https://accounts.google.com/unapproved/path").is_err());

        let base = make_test_base_dir("normurl");
        let launcher = Arc::new(FakeLauncher::with_chrome());
        let last_spawn_url = Arc::clone(&launcher.last_spawn_url);
        let mgr = HeadedBrowserManager::with_launcher(launcher, base.clone());

        let launched = mgr
            .launch_sync(HeadedBrowserLaunchRequest {
                initial_url: "https://CONSOLE.CLOUD.GOOGLE.COM/projectcreate?hl=en".to_string(),
                isolation_domain: ISOLATION_DOMAIN.to_string(),
                headless: false,
                enforce_dir_mode_0700: true,
                preferred_browser_family: None,
            })
            .expect("launch with uppercase host normalizes cleanly");

        assert_eq!(
            last_spawn_url.lock().unwrap().as_deref(),
            Some("https://console.cloud.google.com/projectcreate?hl=en")
        );
        let _ = mgr.cleanup_session(&launched.session_id, Some(CLEANUP_MODE_SECURE_WIPE), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn zero_exposure_redaction_and_wp4_serde_contract_roundtrip() {
        let canary = ["GOCSPX", "wp5", "canary", "7777"].join("-");
        let refresh_canary = ["1//", "test", "refresh", "000000000000"].join("");
        let basic_canary = ["Basic ", "dXNlcjpwYXNz", "0000"].join("");
        let raw_err = format!(
            "failed client_secret=topsecret123 debug={canary} Bearer tok_demo_0000\nAuthorization: {basic_canary}\nProxy-Authorization: Basic proxy_demo_0000\nCookie: SID=abc_demo_1; HSID=def_demo_2\nSet-Cookie: session_id=xyz_demo_3; HttpOnly\n{{\"client_secret\": \"plain-json-secret-99\", \"refresh_token\": \"{refresh_canary}\"}}"
        );
        let redacted = redact_sensitive_text(&raw_err);
        for leaked in [
            canary.as_str(),
            "topsecret123",
            "tok_demo_0000",
            "dXNlcjpwYXNz",
            "proxy_demo_0000",
            "abc_demo_1",
            "def_demo_2",
            "xyz_demo_3",
            "plain-json-secret-99",
            refresh_canary.as_str(),
        ] {
            assert!(
                !redacted.contains(leaked),
                "expected secret to be redacted: {leaked} in {redacted}"
            );
        }
        assert!(redacted.contains("[REDACTED_SECRET]"));

        // Verify runtime IPC strict JSON deserializer enforces #[serde(deny_unknown_fields)] on all 4 commands.
        assert!(parse_strict_probe_value(&serde_json::json!(null)).is_ok());
        assert!(parse_strict_probe_value(&serde_json::json!({})).is_ok());
        assert!(parse_strict_probe_value(&serde_json::json!({"unexpected": true})).is_err());

        assert!(parse_strict_json_value::<HeadedBrowserCdpEndpointRequest>(
            &serde_json::json!({"session_id": "ghb-1", "extra": "denied"})
        )
        .is_err());
        assert!(parse_strict_json_value::<HeadedBrowserCleanupRequest>(
            &serde_json::json!({"session_id": "ghb-1", "password": "denied"})
        )
        .is_err());
        assert!(parse_strict_json_value::<HeadedBrowserLaunchRequest>(
            &serde_json::json!({
                "initial_url": "https://console.cloud.google.com/projectcreate?hl=en",
                "isolation_domain": "user-headed-oauth-builder",
                "headless": false,
                "enforce_dir_mode_0700": true,
                "preferred_browser_executable": "/bin/sh"
            })
        )
        .is_err());

        // Verify exact snake_case JSON wire contract matching WP4/WP5 `tauriHeadedLauncher.ts`.
        let launch_json = r#"{
            "initial_url": "https://console.cloud.google.com/projectcreate?hl=en",
            "isolation_domain": "user-headed-oauth-builder",
            "headless": false,
            "enforce_dir_mode_0700": true,
            "preferred_browser_family": "chrome"
        }"#;
        let parsed_req: HeadedBrowserLaunchRequest =
            serde_json::from_str(launch_json).expect("deserialize launch request");
        assert_eq!(parsed_req.isolation_domain, ISOLATION_DOMAIN);
        assert_eq!(parsed_req.preferred_browser_family, Some(BrowserFamily::Chrome));
        assert!(!parsed_req.headless);

        // Arbitrary executable path field and secret fields must be rejected (`#[serde(deny_unknown_fields)]`).
        let path_injection_json = r#"{
            "initial_url": "https://console.cloud.google.com/projectcreate?hl=en",
            "isolation_domain": "user-headed-oauth-builder",
            "headless": false,
            "enforce_dir_mode_0700": true,
            "preferred_browser_executable": "/bin/sh"
        }"#;
        assert!(serde_json::from_str::<HeadedBrowserLaunchRequest>(path_injection_json).is_err());

        let bad_req_json = r#"{
            "initial_url": "https://console.cloud.google.com/projectcreate?hl=en",
            "isolation_domain": "user-headed-oauth-builder",
            "headless": false,
            "enforce_dir_mode_0700": true,
            "client_secret": "forbidden"
        }"#;
        assert!(serde_json::from_str::<HeadedBrowserLaunchRequest>(bad_req_json).is_err());

        let probe_val = serde_json::to_value(HeadedBrowserProbeResponse {
            supported: true,
            browser_family: Some("chromium".to_string()),
            platform: Some("linux".to_string()),
            reason: None,
        })
        .unwrap();
        assert_eq!(probe_val["supported"], true);
        assert_eq!(probe_val["browser_family"], "chromium");
        assert!(probe_val.get("browser_executable").is_none());

        let launch_resp_val = serde_json::to_value(HeadedBrowserLaunchResponse {
            session_id: "ghb-1234".to_string(),
            cdp_port: 49222,
            cdp_ws_url: "ws://127.0.0.1:49222/devtools/browser/abc".to_string(),
            isolated_download_dir: "/tmp/duduclaw-headed-oauth-ghb-1234/downloads".to_string(),
            browser_family: Some("chromium".to_string()),
            pid: Some(1234),
        })
        .unwrap();
        assert_eq!(launch_resp_val["session_id"], "ghb-1234");
        assert_eq!(launch_resp_val["cdp_port"], 49222);
        assert_eq!(
            launch_resp_val["cdp_ws_url"],
            "ws://127.0.0.1:49222/devtools/browser/abc"
        );
        assert_eq!(
            launch_resp_val["isolated_download_dir"],
            "/tmp/duduclaw-headed-oauth-ghb-1234/downloads"
        );
        assert!(launch_resp_val.get("browser_executable").is_none());

        let endpoint_val = serde_json::to_value(HeadedBrowserCdpEndpointResponse {
            session_id: "ghb-1234".to_string(),
            running: true,
            cdp_port: 49222,
            cdp_ws_url: "ws://127.0.0.1:49222/devtools/browser/abc".to_string(),
        })
        .unwrap();
        assert_eq!(endpoint_val["running"], true);

        let cleanup_val = serde_json::to_value(HeadedBrowserCleanupResponse {
            session_id: "ghb-1234".to_string(),
            process_terminated: true,
            temp_dir_removed: true,
            files_wiped: 2,
        })
        .unwrap();
        assert_eq!(cleanup_val["process_terminated"], true);
        assert_eq!(cleanup_val["temp_dir_removed"], true);
        assert_eq!(cleanup_val["files_wiped"], 2);
    }
}
