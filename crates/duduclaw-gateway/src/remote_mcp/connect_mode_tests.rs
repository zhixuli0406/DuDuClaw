use super::*;
use duduclaw_core::company_tools::{self, AuthMode, DefaultPolicy, Origin, SourceKind, ToolSource};
use super::super::company_store::{self, CompanyDefinition, CompanySecrets, CompanyServerRecord};
use zeroize::Zeroizing;
const AT: &str = "2026-12-09T00:00:00Z";

fn setup(mode: AuthMode, origin: Origin) -> (tempfile::TempDir, String) {
    let home = tempfile::tempdir().unwrap();
    let key = duduclaw_core::ensure_identity_key(home.path()).unwrap();
    let token = duduclaw_core::mint_identity_token(&key, "worker");
    crate::company_tools_migrate::initialize_fixture(home.path(), |w| {
        w.upsert_source(&ToolSource { server: "service".into(), kind: SourceKind::Remote,
            display_name: None, enabled: true, auth_mode: mode, default_policy: DefaultPolicy::Legacy, origin,
            added_at: AT.into(), added_by: "admin".into(), updated_at: AT.into(), updated_by: "admin".into() })?;
        w.assign("service", "worker", AT, "admin")
    }).unwrap();
    let shared = RemoteSecrets { url: "https://example.com/legacy".into(), bearer: Some("legacy-access".into()), oauth: None, headers: vec![] };
    store::upsert(home.path(), RemoteServerRecord { agent_id: "worker".into(), server: "service".into(), auth: AuthKind::Bearer,
        host: "example.com".into(), status: ConnStatus::Connected, created_at: AT.into(), updated_at: AT.into(),
        access_expires_at: None, has_refresh_token: false, server_stream: false, header_names: vec![], secret_enc: store::seal(home.path(), &shared).unwrap() }).unwrap();
    let mut record = CompanyServerRecord::new("service", AuthMode::Company, AuthKind::Bearer);
    record.status = ConnStatus::Connected;
    company_store::upsert(home.path(), record, &CompanySecrets {
        definition: CompanyDefinition { url: Zeroizing::new("https://example.com/company".into()), oauth: None,
            headers: vec![("X-Api-Key".into(), Zeroizing::new("shared-header".into()))] },
        bearer: Some(Zeroizing::new("company-access".into())), oauth_tokens: None,
    }).unwrap();
    (home, token)
}
#[tokio::test]
async fn member_mode_never_reads_shared_tokens() {
    let (home, token) = setup(AuthMode::Member, Origin::Migrated);
    assert!(matches!(upstream_auth_for_bridge(home.path(), "worker", "service", &token, None, false, None).await, Err(AuthError::MemberRequired)));
    assert!(matches!(upstream_auth(home.path(), "worker", "service", false, None).await, Err(AuthError::MemberRequired)));
    // Prove refusal precedes either shared-store read as well as decryption.
    std::fs::write(store::store_path(home.path()), b"invalid legacy store").unwrap();
    std::fs::write(company_store::store_path(home.path()), b"invalid company store").unwrap();
    assert!(matches!(upstream_auth_for_bridge(home.path(), "worker", "service", &token, None, true, Some("Bearer legacy-access")).await, Err(AuthError::MemberRequired)));
}
#[tokio::test]
async fn missing_run_credential_refuses_member_tools() {
    let (home, token) = setup(AuthMode::Member, Origin::Remote);
    for force in [false, true] {
        let result = upstream_auth_for_bridge(home.path(), "worker", "service", &token, None, force, None).await;
        assert!(matches!(result, Err(AuthError::MemberRequired)));
        assert!(result.err().unwrap().to_string().contains("我的連線"));
    }
}

#[tokio::test]
async fn failed_member_ipc_never_falls_back_to_valid_shared_tokens() {
    use duduclaw_core::run_credential::{RunCredential, ProcessIdentity, ipc};
    let (home, token) = setup(AuthMode::Member, Origin::Migrated);
    #[cfg(unix)]
    let endpoint = format!("unix:v1:{}", home.path().join("absent.sock").display());
    #[cfg(windows)]
    let endpoint = format!(r"pipe:v1:\\.\pipe\duduclaw-identity-{}", uuid::Uuid::new_v4().simple());
    let run = super::super::member_credential::BridgeCredential::from_values(
        RunCredential::from_bytes(&[7; 32]).expose().into(), endpoint,
        ipc::encode_server_identity(ProcessIdentity::read(std::process::id()).unwrap())).unwrap();
    assert!(matches!(upstream_auth_for_bridge(home.path(), "worker", "service", &token, Some(&run), false, None).await,
        Err(AuthError::MemberRequired)));
}
#[tokio::test]
async fn company_legacy_prefers_agent_record() {
    let (home, token) = setup(AuthMode::Company, Origin::Migrated);
    let get = || upstream_auth_for_bridge(home.path(), "worker", "service", &token, None, false, None);
    assert_eq!(get().await.unwrap().authorization.as_deref(), Some("Bearer legacy-access"));
    store::remove(home.path(), "worker", "service").unwrap();
    assert_eq!(get().await.unwrap().authorization.as_deref(), Some("Bearer company-access"));
}
#[tokio::test]
async fn new_company_ignores_stale_employee_record_and_never_falls_back() {
    let (home, token) = setup(AuthMode::Company, Origin::Remote);
    let get = || upstream_auth_for_bridge(home.path(), "worker", "service", &token, None, false, None);
    assert_eq!(get().await.unwrap().authorization.as_deref(), Some("Bearer company-access"));
    company_store::remove(home.path(), "service").unwrap();
    assert!(matches!(get().await, Err(AuthError::CompanyRequired)));
}
#[tokio::test]
async fn none_mode_never_sends_stored_tokens_or_headers() {
    let (home, token) = setup(AuthMode::None, Origin::Migrated);
    let auth = upstream_auth_for_bridge(home.path(), "worker", "service", &token, None, false, None).await.unwrap();
    assert!(auth.authorization.is_none()); assert!(auth.headers.is_empty());
    let client = reqwest::Client::new();
    let request = apply_upstream_headers(client.get(auth.url.clone()), &auth).build().unwrap();
    assert!(!request.headers().contains_key("authorization"));
    assert!(!request.headers().contains_key(duduclaw_core::run_credential::ENV_RUN_CREDENTIAL));
}
