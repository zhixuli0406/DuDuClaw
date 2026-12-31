//! WeCom (企業微信 / WeChat Work) channel — self-built app (自建應用).
//!
//! Inbound: WeCom POSTs XML callbacks to `POST /webhook/wecom` and verifies
//! the URL with `GET /webhook/wecom` (echostr). Every request carries
//! `msg_signature` / `timestamp` / `nonce` query params; the signature is
//! `SHA1(sort(token, timestamp, nonce, encrypt))` and the payload is
//! AES-256-CBC encrypted with the 43-char `EncodingAESKey`
//! (key = Base64_Decode(EncodingAESKey + "="), IV = key[0..16], PKCS#7
//! padded to 32-byte multiples, plaintext = random(16B) + msg_len(4B BE) +
//! msg + receiveid where receiveid = corpid for self-built apps).
//! Source: developer.work.weixin.qq.com/document/path/90968 (加解密方案).
//!
//! Outbound: `GET /cgi-bin/gettoken?corpid=&corpsecret=` (token valid
//! ~7200s, cached; refreshed on errcode 40014/42001) then
//! `POST /cgi-bin/message/send?access_token=` with msgtype `markdown`
//! (WeCom renders a markdown subset in the WeCom client) falling back to
//! `text`. Content is capped at 2048 bytes per message → chunked.
//! Sources: document/path/91039 (gettoken), document/path/90236 (发送应用消息).
//!
//! The synchronous callback window is 5 s (WeCom retries 3×) — far too
//! short for an LLM reply, so the handler ACKs with an empty 200 at once
//! and delivers the answer asynchronously via `message/send`.
//!
//! Config (`config.toml [channels]`, secrets encrypted at rest):
//! - `wecom_corp_id` — enterprise ID (receiveid check target)
//! - `wecom_corp_secret` (`_enc`) — app secret for gettoken
//! - `wecom_agent_id` — self-built app AgentId
//! - `wecom_callback_token` (`_enc`) — callback Token (signature key)
//! - `wecom_encoding_aes_key` (`_enc`) — 43-char EncodingAESKey

use crate::isolation_http::LiveRequest;
use std::path::Path;
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use base64::Engine;
use duduclaw_core::truncate_bytes;
use serde::Deserialize;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

use crate::channel_reply::{ReplyContext, build_guarded_reply_with_session, set_channel_connected};

const WECOM_API: &str = "https://qyapi.weixin.qq.com/cgi-bin";

/// WeCom message content is capped at 2048 bytes (UTF-8); chunk below the
/// cap so multi-byte CJK never straddles the limit.
const WECOM_TEXT_CHUNK: usize = 1600;

/// Reject callbacks whose `timestamp` (Unix seconds) deviates from local
/// time by more than 1 hour — the same replay window DingTalk enforces.
/// Sound because `timestamp` is part of the signed tuple: an attacker
/// cannot forge a fresh timestamp without breaking the signature.
const WECOM_MAX_CLOCK_SKEW_SECS: i64 = 3600;

/// Format a reqwest error WITHOUT its request URL.
///
/// reqwest's `Display` appends the full URL (`… for url (https://…)`); for
/// WeCom the gettoken URL carries `corpid` + `corpsecret` and every send URL
/// carries `access_token` as query params. These messages flow into
/// `warn!`/`error!` (streamed to the dashboard via BroadcastLayer), the
/// channels.status error field, and delegation errors — so every reqwest
/// error MUST pass through this scrubber before formatting. Shared with
/// `dingtalk.rs`, whose sessionWebhook URLs embed session tokens the same way.
pub(crate) fn scrub_reqwest_err(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

/// Whether a callback `timestamp` (Unix **seconds**) is within the replay
/// window around `now_secs`. Fail-closed: any parse failure rejects.
pub(crate) fn wecom_timestamp_fresh(timestamp: &str, now_secs: i64) -> bool {
    let ts: i64 = match timestamp.trim().parse() {
        Ok(t) => t,
        Err(_) => return false,
    };
    (now_secs - ts).abs() <= WECOM_MAX_CLOCK_SKEW_SECS
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ── Callback crypto (document/path/90968) ───────────────────────

/// Derive the 32-byte AES key from the 43-char EncodingAESKey.
/// Returns `None` when the key is malformed (fail-closed).
pub(crate) fn derive_aes_key(encoding_aes_key: &str) -> Option<[u8; 32]> {
    if encoding_aes_key.len() != 43 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(format!("{encoding_aes_key}="))
        .ok()?;
    decoded.try_into().ok()
}

/// Compute the WeCom callback signature:
/// `SHA1(concat(sort(token, timestamp, nonce, encrypt)))`, lowercase hex.
pub(crate) fn wecom_msg_signature(
    token: &str,
    timestamp: &str,
    nonce: &str,
    encrypt: &str,
) -> String {
    use sha1::{Digest, Sha1};
    let mut parts = [token, timestamp, nonce, encrypt];
    parts.sort_unstable();
    let mut hasher = Sha1::new();
    for p in parts {
        hasher.update(p.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest.iter() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Constant-time byte comparison (length leak only).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Verify a WeCom callback signature. Fail-closed on any mismatch.
pub(crate) fn verify_wecom_signature(
    token: &str,
    timestamp: &str,
    nonce: &str,
    encrypt: &str,
    signature: &str,
) -> bool {
    let expected = wecom_msg_signature(token, timestamp, nonce, encrypt);
    constant_time_eq(expected.as_bytes(), signature.as_bytes())
}

/// Raw AES-256-CBC decrypt (IV = key[0..16]). Input must be a non-empty
/// multiple of the 16-byte block size. PKCS#7 unpadding (1..=32) applied.
fn aes256_cbc_decrypt(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    use aes::Aes256;
    use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};

    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut out = Vec::with_capacity(data.len());
    let mut prev: [u8; 16] = key[..16].try_into().ok()?;
    for block in data.chunks_exact(16) {
        let mut b = *GenericArray::from_slice(block);
        cipher.decrypt_block(&mut b);
        for (i, p) in prev.iter().enumerate() {
            b[i] ^= p;
        }
        out.extend_from_slice(&b);
        prev = block.try_into().ok()?;
    }
    // PKCS#7: WeCom pads to 32-byte multiples, so pad byte is 1..=32.
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 32 || pad > out.len() {
        return None;
    }
    // Verify the pad bytes are uniform (reject corrupt/forged padding).
    if out[out.len() - pad..].iter().any(|&b| b as usize != pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

/// Raw AES-256-CBC encrypt (IV = key[0..16]) with PKCS#7 padding to
/// 32-byte multiples (WeCom convention). Exercised by the crypto
/// round-trip tests; also the building block for future passive replies.
#[cfg(test)]
fn aes256_cbc_encrypt(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    use aes::Aes256;
    use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};

    let pad = 32 - (plain.len() % 32);
    let mut buf = Vec::with_capacity(plain.len() + pad);
    buf.extend_from_slice(plain);
    buf.extend(std::iter::repeat_n(pad as u8, pad));

    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut prev: [u8; 16] = key[..16].try_into().expect("key >= 16 bytes");
    for block in buf.chunks_exact_mut(16) {
        for (i, p) in prev.iter().enumerate() {
            block[i] ^= p;
        }
        let ga = GenericArray::from_mut_slice(block);
        cipher.encrypt_block(ga);
        prev = (*block).try_into().expect("16-byte block");
    }
    buf
}

/// Decrypt a WeCom `Encrypt` payload and verify the trailing receiveid
/// (= corpid for self-built apps). Returns the inner message on success.
/// Every failure path is an `Err` — never fall through to a partial parse.
pub(crate) fn decrypt_wecom_message(
    aes_key: &[u8; 32],
    encrypted_b64: &str,
    expect_receiveid: &str,
) -> Result<String, String> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(encrypted_b64.trim())
        .map_err(|_| "invalid base64".to_string())?;
    let plain = aes256_cbc_decrypt(aes_key, &data).ok_or("AES decrypt failed")?;
    // random(16B) + msg_len(4B BE) + msg + receiveid
    if plain.len() < 20 {
        return Err("plaintext too short".into());
    }
    let msg_len = u32::from_be_bytes([plain[16], plain[17], plain[18], plain[19]]) as usize;
    let msg_end = 20usize.checked_add(msg_len).ok_or("msg_len overflow")?;
    if msg_end > plain.len() {
        return Err("msg_len out of bounds".into());
    }
    let receiveid = &plain[msg_end..];
    if !constant_time_eq(receiveid, expect_receiveid.as_bytes()) {
        return Err("receiveid mismatch".into());
    }
    String::from_utf8(plain[20..msg_end].to_vec()).map_err(|_| "message not UTF-8".into())
}

/// Encrypt a message into a WeCom `Encrypt` payload (base64). Test-only
/// today (crypto round-trip); becomes the passive-reply envelope if needed.
#[cfg(test)]
pub(crate) fn encrypt_wecom_message(aes_key: &[u8; 32], msg: &str, receiveid: &str) -> String {
    let mut plain = Vec::with_capacity(20 + msg.len() + receiveid.len());
    // 16 random bytes (rand is already a workspace dep).
    let random: [u8; 16] = rand::random();
    plain.extend_from_slice(&random);
    plain.extend_from_slice(&(msg.len() as u32).to_be_bytes());
    plain.extend_from_slice(msg.as_bytes());
    plain.extend_from_slice(receiveid.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(aes256_cbc_encrypt(aes_key, &plain))
}

// ── Minimal XML field extraction ────────────────────────────────
//
// WeCom callbacks are small flat XML documents. Extract fields with a
// tag scanner (CDATA-aware) rather than pulling in an XML crate.

pub(crate) fn xml_field(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let inner = xml[start..end].trim();
    let value = inner
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(inner);
    Some(value.to_string())
}

// ── Shared state ────────────────────────────────────────────────

/// Live-resolved WeCom credentials — never held on [`WeComState`].
///
/// Credentials doctrine P2 (WP-8A): every handler / sender re-reads these
/// fresh from config instead of trusting values captured at task-spawn time,
/// mirroring `line.rs`'s per-request pattern — a dashboard credential edit
/// (rotated `corp_secret`, rotated `callback_token`, ...) takes effect on the
/// very next webhook call or token refresh instead of requiring this task or
/// the gateway to restart. `aes_key` is re-derived from the current
/// `wecom_encoding_aes_key` each time — cheap (one base64 decode), no
/// meaningful cost.
struct WeComCreds {
    corp_id: String,
    corp_secret: String,
    callback_token: String,
    aes_key: [u8; 32],
}

/// Resolve the full credential set fresh. `None` when anything required for
/// authenticating/decrypting callbacks is missing or malformed — callers
/// treat that as "not configured right now" and fail closed.
///
/// `agent_id` is deliberately not part of this set: it is outbound-only
/// (used solely by [`send_wecom_msg`], which reads it fresh itself), and a
/// missing value there just makes sending fail, same as at startup.
async fn resolve_wecom_creds(home_dir: &Path) -> Option<WeComCreds> {
    let corp_id = read_wecom_config(home_dir, "wecom_corp_id").await?;
    let corp_secret = read_wecom_config(home_dir, "wecom_corp_secret").await?;
    let callback_token = read_wecom_config(home_dir, "wecom_callback_token").await?;
    let encoding_aes_key = read_wecom_config(home_dir, "wecom_encoding_aes_key").await?;
    if corp_id.is_empty() || corp_secret.is_empty() || callback_token.is_empty() {
        return None;
    }
    let aes_key = derive_aes_key(&encoding_aes_key)?;
    Some(WeComCreds {
        corp_id,
        corp_secret,
        callback_token,
        aes_key,
    })
}

struct WeComState {
    ctx: Arc<ReplyContext>,
    /// Cached access token (valid ~7200 s; refreshed 5 min early) — a
    /// network-derived session token, which the credentials doctrine's
    /// TTL-with-invalidation allowance (design §2.4) covers; the raw
    /// `corp_id`/`corp_secret` used to obtain it are re-read fresh on every
    /// refresh via [`resolve_wecom_creds`], never cached here.
    token: RwLock<(String, std::time::Instant, String)>,
    http: reqwest::Client,
}

impl WeComState {
    async fn get_token(&self, force_refresh: bool) -> Result<String, String> {
        let creds = resolve_wecom_creds(&self.ctx.home_dir)
            .await
            .ok_or_else(|| "WeCom credentials not configured".to_string())?;
        if !force_refresh {
            let cached = self.token.read().await;
            if !cached.0.is_empty() && cached.1.elapsed().as_secs() < 6900 && cached.2 == creds.corp_id {
                return Ok(cached.0.clone());
            }
        }
        let (token, _expires) =
            fetch_access_token(&self.http, &creds.corp_id, &creds.corp_secret).await?;
        *self.token.write().await = (token.clone(), std::time::Instant::now(), creds.corp_id);
        info!("WeCom access_token refreshed");
        Ok(token)
    }
}

/// `GET /cgi-bin/gettoken?corpid=&corpsecret=` → (access_token, expires_in).
async fn fetch_access_token(
    http: &reqwest::Client,
    corp_id: &str,
    corp_secret: &str,
) -> Result<(String, u64), String> {
    let resp: serde_json::Value = http
        .get(format!("{WECOM_API}/gettoken"))
        .query(&[("corpid", corp_id), ("corpsecret", corp_secret)])
        .send_authorized()
        .await
        .map_err(|e| format!("WeCom gettoken failed: {}", e))?
        .json()
        .await
        .map_err(|e| format!("WeCom gettoken parse failed: {}", scrub_reqwest_err(e)))?;
    let errcode = resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1);
    if errcode != 0 {
        let errmsg = resp
            .get("errmsg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        return Err(format!("WeCom gettoken errcode {errcode}: {errmsg}"));
    }
    let token = resp
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or("WeCom gettoken: no access_token")?
        .to_string();
    let expires = resp
        .get("expires_in")
        .and_then(|v| v.as_u64())
        .unwrap_or(7200);
    Ok((token, expires))
}

// ── Public API ──────────────────────────────────────────────────

/// Create the WeCom webhook router. Returns `None` if not configured.
pub async fn start_wecom_webhook(home_dir: &Path, ctx: Arc<ReplyContext>) -> Option<Router> {
    if let Err(e) = crate::product_policy::require_channel(home_dir, "wecom") {
        tracing::warn!(error = %e, "Product policy refused channel startup");
        return None;
    }
    let corp_id = read_wecom_config(home_dir, "wecom_corp_id")
        .await
        .unwrap_or_default();
    let corp_secret = read_wecom_config(home_dir, "wecom_corp_secret")
        .await
        .unwrap_or_default();
    let agent_id = read_wecom_config(home_dir, "wecom_agent_id")
        .await
        .unwrap_or_default();
    let callback_token = read_wecom_config(home_dir, "wecom_callback_token")
        .await
        .unwrap_or_default();
    let encoding_aes_key = read_wecom_config(home_dir, "wecom_encoding_aes_key")
        .await
        .unwrap_or_default();

    if corp_id.is_empty() || corp_secret.is_empty() {
        return None;
    }

    // Fail-closed: without the callback token + EncodingAESKey the webhook
    // could neither authenticate nor decrypt inbound events. Refuse to start
    // rather than run an open (or broken) endpoint.
    if callback_token.is_empty() || encoding_aes_key.is_empty() {
        error!(
            "WeCom webhook NOT started: wecom_callback_token / wecom_encoding_aes_key unset. \
             Set both in the channel config to authenticate incoming callbacks."
        );
        return None;
    }
    let aes_key = match derive_aes_key(&encoding_aes_key) {
        Some(k) => k,
        None => {
            error!(
                "WeCom webhook NOT started: wecom_encoding_aes_key is not a valid \
                 43-char EncodingAESKey."
            );
            return None;
        }
    };
    if agent_id.is_empty() {
        warn!("WeCom: wecom_agent_id unset — outbound message/send will fail until configured");
    }

    info!("📮 WeCom webhook starting (corp: {corp_id})");
    // corp_id / corp_secret / agent_id / callback_token / aes_key above are
    // used only to decide whether to mount the router at all — they are
    // intentionally not stored in `WeComState` (WP-8A: see `WeComCreds`'s doc
    // comment). Every handler re-resolves them via `resolve_wecom_creds`.
    let _ = (&corp_id, &corp_secret, &agent_id, &callback_token, &aes_key);

    let state = Arc::new(WeComState {
        ctx,
        token: RwLock::new((String::new(), std::time::Instant::now(), String::new())),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default(),
    });

    // Pre-fetch token → dashboard connectivity status.
    match state.get_token(false).await {
        Ok(_) => {
            set_channel_connected(
                &state.ctx.channel_status,
                "wecom",
                true,
                None,
                Some(&state.ctx.event_tx),
            )
            .await;
        }
        Err(e) => {
            warn!("WeCom token error: {e}");
            set_channel_connected(
                &state.ctx.channel_status,
                "wecom",
                false,
                Some(e),
                Some(&state.ctx.event_tx),
            )
            .await;
        }
    }

    Some(
        Router::new()
            .route("/webhook/wecom", get(handle_verify).post(handle_webhook))
            .with_state(state),
    )
}

// ── Webhook handlers ────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct VerifyParams {
    #[serde(default)]
    msg_signature: String,
    #[serde(default)]
    timestamp: String,
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    echostr: String,
}

/// Callback URL verification: check the signature over `echostr`, decrypt
/// it, and return the inner plaintext verbatim (no quotes, no wrapping).
async fn handle_verify(
    State(state): State<Arc<WeComState>>,
    Query(params): Query<VerifyParams>,
) -> (StatusCode, String) {
    if params.msg_signature.is_empty() || params.echostr.is_empty() {
        return (StatusCode::BAD_REQUEST, "missing params".into());
    }
    // Replay protection: reject stale timestamps (fail-closed; the timestamp
    // is inside the signed tuple, so freshness + signature = sound).
    if !wecom_timestamp_fresh(&params.timestamp, now_secs()) {
        warn!("WeCom URL verification timestamp stale/invalid — rejecting");
        return (StatusCode::UNAUTHORIZED, "stale timestamp".into());
    }
    // WP-8A: re-resolve fresh for this request instead of trusting values
    // captured at task-spawn time.
    let creds = match resolve_wecom_creds(&state.ctx.home_dir).await {
        Some(c) => c,
        None => {
            warn!("WeCom URL verification: credentials not configured — rejecting");
            return (StatusCode::UNAUTHORIZED, "not configured".into());
        }
    };
    if !verify_wecom_signature(
        &creds.callback_token,
        &params.timestamp,
        &params.nonce,
        &params.echostr,
        &params.msg_signature,
    ) {
        warn!("WeCom URL verification signature mismatch — rejecting");
        return (StatusCode::UNAUTHORIZED, "invalid signature".into());
    }
    match decrypt_wecom_message(&creds.aes_key, &params.echostr, &creds.corp_id) {
        Ok(plain) => {
            info!("WeCom callback URL verified");
            (StatusCode::OK, plain)
        }
        Err(e) => {
            warn!("WeCom echostr decrypt failed: {e}");
            (StatusCode::BAD_REQUEST, "decrypt failed".into())
        }
    }
}

#[derive(Debug, Deserialize)]
struct CallbackParams {
    #[serde(default)]
    msg_signature: String,
    #[serde(default)]
    timestamp: String,
    #[serde(default)]
    nonce: String,
}

/// Message receive: verify signature over the XML `<Encrypt>` payload,
/// decrypt, then ACK immediately (5 s sync window) and reply async.
async fn handle_webhook(
    state: State<Arc<WeComState>>,
    params: Query<CallbackParams>,
    body: Bytes,
) -> (StatusCode, String) {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        handle_webhook_inner(state, params, body),
    )
    .await
    .unwrap_or_else(|_| (StatusCode::SERVICE_UNAVAILABLE, String::new()))
}

async fn handle_webhook_inner(
    State(state): State<Arc<WeComState>>,
    Query(params): Query<CallbackParams>,
    body: Bytes,
) -> (StatusCode, String) {
    // Fail-closed: unsigned requests are rejected outright.
    if params.msg_signature.is_empty() {
        return (StatusCode::UNAUTHORIZED, "missing signature".into());
    }
    // Replay protection: a captured (timestamp, nonce, sign, body) tuple can
    // otherwise be replayed forever. Same ±1h window DingTalk enforces.
    if !wecom_timestamp_fresh(&params.timestamp, now_secs()) {
        warn!("WeCom webhook timestamp stale/invalid — rejecting request");
        return (StatusCode::UNAUTHORIZED, "stale timestamp".into());
    }
    // WP-8A: re-resolve fresh for this request instead of trusting values
    // captured at task-spawn time.
    let creds = match resolve_wecom_creds(&state.ctx.home_dir).await {
        Some(c) => c,
        None => {
            warn!("WeCom webhook: credentials not configured — rejecting request");
            return (StatusCode::UNAUTHORIZED, "not configured".into());
        }
    };
    let body_str = match std::str::from_utf8(&body) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "body not UTF-8".into()),
    };
    let encrypt = match xml_field(body_str, "Encrypt") {
        Some(e) if !e.is_empty() => e,
        _ => return (StatusCode::BAD_REQUEST, "missing Encrypt".into()),
    };
    if !verify_wecom_signature(
        &creds.callback_token,
        &params.timestamp,
        &params.nonce,
        &encrypt,
        &params.msg_signature,
    ) {
        warn!("WeCom webhook signature mismatch — rejecting request");
        return (StatusCode::UNAUTHORIZED, "invalid signature".into());
    }
    let msg_xml = match decrypt_wecom_message(&creds.aes_key, &encrypt, &creds.corp_id) {
        Ok(m) => m,
        Err(e) => {
            warn!("WeCom message decrypt failed: {e}");
            return (StatusCode::BAD_REQUEST, "decrypt failed".into());
        }
    };

    let control = xml_field(&msg_xml, "Content").filter(|text| crate::channel_routes::control(text));
    if let Some(text) = control {
        if let Some((context, event)) = wecom_control(&state.ctx, &msg_xml, &creds.corp_id).await {
            let st = state.clone();
            let reply = context.clone();
        let preflight_home = state.ctx.home_dir.clone();
        let preflight_account = context.account_id.clone();
            if crate::channel_routes::run_verified_callback(&state.ctx.home_dir, "wecom", &context.account_id,
                &context.conversation_id, &context.principal_id, &event, crate::channel_routes::callback_control_kind(&text), async move {
                    crate::channel_routes::CallbackAuthority::compare(wecom_account(&preflight_home).await, &preflight_account)
                }, async move {
                    use crate::channel_routes::ControlOutcome;
                if crate::product_policy::require_channel(&st.ctx.home_dir, "wecom").is_err() {
                    return ControlOutcome::NotApplied;
                }
                if wecom_account(&st.ctx.home_dir).await.as_deref() != Some(reply.account_id.as_str()) { return ControlOutcome::NotApplied; }

                    let session = format!("wecom:{}", reply.conversation_id);
                    let scope = crate::decision_notify::DecisionAccessScope { channel_id: None, guild_id: None, session_id: Some(&session) };
                    if let Some(answer) = crate::channel_routes::run_verified_text_control(&st.ctx, &reply, &session, scope, &text).await
                        && !answer.is_empty()
                        && !send_text_for_account(
                            &st,
                            &reply.principal_id,
                            &answer,
                            None,
                            Some(&reply.account_id),
                        )
                        .await
                    {
                        return ControlOutcome::NotificationUnconfirmed;
                    }
                    ControlOutcome::Finished
                }).await.is_err()
            { return (StatusCode::SERVICE_UNAVAILABLE, String::new()); }
        }
    } else {
        let route = wecom_admission(&state.ctx, &msg_xml, &creds.corp_id).await;
        if let Some(route) = route {
            let (Some(event), Some(sender)) = (xml_field(&msg_xml, "MsgId"), xml_field(&msg_xml, "FromUserName"))
                else { return (StatusCode::BAD_REQUEST, String::new()); };
            let account = route.account().to_owned();
            let st = state.clone();
            if crate::channel_routes::run_verified_callback(
                &state.ctx.home_dir, "wecom", &account, &sender, &sender, &event, "message",
                async { crate::channel_routes::CallbackAuthority::Current },
                async move {
                    handle_message(&msg_xml, &st, &creds.corp_id, Some(route)).await;
                    crate::channel_routes::ControlOutcome::Finished
                },
            ).await.is_err() { return (StatusCode::SERVICE_UNAVAILABLE, String::new()); }
        } else {
            handle_message(&msg_xml, &state, &creds.corp_id, None).await;
        }
    }
    (StatusCode::OK, String::new())
}

async fn wecom_account(home: &Path) -> Option<String> {
    let corp = read_wecom_config(home, "wecom_corp_id").await?;
    let agent = read_wecom_config(home, "wecom_agent_id").await?;
    (!corp.is_empty() && !agent.is_empty()).then(|| format!("{corp}:{agent}"))
}

async fn wecom_control(ctx: &ReplyContext, xml: &str, corp: &str) -> Option<(crate::approval::DecisionContext, String)> {
    if xml_field(xml, "MsgType").as_deref() != Some("text") { return None; }
    let agent = xml_field(xml, "AgentID")?;
    let account = format!("{corp}:{agent}");
    if wecom_account(&ctx.home_dir).await.as_deref() != Some(account.as_str()) { return None; }
    let sender = xml_field(xml, "FromUserName")?;
    let context = crate::approval::DecisionContext { channel: "wecom".into(), account_id: account,
        conversation_id: sender.clone(), principal_id: sender };
    context.validate().ok()?;
    Some((context, xml_field(xml, "MsgId")?))
}

async fn wecom_admission(ctx: &ReplyContext, xml: &str, corp_id: &str) -> Option<crate::channel_routes::InboundRoute> {
    let sender = xml_field(xml, "FromUserName")?;
    let agent_id = read_wecom_config(&ctx.home_dir, "wecom_agent_id").await?;
    if xml_field(xml, "AgentID")? != agent_id { return None; }
    let account = format!("{corp_id}:{agent_id}");
    crate::channel_routes::admit(ctx, "wecom", &account, &format!("wecom:{sender}"), &sender).await
        .map(|route| route.with_provider_event(xml_field(xml, "MsgId")))
}

async fn handle_message(msg_xml: &str, state: &Arc<WeComState>, corp_id: &str, admission: Option<crate::channel_routes::InboundRoute>) {
    if crate::product_policy::require_channel(&state.ctx.home_dir, "wecom").is_err() { return; }
    let msg_type = xml_field(msg_xml, "MsgType").unwrap_or_default();
    if msg_type != "text" {
        return;
    }
    let text = xml_field(msg_xml, "Content").unwrap_or_default();
    let from_user = xml_field(msg_xml, "FromUserName").unwrap_or_default();
    if text.trim().is_empty() || from_user.is_empty() {
        return;
    }

    let session_id = format!("wecom:{from_user}");
    let Some(agent_id) = read_wecom_config(&state.ctx.home_dir, "wecom_agent_id").await else { return; };
    if xml_field(msg_xml, "AgentID").as_deref() != Some(agent_id.as_str()) { return; }
    let account = format!("{corp_id}:{agent_id}");
    if wecom_account(&state.ctx.home_dir).await.as_deref() != Some(account.as_str()) { return; }
    let admission = admission.filter(|route| route.matches("wecom", &account, &session_id, &from_user));
    let admission = if crate::channel_routes::current(&state.ctx, admission.as_ref()).await { admission } else { None };
    if admission.is_none() && !crate::channel_routes::control(&text) {
        if crate::channel_routes::setup_notice(&state.ctx, &session_id, &from_user).await {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2),
                send_text(state, &from_user, crate::channel_routes::SETUP_NOTICE, None)).await;
        }
        return;
    }

    info!("📩 WeCom [{from_user}]: {}", truncate_bytes(&duduclaw_security::credential_detect::mask(&text), 80));

    // Chat commands
    if crate::chat_commands::is_command(&text) {
        if let Some(cmd) = crate::chat_commands::parse_command(&text, None) {
            let agent_id = admission.as_ref().map(|route| route.agent()).unwrap_or_default();
            if let Some(route) = admission.as_ref() {
                if !route.current(&state.ctx).await || !route.allows_session(&state.ctx, &session_id).await { return; }
            }
            // Same access gate as the reply path; a WeCom app conversation
            // here is one person's (`wecom:<user>`).
            let origin = crate::chat_commands::CommandOrigin {
                channel: "wecom",
                gate_session: &session_id,
                command_session: &session_id,
                sender: &from_user,
                text: &text,
                shared: false,
            };
            let reply =
                crate::chat_commands::handle_gated_command(&cmd, &state.ctx, &origin, agent_id)
                    .await;
            if !reply.trim().is_empty() {
                send_text(state, &from_user, &reply, None).await;
            }
            return;
        }
    }

    // Progress callback — WeCom has no typing API; forward tool progress and
    // the TodoUpdate task board as text messages (throttled 45 s; TodoUpdate
    // bypasses the throttle). Same pattern as Feishu.
    let progress_user = from_user.clone();
    let progress_state = state.clone();
    let last_progress = std::sync::Arc::new(std::sync::Mutex::new(
        std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(120))
            .unwrap_or_else(std::time::Instant::now),
    ));
    let progress_route = admission.clone();
    let progress_context = state.ctx.clone();
    let on_progress: crate::channel_reply::ProgressCallback = Box::new(move |event| {
        // Allowlist: dashboard-only events (Step / ModelInfo / Thinking) never
        // reach the channel — and never consume the progress throttle.
        if !forwards_progress(&event) {
            return;
        }
        let is_todo = matches!(
            event,
            crate::channel_reply::ProgressEvent::TodoUpdate { .. }
        );
        {
            let mut last = last_progress.lock().unwrap_or_else(|e| e.into_inner());
            let throttle =
                crate::channel_capabilities::progress_throttle_secs("wecom").unwrap_or(45);
            if !is_todo && last.elapsed().as_secs() < throttle {
                return;
            }
            *last = std::time::Instant::now();
        }
        let msg_text = event.to_display();
        let st = progress_state.clone();
        let user = progress_user.clone();
        let route = progress_route.clone();
        let context = progress_context.clone();
        tokio::spawn(async move {
            if !crate::channel_routes::current(&context, route.as_ref()).await { return; }
            send_text(&st, &user, &msg_text, None).await;
        });
    });

    // Thinking display: this platform cannot edit messages, so the answer
    // ends with one "💭 思考了 N 秒" line (+ summary for allowed senders).
    let thinking = crate::thinking::channel_presenter::ChannelThinking::new(
        "wecom",
        // One-to-one by construction: the reply goes out as an app message
        // to `touser = FromUserName` (the sender alone), never to a group.
        false,
        crate::trigger_route::texts::lang_for(&state.ctx.home_dir),
        None,
    );
    let on_progress = thinking.wrap(on_progress);
    let guarded = thinking
        .scope(crate::channel_routes::guarded(
            &state.ctx,
            admission.as_ref(),
            &account,
            crate::interactive_activity::human_turn_scope(
                &state.ctx.home_dir,
                build_guarded_reply_with_session(
                    &text,
                    &state.ctx,
                    &session_id,
                    &from_user,
                    Some(on_progress),
                ),
            ),
        ))
        .await;
    let thinking_footer = thinking.finish().await;
    if guarded.text.trim().is_empty() {
        warn!(from_user, "WeCom: reply is empty — skipping send");
        return;
    }
    let reply_text = crate::thinking::channel_presenter::with_footer(
        crate::channel_reply::text_only_document_reply(&state.ctx, &guarded, "wecom").await,
        thinking_footer.as_ref(),
    );

    // Rich reply: msgtype markdown (WeCom client renders a markdown subset);
    // fall back to plain text per chunk on rejection.
    for chunk in crate::channel_format::split_text(&reply_text, WECOM_TEXT_CHUNK) {
        if !guarded.still_valid().await {
            send_text(
                state,
                &from_user,
                crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT,
                None,
            )
            .await;
            return;
        }
        let sent_md = send_wecom_msg(state, &from_user, "markdown", &chunk, Some(&guarded), admission.as_ref().map(|route| route.account())).await;
        if !sent_md {
            if !guarded.still_valid().await {
                send_text(
                    state,
                    &from_user,
                    crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT,
                    None,
                )
                .await;
                return;
            }
            send_text_for_account(state, &from_user, &chunk, Some(&guarded), admission.as_ref().map(|route| route.account())).await;
            if !guarded.still_valid().await {
                send_text(
                    state,
                    &from_user,
                    crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT,
                    None,
                )
                .await;
                return;
            }
        }
    }
}

/// Send a text message (chunk-safe helper for progress / fallback paths).
async fn send_text(
    state: &Arc<WeComState>,
    touser: &str,
    text: &str,
    guarded: Option<&crate::channel_reply::GuardedReply>,
) {
    send_text_for_account(state, touser, text, guarded, None).await;
}

async fn send_text_for_account(
    state: &Arc<WeComState>, touser: &str, text: &str,
    guarded: Option<&crate::channel_reply::GuardedReply>, account: Option<&str>,
) -> bool {
    for chunk in crate::channel_format::split_text(text, WECOM_TEXT_CHUNK) {
        if crate::channel_reply::guard_lost(guarded).await {
            return false;
        }
        if !send_wecom_msg(state, touser, "text", &chunk, guarded, account).await {
            error!("WeCom send failed (touser: {touser})");
            return false;
        }
    }
    true
}

/// `POST /cgi-bin/message/send`. Returns `true` on errcode 0. Retries once
/// with a force-refreshed token on 40014 (invalid) / 42001 (expired).
async fn send_wecom_msg(
    state: &Arc<WeComState>,
    touser: &str,
    msgtype: &str,
    content: &str,
    guarded: Option<&crate::channel_reply::GuardedReply>,
    account: Option<&str>,
) -> bool {
    // WP-8A: re-read fresh rather than a value captured at task-spawn time.
    let agent_id = read_wecom_config(&state.ctx.home_dir, "wecom_agent_id")
        .await
        .unwrap_or_default();
    for attempt in 0..2 {
        let token = match state.get_token(attempt > 0).await {
            Ok(t) => t,
            Err(e) => {
                error!("WeCom token error: {e}");
                return false;
            }
        };
        if let Some(account) = account && wecom_account(&state.ctx.home_dir).await.as_deref() != Some(account) { return false; }
        if crate::channel_reply::guard_lost(guarded).await {
            return false;
        }
        let mut body = serde_json::json!({
            "touser": touser,
            "msgtype": msgtype,
            "agentid": agent_id.parse::<i64>().unwrap_or(0),
        });
        body[msgtype] = serde_json::json!({ "content": content });
        let resp = state
            .http
            .post(format!("{WECOM_API}/message/send"))
            .query(&[("access_token", token.as_str())])
            .json(&body)
            .send_authorized()
            .await;
        match resp {
            Ok(r) => {
                let v: serde_json::Value = match r.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        warn!("WeCom send parse error: {}", scrub_reqwest_err(e));
                        return false;
                    }
                };
                match v.get("errcode").and_then(|c| c.as_i64()).unwrap_or(-1) {
                    0 => return true,
                    // 40014 invalid access_token / 42001 access_token expired
                    40014 | 42001 if attempt == 0 => continue,
                    code => {
                        let errmsg = v.get("errmsg").and_then(|m| m.as_str()).unwrap_or("");
                        warn!("WeCom send errcode {code}: {}", truncate_bytes(&duduclaw_security::credential_detect::mask(errmsg), 200));
                        return false;
                    }
                }
            }
            Err(e) => {
                warn!("WeCom send error: {}", e);
                return false;
            }
        }
    }
    false
}

/// Delegation-forwarding / proactive send path: reads global config, fetches
/// a fresh access token, and sends `text` chunks to `touser`. Standalone so
/// the dispatcher can forward without a `ReplyContext`.
pub async fn send_text_via_config(home_dir: &Path, touser: &str, text: &str) -> Result<(), String> {
    crate::product_policy::require_channel(home_dir, "wecom")?;
    let corp_id = read_wecom_config(home_dir, "wecom_corp_id")
        .await
        .unwrap_or_default();
    let corp_secret = read_wecom_config(home_dir, "wecom_corp_secret")
        .await
        .unwrap_or_default();
    let agent_id = read_wecom_config(home_dir, "wecom_agent_id")
        .await
        .unwrap_or_default();
    if corp_id.is_empty() || corp_secret.is_empty() || agent_id.is_empty() {
        return Err("wecom_corp_id / wecom_corp_secret / wecom_agent_id not configured".into());
    }
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_default();
    let (token, _) = fetch_access_token(&http, &corp_id, &corp_secret).await?;
    for (i, chunk) in crate::channel_format::split_text(text, WECOM_TEXT_CHUNK)
        .iter()
        .enumerate()
    {
        let body = serde_json::json!({
            "touser": touser,
            "msgtype": "text",
            "agentid": agent_id.parse::<i64>().unwrap_or(0),
            "text": { "content": chunk },
        });
        let resp: serde_json::Value = http
            .post(format!("{WECOM_API}/message/send"))
            .query(&[("access_token", token.as_str())])
            .json(&body)
            .send_authorized()
            .await
            .map_err(|e| format!("wecom send chunk {}: {}", i + 1, e))?
            .json()
            .await
            .map_err(|e| format!("wecom send parse chunk {}: {}", i + 1, scrub_reqwest_err(e)))?;
        let errcode = resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1);
        if errcode != 0 {
            let errmsg = resp
                .get("errmsg")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            return Err(format!(
                "WeCom errcode {errcode} on chunk {}: {errmsg}",
                i + 1
            ));
        }
    }
    Ok(())
}

/// Computer Use photo path: upload the PNG as temporary media
/// (`POST /cgi-bin/media/upload?type=image`) and send an image message.
pub async fn send_photo_via_config(
    home_dir: &Path,
    touser: &str,
    png_data: &[u8],
) -> Result<(), String> {
    crate::product_policy::require_channel(home_dir, "wecom")?;
    let corp_id = read_wecom_config(home_dir, "wecom_corp_id")
        .await
        .unwrap_or_default();
    let corp_secret = read_wecom_config(home_dir, "wecom_corp_secret")
        .await
        .unwrap_or_default();
    let agent_id = read_wecom_config(home_dir, "wecom_agent_id")
        .await
        .unwrap_or_default();
    if corp_id.is_empty() || corp_secret.is_empty() || agent_id.is_empty() {
        return Err("wecom_corp_id / wecom_corp_secret / wecom_agent_id not configured".into());
    }
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .unwrap_or_default();
    let (token, _) = fetch_access_token(&http, &corp_id, &corp_secret).await?;

    // Step 1: upload temporary media → media_id.
    let part = reqwest::multipart::Part::bytes(png_data.to_vec())
        .file_name("screenshot.png")
        .mime_str("image/png")
        .map_err(scrub_reqwest_err)?;
    let form = reqwest::multipart::Form::new().part("media", part);
    let upload: serde_json::Value = http
        .post(format!("{WECOM_API}/media/upload"))
        .query(&[("access_token", token.as_str()), ("type", "image")])
        .multipart(form)
        .send_authorized()
        .await
        .map_err(|e| format!("wecom media upload: {}", e))?
        .json()
        .await
        .map_err(|e| format!("wecom media upload parse: {}", scrub_reqwest_err(e)))?;
    let errcode = upload.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1);
    if errcode != 0 {
        let errmsg = upload
            .get("errmsg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        return Err(format!("WeCom media upload errcode {errcode}: {errmsg}"));
    }
    let media_id = upload
        .get("media_id")
        .and_then(|v| v.as_str())
        .ok_or("WeCom media upload: no media_id")?;

    // Step 2: send the image message.
    let body = serde_json::json!({
        "touser": touser,
        "msgtype": "image",
        "agentid": agent_id.parse::<i64>().unwrap_or(0),
        "image": { "media_id": media_id },
    });
    let resp: serde_json::Value = http
        .post(format!("{WECOM_API}/message/send"))
        .query(&[("access_token", token.as_str())])
        .json(&body)
        .send_authorized()
        .await
        .map_err(|e| format!("wecom sendImage: {}", e))?
        .json()
        .await
        .map_err(|e| format!("wecom sendImage parse: {}", scrub_reqwest_err(e)))?;
    let errcode = resp.get("errcode").and_then(|v| v.as_i64()).unwrap_or(-1);
    if errcode != 0 {
        let errmsg = resp
            .get("errmsg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        return Err(format!("WeCom sendImage errcode {errcode}: {errmsg}"));
    }
    Ok(())
}

async fn read_wecom_config(home_dir: &Path, field: &str) -> Option<String> {
    if crate::product_policy::require_channel(home_dir, "wecom").is_err() { return None; }
    crate::config_crypto::read_encrypted_config_field(home_dir, "channels", field).await
}

// ── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rm246_wecom_control_requires_both_configured_corp_and_application() {
        let (home, ctx, _runtime, _calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
        std::fs::write(home.path().join("config.toml"), "[channels]\nwecom_corp_id='corp'\nwecom_agent_id='12'\n").unwrap();
        let control = "<xml><MsgType>text</MsgType><FromUserName>human</FromUserName><MsgId>event</MsgId><AgentID>12</AgentID></xml>";
        assert!(wecom_control(&ctx, control, "corp").await.is_some());
        assert!(wecom_control(&ctx, control, "other").await.is_none());
        assert!(wecom_control(&ctx, &control.replace(">12<", ">13<"), "corp").await.is_none());
    }

    /// A structurally valid EncodingAESKey (43 chars, [a-zA-Z0-9]).
    const TEST_AES_KEY: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP0";
    const TEST_CORP_ID: &str = "wx5823bf96d3bd56c7";

    #[test]
    fn test_derive_aes_key() {
        let key = derive_aes_key(TEST_AES_KEY).expect("43-char key derives");
        assert_eq!(key.len(), 32);
        // Wrong length → fail-closed.
        assert!(derive_aes_key("short").is_none());
        assert!(derive_aes_key(&"a".repeat(44)).is_none());
        // Invalid base64 chars → fail-closed.
        assert!(derive_aes_key(&"!".repeat(43)).is_none());
    }

    /// Known-answer test: signature computed independently with Python
    /// hashlib over the same sorted-concat input.
    /// sorted(["QDG6eK","1409659589","263014780","dGVzdF9lbmNyeXB0ZWRfYmxvYg=="])
    /// → "1409659589" + "263014780" + "QDG6eK" + "dGVzdF9lbmNyeXB0ZWRfYmxvYg=="
    #[test]
    fn test_wecom_signature_known_answer() {
        let sig = wecom_msg_signature(
            "QDG6eK",
            "1409659589",
            "263014780",
            "dGVzdF9lbmNyeXB0ZWRfYmxvYg==",
        );
        assert_eq!(sig, "984793529f986275f6c59d4df8af895ce87251f6");
        assert!(verify_wecom_signature(
            "QDG6eK",
            "1409659589",
            "263014780",
            "dGVzdF9lbmNyeXB0ZWRfYmxvYg==",
            "984793529f986275f6c59d4df8af895ce87251f6",
        ));
        // Tampered signature / token rejected (fail-closed).
        assert!(!verify_wecom_signature(
            "QDG6eK",
            "1409659589",
            "263014780",
            "dGVzdF9lbmNyeXB0ZWRfYmxvYg==",
            "deadbeef",
        ));
        assert!(!verify_wecom_signature(
            "wrong-token",
            "1409659589",
            "263014780",
            "dGVzdF9lbmNyeXB0ZWRfYmxvYg==",
            "984793529f986275f6c59d4df8af895ce87251f6",
        ));
    }

    #[test]
    fn test_crypto_round_trip() {
        let key = derive_aes_key(TEST_AES_KEY).unwrap();
        let msg = "<xml><Content><![CDATA[你好，嘟嘟爪 🐾]]></Content></xml>";
        let encrypted = encrypt_wecom_message(&key, msg, TEST_CORP_ID);
        let decrypted = decrypt_wecom_message(&key, &encrypted, TEST_CORP_ID).unwrap();
        assert_eq!(decrypted, msg);
    }

    #[test]
    fn test_decrypt_rejects_wrong_receiveid() {
        let key = derive_aes_key(TEST_AES_KEY).unwrap();
        let encrypted = encrypt_wecom_message(&key, "hello", TEST_CORP_ID);
        let err = decrypt_wecom_message(&key, &encrypted, "other_corp").unwrap_err();
        assert!(err.contains("receiveid"));
    }

    #[test]
    fn test_decrypt_rejects_tampered_ciphertext() {
        let key = derive_aes_key(TEST_AES_KEY).unwrap();
        let encrypted = encrypt_wecom_message(&key, "hello", TEST_CORP_ID);
        let mut raw = base64::engine::general_purpose::STANDARD
            .decode(&encrypted)
            .unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        let tampered = base64::engine::general_purpose::STANDARD.encode(&raw);
        assert!(decrypt_wecom_message(&key, &tampered, TEST_CORP_ID).is_err());
    }

    #[test]
    fn test_decrypt_rejects_garbage() {
        let key = derive_aes_key(TEST_AES_KEY).unwrap();
        assert!(decrypt_wecom_message(&key, "not-base64!!!", TEST_CORP_ID).is_err());
        // Valid base64 but not block-aligned.
        assert!(decrypt_wecom_message(&key, "YWJj", TEST_CORP_ID).is_err());
        // Block-aligned zeros → padding check fails.
        let zeros = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        assert!(decrypt_wecom_message(&key, &zeros, TEST_CORP_ID).is_err());
    }

    // ── LOW-B: replay window ──
    #[test]
    fn test_timestamp_freshness_window() {
        let now = 1_700_000_000i64;
        // Fresh: exact, +30 min, -30 min, boundary ±1h.
        assert!(wecom_timestamp_fresh(&now.to_string(), now));
        assert!(wecom_timestamp_fresh(&(now - 1800).to_string(), now));
        assert!(wecom_timestamp_fresh(&(now + 1800).to_string(), now));
        assert!(wecom_timestamp_fresh(&(now - 3600).to_string(), now));
        // Stale in either direction → reject (replay protection).
        assert!(!wecom_timestamp_fresh(&(now - 3601).to_string(), now));
        assert!(!wecom_timestamp_fresh(&(now + 3601).to_string(), now));
        // Non-numeric / empty → reject (fail-closed).
        assert!(!wecom_timestamp_fresh("not-a-number", now));
        assert!(!wecom_timestamp_fresh("", now));
    }

    // ── HIGH-A: reqwest error scrubbing ──
    #[tokio::test]
    async fn test_scrub_reqwest_err_strips_secret_bearing_url() {
        // Connect to the discard port on loopback — fails fast without any
        // outbound network. The request URL deliberately embeds a secret in
        // the query string, mirroring the real gettoken shape.
        let client = reqwest::Client::new();
        let err = client
            .get("http://127.0.0.1:9/gettoken?corpid=x&corpsecret=SECRET_LEAK_MARKER")
            .timeout(std::time::Duration::from_millis(300))
            .send()
            .await
            .expect_err("request to the discard port must fail");
        let scrubbed = scrub_reqwest_err(err);
        assert!(
            !scrubbed.contains("SECRET_LEAK_MARKER"),
            "scrubbed error must not carry the query secret: {scrubbed}"
        );
        assert!(
            !scrubbed.contains("corpsecret"),
            "scrubbed error must not carry the URL at all: {scrubbed}"
        );
        assert!(!scrubbed.is_empty(), "scrub must keep the error kind text");
    }

    #[test]
    fn test_xml_field_extraction() {
        let xml = "<xml><ToUserName><![CDATA[wx5823bf96d3bd56c7]]></ToUserName>\
                   <Encrypt><![CDATA[abc+def/123==]]></Encrypt>\
                   <AgentID>1000002</AgentID></xml>";
        assert_eq!(
            xml_field(xml, "ToUserName").as_deref(),
            Some("wx5823bf96d3bd56c7")
        );
        assert_eq!(xml_field(xml, "Encrypt").as_deref(), Some("abc+def/123=="));
        assert_eq!(xml_field(xml, "AgentID").as_deref(), Some("1000002"));
        assert_eq!(xml_field(xml, "Missing"), None);
    }

    #[test]
    fn test_decrypted_message_xml_fields() {
        let msg = "<xml><ToUserName><![CDATA[corp]]></ToUserName>\
                   <FromUserName><![CDATA[zhangsan]]></FromUserName>\
                   <MsgType><![CDATA[text]]></MsgType>\
                   <Content><![CDATA[午餐吃什麼？]]></Content>\
                   <MsgId>1234567890123456</MsgId></xml>";
        assert_eq!(xml_field(msg, "MsgType").as_deref(), Some("text"));
        assert_eq!(xml_field(msg, "FromUserName").as_deref(), Some("zhangsan"));
        assert_eq!(xml_field(msg, "Content").as_deref(), Some("午餐吃什麼？"));
    }

    // ── WP-8A / credentials doctrine P2: resolve_wecom_creds ────────────

    async fn write_config(home: &Path, body: &str) {
        tokio::fs::write(home.join("config.toml"), body)
            .await
            .unwrap();
    }

    const FULL_CREDS_TOML: &str = concat!(
        "[channels]\n",
        "wecom_corp_id = \"wxCORP123\"\n",
        "wecom_corp_secret = \"SECRETXYZ\"\n",
        "wecom_callback_token = \"TOKEN123\"\n",
        "wecom_encoding_aes_key = \"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP0\"\n",
        "wecom_agent_id = \"1000002\"\n",
    );

    #[tokio::test]
    async fn resolve_wecom_creds_reads_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_config(home, FULL_CREDS_TOML).await;

        let creds = resolve_wecom_creds(home).await.expect("fully configured");
        assert_eq!(creds.corp_id, "wxCORP123");
        assert_eq!(creds.corp_secret, "SECRETXYZ");
        assert_eq!(creds.callback_token, "TOKEN123");
        assert_eq!(creds.aes_key, derive_aes_key(TEST_AES_KEY).unwrap());
    }

    #[tokio::test]
    async fn resolve_wecom_creds_is_none_when_any_required_field_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        write_config(
            home,
            "[channels]\nwecom_corp_secret = \"S\"\nwecom_callback_token = \"T\"\nwecom_encoding_aes_key = \"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP0\"\n",
        )
        .await;
        assert!(resolve_wecom_creds(home).await.is_none(), "missing corp_id");

        write_config(
            home,
            "[channels]\nwecom_corp_id = \"C\"\nwecom_callback_token = \"T\"\nwecom_encoding_aes_key = \"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP0\"\n",
        )
        .await;
        assert!(
            resolve_wecom_creds(home).await.is_none(),
            "missing corp_secret"
        );

        write_config(
            home,
            "[channels]\nwecom_corp_id = \"C\"\nwecom_corp_secret = \"S\"\nwecom_encoding_aes_key = \"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP0\"\n",
        )
        .await;
        assert!(
            resolve_wecom_creds(home).await.is_none(),
            "missing callback_token"
        );

        write_config(
            home,
            "[channels]\nwecom_corp_id = \"C\"\nwecom_corp_secret = \"S\"\nwecom_callback_token = \"T\"\nwecom_encoding_aes_key = \"too-short\"\n",
        )
        .await;
        assert!(
            resolve_wecom_creds(home).await.is_none(),
            "malformed EncodingAESKey"
        );
    }

    /// The WP-8A property under test: two resolves against a changed config
    /// return different credentials — no process-lifetime caching.
    #[tokio::test]
    async fn resolve_wecom_creds_reflects_a_rotated_callback_token_without_any_cache() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_config(home, FULL_CREDS_TOML).await;
        let first = resolve_wecom_creds(home).await.unwrap();
        assert_eq!(first.callback_token, "TOKEN123");

        write_config(
            home,
            "[channels]\nwecom_corp_id = \"wxCORP123\"\nwecom_corp_secret = \"SECRETXYZ\"\nwecom_callback_token = \"ROTATED456\"\nwecom_encoding_aes_key = \"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP0\"\n",
        )
        .await;
        let second = resolve_wecom_creds(home).await.unwrap();
        assert_eq!(
            second.callback_token, "ROTATED456",
            "a second resolve must see the rotated token, not a cached first read"
        );
    }

    #[tokio::test]
    async fn resolve_wecom_creds_reflects_removal() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_config(home, FULL_CREDS_TOML).await;
        assert!(resolve_wecom_creds(home).await.is_some());

        write_config(home, "[channels]\n").await;
        assert!(
            resolve_wecom_creds(home).await.is_none(),
            "a removed credential set must read as unconfigured on the very next call"
        );
    }
}

/// Progress-callback filter: only events a text channel can render
/// (allowlist — Step / ModelInfo / Thinking are dashboard-only and would
/// otherwise reach the customer as an empty or unintended message).
pub(crate) fn forwards_progress(event: &crate::channel_reply::ProgressEvent) -> bool {
    event.is_channel_text()
}
