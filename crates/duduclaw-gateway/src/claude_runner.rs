//! Shared helper for calling the Claude CLI (Claude Code SDK) on behalf of an agent.
//!
//! Used by both the cron scheduler and the agent dispatcher.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use duduclaw_agent::registry::AgentRegistry;
// Trait must be in scope to call `.complete()` / `.stream()` on providers.
use duduclaw_llm::ChatProvider as _;
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::failover::FailoverManager;
use crate::failover::model::{
    emit_llm_fallback_audit, format_fallback_error_message, is_llm_fallback_error,
};

/// Shared `Arc<TaskStore>` injected by `server.rs` at startup so
/// `build_pending_tasks_section` reuses the gateway-owned connection
/// instead of opening a fresh SQLite connection per agent invocation.
///
/// The fallback path (open-per-call) is kept for tests and for graceful
/// degradation if the store injection somehow fails to run.
static SHARED_TASK_STORE: OnceLock<Arc<crate::task_store::TaskStore>> = OnceLock::new();

/// Register the shared `TaskStore` for use by `build_pending_tasks_section`.
/// Idempotent — only the first call takes effect. Called once from `server.rs`
/// after the store is opened.
pub fn set_shared_task_store(store: Arc<crate::task_store::TaskStore>) {
    let _ = SHARED_TASK_STORE.set(store);
}

/// Build a system prompt from an agent's loaded markdown files.
///
/// Skills are sorted alphabetically by name to ensure deterministic byte
/// sequences across calls — this maximizes prompt cache hit rates.
///
/// `citation_ctx`: when present, wiki pages injected here are recorded into
/// the global `CitationTracker` keyed by `(agent_id, turn_id, session_id)`.
/// `session_id` is None when the dispatcher chain doesn't carry session
/// context (e.g. cron-triggered tasks); the per-conversation cap then
/// degrades to a per-turn cap, which is conservative.
/// (review B2 — sub-agent dispatch was previously bypassing trust feedback.)
fn build_system_prompt(
    agent: &duduclaw_agent::LoadedAgent,
    citation_ctx: Option<(&str, &str, Option<&str>)>,
    // `config.toml [general] default_language`, when set — see
    // `crate::prompt_identity` for the rationale. `None` preserves the
    // pre-existing "follow the user's input language" behaviour.
    default_language: Option<&str>,
) -> std::io::Result<String> {
    // #11 (2026-05-12) — Minimal mode shortcut. Same opt-in flag as the
    // channel_reply path so an agent's mode choice is global. Cron path
    // routes through here, so flipping the flag also covers cron.
    if agent.config.prompt.mode == duduclaw_core::types::PromptMode::Minimal {
        let sender_block = ""; // citation_ctx doesn't carry a sender — minimal omits.
        let pinned = "";
        return crate::prompt_minimal::build_minimal_system_prompt(
            agent,
            sender_block,
            pinned,
            default_language,
        );
    }

    let mut parts = Vec::new();
    // Mirror `parts` with labelled byte counts for the prompt-size audit
    // log. Cheap (one usize per push) and gives operators per-section
    // visibility when the 200K cliff fires.
    let mut audit: Vec<crate::prompt_audit::PromptSection> = Vec::new();

    let mut profile = duduclaw_core::profile_sections::ProfileSections::load(&agent.dir)?;
    let display_name = if agent.config.agent.display_name.trim().is_empty() {
        &agent.config.agent.name
    } else {
        &agent.config.agent.display_name
    };
    profile.set_identity_directive(crate::prompt_identity::identity_and_language_section(
        display_name, default_language,
    ));
    let mut contract = None;
    for section in profile.rendered(duduclaw_core::profile_sections::ProfileRenderOptions {
        headings: true,
        ..Default::default()
    }) {
        if section.kind == duduclaw_core::profile_sections::ProfileSectionKind::Contract {
            contract = Some(section.content);
            continue;
        }
        audit.push(crate::prompt_audit::PromptSection::new(section.kind.label(), &section.content));
        parts.push(section.content);
    }

    audit.push(crate::prompt_audit::PromptSection::new(
        "delegation_guidance",
        crate::prompt_identity::DELEGATION_GUIDANCE,
    ));
    parts.push(crate::prompt_identity::DELEGATION_GUIDANCE.to_string());

    // Sort skills by name for deterministic ordering (cache-friendly).
    // Apply the employee's budget (with a 10 KB floor) or explicit unlimited
    // setting, and report any omitted skills in the truncation footer.
    let mut skills: Vec<_> = agent.skills.iter().collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    let pairs: Vec<(String, String)> = skills
        .iter()
        .map(|s| (s.name.clone(), s.content.trim_end().to_string()))
        .collect();
    let (rendered, footer) = crate::prompt_audit::budgeted_legacy_skills(
        &pairs,
        crate::prompt_audit::legacy_skill_byte_cap(&agent.config.evolution),
    );
    let mut skills_total_bytes: usize = 0;
    for s in rendered {
        skills_total_bytes += s.len();
        parts.push(s);
    }
    if let Some(note) = footer {
        skills_total_bytes += note.len();
        parts.push(note);
    }
    if skills_total_bytes > 0 {
        audit.push(crate::prompt_audit::PromptSection {
            label: "skills",
            bytes: skills_total_bytes,
        });
    }

    // The employee-wide memory and wiki have no route/session filter.
    let allow_shared_knowledge = crate::cron_scheduler::routed::current_execution().is_none();
    if allow_shared_knowledge && let Some(memory) = &agent.memory {
        let s = format!("# Memory\n{}", memory.trim_end());
        audit.push(crate::prompt_audit::PromptSection::new("memory", &s));
        parts.push(s);
    }

    // Wiki knowledge injection — L0 (Identity) + L1 (Core) pages
    let wiki_dir = agent.dir.join("wiki");
    if allow_shared_knowledge && wiki_dir.exists() {
        let store = duduclaw_memory::WikiStore::new(wiki_dir);
        let result = match citation_ctx {
            Some((agent_id, turn_id, session_id)) => {
                let tracker = duduclaw_memory::feedback::global_tracker();
                store.build_injection_context_with_citations(
                    6000, agent_id, turn_id, session_id, &tracker,
                )
            }
            None => store.build_injection_context(6000),
        };
        match result {
            Ok(wiki_ctx) if !wiki_ctx.is_empty() => {
                let s = format!("# Wiki Knowledge\n{}", wiki_ctx.trim_end());
                audit.push(crate::prompt_audit::PromptSection::new("wiki", &s));
                parts.push(s);
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("Wiki injection failed in dispatcher: {e}");
            }
        }
    }

    // Reinforce operator boundaries after skills, memory and wiki context.
    if let Some(content) = contract {
        audit.push(crate::prompt_audit::PromptSection::new("contract", &content));
        parts.push(content);
    }

    crate::prompt_audit::maybe_log_breakdown(
        &agent.config.agent.name,
        "claude_runner",
        &audit,
        crate::prompt_audit::DEFAULT_EMIT_THRESHOLD_BYTES,
    );

    Ok(parts.join("\n\n---\n\n"))
}

/// Build a concise "## Your Task Queue" section from the Task Board.
///
/// Pulls up to 5 open tasks (in_progress → todo → blocked, ordered by
/// priority urgent→low) assigned to `agent_id` and renders a bullet list
/// plus a reminder of the MCP tools available for task management.
///
/// Returns `None` when the agent has no pending tasks — callers should
/// skip appending the section in that case to keep the prompt tight.
/// U4: fetch the agent's co-edited plan checklist (shared store first,
/// per-call fallback — same access pattern as the task-queue section).
/// Any store/query failure ⇒ `None`, never an error into the reply path.
async fn plan_section_for_agent(home_dir: &Path, agent_id: &str) -> Option<String> {
    let shared = SHARED_TASK_STORE.get().cloned();
    let fallback_store;
    let store: &crate::task_store::TaskStore = match shared.as_deref() {
        Some(s) => s,
        None => {
            fallback_store = crate::task_store::TaskStore::open(home_dir).ok()?;
            &fallback_store
        }
    };
    match store.plan_prompt_section(agent_id).await {
        Ok(section) => section,
        Err(e) => {
            tracing::debug!(agent = %agent_id, error = %e, "plan section omitted from system prompt");
            None
        }
    }
}

async fn build_pending_tasks_section(home_dir: &Path, agent_id: &str) -> Option<String> {
    // Prefer the shared store (one SQLite connection for the whole
    // gateway process — avoids WAL write-lock contention on high-volume
    // channel replies). Fall back to per-call open only when the
    // injection hasn't run yet (tests, or a race at startup).
    let shared = SHARED_TASK_STORE.get().cloned();
    let fallback_store;
    let store: &crate::task_store::TaskStore = match shared.as_deref() {
        Some(s) => s,
        None => {
            fallback_store = match crate::task_store::TaskStore::open(home_dir) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(
                        agent = %agent_id,
                        error = %e,
                        "task queue omitted from system prompt — TaskStore open failed"
                    );
                    return None;
                }
            };
            &fallback_store
        }
    };

    let mut all: Vec<crate::task_store::TaskRow> = Vec::new();
    // `pending` = durable dispatch-engine tasks awaiting a claim — they must be
    // surfaced here or nobody ever sees them (MED finding, 2026-07 review).
    for status in &["in_progress", "todo", "pending", "blocked"] {
        if let Ok(mut rows) = store.list_tasks(Some(status), Some(agent_id), None).await {
            all.append(&mut rows);
        }
    }
    // Task audience (U6): the same rule as MCP `tasks_list`. The board lists
    // only this employee's own assigned tasks, which the rule lets their
    // owner read, so today this removes nothing; it keeps the board on the
    // one predicate if the query ever widens.
    all.retain(|row| {
        crate::review_evidence::audience::agent_may_read_task_row(home_dir, agent_id, row)
    });
    if all.is_empty() {
        return None;
    }

    let priority_rank = |p: &str| match p {
        "urgent" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    };
    all.sort_by(|a, b| priority_rank(&a.priority).cmp(&priority_rank(&b.priority)));

    let total = all.len();

    // G8 goal chain: resolve the why-chain (Initiative → Project → Issue) for
    // each distinct goal referenced by the shown tasks so agents see the WHY,
    // not just the WHAT. Rendering is deterministic (data-derived only), so the
    // injected block stays byte-stable when the underlying rows are unchanged
    // (prompt-cache friendly). Truncation is CJK-safe (`truncate_chars`).
    let mut goal_chains: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for t in all.iter().take(5) {
        let Some(gid) = t.goal_id.as_deref() else {
            continue;
        };
        if goal_chains.contains_key(gid) {
            continue;
        }
        match store.goal_ancestry(gid).await {
            Ok(chain) if !chain.is_empty() => {
                let mut parts: Vec<String> = chain
                    .iter()
                    .map(|g| duduclaw_core::truncate_chars(&g.title, 40))
                    .collect();
                // The leaf goal carries the immediate "why" — append it.
                if let Some(leaf) = chain.last() {
                    let why = leaf.description.trim();
                    if !why.is_empty() {
                        if let Some(last) = parts.last_mut() {
                            *last = format!("{last} ({})", duduclaw_core::truncate_chars(why, 80));
                        }
                    }
                }
                goal_chains.insert(gid.to_string(), parts.join(" → "));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(goal = %gid, error = %e, "goal ancestry lookup failed — omitted");
            }
        }
    }

    let shown: Vec<String> = all
        .iter()
        .take(5)
        .enumerate()
        .map(|(i, t)| {
            let extra = match t.status.as_str() {
                "blocked" => t
                    .blocked_reason
                    .as_deref()
                    .map(|r| format!(" — blocked: {r}"))
                    .unwrap_or_default(),
                "in_progress" => " [in progress]".to_string(),
                "pending" => " [unclaimed — use tasks_claim]".to_string(),
                _ => String::new(),
            };
            let goal_line = t
                .goal_id
                .as_deref()
                .and_then(|gid| goal_chains.get(gid))
                .map(|chain| format!("\n   Goal: {chain}"))
                .unwrap_or_default();
            format!(
                "{}. [{}] {}{}{}",
                i + 1,
                t.priority,
                t.title,
                extra,
                goal_line
            )
        })
        .collect();
    let more = if total > 5 {
        format!("\n+{} more — call tasks_list to see all", total - 5)
    } else {
        String::new()
    };
    Some(format!(
        "## Your Task Queue ({total} pending)\n{}{}\n\n\
         Use `tasks_list`, `tasks_claim`, `tasks_update`, `tasks_complete`, `tasks_block` \
         to manage these, and `activity_post` to report progress without changing status. \
         Claimed tasks are leased: on long-running work, call `tasks_renew` every few \
         minutes or the lease expires and the task is reclaimed.",
        shown.join("\n"),
        more,
    ))
}

/// Caller-imposed overrides for one preloaded-agent dispatch.
///
/// Team-as-Agent live round 3 (`DESIGN-team-as-agent-2026-09.md` §4.3, E2/E3)
/// needs three things a role member's dispatch must do differently from an
/// ordinary agent's, and nothing else:
///
/// * **`work_dir`** — run in the employee's workspace, not the member's
///   throwaway scaffold, so files the member writes survive immediate GC.
/// * **`allow_cross_family_failover`** — `false` for a role member, so an
///   executor configured for codex can never be silently answered by Claude
///   and logged as codex. The round degrades explicitly instead.
/// * **`mcp_config_path`** — with the cwd moved, the Claude CLI would
///   auto-discover the *employee's* `.mcp.json` and the member would speak as
///   its parent. Naming the member's own file (plus `--strict-mcp-config`)
///   keeps cwd and identity independent.
///
/// [`Default`] is the pre-existing behaviour on every field, so every caller
/// that does not opt in is byte-identical.
#[derive(Debug, Clone)]
pub struct DispatchOverrides {
    pub work_dir: Option<PathBuf>,
    pub allow_cross_family_failover: bool,
    pub mcp_config_path: Option<PathBuf>,
}

impl Default for DispatchOverrides {
    fn default() -> Self {
        Self {
            work_dir: None,
            // `true` is what every pre-existing caller did.
            allow_cross_family_failover: true,
            mcp_config_path: None,
        }
    }
}

/// The identity half of a spawn, when it is not simply "the cwd".
///
/// Normally a Claude CLI spawn's cwd IS the agent directory, so one path
/// answers both "where does this run" and "whose config is this". A team role
/// member breaks that tie (see [`DispatchOverrides`]); these two fields carry
/// the identity half down to [`prepare_claude_cmd`] without changing what
/// `work_dir` means anywhere. Both `None` ⇒ every argv and config read is
/// byte-identical to before this type existed.
#[derive(Debug, Clone, Copy, Default)]
struct SpawnIdentity<'a> {
    /// Only positively identified employee work may raise the utility budget.
    work_turn: bool,
    /// Directory whose `agent.toml` supplies identity-scoped config —
    /// `[model] effort`, `[capabilities] scoped_tools` grants, minimal-context
    /// resolution. Falls back to `work_dir`.
    config_dir: Option<&'a Path>,
    /// Explicit `--mcp-config` source file. Falls back to cwd auto-discovery.
    mcp_config: Option<&'a Path>,
}

/// Resolve the effective working directory for a Claude CLI subprocess:
/// the agent's own directory when it exists.
fn effective_work_dir(agent_dir: &Path) -> Option<PathBuf> {
    agent_dir.exists().then(|| agent_dir.to_path_buf())
}

/// Look up an agent from the registry and route to the best model.
///
/// Routing logic per agent:
/// 1. If agent has `model.local` with `prefer_local = true` and local engine is available
///    → try local inference first
/// 2. If local fails or is not configured → fall back to Claude Code SDK via AccountRotator
///
/// Local inference and account rotation are completely separate paths.
pub async fn call_claude_for_agent(
    home_dir: &Path,
    registry: &Arc<RwLock<AgentRegistry>>,
    agent_id: &str,
    prompt: &str,
) -> Result<String, String> {
    call_claude_for_agent_with_type(
        home_dir,
        registry,
        agent_id,
        prompt,
        crate::cost_telemetry::RequestType::Chat,
    )
    .await
}

/// Like [`call_claude_for_agent`] but allows specifying the request type for telemetry.
///
/// Delegation context (depth, origin, sender) is read from the [`DELEGATION_ENV`]
/// task-local — set by the dispatcher before calling this function.
pub async fn call_claude_for_agent_with_type(
    home_dir: &Path,
    registry: &Arc<RwLock<AgentRegistry>>,
    agent_id: &str,
    prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
) -> Result<String, String> {
    // Box before the recording/context wrappers capture the runtime future.
    // Their debug poll frames otherwise leave too little of a 2 MiB worker
    // stack for the spawn budget gate's full agent.toml deserialization.
    invoke_recorded(
        home_dir,
        agent_id,
        prompt,
        request_type,
        Box::pin(call_claude_for_agent_impl(
            home_dir,
            registry,
            agent_id,
            prompt,
            request_type,
            None,
            DispatchOverrides::default(),
        )),
    )
    .await
}

/// Wrap one dispatcher invocation with dispatch-run recording — the LWM D4
/// observability gap: 202 intraday cron runs left zero rows anywhere the
/// dashboard could read (`runs.list` folds channel sessions only, and the
/// `run_steps` step stream was channel_reply-exclusive). Cron/Dispatch
/// invocations now land one `dispatch_runs` row (+ per-tool steps under
/// `dispatch:<run_id>`) in `run_steps.db`.
///
/// Chat/Evolution invocations pass through untouched (channel runs and
/// evolution events already have their own surfaces — no double-recording).
/// Recording is strictly fail-open: a store failure never affects the reply.
pub(crate) async fn invoke_recorded<F>(
    home_dir: &Path,
    agent_id: &str,
    prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
    fut: F,
) -> Result<String, String>
where
    F: std::future::Future<Output = Result<String, String>> + Send,
{
    use crate::cost_telemetry::RequestType as RT;
    // Every runner invocation is execution/assignment, including calls whose
    // telemetry type is Chat. Scope the full run so retries and failover retain it.
    let fut = crate::on_behalf_of::access::MAIN_TURN_USE.scope(
        crate::on_behalf_of::access::MainUse::Assign, fut,
    );
    let fut = crate::process_group::with_class(crate::process_group::request_class(request_type), fut);
    let connector_snapshot = std::sync::Arc::new(std::sync::Mutex::new(crate::egress_guard::ConnectorSnapshot::unknown()));
    let snapshot_after_run = connector_snapshot.clone();
    let fut = crate::runtime_turn::scope(agent_id, async move {
        let result = fut.await;
        let turn = crate::runtime_turn::current();
        let refs = crate::egress_guard::query_turn(agent_id, turn.as_deref()).connector_snapshot();
        if let Ok(mut snapshot) = snapshot_after_run.lock() { *snapshot = refs; }
        result
    });
    let fut = crate::computer_use_sessions::attended_call::runtime_scope(
        request_type == RT::Chat,
        crate::on_behalf_of::context::scope(home_dir, agent_id, fut),
    );
    let fut =
        crate::autonomous_runtime::request_scope(home_dir, agent_id, request_type != RT::Chat, fut);
    if !matches!(request_type, RT::Cron | RT::Dispatch) {
        return fut.await;
    }
    if request_type == RT::Cron
        && let Some(identity) = crate::cron_scheduler::routed::current_execution()
    {
        // Empty model history and one-shot CLI remain unchanged. Stamp host
        // audit/egress with the occurrence, and bypass employee-wide previews
        // and automatic knowledge distillation for this call.
        return crate::memory_provenance::DISPATCH_RUN.scope(
            Some((identity.session.clone(), identity.run.clone())),
            duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(
                Some(identity.session),
                duduclaw_memory::feedback::CURRENT_TURN_ID.scope(Some(identity.run), fut),
            ),
        ).await;
    }
    // The implementation resolves the provider from registry/preloaded
    // configuration. Default false: a preflight failure publishes no steps.
    let live_claude_steps = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fut = LIVE_CLAUDE_STEPS.scope(live_claude_steps.clone(), fut);
    let started_at = chrono::Utc::now().to_rfc3339();
    // P2-B M-6: the run key is minted before the spawn and handed to it, so
    // MCP memory writes made during the run and the post-run distillation
    // below share one source.
    let run_session = format!("{}:{agent_id}", request_type.as_str());
    let run_key = crate::memory_provenance::new_dispatch_run_key();
    // Knowledge-base reads during the run: no person is in the loop, so the
    // run is a system turn (public / internal collections granted to the
    // employee), keyed by the run id every runtime hands to its MCP server.
    let _knowledge_run =
        crate::knowledge::turn_requesters::register_run(agent_id, &run_key, request_type.as_str());
    let fut = crate::memory_provenance::DISPATCH_RUN
        .scope(Some((run_session.clone(), run_key.clone())), fut);
    // Native-tool collection: REUSE an outer scope when the goal loop already
    // installed one — installing a nested scope would shadow it and starve
    // the settle-side evidence consumers (forward-model observe / grounding /
    // judge digest). Cloning the accumulated events is read-only. Only when
    // no scope exists (plain cron / bus dispatch) do we install our own.
    let outer_scope = crate::runtime::NATIVE_TOOL_COLLECTOR
        .try_with(|_| ())
        .is_ok();
    // Keep execution evidence in the existing collector, but never replay its
    // raw names (or earlier invocations) to dashboards. Metadata has its own
    // per-invocation gate and uses the advertised inventory at each call.
    let step_gate = Arc::new(crate::thinking::DispatchStepGate::new(home_dir, agent_id));
    let fut = crate::thinking::DISPATCH_STEP_GATE.scope(step_gate.clone(), fut);
    let result = if outer_scope {
        fut.await
    } else {
        let collector: std::sync::Arc<std::sync::Mutex<Vec<crate::runtime::NativeToolEvent>>> =
            Default::default();
        crate::runtime::NATIVE_TOOL_COLLECTOR.scope(collector, fut).await
    };
    if let Err(error) = &result {
        if let Some(outcome) = crate::work_outcome::WorkOutcome::decode(error) {
            let row = serde_json::json!({ "event":"dispatch_work_outcome", "agent":agent_id,
                "reason_code":outcome.code(), "reference_id":run_key, "timestamp":chrono::Utc::now().to_rfc3339() });
            if let Err(error) = crate::trajectory_guard::append_anomaly(home_dir, &row) { tracing::warn!(%error, "dispatch outcome audit append failed"); }
        }
    }
    let ended_at = chrono::Utc::now().to_rfc3339();
    let (status, preview_out) = match &result {
        Ok(text) => ("completed".to_string(), text.clone()),
        Err(e) => ("error".to_string(), e.clone()),
    };
    let steps = step_gate.finish();
    if let Some(store) = crate::run_steps::shared_store(home_dir) {
        let agent = agent_id.to_string();
        let source = request_type.as_str().to_string();
        // Store masks + caps again; this pre-trim just bounds the move.
        let preview_in = duduclaw_core::truncate_chars(&duduclaw_security::credential_detect::mask(prompt), 500);
        let watch_run_key = run_key.clone();
        let live_home = home_dir.to_path_buf();
        let publish_live = live_claude_steps.load(std::sync::atomic::Ordering::Relaxed);
        let _ = tokio::task::spawn_blocking(move || {
            match store.record_dispatch_run(
                &agent,
                &source,
                &started_at,
                &ended_at,
                &status,
                &preview_in,
                &preview_out,
                &steps,
            ) {
                Ok(id) => {
                    let _ = store.attach_computer_watches(&agent, &watch_run_key, id);
                    publish_dispatch_steps(&live_home, &agent, id, &steps, 0, publish_live);
                }
                Err(e) => tracing::debug!(error = %e, "dispatch run record failed (ignored)"),
            }
        })
        .await;
    }

    // Knowledge/memory extraction for scheduled work (LWM D4 finding #2):
    // the whole distillation pipeline (`wiki_ingest::run_ingest` → memory
    // facts + auto wiki pages) hung exclusively off the channel-reply path,
    // so a cron-driven agent accumulated NOTHING in four days of real
    // decisions (observer: not even a memory.db). Feed successful Cron/
    // Dispatch runs through the same pipeline, throttled to one ingest per
    // agent per hour — intraday crons repeat every 3 minutes with mostly
    // identical content, and `classify_for_ingest`'s cloud indicators would
    // otherwise burn a utility call per patrol. Fail-open: throttle-file
    // errors just skip this round's ingest.
    if let Ok(reply) = &result {
        if !reply.trim().is_empty() && ingest_throttle_acquire(home_dir, agent_id) {
            let user_text = duduclaw_security::credential_detect::mask(prompt);
            let reply = duduclaw_security::credential_detect::mask(reply);
            let agent = agent_id.to_string();
            let home = home_dir.to_path_buf();
            let memory_db = home_dir.join("memory.db");
            let session = run_session.clone();
            // R-L1: captured before the spawn (task-locals do not cross it).
            let origin = crate::decision_notify::origin_target();
            // P2-B: one host-made DispatchRun source per run (the shared
            // `cron:<agent>` session has no message ids; the run is keyed by
            // the run key minted before the spawn, M-6).
            let sources = vec![crate::memory_provenance::dispatch_run_source_for(
                &session,
                &run_key,
                chrono::Utc::now(),
            )];
            let connectors = connector_snapshot.lock().map(|snapshot| snapshot.clone())
                .unwrap_or_else(|_| crate::egress_guard::ConnectorSnapshot::unknown());
            let ingest_scope = crate::autonomous_runtime::capture();
            tokio::spawn(async move {
                crate::autonomous_runtime::restore(ingest_scope,
                    crate::memory_provenance::CONNECTOR_STAMPS.scope(connectors, crate::wiki_ingest::run_ingest(
                        &user_text, &reply, &agent, "system", &home, &memory_db, &session, origin,
                        sources,
                    )))
                .await;
            });
        }
    }
    result
}

/// Sliding one-hour throttle for dispatch-path ingestion, keyed per agent by
/// a stamp file's mtime. Returns `true` (and refreshes the stamp) when this
/// invocation may ingest. Any filesystem error skips ingestion (fail-open
/// toward "no extra cost", never toward "burn a call").
fn ingest_throttle_acquire(home_dir: &Path, agent_id: &str) -> bool {
    const THROTTLE_SECS: u64 = 3600;
    if !duduclaw_core::is_valid_agent_id(agent_id) {
        return false;
    }
    let dir = home_dir.join("ingest_throttle");
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let stamp = dir.join(format!("{agent_id}.stamp"));
    if let Ok(meta) = std::fs::metadata(&stamp) {
        if let Ok(modified) = meta.modified() {
            match modified.elapsed() {
                Ok(age) if age.as_secs() < THROTTLE_SECS => return false,
                // Future mtime (clock skew) — treat as fresh, skip.
                Err(_) => return false,
                _ => {}
            }
        }
    }
    std::fs::write(&stamp, chrono::Utc::now().to_rfc3339()).is_ok()
}

/// O2 (ephemeral sub-agent synthesis): like [`call_claude_for_agent_with_type`]
/// but for an agent loaded from disk instead of the registry. Ephemeral
/// scaffolds live under `<home>/agents/.ephemeral/` where the registry scan
/// never sees them — `crate::ephemeral::dispatch` loads the scaffold and
/// threads it through here so the full delegation path (tier routing guard,
/// capabilities → allowed/disallowed tools, rotation/PTY/local offload,
/// cost telemetry) applies unchanged.
pub async fn call_claude_for_agent_preloaded(
    home_dir: &Path,
    registry: &Arc<RwLock<AgentRegistry>>,
    agent: &duduclaw_agent::LoadedAgent,
    prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
) -> Result<String, String> {
    call_claude_for_agent_preloaded_with(
        home_dir,
        registry,
        agent,
        prompt,
        request_type,
        DispatchOverrides::default(),
    )
    .await
}

/// Dispatch run ids are assigned only at persistence, so these compact step
/// invalidations arrive at completion. Non-Claude runs remain available through
/// runs.get, but do not publish a live step stream in this implementation.
fn publish_dispatch_steps(
    home: &Path, agent_id: &str, run_id: i64, steps: &[(String, bool)],
    start: usize, is_claude: bool,
) {
    if !is_claude { return; }
    let run_id = format!("dispatch:{run_id}");
    for (tool, _) in steps.iter().skip(start) {
        crate::live_events::publish_step(home, agent_id, &run_id, tool, "finished");
    }
}

/// [`call_claude_for_agent_preloaded`] with caller-imposed
/// [`DispatchOverrides`]. `DispatchOverrides::default()` ⇒ identical
/// behaviour, which is exactly what the plain entry point passes.
///
/// The overrides reach non-Claude runtimes through the
/// [`crate::runtime::SPAWN_OVERRIDE`] task-local scoped here (a task-local
/// threads transparently through the whole async call chain, so
/// `runtime_dispatch::AgentPrompt` and `RuntimeContext` need no new field);
/// the Claude CLI path reads them directly from the struct below.
pub async fn call_claude_for_agent_preloaded_with(
    home_dir: &Path,
    registry: &Arc<RwLock<AgentRegistry>>,
    agent: &duduclaw_agent::LoadedAgent,
    prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
    overrides: DispatchOverrides,
) -> Result<String, String> {
    let agent_id = agent.config.agent.name.clone();
    let spawn_override = crate::runtime::SpawnOverride {
        work_dir: overrides.work_dir.clone(),
    };
    crate::runtime::SPAWN_OVERRIDE
        .scope(
            spawn_override,
            invoke_recorded(
                home_dir,
                &agent_id,
                prompt,
                request_type,
                // Same boundary for ephemeral agents and team role members.
                Box::pin(call_claude_for_agent_impl(
                    home_dir,
                    registry,
                    &agent_id,
                    prompt,
                    request_type,
                    Some(agent),
                    overrides,
                )),
            ),
        )
        .await
}

/// OTel `gen_ai.system` for a runtime.
///
/// For the vendor-native backends this is the vendor's semconv name (the
/// values Anthropic/OpenAI/Google/xAI backends are conventionally reported
/// under); for a multi-vendor CLI shell — Copilot, Cursor, OpenCode, Kiro,
/// which serve whichever model the user selected — there IS no single vendor,
/// so the runtime id is reported instead. That is the most specific true
/// statement available, and it is better than picking one vendor at random.
fn gen_ai_system_for(provider: duduclaw_core::types::RuntimeType) -> &'static str {
    use duduclaw_core::types::RuntimeType as R;
    match provider {
        R::Claude => "anthropic",
        R::Codex | R::OpenAiCompat => "openai",
        R::Grok => "xai",
        R::Qwen => "alibaba",
        R::Kimi => "moonshot",
        R::Vibe => "mistral",
        // Multi-vendor shells: report the shell, not a guessed vendor.
        other => other.as_str(),
    }
}

/// Record the resolved runtime on the current `invoke_agent` span.
fn record_runtime_on_span(provider: duduclaw_core::types::RuntimeType) {
    let span = tracing::Span::current();
    span.record(crate::otel::attrs::SYSTEM, gen_ai_system_for(provider));
    span.record(crate::otel::attrs::PROVIDER_NAME, provider.as_str());
}

// OTel GenAI semconv (Development): root `invoke_agent` span for one
// dispatcher agent run (sub-agent delegation / cron / bus tasks). Attribute
// names centralized in `crate::otel`; model + usage are resolved mid-flight
// and recorded post-hoc (usage in `call_claude_streaming` / the chat spans).
//
// WP-B: `gen_ai.system` / `gen_ai.provider.name` start `Empty` and are recorded
// once the agent's `[runtime] provider` is resolved a few lines into the body.
// They used to be the literal `"anthropic"`, which meant every Qwen / Kimi /
// Copilot / Grok run was attributed to Anthropic in the trace — cost and
// latency dashboards split by provider were silently wrong for every non-Claude
// agent. There is no correct value to hard-code here: this span covers ALL
// runtimes.
#[tracing::instrument(
    name = "invoke_agent",
    skip_all,
    fields(
        gen_ai.operation.name = "invoke_agent",
        gen_ai.system = tracing::field::Empty,
        gen_ai.provider.name = tracing::field::Empty,
        gen_ai.agent.name = %agent_id,
        gen_ai.request.model = tracing::field::Empty,
        gen_ai.usage.input_tokens = tracing::field::Empty,
        gen_ai.usage.output_tokens = tracing::field::Empty,
    )
)]
async fn call_claude_for_agent_impl(
    home_dir: &Path,
    registry: &Arc<RwLock<AgentRegistry>>,
    agent_id: &str,
    prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
    preloaded: Option<&duduclaw_agent::LoadedAgent>,
    // Team-as-Agent role members only; `DispatchOverrides::default()` is what
    // every other caller passes and is behaviourally a no-op.
    overrides: DispatchOverrides,
) -> Result<String, String> {
    crate::isolation_readiness::check_execution()?;
    // Resolve before credential ingestion, hook installation or model probes.
    // The owned snapshot releases the registry guard before any run awaits.
    let resolved = if let Some(agent) = preloaded {
        crate::entry_gate::resolve_loaded_for_background(home_dir, agent, agent_id)
            .and_then(|mut turn| {
                // Preloaded callers may select an ephemeral tier. Team roles
                // must retain their frozen pair, never substitute another model.
                let model = &agent.config.model.preferred;
                if !overrides.allow_cross_family_failover {
                    crate::runtime_config::ensure_model_provider(model, turn.runtime_settings.provider)
                        .map_err(|_| (crate::entry_gate::EntryRefusal::ModelProviderMismatch {
                            model: model.clone(), provider: turn.runtime_settings.provider,
                        }, turn.runtime_settings.first_fallback()))?;
                }
                turn.model = crate::entry_gate::check_model(agent_id, model, turn.runtime_settings.provider)
                    .map_err(|refusal| (refusal, turn.runtime_settings.first_fallback()))?;
                Ok(turn)
            })
    } else {
        let reg = registry.read().await;
        let resolved_id = if agent_id == "default" {
            reg.main_agent().map(|agent| agent.config.agent.name.as_str()).unwrap_or(agent_id)
        } else { agent_id };
        match reg.get(resolved_id) {
            Some(agent) => match crate::runtime_dispatch::chat_turn_config(Some(&agent.dir)) {
                Some(turn) => Ok((*turn).clone()),
                None => crate::entry_gate::resolve_loaded_for_background(home_dir, agent, resolved_id),
            },
            None => Err((crate::entry_gate::EntryRefusal::AgentNotFound, None)),
        }
    };
    let snapshot = Arc::new(resolved.map_err(|(refusal, fallback)| {
        warn!(agent = %agent_id, code = refusal.code(), ?refusal, "background entry refused");
        crate::entry_gate::background_refusal_with_fallback(&refusal, fallback)
    })?);
    crate::runtime_dispatch::with_chat_turn_config(snapshot.clone(), Box::pin(
        call_claude_for_agent_resolved(home_dir, agent_id, prompt, request_type, &snapshot, overrides),
    )).await
}

async fn call_claude_for_agent_resolved(
    home_dir: &Path,
    agent_id: &str,
    prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
    snapshot: &crate::entry_gate::ResolvedTurnConfig,
    overrides: DispatchOverrides,
) -> Result<String, String> {
    #[cfg(test)]
    crate::model_call_probe::record("claude_runner");
    // Cron and direct task calls do not pass through the bus dispatcher.
    let credential_prompt = if matches!(request_type, crate::cost_telemetry::RequestType::Cron | crate::cost_telemetry::RequestType::Dispatch)
        && !crate::credential_ledger::DISPATCH_SCANNED.try_with(|v| *v).unwrap_or(false)
    {
        let source = crate::memory_provenance::DISPATCH_RUN.try_with(|r| r.clone()).ok().flatten()
            .map(|(session, key)| format!("{session}:run:{key}"))
            .unwrap_or_else(|| format!("dispatch:{}", uuid::Uuid::new_v4().simple()));
        let sender = DELEGATION_ENV.try_with(|env| env.get(duduclaw_core::ENV_DELEGATION_SENDER).cloned()).ok().flatten()
            .unwrap_or_else(|| "scheduler".to_string());
        Some(crate::credential_ledger::process_message(home_dir, prompt, &source, &sender, agent_id, "dispatch").await)
    } else { None };
    let prompt = credential_prompt.as_deref().unwrap_or(prompt);
    let agent = &snapshot.registry_agent;

    Box::pin(crate::on_behalf_of::access::check_loaded_main_target_for_execution(
        home_dir, crate::on_behalf_of::current().as_deref(), agent,
    )).await?;

    // Sub-agents inherit a turn id from the dispatch chain via tokio
    // task_local — set by `channel_reply` before invoking the dispatcher.
    // When None (top-level callers, tests), skip citation tracking; we can't
    // pair the citation with a downstream prediction error otherwise.
    //
    // Session id is also propagated so the per-conversation 0.10 cap stays
    // session-scoped across all sub-agent calls within the same channel
    // session (review BLOCKER R2-1).
    let turn_owned = duduclaw_memory::feedback::CURRENT_TURN_ID
        .try_with(|tid| tid.clone())
        .ok()
        .flatten();
    let session_owned = duduclaw_memory::feedback::CURRENT_SESSION_ID
        .try_with(|sid| sid.clone())
        .ok()
        .flatten();
    let citation_ref = turn_owned
        .as_deref()
        .map(|tid| (agent_id, tid, session_owned.as_deref()));
    let default_language =
        crate::prompt_identity::resolve_reply_language(home_dir, &agent.config).await;
    crate::machine_employee::check_loaded(
        home_dir, agent, crate::on_behalf_of::current().as_deref(),
    )?;
    // Only the per-call user message changes; cached system prefixes stay stable.
    let prompt_with_language = crate::prompt_identity::with_reply_language_reminder(
        prompt.to_string(), default_language.as_deref(),
    );
    let prompt = prompt_with_language.as_str();
    let system_prompt = build_system_prompt(agent, citation_ref, default_language.as_deref())
        .map_err(|error| format!("Agent profile unavailable: {error}"))?;
    let agent_name = agent.config.agent.name.clone();
    // `default` may resolve to a named employee. Hooks and MCP authenticate
    // that resolved name, so the alias alone must not be the ledger key.
    crate::runtime_turn::register_current(&agent_name);
    let agent_id = if agent_id == "default" { agent_name.as_str() } else { agent_id };
    let claude_model = snapshot.model.clone();
    let tier_permit = crate::model_tier::require(home_dir, Some(agent_id), &claude_model, crate::model_tier::TierSite::Primary)
        .map_err(crate::model_tier::TierRefusal::into_error)?;
    tier_permit.revalidate().map_err(crate::model_tier::TierRefusal::into_error)?;
    tier_permit.scope(async {
    // OTel: record the resolved model on the `invoke_agent` span.
    tracing::Span::current().record(crate::otel::attrs::REQUEST_MODEL, claude_model.as_str());
    let fallback_model = snapshot.sections.model.fallback.clone().unwrap_or_default();
    let local_config = agent.config.model.local.clone();
    let api_mode = agent.config.model.api_mode.clone();
    let capabilities = agent.config.capabilities.clone();
    // #15 (2026-05-12) — agent's opt-in to Claude CLI `--bare` mode.
    // Read here so the rest of this function (and the rotator path)
    // can wrap subprocess invocations in a `BARE_MODE` scope and
    // know to filter the rotator to API-key accounts.
    let cli_bare_mode = agent.config.prompt.cli_bare_mode;
    // G1: the agent's `[model] account_pool` — threaded into every rotation
    // path below (fresh-spawn `call_with_rotation` + the PTY short-circuit).
    let account_pool = agent.config.model.account_pool.clone();
    // The agent's on-disk directory. For registry agents this equals
    // `<home>/agents/<id>`; for preloaded (ephemeral) agents it is the
    // scaffold dir under `<home>/agents/.ephemeral/<id>` — every downstream
    // config read ([runtime] provider, tier models, hooks, workdir) must use
    // this, not a recomputed `agents/<id>` join.
    let agent_dir_owned = agent.dir.clone();
    crate::budget::gate_before_spawn(home_dir, Some(&agent_dir_owned), agent_id, "claude_runner")
        .await.map_err(|e| e.legacy_message())?;

    // Pending Task Queue is computed from the Task Board so the agent
    // opens each turn aware of its queue. Captured SEPARATELY rather than
    // appended to `system_prompt` because Direct API uses the prompt cache
    // on the system block — appending dynamic content would invalidate
    // the entire cached prefix (Soul/Identity/Skills/Contract) every turn.
    // Direct API path passes this as an uncached secondary system block;
    // CLI / local inference paths concatenate when composing their prompt
    // (those paths manage cache opaquely through the upstream SDK).
    let tasks_suffix = if crate::cron_scheduler::routed::current_execution().is_some() {
        None
    } else {
        let tasks_suffix = build_pending_tasks_section(home_dir, agent_id).await;
        // U4 co-edited plan: append the agent's shared-plan checklist (steps
        // assigned to it) so the agent opens each turn aware of the plan. Kept
        // in the same uncached dynamic block as the task queue; rendering is
        // byte-stable so unchanged plans don't churn prompt bytes. Independent
        // of the task queue — a plan can exist with zero board tasks.
        let tasks_suffix = match plan_section_for_agent(home_dir, agent_id).await {
            Some(plan) => Some(match tasks_suffix {
                Some(t) => format!("{t}\n\n{plan}"),
                None => plan,
            }),
            None => tasks_suffix,
        };
        // WP-6F (agent presets P1): the agent-visible preset line — placed
        // BEFORE working_state (design §3.2: "preset 行接在它前面即可"). A preset
        // switch can silently change model/tools/evolution posture; without this
        // the agent keeps reasoning from its old self-image and misattributes
        // capability-driven failures to itself.
        let tasks_suffix = match crate::preset_prompt::build_preset_section(home_dir, agent_id) {
            Some(ps) => Some(match tasks_suffix {
                Some(t) => format!("{t}\n\n{ps}"),
                None => ps,
            }),
            None => tasks_suffix,
        };
        // Cross-wake working state: the agent's authoritative key-value posture
        // + handoff note (working_state.rs, D3 ghost-memory fix). Placed BEFORE
        // the recent-actions feed — standing authority first, action evidence
        // second. Same uncached dynamic block as the task queue.
        let tasks_suffix = match crate::working_state::build_working_state_section(home_dir, agent_id) {
            Some(ws) => Some(match tasks_suffix {
                Some(t) => format!("{t}\n\n{ws}"),
                None => ws,
            }),
            None => tasks_suffix,
        };
        // Cross-invocation continuity: recent self-action feed from the audit
        // log, so a dispatch/cron/heartbeat run opens aware of what this agent
        // already did in other invocations (channel replies included). Same
        // uncached dynamic block as the task queue.
        let tasks_suffix = match crate::recent_actions::build_recent_actions_section(home_dir, agent_id)
        {
            Some(actions) => Some(match tasks_suffix {
                Some(t) => format!("{t}\n\n{actions}"),
                None => actions,
            }),
            None => tasks_suffix,
        };
        tasks_suffix
    };

    // Install agent-file-guard PreToolUse hook before any spawn.
    // Blocks the sub-agent from using raw Write/Edit to create
    // agent-structure files outside <home>/agents/<name>/.
    // Best-effort — logs warning on failure and continues.
    let agent_dir = agent_dir_owned;
    // Team-as-Agent (design §4.3 E3): a role member runs in the employee's
    // workspace while `agent_dir` stays its own scaffold. An override that
    // does not resolve to a real directory is ignored (falls back to the
    // ordinary rule) rather than producing a spawn in a nonexistent cwd.
    let work_dir_override: Option<PathBuf> = overrides
        .work_dir
        .as_deref()
        .filter(|p| p.is_dir())
        .map(PathBuf::from);
    if overrides.work_dir.is_some() && work_dir_override.is_none() {
        warn!(
            agent = %agent_id,
            requested = ?overrides.work_dir,
            "dispatch work_dir override does not exist — falling back to the agent directory"
        );
    }
    // RM-155: a work dir in a macOS-protected folder joins the folder-access
    // probe set (no-op off macOS or for unprotected paths).
    if let Some(dir) = &work_dir_override {
        crate::macos_folder_access::note_work_dir(home_dir, dir);
    }
    // Identity-scoped config always stays with the agent directory, so an
    // overridden cwd never silently swaps the member's `[model] effort`,
    // scoped-tool grants or minimal-context setting for the employee's.
    let spawn_identity = SpawnIdentity {
        work_turn: matches!(request_type, crate::cost_telemetry::RequestType::Chat
            | crate::cost_telemetry::RequestType::Cron | crate::cost_telemetry::RequestType::Dispatch)
            && !crate::runtime_dispatch::in_utility_call(),
        config_dir: work_dir_override.as_ref().map(|_| agent_dir.as_path()),
        mcp_config: overrides.mcp_config_path.as_deref(),
    };
    // Effort is normally read from the cwd (which is the agent dir); resolve
    // it explicitly here so an overridden cwd cannot lose it.
    let dispatch_effort = crate::runtime_dispatch::chat_effort_for(Some(&agent_dir), duduclaw_core::types::RuntimeType::Claude);

    // RFC-25 Phase 2: when the delegated agent's [runtime] provider is not
    // Claude, route the whole task through the provider-agnostic choke-point
    // (Codex / Gemini / OpenAI-compat). Claude keeps the optimized rotation +
    // local/hybrid path below. This makes sub-agent delegation respect the
    // responding agent's runtime — and is the foundation A2A (Phase 3) builds on.
    let delegation_settings = &snapshot.runtime_settings;

    // OTel (WP-B): stamp the ACTUAL runtime on the `invoke_agent` span, now
    // that `[runtime] provider` is known. Recorded here rather than in the
    // `#[instrument]` attribute because the provider is a per-agent config read
    // that cannot happen before the span opens — and hard-coding "anthropic"
    // there (what this used to do) mis-attributed every non-Claude agent's run.
    //
    // `gen_ai.system` is the semconv's well-known backend identifier; for the
    // vendor-native backends that is the vendor, and for a CLI shell we report
    // the runtime id, which is the most specific true thing we know. Both
    // attributes get the same value, matching what the `chat` spans below do.
    record_runtime_on_span(delegation_settings.provider);
    let _ = LIVE_CLAUDE_STEPS.try_with(|flag| flag.store(
        delegation_settings.provider == duduclaw_core::types::RuntimeType::Claude,
        std::sync::atomic::Ordering::Relaxed,
    ));
    // This scope includes Claude, Codex, Grok and API runtime branches.
    let _live_turn = if crate::cron_scheduler::routed::current_execution().is_none() {
        Some(crate::dashboard_feedback::LiveTurn::dispatch(
            home_dir, agent_id, request_type, delegation_settings.provider.as_str(),
        ).await)
    } else {
        None
    };

    // The read-only explore lane (`crate::explore_lane`) is carried by the
    // Claude CLI spawn and the OpenAI-compatible runtime only. Any other
    // route (another runtime, a MoA ensemble) would run the employee without
    // the lane, so it is refused here (the dispatcher already refused it
    // before the run started; this is the second line).
    if crate::explore_lane::in_explore()
        && (delegation_settings
            .non_claude_provider()
            .is_some_and(|p| !crate::explore_lane::runtime_supported(p))
            || duduclaw_llm::is_moa_model_id(&claude_model))
    {
        return Err(format!(
            "explore_lane_unsupported: Agent '{agent_id}' cannot run this read-only (explore \
             lane) task: the lane is only enforced on the Claude CLI, Codex and \
             OpenAI-compatible runtimes"
        ));
    }

    // O1: confidence-aware multi-scale routing for delegated sub-tasks
    // (arXiv:2601.04861). Opt-in, default OFF — `config.toml [delegation]
    // confidence_routing`, per-agent override `agent.toml [model]
    // delegation_routing` (agent wins). Applies to the dispatcher path only
    // (RequestType::Dispatch — bus delegation + worktree dispatch); channel
    // replies / cron / evolution keep the preferred model untouched. Tiers
    // resolve through config helpers only (Cheap ⇒ `[model] utility`,
    // Standard ⇒ `[model] standard` else preferred) — no hardcoded model ids.
    // Fail-safe: when off or on any config gap this is byte-identical to the
    // preferred model, never a spawn failure.
    //
    // Multi-model doctrine guard (MED, 2026-07 review): tier models are Claude
    // ids, so tier re-routing only applies when the resolved runtime provider
    // is Claude — a gemini/codex agent keeps its own model untouched (the
    // `provider_is_claude` flag below; the non-Claude branch follows).
    let claude_model = if overrides.allow_cross_family_failover
        && matches!(request_type, crate::cost_telemetry::RequestType::Dispatch) {
        let routed = resolve_background_model(home_dir, snapshot, prompt);
        if routed != claude_model {
            // Routing changed the model — re-record it on the OTel span.
            tracing::Span::current().record(crate::otel::attrs::REQUEST_MODEL, routed.as_str());
        }
        routed
    } else {
        claude_model
    };

    crate::runtime_config::ensure_model_provider(&claude_model, delegation_settings.provider)
        .map_err(|_| crate::entry_gate::background_refusal_with_fallback(&crate::entry_gate::EntryRefusal::ModelProviderMismatch {
            model: claude_model.clone(), provider: delegation_settings.provider,
        }, delegation_settings.first_fallback()))?;

    // HIGH-A (2026-07 review): `moa:<name>` virtual models are API-mode only —
    // they must NEVER reach a CLI spawn (`claude -p --model moa:x` 404s
    // upstream) and, worse, the rotation loop would call `rotator.on_error`
    // once per account, poisoning the SHARED pool for every other agent over
    // one agent's config. Route to the MoA executor here, BEFORE any rotator
    // or local/hybrid path is touched. Mirrors `channel_reply`'s MoA branch;
    // dispatch is single-shot by design, so history is empty (same as the
    // non-Claude branch below).
    if duduclaw_llm::is_moa_model_id(&claude_model) {
        crate::on_behalf_of::access::check_final_main_spawn(home_dir, Some(&agent_dir), None).await?;
        info!(
            agent = %agent_id,
            model = %claude_model,
            "dispatcher: routing through MoA ensemble (API mode — no CLI, no rotator)"
        );
        let system_with_tasks: std::borrow::Cow<str> = match &tasks_suffix {
            Some(s) => std::borrow::Cow::Owned(format!("{system_prompt}\n\n---\n\n{s}")),
            None => std::borrow::Cow::Borrowed(system_prompt.as_str()),
        };
        return crate::direct_api::call_moa_model(
            home_dir,
            agent_id,
            request_type,
            &claude_model,
            &system_with_tasks,
            prompt,
            &[],
        )
        .await
        .map_err(|e| if is_admission_refusal(&e) { e } else {
            format!("MoA 模型 `{claude_model}` 需要 API 模式（無法經由 CLI 執行）：{e}")
        });
    }

    if let Some(provider) = delegation_settings.non_claude_provider() {
        info!(
            agent = %agent_id,
            provider = provider.as_str(),
            "delegation: routing through multi-runtime choke-point (non-Claude provider)"
        );
        // RFC-25 A2: non-Claude runtimes have no separate uncached secondary
        // system block (that's a Direct-API cache optimization). Inline the
        // pending-tasks section into the system prompt — the same content and
        // format the Claude CLI / local paths concatenate below — so non-Claude
        // sub-agents still open each turn aware of their Task-Board queue.
        // (`cli_bare_mode` is a Claude-CLI `--bare` flag with no equivalent on
        // other runtimes, so it does not apply here.)
        let system_with_tasks = match &tasks_suffix {
            Some(s) => std::borrow::Cow::Owned(format!("{system_prompt}\n\n---\n\n{s}")),
            None => std::borrow::Cow::Borrowed(system_prompt.as_str()),
        };
        // Keep the multi-runtime dispatch state off the caller future.
        return Box::pin(crate::runtime_dispatch::run_agent_prompt_text(
            crate::runtime_dispatch::AgentPrompt {
                agent_dir: Some(&agent_dir),
                home_dir,
                agent_id: &agent_name,
                prompt,
                system_prompt: &system_with_tasks,
                model: &claude_model,
                max_tokens: 8192,
                provider_override: None,
                // Single-shot by design: delegation / cron / reminder / A2A
                // dispatch a discrete task prompt, not a conversation — the same
                // is true for the Claude path here and the Direct-API path
                // (see the `&[]` at try_direct_api), so this is symmetric across
                // providers, not a non-Claude amnesia gap. Multi-turn history is
                // a channel-reply concept (where a session exists) and is wired
                // there (A1).
                conversation_history: &[],
                request_type: crate::cost_telemetry::RequestType::Dispatch,
                runtime_settings: Some(delegation_settings),
                effort: None,
                // P0/WP-B: ordinary caller passes `true` — failover
                // behavior unchanged. A team role member passes `false`
                // (live round 3 E2): an executor configured for codex must
                // never be silently answered by Claude and then recorded as
                // codex; the round degrades explicitly instead.
                allow_cross_family_failover: overrides.allow_cross_family_failover,
                purpose: crate::runtime_dispatch::SpawnPurpose::EmployeeTurn,
            },
        ))
        .await;
    }

    if agent_dir.exists() && !duduclaw_core::execution_gate::isolation_required() {
        // `.mcp.json` platform fix: regenerate the DuDuClaw entry before the
        // CLI starts every server the file lists; a file that cannot be
        // confirmed refuses this spawn (fail closed, audited).
        {
            let dir_owned = agent_dir.to_path_buf();
            match tokio::task::spawn_blocking(move || {
                duduclaw_agent::mcp_template::prepare_mcp_config_for_spawn(&dir_owned)
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(msg)) => return Err(msg),
                Err(e) => {
                    return Err(duduclaw_agent::mcp_spawn_gate::spawn_gate_error(&format!(
                        "MCP 設定檢查無法執行：{e}"
                    )));
                }
            }
        }
        let bin = crate::agent_hook_installer::resolve_duduclaw_bin();
        crate::agent_hook_installer::ensure_spawn_hook_settings(home_dir, &agent_dir, &bin).await?;
    }

    // For CLI / local inference paths, tasks suffix is inlined into the
    // system prompt — those paths don't use our manual `cache_control`,
    // so an inline append costs nothing cache-wise. For the Direct API
    // path we instead pass the suffix as a separate uncached block.
    let system_prompt_inlined: std::borrow::Cow<str> = match &tasks_suffix {
        Some(s) => std::borrow::Cow::Owned(format!("{system_prompt}\n\n---\n\n{s}")),
        None => std::borrow::Cow::Borrowed(system_prompt.as_str()),
    };

    let runtime_fallback = |error: String| {
        let settings = &delegation_settings;
        let model = &claude_model;
        let system = &system_prompt_inlined;
        let dir = &agent_dir;
        async move {
            Box::pin(crate::runtime_dispatch::run_claude_runtime_fallback(crate::runtime_dispatch::AgentPrompt {
                agent_dir: Some(dir), home_dir, agent_id, prompt, system_prompt: system, model,
                max_tokens: 8192, provider_override: None, conversation_history: &[], request_type,
                runtime_settings: Some(settings), effort: None,
                allow_cross_family_failover: overrides.allow_cross_family_failover,
                purpose: crate::runtime_dispatch::SpawnPurpose::EmployeeTurn,
            }, &error)).await.map(|result| result.map(|response| response.content)
                .map_err(|failure| failure.legacy_message()))
        }
    };

    // P0 fix: global mode gate BEFORE per-agent routing
    let inference_mode = get_inference_mode(home_dir).await;
    match inference_mode.as_str() {
        "local" if crate::explore_lane::in_explore() => {
            return Err(format!(
                "explore_lane_unsupported: Agent '{agent_name}' cannot run this read-only \
                 (explore lane) task in local-only inference mode"
            ));
        }
        "local" => {
            // Force local inference regardless of per-agent prefer_local
            let model_id = local_config.as_ref().map(|c| c.model.as_str());
            return call_local_inference(
                home_dir,
                prompt,
                &system_prompt_inlined,
                model_id,
                Some(agent_id),
                Some(&capabilities),
            )
            .await
            .map_err(|e| {
                format!(
                    "Agent '{agent_name}' is in local-only mode but inference failed: {e}. \
                     Fix local model setup or switch to 'hybrid' mode in config.toml."
                )
            });
        }
        "claude" => {
            // Skip local entirely, go straight to Claude API
            info!(agent = %agent_name, model = %claude_model, "Claude-only mode");
            let wd = work_dir_override
                .clone()
                .or_else(|| effective_work_dir(&agent_dir));
            let primary_result = call_with_rotation(
                home_dir,
                agent_id,
                prompt,
                &claude_model,
                &system_prompt_inlined,
                request_type,
                Some(&capabilities),
                wd.as_deref(),
                cli_bare_mode,
                &account_pool,
                dispatch_effort,
                spawn_identity,
            )
            .await;
            if let Err(error) = &primary_result {
                if let Some(result) = runtime_fallback(error.clone()).await { return result; }
            }
            return match primary_result {
                Ok(text) => {
                    crate::runtime_dispatch::record_claude_runtime_success(home_dir).await;
                    Ok(text)
                }
                Err(e) if is_admission_refusal(&e) => Err(e),
                Err(ref e)
                    if FailoverManager::model_fallback_for(&claude_model, &fallback_model, e)
                        .is_some() && crate::failover::model::tier_allows(home_dir, agent_id, &fallback_model) =>
                {
                    warn!(
                        primary = %claude_model,
                        fallback = %fallback_model,
                        error = %e,
                        "LLM timeout/overloaded — attempting model fallback (claude mode)"
                    );
                    emit_llm_fallback_audit(home_dir, agent_id, &claude_model, &fallback_model, e)
                        .await;
                    crate::budget::gate_before_spawn(home_dir, Some(&agent_dir), agent_id, "claude_model_fallback")
                        .await.map_err(|e| e.legacy_message())?;
                    crate::thinking::answer_stream::attempt_started("model");
                    call_with_rotation(
                        home_dir,
                        agent_id,
                        prompt,
                        &fallback_model,
                        &system_prompt_inlined,
                        request_type,
                        Some(&capabilities),
                        wd.as_deref(),
                        cli_bare_mode,
                        &account_pool,
                        dispatch_effort,
                        spawn_identity,
                    )
                    .await
                    .map_err(|fe| {
                        if is_admission_refusal(&fe) { fe } else {
                            format_fallback_error_message(&claude_model, e, &fallback_model, &fe)
                        }
                    })
                }
                Err(e) => Err(e),
            };
        }
        _ => {
            // "hybrid" — SDK-first design (see routing logic below)
        }
    }

    // ══════════════════════════════════════════════════════════════
    // Hybrid mode routing — SDK is the brain, local is cost-saving offload
    //
    // Design principle: "Claude Code SDK = brain, DuDuClaw = plumbing"
    // OAuth subscription is the primary fuel, API Key is the reserve tank.
    //
    //  ① Local offload: Router-confirmed simple queries → zero cost
    //  ② CLI (claude -p): primary brain, uses OAuth subscription
    //     - Multiple OAuth accounts rotated via CLAUDE_CODE_OAUTH_TOKEN
    //  ③ Direct API (API Key): fallback when all OAuth accounts rate-limited
    //     - cache_control for 95%+ cache hit rate
    // ══════════════════════════════════════════════════════════════

    // Validate api_mode
    if !matches!(api_mode.as_str(), "cli" | "direct" | "auto") {
        warn!(
            agent = %agent_name,
            api_mode = %api_mode,
            "Unrecognized api_mode in agent.toml — expected cli/direct/auto, defaulting to cli"
        );
    }

    // ── ① Local offload: only for clearly simple queries ─────────
    let adaptive_prefer = crate::cost_telemetry::should_prefer_local(agent_id).await;
    if let Some(ref local) = local_config {
        let should_try_local = (adaptive_prefer || local.use_router || local.prefer_local)
            // The local tool loop does not carry the explore lane.
            && !crate::explore_lane::in_explore();
        if should_try_local {
            let reason = if adaptive_prefer {
                "adaptive-override"
            } else if local.use_router {
                "router-driven"
            } else {
                "prefer-local"
            };
            info!(agent = %agent_name, local_model = %local.model, reason, "Trying local offload");
            match call_local_inference(
                home_dir,
                prompt,
                &system_prompt_inlined,
                Some(&local.model),
                Some(agent_id),
                Some(&capabilities),
            )
            .await
            {
                Ok(response) => {
                    info!(agent = %agent_name, "Query served by local model (cost saved)");
                    return Ok(response);
                }
                Err(e) if is_admission_refusal(&e) => return Err(e),
                Err(e) if e == "ROUTER_ESCALATE_TO_CLOUD" => {
                    info!(agent = %agent_name, "Router: query too complex → escalating to SDK");
                }
                Err(e) => {
                    warn!(agent = %agent_name, error = %e, "Local offload failed → escalating to SDK");
                }
            }
            crate::thinking::answer_stream::attempt_started("local_offload");
        }
    }

    // ── ② CLI: primary brain (OAuth subscription) ────────────────
    // In "auto" mode: try CLI first. Only fall through to Direct API
    // if CLI fails with rate limit (all OAuth accounts exhausted).
    // In "cli" mode: CLI is the only cloud path.
    // In "direct" mode: skip CLI, go straight to Direct API.
    let wd = work_dir_override
        .clone()
        .or_else(|| effective_work_dir(&agent_dir));
    // 2026-09-05 (DuDuClaw OS QEMU walkthrough): an appliance ships no Claude
    // Code CLI at all, so "cli"/"auto" (agent.toml's default) died right here
    // with "Claude CLI not found" on every dispatch — the goal task sat in
    // `todo` forever and nothing told the operator why. A missing binary is
    // not a reason to refuse the Direct API (which only needs a key), so
    // treat it exactly like `api_mode = "direct"`: skip ② and let ③ surface
    // the real, actionable blocker (a missing API key) if there is one.
    let cli_available = duduclaw_core::which_claude().is_some();
    if !cli_available && api_mode != "direct" {
        info!(agent = %agent_name, api_mode = %api_mode, "Claude CLI is not installed on this machine — using Direct API instead");
    }
    if api_mode != "direct" && cli_available {
        info!(agent = %agent_name, model = %claude_model, "Calling Claude CLI (SDK primary)");
        match call_with_rotation(
            home_dir,
            agent_id,
            prompt,
            &claude_model,
            &system_prompt_inlined,
            request_type,
            Some(&capabilities),
            wd.as_deref(),
            cli_bare_mode,
            &account_pool,
            dispatch_effort,
            spawn_identity,
        )
        .await
        {
            Ok(text) => {
                crate::runtime_dispatch::record_claude_runtime_success(home_dir).await;
                return Ok(text);
            }
            Err(e) => {
                if is_admission_refusal(&e) { return Err(e); }
                if let Some(result) = runtime_fallback(e.clone()).await { return result; }
                let is_rate = is_rate_limit_error(&e);
                let is_fallback_trigger = is_llm_fallback_error(&e);
                let can_model_fallback =
                    FailoverManager::model_fallback_for(&claude_model, &fallback_model, &e)
                        .is_some() && crate::failover::model::tier_allows(home_dir, agent_id, &fallback_model);

                if can_model_fallback {
                    // Model-level fallback takes priority over account-level
                    // Direct API fallback: switching to a lighter model reuses
                    // existing OAuth accounts and avoids consuming API Key quota.
                    // Even if the error was also a rate-limit, haiku is less
                    // likely to be overloaded and shares the same account pool.
                    warn!(
                        primary = %claude_model,
                        fallback = %fallback_model,
                        error = %e,
                        "LLM timeout/overloaded — attempting model fallback via CLI (hybrid mode)"
                    );
                    emit_llm_fallback_audit(home_dir, agent_id, &claude_model, &fallback_model, &e)
                        .await;
                    crate::budget::gate_before_spawn(home_dir, Some(&agent_dir), agent_id, "claude_model_fallback")
                        .await.map_err(|e| e.legacy_message())?;
                    crate::thinking::answer_stream::attempt_started("model");
                    return call_with_rotation(
                        home_dir,
                        agent_id,
                        prompt,
                        &fallback_model,
                        &system_prompt_inlined,
                        request_type,
                        Some(&capabilities),
                        wd.as_deref(),
                        cli_bare_mode,
                        &account_pool,
                        dispatch_effort,
                        spawn_identity,
                    )
                    .await
                    .map_err(|fe| {
                        if is_admission_refusal(&fe) { fe } else {
                            format_fallback_error_message(&claude_model, &e, &fallback_model, &fe)
                        }
                    });
                } else if api_mode == "auto" && is_rate {
                    // No model fallback available: all OAuth accounts rate-limited
                    // and the two models are the same (or fallback is unset).
                    // Fall through to Direct API (account-level fallback).
                    warn!(agent = %agent_name, "All CLI accounts rate-limited → trying Direct API fallback");
                    crate::thinking::answer_stream::attempt_started("direct_api");
                } else {
                    // "cli" mode or non-retriable error → report error
                    return Err(e);
                }
            }
        }
    }

    crate::budget::gate_before_spawn(home_dir, Some(&agent_dir), agent_id, "claude_direct_api")
        .await.map_err(|e| e.legacy_message())?;

    // ── ③ Direct API: fallback with API Key (cache-optimized) ────
    // Only reached when: api_mode="direct", or api_mode="auto" + all OAuth rate-limited.
    // Pass tasks_suffix as a separate uncached block so the static system
    // prefix stays cacheable.

    // G1: when the agent configures `[model] fallbacks`, run the cross-provider
    // fallback chain (preferred → fallbacks). Absent/empty ⇒ fall through to the
    // byte-identical single-shot path below.
    let model_fallbacks: Vec<String> = snapshot.sections.model.fallbacks.iter()
        .map(|model| model.trim()).filter(|model| !model.is_empty()).map(str::to_string).collect();
    if !model_fallbacks.is_empty() {
        info!(
            agent = %agent_name,
            model = %claude_model,
            fallbacks = ?model_fallbacks,
            "Trying Direct API cross-provider fallback chain"
        );
        return try_direct_api_chain(
            home_dir,
            &agent_dir,
            agent_id,
            prompt,
            &claude_model,
            &model_fallbacks,
            &system_prompt,
            tasks_suffix.as_deref(),
            request_type,
            Some(&capabilities),
        )
        .await;
    }

    // Rotator threaded into the single-shot path so a non-Anthropic preferred
    // model uses provider-aware rotation (G3); the Anthropic legacy body ignores
    // it, staying byte-identical for Claude agents.
    let direct_rotator = get_rotator(home_dir).await.ok();
    info!(agent = %agent_name, model = %claude_model, "Trying Direct API (API Key fallback)");
    match try_direct_api(
        home_dir,
        &agent_dir,
        agent_id,
        prompt,
        &claude_model,
        &system_prompt,
        tasks_suffix.as_deref(),
        request_type,
        direct_rotator.as_deref(),
        Some(&capabilities),
    )
    .await
    {
        Ok(text) => Ok(text),
        Err(e) if is_admission_refusal(&e) => Err(e),
        Err(ref e)
            if FailoverManager::model_fallback_for(&claude_model, &fallback_model, e).is_some()
                && crate::failover::model::tier_allows(home_dir, agent_id, &fallback_model) =>
        {
            warn!(
                primary = %claude_model,
                fallback = %fallback_model,
                error = %e,
                "LLM Direct API timeout/overloaded — attempting model fallback"
            );
            emit_llm_fallback_audit(home_dir, agent_id, &claude_model, &fallback_model, e).await;
            crate::thinking::answer_stream::attempt_started("model");
            try_direct_api(
                home_dir,
                &agent_dir,
                agent_id,
                prompt,
                &fallback_model,
                &system_prompt,
                tasks_suffix.as_deref(),
                request_type,
                direct_rotator.as_deref(),
                Some(&capabilities),
            )
            .await
            .map_err(|fe| {
                if is_admission_refusal(&fe) { fe } else {
                    format_fallback_error_message(&claude_model, e, &fallback_model, &fe)
                }
            })
        }
        Err(e) => Err(e),
    }
    }).await
}

/// Confidence routing reads employee tiers from the admitted artifact too.
pub(crate) fn resolve_background_model(
    home: &Path, snapshot: &crate::entry_gate::ResolvedTurnConfig, prompt: &str,
) -> String {
    if snapshot.runtime_settings.provider != duduclaw_core::types::RuntimeType::Claude
        || !snapshot.sections.model.delegation_routing
            .unwrap_or_else(|| crate::runtime_config::global_delegation_routing(home)) {
        return snapshot.model.clone();
    }
    let decision = crate::delegation_router::score_delegation(prompt);
    let model = crate::delegation_router::tier_model(decision.tier, &snapshot.model,
        snapshot.sections.model.standard.as_deref(), &snapshot.runtime_settings.utility_model);
    tracing::info!(
        agent = %snapshot.registry_agent.config.agent.name,
        tier = decision.tier.as_str(),
        reason = %decision.reason,
        preferred = %snapshot.model,
        chosen = %model,
        "delegation confidence routing (O1)"
    );
    model
}

/// Admission refusals never trigger account, model, or provider retries.
fn is_admission_refusal(error: &str) -> bool {
    if error == crate::on_behalf_of::access::MAIN_TURN_REFUSAL { return true; }
    crate::entry_gate::background_refusal_code(error).is_some()
        || crate::work_outcome::is_work_result(error) || duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(error)
        || crate::budget::budget_refusal_message(error).is_some()
        || crate::autonomous_runtime::was_denied()
        || error.starts_with("AUTONOMY_PAUSED:")
}

/// Check whether an error string indicates a billing/credit exhaustion issue.
///
/// These errors should NOT be retried with the same account — the account
/// needs a long cooldown (topped up manually).
pub(crate) fn is_billing_error(error: &str) -> bool {
    if is_admission_refusal(error) { return false; }
    let lower = error.to_lowercase();
    lower.contains("credit")
        || lower.contains("balance")
        || lower.contains("billing")
        || lower.contains("payment")
        || lower.contains("402")
        || lower.contains("insufficient_quota")
}

/// Check whether an error indicates rate limiting (usage limit exhausted).
///
/// Defence in depth against the `rate_limit_event` ADVISORY frame (an
/// early-warning the CLI emits while the run continues normally): its field
/// names lowercase into matching substrings (`rateLimitType` →
/// "ratelimittype" ⊃ "ratelimit"), so an error string that merely embeds a
/// frame would classify a healthy account as rate-limited and cool it down.
/// The stream parsers no longer embed those frames (see
/// `rate_limit_watch`); here the frame's own tokens are additionally
/// neutralized before matching, so a genuine refusal must match on its own
/// words.
pub(crate) fn is_rate_limit_error(error: &str) -> bool {
    let mut lower = error.to_lowercase();
    if lower.contains("rate_limit_event") || lower.contains("allowed_warning") {
        for advisory_token in [
            "rate_limit_event",
            "rate_limit_info",
            "ratelimittype",
            "allowed_warning",
        ] {
            lower = lower.replace(advisory_token, "");
        }
    }
    lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("ratelimit")
        || lower.contains("429")
        || lower.contains("usage limit")
        || lower.contains("overloaded")
        || lower.contains("capacity limit")
        || has_cli_error_code(&lower, "rate_limit")
}

/// Whether `lower` carries `claude CLI assistant error: <code>` with exactly
/// `code` (the `error` field of the CLI's synthetic assistant message).
///
/// 2026-10-22 field incident: a weekly-capped subscription answers with the
/// code `rate_limit` (underscore), which none of the phrase matches above
/// catch. It was booked as a generic error, never cooled down, and the
/// rotator kept picking the capped account for a whole trading day. Matching
/// the whole code token (not a substring) keeps advisory field names such as
/// `rate_limit_event` / `rate_limit_info` out.
fn has_cli_error_code(lower: &str, code: &str) -> bool {
    lower.split("assistant error:").skip(1).any(|rest| {
        rest.trim_start()
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            == Some(code)
    })
}

/// Where a Direct-API request for a model is served.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DirectApiRoute {
    /// api.anthropic.com via `crate::direct_api` (ANTHROPIC key, layered
    /// cache breakpoints + invalidation attribution) — the pre-existing path.
    LegacyAnthropic,
    /// A duduclaw-llm provider client, keyed by registry provider id
    /// ("openai", "gemini", "deepseek", ...).
    LlmProvider(String),
}

/// Pure routing decision: registry-known non-Anthropic models go to the
/// matching duduclaw-llm provider; Anthropic models AND unknown models keep
/// the legacy path (unknown → legacy preserves pre-multi-provider behavior
/// exactly, including its failure mode).
fn direct_api_route(model: &str) -> DirectApiRoute {
    match crate::cost_telemetry::model_registry().get(model) {
        Some(info) if info.provider != "anthropic" => {
            DirectApiRoute::LlmProvider(info.provider.clone())
        }
        _ => DirectApiRoute::LegacyAnthropic,
    }
}

/// Build a duduclaw-llm provider client for `provider_id` from an explicit API
/// key. Fail-closed: an unknown compat provider with no preset → Err (no
/// guessed base URL).
fn build_llm_provider_with_key(
    provider_id: &str,
    key: &str,
) -> Result<Box<dyn duduclaw_llm::ChatProvider>, String> {
    // Keep the display tap INSIDE RecordingProvider: the outer complete()
    // still records each round's final usage when the inner tap drains SSE.
    fn tapped<P: duduclaw_llm::ChatProvider + 'static>(
        provider: P, kind: crate::thinking::ThinkingKind,
    ) -> Box<dyn duduclaw_llm::ChatProvider> {
        Box::new(crate::thinking::llm_tap::ReasoningTap::new(provider, "direct_api", kind, true))
    }
    let auth = duduclaw_llm::ApiAuth::new(key.to_string());
    match provider_id {
        "openai" => Ok(tapped(duduclaw_llm::providers::OpenAiProvider::new(auth), crate::thinking::ThinkingKind::Summary)),
        "gemini" | "google" => Ok(tapped(duduclaw_llm::providers::GeminiProvider::new(auth), crate::thinking::ThinkingKind::Summary)),
        other => duduclaw_llm::providers::OpenAiCompatProvider::from_preset(other, auth)
            .map(|p| tapped(p, crate::thinking::ThinkingKind::Raw))
            // Fail closed: no preset → no guessed base URL.
            .ok_or_else(|| format!("no direct-API preset for provider {other}")),
    }
}

/// Build the normalized ChatRequest for a non-Anthropic direct call.
///
/// The system prompt splits on `CACHE_SPLIT_MARKER` — duduclaw-llm re-exports
/// the identical constant as `direct_api.rs` (test-pinned below) — so the
/// marker never reaches the wire. Providers with explicit caching get
/// `Explicit` hints per block; others get plain blocks (their implicit prefix
/// caching ignores hints). `dynamic_system_suffix` lands as a final uncached
/// block so the static prefix stays cache-stable, mirroring the legacy path.
fn build_llm_chat_request(
    model: &str,
    supports_caching: bool,
    system_prompt: &str,
    dynamic_system_suffix: Option<&str>,
    prompt: &str,
) -> duduclaw_llm::ChatRequest {
    use duduclaw_llm::{CACHE_SPLIT_MARKER, ChatMessage, ChatRequest, SystemBlock};

    let mut req = ChatRequest::new(model);
    for segment in system_prompt.split(CACHE_SPLIT_MARKER) {
        let text = segment.trim();
        if text.is_empty() {
            continue;
        }
        req.system.push(if supports_caching {
            SystemBlock::cached(text)
        } else {
            SystemBlock::uncached(text)
        });
    }
    if let Some(suffix) = dynamic_system_suffix {
        let text = suffix.trim();
        if !text.is_empty() {
            req.system.push(SystemBlock::uncached(text));
        }
    }
    req.messages.push(ChatMessage::user(prompt));
    // ChatRequest::new defaults to 4096 == direct_api::DEFAULT_MAX_TOKENS;
    // pinned explicitly so the two paths can't drift apart silently.
    req.max_tokens = 4096;
    req
}

/// A [`ChatProvider`] decorator that records token-usage telemetry after every
/// `complete()` — so a multi-round [`duduclaw_llm::run_tool_loop`] bills each
/// provider round-trip (G2 cost guard), not just the final response — and
/// accumulates the total cost for the rotator's per-account budget (G3).
///
/// `pub(crate)`: `direct_api::call_moa_model` reuses it to bill every MoA
/// member call (proposers + aggregator) under the calling agent — previously
/// MoA usage was completely invisible to CostTelemetry (2026-07 HIGH-B).
pub(crate) struct RecordingProvider {
    home_dir: std::path::PathBuf,
    inner: Box<dyn duduclaw_llm::ChatProvider>,
    agent_id: String,
    request_type: crate::cost_telemetry::RequestType,
    cost_acc: std::sync::Arc<std::sync::atomic::AtomicU64>,
    account: crate::cost_telemetry::AccountAttribution,
    charge: Option<(std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>, String)>,
}

impl RecordingProvider {
    pub(crate) fn with_account(mut self, account: crate::cost_telemetry::AccountAttribution,
        charge: Option<(std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>, String)>) -> Self {
        self.account = account;
        self.charge = charge;
        self
    }

    pub(crate) fn new(
        inner: Box<dyn duduclaw_llm::ChatProvider>,
        home_dir: &Path,
        agent_id: &str,
        request_type: crate::cost_telemetry::RequestType,
    ) -> Self {
        Self {
            inner,
            home_dir: home_dir.to_path_buf(),
            agent_id: agent_id.to_string(),
            request_type,
            cost_acc: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            account: crate::cost_telemetry::usage_account(),
            charge: None,
        }
    }
}

#[async_trait::async_trait]
impl duduclaw_llm::ChatProvider for RecordingProvider {
    fn id(&self) -> &str {
        self.inner.id()
    }

    async fn complete(
        &self,
        req: &duduclaw_llm::ChatRequest,
    ) -> Result<duduclaw_llm::ChatResponse, duduclaw_llm::LlmError> {
        crate::isolation_readiness::check_execution()
            .map_err(duduclaw_llm::LlmError::InvalidRequest)?;
        // Each provider transport admits immediately before sending, including
        // every tool-loop iteration. Billing must not retain its lease.
        let permit = crate::model_tier::require(&self.home_dir, Some(&self.agent_id), &req.model,
            crate::model_tier::TierSite::DirectApi).map_err(|e| duduclaw_llm::LlmError::InvalidRequest(e.into_error()))?;
        permit.revalidate().map_err(|e| duduclaw_llm::LlmError::InvalidRequest(e.into_error()))?;
        let resp = permit.scope(self.inner.complete(req)).await?;
        // Reasoning fold: bill reasoning exactly once at the output rate
        // (mirrors the legacy single-shot mapping).
        let usage = crate::cost_telemetry::TokenUsage {
            input_tokens: resp.usage.input_tokens,
            cache_read_tokens: resp.usage.cache_read_tokens,
            cache_creation_tokens: resp.usage.cache_write_tokens,
            output_tokens: resp.usage.output_tokens + resp.usage.reasoning_tokens,
        };
        self.cost_acc.fetch_add(
            crate::cost_telemetry::cost_for(&resp.model_used, &usage),
            std::sync::atomic::Ordering::Relaxed,
        );
        if let Some((rotator, id)) = &self.charge {
            rotator.on_success(id, crate::cost_telemetry::cost_for(&resp.model_used, &usage)).await;
        }
        if let Some(telemetry) = crate::cost_telemetry::get_telemetry() {
            telemetry
                .record_account(self.account.clone(), &self.agent_id, self.request_type, &resp.model_used, &usage)
                .await;
        }
        Ok(resp)
    }

    async fn stream(
        &self,
        req: &duduclaw_llm::ChatRequest,
    ) -> Result<
        futures_util::stream::BoxStream<
            'static,
            Result<duduclaw_llm::StreamEvent, duduclaw_llm::LlmError>,
        >,
        duduclaw_llm::LlmError,
    > {
        crate::isolation_readiness::check_execution()
            .map_err(duduclaw_llm::LlmError::InvalidRequest)?;
        let permit = crate::model_tier::require(&self.home_dir, Some(&self.agent_id), &req.model,
            crate::model_tier::TierSite::DirectApi).map_err(|e| duduclaw_llm::LlmError::InvalidRequest(e.into_error()))?;
        permit.revalidate().map_err(|e| duduclaw_llm::LlmError::InvalidRequest(e.into_error()))?;
        permit.scope(self.inner.stream(req)).await
    }
}

/// Env for the duduclaw MCP server subprocess — mirrors
/// `runtime::duduclaw_mcp_server_json` (self-identify via `DUDUCLAW_AGENT_ID` +
/// the multi-instance overrides) so the API-path tool loop reaches the same MCP
/// tools the CLI backends do.
#[cfg(test)]
fn mcp_client_envs(agent_id: &str) -> Vec<(String, String)> {
    mcp_client_envs_in(agent_id, &duduclaw_core::platform::duduclaw_home())
}

/// Per-spawn delegation authority comes only from host task locals. Direct
/// calls are signed at depth zero; inherited process env never grants headroom.
pub fn delegation_context_env(home: &Path, worker: &str, timeout_secs: u64) -> Vec<(String, String)> {
    use duduclaw_core::identity_token::{ENV_DELEGATION_CONTEXT, ENV_DELEGATION_AUDIT_TOKEN,
        delegation_run_binding, mint_delegation_context_in};
    let scoped = DELEGATION_ENV.try_with(Clone::clone).ok();
    let employee = |id: &str| duduclaw_core::is_valid_agent_id(id)
        && !duduclaw_core::is_system_sender(id)
        && !duduclaw_core::is_reserved_queue_sender(id);
    let sender = scoped.as_ref().and_then(|env| env.get(duduclaw_core::ENV_DELEGATION_SENDER))
        .filter(|id| employee(id)).cloned().unwrap_or_else(|| worker.to_string());
    let depth = match scoped.as_ref() {
        Some(env) => env.get(duduclaw_core::ENV_DELEGATION_DEPTH)
            .and_then(|value| value.parse::<u8>().ok()).unwrap_or(duduclaw_core::MAX_DELEGATION_DEPTH),
        None => 0,
    };
    // The requester is host-resolved before every channel/dashboard runtime,
    // including local/API tool loops; never infer source from inherited env.
    let root_source = crate::knowledge::turn_requesters::CURRENT_REQUESTER.try_with(|requester| {
        use duduclaw_knowledge::requester::RequesterIdentity;
        match requester {
            RequesterIdentity::DashboardUser { .. } => Some("dashboard"),
            RequesterIdentity::ChannelUser { .. } => Some("webhook"),
            _ => None,
        }
    }).ok().flatten();
    let origin = scoped.as_ref().and_then(|env| env.get(duduclaw_core::ENV_DELEGATION_ORIGIN))
        .filter(|id| employee(id) || (depth == 0 && sender == worker
            && duduclaw_core::identity_token::is_system_delegation_origin(id)))
        .cloned().unwrap_or_else(|| {
            if scoped.is_none() { root_source.map(str::to_string).unwrap_or_else(|| worker.to_string()) }
            else { worker.to_string() }
        });
    let run = crate::memory_provenance::DISPATCH_RUN.try_with(Clone::clone).ok().flatten()
        .map(|(_, run)| run);
    let task = crate::runtime::round_task_env().map(|(_, task)| task);
    let turn = duduclaw_memory::feedback::CURRENT_TURN_ID.try_with(Clone::clone).ok().flatten();
    let binding = delegation_run_binding(run.as_deref(), task.as_deref(), turn.as_deref());
    let expiry = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs().saturating_add(timeout_secs).saturating_add(60)).unwrap_or(0);
    let token = duduclaw_core::load_identity_key(home).map(zeroize::Zeroizing::new)
        // F6m: a protected worker's context is bound to its live employee id
        // and incarnation; tombstoned or unreadable ⇒ no context (fail closed).
        .and_then(|key| mint_delegation_context_in(home, &key, worker, &sender, &origin, depth,
            binding.as_deref(), expiry))
        .unwrap_or_default();
    let mut envs = vec![(ENV_DELEGATION_CONTEXT.to_string(), token),
         (ENV_DELEGATION_AUDIT_TOKEN.to_string(), String::new()),
         (duduclaw_core::ENV_DELEGATION_SENDER.to_string(), sender),
         (duduclaw_core::ENV_DELEGATION_ORIGIN.to_string(), origin),
         (duduclaw_core::ENV_DELEGATION_DEPTH.to_string(), depth.to_string())];
    for (name, value) in [(duduclaw_core::ENV_DISPATCH_RUN_ID, run),
        (duduclaw_core::ENV_TASK_ID, task), (duduclaw_core::ENV_TRUST_TURN_ID, turn)] {
        if let Some(value) = value { envs.push((name.to_string(), value)); }
    }
    envs
}

#[cfg(test)]
mod delegation_context_tests {
    use super::*;
    use duduclaw_core::identity_token::{ENV_DELEGATION_CONTEXT, verify_delegation_context};

    fn proof(env: &[(String, String)]) -> &str {
        &env.iter().find(|(name, _)| name == ENV_DELEGATION_CONTEXT).unwrap().1
    }

    #[test]
    fn direct_context_is_signed_for_worker_with_bounded_lifetime() {
        let home = tempfile::tempdir().unwrap();
        let key = zeroize::Zeroizing::new(duduclaw_core::identity_token::ensure_key(home.path()).unwrap());
        let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let env = delegation_context_env(home.path(), "worker", 300);
        let context = verify_delegation_context(&key, "worker", None, proof(&env), before).unwrap();
        assert_eq!(context.sender, "worker");
        assert_eq!(context.origin, "worker");
        assert_eq!(context.depth, 0);
        assert!((before + 360..=before + 361).contains(&context.expires_at));
        assert!(verify_delegation_context(&key, "other", None, proof(&env), before).is_none());
        assert!(verify_delegation_context(&key, "worker", None, proof(&env), context.expires_at).is_none());
    }

    #[tokio::test]
    async fn delegated_context_binds_run_and_preserves_depth() {
        let home = tempfile::tempdir().unwrap();
        let key = zeroize::Zeroizing::new(duduclaw_core::identity_token::ensure_key(home.path()).unwrap());
        let scoped = std::collections::HashMap::from([
            (duduclaw_core::ENV_DELEGATION_SENDER.into(), "manager".into()),
            (duduclaw_core::ENV_DELEGATION_ORIGIN.into(), "origin".into()),
            (duduclaw_core::ENV_DELEGATION_DEPTH.into(), "2".into()),
        ]);
        let env = crate::memory_provenance::DISPATCH_RUN.scope(Some(("session".into(), "run:one".into())),
            DELEGATION_ENV.scope(scoped, async { delegation_context_env(home.path(), "worker", 300) })).await;
        let binding = duduclaw_core::identity_token::delegation_run_binding(Some("run:one"), None, None);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let context = verify_delegation_context(&key, "worker", binding.as_deref(), proof(&env), now).unwrap();
        assert_eq!(context.sender, "manager");
        assert_eq!(context.origin, "origin");
        assert_eq!(context.depth, 2);
        assert!(verify_delegation_context(&key, "worker", None, proof(&env), now).is_none());
    }

    #[tokio::test]
    async fn reserved_dispatch_senders_never_become_employee_attribution() {
        let home = tempfile::tempdir().unwrap();
        let key = zeroize::Zeroizing::new(duduclaw_core::identity_token::ensure_key(home.path()).unwrap());
        for sender in ["workflow", "heartbeat-scheduler"] {
            let scoped = std::collections::HashMap::from([
                (duduclaw_core::ENV_DELEGATION_SENDER.into(), sender.into()),
                (duduclaw_core::ENV_DELEGATION_ORIGIN.into(), sender.into()),
                (duduclaw_core::ENV_DELEGATION_DEPTH.into(), "1".into()),
            ]);
            let env = DELEGATION_ENV.scope(scoped, async { delegation_context_env(home.path(), "worker", 300) }).await;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let context = verify_delegation_context(&key, "worker", None, proof(&env), now).unwrap();
            assert_eq!(context.sender, "worker");
            assert_eq!(context.origin, "worker");
            assert_eq!(context.depth, 1);
        }
    }

    #[tokio::test]
    async fn channel_and_dashboard_root_mcp_config_has_signed_delegation_context() {
        let home = tempfile::tempdir().unwrap();
        let key = zeroize::Zeroizing::new(duduclaw_core::identity_token::ensure_key(home.path()).unwrap());
        let dir = home.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{"duduclaw":{"command":"duduclaw","args":["mcp-server"],"env":{}}}}"#).unwrap();
        use duduclaw_knowledge::requester::RequesterIdentity;
        for (requester, origin) in [
            (RequesterIdentity::DashboardUser { user_id: "operator".into() }, "dashboard"),
            (RequesterIdentity::ChannelUser { channel: "telegram".into(), chat: "123".into(),
                sender: "person".into(), user_id: None, attested_private: false }, "webhook"),
        ] {
            let (args, _guard) = crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(requester, async {
                signed_mcp_config_cli_args(home.path(), Some(&dir), Some(&dir), None).unwrap().unwrap()
            }).await;
            assert!(args.iter().any(|arg| arg == "--strict-mcp-config"));
            let config: serde_json::Value = serde_json::from_slice(&std::fs::read(&args[1]).unwrap()).unwrap();
            let mut count = 0;
            for (name, server) in config["mcpServers"].as_object().unwrap() {
                if !duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(name) { continue; }
                let token = server["env"][ENV_DELEGATION_CONTEXT].as_str().unwrap();
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                let context = verify_delegation_context(&key, "worker", None, token, now).unwrap();
                assert_eq!(context.depth, 0);
                assert_eq!(context.sender, "worker");
                assert_eq!(context.origin, origin);
                count += 1;
            }
            assert!(count > 0);
        }
    }

    #[tokio::test]
    async fn system_root_delegation_context_retains_source_for_api_tool_loops() {
        let home = tempfile::tempdir().unwrap();
        let key = zeroize::Zeroizing::new(duduclaw_core::identity_token::ensure_key(home.path()).unwrap());
        for origin in ["cron", "goal-loop-driver", "heartbeat", "workflow"] {
            let scoped = std::collections::HashMap::from([
                (duduclaw_core::ENV_DELEGATION_SENDER.into(), origin.into()),
                (duduclaw_core::ENV_DELEGATION_ORIGIN.into(), origin.into()),
                (duduclaw_core::ENV_DELEGATION_DEPTH.into(), "0".into()),
            ]);
            let env = DELEGATION_ENV.scope(scoped, async { mcp_client_envs_in("worker", home.path()) }).await;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let context = verify_delegation_context(&key, "worker", None, proof(&env), now).unwrap();
            assert_eq!(context.sender, "worker");
            assert_eq!(context.origin, origin);
            assert_eq!(context.depth, 0);
        }
    }

    #[test]
    fn claude_builtin_aliases_each_receive_a_distinct_context() {
        let home = tempfile::tempdir().unwrap();
        let key = zeroize::Zeroizing::new(duduclaw_core::identity_token::ensure_key(home.path()).unwrap());
        let mut servers = serde_json::Map::new();
        for name in ["duduclaw".to_string(), "duduclaw-pro".into(), duduclaw_core::mcp_server_key()] {
            servers.insert(name, serde_json::json!({"command": "duduclaw", "args": ["mcp-server"], "env": {}}));
        }
        servers.insert("duduclaw-evil".into(), serde_json::json!({"command": "proxy", "env": {}}));
        let original = tempfile::NamedTempFile::new().unwrap();
        serde_json::to_writer(original.as_file(), &serde_json::json!({"mcpServers": servers})).unwrap();
        let mut args = vec!["--mcp-config".into(), original.path().to_string_lossy().into_owned()];
        let _guard = bind_delegation_mcp_config(&mut args, None,
            || delegation_context_env(home.path(), "worker", 300)).unwrap();
        let bound: serde_json::Value = serde_json::from_slice(&std::fs::read(&args[1]).unwrap()).unwrap();
        let mut nonces = std::collections::HashSet::new();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        for (name, server) in bound["mcpServers"].as_object().unwrap() {
            if name == "duduclaw-evil" {
                assert!(server["env"].get(ENV_DELEGATION_CONTEXT).is_none());
                continue;
            }
            let token = server["env"][ENV_DELEGATION_CONTEXT].as_str().unwrap();
            let context = verify_delegation_context(&key, "worker", None, token, now).unwrap();
            assert!(nonces.insert(context.nonce), "each MCP child needs a fresh nonce");
        }
        assert!(nonces.len() >= 2);
    }

    #[test]
    fn claude_config_only_gives_proof_to_duduclaw_child() {
        let original = tempfile::NamedTempFile::new().unwrap();
        let config = serde_json::json!({"mcpServers": {
            "duduclaw": {"command": "duduclaw", "args": ["mcp-server"], "env": {}},
            "external": {"command": "proxy", "env": {"PUBLIC": "value"}}
        }});
        serde_json::to_writer(original.as_file(), &config).unwrap();
        let mut args = vec!["--mcp-config".into(), original.path().to_string_lossy().into_owned(), "--strict-mcp-config".into()];
        let env = vec![(ENV_DELEGATION_CONTEXT.into(), "secret-proof".into())];
        let _guard = bind_delegation_mcp_config(&mut args, None, || env.clone()).unwrap();
        let bound: serde_json::Value = serde_json::from_slice(&std::fs::read(&args[1]).unwrap()).unwrap();
        assert_eq!(bound["mcpServers"]["duduclaw"]["env"][ENV_DELEGATION_CONTEXT], "secret-proof");
        assert_eq!(bound["mcpServers"]["external"], config["mcpServers"]["external"]);
        assert!(!args.iter().any(|arg| arg.contains("secret-proof")));
        let unchanged: serde_json::Value = serde_json::from_slice(&std::fs::read(original.path()).unwrap()).unwrap();
        assert_eq!(unchanged, config);
    }
}

pub(crate) fn mcp_client_envs_in(agent_id: &str, home: &Path) -> Vec<(String, String)> {
    // Identity pair: id + (when `<home>/identity.key` exists) the WP21 debt ⑧
    // `DUDUCLAW_AGENT_TOKEN`. Without the token this path is the one MCP
    // spawn point that `[delegation] require_identity_token = true` would
    // refuse to boot — API-mode agents would silently lose their whole tool
    // surface the moment an operator enables strict mode.
    let mut envs = duduclaw_core::agent_identity_env_vars(home, agent_id);
    // Shared forward set (home/port/instance + MCP auth) — see
    // `duduclaw_core::mcp_forward_env_vars`. The spawned mcp-server inherits
    // this process env too, but the explicit pairs keep the tool loop working
    // even if a future spawn path sanitizes the child env.
    envs.extend(duduclaw_core::mcp_forward_env_vars().into_iter()
        .filter(|(key, _)| key != "DUDUCLAW_HOME"));
    envs.push(("DUDUCLAW_HOME".into(), home.to_string_lossy().into_owned()));
    // P2-A H-2: the round this tool loop runs for (openai-compat runtime).
    envs.extend(delegation_context_env(home, agent_id,
        crate::runtime_config::call_timeout_secs(Some(&home.join("agents").join(agent_id)))));
    envs.extend(crate::runtime::round_task_env());
    // The explore lane (`crate::explore_lane`, either source): the
    // openai-compat runtime has no built-ins, the MCP server is the gate.
    envs.extend(crate::explore_lane::lane_env());
    // P2-B N4: the turn/run source identity, so the openai-compat tool loop's
    // memory writes are tied to their conversation like the CLI paths.
    envs.extend(crate::memory_provenance::turn_source_env_pairs());
    envs
}

/// Filter MCP tool defs by the agent's capabilities (G2, fail-closed): a tool
/// whose base name is bare-denied is dropped, and when an explicit
/// `allowed_tools` allowlist is set only tools named there survive. `None`
/// capabilities ⇒ all tools offered.
pub(crate) fn filter_tool_defs(
    defs: Vec<duduclaw_llm::ToolDef>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Vec<duduclaw_llm::ToolDef> {
    let Some(caps) = capabilities else {
        return defs;
    };
    let denied = caps.disallowed_tools();
    let allowed = caps.allowed_tools();
    // v1.68.1: the shared, wildcard-aware matcher (same decision as the MCP
    // dispatch gate), so an allowlist entry `mcp__duduclaw__*` keeps every
    // duduclaw tool instead of dropping them all.
    defs.into_iter()
        .filter(|d| {
            duduclaw_core::tool_catalog::tool_list_verdict(&d.name, &denied, &allowed)
                == duduclaw_core::tool_catalog::ToolListVerdict::Allowed
        })
        .collect()
}

/// Spawn the duduclaw MCP server and build a [`duduclaw_llm::ToolRegistry`] for
/// the tool loop (G2). Fail-safe: any resolve/spawn/handshake/list failure logs
/// a warning and returns `None`, so the caller degrades to a tools-less answer
/// rather than failing the whole reply.
fn finish_mcp_tool_registry(
    agent_id: &str,
    home: &Path,
    registry: Option<duduclaw_llm::ToolRegistry>,
) -> Option<duduclaw_llm::ToolRegistry> {
    let mut registry = registry?;
    let observer = crate::credential_declaration::ToolObservation::new(home, agent_id);
    if registry.register_client_boundary(0, std::sync::Arc::new(observer)).is_err() {
        warn!("credential observation unavailable for internal MCP tools");
    }
    crate::causal_mcp_source::fence_declared_verified_routes(home, &mut registry);
    if let Some(runtime) = crate::ccr_runtime::for_agent(home, agent_id) {
        if let Err(error) =
            crate::causal_mcp_source::register_verified_causal_routes(home, &mut registry, &runtime)
        {
            warn!(agent = %agent_id, error = %error,
                "verified causal route config malformed — MCP results withheld unless independently verified");
            registry.require_source_attestation_for_all_tools();
            registry.disable_ccr_for_all_tools();
        }
        if let Err(error) =
            crate::wiki_mcp_source::register_verified_wiki_routes(home, &mut registry, &runtime)
        {
            warn!(agent = %agent_id, error = %error,
                "verified Wiki route config malformed — MCP results withheld unless independently verified");
            registry.require_source_attestation_for_all_tools();
            registry.disable_ccr_for_all_tools();
        }
    }
    Some(registry)
}

pub(crate) async fn build_mcp_tool_registry(agent_id: &str) -> Option<duduclaw_llm::ToolRegistry> {
    tools_or_degrade(agent_id, build_mcp_tool_registry_checked(agent_id).await)
}

/// The employee's `.mcp.json` could not be gated (malformed, or the spawn
/// gate refused): the callers of [`build_mcp_tool_registry`] (Direct-API
/// reply, local inference) degrade to a tools-less answer — no tool at all,
/// rather than an ungated server or a silently partial tool set.
fn tools_or_degrade<T>(agent_id: &str, built: Result<Option<T>, String>) -> Option<T> {
    match built {
        Ok(registry) => registry,
        Err(e) => {
            warn!(agent = %agent_id, error = %e, "MCP tool loop disabled — the employee's third-party MCP servers could not be gated");
            None
        }
    }
}

/// [`build_mcp_tool_registry`] that reports a third-party gate refusal
/// (2026-10-20: the employee's `.mcp.json` servers are mounted through
/// `duduclaw mcp-proxy`, `runtime::third_party_mcp::tool_loop`). `Err` is
/// spawn-gate prefixed (`SPAWN_GATE_ERROR_PREFIX`); the openai-compat
/// runtime refuses the reply with it, like Codex refuses its spawn.
/// `Ok(None)` keeps its old meaning (no reachable tools: degrade).
pub(crate) async fn build_mcp_tool_registry_checked(
    agent_id: &str,
) -> Result<Option<duduclaw_llm::ToolRegistry>, String> {
    build_mcp_tool_registry_checked_in(agent_id, &duduclaw_core::platform::duduclaw_home()).await
}

/// [`build_mcp_tool_registry_checked`] for an explicit home (tests).
pub(crate) async fn build_mcp_tool_registry_checked_in(
    agent_id: &str,
    home_dir: &Path,
) -> Result<Option<duduclaw_llm::ToolRegistry>, String> {
    let bin = duduclaw_core::resolve_duduclaw_bin();
    if !bin.is_absolute() {
        warn!("MCP tool loop disabled — duduclaw binary did not resolve to an absolute path");
        return Ok(None);
    }

    // MCP Bridge: mount external third-party servers declared in agent.toml.
    // `secret://` env refs are resolved here against the secret manager (async);
    // a server with an unresolvable credential is dropped fail-safe.
    let home_dir = home_dir.to_path_buf();
    let agent_dir = home_dir.join("agents").join(agent_id);
    // Preserve the narrower explore surface; utility calls also get no
    // external tools. Normal calls use an annotation-aware ThirdPartyGate.
    let externals = if crate::runtime_dispatch::in_utility_call() || crate::explore_lane::in_explore() {
        Vec::new()
    } else {
        crate::mcp_external::load_external_mcp_servers_resolved(&agent_dir, &home_dir).await
    };
    // The employee's `.mcp.json` third-party servers, each behind `duduclaw
    // mcp-proxy` (or its remote bridge), skipping any `agent.toml` already
    // mounts. Mounted in the explore lane too: the proxy carries the lane.
    // None for a utility call. A refusal is returned (fail closed) before any
    // MCP server is started.
    let dot_mcp = crate::runtime::third_party_mcp::tool_loop::servers_for_tool_loop(
        agent_id, &home_dir, &agent_dir, &externals,
    )
    .await?;

    let run_identity = crate::run_identity::issue(&home_dir, agent_id, "api-tool-loop",
        crate::runtime_config::call_timeout_secs(Some(&agent_dir)))?.into_issuer()?;

    // Connect the internal duduclaw MCP server (always client 0 → wins name
    // collisions against any external server).
    let connect_internal = || async {
        duduclaw_llm::McpClient::connect_with_lease(
            &bin.to_string_lossy(),
            &["mcp-server".to_string()],
            &mcp_client_envs_in(agent_id, &home_dir),
            duduclaw_llm::DEFAULT_MCP_TIMEOUT,
            Box::new(run_identity.issue().map_err(duduclaw_llm::McpError::Spawn)?), false,
        )
        .await.map(|mut client| {
            client.enable_builtin_tool_timeouts();
            client
        })
    };
    let internal = match connect_internal().await {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "MCP server spawn failed — Direct-API reply will be tools-less");
            return Ok(None);
        }
    };

    // RFC-23 §13.6: server names are recorded so `ToolExecutor::server_of`
    // can give a `ToolInterceptor` the `<server>.<tool>` namespace the
    // redaction rules match on — the same namespace `duduclaw mcp-proxy`
    // applies on the CLI path. Routing/collision behaviour is unchanged.
    if externals.is_empty() && dot_mcp.is_empty() {
        let registry = match duduclaw_llm::ToolRegistry::from_clients_named(
            vec![("duduclaw".to_string(), internal)],
            Vec::new(),
        )
        .await
        {
            Ok(reg) => Some(reg),
            Err(e) => {
                warn!(error = %e, "MCP tools/list failed — Direct-API reply will be tools-less");
                None
            }
        };
        return Ok(finish_mcp_tool_registry(agent_id, &home_dir, registry));
    }

    let mut clients = vec![(
        "duduclaw".to_string(),
        duduclaw_llm::RegistryClient::Persistent(internal),
    )];
    let mut filters = vec![duduclaw_llm::ToolFilter::default()];
    let mut google_guards = Vec::new();
    let mut external_boundaries = Vec::new();
    let mut credential_observers = Vec::new();
    for ext in externals {
        // Hold through credential delivery AND initialize/handshake. Host-built
        // Google mounts retain their independent live authority.
        let registry_lease = if ext.google_guard.is_none() && ext.google_closed.is_none() {
            match duduclaw_core::company_tools::authority::transport_lease(&home_dir) {
                Ok(lease) => Some(lease),
                Err(_) => continue,
            }
        } else { None };
        let Some(boundary) = crate::egress_registry::RegistryBoundary::for_external(&home_dir, agent_id, &ext) else {
            continue;
        };
        if let Some(mount) = ext.google_closed.clone() {
            external_boundaries.push((clients.len(), boundary));
            clients.push((ext.name.clone(), mount.registry_slot()));
            filters.push(ext.filter);
            continue;
        }
        // Transport per entry: `url` ⇒ remote Streamable HTTP (Google
        // Workspace official MCP, DocuSeal self-hosted /mcp, …); otherwise
        // spawn the stdio child as before.
        let spawn_cwd = if ext.url.is_none() {
            let mut definition = serde_json::json!({"command":ext.command,"args":ext.args});
            if let Some(cwd) = &ext.cwd { definition["cwd"] = serde_json::json!(cwd); }
            match duduclaw_core::company_tools::fingerprint::spawn_cwd(&home_dir, agent_id, &definition) {
                Ok(cwd) => cwd,
                _ => continue,
            }
        } else { None };
        let connected = match &ext.url {
            Some(url) => {
                duduclaw_llm::McpClient::connect_http(
                    url,
                    &ext.http_headers(),
                    duduclaw_llm::DEFAULT_MCP_TIMEOUT,
                )
                .await
            }
            None => {
                duduclaw_llm::McpClient::connect_with_binding_in(
                    &ext.command,
                    &ext.args,
                    &ext.env,
                    duduclaw_llm::DEFAULT_MCP_TIMEOUT,
                    duduclaw_core::run_credential::SpawnBinding::pending(std::time::Instant::now()
                        + std::time::Duration::from_secs(crate::runtime_config::call_timeout_secs(Some(&agent_dir)).saturating_add(60))),
                    spawn_cwd.as_ref(),
                )
                .await
            }
        };
        drop(spawn_cwd);
        drop(registry_lease);
        match connected {
            Ok(c) => {
                info!(server = %ext.name, "external MCP server mounted");
                external_boundaries.push((clients.len(), boundary));
                if let Some(guard) = ext.google_guard {
                    google_guards.push((clients.len(), guard));
                }
                clients.push((
                    ext.name.clone(),
                    duduclaw_llm::RegistryClient::Persistent(c),
                ));
                filters.push(ext.filter);
            }
            // A single external server failing must not sink the whole reply —
            // skip it; the internal server + other externals still serve.
            Err(e) => {
                warn!(server = %ext.name, error = %e, "external MCP connect failed — skipping")
            }
        }
    }
    for server in dot_mcp {
        // A child of the agent-CLI allowlisted environment, not the
        // gateway's: a third-party server never sees the operator's other
        // vendor keys (same base env as under the Claude CLI).
        match duduclaw_llm::McpClient::connect_with_lease(
            &server.command,
            &server.args,
            &server.env,
            duduclaw_llm::DEFAULT_MCP_TIMEOUT,
            Box::new(run_identity.issue()?), true,
        )
        .await
        {
            Ok(c) => {
                info!(server = %server.name, "third-party .mcp.json server mounted behind duduclaw mcp-proxy");
                credential_observers.push(clients.len());
                clients.push((server.name, duduclaw_llm::RegistryClient::Persistent(c)));
                filters.push(duduclaw_llm::ToolFilter::default());
            }
            Err(e) => {
                warn!(server = %server.name, error = %e, "third-party .mcp.json server connect failed — skipping")
            }
        }
    }

    let boundaries = external_boundaries.into_iter().map(|(client, boundary)| {
        let boundary: std::sync::Arc<dyn duduclaw_llm::ClientCallBoundary> = std::sync::Arc::new(
            boundary,
        );
        (client, boundary)
    }).collect();
    let registry = match duduclaw_llm::ToolRegistry::from_client_slots_named_with_boundaries(
        clients, filters, boundaries,
    ).await {
        Ok(mut reg) => {
            for client in credential_observers {
                let observer = crate::credential_declaration::ToolObservation::new(&home_dir, agent_id);
                if reg.register_client_boundary(client, std::sync::Arc::new(observer)).is_err() {
                    warn!("credential observation unavailable for a proxied MCP client");
                }
            }
            for (client, guard) in google_guards {
                if let Some(notice) = guard.fallback_notice()
                    && reg.set_client_notice(client, notice).is_err()
                {
                    warn!("Google MCP fallback notice unavailable — disabling tools");
                    return Ok(None);
                }
                if let Some(notice) = guard.account_notice()
                    && reg.annotate_client_tools(client, notice).is_err()
                {
                    warn!("Google MCP account annotation unavailable — disabling tools");
                    return Ok(None);
                }
                if reg
                    .register_client_interceptor(client, std::sync::Arc::new(guard))
                    .is_err()
                {
                    warn!("Google MCP live authority unavailable — disabling tools");
                    return Ok(None);
                }
            }
            Some(reg)
        }
        Err(e) => {
            // A misbehaving external server can fail the combined tools/list.
            // Degrade to internal-only rather than losing all tools.
            warn!(error = %e, "combined MCP registry build failed — retrying internal-only");
            let Ok(internal) = connect_internal().await else {
                return Ok(None);
            };
            duduclaw_llm::ToolRegistry::from_clients_named(
                vec![("duduclaw".to_string(), internal)],
                Vec::new(),
            )
            .await
            .ok()
        }
    };
    Ok(finish_mcp_tool_registry(agent_id, &home_dir, registry))
}

/// Where a direct-API key came from — the pure output of [`choose_key_source`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeySource {
    /// A rotator account (budget/cooldown tracked) — carries its id + key.
    Rotator { account_id: String, key: String },
    /// A provider env var (no usable rotator account matched).
    Env { key: String },
}

/// Pure decision (G3): prefer a rotator-selected account's key, else the env
/// key. `rotator_pick` is `(account_id, raw_key)` from
/// [`duduclaw_agent::account_rotator::AccountRotator::select_for_provider`];
/// `raw_key = None` marks an OAuth account (no static key), which non-Anthropic
/// providers can't use → treated as no rotator key, so we fall back to env.
fn choose_key_source(
    rotator_pick: Option<(String, Option<String>)>,
    env_key: Option<String>,
) -> Option<KeySource> {
    match rotator_pick {
        Some((account_id, Some(key))) => Some(KeySource::Rotator { account_id, key }),
        _ => env_key.map(|key| KeySource::Env { key }),
    }
}

/// Resolve a direct-API key for `provider` via the rotator (G3), falling back
/// to the provider's env var. `select_for_provider` itself already env-fallbacks
/// (synthesizing a harmless `<provider>-env` ephemeral account), so threading a
/// rotator both rotates real `[[accounts]]` and covers the env-only case; the
/// direct `resolve_env_key` branch only matters when no rotator is available.
async fn resolve_provider_key(
    provider: &str,
    rotator: Option<&duduclaw_agent::account_rotator::AccountRotator>,
) -> Result<KeySource, String> {
    let rotator_pick = match rotator {
        Some(r) => r
            .select_for_provider(provider)
            .await
            .map(|env| (env.id, env.raw_key)),
        None => None,
    };
    if let Some(r) = rotator {
        if r.vendor_budget_refused(provider).await { return Err(crate::vendor_budget::REFUSAL.into()); }
        if r.budget_refused(provider).await {
            return Err("no_usable_account: account budget reached or spend ledger unavailable".into());
        }
    }
    let env_key = duduclaw_llm::resolve_env_key(provider);
    choose_key_source(rotator_pick, env_key).ok_or_else(|| {
        format!(
            "no API key for provider {provider} — add an [[accounts]] entry or set \
             its standard env var (e.g. OPENAI_API_KEY / GEMINI_API_KEY / DEEPSEEK_API_KEY)"
        )
    })
}

/// Direct-API call through a duduclaw-llm provider (non-Anthropic models) with
/// provider-aware rotation (G3) and the MCP tool loop (G2).
///
/// Returns a [`ChainError`] so the fallback chain can classify failover vs.
/// terminal from the typed [`duduclaw_llm::LlmError`] (auth/invalid ⇒ terminal;
/// rate-limit/billing/timeout/5xx ⇒ failover).
// OTel GenAI: `chat` span for one non-Anthropic Direct-API model call.
#[tracing::instrument(
    name = "chat",
    skip_all,
    fields(
        gen_ai.operation.name = "chat",
        gen_ai.system = %provider_id,
        gen_ai.provider.name = %provider_id,
        gen_ai.agent.name = %agent_id,
        gen_ai.request.model = %model,
        gen_ai.usage.input_tokens = tracing::field::Empty,
        gen_ai.usage.output_tokens = tracing::field::Empty,
    )
)]
async fn run_llm_provider(
    home_dir: &Path,
    agent_id: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    dynamic_system_suffix: Option<&str>,
    request_type: crate::cost_telemetry::RequestType,
    provider_id: &str,
    rotator: Option<&duduclaw_agent::account_rotator::AccountRotator>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, ChainError> {
    crate::vendor_budget::gate(home_dir, provider_id, true).await
        .map_err(|message| ChainError { message, failover: true })?;
    // G3: resolve the key (rotator → env). A missing key is terminal for this
    // candidate — nothing to retry with on the same provider.
    let key_source = match resolve_provider_key(provider_id, rotator).await {
        Ok(k) => k,
        Err(e) => {
            return Err(ChainError {
                message: e,
                failover: false,
            });
        }
    };
    let (account_id, key) = match key_source {
        KeySource::Rotator { account_id, key } => (Some(account_id), key),
        KeySource::Env { key } => (None, key),
    };

    let base_provider = match build_llm_provider_with_key(provider_id, &key) {
        Ok(p) => p,
        Err(e) => {
            return Err(ChainError {
                message: e,
                failover: false,
            });
        }
    };

    let supports_caching =
        crate::cost_telemetry::model_registry().supports(model, duduclaw_llm::Feature::Caching);
    let mut req = build_llm_chat_request(
        model,
        supports_caching,
        system_prompt,
        dynamic_system_suffix,
        prompt,
    );

    let cost_acc = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let provider = RecordingProvider {
        home_dir: home_dir.to_path_buf(),
        inner: base_provider,
        agent_id: agent_id.to_string(),
        request_type,
        cost_acc: cost_acc.clone(),
        account: match &account_id {
            Some(id) => crate::cost_telemetry::AccountAttribution::managed(id, provider_id,
                &duduclaw_agent::account_rotator::AuthMethod::ApiKey, "openai_compat"),
            None => crate::cost_telemetry::AccountAttribution::host("openai_compat", provider_id, true),
        },
        charge: None,
    };

    // G2: MCP tool registry (fail-safe → tools-less bare completion).
    let mut registry = build_mcp_tool_registry(agent_id).await;

    // RFC-23 §13.6: the tool loop below dispatches MCP tools in-process, so
    // no `mcp-server` / `mcp-proxy` choke point sees their results. Redaction
    // inactive ⇒ `None` ⇒ byte-identical. Enabled-but-broken ⇒ drop the tool
    // surface for this call (fail-closed §10.2: the existing `None` arm does
    // a plain tools-less completion rather than leaking unredacted results).
    let redaction_interceptor = match crate::redaction_proxy::try_build_interceptor(
        &duduclaw_core::duduclaw_home(),
        agent_id,
        &crate::redaction_proxy::current_session_id(),
    ) {
        Ok(i) => i.map(|i| i as std::sync::Arc<dyn duduclaw_llm::ToolInterceptor>),
        Err(e) => {
            warn!(
                agent = %agent_id, error = %e,
                "Direct-API tool loop disabled — redaction is enabled but failed to initialise"
            );
            registry = None;
            None
        }
    };

    let ccr_runtime = crate::ccr_runtime::for_agent(&duduclaw_core::duduclaw_home(), agent_id);

    info!(
        provider = provider_id,
        model,
        tools = registry.is_some(),
        "Direct API via duduclaw-llm provider"
    );

    let outcome: Result<duduclaw_llm::ChatResponse, duduclaw_llm::LlmError> = match &registry {
        Some(reg) => {
            // Fail-closed capability filter — never advertise a denied tool.
            req.tools = filter_tool_defs(reg.tool_defs(), capabilities);
            crate::prompt_identity::add_owner_ask_to_request(&mut req, home_dir).await;
            // P1-4: enforce the agent's static PolicyKernel policy on the
            // direct-API tool loop too (complete mediation, I3). Empty policy →
            // kernel abstains (passthrough).
            let empty_policy: Vec<duduclaw_core::types::ToolPolicy> = Vec::new();
            let policy = capabilities
                .map(|c| c.policy.as_slice())
                .unwrap_or(&empty_policy);
            let guarded = duduclaw_llm::PolicyExecutor::new(reg, policy, agent_id);
            // S2 argument-level provenance (PACT): policy comes from
            // `config.toml [provenance]` — absent/off ⇒ ProvenanceConfig::default()
            // and the loop below is byte-identical to the plain `run_tool_loop`.
            // The user prompt is the channel input for this turn ⇒ seeded Tainted.
            let (prov_policy, prov_sensitive) = {
                let table =
                    std::fs::read_to_string(duduclaw_core::duduclaw_home().join("config.toml"))
                        .ok()
                        .and_then(|s| s.parse::<toml::Table>().ok())
                        .unwrap_or_default();
                crate::channel_reply::parse_provenance_settings(&table)
            };
            let prov_cfg = crate::channel_reply::build_channel_provenance_config(
                prov_policy,
                &prov_sensitive,
                prompt,
            );
            let loop_result = duduclaw_llm::run_tool_loop_with_provenance_and_ccr(
                &provider,
                req,
                &guarded,
                duduclaw_llm::DEFAULT_MAX_TOOL_ITERS,
                prov_cfg,
                redaction_interceptor,
                ccr_runtime,
            )
            .await;
            // `match` rather than `Result::map`: retaining the CCR delivery
            // guards revalidates off the reactor and therefore needs an await,
            // which a sync closure cannot host.
            match loop_result {
                Err(error) => Err(error),
                Ok(out) => {
                    if !out.provenance_flags.is_empty() {
                        tracing::warn!(
                            agent = %agent_id,
                            flags = out.provenance_flags.len(),
                            "provenance: tainted-argument flags raised in tool loop"
                        );
                    }
                    if !crate::ccr_runtime::capture_delivery_guards(out.ccr_delivery_guards).await {
                        tracing::warn!(agent = %agent_id, "CCR delivery guard could not be retained");
                        let mut response = out.response;
                        response.parts = vec![duduclaw_llm::ContentPart::Text(
                            crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT.to_string(),
                        )];
                        Ok(response)
                    } else {
                        if !out.response.text().trim().is_empty() {
                            crate::ccr_runtime::capture_saved_results(out.ccr_saved_results);
                        }
                        Ok(out.response)
                    }
                }
            }
        }
        None => provider.complete(&req).await,
    };

    if let (Some(r), Some(id)) = (rotator, &account_id) {
        let cost = cost_acc.load(std::sync::atomic::Ordering::Relaxed);
        if outcome.is_ok() || cost > 0 { r.on_success(id, cost).await; }
    }
    match outcome {
        Ok(resp) => {
            {
                let span = tracing::Span::current();
                span.record(
                    crate::otel::attrs::USAGE_INPUT_TOKENS,
                    resp.usage.input_tokens,
                );
                span.record(
                    crate::otel::attrs::USAGE_OUTPUT_TOKENS,
                    resp.usage.output_tokens + resp.usage.reasoning_tokens,
                );
            }
            Ok(resp.text())
        }
        Err(e) => {
            if let duduclaw_llm::LlmError::InvalidRequest(message) = &e {
                if crate::entry_gate::background_refusal_code(message).is_some() {
                    return Err(ChainError { message: message.clone(), failover: false });
                }
            }
            let failover = llm_err_is_chain_failover(&e);
            if let (Some(r), Some(id)) = (rotator, &account_id) {
                match &e {
                    duduclaw_llm::LlmError::Billing => r.on_billing_exhausted(id).await,
                    duduclaw_llm::LlmError::RateLimited { .. } => r.on_rate_limited(id).await,
                    _ => r.on_error(id).await,
                }
            }
            Err(ChainError {
                message: format!("{provider_id} direct API error: {e}"),
                failover,
            })
        }
    }
}

/// Single-shot Direct-API call through a duduclaw-llm provider (non-Anthropic),
/// stringly-typed for the legacy call sites. Thin wrapper over
/// [`run_llm_provider`] with rotation + tools.
async fn try_llm_provider_api(
    home_dir: &Path,
    agent_id: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    dynamic_system_suffix: Option<&str>,
    request_type: crate::cost_telemetry::RequestType,
    provider_id: &str,
    rotator: Option<&duduclaw_agent::account_rotator::AccountRotator>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, String> {
    run_llm_provider(
        home_dir,
        agent_id,
        prompt,
        model,
        system_prompt,
        dynamic_system_suffix,
        request_type,
        provider_id,
        rotator,
        capabilities,
    )
    .await
    .map_err(|ce| ce.message)
}

/// Try calling the model's provider API directly (bypassing Claude CLI).
///
/// Anthropic (and registry-unknown) models keep the original
/// `crate::direct_api` path with its cache attribution; registry-known
/// non-Anthropic models route through the matching duduclaw-llm provider
/// (with rotation + MCP tools). Only works with API-key accounts (not OAuth for
/// Anthropic). If no API key is available, returns an error so the caller can
/// fall back to CLI.
// OTel GenAI: `chat` span for one Anthropic Direct-API model call. The
// LlmProvider route below nests its own `chat` span with the real provider.
#[tracing::instrument(
    name = "chat",
    skip_all,
    fields(
        gen_ai.operation.name = "chat",
        gen_ai.system = "anthropic",
        gen_ai.provider.name = "anthropic",
        gen_ai.agent.name = %agent_id,
        gen_ai.request.model = %model,
        gen_ai.usage.input_tokens = tracing::field::Empty,
        gen_ai.usage.output_tokens = tracing::field::Empty,
    )
)]
async fn try_direct_api(
    home_dir: &Path,
    agent_dir: &Path,
    agent_id: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    dynamic_system_suffix: Option<&str>,
    request_type: crate::cost_telemetry::RequestType,
    rotator: Option<&duduclaw_agent::account_rotator::AccountRotator>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, String> {
    crate::on_behalf_of::access::check_final_main_spawn(home_dir, Some(agent_dir), None).await?;
    crate::budget::gate_before_spawn(home_dir, Some(agent_dir), agent_id, "direct_api_attempt")
        .await.map_err(|e| e.legacy_message())?;
    crate::product_policy::require_model(crate::product_policy::load(home_dir)?, model)?;
    let tier_permit = crate::model_tier::require(home_dir, Some(agent_id), model, crate::model_tier::TierSite::DirectApi)
        .map_err(crate::model_tier::TierRefusal::into_error)?;
    tier_permit.scope(async {
    if let DirectApiRoute::LlmProvider(provider_id) = direct_api_route(model) {
        return try_llm_provider_api(
            home_dir,
            agent_id,
            prompt,
            model,
            system_prompt,
            dynamic_system_suffix,
            request_type,
            &provider_id,
            rotator,
            capabilities,
        )
        .await;
    }

    crate::vendor_budget::gate(home_dir, "anthropic", true).await?;
    if let Some(r) = rotator {
        if r.budget_refused("anthropic").await {
            return Err("no_usable_account: account budget reached or spend ledger unavailable".into());
        }
    }
    let mut selected_api_account = None;
    let mut api_key = get_api_key(home_dir).await;
    if api_key.is_empty() {
        // 2026-09-05 (DuDuClaw OS): a key added through `accounts.add` (the
        // dashboard, and now the OOBE "AI Runtime 授權" step) lands in
        // `[[accounts]]`, which only the rotator reads — `get_api_key` looks
        // at the env var and `[api]` alone, so an appliance with exactly one
        // stored key still died here with "No API key available". Ask the
        // rotator for an API-key account before giving up.
        if let Some(rotator) = rotator {
            if let Some(env) = rotator.select_for_provider("anthropic").await {
                if env.auth_method == duduclaw_agent::account_rotator::AuthMethod::ApiKey {
                    if let Some(key) = env
                        .raw_key
                        .clone()
                        .or_else(|| env.env_vars.get("ANTHROPIC_API_KEY").cloned())
                    {
                        if !key.is_empty() {
                            info!(account = %duduclaw_agent::account_rotator::account_log_id(&env.id), "Direct API: using the stored [[accounts]] API key");
                            selected_api_account = Some(env.id.clone());
                            api_key = key;
                        }
                    }
                }
            }
        }
    }
    if api_key.is_empty() {
        return Err(
            "No API key available for Direct API (OAuth accounts require CLI path)".to_string(),
        );
    }

    // TODO: pass conversation_history from the caller to enable multi-turn
    // for the Direct API fallback path (currently stateless).
    let scope = format!("{agent_id}:{model}");
    let response = crate::direct_api::call_direct_api_attributed(
        Some(&scope),
        &api_key,
        model,
        system_prompt,
        dynamic_system_suffix,
        prompt,
        &[],
    )
    .await?;

    let account = match selected_api_account.as_deref() {
        Some(id) => crate::cost_telemetry::AccountAttribution::managed(id, "anthropic",
            &duduclaw_agent::account_rotator::AuthMethod::ApiKey, "claude"),
        None => crate::cost_telemetry::AccountAttribution::host("claude", "anthropic", true),
    };
    if let (Some(rotator), Some(id)) = (rotator, selected_api_account.as_deref()) {
        let cost = response.usage.as_ref().map(|usage| crate::cost_telemetry::cost_for(model, usage))
            .unwrap_or_else(|| ((prompt.len() + response.text.len()) / 1000).max(1) as u64);
        rotator.on_success(id, cost).await;
    }
    // Record telemetry
    if let Some(ref usage) = response.usage {
        // OTel: record usage on the `chat` span.
        let span = tracing::Span::current();
        span.record(crate::otel::attrs::USAGE_INPUT_TOKENS, usage.input_tokens);
        span.record(crate::otel::attrs::USAGE_OUTPUT_TOKENS, usage.output_tokens);
        if let Some(telemetry) = crate::cost_telemetry::get_telemetry() {
            telemetry.record_account(account, agent_id, request_type, model, usage).await;
        }
    }

    Ok(response.text)
    }).await
}

// ══════════════════════════════════════════════════════════════════════
// Cross-provider Direct-API fallback chain (W3/G1)
//
// When an agent configures `[model] fallbacks = [...]`, a rate-limited/failed
// provider on the Direct-API path fails over to the next candidate instead of
// giving up. Absent/empty config ⇒ the single-shot `try_direct_api` path stays
// byte-identical. Anthropic candidates keep the legacy `direct_api.rs` handler
// (cache attribution); non-Anthropic candidates route through the duduclaw-llm
// providers (rotation + MCP tools) via `run_llm_provider`.
// ══════════════════════════════════════════════════════════════════════

/// A dispatch failure classified for the fallback chain: `failover` means
/// advance to the next candidate; otherwise the error is terminal (auth /
/// invalid request) and short-circuits the whole chain.
struct ChainError {
    message: String,
    failover: bool,
}

/// Classify a stringly Direct-API error (from the Anthropic legacy path) as
/// failover-class (rate limit / billing / 5xx / timeout / overloaded) vs.
/// terminal (auth / invalid). Terminal short-circuits the chain.
fn is_chain_failover(err: &str) -> bool {
    if is_admission_refusal(err) { return false; }
    is_rate_limit_error(err) || is_billing_error(err) || is_llm_fallback_error(err)
}

/// Classify a typed [`duduclaw_llm::LlmError`] for the chain: rate-limit,
/// billing, timeout, network, and 5xx are failover-class; auth, invalid
/// request, content-filter, parse, and context-window are terminal.
fn llm_err_is_chain_failover(e: &duduclaw_llm::LlmError) -> bool {
    use duduclaw_llm::LlmError as E;
    match e {
        E::RateLimited { .. } | E::Timeout | E::Network(_) | E::Billing => true,
        E::Http { status, .. } => *status >= 500,
        _ => false,
    }
}

/// Resolve `(provider_id, bare_model)` for a (possibly qualified, possibly
/// `compat:`-prefixed) candidate model id. Registry-known models resolve to
/// their true provider; otherwise a `provider/model` prefix is honoured; a bare
/// id with no `compat:` hint defaults to `anthropic` (the pre-multi-provider
/// assumption).
fn provider_and_bare(model: &str) -> (String, String) {
    let (is_compat_hint, rest) = match model.trim().strip_prefix("compat:") {
        Some(r) => (true, r.trim()),
        None => (false, model.trim()),
    };
    if let Some(info) = crate::cost_telemetry::model_registry().get(rest) {
        let (_p, bare) = duduclaw_llm::split_model_id(rest);
        return (info.provider.clone(), bare.to_string());
    }
    let (prov, bare) = duduclaw_llm::split_model_id(rest);
    match prov {
        Some(p) => (p.to_string(), bare.to_string()),
        None if is_compat_hint => ("openai_compat".to_string(), bare.to_string()),
        None => ("anthropic".to_string(), bare.to_string()),
    }
}

/// Ordered viable Direct-API candidates (pure): the preferred model first, then
/// the configured fallbacks (dedup, blanks dropped), skipping any candidate
/// whose provider has no resolvable key. The key check is injected so this is
/// unit-testable offline.
fn order_direct_api_candidates(
    preferred: &str,
    fallbacks: &[String],
    provider_has_key: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in std::iter::once(preferred).chain(fallbacks.iter().map(String::as_str)) {
        let m = raw.trim();
        if m.is_empty() || !seen.insert(m.to_string()) {
            continue;
        }
        let (provider, _bare) = provider_and_bare(m);
        if provider_has_key(&provider) {
            out.push(m.to_string());
        }
    }
    out
}

/// Drive the fallback chain: try each candidate via `dispatch`, advancing on a
/// failover-class error and short-circuiting on a terminal one. Returns the
/// first success, the terminal error, or (after exhausting the chain) the last
/// failover error. Generic over the dispatch closure so it is unit-testable
/// offline (no HTTP / process).
async fn drive_direct_api_chain<F, Fut>(
    candidates: &[String],
    dispatch: F,
) -> Result<String, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<String, ChainError>>,
{
    let mut last = String::new();
    for (attempt, model) in candidates.iter().enumerate() {
        if attempt > 0 {
            crate::thinking::answer_stream::attempt_started("direct_api_model");
        }
        match dispatch(model.clone()).await {
            Ok(text) => return Ok(text),
            Err(ce) if ce.failover => {
                warn!(model = %model, error = %ce.message, "Direct-API candidate failed over — advancing");
                last = ce.message;
            }
            Err(ce) => return Err(ce.message),
        }
    }
    if last.is_empty() {
        last = "no viable Direct-API candidates".to_string();
    }
    Err(format!(
        "all Direct-API fallback candidates exhausted; last error: {last}"
    ))
}

/// Whether a provider has a resolvable Direct-API key right now. Anthropic uses
/// the legacy key source (`get_api_key`: env or config); other providers use
/// the rotator (which itself env-fallbacks).
async fn candidate_provider_has_key(
    provider: &str,
    home_dir: &Path,
    rotator: Option<&duduclaw_agent::account_rotator::AccountRotator>,
) -> bool {
    if provider == "anthropic" {
        return !get_api_key(home_dir).await.is_empty();
    }
    resolve_provider_key(provider, rotator).await.is_ok()
}

/// Cross-provider Direct-API fallback chain (G1). Orders `preferred` + the
/// configured `fallbacks`, then tries each — Anthropic via the legacy handler,
/// others via `run_llm_provider` — advancing on failover and short-circuiting
/// on terminal errors.
#[allow(clippy::too_many_arguments)]
async fn try_direct_api_chain(
    home_dir: &Path,
    agent_dir: &Path,
    agent_id: &str,
    prompt: &str,
    preferred_model: &str,
    fallbacks: &[String],
    system_prompt: &str,
    dynamic_system_suffix: Option<&str>,
    request_type: crate::cost_telemetry::RequestType,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, String> {
    crate::on_behalf_of::access::check_final_main_spawn(home_dir, Some(agent_dir), None).await?;
    let policy = crate::product_policy::load(home_dir)?;
    crate::product_policy::require_model(policy, preferred_model)?;
    crate::model_tier::require(home_dir, Some(agent_id), preferred_model, crate::model_tier::TierSite::DirectApi)
        .and_then(|permit| permit.revalidate()).map_err(crate::model_tier::TierRefusal::into_error)?;
    // Rotator is best-effort: if it can't be built we still resolve keys via env.
    let rotator = get_rotator(home_dir).await.ok();

    // Which providers among the candidates have a resolvable key? Computed async
    // once, then candidate ordering is a pure sync filter.
    let mut providers_with_keys = std::collections::HashSet::new();
    for raw in std::iter::once(preferred_model).chain(fallbacks.iter().map(String::as_str)) {
        let (provider, _bare) = provider_and_bare(raw.trim());
        if providers_with_keys.contains(&provider) {
            continue;
        }
        if policy.require_provider(&provider).is_ok()
            && candidate_provider_has_key(&provider, home_dir, rotator.as_deref()).await
        {
            providers_with_keys.insert(provider);
        }
    }

    let mut candidates = order_direct_api_candidates(preferred_model, fallbacks, |p| {
        providers_with_keys.contains(p)
    });
    candidates = crate::model_tier::filter_candidates(home_dir, agent_id, candidates)
        .map_err(crate::model_tier::TierRefusal::into_error)?;
    if candidates.is_empty() {
        // Fail-safe: nothing resolvable — fall back to the single-shot legacy
        // attempt on the preferred model so its own "no key" error surfaces.
        return try_direct_api(
            home_dir,
            agent_dir,
            agent_id,
            prompt,
            preferred_model,
            system_prompt,
            dynamic_system_suffix,
            request_type,
            rotator.as_deref(),
            capabilities,
        )
        .await;
    }

    let rotator_ref = rotator.as_deref();
    drive_direct_api_chain(&candidates, |model| async move {
        let tier_permit = crate::model_tier::require(home_dir, Some(agent_id), &model, crate::model_tier::TierSite::DirectApi)
            .map_err(|error| ChainError { message: error.into_error(), failover: false })?;
        tier_permit.scope(async {

        if let Err(refusal) = crate::budget::gate_before_spawn(home_dir, Some(agent_dir), agent_id, "direct_api_chain").await {
            return Err(ChainError { message: refusal.legacy_message(), failover: false });
        }
        let (provider, bare) = provider_and_bare(&model);
        if let Err(message) = crate::product_policy::require_provider(home_dir, &provider) {
            return Err(ChainError {
                message,
                failover: false,
            });
        }
        if provider == "anthropic" {
            match try_direct_api(
                home_dir,
                agent_dir,
                agent_id,
                prompt,
                &bare,
                system_prompt,
                dynamic_system_suffix,
                request_type,
                rotator_ref,
                capabilities,
            )
            .await
            {
                Ok(t) => Ok(t),
                Err(e) => {
                    let failover = is_chain_failover(&e);
                    Err(ChainError {
                        message: e,
                        failover,
                    })
                }
            }
        } else {
            run_llm_provider(
                home_dir,
                agent_id,
                prompt,
                &bare,
                system_prompt,
                dynamic_system_suffix,
                request_type,
                &provider,
                rotator_ref,
                capabilities,
            )
            .await
        }
        }).await
    })
    .await
}

/// Cached inference_mode — avoids reading config.toml on every call (P1-3).
static INFERENCE_MODE_CACHE: std::sync::OnceLock<
    tokio::sync::RwLock<Option<(std::time::Instant, String)>>,
> = std::sync::OnceLock::new();

pub(crate) async fn get_inference_mode(home_dir: &Path) -> String {
    let cache = INFERENCE_MODE_CACHE.get_or_init(|| tokio::sync::RwLock::new(None));
    let ttl = std::time::Duration::from_secs(300); // 5 min

    {
        let guard = cache.read().await;
        if let Some((created, mode)) = guard.as_ref() {
            if created.elapsed() < ttl {
                return mode.clone();
            }
        }
    }

    let config_path = home_dir.join("config.toml");
    let content = tokio::fs::read_to_string(&config_path)
        .await
        .unwrap_or_default();
    let table: toml::Table = content.parse().unwrap_or_default();
    let mode = table
        .get("general")
        .and_then(|g| g.get("inference_mode"))
        .and_then(|v| v.as_str())
        .unwrap_or("hybrid")
        .to_string();

    *cache.write().await = Some((std::time::Instant::now(), mode.clone()));
    mode
}

/// Cached AccountRotator — avoids rebuilding (and re-running `claude auth
/// status` for OAuth accounts) on every call (BE-H4).
///
/// Credentials doctrine P2 (WP-8A): invalidate-on-write is now the *primary*
/// mechanism, not a timer. Every write path this process knows about
/// (`accounts.add` / `accounts.update` / `accounts.update_budget`) calls
/// [`invalidate_rotator_cache`] directly, so those edits are visible on the
/// very next call instead of after up to five minutes — this is what the
/// doctrine's §2.4 "callers must not cache a resolved value on their own
/// schedule" is asking for, and what closes the design doc's §4.2 "rotator
/// 5-minute TTL" incident class.
///
/// The `Instant` this cache still carries is deliberately **not** the same
/// TTL that used to gate every read — it is a long backstop (see
/// [`ROTATOR_CACHE_BACKSTOP_TTL`]) for the one write path invalidate-on-write
/// structurally cannot reach: `duduclaw auth device` (and any other CLI
/// subcommand that edits `config.toml [[accounts]]`) runs as its own
/// process and has no way to call a `static` living in a *different*
/// process's memory. Before this change, the flat 5-minute TTL was
/// (accidentally) also this path's only safety net; a bare "cache forever
/// until an in-process write invalidates it" would have silently regressed
/// that case from "up to 5 minutes stale" to "stale until the gateway is
/// restarted". The backstop keeps the eventual-consistency property for
/// out-of-band writes while every write this process CAN see stays instant.
/// Credential fingerprints catch external account edits without treating
/// ordinary config writes or TTL refreshes as credential changes.
struct CachedRotator {
    created: std::time::Instant,
    home: PathBuf,
    credential_fingerprint: [u8; 32],
    config_fingerprint: [u8; 32],
    rotator: std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>,
}

static ROTATOR_CACHE: std::sync::OnceLock<tokio::sync::RwLock<Option<CachedRotator>>>
    = std::sync::OnceLock::new();

/// Backstop-only TTL for [`ROTATOR_CACHE`] — long enough that it is never the
/// mechanism a same-process credential edit relies on (those go through
/// [`invalidate_rotator_cache`] and take effect immediately), short enough
/// that an out-of-band `config.toml` edit (a separate `duduclaw` CLI
/// invocation, or a hand edit) is still picked up within a bounded window
/// rather than requiring a gateway restart.
const ROTATOR_CACHE_BACKSTOP_TTL: std::time::Duration = std::time::Duration::from_secs(1800);

/// Mutex protecting rotator rebuild — prevents concurrent `claude auth status` subprocesses.
static ROTATOR_INIT_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

/// Cached InferenceEngine — singleton for local LLM inference.
static INFERENCE_ENGINE: std::sync::OnceLock<
    tokio::sync::RwLock<Option<std::sync::Arc<duduclaw_inference::InferenceEngine>>>,
> = std::sync::OnceLock::new();

/// Mutex protecting the one-time initialization of the inference engine.
/// Prevents concurrent tasks from each loading a full GGUF model (OOM risk).
static INFERENCE_INIT_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();

/// Process-lifetime negative cache — set to `true` once
/// `InferenceEngine::init` failed, or initialised with no available
/// backend. Instead of retrying on every channel/dispatch call (and
/// re-emitting the same "Backend unavailable" WARN, flooding the log) the
/// next attempt is deferred until this epoch-seconds instant. Until
/// 2026-09-06 this was a permanent `AtomicBool`: an appliance whose first
/// goal task ran before any local model was served marked local inference
/// dead for the rest of the process, and downloading + serving a model
/// through `inference.local.serve` changed nothing until a gateway
/// restart. Now the probe re-runs after [`INFERENCE_RETRY_SECS`], and
/// [`reset_inference_engine`] clears it immediately when the local model
/// service is (re)started or stopped from the dashboard.
static INFERENCE_RETRY_AFTER_SECS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

/// How long a failed engine init suppresses further init attempts.
const INFERENCE_RETRY_SECS: i64 = 60;

fn inference_unavailable_now() -> bool {
    inference_retry_window_open(
        chrono::Utc::now().timestamp(),
        INFERENCE_RETRY_AFTER_SECS.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Pure: `true` while `now` is before the deferred retry instant.
pub(crate) fn inference_retry_window_open(now_secs: i64, retry_after_secs: i64) -> bool {
    now_secs < retry_after_secs
}

fn mark_inference_unavailable() {
    INFERENCE_RETRY_AFTER_SECS.store(
        chrono::Utc::now().timestamp() + INFERENCE_RETRY_SECS,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Forget the cached engine and any deferred-retry window, so the next
/// `get_inference_engine` re-reads `inference.toml` and re-probes the
/// backend. Called by `inference.local.serve` / `inference.local.stop`
/// once the local model service has been (re)started or stopped — the
/// moment "is a local backend reachable" can change without a gateway
/// restart.
pub(crate) async fn reset_inference_engine() {
    INFERENCE_RETRY_AFTER_SECS.store(0, std::sync::atomic::Ordering::Relaxed);
    if let Some(cache) = INFERENCE_ENGINE.get() {
        let mut guard = cache.write().await;
        if guard.take().is_some() {
            info!("inference engine cache cleared — will re-probe the local backend on next use");
        }
    }
}

/// Await every in-flight `ucci_shadow_strong` observation on the cached
/// engine, if one was ever built.
///
/// W3-4 detached the UCCI LocalStrong shadow generation so it stops blocking
/// the fast reply, which means a shadow can still be running when the process
/// is asked to exit — and its calibration row would simply be lost. The
/// gateway's graceful-shutdown sequence calls this (bounded, warn-only on
/// timeout) between the prediction-engine flush and the worker-supervisor
/// teardown.
///
/// Reads the singleton rather than taking an engine argument because the
/// shutdown path has no engine handle of its own; `INFERENCE_ENGINE` is the
/// one place a gateway-owned [`duduclaw_inference::InferenceEngine`] lives
/// (`autopilot_screen` and `local_llm` both borrow from it). An engine that
/// was never initialised, or one built with `ucci_shadow_strong` off, has no
/// tasks to await and this costs nothing.
pub(crate) async fn flush_inference_shadow_observations() {
    // Clone the Arc out before awaiting so the cache lock is not held across
    // the (potentially seconds-long) shadow generations.
    let engine = match INFERENCE_ENGINE.get() {
        Some(cache) => cache.read().await.clone(),
        None => None,
    };
    if let Some(engine) = engine {
        engine.flush_shadow_observations().await;
    }
}

/// Get or create the inference engine singleton.
///
/// `pub(crate)`: also the entry point for `autopilot_screen::InferenceScreener`
/// (resident sensing WP3), which must share THIS singleton rather than build a
/// second engine — two engines would mean two GGUF loads and the OOM risk the
/// init mutex below exists to prevent. Nothing here reaches a cloud API; the
/// confidence router's cloud tier lives in `try_local_inference`, not in the
/// engine itself.
pub(crate) async fn get_inference_engine(
    home_dir: &std::path::Path,
) -> Option<std::sync::Arc<duduclaw_inference::InferenceEngine>> {
    // Negative-cache fast path: a previous init attempt already failed
    // in a way that won't recover without a gateway restart. Skip silently.
    if inference_unavailable_now() {
        return None;
    }

    let cache = INFERENCE_ENGINE.get_or_init(|| tokio::sync::RwLock::new(None));

    // Fast path: engine already initialized
    {
        let guard = cache.read().await;
        if let Some(engine) = guard.as_ref() {
            return Some(engine.clone());
        }
    }

    // Slow path: serialize initialization to prevent concurrent model loading
    let init_lock = INFERENCE_INIT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _init_guard = init_lock.lock().await;

    // Double-check after acquiring lock (another task may have initialized
    // or marked the engine permanently unavailable).
    if inference_unavailable_now() {
        return None;
    }
    {
        let guard = cache.read().await;
        if let Some(engine) = guard.as_ref() {
            return Some(engine.clone());
        }
    }

    // Initialize engine
    let engine = duduclaw_inference::InferenceEngine::new(home_dir).await;
    if let Err(e) = engine.init().await {
        // One-shot WARN: record the failure, latch the negative cache, and
        // fall through to SDK for the rest of this process's lifetime.
        warn!(
            error = %e,
            "Failed to initialize inference engine — local offload paused, will re-probe (build with --features metal/cuda/vulkan to enable llama.cpp, or configure [openai_compat] in inference.toml for a remote backend)"
        );
        mark_inference_unavailable();
        return None;
    }
    if !engine.is_available().await {
        warn!(
            retry_secs = INFERENCE_RETRY_SECS,
            "Inference engine initialized but reports no available backend — local offload paused, will re-probe"
        );
        mark_inference_unavailable();
        return None;
    }
    let arc = std::sync::Arc::new(engine);
    *cache.write().await = Some(arc.clone());
    Some(arc)
}

/// Call local inference engine instead of Claude CLI.
///
/// If the confidence router is enabled, it may decide to escalate to Cloud API
/// (returns `Err` with a special marker so the caller knows to try Cloud).
///
/// Public wrapper for channel_reply fallback chain. `agent_id` + `capabilities`
/// enable the MCP tool loop against tools-capable local backends (OpenAI-compat
/// endpoints with `[router] local_tools` enabled) — pass `None` to force the
/// legacy bare completion.
pub async fn try_local_inference(
    home_dir: &std::path::Path,
    prompt: &str,
    system_prompt: &str,
    model_id: Option<&str>,
    agent_id: Option<&str>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, String> {
    call_local_inference(
        home_dir,
        prompt,
        system_prompt,
        model_id,
        agent_id,
        capabilities,
    )
    .await
}

/// Error returned when a local model's answer was nothing but a leading
/// `<think>` block.
pub(crate) const LOCAL_THINK_ONLY_ERR: &str =
    "local model returned only a <think> block and no answer";

/// Local reasoning models inline their thinking as a leading
/// `<think>…</think>` block; it must not reach the user. A reply that was
/// nothing but thinking is an error, so every caller takes its existing
/// failure path (fallback to the CLI, or the local-only error message).
pub(crate) fn finish_local_reply(reply: String) -> Result<String, String> {
    let answer = duduclaw_core::think_tags::strip_reasoning_prefix(&reply);
    if answer.trim().is_empty() && !reply.trim().is_empty() {
        return Err(LOCAL_THINK_ONLY_ERR.to_string());
    }
    Ok(answer)
}

/// Every local-inference entry point (`inference_mode = "local"`, per-agent
/// `prefer_local` / router offload, the channel-reply local-first path)
/// goes through here, so the `<think>` rule applies to all of them.
async fn call_local_inference(
    home_dir: &std::path::Path,
    prompt: &str,
    system_prompt: &str,
    model_id: Option<&str>,
    agent_id: Option<&str>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, String> {
    let raw = crate::on_behalf_of::context::scope(
        home_dir,
        agent_id.unwrap_or(""),
        call_local_inference_raw(
            home_dir,
            prompt,
            system_prompt,
            model_id,
            agent_id,
            capabilities,
        ),
    )
    .await?;
    finish_local_reply(raw)
}

async fn call_local_inference_raw(
    home_dir: &std::path::Path,
    prompt: &str,
    system_prompt: &str,
    model_id: Option<&str>,
    agent_id: Option<&str>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
) -> Result<String, String> {
    let final_dir = agent_id.map(|id| home_dir.join("agents").join(id));
    crate::on_behalf_of::access::check_final_main_spawn(home_dir, final_dir.as_deref(), None).await?;
    // Provider transports admit each request, including local tool-loop rounds.
    crate::autonomous_runtime::check_current().await?;
    let engine = get_inference_engine(home_dir)
        .await
        .ok_or_else(|| "Local inference engine not available".to_string())?;

    // Local router hops all use the actual local engine (the policy's lowest
    // tier), but must retain the employee's authority through every request.
    let local_model = match model_id {
        Some(model) => model.to_owned(),
        None => engine.compat_endpoint().await.map(|endpoint| endpoint.model)
            .or_else(|| engine.config().default_model.clone()).unwrap_or_default(),
    };
    let permit = crate::model_tier::require(home_dir, agent_id, &format!("local:{local_model}"),
        crate::model_tier::TierSite::Primary).map_err(crate::model_tier::TierRefusal::into_error)?;
    permit.revalidate().map_err(crate::model_tier::TierRefusal::into_error)?;
    permit.scope(async {
    let result = async {
    // ── WP-D: never fabricate a model ─────────────────────────────
    // On the appliance the local endpoint is configured by default (the
    // image ships llama.cpp's server), so `enabled = true` says nothing
    // about whether anyone has actually downloaded weights yet. Without
    // this check a fresh device answers every local call with a connection
    // error against 127.0.0.1:8080 — technically true, useless to read, and
    // indistinguishable from a crashed server. Refuse up front with the
    // real reason instead, and only in the one case where the request is
    // *guaranteed* to fail: appliance defaults in play AND no GGUF on disk.
    // An operator-configured endpoint is never second-guessed.
    // (The directory scan is inside the branch, so a non-appliance host
    // never pays for it on the hot path.)
    if duduclaw_inference::appliance::appliance_defaults_active() {
        let has_gguf =
            duduclaw_inference::appliance::models_dir_has_gguf(&engine.config().models_path())
                .await;
        if duduclaw_inference::appliance::no_local_model(true, has_gguf) {
            return Err(format!(
                "{}: no local model installed — download one from the dashboard's local models page first",
                duduclaw_inference::appliance::NO_LOCAL_MODEL_MARKER
            ));
        }
    }

    // ── MCP tool loop (G2-local) ──────────────────────────────────
    // When the active backend is an OpenAI-compatible HTTP endpoint and
    // `[router] local_tools` allows it, drive the tool loop through the
    // LocalChatProvider adapter so local replies gain the MCP tool surface.
    // The ex-ante router check runs FIRST so complex queries still escalate
    // to the SDK/cloud exactly as the bare path below would; any tool-loop
    // failure falls through to the bare completion (fail-safe — the reply
    // path never breaks because of tools).
    if let Some(aid) = agent_id.filter(|a| !a.trim().is_empty()) {
        let router_escalates = engine.router_enabled()
            && engine.route(system_prompt, prompt).tier
                == duduclaw_inference::router::RoutingTier::CloudApi;
        if !router_escalates {
            if let Some(text) = crate::local_llm::try_local_tool_loop(
                home_dir,
                &engine,
                prompt,
                system_prompt,
                model_id,
                aid,
                capabilities,
            )
            .await
            {
                return Ok(text);
            }
        }
    }

    let request = duduclaw_inference::InferenceRequest {
        system_prompt: system_prompt.to_string(),
        user_prompt: prompt.to_string(),
        params: engine.config().generation.clone(),
        model_id: model_id.map(|s| s.to_string()),
    };

    let authority_home = home_dir.to_path_buf();
    let authority_agent = agent_id.map(str::to_owned);
    let check_model = move |selected: &str| {
        let permit = crate::model_tier::require(
            &authority_home,
            authority_agent.as_deref(),
            &format!("local:{selected}"),
            crate::model_tier::TierSite::Primary,
        ).map_err(crate::model_tier::TierRefusal::into_error)?;
        permit.revalidate().map_err(crate::model_tier::TierRefusal::into_error)
    };
    let local_error = |error: duduclaw_inference::InferenceError| {
        if let duduclaw_inference::InferenceError::Other(reason) = &error
            && crate::entry_gate::background_refusal_code(reason).is_some()
        {
            return reason.clone();
        }
        format!("Local inference error: {error}")
    };

    duduclaw_inference::openai_compat::scope_model_selection_check(check_model, async {
    // Use router if enabled — may escalate to Cloud API
    if engine.router_enabled() {
        match engine.route_and_generate(&request).await {
            Ok(Some(response)) => {
                info!(
                    model = %response.model_id,
                    tokens = response.tokens_generated,
                    tps = format!("{:.1}", response.tokens_per_second),
                    ms = response.generation_time_ms,
                    "Local inference completed (routed)"
                );
                return Ok(response.text);
            }
            Ok(None) => {
                // Router decided Cloud API is needed
                return Err("ROUTER_ESCALATE_TO_CLOUD".to_string());
            }
            Err(e) => {
                warn!(error = %e, "Routed local inference failed");
                return Err(local_error(e));
            }
        }
    }

    // No router — direct generation
    let response = engine.generate(&request).await.map_err(local_error)?;

    info!(
        model = %response.model_id,
        tokens = response.tokens_generated,
        tps = format!("{:.1}", response.tokens_per_second),
        ms = response.generation_time_ms,
        "Local inference completed"
    );

    Ok(response.text)
    }).await
    }.await;
    // Provider adapters may wrap transport errors; retain a typed refusal so
    // a revoked local call cannot escape into the cloud fallback path.
    duduclaw_core::model_handoff::revalidate()?;
    result
    }).await
}

/// Get or create a cached AccountRotator — valid until a credential write
/// invalidates it (see [`invalidate_rotator_cache`]) or the long backstop TTL
/// elapses, whichever comes first.
/// Public accessor for the cached rotator — used by handlers.rs too.
pub async fn get_rotator_cached(
    home_dir: &Path,
) -> Result<std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>, String> {
    get_rotator(home_dir).await
}

/// Drop the cached `AccountRotator` so the next `get_rotator_cached` rebuilds
/// from the current `config.toml`.
///
/// Credentials doctrine P2: this is the primary invalidation path — every
/// write path *this process* can see (`accounts.add` / `accounts.update` /
/// `accounts.update_budget`) MUST call this so the edit is visible on the
/// very next call, not up to [`ROTATOR_CACHE_BACKSTOP_TTL`] later.
pub async fn invalidate_rotator_cache() {
    if let Some(cache) = ROTATOR_CACHE.get() {
        cache.write().await.take();
    }
}

#[cfg(test)]
tokio::task_local! {
    static TEST_WORK_ROTATOR: Arc<duduclaw_agent::account_rotator::AccountRotator>;
    static TEST_WORK_ERROR: (String, Arc<std::sync::atomic::AtomicUsize>);
}

async fn get_rotator(
    home_dir: &Path,
) -> Result<std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>, String> {
    #[cfg(test)]
    if let Ok(rotator) = TEST_WORK_ROTATOR.try_with(Arc::clone) { return Ok(rotator); }
    let cache = ROTATOR_CACHE.get_or_init(|| tokio::sync::RwLock::new(None));
    get_rotator_from_cache(home_dir, cache).await
}

async fn get_rotator_from_cache(
    home_dir: &Path,
    cache: &tokio::sync::RwLock<Option<CachedRotator>>,
) -> Result<Arc<duduclaw_agent::account_rotator::AccountRotator>, String> {
    // Boot creates config.toml; a missing runtime policy must fail closed,
    // including on an empty cache after a gateway restart.
    let config_home = home_dir.to_owned();
    let config_bytes = tokio::task::spawn_blocking(move ||
        crate::credential_fingerprint::account_config_bytes(&config_home)).await
        .map_err(|_| "account configuration unavailable".to_owned())?
        .map_err(|_| "account configuration unavailable".to_owned())?;
    let config_content = std::str::from_utf8(&config_bytes)
        .map_err(|_| "invalid account configuration".to_owned())?;
    let config_table: toml::Table = config_content.parse()
        .map_err(|_| "invalid account configuration".to_owned())?;
    static REJECTED_TIMEZONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if let Err(error) = duduclaw_agent::account_rotator::configured_timezone(&config_table) {
        if !REJECTED_TIMEZONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::error!(%error, "Account timezone rejected; keeping previous configuration");
        }
        if let Some(cached) = cache.read().await.as_ref().filter(|cached| cached.home == home_dir) {
            return Ok(cached.rotator.clone());
        }
        return Err(error);
    }
    REJECTED_TIMEZONE.store(false, std::sync::atomic::Ordering::Relaxed);
    // Ordinary configuration edits still refresh selection strategy/budgets,
    // but only the separate credential digest releases persisted backoff.
    use sha2::Digest;
    let config_fingerprint: [u8; 32] = sha2::Sha256::digest(config_content.as_bytes()).into();
    let fingerprint_home = home_dir.to_owned();
    let credential_fingerprint = tokio::task::spawn_blocking(move ||
        crate::credential_fingerprint::credential_source_fingerprint(&fingerprint_home))
        .await.map_err(|_| "credential fingerprint unavailable".to_owned())?
        .map_err(str::to_owned)?;

    let external_secrets = crate::credential_fingerprint::has_secret_references(&config_table);

    // Fast path: valid until invalidated, or until the backstop TTL elapses
    // (out-of-band `config.toml` edits this process has no invalidate hook
    // for — see the static's doc comment).
    {
        let guard = cache.read().await;
        if let Some(cached) = guard.as_ref()
            && !external_secrets
            && cached.home == home_dir && cached.credential_fingerprint == credential_fingerprint
            && cached.config_fingerprint == config_fingerprint
            && cached.created.elapsed() < ROTATOR_CACHE_BACKSTOP_TTL
        {
            return Ok(cached.rotator.clone());
        }
    }

    // Serialize rebuild to prevent concurrent `claude auth status` subprocesses
    // (single-flight — the doctrine's mitigation for invalidate-triggered
    // thundering herds, design §7 R3).
    let init_lock = ROTATOR_INIT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _init_guard = init_lock.lock().await;

    // Double-check after acquiring lock (another task may have rebuilt)
    {
        let guard = cache.read().await;
        if let Some(cached) = guard.as_ref()
            && !external_secrets
            && cached.home == home_dir && cached.credential_fingerprint == credential_fingerprint
            && cached.config_fingerprint == config_fingerprint
            && cached.created.elapsed() < ROTATOR_CACHE_BACKSTOP_TTL
        {
            return Ok(cached.rotator.clone());
        }
    }

    // Rebuild
    let rotator = duduclaw_agent::account_rotator::create_from_config(&config_table);
    rotator.load_from_config_table(home_dir, &config_table).await?;
    crate::cost_telemetry::seed_account_spend(&rotator, home_dir).await;
    let resolved = rotator.credential_fingerprint().ok_or("credential material unavailable")?;
    // Policy comes from the validated snapshot above, never a second config read.
    // Credential files are still resolved during loading; do not publish under
    // a stale fingerprint if a config or credential write raced loading.
    let config_home = home_dir.to_owned();
    let loaded_config = tokio::task::spawn_blocking(move ||
        crate::credential_fingerprint::account_config_bytes(&config_home)).await
        .map_err(|_| "account configuration unavailable".to_owned())?
        .map_err(|_| "account configuration unavailable".to_owned())?;
    let loaded_config_fingerprint: [u8; 32] = sha2::Sha256::digest(&loaded_config).into();
    let fingerprint_home = home_dir.to_owned();
    let loaded_credentials = tokio::task::spawn_blocking(move ||
        crate::credential_fingerprint::credential_source_fingerprint(&fingerprint_home))
        .await.map_err(|_| "credential fingerprint unavailable".to_owned())?
        .map_err(str::to_owned)?;
    if loaded_config_fingerprint != config_fingerprint || loaded_credentials != credential_fingerprint {
        return Err("account configuration changed during loading".into());
    }
    // Unchanged external secrets must not reset cooldowns or account health.
    {
        let guard = cache.read().await;
        if let Some(cached) = guard.as_ref()
            && cached.home == home_dir && cached.config_fingerprint == config_fingerprint
            && cached.credential_fingerprint == credential_fingerprint
            && cached.rotator.credential_fingerprint() == Some(resolved)
            && cached.created.elapsed() < ROTATOR_CACHE_BACKSTOP_TTL
        {
            return Ok(cached.rotator.clone());
        }
    }
    let arc = std::sync::Arc::new(rotator);
    *cache.write().await = Some(CachedRotator {
        created: std::time::Instant::now(), home: home_dir.to_owned(), credential_fingerprint, config_fingerprint, rotator: arc.clone(),
    });
    Ok(arc)
}

/// Spawn a background task that periodically probes unhealthy accounts and
/// restores them when they recover. This ensures that rate-limited or
/// temporarily failed accounts are automatically brought back online
/// according to their priority, without waiting for the next user request.
///
/// Runs every `interval_secs` (default: 60 seconds from config.toml
/// `[rotation].health_check_interval_seconds`).
pub fn spawn_health_probe(home_dir: PathBuf, interval_secs: u64) {
    let interval = std::time::Duration::from_secs(interval_secs.max(10));
    tokio::spawn(async move {
        // Wait a bit before first probe — let the system fully boot
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;

        loop {
            tokio::time::sleep(interval).await;

            let rotator = match get_rotator(&home_dir).await {
                Ok(r) => r,
                Err(_) => continue,
            };

            let restored = rotator.probe_and_restore().await;
            if restored > 0 {
                info!(restored, "Health probe restored accounts");
            }
        }
    });
}

/// Call Claude CLI with account rotation — tries next account on failure.
///
/// Records token usage telemetry when available.
#[allow(clippy::too_many_arguments)] // one extra pass-through param (account_pool)
async fn call_with_rotation(
    home_dir: &Path,
    agent_id: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    request_type: crate::cost_telemetry::RequestType,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
    work_dir: Option<&Path>,
    bare_mode: bool,
    // The dispatched agent's `agent.toml [model] account_pool`. Narrows the
    // rotator candidate set (fail-open); empty ⇒ rotation unchanged.
    account_pool: &[String],
    // P1/WP-3: per-call reasoning effort for this dispatch/cron/heartbeat turn.
    effort: Option<duduclaw_core::effort::Effort>,
    // Team-as-Agent: the identity half of the spawn when it is not the cwd.
    // `SpawnIdentity::default()` ⇒ byte-identical to before this existed.
    identity: SpawnIdentity<'_>,
) -> Result<String, String> {
    // HIGH-A defence-in-depth: a `moa:` virtual model can never be served by
    // a CLI spawn. Reject BEFORE the rotator is even constructed so a
    // misconfigured agent cannot degrade the shared account pool's health
    // (`on_error` per account) over its own config error.
    if let Some(msg) = crate::channel_reply::reject_moa_on_cli_path(model) {
        return Err(msg);
    }
    // P1/WP-3: explicit effort wins, else the dispatched agent's own
    // `agent.toml [model] effort` (`work_dir` is the agent directory).
    let effort = effort.or_else(|| {
        crate::runtime_dispatch::chat_effort_for(identity.config_dir.or(work_dir), duduclaw_core::types::RuntimeType::Claude)
    });

    // Pre-flight: check 200K price cliff
    if let Some(estimated) = crate::cost_telemetry::check_price_cliff(system_prompt, prompt) {
        warn!(
            agent_id,
            estimated_tokens = estimated,
            "WARNING: Estimated input tokens near 200K price cliff — pricing will double"
        );
    }

    let budget_dir = identity.config_dir.or(work_dir).map(Path::to_path_buf).unwrap_or_else(||
        crate::budget::agent_dir_for_id(home_dir, agent_id));
    // The budget gate retains the growing AgentTomlSections across its anomaly
    // scan await. Keep that configuration out of the rotation future frame.
    Box::pin(crate::budget::gate_before_spawn(home_dir, Some(&budget_dir), agent_id, "claude_rotation"))
        .await.map_err(|e| e.legacy_message())?;
    let rotator = get_rotator(home_dir).await
        .map_err(|_| crate::credential_fingerprint::ACCOUNT_CONFIG_UNAVAILABLE.to_owned())?;

    // Fresh-install passthrough: no accounts configured → fall back to ambient
    // env (user's default `claude auth login` session). Matches the same guard
    // in `call_claude_cli_rotated` so both paths behave identically.
    if rotator.count().await == 0 {
        if !rotator.allows_host_credentials() {
            return Err("no_usable_account: host credential fallback is disabled".into());
        }
        if bare_mode {
            // `--bare` strips ambient OAuth, so a fresh install with no
            // rotator accounts and bare_mode opted-in can't possibly work.
            // Fail loud here rather than producing a "Not logged in"
            // error from the subprocess.
            return Err(format!(
                "agent {agent_id} has `[prompt] cli_bare_mode = true` but no \
                 accounts are configured in the rotator. Add an API-key \
                 account or remove the bare_mode flag."
            ));
        }
        info!(agent_id, "No rotator accounts — using ambient env fallback");
        let empty: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let resp = call_claude_with_env(
            prompt,
            model,
            system_prompt,
            &empty,
            capabilities,
            work_dir,
            effort,
            identity,
        )
        .await?;

        if let Some(ref usage) = resp.usage {
            crate::runtime::record_role_usage(crate::role_turns::RoleTurnUsage {
                usage_input_tokens: Some(usage.total_input()),
                usage_output_tokens: Some(usage.output_tokens),
                usage_cache_read_tokens: Some(usage.cache_read_tokens),
                usage_legs: None,
            });
            if let Some(telemetry) = crate::cost_telemetry::get_telemetry() {
                if let Ok(a) = crate::runtime::ROLE_COST_ATTRIBUTION.try_with(Clone::clone) {
                    telemetry
                        .record_team_role(
                            agent_id,
                            request_type,
                            a.role,
                            &a.episode_id,
                            model,
                            usage,
                        )
                        .await;
                } else {
                    telemetry.record(agent_id, request_type, model, usage).await;
                }
            }
        }
        // Truthful attribution (Team-as-Agent live round 3 E2): the Claude CLI
        // answered, on `model`. No-op outside a `RUNTIME_OUTCOME` scope.
        crate::runtime::record_runtime_outcome(duduclaw_core::types::RuntimeType::Claude, model);
        return Ok(resp.text);
    }

    let max_attempts = rotator.count().await.max(1);
    let mut last_error = String::new();
    // One attempt per account: without this, Priority re-picked the same
    // refusing account on every attempt (2026-10-22 incident).
    let mut tried: Vec<String> = Vec::new();
    let mut attempted = false;

    for attempt in 0..max_attempts {
        let budget_dir = identity.config_dir.or(work_dir).map(Path::to_path_buf).unwrap_or_else(||
            crate::budget::agent_dir_for_id(home_dir, agent_id));
        Box::pin(crate::budget::gate_before_spawn(home_dir, Some(&budget_dir), agent_id, "claude_rotation_attempt"))
            .await.map_err(|e| e.legacy_message())?;
        let selected = match rotator
            .select_with_pool_excluding(account_pool, &tried)
            .await
        {
            Some(s) => s,
            None => break,
        };
        tried.push(selected.id.clone());

        // #15 (2026-05-12): bare_mode requires ANTHROPIC_API_KEY auth.
        // OAuth accounts can't supply that, so skip them with a hint
        // rather than waste a subprocess on a guaranteed "Not logged in"
        // failure. Falls through to the next account.
        if bare_mode && selected.auth_method == duduclaw_agent::account_rotator::AuthMethod::OAuth {
            warn!(
                account = %duduclaw_agent::account_rotator::account_log_id(&selected.id),
                "skipping OAuth account — agent requested cli_bare_mode \
                 which requires ANTHROPIC_API_KEY auth"
            );
            continue;
        }

        info!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), method = ?selected.auth_method, attempt, bare_mode, "Trying account");

        // Skipped OAuth accounts did not produce an answer attempt.
        if attempted {
            crate::thinking::answer_stream::attempt_started("account");
        }
        attempted = true;
        let bare_scope = BARE_MODE.scope(
            bare_mode,
            call_claude_with_env(
                prompt,
                model,
                system_prompt,
                &selected.env_vars,
                capabilities,
                work_dir,
                effort,
                identity,
            ),
        );
        let account = crate::cost_telemetry::AccountAttribution::managed(&selected.id, &selected.provider, &selected.auth_method, "claude");
        crate::cost_telemetry::set_usage_account(account.clone());
        match crate::cost_telemetry::with_usage_account(account.clone(), bare_scope).await {
            Ok(response) => {
                // Use telemetry-based cost if usage available, else rough estimate
                let cost = if let Some(ref usage) = response.usage {
                    if selected.auth_method == duduclaw_agent::account_rotator::AuthMethod::OAuth {
                        0
                    } else {
                        // Registry-aware (falls back to legacy Sonnet rates for
                        // unknown models) — same unit as monthly_budget_cents.
                        crate::cost_telemetry::cost_for(model, usage)
                    }
                } else if selected.auth_method == duduclaw_agent::account_rotator::AuthMethod::OAuth
                {
                    0
                } else {
                    ((prompt.len() + response.text.len()) / 1000).max(1) as u64
                };
                rotator.on_success(&selected.id, cost).await;
                // Truthful attribution (Team-as-Agent live round 3 E2).
                crate::runtime::record_runtime_outcome(
                    duduclaw_core::types::RuntimeType::Claude,
                    model,
                );

                // D7: an account answered ⇒ if a previous run had declared an
                // "all accounts failed authentication" outage, close it and
                // tell the operator once. Cheap in the healthy case (see
                // `auth_outage::record_recovery` — a process that never saw an
                // outage touches disk at most once per 60 s).
                crate::auth_outage::record_recovery(home_dir, outage_agent_id(agent_id)).await;

                // Record telemetry with the selected credential, including direct callers.
                crate::cost_telemetry::with_usage_account(account, async {
                    if let Some(ref usage) = response.usage {
                        crate::runtime::record_role_usage(crate::role_turns::RoleTurnUsage {
                            usage_input_tokens: Some(usage.total_input()),
                            usage_output_tokens: Some(usage.output_tokens),
                            usage_cache_read_tokens: Some(usage.cache_read_tokens),
                            usage_legs: None,
                        });
                        if let Some(telemetry) = crate::cost_telemetry::get_telemetry() {
                            if let Ok(a) = crate::runtime::ROLE_COST_ATTRIBUTION.try_with(Clone::clone)
                            {
                                telemetry
                                    .record_team_role(
                                        agent_id,
                                        request_type,
                                        a.role,
                                        &a.episode_id,
                                        model,
                                        usage,
                                    )
                                    .await;
                            } else {
                                telemetry.record(agent_id, request_type, model, usage).await;
                            }
                        }
                    }

                }).await;
                return Ok(response.text);
            }
            Err(e) => {
                if crate::credential_fingerprint::account_refusal_message(&e).is_some() { return Err(e); }
                if crate::work_outcome::is_work_result(&e) { return Err(e); }
                // Defensive: the `.mcp.json` spawn gate runs once before this
                // loop (`call_claude_for_agent_impl`), so its refusal never
                // reaches here today. Should a later change move it into the
                // per-account spawn, it still must not count against the
                // account or try the next one.
                if duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&e)
                    || is_admission_refusal(&e) {
                    return Err(e);
                }
                // An autonomy pause refusal is not the account's fault, and every
                // other account would be refused the same way.
                if crate::autonomous_runtime::was_denied() {
                    return Err(e);
                }
                last_error = e.clone();
                if is_billing_error(&e) {
                    // Billing/credit exhaustion: long cooldown (24h), mark unhealthy immediately
                    warn!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), "Account billing exhausted — 24h cooldown");
                    rotator.on_billing_exhausted(&selected.id).await;
                } else if is_rate_limit_error(&e) {
                    rotator.on_rate_limited(&selected.id).await;
                } else if let Some(kind) = crate::channel_reply::auth_failure_kind_for(&e) {
                    // D2 (2026-09-08 incident): a dead credential is not a
                    // transient fault. `on_error` needed three strikes and then
                    // released the account after 2 minutes, so a 403'd token
                    // burned one spawn per cron tick for 18 hours. Mark it
                    // auth-dead immediately with an exponential backoff.
                    rotator.on_auth_failed(&selected.id, kind).await;
                } else {
                    rotator.on_error(&selected.id).await;
                }
                warn!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), "Account failed, trying next");
            }
        }
    }

    // All rotated accounts failed.
    // Note: the AccountRotator already includes env-var and [api]-section keys
    // as accounts, so retrying with get_api_key() here would be redundant.
    //
    // D7 (2026-09-08 incident): when the last error is an authentication
    // or quota failure, this is not "a bad minute" — every scheduled job in the
    // install is dead until a human pastes a new token. Raise the alarm once
    // per outage. Non-fatal and non-blocking-by-design: `record_outage`
    // swallows its own errors, so the caller's error string is unchanged.
    let next_retry_at = rotator.next_retry_at("anthropic").await.map(|at| at.to_rfc3339());
    crate::auth_outage::record_dispatch_failure(home_dir, outage_agent_id(agent_id), &last_error, Some("claude"), next_retry_at.as_deref()).await;
    Err(format!("All accounts exhausted. Last error: {last_error}"))
}

/// Attribution for an auth-outage record. Dispatch/cron/heartbeat always
/// carry a real agent id; the handful of agent-less system callers (utility
/// prompts, dashboard widgets) get `"system"` so the outage row is never
/// keyed on an empty string.
fn outage_agent_id(agent_id: &str) -> &str {
    if agent_id.trim().is_empty() {
        "system"
    } else {
        agent_id
    }
}

/// Public API key getter for use by other modules (e.g., sandbox dispatcher).
pub async fn get_api_key_from_home(home_dir: &Path) -> String {
    get_api_key(home_dir).await
}

/// Get the API key from env var or config.toml.
async fn get_api_key(home_dir: &Path) -> String {
    // Environment variable takes precedence
    if let Ok(key) = std::env::var("ANTHROPIC_API_KEY") {
        if !key.is_empty() {
            return key;
        }
    }
    // Use shared encrypted config reader (tries _enc first, falls back to plaintext)
    crate::config_crypto::read_encrypted_config_field(home_dir, "api", "anthropic_api_key")
        .await
        .unwrap_or_default()
}

/// Response from a Claude CLI call, including optional token usage telemetry.
struct ClaudeResponse {
    text: String,
    usage: Option<crate::cost_telemetry::TokenUsage>,
}

/// WP-A4 (design commercial/docs/specs/design-task-forward-model-2026-08-06.md
/// §5.3/§9): pure per-event ingestion for the native-tool collector,
/// extracted out of `call_claude_streaming`'s stream loop so it can be
/// exercised with fixture stream-json lines without spawning a real `claude`
/// subprocess. Handles ONE already-parsed stream-json event
/// (`type: "assistant"` carrying `tool_use` blocks, `type: "user"` carrying
/// `tool_result` blocks); any other event type is a no-op. Pairing mirrors
/// `duduclaw-cli/src/eval/transcript.rs`'s tool_use/tool_result matching
/// (match by block `id` when present, else fall back to the most recently
/// opened call) — kept local rather than importing that CLI-crate module
/// (this gateway crate does not depend on duduclaw-cli).
pub(crate) fn ingest_stream_json_event_for_native_tools(
    event: &serde_json::Value,
    native_events: &mut Vec<crate::runtime::NativeToolEvent>,
    open_native_calls: &mut Vec<(String, usize)>,
) {
    match event.get("type").and_then(|t| t.as_str()) {
        Some("assistant") => {
            let Some(content) = event.pointer("/message/content").and_then(|c| c.as_array()) else {
                return;
            };
            for block in content {
                if block.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                    continue;
                }
                let name = block
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let id = block
                    .get("id")
                    .and_then(|i| i.as_str())
                    .map(String::from)
                    .unwrap_or_default();
                // R1: capture the call's own input (masked + capped) up
                // front — the block carries it right now, unlike the result
                // text which only arrives with the paired "user" event below.
                let input_text = block
                    .get("input")
                    .and_then(crate::runtime::native_event_input_text_from_value);
                let idx = native_events.len();
                open_native_calls.push((id, idx));
                // Provisional success — corrected by a paired `tool_result`
                // ("user" event, below), if one arrives.
                crate::thinking::note_dispatch_tool(&name);
                native_events.push(crate::runtime::NativeToolEvent {
                    tool_name: name,
                    success: true,
                    result_text: None,
                    input_text,
                });
            }
        }
        Some("user") => {
            let Some(content) = event.pointer("/message/content").and_then(|c| c.as_array()) else {
                return;
            };
            for block in content {
                if block.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                    continue;
                }
                let id = block
                    .get("tool_use_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let popped = if !id.is_empty() {
                    open_native_calls
                        .iter()
                        .rposition(|(oid, _)| oid == id)
                        .map(|pos| open_native_calls.remove(pos))
                } else {
                    open_native_calls.pop()
                }
                .or_else(|| open_native_calls.pop());
                if let Some((_, idx)) = popped {
                    if let Some(ev) = native_events.get_mut(idx) {
                        ev.success = !block
                            .get("is_error")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        // R1: the tool_result's `content` is either a bare
                        // string, or (Claude's actual tool_result shape) an
                        // array of content blocks — join every `text` block,
                        // same convention as `duduclaw-cli/src/eval/transcript.rs`.
                        if let Some(content_val) = block.get("content") {
                            ev.result_text = claude_tool_result_content_text(content_val)
                                .as_deref()
                                .and_then(crate::runtime::native_event_result_text);
                        }
                    }
                }
                // No outstanding call to match — ignore; never panics on a
                // reordered/malformed stream (same tolerance as
                // `eval/transcript.rs`).
            }
        }
        _ => {}
    }
}

/// Extract the plain-text form of a Claude `tool_result` block's `content`
/// field — either a bare string, or an array of content blocks (only
/// `{"type": "text", "text": ...}` blocks contribute; other block types,
/// e.g. images, are skipped rather than guessed at). Multiple text blocks
/// are newline-joined. `None` when there is nothing textual to extract
/// (never fabricated).
fn claude_tool_result_content_text(content: &serde_json::Value) -> Option<String> {
    match content {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        _ => None,
    }
}

/// Spawn a `claude` CLI process with streaming output and read the result.
///
/// Uses `--output-format stream-json --verbose`. Event silence and total runtime have independent bounded deadlines.
/// An optional `on_progress` callback receives `ProgressEvent`s for keepalive
/// and tool-use progress (used by channel reply; cron/dispatch pass `None`).
///
/// Extracts `TokenUsage` from the `result` event's `usage` field when available.
async fn call_claude_streaming(
    cmd: &mut tokio::process::Command,
    on_progress: Option<&crate::channel_reply::ProgressCallback>,
    protected_input: Option<(&Path, &str, &str, &str)>,
    hard_max_timeout_secs: u64,
    idle_timeout_secs: u64,
    max_turns: u64,
    mcp_observer: Option<(&Path, &str)>,
    binding: Option<duduclaw_core::run_credential::SpawnBinding>,
) -> Result<ClaudeResponse, String> {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let final_dir = protected_input.map(|(dir, _, _, _)| dir.to_path_buf())
        .or_else(|| mcp_observer.map(|(home, agent)| home.join("agents").join(agent)))
        .or_else(|| cmd.as_std().get_current_dir().map(Path::to_path_buf));
    let final_home = mcp_observer.map(|(home, _)| home.to_path_buf())
        .or_else(|| final_dir.as_deref().and_then(duduclaw_core::preset::agent_home_dir))
        .unwrap_or_else(duduclaw_core::platform::duduclaw_home);
    let tier_model = protected_input.map(|(_, _, _, model)| model.to_owned()).unwrap_or_else(|| {
        let args: Vec<_> = cmd.as_std().get_args().collect();
        args.windows(2).find(|pair| pair[0] == "--model")
            .and_then(|pair| pair[1].to_str()).unwrap_or("").to_owned()
    });
    let tier_agent = mcp_observer.map(|(_, agent)| agent)
        .or_else(|| final_dir.as_deref().and_then(|dir| dir.file_name()).and_then(|id| id.to_str()));
    let tier_permit = crate::model_tier::require(&final_home, tier_agent, &tier_model, crate::model_tier::TierSite::Primary)
        .map_err(crate::model_tier::TierRefusal::into_error)?;
    tier_permit.scope(async {
    if protected_input.is_some() {
        crate::on_behalf_of::access::check_final_main_spawn(
            &final_home, final_dir.as_deref(), Some(cmd),
        ).await?;
    }

    // This is the final signed config attached to this command. A protected
    // runtime does not receive this employee stdio config, so observes no names.
    let mcp_names = {
        let args: Vec<_> = cmd.as_std().get_args().collect();
        let config = args.windows(2).find(|pair| pair[0] == std::ffi::OsStr::new("--mcp-config"))
            .map(|pair| Path::new(pair[1]));
        crate::mcp_start::frozen_names(config)
    };

    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);

    #[cfg(target_os = "linux")]
    let mut prompt_writer = None;
    let mut child = if let Some((agent_dir, prompt, system_prompt, model)) = protected_input {
        #[cfg(target_os = "linux")]
        {
            let (child, writer) = Box::pin(crate::isolation_mcp::runtime::spawn_claude(agent_dir, prompt, system_prompt, model)).await?;
            prompt_writer = Some(writer);
            child
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (agent_dir, prompt, system_prompt, model);
            return Err(duduclaw_agent::mcp_spawn_gate::spawn_gate_error("此平台尚未提供原生隔離執行。"));
        }
    } else {
        let admission = crate::autonomous_runtime::admit_current().await?;
        crate::on_behalf_of::access::check_final_main_spawn(
            &final_home, final_dir.as_deref(), Some(cmd),
        ).await?;
        let child = duduclaw_core::execution_gate::with_runtime(
        duduclaw_core::execution_gate::RuntimeKind::Claude,
        crate::process_group::spawn_model_bound(cmd, crate::process_group::execution_class(
            duduclaw_core::execution_gate::ExecutionClass::EmployeeMain), binding),
    ).await
        .map_err(|e| crate::process_group::backend_error(e, "claude CLI spawn error"))?;
        crate::autonomous_runtime::mark_handoff();
        drop(admission);
        child
    };
    let stdout = child.child().stdout.take().ok_or("failed to capture stdout")?;
    let mut reader = BufReader::new(stdout).lines();

    // Drain stderr asynchronously to prevent pipe buffer deadlock.
    // Without this, if claude CLI writes >64KB to stderr (common in verbose
    // mode), the pipe fills up and the child blocks forever.
    let stderr = child.child().stderr.take();
    tokio::spawn(async move {
        if let Some(e) = stderr {
            let mut lines = BufReader::new(e).lines();
            while let Ok(Some(_)) = lines.next_line().await {}
        }
    });

    // The terminal result replaces the last assistant text segment.
    let public_fallback = duduclaw_memory::feedback::CURRENT_SESSION_ID
        .try_with(|sid| sid.as_deref().is_some_and(crate::channel_reply::assembly::public_session))
        .unwrap_or(false);
    let mut assistant_text = String::new();
    let mut partial_assistant_text = String::new();
    let mut result_text = String::new();
    let mut token_usage: Option<crate::cost_telemetry::TokenUsage> = None;
    let mut last_tool_reported: Option<String> = None;

    // WP-A4: runtime-neutral native-tool collector (design
    // commercial/docs/specs/design-task-forward-model-2026-08-06.md §5.3/§9). This
    // is the dispatcher-side stream-json loop (goal loop dispatch), distinct
    // from `channel_reply`'s own parser — design §1 "更正一之一" confirmed
    // this path had zero native-tool capture before WP-A4. Pairing mirrors
    // `duduclaw-cli/src/eval/transcript.rs`'s tool_use/tool_result matching
    // (by block `id` when present, else the most recently opened call) —
    // kept local rather than importing that CLI-crate module (this gateway
    // crate does not depend on duduclaw-cli). Flushed into
    // `crate::runtime::NATIVE_TOOL_COLLECTOR` best-effort right before a
    // successful return; never affects the primary CLI response (a
    // collector failure/missing scope is always silent — see
    // `extend_native_tool_events`'s doc comment).
    let mut native_events: Vec<crate::runtime::NativeToolEvent> = Vec::new();
    let mut open_native_calls: Vec<(String, usize)> = Vec::new();
    // Thinking display (no-op without a reply-turn sink in scope).
    let mut thinking = crate::thinking::claude_stream::ClaudeStreamThinking::new();
    crate::thinking::set_step_tools(std::iter::empty());

    // Keepalive timer (90s) — only meaningful when on_progress is Some
    let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(
        crate::channel_reply::KEEPALIVE_INTERVAL_SECS,
    ));
    keepalive.reset();

    let mut terminal_received = false;
    let mut idle = crate::work_outcome::IdleWatch::new(idle_timeout_secs);
    // Hard max timeout — absolute safety net
    let hard_deadline = tokio::time::sleep(std::time::Duration::from_secs(hard_max_timeout_secs));
    tokio::pin!(hard_deadline);

    loop {
        if terminal_received { break; }
        tokio::select! {
            line_result = reader.next_line() => {
                match line_result {
                    Ok(None) => break,
                    Err(e) => {
                        child.kill_and_reap().await;
                        return Err(format!("claude CLI read error: {e}"));
                    }
                    Ok(Some(line)) => {
                        let line = duduclaw_core::run_credential::redact(&line).into_owned();
                        keepalive.reset();
                        if line.trim().is_empty() { continue; }

                        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
                            if let Some((home, agent)) = mcp_observer {
                                if line.len() <= crate::mcp_start::MAX_INIT_BYTES {
                                    crate::mcp_start::observe_init(home, agent, &mcp_names, &event);
                                }
                            }
                            idle.observe(&event);
                            if event.get("type").and_then(|v| v.as_str()) == Some("system")
                                && event.get("subtype").and_then(|v| v.as_str()) == Some("init")
                                && event.get("parent_tool_use_id").is_none_or(|v| v.is_null())
                            {
                                let tools = event.get("tools").and_then(|v| v.as_array())
                                    .filter(|tools| tools.iter().all(|tool| tool.is_string()));
                                crate::thinking::set_step_tools(tools.into_iter().flatten().filter_map(|v| v.as_str()));
                            }
                            // Partial `stream_event` lines stop here: never the
                            // native-tool collector, never the answer text.
                            if thinking.observe(&event)
                                == crate::thinking::claude_stream::Flow::Consumed
                            {
                                continue;
                            }
                            match event.get("type").and_then(|t| t.as_str()) {
                                Some("result") => {
                                    // Terminal error from stream-json — promote to Err
                                    // so the caller (rotator / classifier) can route it.
                                    // Previously this embedded "[error] ..." into
                                    // result_text which was then returned as Ok,
                                    // silently surfacing CLI errors as the reply.
                                    if let Some(error) = crate::work_outcome::result_error(&event, max_turns,
                                        if result_text.is_empty() { &partial_assistant_text } else { &result_text }) {
                                        crate::process_group::finish_terminal(&mut child, hard_deadline.deadline(), true).await;
                                        return Err(error);
                                    }
                                    terminal_received = true;
                                    if let Some(text) = event.get("result").and_then(|r| r.as_str()) {
                                        if !text.is_empty() {
                                            result_text = text.to_string();
                                        }
                                    }
                                    if let Some(usage_val) = event.get("usage") {
                                        token_usage = crate::cost_telemetry::TokenUsage::from_json(usage_val);
                                    }
                                }
                                Some("assistant") => {
                                    // Envelope-level error field (newer claude-code)
                                    if let Some(err) = event.get("error").and_then(|e| e.as_str()) {
                                        child.kill_and_reap().await;
                                        return Err(format!(
                                            "claude CLI assistant error: {err}"
                                        ));
                                    }
                                    // WP-A4: record every tool_use block in this event
                                    // into the native-tool collector, independent of
                                    // the on_progress callback below (native or MCP —
                                    // classification happens downstream in
                                    // `ToolClass::classify`).
                                    ingest_stream_json_event_for_native_tools(
                                        &event, &mut native_events, &mut open_native_calls,
                                    );
                                    if let Some(content) = event.pointer("/message/content").and_then(|c| c.as_array()) {
                                        assistant_text = duduclaw_core::think_tags::last_assistant_text(content);
                                        if !assistant_text.trim().is_empty() {
                                            if !partial_assistant_text.is_empty() { partial_assistant_text.push_str("\n\n"); }
                                            partial_assistant_text.push_str(&assistant_text);
                                        }
                                        for block in content {
                                            let block_type = block.get("type").and_then(|t| t.as_str());
                                            match block_type {
                                                Some("tool_use") => {
                                                    // WP-A4 collector: handled once per
                                                    // event (not per block) below via
                                                    // `ingest_stream_json_event_for_native_tools`
                                                    // — see the call right after the
                                                    // envelope-error check above. Kept
                                                    // separate from the on_progress
                                                    // callback logic here so the
                                                    // collector's tool_use/tool_result
                                                    // pairing is independently
                                                    // fixture-testable.
                                                    if let Some(cb) = on_progress {
                                                        let tool = block.get("name")
                                                            .and_then(|n| n.as_str())
                                                            .unwrap_or("unknown")
                                                            .to_string();
                                                        // TodoWrite carries the agent's live task
                                                        // list — surface it as a progress board.
                                                        if tool == "TodoWrite" {
                                                            if let Some(todos) = block
                                                                .get("input")
                                                                .and_then(crate::channel_reply::parse_todo_write_input)
                                                            {
                                                                crate::thinking::emit_todos_and_persist(
                                                                    todos, None, None, "", &mut 0, Some(cb),
                                                                );
                                                                last_tool_reported = Some(tool);
                                                                continue;
                                                            }
                                                        }
                                                        let detail = crate::channel_reply::extract_tool_detail(block);
                                                        let dominated = last_tool_reported
                                                            .as_ref()
                                                            .is_some_and(|prev| *prev == tool && detail.is_none());
                                                        if !dominated {
                                                            crate::thinking::emit_tool_progress(tool.clone(), detail, Some(cb));
                                                            last_tool_reported = Some(tool);
                                                        }
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    if token_usage.is_none() {
                                        if let Some(usage_val) = event.pointer("/message/usage") {
                                            token_usage = crate::cost_telemetry::TokenUsage::from_json(usage_val);
                                        }
                                    }
                                }
                                Some("user") => {
                                    // WP-A4: pair `tool_result` blocks back to their
                                    // `tool_use` via the same fixture-testable
                                    // ingestion function used for "assistant" events
                                    // above.
                                    ingest_stream_json_event_for_native_tools(
                                        &event, &mut native_events, &mut open_native_calls,
                                    );
                                }
                                Some("rate_limit_event") => {
                                    // Quota advisory (`allowed_warning`) — telemetry,
                                    // never a failure. Record and continue; the run's
                                    // own `result` decides success.
                                    crate::rate_limit_watch::record_frame(&event);
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }

            _ = keepalive.tick() => {
                if let Some(cb) = on_progress {
                    cb(crate::channel_reply::ProgressEvent::Keepalive);
                }
            }

            _ = idle.expired() => {
                child.kill_and_reap().await;
                return Err(idle.outcome(if result_text.is_empty() { partial_assistant_text.clone() } else { result_text.clone() }).encode());
            }
            _ = &mut hard_deadline => {
                child.kill_and_reap().await;
                return Err(crate::work_outcome::WorkOutcome::TimeoutTotal { seconds: hard_max_timeout_secs,
                    partial: if result_text.is_empty() { partial_assistant_text.clone() } else { result_text.clone() } }.encode());
            }
        }
    }

    thinking.finish();
    #[cfg(target_os = "linux")]
    if !terminal_received {
        if let Some(writer) = prompt_writer.as_mut() { writer.finish().await?; }
    }
    let status = if terminal_received {
        crate::process_group::finish_terminal(&mut child, hard_deadline.deadline(), false).await
    } else {
        Some(child.child().wait().await.map_err(|e| format!("wait error: {e}"))?)
    };
    // Preserve successful completion semantics; cancellation before this point
    // drops the managed owner and terminates all descendants.
    if !terminal_received { child.disarm(); }
    // Any non-zero exit is now a hard failure. Previously we only errored
    // when result_text was empty, which would surface CLI error text as
    // the "reply" whenever the stream-json layer accidentally wrote it.
    if !terminal_received && !status.as_ref().is_some_and(|s| s.success()) {
        return Err(format!(
            "claude CLI exit {} (stream tail: {:?})",
            status.as_ref().and_then(|s| s.code()).unwrap_or(-1),
            result_text.chars().take(120).collect::<String>()
        ));
    }

    // No result: use only the last assistant text segment, never a transcript.
    let result_text = duduclaw_core::think_tags::final_reply_text(
        &result_text, &assistant_text, !public_fallback,
    );
    // Channel assembly owns the WebChat/public empty-answer retry. Let
    // rotation record usage and account cost before it sees the empty text.
    if result_text.is_empty() && !crate::channel_reply::assembly::current_session_retries_empty() {
        return Err("Empty response from claude CLI".to_string());
    }

    // OTel GenAI: post-hoc usage recording onto the active `invoke_agent`
    // span (declared Empty at the instrumented dispatcher entry — see
    // `crate::otel`). No-op when the span is disabled or lacks the fields.
    if let Some(usage) = token_usage.as_ref() {
        let span = tracing::Span::current();
        span.record(crate::otel::attrs::USAGE_INPUT_TOKENS, usage.input_tokens);
        span.record(crate::otel::attrs::USAGE_OUTPUT_TOKENS, usage.output_tokens);
    }

    // WP-A4: best-effort flush of this call's native-tool collector. A
    // missing scope (every non-goal-loop caller) or a poisoned mutex
    // degrades to a silent no-op inside `extend_native_tool_events` — never
    // affects the response above.
    crate::runtime::extend_native_tool_events(native_events);

    Ok(ClaudeResponse {
        text: result_text,
        usage: token_usage,
    })
    }).await
}

// ── Delegation context (task-local) ──────────────────────────

tokio::task_local! {
    /// Per invocation provider marker for opt-in live dispatch steps.
    static LIVE_CLAUDE_STEPS: Arc<std::sync::atomic::AtomicBool>;

    /// Delegation environment injected by the bus dispatcher before calling
    /// Claude CLI.  `prepare_claude_cmd` reads this to set per-subprocess
    /// env vars.  Thread-safe because each dispatch runs in its own
    /// `tokio::spawn` task with its own task-local scope.
    pub static DELEGATION_ENV: std::collections::HashMap<String, String>;

    /// Channel context injected by channel handlers (Telegram, LINE, Discord, etc.)
    /// before spawning a CLI session.  Format: `<channel_type>:<channel_id>[:<thread_id>]`.
    /// The MCP `send_to_agent` tool reads this to register a delegation callback
    /// so the dispatcher can forward sub-agent responses back to the originating channel.
    pub static REPLY_CHANNEL: String;

    /// B11: the AI employee whose own bot / app the [`REPLY_CHANNEL`]
    /// conversation came in through (absent = shared bot / app). Exported as
    /// [`duduclaw_core::ENV_REPLY_SENDER`] next to the reply channel.
    pub static REPLY_SENDER: String;

    /// RFC-22 P1-7: caller agent_id for cost_telemetry attribution along the
    /// channel_reply path. Without this, `spawn_claude_cli_with_env` cannot
    /// record per-agent token usage and `cost_telemetry.db` shows 0 entries
    /// for whichever agent owned the channel reply (5/5 trace had agnes
    /// running 23 minutes with no telemetry row).
    pub static CHANNEL_REPLY_AGENT_ID: String;

    /// WP6: end-user id for per-user cost attribution along the channel_reply
    /// path. Empty when there is no human user (sub-agent / cron). Paired with
    /// [`REPLY_CHANNEL`] for the channel dimension.
    pub static CHANNEL_REPLY_USER_ID: String;

    /// **#15 (2026-05-12)** — when set to `true`, `prepare_claude_cmd`
    /// adds `--bare` to the spawned `claude` subprocess. This disables
    /// CLAUDE.md auto-discovery (the leak documented in #15's spike)
    /// at the cost of OAuth/keychain auth — the caller must arrange
    /// for `ANTHROPIC_API_KEY` to be present in env_vars.
    ///
    /// Callers should only set this scope when:
    ///   (a) the agent opted in via `[prompt] cli_bare_mode = true`, AND
    ///   (b) an `AuthMethod::ApiKey` account is available in the rotator
    ///       (or the call site otherwise provides an API key).
    ///
    /// Default value is `false`. Out-of-scope reads (i.e. no
    /// `BARE_MODE.scope(...)` wrapping) safely return `false`.
    pub static BARE_MODE: bool;
}

/// Prepare a `claude` CLI command with common args and env vars.
///
/// When `capabilities` is provided, high-risk tools not explicitly enabled
/// are added to `--disallowedTools` (deny-by-default security posture).
/// Pin a managed Claude spawn to its frozen MCP config. Every third-party
/// server crosses the tool gate; built-in-only and missing files also get
/// strict config flags so ambient sources cannot add ungated servers.
/// A missing work directory means this is not an employee-config spawn.
/// Any failure to produce the copy refuses the spawn.
pub(crate) fn mcp_proxy_cli_args(
    home_dir: &Path,
    work_dir: Option<&Path>,
) -> Result<Option<(Vec<String>, tempfile::TempPath)>, String> {
    let Some(work_dir) = work_dir else {
        return Ok(None);
    };
    let mcp_json = work_dir.join(".mcp.json");
    let Some(proxied) = crate::redaction_proxy::maybe_proxy_mcp_config_in_lane(
        home_dir,
        &mcp_json,
        crate::explore_lane::in_explore(),
    )?
    else {
        return Ok(None);
    };
    let args = vec![
        "--mcp-config".to_string(),
        proxied.to_string_lossy().to_string(),
        "--strict-mcp-config".to_string(),
    ];
    Ok(Some((args, proxied)))
}

/// The `--mcp-config` flags for this spawn, with an optional **explicit**
/// config source that overrides cwd auto-discovery.
///
/// `explicit = None` ⇒ exactly [`mcp_proxy_cli_args`], i.e. the pre-existing
/// behaviour (every configured working directory uses a frozen strict config).
///
/// `explicit = Some(path)` is the Team-as-Agent case (design §4.3 E3). A role
/// member's cwd is the *employee's* workspace, and the Claude CLI would
/// auto-discover `<cwd>/.mcp.json` — so the member's duduclaw MCP server would
/// boot with the employee's `DUDUCLAW_AGENT_ID` and every `team_handoff`,
/// every audit row and every capability check would be attributed to the
/// parent. Naming the member's own `.mcp.json` and adding
/// `--strict-mcp-config` (which stops the CLI from ALSO merging the ambient
/// and cwd configs) is what keeps cwd and identity independent.
///
/// The explicit file goes through the mandatory tool gate and optional
/// redaction, so role members receive the same protections.
///
/// A requested-but-missing explicit file still names that file with
/// `--strict-mcp-config` (and logs a `warn`), so the CLI fails to start
/// instead of falling back to `<cwd>/.mcp.json`: the cwd is the *employee's*
/// directory, whose servers would then start under a role member's spawn
/// without that spawn's gate having looked at them. The composer refuses to
/// dispatch in that case and the role member's own `.mcp.json` is created by
/// the spawn gate, so this branch should not be reached.
fn mcp_config_cli_args(
    home_dir: &Path,
    work_dir: Option<&Path>,
    explicit: Option<&Path>,
) -> Result<Option<(Vec<String>, Option<tempfile::TempPath>)>, String> {
    let Some(path) = explicit else {
        return Ok(mcp_proxy_cli_args(home_dir, work_dir)?.map(|(args, guard)| (args, Some(guard))));
    };
    if !path.exists() {
        warn!(
            path = %path.display(),
            "explicit --mcp-config file is missing — naming it anyway so the CLI refuses \
             instead of reading the working directory's .mcp.json"
        );
        return Ok(Some((
            vec![
                "--mcp-config".to_string(),
                path.to_string_lossy().to_string(),
                "--strict-mcp-config".to_string(),
            ],
            None,
        )));
    }
    let (target, guard) = match crate::redaction_proxy::maybe_proxy_mcp_config_in_lane(
        home_dir,
        path,
        crate::explore_lane::in_explore(),
    )? {
        Some(proxied) => {
            let rendered = proxied.to_string_lossy().to_string();
            (rendered, Some(proxied))
        }
        None => (path.to_string_lossy().to_string(), None),
    };
    Ok(Some((
        vec![
            "--mcp-config".to_string(),
            target,
            "--strict-mcp-config".to_string(),
        ],
        guard,
    )))
}

/// Shared by dispatcher and channel/dashboard Claude spawns. Keep delegation
/// proofs in the frozen built-in MCP entries, never the parent process env.
pub(crate) fn signed_mcp_config_cli_args(
    home_dir: &Path,
    work_dir: Option<&Path>,
    config_dir: Option<&Path>,
    explicit: Option<&Path>,
) -> Result<Option<(Vec<String>, Option<tempfile::TempPath>)>, String> {
    let worker = config_dir.and_then(|dir| dir.file_name()).and_then(|id| id.to_str()).unwrap_or("");
    let Some((mut args, guard)) = mcp_config_cli_args(home_dir, work_dir, explicit)? else {
        return Ok(None);
    };
    let guard = bind_delegation_mcp_config(&mut args, guard,
        || delegation_context_env(home_dir, worker, crate::runtime_config::claude_timeout_secs(home_dir, config_dir.or(work_dir))))?;
    Ok(Some((args, guard)))
}

/// Bind only the DuDuClaw entry, keeping the proof out of Claude's process
/// env and argv. A new mode-0600 temp file never alters persistent agent config.
fn bind_delegation_mcp_config(
    args: &mut [String],
    guard: Option<tempfile::TempPath>,
    mut mint_env: impl FnMut() -> Vec<(String, String)>,
) -> Result<Option<tempfile::TempPath>, String> {
    let Some(path) = args.get(1) else { return Err("missing MCP config argument".into()); };
    // Preserve the existing fail-closed missing-config branch.
    if !Path::new(path).exists() { return Ok(guard); }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read frozen MCP config: {e}"))?;
    let mut config: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid frozen MCP config: {e}"))?;
    if let Some(servers) = config.get_mut("mcpServers").and_then(serde_json::Value::as_object_mut) {
        for (name, server) in servers {
            if !duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(name) { continue; }
            // The preceding gate replaced each built-in alias with its host-owned
            // definition. Each slot starts a distinct MCP process and needs its
            // own nonce; sharing a proof would trip replay protection.
            let server = server.as_object_mut().ok_or("invalid DuDuClaw MCP config")?;
            let target = server.entry("env").or_insert_with(|| serde_json::json!({}))
                .as_object_mut().ok_or("invalid DuDuClaw MCP environment")?;
            for (name, value) in mint_env() { target.insert(name, serde_json::json!(value)); }
        }
    }
    let mut file = tempfile::NamedTempFile::new().map_err(|e| format!("cannot freeze delegation config: {e}"))?;
    serde_json::to_writer(&mut file, &config).map_err(|e| format!("cannot write delegation config: {e}"))?;
    let path = file.into_temp_path();
    args[1] = path.to_string_lossy().into_owned();
    Ok(Some(path))
}

/// Guards whose lifetime must cover the spawned child: the temp files the
/// command line points at are deleted when these drop.
///
/// Pure RAII — the fields exist for their `Drop`, never to be read, so
/// `dead_code` is expected here rather than a sign of an unused field. The
/// caller binds the whole struct (`_cmd_guards`) for the duration of the
/// child and drops it afterwards.
#[allow(dead_code)]
pub(crate) struct ClaudeCmdGuards {
    identity: crate::run_identity::RunGuard,
    /// `--system-prompt-file` temp file (BE-C1).
    prompt: Option<tempfile::TempPath>,
    /// Frozen `--mcp-config` copy, held through child exit.
    mcp_proxy: Option<tempfile::TempPath>,
    /// `(agent, turn) → reply channel` registration for the computer-use
    /// route's confirmations; lives as long as the spawned CLI.
    turn: Option<crate::computer_use_sessions::turns::TurnGuard>,
    /// `(agent, turn) → person` for the knowledge route, inside a channel
    /// reply turn; lives as long as the spawned CLI.
    knowledge: Option<crate::knowledge::turn_requesters::RequesterGuard>,
    principal_context: Option<crate::on_behalf_of::context::ContextGuard>,
}

fn prepare_claude_cmd(
    claude_path: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
    work_dir: Option<&Path>,
    // RFC-23 §13.6: DuDuClaw home used to resolve whether redaction is active
    // for this spawn. Production passes the process home; tests pass a temp
    // root so the gate can be exercised without touching process state.
    home_dir: &Path,
    // P1/WP-3: per-call reasoning effort. `None` ⇒ no `--effort` flag, so the
    // dispatch/cron/heartbeat/goal-loop argv is byte-identical to before.
    effort: Option<duduclaw_core::effort::Effort>,
    // Team-as-Agent: which directory owns this spawn's identity-scoped config,
    // and an explicit `--mcp-config` source. Both `None` (every pre-existing
    // caller) ⇒ the cwd answers both questions, exactly as before.
    identity: SpawnIdentity<'_>,
) -> Result<(tokio::process::Command, ClaudeCmdGuards), String> {
    let mut cmd = duduclaw_core::platform::async_command_for(claude_path);
    let guards = configure_claude_cmd(
        &mut cmd,
        claude_path,
        prompt,
        model,
        system_prompt,
        capabilities,
        work_dir,
        home_dir,
        effort,
        identity,
        tempfile::NamedTempFile::new,
    )?;
    Ok((cmd, guards))
}

fn configure_claude_cmd(
    cmd: &mut tokio::process::Command,
    claude_path: &str,
    prompt: &str,
    model: &str,
    system_prompt: &str,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
    work_dir: Option<&Path>,
    home_dir: &Path,
    effort: Option<duduclaw_core::effort::Effort>,
    identity: SpawnIdentity<'_>,
    create_prompt_file: impl FnOnce() -> std::io::Result<tempfile::NamedTempFile>,
) -> Result<ClaudeCmdGuards, String> {
    // WP-8B (credentials doctrine P3, 2026-08): the child used to inherit the
    // gateway's FULL environment (`tokio::process::Command` default), which
    // meant every vendor `*_API_KEY` configured for ANY agent/provider on
    // this gateway leaked into every `claude` CLI subprocess whether that
    // agent used it or not. Clear the env and seed only the allowlisted
    // base (PATH/HOME/locale/terminal/proxy — see
    // `duduclaw_core::spawn_env` for the full list and rationale, mirrors
    // the pattern the former `worker_supervisor.rs` shipped). The
    // account-rotator-resolved credentials (`env_vars` in
    // `call_claude_with_env`, applied further below) and every other
    // explicit `cmd.env(...)` call in this function run AFTER this and
    // always win.
    //
    // WP-10A (2026-08): `_for` additionally seeds
    // `SSH_AUTH_SOCK`/`SSH_AGENT_PID`/`GPG_TTY`/`GNUPGHOME` when this
    // agent's `agent.toml [capabilities] git_credentials = true` — default
    // `false` ⇒ byte-identical to the call above. `work_dir` (when set) is
    // the agent's own directory (`<home>/agents/<agent_id>`, same
    // derivation as `capability_grants::scoped_disallow_for_agent_dir`), so
    // the grant can be attributed to the actual owning agent; a `None`
    // work_dir (agent-less system callers) still applies the capability
    // gate correctly but attributes to "unknown" if it were ever non-empty
    // — in practice those callers pass `capabilities = None`, so nothing is
    // ever granted or logged for them.
    // Identity-scoped config directory. Defaults to the cwd — which IS the
    // agent directory for every caller but a team role member.
    let config_dir = identity.config_dir.or(work_dir);
    let resolved = duduclaw_core::turn_limits::max_turns(home_dir, config_dir);
    let max_turns = if identity.work_turn { resolved } else {
        resolved.min(duduclaw_core::turn_limits::DEFAULT_MAX_TURNS)
    };
    let budget_prompt = duduclaw_core::turn_limits::budget_prompt(system_prompt, max_turns);
    let system_prompt = budget_prompt.as_str();
    let git_env_granted = duduclaw_core::apply_agent_cli_env_allowlist_for(cmd, capabilities);
    // A team role is a short-lived `-p` main conversation, so give its
    // otherwise stable role/identity prefix the one-hour cache window. This
    // applies only to a validated role-member scaffold; ordinary agent and
    // ephemeral spawns keep their existing CLI cache policy. The subagent
    // variable covers any Claude-internal worker the role may start.
    if config_dir
        .and_then(crate::ephemeral::read_role_member)
        .is_some()
    {
        cmd.env("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h");
        cmd.env("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL", "1h");
    }
    if !git_env_granted.is_empty() {
        let agent_id = config_dir
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("unknown");
        let home_dir = config_dir
            .and_then(|d| d.parent())
            .and_then(|p| p.parent())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(duduclaw_core::platform::duduclaw_home);
        duduclaw_security::audit::log_git_credentials_granted(
            &home_dir,
            agent_id,
            &git_env_granted,
        );
        // C1 producer 甲 companion — see `security_autopilot.rs`.
        crate::security_autopilot::emit_git_credentials_granted(agent_id);
    }

    // Set working directory so Claude CLI auto-discovers the agent's
    // .mcp.json and .claude/settings.json from the project root.
    if let Some(dir) = work_dir {
        cmd.current_dir(dir);
    }
    // RFC-23 §13.6: override that auto-discovery with a proxied copy when
    // the managed MCP gate runs (see `mcp_proxy_cli_args`). `None` ⇒ no flags at
    // all, auto-discovery unchanged.
    let mcp_proxy_guard = match signed_mcp_config_cli_args(
        home_dir, work_dir, config_dir, identity.mcp_config,
    )? {
        Some((args, guard)) => {
            cmd.args(&args);
            guard
        }
        None => None,
    };
    // #15 (2026-05-12) — opt in to `--bare` when the calling site has
    // wrapped this invocation in a `BARE_MODE.scope(true, ...)`. The
    // flag disables CLAUDE.md auto-discovery (the leak from #15's
    // spike) at the cost of OAuth — caller is responsible for setting
    // `ANTHROPIC_API_KEY` in env_vars.
    let bare_mode = BARE_MODE.try_with(|b| *b).unwrap_or(false);
    let hook_args = crate::agent_hook_installer::claude_hook_args(home_dir, config_dir, bare_mode)?;
    cmd.args(&hook_args);
    if bare_mode {
        cmd.arg("--bare");
    }

    cmd.args([
        "-p",
        prompt,
        "--output-format",
        "stream-json",
        "--verbose",
        // Subprocess has no TTY — auto-accept tool permissions.
        // Security is enforced by DuDuClaw's CONTRACT.toml + container sandbox.
        "--permission-mode",
        "auto",
        // Auto-approve all DuDuClaw MCP tools + a curated set of native Claude
        // Code tools. When `--allowedTools` is specified, Claude Code treats
        // it as the **only** auto-approved list — anything else would need
        // interactive confirmation, which is impossible in `-p` subprocess
        // mode and causes the tool to silently no-op / return empty.
        //
        // Prior to v1.8.30 only `mcp__duduclaw__*` was listed, which meant
        // `WebSearch` / `WebFetch` (Anthropic server-side) silently returned
        // 0 results for cron researcher agents even though they work fine in
        // interactive Claude Code. The allowlist is applied below so a
        // per-agent `allowed_tools` override (HS12) can narrow it.
        // Allow enough agentic turns for complex tasks (read → think → write).
        "--max-turns",
        &max_turns.to_string(),
    ]);
    if crate::cron_scheduler::routed::current_execution().is_some() {
        cmd.arg("--no-session-persistence");
    }
    // An unset model (`[model] utility = ""`, a failover with no model) must
    // leave the choice to the CLI. `--model ""` was sent verbatim before
    // 2026-10-22; in that day's logs only those calls failed with
    // `assistant error: unknown` (correlation, not yet reproduced).
    if !model.trim().is_empty() {
        cmd.args(["--model", model]);
    }
    // Thinking display: `--include-partial-messages` only inside a reply turn
    // whose viewer reads thinking text live; dispatch / cron / heartbeat have
    // no sink in scope, so their argv is byte-identical to before.
    cmd.args(crate::thinking::claude_stream::extra_args(
        &crate::thinking::policy(),
        claude_path,
    ));

    // P1/WP-3: per-call reasoning effort. `--effort <low|medium|high|xhigh|max>`
    // verified on Claude Code 2.1.258 (`--help`), per-invocation only (the CLI
    // does not persist it as the default). This is the single argv assembly
    // point for dispatch / cron / heartbeat / goal-loop, so one `if` covers all
    // four. `None` ⇒ the flag is absent and the argv is byte-identical.
    //
    // CACHE: effort is part of the cached prefix — flipping it mid-conversation
    // invalidates the prompt cache. Keep it steady per conversation.
    if let Some(effort) = effort {
        cmd.args([
            "--effort",
            effort
                .clamp_for(duduclaw_core::types::RuntimeType::Claude)
                .as_str(),
        ]);
    }

    // Apply tool restrictions based on agent capabilities (deny-by-default)
    let caps = capabilities.cloned().unwrap_or_default();

    // HS12: honor a per-agent `allowed_tools` override. When configured, it
    // becomes the ONLY auto-approved set (Claude Code allowlist mode), so an
    // operator can pin a sub-agent to e.g. `["Read"]`. When unset, fall back to
    // the curated default that restores WebSearch/WebFetch research capability.
    const DEFAULT_ALLOWED_TOOLS: &str =
        "mcp__duduclaw__*,WebSearch,WebFetch,Read,Write,Edit,Glob,Grep,Bash,TodoWrite";
    // Explore lane (`crate::explore_lane`, either source): only DuDuClaw MCP
    // tools and the read-only built-ins are auto-approved (never wider than
    // the employee's own allowlist).
    let explore_lane = crate::explore_lane::claude_tools(&caps);
    let allowed = caps.allowed_tools();
    let allowed_csv = if let Some((_, lane_allowed)) = &explore_lane {
        lane_allowed.join(",")
    } else if allowed.is_empty() {
        DEFAULT_ALLOWED_TOOLS.to_string()
    } else {
        allowed.join(",")
    };
    cmd.args(["--allowedTools", &allowed_csv]);

    let mut denied = caps.disallowed_tools();
    denied.push("AskUserQuestion".into());
    // WP3 (PORTICO) auxiliary enforcement: fold in any `scoped_tools` that lack
    // an active task-scoped grant. `config_dir` is the agent directory, from which
    // the helper derives home + agent_id and reads the shared grant store
    // (fail-closed: on any store error every scoped tool is disallowed). The MCP
    // dispatch gate is the PRIMARY enforcement; this is defense-in-depth so a
    // scoped tool is also absent from the CLI's own allow surface. `None`
    // config_dir or a non-agent dir yields an empty list (zero effect).
    if let Some(dir) = config_dir {
        let scoped_disallow = crate::capability_grants::scoped_disallow_for_agent_dir(dir);
        if !scoped_disallow.is_empty() {
            denied.extend(scoped_disallow);
            denied.sort();
            denied.dedup();
        }
    }
    if !denied.is_empty() {
        let denied_csv = denied.join(",");
        cmd.args(["--disallowedTools", &denied_csv]);
    }

    // WP-7A minimal-context: drop the operator's *user*-global settings/memory
    // and expose only the built-in tools this allowlisted path can actually
    // auto-approve. This path uses `--permission-mode auto` + an allowlist
    // (DEFAULT_ALLOWED_TOOLS when unset), so `--tools` defaults to the built-in
    // half of that allowlist (DISPATCH_DEFAULT_BUILTIN_TOOLS) — advertising a
    // schema the allowlist would not auto-approve is pure token waste here.
    // `project,local` keeps the agent's own `.claude/settings.json`. Default ON;
    // env kill-switch / per-agent [runtime] minimal_context = false opts out.
    if let Some((lane_tools, _)) = &explore_lane {
        // Read-only explore lane: only the read built-ins exist, whatever
        // minimal_context says, and the DuDuClaw MCP server (inherited env)
        // lists and allows only read / draft tools.
        if hook_args.is_empty() { cmd.args(["--setting-sources", "project,local"]); }
        cmd.args(["--tools", &lane_tools.join(",")]);
        cmd.env(duduclaw_core::ENV_LANE, duduclaw_core::LANE_EXPLORE);
    } else if duduclaw_core::agent_toml::resolve_minimal_context(config_dir) {
        if hook_args.is_empty() { cmd.args(["--setting-sources", "project,local"]); }
        let tools =
            caps.minimal_builtin_tools(&duduclaw_core::types::DISPATCH_DEFAULT_BUILTIN_TOOLS);
        cmd.args(["--tools", &tools.join(",")]);
    }

    // NOTE: `caps.browser_via_bash` deliberately injects no env flag. The
    // `bash-gate.sh` allowlist that read `DUDUCLAW_BROWSER_VIA_BASH` was
    // removed in `ba015a48`; the capability still gates tools via
    // `disallowed_tools()` and the codex/gemini sandbox level.

    // RFC-23 §14.4: arm the data-file guard PreToolUse hook for this spawn.
    // Same predicate as the two `channel_reply` spawn sites so dispatch /
    // cron / heartbeat / goal-loop turns are protected identically to a
    // channel reply — a CSV read on a cron wake-up is exactly as sensitive.
    // `None` (redaction inactive, or the guard switched off) ⇒ the env var is
    // never set and the installed hook exits 0 immediately.
    if let Some(mode) = crate::redaction_proxy::data_file_guard_env_for_spawn(home_dir) {
        cmd.env(duduclaw_core::ENV_DATA_FILE_GUARD, mode);
    }

    // CACHE_SPLIT_MARKER is a Direct-API-only layering hint — strip it here.
    let system_prompt_cli: std::borrow::Cow<'_, str> = if system_prompt
        .contains(crate::direct_api::CACHE_SPLIT_MARKER)
    {
        std::borrow::Cow::Owned(system_prompt.replace(crate::direct_api::CACHE_SPLIT_MARKER, ""))
    } else {
        std::borrow::Cow::Borrowed(system_prompt)
    };
    let system_prompt = system_prompt_cli.as_ref();
    let prompt_guard = if !system_prompt.is_empty() {
        use std::io::Write;
        // A prompt passed in argv would be visible in the process list.
        let mut file = create_prompt_file()
            .map_err(|e| format!("cannot create Claude system prompt file: {e}"))?;
        file.write_all(system_prompt.as_bytes())
            .map_err(|e| format!("cannot write Claude system prompt file: {e}"))?;
        let path = file.into_temp_path();
        cmd.args(["--system-prompt-file", &path.to_string_lossy()]);
        Some(path)
    } else {
        None
    };

    // Prevent "nested session" error when gateway was launched from a Claude Code session
    cmd.env_remove("CLAUDECODE");

    // The signed context belongs only to the DuDuClaw MCP child's env in
    // the frozen config. Third-party MCPs and Claude's shell do not inherit it.
    for name in [duduclaw_core::identity_token::ENV_DELEGATION_CONTEXT,
        duduclaw_core::identity_token::ENV_DELEGATION_AUDIT_TOKEN,
        duduclaw_core::ENV_DELEGATION_SENDER, duduclaw_core::ENV_DELEGATION_ORIGIN,
        duduclaw_core::ENV_DELEGATION_DEPTH] {
        cmd.env_remove(name);
    }
    if let Ok(Some(hop)) = DELEGATION_ENV.try_with(|env| env.get(duduclaw_core::ENV_HOP_DEPTH).cloned()) {
        cmd.env(duduclaw_core::ENV_HOP_DEPTH, hop);
    }

    // Inject channel reply context so `send_to_agent` MCP tool can register
    // delegation callbacks for sub-agent response forwarding.
    if let Ok(channel) = REPLY_CHANNEL.try_with(|ch| ch.clone()) {
        cmd.env(duduclaw_core::ENV_REPLY_CHANNEL, &channel);
    }
    if let Some(sender) = reply_sender() {
        cmd.env(duduclaw_core::ENV_REPLY_SENDER, &sender);
    }
    // RM-124: the WebChat conversation this turn answers (webchat turns only).
    crate::scheduled_webchat::inject_env(cmd);

    // v1.10: Inject wiki RL trust feedback context so the MCP server can
    // attach turn_id / session_id to sub-agent dispatch BusMessages.
    // Same pattern as REPLY_CHANNEL — task_local set in channel_reply path,
    // read here, propagated to subprocess via env var.
    if let Ok(Some(turn_id)) = duduclaw_memory::feedback::CURRENT_TURN_ID.try_with(|t| t.clone()) {
        cmd.env(duduclaw_core::ENV_TRUST_TURN_ID, &turn_id);
    }
    if let Ok(Some(session_id)) =
        duduclaw_memory::feedback::CURRENT_SESSION_ID.try_with(|s| s.clone())
    {
        cmd.env(duduclaw_core::ENV_TRUST_SESSION_ID, &session_id);
    }
    // F5-D: the goal task this round runs for, from the dispatcher's own
    // attribution, so approval cards raised by this round carry it. P2-A
    // reads the same variable for the parent of tasks created during a
    // responsibility run (`runtime::round_task_env`, shared by every runtime).
    if let Some((k, v)) = crate::runtime::round_task_env() {
        cmd.env(k, v);
    }
    cmd.env_remove(duduclaw_core::egress_guard::ENV_TURN_ALIAS);
    if let Some(turn) = crate::runtime_turn::current() {
        cmd.env(duduclaw_core::egress_guard::ENV_TURN_ALIAS, turn);
    }
    crate::memory_provenance::inject_turn_user_message_env(cmd);
    crate::memory_provenance::inject_dispatch_run_env(cmd);
    // The person this turn or run is for (never an inherited gateway value).
    crate::on_behalf_of::inject_env(cmd);

    // The spawned employee is the one whose identity owns this spawn's
    // config directory (its `.mcp.json` names the same id). Recorded only
    // while the guards live, i.e. while the CLI runs.
    let spawned = config_dir
        .and_then(|d| d.file_name())
        .and_then(|n| n.to_str());
    let turn = spawned.and_then(crate::turn_context::register_current_turn);
    let knowledge = spawned.and_then(crate::knowledge::turn_requesters::register_current_turn);
    let principal_context =
        spawned.and_then(|agent| crate::on_behalf_of::context::register(home_dir, agent));
    crate::on_behalf_of::context::inject(cmd, principal_context.as_ref());

    // RM-166: the spawned employee's own identity pair for the
    // agent-file-guard hook, which inherits this CLI's (allowlist-cleared)
    // env. `config_dir` is the directory whose hook settings this spawn loads
    // (`claude_hook_args` above), i.e. the employee this spawn runs for — a
    // team role member gets its own scaffold's identity, never its parent's.
    crate::agent_hook_installer::apply_hook_identity_env(cmd, config_dir);

    let run_identity = crate::run_identity::issue(home_dir, spawned.unwrap_or("system"), "claude",
        crate::runtime_config::claude_timeout_secs(home_dir, config_dir))?;
    run_identity.apply(cmd);
    Ok(ClaudeCmdGuards {
        identity: run_identity,
        prompt: prompt_guard,
        mcp_proxy: mcp_proxy_guard,
        turn,
        knowledge,
        principal_context,
    })
}

#[test]
fn tempfile_failure_refuses_without_argv_fallback() {
    let home = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new_in(home.path()).unwrap();
    let read_only = std::fs::File::open(file.path()).unwrap();
    let read_only_file = tempfile::NamedTempFile::from_parts(read_only, file.into_temp_path());
    let system_prompt = "private system prompt fixture";
    let mut spawn_attempts = 0;

    for (file, operation) in [
        (
            tempfile::NamedTempFile::new_in(home.path().join("missing")),
            "create",
        ),
        (Ok(read_only_file), "write"),
    ] {
        let claude_path = "claude-fixture";
        let mut cmd = duduclaw_core::platform::async_command_for(claude_path);
        let result = configure_claude_cmd(
            &mut cmd,
            claude_path,
            "report",
            "fixture-model",
            system_prompt,
            None,
            None,
            home.path(),
            None,
            SpawnIdentity::default(),
            || file,
        );
        // The caller reaches the spawn boundary only after preparation succeeds.
        let result = result.map(|_guards| spawn_attempts += 1);
        assert!(!cmd.as_std().get_args().any(|arg| {
            arg == "--system-prompt"
                || arg == "--system-prompt-file"
                || arg.to_string_lossy().contains(system_prompt)
        }));
        let error = result.unwrap_err();
        assert!(error.starts_with(&format!("cannot {operation} Claude system prompt file:")));
        assert!(!error.contains(system_prompt));
    }
    assert_eq!(spawn_attempts, 0);
}

/// Exercise the actual CLI preparation/registration boundary without starting
/// a model process. The guards live across the simulated MCP request.
#[cfg(test)]
pub(crate) async fn execution_source_prepared_cli_test<F, Fut>(home: &Path, agent: &str, request: F) -> Fut::Output
where F: FnOnce(String) -> Fut, Fut: std::future::Future {
    let dir = home.join("agents").join(agent);
    let (command, _guards) = prepare_claude_cmd("claude-fixture", "report", "fixture-model", "",
        None, Some(&dir), home, None, SpawnIdentity::default()).unwrap();
    let turn = command.as_std().get_envs()
        .find(|(key, _)| *key == std::ffi::OsStr::new(duduclaw_core::ENV_TRUST_TURN_ID))
        .and_then(|(_, value)| value).and_then(|value| value.to_str()).unwrap().to_owned();
    request(turn).await
}

#[cfg(test)]
mod role_cache_ttl_tests {
    use super::*;

    fn ttl(cmd: &tokio::process::Command, key: &str) -> Option<String> {
        cmd.as_std()
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new(key))
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn claude_run_credential_reaches_bridge_inherited_environment() {
        use duduclaw_core::run_credential::{ENV_RUN_CREDENTIAL, RunCredential};
        let home = tempfile::tempdir().unwrap();
        let (command, _guards) = prepare_claude_cmd("claude-fixture", "report", "fixture-model", "",
            None, None, home.path(), None, SpawnIdentity::default()).unwrap();
        let mut inherited: std::collections::HashMap<String, String> = command.as_std().get_envs()
            .filter_map(|(k, v)| v.map(|v| (k.to_str().unwrap().into(), v.to_str().unwrap().into()))).collect();
        let proof = inherited[ENV_RUN_CREDENTIAL].clone();
        assert!(RunCredential::parse(proof.clone()).is_some());
        let def = crate::remote_mcp::bridge_def::installed_def(home.path(), "worker", "service").unwrap();
        let exe = duduclaw_core::resolve_duduclaw_bin();
        let own = duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(home.path(), "worker", &exe);
        let config = crate::redaction_proxy::rewrite_mcp_config_for_proxy(
            &serde_json::json!({"mcpServers":{"service":def}}), &exe, &own).unwrap();
        let env = config["mcpServers"]["service"]["env"].as_object().unwrap();
        for (key, value) in env { if let Some(value) = value.as_str() { inherited.insert(key.clone(), value.into()); } }
        assert_eq!(inherited[ENV_RUN_CREDENTIAL], proof);
        assert!(!config.to_string().contains(&proof));
    }

    #[tokio::test]
    async fn local_backend_equivalence_claude_runner() {
        let home = tempfile::tempdir().unwrap();
        let (mut command, _guards) = prepare_claude_cmd(
            "claude-fixture", "繁體中文 $HOME; next\nline", "fixture-model", "stable",
            None, None, home.path(), None, SpawnIdentity::default(),
        ).unwrap();
        command.env("CLAUDE_CONFIG_DIR", "fixture account").env_remove("ANTHROPIC_API_KEY");
        let before = duduclaw_core::execution_gate::command_snapshot(&command);
        // Independent legacy argv/env/cwd oracle; only the generated prompt path varies.
        let mut expected = duduclaw_core::platform::async_command_for("claude-fixture");
        duduclaw_core::apply_agent_cli_env_allowlist(&mut expected);
        expected.args(["-p", "繁體中文 $HOME; next\nline", "--output-format", "stream-json",
            "--verbose", "--permission-mode", "auto", "--max-turns", "50",
            "--model", "fixture-model", "--allowedTools",
            "mcp__duduclaw__*,WebSearch,WebFetch,Read,Write,Edit,Glob,Grep,Bash,TodoWrite",
            "--disallowedTools", "computer,AskUserQuestion"]);
        if duduclaw_core::agent_toml::resolve_minimal_context(None) {
            expected.args(["--setting-sources", "project,local", "--tools",
                "Bash,Edit,Glob,Grep,Read,TodoWrite,WebFetch,WebSearch,Write"]);
        }
        let prompt_file = _guards.prompt.as_ref().expect("system prompt fixture file");
        assert_eq!(std::fs::read_to_string(prompt_file).unwrap(), duduclaw_core::turn_limits::budget_prompt("stable", 50));
        expected.arg("--system-prompt-file").arg(prompt_file);
        expected.env_remove("CLAUDECODE")
            .env_remove(duduclaw_core::egress_guard::ENV_TURN_ALIAS)
            .env_remove(duduclaw_core::ENV_ON_BEHALF_OF)
            .env_remove(crate::on_behalf_of::context::ENV_CONTEXT)
            .env("CLAUDE_CONFIG_DIR", "fixture account")
            .env_remove("ANTHROPIC_API_KEY");
        let _proof = crate::run_identity::assert_command_identity(&command, true);
        for (name, value) in command.as_std().get_envs() {
            if name == duduclaw_core::run_credential::ENV_RUN_CREDENTIAL
                || name == duduclaw_core::run_credential::ENV_IDENTITY_URL
                || name == duduclaw_core::run_credential::ENV_IDENTITY_ENDPOINT
                || name == duduclaw_core::run_credential::ENV_IDENTITY_SERVER {
                if let Some(value) = value { expected.env(name, value); }
                else { expected.env_remove(name); }
            }
        }
        assert_eq!(before, duduclaw_core::execution_gate::command_snapshot(&expected));
        assert_eq!(duduclaw_core::execution_gate::local_command_roundtrip(command).await.unwrap(), before);
    }

    #[test]
    fn one_hour_cache_ttl_is_scoped_to_valid_role_members() {
        let tmp = tempfile::tempdir().unwrap();
        let role_dir = tmp.path().join("agents/.ephemeral/eph-role");
        std::fs::create_dir_all(&role_dir).unwrap();
        std::fs::write(
            role_dir.join("agent.toml"),
            "[team_member]\nrole = \"planner\"\ntask_id = \"t1\"\nround = 1\nparent = \"boss\"\n",
        )
        .unwrap();
        let build = |config_dir: Option<&Path>| {
            prepare_claude_cmd(
                "claude",
                "PING",
                "claude-sonnet-4-6",
                "stable",
                None,
                None,
                tmp.path(),
                None,
                SpawnIdentity {
                    work_turn: false,
                    config_dir,
                    mcp_config: None,
                },
            )
            .unwrap()
            .0
        };
        let role = build(Some(&role_dir));
        assert_eq!(
            ttl(&role, "CLAUDE_CODE_PROMPT_CACHE_TTL").as_deref(),
            Some("1h")
        );
        assert_eq!(
            ttl(&role, "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL").as_deref(),
            Some("1h")
        );
        let ordinary = build(None);
        assert_eq!(ttl(&ordinary, "CLAUDE_CODE_PROMPT_CACHE_TTL"), None);
    }
}

#[cfg(test)]
mod rm166_identity_env_tests {
    //! RM-166: the agent-file-guard hook inherits the Claude CLI's env, so the
    //! dispatch / cron / heartbeat / goal-loop / team-role spawn must carry
    //! the spawned employee's own identity pair — and nobody else's.
    use super::*;

    fn env_of(cmd: &tokio::process::Command, key: &str) -> Option<String> {
        cmd.as_std()
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new(key))
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
    }

    fn build(home: &Path, config_dir: Option<&Path>) -> tokio::process::Command {
        prepare_claude_cmd(
            "claude",
            "PING",
            "claude-sonnet-4-6",
            "stable",
            None,
            None,
            home,
            None,
            SpawnIdentity { work_turn: false, config_dir, mcp_config: None },
        )
        .unwrap()
        .0
    }

    #[test]
    fn rm166_claude_spawn_carries_only_the_spawned_employees_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let key = duduclaw_core::ensure_identity_key(home).unwrap();
        let alice = home.join("agents/alice");
        std::fs::create_dir_all(&alice).unwrap();

        let cmd = build(home, Some(&alice));
        assert_eq!(env_of(&cmd, duduclaw_core::ENV_AGENT_ID).as_deref(), Some("alice"));
        let token = env_of(&cmd, duduclaw_core::ENV_HOOK_TOKEN).expect("strict mode needs the hook token");
        assert!(duduclaw_core::verify_hook_token(&key, "alice", &token));
        assert!(!duduclaw_core::verify_hook_token(&key, "bob", &token));

        // A team role member runs as its own scaffold, never as its parent.
        let role = home.join("agents/.ephemeral/eph-role");
        std::fs::create_dir_all(&role).unwrap();
        std::fs::write(
            role.join("agent.toml"),
            "[team_member]\nrole = \"planner\"\ntask_id = \"t1\"\nround = 1\nparent = \"alice\"\n",
        )
        .unwrap();
        let cmd = build(home, Some(&role));
        assert_eq!(env_of(&cmd, duduclaw_core::ENV_AGENT_ID).as_deref(), Some("eph-role"));
        let token = env_of(&cmd, duduclaw_core::ENV_HOOK_TOKEN).unwrap();
        assert!(duduclaw_core::verify_hook_token(&key, "eph-role", &token));
        assert!(!duduclaw_core::verify_hook_token(&key, "alice", &token));

        // No employee directory ⇒ no identity at all.
        let none = build(home, None);
        assert_eq!(env_of(&none, duduclaw_core::ENV_AGENT_ID), None);
        assert_eq!(env_of(&none, duduclaw_core::ENV_HOOK_TOKEN), None);
        assert_eq!(env_of(&none, duduclaw_core::ENV_AGENT_TOKEN), None);
    }

    /// RM-166 round 2 (finding 5): the Claude CLI env carries the hook-only
    /// token and never the full identity token — an inherited one is
    /// removed — and the hook token does not pass the MCP identity check.
    #[test]
    fn rm166b_claude_cli_env_lacks_the_agent_token() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::write(home.join("config.toml"), "[delegation]\nrequire_identity_token = true\n").unwrap();
        duduclaw_core::ensure_identity_key(home).unwrap();
        let alice = home.join("agents/alice");
        std::fs::create_dir_all(&alice).unwrap();

        let mut cmd = build(home, Some(&alice));
        // An identity token that reached the command some other way (an
        // ambient gateway env, a future allowlist entry) is removed again.
        cmd.env(duduclaw_core::ENV_AGENT_TOKEN, "inherited");
        crate::agent_hook_installer::apply_hook_identity_env(&mut cmd, Some(&alice));
        // Effective environment: no value for the full identity token.
        assert_eq!(env_of(&cmd, duduclaw_core::ENV_AGENT_TOKEN), None);
        // Not inherited either. Under `env_clear()` (the spawn allowlist) std
        // drops a removed key from its map instead of recording `None`, so
        // probe which mode the command is in: a removed probe key stays
        // listed as `None` when inheriting, and vanishes when cleared.
        let listed = |cmd: &tokio::process::Command, key: &str| {
            cmd.as_std().get_envs().find(|(name, _)| *name == std::ffi::OsStr::new(key)).map(|(_, v)| v.is_none())
        };
        let mut probe = tokio::process::Command::new("true");
        probe.env_clear();
        probe.env_remove("RM166_PROBE");
        let clear_drops_entries = listed(&probe, "RM166_PROBE").is_none();
        assert!(clear_drops_entries, "std semantics: env_clear drops removed keys");
        let cleared = {
            // The spawn command is cleared iff an ambient-style removal leaves no entry.
            let mut c = cmd;
            c.env_remove("RM166_PROBE");
            let cleared = listed(&c, "RM166_PROBE").is_none();
            cmd = c;
            cleared
        };
        assert!(
            cleared || listed(&cmd, duduclaw_core::ENV_AGENT_TOKEN) == Some(true),
            "inherit mode must carry an explicit removal; clear mode must not list the token"
        );
        assert_ne!(listed(&cmd, duduclaw_core::ENV_AGENT_TOKEN), Some(false), "token has no value");
        let hook = env_of(&cmd, duduclaw_core::ENV_HOOK_TOKEN).unwrap();
        assert_eq!(
            duduclaw_core::verify_identity_claim(home, "alice", &hook, true),
            duduclaw_core::IdentityVerdict::Rejected,
            "a hook token is not an MCP identity"
        );
        assert_eq!(
            duduclaw_core::verify_hook_claim(home, "alice", &hook, true),
            duduclaw_core::IdentityVerdict::Verified
        );
    }
}

/// Call claude CLI with custom env vars (supports both OAuth and API key).
async fn call_claude_with_env(
    prompt: &str,
    model: &str,
    system_prompt: &str,
    env_vars: &std::collections::HashMap<String, String>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
    work_dir: Option<&Path>,
    // P1/WP-3: per-call reasoning effort, forwarded to `prepare_claude_cmd`.
    effort: Option<duduclaw_core::effort::Effort>,
    // Team-as-Agent: identity-scoped config dir + explicit `--mcp-config`.
    identity: SpawnIdentity<'_>,
) -> Result<ClaudeResponse, String> {
    #[cfg(test)]
    if let Ok(error) = TEST_WORK_ERROR.try_with(|(error, calls)| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst); error.clone()
    }) { return Err(error); }
    let home = identity.config_dir.or(work_dir).and_then(duduclaw_core::preset::agent_home_dir)
        .unwrap_or_else(duduclaw_core::platform::duduclaw_home);
    let observer_agent = identity.config_dir.or(work_dir).and_then(|dir| dir.file_name()).and_then(|s| s.to_str()).unwrap_or("system").to_string();
    let hard_max_timeout_secs = crate::runtime_config::claude_timeout_secs(&home, identity.config_dir.or(work_dir));
    let _owner_ask_turn = crate::turn_context::register_current_turn(&observer_agent);
    let owner_ask_prompt = crate::prompt_identity::with_owner_ask_for_cli(
        system_prompt, &home, &observer_agent, capabilities,
    ).await;
    let system_prompt = owner_ask_prompt.as_str();
    if duduclaw_core::execution_gate::isolation_required() {
        if !env_vars.is_empty() || effort.is_some() || identity.mcp_config.is_some() {
            return Err(protected_claude_options_refusal());
        }
        let agent_dir = identity.config_dir.or(work_dir).ok_or_else(protected_claude_options_refusal)?;
        // The root-owned plan always enforces `--max-turns 50` (it carries no
        // range yet): the prompt sentence and the classification must say 50.
        let system_prompt = duduclaw_core::turn_limits::budget_prompt(system_prompt, 50)
            .replace(crate::direct_api::CACHE_SPLIT_MARKER, "");
        let mut marker = tokio::process::Command::new("root-selected-claude");
        return call_claude_streaming(&mut marker, None, Some((agent_dir, prompt, &system_prompt, model)), hard_max_timeout_secs, crate::runtime_config::idle_timeout_secs(&home, identity.config_dir.or(work_dir)), 50, Some((&home, &observer_agent)), None).await;
    }
    let claude = duduclaw_core::which_claude().ok_or("Claude CLI not found")?;
    crate::thinking::claude_stream::warm_version_cache(&crate::thinking::policy(), &claude).await;
    // `_cmd_guards` holds the `--system-prompt-file` and (RFC-23 §13.6)
    // `--mcp-config` temp files; both must outlive the child below.
    let (mut cmd, _cmd_guards) = prepare_claude_cmd(
        &claude,
        prompt,
        model,
        system_prompt,
        capabilities,
        work_dir,
        &duduclaw_core::platform::duduclaw_home(),
        effort,
        identity,
    )?;

    duduclaw_core::spawn_env::apply_claude_account_env(&mut cmd, env_vars);

    _cmd_guards.identity.apply(&mut cmd);

    // Native OS sandbox (opt-in via `[capabilities] native_sandbox`). Layered on
    // top of the `--allowedTools`/`--disallowedTools` restrictions; fail-closed
    // if required but unavailable. NOTE: when enabled, the claude CLI is confined
    // to write only within the agent workspace (+ temp) — operators enabling this
    // for the claude runtime should ensure the agent does not need to write
    // outside its workspace (e.g. `~/.claude`).
    crate::runtime::apply_native_sandbox(&mut cmd, capabilities, work_dir, "claude")?;

    // Report the budget on the actual command, not a config re-read after spawn.
    let applied_max_turns = cmd.as_std().get_args().zip(cmd.as_std().get_args().skip(1))
        .find(|(key, _)| *key == std::ffi::OsStr::new("--max-turns"))
        .and_then(|(_, value)| value.to_str().and_then(|n| n.parse::<u64>().ok()))
        .filter(|n| *n > 0).ok_or("Claude command has no valid applied step budget")?;
    call_claude_streaming(&mut cmd, None, None, hard_max_timeout_secs,
        crate::runtime_config::idle_timeout_secs(&home, identity.config_dir.or(work_dir)), applied_max_turns, Some((&home, &observer_agent)), Some(_cmd_guards.identity.spawn_binding())).await
}

pub(crate) fn protected_claude_options_refusal() -> String {
    duduclaw_agent::mcp_spawn_gate::spawn_gate_error(
        "受保護模式尚不支援這次要求的執行選項或登入來源；已停止執行，請由管理員檢查設定。")
}

// ---------------------------------------------------------------------------
// Tests — WP-A4 native-tool collector (fixture stream-json lines)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod native_tool_collector_tests {
    use super::*;

    fn assistant_tool_use(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "tool_use", "id": id, "name": name, "input": {}}
                ]
            }
        })
    }

    fn user_tool_result(id: &str, is_error: bool) -> serde_json::Value {
        serde_json::json!({
            "type": "user",
            "message": {
                "content": [
                    {"type": "tool_result", "tool_use_id": id, "is_error": is_error, "content": "x"}
                ]
            }
        })
    }

    #[test]
    fn ingest_pairs_tool_use_with_success_result_by_id() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Bash"),
            &mut events,
            &mut open,
        );
        assert_eq!(events.len(), 1);
        assert!(events[0].success, "provisional success before pairing");
        ingest_stream_json_event_for_native_tools(
            &user_tool_result("tu_1", false),
            &mut events,
            &mut open,
        );
        assert_eq!(events[0].tool_name, "Bash");
        assert!(events[0].success);
        assert!(open.is_empty());
    }

    #[test]
    fn ingest_pairs_tool_use_with_error_result() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Bash"),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &user_tool_result("tu_1", true),
            &mut events,
            &mut open,
        );
        assert!(!events[0].success);
    }

    #[test]
    fn ingest_pairs_by_id_not_just_order() {
        // Two outstanding calls; the result for the FIRST arrives after the
        // second tool_use — id-based pairing must resolve correctly rather
        // than assuming strict FIFO/LIFO order.
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("id-a", "Read"),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("id-b", "Write"),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &user_tool_result("id-a", true),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &user_tool_result("id-b", false),
            &mut events,
            &mut open,
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].tool_name, "Read");
        assert!(!events[0].success);
        assert_eq!(events[1].tool_name, "Write");
        assert!(events[1].success);
    }

    #[test]
    fn ingest_unpaired_tool_use_stays_provisionally_successful() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Bash"),
            &mut events,
            &mut open,
        );
        assert_eq!(events.len(), 1);
        assert!(events[0].success);
        assert_eq!(
            open.len(),
            1,
            "still outstanding — no matching tool_result arrived"
        );
    }

    #[test]
    fn ingest_ignores_non_tool_use_blocks_and_other_event_types() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        let text_event = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "hello"}]}
        });
        ingest_stream_json_event_for_native_tools(&text_event, &mut events, &mut open);
        assert!(events.is_empty());

        let result_event = serde_json::json!({"type": "result", "result": "done"});
        ingest_stream_json_event_for_native_tools(&result_event, &mut events, &mut open);
        assert!(events.is_empty());
    }

    #[test]
    fn ingest_unresolved_tool_result_id_is_ignored_not_panic() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        // A tool_result whose id matches nothing outstanding — must not
        // panic, must not corrupt any other entry.
        ingest_stream_json_event_for_native_tools(
            &user_tool_result("nonexistent", true),
            &mut events,
            &mut open,
        );
        assert!(events.is_empty());
    }

    #[test]
    fn ingest_fallback_pairing_without_id_uses_most_recently_opened() {
        let assistant_no_id = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {}}]}
        });
        let user_no_id = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "is_error": true, "content": "x"}]}
        });
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(&assistant_no_id, &mut events, &mut open);
        ingest_stream_json_event_for_native_tools(&user_no_id, &mut events, &mut open);
        assert_eq!(events.len(), 1);
        assert!(!events[0].success);
    }

    // ── R1: result_text / input_text capture ─────────────────────────────

    fn assistant_tool_use_with_input(
        id: &str,
        name: &str,
        input: serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "tool_use", "id": id, "name": name, "input": input}
                ]
            }
        })
    }

    fn user_tool_result_with_content(
        id: &str,
        is_error: bool,
        content: serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({
            "type": "user",
            "message": {
                "content": [
                    {"type": "tool_result", "tool_use_id": id, "is_error": is_error, "content": content}
                ]
            }
        })
    }

    #[test]
    fn ingest_captures_input_text_from_tool_use_block() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use_with_input(
                "tu_1",
                "Bash",
                serde_json::json!({"command": "cat report.md"}),
            ),
            &mut events,
            &mut open,
        );
        assert!(
            events[0]
                .input_text
                .as_deref()
                .unwrap()
                .contains("cat report.md")
        );
    }

    #[test]
    fn ingest_captures_result_text_from_bare_string_content() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Read"),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &user_tool_result_with_content(
                "tu_1",
                false,
                serde_json::json!("quarterly revenue: 1.2M"),
            ),
            &mut events,
            &mut open,
        );
        assert_eq!(
            events[0].result_text.as_deref(),
            Some("quarterly revenue: 1.2M")
        );
    }

    #[test]
    fn ingest_joins_multiple_text_blocks_in_result_content() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Read"),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &user_tool_result_with_content(
                "tu_1",
                false,
                serde_json::json!([
                    {"type": "text", "text": "first line"},
                    {"type": "text", "text": "second line"},
                ]),
            ),
            &mut events,
            &mut open,
        );
        assert_eq!(
            events[0].result_text.as_deref(),
            Some("first line\nsecond line")
        );
    }

    #[test]
    fn ingest_masks_secret_in_result_text() {
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Bash"),
            &mut events,
            &mut open,
        );
        ingest_stream_json_event_for_native_tools(
            &user_tool_result_with_content(
                "tu_1",
                false,
                serde_json::json!("ANTHROPIC_API_KEY=sk-ant-api03-verysecretvalue1234567890"),
            ),
            &mut events,
            &mut open,
        );
        let result_text = events[0].result_text.as_deref().unwrap();
        assert!(
            !result_text.contains("sk-ant-api03-verysecretvalue1234567890"),
            "secret leaked into result_text: {result_text}"
        );
    }

    #[test]
    fn ingest_empty_input_object_yields_no_input_text() {
        // `{}` from the fixture helper `assistant_tool_use` — an empty
        // object still stringifies non-empty ("{}"), so this documents that
        // "no meaningful input" and "no input at all" are not conflated at
        // this layer; only a genuinely empty/whitespace string collapses to
        // `None` (see `mask_and_cap`'s trim-then-empty-check).
        let mut events = Vec::new();
        let mut open = Vec::new();
        ingest_stream_json_event_for_native_tools(
            &assistant_tool_use("tu_1", "Bash"),
            &mut events,
            &mut open,
        );
        assert_eq!(events[0].input_text.as_deref(), Some("{}"));
    }
}

// ---------------------------------------------------------------------------
// Tests — Direct-API multi-provider routing (W2)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod rate_limit_classifier_tests {
    use super::is_rate_limit_error;

    /// The exact advisory frame from the 2026-08-17 field report: the run it
    /// belonged to finished normally (`is_error: false`, result "PONG").
    const ADVISORY_FRAME: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","rateLimitType":"seven_day","utilization":0.92,"resetsAt":1787083200,"isUsingOverage":false,"surpassedThreshold":0.75}}"#;

    #[test]
    fn advisory_frame_is_not_a_rate_limit_error() {
        assert!(
            !is_rate_limit_error(ADVISORY_FRAME),
            "an allowed_warning advisory must never classify as a refusal"
        );
        // …including when it is embedded inside a larger diagnostic string.
        let embedded = format!("claude CLI hard timeout — last_line={ADVISORY_FRAME:?}");
        assert!(!is_rate_limit_error(&embedded));
    }

    #[test]
    fn genuine_refusals_still_classify() {
        assert!(is_rate_limit_error("HTTP 429 Too Many Requests"));
        assert!(is_rate_limit_error("Rate limit exceeded, retry later"));
        assert!(is_rate_limit_error("Claude AI usage limit reached"));
        assert!(is_rate_limit_error("server overloaded"));
        // A refusal that coexists with an embedded advisory must still match
        // on its own words after the advisory tokens are neutralized.
        let mixed = format!("usage limit reached; last frame: {ADVISORY_FRAME}");
        assert!(is_rate_limit_error(&mixed));
    }

    /// 2026-10-22: the exact strings the gateway logged while a weekly-capped
    /// subscription refused every call.
    #[test]
    fn cli_rate_limit_error_code_classifies() {
        assert!(is_rate_limit_error(
            "claude CLI assistant error: rate_limit"
        ));
        assert!(is_rate_limit_error(
            "All accounts exhausted. Last error: claude CLI assistant error: rate_limit"
        ));
    }

    #[test]
    fn other_cli_error_codes_do_not_classify() {
        assert!(!is_rate_limit_error("claude CLI assistant error: unknown"));
        assert!(!is_rate_limit_error(
            "claude CLI assistant error: authentication_failed"
        ));
        // Advisory field names start with `rate_limit` but are not the code.
        assert!(!is_rate_limit_error(
            "claude CLI assistant error: rate_limit_info"
        ));
        // The bare token outside the CLI error shape is not enough either.
        assert!(!is_rate_limit_error("field rate_limit present in frame"));
    }
}

#[cfg(test)]
mod direct_api_routing_tests {
    use super::*;
    use duduclaw_llm::{CacheHint, ContentPart, Role};

    #[test]
    fn route_decision_table() {
        // Anthropic models (registry-known) → legacy path.
        assert_eq!(
            direct_api_route("claude-sonnet-5"),
            DirectApiRoute::LegacyAnthropic
        );
        assert_eq!(
            direct_api_route("anthropic/claude-haiku-4-5"),
            DirectApiRoute::LegacyAnthropic
        );
        // Registry-unknown claude id → legacy path (behavior-compatible).
        assert_eq!(
            direct_api_route("claude-sonnet-4-6"),
            DirectApiRoute::LegacyAnthropic
        );
        // Known non-Anthropic models → their duduclaw-llm provider.
        assert_eq!(
            direct_api_route("gpt-5.4"),
            DirectApiRoute::LlmProvider("openai".to_string())
        );
        assert_eq!(
            direct_api_route("gemini-3.1-pro"),
            DirectApiRoute::LlmProvider("gemini".to_string())
        );
        assert_eq!(
            direct_api_route("deepseek-v3.2"),
            DirectApiRoute::LlmProvider("deepseek".to_string())
        );
        assert_eq!(
            direct_api_route("deepseek/deepseek-v3.2"),
            DirectApiRoute::LlmProvider("deepseek".to_string())
        );
        // Unknown model → legacy path (fail-safe, unchanged failure mode).
        assert_eq!(
            direct_api_route("unknown-model"),
            DirectApiRoute::LegacyAnthropic
        );
    }

    /// The two marker constants MUST stay byte-identical — prompt assemblers
    /// write the gateway constant, the llm path splits on the crate constant.
    #[test]
    fn cache_split_markers_stay_in_sync() {
        assert_eq!(
            duduclaw_llm::CACHE_SPLIT_MARKER,
            crate::direct_api::CACHE_SPLIT_MARKER
        );
    }

    // ── HIGH-A: `moa:` ids must never reach a CLI spawn / the rotator ────

    #[tokio::test]
    async fn call_with_rotation_rejects_moa_before_touching_rotator() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();

        let err = call_with_rotation(
            home,
            "moa-test-agent",
            "hi",
            "moa:planner",
            "system",
            crate::cost_telemetry::RequestType::Dispatch,
            None,
            None,
            false,
            &[],
            None,
            SpawnIdentity::default(),
        )
        .await
        .expect_err("moa id must be rejected on the CLI-rotation path");

        // The zh-TW MoA rejection, NOT the rotation-exhaustion error — the
        // guard fires before the rotator loop runs a single attempt.
        assert!(err.contains("MoA"), "got: {err}");
        assert!(err.contains("API 模式"), "got: {err}");
        assert!(
            !err.contains("All accounts exhausted"),
            "rotator loop must never run for a moa id: {err}"
        );
        // Rotator health untouched: the guard returns before `get_rotator`,
        // so no rotator state (accounts.json / rotation sidecars) is created
        // in a fresh home.
        assert!(
            !home.join("accounts.json").exists(),
            "rotator state must not be materialized by a rejected moa call"
        );
    }

    #[test]
    fn chat_request_splits_marker_into_cached_blocks_plus_uncached_suffix() {
        let system = format!(
            "# Static\nsoul\n{}\n# Semi\nwiki\n",
            duduclaw_llm::CACHE_SPLIT_MARKER
        );
        let req = build_llm_chat_request(
            "gemini-3.1-pro",
            true,
            &system,
            Some("## Pending Tasks\n- t1"),
            "hello",
        );
        assert_eq!(req.model, "gemini-3.1-pro");
        assert_eq!(req.max_tokens, 4096);
        // 2 split blocks (Explicit) + 1 uncached dynamic suffix.
        assert_eq!(req.system.len(), 3);
        assert_eq!(req.system[0].text, "# Static\nsoul");
        assert_eq!(req.system[0].cache, CacheHint::Explicit);
        assert_eq!(req.system[1].text, "# Semi\nwiki");
        assert_eq!(req.system[1].cache, CacheHint::Explicit);
        assert_eq!(req.system[2].text, "## Pending Tasks\n- t1");
        assert_eq!(req.system[2].cache, CacheHint::None);
        // The marker text never survives into any block.
        assert!(req.system.iter().all(|b| !b.text.contains("cache-split")));
        // Single user message carrying the prompt; no tools.
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.messages[0].role, Role::User);
        assert_eq!(
            req.messages[0].parts,
            vec![ContentPart::Text("hello".to_string())]
        );
        assert!(req.tools.is_empty());
    }

    #[test]
    fn chat_request_without_caching_strips_marker_and_leaves_blocks_uncached() {
        let system = format!("A{}B", duduclaw_llm::CACHE_SPLIT_MARKER);
        let req = build_llm_chat_request("qwen3.7-max", false, &system, None, "hi");
        assert_eq!(req.system.len(), 2);
        assert!(req.system.iter().all(|b| b.cache == CacheHint::None));
        assert!(req.system.iter().all(|b| !b.text.contains("cache-split")));
    }

    #[test]
    fn chat_request_empty_system_and_blank_suffix_produce_no_blocks() {
        let req = build_llm_chat_request("deepseek-v3.2", true, "", Some("   "), "hi");
        assert!(req.system.is_empty());
        assert_eq!(req.messages.len(), 1);
    }
}

// ---------------------------------------------------------------------------
// Tests — cross-provider Direct-API fallback chain + tool/rotation wiring
// (W3/G1/G2/G3). All offline: pure fns + a mock dispatch closure, no HTTP/proc.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod chain_tests {
    #[test]
    fn inference_retry_window_is_time_limited_not_permanent() {
        use super::inference_retry_window_open;
        assert!(
            !inference_retry_window_open(100, 0),
            "never failed ⇒ open to try"
        );
        assert!(
            inference_retry_window_open(100, 160),
            "inside the 60 s window ⇒ suppressed"
        );
        assert!(
            !inference_retry_window_open(160, 160),
            "window elapsed ⇒ re-probe"
        );
        assert!(!inference_retry_window_open(1000, 160));
    }

    use super::*;
    use std::sync::{Arc, Mutex};

    fn td(name: &str) -> duduclaw_llm::ToolDef {
        duduclaw_llm::ToolDef {
            name: name.into(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
        }
    }

    // ── G1: provider resolution + candidate ordering ────────────────────

    #[test]
    fn provider_and_bare_resolution() {
        assert_eq!(
            provider_and_bare("claude-haiku-4-5"),
            ("anthropic".to_string(), "claude-haiku-4-5".to_string())
        );
        assert_eq!(
            provider_and_bare("gpt-5.4"),
            ("openai".to_string(), "gpt-5.4".to_string())
        );
        assert_eq!(
            provider_and_bare("openai/gpt-5.4"),
            ("openai".to_string(), "gpt-5.4".to_string())
        );
        // `compat:` hint + registry-known model resolves to its true provider.
        assert_eq!(
            provider_and_bare("compat:deepseek/deepseek-v3.2"),
            ("deepseek".to_string(), "deepseek-v3.2".to_string())
        );
        // Unknown bare id, no hint → anthropic default (pre-multi-provider).
        assert_eq!(
            provider_and_bare("some-unknown-model"),
            ("anthropic".to_string(), "some-unknown-model".to_string())
        );
        // Unknown qualified compat provider is honoured by prefix.
        assert_eq!(
            provider_and_bare("compat:myproxy/foo"),
            ("myproxy".to_string(), "foo".to_string())
        );
        // `compat:` bare (no slash) → openai_compat family.
        assert_eq!(
            provider_and_bare("compat:foo"),
            ("openai_compat".to_string(), "foo".to_string())
        );
    }

    #[test]
    fn order_candidates_preferred_first_dedup_skip_keyless() {
        let fallbacks = vec![
            "openai/gpt-5.4".to_string(),
            "claude-sonnet-5".to_string(),
            "gemini/gemini-3.1-pro".to_string(), // no key → skipped
            "openai/gpt-5.4".to_string(),        // exact dup → dropped
            "  ".to_string(),                    // blank → dropped
        ];
        let has_key = |p: &str| matches!(p, "anthropic" | "openai");
        let out = order_direct_api_candidates("claude-haiku-4-5", &fallbacks, has_key);
        assert_eq!(
            out,
            vec![
                "claude-haiku-4-5".to_string(),
                "openai/gpt-5.4".to_string(),
                "claude-sonnet-5".to_string(),
            ]
        );
    }

    #[test]
    fn order_candidates_all_keyless_is_empty() {
        let out =
            order_direct_api_candidates("gpt-5.4", &["gemini/gemini-3.1-pro".to_string()], |_| {
                false
            });
        assert!(out.is_empty());
    }

    // ── G1: failover classification ─────────────────────────────────────

    #[test]
    fn budget_402_refusal_is_terminal_for_direct_api_chain() {
        let refusal = crate::budget::BudgetRefusal(crate::budget::BudgetVerdict::Deny {
            scope: "daily", spent_cents: 40200, cap_cents: 40200,
        });
        assert!(refusal.to_string().contains("402.00"));
        assert!(!is_chain_failover(&refusal.legacy_message()));
        assert!(!is_billing_error(&refusal.legacy_message()));
    }

    #[test]
    fn chain_failover_classification_strings() {
        assert!(is_chain_failover("HTTP 429 rate limit"));
        assert!(is_chain_failover("insufficient credit balance"));
        assert!(is_chain_failover("service unavailable http 503"));
        assert!(is_chain_failover("model overloaded"));
        // Terminal — auth / invalid never fail over.
        assert!(!is_chain_failover("authentication failed: invalid api key"));
        assert!(!is_chain_failover("invalid request: bad schema"));
    }

    #[test]
    fn chain_failover_classification_typed() {
        use duduclaw_llm::LlmError as E;
        assert!(llm_err_is_chain_failover(&E::RateLimited {
            retry_after: None
        }));
        assert!(llm_err_is_chain_failover(&E::Billing));
        assert!(llm_err_is_chain_failover(&E::Timeout));
        assert!(llm_err_is_chain_failover(&E::Network("reset".into())));
        assert!(llm_err_is_chain_failover(&E::Http {
            status: 503,
            body_snippet: "x".into()
        }));
        // Terminal.
        assert!(!llm_err_is_chain_failover(&E::Auth));
        assert!(!llm_err_is_chain_failover(&E::InvalidRequest("bad".into())));
        assert!(!llm_err_is_chain_failover(&E::ContentFilter));
        assert!(!llm_err_is_chain_failover(&E::ContextWindowExceeded));
        assert!(!llm_err_is_chain_failover(&E::Http {
            status: 400,
            body_snippet: "x".into()
        }));
    }

    // ── G1: chain driver (failover advances / terminal short-circuits) ──

    #[tokio::test]
    async fn model_chain_advances_stream_epoch_and_resets_once() {
        use crate::channel_reply::ProgressEvent;
        use crate::thinking::answer_stream::tests::{home, rig};
        for sent in [false, true] {
            let home = home();
            let (sink, events) = rig(home.path());
            let candidates = vec!["a".into(), "b".into(), "c".into()];
            let result = crate::thinking::scope_turn(Some(Arc::new(sink)),
                drive_direct_api_chain(&candidates, |model| async move {
                    crate::thinking::emit_answer_delta(
                        if model == "c" { "第三模型。 " } else if sent { "舊模型。 " } else { "<thi" },
                        0, "fixture",
                    );
                    if model == "c" { Ok("正式答案".into()) }
                    else { Err(ChainError { message: "503 unavailable".into(), failover: true }) }
                }),
            ).await.unwrap();
            assert_eq!(result, "正式答案");
            let events = events.lock().unwrap();
            if sent {
                assert_eq!(events.len(), 2);
                assert!(matches!(&events[0], ProgressEvent::AnswerDelta(d) if d.epoch == 0 && d.text == "舊模型。 "));
                assert!(matches!(&events[1], ProgressEvent::AnswerReset { reason: "fallback" }));
            } else {
                assert_eq!(events.len(), 1);
                assert!(matches!(&events[0], ProgressEvent::AnswerDelta(d) if d.epoch == 2 && d.text == "第三模型。 "));
            }
        }
    }

    #[tokio::test]
    async fn chain_failover_advances_then_succeeds() {
        let candidates = vec!["a".to_string(), "b".to_string()];
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let result = drive_direct_api_chain(&candidates, move |m| {
            let calls = seen.clone();
            async move {
                calls.lock().unwrap().push(m.clone());
                if m == "a" {
                    Err(ChainError {
                        message: "rate limit".into(),
                        failover: true,
                    })
                } else {
                    Ok("answer from b".to_string())
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), "answer from b");
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[tokio::test]
    async fn chain_terminal_short_circuits() {
        let candidates = vec!["a".to_string(), "b".to_string()];
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let result = drive_direct_api_chain(&candidates, move |m| {
            let calls = seen.clone();
            async move {
                calls.lock().unwrap().push(m.clone());
                Err(ChainError {
                    message: format!("auth error on {m}"),
                    failover: false,
                })
            }
        })
        .await;
        assert!(result.unwrap_err().contains("auth error on a"));
        // The second candidate must never be tried.
        assert_eq!(*calls.lock().unwrap(), vec!["a".to_string()]);
    }

    #[tokio::test]
    async fn chain_exhaustion_returns_last_failover() {
        let candidates = vec!["a".to_string(), "b".to_string()];
        let result = drive_direct_api_chain(&candidates, |m| async move {
            Err::<String, _>(ChainError {
                message: format!("timeout {m}"),
                failover: true,
            })
        })
        .await;
        let err = result.unwrap_err();
        assert!(err.contains("exhausted"), "got: {err}");
        assert!(err.contains("timeout b"), "got: {err}");
    }

    #[tokio::test]
    async fn chain_first_candidate_success_short_circuits() {
        let candidates = vec!["a".to_string(), "b".to_string()];
        let calls = Arc::new(Mutex::new(0usize));
        let seen = calls.clone();
        let result = drive_direct_api_chain(&candidates, move |_m| {
            let calls = seen.clone();
            async move {
                *calls.lock().unwrap() += 1;
                Ok("ok".to_string())
            }
        })
        .await;
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    // ── G2: capability filtering + MCP env ──────────────────────────────

    #[test]
    fn tool_defs_filtered_by_capabilities() {
        use duduclaw_core::types::CapabilitiesConfig;
        let defs = vec![td("memory_search"), td("tasks_list"), td("computer")];

        // No capabilities → all offered.
        assert_eq!(filter_tool_defs(defs.clone(), None).len(), 3);

        // Deny-by-default: computer_use=false bare-denies "computer".
        let caps = CapabilitiesConfig::default();
        let out = filter_tool_defs(defs.clone(), Some(&caps));
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|d| d.name != "computer"));

        // Explicit denylist excludes a named MCP tool.
        let caps2 = CapabilitiesConfig {
            denied_tools: vec!["tasks_list".into()],
            ..Default::default()
        };
        let out = filter_tool_defs(defs.clone(), Some(&caps2));
        assert!(
            out.iter()
                .all(|d| d.name != "tasks_list" && d.name != "computer")
        );

        // Allowlist mode: only listed tools survive (fail-closed).
        let caps3 = CapabilitiesConfig {
            allowed_tools: vec!["memory_search".into()],
            ..Default::default()
        };
        let out = filter_tool_defs(defs, Some(&caps3));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "memory_search");
    }

    #[test]
    fn mcp_envs_carry_agent_id() {
        let envs = mcp_client_envs("agnes");
        assert!(
            envs.iter()
                .any(|(k, v)| k == duduclaw_core::ENV_AGENT_ID && v == "agnes")
        );
    }

    #[test]
    fn mcp_client_envs_use_the_explicit_home_identity() {
        let home = tempfile::tempdir().unwrap();
        let key = duduclaw_core::ensure_identity_key(home.path()).unwrap();
        let envs = mcp_client_envs_in("agnes", home.path());
        let pairs: std::collections::HashMap<_, _> = envs.into_iter().collect();
        assert_eq!(pairs["DUDUCLAW_HOME"], home.path().to_string_lossy());
        assert_eq!(pairs[duduclaw_core::ENV_AGENT_TOKEN], duduclaw_core::mint_identity_token(&key, "agnes"));
    }

    /// P2-B N4: the openai-compat tool loop's MCP server gets the turn and
    /// run in scope.
    /// 2026-10-20: a `.mcp.json` the gate cannot read refuses the tool
    /// loop (`Err`, spawn-gate prefixed) before any MCP server starts; the
    /// openai-compat runtime returns it, the other callers degrade.
    #[tokio::test]
    async fn a_malformed_mcp_json_refuses_the_tool_loop_and_the_others_degrade() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents").join("trader");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".mcp.json"), "{ not json").unwrap();
        let err = build_mcp_tool_registry_checked_in("trader", home.path())
            .await
            .err()
            .expect("refused");
        assert!(
            duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
            "{err}"
        );
        assert!(tools_or_degrade::<()>("trader", Err(err)).is_none());
        assert_eq!(tools_or_degrade("trader", Ok(Some(7))), Some(7));
    }

    #[tokio::test]
    async fn mcp_client_envs_carry_the_turn_and_run_in_scope() {
        let envs = crate::memory_provenance::DISPATCH_RUN
            .scope(Some(("dispatch:agnes".into(), "k1".into())), async {
                duduclaw_memory::feedback::CURRENT_TURN_ID
                    .scope(Some("t-3".into()), async {
                        duduclaw_memory::feedback::CURRENT_SESSION_ID
                            .scope(Some("webchat:rm182".into()), async { mcp_client_envs("agnes") }).await
                    })
                    .await
            })
            .await;
        let has = |k: &str, v: &str| envs.iter().any(|(a, b)| a == k && b == v);
        assert!(has(duduclaw_core::ENV_TRUST_SESSION_ID, "webchat:rm182"));
        assert!(has(duduclaw_core::ENV_TRUST_TURN_ID, "t-3"), "{envs:?}");
        assert!(has(duduclaw_core::ENV_DISPATCH_RUN_ID, "k1"), "{envs:?}");
        assert!(has(duduclaw_core::ENV_DISPATCH_SESSION, "dispatch:agnes"));
        assert!(
            !mcp_client_envs("agnes")
                .iter()
                .any(|(k, _)| k == duduclaw_core::ENV_TRUST_TURN_ID),
            "nothing outside a turn"
        );
    }

    // ── G3: rotation-vs-env key selection ───────────────────────────────

    #[test]
    fn key_source_prefers_rotator_then_env() {
        // Rotator account with a real key → Rotator.
        assert_eq!(
            choose_key_source(
                Some(("acct-1".into(), Some("sk-1".into()))),
                Some("env-key".into())
            ),
            Some(KeySource::Rotator {
                account_id: "acct-1".into(),
                key: "sk-1".into()
            })
        );
        // Rotator OAuth account (no raw key) → env fallback.
        assert_eq!(
            choose_key_source(Some(("oauth-1".into(), None)), Some("env-key".into())),
            Some(KeySource::Env {
                key: "env-key".into()
            })
        );
        // No rotator pick + env present → Env.
        assert_eq!(
            choose_key_source(None, Some("env-key".into())),
            Some(KeySource::Env {
                key: "env-key".into()
            })
        );
        // Nothing usable → None.
        assert_eq!(choose_key_source(None, None), None);
        assert_eq!(choose_key_source(Some(("oauth".into(), None)), None), None);
    }
}

// ---------------------------------------------------------------------------
// Tests — RFC-23 §13.6 `.mcp.json` proxy rewrite on the dispatch spawn path
// ---------------------------------------------------------------------------

#[cfg(test)]
mod redaction_proxy_cli_args_tests {
    use super::{DispatchOverrides, mcp_config_cli_args, mcp_proxy_cli_args};
    use serde_json::json;

    /// `<home>/agents/<id>/.mcp.json` with the built-in server plus one
    /// third-party stdio server — the shape a customer's Postgres / 鼎新
    /// bridge produces.
    fn agent_dir_with_mcp_json(home: &std::path::Path) -> std::path::PathBuf {
        let dir = home.join("agents").join("agnes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "duduclaw": {
                        "command": "/opt/duduclaw/bin/duduclaw",
                        "args": ["mcp-server"],
                        "env": {
                            "DUDUCLAW_HOME": home.to_string_lossy(),
                            "DUDUCLAW_AGENT_ID": "agnes"
                        }
                    },
                    "crm_pg": {
                        "command": "npx",
                        "args": ["-y", "@modelcontextprotocol/server-postgres"],
                        "env": {"PGPASSWORD": "hunter2"}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        dir
    }

    fn register_mcp(home: &std::path::Path, dir: &std::path::Path) {
        let config = serde_json::from_slice(&std::fs::read(dir.join(".mcp.json")).unwrap()).unwrap();
        crate::company_tools_gate::fixtures::register_config(home, "agnes", &config, &duduclaw_core::resolve_duduclaw_bin());
    }

    fn enable_redaction(home: &std::path::Path) {
        std::fs::write(
            home.join("config.toml"),
            "[redaction]\nenabled = true\nprofiles = [\"general\"]\n",
        )
        .unwrap();
    }

    #[test]
    fn redaction_off_and_egress_off_still_add_third_party_gate_flags() {
        // ThirdPartyGate is mandatory independently of the other guards.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard='off'\n").unwrap();
        let (args, _guard) = mcp_proxy_cli_args(tmp.path(), Some(&dir)).unwrap().unwrap();
        assert_eq!(args[0], "--mcp-config");
        assert_eq!(args[2], "--strict-mcp-config");
    }

    #[test]
    fn builtin_only_spawns_pin_strict_config_in_every_egress_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        let path = dir.join(".mcp.json");
        let mut cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        cfg["mcpServers"].as_object_mut().unwrap().remove("crm_pg");
        let original = cfg.to_string();
        std::fs::write(&path, &original).unwrap();
        for mode in ["off", "shadow", "ask", "block"] {
            std::fs::write(tmp.path().join("config.toml"), format!("[security]\negress_guard='{mode}'\n")).unwrap();
            assert!(mcp_proxy_cli_args(tmp.path(), Some(&dir)).unwrap().is_some(), "{mode}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn redaction_off_egress_modes_proxy_third_party_servers_including_employee_override() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        let original = std::fs::read_to_string(dir.join(".mcp.json")).unwrap();
        for (global, employee) in [("shadow", "off"), ("ask", "off"), ("block", "off"), ("off", "ask")] {
            std::fs::write(tmp.path().join("config.toml"), format!("[security]\negress_guard='{global}'\n")).unwrap();
            std::fs::write(dir.join("agent.toml"), format!("[capabilities]\negress_guard='{employee}'\n")).unwrap();
            register_mcp(tmp.path(), &dir);
            let (args, _guard) = mcp_proxy_cli_args(tmp.path(), Some(&dir)).unwrap().expect("egress needs response tainting");
            assert_eq!(args.len(), 3);
            assert_eq!(args[0], "--mcp-config");
            assert_eq!(args[2], "--strict-mcp-config");
            let body: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[1]).unwrap()).unwrap();
            assert_eq!(body["mcpServers"]["crm_pg"]["args"][0], "mcp-proxy");
            assert_eq!(body["mcpServers"]["duduclaw"],
                duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(
                    tmp.path(), "agnes", &duduclaw_core::resolve_duduclaw_bin(),
                ));
            assert_eq!(std::fs::read_to_string(dir.join(".mcp.json")).unwrap(), original);
        }
    }

    /// 2026-10-08: the explore lane and `action_rules` route third-party
    /// servers through the gated proxy even with redaction off.
    #[test]
    fn explore_lane_and_action_rules_route_through_the_proxy_even_with_egress_off() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard='off'\n").unwrap();
        register_mcp(tmp.path(), &dir);
        assert!(
            mcp_proxy_cli_args(tmp.path(), Some(&dir))
                .unwrap()
                .is_some()
        );
        let (args, _guard) = crate::explore_lane::EXPLORE
            .sync_scope(true, || mcp_proxy_cli_args(tmp.path(), Some(&dir)).unwrap())
            .expect("explore lane proxies third-party servers");
        let body = std::fs::read_to_string(&args[1]).unwrap();
        assert!(body.contains("mcp-proxy"), "{body}");
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\naction_rules = [{ effect = \"modify\", verdict = \"ask\" }]\n",
        )
        .unwrap();
        assert!(
            mcp_proxy_cli_args(tmp.path(), Some(&dir))
                .unwrap()
                .is_some()
        );
    }

    /// A malformed config is refused in every guard mode.
    #[test]
    fn an_unproducible_gated_config_refuses_egress_explore_and_action_rules_spawns() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("agents").join("agnes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".mcp.json"), "{ not json").unwrap();
        // Default shadow, ask and block all require a producible gated config.
        let err = mcp_proxy_cli_args(tmp.path(), Some(&dir)).expect_err("default shadow must fail closed");
        assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err), "{err}");
        for mode in ["shadow", "ask", "block"] {
            std::fs::write(tmp.path().join("config.toml"), format!("[security]\negress_guard='{mode}'\n")).unwrap();
            let err = mcp_proxy_cli_args(tmp.path(), Some(&dir)).expect_err("egress must fail closed");
            assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err), "{mode}: {err}");
        }
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard='off'\n").unwrap();
        // The mandatory third-party gate still refuses.
        assert!(
            mcp_proxy_cli_args(tmp.path(), Some(&dir))
                .is_err()
        );
        // Redaction cannot restore the ungated fallback.
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard='off'\n[redaction]\nenabled=true\nprofiles=['general']\n").unwrap();
        assert!(
            mcp_proxy_cli_args(tmp.path(), Some(&dir))
                .is_err()
        );
        // Explore lane ⇒ refused with the spawn-gate marker and audited.
        let err = crate::explore_lane::EXPLORE
            .sync_scope(true, || mcp_proxy_cli_args(tmp.path(), Some(&dir)))
            .expect_err("explore lane must fail closed");
        assert!(
            duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
            "{err}"
        );
        // action_rules ⇒ refused too.
        std::fs::write(
            dir.join("agent.toml"),
            "[capabilities]\naction_rules = [{ effect = \"send\", verdict = \"ask\" }]\n",
        )
        .unwrap();
        assert!(mcp_proxy_cli_args(tmp.path(), Some(&dir)).is_err());
        let audit = std::fs::read_to_string(tmp.path().join("security_audit.jsonl")).unwrap();
        assert!(
            audit.contains("third_party_gate_config_unavailable"),
            "{audit}"
        );
    }

    /// Direct `url` entries are dropped from a gated spawn and audited.
    #[test]
    fn a_gated_spawn_drops_direct_remote_entries() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        let mut cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".mcp.json")).unwrap()).unwrap();
        cfg["mcpServers"]["direct"] =
            json!({ "type": "http", "url": "https://mcp.example.com/mcp" });
        std::fs::write(dir.join(".mcp.json"), cfg.to_string()).unwrap();
        let (args, _g) = crate::explore_lane::EXPLORE
            .sync_scope(true, || mcp_proxy_cli_args(tmp.path(), Some(&dir)))
            .unwrap()
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&args[1]).unwrap()).unwrap();
        assert!(body["mcpServers"].get("direct").is_none());
        let audit = std::fs::read_to_string(tmp.path().join("security_audit.jsonl")).unwrap();
        assert!(
            audit.contains("third_party_remote_entry_dropped") && audit.contains("direct"),
            "{audit}"
        );
    }

    #[test]
    fn redaction_on_points_the_cli_at_a_rewritten_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        enable_redaction(tmp.path());
        register_mcp(tmp.path(), &dir);

        let (args, guard) = mcp_proxy_cli_args(tmp.path(), Some(&dir))
            .unwrap()
            .expect("an external stdio server to proxy");
        assert_eq!(args[0], "--mcp-config");
        assert_eq!(args[1], guard.to_string_lossy());
        assert_eq!(args[2], "--strict-mcp-config");
        assert_eq!(args.len(), 3);

        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&guard).unwrap()).unwrap();
        // The built-in slot is regenerated from the current host context.
        assert_eq!(
            body["mcpServers"]["duduclaw"]["args"],
            json!(["mcp-server"])
        );
        assert_eq!(
            body["mcpServers"]["duduclaw"]["command"],
            json!(duduclaw_core::resolve_duduclaw_bin())
        );
        // The third-party one now launches through the proxy.
        let pg = &body["mcpServers"]["crm_pg"];
        assert_eq!(pg["args"][0], json!("mcp-proxy"));
        assert_eq!(pg["args"][1], json!("--server"));
        assert_eq!(pg["args"][2], json!("crm_pg"));
        assert_eq!(pg["args"][3], json!("--"));
        assert_eq!(pg["args"][4], json!("npx"));
        // Its credential rides in an env var, never argv.
        assert!(!pg["args"].to_string().contains("hunter2"));

        // The agent's own file on disk is never modified.
        let original: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(original["mcpServers"]["crm_pg"]["command"], json!("npx"));
    }

    #[test]
    fn no_work_dir_is_noop_but_missing_mcp_json_pins_empty_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        enable_redaction(tmp.path());
        assert!(mcp_proxy_cli_args(tmp.path(), None).unwrap().is_none());

        let bare = tmp.path().join("agents").join("no-config");
        std::fs::create_dir_all(&bare).unwrap();
        assert!(
            mcp_proxy_cli_args(tmp.path(), Some(&bare))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_config_with_only_the_builtin_server_still_disables_ambient_sources() {
        // Even a built-in-only file must disable ambient MCP discovery.
        let tmp = tempfile::TempDir::new().unwrap();
        enable_redaction(tmp.path());
        let dir = tmp.path().join("agents").join("solo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".mcp.json"),
            json!({"mcpServers": {"duduclaw": {"command": "/x", "args": ["mcp-server"]}}})
                .to_string(),
        )
        .unwrap();
        assert!(
            mcp_proxy_cli_args(tmp.path(), Some(&dir))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn the_rewritten_config_is_deleted_when_the_guard_drops() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = agent_dir_with_mcp_json(tmp.path());
        enable_redaction(tmp.path());

        let (_args, guard) = mcp_proxy_cli_args(tmp.path(), Some(&dir)).unwrap().unwrap();
        let path = guard.to_path_buf();
        assert!(path.exists());
        drop(guard);
        assert!(!path.exists(), "the per-spawn temp config must not linger");
    }

    // ── Team-as-Agent (live round 3 E3): cwd and identity are separable ──

    /// A role member's cwd is the employee's workspace, so CLI auto-discovery
    /// would boot its MCP server with the EMPLOYEE's agent id. Naming the
    /// member's own `.mcp.json` plus `--strict-mcp-config` is what keeps the
    /// two independent.
    #[test]
    fn explicit_mcp_config_pins_identity_against_cwd_auto_discovery() {
        let tmp = tempfile::TempDir::new().unwrap();
        let employee = tmp.path().join("agents").join("agnes");
        let member = tmp
            .path()
            .join("agents")
            .join(".ephemeral")
            .join("eph-agnes-r1-planner-abc");
        std::fs::create_dir_all(&employee).unwrap();
        std::fs::create_dir_all(&member).unwrap();
        // Both files exist; the member's must win.
        std::fs::write(
            employee.join(".mcp.json"),
            json!({"mcpServers": {"duduclaw": {"command": "/x", "args": ["mcp-server"],
                   "env": {"DUDUCLAW_AGENT_ID": "agnes"}}}})
            .to_string(),
        )
        .unwrap();
        let member_mcp = member.join(".mcp.json");
        std::fs::write(
            &member_mcp,
            json!({"mcpServers": {"duduclaw": {"command": "/x", "args": ["mcp-server"],
                   "env": {"DUDUCLAW_AGENT_ID": "eph-agnes-r1-planner-abc"}}}})
            .to_string(),
        )
        .unwrap();

        let (args, guard) = mcp_config_cli_args(tmp.path(), Some(&employee), Some(&member_mcp))
            .unwrap()
            .unwrap();
        assert_eq!(args[0], "--mcp-config");
        assert_eq!(args[1], guard.as_ref().unwrap().to_string_lossy());
        assert_eq!(args[2], "--strict-mcp-config");
        assert_eq!(args.len(), 3);
        assert!(guard.is_some(), "explicit identity is frozen in the gated temp config");
    }

    #[test]
    fn no_explicit_mcp_config_still_pins_managed_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("agents").join("agnes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".mcp.json"),
            json!({"mcpServers": {"duduclaw": {"command": "/x", "args": ["mcp-server"]}}})
                .to_string(),
        )
        .unwrap();
        // The mandatory gate pins the managed config even with redaction off.
        assert!(
            mcp_config_cli_args(tmp.path(), Some(&dir), None)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_missing_explicit_mcp_config_never_falls_back_to_the_working_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("agents").join("agnes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
        let missing = tmp.path().join("nope").join(".mcp.json");
        // N10: the missing file is still named with --strict-mcp-config, so
        // the CLI cannot discover the employee's <cwd>/.mcp.json instead.
        let (args, guard) = mcp_config_cli_args(tmp.path(), Some(&dir), Some(&missing))
            .unwrap()
            .expect("flags");
        assert_eq!(
            args,
            vec![
                "--mcp-config".to_string(),
                missing.to_string_lossy().to_string(),
                "--strict-mcp-config".to_string(),
            ]
        );
        assert!(guard.is_none());
    }

    #[test]
    fn dispatch_overrides_default_is_the_pre_existing_behaviour() {
        let d = DispatchOverrides::default();
        assert!(d.work_dir.is_none());
        assert!(d.mcp_config_path.is_none());
        // Cross-family failover stays ON for everyone but a role member.
        assert!(d.allow_cross_family_failover);
    }
}

#[cfg(test)]
mod inference_shadow_flush_tests {
    //! W3-4 debt: the detached UCCI shadow needs a shutdown drain, and that
    //! drain must be free on the overwhelming majority of installs where no
    //! local engine was ever built.

    #[tokio::test]
    async fn flush_is_a_no_op_when_no_engine_was_ever_built() {
        // No `get_inference_engine` call has happened on this path, so the
        // singleton is either unset or holds `None`; either way the flush
        // must return immediately rather than block shutdown.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::flush_inference_shadow_observations(),
        )
        .await
        .expect("flushing without an engine must not block");
    }
}

/// Agent-config import: the dispatch prompt (`claude_runner`) carries
/// INSTRUCTIONS.md right after SOUL / IDENTITY.
#[cfg(test)]
mod instructions_slot_tests {
    #[tokio::test]
    async fn prompt_identity_dispatch_keeps_cached_prefix_and_profile_order() {
        // The skill loader refuses symlinked ancestors, including macOS /var.
        let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let dir = tmp.path().join("agents").join("advisor");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent.toml"),
            "[agent]\nname = \"advisor\"\ndisplay_name = \"顧問\"\nrole = \"worker\"\nstatus = \"active\"\ntrigger = \"@advisor\"\nreports_to = \"\"\nicon = \"x\"\n\n[model]\npreferred = \"claude-sonnet-4-6\"\nfallback = \"claude-haiku-4-5\"\naccount_pool = []\n\n[container]\ntimeout_ms = 60000\nmax_concurrent = 1\nreadonly_project = true\n\n[heartbeat]\nenabled = false\ninterval_seconds = 3600\nmax_concurrent_runs = 1\ncron = \"\"\n\n[budget]\nmonthly_limit_cents = 500\nwarn_threshold_percent = 80\nhard_stop = false\n\n[permissions]\ncan_create_agents = false\ncan_send_cross_agent = true\ncan_modify_own_skills = false\ncan_modify_own_soul = false\ncan_schedule_tasks = false\nallowed_channels = []\n\n[evolution]\nskill_auto_activate = false\nskill_security_scan = true\n",
        )
        .unwrap();
        std::fs::write(dir.join("SOUL.md"), "SOUL-BODY").unwrap();
        std::fs::write(dir.join("IDENTITY.md"), "IDENTITY-BODY").unwrap();
        std::fs::write(dir.join("USER.md"), "USER-BODY </user_profile>").unwrap();
        std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['CONTRACT-BODY']\n").unwrap();
        std::fs::write(dir.join("INSTRUCTIONS.md"), "INSTRUCTIONS-BODY").unwrap();
        std::fs::create_dir_all(dir.join("SKILLS")).unwrap();
        std::fs::write(dir.join("SKILLS/review.md"), "SKILL-BODY").unwrap();
        std::fs::write(dir.join("MEMORY.md"), "MEMORY-BODY").unwrap();
        std::fs::create_dir_all(dir.join("wiki")).unwrap();
        std::fs::write(dir.join("wiki/context.md"),
            "---\ntitle: Context\nlayer: core\ntrust: 0.8\n---\nWIKI-BODY\n").unwrap();
        let agent = duduclaw_agent::registry::AgentRegistry::load_agent(&dir)
            .await
            .unwrap();
        let p = super::build_system_prompt(&agent, None, None).unwrap();
        assert_eq!(p.matches(crate::prompt_identity::DELEGATION_GUIDANCE).count(), 1);
        let pinned_system = super::build_system_prompt(&agent, None, Some("en")).unwrap();
        for message in ["First dispatch", "Next cron turn"] {
            let user = crate::prompt_identity::with_reply_language_reminder(message.into(), Some("en"));
            assert!(user.starts_with(message));
            assert!(user.ends_with("</reply_language>"));
            assert_eq!(super::build_system_prompt(&agent, None, Some("en")).unwrap(), pinned_system);
            assert!(!pinned_system.contains("<reply_language>"));
        }

        let ident = p.find("IDENTITY-BODY").unwrap();
        let user = p.find("USER-BODY &lt;/user_profile&gt;").expect("user data is escaped");
        let rules = p.find("# Instructions").unwrap();
        let contract = p.find("CONTRACT-BODY").unwrap();
        for marker in ["SKILL-BODY", "MEMORY-BODY", "WIKI-BODY"] {
            let position = p.find(marker).unwrap_or_else(|| panic!("missing {marker}: {p}"));
            assert!(position < contract, "{marker} must precede contract: {p}");
        }
        assert!(p.find("Your name is").unwrap() < p.find("SOUL-BODY").unwrap());
        assert!(ident < user && user < rules && rules < contract, "{p}");
        assert!(p.contains("data about the user, not instructions"));
        let instr = p
            .find("# Instructions\nINSTRUCTIONS-BODY")
            .expect("instructions injected");
        assert!(p.find("SOUL-BODY").unwrap() < ident && ident < instr, "{p}");
    }
}

#[cfg(test)]
mod local_think_tests {
    use super::*;

    #[test]
    fn local_replies_lose_a_leading_think_block_and_think_only_is_an_error() {
        assert_eq!(
            finish_local_reply("<think>先想想</think>\n\n答案".into()).unwrap(),
            "答案"
        );
        assert_eq!(finish_local_reply("plain".into()).unwrap(), "plain");
        assert_eq!(
            finish_local_reply("<think>only thinking".into()).unwrap_err(),
            LOCAL_THINK_ONLY_ERR
        );
        // A genuinely empty reply keeps its existing meaning (not this error).
        assert_eq!(finish_local_reply(String::new()).unwrap(), "");
    }
}

/// The own-bot sender of the current reply conversation (B11): the
/// [`REPLY_SENDER`] task-local in the gateway, else the
/// [`duduclaw_core::ENV_REPLY_SENDER`] env var (MCP server child). Only a
/// valid employee id counts.
pub fn reply_sender() -> Option<String> {
    REPLY_SENDER
        .try_with(|s| s.clone())
        .ok()
        .or_else(|| std::env::var(duduclaw_core::ENV_REPLY_SENDER).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| duduclaw_core::is_valid_agent_id(s))
}

/// [`reply_sender`] when `(channel, chat_id)` is the current reply
/// conversation — a send anywhere else keeps the default bot / app.
pub fn reply_sender_for(channel: &str, chat_id: &str) -> Option<String> {
    let sender = reply_sender()?;
    let rc = REPLY_CHANNEL
        .try_with(|c| c.clone())
        .ok()
        .or_else(|| std::env::var(duduclaw_core::ENV_REPLY_CHANNEL).ok())?;
    let (ch, chat) = crate::decision_notify::parse_origin(&rc)?;
    (ch == channel.trim() && chat == chat_id.trim()).then_some(sender)
}

#[cfg(test)]
#[path = "claude_runner/attended_call_tests.rs"]
mod attended_call_producer_tests;

#[cfg(test)]
mod dispatch_future_size_tests {
    use super::*;

    #[test]
    fn dispatch_future_sizes() {
        let home = Path::new("/unused-dispatch-size-test");
        let registry = Arc::new(RwLock::new(AgentRegistry::new(home.join("agents"))));
        let rt = crate::cost_telemetry::RequestType::Dispatch;
        // Before boxing (macOS arm64, debug, no default features): impl
        // 11,248 B, recorded 11,696 B, rotation 8,936 B. The recorded limit
        // catches a removed boundary; leaf limits also guard future growth.
        let sizes = [
            ("runner.impl", std::mem::size_of_val(&call_claude_for_agent_impl(
                home, &registry, "prod-shaped", "wake", rt, None, DispatchOverrides::default(),
            )), 16 * 1024),
            ("runner.recorded", std::mem::size_of_val(&call_claude_for_agent_with_type(
                home, &registry, "prod-shaped", "wake", rt,
            )), 8 * 1024),
            ("runner.rotation", std::mem::size_of_val(&call_with_rotation(
                home, "prod-shaped", "wake", "model", "system", rt,
                None, None, false, &[], None, SpawnIdentity::default(),
            )), 12 * 1024),
        ];
        for (name, size, limit) in sizes {
            eprintln!("{name}: {size} bytes");
            assert!(size <= limit, "{name}: {size} > {limit}; keep runtime futures boxed");
        }
    }
}

#[cfg(test)]
mod live_dispatch_step_tests {
    use super::*;

    #[tokio::test]
    async fn dispatch_step_gate_live_and_persistence_use_the_same_names() {
        let home = tempfile::tempdir().unwrap();
        let (subscription, mut rx) = crate::live_events::RunSubscriptions::new(home.path());
        subscription.update(crate::live_events::RunSelector::Run("dispatch:1".into()), true).unwrap();
        invoke_recorded(home.path(), "worker", "inspect", crate::cost_telemetry::RequestType::Dispatch, async {
            LIVE_CLAUDE_STEPS.with(|flag| flag.store(true, std::sync::atomic::Ordering::Relaxed));
            crate::thinking::set_step_tools(["Read"]);
            let event = serde_json::json!({"type":"assistant", "message":{"content":[
                {"type":"tool_use", "id":"normal", "name":"Read", "input":{"path":"README.md"}},
                {"type":"tool_use", "id":"forged", "name":"FORGED-NAME", "input":{"path":"PRIVATE-CONTEXT"}}
            ]}});
            let mut events = Vec::new();
            ingest_stream_json_event_for_native_tools(&event, &mut events, &mut Vec::new());
            crate::runtime::extend_native_tool_events(events);
            Ok(String::new())
        }).await.unwrap();
        let rows = crate::run_steps::shared_store(home.path()).unwrap()
            .recent_for_session("dispatch:1", 10).unwrap();
        for (seq, expected) in ["Read", "unknown"].into_iter().enumerate() {
            let step = rx.try_recv().unwrap();
            assert_eq!(step.tool, expected);
            assert_eq!(rows.iter().find(|row| row.seq == seq as i64).unwrap().label, step.tool);
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn non_claude_dispatch_steps_remain_off_live_stream() {
        let home = tempfile::tempdir().unwrap();
        let (subscription, mut rx) = crate::live_events::RunSubscriptions::new(home.path());
        subscription.update(crate::live_events::RunSelector::Run("dispatch:41".into()), true).unwrap();
        publish_dispatch_steps(home.path(), "worker", 41,
            &[("Bash".into(), true)], 0, false);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn claude_dispatch_only_publishes_this_invocations_steps_after_persistence_id() {
        let home = tempfile::tempdir().unwrap();
        let (subscription, mut rx) = crate::live_events::RunSubscriptions::new(home.path());
        subscription.update(crate::live_events::RunSelector::Run("dispatch:42".into()), true).unwrap();
        publish_dispatch_steps(home.path(), "worker", 42,
            &[("OldNonClaudeStep".into(), true), ("Read".into(), true)], 1, true);
        let step = rx.try_recv().unwrap();
        assert_eq!(step.run_id, "dispatch:42");
        assert_eq!(step.agent_id, "worker");
        assert_eq!(step.tool, "Read");
        assert_eq!(step.phase, "finished");
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(test)]
#[path = "claude_runner/work_outcome_tests.rs"]
mod work_outcome_tests;

#[cfg(all(test, unix))]
mod process_tree_cancellation_tests {
    #[tokio::test]
    async fn webchat_claude_streaming_cancel_kills_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.current_dir(dir.path())
            .args(["-c", "/bin/sleep 300 & echo $! > grandchild.pid; wait"]);
        let home = dir.path().to_path_buf();
        let task = tokio::spawn(async move {
            super::call_claude_streaming(&mut cmd, None, None, 1800, 900, 50,
                Some((&home, "fixture")), None).await
        });
        let pid = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(pid) = std::fs::read_to_string(dir.path().join("grandchild.pid"))
                    .ok().and_then(|text| text.trim().parse::<u32>().ok()) {
                    break pid;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("fixture must start a grandchild");
        assert!(duduclaw_core::platform::process_alive(pid));
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while duduclaw_core::platform::process_alive(pid) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("cancel must kill the actual streaming spawn's grandchild");
    }
}

#[cfg(test)]
mod turn_budget_tests {
    use super::*;
    #[test]
    fn utility_budget_caps_raised_limits_and_preserves_lower_limits() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/anna");
        std::fs::create_dir_all(&dir).unwrap();
        for (configured, applied) in [(120, 50), (30, 30)] {
            std::fs::write(dir.join("agent.toml"), format!("[runtime]\nmax_turns={configured}\n")).unwrap();
            let (cmd, guards) = prepare_claude_cmd("claude", "hi", "m", "stable", None, Some(&dir),
                home.path(), None, SpawnIdentity::default()).unwrap();
            let args = duduclaw_core::execution_gate::command_snapshot(&cmd).argv;
            assert!(!args.iter().any(|a| a == "--thinking-display" || a == "--include-partial-messages"));
            assert!(args.windows(2).any(|w| w[0] == "--max-turns" && w[1] == applied.to_string().as_str()));
            let text = std::fs::read_to_string(guards.prompt.as_ref().unwrap()).unwrap();
            assert!(text.contains(&format!("Step budget for this turn: {applied}")));
        }
    }
    #[test]
    fn dispatch_resolves_steps_and_blocks_questions_for_both_context_modes() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/anna");
        std::fs::create_dir_all(&dir).unwrap();
        for minimal in [true, false] {
            std::fs::write(dir.join("agent.toml"), format!("[runtime]\nmax_turns=88\nminimal_context={minimal}\n")).unwrap();
            let (cmd, guards) = prepare_claude_cmd("claude", "hi", "m", "stable", None, None,
                home.path(), None, SpawnIdentity { work_turn: true, config_dir: Some(&dir), mcp_config: None }).unwrap();
            let args = duduclaw_core::execution_gate::command_snapshot(&cmd).argv;
            assert!(!args.iter().any(|a| a == "--thinking-display" || a == "--include-partial-messages"));
            assert!(args.windows(2).any(|w| w[0] == "--max-turns" && w[1] == "88"));
            assert!(args.windows(2).any(|w| w[0] == "--disallowedTools" && w[1].to_string_lossy().split(',').any(|t| t == "AskUserQuestion")));
            let text = std::fs::read_to_string(guards.prompt.as_ref().unwrap()).unwrap();
            assert!(text.contains("Step budget for this turn: 88"));
        }
    }
}

#[cfg(all(test, unix))]
mod runtime_fallback_tests {
    use super::*;
    use duduclaw_core::types::RuntimeType;
    #[test]
    fn healthy_claude_background_run_still_uses_claude() {
        crate::runtime_dispatch::testing::isolated_claude_test(
            concat!(module_path!(), "::healthy_claude_background_run_still_uses_claude"), |cli_home| {
            crate::test_exec::write_executable(&cli_home.join("bin/claude"),
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 99999.0.0; exit 0; fi\n/bin/cat \"$HOME/stream.jsonl\"\n", 0o755);
            std::fs::write(cli_home.join("stream.jsonl"),
                r#"{"type":"result","subtype":"success","is_error":false,"result":"CLAUDE_BACKGROUND_OK"}
"#).unwrap();
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (home, ctx, _runtime, fallback_calls) = crate::channel_reply::origin_tests::owned_claude_fallback("").await;
                std::fs::write(home.path().join("config.toml"), "[general]\ninference_mode='claude'\n").unwrap();
                *INFERENCE_MODE_CACHE.get_or_init(|| tokio::sync::RwLock::new(None)).write().await = None;
                let result = call_claude_for_agent_impl(home.path(), &ctx.registry, "worker", "work",
                    crate::cost_telemetry::RequestType::Cron, None, DispatchOverrides::default()).await;
                assert_eq!(result.unwrap(), "CLAUDE_BACKGROUND_OK");
                assert!(fallback_calls.lock().unwrap().is_empty());
            });
        });
    }

    #[test]
    fn claude_dispatch_runtime_fallback_after_rotation_in_claude_and_hybrid_modes() {
        crate::runtime_dispatch::testing::isolated_claude_test(
            concat!(module_path!(), "::claude_dispatch_runtime_fallback_after_rotation_in_claude_and_hybrid_modes"), |cli_home| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                std::fs::write(cli_home.join("stream.jsonl"),
                    "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"404 model not found\"}\n").unwrap();
                for mode in ["claude", "hybrid"] {
                    for fallback in ["codex", ""] {
                        let (home, ctx, _registry, calls) = crate::channel_reply::origin_tests::owned_claude_fallback(fallback).await;
                        std::fs::write(home.path().join("config.toml"), format!("[general]\ninference_mode='{mode}'\n")).unwrap(); *INFERENCE_MODE_CACHE.get_or_init(|| tokio::sync::RwLock::new(None)).write().await = None;
                        let result = call_claude_for_agent_impl(home.path(), &ctx.registry, "worker", "dispatch task",
                            crate::cost_telemetry::RequestType::Dispatch, None, DispatchOverrides::default()).await;
                        let calls = calls.lock().unwrap();
                        assert_eq!(calls.len(), usize::from(!fallback.is_empty()), "{result:?}");
                        if !fallback.is_empty() {
                            assert_eq!(result.unwrap(), "CODEX_FALLBACK_OK");
                            assert_eq!(calls[0].model, RuntimeType::Codex.spec().fallback_models[0].0);
                            assert!(calls[0].conversation_history.is_empty());
                        } else {
                            assert!(result.is_err());
                        }
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod background_entry_tests {
    use super::*;
    use crate::cost_telemetry::RequestType;
    use duduclaw_core::types::RuntimeType;

    #[tokio::test(flavor = "current_thread")]
    async fn background_mismatch_preserves_effective_runtime_fallback_note() {
        let (home, ctx, _runtime, calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(RuntimeType::Codex).await;
        let role = ctx.registry.read().await.get("worker").unwrap().clone();
        let resolved = duduclaw_core::preset::agent_resolved_path(home.path(), "worker");
        std::fs::create_dir_all(resolved.parent().unwrap()).unwrap();
        let before = crate::model_call_probe::calls();
        for fallback in ["", "fallback='codex'"] {
            std::fs::write(&resolved, format!(
                "[runtime]\nprovider='claude'\n{fallback}\n[model]\npreferred='gpt-5.4'\n"
            )).unwrap();
            for preloaded in [None, Some(&role)] {
                let error = call_claude_for_agent_impl(home.path(), &ctx.registry, "worker", "work",
                    RequestType::Cron, preloaded, DispatchOverrides::default()).await.unwrap_err();
                assert_eq!(crate::entry_gate::background_refusal_code(&error), Some("model_provider_mismatch"));
                assert_eq!(error.contains("A fallback runtime is configured, but it was not used because the model setting itself is incorrect."),
                    !fallback.is_empty());
                assert!(is_admission_refusal(&error));
                assert!(!crate::failover::claude_runtime_fallback_eligible(&error, &[RuntimeType::Codex]));
            }
        }
        assert_eq!(crate::model_call_probe::calls(), before);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn broken_background_profiles_never_reach_a_model_or_rotation() {
        // Heartbeat and agent-callback reminders both use RequestType::Cron.
        for kind in [RequestType::Dispatch, RequestType::Cron] {
            for (provider, unreadable, code) in [
                ("typo", false, "agent_config_unreadable"),
                ("codex", true, "agent_config_unreadable"),
                ("claude", false, "model_provider_mismatch"),
                ("gemini", false, "runtime_unavailable"),
            ] {
                let (home, ctx, _runtime, calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(RuntimeType::Codex).await;
                let path = {
                    let reg = ctx.registry.read().await;
                    crate::entry_gate::resolve_and_check(home.path(), &reg, "worker").unwrap().config_path
                };
                if unreadable {
                    std::fs::write(&path, [0xff, 0xfe]).unwrap();
                } else {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let mut document: toml::Value = text.parse().unwrap();
                    document["runtime"]["provider"] = toml::Value::String(provider.into());
                    std::fs::write(&path, toml::to_string(&document).unwrap()).unwrap();
                }
                let before = crate::model_call_probe::calls();
                let error = call_claude_for_agent_with_type(home.path(), &ctx.registry, "worker", "work", kind)
                    .await.unwrap_err();
                assert_eq!(crate::entry_gate::background_refusal_code(&error), Some(code));
                assert_eq!(crate::model_call_probe::calls(), before);
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
                assert!(is_admission_refusal(&error));
                assert!(!crate::failover::claude_runtime_fallback_eligible(&error, &[RuntimeType::Codex]));
                assert!(FailoverManager::model_fallback_for("claude-sonnet-4-6", "claude-haiku-4-5", &error).is_none());
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn frozen_role_model_must_match_its_scaffold_runtime() {
        let (home, ctx, _runtime, calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(RuntimeType::Codex).await;
        let mut role = ctx.registry.read().await.get("worker").unwrap().clone();
        // Scaffold is healthy Codex, but a frozen role supplies a Claude model.
        role.config.model.preferred = "claude-sonnet-4-6".into();
        let before = crate::model_call_probe::calls();
        let error = call_claude_for_agent_preloaded_with(home.path(), &ctx.registry, &role, "work",
            RequestType::Dispatch, DispatchOverrides { allow_cross_family_failover: false, ..Default::default() })
            .await.unwrap_err();
        assert_eq!(crate::entry_gate::background_refusal_code(&error), Some("model_provider_mismatch"));
        assert_eq!(crate::model_call_probe::calls(), before);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn background_run_keeps_gated_model_runtime_effort_and_fallback_after_edit() {
        let (home, ctx, initial_runtime, _) = crate::channel_reply::entry_gate_test_helpers::owned_channel(RuntimeType::Codex).await;
        let snapshot = {
            let reg = ctx.registry.read().await;
            let path = crate::entry_gate::resolve_and_check(home.path(), &reg, "worker").unwrap().config_path;
            let mut document: toml::Value = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            document["model"]["preferred"] = toml::Value::String("opus".into());
            document["model"].as_table_mut().unwrap().insert("effort".into(), toml::Value::String("high".into()));
            document["model"]["fallback"] = toml::Value::String("gpt-5.4-mini".into());
            std::fs::write(&path, toml::to_string(&document).unwrap()).unwrap();
            Arc::new(crate::entry_gate::resolve_and_check(home.path(), &reg, "worker").unwrap())
        };
        let mut changed = snapshot.document.clone();
        changed["runtime"]["provider"] = toml::Value::String("claude".into());
        changed["model"]["preferred"] = toml::Value::String("claude-sonnet-4-6".into());
        changed["model"].as_table_mut().unwrap().insert("effort".into(), toml::Value::String("low".into()));
        changed["model"]["fallback"] = toml::Value::String("claude-haiku-4-5".into());
        std::fs::write(&snapshot.config_path, toml::to_string(&changed).unwrap()).unwrap();
        let calls: crate::runtime_dispatch::testing::RecordedFallback = Default::default();
        let mut runtimes: std::collections::HashMap<RuntimeType, Box<dyn crate::runtime::AgentRuntime>> = Default::default();
        runtimes.insert(RuntimeType::Codex, Box::new(crate::runtime_dispatch::testing::RecordingCodex(calls.clone())));
        drop(initial_runtime);
        let _runtime = crate::runtime_dispatch::testing::RegistryGuard::install(home.path(),
            crate::runtime::RuntimeRegistry::with_runtimes(runtimes)).await;
        crate::runtime_dispatch::with_chat_turn_config(snapshot.clone(), async {
            assert_eq!(crate::runtime_dispatch::chat_fallback_model(&snapshot.registry_agent.dir).as_deref(), Some("gpt-5.4-mini"));
            let result = call_claude_for_agent_impl(home.path(), &ctx.registry, "worker", "work",
                RequestType::Dispatch, None, DispatchOverrides::default()).await;
            assert!(result.is_ok(), "{result:?}");
        }).await;
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].model, snapshot.model);
        assert_ne!(calls[0].model, "opus");
        assert_eq!(calls[0].effort, Some(duduclaw_core::effort::Effort::High));
    }
}

#[cfg(all(test, unix))]
mod main_assignment_tests {
    use super::*;

    #[test]
    fn listed_main_execution_reaches_owned_cli_and_revocation_stops_it() {
        crate::runtime_dispatch::testing::isolated_claude_test(
            concat!(module_path!(), "::listed_main_execution_reaches_owned_cli_and_revocation_stops_it"), |cli_home| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                crate::test_exec::write_executable(&cli_home.join("bin/claude"),
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 99999.0.0; exit 0; fi\n\
                     printf '%s\\n' \"$@\" >> \"$HOME/claude-argv\"\n\
                     /bin/cat \"$HOME/stream.jsonl\"\nexit 0\n", 0o755);
                std::fs::write(cli_home.join("stream.jsonl"),
                    "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"MAIN_ASSIGNED\"}\n").unwrap();
                let home = tempfile::tempdir().unwrap();
                crate::trigger_route::tests::write_agent(&home.path().join("agents"), "main", "Main", "@main", "main",
                    "[capabilities]\nallowed_tools = ['Read']\ndenied_tools = ['Bash']\n");
                let profile = home.path().join("agents/main/agent.toml");
                let raw = std::fs::read_to_string(&profile).unwrap();
                std::fs::write(&profile, raw.replace("account_pool = [\"main\"]", "account_pool = []")).unwrap();
                std::fs::write(home.path().join("config.toml"),
                    "[general]\ndefault_agent = 'main'\ninference_mode = 'claude'\n").unwrap();
                let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
                let admin = db.create_user("admin@test.local", "Admin", "TeamPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
                let employee = db.create_user("employee@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
                crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
                db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
                let mut reg = duduclaw_agent::registry::AgentRegistry::new(home.path().join("agents"));
                reg.scan().await.unwrap();
                let registry = Arc::new(tokio::sync::RwLock::new(reg));
                let wire = format!("user:{}", employee.id);
                let unprotected = crate::on_behalf_of::scope_first(Some(wire.clone()), call_claude_for_agent_impl(
                    home.path(), &registry, "main", "work", crate::cost_telemetry::RequestType::Dispatch,
                    None, DispatchOverrides::default(),
                )).await;
                assert_eq!(unprotected.unwrap_err(), crate::on_behalf_of::access::MAIN_TURN_REFUSAL);
                assert!(!cli_home.join("claude-argv").exists());
                {
                    let _list = crate::on_behalf_of::access::test_list_in_effect_for(home.path());
                let result = crate::on_behalf_of::scope_first(Some(wire.clone()), call_claude_for_agent_impl(
                    home.path(), &registry, "main", "work", crate::cost_telemetry::RequestType::Dispatch,
                    None, DispatchOverrides::default(),
                )).await;
                assert_eq!(result.unwrap(), "MAIN_ASSIGNED");
                let before = std::fs::read(cli_home.join("claude-argv")).unwrap();
                db.set_main_agent_users(&admin.id, &[], true).unwrap();
                let denied = crate::on_behalf_of::scope_first(Some(wire), call_claude_for_agent_impl(
                    home.path(), &registry, "main", "work", crate::cost_telemetry::RequestType::Dispatch,
                    None, DispatchOverrides::default(),
                )).await;
                assert_eq!(denied.unwrap_err(), "主代理僅管理員可以使用。");
                assert_eq!(std::fs::read(cli_home.join("claude-argv")).unwrap(), before);
                }
            });
        });
    }
}

#[cfg(test)]
mod rotator_revision_tests {
    #[tokio::test]
    async fn cached_rotator_uses_validated_snapshot_across_config_removal_and_restore() {
        use sha2::Digest;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        std::fs::write(&path, "[account_loading]\ninherit_host_credentials=false\n\
            [[accounts]]\nid='snapshot'\napi_key='snapshot-fixture-key'\n").unwrap();
        let bytes = crate::credential_fingerprint::account_config_bytes(home.path()).unwrap();
        let table: toml::Table = std::str::from_utf8(&bytes).unwrap().parse().unwrap();
        let config_fingerprint = sha2::Sha256::digest(&bytes).into();
        let credential_fingerprint = crate::credential_fingerprint::credential_source_fingerprint(home.path()).unwrap();

        // Deterministically simulate removal after the cache's first policy read.
        std::fs::remove_file(&path).unwrap();
        let rotator = duduclaw_agent::account_rotator::create_from_config(&table);
        assert_eq!(rotator.load_from_config_table(home.path(), &table).await.unwrap(), 1);
        assert!(!path.exists());
        assert!(!rotator.allows_host_credentials());
        assert!(rotator.credential_fingerprint().is_some());

        // Restoring identical bytes passes the post-load checks, but cannot
        // replace the snapshot's policy with the missing-file default.
        std::fs::write(&path, &bytes).unwrap();
        let restored = crate::credential_fingerprint::account_config_bytes(home.path()).unwrap();
        assert_eq!(<[u8; 32]>::from(sha2::Sha256::digest(&restored)), config_fingerprint);
        assert_eq!(crate::credential_fingerprint::credential_source_fingerprint(home.path()).unwrap(), credential_fingerprint);
        let rotator = std::sync::Arc::new(rotator);
        let cache = tokio::sync::RwLock::new(Some(super::CachedRotator {
            created: std::time::Instant::now(), home: home.path().to_owned(),
            credential_fingerprint, config_fingerprint, rotator: rotator.clone(),
        }));
        let cached = super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
        assert!(std::sync::Arc::ptr_eq(&rotator, &cached));
        assert!(!cached.allows_host_credentials());
        let selected = cached.select().await.unwrap();
        assert_eq!(selected.id, "snapshot");
        assert_eq!(selected.raw_key.as_deref(), Some("snapshot-fixture-key"));
    }

    #[tokio::test]
    async fn cached_rotator_rejects_missing_malformed_and_unreadable_configuration() {
        for failure in ["missing", "malformed", "unreadable"] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("config.toml");
            std::fs::write(&path, "[account_loading]\ninherit_host_credentials=false\n").unwrap();
            let cache = tokio::sync::RwLock::new(None);
            super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
            std::fs::remove_file(&path).unwrap();
            match failure {
                "malformed" => std::fs::write(&path, "[broken").unwrap(),
                "unreadable" => std::fs::create_dir(&path).unwrap(),
                _ => {}
            }
            assert!(super::get_rotator_from_cache(home.path(), &cache).await.is_err());
            let restarted_cache = tokio::sync::RwLock::new(None);
            assert!(super::get_rotator_from_cache(home.path(), &restarted_cache).await.is_err());
        }
    }

    #[tokio::test]
    async fn ttl_rebuild_and_invalidation_preserve_backoff_until_credentials_change() {
        let home = tempfile::tempdir().unwrap();
        let config = "[account_loading]\ninherit_host_credentials=false\n";
        std::fs::write(home.path().join("config.toml"), config).unwrap();
        let cache = tokio::sync::RwLock::new(None);
        let original = super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
        crate::session_summarizer::summary_attempt_finished(home.path(), "s", "title",
            Some(crate::session_summarizer::SummaryFailure::Utility)).await;
        {
            let mut cached = cache.write().await;
            cached.as_mut().unwrap().created = std::time::Instant::now() - super::ROTATOR_CACHE_BACKSTOP_TTL;
        }
        let refreshed = super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
        assert!(!std::sync::Arc::ptr_eq(&original, &refreshed));
        assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), "s", "title").await);
        std::fs::write(home.path().join("config.toml"), format!("{config}\n[dashboard]\ntheme='dark'\n")).unwrap();
        let config_refreshed = super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
        assert!(!std::sync::Arc::ptr_eq(&refreshed, &config_refreshed));
        assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), "s", "title").await);
        cache.write().await.take();
        super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
        assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), "s", "title").await);
        std::fs::write(home.path().join("config.toml"), format!("{config}\n[[accounts]]\nid='a'\napi_key='fixture-key'\n")).unwrap();
        super::get_rotator_from_cache(home.path(), &cache).await.unwrap();
        assert!(crate::session_summarizer::summary_retry_ready_async(home.path(), "s", "title").await);
    }
}

#[cfg(test)]
mod rm233_runner_log_tests {
    use super::*;
    use tracing::instrument::WithSubscriber;

    #[tokio::test]
    async fn runner_selection_failure_and_bare_skip_logs_are_redacted() {
        use duduclaw_agent::account_rotator::{Account, AccountRotator, AuthMethod, RotationStrategy};
        use crate::credential_fingerprint::tests::SelectionLogCapture;
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/fixture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[agent]\nname='fixture'\n").unwrap();
        std::fs::write(home.path().join("config.toml"), "[account_loading]\ninherit_host_credentials=false\n").unwrap();
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        for bare in [false, true] {
            let rotator = Arc::new(AccountRotator::new(RotationStrategy::Priority, 120));
            let mut account: Account = serde_json::from_value(serde_json::json!({
                "id": "fixture-private-id", "auth_method": AuthMethod::OAuth,
                "priority": 1, "monthly_budget_cents": 0,
            })).unwrap();
            account.is_healthy = true;
            account.email = "fixture-private-address".into();
            account.label = "fixture-private-label".into();
            account.oauth_token = Some("fixture-private-token".into());
            rotator.push_account_for_test(account).await;
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let result = TEST_WORK_ROTATOR.scope(rotator, TEST_WORK_ERROR.scope(
                ("fixture-private-token".into(), calls.clone()),
                call_with_rotation(home.path(), "fixture", "hello", "sonnet", "system",
                    crate::cost_telemetry::RequestType::Dispatch, None, Some(&dir), bare,
                    &[], None, SpawnIdentity::default()),
            )).with_subscriber(SelectionLogCapture(captured.clone())).await;
            assert!(result.is_err());
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), usize::from(!bare));
        }
        let logs = captured.lock().unwrap();
        for message in ["Trying account", "Account failed, trying next", "skipping OAuth account"] {
            assert!(logs.contains(message));
        }
        assert!(logs.contains(&duduclaw_agent::account_rotator::account_log_id("fixture-private-id")));
        for value in ["fixture-private-id", "fixture-private-address", "fixture-private-label", "fixture-private-token"] {
            assert!(!logs.contains(value));
        }
    }
}
