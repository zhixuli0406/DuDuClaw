//! Rollout-to-Skill Synthesis Pipeline — orchestration layer (W19-P0).
//!
//! Coordinates the full COSPLAY-inspired feedback loop:
//!
//! ```text
//! EvolutionEvents JSONL
//!       ↓
//!   QualityScorer (top-20% filter)
//!       ↓  [Phase 1: dry-run stops here]
//!   MemorySearch (episodic context)
//!       ↓
//!   SkillExtract (Haiku 4.5 — LLM mode)
//!       ↓
//!   SecurityScan (must pass ≥ 95%)
//!       ↓
//!   SkillGraduate → Skill Bank
//!       ↓
//!   Emit `skill_graduate` EvolutionEvent
//! ```
//!
//! ## Week-1 design (dry-run mode)
//! The first week of W19 runs in **dry-run mode**:
//! - Quality scores are computed and logged.
//! - No skills are written to the Skill Bank.
//! - This lets us validate the score distribution before enabling auto-write.
//!
//! Enable full graduation by setting `PipelineConfig::dry_run = false`.
//!
//! ## Error isolation
//! All failures are **non-blocking**: the pipeline captures errors into
//! [`PipelineRun::errors`] and continues. The main agent flow is never
//! interrupted by synthesis pipeline failures.

use std::path::{Path, PathBuf};

use chrono::Utc;
use tracing::{debug, info, warn};

use super::quality_scorer::{
    ScoredTrajectory, ScorerConfig, parse_events_from_dir, score_and_filter,
};
use crate::evolution_events::schema::{AuditEvent, AuditEventType, Outcome};

// ── Config ─────────────────────────────────────────────────────────────────────

/// Configuration for the Rollout-to-Skill pipeline.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    /// Directory containing `YYYY-MM-DD.jsonl` EvolutionEvents files.
    ///
    /// Defaults to `data/evolution/events/` relative to the current working
    /// directory. Can be overridden via `EVOLUTION_EVENTS_DIR` env var.
    pub events_dir: PathBuf,

    /// Number of days of JSONL history to scan (today + N-1 previous days).
    /// Default: 1 (today only).
    pub lookback_days: u32,

    /// Quality scorer configuration (top-20%, weights, window size).
    pub scorer_config: ScorerConfig,

    /// When `true` (Week 1 default): compute and log quality scores but do NOT
    /// graduate skills into the Skill Bank.
    pub dry_run: bool,

    // ── Phase 2 fields (required when dry_run = false) ────────────────────────
    /// Anthropic API key for Haiku 4.5 skill synthesis calls.
    ///
    /// Required when `dry_run = false`. When `None` in full mode, the pipeline
    /// captures a non-fatal error and skips graduation for all trajectories.
    pub api_key: Option<String>,

    /// DuDuClaw home directory (typically `~/.duduclaw`).
    ///
    /// Used to locate agent SKILLS directories and the global skill bank.
    /// Defaults to `~/.duduclaw` if not set.
    pub home_dir: PathBuf,

    /// Agent ID that will own synthesized skills before graduation.
    ///
    /// Defaults to `"duduclaw-eng-agent"`.
    pub target_agent_id: String,

    /// H12c: a protected (isolated) `skill_synthesis_run` of this employee.
    /// Must equal `target_agent_id`; only its own events are scored, and
    /// skills are published into its own SKILLS (see `super::owned`), never
    /// the global bank. `None` (default) keeps the existing behaviour.
    pub owned_by: Option<String>,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        // Respect EVOLUTION_EVENTS_DIR env var; fall back to local path.
        let events_dir = std::env::var("EVOLUTION_EVENTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data/evolution/events"));

        let home_dir = duduclaw_core::duduclaw_home();

        Self {
            events_dir,
            lookback_days: 1,
            scorer_config: ScorerConfig::default(),
            dry_run: true, // Safe default: dry-run until explicitly enabled
            api_key: None,
            home_dir,
            target_agent_id: "duduclaw-eng-agent".to_string(),
            owned_by: None,
        }
    }
}

impl PipelineConfig {
    /// Validate the pipeline configuration.
    ///
    /// Returns `Ok(())` when valid, or a descriptive error string.
    pub fn validate(&self) -> Result<(), String> {
        self.scorer_config.validate()?;
        if self.lookback_days == 0 {
            return Err("lookback_days must be >= 1".to_string());
        }
        if !duduclaw_core::is_valid_agent_id(&self.target_agent_id) {
            return Err("target_agent_id must not be empty".to_string());
        }
        if self.owned_by.as_ref().is_some_and(|owner| *owner != self.target_agent_id) {
            return Err("owned synthesis must target its own employee".to_string());
        }
        Ok(())
    }
}

// ── Results ───────────────────────────────────────────────────────────────────

/// Summary of one pipeline run.
#[derive(Debug, Clone)]
pub struct PipelineRun {
    /// UTC timestamp when this run started.
    pub started_at: chrono::DateTime<Utc>,
    /// UTC timestamp when this run completed.
    pub completed_at: chrono::DateTime<Utc>,
    /// Whether this was a dry run (no Skill Bank writes).
    pub dry_run: bool,
    /// Total number of `gvu_generation` events parsed.
    pub total_events_parsed: usize,
    /// Number of trajectory windows evaluated.
    pub total_trajectories: usize,
    /// Trajectories that passed the top-20% quality threshold.
    pub top_trajectories: Vec<ScoredTrajectory>,
    /// Number of skills successfully graduated (0 in dry-run mode).
    pub skills_graduated: usize,
    /// Non-fatal errors encountered during the run.
    pub errors: Vec<String>,
}

impl PipelineRun {
    /// Human-readable summary for logs and activity feeds.
    pub fn summary(&self) -> String {
        if self.dry_run {
            format!(
                "[DRY RUN] Parsed {} events → {} trajectories → {} top-20% candidates (0 graduated, {} errors)",
                self.total_events_parsed,
                self.total_trajectories,
                self.top_trajectories.len(),
                self.errors.len()
            )
        } else {
            format!(
                "Parsed {} events → {} trajectories → {} top-20% candidates → {} skills graduated ({} errors)",
                self.total_events_parsed,
                self.total_trajectories,
                self.top_trajectories.len(),
                self.skills_graduated,
                self.errors.len()
            )
        }
    }
}

// ── Pipeline ──────────────────────────────────────────────────────────────────

/// Run the Rollout-to-Skill synthesis pipeline.
///
/// In **dry-run mode** (the W19 Week-1 default):
/// 1. Parses JSONL event files.
/// 2. Scores and filters trajectories.
/// 3. Logs the quality distribution.
/// 4. Returns [`PipelineRun`] without writing to the Skill Bank.
///
/// In **full mode** (`dry_run = false`):
/// Steps 1-3 plus skill extraction, security scan, and graduation.
/// (Phase 2 — full implementation follows W19 Week-1 dry-run validation.)
///
/// This function is designed to be **non-blocking**: all errors are captured
/// into [`PipelineRun::errors`] rather than propagating. The caller is
/// responsible for logging the run summary.
pub async fn run(config: &PipelineConfig) -> PipelineRun {
    run_for_caller(config, None).await
}

/// Preserve the verified MCP caller at every model/publication boundary.
pub async fn run_for_caller(config: &PipelineConfig, caller: Option<&str>) -> PipelineRun {
    let callers = caller.map(str::to_owned).into_iter().collect::<Vec<_>>();
    crate::autonomous_runtime::scope(
        &config.home_dir, &config.target_agent_id, &callers, run_scoped(config),
    ).await
}

async fn run_scoped(config: &PipelineConfig) -> PipelineRun {
    let started_at = Utc::now();
    let mut errors: Vec<String> = Vec::new();

    // ── Phase 0: Config validation ──────────────────────────────────────────

    // H13c: an owned run publishes only under the isolated call's own live
    // authority (`io_authority::scope(call.context())` by its handler), never
    // with none at all.
    let unscoped_owned = config.owned_by.is_some() && !duduclaw_mcp_boundary::io_authority::is_scoped();
    if let Err(e) = config.validate().and_then(|()| if unscoped_owned {
        Err("owned synthesis has no isolated call authority".to_string())
    } else { Ok(()) }) {
        errors.push(format!("Config validation failed: {e}"));
        return PipelineRun {
            started_at,
            completed_at: Utc::now(),
            dry_run: config.dry_run,
            total_events_parsed: 0,
            total_trajectories: 0,
            top_trajectories: Vec::new(),
            skills_graduated: 0,
            errors,
        };
    }

    // ── Phase 1: Parse JSONL events ─────────────────────────────────────────

    let protected = duduclaw_parse_worker::client::required();
    let events = if protected {
        match parse_events_protected(&config.events_dir, config.lookback_days).await {
            Ok(events) => events,
            Err(error) => return PipelineRun { started_at, completed_at: Utc::now(), dry_run: config.dry_run,
                total_events_parsed: 0, total_trajectories: 0, top_trajectories: vec![], skills_graduated: 0, errors: vec![error] },
        }
    } else { parse_events_from_dir(&config.events_dir, config.lookback_days) };
    // H12c: an owned run never scores (or reads memory of) another employee.
    let events = match config.owned_by.as_deref() {
        Some(owner) => super::owned::own_events(events, owner),
        None => events,
    };
    let total_events_parsed = events.len();

    info!(
        events = total_events_parsed,
        events_dir = %config.events_dir.display(),
        lookback_days = config.lookback_days,
        "Rollout-to-Skill pipeline: events parsed"
    );

    if events.is_empty() {
        info!("No gvu_generation events found — pipeline run complete (nothing to process)");
        return PipelineRun {
            started_at,
            completed_at: Utc::now(),
            dry_run: config.dry_run,
            total_events_parsed: 0,
            total_trajectories: 0,
            top_trajectories: Vec::new(),
            skills_graduated: 0,
            errors,
        };
    }

    // ── Phase 2: Score and filter top-20% trajectories ──────────────────────

    // score_and_filter returns (top_slice, total_count) in one pass —
    // avoids a redundant second call to group_into_trajectories.
    let (top_trajectories, total_trajectories) = score_and_filter(&events, &config.scorer_config);

    info!(
        total = total_trajectories,
        top_n = top_trajectories.len(),
        "Top trajectories selected by quality scorer"
    );

    for (i, traj) in top_trajectories.iter().enumerate() {
        info!(
            rank = i + 1,
            agent = %traj.agent_id,
            score = %format!("{:.3}", traj.quality_score),
            success_rate = %format!("{:.1}%", traj.success_rate() * 100.0),
            events = traj.event_count,
            "Top trajectory"
        );
    }

    // ── Phase 3: Graduation ───────────────────────────────────────────────────

    let skills_graduated = if config.dry_run {
        info!(
            count = top_trajectories.len(),
            "DRY RUN: would graduate {} skill(s) — skipping Skill Bank writes",
            top_trajectories.len()
        );
        0
    } else {
        let (graduated, grad_errors) = graduate_trajectories(&top_trajectories, config).await;
        errors.extend(grad_errors);
        graduated
    };

    let run = PipelineRun {
        started_at,
        completed_at: Utc::now(),
        dry_run: config.dry_run,
        total_events_parsed,
        total_trajectories,
        top_trajectories,
        skills_graduated,
        errors,
    };

    info!(summary = %run.summary(), "Rollout-to-Skill pipeline run complete");
    run
}

// ── Phase 2: Graduation implementation ───────────────────────────────────────

/// Graduate high-quality trajectories into reusable skills via Haiku 4.5.
///
/// For each [`ScoredTrajectory`]:
/// 1. Build a [`SynthesisInput`] from trajectory metadata + agent context.
/// 2. Call Haiku 4.5 via [`call_direct_api`] to generate a SKILL.md.
/// 3. Parse and validate the synthesized skill.
/// 4. Run [`security_scanner::scan_skill`] (security gate).
/// 5. Write to agent SKILLS directory.
/// 6. Call [`graduation::graduate_to_global`] → Skill Bank.
/// 7. Emit `skill_graduate` [`EvolutionEvent`] (non-blocking).
///
/// Returns `(graduated_count, non_fatal_errors)`.
///
/// All failures are **non-blocking**: errors are collected and the pipeline
/// continues processing the next trajectory.
async fn graduate_trajectories(
    top_trajectories: &[ScoredTrajectory],
    config: &PipelineConfig,
) -> (usize, Vec<String>) {
    use crate::direct_api::call_direct_api;
    use crate::evolution_events::emitter::EvolutionEventEmitter;
    use crate::skill_lifecycle::{graduation, security_scanner, synthesizer};

    let api_key = match &config.api_key {
        Some(k) if !k.is_empty() => k.clone(),
        _ => {
            warn!("No API key configured — skipping Phase 2 graduation");
            return (
                0,
                vec!["Phase 2 skipped: api_key not configured".to_string()],
            );
        }
    };

    let agent_skills_dir = config
        .home_dir
        .join("agents")
        .join(&config.target_agent_id)
        .join("SKILLS");
    let global_skills_dir = config.home_dir.join("skills");

    // Collect existing skill names to prevent naming conflicts.
    let mut existing_skill_names: Vec<String> = std::fs::read_dir(&agent_skills_dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .strip_suffix(".md")
                        .map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default();

    existing_skill_names.sort();

    // Load agent SOUL.md for context (prevents duplicate content).
    let protected = duduclaw_parse_worker::client::required();
    // H12c: owned synthesis parses and scans only through E (fail closed).
    let owned = config.owned_by.clone();
    if owned.is_some() && !protected {
        return (0, vec!["owned synthesis requires the isolated parse worker".into()]);
    }
    let agent_soul = if protected {
        let path = config.home_dir.join("agents").join(&config.target_agent_id).join("SOUL.md");
        match crate::isolation_worker_plans::absolute_snapshot(&path, 64 * 1024) {
            Ok(bytes) => String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned(),
            Err(_) => return (0, vec!["agent context snapshot refused".into()]),
        }
    } else { std::fs::read_to_string(
        config
            .home_dir
            .join("agents")
            .join(&config.target_agent_id)
            .join("SOUL.md"),
    )
    .unwrap_or_default() };

    let emitter = EvolutionEventEmitter::global();
    let mut graduated = 0usize;
    let mut errors: Vec<String> = Vec::new();

    // Track already-used names within this pipeline run to avoid collisions
    // between trajectories processed in the same batch.
    let mut used_names: Vec<String> = existing_skill_names.clone();

    for (idx, traj) in top_trajectories.iter().enumerate() {
        let span_prefix = format!(
            "[{}/{}] agent={} score={:.3}",
            idx + 1,
            top_trajectories.len(),
            traj.agent_id,
            traj.quality_score
        );
        if owned.as_deref().is_some_and(|owner| owner != traj.agent_id) {
            errors.push(format!("{span_prefix} trajectory of another employee skipped"));
            continue;
        }

        // ── Step 1: Build SynthesisInput ─────────────────────────────────────

        // Derive a topic label from the agent_id + time window for evidence.
        let topic = format!(
            "{}-trajectory-{}",
            traj.agent_id,
            traj.window_start.format("%Y%m%d-%H%M")
        );

        let evidence: Vec<String> = traj
            .events
            .iter()
            .map(|e| {
                format!(
                    "agent={} success={} effectiveness_delta={:.2} complexity={:.2}",
                    e.agent_id, e.is_success, e.effectiveness_score_delta, e.task_complexity
                )
            })
            .collect();

        // ── P1: ground synthesis in the source agent's episodic memory ───────
        //
        // Pull real successful-conversation summaries so the synthesized skill
        // reflects how the agent actually solved the task, not just GVU metrics.
        // Distinct, non-empty `skill_id`s key an FTS search; absent those we
        // fall back to the most recent high-importance episodic entries.
        // Evidence is a best-effort *enrichment* — a missing/unreadable
        // memory.db yields an empty Vec and synthesis proceeds regardless.
        let skill_ids: Vec<String> = {
            let mut set = std::collections::BTreeSet::new();
            for e in &traj.events {
                if let Some(sid) = &e.skill_id {
                    if !sid.trim().is_empty() {
                        set.insert(sid.clone());
                    }
                }
            }
            set.into_iter().collect()
        };
        let successful_conversations =
            fetch_episodic_evidence(&config.home_dir, &traj.agent_id, &skill_ids, 5).await;
        if !successful_conversations.is_empty() {
            info!(
                "{span_prefix} episodic evidence: {} conversation summary(ies) grounding synthesis",
                successful_conversations.len()
            );
        }

        let synthesis_input = synthesizer::SynthesisInput {
            trigger: crate::skill_lifecycle::gap_accumulator::SynthesisTrigger {
                agent_id: traj.agent_id.clone(),
                topic: topic.clone(),
                gap_count: traj.event_count,
                evidence,
                avg_composite_error: 1.0 - traj.quality_score, // inverse of quality
            },
            successful_conversations,
            agent_soul: agent_soul.clone(),
            existing_skill_names: used_names.clone(),
        };

        // ── Step 2: Call Haiku 4.5 to synthesize skill ───────────────────────

        let prompt = synthesizer::build_synthesis_prompt(&synthesis_input);
        let system = "You are a skill designer for an AI agent system. Generate concise, \
            reusable SKILL.md files based on task execution patterns. \
            Output ONLY valid SKILL.md with YAML frontmatter.";

        let proposal_key = crate::skill_lifecycle::isolated::digest(&serde_json::to_vec(&serde_json::json!({
            "agent":config.target_agent_id,"events":traj.events,"model_prompt":prompt,"system":system,
        })).unwrap_or_default());
        if protected {
            match crate::skill_lifecycle::isolated::published(&config.home_dir, &proposal_key) {
                Ok(true) => continue,
                Ok(false) => {},
                Err(error) => { errors.push(error); continue; }
            }
        }
        let cached = if protected {
            match crate::skill_lifecycle::isolated::cached(&config.home_dir, &proposal_key) {
                Ok(value) => value,
                Err(error) => { errors.push(error); continue; }
            }
        } else { None };
        let (llm_response, generated_at) = if let Some((bytes, at)) = cached {
            match String::from_utf8(bytes) { Ok(text) => (text, at), Err(_) => { errors.push("invalid staged skill".into()); continue; } }
        } else {
            // Utility dispatch (RFC-25 N2): resolve the target agent's provider +
            // utility model. Claude keeps the Direct API path (cache_control on the
            // system prompt); any other provider routes through the registry
            // choke-point. Falls back to global config / Claude when unconfigured.
            let agent_dir = config.home_dir.join("agents").join(&config.target_agent_id);
            if let Err(refusal) = crate::budget::gate_before_spawn(
                &config.home_dir, Some(&agent_dir), &config.target_agent_id, "skill_synthesis",
            ).await {
                errors.push(format!("{span_prefix} {refusal}"));
                break;
            }
            let spec = crate::runtime_config::resolve_utility(&config.home_dir, Some(&agent_dir));
            match duduclaw_core::autonomy_gate::check(
                &config.home_dir, &config.target_agent_id,
                duduclaw_core::autonomy_gate::AutonomyPath::Background,
            ) {
                Ok(()) => (),
                Err(pause) => {
                    errors.push(format!("{span_prefix} {pause}"));
                    break;
                }
            };
            let llm_result: Result<String, String> =
                if spec.provider == duduclaw_core::types::RuntimeType::Claude {
                    match crate::model_tier::require(&config.home_dir, Some(&config.target_agent_id),
                        &spec.model, crate::model_tier::TierSite::Utility) {
                        Ok(permit) => permit.scope(call_direct_api(&api_key, &spec.model, system, &prompt, &[]))
                            .await.map(|resp| resp.text),
                        Err(error) => Err(error.into_error()),
                    }
                } else {
                    crate::runtime_dispatch::run_prepared_utility_prompt(
                        &config.home_dir,
                        Some(&agent_dir),
                        &config.target_agent_id,
                        system,
                        &prompt,
                        4096,
                    )
                    .await
                };

            let llm_response = match llm_result {
                Ok(text) => text,
                Err(e) => {
                    let msg = format!("{span_prefix} LLM call failed: {e}");
                    warn!("{}", msg);
                    errors.push(msg);
                    continue;
                }
            };

            let at = if protected {
                match crate::skill_lifecycle::isolated::cache(&config.home_dir, &proposal_key, llm_response.as_bytes()) {
                    Ok(at) => at, Err(error) => { errors.push(error); continue; }
                }
            } else { Utc::now().to_rfc3339() };
            (llm_response, at)
        };

        // ── Step 3: Parse and validate synthesized skill ─────────────────────

        let parsed = if protected {
            let bytes = llm_response.as_bytes().to_vec();
            let agent = config.target_agent_id.clone();
            let at = generated_at.clone();
            tokio::task::spawn_blocking(move || {
                let markdown = duduclaw_parse_worker::adapters::prepare_synthesized_skill(&bytes, &agent, &at)
                    .map_err(|e| format!("isolated synthesis refused: {e:?}"))?;
                let name = duduclaw_parse_worker::adapters::read_skill_identity(markdown.as_bytes())
                    .map_err(|e| format!("isolated skill identity refused: {e:?}"))?;
                Ok::<_, String>(synthesizer::SynthesizedSkill { name, full_markdown: markdown,
                    description: String::new(), tags: vec![], content: String::new(), frontmatter: String::new(), rationale: String::new() })
            }).await.unwrap_or_else(|e| Err(e.to_string()))
        } else { synthesizer::parse_synthesis_response(&llm_response, &synthesis_input.trigger, &used_names) };
        let synthesized = match parsed {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("{span_prefix} Synthesis parse failed: {e}");
                warn!("{}", msg);
                errors.push(msg);
                continue;
            }
        };

        // ── Step 4: Security scan (gate — must pass) ──────────────────────────

        if !protected {
            let scan = security_scanner::scan_skill(&synthesized.full_markdown, None);
            if !scan.passed {
                let msg = format!(
                    "{span_prefix} Security scan FAILED for '{}' (risk={:?}, {} findings)",
                    synthesized.name,
                    scan.risk_level,
                    scan.findings.len()
                );
                warn!("{}", msg);
                errors.push(msg);
                continue;
            }

            info!(
                "{span_prefix} Security scan passed for '{}'",
                synthesized.name
            );

        }
        if protected {
            if synthesized.name.is_empty() || synthesized.name.len() > 50
                || !synthesized.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
                errors.push("isolated skill returned an invalid publication name".into()); continue;
            }
            if used_names.contains(&synthesized.name) {
                errors.push(format!("{span_prefix} skill destination already exists")); continue;
            }
        }
        // H12c: own-SKILLS publication is own-namespace (like H12a adopt); the
        // admin card below guards only the global bank.
        if protected && owned.is_none() {
            let state = serde_json::json!({"agent":config.target_agent_id,"key":proposal_key,
                "name":synthesized.name,"sha256":crate::skill_lifecycle::isolated::digest(synthesized.full_markdown.as_bytes())});
            if let Err(error) = crate::skill_lifecycle::isolated::approve(&config.home_dir, &config.target_agent_id,
                "synthesize", &format!("{}:{}", config.target_agent_id, synthesized.name), &state,
                serde_json::json!({"skill":synthesized.name,"scope":"global","markdown":synthesized.full_markdown})).await {
                errors.push(error); continue;
            }
        }

        // ── Step 5: Write skill to agent SKILLS directory ─────────────────────

        // Keep publication and graduation in the same admission transaction.
        let _publication = match duduclaw_core::autonomy_gate::admit(
            &config.home_dir, &config.target_agent_id,
            duduclaw_core::autonomy_gate::AutonomyPath::Background,
        ).await {
            Ok(guard) => guard,
            Err(pause) => {
                errors.push(format!("{span_prefix} {pause}"));
                break;
            }
        };
        let caller_publication = match crate::autonomous_runtime::admit_current().await {
            Ok(guard) => guard,
            Err(error) => {
                errors.push(format!("{span_prefix} {error}"));
                break;
            }
        };

        // ── Step 6: Graduate to global Skill Bank ─────────────────────────────

        let candidate = graduation::GraduationCandidate {
            skill_name: synthesized.name.clone(),
            source_agent_id: config.target_agent_id.clone(),
            lift: traj.quality_score, // use quality score as proxy for lift
            load_count: u64::from(traj.event_count),
            is_stable: true,
            first_activated: traj.window_start,
        };

        // The blocking writer owns both leases through every filesystem call.
        // Request cancellation or runtime shutdown cannot release the leases
        // while publication, graduation, cleanup or log append is in flight.
        let publish_agent_dir = agent_skills_dir.clone();
        let publish_global_dir = global_skills_dir.clone();
        let publish_home = config.home_dir.clone();
        let markdown = synthesized.full_markdown.clone();
        let publish_owner = owned.clone();
        // The isolated call's live authority, re-checked before every write.
        let authority = duduclaw_mcp_boundary::io_authority::capture();
        let publication = tokio::task::spawn_blocking(move || {
            let _leases = (_publication, caller_publication);
            if let Some(owner) = publish_owner {
                // H13c: refuse rather than publish without the call's authority.
                if !authority.is_scoped() { return Err("owned synthesis has no isolated call authority".to_string()); }
                return authority.run(|| super::owned::publish(&publish_home, &owner, &candidate.skill_name,
                    &markdown, &proposal_key));
            }
            if protected {
                let filename = format!("{}.md", candidate.skill_name);
                crate::isolation_worker_plans::write_host_file(&publish_home, &["skills"], &filename, markdown.as_bytes())
                    .map_err(|_| "approved skill publication unconfirmed".to_string())?;
                let receipt = serde_json::to_vec(&candidate).map_err(|e| e.to_string())?;
                crate::isolation_worker_plans::write_host_file(&publish_home, &["skill-proposals"], &format!("{proposal_key}.published"), &receipt)
                    .map_err(|_| "skill published; receipt unconfirmed".to_string())?;
                return Ok(());
            }
            std::fs::create_dir_all(&publish_agent_dir)
                .map_err(|e| format!("Failed to create SKILLS dir: {e}"))?;
            let skill_path = publish_agent_dir.join(format!("{}.md", candidate.skill_name));
            std::fs::write(&skill_path, markdown)
                .map_err(|e| format!("Failed to write skill file: {e}"))?;
            match graduation::graduate_to_global_blocking(&candidate, &publish_agent_dir, &publish_global_dir) {
                Ok(record) => {
                    graduation::append_graduation_log(&record, &publish_home);
                    Ok::<(), String>(())
                }
                Err(error) => {
                    let _ = std::fs::remove_file(&skill_path);
                    Err(error)
                }
            }
        }).await.unwrap_or_else(|e| Err(format!("Skill publication task failed: {e}")));

        match publication {
            Ok(()) => {
                info!(
                    skill = %synthesized.name,
                    score = %format!("{:.3}", traj.quality_score),
                    "{span_prefix} Graduated '{}' to global Skill Bank",
                    synthesized.name
                );

                // ── Step 7: Emit SkillGraduate EvolutionEvent ─────────────────

                emitter.emit_skill_graduate(
                    &config.target_agent_id,
                    &synthesized.name,
                    serde_json::json!({
                        "quality_score": traj.quality_score,
                        "source_trajectories": traj.event_count,
                        "pipeline_version": "W19-P0",
                        "source_agent": traj.agent_id,
                        "window_start": traj.window_start.to_rfc3339(),
                    }),
                );

                // WP6: auto-synthesised skills are the least visible thing the
                // platform produces — nobody asked for them, so nobody thinks
                // to reload SkillMarketPage. Push the change to the dashboard.
                crate::dashboard_feedback::emit(
                    &config.home_dir,
                    crate::dashboard_feedback::EV_SKILL_CHANGED,
                    serde_json::json!({
                        "action": "synthesized",
                        "agent_id": &config.target_agent_id,
                        "skill": &synthesized.name,
                        "quality_score": traj.quality_score,
                    }),
                )
                .await;

                used_names.push(synthesized.name.clone());
                graduated += 1;
            }
            Err(e) => {
                let msg = format!(
                    "{span_prefix} Graduation to global scope failed for '{}': {e}",
                    synthesized.name
                );
                warn!("{}", msg);
                errors.push(msg);
            }
        }
    }

    info!(
        graduated = graduated,
        errors = errors.len(),
        "Phase 2 graduation complete"
    );

    (graduated, errors)
}

// ── Episodic evidence retrieval (P1) ─────────────────────────────────────────

/// Best-effort episodic evidence for a trajectory.
///
/// Pulls "successful conversation" summaries from the **source** agent's
/// per-agent `memory.db` so the synthesizer can ground a new skill in real
/// dialogue rather than bare GVU metrics. Strategy:
///
/// 1. If the trajectory's events carry `skill_id`s, FTS-search episodic memory
///    for conversations mentioning those skills
///    ([`SqliteMemoryEngine::search_successful_conversations`]).
/// 2. Otherwise fall back to the most recent high-importance episodic summaries
///    ([`SqliteMemoryEngine::list_recent`], filtered to the episodic layer).
///
/// Episodic evidence is an **enrichment, never a gate**: a missing, empty, or
/// unreadable `memory.db` returns an empty `Vec` and synthesis proceeds on
/// trajectory metadata alone. All errors are swallowed (logged at `debug`).
///
/// The DB path mirrors `handlers.rs::agent_memory_db_path`:
/// `agents/<id>/state/memory.db` preferred, then `agents/<id>/memory.db`,
/// then the shared `<home>/memory.db` (the live write path; boot-time
/// `memory_migrate` merges stray per-agent files back into it).
async fn fetch_episodic_evidence(
    home_dir: &Path,
    agent_id: &str,
    skill_ids: &[String],
    limit: usize,
) -> Vec<String> {
    // Defense in depth: reject path-traversal in agent_id before joining.
    if agent_id.is_empty()
        || agent_id.contains("..")
        || agent_id.contains('/')
        || agent_id.contains('\\')
        || agent_id.contains('\0')
    {
        return Vec::new();
    }

    let agent_dir = home_dir.join("agents").join(agent_id);
    let db_path = {
        let state_path = agent_dir.join("state").join("memory.db");
        let legacy_path = agent_dir.join("memory.db");
        if state_path.exists() {
            state_path
        } else if legacy_path.exists() {
            legacy_path
        } else {
            home_dir.join("memory.db")
        }
    };
    if !db_path.exists() {
        return Vec::new();
    }

    let engine = match duduclaw_memory::SqliteMemoryEngine::new(&db_path) {
        Ok(e) => e,
        Err(e) => {
            debug!(
                agent = agent_id,
                "episodic evidence: open memory.db failed: {e}"
            );
            return Vec::new();
        }
    };

    // Strategy 1: skill-keyed FTS search.
    let mut summaries: Vec<String> = Vec::new();
    if !skill_ids.is_empty() {
        let topic = skill_ids.join(" ");
        match engine
            .search_successful_conversations(agent_id, &topic, limit)
            .await
        {
            Ok(hits) => summaries = hits,
            Err(e) => debug!(agent = agent_id, "episodic FTS search failed: {e}"),
        }
    }

    // Strategy 2 (fallback): recent high-importance episodic summaries.
    if summaries.is_empty() {
        if let Ok(entries) = engine.list_recent(agent_id, limit * 3).await {
            summaries = entries
                .into_iter()
                .filter(|m| {
                    m.layer == duduclaw_core::types::MemoryLayer::Episodic && m.importance >= 5.0
                })
                .map(|m| m.content)
                .take(limit)
                .collect();
        }
    }

    // Bound each summary so the synthesis prompt stays compact (CJK-safe).
    summaries
        .into_iter()
        .map(|s| duduclaw_core::truncate_chars(&s, 600))
        .collect()
}

// ── EvolutionEvent emitter ────────────────────────────────────────────────────

/// Build a `skill_graduate` [`AuditEvent`] for a successfully graduated trajectory.
///
/// Called by the Phase 2 graduation flow (after `skill_graduate` MCP write succeeds).
pub fn build_skill_graduate_event(
    agent_id: &str,
    skill_id: &str,
    quality_score: f64,
    source_trajectory_count: usize,
) -> AuditEvent {
    AuditEvent::now(AuditEventType::SkillGraduate, agent_id, Outcome::Success)
        .with_skill_id(skill_id)
        .with_trigger_signal("rollout_to_skill_pipeline")
        .with_metadata(serde_json::json!({
            "quality_score": quality_score,
            "source_trajectories": source_trajectory_count,
            "pipeline_version": "W19-P0"
        }))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_test_jsonl(dir: &Path, filename: &str, lines: &[&str]) {
        fs::write(dir.join(filename), lines.join("\n")).unwrap();
    }

    // ── PipelineConfig ────────────────────────────────────────────────────────

    #[test]
    fn test_pipeline_config_default_valid() {
        assert!(PipelineConfig::default().validate().is_ok());
    }

    #[test]
    fn test_pipeline_config_zero_lookback_invalid() {
        let cfg = PipelineConfig {
            lookback_days: 0,
            ..Default::default()
        };
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("lookback_days"), "got: {err}");
    }

    #[test]
    fn test_pipeline_config_default_is_dry_run() {
        assert!(
            PipelineConfig::default().dry_run,
            "Default config must be dry_run=true for safety"
        );
    }

    #[test]
    fn test_pipeline_config_empty_agent_id_invalid() {
        let cfg = PipelineConfig {
            target_agent_id: "".to_string(),
            ..Default::default()
        };
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("target_agent_id"), "got: {err}");
    }

    #[test]
    fn test_pipeline_config_default_has_no_api_key() {
        // Default config has no API key — safe for dry-run
        assert!(
            PipelineConfig::default().api_key.is_none(),
            "Default config must not have an API key set"
        );
    }

    #[test]
    fn test_pipeline_config_default_target_agent() {
        let cfg = PipelineConfig::default();
        assert_eq!(cfg.target_agent_id, "duduclaw-eng-agent");
    }

    // ── run() — dry-run mode ──────────────────────────────────────────────────

    #[tokio::test]
    async fn test_run_dry_run_no_events() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = PipelineConfig {
            events_dir: dir.path().to_path_buf(),
            lookback_days: 1,
            dry_run: true,
            ..Default::default()
        };

        let run = run(&config).await;
        assert!(run.dry_run);
        assert_eq!(run.total_events_parsed, 0);
        assert_eq!(run.skills_graduated, 0);
        assert!(run.errors.is_empty());
    }

    #[tokio::test]
    async fn test_run_dry_run_with_events() {
        let dir = tempfile::TempDir::new().unwrap();
        let today = Utc::now().format("%Y-%m-%d").to_string();

        write_test_jsonl(
            dir.path(),
            &format!("{today}.jsonl"),
            &[
                r#"{"timestamp":"2026-04-25T01:00:00Z","event_type":"gvu_generation","agent_id":"agent-a","skill_id":null,"generation":1,"outcome":"success","trigger_signal":null,"metadata":{"effectiveness_score_delta":0.8,"task_complexity":0.7}}"#,
                r#"{"timestamp":"2026-04-25T02:00:00Z","event_type":"gvu_generation","agent_id":"agent-a","skill_id":null,"generation":2,"outcome":"success","trigger_signal":null,"metadata":{"effectiveness_score_delta":0.9,"task_complexity":0.8}}"#,
                r#"{"timestamp":"2026-04-25T03:00:00Z","event_type":"gvu_generation","agent_id":"agent-b","skill_id":null,"generation":1,"outcome":"failure","trigger_signal":null,"metadata":{}}"#,
            ],
        );

        let config = PipelineConfig {
            events_dir: dir.path().to_path_buf(),
            lookback_days: 1,
            dry_run: true,
            ..Default::default()
        };

        let run_result = run(&config).await;
        assert!(run_result.dry_run);
        assert_eq!(run_result.total_events_parsed, 3);
        assert!(run_result.total_trajectories >= 1);
        assert!(!run_result.top_trajectories.is_empty());
        assert_eq!(
            run_result.skills_graduated, 0,
            "Dry run must not graduate skills"
        );
        assert!(run_result.errors.is_empty());
    }

    #[tokio::test]
    async fn test_run_invalid_config_returns_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = PipelineConfig {
            events_dir: dir.path().to_path_buf(),
            lookback_days: 0, // Invalid
            dry_run: true,
            ..Default::default()
        };

        let run_result = run(&config).await;
        assert!(
            !run_result.errors.is_empty(),
            "Invalid config must produce errors"
        );
        assert_eq!(run_result.total_events_parsed, 0);
    }

    // ── build_skill_graduate_event ────────────────────────────────────────────

    #[test]
    fn test_build_skill_graduate_event() {
        let ev = build_skill_graduate_event("agent-001", "python-patterns", 0.82, 3);
        assert_eq!(ev.event_type, AuditEventType::SkillGraduate);
        assert_eq!(ev.agent_id, "agent-001");
        assert_eq!(ev.skill_id.as_deref(), Some("python-patterns"));
        assert_eq!(
            ev.trigger_signal.as_deref(),
            Some("rollout_to_skill_pipeline")
        );
        assert_eq!(ev.outcome, Outcome::Success);
        assert!((ev.metadata["quality_score"].as_f64().unwrap() - 0.82).abs() < 1e-9);
        assert_eq!(ev.metadata["source_trajectories"].as_u64().unwrap(), 3);
        assert_eq!(ev.metadata["pipeline_version"].as_str().unwrap(), "W19-P0");
    }

    // ── PipelineRun::summary ──────────────────────────────────────────────────

    #[test]
    fn test_pipeline_run_summary_dry_run() {
        let run_result = PipelineRun {
            started_at: Utc::now(),
            completed_at: Utc::now(),
            dry_run: true,
            total_events_parsed: 100,
            total_trajectories: 20,
            top_trajectories: Vec::new(),
            skills_graduated: 0,
            errors: Vec::new(),
        };
        let summary = run_result.summary();
        assert!(
            summary.contains("DRY RUN"),
            "Summary must indicate dry run mode"
        );
        assert!(summary.contains("100"), "Summary must include event count");
    }

    #[test]
    fn test_pipeline_run_summary_full_mode() {
        let run_result = PipelineRun {
            started_at: Utc::now(),
            completed_at: Utc::now(),
            dry_run: false,
            total_events_parsed: 50,
            total_trajectories: 10,
            top_trajectories: Vec::new(),
            skills_graduated: 2,
            errors: Vec::new(),
        };
        let summary = run_result.summary();
        assert!(
            !summary.contains("DRY RUN"),
            "Non-dry-run must not show DRY RUN"
        );
        assert!(
            summary.contains("2 skills graduated"),
            "Must show graduated count"
        );
    }

    // ── fetch_episodic_evidence (P1) ──────────────────────────────────────────

    #[tokio::test]
    async fn episodic_evidence_rejects_path_traversal() {
        let dir = tempfile::TempDir::new().unwrap();
        // A traversal-laden agent_id must short-circuit to empty without touching
        // the filesystem outside the home dir.
        let out = fetch_episodic_evidence(dir.path(), "../../etc", &[], 5).await;
        assert!(
            out.is_empty(),
            "path-traversal agent_id must yield no evidence"
        );
    }

    #[tokio::test]
    async fn episodic_evidence_missing_db_returns_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        // No agents/<id>/memory.db exists → graceful empty, never an error.
        let out = fetch_episodic_evidence(dir.path(), "ghost-agent", &[], 5).await;
        assert!(out.is_empty(), "missing memory.db must yield no evidence");
    }

    #[tokio::test]
    async fn episodic_evidence_returns_recent_episodic() {
        use duduclaw_core::types::{MemoryEntry, MemoryLayer};
        use duduclaw_memory::{SqliteMemoryEngine, TemporalMeta};

        let dir = tempfile::TempDir::new().unwrap();
        let agent = "evidence-agent";
        let agent_dir = dir.path().join("agents").join(agent);
        std::fs::create_dir_all(&agent_dir).unwrap();
        let db_path = agent_dir.join("memory.db");

        // Seed one high-importance episodic memory the fallback path should find.
        let engine = SqliteMemoryEngine::new(&db_path).unwrap();
        let entry = MemoryEntry {
            id: "00000000-0000-0000-0000-000000000001".to_string(),
            agent_id: agent.to_string(),
            content: "User asked about refund window; agent explained 30-day policy".to_string(),
            timestamp: Utc::now(),
            tags: vec!["conversation_summary".to_string()],
            embedding: None,
            layer: MemoryLayer::Episodic,
            importance: 7.0,
            access_count: 0,
            last_accessed: None,
            source_event: "conversation_summary".to_string(),
        };
        engine
            .store_temporal(agent, entry, TemporalMeta::default(), duduclaw_memory::lineage::Provenance::test_only())
            .await
            .unwrap();
        drop(engine); // release the connection before re-opening in the helper

        // No skill_ids → fallback list_recent path → returns the episodic summary.
        let out = fetch_episodic_evidence(dir.path(), agent, &[], 5).await;
        assert_eq!(
            out.len(),
            1,
            "expected the seeded episodic summary; got {out:?}"
        );
        assert!(out[0].contains("30-day policy"));
    }
    #[tokio::test]
    async fn paused_direct_api_synthesis_does_not_write_or_graduate() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/agent-a");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[agent]\nstatus = \"active\"\n").unwrap();
        duduclaw_core::autonomy_gate::set_pause(home.path(), Some("agent-a"), "test", "operator").unwrap();
        let config = PipelineConfig {
            home_dir: home.path().to_path_buf(), target_agent_id: "agent-a".into(),
            api_key: Some("must-not-be-used".into()), dry_run: false,
            ..Default::default()
        };
        let trajectory = ScoredTrajectory {
            agent_id: "agent-a".into(), window_start: Utc::now(), window_end: Utc::now(),
            event_count: 1, success_count: 1, quality_score: 1.0, events: Vec::new(),
        };
        let (count, errors) = graduate_trajectories(&[trajectory], &config).await;
        assert_eq!(count, 0);
        assert!(errors.iter().any(|error| error.contains("agent_pause")));
        assert!(!dir.join("SKILLS").exists());
        assert!(!home.path().join("skills").exists());
    }

}

async fn parse_events_protected(dir: &Path, days: u32) -> Result<Vec<super::quality_scorer::TrajectoryEvent>, String> {
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || {
        if !dir.is_absolute() || days > 30 { return Err("技能合成來源設定不正確。".into()); }
        let now = Utc::now(); let mut events = Vec::new();
        for back in 0..=days {
            let path = dir.join(format!("{}.jsonl", (now - chrono::Duration::days(i64::from(back))).format("%Y-%m-%d")));
            let Some(bytes) = crate::isolation_worker_plans::absolute_snapshot(&path, 8 * 1024 * 1024)
                .map_err(|_| "無法安全讀取合成事件。")? else { continue; };
            let normalized = duduclaw_parse_worker::adapters::read_evolution_events(&bytes)
                .map_err(|_| "隔離服務無法解析合成事件。")?;
            let batch: Vec<super::quality_scorer::TrajectoryEvent> = serde_json::from_str(&normalized)
                .map_err(|_| "隔離合成事件格式錯誤。")?;
            if batch.len() > 1000 || events.len() + batch.len() > 5000 { return Err("合成事件超過預覽上限。".into()); }
            events.extend(batch);
        }
        Ok(events)
    }).await.map_err(|_| "隔離技能預覽失敗。".to_string())?
}
