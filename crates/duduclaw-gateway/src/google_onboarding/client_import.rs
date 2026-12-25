//! Zero-Exposure parser, validator, and encrypted importer for Google Cloud
//! OAuth client JSON (`client_secret_*.json`).
//!
//! Security invariants:
//! - Hard size cap (64 KiB) enforced before JSON parsing.
//! - Rejects service-account JSON explicitly and guides to delegation path.
//! - Supports both `web` and `installed` Google OAuth client sections with
//!   edition-aware fail-closed validation (`installed` is refused in Enterprise
//!   or whenever a non-loopback `public_url` is active).
//! - Pins `auth_uri` and `token_uri` to fixed official Google HTTPS endpoints.
//! - Wraps `client_secret` in `Zeroizing<String>`; never logs, echoes, or
//!   embeds secret bytes in error messages.
//! - Refuses import when the uncertain-revoke safety lock exists.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use zeroize::Zeroizing;

use super::redirect_uris::{self, RedirectUriPlan};
use super::state::{self, ImportedClientType, OnboardingMode, OnboardingStep};

/// Maximum raw size of an uploaded `client_secret_*.json` file (64 KiB).
pub const MAX_CLIENT_JSON_BYTES: usize = 64 * 1024;

const CANONICAL_GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const LEGACY_GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/auth";
const CANONICAL_GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_CLIENT_ID_SUFFIX: &str = ".apps.googleusercontent.com";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportWarning {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_required_uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_recommended_uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found_uris: Vec<String>,
}

impl ImportError {
    pub fn simple(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            missing_required_uris: Vec::new(),
            missing_recommended_uris: Vec::new(),
            found_uris: Vec::new(),
        }
    }
}

/// Validated, in-memory parsed Google OAuth client payload. Intentionally has
/// NO `Debug` or `Serialize` impl so `client_secret` can never be printed.
pub struct ValidatedClientJson {
    pub client_type: ImportedClientType,
    pub client_id: String,
    client_secret: Zeroizing<String>,
    pub project_id: Option<String>,
    pub auth_url: String,
    pub token_url: String,
    pub registered_redirect_uris: Vec<String>,
    pub missing_recommended_uris: Vec<String>,
    pub warnings: Vec<ImportWarning>,
}

impl ValidatedClientJson {
    pub fn secret_masked(&self) -> String {
        crate::mcp_oauth::mask_secret_tail(&self.client_secret)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportOutcome {
    pub client_imported: bool,
    pub client_type: ImportedClientType,
    pub client_id: String,
    pub client_secret_masked: String,
    pub project_id: Option<String>,
    pub registered_redirect_uris: Vec<String>,
    pub missing_recommended_uris: Vec<String>,
    pub warnings: Vec<ImportWarning>,
}

/// Decode either plain UTF-8 JSON text or base64-encoded JSON bytes with strict
/// pre-decode and post-decode size caps.
pub fn decode_raw_input(
    json_content: Option<&str>,
    json_base64: Option<&str>,
) -> Result<Zeroizing<Vec<u8>>, ImportError> {
    match (json_content, json_base64) {
        (Some(_), Some(_)) => Err(ImportError::simple(
            "ambiguous_input",
            "請擇一提供 json_content 或 json_base64，不可同時傳送。",
        )),
        (None, None) => Err(ImportError::simple(
            "missing_input",
            "請選擇或拖放從 Google Cloud 下載的 client_secret_*.json 檔案。",
        )),
        (Some(text), None) => {
            if text.is_empty() {
                return Err(ImportError::simple(
                    "empty_file",
                    "匯入的 JSON 檔案是空的。",
                ));
            }
            if text.len() > MAX_CLIENT_JSON_BYTES {
                return Err(ImportError::simple(
                    "file_too_large",
                    "匯入的 JSON 檔案超過 64 KB 上限，請確認檔案是否正確。",
                ));
            }
            Ok(Zeroizing::new(text.as_bytes().to_vec()))
        }
        (None, Some(b64)) => {
            // Base64 expands 3 bytes to 4; bound encoded length before allocating.
            let max_b64 = (MAX_CLIENT_JSON_BYTES / 3 + 2) * 4 + 64;
            if b64.is_empty() {
                return Err(ImportError::simple(
                    "empty_file",
                    "匯入的 JSON 檔案是空的。",
                ));
            }
            if b64.len() > max_b64 {
                return Err(ImportError::simple(
                    "file_too_large",
                    "匯入的 JSON 檔案超過 64 KB 上限，請確認檔案是否正確。",
                ));
            }
            let cleaned = Zeroizing::new(
                b64.chars()
                    .filter(|c| !c.is_ascii_whitespace())
                    .collect::<String>(),
            );
            let decoded = Zeroizing::new(
                base64::engine::general_purpose::STANDARD
                    .decode(cleaned.as_bytes())
                    .map_err(|_| {
                        ImportError::simple("invalid_base64", "匯入檔案的編碼格式不正確。")
                    })?,
            );
            if decoded.is_empty() {
                return Err(ImportError::simple(
                    "empty_file",
                    "匯入的 JSON 檔案是空的。",
                ));
            }
            if decoded.len() > MAX_CLIENT_JSON_BYTES {
                return Err(ImportError::simple(
                    "file_too_large",
                    "匯入的 JSON 檔案超過 64 KB 上限，請確認檔案是否正確。",
                ));
            }
            Ok(decoded)
        }
    }
}

/// Strictly validate raw `client_secret_*.json` bytes against the active
/// installation's `RedirectUriPlan`. Pure function (zero I/O, zero secret echo).
pub fn validate_imported_google_client_json(
    raw: &[u8],
    plan: &RedirectUriPlan,
    is_personal: bool,
    allow_installed: bool,
) -> Result<ValidatedClientJson, ImportError> {
    if raw.is_empty() {
        return Err(ImportError::simple("empty_file", "匯入的 JSON 檔案是空的。"));
    }
    if raw.len() > MAX_CLIENT_JSON_BYTES {
        return Err(ImportError::simple(
            "file_too_large",
            "匯入的 JSON 檔案超過 64 KB 上限，請確認檔案是否正確。",
        ));
    }
    if let Some(err) = &plan.public_url_error {
        return Err(ImportError::simple(
            "invalid_public_url",
            format!("目前的對外網址設定無效，無法驗證回呼網址：{err}"),
        ));
    }
    let text = std::str::from_utf8(raw).map_err(|_| {
        ImportError::simple("invalid_utf8", "匯入檔案不是有效的 UTF-8 JSON 文字。")
    })?;
    let root: Value = serde_json::from_str(text).map_err(|_| {
        ImportError::simple(
            "invalid_json",
            "無法解析 JSON 檔案，請確認是否為 Google Cloud 下載的 OAuth 用戶端檔案。",
        )
    })?;
    let Some(root_obj) = root.as_object() else {
        return Err(ImportError::simple(
            "invalid_structure",
            "JSON 根節點必須是物件格式。",
        ));
    };
    if root_obj.get("type").and_then(Value::as_str) == Some("service_account") {
        return Err(ImportError::simple(
            "service_account_json",
            "這是服務帳號（Service Account）金鑰檔，請改到「服務帳號委派」路徑匯入，或下載 OAuth 用戶端 JSON。",
        ));
    }
    if root_obj.len() != 1 {
        return Err(ImportError::simple(
            "invalid_structure",
            "Google OAuth 用戶端 JSON 必須只包含單一 \"web\" 或 \"installed\" 區段。",
        ));
    }

    let (client_type, section) = if let Some(web) = root_obj.get("web").and_then(Value::as_object) {
        (ImportedClientType::Web, web)
    } else if let Some(installed) = root_obj.get("installed").and_then(Value::as_object) {
        (ImportedClientType::Installed, installed)
    } else {
        return Err(ImportError::simple(
            "unsupported_client_section",
            "找不到有效的 \"web\" 或 \"installed\" OAuth 用戶端設定區段。",
        ));
    };

    let client_id = extract_bounded_string(section, "client_id", 1024, false)?.to_string();
    if client_id.len() <= GOOGLE_CLIENT_ID_SUFFIX.len()
        || client_id.chars().any(char::is_whitespace)
        || !client_id.ends_with(GOOGLE_CLIENT_ID_SUFFIX)
    {
        return Err(ImportError::simple(
            "invalid_client_id",
            "client_id 格式不正確（必須以 .apps.googleusercontent.com 結尾且不含空白）。",
        ));
    }

    let client_secret = Zeroizing::new(
        extract_bounded_string(section, "client_secret", 1024, false)?.to_string(),
    );
    if client_secret.trim().is_empty() {
        return Err(ImportError::simple(
            "missing_client_secret",
            "JSON 中缺少有效的 client_secret；請確認下載的是含密鑰的 OAuth 用戶端檔案。",
        ));
    }
    if client_secret.chars().any(char::is_whitespace) {
        return Err(ImportError::simple(
            "invalid_client_secret",
            "client_secret 不可包含空白字元；請確認下載的是完整的原始 OAuth 用戶端檔案。",
        ));
    }

    let auth_uri_raw = extract_bounded_string(section, "auth_uri", 1024, false)?;
    if auth_uri_raw != CANONICAL_GOOGLE_AUTH_URL && auth_uri_raw != LEGACY_GOOGLE_AUTH_URL {
        return Err(ImportError::simple(
            "invalid_auth_uri",
            "auth_uri 必須是官方 Google OAuth 授權端點（https://accounts.google.com/o/oauth2/auth 或 /v2/auth）。",
        ));
    }

    let token_uri_raw = extract_bounded_string(section, "token_uri", 1024, false)?;
    if token_uri_raw != CANONICAL_GOOGLE_TOKEN_URL {
        return Err(ImportError::simple(
            "invalid_token_uri",
            "token_uri 必須是官方 Google 權杖端點（https://oauth2.googleapis.com/token）。",
        ));
    }

    // Confirm the validated endpoints satisfy the canonical Google OAuth route policy.
    if !crate::google_oauth_policy::is_google_oauth_route(
        "google",
        "",
        CANONICAL_GOOGLE_AUTH_URL,
        CANONICAL_GOOGLE_TOKEN_URL,
        crate::google_workspace::REQUIRED_SCOPES.iter().copied(),
    ) {
        return Err(ImportError::simple(
            "policy_rejected",
            "Google OAuth 路由安全檢查未通過。",
        ));
    }

    let project_id = match section.get("project_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw_pid)) => {
            let trimmed = raw_pid.trim();
            if trimmed.is_empty() {
                None
            } else if state::is_valid_gcp_project_id(trimmed) {
                Some(trimmed.to_string())
            } else {
                return Err(ImportError::simple(
                    "invalid_project_id",
                    "JSON 內的 project_id 格式不符合 Google Cloud 規範。",
                ));
            }
        }
        Some(_) => {
            return Err(ImportError::simple(
                "invalid_project_id",
                "JSON 內的 project_id 必須是字串。",
            ));
        }
    };

    let registered_redirect_uris = extract_redirect_uris(section)?;
    let mut warnings = Vec::new();
    let missing_recommended_uris;

    match client_type {
        ImportedClientType::Web => {
            let coverage = redirect_uris::check_web_coverage(plan, &registered_redirect_uris);
            if !coverage.complete_required {
                return Err(ImportError {
                    code: "missing_redirect_uris".to_string(),
                    message: "這個 Google Web 用戶端尚未登記全部必要的回呼網址（Redirect URIs），請在 Google Cloud 補齊後再匯入。".to_string(),
                    missing_required_uris: coverage.missing_required,
                    missing_recommended_uris: coverage.missing_recommended,
                    found_uris: registered_redirect_uris,
                });
            }
            missing_recommended_uris = coverage.missing_recommended;
            if !missing_recommended_uris.is_empty() {
                warnings.push(ImportWarning {
                    code: "missing_optional_callback_uris".to_string(),
                    message: "已滿足目前必要回呼網址；建議一併補齊其餘企業回呼網址，日後開啟個人連線或公司登入時無需再回 GCP 修改。".to_string(),
                });
            }
        }
        ImportedClientType::Installed => {
            let local_loopback_only = is_personal
                && !plan.using_public_url
                && plan
                    .base_url
                    .as_deref()
                    .is_some_and(redirect_uris::is_loopback_base_url);
            if !local_loopback_only || !allow_installed {
                return Err(ImportError {
                    code: "installed_client_requires_web".to_string(),
                    message: "企業版或設定了對外網址的環境必須使用 Google「網路應用程式（Web application）」OAuth 用戶端，不能使用桌面應用程式（installed）格式。".to_string(),
                    missing_required_uris: plan.required.clone(),
                    missing_recommended_uris: Vec::new(),
                    found_uris: registered_redirect_uris,
                });
            }
            if !redirect_uris::installed_covers_loopback(plan, &registered_redirect_uris) {
                return Err(ImportError {
                    code: "missing_redirect_uris".to_string(),
                    message: "這個桌面型（installed）用戶端 JSON 缺少本機 loopback 回呼網址（http://localhost）。".to_string(),
                    missing_required_uris: plan.required.clone(),
                    missing_recommended_uris: Vec::new(),
                    found_uris: registered_redirect_uris,
                });
            }
            missing_recommended_uris = plan
                .all
                .iter()
                .filter(|entry| !entry.required_now)
                .map(|entry| entry.uri.clone())
                .collect();
            warnings.push(ImportWarning {
                code: "installed_client_local_only".to_string(),
                message: "已匯入本機桌面應用程式（installed）格式，適用於個人本機環境；若未來改用遠端網址或企業版，建議改建 Web application 用戶端。".to_string(),
            });
        }
    }

    Ok(ValidatedClientJson {
        client_type,
        client_id,
        client_secret,
        project_id,
        auth_url: CANONICAL_GOOGLE_AUTH_URL.to_string(),
        token_url: CANONICAL_GOOGLE_TOKEN_URL.to_string(),
        registered_redirect_uris,
        missing_recommended_uris,
        warnings,
    })
}

fn extract_bounded_string<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
    max_len: usize,
    allow_empty: bool,
) -> Result<&'a str, ImportError> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err(ImportError::simple(
            "missing_required_field",
            format!("JSON 缺少必要欄位：{key}。"),
        ));
    };
    if val.len() > max_len || val.chars().any(char::is_control) {
        return Err(ImportError::simple(
            "invalid_field_format",
            format!("欄位 {key} 長度超限或包含無效控制字元。"),
        ));
    }
    if !allow_empty && val.trim().is_empty() {
        return Err(ImportError::simple(
            "missing_required_field",
            format!("欄位 {key} 不可為空白。"),
        ));
    }
    Ok(val)
}

fn extract_redirect_uris(
    section: &serde_json::Map<String, Value>,
) -> Result<Vec<String>, ImportError> {
    let Some(arr) = section.get("redirect_uris").and_then(Value::as_array) else {
        return Err(ImportError::simple(
            "missing_redirect_uris",
            "JSON 缺少 redirect_uris 陣列，請確認是否已於 Google Cloud 登記回呼網址。",
        ));
    };
    if arr.is_empty() || arr.len() > 32 {
        return Err(ImportError::simple(
            "invalid_redirect_uris",
            "redirect_uris 數量必須介於 1 至 32 筆之間。",
        ));
    }
    let mut uris = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(raw) = item.as_str() else {
            return Err(ImportError::simple(
                "invalid_redirect_uris",
                "redirect_uris 陣列內每一筆都必須是有效網址字串。",
            ));
        };
        if raw.is_empty() || raw.len() > 2048 || raw.chars().any(char::is_control) {
            return Err(ImportError::simple(
                "invalid_redirect_uris",
                "redirect_uris 包含無效字元或長度超限的網址。",
            ));
        }
        let parsed = url::Url::parse(raw).map_err(|_| {
            ImportError::simple("invalid_redirect_uris", "redirect_uris 包含無法解析的網址。")
        })?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ImportError::simple(
                "invalid_redirect_uris",
                "redirect_uris 僅允許標準 http/https 網址且不可含帳密、查詢參數或片段。",
            ));
        }
        if !uris.iter().any(|existing| existing == raw) {
            uris.push(raw.to_string());
        }
    }
    Ok(uris)
}

/// Validate and atomically persist an uploaded `client_secret_*.json` into the
/// encrypted `mcp-oauth-configs.json` store under the global Google grant lease.
///
/// Updates `<home>/google-onboarding-state.json` to step `connect` (NEVER
/// `done`) and emits a masked audit log entry with zero secret exposure.
pub async fn import_google_client_json(
    home: &Path,
    raw: &[u8],
    is_personal: bool,
    allow_installed: bool,
    actor_user_id: &str,
    actor_email: &str,
) -> Result<ImportOutcome, ImportError> {
    // Fail-closed precheck before acquiring lease or touching config.
    if crate::google_personal::grants::check_metadata_barrier(home).is_err() {
        return Err(ImportError::simple(
            "revoke_uncertain_locked",
            crate::google_personal::grants::UNCERTAIN,
        ));
    }
    // Verify persisted onboarding state is readable before storing client
    // credentials so a corrupt state file never causes a partial-write import.
    if let Err(msg) = state::load_state(home) {
        return Err(ImportError::simple("onboarding_state_corrupt", msg));
    }
    let plan = redirect_uris::build_plan(home, is_personal);
    let validated = validate_imported_google_client_json(raw, &plan, is_personal, allow_installed)?;
    let primary_redirect = plan
        .all
        .iter()
        .find(|e| e.kind == redirect_uris::CallbackKind::Home)
        .map(|e| e.uri.clone())
        .ok_or_else(|| {
            ImportError::simple("invalid_public_url", "無法計算主要 Google OAuth 回呼網址。")
        })?;

    let scopes: Vec<String> = crate::google_workspace::requested_scopes(home)
        .into_iter()
        .map(str::to_string)
        .collect();

    // Acquire the home-wide Google grant lease so import cannot race a revoke
    // or another OAuth publication.
    let _lease = crate::google_personal::grants::acquire(home)
        .await
        .map_err(|msg| ImportError::simple("grant_fence_blocked", msg))?;

    let client_config = crate::mcp_oauth::McpOAuthClientConfig {
        provider_id: "google".to_string(),
        client_id: validated.client_id.clone(),
        client_secret: validated.client_secret.to_string(),
        auth_url: validated.auth_url.clone(),
        token_url: validated.token_url.clone(),
        scopes,
        redirect_uri: primary_redirect,
    };

    // Upsert via existing `home_clients` fenced publication (enc:v1: encrypted).
    crate::mcp_oauth::upsert_client_config(home, client_config).map_err(|_| {
        ImportError::simple(
            "client_store_failed",
            "無法加密保存 Google OAuth 用戶端設定，請確認主機金鑰與磁碟權限。",
        )
    })?;

    let secret_masked = validated.secret_masked();
    let default_mode = if is_personal {
        OnboardingMode::Assist
    } else {
        OnboardingMode::External
    };

    // Persist non-secret onboarding progress; always land on `connect` (decoupled).
    let mut warnings = validated.warnings.clone();
    if let Err(err) = state::update_state_locked(home, default_mode, |s| {
        s.imported_client_type = Some(validated.client_type);
        s.imported_redirect_uris = validated.registered_redirect_uris.clone();
        if s.locked_project_id.is_none() {
            if let Some(pid) = &validated.project_id {
                s.locked_project_id = Some(pid.clone());
                s.project_id_locked_at = Some(chrono::Utc::now().to_rfc3339());
            }
        }
        s.step = OnboardingStep::Connect;
        s.awaiting_human_action = None;
        s.auto_handoff_triggered_at = None;
        s.step_failures.remove(OnboardingStep::Client.as_str());
        s.last_diagnostic_code = None;
        Ok(())
    }) {
        tracing::warn!(
            actor = %actor_user_id,
            error = %err,
            "Imported Google OAuth client JSON, but failed to persist onboarding state"
        );
        warnings.push(ImportWarning {
            code: "onboarding_state_persist_failed".to_string(),
            message: "OAuth 用戶端憑證已加密儲存，但無法更新精靈進度檔；請先重設精靈進度後繼續連線。"
                .to_string(),
        });
    }

    // Zero-Exposure audit trail: log only public client_id + masked tail.
    tracing::info!(
        actor = %actor_user_id,
        client_type = ?validated.client_type,
        client_id = %validated.client_id,
        secret_masked = %secret_masked,
        redirect_count = validated.registered_redirect_uris.len(),
        "Imported Google OAuth client JSON"
    );
    duduclaw_security::audit::log_config_changed(
        home,
        actor_email,
        "admin",
        &[format!(
            "google.client.import_json type={:?} client_id={} secret={}",
            validated.client_type, validated.client_id, secret_masked
        )],
    );

    Ok(ImportOutcome {
        client_imported: true,
        client_type: validated.client_type,
        client_id: validated.client_id.clone(),
        client_secret_masked: secret_masked,
        project_id: validated.project_id.clone(),
        registered_redirect_uris: validated.registered_redirect_uris.clone(),
        missing_recommended_uris: validated.missing_recommended_uris.clone(),
        warnings,
    })
}
