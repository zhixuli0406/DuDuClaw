//! Fail-closed native continuation contract. Runtime adapters supply evidence
//! from the final spawn artifacts, never from proposed configuration.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use duduclaw_core::types::RuntimeType;
use sha2::{Digest, Sha256};

use super::{MismatchReason as R, ResumeDecision};
use super::store::{NativeSessionStore, NativeThreadRow, OpenedSession};
use crate::runtime::RuntimeContext;
use crate::session_notice::PreparedPrompt;

pub(crate) fn digest(bytes: impl AsRef<[u8]>) -> Vec<u8> {
    Sha256::digest(bytes.as_ref()).to_vec()
}

/// Producer evidence for the exact command about to run. `permissions` must
/// include the applied sandbox arguments/profile, egress policy and final MCP
/// configuration bytes. `account` is a stable credential fingerprint, not a
/// rotating bearer token. Unknown evidence must remain None (deny resume).
#[derive(Clone, Debug)]
pub(crate) struct NativeExecution {
    pub runtime: RuntimeType,
    pub model: String,
    pub effort: String,
    pub cli_version: String,
    pub sandboxed: bool,
    pub permissions: Option<Vec<u8>>,
    pub workdir: Option<PathBuf>,
    pub account: Option<String>,
    pub failover: bool,
}

/// Facts from the admitted chat turn. No constructor is exposed outside the
/// gateway. Other calls use None, including nested utility/team dispatches.
#[derive(Clone, Debug)]
pub struct NativeTurnRef {
    pub(crate) home: PathBuf,
    pub(crate) agent_dir: PathBuf,
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) generation: String,
    pub(crate) cleanup_revision: i64,
    pub(crate) session_key: String,
    pub(crate) runtime: RuntimeType,
    pub(crate) gateway_epoch: Vec<u8>,
    pub(crate) enabled: bool,
    pub(crate) protected: bool,
    pub(crate) explore: bool,
    pub(crate) team_role: bool,
    pub(crate) sandboxed: bool,
    pub(crate) seal_valid: bool,
    pub(crate) load_failure: Option<R>,
    pub(crate) failover: bool,
    pub(crate) history_valid: bool,
    pub(crate) retry_after_failure: bool,
    pub(crate) notice_inserted: bool,
    pub(crate) foreign_turns: bool,
    pub(crate) compressed: bool,
    pub(crate) user_message_id: i64,
    pub(crate) previous_assistant_id: i64,
    pub(crate) previous_assistant_digest: Vec<u8>,
    pub(crate) summarized_through_turn: i64,
    pub(crate) base_digest: Vec<u8>,
    pub(crate) exec_digest: Vec<u8>,
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(crate) cli_version: String,
    pub(crate) config_digest: Vec<u8>,
    pub(crate) base: String,
    pub(crate) volatile: String,
    pub(crate) full_system: String,
    pub(crate) current: PreparedPrompt,
    pub(crate) outcome: Arc<Mutex<ResumeDecision>>,
    pub(crate) attempted: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) finalized: bool,
}

/// Pure comparison: missing, malformed or incomplete evidence never resumes.
pub(crate) fn eligibility(ctx: &NativeTurnRef, row: Option<&NativeThreadRow>) -> Result<(), R> {
    if !ctx.enabled { return Err(R::Disabled); }
    if !matches!(ctx.runtime, RuntimeType::Codex | RuntimeType::Grok) { return Err(R::UnsupportedRuntime); }
    if ctx.protected { return Err(R::ProtectedMode); }
    if ctx.explore { return Err(R::ExploreLane); }
    if ctx.team_role { return Err(R::TeamRole); }
    if !ctx.sandboxed { return Err(R::Unguarded); }
    if ctx.failover { return Err(R::Failover); }
    if let Some(reason) = ctx.load_failure { return Err(reason); }
    let row = row.ok_or(R::NoThread)?;
    if ctx.agent_id.is_empty() || ctx.session_key.is_empty()
        || ctx.agent_id != row.agent_id || ctx.session_key != row.session_key {
        return Err(R::HistoryDiverged);
    }
    if ctx.runtime.as_str() != row.runtime { return Err(R::Failover); }
    if ctx.gateway_epoch.len() != 32 || ctx.gateway_epoch != row.gateway_epoch { return Err(R::EpochChanged); }
    if !ctx.seal_valid { return Err(R::SealInvalid); }
    if ctx.retry_after_failure { return Err(R::RetryAfterFailure); }
    if ctx.notice_inserted { return Err(R::NoticeInserted); }
    if ctx.foreign_turns { return Err(R::ThreadForeignTurns); }
    if !ctx.history_valid || ctx.previous_assistant_id <= 0
        || ctx.previous_assistant_id != row.last_assistant_message_id
        || ctx.user_message_id <= ctx.previous_assistant_id
        || ctx.previous_assistant_digest.len() != 32
        || ctx.previous_assistant_digest != row.last_assistant_digest {
        return Err(R::HistoryDiverged);
    }
    if ctx.compressed || ctx.summarized_through_turn != row.summarized_through_turn { return Err(R::Compressed); }
    if ctx.base_digest.len() != 32 || ctx.base_digest != row.base_digest { return Err(R::InstructionsChanged); }
    // CLI permission evidence includes model arguments; name the model change first.
    if ctx.model.is_empty() || ctx.model != row.model || ctx.effort != row.effort { return Err(R::ModelChanged); }
    // Structured digest: cwd, permissions, account. P2 rows without this shape
    // restart once; never infer missing identity from the old metadata.
    if ctx.exec_digest.len() != 96 || row.exec_digest.len() != 96 { return Err(R::PermissionsChanged); }
    if ctx.exec_digest.get(..32) != row.exec_digest.get(..32) { return Err(R::WorkdirChanged); }
    if ctx.exec_digest.get(64..) != row.exec_digest.get(64..) { return Err(R::Failover); }
    if ctx.exec_digest != row.exec_digest { return Err(R::PermissionsChanged); }
    if ctx.cli_version.is_empty() || ctx.cli_version != row.cli_version { return Err(R::CliChanged); }
    Ok(())
}

impl NativeTurnRef {
    pub fn decision(&self) -> ResumeDecision {
        self.outcome.lock().map(|v| *v).unwrap_or(ResumeDecision::Restarted { reason: R::Unguarded })
    }

    pub(crate) fn set_decision(&self, result: Result<(), R>) -> ResumeDecision {
        let decision = match result { Ok(()) => ResumeDecision::Resumed, Err(reason) => ResumeDecision::Restarted { reason } };
        if let Ok(mut value) = self.outcome.lock() { *value = decision; }
        decision
    }

    pub(crate) fn force_restart(&mut self, reason: R) {
        self.failover = true;
        self.set_decision(Err(reason));
    }

    /// P4/P6 call immediately before restoring/spawning. This returns the
    /// authenticated archive AND finalized metadata for a later successful
    /// save; a decision cached in RuntimeContext is not a spawn authorization.
    pub(crate) fn finalize(&self, context: &RuntimeContext, execution: &NativeExecution)
        -> Result<(Self, Option<OpenedSession>), R> {
        let result = self.finalize_inner(context, execution);
        if let Err(reason) = &result { self.set_decision(Err(*reason)); }
        result
    }

    fn finalize_inner(&self, context: &RuntimeContext, execution: &NativeExecution)
        -> Result<(Self, Option<OpenedSession>), R> {
        // A disabled turn never resumes; report that reason before identity checks.
        if !self.enabled { return Err(R::Disabled); }
        if super::sweep::revision(&self.home).ok() != Some(self.cleanup_revision) {
            return Err(R::HistoryDiverged);
        }
        let mut turn = self.clone();
        turn.finalized = false;
        if self.session_id.is_empty() || self.generation.is_empty() || self.session_key.is_empty() {
            return Err(R::HistoryDiverged);
        }
        if context.home_dir != self.home || context.agent_dir.as_ref() != Some(&self.agent_dir)
            || context.agent_id != self.agent_id || context.system_prompt != self.full_system {
            return Err(R::HistoryDiverged);
        }
        let (enabled, sandboxed, config_digest) = super::chat::effective_config(&self.home, &self.agent_dir)?;
        turn.enabled &= enabled;
        turn.sandboxed &= sandboxed && execution.sandboxed;
        turn.protected |= duduclaw_core::execution_gate::isolation_required();
        turn.explore |= crate::explore_lane::in_explore();
        turn.team_role |= crate::runtime::ROLE_COST_ATTRIBUTION.try_with(|_| ()).is_ok();
        if !turn.enabled { return Err(R::Disabled); }
        if config_digest != self.config_digest { return Err(R::PermissionsChanged); }
        turn.failover |= execution.failover || execution.runtime != self.runtime;
        turn.model = execution.model.clone();
        turn.effort = execution.effort.clone();
        turn.cli_version = execution.cli_version.clone();
        if context.model != execution.model { return Err(R::ModelChanged); }
        let permissions = execution.permissions.as_ref().filter(|v| !v.is_empty()).ok_or(R::PermissionsChanged)?;
        let workdir = execution.workdir.as_ref().ok_or(R::WorkdirChanged)?;
        let account = execution.account.as_ref().filter(|v| !v.is_empty()).ok_or(R::Failover)?;
        let override_dir = crate::runtime::spawn_work_dir_override();
        // Serialize paths without lossy Unicode conversion, binding both the
        // resolved cwd and caller override. Serialization failure denies.
        let cwd = serde_json::to_vec(&(workdir, override_dir)).map_err(|_| R::WorkdirChanged)?;
        turn.exec_digest = digest(cwd);
        turn.exec_digest.extend(digest(serde_json::to_vec(&(&config_digest, permissions))
            .map_err(|_| R::PermissionsChanged)?));
        turn.exec_digest.extend(digest(account));
        let store = NativeSessionStore::open(&self.home).map_err(|_| R::SealInvalid)?;
        turn.gateway_epoch = store.gateway_epoch().to_vec();
        let opened = match store.load_for_resume(self.runtime.as_str(), &self.agent_id, &self.session_id, &self.generation) {
            Ok(opened) => { turn.load_failure = None; opened }
            Err(reason) => { turn.load_failure = Some(reason); None }
        };
        turn.seal_valid = opened.is_some();
        let decision = eligibility(&turn, opened.as_ref().map(|v| &v.row));
        turn.finalized = decision.is_ok();
        turn.set_decision(decision);
        // Restart also needs fresh digests for sealing the new successful turn.
        Ok((turn, if decision.is_ok() { opened } else { None }))
    }

    /// Only call after finalize returned an archive. The caller retains the
    /// original context/prompt for a missing-native-session full retry.
    pub(crate) fn resume_input(&self, context: &RuntimeContext) -> Option<(RuntimeContext, PreparedPrompt)> {
        if !self.finalized || self.decision() != ResumeDecision::Resumed
            || context.system_prompt != self.full_system || context.home_dir != self.home
            || context.agent_id != self.agent_id || context.agent_dir.as_ref() != Some(&self.agent_dir) { return None; }
        let mut resumed = context.clone();
        resumed.native = Some(self.clone());
        resumed.system_prompt = self.base.clone();
        resumed.conversation_history.clear();
        let prompt = PreparedPrompt::template("<turn_context>\n{context}\n</turn_context>\n\n{message}", &[
            ("context", PreparedPrompt::data(&self.volatile)), ("message", self.current.clone()),
        ]);
        Some((resumed, prompt))
    }

    pub(crate) fn record(&self) {
        let decision = self.decision();
        let (outcome, reason) = decision.labels();
        tracing::info!(runtime = self.runtime.as_str(), outcome, reason, "native_resume_total");
        super::stats::increment(self.runtime, decision);
        if let Err(error) = NativeSessionStore::open(&self.home)
            .and_then(|store| store.record_resume(&self.agent_id, decision)) {
            tracing::warn!(%error, "Native resume daily counter unavailable");
        }
    }
}

#[cfg(test)]
#[path = "eligibility_tests.rs"]
pub(crate) mod tests;
