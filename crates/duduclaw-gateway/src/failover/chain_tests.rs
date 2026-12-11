//! Ordered runtime fallback regression tests; no provider processes or network.
use super::*;
use std::sync::{Arc, Mutex};
use duduclaw_core::effort::Effort;

type Calls = Arc<Mutex<Vec<(RuntimeType, String, Option<Effort>)>>>;

struct Stub {
    runtime: RuntimeType,
    result: Result<&'static str, String>,
    calls: Calls,
    resource_failure: bool,
}

#[async_trait::async_trait]
impl crate::runtime::AgentRuntime for Stub {
    fn name(&self) -> &str { self.runtime.as_str() }
    async fn is_available(&self) -> bool { true }
    async fn execute_prepared(&self, _: &crate::session_notice::PreparedPrompt, ctx: &RuntimeContext) -> Result<RuntimeResponse, String> {
        self.calls.lock().unwrap().push((self.runtime, ctx.model.clone(), ctx.effort));
        if self.resource_failure {
            // The spawn-resource fixture is Unix-only (process_group.rs).
            #[cfg(unix)]
            crate::process_group::test_spawn_resource_error(libc::EAGAIN).await?;
        }
        self.result.clone().map(|content| RuntimeResponse {
            content: content.into(), model_used: ctx.model.clone(),
            runtime_name: self.runtime.as_str().into(), ..Default::default()
        })
    }
}

fn registry(entries: &[(RuntimeType, Result<&'static str, String>)], calls: &Calls, resource: Option<RuntimeType>) -> RuntimeRegistry {
    let map = entries.iter().map(|(runtime, result)| (*runtime, Box::new(Stub {
        runtime: *runtime, result: result.clone(), calls: calls.clone(), resource_failure: resource == Some(*runtime),
    }) as Box<dyn crate::runtime::AgentRuntime>)).collect();
    RuntimeRegistry::with_runtimes(map)
}

fn context(home: &std::path::Path) -> RuntimeContext {
    RuntimeContext {
        native: None,
        agent_dir: None, home_dir: home.into(), agent_id: "worker".into(),
        system_prompt: String::new(), model: "claude-haiku-4-5".into(), max_tokens: 16,
        preferred_provider: None, conversation_history: vec![], capabilities: None,
        account_pool: vec![], effort: Some(Effort::Low), default_effort: Some(Effort::Low),
        effort_by_runtime: [(RuntimeType::Codex, Effort::XHigh), (RuntimeType::Grok, Effort::High)].into_iter().collect(),
        explicit_effort: false, allow_cross_family_failover: true,
    }
}

fn failed() -> Result<&'static str, String> { Err("503 overloaded".into()) }
fn ran(calls: &Calls) -> Vec<RuntimeType> { calls.lock().unwrap().iter().map(|call| call.0).collect() }

const CHAIN: [RuntimeType; 3] = [RuntimeType::Codex, RuntimeType::Grok, RuntimeType::OpenAiCompat];

#[tokio::test]
async fn second_hop_runs_after_first_fails() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], failed()),
        (CHAIN[1], Ok("second")), (CHAIN[2], Ok("must not run"))], &calls, None);
    let response = FailoverManager::new(60).execute_with_failover_detailed(
        &reg, &RuntimeType::Claude, &CHAIN, "hi", &context(home.path()), &[]).await.unwrap();
    assert_eq!(response.runtime_name, "grok");
    assert_eq!(ran(&calls), [RuntimeType::Claude, CHAIN[0], CHAIN[1]]);
}

#[tokio::test]
async fn third_hop_runs_after_two_fail() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], failed()),
        (CHAIN[1], Ok(" ")), (CHAIN[2], Ok("third"))], &calls, None);
    let response = FailoverManager::new(60).execute_with_failover_detailed(
        &reg, &RuntimeType::Claude, &CHAIN, "hi", &context(home.path()), &[]).await.unwrap();
    assert_eq!(response.runtime_name, "openai_compat");
    assert_eq!(ran(&calls), [RuntimeType::Claude, CHAIN[0], CHAIN[1], CHAIN[2]]);
}

#[tokio::test]
async fn cooldown_hop_skipped() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], Ok("must not run")),
        (CHAIN[1], failed())], &calls, None);
    let manager = FailoverManager::new(3600);
    for _ in 0..3 { manager.record_failure(&CHAIN[0]).await; }
    let failure = manager.execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN[..2], "hi", &context(home.path()), &[]).await.unwrap_err();
    assert_eq!(ran(&calls), [RuntimeType::Claude, CHAIN[1]]);
    assert_eq!(failure.steps[1].outcome, RuntimeStepOutcome::Cooldown);
}

#[tokio::test]
async fn unregistered_hop_skipped() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[1], Ok("second"))], &calls, None);
    let response = FailoverManager::new(60).execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN[..2], "hi", &context(home.path()), &[]).await.unwrap();
    assert_eq!(response.runtime_name, "grok");
    assert_eq!(ran(&calls), [RuntimeType::Claude, CHAIN[1]]);
}

#[tokio::test]
async fn policy_refused_hop_continues() {
    let home = test_home();
    std::fs::write(home.path().join("config.toml"), "[product]\nprofile='restricted'\n").unwrap();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Grok, failed()), (RuntimeType::Claude, Ok("must not run")),
        (RuntimeType::Codex, Ok("must not run")), (RuntimeType::OpenAiCompat, Ok("allowed"))], &calls, None);
    let mut ctx = context(home.path());
    ctx.model = "grok-4.1-fast".into();
    let response = FailoverManager::new(60).execute_with_failover_detailed(&reg, &RuntimeType::Grok,
        &[RuntimeType::Claude, RuntimeType::Codex, RuntimeType::OpenAiCompat], "hi", &ctx, &[]).await.unwrap();
    assert_eq!(response.runtime_name, "openai_compat");
    assert_eq!(ran(&calls), [RuntimeType::Grok, RuntimeType::OpenAiCompat]);
}

async fn stopped_on_first_hop(error: String, resource: bool) -> RuntimeDispatchFailure {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], Err(error)),
        (CHAIN[1], Ok("must not run")), (CHAIN[2], Ok("must not run"))], &calls,
        resource.then_some(CHAIN[0]));
    let manager = FailoverManager::new(60);
    let failure = manager.execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN, "hi", &context(home.path()), &[]).await.unwrap_err();
    assert_eq!(ran(&calls), [RuntimeType::Claude, CHAIN[0]]);
    assert_eq!(manager.health_summary().await.iter().find(|h| h.runtime_type == CHAIN[0]).unwrap().consecutive_failures, 0);
    failure
}

#[tokio::test]
async fn employee_budget_refusal_stops_chain() {
    let error = format!("{}cap reached", crate::budget::BUDGET_REFUSAL_PREFIX);
    assert_eq!(stopped_on_first_hop(error.clone(), false).await.legacy_message(), error);
}

#[tokio::test]
async fn employee_budget_gate_refusal_stops_before_handoff() {
    let home = test_home();
    let agent = home.path().join("agents/worker");
    std::fs::create_dir_all(&agent).unwrap();
    // Unreadable employee budget settings must deny before any fallback runs.
    std::fs::write(agent.join("agent.toml"), "[budget\n").unwrap();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], Ok("must not run")),
        (CHAIN[1], Ok("must not run")), (CHAIN[2], Ok("must not run"))], &calls, None);
    let mut ctx = context(home.path());
    ctx.agent_dir = Some(agent);
    let failure = FailoverManager::new(60).execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN, "hi", &ctx, &[]).await.unwrap_err();
    assert_eq!(failure.preflight.as_ref().unwrap().kind, RuntimePreflightKind::Budget);
    assert!(crate::budget::budget_refusal_message(&failure.legacy_message()).is_some());
    assert_eq!(failure.steps.len(), 4);
    assert_eq!(ran(&calls), [RuntimeType::Claude]);
}

#[tokio::test]
async fn background_refusal_stops_chain() {
    let error = crate::entry_gate::background_refusal(&crate::entry_gate::EntryRefusal::AgentNotFound);
    assert_eq!(stopped_on_first_hop(error.clone(), false).await.legacy_message(), error);
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_resource_stops_chain() {
    let failure = stopped_on_first_hop("unused".into(), true).await;
    assert_eq!(failure.spawn_resource.unwrap().code(), libc::EAGAIN);
}

#[tokio::test]
async fn autonomy_refusal_stops_chain() {
    let error = "AUTONOMY_PAUSED: paused".to_owned();
    assert_eq!(stopped_on_first_hop(error.clone(), false).await.legacy_message(), error);
}

#[tokio::test]
async fn each_hop_picks_own_model() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], failed()),
        (CHAIN[1], failed()), (CHAIN[2], Ok("third"))], &calls, None);
    let models = vec!["gpt-5.4".into(), "grok-4.1-fast".into()];
    let response = FailoverManager::new(60).execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN, "hi", &context(home.path()), &models).await.unwrap();
    assert_eq!(response.runtime_name, "openai_compat");
    let calls = calls.lock().unwrap();
    assert_eq!(calls[1], (RuntimeType::Codex, "gpt-5.4".into(), Some(Effort::XHigh)));
    assert_eq!(calls[2], (RuntimeType::Grok, "grok-4.1-fast".into(), Some(Effort::High)));
    for (runtime, model, _) in calls.iter() {
        assert!(crate::runtime_config::model_matches_provider(model, *runtime));
    }
}

#[tokio::test]
async fn failure_records_every_hop() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], failed()),
        (CHAIN[1], failed()), (CHAIN[2], Ok(""))], &calls, None);
    let failure = FailoverManager::new(60).execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN, "hi", &context(home.path()), &[]).await.unwrap_err();
    assert_eq!(failure.steps.len(), 4);
    assert_eq!(failure.audit_steps().as_array().unwrap().len(), 4);
    assert_eq!(failure.steps.iter().map(|step| step.runtime).collect::<Vec<_>>(), ran(&calls));
    assert_eq!(failure.steps[3].outcome, RuntimeStepOutcome::Empty);
}

#[tokio::test]
async fn claude_rotation_exhausted_uses_chain() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, Ok("must not retry")), (CHAIN[0], failed()),
        (CHAIN[1], Ok("second"))], &calls, None);
    let response = FailoverManager::new(60).after_claude_failure(&reg, &CHAIN[..2],
        "hi", &context(home.path()), &[], "All accounts exhausted. Last error: 503 overloaded").await.unwrap();
    assert_eq!(response.runtime_name, "grok");
    assert_eq!(ran(&calls), [CHAIN[0], CHAIN[1]]);
}

#[tokio::test]
async fn dispatch_runs_singular_then_plural_and_records_answering_runtime() {
    use crate::runtime_dispatch::{AgentPrompt, SpawnPurpose};
    let home = test_home();
    let agent = home.path().join("agents/worker");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(agent.join("agent.toml"), "[runtime]\nprovider='claude'\nfallback='codex'\nfallbacks=['grok']\n[model]\npreferred='claude-haiku-4-5'\nfallbacks=['gpt-5.4','grok-4.1-fast']\neffort='low'\n[model.effort_by_runtime]\ncodex='xhigh'\ngrok='high'\n").unwrap();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, failed()), (CHAIN[0], failed()), (CHAIN[1], Ok("second"))], &calls, None);
    let _registry = crate::runtime_dispatch::testing::RegistryGuard::install(home.path(), reg).await;
    let outcome = Arc::new(Mutex::new(None));
    let response = crate::runtime::RUNTIME_OUTCOME.scope(outcome.clone(),
        crate::runtime_dispatch::run_agent_prompt_detailed(AgentPrompt {
            agent_dir: Some(&agent), home_dir: home.path(), agent_id: "worker", prompt: "hi",
            system_prompt: "", model: "claude-haiku-4-5", max_tokens: 16, provider_override: None,
            conversation_history: &[], request_type: crate::cost_telemetry::RequestType::Chat,
            runtime_settings: None, effort: None, allow_cross_family_failover: true,
            purpose: SpawnPurpose::EmployeeTurn,
        })).await.unwrap();
    assert_eq!(response.runtime_name, "grok");
    assert_eq!(ran(&calls), [RuntimeType::Claude, CHAIN[0], CHAIN[1]]);
    assert_eq!(calls.lock().unwrap()[1].2, Some(Effort::XHigh));
    assert_eq!(calls.lock().unwrap()[2].2, Some(Effort::High));
    assert_eq!(*outcome.lock().unwrap(), Some(crate::runtime::RuntimeOutcome {
        runtime: RuntimeType::Grok, model: "grok-4.1-fast".into(),
    }));
}

#[tokio::test]
async fn prompt_limit_skips_first_hop_and_runs_later_unlimited_runtime() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, Ok("must not retry")),
        (RuntimeType::Grok, Ok("must not run")), (RuntimeType::Codex, Ok("allowed"))], &calls, None);
    let error = crate::runtime::prompt_budget::prompt_too_large_error("claude");
    let chain = [RuntimeType::Grok, RuntimeType::Codex];
    assert!(claude_runtime_fallback_eligible(&error, &chain));
    let response = FailoverManager::new(60).after_claude_failure(&reg, &chain, "hi",
        &context(home.path()), &[], &error).await.unwrap();
    assert_eq!(response.runtime_name, "codex");
    assert_eq!(ran(&calls), [RuntimeType::Codex]);
}

#[tokio::test]
async fn primary_refusal_records_all_skipped_hops() {
    let home = test_home();
    let calls = Calls::default();
    let reg = registry(&[(RuntimeType::Claude, Err("400 bad request".into()))], &calls, None);
    let failure = FailoverManager::new(60).execute_with_failover_detailed(&reg, &RuntimeType::Claude,
        &CHAIN, "hi", &context(home.path()), &[]).await.unwrap_err();
    assert_eq!(failure.steps.len(), 4);
    assert!(failure.steps.iter().skip(1).all(|step| matches!(step.outcome, RuntimeStepOutcome::Skipped(_))));
    assert_eq!(ran(&calls), [RuntimeType::Claude]);
}

#[test]
fn runtime_chain_never_repeats_primary_or_exceeds_three_hops() {
    assert_eq!(bounded_chain(RuntimeType::Claude, &[RuntimeType::Claude, CHAIN[0], CHAIN[0],
        CHAIN[1], CHAIN[2], RuntimeType::Qwen]), CHAIN);
}


mod vendor_budget {
    use super::*;

    #[tokio::test]
    async fn hop_vendor_refused_continues_chain() {
        let home = test_home();
        std::fs::write(home.path().join("config.toml"),
            "[account_loading]\ninherit_host_credentials = false\n[vendor_budgets.openai]\nmonthly_cents = 0").unwrap();
        let calls = Calls::default();
        let chain = [RuntimeType::OpenAiCompat, RuntimeType::Grok];
        let reg = registry(&[(RuntimeType::Claude, failed()), (chain[0], Ok("must not run")),
            (chain[1], Ok("next vendor"))], &calls, None);
        let mut ctx = context(home.path());
        ctx.preferred_provider = Some("openai".into());
        let manager = FailoverManager::new(60);
        let response = manager.execute_with_failover_detailed(&reg, &RuntimeType::Claude,
            &chain, "hi", &ctx, &[]).await.unwrap();
        assert_eq!(response.runtime_name, "grok");
        assert_eq!(ran(&calls), [RuntimeType::Claude, RuntimeType::Grok]);
        let failing = registry(&[(RuntimeType::Claude, failed()), (chain[0], Ok("must not run")),
            (chain[1], failed())], &Calls::default(), None);
        let failure = FailoverManager::new(60).execute_with_failover_detailed(&failing, &RuntimeType::Claude,
            &chain, "hi", &ctx, &[]).await.unwrap_err();
        assert_eq!(failure.steps[1].outcome, RuntimeStepOutcome::VendorBudgetRefused);
        assert_eq!(failure.steps[2].runtime, RuntimeType::Grok);
        // A refused primary vendor also hands over without invoking that runtime.
        ctx.model = "gpt-4o".into();
        let primary = registry(&[(chain[0], Ok("must not run")), (chain[1], Ok("next"))], &Calls::default(), None);
        let response = FailoverManager::new(60).execute_with_failover_detailed(&primary, &chain[0],
            &chain[1..], "hi", &ctx, &[]).await.unwrap();
        assert_eq!(response.runtime_name, "grok");
    }
}
