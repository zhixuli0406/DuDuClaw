use super::*;

/// Keepalive interval — send progress if no stream-json events for this long.
pub(crate) const KEEPALIVE_INTERVAL_SECS: u64 = 90;

/// Internal wrapper for GVU loop / internal-utility LLM calls.
///
/// RFC-25 Phase 0: the previous hard allowlist *rejected* any model that wasn't
/// `claude-haiku-4-5`, which made evolution/internal tasks impossible to run on
/// a different (even Claude-family) model and blocked the multi-runtime goal.
/// We now warn on unrecognised evolution models instead of failing — the agent's
/// configured `[model] utility` is honoured. Provider-level routing (Codex/Gemini)
/// arrives via the choke-point in Phase 1-2.
pub(super) const KNOWN_EVOLUTION_MODELS: &[&str] = &["claude-haiku-4-5", "claude-haiku-4-5-20250307"];

pub(crate) async fn call_claude_cli_public(
    user_message: &crate::session_notice::PreparedPrompt,
    model: &str,
    system_prompt: &str,
    home_dir: &Path,
    agent_dir: Option<&Path>,
) -> Result<String, String> {
    Box::pin(crate::autonomous_runtime::require_utility_context(home_dir)).await?;
    if !KNOWN_EVOLUTION_MODELS.contains(&model) {
        warn!(
            model,
            "call_claude_cli_public: non-default evolution/utility model — proceeding (RFC-25 Phase 0)"
        );
    }
    let prompt = if system_prompt.is_empty() { user_message.to_string() }
        else { format!("{system_prompt}\n\n{user_message}") };
    let pool = crate::runtime::load_utility_account_pool(agent_dir)?;
    // The lightweight body (rotation, utility spawn, bounded CLI output) is
    // larger than a default test thread once it is inlined into this frame.
    Box::pin(call_claude_cli_lightweight(&prompt, model, home_dir, &pool)).await
}

#[cfg(test)]
tokio::task_local! { static CAPTURE_UTILITY_INPUT: (); }

#[cfg(test)]
pub(crate) async fn capture_claude_utility_prompt<F: std::future::Future>(call: F) -> F::Output {
    CAPTURE_UTILITY_INPUT.scope((), call).await
}

/// Call the `claude` CLI (Claude Code SDK) with streaming output.
///
/// Uses `--output-format stream-json --verbose` to read incremental events.
/// Instead of killing on idle, sends keepalive progress to the channel via
/// `on_progress` callback. A hard max timeout (30 min) acts as safety net.
///
/// Thin wrapper around [`spawn_claude_cli_with_env`] that uses the ambient
/// environment (and any configured `ANTHROPIC_API_KEY` as fallback). This is
/// the legacy no-account fallback for [`call_claude_cli_rotated`]. Background
/// utilities use their own tool-free spawn through the shared rotation loop.
pub(super) async fn call_claude_cli(
    user_message: &str,
    model: &str,
    system_prompt: &str,
    home_dir: &Path,
    work_dir: Option<&Path>,
    on_progress: Option<&ProgressCallback>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
    purpose: crate::runtime_dispatch::SpawnPurpose,
) -> Result<String, String> {
    let empty: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    spawn_claude_cli_with_env(
        user_message,
        model,
        system_prompt,
        home_dir,
        work_dir,
        on_progress,
        capabilities,
        &empty,
        None,
        None,
        purpose,
    )
    .await
}

/// Background metadata calls follow the agent's runtime and utility model.
/// Keep Claude's tool-free, single-turn, fixed-effort lane unchanged.
pub(super) async fn call_background_utility(
    prompt: &crate::session_notice::PreparedPrompt,
    home_dir: &Path,
    agent_dir: Option<&Path>,
    agent_id: &str,
    max_tokens: u32,
) -> Result<String, String> {
    crate::runtime_dispatch::run_prepared_utility_prompt(
        home_dir, agent_dir, agent_id, "", prompt, max_tokens,
    ).await
}

/// Channel-triggered GVU uses exactly the typed utility lane used by the
/// background reflection triggers; it must not re-enter a raw agent prompt.
pub(crate) async fn call_gvu_utility(
    home: &Path, agent_dir: Option<&Path>, agent_id: &str,
    prompt: &crate::session_notice::PreparedPrompt,
) -> Result<String, String> {
    crate::runtime_dispatch::run_prepared_utility_prompt(
        home, agent_dir, agent_id, "", prompt, 4096,
    ).await
}

/// Verified by `claude --help`: empty tools removes built-ins, strict MCP
/// ignores ambient servers, and empty setting sources excludes user/project
/// settings. Hooks are disabled explicitly; auth remains in its usual home.
fn claude_utility_args() -> Vec<&'static str> {
    vec!["--effort", "medium", "--max-turns", "1", "--no-session-persistence",
        "--tools", "", "--strict-mcp-config", "--mcp-config", "{\"mcpServers\":{}}",
        "--setting-sources", "", "--settings", "{\"disableAllHooks\":true}",
        "-p", "--output-format", "stream-json", "--verbose"]
}

/// Shared by the spawn and tests: all utility prompt bytes go to stdin.
fn claude_utility_input(prompt: &str) -> Option<&[u8]> { Some(prompt.as_bytes()) }

fn apply_claude_utility_env(cmd: &mut tokio::process::Command, api_key: Option<&str>) {
    // Same base and get_api_key credential source as cli_env's no-rotation
    // spawn. OAuth uses the normal HOME/keychain and CLAUDE_CONFIG_DIR.
    duduclaw_core::spawn_env::apply_agent_cli_env_allowlist(cmd);
    if let Some(key) = api_key {
        cmd.env("ANTHROPIC_API_KEY", key);
    }
    cmd.env_remove("CLAUDECODE");
}

/// Lightweight Claude CLI call for single-turn metadata tasks.
///
/// Optimized for: session compression, instruction extraction, key-fact extraction,
/// GVU evolution, wiki ingest. Uses `--effort medium --max-turns 1
/// --no-session-persistence --tools ""` for minimal overhead and cost.
///
/// Estimated 25-40% cost reduction vs the full channel reply path.
pub(crate) async fn call_claude_cli_lightweight(
    prompt: &str,
    model: &str,
    home_dir: &Path,
    account_pool: &[String],
) -> Result<String, String> {
    Box::pin(crate::autonomous_runtime::require_utility_context(home_dir)).await?;
    #[cfg(test)]
    if CAPTURE_UTILITY_INPUT.try_with(|_| ()).is_ok() {
        return Ok(String::from_utf8(claude_utility_input(prompt).unwrap().to_vec()).unwrap());
    }
    let rotator = Box::pin(crate::claude_runner::get_rotator_cached(home_dir)).await
        .map_err(|_| "account_config_unavailable: account configuration could not be loaded".to_string())?;
    Box::pin(run_rotated_utility(&rotator, account_pool, |env, hint| async move {
        let prompt = match hint {
            Some(hint) => format!("{prompt}\n<retry_context>{hint}</retry_context>"),
            None => prompt.to_owned(),
        };
        // One hop's CLI future stays on the heap so rotation's task-local
        // only copies this box (unoptimised poll copies the wrapped future).
        Box::pin(spawn_claude_utility(&prompt, model, home_dir, &env,
            crate::runtime_dispatch::SpawnPurpose::Utility)).await
    }, prompt.len())).await
}

/// Shared rotation loop, then the legacy machine login/API-key lane. Only
/// exhaustion permits fallback; gates and host-resource failures remain final.
async fn run_rotated_utility<F, Fut>(
    rotator: &duduclaw_agent::account_rotator::AccountRotator,
    pool: &[String], spawn: F, input_len: usize,
) -> Result<String, String>
where
    F: Fn(std::collections::HashMap<String, String>, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    let result = Box::pin(rotate_cli_spawn_with_policy(rotator, pool, &spawn, input_len, true)).await;
    match result {
        Err(ref error) if error.starts_with("no accounts available:")
            || error.starts_with("All accounts exhausted.") => {
            if !rotator.allows_host_credentials() {
                return Err("no_usable_account: host credential fallback is disabled".into());
            }
            Box::pin(spawn(std::collections::HashMap::new(), None)).await
        }
        other => other,
    }
}

fn default_utility_login_status(output: &[u8]) -> Result<(), String> {
    let status: serde_json::Value = serde_json::from_slice(output)
        .map_err(|_| "no_usable_account: default login status unavailable".to_owned())?;
    match status.get("loggedIn").and_then(|v| v.as_bool()) {
        Some(true) => Ok(()),
        Some(false) => Err(crate::session_summarizer::UtilityFailure::NotLoggedIn.message().into()),
        None => Err("no_usable_account: default login status unavailable".into()),
    }
}

async fn spawn_claude_utility(
    prompt: &str, model: &str, home_dir: &Path,
    env: &std::collections::HashMap<String, String>,
    purpose: crate::runtime_dispatch::SpawnPurpose,
) -> Result<String, String> {
    if purpose != crate::runtime_dispatch::SpawnPurpose::Utility {
        return Err("utility_purpose_required".into());
    }
    Box::pin(crate::autonomous_runtime::require_utility_context(home_dir)).await?;
    let claude_path =
        duduclaw_core::which_claude().ok_or_else(|| "claude CLI not found in PATH".to_string())?;

    let api_key = if env.is_empty() { Box::pin(get_api_key(home_dir)).await } else { None };

    if env.is_empty() && api_key.as_ref().is_none_or(|key| key.trim().is_empty()) {
        // Probe the exact scrubbed default environment that would be used for
        // the fallback. Never mistake an ambient token for a keychain login.
        let mut auth = duduclaw_core::platform::async_command_for(&claude_path);
        apply_claude_utility_env(&mut auth, None);
        auth.args(["auth", "status"]);
        auth.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).kill_on_drop(true);
        let output = Box::pin(duduclaw_core::execution_gate::with_runtime(
            duduclaw_core::execution_gate::RuntimeKind::Claude,
            Box::pin(crate::process_group::output_for_model(&mut auth, None, std::time::Duration::from_secs(10))),
        )).await.map_err(|e| match e {
            crate::process_group::OutputError::Timeout => "no_usable_account: login status timed out".to_owned(),
            crate::process_group::OutputError::Io(e) => crate::process_group::backend_error(e, "Claude login status unavailable"),
        })?;
        default_utility_login_status(&output.stdout)?;
        if !output.status.success() { return Err("no_usable_account: login status failed".into()); }
    }

    let mut cmd = duduclaw_core::platform::async_command_for(&claude_path);
    cmd.args(claude_utility_args());
    let work = tempfile::Builder::new().prefix("duduclaw-utility-").tempdir()
        .map_err(|e| format!("utility working directory: {e}"))?;
    cmd.current_dir(work.path());
    // An unset model (`[model] utility = ""`, a failover with no model) must
    // leave the choice to the CLI. `--model ""` was sent verbatim before
    // 2026-10-22; in that day's logs only those calls failed with
    // `assistant error: unknown` (correlation, not yet reproduced).
    if !model.trim().is_empty() {
        cmd.args(["--model", model]);
    }

    apply_claude_utility_env(&mut cmd, api_key.as_deref());
    // The allowlist runs first; only rotator-owned credential overrides follow.
    duduclaw_core::spawn_env::apply_claude_account_env(&mut cmd, env);
    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);

    let timeout_secs = crate::runtime_config::claude_timeout_secs(home_dir, None);
    let output = Box::pin(duduclaw_core::execution_gate::with_runtime(
        duduclaw_core::execution_gate::RuntimeKind::Claude,
        Box::pin(crate::process_group::output_for_model(&mut cmd, claude_utility_input(prompt),
            std::time::Duration::from_secs(timeout_secs))),
    )).await
        .map_err(|e| match e {
            crate::process_group::OutputError::Timeout => format!("claude CLI hard timeout ({timeout_secs}s, utility call)"),
            crate::process_group::OutputError::Io(e) => {
                let message = e.to_string();
                if message.starts_with("AUTONOMY_") { message }
                else { crate::process_group::backend_error(e, "Claude utility process error") }
            }
        })?;
    let mut result_text = String::new();
    let mut observed_model: Option<String> = None;
    let mut result_error = false;
    let mut error_reason = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
            if let Some(model) = event.pointer("/message/model").and_then(|v| v.as_str()) {
                if crate::runtime_dispatch::is_observed_claude_model(model) {
                    observed_model = Some(model.to_owned());
                }
            }
            if event.get("type").and_then(|v| v.as_str()) == Some("result") {
                Box::pin(crate::runtime_dispatch::record_claude_utility_result(home_dir, &event, observed_model.as_deref())).await;
                result_error |= event.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                if result_error {
                    if let Some(errors) = event.get("errors").and_then(|v| v.as_array()) {
                        let text = errors.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" ");
                        if !text.is_empty() { error_reason = Some(crate::session_summarizer::UtilityFailure::from_error(&text)); }
                    }
                }
            }
            if let Some(error) = event.get("error").and_then(|e| e.as_str().or_else(|| e.get("message").and_then(|v| v.as_str()))) {
                error_reason = Some(crate::session_summarizer::UtilityFailure::from_error(error));
                result_error = true;
            }
            if let Some(text) = event.get("result").and_then(|r| r.as_str()) {
                if !text.is_empty() {
                    result_text = text.to_string();
                }
            }
            if event.get("type").and_then(|t| t.as_str()) == Some("assistant") {
                if let Some(content) = event
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                {
                    for block in content {
                        if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                            if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                                if !t.is_empty() {
                                    result_text = t.to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let status = output.status;
    if result_error || !status.success() {
        // Classify before discarding raw CLI text: stderr/result can contain
        // credentials or prompt fragments and must never reach rotation logs.
        let reason = error_reason.unwrap_or_else(|| {
            crate::session_summarizer::UtilityFailure::from_error(
                &format!("{} {}", result_text, String::from_utf8_lossy(&output.stderr)))
        });
        return Err(reason.message().to_owned());
    }

    if result_text.is_empty() {
        Err("Empty response from lightweight CLI call".to_string())
    } else {
        Ok(result_text)
    }
}

/// Try the `claude` CLI with rotation across configured `AccountRotator` accounts.
///
/// On each attempt the rotator selects an account and yields its env vars
/// (`CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDE_CONFIG_DIR`, or `ANTHROPIC_API_KEY`).
/// Classifies failures and feeds them back to the rotator so unhealthy
/// accounts cool down correctly. Falls through to the non-rotated path
/// when no accounts are configured (fresh-install passthrough).
/// `Some(zh-TW error)` when a `moa:` virtual-model id reaches a CLI-spawn
/// path. MoA ensembles execute through the API-mode executor only
/// (`direct_api::call_moa_model`); passing the id to `claude -p` would
/// produce a confusing upstream model-not-found error.
pub(crate) fn reject_moa_on_cli_path(model: &str) -> Option<String> {
    if duduclaw_llm::is_moa_model_id(model) {
        Some(format!(
            "MoA 模型 `{model}` 僅支援 API 模式，無法經由 Claude CLI 執行。\
             請確認帳號池中有各成員 provider 的 API key（或設定對應環境變數）。"
        ))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// S2 provenance policy (config.toml [provenance]) — tool-loop taint tracking
// ---------------------------------------------------------------------------

/// Wiki-read tools whose *results* are trusted (curated, scope-policed,
/// citation-tracked content — see the v1.33 wiki ↔ memory boundary), but
/// only when called with `scope = "shared"`: the same tools reading the
/// agent's own wiki (scope omitted or `"agent"`) stay tainted.
pub(super) const PROVENANCE_TRUSTED_SHARED_WIKI_TOOLS: &[&str] = &["wiki_read", "wiki_search"];

/// Parse `config.toml [provenance]` into `(policy, sensitive tool names)`.
///
/// Shape:
/// ```toml
/// [provenance]
/// policy = "off" | "warn" | "enforce"   # default (and any unknown value): off
/// sensitive_tools = ["send_to_agent", "wiki_write"]
/// ```
/// Absent section / malformed values ⇒ `(Off, [])` — byte-identical loop
/// behavior to pre-S2 (the library skips every provenance branch under Off).
pub fn parse_provenance_settings(
    config: &toml::Table,
) -> (duduclaw_llm::ProvenancePolicy, Vec<String>) {
    use duduclaw_llm::ProvenancePolicy;
    let Some(section) = config.get("provenance").and_then(|v| v.as_table()) else {
        return (ProvenancePolicy::Off, Vec::new());
    };
    let policy = match section.get("policy").and_then(|v| v.as_str()) {
        Some("warn") => ProvenancePolicy::Warn,
        Some("enforce") => ProvenancePolicy::Enforce,
        Some("off") | None => ProvenancePolicy::Off,
        Some(other) => {
            warn!(
                policy = other,
                "[provenance] unknown policy value — treating as \"off\" (valid: off|warn|enforce)"
            );
            ProvenancePolicy::Off
        }
    };
    let sensitive_tools = section
        .get("sensitive_tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    (policy, sensitive_tools)
}

/// Build the [`duduclaw_llm::ProvenanceConfig`] for one channel turn.
///
/// - `policy == Off` ⇒ `ProvenanceConfig::default()` — the tool loop is
///   byte-identical to pre-S2 (no ledger, no checks).
/// - Otherwise: the channel user input is seeded **Tainted**
///   ([`duduclaw_llm::SourceKind::ChannelUserInput`]) on the initial ledger,
///   the listed sensitive tools are gated on all args, and shared-wiki reads
///   (`wiki_read` / `wiki_search` with `scope = "shared"`) are declared
///   **Trusted** ([`duduclaw_llm::SourceKind::Wiki`]).
pub fn build_channel_provenance_config(
    policy: duduclaw_llm::ProvenancePolicy,
    sensitive_tools: &[String],
    channel_user_input: &str,
) -> duduclaw_llm::ProvenanceConfig {
    use duduclaw_llm::{
        ProvenanceConfig, ProvenanceLedger, ProvenancePolicy, ScopedToolTrust, SensitiveTool,
        SourceKind,
    };
    if policy == ProvenancePolicy::Off {
        return ProvenanceConfig::default();
    }
    let mut ledger = ProvenanceLedger::new();
    ledger.register(channel_user_input, SourceKind::ChannelUserInput);
    let scoped_tool_trust = PROVENANCE_TRUSTED_SHARED_WIKI_TOOLS
        .iter()
        .map(|t| ScopedToolTrust {
            tool: t.to_string(),
            arg: "scope".to_string(),
            value: "shared".to_string(),
            kind: SourceKind::Wiki,
        })
        .collect();
    ProvenanceConfig {
        policy,
        sensitive_tools: sensitive_tool_names(sensitive_tools)
            .into_iter()
            .map(SensitiveTool::all_args)
            .collect(),
        tool_trust: Default::default(),
        scoped_tool_trust,
        initial_ledger: Some(ledger),
    }
}

/// The configured sensitive tool names, plus the replacement of any name
/// removed in v1.69.0 (`shared_wiki_write` → `wiki_write`), so a gate an
/// operator set up does not lapse when the old name stops matching. The list
/// matches by tool name only, so the replacement is gated in all its forms.
fn sensitive_tool_names(configured: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(configured.len());
    for name in configured {
        if !out.contains(name) {
            out.push(name.clone());
        }
        if let Some(row) = duduclaw_core::tool_catalog::removed_mcp_tool(name.trim()) {
            warn!(
                tool = row.name,
                replacement = row.replacement,
                "[provenance] sensitive_tools names a removed tool; gating its replacement instead"
            );
            let replacement = row.replacement.to_string();
            if !out.contains(&replacement) {
                out.push(replacement);
            }
        }
    }
    out
}

/// Only a successfully loaded, empty pool with host inheritance may use the
/// non-rotated login path. All configuration failures remain terminal.
async fn chat_rotator_or_default(
    result: Result<std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>, String>,
) -> Result<Option<std::sync::Arc<duduclaw_agent::account_rotator::AccountRotator>>, String> {
    let rotator = result.map_err(|_| crate::credential_fingerprint::ACCOUNT_CONFIG_UNAVAILABLE.to_owned())?;
    if rotator.count().await != 0 { return Ok(Some(rotator)); }
    if !rotator.allows_host_credentials() {
        return Err("no_usable_account: host credential fallback is disabled".into());
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)] // one extra pass-through param (account_pool)
pub(crate) async fn call_claude_cli_rotated(
    user_message: &(impl duduclaw_core::prepared_prompt::PromptInput + ?Sized),
    model: &str,
    system_prompt: &str,
    home_dir: &Path,
    work_dir: Option<&Path>,
    on_progress: Option<&ProgressCallback>,
    capabilities: Option<&duduclaw_core::types::CapabilitiesConfig>,
    // `_session_id` retained in the signature for call-site compatibility;
    // the Claude CLI `--resume` path was removed (see module note above
    // `rotate_cli_spawn` invocation). History is folded into the prompt
    // instead.
    _session_id: Option<&str>,
    conversation_history: &[ConversationTurn],
    // The answering agent's `agent.toml [model] account_pool`. Empty (`&[]`)
    // for agent-less system callers (dashboard widget / expert-pack
    // generation) — behavior is then byte-identical to before the pool
    // existed.
    account_pool: &[String],
    // P1/WP-3: per-call reasoning effort (`agent.toml [model] effort`, or a
    // team role spec). `None` ⇒ no `--effort` flag, argv byte-identical.
    effort: Option<duduclaw_core::effort::Effort>,
    // Employee turn or agent-less utility work — checked at the spawn.
    purpose: crate::runtime_dispatch::SpawnPurpose,
) -> Result<String, String> {
    // MoA virtual models must never reach a CLI spawn — fail with a clear
    // reason instead of a confusing upstream model-not-found error.
    if let Some(msg) = reject_moa_on_cli_path(model) {
        return Err(msg);
    }
    // P1/WP-3: an explicit per-call effort (a team role spec, the multi-runtime
    // choke-point) wins; otherwise fall back to the answering agent's own
    // `agent.toml [model] effort`. `work_dir` is the agent directory. Both
    // absent ⇒ `None` and the argv is byte-identical.
    let effort = effort.or_else(|| crate::runtime_dispatch::chat_effort_for(work_dir, duduclaw_core::types::RuntimeType::Claude));
    let rotator = chat_rotator_or_default(crate::claude_runner::get_rotator_cached(home_dir).await).await?;
    let Some(rotator) = rotator else {
        // Fresh install — no accounts configured. Use ambient env.
        let effective_msg = format_history_as_prompt(conversation_history, user_message);
        return call_claude_cli(
            &effective_msg,
            model,
            system_prompt,
            home_dir,
            work_dir,
            on_progress,
            capabilities,
            purpose,
        )
        .await;
    };

    // Delegate to the testable primitive with a closure that actually spawns the CLI.
    //
    // Claude CLI `-p --resume <id>` only accepts either a canonical UUID (that
    // already exists in its session store) or an exact session title match, so
    // DuDuClaw's deterministic `dd-<hash>` IDs were rejected 100% of the time
    // and every multi-turn wasted one CLI spawn before falling back to
    // history-in-prompt. We skip `--resume` entirely and always fold the
    // conversation history into the prompt when there is any — one spawn per
    // turn, no log noise, no cost duplication.
    let input_len = user_message.as_ref().len();
    let history_clone = conversation_history.to_vec();
    rotate_cli_spawn_with_policy(
        &rotator,
        account_pool,
        move |env_vars, retry_hint| {
            let model = model.to_string();
            let system_prompt = system_prompt.to_string();
            let home_dir = home_dir.to_path_buf();
            let work_dir = work_dir.map(|p| p.to_path_buf());
            let capabilities = capabilities.cloned();
            let history = history_clone.clone();
            let user_message_owned = user_message.prompt_fragment();
            async move {
                let mut effective_prompt = format_history_as_prompt(&history, &user_message_owned);
                // Summarized-failure retry: one-line hint appended to the user
                // message (never the system prompt — keeps its cache prefix stable).
                if let Some(hint) = retry_hint {
                    effective_prompt =
                        format!("{effective_prompt}\n\n<retry_context>{hint}</retry_context>");
                }
                spawn_claude_cli_with_env(
                    &effective_prompt,
                    &model,
                    &system_prompt,
                    &home_dir,
                    work_dir.as_deref(),
                    on_progress,
                    capabilities.as_ref(),
                    &env_vars,
                    None,
                    effort,
                    purpose,
                )
                .await
            }
        },
        input_len,
        purpose == crate::runtime_dispatch::SpawnPurpose::Utility,
    )
    .await
}

/// Rotation-loop primitive, decoupled from the actual subprocess spawn.
///
/// Iterates `rotator.select()` up to `rotator.count()` times. For each
/// selected account, calls the provided `spawn` closure with the env-var
/// map and an optional retry hint. On success, records cost telemetry and
/// returns. On failure, classifies the error and feeds it back to the
/// rotator (`on_billing_exhausted`, `on_rate_limited`, or `on_error`).
/// Returns the last error when all accounts are exhausted.
///
/// The retry hint implements summarized-failure retry (context
/// decontamination, arXiv:2605.08563): after a *model-behavior* failure
/// (timeout / empty response) the next attempt gets a one-line deterministic
/// summary to steer it away from the failed approach, instead of silently
/// re-running the byte-identical prompt. Infra failures (rate limit,
/// billing, auth, spawn) pass `None` so the prompt stays unchanged and
/// prompt-cache friendly.
///
/// `input_size_hint` is used for rough API-key cost accounting when the
/// spawn closure doesn't extract token usage from the CLI stream.
///
/// `account_pool` (the answering agent's `agent.toml [model] account_pool`)
/// narrows the rotator's *candidate set* only (see
/// [`AccountRotator::select_for_provider_with_pool`]); the rotation strategy,
/// the failure classification, and the cost accounting below are untouched.
/// `&[]` is the pre-pool behavior, byte-for-byte.
///
/// Note the deliberate interaction with the attempt budget: `max_attempts`
/// still counts *all* configured accounts, not just the pooled ones. When a
/// pooled account is exhausted mid-loop the rotator's fail-open rule hands
/// back the full set, and the remaining attempts can still land a reply —
/// availability beats the operator's preference, which is the whole point of
/// the fail-open semantics.
///
/// [`AccountRotator::select_for_provider_with_pool`]: duduclaw_agent::account_rotator::AccountRotator::select_for_provider_with_pool
pub(crate) async fn rotate_cli_spawn<F, Fut>(
    rotator: &duduclaw_agent::account_rotator::AccountRotator,
    account_pool: &[String],
    spawn: F,
    input_size_hint: usize,
) -> Result<String, String>
where
    F: Fn(std::collections::HashMap<String, String>, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    rotate_cli_spawn_with_policy(rotator, account_pool, spawn, input_size_hint, false).await
}

async fn rotate_cli_spawn_with_policy<F, Fut>(
    rotator: &duduclaw_agent::account_rotator::AccountRotator,
    account_pool: &[String], spawn: F, input_size_hint: usize, strict_pool: bool,
) -> Result<String, String>
where
    F: Fn(std::collections::HashMap<String, String>, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    let account_count = rotator.count().await;
    let max_attempts = account_count.max(1);
    let mut last_error = String::new();
    let mut retry_hint: Option<String> = None;
    // One attempt per account (2026-10-22 incident): re-selecting from
    // scratch let Priority hand back the same refusing account every time.
    let mut tried: Vec<String> = Vec::new();

    for attempt in 0..max_attempts {
        let selected = if strict_pool {
            rotator.select_with_strict_pool_excluding(account_pool, &tried).await
        } else {
            rotator.select_with_pool_excluding(account_pool, &tried).await
        };
        let Some(selected) = selected else {
            // WP10: distinguish "accounts ARE configured but none is currently
            // available" (all cooling down / marked unhealthy) from "the last
            // attempt failed with <error>". Previously both collapsed into
            // `All accounts exhausted. Last error: ` with an EMPTY tail, which
            // classified as Unknown and told the user to check debug.log.
            //
            // The genuinely-empty rotator (`account_count == 0`) keeps the
            // legacy aggregator string — it has its own callers and message.
            //
            // WP10 M4: tier the marker by the actual cooldown horizon so the
            // zh-TW message can say "a few minutes" vs "up to 24 hours"
            // instead of one hedged sentence. Unknown ⇒ conservative wording
            // covering both (the caller must not guess).
            if account_count > 0 && last_error.is_empty() {
                use duduclaw_agent::account_rotator::UnavailableReason;
                let tier = match rotator.unavailable_reason().await {
                    UnavailableReason::LongCooldown => "billing cooldown",
                    UnavailableReason::ShortCooldown => "short cooldown",
                    UnavailableReason::Unknown => "reason unknown",
                };
                return Err(format!(
                    "no accounts available: {tier} — all {account_count} configured \
                     account(s) are cooling down or marked unhealthy"
                ));
            }
            break;
        };
        tried.push(selected.id.clone());
        info!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), attempt, "Channel CLI attempt");

        if attempt > 0 {
            crate::thinking::answer_stream::attempt_started("account");
        }
        let account = crate::cost_telemetry::AccountAttribution::managed(
            &selected.id, &selected.provider, &selected.auth_method, "claude");
        crate::cost_telemetry::set_usage_account(account.clone());
        match crate::cost_telemetry::with_usage_account(account,
            Box::pin(spawn(selected.env_vars.clone(), retry_hint.clone()))).await {
            Ok(text) => {
                // Channel calls don't extract token usage from streams, so cost
                // is 0 (OAuth subscription) or a rough estimate (API key).
                let cost =
                    if selected.auth_method == duduclaw_agent::account_rotator::AuthMethod::OAuth {
                        0
                    } else {
                        ((input_size_hint + text.len()) / 1000).max(1) as u64
                    };
                rotator.on_success(&selected.id, cost).await;
                return Ok(text);
            }
            Err(e) => {
                // Host exhaustion cannot be repaired by rotating accounts.
                if crate::process_group::current_spawn_failure().is_some() { return Err(e); }
                if crate::entry_gate::background_refusal_code(&e).is_some() { return Err(e); }
                if crate::work_outcome::is_work_result(&e) { return Err(e); }
                if crate::credential_fingerprint::account_refusal_message(&e).is_some() { return Err(e); }
                // `.mcp.json` spawn gate: the employee's MCP configuration
                // could not be confirmed. That is not this account's fault —
                // do not book it against account health, and do not try the
                // next account (the same file would be refused again).
                if e == crate::on_behalf_of::access::MAIN_TURN_REFUSAL
                    || duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&e) {
                    warn!(
                        account = %duduclaw_agent::account_rotator::account_log_id(&selected.id),
                        "MCP config could not be confirmed — not an account failure, not retried"
                    );
                    return Err(e);
                }
                // Same for an autonomy pause refusal: not an account failure,
                // and the next account would be refused too.
                if crate::autonomous_runtime::was_denied() {
                    warn!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), "Autonomy paused — not an account failure, not retried");
                    return Err(e);
                }
                last_error = e.clone();
                if crate::claude_runner::is_billing_error(&e) {
                    warn!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), "Account billing exhausted — 24h cooldown");
                    rotator.on_billing_exhausted(&selected.id).await;
                } else if crate::claude_runner::is_rate_limit_error(&e) {
                    warn!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), "Account rate-limited — cooldown");
                    rotator.on_rate_limited(&selected.id).await;
                } else if crate::pty_runtime::is_pty_transport_error(&e) {
                    // WP10 (2026-08-04 field incident): a wedged interactive
                    // REPL is a *transport* failure, not an account failure —
                    // the same OAuth account answers fine over fresh-spawn
                    // `claude -p`. Booking it against account health is what
                    // turned one 120 s stall into "All accounts exhausted" on
                    // single-account installs, killing every later message.
                    // Do NOT call `on_error` here; the PTY-pool wrapper
                    // handles it via the demotion breaker + fresh-spawn
                    // fallback.
                    warn!(
                        account = %duduclaw_agent::account_rotator::account_log_id(&selected.id),
                        "PTY transport failure — NOT counted against account health"
                    );
                } else if let Some(kind) = auth_failure_kind_for(&e) {
                    // D2 (2026-09-08 incident): an authentication failure is
                    // terminal until a human acts. `on_error`'s three-strike /
                    // 2-minute cycle handed the dead account straight back to
                    // the next message; `on_auth_failed` takes it out on the
                    // FIRST failure with a 15 min → 6 h backoff ladder.
                    warn!(
                        account = %duduclaw_agent::account_rotator::account_log_id(&selected.id),
                        kind = %kind,
                        "Account authentication failed — marking credential auth-dead"
                    );
                    rotator.on_auth_failed(&selected.id, kind).await;
                } else {
                    warn!(account = %duduclaw_agent::account_rotator::account_log_id(&selected.id), "Account CLI attempt failed");
                    rotator.on_error(&selected.id).await;
                }
                retry_hint = retry_hint_for(&e);
            }
        }
    }

    Err(format!("All accounts exhausted. Last error: {last_error}"))
}


#[cfg(test)]
mod utility_profile_tests {
    use super::*;

    use duduclaw_agent::account_rotator::{Account, AccountRotator, AuthMethod, RotationStrategy};

    fn fake_oauth_account(id: &str, priority: u32) -> Account {
        Account {
            id: id.to_string(),
            auth_method: AuthMethod::OAuth,
            provider: "anthropic".to_string(),
            base_url: None,
            allow_private_network: false,
            cli_use: false,
            priority,
            monthly_budget_cents: 0,
            tags: vec![],
            profile: "test".to_string(),
            email: format!("{id}@example.com"),
            subscription: "pro".to_string(),
            label: id.to_string(),
            expires_at: None,
            api_key: String::new(),
            oauth_token: None,
            credentials_dir: Some(PathBuf::from(format!("/tmp/fake/{id}"))),
            is_healthy: true,
            consecutive_errors: 0,
            spent_this_month: 0,
            vendor_budget_blocked: false,
            cooldown_until: None,
            last_used: None,
            total_requests: 0,
            // §D5: a synthetic fixture has never been exercised, so the
            // honest state is `Unverified` (the enum's own default) with a
            // clean strike count — anything else would pre-bias selection.
            credential_state: Default::default(),
            auth_dead_strikes: 0,
            next_probe_at: None,
            probe_failures: 0,
        }
    }

    #[tokio::test]
    async fn utility_rotation_uses_pool_skips_cooldown_and_excludes_failed_accounts() {
        let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
        for (id, priority) in [("outside", 0), ("cold", 1), ("failed", 2), ("ready", 3)] {
            rotator.push_account_for_test(fake_oauth_account(id, priority)).await;
        }
        rotator.on_rate_limited("cold").await;
        let attempts = std::sync::Mutex::new(Vec::new());
        let result = run_rotated_utility(&rotator, &["cold".into(), "failed".into(), "ready".into()], |env, _| {
            let profile = env.get("CLAUDE_CONFIG_DIR").cloned().unwrap_or_default();
            attempts.lock().unwrap().push(profile.clone());
            async move {
                if profile.ends_with("/failed") { Err("rate limit exceeded".into()) }
                else { Ok("summary".into()) }
            }
        }, 20).await;
        assert_eq!(result.unwrap(), "summary");
        assert_eq!(*attempts.lock().unwrap(), vec!["/tmp/fake/failed", "/tmp/fake/ready"]);
    }

    #[tokio::test]
    async fn utility_pool_exhaustion_falls_back_to_default_never_outside_account() {
        let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
        rotator.push_account_for_test(fake_oauth_account("pooled", 1)).await;
        rotator.push_account_for_test(fake_oauth_account("outside", 0)).await;
        let attempts = std::sync::Mutex::new(Vec::new());
        let result = run_rotated_utility(&rotator, &["pooled".into()], |env, _| {
            let profile = env.get("CLAUDE_CONFIG_DIR").cloned();
            attempts.lock().unwrap().push(profile.clone());
            async move {
                if profile.is_some() { Err("authentication_failed".into()) }
                else { Ok("default login".into()) }
            }
        }, 20).await;
        assert_eq!(result.unwrap(), "default login");
        assert_eq!(*attempts.lock().unwrap(), vec![Some("/tmp/fake/pooled".to_owned()), None]);
    }

    #[tokio::test]
    async fn utility_without_accounts_uses_default_and_reports_missing_login() {
        let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
        let result = run_rotated_utility(&rotator, &[], |env, _| async move {
            assert!(env.is_empty());
            default_utility_login_status(br#"{"loggedIn":true}"#)?;
            Ok("default login".into())
        }, 20).await;
        assert_eq!(result.unwrap(), "default login");
        let result = run_rotated_utility(&rotator, &[], |_, _| async {
            default_utility_login_status(br#"{"loggedIn":false}"#)?;
            Ok("must not run".into())
        }, 20).await;
        assert!(result.unwrap_err().starts_with("not_logged_in:"));
        assert!(default_utility_login_status(br#"{"unrelated":true}"#).unwrap_err().starts_with("no_usable_account:"));
    }

    #[tokio::test]
    async fn utility_host_opt_out_and_spawn_gate_never_fallback() {
        let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[account_loading]\ninherit_host_credentials = false\n").unwrap();
        rotator.load_from_config(home.path()).await.unwrap();
        let result = run_rotated_utility(&rotator, &[], |_, _| async {
            panic!("host opt-out must not spawn");
            #[allow(unreachable_code)] Ok(String::new())
        }, 20).await;
        assert!(result.unwrap_err().starts_with("no_usable_account:"));
        rotator.push_account_for_test(fake_oauth_account("pooled", 1)).await;
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let error = duduclaw_agent::mcp_spawn_gate::spawn_gate_error("test denied");
        let result = run_rotated_utility(&rotator, &[], |_, _| {
            attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::future::ready(Err(error.clone()))
        }, 20).await;
        assert_eq!(result.unwrap_err(), error);
        assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn utility_exhausted_pool_with_host_opt_out_never_uses_host_or_outside() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[account_loading]\ninherit_host_credentials=false\n").unwrap();
        let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
        rotator.load_from_config(home.path()).await.unwrap();
        rotator.push_account_for_test(fake_oauth_account("pooled", 1)).await;
        rotator.push_account_for_test(fake_oauth_account("outside", 0)).await;
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let error = run_rotated_utility(&rotator, &["pooled".into()], |env, _| {
            assert_eq!(env.get("CLAUDE_CONFIG_DIR").map(String::as_str), Some("/tmp/fake/pooled"));
            attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::future::ready(Err("authentication_failed".into()))
        }, 20).await.unwrap_err();
        assert!(error.starts_with("no_usable_account:"));
        assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn exhausted_claude_pool_with_host_opt_out_runs_gated_vendor_fallback() {
        use crate::runtime::{AgentRuntime, RuntimeContext, RuntimeRegistry, RuntimeResponse, RuntimeType};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        struct VendorRuntime {
            rotator: Arc<AccountRotator>,
            calls: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl AgentRuntime for VendorRuntime {
            fn name(&self) -> &str { "codex" }
            async fn is_available(&self) -> bool { true }
            async fn execute_prepared(&self, _: &crate::session_notice::PreparedPrompt,
                context: &RuntimeContext) -> Result<RuntimeResponse, String> {
                assert!(!self.rotator.allows_host_credentials());
                let account = self.rotator.select_for_provider("openai").await
                    .ok_or("no_usable_account: vendor account unavailable")?;
                assert!(account.raw_key.as_deref() == Some("vendor-fixture"));
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(RuntimeResponse { content: "vendor reply".into(), model_used: context.model.clone(),
                    runtime_name: "codex".into(), input_tokens: 0, output_tokens: 0,
                    cache_read_tokens: 0, partial_timeout_secs: None })
            }
        }
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"),
            "[account_loading]\ninherit_host_credentials=false\n[[accounts]]\nid='claude-fixture'\napi_key='claude-fixture'\n[[accounts]]\nid='vendor-fixture'\nprovider='openai'\napi_key='vendor-fixture'\n").unwrap();
        let rotator = Arc::new(AccountRotator::new(RotationStrategy::Priority, 120));
        rotator.load_from_config(home.path()).await.unwrap();
        rotator.on_rate_limited("claude-fixture").await;
        let error = run_rotated_utility(&rotator, &["claude-fixture".into()], |_, _| async {
            panic!("exhausted Claude pool must never spawn or probe host credentials");
            #[allow(unreachable_code)] Ok(String::new())
        }, 20).await.unwrap_err();
        assert_eq!(crate::credential_fingerprint::account_refusal_code(&error), Some("no_usable_account"));
        let calls = Arc::new(AtomicUsize::new(0));
        let mut runtimes: std::collections::HashMap<RuntimeType, Box<dyn AgentRuntime>> = std::collections::HashMap::new();
        runtimes.insert(RuntimeType::Codex, Box::new(VendorRuntime { rotator, calls: calls.clone() }));
        let context = RuntimeContext {
            native: None,
            agent_dir: None, home_dir: home.path().to_owned(), agent_id: "worker".into(),
            system_prompt: String::new(), model: "claude-sonnet-4-6".into(), max_tokens: 8,
            preferred_provider: None, conversation_history: vec![], capabilities: None,
            account_pool: vec![], effort: None, effort_by_runtime: Default::default(), explicit_effort: false, default_effort: None, allow_cross_family_failover: true,
        };
        let response = crate::failover::FailoverManager::new(120).after_claude_failure(
            &RuntimeRegistry::with_runtimes(runtimes), &[RuntimeType::Codex],
            "hello", &context, &["gpt-5.4".into()], &error).await.unwrap();
        assert_eq!(response.runtime_name, "codex");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn utility_prompt_larger_than_linux_single_arg_limit_uses_stdin() {
        let prompt = "中文🙂".repeat(20_000);
        assert!(prompt.len() > 128 * 1024);
        assert_eq!(claude_utility_input(&prompt), Some(prompt.as_bytes()));
        assert!(!claude_utility_args().iter().any(|arg| *arg == prompt.as_str()));
    }

    #[test]
    fn claude_utility_env_removes_other_vendor_and_platform_credentials() {
        let mut cmd = tokio::process::Command::new("fixture-never-spawned");
        for key in ["OPENAI_API_KEY", "XAI_API_KEY", "DUDUCLAW_AGENT_TOKEN", "DUDUCLAW_MCP_API_KEY"] {
            cmd.env(key, "fixture-secret");
        }
        apply_claude_utility_env(&mut cmd, Some("fixture-anthropic"));
        let env: std::collections::HashMap<_, _> = cmd.as_std().get_envs().collect();
        for key in ["OPENAI_API_KEY", "XAI_API_KEY", "DUDUCLAW_AGENT_TOKEN", "DUDUCLAW_MCP_API_KEY"] {
            assert!(!env.contains_key(std::ffi::OsStr::new(key)), "{key}");
        }
        assert_eq!(env.get(std::ffi::OsStr::new("ANTHROPIC_API_KEY")),
            Some(&Some(std::ffi::OsStr::new("fixture-anthropic"))));
    }

    #[test]
    fn claude_utility_argv_has_no_tools_mcp_settings_or_session() {
        let args = claude_utility_args();
        for pair in [["--tools", ""], ["--max-turns", "1"], ["--setting-sources", ""],
            ["--mcp-config", "{\"mcpServers\":{}}"], ["--settings", "{\"disableAllHooks\":true}"]] {
            assert!(args.windows(2).any(|w| w == pair));
        }
        assert!(args.contains(&"-p"));
        assert_eq!(args.iter().filter(|a| **a == "-p").count(), 1);
        assert!(!args.contains(&"PROMPT"));
        assert!(args.contains(&"--strict-mcp-config"));
        assert!(args.contains(&"--no-session-persistence"));
        assert!(!args.contains(&"--dangerously-skip-permissions"));
        assert!(!args.contains(&"--resume"));
    }
}

#[cfg(test)]
mod account_config_chat_tests {
    use super::*;

    #[tokio::test]
    async fn unreadable_malformed_and_invalid_account_sections_stop_chat_before_spawn() {
        for failure in ["unreadable", "malformed", "section", "entry", "legacy_section", "legacy_key", "missing"] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("config.toml");
            match failure {
                "unreadable" => std::fs::create_dir(&path).unwrap(),
                "malformed" => std::fs::write(&path, "[broken").unwrap(),
                "section" => std::fs::write(&path, "accounts='invalid'").unwrap(),
                "entry" => std::fs::write(&path, "[[accounts]]\ntype=7").unwrap(),
                "legacy_section" => std::fs::write(&path, "api='invalid'").unwrap(),
                "legacy_key" => std::fs::write(&path, "[api]\nanthropic_api_key=false").unwrap(),
                _ => {}
            }
            let error = call_claude_cli_rotated("hello", "sonnet", "system", home.path(),
                None, None, None, None, &[], &[], None,
                crate::runtime_dispatch::SpawnPurpose::EmployeeTurn).await.unwrap_err();
            assert_eq!(error, crate::credential_fingerprint::ACCOUNT_CONFIG_UNAVAILABLE);
        }
    }

    #[tokio::test]
    async fn empty_accounts_use_default_login_only_with_host_permission() {
        use duduclaw_agent::account_rotator::{create_from_config, AccountRotator, RotationStrategy};
        for config in ["", "accounts=[]"] {
            let table: toml::Table = config.parse().unwrap();
            let rotator = std::sync::Arc::new(create_from_config(&table));
            assert!(chat_rotator_or_default(Ok(rotator)).await.unwrap().is_none());
        }
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "accounts=[]\n[account_loading]\ninherit_host_credentials=false\n").unwrap();
        let rotator = std::sync::Arc::new(AccountRotator::new(RotationStrategy::Priority, 120));
        rotator.load_from_config(home.path()).await.unwrap();
        let error = chat_rotator_or_default(Ok(rotator)).await.err().unwrap();
        assert!(error.starts_with("no_usable_account:"));
        let error = call_claude_cli_rotated("hello", "sonnet", "system", home.path(),
            None, None, None, None, &[], &[], None,
            crate::runtime_dispatch::SpawnPurpose::EmployeeTurn).await.unwrap_err();
        assert!(error.starts_with("no_usable_account:"));
    }
}
