//! Personal edition multi-account compatibility layer sharing a single Google
//! OAuth App (`mcp-oauth-configs.json`).
//!
//! Design goals:
//! - 100% backward-compatible with legacy single-slot `mcp-oauth-tokens.json`:
//!   an existing Personal token is surfaced transparently as `legacy-home`
//!   without forcing re-authorization.
//! - Reuses the existing Google OAuth App (`mcp-oauth-configs.json`) and the
//!   existing `/api/mcp/oauth/callback` route when connecting a 2nd or Nth
//!   Google account (no duplicate GCP project or extra redirect URI needed).
//! - Encrypts every stored `access_token` and `refresh_token` with `enc:v1:`
//!   via `config_crypto::encrypt_value` (fail-closed; no plaintext fallback).
//! - Persists to `<home>/google-personal-accounts.json` (`0600` atomic write
//!   under `duduclaw_core::with_file_lock`).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

pub const ACCOUNTS_FILE: &str = "google-personal-accounts.json";
pub const LEGACY_HOME_ACCOUNT_ID: &str = "legacy-home";

const SCHEMA_VERSION: u32 = 1;
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 32;
const MAX_PENDING: usize = 32;
const PENDING_TTL: Duration = Duration::from_secs(600);
const ENC_PREFIX: &str = "enc:v1:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalAccountStatus {
    Connected,
    NeedsReconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountSource {
    MultiAccountVault,
    LegacyHomeToken,
}

/// Non-secret public summary of a connected Personal Google account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalAccountSummary {
    pub account_id: String,
    pub google_sub: Option<String>,
    pub email: Option<String>,
    pub hosted_domain: Option<String>,
    pub oauth_client_id: Option<String>,
    pub status: PersonalAccountStatus,
    pub source: AccountSource,
    pub is_default: bool,
    pub can_refresh: bool,
    pub access_token_valid: bool,
    pub needs_reconnect: bool,
    pub testing_warning: bool,
    pub connected_at: Option<String>,
    pub scopes: Vec<String>,
    pub bound_agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalAccountsView {
    pub edition: String,
    pub existing_app_configured: bool,
    pub existing_app_client_id: Option<String>,
    pub default_account_id: Option<String>,
    pub legacy_home_present: bool,
    pub accounts: Vec<PersonalAccountSummary>,
    pub agent_bindings: BTreeMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAccount {
    account_id: String,
    google_sub: String,
    email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hosted_domain: Option<String>,
    oauth_client_id: String,
    /// Always encrypted with `enc:v1:`.
    access_token: String,
    /// Always encrypted with `enc:v1:`.
    refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
    scopes: Vec<String>,
    status: PersonalAccountStatus,
    connected_at: String,
    google_data_consent: crate::google_data_consent::Evidence,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalAccountsStore {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_account_id: Option<String>,
    #[serde(default)]
    accounts: Vec<StoredAccount>,
    /// Optional per-employee binding: `agent_id -> account_id`.
    #[serde(default)]
    agent_bindings: BTreeMap<String, String>,
}

impl Default for PersonalAccountsStore {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            default_account_id: None,
            accounts: Vec::new(),
            agent_bindings: BTreeMap::new(),
        }
    }
}

struct PendingPersonalConnect {
    home: PathBuf,
    actor: String,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    code_verifier: String,
    requested_scopes: Vec<String>,
    google_data_consent: crate::google_data_consent::Evidence,
    make_default: bool,
    bind_agent_id: Option<String>,
    created_at: Instant,
}

impl Drop for PendingPersonalConnect {
    fn drop(&mut self) {
        self.client_secret.zeroize();
        self.code_verifier.zeroize();
    }
}

static PENDING_PERSONAL_CONNECTS: LazyLock<Mutex<HashMap<String, PendingPersonalConnect>>> =
    LazyLock::new(Default::default);

pub fn store_path(home: &Path) -> PathBuf {
    home.join(ACCOUNTS_FILE)
}

fn valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn validate_store(store: &PersonalAccountsStore) -> Result<(), String> {
    if store.schema_version != SCHEMA_VERSION || store.accounts.len() > MAX_ACCOUNTS {
        return Err("個人多帳號紀錄格式不正確。".into());
    }
    let mut seen_ids = std::collections::HashSet::new();
    for acc in &store.accounts {
        if !valid_account_id(&acc.account_id)
            || !seen_ids.insert(acc.account_id.as_str())
            || acc.google_sub.is_empty()
            || acc.google_sub.len() > 255
            || acc.google_sub.chars().any(char::is_control)
            || !duduclaw_core::google_identity::normalize_email(&acc.email)
                .is_ok_and(|email| email == acc.email)
            || !acc.access_token.starts_with(ENC_PREFIX)
            || !acc.refresh_token.starts_with(ENC_PREFIX)
            || acc.oauth_client_id.is_empty()
            || !acc.google_data_consent.is_well_formed()
        {
            return Err("個人多帳號紀錄內容損毀或缺少加密標記。".into());
        }
    }
    Ok(())
}

fn load_store(home: &Path) -> Result<PersonalAccountsStore, String> {
    let path = store_path(home);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PersonalAccountsStore::default());
        }
        Ok(meta)
            if meta.is_file()
                && !meta.file_type().is_symlink()
                && meta.len() <= MAX_STORE_BYTES => {}
        _ => return Err("無法讀取個人 Google 多帳號紀錄檔。".into()),
    }
    let bytes = std::fs::read(&path).map_err(|_| "無法讀取個人 Google 多帳號紀錄檔。".to_string())?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err("個人 Google 多帳號紀錄檔超過容量上限。".into());
    }
    let store: PersonalAccountsStore = serde_json::from_slice(&bytes)
        .map_err(|_| "個人 Google 多帳號紀錄檔格式無效。".to_string())?;
    validate_store(&store)?;
    Ok(store)
}

fn modify_store<T>(
    home: &Path,
    f: impl FnOnce(&mut PersonalAccountsStore) -> Result<T, String>,
) -> Result<T, String> {
    let path = store_path(home);
    let mut outcome = None;
    duduclaw_core::with_file_lock(&path, || {
        outcome = Some((|| {
            let mut store = load_store(home)?;
            let val = f(&mut store)?;
            validate_store(&store)?;
            let bytes = serde_json::to_vec_pretty(&store)
                .map_err(|_| "無法序列化個人 Google 多帳號紀錄。".to_string())?;
            if bytes.len() as u64 > MAX_STORE_BYTES {
                return Err("個人 Google 多帳號紀錄已達容量上限。".into());
            }
            duduclaw_agent::mcp_template::write_mcp_config_atomic(&path, &bytes)
                .map_err(|_| "無法寫入個人 Google 多帳號紀錄檔。".to_string())?;
            Ok(val)
        })());
        Ok(())
    })
    .map_err(|_| "無法鎖定個人 Google 多帳號紀錄檔。".to_string())?;
    outcome.unwrap_or_else(|| Err("無法更新個人 Google 多帳號紀錄檔。".into()))
}

fn encrypt_strict(home: &Path, plain: &str) -> Result<String, String> {
    if plain.is_empty() || plain.chars().any(char::is_control) {
        return Err("無效的 Google 權杖內容。".into());
    }
    let cipher = crate::config_crypto::encrypt_value(plain, home)
        .ok_or_else(|| "無法加密 Google 權杖，請確認主機金鑰狀態。".to_string())?;
    Ok(format!("{ENC_PREFIX}{cipher}"))
}

/// Build the unified Personal multi-account view, transparently including any
/// legacy single-slot `mcp-oauth-tokens.json` Google token so existing installs
/// upgrade without disruption.
pub fn list_view(home: &Path, is_personal: bool) -> Result<PersonalAccountsView, String> {
    let edition = if is_personal { "personal" } else { "enterprise" }.to_string();
    let stored_client = crate::mcp_oauth::get_client_config(home, "google");
    let existing_app_configured = stored_client
        .as_ref()
        .is_some_and(|c| !c.client_id.trim().is_empty() && !c.client_secret.trim().is_empty());
    let existing_app_client_id = stored_client
        .as_ref()
        .filter(|c| !c.client_id.trim().is_empty())
        .map(|c| c.client_id.clone());

    let store = load_store(home)?;
    let legacy_token = crate::mcp_oauth::get_stored_token(home, "google");
    let legacy_diag = crate::mcp_oauth::google_setup_status(home);
    let legacy_home_present = legacy_token.is_some();

    let mut accounts = Vec::new();
    let now_ts = chrono::Utc::now().timestamp();

    // Determine effective default account ID.
    let mut default_id = store.default_account_id.clone().filter(|id| {
        (id == LEGACY_HOME_ACCOUNT_ID && legacy_home_present)
            || store.accounts.iter().any(|a| &a.account_id == id)
    });
    if default_id.is_none() {
        if let Some(first) = store.accounts.first() {
            default_id = Some(first.account_id.clone());
        } else if legacy_home_present {
            default_id = Some(LEGACY_HOME_ACCOUNT_ID.to_string());
        }
    }

    // Add multi-account vault entries first.
    for acc in &store.accounts {
        let access_valid = acc.expires_at.is_none_or(|exp| now_ts + 60 < exp);
        let consent_ok =
            crate::google_data_consent::require_current(Some(&acc.google_data_consent)).is_ok();
        let needs_reconnect = acc.status != PersonalAccountStatus::Connected || !consent_ok;
        let bound_agents: Vec<String> = store
            .agent_bindings
            .iter()
            .filter(|(_, aid)| *aid == &acc.account_id)
            .map(|(agent, _)| agent.clone())
            .collect();
        accounts.push(PersonalAccountSummary {
            account_id: acc.account_id.clone(),
            google_sub: Some(acc.google_sub.clone()),
            email: Some(acc.email.clone()),
            hosted_domain: acc.hosted_domain.clone(),
            oauth_client_id: Some(acc.oauth_client_id.clone()),
            status: if needs_reconnect {
                PersonalAccountStatus::NeedsReconnect
            } else {
                PersonalAccountStatus::Connected
            },
            source: AccountSource::MultiAccountVault,
            is_default: default_id.as_deref() == Some(acc.account_id.as_str()),
            can_refresh: true,
            access_token_valid: access_valid,
            needs_reconnect,
            testing_warning: legacy_diag["testing_warning"].as_bool().unwrap_or(false),
            connected_at: Some(acc.connected_at.clone()),
            scopes: acc.scopes.clone(),
            bound_agents,
        });
    }

    // Surface legacy single-slot `mcp-oauth-tokens.json` transparently so
    // existing Personal users never lose visibility or break on upgrade.
    if let Some(token) = legacy_token {
        let expired = crate::mcp_oauth::token_expired(&token);
        let can_refresh = token.refresh_token.is_some();
        let diag_needs_reconnect = legacy_diag["needs_reconnect"].as_bool().unwrap_or(false);
        let needs_reconnect = diag_needs_reconnect || (expired && !can_refresh);
        let bound_agents: Vec<String> = store
            .agent_bindings
            .iter()
            .filter(|(_, aid)| aid.as_str() == LEGACY_HOME_ACCOUNT_ID)
            .map(|(agent, _)| agent.clone())
            .collect();
        accounts.push(PersonalAccountSummary {
            account_id: LEGACY_HOME_ACCOUNT_ID.to_string(),
            google_sub: None,
            email: None,
            hosted_domain: None,
            oauth_client_id: existing_app_client_id.clone(),
            status: if needs_reconnect {
                PersonalAccountStatus::NeedsReconnect
            } else {
                PersonalAccountStatus::Connected
            },
            source: AccountSource::LegacyHomeToken,
            is_default: default_id.as_deref() == Some(LEGACY_HOME_ACCOUNT_ID),
            can_refresh,
            access_token_valid: !expired,
            needs_reconnect,
            testing_warning: legacy_diag["testing_warning"].as_bool().unwrap_or(false),
            connected_at: legacy_diag["connected_at"].as_str().map(str::to_string),
            scopes: token.scopes,
            bound_agents,
        });
    }

    Ok(PersonalAccountsView {
        edition,
        existing_app_configured,
        existing_app_client_id,
        default_account_id: default_id,
        legacy_home_present,
        accounts,
        agent_bindings: store.agent_bindings,
    })
}

/// Start a Personal multi-account OAuth 2.1 + PKCE connection reusing the
/// existing `mcp-oauth-configs.json` Google OAuth App and `/api/mcp/oauth/callback`.
pub async fn start_connect(
    home: &Path,
    actor: &str,
    acknowledge_google_data: bool,
    login_hint: Option<&str>,
    make_default: bool,
    bind_agent_id: Option<&str>,
) -> Result<serde_json::Value, String> {
    if !acknowledge_google_data {
        return Err("請先閱讀並確認 Google 資料的存取、分享、保存與刪除說明。".into());
    }
    if let Some(agent_id) = bind_agent_id {
        if agent_id.is_empty()
            || agent_id.len() > 64
            || !agent_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("指定的 AI 員工編號格式無效。".into());
        }
    }
    let normalized_hint = match login_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(duduclaw_core::google_identity::normalize_email(raw)?),
        None => None,
    };

    let consent = crate::google_data_consent::Evidence::issue(actor)?;
    crate::google_personal::grants::check_metadata_barrier(home)?;

    let client = crate::mcp_oauth::get_client_config(home, "google")
        .filter(|c| !c.client_id.trim().is_empty() && !c.client_secret.trim().is_empty())
        .ok_or_else(|| {
            "尚未匯入有效的 Google OAuth 應用程式金鑰，請先完成用戶端設定。".to_string()
        })?;
    let redirect_uri = crate::mcp_oauth::try_redirect_uri(home)
        .map_err(|e| format!("目前的對外網址設定無效：{e}"))?;

    let mut scopes: Vec<String> = crate::google_workspace::requested_scopes(home)
        .into_iter()
        .map(str::to_string)
        .collect();
    if !scopes.iter().any(|s| s == "openid") {
        scopes.push("openid".to_string());
    }
    if !scopes.iter().any(|s| s == "email") {
        scopes.push("email".to_string());
    }

    let (verifier, challenge) = crate::mcp_oauth::generate_pkce();
    let state = format!(
        "gpa_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );

    let mut url = url::Url::parse(crate::google_personal::oauth::AUTHORIZE)
        .map_err(|_| "無法建立 Google 授權網址。".to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("client_id", &client.client_id);
        pairs.append_pair("redirect_uri", &redirect_uri);
        pairs.append_pair("response_type", "code");
        pairs.append_pair("scope", &scopes.join(" "));
        pairs.append_pair("state", &state);
        pairs.append_pair("code_challenge", &challenge);
        pairs.append_pair("code_challenge_method", "S256");
        pairs.append_pair("access_type", "offline");
        pairs.append_pair("prompt", "consent");
        if let Some(hint) = &normalized_hint {
            pairs.append_pair("login_hint", hint);
            pairs.append_pair("authuser", hint);
        }
    }

    let canonical_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    {
        let mut map = PENDING_PERSONAL_CONNECTS
            .lock()
            .map_err(|_| "無法暫存連線狀態，請稍後再試。".to_string())?;
        map.retain(|_, entry| entry.created_at.elapsed() < PENDING_TTL);
        if map.len() >= MAX_PENDING {
            return Err("同時進行的 Google 連線數過多，請稍候再試。".into());
        }
        map.insert(
            state.clone(),
            PendingPersonalConnect {
                home: canonical_home,
                actor: actor.to_string(),
                client_id: client.client_id.clone(),
                client_secret: client.client_secret,
                redirect_uri: redirect_uri.clone(),
                code_verifier: verifier,
                requested_scopes: scopes,
                google_data_consent: consent,
                make_default,
                bind_agent_id: bind_agent_id.map(str::to_string),
                created_at: Instant::now(),
            },
        );
    }

    Ok(serde_json::json!({
        "authorization_url": url.as_str(),
        "state": state,
        "redirect_uri": redirect_uri,
        "expires_in": PENDING_TTL.as_secs(),
        "reusing_existing_app": true,
        "client_id": client.client_id,
    }))
}

/// Inspect raw query string for a pending Personal multi-account `state`.
/// Returns `None` when the callback belongs to the legacy/standard Home OAuth flow.
pub(crate) async fn try_complete_callback(
    home: &Path,
    query: &str,
    actor_is_live_admin: impl Fn(&str) -> bool + Send + Sync,
) -> Option<Result<String, crate::mcp_oauth::CallbackFailure>> {
    let parsed = parse_callback_query(query)?;
    let canonical_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());

    // Peek before consuming so non-matching states fall through untouched.
    let pending = {
        let mut map = PENDING_PERSONAL_CONNECTS.lock().ok()?;
        map.retain(|_, entry| entry.created_at.elapsed() < PENDING_TTL);
        if !map.contains_key(&parsed.state) {
            return None;
        }
        map.remove(&parsed.state)?
    };

    if pending.home != canonical_home || !actor_is_live_admin(&pending.actor) {
        return Some(Err(crate::mcp_oauth::CallbackFailure::Unknown));
    }
    if parsed.failed || parsed.code.as_ref().is_none_or(|c| c.is_empty()) {
        return Some(Err(crate::mcp_oauth::CallbackFailure::Google(
            parsed.provider_error,
        )));
    }
    let code = parsed.code?;

    let result = complete_pending_exchange(home, pending, &code, &actor_is_live_admin).await;
    Some(result)
}

async fn complete_pending_exchange(
    home: &Path,
    pending: PendingPersonalConnect,
    code: &str,
    actor_is_live_admin: &(impl Fn(&str) -> bool + Send + Sync),
) -> Result<String, crate::mcp_oauth::CallbackFailure> {
    use crate::mcp_oauth::CallbackFailure;

    if crate::google_data_consent::require_current(Some(&pending.google_data_consent)).is_err() {
        return Err(CallbackFailure::Google("other"));
    }
    let _lease = crate::google_personal::grants::acquire(home)
        .await
        .map_err(|_| CallbackFailure::Google("other"))?;

    // Confirm the stored Google OAuth App still matches the client_id captured at start.
    let current_client = crate::mcp_oauth::get_client_config(home, "google")
        .ok_or(CallbackFailure::Google("other"))?;
    if current_client.client_id != pending.client_id {
        return Err(CallbackFailure::Google("other"));
    }

    let tokens = crate::google_personal::oauth::exchange(
        &pending.client_id,
        &pending.client_secret,
        code,
        &pending.code_verifier,
        &pending.redirect_uri,
    )
    .await
    .map_err(|_| CallbackFailure::Google("other"))?;

    let refresh_plain = tokens
        .secret
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or(CallbackFailure::Google("other"))?;

    let info = crate::google_personal::oauth::userinfo(&tokens.secret.access_token)
        .await
        .map_err(|_| CallbackFailure::Google("other"))?;
    if !info.email_verified || info.sub.trim().is_empty() {
        return Err(CallbackFailure::Google("other"));
    }
    let normalized_email = duduclaw_core::google_identity::normalize_email(&info.email)
        .map_err(|_| CallbackFailure::Google("other"))?;

    if !actor_is_live_admin(&pending.actor) {
        return Err(CallbackFailure::Unknown);
    }

    let enc_access = encrypt_strict(home, &tokens.secret.access_token)
        .map_err(|_| CallbackFailure::Google("other"))?;
    let enc_refresh =
        encrypt_strict(home, refresh_plain).map_err(|_| CallbackFailure::Google("other"))?;
    let granted_scopes = tokens.granted_scopes.unwrap_or(pending.requested_scopes);
    let account_id = format!("sub:{}", info.sub);
    let now = chrono::Utc::now().to_rfc3339();

    let record = StoredAccount {
        account_id: account_id.clone(),
        google_sub: info.sub,
        email: normalized_email,
        hosted_domain: info.hd,
        oauth_client_id: pending.client_id.clone(),
        access_token: enc_access,
        refresh_token: enc_refresh,
        expires_at: tokens.secret.expires_at,
        scopes: granted_scopes,
        status: PersonalAccountStatus::Connected,
        connected_at: now,
        google_data_consent: pending.google_data_consent.clone(),
    };

    modify_store(home, |store| {
        if let Some(existing) = store
            .accounts
            .iter_mut()
            .find(|a| a.account_id == record.account_id)
        {
            *existing = record.clone();
        } else {
            if store.accounts.len() >= MAX_ACCOUNTS {
                return Err("已達個人 Google 帳號數量上限。".into());
            }
            store.accounts.push(record.clone());
        }
        if pending.make_default || store.default_account_id.is_none() {
            store.default_account_id = Some(record.account_id.clone());
        }
        if let Some(agent_id) = &pending.bind_agent_id {
            store
                .agent_bindings
                .insert(agent_id.clone(), record.account_id.clone());
        }
        Ok(())
    })
    .map_err(|_| CallbackFailure::Google("other"))?;

    let _ = crate::google_workspace::enable_integration(home);
    super::state::mark_connected_if_waiting(home);
    Ok("google".to_string())
}

struct ParsedCallback {
    state: String,
    code: Option<Zeroizing<String>>,
    failed: bool,
    provider_error: &'static str,
}

fn parse_callback_query(query: &str) -> Option<ParsedCallback> {
    let mut states = Vec::new();
    let mut code = None;
    let mut failed = query.len() > 16 * 1024;
    let mut provider_error = "other";

    fn decoded(value: &str) -> String {
        let field = Zeroizing::new(format!("v={value}"));
        url::form_urlencoded::parse(field.as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    }

    for field in query.split('&') {
        let (raw_key, raw_value) = field.split_once('=').unwrap_or((field, ""));
        if raw_key.len() > 32 {
            continue;
        }
        match decoded(raw_key).as_str() {
            "state" => {
                if raw_value.len() > 384 || states.len() >= 128 {
                    return None;
                }
                states.push(decoded(raw_value));
            }
            "code" => {
                if code.is_some() || raw_value.len() > 48 * 1024 {
                    failed = true;
                } else if !failed {
                    code = Some(Zeroizing::new(decoded(raw_value)));
                }
            }
            "error" => {
                failed = true;
                if raw_value.len() <= 128 {
                    provider_error = crate::mcp_oauth::google_callback_error(&decoded(raw_value));
                }
            }
            _ => {}
        }
    }

    if states.is_empty() || states.iter().any(|s| s != &states[0]) {
        return None;
    }
    if states.len() != 1 {
        failed = true;
    }
    let state = states.into_iter().next()?;
    if state.is_empty() || state.len() > 128 || state.chars().any(char::is_control) {
        return None;
    }
    Some(ParsedCallback {
        state,
        code,
        failed,
        provider_error,
    })
}

/// Set which Personal Google account is the default account.
pub fn set_default(home: &Path, account_id: &str) -> Result<(), String> {
    if !valid_account_id(account_id) {
        return Err("帳號識別碼格式無效。".into());
    }
    let legacy_exists = crate::mcp_oauth::get_stored_token(home, "google").is_some();
    modify_store(home, |store| {
        let exists = (account_id == LEGACY_HOME_ACCOUNT_ID && legacy_exists)
            || store.accounts.iter().any(|a| a.account_id == account_id);
        if !exists {
            return Err("找不到指定的 Google 帳號。".into());
        }
        store.default_account_id = Some(account_id.to_string());
        Ok(())
    })
}

/// Bind an AI employee (`agent_id`) to a specific Personal Google account, or
/// clear the binding (`account_id = None`) to follow the default account.
pub fn bind_agent(home: &Path, agent_id: &str, account_id: Option<&str>) -> Result<(), String> {
    if agent_id.is_empty()
        || agent_id.len() > 64
        || !agent_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("AI 員工編號格式無效。".into());
    }
    let legacy_exists = crate::mcp_oauth::get_stored_token(home, "google").is_some();
    modify_store(home, |store| {
        match account_id {
            None => {
                store.agent_bindings.remove(agent_id);
            }
            Some(aid) => {
                if !valid_account_id(aid) {
                    return Err("帳號識別碼格式無效。".into());
                }
                let exists = (aid == LEGACY_HOME_ACCOUNT_ID && legacy_exists)
                    || store.accounts.iter().any(|a| a.account_id == aid);
                if !exists {
                    return Err("找不到指定的 Google 帳號。".into());
                }
                store
                    .agent_bindings
                    .insert(agent_id.to_string(), aid.to_string());
            }
        }
        Ok(())
    })
}

/// Remove a Personal Google account slot (requires explicit confirmation and
/// respects the uncertain-revoke safety lock).
pub fn remove_account(home: &Path, account_id: &str, confirm: bool) -> Result<(), String> {
    if !confirm {
        return Err("請明確確認要移除這個 Google 帳號連線。".into());
    }
    if !valid_account_id(account_id) {
        return Err("帳號識別碼格式無效。".into());
    }
    crate::google_personal::grants::check_metadata_barrier(home)?;

    if account_id == LEGACY_HOME_ACCOUNT_ID {
        crate::mcp_oauth::remove_token(home, "google")?;
        let _ = modify_store(home, |store| {
            store.agent_bindings.retain(|_, aid| aid != LEGACY_HOME_ACCOUNT_ID);
            if store.default_account_id.as_deref() == Some(LEGACY_HOME_ACCOUNT_ID) {
                store.default_account_id = store.accounts.first().map(|a| a.account_id.clone());
            }
            Ok(())
        });
        return Ok(());
    }

    let legacy_exists = crate::mcp_oauth::get_stored_token(home, "google").is_some();
    modify_store(home, |store| {
        let before = store.accounts.len();
        store.accounts.retain(|a| a.account_id != account_id);
        if store.accounts.len() == before {
            return Err("找不到指定的 Google 帳號。".into());
        }
        store.agent_bindings.retain(|_, aid| aid != account_id);
        if store.default_account_id.as_deref() == Some(account_id) {
            store.default_account_id = store
                .accounts
                .first()
                .map(|a| a.account_id.clone())
                .or_else(|| legacy_exists.then(|| LEGACY_HOME_ACCOUNT_ID.to_string()));
        }
        Ok(())
    })
}

#[cfg(test)]
pub(crate) fn insert_test_account(
    home: &Path,
    sub: &str,
    email: &str,
    client_id: &str,
    make_default: bool,
) -> Result<String, String> {
    let enc_access = encrypt_strict(home, "test-access-token")?;
    let enc_refresh = encrypt_strict(home, "test-refresh-token")?;
    let consent = crate::google_data_consent::Evidence::issue("test-admin")?;
    let account_id = format!("sub:{sub}");
    modify_store(home, |store| {
        store.accounts.push(StoredAccount {
            account_id: account_id.clone(),
            google_sub: sub.to_string(),
            email: email.to_string(),
            hosted_domain: None,
            oauth_client_id: client_id.to_string(),
            access_token: enc_access,
            refresh_token: enc_refresh,
            expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            scopes: crate::google_workspace::REQUIRED_SCOPES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            status: PersonalAccountStatus::Connected,
            connected_at: chrono::Utc::now().to_rfc3339(),
            google_data_consent: consent,
        });
        if make_default || store.default_account_id.is_none() {
            store.default_account_id = Some(account_id.clone());
        }
        Ok(())
    })?;
    Ok(account_id)
}
