//! Gateway-only member grant delivery. The listener supplies the authenticated
//! RunRecord; no user/principal claim is accepted from a bridge request.
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Mutex, OnceLock}, time::{Duration, Instant}};
use duduclaw_core::{company_tools::{AuthMode, CompanyTools, SourceKind}, run_credential::{self, RunCredential}};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;
use crate::run_identity::{Principal, RunRecord};
use super::{company_store, member_store, scoped_auth, store::ConnStatus, connect::{AuthError, UpstreamAuth}};


pub(crate) const CONNECT_ACCOUNT: &str = "這個工具要用你自己的帳號。請到『我的連線 → 工具帳號』連線，並允許這位 AI 員工使用。";
const CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub agent: String,
    pub server: String,
    #[serde(default)]
    pub force_refresh: bool,
    pub seen_digest: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Grant {
    pub authorization: Zeroizing<String>,
    pub expires_at: Option<i64>,
}
type Key = (PathBuf, String, String);
struct Cached { stamp: String, at: Instant, grant: Grant }
fn cache() -> &'static Mutex<HashMap<Key, Cached>> {
    static CACHE: OnceLock<Mutex<HashMap<Key, Cached>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}
pub(crate) fn invalidate(home: &Path, user: Option<&str>, server: &str) {
    if let Ok(mut cache) = cache().lock() {
        cache.retain(|(h, u, s), _| h != home || s != server || user.is_some_and(|user| user != u));
    }
}
fn record_stamp(record: &member_store::MemberServerRecord) -> Result<String, &'static str> {
    // Include authenticated metadata, not only ciphertext: altered status/expiry
    // must not bypass AEAD verification through a cache hit.
    serde_json::to_string(record).map(|s| scoped_auth::digest(&s)).map_err(|_| "not_connected")
}
fn load_grant(home: &Path, user: &str, server: &str) -> Result<Grant, &'static str> {
    let record = member_store::get(home, user, server).map_err(|_| "not_connected")?.ok_or("not_connected")?;
    if record.status != ConnStatus::Connected { invalidate(home, Some(user), server); return Err("not_connected"); }
    let stamp = record_stamp(&record)?;
    let key = (home.to_owned(), user.to_owned(), server.to_owned());
    let mut cache = cache().lock().map_err(|_| "not_connected")?;
    cache.retain(|_, c| c.at.elapsed() < CACHE_TTL);
    if let Some(c) = cache.get(&key).filter(|c| c.stamp == stamp) { return Ok(c.grant.clone()); }
    let tokens = member_store::open(home, &record).map_err(|_| "not_connected")?;
    let grant = Grant { authorization: scoped_auth::authorization(&tokens), expires_at: record.access_expires_at };
    if cache.len() >= MAX_ENTRIES { cache.clear(); }
    cache.insert(key, Cached { stamp, at: Instant::now(), grant: grant.clone() });
    Ok(grant)
}

pub(crate) fn authorize<'a>(home: &Path, run: &'a RunRecord, request: &Request) -> Result<&'a str, &'static str> {
    // T5 applies to the native protected host even without a spawnd install.
    if duduclaw_core::protected_mode::active() { return Err("protected_mode"); }
    super::store::validate_ids(&request.agent, &request.server).map_err(|_| "registry")?;
    if run.agent_id != request.agent { return Err("agent_mismatch"); }
    let Principal::Human { user_id } = &run.principal else { return Err("no_person"); };
    // Defense in depth against an accidentally mapped visitor registration.
    if crate::knowledge::turn_requesters::lookup(&run.agent_id, &run.turn_id).is_some_and(|who|
        matches!(who, duduclaw_knowledge::requester::RequesterIdentity::ChannelUser { channel, .. }
            if duduclaw_knowledge::requester::is_public_visitor_channel(&channel))) { return Err("no_person"); }
    let registry = CompanyTools::load(home).map_err(|_| "registry")?;
    let source = registry.source(&request.server).map_err(|_| "registry")?.ok_or("registry")?;
    if !source.enabled || source.kind != SourceKind::Remote || source.auth_mode != AuthMode::Member { return Err("registry"); }
    if !registry.assigned_agents(&request.server).map_err(|_| "registry")?.contains(&run.agent_id) { return Err("not_assigned"); }
    let db = duduclaw_auth::UserDb::open_read_only(&home.join("users.db")).map_err(|_| "inactive")?;
    let user = db.get_user(user_id).map_err(|_| "inactive")?.ok_or("inactive")?;
    if user.status != duduclaw_auth::UserStatus::Active || user.must_change_password { return Err("inactive"); }
    if !registry.consented_agents(user_id, &request.server).map_err(|_| "registry")?.contains(&run.agent_id) { return Err("no_consent"); }
    Ok(user_id)
}

// Bounded refusal suppression and first-issue tracking. Never store a token.
fn audits() -> &'static Mutex<HashMap<String, Instant>> {
    static AUDITS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    AUDITS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn audit_once(home: &Path, run: &RunRecord, server: &str, reason: Option<&str>) {
    let user = match &run.principal { Principal::Human { user_id } => Some(user_id.as_str()), _ => None };
    let key = serde_json::to_string(&(home, user, &run.agent_id, server, reason,
        reason.is_none().then_some((&run.turn_id, &run.runtime, run.issued_at_exact)))).unwrap_or_default();
    let mut map = match audits().lock() { Ok(map) => map, Err(_) => return };
    let now = Instant::now();
    map.retain(|_, until| *until > now);
    if map.contains_key(&key) || map.len() >= 8192 { return; }
    let ttl = if reason.is_some() { 60 } else { run.expires_at.saturating_sub(chrono::Utc::now().timestamp().max(0) as u64).min(21660) };
    map.insert(key, now + Duration::from_secs(ttl));
    drop(map);
    let event = if reason.is_some() { "member_tool_credential_refused" } else { "member_tool_credential_issued" };
    super::audit(home, event, &run.agent_id, json!({"user":user,"agent":run.agent_id,"server":server,"reason":reason,"runtime":run.runtime}));
}

pub(crate) async fn deliver(home: &Path, run: &RunRecord, request: Request, live: &impl Fn() -> bool)
    -> Result<Grant, &'static str>
{
    let result = deliver_inner(home, run, &request, live).await;
    audit_once(home, run, &request.server, result.as_ref().err().copied());
    result
}
async fn deliver_inner(home: &Path, run: &RunRecord, request: &Request, live: &impl Fn() -> bool)
    -> Result<Grant, &'static str>
{
    if !live() { return Err("inactive"); }
    let user = authorize(home, run, request)?;
    if request.seen_digest.as_ref().is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("not_connected");
    }
    let current = load_grant(home, user, &request.server)?;
    if request.force_refresh || scoped_auth::expiring(current.expires_at) {
        let _lock = scoped_auth::refresh_lock(home, "member", user, &request.server).await.map_err(|_| "not_connected")?;
        if !live() { return Err("inactive"); }
        authorize(home, run, request)?;
        let (record, tokens) = member_store::load_connected(home, user, &request.server).map_err(|_| "not_connected")?;
        let changed = request.seen_digest.as_deref().is_some_and(|seen| seen != scoped_auth::digest(&scoped_auth::authorization(&tokens)));
        if scoped_auth::expiring(record.access_expires_at) || (request.force_refresh && !changed) {
            let definition_record = company_store::get(home, &request.server).map_err(|_| "registry")?.ok_or("registry")?;
            let definition = company_store::load_definition(home, &request.server).map_err(|_| "registry")?;
            let refreshed = scoped_auth::refresh(&definition, &tokens).await;
            if !live() { return Err("inactive"); }
            authorize(home, run, request)?;
            if company_store::get(home, &request.server).map_err(|_| "registry")?
                .is_none_or(|now| now.secret_enc != definition_record.secret_enc) { return Err("registry"); }
            let (next, expiry) = match refreshed {
                Ok(next) => next,
                Err(super::oauth::TokenError::InvalidGrant(_)) => {
                    member_store::update(home, user, &request.server, |r, _| {
                        if r.secret_enc != record.secret_enc { return Ok(false); }
                        r.status = ConnStatus::NeedsReauth; Ok(true)
                    }).map_err(|_| "not_connected")?;
                    invalidate(home, Some(user), &request.server);
                    return Err("not_connected");
                },
                Err(_) => return Err("not_connected"),
            };
            let updated = member_store::update(home, user, &request.server, |r, tokens| {
                if r.status != ConnStatus::Connected || r.secret_enc != record.secret_enc { return Ok(false); }
                *tokens = next; r.access_expires_at = expiry; Ok(true)
            }).map_err(|_| "not_connected")?;
            invalidate(home, Some(user), &request.server);
            if !updated { return Err("not_connected"); }
        }
    }
    if !live() { return Err("inactive"); }
    authorize(home, run, request)?;
    let grant = load_grant(home, user, &request.server)?;
    if scoped_auth::expiring(grant.expires_at) { return Err("not_connected"); }
    Ok(grant)
}

/// A dedicated capability read once from the gateway-owned stdin bootstrap.
/// Run credentials in the environment cannot authorize this route.
pub(crate) struct BridgeCredential {
    credential: RunCredential,
    endpoint: String,
    server_identity: String,
}
impl BridgeCredential {
    pub(crate) async fn from_bootstrap(input: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<Self> {
        let mut value = tokio::time::timeout(run_credential::ipc::TIMEOUT,
            run_credential::ipc::read_frame(input, run_credential::ipc::MAX_REQUEST)).await.ok()?.ok()?;
        let credential = match value.get_mut("credential").map(serde_json::Value::take)? {
            serde_json::Value::String(raw) => raw, _ => return None,
        };
        // Parse first so every failure wipes the proof.
        let credential = RunCredential::parse(credential)?;
        let endpoint = value["endpoint"].as_str()?.to_owned();
        let server_identity = value["server_identity"].as_str()?.to_owned();
        run_credential::ipc::endpoint_path(&endpoint)?;
        run_credential::ipc::server_identity(&server_identity)?;
        Some(Self { credential, endpoint, server_identity })
    }
    #[cfg(test)]
    pub(crate) fn from_values(credential: String, endpoint: String, server_identity: String) -> Option<Self> {
        let credential = RunCredential::parse(credential)?;
        run_credential::ipc::endpoint_path(&endpoint)?;
        run_credential::ipc::server_identity(&server_identity)?;
        Some(Self { credential, endpoint, server_identity })
    }
    pub(crate) async fn auth(&self, home: &Path, agent: &str, server: &str, force: bool, seen: Option<&str>) -> Result<UpstreamAuth, AuthError> {
        let denied = || AuthError::MemberRequired;
        if duduclaw_core::protected_mode::active() { return Err(denied()); }
        let mut request = json!({"version":1,"operation":crate::run_identity::MEMBER_CREDENTIAL_ROUTE,
            "credential":self.credential.expose(),"params":{"agent":agent,"server":server,"force_refresh":force,
                "seen_digest":seen.map(scoped_auth::digest)}});
        let response = run_credential::ipc::request_with_timeout(&self.endpoint, &self.server_identity, &request, Duration::from_secs(30)).await;
        if let Some(serde_json::Value::String(value)) = request.get_mut("credential") { zeroize::Zeroize::zeroize(value); }
        let mut response = response.map_err(|_| denied())?;
        let authorization = response.get_mut("authorization").map(serde_json::Value::take)
            .and_then(|v| match v { serde_json::Value::String(s) => Some(Zeroizing::new(s)), _ => None }).ok_or_else(denied)?;
        if response["active"] != true || !authorization.strip_prefix("Bearer ").is_some_and(|v| !v.is_empty())
            || authorization.contains(self.credential.expose()) { return Err(denied()); }
        let expires_at = match response.get("expires_at") { Some(serde_json::Value::Null) => None,
            Some(value) => Some(value.as_i64().ok_or_else(denied)?), None => return Err(denied()) };
        if expires_at.is_some_and(|e| e <= chrono::Utc::now().timestamp()) { return Err(denied()); }
        // This accessor strips shared headers; no shared-token accessor is used.
        let definition = company_store::load_definition(home, server).map_err(|_| denied())?;
        let url = super::url_policy::validate_remote_url(&definition.url).map_err(|_| denied())?;
        Ok(UpstreamAuth { url, authorization: Some(authorization.to_string()), expires_at, headers: vec![] })
    }
}

#[cfg(test)]
pub(crate) mod tests;
