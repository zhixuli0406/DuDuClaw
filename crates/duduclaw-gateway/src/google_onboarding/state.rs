//! Persistent 8-step Google onboarding state machine (`<home>/google-onboarding-state.json`).
//!
//! Security invariants:
//! - NEVER stores `client_secret`, access/refresh tokens, authorization codes, or cookies.
//! - Owner-only (`0600`) atomic writes under cross-process advisory file lock.
//! - Dynamically locks `locked_project_id` with strict GCP project-id validation.
//! - Separates client import from live OAuth connection verification (decoupled truth).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const STATE_FILE: &str = "google-onboarding-state.json";
const STATE_SCHEMA_VERSION: u32 = 1;
const MAX_STATE_BYTES: u64 = 128 * 1024;
const GCP_CONSOLE_ORIGIN: &str = "https://console.cloud.google.com";

/// Default 8 Google Workspace APIs enabled in one `apis/enableflow` click.
pub const BASE_GOOGLE_API_IDS: &[&str] = &[
    "gmail.googleapis.com",
    "calendar-json.googleapis.com",
    "sheets.googleapis.com",
    "drive.googleapis.com",
    "docs.googleapis.com",
    "slides.googleapis.com",
    "forms.googleapis.com",
    "tasks.googleapis.com",
];
pub const CHAT_GOOGLE_API_ID: &str = "chat.googleapis.com";
pub const MEET_GOOGLE_API_ID: &str = "meet.googleapis.com";

/// Closed set of non-secret diagnostic codes permitted in persisted state.
pub const ALLOWED_DIAGNOSTIC_CODES: &[&str] = &[
    "gcp_project_quota_exceeded",
    "gcp_project_inaccessible",
    "gcp_page_timeout",
    "gcp_selector_mismatch",
    "gcp_download_missed",
    "gcp_account_mismatch",
    "oauth_access_denied",
    "oauth_admin_policy_enforced",
    "oauth_invalid_scope",
    "client_json_invalid",
    "unknown_step_failure",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingMode {
    Assist,
    SideBySide,
    External,
}

impl Default for OnboardingMode {
    fn default() -> Self {
        Self::External
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStep {
    Account,
    Project,
    Apis,
    Branding,
    Links,
    Publish,
    Client,
    Connect,
    Done,
}

impl OnboardingStep {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Project => "project",
            Self::Apis => "apis",
            Self::Branding => "branding",
            Self::Links => "links",
            Self::Publish => "publish",
            Self::Client => "client",
            Self::Connect => "connect",
            Self::Done => "done",
        }
    }

    /// Deterministic next step honoring the Workspace Internal fast-path
    /// (skips `links` and `publish`).
    pub fn next_for(self, account_type: AccountType) -> Self {
        match self {
            Self::Account => Self::Project,
            Self::Project => Self::Apis,
            Self::Apis => Self::Branding,
            Self::Branding => match account_type {
                AccountType::WorkspaceInternal => Self::Client,
                AccountType::Unknown
                | AccountType::Personal
                | AccountType::WorkspaceExternal => Self::Links,
            },
            Self::Links => Self::Publish,
            Self::Publish => Self::Client,
            Self::Client => Self::Connect,
            Self::Connect => Self::Done,
            Self::Done => Self::Done,
        }
    }

    pub fn requires_locked_project(self) -> bool {
        matches!(
            self,
            Self::Apis
                | Self::Branding
                | Self::Links
                | Self::Publish
                | Self::Client
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountType {
    Unknown,
    Personal,
    WorkspaceInternal,
    WorkspaceExternal,
}

impl Default for AccountType {
    fn default() -> Self {
        Self::Unknown
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishMode {
    Undecided,
    Testing,
    Production,
}

impl Default for PublishMode {
    fn default() -> Self {
        Self::Undecided
    }
}

/// The three mandatory human checkpoints that automation may never perform on
/// the user's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanCheckpoint {
    GoogleLogin,
    PolicyTerms,
    OauthConsent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportedClientType {
    Web,
    Installed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnboardingState {
    pub schema_version: u32,
    pub session_id: String,
    pub mode: OnboardingMode,
    pub step: OnboardingStep,
    pub account_type: AccountType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id_locked_at: Option<String>,
    #[serde(default)]
    pub reuse_existing_app: bool,
    #[serde(default)]
    pub include_chat_api: bool,
    #[serde(default)]
    pub include_meet_api: bool,
    #[serde(default)]
    pub publish_mode: PublishMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_client_type: Option<ImportedClientType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_redirect_uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_human_action: Option<HumanCheckpoint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub step_failures: BTreeMap<String, u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_diagnostic_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_handoff_triggered_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl OnboardingState {
    pub fn fresh(default_mode: OnboardingMode) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            session_id: uuid::Uuid::new_v4().to_string(),
            mode: default_mode,
            step: OnboardingStep::Account,
            account_type: AccountType::Unknown,
            target_email: None,
            provisional_project_id: None,
            locked_project_id: None,
            project_id_locked_at: None,
            reuse_existing_app: false,
            include_chat_api: false,
            include_meet_api: false,
            publish_mode: PublishMode::Undecided,
            imported_client_type: None,
            imported_redirect_uris: Vec::new(),
            awaiting_human_action: None,
            step_failures: BTreeMap::new(),
            last_diagnostic_code: None,
            auto_handoff_triggered_at: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    pub fn current_step_failures(&self) -> u8 {
        self.step_failures
            .get(self.step.as_str())
            .copied()
            .unwrap_or(0)
    }

    pub fn two_strike_handoff_recommended(&self) -> bool {
        self.auto_handoff_triggered_at.is_some()
            || (self.current_step_failures() >= 2 && self.mode == OnboardingMode::Assist)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcpStepUrls {
    pub project_create: String,
    pub enable_apis: Option<String>,
    pub branding: Option<String>,
    pub audience: Option<String>,
    pub scopes: Option<String>,
    pub clients: Option<String>,
    pub client_create: Option<String>,
    pub enabled_api_ids: Vec<String>,
    pub required_scopes: Vec<String>,
}

pub fn state_path(home: &Path) -> PathBuf {
    home.join(STATE_FILE)
}

/// Validate a GCP Project ID per Google Cloud's specification:
/// 6 to 30 characters, lowercase ASCII letters, digits, or hyphens; must start
/// with a lowercase letter and must not end with a hyphen.
pub fn is_valid_gcp_project_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if !(6..=30).contains(&bytes.len()) {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Extract a strictly validated GCP Project ID from either a bare project ID or
/// a pasted Google Cloud Console URL (`https://console.cloud.google.com/...?...project=<id>`).
pub fn extract_project_id_from_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return Err("請提供有效的 Google Cloud Project ID 或控制台網址。".into());
    }
    if is_valid_gcp_project_id(trimmed) {
        return Ok(trimmed.to_string());
    }
    if let Ok(url) = url::Url::parse(trimmed) {
        let host_ok = url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("console.cloud.google.com"));
        if !host_ok {
            return Err("控制台網址必須來自 console.cloud.google.com。".into());
        }
        for (k, v) in url.query_pairs() {
            if k == "project" && is_valid_gcp_project_id(v.as_ref()) {
                return Ok(v.into_owned());
            }
        }
    }
    Err(
        "無法識別有效的 Google Cloud Project ID（需為 6–30 字元小寫英數與連字號，例如 duduclaw-app-482913）。"
            .into(),
    )
}

/// Infer Personal vs Workspace Internal from a normalized email address.
pub fn infer_account_type(email: &str) -> AccountType {
    match duduclaw_core::google_identity::email_domain(email) {
        Some("gmail.com" | "googlemail.com") => AccountType::Personal,
        Some(_) => AccountType::WorkspaceInternal,
        None => AccountType::Unknown,
    }
}

pub fn is_allowed_diagnostic_code(code: &str) -> bool {
    ALLOWED_DIAGNOSTIC_CODES.contains(&code)
}

/// Build strictly host-whitelisted (`console.cloud.google.com`) deep-link URLs
/// with `hl=en` forced for deterministic Zero-Exposure UI flows.
/// Project-scoped URLs (steps 3–7) are emitted ONLY after `locked_project_id`
/// passes strict validation; we never guess a project ID from display names.
pub fn build_gcp_step_urls(home: &Path, state: &OnboardingState) -> GcpStepUrls {
    let authuser = state.target_email.as_deref();
    let project = state
        .locked_project_id
        .as_deref()
        .filter(|id| is_valid_gcp_project_id(id));

    let mut api_ids: Vec<String> = BASE_GOOGLE_API_IDS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if state.include_chat_api || crate::google_workspace::chat_read_enabled(home)
        || crate::google_workspace::chat_send_enabled(home)
    {
        api_ids.push(CHAT_GOOGLE_API_ID.to_string());
    }
    if state.include_meet_api {
        api_ids.push(MEET_GOOGLE_API_ID.to_string());
    }

    let required_scopes: Vec<String> = crate::google_workspace::requested_scopes(home)
        .into_iter()
        .map(str::to_string)
        .collect();

    let project_create = build_console_url("/projectcreate", None, authuser, None);
    let enable_apis = project.map(|pid| {
        let joined = api_ids.join(",");
        build_console_url(
            "/apis/enableflow",
            Some(pid),
            authuser,
            Some(("apiid", joined.as_str())),
        )
    });
    let branding = project.map(|pid| build_console_url("/auth/branding", Some(pid), authuser, None));
    let audience = project.map(|pid| build_console_url("/auth/audience", Some(pid), authuser, None));
    let scopes = project.map(|pid| build_console_url("/auth/scopes", Some(pid), authuser, None));
    let clients = project.map(|pid| build_console_url("/auth/clients", Some(pid), authuser, None));
    let client_create =
        project.map(|pid| build_console_url("/auth/clients/create", Some(pid), authuser, None));

    GcpStepUrls {
        project_create,
        enable_apis,
        branding,
        audience,
        scopes,
        clients,
        client_create,
        enabled_api_ids: api_ids,
        required_scopes,
    }
}

fn build_console_url(
    path: &str,
    project: Option<&str>,
    authuser: Option<&str>,
    extra: Option<(&str, &str)>,
) -> String {
    let mut url = url::Url::parse(&format!("{GCP_CONSOLE_ORIGIN}{path}"))
        .expect("static console.cloud.google.com URL is valid");
    {
        let mut pairs = url.query_pairs_mut();
        if let Some((k, v)) = extra {
            pairs.append_pair(k, v);
        }
        if let Some(pid) = project {
            pairs.append_pair("project", pid);
        }
        if let Some(email) = authuser {
            pairs.append_pair("authuser", email);
        }
        pairs.append_pair("hl", "en");
    }
    url.into()
}

fn validate_state(state: &OnboardingState) -> Result<(), String> {
    if state.schema_version != STATE_SCHEMA_VERSION {
        return Err("設定精靈狀態檔案版本不相容。".into());
    }
    if state.session_id.is_empty()
        || state.session_id.len() > 128
        || state.session_id.chars().any(char::is_control)
    {
        return Err("設定精靈工作階段編號無效。".into());
    }
    if let Some(email) = &state.target_email {
        let normalized = duduclaw_core::google_identity::normalize_email(email)?;
        if &normalized != email {
            return Err("目標信箱未正規化。".into());
        }
    }
    if let Some(pid) = &state.provisional_project_id {
        if !is_valid_gcp_project_id(pid) {
            return Err("暫存 Project ID 格式無效。".into());
        }
    }
    if let Some(pid) = &state.locked_project_id {
        if !is_valid_gcp_project_id(pid) {
            return Err("鎖定的 Project ID 格式無效。".into());
        }
    }
    if let Some(code) = &state.last_diagnostic_code {
        if !is_allowed_diagnostic_code(code) {
            return Err("診斷代碼不在允許清單中。".into());
        }
    }
    if let Some(ts) = &state.auto_handoff_triggered_at {
        if ts.is_empty() || ts.len() > 64 || ts.chars().any(char::is_control) {
            return Err("自動降級時間戳格式無效。".into());
        }
    }
    if state.imported_redirect_uris.len() > 32
        || state
            .imported_redirect_uris
            .iter()
            .any(|u| u.len() > 2048 || u.chars().any(char::is_control))
    {
        return Err("已匯入的 Redirect URI 清單格式無效。".into());
    }
    Ok(())
}

/// Load persisted onboarding state if present on disk. Returns `Ok(None)` when
/// absent; fails closed on corrupt or oversized files.
pub fn load_state(home: &Path) -> Result<Option<OnboardingState>, String> {
    let path = state_path(home);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= MAX_STATE_BYTES => {}
        _ => return Err("無法讀取 Google 設定進度檔案，請先重設後再試。".into()),
    }
    let bytes = std::fs::read(&path)
        .map_err(|_| "無法讀取 Google 設定進度檔案。".to_string())?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err("Google 設定進度檔案超過容量上限。".into());
    }
    let state: OnboardingState = serde_json::from_slice(&bytes)
        .map_err(|_| "Google 設定進度檔案格式損毀，請重設進度。".to_string())?;
    validate_state(&state)?;
    Ok(Some(state))
}

/// Atomically persist onboarding state (`0600`) under advisory file lock.
pub fn save_state(home: &Path, state: &OnboardingState) -> Result<(), String> {
    validate_state(state)?;
    let path = state_path(home);
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| "無法序列化 Google 設定進度。".to_string())?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err("Google 設定進度超過容量上限。".into());
    }
    let mut write_result = None;
    duduclaw_core::with_file_lock(&path, || {
        write_result = Some(
            duduclaw_agent::mcp_template::write_mcp_config_atomic(&path, &bytes)
                .map_err(|_| "無法寫入 Google 設定進度檔案。".to_string()),
        );
        Ok(())
    })
    .map_err(|_| "無法鎖定 Google 設定進度檔案。".to_string())?;
    write_result.unwrap_or_else(|| Err("無法寫入 Google 設定進度檔案。".into()))
}

/// Atomically load-modify-save onboarding state under the advisory file lock.
pub fn update_state_locked<T>(
    home: &Path,
    default_mode: OnboardingMode,
    f: impl FnOnce(&mut OnboardingState) -> Result<T, String>,
) -> Result<(OnboardingState, T), String> {
    let path = state_path(home);
    let mut outcome = None;
    duduclaw_core::with_file_lock(&path, || {
        outcome = Some((|| {
            let mut state = load_state(home)?.unwrap_or_else(|| OnboardingState::fresh(default_mode));
            let val = f(&mut state)?;
            state.updated_at = chrono::Utc::now().to_rfc3339();
            validate_state(&state)?;
            let bytes = serde_json::to_vec_pretty(&state)
                .map_err(|_| "無法序列化 Google 設定進度。".to_string())?;
            if bytes.len() as u64 > MAX_STATE_BYTES {
                return Err("Google 設定進度超過容量上限。".into());
            }
            duduclaw_agent::mcp_template::write_mcp_config_atomic(&path, &bytes)
                .map_err(|_| "無法寫入 Google 設定進度檔案。".to_string())?;
            Ok((state, val))
        })());
        Ok(())
    })
    .map_err(|_| "無法鎖定 Google 設定進度檔案。".to_string())?;
    outcome.unwrap_or_else(|| Err("無法更新 Google 設定進度。".into()))
}

/// Reset onboarding state to a fresh session without touching stored OAuth
/// client credentials or connected tokens.
pub fn reset_state(home: &Path, default_mode: OnboardingMode) -> Result<OnboardingState, String> {
    let fresh = OnboardingState::fresh(default_mode);
    save_state(home, &fresh)?;
    Ok(fresh)
}

/// Called after a real OAuth callback succeeds to advance an in-progress
/// onboarding session from `connect` to `done` without ever fabricating
/// connection truth on its own.
pub fn mark_connected_if_waiting(home: &Path) {
    let Ok(Some(current)) = load_state(home) else {
        return;
    };
    if current.step != OnboardingStep::Connect {
        return;
    }
    let _ = update_state_locked(home, current.mode, |s| {
        if s.step == OnboardingStep::Connect {
            s.step = OnboardingStep::Done;
            s.awaiting_human_action = None;
            s.auto_handoff_triggered_at = None;
            s.step_failures.remove(OnboardingStep::Connect.as_str());
            s.last_diagnostic_code = None;
        }
        Ok(())
    });
}
