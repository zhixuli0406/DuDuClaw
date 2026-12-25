//! Admin-authenticated REST JSON endpoints for Google onboarding and secure
//! `client_secret_*.json` import.
//!
//! Every route delegates directly to `MethodHandler::handle` so local WebSocket
//! Dashboard clients and remote Enterprise Desktop clients share one single
//! authorization pipeline and JSON contract.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::protocol::WsFrame;
use crate::server::AppState;

/// Max JSON request body for onboarding endpoints (allows 64 KiB JSON or its
/// base64-encoded form plus envelope overhead).
const MAX_IMPORT_BODY_BYTES: usize = 128 * 1024;
const MAX_CONTROL_BODY_BYTES: usize = 16 * 1024;

pub(crate) fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/google/onboarding/inspect", get(handle_inspect))
        .route(
            "/api/google/onboarding/update",
            post(handle_update).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/reset",
            post(handle_reset).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/import-json",
            post(handle_import_json).layer(DefaultBodyLimit::max(MAX_IMPORT_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/connect-start",
            post(handle_connect_start).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/accounts",
            get(handle_accounts_list),
        )
        .route(
            "/api/google/onboarding/accounts/connect-start",
            post(handle_accounts_connect_start).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/accounts/set-default",
            post(handle_accounts_set_default).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/accounts/bind-agent",
            post(handle_accounts_bind_agent).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/google/onboarding/accounts/remove",
            post(handle_accounts_remove).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .with_state(state)
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

fn frame_to_http(frame: WsFrame) -> Response {
    match frame {
        WsFrame::Response {
            ok: true,
            payload: Some(payload),
            ..
        } => no_store((StatusCode::OK, Json(payload)).into_response()),
        WsFrame::Response {
            ok: true,
            payload: None,
            ..
        } => no_store((StatusCode::OK, Json(json!({ "ok": true }))).into_response()),
        WsFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => {
            let code = err.get("code").and_then(Value::as_str).unwrap_or("");
            let status = match code {
                "admin_required"
                | "dashboard_session_required"
                | "enterprise_edition_required"
                | "personal_edition_only" => StatusCode::FORBIDDEN,
                "revoke_uncertain_locked"
                | "grant_fence_blocked"
                | "onboarding_state_corrupt" => StatusCode::CONFLICT,
                "file_too_large" => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::BAD_REQUEST,
            };
            no_store((status, Json(json!({ "ok": false, "error": err }))).into_response())
        }
        _ => no_store(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "ok": false,
                    "error": { "code": "internal_error", "message": "無法處理 Google 設定請求。" }
                })),
            )
                .into_response(),
        ),
    }
}

async fn dispatch_admin(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    params: Value,
) -> Response {
    let ctx = match crate::server::authorize_google_onboarding_admin(state, headers) {
        Ok(ctx) => ctx,
        Err(resp) => return no_store(resp),
    };
    let frame = state.handler.handle(method, params, &ctx).await;
    frame_to_http(frame)
}

async fn handle_inspect(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    dispatch_admin(&state, &headers, "google.onboarding.inspect", json!({})).await
}

async fn handle_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    dispatch_admin(&state, &headers, "google.onboarding.update", body).await
}

async fn handle_reset(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let params = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    dispatch_admin(&state, &headers, "google.onboarding.reset", params).await
}

async fn handle_import_json(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    dispatch_admin(&state, &headers, "google.client.import_json", body).await
}

async fn handle_connect_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let params = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    dispatch_admin(&state, &headers, "google.onboarding.connect_start", params).await
}

async fn handle_accounts_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    dispatch_admin(&state, &headers, "google.personal_accounts.list", json!({})).await
}

async fn handle_accounts_connect_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    dispatch_admin(
        &state,
        &headers,
        "google.personal_accounts.connect_start",
        body,
    )
    .await
}

async fn handle_accounts_set_default(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    dispatch_admin(
        &state,
        &headers,
        "google.personal_accounts.set_default",
        body,
    )
    .await
}

async fn handle_accounts_bind_agent(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    dispatch_admin(
        &state,
        &headers,
        "google.personal_accounts.bind_agent",
        body,
    )
    .await
}

async fn handle_accounts_remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    dispatch_admin(&state, &headers, "google.personal_accounts.remove", body).await
}
