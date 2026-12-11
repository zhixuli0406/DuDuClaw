//! Company remote MCP definitions keyed only by server name. Legacy employee
//! records remain in servers.json and migrate as company auth in the registry.
//! Member mode exposes URL/DCR client metadata, never shared account tokens.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use duduclaw_core::company_tools::AuthMode;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;
use super::{member_store::MemberSecrets, scoped_store, store::{AuthKind, ConnStatus, now_rfc3339}};

pub const STORE_FILE: &str = "company_servers.json";

/// One DCR registration for the company server. Contains no account tokens.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClientDefinition {
    pub issuer: Zeroizing<String>,
    pub token_endpoint: Zeroizing<String>,
    pub client_id: Zeroizing<String>,
    pub client_secret: Option<Zeroizing<String>>,
    pub token_endpoint_auth: String,
    pub resource: Zeroizing<String>,
    pub scope: Option<Zeroizing<String>>,
    pub revocation_endpoint: Option<Zeroizing<String>>,
    /// Frozen at company registration; a member cannot redirect a shared DCR client.
    #[serde(default)]
    pub redirect_uri: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanyDefinition {
    pub url: Zeroizing<String>,
    pub oauth: Option<OAuthClientDefinition>,
    pub headers: Vec<(String, Zeroizing<String>)>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanySecrets {
    pub definition: CompanyDefinition,
    pub bearer: Option<Zeroizing<String>>,
    pub oauth_tokens: Option<MemberSecrets>,
}

macro_rules! redacted_debug {
    ($($ty:ident),+ $(,)?) => {$(
        impl std::fmt::Debug for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($ty), " { <redacted> }"))
            }
        }
    )+};
}
redacted_debug!(OAuthClientDefinition, CompanyDefinition, CompanySecrets);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanyServerRecord {
    pub server: String,
    // Required in the new file. Only the legacy registry migration defaults to company.
    pub auth_mode: AuthMode,
    pub auth: AuthKind,
    pub host: String,
    pub status: ConnStatus,
    pub created_at: String,
    pub updated_at: String,
    pub access_expires_at: Option<i64>,
    pub server_stream: bool,
    pub header_names: Vec<String>,
    pub secret_enc: String,
}

impl CompanyServerRecord {
    pub fn new(server: &str, auth_mode: AuthMode, auth: AuthKind) -> Self {
        Self {
            server: server.into(), auth_mode, auth, host: String::new(),
            status: ConnStatus::NotConnected, created_at: now_rfc3339(), updated_at: now_rfc3339(),
            access_expires_at: None, server_stream: false, header_names: Vec::new(), secret_enc: String::new(),
        }
    }

    fn validate(&self) -> Result<(), String> {
        scoped_store::validate_server(&self.server)?;
        scoped_store::validate_time(&self.created_at)?;
        scoped_store::validate_time(&self.updated_at)?;
        if (self.auth_mode == AuthMode::Member && self.auth != AuthKind::Oauth)
            || (self.auth_mode == AuthMode::None && self.auth != AuthKind::None)
            || (self.auth_mode == AuthMode::Member && self.access_expires_at.is_some()) {
            return Err("inconsistent remote MCP authentication mode".into());
        }
        Ok(())
    }

    fn aad(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&(
            "duduclaw/remote-mcp/company/v1", &self.server, self.auth_mode, self.auth,
            &self.host, self.status, &self.created_at, &self.updated_at,
            self.access_expires_at, self.server_stream, &self.header_names,
        )).map_err(|_| "cannot bind remote MCP company record".into())
    }
}

pub fn store_path(home: &Path) -> PathBuf { scoped_store::path(home, STORE_FILE) }

fn validate_records(records: &[CompanyServerRecord]) -> Result<(), String> {
    let mut keys = BTreeSet::new();
    for record in records {
        record.validate()?;
        if record.secret_enc.is_empty() || !keys.insert(&record.server) {
            return Err("invalid or duplicate remote MCP company record".into());
        }
    }
    Ok(())
}

fn validate_secrets(record: &CompanyServerRecord, secrets: &CompanySecrets) -> Result<(), String> {
    let url = super::url_policy::validate_remote_url(&secrets.definition.url)
        .map_err(|_| "invalid remote MCP company URL")?;
    if let Some(client) = &secrets.definition.oauth {
        if client.client_id.trim().is_empty()
            || !super::oauth::resource_matches(&url, &client.resource)
            || !matches!(client.token_endpoint_auth.as_str(), "none" | "client_secret_post" | "client_secret_basic")
            || (client.token_endpoint_auth != "none"
                && client.client_secret.as_ref().is_none_or(|s| s.trim().is_empty())) {
            return Err("invalid remote MCP OAuth client".into());
        }
        let policy = super::url_policy::OutboundPolicy::for_mcp_url(&url);
        for endpoint in [Some(client.issuer.as_str()), Some(client.token_endpoint.as_str()),
            client.revocation_endpoint.as_ref().map(|s| s.as_str())].into_iter().flatten() {
            let endpoint = url::Url::parse(endpoint).map_err(|_| "invalid remote MCP OAuth endpoint")?;
            super::url_policy::check_outbound(&endpoint, policy)
                .map_err(|_| "invalid remote MCP OAuth endpoint")?;
        }
    }
    // Headers can carry API keys too. A member definition must not forward any
    // shared custom header or bearer/access/refresh token to a person's run.
    if record.auth_mode != AuthMode::Company
        && (secrets.bearer.is_some() || secrets.oauth_tokens.is_some()
            || !secrets.definition.headers.is_empty()) {
        return Err("shared credentials are forbidden for this remote MCP auth mode".into());
    }
    if secrets.bearer.as_ref().is_some_and(|s| s.trim().is_empty()) {
        return Err("empty remote MCP bearer token".into());
    }
    if let Some(tokens) = &secrets.oauth_tokens { tokens.validate()?; }
    match record.auth {
        AuthKind::None if secrets.bearer.is_some() || secrets.oauth_tokens.is_some() || secrets.definition.oauth.is_some() =>
            return Err("unexpected remote MCP credentials".into()),
        AuthKind::Bearer if secrets.oauth_tokens.is_some() || secrets.definition.oauth.is_some() =>
            return Err("unexpected remote MCP OAuth credentials".into()),
        AuthKind::Oauth if secrets.bearer.is_some() || secrets.definition.oauth.is_none() =>
            return Err("invalid remote MCP OAuth definition".into()),
        _ => {}
    }
    if record.auth_mode == AuthMode::Company && record.status == ConnStatus::Connected {
        if (record.auth == AuthKind::Bearer && secrets.bearer.is_none())
            || (record.auth == AuthKind::Oauth && secrets.oauth_tokens.is_none()) {
            return Err("connected remote MCP company record lacks credentials".into());
        }
    }
    Ok(())
}

pub fn load_all(home: &Path) -> Result<Vec<CompanyServerRecord>, String> {
    let records = scoped_store::read(home, STORE_FILE)?;
    validate_records(&records)?;
    Ok(records)
}

pub fn get(home: &Path, server: &str) -> Result<Option<CompanyServerRecord>, String> {
    scoped_store::validate_server(server)?;
    Ok(load_all(home)?.into_iter().find(|r| r.server == server))
}

/// The caller handles registry permissions/auth-mode change acknowledgement.
/// Host/header names are derived from the encrypted definition, never trusted
/// as input. Upsert seals internally; callers cannot insert unbound ciphertext.
pub fn upsert(home: &Path, mut record: CompanyServerRecord, secrets: &CompanySecrets) -> Result<(), String> {
    record.validate()?;
    validate_secrets(&record, secrets)?;
    let url = super::url_policy::validate_remote_url(&secrets.definition.url)
        .map_err(|_| "invalid remote MCP company URL")?;
    record.host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().ok_or("remote MCP URL has no host")?),
        None => url.host_str().ok_or("remote MCP URL has no host")?.to_string(),
    };
    record.header_names.clear();
    for (name, value) in &secrets.definition.headers {
        if !super::store::custom_header_name_allowed(name)
            || name != name.trim()
            || record.header_names.iter().any(|n| n.eq_ignore_ascii_case(name))
            || value.len() > 4096
            || value.chars().any(|c| !(c == ' ' || c == '\t' || c.is_ascii_graphic())) {
            return Err("invalid remote MCP custom headers".into());
        }
        record.header_names.push(name.clone());
    }
    if record.header_names.len() > super::store::MAX_CUSTOM_HEADERS {
        return Err("too many remote MCP custom headers".into());
    }
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<CompanyServerRecord>| {
        validate_records(list)?;
        record.secret_enc = scoped_store::seal(home, &record.aad()?, secrets)?;
        list.retain(|r| r.server != record.server);
        list.push(record);
        list.sort_by(|a, b| a.server.cmp(&b.server));
        Ok((true, ()))
    })
}

fn open(home: &Path, record: &CompanyServerRecord) -> Result<CompanySecrets, String> {
    record.validate()?;
    let secrets = scoped_store::open(home, &record.aad()?, &record.secret_enc)?;
    validate_secrets(record, &secrets)?;
    Ok(secrets)
}

/// URL/client metadata for connect/refresh. Shared headers are stripped even
/// from a company record (a registry mode change may precede store updates).
/// Shared-token consumers must use `load_company_credentials` instead.
pub fn load_definition(home: &Path, server: &str) -> Result<CompanyDefinition, String> {
    let record = get(home, server)?.ok_or("remote MCP company definition missing")?;
    let mut definition = open(home, &record)?.definition;
    definition.headers.clear();
    Ok(definition)
}

/// Company sign-in preserves administrator-configured headers even before the
/// first token exists. Never use this accessor for a member authorization.
pub(crate) fn load_company_definition(home: &Path, server: &str) -> Result<CompanyDefinition, String> {
    let record = get(home, server)?.ok_or("remote MCP company definition missing")?;
    if record.auth_mode != AuthMode::Company { return Err("company authentication required".into()); }
    Ok(open(home, &record)?.definition)
}

/// Only the company-auth lane may retrieve a shared credential. Pass the live
/// registry's mode; a stale company record cannot override member mode. This
/// function never consults legacy agent records or a member record.
pub fn load_company_credentials(home: &Path, server: &str, auth_mode: AuthMode) -> Result<CompanySecrets, String> {
    load_company_connection(home, server, auth_mode).map(|(_, secrets)| secrets)
}

/// Return authenticated metadata and tokens from the same sealed snapshot.
pub(super) fn load_company_connection(home: &Path, server: &str, auth_mode: AuthMode)
    -> Result<(CompanyServerRecord, CompanySecrets), String>
{
    if auth_mode != AuthMode::Company { return Err("shared remote MCP credentials are not allowed".into()); }
    let record = get(home, server)?.ok_or("remote MCP company definition missing")?;
    if record.auth_mode != AuthMode::Company || record.status != ConnStatus::Connected {
        return Err("remote MCP company credentials unavailable".into());
    }
    let secrets = open(home, &record)?;
    Ok((record, secrets))
}

/// Refresh commits only to the exact sealed row it read. Disconnect/reconnect,
/// mode changes and definition replacements cannot resurrect an old grant.
pub(super) fn update_if_current(home: &Path, expected: &CompanyServerRecord,
    update: impl FnOnce(&mut CompanyServerRecord, &mut CompanySecrets)) -> Result<bool, String>
{
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<CompanyServerRecord>| {
        validate_records(list)?;
        let Some(record) = list.iter_mut().find(|r| r.server == expected.server) else { return Ok((false, false)); };
        if record.secret_enc != expected.secret_enc || record.auth_mode != AuthMode::Company
            || record.status != ConnStatus::Connected { return Ok((false, false)); }
        let mut secrets = open(home, record)?;
        update(record, &mut secrets);
        record.updated_at = now_rfc3339();
        record.validate()?;
        validate_secrets(record, &secrets)?;
        record.secret_enc = scoped_store::seal(home, &record.aad()?, &secrets)?;
        Ok((true, true))
    })
}

/// Only removes the definition. Company removal callers must first revoke
/// member grants via `connect::disconnect_members_for_server`.
pub fn remove(home: &Path, server: &str) -> Result<bool, String> {
    scoped_store::validate_server(server)?;
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<CompanyServerRecord>| {
        validate_records(list)?;
        let before = list.len();
        list.retain(|r| r.server != server);
        let changed = before != list.len();
        Ok((changed, changed))
    })
}

#[cfg(test)]
#[path = "company_store_tests.rs"]
mod tests;
