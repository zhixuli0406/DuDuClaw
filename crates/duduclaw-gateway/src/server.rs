#[path = "server_company.rs"]
mod server_company;
mod data_exports_http;
#[path = "server_migration_bootstrap.rs"]
mod migration_bootstrap;
mod a2a_http;
#[path = "server_invites.rs"]
mod server_invites;
#[path = "web_push/mod.rs"]
pub(crate) mod web_push;
#[cfg(test)]
mod data_exports_http_tests;
#[cfg(test)]
mod task_rpc_http_tests;
#[cfg(test)]
mod extension_http_tests;

use axum::body::Bytes;
use axum::{
    Json, Router,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::{ConnectInfo, DefaultBodyLimit, Multipart},
    extract::{Query, State},
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::broadcast;
use tracing::{error, info, warn};

use duduclaw_auth::{JwtConfig, UserContext, UserDb};
use duduclaw_memory::causal::{CausalStore, CausalStoreError, EvidenceScope};
use duduclaw_memory::causal_identify::AdjustmentReadiness;

static WS_RATE_LIMITER: std::sync::LazyLock<Mutex<HashMap<IpAddr, (Instant, u32)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn check_ws_rate_limit(ip: IpAddr) -> bool {
    let mut map = WS_RATE_LIMITER.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    // Cleanup stale entries every time the map grows large
    if map.len() > 1000 {
        map.retain(|_, (t, _)| now.duration_since(*t).as_secs() < 120);
    }
    let entry = map.entry(ip).or_insert((now, 0));
    if now.duration_since(entry.0).as_secs() > 60 {
        *entry = (now, 1);
        return true;
    }
    entry.1 += 1;
    entry.1 <= 30 // max 30 WS connections per minute per IP
}

/// Login attempt rate limiter: max 5 attempts per (IP, email) per 15 minutes.
///
/// M2: previously keyed by email alone and never reset on success, which let a
/// remote attacker lock out any known account for 15 minutes simply by sending
/// bad passwords. Now the key includes the source IP (so one attacker IP cannot
/// exhaust the limit for a victim on a different IP) and a successful login
/// clears the counter (`reset_login_rate_limit`). Every loopback source
/// (127.0.0.0/8, ::1) counts as one IP, see [`login_throttle_ip`]. Shared by
/// `/api/login`, `/api/otp/request` and `/api/owner/verify`.
static LOGIN_RATE_LIMITER: std::sync::LazyLock<Mutex<HashMap<(IpAddr, String), (Instant, u32)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Rate-limit key address for every loopback caller. `is_loopback()` covers
/// all of `127.0.0.0/8` and `::1`, so keying by the raw peer would let a local
/// process rotate source addresses (127.0.0.2, .3, …) for a fresh budget each
/// time. Every loopback source collapses onto this one address; non-loopback
/// addresses keep their own key (M2: a remote attacker on one IP cannot spend
/// a victim's budget on another).
const LOOPBACK_THROTTLE_IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

/// The address the login limiter keys on for a peer `ip`.
pub(crate) fn login_throttle_ip(ip: IpAddr) -> IpAddr {
    if ip.is_loopback() {
        LOOPBACK_THROTTLE_IP
    } else {
        ip
    }
}

/// Returns `true` if the attempt from `(ip, email)` is within the rate budget.
/// Loopback peers share one key per email ([`login_throttle_ip`]).
pub(crate) fn check_login_rate_limit(ip: IpAddr, email: &str) -> bool {
    let ip = login_throttle_ip(ip);
    let mut map = LOGIN_RATE_LIMITER.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if map.len() > 10000 {
        map.retain(|_, (t, _)| now.duration_since(*t).as_secs() < 900);
    }
    let entry = map.entry((ip, email.to_string())).or_insert((now, 0));
    if now.duration_since(entry.0).as_secs() > 900 {
        *entry = (now, 1);
        return true;
    }
    entry.1 += 1;
    entry.1 <= 5
}

/// Clear the failed-attempt counter for `(ip, email)` after a successful login
/// so a legitimate user is never penalised for earlier typos (M2).
pub(crate) fn reset_login_rate_limit(ip: IpAddr, email: &str) {
    let ip = login_throttle_ip(ip);
    let mut map = LOGIN_RATE_LIMITER.lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&(ip, email.to_string()));
}

/// Per-IP rate limit for OTP *verification* (Haiku review #2/#3). The engine
/// already caps 5 attempts per challenge and 3 live challenges per account, but
/// verify itself had no IP throttle — a distributed guesser could try many
/// codes across challenges. This bounds verify attempts to 10 per IP per minute.
static OTP_VERIFY_RATE_LIMITER: std::sync::LazyLock<Mutex<HashMap<IpAddr, (Instant, u32)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn check_otp_verify_rate_limit(ip: IpAddr) -> bool {
    let mut map = OTP_VERIFY_RATE_LIMITER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if map.len() > 10000 {
        map.retain(|_, (t, _)| now.duration_since(*t).as_secs() < 60);
    }
    let entry = map.entry(ip).or_insert((now, 0));
    if now.duration_since(entry.0).as_secs() > 60 {
        *entry = (now, 1);
        return true;
    }
    entry.1 += 1;
    entry.1 <= 10
}

use crate::auth::AuthManager;
use crate::decision_brief::BriefEvidenceSelection;
use crate::decision_calibration::KnownDayInputs;
use crate::decision_empirical::{EmpiricalSamplingMode, EmpiricalSensitivityPlan};
use crate::decision_model_review::OutcomeModelReviewCriteria;
use crate::decision_operator_import::{MAX_OPERATOR_IMPORT_BODY_BYTES, OperatorPilotImportRequest};
use crate::decision_policy::{JointRiskScreenCriteria, StaffingResourcePlan};
use crate::decision_sensitivity::BoundedCount;
use crate::decision_shadow_screen::ShadowReviewCriteria;
use crate::decision_sla_shadow_dashboard::MAX_SHADOW_SLA_SOURCE_BODY_BYTES;
use crate::decision_store::{
    CausalSourceRemoval, DecisionScope, DecisionStore, DecisionStoreError,
};
use crate::extension::GatewayExtension;
use crate::handlers::MethodHandler;
use crate::protocol::WsFrame;
use crate::synthetic_connector_adapter::{
    SyntheticAdapterError, SyntheticLifecycleKind, SyntheticLocalConnectorAdapter,
};

/// Configuration for the WebSocket RPC gateway.
pub struct GatewayConfig {
    /// Bind address (e.g. `"0.0.0.0"`).
    pub bind: String,
    /// Port to listen on.
    pub port: u16,
    /// Optional authentication token.  When `None`, authentication is
    /// disabled.
    pub auth_token: Option<String>,
    /// Path to the DuDuClaw home directory (e.g. `~/.duduclaw`).
    pub home_dir: std::path::PathBuf,
    /// Extra allowed dashboard `Origin`s for WebSocket/CORS, beyond the built-in
    /// loopback hosts. Sourced from config.toml `[gateway] allowed_origins` +
    /// `DUDUCLAW_ALLOWED_ORIGINS`. Empty (default) => loopback-only, zero change.
    /// Entries may be `host`, `host:port`, or a full origin (scheme stripped on
    /// load). Needed when the dashboard is reached over a tailnet/proxy hostname.
    pub allowed_origins: Vec<String>,
    /// Plugin extension point. Defaults to [`NullExtension`].
    pub extension: Arc<dyn GatewayExtension>,
    /// Product form-factor restriction, always capped by the verified license.
    /// `None` resolves per request from the license and `DUDUCLAW_EDITION`.
    /// Debug assertions never permit elevation.
    pub edition: Option<duduclaw_core::EditionProfile>,
}

/// Internal shared state for the Axum application.
pub(crate) struct AppState {
    pub(crate) auth: AuthManager,
    pub(crate) handler: Arc<MethodHandler>,
    pub(crate) tx: broadcast::Sender<String>,
    /// Broadcast channel for real-time events (channel status, etc.) pushed to clients.
    pub(crate) event_tx: broadcast::Sender<String>,
    pub(crate) prepared_events: tokio::sync::OnceCell<broadcast::Sender<Arc<crate::handlers::PreparedPush>>>,
    /// User database for multi-user authentication.
    pub(crate) user_db: Arc<UserDb>,
    /// JWT configuration for token issuance and verification.
    pub(crate) jwt_config: Arc<JwtConfig>,
    /// Channel-DM delivery for passwordless login OTP codes (WP12). Injected so
    /// the pre-auth OTP handler never needs raw channel config / secret manager.
    pub(crate) otp_delivery: Arc<dyn crate::otp_delivery::OtpDeliverer>,
    /// DuDuClaw home directory (`~/.duduclaw`). Used by the voice endpoints to
    /// read `[voice]` STT/TTS config from `config.toml`.
    pub(crate) home_dir: std::path::PathBuf,
}

impl AsRef<MethodHandler> for AppState {
    fn as_ref(&self) -> &MethodHandler { &self.handler }
}

/// Identity policy and initial key creation are mandatory startup gates.
fn prepare_identity_key(home: &std::path::Path) -> std::io::Result<()> {
    let strict = duduclaw_core::require_identity_token_from_home(home)?;
    if !strict {
        tracing::warn!("MCP identity-token grace period is active; unverified employee claims are accepted only until identity_token_grace_until. Re-enable require_identity_token after upgrading agent configs.");
    }
    crate::identity_transition::log_startup_mode(home, strict);
    duduclaw_core::ensure_identity_key(home)?;
    info!(require_identity_token = strict, "MCP caller-identity signing key ready");
    Ok(())
}

/// Check any existing identity-store entry before schema initialization can
/// create a symlink target and obscure the original unreadable policy state.
fn precheck_identity_policy(home: &std::path::Path, personal: bool) -> Result<(), String> {
    match std::fs::symlink_metadata(home.join("users.db")) {
        Ok(metadata) if metadata.file_type().is_file() => {
            crate::mfa::precheck_boot_policy(home, personal).map(|_| ())
        }
        Ok(_) => Err("MFA policy state unavailable: users.db must be a regular file, not a symlink or special file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(all(test, unix))]
mod identity_policy_precheck_tests {
    use super::precheck_identity_policy;

    #[test]
    fn mfa_legacy_unseeded_policy_passes_boot_precheck_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute("DELETE FROM mfa_policy_state", []).unwrap();
        for personal in [false, true] {
            precheck_identity_policy(home.path(), personal).unwrap();
        }
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM mfa_policy_state", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        drop(duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap());
        assert!(!duduclaw_auth::mfa::read_enforcement(&conn).unwrap());
    }

    // Match the released users and unseeded policy schema, without invoking
    // the new migration to build the fixture (which would hide the regression).
    fn v1792_unseeded_store(home: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(home.join("users.db")).unwrap();
        conn.execute_batch("CREATE TABLE users (
            id TEXT PRIMARY KEY, email TEXT UNIQUE NOT NULL, display_name TEXT NOT NULL,
            password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'employee',
            status TEXT NOT NULL DEFAULT 'active', created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL, last_login TEXT,
            must_change_password INTEGER NOT NULL DEFAULT 0,
            bootstrap_owner INTEGER NOT NULL DEFAULT 0, credential_epoch INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE mfa_policy_state (
            id INTEGER PRIMARY KEY CHECK(id=1), enforced INTEGER NOT NULL, enforced_at INTEGER
        );").unwrap();
        conn
    }

    #[test]
    fn mfa_v1792_unseeded_upgrade_without_config_key_stays_false() {
        for personal in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let conn = v1792_unseeded_store(home.path());
            std::fs::write(home.path().join("config.toml"), "[gateway]\nport=18789\n").unwrap();
            precheck_identity_policy(home.path(), personal).unwrap();
            // The read-only precheck leaves seeding to UserDb, as on real boot.
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM mfa_policy_state", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
            let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
            crate::mfa::reload_policy(home.path());
            assert!(!crate::mfa::enforced(home.path(), personal).unwrap());
            assert_eq!(crate::mfa::policy_status(home.path())["degraded"], false);
            let rows = conn.prepare("SELECT id, enforced FROM mfa_policy_state").unwrap()
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap()
                .collect::<Result<Vec<_>, _>>().unwrap();
            assert_eq!(rows, vec![(1, 0)]);
        }
    }

    #[test]
    fn mfa_v1792_unseeded_upgrade_with_explicit_true_enforces_after_reload() {
        let home = tempfile::tempdir().unwrap();
        let conn = v1792_unseeded_store(home.path());
        std::fs::write(home.path().join("config.toml"), "[auth]\nmfa_enforced=true\n").unwrap();
        precheck_identity_policy(home.path(), false).unwrap();
        let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        assert!(!duduclaw_auth::mfa::read_enforcement(&conn).unwrap());
        crate::mfa::reload_policy(home.path());
        assert!(crate::mfa::enforced(home.path(), false).unwrap());
        assert_eq!(crate::mfa::policy_status(home.path())["degraded"], false);
        let rows = conn.prepare("SELECT id, enforced FROM mfa_policy_state").unwrap()
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(rows, vec![(1, 1)]);
    }

    #[test]
    fn legacy_identity_store_passes_without_initializing_mfa_tables() {
        let home = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute_batch("CREATE TABLE users(id TEXT)").unwrap();
        precheck_identity_policy(home.path(), false).unwrap();
        assert!(!crate::mfa::boot_policy(home.path(), false).unwrap());
        let tables: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name GLOB 'mfa_*'",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!(tables, 0);
    }

    #[test]
    fn partial_mfa_identity_store_refuses_before_initialization() {
        let home = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute_batch("CREATE TABLE users(id TEXT); CREATE TABLE mfa_credentials(id TEXT);").unwrap();
        assert!(precheck_identity_policy(home.path(), false).is_err());
        assert!(conn.prepare("SELECT enforced FROM mfa_policy_state").is_err());
        assert_eq!(crate::mfa::policy_status(home.path())["degraded"], true);
    }

    #[test]
    fn empty_and_non_sqlite_identity_stores_refuse() {
        for bytes in [b"".as_slice(), b"not a sqlite database".as_slice()] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("users.db");
            std::fs::write(&path, bytes).unwrap();
            assert!(precheck_identity_policy(home.path(), false).is_err());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn dangling_identity_symlink_refuses_before_database_initialization() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("missing-users.db");
        let link = home.path().join("users.db");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        for personal in [false, true] {
            let error = precheck_identity_policy(home.path(), personal).unwrap_err();
            assert!(error.contains("MFA policy state unavailable"), "{error}");
        }
        assert!(!target.exists(), "precheck must not create the symlink target");
        assert!(std::fs::symlink_metadata(link).unwrap().file_type().is_symlink());
    }

    #[test]
    fn absent_identity_store_allows_fresh_install_without_creating_database() {
        let home = tempfile::tempdir().unwrap();
        for personal in [false, true] {
            precheck_identity_policy(home.path(), personal).unwrap();
        }
        assert!(!home.path().join("users.db").exists());
    }

    #[test]
    fn identity_directory_and_existing_symlink_refuse_in_all_editions() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("users.db");
        std::fs::create_dir(&path).unwrap();
        for personal in [false, true] {
            assert!(precheck_identity_policy(home.path(), personal).is_err());
        }
        std::fs::remove_dir(&path).unwrap();
        let target = home.path().join("existing-users.db");
        std::fs::write(&target, b"preserve").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        for personal in [false, true] {
            assert!(precheck_identity_policy(home.path(), personal).is_err());
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"preserve");
    }
}

// Attempt ownership exactly once, before this process reads the live home.
// A failed attempt permanently keeps singleton-gated work disabled.
fn backup_restore_boot_allowed(
    pending: bool,
    acquire: impl FnOnce(bool) -> Result<(), String>,
) -> bool {
    match acquire(pending) {
        Ok(()) => true,
        Err(error) => {
            error!(error = %error, "gateway singleton acquisition failed at early boot");
            if pending {
                error!("pending backup restore deferred: another gateway may hold this data directory; marker and staged data are unchanged; singleton-gated work remains disabled for this process lifetime; restart after the other gateway exits to apply the pending restore");
            }
            false
        }
    }
}

#[cfg(test)]
mod backup_restore_boot_tests {
    use super::backup_restore_boot_allowed;

    #[test]
    fn no_marker_early_contention_never_promotes_after_marker_and_lock_change() {
        use std::cell::Cell;
        let pending = Cell::new(false);
        let lock_free = Cell::new(false);
        let attempts = Cell::new(0);
        let singleton_held = backup_restore_boot_allowed(pending.get(), |for_restore| {
            attempts.set(attempts.get() + 1);
            assert!(!for_restore);
            assert!(!lock_free.get());
            Err("held during early boot".into())
        });
        // The other gateway stages a restore after the second boot probe, then exits.
        assert!(!pending.get());
        pending.set(true);
        lock_free.set(true);
        let mut late_work_ran = false;
        if singleton_held {
            late_work_ran = true;
        }
        assert!(pending.get() && lock_free.get());
        assert!(!late_work_ran);
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn successful_early_attempt_enables_late_work_with_or_without_marker() {
        for pending in [false, true] {
            let singleton_held = backup_restore_boot_allowed(pending, |for_restore| {
                assert_eq!(for_restore, pending);
                Ok(())
            });
            let mut late_work_ran = false;
            if singleton_held {
                late_work_ran = true;
            }
            assert!(late_work_ran);
        }
    }

    #[test]
    fn pending_restore_contention_is_nonfatal() {
        assert!(!backup_restore_boot_allowed(true, |for_restore| {
            assert!(for_restore);
            Err("held by another gateway".into())
        }));
    }
}

#[cfg(test)]
#[test]
fn start_gateway_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    // Only construct and drop the future; this never starts a gateway.
    assert_send(start_gateway(GatewayConfig {
        bind: "127.0.0.1".into(), port: 0, auth_token: None,
        home_dir: std::path::PathBuf::new(), allowed_origins: vec![],
        extension: Arc::new(crate::extension::NullExtension), edition: None,
    }));
}

/// Start the WebSocket RPC gateway and block until it shuts down.
pub async fn start_gateway(config: GatewayConfig) -> duduclaw_core::error::Result<()> {
    if crate::migration_startup::maybe_run(&config.home_dir).await? { return Ok(()); }
    // v1.81 P1g: every ACL predicate refuses another person's Personal
    // employee in protected mode — installed before any RPC can arrive.
    crate::personal_visibility::install_acl_restriction(&config.home_dir);
    // Initialise the log broadcast channel (must happen before subscribers connect).
    let log_tx = crate::log::init_log_broadcaster();
    let tx = log_tx;
    // Advisory only: a blocked shell still permits chat and MCP tools. Keep
    // discovery and the real sandbox probe off the gateway's startup path.
    #[cfg(target_os = "linux")]
    tokio::spawn(async {
        if let Some(binary) = duduclaw_core::which_codex() {
            let result = crate::runtime::codex_sandbox::probe(&binary).await;
            if result.blocked() {
                warn!("{}", result.message(crate::updater::is_containerized()));
                if let crate::runtime::codex_sandbox::SandboxProbe::Blocked { detail, .. } = &result {
                    tracing::debug!(detail = %duduclaw_core::truncate_bytes(detail, 2048), "Codex employee shell sandbox probe blocked");
                }
            }
        }
    });
    // Boot reference for the /healthz scheduler-staleness probe.
    SERVER_START_UNIX.store(
        chrono::Utc::now().timestamp(),
        std::sync::atomic::Ordering::Relaxed,
    );

    let home_dir = config.home_dir.clone();
    // Resolve once, before config provisioning; persist and bind this same
    // validated address instead of interpolating environment strings into TOML.
    if config.port == 0 {
        return Err(duduclaw_core::error::DuDuClawError::Gateway(
            "gateway port must be between 1 and 65535".into(),
        ));
    }
    let listener_addr = tokio::net::lookup_host((config.bind.as_str(), config.port))
        .await
        .map_err(|e| duduclaw_core::error::DuDuClawError::Gateway(e.to_string()))?
        .next()
        .ok_or_else(|| duduclaw_core::error::DuDuClawError::Gateway("gateway bind resolved to no address".into()))?;


    // Never retry after reading the live home, even if a restore appears later.
    let singleton_held = backup_restore_boot_allowed(
        crate::backup_restore::read_marker(&home_dir).is_some(),
        |pending| {
            if pending {
                duduclaw_core::gateway_instance::acquire_for_restore(&home_dir)
            } else {
                duduclaw_core::gateway_instance::acquire(&home_dir)
            }
        },
    );

    // ── B5 (OS security line P0): boot event ──────────────────────────────
    // One `os_boot` row per gateway process start, chained (B1) into
    // `security_audit.jsonl` — the durable "when did this box last come up,
    // running what" record neither `journald` drop-ins nor the OS timers
    // (later waves) can substitute for from inside this process. Cheap,
    // synchronous, best-effort (same fire-and-forget convention as every
    // other `append_audit_event` call site in this codebase — an audit-write
    // failure must never block boot). `running_image_version()` reads
    // `/etc/os-release`'s `IMAGE_VERSION=` and is `None` off-appliance.
    duduclaw_security::audit::log_os_boot(
        &home_dir,
        crate::os_update::running_image_version().as_deref(),
    );

    // ── WP-G1: apply a pending device-migration restore, if any ──────────
    // Must run before anything else in this function touches `home_dir`'s
    // files (config.toml, identity.key, org.toml, MCP key, …) — those are
    // exactly the files a restore replaces, so doing this first means this
    // boot's own bootstrap steps below always see the POST-restore state,
    // never a stale mix. Cheap no-op (`Ok(None)`) on every boot with no
    // pending marker — the overwhelming majority — so this costs nothing on
    // a non-appliance install or an appliance box that never ran
    // `device.backup_restore`. See `backup_restore.rs`'s module doc for the
    // full ordering guarantee (old data is always preserved, never deleted).
    if singleton_held {
        match crate::backup_restore::perform_pending_restore_swap(
            &home_dir,
            &chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string(),
        ) {
            Ok(Some(report)) => {
                crate::metrics::global_metrics().backup_restore_swap_ok();
                info!(
                    preserved = %report.preserved_dir.display(),
                    entries = report.entries_swapped,
                    "device migration restore applied at boot — previous data preserved"
                );
            }
            Ok(None) => {}
            Err(e) => {
                crate::metrics::global_metrics().backup_restore_swap_fail();
                tracing::error!(
                    error = ?e,
                    "device migration restore failed at boot — gateway continues with whatever \
                     state is on disk; if old data was already preserved it is under a \
                     restore-backup-<timestamp> directory in the home dir"
                );
            }
        }
    }

    // Diagnose the effective, post-restore home before authority stores
    // initialize or background readers start. Never change owners or ACLs.
    #[cfg(windows)]
    if let Err(error) = crate::fs_safe::sqlite::check_home_boundary(&home_dir) {
        warn!(%error, "Features that read authority databases (users.db etc.) stay unavailable on Windows until the DuDuClaw home and its parent folders up to the nearest protected folder (normally the user profile) grant access only to the current user, SYSTEM and Administrators");
    }

    if singleton_held {
        duduclaw_core::root_key::recovery::initialize(&home_dir);
    }

    let _identity_listener = if singleton_held {
        Some(crate::run_identity::start_listener(&home_dir).await
            .map_err(duduclaw_core::error::DuDuClawError::Security)?)
    } else { None };


    // ── System-settings app: re-apply a persisted static wired-network
    // config, if any (see `network::wired::reapply_wired_config_on_boot`'s
    // own doc for WHY — the sysd verb's effect lives on tmpfs, so it does
    // not survive a reboot on its own). Spawned rather than awaited so a
    // slow/unresponsive `duduclaw-sysd` can never delay the rest of boot;
    // the function itself no-ops instantly off-appliance or with nothing
    // persisted, and every failure is logged, never propagated.
    {
        let home_dir = home_dir.clone();
        tokio::spawn(async move {
            crate::network::wired::reapply_wired_config_on_boot(&home_dir).await;
        });
    }

    // ── H3g-b: surface a failed /data migration to the dashboard ─────────
    // `duduclaw-data-migrate.service` runs before this process and, on
    // failure, records `<home>/system/migrations.failed.json` — nothing
    // ever read that back until now. Spawned (not awaited) for the same
    // reason as the wired-config reapply just above: a slow/failing
    // task-store open must never delay the rest of boot. See
    // `migration_alert.rs`'s module doc for the one-time-per-failure dedup
    // contract.
    {
        let home_dir = home_dir.clone();
        tokio::spawn(async move {
            crate::migration_alert::check_and_notify(&home_dir).await;
        });
    }

    // Validate the installation policy after a possible restore and before runtime startup.
    crate::product_policy::load(&home_dir).map_err(duduclaw_core::error::DuDuClawError::Config)?;
    crate::runtime_readiness::log_startup_missing(&home_dir);
    // F6h: memory namespace writer gate (a no-op outside protected mode).
    crate::isolation_label_stores::install_memory_gate();
    crate::data_exports::initialize(&home_dir)
        .map_err(duduclaw_core::error::DuDuClawError::Gateway)?;
    {
        let export_home = home_dir.clone();
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(std::time::Duration::from_secs(60));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                let home = export_home.clone();
                match tokio::task::spawn_blocking(move || crate::data_exports::sweep(&home)).await {
                    Ok(Ok(())) => {}
                    _ => warn!("customer data export cleanup failed"),
                }
            }
        });
    }

    // ── Memory-db split self-heal (2026-08-20 關鍵洞察 incident) ─────────
    // Merge any per-agent `agents/<id>/[state/]memory.db` back into the
    // shared `<home>/memory.db` and archive the source file, restoring the
    // invariant `handlers.rs::agent_memory_db_path` relies on (reads prefer
    // the per-agent file when it exists, but the live write path is the
    // shared file). Runs before any subsystem opens memory engines. Cheap
    // no-op when no per-agent files exist — the overwhelming majority of
    // boots. Failures leave the source files in place and never abort boot.
    {
        let report = crate::memory_migrate::merge_per_agent_memory_dbs(&home_dir);
        if report.merged_files > 0 {
            info!(
                files = report.merged_files,
                memories = report.memories_rows,
                key_facts = report.key_facts_rows,
                "per-agent memory.db files merged into shared memory.db"
            );
        }
        for e in &report.errors {
            tracing::warn!(error = %e, "per-agent memory.db merge failure (file left in place)");
        }
    }

    // Opt-in group context retention. The helper re-checks lock ownership
    // every pass, including after this process loses the gateway lock.
    {
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
            loop {
                interval.tick().await;
                let pass_home = home.clone();
                if let Err(error) = crate::group_context::blocking(move || crate::group_context::maintenance(&pass_home)).await {
                    tracing::warn!(%error, "group context retention pass failed");
                }
            }
        });
    }

    // Pending-confirmation ledger GC (expired ledgers, orphan locks, stale
    // temp files). `maintenance` re-checks the gateway instance lock on every
    // pass and does nothing in a process that does not hold it.
    {
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
            loop {
                interval.tick().await;
                let pass_home = home.clone();
                match tokio::task::spawn_blocking(move || crate::pending_items::maintenance(&pass_home)).await {
                    Ok(Ok(report)) => tracing::debug!(
                        removed_ledgers = report.removed_ledgers,
                        rewritten_ledgers = report.rewritten_ledgers,
                        removed_locks = report.removed_locks,
                        removed_temps = report.removed_temps,
                        busy = report.busy,
                        refused = report.refused,
                        "pending ledger GC pass"
                    ),
                    Ok(Err(error)) => tracing::warn!(%error, "pending ledger GC pass failed"),
                    Err(error) => tracing::warn!(%error, "pending ledger GC task failed"),
                }
            }
        });
    }

    // Turn-origin proof records (schedules, reminders, goals): remove the
    // ones no job references any more. Only the gateway-lock holder works.
    {
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let pass_home = home.clone();
                if tokio::task::spawn_blocking(move || crate::recipient_guard::origin::maintenance(&pass_home))
                    .await
                    .is_err()
                {
                    tracing::warn!("origin proof cleanup pass failed");
                }
            }
        });
    }

    // ── Forget by source: resume unfinished external steps (P2-B, D10) ───
    // An apply already deleted the rows and wrote the tombstones; what may
    // remain are its follow-up steps (auto wiki pages, review cards, hiding
    // the messages, clearing the session summary). They are idempotent and
    // only carry out what the operator confirmed, so they run in the
    // background without delaying boot — and again every 10 minutes, so a
    // CLI apply killed after commit is finished by the running gateway rather
    // than at its next restart (P2-B L-2).
    {
        let home_for_forget = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(600));
            loop {
                interval.tick().await;
                crate::memory_forget_steps::resume_unfinished_at_boot(&home_for_forget).await;
            }
        });
    }

    {
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if let Err(error) = crate::disconnect_forget::sweep(&home).await {
                    tracing::warn!(%error, "disconnect forget sweep deferred");
                }
            }
        });
    }

    let extension = config.extension.clone();
    let edition_override = config.edition;
    // Verify/seed the license before choosing defaults: a fresh licensed team
    // must not be mistaken for Personal until the later service startup.
    let (_license_runtime, boot_edition) = crate::license_runtime::LicenseRuntime::bootstrap_with_edition(
        home_dir.clone(), edition_override,
    ).await;
    info!("edition_profile={}", boot_edition.as_str());
    crate::isolation_readiness::initialize(!boot_edition.is_personal());
    crate::isolation_readiness::connect_backend().await;
    // Allow an old store with no MFA tables; refuse a partial MFA schema or
    // unreadable policy before schema initialization can hide the failure.
    precheck_identity_policy(&home_dir, boot_edition.is_personal())
        .map_err(duduclaw_core::error::DuDuClawError::Gateway)?;
    // Provision before UserDb::new consumes the only fresh-install signal.
    let fresh_team = !boot_edition.is_personal() && crate::mfa::policy_store_is_absent(&home_dir);
    let env_key = std::env::var(duduclaw_core::ENV_MCP_API_KEY).ok();
    match crate::mcp_internal_key::ensure_internal_mcp_key_for_gateway(
        &home_dir, listener_addr, boot_edition.is_personal(), env_key.as_deref(),
    ) {
        Ok(key) => {
            duduclaw_core::set_internal_mcp_api_key(key);
            info!("internal MCP API key registered for this gateway");
        }
        Err(error) if fresh_team => {
            // Continuing could create users.db with the legacy false default
            // and consume the fresh-install signal. Keep first boot retryable
            // until strict config and durable policy have both been recorded.
            return Err(duduclaw_core::error::DuDuClawError::Gateway(error));
        }
        Err(error) => {
            // No fallback config write. MFA reload remains degraded if its
            // durable boundary/config cannot be read.
            tracing::warn!(%error, "internal MCP key provisioning failed");
        }
    }

    // Existing/legacy stores still migrate without changing their MFA policy.
    let user_db_path = home_dir.join("users.db");
    let user_db = Arc::new(UserDb::new(&user_db_path).map_err(|e| {
        duduclaw_core::error::DuDuClawError::Gateway(format!(
            "Failed to initialize user database: {e}"
        ))
    })?);

    // Publish the company-tools marker after UserDb has migrated the
    // isolation policy epoch. Keep this before any MCP poller, channel or
    // dispatcher can use third-party tools. Failure leaves those tools
    // unavailable and the Admin recovery UI available.
    if singleton_held {
        let migration_home = home_dir.clone();
        match tokio::task::spawn_blocking(move || {
            crate::company_tools_migrate::initialize_on_boot(&migration_home)
        }).await {
            Ok(status) if status.registry_state != crate::company_tools_migrate::RegistryState::Ok => {
                warn!(state = ?status.registry_state, "Company tools registry unavailable; administrator recovery required");
            }
            Err(_) => warn!("Company tools registry initialization task failed"),
            _ => {}
        }
    }

    // ── MCP Events: keep subscriptions alive (2026-10-08) ─────────
    // Re-calls `events/subscribe` before each grant runs out; does nothing
    // on an install with no subscriptions file.
    crate::mcp_events::service::spawn_refresh_sweep(home_dir.clone());
    // Poll-mode subscriptions: only the process holding the gateway lock
    // polls (see `mcp_events::poll`).
    crate::mcp_events::poll::spawn_poll_loop(home_dir.clone());

    // RM-134 (v1.82) — move dashboard-issued `[mcp_keys]` entries into the
    // hashed key store (`mcp_keys.db`) and out of config.toml. Runs after the
    // internal key provisioning above (which records that key's fingerprint).
    // Idempotent and crash-safe: the pending set is recorded first, an entry
    // leaves config only once the store holds it and its audit record is
    // written; until then it stays pending, where the legacy window still
    // accepts it. Once nothing is pending the completion marker is written
    // and config.toml is never consulted for a non-internal key again; a
    // later `[mcp_keys]` entry is reported as ignored, never imported.
    match crate::mcp_keys_lifecycle::migrate_config_keys(&home_dir) {
        Ok(report) if report.inserted + report.removed_from_config + report.kept_in_config > 0 => {
            info!(?report, "MCP key store migration");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "MCP key store migration did not complete; keys stay in config.toml"),
    }

    // RM-166 (round 2, owner decision 2026-11-09) — record once when this
    // release first started on this home, for the dashboard's 30-day
    // "strict mode is on" notice. Never writes config.toml and never weakens
    // strict mode (no automatic grace). Must run before
    // `prepare_identity_key`, whose key creation would make a fresh install
    // look like an existing one. Failures only log.
    crate::identity_transition::record_first_start(&home_dir);

    // WP21 debt ⑧ — mint `<home>/identity.key` if absent, before any MCP env
    // block is assembled, so every `.mcp.json` / runtime config written later
    // in this boot carries a signable `DUDUCLAW_AGENT_TOKEN`. Never rotates an
    // existing key (that would invalidate tokens held by live CLI children).
    prepare_identity_key(&home_dir).map_err(|e| {
        duduclaw_core::error::DuDuClawError::Gateway(format!(
            "MCP identity initialization failed; repair the identity policy/key before restarting: {e}"
        ))
    })?;

    // WP22 T1 — bootstrap `<home>/org.toml`, the authoritative record of who
    // reports to whom. Seeding happens **once**, only when the file is absent:
    // re-importing every boot would re-open the very hole this file closes
    // (tamper with `agent.toml`, wait for a restart, watch the tampered value
    // get promoted to authority). An operator who edits `agent.toml` by hand
    // adopts the change explicitly with `duduclaw org sync`; `duduclaw doctor`
    // reports the drift until they do. Agents with no record keep resolving
    // from their `agent.toml`, so a failure here degrades to the pre-WP22
    // behaviour rather than to an outage.
    match duduclaw_core::org_store::seed_if_absent(&home_dir) {
        Ok(Some(count)) => info!(
            agents = count,
            "organisational authority seeded at {} (one-time bootstrap from agent.toml)",
            duduclaw_core::org_store::org_store_path(&home_dir).display()
        ),
        Ok(None) => {
            let drift = duduclaw_core::org_store::detect_drift(&home_dir);
            if drift.is_empty() {
                info!("organisational authority loaded from org.toml");
            } else {
                tracing::warn!(
                    agents = drift.len(),
                    "org.toml disagrees with {} agent.toml mirror(s) — delegation uses \
                     org.toml; run `duduclaw org sync` (or fix via the dashboard org chart) \
                     to adopt the file edits. `duduclaw doctor` lists them.",
                    drift.len()
                );
            }
        }
        Err(e) => tracing::warn!(
            error = %e,
            "could not create org.toml — organisational authority falls back to each \
             agent.toml (pre-WP22 behaviour); delegation still works"
        ),
    }

    // An import replace that stopped half way (installer killed at the
    // dashboard's timeout, machine went down) is put back now: the earlier
    // version restored, the half-installed one moved aside, an audit event
    // and a warning written per replace (`expert_replace_journal`).
    for r in crate::expert_replace_journal::recover_interrupted(
        &home_dir,
        crate::expert_replace_journal::RecoverScope::Abandoned,
    )
    .await
    {
        tracing::warn!(
            slug = %r.slug,
            failures = r.outcome.failures.len(),
            "import replace recovered at start"
        );
    }

    // Install operator-configured extra allowed Origins for dashboard WS/CORS.
    // Empty by default => built-in loopback origins only (no behaviour change).
    remembered_sessions::set_origins(&config.allowed_origins, Some(config.port));
    let extra_origins = init_allowed_origins(config.allowed_origins.clone());
    if extra_origins.is_empty() {
        info!("dashboard WS/CORS: loopback origins only (localhost / 127.0.0.1 / [::1])");
    } else {
        info!(
            "dashboard WS/CORS: {} extra allowed origin(s): {}",
            extra_origins.len(),
            extra_origins.join(", ")
        );
    }

    // ── BUG-2 fix: anchor EvolutionEvents audit log to home_dir, not cwd ──
    //
    // EvolutionEventLogger::from_env() falls back to cwd-relative
    // "data/evolution/events" if neither EVOLUTION_EVENTS_DIR nor DUDUCLAW_HOME
    // is set. When the gateway runs with cwd=$HOME, audit events are silently
    // dropped because the path doesn't exist. We pin both env vars before any
    // emitter is constructed so every component sees the same target.
    {
        let events_dir = home_dir.join("evolution").join("events");
        // SAFETY: process is single-threaded at this point in start_gateway
        // (no other tasks have been spawned yet). Setting env vars here is
        // safe; later threads only read.
        if std::env::var_os("EVOLUTION_EVENTS_DIR").is_none() {
            unsafe {
                std::env::set_var("EVOLUTION_EVENTS_DIR", &events_dir);
            }
            info!("EVOLUTION_EVENTS_DIR defaulted to {}", events_dir.display());
        }
        if std::env::var_os("DUDUCLAW_HOME").is_none() {
            unsafe {
                std::env::set_var("DUDUCLAW_HOME", &home_dir);
            }
        }
        // Run a synchronous-ish self-test so a misconfigured path surfaces at
        // boot rather than after the first prediction error.
        let logger = crate::evolution_events::logger::EvolutionEventLogger::from_env();
        if let Err(e) = logger.self_test().await {
            warn!(
                "EvolutionEvents audit log path {} is not writable: {e} — \
                 audit events will be silently dropped until this is fixed",
                events_dir.display()
            );
        }
    }

    let handler = MethodHandler::with_extension(config.home_dir, extension.clone()).await;
    handler.set_edition_override(edition_override).await;
    let isolation_agents = handler.registry().clone();
    crate::isolation_mcp::boot_protected(&home_dir, user_db.clone(), Arc::new(move |agent| {
        use crate::isolation_mcp::VerificationError;
        let registry = isolation_agents.try_read().map_err(|_| VerificationError::Unavailable)?;
        let employee = registry.get(agent).ok_or(VerificationError::Revoked)?;
        if !employee.config.agent.status.is_operational() {
            return Err(VerificationError::Revoked);
        }
        Ok(())
    })).await;

    // F6g §3.6 (F6d boot wiring): finish, roll forward or roll back every
    // interrupted adoption (`adopting` quarantine row). Protected mode only;
    // spawnd IPC on the blocking pool, never delays boot. A roll-forward puts
    // the adopted tree under agents/, so the registry is rescanned after.
    // Only where the isolation architecture (spawnd) is installed.
    if crate::runtime_readiness::isolation_active() {
        let (recover_home, recover_registry) = (home_dir.clone(), handler.registry().clone());
        tokio::spawn(async move {
            let now = chrono::Utc::now().timestamp();
            let home = recover_home.clone();
            match tokio::task::spawn_blocking(move || crate::isolation_restore_rpc::recover_adoptions_on_boot(&home, now)).await {
                Ok(Ok(report)) => {
                    for (label, code) in &report.failed {
                        warn!(label = %label, code, "employee adoption recovery at boot refused; retried on the next request");
                    }
                    if !report.done.is_empty() {
                        info!(count = report.done.len(), "employee adoptions recovered at boot");
                        if report.done.iter().any(|(_, _, action)| *action == "rolled_forward") {
                            if let Err(error) = recover_registry.write().await.scan().await {
                                warn!(error = %error, "employee adoption recovery: registry rescan failed");
                            }
                        }
                    }
                }
                Ok(Err(error)) => warn!(code = error.code(), "employee adoption recovery at boot unavailable"),
                Err(_) => warn!("employee adoption recovery at boot panicked"),
            }
        });
        // F6i (§3.6): finish every quarantine purge a crash interrupted
        // (`purging` row) before anything else runs for its label.
        let purge_home = home_dir.clone();
        tokio::spawn(async move {
            let now = chrono::Utc::now().timestamp();
            match tokio::task::spawn_blocking(move || crate::isolation_purge::recover_purges_on_boot(&purge_home, now)).await {
                Ok(Ok((finished, failed))) => {
                    for (label, code) in &failed {
                        warn!(label = %label, code, "quarantine purge recovery at boot refused; retried on the next purge");
                    }
                    if !finished.is_empty() { info!(count = finished.len(), "quarantine purges finished at boot"); }
                }
                Ok(Err(error)) => warn!(code = error.code(), "quarantine purge recovery at boot unavailable"),
                Err(_) => warn!("quarantine purge recovery at boot panicked"),
            }
        });
    }

    // Initialize cost telemetry (must happen before any Claude CLI calls)
    if let Err(e) = crate::cost_telemetry::init_telemetry(&home_dir) {
        tracing::warn!(error = %e, "Failed to initialize cost telemetry — continuing without it");
    }

    // ── RFC-23: redaction pipeline bootstrap ────────────────────
    // Reads `[redaction]` from config.toml. When `enabled = false`
    // (default) the manager is never built; existing behaviour is
    // unchanged. When enabled, `swap_redaction_manager` installs the
    // manager AND its paired vault-GC task (the handler owns both, so
    // `redaction.update` can later hot-swap them without a restart).
    //
    // Three outcomes, never conflated (DESIGN-redaction-field-rules-2026-09
    // §12, decision B): not configured ⇒ nothing; configured+enabled ⇒ build;
    // unparseable config OR a manager that refuses to open ⇒ **poison state**.
    // Poison is loud (ERROR log + Activity Feed + dashboard banner) and
    // recoverable via `redaction.update`; the gateway still boots, because
    // redaction of tool results happens in the `duduclaw mcp-server`
    // subprocess (which already refuses to start on a broken config), not here.
    {
        let cfg_path = home_dir.join("config.toml");
        let raw = match std::fs::read_to_string(&cfg_path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                // Unreadable (permissions, I/O) is not "absent" — treat it as
                // a poison cause rather than silently running unprotected.
                let reason = crate::redaction_integration::poison_reason(format!(
                    "config.toml 無法讀取：{e}"
                ));
                error!(error = %e, "RFC-23 redaction: config.toml unreadable — entering poison state");
                handler
                    .set_redaction_poison(Some(crate::handlers::RedactionPoison::new(
                        reason.clone(),
                    )))
                    .await;
                crate::redaction_integration::post_redaction_activity(
                    &home_dir,
                    "redaction_init_failed",
                    &format!("去識別化保護未能啟動：{reason}"),
                )
                .await;
                None
            }
        };

        match crate::redaction_integration::classify_redaction_boot(raw.as_deref()) {
            crate::redaction_integration::BootOutcome::Enabled(rcfg) => {
                match crate::redaction_integration::build_manager_from_home(&home_dir, *rcfg) {
                    Ok(manager) => {
                        info!(
                            rules = manager.engine().rule_count(),
                            ttl_h = manager.vault_ttl_hours(),
                            "RFC-23 redaction pipeline enabled"
                        );
                        handler.swap_redaction_manager(Some(manager)).await;
                    }
                    Err(e) => {
                        let reason = crate::redaction_integration::poison_reason(e.to_string());
                        error!(
                            error = %e,
                            "RFC-23 redaction pipeline FAILED to initialise — \
                             gateway enters the redaction POISON state. Check \
                             config.toml [redaction] and ~/.duduclaw/redaction/."
                        );
                        handler
                            .set_redaction_poison(Some(crate::handlers::RedactionPoison::new(
                                reason.clone(),
                            )))
                            .await;
                        crate::redaction_integration::post_redaction_activity(
                            &home_dir,
                            "redaction_init_failed",
                            &format!("去識別化保護未能啟動：{reason}"),
                        )
                        .await;
                    }
                }
            }
            crate::redaction_integration::BootOutcome::Poisoned(reason) => {
                error!(
                    reason = %reason,
                    "RFC-23 redaction config could not be parsed — gateway enters \
                     the redaction POISON state (no redaction manager installed)."
                );
                handler
                    .set_redaction_poison(Some(crate::handlers::RedactionPoison::new(
                        reason.clone(),
                    )))
                    .await;
                crate::redaction_integration::post_redaction_activity(
                    &home_dir,
                    "redaction_init_failed",
                    &format!("去識別化保護未能啟動：{reason}"),
                )
                .await;
            }
            crate::redaction_integration::BootOutcome::Disabled => {
                if handler.get_redaction_poison().await.is_none() {
                    handler.swap_redaction_manager(None).await;
                }
                tracing::debug!("Redaction pipeline not enabled in config.toml");
            }
        }
    }

    // License verification already ran before MFA provisioning. Start remote
    // refresh/CRL work here, after the rest of the early service initialization.
    crate::license_runtime::set_global(_license_runtime.clone());
    let _license_tasks = _license_runtime.spawn_background_tasks();

    // Initialize wiki trust store (Phase 2 of wiki RL trust feedback).
    // Best-effort: if open fails, the rest of the system still works — RAG
    // simply falls back to frontmatter trust and trust feedback is skipped.
    {
        let trust_db = home_dir.join("wiki_trust.db");
        let pre_existing = trust_db.exists();

        // Phase 7: read [wiki.trust_feedback] + [wiki.trust_feedback.janitor]
        // from config.toml. Missing/malformed → safe defaults.
        let (trust_cfg, janitor_cfg, federation_cfg) = {
            let raw = std::fs::read_to_string(home_dir.join("config.toml")).unwrap_or_default();
            let table: toml::Table = raw.parse().unwrap_or_default();
            (
                duduclaw_memory::trust_store::TrustStoreConfig::from_toml(&table),
                duduclaw_memory::JanitorConfig::from_toml(&table),
                crate::wiki_trust_federation::FederationConfig::from_toml(&table),
            )
        };

        // R4 DEBT-3: propagate the configured tracker cap to the
        // process-global feedback module before any traffic arrives.
        duduclaw_memory::feedback::set_max_active_conversations(trust_cfg.max_active_conversations);
        match duduclaw_memory::trust_store::init_global_trust_store_with_config(
            &trust_db, trust_cfg,
        ) {
            Ok(store) => {
                info!(
                    path = %trust_db.display(),
                    cap = trust_cfg.per_conversation_cap,
                    archive_threshold = trust_cfg.archive_threshold,
                    daily_limit = trust_cfg.daily_signal_limit,
                    "Wiki trust store initialized"
                );

                // Phase 7 migration: on first creation of the trust DB, seed
                // rows from existing wiki frontmatter so `trust_audit` shows
                // a meaningful baseline immediately. Idempotent for re-runs.
                if !pre_existing {
                    let agents_dir = home_dir.join("agents");
                    if agents_dir.exists() {
                        match store.bootstrap_from_wiki(&agents_dir) {
                            Ok((inserted, skipped)) => info!(
                                inserted,
                                skipped, "Wiki trust store bootstrapped from frontmatter"
                            ),
                            Err(e) => warn!(error = %e, "Wiki trust bootstrap failed"),
                        }
                    }
                }

                // Phase 3 / R2-4: restart-aware daily janitor.
                // Reads `last_janitor_run_at` from the trust DB on boot;
                // fires immediately if more than a full interval has elapsed
                // since the last run, otherwise sleeps until the next 24-h
                // boundary. Persists the timestamp after every successful
                // pass so a crash-then-restart cycle never skips retention.
                let agents_dir = home_dir.join("agents");
                let janitor_store = store.clone();
                tokio::spawn(async move {
                    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

                    let last_run = janitor_store
                        .meta_get("last_janitor_run_at")
                        .ok()
                        .flatten()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                        .map(|d| d.with_timezone(&chrono::Utc));

                    // If we've never run OR more than one interval has passed,
                    // run immediately.
                    let initial_delay = match last_run {
                        Some(t) => {
                            let elapsed = chrono::Utc::now()
                                .signed_duration_since(t)
                                .to_std()
                                .unwrap_or(INTERVAL);
                            INTERVAL.saturating_sub(elapsed)
                        }
                        None => std::time::Duration::ZERO,
                    };
                    if !initial_delay.is_zero() {
                        tokio::time::sleep(initial_delay).await;
                    }

                    loop {
                        run_wiki_janitor_pass(&agents_dir, &janitor_store, &janitor_cfg);
                        let now_str = chrono::Utc::now().to_rfc3339();
                        if let Err(e) = janitor_store.meta_set("last_janitor_run_at", &now_str) {
                            warn!(error = %e, "failed to persist janitor last-run timestamp");
                        }
                        tokio::time::sleep(INTERVAL).await;
                    }
                });

                // Phase 7: federation transport — periodic export to peers.
                // Skipped silently when no peers configured.
                if !federation_cfg.peers.is_empty() {
                    crate::wiki_trust_federation::spawn_federation_pusher(
                        store.clone(),
                        federation_cfg,
                    );
                }
            }
            Err(e) => warn!(
                path = %trust_db.display(),
                error = %e,
                "Wiki trust store init failed — trust feedback disabled"
            ),
        }
    }

    // Discovery never resumes a crashed experiment. The maintenance gate
    // shares the operator lease, so a live CLI run is left alone.
    if let Err(error) = crate::discovery::maintenance::on_gateway_start(&home_dir) {
        warn!(%error, "discovery startup maintenance refused");
    }

    // Task-sandbox leftovers (containers stopped or past their deadline,
    // orphaned run directories): at boot, then every 10 minutes so a failed
    // per-task cleanup does not wait for the next restart. Background:
    // never delays boot; a no-op while `<home>/sandbox` does not exist.
    tokio::spawn(crate::task_sandbox::sweep::run_periodically(
        home_dir.clone(),
    ));

    // Tool-driven computer-use sessions (`computer_*` MCP tools →
    // `POST /api/internal/computer-use`): the reaper ends expired or idle
    // sessions every 15 s; the orphan sweep removes `duduclaw-cu-*`
    // containers of this home a crashed gateway left behind, at boot and
    // every 10 minutes.
    let computer_use_sessions =
        crate::computer_use_sessions::ComputerUseSessions::new(home_dir.clone());
    computer_use_sessions.spawn_background();

    // ── Initialize user database & JWT ───────────────────────
    crate::mfa::reload_policy(&home_dir);
    // Establish the non-retroactive window before any channel accepts turns.
    handler.resolve_edition_profile().await;
    if let Err(e) = crate::team_oversight::observe_window(&home_dir, &user_db, "gateway_boot") {
        // The observer persists reset-required (or retains a process latch
        // when the DB is unavailable). Only B5 stays fenced; ordinary
        // gateway operation must not depend on a new history audit writer.
        warn!(error=%e,"team history activation sync failed; team history remains unavailable");
    }
    // A completed root-authenticated migration has an empty, fresh users DB.
    // Its first Admin is established only through the root-issued setup token.
    let migration_bootstrap = migration_bootstrap::start(&home_dir, user_db.clone(), listener_addr).await?;
    let bootstrap_password = if migration_bootstrap.is_some() { None } else { match user_db.ensure_default_admin() {
        Ok(password) => password, // Some(..) on first run, None if an admin already existed
        Err(e) => {
            // C2 fix: fail hard if we can't create admin — don't silently continue
            return Err(duduclaw_core::error::DuDuClawError::Gateway(format!(
                "Failed to initialize user database: {e}"
            )));
        }
    } };

    // Keep the root-only bootstrap listener alive for this gateway lifetime.
    let _migration_bootstrap = migration_bootstrap;

    // WP3 (DESIGN-installer-settings-integration-2026-08.md §4): land an
    // installer-written pending-account.json, if the graphical installer ran
    // on this machine and left one. MUST run before the first-run print
    // block below — a successful land invalidates `bootstrap_password` (the
    // one-time password `ensure_default_admin` just generated no longer
    // matches the now-claimed row), so printing has to check the
    // POST-landing claim state, not just whether this was a first run.
    if _migration_bootstrap.is_none() {
        crate::pending_account::land_pending_account(&user_db, &home_dir);
    }

    // Stage 2 (design doc §5 plan (b)): land an installer-written
    // pending-network.json the same way — the live installer only
    // COLLECTS Wi-Fi SSID/passphrase (it never scans/connects live, no
    // gateway payload ships in the live image), so the TARGET system's own
    // gateway is what actually joins the network, on its own first boot.
    // Runs in the background (bounded retries — Wi-Fi hardware/iwd may not
    // be ready this early) and never blocks startup; independent of the
    // account landing above, so ordering between the two doesn't matter.
    crate::pending_network::spawn_pending_network_landing(home_dir.clone());

    if bootstrap_password.is_some() && user_db.is_unclaimed_default_admin() {
        // First-run bootstrap, and still unclaimed after the landing attempt
        // above (no installer pending file existed, or landing it failed —
        // in both cases the original first-run guidance still applies). The
        // dashboard's first-open screen lets a LOOPBACK operator SET the
        // admin password directly (the `/api/first-run/claim` flow), so on
        // a localhost bind the generated one-time password is a stale
        // second path — printing it just confuses the setup. Only a
        // non-loopback bind (where the loopback-only claim endpoint is
        // unreachable from the operator's browser) still needs the printed
        // value to get in at all.
        let loopback_only = matches!(config.bind.as_str(), "127.0.0.1" | "::1" | "localhost");
        if loopback_only {
            println!(
                "\n  🔑 First-run setup: open the dashboard and set the owner email and password there."
            );
            println!();
        } else {
            println!("\n  🔑 First-run admin — log in with this, you'll be asked to change it:");
            println!(
                "     Email:    {}",
                duduclaw_auth::db::BOOTSTRAP_PLACEHOLDER_EMAIL
            );
            println!(
                "     Password: {}",
                bootstrap_password.as_deref().unwrap_or_default()
            );
            println!();
        }
    }
    // RM-135 (M3): the daemon never generates, prints or logs a first
    // administrator setup code (stdout ends up in journald / `docker logs`).
    // While the first-administrator window is open, one informational line
    // without any code tells the operator to run the host command, which
    // prints the code only to an interactive terminal.
    if _migration_bootstrap.is_none() {
        match user_db.mfa_bootstrap_pending() {
            Ok(true) => info!(
                "First administrator two-factor setup is waiting: run `duduclaw ops users mfa-setup-code` on this host \
                 (Docker: inside the container, e.g. `docker exec -it <container> duduclaw ops users mfa-setup-code`) \
                 and enter the code on the dashboard"
            ),
            Ok(false) => {}
            Err(error) => warn!(%error, "first administrator two-factor setup state unreadable; setup refused"),
        }
    }
    crate::skill_lifecycle::curator::restore_on_startup(&home_dir).await;
    // Imported skill policy decisions belong only to the live lock holder.
    {
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if !duduclaw_core::gateway_instance::held(&home) { continue; }
                match duduclaw_core::private_sqlite::approval_store_status(&home).exists() {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => { warn!(%error, "skill policy approval store unavailable"); continue; }
                }
                if let Ok(broker) = crate::approval::ApprovalBroker::open(&home) {
                    crate::skill_trust::run_once(&home, &broker).await;
                }
            }
        });
    }

    // RM-136 (M5): deliver `users.mfa_reset` audit rows a previous process
    // committed but did not deliver (held rows included). Only the gateway
    // lock holder drains.
    if duduclaw_core::gateway_instance::held(&home_dir) {
        crate::company_timezone_init::run_once(&home_dir);
        crate::handlers::drain_reset_audit_outbox(&home_dir, &user_db, true);
    }
    let auth_policy = crate::auth_config::load_from_home(&home_dir);
    let jwt_config = Arc::new(
        JwtConfig::load_or_generate(&home_dir)
            .map_err(|e| {
                duduclaw_core::error::DuDuClawError::Gateway(format!(
                    "Failed to initialize JWT: {e}"
                ))
            })?
            .with_access_ttl_secs(auth_policy.access_ttl_secs()),
    );
    info!("User authentication system initialized");

    // Initialize session manager
    let session_db_path = home_dir.join("sessions.db");
    let session_manager = Arc::new(
        crate::session::SessionManager::new(&session_db_path).map_err(|e| {
            duduclaw_core::error::DuDuClawError::Gateway(format!(
                "Failed to initialize session manager: {e}"
            ))
        })?,
    );

    // Recheck bindings on every read; this pass also removes idle revoked links.
    {
        let sm = session_manager.clone();
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if crate::member_thread::sweep(&home, &sm).await.is_err() {
                    tracing::warn!("Member thread maintenance skipped: authority or store unavailable");
                }
            }
        });
    }

    // Native archives and idle call plaintext: startup, then every hour.
    crate::native_sessions::sweep::spawn(home_dir.clone());

    // Periodic conversation retention (every 6 hours). RM-173: the admin
    // `[sessions] archive_after_days` / `purge_after_days` settings are re-read
    // on every run; an unreadable config archives with the default and never
    // purges (see `session_retention`).
    {
        let sm = session_manager.clone();
        let home = home_dir.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
            loop {
                interval.tick().await;
                let outcome = crate::session_retention::run(&home, &sm).await;
                if outcome.archived > 0 || outcome.purged > 0 {
                    info!(
                        archived = outcome.archived,
                        purged = outcome.purged,
                        "Session retention: archived inactive / purged expired conversations"
                    );
                }
            }
        });
    }

    // ── Runtime model discovery: startup probe + 12h refresh ───
    // Replaces the old hard-coded cloud model list — probes each installed
    // CLI / API for its real available models and caches to
    // runtime_models.json. Failures keep the previous cache (marked fallback).
    crate::runtime_models::spawn_periodic_refresh(home_dir.clone());

    // ── Cost telemetry: periodic cleanup + adaptive routing ────
    {
        let hd = home_dir.clone();
        let maint_user_db = user_db.clone();
        tokio::spawn(async move {
            // Wait 10 minutes before first check
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            let mut last_api_refresh_prune: Option<Instant> = None;
            loop {
                interval.tick().await;
                // Reuse this hourly maintenance timer. Only the gateway lock
                // holder sweeps fences, even when no dashboard is connected.
                let approvals_present = duduclaw_core::gateway_instance::held(&hd)
                    && match duduclaw_core::private_sqlite::approval_store_status(&hd).exists() {
                    Ok(present) => present,
                    Err(error) => { warn!(%error, "approval cancellation fence store unavailable"); false }
                };
                if approvals_present {
                    let home = hd.clone();
                    match tokio::task::spawn_blocking(move || crate::approval::ApprovalBroker::open(&home)).await {
                        Ok(Ok(broker)) => {
                            if let Err(error) = broker.sweep_cancelled_turns().await {
                                warn!(%error, "approval cancellation fence sweep failed");
                            }
                        }
                        Ok(Err(error)) => warn!(%error, "approval cancellation fence store unavailable"),
                        Err(error) => warn!(%error, "approval cancellation fence sweep worker failed"),
                    }
                }
                if duduclaw_core::gateway_instance::held(&hd) {
                    match crate::claude_runner::get_rotator_cached(&hd).await {
                        Ok(rotator) => rotator.refresh_month().await,
                        Err(error) => warn!(%error, "Account month maintenance unavailable"),
                    }
                    let home = hd.clone();
                    match tokio::task::spawn_blocking(move || crate::owner_ask::dispatch_barrier::maintenance(&home)).await {
                        Ok(Ok(())) => {},
                        Ok(Err(error)) => warn!(%error, "owner ask dispatch cleanup deferred"),
                        Err(error) => warn!(%error, "owner ask dispatch cleanup worker failed"),
                    }
                    let should_prune_api_refresh = last_api_refresh_prune
                        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(86400));
                    if should_prune_api_refresh {
                        let db = maint_user_db.clone();
                        let now = chrono::Utc::now().timestamp();
                        match tokio::task::spawn_blocking(move || db.api_refresh_prune_expired(now)).await {
                            Ok(Ok(pruned)) => {
                                last_api_refresh_prune = Some(Instant::now());
                                if pruned > 0 {
                                    info!(pruned, "Pruned expired API refresh token families");
                                }
                            }
                            Ok(Err(error)) => warn!(%error, "API refresh family prune failed"),
                            Err(error) => warn!(%error, "API refresh family prune worker failed"),
                        }
                    }
                }
                crate::cost_telemetry::adaptive_routing_check(&hd).await;
            }
        });
    }

    // ── Initialize prediction engine (Phase 1) ────────────────
    // Embedding provider: None for now (Tier 2 vocabulary_novelty fallback).
    // When BGE-small-zh is available at ~/.duduclaw/models/embedding/bge-small-zh/,
    // pass Some(Arc::new(OnnxEmbeddingProvider::load(...))) here.
    let prediction_db_path = home_dir.join("prediction.db");
    let metacognition_path = home_dir.join("metacognition.json");
    let prediction_engine = Arc::new(crate::prediction::engine::PredictionEngine::new(
        prediction_db_path,
        Some(metacognition_path.clone()),
    ));
    info!("Prediction engine initialized (embedding: none, using vocabulary_novelty fallback)");

    // ── Initialize GVU loop (Phase 2) ────────────────────────
    let gvu_db_path = home_dir.join("evolution.db");
    let gvu_encryption_key = crate::config_crypto::load_keyfile_public(&home_dir);
    let gvu_loop = Arc::new(
        crate::gvu::loop_::GvuLoop::with_encryption(&gvu_db_path, gvu_encryption_key.as_ref())
            // Evolution alerts (escalate-to-human) and FYI records
            // (「採用經驗法則」) land in the Activity Feed + evolution events
            // instead of a log line nobody reads.
            .with_alert_sink(crate::gvu::loop_::GvuAlertSink {
                home_dir: home_dir.clone(),
                prediction_engine: prediction_engine.clone(),
            }),
    );
    info!("GVU evolution loop initialized (AEE playbook path)");

    // ── WP2.5: schedule the AEE settlement sweeper (30 min ticks) ─────────
    // Closes every committed AEE round whose observation window has elapsed,
    // settling its entries accept/rollback against their own eval cases.
    // (S11: replaces the removed `ObservationFinalizer`, whose other half
    // swept legacy SOUL.md observation windows that no longer exist.)
    {
        let sweeper_home = home_dir.clone();
        tokio::spawn(crate::gvu::aee::run_settlement_sweeper(
            sweeper_home,
            std::time::Duration::from_secs(1800),
        ));
        info!("AEE settlement sweeper scheduled — 30 min interval");
    }

    // ── WP0.5: GVU stagnation detector (30 min ticks, same cadence as
    // the AEE settlement sweeper) ───────────────────────────────────────
    // Diagnostic finding (TODO-evolution-v3-2026-08.md §0): GVU can loop
    // forever without ever landing a change, and nothing surfaced that fact
    // to a human — a production agent burned 20 GVU cycles with zero
    // applies before anyone noticed, from a manual DB inspection. This
    // sweeps every agent with GVU history and raises a de-duplicated
    // Activity Feed + evolution-event alert the first time it enters a
    // stagnant state.
    {
        let monitor = Arc::new(crate::gvu::stagnation::StagnationMonitor::new(
            &gvu_db_path,
            gvu_encryption_key,
            home_dir.join("agents"),
            home_dir.clone(),
            prediction_engine.clone(),
        ));
        tokio::spawn(monitor.run(std::time::Duration::from_secs(1800)));
        info!("GVU stagnation detector scheduled — 30 min interval");
    }

    tokio::spawn(crate::employee_health::run(home_dir.clone(), handler.registry().clone()));
    // RM-134: MCP key expiry notices (7 days / 1 day before), gateway-lock holder only.
    tokio::spawn(crate::mcp_keys_lifecycle::run_expiry_notices(home_dir.clone()));

    // ── Channel-outage alerting ─────────────────────────────────────────
    // `channel_failures.jsonl` previously had no reverse notification path —
    // a channel that stayed connectable but stopped actually delivering
    // messages was only ever discoverable by an operator opening the
    // dashboard. Sweeps for the same-channel/threshold/window signal on a
    // tighter cadence than the 30-min GVU checks above: the alert window
    // itself is only 10 minutes, so a 30-min tick would routinely miss (or
    // badly delay) the very condition it exists to catch.
    {
        let monitor = Arc::new(crate::channel_alerts::ChannelAlertMonitor::new(
            home_dir.clone(),
        ));
        tokio::spawn(monitor.run(std::time::Duration::from_secs(120)));
        info!("Channel-outage alert monitor scheduled — 2 min interval");
    }

    // ── Notification governance (W2-4) ──────────────────────────────────
    // Quiet hours defer L1/L2 notifications into `notify_queue.jsonl`
    // (`crate::notify_governance`). Nothing else would ever take them out
    // again: the push that queued a notice at 23:00 has no reason to run at
    // 08:00, so the drainer is the only thing that closes the loop. Runs
    // unconditionally and costs one `exists()` per minute when no agent has
    // quiet hours configured (the default).
    {
        let drainer = Arc::new(crate::notify_governance::DeferredNotifyDrainer::new(
            home_dir.clone(),
        ));
        tokio::spawn(drainer.run(std::time::Duration::from_secs(60)));
        info!("Deferred-notification drainer scheduled — 1 min interval");
    }

    // CausalStore commits content-free source lifecycle notices atomically
    // with direct invalidation, erase, and expiry. Drain them on startup and
    // each minute; failed CCR writes remain pending for the next pass.
    tokio::spawn(crate::causal_ccr_outbox::run(
        home_dir.clone(),
        std::time::Duration::from_secs(60),
    ));
    info!("Causal CCR revocation outbox scheduled — 1 min interval");

    // Trusted local connector events share the causal source fence with the
    // CCR outbox. Retry their cross-store cascade on startup and each minute.
    tokio::spawn(crate::connector_lifecycle::run(
        home_dir.clone(),
        std::time::Duration::from_secs(60),
    ));
    info!("Trusted connector source lifecycle scheduled — 1 min interval");

    // Retained ticket bytes carry an explicit `retention_until`. Until now
    // nothing executed it on a schedule — only an operator pressing the scrub
    // endpoint, or someone happening to read an expired blob, so expired rows
    // outlived their own retention promise. Hourly is enough for a deadline
    // expressed in days; it skips entirely when `decisions.db` does not exist.
    tokio::spawn(crate::decision_store::run_ticket_retention_sweeper(
        home_dir.clone(),
        std::time::Duration::from_secs(3_600),
    ));
    info!("Decision ticket-source retention sweeper scheduled — 1 h interval");

    // X1 方案 1: the task board as the decision twin's first REAL data source.
    // Self-gating twice over — `[decision] task_board_shadow` (default false)
    // and the `[decision] enabled` kill switch — so a deployment that never
    // opts in pays one `config.toml` read per tick and writes nothing. A
    // failed period is audited and dropped; it never touches the gateway.
    tokio::spawn(crate::decision_task_board_shadow::run(
        home_dir.clone(),
        std::time::Duration::from_secs(600),
    ));
    info!(
        "Decision task-board shadow scheduled — 10 min tick (off unless [decision] task_board_shadow = true)"
    );

    // ── Human-takeover handback sweeper (W3-1, pattern D10) ─────────────
    // The pause itself expires at read time — every consumer compares `until`
    // against now — so this task exists purely to tell the conversation the
    // AI is back. Costs one `exists()` per minute when nobody has taken
    // anything over (the overwhelmingly common case).
    {
        let sweeper = crate::takeover::TakeoverSweeper::new(home_dir.clone());
        tokio::spawn(sweeper.run(std::time::Duration::from_secs(60)));
        info!("Human-takeover handback sweeper scheduled — 1 min interval");
    }

    // Daily digest (C8). Self-gating: the scheduler reads
    // `config.toml [notify] daily_digest` on every tick and returns
    // immediately when it is off (the default), so a deployment that never
    // opts in pays one file read per minute and sends nothing.
    {
        let digest = Arc::new(crate::notify_digest::DailyDigestScheduler::new(
            home_dir.clone(),
        ));
        tokio::spawn(digest.run(std::time::Duration::from_secs(60)));
        info!(
            "Daily-digest scheduler scheduled — 1 min interval (off unless [notify] daily_digest = true)"
        );
    }

    // P9 per-employee "while you were away" digest. Self-gating on
    // `config.toml [digest] enabled` (default off) and on holding the
    // gateway instance lock; separate from `[notify] daily_digest` above
    // (deployment-wide counts through the default employee's target).
    crate::digest::spawn(home_dir.clone());
    info!("Employee digest scheduled — 5 min interval (off unless [digest] enabled = true)");

    // Belief loop × goal contract gap 2 (design-market-belief-loop-2026-08.md
    // §3 「自主研究」): sweeps every agent every 5 minutes, self-gating on
    // per-agent `agent.toml [research] self_study` (off by default) — a
    // deployment where no agent opts in pays one `agents/` directory read
    // per tick and creates nothing.
    {
        let self_study = Arc::new(crate::self_study::SelfStudyScheduler::new(home_dir.clone()));
        tokio::spawn(self_study.run(std::time::Duration::from_secs(300)));
        info!(
            "Self-study scheduler scheduled — 5 min interval (off unless an agent sets [research] self_study = true)"
        );
    }

    // WP-G1: scheduled device backups. Self-gating: the scheduler reads
    // `config.toml [backup] schedule_enabled` on every tick and returns
    // immediately when it is off (the default) — a deployment that never
    // opts in pays one file read per tick and creates nothing. Not a cron
    // reimplementation — `interval_hours` is a single fixed cadence, so a
    // short `tokio::time::interval` tick that re-checks "is it due yet"
    // (same idiom as `notify_digest::DailyDigestScheduler`) is the whole
    // mechanism this needs.
    {
        let backup_sched = Arc::new(crate::backup_schedule::BackupScheduler::new(
            home_dir.clone(),
        ));
        tokio::spawn(backup_sched.run(std::time::Duration::from_secs(300)));
        info!(
            "Backup scheduler scheduled — 5 min tick (off unless [backup] schedule_enabled = true)"
        );
    }

    // Event broadcast channel for pushing real-time updates (e.g. channel status) to dashboard
    let _ = crate::live_events::boot_id();
    let (event_tx, _) = broadcast::channel::<String>(1024);
    handler.set_event_tx(event_tx.clone()).await;
    // B5: give `dashboard_navigate::push_dashboard_navigate` a handle to the
    // SAME sender every `/ws` connection subscribes to, so any code path in
    // the gateway process (no `Handler`/`ReplyContext` needed) can route an
    // open dashboard tab to a specific page.
    crate::dashboard_navigate::init(event_tx.clone());

    // WP0.8 (R8, 2026-08-06): the MistakeNotebook Arc is built HERE — before
    // `reply_ctx` — rather than at its historical construction site further
    // down (the `shared_gvu_ctx` block, see "P1 (2026-05-09)" below), so both
    // consumers share one instance.
    //
    // Root cause of the zero-write bug: `ReplyContext::with_mistake_notebook`
    // had literally zero call sites in the whole workspace, so
    // `ctx.mistake_notebook` was permanently `None` and every
    // `if let Some(ref nb) = ctx.mistake_notebook` write path in
    // `channel_reply.rs` was dead code. The notebook is the sole input to the
    // Reflexion loop (F2a prompt injection + F2b rule consolidation), so a
    // permanently-empty notebook silently disabled both.
    let mistake_notebook = Arc::new(crate::gvu::mistake_notebook::MistakeNotebook::new(
        &home_dir.join("evolution.db"),
    ));

    // Start channel bots if configured
    let reply_ctx = Arc::new(
        crate::channel_reply::ReplyContext::new(
            handler.registry().clone(),
            home_dir.clone(),
            session_manager.clone(),
            handler.channel_status().clone(),
            event_tx.clone(),
        )
        .with_prediction_engine(prediction_engine.clone())
        .with_gvu_loop(gvu_loop.clone())
        .with_memory_db(home_dir.join("memory.db"))
        .with_mistake_notebook(mistake_notebook.clone())
        .with_redaction_manager(handler.get_redaction_manager().await),
    );
    // Inject reply context into handler for channel hot-start/stop
    handler.set_reply_ctx(reply_ctx.clone()).await;

    // Store background task handles for graceful shutdown (BE-L4)
    let mut bg_handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    bg_handles.push(crate::owner_ask::resume::spawn(reply_ctx.clone()));

    // ── OS security line P0 (C1 producer 乙): SecurityPosture poll loop ──
    // Independent of the autopilot engine's own enable/disable gate below —
    // posture monitoring + failsafe degradation is a core safety mechanism,
    // not an opt-in automation. Reuses the SAME `reply_ctx.failsafe` every
    // channel reply's L1 gate already reads, so a Red-driven `L2Restricted`
    // on the `__global__` scope takes effect immediately, everywhere. See
    // `posture_watch.rs` module docs for the full design + known limits.
    bg_handles.push(crate::posture_watch::spawn(
        home_dir.clone(),
        reply_ctx.failsafe.clone(),
    ));

    // ── Skill synthesis auto-run scheduler (W19-P1) ───────────────────────────
    // Makes conversation→skill extraction autonomous: runs the Rollout-to-Skill
    // pipeline on an interval instead of waiting for a manual `skill_synthesis_run`
    // MCP call. Off by default — enable via `config.toml [skill_synthesis]
    // auto_run = true` (still dry-run unless `dry_run = false`). The flag is
    // re-read each poll, so it can be toggled without a gateway restart.
    bg_handles.push(crate::skill_synthesis_pipeline::scheduler::spawn(
        home_dir.clone(),
    ));
    info!(
        "Skill synthesis auto-run scheduler started (gated by config [skill_synthesis] auto_run)"
    );

    // Validate default_agent before wiring channels — a dangling default_agent
    // is the root cause of channel "identity mixing" (wrong agent answers).
    crate::channel_reply::validate_default_agent(&home_dir, handler.registry()).await;

    // Start channel bots — per-agent where supported.
    //
    // Every starter below is awaited directly on the boot path, and several
    // make a network round-trip (getMe / token fetch). All their HTTP clients
    // carry a ≤35s request timeout, so the worst case is a bounded delay —
    // but a hang here silently delays EVERYTHING after it (heartbeat, cron,
    // tick sources). The per-stage `info!` markers make any such stall
    // visible in the log instead of reconstructing it from absence
    // (2026-08 LWM incident: the boot position could not be located because
    // no stage markers existed and the pro binary logged nothing at all).
    info!("boot: channel startup begin (telegram → slack → discord → webhooks)");
    for (label, h) in crate::telegram::start_telegram_bots(&home_dir, reply_ctx.clone()).await {
        handler.register_channel_handle(&label, h).await;
    }
    for (label, h) in crate::slack::start_slack_bots(&home_dir, reply_ctx.clone()).await {
        handler.register_channel_handle(&label, h).await;
    }
    for (label, h) in crate::discord::start_discord_bots(&home_dir, reply_ctx.clone()).await {
        handler.register_channel_handle(&label, h).await;
    }
    // Webhook channels (LINE, WhatsApp, Feishu, Google Chat, Teams, WeCom,
    // DingTalk) — global only for now. Per-agent webhook routing requires
    // multi-path routers (TODO-per-agent-channels.md)
    tokio::spawn(crate::session::routed_takeover::sweep(reply_ctx.clone()));
    let line_router = crate::line::start_line_bot(&home_dir, reply_ctx.clone()).await;
    // WP-E2: box-side relay client — no-ops unless `[relay] enabled` resolves
    // true (default off; default on under DUDUCLAW_APPLIANCE=1). When active,
    // it feeds LINE webhooks received via `duduclaw-relay` into the exact
    // same verify+dispatch path `line_router` above mounts for direct HTTP.
    crate::relay_client::spawn_relay_client(&home_dir, reply_ctx.clone());
    // Webhook channels: fill the always-mounted slots for the channels that
    // are configured now; `channels.add` fills the rest later (hot start).
    // Await bounded placeholder recovery before shared/own HTTP or Pub/Sub ingress.
    crate::googlechat_recovery::startup(&home_dir).await;
    if let Some(task) = crate::googlechat_recovery::spawn(home_dir.clone()) {
        handler.register_channel_handle("googlechat-placeholder-recovery", task).await;
    }
    let webhook_slots = crate::webhook_slots::global();
    for (channel, _) in crate::webhook_slots::WEBHOOK_CHANNELS {
        let r = crate::webhook_slots::start_webhook(channel, &home_dir, reply_ctx.clone()).await;
        webhook_slots.set(channel, r);
    }
    // AI employees' own Google Chat apps: one always-mounted path per
    // employee id, verified per request against that employee's app
    // (crate::googlechat_agents); credentials are checked in the background.
    let googlechat_agents_router = crate::googlechat_agents::router(reply_ctx.clone());
    crate::googlechat_agents::spawn_boot_probes(reply_ctx.clone());
    crate::googlechat_pubsub::spawn(reply_ctx.clone());
    // Odoo website Live Chat: the bot answers as an Odoo operator. Always
    // spawned; it idles until `[odoo_livechat] enabled = true`, so the
    // dashboard can switch it on without a restart (crate::odoo_livechat).
    bg_handles.push(crate::odoo_livechat::spawn(&home_dir, reply_ctx.clone()));
    let webchat_ctx = reply_ctx.clone();
    info!("boot: channel startup done — starting schedulers");

    crate::run_identity::install_background_issuer()
        .map_err(duduclaw_core::error::DuDuClawError::Security)?;

    // Start unified heartbeat scheduler (per-agent: evolution + cron + monitoring)
    // Replaces the old start_evolution_timers — each agent's HeartbeatConfig
    // now drives meso/macro reflections at its own interval or cron schedule.
    //
    // BUG-3 fix: wire a SilenceBreakerEvent channel so silence detection in
    // the scheduler turns into a real `silence_breaker` evolution event in
    // prediction.db (gated by a 4h per-agent cool-down).
    let (silence_tx, silence_rx) =
        tokio::sync::mpsc::unbounded_channel::<duduclaw_agent::SilenceBreakerEvent>();
    // The proactive check runs the agent's CLI on the host; for a
    // sandbox-enabled employee that is reported, never silent.
    let proactive_notice: duduclaw_agent::HostRunNotice = std::sync::Arc::new(
        |home: &std::path::Path, agent_id: &str, sandbox_enabled: bool| {
            crate::task_sandbox::note_not_applied(
                home,
                agent_id,
                sandbox_enabled,
                crate::task_sandbox::HostPath::Proactive,
                crate::task_sandbox::HostAction::RanOnHost,
            );
        },
    );
    let proactive_registry = handler.registry().clone();
    if duduclaw_agent::heartbeat::install_protected_proactive_invoker(Arc::new(
        move |home, agent, prompt, material| {
            let registry = proactive_registry.clone();
            Box::pin(async move {
                // A shared employee is not a person. Only the stored approval
                // can identify who authorized this recurring heartbeat.
                let owner = crate::isolation_background::record_owner(&home, "heartbeat", &agent);
                let principal = owner.clone();
                crate::on_behalf_of::scope_first(principal,
                    crate::explore_lane::EXPLORE.scope(true,
                    crate::isolation_background::scope_record(&home, "heartbeat", &agent, &agent,
                        owner.as_deref(), &material,
                        crate::autonomous_runtime::scope(&home, &agent, &[],
                        crate::process_group::with_class(duduclaw_core::execution_gate::ExecutionClass::Heartbeat,
                        crate::claude_runner::call_claude_for_agent_with_type(&home, &registry, &agent,
                            &prompt, crate::cost_telemetry::RequestType::Cron)))))).await
            })
        },
    )).is_err() {
        tracing::error!("受保護排程的執行介面無法註冊，相關工作維持暫停。");
    }
    let heartbeat = duduclaw_agent::heartbeat::start_heartbeat_scheduler_with(
        home_dir.clone(),
        handler.registry().clone(),
        Some(silence_tx),
        Some(proactive_notice),
        Some(Arc::new(|home, dir, agent| Box::pin(async move {
            crate::entry_gate::check_task_assignee(&home, &agent)
                .map_err(|refusal| crate::entry_gate::background_refusal(&refusal))?;
            crate::budget::gate_before_spawn(&home, Some(&dir), &agent, "heartbeat_proactive")
                .await.map_err(|e| e.to_string())
        }))),
    );
    handler.set_heartbeat(heartbeat).await;
    info!("Heartbeat scheduler started (per-agent evolution + monitoring)");

    // ── Night Engine (N1–N4 idle-time compute suite) ──
    // Runs its own idle-aware loop over the same agent registry: for each agent
    // with `[night_engine] enabled = true` that has been idle past its
    // threshold, fire a budget-bounded night pass (N3 schema induction + N4
    // recurrence-gated consolidation are live/deterministic; N1/N2 sleep-time +
    // prefetch call a real model via `night_llm::RotatedNightLlm` when the
    // global `config.toml [night] llm_enabled = true` — otherwise the
    // scheduler passes `None` and N1/N2 no-op exactly as before). Safe to
    // always spawn — disabled by default per agent.
    let _night_engine = crate::night_engine::spawn_night_engine(
        home_dir.clone(),
        handler.registry().clone(),
        300, // check every 5 minutes
    );
    info!("Night Engine scheduler started (idle-time N1–N4, disabled per-agent by default)");

    // ── Agent Mail (P2-d) ──
    // Inbound polling + the outbound confirmation settler. Always spawned, but
    // every pass is a no-op until `config.toml [mail] enabled = true`, so an
    // install that never configures a mailbox is byte-identical to before.
    // The config is re-read each tick, so switching it on needs no restart.
    let _mail_worker =
        crate::mail_worker::start_mail_worker(home_dir.clone(), handler.registry().clone());
    info!("Agent Mail worker started (no-op until [mail] enabled = true)");

    // ── Playbook stale/capacity sweep (WP1.2 G5) ──
    // Gateway-owned periodic loop, NOT hooked into
    // `duduclaw_agent::HeartbeatScheduler::run`'s tick body as the design doc
    // originally suggested: `duduclaw-agent` does not depend on
    // `duduclaw-gateway` (it's the reverse), so calling into
    // `crate::playbook` from that crate would introduce a dependency cycle.
    // This follows the exact same shape as `night_engine::spawn_night_engine`
    // just above — scan the shared registry on an interval, throttled
    // per-agent to 24h in-process. `run_decay`'s SQL excludes the semantic
    // layer, so playbook entries (semantic-layer rows) are never swept by it —
    // this loop is their only stale/capacity lifecycle driver.
    crate::playbook::spawn_playbook_sweep_loop(
        home_dir.clone(),
        handler.registry().clone(),
        3600, // check hourly; per-agent work only actually runs every 24h
    );
    info!("Playbook sweep loop started (stale/capacity lifecycle, G5)");

    // P1 (2026-05-09): build the GvuTriggerCtx once and share it across the
    // silence-event consumer and the dispatcher so both code paths fire GVU
    // through the same plumbing (loop / notebook / home dir). Constructed
    // before the silence consumer spawn — see #3.3 in
    // commercial/docs/plans/TODO-runtime-health-fixes-202605.md for context.
    // WP0.8: `notebook` reuses the same Arc handed to `reply_ctx` above —
    // one notebook instance for the channel-reply write path and the
    // GVU-trigger read path.
    let shared_gvu_ctx = Arc::new(crate::prediction::subagent_prediction::GvuTriggerCtx {
        gvu_loop: gvu_loop.clone(),
        notebook: Some(mistake_notebook.clone()),
        home_dir: home_dir.clone(),
    });

    // Consume SilenceBreakerEvent → forced reflection event → optional GVU
    {
        let cooldown =
            Arc::new(crate::prediction::forced_reflection::SilenceBreakerCooldown::default_4h());
        crate::prediction::forced_reflection::spawn_silence_event_consumer(
            silence_rx,
            prediction_engine.clone(),
            cooldown,
            Some(shared_gvu_ctx.clone()),
        );
    }

    // ── Memory decay: archive old entries daily ───────────────
    // Archives entries older than 30 days (low-importance) and permanently
    // deletes archived entries older than 90 days.
    {
        let hd = home_dir.clone();
        tokio::spawn(async move {
            // Wait 5 minutes after startup before first run
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(24 * 3600));
            let policy = duduclaw_memory::decay::MemoryDecayPolicy {
                archive_after_days: 30,
                delete_after_days: 90,
                ..duduclaw_memory::decay::MemoryDecayPolicy::default()
            };
            loop {
                interval.tick().await;
                let db_path = hd.join("memory.db");
                let home_for_decay = hd.clone();
                let p = policy.clone();
                tokio::task::spawn_blocking(move || {
                    // H4: build through `memory_factory` so `[memory]
                    // novelty_gate` is honored on this path too (it used to
                    // call `SqliteMemoryEngine::new` directly, leaving the
                    // engine with no embedder).
                    let engine =
                        match crate::memory_factory::build_memory_engine(&db_path, &home_for_decay)
                        {
                            Ok(e) => e,
                            Err(e) => {
                                tracing::warn!("Memory decay: failed to open memory.db: {e}");
                                return;
                            }
                        };
                    let rt = tokio::runtime::Handle::current();
                    rt.block_on(duduclaw_memory::decay::run_decay(&engine, &p));
                });
                // L1: quarantined rows whose review card is no longer pending
                // (expired / decided without effect / never filed) are closed
                // out as rejected instead of staying quarantined forever.
                // Fails closed: unreadable approvals ⇒ nothing swept.
                match crate::wiki_ingest::sweep_unreviewed_quarantine(&hd, &hd.join("memory.db"))
                    .await
                {
                    Ok(n) if n > 0 => {
                        tracing::info!(closed = n, "memory: lapsed knowledge reviews closed out")
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("memory: lapsed-review sweep skipped: {e}"),
                }
            }
        });
    }

    // Start cron scheduler (reads from SQLite cron_tasks.db, fires on schedule)
    let cron_store = Arc::new(crate::cron_store::CronStore::open(&home_dir).map_err(|e| {
        duduclaw_core::error::DuDuClawError::Gateway(format!("Failed to open cron store: {e}"))
    })?);
    handler.set_cron_store(cron_store.clone()).await;

    // Initialize task board store (SQLite tasks.db + activity feed)
    let task_store_opt: Option<Arc<crate::task_store::TaskStore>> =
        match crate::task_store::TaskStore::open(&home_dir) {
            Ok(ts) => {
                let arc = Arc::new(ts);
                handler.set_task_store(arc.clone()).await;
                // Share the same Arc with claude_runner so system-prompt
                // task injection reuses this connection rather than
                // opening a new SQLite handle per agent invocation.
                crate::claude_runner::set_shared_task_store(arc.clone());
                info!("Task board store initialized");
                Some(arc)
            }
            Err(e) => {
                warn!("Failed to open task store: {e}");
                None
            }
        };

    // Dedicated discovery tasks share durable CAS claims and the host lease;
    // ordinary task dispatch never sees this queue.
    if let Some(discovery_store) = task_store_opt.clone() {
        let discovery_home = home_dir.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Reuse the shared task store and keep one broker; a failed open
            // is retried on the next tick, as before.
            let mut broker: Option<crate::approval::ApprovalBroker> = None;
            loop {
                tick.tick().await;
                if broker.is_none() {
                    match crate::approval::ApprovalBroker::open(&discovery_home) {
                        Ok(opened) => broker = Some(opened),
                        Err(error) => {
                            warn!(%error, "discovery task queue refused execution");
                            continue;
                        }
                    }
                }
                let Some(broker) = broker.as_ref() else { continue };
                if let Err(error) =
                    crate::discovery::service::poll_with(&discovery_home, &discovery_store, broker).await
                {
                    warn!(%error, "discovery task queue refused execution");
                }
            }
        });
    }

    // Initialize autopilot rule store (SQLite autopilot.db)
    let autopilot_store_opt: Option<Arc<crate::autopilot_store::AutopilotStore>> =
        match crate::autopilot_store::AutopilotStore::open(&home_dir) {
            Ok(ap) => {
                let arc = Arc::new(ap);
                handler.set_autopilot_store(arc.clone()).await;
                info!("Autopilot store initialized");
                // OS security line P0 (C4): seed the default (disabled)
                // security autopilot rule pack once. Never blocks boot —
                // see `security_rules_seed.rs` for the full seed contract.
                let seed_report = crate::security_rules_seed::run(&home_dir, arc.as_ref()).await;
                if !seed_report.seeded.is_empty() {
                    info!(
                        seeded = ?seed_report.seeded,
                        "G19 security rules seed: default security autopilot rules created (disabled)"
                    );
                }
                Some(arc)
            }
            Err(e) => {
                // v1.82 (M5): `autopilot.db` is opened owner-only / no-follow
                // like `approvals.db`. If that fails (symlink, not a regular
                // file, permissions) the autopilot engine does not start, so
                // no rule — gated or not — runs (fail closed).
                error!(
                    "autopilot.db could not be opened securely: {e} — the autopilot engine is NOT \
                     started and no autopilot rule (including approval-gated actions) will run \
                     until this is fixed"
                );
                None
            }
        };

    // WebChat schedules and reminders released in v1.81 predate gateway
    // origin proofs. Mint theirs once, through the same live WebChat checks a
    // turn uses, before either scheduler can fire: awaited here, ahead of the
    // cron scheduler below and the reminder scheduler further down. Only the
    // gateway-lock holder does any work; the cron store above already added
    // the proof column.
    crate::recipient_guard::origin::startup_backfill(&home_dir).await;

    let (cron_handle, cron_scheduler) = crate::cron_scheduler::start_cron_scheduler(
        home_dir.clone(),
        cron_store.clone(),
        handler.registry().clone(),
        reply_ctx.clone(),
    );
    handler.set_cron_scheduler(cron_scheduler).await;
    bg_handles.push(cron_handle);
    info!("Cron scheduler started (SQLite-backed with hot reload)");

    // Account health probe — periodically tests unhealthy CLI accounts and restores
    // them by priority when they recover (e.g. rate-limit cooldown expired).
    {
        let probe_interval = std::fs::read_to_string(home_dir.join("config.toml"))
            .ok()
            .and_then(|s| s.parse::<toml::Table>().ok())
            .and_then(|t| {
                t.get("rotation")?
                    .as_table()?
                    .get("health_check_interval_seconds")?
                    .as_integer()
            })
            .unwrap_or(60) as u64;
        crate::claude_runner::spawn_health_probe(home_dir.clone(), probe_interval);
        info!(
            interval_secs = probe_interval,
            "Account health probe started"
        );
    }

    // Ensure every agent has a `.mcp.json` with the duduclaw MCP server entry.
    //
    // Claude CLI in `-p --dangerously-skip-permissions` mode does NOT read
    // global `~/.claude/settings.json` MCP servers — it only reads project-level
    // `.mcp.json` from the working directory. So per-agent `.mcp.json` is required.
    //
    // `ensure_duduclaw_absolute_path()` handles 3 cases:
    // 1. No `.mcp.json` → creates one with the resolved duduclaw binary
    // 2. Relative command → resolves to absolute path
    // 3. Non-existent binary (e.g., stale `duduclaw-pro`) → fixes it
    {
        let agents_dir = home_dir.join("agents");
        // Backup and seal legacy third-party env before any config repair.
        let migrated = duduclaw_agent::mcp_secret_migration::migrate_all(&home_dir);
        if migrated.migrated > 0 {
            info!(count = migrated.migrated, "Moved third-party MCP env into encrypted employee stores");
        }
        let fixed = if migrated.scan_complete {
            duduclaw_agent::mcp_template::ensure_mcp_absolute_paths_all_except(&agents_dir, &migrated.failed)
        } else {
            // No second sweep may rewrite a config the migration could not inspect.
            0
        };
        if fixed > 0 {
            info!(
                count = fixed,
                "Fixed/created .mcp.json for agent MCP server discovery"
            );
        }
        // Third-party MCP servers (Codex, Grok): per-spawn
        // upstream-env files and directories a stopped gateway may have left
        // behind (they hold credentials).
        let swept = crate::runtime::third_party_mcp::env_files::sweep_stale_env_files(&home_dir);
        if swept > 0 {
            info!(count = swept, "Removed stale MCP proxy env files");
        }
        // H1: per-call Codex homes (`<home>/run/codex/call-*`, `utility-*`)
        // a crashed gateway left behind hold full system prompts.
        let swept = crate::runtime::codex::owned_home::sweep_stale(&home_dir);
        if swept > 0 {
            info!(count = swept, "Removed stale Codex call directories");
        }
    }

    // Initialize SQLite message queue (Phase 3 Hybrid TaskPipeline)
    let message_queue = match crate::message_queue::MessageQueue::open(&home_dir) {
        Ok(mq) => {
            info!("SQLite message queue initialized");
            Some(std::sync::Arc::new(mq))
        }
        Err(e) => {
            warn!("Failed to open SQLite message queue: {e} — falling back to JSONL only");
            None
        }
    };

    // Start agent dispatcher (consumes bus_queue.jsonl + SQLite queue, spawns sub-agents).
    // Clone the Arc so AutopilotEngine can share the same MessageQueue (delegate action).
    let mq_for_autopilot = message_queue.clone();
    // Clone for the P1 goal loop driver (spawned below alongside the dispatch
    // engine); `message_queue` itself is moved into the dispatcher.
    let mq_for_goal_loop = message_queue.clone();
    // Inject the queue into the handler so `system.update_config` can rebuild the
    // goal-loop driver on a hot config reload (iteration_cap_simple / policy).
    if let Some(mq) = mq_for_goal_loop.clone() {
        handler.set_message_queue(mq).await;
    }
    // P1 fix (2026-05-09): reuse the shared GvuTriggerCtx built earlier so
    // dispatcher + silence consumer share the same GvuLoop / MistakeNotebook
    // — keeps post-GVU bookkeeping consistent across the two trigger paths.
    bg_handles.push(crate::dispatcher::start_agent_dispatcher_with_crypto(
        home_dir.clone(),
        handler.registry().clone(),
        None,
        message_queue,
        Some(prediction_engine.clone()),
        Some(shared_gvu_ctx.clone()),
    ));
    info!(
        "Agent dispatcher started ({} background tasks)",
        bg_handles.len()
    );

    // ── Autopilot trigger engine (Multica-inspired event-driven automation) ──
    // Subscribes to a typed broadcast bus. Events come from:
    //   1) WebSocket handlers (in-process, via `set_autopilot_event_tx`)
    //   2) MCP subprocess (out-of-process) through the SQLite event bus
    //      at `events.db` — replaces the legacy `events.jsonl` file bus.
    //   3) G4: Odoo ERP changes (poller + `/webhook/odoo`), see below.
    // The Odoo webhook route is mounted with the rest of the router far below,
    // long after `ap_tx` has gone out of scope, so the sender is lifted out
    // here. `None` ⇒ no autopilot bus at all (no task/autopilot store), and
    // the route is simply not mounted — an ERP event with nowhere to go.
    let mut odoo_event_tx: Option<
        tokio::sync::broadcast::Sender<crate::autopilot_engine::AutopilotEvent>,
    > = None;
    if let (Some(ap_store), Some(ts)) = (autopilot_store_opt, task_store_opt.clone()) {
        // Capacity 8192: covers a burst of ~4000 events/hr without
        // dropping under a slow DB. Beyond this, `RecvError::Lagged`
        // surfaces in both the error log and the Activity Feed so the
        // drop isn't silent.
        let (ap_tx, ap_rx) =
            tokio::sync::broadcast::channel::<crate::autopilot_engine::AutopilotEvent>(8192);
        // v1.82 (M1): only the process holding the gateway lock runs the
        // autopilot trigger side (events.db → bus, CEP matcher, engine).
        let trigger_plan = crate::autopilot_engine::trigger_runtime_plan(&home_dir);
        if !trigger_plan.engine {
            error!(
                "another gateway holds this data directory: the autopilot events.db bridge, sequence \
                 matcher and trigger engine do not run in this process (no rule fires here)"
            );
        }
        handler.set_autopilot_event_tx(ap_tx.clone()).await;
        // OS security line P0 (C1 producer 甲): give every gateway call site
        // (many have no `&self` on `MethodHandler`/`ReplyContext` to thread a
        // sender through) a process-global way to mirror a security audit
        // event onto this SAME bus. See `security_autopilot.rs` module docs.
        crate::security_autopilot::set_security_event_tx(ap_tx.clone());

        // ── OS-native per-edition quota (P4-3) ──────────────────────────────
        // Resolve, ONCE, which os_native agents may run OS-native features
        // under the edition quota (Personal = 1 seat). This single decision is
        // shared by all three init paths below so they agree on exactly which
        // agents are live (fail-closed consistency with the write-time gate —
        // both consult `license_runtime::os_native_agent_quota`). Over-quota
        // agents are warn-logged in the resolver and audited here.
        let os_native_quota =
            crate::license_runtime::os_native_agent_quota(handler.resolve_edition_profile().await);
        let os_allowed = crate::os_events::resolve_os_native_allowed(
            handler.registry().as_ref(),
            os_native_quota,
        )
        .await;
        for skipped in &os_allowed.skipped {
            crate::security_autopilot::audit_and_emit(
                &home_dir,
                &duduclaw_security::audit::AuditEvent::new(
                    "os_native_quota_skipped",
                    skipped,
                    duduclaw_security::audit::Severity::Warning,
                    serde_json::json!({
                        "quota": os_native_quota,
                        "reason": "os_native quota exceeded at startup; agent skipped",
                    }),
                ),
            );
        }
        let os_allowed_set = os_allowed.allowed;

        // ── OS-native Phase 1: filesystem watchers → autopilot bus ──────────
        // Populate the shared OsWatcherRegistry (held in the handler so
        // `agents.update` can hot stop/start a single agent's watcher) with one
        // watcher per quota-allowed `os_native` agent that declares `[os_watch]
        // paths`, then spawn the periodic stats writer for the
        // `os_watch_status` MCP tool. No-op when no agent opts in.
        let os_registry = handler.os_watchers();
        crate::os_events::init_os_watchers(
            os_registry.clone(),
            handler.registry().clone(),
            ap_tx.clone(),
            &os_allowed_set,
        )
        .await;
        bg_handles.push(crate::os_events::spawn_stats_writer(os_registry));

        // ── OS-native P2-4: frontmost app/window polling → autopilot bus ────
        // One low-frequency poll task per quota-allowed agent with `[os_watch]
        // frontmost_poll_secs > 0` (opt-in). Held in the handler's
        // OsFrontmostRegistry so `os.settings.update` can hot stop/start it
        // (P4-3). No-op when no agent opts in.
        crate::os_frontmost::init_frontmost_polling(
            handler.os_frontmost(),
            handler.registry().clone(),
            ap_tx.clone(),
            &os_allowed_set,
        )
        .await;

        // ── OS-native P4-4: digital-footprint memory distillation ───────────
        // Aggregates os_file/os_frontmost into per-agent daily stats and
        // distills them into temporal memory once a UTC day boundary is
        // crossed. Opt-in via `[os_watch] footprint = true`, additionally
        // layered on top of `os_native` + quota (deny-by-default at the write
        // AND the aggregation layer). The tracker is held in the handler so
        // `os.settings.update` can hot enable/disable an agent (P4-3); its two
        // background tasks are always armed for a later hot opt-in.
        bg_handles.extend(
            crate::footprint_distill::init_footprint_distill(
                handler.footprint_tracker(),
                handler.registry().clone(),
                ap_tx.clone(),
                &os_allowed_set,
            )
            .await,
        );

        // Poll SQLite event bus for events appended by MCP subprocesses.
        // Captured as `events_bus` (not dropped after this block) so the
        // P4-1 wiring below — the persistence bridge and the rule-induction
        // tick — can reuse the SAME `Arc<EventBusStore>` handle rather than
        // opening a second SQLite connection to the same file.
        let events_bus: Option<Arc<crate::events_store::EventBusStore>> =
            match crate::events_store::EventBusStore::open(&home_dir) {
                Ok(bus) => {
                    let bus = Arc::new(bus);
                    // WP6: the same tail also bridges channel-action feedback
                    // (`cron.changed` / `memory.changed` / `skill.changed`) to
                    // the dashboard WebSocket, so a routine created from
                    // Telegram appears on RoutinesPage without a reload.
                    // v1.82 (M1): a non-holder tails it for the dashboard
                    // bridge only — never onto the autopilot bus.
                    let (drive_ready_tx, drive_ready_rx) = tokio::sync::oneshot::channel();
                    bg_handles.push(crate::autopilot_engine::spawn_events_db_poll_ready(
                        bus.clone(),
                        trigger_plan.events_db_to_autopilot.then(|| ap_tx.clone()),
                        Some(event_tx.clone()),
                        Some(drive_ready_tx),
                    ));
                    info!("Event bus (events.db) poll task started");
                    if trigger_plan.events_db_to_autopilot {
                        bg_handles.push(crate::drive_watch::poll::spawn_poll_loop(home_dir.clone(), drive_ready_rx));
                    }
                    Some(bus)
                }
                Err(e) => {
                    warn!(
                        "events.db open failed: {e} — MCP-originated events will not reach Autopilot"
                    );
                    None
                }
            };

        // ── P4-1: persist os_file/os_frontmost onto events.db ───────────────
        // Subscribes to the SAME broadcast the watchers/frontmost-poller above
        // feed. See `os_events::spawn_os_event_persistence` doc for why a
        // subscriber bridge (rather than a direct write in either forwarder)
        // and why its `source` marker is what keeps `spawn_events_db_poll`
        // above from re-dispatching the same event a second time. No-op
        // (nothing to persist to) when `events.db` failed to open.
        if let Some(bus) = events_bus.clone() {
            bg_handles.push(crate::os_events::spawn_os_event_persistence(
                bus,
                ap_tx.subscribe(),
            ));
        }

        // ── P4-1: PBD rule induction (30-minute tick) ───────────────────────
        // Closes the `rule_induction.rs` "known integration gap": now that
        // os_file/os_frontmost perception history lands in `events.db` (just
        // above), `RuleInductor` has rows to scan. Gated by its own
        // `config.toml [rule_induction] enabled` (default off — deny-safe;
        // see `RuleInductionConfig::from_home`), re-checked every tick. No-op
        // when `events.db` failed to open (nothing to scan).
        // (`.clone()`d rather than moved — the resident-sensing tick sources
        // below reuse the SAME `Arc<EventBusStore>` handle for their opt-in
        // `persist_every_n` audit trail.)
        if let Some(bus) = events_bus.clone() {
            bg_handles.push(crate::rule_induction::spawn_induction_loop(
                home_dir.clone(),
                bus,
                ap_store.clone(),
            ));
        }

        // One-shot cleanup of legacy file bus. Any in-flight events
        // during the upgrade window are lost; this is a one-time cost.
        let _ = tokio::fs::remove_file(home_dir.join("events.jsonl")).await;
        let _ = tokio::fs::remove_file(home_dir.join("events.jsonl.1")).await;

        // ── OS-native P2-1/P2-2: interruptibility tracker + ProactiveGate ───
        // The tracker ingests the SAME autopilot broadcast (os_frontmost /
        // os_file / agent_idle) to estimate cost-of-interruption; the gate reads
        // that score to raise its proactive threshold. Both are always
        // constructed — the gate only activates per-agent via `[proactive]
        // enabled = true` (deny-by-default), so wiring them unconditionally is
        // zero-cost for agents that never opt in.
        let interruptibility = Arc::new(crate::interruptibility::InterruptibilityTracker::new());
        bg_handles.push(interruptibility.clone().spawn(ap_tx.subscribe()));
        let proactive_gate = Arc::new(crate::proactive_gate::ProactiveGate::new(
            home_dir.clone(),
            interruptibility,
        ));

        // ── OS-native P2-3: outcome backfill + calibration loop ─────────────
        // Backfills `outcome` on due `proactive_gate.jsonl` lines and feeds the
        // False-Alarm / Missed-Need rate back into each opted-in agent's
        // base_threshold (see `proactive_feedback` module doc). Always
        // spawned — per-agent `[proactive] enabled` gates which agents it
        // calibrates, so this is zero-cost for agents that never opt in (same
        // rationale as the tracker/gate above).
        bg_handles.push(crate::proactive_feedback::spawn_feedback_loop(
            home_dir.clone(),
            session_manager.clone(),
            handler.registry().clone(),
        ));

        // ── P4-2: persona suppression rule induction ────────────────────
        // Aggregates false_alarm outcomes (the P2-3 backfill above) into
        // deterministic "when not to interrupt" persona rules. Independent
        // daily-gated loop — see `persona_induction` module doc "Cost: daily
        // tick". Same per-agent `[proactive] enabled` gate as the tracker/
        // gate/feedback loop above, so zero-cost for agents that never opt
        // in.
        bg_handles.push(crate::persona_induction::spawn_induction_loop(
            home_dir.clone(),
            handler.registry().clone(),
        ));

        // ── P3-3: lightweight CEP sequence matcher ──────────────────────
        // Subscribes to the SAME broadcast bus the engine consumes and
        // re-emits resolved `sequence` rule patterns as a synthetic
        // `AutopilotEvent::CepTrigger` onto that same bus — the engine's
        // `process_event` special-cases that variant so a resolved pattern
        // goes through the identical circuit-breaker / execute_action /
        // history tail as an ordinary single-event rule match. Purely
        // additive: rules without a `sequence` column are untouched.
        if trigger_plan.cep_matcher {
            bg_handles.push(crate::cep_matcher::CepMatcher::spawn(
                ap_store.clone(),
                ap_tx.subscribe(),
                ap_tx.clone(),
            ));
        }

        // ── Resident sensing: external data streams → autopilot bus ─────
        // One poll task per `config.toml [[tick.sources]]` entry, feeding
        // `AutopilotEvent::Tick` onto the SAME broadcast bus the engine and
        // the CEP matcher above consume, so a tick is matched by the exact
        // same deterministic rule machinery as every other event. Default
        // OFF (`[tick] enabled = false`): with no `[tick]` section
        // `active_sources()` is empty and not a single task is spawned.
        // The hub (recent-tick ring buffer) is created regardless so the
        // engine's wake-up context injection has a stable handle.
        let tick_hub = Arc::new(crate::tick_source::TickHub::new());
        // WP4: hand the dashboard/MCP handler the SAME hub the poll tasks
        // and the engine write into, so `ticks.sources`/`ticks.recent` read
        // live counters rather than a second, never-updated copy.
        handler.set_tick_hub(tick_hub.clone()).await;
        {
            // v1.68: the handler owns the source tasks so a dashboard edit
            // (`system.update_config` [tick], `tick.sources.*`) can respawn
            // them without a restart.
            let n = handler
                .install_tick_runtime(ap_tx.clone(), events_bus.clone(), tick_hub.clone())
                .await;
            if n == 0 {
                info!("Resident sensing disabled (no active [tick] sources)");
            } else {
                info!(sources = n, "Resident sensing tick sources started");
            }
        }

        // ── G4: Odoo ERP changes → autopilot bus ───────────────────────
        // `duduclaw-odoo`'s `PollTracker` / `classify_event` shipped with the
        // Odoo bridge but had no caller — the dashboard wrote `poll_enabled` /
        // `poll_models` into config.toml and nothing ever read them. This is
        // the missing consumer. Default OFF (`[odoo] poll_enabled = false`):
        // with no `[odoo]` section `spawn_odoo_poller` returns `None` and not
        // a single task is spawned. The webhook half is mounted further down
        // (it self-gates the same way `miniapp` does).
        if let Some(handle) = crate::odoo_events::spawn_odoo_poller(&home_dir, ap_tx.clone()) {
            bg_handles.push(handle);
        }
        odoo_event_tx = Some(ap_tx.clone());

        // Spawn the engine loop — v1.82 (M1): only in the lock holder.
        if !trigger_plan.engine {
            drop(ap_rx);
        } else {
            let mut engine = crate::autopilot_engine::AutopilotEngine::new(
                home_dir.clone(),
                ap_store,
                ts,
                mq_for_autopilot,
                ap_rx,
            )
            .with_registry(handler.registry().clone())
            .with_proactive_gate(proactive_gate)
            .with_tick_hub(tick_hub);
            // v1.82 (security): attach the real ApprovalBroker so rules with
            // `require_approval` wait for an Admin's approval and approved
            // actions are executed (once) by the engine. Until v1.81 nothing
            // attached it and such rules ran immediately (fail open). If the
            // broker cannot open, the engine still starts but every gated rule
            // is BLOCKED (fail closed) — and says so loudly at startup.
            match crate::approval::ApprovalBroker::open(&home_dir) {
                Ok(broker) => {
                    engine = engine.with_approval_broker(Arc::new(broker));
                }
                Err(e) => error!(
                    error = %e,
                    "approvals.db open failed — autopilot rules with require_approval are BLOCKED until restart"
                ),
            }
            if engine.has_approval_broker() {
                info!("Autopilot approval gate attached (ApprovalBroker)");
            } else {
                error!("Autopilot approval gate NOT attached — gated rules will be blocked, never run");
            }
            handler.set_autopilot_breakers(engine.breaker_reader()).await;
            bg_handles.push(tokio::spawn(async move { engine.run().await }));
            info!("Autopilot trigger engine started");
        }
    } else {
        info!("Autopilot engine disabled (missing task or autopilot store)");
        // OS-native Phase 1 watchers are only started inside the block above
        // (they forward onto the same broadcast bus the autopilot engine
        // consumes), so a missing task/autopilot store silently skips them too.
        // Warn explicitly when that's masking a real os_native config, so a
        // lean "no task board" deployment doesn't look like a silent bug.
        if crate::os_events::any_os_native_agents(handler.registry()).await {
            warn!(
                "os_native agent(s) configured but autopilot store/task store is not \
                 initialized — OS filesystem watchers were NOT started. Enable the task board / \
                 autopilot store to activate [os_watch]."
            );
        }
    }

    // ── Periodic update check (every 6 hours) — broadcast to dashboard ──
    // ── G1: durable dispatch engine ──────────────────────────
    // Background loop that provides the durability guarantees the legacy
    // bus_queue.jsonl file rail lacks: zombie reclaim (crashed-worker leases) +
    // goal-mode judge acceptance. Atomic claim / dependency unlock are enforced
    // in task_store and reached via the tasks_claim MCP tool.
    // The acceptance judge runs through the utility runtime choke-point
    // (`run_utility_prompt` → account rotator for Claude), so goal-mode `review`
    // tasks are evaluated on the same rotated LLM plumbing the fork/eval judges
    // use. Zombie reclaim + dependency gating are live regardless.
    // Default ON since v1.59 (see `dispatch_engine_enabled`; explicit
    // `[dispatch] enabled = false` opts out). Lease renewal is wired
    // (LeaseRenewalGuard for in-process workers, `tasks_renew` MCP heartbeat
    // for external agents) and reclaim is conservative (expiry + one full
    // unrenewed lease window). Synchronous claim/dependency/complete via the
    // MCP task tools work regardless of this flag.
    //
    // Build + spawn lives on the handler (self-gating on `[dispatch] enabled`)
    // so startup and the `system.update_config` hot reload share one path —
    // false→true first spawn, true→false teardown, both without a restart.
    // The engine respawn also owns constructing/registering the shared
    // forward-model `Arc` (gated on `[task_forward_model] enabled`); the goal
    // loop driver respawn AFTER it picks that same `Arc` up for its predict
    // hook, so both hooks share one coherent in-memory bucket cache (see
    // `MethodHandler::forward_model`'s doc comment).
    if handler.respawn_dispatch_engine().await {
        // ── P1: autonomous goal loop driver ──────────────────
        // The DispatchEngine only reviews goal-mode completions; it does NOT
        // drive execution. The goal loop driver is the missing outer loop:
        // it dispatches todo/pending goal_mode tasks onto the existing
        // message_queue wake-up rail, re-dispatches judge-rejected tasks with
        // feedback, and owns the hard termination guards.
        handler.respawn_goal_loop_driver().await;
    } else {
        info!(
            "Dispatch engine disabled ([dispatch] enabled = false；lease 續租仍接上，MCP task 工具不受影響)"
        );
    }

    // ── H6 (WP-B, `resume_on_restart`): boot-time-only reconciliation ──
    // Runs regardless of whether the dispatch engine just (re)started above
    // — a stale in-flight goal left over from a previous process must be
    // surfaced even if this particular boot happens to have dispatch
    // disabled, so it does not silently resume the next time dispatch is
    // re-enabled. No-op unless `[goal_loop] resume_on_restart = "pause"`.
    // Called exactly once, here, at boot — never from the
    // `system.update_config` hot-reload paths (see
    // `MethodHandler::pause_inflight_goal_tasks_on_restart`'s doc comment).
    if let Ok(broker) = crate::approval::ApprovalBroker::open(&home_dir) {
        if let Err(e) = broker.invalidate_live_on_restart().await {
            warn!(error=%e,"approval live recovery failed closed");
        }
        if let Err(e) = broker.recover_operations().await {
            warn!(error=%e,"operation recovery failed");
        }
    }
    // R-M1: releasing run leases and re-queuing workflow messages is only safe
    // when no other gateway runs on this home. Without the lock this process
    // does no workflow reconciliation, dispatch or sweep at all.
    if singleton_held {
        handler.reconcile_autonomy_changes().await;
        reconcile_workflows_on_boot(&home_dir).await;
        spawn_workflow_sweep(home_dir.to_path_buf());
    } else {
        error!(
            "another gateway holds this data directory: workflow boot reconciliation, dispatch and sweep are disabled in this process (see `duduclaw doctor`)"
        );
    }
    let resumed_paused = handler.pause_inflight_goal_tasks_on_restart().await;
    if resumed_paused > 0 {
        info!(
            paused = resumed_paused,
            "resume_on_restart=pause: escalated in-flight goal tasks to needs_human at boot"
        );
    }

    // ── Maintenance Mode — Entry A: boot reassert-closed + supervisor ────
    // `DESIGN-maintenance-mode-2026-08.md` §2.4: a gateway process restart
    // force-closes any in-flight maintenance window, unconditionally (even
    // with TTL time left) — stricter than `resume_on_restart=pause` above,
    // which still offers an `auto` mode; maintenance mode has no such
    // option at all. The ledger part runs here, before the dashboard serves
    // anything. Then the maintenance supervisor starts as its own task
    // (`DESIGN-maintenance-ssh-account-2026-10.md` M9, R3): it waits for sysd
    // (every 2 s, up to 60 s), closes an orphan SSH key, runs the revoked
    // windows' close actions, and from then on every 30 s does the TTL sweep,
    // the sysd poll and the audit mirror. No feature gate and no dependency
    // on `[dispatch] enabled`: a window must expire whatever else is off.
    // Only the process holding `<home>/locks/gateway.lock` runs it: a second
    // gateway on the same home must not revoke or stop the first one's window
    // (its `WINDOW_LOCK` cannot see the other process's `opening` row).
    if duduclaw_core::gateway_instance::held(&home_dir) {
        let boot_revoked = crate::maintenance::revoke_on_boot(&home_dir).await;
        if !boot_revoked.is_empty() {
            warn!(
                "maintenance mode was open before this restart — force-closed (revoke_reason=gateway_restart)"
            );
        }
        let env = crate::maintenance::MaintEnv::system(&home_dir, Some(user_db.clone()));
        // Reserve the window writer lock before serving RPCs, even if the
        // spawned supervisor has not been polled yet. Status stays readable.
        crate::maintenance::supervisor::spawn(Arc::new(env), boot_revoked).await;
    } else {
        error!(
            "another gateway holds this data directory: the maintenance supervisor does not run in this process"
        );
    }

    // ── B5 session origin backfill ────────────────────────────────
    // Rows written before `sessions.origin_kind` existed get an origin from
    // their id once (re-runnable; rows a live turn stamped first are kept).
    if duduclaw_core::gateway_instance::held(&home_dir) {
        crate::session_origin::backfill::spawn(
            home_dir.clone(),
            session_manager.clone(),
            user_db.clone(),
        );
    }

    // ── Document knowledge base ingest worker ─────────────────────
    // One extraction child at a time; only the lock-holding gateway writes
    // `<home>/knowledge/knowledge.db` from background jobs.
    if duduclaw_core::gateway_instance::held(&home_dir) {
        crate::knowledge::worker::spawn(home_dir.clone());
        // Employees archived or deleted outside the dashboard: their own
        // collection is archived too.
        handler.kb_own_reconcile().await;
    }

    // ── D5: semi-automatic topology evolution (human-gated) ───
    // Independent of the dispatch engine: a slow background driver that mines
    // per-(agent, task_class) MAV reject / needs_human / oscillation evidence,
    // files reroute PROPOSALS (never direct changes) through the ApprovalBroker
    // as an always-human action, and auto-rolls-back approved overrides that do
    // not beat the baseline within the 24h observation window. Default OFF —
    // only runs when `[topology_evolution] enabled = true`. Build + spawn lives
    // on the handler (self-gating on `enabled`) so startup and the
    // `system.update_config` hot reload of `topology_evolution.enabled` share one
    // path (false→true first spawn, true→false teardown, both without a restart).
    handler.respawn_topology_driver().await;

    // Pro edition: auto-download + install + graceful restart (unless disabled).
    // CE edition: notify dashboard only.
    let auto_update = crate::updater::auto_update_enabled(&home_dir);
    // RM-155 (macOS; no-op elsewhere): LaunchAgent path migration, stale
    // bundle-staging cleanup, and the one-time bare → DuDuClaw Gateway.app
    // migration under launchd with auto-update enabled.
    tokio::spawn(crate::updater::macos_boot_maintenance(home_dir.clone(), auto_update));
    {
        let etx = event_tx.clone();
        let home_for_update = home_dir.clone();
        // Update channel for this deployment. An extension-supplied provider
        // takes over both the check and the install; without one, a
        // `duduclaw-pro` wrapper can still SEE new versions (the Pro build
        // follows the OSS release train) but has nothing that can install them,
        // and CE stays on the public GitHub channel exactly as before.
        let update_provider = extension.update_provider();
        let update_channel = crate::updater::update_channel_label(update_provider.is_some());
        let notify_only_channel = update_channel == "none";
        tokio::spawn(async move {
            // First check after 30 seconds (let gateway finish startup)
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            // Last version we already logged an "unconfigured channel" skip for,
            // so an unattended Pro deployment logs once per release instead of
            // every 6h forever.
            let mut skip_logged_for: Option<String> = None;
            loop {
                let check_result = match &update_provider {
                    Some(provider) => provider.check().await,
                    None => crate::updater::check_update().await,
                };
                match check_result {
                    Ok(info) if info.available => {
                        let event = WsFrame::Event {
                            event: "system.update_available".to_string(),
                            payload: serde_json::json!({
                                "available": true,
                                "current_version": info.current_version,
                                "latest_version": info.latest_version,
                                "release_notes": info.release_notes,
                                "published_at": info.published_at,
                                "install_method": info.install_method,
                                "auto_update": auto_update,
                                "update_channel": update_channel,
                            }),
                            seq: None,
                            state_version: None,
                            boot_id: None,
                        };
                        if let Ok(json) = serde_json::to_string(&event) {
                            let _ = etx.send(json);
                        }

                        if auto_update && notify_only_channel {
                            // Pro wrapper with no update provider: installing the
                            // public asset is refused by design (it would replace
                            // the wrapper with the CE binary). Say so once per
                            // version — writing an `auto_update_failed` audit
                            // record every 6h against an intentional refusal is
                            // noise that buries real failures.
                            if skip_logged_for.as_deref() != Some(info.latest_version.as_str()) {
                                info!(
                                    latest = %info.latest_version,
                                    "Pro update channel not configured — skipping auto-install"
                                );
                                skip_logged_for = Some(info.latest_version.clone());
                            }
                        } else if auto_update {
                            // Pro auto-update: download, verify, install, restart
                            info!(
                                latest = %info.latest_version,
                                "Auto-update: downloading v{}...",
                                info.latest_version,
                            );

                            // Audit log
                            crate::security_autopilot::audit_and_emit(
                                &home_for_update,
                                &duduclaw_security::audit::AuditEvent::new(
                                    "auto_update_start",
                                    "system",
                                    duduclaw_security::audit::Severity::Info,
                                    serde_json::json!({
                                        "from": info.current_version,
                                        "to": info.latest_version,
                                    }),
                                ),
                            );

                            let apply_result = match &update_provider {
                                Some(provider) => provider.apply(&info, &|_| {}).await,
                                None => {
                                    crate::updater::apply_update(
                                        &info.download_url,
                                        &info.checksum_url,
                                    )
                                    .await
                                }
                            };
                            match apply_result {
                                Ok(result) if result.success => {
                                    info!("Auto-update installed v{}", info.latest_version);

                                    // Notify dashboard before restart
                                    let done_event = WsFrame::Event {
                                        event: "system.update_installed".to_string(),
                                        payload: serde_json::json!({
                                            "version": info.latest_version,
                                            "needs_restart": result.needs_restart,
                                            "message": result.message,
                                        }),
                                        seq: None,
                                        state_version: None,
                                        boot_id: None,
                                    };
                                    if let Ok(json) = serde_json::to_string(&done_event) {
                                        let _ = etx.send(json);
                                    }

                                    crate::security_autopilot::audit_and_emit(
                                        &home_for_update,
                                        &duduclaw_security::audit::AuditEvent::new(
                                            "auto_update_success",
                                            "system",
                                            duduclaw_security::audit::Severity::Info,
                                            serde_json::json!({
                                                "version": info.latest_version,
                                                "needs_restart": result.needs_restart,
                                            }),
                                        ),
                                    );

                                    if result.needs_restart {
                                        // Graceful shutdown after 3s to let WebSocket
                                        // clients receive the notification. The
                                        // restart dispatcher uses a separate launchd job
                                        // on macOS; other installs use graceful exec.
                                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                                        info!(
                                            "Auto-update: restarting for v{}",
                                            info.latest_version
                                        );
                                        crate::updater::restart_after_update().await;
                                    }
                                }
                                Ok(result) => {
                                    // apply_update returned success=false (e.g. Homebrew)
                                    warn!(
                                        msg = %crate::updater::sanitize_failure_detail(&result.message),
                                        "Auto-update skipped"
                                    );
                                }
                                Err(e) => {
                                    let sanitized = crate::updater::sanitize_failure_detail(&e);
                                    warn!(error = %sanitized, "Auto-update failed — will retry next cycle");
                                    let failed_event = WsFrame::event(
                                        "system.update_failed", crate::updater::failure_payload(&e),
                                    );
                                    if let Ok(json) = serde_json::to_string(&failed_event) {
                                        let _ = etx.send(json);
                                    }


                                    crate::security_autopilot::audit_and_emit(
                                        &home_for_update,
                                        &duduclaw_security::audit::AuditEvent::new(
                                            "auto_update_failed",
                                            "system",
                                            duduclaw_security::audit::Severity::Warning,
                                            serde_json::json!({
                                                "target_version": info.latest_version,
                                                "error": sanitized,
                                            }),
                                        ),
                                    );
                                }
                            }
                        } else {
                            info!(
                                latest = %info.latest_version,
                                "New version available — notified dashboard clients"
                            );
                        }
                    }
                    Ok(_) => { /* up to date, no broadcast */ }
                    Err(e) => {
                        tracing::debug!(error = %e, "Periodic update check failed (will retry)");
                    }
                }
                // Check every 6 hours
                tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
            }
        });
        info!(
            auto_update,
            update_channel,
            "Periodic update checker started (every 6h, auto_update={auto_update}, channel={update_channel})",
        );
    }

    // Start reminder scheduler (time-wheel based, 10s disk polling for cross-process pickup)
    bg_handles.push(crate::reminder_scheduler::start_reminder_scheduler(
        home_dir.clone(),
        handler.registry().clone(),
        reply_ctx.clone(),
    ));
    info!("Reminder scheduler started");

    // #13 (2026-05-12): async session summarizer task.
    // Every 10 min, scan sessions that have ≥ 10 new turns since their
    // last summary (or never summarized) and run Haiku to fold the older
    // turns into a bullet summary. channel_reply reads this summary in
    // lieu of the verbatim slice, keeping the hot conversation context tight.
    bg_handles.push(crate::session_summarizer_task::spawn_summarizer(
        session_manager.clone(),
        home_dir.clone(),
        crate::session_summarizer::SummarizeParams::default(),
    ));
    info!("Session summarizer task started (10-min cadence)");

    // Session auto-titles (2026-07-29): every 10 min, give recently-active
    // sessions a short LLM title that follows the discussion (re-titled after
    // enough new turns). The WebChat conversation list prefers this over its
    // first-user-message fallback. Cost-guarded: 48h activity window + 5
    // titles/tick cap.
    bg_handles.push(crate::session_titler_task::spawn_titler(
        session_manager.clone(),
        home_dir.clone(),
        crate::session_titler_task::TitleParams::default(),
    ));
    info!("Session titler task started (10-min cadence)");

    // WP19 one-time migration (2026-08-04): backfill the bundled skills into
    // the company-wide layer for installs created before v1.51.1, where only
    // the MCP `create_agent` path seeded them — every other onboarding route
    // left the customer with a permanently blank Skills page. Marker-gated, so
    // a skill deleted on purpose afterwards stays deleted. Never blocks boot.
    {
        let report = crate::builtin_skills_seed_migration::run(&home_dir);
        if !report.seeded.is_empty() {
            info!(
                count = report.seeded.len(),
                skills = ?report.seeded,
                "WP19 built-in skills backfill applied"
            );
        }
    }

    // Only the lock-owning gateway migrates, before serving Odoo tools.
    if duduclaw_core::gateway_instance::held(&home_dir) {
        if let Err(error) = crate::odoo_access_migration::run(&home_dir).await {
            tracing::warn!(%error, "Odoo company account migration not applied");
        }
    }

    // One-time upgrade migration: keep an Odoo on an internal address working
    // (writes `[odoo] allow_private_network = true` once, with an audit event).
    // Awaited because the connector reads the switch on its first use; a
    // failure only logs.
    {
        let report = crate::odoo_private_network_migration::run(&home_dir).await;
        if let Some(e) = &report.error {
            tracing::warn!("Odoo allow_private_network migration: {e}");
        }
    }

    // I-2b provenance backfill (2026-08-15): files archived before the
    // artifacts ledger existed carry no origin, so `/files` and the task
    // 「產物」tab would show them as history-less rows forever. The pass is
    // idempotent — a file that already has a row is skipped — so it runs every
    // boot and costs one directory listing per agent after the first time.
    // Attribution is evidence-only: what `task_changes.jsonl` can place gets a
    // task id, everything else is recorded honestly as 來源不明.
    {
        let report = crate::artifacts::backfill(&home_dir);
        if report.added() > 0 {
            info!(
                scanned = report.scanned,
                attributed = report.attributed,
                unknown = report.unknown,
                "I-2b artifact provenance backfill applied"
            );
        }
    }

    // Inject user_db into handler for user management RPC methods
    handler
        .set_user_db(user_db.clone(), jwt_config.clone())
        .await;

    let otp_delivery: Arc<dyn crate::otp_delivery::OtpDeliverer> = Arc::new(
        crate::otp_delivery::ConfigOtpDeliverer::new(home_dir.clone(), reqwest::Client::new()),
    );

    let policy_home = home_dir.clone();
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            timer.tick().await;
            let home = policy_home.clone();
            let _ = tokio::task::spawn_blocking(move || crate::mfa::reload_policy(&home)).await;
        }
    });
    let state = Arc::new(AppState {
        auth: AuthManager::new(config.auth_token),
        handler: Arc::new(handler),
        tx,
        event_tx,
            prepared_events: Default::default(),
        user_db,
        jwt_config,
        otp_delivery,
        home_dir: home_dir.clone(),
    });
    if duduclaw_core::gateway_instance::held(&home_dir) {
        let schema_state = state.clone();
        tokio::spawn(async move { schema_state.handler.run_odoo_schema_background().await; });
    }
    let web_push_state = state.clone();


    // Google provisioning maintenance belongs exclusively to the lock holder.
    if crate::google_signin::onboarding::should_run(&home_dir) {
        let bg_state = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if crate::google_signin::onboarding::should_run(&bg_state.home_dir) {
                    crate::google_signin::onboarding::run_once(
                        &bg_state.handler, chrono::Utc::now().timestamp()).await;
                }
            }
        });
    }

    // M1/M60: open the shared audit index once and refresh it on a background
    // interval, so audit/reliability requests reuse one connection instead of
    // opening + full-syncing per request.
    {
        let bg_state = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tick.tick().await;
                bg_state.handler.refresh_audit_index().await;
            }
        });
    }

    // Edition live-watch: license transitions that do NOT flow through an RPC
    // (phone-home downgrade, CRL revocation, grace-period expiry) must still
    // reach open dashboards. `license.activate` broadcasts inline; this 60s
    // poll is the safety net for
    // background transitions, broadcasting only on an actual change.
    // RM-175: it also applies a `license.json` written by the CLI
    // (`duduclaw license refresh|activate`) within about a minute — a cheap
    // size/mtime check, then the usual validation — instead of waiting for
    // the daily CRL cycle.
    {
        let bg_state = state.clone();
        tokio::spawn(async move {
            let mut last = bg_state.handler.resolve_edition_profile().await;
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            tick.tick().await; // consume the immediate first tick
            loop {
                tick.tick().await;
                let reloaded = match crate::license_runtime::global() {
                    Some(runtime) => runtime.reload_from_disk_if_changed().await,
                    None => false,
                };
                let now = bg_state.handler.resolve_edition_profile().await;
                if now != last {
                    tracing::info!(
                        from = %last.as_str(),
                        to = %now.as_str(),
                        "edition changed in background — broadcasting system.status"
                    );
                    bg_state.handler.broadcast_system_status().await;
                    last = now;
                } else if reloaded {
                    // Same edition, new seats / expiry: refresh open dashboards.
                    bg_state.handler.broadcast_system_status().await;
                }
            }
        });
    }

    // RM-155: macOS folder access (TCC). The first pass runs at start-up —
    // which is exactly the restart after an update, when macOS asks again —
    // then on demand and every 10 minutes while anything is pending/denied.
    // A change refreshes open dashboards; a TCC summary change (never the
    // same state twice) is pushed to admins' linked channels.
    #[cfg(target_os = "macos")]
    {
        let bg_state = state.clone();
        let home = bg_state.home_dir.clone();
        tokio::spawn(async move {
            crate::macos_folder_access::run_watcher(home.clone(), move |report| {
                let bg_state = bg_state.clone();
                let home = home.clone();
                async move {
                    bg_state.handler.broadcast_system_status().await;
                    crate::macos_folder_access::notify_admins(&home, &report).await;
                }
            })
            .await;
        });
    }

    // WebChat endpoint — C5: now requires JWT auth (in-band) + Origin check,
    // mirroring the main /ws gate instead of being unauthenticated.
    let meeting_auth_state = state.clone();
    let extension_auth_state = state.clone();
    let knowledge_users = state.user_db.clone();
    let person_key_state = Arc::new(crate::person_key_route::PersonKeyRouteState::new(
        home_dir.clone(), state.user_db.clone(), state.handler.clone(),
    ));
    let webchat_state = Arc::new(crate::webchat::WebChatState::new(
        webchat_ctx,
        state.jwt_config.clone(),
        state.user_db.clone(),
    ));
    let ag_ui_router = crate::webchat::ag_ui::router(webchat_state.clone());
    let webchat_router = Router::new()
        .route("/ws/chat", get(crate::webchat::ws_chat_handler))
        .with_state(webchat_state);

    // ── REST API endpoints for authentication ────────────────
    let auth_router = Router::new()
        .route("/api/login", post(handle_login))
        .route("/api/login/methods", get(crate::google_signin::routes::methods))
        .route("/api/login/google/start", post(crate::google_signin::routes::start).layer(DefaultBodyLimit::max(4096)))
        .route("/api/login/google/callback", get(crate::google_signin::routes::callback))
        .route("/api/login/google/complete", post(crate::google_signin::routes::complete).layer(DefaultBodyLimit::max(4096)))
        .route("/api/invite/check", post(server_invites::check_invite))
        .route("/api/invite/redeem", post(server_invites::post_invite))
        .route("/api/otp/request", post(handle_otp_request))
        .route("/api/otp/verify", post(handle_otp_verify))
        .route("/api/mfa/verify", post(server_mfa::verify))
        .route("/api/mfa/enroll/begin", post(server_mfa::enroll_begin))
        .route("/api/mfa/enroll/confirm", post(server_mfa::enroll_confirm))
        // RM-135: first-Admin bootstrap proof (loopback claim / host setup code).
        .route("/api/mfa/enroll/bootstrap", post(server_mfa::enroll_bootstrap))
        .route("/api/mfa/email/send", post(server_mfa_email::send))
        .route("/api/mfa/email/verify", post(server_mfa_email::verify))
        .route("/api/mfa/passkey/list", post(server_mfa_passkey::list))
        .route("/api/mfa/passkey/register/begin", post(server_mfa_passkey::register_begin))
        .route("/api/mfa/passkey/register/finish", post(server_mfa_passkey::register_finish))
        .route("/api/mfa/passkey/login/begin", post(server_mfa_passkey::login_begin))
        .route("/api/mfa/passkey/login/finish", post(server_mfa_passkey::login_finish))
        .route("/api/mfa/passkey/delete", post(server_mfa_passkey::delete))
        .route("/api/channel-identity/bind", post(handle_channel_bind))
        .route("/api/channel-identity/unbind", post(handle_channel_unbind))
        .route(
            "/api/channel-identity/list",
            get(handle_channel_identity_list),
        )
        .route("/api/refresh", post(handle_refresh))
        .route("/api/logout", post(handle_logout))
        .route("/api/sessions", get(handle_sessions_list))
        .route("/api/sessions/revoke", post(handle_sessions_revoke))
        .route("/api/session/remember", post(remembered_sessions::remember))
        .route("/api/session/refresh", post(remembered_sessions::refresh))
        .route("/api/session/logout", post(remembered_sessions::logout))
        .route("/api/web-push", post(web_push::device)
            .layer::<_, std::convert::Infallible>(axum::Extension(reply_ctx.clone()))
            .layer(DefaultBodyLimit::max(4096)))
        .route("/api/session/devices", get(remembered_sessions::devices))
        .route("/api/session/revoke", post(remembered_sessions::revoke))
        .route("/api/me", get(handle_me))
        .route("/api/change-password", post(handle_change_password))
        .route("/api/brand", get(handle_public_brand))
        .route("/api/migration/setup", get(migration_bootstrap::page))
        .route("/api/migration/setup/claim", post(migration_bootstrap::claim).layer(DefaultBodyLimit::max(8192)))
        .route("/api/company", get(server_company::company))
        .route("/api/company/logo", server_company::upload_route())
        .route("/api/company/logo/{filename}", get(server_company::logo))
        .route("/api/first-run/status", get(handle_first_run_status))
        .route("/api/first-run/claim", post(handle_first_run_claim))
        // D4a: OOBE pre-auth network setup — see `first_run_network_gate`'s
        // doc for the fail-closed conditions shared by all three routes.
        // Deliberately no `/api/first-run/network/forget` — see
        // `handle_first_run_network_connect`'s doc.
        .route(
            "/api/first-run/network/status",
            get(handle_first_run_network_status),
        )
        .route(
            "/api/first-run/network/scan",
            post(handle_first_run_network_scan),
        )
        .route(
            "/api/first-run/network/connect",
            post(handle_first_run_network_connect),
        )
        .route("/api/session/local", post(handle_local_session))
        // OS lock screen: owner password check by `bootstrap_owner` flag.
        .route("/api/owner/verify", post(handle_owner_verify))
        .with_state(state.clone());

    let mut app = Router::new()
        .route("/ws", get(ws_handler))
        .route("/health", get(health_handler))
        // `/healthz` — JSON liveness probe used by the desktop Gateway picker
        // (WP-GW) to validate a manually-entered / discovered gateway and show
        // its version + name before navigating. No auth (mirrors `/health`).
        .route("/healthz", get(healthz_handler))
        .route("/metrics", get(crate::metrics::metrics_handler))
        // Dashboard file panel (WP1.4): list + download an AI staff member's
        // attachment files. Bearer-JWT gated; download also accepts the JWT as
        // a `token` query param so browser preview/download links work.
        .route("/api/files", get(handle_files_list))
        .route("/api/files/download", get(handle_files_download))
        .route("/api/chat/attachments", get(handle_chat_attachment))
        .route(
            "/api/data-exports/{id}/download",
            get(data_exports_http::download),
        )
        .route("/api/files/preview", get(handle_files_preview))
        .route("/api/ccr/dashboard", get(handle_ccr_dashboard))
        .route(
            "/api/ccr/replay",
            post(handle_ccr_replay).layer(DefaultBodyLimit::max(
                crate::ccr_replay::MAX_REPLAY_INPUT_BYTES,
            )),
        )
        .route("/api/decision/overview", get(handle_decision_overview))
        .route("/api/decision/catalog", get(handle_decision_catalog))
        .route(
            "/api/decision/import-pilot",
            post(handle_decision_import_pilot)
                .layer(DefaultBodyLimit::max(MAX_OPERATOR_IMPORT_BODY_BYTES)),
        )
        .route(
            "/api/decision/shadow-monitor",
            get(handle_decision_shadow_monitor),
        )
        .route(
            "/api/decision/engineering-validation",
            post(handle_decision_engineering_validation).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/forecast-validation",
            post(handle_decision_forecast_validation).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/model-candidate/create",
            post(handle_decision_model_candidate_create).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/model-candidate/load",
            post(handle_decision_model_candidate_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/model-candidate/compare",
            post(handle_decision_model_candidate_compare).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/model-candidate/load-run",
            post(handle_decision_model_candidate_load_run).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/model-candidate/score",
            post(handle_decision_model_candidate_score).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/model-candidate/load-score",
            post(handle_decision_model_candidate_load_score)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/outcome-fit/create",
            post(handle_decision_outcome_fit_create).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/outcome-fit/load",
            post(handle_decision_outcome_fit_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/outcome-screen/save",
            post(handle_decision_outcome_screen_save).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/outcome-screen/load",
            post(handle_decision_outcome_screen_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/outcome-screen/review/request",
            post(handle_decision_outcome_screen_review_request)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/outcome-screen/review/status",
            post(handle_decision_outcome_screen_review_status)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-policy/create",
            post(handle_decision_shadow_policy_create).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-policy/load",
            post(handle_decision_shadow_policy_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-forecast/create",
            post(handle_decision_shadow_forecast_create).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-forecast/load",
            post(handle_decision_shadow_forecast_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-score/create",
            post(handle_decision_shadow_score_create).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-score/load",
            post(handle_decision_shadow_score_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-policy/assess",
            post(handle_decision_shadow_policy_assess).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-screen/evaluate",
            post(handle_decision_shadow_screen_evaluate).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-screen/save",
            post(handle_decision_shadow_screen_save).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-screen/load",
            post(handle_decision_shadow_screen_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-screen/review/request",
            post(handle_decision_shadow_screen_review_request)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-screen/review/status",
            post(handle_decision_shadow_screen_review_status)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-forecast/create",
            post(handle_decision_shadow_sla_forecast_create)
                .layer(DefaultBodyLimit::max(MAX_SHADOW_SLA_SOURCE_BODY_BYTES)),
        )
        .route(
            "/api/decision/shadow-sla-forecast/load",
            post(handle_decision_shadow_sla_forecast_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-score/create",
            post(handle_decision_shadow_sla_score_create)
                .layer(DefaultBodyLimit::max(MAX_SHADOW_SLA_SOURCE_BODY_BYTES)),
        )
        .route(
            "/api/decision/shadow-sla-score/load",
            post(handle_decision_shadow_sla_score_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-score/load-current",
            post(handle_decision_shadow_sla_score_load_current)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-policy/assess",
            post(handle_decision_shadow_sla_policy_assess).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-screen/evaluate",
            post(handle_decision_sla_shadow_screen_evaluate)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-screen/save",
            post(handle_decision_sla_shadow_screen_save).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-screen/load",
            post(handle_decision_sla_shadow_screen_load).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-screen/review/request",
            post(handle_decision_sla_shadow_screen_review_request)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/shadow-sla-screen/review/status",
            post(handle_decision_sla_shadow_screen_review_status)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/empirical-resampling",
            post(handle_decision_empirical_resampling).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/api/decision/synthetic-pilot",
            post(handle_decision_synthetic_pilot).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/synthetic-pilot/lifecycle",
            post(handle_decision_synthetic_pilot_lifecycle).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/compare",
            post(handle_decision_compare).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/event-compare",
            post(handle_decision_event_compare).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/replay",
            post(handle_decision_replay).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/pilot-review/request",
            post(handle_decision_pilot_review_request).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/pilot-review/status",
            post(handle_decision_pilot_review_status).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/policy-sweep",
            post(handle_decision_policy_sweep).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/sensitivity",
            post(handle_decision_sensitivity).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/ticket-sources/scrub",
            post(handle_decision_ticket_sources_scrub).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/decision/task-board-export",
            post(handle_decision_task_board_export).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route(
            "/api/decision/odoo-export",
            post(handle_decision_odoo_export).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/causal/claims", get(handle_causal_claims))
        .route("/api/causal/claim", get(handle_causal_claim))
        .route("/api/causal/source", get(handle_causal_source))
        .route(
            "/api/causal/source/invalidate",
            post(handle_causal_source_invalidate).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/source/erase",
            post(handle_causal_source_erase).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/source/clear-revocation-fence",
            post(handle_causal_clear_revocation_fence).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/extract",
            post(handle_causal_extract).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/eval/extraction",
            post(handle_causal_extraction_eval).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route(
            "/api/causal/source/import-memory",
            post(handle_causal_import_memory).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/source/import-wiki",
            post(handle_causal_import_wiki).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/source/import-shared-wiki",
            post(handle_causal_import_shared_wiki).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/causal/models", get(handle_causal_models))
        .route("/api/causal/model", get(handle_causal_model))
        .route(
            "/api/causal/negative-control/protocol",
            post(handle_causal_negative_control_protocol).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/negative-control/review",
            get(handle_causal_negative_control_review_get)
                .post(handle_causal_negative_control_review)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/effect/estimate",
            post(handle_causal_effect_estimate).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/api/causal/effect", get(handle_causal_effect))
        .route("/api/causal/aliases", get(handle_causal_aliases))
        .route(
            "/api/causal/claim/review",
            post(handle_causal_claim_review).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/claim/revise",
            post(handle_causal_claim_revise).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/model/review",
            post(handle_causal_model_review).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/model/assumptions",
            get(handle_causal_assumptions)
                .post(handle_causal_assumption_review)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/alias",
            post(handle_causal_alias_set).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/causal/alias/revoke",
            post(handle_causal_alias_revoke).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/me/google/authorization-request", get(handle_google_authorization_preview)
            .post(handle_google_authorization_confirm).layer(DefaultBodyLimit::max(4096)))
        .route("/api/me/approvals/step-up", get(handle_approval_step_up_preview)
            .post(handle_approval_step_up_confirm).layer(DefaultBodyLimit::max(4096)))
        .route("/api/mcp/oauth/callback", get(handle_mcp_oauth_callback))
        .route(
            crate::google_personal::flow::CALLBACK_PATH,
            get(handle_personal_google_callback),
        )
        // Native remote MCP sign-in (remote_mcp). Unauthenticated by design
        // (a browser redirect from the authorization server); the single-use,
        // ten-minute `state` bound to the pending sign-in is the guard.
        .route(
            crate::remote_mcp::connect::CALLBACK_PATH,
            get(handle_remote_mcp_oauth_callback),
        )
        .route(crate::remote_mcp::company_connect::CALLBACK_PATH, get(handle_company_tool_oauth_callback))
        .route(
            "/api/reliability/summary",
            get(handle_reliability_summary_http),
        )
        // Voice endpoints (openhuman-parity B): STT (multipart audio → text) +
        // TTS (text → audio). Bearer-JWT gated. STT gets a raised body limit so
        // a short voice clip (≤10 MiB) is accepted; the default axum 2 MiB cap
        // would 413 most recordings.
        .route(
            "/api/stt",
            post(handle_stt).layer(DefaultBodyLimit::max(STT_MAX_UPLOAD_BYTES + 512 * 1024)),
        )
        // Expert-pack upload (dashboard 專家包 install flow). Bearer-JWT +
        // admin-role gated; 50 MiB cap (matches the safe_zip extraction cap).
        // Stages the zip under <home>/tmp/expert-uploads/ and returns the
        // server-local path for a follow-up `experts.install` RPC.
        .route(
            "/api/experts/upload",
            post(handle_expert_upload).layer(DefaultBodyLimit::max(
                crate::expert_admin::MAX_EXPERT_UPLOAD_BYTES + 512 * 1024,
            )),
        )
        // Document knowledge base: multipart upload (editor of the
        // collection) and original-file download (viewer). Bearer JWT; the
        // body cap is `[knowledge] max_source_bytes` × 20 files + 1 MiB, read
        // at boot (`knowledge::upload`).
        .route(
            "/api/knowledge/upload",
            post(handle_knowledge_upload).layer(DefaultBodyLimit::max(
                duduclaw_knowledge::limits::KnowledgeConfig::from_home(&home_dir)
                    .max_upload_body_bytes(),
            )),
        )
        .route(
            "/api/knowledge/sources/{id}/original",
            get(handle_knowledge_original),
        )
        // Task RPCs that carry files (交辦任務 page): the dashboard RPC socket
        // refuses frames over 1 MiB, so `tasks.goal_create` /
        // `tasks.skill_assign` with attachments come over HTTP and run the
        // same `MethodHandler::handle` dispatch. Bearer JWT; body cap from
        // `handlers::task_attachments`.
        .route(
            "/api/tasks/rpc",
            post(handle_task_rpc_with_files).layer(DefaultBodyLimit::max(
                crate::handlers::task_attachments::MAX_TASK_RPC_BODY_BYTES,
            )),
        )
        // WP-G1: device-migration ("汰機搬家") restore upload + the
        // dedicated scheduled-backup download route. Admin + appliance JWT
        // gated (`authorize_device_admin`, mirrors `authorize_file_access`
        // but additionally requires appliance mode — the whole `device.*`
        // surface is appliance-only). Backups never share the attachments
        // download route — see `backup_schedule.rs`'s module doc.
        .route(
            "/api/device/backup-upload",
            post(handle_device_backup_upload).layer(DefaultBodyLimit::max(
                crate::backup_restore::MAX_BACKUP_UPLOAD_BYTES + 4 * 1024 * 1024,
            )),
        )
        .route(
            "/api/device/backups/download",
            get(handle_device_backup_download),
        )
        .route("/api/tts", post(handle_tts))
        .route(
            "/api/voice/config",
            get(handle_voice_config_get).post(handle_voice_config_set),
        )
        // RM-064: read-only AI-employee work status for an external business
        // system (`ddc_status_…` bearer). Always mounted; the handler 404s
        // every request while `[external_status] enabled` is off, and answers
        // non-GET methods itself so the method set is decided in one place.
        .route(
            crate::external_status::STATUS_PATH,
            axum::routing::any(handle_external_status),
        )
        .route("/a2a", post(a2a_http::rpc))
        .route("/.well-known/agent-card.json", get(a2a_http::card))
        .route("/.well-known/agent.json", get(a2a_http::card))
        .with_state(state.clone())
        .merge(auth_router)
        .merge(webchat_router)
        .merge(ag_ui_router);

    // Wiki trust federation inbound endpoint — only mounted when the trust
    // store is initialised. Fails closed by returning 503 from a stub when
    // not initialised, so peers get a clear error instead of a 404.
    //
    // CRITICAL (review C2): the federation route lives outside auth_router
    // (peers don't have user JWTs), so it must enforce its own body size
    // limit. 1 MiB caps the JSON body well before any reasonable batch
    // bumps against MAX_FEDERATION_UPDATES_PER_PUSH (5k × ~150 bytes).
    if let Some(store) = duduclaw_memory::trust_store::global_trust_store() {
        let federation_state = crate::wiki_trust_federation::FederationServerState {
            store,
            shared_secret: {
                let raw = std::fs::read_to_string(home_dir.join("config.toml")).unwrap_or_default();
                let table: toml::Table = raw.parse().unwrap_or_default();
                crate::wiki_trust_federation::FederationConfig::from_toml(&table).shared_secret
            },
        };
        app = app.merge(
            Router::new()
                .route(
                    "/api/v1/wiki_trust/federation",
                    post(crate::wiki_trust_federation::handle_federation_push)
                        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024)),
                )
                .with_state(federation_state),
        );
    }

    // ── License control-plane (P2, distributor issuer) ─────────────
    // Always mounted; each handler self-gates on `[distributor] issuer_key_path`
    // (absent ⇒ 404) so a plain gateway exposes no behaviour. Public (no bearer)
    // — trust is proven by subscription_id + machine_fingerprint. Own state
    // (home_dir) + 64 KiB body cap, like the federation route above.
    app = app.merge(crate::license_serve::router(home_dir.clone()));

    if duduclaw_core::gateway_instance::held(&home_dir) {
        crate::meeting_transcription::spawn_google_stt_cleanup(home_dir.clone());
        match crate::meeting_jobs::Manager::open(home_dir.clone()) {
            Ok(jobs) => {
                jobs.spawn();
                match crate::meeting_uploads::Service::open(jobs.clone()) {
                    Ok(uploads) => {
                        let meeting_users=meeting_auth_state.user_db.clone();
                        app=app.merge(crate::meeting_uploads::router_with_google(uploads.clone(),Arc::new(move |headers|knowledge_caller(&meeting_auth_state,headers)),meeting_users));
                        match crate::meeting_links::router(uploads) {Ok(router)=>app=app.merge(router),Err(error)=>tracing::error!(%error,"meeting upload links unavailable")}
                    }
                    Err(error)=>tracing::error!(%error,"meeting uploads unavailable"),
                }
                app = app.merge(crate::meeting_jobs::http::router(jobs));
            }
            Err(error) => tracing::error!(%error, "meeting job service unavailable"),
        }
    }

    // ── Tool-driven computer use (internal) ───────────────────────
    // Always mounted; every request must come from a loopback peer, carry
    // the gateway-internal MCP key and a verified employee identity token
    // (`computer_use_sessions::auth`). Own state + 64 KiB body cap.
    app = app.merge(crate::computer_use_sessions::http::router(
        computer_use_sessions.clone(),
    ));
    // Separate MCP processes delegate human permission checks to this
    // host, using its verified license runtime and live opaque contexts.
    app = app.merge(crate::on_behalf_of::route::router(Arc::new(
        crate::on_behalf_of::route::RouteState::new(
            home_dir.clone(),
            Some(_license_runtime.clone()),
        ),
    )));
    app = app.merge(crate::model_tier::remote::router(home_dir.clone()));
    app = app.merge(crate::admin_ai::route::router(Arc::new(crate::admin_ai::route::RouteState::with_executor(home_dir.clone(), state.clone()))));
    // RouteState synchronously restores durable sink fences (or records a
    // fail-closed store error) before the listener below can serve any request.
    app = app.merge(crate::egress_guard::router(Arc::new(
        crate::egress_guard::RouteState::new(home_dir.clone()),
    )));
    app = app.merge(crate::credential_declaration::router(home_dir.clone()));
    app = app.merge(crate::conversation_ledger::route::router_with_reply(
        home_dir.clone(), state.handler.registry().clone(), Some(reply_ctx.clone()),
    ));
    app = app.merge(crate::owner_ask::route::router(home_dir.clone()));
    // ── Document knowledge base (internal) ────────────────────────
    // `POST /api/internal/knowledge` behind the read-only `knowledge_*` MCP
    // tools: same loopback + signed-identity authentication as the
    // computer-use route, own nonce set and rate limit, 64 KiB body cap.
    app = app.merge(crate::knowledge::route::router(Arc::new(
        crate::knowledge::route::KnowledgeRouteState::new(
            home_dir.clone(),
            Some(knowledge_users.clone()),
        ),
    )));
    // Personal MCP keys execute through the same live dashboard handler.
    app = app.merge(crate::person_key_route::router(person_key_state));
    app = app.merge(crate::odoo_identity::route::router(Arc::new(
        crate::odoo_identity::route::OdooIdentityRouteState::new(
            home_dir.clone(), knowledge_users.clone(),
        ),
    )));
    // ── Per-employee Google identity (internal, B2a) ──────────────
    // `POST /api/internal/google-token`: the MCP server's only way to a
    // delegated colleague's token. Same loopback + signed-identity
    // authentication, own nonce set and rate limit, 4 KiB body cap; the
    // delegation key is unsealed only here (the gateway-lock holder).
    app = app.merge(crate::google_identity::route::router(Arc::new(
        crate::google_identity::route::GoogleTokenRouteState::new(
            home_dir.clone(),
            Some(knowledge_users.clone()),
        ),
    )));
    app = app.merge(crate::google_identity::execute::router(Arc::new(
        crate::google_identity::execute::ExecuteState::new(home_dir.clone(), Some(knowledge_users)),
    )));
    // ── RM-247 WP1: Google onboarding state machine, Zero-Exposure client JSON
    //    import, and Personal multi-account REST JSON endpoints (Admin JWT).
    app = app.merge(crate::google_onboarding::routes::router(state.clone()));
    // ── Device operations for the `os_*` MCP tools (internal) ─────
    // The mcp-server process reaches duduclaw-sysd only through this route
    // (sysd may answer only the gateway's main process). Same loopback +
    // signed-identity authentication as the computer-use route, a closed
    // verb list, appliance only (`sysd_route`).
    app = app.merge(crate::sysd_route::router(home_dir.clone()));
    // ── Computer-use live view (P8) ───────────────────────────────
    // `/ws/computer-view?ticket=…`: one-time tickets from the
    // `computer_sessions.*` RPCs; Origin, identity and authorization are
    // re-checked on connect (`computer_use_sessions::view_ws`).
    app = app.merge(crate::computer_use_sessions::view_ws::router(
        computer_use_sessions.clone(),
    ));

    // ── Telegram Mini App (D-S1 spike) ────────────────────────────
    // Always mounted; every handler self-gates on `config.toml [miniapp]
    // enabled` (default false) and 404s while off, so a stock install exposes
    // nothing. Public by construction — the caller proves identity with
    // Telegram-signed `initData`, not a dashboard JWT, and decisions are
    // routed through the same `decision_notify::route_press` a button press
    // uses. Own state (home_dir) + its own body cap, like the routes above.
    app = app.merge(crate::miniapp::router(home_dir.clone()));

    // ── G4: Odoo ERP webhook (`POST /webhook/odoo`) ───────────────
    // Same posture as the Mini App above: mounted whenever there is an
    // autopilot bus to deliver onto, and the handler self-gates on
    // `config.toml [odoo] webhook_enabled` (default false) — 404 while off,
    // 401 on a missing/wrong shared secret, and an *empty* configured secret
    // refuses everything rather than accepting anything.
    if let Some(tx) = odoo_event_tx.clone() {
        app = app.merge(crate::odoo_events::router(home_dir.clone(), tx));
    }

    // ── MCP Events receiver (2026-10-08) ─────────────────────────
    // Always mounted; an unknown subscription id answers 404. Each
    // subscription carries its own signing secret (crate::mcp_events).
    app = app.merge(crate::mcp_events::receiver::router(home_dir.clone()));

    // ── .well-known endpoints for protocol discovery ──────────────
    app = app
        .route(
            "/.well-known/mcp-server.json",
            get(well_known_mcp_server_card),
        )
        // JWKS advertising the A2A signing public key for card verification.
        .route("/.well-known/jwks.json", get(well_known_jwks));

    // Mount LINE webhook endpoint (always — the handler reads config per request)
    app = app.merge(line_router);
    // Webhook channels are always mounted; an unconfigured channel's empty
    // slot answers 404 (crate::webhook_slots).
    app = app.merge(crate::webhook_slots::router(webhook_slots));
    app = app.merge(googlechat_agents_router);

    #[cfg(feature = "dashboard")]
    {
        let dashboard_base = crate::deep_link::configured_public_base(&home_dir).ok().flatten()
            .map(|url| url.path().trim_end_matches('/').to_owned()).unwrap_or_default();
        app = app.merge(duduclaw_dashboard::dashboard_router_at(dashboard_base));
    }

    // Validate against the completed core router before opening the listener.
    app = crate::extension::merge_routes(app, extension.as_ref(), Arc::new(move |headers, minimum_role| {
        extension_caller(&extension_auth_state, headers, minimum_role)
    })).map_err(|error| {
        tracing::error!(%error, "extension HTTP registration refused");
        duduclaw_core::error::DuDuClawError::Gateway(error)
    })?;

    // ── Decision Lab kill switch (audit X1, 方案 6) ────────────────
    // `config.toml [decision] enabled` (default true — the line stays mounted).
    // Off ⇒ every `/api/decision/*` request 404s before routing, so an operator
    // can retire the still-exploratory decision-twin surface without a rebuild.
    // Resolved once at boot; a change takes effect on the next restart, like
    // the bind address. Neighbouring surfaces (`/api/causal/*`, `/api/ccr/*`)
    // keep their own switches and are deliberately untouched here.
    let decision_enabled = crate::decision_gate::DecisionConfig::from_home(&home_dir).enabled;
    if !decision_enabled {
        info!("Decision Lab surface disabled by config.toml [decision] enabled = false");
    }
    let app = app.layer(axum::middleware::from_fn_with_state(
        decision_enabled,
        crate::decision_gate::decision_surface_gate,
    ));

    let addr = listener_addr;
    info!("boot: all background subsystems wired — binding HTTP");
    info!("Gateway starting on {}", addr);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| duduclaw_core::error::DuDuClawError::Gateway(e.to_string()))?;

    // WP-B: systemd sd_notify — tell systemd startup is complete, and start
    // watchdog pings if this unit is `Type=notify` with `WatchdogSec=` set.
    // Both are safe unconditional no-ops off-systemd (gated internally on
    // `$NOTIFY_SOCKET`/`$WATCHDOG_USEC`, not on `is_appliance()` — see
    // `watchdog.rs`'s module doc for why).
    if let Err(e) = crate::watchdog::notify_ready() {
        warn!("sd_notify READY=1 failed (non-fatal): {e}");
    }
    let _watchdog_pings = crate::watchdog::spawn_watchdog_pings();

    // LAN discovery: advertise this gateway over mDNS so desktop apps on the
    // same network can find it (WP-GW). Strictly best-effort — a failure only
    // warns and never blocks serving. Held for the lifetime of the process and
    // torn down (unregistered) inside the graceful-shutdown future below.
    let mdns_advertiser = {
        let host_os = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| "duduclaw".to_string());
        let cfg_text = std::fs::read_to_string(home_dir.join("config.toml")).unwrap_or_default();
        let mdns_cfg = crate::mdns::MdnsConfig::from_toml_str(&cfg_text, &host_os);
        // Env override (`DUDUCLAW_MDNS_ADVERTISE`) wins over config — desktop-app
        // sidecars inject `=0` so an employee laptop never advertises (§2.5).
        let env_override = std::env::var(crate::mdns::MDNS_ADVERTISE_ENV).ok();
        let advertise = crate::mdns::resolve_advertise(mdns_cfg.advertise, env_override.as_deref());
        if advertise {
            match crate::mdns::MdnsAdvertiser::start(
                &mdns_cfg,
                &host_os,
                config.port,
                env!("CARGO_PKG_VERSION"),
            ) {
                Ok(adv) => {
                    info!(
                        service = %adv.fullname(),
                        name = %mdns_cfg.name,
                        "mDNS advertising enabled ({})",
                        crate::mdns::SERVICE_TYPE
                    );
                    Some(adv)
                }
                Err(e) => {
                    warn!("mDNS advertising disabled (register failed): {e}");
                    None
                }
            }
        } else {
            info!(
                "mDNS advertising disabled ([server] mdns_advertise defaults off; \
                 set = true to broadcast, or DUDUCLAW_MDNS_ADVERTISE env to override)"
            );
            None
        }
    };

    // Serve with graceful shutdown on Ctrl+C.
    //
    // Shutdown order: ctrl_c → prediction engine flush → axum drains →
    // main exits.
    let pe_for_shutdown = prediction_engine.clone();
    let meta_path_for_shutdown = metacognition_path.clone();
    // Hard deadline for the post-flush connection drain. axum's graceful
    // shutdown waits for EVERY in-flight connection — and dashboard
    // WebSocket / SSE / WebChat connections are long-lived and never close
    // on their own, so an unbounded drain wedges the process forever:
    // listener closed (requests time out) but the PID stays alive and the
    // self-update re-exec below is never reached (2026-08-03 field report:
    // dashboard update → gateway stuck, PID alive, port dead).
    const DRAIN_TIMEOUT_SECS: u64 = 10;
    /// Bound one shutdown step; a wedged step must not block the restart.
    async fn bounded_step<F: std::future::Future>(name: &str, secs: u64, fut: F) {
        if tokio::time::timeout(std::time::Duration::from_secs(secs), fut)
            .await
            .is_err()
        {
            warn!("{name} did not finish within {secs}s — continuing shutdown");
        }
    }
    let (drain_started_tx, drain_started_rx) = tokio::sync::oneshot::channel::<()>();
    let web_push_worker = duduclaw_core::gateway_instance::held(&home_dir)
        .then(|| tokio::spawn(web_push::run(web_push_state, reply_ctx)));
    let stop_web_push = web_push_worker.as_ref().map(tokio::task::JoinHandle::abort_handle);
    let serve = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = async {
                while !duduclaw_core::root_key::recovery::restart_requested() {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            } => {},
        }
        if let Some(worker) = stop_web_push {
            worker.abort();
        }
        info!("Shutdown signal received, flushing state...");
        // sd_notify STOPPING=1 — best-effort, no-op off-systemd.
        let _ = crate::watchdog::notify_stopping();
        // Withdraw the LAN advertisement first so peers stop offering a
        // gateway that is going away (sends the mDNS goodbye packet).
        if let Some(adv) = mdns_advertiser {
            info!("Withdrawing mDNS advertisement...");
            adv.stop();
        }
        // Mark the Odoo Live Chat bot offline so visitors are not routed to
        // a bot that is about to stop answering.
        bounded_step(
            "odoo livechat offline",
            5,
            crate::odoo_livechat::go_offline_on_shutdown(),
        )
        .await;
        bounded_step("prediction engine flush", 20, pe_for_shutdown.flush_all()).await;
        bounded_step(
            "metacognition persist",
            10,
            pe_for_shutdown.persist_metacognition(&meta_path_for_shutdown),
        )
        .await;
        info!("Prediction engine state flushed");
        // W3-4: the UCCI LocalStrong shadow generation runs detached so it
        // never blocks a reply, so one can still be in flight here — and its
        // calibration row would be lost on exit. Bounded tightly (a shadow is
        // a local generation, not a cloud round-trip) and warn-only: a slow
        // shadow must never hold up the restart.
        bounded_step(
            "UCCI shadow observation flush",
            5,
            crate::claude_runner::flush_inference_shadow_observations(),
        )
        .await;
        // Flush chain done — axum starts draining connections. Arm the
        // drain watchdog below.
        let _ = drain_started_tx.send(());
    });
    tokio::select! {
        r = serve => {
            r.map_err(|e| duduclaw_core::error::DuDuClawError::Gateway(e.to_string()))?;
        }
        // Only ever fires after the flush chain completed AND the drain has
        // been running for DRAIN_TIMEOUT_SECS (long-lived WS/SSE clients
        // never hang up, so waiting longer is pointless). Dropping the serve
        // future closes the remaining connections abruptly — by design.
        _ = async {
            // A dropped sender (shutdown task panicked/cancelled) is NOT the
            // drain starting — park forever rather than arming the watchdog and
            // tearing down live connections while nothing is shutting down.
            if drain_started_rx.await.is_err() {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(DRAIN_TIMEOUT_SECS)).await;
        } => {
            warn!(
                "Connection drain exceeded {DRAIN_TIMEOUT_SECS}s (long-lived WebSocket/SSE \
                 clients) — forcing shutdown so restart/re-exec can proceed"
            );
        }
    }

    if let Some(worker) = web_push_worker {
        worker.abort();
    }
    // Recovery needs a fresh root launcher, never an unprivileged re-exec.
    // The monitor has already zeroized the key and durably charged the budget.
    if duduclaw_core::root_key::recovery::restart_requested()
        && duduclaw_core::root_key::state_kind() == duduclaw_core::root_key::StateKind::Refused {
        std::process::exit(duduclaw_core::root_key::RECOVERY_RESTART_EXIT_CODE);
    }

    // Self-update installed a new binary during this run: re-exec into it
    // now that the graceful shutdown sequence (prediction flush → worker
    // supervisor SIGTERM chain → axum drain) has completed. exec() keeps
    // the PID on Unix for systemd and foreground runs (npm wrapper,
    // `duduclaw run`). Updated launchd jobs use the independent helper instead.
    if duduclaw_core::platform::restart_requested() {
        if duduclaw_core::root_key::is_held() {
            // Re-exec would reset dumpability and lose the one-shot key. PID 1
            // exit kills every container child; Docker restarts the root stage.
            info!("Protected root key held — exiting PID 1 for a full container restart");
            std::process::exit(0);
        }
        info!("Update installed — re-executing new binary...");
        let err = duduclaw_core::platform::self_restart();
        // self_restart only returns on failure.
        tracing::error!(
            error = %err,
            "Self-restart failed — exiting; if running under launchd/systemd the supervisor will relaunch"
        );
    }

    Ok(())
}

// ── REST Auth Handlers ───────────────────────────────────────

#[derive(serde::Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

#[derive(serde::Deserialize)]
struct RefreshRequest {
    refresh_token: String,
}

/// POST /api/login — Authenticate with email + password, return JWT tokens.
async fn handle_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(body): Json<LoginRequest>,
) -> impl IntoResponse {
    let ip = addr.ip();
    // Rate limit login attempts — M2: scoped by (IP, email).
    if !check_login_rate_limit(ip, &body.email) {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "too many login attempts, try again in 15 minutes"})),
        )
            .into_response();
    }

    // Verify credentials. Argon2 is slow on purpose, so it runs on the
    // blocking pool instead of stalling a runtime worker that other
    // connections' RPCs share.
    let verified = {
        let db = state.user_db.clone();
        let (email, password) = (body.email.clone(), body.password.clone());
        tokio::task::spawn_blocking(move || db.verify_password(&email, &password))
            .await
            .unwrap_or_else(|_| Err("invalid email or password".to_string()))
    };
    let user = match verified {
        Ok(u) => u,
        Err(e) => {
            warn!(email = %body.email, "Login failed: {e}");
            // M16: record failed logins so brute force is auditable. We log the
            // attempted email + source IP under the dedicated `login_failed`
            // action; user_id is unknown/untrusted so it stays NULL.
            let ip_str = ip.to_string();
            let _ = state.user_db.log_action(
                None,
                "login_failed",
                Some(&body.email),
                None,
                Some(&ip_str),
            );
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid email or password"})),
            )
                .into_response();
        }
    };

    // Get agent bindings for this user
    if let Some(response) = server_mfa::after_first_factor(&state, &user, duduclaw_auth::mfa::FirstFactor::Password).await {
        return response;
    }

    let policy_exempt = state.handler.resolve_edition_profile().await.is_personal();
    let now = chrono::Utc::now().timestamp();
    let policy = crate::auth_config::load_from_home(&state.home_dir);
    let label = crate::auth_config::user_agent_label(&headers);
    let client_ip_str = crate::auth_config::trusted_client_ip(addr, &headers).to_string();

    // Issue stateful API refresh family and access JWT in one transaction.
    let tokens = match state.user_db.api_session_issue_if_unenrolled(
        &user.id,
        user.credential_epoch,
        policy_exempt,
        duduclaw_auth::api_refresh::ApiSessionMeta {
            label: &label,
            ip: Some(&client_ip_str),
            now,
        },
        &policy,
        |current, access, sid| {
            crate::auth_config::issue_access_with_policy(
                &state.jwt_config,
                &policy,
                current,
                access,
                sid,
                now,
                None,
            )
        },
    ) {
        Ok(t) => t,
        Err(e) => {
            error!("Failed to issue access token: {e}");
            return server_mfa::require_after_first_factor(&state, &user, duduclaw_auth::mfa::FirstFactor::Password).await;
        }
    };

    // M2: clear the failed-attempt counter on success so legitimate users are
    // not penalised by earlier typos and an attacker cannot lock the account.
    reset_login_rate_limit(ip, &body.email);

    // Update last login
    let _ = state.user_db.update_last_login(&user.id);

    // Audit log
    let ip_str = ip.to_string();
    let _ = state
        .user_db
        .log_action(Some(&user.id), "login", None, None, Some(&ip_str));

    crate::auth_config::no_store_json(
        axum::http::StatusCode::OK,
        crate::auth_config::session_payload(&tokens, &user),
    )
}

#[derive(serde::Deserialize)]
struct OtpRequestBody {
    email: String,
}

/// POST /api/otp/request — passwordless login step 1 (WP12). Enumeration-
/// consistent: always returns 200 with a challenge id (a decoy when the account
/// is unknown or has no verified channel). Delivery is fire-and-forget so the
/// response time never leaks account existence.
async fn handle_otp_request(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<OtpRequestBody>,
) -> impl IntoResponse {
    let ip = addr.ip();
    if !check_login_rate_limit(ip, &body.email) {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "too many attempts, try again later"})),
        )
            .into_response();
    }

    match state.user_db.request_otp(&body.email) {
        Ok(Some(challenge)) => {
            let cid = challenge.challenge_id.clone();
            let deliverer = state.otp_delivery.clone();
            let user_db = state.user_db.clone();
            let (user_id, channel, chat_id, code) = (
                challenge.user_id.clone(),
                challenge.channel.clone(),
                challenge.channel_user_id.clone(),
                challenge.code.clone(),
            );
            tokio::spawn(async move {
                let product = crate::distributor_brand::product_name();
                let text = crate::otp_delivery::message(&channel, &product, &code);
                match deliverer.deliver(&channel, &chat_id, &text).await {
                    Ok(()) => {
                        let _ = user_db.log_action(
                            Some(&user_id),
                            "otp_sent",
                            Some(&channel),
                            None,
                            None,
                        );
                    }
                    Err(e) => {
                        warn!("OTP delivery failed: {e}");
                        let _ = user_db.log_action(
                            Some(&user_id),
                            "otp_delivery_failed",
                            Some(&channel),
                            Some(&e),
                            None,
                        );
                    }
                }
            });
            // Uniform response shape — no `hint` field, so a real account is
            // indistinguishable from an unknown one (Haiku review #1: the mere
            // presence of `hint` was an enumeration oracle). The FE shows a
            // generic "if the account has a linked channel, a code was sent".
            Json(serde_json::json!({ "challenge_id": cid, "sent": true })).into_response()
        }
        Ok(None) => Json(serde_json::json!({
            "challenge_id": uuid::Uuid::new_v4().to_string(),
            "sent": true,
        }))
        .into_response(),
        Err(_) => (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "too many codes requested, try again shortly"})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct OtpVerifyBody {
    challenge_id: String,
    code: String,
}

/// POST /api/otp/verify — passwordless login step 2 (WP12). On success issues
/// the same JWT pair as password login; every failure collapses to one generic
/// 401 (no oracle for code-guessing).
async fn handle_otp_verify(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<OtpVerifyBody>,
) -> impl IntoResponse {
    let ip = addr.ip();
    // Per-IP throttle on verification (Haiku review #2) — bounds distributed
    // code-guessing beyond the per-challenge attempt cap.
    if !check_otp_verify_rate_limit(ip) {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "too many attempts, try again later"})),
        )
            .into_response();
    }
    let user = match state.user_db.verify_otp(&body.challenge_id, &body.code) {
        Ok(u) => u,
        Err(_) => {
            let ip_str = ip.to_string();
            let _ = state
                .user_db
                .log_action(None, "otp_login_failed", None, None, Some(&ip_str));
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid or expired code"})),
            )
                .into_response();
        }
    };

    if let Some(response) = server_mfa::after_first_factor(&state, &user, duduclaw_auth::mfa::FirstFactor::ChannelOtp).await {
        return response;
    }

    let policy_exempt = state.handler.resolve_edition_profile().await.is_personal();
    let now = chrono::Utc::now().timestamp();
    let policy = crate::auth_config::load_from_home(&state.home_dir);
    let client_ip_str = login_throttle_ip(ip).to_string();

    let tokens = match state.user_db.api_session_issue_if_unenrolled(
        &user.id,
        user.credential_epoch,
        policy_exempt,
        duduclaw_auth::api_refresh::ApiSessionMeta {
            label: "Channel OTP",
            ip: Some(&client_ip_str),
            now,
        },
        &policy,
        |current, access, sid| {
            crate::auth_config::issue_access_with_policy(
                &state.jwt_config,
                &policy,
                current,
                access,
                sid,
                now,
                None,
            )
        },
    ) {
        Ok(t) => t,
        Err(e) => {
            error!("Failed to issue access token: {e}");
            return server_mfa::require_after_first_factor(&state, &user, duduclaw_auth::mfa::FirstFactor::ChannelOtp).await;
        }
    };

    let ip_str = ip.to_string();
    let _ = state
        .user_db
        .log_action(Some(&user.id), "login_otp", None, None, Some(&ip_str));

    crate::auth_config::no_store_json(
        axum::http::StatusCode::OK,
        crate::auth_config::session_payload(&tokens, &user),
    )
}

#[derive(serde::Deserialize)]
struct ChannelBindBody {
    user_id: String,
    channel: String,
    channel_user_id: String,
}

/// POST /api/channel-identity/bind — admin-only (WP12 T12.3, admin-prefill path):
/// bind and verify a user's 1:1 channel DM identity so they can log in via OTP.
/// Fail-closed: the authoritative role is re-read from the DB, not trusted from
/// the token. Self-service verified binding via a DM handshake is a follow-up.
async fn handle_channel_bind(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ChannelBindBody>,
) -> impl IntoResponse {
    // Fail-closed input validation (Haiku review #4). Which channels may be
    // bound is `BINDABLE_CHANNELS`, not the OTP delivery list: Google Chat can
    // be bound (RM-152) but never receives a login code.
    if body.user_id.is_empty()
        || body.user_id.len() > 255
        || body.channel_user_id.is_empty()
        || body.channel_user_id.len() > 512
        || !duduclaw_auth::otp::is_bindable_channel(&body.channel)
    {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid channel binding request"})),
        )
            .into_response();
    }
    let googlechat = body.channel == crate::googlechat_identity::CHANNEL;
    // Google Chat ids are stored in their one canonical `users/<digits>` form
    // so the sender lookup is exact equality on the whole id.
    let channel_user_id = if googlechat {
        match crate::googlechat_identity::normalize_user_id(body.channel_user_id.trim()) {
            Some(id) => id,
            None => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": "Google Chat 使用者代號格式不正確：請填 users/ 後接一串數字（例如 users/123456789012345678901），或只填那串數字。"})),
                )
                    .into_response();
            }
        }
    } else {
        body.channel_user_id.clone()
    };
    let token = match extract_bearer_token(&headers) {
        Some(t) => t,
        None => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing Authorization header"})),
            )
                .into_response();
        }
    };
    if authenticate_jwt(&state, token).is_err() {
        return (axum::http::StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"invalid or expired token"}))).into_response();
    }
    let claims = match state.jwt_config.verify_access_token(token) {
        Ok(c) => c,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid or expired token"})),
            )
                .into_response();
        }
    };
    let caller = match state.user_db.get_user(&claims.sub) {
        Ok(Some(u)) => u,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };
    if caller.role != duduclaw_auth::UserRole::Admin {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "admin required"})),
        )
            .into_response();
    }
    // Never bind an orphan identity to a non-existent user (fail-closed).
    if !matches!(state.user_db.get_user(&body.user_id), Ok(Some(_))) {
        return (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "target user not found"})),
        )
            .into_response();
    }
    let personal = state.handler.resolve_edition_profile().await.is_personal();
    match crate::mfa::enforced(&state.home_dir, personal) {
        Ok(_) => (),
        Err(_) => return (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error":"authentication service unavailable"}))).into_response(),
    };
    // One Chat user id stands for at most one person: refuse when another
    // account's own linked Google account already derives it (the
    // `channel_identities` primary key + takeover guard cover the rest).
    if googlechat {
        match crate::googlechat_identity::admin_bind_conflict(
            &state.home_dir,
            &state.user_db,
            &channel_user_id,
            &body.user_id,
        ) {
            Ok(None) => {}
            Ok(Some(reason)) => {
                return (
                    axum::http::StatusCode::CONFLICT,
                    Json(serde_json::json!({"error": reason})),
                )
                    .into_response();
            }
            Err(_) => {
                return (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": "目前無法確認同仁的 Google 帳號連結，沒有綁定，請稍後再試。"})),
                )
                    .into_response();
            }
        }
    }
    match state.user_db.bind_channel_identity_authorized(
        &body.user_id,
        &body.channel,
        &channel_user_id,
        true,
        Some(&caller.id),
    ) {
        Ok(()) => {
            let _ = state.user_db.log_action(
                Some(&caller.id),
                "channel_identity_bound",
                Some(&body.user_id),
                Some(&body.channel),
                None,
            );
            if googlechat {
                audit_googlechat_identity(&state, "googlechat_identity_bound", &caller.id, &body.user_id, &channel_user_id).await;
            }
            Json(serde_json::json!({"success": true})).into_response()
        }
        // Re-read inside the bind transaction (`bind_channel_identity_authorized`).
        Err(e) if e == duduclaw_auth::otp::BIND_TARGET_NOT_ACTIVE => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "這位同仁的帳號目前不是啟用狀態（已停用、已離職或已刪除），不能綁定通道身分。請先恢復帳號再綁定。"})),
        )
            .into_response(),
        Err(e) if googlechat && e == "channel already bound to another user" => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "這個 Google Chat 使用者已綁定給另一位同仁；請先在那位同仁的資料移除綁定。"})),
        )
            .into_response(),
        Err(e) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct ChannelIdentityListQuery {
    user_id: String,
}

/// GET /api/channel-identity/list?user_id=<id> — admin-only, read-only
/// listing of a user's verified channel DM identities (WP-B, 2026-08-12 IA
/// audit §2-1: this data drives `approver_links`/channel-side approvals but
/// previously had zero dashboard surface — see `decision_notify.rs`).
/// Same auth posture as `handle_channel_bind`: admin JWT required, target
/// user existence checked, fail-closed on every branch.
async fn handle_channel_identity_list(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(q): Query<ChannelIdentityListQuery>,
) -> impl IntoResponse {
    if q.user_id.is_empty() || q.user_id.len() > 255 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid user_id"})),
        )
            .into_response();
    }
    let token = match extract_bearer_token(&headers) {
        Some(t) => t,
        None => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing Authorization header"})),
            )
                .into_response();
        }
    };
    if authenticate_jwt(&state, token).is_err() {
        return (axum::http::StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"invalid or expired token"}))).into_response();
    }
    let claims = match state.jwt_config.verify_access_token(token) {
        Ok(c) => c,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid or expired token"})),
            )
                .into_response();
        }
    };
    let caller = match state.user_db.get_user(&claims.sub) {
        Ok(Some(u)) => u,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };
    if caller.role != duduclaw_auth::UserRole::Admin {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "admin required"})),
        )
            .into_response();
    }
    if !matches!(state.user_db.get_user(&q.user_id), Ok(Some(_))) {
        return (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "target user not found"})),
        )
            .into_response();
    }
    match state.user_db.verified_channels_with_proof(&q.user_id) {
        Ok(identities) => {
            let mut list = match serde_json::to_value(&identities) {
                Ok(serde_json::Value::Array(list)) => list,
                _ => {
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "identity list unavailable"})),
                    )
                        .into_response();
                }
            };
            // RM-152: the Google Chat identity that comes from the person's
            // own linked Google account is shown read-only (`source`), so an
            // administrator can see why that sender is recognised. It is
            // removed by disconnecting Google, not from here.
            match crate::googlechat_identity::google_account_chat_user(&state.home_dir, &q.user_id) {
                Ok(Some((chat_user, linked_at))) => list.push(serde_json::json!({
                    "user_id": q.user_id,
                    "channel": crate::googlechat_identity::CHANNEL,
                    "channel_user_id": chat_user,
                    "verified": true,
                    "created_at": linked_at,
                    "source": "google_account",
                    "proof_status": "admin_prefilled",
                    "proven_at": null,
                })),
                Ok(None) => {}
                Err(_) => return (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "identity list unavailable"})),
                ).into_response(),
            }
            Json(serde_json::json!({ "identities": list })).into_response()
        }
        Err(e) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct ChannelUnbindBody {
    user_id: String,
    channel: String,
    channel_user_id: String,
}

/// POST /api/channel-identity/unbind — admin-only (RM-152). Removes an
/// administrator-created Google Chat binding of `user_id`. Only `googlechat`
/// is accepted here (other channels keep their existing bind-only surface);
/// a Google-account-derived identity is removed by disconnecting Google.
/// Same auth posture as `handle_channel_bind`; the admin role is re-read
/// from the DB inside the delete transaction.
async fn handle_channel_unbind(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ChannelUnbindBody>,
) -> impl IntoResponse {
    let channel_user_id = match crate::googlechat_identity::normalize_user_id(body.channel_user_id.trim()) {
        Some(id)
            if body.channel == crate::googlechat_identity::CHANNEL
                && !body.user_id.is_empty()
                && body.user_id.len() <= 255
                && body.channel_user_id.len() <= 512 =>
        {
            id
        }
        _ => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "invalid channel unbinding request"})),
            )
                .into_response();
        }
    };
    let Some(token) = extract_bearer_token(&headers) else {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "missing Authorization header"})),
        )
            .into_response();
    };
    if authenticate_jwt(&state, token).is_err() {
        return (axum::http::StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"invalid or expired token"}))).into_response();
    }
    let Ok(claims) = state.jwt_config.verify_access_token(token) else {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "invalid or expired token"})),
        )
            .into_response();
    };
    let caller = match state.user_db.get_user(&claims.sub) {
        Ok(Some(u)) => u,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };
    if caller.role != duduclaw_auth::UserRole::Admin {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "admin required"})),
        )
            .into_response();
    }
    match state.user_db.unbind_channel_identity_authorized(
        &body.user_id,
        crate::googlechat_identity::CHANNEL,
        &channel_user_id,
        &caller.id,
    ) {
        Ok(true) => {
            let home = state.home_dir.clone();
            let user = body.user_id.clone();
            if !matches!(tokio::task::spawn_blocking(move ||
                crate::approval::chat_admin::receipts::retire_revoked_proofs(&home, &user)).await, Ok(Ok(()))) {
                return (axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error":"binding revoked; card retirement unavailable"}))).into_response();
            }
            let _ = state.user_db.log_action(
                Some(&caller.id),
                "channel_identity_unbound",
                Some(&body.user_id),
                Some(crate::googlechat_identity::CHANNEL),
                None,
            );
            audit_googlechat_identity(&state, "googlechat_identity_unbound", &caller.id, &body.user_id, &channel_user_id).await;
            Json(serde_json::json!({"success": true})).into_response()
        }
        Ok(false) => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "binding not found"})),
        )
            .into_response(),
        Err(e) if e == "admin required" => (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "admin required"})),
        )
            .into_response(),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "unbind failed"})),
        )
            .into_response(),
    }
}

/// Security audit row for an administrator's Google Chat bind / unbind
/// (low frequency; `security_audit.jsonl`). Best-effort like the
/// `auth_audit_log` row written next to it: the change is already committed.
async fn audit_googlechat_identity(
    state: &AppState,
    event: &'static str,
    actor: &str,
    user_id: &str,
    chat_user: &str,
) {
    let home = state.home_dir.clone();
    let details = serde_json::json!({
        "actor": actor,
        "user_id": user_id,
        "channel": crate::googlechat_identity::CHANNEL,
        "channel_user_id": chat_user,
        "source": "admin",
    });
    let _ = tokio::task::spawn_blocking(move || {
        duduclaw_security::audit::append_audit_event(
            &home,
            &duduclaw_security::audit::AuditEvent::new(
                event,
                "gateway",
                duduclaw_security::audit::Severity::Info,
                details,
            ),
        );
    })
    .await;
}

/// Iterate every agent's wiki under `agents_dir` and run the Phase 3
/// janitor (auto-correct, archive, snapshot sync). Best-effort — failures
/// are logged and the loop continues.
fn run_wiki_janitor_pass(
    agents_dir: &std::path::Path,
    store: &Arc<duduclaw_memory::WikiTrustStore>,
    janitor_cfg: &duduclaw_memory::JanitorConfig,
) {
    let entries = match std::fs::read_dir(agents_dir) {
        Ok(e) => e,
        Err(e) => {
            warn!(path = %agents_dir.display(), error = %e, "wiki janitor: agents dir unreadable");
            return;
        }
    };
    let janitor = duduclaw_memory::WikiJanitor::with_config(store.clone(), *janitor_cfg);

    // (review HIGH-DB N3) Run global retention pruning ONCE per cycle, not
    // per agent. Doing it per agent meant the pruning budget was multiplied
    // by agent count, and rate / conv_cap deletes did the same work N times.
    match janitor.run_global_retention() {
        Ok((h, r, c)) => info!(
            history_pruned = h,
            rate_pruned = r,
            conv_cap_pruned = c,
            "wiki trust retention pruned"
        ),
        Err(e) => warn!(error = %e, "wiki trust retention pruning failed"),
    }

    for entry in entries.flatten() {
        let agent_dir = entry.path();
        if !agent_dir.is_dir() {
            continue;
        }
        let agent_id = match agent_dir.file_name().and_then(|n| n.to_str()) {
            Some(name) => name.to_string(),
            None => continue,
        };
        let wiki_dir = agent_dir.join("wiki");
        if !wiki_dir.exists() {
            continue;
        }
        let report = janitor.run_once(&wiki_dir, &agent_id);
        if !report.corrected_pages.is_empty()
            || !report.archived_pages.is_empty()
            || report.snapshot_synced > 0
        {
            info!(
                agent = %agent_id,
                corrected = report.corrected_pages.len(),
                archived = report.archived_pages.len(),
                snapshots = report.snapshot_synced,
                "wiki janitor pass produced changes"
            );
        }
    }
}

/// Refresh endpoint rate limiter window and budget.
///
/// H9 originally set this to 10/5min, but that is far too tight for a real
/// session: each page (re)load runs `loadFromStorage` (up to 4 retries on a
/// transient failure) and every open tab plus the 25-min auto-refresh timer
/// all hit `/api/refresh`. A user navigating and reloading a few times inside
/// the window exhausted 10 quickly, the client's retries burned the rest, and
/// `loadFromStorage` fell through to the login screen (Bug#2). 60/5min keeps a
/// meaningful abuse ceiling (this endpoint only exchanges a valid refresh
/// token) while leaving ample headroom for legitimate multi-tab use.
const REFRESH_RATE_WINDOW_SECS: u64 = 300;
const REFRESH_RATE_MAX: u32 = 60;

static REFRESH_RATE_LIMITER: std::sync::LazyLock<Mutex<HashMap<IpAddr, (Instant, u32)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns `Ok(())` when within budget, or `Err(retry_after_secs)` when the IP
/// is over the limit (so the caller can emit a `Retry-After` header).
fn check_refresh_rate_limit(ip: IpAddr) -> Result<(), u64> {
    let mut map = REFRESH_RATE_LIMITER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if map.len() > 10000 {
        map.retain(|_, (t, _)| now.duration_since(*t).as_secs() < REFRESH_RATE_WINDOW_SECS);
    }
    let entry = map.entry(ip).or_insert((now, 0));
    let elapsed = now.duration_since(entry.0).as_secs();
    if elapsed > REFRESH_RATE_WINDOW_SECS {
        *entry = (now, 1);
        return Ok(());
    }
    entry.1 += 1;
    if entry.1 <= REFRESH_RATE_MAX {
        Ok(())
    } else {
        Err(REFRESH_RATE_WINDOW_SECS.saturating_sub(elapsed).max(1))
    }
}

fn mfa_refresh_required_response() -> axum::response::Response {
    // Preserves the existing zh-TW MFA enrollment prompt expected by clients/tests
    // while keeping added Rust source strictly ASCII.
    const MSG: &str = "\u{8acb}\u{91cd}\u{65b0}\u{767b}\u{5165}\u{4e26}\u{5b8c}\u{6210}\u{96d9}\u{56e0}\u{7d20}\u{9a57}\u{8b49}\u{8a3b}\u{518a}\u{3002}";
    crate::auth_config::no_store_json(
        axum::http::StatusCode::UNAUTHORIZED,
        serde_json::json!({"error": MSG}),
    )
}

/// POST /api/refresh - Rotate a stateful `ddc_rt_` refresh token (or perform
/// a pre-sunset one-time upgrade of a legacy stateless refresh JWT).
async fn handle_refresh(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(body): Json<RefreshRequest>,
) -> impl IntoResponse {
    // H9 fix: rate limit refresh endpoint (60/5min - see REFRESH_RATE_MAX).
    if let Err(retry_after) = check_refresh_rate_limit(addr.ip()) {
        let mut resp = crate::auth_config::no_store_json(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({"error": "too many refresh attempts"}),
        );
        if let Ok(val) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert(axum::http::header::RETRY_AFTER, val);
        }
        return resp;
    }

    let now = chrono::Utc::now().timestamp();
    let policy = crate::auth_config::load_from_home(&state.home_dir);
    let ua = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let client_ip = crate::auth_config::trusted_client_ip(addr, &headers).to_string();
    let refresh_ctx = duduclaw_auth::api_refresh::ApiRefreshContext {
        user_agent: ua,
        ip: Some(&client_ip),
        now,
        legacy_client_hint: crate::auth_config::is_legacy_client_hint(&headers),
    };
    let personal = state.handler.resolve_edition_profile().await.is_personal();

    if let Err(error) = crate::mfa::enforced(&state.home_dir, personal) {
        return auth_storage_unavailable(&error);
    }

    if duduclaw_auth::api_refresh::is_api_refresh_token(&body.refresh_token) {
        let outcome = state.user_db.api_refresh_rotate(
            &body.refresh_token,
            refresh_ctx,
            &policy,
            |user, access, sid, fixed_exp| {
                crate::auth_config::issue_access_with_policy(
                    &state.jwt_config,
                    &policy,
                    user,
                    access,
                    sid,
                    now,
                    fixed_exp,
                )
            },
        );
        return match outcome {
            Ok(refreshed) => {
                let tokens = refreshed.into_tokens();
                crate::auth_config::no_store_json(
                    axum::http::StatusCode::OK,
                    crate::auth_config::refresh_payload(&tokens),
                )
            }
            Err(duduclaw_auth::api_refresh::ApiRefreshError::ReuseDetected { family_id, reason }) => {
                warn!(family = %family_id, reason, "API refresh token reuse detected; family revoked");
                crate::auth_config::no_store_json(
                    axum::http::StatusCode::UNAUTHORIZED,
                    serde_json::json!({"error": "invalid or expired refresh token"}),
                )
            }
            Err(duduclaw_auth::api_refresh::ApiRefreshError::Storage(error)) => auth_storage_unavailable(&error),
            Err(_) => {
                match state.user_db.mfa_policy_enforced() {
                    Ok(true) => return mfa_refresh_required_response(),
                    Err(error) => return auth_storage_unavailable(&error),
                    Ok(false) => {}
                }
                crate::auth_config::no_store_json(
                    axum::http::StatusCode::UNAUTHORIZED,
                    serde_json::json!({"error": "invalid or expired refresh token"}),
                )
            }
        };
    }

    // Legacy stateless refresh JWT transition path (auto-sunsets at cutover + 7d + 300s).
    let claims = match state.jwt_config.verify_refresh_token(&body.refresh_token) {
        Ok(c) => c,
        Err(_) => {
            return crate::auth_config::no_store_json(
                axum::http::StatusCode::UNAUTHORIZED,
                serde_json::json!({"error": "invalid or expired refresh token"}),
            );
        }
    };

    match state.user_db.api_refresh_upgrade_legacy(
        claims.jti.as_deref(),
        &claims.sub,
        claims.credential_epoch,
        claims.iat,
        claims.exp,
        refresh_ctx,
        &policy,
        |user, access, sid, fixed_exp| {
            crate::auth_config::issue_access_with_policy(
                &state.jwt_config,
                &policy,
                user,
                access,
                sid,
                now,
                fixed_exp,
            )
        },
    ) {
        Ok(upgraded) => crate::auth_config::no_store_json(
            axum::http::StatusCode::OK,
            crate::auth_config::refresh_payload(upgraded.tokens()),
        ),
        Err(duduclaw_auth::api_refresh::ApiRefreshError::ReuseDetected { family_id, reason }) => {
            warn!(family = %family_id, reason, "Legacy refresh JWT replay detected; family revoked");
            crate::auth_config::no_store_json(
                axum::http::StatusCode::UNAUTHORIZED,
                serde_json::json!({"error": "invalid or expired refresh token"}),
            )
        }
        Err(duduclaw_auth::api_refresh::ApiRefreshError::Storage(error)) => auth_storage_unavailable(&error),
        Err(_) => {
            let mfa_required = state.user_db.mfa_policy_enforced().and_then(|enforced| {
                if enforced { state.user_db.mfa_active(&claims.sub).map(|active| !active) }
                else { Ok(false) }
            });
            match mfa_required {
                Ok(true) => return mfa_refresh_required_response(),
                Err(error) => return auth_storage_unavailable(&error),
                Ok(false) => {}
            }
            crate::auth_config::no_store_json(
                axum::http::StatusCode::UNAUTHORIZED,
                serde_json::json!({"error": "invalid or expired refresh token"}),
            )
        }
    }
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct LogoutRequest {
    #[serde(default)]
    refresh_token: Option<String>,
}

/// POST /api/logout - Revoke the caller's current API session family by
/// `Authorization: Bearer` access token and/or `refresh_token`.
async fn handle_logout(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Option<Json<LogoutRequest>>,
) -> impl IntoResponse {
    let now = chrono::Utc::now().timestamp();
    if let Some(Json(req)) = body {
        if let Some(raw_refresh) = req.refresh_token.as_deref() {
            if duduclaw_auth::api_refresh::is_api_refresh_token(raw_refresh) {
                match state.user_db.api_refresh_logout_by_token(raw_refresh, now) {
                    Err(duduclaw_auth::api_refresh::ApiRefreshError::Storage(error)) => return auth_storage_unavailable(&error),
                    Err(_) => return crate::auth_config::no_store_json(
                        axum::http::StatusCode::UNAUTHORIZED,
                        serde_json::json!({"error": "invalid refresh token"}),
                    ),
                    Ok(_) => {}
                }
            }
        }
    }
    if let Some(token) = extract_bearer_token(&headers) {
        // A signed access JWT can revoke only its own family, even if that
        // family is already revoked. Avoid a separate database liveness read.
        if let Ok(claims) = state.jwt_config.verify_access_token(token) {
            if let Some(jti) = claims.jti.as_deref() {
                if let Err(error) = state.user_db.api_refresh_logout_by_session(&claims.sub, jti, now) {
                    return auth_storage_unavailable(&error);
                }
            }
        }
    }
    crate::auth_config::no_store_json(
        axum::http::StatusCode::OK,
        serde_json::json!({"ok": true}),
    )
}

fn auth_storage_unavailable(error: &str) -> axum::response::Response {
    warn!("session storage unavailable: {error}");
    crate::auth_config::no_store_json(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        serde_json::json!({"error": "session storage temporarily unavailable"}),
    )
}

/// GET /api/sessions - List active API and remembered sessions for the
/// authenticated user.
async fn handle_sessions_list(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let Some(token) = extract_bearer_token(&headers) else {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "missing Authorization header"}),
        );
    };
    if authenticate_jwt(&state, token).is_err() {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "invalid or expired token"}),
        );
    }
    let Ok(claims) = state.jwt_config.verify_access_token(token) else {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "invalid or expired token"}),
        );
    };
    let now = chrono::Utc::now().timestamp();
    match state.user_db.api_refresh_list(&claims.sub, now) {
        Ok(sessions) => {
            let items: Vec<serde_json::Value> = sessions
                .into_iter()
                .map(|s| {
                    let current = claims.jti.as_deref() == Some(s.id.as_str());
                    let mut obj = serde_json::json!(s);
                    obj["current"] = serde_json::json!(current);
                    obj
                })
                .collect();
            crate::auth_config::no_store_json(
                axum::http::StatusCode::OK,
                serde_json::json!({"sessions": items}),
            )
        }
        Err(_) => crate::auth_config::no_store_json(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "failed to list sessions"}),
        ),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionsRevokeRequest {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    all: bool,
}

/// POST /api/sessions/revoke - Revoke one owned session (`{"id": "..."}`) or
/// every session of the authenticated caller (`{"all": true}`).
async fn handle_sessions_revoke(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<SessionsRevokeRequest>,
) -> impl IntoResponse {
    let Some(token) = extract_bearer_token(&headers) else {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "missing Authorization header"}),
        );
    };
    if authenticate_jwt(&state, token).is_err() {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "invalid or expired token"}),
        );
    }
    let Ok(claims) = state.jwt_config.verify_access_token(token) else {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "invalid or expired token"}),
        );
    };
    if body.all == body.id.is_some() {
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "specify either id or all=true"}),
        );
    }
    let now = chrono::Utc::now().timestamp();
    match state
        .user_db
        .api_refresh_revoke(&claims.sub, body.id.as_deref(), now)
    {
        Ok(revoked) => crate::auth_config::no_store_json(
            axum::http::StatusCode::OK,
            serde_json::json!({"ok": true, "revoked": revoked}),
        ),
        Err(_) => crate::auth_config::no_store_json(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "failed to revoke sessions"}),
        ),
    }
}

/// GET /api/me — Return the current user's info from the Authorization header.
async fn handle_me(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let token = match extract_bearer_token(&headers) {
        Some(t) => t,
        None => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing Authorization header"})),
            )
                .into_response();
        }
    };

    if duduclaw_auth::member_keys::is_member_key(token) {
        let ctx = match member_http_caller(&state, &headers, None).await { Ok(ctx) => ctx, Err(response) => return response };
        return match state.handler.handle("users.me", serde_json::json!({}), &ctx).await {
            WsFrame::Response { ok: true, payload: Some(payload), .. } => Json(payload).into_response(),
            WsFrame::Response { error: Some(error), .. } if error.get("code").and_then(serde_json::Value::as_str) == Some("member_key_rate_limited") =>
                (axum::http::StatusCode::TOO_MANY_REQUESTS, Json(error)).into_response(),
            _ => axum::http::StatusCode::UNAUTHORIZED.into_response(),
        };
    }
    if authenticate_jwt(&state, token).is_err() {
        return (axum::http::StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"invalid or expired token"}))).into_response();
    }
    let claims = match state.jwt_config.verify_access_token(token) {
        Ok(c) => c,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid or expired token"})),
            )
                .into_response();
        }
    };

    let user = match state.user_db.get_user(&claims.sub) {
        Ok(Some(u)) => u,
        _ => {
            return (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    let bindings = state.user_db.get_user_agents(&user.id).unwrap_or_default();
    let primary = match state.user_db.primary_agent(&user.id) {
        Ok(value) => value,
        Err(_) => return (axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "unable to read user preference"}))).into_response(),
    };
    let mut user = serde_json::json!(user);
    user["primary_agent_id"] = serde_json::json!(primary);

    Json(serde_json::json!({
        "user": user,
        "bindings": bindings,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct ChangePasswordRequest {
    new_password: String,
}

/// POST /api/change-password — Set a new password for the authenticated user.
///
/// Intentionally does NOT pass through `authenticate_jwt`, so a user flagged
/// `must_change_password` (e.g. the bootstrap admin) can recover. A valid access
/// token (issued at login) is required; possession of it proves the caller knew
/// the current password. Clears the forced-change flag on success.
async fn handle_change_password(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> impl IntoResponse {
    let token = match extract_bearer_token(&headers) {
        Some(t) => t,
        None => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing Authorization header"})),
            )
                .into_response();
        }
    };

    if authenticate_jwt(&state, token).is_err() {
        return (axum::http::StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error":"invalid or expired token"}))).into_response();
    }
    let claims = match state.jwt_config.verify_access_token(token) {
        Ok(c) => c,
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid or expired token"})),
            )
                .into_response();
        }
    };

    if body.new_password.chars().count() < 8 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "password must be at least 8 characters"})),
        )
            .into_response();
    }

    // P2-I5: invalidate standing-send grants before changing password, and
    // leave the owner-authenticated stamp unset because this Bearer-only route does
    // not verify `current_password`.
    if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
        &state.home_dir,
        "owner",
        &claims.sub,
        "account credential changed",
    ) {
        warn!(user = %claims.sub, "change-password standing-send invalidate failed: {error}");
        return crate::auth_config::no_store_json(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "failed to update password"}),
        );
    }

    let now = chrono::Utc::now().timestamp();
    let policy = crate::auth_config::load_from_home(&state.home_dir);
    let label = crate::auth_config::user_agent_label(&headers);
    match state.user_db.change_own_password_and_issue_api_session(
        &claims.sub,
        &body.new_password,
        duduclaw_auth::api_refresh::PasswordChangeProof {
            expected_epoch: claims.credential_epoch,
            expected_session_id: claims.jti.as_deref(),
            expected_iat: Some(claims.iat),
            access_expires_at: Some(claims.exp),
            current_password_verified: false,
        },
        duduclaw_auth::api_refresh::ApiSessionMeta {
            label: &label,
            ip: None,
            now,
        },
        &policy,
        |updated, access, sid| {
            crate::auth_config::issue_access_with_policy(
                &state.jwt_config,
                &policy,
                updated,
                access,
                sid,
                now,
                None,
            )
        },
    ) {
        Ok(tokens) => {
            let _ =
                state
                    .user_db
                    .log_action(Some(&claims.sub), "change_password", None, None, None);
            crate::auth_config::no_store_json(
                axum::http::StatusCode::OK,
                serde_json::json!({
                    "ok": true,
                    "access_token": tokens.access_token,
                    "refresh_token": tokens.refresh_token,
                    "session_id": tokens.session_id,
                    "idle_expires_at": tokens.idle_expires_at,
                    "absolute_expires_at": tokens.absolute_expires_at,
                }),
            )
        }
        Err(e) => {
            warn!(user = %claims.sub, "change-password failed: {e}");
            crate::auth_config::no_store_json(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"error": "failed to update password"}),
            )
        }
    }
}

#[derive(serde::Deserialize)]
struct FirstRunClaimRequest {
    /// The owner's real email. Optional for backward compatibility: the OS
    /// shell OOBE sends a password only and keeps the placeholder address.
    #[serde(default)]
    email: Option<String>,
    password: String,
}

static PUBLIC_BRAND_LIMITER: std::sync::LazyLock<duduclaw_security::rate_limiter::RateLimiter> =
    std::sync::LazyLock::new(|| duduclaw_security::rate_limiter::RateLimiter::new(
        30, std::time::Duration::from_secs(60),
    ));

/// Public identity only: no subscription, license or distributor metadata.
async fn handle_public_brand(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    // Use the peer, never an untrusted forwarded header; count 304s as well.
    if !PUBLIC_BRAND_LIMITER.check_and_record(&format!("public_brand:{}", login_throttle_ip(addr.ip()))).await {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "60"), (axum::http::header::CACHE_CONTROL, "no-store")],
        ).into_response();
    }
    public_brand_response(&headers, crate::distributor_brand::effective())
}

fn public_brand_response(
    headers: &axum::http::HeaderMap,
    brand: Option<crate::distributor_brand::Brand>,
) -> axum::response::Response {
    use axum::http::{header, HeaderValue, StatusCode};
    let revision = crate::distributor_brand::revision(brand.as_ref());
    let etag = format!("\"{revision}\"");
    // GET uses weak comparison; a comma-separated validator list and '*' are valid.
    let unchanged = headers.get_all(header::IF_NONE_MATCH).iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| {
            let value = value.trim();
            value == "*" || value.strip_prefix("W/").unwrap_or(value) == etag
        });
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(brand).into_response()
    };
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=60, must-revalidate"));
    response.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).expect("hex ETag"));
    response.headers_mut().insert("x-brand-revision", HeaderValue::from_str(&revision).expect("hex revision"));
    response
}

#[cfg(test)]
mod public_brand_tests {
    use super::*;
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};

    #[tokio::test]
    async fn etag_validators_return_empty_304_and_short_public_cache() {
        let headers = HeaderMap::new();
        let fresh = public_brand_response(&headers, None);
        assert_eq!(fresh.status(), StatusCode::OK);
        assert_eq!(fresh.headers()[header::CACHE_CONTROL], "public, max-age=60, must-revalidate");
        let etag = fresh.headers()[header::ETAG].to_str().unwrap().to_string();
        assert_eq!(fresh.headers()["x-brand-revision"], etag.trim_matches('"'));
        assert_eq!(&axum::body::to_bytes(fresh.into_body(), 1024).await.unwrap()[..], b"null");
        for validator in [etag.clone(), format!("\"other\", W/{etag}"), "*".into()] {
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&validator).unwrap());
            let cached = public_brand_response(&headers, None);
            assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
            assert_eq!(cached.headers()[header::ETAG], etag);
            assert!(axum::body::to_bytes(cached.into_body(), 1024).await.unwrap().is_empty());
        }
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        let changed = public_brand_response(&headers, Some(crate::distributor_brand::Brand {
            product_name: "Changed".into(), logo_light: "logo".into(), logo_dark: None,
        }));
        assert_eq!(changed.status(), StatusCode::OK);
        assert_ne!(changed.headers()[header::ETAG], etag);
    }

    #[tokio::test]
    async fn public_brand_limits_each_peer_even_for_conditional_requests() {
        // Dedicated test peers avoid racing any other public-route test.
        let peer: SocketAddr = "198.51.100.219:1234".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        for _ in 0..30 {
            assert_eq!(handle_public_brand(ConnectInfo(peer), headers.clone()).await.status(), StatusCode::NOT_MODIFIED);
        }
        let refused = handle_public_brand(ConnectInfo(peer), headers.clone()).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()[header::RETRY_AFTER], "60");
        assert_eq!(refused.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(handle_public_brand(ConnectInfo("198.51.100.220:1234".parse().unwrap()), headers).await.status(), StatusCode::NOT_MODIFIED);
    }
}

/// GET /api/first-run/status — report whether this instance is unclaimed, so the
/// LoginPage can show a "set your admin password" form instead of demanding the
/// console one-time password (the onboarding chicken-and-egg).
///
/// Loopback-only: off-loopback callers always see `claimable: false` so the
/// unclaimed state is never advertised to the network.
async fn handle_first_run_status(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> impl IntoResponse {
    let claimable = addr.ip().is_loopback() && state.user_db.is_unclaimed_default_admin();
    Json(serde_json::json!({ "claimable": claimable }))
}

/// POST /api/first-run/claim — set the bootstrap owner's email and password
/// WITHOUT an old password, so a first-time operator (incl. Desktop-app users
/// with no console) can get in under their own address. Fail-closed on four
/// gates:
///   1. loopback caller only (a remote attacker cannot reach the flow);
///   2. instance still unclaimed (`must_change_password = 1`) — enforced
///      atomically inside `claim_default_admin_with_email`, so it is
///      single-shot;
///   3. minimum password length;
///   4. email shape, when one is given (omitted = keep `admin@local`).
///
/// After a successful claim the flag is cleared and the endpoint goes inert.
/// The response carries the email the account now logs in with.
async fn handle_first_run_claim(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<FirstRunClaimRequest>,
) -> impl IntoResponse {
    if !addr.ip().is_loopback() {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "first-run setup is only available from localhost"})),
        )
            .into_response();
    }
    if body.password.chars().count() < 8 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "password must be at least 8 characters"})),
        )
            .into_response();
    }
    let email = match body.email.as_deref() {
        None => None,
        Some(raw) => match duduclaw_auth::db::validate_account_email(raw) {
            Ok(email) => Some(email),
            Err(reason) => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": reason})),
                )
                    .into_response();
            }
        },
    };
    // Only the owner exists before the claim, so this is near-unreachable;
    // without it a taken address would surface as the UNIQUE failure's 500.
    if let Some(email) = email {
        if matches!(state.user_db.get_user_by_email(email), Ok(Some(_))) {
            return (
                axum::http::StatusCode::CONFLICT,
                Json(serde_json::json!({"error": duduclaw_auth::db::EMAIL_IN_USE})),
            )
                .into_response();
        }
    }
    match state
        .user_db
        .claim_default_admin_with_email(email, &body.password)
    {
        Ok(true) => {
            let _ = state
                .user_db
                .log_action(None, "first_run_claim", None, None, None);
            let email = email.unwrap_or(duduclaw_auth::db::BOOTSTRAP_PLACEHOLDER_EMAIL);
            Json(serde_json::json!({"ok": true, "email": email})).into_response()
        }
        Ok(false) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "this instance has already been set up"})),
        )
            .into_response(),
        Err(e) => {
            warn!("first-run claim failed: {e}");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to set password"})),
            )
                .into_response()
        }
    }
}

// ── Owner password verification (OS lock screen) ─────────────────────────

/// Upper bound on the password the verify endpoint will even look at. Same
/// value as `duduclaw_auth::db`'s private `MAX_PASSWORD_LEN`; anything longer
/// is refused as a malformed body before it costs an Argon2 run.
const OWNER_VERIFY_MAX_PASSWORD_BYTES: usize = 1024;

/// Email that can never exist (no `@`, rejected by `validate_account_email`).
/// Looking it up makes `verify_password` run its dummy Argon2 hash, so the
/// "no owner" path costs the same as a real mismatch.
const OWNER_VERIFY_NO_OWNER_EMAIL: &str = "no-bootstrap-owner.invalid";

#[derive(serde::Deserialize)]
struct OwnerVerifyRequest {
    password: String,
}

/// POST /api/owner/verify — "is this the machine owner's password?"
///
/// The DuDuClaw OS lock screen needs to check the owner's password, but the
/// owner may have replaced the placeholder `admin@local` with a real email
/// (v1.73.0) and the shell cannot always learn it (no local session when
/// auto-login is off or the edition is not Personal). This endpoint resolves
/// the owner by its `bootstrap_owner` flag instead of by email.
///
/// It answers yes/no and nothing else: no token is issued, the email is never
/// returned, the password is never logged.
///
/// Gates, in order (all fail closed):
///   1. TCP peer is loopback (`ConnectInfo`, never a header), no proxy-class
///      header is present (a reverse proxy on the same box makes every peer
///      loopback — `local_session::PROXY_HEADERS`), and the `Origin`, if any,
///      passes the loopback allowlist. One uniform 403.
///   2. Well-formed JSON body with a non-empty password of at most
///      [`OWNER_VERIFY_MAX_PASSWORD_BYTES`]. Axum's `Json` extractor also
///      requires `Content-Type: application/json`, so a cross-site page cannot
///      send a CORS "simple request" here. 400.
///   3. Shared login throttle: the `/api/login` limiter, keyed
///      `(127.0.0.1, owner email)` for EVERY loopback caller
///      ([`login_throttle_ip`]), so rotating loopback source addresses
///      buys nothing, and a local `/api/login` for the owner (which arrives
///      from 127.0.0.1) draws on the same bucket — alternating endpoints never
///      buys extra guesses either. 429. A match clears the bucket, as a login
///      does.
///   4. `UserDb::verify_password` (timing-safe, Active status required).
///      Mismatch, missing owner and inactive owner all return the same 401;
///      the missing-owner path runs the same dummy hash as an unknown email.
///
/// Accepted trade-off: because all local callers share one bucket, any local
/// process can spend it with wrong guesses and keep the owner's lock screen
/// (and local `/api/login` for the owner) at 429 for up to 15 minutes. A
/// hostile process already running on the box is a compromise in its own
/// right; per-caller budgets would instead hand it unlimited guesses.
///
/// Unlike `/api/session/local`, the `X-DuDuClaw-Local` marker header is not
/// required: the JSON content type already forces a CORS preflight (which this
/// gateway never answers with an allow-origin), and the endpoint issues no
/// token. The OS shell does not send the marker today.
///
/// An owner still flagged `must_change_password` (unclaimed instance) is
/// verified like any other: its one-time password is valid for `/api/login`
/// too, and this endpoint grants nothing that login would not.
async fn handle_owner_verify(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    body: Result<Json<OwnerVerifyRequest>, axum::extract::rejection::JsonRejection>,
) -> axum::response::Response {
    use axum::http::StatusCode;

    fn reply(status: StatusCode, value: serde_json::Value) -> axum::response::Response {
        (status, Json(value)).into_response()
    }
    let unauthorized = || {
        reply(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "invalid password"}),
        )
    };

    let ip = addr.ip();
    if !ip.is_loopback()
        || crate::local_session::proxy_header_present(&headers).is_some()
        || !origin_is_allowed(&headers)
    {
        return reply(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "owner verification is only available from localhost"}),
        );
    }

    let password = match body {
        Ok(Json(req))
            if !req.password.is_empty()
                && req.password.len() <= OWNER_VERIFY_MAX_PASSWORD_BYTES =>
        {
            req.password
        }
        _ => {
            return reply(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error": "expected a JSON body with a password"}),
            );
        }
    };

    let owner = match state.user_db.get_bootstrap_owner() {
        Ok(Some(owner)) => owner,
        Ok(None) => {
            let _ = state
                .user_db
                .verify_password(OWNER_VERIFY_NO_OWNER_EMAIL, &password);
            return unauthorized();
        }
        Err(e) => {
            error!("owner verify: owner lookup failed: {e}");
            let _ = state
                .user_db
                .verify_password(OWNER_VERIFY_NO_OWNER_EMAIL, &password);
            return unauthorized();
        }
    };

    if !check_login_rate_limit(ip, &owner.email) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({"error": "too many attempts, try again in 15 minutes"}),
        );
    }

    let ip_str = ip.to_string();
    match state.user_db.verify_password(&owner.email, &password) {
        Ok(user) if user.id == owner.id && user.status == duduclaw_auth::UserStatus::Active => {
            reset_login_rate_limit(ip, &owner.email);
            let _ =
                state
                    .user_db
                    .log_action(Some(&user.id), "owner_verify", None, None, Some(&ip_str));
            reply(StatusCode::OK, serde_json::json!({"ok": true}))
        }
        _ => {
            warn!("owner verify failed from {ip_str}");
            let _ = state.user_db.log_action(
                None,
                "owner_verify_failed",
                Some(&owner.id),
                None,
                Some(&ip_str),
            );
            unauthorized()
        }
    }
}

// ── D4a: OOBE pre-auth network setup ─────────────────────────────────────
//
// The OOBE flow's order is "network step, THEN account step" (design
// `DESIGN-network-settings-2026-08.md` §5.1) — the network step runs before
// any account exists, so `require_admin!()`'s WS-RPC gate can never be
// satisfied yet. These three routes are the pre-auth twin of `network.*`,
// shaped exactly like the existing `/api/first-run/claim` flow above:
// loopback-only + unclaimed-instance-only, with one extra condition
// `/api/first-run/claim` doesn't need — appliance-only, since this whole
// feature is meaningless off the appliance image (a laptop dev build has no
// iwd to drive).

/// Fail-closed gate shared by all three `/api/first-run/network/*` routes:
/// loopback caller, instance still unclaimed, AND running on the appliance
/// image. Every failure returns the exact SAME message regardless of which
/// condition tripped — matching `handle_local_session`'s "an off-loopback
/// prober must not be able to learn the edition, the switch state, or which
/// condition it tripped" discipline (and `handle_first_run_status`'s
/// analogous loopback-only rule) — a probe from off-loopback, or one that
/// arrives after claim, or one against a non-appliance build, all look
/// identical from the outside.
fn first_run_network_gate(state: &AppState, addr: SocketAddr) -> Option<axum::response::Response> {
    let allowed = addr.ip().is_loopback()
        && state.user_db.is_unclaimed_default_admin()
        && duduclaw_core::is_appliance();
    if allowed {
        return None;
    }
    // 2026-09-05: say WHICH gate refused. The desktop shell re-running OOBE
    // after the admin account exists hits this from loopback on an
    // appliance, and needs to tell "setup already done" (network was
    // configured once; carry on) apart from a genuinely wrong caller.
    let code = if !duduclaw_core::is_appliance() {
        "not_appliance"
    } else if !addr.ip().is_loopback() {
        "not_loopback"
    } else {
        "first_run_completed"
    };
    Some(
        (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "first-run network setup is only available from localhost on an appliance before setup",
                "code": code,
            })),
        )
            .into_response(),
    )
}

/// `{"ok": false, "code": ..., "message": ...}` at HTTP 200 — design §5.1's
/// deliberate choice of an envelope over HTTP status semantics: the shell is
/// a hand-rolled HTTP/1.1 client (see `duduclaw-shell/src/oobe/claim.rs`),
/// and a single explicit `code` field it can switch on is far more robust
/// than asking it to correctly interpret 4xx/5xx nuance. Body-parse failures
/// and the three gate conditions above are NOT rendered this way — those
/// are 400/403 respectively, because they are not one of the closed nine
/// [`crate::network::WifiErrorCode`] outcomes this envelope exists for.
fn network_error_envelope(err: &crate::network::WifiError) -> axum::response::Response {
    Json(serde_json::json!({
        "ok": false,
        "code": err.code.code(),
        "message": err.code.message(),
    }))
    .into_response()
}

/// GET /api/first-run/network/status
async fn handle_first_run_network_status(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> axum::response::Response {
    if let Some(denied) = first_run_network_gate(&state, addr) {
        return denied;
    }
    // `network::status()` never returns `Err` in the current implementation
    // (see that function's own doc) — the `Err` arm below is symmetry with
    // the other two handlers, not reachable dead code by design.
    match crate::network::status().await {
        Ok(status) => match serde_json::to_value(&status) {
            Ok(v) => Json(serde_json::json!({"ok": true, "result": v})).into_response(),
            Err(e) => {
                warn!("first-run network status serialize failed: {e}");
                network_error_envelope(&crate::network::WifiError {
                    code: crate::network::WifiErrorCode::BackendUnavailable,
                    detail: e.to_string(),
                })
            }
        },
        Err(err) => network_error_envelope(&err),
    }
}

#[derive(serde::Deserialize)]
struct FirstRunNetworkScanRequest {
    /// `None` (field omitted) defaults to `true` — a fresh scan — matching
    /// `network.wifi_scan`'s own default.
    #[serde(default)]
    rescan: Option<bool>,
}

/// POST /api/first-run/network/scan
async fn handle_first_run_network_scan(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<FirstRunNetworkScanRequest>,
) -> axum::response::Response {
    if let Some(denied) = first_run_network_gate(&state, addr) {
        return denied;
    }
    let rescan = body.rescan.unwrap_or(true);
    match crate::network::wifi_scan(rescan).await {
        Ok(result) => Json(
            serde_json::json!({"ok": true, "result": crate::network::scan_result_to_json(&result)}),
        )
        .into_response(),
        Err(err) => network_error_envelope(&err),
    }
}

/// POST /api/first-run/network/connect
///
/// Deliberately has NO `/api/first-run/network/forget` twin — OOBE has no
/// "forget this network" UI at all (there is nothing yet to forget on a
/// freshly-provisioned appliance), so a pre-auth forget endpoint would only
/// be extra pre-auth attack surface for zero product value — minimal attack
/// surface wins (design §5.1).
async fn handle_first_run_network_connect(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<crate::network::WifiConnectRequest>,
) -> axum::response::Response {
    if let Some(denied) = first_run_network_gate(&state, addr) {
        return denied;
    }
    if body.ssid.trim().is_empty() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "ssid must not be empty"})),
        )
            .into_response();
    }
    let result = crate::network::wifi_connect(&body.ssid, body.psk.as_deref()).await;

    // Audited exactly like the `network.wifi_connect` RPC (design §3.2), and
    // arguably MORE important here: this path has no authenticated caller to
    // attribute — that is the whole point of a pre-auth route — so the audit
    // row is the only record that the box's network was changed at all, and
    // `source` distinguishes it from a dashboard-initiated change. Same
    // payload discipline as the RPC: SSID, outcome, error class. Never the
    // passphrase, and never a "was one supplied" flag either (that alone is
    // password-shaped metadata).
    let (ok, code) = match &result {
        Ok(()) => (true, None),
        Err(e) => (false, Some(e.code.code())),
    };
    crate::security_autopilot::audit_and_emit(
        &state.home_dir,
        &duduclaw_security::audit::AuditEvent::new(
            "wifi_connect",
            &body.ssid,
            duduclaw_security::audit::Severity::Info,
            serde_json::json!({ "ssid": body.ssid, "ok": ok, "code": code, "source": "first_run_oobe" }),
        ),
    );

    match result {
        Ok(()) => Json(
            serde_json::json!({"ok": true, "result": {"state": "connected", "ssid": body.ssid}}),
        )
        .into_response(),
        Err(err) => Json(serde_json::json!({
            "ok": false,
            "code": err.code.code(),
            "message": err.code.message_with_ssid(&body.ssid),
        }))
        .into_response(),
    }
}

/// POST /api/session/local — Personal-edition passwordless local session
/// (WP-F1, design §2.3, decision D3 = plan A).
///
/// Issues a **normal** JWT pair for the real bootstrap owner to a caller
/// that has proven it is sitting at this machine. Nothing downstream changes:
/// the token is indistinguishable from one obtained via `/api/login`, so every
/// `require_admin!` site, the WS handshake, and audit attribution keep working
/// unmodified. The only new thing is how the token is obtained.
///
/// The six-condition gate lives in [`crate::local_session::evaluate`] (pure,
/// unit-tested per branch). Every failure returns the SAME 403 body: an
/// off-loopback prober must not be able to learn the edition, the switch
/// state, or which condition it tripped — same rule as
/// `handle_first_run_status` never advertising `claimable` off-loopback.
///
/// One subtlety worth stating: the unclaimed bootstrap owner carries
/// `must_change_password = 1`, and `authenticate_jwt` refuses *all* operations
/// while that flag is set — so a token issued without clearing it would be
/// dead on its very next request. The endpoint therefore performs an implicit
/// claim with a random password it immediately discards (§2.3). "No password
/// prompt" never becomes "empty password"; the operator can still set one of
/// their own later from account settings before exposing the port.
async fn handle_local_session(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    use crate::local_session;

    /// One uniform refusal — never says which condition failed.
    fn refused() -> axum::response::Response {
        (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "local auto-login unavailable"})),
        )
            .into_response()
    }

    if !server_mfa::legacy_token_allowed(&state).await { return refused(); }
    let enabled = local_session::auto_login_enabled(&state.home_dir);
    let is_personal = state.handler.resolve_edition_profile().await.is_personal();
    let origin_allowed = origin_is_allowed(&headers);

    if let Err(denial) = local_session::evaluate(
        enabled,
        is_personal,
        addr.ip().is_loopback(),
        origin_allowed,
        &headers,
    ) {
        // Local-only diagnostic; the client learns nothing from it.
        tracing::debug!(reason = denial.as_str(), "local session refused");
        return refused();
    }

    // Implicit claim — single-shot and atomic inside the DB (a racing claim
    // affects zero rows). `Ok(false)` just means someone else claimed first,
    // which is exactly as good for us.
    if state.user_db.is_unclaimed_default_admin() {
        if let Err(e) = state.user_db.claim_default_admin_random() {
            error!("local session: implicit claim failed: {e}");
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to establish local session"})),
            )
                .into_response();
        }
    }

    let user = match state.user_db.get_bootstrap_owner() {
        Ok(Some(u)) => u,
        // No bootstrap owner (operator deleted it) — fall back to the
        // login page rather than inventing an identity.
        Ok(None) => return refused(),
        Err(e) => {
            error!("local session: admin lookup failed: {e}");
            return refused();
        }
    };

    // Fail closed on the same two conditions `authenticate_jwt` enforces, so we
    // never hand out a token that would be rejected on its next use.
    if user.status != duduclaw_auth::UserStatus::Active || user.must_change_password {
        return refused();
    }

    let now = chrono::Utc::now().timestamp();
    let policy = crate::auth_config::load_from_home(&state.home_dir);
    let label = crate::auth_config::user_agent_label(&headers);
    let client_ip_str = crate::auth_config::trusted_client_ip(addr, &headers).to_string();
    let tokens = match state.user_db.api_session_issue_local(
        &user.id,
        user.credential_epoch,
        duduclaw_auth::api_refresh::ApiSessionMeta {
            label: &label,
            ip: Some(&client_ip_str),
            now,
        },
        &policy,
        |current, access, sid| {
            crate::auth_config::issue_access_with_policy(
                &state.jwt_config,
                &policy,
                current,
                access,
                sid,
                now,
                None,
            )
        },
    ) {
        Ok(t) => t,
        Err(e) => {
            error!("local session: failed to issue access token: {e}");
            return refused();
        }
    };

    let _ = state.user_db.update_last_login(&user.id);
    // Attributed to the real user id - the reason plan A was chosen over
    // synthesising an `admin_fallback` context whose audit rows read "system".
    let ip_str = addr.ip().to_string();
    let _ = state.user_db.log_action(
        Some(&user.id),
        "login_local_auto",
        None,
        None,
        Some(&ip_str),
    );

    crate::auth_config::no_store_json(
        axum::http::StatusCode::OK,
        crate::auth_config::session_payload(&tokens, &user),
    )
}

/// Built-in loopback origins that are always allowed for the local dashboard,
/// independent of any operator configuration.
const BUILTIN_ALLOWED_ORIGINS: &[&str] = &["localhost", "127.0.0.1", "[::1]"];

/// Operator-configured *extra* allowed origins (config.toml
/// `[gateway] allowed_origins` merged with the `DUDUCLAW_ALLOWED_ORIGINS` env).
/// Stored normalized to the `host[:port]` form `origin_host_matches` expects.
/// Empty (the default) => behaviour is byte-identical to loopback-only.
///
/// Wrapped in an `RwLock` so the dashboard (`system.update_config`) can hot-apply
/// a new allowlist without a gateway restart: `origin_is_allowed` takes a read
/// lock per request, [`set_allowed_origins`] takes the write lock. The read cost
/// is a single uncontended lock acquisition on the WS-upgrade path.
static ALLOWED_ORIGINS: std::sync::OnceLock<std::sync::RwLock<Vec<String>>> =
    std::sync::OnceLock::new();

/// Lazily-initialized backing cell for [`ALLOWED_ORIGINS`]. Starts empty
/// (loopback-only) until [`init_allowed_origins`] runs at startup.
fn allowed_origins_cell() -> &'static std::sync::RwLock<Vec<String>> {
    ALLOWED_ORIGINS.get_or_init(|| std::sync::RwLock::new(Vec::new()))
}

/// Read + normalize the `DUDUCLAW_ALLOWED_ORIGINS` env entries (comma-separated).
/// Re-read on every hot-update so a dashboard save never drops env-provided
/// origins (the UI only ever knows about the config.toml portion).
fn env_allowed_origins() -> Vec<String> {
    std::env::var("DUDUCLAW_ALLOWED_ORIGINS")
        .ok()
        .map(|v| v.split(',').filter_map(normalize_origin_entry).collect())
        .unwrap_or_default()
}

/// Normalize a user-supplied origin allowlist entry into the `host[:port]`
/// form `origin_host_matches` expects: trim, strip a leading scheme
/// (`http://` / `https://` / `ws://` / `wss://`, case-insensitive), strip a
/// trailing `/`. Returns `None` for entries that are empty after cleaning.
/// No wildcard support — each entry is an exact host or host:port.
pub(crate) fn normalize_origin_entry(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let mut start = 0;
    for scheme in ["http://", "https://", "ws://", "wss://"] {
        if lower.starts_with(scheme) {
            start = scheme.len();
            break;
        }
    }
    let cleaned = trimmed[start..].trim_end_matches('/').trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

/// Install the operator-configured extra allowed origins once at startup.
/// `raw` is the already-merged config.toml + env list from the CLI. Raw entries
/// are normalized (see [`normalize_origin_entry`]) and empties dropped. Returns
/// the normalized list so the caller can log it.
pub(crate) fn init_allowed_origins(raw: Vec<String>) -> Vec<String> {
    let normalized: Vec<String> = raw
        .iter()
        .filter_map(|s| normalize_origin_entry(s))
        .collect();
    *allowed_origins_cell().write().unwrap() = normalized.clone();
    normalized
}

/// Hot-apply a new operator allowlist from the given config.toml `[gateway]
/// allowed_origins` entries — used by `system.update_config` so a dashboard save
/// takes effect immediately (no restart). The `DUDUCLAW_ALLOWED_ORIGINS` env
/// entries are re-merged so a UI save never drops env-provided origins. Entries
/// are normalized, empties dropped, deduped (config first, then env). Returns the
/// resulting live list.
pub(crate) fn set_allowed_origins(config_entries: Vec<String>) -> Vec<String> {
    remembered_sessions::set_origins(&config_entries, None);
    let mut merged: Vec<String> = config_entries
        .iter()
        .filter_map(|s| normalize_origin_entry(s))
        .collect();
    for e in env_allowed_origins() {
        if !merged.contains(&e) {
            merged.push(e);
        }
    }
    *allowed_origins_cell().write().unwrap() = merged.clone();
    merged
}

/// The operator-configured extra allowed origins (normalized `host[:port]`),
/// as currently applied. Used by the remote MCP sign-in to decide which
/// dashboard origins may receive an OAuth redirect.
pub(crate) fn allowed_origins_snapshot() -> Vec<String> {
    allowed_origins_cell()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Whether the request's `Origin` is an allowed dashboard origin.
///
/// HS3/C5: uses exact authority matching (any port on the built-in loopback
/// hosts + any operator-configured `allowed_origins`). Absent Origin
/// (non-browser clients like curl/SDK) is allowed. Rejects suffix-attack
/// origins such as `http://localhost.evil.com`.
pub(crate) fn origin_is_allowed(headers: &axum::http::HeaderMap) -> bool {
    let guard = allowed_origins_cell().read().unwrap();
    origin_is_allowed_with(headers, guard.as_slice())
}

/// Testable core of [`origin_is_allowed`]: matches against the built-in
/// loopback origins plus the given `extra` list (already normalized to
/// `host[:port]`), without touching the process-wide `OnceLock`.
pub(crate) fn origin_is_allowed_with(headers: &axum::http::HeaderMap, extra: &[String]) -> bool {
    match headers.get("origin").and_then(|v| v.to_str().ok()) {
        None => true,
        Some(origin) => {
            let mut allowed: Vec<&str> = BUILTIN_ALLOWED_ORIGINS.to_vec();
            allowed.extend(extra.iter().map(String::as_str));
            duduclaw_core::origin_host_matches(origin, &allowed)
        }
    }
}

/// `GET /api/v1/status/employees` (RM-064) — see `crate::external_status`.
async fn handle_external_status(
    State(state): State<Arc<AppState>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    crate::external_status::serve(&state.handler, &state.user_db, &state.home_dir, request).await
}

/// Extract Bearer token from Authorization header.
fn extract_bearer_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

// ── Dashboard file panel (WP1.4, I-4 search extension) ───────────
//
// Two Bearer-JWT-gated endpoints let the dashboard list and download the
// documents an AI staff member produced/received under its attachments dir:
//   GET /api/files?agent=<id>                     → JSON {"files": [...]}
//   GET /api/files/download?agent=<id>&name=<f>   → streamed file
// When `agent` is omitted both fall back to the shared `<home>/attachments/`.
// Path safety lives in `crate::files_api` (allowlist + canonicalize
// containment, fail-closed); see its unit tests.
//
// I-4 ("產物與檔案"): `GET /api/files` additionally accepts, all optional
// and AND-combined, applied AFTER provenance is attached so `q` can match
// the ledger's display name / origin too:
//   q=<text>        search: archived name / display name / origin
//   task_id=<id>    filter to files the I-2b ledger ties to this task
//   since=<ms>      inclusive lower bound on mtime, Unix epoch ms
//   until=<ms>      inclusive upper bound on mtime, Unix epoch ms
// The response shape is unchanged (`{"files": [...]}`) — these only narrow
// which rows are included, never add new top-level fields.

/// Refuse a REST caller whose account still carries `must_change_password`.
///
/// `authenticate_jwt` used to refuse such a caller outright (see its own doc
/// comment / `jwt_account_gate`), which fail-closed every REST route right
/// along with the WS handshake. Now that it authenticates a flagged account
/// instead of erroring, each REST helper below calls this immediately after
/// `authenticate_jwt` succeeds so the pre-fix fail-closed behaviour is
/// preserved for every route except the one that is deliberately exempt:
/// `POST /api/change-password` (`handle_change_password`) does not call
/// `authenticate_jwt` at all, precisely so a flagged account can still reach
/// it. This mirrors `handlers.rs::is_password_change_allowlisted` on the WS
/// RPC side and shares its machine-readable error code.
fn require_password_changed(ctx: &UserContext) -> Result<(), axum::response::Response> {
    if ctx.must_change_password {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "password change required before any operation",
                "code": crate::handlers::MUST_CHANGE_PASSWORD_ERROR_CODE,
            })),
        )
            .into_response());
    }
    Ok(())
}

/// Authenticate a file request and authorize it for the requested `agent`,
/// mirroring the per-agent fail-closed gate the dashboard RPC layer applies.
///
/// The JWT is taken from the `Authorization` header OR the `token_query`
/// (browser preview/download links can't set a header). Then:
///   - `Some(agent)` → the user must be able to access that agent
///     (`can_access_agent`; admins pass all).
///   - `None` (shared `<home>/attachments/` bucket) → admin only — the shared
///     bucket belongs to no single agent, so non-admins (who are scoped to
///     their bound agents) are denied.
///
/// Returns an `into_response()`-ready 401/403 on failure.
fn authorize_file_access(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    token_query: Option<&str>,
    agent: Option<&str>,
) -> Result<UserContext, axum::response::Response> {
    let unauthorized = || {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid or expired token" })),
        )
            .into_response()
    };
    let token = extract_bearer_token(headers)
        .or(token_query)
        .ok_or_else(unauthorized)?;
    // The token proves identity only. Like RPC live_context, rebuild all
    // authority from one current users.db snapshot, never JWT bindings.
    // This also refuses inactive users and database errors without a fallback.
    let authenticated = if duduclaw_auth::member_keys::is_member_key(token) {
        if extract_bearer_token(headers) != Some(token) { return Err(unauthorized()); }
        let ctx = crate::member_keys::authenticate(&state.home_dir, &state.user_db, token).map_err(|_| unauthorized())?;
        crate::member_keys::record_call(&state.home_dir, &state.user_db, &ctx, "http.attachments", true)
            .map_err(member_http_error)?;
        ctx
    } else { authenticate_jwt(state, token).map_err(|_| unauthorized())? };
    let mut ctx = crate::machine_employee::live_user_context(state.handler.home_dir(), &state.user_db, &authenticated.user_id)
        .map_err(|_| unauthorized())?
        .ok_or_else(unauthorized)?;
    if !duduclaw_auth::mfa::credential_epoch_matches(authenticated.credential_epoch, ctx.credential_epoch) {
        return Err(unauthorized());
    }
    if authenticated.member_key_id.is_some() && ctx.is_admin() { return Err(unauthorized()); }
    ctx.origin = if authenticated.member_key_id.is_some() {
        duduclaw_auth::acl::ContextOrigin::MemberKey
    } else { authenticated.origin };
    ctx.member_key_id = authenticated.member_key_id;
    require_password_changed(&ctx)?;

    let allowed = match agent {
        Some(a) => ctx.can_access_agent(a),
        None => ctx.is_admin(),
    };
    if !allowed {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "access denied" })),
        )
            .into_response());
    }
    Ok(ctx)
}

/// This gateway has instance-wide admin roles but no tenant claim in its JWT.
/// Causal curation and Decision Lab are therefore admin-only; their requested
/// tenant and ACL values are exact store selectors, not credentials. A future
/// multi-tenant endpoint must bind them to an authenticated tenant identity
/// before widening access.
fn authorize_causal_admin(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<UserContext, axum::response::Response> {
    if !origin_is_allowed(headers) {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "origin not allowed" })),
        )
            .into_response());
    }
    let unauthorized = || {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid or expired token" })),
        )
            .into_response()
    };
    let token = extract_bearer_token(headers).ok_or_else(unauthorized)?;
    let ctx = authenticate_jwt(state, token).map_err(|_| unauthorized())?;
    require_password_changed(&ctx)?;
    if !ctx.is_admin() {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "admin role required" })),
        )
            .into_response());
    }
    Ok(ctx)
}

/// Admin HTTP gate for `/api/google/onboarding/*` REST JSON endpoints.
/// Enforces Origin allowlist, Bearer JWT, completed password change, Admin role,
/// and refuses member API keys (fail closed).
pub(crate) fn authorize_google_onboarding_admin(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<UserContext, axum::response::Response> {
    if !origin_is_allowed(headers) {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": { "code": "origin_not_allowed", "message": "來源網址不在允許清單中。" }
            })),
        )
            .into_response());
    }
    let unauthorized = || {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "ok": false,
                "error": { "code": "unauthorized", "message": "請重新登入後再操作。" }
            })),
        )
            .into_response()
    };
    let token = extract_bearer_token(headers).ok_or_else(unauthorized)?;
    let ctx = authenticate_jwt(state, token).map_err(|_| unauthorized())?;
    if ctx.must_change_password {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": {
                    "code": crate::handlers::MUST_CHANGE_PASSWORD_ERROR_CODE,
                    "message": "請先變更密碼後再設定 Google 連線。"
                }
            })),
        )
            .into_response());
    }
    if ctx.member_key_id.is_some() {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": { "code": "dashboard_session_required", "message": "請從控制台登入後再設定 Google 連線，不可使用 API 金鑰。" }
            })),
        )
            .into_response());
    }
    if !ctx.is_admin() {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": { "code": "admin_required", "message": "請以管理員帳號登入後再設定 Google 連線。" }
            })),
        )
            .into_response());
    }
    Ok(ctx)
}

/// v1.81 P1g: the HTTP answer for a route naming another person's Personal
/// employee (no step-up path over plain HTTP: owner only). Same text as an
/// unknown / inaccessible employee.
fn personal_http_refusal() -> axum::response::Response {
    (
        axum::http::StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": "access denied" })),
    )
        .into_response()
}

fn causal_store_response(
    result: Result<Result<serde_json::Value, CausalStoreError>, tokio::task::JoinError>,
) -> axum::response::Response {
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => match error {
            CausalStoreError::InvalidInput => (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            CausalStoreError::NotFound => (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            CausalStoreError::Conflict | CausalStoreError::MissingSupport => (
                axum::http::StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            // W2-B: fence contention is transient, not malformed input.
            CausalStoreError::Busy => (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            CausalStoreError::Sqlite(_) | CausalStoreError::Io(_) => {
                warn!(error = %error, "causal curation store failed");
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "causal curation unavailable" })),
                )
                    .into_response()
            }
        },
        Err(error) => {
            warn!(error = %error, "causal curation task failed");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "causal curation unavailable" })),
            )
                .into_response()
        }
    }
}

fn decision_store_response(
    result: Result<Result<serde_json::Value, DecisionStoreError>, tokio::task::JoinError>,
) -> axum::response::Response {
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => match error {
            DecisionStoreError::Invalid
            | DecisionStoreError::TooLarge
            | DecisionStoreError::Json(_)
            | DecisionStoreError::Simulation(_)
            | DecisionStoreError::Event(_)
            | DecisionStoreError::Empirical(_)
            | DecisionStoreError::PolicySweep(_)
            | DecisionStoreError::Observation(_)
            | DecisionStoreError::SlaHoldout(_) => (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            DecisionStoreError::NotFound
            | DecisionStoreError::Causal(CausalStoreError::NotFound) => (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            DecisionStoreError::VersionConflict | DecisionStoreError::ReviewDenied => (
                axum::http::StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            DecisionStoreError::Revoked => (
                axum::http::StatusCode::GONE,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            DecisionStoreError::CausalStoreRequired => (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
            DecisionStoreError::Corrupt
            | DecisionStoreError::Causal(_)
            | DecisionStoreError::Ccr(_)
            | DecisionStoreError::Sqlite(_)
            | DecisionStoreError::Io(_)
            | DecisionStoreError::ReviewBroker(_) => {
                warn!(error = %error, "decision dashboard store failed");
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "decision dashboard unavailable" })),
                )
                    .into_response()
            }
        },
        Err(error) => {
            warn!(error = %error, "decision dashboard worker failed");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "decision dashboard unavailable" })),
            )
                .into_response()
        }
    }
}

fn synthetic_adapter_response(
    result: Result<Result<serde_json::Value, SyntheticAdapterError>, tokio::task::JoinError>,
) -> axum::response::Response {
    decision_store_response(result.map(|result| {
        result.map_err(|error| match error {
            SyntheticAdapterError::Invalid => DecisionStoreError::Invalid,
            SyntheticAdapterError::NotFound => DecisionStoreError::NotFound,
            SyntheticAdapterError::Conflict => DecisionStoreError::VersionConflict,
            SyntheticAdapterError::Decision(error) => error,
            SyntheticAdapterError::Causal(error) => DecisionStoreError::Causal(error),
            SyntheticAdapterError::Json(error) => DecisionStoreError::Json(error),
            SyntheticAdapterError::Sqlite(error) => DecisionStoreError::Sqlite(error),
            SyntheticAdapterError::Lifecycle(error) => match error {
                crate::connector_lifecycle::LifecycleError::Invalid => DecisionStoreError::Invalid,
                crate::connector_lifecycle::LifecycleError::NotFound => {
                    DecisionStoreError::NotFound
                }
                crate::connector_lifecycle::LifecycleError::Conflict => {
                    DecisionStoreError::VersionConflict
                }
                crate::connector_lifecycle::LifecycleError::Stale => DecisionStoreError::Revoked,
                crate::connector_lifecycle::LifecycleError::Causal(error) => {
                    DecisionStoreError::Causal(error)
                }
                crate::connector_lifecycle::LifecycleError::Decision(error) => error,
                crate::connector_lifecycle::LifecycleError::Sqlite(error) => {
                    DecisionStoreError::Sqlite(error)
                }
            },
        })
    }))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CcrDashboardQuery {
    tenant_id: String,
}

/// Recorded evidence is evaluated in memory and scoped to the selected
/// dashboard tenant. The evaluator is shared with `ccr-compare-replay`.
async fn handle_ccr_replay(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CcrDashboardQuery>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    if body.len() > crate::ccr_replay::MAX_REPLAY_INPUT_BYTES {
        return (
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({"error": "replay evidence exceeds 16 MB"})),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(move || {
        crate::ccr_replay::evaluate_replay_bytes(&body, Some(&query.tenant_id))
    })
    .await
    {
        Ok(Ok(report)) => Json(report).into_response(),
        Ok(Err(_)) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid replay evidence or tenant scope"})),
        )
            .into_response(),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "CCR replay unavailable"})),
        )
            .into_response(),
    }
}

async fn handle_ccr_dashboard(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CcrDashboardQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let home = state.home_dir.clone();
    match tokio::task::spawn_blocking(move || {
        crate::ccr_dashboard::CcrDashboardStore::from_home(&home).snapshot(&query.tenant_id)
    })
    .await
    {
        Ok(Ok(snapshot)) => Json(snapshot).into_response(),
        Ok(Err(crate::ccr_dashboard::CcrDashboardError::InvalidScope)) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid tenant selector" })),
        )
            .into_response(),
        Ok(Err(crate::ccr_dashboard::CcrDashboardError::Unavailable)) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "CCR dashboard unavailable" })),
        )
            .into_response(),
        Ok(Err(crate::ccr_dashboard::CcrDashboardError::InvalidState)) | Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "CCR dashboard unavailable" })),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionOverviewQuery {
    tenant_id: String,
    acl: String,
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionTicketSourcesScrubRequest {
    tenant_id: String,
    acl: String,
}

async fn handle_decision_overview(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let query = match decision_overview_query(raw_query.as_deref()) {
        Ok(query) => query,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::new(db);
            let scope = DecisionScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            Ok(serde_json::to_value(
                store.dashboard_overview(&scope, query.limit.unwrap_or(50))?,
            )?)
        })
        .await,
    )
}

async fn handle_decision_ticket_sources_scrub(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionTicketSourcesScrubRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::new(db);
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let scrubbed = store.scrub_expired_ticket_sources(&scope)?;
            let overview = store.dashboard_overview(&scope, 50)?;
            Ok(serde_json::json!({ "scrubbed": scrubbed, "overview": overview }))
        })
        .await,
    )
}

/// X1 方案 1 — run one task-board → decision-twin period on demand.
///
/// Admin-only (same gate as every other decision route). The body may override
/// this run's queue and horizon; everything else (tenant, ACL, retention,
/// the fixed "+1 agent" alternative) comes from `config.toml [decision]`, so
/// an operator cannot mint a pilot under an arbitrary scope through this
/// endpoint.
#[derive(serde::Deserialize, Default)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields, default)]
struct DecisionTaskBoardExportRequest {
    /// Agent id, or `all` for the whole board. Omitted ⇒ the configured queue.
    queue: Option<String>,
    /// Complete UTC days in the window. Omitted ⇒ the configured horizon.
    horizon_days: Option<usize>,
}

async fn handle_decision_task_board_export(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    // An empty body means "use the configured defaults".
    let request: DecisionTaskBoardExportRequest = if body.is_empty() {
        DecisionTaskBoardExportRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(request) => request,
            Err(_) => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error":"invalid task board export request"})),
                )
                    .into_response();
            }
        }
    };
    let home = state.home_dir.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut config = crate::decision_task_board_shadow::TaskBoardShadowConfig::from_home(&home);
        if let Some(queue) = request.queue {
            let queue = queue.trim().to_owned();
            if queue.is_empty() || queue.len() > 96 {
                return Err("invalid queue".to_string());
            }
            config.queue = queue;
        }
        if let Some(days) = request.horizon_days {
            if !(1..=366).contains(&days) {
                return Err("horizon_days must be 1..=366".to_string());
            }
            config.horizon_days = days;
        }
        crate::decision_task_board_shadow::run_once(&home, &config)
    })
    .await;
    match result {
        Ok(Ok(run)) => Json(run).into_response(),
        Ok(Err(error)) => (
            axum::http::StatusCode::BAD_REQUEST,
            // The message is built from our own strings and store errors —
            // no ticket text or task title ever reaches it.
            Json(serde_json::json!({"error": duduclaw_core::truncate_bytes(&error, 240)})),
        )
            .into_response(),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":"task board export failed"})),
        )
            .into_response(),
    }
}

/// X1 方案 4 — build a decision-twin pilot export from an Odoo helpdesk or
/// project queue. Returns the export JSON; importing it is a separate,
/// deliberate step (`/api/decision/import-pilot` or `decision-import-pilot`).
#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionOdooExportRequest {
    agent_id: String,
    #[serde(default)]
    profile: Option<String>,
    /// `helpdesk.ticket` (EE) or `project.task` (CE).
    model: String,
    /// Team id (helpdesk) or project id (project tasks).
    queue: i64,
    since_utc: String,
    until_utc: String,
    horizon_days: usize,
}

async fn handle_decision_odoo_export(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionOdooExportRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"invalid odoo export request"})),
            )
                .into_response();
        }
    };
    match crate::decision_odoo_export::export_for_agent(
        &state.home_dir,
        &request.agent_id,
        request.profile.as_deref(),
        &crate::decision_odoo_export::OdooExportRequest {
            model: request.model,
            queue: request.queue,
            since_utc: request.since_utc,
            until_utc: request.until_utc,
            horizon_days: request.horizon_days,
        },
    )
    .await
    {
        Ok(export) => Json(export).into_response(),
        Err(error) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": duduclaw_core::truncate_bytes(&error, 240)})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionCatalogQuery {
    tenant_id: String,
    acl: String,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionShadowMonitorQuery {
    tenant_id: String,
    acl: String,
    policy_id: String,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionEngineeringValidationRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionForecastValidationRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    baseline_scenario_id: String,
    alternative_scenario_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionModelCandidateCreateRequest {
    tenant_id: String,
    acl: String,
    candidate_id: String,
    screen_replay_hash: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionModelCandidateLoadRequest {
    tenant_id: String,
    acl: String,
    candidate_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionModelCandidateCompareRequest {
    tenant_id: String,
    acl: String,
    candidate_id: String,
    target_snapshot_id: String,
    scenario_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionModelCandidateLoadRunRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionModelCandidateScoreRequest {
    tenant_id: String,
    acl: String,
    comparison_run_hash: String,
    outcome_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionModelCandidateLoadScoreRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionOutcomeFitCreateRequest {
    tenant_id: String,
    acl: String,
    fit_id: String,
    outcome_id: String,
    min_saturated_days: usize,
    training_days: usize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionOutcomeFitLoadRequest {
    tenant_id: String,
    acl: String,
    fit_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionOutcomeScreenSaveRequest {
    tenant_id: String,
    acl: String,
    fit_id: String,
    min_saturated_days: usize,
    min_holdout_days: usize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionOutcomeScreenLoadRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionOutcomeScreenReviewRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
    summary: String,
    ttl_seconds: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionOutcomeScreenReviewStatusRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
    approval_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowPolicyCreateRequest {
    tenant_id: String,
    acl: String,
    policy_id: String,
    source_lineage: String,
    queue_id: String,
    effective_from_utc: String,
    effective_until_utc: String,
    issue_deadline_seconds: u32,
    min_training_days: usize,
    min_saturated_days: usize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowPolicyIdRequest {
    tenant_id: String,
    acl: String,
    policy_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowForecastCreateRequest {
    tenant_id: String,
    acl: String,
    forecast_id: String,
    policy_id: String,
    target_day_utc: String,
    known: KnownDayInputs,
    training_artifact_id: Option<String>,
    training_source_json: Option<String>,
    retention_until_utc: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowForecastIdRequest {
    tenant_id: String,
    acl: String,
    forecast_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowScoreCreateRequest {
    tenant_id: String,
    acl: String,
    score_id: String,
    forecast_id: String,
    observation_artifact_id: Option<String>,
    observation_source_json: Option<String>,
    retention_until_utc: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowScoreIdRequest {
    tenant_id: String,
    acl: String,
    score_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowScreenCriteriaRequest {
    tenant_id: String,
    acl: String,
    policy_id: String,
    min_complete_days: usize,
    min_fixed_coverage_bps: u16,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowScreenLoadRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowScreenReviewRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
    summary: String,
    ttl_seconds: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowScreenReviewStatusRequest {
    tenant_id: String,
    acl: String,
    replay_hash: String,
    approval_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowSlaForecastCreateRequest {
    tenant_id: String,
    acl: String,
    sla_id: String,
    forecast_id: String,
    model_version: String,
    opening_artifact_id: Option<String>,
    opening_source_json: Option<String>,
    retention_until_utc: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowSlaForecastIdRequest {
    tenant_id: String,
    acl: String,
    sla_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowSlaScoreCreateRequest {
    tenant_id: String,
    acl: String,
    score_id: String,
    sla_forecast_id: String,
    aggregate_score_id: String,
    observation_artifact_id: Option<String>,
    observation_source_json: Option<String>,
    retention_until_utc: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowSlaScoreIdRequest {
    tenant_id: String,
    acl: String,
    score_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionShadowSlaForecastScoreRequest {
    tenant_id: String,
    acl: String,
    sla_forecast_id: String,
}

/// Ticket-SLA source bodies carry a full opening or day-end ticket export, so
/// they use their own limit instead of the 16 KiB decision-model request cap.
fn parse_shadow_sla_source_request<T: serde::de::DeserializeOwned>(
    body: &Bytes,
) -> Result<T, axum::response::Response> {
    if body.len() > MAX_SHADOW_SLA_SOURCE_BODY_BYTES {
        return Err((
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": "ticket-SLA shadow source request exceeds size limit" })),
        )
            .into_response());
    }
    serde_json::from_slice(body).map_err(|_| {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid decision model request" })),
        )
            .into_response()
    })
}

/// Mirrors the 16 KiB `DefaultBodyLimit` on the decision routes. The limit is
/// checked again in the parser because the parser, not the layer, is what runs
/// after authorization.
const MAX_DECISION_MODEL_REQUEST_BYTES: usize = 16 * 1024;
/// Empirical resampling carries a larger sampling plan; its route allows
/// 32 KiB.
const MAX_DECISION_RESAMPLING_REQUEST_BYTES: usize = 32 * 1024;
/// A decision query is at most three short scope fields and a limit.
const MAX_DECISION_QUERY_BYTES: usize = 2 * 1024;

/// Decision requests are read as `Bytes` and deserialized only *after*
/// `authorize_causal_admin`. Axum's `Json<T>` extractor runs before the
/// handler body, so its rejection text (`unknown field ...`, `invalid type:
/// ... expected ...`) let an unauthenticated caller map an admin-only schema
/// and see its own input echoed back. Every decision handler goes through one
/// of these two helpers instead.
fn parse_decision_request_within<T: serde::de::DeserializeOwned>(
    body: &Bytes,
    max_bytes: usize,
) -> Result<T, axum::response::Response> {
    if body.len() > max_bytes {
        return Err((
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": "decision model request exceeds size limit" })),
        )
            .into_response());
    }
    serde_json::from_slice(body).map_err(|_| {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid decision model request" })),
        )
            .into_response()
    })
}

fn parse_decision_model_request<T: serde::de::DeserializeOwned>(
    body: &Bytes,
) -> Result<T, axum::response::Response> {
    parse_decision_request_within(body, MAX_DECISION_MODEL_REQUEST_BYTES)
}

/// Query strings parsed after authorization, for the same reason as
/// [`parse_decision_request_within`]: `Query<T>` would reject (and name the
/// expected fields) before the handler checks admin rights.
struct DecisionQueryPairs(std::collections::BTreeMap<String, String>);

impl DecisionQueryPairs {
    fn parse(raw: Option<&str>) -> Result<Self, axum::response::Response> {
        let raw = raw.unwrap_or_default();
        if raw.len() > MAX_DECISION_QUERY_BYTES {
            return Err((
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({ "error": "decision query exceeds size limit" })),
            )
                .into_response());
        }
        let mut pairs = std::collections::BTreeMap::new();
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            // A repeated key is ambiguous, never "last one wins".
            if pairs.insert(key.into_owned(), value.into_owned()).is_some() {
                return Err(decision_query_error());
            }
        }
        Ok(Self(pairs))
    }

    fn required(&mut self, key: &str) -> Result<String, axum::response::Response> {
        self.0.remove(key).ok_or_else(decision_query_error)
    }

    fn optional_usize(&mut self, key: &str) -> Result<Option<usize>, axum::response::Response> {
        match self.0.remove(key) {
            None => Ok(None),
            Some(value) => value.parse().map(Some).map_err(|_| decision_query_error()),
        }
    }

    /// Mirror `deny_unknown_fields`: a key nobody consumed is a request the
    /// caller did not mean, not a key to ignore.
    fn finish(self) -> Result<(), axum::response::Response> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(decision_query_error())
        }
    }
}

fn decision_query_error() -> axum::response::Response {
    (
        axum::http::StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": "invalid decision query" })),
    )
        .into_response()
}

fn decision_overview_query(
    raw: Option<&str>,
) -> Result<DecisionOverviewQuery, axum::response::Response> {
    let mut pairs = DecisionQueryPairs::parse(raw)?;
    let query = DecisionOverviewQuery {
        tenant_id: pairs.required("tenant_id")?,
        acl: pairs.required("acl")?,
        limit: pairs.optional_usize("limit")?,
    };
    pairs.finish()?;
    Ok(query)
}

fn decision_catalog_query(
    raw: Option<&str>,
) -> Result<DecisionCatalogQuery, axum::response::Response> {
    let mut pairs = DecisionQueryPairs::parse(raw)?;
    let query = DecisionCatalogQuery {
        tenant_id: pairs.required("tenant_id")?,
        acl: pairs.required("acl")?,
    };
    pairs.finish()?;
    Ok(query)
}

fn decision_shadow_monitor_query(
    raw: Option<&str>,
) -> Result<DecisionShadowMonitorQuery, axum::response::Response> {
    let mut pairs = DecisionQueryPairs::parse(raw)?;
    let query = DecisionShadowMonitorQuery {
        tenant_id: pairs.required("tenant_id")?,
        acl: pairs.required("acl")?,
        policy_id: pairs.required("policy_id")?,
    };
    pairs.finish()?;
    Ok(query)
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionEmpiricalScreenRequest {
    resource_plan: StaffingResourcePlan,
    criteria: JointRiskScreenCriteria,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionEmpiricalResamplingRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    baseline_scenario_id: String,
    alternative_scenario_id: String,
    training_days: usize,
    min_saturated_days: usize,
    runs: usize,
    arrival_block_days: usize,
    sampling_mode: EmpiricalSamplingMode,
    capacity_fallback_range: Option<BoundedCount>,
    max_final_backlog: u64,
    max_staff_cost_cents: u64,
    min_sla_resolved: Option<u64>,
    screen: Option<DecisionEmpiricalScreenRequest>,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionSyntheticPilotRequest {
    tenant_id: String,
    acl: String,
    seed: u64,
    days: usize,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionSyntheticPilotLifecycleRequest {
    tenant_id: String,
    acl: String,
    seed: u64,
    days: usize,
    kind: SyntheticLifecycleKind,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionCompareRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    baseline_scenario_id: String,
    alternative_scenario_id: String,
    empirical_run_id: Option<String>,
    policy_screen_hash: Option<String>,
    baseline_event_replay_hash: Option<String>,
    alternative_event_replay_hash: Option<String>,
    sla_holdout_id: Option<String>,
    forecast_validation_id: Option<String>,
    #[serde(default)]
    effect_ids: Vec<String>,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionEventCompareRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    baseline_scenario_id: String,
    alternative_scenario_id: String,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionReplayRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    scenario_id: String,
    expected_hash: String,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionPilotReviewRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    scenario_id: String,
    expected_hash: String,
    summary: String,
    ttl_seconds: i64,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionPilotReviewStatusRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    scenario_id: String,
    expected_hash: String,
    approval_id: String,
}

async fn handle_decision_catalog(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let query = match decision_catalog_query(raw_query.as_deref()) {
        Ok(query) => query,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            Ok(serde_json::to_value(store.dashboard_catalog(&scope)?)?)
        })
        .await,
    )
}

async fn handle_decision_import_pilot(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    if body.len() > MAX_OPERATOR_IMPORT_BODY_BYTES {
        return (
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({"error":"pilot import exceeds size limit"})),
        )
            .into_response();
    }
    // A serde extraction error can echo an unrecognized attacker-supplied
    // field name. Keep all parse failures and ticket values out of responses.
    let request: OperatorPilotImportRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"invalid pilot import request"})),
            )
                .into_response();
        }
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            Ok(serde_json::to_value(
                store.import_operator_pilot(&request)?,
            )?)
        })
        .await,
    )
}

async fn handle_decision_shadow_monitor(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let query = match decision_shadow_monitor_query(raw_query.as_deref()) {
        Ok(query) => query,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            Ok(serde_json::to_value(
                store.dashboard_shadow_monitor(&scope, &query.policy_id)?,
            )?)
        })
        .await,
    )
}

async fn handle_decision_engineering_validation(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionEngineeringValidationRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let report = store.dashboard_synthetic_engineering_validation(
                &scope,
                &request.snapshot_id,
                &request.model_version,
            )?;
            Ok(serde_json::json!({ "report": report }))
        })
        .await,
    )
}

async fn handle_decision_forecast_validation(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionForecastValidationRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let report = store.dashboard_forecast_validation(
                &scope,
                &request.snapshot_id,
                &request.model_version,
                &request.baseline_scenario_id,
                &request.alternative_scenario_id,
            )?;
            Ok(serde_json::json!({ "report": report }))
        })
        .await,
    )
}

async fn handle_decision_model_candidate_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionModelCandidateCreateRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let candidate = store.dashboard_create_model_candidate(
                &scope,
                &request.candidate_id,
                &request.screen_replay_hash,
            )?;
            Ok(serde_json::json!({ "candidate": candidate }))
        })
        .await,
    )
}

async fn handle_decision_model_candidate_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionModelCandidateLoadRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let candidate = store.dashboard_load_model_candidate(&scope, &request.candidate_id)?;
            Ok(serde_json::json!({ "candidate": candidate }))
        })
        .await,
    )
}

async fn handle_decision_model_candidate_compare(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionModelCandidateCompareRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let run = store.dashboard_save_model_candidate_run(
                &scope,
                &request.candidate_id,
                &request.target_snapshot_id,
                &request.scenario_id,
            )?;
            Ok(serde_json::json!({ "run": run }))
        })
        .await,
    )
}

async fn handle_decision_model_candidate_load_run(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionModelCandidateLoadRunRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let run = store.dashboard_load_model_candidate_run(&scope, &request.replay_hash)?;
            Ok(serde_json::json!({ "run": run }))
        })
        .await,
    )
}

async fn handle_decision_model_candidate_score(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionModelCandidateScoreRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let score = store.dashboard_save_model_candidate_score(
                &scope,
                &request.comparison_run_hash,
                &request.outcome_id,
            )?;
            Ok(serde_json::json!({ "score": score }))
        })
        .await,
    )
}

async fn handle_decision_model_candidate_load_score(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionModelCandidateLoadScoreRequest = match parse_decision_model_request(&body)
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let score = store.dashboard_load_model_candidate_score(&scope, &request.replay_hash)?;
            Ok(serde_json::json!({ "score": score }))
        })
        .await,
    )
}

async fn handle_decision_outcome_fit_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionOutcomeFitCreateRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let fit = store.dashboard_create_outcome_fit(
                &scope,
                &request.fit_id,
                &request.outcome_id,
                request.min_saturated_days,
                request.training_days,
            )?;
            Ok(serde_json::json!({ "fit": fit }))
        })
        .await,
    )
}

async fn handle_decision_outcome_fit_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionOutcomeFitLoadRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let fit = store.dashboard_load_outcome_fit(&scope, &request.fit_id)?;
            Ok(serde_json::json!({ "fit": fit }))
        })
        .await,
    )
}

async fn handle_decision_outcome_screen_save(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionOutcomeScreenSaveRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let criteria = OutcomeModelReviewCriteria {
                min_saturated_days: request.min_saturated_days,
                min_holdout_days: request.min_holdout_days,
            };
            let screen = store.dashboard_save_outcome_screen(&scope, &request.fit_id, &criteria)?;
            Ok(serde_json::json!({ "screen": screen }))
        })
        .await,
    )
}

async fn handle_decision_outcome_screen_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionOutcomeScreenLoadRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let screen = store.dashboard_load_outcome_screen(&scope, &request.replay_hash)?;
            Ok(serde_json::json!({ "screen": screen }))
        })
        .await,
    )
}

async fn handle_decision_outcome_screen_review_request(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let admin = match authorize_causal_admin(&state, &headers) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let request: DecisionOutcomeScreenReviewRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.summary.trim().is_empty()
        || request.summary.len() > 240
        || !(1..=86_400).contains(&request.ttl_seconds)
    {
        return decision_store_response(Ok(Err(DecisionStoreError::Invalid)));
    }
    let home = state.home_dir.clone();
    let result = async {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let scope = DecisionScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        let summary = format!(
            "Inspect support outcome model screen {} in Decision Lab. {}",
            request.replay_hash,
            request.summary.trim(),
        );
        let link = store
            .request_outcome_model_review(
                &broker,
                &scope,
                &request.replay_hash,
                &admin.user_id,
                &summary,
                request.ttl_seconds,
            )
            .await?;
        let review = store
            .outcome_model_review_status(&broker, &scope, &link.approval_id, &request.replay_hash)
            .await?;
        Ok(serde_json::json!({ "review": review }))
    }
    .await;
    decision_store_response(Ok(result))
}

async fn handle_decision_outcome_screen_review_status(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionOutcomeScreenReviewStatusRequest =
        match parse_decision_model_request(&body) {
            Ok(request) => request,
            Err(response) => return response,
        };
    let home = state.home_dir.clone();
    let result = async {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let scope = DecisionScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        let review = store
            .outcome_model_review_status(
                &broker,
                &scope,
                &request.approval_id,
                &request.replay_hash,
            )
            .await?;
        Ok(serde_json::json!({ "review": review }))
    }
    .await;
    decision_store_response(Ok(result))
}

fn shadow_dashboard_response(
    result: Result<Result<serde_json::Value, DecisionStoreError>, tokio::task::JoinError>,
) -> axum::response::Response {
    // Source JSON field names may be operator-controlled. Do not echo parser
    // diagnostics into an HTTP response, even after admin authorization.
    decision_store_response(result.map(|result| {
        result.map_err(|error| match error {
            DecisionStoreError::Json(_) | DecisionStoreError::Observation(_) => {
                DecisionStoreError::Invalid
            }
            other => other,
        })
    }))
}

async fn shadow_dashboard_sync<T, F>(
    state: Arc<AppState>,
    headers: axum::http::HeaderMap,
    body: Bytes,
    action: F,
) -> axum::response::Response
where
    T: serde::de::DeserializeOwned + Send + 'static,
    F: FnOnce(DecisionStore, T) -> Result<serde_json::Value, DecisionStoreError> + Send + 'static,
{
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: T = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    shadow_dashboard_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            action(store, request)
        })
        .await,
    )
}

async fn handle_decision_shadow_policy_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowPolicyCreateRequest, _>(
        state,
        headers,
        body,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let policy = store.dashboard_create_shadow_policy(
                &scope,
                &request.policy_id,
                &request.source_lineage,
                &request.queue_id,
                &request.effective_from_utc,
                &request.effective_until_utc,
                request.issue_deadline_seconds,
                request.min_training_days,
                request.min_saturated_days,
            )?;
            Ok(serde_json::json!({"policy":policy}))
        },
    )
    .await
}

async fn handle_decision_shadow_policy_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowPolicyIdRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        Ok(serde_json::json!({"policy":store.dashboard_load_shadow_policy(&scope, &request.policy_id)?}))
    }).await
}

async fn handle_decision_shadow_forecast_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowForecastCreateRequest, _>(
        state,
        headers,
        body,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let forecast = store.dashboard_create_shadow_forecast(
                &scope,
                &request.forecast_id,
                &request.policy_id,
                &request.target_day_utc,
                request.known,
                request.training_artifact_id.as_deref(),
                request.training_source_json.as_deref(),
                request.retention_until_utc.as_deref(),
            )?;
            Ok(serde_json::json!({"forecast":forecast}))
        },
    )
    .await
}

async fn handle_decision_shadow_forecast_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowForecastIdRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        Ok(serde_json::json!({"forecast":store.dashboard_load_shadow_forecast(&scope, &request.forecast_id)?}))
    }).await
}

async fn handle_decision_shadow_score_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowScoreCreateRequest, _>(
        state,
        headers,
        body,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let score = store.dashboard_create_shadow_score(
                &scope,
                &request.score_id,
                &request.forecast_id,
                request.observation_artifact_id.as_deref(),
                request.observation_source_json.as_deref(),
                request.retention_until_utc.as_deref(),
            )?;
            Ok(serde_json::json!({"score":score}))
        },
    )
    .await
}

async fn handle_decision_shadow_score_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowScoreIdRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        Ok(serde_json::json!({"score":store.dashboard_load_shadow_score(&scope, &request.score_id)?}))
    }).await
}

async fn handle_decision_shadow_policy_assess(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowPolicyIdRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        Ok(serde_json::json!({"assessment":store.dashboard_assess_shadow_policy(&scope, &request.policy_id)?}))
    }).await
}

async fn handle_decision_shadow_screen_evaluate(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowScreenCriteriaRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        let criteria = ShadowReviewCriteria {
            min_complete_days: request.min_complete_days,
            min_fixed_coverage_bps: request.min_fixed_coverage_bps,
        };
        Ok(serde_json::json!({"screen":store.dashboard_evaluate_shadow_screen(&scope, &request.policy_id, &criteria)?}))
    }).await
}

async fn handle_decision_shadow_screen_save(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowScreenCriteriaRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        let criteria = ShadowReviewCriteria {
            min_complete_days: request.min_complete_days,
            min_fixed_coverage_bps: request.min_fixed_coverage_bps,
        };
        Ok(serde_json::json!({"screen":store.dashboard_save_shadow_screen(&scope, &request.policy_id, &criteria)?}))
    }).await
}

async fn handle_decision_shadow_screen_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_dashboard_sync::<DecisionShadowScreenLoadRequest, _>(state, headers, body, |store, request| {
        let scope = DecisionScope { tenant_id: request.tenant_id, acl: request.acl };
        Ok(serde_json::json!({"screen":store.dashboard_load_shadow_screen(&scope, &request.replay_hash)?}))
    }).await
}

async fn handle_decision_shadow_screen_review_request(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let admin = match authorize_causal_admin(&state, &headers) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let request: DecisionShadowScreenReviewRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.summary.trim().is_empty()
        || request.summary.len() > 240
        || !(1..=86_400).contains(&request.ttl_seconds)
    {
        return shadow_dashboard_response(Ok(Err(DecisionStoreError::Invalid)));
    }
    let home = state.home_dir.clone();
    let result = async {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let scope = DecisionScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        let summary = format!(
            "Inspect aggregate shadow screen {} in Decision Lab. {}",
            request.replay_hash,
            request.summary.trim(),
        );
        let link = store
            .request_shadow_screen_review(
                &broker,
                &scope,
                &request.replay_hash,
                &admin.user_id,
                &summary,
                request.ttl_seconds,
            )
            .await?;
        let review = store
            .shadow_screen_review_status(&broker, &scope, &link.approval_id, &request.replay_hash)
            .await?;
        Ok(serde_json::json!({"review":review}))
    }
    .await;
    shadow_dashboard_response(Ok(result))
}

async fn handle_decision_shadow_screen_review_status(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionShadowScreenReviewStatusRequest = match parse_decision_model_request(&body)
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let home = state.home_dir.clone();
    let result = async {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let scope = DecisionScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        let review = store
            .shadow_screen_review_status(
                &broker,
                &scope,
                &request.approval_id,
                &request.replay_hash,
            )
            .await?;
        Ok(serde_json::json!({"review":review}))
    }
    .await;
    shadow_dashboard_response(Ok(result))
}

/// SLA source validators parse operator-supplied exports; their diagnostics may
/// name a rejected field. Collapse every parse-shaped failure to `Invalid` so a
/// source field name or ticket identifier can never reach an HTTP response.
fn sla_shadow_dashboard_response(
    result: Result<Result<serde_json::Value, DecisionStoreError>, tokio::task::JoinError>,
) -> axum::response::Response {
    shadow_dashboard_response(result.map(|result| {
        result.map_err(|error| match error {
            DecisionStoreError::SlaHoldout(_) => DecisionStoreError::Invalid,
            other => other,
        })
    }))
}

async fn shadow_sla_dashboard_sync<T, F>(
    state: Arc<AppState>,
    headers: axum::http::HeaderMap,
    body: Bytes,
    large_source: bool,
    action: F,
) -> axum::response::Response
where
    T: serde::de::DeserializeOwned + Send + 'static,
    F: FnOnce(DecisionStore, T) -> Result<serde_json::Value, DecisionStoreError> + Send + 'static,
{
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let parsed = if large_source {
        parse_shadow_sla_source_request(&body)
    } else {
        parse_decision_model_request(&body)
    };
    let request: T = match parsed {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    sla_shadow_dashboard_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            action(store, request)
        })
        .await,
    )
}

async fn handle_decision_shadow_sla_forecast_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowSlaForecastCreateRequest, _>(
        state,
        headers,
        body,
        true,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let forecast = store.dashboard_create_shadow_sla_forecast(
                &scope,
                &request.sla_id,
                &request.forecast_id,
                &request.model_version,
                request.opening_artifact_id.as_deref(),
                request.opening_source_json.as_deref(),
                request.retention_until_utc.as_deref(),
            )?;
            Ok(serde_json::json!({ "sla_forecast": forecast }))
        },
    )
    .await
}

async fn handle_decision_shadow_sla_forecast_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowSlaForecastIdRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            Ok(serde_json::json!({
                "sla_forecast": store.dashboard_load_shadow_sla_forecast(&scope, &request.sla_id)?
            }))
        },
    )
    .await
}

async fn handle_decision_shadow_sla_score_create(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowSlaScoreCreateRequest, _>(
        state,
        headers,
        body,
        true,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let score = store.dashboard_create_shadow_sla_score(
                &scope,
                &request.score_id,
                &request.sla_forecast_id,
                &request.aggregate_score_id,
                request.observation_artifact_id.as_deref(),
                request.observation_source_json.as_deref(),
                request.retention_until_utc.as_deref(),
            )?;
            Ok(serde_json::json!({ "sla_score": score }))
        },
    )
    .await
}

async fn handle_decision_shadow_sla_score_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowSlaScoreIdRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            Ok(serde_json::json!({
                "sla_score": store.dashboard_load_shadow_sla_score(&scope, &request.score_id)?
            }))
        },
    )
    .await
}

async fn handle_decision_shadow_sla_score_load_current(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowSlaForecastScoreRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            Ok(serde_json::json!({
                "sla_score": store
                    .dashboard_load_current_shadow_sla_score(&scope, &request.sla_forecast_id)?
            }))
        },
    )
    .await
}

async fn handle_decision_shadow_sla_policy_assess(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowPolicyIdRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            Ok(serde_json::json!({
                "assessment": store.dashboard_assess_shadow_sla_policy(&scope, &request.policy_id)?
            }))
        },
    )
    .await
}

async fn handle_decision_sla_shadow_screen_evaluate(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowScreenCriteriaRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let criteria = ShadowReviewCriteria {
                min_complete_days: request.min_complete_days,
                min_fixed_coverage_bps: request.min_fixed_coverage_bps,
            };
            Ok(serde_json::json!({
                "screen": store.dashboard_evaluate_sla_shadow_screen(
                    &scope,
                    &request.policy_id,
                    &criteria,
                )?
            }))
        },
    )
    .await
}

async fn handle_decision_sla_shadow_screen_save(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowScreenCriteriaRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let criteria = ShadowReviewCriteria {
                min_complete_days: request.min_complete_days,
                min_fixed_coverage_bps: request.min_fixed_coverage_bps,
            };
            Ok(serde_json::json!({
                "screen": store.dashboard_save_sla_shadow_screen(
                    &scope,
                    &request.policy_id,
                    &criteria,
                )?
            }))
        },
    )
    .await
}

async fn handle_decision_sla_shadow_screen_load(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    shadow_sla_dashboard_sync::<DecisionShadowScreenLoadRequest, _>(
        state,
        headers,
        body,
        false,
        |store, request| {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            Ok(serde_json::json!({
                "screen": store.dashboard_load_sla_shadow_screen(&scope, &request.replay_hash)?
            }))
        },
    )
    .await
}

async fn handle_decision_sla_shadow_screen_review_request(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let admin = match authorize_causal_admin(&state, &headers) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let request: DecisionShadowScreenReviewRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.summary.trim().is_empty()
        || request.summary.len() > 240
        || !(1..=86_400).contains(&request.ttl_seconds)
    {
        return sla_shadow_dashboard_response(Ok(Err(DecisionStoreError::Invalid)));
    }
    let home = state.home_dir.clone();
    let result = async {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let scope = DecisionScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        let summary = format!(
            "Inspect ticket-SLA shadow screen {} in Decision Lab. {}",
            request.replay_hash,
            request.summary.trim(),
        );
        let link = store
            .request_sla_shadow_screen_review(
                &broker,
                &scope,
                &request.replay_hash,
                &admin.user_id,
                &summary,
                request.ttl_seconds,
            )
            .await?;
        let review = store
            .sla_shadow_screen_review_status(
                &broker,
                &scope,
                &link.approval_id,
                &request.replay_hash,
            )
            .await?;
        Ok(serde_json::json!({ "review": review }))
    }
    .await;
    sla_shadow_dashboard_response(Ok(result))
}

async fn handle_decision_sla_shadow_screen_review_status(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionShadowScreenReviewStatusRequest = match parse_decision_model_request(&body)
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let home = state.home_dir.clone();
    let result = async {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let scope = DecisionScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        let review = store
            .sla_shadow_screen_review_status(
                &broker,
                &scope,
                &request.approval_id,
                &request.replay_hash,
            )
            .await?;
        Ok(serde_json::json!({ "review": review }))
    }
    .await;
    sla_shadow_dashboard_response(Ok(result))
}

async fn handle_decision_empirical_resampling(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionEmpiricalResamplingRequest =
        match parse_decision_request_within(&body, MAX_DECISION_RESAMPLING_REQUEST_BYTES) {
            Ok(request) => request,
            Err(response) => return response,
        };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let plan = EmpiricalSensitivityPlan {
                runs: request.runs,
                arrival_block_days: request.arrival_block_days,
                sampling_mode: request.sampling_mode,
                capacity_fallback_range: request.capacity_fallback_range,
                max_final_backlog: request.max_final_backlog,
                max_staff_cost_cents: request.max_staff_cost_cents,
                min_sla_resolved: request.min_sla_resolved,
            };
            let screen = request
                .screen
                .as_ref()
                .map(|input| (&input.resource_plan, &input.criteria));
            Ok(serde_json::to_value(
                store.dashboard_empirical_resampling(
                    &scope,
                    &request.snapshot_id,
                    &request.model_version,
                    &request.baseline_scenario_id,
                    &request.alternative_scenario_id,
                    request.training_days,
                    request.min_saturated_days,
                    &plan,
                    screen,
                )?,
            )?)
        })
        .await,
    )
}

async fn handle_decision_synthetic_pilot(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionSyntheticPilotRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let home = state.home_dir.clone();
    synthetic_adapter_response(
        tokio::task::spawn_blocking(move || {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            Ok(serde_json::to_value(
                SyntheticLocalConnectorAdapter::for_home(home).create_and_bind(
                    &scope,
                    request.seed,
                    request.days,
                )?,
            )?)
        })
        .await,
    )
}

async fn handle_decision_synthetic_pilot_lifecycle(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionSyntheticPilotLifecycleRequest = match parse_decision_model_request(&body)
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let home = state.home_dir.clone();
    synthetic_adapter_response(
        tokio::task::spawn_blocking(move || {
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let outcome = SyntheticLocalConnectorAdapter::for_home(home).stage_event(
                &scope,
                request.seed,
                request.days,
                request.kind,
            )?;
            Ok(serde_json::json!({ "stage_outcome": outcome }))
        })
        .await,
    )
}

async fn handle_decision_compare(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionCompareRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            if request.policy_screen_hash.is_some() && request.empirical_run_id.is_none() {
                return Err(DecisionStoreError::Invalid);
            }
            let event_evidence = match (
                request.baseline_event_replay_hash.as_deref(),
                request.alternative_event_replay_hash.as_deref(),
            ) {
                (None, None) => None,
                (Some(baseline_hash), Some(alternative_hash))
                    if request.empirical_run_id.is_some() =>
                {
                    let (report, source_bytes) = store.dashboard_event_comparison_with_source(
                        &scope,
                        &request.snapshot_id,
                        &request.model_version,
                        &request.baseline_scenario_id,
                        &request.alternative_scenario_id,
                    )?;
                    if report.baseline.replay_hash != baseline_hash
                        || report.alternative.replay_hash != alternative_hash
                    {
                        return Err(DecisionStoreError::Invalid);
                    }
                    Some((report, source_bytes))
                }
                _ => return Err(DecisionStoreError::Invalid),
            };
            let sla_evidence = request
                .sla_holdout_id
                .as_deref()
                .map(|holdout_id| {
                    store.dashboard_uploaded_sla_holdout_source(
                        &scope,
                        &request.snapshot_id,
                        &request.model_version,
                        &request.baseline_scenario_id,
                        &request.alternative_scenario_id,
                        holdout_id,
                    )
                })
                .transpose()?;
            let forecast_evidence = request
                .forecast_validation_id
                .as_deref()
                .map(|record_id| {
                    store.dashboard_forecast_evidence_source(
                        &scope,
                        &request.snapshot_id,
                        &request.model_version,
                        &request.baseline_scenario_id,
                        &request.alternative_scenario_id,
                        record_id,
                    )
                })
                .transpose()?;
            if let (Some((event_report, event_source)), Some((receipt, sla_source))) =
                (&event_evidence, &sla_evidence)
            {
                if event_source != sla_source || event_report.source_sha256 != receipt.source_sha256
                {
                    return Err(DecisionStoreError::Revoked);
                }
            }
            if let Some(forecast) = &forecast_evidence {
                if event_evidence.as_ref().is_some_and(|(report, source)| {
                    source != &forecast.source_bytes
                        || report.source_sha256 != forecast.source_sha256
                }) || sla_evidence.as_ref().is_some_and(|(receipt, source)| {
                    source != &forecast.source_bytes
                        || receipt.source_sha256 != forecast.source_sha256
                }) {
                    return Err(DecisionStoreError::Revoked);
                }
            }
            let mut brief = store.compare_scenarios_with_evidence(
                &scope,
                &request.snapshot_id,
                &request.model_version,
                &request.baseline_scenario_id,
                &request.alternative_scenario_id,
                BriefEvidenceSelection {
                    empirical_run_id: request.empirical_run_id.as_deref(),
                    policy_screen_hash: request.policy_screen_hash.as_deref(),
                    event_runs: event_evidence.as_ref().map(|(report, source_bytes)| {
                        (
                            report.baseline.replay_hash.as_str(),
                            report.alternative.replay_hash.as_str(),
                            source_bytes.as_slice(),
                        )
                    }),
                    forecast_validation: request.forecast_validation_id.as_deref().zip(
                        forecast_evidence
                            .as_ref()
                            .map(|evidence| evidence.source_bytes.as_slice()),
                    ),
                    sla_holdout: request.sla_holdout_id.as_deref().zip(
                        sla_evidence
                            .as_ref()
                            .map(|(_, source_bytes)| source_bytes.as_slice()),
                    ),
                    effect_ids: &request.effect_ids,
                },
                Vec::new(),
            )?;
            if let Some((report, source_bytes)) = event_evidence {
                let evidence = brief
                    .exploratory_event
                    .as_ref()
                    .ok_or(DecisionStoreError::Corrupt)?;
                store.verify_dashboard_event_evidence_still_current(
                    &scope,
                    &request.snapshot_id,
                    &request.model_version,
                    &request.baseline_scenario_id,
                    &request.alternative_scenario_id,
                    &report,
                    &source_bytes,
                    evidence,
                )?;
            }
            if let Some((receipt, source_bytes)) = sla_evidence {
                let holdout_id = receipt
                    .sla_holdout_id
                    .as_deref()
                    .ok_or(DecisionStoreError::Corrupt)?;
                let evidence = brief
                    .exploratory_sla_holdout
                    .as_ref()
                    .ok_or(DecisionStoreError::Corrupt)?;
                let (current, current_source) = store.dashboard_uploaded_sla_holdout_source(
                    &scope,
                    &request.snapshot_id,
                    &request.model_version,
                    &request.baseline_scenario_id,
                    &request.alternative_scenario_id,
                    holdout_id,
                )?;
                if current != receipt
                    || current_source != source_bytes
                    || evidence.record_id != holdout_id
                    || receipt.sla_holdout_sha256.as_deref()
                        != Some(evidence.record_sha256.as_str())
                    || evidence.source_sha256 != receipt.source_sha256
                {
                    return Err(DecisionStoreError::Revoked);
                }
                brief.limitations.push(
                    "The SLA holdout uses an operator-uploaded export; upstream identity, definitions, and authenticity are unverified".into(),
                );
            }
            if let Some(forecast) = forecast_evidence {
                let record_id = request
                    .forecast_validation_id
                    .as_deref()
                    .ok_or(DecisionStoreError::Corrupt)?;
                let evidence = brief
                    .exploratory_forecast
                    .as_ref()
                    .ok_or(DecisionStoreError::Corrupt)?;
                let current = store.dashboard_forecast_evidence_source(
                    &scope,
                    &request.snapshot_id,
                    &request.model_version,
                    &request.baseline_scenario_id,
                    &request.alternative_scenario_id,
                    record_id,
                )?;
                if current != forecast
                    || evidence.record_id != record_id
                    || evidence.record_sha256 != forecast.record_sha256
                    || evidence.source_sha256 != forecast.source_sha256
                {
                    return Err(DecisionStoreError::Revoked);
                }
                brief.limitations.push(if forecast.operator_receipt.is_some() {
                    "Historical forecast validation uses an operator-uploaded export; upstream identity, definitions, and authenticity are unverified".into()
                } else {
                    "Historical forecast validation uses a synthetic fixture; no real-data calibration is claimed".into()
                });
            }
            Ok(serde_json::json!({ "brief": brief }))
        })
        .await,
    )
}

async fn handle_decision_event_compare(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionEventCompareRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let report = store.dashboard_event_comparison(
                &scope,
                &request.snapshot_id,
                &request.model_version,
                &request.baseline_scenario_id,
                &request.alternative_scenario_id,
            )?;
            Ok(serde_json::json!({ "report": report }))
        })
        .await,
    )
}

async fn handle_decision_replay(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionReplayRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            if request.expected_hash.trim().is_empty() {
                return Err(DecisionStoreError::Invalid);
            }
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let result = store.replay(
                &scope,
                &request.snapshot_id,
                &request.model_version,
                &request.scenario_id,
            )?;
            if result.replay_hash != request.expected_hash {
                return Err(DecisionStoreError::VersionConflict);
            }
            Ok(serde_json::json!({ "result": result }))
        })
        .await,
    )
}

/// Request human inspection of exactly one source-verified pilot run. The
/// persisted run and ApprovalBroker link are receipts only: this route never
/// changes staffing, promotes a model, or decides the approval.
async fn handle_decision_pilot_review_request(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let admin = match authorize_causal_admin(&state, &headers) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let request: DecisionPilotReviewRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.expected_hash.len() != 64
        || !request
            .expected_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || request.summary.trim().is_empty()
        || request.summary.len() > 240
        || !(1..=86_400).contains(&request.ttl_seconds)
    {
        return decision_store_response(Ok(Err(DecisionStoreError::Invalid)));
    }
    let home = state.home_dir.clone();
    let db = home.join("decisions.db");
    let causal_db = home.join("memory.db");
    let scope = DecisionScope {
        tenant_id: request.tenant_id,
        acl: request.acl,
    };
    let snapshot_id = request.snapshot_id;
    let model_version = request.model_version;
    let scenario_id = request.scenario_id;
    let expected_hash = request.expected_hash;
    let summary = request.summary;
    let ttl_seconds = request.ttl_seconds;
    let request_scope = scope.clone();
    let request_db = db.clone();
    let request_causal_db = causal_db.clone();
    let request_snapshot = snapshot_id.clone();
    let request_model = model_version.clone();
    let request_scenario = scenario_id.clone();
    let request_hash = expected_hash.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        let store =
            DecisionStore::with_causal_store(request_db, CausalStore::new(request_causal_db));
        let catalog = store.dashboard_catalog(&request_scope)?;
        let synthetic = catalog.synthetic_pilots.iter().any(|pilot| {
            pilot.snapshot_id == request_snapshot
                && pilot.model_version == request_model
                && (pilot.baseline_scenario_id == request_scenario
                    || pilot.alternative_scenario_id == request_scenario)
        });
        let uploaded = catalog.uploaded_pilots.iter().find(|pilot| {
            pilot.snapshot_id == request_snapshot
                && pilot.model_version == request_model
                && (pilot.baseline_scenario_id == request_scenario
                    || pilot.alternative_scenario_id == request_scenario)
        });
        if !synthetic && uploaded.is_none() {
            return Err(DecisionStoreError::Invalid);
        }
        if synthetic {
            store.dashboard_synthetic_engineering_validation(
                &request_scope,
                &request_snapshot,
                &request_model,
            )?;
        } else if let Some(receipt) = uploaded {
            store.validate_operator_pilot_receipt(&request_scope, receipt)?;
        }
        let replay = store.replay(
            &request_scope,
            &request_snapshot,
            &request_model,
            &request_scenario,
        )?;
        if replay.replay_hash != request_hash {
            return Err(DecisionStoreError::VersionConflict);
        }
        let run = store.put_daily_run(
            &request_scope,
            &request_snapshot,
            &request_model,
            &request_scenario,
        )?;
        if run.replay_hash != request_hash {
            return Err(DecisionStoreError::VersionConflict);
        }
        Ok(())
    })
    .await;
    match prepared {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return decision_store_response(Ok(Err(error))),
        Err(error) => return decision_store_response(Err(error)),
    }
    let result = async {
        let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
        let broker = crate::approval::ApprovalBroker::open(&home)
            .map_err(DecisionStoreError::ReviewBroker)?;
        let approval_summary = format!(
            "Inspect support pilot run {expected_hash} in Decision Lab. Scenario {scenario_id}. {}",
            summary.trim(),
        );
        let link = store
            .request_pilot_review(
                &broker,
                &scope,
                &expected_hash,
                &admin.user_id,
                &approval_summary,
                ttl_seconds,
            )
            .await?;
        let review = store
            .pilot_review_status(
                &broker,
                &scope,
                &link.approval_id,
                &expected_hash,
                &snapshot_id,
                &model_version,
                &scenario_id,
            )
            .await?;
        Ok(serde_json::json!({ "review": review }))
    }
    .await;
    decision_store_response(Ok(result))
}

async fn handle_decision_pilot_review_status(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionPilotReviewStatusRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let home = state.home_dir.clone();
    // Resolve the scoped broker link first. This preserves a wrong-hash
    // conflict without disclosing another tenant's link, and checks revoked
    // source state before the active pilot catalog can omit the pilot.
    {
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let broker = match crate::approval::ApprovalBroker::open(&home) {
            Ok(broker) => broker,
            Err(error) => {
                return decision_store_response(Ok(Err(DecisionStoreError::ReviewBroker(error))));
            }
        };
        let scope = DecisionScope {
            tenant_id: request.tenant_id.clone(),
            acl: request.acl.clone(),
        };
        if let Err(error) = store
            .pilot_review_status(
                &broker,
                &scope,
                &request.approval_id,
                &request.expected_hash,
                &request.snapshot_id,
                &request.model_version,
                &request.scenario_id,
            )
            .await
        {
            return decision_store_response(Ok(Err(error)));
        }
    }
    let verify_home = home.clone();
    let verify_scope = DecisionScope {
        tenant_id: request.tenant_id.clone(),
        acl: request.acl.clone(),
    };
    let verify_snapshot = request.snapshot_id.clone();
    let verify_model = request.model_version.clone();
    let verify_scenario = request.scenario_id.clone();
    let verify_hash = request.expected_hash.clone();
    let verified = tokio::task::spawn_blocking(move || {
        let store = DecisionStore::with_causal_store(
            verify_home.join("decisions.db"),
            CausalStore::new(verify_home.join("memory.db")),
        );
        let catalog = store.dashboard_catalog(&verify_scope)?;
        let synthetic = catalog.synthetic_pilots.iter().any(|pilot| {
            pilot.snapshot_id == verify_snapshot
                && pilot.model_version == verify_model
                && (pilot.baseline_scenario_id == verify_scenario
                    || pilot.alternative_scenario_id == verify_scenario)
        });
        let uploaded = catalog.uploaded_pilots.iter().find(|pilot| {
            pilot.snapshot_id == verify_snapshot
                && pilot.model_version == verify_model
                && (pilot.baseline_scenario_id == verify_scenario
                    || pilot.alternative_scenario_id == verify_scenario)
        });
        if !synthetic && uploaded.is_none() {
            // The first scoped broker check already validated this exact
            // hash. If its source was revoked while the catalog was read,
            // preserve Revoked (410) instead of reporting a missing pilot.
            store.load_daily_run(&verify_scope, &verify_hash)?;
            return Err(DecisionStoreError::NotFound);
        }
        if synthetic {
            store.dashboard_synthetic_engineering_validation(
                &verify_scope,
                &verify_snapshot,
                &verify_model,
            )?;
        } else if let Some(receipt) = uploaded {
            store.validate_operator_pilot_receipt(&verify_scope, receipt)?;
        }
        Ok::<(), DecisionStoreError>(())
    })
    .await;
    match verified {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return decision_store_response(Ok(Err(error))),
        Err(error) => return decision_store_response(Err(error)),
    }
    // A source or approval can change while the canonical synthetic preflight
    // runs. Return only a freshly rechecked receipt.
    let store = DecisionStore::with_causal_store(
        home.join("decisions.db"),
        CausalStore::new(home.join("memory.db")),
    );
    let broker = match crate::approval::ApprovalBroker::open(&home) {
        Ok(broker) => broker,
        Err(error) => {
            return decision_store_response(Ok(Err(DecisionStoreError::ReviewBroker(error))));
        }
    };
    let scope = DecisionScope {
        tenant_id: request.tenant_id.clone(),
        acl: request.acl.clone(),
    };
    let review = match store
        .pilot_review_status(
            &broker,
            &scope,
            &request.approval_id,
            &request.expected_hash,
            &request.snapshot_id,
            &request.model_version,
            &request.scenario_id,
        )
        .await
    {
        Ok(review) => review,
        Err(error) => return decision_store_response(Ok(Err(error))),
    };
    decision_store_response(Ok(Ok(serde_json::json!({ "review": review }))))
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionPolicySweepRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    baseline_scenario_id: String,
    alternative_scenario_id: String,
    resource_plan: StaffingResourcePlan,
}

#[derive(serde::Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct DecisionSensitivityRequest {
    tenant_id: String,
    acl: String,
    snapshot_id: String,
    model_version: String,
    baseline_scenario_id: String,
    alternative_scenario_id: String,
    runs: usize,
    arrival_delta: u32,
    capacity_min: u32,
    capacity_max: u32,
    max_final_backlog: u64,
    max_staff_cost_cents: u64,
}

async fn handle_decision_policy_sweep(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionPolicySweepRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let report = store.sweep_staffing_policy(
                &scope,
                &request.snapshot_id,
                &request.model_version,
                &request.baseline_scenario_id,
                &request.alternative_scenario_id,
                &request.resource_plan,
            )?;
            Ok(serde_json::json!({ "report": report }))
        })
        .await,
    )
}

async fn handle_decision_sensitivity(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let request: DecisionSensitivityRequest = match parse_decision_model_request(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let db = state.home_dir.join("decisions.db");
    let causal_db = state.home_dir.join("memory.db");
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let store = DecisionStore::with_causal_store(db, CausalStore::new(causal_db));
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let report = store.dashboard_uniform_sensitivity(
                &scope,
                &request.snapshot_id,
                &request.model_version,
                &request.baseline_scenario_id,
                &request.alternative_scenario_id,
                request.runs,
                request.arrival_delta,
                request.capacity_min,
                request.capacity_max,
                request.max_final_backlog,
                request.max_staff_cost_cents,
            )?;
            Ok(serde_json::json!({ "report": report }))
        })
        .await,
    )
}

#[derive(serde::Deserialize)]
struct CausalClaimsQuery {
    tenant_id: String,
    acl: String,
    review_state: Option<String>,
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
struct CausalItemQuery {
    tenant_id: String,
    acl: String,
    id: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalSourceRemovalRequest {
    tenant_id: String,
    acl: String,
    artifact_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalClaimReviewRequest {
    tenant_id: String,
    acl: String,
    id: String,
    expected_state: String,
    accept: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalClaimReviseRequest {
    tenant_id: String,
    acl: String,
    id: String,
    #[serde(flatten)]
    revision: duduclaw_memory::causal_revision::ClaimRevisionInput,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalImportMemoryRequest {
    agent_id: String,
    memory_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalImportWikiRequest {
    agent_id: String,
    page_path: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalImportSharedWikiRequest {
    page_path: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalExtractRequest {
    tenant_id: String,
    acl: String,
    artifact_id: String,
    question: String,
}

async fn handle_causal_extract(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalExtractRequest>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let Some(policy) =
        crate::causal_extraction_runner::CausalExtractionPolicy::load(&state.home_dir)
    else {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "causal extraction is not configured" })),
        )
            .into_response();
    };
    let scope = EvidenceScope {
        tenant_id: request.tenant_id,
        acl: request.acl,
    };
    if !policy.allows(&scope, policy.provider_id(), policy.model()) {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "source scope is not allowed for extraction" })),
        )
            .into_response();
    }
    let Some(key) = duduclaw_llm::resolve_env_key(policy.provider_id()) else {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "extraction provider credentials are unavailable" })),
        )
            .into_response();
    };
    let Some(provider) = duduclaw_llm::providers::build_provider(
        policy.provider_id(),
        duduclaw_llm::ApiAuth::new(key),
    ) else {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Authorized admin operation with no employee identity. require() still
    // retains any initiating employee ancestry before minting host authority.
    let permit = match crate::model_tier::require(&state.home_dir, None, policy.model(), crate::model_tier::TierSite::Utility) {
        Ok(permit) => permit,
        Err(_) => return axum::http::StatusCode::FORBIDDEN.into_response(),
    };
    let store = CausalStore::new(state.home_dir.join("memory.db"));
    match permit.scope(crate::autonomous_runtime::human_interactive(&state.home_dir,
        crate::causal_extraction_runner::extract_candidates_with_provider(
        &store,
        &scope,
        &request.artifact_id,
        &request.question,
        policy.model(),
        provider.as_ref(),
        |scope, provider, model| policy.allows(scope, provider, model),
    )
    ))
    .await
    {
        Ok(run) => Json(serde_json::json!({ "run": run })).into_response(),
        Err(crate::causal_extraction_runner::CausalExtractionError::Unauthorized) => {
            axum::http::StatusCode::FORBIDDEN.into_response()
        }
        Err(crate::causal_extraction_runner::CausalExtractionError::Source(
            CausalStoreError::NotFound,
        )) => axum::http::StatusCode::NOT_FOUND.into_response(),
        Err(crate::causal_extraction_runner::CausalExtractionError::Source(
            CausalStoreError::InvalidInput,
        )) => axum::http::StatusCode::BAD_REQUEST.into_response(),
        Err(error) => {
            warn!(error = %error, "causal extraction failed");
            (
                axum::http::StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": "causal extraction failed" })),
            )
                .into_response()
        }
    }
}

/// Offline extraction scoring. The bundled fixture is explicitly unbound;
/// uploaded cases require a current source in the exact admin-selected scope.
#[derive(serde::Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum CausalExtractionEvalRequest {
    BundledSynthetic {
        tenant_id: String,
        acl: String,
    },
    ScopedDataset {
        tenant_id: String,
        acl: String,
        dataset: duduclaw_memory::causal_eval::ExtractionEvalDataset,
        case_artifacts: std::collections::BTreeMap<String, String>,
    },
}

fn causal_extraction_eval_scoped(
    db: std::path::PathBuf,
    scope: &EvidenceScope,
    dataset: &duduclaw_memory::causal_eval::ExtractionEvalDataset,
    case_artifacts: &std::collections::BTreeMap<String, String>,
) -> Result<serde_json::Value, (axum::http::StatusCode, String)> {
    use axum::http::StatusCode;
    if case_artifacts.len() != dataset.cases.len() {
        return Err((
            StatusCode::BAD_REQUEST,
            "case_artifacts must contain exactly one artifact ID per case".into(),
        ));
    }
    let store = CausalStore::new(db);
    let mut unique_artifacts = std::collections::HashSet::new();
    let mut leases = Vec::with_capacity(dataset.cases.len());
    let mut versions = Vec::with_capacity(dataset.cases.len());
    for case in &dataset.cases {
        let artifact_id = case_artifacts.get(&case.id).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "case_artifacts is missing a case ID".into(),
            )
        })?;
        if artifact_id.trim().is_empty() || !unique_artifacts.insert(artifact_id.as_str()) {
            return Err((
                StatusCode::BAD_REQUEST,
                "case_artifacts must use distinct nonempty artifact IDs".into(),
            ));
        }
        let metadata = store
            .read_artifact_metadata(scope, artifact_id)
            .map_err(|_| {
                (
                    StatusCode::CONFLICT,
                    "an evaluation source is unavailable in the exact scope".into(),
                )
            })?;
        let (source_text, lease) = store
            .source_text_with_delivery_lease(scope, artifact_id)
            .map_err(|_| {
                (
                    StatusCode::CONFLICT,
                    "an evaluation source is unavailable in the exact scope".into(),
                )
            })?;
        if metadata.lineage_id != case.source_lineage_id
            || metadata.occurred_at != case.occurred_at
            || source_text != case.source_text
            || !lease.still_valid()
        {
            return Err((
                StatusCode::CONFLICT,
                "an evaluation case differs from its exact scoped source".into(),
            ));
        }
        versions.push((artifact_id, metadata.version, metadata.content_sha256));
        leases.push(lease);
    }
    let report = duduclaw_memory::causal_eval::evaluate_extraction(dataset).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            error.chars().take(256).collect::<String>(),
        )
    })?;
    // A staged revocation can invalidate a held lease before its writer
    // acquires the exclusive source lock. Recheck the exact source and digest
    // before returning even an aggregate score.
    for ((artifact_id, version, digest), lease) in versions.iter().zip(&leases) {
        if !lease.still_valid()
            || store
                .read_artifact_metadata(scope, artifact_id)
                .map_or(true, |metadata| {
                    metadata.version != version.as_str()
                        || metadata.content_sha256 != digest.as_str()
                })
        {
            return Err((
                StatusCode::CONFLICT,
                "an evaluation source changed during scoring".into(),
            ));
        }
    }
    Ok(serde_json::json!({
        "scope": scope,
        "mode": "scoped_dataset",
        "source_provenance": "active_scoped_artifacts_at_evaluation",
        "family_provenance": "caller_supplied_unverified",
        "report": report,
    }))
}

async fn handle_causal_extraction_eval(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalExtractionEvalRequest>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let (scope, dataset, case_artifacts) = match request {
        CausalExtractionEvalRequest::BundledSynthetic { tenant_id, acl } => (
            EvidenceScope { tenant_id, acl },
            serde_json::from_str::<duduclaw_memory::causal_eval::ExtractionEvalDataset>(
                include_str!("../../../fixtures/causal-extraction-synthetic.json"),
            )
            .expect("checked-in synthetic extraction fixture"),
            None,
        ),
        CausalExtractionEvalRequest::ScopedDataset {
            tenant_id,
            acl,
            dataset,
            case_artifacts,
        } => (
            EvidenceScope { tenant_id, acl },
            dataset,
            Some(case_artifacts),
        ),
    };
    if scope.tenant_id.trim().is_empty()
        || scope.acl.trim().is_empty()
        || scope.tenant_id.trim() != scope.tenant_id
        || scope.acl.trim() != scope.acl
        || scope.tenant_id.len() > 128
        || scope.acl.len() > 128
        || dataset.cases.len() > 128
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "invalid evaluation scope or case count" })),
        )
            .into_response();
    }
    let db = state.home_dir.join("memory.db");
    match tokio::task::spawn_blocking(move || {
        if let Some(bindings) = case_artifacts {
            causal_extraction_eval_scoped(db, &scope, &dataset, &bindings)
        } else {
            let report =
                duduclaw_memory::causal_eval::evaluate_extraction(&dataset).map_err(|error| {
                    (
                        StatusCode::BAD_REQUEST,
                        error.chars().take(256).collect::<String>(),
                    )
                })?;
            Ok(serde_json::json!({
                "scope": scope,
                "mode": "bundled_synthetic",
                "source_provenance": "bundled_synthetic_unbound",
                "family_provenance": "bundled_synthetic_annotations",
                "report": report,
            }))
        }
    })
    .await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err((status, error))) => {
            (status, Json(serde_json::json!({ "error": error }))).into_response()
        }
        Err(error) => {
            warn!(error = %error, "causal extraction evaluation task failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "causal evaluation unavailable" })),
            )
                .into_response()
        }
    }
}

async fn handle_causal_claims(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalClaimsQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            let ids = store.list_claim_ids(
                &scope,
                query.review_state.as_deref(),
                query.limit.unwrap_or(50),
            )?;
            // One connection for up to 100 claims. A `read_claim` per id used
            // to open the store per id, re-running schema setup and a full
            // live-Wiki resync (every imported page re-read from disk) 100
            // times for one listing.
            let conn = store.read_connection()?;
            let claims = ids
                .iter()
                .map(|id| CausalStore::read_claim_with_conn(&conn, &scope, id))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(serde_json::json!({ "claims": claims }))
        })
        .await,
    )
}

async fn handle_causal_claim(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalItemQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(tokio::task::spawn_blocking(move || {
        let store = CausalStore::new(db);
        let scope = EvidenceScope { tenant_id: query.tenant_id, acl: query.acl };
        let conn = store.read_connection()?;
        let claim = CausalStore::read_claim_with_conn(&conn, &scope, &query.id)?;
        let state = store.claim_state(&scope, &query.id)?;
        let evidence = store.evidence_for_claim(&scope, &query.id)?;
        let lineages = store.claim_lineage_summary(&scope, &query.id)?;
        let revisions = store.claim_revisions(&scope, &query.id)?;
        Ok(serde_json::json!({ "claim": claim, "effective_state": state, "evidence": evidence, "lineages": lineages, "revisions": revisions }))
    }).await)
}

fn bounded_causal_source(content: &str, offset: usize, limit: usize) -> serde_json::Value {
    let mut start = offset.min(content.len());
    while !content.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start
        .saturating_add(limit.clamp(4, 64 * 1024))
        .min(content.len());
    while end > start && !content.is_char_boundary(end) {
        end -= 1;
    }
    serde_json::json!({
        "text": &content[start..end],
        "byte_offset": start,
        "next_offset": end,
        "total_bytes": content.len(),
        "truncated": end < content.len(),
    })
}

async fn handle_causal_source(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalItemQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            let content = store.source_text(&scope, &query.id)?;
            Ok(bounded_causal_source(
                &content,
                query.offset.unwrap_or(0),
                query.limit.unwrap_or(8192),
            ))
        })
        .await,
    )
}

async fn remove_causal_source_admin(
    state: Arc<AppState>,
    headers: axum::http::HeaderMap,
    request: CausalSourceRemovalRequest,
    removal: CausalSourceRemoval,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let home = state.home_dir.clone();
    decision_store_response(
        tokio::task::spawn_blocking(move || {
            let causal_db = home.join("memory.db");
            let store = DecisionStore::with_causal_store(
                home.join("decisions.db"),
                CausalStore::new(causal_db),
            );
            // The decision store may not yet exist for a causal-only install.
            // Create/check it before mutating the causal or CCR databases.
            store.open()?;
            let ccr_db = home.join("ccr").join("ccr.db");
            let scope = DecisionScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let result = store.remove_causal_artifact_with_dependents(
                &scope,
                &request.artifact_id,
                removal,
                Some(ccr_db.as_path()),
            )?;
            Ok(serde_json::json!({ "result": result }))
        })
        .await,
    )
}

async fn handle_causal_source_invalidate(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalSourceRemovalRequest>,
) -> axum::response::Response {
    remove_causal_source_admin(state, headers, request, CausalSourceRemoval::Invalidate).await
}

async fn handle_causal_source_erase(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalSourceRemovalRequest>,
) -> axum::response::Response {
    remove_causal_source_admin(state, headers, request, CausalSourceRemoval::Erase).await
}

/// POST /api/causal/source/clear-revocation-fence — admin-only recovery for a
/// revocation that stopped at its fence.
///
/// Revocation hides a source from readers the moment it starts, and that is
/// intentional. This does not undo a revocation that took effect: the store
/// refuses unless the artifact is still intact, no tombstone notice is queued
/// for CCR, and no delivery lease for that version remains. It exists so an
/// abandoned revoke — one that failed on a live lease and was never retried —
/// stops hiding a live source forever.
async fn handle_causal_clear_revocation_fence(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalSourceRemovalRequest>,
) -> axum::response::Response {
    let admin = match authorize_causal_admin(&state, &headers) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let home = state.home_dir.clone();
    let db = home.join("memory.db");
    let audit_scope = format!("{}/{}", request.tenant_id, request.acl);
    let audit_artifact = request.artifact_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let store = CausalStore::new(db);
        let scope = EvidenceScope {
            tenant_id: request.tenant_id,
            acl: request.acl,
        };
        store
            .clear_revocation_fence(&scope, &request.artifact_id)
            .map(|version| serde_json::json!({ "cleared_version": version }))
    })
    .await;
    // Audit before answering: restoring a hidden source is an operator act,
    // and the row must exist whether or not the store allowed it.
    let (ok, error) = match &outcome {
        Ok(Ok(_)) => (true, None),
        Ok(Err(error)) => (false, Some(error.to_string())),
        Err(_) => (false, Some("task join failure".to_string())),
    };
    crate::security_autopilot::audit_and_emit(
        &state.home_dir,
        &duduclaw_security::audit::AuditEvent::new(
            "causal_clear_revocation_fence",
            &audit_artifact,
            duduclaw_security::audit::Severity::Warning,
            serde_json::json!({
                "scope": audit_scope,
                "artifact_id": audit_artifact,
                "actor": admin.email,
                "ok": ok,
                "error": error,
            }),
        ),
    );
    causal_store_response(outcome)
}

async fn handle_causal_import_memory(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalImportMemoryRequest>,
) -> axum::response::Response {
    let ctx = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    // v1.81 P1g: another person's Personal employee's memory is never
    // imported over this route (no step-up path here: owner only).
    if ctx.hides_agent(&request.agent_id) {
        return personal_http_refusal();
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let source = store.import_memory_source(&request.agent_id, &request.memory_id)?;
            Ok(serde_json::json!({ "source": source }))
        })
        .await,
    )
}

async fn handle_causal_import_wiki(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalImportWikiRequest>,
) -> axum::response::Response {
    let ctx = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    // v1.81 P1g: see `handle_causal_import_memory`.
    if ctx.hides_agent(&request.agent_id) {
        return personal_http_refusal();
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let source = store.import_agent_wiki_source(&request.agent_id, &request.page_path)?;
            Ok(serde_json::json!({ "source": source }))
        })
        .await,
    )
}

async fn handle_causal_import_shared_wiki(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalImportSharedWikiRequest>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let source = store.import_shared_wiki_source(&request.page_path)?;
            Ok(serde_json::json!({ "source": source }))
        })
        .await,
    )
}

async fn handle_causal_claim_review(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalClaimReviewRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            store.review_claim_if_state(
                &scope,
                &request.id,
                &reviewer,
                request.accept,
                &request.expected_state,
            )?;
            let claim = store.read_claim(&scope, &request.id)?;
            Ok(serde_json::json!({ "claim": claim }))
        })
        .await,
    )
}

async fn handle_causal_claim_revise(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalClaimReviseRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let revision = store.revise_claim(&scope, &request.id, &reviewer, &request.revision)?;
            let claim = store.read_claim(&scope, &revision.new_claim_id)?;
            Ok(serde_json::json!({ "revision": revision, "claim": claim }))
        })
        .await,
    )
}

#[derive(serde::Deserialize)]
struct CausalModelsQuery {
    tenant_id: String,
    acl: String,
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalModelReviewRequest {
    tenant_id: String,
    acl: String,
    id: String,
    expected_state: String,
    expected_opposition_digest: String,
    approve: bool,
    acknowledge_conflicts: bool,
}

#[derive(serde::Deserialize)]
struct CausalAssumptionsQuery {
    tenant_id: String,
    acl: String,
    model_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalAssumptionReviewRequest {
    tenant_id: String,
    acl: String,
    model_id: String,
    kind: duduclaw_memory::causal_model::AssumptionKind,
    verdict: duduclaw_memory::causal_model::AssumptionVerdict,
    rationale: String,
    expected_review_id: Option<String>,
}

fn causal_assumption_readiness_json(
    readiness: duduclaw_memory::causal_model::EffectReadiness,
) -> serde_json::Value {
    match readiness {
        duduclaw_memory::causal_model::EffectReadiness::ReadyForEstimator => {
            serde_json::json!({ "state": "ready_for_estimator" })
        }
        duduclaw_memory::causal_model::EffectReadiness::Unknown { reasons } => {
            serde_json::json!({ "state": "unknown", "reasons": reasons })
        }
    }
}

async fn handle_causal_assumptions(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalAssumptionsQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            let reviews = store.current_assumption_reviews(&scope, &query.model_id)?;
            let readiness = store.effect_readiness(&scope, &query.model_id)?;
            Ok(serde_json::json!({ "reviews": reviews,
            "readiness": causal_assumption_readiness_json(readiness) }))
        })
        .await,
    )
}

async fn handle_causal_assumption_review(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalAssumptionReviewRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let review_id = store.record_assumption_if_review(
                &scope,
                &request.model_id,
                request.kind,
                request.verdict,
                &request.rationale,
                &reviewer,
                request.expected_review_id.as_deref(),
            )?;
            Ok(serde_json::json!({ "review_id": review_id,
            "readiness": causal_assumption_readiness_json(
                store.effect_readiness(&scope, &request.model_id)?) }))
        })
        .await,
    )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalNegativeControlProtocolRequest {
    tenant_id: String,
    acl: String,
    external_id: String,
    version: String,
    lineage_id: String,
    content: String,
    occurred_at: i64,
    retention_at: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalNegativeControlReviewRequest {
    tenant_id: String,
    acl: String,
    model_id: String,
    variable_id: String,
    protocol_artifact_id: String,
    verdict: duduclaw_memory::causal_model::AssumptionVerdict,
    rationale: String,
    expected_review_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct CausalNegativeControlReviewQuery {
    tenant_id: String,
    acl: String,
    model_id: String,
    variable_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalEffectEstimateRequest {
    tenant_id: String,
    acl: String,
    model_id: String,
    external_id: String,
    version: String,
    lineage_id: String,
    occurred_at: i64,
    retention_at: i64,
    dataset: duduclaw_memory::causal_effect::ObservedDataset,
}

fn causal_effect_json(result: duduclaw_memory::causal_effect::EffectResult) -> serde_json::Value {
    match result {
        duduclaw_memory::causal_effect::EffectResult::Estimated(estimate) => {
            serde_json::json!({ "state": "estimated", "estimate": estimate })
        }
        duduclaw_memory::causal_effect::EffectResult::Unknown { reasons } => {
            serde_json::json!({ "state": "unknown", "reasons": reasons })
        }
    }
}

async fn handle_causal_negative_control_protocol(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalNegativeControlProtocolRequest>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let artifact = store.add_artifact(
                &scope,
                "negative_control_protocol",
                &request.external_id,
                &request.version,
                &request.lineage_id,
                &request.content,
                request.occurred_at,
                request.retention_at,
            )?;
            Ok(serde_json::json!({ "artifact": artifact }))
        })
        .await,
    )
}

async fn handle_causal_negative_control_review(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalNegativeControlReviewRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let review_id = store.review_negative_control_if_review(
                &scope,
                &request.model_id,
                &request.variable_id,
                &request.protocol_artifact_id,
                request.verdict,
                &request.rationale,
                &reviewer,
                request.expected_review_id.as_deref(),
            )?;
            Ok(serde_json::json!({ "review_id": review_id }))
        })
        .await,
    )
}

async fn handle_causal_negative_control_review_get(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalNegativeControlReviewQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(tokio::task::spawn_blocking(move || {
        let store = CausalStore::new(db);
        let scope = EvidenceScope { tenant_id: query.tenant_id, acl: query.acl };
        let review = store.latest_negative_control_review(
            &scope, &query.model_id, &query.variable_id,
        )?;
        let readiness = if let Some(ref review) = review {
            match store.negative_control_readiness(
                &scope, &query.model_id, &query.variable_id, &review.id,
            )? {
                duduclaw_memory::causal_negative_control::NegativeControlReadiness::Reviewed { .. } =>
                    serde_json::json!({ "state": "reviewed" }),
                duduclaw_memory::causal_negative_control::NegativeControlReadiness::Unknown { reasons } =>
                    serde_json::json!({ "state": "unknown", "reasons": reasons }),
            }
        } else {
            serde_json::json!({ "state": "unknown", "reasons": ["review missing"] })
        };
        Ok(serde_json::json!({ "review": review, "readiness": readiness }))
    }).await)
}

async fn handle_causal_effect_estimate(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalEffectEstimateRequest>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            store.model_state(&scope, &request.model_id)?;
            let content = serde_json::to_string(&request.dataset)
                .map_err(|_| CausalStoreError::InvalidInput)?;
            let artifact = store.add_artifact(
                &scope,
                "causal_dataset",
                &request.external_id,
                &request.version,
                &request.lineage_id,
                &content,
                request.occurred_at,
                request.retention_at,
            )?;
            let result =
                store.estimate_stratified_effect(&scope, &request.model_id, &artifact.id)?;
            Ok(serde_json::json!({ "dataset_artifact_id": artifact.id,
            "result": causal_effect_json(result) }))
        })
        .await,
    )
}

async fn handle_causal_effect(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalItemQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            Ok(causal_effect_json(
                store.read_effect_estimate(&scope, &query.id)?,
            ))
        })
        .await,
    )
}

async fn handle_causal_models(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalModelsQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            // Two `open()`s per model became two reads on one connection.
            let conn = store.read_connection()?;
            let models = store
                .list_model_ids(&scope, query.limit.unwrap_or(50))?
                .into_iter()
                .map(|id| {
                    Ok(serde_json::json!({
                        "model": CausalStore::read_model_with_conn(&conn, &scope, &id)?,
                        "effective_state": CausalStore::model_state_with_conn(&conn, &scope, &id)?,
                    }))
                })
                .collect::<Result<Vec<_>, CausalStoreError>>()?;
            Ok(serde_json::json!({ "models": models }))
        })
        .await,
    )
}

async fn handle_causal_model(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalItemQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: query.tenant_id,
                acl: query.acl,
            };
            let review = store.model_review_view(&scope, &query.id)?;
            let parent_adjustment =
                match store.suggest_parent_backdoor_adjustment(&scope, &query.id)? {
                    AdjustmentReadiness::Unknown { reasons } => {
                        serde_json::json!({ "status": "unknown", "reasons": reasons })
                    }
                    AdjustmentReadiness::GraphicallyAdmissible {
                        adjustment_variable_ids,
                    } => serde_json::json!({
                        "status": "graphically_admissible",
                        "adjustment_variable_ids": adjustment_variable_ids,
                    }),
                };
            Ok(serde_json::json!({ "review": review, "parent_adjustment": parent_adjustment }))
        })
        .await,
    )
}

async fn handle_causal_model_review(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalModelReviewRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            store.review_model_if_state(
                &scope,
                &request.id,
                &reviewer,
                request.approve,
                request.acknowledge_conflicts,
                &request.expected_state,
                &request.expected_opposition_digest,
            )?;
            Ok(serde_json::json!({ "review": store.model_review_view(&scope, &request.id)? }))
        })
        .await,
    )
}

#[derive(serde::Deserialize)]
struct CausalAliasesQuery {
    tenant_id: String,
    acl: String,
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalAliasSetRequest {
    tenant_id: String,
    acl: String,
    alias: String,
    canonical_name: String,
    expected_review_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CausalAliasRevokeRequest {
    tenant_id: String,
    acl: String,
    alias: String,
    expected_review_id: String,
}

async fn handle_causal_aliases(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CausalAliasesQuery>,
) -> axum::response::Response {
    if let Err(response) = authorize_causal_admin(&state, &headers) {
        return response;
    }
    let db = state.home_dir.join("memory.db");
    causal_store_response(tokio::task::spawn_blocking(move || {
        let store = CausalStore::new(db);
        let scope = EvidenceScope { tenant_id: query.tenant_id, acl: query.acl };
        Ok(serde_json::json!({ "aliases": store.list_variable_aliases(&scope, query.limit.unwrap_or(50))? }))
    }).await)
}

async fn handle_causal_alias_set(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalAliasSetRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            let alias = store.set_variable_alias_if_review(
                &scope,
                &request.alias,
                &request.canonical_name,
                &reviewer,
                request.expected_review_id.as_deref(),
            )?;
            Ok(serde_json::json!({ "alias": alias }))
        })
        .await,
    )
}

async fn handle_causal_alias_revoke(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CausalAliasRevokeRequest>,
) -> axum::response::Response {
    let reviewer = match authorize_causal_admin(&state, &headers) {
        Ok(ctx) => ctx.user_id,
        Err(response) => return response,
    };
    let db = state.home_dir.join("memory.db");
    causal_store_response(
        tokio::task::spawn_blocking(move || {
            let store = CausalStore::new(db);
            let scope = EvidenceScope {
                tenant_id: request.tenant_id,
                acl: request.acl,
            };
            store.revoke_variable_alias_if_review(
                &scope,
                &request.alias,
                &reviewer,
                &request.expected_review_id,
            )?;
            Ok(serde_json::json!({ "revoked": true }))
        })
        .await,
    )
}

#[cfg(test)]
mod decision_shadow_api_tests {
    use super::*;
    use crate::decision_calibration::ObservedSupportDay;
    use crate::decision_store::ObservedOutcomeExport;
    use duduclaw_auth::UserRole;
    use duduclaw_memory::causal::EvidenceScope;
    use rusqlite::{Connection, params};
    use sha2::{Digest, Sha256};

    fn body(value: serde_json::Value) -> Bytes {
        Bytes::from(serde_json::to_vec(&value).unwrap())
    }

    async fn response_json(response: axum::response::Response) -> serde_json::Value {
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn shadow_http_binds_prospective_sources_and_review_states() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "shadow-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "shadow-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"shadow-api-test-secret-32-bytes!!!!"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home.clone(),
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let causal = CausalStore::new(home.join("memory.db"));
        let store = DecisionStore::with_causal_store(home.join("decisions.db"), causal.clone());
        let scope = DecisionScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let evidence_scope = EvidenceScope {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
        };
        let midnight = chrono::Utc::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc();
        let future_start = midnight + chrono::Duration::days(1);
        let policy_create = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "policy_id":"future-policy",
                "source_lineage":"future-support-lineage", "queue_id":"support-queue",
                "effective_from_utc":future_start.to_rfc3339_opts(chrono::SecondsFormat::Secs,true),
                "effective_until_utc":(future_start + chrono::Duration::days(22)).to_rfc3339_opts(chrono::SecondsFormat::Secs,true),
                "issue_deadline_seconds":3600, "min_training_days":14, "min_saturated_days":7,
            })
        };
        let denied = handle_decision_shadow_policy_create(
            State(state.clone()),
            employee_headers,
            body(policy_create()),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let unknown = handle_decision_shadow_policy_create(
            State(state.clone()), admin_headers.clone(), body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "policy_id":"unknown-policy",
                "source_lineage":"future-support-lineage", "queue_id":"support-queue",
                "effective_from_utc":future_start.to_rfc3339_opts(chrono::SecondsFormat::Secs,true),
                "effective_until_utc":(future_start + chrono::Duration::days(22)).to_rfc3339_opts(chrono::SecondsFormat::Secs,true),
                "issue_deadline_seconds":3600, "min_training_days":14, "min_saturated_days":7,
                "ticket_secret":"secret-ticket-id",
            })),
        ).await;
        assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(
            !response_json(unknown)
                .await
                .to_string()
                .contains("secret-ticket-id")
        );
        let future_policy = handle_decision_shadow_policy_create(
            State(state.clone()),
            admin_headers.clone(),
            body(policy_create()),
        )
        .await;
        assert_eq!(future_policy.status(), axum::http::StatusCode::OK);
        let future_policy = response_json(future_policy).await;
        assert_eq!(future_policy["policy"]["queue_id"], "support-queue");
        let future_policy_repeat = response_json(
            handle_decision_shadow_policy_create(
                State(state.clone()),
                admin_headers.clone(),
                body(policy_create()),
            )
            .await,
        )
        .await;
        assert_eq!(future_policy_repeat, future_policy);
        let wrong_policy_scope = handle_decision_shadow_policy_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "policy_id":"future-policy",
            })),
        )
        .await;
        assert_eq!(
            wrong_policy_scope.status(),
            axum::http::StatusCode::NOT_FOUND
        );

        // Test-only historical time seam: production request bodies cannot
        // specify these timestamps or backdate a forecast commitment.
        let start = midnight - chrono::Duration::days(30);
        let training_start = start - chrono::Duration::days(14);
        let end = start + chrono::Duration::days(21);
        let stamp = |time: chrono::DateTime<chrono::Utc>| {
            time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let historical = store
            .shadow_test_policy_at(
                &scope,
                "historical-shadow",
                "support-lineage",
                "support-queue",
                &stamp(start),
                &stamp(end),
                3600,
                14,
                7,
                start.timestamp() - 86_400,
            )
            .unwrap();
        let causal_conn = Connection::open(causal.path()).unwrap();
        let retained_until = chrono::Utc::now() + chrono::Duration::days(30);
        let mut backlog = 100_u64;
        let mut history = Vec::new();
        for _ in 0..14 {
            history.push(ObservedSupportDay {
                arrivals: 20,
                backlog_start: backlog,
                resolved: 16,
                backlog_end: backlog + 4,
                agents: 2,
                fixed_extra_capacity: 0,
            });
            backlog += 4;
        }
        let mut last_forecast_id = String::new();
        let mut last_training_sha256 = String::new();
        let mut last_observation_json = String::new();
        for index in 0..21 {
            let target = start + chrono::Duration::days(index);
            let day_end = target + chrono::Duration::days(1);
            let agents = if index % 2 == 0 { 2 } else { 3 };
            let training = ObservedOutcomeExport {
                queue_id: Some("support-queue".into()),
                window_start_utc: stamp(training_start),
                observed_through_utc: stamp(target),
                observed_days: history.clone(),
                sla_days: None,
                resolved_within_sla_by_day: None,
            };
            let training_json = serde_json::to_string(&training).unwrap();
            let artifact = causal
                .add_artifact(
                    &evidence_scope,
                    "shadow_training_export",
                    &format!("training-{index}"),
                    "v1",
                    "support-lineage",
                    &training_json,
                    target.timestamp(),
                    retained_until.timestamp(),
                )
                .unwrap();
            causal_conn
                .execute(
                    "UPDATE causal_artifacts SET ingested_at=?1 WHERE id=?2",
                    params![target.timestamp() + 60, artifact.id],
                )
                .unwrap();
            let forecast = store
                .shadow_test_forecast_at(
                    &scope,
                    &format!("forecast-{index}"),
                    &artifact.id,
                    &stamp(target),
                    KnownDayInputs {
                        opening_backlog: backlog,
                        planned_agents: agents,
                        planned_fixed_extra_capacity: 0,
                    },
                    &historical.id,
                    target.timestamp() + 120,
                )
                .unwrap();
            let resolved = agents * 8;
            let observed = ObservedSupportDay {
                arrivals: 20,
                backlog_start: backlog,
                resolved,
                backlog_end: backlog + 20 - u64::from(resolved),
                agents,
                fixed_extra_capacity: 0,
            };
            let observation = ObservedOutcomeExport {
                queue_id: Some("support-queue".into()),
                window_start_utc: stamp(target),
                observed_through_utc: stamp(day_end),
                observed_days: vec![observed.clone()],
                sla_days: None,
                resolved_within_sla_by_day: None,
            };
            let observation_json = serde_json::to_string(&observation).unwrap();
            if index < 20 {
                let artifact = causal
                    .add_artifact(
                        &evidence_scope,
                        "shadow_observation_export",
                        &format!("observed-{index}"),
                        "v1",
                        "support-lineage",
                        &observation_json,
                        day_end.timestamp(),
                        retained_until.timestamp(),
                    )
                    .unwrap();
                causal_conn
                    .execute(
                        "UPDATE causal_artifacts SET ingested_at=?1 WHERE id=?2",
                        params![day_end.timestamp() + 1, artifact.id],
                    )
                    .unwrap();
                store
                    .shadow_test_score_at(
                        &scope,
                        &format!("score-{index}"),
                        &forecast.id,
                        &artifact.id,
                        day_end.timestamp() + 2,
                    )
                    .unwrap();
            } else {
                last_forecast_id = forecast.id;
                last_training_sha256 = forecast.training_sha256;
                last_observation_json = observation_json;
            }
            backlog = observed.backlog_end;
            history.push(observed);
        }
        let loaded_forecast = handle_decision_shadow_forecast_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "forecast_id":last_forecast_id,
            })),
        )
        .await;
        assert_eq!(loaded_forecast.status(), axum::http::StatusCode::OK);
        let loaded_forecast = response_json(loaded_forecast).await;
        assert!(loaded_forecast["forecast"]["known"]["opening_backlog"].is_string());
        assert!(loaded_forecast["forecast"]["forecast"]["predicted_backlog_end"].is_string());
        assert!(loaded_forecast["forecast"].get("observed_days").is_none());
        let training_id = loaded_forecast["forecast"]["training_artifact_id"]
            .as_str()
            .unwrap();
        let training_source = causal.source_text(&evidence_scope, training_id).unwrap();
        let forecast_retry = serde_json::json!({
            "tenant_id":"tenant-a", "acl":"private", "forecast_id":last_forecast_id,
            "policy_id":"historical-shadow",
            "target_day_utc":loaded_forecast["forecast"]["target_day_utc"],
            "known":{
                "opening_backlog":loaded_forecast["forecast"]["known"]["opening_backlog"]
                    .as_str().unwrap().parse::<u64>().unwrap(),
                "planned_agents":loaded_forecast["forecast"]["known"]["planned_agents"],
                "planned_fixed_extra_capacity":loaded_forecast["forecast"]["known"]["planned_fixed_extra_capacity"],
            },
            "training_source_json":training_source,
            "retention_until_utc":stamp(retained_until.clone()),
        });
        // A completed exact retry remains readable after its historical
        // issue deadline; changed inputs are never accepted as a retry.
        let retry_result = handle_decision_shadow_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            body(forecast_retry.clone()),
        )
        .await;
        assert_eq!(retry_result.status(), axum::http::StatusCode::OK);
        assert_eq!(
            response_json(retry_result).await["forecast"],
            loaded_forecast["forecast"]
        );
        let mut changed_known = forecast_retry.clone();
        changed_known["known"]["planned_agents"] = serde_json::json!(4);
        let rejected_known = handle_decision_shadow_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            body(changed_known),
        )
        .await;
        assert_eq!(rejected_known.status(), axum::http::StatusCode::CONFLICT);
        let mut changed_retention = forecast_retry.clone();
        changed_retention["retention_until_utc"] =
            serde_json::json!(stamp(retained_until + chrono::Duration::seconds(1)));
        let rejected_retention = handle_decision_shadow_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            body(changed_retention),
        )
        .await;
        assert_eq!(
            rejected_retention.status(),
            axum::http::StatusCode::CONFLICT
        );
        let late_forecast = handle_decision_shadow_forecast_create(
            State(state.clone()), admin_headers.clone(), body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "forecast_id":"late-replay",
                "policy_id":"historical-shadow", "target_day_utc":stamp(end-chrono::Duration::days(1)),
                "known":{"opening_backlog":backlog,"planned_agents":2,"planned_fixed_extra_capacity":0},
                "training_artifact_id":loaded_forecast["forecast"]["training_artifact_id"],
            })),
        ).await;
        assert_eq!(late_forecast.status(), axum::http::StatusCode::BAD_REQUEST);
        let incomplete = response_json(
            handle_decision_shadow_policy_assess(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "policy_id":"historical-shadow",
                })),
            )
            .await,
        )
        .await;
        assert_eq!(incomplete["assessment"]["complete"], false);
        assert_eq!(incomplete["assessment"]["day_status_counts"]["unscored"], 1);
        assert_eq!(
            incomplete["assessment"]["error_sums"],
            serde_json::Value::Null
        );
        let criteria = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "policy_id":"historical-shadow",
                "min_complete_days":21, "min_fixed_coverage_bps":0,
            })
        };
        let preview = response_json(
            handle_decision_shadow_screen_evaluate(
                State(state.clone()),
                admin_headers.clone(),
                body(criteria()),
            )
            .await,
        )
        .await;
        assert_eq!(
            preview["screen"]["report"]["eligible_for_human_review"],
            false
        );
        assert_eq!(preview["screen"]["record_sha256"], serde_json::Value::Null);
        let premature_screen = handle_decision_shadow_screen_save(
            State(state.clone()),
            admin_headers.clone(),
            body(criteria()),
        )
        .await;
        assert_eq!(
            premature_screen.status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let early_artifact = causal
            .add_artifact(
                &evidence_scope,
                "shadow_observation_export",
                "early-outcome",
                "v1",
                "support-lineage",
                &last_observation_json,
                end.timestamp(),
                i64::MAX,
            )
            .unwrap();
        causal_conn
            .execute(
                "UPDATE causal_artifacts SET ingested_at=?1 WHERE id=?2",
                params![end.timestamp() - 60, early_artifact.id],
            )
            .unwrap();
        let early_score = handle_decision_shadow_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "score_id":"early-score",
                "forecast_id":last_forecast_id, "observation_artifact_id":early_artifact.id,
            })),
        )
        .await;
        assert_eq!(early_score.status(), axum::http::StatusCode::BAD_REQUEST);
        let score_create = serde_json::json!({
            "tenant_id":"tenant-a", "acl":"private", "score_id":"final-score",
            "forecast_id":last_forecast_id, "observation_source_json":last_observation_json,
            "retention_until_utc":stamp(chrono::Utc::now()+chrono::Duration::days(30)),
        });
        // Both callers ingest before either commits. A test-only failure
        // sends A through the same rollback branch while B still holds its
        // distinct, uncommitted source artifact.
        //
        // The ready waits below are deadlock guards, not timing assertions:
        // under a full parallel `--lib` run (~7k tests) the two ingests can
        // sit behind SQLite busy waits for well over 10s, which is exactly
        // how this test flaked on 2026-09-29. 60s keeps the guard and stops
        // the false negative.
        let (a_ready_tx, a_ready_rx) = std::sync::mpsc::channel();
        let (b_ready_tx, b_ready_rx) = std::sync::mpsc::channel();
        let (release_a_tx, release_a_rx) = std::sync::mpsc::channel();
        let (release_b_tx, release_b_rx) = std::sync::mpsc::channel();
        let spawn_score = |store: DecisionStore,
                           scope: DecisionScope,
                           forecast_id: String,
                           source: String,
                           retention: String,
                           ready: std::sync::mpsc::Sender<String>,
                           release: std::sync::mpsc::Receiver<()>,
                           inject_failure: bool| {
            std::thread::spawn(move || {
                store.dashboard_test_create_shadow_score_after_source(
                    &scope,
                    "final-score",
                    &forecast_id,
                    &source,
                    &retention,
                    |artifact_id| {
                        ready.send(artifact_id.to_owned()).unwrap();
                        release.recv().unwrap();
                        if inject_failure {
                            Err(DecisionStoreError::VersionConflict)
                        } else {
                            Ok(())
                        }
                    },
                )
            })
        };
        let retention = score_create["retention_until_utc"]
            .as_str()
            .unwrap()
            .to_owned();
        let contender_a = spawn_score(
            store.clone(),
            scope.clone(),
            last_forecast_id.clone(),
            last_observation_json.clone(),
            retention.clone(),
            a_ready_tx,
            release_a_rx,
            true,
        );
        // Start B only once A is parked at its ready point (2026-09-29, same
        // fix as the SLA interleaving test on 09-28): launching both at once
        // let them race for the SQLite write lock during the source insert,
        // and under a full parallel `--lib` run the loser blew through the
        // 5s busy timeout and died silently, so the ready wait below timed
        // out. The property under test — B ingests while A still holds its
        // uncommitted source — is unchanged; only the racy start is gone.
        let source_a = a_ready_rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap();
        let contender_b = spawn_score(
            store.clone(),
            scope.clone(),
            last_forecast_id.clone(),
            last_observation_json.clone(),
            retention,
            b_ready_tx,
            release_b_rx,
            false,
        );
        let source_b = b_ready_rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap();
        assert_ne!(source_a, source_b);
        release_a_tx.send(()).unwrap();
        assert!(matches!(
            contender_a.join().unwrap(),
            Err(DecisionStoreError::VersionConflict)
        ));
        let (loser_content, loser_invalidated): (String, Option<i64>) = causal_conn
            .query_row(
                "SELECT content,invalidated_at FROM causal_artifacts WHERE id=?1",
                [&source_a],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(loser_content.is_empty());
        assert!(loser_invalidated.is_some());
        // The surviving source is still in flight when A's cleanup ends.
        assert_eq!(
            causal.source_text(&evidence_scope, &source_b).unwrap(),
            last_observation_json
        );
        release_b_tx.send(()).unwrap();
        let winner = contender_b.join().unwrap().unwrap();
        assert_eq!(winner.observation_artifact_id, source_b);
        let scored = handle_decision_shadow_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(score_create.clone()),
        )
        .await;
        assert_eq!(scored.status(), axum::http::StatusCode::OK);
        let scored = response_json(scored).await;
        assert!(scored["score"]["backlog_abs_error"].is_string());
        assert!(scored["score"].get("observed").is_none());
        let original_artifact_id = scored["score"]["observation_artifact_id"].as_str().unwrap();
        assert_eq!(original_artifact_id, source_b);
        // A sequential retry returns the exact completed record without
        // creating or erasing another source.
        let reused = handle_decision_shadow_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(score_create.clone()),
        )
        .await;
        assert_eq!(reused.status(), axum::http::StatusCode::OK);
        assert_eq!(response_json(reused).await, scored);
        assert_eq!(
            causal
                .source_text(&evidence_scope, original_artifact_id)
                .unwrap(),
            last_observation_json
        );

        let mut rejected_source: serde_json::Value =
            serde_json::from_str(&last_observation_json).unwrap();
        rejected_source["observed_days"][0]["arrivals"] = serde_json::json!(21);
        let prior_backlog = rejected_source["observed_days"][0]["backlog_end"]
            .as_u64()
            .unwrap();
        rejected_source["observed_days"][0]["backlog_end"] = serde_json::json!(prior_backlog + 1);
        let rejected_source_text = serde_json::to_string(&rejected_source).unwrap();
        let rejected_digest = format!("{:x}", Sha256::digest(rejected_source_text.as_bytes()));
        let mut changed_source = score_create.clone();
        changed_source["observation_source_json"] = serde_json::json!(rejected_source_text);
        let rejected_same_id = handle_decision_shadow_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(changed_source),
        )
        .await;
        assert_eq!(rejected_same_id.status(), axum::http::StatusCode::CONFLICT);
        let mut rejected_request = score_create.clone();
        rejected_request["score_id"] = serde_json::json!("duplicate-new-source");
        rejected_request["observation_source_json"] = serde_json::json!(rejected_source_text);
        let rejected = handle_decision_shadow_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(rejected_request),
        )
        .await;
        assert_eq!(rejected.status(), axum::http::StatusCode::CONFLICT);
        let (scrubbed, invalidated_at): (String, Option<i64>) = causal_conn
            .query_row(
                "SELECT content,invalidated_at FROM causal_artifacts
                 WHERE tenant_id=?1 AND acl=?2 AND kind='shadow_observation_export'
                 AND external_id LIKE 'duplicate-new-source:%' AND version=?3",
                params![scope.tenant_id, scope.acl, rejected_digest],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(scrubbed.is_empty());
        assert!(invalidated_at.is_some());
        assert_eq!(
            causal
                .source_text(&evidence_scope, original_artifact_id)
                .unwrap(),
            last_observation_json
        );
        let loaded_score = response_json(
            handle_decision_shadow_score_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "score_id":"final-score",
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded_score, scored);
        let assessment = response_json(
            handle_decision_shadow_policy_assess(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "policy_id":"historical-shadow",
                })),
            )
            .await,
        )
        .await;
        assert_eq!(assessment["assessment"]["complete"], true);
        assert_eq!(assessment["assessment"]["scored_days"], 21);
        assert!(assessment["assessment"]["error_sums"]["backlog"].is_string());
        assert!(assessment["assessment"]["fixed_prefix_interval"]["covered_points"].is_number());
        assert!(assessment["assessment"].get("days").is_none());
        assert!(
            assessment["assessment"]["fixed_prefix_interval"]
                .get("points")
                .is_none()
        );
        let saved_screen = handle_decision_shadow_screen_save(
            State(state.clone()),
            admin_headers.clone(),
            body(criteria()),
        )
        .await;
        assert_eq!(saved_screen.status(), axum::http::StatusCode::OK);
        let saved_screen = response_json(saved_screen).await;
        assert_eq!(
            saved_screen["screen"]["report"]["eligible_for_human_review"],
            true
        );
        let screen_hash = saved_screen["screen"]["replay_hash"]
            .as_str()
            .unwrap()
            .to_owned();
        let loaded_screen = response_json(
            handle_decision_shadow_screen_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded_screen, saved_screen);
        let request_review = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                "summary":"Inspect synthetic aggregate shadow history", "ttl_seconds":3600,
            })
        };
        let requested = handle_decision_shadow_screen_review_request(
            State(state.clone()),
            admin_headers.clone(),
            body(request_review()),
        )
        .await;
        assert_eq!(requested.status(), axum::http::StatusCode::OK);
        let requested = response_json(requested).await;
        assert_eq!(requested["review"]["status"], "pending");
        let approval_id = requested["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let review_status = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                "approval_id":approval_id,
            })
        };
        let wrong_scope = handle_decision_shadow_screen_review_status(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "replay_hash":screen_hash,
                "approval_id":approval_id,
            })),
        )
        .await;
        assert_eq!(wrong_scope.status(), axum::http::StatusCode::NOT_FOUND);
        let broker = crate::approval::ApprovalBroker::open(&home).unwrap();
        broker
            .decide(
                &crate::approval::ApprovalId::from(approval_id.clone()),
                true,
                "human",
            )
            .await
            .unwrap();
        let approved = response_json(
            handle_decision_shadow_screen_review_status(
                State(state.clone()),
                admin_headers.clone(),
                body(review_status()),
            )
            .await,
        )
        .await;
        assert_eq!(approved["review"]["status"], "approved");
        let denied_link = response_json(
            handle_decision_shadow_screen_review_request(
                State(state.clone()),
                admin_headers.clone(),
                body(request_review()),
            )
            .await,
        )
        .await;
        let denied_id = denied_link["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        broker
            .decide(
                &crate::approval::ApprovalId::from(denied_id.clone()),
                false,
                "human",
            )
            .await
            .unwrap();
        let denied_status = response_json(
            handle_decision_shadow_screen_review_status(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                    "approval_id":denied_id,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(denied_status["review"]["status"], "denied");
        let expiring = response_json(
            handle_decision_shadow_screen_review_request(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                    "summary":"Expire synthetic inspection", "ttl_seconds":1,
                })),
            )
            .await,
        )
        .await;
        let expiring_id = expiring["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        let expired = response_json(
            handle_decision_shadow_screen_review_status(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                    "approval_id":expiring_id,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(expired["review"]["status"], "expired");
        store
            .revoke_source_version(&scope, &last_training_sha256)
            .unwrap();
        let revoked_forecast = handle_decision_shadow_forecast_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "forecast_id":last_forecast_id,
            })),
        )
        .await;
        assert_eq!(revoked_forecast.status(), axum::http::StatusCode::GONE);
        let revoked_screen = handle_decision_shadow_screen_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
            })),
        )
        .await;
        assert_eq!(revoked_screen.status(), axum::http::StatusCode::GONE);
        let revoked_review = handle_decision_shadow_screen_review_status(
            State(state),
            admin_headers,
            body(review_status()),
        )
        .await;
        assert_eq!(revoked_review.status(), axum::http::StatusCode::GONE);
    }
}

#[cfg(test)]
mod decision_sla_shadow_api_tests {
    use super::*;
    use crate::decision_store::c7_synthetic_shadow_harness::seed_sla_dashboard_window;
    use duduclaw_auth::UserRole;
    use duduclaw_memory::causal::EvidenceScope;
    use rusqlite::{Connection, params};

    fn body(value: serde_json::Value) -> Bytes {
        Bytes::from(serde_json::to_vec(&value).unwrap())
    }

    async fn response_json(response: axum::response::Response) -> serde_json::Value {
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 256 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn shadow_sla_http_binds_prospective_sources_and_review_states() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "sla-shadow-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "sla-shadow-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"sla-shadow-api-test-secret-32-bytes!!"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home.clone(),
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let causal = CausalStore::new(home.join("memory.db"));
        let store = DecisionStore::with_causal_store(home.join("decisions.db"), causal.clone());
        let scope = DecisionScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let evidence_scope = EvidenceScope {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
        };
        // Test-only historical time seam: production request bodies cannot
        // specify these timestamps or backdate an SLA commitment.
        let retained_until = chrono::Utc::now() + chrono::Duration::days(30);
        let retention_utc = retained_until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let seed = seed_sla_dashboard_window(
            &store,
            &causal,
            &scope,
            &evidence_scope,
            "sla-dashboard-policy",
            retained_until.timestamp(),
        );
        let mut seen = Vec::new();

        let denied = handle_decision_shadow_sla_forecast_load(
            State(state.clone()),
            employee_headers,
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "sla_id":seed.last_sla_forecast_id,
            })),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let unknown = handle_decision_shadow_sla_forecast_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "sla_id":seed.last_sla_forecast_id,
                "ticket_secret":"secret-ticket-id",
            })),
        )
        .await;
        assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);
        let unknown = response_json(unknown).await;
        assert!(!unknown.to_string().contains("secret-ticket-id"));
        seen.push(unknown);

        let loaded = handle_decision_shadow_sla_forecast_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "sla_id":seed.last_sla_forecast_id,
            })),
        )
        .await;
        assert_eq!(loaded.status(), axum::http::StatusCode::OK);
        let loaded = response_json(loaded).await;
        assert!(loaded["sla_forecast"]["opening"]["opening_backlog"].is_string());
        assert!(loaded["sla_forecast"]["opening"]["prior_resolved_ticket_count"].is_number());
        assert!(loaded["sla_forecast"]["prediction"]["predicted_resolved_within_sla"].is_number());
        assert!(loaded["sla_forecast"]["baselines"]["seven_day_mean"].is_number());
        assert!(loaded["sla_forecast"].get("inputs").is_none());
        let opening_sha256 = loaded["sla_forecast"]["opening_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        seen.push(loaded.clone());

        let opening_sources = || -> i64 {
            Connection::open(causal.path())
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM causal_artifacts
                     WHERE tenant_id=?1 AND acl=?2 AND kind='shadow_sla_opening_export'",
                    params![scope.tenant_id, scope.acl],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let sources_before_retry = opening_sources();
        let forecast_retry = serde_json::json!({
            "tenant_id":"tenant-a", "acl":"private", "sla_id":seed.last_sla_forecast_id,
            "forecast_id":seed.last_forecast_id, "model_version":seed.model_version,
            "opening_source_json":seed.last_opening_json, "retention_until_utc":retention_utc,
        });
        // The opening export carries every open ticket identity, so this body
        // is far past the 16 KiB decision-model request cap.
        let retry_body = body(forecast_retry.clone());
        assert!(retry_body.len() > 16 * 1024);
        assert!(retry_body.len() < MAX_SHADOW_SLA_SOURCE_BODY_BYTES);
        let retried = handle_decision_shadow_sla_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            retry_body,
        )
        .await;
        assert_eq!(retried.status(), axum::http::StatusCode::OK);
        let retried = response_json(retried).await;
        assert_eq!(retried["sla_forecast"], loaded["sla_forecast"]);
        seen.push(retried);

        let mut oversized = forecast_retry.clone();
        oversized["opening_source_json"] =
            serde_json::json!("x".repeat(MAX_SHADOW_SLA_SOURCE_BODY_BYTES));
        let too_large = handle_decision_shadow_sla_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            body(oversized),
        )
        .await;
        assert_eq!(
            too_large.status(),
            axum::http::StatusCode::PAYLOAD_TOO_LARGE
        );
        let mut past_source_cap = forecast_retry.clone();
        past_source_cap["opening_source_json"] = serde_json::json!("x".repeat(2 * 1024 * 1024 + 1));
        let refused = handle_decision_shadow_sla_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            body(past_source_cap),
        )
        .await;
        assert_eq!(refused.status(), axum::http::StatusCode::BAD_REQUEST);

        let mut changed_retention = forecast_retry.clone();
        changed_retention["retention_until_utc"] = serde_json::json!(
            (retained_until + chrono::Duration::seconds(1))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        );
        let conflicted = handle_decision_shadow_sla_forecast_create(
            State(state.clone()),
            admin_headers.clone(),
            body(changed_retention),
        )
        .await;
        assert_eq!(conflicted.status(), axum::http::StatusCode::CONFLICT);
        assert_eq!(opening_sources(), sources_before_retry);

        let score_create = serde_json::json!({
            "tenant_id":"tenant-a", "acl":"private", "score_id":"sla-score-dashboard",
            "sla_forecast_id":seed.last_sla_forecast_id,
            "aggregate_score_id":seed.last_aggregate_score_id,
            "observation_source_json":seed.last_observation_json,
            "retention_until_utc":retention_utc,
        });
        let scored = handle_decision_shadow_sla_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(score_create.clone()),
        )
        .await;
        assert_eq!(scored.status(), axum::http::StatusCode::OK);
        let scored = response_json(scored).await;
        assert!(scored["sla_score"]["abs_error"].is_string());
        assert!(scored["sla_score"]["observed_resolved_within_sla"].is_string());
        assert_eq!(scored["sla_score"]["correction_revision"], false);
        assert!(scored["sla_score"].get("observed").is_none());
        seen.push(scored.clone());
        let reused = handle_decision_shadow_sla_score_create(
            State(state.clone()),
            admin_headers.clone(),
            body(score_create),
        )
        .await;
        assert_eq!(reused.status(), axum::http::StatusCode::OK);
        assert_eq!(response_json(reused).await, scored);

        let loaded_score = response_json(
            handle_decision_shadow_sla_score_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "score_id":"sla-score-dashboard",
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded_score, scored);
        seen.push(loaded_score);
        let current_score = response_json(
            handle_decision_shadow_sla_score_load_current(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private",
                    "sla_forecast_id":seed.last_sla_forecast_id,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(current_score, scored);
        seen.push(current_score);

        let assessment = response_json(
            handle_decision_shadow_sla_policy_assess(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "policy_id":seed.policy_id,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(assessment["assessment"]["complete"], true);
        assert_eq!(assessment["assessment"]["scored_days"], 21);
        assert_eq!(assessment["assessment"]["day_status_counts"]["scored"], 21);
        assert!(assessment["assessment"]["error_sums"]["model"].is_string());
        assert!(assessment["assessment"].get("days").is_none());
        assert!(
            assessment["assessment"]["fixed_prefix_interval"]
                .get("points")
                .is_none()
        );
        seen.push(assessment);

        let criteria = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "policy_id":seed.policy_id,
                "min_complete_days":21, "min_fixed_coverage_bps":8000,
            })
        };
        let preview = response_json(
            handle_decision_sla_shadow_screen_evaluate(
                State(state.clone()),
                admin_headers.clone(),
                body(criteria()),
            )
            .await,
        )
        .await;
        assert_eq!(preview["screen"]["record_sha256"], serde_json::Value::Null);
        assert_eq!(
            preview["screen"]["report"]["eligible_for_human_review"],
            true
        );
        seen.push(preview);
        let saved_screen = handle_decision_sla_shadow_screen_save(
            State(state.clone()),
            admin_headers.clone(),
            body(criteria()),
        )
        .await;
        assert_eq!(saved_screen.status(), axum::http::StatusCode::OK);
        let saved_screen = response_json(saved_screen).await;
        assert_eq!(
            saved_screen["screen"]["report"]["eligible_for_human_review"],
            true
        );
        let screen_hash = saved_screen["screen"]["replay_hash"]
            .as_str()
            .unwrap()
            .to_owned();
        seen.push(saved_screen.clone());
        let loaded_screen = response_json(
            handle_decision_sla_shadow_screen_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded_screen, saved_screen);
        seen.push(loaded_screen);

        let requested = handle_decision_sla_shadow_screen_review_request(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                "summary":"Inspect synthetic ticket-SLA shadow history", "ttl_seconds":3600,
            })),
        )
        .await;
        assert_eq!(requested.status(), axum::http::StatusCode::OK);
        let requested = response_json(requested).await;
        assert_eq!(requested["review"]["status"], "pending");
        let approval_id = requested["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        seen.push(requested);
        let review_status = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                "approval_id":approval_id,
            })
        };
        let wrong_scope = handle_decision_sla_shadow_screen_review_status(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "replay_hash":screen_hash,
                "approval_id":approval_id,
            })),
        )
        .await;
        assert_eq!(wrong_scope.status(), axum::http::StatusCode::NOT_FOUND);
        let broker = crate::approval::ApprovalBroker::open(&home).unwrap();
        broker
            .decide(
                &crate::approval::ApprovalId::from(approval_id.clone()),
                true,
                "human",
            )
            .await
            .unwrap();
        let approved = response_json(
            handle_decision_sla_shadow_screen_review_status(
                State(state.clone()),
                admin_headers.clone(),
                body(review_status()),
            )
            .await,
        )
        .await;
        assert_eq!(approved["review"]["status"], "approved");
        seen.push(approved);

        // No response may carry ticket identities or raw source rows.
        let rendered = serde_json::to_string(&seen).unwrap();
        for forbidden in [
            "ticket_id",
            "opening_tickets",
            "prior_resolved_tickets",
            "\"tickets\"",
            "opening-0",
            "prior-0-0",
            "arrival-20-0",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "SLA dashboard response leaked {forbidden}"
            );
        }

        store
            .revoke_source_version(&scope, &opening_sha256)
            .unwrap();
        let revoked_forecast = handle_decision_shadow_sla_forecast_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "sla_id":seed.last_sla_forecast_id,
            })),
        )
        .await;
        assert_eq!(revoked_forecast.status(), axum::http::StatusCode::GONE);
        let revoked_screen = handle_decision_sla_shadow_screen_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
            })),
        )
        .await;
        assert_eq!(revoked_screen.status(), axum::http::StatusCode::GONE);
        let revoked_review = handle_decision_sla_shadow_screen_review_status(
            State(state),
            admin_headers,
            body(review_status()),
        )
        .await;
        assert_eq!(revoked_review.status(), axum::http::StatusCode::GONE);
    }
}

#[cfg(test)]
mod decision_model_candidate_api_tests {
    use super::*;
    use crate::decision_calibration::ObservedSupportDay;
    use crate::decision_ingest::{
        DailyStaffing, SupportPilotExport, TicketEvent, derive_ticket_sla_labels,
    };
    use crate::decision_sim::{DecisionSnapshot, QueueModel, StaffingScenario};
    use crate::decision_store::ObservedOutcomeExport;
    use duduclaw_auth::UserRole;
    use rusqlite::{Connection, params};
    use sha2::{Digest, Sha256};
    use std::collections::VecDeque;

    fn body(value: serde_json::Value) -> Bytes {
        Bytes::from(serde_json::to_vec(&value).unwrap())
    }

    async fn json_response(response: axum::response::Response) -> serde_json::Value {
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn model_candidate_http_requires_scope_timing_and_active_sources() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "candidate-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "candidate-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"candidate-api-test-secret-32-bytes!!!"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home.clone(),
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let scope = DecisionScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let start = chrono::Utc::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            - chrono::Duration::days(30);
        let training_source = format!("{:x}", Sha256::digest(b"candidate-training-source"));
        let target_source = format!("{:x}", Sha256::digest(b"candidate-target-source"));
        let timestamp = |days| {
            (start + chrono::Duration::days(days))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let snapshot = DecisionSnapshot {
            id: "candidate-training".into(),
            queue_id: Some("support".into()),
            data_cutoff_utc: timestamp(0),
            source_version_hashes: vec![training_source.clone()],
            seed: 1,
            arrivals_by_day: vec![5; 7],
            initial_backlog: vec![],
        };
        let model = QueueModel {
            version: "parent-model".into(),
            service_capacity_per_agent_day: 2,
            sla_days: 2,
            staff_cost_cents_per_agent_day: 100,
        };
        let scenario = StaffingScenario {
            id: "staffing".into(),
            agents_by_day: vec![1; 7],
            fixed_extra_capacity_by_day: vec![0; 7],
        };
        store.put_snapshot(&scope, &snapshot).unwrap();
        store.put_model(&scope, &model).unwrap();
        store.put_scenario(&scope, &scenario).unwrap();
        let original_run = store
            .put_daily_run(&scope, &snapshot.id, &model.version, &scenario.id)
            .unwrap();
        let conn = Connection::open(store.path()).unwrap();
        conn.execute(
            "UPDATE decision_inputs SET created_at=?1 WHERE tenant_id=?2 AND acl=?3 AND kind='daily_run' AND input_id=?4",
            params![start.timestamp() - 86_400, scope.tenant_id, scope.acl, original_run.replay_hash],
        ).unwrap();
        let observed_days = (0..7)
            .map(|day| ObservedSupportDay {
                arrivals: 5,
                backlog_start: day * 2,
                resolved: 3,
                backlog_end: (day + 1) * 2,
                agents: 1,
                fixed_extra_capacity: 0,
            })
            .collect::<Vec<_>>();
        let observed = ObservedOutcomeExport {
            sla_days: None,
            resolved_within_sla_by_day: None,
            queue_id: Some("support".into()),
            window_start_utc: timestamp(0),
            observed_through_utc: timestamp(7),
            observed_days: observed_days.clone(),
        };
        store
            .record_observed_outcome(
                &scope,
                "training-observed",
                &snapshot.id,
                &model.version,
                &scenario.id,
                &original_run.replay_hash,
                "recorder",
                &serde_json::to_vec(&observed).unwrap(),
            )
            .unwrap();
        let fit_request = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"capacity-fit",
                "outcome_id":"training-observed", "min_saturated_days":3,
                "training_days":4,
            })
        };
        let fit_denied = handle_decision_outcome_fit_create(
            State(state.clone()),
            employee_headers.clone(),
            body(fit_request()),
        )
        .await;
        assert_eq!(fit_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let unknown_fit = handle_decision_outcome_fit_create(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"capacity-fit",
                "outcome_id":"training-observed", "min_saturated_days":3,
                "training_days":4, "ticket_secret":"raw-ticket-secret",
            })),
        )
        .await;
        assert_eq!(unknown_fit.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(
            !json_response(unknown_fit)
                .await
                .to_string()
                .contains("raw-ticket-secret")
        );
        let short_fit = handle_decision_outcome_fit_create(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"short-fit",
                "outcome_id":"training-observed", "min_saturated_days":3,
                "training_days":5,
            })),
        )
        .await;
        assert_eq!(short_fit.status(), axum::http::StatusCode::BAD_REQUEST);
        let fit_response = handle_decision_outcome_fit_create(
            State(state.clone()),
            admin_headers.clone(),
            body(fit_request()),
        )
        .await;
        assert_eq!(fit_response.status(), axum::http::StatusCode::OK);
        let fit_response = json_response(fit_response).await;
        assert_eq!(fit_response["fit"]["fit"]["service_per_agent_day"], 3);
        assert!(fit_response["fit"]["holdout"]["candidate_abs_error_sum"].is_string());
        assert!(fit_response["fit"].get("observed_days").is_none());
        let fit_loaded = json_response(
            handle_decision_outcome_fit_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "fit_id":"capacity-fit",
                })),
            )
            .await,
        )
        .await;
        assert_eq!(fit_loaded, fit_response);
        let fit_wrong_scope = handle_decision_outcome_fit_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "fit_id":"capacity-fit",
            })),
        )
        .await;
        assert_eq!(fit_wrong_scope.status(), axum::http::StatusCode::NOT_FOUND);
        let failed_screen = handle_decision_outcome_screen_save(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"capacity-fit",
                "min_saturated_days":5, "min_holdout_days":4,
            })),
        )
        .await;
        assert_eq!(failed_screen.status(), axum::http::StatusCode::OK);
        let failed_screen = json_response(failed_screen).await;
        assert_eq!(
            failed_screen["screen"]["report"]["eligible_for_human_review"],
            false
        );
        let refused_review = handle_decision_outcome_screen_review_request(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private",
                "replay_hash":failed_screen["screen"]["replay_hash"],
                "summary":"Inspect failed screen", "ttl_seconds":3600,
            })),
        )
        .await;
        assert_eq!(refused_review.status(), axum::http::StatusCode::CONFLICT);
        let screen_response = handle_decision_outcome_screen_save(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"capacity-fit",
                "min_saturated_days":3, "min_holdout_days":3,
            })),
        )
        .await;
        assert_eq!(screen_response.status(), axum::http::StatusCode::OK);
        let screen_response = json_response(screen_response).await;
        let screen = &screen_response["screen"];
        assert_eq!(screen["report"]["eligible_for_human_review"], true);
        assert!(screen["report"]["holdout"]["candidate_abs_error_sum"].is_string());
        let screen_hash = screen["replay_hash"].as_str().unwrap().to_owned();
        let screen_loaded = json_response(
            handle_decision_outcome_screen_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(screen_loaded, screen_response);
        let review_request = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                "summary":"Inspect synthetic capacity fit", "ttl_seconds":3600,
            })
        };
        let requested_review = handle_decision_outcome_screen_review_request(
            State(state.clone()),
            admin_headers.clone(),
            body(review_request()),
        )
        .await;
        assert_eq!(requested_review.status(), axum::http::StatusCode::OK);
        let requested_review = json_response(requested_review).await;
        assert_eq!(requested_review["review"]["status"], "pending");
        let approval_id = requested_review["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let review_status_request = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                "approval_id":approval_id,
            })
        };
        let wrong_review_scope = handle_decision_outcome_screen_review_status(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "replay_hash":screen_hash,
                "approval_id":approval_id,
            })),
        )
        .await;
        assert_eq!(
            wrong_review_scope.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let wrong_review_hash = handle_decision_outcome_screen_review_status(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":"0".repeat(64),
                "approval_id":approval_id,
            })),
        )
        .await;
        assert_eq!(wrong_review_hash.status(), axum::http::StatusCode::CONFLICT);
        let broker = crate::approval::ApprovalBroker::open(&home).unwrap();
        broker
            .decide(
                &crate::approval::ApprovalId::from(approval_id.clone()),
                true,
                "human-reviewer",
            )
            .await
            .unwrap();
        let approved_review = handle_decision_outcome_screen_review_status(
            State(state.clone()),
            admin_headers.clone(),
            body(review_status_request()),
        )
        .await;
        assert_eq!(approved_review.status(), axum::http::StatusCode::OK);
        let approved_review = json_response(approved_review).await;
        assert_eq!(approved_review["review"]["status"], "approved");
        assert_eq!(approved_review["review"]["decided_by"], "human-reviewer");
        let denied_link = json_response(
            handle_decision_outcome_screen_review_request(
                State(state.clone()),
                admin_headers.clone(),
                body(review_request()),
            )
            .await,
        )
        .await;
        let denied_id = denied_link["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        broker
            .decide(
                &crate::approval::ApprovalId::from(denied_id.clone()),
                false,
                "human-reviewer",
            )
            .await
            .unwrap();
        let denied_status = json_response(
            handle_decision_outcome_screen_review_status(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                    "approval_id":denied_id,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(denied_status["review"]["status"], "denied");
        let expiring_link = json_response(
            handle_decision_outcome_screen_review_request(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                    "summary":"Expire this inspection", "ttl_seconds":1,
                })),
            )
            .await,
        )
        .await;
        let expiring_id = expiring_link["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        let expired_status = json_response(
            handle_decision_outcome_screen_review_status(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
                    "approval_id":expiring_id,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(expired_status["review"]["status"], "expired");
        let mut late_snapshot = snapshot.clone();
        late_snapshot.id = "late-training".into();
        store.put_snapshot(&scope, &late_snapshot).unwrap();
        let late_run = store
            .put_daily_run(&scope, &late_snapshot.id, &model.version, &scenario.id)
            .unwrap();
        store
            .record_observed_outcome(
                &scope,
                "late-training-observed",
                &late_snapshot.id,
                &model.version,
                &scenario.id,
                &late_run.replay_hash,
                "recorder",
                &serde_json::to_vec(&observed).unwrap(),
            )
            .unwrap();
        let late_fit = handle_decision_outcome_fit_create(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"late-capacity-fit",
                "outcome_id":"late-training-observed", "min_saturated_days":3,
                "training_days":4,
            })),
        )
        .await;
        assert_eq!(late_fit.status(), axum::http::StatusCode::OK);
        let late_screen = json_response(
            handle_decision_outcome_screen_save(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "fit_id":"late-capacity-fit",
                    "min_saturated_days":3, "min_holdout_days":3,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(
            late_screen["screen"]["report"]["eligible_for_human_review"],
            false
        );
        assert!(
            late_screen["screen"]["report"]["failed_checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "run_not_committed_before_observation_window")
        );
        let late_review = handle_decision_outcome_screen_review_request(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private",
                "replay_hash":late_screen["screen"]["replay_hash"],
                "summary":"Late observation", "ttl_seconds":3600,
            })),
        )
        .await;
        assert_eq!(late_review.status(), axum::http::StatusCode::CONFLICT);
        let create = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "candidate_id":"capacity-v2",
                "screen_replay_hash":screen_hash,
            })
        };
        let unauthorized = handle_decision_model_candidate_create(
            State(state.clone()),
            employee_headers,
            body(create()),
        )
        .await;
        assert_eq!(unauthorized.status(), axum::http::StatusCode::FORBIDDEN);
        let missing = handle_decision_model_candidate_create(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "candidate_id":"missing-screen",
                "screen_replay_hash":"0".repeat(64),
            })),
        )
        .await;
        assert_eq!(missing.status(), axum::http::StatusCode::NOT_FOUND);
        let unknown_field = handle_decision_model_candidate_create(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "candidate_id":"capacity-v2",
                "screen_replay_hash":screen_hash, "ticket_secret":"raw-ticket-secret",
            })),
        )
        .await;
        assert_eq!(unknown_field.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(
            !json_response(unknown_field)
                .await
                .to_string()
                .contains("raw-ticket-secret")
        );
        let created = handle_decision_model_candidate_create(
            State(state.clone()),
            admin_headers.clone(),
            body(create()),
        )
        .await;
        assert_eq!(created.status(), axum::http::StatusCode::OK);
        let created = json_response(created).await;
        assert_eq!(
            created["candidate"]["model"]["service_capacity_per_agent_day"],
            3
        );
        // The lineage list is sorted, and the sibling observation digest is
        // derived from today's date, so its position relative to the fixed
        // training digest flips with the calendar. Assert membership, not
        // index: indexing here made this test fail on roughly half of all days.
        assert!(
            created["candidate"]["source_version_hashes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == &serde_json::Value::String(training_source.clone()))
        );
        assert!(created["candidate"]["record_sha256"].as_str().is_some());
        let repeat = json_response(
            handle_decision_model_candidate_create(
                State(state.clone()),
                admin_headers.clone(),
                body(create()),
            )
            .await,
        )
        .await;
        assert_eq!(repeat, created);
        let wrong_scope = handle_decision_model_candidate_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "candidate_id":"capacity-v2",
            })),
        )
        .await;
        assert_eq!(wrong_scope.status(), axum::http::StatusCode::NOT_FOUND);
        let loaded = json_response(
            handle_decision_model_candidate_load(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "candidate_id":"capacity-v2",
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded, created);
        assert!(matches!(
            store.get::<QueueModel>(&scope, "model", "capacity-v2"),
            Err(DecisionStoreError::NotFound)
        ));

        let mut target = snapshot.clone();
        target.id = "later-snapshot".into();
        target.data_cutoff_utc = timestamp(10);
        target.source_version_hashes = vec![target_source.clone()];
        store.put_snapshot(&scope, &target).unwrap();
        let compare = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "candidate_id":"capacity-v2",
                "target_snapshot_id":target.id, "scenario_id":scenario.id,
            })
        };
        let compared = handle_decision_model_candidate_compare(
            State(state.clone()),
            admin_headers.clone(),
            body(compare()),
        )
        .await;
        assert_eq!(compared.status(), axum::http::StatusCode::OK);
        let compared = json_response(compared).await;
        assert!(compared["run"]["replay_hash"].as_str().is_some());
        // KPIs and deltas travel as decimal strings: a JSON number cannot
        // carry them exactly once they pass 2^53, and the dashboard re-derives
        // the deltas from them with BigInt.
        assert!(
            compared["run"]["parent"]["final_backlog"]
                .as_str()
                .is_some_and(|value| value.parse::<u64>().is_ok())
        );
        assert!(compared["run"]["parent"].get("days").is_none());
        assert!(
            compared["run"]["final_backlog_delta"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                < 0
        );
        let replay_hash = compared["run"]["replay_hash"].as_str().unwrap().to_owned();
        let loaded_run = json_response(
            handle_decision_model_candidate_load_run(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":replay_hash,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded_run, compared);
        let target_run = store
            .put_daily_run(&scope, &target.id, &model.version, &scenario.id)
            .unwrap();
        conn.execute(
            "UPDATE decision_inputs SET created_at=?1 WHERE tenant_id=?2 AND acl=?3 AND kind='daily_run' AND input_id=?4",
            params![(start + chrono::Duration::days(9)).timestamp(), scope.tenant_id, scope.acl, target_run.replay_hash],
        ).unwrap();
        let mut tickets = Vec::<TicketEvent>::new();
        let mut staffing = Vec::<DailyStaffing>::new();
        let mut pending_tickets = VecDeque::<usize>::new();
        for day in 0..7 {
            let day_utc = timestamp(10 + day);
            staffing.push(DailyStaffing {
                queue_id: Some("support".into()),
                day_utc: day_utc.clone(),
                agents: 1,
                fixed_extra_capacity: 0,
            });
            for ticket in 0..5 {
                pending_tickets.push_back(tickets.len());
                tickets.push(TicketEvent {
                    queue_id: Some("support".into()),
                    ticket_id: format!("secret-ticket-{day}-{ticket}"),
                    created_at_utc: day_utc.clone(),
                    resolved_at_utc: None,
                });
            }
            for _ in 0..3 {
                let index = pending_tickets.pop_front().unwrap();
                tickets[index].resolved_at_utc = Some(
                    (start + chrono::Duration::days(10 + day) + chrono::Duration::hours(12))
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                );
            }
        }
        let ticket_rows_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(&tickets, &staffing)).unwrap())
        );
        let ticket_export = SupportPilotExport {
            snapshot_id: target.id.clone(),
            baseline_scenario_id: scenario.id.clone(),
            window_start_utc: timestamp(10),
            data_cutoff_utc: timestamp(17),
            source_version_hashes: vec![ticket_rows_sha256],
            seed: 1,
            horizon_days: 7,
            tickets,
            staffing,
        };
        let ticket_source_bytes = serde_json::to_vec(&ticket_export).unwrap();
        let ticket_source_sha256 = format!("{:x}", Sha256::digest(&ticket_source_bytes));
        let later = ObservedOutcomeExport {
            sla_days: Some(model.sla_days),
            resolved_within_sla_by_day: Some(
                derive_ticket_sla_labels(&ticket_export, model.sla_days).unwrap(),
            ),
            queue_id: Some("support".into()),
            window_start_utc: timestamp(10),
            observed_through_utc: timestamp(17),
            observed_days,
        };
        store
            .record_observed_outcome_with_ticket_source(
                &scope,
                "later-observed",
                &target.id,
                &model.version,
                &scenario.id,
                &target_run.replay_hash,
                "recorder",
                &serde_json::to_vec(&later).unwrap(),
                &ticket_source_bytes,
                &(chrono::Utc::now() + chrono::Duration::days(30))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            )
            .unwrap();
        let score = || {
            serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "comparison_run_hash":replay_hash,
                "outcome_id":"later-observed",
            })
        };
        let late = handle_decision_model_candidate_score(
            State(state.clone()),
            admin_headers.clone(),
            body(score()),
        )
        .await;
        assert_eq!(late.status(), axum::http::StatusCode::BAD_REQUEST);
        conn.execute(
            "UPDATE decision_inputs SET created_at=?1 WHERE tenant_id=?2 AND acl=?3 AND kind='outcome_model_candidate' AND input_id='capacity-v2'",
            params![(start + chrono::Duration::days(8)).timestamp(), scope.tenant_id, scope.acl],
        ).unwrap();
        conn.execute(
            "UPDATE decision_inputs SET created_at=?1 WHERE tenant_id=?2 AND acl=?3 AND kind='outcome_model_candidate_run' AND input_id=?4",
            params![(start + chrono::Duration::days(9)).timestamp(), scope.tenant_id, scope.acl, replay_hash],
        ).unwrap();
        let scored = handle_decision_model_candidate_score(
            State(state.clone()),
            admin_headers.clone(),
            body(score()),
        )
        .await;
        assert_eq!(scored.status(), axum::http::StatusCode::OK);
        let scored = json_response(scored).await;
        assert_eq!(
            scored["score"]["status"],
            "exploratory_locally_timed_forecast_diagnostic"
        );
        assert_eq!(scored["score"]["candidate"]["backlog_abs_error_sum"], "0");
        assert!(scored["score"]["parent"]["backlog_abs_error_sum"].is_string());
        assert!(scored["score"]["candidate"].get("observed_days").is_none());
        assert_eq!(
            scored["score"]["ticket_source_sha256"],
            ticket_source_sha256
        );
        assert!(scored["score"]["ticket_source_retention_until_utc"].is_string());
        assert!(scored["score"]["candidate"]["resolved_within_sla_abs_error_sum"].is_string());
        assert!(!scored.to_string().contains("secret-ticket-"));
        let score_hash = scored["score"]["replay_hash"].as_str().unwrap().to_owned();
        let loaded_score = json_response(
            handle_decision_model_candidate_load_score(
                State(state.clone()),
                admin_headers.clone(),
                body(serde_json::json!({
                    "tenant_id":"tenant-a", "acl":"private", "replay_hash":score_hash,
                })),
            )
            .await,
        )
        .await;
        assert_eq!(loaded_score, scored);
        let wrong_score = handle_decision_model_candidate_load_score(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"other", "acl":"private", "replay_hash":score_hash,
            })),
        )
        .await;
        assert_eq!(wrong_score.status(), axum::http::StatusCode::NOT_FOUND);

        let mut pending = target.clone();
        pending.id = "pending-upload-snapshot".into();
        store.put_snapshot(&scope, &pending).unwrap();
        conn.execute(
            "INSERT INTO decision_operator_pilot_imports
             (tenant_id,acl,snapshot_id,request_sha256,source_sha256,model_version,baseline_scenario_id,alternative_scenario_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![scope.tenant_id, scope.acl, pending.id, "0".repeat(64), target_source,
                model.version, scenario.id, "unused-alternative"],
        ).unwrap();
        let pending_compare = handle_decision_model_candidate_compare(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "candidate_id":"capacity-v2",
                "target_snapshot_id":pending.id, "scenario_id":scenario.id,
            })),
        )
        .await;
        assert_eq!(pending_compare.status(), axum::http::StatusCode::NOT_FOUND);
        store
            .revoke_source_version(&scope, &target.source_version_hashes[0])
            .unwrap();
        let revoked_run = handle_decision_model_candidate_load_run(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":replay_hash,
            })),
        )
        .await;
        assert_eq!(revoked_run.status(), axum::http::StatusCode::GONE);
        let revoked_score = handle_decision_model_candidate_load_score(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":score_hash,
            })),
        )
        .await;
        assert_eq!(revoked_score.status(), axum::http::StatusCode::GONE);
        store
            .revoke_source_version(&scope, &training_source)
            .unwrap();
        let revoked_fit = handle_decision_outcome_fit_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "fit_id":"capacity-fit",
            })),
        )
        .await;
        assert_eq!(revoked_fit.status(), axum::http::StatusCode::GONE);
        let revoked_screen = handle_decision_outcome_screen_load(
            State(state.clone()),
            admin_headers.clone(),
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "replay_hash":screen_hash,
            })),
        )
        .await;
        assert_eq!(revoked_screen.status(), axum::http::StatusCode::GONE);
        let revoked_review = handle_decision_outcome_screen_review_status(
            State(state.clone()),
            admin_headers.clone(),
            body(review_status_request()),
        )
        .await;
        assert_eq!(revoked_review.status(), axum::http::StatusCode::GONE);
        let revoked_candidate = handle_decision_model_candidate_load(
            State(state),
            admin_headers,
            body(serde_json::json!({
                "tenant_id":"tenant-a", "acl":"private", "candidate_id":"capacity-v2",
            })),
        )
        .await;
        assert_eq!(revoked_candidate.status(), axum::http::StatusCode::GONE);
    }
}

#[cfg(test)]
mod causal_curation_api_tests {
    use super::*;
    use duduclaw_auth::UserRole;
    use duduclaw_memory::causal::{ClaimModality, EvidenceStance};
    use duduclaw_memory::causal_model::{ModelDraft, VariableKind};
    use sha2::Digest;

    /// Decision handlers take the raw body and deserialize it only after the
    /// admin check, so these tests hand them the same bytes an HTTP client
    /// would send instead of a pre-deserialized `Json<T>`.
    fn decision_body<T: serde::Serialize>(request: &T) -> Bytes {
        Bytes::from(serde_json::to_vec(request).expect("serialize decision request"))
    }

    /// Query twin of [`decision_body`]: the handler now receives the raw query
    /// string and parses it after authorization.
    fn decision_raw_query<T: serde::Serialize>(query: &T) -> axum::extract::RawQuery {
        let value = serde_json::to_value(query).expect("serialize decision query");
        let fields = value.as_object().expect("decision query object").clone();
        let mut pairs = url::form_urlencoded::Serializer::new(String::new());
        for (key, field) in &fields {
            match field {
                serde_json::Value::Null => {}
                serde_json::Value::String(text) => {
                    pairs.append_pair(key, text);
                }
                other => {
                    pairs.append_pair(key, &other.to_string());
                }
            }
        }
        axum::extract::RawQuery(Some(pairs.finish()))
    }

    /// Regression: these sixteen handlers used axum's `Json<T>` / `Query<T>`
    /// extractors, which reject *before* the handler body runs. An
    /// unauthenticated caller therefore received serde's rejection text
    /// (`unknown field ...`, `invalid type: ... expected ...`) plus its own
    /// input echoed back, which is enough to map an admin-only schema.
    /// Authorization must answer first and the answer must say nothing about
    /// the body.
    #[tokio::test]
    async fn unauthenticated_decision_requests_never_echo_their_schema() {
        async fn assert_denied(name: &str, response: axum::response::Response) {
            let status = response.status();
            assert!(
                matches!(
                    status,
                    axum::http::StatusCode::UNAUTHORIZED | axum::http::StatusCode::FORBIDDEN
                ),
                "{name} answered {status} before authorizing"
            );
            let body = axum::body::to_bytes(response.into_body(), 10_000)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&body).to_string();
            for leak in [
                "probe_schema_field",
                "probe-secret",
                "unknown field",
                "invalid type",
                "expected",
                "tenant_id",
            ] {
                assert!(!text.contains(leak), "{name} leaked {leak:?} in {text}");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let jwt_config = Arc::new(JwtConfig::new(b"decision-extractor-test-secret-32!!!"));
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home,
        });
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let body =
            || Bytes::from_static(b"{\"tenant_id\":1,\"probe_schema_field\":\"probe-secret\"}");
        let raw = || axum::extract::RawQuery(Some("probe_schema_field=probe-secret".into()));

        assert_denied(
            "overview",
            handle_decision_overview(State(state.clone()), headers.clone(), raw()).await,
        )
        .await;
        assert_denied(
            "catalog",
            handle_decision_catalog(State(state.clone()), headers.clone(), raw()).await,
        )
        .await;
        assert_denied(
            "shadow-monitor",
            handle_decision_shadow_monitor(State(state.clone()), headers.clone(), raw()).await,
        )
        .await;
        assert_denied(
            "ticket-sources/scrub",
            handle_decision_ticket_sources_scrub(State(state.clone()), headers.clone(), body())
                .await,
        )
        .await;
        assert_denied(
            "engineering-validation",
            handle_decision_engineering_validation(State(state.clone()), headers.clone(), body())
                .await,
        )
        .await;
        assert_denied(
            "forecast-validation",
            handle_decision_forecast_validation(State(state.clone()), headers.clone(), body())
                .await,
        )
        .await;
        assert_denied(
            "empirical-resampling",
            handle_decision_empirical_resampling(State(state.clone()), headers.clone(), body())
                .await,
        )
        .await;
        assert_denied(
            "synthetic-pilot",
            handle_decision_synthetic_pilot(State(state.clone()), headers.clone(), body()).await,
        )
        .await;
        assert_denied(
            "synthetic-pilot/lifecycle",
            handle_decision_synthetic_pilot_lifecycle(
                State(state.clone()),
                headers.clone(),
                body(),
            )
            .await,
        )
        .await;
        assert_denied(
            "compare",
            handle_decision_compare(State(state.clone()), headers.clone(), body()).await,
        )
        .await;
        assert_denied(
            "event-compare",
            handle_decision_event_compare(State(state.clone()), headers.clone(), body()).await,
        )
        .await;
        assert_denied(
            "replay",
            handle_decision_replay(State(state.clone()), headers.clone(), body()).await,
        )
        .await;
        assert_denied(
            "pilot-review/request",
            handle_decision_pilot_review_request(State(state.clone()), headers.clone(), body())
                .await,
        )
        .await;
        assert_denied(
            "pilot-review/status",
            handle_decision_pilot_review_status(State(state.clone()), headers.clone(), body())
                .await,
        )
        .await;
        assert_denied(
            "policy-sweep",
            handle_decision_policy_sweep(State(state.clone()), headers.clone(), body()).await,
        )
        .await;
        assert_denied(
            "sensitivity",
            handle_decision_sensitivity(State(state.clone()), headers.clone(), body()).await,
        )
        .await;
    }

    #[tokio::test]
    async fn operator_pilot_import_requires_admin_and_never_echoes_ticket_material() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "pilot-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "pilot-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"pilot-upload-test-secret-32-bytes!!!"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home,
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let mut export = crate::decision_synthetic::synthetic_support_export(88, 21).unwrap();
        export.snapshot_id = "uploaded-api-snapshot-88".into();
        export.baseline_scenario_id = "uploaded-api-baseline-88".into();
        let request = OperatorPilotImportRequest {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
            expected_queue_id: "synthetic-support-queue".into(),
            source_lineage: "api-upload-lineage".into(),
            retention_until_utc: (chrono::Utc::now() + chrono::Duration::days(30))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            export,
            model: crate::decision_sim::QueueModel {
                version: "uploaded-api-model-88".into(),
                service_capacity_per_agent_day: 8,
                sla_days: 2,
                staff_cost_cents_per_agent_day: 10_000,
            },
            alternative_scenario: crate::decision_sim::StaffingScenario {
                id: "uploaded-api-alternative-88".into(),
                agents_by_day: vec![3; 21],
                fixed_extra_capacity_by_day: vec![0; 21],
            },
        };
        let body = Bytes::from(serde_json::to_vec(&request).unwrap());
        let denied = handle_decision_import_pilot(
            State(state.clone()),
            employee_headers.clone(),
            body.clone(),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let mut wrong_origin = admin_headers.clone();
        wrong_origin.insert("origin", "https://untrusted.example".parse().unwrap());
        let denied_origin =
            handle_decision_import_pilot(State(state.clone()), wrong_origin, body.clone()).await;
        assert_eq!(denied_origin.status(), axum::http::StatusCode::FORBIDDEN);
        let malformed = Bytes::from_static(b"{\"raw-ticket-secret\":1}");
        let rejected =
            handle_decision_import_pilot(State(state.clone()), admin_headers.clone(), malformed)
                .await;
        assert_eq!(rejected.status(), axum::http::StatusCode::BAD_REQUEST);
        let rejected_body = axum::body::to_bytes(rejected.into_body(), 10_000)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&rejected_body).contains("raw-ticket-secret"));
        // Simulate a crash after all numerical inputs were written but before
        // the source-bound receipt. Both direct-ID APIs must fail closed.
        let store = DecisionStore::with_causal_store(
            state.home_dir.join("decisions.db"),
            CausalStore::new(state.home_dir.join("memory.db")),
        );
        let scope = DecisionScope {
            tenant_id: request.tenant_id.clone(),
            acl: request.acl.clone(),
        };
        let pilot = crate::decision_ingest::build_support_pilot(&request.export).unwrap();
        store.put_snapshot(&scope, &pilot.snapshot).unwrap();
        store.put_model(&scope, &request.model).unwrap();
        store.put_scenario(&scope, &pilot.baseline).unwrap();
        store
            .put_scenario(&scope, &request.alternative_scenario)
            .unwrap();
        let request_sha256 = format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&request).unwrap())
        );
        store.open().unwrap().execute(
            "INSERT INTO decision_operator_pilot_imports
             (tenant_id,acl,snapshot_id,request_sha256,source_sha256,model_version,baseline_scenario_id,alternative_scenario_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            rusqlite::params![scope.tenant_id, scope.acl, pilot.snapshot.id, request_sha256,
                request.export.source_version_hashes[0], request.model.version,
                pilot.baseline.id, request.alternative_scenario.id],
        ).unwrap();
        let pending_replay = handle_decision_replay(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionReplayRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                scenario_id: pilot.baseline.id.clone(),
                expected_hash: "0".repeat(64),
            }),
        )
        .await;
        assert_eq!(pending_replay.status(), axum::http::StatusCode::NOT_FOUND);
        let pending_compare = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionCompareRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                baseline_scenario_id: pilot.baseline.id.clone(),
                alternative_scenario_id: request.alternative_scenario.id.clone(),
                empirical_run_id: None,
                policy_screen_hash: None,
                baseline_event_replay_hash: None,
                alternative_event_replay_hash: None,
                sla_holdout_id: None,
                forecast_validation_id: None,
                effect_ids: Vec::new(),
            }),
        )
        .await;
        assert_eq!(pending_compare.status(), axum::http::StatusCode::NOT_FOUND);
        let pending_sla_compare = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionCompareRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                baseline_scenario_id: pilot.baseline.id.clone(),
                alternative_scenario_id: request.alternative_scenario.id.clone(),
                empirical_run_id: None,
                policy_screen_hash: None,
                baseline_event_replay_hash: None,
                alternative_event_replay_hash: None,
                sla_holdout_id: Some("pending-holdout".into()),
                forecast_validation_id: None,
                effect_ids: Vec::new(),
            }),
        )
        .await;
        assert_eq!(
            pending_sla_compare.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let pending_forecast_compare = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionCompareRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                baseline_scenario_id: pilot.baseline.id.clone(),
                alternative_scenario_id: request.alternative_scenario.id.clone(),
                empirical_run_id: None,
                policy_screen_hash: None,
                baseline_event_replay_hash: None,
                alternative_event_replay_hash: None,
                sla_holdout_id: None,
                forecast_validation_id: Some("pending-forecast".into()),
                effect_ids: Vec::new(),
            }),
        )
        .await;
        assert_eq!(
            pending_forecast_compare.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let pending_event_compare = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionCompareRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                baseline_scenario_id: pilot.baseline.id.clone(),
                alternative_scenario_id: request.alternative_scenario.id.clone(),
                empirical_run_id: Some("pending-empirical".into()),
                policy_screen_hash: None,
                baseline_event_replay_hash: Some("0".repeat(64)),
                alternative_event_replay_hash: Some("1".repeat(64)),
                sla_holdout_id: None,
                forecast_validation_id: None,
                effect_ids: Vec::new(),
            }),
        )
        .await;
        assert_eq!(
            pending_event_compare.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let accepted =
            handle_decision_import_pilot(State(state.clone()), admin_headers.clone(), body.clone())
                .await;
        assert_eq!(accepted.status(), axum::http::StatusCode::OK);
        let accepted_body = axum::body::to_bytes(accepted.into_body(), 100_000)
            .await
            .unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(&accepted_body).unwrap();
        assert_eq!(receipt["status"], "exploratory_operator_upload");
        assert!(receipt["sla_holdout_id"].as_str().is_some());
        assert!(receipt["sla_holdout_sha256"].as_str().is_some());
        assert!(!String::from_utf8_lossy(&accepted_body).contains("day-0-ticket-0"));
        let retried =
            handle_decision_import_pilot(State(state.clone()), admin_headers.clone(), body).await;
        assert_eq!(retried.status(), axum::http::StatusCode::OK);
        let catalog = handle_decision_catalog(
            State(state.clone()),
            admin_headers.clone(),
            decision_raw_query(&DecisionCatalogQuery {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
            }),
        )
        .await;
        assert_eq!(catalog.status(), axum::http::StatusCode::OK);
        let catalog_body = axum::body::to_bytes(catalog.into_body(), 100_000)
            .await
            .unwrap();
        let catalog_value: serde_json::Value = serde_json::from_slice(&catalog_body).unwrap();
        assert_eq!(
            catalog_value["uploaded_pilots"][0]["snapshot_id"],
            receipt["snapshot_id"]
        );
        let diagnostics = handle_decision_engineering_validation(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionEngineeringValidationRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
            }),
        )
        .await;
        assert_eq!(diagnostics.status(), axum::http::StatusCode::OK);
        let diagnostics_body = axum::body::to_bytes(diagnostics.into_body(), 100_000)
            .await
            .unwrap();
        let diagnostics_value: serde_json::Value =
            serde_json::from_slice(&diagnostics_body).unwrap();
        assert_eq!(
            diagnostics_value["report"]["status"],
            "exploratory_operator_upload"
        );
        assert_eq!(
            diagnostics_value["report"]["source_version_sha256"],
            receipt["source_sha256"]
        );
        assert!(!String::from_utf8_lossy(&diagnostics_body).contains("day-0-ticket-0"));
        let forecast_request = |tenant_id: &str, acl: &str| DecisionForecastValidationRequest {
            tenant_id: tenant_id.into(),
            acl: acl.into(),
            snapshot_id: pilot.snapshot.id.clone(),
            model_version: request.model.version.clone(),
            baseline_scenario_id: pilot.baseline.id.clone(),
            alternative_scenario_id: request.alternative_scenario.id.clone(),
        };
        assert_eq!(
            handle_decision_forecast_validation(
                State(state.clone()),
                employee_headers.clone(),
                decision_body(&forecast_request("tenant-a", "private")),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN
        );
        assert_ne!(
            handle_decision_forecast_validation(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&forecast_request("other-tenant", "private")),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        let forecast_response = handle_decision_forecast_validation(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&forecast_request("tenant-a", "private")),
        )
        .await;
        assert_eq!(forecast_response.status(), axum::http::StatusCode::OK);
        let forecast_body = axum::body::to_bytes(forecast_response.into_body(), 100_000)
            .await
            .unwrap();
        let forecast_value: serde_json::Value = serde_json::from_slice(&forecast_body).unwrap();
        assert_eq!(
            forecast_value["report"]["status"],
            "operator_supplied_exploratory"
        );
        assert_eq!(forecast_value["report"]["source_origin"], "uploaded");
        assert!(forecast_value["report"]["record_id"].as_str().is_some());
        assert!(forecast_value["report"]["record_sha256"].as_str().is_some());
        // Error sums are u128 on the store side and travel as decimal strings
        // so the browser cannot lose precision past 2^53.
        assert!(
            forecast_value["report"]["model_abs_error_sum"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        );
        assert!(!String::from_utf8_lossy(&forecast_body).contains("day-0-ticket-0"));
        let fit = crate::decision_empirical::fit_empirical_parameters(&pilot.observed_days, 14, 7)
            .unwrap();
        let fallback = (fit.capacity_identification
            == crate::decision_empirical::CapacityIdentification::Unidentified)
            .then_some(BoundedCount { min: 7, max: 9 });
        let empirical = handle_decision_empirical_resampling(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionEmpiricalResamplingRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                baseline_scenario_id: pilot.baseline.id.clone(),
                alternative_scenario_id: request.alternative_scenario.id.clone(),
                training_days: 14,
                min_saturated_days: 7,
                runs: 8,
                arrival_block_days: 1,
                sampling_mode: EmpiricalSamplingMode::Independent,
                capacity_fallback_range: fallback,
                max_final_backlog: 500,
                max_staff_cost_cents: 1_000_000,
                min_sla_resolved: Some(0),
                screen: None,
            }),
        )
        .await;
        assert_eq!(empirical.status(), axum::http::StatusCode::OK);
        let empirical_body = axum::body::to_bytes(empirical.into_body(), 100_000)
            .await
            .unwrap();
        let empirical_value: serde_json::Value = serde_json::from_slice(&empirical_body).unwrap();
        assert_eq!(empirical_value["status"], "exploratory_operator_upload");
        let event = handle_decision_event_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionEventCompareRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                baseline_scenario_id: pilot.baseline.id.clone(),
                alternative_scenario_id: request.alternative_scenario.id.clone(),
            }),
        )
        .await;
        assert_eq!(event.status(), axum::http::StatusCode::OK);
        let event_body = axum::body::to_bytes(event.into_body(), 100_000)
            .await
            .unwrap();
        let event_value: serde_json::Value = serde_json::from_slice(&event_body).unwrap();
        assert_eq!(event_value["report"]["source_origin"], "uploaded");
        let uploaded_compare_request = || DecisionCompareRequest {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
            snapshot_id: pilot.snapshot.id.clone(),
            model_version: request.model.version.clone(),
            baseline_scenario_id: pilot.baseline.id.clone(),
            alternative_scenario_id: request.alternative_scenario.id.clone(),
            empirical_run_id: Some(empirical_value["run"]["id"].as_str().unwrap().into()),
            policy_screen_hash: None,
            baseline_event_replay_hash: Some(
                event_value["report"]["baseline"]["replay_hash"]
                    .as_str()
                    .unwrap()
                    .into(),
            ),
            alternative_event_replay_hash: Some(
                event_value["report"]["alternative"]["replay_hash"]
                    .as_str()
                    .unwrap()
                    .into(),
            ),
            sla_holdout_id: Some(receipt["sla_holdout_id"].as_str().unwrap().into()),
            forecast_validation_id: Some(
                forecast_value["report"]["record_id"]
                    .as_str()
                    .unwrap()
                    .into(),
            ),
            effect_ids: Vec::new(),
        };
        let uploaded_brief = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&uploaded_compare_request()),
        )
        .await;
        assert_eq!(uploaded_brief.status(), axum::http::StatusCode::OK);
        let uploaded_brief_body = axum::body::to_bytes(uploaded_brief.into_body(), 100_000)
            .await
            .unwrap();
        let uploaded_brief_value: serde_json::Value =
            serde_json::from_slice(&uploaded_brief_body).unwrap();
        assert_eq!(
            uploaded_brief_value["brief"]["exploratory_event"]["source_sha256"],
            receipt["source_sha256"]
        );
        assert_eq!(
            uploaded_brief_value["brief"]["exploratory_event"]["baseline_run_hash"],
            event_value["report"]["baseline"]["replay_hash"]
        );
        assert_eq!(
            uploaded_brief_value["brief"]["exploratory_sla_holdout"]["record_id"],
            receipt["sla_holdout_id"]
        );
        assert_eq!(
            uploaded_brief_value["brief"]["exploratory_sla_holdout"]["record_sha256"],
            receipt["sla_holdout_sha256"]
        );
        assert_eq!(
            uploaded_brief_value["brief"]["exploratory_forecast"]["record_id"],
            forecast_value["report"]["record_id"]
        );
        // Both views of the same stored record ship the sum as one decimal
        // string, so they compare directly.
        assert_eq!(
            uploaded_brief_value["brief"]["exploratory_forecast"]["model_abs_error_sum"],
            forecast_value["report"]["model_abs_error_sum"]
        );
        assert!(!String::from_utf8_lossy(&uploaded_brief_body).contains("day-0-ticket-0"));
        let mut sla_only = uploaded_compare_request();
        sla_only.empirical_run_id = None;
        sla_only.baseline_event_replay_hash = None;
        sla_only.alternative_event_replay_hash = None;
        sla_only.forecast_validation_id = None;
        let sla_only_response = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&sla_only),
        )
        .await;
        assert_eq!(sla_only_response.status(), axum::http::StatusCode::OK);
        let sla_only_body = axum::body::to_bytes(sla_only_response.into_body(), 100_000)
            .await
            .unwrap();
        let sla_only_value: serde_json::Value = serde_json::from_slice(&sla_only_body).unwrap();
        assert_eq!(
            sla_only_value["brief"]["exploratory_sla_holdout"]["record_id"],
            receipt["sla_holdout_id"]
        );
        assert!(sla_only_value["brief"]["exploratory_empirical"].is_null());
        assert!(sla_only_value["brief"]["exploratory_event"].is_null());
        let mut forecast_only = uploaded_compare_request();
        forecast_only.empirical_run_id = None;
        forecast_only.baseline_event_replay_hash = None;
        forecast_only.alternative_event_replay_hash = None;
        forecast_only.sla_holdout_id = None;
        let forecast_only_response = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&forecast_only),
        )
        .await;
        assert_eq!(forecast_only_response.status(), axum::http::StatusCode::OK);
        let forecast_only_body = axum::body::to_bytes(forecast_only_response.into_body(), 100_000)
            .await
            .unwrap();
        let forecast_only_value: serde_json::Value =
            serde_json::from_slice(&forecast_only_body).unwrap();
        assert_eq!(
            forecast_only_value["brief"]["exploratory_forecast"]["record_id"],
            forecast_value["report"]["record_id"]
        );
        assert!(forecast_only_value["brief"]["exploratory_empirical"].is_null());
        assert!(forecast_only_value["brief"]["exploratory_sla_holdout"].is_null());
        let mut wrong_forecast = uploaded_compare_request();
        wrong_forecast.forecast_validation_id = Some("wrong-forecast".into());
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&wrong_forecast),
            )
            .await
            .status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let mut wrong_holdout = uploaded_compare_request();
        wrong_holdout.sla_holdout_id = Some("wrong-holdout".into());
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&wrong_holdout),
            )
            .await
            .status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let mut wrong_pair = uploaded_compare_request();
        wrong_pair.alternative_scenario_id = wrong_pair.baseline_scenario_id.clone();
        assert_ne!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&wrong_pair),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        store
            .open()
            .unwrap()
            .execute(
                "UPDATE decision_inputs SET payload_sha256='0'
             WHERE tenant_id=?1 AND acl=?2 AND kind='sla_holdout' AND input_id=?3",
                rusqlite::params![
                    scope.tenant_id,
                    scope.acl,
                    receipt["sla_holdout_id"].as_str().unwrap()
                ],
            )
            .unwrap();
        let tampered = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&uploaded_compare_request()),
        )
        .await;
        assert_ne!(tampered.status(), axum::http::StatusCode::OK);
        store
            .open()
            .unwrap()
            .execute(
                "UPDATE decision_inputs SET payload_sha256=?1
             WHERE tenant_id=?2 AND acl=?3 AND kind='sla_holdout' AND input_id=?4",
                rusqlite::params![
                    receipt["sla_holdout_sha256"].as_str().unwrap(),
                    scope.tenant_id,
                    scope.acl,
                    receipt["sla_holdout_id"].as_str().unwrap()
                ],
            )
            .unwrap();
        let mut wrong_scope = uploaded_compare_request();
        wrong_scope.acl = "staff".into();
        assert_ne!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&wrong_scope)
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                employee_headers.clone(),
                decision_body(&uploaded_compare_request()),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN
        );
        let inspection = handle_decision_pilot_review_request(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionPilotReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                scenario_id: pilot.baseline.id.clone(),
                expected_hash: receipt["baseline_replay_hash"].as_str().unwrap().into(),
                summary: "Inspect imported source assumptions".into(),
                ttl_seconds: 3600,
            }),
        )
        .await;
        assert_eq!(inspection.status(), axum::http::StatusCode::OK);
        let inspection_body = axum::body::to_bytes(inspection.into_body(), 100_000)
            .await
            .unwrap();
        let inspection_value: serde_json::Value = serde_json::from_slice(&inspection_body).unwrap();
        assert_eq!(inspection_value["review"]["status"], "pending");
        let status = handle_decision_pilot_review_status(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionPilotReviewStatusRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                snapshot_id: pilot.snapshot.id.clone(),
                model_version: request.model.version.clone(),
                scenario_id: pilot.baseline.id.clone(),
                expected_hash: receipt["baseline_replay_hash"].as_str().unwrap().into(),
                approval_id: inspection_value["review"]["link"]["approval_id"]
                    .as_str()
                    .unwrap()
                    .into(),
            }),
        )
        .await;
        assert_eq!(status.status(), axum::http::StatusCode::OK);
        CausalStore::new(state.home_dir.join("memory.db"))
            .invalidate_artifact(
                &EvidenceScope {
                    tenant_id: scope.tenant_id.clone(),
                    acl: scope.acl.clone(),
                },
                receipt["source_artifact_id"].as_str().unwrap(),
            )
            .unwrap();
        assert_ne!(
            handle_decision_compare(
                State(state),
                admin_headers,
                decision_body(&uploaded_compare_request()),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
    }

    #[tokio::test]
    async fn ccr_replay_requires_admin_and_exact_tenant_without_echoing_material() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "ccr-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "ccr-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"ccr-replay-test-secret-32-bytes!!!"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home,
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let fixture = include_str!("../../../fixtures/ccr/native-replay-synthetic.json");
        let query = || {
            Query(CcrDashboardQuery {
                tenant_id: "local".into(),
            })
        };

        let denied = handle_ccr_replay(
            State(state.clone()),
            employee_headers,
            query(),
            axum::body::Bytes::from(fixture),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);

        let expected =
            crate::ccr_replay::evaluate_replay_bytes(fixture.as_bytes(), Some("local")).unwrap();
        let success = handle_ccr_replay(
            State(state.clone()),
            admin_headers.clone(),
            query(),
            axum::body::Bytes::from(fixture),
        )
        .await;
        assert_eq!(success.status(), axum::http::StatusCode::OK);
        let success_body = axum::body::to_bytes(success.into_body(), usize::MAX)
            .await
            .unwrap();
        let actual: serde_json::Value = serde_json::from_slice(&success_body).unwrap();
        assert_eq!(actual, expected);
        assert!(!String::from_utf8_lossy(&success_body).contains("Find the exact ticket value"));

        let mut mismatched: serde_json::Value = serde_json::from_str(fixture).unwrap();
        mismatched["tasks"][0]["arms"][1]["authorization"]["tenant_id"] =
            "secret-customer-tenant".into();
        let mismatch = handle_ccr_replay(
            State(state.clone()),
            admin_headers.clone(),
            query(),
            axum::body::Bytes::from(mismatched.to_string()),
        )
        .await;
        assert_eq!(mismatch.status(), axum::http::StatusCode::BAD_REQUEST);
        let mismatch_body = axum::body::to_bytes(mismatch.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&mismatch_body).contains("secret-customer-tenant"));

        let mut changed_source: serde_json::Value = serde_json::from_str(fixture).unwrap();
        changed_source["tasks"][0]["arms"][1]["source_result"] =
            "Private source EXACT-001 changed".into();
        let invalid = handle_ccr_replay(
            State(state.clone()),
            admin_headers.clone(),
            query(),
            axum::body::Bytes::from(changed_source.to_string()),
        )
        .await;
        assert_eq!(invalid.status(), axum::http::StatusCode::BAD_REQUEST);
        let invalid_body = axum::body::to_bytes(invalid.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&invalid_body).contains("Private source"));

        let mut malformed: serde_json::Value = serde_json::from_str(fixture).unwrap();
        malformed["Private customer ticket label"] = serde_json::json!("secret");
        let malformed_response = handle_ccr_replay(
            State(state),
            admin_headers,
            query(),
            axum::body::Bytes::from(malformed.to_string()),
        )
        .await;
        assert_eq!(
            malformed_response.status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let malformed_body = axum::body::to_bytes(malformed_response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&malformed_body).contains("Private customer ticket label")
        );
    }

    #[test]
    fn claim_revision_json_deserializes_with_flattened_fields() {
        let parsed: CausalClaimReviseRequest = serde_json::from_value(serde_json::json!({
            "tenant_id": "t", "acl": "private", "id": "claim",
            "expected_state": "accepted", "cause_variable": "A",
            "effect_variable": "B", "lag_min_seconds": 0,
            "lag_max_seconds": 1, "modality": "asserted",
            "context": {}, "evidence_ids": ["span"], "note": "correction"
        }))
        .unwrap();
        assert_eq!(parsed.revision.evidence_ids, ["span"]);
    }

    #[test]
    fn negative_control_review_requires_a_declared_verdict_and_no_reviewer_override() {
        let valid = serde_json::json!({
            "tenant_id": "tenant-a", "acl": "private", "model_id": "model",
            "variable_id": "control", "protocol_artifact_id": "protocol",
            "verdict": "pass", "rationale": "Independent exclusion review completed"
        });
        let request: CausalNegativeControlReviewRequest =
            serde_json::from_value(valid.clone()).unwrap();
        assert_eq!(
            request.verdict,
            duduclaw_memory::causal_model::AssumptionVerdict::Pass
        );
        let mut forged = valid;
        forged["reviewer"] = serde_json::json!("someone-else");
        assert!(serde_json::from_value::<CausalNegativeControlReviewRequest>(forged).is_err());
    }

    #[test]
    fn source_chunks_are_bounded_and_advance_on_utf8_boundaries() {
        let source = "甲乙丙";
        let first = bounded_causal_source(source, 1, 4);
        assert_eq!(first["text"], "乙");
        assert_eq!(first["byte_offset"], 3);
        assert_eq!(first["next_offset"], 6);
        assert_eq!(first["truncated"], true);
        let second = bounded_causal_source(source, 6, 4);
        assert_eq!(second["text"], "丙");
        assert_eq!(second["truncated"], false);

        let large = "x".repeat(100_000);
        let chunk = bounded_causal_source(&large, 0, usize::MAX);
        assert_eq!(chunk["text"].as_str().unwrap().len(), 64 * 1024);
        assert_eq!(chunk["next_offset"], 64 * 1024);
    }

    #[tokio::test]
    async fn extraction_eval_requires_admin_and_exact_active_case_sources() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "eval-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "eval-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"causal-evaluation-test-secret-32-bytes"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home.clone(),
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let synthetic = || CausalExtractionEvalRequest::BundledSynthetic {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let denied = handle_causal_extraction_eval(
            State(state.clone()),
            employee_headers,
            Json(synthetic()),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let bundled = handle_causal_extraction_eval(
            State(state.clone()),
            admin_headers.clone(),
            Json(synthetic()),
        )
        .await;
        assert_eq!(bundled.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(bundled.into_body(), 32_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["source_provenance"], "bundled_synthetic_unbound");
        assert_eq!(value["report"]["held_out_families"], 3);

        let dataset = || {
            serde_json::from_str::<duduclaw_memory::causal_eval::ExtractionEvalDataset>(
                include_str!("../../../fixtures/causal-extraction-synthetic.json"),
            )
            .unwrap()
        };
        let scope = EvidenceScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let store = CausalStore::new(home.join("memory.db"));
        let mut bindings = std::collections::BTreeMap::new();
        for case in &dataset().cases {
            let artifact = store
                .add_artifact(
                    &scope,
                    "ticket",
                    &case.id,
                    "v1",
                    &case.source_lineage_id,
                    &case.source_text,
                    case.occurred_at,
                    i64::MAX,
                )
                .unwrap();
            bindings.insert(case.id.clone(), artifact.id);
        }
        let scoped = |acl: &str, case_artifacts| CausalExtractionEvalRequest::ScopedDataset {
            tenant_id: "tenant-a".into(),
            acl: acl.into(),
            dataset: dataset(),
            case_artifacts,
        };
        let evaluated = handle_causal_extraction_eval(
            State(state.clone()),
            admin_headers.clone(),
            Json(scoped("private", bindings.clone())),
        )
        .await;
        assert_eq!(evaluated.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(evaluated.into_body(), 32_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["scope"]["acl"], "private");
        assert_eq!(
            value["source_provenance"],
            "active_scoped_artifacts_at_evaluation"
        );
        assert_eq!(value["family_provenance"], "caller_supplied_unverified");
        assert_eq!(value["report"]["held_out_families"], 3);
        let wrong_acl = handle_causal_extraction_eval(
            State(state.clone()),
            admin_headers.clone(),
            Json(scoped("other", bindings.clone())),
        )
        .await;
        assert_eq!(wrong_acl.status(), axum::http::StatusCode::CONFLICT);
        let mut missing = bindings.clone();
        missing.pop_last();
        let incomplete = handle_causal_extraction_eval(
            State(state.clone()),
            admin_headers.clone(),
            Json(scoped("private", missing)),
        )
        .await;
        assert_eq!(incomplete.status(), axum::http::StatusCode::BAD_REQUEST);
        let mut extra = bindings.clone();
        extra.insert("extra".into(), "nonexistent".into());
        let overspecified = handle_causal_extraction_eval(
            State(state.clone()),
            admin_headers.clone(),
            Json(scoped("private", extra)),
        )
        .await;
        assert_eq!(overspecified.status(), axum::http::StatusCode::BAD_REQUEST);
        let first_artifact = bindings.values().next().unwrap();
        store.invalidate_artifact(&scope, first_artifact).unwrap();
        let revoked = handle_causal_extraction_eval(
            State(state),
            admin_headers,
            Json(scoped("private", bindings)),
        )
        .await;
        assert_eq!(revoked.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn curation_requires_admin_and_rejects_stale_review() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"causal-curation-test-secret-32-bytes"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home.clone(),
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );
        let query = CausalClaimsQuery {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
            review_state: None,
            limit: None,
        };
        let denied = handle_causal_claims(
            State(state.clone()),
            employee_headers.clone(),
            Query(CausalClaimsQuery {
                tenant_id: query.tenant_id.clone(),
                acl: query.acl.clone(),
                review_state: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let missing = handle_causal_claims(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Query(CausalClaimsQuery {
                tenant_id: query.tenant_id.clone(),
                acl: query.acl.clone(),
                review_state: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(missing.status(), axum::http::StatusCode::UNAUTHORIZED);
        let mut wrong_origin = admin_headers.clone();
        wrong_origin.insert("origin", "https://localhost.evil.test".parse().unwrap());
        let origin_denied =
            handle_causal_claims(State(state.clone()), wrong_origin, Query(query)).await;
        assert_eq!(origin_denied.status(), axum::http::StatusCode::FORBIDDEN);

        let decision_denied = handle_decision_overview(
            State(state.clone()),
            employee_headers.clone(),
            decision_raw_query(&DecisionOverviewQuery {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                limit: Some(10),
            }),
        )
        .await;
        assert_eq!(decision_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let decision_overview = handle_decision_overview(
            State(state.clone()),
            admin_headers.clone(),
            decision_raw_query(&DecisionOverviewQuery {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                limit: Some(10),
            }),
        )
        .await;
        assert_eq!(decision_overview.status(), axum::http::StatusCode::OK);
        let ccr_denied = handle_ccr_dashboard(
            State(state.clone()),
            employee_headers.clone(),
            Query(CcrDashboardQuery {
                tenant_id: "local".into(),
            }),
        )
        .await;
        assert_eq!(ccr_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let ccr_ready_or_absent = handle_ccr_dashboard(
            State(state.clone()),
            admin_headers.clone(),
            Query(CcrDashboardQuery {
                tenant_id: "local".into(),
            }),
        )
        .await;
        assert_eq!(ccr_ready_or_absent.status(), axum::http::StatusCode::OK);
        let ccr_invalid_scope = handle_ccr_dashboard(
            State(state.clone()),
            admin_headers.clone(),
            Query(CcrDashboardQuery {
                tenant_id: " ".into(),
            }),
        )
        .await;
        assert_eq!(
            ccr_invalid_scope.status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let scrubbed = handle_decision_ticket_sources_scrub(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionTicketSourcesScrubRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
            }),
        )
        .await;
        assert_eq!(scrubbed.status(), axum::http::StatusCode::OK);

        let denied_demo = handle_decision_synthetic_pilot(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&DecisionSyntheticPilotRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                seed: 47,
                days: 35,
            }),
        )
        .await;
        assert_eq!(denied_demo.status(), axum::http::StatusCode::FORBIDDEN);
        let created_demo = handle_decision_synthetic_pilot(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionSyntheticPilotRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                seed: 47,
                days: 35,
            }),
        )
        .await;
        assert_eq!(created_demo.status(), axum::http::StatusCode::OK);
        let empirical_request = |tenant_id: &str, acl: &str| DecisionEmpiricalResamplingRequest {
            tenant_id: tenant_id.into(),
            acl: acl.into(),
            snapshot_id: "synthetic-support-47-35".into(),
            model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
            alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
            training_days: 21,
            min_saturated_days: 7,
            runs: 8,
            arrival_block_days: 1,
            sampling_mode: EmpiricalSamplingMode::Independent,
            capacity_fallback_range: None,
            max_final_backlog: 300,
            max_staff_cost_cents: 1_100_000,
            min_sla_resolved: Some(0),
            screen: Some(DecisionEmpiricalScreenRequest {
                resource_plan: StaffingResourcePlan {
                    available_agents_by_day: vec![3; 35],
                    max_added_agents_per_day: 1,
                    max_total_agent_days: 105,
                    max_staff_cost_cents: 1_100_000,
                    max_final_backlog: 300,
                    service_capacity_band: BoundedCount { min: 8, max: 8 },
                },
                criteria: JointRiskScreenCriteria {
                    max_joint_violation_bps: 10_000,
                    min_joint_recovery_bps: 0,
                    min_sla_improvement_bps: 0,
                },
            }),
        };
        let empirical_denied = handle_decision_empirical_resampling(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&empirical_request("tenant-a", "private")),
        )
        .await;
        assert_eq!(empirical_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let empirical_wrong_scope = handle_decision_empirical_resampling(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&empirical_request("tenant-a", "staff")),
        )
        .await;
        assert_eq!(
            empirical_wrong_scope.status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let empirical_ok = handle_decision_empirical_resampling(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&empirical_request("tenant-a", "private")),
        )
        .await;
        assert_eq!(empirical_ok.status(), axum::http::StatusCode::OK);
        let empirical_body = axum::body::to_bytes(empirical_ok.into_body(), usize::MAX)
            .await
            .unwrap();
        let empirical_json: serde_json::Value = serde_json::from_slice(&empirical_body).unwrap();
        assert_eq!(empirical_json["status"], "synthetic_only_exploratory");
        assert_eq!(
            empirical_json["fit"]["capacity_identification"],
            "empirical_saturated_days"
        );
        assert_eq!(empirical_json["run"]["runs"], 8);
        assert!(empirical_json["run"]["replay_hash"].as_str().unwrap().len() == 64);
        assert!(
            empirical_json["screen"]["replay_hash"]
                .as_str()
                .unwrap()
                .len()
                == 64
        );
        assert!(empirical_json.get("tickets").is_none());
        let shadow_scope = DecisionScope {
            tenant_id: "tenant-shadow-monitor".into(),
            acl: "private".into(),
        };
        let shadow_store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let shadow_start = chrono::Utc::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            + chrono::Duration::days(2);
        let shadow_end = shadow_start + chrono::Duration::days(21);
        shadow_store
            .put_shadow_policy(
                &shadow_scope,
                "future-shadow-monitor-policy",
                "local-fixture-lineage",
                "support-queue",
                &shadow_start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                &shadow_end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                3_600,
                14,
                7,
            )
            .unwrap();
        let shadow_query =
            |tenant_id: &str, acl: &str, policy_id: &str| DecisionShadowMonitorQuery {
                tenant_id: tenant_id.into(),
                acl: acl.into(),
                policy_id: policy_id.into(),
            };
        let shadow_denied = handle_decision_shadow_monitor(
            State(state.clone()),
            employee_headers.clone(),
            decision_raw_query(&shadow_query(
                "tenant-shadow-monitor",
                "private",
                "future-shadow-monitor-policy",
            )),
        )
        .await;
        assert_eq!(shadow_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let shadow_wrong_scope = handle_decision_shadow_monitor(
            State(state.clone()),
            admin_headers.clone(),
            decision_raw_query(&shadow_query(
                "tenant-shadow-monitor",
                "staff",
                "future-shadow-monitor-policy",
            )),
        )
        .await;
        assert_eq!(
            shadow_wrong_scope.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let shadow_before_count: i64 = rusqlite::Connection::open(home.join("decisions.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM decision_inputs", [], |row| row.get(0))
            .unwrap();
        let shadow_empty = handle_decision_shadow_monitor(
            State(state.clone()),
            admin_headers.clone(),
            decision_raw_query(&shadow_query(
                "tenant-shadow-monitor",
                "private",
                "future-shadow-monitor-policy",
            )),
        )
        .await;
        assert_eq!(shadow_empty.status(), axum::http::StatusCode::OK);
        let shadow_body = axum::body::to_bytes(shadow_empty.into_body(), 100_000)
            .await
            .unwrap();
        let shadow_json: serde_json::Value = serde_json::from_slice(&shadow_body).unwrap();
        assert_eq!(shadow_json["status"], "descriptive_shadow_monitor");
        assert_eq!(shadow_json["policy"]["queue_id"], "support-queue");
        assert_eq!(shadow_json["aggregate"]["due_days"], 0);
        assert_eq!(shadow_json["sla"]["due_days"], 0);
        assert_eq!(
            shadow_json["aggregate"]["whole_window_skill"],
            serde_json::Value::Null
        );
        assert_eq!(shadow_json["sla"]["drift_signal"], serde_json::Value::Null);
        assert!(!String::from_utf8_lossy(&shadow_body).contains("local-fixture-lineage"));
        let shadow_after_count: i64 = rusqlite::Connection::open(home.join("decisions.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM decision_inputs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(shadow_before_count, shadow_after_count);
        let lifecycle_request =
            |tenant_id: &str, seed: u64| DecisionSyntheticPilotLifecycleRequest {
                tenant_id: tenant_id.into(),
                acl: "private".into(),
                seed,
                days: 35,
                kind: SyntheticLifecycleKind::Deleted,
            };
        let denied_lifecycle = handle_decision_synthetic_pilot_lifecycle(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&lifecycle_request("tenant-a", 47)),
        )
        .await;
        assert_eq!(denied_lifecycle.status(), axum::http::StatusCode::FORBIDDEN);
        let wrong_scope_lifecycle = handle_decision_synthetic_pilot_lifecycle(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&lifecycle_request("other-tenant", 47)),
        )
        .await;
        assert_eq!(
            wrong_scope_lifecycle.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let unbound_lifecycle = handle_decision_synthetic_pilot_lifecycle(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&lifecycle_request("tenant-a", 48)),
        )
        .await;
        assert_eq!(
            unbound_lifecycle.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let denied_validation = handle_decision_engineering_validation(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&DecisionEngineeringValidationRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            }),
        )
        .await;
        assert_eq!(
            denied_validation.status(),
            axum::http::StatusCode::FORBIDDEN
        );
        let validated_demo = handle_decision_engineering_validation(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionEngineeringValidationRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            }),
        )
        .await;
        assert_eq!(validated_demo.status(), axum::http::StatusCode::OK);
        let synthetic_forecast_request = DecisionForecastValidationRequest {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
            snapshot_id: "synthetic-support-47-35".into(),
            model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
            alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
        };
        let synthetic_forecast = handle_decision_forecast_validation(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&synthetic_forecast_request),
        )
        .await;
        assert_eq!(synthetic_forecast.status(), axum::http::StatusCode::OK);
        let synthetic_forecast_body = axum::body::to_bytes(synthetic_forecast.into_body(), 100_000)
            .await
            .unwrap();
        let synthetic_forecast_json: serde_json::Value =
            serde_json::from_slice(&synthetic_forecast_body).unwrap();
        assert_eq!(
            synthetic_forecast_json["report"]["status"],
            "synthetic_only_exploratory"
        );
        assert_eq!(
            synthetic_forecast_json["report"]["forecast_evaluation_days"],
            21
        );
        assert!(
            synthetic_forecast_json["report"]["fixed_interval_evaluated_points"]
                .as_u64()
                .is_some()
        );
        // Decimal string, not a JSON number: see the operator-upload test above.
        assert!(
            synthetic_forecast_json["report"]["model_abs_error_sum"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        );
        let catalog = handle_decision_catalog(
            State(state.clone()),
            admin_headers.clone(),
            decision_raw_query(&DecisionCatalogQuery {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
            }),
        )
        .await;
        assert_eq!(catalog.status(), axum::http::StatusCode::OK);
        let compared = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionCompareRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
                baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
                alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
                empirical_run_id: None,
                policy_screen_hash: None,
                baseline_event_replay_hash: None,
                alternative_event_replay_hash: None,
                sla_holdout_id: None,
                forecast_validation_id: Some(
                    synthetic_forecast_json["report"]["record_id"]
                        .as_str()
                        .unwrap()
                        .into(),
                ),
                effect_ids: Vec::new(),
            }),
        )
        .await;
        assert_eq!(compared.status(), axum::http::StatusCode::OK);
        let event_request = |tenant_id: &str| DecisionEventCompareRequest {
            tenant_id: tenant_id.into(),
            acl: "private".into(),
            snapshot_id: "synthetic-support-47-35".into(),
            model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
            alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
        };
        let event_denied = handle_decision_event_compare(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&event_request("tenant-a")),
        )
        .await;
        assert_eq!(event_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let event_wrong_scope = handle_decision_event_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&event_request("other-tenant")),
        )
        .await;
        assert_eq!(
            event_wrong_scope.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let event_compared = handle_decision_event_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&event_request("tenant-a")),
        )
        .await;
        assert_eq!(event_compared.status(), axum::http::StatusCode::OK);
        let event_body = axum::body::to_bytes(event_compared.into_body(), 20_000)
            .await
            .unwrap();
        let event_json: serde_json::Value = serde_json::from_slice(&event_body).unwrap();
        assert_eq!(event_json["report"]["source_origin"], "synthetic");
        assert_eq!(
            event_json["report"]["baseline"]["replay_hash"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        assert!(event_json["report"]["baseline"].get("days").is_none());
        assert!(event_json["report"].get("tickets").is_none());
        let evidence_brief = handle_decision_compare(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionCompareRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
                baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
                alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
                empirical_run_id: Some(empirical_json["run"]["id"].as_str().unwrap().into()),
                policy_screen_hash: Some(
                    empirical_json["screen"]["replay_hash"]
                        .as_str()
                        .unwrap()
                        .into(),
                ),
                baseline_event_replay_hash: Some(
                    event_json["report"]["baseline"]["replay_hash"]
                        .as_str()
                        .unwrap()
                        .into(),
                ),
                alternative_event_replay_hash: Some(
                    event_json["report"]["alternative"]["replay_hash"]
                        .as_str()
                        .unwrap()
                        .into(),
                ),
                sla_holdout_id: None,
                forecast_validation_id: Some(
                    synthetic_forecast_json["report"]["record_id"]
                        .as_str()
                        .unwrap()
                        .into(),
                ),
                effect_ids: Vec::new(),
            }),
        )
        .await;
        assert_eq!(evidence_brief.status(), axum::http::StatusCode::OK);
        let evidence_body = axum::body::to_bytes(evidence_brief.into_body(), usize::MAX)
            .await
            .unwrap();
        let evidence_json: serde_json::Value = serde_json::from_slice(&evidence_body).unwrap();
        assert_eq!(
            evidence_json["brief"]["exploratory_empirical"]["run_id"],
            empirical_json["run"]["id"]
        );
        assert_eq!(
            evidence_json["brief"]["exploratory_policy_screen"]["screen_hash"],
            empirical_json["screen"]["replay_hash"]
        );
        assert_eq!(
            evidence_json["brief"]["exploratory_event"]["baseline_run_hash"],
            event_json["report"]["baseline"]["replay_hash"]
        );
        assert_eq!(
            evidence_json["brief"]["exploratory_event"]["alternative_run_hash"],
            event_json["report"]["alternative"]["replay_hash"]
        );
        assert_eq!(
            evidence_json["brief"]["exploratory_forecast"]["record_id"],
            synthetic_forecast_json["report"]["record_id"]
        );
        // Brief and report agree on one decimal-string wire type.
        assert_eq!(
            evidence_json["brief"]["exploratory_forecast"]["model_abs_error_sum"],
            synthetic_forecast_json["report"]["model_abs_error_sum"]
        );
        let event_brief_request = || DecisionCompareRequest {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
            snapshot_id: "synthetic-support-47-35".into(),
            model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
            alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
            empirical_run_id: Some(empirical_json["run"]["id"].as_str().unwrap().into()),
            policy_screen_hash: None,
            baseline_event_replay_hash: Some(
                event_json["report"]["baseline"]["replay_hash"]
                    .as_str()
                    .unwrap()
                    .into(),
            ),
            alternative_event_replay_hash: Some(
                event_json["report"]["alternative"]["replay_hash"]
                    .as_str()
                    .unwrap()
                    .into(),
            ),
            sla_holdout_id: None,
            forecast_validation_id: None,
            effect_ids: Vec::new(),
        };
        let mut incomplete_events = event_brief_request();
        incomplete_events.alternative_event_replay_hash = None;
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&incomplete_events),
            )
            .await
            .status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let mut no_empirical = event_brief_request();
        no_empirical.empirical_run_id = None;
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&no_empirical),
            )
            .await
            .status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let mut wrong_hash = event_brief_request();
        wrong_hash.baseline_event_replay_hash = Some("0".repeat(64));
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&wrong_hash),
            )
            .await
            .status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let mut wrong_pair = event_brief_request();
        wrong_pair.alternative_scenario_id = wrong_pair.baseline_scenario_id.clone();
        assert_ne!(
            handle_decision_compare(
                State(state.clone()),
                admin_headers.clone(),
                decision_body(&wrong_pair),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        assert_eq!(
            handle_decision_compare(
                State(state.clone()),
                employee_headers.clone(),
                decision_body(&event_brief_request()),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN
        );
        assert!(
            serde_json::from_value::<DecisionCompareRequest>(serde_json::json!({
                "tenant_id": "tenant-a", "acl": "private", "snapshot_id": "synthetic-support-47-35",
                "model_version": "dashboard-synthetic-capacity-v1-47-35",
                "baseline_scenario_id": "dashboard-synthetic-baseline-two-agents-47-35",
                "alternative_scenario_id": "dashboard-synthetic-three-agents-47-35",
                "empirical_run_id": empirical_json["run"]["id"],
                "baseline_event_replay_hash": event_json["report"]["baseline"]["replay_hash"],
                "alternative_event_replay_hash": event_json["report"]["alternative"]["replay_hash"],
                "source_text": "private-ticket-row"
            }))
            .is_err()
        );
        let policy = handle_decision_policy_sweep(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionPolicySweepRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
                baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
                alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
                resource_plan: StaffingResourcePlan {
                    available_agents_by_day: vec![3; 35],
                    max_added_agents_per_day: 1,
                    max_total_agent_days: 105,
                    max_staff_cost_cents: 1_100_000,
                    max_final_backlog: 300,
                    service_capacity_band: crate::decision_sensitivity::BoundedCount {
                        min: 7,
                        max: 9,
                    },
                },
            }),
        )
        .await;
        assert_eq!(policy.status(), axum::http::StatusCode::OK);
        let sensitivity = handle_decision_sensitivity(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionSensitivityRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
                baseline_scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
                alternative_scenario_id: "dashboard-synthetic-three-agents-47-35".into(),
                runs: 32,
                arrival_delta: 2,
                capacity_min: 7,
                capacity_max: 9,
                max_final_backlog: 300,
                max_staff_cost_cents: 1_100_000,
            }),
        )
        .await;
        assert_eq!(sensitivity.status(), axum::http::StatusCode::OK);
        let decision_store = DecisionStore::with_causal_store(
            home.join("decisions.db"),
            CausalStore::new(home.join("memory.db")),
        );
        let replay_hash = decision_store
            .replay(
                &DecisionScope {
                    tenant_id: "tenant-a".into(),
                    acl: "private".into(),
                },
                "synthetic-support-47-35",
                "dashboard-synthetic-capacity-v1-47-35",
                "dashboard-synthetic-baseline-two-agents-47-35",
            )
            .unwrap()
            .replay_hash;
        let replayed = handle_decision_replay(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionReplayRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
                scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
                expected_hash: replay_hash.clone(),
            }),
        )
        .await;
        assert_eq!(replayed.status(), axum::http::StatusCode::OK);
        let stale_replay = handle_decision_replay(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionReplayRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                snapshot_id: "synthetic-support-47-35".into(),
                model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
                scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
                expected_hash: "wrong".into(),
            }),
        )
        .await;
        assert_eq!(stale_replay.status(), axum::http::StatusCode::CONFLICT);

        let review_request = || DecisionPilotReviewRequest {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
            snapshot_id: "synthetic-support-47-35".into(),
            model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
            expected_hash: replay_hash.clone(),
            summary: "Inspect source assumptions and daily backlog trajectory".into(),
            ttl_seconds: 3600,
        };
        let denied_review = handle_decision_pilot_review_request(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&review_request()),
        )
        .await;
        assert_eq!(denied_review.status(), axum::http::StatusCode::FORBIDDEN);
        let stale_review_request = handle_decision_pilot_review_request(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionPilotReviewRequest {
                expected_hash: "0".repeat(64),
                ..review_request()
            }),
        )
        .await;
        assert_eq!(
            stale_review_request.status(),
            axum::http::StatusCode::CONFLICT
        );
        let requested_review = handle_decision_pilot_review_request(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&review_request()),
        )
        .await;
        assert_eq!(requested_review.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(requested_review.into_body(), 100_000)
            .await
            .unwrap();
        let review_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(review_json["review"]["status"], "pending");
        assert_eq!(review_json["review"]["link"]["replay_hash"], replay_hash);
        let approval_id = review_json["review"]["link"]["approval_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let status_request = |tenant_id: &str, hash: &str| DecisionPilotReviewStatusRequest {
            tenant_id: tenant_id.into(),
            acl: "private".into(),
            snapshot_id: "synthetic-support-47-35".into(),
            model_version: "dashboard-synthetic-capacity-v1-47-35".into(),
            scenario_id: "dashboard-synthetic-baseline-two-agents-47-35".into(),
            expected_hash: hash.into(),
            approval_id: approval_id.clone(),
        };
        let wrong_scope_review = handle_decision_pilot_review_status(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&status_request("other-tenant", &replay_hash)),
        )
        .await;
        assert_eq!(
            wrong_scope_review.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        let wrong_hash_review = handle_decision_pilot_review_status(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&status_request("tenant-a", &"1".repeat(64))),
        )
        .await;
        assert_eq!(wrong_hash_review.status(), axum::http::StatusCode::CONFLICT);
        let denied_status = handle_decision_pilot_review_status(
            State(state.clone()),
            employee_headers.clone(),
            decision_body(&status_request("tenant-a", &replay_hash)),
        )
        .await;
        assert_eq!(denied_status.status(), axum::http::StatusCode::FORBIDDEN);
        let broker = crate::approval::ApprovalBroker::open(&home).unwrap();
        broker
            .decide(
                &crate::approval::ApprovalId::from(approval_id.clone()),
                true,
                "human-reviewer",
            )
            .await
            .unwrap();
        let approved_review = handle_decision_pilot_review_status(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&status_request("tenant-a", &replay_hash)),
        )
        .await;
        assert_eq!(approved_review.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(approved_review.into_body(), 100_000)
            .await
            .unwrap();
        let approved_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(approved_json["review"]["status"], "approved");
        assert_eq!(approved_json["review"]["decided_by"], "human-reviewer");
        let scope = DecisionScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let source = decision_store
            .load_daily_run(&scope, &replay_hash)
            .unwrap()
            .source_version_hashes[0]
            .clone();
        decision_store
            .revoke_source_version(&scope, &source)
            .unwrap();
        let revoked_review = handle_decision_pilot_review_status(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&status_request("tenant-a", &replay_hash)),
        )
        .await;
        assert_eq!(revoked_review.status(), axum::http::StatusCode::GONE);
        let staged_lifecycle = handle_decision_synthetic_pilot_lifecycle(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&lifecycle_request("tenant-a", 47)),
        )
        .await;
        assert_eq!(staged_lifecycle.status(), axum::http::StatusCode::OK);
        let staged_body = axum::body::to_bytes(staged_lifecycle.into_body(), 10_000)
            .await
            .unwrap();
        let staged_json: serde_json::Value = serde_json::from_slice(&staged_body).unwrap();
        assert_eq!(staged_json["stage_outcome"], "staged");
        let connector_dashboard = handle_ccr_dashboard(
            State(state.clone()),
            admin_headers.clone(),
            Query(CcrDashboardQuery {
                tenant_id: "tenant-a".into(),
            }),
        )
        .await;
        assert_eq!(connector_dashboard.status(), axum::http::StatusCode::OK);
        let dashboard_body = axum::body::to_bytes(connector_dashboard.into_body(), 100_000)
            .await
            .unwrap();
        let dashboard_json: serde_json::Value = serde_json::from_slice(&dashboard_body).unwrap();
        assert_eq!(dashboard_json["connector_lifecycle"]["pending_events"], 1);
        let byte_check_pilot = handle_decision_synthetic_pilot(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&DecisionSyntheticPilotRequest {
                tenant_id: "tenant-byte-check".into(),
                acl: "private".into(),
                seed: 47,
                days: 35,
            }),
        )
        .await;
        assert_eq!(byte_check_pilot.status(), axum::http::StatusCode::OK);
        let byte_check_body = axum::body::to_bytes(byte_check_pilot.into_body(), 10_000)
            .await
            .unwrap();
        let byte_check_json: serde_json::Value = serde_json::from_slice(&byte_check_body).unwrap();
        let byte_check_artifact = byte_check_json["source_artifact_id"].as_str().unwrap();
        rusqlite::Connection::open(home.join("memory.db"))
            .unwrap()
            .execute(
                "UPDATE causal_artifacts SET content='changed' WHERE id=?1",
                [byte_check_artifact],
            )
            .unwrap();
        let byte_check_rejected = handle_decision_synthetic_pilot_lifecycle(
            State(state.clone()),
            admin_headers.clone(),
            decision_body(&lifecycle_request("tenant-byte-check", 47)),
        )
        .await;
        assert_eq!(
            byte_check_rejected.status(),
            axum::http::StatusCode::CONFLICT
        );

        let protocol_request = || CausalNegativeControlProtocolRequest {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
            external_id: "exclusion".into(),
            version: "v1".into(),
            lineage_id: "synthetic-exclusion".into(),
            content: "Synthetic exclusion rule for a negative-control outcome".into(),
            occurred_at: 1,
            retention_at: i64::MAX,
        };
        let protocol_denied = handle_causal_negative_control_protocol(
            State(state.clone()),
            employee_headers.clone(),
            Json(protocol_request()),
        )
        .await;
        assert_eq!(protocol_denied.status(), axum::http::StatusCode::FORBIDDEN);
        let protocol_created = handle_causal_negative_control_protocol(
            State(state.clone()),
            admin_headers.clone(),
            Json(protocol_request()),
        )
        .await;
        assert_eq!(protocol_created.status(), axum::http::StatusCode::OK);
        let store = CausalStore::new(home.join("memory.db"));
        let expected_protocol = store
            .add_artifact(
                &EvidenceScope {
                    tenant_id: "tenant-a".into(),
                    acl: "private".into(),
                },
                "negative_control_protocol",
                "exclusion",
                "v1",
                "synthetic-exclusion",
                "Synthetic exclusion rule for a negative-control outcome",
                1,
                i64::MAX,
            )
            .unwrap();
        assert!(!expected_protocol.id.is_empty());
        let review_denied = handle_causal_negative_control_review(
            State(state.clone()),
            employee_headers.clone(),
            Json(CausalNegativeControlReviewRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                model_id: "missing".into(),
                variable_id: "missing".into(),
                protocol_artifact_id: expected_protocol.id.clone(),
                verdict: duduclaw_memory::causal_model::AssumptionVerdict::Pass,
                rationale: "This review must not be accepted from an employee".into(),
                expected_review_id: None,
            }),
        )
        .await;
        assert_eq!(review_denied.status(), axum::http::StatusCode::FORBIDDEN);

        let denied_extract = handle_causal_extract(
            State(state.clone()),
            employee_headers.clone(),
            Json(CausalExtractRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                artifact_id: "source".into(),
                question: "Why?".into(),
            }),
        )
        .await;
        assert_eq!(denied_extract.status(), axum::http::StatusCode::FORBIDDEN);
        let disabled_extract = handle_causal_extract(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalExtractRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                artifact_id: "source".into(),
                question: "Why?".into(),
            }),
        )
        .await;
        assert_eq!(
            disabled_extract.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        std::fs::write(
            home.join("config.toml"),
            "[causal_extraction]\nenabled = true\nprovider = 'anthropic'\nmodel = 'claude-test'\nallowed_scopes = [{tenant_id='different-tenant',acl='private'}]",
        )
        .unwrap();
        let denied_scope_extract = handle_causal_extract(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalExtractRequest {
                tenant_id: "tenant-a".into(),
                acl: "private".into(),
                artifact_id: "source".into(),
                question: "Why?".into(),
            }),
        )
        .await;
        assert_eq!(
            denied_scope_extract.status(),
            axum::http::StatusCode::FORBIDDEN
        );

        let conn = rusqlite::Connection::open(home.join("memory.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (
            id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, content TEXT NOT NULL,
            timestamp TEXT NOT NULL, quarantined INTEGER NOT NULL DEFAULT 0,
            valid_until TEXT, invalidated_at TEXT
        );
        INSERT INTO memories (id,agent_id,content,timestamp)
        VALUES ('m1','agent-a','synthetic note','2026-01-01T00:00:00Z');",
        )
        .unwrap();
        drop(conn);
        let denied_import = handle_causal_import_memory(
            State(state.clone()),
            employee_headers.clone(),
            Json(CausalImportMemoryRequest {
                agent_id: "agent-a".into(),
                memory_id: "m1".into(),
            }),
        )
        .await;
        assert_eq!(denied_import.status(), axum::http::StatusCode::FORBIDDEN);
        let imported = handle_causal_import_memory(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalImportMemoryRequest {
                agent_id: "agent-a".into(),
                memory_id: "m1".into(),
            }),
        )
        .await;
        assert_eq!(imported.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(imported.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["source"]["acl"], "agent-private");
        assert_eq!(value["source"]["tenant_id"], "agent-a");
        let wiki = home.join("agents/agent-a/wiki/sources");
        std::fs::create_dir_all(&wiki).unwrap();
        std::fs::write(wiki.join("queue.md"),
            "---\ntitle: Queue\ncreated: 2026-01-01\nupdated: 2026-01-02\ntrust: 0.9\n---\nSynthetic queue note.\n").unwrap();
        let denied_wiki = handle_causal_import_wiki(
            State(state.clone()),
            employee_headers.clone(),
            Json(CausalImportWikiRequest {
                agent_id: "agent-a".into(),
                page_path: "sources/queue.md".into(),
            }),
        )
        .await;
        assert_eq!(denied_wiki.status(), axum::http::StatusCode::FORBIDDEN);
        let imported_wiki = handle_causal_import_wiki(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalImportWikiRequest {
                agent_id: "agent-a".into(),
                page_path: "sources/queue.md".into(),
            }),
        )
        .await;
        assert_eq!(imported_wiki.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(imported_wiki.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["source"]["kind"], "wiki_agent");
        assert_eq!(value["source"]["acl"], "agent-private");
        let shared = home.join("shared/wiki/sources");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("queue.md"),
            "---\ntitle: Shared queue\ncreated: 2026-01-01\nupdated: 2026-01-02\ntrust: 0.9\n---\nShared synthetic note.\n").unwrap();
        std::fs::write(
            home.join("shared/wiki/.scope.toml"),
            "[namespaces.sources]\nmode = 'agent_writable'\n",
        )
        .unwrap();
        let denied_shared = handle_causal_import_shared_wiki(
            State(state.clone()),
            employee_headers.clone(),
            Json(CausalImportSharedWikiRequest {
                page_path: "sources/queue.md".into(),
            }),
        )
        .await;
        assert_eq!(denied_shared.status(), axum::http::StatusCode::FORBIDDEN);
        let imported_shared = handle_causal_import_shared_wiki(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalImportSharedWikiRequest {
                page_path: "sources/queue.md".into(),
            }),
        )
        .await;
        assert_eq!(imported_shared.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(imported_shared.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["source"]["kind"], "wiki_shared");
        assert_eq!(value["source"]["tenant_id"], "workspace");
        assert_eq!(value["source"]["acl"], "shared-wiki");

        let store = CausalStore::new(home.join("memory.db"));
        let scope = EvidenceScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let source = store
            .add_artifact(
                &scope,
                "ticket",
                "t1",
                "v1",
                "thread-1",
                "A affects B",
                1,
                i64::MAX,
            )
            .unwrap();
        let claim = store
            .add_claim(
                &scope,
                "A",
                "B",
                0,
                1,
                &serde_json::json!({}),
                ClaimModality::Asserted,
            )
            .unwrap();
        store
            .add_evidence(
                &scope,
                &claim.id,
                &source.id,
                0,
                1,
                "A",
                EvidenceStance::Supports,
                None,
                "test",
            )
            .unwrap();
        let review = CausalClaimReviewRequest {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
            id: claim.id.clone(),
            expected_state: "candidate".into(),
            accept: true,
        };
        let accepted =
            handle_causal_claim_review(State(state.clone()), admin_headers.clone(), Json(review))
                .await;
        assert_eq!(accepted.status(), axum::http::StatusCode::OK);
        assert_eq!(
            store
                .read_claim(&scope, &claim.id)
                .unwrap()
                .reviewer
                .as_deref(),
            Some(admin.id.as_str())
        );
        let stale = handle_causal_claim_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalClaimReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: claim.id.clone(),
                expected_state: "candidate".into(),
                accept: false,
            }),
        )
        .await;
        assert_eq!(stale.status(), axum::http::StatusCode::CONFLICT);
        let a = store
            .register_variable(
                &scope,
                "A",
                "v1",
                "candidate treatment",
                "yes/no",
                VariableKind::Binary,
            )
            .unwrap();
        let b = store
            .register_variable(
                &scope,
                "B",
                "v1",
                "candidate outcome",
                "count",
                VariableKind::Count,
            )
            .unwrap();
        let control = store
            .register_variable(
                &scope,
                "unrelated-control",
                "v1",
                "synthetic negative outcome",
                "count",
                VariableKind::Count,
            )
            .unwrap();
        let alias_set = handle_causal_alias_set(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalAliasSetRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                alias: "Alt-A".into(),
                canonical_name: "A".into(),
                expected_review_id: None,
            }),
        )
        .await;
        assert_eq!(alias_set.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(alias_set.into_body(), 100_000)
            .await
            .unwrap();
        let alias_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let alias_review_id = alias_response["alias"]["review_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(alias_response["alias"]["reviewer"], admin.id);
        let aliases = handle_causal_aliases(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalAliasesQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                limit: Some(10),
            }),
        )
        .await;
        let body = axum::body::to_bytes(aliases.into_body(), 100_000)
            .await
            .unwrap();
        let listed_aliases: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(listed_aliases["aliases"][0]["canonical_name"], "A");
        let stale_alias = handle_causal_alias_set(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalAliasSetRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                alias: "Alt-A".into(),
                canonical_name: "A".into(),
                expected_review_id: None,
            }),
        )
        .await;
        assert_eq!(stale_alias.status(), axum::http::StatusCode::CONFLICT);
        let stale_revoke = handle_causal_alias_revoke(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalAliasRevokeRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                alias: "Alt-A".into(),
                expected_review_id: "wrong".into(),
            }),
        )
        .await;
        assert_eq!(stale_revoke.status(), axum::http::StatusCode::CONFLICT);
        let revoked_alias = handle_causal_alias_revoke(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalAliasRevokeRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                alias: "Alt-A".into(),
                expected_review_id: alias_review_id,
            }),
        )
        .await;
        assert_eq!(revoked_alias.status(), axum::http::StatusCode::OK);
        let model = store
            .create_model(
                &scope,
                &ModelDraft {
                    name: "review-pilot".into(),
                    version: "v1".into(),
                    treatment_variable_id: a.id.clone(),
                    outcome_variable_id: b.id.clone(),
                    population: "synthetic".into(),
                    window_start: 0,
                    window_end: 100,
                    variable_ids: vec![a.id, b.id, control.id.clone()],
                    claim_ids: vec![claim.id.clone()],
                },
            )
            .unwrap();
        let draft = handle_causal_model(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalItemQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: model.id.clone(),
                offset: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(draft.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(draft.into_body(), 100_000)
            .await
            .unwrap();
        let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(view["review"]["variables"].as_array().unwrap().len(), 3);
        assert_eq!(view["review"]["edges"][0]["id"], claim.id);
        assert_eq!(view["parent_adjustment"]["status"], "unknown");
        let original_digest = view["review"]["active_opposition_digest"]
            .as_str()
            .unwrap()
            .to_owned();
        let approved = handle_causal_model_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalModelReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: model.id.clone(),
                expected_state: "draft".into(),
                expected_opposition_digest: original_digest.clone(),
                approve: true,
                acknowledge_conflicts: false,
            }),
        )
        .await;
        assert_eq!(approved.status(), axum::http::StatusCode::OK);
        let approved_detail = handle_causal_model(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalItemQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: model.id.clone(),
                offset: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(approved_detail.status(), axum::http::StatusCode::OK);
        let approved_body = axum::body::to_bytes(approved_detail.into_body(), 100_000)
            .await
            .unwrap();
        let approved_view: serde_json::Value = serde_json::from_slice(&approved_body).unwrap();
        assert_eq!(
            approved_view["parent_adjustment"]["status"],
            "graphically_admissible"
        );
        assert_eq!(
            approved_view["parent_adjustment"]["adjustment_variable_ids"],
            serde_json::json!([])
        );
        assert_eq!(
            store
                .read_model(&scope, &model.id)
                .unwrap()
                .reviewer
                .as_deref(),
            Some(admin.id.as_str())
        );
        let assumption_view = handle_causal_assumptions(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalAssumptionsQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                model_id: model.id.clone(),
            }),
        )
        .await;
        assert_eq!(assumption_view.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(assumption_view.into_body(), 100_000)
            .await
            .unwrap();
        let assumption_view: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(assumption_view["reviews"].as_array().unwrap().len(), 0);
        assert_eq!(assumption_view["readiness"]["state"], "unknown");
        let assumption_request = || CausalAssumptionReviewRequest {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
            model_id: model.id.clone(),
            kind: duduclaw_memory::causal_model::AssumptionKind::DataAvailability,
            verdict: duduclaw_memory::causal_model::AssumptionVerdict::Pass,
            rationale: "Synthetic data availability has been reviewed".into(),
            expected_review_id: None,
        };
        let assumption_denied = handle_causal_assumption_review(
            State(state.clone()),
            employee_headers.clone(),
            Json(assumption_request()),
        )
        .await;
        assert_eq!(
            assumption_denied.status(),
            axum::http::StatusCode::FORBIDDEN
        );
        let assumption_saved = handle_causal_assumption_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(assumption_request()),
        )
        .await;
        assert_eq!(assumption_saved.status(), axum::http::StatusCode::OK);
        let current_assumptions = store.current_assumption_reviews(&scope, &model.id).unwrap();
        assert_eq!(current_assumptions.len(), 1);
        assert_eq!(current_assumptions[0].reviewer, admin.id);
        let assumption_stale = handle_causal_assumption_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(assumption_request()),
        )
        .await;
        assert_eq!(assumption_stale.status(), axum::http::StatusCode::CONFLICT);
        let reviewed_control = handle_causal_negative_control_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalNegativeControlReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                model_id: model.id.clone(),
                variable_id: control.id.clone(),
                protocol_artifact_id: expected_protocol.id.clone(),
                verdict: duduclaw_memory::causal_model::AssumptionVerdict::Pass,
                rationale: "Synthetic control is excluded from the treatment path".into(),
                expected_review_id: None,
            }),
        )
        .await;
        assert_eq!(reviewed_control.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(reviewed_control.into_body(), 100_000)
            .await
            .unwrap();
        let review_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let review_id = review_response["review_id"].as_str().unwrap();
        let stale_control_review = handle_causal_negative_control_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalNegativeControlReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                model_id: model.id.clone(),
                variable_id: control.id.clone(),
                protocol_artifact_id: expected_protocol.id.clone(),
                verdict: duduclaw_memory::causal_model::AssumptionVerdict::Fail,
                rationale: "This stale submission must not replace a newer review".into(),
                expected_review_id: None,
            }),
        )
        .await;
        assert_eq!(
            stale_control_review.status(),
            axum::http::StatusCode::CONFLICT
        );
        assert!(matches!(
            store
                .negative_control_readiness(&scope, &model.id, &control.id, review_id)
                .unwrap(),
            duduclaw_memory::causal_negative_control::NegativeControlReadiness::Reviewed { .. }
        ));
        let conn = rusqlite::Connection::open(home.join("memory.db")).unwrap();
        let recorded_reviewer: String = conn
            .query_row(
                "SELECT reviewer FROM causal_negative_control_reviews WHERE id=?1",
                [review_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(recorded_reviewer, admin.id);
        let control_view = handle_causal_negative_control_review_get(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalNegativeControlReviewQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                model_id: model.id.clone(),
                variable_id: control.id.clone(),
            }),
        )
        .await;
        assert_eq!(control_view.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(control_view.into_body(), 100_000)
            .await
            .unwrap();
        let control_view: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(control_view["review"]["id"], review_id);
        assert_eq!(control_view["readiness"]["state"], "reviewed");
        let estimated = handle_causal_effect_estimate(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalEffectEstimateRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                model_id: model.id.clone(),
                external_id: "empty-data".into(),
                version: "v1".into(),
                lineage_id: "empty-data".into(),
                occurred_at: 1,
                retention_at: i64::MAX,
                dataset: duduclaw_memory::causal_effect::ObservedDataset {
                    adjustment_variable_ids: vec![],
                    evaluation_cutoff: None,
                    negative_control: None,
                    units: vec![],
                },
            }),
        )
        .await;
        assert_eq!(estimated.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(estimated.into_body(), 100_000)
            .await
            .unwrap();
        let effect_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(effect_response["result"]["state"], "unknown");
        assert!(effect_response["dataset_artifact_id"].as_str().is_some());
        let opposing = store
            .add_artifact(
                &scope,
                "ticket",
                "t2",
                "v1",
                "thread-2",
                "A may not affect B",
                2,
                i64::MAX,
            )
            .unwrap();
        store
            .add_evidence(
                &scope,
                &claim.id,
                &opposing.id,
                0,
                1,
                "A",
                EvidenceStance::Opposes,
                None,
                "test",
            )
            .unwrap();
        let stale_opposition = handle_causal_model_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalModelReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: model.id.clone(),
                expected_state: "approved".into(),
                expected_opposition_digest: original_digest,
                approve: true,
                acknowledge_conflicts: true,
            }),
        )
        .await;
        assert_eq!(stale_opposition.status(), axum::http::StatusCode::CONFLICT);
        let current = store.model_review_view(&scope, &model.id).unwrap();
        assert_eq!(current.effective_state, "needs_review");
        let reviewed = handle_causal_model_review(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalModelReviewRequest {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: model.id.clone(),
                expected_state: "approved".into(),
                expected_opposition_digest: current.active_opposition_digest,
                approve: true,
                acknowledge_conflicts: true,
            }),
        )
        .await;
        assert_eq!(reviewed.status(), axum::http::StatusCode::OK);
        let models = handle_causal_models(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalModelsQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                limit: Some(10),
            }),
        )
        .await;
        let body = axum::body::to_bytes(models.into_body(), 100_000)
            .await
            .unwrap();
        let listed_models: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(listed_models["models"][0]["model"]["id"], model.id);
        let listed = handle_causal_claims(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalClaimsQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                review_state: Some("accepted".into()),
                limit: Some(10),
            }),
        )
        .await;
        assert_eq!(listed.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(listed.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["claims"][0]["id"], claim.id);
        let detail = handle_causal_claim(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalItemQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: claim.id.clone(),
                offset: None,
                limit: None,
            }),
        )
        .await;
        let body = axum::body::to_bytes(detail.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["effective_state"], "accepted");
        assert_eq!(value["evidence"][0]["span"]["excerpt"], "A");
        let source_response = handle_causal_source(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalItemQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: source.id.clone(),
                offset: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(source_response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(source_response.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["text"], "A affects B");
        let evidence_id = store.evidence_for_claim(&scope, &claim.id).unwrap()[0]
            .span
            .id
            .clone();
        let revision_request = CausalClaimReviseRequest {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
            id: claim.id.clone(),
            revision: duduclaw_memory::causal_revision::ClaimRevisionInput {
                expected_state: "accepted".into(),
                cause_variable: "A".into(),
                effect_variable: "C".into(),
                lag_min_seconds: 0,
                lag_max_seconds: 2,
                modality: ClaimModality::Speculated,
                context: serde_json::json!({}),
                evidence_ids: vec![evidence_id],
                note: "corrected candidate".into(),
            },
        };
        let denied_revision = handle_causal_claim_revise(
            State(state.clone()),
            employee_headers.clone(),
            Json(CausalClaimReviseRequest {
                tenant_id: revision_request.tenant_id.clone(),
                acl: revision_request.acl.clone(),
                id: revision_request.id.clone(),
                revision: revision_request.revision.clone(),
            }),
        )
        .await;
        assert_eq!(denied_revision.status(), axum::http::StatusCode::FORBIDDEN);
        let revised = handle_causal_claim_revise(
            State(state.clone()),
            admin_headers.clone(),
            Json(revision_request),
        )
        .await;
        assert_eq!(revised.status(), axum::http::StatusCode::OK);
        assert_eq!(
            store.read_claim(&scope, &claim.id).unwrap().review_state,
            "superseded"
        );
        let remove_request = || CausalSourceRemovalRequest {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
            artifact_id: source.id.clone(),
        };
        let denied_remove = handle_causal_source_invalidate(
            State(state.clone()),
            employee_headers.clone(),
            Json(remove_request()),
        )
        .await;
        assert_eq!(denied_remove.status(), axum::http::StatusCode::FORBIDDEN);
        let wrong_scope_remove = handle_causal_source_invalidate(
            State(state.clone()),
            admin_headers.clone(),
            Json(CausalSourceRemovalRequest {
                tenant_id: "tenant-b".into(),
                ..remove_request()
            }),
        )
        .await;
        assert_eq!(
            wrong_scope_remove.status(),
            axum::http::StatusCode::NOT_FOUND
        );
        assert!(store.source_text(&scope, &source.id).is_ok());
        let invalidated = handle_causal_source_invalidate(
            State(state.clone()),
            admin_headers.clone(),
            Json(remove_request()),
        )
        .await;
        assert_eq!(invalidated.status(), axum::http::StatusCode::OK);
        let erased = handle_causal_source_erase(
            State(state.clone()),
            admin_headers.clone(),
            Json(remove_request()),
        )
        .await;
        assert_eq!(erased.status(), axum::http::StatusCode::OK);
        let erase_retry = handle_causal_source_erase(
            State(state.clone()),
            admin_headers.clone(),
            Json(remove_request()),
        )
        .await;
        assert_eq!(erase_retry.status(), axum::http::StatusCode::OK);
        let stored_content: String = rusqlite::Connection::open(home.join("memory.db"))
            .unwrap()
            .query_row(
                "SELECT content FROM causal_artifacts WHERE id=?1",
                [&source.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(stored_content.is_empty());
        let revoked = handle_causal_source(
            State(state.clone()),
            admin_headers.clone(),
            Query(CausalItemQuery {
                tenant_id: scope.tenant_id.clone(),
                acl: scope.acl.clone(),
                id: source.id.clone(),
                offset: None,
                limit: None,
            }),
        )
        .await;
        assert_eq!(revoked.status(), axum::http::StatusCode::NOT_FOUND);
        let detail = handle_causal_claim(
            State(state),
            admin_headers,
            Query(CausalItemQuery {
                tenant_id: scope.tenant_id,
                acl: scope.acl,
                id: claim.id,
                offset: None,
                limit: None,
            }),
        )
        .await;
        let body = axum::body::to_bytes(detail.into_body(), 100_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["effective_state"], "superseded");
        assert_eq!(value["revisions"][0]["reviewer"], admin.id);
        assert_eq!(value["evidence"][0]["span"]["excerpt"], "");
        assert_eq!(
            store
                .model_state(
                    &EvidenceScope {
                        tenant_id: "tenant-a".into(),
                        acl: "private".into()
                    },
                    &model.id
                )
                .unwrap(),
            "needs_review"
        );
    }

    /// W3-2 regression: `begin_ccr_revocation`'s fence had no clear path, so
    /// an abandoned revoke hid a live source with no way back. The recovery
    /// route must stay admin-only, audited, and refuse once the revocation
    /// has actually taken effect.
    #[tokio::test]
    async fn clear_revocation_fence_is_admin_only_audited_and_refuses_a_real_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let admin = user_db
            .create_user(
                "fence-admin@example.test",
                "Admin",
                "test-password",
                UserRole::Admin,
            )
            .unwrap();
        let employee = user_db
            .create_user(
                "fence-employee@example.test",
                "Employee",
                "test-password",
                UserRole::Employee,
            )
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"fence-clear-test-secret-32-bytes!!!!"));
        let admin_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &admin, &[]);
        let employee_token = crate::auth_config::issue_test_access_token(&user_db, &jwt_config, &employee, &[]);
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home.clone(),
        });
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            "authorization",
            format!("Bearer {admin_token}").parse().unwrap(),
        );
        admin_headers.insert("origin", "http://localhost:18889".parse().unwrap());
        let mut employee_headers = admin_headers.clone();
        employee_headers.insert(
            "authorization",
            format!("Bearer {employee_token}").parse().unwrap(),
        );

        let store = CausalStore::new(home.join("memory.db"));
        let scope = EvidenceScope {
            tenant_id: "tenant-a".into(),
            acl: "private".into(),
        };
        let source = store
            .add_artifact(
                &scope,
                "ticket",
                "fence-api",
                "v1",
                "lineage",
                "staffing lowered backlog",
                1,
                chrono::Utc::now().timestamp() + 3600,
            )
            .unwrap();
        store.begin_ccr_revocation(&scope, &source.id).unwrap();
        let request = || CausalSourceRemovalRequest {
            tenant_id: scope.tenant_id.clone(),
            acl: scope.acl.clone(),
            artifact_id: source.id.clone(),
        };

        let denied = handle_causal_clear_revocation_fence(
            State(state.clone()),
            employee_headers,
            Json(request()),
        )
        .await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let mut wrong_origin = admin_headers.clone();
        wrong_origin.insert("origin", "https://untrusted.example".parse().unwrap());
        let denied_origin = handle_causal_clear_revocation_fence(
            State(state.clone()),
            wrong_origin,
            Json(request()),
        )
        .await;
        assert_eq!(denied_origin.status(), axum::http::StatusCode::FORBIDDEN);

        let cleared = handle_causal_clear_revocation_fence(
            State(state.clone()),
            admin_headers.clone(),
            Json(request()),
        )
        .await;
        assert_eq!(cleared.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(cleared.into_body(), 10_000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["cleared_version"], source.version);
        assert_eq!(
            store.source_text(&scope, &source.id).unwrap(),
            "staffing lowered backlog"
        );
        let audit = std::fs::read_to_string(home.join("security_audit.jsonl")).unwrap();
        assert!(
            audit.contains("causal_clear_revocation_fence"),
            "restoring a hidden source must leave an audit row"
        );

        // A revocation that took effect is not reversible here.
        store.invalidate_artifact(&scope, &source.id).unwrap();
        let refused =
            handle_causal_clear_revocation_fence(State(state), admin_headers, Json(request()))
                .await;
        assert_eq!(refused.status(), axum::http::StatusCode::CONFLICT);
    }
}

/// Authenticate + authorize a `/api/device/*` REST caller: valid JWT
/// (header or `token` query — browser download links can't set a header),
/// password already changed, admin role, AND appliance mode. Mirrors
/// `authorize_file_access` but additionally enforces the appliance gate —
/// every `device.*` surface (RPC and REST alike) is appliance-only, per
/// `handlers.rs`'s `require_appliance!()` doc comment.
fn authorize_device_admin(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    token_query: Option<&str>,
) -> Result<(), axum::response::Response> {
    let unauthorized = || {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid or expired token" })),
        )
            .into_response()
    };
    let token = extract_bearer_token(headers)
        .or(token_query)
        .ok_or_else(unauthorized)?;
    let ctx = authenticate_jwt(state, token).map_err(|_| unauthorized())?;
    require_password_changed(&ctx)?;
    if !ctx.is_admin() {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "access denied" })),
        )
            .into_response());
    }
    if !duduclaw_core::is_appliance() {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "此功能僅限 DuDuClaw 裝置版（appliance image）使用。",
                "code": crate::handlers::DEVICE_NOT_APPLIANCE_ERROR_CODE,
            })),
        )
            .into_response());
    }
    Ok(())
}

async fn authorize_review_artifact(
    state: &AppState,
    ctx: &UserContext,
    agent: Option<&str>,
    name: &str,
) -> Result<(), axum::response::Response> {
    let denied = || {
        (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error":"access denied"})),
        )
            .into_response()
    };
    let store = state.handler.workflow_store().await.map_err(|_| denied())?;
    crate::review_evidence::download::authorize_artifact_access(
        &state.home_dir,
        &store,
        ctx,
        agent,
        name,
    )
    .await
    .map_err(|_| denied())?;
    crate::workflow::artifact::verify_download(&state.home_dir, &store, agent, name)
        .await
        .map_err(|_| denied())
}

#[derive(serde::Deserialize)]
struct FilesListQuery {
    agent: Option<String>,
    /// I-4: search — archived name / display name / origin, case-insensitive.
    q: Option<String>,
    /// I-4: filter to files the I-2b ledger ties to this task id.
    task_id: Option<String>,
    /// I-4: inclusive lower bound on mtime, Unix epoch ms.
    since: Option<u64>,
    /// I-4: inclusive upper bound on mtime, Unix epoch ms.
    until: Option<u64>,
}

/// GET /api/files — list attachment files for an agent (or the shared dir).
async fn handle_files_list(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<FilesListQuery>,
) -> axum::response::Response {
    let agent = q.agent.as_deref().filter(|s| !s.is_empty());
    let ctx = match authorize_file_access(&state, &headers, None, agent) {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let dir = match crate::files_api::attachments_dir(&state.home_dir, agent) {
        Some(d) => d,
        None => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid agent id" })),
            )
                .into_response();
        }
    };
    let mut files = Vec::new();
    for file in crate::files_api::list_files(&dir) {
        if authorize_review_artifact(&state, &ctx, agent, &file.name)
            .await
            .is_ok()
        {
            files.push(file);
        }
    }
    // I-2b: join the provenance ledger so the panel can say which task / AI
    // staff member delivered a file versus which files a human sent in.
    let index = crate::artifacts::provenance_index(&state.home_dir, agent);
    crate::files_api::attach_provenance(&mut files, &index);
    // I-4: search / task-relation / date-range filters — applied after
    // provenance so `q` can match the ledger's display name and origin, not
    // just the raw on-disk archived name. All optional; the default filter
    // is a no-op so this is byte-identical to pre-I-4 behavior when unused.
    let filter = crate::files_api::FileListFilter {
        query: q.q,
        task_id: q.task_id,
        since_ms: q.since,
        until_ms: q.until,
    };
    let files = crate::files_api::filter_files(files, &filter);
    let mut visible = Vec::new();
    for file in files {
        if authorize_review_artifact(&state, &ctx, agent, &file.name)
            .await
            .is_ok()
        {
            visible.push(file);
        }
    }
    Json(serde_json::json!({ "files": visible })).into_response()
}

#[derive(serde::Deserialize)]
struct FilesDownloadQuery {
    agent: Option<String>,
    name: String,
    /// Optional JWT for browser preview/download links that cannot set an
    /// `Authorization` header (`window.open` / `<a href>`).
    token: Option<String>,
}

#[derive(serde::Deserialize)]
struct ChatAttachmentQuery { id: String, #[serde(default)] preview: bool }

/// Dashboard JWT header only: no credentials in href/src/query strings.
async fn handle_chat_attachment(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<ChatAttachmentQuery>,
) -> axum::response::Response {
    let ctx = match member_http_caller(&state, &headers, Some(("http.chat.attachment", false))).await { Ok(c) => c, Err(r) => return r };
    let max = if q.preview { crate::chat_attachments::limits::MAX_PREVIEW } else { crate::chat_attachments::limits::MAX_DOWNLOAD };
    let (bytes, name, admission) = match state.handler.history_attachment_bytes(&ctx, &q.id, max).await {
        Ok(f) => f,
        Err(_) => return axum::http::StatusCode::NOT_FOUND.into_response(),
    };
    let mime = crate::files_api::content_type_for(&name);
    let inline = matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp");
    let disposition = if inline { "inline" } else { "attachment" };
    let cd = format!("{disposition}; filename*=UTF-8''{}", crate::files_api::encode_filename_star(&name));
    let size = bytes.len();
    let mut response = axum::response::Response::new(crate::chat_attachments::response::body(bytes, admission));
    let h = response.headers_mut();
    h.insert("content-length", axum::http::HeaderValue::from_str(&size.to_string()).expect("numeric length"));
    h.insert("content-encoding", axum::http::HeaderValue::from_static("identity"));
    h.insert("content-type", axum::http::HeaderValue::from_static(mime));
    h.insert("content-disposition", axum::http::HeaderValue::from_str(&cd).unwrap_or_else(|_| axum::http::HeaderValue::from_static("attachment")));
    h.insert("x-content-type-options", axum::http::HeaderValue::from_static("nosniff"));
    h.insert("cache-control", axum::http::HeaderValue::from_static("private, no-store"));
    h.insert("content-security-policy", axum::http::HeaderValue::from_static("sandbox; default-src 'none'"));
    response
}

#[cfg(test)]
mod chat_attachments_http_tests;

#[cfg(test)]
mod member_key_content_http_tests;

mod files_snapshot;

/// GET /api/files/download — authorize and serve the same bounded FD snapshot.
async fn handle_files_download(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<FilesDownloadQuery>,
) -> axum::response::Response {
    let agent = q.agent.as_deref().filter(|s| !s.is_empty());
    let ctx = match authorize_file_access(&state, &headers, q.token.as_deref(), agent) {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let snapshot = match files_snapshot::load(&state, &ctx, agent, &q.name,
        crate::chat_attachments::limits::MAX_DOWNLOAD).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    files_snapshot::response(snapshot.bytes, &q.name, crate::files_api::content_type_for(&q.name),
        crate::files_api::is_inline_previewable(&q.name), snapshot.admission)
}

/// GET /api/files/preview — inline bytes or an isolated conversion of the same
/// checked snapshot. Never pass the mutable attachment pathname to LibreOffice.
async fn handle_files_preview(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<FilesDownloadQuery>,
) -> axum::response::Response {
    let agent = q.agent.as_deref().filter(|s| !s.is_empty());
    let ctx = match authorize_file_access(&state, &headers, q.token.as_deref(), agent) {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let snapshot = match files_snapshot::load(&state, &ctx, agent, &q.name,
        crate::chat_attachments::limits::MAX_PREVIEW).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    // load rechecks live authority against the opened bytes, including inline.
    if crate::files_api::is_inline_previewable(&q.name) {
        return files_snapshot::response(snapshot.bytes, &q.name, crate::files_api::content_type_for(&q.name),
            true, snapshot.admission);
    }
    if !crate::files_api::is_office_convertible(&q.name) {
        return files_snapshot::error(axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "此檔案類型不支援預覽，請下載後開啟");
    }

    // Package A must replace the legacy soffice spawn with an isolated service.
    // Successful ZIP preflight does not make executing this parser as gateway safe.
    if duduclaw_parse_worker::client::required() {
        return files_snapshot::error(axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "隔離預覽服務尚未就緒，請下載檔案開啟。");
    }
    files_snapshot::office_preview(&state, &ctx, agent, &q.name, snapshot).await
}

// ── Voice endpoints (openhuman-parity B: STT + TTS) ──────────────

/// Max accepted STT audio upload (10 MiB — a short push-to-talk clip).
const STT_MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

/// Authenticate a request from its `Authorization: Bearer <jwt>` header.
/// Returns `Ok(())` for a valid active-user access token, else an
/// `into_response()`-ready 401. Same stance as `handle_me`.
fn require_bearer(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<(), axum::response::Response> {
    let token = extract_bearer_token(headers).ok_or_else(|| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing Authorization header" })),
        )
            .into_response()
    })?;
    let ctx = authenticate_jwt(state, token).map_err(|_| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid or expired token" })),
        )
            .into_response()
    })?;
    require_password_changed(&ctx)
}

fn member_http_error(error: String) -> axum::response::Response {
    let status = if error == "member_key_rate_limited" { axum::http::StatusCode::TOO_MANY_REQUESTS }
        else { axum::http::StatusCode::UNAUTHORIZED };
    (status, Json(serde_json::json!({"error": "member key refused", "code": if status == axum::http::StatusCode::TOO_MANY_REQUESTS {
        "member_key_rate_limited" } else { "member_key_refused" }}))).into_response()
}

/// Explicit member HTTP surfaces only; task RPC is charged by dispatch.
async fn member_http_caller(state: &AppState, headers: &axum::http::HeaderMap,
    operation: Option<(&str, bool)>) -> Result<UserContext, axum::response::Response> {
    if let Some(raw) = extract_bearer_token(headers)
        && duduclaw_auth::member_keys::is_member_key(raw) {
        let home = state.home_dir.clone();
        let db = state.user_db.clone();
        let raw = raw.to_owned();
        let operation = operation.map(|(method, write)| (method.to_owned(), write));
        return tokio::task::spawn_blocking(move || {
            let ctx = crate::member_keys::authenticate(&home, &db, &raw).map_err(member_http_error)?;
            if let Some((method, write)) = operation {
                crate::member_keys::record_call(&home, &db, &ctx, &method, write).map_err(member_http_error)?;
                if crate::handlers::member_contract::MEMBER_KEY_CONVERSATION_HTTP_OPERATIONS.contains(&method.as_str()) {
                    let live = crate::member_keys::refresh_authority(&home, &db, &ctx).map_err(member_http_error)?;
                    if !live.include_conversations {
                        return Err((axum::http::StatusCode::FORBIDDEN, Json(serde_json::json!({
                            "error": "member key conversation scope required", "code": "member_key_conversation_scope"
                        }))).into_response());
                    }
                    return Ok(live.context);
                }
            }
            Ok(ctx)
        }).await.map_err(|_| member_http_error("member key authority unavailable".into()))?;
    }
    knowledge_caller(state, headers)
}

/// Bearer JWT → active, password-changed dashboard user (fail-closed).
/// The error is the ready-to-send response, like `require_bearer`.
#[allow(clippy::result_large_err)]
fn knowledge_caller(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<UserContext, axum::response::Response> {
    let token = extract_bearer_token(headers).ok_or_else(|| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing Authorization header" })),
        )
            .into_response()
    })?;
    let ctx = authenticate_jwt(state, token).map_err(|_| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid or expired token" })),
        )
            .into_response()
    })?;
    require_password_changed(&ctx)?;
    Ok(ctx)
}

/// Extension handlers receive current authority, never the role/bindings cached
/// in a JWT. Reuse the core token/epoch/account/password checks first.
fn extension_caller(state: &AppState, headers: &axum::http::HeaderMap, minimum_role: duduclaw_auth::UserRole) -> Result<UserContext, axum::response::Response> {
    let identity = knowledge_caller(state, headers)?;
    let ctx = crate::machine_employee::live_user_context(state.handler.home_dir(), &state.user_db, &identity.user_id)
        .map_err(|_| axum::http::StatusCode::UNAUTHORIZED.into_response())?
        .ok_or_else(|| axum::http::StatusCode::UNAUTHORIZED.into_response())?;
    require_password_changed(&ctx)?;
    if !ctx.has_role(minimum_role) {
        return Err(axum::http::StatusCode::FORBIDDEN.into_response());
    }
    Ok(ctx)
}

/// POST /api/knowledge/upload — see `knowledge::upload`.
async fn handle_knowledge_upload(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    multipart: Multipart,
) -> axum::response::Response {
    match member_http_caller(&state, &headers, Some(("http.knowledge.upload", true))).await {
        Ok(ctx) => {
            crate::knowledge::upload::handle_upload(
                &state.home_dir,
                &ctx,
                Some(state.user_db.clone()),
                multipart,
            )
            .await
        }
        Err(resp) => resp,
    }
}

/// The only methods `POST /api/tasks/rpc` forwards.
const TASK_RPC_HTTP_METHODS: [&str; 2] = ["tasks.goal_create", "tasks.skill_assign"];

/// Requests with files `POST /api/tasks/rpc` works on at once; each one can
/// hold its ~67 MB body, the parsed JSON and the decoded files in memory.
static TASK_RPC_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Longest a `POST /api/tasks/rpc` body may take to arrive once it holds a slot.
const TASK_RPC_BODY_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// POST /api/tasks/rpc — `{ "method", "params" }` for a task RPC whose
/// attachments do not fit a dashboard socket frame. Authenticated like the
/// knowledge upload (Bearer JWT, password already changed), then dispatched
/// through `MethodHandler::handle`, so the live identity, edition and
/// per-method authorisation are exactly the socket's. Answers with the same
/// `res` frame the socket would send.
async fn handle_task_rpc_with_files(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Body,
) -> axum::response::Response {
    // Authenticate and take a slot from the headers alone, before a byte of
    // the (up to ~67 MB) body is read: an unauthenticated or surplus request
    // is refused without the gateway buffering its upload.
    let ctx = match member_http_caller(&state, &headers, None).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let too_large = || {
        (
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": "request body too large" })),
        )
            .into_response()
    };
    let declared = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > crate::handlers::task_attachments::MAX_TASK_RPC_BODY_BYTES as u64) {
        return too_large();
    }
    let Ok(_slot) = TASK_RPC_SLOTS.try_acquire() else {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "busy: another upload is in progress, try again" })),
        )
            .into_response();
    };
    let bad_request = |msg: &str| {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response()
    };
    // A slow sender must not hold one of the two slots indefinitely.
    let read = tokio::time::timeout(
        TASK_RPC_BODY_READ_TIMEOUT,
        axum::body::to_bytes(body, crate::handlers::task_attachments::MAX_TASK_RPC_BODY_BYTES),
    )
    .await;
    let body = match read {
        Ok(Ok(b)) => b,
        Ok(Err(_)) => return too_large(),
        Err(_) => {
            return (
                axum::http::StatusCode::REQUEST_TIMEOUT,
                Json(serde_json::json!({ "error": "upload took too long" })),
            )
                .into_response();
        }
    };
    let mut req: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return bad_request("body must be JSON"),
    };
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if !TASK_RPC_HTTP_METHODS.contains(&method.as_str()) {
        return bad_request("method not available here");
    }
    let params = match req.get_mut("params").map(serde_json::Value::take) {
        Some(p @ serde_json::Value::Object(_)) => p,
        _ => return bad_request("params must be an object"),
    };
    let frame = state.handler.handle(&method, params, &ctx).await;
    Json(frame).into_response()
}

/// GET /api/knowledge/sources/{id}/original — see `knowledge::upload`.
async fn handle_knowledge_original(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    match member_http_caller(&state, &headers, Some(("http.knowledge.original", false))).await {
        Ok(ctx) => {
            crate::knowledge::upload::handle_original(
                &state.home_dir,
                &ctx,
                Some(state.user_db.clone()),
                &id,
            )
            .await
        }
        Err(resp) => resp,
    }
}

/// POST /api/experts/upload — stage an expert-pack `.zip` (or a single-file
/// agent definition: `.md` subagent / instructions, Dify `.yml`) for
/// installation.
///
/// Multipart body with a `file` (or `pack`) part, ≤50 MiB. Admin-only
/// (Bearer JWT + role check — fail-closed). The upload is staged under
/// `<home>/tmp/expert-uploads/<uuid>-<sanitized-name>.zip` (client filename
/// contributes only a sanitized basename — no traversal) and the resulting
/// server-local path is returned for a follow-up `experts.install` RPC, which
/// runs the full install pipeline (zip-slip fenced extraction + security
/// scanning) on it.
async fn handle_expert_upload(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> axum::response::Response {
    // Bearer + admin — a valid non-admin token is rejected (fail-closed).
    let token = match extract_bearer_token(&headers) {
        Some(t) => t,
        None => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "missing Authorization header", "code": "upload.unauthorized" })),
            )
                .into_response();
        }
    };
    let ctx = match authenticate_jwt(&state, token) {
        Ok(c) => c,
        Err(_) => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "invalid or expired token", "code": "upload.unauthorized" })),
            )
                .into_response();
        }
    };
    if let Err(resp) = require_password_changed(&ctx) {
        return resp;
    }
    if !ctx.is_admin() {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "只有管理員可以匯入 AI 團隊", "code": "upload.forbidden" })),
        )
            .into_response();
    }

    let mut data: Option<Vec<u8>> = None;
    let mut client_name = "pack.zip".to_string();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("malformed multipart: {e}"), "code": "upload.malformed" })),
                )
                    .into_response();
            }
        };
        match field.name().unwrap_or("") {
            "file" | "pack" => {
                if let Some(fname) = field.file_name() {
                    if !fname.is_empty() {
                        client_name = fname.to_string();
                    }
                }
                match field.bytes().await {
                    Ok(bytes) => {
                        if bytes.len() > crate::expert_admin::MAX_EXPERT_UPLOAD_BYTES {
                            return (
                                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                                Json(serde_json::json!({
                                    "error": "檔案超過 50 MB 上限",
                                    "code": "upload.too_large"
                                })),
                            )
                                .into_response();
                        }
                        data = Some(bytes.to_vec());
                    }
                    Err(e) => {
                        // axum surfaces the DefaultBodyLimit breach here too.
                        return (
                            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                            Json(serde_json::json!({
                                "error": format!("讀取上傳內容失敗（檔案過大或連線中斷）: {e}"),
                                "code": "upload.interrupted"
                            })),
                        )
                            .into_response();
                    }
                }
            }
            _ => {}
        }
    }

    let Some(data) = data else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "missing 'file' field", "code": "upload.no_file" })),
        )
            .into_response();
    };
    // Light sanity per type. A zip starts with the "PK" local-file
    // signature; a single-file agent definition (.md / .yml) must be UTF-8
    // text. The real fences (zip-slip, per-entry caps, content scanning) run
    // inside the install pipeline.
    let ext = crate::expert_admin::upload_extension(&crate::expert_admin::sanitize_upload_name(
        &client_name,
    ))
    .unwrap_or("zip");
    let looks_right = if ext == "zip" {
        data.len() >= 4 && data.starts_with(b"PK")
    } else {
        std::str::from_utf8(&data).is_ok()
    };
    if !looks_right {
        let (msg, code) = if ext == "zip" {
            ("不是有效的 .zip 檔", "upload.not_zip")
        } else {
            ("檔案不是 UTF-8 文字檔", "upload.not_text")
        };
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg, "code": code })),
        )
            .into_response();
    }

    let dest = crate::expert_admin::staged_upload_path(&state.home_dir, &client_name);
    let dir = crate::expert_admin::upload_dir(&state.home_dir);
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("建立暫存目錄失敗: {e}"), "code": "upload.write_failed" })),
        )
            .into_response();
    }
    // Opportunistic cleanup: drop staged uploads older than 24 h.
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            if let Ok(meta) = entry.metadata().await
                && let Ok(modified) = meta.modified()
                && modified
                    .elapsed()
                    .map(|d| d.as_secs() > 86_400)
                    .unwrap_or(false)
            {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }
    }
    if let Err(e) = tokio::fs::write(&dest, &data).await {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("寫入上傳檔失敗: {e}"), "code": "upload.write_failed" })),
        )
            .into_response();
    }

    Json(serde_json::json!({ "path": dest.to_string_lossy() })).into_response()
}

/// POST /api/device/backup-upload — stage an uploaded `.tar.gz` device
/// backup for `device.backup_restore` (WP-G1 device migration / "汰機搬家").
///
/// Multipart body with a `file` part, ≤`MAX_BACKUP_UPLOAD_BYTES`. Admin +
/// appliance gated. The upload is staged under
/// `crate::backup_restore::upload_dir` (client filename contributes only a
/// sanitized basename — no traversal) and the resulting server-local path is
/// returned for the follow-up `device.backup_restore` RPC, which runs the
/// real safety gate (magic check, per-entry/cumulative size caps, path
/// traversal / symlink rejection — `crate::backup_restore`) on it. This
/// endpoint itself only does a cheap magic-byte sanity check, same division
/// of labor as `handle_expert_upload` / `experts.install`.
async fn handle_device_backup_upload(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> axum::response::Response {
    if let Err(resp) = authorize_device_admin(&state, &headers, None) {
        return resp;
    }

    let mut data: Option<Vec<u8>> = None;
    let mut client_name = "backup.tar.gz".to_string();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("malformed multipart: {e}") })),
                )
                    .into_response();
            }
        };
        if field.name().unwrap_or("") == "file" {
            if let Some(fname) = field.file_name()
                && !fname.is_empty()
            {
                client_name = fname.to_string();
            }
            match field.bytes().await {
                Ok(bytes) => {
                    if bytes.len() > crate::backup_restore::MAX_BACKUP_UPLOAD_BYTES {
                        return (
                            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                            Json(serde_json::json!({ "error": "備份檔超過上傳上限" })),
                        )
                            .into_response();
                    }
                    data = Some(bytes.to_vec());
                }
                Err(e) => {
                    return (
                        axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                        Json(serde_json::json!({
                            "error": format!("讀取上傳內容失敗（檔案過大或連線中斷）: {e}")
                        })),
                    )
                        .into_response();
                }
            }
        }
    }

    let Some(data) = data else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "missing 'file' field" })),
        )
            .into_response();
    };
    // Light sanity: a gzip stream starts with the 1f 8b magic. The real
    // fence (tar-entry traversal / symlink / size caps) runs inside
    // `device.backup_restore`.
    if data.len() < 2 || data[0] != 0x1f || data[1] != 0x8b {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "不是有效的 .tar.gz 備份檔" })),
        )
            .into_response();
    }

    let dest = crate::backup_restore::staged_upload_path(&state.home_dir, &client_name);
    let dir = crate::backup_restore::upload_dir(&state.home_dir);
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("建立暫存目錄失敗: {e}") })),
        )
            .into_response();
    }
    // Opportunistic cleanup: drop staged uploads older than 24 h (mirrors
    // `handle_expert_upload`).
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            if let Ok(meta) = entry.metadata().await
                && let Ok(modified) = meta.modified()
                && modified
                    .elapsed()
                    .map(|d| d.as_secs() > 86_400)
                    .unwrap_or(false)
            {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }
    }
    if let Err(e) = tokio::fs::write(&dest, &data).await {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("寫入上傳檔失敗: {e}") })),
        )
            .into_response();
    }

    Json(serde_json::json!({ "path": dest.to_string_lossy() })).into_response()
}

#[derive(serde::Deserialize)]
struct DeviceBackupDownloadQuery {
    name: String,
    /// Optional JWT for browser download links that cannot set an
    /// `Authorization` header.
    token: Option<String>,
}

/// GET /api/device/backups/download — stream one scheduled backup file from
/// `crate::backup_schedule::backups_dir` (never `attachments/` — see that
/// module's doc comment for why the two stay separate). Admin + appliance
/// gated, same path-safety discipline as `handle_files_download`.
async fn handle_device_backup_download(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<DeviceBackupDownloadQuery>,
) -> axum::response::Response {
    if let Err(resp) = authorize_device_admin(&state, &headers, q.token.as_deref()) {
        return resp;
    }

    let dir = crate::backup_schedule::backups_dir(&state.home_dir);
    let path = match crate::files_api::resolve_download(&dir, &q.name) {
        Ok(p) => p,
        Err(crate::files_api::ResolveError::BadRequest) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid file name" })),
            )
                .into_response();
        }
        Err(crate::files_api::ResolveError::Denied) => {
            return (
                axum::http::StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "access denied" })),
            )
                .into_response();
        }
        Err(crate::files_api::ResolveError::NotFound) => {
            return (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "file not found" })),
            )
                .into_response();
        }
    };

    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => {
            return (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "file not found" })),
            )
                .into_response();
        }
    };

    let stream = tokio_util::io::ReaderStream::new(file);
    let body = axum::body::Body::from_stream(stream);
    let mut resp = axum::response::Response::new(body);
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/gzip"),
    );
    let cd = format!(
        "attachment; filename*=UTF-8''{}",
        crate::files_api::encode_filename_star(&q.name)
    );
    resp.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_str(&cd)
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static("attachment")),
    );
    resp
}

/// POST /api/stt — transcribe an uploaded audio clip to text.
///
/// Multipart body with an `audio` (or `file`) part (webm/ogg/wav, ≤10 MiB) plus
/// an optional `language` text part. Returns `{ "text": "..." }`.
///
/// **Fail-closed**: when STT is unconfigured (`config.toml [voice] stt_provider`
/// unset) this returns HTTP 501 with a friendly zh-TW message — never a guessed
/// or fabricated transcript.
async fn handle_stt(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> axum::response::Response {
    if let Err(resp) = member_http_caller(&state, &headers, Some(("http.voice.stt", true))).await {
        return resp;
    }

    // Resolve the configured provider first — fail closed before touching the body.
    let provider = match crate::stt::build_provider_from_config(&state.home_dir).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            return (
                axum::http::StatusCode::NOT_IMPLEMENTED,
                Json(serde_json::json!({
                    "error": "尚未設定語音轉文字（STT）。請至「設定 → 語音」選擇 STT 供應商並填入必要欄位後再試。"
                })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("STT 設定錯誤：{e}") })),
            )
                .into_response();
        }
    };

    // Pull the audio + optional language out of the multipart form.
    let mut audio: Option<Vec<u8>> = None;
    let mut filename = "audio.webm".to_string();
    let mut language: Option<String> = None;

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("malformed multipart: {e}") })),
                )
                    .into_response();
            }
        };
        match field.name().unwrap_or("") {
            "audio" | "file" => {
                if let Some(fname) = field.file_name() {
                    if !fname.is_empty() {
                        filename = fname.to_string();
                    }
                }
                match field.bytes().await {
                    Ok(data) => {
                        if let Err(msg) =
                            crate::stt::check_audio_size(data.len(), STT_MAX_UPLOAD_BYTES)
                        {
                            return (
                                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                                Json(serde_json::json!({ "error": msg })),
                            )
                                .into_response();
                        }
                        audio = Some(data.to_vec());
                    }
                    Err(e) => {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({ "error": format!("failed to read audio: {e}") })),
                        )
                            .into_response();
                    }
                }
            }
            "language" => {
                language = field.text().await.ok().filter(|s| !s.is_empty());
            }
            _ => {}
        }
    }

    let audio = match audio {
        Some(a) => a,
        None => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "missing 'audio' field" })),
            )
                .into_response();
        }
    };

    match provider
        .transcribe(&audio, &filename, language.as_deref())
        .await
    {
        Ok(text) => Json(serde_json::json!({ "text": text })).into_response(),
        Err(e) => (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": format!("轉錄失敗：{e}") })),
        )
            .into_response(),
    }
}

/// Bounded sliding windows: at most 10,000 users and 30 timestamps per user.
#[derive(Default)]
struct TtsRateLimiter {
    users: HashMap<String, std::collections::VecDeque<Instant>>,
}

impl TtsRateLimiter {
    fn take(&mut self, user_id: &str, now: Instant) -> bool {
        let window = std::time::Duration::from_secs(60);
        self.users.retain(|_, requests| {
            while requests.front().is_some_and(|at| now.duration_since(*at) >= window) {
                requests.pop_front();
            }
            !requests.is_empty()
        });
        if self.users.len() >= 10_000 && !self.users.contains_key(user_id) { return false; }
        let requests = self.users.entry(user_id.to_string()).or_default();
        if requests.len() >= 30 { return false; }
        requests.push_back(now);
        true
    }
}

static TTS_RATE_LIMITER: std::sync::LazyLock<Mutex<TtsRateLimiter>> =
    std::sync::LazyLock::new(|| Mutex::new(TtsRateLimiter::default()));
static TTS_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

fn check_tts_rate_limit(user_id: &str) -> bool {
    TTS_RATE_LIMITER.lock().map(|mut limiter| limiter.take(user_id, Instant::now())).unwrap_or(false)
}

fn tts_busy_response() -> axum::response::Response {
    (
        axum::http::StatusCode::TOO_MANY_REQUESTS,
        [(axum::http::header::RETRY_AFTER, "60")],
        Json(serde_json::json!({ "error": "語音合成請求過多，請稍後再試。" })),
    ).into_response()
}

#[derive(serde::Deserialize)]
struct TtsRequestBody {
    text: String,
    #[serde(default)]
    voice: String,
}

/// POST /api/tts — synthesize speech for `text`, returning audio bytes.
///
/// Reuses `tts.rs` (Kokoro / Azure / MiniMax / OpenAI / Piper). The provider strategy
/// follows `inference.toml [voice] tts_provider`. When TTS is explicitly
/// disabled (or no provider is available) this returns HTTP 501 so the client
/// can quietly turn its play toggle off.
async fn handle_tts(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<TtsRequestBody>,
) -> axum::response::Response {
    use crate::tts::{TtsProvider, TtsRouter};

    let caller = match member_http_caller(&state, &headers, Some(("http.voice.tts", true))).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if !check_tts_rate_limit(&caller.user_id) { return tts_busy_response(); }

    let text = req.text.trim();
    if text.is_empty() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "missing 'text'" })),
        )
            .into_response();
    }

    if req.text.chars().count() > crate::tts::MAX_TTS_TEXT_CHARS {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "TTS text exceeds the 5000 characters limit" })),
        ).into_response();
    }
    let _slot = match tokio::time::timeout(std::time::Duration::from_secs(10), TTS_SLOTS.acquire()).await {
        Ok(Ok(slot)) => slot,
        _ => return tts_busy_response(),
    };

    let router = TtsRouter::for_home(&state.home_dir);
    if !router.is_available() {
        return (
            axum::http::StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "error": "尚未啟用語音朗讀（TTS）。請至「設定 → 語音」選擇語音供應商後再試。"
            })),
        ).into_response();
    }
    let voice = req.voice.trim();
    let text = crate::markdown_render::to_line_plain(text);
    match router.synthesize(&text, voice).await {
        Ok(audio) if !audio.is_empty() => {
            // Sniff the container so the browser <audio> element decodes it.
            let ct = if audio.starts_with(b"RIFF") {
                "audio/wav"
            } else if audio.starts_with(b"OggS") {
                "audio/ogg"
            } else {
                "audio/mpeg"
            };
            let mut resp = axum::response::Response::new(axum::body::Body::from(audio));
            resp.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static(ct),
            );
            resp
        }
        Ok(_) => (
            axum::http::StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "error": "尚未啟用語音朗讀（TTS）。請至「設定 → 語音」選擇語音供應商後再試。"
            })),
        )
            .into_response(),
        Err(e) => (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": format!("語音合成失敗：{e}") })),
        )
            .into_response(),
    }
}

/// Authenticate + require an Admin role. Returns `Ok(())` or an
/// `into_response()`-ready 401/403.
fn require_admin_bearer(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<(), axum::response::Response> {
    let token = extract_bearer_token(headers).ok_or_else(|| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing Authorization header" })),
        )
            .into_response()
    })?;
    let ctx = authenticate_jwt(state, token).map_err(|_| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid or expired token" })),
        )
            .into_response()
    })?;
    require_password_changed(&ctx)?;
    if !ctx.is_admin() {
        return Err((
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "admin role required" })),
        )
            .into_response());
    }
    Ok(())
}

/// GET /api/voice/config — read the `[voice]` STT settings from `config.toml`.
///
/// The API key is never returned; instead `stt_api_key_set` reports whether one
/// is stored. This is the source of truth for the STT provider chain that the
/// dashboard Voice tab edits (the general TTS/ASR voice preferences continue to
/// live in `inference.toml [voice]` via `system.update_config`).
async fn handle_voice_config_get(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    if let Err(resp) = require_bearer(&state, &headers) {
        return resp;
    }
    let table: toml::Table = tokio::fs::read_to_string(state.home_dir.join("config.toml"))
        .await
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or_default();
    let voice = table
        .get("voice")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    let s = |k: &str| {
        voice
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let key_set = voice
        .get("stt_api_key_enc")
        .and_then(|v| v.as_str())
        .map(|v| !v.is_empty())
        .unwrap_or(false)
        || voice
            .get("stt_api_key")
            .and_then(|v| v.as_str())
            .map(|v| !v.is_empty())
            .unwrap_or(false);
    Json(serde_json::json!({
        "stt_provider": s("stt_provider"),
        "stt_base_url": s("stt_base_url"),
        "stt_model": s("stt_model"),
        "stt_command": s("stt_command"),
        "stt_api_key_set": key_set,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct VoiceConfigBody {
    #[serde(default)]
    stt_provider: String,
    #[serde(default)]
    stt_base_url: String,
    #[serde(default)]
    stt_model: String,
    #[serde(default)]
    stt_command: String,
    /// Omitted / empty → leave the stored key untouched. A literal empty-clear
    /// is done by sending the sentinel `"__CLEAR__"`.
    stt_api_key: Option<String>,
}

/// POST /api/voice/config — write the `[voice]` STT settings to `config.toml`
/// (admin only). The API key is encrypted at rest (AES-256-GCM →
/// `stt_api_key_enc`), matching every other gateway secret.
async fn handle_voice_config_set(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<VoiceConfigBody>,
) -> axum::response::Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }

    // Validate provider (fail-closed on typos).
    let provider = body.stt_provider.trim();
    if !provider.is_empty() && crate::stt::parse_provider_kind(provider).is_none() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("未知的 stt_provider '{provider}'（可用：openai_compat / command）")
            })),
        )
            .into_response();
    }

    let config_path = state.home_dir.join("config.toml");
    // v1.68: never rewrite an unparsable config.toml (it would be replaced
    // by just the [voice] keys).
    let original_text = tokio::fs::read_to_string(&config_path)
        .await
        .unwrap_or_default();
    let mut table: toml::Table = match original_text.parse() {
        Ok(t) => t,
        Err(_) => {
            return (
                axum::http::StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "config.toml is not valid TOML — refusing to overwrite it" })),
            )
                .into_response();
        }
    };
    let stt_command_before = table
        .get("voice")
        .and_then(|v| v.get("stt_command"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // v1.68: the stored STT key only follows the endpoint it was entered for.
    {
        let stored = table.get("voice").and_then(|v| v.as_table());
        let new_url = body.stt_base_url.trim();
        let url_changed = !new_url.is_empty()
            && stored
                .and_then(|v| v.get("stt_base_url"))
                .and_then(|v| v.as_str())
                != Some(new_url);
        let has_key = stored
            .is_some_and(|v| v.contains_key("stt_api_key_enc") || v.contains_key("stt_api_key"));
        let key_kept = matches!(body.stt_api_key.as_deref(), None | Some(""));
        if url_changed && has_key && key_kept {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "stt_base_url changed — re-enter stt_api_key for the new endpoint (or clear it)" })),
            )
                .into_response();
        }
    }

    let voice = table
        .entry("voice".to_string())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let voice = match voice.as_table_mut() {
        Some(v) => v,
        None => {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "config.toml [voice] is not a table" })),
            )
                .into_response();
        }
    };

    voice.insert(
        "stt_provider".into(),
        toml::Value::String(provider.to_string()),
    );
    voice.insert(
        "stt_base_url".into(),
        toml::Value::String(body.stt_base_url.trim().to_string()),
    );
    voice.insert(
        "stt_model".into(),
        toml::Value::String(body.stt_model.trim().to_string()),
    );
    voice.insert(
        "stt_command".into(),
        toml::Value::String(body.stt_command.trim().to_string()),
    );

    // API key: encrypt at rest. Empty/absent → keep existing; "__CLEAR__" → wipe.
    match body.stt_api_key.as_deref() {
        None | Some("") => { /* leave stored key untouched */ }
        Some("__CLEAR__") => {
            voice.remove("stt_api_key");
            voice.remove("stt_api_key_enc");
        }
        Some(k) => {
            voice.remove("stt_api_key");
            match crate::config_crypto::encrypt_value(k, &state.home_dir) {
                Some(enc) => {
                    voice.insert("stt_api_key_enc".into(), toml::Value::String(enc));
                }
                None => {
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({ "error": "failed to encrypt stt_api_key" })),
                    )
                        .into_response();
                }
            }
        }
    }

    // Locked, format-preserving commit (temp + rename), refused when another
    // writer changed the file since it was read — same path as the
    // dashboard config RPCs.
    let original_hash = crate::handlers::config_commit::content_hash(&original_text);
    if let Err(e) =
        crate::handlers::config_commit::commit_table_locked(&config_path, original_hash, &table)
            .await
    {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("write config.toml: {e}") })),
        )
            .into_response();
    }

    // v1.68: `stt_command` names a program the gateway runs — audit changes.
    let stt_command_after = body.stt_command.trim();
    if stt_command_after != stt_command_before {
        crate::security_autopilot::audit_and_emit(
            &state.home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "config_protected_key_changed",
                "admin",
                duduclaw_security::audit::Severity::Warning,
                serde_json::json!({
                    "key": "voice.stt_command",
                    "before": stt_command_before,
                    "after": stt_command_after,
                    "source": "/api/voice/config",
                }),
            ),
        );
    }

    Json(serde_json::json!({ "success": true })).into_response()
}

// ── WebSocket Handlers ───────────────────────────────────────

/// Axum handler that upgrades HTTP to WebSocket.
async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> impl IntoResponse {
    // Rate limit: max 30 WS connections per minute per IP.
    if !check_ws_rate_limit(addr.ip()) {
        warn!(ip = %addr.ip(), "WebSocket connection rejected: rate limit exceeded");
        return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
    }

    // Validate Origin header to prevent cross-site WebSocket hijacking.
    // Non-browser clients (curl, SDK) don't send Origin, so absent is OK.
    // HS3 fix: exact host match — `starts_with` accepted `localhost.evil.com`.
    if !origin_is_allowed(&headers) {
        let origin = headers
            .get("origin")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        warn!(origin, "WebSocket connection rejected: invalid origin");
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(1024 * 1024) // 1MB max WebSocket message
        .on_upgrade(move |socket| handle_socket(socket, state, addr))
}

/// May a credential-less `connect` frame be admitted as a **restricted
/// pre-auth session** — the appliance lock screen asking for the one thing it
/// is allowed to do before anyone logs in (`power_local`'s module header
/// explains why a login-free power control belongs on a lock screen)?
///
/// Pure, so the whole matrix is unit-testable without an `AppState`, a socket
/// or the process-global `DUDUCLAW_APPLIANCE` env var — same rationale as
/// [`jwt_account_gate`] and `local_session::evaluate`.
///
/// Every condition is a fence, and every fence fails closed:
/// * `has_credential` — a frame that DID present a jwt/token must
///   authenticate or be refused; it never silently degrades to a restricted
///   session (that would turn an expired token into a quiet downgrade).
/// * A `pre_auth: true` marker in the `connect` params is accepted but not
///   required: it only ever disambiguated the removed Ed25519
///   challenge-response flow (whose `connect` frame was also credential-less),
///   and with that flow gone there is nothing left to disambiguate.
/// * `is_appliance` / `peer_is_loopback` — the same two fences the RPC itself
///   re-checks (`power_local::evaluate`). Checking them here as well means an
///   off-appliance or off-box caller never even gets a session object, and
///   the RPC-level check is defence in depth, not the only guard.
fn pre_auth_handshake_allowed(
    has_credential: bool,
    is_appliance: bool,
    peer_is_loopback: bool,
) -> bool {
    !has_credential && is_appliance && peer_is_loopback
}

/// The `UserContext` a restricted pre-auth (lock-screen) connection carries.
///
/// Deliberately NOT `UserContext::admin_fallback()`: the dispatch-top
/// allowlist (`handlers.rs`) is what actually restricts such a connection, and
/// if that allowlist ever had a hole the blast radius must be "the lowest role
/// in the system, bound to no agent", not "full admin". `user_id`/`email` name
/// the surface honestly rather than impersonating a real account, so audit
/// rows never claim a person did this.
fn pre_auth_context() -> UserContext {
    UserContext {
        origin: duduclaw_auth::acl::ContextOrigin::Other,
        member_key_id: None,
        credential_epoch: 0,
        user_id: "lockscreen".to_string(),
        email: "lockscreen@local".to_string(),
        role: duduclaw_auth::UserRole::Employee,
        agent_access: HashMap::new(),
        must_change_password: false,
        team_access: Default::default(),
        acl_generation: 0,
    }
}

/// Process a single WebSocket connection.
///
/// `peer` is the connection's real TCP address, forwarded from
/// [`ws_handler`]'s `ConnectInfo` — the ONLY source of "did this come from the
/// machine itself" used anywhere downstream. A request header is never
/// consulted for that question: headers are caller-controlled, which is
/// exactly how a "localhost only" check gets bypassed.
async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>, peer: SocketAddr) {
    info!("New WebSocket connection established");

    // Set only by the credential-less lock-screen branch below; every other
    // authentication path leaves it false, so `RpcConnInfo::pre_auth` (and
    // with it the dispatch-top allowlist) is opt-in, never a fallback.
    let mut pre_auth = false;
    let mut legacy_admin_authenticated = false;
    let mut dashboard_session: Option<(String, String)> = None;
    let mut dashboard_session_iat: Option<u64> = None;
    let mut access_expires: Option<u64> = None;

    // --- Authentication gate ---
    // Resolve a UserContext from the first "connect" message.
    // Supports 3 modes:
    //   1. JWT token: { "method": "connect", "params": { "jwt": "..." } }
    //   2. Legacy token: { "method": "connect", "params": { "token": "..." } }
    //   3. Appliance lock screen: credential-less, loopback, restricted
    //   4. No auth configured: admin fallback

    let mut user_ctx: UserContext = if state.auth.is_auth_required() || has_users(&state.user_db) {
        // Timeout auth handshake to prevent Slowloris-style resource exhaustion (BE-C4)
        let auth_timeout = std::time::Duration::from_secs(10);
        let result = match tokio::time::timeout(auth_timeout, socket.recv()).await {
            Err(_) => {
                warn!("WebSocket auth timeout — closing connection");
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
            Ok(recv_result) => match recv_result {
                Some(Ok(Message::Text(text))) => {
                    // A frame that does not deserialize is a *protocol* problem,
                    // not a credential one. Both used to end at the same
                    // "auth failed" log, which sent a client-protocol bug
                    // (JSON-RPC 2.0 frames instead of `WsFrame`) on a long
                    // detour through credential debugging. Name it here.
                    if serde_json::from_str::<WsFrame>(&text).is_err() {
                        warn!(
                            "WebSocket handshake frame is not a valid WsFrame \
                             (expected {{\"type\":\"req\",\"method\":\"connect\",…}}) \
                             — this is a client protocol error, not bad credentials"
                        );
                    }
                    match serde_json::from_str::<WsFrame>(&text) {
                        Ok(WsFrame::Request { id, method, params }) if method == "connect" => {
                            // Credentials are read once, trimmed, and blanks
                            // treated as absent — `{"jwt": ""}` is a caller
                            // that presented nothing, not a caller presenting
                            // an empty token, and the two must not take
                            // different branches.
                            let jwt_param = params
                                .get("jwt")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let token_param = params
                                .get("token")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let member_param = params.get("member_key").and_then(|v| v.as_str());
                            let pre_auth_ok = pre_auth_handshake_allowed(
                                jwt_param.is_some() || token_param.is_some() || params.get("member_key").is_some(),
                                duduclaw_core::is_appliance(),
                                crate::power_local::ip_is_loopback(peer.ip()),
                            );

                            // ── JWT authentication (new) ─────────────────────
                            if params.get("member_key").is_some() {
                                let result = if jwt_param.is_some() || token_param.is_some() {
                                    Err("present exactly one credential".to_owned())
                                } else {
                                    member_param.ok_or_else(|| "member key invalid".to_owned())
                                        .and_then(|raw| crate::member_keys::authenticate(&state.home_dir, &state.user_db, raw))
                                };
                                match result {
                                    Ok(ctx) => {
                                        let frame = WsFrame::ok_response(&id, serde_json::json!({
                                            "status": "authenticated", "boot_id": crate::live_events::boot_id(),
                                            "user": {"id": ctx.user_id, "email": ctx.email, "role": ctx.role.to_string()},
                                            "must_change_password": false,
                                        }));
                                        let _ = socket.send(Message::Text(serde_json::to_string(&frame).unwrap_or_default().into())).await;
                                        Ok(ctx)
                                    }
                                    Err(_) => {
                                        let frame = WsFrame::error_response(&id, "member key authentication failed");
                                        let _ = socket.send(Message::Text(serde_json::to_string(&frame).unwrap_or_default().into())).await;
                                        Err(())
                                    }
                                }
                            } else if let Some(jwt_str) = jwt_param {
                                match authenticate_jwt(&state, jwt_str) {
                                    Ok(mut ctx) => {
                                        ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
                                        // Session provenance comes only from this
                                        // verified JWT, never connect parameters.
                                        access_expires = Some(0);
                                        dashboard_session = state
                                            .jwt_config
                                            .verify_access_token(jwt_str)
                                            .ok()
                                            .and_then(|claims| {
                                                access_expires = Some(claims.exp);
                                                dashboard_session_iat = Some(claims.iat);
                                                claims.jti.map(|jti| (claims.sub, jti))
                                            });
                                        // `must_change_password` is surfaced here so a
                                        // future frontend can route straight to a
                                        // change-password screen on the handshake
                                        // response itself, instead of waiting to
                                        // discover the restriction from the first
                                        // rejected RPC (handlers.rs::is_password_change_allowlisted).
                                        let ok = WsFrame::ok_response(
                                            &id,
                                            serde_json::json!({
                                                "status": "authenticated",
                                                "boot_id": crate::live_events::boot_id(),
                                                "user": {
                                                    "id": ctx.user_id,
                                                    "email": ctx.email,
                                                    "role": ctx.role.to_string(),
                                                },
                                                "must_change_password": ctx.must_change_password,
                                            }),
                                        );
                                        let _ = socket
                                            .send(Message::Text(
                                                serde_json::to_string(&ok)
                                                    .unwrap_or_default()
                                                    .into(),
                                            ))
                                            .await;
                                        Ok(ctx)
                                    }
                                    Err(e) => {
                                        let err = WsFrame::error_response(
                                            &id,
                                            &format!("JWT authentication failed: {e}"),
                                        );
                                        let _ = socket
                                            .send(Message::Text(
                                                serde_json::to_string(&err)
                                                    .unwrap_or_default()
                                                    .into(),
                                            ))
                                            .await;
                                        Err(())
                                    }
                                }
                            }
                            // ── Restricted pre-auth (appliance lock screen) ─────
                            // Ordered AFTER the JWT branch (a presented
                            // credential always authenticates or fails) and
                            // BEFORE the legacy token, guarded by
                            // `pre_auth_handshake_allowed` so it can only ever
                            // win for a credential-less caller sitting at an
                            // appliance. The session it grants is restricted at
                            // the RPC dispatch chokepoint
                            // (`handlers.rs`'s pre-auth allowlist) to exactly
                            // `power_local::PRE_AUTH_ALLOWED_METHOD` — the same
                            // "handshake succeeds, dispatch-top allowlist
                            // restricts" shape the bootstrap-admin deadlock fix
                            // established for `users.change_password`.
                            else if pre_auth_ok {
                                pre_auth = true;
                                let ok = WsFrame::ok_response(
                                    &id,
                                    serde_json::json!({ "status": "pre_auth", "boot_id": crate::live_events::boot_id() }),
                                );
                                let _ = socket
                                    .send(Message::Text(
                                        serde_json::to_string(&ok).unwrap_or_default().into(),
                                    ))
                                    .await;
                                info!(peer = %peer.ip(), "lock-screen pre-auth WebSocket session granted");
                                Ok(pre_auth_context())
                            }
                            // ── Legacy token authentication ────────────────────
                            else if !server_mfa::legacy_token_allowed(&state).await {
                                let err = WsFrame::error_response(&id, "已要求雙因素驗證；請使用帳號與雙因素驗證登入，不能使用舊版共用 token。");
                                let _ = socket.send(Message::Text(serde_json::to_string(&err).unwrap_or_default().into())).await;
                                Err(())
                            }
                            else if state.auth.is_auth_required() {
                                let token =
                                    params.get("token").and_then(|v| v.as_str()).unwrap_or("");
                                match state.auth.validate(token) {
                                    Ok(()) => {
                                        legacy_admin_authenticated = true;
                                        let ok = WsFrame::ok_response(
                                            &id,
                                            serde_json::json!({"status": "authenticated", "boot_id": crate::live_events::boot_id()}),
                                        );
                                        let _ = socket
                                            .send(Message::Text(
                                                serde_json::to_string(&ok)
                                                    .unwrap_or_default()
                                                    .into(),
                                            ))
                                            .await;
                                        // Legacy token users get admin context (backward compat)
                                        Ok(UserContext::admin_fallback())
                                    }
                                    Err(_) => {
                                        let err =
                                            WsFrame::error_response(&id, "authentication failed");
                                        let _ = socket
                                            .send(Message::Text(
                                                serde_json::to_string(&err)
                                                    .unwrap_or_default()
                                                    .into(),
                                            ))
                                            .await;
                                        Err(())
                                    }
                                }
                            }
                            // ── User DB exists but no legacy auth — require JWT ──
                            else {
                                let err = WsFrame::error_response(
                                    &id,
                                    "authentication required — provide jwt parameter",
                                );
                                let _ = socket
                                    .send(Message::Text(
                                        serde_json::to_string(&err).unwrap_or_default().into(),
                                    ))
                                    .await;
                                Err(())
                            }
                        }
                        _ => {
                            let err = WsFrame::error_response("", "expected connect message");
                            let _ = socket
                                .send(Message::Text(
                                    serde_json::to_string(&err).unwrap_or_default().into(),
                                ))
                                .await;
                            Err(())
                        }
                    }
                }
                _ => Err(()),
            }, // match recv_result
        }; // match tokio::time::timeout

        match result {
            Ok(ctx) => ctx,
            Err(()) => {
                warn!("WebSocket auth failed – closing connection");
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
        }
    } else {
        // No auth required and no users in DB — admin fallback (local-only dashboard)
        UserContext::admin_fallback()
    };

    info!(user = %user_ctx.email, role = %user_ctx.role, pre_auth, "WebSocket authenticated");

    // Transport facts for this connection, resolved once and carried on every
    // RPC it makes: the real TCP peer (the sole basis for "is this caller
    // sitting at the machine") and whether the handshake was credential-less.
    let mut conn_info = crate::power_local::RpcConnInfo::from_ws(peer, pre_auth);
    if legacy_admin_authenticated {
        conn_info = conn_info.with_legacy_admin_authenticated();
    }

    // Split the socket so we can drive sending and receiving concurrently.
    let (mut sink, mut stream) = socket.split();
    let mut log_rx = state.tx.subscribe();
    // Clone before OnceCell::get_or_init. The init future must not borrow
    // AppState while the cell itself is borrowed, and the snapshot task is
    // shared by every connection on this process.
    let raw_events = state.event_tx.clone();
    let prepare_home = state.home_dir.clone();
    let prepared_tx = state.prepared_events.get_or_init(|| async move {
        let mut raw = raw_events.subscribe();
        let (prepared_tx, _) = broadcast::channel(1024);
        let output = prepared_tx.clone();
        let home = prepare_home;
        tokio::spawn(async move {
            loop {
                let line = match raw.recv().await {
                    Ok(line) => line,
                    Err(broadcast::error::RecvError::Lagged(_)) =>
                        serde_json::to_string(&WsFrame::event("events_lost", serde_json::json!({}))).unwrap(),
                    Err(_) => break,
                };
                if let Some(frame) = crate::handlers::PreparedPush::prepare(home.clone(), line).await {
                    let _ = output.send(Arc::new(frame));
                }
            }
        });
        prepared_tx
    }).await;
    let mut prepared_rx = prepared_tx.subscribe();
    let (_thread_bus, mut thread_rx) = crate::member_thread::live::subscribe(&state.home_dir, &user_ctx.user_id);

    // Per-connection gate for broadcast events (task gate, employee binding,
    // admin-only kinds, lock screen); see `handlers/push_filter.rs`.
    let mut push_gate = crate::handlers::PushGate::new_with_legacy(
        &state.home_dir,
        &user_ctx,
        pre_auth,
        conn_info.legacy_admin_authenticated,
    );
    // Keep at most one authorization future, started only after selecting a
    // frame for delivery. Never queue already-authorized JSON: a slow socket
    // must not build a backlog retaining a revoked reader's authority.
    let mut event_gate = Some(push_gate.clone());
    let mut pending_push: Option<tokio::task::JoinHandle<(crate::handlers::PushGate, Option<String>)>> = None;
    let mut pending_source: Option<Arc<crate::handlers::PreparedPush>> = None;
    let mut logs_subscribed = false;
    let mut sequence = crate::live_events::EventSequence::default();
    let run_state = state.clone();
    // Both run authorizers snapshot the connection's current identity at
    // call time. A self-service MFA handover keeps the same user/slots.
    let (run_identity, run_ctx) = tokio::sync::watch::channel((0u64, user_ctx.clone()));
    let deliver_ctx = run_ctx.clone();
    let (run_subscriptions, queued_rx) = crate::live_events::RunSubscriptions::new_authorized(
        &state.home_dir, &user_ctx.user_id, Arc::new(move |step| {
            let state = run_state.clone();
            let (_, ctx) = run_ctx.borrow().clone();
            Box::pin(async move { state.handler.may_push_run_step(&step, &ctx).await })
        }),
    );
    // Authorize again off the select loop, into a one-slot channel. The arm
    // below only receives a step that already passed that check.
    let (ready_tx, mut run_rx) = tokio::sync::mpsc::channel(1);
    #[cfg(test)]
    let test_ready_tx = ready_tx.clone();
    {
        let subscriptions = run_subscriptions.clone();
        let deliver_state = state.clone();
        crate::live_events::spawn_forwarder(
                subscriptions,
                queued_rx,
                ready_tx,
                Arc::new(move |step| {
                    let state = deliver_state.clone();
                    let (revision, ctx) = deliver_ctx.borrow().clone();
                    Box::pin(async move { (revision, state.handler.may_push_run_step(&step, &ctx).await) })
                }),
            );
    }
    let mut run_commands = crate::live_events::RateWindow::default();
    let mut run_rate = crate::live_events::RateWindow::default();
    // Serialize subscription changes; other RPCs remain fully concurrent.
    let mut run_command_pending = false;
    let mut run_dropped_notice = false;

    // ── P4-3+: OS-native live event tail (opt-in, admin-gated) ────────────
    // A fresh `Receiver` scoped to THIS connection — dropping it (loop exit /
    // connection close, below) unsubscribes from the broadcast automatically,
    // so there is no separate cleanup path to forget. `None` only in the
    // narrow startup window before the gateway has called
    // `set_autopilot_event_tx`; the `os_ev` select arm below never resolves
    // in that case (see its `std::future::pending()` fallback), so it is safe
    // to leave permanently `None` for this connection's lifetime rather than
    // re-checking on every loop iteration.
    let mut os_rx = state
        .handler
        .autopilot_event_tx()
        .await
        .map(|tx| tx.subscribe());
    let mut os_events_subscribed = false;
    // Per-connection sliding-1s forwarding cap (os_events::rate_limit_tick) —
    // `conn_start` is an arbitrary zero point; only elapsed-ms deltas matter.
    let conn_start = std::time::Instant::now();
    let mut os_window_start_ms: u64 = 0;
    let mut os_window_count: u32 = 0;
    let mut os_dropped: u32 = 0;

    // Heartbeat: send ping every 30s, close if no pong in 60s
    let mut heartbeat_interval = tokio::time::interval(std::time::Duration::from_secs(30));
    let mut last_pong = std::time::Instant::now();

    // RPC responses funnel: requests are handled in spawned tasks (see the
    // Request arm below) and their responses come back through this channel.
    // Handling them inline used to stall the whole select loop — a long RPC
    // (experts.generate/install run minutes) stopped the heartbeat arm, the
    // 60s pong check then killed the connection MID-REQUEST (dashboard saw
    // "Connection closed") and every other RPC on the socket was head-of-line
    // blocked. The two Option<bool>s are the response-gated
    // os_events_subscribed and logs_subscribed updates (see the
    // os.events.subscribe authorization note below).
    let (rpc_tx, mut rpc_rx) = tokio::sync::mpsc::channel::<(
        WsFrame,
        Option<bool>,
        Option<bool>,
        Option<(bool, serde_json::Value)>,
        Option<Box<crate::handlers::receipt_audit_rpc::QueuedReceipt>>,
    )>(64);

    let mut recovery = crate::handlers::live_context::SocketRecovery::default();

    // Coalesce authorized output discarded during identity-store outages.
    // Only heartbeat checks consume SocketRecovery's three-tick window.
    let mut output_lost = false;
    #[cfg(test)]
    let _ = live_events_socket_tests::SOCKET_TEST_HOOKS.try_with(|hooks| {
        if let Some(tx) = hooks.ready.lock().unwrap().take() {
            let _ = tx.send(live_events_socket_tests::SocketProbe {
                steps: test_ready_tx.clone(),
                identity: run_identity.subscribe(),
                subscriptions: run_subscriptions.clone(),
                events: prepared_tx.clone(),
                push_pause: hooks.push_pause.clone(),
                handover_pause: hooks.handover_pause.clone(),
                receipt_pause: hooks.receipt_pause.clone(),
                unsubscribe_after_stage: hooks.unsubscribe_after_stage.clone(),
            });
        }
    });
    macro_rules! socket_output_gate {
        ($heartbeat:expr, $drops_output:expr) => {
            if !remembered_sessions::dashboard_socket_age_valid(dashboard_session.is_some(), conn_start.elapsed().as_secs()) {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
            if dashboard_session_iat.is_some() {
                let session = dashboard_session.as_ref().map(|(_, session)| session.as_str());
                if !state.user_db.remember_session_valid_for_token(session, &user_ctx.user_id, dashboard_session_iat, chrono::Utc::now().timestamp()).unwrap_or(false) {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
            let validity = server_mfa::socket_validity(
                &state, &user_ctx, access_expires, legacy_admin_authenticated, $heartbeat,
            ).await;
            let allowed = recovery.observe(validity, $heartbeat);
            #[cfg(test)]
            let _ = live_events_socket_tests::SOCKET_TEST_HOOKS.try_with(|hooks| {
                let _ = hooks.checked.send(($heartbeat, $drops_output, allowed));
            });
            if !allowed {
                if recovery.closed() {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
                output_lost |= $drops_output;
                // No ping is sent while paused. Do not let the ordinary
                // pong deadline cut short the identity recovery window.
                if $heartbeat { last_pong = std::time::Instant::now(); }
                continue;
            }
            if output_lost {
                let Some(text) = sequence.lost() else { break; };
                if sink.send(Message::Text(text.into())).await.is_err() { break; }
                output_lost = false;
            }
        };
    }
    loop {
        tokio::select! {
            // ── Heartbeat ping ─────────────────────────────
            _ = heartbeat_interval.tick() => {
                socket_output_gate!(true, false);
                if last_pong.elapsed().as_secs() > 60 {
                    warn!("Dashboard WebSocket heartbeat timeout");
                    break;
                }
                if sink.send(Message::Ping(vec![].into())).await.is_err() {
                    break;
                }
            }
            // ── Incoming WebSocket frames ───────────────────
            msg_opt = stream.next() => {
                let msg = match msg_opt {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => { warn!("WebSocket receive error: {e}"); break; }
                    None => break,
                };

                #[allow(clippy::collapsible_match)]
                match msg {
                    Message::Text(text) => {
                        socket_output_gate!(false, false);
                        let frame = match serde_json::from_str::<WsFrame>(&text) {
                            Ok(f) => f,
                            Err(e) => {
                                error!("Failed to parse WsFrame: {e}");
                                let err_resp = WsFrame::error_response("", "invalid frame");
                                let resp_text = serde_json::to_string(&err_resp).unwrap_or_default();
                                if sink.send(Message::Text(resp_text.into())).await.is_err() { break; }
                                continue;
                            }
                        };

                        match frame {
                            WsFrame::Request { id, method, params } => {
                                if server_mfa::is_session_handover(&method) {
                                    #[cfg(test)]
                                    if let Some((entered, release)) = live_events_socket_tests::SOCKET_TEST_HOOKS
                                        .try_with(|hooks| hooks.handover_pause.lock().unwrap().take()).ok().flatten()
                                    {
                                        let _ = entered.send(true);
                                        let _ = release.await;
                                        // Stage an actually completed authorization in
                                        // run_rx before committing the test handover.
                                        let ready = run_rx.recv().await.expect("test ready step");
                                        test_ready_tx.try_send(ready).expect("test ready slot");
                                        if let Some(selector) = live_events_socket_tests::SOCKET_TEST_HOOKS
                                            .try_with(|hooks| hooks.unsubscribe_after_stage.lock().unwrap().take())
                                            .ok().flatten() {
                                            run_subscriptions.update(selector, false).unwrap();
                                        }
                                    }
                                    // Keep commit -> rebind -> send in one socket turn. These
                                    // local MFA operations do not call external services. A
                                    // spawned response would let a heartbeat retire this
                                    // connection after commit but before it could rebind.
                                    let result = crate::google_personal::DASHBOARD_IAT.scope(dashboard_session_iat,
                                        crate::mfa::ACCESS_EXPIRY.scope(access_expires,
                                            crate::google_personal::DASHBOARD_SESSION.scope(
                                                dashboard_session.clone(),
                                                server_mfa::call_with_handover(&state, &method, params, &user_ctx, conn_info),
                                            ))).await;
                                    if let Some(handover) = result.handover {
                                        dashboard_session_iat = Some(handover.issued_at());
                                        handover.apply(&mut user_ctx, &mut dashboard_session, &mut access_expires);
                                        push_gate = crate::handlers::PushGate::new_with_legacy(
                                            &state.home_dir, &user_ctx, pre_auth, legacy_admin_authenticated,
                                        );
                                        let revision = run_identity.borrow().0.checked_add(1)
                                            .expect("connection identity revision exhausted");
                                        run_identity.send_replace((revision, user_ctx.clone()));
                                        // Never use an old task's result or restore its gate.
                                        // Re-authorize the source under the new identity;
                                        // handover alone neither loses output nor advances seq.
                                        if let Some(pending) = pending_push.take() {
                                            pending.abort();
                                            let frame = pending_source.as_ref().expect("pending push source").clone();
                                            let mut gate = push_gate.clone();
                                            pending_push = Some(tokio::spawn(async move {
                                                let result = gate.filter_prepared(frame).await;
                                                (gate, result)
                                            }));
                                        } else {
                                            event_gate = Some(push_gate.clone());
                                        }
                                    }
                                    // Force a fresh read: a pre-commit cache hit belongs to
                                    // the old epoch; another reset must still revoke us.
                                    let validity = server_mfa::socket_validity(
                                        &state, &user_ctx, access_expires, legacy_admin_authenticated, true,
                                    ).await;
                                    if !recovery.observe(validity, false) {
                                        if recovery.closed() {
                                            let _ = sink.send(Message::Close(None)).await;
                                            break;
                                        }
                                        continue;
                                    }
                                    let mut response = result.response;
                                    if let WsFrame::Response { id: ref mut response_id, .. } = response {
                                        *response_id = id;
                                    }
                                    let text = serde_json::to_string(&response).unwrap_or_default();
                                    if sink.send(Message::Text(text.into())).await.is_err() { break; }
                                    continue;
                                }
                                let is_run_command = matches!(method.as_str(), "runs.subscribe" | "runs.unsubscribe");
                                if is_run_command {
                                    if run_command_pending || !run_commands.command(conn_start.elapsed().as_millis() as u64) {
                                        let response = WsFrame::error_response(&id, "run subscription rate limited; retry later");
                                        let text = serde_json::to_string(&response).unwrap_or_default();
                                        if sink.send(Message::Text(text.into())).await.is_err() { break; }
                                        continue;
                                    }
                                    run_command_pending = true;
                                }
                                // Log subscription state is gated on the
                                // response below, like os.events (F5-D: the
                                // flag used to flip on the method name before
                                // `logs.subscribe` was authorized, so any
                                // signed-in account got the log tail).

                                // Handle the request in a spawned task — never
                                // inline. See the `rpc_tx` comment above: a
                                // minutes-long RPC awaited here starves the
                                // heartbeat and head-of-line-blocks the socket.
                                let task_state = state.clone();
                                let task_ctx = user_ctx.clone();
                                let task_tx = rpc_tx.clone();
                                let task_session = dashboard_session.clone();
                                tokio::spawn(async move {
                                    let call = crate::google_personal::DASHBOARD_IAT.scope(dashboard_session_iat,
                                        crate::mfa::ACCESS_EXPIRY.scope(access_expires, crate::google_personal::DASHBOARD_SESSION.scope(
                                            task_session,
                                            task_state.handler.handle_conn(&method, params, &task_ctx, conn_info),
                                        )));
                                    let (mut response, receipt) = if method == crate::handlers::receipt_audit_rpc::GET {
                                        crate::handlers::receipt_audit_rpc::queue_receipt(call).await
                                    } else {
                                        (call.await, None)
                                    };

                                    // P4-3+ OS live event tail: unlike `logs.subscribe` above
                                    // (which flips its flag on the method NAME alone, before
                                    // authorization runs), gate this flag on the ACTUAL response
                                    // outcome. os_file/os_frontmost events can carry filesystem
                                    // paths and window titles, so a denied (non-admin)
                                    // `os.events.subscribe` must never start the forwarding
                                    // tail. The flag itself lives in the select loop, so the
                                    // decision travels back beside the response.
                                    let os_update = match method.as_str() {
                                        "os.events.subscribe" => {
                                            matches!(&response, WsFrame::Response { ok: true, .. })
                                                .then_some(true)
                                        }
                                        "os.events.unsubscribe" => Some(false),
                                        _ => None,
                                    };
                                    let logs_update = match method.as_str() {
                                        "logs.subscribe" => {
                                            matches!(&response, WsFrame::Response { ok: true, .. })
                                                .then_some(true)
                                        }
                                        "logs.unsubscribe" => Some(false),
                                        _ => None,
                                    };

                                    if let WsFrame::Response { id: ref mut resp_id, .. } = response {
                                        *resp_id = id;
                                    }
                                    let run_update = is_run_command.then(|| {
                                        let selected = match &response {
                                            WsFrame::Response { ok: true, payload: Some(p), .. } => p.get("subscription").cloned().unwrap_or_default(),
                                            _ => serde_json::Value::Null,
                                        };
                                        (method == "runs.subscribe", selected)
                                    });
                                    let _ = task_tx.send((response, os_update, logs_update, run_update, receipt)).await;
                                });
                            }
                            other => { warn!("Received non-request frame: {:?}", other); }
                        }
                    }
                    Message::Close(_) => { info!("WebSocket connection closed by client"); break; }
                    Message::Ping(data) => {
                        socket_output_gate!(false, false);
                        if sink.send(Message::Pong(data)).await.is_err() { break; }
                    }
                    Message::Pong(_) => {
                        last_pong = std::time::Instant::now();
                    }
                    _ => {}
                }
            }

            // ── Completed RPC responses (handled in spawned tasks) ─
            // `rpc_tx` is held by this scope, so recv() can only yield None
            // after every in-flight task dropped its clone AND the local
            // sender was dropped — which never happens while this loop runs.
            Some((mut response, os_update, logs_update, run_update, receipt)) = rpc_rx.recv() => {
                if let Some((subscribe, selected)) = run_update {
                    run_command_pending = false;
                    if let Ok(selector) = crate::live_events::RunSelector::parse(&selected) {
                        if let Err(error) = run_subscriptions.update(selector, subscribe) {
                            let id = match &response { WsFrame::Response { id, .. } => id.clone(), _ => String::new() };
                            response = WsFrame::error_response(&id, error);
                        }
                    }
                }
                socket_output_gate!(false, false);
                if let Some(on) = logs_update {
                    logs_subscribed = on;
                }
                match os_update {
                    Some(true) => {
                        os_events_subscribed = true;
                        os_window_start_ms = 0;
                        os_window_count = 0;
                    }
                    Some(false) => { os_events_subscribed = false; }
                    None => {}
                }
                if let Some(receipt) = receipt {
                    #[cfg(test)]
                    if let Some((entered, release)) = live_events_socket_tests::SOCKET_TEST_HOOKS
                        .try_with(|hooks| hooks.receipt_pause.lock().unwrap().take()).ok().flatten()
                    {
                        let _ = entered.send(true);
                        let _ = release.await;
                    }
                    // SplitSink::start_send buffers a slot. This response
                    // must reach the underlying WebSocket under its own fence.
                    let Ok(socket) = sink.reunite(stream) else { break; };
                    let id = match response {
                        WsFrame::Response { id, .. } => id,
                        _ => String::new(),
                    };
                    let home = state.home_dir.clone();
                    let caller = user_ctx.clone();
                    let session = dashboard_session.clone();
                    let delivery = deliver_receipt_socket(socket, move |socket| {
                        use futures_util::Sink as _;
                        use std::pin::Pin;

                        receipt.submit_at_handoff(
                            &home, &caller, session.as_ref(), access_expires, &id,
                            |text| Pin::new(&mut *socket).start_send(Message::Text(text.into()))
                                .map_err(|_| ()),
                        )
                    }).await;
                    let Ok(socket) = delivery else { break; };
                    (sink, stream) = socket.split();
                    continue;
                }
                let resp_text = serde_json::to_string(&response).unwrap_or_default();
                if sink.send(Message::Text(resp_text.into())).await.is_err() { break; }
            }

            // Loss is signalled only after a successful authorization; saturated
            // admission keeps one silent marker until a later authorized step.
            _ = run_subscriptions.loss_notified() => {
                if run_subscriptions.take_lost() {
                    output_lost = true;
                    socket_output_gate!(false, false);
                }
            }

            // Owner-addressed thread invalidations never enter the dashboard broadcast.
            update = thread_rx.recv() => {
                let Ok(update) = update else { continue; };
                socket_output_gate!(false, false);
                if !state.handler.thread_update_visible(&user_ctx, &update).await { continue; }
                socket_output_gate!(false, true);
                let frame = WsFrame::event("thread.updated", serde_json::json!({"thread_id":update.thread_id}));
                let Some(text) = sequence.encode(frame) else { break; };
                if sink.send(Message::Text(text.into())).await.is_err() { break; }
            }

            // Dedicated per-connection step queue: no dashboard broadcast.
            // The step was authorized on the forwarder immediately before it
            // entered this one-slot channel. Reject results from an older
            // identity, including handovers during the authorization itself.
            Some(ready) = run_rx.recv() => {
                if !run_subscriptions.matches(&ready.step) { continue; }
                if ready.revision != run_identity.borrow().0 {
                    // This stale step passed authorization for this same reader;
                    // loss reveals nothing they could not see at that moment.
                    // Coalesce saturation and this discarded step into one notice.
                    let _ = run_subscriptions.take_lost();
                    output_lost = true;
                    socket_output_gate!(false, false);
                    continue;
                }
                let step = ready.step;
                output_lost |= run_subscriptions.take_lost();
                socket_output_gate!(false, true);
                if !run_rate.take(conn_start.elapsed().as_millis() as u64, crate::live_events::RUN_STEPS_PER_SEC) {
                    // Emit one reconciliation signal per capped window.
                    if run_dropped_notice { continue; }
                    run_dropped_notice = true;
                    let Some(text) = sequence.lost() else { break; };
                    if sink.send(Message::Text(text.into())).await.is_err() { break; }
                    continue;
                }
                run_dropped_notice = false;
                let Some(text) = sequence.encode(step.frame()) else { break; };
                if sink.send(Message::Text(text.into())).await.is_err() { break; }
            }

            // ── Outbound log broadcast (only when subscribed) ─
            log_line = log_rx.recv(), if logs_subscribed => {
                match log_line {
                    // The log tail is Manager+; a downgraded or suspended
                    // account stops receiving it within the push cache window.
                    Ok(_) if !push_gate.allows_log_tail() => {
                        socket_output_gate!(false, false);
                    }
                    Ok(line) => {
                        socket_output_gate!(false, true);
                        // Send as WsFrame::Event so the frontend can parse it uniformly
                        let data = serde_json::from_str::<serde_json::Value>(&line)
                            .unwrap_or(serde_json::Value::String(line));
                        let push = WsFrame::Event {
                            event: "logs.entry".to_string(),
                            payload: data,
                            seq: None,
                            state_version: None,
                            boot_id: None,
                        };
                        let Some(text) = sequence.encode(push) else { break; };
                        if sink.send(Message::Text(text.into())).await.is_err() { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        output_lost = true;
                        socket_output_gate!(false, false);
                    }
                    Err(_) => break,
                }
            }

            // Start bounded authorization without blocking incoming frames,
            // heartbeats or RPC responses. Preserve the future across selects.
            event_frame = prepared_rx.recv(), if pending_push.is_none() => {
                let frame = match event_frame {
                    Ok(frame) => frame,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        output_lost = true;
                        socket_output_gate!(false, false);
                        continue;
                    }
                    Err(_) => break,
                };
                let mut gate = event_gate.take().expect("one pending push");
                pending_source = Some(frame.clone());
                #[cfg(test)]
                let push_pause = live_events_socket_tests::SOCKET_TEST_HOOKS
                    .try_with(|hooks| hooks.push_pause.lock().unwrap().take()).ok().flatten();
                pending_push = Some(tokio::spawn(async move {
                    let result = gate.filter_prepared(frame).await;
                    #[cfg(test)]
                    if let Some((filtered, release)) = push_pause {
                        let _ = filtered.send(result.is_some());
                        let _ = release.await;
                    }
                    (gate, result)
                }));
            }
            result = async { pending_push.as_mut().expect("pending push").await }, if pending_push.is_some() => {
                pending_push = None;
                pending_source = None;
                let Ok((gate, line)) = result else { break; };
                // Restore before the gate can continue or break the loop.
                event_gate = Some(gate);
                if let Some(line) = line {
                    socket_output_gate!(false, true);
                    let Some(json) = sequence.filtered(&line) else { break; };
                    if sink.send(Message::Text(json.into())).await.is_err() { break; }
                }
            }

            // ── Outbound OS live-event tail (P4-3+; admin-gated opt-in, rate-capped) ─
            // Wrapped in an async block so the `Option<Receiver>` unwrap only ever
            // runs while the guard is true; when `os_rx` is `None` (autopilot event
            // bus not wired yet) the branch pends forever instead of panicking.
            os_ev = async {
                match os_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            }, if os_events_subscribed => {
                match os_ev {
                    Ok(ev) => {
                        if let Some(payload) = crate::os_events::os_event_push_payload(&ev) {
                            socket_output_gate!(false, true);
                            let now_ms = conn_start.elapsed().as_millis() as u64;
                            let (allow, new_start, new_count) = crate::os_events::rate_limit_tick(
                                os_window_start_ms,
                                os_window_count,
                                crate::os_events::OS_EVENTS_PUSH_CAP_PER_SEC,
                                now_ms,
                            );
                            os_window_start_ms = new_start;
                            os_window_count = new_count;
                            if allow {
                                let push = WsFrame::Event {
                                    event: "os.events.entry".to_string(),
                                    payload,
                                    seq: None,
                                    state_version: None,
                                    boot_id: None,
                                };
                                let Some(text) = sequence.encode(push) else { break; };
                                if sink.send(Message::Text(text.into())).await.is_err() { break; }
                            } else {
                                os_dropped += 1;
                                if os_dropped == 1 || os_dropped % 100 == 0 {
                                    warn!(
                                        dropped = os_dropped,
                                        "os.events live tail: per-connection rate cap ({} /s) exceeded — dropping",
                                        crate::os_events::OS_EVENTS_PUSH_CAP_PER_SEC,
                                    );
                                }
                            }
                        } else {
                            socket_output_gate!(false, false);
                        }
                        // Non-OS AutopilotEvent variants (TaskCreated, AgentIdle, ...)
                        // are silently ignored — this tail forwards os_file/os_frontmost only.
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        output_lost = true;
                        socket_output_gate!(false, false);
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        // Autopilot event bus torn down — stop polling a dead
                        // receiver instead of hot-looping on repeated `Closed`.
                        os_rx = None;
                        os_events_subscribed = false;
                        socket_output_gate!(false, false);
                    }
                }
            }
        }
    }

    run_subscriptions.clear();
    info!("WebSocket connection terminated");
}

// Only receipt RPCs use this handoff. The synchronous callback is the sole
// lock-holding step; waiting for readiness and flushing cannot hold its fence.
async fn deliver_receipt_socket<S>(
    mut socket: S,
    checked_submit: impl FnOnce(&mut S) -> Result<(), ()> + Send + 'static,
) -> Result<S, ()>
where
    S: futures_util::Sink<Message> + Unpin + Send + 'static,
{
    use std::pin::Pin;

    std::future::poll_fn(|cx| Pin::new(&mut socket).poll_ready(cx))
        .await.map_err(|_| ())?;
    let mut socket = tokio::task::spawn_blocking(move || {
        checked_submit(&mut socket).map(|()| socket)
    }).await.map_err(|_| ())??;
    // An accepted submission belongs to transport. A flush failure closes
    // the connection and never retries or submits an alternative frame.
    socket.flush().await.map_err(|_| ())?;
    Ok(socket)
}

/// Pure decision extracted from [`authenticate_jwt`] so the fix for
/// `wiki/reports/resolved-todos/TODO-bootstrap-admin-ws-deadlock.md` is unit-testable without a
/// full `AppState`/DB fixture (same rationale as `is_enterprise_only_method`
/// in handlers.rs). Given the account status + forced-password-change flag
/// from a *fresh* DB read (never the JWT's own claims — a token can outlive
/// a password change), decides whether the account may authenticate at all
/// and, if so, whether the session should carry the forced-password-change
/// restriction.
///
/// Before this fix, `must_change_password = true` made this whole function
/// return `Err`, which refused the WS handshake outright — indistinguishable,
/// from the frontend's perspective, from a hung connection (`/api/login` and
/// `/api/me` never consulted this gate, so nothing warned the caller before
/// the socket connect). This check is address-blind: unlike
/// `local_session::evaluate`'s Personal+loopback auto-login escape hatch, it
/// authenticates a LAN client hitting an Enterprise container exactly the
/// same as a loopback one — the restriction that follows is enforced at the
/// RPC dispatch chokepoint (`handlers.rs::is_password_change_allowlisted`),
/// not by refusing to authenticate.
fn jwt_account_gate(
    status: duduclaw_auth::UserStatus,
    must_change_password: bool,
) -> Result<bool, String> {
    if status != duduclaw_auth::UserStatus::Active {
        return Err("account is suspended or offboarded".to_string());
    }
    Ok(must_change_password)
}

/// Verify a JWT access token and build a UserContext.
/// Single DB lookup, fail-closed on error (R2 fix for double-lookup + fail-open).
fn authenticate_jwt(state: &AppState, jwt_str: &str) -> Result<UserContext, String> {
    // RM-064: a status credential may only call `/api/v1/status/employees`.
    // Refuse it by type before any verification, so no dashboard surface
    // (WebSocket handshake, `/api/*` bearer routes) can ever accept one.
    if duduclaw_auth::status_tokens::is_status_token(jwt_str)
        || duduclaw_auth::member_keys::is_member_key(jwt_str)
        || duduclaw_auth::api_refresh::is_api_refresh_token(jwt_str) {
        return Err("authentication failed".to_string());
    }
    let claims = state.jwt_config.verify_access_token(jwt_str)?;
    if !state.user_db.remember_session_valid_for_token(claims.jti.as_deref(), &claims.sub, Some(claims.iat), chrono::Utc::now().timestamp())? {
        return Err("登入裝置已登出，請重新登入。".into());
    }

    // Single DB lookup — fail-closed: DB error = reject.
    let must_change_password = match state.user_db.get_user(&claims.sub) {
        Ok(Some(user)) => {
            if !duduclaw_auth::mfa::credential_epoch_matches(claims.credential_epoch, user.credential_epoch) { return Err("登入憑證已失效，請重新登入。".into()); }
            jwt_account_gate(user.status, user.must_change_password)?
        },
        Ok(None) => return Err("user not found".to_string()),
        Err(_) => return Err("authentication service unavailable".to_string()),
    };

    // The handshake succeeds for every Active account, flagged or not.
    // `must_change_password` rides along on the UserContext; the RPC
    // dispatch chokepoint restricts such a caller to the self-service
    // change-password allowlist until the flag clears (C1's original intent
    // — block all operations — is preserved, just enforced one layer up).
    UserContext::from_claims(&claims, must_change_password)
        .map(|ctx| crate::machine_employee::without_restricted_access(state.handler.home_dir(), ctx))
}

/// Check if any users exist in the database (to decide whether auth is needed).
/// Fail-closed: if the DB query fails, assume users exist and require auth (C2 fix).
fn has_users(user_db: &UserDb) -> bool {
    user_db.list_users().map(|u| !u.is_empty()).unwrap_or(true)
}

/// Simple health-check endpoint.
async fn health_handler() -> &'static str {
    "ok"
}

/// Wall-clock unix seconds when `start_gateway` began (0 = unknown). Gives the
/// `/healthz` scheduler probe a boot reference so "loop never started" can be
/// distinguished from "still booting".
pub(crate) static SERVER_START_UNIX: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

/// A scheduler loop is considered dead when its last tick is older than this
/// (loops tick every 30s — 10 missed ticks is far beyond transient load).
const SCHED_STALL_SECS: i64 = 300;

/// Seconds-ago for one scheduler tick timestamp, plus whether it counts as
/// stalled. `last == 0` (never ticked) only counts as stalled once the
/// gateway has been up past the stall window — before that it's "booting".
fn sched_probe(last: i64, now: i64, start: i64) -> (Option<i64>, bool) {
    if last > 0 {
        let ago = (now - last).max(0);
        (Some(ago), ago > SCHED_STALL_SECS)
    } else {
        (None, start > 0 && now - start > SCHED_STALL_SECS)
    }
}

/// JSON liveness probe for the desktop Gateway picker (WP-GW). Returns the
/// gateway version + display name so the picker can show them next to a
/// discovered / manually-entered endpoint. Unauthenticated, like `/health`.
async fn healthz_handler() -> impl IntoResponse {
    let name =
        std::fs::read_to_string(duduclaw_core::platform::duduclaw_home().join("config.toml"))
            .ok()
            .map(|text| crate::mdns::MdnsConfig::from_toml_str(&text, "DuDuClaw").name)
            .unwrap_or_else(|| "DuDuClaw".to_string());

    // Background-scheduler liveness (2026-08 LWM incident: cron/heartbeat
    // silently dead while HTTP kept answering, so Docker showed "healthy"
    // for days of missed schedules). A scheduler loop that has not ticked
    // for SCHED_STALL_SECS — or never started at all after the boot grace
    // window — flips this endpoint to 503 so restart policies can self-heal
    // and monitors actually see the failure.
    use std::sync::atomic::Ordering;
    let now = chrono::Utc::now().timestamp();
    let start = SERVER_START_UNIX.load(Ordering::Relaxed);
    let (cron_ago, cron_stalled) = sched_probe(
        crate::cron_scheduler::LAST_TICK_UNIX.load(Ordering::Relaxed),
        now,
        start,
    );
    let (hb_ago, hb_stalled) = sched_probe(
        duduclaw_agent::heartbeat::LAST_TICK_UNIX.load(Ordering::Relaxed),
        now,
        start,
    );
    let ok = !cron_stalled && !hb_stalled;
    let body = serde_json::json!({
        "ok": ok,
        "service": "duduclaw-gateway",
        "version": env!("CARGO_PKG_VERSION"),
        "name": name,
        "schedulers": {
            "cron_tick_secs_ago": cron_ago,
            "cron_stalled": cron_stalled,
            "heartbeat_tick_secs_ago": hb_ago,
            "heartbeat_stalled": hb_stalled,
        },
    });
    #[cfg(feature = "live-test-mocks")]
    let body = {
        let mut body = body;
        body["live_test_mocks"] = serde_json::json!(true);
        body
    };
    let body = Json(body);
    let status = if ok {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    (status, body)
}

// ── Reliability Dashboard HTTP endpoint (W20-P0) ─────────────

/// Query parameters for `GET /api/reliability/summary`.
#[derive(serde::Deserialize, Debug)]
struct ReliabilitySummaryParams {
    /// Agent ID to compute the summary for (required).
    agent_id: Option<String>,
    /// Measurement window in days (1–365, default 7).
    window_days: Option<u32>,
}

/// GET /api/reliability/summary — Agent Reliability Dashboard Phase 1.
///
/// Returns a JSON object with four reliability metrics for the requested agent
/// over a configurable time window backed by the EvolutionEvent audit trail.
///
/// **Authorization** (M1): requires a valid access-token Bearer header and an
/// allowed `Origin`. Previously unauthenticated, which leaked per-agent
/// reliability metrics and allowed I/O amplification (a full `sync_from_files`
/// ran per request). The index is now shared + background-synced.
///
/// ## Query parameters
/// - `agent_id` (required) — Agent to query.
/// - `window_days` (optional, 1–365, default 7) — Measurement window.
///
/// ## Example
/// ```text
/// curl -H "Authorization: Bearer <token>" \
///   "http://localhost:8080/api/reliability/summary?agent_id=my-agent&window_days=7"
/// ```
async fn handle_reliability_summary_http(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<ReliabilitySummaryParams>,
) -> impl IntoResponse {
    // M1: enforce Origin + JWT auth at the HTTP layer.
    if !origin_is_allowed(&headers) {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "origin not allowed"})),
        )
            .into_response();
    }
    let token = match extract_bearer_token(&headers) {
        Some(t) => t,
        None => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing Authorization header"})),
            )
                .into_response();
        }
    };
    let Ok(caller) = authenticate_jwt(&state, token) else {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "invalid or expired token"})),
        )
            .into_response();
    };

    let agent_id = match params.agent_id.as_deref() {
        Some(id) if !id.is_empty() => id.to_owned(),
        _ => {
            return Json(serde_json::json!({
                "error": "agent_id query parameter is required"
            }))
            .into_response();
        }
    };
    // v1.81 P1g: another person's Personal employee's reliability record is
    // its owner's (HTTP has no step-up path).
    if caller.hides_agent(&agent_id) {
        return personal_http_refusal();
    }

    let window_days = params.window_days.unwrap_or(7).clamp(1, 365);

    // M1/M60: reuse the shared, background-synced index instead of opening a
    // fresh DB connection and running a full sync on every request.
    let idx = match state.handler.audit_index().await {
        Ok(i) => i,
        Err(e) => {
            warn!("GET /api/reliability/summary: index open failed: {e}");
            return Json(serde_json::json!({
                "error": format!("audit index unavailable: {e}")
            }))
            .into_response();
        }
    };

    match idx
        .compute_reliability_summary(&agent_id, window_days)
        .await
    {
        Ok(s) => Json(serde_json::json!({
            "agent_id":              s.agent_id,
            "window_days":           s.window_days,
            "consistency_score":     s.consistency_score,
            "task_success_rate":     s.task_success_rate,
            "skill_adoption_rate":   s.skill_adoption_rate,
            "fallback_trigger_rate": s.fallback_trigger_rate,
            "total_events":          s.total_events,
            "generated_at":          s.generated_at,
        }))
        .into_response(),
        Err(e) => {
            warn!("GET /api/reliability/summary: compute failed: {e}");
            Json(serde_json::json!({
                "error": format!("reliability computation failed: {e}")
            }))
            .into_response()
        }
    }
}

// ── MCP OAuth callback endpoint ─────────────────────────────

/// GET /api/mcp/oauth/callback — fixed redacted result, including malformed,
/// rejected and code-less replies. Identifiable state is consumed once by host.
async fn handle_mcp_oauth_callback(
    State(state): State<Arc<AppState>>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> axum::response::Response {
    let raw_query = query.as_deref().unwrap_or("");
    let user_db_personal = Arc::clone(&state.user_db);
    let result = if let Some(personal_result) =
        crate::google_onboarding::personal_accounts::try_complete_callback(
            state.handler.home_dir(),
            raw_query,
            move |actor| {
                user_db_personal
                    .live_user_context(actor)
                    .is_ok_and(|ctx| ctx.is_some_and(|ctx| ctx.is_admin()))
                    || (actor == "system" && !has_users(&user_db_personal))
            },
        )
        .await
    {
        personal_result
    } else {
        let user_db = Arc::clone(&state.user_db);
        let outcome = crate::mcp_oauth::complete_callback_query(
            state.handler.home_dir(),
            state.handler.mcp_oauth_pending(),
            raw_query,
            move |actor| {
                user_db
                    .live_user_context(actor)
                    .is_ok_and(|ctx| ctx.is_some_and(|ctx| ctx.is_admin()))
                    || (actor == "system" && !has_users(&user_db))
            },
        )
        .await;
        if matches!(outcome.as_deref(), Ok("google")) {
            crate::google_onboarding::state::mark_connected_if_waiting(state.handler.home_dir());
        }
        outcome
    };
    if matches!(result.as_deref(), Ok("github")) {
        match crate::github_workspace::enable_integration(state.handler.home_dir()) {
            Ok(true) => info!("enabled [integrations] github in config.toml"),
            Ok(false) => {}
            Err(_) => {
                warn!("could not auto-enable github integration; enable it manually in config.toml")
            }
        }
    }
    // Google master enable already belongs to its same-ticket three-point
    // publication. A generic enable here would rotate/invalidate its source.
    let error = result.as_ref().err().and_then(crate::mcp_oauth::CallbackFailure::google_code);
    // RM-129: link back through the operator-declared public_url (sub-path
    // included). Unset or invalid → no link, as before; the query/provider
    // text never influences the target beyond picking a fixed tab.
    let google = matches!(result.as_deref(), Ok("google")) || error.is_some();
    let back = mcp_oauth_callback_back_link(state.handler.home_dir(), google);
    mcp_oauth_callback_html_with_error(result.is_ok(), error, back.as_deref())
}
/// `<public_url>/manage/integrations?tab=google|mcp`, or `None` when no valid
/// `[dashboard] public_url` is configured.
fn mcp_oauth_callback_back_link(home: &std::path::Path, google: bool) -> Option<String> {
    let base = crate::deep_link::configured_public_base(home).ok().flatten()?;
    let tab = if google { "google" } else { "mcp" };
    Some(format!("{}/manage/integrations?tab={tab}", crate::deep_link::base_prefix(&base)))
}
#[cfg(test)]
fn mcp_oauth_callback_html(success: bool) -> axum::response::Response {
    mcp_oauth_callback_html_with_error(success, None, None)
}
fn mcp_oauth_callback_html_with_error(success: bool, error: Option<&str>, back: Option<&str>) -> axum::response::Response {
    let text = if success {
        "<h2>Authentication Successful</h2><p>You can close this window and return to the dashboard.</p>"
    } else {
        match error.map(crate::mcp_oauth::google_callback_error) {
            Some("access_denied") => "<h2>Authentication failed</h2><p>access_denied: Consent was declined. Return to the dashboard, retry, and allow the requested access.</p>",
            Some("admin_policy_enforced") => "<h2>Authentication failed</h2><p>admin_policy_enforced: Ask your Workspace administrator to allow this app, then retry from the dashboard.</p>",
            Some("invalid_scope") => "<h2>Authentication failed</h2><p>invalid_scope: Check Data Access scopes in Google Cloud Console, then retry from the dashboard.</p>",
            _ => "<h2>Authentication failed</h2><p>Please return to the dashboard and start a new connection.</p>",
        }
    };
    let link = back
        .map(|href| format!("<p><a href=\"{}\">Back to the dashboard</a></p>", html_escape(href)))
        .unwrap_or_default();
    let body = format!("<!doctype html><html><body>{text}{link}</body></html>");
    let mut response = axum::response::Html(body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("referrer-policy"),
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("content-security-policy"),
        axum::http::HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

#[cfg(test)]
mod home_callback_response_tests {
    use super::*;
    #[tokio::test]
    async fn google_callback_html_uses_closed_actionable_errors_only() {
        for (code, expected) in [("access_denied", "Consent was declined"), ("admin_policy_enforced", "Workspace administrator"), ("invalid_scope", "Data Access"), ("<script>private-token</script>", "start a new connection")] {
            let response = mcp_oauth_callback_html_with_error(false, Some(code), None);
            let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            let text = std::str::from_utf8(&body).unwrap();
            assert!(text.contains(expected));
            assert!(!text.contains("private-token"));
            assert!(!text.contains("<script>"));
        }
    }
    #[tokio::test]
    async fn callback_html_is_fixed_redacted_and_has_no_store_or_referrer() {
        for success in [false, true] {
            let response = mcp_oauth_callback_html(success);
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert_eq!(response.headers()["referrer-policy"], "no-referrer");
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let text = std::str::from_utf8(&body).unwrap();
            assert!(!text.contains("error_description"));
            assert!(!text.contains("owned-code"));
            assert!(text.contains(if success {
                "Authentication Successful"
            } else {
                "Authentication failed"
            }));
        }
    }
}

// ── Remote MCP OAuth callback (remote_mcp) ──────────────────

/// Receipt is unauthenticated, but cannot exchange credentials. The redirect
/// carries only state; the original verified dashboard login must finish it.
async fn handle_personal_google_callback(
    State(state): State<Arc<AppState>>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> axum::response::Response {
    personal_google_callback_response(state.handler.home_dir(), query.as_deref().unwrap_or(""))
}

fn personal_google_callback_response(
    home: &std::path::Path,
    query: &str,
) -> axum::response::Response {
    let result =
        crate::google_personal::pending::callback_values(query).and_then(|(nonce, code)| {
            crate::google_personal::pending::receive_code(home, &nonce, &code)
                .map(|(base, _)| (nonce, base))
        });
    let mut response = match result {
        Ok((nonce, base)) => {
            let target = format!("{base}/me/connections?google_state={nonce}");
            axum::response::Redirect::to(&target).into_response()
        }
        Err(message) => axum::response::Html(format!(
            "<!doctype html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\"><title>{product} Google</title></head><body><h1>Google 連結未完成</h1><p>{}</p><p>請回到 {product}「我的連線」。</p></body></html>", html_escape(&message), product = html_escape(&crate::distributor_brand::product_name())
        )).into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("referrer-policy"),
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("content-security-policy"),
        axum::http::HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

#[cfg(test)]
mod personal_google_callback_tests {
    use super::*;

    #[tokio::test]
    async fn callbacks_use_saved_dashboard_bases_after_config_changes() {
        let home = tempfile::tempdir().unwrap();
        for base in ["https://dashboard.example", "https://dashboard.example/agents"] {
            let nonce = crate::google_personal::pending::insert(crate::google_personal::pending::Pending {
                home: home.path().into(),
                user_id: "alice".into(),
                session_ref: uuid::Uuid::new_v4().to_string(),
                redirect_uri: format!("{base}/api/me/google/callback"),
                dashboard_base: base.into(),
                paste: false,
                code_verifier: "verifier".into(),
                client_id: "fixture".into(),
                client_secret: "secret".into(),
                epoch: 1,
                google_data_consent: crate::google_data_consent::Evidence::issue("alice").unwrap(),
                meeting_recordings: false,
                drive_tools: false,
                drive_write: false,
                chat_read: false,
        chat_send: false,
                expected_connection: None,
                expected_home_write: None,
                created: std::time::Instant::now(),
                code: None,
            });
            std::fs::write(home.path().join("config.toml"),
                "[dashboard]\npublic_url = \"https://different.example/changed\"\n").unwrap();
            let response = personal_google_callback_response(home.path(), &format!("state={nonce}&code=fixture"));
            assert_eq!(response.headers()[axum::http::header::LOCATION],
                format!("{base}/me/connections?google_state={nonce}"));
            for ok in [true, false] {
                let response = remote_mcp_result_page(ok, "fixture", Some(base));
                let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
                let html = String::from_utf8(body.to_vec()).unwrap();
                assert!(html.contains(&format!("href=\"{base}/manage/integrations?tab=mcp&amp;mcp_tab=remote\"")));
                assert!(!html.contains("different.example"));
            }
        }
    }

    /// RM-129 end to end inside the gateway: a sub-path public_url produces a
    /// prefixed Google callback URI at start and a prefixed landing redirect,
    /// even when the browser origin differs; the allowlist is still applied.
    #[tokio::test]
    async fn sub_path_public_url_prefixes_google_callback_and_landing() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"),
            "[dashboard]\npublic_url = \"https://example.com/agents/\"\n").unwrap();
        let allowed = vec!["example.com".to_string(), "alt.example.com".to_string()];
        for origin in ["https://example.com", "https://alt.example.com"] {
            let (plan, base) = crate::remote_mcp::connect::dashboard_redirect_plan(
                home.path(), origin, &allowed, crate::google_personal::flow::CALLBACK_PATH,
            ).unwrap();
            assert_eq!(plan.redirect_uri(), "https://example.com/agents/api/me/google/callback", "{origin}");
            assert_eq!(base, "https://example.com/agents");
            let nonce = crate::google_personal::pending::insert(crate::google_personal::pending::Pending {
                home: home.path().into(),
                user_id: "alice".into(),
                session_ref: uuid::Uuid::new_v4().to_string(),
                redirect_uri: plan.redirect_uri().into(),
                dashboard_base: base,
                paste: false,
                code_verifier: "verifier".into(),
                client_id: "fixture".into(),
                client_secret: "secret".into(),
                epoch: 1,
                google_data_consent: crate::google_data_consent::Evidence::issue("alice").unwrap(),
                meeting_recordings: false,
                drive_tools: false,
                drive_write: false,
                chat_read: false,
        chat_send: false,
                expected_connection: None,
                expected_home_write: None,
                created: std::time::Instant::now(),
                code: None,
            });
            let response = personal_google_callback_response(home.path(), &format!("state={nonce}&code=fixture"));
            assert_eq!(response.headers()[axum::http::header::LOCATION],
                format!("https://example.com/agents/me/connections?google_state={nonce}"));
        }
        // An unlisted origin is never promoted to a direct redirect.
        let (plan, _) = crate::remote_mcp::connect::dashboard_redirect_plan(
            home.path(), "https://evil.example.org", &allowed, crate::google_personal::flow::CALLBACK_PATH,
        ).unwrap();
        assert!(matches!(plan, crate::remote_mcp::connect::RedirectPlan::Paste { .. }));
    }

    #[tokio::test]
    async fn builtin_oauth_callback_page_links_back_through_public_url() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(mcp_oauth_callback_back_link(home.path(), true), None, "unset → no link");
        std::fs::write(home.path().join("config.toml"),
            "[dashboard]\npublic_url = \"https://example.com/agents/\"\n").unwrap();
        assert_eq!(mcp_oauth_callback_back_link(home.path(), true).as_deref(),
            Some("https://example.com/agents/manage/integrations?tab=google"));
        let back = mcp_oauth_callback_back_link(home.path(), false);
        assert_eq!(back.as_deref(), Some("https://example.com/agents/manage/integrations?tab=mcp"));
        let response = mcp_oauth_callback_html_with_error(true, None, back.as_deref());
        let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(html.contains("href=\"https://example.com/agents/manage/integrations?tab=mcp\""), "{html}");
        std::fs::write(home.path().join("config.toml"),
            "[dashboard]\npublic_url = \"https://example.com/agents?x=1\"\n").unwrap();
        assert_eq!(mcp_oauth_callback_back_link(home.path(), false), None, "invalid → no link");
    }

    #[tokio::test]
    async fn callback_has_no_store_no_referrer_and_redirects_without_code() {
        let home = tempfile::tempdir().unwrap();
        let nonce =
            crate::google_personal::pending::insert(crate::google_personal::pending::Pending {
                home: home.path().into(),
                user_id: "alice".into(),
                session_ref: uuid::Uuid::new_v4().to_string(),
                redirect_uri: "https://dashboard.example/api/me/google/callback".into(),
                dashboard_base: "https://dashboard.example".into(),
                paste: false,
                code_verifier: "VERIFIER_MUST_NOT_LEAK".into(),
                client_id: "fixture".into(),
                client_secret: "SECRET_MUST_NOT_LEAK".into(),
                epoch: 1,
                google_data_consent: crate::google_data_consent::Evidence::issue("alice").unwrap(),
                meeting_recordings: false,
                drive_tools: false,
                drive_write: false,
                chat_read: false,
        chat_send: false,
                expected_connection: None,
                expected_home_write: None,
                created: std::time::Instant::now(),
                code: None,
            });
        let response = personal_google_callback_response(
            home.path(),
            &format!("state={nonce}&code=CODE_MUST_NOT_LEAK"),
        );
        assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[axum::http::header::LOCATION],
            format!("https://dashboard.example/me/connections?google_state={nonce}")
        );
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-store"
        );
        assert_eq!(response.headers()["referrer-policy"], "no-referrer");
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("MUST_NOT_LEAK"));
        let error = personal_google_callback_response(
            home.path(),
            "state=unknown&error=%3Cscript%3Ealert(1)%3C/script%3E",
        );
        let body = axum::body::to_bytes(error.into_body(), 16 * 1024)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("<script>"));
    }
}

async fn handle_company_tool_oauth_callback(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(pairs): axum::extract::Query<Vec<(String, String)>>,
) -> axum::response::Response {
    use crate::remote_mcp::company_connect;
    let mut values = std::collections::HashMap::new();
    for (key, value) in pairs {
        if values.insert(key, value).is_some() {
            return remote_mcp_result_page(false, company_connect::REFUSED, None);
        }
    }
    if values.contains_key("error") { return remote_mcp_result_page(false, company_connect::REFUSED, None); }
    let nonce = values.get("state").map(String::as_str).unwrap_or("");
    let result = company_connect::receive(state.handler.home_dir(), nonce,
        values.get("code").map(String::as_str).unwrap_or(""), values.get("iss").map(String::as_str));
    let Ok((base, paste, mode, server)) = result else { return remote_mcp_result_page(false, company_connect::REFUSED, None); };
    if paste {
        return remote_mcp_result_page(true, "授權回應已收到，請回原控制台完成連線。", None);
    }
    let page = if mode == duduclaw_core::company_tools::AuthMode::Member { "me/connections" } else { "manage/tools" };
    let Ok(mut destination) = url::Url::parse(&format!("{base}/{page}")) else {
        return remote_mcp_result_page(false, company_connect::REFUSED, None);
    };
    destination.query_pairs_mut().append_pair("tool_state", nonce).append_pair("tool_server", &server);
    let mut response = axum::response::Redirect::to(destination.as_str()).into_response();
    response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    response.headers_mut().insert("referrer-policy", axum::http::HeaderValue::from_static("no-referrer"));
    response
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// The small page the browser lands on after a remote MCP sign-in. Every
/// inserted value is HTML-escaped.
fn remote_mcp_result_page(ok: bool, message: &str, back: Option<&str>) -> axum::response::Response {
    let title = if ok {
        "Connected"
    } else {
        "Sign-in did not complete"
    };
    let link = match back {
        Some(base) => format!(
            "<p><a href=\"{}\" style=\"color:#8A5A10\">Back to the dashboard</a></p>",
            html_escape(&format!(
                "{base}/manage/integrations?tab=mcp&mcp_tab=remote"
            ))
        ),
        None => "<p style=\"color:#5B6470\">You can close this window.</p>".to_string(),
    };
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
         <title>{product}</title></head><body style=\"font-family:system-ui,sans-serif;display:flex;justify-content:center;\
         align-items:center;min-height:100vh;margin:0;background:#F5F4F0;color:#102B48\"><div style=\"max-width:32rem;padding:1.5rem;text-align:center\">\
         <h2>{}</h2><p style=\"color:#5B6470\">{}</p>{link}</div></body></html>",
        html_escape(title),
        html_escape(message),
        product = html_escape(&crate::distributor_brand::product_name()),
    );
    let mut resp = axum::response::Html(body).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("referrer-policy"),
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    resp
}

/// GET /oauth/mcp/callback — finish a remote MCP sign-in started by
/// `mcp.remote_connect`.
async fn handle_remote_mcp_oauth_callback(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(pairs): axum::extract::Query<Vec<(String, String)>>,
) -> axum::response::Response {
    use crate::remote_mcp;
    let home = state.handler.home_dir().to_path_buf();
    let mut params = std::collections::HashMap::new();
    for (key, value) in pairs {
        if params.insert(key.clone(), value).is_some()
            && matches!(key.as_str(), "state" | "code" | "error" | "iss")
        {
            return remote_mcp_result_page(false, "The sign-in response contains repeated parameters.", None);
        }
    }
    let st = params.get("state").map(String::as_str).unwrap_or("");
    let issuer = params.get("iss").map(String::as_str);
    if let Some(err) = params.get("error") {
        let pending = match remote_mcp::connect::cancel_pending_with_issuer(st, issuer) {
            Ok(pending) => pending,
            Err(error) => return remote_mcp_result_page(false, &error, None),
        };
        let back = pending.dashboard_base.clone();
        remote_mcp::audit(
            &home,
            remote_mcp::AUDIT_CONNECT_FAILED,
            &pending.agent_id,
            serde_json::json!({ "agent_id": pending.agent_id, "server": pending.server, "error": duduclaw_core::truncate_chars(err, 100) }),
        );
        let desc = params
            .get("error_description")
            .map(String::as_str)
            .unwrap_or("");
        let msg = duduclaw_core::truncate_chars(
            &format!("The authorization server answered: {err} {desc}"),
            300,
        );
        return remote_mcp_result_page(false, &msg, Some(&back));
    }
    let code = params.get("code").map(String::as_str).unwrap_or("");
    match remote_mcp::connect::complete_callback_with_issuer(&home, st, code, issuer).await {
        Ok(done) => match crate::handlers::finish_remote_sign_in(&home, &done).await {
            Ok(()) => {
                info!(agent = %done.agent_id, server = %done.server, "remote MCP sign-in completed");
                remote_mcp_result_page(
                    true,
                    &format!(
                        "{} is connected for {}. Return to the dashboard.",
                        done.server, done.agent_id
                    ),
                    Some(&done.dashboard_base),
                )
            }
            Err(e) => remote_mcp_result_page(
                false,
                &format!("Signed in, but the employee's MCP settings could not be updated: {e}"),
                Some(&done.dashboard_base),
            ),
        },
        Err(e) => {
            warn!(error = %e, "remote MCP sign-in callback failed");
            remote_mcp_result_page(false, &e, None)
        }
    }
}

// ── .well-known endpoints for protocol discovery ──────────────

async fn well_known_mcp_server_card() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "name": "DuDuClaw MCP Server",
        "version": crate::updater::current_version(),
        "description": "Claude Code extension layer with channel routing, memory, agent orchestration, and local inference",
        "tools": [
            {"name": "send_message", "description": "Send message to channel"},
            {"name": "memory_search", "description": "Search agent memory"},
            {"name": "memory_store", "description": "Store memory entry"},
            {"name": "execute_program", "description": "Execute PTC script"},
            {"name": "skill_search", "description": "Search skill hubs and the skill bank"},
            {"name": "session_restore_context", "description": "Restore hidden context"},
            {"name": "create_agent", "description": "Create sub-agent"},
            {"name": "send_to_agent", "description": "Delegate to agent"},
        ],
        "capabilities": ["memory", "agents", "channels", "inference", "skills", "evolution"],
    }))
}

#[cfg(test)]
mod owner_verify_tests {
    //! `POST /api/owner/verify`. Driven through a real `Router` so axum's
    //! `Json` rejection (400) is exercised. The login rate limiter is
    //! process-global and every loopback caller shares one key per owner
    //! email, so each test claims the owner under its OWN email.
    use super::*;
    use duduclaw_auth::{UserRole, UserStatus};
    use tower::ServiceExt;

    const OWNER_PASSWORD: &str = "correct horse battery";
    const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

    async fn state_with(user_db: UserDb, home: std::path::PathBuf) -> Arc<AppState> {
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(MethodHandler::new(home.clone()).await),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db: Arc::new(user_db),
            jwt_config: Arc::new(JwtConfig::new(b"owner-verify-test-secret-32-bytes!!")),
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home,
        })
    }

    /// Bootstrap owner claimed under a real email, the v1.73.0 shape.
    async fn claimed_state(dir: &tempfile::TempDir, email: &str) -> Arc<AppState> {
        let home = dir.path().to_path_buf();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        db.ensure_default_admin().unwrap().expect("owner created");
        assert!(
            db.claim_default_admin_with_email(Some(email), OWNER_PASSWORD)
                .unwrap()
        );
        state_with(db, home).await
    }

    fn verify_req_from(
        peer: SocketAddr,
        body: &str,
        extra: &[(&str, &str)],
    ) -> axum::http::Request<axum::body::Body> {
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri("/api/owner/verify")
            .header("content-type", "application/json");
        for (k, v) in extra {
            builder = builder.header(*k, *v);
        }
        let mut req = builder
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        req
    }

    fn verify_req(
        ip: [u8; 4],
        body: &str,
        extra: &[(&str, &str)],
    ) -> axum::http::Request<axum::body::Body> {
        verify_req_from(SocketAddr::from((ip, 40000)), body, extra)
    }

    fn pw_body(password: &str) -> String {
        serde_json::json!({ "password": password }).to_string()
    }

    /// Same route definition as production (`auth_router`).
    fn app(state: &Arc<AppState>) -> Router {
        Router::new()
            .route("/api/owner/verify", post(handle_owner_verify))
            .with_state(state.clone())
    }

    async fn call(
        state: &Arc<AppState>,
        req: axum::http::Request<axum::body::Body>,
    ) -> (axum::http::StatusCode, String) {
        let resp = app(state).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn audit_rows(state: &Arc<AppState>, action: &str) -> Vec<duduclaw_auth::AuditEntry> {
        state
            .user_db
            .query_audit_log(None, Some(action), 50)
            .unwrap()
    }

    #[tokio::test]
    async fn correct_password_is_ok_audited_and_reveals_nothing() {
        let email = "ov-ok@example.test";
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, email).await;
        let (status, body) =
            call(&state, verify_req(LOOPBACK, &pw_body(OWNER_PASSWORD), &[])).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body, r#"{"ok":true}"#);
        assert!(!body.contains(email));
        let owner = state.user_db.get_bootstrap_owner().unwrap().unwrap();
        let rows = audit_rows(&state, "owner_verify");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user_id.as_deref(), Some(owner.id.as_str()));
        assert_eq!(rows[0].ip.as_deref(), Some("127.0.0.1"));
    }

    #[tokio::test]
    async fn wrong_password_is_401_and_audited_without_the_password() {
        let email = "ov-wrong@example.test";
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, email).await;
        let (status, body) = call(
            &state,
            verify_req(LOOPBACK, &pw_body("nope-nope-nope"), &[]),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
        assert!(!body.contains(email));
        let rows = audit_rows(&state, "owner_verify_failed");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].ip.as_deref(), Some("127.0.0.1"));
        let rendered = format!("{:?} {:?}", rows[0].target, rows[0].detail);
        assert!(
            !rendered.contains("nope-nope-nope"),
            "password must not be logged"
        );
    }

    #[tokio::test]
    async fn non_loopback_peer_is_403_even_with_correct_password() {
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, "ov-remote@example.test").await;
        let (status, _) = call(
            &state,
            verify_req([192, 0, 2, 10], &pw_body(OWNER_PASSWORD), &[]),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn proxied_request_is_403_even_from_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, "ov-proxy@example.test").await;
        for header in crate::local_session::PROXY_HEADERS {
            let req = verify_req(
                LOOPBACK,
                &pw_body(OWNER_PASSWORD),
                &[(header, "203.0.113.9")],
            );
            let (status, _) = call(&state, req).await;
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "header {header}");
        }
    }

    #[tokio::test]
    async fn foreign_origin_is_403() {
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, "ov-origin@example.test").await;
        let req = verify_req(
            LOOPBACK,
            &pw_body(OWNER_PASSWORD),
            &[("origin", "https://evil.example")],
        );
        let (status, _) = call(&state, req).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn cors_preflight_gets_no_allow_origin() {
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, "ov-preflight@example.test").await;
        let mut req = axum::http::Request::builder()
            .method("OPTIONS")
            .uri("/api/owner/verify")
            .header("origin", "https://evil.example")
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type")
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((LOOPBACK, 40000))));
        let resp = app(&state).oneshot(req).await.unwrap();
        assert!(!resp.status().is_success(), "status {}", resp.status());
        assert!(resp.headers().get("access-control-allow-origin").is_none());
    }

    #[tokio::test]
    async fn malformed_or_oversized_body_is_400_and_free() {
        let email = "ov-body@example.test";
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, email).await;
        let long = "x".repeat(OWNER_VERIFY_MAX_PASSWORD_BYTES + 1);
        for body in ["", "{}", "not json", r#"{"password":""}"#, &pw_body(&long)] {
            let (status, _) = call(&state, verify_req(LOOPBACK, body, &[])).await;
            assert_eq!(
                status,
                axum::http::StatusCode::BAD_REQUEST,
                "body {body:.40}"
            );
        }
        // Wrong content type: refused before any password check.
        let mut req = verify_req(LOOPBACK, &pw_body(OWNER_PASSWORD), &[]);
        req.headers_mut()
            .insert("content-type", "text/plain".parse().unwrap());
        let (status, _) = call(&state, req).await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        // None of the above consumed the login budget.
        assert!(check_login_rate_limit(LOOPBACK_THROTTLE_IP, email));
    }

    #[tokio::test]
    async fn shares_the_login_rate_limit_bucket() {
        let email = "ov-shared@example.test";
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, email).await;
        for _ in 0..5 {
            let (status, _) = call(
                &state,
                verify_req(LOOPBACK, &pw_body("wrong-password"), &[]),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
        }
        // Budget spent: even the right password is throttled now…
        let (status, _) = call(&state, verify_req(LOOPBACK, &pw_body(OWNER_PASSWORD), &[])).await;
        assert_eq!(status, axum::http::StatusCode::TOO_MANY_REQUESTS);
        // …and so is a local /api/login for the owner's email.
        assert!(!check_login_rate_limit(LOOPBACK_THROTTLE_IP, email));
    }

    #[tokio::test]
    async fn rotating_loopback_addresses_shares_one_bucket() {
        let email = "ov-rotate@example.test";
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, email).await;
        let peers: Vec<SocketAddr> = vec![
            SocketAddr::from(([127, 0, 0, 2], 40000)),
            SocketAddr::from(([127, 0, 0, 3], 40001)),
            SocketAddr::from(([127, 1, 2, 3], 40002)),
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 40003)),
            SocketAddr::from(([127, 255, 255, 254], 40004)),
        ];
        for peer in &peers {
            let (status, _) = call(
                &state,
                verify_req_from(*peer, &pw_body("wrong-password"), &[]),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "peer {peer}");
        }
        let fresh = SocketAddr::from(([127, 0, 0, 99], 40005));
        let (status, _) = call(
            &state,
            verify_req_from(fresh, &pw_body(OWNER_PASSWORD), &[]),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn login_attempts_count_against_verify_and_success_resets() {
        let email = "ov-reset@example.test";
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, email).await;
        for _ in 0..4 {
            assert!(check_login_rate_limit(LOOPBACK_THROTTLE_IP, email));
        }
        // 5th attempt overall: still within budget, and a match clears it.
        let (status, _) = call(
            &state,
            verify_req([127, 0, 0, 7], &pw_body(OWNER_PASSWORD), &[]),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        for _ in 0..4 {
            let (status, _) = call(
                &state,
                verify_req(LOOPBACK, &pw_body("wrong-password"), &[]),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn no_bootstrap_owner_is_401() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        // An admin exists, but not the bootstrap owner.
        db.create_user(
            "ov-noowner@example.test",
            "Admin",
            OWNER_PASSWORD,
            UserRole::Admin,
        )
        .unwrap();
        let state = state_with(db, home).await;
        let (status, _) = call(&state, verify_req(LOOPBACK, &pw_body(OWNER_PASSWORD), &[])).await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn inactive_owner_is_401() {
        let dir = tempfile::tempdir().unwrap();
        let state = claimed_state(&dir, "ov-inactive@example.test").await;
        let owner = state.user_db.get_bootstrap_owner().unwrap().unwrap();
        state
            .user_db
            .set_user_status(&owner.id, UserStatus::Suspended)
            .unwrap();
        let (status, _) = call(&state, verify_req(LOOPBACK, &pw_body(OWNER_PASSWORD), &[])).await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn unclaimed_owner_one_time_password_verifies() {
        // Documented choice: the console one-time password is accepted by
        // /api/login, so verifying it here grants nothing new. The owner is
        // still `admin@local` here, which no other test in this module uses.
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        let one_time = db.ensure_default_admin().unwrap().expect("owner created");
        let state = state_with(db, home).await;
        let (status, _) = call(&state, verify_req(LOOPBACK, &pw_body(&one_time), &[])).await;
        assert_eq!(status, axum::http::StatusCode::OK);
    }
}

#[cfg(test)]
mod login_rate_limit_tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn allows_up_to_five_then_blocks() {
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        let email = "rl-block@test.invalid";
        // 5 attempts permitted, the 6th is blocked.
        for i in 1..=5 {
            assert!(check_login_rate_limit(ip, email), "attempt {i} should pass");
        }
        assert!(
            !check_login_rate_limit(ip, email),
            "6th attempt must be blocked"
        );
    }

    #[test]
    fn reset_on_success_clears_counter() {
        // M2: a successful login clears the counter so the account is not
        // locked out by earlier failures.
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 20));
        let email = "rl-reset@test.invalid";
        for _ in 0..5 {
            assert!(check_login_rate_limit(ip, email));
        }
        assert!(
            !check_login_rate_limit(ip, email),
            "should be blocked before reset"
        );
        reset_login_rate_limit(ip, email);
        // After reset the budget is replenished.
        assert!(check_login_rate_limit(ip, email), "should pass after reset");
    }

    #[test]
    fn different_ips_have_independent_budgets() {
        // M2: keying by IP+email prevents one attacker IP from locking out a
        // victim authenticating from a different IP.
        let email = "rl-iso@test.invalid";
        let attacker = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 30));
        let victim = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 31));
        for _ in 0..6 {
            let _ = check_login_rate_limit(attacker, email);
        }
        assert!(
            !check_login_rate_limit(attacker, email),
            "attacker should be blocked"
        );
        // Victim on a different IP is unaffected.
        assert!(
            check_login_rate_limit(victim, email),
            "victim should still pass"
        );
    }

    #[test]
    fn rotating_loopback_addresses_share_one_bucket() {
        // A local process cannot rotate 127.0.0.0/8 / ::1 source addresses
        // for fresh login budgets: every loopback peer is one key.
        let email = "rl-loopback@test.invalid";
        let peers = [
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
            IpAddr::V4(Ipv4Addr::new(127, 1, 2, 3)),
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(127, 255, 255, 254)),
        ];
        for peer in peers {
            assert!(check_login_rate_limit(peer, email), "{peer} within budget");
        }
        assert!(
            !check_login_rate_limit(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 99)), email),
            "a sixth loopback address must not get a fresh budget"
        );
        // A non-loopback peer still has its own budget.
        assert!(check_login_rate_limit(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 40)),
            email
        ));
        // A success from any loopback address clears the shared bucket.
        reset_login_rate_limit(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 7)), email);
        assert!(check_login_rate_limit(
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            email
        ));
    }
}

#[cfg(test)]
mod origin_allowlist_tests {
    use super::*;

    /// Build a `HeaderMap` carrying a single `Origin` header.
    fn origin_headers(origin: &str) -> axum::http::HeaderMap {
        let mut h = axum::http::HeaderMap::new();
        h.insert("origin", origin.parse().unwrap());
        h
    }

    #[test]
    fn absent_origin_is_allowed() {
        // Non-browser clients (curl/SDK) send no Origin — always allowed.
        let h = axum::http::HeaderMap::new();
        assert!(origin_is_allowed_with(&h, &[]));
    }

    #[test]
    fn loopback_allowed_by_default_external_blocked() {
        // (a) With an empty extra list, only built-in loopback origins pass.
        assert!(origin_is_allowed_with(
            &origin_headers("http://localhost:18889"),
            &[]
        ));
        assert!(origin_is_allowed_with(
            &origin_headers("http://127.0.0.1:5173"),
            &[]
        ));
        assert!(!origin_is_allowed_with(
            &origin_headers("http://evil.example.com"),
            &[]
        ));
    }

    #[test]
    fn configured_origin_allows_exact_match() {
        // (b) After configuring a tailnet host, its Origin is accepted.
        let extra = vec!["box.tailscale.ts.net".to_string()];
        assert!(origin_is_allowed_with(
            &origin_headers("https://box.tailscale.ts.net"),
            &extra
        ));
        // A different host is still blocked.
        assert!(!origin_is_allowed_with(
            &origin_headers("https://other.tailscale.ts.net"),
            &extra
        ));
    }

    #[test]
    fn suffix_attacks_still_blocked() {
        // (c) Suffix/prefix attacks against a configured host must not pass.
        let extra = vec!["localhost".to_string(), "dash.example.com".to_string()];
        assert!(!origin_is_allowed_with(
            &origin_headers("http://localhost.evil.com"),
            &extra
        ));
        assert!(!origin_is_allowed_with(
            &origin_headers("http://evil-localhost.com"),
            &extra
        ));
        assert!(!origin_is_allowed_with(
            &origin_headers("http://dash.example.com.evil.com"),
            &extra
        ));
        assert!(!origin_is_allowed_with(
            &origin_headers("http://evildash.example.com"),
            &extra
        ));
    }

    #[test]
    fn scheme_and_trailing_slash_are_normalized() {
        // (d) Config values with scheme / trailing slash normalize correctly.
        assert_eq!(
            normalize_origin_entry("https://dash.example.com:8080/"),
            Some("dash.example.com:8080".to_string())
        );
        assert_eq!(
            normalize_origin_entry("  ws://box.tailnet.ts.net/  "),
            Some("box.tailnet.ts.net".to_string())
        );
        assert_eq!(
            normalize_origin_entry("HTTP://Host.Example"),
            Some("Host.Example".to_string())
        );
        assert_eq!(normalize_origin_entry("   "), None);
        assert_eq!(normalize_origin_entry("https://"), None);

        // A normalized host:port entry matches only that exact port.
        let extra = vec![normalize_origin_entry("https://dash.example.com:8080/").unwrap()];
        assert!(origin_is_allowed_with(
            &origin_headers("https://dash.example.com:8080"),
            &extra
        ));
        assert!(!origin_is_allowed_with(
            &origin_headers("https://dash.example.com:9090"),
            &extra
        ));
    }

    #[test]
    fn init_filters_empty_entries() {
        // Empty/whitespace/scheme-only entries are dropped during normalization.
        let normalized: Vec<String> = vec![
            "  ".to_string(),
            "https://".to_string(),
            "http://good.host/".to_string(),
        ]
        .iter()
        .filter_map(|s| normalize_origin_entry(s))
        .collect();
        assert_eq!(normalized, vec!["good.host".to_string()]);
    }

    #[test]
    fn hot_update_reflects_immediately_and_preserves_env() {
        // This test drives the process-wide ALLOWED_ORIGINS cell (init + set),
        // so keep it self-contained and restore the env at the end. It is the
        // only test that mutates the global cell / DUDUCLAW_ALLOWED_ORIGINS env.
        let saved_env = std::env::var("DUDUCLAW_ALLOWED_ORIGINS").ok();
        // SAFETY: single-threaded test body; env restored before returning.
        unsafe { std::env::set_var("DUDUCLAW_ALLOWED_ORIGINS", "env.host.ts.net") };

        // Startup: CLI merges config + env, then init installs the combined list.
        init_allowed_origins(vec![
            "https://dash.example.com/".to_string(),
            "env.host.ts.net".to_string(),
        ]);
        assert!(origin_is_allowed(&origin_headers(
            "https://dash.example.com"
        )));
        assert!(origin_is_allowed(&origin_headers(
            "https://env.host.ts.net"
        )));
        assert!(!origin_is_allowed(&origin_headers(
            "https://new.example.com"
        )));

        // Dashboard save: only the config.toml portion is sent (env unknown to UI).
        // A newly-added host is allowed immediately, WITHOUT a restart...
        set_allowed_origins(vec!["https://new.example.com/".to_string()]);
        assert!(origin_is_allowed(&origin_headers(
            "https://new.example.com"
        )));
        // ...the removed config host is now blocked...
        assert!(!origin_is_allowed(&origin_headers(
            "https://dash.example.com"
        )));
        // ...and the env-provided host survives the save (re-merged in the setter).
        assert!(origin_is_allowed(&origin_headers(
            "https://env.host.ts.net"
        )));

        // Clearing the config list back to empty keeps env, drops config hosts.
        set_allowed_origins(vec![]);
        assert!(!origin_is_allowed(&origin_headers(
            "https://new.example.com"
        )));
        assert!(origin_is_allowed(&origin_headers(
            "https://env.host.ts.net"
        )));
        // Loopback always allowed regardless.
        assert!(origin_is_allowed(&origin_headers("http://localhost:8080")));

        // Restore global state so other tests / cargo test ordering is unaffected.
        // SAFETY: single-threaded test body restoring the pre-test env value.
        unsafe {
            match saved_env {
                Some(v) => std::env::set_var("DUDUCLAW_ALLOWED_ORIGINS", v),
                None => std::env::remove_var("DUDUCLAW_ALLOWED_ORIGINS"),
            }
        }
        // Reset the cell to empty for a clean slate.
        *allowed_origins_cell().write().unwrap() = Vec::new();
    }
}

#[cfg(test)]
mod jwt_account_gate_tests {
    use super::*;

    /// TODO-bootstrap-admin-ws-deadlock.md core regression: a flagged but
    /// Active account (the bootstrap `admin@local`, or any operator-reset
    /// account) now authenticates instead of the handshake being refused
    /// outright, AND the flag is reported rather than swallowed. This
    /// function takes no address at all, so it is exactly as true for a LAN
    /// client hitting an Enterprise container over a Docker bridge network
    /// as it is for a loopback caller — the deadlock was address-independent
    /// even though the old symptom (`local_session` 403) looked address-related.
    #[test]
    fn active_but_flagged_account_authenticates_with_the_flag_reported() {
        let must_change_password =
            jwt_account_gate(duduclaw_auth::UserStatus::Active, true).unwrap();
        assert!(
            must_change_password,
            "the handshake must succeed AND report the flag, not refuse the connection"
        );
    }

    #[test]
    fn active_unflagged_account_authenticates_clear() {
        let must_change_password =
            jwt_account_gate(duduclaw_auth::UserStatus::Active, false).unwrap();
        assert!(!must_change_password);
    }

    /// The account-status gate (suspended/offboarded) is untouched by this
    /// fix — only the must-change-password branch stopped refusing the
    /// handshake. A non-Active account is still refused outright, regardless
    /// of the password flag.
    #[test]
    fn non_active_account_is_still_refused_regardless_of_the_flag() {
        assert!(jwt_account_gate(duduclaw_auth::UserStatus::Suspended, false).is_err());
        assert!(jwt_account_gate(duduclaw_auth::UserStatus::Suspended, true).is_err());
        assert!(jwt_account_gate(duduclaw_auth::UserStatus::Offboarded, false).is_err());
    }
}

/// IMPL-POWER — the WS handshake half of the appliance lock screen's
/// login-free power surface. Mirrors `jwt_account_gate_tests`' shape above:
/// the decision is a pure function, so every combination is checked without an
/// `AppState`, a socket, or the process-global `DUDUCLAW_APPLIANCE` env var.
#[cfg(test)]
mod pre_auth_handshake_tests {
    use super::*;

    /// Argument order is easy to transpose, so name them at every call site.
    fn allowed(has_credential: bool, appliance: bool, loopback: bool) -> bool {
        pre_auth_handshake_allowed(has_credential, appliance, loopback)
    }

    /// The one accepted shape: no credential, on an appliance, over loopback.
    /// The `pre_auth: true` marker is not an input any more, so the shell
    /// works whether or not it sends one.
    #[test]
    fn credential_less_loopback_appliance_is_admitted() {
        assert!(allowed(false, true, true));
    }

    /// Each fence, failed on its own, refuses — nothing here is advisory.
    #[test]
    fn every_fence_refuses_independently() {
        // Presented a credential: must authenticate or fail, never silently
        // degrade to a restricted session (an expired token is not a lock
        // screen).
        assert!(!allowed(true, true, true));
        // Not an appliance.
        assert!(!allowed(false, false, true));
        // Not sitting at the machine.
        assert!(!allowed(false, true, false));
    }

    /// The blanket case worth stating once: off-appliance, NOTHING admits a
    /// pre-auth session — not loopback, not a credential-less frame.
    #[test]
    fn off_appliance_nothing_admits_a_pre_auth_session() {
        for &credential in &[true, false] {
            for &loopback in &[true, false] {
                assert!(
                    !allowed(credential, false, loopback),
                    "credential={credential} loopback={loopback}"
                );
            }
        }
    }

    /// The restricted context is the lowest role in the system, bound to no
    /// agent, and does not impersonate a real account — so a hole in the
    /// dispatch-top allowlist could never mean "full admin", and audit rows
    /// never claim a person did this.
    #[test]
    fn pre_auth_context_is_least_privilege_and_honestly_named() {
        let ctx = pre_auth_context();
        assert_eq!(ctx.role, duduclaw_auth::UserRole::Employee);
        assert!(!ctx.is_admin());
        assert!(ctx.agent_access.is_empty());
        assert!(!ctx.must_change_password);
        assert_ne!(ctx.user_id, UserContext::admin_fallback().user_id);
        assert_ne!(ctx.email, "admin@local");
    }

    /// The handshake fence and the RPC fence must read loopback the same way
    /// — including the IPv4-mapped IPv6 form a dual-stack listener reports.
    /// Two implementations that disagree would let one of them be bypassed.
    #[test]
    fn handshake_and_rpc_share_one_loopback_authority() {
        use std::net::IpAddr;
        for (raw, expected) in [
            ("127.0.0.1", true),
            ("::1", true),
            ("::ffff:127.0.0.1", true),
            ("192.168.1.10", false),
            ("::ffff:192.168.1.10", false),
        ] {
            let ip: IpAddr = raw.parse().unwrap();
            assert_eq!(crate::power_local::ip_is_loopback(ip), expected, "{raw}");
        }
    }
}

/// Process-wide A2A signer, initialized once from the on-disk key (generating it
/// on first use). `None` means key load/generation failed; card endpoints
/// refuse to serve an unsigned replacement. A warning is logged once.
fn a2a_signer() -> Option<&'static crate::a2a_signing::A2aSigner> {
    use std::sync::OnceLock;
    static SIGNER: OnceLock<Option<crate::a2a_signing::A2aSigner>> = OnceLock::new();
    SIGNER
        .get_or_init(|| {
            let path = crate::a2a_signing::default_key_path();
            match crate::a2a_signing::A2aSigner::load_or_generate(&path) {
                Ok((signer, generated)) => {
                    if generated {
                        info!(
                            "已生成 A2A Agent Card 簽章金鑰（{}），公鑰指紋 {}",
                            path.display(),
                            signer.fingerprint()
                        );
                    }
                    Some(signer)
                }
                Err(e) => {
                    warn!("A2A 簽章金鑰不可用，暫停提供 Agent Card：{e}");
                    None
                }
            }
        })
        .as_ref()
}

/// JWKS endpoint advertising the A2A signing public key (RFC 8037 OKP/Ed25519).
/// Empty key set when no signer is available.
async fn well_known_jwks() -> axum::Json<serde_json::Value> {
    match a2a_signer() {
        Some(signer) => axum::Json(signer.jwks()),
        None => axum::Json(serde_json::json!({ "keys": [] })),
    }
}

#[cfg(test)]
mod shutdown_sequence_tests {
    //! W3-4 debt: `InferenceEngine::flush_shadow_observations` existed with
    //! zero call sites, so a detached UCCI LocalStrong shadow that was still
    //! generating at exit simply lost its calibration row.

    const SRC: &str = include_str!("server.rs");

    /// `include_str!` hands back the bytes as checked out — with CRLF line
    /// endings on a Windows runner that has `core.autocrlf` on — so any
    /// pattern that spans a line break must search a normalised copy
    /// (2026-09-29: `shadow_flush_is_bounded_and_warn_only` failed only on
    /// the Windows CI leg for exactly this reason).
    fn src() -> String {
        SRC.replace("\r\n", "\n")
    }

    const PREDICTION_FLUSH: &str = "bounded_step(\"prediction engine flush\"";
    const SHADOW_FLUSH: &str = "crate::claude_runner::flush_inference_shadow_observations()";
    // The flush chain hands over to axum's connection drain by firing this
    // oneshot; every state flush has to sit before it. (Until 2026-09-29 the
    // last flush-chain step was the PTY-pool worker-supervisor shutdown; that
    // subsystem was removed in the feature audit — S1-B/D4 — so the drain
    // handover is now the boundary.)
    const DRAIN_HANDOVER: &str = "drain_started_tx.send(())";

    /// Structural, because the shutdown future lives inside `start_server`'s
    /// several-thousand-line body and cannot be driven from a unit test.
    /// Order is the point: flushing before the prediction engine would race
    /// the engine's own state, and flushing after the drain handover would
    /// let the process exit while a calibration row is still being written.
    #[test]
    fn shadow_flush_is_sequenced_between_prediction_flush_and_drain_handover() {
        let prediction = src()
            .find(PREDICTION_FLUSH)
            .expect("the prediction-engine flush step must still exist");
        let shadow = src()
            .find(SHADOW_FLUSH)
            .expect("the UCCI shadow flush must be wired into graceful shutdown");
        let handover = src()
            .find(DRAIN_HANDOVER)
            .expect("the flush chain must still hand over to the connection drain");
        assert!(
            prediction < shadow,
            "the shadow flush must come after the prediction-engine flush"
        );
        assert!(
            shadow < handover,
            "the shadow flush must come before the drain handover"
        );
    }

    /// The step must stay bounded: a wedged local generation cannot be
    /// allowed to hold the process open through a restart.
    #[test]
    fn shadow_flush_is_bounded_and_warn_only() {
        let step = src()
            .find("bounded_step(\n            \"UCCI shadow observation flush\",\n            5,")
            .or_else(|| src().find("bounded_step(\"UCCI shadow observation flush\", 5,"));
        assert!(
            step.is_some(),
            "the shadow flush must go through `bounded_step` with a 5s bound"
        );
    }
}

#[cfg(test)]
#[path = "server_workflow_fixture.rs"]
mod server_workflow_fixture;

/// Resident workflow sweep every 60 s: resumes runs whose decision arrived or
/// expired, re-wakes runs nobody owns and delivers outbox rows. A decision's
/// own resume is written in the decision transaction; expiry is not an event,
/// so only this sweep notices it.
fn spawn_workflow_sweep(home_dir: std::path::PathBuf) {
    tokio::spawn(async move {
        let mut service: Option<crate::workflow::WorkflowService> = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            if !home_dir.join("workflow.db").exists() {
                continue;
            }
            if service.is_none() {
                let opened = (|| {
                    let store = Arc::new(crate::workflow::WorkflowStore::open(&home_dir)?);
                    let broker = Arc::new(crate::approval::ApprovalBroker::open(&home_dir)?);
                    let binary = std::env::current_exe().map_err(|e| e.to_string())?;
                    crate::workflow::WorkflowService::new(home_dir.clone(), binary, store, broker)
                })();
                match opened {
                    Ok(s) => service = Some(s),
                    Err(e) => {
                        warn!(error = %e, "workflow sweep unavailable");
                        continue;
                    }
                }
            }
            if let Some(service) = &service {
                let report = service.sweep().await;
                for error in &report.errors {
                    warn!(error = %error, "workflow sweep item not reconciled");
                }
                if report.resumed + report.requeued + report.outbox_delivered > 0 {
                    info!(?report, "workflow sweep woke runs");
                }
            }
        }
    });
}

/// Boot-only: fail closed on workflow projections, routines and queue handoffs
/// left by a previous process. Never enables a routine or advances a projection.
async fn reconcile_workflows_on_boot(home_dir: &std::path::Path) {
    if !home_dir.join("workflow.db").exists() {
        return;
    }
    let service = (|| {
        let store = Arc::new(crate::workflow::WorkflowStore::open(home_dir)?);
        let broker = Arc::new(crate::approval::ApprovalBroker::open(home_dir)?);
        let binary = std::env::current_exe().map_err(|e| e.to_string())?;
        crate::workflow::WorkflowService::new(home_dir.to_path_buf(), binary, store, broker)
    })();
    match service {
        Ok(service) => match service.reconcile_on_boot().await {
            Ok(report) => {
                for error in &report.errors {
                    warn!(error = %error, "workflow outbox row not reconciled at boot");
                }
                info!(?report, "workflow boot reconciliation finished");
            }
            Err(e) => warn!(error = %e, "workflow boot reconciliation failed"),
        },
        Err(e) => warn!(error = %e, "workflow boot reconciliation unavailable"),
    }
}

#[cfg(test)]
mod live_events_socket_tests {
    use super::*;
    include!("server_receipt_handoff_tests.rs");
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    // Argon2 hashes recovery codes in debug builds, which can be slow under CI load.
    const SOCKET_FRAME_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

    type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    async fn next_json(client: &mut Client) -> Value {
        tokio::time::timeout(SOCKET_FRAME_DEADLINE, async {
            loop {
                match client.next().await.expect("socket open").expect("valid frame") {
                    ClientMessage::Text(text) => return serde_json::from_str(&text).unwrap(),
                    ClientMessage::Ping(data) => client.send(ClientMessage::Pong(data)).await.unwrap(),
                    other => panic!("unexpected frame: {other:?}"),
                }
            }
        }).await.expect("socket frame deadline")
    }

    // Observe the real socket task, including panics, and inject output that
    // already passed authorization to exercise the final-delivery race.
    pub(super) type PushPause = (tokio::sync::oneshot::Sender<bool>, tokio::sync::oneshot::Receiver<()>);
    pub(super) type SharedPushPause = Arc<std::sync::Mutex<Option<PushPause>>>;
    pub(super) type SharedUnsubscribeAfterStage = Arc<std::sync::Mutex<Option<crate::live_events::RunSelector>>>;
    pub(super) struct SocketProbe {
        pub(super) steps: tokio::sync::mpsc::Sender<crate::live_events::ReadyRunStep>,
        pub(super) identity: tokio::sync::watch::Receiver<(u64, UserContext)>,
        pub(super) subscriptions: crate::live_events::RunSubscriptions,
        pub(super) events: broadcast::Sender<Arc<crate::handlers::PreparedPush>>,
        pub(super) push_pause: SharedPushPause,
        pub(super) handover_pause: SharedPushPause,
        pub(super) receipt_pause: SharedPushPause,
        pub(super) unsubscribe_after_stage: SharedUnsubscribeAfterStage,
    }
    pub(super) struct SocketTestHooks {
        pub(super) ready: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<SocketProbe>>>,
        pub(super) checked: tokio::sync::mpsc::UnboundedSender<(bool, bool, bool)>,
        pub(super) push_pause: SharedPushPause,
        pub(super) handover_pause: SharedPushPause,
        pub(super) receipt_pause: SharedPushPause,
        pub(super) unsubscribe_after_stage: SharedUnsubscribeAfterStage,
    }
    tokio::task_local! {
        pub(super) static SOCKET_TEST_HOOKS: SocketTestHooks;
    }

    struct MfaSocket {
        _home: Arc<tempfile::TempDir>,
        state: Arc<AppState>,
        user: duduclaw_auth::User,
        ctx: UserContext,
        client: Client,
        probe: SocketProbe,
        checked: tokio::sync::mpsc::UnboundedReceiver<(bool, bool, bool)>,
        done: tokio::sync::oneshot::Receiver<Result<(), tokio::task::JoinError>>,
        server: tokio::task::JoinHandle<()>,
    }
    impl Drop for MfaSocket {
        fn drop(&mut self) { self.server.abort(); }
    }
    impl MfaSocket {
        async fn new() -> Self {
            Self::new_with_role(duduclaw_auth::UserRole::Admin).await
        }
        async fn new_with_role(role: duduclaw_auth::UserRole) -> Self {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join("config.toml"), "[auth]\nmfa_enforced=false\n").unwrap();
            let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
            let user = db.create_user(&format!("socket-{}@example.test", uuid::Uuid::new_v4()), "Socket", "password-test", role).unwrap();
            let jwt = Arc::new(JwtConfig::new(b"live-events-test-secret-32-bytes!!"));
            let handler = MethodHandler::new(home.path().to_path_buf()).await;
            handler.set_user_db(db.clone(), jwt.clone()).await;
            handler.set_edition_override(Some(duduclaw_core::EditionProfile::Enterprise)).await;
            let (tx, _) = broadcast::channel(4);
            let (event_tx, _) = broadcast::channel(4);
            let state = Arc::new(AppState {
                auth: AuthManager::new(None), handler: Arc::new(handler), tx, event_tx,
                prepared_events: Default::default(), user_db: db, jwt_config: jwt,
                otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(home.path().to_path_buf(), reqwest::Client::new())),
                home_dir: home.path().to_path_buf(),
            });
            Self::connect(Arc::new(home), state, user).await
        }
        async fn connect(home: Arc<tempfile::TempDir>, state: Arc<AppState>, user: duduclaw_auth::User) -> Self {
            let token = crate::auth_config::issue_test_access_token(&state.user_db, &state.jwt_config, &user, &[]);
            let ctx = authenticate_jwt(&state, &token).unwrap();
            Self::connect_credential(home, state, user, json!({"jwt":token}), ctx).await
        }
        async fn connect_credential(home: Arc<tempfile::TempDir>, state: Arc<AppState>, user: duduclaw_auth::User,
            params: Value, ctx: UserContext) -> Self {
            let (ready_tx, ready) = tokio::sync::oneshot::channel();
            let (checked_tx, checked) = tokio::sync::mpsc::unbounded_channel();
            let (done_tx, done) = tokio::sync::oneshot::channel();
            let hooks = Arc::new(std::sync::Mutex::new(Some((SocketTestHooks {
                ready: std::sync::Mutex::new(Some(ready_tx)), checked: checked_tx,
                push_pause: Default::default(), handover_pause: Default::default(),
                receipt_pause: Default::default(),
                unsubscribe_after_stage: Arc::default(),
            }, done_tx))));
            let socket_state = state.clone();
            let app = Router::new().route("/ws", get(move |ws: WebSocketUpgrade| {
                let state = socket_state.clone();
                let hooks = hooks.clone();
                async move {
                    ws.on_upgrade(move |socket| async move {
                        let (hooks, done) = hooks.lock().unwrap().take().unwrap();
                        let result = tokio::spawn(SOCKET_TEST_HOOKS.scope(hooks,
                            handle_socket(socket, state, "127.0.0.1:12345".parse().unwrap()))).await;
                        let _ = done.send(result);
                    })
                }
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
            let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
            client.send(ClientMessage::Text(json!({"type":"req","id":"connect","method":"connect","params":params}).to_string().into())).await.unwrap();
            assert_eq!(next_json(&mut client).await["ok"], true);
            let probe = tokio::time::timeout(std::time::Duration::from_secs(5), ready).await.unwrap().unwrap();
            probe.subscriptions.update(crate::live_events::RunSelector::Run("test-run".into()), true).unwrap();
            let mut fixture = Self { _home: home, state, user, ctx, client, probe, checked, done, server };
            fixture.check((true, false, true)).await;
            // Drain the initial heartbeat so silence assertions include every frame.
            assert!(matches!(fixture.client.next().await.unwrap().unwrap(), ClientMessage::Ping(_)));
            fixture.client.send(ClientMessage::Pong(vec![].into())).await.unwrap();
            fixture
        }
        async fn other_connection(&self) -> Self {
            let user = self.state.user_db.get_user(&self.user.id).unwrap().unwrap();
            Self::connect(self._home.clone(), self.state.clone(), user).await
        }
        async fn rpc(&mut self, method: &str, params: Value) -> Value {
            self.client.send(ClientMessage::Text(json!({"type":"req","id":method,"method":method,"params":params})
                .to_string().into())).await.unwrap();
            let response = next_json(&mut self.client).await;
            assert_eq!(response["id"], method, "unexpected frame before RPC response: {response}");
            response
        }
        async fn begin_enrollment(&mut self) -> Value {
            let response = self.rpc("mfa.enroll_begin", json!({"password":"password-test"})).await;
            assert_eq!(response["ok"], true, "enrollment begin failed: {response}");
            let begin = &response["payload"];
            json!({"enrollment_token":begin["enrollment_token"],"code":totp(begin["secret"].as_str().unwrap())})
        }
        async fn enroll(&mut self) -> Value {
            let params = self.begin_enrollment().await;
            let response = self.rpc("mfa.enroll_confirm", params).await;
            assert_eq!(response["ok"], true, "enrollment confirm failed: {response}");
            response["payload"].clone()
        }
        fn pause_next_push(&self) -> (tokio::sync::oneshot::Receiver<bool>, tokio::sync::oneshot::Sender<()>) {
            let (filtered_tx, filtered) = tokio::sync::oneshot::channel();
            let (release, release_rx) = tokio::sync::oneshot::channel();
            *self.probe.push_pause.lock().unwrap() = Some((filtered_tx, release_rx));
            (filtered, release)
        }
        async fn subscribe_real_run(&mut self) -> String {
            let store = crate::run_steps::shared_store(&self.state.home_dir).unwrap();
            let id = store.record_dispatch_run("sales", "dispatch", "2026-10-31T00:00:00Z",
                "2026-10-31T00:01:00Z", "completed", "test prompt", "", &[]).unwrap();
            let run = format!("dispatch:{id}");
            let response = self.rpc("runs.subscribe", json!({"run_id":run})).await;
            assert_eq!(response["ok"], true, "run subscription failed: {response}");
            run
        }
        async fn published_step(&mut self, run: &str, seq: u64) {
            // Exercise BOTH real authorizers, rather than the ready-queue
            // injection used by the final-delivery-only tests below.
            crate::live_events::publish_step(&self.state.home_dir, "sales", run, "Read", "started");
            let step = next_json(&mut self.client).await;
            assert_eq!(step["event"], "run.step");
            assert_eq!(step["payload"]["run_id"], run);
            assert_eq!(step["seq"], seq);
        }
        async fn check(&mut self, expected: (bool, bool, bool)) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if self.checked.recv().await.expect("socket task still running") == expected { break; }
                }
            }).await.expect("socket gate deadline");
        }
        async fn event(&self, id: u64) {
            self.named_event("system.status_changed", id).await;
        }
        async fn identity_event(&self, id: u64) {
            // Agent rules always re-read identity, bypassing the TTL cache.
            self.named_event("agent.status_changed", id).await;
        }
        async fn named_event(&self, name: &str, id: u64) {
            let line = serde_json::to_string(&WsFrame::event(name, json!({"id":id,"agent_id":"sales"}))).unwrap();
            let frame = crate::handlers::PreparedPush::prepare(self.state.home_dir.clone(), line).await.unwrap();
            assert!(self.probe.events.send(Arc::new(frame)).is_ok(), "socket event receiver alive");
        }
        async fn step(&self) {
            let revision = self.probe.identity.borrow().0;
            self.probe.steps.send(crate::live_events::ReadyRunStep {
                revision,
                step: crate::live_events::RunStep {
                    agent_id: "sales".into(), run_id: "test-run".into(), tool: "Read".into(), phase: "started",
                },
            }).await.unwrap();
        }
        async fn silent(&mut self) {
            assert!(tokio::time::timeout(std::time::Duration::from_millis(100), self.client.next()).await.is_err(),
                "paused socket delivered a frame or closed");
        }
        async fn finish(&mut self) {
            self.client.close(None).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.done).await
                .expect("socket task termination").expect("task monitor alive").expect("socket task must not panic");
        }
    }

    #[tokio::test]
    async fn member_key_open_ws_rechecks_every_call_and_heartbeat() {
        for reason in ["revoke", "expiry", "epoch", "admin", "switch"] {
            let base = MfaSocket::new().await;
            std::fs::write(base._home.path().join("config.toml"), "[member_api_keys]\nenabled=true\n").unwrap();
            let user = base.state.user_db.create_user("member@socket.test", "Member", "password-test", duduclaw_auth::UserRole::Employee).unwrap();
            let key = base.state.user_db.member_key_create(&user.id, "x", 1, user.credential_epoch, false, &[]).unwrap();
            let ctx = crate::member_keys::authenticate(base._home.path(), &base.state.user_db, &key.secret).unwrap();
            let mut socket = MfaSocket::connect_credential(base._home.clone(), base.state.clone(), user.clone(), json!({"member_key":key.secret}), ctx.clone()).await;
            assert_eq!(socket.rpc("users.me", json!({})).await["ok"], true);
            match reason {
                "revoke" => base.state.user_db.member_key_revoke_own(&user.id, &key.info.id).unwrap(),
                "epoch" => { base.state.user_db.mfa_operator_reset(&user.email).unwrap(); },
                "switch" => std::fs::write(base._home.path().join("config.toml"), "[member_api_keys]\nenabled=false").unwrap(),
                cause => {
                    let db = rusqlite::Connection::open(base._home.path().join("users.db")).unwrap();
                    if cause == "expiry" { db.execute("UPDATE member_api_keys SET expires_at='2000-01-01T00:00:00Z'", []).unwrap(); }
                    else { db.execute("UPDATE users SET role='admin' WHERE id=?1", [&user.id]).unwrap(); }
                }
            }
            assert_eq!(server_mfa::socket_validity(&base.state, &ctx, None, false, true).await,
                crate::handlers::live_context::SocketValidity::Revoked);
            let _ = socket.client.send(ClientMessage::Text(json!({"type":"req","id":"after","method":"users.me","params":{}}).to_string().into())).await;
            tokio::time::timeout(SOCKET_FRAME_DEADLINE, async {
                loop {
                    match socket.client.next().await {
                        None | Some(Err(_)) | Some(Ok(ClientMessage::Close(_))) => break,
                        Some(Ok(ClientMessage::Ping(data))) => { let _ = socket.client.send(ClientMessage::Pong(data)).await; }
                        other => panic!("invalid member socket delivered data: {other:?}"),
                    }
                }
            }).await.unwrap();
        }
    }

    fn totp(secret: &str) -> String {
        use hmac::{Hmac, Mac};
        let mut bytes = Vec::new();
        let (mut acc, mut bits) = (0u32, 0);
        for c in secret.bytes() {
            let v = if c.is_ascii_uppercase() { c - b'A' } else { c - b'2' + 26 };
            acc = (acc << 5) | v as u32;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                bytes.push((acc >> bits) as u8);
            }
        }
        let mut mac = Hmac::<sha1::Sha1>::new_from_slice(&bytes).unwrap();
        mac.update(&((chrono::Utc::now().timestamp() / 30) as u64).to_be_bytes());
        let hash = mac.finalize().into_bytes();
        let offset = (hash[19] & 15) as usize;
        let value = u32::from_be_bytes(hash[offset..offset + 4].try_into().unwrap()) & 0x7fff_ffff;
        format!("{:06}", value % 1_000_000)
    }

    #[tokio::test]
    async fn mfa_live_events_enroll_and_disable_keep_events_and_both_run_authorizers_current() {
        let mut f = MfaSocket::new().await;
        let run = f.subscribe_real_run().await;
        f.identity_event(0).await;
        assert_eq!(next_json(&mut f.client).await["seq"], 1);
        f.published_step(&run, 2).await;
        let mut codes = Value::Null;
        for (method, seq) in [("mfa.enroll_confirm", 3), ("mfa.disable", 5)] {
            let mut other = f.other_connection().await;
            let params = if method == "mfa.enroll_confirm" {
                f.begin_enrollment().await
            } else { json!({"password":"password-test","code":codes[0]}) };
            let old_ctx = f.probe.identity.borrow().1.clone();
            let mut old_gate = crate::handlers::PushGate::new(&f.state.home_dir, &old_ctx, false);
            let response = f.rpc(method, params).await;
            assert_eq!(response["ok"], true, "handover failed: {response}");
            if method == "mfa.enroll_confirm" { codes = response["payload"]["recovery_codes"].clone(); }
            let identity_line = serde_json::to_string(&WsFrame::event("agent.status_changed", json!({"agent_id":"sales"}))).unwrap();
            assert!(old_gate.filter(&identity_line).is_none(), "retired epoch must refuse this event");
            // Neither authorizer may keep the original epoch. This fails
            // independently of the broadcast gate if either copy is stale.
            f.published_step(&run, seq).await;
            f.identity_event(seq).await;
            let event = next_json(&mut f.client).await;
            assert_eq!(event["event"], "agent.status_changed");
            assert_eq!(event["payload"]["id"], seq);
            assert_eq!(event["seq"], seq + 1);
            other.client.send(ClientMessage::Text(json!({"type":"req","id":"retired","method":"mfa.status","params":{}})
                .to_string().into())).await.unwrap();
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), other.client.next())
                .await.unwrap().unwrap().unwrap();
            assert!(matches!(frame, ClientMessage::Close(_)), "other connection survived: {frame:?}");
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut other.done).await
                .expect("other socket termination").expect("task monitor alive").expect("other socket must not panic");
        }
        f.silent().await;
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_handover_reauthorizes_in_flight_push_and_restores_gate() {
        let mut f = MfaSocket::new().await;
        let mut codes = Value::Null;
        let mut seq = 0;
        for method in ["mfa.enroll_confirm", "mfa.disable"] {
            let params = if method == "mfa.enroll_confirm" {
                f.begin_enrollment().await
            } else { json!({"password":"password-test","code":codes[0]}) };
            let (filtered, release) = f.pause_next_push();
            f.identity_event(99).await;
            assert!(tokio::time::timeout(std::time::Duration::from_secs(5), filtered).await.unwrap().unwrap());
            let response = f.rpc(method, params).await;
            assert_eq!(response["ok"], true, "handover failed: {response}");
            if method == "mfa.enroll_confirm" { codes = response["payload"]["recovery_codes"].clone(); }
            let _ = release.send(());
            let event = next_json(&mut f.client).await;
            assert_eq!(event["event"], "agent.status_changed");
            assert_eq!(event["payload"]["id"], 99);
            assert_eq!(event["seq"], seq + 1);
            // A stale gate refuses Agent events after its epoch is retired.
            // No loss notice or duplicate is allowed before or after this.
            f.identity_event(2).await;
            let event = next_json(&mut f.client).await;
            assert_eq!(event["event"], "agent.status_changed");
            assert_eq!(event["payload"]["id"], 2);
            assert_eq!(event["seq"], seq + 2);
            seq += 2;
            f.silent().await;
        }
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_handover_refused_in_flight_push_is_silent() {
        let mut f = MfaSocket::new().await;
        let params = f.begin_enrollment().await;
        let (filtered, release) = f.pause_next_push();
        // Identity-checked transcript, refused even to an Admin when owned
        // by someone else. Preparing it must not produce a loss signal.
        f.named_event("auth.cli_login.output", 99).await;
        assert!(!tokio::time::timeout(std::time::Duration::from_secs(5), filtered).await.unwrap().unwrap());
        assert_eq!(f.rpc("mfa.enroll_confirm", params).await["ok"], true);
        let _ = release.send(());
        f.silent().await;
        f.identity_event(1).await;
        let event = next_json(&mut f.client).await;
        assert_eq!(event["event"], "agent.status_changed");
        assert_eq!(event["payload"]["id"], 1);
        assert_eq!(event["seq"], 1);
        f.silent().await;
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_handover_revoked_in_flight_push_is_silent() {
        // Admins bypass bindings. Connect as an Employee so this reader depends on
        // the sales binding before the old gate authorizes the identity-checked Agent event.
        let mut f = MfaSocket::new_with_role(duduclaw_auth::UserRole::Employee).await;
        f.state.user_db.bind_agent(&f.user.id, "sales", duduclaw_auth::AccessLevel::Viewer).unwrap();
        let params = f.begin_enrollment().await;
        f.event(0).await;
        assert_eq!(next_json(&mut f.client).await["seq"], 1);
        let (filtered, release) = f.pause_next_push();
        f.identity_event(99).await;
        assert!(tokio::time::timeout(std::time::Duration::from_secs(5), filtered).await.unwrap().unwrap(),
            "old gate must have allowed the held event before permission revocation");
        f.state.user_db.unbind_agent(&f.user.id, "sales").unwrap();
        // Agent events always re-read identity and bindings, bypassing the TTL.
        assert_eq!(f.rpc("mfa.enroll_confirm", params).await["ok"], true);
        let _ = release.send(());
        f.event(2).await;
        // This must be the first frame after handover: neither the now-forbidden
        // event nor a loss notice may escape or consume a sequence number.
        let event = next_json(&mut f.client).await;
        assert_eq!(event["event"], "system.status_changed");
        assert_eq!(event["payload"]["id"], 2);
        assert_eq!(event["seq"], 2);
        f.silent().await;
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_handover_drops_ready_old_revision_with_one_loss() {
        let mut f = MfaSocket::new().await;
        let run = f.subscribe_real_run().await;
        let params = f.begin_enrollment().await;
        f.identity_event(0).await;
        assert_eq!(next_json(&mut f.client).await["seq"], 1);
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        *f.probe.handover_pause.lock().unwrap() = Some((entered_tx, release_rx));
        f.client.send(ClientMessage::Text(json!({"type":"req","id":"handover","method":"mfa.enroll_confirm","params":params})
            .to_string().into())).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), entered).await.unwrap().unwrap();
        // The handover hook receives the fully authorized step before release.
        crate::live_events::publish_step(&f.state.home_dir, "sales", &run, "Read", "started");
        release.send(()).unwrap();
        let response = next_json(&mut f.client).await;
        assert_eq!(response["id"], "handover");
        assert_eq!(response["ok"], true);
        let lost = next_json(&mut f.client).await;
        assert_eq!(lost["event"], "events_lost");
        assert_eq!(lost["seq"], 2);
        f.identity_event(3).await;
        let event = next_json(&mut f.client).await;
        assert_eq!(event["event"], "agent.status_changed");
        assert_eq!(event["seq"], 3);
        f.published_step(&run, 4).await;
        f.silent().await;
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_handover_unsubscribed_old_revision_is_silent() {
        let mut f = MfaSocket::new().await;
        let run = f.subscribe_real_run().await;
        let params = f.begin_enrollment().await;
        f.identity_event(0).await;
        assert_eq!(next_json(&mut f.client).await["seq"], 1);
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        *f.probe.handover_pause.lock().unwrap() = Some((entered_tx, release_rx));
        f.client.send(ClientMessage::Text(json!({"type":"req","id":"handover","method":"mfa.enroll_confirm","params":params})
            .to_string().into())).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), entered).await.unwrap().unwrap();
        // The hook waits until authorization is complete and the step is staged,
        // then unsubscribes before the handover commits.
        crate::live_events::publish_step(&f.state.home_dir, "sales", &run, "Read", "started");
        *f.probe.unsubscribe_after_stage.lock().unwrap() = Some(crate::live_events::RunSelector::Run(run));
        release.send(()).unwrap();
        let response = next_json(&mut f.client).await;
        assert_eq!(response["id"], "handover");
        assert_eq!(response["ok"], true);
        f.identity_event(2).await;
        let event = next_json(&mut f.client).await;
        assert_eq!(event["event"], "agent.status_changed");
        assert_eq!(event["payload"]["id"], 2);
        assert_eq!(event["seq"], 2);
        f.silent().await;
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_failed_handover_preserves_in_flight_push_and_run_identity() {
        let mut f = MfaSocket::new().await;
        let run = f.subscribe_real_run().await;
        let enrollment = f.enroll().await;
        let (filtered, release) = f.pause_next_push();
        f.identity_event(1).await;
        assert!(tokio::time::timeout(std::time::Duration::from_secs(5), filtered).await.unwrap().unwrap());
        let response = f.rpc("mfa.disable", json!({"password":"wrong-password","code":enrollment["recovery_codes"][0]})).await;
        assert_eq!(response["ok"], false);
        release.send(()).unwrap();
        let event = next_json(&mut f.client).await;
        assert_eq!(event["event"], "agent.status_changed");
        assert_eq!(event["payload"]["id"], 1);
        assert_eq!(event["seq"], 1);
        f.published_step(&run, 2).await;
        f.silent().await;
        f.finish().await;
    }

    #[tokio::test]
    async fn mfa_live_events_revoked_socket_closes_without_event_step_or_loss() {
        // Each output source must independently retire the socket; no
        // heartbeat or incoming request is allowed to mask a missing gate.
        for source in ["event", "step", "loss", "lagged", "pong"] {
            let mut f = MfaSocket::new().await;
            f.state.user_db.mfa_operator_reset(&f.user.email).unwrap();
            assert!(f.state.handler.socket_context(&f.ctx, true).await.is_err());
            match source {
                "event" => f.event(1).await,
                "step" => f.step().await,
                "loss" => f.probe.subscriptions.mark_authorized_loss_for_test(),
                "lagged" => {
                    let frame = Arc::new(crate::handlers::PreparedPush::prepare(f.state.home_dir.clone(),
                        serde_json::to_string(&WsFrame::event("system.status_changed", json!({}))).unwrap()).await.unwrap());
                    for _ in 0..2048 { assert!(f.probe.events.send(frame.clone()).is_ok(), "socket event receiver alive"); }
                }
                "pong" => f.client.send(ClientMessage::Ping(vec![].into())).await.unwrap(),
                _ => unreachable!(),
            }
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), f.client.next()).await.unwrap().unwrap().unwrap();
            assert!(matches!(frame, ClientMessage::Close(_)), "{source} escaped revocation: {frame:?}");
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut f.done).await
                .expect("socket termination").expect("task monitor alive").expect("socket task must not panic");
        }
    }

    #[tokio::test]
    async fn mfa_live_events_pause_two_events_and_step_then_recover_once_with_contiguous_sequence() {
        for heartbeat_recovery in [false, true] {
            let mut f = MfaSocket::new().await;
            f.event(0).await;
            let baseline = next_json(&mut f.client).await;
            assert_eq!(baseline["seq"], 1);
            let raw = rusqlite::Connection::open(f.state.home_dir.join("users.db")).unwrap();
            raw.execute("ALTER TABLE auth_meta RENAME TO saved_auth_meta", []).unwrap();
            assert!(f.state.handler.socket_context(&f.ctx, true).await.is_err());
            // Waiting for both observations proves the second event reached
            // the arm (and that the first drop restored event_gate).
            for id in 1..=2 {
                f.event(id).await;
                f.check((false, true, false)).await;
            }
            f.step().await;
            f.check((false, true, false)).await;
            f.probe.subscriptions.mark_authorized_loss_for_test();
            f.check((false, false, false)).await;
            f.silent().await;
            raw.execute("ALTER TABLE saved_auth_meta RENAME TO auth_meta", []).unwrap();
            if heartbeat_recovery {
                // Idle recovery must report loss without another event/RPC.
                tokio::time::pause();
                tokio::time::advance(std::time::Duration::from_secs(30)).await;
                tokio::time::resume();
                f.check((true, false, true)).await;
            } else {
                f.event(3).await;
            }
            let lost = next_json(&mut f.client).await;
            assert_eq!(lost["event"], "events_lost");
            assert_eq!(lost["seq"], 2);
            if heartbeat_recovery { f.event(3).await; }
            let normal = next_json(&mut f.client).await;
            assert_eq!(normal["event"], "system.status_changed");
            assert_eq!(normal["payload"]["id"], 3);
            assert_eq!(normal["seq"], 3);
            f.step().await;
            let step = next_json(&mut f.client).await;
            assert_eq!(step["event"], "run.step");
            assert_eq!(step["seq"], 4);
            f.silent().await;
            f.finish().await;
        }
    }

    #[tokio::test]
    async fn activity_subscribe_filters_per_connection_employee_access() {
        let mut allowed = MfaSocket::new_with_role(duduclaw_auth::UserRole::Employee).await;
        allowed.state.user_db.bind_agent(&allowed.user.id, "sales",
            duduclaw_auth::AccessLevel::Viewer).unwrap();
        let user = allowed.state.user_db.create_user("unbound@example.test", "Unbound",
            "password-test", duduclaw_auth::UserRole::Employee).unwrap();
        let mut denied = MfaSocket::connect(allowed._home.clone(), allowed.state.clone(), user).await;
        for connection in [&mut allowed, &mut denied] {
            assert_eq!(connection.rpc("activity.subscribe", json!({})).await["ok"], true);
        }

        let activity = json!({"id":"activity-sales", "agent_id":"sales", "summary":"Sales activity"});
        for frame in [
            WsFrame::event("activity.new", activity.clone()),
            // An ordered, universally visible marker proves the denied socket
            // processed the activity without relying on a silence timeout.
            WsFrame::event("system.status_changed", json!({"id":"after-activity"})),
        ] {
            allowed.state.event_tx.send(serde_json::to_string(&frame).unwrap()).unwrap();
        }
        let received = next_json(&mut allowed.client).await;
        assert_eq!(received["event"], "activity.new");
        assert_eq!(received["payload"], activity);
        assert_eq!(received["seq"], 1);
        let marker = next_json(&mut allowed.client).await;
        assert_eq!(marker["event"], "system.status_changed");
        assert_eq!(marker["payload"]["id"], "after-activity");
        assert_eq!(marker["seq"], 2);
        let marker = next_json(&mut denied.client).await;
        assert_eq!(marker["event"], "system.status_changed");
        assert_eq!(marker["payload"]["id"], "after-activity");
        assert_eq!(marker["seq"], 1, "denied activity must not consume a sequence number");
        allowed.finish().await;
        denied.finish().await;
    }

    #[tokio::test]
    async fn broker_database_bridge_reaches_ws_with_filtered_sequence_and_loss() {
        let home = tempfile::tempdir().unwrap();
        // Model a booted home with MFA disabled before accepting a system peer.
        std::fs::write(home.path().join("config.toml"), "[auth]\nmfa_enforced=false\n").unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        assert_eq!(crate::mfa::enforced(home.path(), true), Ok(false));
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(1024);
        handler.set_event_tx(event_tx.clone()).await;
        let state = Arc::new(AppState {
            auth: AuthManager::new(None), handler: Arc::new(handler), tx, event_tx: event_tx.clone(),
            prepared_events: Default::default(),
            user_db: Arc::new(UserDb::new(&home.path().join("users.db")).unwrap()),
            jwt_config: Arc::new(JwtConfig::new(b"live-events-test-secret-32-bytes!!")),
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(home.path().to_path_buf(), reqwest::Client::new())),
            home_dir: home.path().to_path_buf(),
        });
        let app = Router::new().route("/ws", get(ws_handler)).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        client.send(ClientMessage::Text(json!({"type":"req","id":"connect","method":"connect","params":{}}).to_string().into())).await.unwrap();
        let connected = next_json(&mut client).await;
        assert_eq!(connected["payload"]["boot_id"], crate::live_events::boot_id());
        // A forbidden run broadcast consumes no per-connection sequence.
        event_tx.send(serde_json::to_string(&WsFrame::event("run.step", json!({"secret":"must not escape"}))).unwrap()).unwrap();

        // Independently opened broker models mcp-server: SQLite is its only
        // link to this gateway, no handler or sender is passed to it.
        let employee_broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
        let id = employee_broker.request("sales", "goal_kickoff", "secret prompt",
            json!({"token":"secret token"}), 300).await.unwrap();
        let bus = crate::events_store::EventBusStore::open(home.path()).unwrap();
        let rows = bus.fetch_since(0, 100).await.unwrap();
        // Drive the production bridge transform deterministically (the
        // production poller's two-second scheduling is not exercised here).
        for row in rows {
            if let Some(frame) = crate::dashboard_feedback::dashboard_push_frame(home.path(), &row.event, &row.payload).await {
                event_tx.send(frame).unwrap();
            }
        }
        let event = next_json(&mut client).await;
        assert_eq!(event["event"], "approval.created");
        assert_eq!(event["payload"]["id"], id.as_str());
        assert_eq!(event["seq"], 1);
        assert_eq!(event["boot_id"], connected["payload"]["boot_id"]);
        assert!(!event.to_string().contains("secret"));

        // Current-thread runtime: this loop cannot schedule the socket reader
        // until it has overflowed the bounded broadcast receiver.
        for _ in 0..2048 {
            event_tx.send(serde_json::to_string(&WsFrame::event("system.status_changed", json!({}))).unwrap()).unwrap();
        }
        let lost = next_json(&mut client).await;
        assert_eq!(lost["event"], "events_lost");
        assert_eq!(lost["seq"], 2);
        assert_eq!(lost["payload"], json!({}));
        client.close(None).await.unwrap();
        server.abort();
    }
}

#[path = "server_mfa.rs"]
pub(crate) mod server_mfa;

#[cfg(test)]
mod tts_limit_tests {
    use super::*;

    #[test]
    fn refuses_31st_request_and_keeps_users_independent() {
        let mut limiter = TtsRateLimiter::default();
        let now = Instant::now();
        for _ in 0..30 { assert!(limiter.take("user-a", now)); }
        assert!(!limiter.take("user-a", now));
        assert!(limiter.take("user-b", now));
        assert!(limiter.take("user-a", now + std::time::Duration::from_secs(60)));
    }

    #[test]
    fn limiter_refuses_new_keys_at_capacity_without_evicting_active_users() {
        let mut limiter = TtsRateLimiter::default();
        let now = Instant::now();
        for id in 0..10_000 { assert!(limiter.take(&format!("user-{id}"), now)); }
        assert!(!limiter.take("extra", now));
        assert!(limiter.take("user-0", now));
        assert!(limiter.take("extra", now + std::time::Duration::from_secs(60)));
    }
}

#[path = "remembered_sessions.rs"]
mod remembered_sessions;

#[path = "server_mfa_email.rs"]
mod server_mfa_email;
#[path = "server_mfa_passkey.rs"]
pub(crate) mod server_mfa_passkey;

#[cfg(test)]
mod identity_key_startup_tests {
    use super::prepare_identity_key;

    #[test]
    fn initial_key_failure_aborts_gateway_preparation() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("identity.key")).unwrap();
        assert!(prepare_identity_key(home.path()).is_err());
    }

    #[test]
    fn missing_initialized_key_and_bad_policy_abort_gateway_preparation() {
        let home = tempfile::tempdir().unwrap();
        prepare_identity_key(home.path()).unwrap();
        std::fs::remove_file(home.path().join("identity.key")).unwrap();
        std::fs::write(home.path().join("config.toml"),
            "[delegation]\nrequire_identity_token = false\n").unwrap();
        assert!(prepare_identity_key(home.path()).is_err());
        let fresh = tempfile::tempdir().unwrap();
        std::fs::write(fresh.path().join("config.toml"),
            "[delegation]\nrequire_identity_token = 'false'\n").unwrap();
        assert!(prepare_identity_key(fresh.path()).is_err());
        assert!(!fresh.path().join("identity.key").exists());
    }
}

// RM-147: only normal session-bearing Dashboard JWTs, never admin tokens,
// member keys, channel OTPs or the authorization ticket itself.
fn google_authorization_caller(state: &AppState, headers: &axum::http::HeaderMap)
    -> Result<(String,String), axum::response::Response> {
    dashboard_ticket_caller(state, headers).map(|(ctx, session)| (ctx.user_id, session))
}
fn dashboard_ticket_caller(state: &AppState, headers: &axum::http::HeaderMap)
    -> Result<(UserContext,String), axum::response::Response> {
    let ctx = knowledge_caller(state, headers)?;
    let token = extract_bearer_token(headers).ok_or_else(|| axum::http::StatusCode::UNAUTHORIZED.into_response())?;
    let claims = state.jwt_config.verify_access_token(token)
        .map_err(|_| axum::http::StatusCode::UNAUTHORIZED.into_response())?;
    let session = claims.jti.filter(|s| uuid::Uuid::parse_str(s).is_ok())
        .ok_or_else(|| axum::http::StatusCode::UNAUTHORIZED.into_response())?;
    if uuid::Uuid::parse_str(&ctx.user_id).is_err() {
        return Err(axum::http::StatusCode::UNAUTHORIZED.into_response());
    }
    Ok((ctx,session))
}
async fn handle_google_authorization_preview(State(state): State<Arc<AppState>>, headers: axum::http::HeaderMap)
    -> axum::response::Response {
    use crate::google_authorization_requests::routes;
    if state.handler.resolve_edition_profile().await.is_personal() {
        return routes::private_response(axum::http::StatusCode::FORBIDDEN.into_response());
    }
    let response = match google_authorization_caller(&state,&headers) {
        Err(response)=>response,
        Ok((user,_))=> {
            let ticket=headers.get("x-google-authorization-ticket").and_then(|v|v.to_str().ok()).unwrap_or("");
            match routes::preview(&state.home_dir,&state.user_db,&user,ticket) {
                Ok(value)=>Json(value).into_response(),
                Err(_)=>(axum::http::StatusCode::FORBIDDEN,Json(serde_json::json!({"error":crate::google_authorization_requests::store::REFUSED}))).into_response(),
            }
        }
    };
    routes::private_response(response)
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleAuthorizationConfirmation {
    ticket: String,
    acknowledge_google_data: bool,
    confirm_shared_access: bool,
    #[serde(default)]
    acknowledge_write: bool,
}
async fn handle_google_authorization_confirm(State(state): State<Arc<AppState>>, headers: axum::http::HeaderMap,
    body: Result<Json<GoogleAuthorizationConfirmation>, axum::extract::rejection::JsonRejection>) -> axum::response::Response {
    use crate::google_authorization_requests::routes;
    if state.handler.resolve_edition_profile().await.is_personal() {
        return routes::private_response(axum::http::StatusCode::FORBIDDEN.into_response());
    }
    let response=match google_authorization_caller(&state,&headers) {
        Err(response)=>response,
        Ok((user,session))=> {
            let origin=headers.get(axum::http::header::ORIGIN).and_then(|v|v.to_str().ok()).unwrap_or("");
            let allowed=allowed_origins_snapshot();
            // A JSON-only POST, explicit bearer and verified Origin are all
            // required. Cookies or a preview GET never confirm anything.
            let origin_ok=routes::valid_origin(origin,&allowed);
            match body {
                Ok(Json(body)) if origin_ok => match routes::confirm(&state.home_dir,&state.user_db,&user,&session,
                    &body.ticket,origin,body.acknowledge_google_data,body.confirm_shared_access,body.acknowledge_write).await {
                    Ok(value)=>Json(value).into_response(),
                    Err(_)=>(axum::http::StatusCode::FORBIDDEN,Json(serde_json::json!({"error":crate::google_authorization_requests::store::REFUSED}))).into_response(),
                },
                _=>axum::http::StatusCode::FORBIDDEN.into_response(),
            }
        }
    };
    routes::private_response(response)
}

// RM-143: same JWT-only authentication as RM-147, plus a live Active Admin.
// No member-key dispatch, MCP surface, cookie or legacy system-token fallback.
fn approval_step_up_caller(state: &AppState, headers: &axum::http::HeaderMap)
    -> Result<(UserContext, String), crate::approval::chat_admin::step_up::Error> {
    use crate::approval::chat_admin::step_up::Error;
    let (ctx, session) = dashboard_ticket_caller(state, headers).map_err(|_| Error::unauthenticated())?;
    let _ = crate::approval::chat_admin::step_up::active_admin(&state.user_db, &ctx, &session)?;
    Ok((ctx, session))
}

async fn approval_step_up_env(state: &AppState)
    -> Result<crate::approval::decision_service::DecisionEnv, crate::approval::chat_admin::step_up::Error> {
    use crate::approval::chat_admin::step_up::Error;
    let home = state.home_dir.clone();
    let broker = tokio::task::spawn_blocking(move || crate::approval::ApprovalBroker::open(&home))
        .await.map_err(|_| Error::forbidden())?.map_err(|_| Error::forbidden())?;
    Ok(crate::approval::decision_service::DecisionEnv { home:state.home_dir.clone(),
        registry:Some(state.handler.registry().clone()), broker, users:Some(state.user_db.clone()) })
}

async fn handle_approval_step_up_preview(State(state): State<Arc<AppState>>, headers: axum::http::HeaderMap)
    -> axum::response::Response {
    use crate::approval::chat_admin::step_up::{self, routes};
    let result = async {
        let (ctx, session) = approval_step_up_caller(&state, &headers)?;
        let ticket = headers.get("x-approval-ticket").and_then(|v| v.to_str().ok()).unwrap_or("");
        let env = approval_step_up_env(&state).await?;
        routes::preview(&state.handler, &env, &ctx, &session, ticket).await
    }.await;
    step_up::response(match result { Ok(value) => Json(value).into_response(), Err(error) => error.into_response() })
}

async fn handle_approval_step_up_confirm(State(state): State<Arc<AppState>>, headers: axum::http::HeaderMap,
    body: Result<Json<crate::approval::chat_admin::step_up::routes::Decision>, axum::extract::rejection::JsonRejection>)
    -> axum::response::Response {
    use crate::approval::chat_admin::step_up::{self, routes, Error};
    let result = async {
        let (ctx, session) = approval_step_up_caller(&state, &headers)?;
        let origin = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !crate::google_authorization_requests::routes::valid_origin(origin, &allowed_origins_snapshot()) {
            return Err(Error::forbidden());
        }
        let Json(input) = body.map_err(|_| Error::invalid())?;
        let ticket = headers.get("x-approval-ticket").and_then(|v| v.to_str().ok()).unwrap_or("");
        let env = approval_step_up_env(&state).await?;
        routes::confirm(&env, &ctx, &session, ticket, input).await
    }.await;
    step_up::response(match result { Ok(value) => Json(value).into_response(), Err(error) => error.into_response() })
}

#[cfg(test)]
#[path = "server_approval_step_up_tests.rs"]
mod approval_step_up_tests;

#[cfg(test)]
#[path = "api_refresh_wp2_tests.rs"]
mod api_refresh_wp2_tests;
