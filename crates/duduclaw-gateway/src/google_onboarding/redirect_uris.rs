//! Unified Google OAuth redirect URI planner across all three Gateway callbacks:
//! 1. `/api/mcp/oauth/callback` (Home / Personal shared OAuth)
//! 2. `/api/me/google/callback` (Enterprise personal Google connections, RM-046/147)
//! 3. `/api/login/google/callback` (Enterprise company Google Sign-In, RM-214)

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Canonical callback path for Home / Personal shared Google OAuth.
pub const HOME_CALLBACK_PATH: &str = crate::mcp_oauth::CALLBACK_ROUTE;
/// Canonical callback path for Enterprise personal Google connections.
pub const PERSONAL_CALLBACK_PATH: &str = crate::google_personal::flow::CALLBACK_PATH;
/// Canonical callback path for Enterprise company Google Sign-In (OIDC).
pub const SIGNIN_CALLBACK_PATH: &str = "/api/login/google/callback";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackKind {
    Home,
    Personal,
    Signin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedirectUriEntry {
    pub kind: CallbackKind,
    pub path: String,
    pub uri: String,
    pub required_now: bool,
    pub recommended_register_now: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedirectUriPlan {
    pub edition: String,
    pub base_url: Option<String>,
    pub using_public_url: bool,
    pub public_url_error: Option<String>,
    /// All three callback URIs derived from `base_url` for single-pass GCP registration.
    pub all: Vec<RedirectUriEntry>,
    /// URIs strictly required for the current edition and deployment mode.
    pub required: Vec<String>,
    /// URIs recommended to register now so later features need no GCP revisit.
    pub recommended: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedirectCoverage {
    pub complete_required: bool,
    pub complete_all: bool,
    pub missing_required: Vec<String>,
    pub missing_recommended: Vec<String>,
    pub matched: Vec<String>,
}

/// Build the unified 3-callback redirect URI plan for `home`.
///
/// Fails closed on an invalid `[dashboard] public_url`: when `public_url` is
/// configured but malformed, `base_url` is `None` and `public_url_error` carries
/// the reason so callers never register a guessed URI.
pub fn build_plan(home: &Path, is_personal: bool) -> RedirectUriPlan {
    let edition = if is_personal { "personal" } else { "enterprise" }.to_string();
    match crate::deep_link::configured_public_base(home) {
        Ok(Some(base)) => {
            let prefix = crate::deep_link::base_prefix(&base);
            build_entries(edition, prefix, true, is_personal)
        }
        Ok(None) => {
            let port = crate::mcp_oauth::gateway_port(home);
            let prefix = format!("http://localhost:{port}");
            build_entries(edition, prefix, false, is_personal)
        }
        Err(err) => RedirectUriPlan {
            edition,
            base_url: None,
            using_public_url: false,
            public_url_error: Some(err.to_string()),
            all: Vec::new(),
            required: Vec::new(),
            recommended: Vec::new(),
        },
    }
}

fn build_entries(
    edition: String,
    prefix: String,
    using_public_url: bool,
    is_personal: bool,
) -> RedirectUriPlan {
    let home_uri = format!("{prefix}{HOME_CALLBACK_PATH}");
    let personal_uri = format!("{prefix}{PERSONAL_CALLBACK_PATH}");
    let signin_uri = format!("{prefix}{SIGNIN_CALLBACK_PATH}");

    let enterprise = !is_personal;
    let signin_required_now = enterprise && using_public_url;

    let all = vec![
        RedirectUriEntry {
            kind: CallbackKind::Home,
            path: HOME_CALLBACK_PATH.to_string(),
            uri: home_uri.clone(),
            required_now: true,
            recommended_register_now: true,
        },
        RedirectUriEntry {
            kind: CallbackKind::Personal,
            path: PERSONAL_CALLBACK_PATH.to_string(),
            uri: personal_uri.clone(),
            required_now: enterprise,
            recommended_register_now: true,
        },
        RedirectUriEntry {
            kind: CallbackKind::Signin,
            path: SIGNIN_CALLBACK_PATH.to_string(),
            uri: signin_uri.clone(),
            required_now: signin_required_now,
            recommended_register_now: true,
        },
    ];

    let required: Vec<String> = all
        .iter()
        .filter(|entry| entry.required_now)
        .map(|entry| entry.uri.clone())
        .collect();
    let recommended: Vec<String> = all.iter().map(|entry| entry.uri.clone()).collect();

    RedirectUriPlan {
        edition,
        base_url: Some(prefix),
        using_public_url,
        public_url_error: None,
        all,
        required,
        recommended,
    }
}

/// Evaluate whether a list of registered redirect URIs (from a Web OAuth client
/// JSON or stored metadata) covers the required and recommended callback URIs.
pub fn check_web_coverage(plan: &RedirectUriPlan, registered_uris: &[String]) -> RedirectCoverage {
    let mut missing_required = Vec::new();
    let mut missing_recommended = Vec::new();
    let mut matched = Vec::new();

    for entry in &plan.all {
        if registered_uris.iter().any(|u| u == &entry.uri) {
            matched.push(entry.uri.clone());
        } else if entry.required_now {
            missing_required.push(entry.uri.clone());
        } else {
            missing_recommended.push(entry.uri.clone());
        }
    }

    RedirectCoverage {
        complete_required: plan.public_url_error.is_none() && missing_required.is_empty(),
        complete_all: plan.public_url_error.is_none()
            && missing_required.is_empty()
            && missing_recommended.is_empty(),
        missing_required,
        missing_recommended,
        matched,
    }
}

/// Check whether an `installed` (Desktop App) redirect URI list contains a
/// valid RFC 8252 loopback redirect URI matching the local gateway base.
pub fn installed_covers_loopback(plan: &RedirectUriPlan, registered_uris: &[String]) -> bool {
    if plan.public_url_error.is_some() || plan.using_public_url {
        return false;
    }
    let home_uri = plan
        .all
        .iter()
        .find(|e| e.kind == CallbackKind::Home)
        .map(|e| e.uri.as_str());
    registered_uris.iter().any(|raw| {
        if home_uri.is_some_and(|expected| raw == expected) {
            return true;
        }
        let Ok(url) = url::Url::parse(raw) else {
            return false;
        };
        if url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return false;
        }
        match url.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
    })
}

/// Check whether a URL points to a loopback host (safe for Personal local-only flows).
pub fn is_loopback_base_url(base_url: &str) -> bool {
    let Ok(url) = url::Url::parse(base_url) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}
