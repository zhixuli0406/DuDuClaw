use super::*;
use crate::runtime::cli_accounts::{self, tests::{fixture, response}};

#[cfg(unix)]
#[tokio::test]
async fn grok_uses_cli_use_account_key() {
    let (home, rotator, context) = fixture("xai", "").await;
    let runtime = GrokRuntime { grok_path: "never-spawned".into() };
    let host = home.path().join("host");
    std::fs::create_dir(&host).unwrap();
    std::fs::write(host.join("auth.json"), r#"{"token":"fixture-host-auth"}"#).unwrap();
    let root = tempfile::tempdir().unwrap();
    cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |account| async {
        let account = account.unwrap();
        let key = account.raw_key.as_deref().unwrap();
        let (private, _) = native_resume::prepare_home_for_account(root.path(), &host, key, true).unwrap();
        assert!(std::fs::read_dir(&private).unwrap().next().is_none());
        assert!(std::fs::symlink_metadata(private.join("auth.json")).is_err());
        let cmd = runtime.prepare_command(&[], &[("GROK_HOME".into(), private.to_str().unwrap().into())],
            key, &context, None, None);
        let env: std::collections::HashMap<_, _> = cmd.as_std().get_envs().collect();
        assert_eq!(env[std::ffi::OsStr::new("XAI_API_KEY")], Some(std::ffi::OsStr::new("fixture-managed-key")));
        assert!(!env.contains_key(std::ffi::OsStr::new("OPENAI_API_KEY")));
        assert!(!cmd.as_std().get_args().any(|arg| arg.to_string_lossy().contains(key)));
        Ok(response("grok"))
    }).await.unwrap();
    assert!(host.join("auth.json").exists());
}

#[tokio::test]
async fn grok_cli_use_exhausted_does_not_fall_back_to_host() {
    let (_home, rotator, context) = fixture("xai", "monthly_budget_cents=0").await;
    assert!(cli_accounts::run_with_rotator(&rotator, &context, "grok", "xai", |_| async {
        panic!("must not start Grok with the host login");
        #[allow(unreachable_code)]
        Ok(response("grok"))
    }).await.unwrap_err().contains("no_usable_account"));
}
