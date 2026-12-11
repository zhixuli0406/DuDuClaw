//! `duduclaw license` subcommand — client-side license management.
//!
//! Wraps the OSS `duduclaw-license` crate with a friendly CLI surface:
//!
//!   activate <key>      Install a license key into ~/.duduclaw/license.json
//!   status              Show the active license tier, expiry, and gating
//!   refresh             Phone home to control-plane
//!   export              Print the current license as JSON (for transfer)
//!   import <path>       Import a license JSON file from disk
//!   deactivate          Remove the active license (revert to OpenSource)
//!   fingerprint         Print this machine's fingerprint
//!   installation-key    Print the MFA relay installation key fingerprint (SAS)
//!
//! Design notes:
//!
//! - When no license is installed the user is in OpenSource mode and the
//!   CLI must never error out. Most subcommands degrade gracefully.
//! - `activate` accepts the license either as a base64-encoded blob, a
//!   raw JSON string, or a path to a JSON file. We auto-detect.

use std::fs;
use std::path::PathBuf;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use clap::Subcommand;

use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_license::{
    CandidateSource, EMBEDDED_FEATURES_TOML, FeatureGate, FingerprintCandidate, FingerprintStrength, License, LicenseError, LicenseTier,
    fingerprint_candidates, fingerprint_is_hostname_only, generate_fingerprint, load_default,
    save_default, storage,
};

#[derive(Subcommand)]
pub enum LicenseCommands {
    /// Install a license key into `~/.duduclaw/license.json`.
    ///
    /// The argument can be:
    ///   - a base64-encoded license blob (one line),
    ///   - the raw JSON contents of a license,
    ///   - or a path to a license JSON file.
    ///
    /// Auto-detected — base64 first, then JSON, then path.
    Activate {
        /// License key (base64 / JSON / path)
        key: String,
    },

    /// Show the active license tier, expiry, and which commercial modules
    /// are unlocked. Always succeeds — falls back to OpenSource mode if
    /// no license is installed.
    Status,

    /// Phone home to the DuDuClaw control-plane to refresh the license
    /// and reset the grace-period timer.
    ///
    /// Same-Mac legacy UUID bindings can convert automatically; moving to
    /// another machine requires account-holder approval in the console.
    Refresh,

    /// Print the current license to stdout for transfer to another machine.
    Export {
        /// Wrap output in base64 (otherwise prints raw JSON).
        #[arg(long)]
        base64: bool,
    },

    /// Import a license JSON file. The new license overwrites whatever is
    /// currently installed (the old one is preserved as license.json.bak).
    Import {
        /// Path to the license JSON file
        path: PathBuf,
    },

    /// Remove the active license, reverting to OpenSource mode.
    /// Does not delete any other DuDuClaw data.
    Deactivate,

    /// Request moving the installed license to this machine. Same-Mac legacy
    /// UUID bindings can convert automatically; other moves need console approval.
    Rebind,

    /// Show this machine's subscription status from the control-plane
    /// (tier / status / days until renewal).
    Subscriptions,

    /// Print this machine's fingerprint, for issuing a new license.
    Fingerprint {
        /// Also list historical fingerprints for diagnosis, including weak
        /// values that cannot activate a paid tier. The first line is the current
        /// fingerprint, so scripts can keep reading line 1.
        #[arg(long)]
        all: bool,
    },

    /// Print this installation's MFA relay key fingerprint (16-character SAS)
    /// for comparison when approving the installation in the license console.
    /// Creates `state/installation.key` if it does not exist yet. Line 1 is
    /// the SAS only; details go to stderr.
    InstallationKey,
}

// ── Public entry point ────────────────────────────────────────

pub async fn run(cmd: LicenseCommands) -> Result<()> {
    run_with_home_check(cmd, false).await
}

pub async fn run_with_home_check(cmd: LicenseCommands, strict: bool) -> Result<()> {
    if should_refuse_in_ai_session(&cmd, &crate::ai_session_guard::command_markers()) {
        return Err(DuDuClawError::Agent(
            "這個指令不能在 AI 員工的工作階段中執行；請由管理者在自己的終端機執行。".into(),
        ));
    }
    if command_writes_state(&cmd) {
        check_gateway_home(strict)?;
    }
    match cmd {
        LicenseCommands::Activate { key, .. } => cmd_activate(&key).await,
        LicenseCommands::Status => cmd_status().await,
        LicenseCommands::Refresh => cmd_refresh().await,
        LicenseCommands::Export { base64 } => cmd_export(base64).await,
        LicenseCommands::Import { path, .. } => cmd_import(&path).await,
        LicenseCommands::Deactivate => cmd_deactivate().await,
        LicenseCommands::Rebind => cmd_rebind().await,
        LicenseCommands::Subscriptions => cmd_subscriptions().await,
        LicenseCommands::Fingerprint { all } => cmd_fingerprint(all).await,
        LicenseCommands::InstallationKey => cmd_installation_key().await,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GatewayHomeStatus {
    Held,
    NotHeld,
    Unknown,
}

fn gateway_home_check(home: &std::path::Path) -> GatewayHomeStatus {
    match duduclaw_core::gateway_instance::probe(home) {
        Some(true) => GatewayHomeStatus::Held,
        Some(false) => GatewayHomeStatus::NotHeld,
        None => GatewayHomeStatus::Unknown,
    }
}

#[cfg(test)]
mod gateway_home_check_tests {
    use super::*;

    #[test]
    fn container_hint_uses_generic_names_and_current_executable() {
        for name in ["duduclaw", "duduclaw-pro"] {
            let message = gateway_home_hint(std::path::Path::new("/data"),
                Some(&std::path::Path::new("/usr/local/bin").join(name)));
            assert!(message.contains("docker exec <容器名稱> <執行檔> license"));
            assert!(message.contains("docker compose exec <服務名稱> <執行檔> license"));
            assert!(!message.contains("docker compose exec duduclaw"));
            assert!(!message.contains("docker compose exec gateway"));
            assert!(message.contains(&format!("You just ran `{name}`")));
            assert!(message.contains("docker ps"));
        }
        let current = std::env::current_exe().unwrap();
        let message = gateway_home_hint(std::path::Path::new("/data"), Some(&current));
        let known = matches!(current.file_name().and_then(|n| n.to_str()), Some("duduclaw" | "duduclaw-pro"));
        assert_eq!(message.contains("You just ran"), known);
        assert!(!gateway_home_hint(std::path::Path::new("/data"), None).contains("You just ran"));
    }

    #[test]
    fn missing_or_unlocked_gateway_home_is_not_in_use() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(gateway_home_check(home.path()), GatewayHomeStatus::NotHeld);
        std::fs::create_dir_all(home.path().join("locks")).unwrap();
        std::fs::File::create(home.path().join("locks/gateway.lock")).unwrap();
        assert_eq!(gateway_home_check(home.path()), GatewayHomeStatus::NotHeld);
    }

    #[test]
    fn held_gateway_lock_marks_home_in_use() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("locks")).unwrap();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        assert_eq!(gateway_home_check(home.path()), GatewayHomeStatus::Held);
    }

    #[test]
    fn inaccessible_gateway_lock_is_unknown() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("locks")).unwrap();
        std::fs::write(home.path().join("locks/gateway.lock"), b"").unwrap();
        // A directory at the lock path exists but cannot be opened as a file.
        std::fs::remove_file(home.path().join("locks/gateway.lock")).unwrap();
        std::fs::create_dir(home.path().join("locks/gateway.lock")).unwrap();
        assert_eq!(gateway_home_check(home.path()), GatewayHomeStatus::Unknown);
    }
}

fn gateway_home_hint(home: &std::path::Path, executable: Option<&std::path::Path>) -> String {
    let name = executable.and_then(|path| path.file_name()).and_then(|name| name.to_str());
    let likely = match name {
        Some(name @ ("duduclaw" | "duduclaw-pro")) => format!(
            "\n   您剛執行的是 `{name}`，容器內的執行檔可能也是 `{name}`。\n   You just ran `{name}`; this is also the likely executable inside the container."
        ),
        _ => String::new(),
    };
    format!(
        "⚠️ 此資料目錄目前沒有執行中的 gateway：{}。容器版的資料存放在 Docker volume，授權指令必須在實際提供這套安裝服務的容器內執行。請用 `docker ps` 查詢容器名稱，再執行 `docker exec <容器名稱> <執行檔> license …` 或 `docker compose exec <服務名稱> <執行檔> license …`。執行檔請使用容器啟動時的程式：`duduclaw`，企業版映像則是 `duduclaw-pro`。\n   This data directory has no running gateway. Container installs keep data in a Docker volume; run the license command inside the container actually serving this installation. Find its name with `docker ps`, then use `docker exec <container-name> <executable> license …` or `docker compose exec <service-name> <executable> license …`. Use the executable the container was started with: `duduclaw`, or `duduclaw-pro` in the enterprise image.{likely}",
        home.display()
    )
}

fn check_gateway_home(strict: bool) -> Result<()> {
    let home = storage::license_dir().map_err(|e| DuDuClawError::License(format!("license directory: {e}")))?;
    match gateway_home_check(&home) {
        GatewayHomeStatus::Held => return Ok(()),
        GatewayHomeStatus::Unknown => {
            eprintln!("無法確認此資料目錄是否有 gateway 使用：{}。", home.display());
            return Ok(());
        }
        GatewayHomeStatus::NotHeld => {}
    }
    let executable = std::env::current_exe().ok();
    let message = gateway_home_hint(&home, executable.as_deref());
    if strict {
        return Err(DuDuClawError::License(message));
    }
    eprintln!("{message}");
    Ok(())
}

fn should_refuse_in_ai_session(cmd: &LicenseCommands, markers: &[&str]) -> bool {
    command_writes_state(cmd) && !markers.is_empty()
}

fn command_writes_state(cmd: &LicenseCommands) -> bool {
    matches!(
        cmd,
        LicenseCommands::Activate { .. }
            | LicenseCommands::Refresh
            | LicenseCommands::Import { .. }
            | LicenseCommands::Deactivate
            | LicenseCommands::Rebind
            | LicenseCommands::InstallationKey
    )
}

/// Commands blocked by the agent-file-guard Bash lane. Read-only license
/// inspection remains available to employees.
pub const OPERATOR_COMMANDS: &[duduclaw_core::OperatorCommand] = &[duduclaw_core::OperatorCommand {
    name: "duduclaw license state change",
    path: &["license", "activate"],
}, duduclaw_core::OperatorCommand {
    name: "duduclaw license state change",
    path: &["license", "refresh"],
}, duduclaw_core::OperatorCommand {
    name: "duduclaw license state change",
    path: &["license", "import"],
}, duduclaw_core::OperatorCommand {
    name: "duduclaw license state change",
    path: &["license", "deactivate"],
}, duduclaw_core::OperatorCommand {
    name: "duduclaw license state change",
    path: &["license", "rebind"],
}, duduclaw_core::OperatorCommand {
    name: "duduclaw license state change",
    path: &["license", "installation-key"],
}];

/// The gateway home that holds `license.json` also holds `state/installation.key`.
fn installation_home(license_path: &std::path::Path) -> Option<&std::path::Path> {
    license_path.parent()
}

/// Local installation public key for refresh/rebind, generated only if absent.
/// Any key-store failure omits the field: the license still refreshes, the
/// MFA relay just stays unbound.
fn installation_pubkey_for(license_path: &std::path::Path) -> Option<String> {
    installation_home(license_path).and_then(duduclaw_gateway::installation_identity::ensure_public_key_hex)
}

/// Relay key state of a license versus the local key (public values only).
fn relay_key_line(license: &License, local_pubkey: Option<&str>) -> &'static str {
    match (license.installation_pubkey.as_deref(), local_pubkey) {
        (None, _) => "not yet approved — approve this installation in the license console",
        (Some(bound), Some(local)) if bound == local => "approved for this installation",
        _ => "bound to a different key — approve this installation in the license console",
    }
}

pub fn bash_license_decision(
    command: &str,
    caller: &duduclaw_core::HookCaller,
) -> Option<duduclaw_core::GuardDecision> {
    duduclaw_core::bash_operator_command_decision(command, caller, OPERATOR_COMMANDS)
}

/// Resolve the control-plane base URL (override with `DUDUCLAW_CONTROL_URL`).
/// Used by machine rebinding and subscription status requests.
fn control_url() -> String {
    resolve_control_url(None)
}

/// §10.5 control-plane URL resolution: `DUDUCLAW_CONTROL_URL` env >
/// self-carried `license.control_url` > baked default. A blank env value is
/// treated as unset. Shared by `refresh` (which passes the license URL) and the
/// no-license flows (which pass `None`).
fn resolve_control_url(license_control_url: Option<&str>) -> String {
    if let Ok(env_url) = std::env::var("DUDUCLAW_CONTROL_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(url) = license_control_url {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_CONTROL_URL.to_string()
}

fn validated_control_endpoint(endpoint: &str) -> Result<reqwest::Url> {
    let operator_override = std::env::var("DUDUCLAW_CONTROL_URL").ok();
    duduclaw_license::control_url::validate_control_url(endpoint, operator_override.as_deref())
        .map_err(|error| DuDuClawError::License(error.into()))
}

async fn control_request(endpoint: &str) -> Result<reqwest::RequestBuilder> {
    duduclaw_gateway::license_transport::request(reqwest::Method::POST, endpoint,
        std::time::Duration::from_secs(20)).await.map_err(DuDuClawError::License)
}

/// Extract a signed `License` from a `{ "license": {...} }` control-plane
/// response and install it locally after an authorized machine rebind.
fn install_license_from_envelope(envelope: &serde_json::Value, installed: &License, expected_fingerprint: &str, nonce: &str,
    path: &std::path::Path, snapshot: &storage::LicenseSnapshot) -> Result<License> {
    let value = envelope
        .get("license")
        .ok_or_else(|| DuDuClawError::License("response missing 'license'".into()))?;
    let license: License = serde_json::from_value(value.clone())
        .map_err(|e| DuDuClawError::License(format!("parse license: {e}")))?;
    duduclaw_license::refresh::validate_response(
        &duduclaw_gateway::license_runtime::production_registry(), &license, envelope,
        nonce, &installed.subscription_id, &installed.machine_fingerprint, expected_fingerprint,
    ).map_err(|e| DuDuClawError::License(format!("rebind response rejected; installed license unchanged: {e}")))?;
    validate_control_plane_license(&license)?;
    if license.machine_fingerprint != expected_fingerprint {
        return Err(DuDuClawError::License("rebind response did not use the requested fingerprint; installed license unchanged".into()));
    }
    save_response_if_current(path, snapshot, &license)?;
    Ok(license)
}

/// A rejected refresh/rebind response must never replace the installed license.
fn validate_control_plane_license(license: &License) -> Result<()> {
    let gate = FeatureGate::from_str(EMBEDDED_FEATURES_TOML)
        .map_err(|e| DuDuClawError::License(format!("embedded features.toml is broken: {e}")))?;
    duduclaw_gateway::license_runtime::production_registry().verify(license)
        .and_then(|_| license.validate_any(
            &fingerprint_candidates(), gate.phone_home_interval_days(license.tier),
            gate.grace_period_days(license.tier),
        ).map(|_| ()))
        .and_then(|_| license.validate_tier_deployment_binding(
            duduclaw_gateway::license_runtime::is_self_host_deployment(),
        ))
        .map_err(|e| DuDuClawError::License(format!("control-plane license rejected; installed license unchanged: {e}")))
}

/// Hardware-backed legacy bindings remain usable. Weak matches are diagnostic
/// only and never enable a paid tier.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    Strong,
    Legacy(String),
    Weak,
    None,
}

fn classify_binding(license_fp: &str, candidates: &[FingerprintCandidate]) -> Binding {
    match candidates.iter().enumerate().find(|(_, c)| c.fingerprint() == license_fp) {
        Some((_, candidate)) if candidate.strength() == FingerprintStrength::Weak => Binding::Weak,
        Some((0, _)) => Binding::Strong,
        Some(_) => Binding::Legacy(license_fp.to_string()),
        None => Binding::None,
    }
}

const REBIND_PENDING_MESSAGE: &str = "需要帳號持有人到控制台核准換綁；原授權未變更。";
const NFR_PENDING_MESSAGE: &str = "NFR 測試授權的換綁需原廠核准，申請已送出";
const MIGRATED_MESSAGE: &str = "已改用新式機器識別";
const ACTIVE_REBIND_PENDING_MESSAGE: &str =
    "已向原廠申請改用新式識別，等待帳號持有人在授權平台核准；授權目前正常。";
const REBIND_CLOSED_MESSAGE: &str = "換綁申請已被拒絕或過期，請聯絡經銷商。授權目前正常。";
const REBIND_RATE_LIMITED_MESSAGE: &str = "換綁申請暫時達到次數上限，授權目前正常，稍後會再試。";
const NFR_REISSUE_MESSAGE: &str = "NFR 測試授權需要原廠重新發放，請聯絡原廠。授權目前正常。";
const REBIND_UNRESOLVED_MESSAGE: &str = "換綁狀態不一致，請聯絡經銷商。授權目前正常。";

/// Pending rebind copy. NFR stays on the manufacturer path; other licenses
/// still wait for the account holder. Unsigned warnings never choose this.
fn pending_binding_message(nfr: bool) -> &'static str {
    if nfr { NFR_PENDING_MESSAGE } else { REBIND_PENDING_MESSAGE }
}

/// Map unsigned `warnings` to fixed sentences. Unknown or conflicting codes
/// never echo the response text.
fn binding_warning_message(nfr: bool, warnings: Option<&serde_json::Value>) -> Option<&'static str> {
    let warnings = warnings?.as_array()?;
    let mut selected = None;
    for warning in warnings {
        let Some(code) = warning.as_str() else { continue };
        let message = match code {
            "rebind_pending" if nfr => NFR_PENDING_MESSAGE,
            "rebind_pending" => ACTIVE_REBIND_PENDING_MESSAGE,
            "rebind_rejected" | "rebind_expired" | "rebind_closed" => REBIND_CLOSED_MESSAGE,
            "rebind_rate_limited" => REBIND_RATE_LIMITED_MESSAGE,
            "nfr_reissue_required" => NFR_REISSUE_MESSAGE,
            _ => continue,
        };
        if selected.is_some_and(|previous| previous != message) {
            return Some(REBIND_UNRESOLVED_MESSAGE);
        }
        selected = Some(message);
    }
    selected
}

/// Successful same-hardware migration, or the warning sentence when an active
/// response kept the previous binding. A proof-less adoption is a normal rebind.
fn print_active_binding_notice(nfr: bool, installed_fp: &str, proposed: &str, updated_fp: &str,
    proof_sent: bool, warnings: Option<&serde_json::Value>) {
    if installed_fp == proposed { return; }
    if updated_fp == proposed && proof_sent {
        println!("{MIGRATED_MESSAGE}");
        return;
    }
    if updated_fp != proposed {
        if let Some(message) = binding_warning_message(nfr, warnings) {
            println!("{message}");
        }
    }
}

fn binding_proof_for(license_path: &std::path::Path, installed: &str, proposed: &str)
    -> Option<duduclaw_license::MigrationProof> {
    installation_home(license_path).and_then(|home|
        duduclaw_gateway::license_settings::binding_proof(home, installed, proposed))
}

/// Request-only data: callers must never log or persist the returned body.
fn binding_request_body(installed: &License, proposed: &str, nonce: &str,
    local_pubkey: Option<&str>, proof: Option<&duduclaw_license::MigrationProof>,
    rebind: bool) -> serde_json::Value {
    let mut body = serde_json::json!({
        "subscription_id": installed.subscription_id,
        "nonce": nonce,
    });
    if rebind {
        body["old_fingerprint"] = serde_json::json!(installed.machine_fingerprint);
        body["new_fingerprint"] = serde_json::json!(proposed);
    } else {
        body["machine_fingerprint"] = serde_json::json!(installed.machine_fingerprint);
        body["current_version"] = serde_json::json!(env!("CARGO_PKG_VERSION"));
        body["telemetry"] = serde_json::json!({});
        if proposed != installed.machine_fingerprint {
            body["new_fingerprint"] = serde_json::json!(proposed);
        }
    }
    if proposed != installed.machine_fingerprint {
        if let Some(proof) = proof.filter(|proof| proof.matches_proposal(proposed)) {
            body["binding_proof"] = serde_json::json!(proof);
        }
    }
    // An unknown installation key still needs separate owner approval.
    if let Some(pubkey) = local_pubkey {
        body["installation_pubkey"] = serde_json::json!(pubkey);
    }
    body
}

fn response_pending(status: reqwest::StatusCode, envelope: &serde_json::Value) -> bool {
    status == reqwest::StatusCode::ACCEPTED
        || envelope.get("status").and_then(|v| v.as_str()) == Some("pending")
}

fn load_request_snapshot(path: &std::path::Path) -> duduclaw_license::Result<(License, storage::LicenseSnapshot)> {
    let store = storage::LockedLicenseStore::acquire(path)?;
    let license = store.load()?;
    let snapshot = store.snapshot()?;
    Ok((license, snapshot))
}

fn current_response_store(path: &std::path::Path, snapshot: &storage::LicenseSnapshot) -> Result<storage::LockedLicenseStore> {
    let store = storage::LockedLicenseStore::acquire(path)
        .map_err(|e| DuDuClawError::License(format!("lock license: {e}")))?;
    if !store.matches(snapshot).map_err(|e| DuDuClawError::License(format!("read license state: {e}")))? {
        return Err(DuDuClawError::License(
            "license changed while request was in flight; stale response discarded".into(),
        ));
    }
    Ok(store)
}

fn save_response_if_current(path: &std::path::Path, snapshot: &storage::LicenseSnapshot, license: &License) -> Result<()> {
    current_response_store(path, snapshot)?.save(license)
        .map_err(|e| DuDuClawError::License(format!("save license: {e}")))
}

fn validate_status_response(envelope: &serde_json::Value, expected_status: &str,
    installed: &License, proposed: &str, nonce: &str) -> Result<()> {
    duduclaw_license::refresh::validate_status_response(
        &duduclaw_gateway::license_runtime::production_registry(), envelope, expected_status,
        nonce, &installed.subscription_id, &installed.machine_fingerprint, proposed,
    ).map_err(|e| DuDuClawError::License(format!("response rejected; installed license unchanged: {e}")))
}

#[allow(clippy::too_many_arguments)]
fn apply_revoked_response(path: &std::path::Path, snapshot: &storage::LicenseSnapshot,
    registry: &duduclaw_license::PublicKeyRegistry, envelope: &serde_json::Value,
    installed: &License, proposed: &str, nonce: &str) -> Result<()> {
    duduclaw_license::refresh::validate_status_response(registry, envelope, "revoked", nonce,
        &installed.subscription_id, &installed.machine_fingerprint, proposed)
        .map_err(|e| DuDuClawError::License(format!("revocation rejected; installed license unchanged: {e}")))?;
    let reason = envelope.get("reason").and_then(|v| v.as_str())
        .ok_or_else(|| DuDuClawError::License("revocation reason missing".into()))?;
    current_response_store(path, snapshot)?.revoke(reason)
        .map_err(|e| DuDuClawError::License(format!("persist revocation: {e}")))
}

/// Report identity evidence on stderr, keeping fingerprint stdout machine-readable.
/// Instance is informational; missing usable evidence remains a warning.
fn warn_if_hostname_only(installed: Option<&str>) {
    if duduclaw_license::fingerprint_hardware_unavailable() {
        eprintln!("⚠️  無法讀取本機硬體 UUID；只保留舊版指紋驗證，暫停新授權簽發與重新綁定。請稍後再試。");
        return;
    }
    let candidates = fingerprint_candidates();
    let observed = installed.and_then(|fp| candidates.iter().find(|c| c.fingerprint() == fp))
        .or_else(|| candidates.first());
    if observed.is_some_and(|c| c.strength() == FingerprintStrength::Instance) {
        eprintln!("Identity: 雲端／容器識別 (cloud/container identity)");
    }
    if fingerprint_is_hostname_only() {
        eprintln!(
            "⚠️  No hardware identity is readable on this host (no platform UUID, \
             no usable MAC address),"
        );
        eprintln!(
            "    so this fingerprint binds to the hostname only — it provides no \
             hardware binding."
        );
    }
}

/// One-line human label for `duduclaw license status`.
fn binding_label(binding: &Binding) -> &'static str {
    match binding {
        Binding::Strong => "strong",
        Binding::Legacy(_) => "legacy (re-issue recommended)",
        Binding::Weak => "weak (OpenSource only; console approval required to rebind)",
        Binding::None => "none (does not match this machine)",
    }
}

/// Read a control-plane error body (bounded) into a friendly message.
async fn control_error(resp: reqwest::Response) -> DuDuClawError {
    let status = resp.status();
    let msg = duduclaw_gateway::license_transport::error_excerpt(resp).await;
    DuDuClawError::License(format!("control-plane returned HTTP {status}: {msg}"))
}

/// Every control-plane answer is read through the gateway's bounded reader
/// (256 KiB) before it is parsed or verified.
async fn control_json(resp: reqwest::Response, what: &str) -> Result<serde_json::Value> {
    duduclaw_gateway::license_transport::read_bounded_json(
        resp, duduclaw_gateway::license_transport::MAX_LICENSE_RESPONSE_BYTES,
    ).await.map_err(|e| DuDuClawError::License(format!("parse {what} response: {e}")))
}

// ── rebind (move to this machine) ─────────────────────────────

async fn cmd_rebind() -> Result<()> {
    let path = storage::default_license_path()
        .map_err(|e| DuDuClawError::License(format!("license path: {e}")))?;
    let (installed, snapshot) = match load_request_snapshot(&path) {
        Ok(value) => value,
        Err(LicenseError::FileNotFound(_)) => {
            return Err(DuDuClawError::License(
                "no license installed — copy license.json from the old machine \
                 (or `duduclaw license import <file>`) first, then run rebind"
                    .into(),
            ));
        }
        Err(e) => return Err(DuDuClawError::License(format!("read license: {e}"))),
    };

    if duduclaw_license::fingerprint_hardware_unavailable() {
        return Err(DuDuClawError::License(
            "無法讀取本機硬體 UUID；請稍後再試，不會將授權重新綁定至 MAC。".into(),
        ));
    }
    if fingerprint_is_hostname_only() {
        return Err(DuDuClawError::License(
            "無法讀取可識別本機的硬體資訊，暫時無法提出有效的換綁申請。請恢復硬體識別後再試。".into(),
        ));
    }
    let new_fp = generate_fingerprint();
    if installed.machine_fingerprint == new_fp {
        println!("License is already bound to this machine — nothing to rebind.");
        return Ok(());
    }
    // Same-hardware derivation can convert automatically. Other moves still
    // need account-holder approval; a fingerprint is not an ownership credential.

    let endpoint = format!("{}/v1/license/rebind", resolve_control_url(installed.control_url.as_deref()).trim_end_matches('/'));
    let nonce = uuid::Uuid::new_v4().to_string();
    let binding_proof = binding_proof_for(&path, &installed.machine_fingerprint, &new_fp);
    let local_pubkey = installation_pubkey_for(&path);
    let body = binding_request_body(&installed, &new_fp, &nonce,
        local_pubkey.as_deref(), binding_proof.as_ref(), true);

    let endpoint = validated_control_endpoint(&endpoint)?;
    let request = control_request(endpoint.as_str()).await?;
    println!("→ 正在更新授權綁定；若無法確認為同一台 Mac，需由帳號持有人到控制台核准。 ({endpoint})");
    let resp = request
        .json(&body)
        .send()
        .await
        .map_err(|e| DuDuClawError::License(format!("control-plane unreachable: {e}")))?;

    if !resp.status().is_success() {
        return Err(control_error(resp).await);
    }

    let status = resp.status();
    let envelope = control_json(resp, "rebind").await?;
    if response_pending(status, &envelope) {
        validate_status_response(&envelope, "pending", &installed, &new_fp, &nonce)?;
        println!("{}", pending_binding_message(installed.nfr));
        return Ok(());
    }
    if envelope.get("status").and_then(|v| v.as_str()) == Some("revoked") {
        apply_revoked_response(&path, &snapshot, &duduclaw_gateway::license_runtime::production_registry(),
            &envelope, &installed, &new_fp, &nonce)?;
        return Err(DuDuClawError::License("license revoked by control-plane; reverted to OpenSource".into()));
    }
    let license = install_license_from_envelope(&envelope, &installed, &new_fp, &nonce, &path, &snapshot)?;

    if binding_proof.is_some() && license.machine_fingerprint == new_fp {
        println!("{MIGRATED_MESSAGE}");
    } else {
        println!("✓ License rebound to this machine");
    }
    println!("  Tier:     {}", license.tier);
    println!("  Machine:  {new_fp}");
    Ok(())
}

// ── subscriptions (remote status) ─────────────────────────────

async fn cmd_subscriptions() -> Result<()> {
    let installed = match load_default() {
        Ok(l) => l,
        Err(LicenseError::FileNotFound(_)) => {
            println!("No license installed — nothing to look up.");
            return Ok(());
        }
        Err(e) => return Err(DuDuClawError::License(format!("read license: {e}"))),
    };

    let endpoint = format!("{}/v1/license/status", control_url().trim_end_matches('/'));
    let body = serde_json::json!({
        "subscription_id": installed.subscription_id,
        "machine_fingerprint": installed.machine_fingerprint,
    });

    let resp = control_request(&endpoint).await?
        .json(&body)
        .send()
        .await
        .map_err(|e| DuDuClawError::License(format!("control-plane unreachable: {e}")))?;

    if !resp.status().is_success() {
        return Err(control_error(resp).await);
    }

    let s = control_json(resp, "status").await?;

    let get = |k: &str| s.get(k).and_then(|v| v.as_str()).unwrap_or("?").to_string();
    println!("Subscription:     {}", get("subscription_id"));
    println!("Tier:             {}", get("tier"));
    println!("Status:           {}", get("status"));
    println!("Expires:          {}", get("expires_at"));
    if let Some(days) = s.get("days_until_expiry").and_then(|v| v.as_i64()) {
        if days < 0 {
            println!("Renewal:          ⚠️  expired {} days ago", -days);
        } else {
            println!("Renewal:          {days} days remaining");
        }
    }
    Ok(())
}

// ── activate ──────────────────────────────────────────────────

/// RM-175: printed after a licence is saved. A running gateway on this data
/// directory picks the file up from its 60-second watcher; no IPC.
const LIVE_APPLY_NOTE: &str = "  執行中的服務約一分鐘內自動套用新授權，不需重新啟動 (a running service on this data directory applies it within about a minute; no restart needed).";

async fn cmd_activate(key_input: &str) -> Result<()> {
    let license = parse_license_input(key_input)?;

    // Sanity check: machine fingerprint must match. We don't verify the
    // signature here — that happens at gateway startup against the
    // embedded PublicKeyRegistry. A wrong fingerprint here is almost
    // always a user error (issued to a different machine).
    let candidates = fingerprint_candidates();
    match classify_binding(&license.machine_fingerprint, &candidates) {
        Binding::Strong => {}
        Binding::Legacy(_) => {
            // Only historical UUID or usable MAC bindings reach this branch.
            eprintln!(
                "ℹ️  This license is bound to a legacy fingerprint for this machine \
                 (hostname-based). It stays valid; re-issue against \
                 `duduclaw license fingerprint` when convenient."
            );
        }
        Binding::Weak => {
            return Err(DuDuClawError::License(validation_warning_message("weak_binding").into()));
        }
        Binding::None => {
            let current_fp = candidates[0].fingerprint();
            eprintln!("⚠️  License fingerprint mismatch.");
            eprintln!("   License is bound to: {}", license.machine_fingerprint);
            eprintln!("   Current machine:     {current_fp}");
            eprintln!();
            eprintln!(
                "   If you intended this license for a different machine, do not activate here."
            );
            eprintln!(
                "   If you are migrating, use `duduclaw license export` on the old machine first."
            );
            return Err(DuDuClawError::License(
                "license fingerprint mismatch — refusing to install".into(),
            ));
        }
    }

    if license.is_expired() {
        eprintln!("⚠️  License is already expired ({}).", license.expires_at);
        return Err(DuDuClawError::License("license is expired".into()));
    }

    let path = save_default(&license)
        .map_err(|e| DuDuClawError::License(format!("failed to save license: {e}")))?;
    // Ensure the MFA relay installation key exists (local only, no network).
    let local_pubkey = installation_pubkey_for(&path);

    println!("✓ License activated");
    println!("  Tier:           {}", license.tier);
    println!("  Customer ID:    {}", license.customer_id);
    println!(
        "  Expires:        {} ({} days)",
        license.expires_at,
        license.days_until_expiry()
    );
    println!("  Saved to:       {}", path.display());
    if let Some(sas) = local_pubkey.as_deref().and_then(duduclaw_gateway::installation_identity::sas_for_hex) {
        println!("  Relay key:      {sas} ({})", relay_key_line(&license, local_pubkey.as_deref()));
    }
    println!("{LIVE_APPLY_NOTE}");

    Ok(())
}

fn parse_license_input(input: &str) -> Result<License> {
    let trimmed = input.trim();

    // 1. Path
    let as_path = PathBuf::from(trimmed);
    if as_path.exists() {
        let json = fs::read_to_string(&as_path)
            .map_err(|e| DuDuClawError::License(format!("read {}: {e}", as_path.display())))?;
        return serde_json::from_str(&json)
            .map_err(|e| DuDuClawError::License(format!("parse license file: {e}")));
    }

    // 2. Raw JSON
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed)
            .map_err(|e| DuDuClawError::License(format!("parse license JSON: {e}")));
    }

    // 3. Base64
    if let Ok(decoded) = BASE64.decode(trimmed) {
        if let Ok(license) = serde_json::from_slice::<License>(&decoded) {
            return Ok(license);
        }
    }

    Err(DuDuClawError::License(
        "could not parse license — expected base64, JSON, or a path to a license file".into(),
    ))
}

// ── status ────────────────────────────────────────────────────

async fn cmd_status() -> Result<()> {
    let home = storage::license_dir()
        .map_err(|e| DuDuClawError::License(format!("license directory: {e}")))?;
    println!("Data directory:  {}", home.display());
    let gateway_status = match gateway_home_check(&home) {
        GatewayHomeStatus::Held => "yes",
        GatewayHomeStatus::NotHeld => "no",
        GatewayHomeStatus::Unknown => "unknown",
    };
    println!("Gateway using it: {gateway_status}");
    let warning = installed_warning(&home)?;
    if let Some(reason) = warning {
        println!("⚠️  {}", validation_warning_message(reason));
        println!("Effective mode: OpenSource（商用授權未生效）；請處理授權後重新啟動服務。");
    }
    match load_default() {
        Ok(license) => print_status(&license, warning),
        Err(LicenseError::FileNotFound(_)) => {
            print_opensource_status();
            warn_if_hostname_only(None);
            Ok(())
        }
        Err(_) if warning.is_some() => Ok(()),
        Err(e) => Err(DuDuClawError::License(format!("read license: {e}"))),
    }
}

fn installed_warning(home: &std::path::Path) -> Result<Option<&'static str>> {
    let gate = FeatureGate::from_str(EMBEDDED_FEATURES_TOML)
        .map_err(|e| DuDuClawError::License(format!("embedded features.toml is broken: {e}")))?;
    Ok(duduclaw_gateway::license_runtime::installed_license_warning(
        home, &duduclaw_gateway::license_runtime::production_registry(), &gate,
    ))
}

// Fixed operator-facing text: no license-controlled strings or identifiers.
fn validation_warning_message(reason: &str) -> &'static str {
    match reason {
        "weak_binding" => "授權未生效：舊綁定缺少可識別此機器的硬體資訊，目前僅使用 OpenSource。請執行 duduclaw license rebind，並由帳號持有人到控制台核准換綁。",
        "machine_mismatch" => "授權已失效：此機器的識別與授權不符。請聯絡簽發者確認，必要時執行 duduclaw license rebind。",
        "hardware_identity_unavailable" => "授權驗證失敗：無法讀取本機硬體識別。請稍後重啟服務再試；不會以 MAC 代替 UUID 綁定。",
        "expired" => "授權已失效：授權已過期，請聯絡簽發者續約。",
        "invalid_signature" => "授權已失效：簽章無法驗證，請向簽發者取得有效授權。",
        "grace_period_expired" => "授權已失效：離線寬限期已過，請執行 duduclaw license refresh。",
        "unreadable" => "授權驗證失敗：無法讀取授權檔，請檢查內容與檔案權限。",
        "revoked" => "授權已失效：授權已撤銷，請聯絡簽發者。",
        _ => "授權驗證失敗：授權資料或部署型態不符，請檢查 gateway 日誌並聯絡簽發者。",
    }
}

pub(crate) fn doctor_check(home: &std::path::Path) -> (String, duduclaw_core::types::CheckStatus, String) {
    use duduclaw_core::types::CheckStatus;
    let name = "授權狀態".to_string();
    match installed_warning(home) {
        Ok(Some(reason)) => (name, CheckStatus::Warn,
            format!("{} 有效授權層級：OpenSource。", validation_warning_message(reason))),
        Ok(None) => (name, CheckStatus::Pass,
            if home.join(storage::DEFAULT_LICENSE_FILENAME).exists() {
                "本機授權驗證通過。".into()
            } else {
                "未安裝商用授權；使用 OpenSource（個人版）。".into()
            }),
        Err(_) => (name, CheckStatus::Warn, "無法檢查授權狀態；請執行 duduclaw license status。".into()),
    }
}

fn print_opensource_status() {
    println!("Mode:          OpenSource (Apache 2.0)");
    println!("Tier:          {}", LicenseTier::OpenSource);
    println!();
    println!("All core features are unlocked. Commercial value-add modules");
    println!("(premium templates, evolution params, Dashboard Enterprise,");
    println!("priority security patches) are not loaded.");
    println!();
    println!("To install a commercial license:");
    println!("  duduclaw license activate <key>");
    println!();
    println!("For license inquiries, contact the exclusive distributor:");
    println!("  https://futurecorp.tw");
}

fn print_status(license: &License, warning: Option<&str>) -> Result<()> {
    let gate = FeatureGate::from_str(EMBEDDED_FEATURES_TOML)
        .map_err(|e| DuDuClawError::License(format!("embedded features.toml is broken: {e}")))?;

    let candidates = fingerprint_candidates();
    let current_fp = candidates[0].fingerprint().to_owned();
    let binding = classify_binding(&license.machine_fingerprint, &candidates);
    let fp_matches = matches!(binding, Binding::Strong | Binding::Legacy(_));
    let expired = license.is_expired();
    let days_until = license.days_until_expiry();
    let phone_home_interval = gate.phone_home_interval_days(license.tier);
    let grace_period = gate.grace_period_days(license.tier);

    let effective_tier = if warning.is_some() { LicenseTier::OpenSource } else { license.tier };
    println!("Mode:             {}", if warning.is_some() { "OpenSource" } else { "Commercial" });
    println!("Tier:             {effective_tier}");
    println!("Installed tier:   {}", license.tier);
    println!("Customer ID:      {}", license.customer_id);
    println!("Subscription ID:  {}", license.subscription_id);
    println!("Schema version:   {}", license.version);
    println!("Public key ID:    {}", license.public_key_id);
    println!();
    println!("Issued at:        {}", license.issued_at);
    println!("Expires:          {}", license.expires_at);
    if warning.is_some() {
        println!("Status:           ⚠️  INVALID — installed license is not active");
    } else if expired {
        println!(
            "Status:           ⚠️  EXPIRED ({} days overdue)",
            -days_until
        );
    } else if days_until < 14 {
        println!("Status:           ⚠️  Expires in {days_until} days");
    } else {
        println!("Status:           ✓ Active ({days_until} days remaining)");
    }
    println!();

    // Machine binding
    if fp_matches {
        println!("Machine:          ✓ {}", license.machine_fingerprint);
        println!("Fingerprint binding: {}", binding_label(&binding));
        if let Binding::Legacy(_) = binding {
            println!(
                "                  This machine's strong fingerprint is {current_fp} — \
                 re-issue when convenient."
            );
        }
    } else {
        println!(
            "Machine:          ✗ mismatch (license: {}, current: {current_fp})",
            license.machine_fingerprint
        );
        println!("Fingerprint binding: {}", binding_label(&binding));
    }
    println!("{}", binding_format_line(&license.machine_fingerprint, &candidates));

    warn_if_hostname_only(Some(&license.machine_fingerprint));

    // Phone-home freshness
    let days_since_ph = license.days_since_phone_home();
    if phone_home_interval > 0 {
        if license.grace_period_exceeded(grace_period) {
            println!(
                "Phone-home:       ⚠️  GRACE EXCEEDED ({days_since_ph} days since refresh, grace = {grace_period}d)"
            );
        } else if license.needs_phone_home(phone_home_interval) {
            println!(
                "Phone-home:       ⏳ overdue ({days_since_ph} days; refresh interval = {phone_home_interval}d)"
            );
            println!(
                "                  Run `duduclaw license refresh` when the control-plane is reachable."
            );
        } else {
            println!("Phone-home:       ✓ {days_since_ph} days ago");
        }
    } else {
        println!("Phone-home:       not required");
    }

    // Two separate lists on purpose (D17, 2026-09): the first two are real
    // capability gates a code path consults; the rest are things a human
    // promises to do and nothing in the binary enforces. Printing them in one
    // undifferentiated block made eight service promises look like feature
    // switches.
    println!();
    println!("Unlocked commercial modules:");
    let capability_gates = [
        ("premium_templates", "Premium industry SOUL.md templates"),
        (
            "industry_evolution_params",
            "Tuned Evolution / GVU parameters",
        ),
    ];
    for (flag, label) in capability_gates {
        let mark = if gate.check(effective_tier, flag) {
            "✓"
        } else {
            "—"
        };
        println!("  {mark} {label}");
    }

    println!();
    println!("Service commitments (not enforced by the software):");
    let commitments = [
        ("dashboard_enterprise", "Audit log export + ROI report"),
        ("priority_security_patch", "Immediate security patches"),
        ("private_discord_support", "Private Discord support channel"),
        ("odoo_integration_supported", "Odoo ERP integration (Cloud)"),
        ("redistribution", "Distributor delivery authorization"),
        ("dedicated_engineer", "Dedicated engineer"),
    ];
    for (flag, label) in commitments {
        let mark = if gate.service_commitment(effective_tier, flag) {
            "✓"
        } else {
            "—"
        };
        println!("  {mark} {label}");
    }

    Ok(())
}

// ── refresh ────────────────────────────────────────────────────

/// Default control-plane URL. Overridable via `DUDUCLAW_CONTROL_URL` env var.
use duduclaw_license::control_url::DEFAULT_CONTROL_URL;

async fn cmd_refresh() -> Result<()> {
    let path = storage::default_license_path()
        .map_err(|e| DuDuClawError::License(format!("license path: {e}")))?;
    let (license, snapshot) = match load_request_snapshot(&path) {
        Ok(value) => value,
        Err(LicenseError::FileNotFound(_)) => {
            println!("No license installed — nothing to refresh.");
            return Ok(());
        }
        Err(e) => {
            return Err(DuDuClawError::License(format!("read license: {e}")));
        }
    };

    // §10.5 precedence: env > self-carried license.control_url > default.
    let control_url = resolve_control_url(license.control_url.as_deref());
    let endpoint = format!("{}/v1/license/refresh", control_url.trim_end_matches('/'));

    let proposed_fingerprint = duduclaw_license::fingerprint::refresh_fingerprint(&license.machine_fingerprint)
        .map_err(|e| DuDuClawError::License(format!("cannot refresh machine identity: {e}")))?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let binding_proof = binding_proof_for(&path, &license.machine_fingerprint, &proposed_fingerprint);
    let local_pubkey = installation_pubkey_for(&path);
    let request_body = binding_request_body(&license, &proposed_fingerprint, &nonce,
        local_pubkey.as_deref(), binding_proof.as_ref(), false);

    let endpoint = validated_control_endpoint(&endpoint)?;
    let client = control_request(endpoint.as_str()).await?;
    println!("→ Refreshing license at {endpoint} ...");
    let response = match client.json(&request_body).send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("✗ Could not reach control-plane: {e}");
            eprintln!();
            eprintln!("Your license remains valid for now — phone-home will be");
            eprintln!("retried automatically. If this persists for more than the");
            eprintln!("grace period your tier will downgrade to OpenSource.");
            return Err(DuDuClawError::License(format!(
                "control-plane unreachable: {e}"
            )));
        }
    };

    let status = response.status();
    if !status.is_success() {
        return Err(control_error(response).await);
    }

    let envelope = control_json(response, "refresh").await?;

    if response_pending(status, &envelope) {
        validate_status_response(&envelope, "pending", &license, &proposed_fingerprint, &nonce)?;
        println!("{}", pending_binding_message(license.nfr));
        return Ok(());
    }
    match envelope.get("status").and_then(|v| v.as_str()) {
        Some("active") => {
            let new_license_value = envelope.get("license").ok_or_else(|| {
                DuDuClawError::License("missing 'license' in active response".into())
            })?;
            let new_license: License = serde_json::from_value(new_license_value.clone())
                .map_err(|e| DuDuClawError::License(format!("parse new license: {e}")))?;

            duduclaw_license::refresh::validate_response(
                &duduclaw_gateway::license_runtime::production_registry(), &new_license, &envelope,
                &nonce, &license.subscription_id, &license.machine_fingerprint, &proposed_fingerprint,
            ).map_err(|e| DuDuClawError::License(format!("refresh response rejected; installed license unchanged: {e}")))?;
            validate_control_plane_license(&new_license)?;
            save_response_if_current(&path, &snapshot, &new_license)?;

            println!("✓ License refreshed");
            print_active_binding_notice(new_license.nfr, &license.machine_fingerprint,
                &proposed_fingerprint, &new_license.machine_fingerprint, binding_proof.is_some(),
                envelope.get("warnings"));
            println!("  Tier:           {}", new_license.tier);
            println!("  Days remaining: {}", new_license.days_until_expiry());
            println!("  Saved to:       {}", path.display());
            // A differing or absent key never rejects the license; only the
            // MFA email relay waits for console approval.
            if let Some(sas) = local_pubkey.as_deref().and_then(duduclaw_gateway::installation_identity::sas_for_hex) {
                println!("  Relay key:      {sas} ({})", relay_key_line(&new_license, local_pubkey.as_deref()));
            }
            println!("{LIVE_APPLY_NOTE}");
            Ok(())
        }
        Some("revoked") => {
            apply_revoked_response(&path, &snapshot, &duduclaw_gateway::license_runtime::production_registry(),
                &envelope, &license, &proposed_fingerprint, &nonce)?;
            let reason = envelope
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("revoked");
            let effective_from = envelope
                .get("effective_from")
                .and_then(|v| v.as_str())
                .unwrap_or("now");
            eprintln!("✗ License has been revoked");
            eprintln!("  Reason:         {reason}");
            eprintln!("  Effective from: {effective_from}");
            eprintln!();
            eprintln!("The verified revocation was saved; reverted to OpenSource mode.");
            Err(DuDuClawError::License(format!(
                "license revoked by control-plane: {reason}"
            )))
        }
        other => Err(DuDuClawError::License(format!(
            "unexpected refresh response status: {other:?}"
        ))),
    }
}

// ── export ────────────────────────────────────────────────────

async fn cmd_export(as_base64: bool) -> Result<()> {
    let license = match load_default() {
        Ok(l) => l,
        Err(LicenseError::FileNotFound(_)) => {
            return Err(DuDuClawError::License(
                "no license installed — nothing to export".into(),
            ));
        }
        Err(e) => {
            return Err(DuDuClawError::License(format!("read license: {e}")));
        }
    };

    let json = serde_json::to_string_pretty(&license)
        .map_err(|e| DuDuClawError::License(format!("serialize: {e}")))?;

    if as_base64 {
        println!("{}", BASE64.encode(json.as_bytes()));
    } else {
        println!("{json}");
    }

    Ok(())
}

// ── import ────────────────────────────────────────────────────

async fn cmd_import(path: &PathBuf) -> Result<()> {
    let json = fs::read_to_string(path)
        .map_err(|e| DuDuClawError::License(format!("read {}: {e}", path.display())))?;
    let license: License = serde_json::from_str(&json)
        .map_err(|e| DuDuClawError::License(format!("parse {}: {e}", path.display())))?;

    // Same fingerprint check as activate (legacy bindings included).
    let candidates = fingerprint_candidates();
    if classify_binding(&license.machine_fingerprint, &candidates) == Binding::None {
        eprintln!("⚠️  License fingerprint mismatch.");
        eprintln!("   License is bound to: {}", license.machine_fingerprint);
        eprintln!("   Current machine:     {}", candidates[0].fingerprint());
        return Err(DuDuClawError::License(
            "license fingerprint mismatch".into(),
        ));
    }

    if classify_binding(&license.machine_fingerprint, &candidates) == Binding::Weak {
        eprintln!("⚠️  {}", validation_warning_message("weak_binding"));
    }
    let saved_to =
        save_default(&license).map_err(|e| DuDuClawError::License(format!("save: {e}")))?;

    println!("✓ License imported");
    println!("  Installed tier: {}", license.tier);
    println!("  Saved:          {}", saved_to.display());
    Ok(())
}

// ── deactivate ────────────────────────────────────────────────

async fn cmd_deactivate() -> Result<()> {
    let path = storage::default_license_path()
        .map_err(|e| DuDuClawError::License(format!("license path: {e}")))?;
    let store = storage::LockedLicenseStore::acquire(&path)
        .map_err(|e| DuDuClawError::License(format!("lock license: {e}")))?;
    match store.load() {
        Ok(license) => {
            store.delete()
                .map_err(|e| DuDuClawError::License(format!("delete license: {e}")))?;
            println!("✓ License deactivated (tier was: {})", license.tier);
            println!("  Reverted to OpenSource mode.");
            println!("  All core features remain available.");
        }
        Err(LicenseError::FileNotFound(_)) => {
            println!("No license to deactivate — already in OpenSource mode.");
        }
        Err(e) => {
            return Err(DuDuClawError::License(format!("read license: {e}")));
        }
    }
    Ok(())
}

// ── fingerprint ───────────────────────────────────────────────

async fn cmd_fingerprint(all: bool) -> Result<()> {
    if duduclaw_license::fingerprint_hardware_unavailable() {
        return Err(DuDuClawError::License(
            "無法讀取本機硬體 UUID；不提供 MAC 指紋供新授權簽發。請稍後再試。".into(),
        ));
    }
    if fingerprint_is_hostname_only() {
        return Err(DuDuClawError::License(
            "無法取得有效的本機識別；不提供弱指紋供新授權簽發。".into(),
        ));
    }
    // Line 1 is ALWAYS the preferred Hardware or Instance fingerprint — this is the value a customer
    // reports and a new license is issued against. `--all` appends the
    // historical values for diagnosis. Weak candidates never activate a paid tier.
    let candidates = fingerprint_candidates();
    let installed = if all { load_default().ok().map(|license| license.machine_fingerprint) } else { None };
    for line in fingerprint_stdout_lines(&candidates, all) {
        println!("{line}");
    }
    for line in fingerprint_stderr_lines(&candidates, all, installed.as_deref()) {
        eprintln!("{line}");
    }
    if all && candidates.len() == 1 {
        eprintln!("(no legacy fingerprints — this machine accepts only the value above)");
    }
    warn_if_hostname_only(None);
    Ok(())
}

/// Stdout of `license fingerprint`. Line 1 is always the preferred value.
fn fingerprint_stdout_lines(candidates: &[FingerprintCandidate], all: bool) -> Vec<String> {
    let shown = if all { candidates.len() } else { candidates.len().min(1) };
    candidates.iter().take(shown).map(|candidate| candidate.fingerprint().to_string()).collect()
}

/// Stderr annotations for `--all`. The fingerprint itself stays on stdout.
fn fingerprint_stderr_lines(candidates: &[FingerprintCandidate], all: bool, installed: Option<&str>) -> Vec<String> {
    if !all { return Vec::new(); }
    candidates.iter().enumerate()
        .map(|(index, candidate)| fingerprint_annotation(index + 1, candidate, installed))
        .collect()
}

fn fingerprint_annotation(index: usize, candidate: &FingerprintCandidate, installed: Option<&str>) -> String {
    let format = match candidate.source() {
        CandidateSource::StableUuid => "新式 macos-uuid-v2",
        CandidateSource::LegacyUuid | CandidateSource::LegacyMac | CandidateSource::LegacyAbsent => "舊式 32 碼",
    };
    let strength = match candidate.strength() {
        FingerprintStrength::Hardware => "硬體",
        FingerprintStrength::Instance => "實例",
        FingerprintStrength::Weak => "Weak",
    };
    let source = match candidate.source() {
        CandidateSource::StableUuid => "IOPlatformUUID",
        CandidateSource::LegacyUuid => "主機名稱＋UUID",
        CandidateSource::LegacyMac => "主機名稱＋網卡",
        CandidateSource::LegacyAbsent => "主機名稱＋占位 MAC",
    };
    let marker = if installed.is_some_and(|fp| fp == candidate.fingerprint()) {
        " ← 目前授權綁定"
    } else {
        ""
    };
    format!("[{index}] {format}｜{strength}｜{source}{marker}")
}

fn is_legacy_fingerprint_hash(value: &str) -> bool {
    let mut count = 0usize;
    for byte in value.bytes() {
        if !byte.is_ascii_digit() && !(b'a'..=b'f').contains(&byte) {
            return false;
        }
        count += 1;
        if count > 32 { return false; }
    }
    count == 32
}

fn is_stable_uuid_fingerprint(value: &str) -> bool {
    value.strip_prefix("macos-uuid-v2:").is_some_and(is_legacy_fingerprint_hash)
}

fn binding_format_label(fingerprint: &str, matched: Option<(CandidateSource, FingerprintStrength)>) -> &'static str {
    if is_stable_uuid_fingerprint(fingerprint) || matched.is_some_and(|(source, _)| source == CandidateSource::StableUuid) {
        return "新式";
    }
    if fingerprint.is_empty() { return "未綁定"; }
    if !is_legacy_fingerprint_hash(fingerprint) { return "其他"; }
    match matched {
        Some((CandidateSource::LegacyUuid, FingerprintStrength::Hardware)) => "舊式（下次同步自動轉換）",
        _ => "舊式（需核准）",
    }
}

fn binding_format_line(fingerprint: &str, candidates: &[FingerprintCandidate]) -> String {
    let matched = candidates.iter().find(|candidate| candidate.fingerprint() == fingerprint)
        .map(|candidate| (candidate.source(), candidate.strength()));
    format!("識別格式：{}", binding_format_label(fingerprint, matched))
}

// ── installation-key ──────────────────────────────────────────

async fn cmd_installation_key() -> Result<()> {
    let path = storage::default_license_path()
        .map_err(|e| DuDuClawError::License(format!("license path: {e}")))?;
    let home = installation_home(&path)
        .ok_or_else(|| DuDuClawError::License("cannot locate the DuDuClaw home directory".into()))?;
    // Generated only when absent; unsafe or unreadable key files are reported,
    // never replaced. Only public values are printed.
    let (key, created) = duduclaw_gateway::installation_identity::load_or_create(home)
        .map_err(|e| DuDuClawError::License(format!(
            "installation key unavailable ({:?}); it was not regenerated — check {}",
            e.kind(), home.join("state").display())))?;
    println!("{}", key.fingerprint());
    eprintln!("Public key:       {}", key.public_key_hex());
    if created { eprintln!("(new installation key created)"); }
    match load_default() {
        Ok(license) => eprintln!("MFA email relay:  {}", relay_key_line(&license, Some(&key.public_key_hex()))),
        Err(LicenseError::FileNotFound(_)) => eprintln!("MFA email relay:  no license installed"),
        Err(_) => eprintln!("MFA email relay:  installed license unreadable"),
    }
    eprintln!("Compare this fingerprint with the pending installation in the license console before approving.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_and_rebind_bodies_carry_proof() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/fingerprint_migration_v1.json")).unwrap();
        let vector = &fixture["vectors"][0];
        let hostname = vector["binding_proof"]["hostname"].as_str().unwrap();
        let uuid = vector["binding_proof"]["uuid"].as_str().unwrap();
        let original = vector["original"].as_str().unwrap();
        let proposed = vector["proposed"].as_str().unwrap();
        let mut license = response_test_license();
        for rebind in [false, true] {
            for installed in [original, proposed, "", "mac-legacy", "other-machine"] {
                license.machine_fingerprint = installed.into();
                let proof = duduclaw_license::MigrationProof::for_test(installed, hostname, uuid);
                let body = binding_request_body(&license, proposed, "nonce", Some("key"), proof.as_ref(), rebind);
                assert_eq!(body.get("binding_proof").is_some(), installed == original);
                assert_eq!(body[if rebind { "old_fingerprint" } else { "machine_fingerprint" }], installed);
                assert_eq!(body["nonce"], "nonce");
                assert_eq!(body["installation_pubkey"], "key");
                if installed == original {
                    assert_eq!(body["binding_proof"], serde_json::json!({
                        "kind": "macos-uuid-legacy-v1", "hostname": hostname, "uuid": uuid,
                    }));
                    assert_eq!(body["new_fingerprint"], proposed);
                }
            }
            license.machine_fingerprint = original.into();
            let proof = duduclaw_license::MigrationProof::for_test(original, hostname, uuid).unwrap();
            assert!(binding_request_body(&license, "macos-uuid-v2:other", "nonce", None,
                Some(&proof), rebind).get("binding_proof").is_none());
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("license.json");
            for config in [None, Some("[license]\nauto_binding_update = false"),
                Some("[license]\nauto_binding_update = 'true'"), Some("[broken")] {
                if let Some(config) = config {
                    std::fs::write(home.path().join("config.toml"), config).unwrap();
                }
                let proof = binding_proof_for(&path, original, proposed);
                assert!(proof.is_none());
                let body = binding_request_body(&license, proposed, "nonce", None, proof.as_ref(), rebind);
                assert!(body.get("binding_proof").is_none());
                assert_eq!(body["new_fingerprint"], proposed);
            }
        }
    }

    fn candidates() -> Vec<FingerprintCandidate> {
        vec![
            FingerprintCandidate::for_test("1837a5d96419f6a9d7396c3902882fe8", FingerprintStrength::Hardware), // strong
            FingerprintCandidate::for_test("1743ebb5466bcad6c206e7e42371f45d", FingerprintStrength::Hardware), // hardware-backed legacy
        ]
    }

    #[test]
    fn pending_response_selection_never_requires_a_license_payload() {
        for body in [serde_json::Value::Null, serde_json::json!({"license": "malformed"}),
            serde_json::json!({"status": "active", "license": {"tier": "oem"}})] {
            assert!(response_pending(reqwest::StatusCode::ACCEPTED, &body));
        }
        assert!(response_pending(reqwest::StatusCode::OK, &serde_json::json!({"status": "pending"})));
        for status in ["active", "pending-other", "pending "] {
            assert!(!response_pending(reqwest::StatusCode::OK, &serde_json::json!({"status": status})));
        }
        assert!(REBIND_PENDING_MESSAGE.contains("帳號持有人到控制台核准"));
        assert!(REBIND_PENDING_MESSAGE.contains("原授權未變更"));
    }

    fn response_test_license() -> License {
        License::new("sub-cli-response", "customer", LicenseTier::SelfHostPro,
            "binding", chrono::Duration::days(30), "test")
    }

    #[test]
    fn pending_response_requires_signed_status_even_for_http_202() {
        let installed = response_test_license();
        for body in [serde_json::Value::Null, serde_json::json!({"status":"pending", "nonce":"n"}),
            serde_json::json!({"status":"active", "nonce":"n"})] {
            assert!(response_pending(reqwest::StatusCode::ACCEPTED, &body));
            assert!(validate_status_response(&body, "pending", &installed, "new", "n").is_err());
        }
    }

    #[test]
    fn delayed_cli_response_preserves_concurrently_installed_license() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(storage::DEFAULT_LICENSE_FILENAME);
        let original = response_test_license();
        storage::save_to(&original, &path).unwrap();
        let (_, snapshot) = load_request_snapshot(&path).unwrap();
        let mut replacement = original.clone();
        replacement.max_agents = Some(2);
        replacement.control_url = Some("https://replacement.example.test".into());
        storage::save_to(&replacement, &path).unwrap();
        assert!(save_response_if_current(&path, &snapshot, &original).is_err());
        let after = storage::load_from(&path).unwrap();
        assert_eq!(serde_json::to_value(after).unwrap(), serde_json::to_value(replacement).unwrap());
        assert!(current_response_store(&path, &snapshot).is_err(), "stale revocation must also be fenced");
        assert!(!home.path().join("license_revoked.marker").exists());
    }

    #[test]
    fn delayed_cli_response_cannot_restore_deactivated_license() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(storage::DEFAULT_LICENSE_FILENAME);
        let original = response_test_license();
        storage::save_to(&original, &path).unwrap();
        let (_, snapshot) = load_request_snapshot(&path).unwrap();
        storage::LockedLicenseStore::acquire(&path).unwrap().delete().unwrap();
        assert!(save_response_if_current(&path, &snapshot, &original).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn unsigned_cli_revocation_never_changes_disk_state() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(storage::DEFAULT_LICENSE_FILENAME);
        let original = response_test_license();
        storage::save_to(&original, &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let (_, snapshot) = load_request_snapshot(&path).unwrap();
        for version in [serde_json::Value::Null, serde_json::json!(1), serde_json::json!(2)] {
            let body = serde_json::json!({"status":"revoked", "nonce":"n", "reason":"revoked",
                "response_signature_version":version});
            assert!(apply_revoked_response(&path, &snapshot, &duduclaw_license::PublicKeyRegistry::new(),
                &body, &original, "new", "n").is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(!home.path().join("license_revoked.marker").exists());
        }
    }

    #[test]
    fn signed_cli_revocation_is_fenced_by_concurrent_install() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/license_response_v2.json")).unwrap();
        let registry = duduclaw_license::PublicKeyRegistry::new().with_key("test-vector",
            hex::decode(fixture["public_key_hex"].as_str().unwrap()).unwrap());
        let body = fixture["status_vectors"].as_array().unwrap().iter()
            .find(|body| body["status"] == "revoked").unwrap();
        let mut original: License = serde_json::from_value(fixture["license"].clone()).unwrap();
        original.machine_fingerprint = fixture["original_binding"].as_str().unwrap().into();
        let proposed = fixture["proposed_binding"].as_str().unwrap();
        let nonce = fixture["nonce"].as_str().unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(storage::DEFAULT_LICENSE_FILENAME);
        storage::save_to(&original, &path).unwrap();
        let (_, snapshot) = load_request_snapshot(&path).unwrap();
        let mut replacement = original.clone();
        replacement.subscription_id = "new-subscription".into();
        storage::save_to(&replacement, &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(apply_revoked_response(&path, &snapshot, &registry, body, &original, proposed, nonce).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!home.path().join("license_revoked.marker").exists());

        storage::save_to(&original, &path).unwrap();
        let (_, current) = load_request_snapshot(&path).unwrap();
        apply_revoked_response(&path, &current, &registry, body, &original, proposed, nonce).unwrap();
        assert!(!path.exists());
        assert!(home.path().join("license_revoked.marker").exists());
    }

    #[test]
    fn classify_binding_never_labels_weak_matches_as_valid() {
        let weak = FingerprintCandidate::for_test("shared-hostname-hash", FingerprintStrength::Weak);
        for candidates in [vec![weak.clone()], vec![FingerprintCandidate::for_test("real-hardware", FingerprintStrength::Hardware), weak]] {
            assert_eq!(classify_binding("shared-hostname-hash", &candidates), Binding::Weak);
        }
        assert!(binding_label(&Binding::Weak).contains("OpenSource only"));
        assert!(validation_warning_message("weak_binding").contains("控制台核准換綁"));
    }

    #[test]
    fn doctor_license_reports_missing_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let row = doctor_check(home.path());
        assert_eq!(row.1, duduclaw_core::types::CheckStatus::Pass);
        assert!(row.2.contains("未安裝商用授權"));
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn doctor_license_warns_for_unreadable_installed_license() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(storage::DEFAULT_LICENSE_FILENAME), "not json").unwrap();
        let row = doctor_check(home.path());
        assert_eq!(row.1, duduclaw_core::types::CheckStatus::Warn);
        assert!(row.2.contains("無法讀取授權檔"));
        assert!(row.2.contains("OpenSource"));
    }

    #[test]
    fn control_plane_response_with_untrusted_signature_is_rejected() {
        let license = License::new(
            "sub-test", "customer-test", LicenseTier::SelfHostPro, &generate_fingerprint(),
            chrono::Duration::days(30), "untrusted-test-issuer",
        );
        let error = validate_control_plane_license(&license).unwrap_err().to_string();
        assert!(error.contains("installed license unchanged"));
    }

    #[test]
    fn license_warning_messages_do_not_echo_unknown_input() {
        let private_value = "machine-secret-fingerprint";
        assert!(!validation_warning_message(private_value).contains(private_value));
        assert!(validation_warning_message("machine_mismatch").contains("此機器的識別與授權不符"));
    }

    #[test]
    fn classify_binding_detects_a_strong_binding() {
        assert_eq!(
            classify_binding("1837a5d96419f6a9d7396c3902882fe8", &candidates()),
            Binding::Strong
        );
    }

    #[test]
    fn classify_binding_detects_a_legacy_binding() {
        // A historical UUID or real-MAC fingerprint remains hardware-backed.
        let binding = classify_binding("1743ebb5466bcad6c206e7e42371f45d", &candidates());
        assert_eq!(
            binding,
            Binding::Legacy("1743ebb5466bcad6c206e7e42371f45d".to_string())
        );
        assert_eq!(binding_label(&binding), "legacy (re-issue recommended)");
    }

    #[test]
    fn classify_binding_rejects_another_machine() {
        let binding = classify_binding("deadbeefdeadbeefdeadbeefdeadbeef", &candidates());
        assert_eq!(binding, Binding::None);
        assert_eq!(binding_label(&binding), "none (does not match this machine)");
    }

    #[test]
    fn classify_binding_labels_strong_as_strong() {
        assert_eq!(binding_label(&Binding::Strong), "strong");
    }

    #[test]
    fn retired_partner_redemption_command_is_unavailable() {
        let command = <LicenseCommands as clap::Subcommand>::augment_subcommands(
            clap::Command::new("license"),
        );
        let error = command.try_get_matches_from(["license", "redeem", "PARTNER-TEST"])
            .expect_err("self-service partner redemption is retired");
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn fingerprint_candidates_lead_with_the_strong_value() {
        // `duduclaw license fingerprint` (no --all) must print exactly
        // candidates[0]; `--all` prints the same value on line 1.
        let all = fingerprint_candidates();
        assert!(!all.is_empty());
        assert_eq!(all[0].fingerprint(), generate_fingerprint());
    }

    #[test]
    fn fingerprint_all_stdout_unchanged_and_stderr_annotated() {
        let stable = "macos-uuid-v2:5b43082f8b31e073d82c90615d7367c9";
        let legacy_uuid = "1d2798d12f7ef3e34e2fd7d73d31aac9";
        let legacy_mac = "96e559c236ada6a56e9f5f1aeae374ec";
        let absent = "8f3e00d5f71d4294ccf4863eb26778dc";
        let candidates = vec![
            FingerprintCandidate::for_test_observed(stable, FingerprintStrength::Hardware, CandidateSource::StableUuid),
            FingerprintCandidate::for_test_observed(legacy_uuid, FingerprintStrength::Hardware, CandidateSource::LegacyUuid),
            FingerprintCandidate::for_test_observed(legacy_mac, FingerprintStrength::Instance, CandidateSource::LegacyMac),
            FingerprintCandidate::for_test_observed(absent, FingerprintStrength::Weak, CandidateSource::LegacyAbsent),
        ];
        let stdout = fingerprint_stdout_lines(&candidates, true);
        assert_eq!(stdout, vec![stable.to_string(), legacy_uuid.to_string(), legacy_mac.to_string(), absent.to_string()]);
        assert_eq!(fingerprint_stdout_lines(&candidates, false), vec![stable.to_string()]);
        assert!(fingerprint_stderr_lines(&candidates, false, Some(legacy_uuid)).is_empty());
        let stderr = fingerprint_stderr_lines(&candidates, true, Some(legacy_uuid));
        assert_eq!(stderr, vec![
            "[1] 新式 macos-uuid-v2｜硬體｜IOPlatformUUID".to_string(),
            "[2] 舊式 32 碼｜硬體｜主機名稱＋UUID ← 目前授權綁定".to_string(),
            "[3] 舊式 32 碼｜實例｜主機名稱＋網卡".to_string(),
            "[4] 舊式 32 碼｜Weak｜主機名稱＋占位 MAC".to_string(),
        ]);
        for (line, candidate) in stdout.iter().zip(&candidates) {
            assert_eq!(line, candidate.fingerprint());
            assert!(!line.contains('｜'));
            assert!(!line.contains("←"));
        }
        let hostname = "會議室-Mac.local";
        let uuid = "8F3A2C1E-5B7D-4E9F-A1C3-2D4E6F8A0B1C";
        for line in &stderr {
            assert!(!line.contains(hostname));
            assert!(!line.contains(uuid));
            assert!(!line.contains(stable));
            assert!(!line.contains(legacy_uuid));
        }
    }

    #[test]
    fn status_reports_binding_format() {
        let current = "macos-uuid-v2:5b43082f8b31e073d82c90615d7367c9";
        let legacy = "1d2798d12f7ef3e34e2fd7d73d31aac9";
        let mac = "96e559c236ada6a56e9f5f1aeae374ec";
        let candidates = vec![
            FingerprintCandidate::for_test_observed(current, FingerprintStrength::Hardware, CandidateSource::StableUuid),
            FingerprintCandidate::for_test_observed(legacy, FingerprintStrength::Hardware, CandidateSource::LegacyUuid),
            FingerprintCandidate::for_test_observed(mac, FingerprintStrength::Hardware, CandidateSource::LegacyMac),
            FingerprintCandidate::for_test_observed("8f3e00d5f71d4294ccf4863eb26778dc", FingerprintStrength::Weak, CandidateSource::LegacyAbsent),
        ];
        assert_eq!(binding_format_line(current, &candidates), "識別格式：新式");
        assert_eq!(binding_format_line(legacy, &candidates), "識別格式：舊式（下次同步自動轉換）");
        assert_eq!(binding_format_line(mac, &candidates), "識別格式：舊式（需核准）");
        assert_eq!(binding_format_line("8f3e00d5f71d4294ccf4863eb26778dc", &candidates), "識別格式：舊式（需核准）");
        assert_eq!(binding_format_line("1d2798d12f7ef3e34e2fd7d73d31aac9", &[]), "識別格式：舊式（需核准）");
        assert_eq!(binding_format_line(current, &[]), "識別格式：新式");
        assert_eq!(binding_format_line("", &candidates), "識別格式：未綁定");
        assert_eq!(binding_format_line("not-a-fingerprint", &candidates), "識別格式：其他");
        assert_eq!(binding_format_line("1D2798D12F7EF3E34E2FD7D73D31AAC9", &candidates), "識別格式：其他");
    }

    #[test]
    fn nfr_pending_message() {
        assert_eq!(pending_binding_message(true), "NFR 測試授權的換綁需原廠核准，申請已送出");
        assert_eq!(pending_binding_message(false), REBIND_PENDING_MESSAGE);
        let pending = serde_json::json!(["rebind_pending"]);
        assert_eq!(binding_warning_message(true, Some(&pending)).unwrap(),
            "NFR 測試授權的換綁需原廠核准，申請已送出");
        assert_eq!(binding_warning_message(false, Some(&pending)).unwrap(), ACTIVE_REBIND_PENDING_MESSAGE);
        assert_eq!(binding_warning_message(true, Some(&serde_json::json!(["nfr_reissue_required"]))).unwrap(),
            NFR_REISSUE_MESSAGE);
        assert_eq!(binding_warning_message(false, Some(&serde_json::json!(["rebind_rejected", "rebind_expired"]))).unwrap(),
            REBIND_CLOSED_MESSAGE);
        assert_eq!(binding_warning_message(false, Some(&serde_json::json!(["rebind_pending", "rebind_closed"]))).unwrap(),
            REBIND_UNRESOLVED_MESSAGE);
        let secret = "installed-fingerprint-secret";
        assert_eq!(binding_warning_message(true, Some(&serde_json::json!([secret]))), None);
        assert!(!NFR_PENDING_MESSAGE.contains(secret));
        assert_eq!(MIGRATED_MESSAGE, "已改用新式機器識別");
    }

    #[test]
    fn only_license_state_changes_are_operator_only() {
        assert!(command_writes_state(&LicenseCommands::Activate { key: "x".into() }));
        assert!(command_writes_state(&LicenseCommands::Refresh));
        assert!(command_writes_state(&LicenseCommands::Import { path: PathBuf::from("license.json") }));
        assert!(command_writes_state(&LicenseCommands::Deactivate));
        assert!(command_writes_state(&LicenseCommands::Rebind));
        assert!(command_writes_state(&LicenseCommands::InstallationKey));
        assert!(!command_writes_state(&LicenseCommands::Status));
        assert!(!command_writes_state(&LicenseCommands::Export { base64: false }));
        assert!(!command_writes_state(&LicenseCommands::Subscriptions));
        assert!(!command_writes_state(&LicenseCommands::Fingerprint { all: false }));
    }

    #[test]
    fn ai_session_markers_refuse_license_writes_but_not_reads() {
        let marker = [duduclaw_core::ENV_AGENT_ID];
        assert!(should_refuse_in_ai_session(
            &LicenseCommands::Deactivate,
            &marker,
        ));
        assert!(should_refuse_in_ai_session(
            &LicenseCommands::Rebind,
            &marker,
        ));
        assert!(!should_refuse_in_ai_session(
            &LicenseCommands::Status,
            &marker,
        ));
        assert!(!should_refuse_in_ai_session(
            &LicenseCommands::Deactivate,
            &[],
        ));
    }

    #[test]
    fn bash_lane_blocks_license_writes_but_allows_reads() {
        let caller = duduclaw_core::HookCaller::Agent("worker".into());
        for command in [
            "duduclaw license activate abc",
            "duduclaw license --home-check strict activate x",
            "duduclaw license --home-check warn activate x",
            "duduclaw license --home-check=strict activate x",
            "duduclaw license refresh",
            "duduclaw license import ./license.json",
            "duduclaw license deactivate",
            "duduclaw license rebind",
            "duduclaw license installation-key",
        ] {
            assert!(bash_license_decision(command, &caller).is_some(), "{command}");
        }
        for command in [
            "duduclaw license status",
            "duduclaw license export",
            "duduclaw license fingerprint",
            "duduclaw license subscriptions",
        ] {
            assert!(bash_license_decision(command, &caller).is_none(), "{command}");
        }
    }
}
