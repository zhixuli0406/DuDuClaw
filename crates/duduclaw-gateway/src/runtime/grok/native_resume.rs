//! Sandboxed Grok continuation (owner C1/D4).
//! Grok 1.0.106 confines its own process, not just tools. Denying the call
//! parent would also deny its session I/O. The same-UID plaintext window in
//! this private call home is accepted until sealing/cleanup on every exit.
//! The encrypted store is denied. No host config or host sessions are copied.
use super::*;
use std::path::PathBuf;
use crate::fs_safe::SafeDir;
use crate::runtime::codex::owned_home;
use crate::native_sessions::{NativeTurnRef, MismatchReason};
use crate::native_sessions::eligibility::{digest, NativeExecution};
use crate::native_sessions::store::{NativeSessionStore, NativeThreadRow, SealOutcome};

pub(super) fn sandboxed(profile: Option<&str>) -> bool {
    cfg!(unix) && matches!(profile, Some(SANDBOX_PROFILE_WW | SANDBOX_PROFILE_RO))
}

pub(super) fn missing_session(output: &std::process::Output, id: &str) -> bool {
    if output.status.success() || !output.stdout.is_empty() { return false; }
    // Require the entire diagnostic, not a line embedded in tool/progress
    // output. Unknown/localized CLI wording fails without replaying work.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr.trim().strip_prefix("Error: ").unwrap_or(stderr.trim());
    line == format!("Session {id} not found")
        || line == format!("No session found with ID {id}")
        || line == format!("Session not found: {id}")
}

/// Keep only credential bytes, in a new 0700 home and a 0600 file. Hash the
/// actual copied credential (including rotations conservatively) for account
/// continuity. OAuth takes precedence over XAI_API_KEY in Grok 1.0.106.
#[cfg(unix)]
pub(super) fn prepare_home(root: &Path, source: &Path, api_key: &str)
    -> Result<(PathBuf, Option<String>), String> {
    let home = root.join("grok-home");
    owned_home::ensure_private_dir(&home)?;
    let dest = SafeDir::open_nofollow(&home, false).map_err(|e| e.to_string())?;
    let source = match SafeDir::open_nofollow(source, false) {
        Ok(dir) => Some(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot open Grok credential directory: {e}")),
    };
    let auth = source.as_ref().map(|dir| dir.read_bytes_checked("auth.json", 1024 * 1024, true))
        .transpose().map_err(|e| e.to_string())?.flatten().map(zeroize::Zeroizing::new);
    let account = if let Some(auth) = auth {
        serde_json::from_slice::<serde_json::Value>(&auth).map_err(|_| "invalid Grok auth JSON")?;
        if !dest.create_file_new("auth.json", &auth).map_err(|e| e.to_string())? {
            return Err("Grok call credentials already exist".into());
        }
        Some(hex::encode(digest(auth.as_slice())))
    } else if !api_key.is_empty() { Some(hex::encode(digest(api_key))) } else { None };
    Ok((home, account))
}

/// Native session resume depends on the Unix-only private-home guarantees.
/// Refuse the operation on other platforms so callers fail closed.
#[cfg(not(unix))]
pub(super) fn prepare_home(_root: &Path, _source: &Path, _api_key: &str)
    -> Result<(PathBuf, Option<String>), String> {
    Err("native resume is not supported on this platform".into())
}

#[cfg(unix)]
pub(super) fn prepare_home_for_account(root: &Path, source: &Path, api_key: &str, managed: bool)
    -> Result<(PathBuf, Option<String>), String> {
    if !managed { return prepare_home(root, source, api_key); }
    if api_key.is_empty() { return Err("no_usable_account: managed Grok key unavailable".into()); }
    let home = root.join("grok-home");
    owned_home::ensure_private_dir(&home)?;
    let dir = SafeDir::open_nofollow(&home, false).map_err(|e| e.to_string())?;
    if dir.read_bytes_checked("auth.json", 1024 * 1024, true).map_err(|e| e.to_string())?.is_some() {
        return Err("managed Grok home already contains credentials".into());
    }
    Ok((home, Some(hex::encode(digest(api_key)))))
}

#[cfg(not(unix))]
pub(super) fn prepare_home_for_account(root: &Path, source: &Path, api_key: &str, _managed: bool)
    -> Result<(PathBuf, Option<String>), String> {
    prepare_home(root, source, api_key)
}

fn transient_env(key: &str) -> bool {
    matches!(key, "DUDUCLAW_DELEGATION_CONTEXT" | "DUDUCLAW_DELEGATION_AUDIT_TOKEN"
        | "DUDUCLAW_DISPATCH_RUN_ID" | "DUDUCLAW_TURN_ID" | "DUDUCLAW_EGRESS_TURN_ID"
        | "DUDUCLAW_TURN_USER_MESSAGE_SEQ" | "DUDUCLAW_TURN_USER_MESSAGE_AT")
}

fn permissions(cmd: &tokio::process::Command, cwd: &Path, home: &Path,
    proxy_env: Option<&(String, String)>, context: &RuntimeContext) -> Option<Vec<u8>> {
    let mut files = Vec::new();
    // Hash the actual files that Grok will load; an unreadable file denies.
    for path in [cwd.join(".mcp.json"), cwd.join(".grok/config.toml"),
        cwd.join(".grok/sandbox.toml"), home.join("sandbox.toml")] {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => Some(digest(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        files.push(bytes);
    }
    let mut upstream = Vec::new();
    if let Some((_, path)) = proxy_env {
        let dir = SafeDir::open_nofollow(Path::new(path), false).ok()?;
        let mut entries = dir.list().ok()?;
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            upstream.push((entry.name.clone(), digest(dir.read_bytes(&entry.name, 1024 * 1024).ok()??)));
        }
    }
    let args: Option<Vec<_>> = cmd.as_std().get_args().map(|v| v.to_str()).collect();
    let mut env = Vec::new();
    for (key, value) in cmd.as_std().get_envs() {
        let key = key.to_str()?;
        if key == "GROK_HOME" { continue; }
        let value = if transient_env(key) { Some("<fresh-turn-proof>") }
            else if key == duduclaw_core::mcp_proxy_rewrite::PROXY_UPSTREAM_ENV_DIR_VAR {
                Some("<upstream-env>")
            } else { match value { Some(v) => Some(v.to_str()?), None => None } };
        env.push((key, value));
    }
    serde_json::to_vec(&(cmd.as_std().get_program().to_str()?, args?, env, files, upstream,
        &context.capabilities, format!("{:?}", duduclaw_core::egress_guard::effective_mode(
            &context.home_dir, context.agent_dir.as_deref())))).ok()
}

pub(super) async fn execution(cmd: &tokio::process::Command, bin: &str,
    context: &RuntimeContext, cwd: &Path, home: &Path, account: Option<String>,
    profile: Option<&str>, proxy_env: Option<&(String, String)>) -> NativeExecution {
    let mut probe = tokio::process::Command::new(bin);
    duduclaw_core::spawn_env::apply_agent_cli_env_allowlist(&mut probe);
    probe.arg("--version");
    let version = crate::process_group::output(&mut probe, None, std::time::Duration::from_secs(5)).await
        .ok().filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
    NativeExecution {
        runtime: duduclaw_core::types::RuntimeType::Grok, model: context.model.clone(),
        effort: effort_args(context.effort).join(" "), cli_version: version.trim().into(),
        sandboxed: sandboxed(profile), permissions: permissions(cmd, cwd, home, proxy_env, context),
        workdir: Some(cwd.into()), account, failover: false,
    }
}

/// Declared after OwnedCallDir: on every return/cancellation this seals before
/// that guard removes plaintext. Failed turns have no assistant digest and
/// cannot be admitted by the chat history gate, even if a session was saved.
pub(super) struct Call {
    turn: NativeTurnRef,
    home: std::path::PathBuf,
    id: Option<String>,
    success_digest: Vec<u8>,
}

impl Call {
    pub fn new(turn: NativeTurnRef, home: &Path, id: String) -> Result<Self, String> {
        // Once a call can mutate this session, invalidate its previous anchor.
        let store = NativeSessionStore::open(&turn.home)?;
        store.remove_key("grok", &turn.agent_id, &turn.session_key)?;
        Ok(Self { turn, home: home.into(), id: Some(id), success_digest: Vec::new() })
    }

    pub fn complete(&mut self, response: &RuntimeResponse) {
        self.success_digest = digest(&response.content);
    }

    pub fn discard(&mut self) {
        self.id = None;
        self.turn.set_decision(Err(MismatchReason::NoThread));
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let Some(id) = self.id.clone() else { return; };
        // A disable/delete/config change during the call must not recreate
        // native material that a settings or retention hook just removed.
        if !crate::native_sessions::chat::effective_config(&self.turn.home, &self.turn.agent_dir)
            .is_ok_and(|(enabled, sandboxed, config)| enabled && sandboxed && config == self.turn.config_digest) {
            if let Err(error) = NativeSessionStore::open(&self.turn.home).and_then(|store|
                store.remove_key("grok", &self.turn.agent_id, &self.turn.session_key)) {
                warn!(%error, "Grok native state invalidation failed");
            }
            return;
        }
        let now = chrono::Utc::now().to_rfc3339();
        let row = NativeThreadRow {
            runtime: "grok".into(), agent_id: self.turn.agent_id.clone(),
            session_key: self.turn.session_key.clone(), native_id: id,
            gateway_epoch: self.turn.gateway_epoch.clone(), base_digest: self.turn.base_digest.clone(),
            exec_digest: self.turn.exec_digest.clone(), model: self.turn.model.clone(),
            effort: self.turn.effort.clone(), cli_version: self.turn.cli_version.clone(),
            last_user_message_id: self.turn.user_message_id, last_assistant_message_id: 0,
            last_assistant_digest: self.success_digest.clone(),
            summarized_through_turn: self.turn.summarized_through_turn,
            created_at: now.clone(), last_used_at: now,
        };
        match NativeSessionStore::open(&self.turn.home).and_then(|store|
            store.save_guarded(&self.turn.session_id, &self.turn.generation, row, &self.home, self.turn.cleanup_revision)) {
            Ok(SealOutcome::Sealed) => {},
            Ok(SealOutcome::SkippedSizeCap) => warn!("Grok native session exceeded archive cap; next turn restarts"),
            Err(error) => warn!(%error, "Grok native seal failed; next turn restarts"),
        }
    }
}
