use super::*;

fn z(value: &str) -> Zeroizing<String> { Zeroizing::new(value.to_string()) }

fn definition() -> CompanyDefinition {
    CompanyDefinition {
        url: z("https://mcp.example.com/secret-path/mcp"),
        oauth: Some(OAuthClientDefinition {
            issuer: z("https://auth.example.com"),
            token_endpoint: z("https://auth.example.com/token"),
            client_id: z("client-id"), client_secret: Some(z("client-secret")),
            token_endpoint_auth: "client_secret_post".into(),
            resource: z("https://mcp.example.com/secret-path/mcp"), scope: Some(z("read")),
            revocation_endpoint: Some(z("https://auth.example.com/revoke")),
            redirect_uri: None,
        }),
        headers: Vec::new(),
    }
}

fn company_secrets() -> CompanySecrets {
    CompanySecrets {
        definition: definition(), bearer: None,
        oauth_tokens: Some(MemberSecrets {
            access_token: z("shared-access-token"), refresh_token: Some(z("shared-refresh-token")), scope: None,
        }),
    }
}

fn save_company(home: &Path, server: &str) {
    let mut record = CompanyServerRecord::new(server, AuthMode::Company, AuthKind::Oauth);
    record.status = ConnStatus::Connected;
    upsert(home, record, &company_secrets()).unwrap();
}

#[test]
fn company_store_never_returns_token_for_member_mode() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    save_company(home, "one");
    // Even when both shared stores have usable credentials, the member lane
    // has no fallback. The legacy format itself remains unchanged.
    let legacy_secrets = super::super::store::RemoteSecrets {
        url: "https://mcp.example.com/mcp".into(), bearer: Some("legacy-token".into()),
        oauth: None, headers: Vec::new(),
    };
    let legacy = super::super::store::RemoteServerRecord {
        agent_id: "worker".into(), server: "one".into(), auth: AuthKind::Bearer,
        host: "mcp.example.com".into(), status: ConnStatus::Connected,
        created_at: now_rfc3339(), updated_at: now_rfc3339(), access_expires_at: None,
        has_refresh_token: false, server_stream: false, header_names: Vec::new(),
        secret_enc: super::super::store::seal(home, &legacy_secrets).unwrap(),
    };
    super::super::store::upsert(home, legacy).unwrap();
    assert!(super::super::member_store::load_connected(home, "alice", "one").is_err());
    // A live member-mode registry must deny even a stale shared record.
    assert!(load_company_credentials(home, "one", AuthMode::Member).is_err());
    assert!(load_company_credentials(home, "one", AuthMode::None).is_err());
    assert_eq!(load_company_credentials(home, "one", AuthMode::Company).unwrap()
        .oauth_tokens.unwrap().access_token.as_str(), "shared-access-token");
    let mut shared = company_secrets();
    shared.definition.headers.push(("X-Api-Key".into(), z("shared-header-token")));
    let mut shared_record = get(home, "one").unwrap().unwrap();
    shared_record.status = ConnStatus::Connected;
    upsert(home, shared_record, &shared).unwrap();
    assert!(load_definition(home, "one").unwrap().headers.is_empty());
    let member = CompanyServerRecord::new("one", AuthMode::Member, AuthKind::Oauth);
    assert!(upsert(home, member.clone(), &company_secrets()).is_err());
    let mut secret = CompanySecrets { definition: definition(), ..Default::default() };
    secret.bearer = Some(z("shared-bearer"));
    assert!(upsert(home, member.clone(), &secret).is_err());
    secret.bearer = None;
    secret.definition.headers.push(("X-Api-Key".into(), z("shared-header-token")));
    assert!(upsert(home, member.clone(), &secret).is_err());
    secret.definition.headers.clear();
    upsert(home, member, &secret).unwrap();
    let def = load_definition(home, "one").unwrap();
    assert_eq!(def.oauth.unwrap().client_secret.unwrap().as_str(), "client-secret");
    assert!(load_company_credentials(home, "one", AuthMode::Company).is_err());
    assert!(super::super::member_store::load_connected(home, "alice", "one").is_err());
}

#[test]
fn company_store_is_server_keyed_encrypted_and_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    save_company(home, "one");
    save_company(home, "two");
    save_company(home, "one");
    assert_eq!(load_all(home).unwrap().len(), 2);
    let raw = std::fs::read_to_string(store_path(home)).unwrap();
    assert!(!raw.contains("agent_id"));
    assert!(raw.contains("mcp.example.com"));
    for secret in ["secret-path", "shared-access-token", "shared-refresh-token", "client-secret"] {
        assert!(!raw.contains(secret));
        assert!(!format!("{:?}", company_secrets()).contains(secret));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(store_path(home)).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(remove(home, "one").unwrap());
    assert!(get(home, "one").unwrap().is_none());
    assert!(load_definition(home, "two").is_ok());
}

#[test]
fn company_store_ciphertext_is_bound_to_server_and_auth_mode() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    save_company(home, "one");
    let source = get(home, "one").unwrap().unwrap();
    let mut moved = source.clone();
    moved.server = "two".into();
    assert!(open(home, &moved).is_err());
    moved = source;
    moved.auth_mode = AuthMode::Member;
    assert!(open(home, &moved).is_err());
    let mut member = super::super::member_store::MemberServerRecord::new("alice", "one", None);
    member.secret_enc = moved.secret_enc;
    assert!(super::super::member_store::open(home, &member).is_err());
}

#[test]
fn company_store_reads_fail_closed_and_writes_preserve_corrupt_files() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert!(load_definition(home, "one").is_err());
    assert!(!home.join(".keyfile").exists());
    save_company(home, "one");
    let original: serde_json::Value = serde_json::from_slice(&std::fs::read(store_path(home)).unwrap()).unwrap();
    let mut unknown_version = original.clone();
    unknown_version["version"] = 2.into();
    let mut missing_mode = original.clone();
    missing_mode["servers"][0].as_object_mut().unwrap().remove("auth_mode");
    let mut duplicate = original.clone();
    duplicate["servers"].as_array_mut().unwrap().push(original["servers"][0].clone());
    for raw in ["{".into(), unknown_version.to_string(), missing_mode.to_string(), duplicate.to_string()] {
        std::fs::write(store_path(home), &raw).unwrap();
        assert!(load_definition(home, "one").is_err());
        assert!(upsert(home, CompanyServerRecord::new("two", AuthMode::Company, AuthKind::Oauth), &company_secrets()).is_err());
        assert_eq!(std::fs::read_to_string(store_path(home)).unwrap(), raw);
    }
    std::fs::write(store_path(home), original.to_string()).unwrap();
    std::fs::remove_file(home.join(".keyfile")).unwrap();
    assert!(load_definition(home, "one").is_err());
    assert!(upsert(home, CompanyServerRecord::new("two", AuthMode::Company, AuthKind::Oauth), &company_secrets()).is_err());
    assert!(!home.join(".keyfile").exists());
}

#[test]
fn member_revocation_target_uses_only_that_members_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let record = CompanyServerRecord::new("one", AuthMode::Member, AuthKind::Oauth);
    upsert(home, record, &CompanySecrets { definition: definition(), ..Default::default() }).unwrap();
    for user in ["alice", "bob"] {
        let tokens = MemberSecrets { access_token: z(user), refresh_token: Some(z(&format!("refresh-{user}"))), scope: None };
        super::super::member_store::upsert(home, super::super::member_store::MemberServerRecord::new(user, "one", None), &tokens).unwrap();
    }
    let target = super::super::connect::member_revocation_target(home, "alice", "one").unwrap().unwrap();
    assert_eq!(target.token, "refresh-alice");
    assert_eq!(target.hint, "refresh_token");
    assert_eq!(target.creds.client_id, "client-id");
    assert!(super::super::connect::disconnect_member(home, "alice", "one").unwrap());
    assert!(super::super::connect::member_revocation_target(home, "alice", "one").unwrap().is_none());
    assert_eq!(super::super::connect::member_revocation_target(home, "bob", "one").unwrap().unwrap().token, "refresh-bob");
}

#[test]
fn company_store_none_auth_has_no_credential() {
    let dir = tempfile::tempdir().unwrap();
    let record = CompanyServerRecord::new("one", AuthMode::None, AuthKind::None);
    let secrets = CompanySecrets {
        definition: CompanyDefinition { url: z("https://mcp.example.com/mcp"), ..Default::default() },
        ..Default::default()
    };
    upsert(dir.path(), record, &secrets).unwrap();
    assert_eq!(load_definition(dir.path(), "one").unwrap().url.as_str(), "https://mcp.example.com/mcp");
    assert!(load_company_credentials(dir.path(), "one", AuthMode::None).is_err());
}

#[test]
fn company_store_rejects_oauth_client_for_another_resource() {
    let dir = tempfile::tempdir().unwrap();
    let mut secrets = CompanySecrets { definition: definition(), ..Default::default() };
    secrets.definition.oauth.as_mut().unwrap().resource = z("https://other.example.com/mcp");
    assert!(upsert(dir.path(), CompanyServerRecord::new("one", AuthMode::Member, AuthKind::Oauth), &secrets).is_err());
    assert!(!store_path(dir.path()).exists());
}
