use super::*;
use crate::runtime::cli_accounts::{self, tests::{fixture, response}, GROK_MANAGED_UNSUPPORTED};
use duduclaw_agent::account_rotator::{AccountRotator, RotationStrategy};

#[tokio::test]
async fn grok_cli_use_never_reaches_normal_spawn_env() {
    let (_home, rotator, context) = fixture("xai", "").await;
    let runtime = GrokRuntime { grok_path: "never-spawned".into() };
    let spawn_env = std::sync::Mutex::new(None);
    let result = cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |account| {
        let (runtime, context, spawn_env) = (&runtime, &context, &spawn_env);
        async move {
            let key = account.as_ref().and_then(|a| a.raw_key.as_deref()).unwrap_or("fixture-host-key");
            let cmd = runtime.prepare_command(&[], &[], key, context, None, None);
            *spawn_env.lock().unwrap() = Some(cmd.as_std().get_envs()
                .map(|(key, value)| (key.to_owned(), value.map(|value| value.to_owned())))
                .collect::<Vec<_>>());
            Ok(response("grok"))
        }
    }).await;
    assert_eq!(result.unwrap_err(), GROK_MANAGED_UNSUPPORTED);
    // Refusal happens before constructing any environment, including a host
    // fallback environment. No XAI_API_KEY can reach Grok or its children.
    assert!(spawn_env.into_inner().unwrap().is_none());
}

#[tokio::test]
async fn grok_cli_use_never_reaches_pty_spawn_env() {
    let (_home, rotator, context) = fixture("xai", "").await;
    let runtime = GrokRuntime { grok_path: "never-spawned".into() };
    let entered_pty = std::sync::atomic::AtomicBool::new(false);
    let result = cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |account| {
        let (runtime, context, entered_pty) = (&runtime, &context, &entered_pty);
        async move {
            entered_pty.store(true, std::sync::atomic::Ordering::SeqCst);
            let key = account.as_ref().and_then(|a| a.raw_key.as_deref()).unwrap_or("fixture-host-key");
            runtime.pty_retry(&[], &[], key, context, None, None,
                tokio::time::Instant::now() + std::time::Duration::from_secs(1), 1).await?;
            Ok(response("grok"))
        }
    }).await;
    assert_eq!(result.unwrap_err(), GROK_MANAGED_UNSUPPORTED);
    // The shared gate must stop the call before PTY cleanup/platform checks,
    // run-identity issuance, environment assembly or spawning a process.
    assert!(!entered_pty.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn grok_cli_use_fails_closed_at_runtime_entry() {
    let (_home, _rotator, context) = fixture("xai", "").await;
    let runtime = GrokRuntime { grok_path: "never-spawned".into() };
    let result = runtime.execute_prepared(&crate::session_notice::PreparedPrompt::data("hello"), &context).await;
    assert_eq!(result.unwrap_err(), GROK_MANAGED_UNSUPPORTED);
}

#[tokio::test]
async fn grok_direct_managed_attempt_fails_before_credential_setup() {
    let (_home, rotator, context) = fixture("xai", "").await;
    let account = rotator.select_cli_account("xai", &[], &[]).await.unwrap().unwrap();
    let runtime = GrokRuntime { grok_path: "never-spawned".into() };
    let result = runtime.execute_with_account(&crate::session_notice::PreparedPrompt::data("hello"),
        &context, Some(account)).await;
    assert_eq!(result.unwrap_err(), GROK_MANAGED_UNSUPPORTED);
}

#[tokio::test]
async fn grok_cli_use_exhausted_does_not_fall_back_to_host() {
    let (_home, rotator, context) = fixture("xai", "monthly_budget_cents=0").await;
    let result = cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |_| async {
        panic!("must not start Grok with the host login");
        #[allow(unreachable_code)]
        Ok(response("grok"))
    }).await;
    assert_eq!(result.unwrap_err(), GROK_MANAGED_UNSUPPORTED);
}

#[tokio::test]
async fn grok_cli_use_unhealthy_does_not_fall_back_to_host() {
    let (_home, rotator, context) = fixture("xai", "").await;
    rotator.on_rate_limited("managed").await;
    let result = cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |_| async {
        panic!("must not start Grok with the host login");
        #[allow(unreachable_code)]
        Ok(response("grok"))
    }).await;
    assert_eq!(result.unwrap_err(), GROK_MANAGED_UNSUPPORTED);
}

#[cfg(unix)]
#[tokio::test]
async fn grok_without_cli_use_accounts_keeps_host_login() {
    let (_home, _managed_rotator, context) = fixture("xai", "").await;
    let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
    let host = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let auth = r#"{"token":"fixture-host-auth"}"#;
    std::fs::write(host.path().join("auth.json"), auth).unwrap();
    cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |account| {
        let (root, host) = (&root, &host);
        async move {
            assert!(account.is_none());
            let (private, _) = native_resume::prepare_home(root.path(), host.path(), "").unwrap();
            assert_eq!(std::fs::read_to_string(private.join("auth.json")).unwrap(), auth);
            Ok(response("grok"))
        }
    }).await.unwrap();
    assert_eq!(std::fs::read_to_string(host.path().join("auth.json")).unwrap(), auth);
}
