//! Dashboard-only OAuth for company definitions and per-person grants. Callback
//! receipt only stages a code; a verified initiating session must publish it.
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Mutex, OnceLock}, time::Instant};
use duduclaw_core::company_tools::{self, AuthMode, CompanyTools, SourceKind, Unreadable};
use serde_json::{json, Value};
use zeroize::Zeroizing;
use super::{company_store::{self, CompanyDefinition, CompanySecrets, CompanyServerRecord, OAuthClientDefinition},
    member_store::{self, MemberSecrets, MemberServerRecord}, connect, oauth, store::{AuthKind, ConnStatus}, url_policy};

pub const CALLBACK_PATH: &str = "/oauth/company-tool/callback";
pub const REFUSED: &str = "工具連線已失效或無法確認，請重新登入並連線。";

#[derive(Clone)]
struct Pending {
    home: PathBuf, user: String, session: String, server: String, mode: AuthMode,
    definition_stamp: String, source_stamp: String, created: Instant,
    verifier: Zeroizing<String>, redirect: String, dashboard: String, paste: bool,
    issuer_required: bool, client: OAuthClientDefinition,
    code: Option<Zeroizing<String>>, exchanging: bool,
}
fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static MAP: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}
fn err(_: impl std::fmt::Display) -> String { REFUSED.into() }
fn creds(client: &OAuthClientDefinition) -> oauth::ClientCredentials {
    oauth::ClientCredentials { client_id: client.client_id.to_string(),
        client_secret: client.client_secret.as_ref().map(|s| s.to_string()),
        token_endpoint_auth: client.token_endpoint_auth.clone() }
}
fn source(home: &Path, server: &str, mode: AuthMode) -> Result<company_tools::ToolSource, String> {
    let source = CompanyTools::load(home).map_err(err)?.source(server).map_err(err)?.ok_or(REFUSED)?;
    if !source.enabled || source.kind != SourceKind::Remote || source.auth_mode != mode { return Err(REFUSED.into()); }
    Ok(source)
}

/// Registration happens once, before publishing the company source. No token
/// or client supplied by a member is accepted by the self-service RPCs.
pub async fn prepare(home: &Path, server: &str, mode: AuthMode, definition: &Value,
    origin: &str, allowed: &[String]) -> Result<(CompanyServerRecord, CompanySecrets), String>
{
    let auth: AuthKind = serde_json::from_value(definition.get("auth").cloned().unwrap_or(json!("oauth"))).map_err(err)?;
    if (mode == AuthMode::Member && auth != AuthKind::Oauth)
        || (mode == AuthMode::None && auth != AuthKind::None) { return Err(REFUSED.into()); }
    let url = url_policy::validate_remote_url(definition["url"].as_str().ok_or(REFUSED)?).map_err(err)?;
    let policy = url_policy::OutboundPolicy::for_mcp_url(&url);
    if crate::google_oauth_policy::is_google_oauth_route("remote_mcp", url.as_str(), url.as_str(), url.as_str(), std::iter::empty::<&str>()) {
        return Err("Google 工具請使用 Google 個人連線。".into());
    }
    let headers: HashMap<String, String> = match definition.get("headers") {
        Some(value) => serde_json::from_value(value.clone()).map_err(err)?, None => HashMap::new(),
    };
    if mode != AuthMode::Company && (!headers.is_empty() || definition.get("bearer_token").is_some()) { return Err(REFUSED.into()); }
    let mut secrets = CompanySecrets { definition: CompanyDefinition {
        url: Zeroizing::new(url.to_string()), oauth: None,
        headers: headers.into_iter().map(|(k, v)| (k, Zeroizing::new(v))).collect(),
    }, ..Default::default() };
    let mut record = CompanyServerRecord::new(server, mode, auth);
    record.server_stream = definition.get("server_stream").and_then(Value::as_bool).unwrap_or(false);
    match auth {
        AuthKind::Oauth => {
            let (plan, _) = connect::dashboard_redirect_plan(home, origin, allowed, CALLBACK_PATH).map_err(err)?;
            let disc = oauth::discover(&url, policy).await.map_err(err)?;
            if crate::google_oauth_policy::is_google_oauth_route("remote_mcp", &disc.metadata.issuer,
                disc.metadata.authorization_endpoint.as_str(), disc.metadata.token_endpoint.as_str(),
                disc.scope.as_deref().unwrap_or("").split_whitespace()) { return Err(REFUSED.into()); }
            let client = if let Some(id) = definition.get("client_id").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                let secret = definition.get("client_secret").and_then(Value::as_str).map(str::to_string);
                oauth::ClientCredentials { client_id: id.into(), token_endpoint_auth: oauth::auth_method_for_supplied(&disc.metadata, secret.is_some()), client_secret: secret }
            } else {
                oauth::register_client_preferred(&disc.metadata, plan.redirect_uri(), disc.scope.as_deref(), policy,
                    oauth::configured_client_metadata_url(home).map_err(err)?.as_deref()).await.map_err(err)?
            };
            secrets.definition.oauth = Some(OAuthClientDefinition {
                issuer: Zeroizing::new(disc.metadata.issuer), token_endpoint: Zeroizing::new(disc.metadata.token_endpoint.to_string()),
                client_id: Zeroizing::new(client.client_id), client_secret: client.client_secret.map(Zeroizing::new),
                token_endpoint_auth: client.token_endpoint_auth, resource: Zeroizing::new(disc.resource), scope: disc.scope.map(Zeroizing::new),
                revocation_endpoint: disc.metadata.revocation_endpoint.map(|u| Zeroizing::new(u.to_string())),
                redirect_uri: Some(plan.redirect_uri().into()),
            });
        }
        AuthKind::Bearer => {
            let token = definition["bearer_token"].as_str().filter(|s| !s.is_empty() && s.len() <= 8192 && !s.chars().any(char::is_control)).ok_or(REFUSED)?;
            secrets.bearer = Some(Zeroizing::new(token.into()));
            record.status = ConnStatus::Connected;
        }
        AuthKind::None => record.status = ConnStatus::Connected,
    }
    Ok((record, secrets))
}

pub async fn start(home: &Path, user: &str, session: &str, server: &str, mode: AuthMode,
    origin: &str, allowed: &[String]) -> Result<Value, String>
{
    let _grant_lease = crate::google_personal::grants::acquire(home).await.map_err(err)?;
    let source = source(home, server, mode)?;
    let record = company_store::get(home, server).map_err(err)?.ok_or(REFUSED)?;
    if record.auth_mode != mode { return Err(REFUSED.into()); }
    let definition = company_store::load_definition(home, server).map_err(err)?;
    let client = definition.oauth.ok_or(REFUSED)?;
    let (plan, dashboard) = connect::dashboard_redirect_plan(home, origin, allowed, CALLBACK_PATH).map_err(err)?;
    if client.redirect_uri.as_deref() != Some(plan.redirect_uri()) {
        return Err("請使用公司設定的控制台網址連線；若網址已改變，請管理員重新登記工具。".into());
    }
    let url = url_policy::validate_remote_url(&definition.url).map_err(err)?;
    let disc = oauth::discover(&url, url_policy::OutboundPolicy::for_mcp_url(&url)).await.map_err(err)?;
    if disc.metadata.issuer != client.issuer.as_str() || disc.metadata.token_endpoint.as_str() != client.token_endpoint.as_str()
        || disc.resource != client.resource.as_str()
        || crate::google_oauth_policy::is_google_oauth_route("remote_mcp", &disc.metadata.issuer,
            disc.metadata.authorization_endpoint.as_str(), disc.metadata.token_endpoint.as_str(),
            client.scope.as_ref().map(|s| s.as_str()).unwrap_or("").split_whitespace()) { return Err(REFUSED.into()); }
    let (verifier, challenge) = oauth::pkce_pair();
    let state = oauth::random_state();
    let authorize_url = oauth::build_authorize_url(&disc.metadata, &client.client_id, plan.redirect_uri(), &challenge,
        &state, &client.resource, client.scope.as_ref().map(|s| s.as_str()));
    let paste = matches!(plan, connect::RedirectPlan::Paste { .. });
    let redirect = plan.redirect_uri().to_string();
    // Registry lease makes insertion atomic with remove/disable/auth changes.
    let _lease = company_tools::authority::transport_lease(home).map_err(err)?;
    if self::source(home, server, mode)?.updated_at != source.updated_at
        || company_store::get(home, server).map_err(err)?.is_none_or(|r| r.secret_enc != record.secret_enc) { return Err(REFUSED.into()); }
    let mut map = pending().lock().map_err(err)?;
    map.retain(|_, p| p.created.elapsed() < connect::PENDING_TTL
        && !(p.home == home && p.user == user && p.server == server));
    if map.len() >= 128 { return Err(REFUSED.into()); }
    map.insert(state.clone(), Pending { home: home.into(), user: user.into(), session: session.into(), server: server.into(), mode,
        definition_stamp: record.secret_enc, source_stamp: source.updated_at, created: Instant::now(), verifier: Zeroizing::new(verifier),
        redirect: redirect.clone(), dashboard, paste, issuer_required: disc.metadata.authorization_response_iss_parameter_supported,
        client, code: None, exchanging: false });
    Ok(json!({"state":state,"authorize_url":authorize_url.as_str(),"redirect_uri":redirect,"completion":if paste {"paste"} else {"redirect"}}))
}

fn bound(p: &Pending, home: &Path, user: &str, session: &str, server: &str, mode: AuthMode) -> bool {
    p.home == home && p.user == user && p.session == session && p.server == server && p.mode == mode
        && p.created.elapsed() < connect::PENDING_TTL
}

/// Callback is deliberately unauthenticated but cannot exchange a token.
/// Only the initiating dashboard session can consume its staged code.
pub fn receive(home: &Path, state: &str, code: &str, issuer: Option<&str>) -> Result<(String, bool, AuthMode, String), String> {
    if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control) { return Err(REFUSED.into()); }
    let mut map = pending().lock().map_err(err)?;
    let p = map.get_mut(state).ok_or(REFUSED)?;
    if p.home != home || p.created.elapsed() >= connect::PENDING_TTL || p.code.is_some() || p.exchanging { return Err(REFUSED.into()); }
    oauth::validate_response_issuer(&p.client.issuer, p.issuer_required, issuer).map_err(err)?;
    p.code = Some(Zeroizing::new(code.into()));
    Ok((p.dashboard.clone(), p.paste, p.mode, p.server.clone()))
}

pub fn receive_paste(home: &Path, user: &str, session: &str, server: &str, mode: AuthMode, raw: &str) -> Result<String, String> {
    if raw.len() > 8192 { return Err(REFUSED.into()); }
    let mut url = url::Url::parse(raw).map_err(err)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() { return Err(REFUSED.into()); }
    let mut values = HashMap::new();
    for (key, value) in url.query_pairs() {
        if values.insert(key.into_owned(), value.into_owned()).is_some() { return Err(REFUSED.into()); }
    }
    if values.contains_key("error") { return Err(REFUSED.into()); }
    let state = values.get("state").ok_or(REFUSED)?;
    let code = values.get("code").ok_or(REFUSED)?;
    url.set_query(None);
    {
        let map = pending().lock().map_err(err)?;
        let p = map.get(state).ok_or(REFUSED)?;
        if !bound(p, home, user, session, server, mode) || !p.paste
            || url::Url::parse(&p.redirect).map_err(err)? != url { return Err(REFUSED.into()); }
    }
    receive(home, state, code, values.get("iss").map(String::as_str))?;
    Ok(state.clone())
}

/// The caller rechecks live account/session/chat access in `publish`, after
/// network I/O. Pending cancellation is checked in the final registry write.
pub async fn finish(home: &Path, user: &str, session: &str, server: &str, mode: AuthMode, state: &str,
    publish: impl FnOnce() -> Result<(), String> + Send + 'static,
    authorize: impl std::future::Future<Output = Result<(), String>>) -> Result<Value, String>
{
    let p = {
        let mut map = pending().lock().map_err(err)?;
        let p = map.get_mut(state).ok_or(REFUSED)?;
        if !bound(p, home, user, session, server, mode) || p.exchanging || p.code.is_none() { return Err(REFUSED.into()); }
        p.exchanging = true;
        p.clone()
    };
    let _grant_lease = crate::google_personal::grants::acquire(home).await.map_err(err)?;
    if source(home, server, mode)?.updated_at != p.source_stamp
        || company_store::get(home, server).map_err(err)?.is_none_or(|r| r.secret_enc != p.definition_stamp) {
        return Err(REFUSED.into());
    }
    let definition = if mode == AuthMode::Company {
        company_store::load_company_definition(home, server).map_err(err)?
    } else { company_store::load_definition(home, server).map_err(err)? };
    let url = url_policy::validate_remote_url(&definition.url).map_err(err)?;
    let fresh = oauth::exchange_code(&url::Url::parse(&p.client.token_endpoint).map_err(err)?,
        url_policy::OutboundPolicy::for_mcp_url(&url), &creds(&p.client), p.code.as_deref().ok_or(REFUSED)?,
        &p.verifier, &p.redirect, &p.client.resource).await.map_err(err)?;
    let expiry = fresh.expires_at;
    let tokens = MemberSecrets { access_token: Zeroizing::new(fresh.access_token),
        refresh_token: fresh.refresh_token.map(Zeroizing::new), scope: fresh.scope.map(Zeroizing::new) };
    let cleanup = tokens.clone();
    let accepted = authorize.await;
    let result = if let Err(error) = accepted { Err(error) } else {
        let (home, user, session, server, state, p) = (home.to_path_buf(), user.to_owned(), session.to_owned(), server.to_owned(), state.to_owned(), p.clone());
        tokio::task::spawn_blocking(move || company_tools::store::write(&home, |writer| {
        let (home, user, session, server, state) = (home.as_path(), user.as_str(), session.as_str(), server.as_str(), state.as_str());
        publish().map_err(Unreadable)?;
        let current = writer.source(server)?.ok_or_else(|| Unreadable(REFUSED.into()))?;
        let mut record = company_store::get(home, server).map_err(Unreadable)?.ok_or_else(|| Unreadable(REFUSED.into()))?;
        if !current.enabled || current.auth_mode != mode || current.updated_at != p.source_stamp
            || current.kind != SourceKind::Remote || record.secret_enc != p.definition_stamp { return Err(Unreadable(REFUSED.into())); }
        let mut map = pending().lock().map_err(|_| Unreadable(REFUSED.into()))?;
        if !map.get(state).is_some_and(|p| bound(p, home, user, session, server, mode) && p.exchanging) { return Err(Unreadable(REFUSED.into())); }
        map.remove(state);
        if mode == AuthMode::Member {
            // A reconnect is a fresh authorization, never an implicit consent.
            writer.clear_member_consents(user, server)?;
            member_store::upsert(home, MemberServerRecord::new(user, server, expiry), &tokens).map_err(Unreadable)?;
        } else {
            record.status = ConnStatus::Connected;
            record.access_expires_at = expiry;
            record.updated_at = super::store::now_rfc3339();
            company_store::upsert(home, record, &CompanySecrets { definition, bearer: None, oauth_tokens: Some(tokens.clone()) }).map_err(Unreadable)?;
        }
        Ok(())
        })).await.map_err(err)?.map_err(err)
    };
    if let Err(error) = result {
        let target = p.client.revocation_endpoint.as_ref().and_then(|endpoint| connect::make_revocation_target(
            url.as_str(), endpoint, &p.client.client_id, p.client.client_secret.as_ref().map(|s| s.as_str()),
            &p.client.token_endpoint_auth, &cleanup.access_token, cleanup.refresh_token.as_ref().map(|s| s.as_str())));
        revoke(target).await;
        return Err(error);
    }
    Ok(json!({"connected":true,"server":server}))
}

/// Called while holding the registry writer lock, in the same order as finish.
pub fn cancel(home: &Path, user: Option<&str>, server: &str) {
    pending().lock().unwrap_or_else(|e| e.into_inner()).retain(|_, p|
        p.home != home || p.server != server || user.is_some_and(|u| p.user != u));
}

/// Non-Google member grants use the advertised RFC 7009 endpoint. A 200 means
/// the endpoint accepted revocation, never proof about a hidden upstream grant.
pub async fn revoke(target: Option<connect::RevocationTarget>) -> &'static str {
    let Some(target) = target else { return "not_advertised"; };
    if crate::google_oauth_policy::is_google_oauth_route("remote_mcp", target.endpoint.as_str(),
        target.endpoint.as_str(), target.endpoint.as_str(), std::iter::empty::<&str>()) {
        return "local_only_unknown_grant";
    }
    match oauth::revoke_token(&target.endpoint, target.policy, &target.creds, &target.token, target.hint).await {
        Ok(200) => "accepted", _ => "failed",
    }
}
