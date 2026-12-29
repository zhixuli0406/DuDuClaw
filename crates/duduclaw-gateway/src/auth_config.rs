//! Gateway configuration and helpers for RM-255 stateful API refresh sessions.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use duduclaw_auth::api_refresh::{
    ApiRefreshPolicy, ApiSessionTokens, DEFAULT_ACCESS_TTL_MINS, DEFAULT_REFRESH_GRACE_SECS,
    DEFAULT_REFRESH_IDLE_DAYS, DEFAULT_REFRESH_MAX_DAYS, LegacyStatelessRefreshMode,
    normalize_user_agent,
};
use duduclaw_auth::{AccessLevel, JwtConfig, User};
use tracing::warn;

/// Load `[auth]` session policy from `<home>/config.toml`, failing closed to
/// bounded defaults on missing, unreadable, or out-of-range fields.
pub(crate) fn load_from_home(home: &Path) -> ApiRefreshPolicy {
    let path = home.join("config.toml");
    let text = match crate::handlers::config_commit::read_regular_config(&path) {
        Ok(text) => text,
        Err(_) => return ApiRefreshPolicy::default(),
    };
    parse_from_toml(&text)
}

/// Parse `[auth]` RM-255 policy fields from a `config.toml` string.
pub(crate) fn parse_from_toml(text: &str) -> ApiRefreshPolicy {
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(error) => {
            warn!(%error, "config.toml invalid for [auth] policy; using safe defaults");
            return ApiRefreshPolicy::default();
        }
    };
    let Some(auth_val) = table.get("auth") else {
        return ApiRefreshPolicy::default();
    };
    let Some(auth) = auth_val.as_table() else {
        warn!("[auth] table in config.toml is not a table; using safe defaults");
        return ApiRefreshPolicy::default();
    };

    let read_u64 = |key: &str, default: u64| -> u64 {
        match auth.get(key) {
            None => default,
            Some(v) => match v.as_integer().and_then(|n| u64::try_from(n).ok()) {
                Some(n) => n,
                None => {
                    warn!(key, "invalid integer in [auth]; falling back to safe default");
                    default
                }
            },
        }
    };

    let legacy_mode = match auth.get("legacy_stateless_refresh_mode") {
        None => LegacyStatelessRefreshMode::Grace,
        Some(v) => match v.as_str() {
            Some("grace") => LegacyStatelessRefreshMode::Grace,
            Some("reject") => LegacyStatelessRefreshMode::Reject,
            _ => {
                warn!(
                    "invalid auth.legacy_stateless_refresh_mode; failing closed to reject"
                );
                LegacyStatelessRefreshMode::Reject
            }
        },
    };

    ApiRefreshPolicy {
        access_ttl_mins: read_u64("access_ttl_mins", DEFAULT_ACCESS_TTL_MINS),
        refresh_idle_days: read_u64("refresh_idle_days", DEFAULT_REFRESH_IDLE_DAYS),
        refresh_max_days: read_u64("refresh_max_days", DEFAULT_REFRESH_MAX_DAYS),
        refresh_grace_secs: read_u64("refresh_grace_secs", DEFAULT_REFRESH_GRACE_SECS),
        legacy_stateless_refresh_mode: legacy_mode,
    }
    .sanitize()
}

/// Mint a policy-bounded access JWT at `now`, or re-sign with an exact
/// `fixed_exp` on a grace-window cache miss (never extending access lifetime).
pub(crate) fn issue_access_with_policy(
    jwt: &JwtConfig,
    policy: &ApiRefreshPolicy,
    user: &User,
    access: &[(String, AccessLevel)],
    session: &str,
    now: i64,
    fixed_exp: Option<i64>,
) -> Result<(String, i64), String> {
    let now_u64 = u64::try_from(now).map_err(|_| "negative timestamp".to_string())?;
    let exp_u64 = match fixed_exp {
        Some(exp) => u64::try_from(exp).map_err(|_| "invalid grace expiry".to_string())?,
        None => now_u64
            .checked_add(policy.access_ttl_secs())
            .ok_or_else(|| "access expiry overflow".to_string())?,
    };
    let token = jwt.issue_access_token_with_bounds(user, access, Some(session), now_u64, exp_u64)?;
    let exp_i64 = i64::try_from(exp_u64).map_err(|_| "access expiry overflow".to_string())?;
    Ok((token, exp_i64))
}

/// Resolve client IP consistently with `login_throttle_ip` (RM-255 P2-R4).
pub(crate) fn trusted_client_ip(addr: SocketAddr, _headers: &HeaderMap) -> IpAddr {
    crate::server::login_throttle_ip(addr.ip())
}

/// Extract a normalized `User-Agent` label for session metadata.
pub(crate) fn user_agent_label(headers: &HeaderMap) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let normalized = normalize_user_agent(ua);
    if normalized.is_empty() {
        "Client".to_string()
    } else {
        normalized
    }
}

/// Optional header hint distinguishing upgraded v1.90 first-party clients from
/// unupgraded clients for `legacy_client_replay` audit classification (P2-I4).
/// Never relaxes revocation or fingerprint checks.
pub(crate) fn is_legacy_client_hint(headers: &HeaderMap) -> bool {
    headers
        .get("x-duduclaw-client")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
}

/// Build a JSON HTTP response with `Cache-Control: no-store`.
pub(crate) fn no_store_json(status: StatusCode, value: serde_json::Value) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Standard login / MFA session payload carrying the rotated `ddc_rt_` token
/// and family metadata alongside `user`.
pub(crate) fn session_payload(tokens: &ApiSessionTokens, user: &User) -> serde_json::Value {
    serde_json::json!({
        "access_token": tokens.access_token,
        "refresh_token": tokens.refresh_token,
        "session_id": tokens.session_id,
        "idle_expires_at": tokens.idle_expires_at,
        "absolute_expires_at": tokens.absolute_expires_at,
        "user": user,
    })
}

/// Standard refresh response payload carrying the rotated `ddc_rt_` token.
pub(crate) fn refresh_payload(tokens: &ApiSessionTokens) -> serde_json::Value {
    serde_json::json!({
        "access_token": tokens.access_token,
        "refresh_token": tokens.refresh_token,
        "session_id": tokens.session_id,
        "idle_expires_at": tokens.idle_expires_at,
        "absolute_expires_at": tokens.absolute_expires_at,
    })
}

/// Test helper (RM-255 P2-R3): mint a real stateful API refresh family and
/// bound access JWT so post-cutover `session_valid_for_token` accepts it.
#[cfg(test)]
pub(crate) fn issue_test_api_session(
    db: &duduclaw_auth::UserDb,
    jwt: &JwtConfig,
    user: &User,
    access: &[(String, AccessLevel)],
) -> Result<ApiSessionTokens, String> {
    let now = chrono::Utc::now().timestamp();
    let policy = ApiRefreshPolicy::default();
    db.api_session_issue_mfa_verified(
        &user.id,
        user.credential_epoch,
        duduclaw_auth::api_refresh::ApiSessionMeta {
            label: "TestClient",
            ip: Some("127.0.0.1"),
            now,
        },
        &policy,
        |current, _db_bindings, session| {
            let effective = if access.is_empty() { _db_bindings } else { access };
            issue_access_with_policy(jwt, &policy, current, effective, session, now, None)
        },
    )
}

/// Test helper (RM-255 P2-R3): issue a family-backed access JWT for gateway
/// tests, falling back to a standalone JWT only when the fixture intentionally
/// uses a synthetic user absent from `users.db` or refused by MFA enforcement.
#[cfg(test)]
pub(crate) fn issue_test_access_token(
    db: &duduclaw_auth::UserDb,
    jwt: &JwtConfig,
    user: &User,
    access: &[(String, AccessLevel)],
) -> String {
    match issue_test_api_session(db, jwt, user, access) {
        Ok(tokens) => tokens.access_token,
        Err(_) => jwt
            .issue_access_token(user, access)
            .expect("fallback test access token"),
    }
}

#[cfg(test)]
pub(crate) async fn with_test_dashboard_claims<T>(
    claims: &duduclaw_auth::jwt::Claims,
    call: impl std::future::Future<Output = T>,
) -> T {
    let session = (claims.sub.clone(), claims.jti.clone().expect("fixture session ID"));
    crate::google_personal::DASHBOARD_IAT.scope(
        Some(claims.iat),
        crate::mfa::ACCESS_EXPIRY.scope(
            Some(claims.exp),
            crate::google_personal::DASHBOARD_SESSION.scope(Some(session), call),
        ),
    ).await
}
