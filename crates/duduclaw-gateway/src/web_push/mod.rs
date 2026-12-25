//! Optional Web Push consumer for the durable dashboard member Inbox.
mod store;
mod transport;

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    future::Future,
    io::Read,
    net::IpAddr,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use duduclaw_auth::{UserDb, UserStatus};
use jsonwebtoken::EncodingKey;
use openssl::{bn::BigNumContext, ec::PointConversionForm, nid::Nid, pkey::PKey};
use ring::hmac;
use rusqlite::TransactionBehavior;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, authenticate_jwt, check_refresh_rate_limit, extract_bearer_token};
use crate::channel_reply::ReplyContext;
use crate::handlers::member_notifications_rpc::{PushScope, admit_push};

const UNAVAILABLE: &str = "web push unavailable";
const VAPID_FILE: &str = "vapid.pem";
const LOGIN_LIMIT: i64 = 7 * 86400;
const UNAUTH_RATE_WINDOW: Duration = Duration::from_secs(60);
const UNAUTH_RATE_MAX: u32 = 30;
const UNAUTH_RATE_MAX_PEERS: usize = 10_000;

static UNAUTH_RATE_LIMITER: LazyLock<Mutex<HashMap<IpAddr, (Instant, u32)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn check_unauth_rate_limit(ip: IpAddr) -> bool {
    let Ok(mut peers) = UNAUTH_RATE_LIMITER.lock() else {
        return false;
    };
    let ip = super::login_throttle_ip(ip.to_canonical());
    let now = Instant::now();
    if peers.len() >= UNAUTH_RATE_MAX_PEERS && !peers.contains_key(&ip) {
        peers.retain(|_, (start, _)| now.duration_since(*start) < UNAUTH_RATE_WINDOW);
        if peers.len() >= UNAUTH_RATE_MAX_PEERS {
            return false;
        }
    }
    let (start, count) = peers.entry(ip).or_insert((now, 0));
    if now.duration_since(*start) >= UNAUTH_RATE_WINDOW {
        *start = now;
        *count = 0;
    }
    if *count >= UNAUTH_RATE_MAX {
        return false;
    }
    *count += 1;
    true
}

struct Config {
    base: url::Url,
    public_key: String,
    signing_key: EncodingKey,
    cleanup_key: hmac::Key,
}

impl Config {
    fn lock_current(&self, home: &Path) -> Result<File, &'static str> {
        // Same sidecar as normal Dashboard/CLI config writers. Never wait
        // while holding an Inbox or users.db reservation.
        let guard = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(home.join("config.toml.lock")).map_err(|_| UNAVAILABLE)?;
        fs2::FileExt::try_lock_shared(&guard).map_err(|_| UNAVAILABLE)?;
        let current = Self::load(home)?;
        if current.base != self.base || current.public_key != self.public_key {
            return Err(UNAVAILABLE);
        }
        Ok(guard)
    }

    fn base(home: &Path) -> Result<url::Url, &'static str> {
        crate::deep_link::configured_public_base(home).ok().flatten()
            .filter(|url| url.scheme() == "https")
            .ok_or(UNAVAILABLE)
    }

    fn load(home: &Path) -> Result<Self, &'static str> {
        let base = Self::base(home)?;
        let root = crate::fs_safe::SafeDir::open_nofollow(home, false).map_err(|_| UNAVAILABLE)?;
        let dir = root.private_child_dir("web-push", false).map_err(|_| UNAVAILABLE)?.ok_or(UNAVAILABLE)?;
        let file = dir.open_read_checked(VAPID_FILE, true).map_err(|_| UNAVAILABLE)?.ok_or(UNAVAILABLE)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata().map_err(|_| UNAVAILABLE)?;
            if meta.uid() != nix::unistd::geteuid().as_raw()
                || meta.mode() & 0o7777 != 0o600
                || dir.metadata().map_err(|_| UNAVAILABLE)?.mode() & 0o7777 != 0o700
            {
                return Err(UNAVAILABLE);
            }
            #[cfg(target_os = "macos")]
            {
                use duduclaw_core::identity_token::reject_macos_acl;
                reject_macos_acl(&std::fs::File::from(dir.duplicate_fd().map_err(|_| UNAVAILABLE)?))
                    .map_err(|_| UNAVAILABLE)?;
                reject_macos_acl(&file).map_err(|_| UNAVAILABLE)?;
            }
        }
        #[cfg(windows)]
        {
            use duduclaw_core::windows_sqlite_security::*;
            let user = token_information(windows_sys::Win32::Security::TokenUser).map_err(|_| UNAVAILABLE)?;
            validate_entry(&file, false).map_err(|_| UNAVAILABLE)?;
            validate_security(&file, &user, true).map_err(|_| UNAVAILABLE)?;
        }
        #[cfg(not(any(unix, windows)))]
        return Err(UNAVAILABLE);
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        file.take(4097).read_to_end(&mut bytes).map_err(|_| UNAVAILABLE)?;
        if bytes.len() > 4096 {
            return Err(UNAVAILABLE);
        }
        let pkey = PKey::private_key_from_pem_passphrase(&bytes, b"").map_err(|_| UNAVAILABLE)?;
        let ec = pkey.ec_key().map_err(|_| UNAVAILABLE)?;
        if ec.group().curve_name() != Some(Nid::X9_62_PRIME256V1) || ec.check_key().is_err() {
            return Err(UNAVAILABLE);
        }
        let mut context = BigNumContext::new().map_err(|_| UNAVAILABLE)?;
        let public = ec.public_key().to_bytes(ec.group(), PointConversionForm::UNCOMPRESSED, &mut context)
            .map_err(|_| UNAVAILABLE)?;
        let pkcs8 = zeroize::Zeroizing::new(pkey.private_key_to_pkcs8().map_err(|_| UNAVAILABLE)?);
        let scalar = zeroize::Zeroizing::new(ec.private_key().to_vec());
        let salt = ring::hkdf::Salt::new(ring::hkdf::HKDF_SHA256, b"DuDuClaw Web Push cleanup v1");
        let context = [b"device revocation capability".as_slice()];
        let prk = salt.extract(&scalar);
        let cleanup_key = hmac::Key::from(prk.expand(&context, hmac::HMAC_SHA256).map_err(|_| UNAVAILABLE)?);
        Ok(Self {
            base, public_key: URL_SAFE_NO_PAD.encode(public), signing_key: EncodingKey::from_ec_der(&pkcs8), cleanup_key,
        })
    }

    fn cleanup_proof(&self, device: &str) -> CleanupProof {
        // The ID is generated by the Gateway, never chosen by the caller.
        // Reissue the same capability after a lost response without storing it.
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        bytes.as_mut().copy_from_slice(hmac::sign(&self.cleanup_key, device.as_bytes()).as_ref());
        CleanupProof(bytes)
    }
}

struct Identity<'a> {
    tenant: &'a str,
    member: &'a str,
    session: &'a str,
    epoch: u64,
    department: Option<&'a str>,
}

struct DeviceKeys {
    endpoint: String,
    p256dh: Vec<u8>,
    auth: Vec<u8>,
}

struct CleanupProof(zeroize::Zeroizing<[u8; 32]>);

impl CleanupProof {
    fn parse(encoded: &str) -> Option<Self> {
        if encoded.len() != 43 {
            return None;
        }
        let decoded = zeroize::Zeroizing::new(URL_SAFE_NO_PAD.decode(encoded).ok()?);
        if decoded.len() != 32 {
            return None;
        }
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        bytes.as_mut().copy_from_slice(decoded.as_slice());
        Some(Self(bytes))
    }

    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.as_ref())
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Status { id: Option<String> },
    Reserve { attempt: String },
    Activate { id: String, attempt: String, endpoint: String, p256dh: String, auth: String, expiration_time: Option<i64> },
    Revoke { id: String, proof: String, scope: String },
    Verify { id: String, proof: String, scope: String },
    Retire { scope: String },
}

fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id)
        .is_ok_and(|value| value.get_version_num() == 4 && value.to_string() == id)
}

fn exact_origin(headers: &HeaderMap, base: &url::Url) -> bool {
    let origin = base.origin().ascii_serialization();
    headers.get_all(header::ORIGIN).iter().count() == 1
        && headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) == Some(origin.as_str())
        && headers.get_all("x-duduclaw-csrf").iter().count() == 1
        && headers.get("x-duduclaw-csrf").and_then(|v| v.to_str().ok()) == Some("1")
}

fn with_enrollment_authority<T>(
    state: &AppState,
    reader: &UserDb,
    who: &Identity<'_>,
    config: &Config,
    access_expires: u64,
    work: impl FnOnce() -> Result<T, StatusCode>,
) -> Result<T, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let denied = StatusCode::UNAUTHORIZED;
    let live = reader.live_user_context(who.member).map_err(|_| unavailable)?.ok_or(denied)?;
    let edition = crate::team_edition::snapshot(&state.home_dir).map_err(|_| unavailable)?;
    state.user_db.with_acl_generation(live.acl_generation, || {
        edition.with_current(|| {
            let _config_guard = config.lock_current(&state.home_dir).map_err(|_| unavailable)?;
            let now = chrono::Utc::now().timestamp();
            if access_expires <= now as u64 || !crate::team_edition::team_grants_enabled(&state.home_dir)
                || !reader.remember_session_valid(Some(who.session), who.member, now).map_err(|_| unavailable)?
                || reader.isolation_tenant_id().map_err(|_| unavailable)? != who.tenant
                || !reader.get_user(who.member).map_err(|_| unavailable)?.is_some_and(|user|
                    user.status == UserStatus::Active && !user.must_change_password
                    && user.credential_epoch == who.epoch && user.department.as_deref() == who.department)
            {
                return Err(denied);
            }
            work()
        }).map_err(|_| unavailable)?
    }).map_err(|_| unavailable)?
}

fn reply(result: Result<Value, StatusCode>) -> Response {
    let mut response = match result {
        Ok(value) => Json(value).into_response(),
        Err(code) => (code, Json(json!({"error": UNAVAILABLE}))).into_response(),
    };
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn device(
    State(state): State<Arc<AppState>>,
    Extension(rc): Extension<Arc<ReplyContext>>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Response {
    reply(update(&state, &rc, peer, &headers, request).await)
}

async fn update(
    state: &AppState, rc: &ReplyContext, peer: std::net::SocketAddr,
    headers: &HeaderMap, request: Request,
) -> Result<Value, StatusCode> {
    let base = Config::base(&state.home_dir).map_err(|_| StatusCode::NOT_FOUND)?;
    if !exact_origin(headers, &base) {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Request::Revoke { id, proof, scope } | Request::Verify { id, proof, scope } = &request {
        // Rate-limit unauthenticated proof endpoints before opening users.db,
        // web-push.db, vapid.pem, or acquiring config.toml.lock.
        if !check_unauth_rate_limit(peer.ip()) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        // Logout and pushsubscriptionchange may run with no usable access JWT.
        if !valid_id(id) || scope != base.path() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let proof = CleanupProof::parse(proof).ok_or(StatusCode::BAD_REQUEST)?;
        let reader = UserDb::open_read_only(&state.home_dir.join("users.db"))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let tenant = reader.isolation_tenant_id().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let conn = store::open(&state.home_dir).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if matches!(&request, Request::Revoke { .. }) {
            let confirmed = store::revoke(&conn, &tenant, base.as_str(), id, &proof)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let session_retired = confirmed && store::retired_device(&conn, &tenant, base.as_str(), id, &proof)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            return Ok(json!({ "confirmed": confirmed, "session_retired": session_retired }));
        }
        // Reject unknown or mismatched proofs before parsing vapid.pem or locking config.toml.lock.
        let Some(stored_public_key) = store::delivery_device_vapid_key(&conn, &tenant, base.as_str(), id, &proof)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        else {
            return Ok(json!({ "active": false }));
        };
        let config = Config::load(&state.home_dir).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if config.base != base {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if stored_public_key != config.public_key {
            return Ok(json!({ "active": false }));
        }
        let _config_guard = config.lock_current(&state.home_dir).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let device = store::delivery_device(&conn, &tenant, base.as_str(), &config.public_key, id, &proof)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let active = if let Some(device) = device {
            crate::team_edition::team_grants_enabled(&state.home_dir)
                && reader.get_user(&device.member).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?.is_some_and(|user|
                    user.status == UserStatus::Active && !user.must_change_password
                    && user.credential_epoch == device.epoch && user.department == device.department)
                && reader.remember_session_valid(Some(&device.session), &device.member, chrono::Utc::now().timestamp())
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        } else { false };
        return Ok(json!({ "active": active }));
    }

    let reader = UserDb::open_read_only(&state.home_dir.join("users.db"))
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let tenant = reader.isolation_tenant_id().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;

    let denied = StatusCode::UNAUTHORIZED;
    let token = extract_bearer_token(headers).ok_or(denied)?;
    let claims = state.jwt_config.verify_access_token(token).map_err(|_| denied)?;
    let session = claims.jti.as_deref().filter(|id| valid_id(id)).ok_or(denied)?;
    if let Request::Retire { scope } = &request {
        if scope != base.path() || !valid_id(&claims.sub) {
            return Err(StatusCode::BAD_REQUEST);
        }
        // Only the signed subject, session and epoch are retired. Allow an
        // idempotent receipt after the same login lost Dashboard access.
        let who = Identity { tenant: &tenant, member: &claims.sub, session,
            epoch: claims.credential_epoch, department: None };
        let mut conn = store::open(&state.home_dir).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        store::retire(&mut conn, &who, base.as_str()).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        return Ok(json!({ "confirmed": true }));
    }
    let ctx = authenticate_jwt(state, token).map_err(|_| denied)?;
    if ctx.must_change_password || !valid_id(&ctx.user_id)
        || !crate::team_edition::team_grants_enabled(&state.home_dir)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let config = Config::load(&state.home_dir).map_err(|_| StatusCode::NOT_FOUND)?;
    if config.base != base {
        return Err(StatusCode::FORBIDDEN);
    }
    let account = reader.get_user(&ctx.user_id).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .filter(|user| user.status == UserStatus::Active && !user.must_change_password
            && user.credential_epoch == ctx.credential_epoch)
        .ok_or(denied)?;
    let who = Identity { tenant: &tenant, member: &account.id, session, epoch: account.credential_epoch,
        department: account.department.as_deref() };
    let mut conn = store::open(&state.home_dir).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let now = chrono::Utc::now().timestamp();
    let expires = |expiration_time: Option<i64>| {
        expiration_time.map(|millis| millis / 1000).unwrap_or(now + LOGIN_LIMIT).min(now + LOGIN_LIMIT)
    };
    let bad = StatusCode::BAD_REQUEST;
    match request {
        Request::Status { id } => {
            let active = match id {
                Some(id) if valid_id(&id) => store::active(&conn, &who, &config, &id)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
                None => false,
                _ => return Err(bad),
            };
            Ok(json!({ "public_key": config.public_key, "scope": config.base.path(), "active": active }))
        }
        Request::Reserve { attempt } => {
            if !valid_id(&attempt) {
                return Err(bad);
            }
            if check_refresh_rate_limit(peer.ip()).is_err() {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
            let (id, proof) = with_enrollment_authority(state, &reader, &who, &config, claims.exp, || {
                store::reserve(&mut conn, &who, &config, &attempt)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?.ok_or(StatusCode::CONFLICT)
            })?;
            Ok(json!({ "id": id, "proof": proof.encode() }))
        }
        Request::Activate { id, attempt, endpoint, p256dh, auth, expiration_time } => {
            if !valid_id(&id) || !valid_id(&attempt) {
                return Err(bad);
            }
            let keys = transport::subscription(endpoint, &p256dh, &auth).ok_or(bad)?;
            let expires = expires(expiration_time);
            let mut inbox = rc.session_manager.acquire().await;
            let active = with_enrollment_authority(state, &reader, &who, &config, claims.exp, || {
                let tx = inbox.transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                store::activate(&conn, &tx, &who, &config, &id, &attempt, &keys, expires)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
            })?;
            if !active { return Err(StatusCode::CONFLICT); }
            Ok(json!({ "active": true }))
        }
        Request::Revoke { .. } | Request::Verify { .. } | Request::Retire { .. } =>
            unreachable!("handled before enrollment authentication"),
    }
}

pub(super) async fn run(state: Arc<AppState>, rc: Arc<ReplyContext>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Ok(config) = Config::load(&state.home_dir) else { continue; };
        if !crate::team_edition::team_grants_enabled(&state.home_dir) {
            continue;
        }
        if drain(&state, &rc, &config).await.is_err() {
            tracing::debug!("Web Push queue temporarily unavailable");
        }
    }
}

async fn drain(state: &AppState, rc: &ReplyContext, config: &Config) -> Result<(), &'static str> {
    let mut outbox = store::open(&state.home_dir)?;
    let tenant = state.user_db.isolation_tenant_id().map_err(|_| UNAVAILABLE)?;
    let now = chrono::Utc::now().timestamp();
    {
        let mut inbox = rc.session_manager.acquire().await;
        let tx = inbox.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| UNAVAILABLE)?;
        let _config_guard = config.lock_current(&state.home_dir)?;
        store::recover(&outbox, &tenant, now).map_err(|_| UNAVAILABLE)?;
        store::scan(&mut outbox, &tx, &tenant, config, now).map_err(|_| UNAVAILABLE)?;
    }
    for job in store::next_batch(&outbox, &tenant, now).map_err(|_| UNAVAILABLE)? {
        process_job(rc, &state.user_db, &mut outbox, &tenant, config, &job,
            |authorization| transport::prepare(&job, authorization),
            transport::Prepared::send).await?;
    }
    Ok(())
}

async fn process_job<P, Prepare, Send>(
    rc: &ReplyContext,
    users: &Arc<UserDb>,
    outbox: &mut rusqlite::Connection,
    tenant: &str,
    config: &Config,
    job: &store::Job,
    prepare: impl FnOnce(HeaderValue) -> Prepare,
    send: impl FnOnce(P) -> Send,
) -> Result<(), &'static str>
where
    Prepare: Future<Output = Result<P, transport::Preparation>>,
    Send: Future<Output = store::Outcome>,
{
    let scope = PushScope {
        tenant, member: &job.member, session: &job.session, epoch: job.epoch,
        department: job.department.as_deref(), id: &job.id, expires: job.expires,
    };
    // No resolver or HTTP client is reached unless the live Inbox and device
    // both admit this exact generation. Signing/cache lookup is local only.
    let preflight = admit_push(rc, users, &scope, || {
        let _config_guard = config.lock_current(&rc.home_dir)?;
        let now = chrono::Utc::now().timestamp();
        if !store::ready(outbox, tenant, job, config, now).map_err(|_| UNAVAILABLE)? {
            return Ok(None);
        }
        transport::authorization(outbox, config, job, now).map(Some)
    }).await;
    let authorization = match preflight {
        Ok(Some(Some(authorization))) => authorization,
        result => return store::skip(outbox, tenant, job, "authority", result.is_err(), chrono::Utc::now().timestamp())
            .map_err(|_| UNAVAILABLE),
    };
    let prepared = match prepare(authorization).await {
            Ok(prepared) => prepared,
            Err(transport::Preparation::Retry) => {
                return store::skip(outbox, tenant, job, "transport_unavailable", true, chrono::Utc::now().timestamp())
                    .map_err(|_| UNAVAILABLE);
            }
            Err(transport::Preparation::Refused) => {
                return store::skip(outbox, tenant, job, "transport_refused", false, chrono::Utc::now().timestamp())
                    .map_err(|_| UNAVAILABLE);
            }
    };
    let claim = admit_push(rc, users, &scope, || {
        let _config_guard = config.lock_current(&rc.home_dir)?;
        store::claim(outbox, tenant, job, config, chrono::Utc::now().timestamp()).map_err(|_| UNAVAILABLE)
    }).await;
    // The commit atomically reserves a local attempt while the device, Inbox,
    // account and config fences hold. The provider may accept it only later,
    // when we start the prepared request without an intervening await. A
    // post-claim revoke cannot cancel that attempt; a crash leaves it unknown.
    match claim {
        Ok(Some(true)) => {
            let outcome = send(prepared).await;
            store::complete(outbox, tenant, job, chrono::Utc::now(), outcome)
                .map_err(|_| UNAVAILABLE)
        }
        result => store::skip(outbox, tenant, job, "authority", result.is_err(), chrono::Utc::now().timestamp())
            .map_err(|_| UNAVAILABLE),
    }
}

pub(crate) fn pending_delivery_failures(home: &Path) -> Result<Vec<crate::autopilot_store::delivery_failures::Event>, String> {
    use crate::autopilot_store::delivery_failures;
    if Config::load(home).is_err() || !crate::team_edition::team_grants_enabled(home) {
        return Ok(Vec::new());
    }
    let Some(conn) = store::read(home)? else { return Ok(Vec::new()); };
    delivery_failures::pending(&conn, delivery_failures::WEB_PUSH)
}

pub(crate) fn ack_delivery_failure(
    home: &Path, event: &crate::autopilot_store::delivery_failures::Event,
) -> Result<(), String> {
    let conn = store::open(home)?;
    crate::autopilot_store::delivery_failures::ack(&conn, event)
}

pub(crate) fn delivery_failure_owner(home: &Path, event: &str) -> Result<Option<(String, String)>, String> {
    use crate::autopilot_store::delivery_failures;
    let Ok(config) = Config::load(home) else { return Ok(None); };
    let users = UserDb::open_read_only(&home.join("users.db")).map_err(|_| UNAVAILABLE)?;
    let tenant = users.isolation_tenant_id().map_err(|_| UNAVAILABLE)?;
    let Some(conn) = store::read(home)? else { return Ok(None); };
    let Some((notification, device)) = delivery_failures::receipt(&conn, delivery_failures::WEB_PUSH, event)?
    else { return Ok(None); };
    let now = chrono::Utc::now().timestamp();
    let Some(owner) = store::failed_device(&conn, &tenant, &notification, &device, &config, now).map_err(|_| UNAVAILABLE)?
    else { return Ok(None); };
    crate::handlers::member_notifications_rpc::delivery_failure_source(home, &users, &PushScope {
        tenant: &tenant, member: &owner.member, session: &owner.session, epoch: owner.epoch,
        department: owner.department.as_deref(), id: &notification, expires: owner.expires,
    }).map_err(String::from)
}

#[cfg(test)]
mod tests;
