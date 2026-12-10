//! Dispatch regression tests and a source inventory. No live runtime or key.
use super::*;
use std::{collections::{BTreeSet, HashMap}, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use duduclaw_auth::{AccessLevel, UserContext, UserDb, model_tier_caps::CapScope};
use crate::runtime::{AgentRuntime, RuntimeContext, RuntimeRegistry, RuntimeResponse, RuntimeType};

const CONFIG: &str = r#"
[model_tiers]
levels = [{id='basic',label='基本'},{id='advanced',label='進階'}]
[model_tiers.assign]
cheap='basic'
expensive='advanced'
sonnet='basic'
'claude-haiku-4-5'='basic'
'claude-sonnet-4-6'='advanced'
'gpt-5.4'='advanced'
'grok-4.7'='advanced'
'grok-4.1-fast'='basic'
"#;
pub(super) struct Fixture { db: UserDb, home: tempfile::TempDir }
impl Fixture {
    pub(super) fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        let db = UserDb::new(&home.path().join("users.db")).unwrap();
        std::fs::write(home.path().join("config.toml"), CONFIG).unwrap();
        rusqlite::Connection::open(home.path().join("users.db")).unwrap().execute(
            "INSERT INTO users(id,email,display_name,password_hash,role,status,created_at,updated_at) VALUES('member','member@test.invalid','Member','unused','employee','active','now','now')", []).unwrap();
        db.bind_agent("member", "worker", AccessLevel::Owner).unwrap();
        db.set_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member", "basic", || Ok(())).unwrap();
        let this = Self { db, home };
        this.employee("claude", "claude-haiku-4-5", "");
        this
    }
    pub(super) fn path(&self) -> &Path { self.home.path() }
    fn employee(&self, runtime: &str, model: &str, extra: &str) {
        let dir = self.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!(
            "[agent]\nname='worker'\nstatus='active'\n[runtime]\nprovider='{runtime}'\n[model]\npreferred='{model}'\n{extra}\n")).unwrap();
    }
    fn context(&self, model: &str) -> RuntimeContext {
        RuntimeContext { native: None, agent_dir: Some(self.path().join("agents/worker")), home_dir: self.path().into(),
            agent_id: "worker".into(), model: model.into(), system_prompt: String::new(), max_tokens: 16,
            preferred_provider: None, conversation_history: Vec::new(), capabilities: None,
            account_pool: Vec::new(), effort: None, effort_by_runtime: Default::default(),
            explicit_effort: false, default_effort: None, allow_cross_family_failover: true }
    }
}
struct Recorder { calls: Arc<Mutex<Vec<String>>>, fail: bool }
#[async_trait::async_trait]
impl AgentRuntime for Recorder {
    fn name(&self) -> &str { "tier-test" }
    async fn is_available(&self) -> bool { true }
    async fn execute_prepared(&self, _: &crate::session_notice::PreparedPrompt, ctx: &RuntimeContext) -> Result<RuntimeResponse, String> {
        self.calls.lock().unwrap().push(ctx.model.clone());
        if self.fail { return Err("503 overloaded".into()); }
        Ok(RuntimeResponse { content: "allowed".into(), model_used: ctx.model.clone(), runtime_name: "tier-test".into(), ..Default::default() })
    }
}
fn registry(calls: &Arc<Mutex<Vec<String>>>) -> RuntimeRegistry {
    let mut map: HashMap<RuntimeType, Box<dyn AgentRuntime>> = HashMap::new();
    map.insert(RuntimeType::Claude, Box::new(Recorder { calls: calls.clone(), fail: true }));
    map.insert(RuntimeType::Grok, Box::new(Recorder { calls: calls.clone(), fail: false }));
    RuntimeRegistry::with_runtimes(map)
}

#[tokio::test]
async fn primary_over_cap_refused_without_fallback() {
    let f = Fixture::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let failure = crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls), &RuntimeType::Claude, &[RuntimeType::Grok], "hi",
        &f.context("claude-sonnet-4-6"), &["grok-4.1-fast".into()]).await.unwrap_err();
    let error = &failure.preflight.unwrap().error;
    assert_eq!(crate::entry_gate::background_refusal_code(error), Some("model_tier_exceeded"));
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fallback_model_over_cap_skipped_next_model_runs() {
    let f = Fixture::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls), &RuntimeType::Claude, &[RuntimeType::Grok], "hi",
        &f.context("claude-haiku-4-5"), &["grok-4.7".into(), "grok-4.1-fast".into()]).await.unwrap();
    assert_eq!(*calls.lock().unwrap(), ["claude-haiku-4-5", "grok-4.1-fast"]);
}

#[tokio::test]
async fn fallback_hop_over_cap_skipped_next_runs() {
    let f = Fixture::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut map: HashMap<RuntimeType, Box<dyn AgentRuntime>> = HashMap::new();
    map.insert(RuntimeType::Claude, Box::new(Recorder { calls: calls.clone(), fail: true }));
    map.insert(RuntimeType::Codex, Box::new(Recorder { calls: calls.clone(), fail: false }));
    map.insert(RuntimeType::Grok, Box::new(Recorder { calls: calls.clone(), fail: false }));
    // Every Codex candidate (including the discovered default) is over cap.
    let cache = crate::runtime_models::RuntimeModelsCache {
        fetched_at: chrono::Utc::now().to_rfc3339(),
        providers: [("codex".into(), crate::runtime_models::ProviderModels {
            source: crate::runtime_models::DiscoverySource::CliCatalog, fetched_at: chrono::Utc::now().to_rfc3339(),
            models: vec![crate::runtime_models::RuntimeModel {
                id: "gpt-5.4".into(), label: "GPT".into(), provider: "codex".into(),
                priority: Some(1), reasoning_levels: vec![], default_reasoning_level: None,
            }],
        })].into_iter().collect(),
    };
    crate::runtime_models::save_cache(f.path(), &cache).await.unwrap();
    let response = crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &RuntimeRegistry::with_runtimes(map), &RuntimeType::Claude,
        &[RuntimeType::Codex, RuntimeType::Grok], "hi", &f.context("claude-haiku-4-5"),
        &["gpt-5.4".into(), "grok-4.1-fast".into()]).await.unwrap();
    assert_eq!(response.model_used, "grok-4.1-fast");
    assert_eq!(*calls.lock().unwrap(), ["claude-haiku-4-5", "grok-4.1-fast"]);
}

#[tokio::test]
async fn fallback_discovered_default_is_checked() {
    let f = Fixture::new();
    std::fs::write(f.path().join("config.toml"), CONFIG.replace("'grok-4.1-fast'='basic'", "'grok-4.1-fast'='advanced'")).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let failure = crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls), &RuntimeType::Claude, &[RuntimeType::Grok], "hi",
        &f.context("claude-haiku-4-5"), &[]).await.unwrap_err();
    assert_eq!(*calls.lock().unwrap(), ["claude-haiku-4-5"]);
    assert_eq!(crate::entry_gate::background_refusal_code(&failure.legacy_message()), Some("model_tier_exceeded"));
}

#[test]
fn model_layer_substitution_checked() {
    let f = Fixture::new();
    assert!(!crate::failover::model::tier_allows(f.path(), "worker", "expensive"));
    assert!(crate::failover::model::tier_allows(f.path(), "worker", "cheap"));
}

#[tokio::test]
async fn utility_over_cap_fails() {
    let f = Fixture::new();
    f.employee("claude", "claude-haiku-4-5", "utility='claude-sonnet-4-6'");
    let dir = f.path().join("agents/worker");
    let error = crate::runtime_dispatch::with_utility_context(f.path(),
        crate::runtime_dispatch::UtilityContext::HumanInteractive,
        crate::runtime_dispatch::run_utility_prompt(f.path(), Some(&dir), "summary", "", "hi", 16))
        .await.unwrap_err();
    assert_eq!(crate::entry_gate::background_refusal_code(&error), Some("model_tier_exceeded"));
}

#[tokio::test]
async fn team_role_over_cap_freezes_needs_human() {
    let f = Fixture::new();
    f.employee("claude", "claude-haiku-4-5", "\n[team]\nenabled=true\n[team.roles.executor]\nruntime='claude'\nmodel='claude-haiku-4-5'\n[team.roles.verifier]\nruntime='codex'\nmodel='gpt-5.4'");
    let store = crate::task_store::TaskStore::open(f.path()).unwrap();
    let mut task = crate::task_store::TaskRow::new("goal".into(), "Goal".into(), "Work".into(), "medium".into(), "worker".into(), "system".into());
    task.goal_mode = true;
    store.insert_task(&task).await.unwrap();
    let outcome = crate::team_composer::freeze_for_task(f.path(), &store, "goal", "worker").await;
    assert!(matches!(outcome, crate::team_composer::FreezeOutcome::DispatchRefused { code: "model_tier_exceeded", .. }), "{outcome:?}");
    let task = store.get_task("goal").await.unwrap().unwrap();
    assert_eq!(task.status, "needs_human");
    assert_eq!(task.pause_reason.as_deref(), Some("model_tier_exceeded"));
    assert!(!crate::pause_reason::PauseReason::ModelTierExceeded.observer_may_autoclose());
}

#[test]
fn direct_api_candidates_filtered() {
    let f = Fixture::new();
    assert_eq!(super::filter_candidates(f.path(), "worker", vec!["expensive".into(), "cheap".into()]).unwrap(), ["cheap"]);
    assert!(matches!(super::filter_candidates(f.path(), "worker", vec!["expensive".into()]), Err(TierRefusal::Exceeded { .. })));
    std::fs::write(f.path().join("config.toml"), "[broken").unwrap();
    assert_eq!(super::filter_candidates(f.path(), "worker", vec!["cheap".into()]), Err(TierRefusal::ConfigUnreadable));
}

#[test]
fn entry_gate_checks_substituted_model() {
    let f = Fixture::new();
    f.employee("codex", "sonnet", "");
    assert!(require(f.path(), Some("worker"), "sonnet", TierSite::Primary).is_ok());
    let error = crate::entry_gate::check_task_assignee(f.path(), "worker").unwrap_err();
    assert_eq!(error.code(), "model_tier_exceeded");
}

#[tokio::test]
async fn openai_compat_runtime_checks() {
    let f = Fixture::new();
    let runtime = crate::runtime::openai_compat::OpenAiCompatRuntime::new();
    let context = f.context("expensive");
    let prompt = crate::session_notice::PreparedPrompt::data("hi");
    let error = runtime.execute_prepared(&prompt, &context).await.unwrap_err();
    assert_eq!(crate::entry_gate::background_refusal_code(&error), Some("model_tier_exceeded"));
    let error = runtime.execute_sse_streaming(&prompt, &context).await.unwrap_err();
    assert_eq!(crate::entry_gate::background_refusal_code(&error), Some("model_tier_exceeded"));
}

#[tokio::test]
async fn authority_change_between_selection_and_transport_denies() {
    let f = Fixture::new();
    let permit = require(f.path(), Some("worker"), "cheap", TierSite::Utility).unwrap();
    permit.scope(async {
        f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member").unwrap();
        assert!(duduclaw_core::autonomy_handoff::admit().await.is_err());
    }).await;
}

#[tokio::test]
async fn detached_transport_retains_tier_permit() {
    let f = Fixture::new();
    let permit = require(f.path(), Some("worker"), "cheap", TierSite::Utility).unwrap();
    let captured = permit.scope(async { duduclaw_core::autonomy_handoff::capture() }).await;
    assert!(captured.is_some());
    f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member").unwrap();
    let refused = tokio::spawn(duduclaw_core::autonomy_handoff::restore(captured, async {
        duduclaw_core::autonomy_handoff::admit().await.is_err()
    })).await.unwrap();
    assert!(refused);
}

#[tokio::test]
async fn native_spawn_boundary_revalidates_retained_permit() {
    let f = Fixture::new();
    let permit = require(f.path(), Some("worker"), "cheap", TierSite::Primary).unwrap();
    f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member").unwrap();
    let error = permit.scope(async {
        let mut command = tokio::process::Command::new("duduclaw-tier-test-must-not-start");
        duduclaw_execution::command::spawn(&mut command,
            duduclaw_core::execution_gate::ExecutionClass::EmployeeMain, false).await.err().unwrap()
    }).await;
    assert_eq!(crate::entry_gate::background_refusal_code(&error.to_string()), Some("model_tier_caps_unreadable"));
}

#[tokio::test]
async fn agentless_utility_label_retains_autonomous_employee_ceiling() {
    let f = Fixture::new();
    crate::autonomous_runtime::scope(f.path(), "worker", &[], async {
        assert!(matches!(require(f.path(), None, "expensive", TierSite::Utility), Err(TierRefusal::Exceeded { .. })));
    }).await;
}

#[tokio::test]
async fn role_ephemeral_identity_does_not_lose_parent_cap() {
    let f = Fixture::new();
    super::scope_owner("worker", async {
        assert!(matches!(require(f.path(), Some("ephemeral-role"), "expensive", TierSite::Primary), Err(TierRefusal::Exceeded { .. })));
        assert!(matches!(require(f.path(), None, "expensive", TierSite::Utility), Err(TierRefusal::Exceeded { .. })));
    }).await;
}

#[test]
fn refusal_codes_and_three_languages_are_preserved() {
    let f = Fixture::new();
    let refusal = require(f.path(), Some("worker"), "expensive", TierSite::Primary).unwrap_err();
    let error = refusal.clone().into_error();
    let entry = crate::entry_gate::background_entry_refusal(&error).unwrap();
    for lang in ["zh-TW", "en", "ja-JP"] {
        let text = entry.user_text("webchat:test", Some(lang), "test-turn");
        assert!(text.contains("model_tier_exceeded"));
        assert!(text.contains(&refusal.user_text(Some(lang))));
    }
}

// Tokenize code, not comments/string contents. Character indices avoid UTF-8
// slicing, and nested comments/raw strings cannot manufacture a guard token.
fn tokens(source: &str) -> Vec<String> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() { i += 1; continue; }
        if chars.get(i..i + 2) == Some(&['/', '/'][..]) {
            while i < chars.len() && chars[i] != '\n' { i += 1; }
            continue;
        }
        if chars.get(i..i + 2) == Some(&['/', '*'][..]) {
            i += 2;
            let mut depth = 1;
            while i < chars.len() && depth > 0 {
                if chars.get(i..i + 2) == Some(&['/', '*'][..]) { depth += 1; i += 2; }
                else if chars.get(i..i + 2) == Some(&['*', '/'][..]) { depth -= 1; i += 2; }
                else { i += 1; }
            }
            continue;
        }
        let raw_start = if matches!(chars[i], 'b' | 'c') && chars.get(i + 1) == Some(&'r') { i + 1 } else { i };
        if chars[raw_start] == 'r' {
            let mut quote = raw_start + 1;
            while chars.get(quote) == Some(&'#') { quote += 1; }
            if chars.get(quote) == Some(&'"') {
                let hashes = quote - raw_start - 1;
                i = quote + 1;
                while i < chars.len() {
                    if chars[i] == '"' && (1..=hashes).all(|n| chars.get(i + n) == Some(&'#')) { i += hashes + 1; break; }
                    i += 1;
                }
                out.push("literal".into()); continue;
            }
        }
        let character = chars[i] == '\'' && (chars.get(i + 2) == Some(&'\'') || chars.get(i + 1) == Some(&'\\'));
        if chars[i] == '"' || character {
            let quote = chars[i]; i += 1;
            while i < chars.len() {
                if chars[i] == '\\' { i += 2; }
                else if chars[i] == quote { i += 1; break; }
                else { i += 1; }
            }
            out.push("literal".into()); continue;
        }
        if chars[i].is_alphabetic() || chars[i] == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') { i += 1; }
            out.push(chars[start..i].iter().collect());
        } else { out.push(chars[i].to_string()); i += 1; }
    }
    out
}
fn closing(tokens: &[String], start: usize, open: &str, close: &str) -> usize {
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().skip(start) {
        if token == open { depth += 1; }
        if token == close { depth -= 1; if depth == 0 { return i; } }
    }
    panic!("unbalanced source item at {start}")
}
pub(super) fn production_tokens(source: &str) -> Vec<String> {
    let all = tokens(source);
    let mut result = Vec::new();
    let mut i = 0;
    while i < all.len() {
        if all[i] == "#" && all.get(i + 1).is_some_and(|t| t == "[") {
            let end = closing(&all, i + 1, "[", "]");
            let attr = &all[i + 2..end];
            let test = attr == ["cfg", "(", "test", ")"] || attr == ["test"]
                || attr == ["tokio", ":", ":", "test"]
                || (attr.first().is_some_and(|s| s == "tokio") && attr.iter().any(|s| s == "test"));
            if test {
                let mut item = end + 1;
                while all.get(item) == Some(&"#".to_string()) { item = closing(&all, item + 1, "[", "]") + 1; }
                if all.get(item).is_some_and(|t| t == "mut") { item += 1; }
                if all.get(item + 1).is_some_and(|t| t == ",") {
                    i = item + 2;
                    continue;
                }
                // cfg(test) also annotates struct fields/initializers. Do not
                // consume the surrounding production function looking for a block.
                if all.get(item + 1).is_some_and(|t| t == ":")
                    && all.get(item + 2).is_none_or(|t| t != ":") {
                    let mut angles = 0usize;
                    while item < all.len() {
                        match all[item].as_str() {
                            "(" => item = closing(&all, item, "(", ")"),
                            "[" => item = closing(&all, item, "[", "]"),
                            "{" => item = closing(&all, item, "{", "}"),
                            "<" => angles += 1,
                            ">" => angles = angles.saturating_sub(1),
                            "," if angles == 0 => break,
                            "}" | ")" => break,
                            _ => {},
                        }
                        item += 1;
                    }
                    // A final cfg(test) field need not have a trailing comma.
                    // Preserve the enclosing production struct/argument delimiter.
                    i = if all.get(item).is_some_and(|token| token == "}" || token == ")") { item } else { item + 1 };
                    continue;
                }
                // A cfg(test) statement can be a tail expression without a
                // semicolon. Keep its enclosing production delimiter intact.
                let mut angles = 0usize;
                while item < all.len() {
                    match all[item].as_str() {
                        "(" => item = closing(&all, item, "(", ")") + 1,
                        "[" => item = closing(&all, item, "[", "]") + 1,
                        "{" => { item = closing(&all, item, "{", "}") + 1; break; },
                        "}" | ")" => break,
                        ";" => { item += 1; break; },
                        "," if angles == 0 => { item += 1; break; },
                        "<" => { angles += 1; item += 1; },
                        ">" => { angles = angles.saturating_sub(1); item += 1; },
                        _ => item += 1,
                    }
                }
                i = item;
                continue;
            }
        }
        result.push(all[i].clone()); i += 1;
    }
    result
}
pub(super) fn functions(tokens: &[String]) -> Vec<(String, &[String])> {
    let mut result = Vec::new();
    for i in 0..tokens.len().saturating_sub(1) {
        if tokens[i] != "fn" || tokens[i + 1] == "(" { continue; }
        let mut start = i + 2;
        while start < tokens.len() && tokens[start] != "{" && tokens[start] != ";" {
            start = match tokens[start].as_str() {
                "(" => closing(tokens, start, "(", ")") + 1,
                "[" => closing(tokens, start, "[", "]") + 1,
                _ => start + 1,
            };
        }
        if tokens.get(start).is_none_or(|t| t != "{") { continue; }
        let end = closing(tokens, start, "{", "}");
        result.push((tokens[i + 1].clone(), &tokens[start + 1..end]));
    }
    result
}
pub(super) fn sequence(tokens: &[String], wanted: &[&str]) -> bool {
    tokens.windows(wanted.len()).any(|part| part.iter().map(String::as_str).eq(wanted.iter().copied()))
}
fn guarded(body: &[String]) -> bool { sequence(body, &["model_tier", ":", ":", "require", "("]) }
pub(super) fn walk(dir: &Path, paths: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { walk(&path, paths); }
        else if path.extension().is_some_and(|ext| ext == "rs") { paths.push(path); }
    }
}

#[test]
fn model_tier_gate_parity() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new(); walk(&root, &mut paths);
    let mut seen = BTreeSet::new();
    let mut missing = Vec::new();
    for path in paths {
        let relative = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        if relative.split('/').any(|p| p == "tests" || p.ends_with("_tests.rs") || p == "tests.rs") { continue; }
        let code = production_tokens(&std::fs::read_to_string(&path).unwrap());
        for (name, body) in functions(&code) {
            // These two policy primitives are also used by configuration
            // validation (P5), and have no employee/execution identity.
            if relative == "product_policy.rs" && matches!(name.as_str(), "validate_table" | "require_substituted_catalog_model") { continue; }
            // Pure model-policy helper is enforced by run_fallback_chain before its tier gate.
            if relative == "failover.rs" && name == "require_fallback_model" { continue; }
            let policy = sequence(body, &["require_model", "("]) || sequence(body, &["require_substituted_catalog_model", "("]);
            if policy && !guarded(body) { missing.push(format!("{relative}::{name}")); }
            if guarded(body) {
                assert!(sequence(body, &[".", "revalidate", "("]) || sequence(body, &[".", "scope", "("]),
                    "tier permit is neither revalidated nor retained for transport: {relative}::{name}");
                seen.insert(format!("{relative}::{name}"));
            }
        }
    }
    assert!(missing.is_empty(), "model selection lacks the shared tier gate: {missing:?}");
    // Pin sites without product-policy calls too. Removing/renaming a guarded
    // boundary requires updating this reviewed inventory rather than hiding it.
    for site in [
        "entry_gate.rs::check_artifact_with_settings", "runtime_dispatch.rs::run_agent_prompt_inner_accounted",
        "runtime_dispatch.rs::dispatch_utility_prompt", "failover.rs::execute_with_failover_detailed",
        "failover.rs::after_claude_failure", "failover.rs::run_fallback_chain", "failover/model.rs::tier_allows",
        "team_composer.rs::check_team_tiers", "team_composer.rs::run_member", "team_composer.rs::run_verifier",
        "claude_runner.rs::call_claude_for_agent_resolved", "claude_runner.rs::try_direct_api", "claude_runner.rs::try_direct_api_chain", "claude_runner.rs::call_claude_streaming",
        "claude_runner.rs::complete", "claude_runner.rs::stream", "claude_runner.rs::call_local_inference_raw",
        "direct_api.rs::call_moa_model", "channel_reply/cli_env.rs::spawn_claude_cli_with_env",
        "channel_reply/direct_api.rs::call_direct_api_delegate", "runtime/claude.rs::execute_prepared",
        "runtime/codex.rs::execute_prepared", "runtime/grok.rs::execute_prepared", "runtime/generic_cli.rs::execute_prepared",
        "runtime/openai_compat.rs::execute_prepared", "runtime/openai_compat.rs::execute_protected",
        "runtime/openai_compat.rs::execute_sse_streaming", "task_sandbox.rs::dispatch", "task_sandbox.rs::run",
        "night_llm.rs::infer", "skill_synthesis_pipeline/pipeline.rs::graduate_trajectories",
        "isolation_mcp/runtime.rs::execute_native", "isolation_mcp/runtime.rs::spawn_claude", "model_tier/remote.rs::handle",
    ] { assert!(seen.contains(site), "missing reviewed model gate: {site}"); }

    for (file, function) in [
        ("process_group.rs", "spawn_model_bound"),
        ("runtime/openai_compat.rs", "execute_plain"),
        ("runtime/openai_compat.rs", "execute_sse_streaming"),
        ("isolation_mcp/runtime.rs", "collect_native_pty"),
        ("../../duduclaw-core/src/autonomy_handoff.rs", "admit"),
        ("../../duduclaw-execution/src/local.rs", "spawn"),
        ("../../duduclaw-execution/src/command.rs", "protected"),
    ] {
        let code = production_tokens(&std::fs::read_to_string(root.join(file)).unwrap());
        let items = functions(&code);
        let (_, body) = items.iter().find(|(name, _)| name == function).expect("transport boundary exists");
        let check = if file.contains("duduclaw-execution") { "revalidate_inherited_model" } else { "revalidate" };
        assert!(sequence(body, &["model_handoff", ":", ":", check, "("]),
            "missing final transport revalidation: {file}::{function}");
    }
}

#[test]
fn parity_scanner_rejects_unguarded_site_and_ignores_comments_and_strings() {
    let source = r##"fn unguarded() { require_model(policy, model); /* model_tier::require( */ let s = r#"model_tier::require("#; }
        #[cfg(test)] mod tests { fn example() { require_model(p, m); } }
        fn guarded() { model_tier::require(h, a, m, s); require_model(p, m); }"##;
    let code = production_tokens(source);
    let bodies = functions(&code);
    assert_eq!(bodies.len(), 2);
    assert!(!guarded(bodies[0].1));
    assert!(guarded(bodies[1].1));
}

#[tokio::test]
async fn provider_guard_retains_tier_permit_after_scope_exits() {
    let f = Fixture::new();
    let tier = require(f.path(), Some("worker"), "cheap", TierSite::Primary).unwrap();
    let guard = tier.scope(duduclaw_core::autonomy_handoff::admit()).await.unwrap();
    assert!(guard.revalidate_model().is_ok());
    f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member").unwrap();
    assert!(guard.revalidate_model().is_err());
}

#[tokio::test]
async fn detached_transport_without_capture_restore_is_refused() {
    let f = Fixture::new();
    let permit = require(f.path(), Some("worker"), "cheap", TierSite::Primary).unwrap();
    permit.scope(async {
        assert!(duduclaw_core::autonomy_handoff::admit().await.is_ok());
        tokio::spawn(async {
            assert_eq!(duduclaw_core::model_handoff::revalidate().unwrap_err(), "model_call_scope_missing");
            assert!(duduclaw_core::autonomy_handoff::admit().await.is_err());
        }).await.unwrap();
    }).await;
}

#[tokio::test]
async fn explicit_host_permit_allows_utility_but_does_not_replace_employee_authority() {
    let f = Fixture::new();
    assert!(duduclaw_core::autonomy_handoff::admit().await.is_err());
    let host = require(f.path(), None, "cheap", TierSite::Utility).unwrap();
    host.clone().scope(async {
        assert!(duduclaw_core::autonomy_handoff::admit().await.is_ok());
        let captured = duduclaw_core::autonomy_handoff::capture();
        assert!(tokio::spawn(duduclaw_core::autonomy_handoff::restore(captured, async {
            duduclaw_core::autonomy_handoff::admit().await.is_ok()
        })).await.unwrap());
    }).await;
    let employee = require(f.path(), Some("worker"), "cheap", TierSite::Primary).unwrap();
    employee.scope(async {
        f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member").unwrap();
        host.scope(async {
            assert!(duduclaw_core::autonomy_handoff::admit().await.is_err());
        }).await;
    }).await;
}
