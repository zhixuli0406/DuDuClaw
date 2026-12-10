use super::*;
use crate::runtime::cli_accounts::{self, tests::{fixture, response}};
use duduclaw_agent::account_rotator::{AccountRotator, RotationStrategy};

#[tokio::test]
async fn codex_uses_cli_use_account_key() {
    let (_home, rotator, context) = fixture("openai", "").await;
    let runtime = CodexRuntime { codex_path: "never-spawned".into() };
    cli_accounts::run_with_rotator(&rotator, &context, "codex", "openai", |account| {
        let runtime = &runtime;
        let context = &context;
        async move {
        let (cmd, _root, _) = runtime.prepare_utility_command_with_account("hello", &context, account.as_ref()).unwrap();
        let env: std::collections::HashMap<_, _> = cmd.as_std().get_envs().collect();
        assert_eq!(env[std::ffi::OsStr::new("OPENAI_API_KEY")], Some(std::ffi::OsStr::new("fixture-managed-key")));
        assert!(!env.contains_key(std::ffi::OsStr::new("XAI_API_KEY")));
        assert!(!cmd.as_std().get_args().any(|arg| arg.to_string_lossy().contains("fixture-managed-key")));
        let owned = std::path::Path::new(env[std::ffi::OsStr::new("CODEX_HOME")].unwrap());
        assert!(std::fs::symlink_metadata(owned.join("auth.json")).is_err());
        // The employee command uses the same override after its base allowlist.
        let mut employee = employee_base_command("never-spawned", "gpt-5.4-mini");
        employee.env("OPENAI_API_KEY", "fixture-host-key");
        apply_codex_account_key(&mut employee, account.as_ref());
        assert!(employee.as_std().get_envs().any(|(k, v)| k == "OPENAI_API_KEY" && v == Some(std::ffi::OsStr::new("fixture-managed-key"))));
        Ok(response("codex"))
        }
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn codex_without_cli_use_accounts_keeps_host_login() {
    let root = tempfile::tempdir().unwrap();
    let host = tempfile::tempdir().unwrap();
    std::fs::write(host.path().join("auth.json"), "fixture-host-auth").unwrap();
    let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
    let selected = rotator.select_cli_account("openai", &[], &[]).await.unwrap();
    assert!(selected.is_none());
    native_resume_tests::AUTH_HOME.scope(host.path().into(), async {
        let owned = prepare_codex_account_home(root.path(), selected.as_ref()).unwrap();
        assert!(std::fs::symlink_metadata(owned.join("auth.json")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::canonicalize(owned.join("auth.json")).unwrap(), std::fs::canonicalize(host.path().join("auth.json")).unwrap());
    }).await;
}

#[tokio::test]
async fn codex_cli_use_exhausted_does_not_fall_back_to_host() {
    let (_home, rotator, context) = fixture("openai", "monthly_budget_cents=0").await;
    let result = cli_accounts::run_with_rotator(&rotator, &context, "codex", "openai", |_| async {
        panic!("an exhausted managed pool must never invoke a host-login call");
        #[allow(unreachable_code)]
        Ok(response("codex"))
    }).await;
    assert!(result.unwrap_err().contains("no_usable_account"));
}

#[tokio::test]
async fn codex_managed_key_home_has_no_auth_link() {
    let (_home, rotator, _) = fixture("openai", "").await;
    let account = rotator.select_cli_account("openai", &[], &[]).await.unwrap().unwrap();
    let root = tempfile::tempdir().unwrap();
    let host = tempfile::tempdir().unwrap();
    std::fs::write(host.path().join("auth.json"), "fixture-host-auth").unwrap();
    #[cfg(unix)]
    let owned = native_resume_tests::AUTH_HOME.scope(host.path().into(), async {
        prepare_codex_account_home(root.path(), Some(&account))
    }).await.unwrap();
    #[cfg(not(unix))]
    let owned = prepare_codex_account_home(root.path(), Some(&account)).unwrap();
    assert!(std::fs::read_dir(&owned).unwrap().next().is_none());
    assert_eq!(std::fs::read_to_string(host.path().join("auth.json")).unwrap(), "fixture-host-auth");
    assert!(std::fs::symlink_metadata(owned.join("auth.json")).is_err());
}

#[tokio::test]
async fn usage_attributed_to_account() {
    use crate::cost_telemetry::{self, AccountAttribution, CostTelemetry, RequestType, TokenUsage};
    let (home, rotator, context) = fixture("openai", "").await;
    cost_telemetry::with_usage_account(AccountAttribution::default(), async {
        let result = cli_accounts::run_with_rotator(&rotator, &context, "codex", "openai", |_| async {
            Ok(response("codex"))
        }).await.unwrap();
        let account = cost_telemetry::answering_account("codex");
        assert_eq!(account.account_id.as_deref(), Some(duduclaw_agent::account_rotator::account_log_id("managed").as_str()));
        assert_eq!(account.billing, "metered");
        assert_eq!(account.vendor.as_deref(), Some("openai"));
        let path = home.path().join("usage.db");
        let telemetry = CostTelemetry::new(&path).unwrap();
        telemetry.record("worker", RequestType::Chat, &result.model_used,
            &TokenUsage { input_tokens: result.input_tokens, output_tokens: result.output_tokens, ..Default::default() }).await;
        let conn = rusqlite::Connection::open(&path).unwrap();
        let row: (String, String, String, String) = conn.query_row(
            "SELECT account_id, runtime, vendor, billing FROM token_usage", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap();
        assert_eq!(row, (account.account_id.unwrap(), "codex".into(), "openai".into(), "metered".into()));
        let status = rotator.status().await;
        assert_eq!(status[0].total_requests, 1);
        assert!(status[0].spent_this_month > 0);
    }).await;
}

#[tokio::test]
async fn rate_limited_cli_account_rotates() {
    let (_home, rotator, context) = fixture("openai", "priority=1\n[[accounts]]\nid='second'\nprovider='openai'\ntype='api_key'\napi_key='fixture-second'\ncli_use=true\npriority=2").await;
    let attempts = std::sync::Mutex::new(Vec::new());
    cli_accounts::run_with_rotator(&rotator, &context, "codex", "openai", |account| async {
        let account = account.unwrap();
        attempts.lock().unwrap().push(account.id.clone());
        if account.id == "managed" {
            cli_accounts::observe_rejection(r#"{"error":{"code":"rate_limit_exceeded"}}"#);
            return Err("vendor rejected call".into());
        }
        assert_eq!(account.raw_key.as_deref(), Some("fixture-second"));
        Ok(response("codex"))
    }).await.unwrap();
    assert_eq!(*attempts.lock().unwrap(), vec!["managed", "second"]);
}

#[test]
fn codex_cli_failure_after_work_cannot_rotate() {
    let mut output = CodexOutput::default();
    output.stdout_bytes(b"{\"type\":\"thread.started\"}\n{\"type\":\"item.started\",\"item\":{\"type\":\"command_execution\"}}\n{\"type\":\"turn.failed\",\"error\":{\"code\":\"rate_limit_exceeded\"}}\n");
    assert!(output.account_retry_blocked);
    assert!(output.account_rejection.is_some());
}
