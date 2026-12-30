//! Gateway-owned RPC handlers for Google onboarding state machine, Zero-Exposure
//! `client_secret_*.json` import, and Personal multi-account compatibility.
//!
//! All methods in `google.onboarding.*`, `google.client.*`, and
//! `google.personal_accounts.*` are reserved before extension dispatch so
//! secret-bearing uploads never reach plugins, and unknown members fail closed.

use super::*;
use crate::google_onboarding::{self, OnboardingUpdatePatch, client_import, personal_accounts};
use serde::Deserialize;
use zeroize::Zeroize;

/// Whether `method` belongs to the gateway-owned Google onboarding / client
/// import / Personal multi-account namespaces.
pub(super) fn owns(method: &str) -> bool {
    let mut parts = method.split('.');
    matches!(
        (parts.next(), parts.next()),
        (
            Some("google"),
            Some("onboarding" | "client" | "personal_accounts")
        )
    )
}

fn coded_error(code: &str, message: &str) -> WsFrame {
    WsFrame::Response {
        id: String::new(),
        ok: false,
        payload: None,
        error: Some(json!({ "code": code, "message": message })),
    }
}

fn import_error_frame(err: client_import::ImportError) -> WsFrame {
    WsFrame::Response {
        id: String::new(),
        ok: false,
        payload: None,
        error: Some(json!({
            "code": err.code,
            "message": err.message,
            "missing_required_uris": err.missing_required_uris,
            "missing_recommended_uris": err.missing_recommended_uris,
            "found_uris": err.found_uris,
        })),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetRequest {
    #[serde(default = "default_true")]
    preserve_client: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportJsonRequest {
    #[serde(default)]
    json_content: Option<String>,
    #[serde(default)]
    json_base64: Option<String>,
    #[serde(default = "default_true")]
    allow_installed: bool,
}

impl Drop for ImportJsonRequest {
    fn drop(&mut self) {
        if let Some(content) = self.json_content.as_mut() {
            content.zeroize();
        }
        if let Some(b64) = self.json_base64.as_mut() {
            b64.zeroize();
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HomeConnectStartRequest {
    #[serde(default)]
    acknowledge_google_data: bool,
    #[serde(default)]
    login_hint: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalConnectStartRequest {
    #[serde(default)]
    acknowledge_google_data: bool,
    #[serde(default)]
    login_hint: Option<String>,
    #[serde(default)]
    make_default: bool,
    #[serde(default)]
    bind_agent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetDefaultRequest {
    account_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindAgentRequest {
    agent_id: String,
    #[serde(default)]
    account_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveAccountRequest {
    account_id: String,
    #[serde(default)]
    confirm: bool,
}

impl MethodHandler {
    pub(crate) async fn handle_google_onboarding_rpc(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
    ) -> WsFrame {
        if ctx.role != UserRole::Admin || ctx.must_change_password {
            return coded_error("admin_required", "請以管理員帳號登入後再設定 Google 連線。");
        }
        if ctx.member_key_id.is_some() {
            return coded_error(
                "dashboard_session_required",
                "請從控制台登入後再設定 Google 連線，不可使用 API 金鑰。",
            );
        }

        // Recheck live Admin status when users.db is attached (fail closed on demotion).
        if let Some(db) = self.user_db.read().await.clone() {
            let live_ok = super::user_invites_rpc::live_admin(&db, ctx)
                || (ctx.user_id == "system" && db.list_users().is_ok_and(|u| u.is_empty()));
            if !live_ok {
                return coded_error("admin_required", "請以管理員帳號登入後再設定 Google 連線。");
            }
        }

        let is_personal = self.resolve_edition_profile().await.is_personal();
        let home = self.home_dir.clone();

        match method {
            "google.onboarding.inspect" => {
                if !params.is_null() && params != json!({}) {
                    if serde_json::from_value::<Empty>(params).is_err() {
                        return coded_error("invalid_params", "不支援的查詢參數。");
                    }
                }
                match google_onboarding::inspect(&home, is_personal) {
                    Ok(snapshot) => WsFrame::ok_response("", json!(snapshot)),
                    Err(msg) => coded_error("onboarding_inspect_failed", &msg),
                }
            }
            "google.onboarding.update" => {
                let patch: OnboardingUpdatePatch = match serde_json::from_value(params) {
                    Ok(p) => p,
                    Err(_) => return coded_error("invalid_params", "更新參數格式不正確。"),
                };
                match google_onboarding::apply_update(&home, is_personal, patch) {
                    Ok(snapshot) => WsFrame::ok_response("", json!(snapshot)),
                    Err(msg) => coded_error("onboarding_update_failed", &msg),
                }
            }
            "google.onboarding.reset" => {
                let req: ResetRequest = if params.is_null() || params == json!({}) {
                    ResetRequest {
                        preserve_client: true,
                    }
                } else {
                    match serde_json::from_value(params) {
                        Ok(r) => r,
                        Err(_) => return coded_error("invalid_params", "重設參數格式不正確。"),
                    }
                };
                if !req.preserve_client {
                    return coded_error(
                        "preserve_client_required",
                        "重設精靈進度不會刪除已保存的 OAuth 憑證；若需移除請使用獨立移除操作。",
                    );
                }
                let default_mode = google_onboarding::default_mode_for_edition(is_personal);
                if let Err(msg) = google_onboarding::state::reset_state(&home, default_mode) {
                    return coded_error("onboarding_reset_failed", &msg);
                }
                match google_onboarding::inspect(&home, is_personal) {
                    Ok(snapshot) => WsFrame::ok_response("", json!(snapshot)),
                    Err(msg) => coded_error("onboarding_inspect_failed", &msg),
                }
            }
            "google.onboarding.connect_start" => {
                let req: HomeConnectStartRequest = if params.is_null() || params == json!({}) {
                    HomeConnectStartRequest {
                        acknowledge_google_data: false,
                        login_hint: None,
                    }
                } else {
                    match serde_json::from_value(params) {
                        Ok(r) => r,
                        Err(_) => return coded_error("invalid_params", "連線參數格式不正確。"),
                    }
                };
                if !req.acknowledge_google_data {
                    return coded_error(
                        "google_data_consent_required",
                        "請先閱讀並確認 Google 資料的存取、分享、保存與刪除說明。",
                    );
                }
                let normalized_hint = match req
                    .login_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(raw) => match duduclaw_core::google_identity::normalize_email(raw) {
                        Ok(email) => Some(email),
                        Err(msg) => return coded_error("invalid_params", &msg),
                    },
                    None => None,
                };
                if crate::google_personal::grants::check_metadata_barrier(&home).is_err() {
                    return coded_error(
                        "revoke_uncertain_locked",
                        crate::google_personal::grants::UNCERTAIN,
                    );
                }
                let redirect_uri = match crate::mcp_oauth::try_redirect_uri(&home) {
                    Ok(uri) => uri,
                    Err(err) => return coded_error("invalid_public_url", &err.to_string()),
                };
                let input = match crate::mcp_oauth::home_lifecycle::GoogleHomeStartInput::new(
                    None,
                    None,
                    &ctx.user_id,
                ) {
                    Ok(input) => input,
                    Err(_) => {
                        return coded_error(
                            "home_connect_failed",
                            "Google 連結未完成，請重新從控制台開始。",
                        );
                    }
                };
                let captured =
                    match crate::mcp_oauth::home_lifecycle::capture_google_home_start(&home, input)
                    {
                        Ok(plan) => plan,
                        Err(_) => {
                            return coded_error(
                                "home_connect_failed",
                                "尚未匯入有效的 Google OAuth 應用程式金鑰或連線狀態受阻，請確認後重試。",
                            );
                        }
                    };
                let started = match crate::mcp_oauth::home_lifecycle::begin_google_home_authorization(
                    &home, captured,
                )
                .await
                {
                    Ok(started) => started,
                    Err(_) => {
                        return coded_error(
                            "home_connect_failed",
                            "Google 連結未完成，請重新從控制台開始。",
                        );
                    }
                };
                let (mut auth_url, state) = match crate::mcp_oauth::insert_google_start(
                    &home,
                    started,
                    &self.mcp_oauth_pending,
                )
                .await
                {
                    Ok(parts) => parts,
                    Err(_) => {
                        return coded_error(
                            "home_connect_failed",
                            "Google 連結未完成，請重新從控制台開始。",
                        );
                    }
                };
                if let Some(hint) = &normalized_hint {
                    if let Ok(mut parsed) = url::Url::parse(&auth_url) {
                        parsed.query_pairs_mut().append_pair("login_hint", hint);
                        auth_url = parsed.into();
                    }
                }
                WsFrame::ok_response(
                    "",
                    json!({
                        "authorization_url": auth_url,
                        "auth_url": auth_url,
                        "state": state,
                        "redirect_uri": redirect_uri,
                        "reusing_existing_app": true,
                        "flow": "home_oauth",
                        "edition": if is_personal { "personal" } else { "enterprise" },
                    }),
                )
            }
            "google.client.import_json" => {
                let req: ImportJsonRequest = match serde_json::from_value(params) {
                    Ok(r) => r,
                    Err(_) => {
                        return coded_error(
                            "invalid_params",
                            "匯入參數格式不正確，請提供 json_content 或 json_base64。",
                        );
                    }
                };
                let raw = match client_import::decode_raw_input(
                    req.json_content.as_deref(),
                    req.json_base64.as_deref(),
                ) {
                    Ok(bytes) => bytes,
                    Err(err) => return import_error_frame(err),
                };
                let outcome = match client_import::import_google_client_json(
                    &home,
                    &raw,
                    is_personal,
                    req.allow_installed,
                    &ctx.user_id,
                    &ctx.email,
                )
                .await
                {
                    Ok(o) => o,
                    Err(err) => return import_error_frame(err),
                };
                let snapshot = match google_onboarding::inspect(&home, is_personal) {
                    Ok(s) => s,
                    Err(msg) => {
                        tracing::warn!(
                            actor = %ctx.user_id,
                            error = %msg,
                            "Google OAuth client JSON was stored, but subsequent onboarding inspect failed"
                        );
                        return coded_error(
                            "onboarding_inspect_failed",
                            "OAuth 用戶端憑證已加密儲存，但讀取精靈進度失敗；請先重設精靈進度後再檢視。",
                        );
                    }
                };
                // Decoupled verification: importing client JSON never fabricates
                // a connected account; next_step stays `connect` until a real
                // OAuth callback completes.
                let connected = snapshot.connection_status.connected;
                let next_step = if connected { "done" } else { "connect" };
                WsFrame::ok_response(
                    "",
                    json!({
                        "client_imported": outcome.client_imported,
                        "client_type": outcome.client_type,
                        "client_id": outcome.client_id,
                        "client_secret_masked": outcome.client_secret_masked,
                        "project_id": outcome.project_id,
                        "registered_redirect_uris": outcome.registered_redirect_uris,
                        "missing_recommended_uris": outcome.missing_recommended_uris,
                        "warnings": outcome.warnings,
                        "connected": connected,
                        "connected_accounts": snapshot.connection_status.connected_accounts,
                        "next_step": next_step,
                        "onboarding": snapshot,
                    }),
                )
            }
            "google.personal_accounts.list" => {
                if !params.is_null() && params != json!({}) {
                    if serde_json::from_value::<Empty>(params).is_err() {
                        return coded_error("invalid_params", "不支援的查詢參數。");
                    }
                }
                match personal_accounts::list_view(&home, is_personal) {
                    Ok(view) => WsFrame::ok_response("", json!(view)),
                    Err(msg) => coded_error("personal_accounts_unavailable", &msg),
                }
            }
            "google.personal_accounts.connect_start" => {
                if !is_personal {
                    return coded_error(
                        "personal_edition_only",
                        "企業版同仁個人連線請使用「我的連線（me.google.*）」流程。",
                    );
                }
                let req: PersonalConnectStartRequest = match serde_json::from_value(params) {
                    Ok(r) => r,
                    Err(_) => return coded_error("invalid_params", "連線參數格式不正確。"),
                };
                match personal_accounts::start_connect(
                    &home,
                    &ctx.user_id,
                    req.acknowledge_google_data,
                    req.login_hint.as_deref(),
                    req.make_default,
                    req.bind_agent_id.as_deref(),
                )
                .await
                {
                    Ok(payload) => WsFrame::ok_response("", payload),
                    Err(msg) => coded_error("personal_connect_failed", &msg),
                }
            }
            "google.personal_accounts.set_default" => {
                if !is_personal {
                    return coded_error(
                        "personal_edition_only",
                        "此操作僅適用於個人版多帳號管理。",
                    );
                }
                let req: SetDefaultRequest = match serde_json::from_value(params) {
                    Ok(r) => r,
                    Err(_) => return coded_error("invalid_params", "請指定要設為預設的帳號。"),
                };
                if let Err(msg) = personal_accounts::set_default(&home, &req.account_id) {
                    return coded_error("personal_accounts_update_failed", &msg);
                }
                match personal_accounts::list_view(&home, is_personal) {
                    Ok(view) => WsFrame::ok_response("", json!(view)),
                    Err(msg) => coded_error("personal_accounts_unavailable", &msg),
                }
            }
            "google.personal_accounts.bind_agent" => {
                if !is_personal {
                    return coded_error(
                        "personal_edition_only",
                        "此操作僅適用於個人版多帳號管理。",
                    );
                }
                let req: BindAgentRequest = match serde_json::from_value(params) {
                    Ok(r) => r,
                    Err(_) => return coded_error("invalid_params", "員工綁定參數格式不正確。"),
                };
                if let Err(msg) = personal_accounts::bind_agent(
                    &home,
                    &req.agent_id,
                    req.account_id.as_deref(),
                ) {
                    return coded_error("personal_accounts_update_failed", &msg);
                }
                match personal_accounts::list_view(&home, is_personal) {
                    Ok(view) => WsFrame::ok_response("", json!(view)),
                    Err(msg) => coded_error("personal_accounts_unavailable", &msg),
                }
            }
            "google.personal_accounts.remove" => {
                if !is_personal {
                    return coded_error(
                        "personal_edition_only",
                        "此操作僅適用於個人版多帳號管理。",
                    );
                }
                let req: RemoveAccountRequest = match serde_json::from_value(params) {
                    Ok(r) => r,
                    Err(_) => return coded_error("invalid_params", "移除帳號參數格式不正確。"),
                };
                if let Err(msg) =
                    personal_accounts::remove_account(&home, &req.account_id, req.confirm)
                {
                    return coded_error("personal_accounts_remove_failed", &msg);
                }
                match personal_accounts::list_view(&home, is_personal) {
                    Ok(view) => WsFrame::ok_response("", json!(view)),
                    Err(msg) => coded_error("personal_accounts_unavailable", &msg),
                }
            }
            _ => coded_error("unknown_method", "不支援的 Google 設定操作。"),
        }
    }
}
