use super::*;

fn account_with_credentials_dir(dir: PathBuf) -> Account {
    Account {
        id: "test".to_string(),
        auth_method: AuthMethod::OAuth,
        provider: "anthropic".to_string(),
        base_url: None,
        allow_private_network: false,
        cli_use: false,
        priority: 1,
        monthly_budget_cents: 0,
        tags: vec![],
        profile: "default".to_string(),
        email: String::new(),
        subscription: "max".to_string(),
        label: "test".to_string(),
        expires_at: None,
        api_key: String::new(),
        oauth_token: None,
        credentials_dir: Some(dir),
        is_healthy: true,
        consecutive_errors: 0,
        spent_this_month: 0,
        vendor_budget_blocked: false,
        cooldown_until: None,
        last_used: None,
        total_requests: 0,
        credential_state: CredentialState::Unverified,
        auth_dead_strikes: 0,
        next_probe_at: None,
        probe_failures: 0,
    }
}

/// The default pool member must remove ambient tenant/profile selectors so
/// Claude CLI uses its default keychain without CLAUDE_CONFIG_DIR being set.
#[tokio::test]
async fn default_pool_account_replaces_ambient_profile() {
    let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
    let default_dir = dirs::home_dir().expect("home").join(".claude");
    rotator.push_account_for_test(account_with_credentials_dir(default_dir)).await;
    let selected = rotator.select_with_strict_pool_excluding(&["test".into()], &[]).await.unwrap();
    let mut cmd = tokio::process::Command::new("never-spawned");
    duduclaw_core::spawn_env::apply_agent_cli_env_allowlist(&mut cmd);
    cmd.env("CLAUDE_CONFIG_DIR", "/fixture/tenant-b");
    cmd.env("CLAUDE_CODE_OAUTH_TOKEN", "fixture-b");
    cmd.env("ANTHROPIC_API_KEY", "fixture-b");
    duduclaw_core::spawn_env::apply_claude_account_env(&mut cmd, &selected.env_vars);
    let env: HashMap<_, _> = cmd.as_std().get_envs().collect();
    // After env_clear(), env_remove() can delete the entry entirely rather
    // than retaining an explicit None; neither form inherits tenant B.
    assert!(env.get(std::ffi::OsStr::new("CLAUDE_CONFIG_DIR")).copied().flatten().is_none());
    assert!(env.get(std::ffi::OsStr::new("CLAUDE_CODE_OAUTH_TOKEN")).copied().flatten().is_none());
    assert!(env.get(std::ffi::OsStr::new("ANTHROPIC_API_KEY")).copied().flatten().is_none());
}

#[test]
fn build_default_profile_env_does_not_set_claude_config_dir() {
    let default_dir = dirs::home_dir().expect("home").join(".claude");
    let env = build_account_env(&account_with_credentials_dir(default_dir));
    assert!(!env.env_vars.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(env.env_vars.get("ANTHROPIC_API_KEY").map(String::as_str), Some(""));
}

#[test]
fn build_non_default_profile_env_sets_claude_config_dir() {
    let profile_dir = dirs::home_dir().expect("home").join(".claude/profiles/work");
    let env = build_account_env(&account_with_credentials_dir(profile_dir.clone()));
    assert_eq!(
        env.env_vars.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(profile_dir.to_string_lossy().as_ref())
    );
}

/// A non-default profile directory (e.g. `~/.claude/profiles/work`)
/// MUST still have `CLAUDE_CONFIG_DIR` injected, otherwise claude CLI
/// wouldn't know to pick up that profile's credentials.
#[tokio::test]
async fn non_default_profile_dir_still_sets_claude_config_dir() {
    let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
    let profile_dir = dirs::home_dir()
        .expect("home")
        .join(".claude/profiles/work");
    rotator
        .push_account_for_test(account_with_credentials_dir(profile_dir.clone()))
        .await;

    let env = rotator.select().await.expect("should select account");
    assert_eq!(
        env.env_vars.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(profile_dir.to_string_lossy().as_ref())
    );
}

/// v1.61.0 regression guard: a `setup-token` session must put the token ON
/// the account, not rely on the child inheriting it.
///
/// The P3 env scrub drops `*_TOKEN` from the spawn environment, so an
/// account with `oauth_token: None` and no real keychain hands the spawned
/// CLI nothing — every dispatch failed `authentication_failed` while a
/// manual `claude -p` in the same container still worked. Asserting on the
/// built env (not on the detection function, which shells out to `claude`)
/// keeps this hermetic.
#[test]
fn setup_token_account_injects_the_token_into_spawn_env() {
    let mut acct = oauth_account("oauth-default");
    acct.oauth_token = Some("sk-ant-oat01-test".to_string());
    acct.credentials_dir = Some(std::path::PathBuf::from("/home/x/.claude"));

    let env = build_account_env(&acct);

    assert_eq!(
        env.env_vars.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some("sk-ant-oat01-test"),
        "a setup-token account must inject its token explicitly — the spawn \
             env allowlist will not carry it ambiently"
    );
}

/// Build an available OAuth account with an explicit setup-token so it
/// passes `is_available()` without touching the OS keychain.
fn oauth_account(id: &str) -> Account {
    Account {
        id: id.to_string(),
        auth_method: AuthMethod::OAuth,
        provider: "anthropic".to_string(),
        base_url: None,
        allow_private_network: false,
        cli_use: false,
        priority: 1,
        monthly_budget_cents: 0,
        tags: vec![],
        profile: "default".to_string(),
        email: String::new(),
        subscription: "max".to_string(),
        label: id.to_string(),
        expires_at: None,
        api_key: String::new(),
        oauth_token: Some(format!("token-{id}")),
        credentials_dir: None,
        is_healthy: true,
        consecutive_errors: 0,
        spent_this_month: 0,
        vendor_budget_blocked: false,
        cooldown_until: None,
        last_used: None,
        total_requests: 0,
        credential_state: CredentialState::Unverified,
        auth_dead_strikes: 0,
        next_probe_at: None,
        probe_failures: 0,
    }
}

/// L4 regression: the `LeastCost` strategy must rotate fairly among
/// equal-cost (equal-spend) OAuth accounts instead of always returning
/// the first one. We simulate the realistic flow where each selection is
/// followed by `on_success`, which stamps `last_used` and makes the
/// least-recently-used tiebreaker advance to the next account.
#[tokio::test]
async fn least_cost_rotates_among_equal_cost_oauth_accounts() {
    let rotator = AccountRotator::new(RotationStrategy::LeastCost, 120);
    rotator.push_account_for_test(oauth_account("a")).await;
    rotator.push_account_for_test(oauth_account("b")).await;
    rotator.push_account_for_test(oauth_account("c")).await;

    let mut seen = std::collections::HashSet::new();
    for _ in 0..3 {
        let env = rotator.select().await.expect("should select account");
        seen.insert(env.id.clone());
        // Report success with zero cost so all accounts stay equal-cost;
        // this updates `last_used` so the next select picks a different one.
        rotator.on_success(&env.id, 0).await;
    }

    assert_eq!(
        seen.len(),
        3,
        "LeastCost should rotate across all three equal-cost OAuth accounts, \
             not repeatedly pick the first; saw {seen:?}"
    );
}

/// HIGH-C regression: a foreign-provider OAuth seat (added via
/// `duduclaw auth device`, e.g. copilot/qwen) must NOT suppress the
/// Anthropic host-login auto-detect — otherwise the anthropic pool is
/// empty and every channel reply fails NoAccounts.
#[test]
fn foreign_oauth_seat_does_not_suppress_anthropic_autodetect() {
    let mut seat = oauth_account("copilot-seat");
    seat.provider = "github".to_string();
    assert!(
        should_autodetect_anthropic_oauth(&[seat]),
        "a github OAuth seat alone must still trigger anthropic auto-detect"
    );

    let mut qwen = oauth_account("qwen-seat");
    qwen.provider = "qwen".to_string();
    let mut codex = oauth_account("codex-seat");
    codex.provider = "openai".to_string();
    assert!(
        should_autodetect_anthropic_oauth(&[qwen, codex]),
        "multiple foreign seats must still trigger anthropic auto-detect"
    );
}

/// The auto-detect gate closes only when an Anthropic OAuth account is
/// already configured; an Anthropic API-key account does not close it
/// (API-key and OAuth are distinct pools by design).
#[test]
fn anthropic_oauth_account_suppresses_autodetect() {
    let anth = oauth_account("anthropic-oauth"); // provider = "anthropic"
    assert!(!should_autodetect_anthropic_oauth(&[anth]));

    // Empty pool → detect.
    assert!(should_autodetect_anthropic_oauth(&[]));

    // Mixed: foreign seat + anthropic OAuth → no detect needed.
    let mut seat = oauth_account("copilot-seat");
    seat.provider = "github".to_string();
    let anth2 = oauth_account("anthropic-oauth-2");
    assert!(!should_autodetect_anthropic_oauth(&[seat, anth2]));
}

#[derive(Clone)]
struct SelectionLogCapture(Arc<std::sync::Mutex<String>>);
impl tracing::Subscriber for SelectionLogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool { true }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id { tracing::span::Id::from_u64(1) }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Visitor<'a>(&'a mut String);
        impl tracing::field::Visit for Visitor<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(self.0, "{}={value:?};", field.name());
            }
        }
        event.record(&mut Visitor(&mut self.0.lock().unwrap()));
    }
}

#[tokio::test]
async fn selection_logs_never_include_email_or_token() {
    use tracing::instrument::WithSubscriber;
    let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
    let mut account = oauth_account("fixture-private-id");
    account.email = "fixture-private-address".into();
    account.label = account.email.clone();
    account.oauth_token = Some("fixture-private-token".into());
    rotator.push_account_for_test(account).await;
    let captured = Arc::new(std::sync::Mutex::new(String::new()));
    async {
        rotator.select().await.unwrap();
        rotator.on_rate_limited("fixture-private-id").await;
        rotator.select_with_pool(&["fixture-private-address".into()]).await;
    }.with_subscriber(SelectionLogCapture(captured.clone())).await;
    let logs = captured.lock().unwrap();
    assert!(logs.contains("Account selected for rotation"));
    for private in ["fixture-private-address", "fixture-private-token", "fixture-private-id"] {
        assert!(!logs.contains(private));
    }
    assert!(!logs.contains("email="));
}
