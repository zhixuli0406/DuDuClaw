//! Managed CLI credentials are selected once per attempt, never persisted.
use super::{RuntimeContext, RuntimeResponse};
use duduclaw_agent::account_rotator::{AccountEnv, AccountRotator, AuthFailureKind};
use std::{future::Future, sync::Mutex};

pub(super) const GROK_MANAGED_UNSUPPORTED: &str =
    "no_usable_account: managed accounts are not supported for Grok yet";

#[derive(Clone, Copy)]
pub(super) enum Rejection { Auth, RateLimit, Billing }

tokio::task_local! { static REJECTION: Mutex<Option<Rejection>>; }

/// Only call for a failed vendor invocation before any work/output. Match
/// structured codes or complete diagnostic prefixes, never arbitrary tool text.
pub(super) fn observe_rejection(diagnostic: &str) {
    let kind = diagnostic.lines().find_map(|line| {
        let line = line.trim();
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            let error = value.get("error").unwrap_or(&value);
            if let Some(code) = error.get("code").or_else(|| error.get("type")).and_then(|v| v.as_str()) {
                match code {
                    "invalid_api_key" | "authentication_error" | "authentication_failed" => return Some(Rejection::Auth),
                    "rate_limit_exceeded" | "rate_limit_error" => return Some(Rejection::RateLimit),
                    "insufficient_quota" | "billing_hard_limit_reached" => return Some(Rejection::Billing),
                    _ => {}
                }
            }
        }
        let line = line.strip_prefix("Error: ").or_else(|| line.strip_prefix("ERROR: ")).unwrap_or(line);
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("unexpected status ").or_else(|| lower.strip_prefix("http ")) {
            return match rest.split_whitespace().next()?.trim_end_matches(':') {
                "401" | "403" => Some(Rejection::Auth),
                "429" => Some(Rejection::RateLimit),
                _ => None,
            };
        }
        match lower.as_str() {
            "rate limit exceeded" | "rate limit reached" | "too many requests" => Some(Rejection::RateLimit),
            "invalid api key" | "authentication failed" | "not logged in" | "unauthorized" => Some(Rejection::Auth),
            "insufficient quota" | "billing hard limit reached" => Some(Rejection::Billing),
            _ if lower.strip_prefix("rate limit reached for ").is_some() => Some(Rejection::RateLimit),
            _ => None,
        }
    });
    if let Some(kind) = kind { note_rejection(kind); }
}

pub(super) fn has_rejection() -> bool {
    REJECTION.try_with(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).is_some()).unwrap_or(false)
}

pub(super) fn note_rejection(kind: Rejection) {
    let _ = REJECTION.try_with(|slot| *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(kind));
}

pub(super) async fn run<F, Fut>(context: &RuntimeContext, runtime: &str, vendor: &str, execute: F)
    -> Result<RuntimeResponse, String>
where F: FnMut(Option<AccountEnv>) -> Fut, Fut: Future<Output = Result<RuntimeResponse, String>> {
    let rotator = crate::claude_runner::get_rotator_cached(&context.home_dir).await
        .map_err(|_| "no_usable_account: CLI account configuration unavailable".to_string())?;
    run_with_rotator(&rotator, context, runtime, vendor, execute).await
}

pub(super) async fn run_with_rotator<F, Fut>(rotator: &AccountRotator, context: &RuntimeContext,
    runtime: &str, vendor: &str, mut execute: F) -> Result<RuntimeResponse, String>
where F: FnMut(Option<AccountEnv>) -> Fut, Fut: Future<Output = Result<RuntimeResponse, String>> {
    let mut tried = Vec::new();
    // Bound retries even if configuration is being changed concurrently.
    let attempts = rotator.status().await.len().saturating_add(1);
    for _ in 0..attempts {
        let selected = rotator.select_cli_account(vendor, &context.account_pool, &tried).await;
        // Grok 1.0.106 has no verified credential channel isolated from tools,
        // MCP sidecars and hooks. Only an explicitly unmanaged pool may reach
        // either spawn path; exhausted/unhealthy pools must not use host auth.
        if runtime == "grok" && !matches!(&selected, Ok(None)) {
            return Err(GROK_MANAGED_UNSUPPORTED.into());
        }
        let account = selected?;
        if account.is_none() && !rotator.allows_host_credentials() {
            return Err("no_usable_account: host credential inheritance is disabled".into());
        }
        // The protected adapter has its own credential protocol. Never send a
        // managed call through its host-login path or retry it unconfined.
        if account.is_some() && duduclaw_core::execution_gate::isolation_required() {
            return Err(duduclaw_agent::mcp_spawn_gate::engine_local_spawn_gate_error(
                "受管 CLI 帳號尚未支援此受保護執行路徑，這次不啟動。"));
        }
        if account.as_ref().is_some_and(|a| a.raw_key.as_deref().is_none_or(|key| key.is_empty())) {
            return Err("no_usable_account: managed CLI key unavailable".into());
        }
        let attribution = match &account {
            Some(a) => crate::cost_telemetry::AccountAttribution::managed(&a.id, vendor, &a.auth_method, runtime),
            None => crate::cost_telemetry::AccountAttribution::host(runtime, vendor,
                duduclaw_core::provider_env::resolve_env_key(vendor).is_some()),
        };
        crate::cost_telemetry::set_usage_account(attribution);
        let id = account.as_ref().map(|a| a.id.clone());
        let key = zeroize::Zeroizing::new(account.as_ref().and_then(|a| a.raw_key.clone()).unwrap_or_default());
        let (result, rejection) = REJECTION.scope(Mutex::new(None), async {
            let result = execute(account).await;
            let rejection = REJECTION.with(|slot| *slot.lock().unwrap_or_else(|e| e.into_inner()));
            (result, rejection)
        }).await;
        let result = result.map_err(|error| if key.is_empty() { error } else { error.replace(key.as_str(), "[redacted]") });
        let Some(id) = id else { return result; };
        match &result {
            Ok(response) => {
                let cost = crate::cost_telemetry::cost_for(&response.model_used, &crate::cost_telemetry::TokenUsage {
                    input_tokens: response.input_tokens, output_tokens: response.output_tokens,
                    cache_read_tokens: response.cache_read_tokens, ..Default::default()
                });
                rotator.on_success(&id, cost).await;
                return result;
            }
            Err(_) => match rejection {
                Some(Rejection::RateLimit) => rotator.on_rate_limited(&id).await,
                Some(Rejection::Auth) => rotator.on_auth_failed(&id, AuthFailureKind::InvalidToken).await,
                Some(Rejection::Billing) => rotator.on_billing_exhausted(&id).await,
                None => return result,
            },
        }
        tried.push(id);
    }
    Err("no_usable_account: cli_use accounts exhausted".into())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub async fn fixture(vendor: &str, extra: &str) -> (tempfile::TempDir, AccountRotator, RuntimeContext) {
        let home = tempfile::tempdir().unwrap();
        let text = format!("[account_loading]\ninherit_host_credentials=false\n\
            [[accounts]]\nid='managed'\ntype='api_key'\nprovider='{vendor}'\napi_key='fixture-managed-key'\ncli_use=true\n{extra}\n");
        std::fs::write(home.path().join("config.toml"), &text).unwrap();
        let rotator = AccountRotator::new(duduclaw_agent::account_rotator::RotationStrategy::Priority, 120);
        rotator.load_from_config_table(home.path(), &text.parse().unwrap()).await.unwrap();
        let context = RuntimeContext {
            native: None, agent_dir: None, system_prompt: String::new(), model: "gpt-5.4-mini".into(),
            max_tokens: 64, home_dir: home.path().into(), agent_id: "worker".into(), preferred_provider: None,
            conversation_history: vec![], capabilities: None, account_pool: vec![], effort: None,
            effort_by_runtime: Default::default(), explicit_effort: false, default_effort: None,
            allow_cross_family_failover: false,
        };
        (home, rotator, context)
    }

    pub fn response(runtime: &str) -> RuntimeResponse {
        RuntimeResponse { partial_timeout_secs: None, content: "answer".into(), input_tokens: 1_000_000,
            output_tokens: 100, cache_read_tokens: 0, model_used: "gpt-5.4-mini".into(), runtime_name: runtime.into() }
    }

    #[tokio::test]
    async fn diagnostic_matching_does_not_use_embedded_keywords() {
        REJECTION.scope(Mutex::new(None), async {
            for message in ["tool said rate limit exceeded", "HTTP 4290", "HTTP 429foo", "Unexpected status 4010",
                r#"{"error":{"code":"unrelated","message":"rate_limit_exceeded"}}"#] {
                observe_rejection(message);
                assert!(!has_rejection());
            }
            observe_rejection("Error: unexpected status 429 Too Many Requests");
            assert!(has_rejection());
        }).await;
    }
}
