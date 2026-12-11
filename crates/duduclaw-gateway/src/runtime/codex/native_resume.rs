//! Sandboxed Codex calls only. The owner accepted the same-UID read window:
//! restored sessions are plaintext until the call guard seals and removes them.
use super::*;
use std::path::Path;
use std::sync::{Arc, Mutex};
use crate::native_sessions::{NativeTurnRef, MismatchReason};
use crate::native_sessions::eligibility::{digest, NativeExecution};
use crate::native_sessions::store::{NativeSessionStore, NativeThreadRow, SealOutcome};

tokio::task_local! { pub(super) static THREAD_ID: Arc<Mutex<Option<String>>>; }

pub(super) fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.hyphenated().to_string() == id)
}

pub(super) fn observe(event: &CodexEvent) -> Option<String> {
    if event.event_type != "thread.started" { return None; }
    let id = event.extra.get("thread_id")?.as_str().filter(|id| valid_id(id))?;
    let _ = THREAD_ID.try_with(|slot| {
        if let Ok(mut slot) = slot.lock() { *slot = Some(id.into()); }
    });
    Some(id.into())
}

// Match a complete CLI diagnostic, bound to the UUID we actually requested.
// No substring heuristic: arbitrary tool output must never trigger a replay.
pub(super) fn missing_session(output: &CodexOutput, id: &str) -> bool {
    if output.output_started || !output.status.is_some_and(|s| !s.success()) { return false; }
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.lines().any(|line| {
        let line = line.trim().strip_prefix("Error: ").unwrap_or(line.trim());
        line == format!("No saved session found with ID {id}. Run `codex exec` without `resume` to start a new session.")
            || line == format!("No saved session found with ID {id}")
            || line == format!("Session {id} not found")
    })
}

fn transient_env(key: &str) -> bool {
    matches!(key, "DUDUCLAW_DELEGATION_CONTEXT" | "DUDUCLAW_DELEGATION_AUDIT_TOKEN"
        | "DUDUCLAW_DISPATCH_RUN_ID" | "DUDUCLAW_TURN_ID" | "DUDUCLAW_EGRESS_TURN_ID"
        | "DUDUCLAW_TURN_USER_MESSAGE_SEQ" | "DUDUCLAW_TURN_USER_MESSAGE_AT")
}

/// Snapshot applied arguments, including permission profile and MCP values.
/// Only host-minted per-turn proofs/IDs and known generated file paths are
/// normalized; generated file CONTENTS remain part of the evidence.
pub(super) fn permissions(cmd: &tokio::process::Command,
    generated: &[&Path], egress: duduclaw_core::egress_guard::Mode,
) -> Option<Vec<u8>> {
    let mut files = Vec::new();
    for path in generated {
        files.push((path.to_str()?.to_owned(), hex::encode(digest(std::fs::read(path).ok()?))));
    }
    let mut args = Vec::new();
    for arg in cmd.as_std().get_args() {
        let mut arg = arg.to_str()?.to_owned();
        if let Some((key, _)) = arg.split_once('=') {
            if key.rsplit_once(".env.").is_some_and(|(_, name)| transient_env(name)) {
                arg = format!("{key}=\"<fresh-turn-proof>\"");
            }
        }
        for (path, hash) in &files { arg = arg.replace(path, &format!("<file:{hash}>")); }
        args.push(arg);
    }
    let mut env = Vec::new();
    for (key, value) in cmd.as_std().get_envs() {
        let key = key.to_str()?;
        // CODEX_HOME is a fresh private directory on every call. Auth identity
        // is captured separately; the directory never defines permissions.
        if key == "CODEX_HOME" { continue; }
        let value = if transient_env(key) { Some("<fresh-turn-proof>") }
            else { match value { Some(value) => Some(value.to_str()?), None => None } };
        env.push((key, value));
    }
    serde_json::to_vec(&(args, env, format!("{egress:?}"))).ok()
}

pub(super) fn account(cmd: &tokio::process::Command, home: &Path) -> Option<String> {
    if let Some(key) = cmd.as_std().get_envs().find(|(key, _)| *key == "OPENAI_API_KEY")
        .and_then(|(_, value)| value).and_then(|v| v.to_str()).filter(|v| !v.is_empty()) {
        return Some(hex::encode(digest(key)));
    }
    let bytes = zeroize::Zeroizing::new(std::fs::read(home.join("auth.json")).ok()?);
    let auth: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(key) = auth.get("OPENAI_API_KEY").and_then(|v| v.as_str()).filter(|v| !v.is_empty()) {
        return Some(hex::encode(digest(key)));
    }
    // OAuth refresh rotates bearer tokens; the account identity stays stable.
    let id = auth.pointer("/tokens/account_id")?.as_str().filter(|v| !v.is_empty())?;
    Some(hex::encode(digest(format!("chatgpt:{id}"))))
}

pub(super) async fn execution(cmd: &tokio::process::Command, bin: &str,
    context: &RuntimeContext, codex_home: &Path, work_root: &owned_home::CheckedWorkRoot,
    sandboxed: bool, generated: &[&Path], egress: duduclaw_core::egress_guard::Mode,
) -> NativeExecution {
    NativeExecution {
        runtime: duduclaw_core::types::RuntimeType::Codex, model: context.model.clone(),
        effort: effort_args(context.effort).join(" "),
        cli_version: probe_codex_version_output(bin).await.map(|v| v.trim().to_owned()).unwrap_or_default(),
        sandboxed, permissions: permissions(cmd, generated, egress),
        workdir: Some(work_root.canonical_path().into()), account: account(cmd, codex_home), failover: false,
    }
}

/// Declared after OwnedCallDir: on every return/cancellation this seals before
/// that guard removes plaintext. Failed turns have no assistant digest and
/// cannot be admitted by the chat history gate, even if a session was saved.
pub(super) struct Call {
    turn: NativeTurnRef,
    home: std::path::PathBuf,
    pub thread: Arc<Mutex<Option<String>>>,
    pub resume_id: Option<String>,
    success_digest: Vec<u8>,
}

impl Call {
    pub fn new(turn: NativeTurnRef, home: &Path, resume_id: Option<String>) -> Result<Self, String> {
        // Once a call can mutate this session, invalidate its previous anchor.
        let store = NativeSessionStore::open(&turn.home)?;
        store.remove_key("codex", &turn.agent_id, &turn.session_key)?;
        Ok(Self { turn, home: home.into(), thread: Arc::new(Mutex::new(resume_id.clone())),
            resume_id, success_digest: Vec::new() })
    }

    pub fn complete(&mut self, response: &RuntimeResponse, output: &CodexOutput) {
        if output.terminal_at.is_some() && output.status.is_some_and(|status| status.success()) {
            self.success_digest = digest(&response.content);
        }
    }

    pub fn discard(&mut self) {
        if let Ok(mut thread) = self.thread.lock() { *thread = None; }
        self.turn.set_decision(Err(MismatchReason::NoThread));
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let Some(id) = self.thread.lock().ok().and_then(|id| id.clone()) else { return; };
        // A disable/delete/config change during the call must not recreate
        // native material that a settings or retention hook just removed.
        if !crate::native_sessions::chat::effective_config(&self.turn.home, &self.turn.agent_dir)
            .is_ok_and(|(enabled, sandboxed, config)| enabled && sandboxed && config == self.turn.config_digest) {
            if let Err(error) = NativeSessionStore::open(&self.turn.home).and_then(|store|
                store.remove_key("codex", &self.turn.agent_id, &self.turn.session_key)) {
                warn!(%error, "Codex native state invalidation failed");
            }
            return;
        }
        let now = chrono::Utc::now().to_rfc3339();
        let row = NativeThreadRow {
            runtime: "codex".into(), agent_id: self.turn.agent_id.clone(),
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
            Ok(SealOutcome::SkippedSizeCap) => warn!("Codex native session exceeded archive cap; next turn restarts"),
            Err(error) => warn!(%error, "Codex native seal failed; next turn restarts"),
        }
    }
}
