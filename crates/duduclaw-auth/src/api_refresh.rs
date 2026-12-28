//! Stateful sliding API refresh token families (RM-255).
//!
//! Only SHA-256 digests enter `users.db`. Refresh bearer tokens use the
//! `ddc_rt_<family_uuid>.<generation>.<hmac_sha256_hex>` format signed with an
//! independent owner-only (0600) HMAC key (`<db>.api-refresh-key`), so a
//! database-only disclosure cannot forge bearer credentials.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tracing::warn;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::models::{AccessLevel, User, UserStatus};
use crate::org::OrgError;
use crate::user_update::{UserUpdate, UserWriteError};
use crate::UserDb;

type Result<T> = std::result::Result<T, String>;

const DENIED: &str = "authentication expired; please sign in again";

/// Authentication snapshot for a self-service credential change.
#[derive(Clone, Copy)]
pub struct PasswordChangeProof<'a> {
    pub expected_epoch: u64,
    pub expected_session_id: Option<&'a str>,
    pub expected_iat: Option<u64>,
    pub access_expires_at: Option<u64>,
    /// True only after verifying the current password for this user and epoch.
    pub current_password_verified: bool,
}

/// Prefix for all stateful API refresh tokens.
pub const API_REFRESH_PREFIX: &str = "ddc_rt_";
/// Upper bound on valid `ddc_rt_` token string length.
pub const MAX_API_REFRESH_TOKEN_LEN: usize = 168;

/// Allowed range and default for access JWT lifetime (minutes).
pub const MIN_ACCESS_TTL_MINS: u64 = 5;
pub const MAX_ACCESS_TTL_MINS: u64 = 60;
pub const DEFAULT_ACCESS_TTL_MINS: u64 = 30;

/// Allowed range and default for sliding idle refresh window (days).
pub const MIN_REFRESH_IDLE_DAYS: u64 = 1;
pub const MAX_REFRESH_IDLE_DAYS: u64 = 90;
pub const DEFAULT_REFRESH_IDLE_DAYS: u64 = 7;

/// Allowed range and default for hard absolute refresh ceiling (days).
pub const MIN_REFRESH_MAX_DAYS: u64 = 1;
pub const MAX_REFRESH_MAX_DAYS: u64 = 365;
pub const DEFAULT_REFRESH_MAX_DAYS: u64 = 90;

/// Allowed range and default for fingerprint-bound rotation grace window (seconds).
pub const MIN_REFRESH_GRACE_SECS: u64 = 0;
pub const MAX_REFRESH_GRACE_SECS: u64 = 30;
pub const DEFAULT_REFRESH_GRACE_SECS: u64 = 10;

/// Maximum retries allowed for the previous generation within the grace window.
pub const MAX_GRACE_HITS: i64 = 2;
/// Maximum concurrent active API refresh families per account (LRU evicted).
pub const MAX_ACTIVE_API_SESSIONS: i64 = 32;
/// Maximum retained rows (active + exchanged + revoked) per account.
pub const MAX_RETAINED_API_SESSIONS: i64 = 128;
/// Minimum tombstone retention period after expiry or revocation (7 days).
pub const API_REFRESH_RETENTION_SECS: i64 = 7 * 86400;
/// Automatic sunset duration after `api_refresh_cutover_at` (7 days + 300s).
pub const LEGACY_SUNSET_SECS: i64 = 7 * 86400 + 300;
/// Retention window after `legacy_exp` for single-upgrade records (24 hours).
pub const LEGACY_UPGRADE_RETENTION_AFTER_EXP_SECS: i64 = 86400;
/// Maximum age of a fresh login family eligible for `/api/session/remember`.
pub const REMEMBER_EXCHANGE_WINDOW_SECS: i64 = 300;
/// Bounded size of the in-memory grace access JWT cache.
pub const GRACE_CACHE_MAX_ENTRIES: usize = 4096;
/// Hard ceiling on in-memory grace cache entry TTL (seconds).
pub const GRACE_CACHE_MAX_TTL_SECS: i64 = 30;

/// Transition policy for legacy pre-cutover stateless refresh JWTs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LegacyStatelessRefreshMode {
    /// Allow one-time upgrade of pre-cutover JWTs until `cutover_at + 7d + 300s`.
    #[default]
    Grace,
    /// Immediately reject all stateless refresh JWTs.
    Reject,
}

/// Configurable RM-255 session policy (`config.toml [auth]`).
///
/// Out-of-range values always fail closed to safe defaults via [`Self::sanitize`]
/// so misconfiguration can never mint unbounded or permanent tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiRefreshPolicy {
    pub access_ttl_mins: u64,
    pub refresh_idle_days: u64,
    pub refresh_max_days: u64,
    pub refresh_grace_secs: u64,
    pub legacy_stateless_refresh_mode: LegacyStatelessRefreshMode,
}

impl Default for ApiRefreshPolicy {
    fn default() -> Self {
        Self {
            access_ttl_mins: DEFAULT_ACCESS_TTL_MINS,
            refresh_idle_days: DEFAULT_REFRESH_IDLE_DAYS,
            refresh_max_days: DEFAULT_REFRESH_MAX_DAYS,
            refresh_grace_secs: DEFAULT_REFRESH_GRACE_SECS,
            legacy_stateless_refresh_mode: LegacyStatelessRefreshMode::Grace,
        }
    }
}

impl ApiRefreshPolicy {
    /// Validate and clamp every field fail-closed to safe defaults.
    pub fn sanitize(mut self) -> Self {
        if !(MIN_ACCESS_TTL_MINS..=MAX_ACCESS_TTL_MINS).contains(&self.access_ttl_mins) {
            warn!(
                configured = self.access_ttl_mins,
                default = DEFAULT_ACCESS_TTL_MINS,
                "auth.access_ttl_mins out of range (5..=60); falling back to safe default"
            );
            self.access_ttl_mins = DEFAULT_ACCESS_TTL_MINS;
        }
        if !(MIN_REFRESH_MAX_DAYS..=MAX_REFRESH_MAX_DAYS).contains(&self.refresh_max_days) {
            warn!(
                configured = self.refresh_max_days,
                default = DEFAULT_REFRESH_MAX_DAYS,
                "auth.refresh_max_days out of range (1..=365); falling back to safe default"
            );
            self.refresh_max_days = DEFAULT_REFRESH_MAX_DAYS;
        }
        if !(MIN_REFRESH_IDLE_DAYS..=MAX_REFRESH_IDLE_DAYS).contains(&self.refresh_idle_days) {
            warn!(
                configured = self.refresh_idle_days,
                default = DEFAULT_REFRESH_IDLE_DAYS,
                "auth.refresh_idle_days out of range (1..=90); falling back to safe default"
            );
            self.refresh_idle_days = DEFAULT_REFRESH_IDLE_DAYS;
        }
        if self.refresh_idle_days > self.refresh_max_days {
            warn!(
                idle_days = self.refresh_idle_days,
                max_days = self.refresh_max_days,
                "auth.refresh_idle_days exceeds auth.refresh_max_days; clamping idle to max"
            );
            self.refresh_idle_days = self.refresh_max_days;
        }
        if self.refresh_grace_secs > MAX_REFRESH_GRACE_SECS {
            warn!(
                configured = self.refresh_grace_secs,
                default = DEFAULT_REFRESH_GRACE_SECS,
                "auth.refresh_grace_secs out of range (0..=30); falling back to safe default"
            );
            self.refresh_grace_secs = DEFAULT_REFRESH_GRACE_SECS;
        }
        self
    }

    /// Effective bounded access JWT TTL in seconds (always within `300..=3600`).
    pub fn access_ttl_secs(&self) -> u64 {
        let mins = if (MIN_ACCESS_TTL_MINS..=MAX_ACCESS_TTL_MINS).contains(&self.access_ttl_mins) {
            self.access_ttl_mins
        } else {
            DEFAULT_ACCESS_TTL_MINS
        };
        mins * 60
    }

    /// Effective bounded absolute refresh lifetime ceiling in seconds.
    pub fn refresh_max_secs(&self) -> i64 {
        let days = if (MIN_REFRESH_MAX_DAYS..=MAX_REFRESH_MAX_DAYS).contains(&self.refresh_max_days) {
            self.refresh_max_days
        } else {
            DEFAULT_REFRESH_MAX_DAYS
        };
        (days as i64) * 86400
    }

    /// Effective bounded sliding idle refresh lifetime in seconds (`<= refresh_max_secs`).
    pub fn refresh_idle_secs(&self) -> i64 {
        let max_days = if (MIN_REFRESH_MAX_DAYS..=MAX_REFRESH_MAX_DAYS).contains(&self.refresh_max_days) {
            self.refresh_max_days
        } else {
            DEFAULT_REFRESH_MAX_DAYS
        };
        let idle_days = if (MIN_REFRESH_IDLE_DAYS..=MAX_REFRESH_IDLE_DAYS).contains(&self.refresh_idle_days) {
            self.refresh_idle_days
        } else {
            DEFAULT_REFRESH_IDLE_DAYS
        };
        (idle_days.min(max_days) as i64) * 86400
    }

    /// Effective bounded grace window duration in seconds (always within `0..=30`).
    pub fn refresh_grace_secs(&self) -> i64 {
        if self.refresh_grace_secs <= MAX_REFRESH_GRACE_SECS {
            self.refresh_grace_secs as i64
        } else {
            DEFAULT_REFRESH_GRACE_SECS as i64
        }
    }
}

/// Request metadata recorded when minting a new API session family.
#[derive(Debug, Clone, Copy)]
pub struct ApiSessionMeta<'a> {
    pub label: &'a str,
    pub ip: Option<&'a str>,
    pub now: i64,
}

/// Request context supplied to refresh rotation and legacy upgrade endpoints.
#[derive(Debug, Clone, Copy)]
pub struct ApiRefreshContext<'a> {
    pub user_agent: Option<&'a str>,
    /// Trusted client IP resolved via the gateway's proxy-aware client IP helper.
    pub ip: Option<&'a str>,
    pub now: i64,
    /// True when the caller identified a known unupgraded first-party client
    /// for `legacy_client_replay` audit classification. Never relaxes revocation.
    pub legacy_client_hint: bool,
}

/// Issued or rotated API session token bundle. Secrets are redacted in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiSessionTokens {
    pub access_token: String,
    pub access_expires_at: i64,
    pub refresh_token: String,
    pub session_id: String,
    pub generation: u64,
    pub idle_expires_at: i64,
    pub absolute_expires_at: i64,
}

impl std::fmt::Debug for ApiSessionTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiSessionTokens")
            .field("access_token", &"[REDACTED]")
            .field("access_expires_at", &self.access_expires_at)
            .field("refresh_token", &"[REDACTED]")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .field("idle_expires_at", &self.idle_expires_at)
            .field("absolute_expires_at", &self.absolute_expires_at)
            .finish()
    }
}

/// Public session listing item returned by `GET /api/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiSessionInfo {
    pub id: String,
    pub kind: &'static str,
    pub label: String,
    pub ip: Option<String>,
    pub created_at: i64,
    pub last_used_at: i64,
    pub idle_expires_at: i64,
    pub absolute_expires_at: i64,
}

/// Result of a successful API refresh rotation or bounded grace-window replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiRefreshOutcome {
    Rotated(ApiSessionTokens),
    GraceHit(ApiSessionTokens),
}

impl ApiRefreshOutcome {
    pub fn tokens(&self) -> &ApiSessionTokens {
        match self {
            Self::Rotated(tokens) | Self::GraceHit(tokens) => tokens,
        }
    }

    pub fn into_tokens(self) -> ApiSessionTokens {
        match self {
            Self::Rotated(tokens) | Self::GraceHit(tokens) => tokens,
        }
    }

    pub fn is_grace_hit(&self) -> bool {
        matches!(self, Self::GraceHit(_))
    }
}

/// Failure modes for API refresh rotation and legacy upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiRefreshError {
    Unauthorized,
    ReuseDetected {
        family_id: String,
        reason: &'static str,
    },
    Storage(String),
}

impl std::fmt::Display for ApiRefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str(DENIED),
            Self::ReuseDetected { reason, .. } => write!(f, "{DENIED} ({reason})"),
            Self::Storage(err) => write!(f, "api refresh storage error: {err}"),
        }
    }
}

impl std::error::Error for ApiRefreshError {}

impl From<ApiRefreshError> for String {
    fn from(err: ApiRefreshError) -> Self {
        err.to_string()
    }
}

struct GraceCacheEntry {
    user_id: String,
    generation: u64,
    access_token: Zeroizing<String>,
    access_exp: i64,
    expires_at: i64,
}

/// Bounded in-memory cache of the exact access JWT minted at rotation so
/// fingerprint-verified grace retries return the same token without extending
/// its `exp`. Never persisted to disk.
pub(crate) struct GraceAccessCache {
    entries: Mutex<HashMap<String, GraceCacheEntry>>,
}

impl GraceAccessCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn insert(
        &self,
        family_id: &str,
        user_id: &str,
        generation: u64,
        access_token: String,
        access_exp: i64,
        grace_until: i64,
        now: i64,
    ) {
        if grace_until <= now || access_exp <= now {
            return;
        }
        let expires_at = grace_until.min(now.saturating_add(GRACE_CACHE_MAX_TTL_SECS));
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= GRACE_CACHE_MAX_ENTRIES {
            map.retain(|_, entry| entry.expires_at >= now && entry.access_exp > now);
        }
        if map.len() >= GRACE_CACHE_MAX_ENTRIES
            && let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
        map.insert(
            family_id.to_owned(),
            GraceCacheEntry {
                user_id: user_id.to_owned(),
                generation,
                access_token: Zeroizing::new(access_token),
                access_exp,
                expires_at,
            },
        );
    }

    pub(crate) fn get(&self, family_id: &str, generation: u64, now: i64) -> Option<(String, i64)> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.get(family_id)?;
        if entry.generation == generation && now <= entry.expires_at && now < entry.access_exp {
            Some((entry.access_token.as_str().to_owned(), entry.access_exp))
        } else {
            None
        }
    }

    pub(crate) fn evict_family(&self, family_id: &str) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(family_id);
    }

    pub(crate) fn evict_user(&self, user_id: &str) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, entry| entry.user_id != user_id);
    }

    #[cfg(test)]
    pub(crate) fn clear(&self) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.clear();
    }
}

/// Prefix check used by bearer access surfaces to refuse API refresh tokens
/// before touching JWT verification or the database.
pub fn is_api_refresh_token(raw: &str) -> bool {
    raw.starts_with(API_REFRESH_PREFIX)
}

/// Normalize a `User-Agent` header into a bounded canonical string.
pub fn normalize_user_agent(ua: Option<&str>) -> String {
    let raw = ua.unwrap_or("");
    let mut normalized = String::with_capacity(raw.len().min(256));
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                normalized.push(' ');
                prev_space = true;
            }
        } else {
            normalized.push(ch);
            prev_space = false;
        }
    }
    let trimmed = normalized.trim();
    duduclaw_core::truncate_chars(trimmed, 256)
}

/// Compute SHA-256 fingerprint of normalized `User-Agent` and trusted client IP.
pub fn request_fingerprint(user_agent: Option<&str>, trusted_client_ip: Option<&str>) -> String {
    let ua = normalize_user_agent(user_agent);
    let ip = trusted_client_ip.unwrap_or("").trim();
    sha256_hex(&format!("{ua}\0{ip}"))
}

/// Parse non-secret `(family_id, generation)` from a syntactically valid
/// `ddc_rt_` token without verifying its MAC.
pub fn parse_token_public_parts(raw: &str) -> Option<(&str, u64)> {
    let (family, generation, _) = parse_token_parts(raw).ok()?;
    Some((family, generation))
}

fn sha256_hex(secret: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, secret.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn sign_token(key: &hmac::Key, family: &str, generation: u64) -> String {
    let payload = format!("api-rt-v1:{family}.{generation}");
    let tag = hmac::sign(key, payload.as_bytes());
    let mac: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("{API_REFRESH_PREFIX}{family}.{generation}.{mac}")
}

fn parse_token_parts(raw: &str) -> Result<(&str, u64, Vec<u8>)> {
    if raw.len() > MAX_API_REFRESH_TOKEN_LEN {
        return Err(DENIED.into());
    }
    let rest = raw.strip_prefix(API_REFRESH_PREFIX).ok_or(DENIED)?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 3 || Uuid::parse_str(parts[0]).is_err() || parts[2].len() != 64 {
        return Err(DENIED.into());
    }
    let generation = parts[1].parse::<u64>().map_err(|_| DENIED)?;
    if generation.to_string() != parts[1] {
        return Err(DENIED.into());
    }
    if !parts[2]
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(DENIED.into());
    }
    let mac = parts[2]
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let hi = (pair[0] as char).to_digit(16).ok_or(DENIED)?;
            let lo = (pair[1] as char).to_digit(16).ok_or(DENIED)?;
            Ok(((hi << 4) | lo) as u8)
        })
        .collect::<Result<Vec<u8>>>()?;
    Ok((parts[0], generation, mac))
}

fn verify_token_mac(key: &hmac::Key, family: &str, generation: u64, mac: &[u8]) -> bool {
    let payload = format!("api-rt-v1:{family}.{generation}");
    hmac::verify(key, payload.as_bytes(), mac).is_ok()
}

fn audit(
    conn: &Connection,
    user_id: &str,
    action: &str,
    target: &str,
    detail: Option<&str>,
    ip: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO auth_audit_log(user_id, action, target, detail, ip, timestamp)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            user_id,
            action,
            target,
            detail,
            ip,
            chrono::Utc::now().to_rfc3339()
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Load or atomically create the independent 0600 HMAC signing key
/// (`<db_path>.api-refresh-key`) for API refresh token families.
///
/// Fails closed if `api_refresh_families` already holds rows while the key file
/// is missing, corrupted, or not a regular file.
pub(crate) fn load_key(db_path: &Path, conn: &Connection) -> Result<hmac::Key> {
    if db_path == Path::new(":memory:") {
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| "failed to generate ephemeral api refresh key".to_string())?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &bytes);
        bytes.zeroize();
        return Ok(key);
    }
    use std::io::Write;
    let path = db_path.with_extension("api-refresh-key");
    if !path.try_exists().map_err(|e| e.to_string())? {
        let table_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='api_refresh_families')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if table_exists
            && conn
                .query_row("SELECT EXISTS(SELECT 1 FROM api_refresh_families)", [], |r| {
                    r.get::<_, bool>(0)
                })
                .map_err(|e| e.to_string())?
        {
            return Err(
                "api refresh signing key is missing; restore the original key".to_string(),
            );
        }
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| "failed to generate api refresh signing key".to_string())?;
        let temp = path.with_extension(format!("api-refresh-key-{}", Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(|e| e.to_string())?;
        let write_result = (|| -> std::io::Result<()> {
            duduclaw_core::platform::set_owner_only(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            match std::fs::hard_link(&temp, &path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(e),
            }
        })();
        bytes.zeroize();
        let _ = std::fs::remove_file(&temp);
        write_result.map_err(|e| e.to_string())?;
        #[cfg(unix)]
        std::fs::File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new(".")),
        )
        .and_then(|dir| dir.sync_all())
        .map_err(|e| e.to_string())?;
    }
    if !std::fs::symlink_metadata(&path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_file()
    {
        return Err("api refresh signing key must be a regular file".to_string());
    }
    duduclaw_core::platform::set_owner_only(&path).map_err(|e| e.to_string())?;
    let mut bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    if bytes.len() != 32 {
        bytes.zeroize();
        return Err("api refresh signing key is invalid".to_string());
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, &bytes);
    bytes.zeroize();
    Ok(key)
}

/// Idempotent logical migration `AUTH-M01` for `api_refresh_families` and
/// `api_refresh_legacy_upgrades`.
///
/// Per v3 spec P2-R1, the single unconditional `mfa_password_epoch` trigger is
/// defined solely in `crate::mfa::migrate`; this migration only drops the
/// retired `member_keys_password_epoch` trigger and installs API-family tables
/// and triggers. `users.db` does not enable `PRAGMA foreign_keys`, so explicit
/// triggers handle user deletion without `ON DELETE CASCADE`.
pub(crate) fn migrate(_db: &UserDb, conn: &Connection) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         INSERT OR IGNORE INTO auth_meta(key, value) VALUES('acl_generation', 1);

         DROP TRIGGER IF EXISTS member_keys_password_epoch;

         CREATE TABLE IF NOT EXISTS api_refresh_families (
             id                  TEXT PRIMARY KEY,
             user_id             TEXT NOT NULL,
             credential_epoch    INTEGER NOT NULL,
             generation          INTEGER NOT NULL DEFAULT 0,
             state               TEXT NOT NULL DEFAULT 'active'
                                 CHECK (state IN ('active', 'exchanged', 'revoked')),
             current_token_hash  TEXT NOT NULL UNIQUE,
             prev_token_hash     TEXT,
             prev_generation     INTEGER,
             grace_until         INTEGER NOT NULL DEFAULT 0,
             rotated_by_fp       TEXT,
             grace_hits          INTEGER NOT NULL DEFAULT 0,
             grace_access_exp    INTEGER,
             access_valid_until  INTEGER,
             label               TEXT NOT NULL DEFAULT '',
             ip                  TEXT,
             created_at          INTEGER NOT NULL,
             last_used_at        INTEGER NOT NULL,
             idle_expires_at     INTEGER NOT NULL,
             absolute_expires_at INTEGER NOT NULL,
             revoked_at          INTEGER,
             revoked_reason      TEXT
         );

         CREATE INDEX IF NOT EXISTS idx_api_refresh_user_state
             ON api_refresh_families(user_id, state, idle_expires_at);
         CREATE INDEX IF NOT EXISTS idx_api_refresh_cleanup
             ON api_refresh_families(absolute_expires_at);

         CREATE TABLE IF NOT EXISTS api_refresh_legacy_upgrades (
             legacy_jti          TEXT PRIMARY KEY,
             user_id             TEXT NOT NULL,
             family_id           TEXT NOT NULL,
             upgraded_at         INTEGER NOT NULL,
             legacy_exp          INTEGER NOT NULL
         );

         CREATE TABLE IF NOT EXISTS api_refresh_role_fences (
             user_id             TEXT PRIMARY KEY,
             role_changed_at     INTEGER NOT NULL
         );

         CREATE TRIGGER IF NOT EXISTS api_refresh_role_fence
         AFTER UPDATE OF role ON users
         WHEN OLD.role != NEW.role
         BEGIN
             INSERT INTO api_refresh_role_fences(user_id, role_changed_at)
                 VALUES(NEW.id, CAST(strftime('%s','now') AS INTEGER))
                 ON CONFLICT(user_id) DO UPDATE SET role_changed_at = excluded.role_changed_at;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_user_change
         AFTER UPDATE OF password_hash, credential_epoch, status, role ON users
         WHEN OLD.password_hash != NEW.password_hash
           OR OLD.credential_epoch != NEW.credential_epoch
           OR OLD.status != NEW.status
           OR OLD.role != NEW.role
         BEGIN
             UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, CAST(strftime('%s','now') AS INTEGER)),
                    revoked_reason = COALESCE(revoked_reason, 'user_changed')
              WHERE user_id = NEW.id AND state != 'revoked';
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_user_delete
         BEFORE DELETE ON users
         BEGIN
             UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, CAST(strftime('%s','now') AS INTEGER)),
                    revoked_reason = COALESCE(revoked_reason, 'user_deleted')
              WHERE user_id = OLD.id AND state != 'revoked';
             DELETE FROM api_refresh_role_fences WHERE user_id = OLD.id;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_acl_invalidation
         AFTER UPDATE OF state, credential_epoch, user_id ON api_refresh_families
         WHEN (OLD.state != NEW.state AND NEW.state = 'revoked')
           OR OLD.credential_epoch != NEW.credential_epoch
           OR OLD.user_id != NEW.user_id
         BEGIN
             INSERT INTO auth_meta(key, value) VALUES('acl_generation', 2)
                 ON CONFLICT(key) DO UPDATE SET value = value + 1;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_acl_delete
         AFTER DELETE ON api_refresh_families
         BEGIN
             INSERT INTO auth_meta(key, value) VALUES('acl_generation', 2)
                 ON CONFLICT(key) DO UPDATE SET value = value + 1;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_remembered_revocation
         AFTER UPDATE OF revoked ON remembered_families
         WHEN OLD.revoked = 0 AND NEW.revoked != 0
         BEGIN
             UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, unixepoch()),
                    revoked_reason = COALESCE(revoked_reason, 'remembered_revoked')
              WHERE id = NEW.id AND user_id = NEW.user_id AND state = 'exchanged';
         END;

         UPDATE api_refresh_families
            SET state = 'revoked',
                revoked_at = COALESCE(revoked_at, unixepoch()),
                revoked_reason = COALESCE(revoked_reason, 'remembered_revoked')
          WHERE state = 'exchanged'
            AND EXISTS (
                SELECT 1 FROM remembered_families r
                 WHERE r.id = api_refresh_families.id
                   AND r.user_id = api_refresh_families.user_id AND r.revoked != 0
            );

         INSERT OR IGNORE INTO auth_meta(key, value) VALUES('api_refresh_schema_version', 1);
         INSERT OR IGNORE INTO auth_meta(key, value)
             VALUES('api_refresh_cutover_at', CAST(strftime('%s','now') AS INTEGER));",
    )
    .map_err(|e| format!("api_refresh migration failed: {e}"))?;
    tx.commit().map_err(|e| e.to_string())
}

/// Read the immutable `api_refresh_cutover_at` Unix timestamp. Fails closed if
/// missing, negative, or unreadable.
pub fn read_cutover_at(conn: &Connection) -> Result<i64> {
    let value: Option<i64> = conn
        .query_row(
            "SELECT value FROM auth_meta WHERE key = 'api_refresh_cutover_at'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("failed to read api_refresh_cutover_at: {e}"))?;
    match value {
        Some(v) if v >= 0 => Ok(v),
        Some(_) => Err("api_refresh_cutover_at is negative".to_string()),
        None => Err("api_refresh_cutover_at missing".to_string()),
    }
}

/// Read the latest role-change fence timestamp for `user_id` (RM-255 P1-2).
/// Used to reject pre-cutover legacy refresh/access JWTs minted before a role
/// demotion even when `credential_epoch == 0` and no family row exists yet.
pub(crate) fn read_role_changed_at(conn: &Connection, user_id: &str) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT role_changed_at FROM api_refresh_role_fences WHERE user_id = ?1",
        [user_id],
        |r| r.get(0),
    )
    .optional()
    .map_err(|e| format!("failed to read api_refresh_role_fences: {e}"))
}

fn prune_user_eligible(tx: &Connection, user_id: &str, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM api_refresh_legacy_upgrades
          WHERE user_id = ?1 AND legacy_exp <= ?2",
        params![user_id, now.saturating_sub(LEGACY_UPGRADE_RETENTION_AFTER_EXP_SECS)],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM api_refresh_families
          WHERE user_id = ?1
            AND (state != 'active' OR absolute_expires_at <= ?2 OR idle_expires_at <= ?2)
            AND MAX(absolute_expires_at, COALESCE(revoked_at, 0)) <= ?3
            AND NOT EXISTS (
                SELECT 1 FROM api_refresh_legacy_upgrades u
                 WHERE u.family_id = api_refresh_families.id
                   AND u.legacy_exp > ?4
            )",
        params![
            user_id,
            now,
            now.saturating_sub(API_REFRESH_RETENTION_SECS),
            now.saturating_sub(LEGACY_UPGRADE_RETENTION_AFTER_EXP_SECS),
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn enforce_user_caps_before_insert(tx: &Connection, user_id: &str, now: i64) -> Result<()> {
    prune_user_eligible(tx, user_id, now)?;
    let active_count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM api_refresh_families
              WHERE user_id = ?1 AND state = 'active'
                AND idle_expires_at > ?2 AND absolute_expires_at > ?2",
            params![user_id, now],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if active_count >= MAX_ACTIVE_API_SESSIONS {
        let to_evict = active_count - MAX_ACTIVE_API_SESSIONS + 1;
        tx.execute(
            "UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, ?2),
                    revoked_reason = COALESCE(revoked_reason, 'evicted_lru')
              WHERE id IN (
                  SELECT id FROM api_refresh_families
                   WHERE user_id = ?1 AND state = 'active'
                     AND idle_expires_at > ?2 AND absolute_expires_at > ?2
                   ORDER BY last_used_at ASC, created_at ASC, id ASC
                   LIMIT ?3
              )",
            params![user_id, now, to_evict],
        )
        .map_err(|e| e.to_string())?;
    }
    let retained: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM api_refresh_families WHERE user_id = ?1",
            [user_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if retained >= MAX_RETAINED_API_SESSIONS {
        return Err("retained api session limit reached; wait for expired records to age out".into());
    }
    Ok(())
}

/// Insert a new active API refresh family and mint its bound access token
/// inside the caller's already-open `BEGIN IMMEDIATE` transaction.
///
/// The `issue_access` closure must be pure and must never re-enter `UserDb`.
pub(crate) fn issue_family_in_tx(
    tx: &Connection,
    key: &hmac::Key,
    user: &User,
    bindings: &[(String, AccessLevel)],
    meta: ApiSessionMeta<'_>,
    policy: &ApiRefreshPolicy,
    issue_access: impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<(String, i64)>,
) -> Result<ApiSessionTokens> {
    if meta.now < 0 {
        return Err(DENIED.into());
    }
    let policy = policy.clone().sanitize();
    enforce_user_caps_before_insert(tx, &user.id, meta.now)?;

    let family_id = Uuid::new_v4().to_string();
    let refresh_token = sign_token(key, &family_id, 0);
    let token_hash = sha256_hex(&refresh_token);
    let absolute_expires_at = meta
        .now
        .checked_add(policy.refresh_max_secs())
        .ok_or(DENIED)?;
    let idle_expires_at = meta
        .now
        .checked_add(policy.refresh_idle_secs())
        .ok_or(DENIED)?
        .min(absolute_expires_at);
    let label = duduclaw_core::truncate_chars(meta.label, 160);

    tx.execute(
        "INSERT INTO api_refresh_families (
             id, user_id, credential_epoch, generation, state,
             current_token_hash, label, ip, created_at, last_used_at,
             idle_expires_at, absolute_expires_at
         ) VALUES (?1, ?2, ?3, 0, 'active', ?4, ?5, ?6, ?7, ?7, ?8, ?9)",
        params![
            family_id,
            user.id,
            user.credential_epoch,
            token_hash,
            label,
            meta.ip,
            meta.now,
            idle_expires_at,
            absolute_expires_at,
        ],
    )
    .map_err(|e| e.to_string())?;

    let (access_token, access_expires_at) = issue_access(user, bindings, &family_id)?;
    if access_expires_at <= meta.now
        || access_expires_at > meta.now.saturating_add(crate::jwt::MAX_ACCESS_TTL_SECS as i64)
    {
        return Err("invalid access token expiry".to_string());
    }
    audit(tx, &user.id, "api_session.issued", &family_id, None, meta.ip)?;

    Ok(ApiSessionTokens {
        access_token,
        access_expires_at,
        refresh_token,
        session_id: family_id,
        generation: 0,
        idle_expires_at,
        absolute_expires_at,
    })
}

fn require_admin_tx(conn: &Connection, actor: &str, epoch: u64) -> Result<()> {
    let user = crate::user_row::load_user(conn, actor)?.ok_or(DENIED)?;
    if user.role != crate::UserRole::Admin
        || user.status != UserStatus::Active
        || user.credential_epoch != epoch
        || user.must_change_password
    {
        return Err(DENIED.into());
    }
    Ok(())
}

impl UserDb {
    /// Single-transaction API session issuance for password / OTP / Google OIDC
    /// logins when MFA is neither enforced nor enrolled.
    ///
    /// Never re-enters `UserDb`; safe with `POOL_SIZE = 1`.
    #[allow(clippy::too_many_arguments)]
    pub fn api_session_issue_if_unenrolled(
        &self,
        user_id: &str,
        epoch: u64,
        policy_exempt: bool,
        meta: ApiSessionMeta<'_>,
        policy: &ApiRefreshPolicy,
        issue_access: impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<(String, i64)>,
    ) -> Result<ApiSessionTokens> {
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let current = crate::mfa::issuance_user(&tx, user_id, epoch, policy_exempt)?;
        if crate::mfa::policy_enforced(&tx)? || crate::mfa::any_factor(&tx, user_id)? {
            return Err(DENIED.into());
        }
        let bindings: Vec<(String, AccessLevel)> =
            crate::org::direct_bindings(&tx, user_id)?.into_iter().collect();
        let tokens = issue_family_in_tx(
            &tx,
            &self.api_refresh_key,
            &current,
            &bindings,
            meta,
            policy,
            issue_access,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(tokens)
    }

    /// Single-transaction API session issuance for Personal-edition loopback
    /// auto-login (`/api/session/local`). Refuses under MFA enforcement or
    /// pending forced password change.
    pub fn api_session_issue_local(
        &self,
        user_id: &str,
        epoch: u64,
        meta: ApiSessionMeta<'_>,
        policy: &ApiRefreshPolicy,
        issue_access: impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<(String, i64)>,
    ) -> Result<ApiSessionTokens> {
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        if crate::mfa::policy_enforced(&tx)? {
            return Err(DENIED.into());
        }
        let current = crate::user_row::load_user(&tx, user_id)?.ok_or(DENIED)?;
        if current.status != UserStatus::Active
            || !crate::mfa::credential_epoch_matches(epoch, current.credential_epoch)
            || current.must_change_password
        {
            return Err(DENIED.into());
        }
        let bindings: Vec<(String, AccessLevel)> =
            crate::org::direct_bindings(&tx, user_id)?.into_iter().collect();
        let tokens = issue_family_in_tx(
            &tx,
            &self.api_refresh_key,
            &current,
            &bindings,
            meta,
            policy,
            issue_access,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(tokens)
    }

    /// Single-transaction API session issuance immediately after second-factor
    /// verification (TOTP / recovery code / Email MFA / Passkey login).
    pub fn api_session_issue_mfa_verified(
        &self,
        user_id: &str,
        epoch: u64,
        meta: ApiSessionMeta<'_>,
        policy: &ApiRefreshPolicy,
        issue_access: impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<(String, i64)>,
    ) -> Result<ApiSessionTokens> {
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let current = crate::mfa::issuance_user(&tx, user_id, epoch, false)?;
        let bindings: Vec<(String, AccessLevel)> =
            crate::org::direct_bindings(&tx, user_id)?.into_iter().collect();
        let tokens = issue_family_in_tx(
            &tx,
            &self.api_refresh_key,
            &current,
            &bindings,
            meta,
            policy,
            issue_access,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(tokens)
    }

    /// Atomically change the caller's own password, bump `credential_epoch`,
    /// revoke all prior API and remembered sessions, and mint a fresh
    /// replacement API session at the new epoch in ONE `BEGIN IMMEDIATE`
    /// transaction (RM-255 P1-N2).
    ///
    pub fn change_own_password_and_issue_api_session(
        &self,
        user_id: &str,
        new_password: &str,
        proof: PasswordChangeProof<'_>,
        meta: ApiSessionMeta<'_>,
        policy: &ApiRefreshPolicy,
        issue_access: impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<(String, i64)>,
    ) -> Result<ApiSessionTokens> {
        // A signed access JWT supplies an iat even for legacy sessions without a jti.
        if proof.expected_iat.is_none() {
            return Err(DENIED.into());
        }
        self.change_password_with_proof(user_id, new_password, proof, meta.now, |tx, updated| {
            let bindings: Vec<(String, AccessLevel)> =
                crate::org::direct_bindings(tx, user_id)?.into_iter().collect();
            issue_family_in_tx(tx, &self.api_refresh_key, updated, &bindings, meta, policy, issue_access)
        })
    }

    /// Self-service password change for handlers without a JWT issuer.
    pub fn change_own_password_without_issuer(
        &self,
        user_id: &str,
        new_password: &str,
        proof: PasswordChangeProof<'_>,
        now: i64,
    ) -> Result<()> {
        self.change_password_with_proof(user_id, new_password, proof, now, |_, _| Ok(()))
    }

    fn change_password_with_proof<T>(
        &self,
        user_id: &str,
        new_password: &str,
        proof: PasswordChangeProof<'_>,
        now: i64,
        finish: impl FnOnce(&Connection, &User) -> Result<T>,
    ) -> Result<T> {
        let _authority = self.google_authority_write()?;
        // Hash outside the SQLite write lock: Argon2 is intentionally slow.
        let password_hash = crate::db::hash_password(new_password)?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("update error: {e}"))?;
        let before = crate::user_row::load_user(&tx, user_id)?
            .ok_or_else(|| "user not found".to_string())?;
        let wall_now: i64 = tx.query_row("SELECT unixepoch()", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        let now = now.max(wall_now);
        if before.status != UserStatus::Active
            || before.credential_epoch != proof.expected_epoch
            || proof.access_expires_at.is_some_and(|exp| exp <= now as u64)
            || !crate::remembered_sessions::session_valid_for_token(
                &tx, proof.expected_session_id, user_id, proof.expected_iat, now,
            )?
        {
            return Err(DENIED.into());
        }
        let since = crate::credential_changes::high_water(&tx)?;
        let update = UserUpdate {
            password: Some(new_password),
            ..UserUpdate::default()
        };
        crate::user_update::apply_update(&tx, user_id, &update, Some(&password_hash)).map_err(
            |e| match e {
                UserWriteError::Org(OrgError::UserNotFound) => "user not found".to_string(),
                other => format!("update error: {other}"),
            },
        )?;
        if proof.current_password_verified {
            crate::credential_changes::stamp_owner(&tx, since, user_id)?;
        }
        // Reload inside the SAME transaction: unconditional `mfa_password_epoch`
        // has incremented `credential_epoch` and revoked all prior families.
        let updated = crate::user_row::load_user(&tx, user_id)?
            .ok_or_else(|| "user not found".to_string())?;
        if updated.status != UserStatus::Active || updated.must_change_password {
            return Err(DENIED.into());
        }
        let result = finish(&tx, &updated)?;
        tx.commit().map_err(|e| format!("update error: {e}"))?;
        self.api_refresh_cache.evict_user(user_id);
        Ok(result)
    }

    /// Rotate an active `ddc_rt_` API refresh token with sliding idle expiry,
    /// hard absolute ceiling, fingerprint-bound bounded grace window (default
    /// 10s, max 30s, max 2 retries, fixed `grace_access_exp`), and immediate
    /// whole-family revocation on replay detection.
    ///
    /// `issue_access` receives `(user, bindings, family_id, fixed_exp)`:
    /// - `None` on normal rotation: mint a fresh access JWT at `ctx.now`.
    /// - `Some(grace_exp)` on cache-miss grace retry: mint an access JWT with
    ///   exact `exp == grace_exp` (never extending the rotated access lifetime).
    pub fn api_refresh_rotate(
        &self,
        raw_token: &str,
        ctx: ApiRefreshContext<'_>,
        policy: &ApiRefreshPolicy,
        issue_access: impl FnOnce(
            &User,
            &[(String, AccessLevel)],
            &str,
            Option<i64>,
        ) -> Result<(String, i64)>,
    ) -> std::result::Result<ApiRefreshOutcome, ApiRefreshError> {
        // Step 1: Pure in-memory pre-validation (zero DB access for forged input).
        if ctx.now < 0 {
            return Err(ApiRefreshError::Unauthorized);
        }
        let (family_id, generation, mac) =
            parse_token_parts(raw_token).map_err(|_| ApiRefreshError::Unauthorized)?;
        if !verify_token_mac(&self.api_refresh_key, family_id, generation, &mac) {
            return Err(ApiRefreshError::Unauthorized);
        }
        let request_fp = request_fingerprint(ctx.user_agent, ctx.ip);
        let presented_hash = sha256_hex(raw_token);
        let policy = policy.clone().sanitize();

        // Step 2: Single BEGIN IMMEDIATE transaction.
        let _authority = self
            .google_authority_write()
            .map_err(ApiRefreshError::Storage)?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

        #[allow(clippy::type_complexity)]
        let row: Option<(
            String,
            u64,
            u64,
            String,
            String,
            Option<String>,
            Option<u64>,
            i64,
            Option<String>,
            i64,
            Option<i64>,
            i64,
            i64,
            i64,
        )> = tx
            .query_row(
                "SELECT user_id, credential_epoch, generation, state, current_token_hash,
                        prev_token_hash, prev_generation, grace_until, rotated_by_fp,
                        grace_hits, grace_access_exp, created_at, idle_expires_at,
                        absolute_expires_at
                   FROM api_refresh_families
                  WHERE id = ?1",
                [family_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                        r.get(13)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

        let Some((
            user_id,
            credential_epoch,
            current_gen,
            state,
            current_token_hash,
            prev_token_hash,
            prev_generation,
            grace_until,
            rotated_by_fp,
            grace_hits,
            grace_access_exp,
            created_at,
            idle_expires_at,
            absolute_expires_at,
        )) = row
        else {
            return Err(ApiRefreshError::Unauthorized);
        };

        let policy_abs = created_at.checked_add(policy.refresh_max_secs())
            .ok_or(ApiRefreshError::Unauthorized)?;
        let effective_abs = absolute_expires_at.min(policy_abs);
        if state != "active" || ctx.now >= idle_expires_at || ctx.now >= effective_abs {
            return Err(ApiRefreshError::Unauthorized);
        }

        let user = crate::mfa::issuance_user(&tx, &user_id, credential_epoch, false)
            .map_err(|error| {
                if error == crate::mfa::DENIED { ApiRefreshError::Unauthorized }
                else { ApiRefreshError::Storage(error) }
            })?;
        if user.must_change_password {
            return Err(ApiRefreshError::Unauthorized);
        }

        // Step 3: Three-state generation and fingerprint decision.
        // Case 1: Normal rotation of the active generation.
        if generation == current_gen && constant_time_str_eq(&presented_hash, &current_token_hash) {
            let next_gen = current_gen
                .checked_add(1)
                .ok_or(ApiRefreshError::Unauthorized)?;
            let next_token = sign_token(&self.api_refresh_key, family_id, next_gen);
            let next_hash = sha256_hex(&next_token);
            let next_idle = ctx
                .now
                .checked_add(policy.refresh_idle_secs())
                .ok_or(ApiRefreshError::Unauthorized)?
                .min(effective_abs);
            let next_grace_until = if policy.refresh_grace_secs() > 0 {
                ctx.now
                    .checked_add(policy.refresh_grace_secs())
                    .ok_or(ApiRefreshError::Unauthorized)?
            } else {
                0
            };

            let bindings: Vec<(String, AccessLevel)> = crate::org::direct_bindings(&tx, &user_id)
                .map_err(ApiRefreshError::Storage)?
                .into_iter()
                .collect();
            let (access_token, access_exp) = issue_access(&user, &bindings, family_id, None)
                .map_err(|_| ApiRefreshError::Unauthorized)?;
            if access_exp <= ctx.now
                || access_exp > ctx.now.saturating_add(crate::jwt::MAX_ACCESS_TTL_SECS as i64)
            {
                return Err(ApiRefreshError::Unauthorized);
            }

            tx.execute(
                "UPDATE api_refresh_families
                    SET generation = ?2,
                        current_token_hash = ?3,
                        prev_token_hash = ?4,
                        prev_generation = ?5,
                        grace_until = ?6,
                        rotated_by_fp = ?7,
                        grace_hits = 0,
                        grace_access_exp = ?8,
                        last_used_at = ?9,
                        idle_expires_at = ?10,
                        absolute_expires_at = ?11,
                        ip = COALESCE(?12, ip)
                  WHERE id = ?1",
                params![
                    family_id,
                    next_gen,
                    next_hash,
                    current_token_hash,
                    current_gen,
                    next_grace_until,
                    request_fp,
                    access_exp,
                    ctx.now,
                    next_idle,
                    effective_abs,
                    ctx.ip,
                ],
            )
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
            tx.commit()
                .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

            self.api_refresh_cache.insert(
                family_id,
                &user_id,
                next_gen,
                access_token.clone(),
                access_exp,
                next_grace_until,
                ctx.now,
            );

            return Ok(ApiRefreshOutcome::Rotated(ApiSessionTokens {
                access_token,
                access_expires_at: access_exp,
                refresh_token: next_token,
                session_id: family_id.to_owned(),
                generation: next_gen,
                idle_expires_at: next_idle,
                absolute_expires_at: effective_abs,
            }));
        }

        // Case 2: Bounded fingerprint-bound grace hit on the immediately preceding generation.
        let matches_prev = prev_generation == Some(generation)
            && prev_token_hash
                .as_deref()
                .is_some_and(|h| constant_time_str_eq(h, &presented_hash));
        let within_grace = policy.refresh_grace_secs() > 0 && grace_until > 0 && ctx.now <= grace_until;
        let fp_match = rotated_by_fp
            .as_deref()
            .is_some_and(|fp| constant_time_str_eq(fp, &request_fp));

        if matches_prev && within_grace && fp_match && grace_hits < MAX_GRACE_HITS {
            let (access_token, access_exp) =
                if let Some(cached) = self.api_refresh_cache.get(family_id, current_gen, ctx.now) {
                    cached
                } else {
                    let Some(grace_exp) = grace_access_exp else {
                        return Err(ApiRefreshError::Unauthorized);
                    };
                    if ctx.now >= grace_exp {
                        return Err(ApiRefreshError::Unauthorized);
                    }
                    let bindings: Vec<(String, AccessLevel)> =
                        crate::org::direct_bindings(&tx, &user_id)
                            .map_err(ApiRefreshError::Storage)?
                            .into_iter()
                            .collect();
                    let (token, exp) = issue_access(&user, &bindings, family_id, Some(grace_exp))
                        .map_err(|_| ApiRefreshError::Unauthorized)?;
                    if exp != grace_exp {
                        return Err(ApiRefreshError::Unauthorized);
                    }
                    (token, exp)
                };

            tx.execute(
                "UPDATE api_refresh_families
                    SET grace_hits = grace_hits + 1,
                        absolute_expires_at = MIN(absolute_expires_at, ?2),
                        idle_expires_at = MIN(idle_expires_at, ?2)
                  WHERE id = ?1",
                params![family_id, effective_abs],
            )
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
            let detail = serde_json::json!({
                "fp_match": true,
                "hit": grace_hits + 1,
                "generation": current_gen,
            })
            .to_string();
            audit(
                &tx,
                &user_id,
                "api_session.grace_hit",
                family_id,
                Some(&detail),
                ctx.ip,
            )
            .map_err(ApiRefreshError::Storage)?;
            tx.commit()
                .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

            let current_token = sign_token(&self.api_refresh_key, family_id, current_gen);
            return Ok(ApiRefreshOutcome::GraceHit(ApiSessionTokens {
                access_token,
                access_expires_at: access_exp,
                refresh_token: current_token,
                session_id: family_id.to_owned(),
                generation: current_gen,
                idle_expires_at: idle_expires_at.min(effective_abs),
                absolute_expires_at: effective_abs,
            }));
        }

        // Case 3: Replay detected -> revoke entire family immediately.
        let reason: &'static str = if matches_prev && within_grace {
            if !fp_match {
                "reuse_grace_fp_mismatch"
            } else {
                "reuse_grace_limit"
            }
        } else if ctx.legacy_client_hint && fp_match {
            "legacy_client_replay"
        } else {
            "reuse_detected"
        };

        tx.execute(
            "UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, ?2),
                    revoked_reason = ?3
              WHERE id = ?1",
            params![family_id, ctx.now, reason],
        )
        .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        let detail = serde_json::json!({
            "reason": reason,
            "presented_generation": generation,
            "current_generation": current_gen,
            "fp_match": fp_match,
        })
        .to_string();
        audit(
            &tx,
            &user_id,
            "api_session.reuse_detected",
            family_id,
            Some(&detail),
            ctx.ip,
        )
        .map_err(ApiRefreshError::Storage)?;
        tx.commit()
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        self.api_refresh_cache.evict_family(family_id);

        Err(ApiRefreshError::ReuseDetected {
            family_id: family_id.to_owned(),
            reason,
        })
    }

    /// One-time transition upgrade of a verified pre-cutover stateless refresh
    /// JWT into a stateful `api_refresh_families` row (RM-255 P1-3 & P2-I4).
    ///
    /// Never extends the legacy token's lifetime: `absolute_expires_at` is
    /// pinned to `legacy_exp`. Automatically sunsets at
    /// `api_refresh_cutover_at + 7d + 300s`.
    #[allow(clippy::too_many_arguments)]
    pub fn api_refresh_upgrade_legacy(
        &self,
        legacy_jti: Option<&str>,
        user_id: &str,
        credential_epoch: u64,
        legacy_iat: u64,
        legacy_exp: u64,
        ctx: ApiRefreshContext<'_>,
        policy: &ApiRefreshPolicy,
        issue_access: impl FnOnce(
            &User,
            &[(String, AccessLevel)],
            &str,
            Option<i64>,
        ) -> Result<(String, i64)>,
    ) -> std::result::Result<ApiRefreshOutcome, ApiRefreshError> {
        if ctx.now < 0 {
            return Err(ApiRefreshError::Unauthorized);
        }
        let policy = policy.clone().sanitize();
        if policy.legacy_stateless_refresh_mode == LegacyStatelessRefreshMode::Reject {
            return Err(ApiRefreshError::Unauthorized);
        }
        let Some(jti) = legacy_jti.filter(|s| Uuid::parse_str(s).is_ok()) else {
            return Err(ApiRefreshError::Unauthorized);
        };
        let legacy_iat_i64 = i64::try_from(legacy_iat).map_err(|_| ApiRefreshError::Unauthorized)?;
        let legacy_exp_i64 = i64::try_from(legacy_exp).map_err(|_| ApiRefreshError::Unauthorized)?;
        if ctx.now >= legacy_exp_i64 {
            return Err(ApiRefreshError::Unauthorized);
        }
        let request_fp = request_fingerprint(ctx.user_agent, ctx.ip);

        let _authority = self
            .google_authority_write()
            .map_err(ApiRefreshError::Storage)?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

        let cutover_at = read_cutover_at(&tx).map_err(ApiRefreshError::Storage)?;
        if ctx.now >= cutover_at.saturating_add(LEGACY_SUNSET_SECS) || legacy_iat_i64 >= cutover_at
        {
            return Err(ApiRefreshError::Unauthorized);
        }
        if let Some(role_changed_at) =
            read_role_changed_at(&tx, user_id).map_err(ApiRefreshError::Storage)?
        {
            if legacy_iat_i64 <= role_changed_at {
                return Err(ApiRefreshError::Unauthorized);
            }
        }

        let remembered: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM remembered_families WHERE login_session = ?1)",
                [jti],
                |r| r.get(0),
            )
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        if remembered {
            return Err(ApiRefreshError::Unauthorized);
        }

        let user = crate::mfa::issuance_user(&tx, user_id, credential_epoch, false)
            .map_err(|error| {
                if error == crate::mfa::DENIED { ApiRefreshError::Unauthorized }
                else { ApiRefreshError::Storage(error) }
            })?;
        if user.must_change_password {
            return Err(ApiRefreshError::Unauthorized);
        }

        let existing_upgrade: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT user_id, family_id, upgraded_at FROM api_refresh_legacy_upgrades WHERE legacy_jti = ?1",
                [jti],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

        if let Some((upg_user_id, family_id, upgraded_at)) = existing_upgrade {
            if upg_user_id != user_id {
                return Err(ApiRefreshError::Unauthorized);
            }
            #[allow(clippy::type_complexity)]
            let fam: Option<(u64, String, i64, Option<String>, i64, Option<i64>, i64, i64)> = tx
                .query_row(
                    "SELECT generation, state, grace_until, rotated_by_fp, grace_hits,
                            grace_access_exp, idle_expires_at, absolute_expires_at
                       FROM api_refresh_families
                      WHERE id = ?1",
                    [&family_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

            let Some((
                current_gen,
                state,
                grace_until,
                rotated_by_fp,
                grace_hits,
                grace_access_exp,
                idle_expires_at,
                absolute_expires_at,
            )) = fam
            else {
                return Err(ApiRefreshError::Unauthorized);
            };
            let effective_abs = absolute_expires_at.min(upgraded_at.saturating_add(policy.refresh_max_secs()));
            if state != "active" || ctx.now >= idle_expires_at || ctx.now >= effective_abs {
                return Err(ApiRefreshError::Unauthorized);
            }
            let within_grace = policy.refresh_grace_secs() > 0 && grace_until > 0 && ctx.now <= grace_until;
            let fp_match = rotated_by_fp
                .as_deref()
                .is_some_and(|fp| constant_time_str_eq(fp, &request_fp));

            if current_gen == 1 && within_grace && fp_match && grace_hits < MAX_GRACE_HITS {
                let (access_token, access_exp) =
                    if let Some(cached) = self.api_refresh_cache.get(&family_id, 1, ctx.now) {
                        cached
                    } else {
                        let Some(grace_exp) = grace_access_exp else {
                            return Err(ApiRefreshError::Unauthorized);
                        };
                        if ctx.now >= grace_exp {
                            return Err(ApiRefreshError::Unauthorized);
                        }
                        let bindings: Vec<(String, AccessLevel)> =
                            crate::org::direct_bindings(&tx, user_id)
                                .map_err(ApiRefreshError::Storage)?
                                .into_iter()
                                .collect();
                        let (token, exp) =
                            issue_access(&user, &bindings, &family_id, Some(grace_exp))
                                .map_err(|_| ApiRefreshError::Unauthorized)?;
                        if exp != grace_exp {
                            return Err(ApiRefreshError::Unauthorized);
                        }
                        (token, exp)
                    };

                tx.execute(
                    "UPDATE api_refresh_families
                        SET grace_hits = grace_hits + 1,
                            absolute_expires_at = MIN(absolute_expires_at, ?2),
                            idle_expires_at = MIN(idle_expires_at, ?2)
                      WHERE id = ?1",
                    params![family_id, effective_abs],
                )
                .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
                let detail = serde_json::json!({
                    "fp_match": true,
                    "hit": grace_hits + 1,
                    "legacy_upgrade": true,
                })
                .to_string();
                audit(
                    &tx,
                    user_id,
                    "api_session.grace_hit",
                    &family_id,
                    Some(&detail),
                    ctx.ip,
                )
                .map_err(ApiRefreshError::Storage)?;
                tx.commit()
                    .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

                let current_token = sign_token(&self.api_refresh_key, &family_id, 1);
                return Ok(ApiRefreshOutcome::GraceHit(ApiSessionTokens {
                    access_token,
                    access_expires_at: access_exp,
                    refresh_token: current_token,
                    session_id: family_id,
                    generation: 1,
                    idle_expires_at: idle_expires_at.min(effective_abs),
                    absolute_expires_at: effective_abs,
                }));
            }

            // P2-I4: classify as `legacy_client_replay` ONLY when the client
            // fingerprint matches; cross-IP/UA replays stay `reuse_detected`.
            let reason: &'static str = if current_gen == 1 && within_grace {
                if !fp_match {
                    "reuse_grace_fp_mismatch"
                } else {
                    "reuse_grace_limit"
                }
            } else if fp_match {
                "legacy_client_replay"
            } else {
                "reuse_detected"
            };

            tx.execute(
                "UPDATE api_refresh_families
                    SET state = 'revoked',
                        revoked_at = COALESCE(revoked_at, ?2),
                        revoked_reason = ?3
                  WHERE id = ?1",
                params![family_id, ctx.now, reason],
            )
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
            let detail = serde_json::json!({
                "reason": reason,
                "legacy_jti": jti,
                "fp_match": fp_match,
            })
            .to_string();
            audit(
                &tx,
                user_id,
                "api_session.reuse_detected",
                &family_id,
                Some(&detail),
                ctx.ip,
            )
            .map_err(ApiRefreshError::Storage)?;
            tx.commit()
                .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
            self.api_refresh_cache.evict_family(&family_id);

            return Err(ApiRefreshError::ReuseDetected { family_id, reason });
        }

        // First-time upgrade: create generation-1 family capped strictly at legacy_exp.
        enforce_user_caps_before_insert(&tx, user_id, ctx.now)
            .map_err(ApiRefreshError::Storage)?;
        let family_id = jti.to_owned();
        let next_token = sign_token(&self.api_refresh_key, &family_id, 1);
        let next_hash = sha256_hex(&next_token);
        let absolute_expires_at = legacy_exp_i64.min(ctx.now.saturating_add(policy.refresh_max_secs()));
        let idle_expires_at = ctx
            .now
            .checked_add(policy.refresh_idle_secs())
            .ok_or(ApiRefreshError::Unauthorized)?
            .min(absolute_expires_at);
        let grace_until = if policy.refresh_grace_secs() > 0 {
            ctx.now
                .checked_add(policy.refresh_grace_secs())
                .ok_or(ApiRefreshError::Unauthorized)?
        } else {
            0
        };
        let label = normalize_user_agent(ctx.user_agent);
        let label = duduclaw_core::truncate_chars(&label, 160);

        let bindings: Vec<(String, AccessLevel)> = crate::org::direct_bindings(&tx, user_id)
            .map_err(ApiRefreshError::Storage)?
            .into_iter()
            .collect();
        let (access_token, access_exp) = issue_access(&user, &bindings, &family_id, None)
            .map_err(|_| ApiRefreshError::Unauthorized)?;
        if access_exp <= ctx.now
            || access_exp > ctx.now.saturating_add(crate::jwt::MAX_ACCESS_TTL_SECS as i64)
        {
            return Err(ApiRefreshError::Unauthorized);
        }

        tx.execute(
            "INSERT INTO api_refresh_families (
                 id, user_id, credential_epoch, generation, state,
                 current_token_hash, prev_token_hash, prev_generation,
                 grace_until, rotated_by_fp, grace_hits, grace_access_exp,
                 label, ip, created_at, last_used_at,
                 idle_expires_at, absolute_expires_at
             ) VALUES (?1, ?2, ?3, 1, 'active', ?4, NULL, 0, ?5, ?6, 0, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                family_id,
                user_id,
                credential_epoch,
                next_hash,
                grace_until,
                request_fp,
                access_exp,
                label,
                ctx.ip,
                legacy_iat_i64.min(ctx.now),
                ctx.now,
                idle_expires_at,
                absolute_expires_at,
            ],
        )
        .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO api_refresh_legacy_upgrades (legacy_jti, user_id, family_id, upgraded_at, legacy_exp)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![jti, user_id, family_id, ctx.now, legacy_exp_i64],
        )
        .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        audit(
            &tx,
            user_id,
            "api_session.legacy_upgraded",
            &family_id,
            None,
            ctx.ip,
        )
        .map_err(ApiRefreshError::Storage)?;
        tx.commit()
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;

        self.api_refresh_cache.insert(
            &family_id,
            user_id,
            1,
            access_token.clone(),
            access_exp,
            grace_until,
            ctx.now,
        );

        Ok(ApiRefreshOutcome::Rotated(ApiSessionTokens {
            access_token,
            access_expires_at: access_exp,
            refresh_token: next_token,
            session_id: family_id,
            generation: 1,
            idle_expires_at,
            absolute_expires_at,
        }))
    }

    /// Atomically exchange a fresh generation-0 `ddc_rt_` login family for a
    /// `remembered_families` browser session (RM-255 P1-6).
    ///
    /// Transitions `api_refresh_families.state` to `'exchanged'` with
    /// `access_valid_until = access_expires_at` in the same transaction so the
    /// old `ddc_rt_` can no longer rotate while the in-flight access JWT stays
    /// valid until `access_expires_at` (and revoking the remembered device
    /// invalidates the session immediately).
    #[allow(clippy::too_many_arguments)]
    pub fn api_refresh_exchange_remembered<T>(
        &self,
        raw_refresh_token: &str,
        user_id: &str,
        epoch: u64,
        login_session: &str,
        access_expires_at: i64,
        label: &str,
        ip: Option<&str>,
        days: u16,
        now: i64,
        policy_exempt: bool,
        issue: impl FnOnce(&User, &[(String, AccessLevel)], &str) -> Result<T>,
    ) -> Result<(T, String, i64)> {
        if now < 0 || access_expires_at <= now || Uuid::parse_str(login_session).is_err() {
            return Err(DENIED.into());
        }
        let (family_id, generation, mac) = parse_token_parts(raw_refresh_token)?;
        if generation != 0
            || family_id != login_session
            || !verify_token_mac(&self.api_refresh_key, family_id, generation, &mac)
        {
            return Err(DENIED.into());
        }
        let presented_hash = sha256_hex(raw_refresh_token);

        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;

        #[allow(clippy::type_complexity)]
        let row: Option<(String, u64, u64, String, String, i64, i64, i64)> = tx
            .query_row(
                "SELECT user_id, credential_epoch, generation, state, current_token_hash,
                        created_at, idle_expires_at, absolute_expires_at
                   FROM api_refresh_families
                  WHERE id = ?1",
                [family_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some((
            row_user,
            row_epoch,
            row_gen,
            row_state,
            row_hash,
            created_at,
            idle_exp,
            abs_exp,
        )) = row
        else {
            return Err(DENIED.into());
        };

        if row_user != user_id
            || row_epoch != epoch
            || row_gen != 0
            || row_state != "active"
            || !constant_time_str_eq(&row_hash, &presented_hash)
            || now < created_at
            || now - created_at > REMEMBER_EXCHANGE_WINDOW_SECS
            || now >= idle_exp
            || now >= abs_exp
        {
            return Err(DENIED.into());
        }

        let updated = tx
            .execute(
                "UPDATE api_refresh_families
                    SET state = 'exchanged',
                        access_valid_until = ?2
                  WHERE id = ?1 AND state = 'active'",
                params![family_id, access_expires_at],
            )
            .map_err(|e| e.to_string())?;
        if updated != 1 {
            return Err(DENIED.into());
        }

        let outcome = crate::remembered_sessions::create_family_in_tx(
            &tx,
            &self.remember_key,
            user_id,
            epoch,
            login_session,
            label,
            ip,
            days,
            now,
            policy_exempt,
            issue,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        self.api_refresh_cache.evict_family(family_id);
        Ok(outcome)
    }

    /// List all active API and remembered sessions belonging to `user_id`.
    /// Never exposes token material or hashes.
    pub fn api_refresh_list(&self, user_id: &str, now: i64) -> Result<Vec<ApiSessionInfo>> {
        let conn = self.conn();
        let mut sessions = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT id, label, ip, created_at, last_used_at, idle_expires_at, absolute_expires_at
                       FROM api_refresh_families
                      WHERE user_id = ?1 AND state = 'active'
                        AND idle_expires_at > ?2 AND absolute_expires_at > ?2
                      ORDER BY last_used_at DESC, created_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![user_id, now], |r| {
                    Ok(ApiSessionInfo {
                        id: r.get(0)?,
                        kind: "api",
                        label: r.get(1)?,
                        ip: r.get(2)?,
                        created_at: r.get(3)?,
                        last_used_at: r.get(4)?,
                        idle_expires_at: r.get(5)?,
                        absolute_expires_at: r.get(6)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                sessions.push(row.map_err(|e| e.to_string())?);
            }
        }
        {
            let mut stmt = conn
                .prepare(
                    "SELECT id, label, ip, created_at, last_used_at, expires_at
                       FROM remembered_families
                      WHERE user_id = ?1 AND revoked = 0 AND expires_at > ?2
                      ORDER BY last_used_at DESC, created_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![user_id, now], |r| {
                    let expires: i64 = r.get(5)?;
                    Ok(ApiSessionInfo {
                        id: r.get(0)?,
                        kind: "remembered",
                        label: r.get(1)?,
                        ip: r.get(2)?,
                        created_at: r.get(3)?,
                        last_used_at: r.get(4)?,
                        idle_expires_at: expires,
                        absolute_expires_at: expires,
                    })
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                sessions.push(row.map_err(|e| e.to_string())?);
            }
        }
        sessions.sort_by(|a, b| {
            b.last_used_at
                .cmp(&a.last_used_at)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(sessions)
    }

    /// Owner-bound session revocation.
    ///
    /// - `Some(family_id)`: revokes that specific API or remembered family only
    ///   when owned by `user_id`.
    /// - `None`: revokes every API and remembered family of `user_id`, bumps
    ///   `credential_epoch` (also invalidating `member_api_keys` and live
    ///   sockets), and bumps `acl_generation`.
    pub fn api_refresh_revoke(
        &self,
        user_id: &str,
        family_id: Option<&str>,
        now: i64,
    ) -> Result<usize> {
        if now < 0 {
            return Err(DENIED.into());
        }
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let revoked = if let Some(fid) = family_id {
            let api_changed = tx
                .execute(
                    "UPDATE api_refresh_families
                        SET state = 'revoked',
                            revoked_at = COALESCE(revoked_at, ?3),
                            revoked_reason = COALESCE(revoked_reason, 'user_revoke')
                      WHERE id = ?1 AND user_id = ?2 AND state != 'revoked'",
                    params![fid, user_id, now],
                )
                .map_err(|e| e.to_string())?;
            let rem_changed = tx
                .execute(
                    "UPDATE remembered_families
                        SET revoked = 1
                      WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                    params![fid, user_id],
                )
                .map_err(|e| e.to_string())?;
            audit(&tx, user_id, "api_session.revoked", fid, None, None)?;
            api_changed + rem_changed
        } else {
            let api_changed = tx
                .execute(
                    "UPDATE api_refresh_families
                        SET state = 'revoked',
                            revoked_at = COALESCE(revoked_at, ?2),
                            revoked_reason = COALESCE(revoked_reason, 'user_revoke')
                      WHERE user_id = ?1 AND state != 'revoked'",
                    params![user_id, now],
                )
                .map_err(|e| e.to_string())?;
            let rem_changed = tx
                .execute(
                    "UPDATE remembered_families
                        SET revoked = 1
                      WHERE user_id = ?1 AND revoked = 0",
                    [user_id],
                )
                .map_err(|e| e.to_string())?;
            tx.execute(
                "UPDATE users SET credential_epoch = credential_epoch + 1 WHERE id = ?1",
                [user_id],
            )
            .map_err(|e| e.to_string())?;
            crate::user_row::bump_acl_generation(&tx).map_err(|e| e.to_string())?;
            audit(&tx, user_id, "api_session.revoked", "all", None, None)?;
            api_changed + rem_changed
        };
        tx.commit().map_err(|e| e.to_string())?;
        if let Some(fid) = family_id {
            self.api_refresh_cache.evict_family(fid);
        } else {
            self.api_refresh_cache.evict_user(user_id);
        }
        Ok(revoked)
    }

    /// Administrator-initiated revocation of all sessions (API + remembered +
    /// epoch bump) for `target`.
    pub fn api_refresh_admin_revoke_all(
        &self,
        actor: &str,
        actor_epoch: u64,
        target: &str,
        now: i64,
    ) -> Result<()> {
        if now < 0 {
            return Err(DENIED.into());
        }
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let target_user = if target.is_empty() || target.len() > 256 {
            None
        } else {
            crate::user_row::load_user(&tx, target)?
        };
        let check = require_admin_tx(&tx, actor, actor_epoch).and_then(|()| {
            target_user
                .as_ref()
                .ok_or_else(|| "target account not found".to_owned())
                .map(|_| ())
        });
        if let Err(err) = check {
            let audit_target = target_user
                .as_ref()
                .map(|u| u.id.as_str())
                .unwrap_or("invalid_target");
            audit(
                &tx,
                actor,
                "session.admin_revoke_refused",
                audit_target,
                None,
                None,
            )?;
            tx.commit().map_err(|e| e.to_string())?;
            return Err(err);
        }
        tx.execute(
            "UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, ?2),
                    revoked_reason = COALESCE(revoked_reason, 'admin_revoke')
              WHERE user_id = ?1 AND state != 'revoked'",
            params![target, now],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE remembered_families SET revoked = 1 WHERE user_id = ?1",
            [target],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE users SET credential_epoch = credential_epoch + 1 WHERE id = ?1",
            [target],
        )
        .map_err(|e| e.to_string())?;
        crate::user_row::bump_acl_generation(&tx).map_err(|e| e.to_string())?;
        audit(&tx, actor, "session.admin_revoked", target, None, None)?;
        tx.commit().map_err(|e| e.to_string())?;
        self.api_refresh_cache.evict_user(target);
        Ok(())
    }

    /// Logout by presenting a `ddc_rt_` refresh token (HMAC verified in memory
    /// before touching the database so forged tokens cannot revoke a victim).
    pub fn api_refresh_logout_by_token(&self, raw_token: &str, now: i64) -> std::result::Result<bool, ApiRefreshError> {
        if now < 0 {
            return Err(ApiRefreshError::Unauthorized);
        }
        let (family_id, generation, mac) = parse_token_parts(raw_token).map_err(|_| ApiRefreshError::Unauthorized)?;
        if !verify_token_mac(&self.api_refresh_key, family_id, generation, &mac) {
            return Err(ApiRefreshError::Unauthorized);
        }
        let _authority = self.google_authority_write().map_err(ApiRefreshError::Storage)?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        let owner: Option<String> = tx
            .query_row(
                "SELECT user_id FROM api_refresh_families WHERE id = ?1",
                [family_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        let changed = tx
            .execute(
                "UPDATE api_refresh_families
                    SET state = 'revoked',
                        revoked_at = COALESCE(revoked_at, ?2),
                        revoked_reason = COALESCE(revoked_reason, 'logout')
                  WHERE id = ?1 AND state != 'revoked'",
                params![family_id, now],
            )
            .map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        if let Some(user_id) = owner {
            tx.execute(
                "UPDATE remembered_families SET revoked = 1
                  WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                params![family_id, user_id],
            ).map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
            if changed > 0 {
                audit(&tx, &user_id, "api_session.logout", family_id, None, None)
                    .map_err(ApiRefreshError::Storage)?;
            }
        }
        tx.commit().map_err(|e| ApiRefreshError::Storage(e.to_string()))?;
        self.api_refresh_cache.evict_family(family_id);
        Ok(changed > 0)
    }

    /// Logout by authenticated access-token `(user_id, session_id)`.
    pub fn api_refresh_logout_by_session(
        &self,
        user_id: &str,
        session_id: &str,
        now: i64,
    ) -> Result<bool> {
        if now < 0 {
            return Err(DENIED.into());
        }
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let api_changed = tx
            .execute(
                "UPDATE api_refresh_families
                    SET state = 'revoked',
                        revoked_at = COALESCE(revoked_at, ?3),
                        revoked_reason = COALESCE(revoked_reason, 'logout')
                  WHERE id = ?1 AND user_id = ?2 AND state != 'revoked'",
                params![session_id, user_id, now],
            )
            .map_err(|e| e.to_string())?;
        let rem_changed = tx
            .execute(
                "UPDATE remembered_families
                    SET revoked = 1
                  WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                params![session_id, user_id],
            )
            .map_err(|e| e.to_string())?;
        if api_changed + rem_changed > 0 {
            audit(&tx, user_id, "api_session.logout", session_id, None, None)?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        self.api_refresh_cache.evict_family(session_id);
        Ok(api_changed + rem_changed > 0)
    }

    /// Global retention-safe prune of expired or revoked API refresh families
    /// and expired legacy upgrade fences. Intended for the gateway's daily
    /// lock-holder maintenance tick.
    pub fn api_refresh_prune_expired(&self, now: i64) -> Result<usize> {
        if now < 0 {
            return Err(DENIED.into());
        }
        let _authority = self.google_authority_write()?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM api_refresh_legacy_upgrades WHERE legacy_exp <= ?1",
            [now.saturating_sub(LEGACY_UPGRADE_RETENTION_AFTER_EXP_SECS)],
        )
        .map_err(|e| e.to_string())?;
        let deleted = tx
            .execute(
                "DELETE FROM api_refresh_families
                  WHERE (state != 'active' OR absolute_expires_at <= ?1 OR idle_expires_at <= ?1)
                    AND MAX(absolute_expires_at, COALESCE(revoked_at, 0)) <= ?2
                    AND NOT EXISTS (
                        SELECT 1 FROM api_refresh_legacy_upgrades u
                         WHERE u.family_id = api_refresh_families.id
                    )",
                params![now, now.saturating_sub(API_REFRESH_RETENTION_SECS)],
            )
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(deleted)
    }
}

#[cfg(test)]
#[path = "api_refresh_tests.rs"]
mod tests;
