//! Registry admission must be the same decision on every company-tool channel.
//! Rows are seeded only through migration and the durable success audit.
use std::path::Path;

use duduclaw_core::company_tools::{
    self, AuthMode, DefaultPolicy, Origin, SourceKind, SourceState, ToolSource, Unreadable,
};
use serde_json::{json, Value};
use zeroize::Zeroizing;

const AT: &str = "2026-12-09T00:00:00Z";
const AGENT: &str = "employee";
const SERVER: &str = "example";
const MEMBER_SERVER: &str = "memberbox";
const TOKEN_A: &str = "token-member-a";
const TOKEN_B: &str = "token-member-b";

#[derive(Clone, Copy, Debug)]
enum RegistryState {
    /// No migration has run. Generation stays unset.
    NotInitialized,
    /// `store::migrate` committed rows, but the success audit and
    /// `complete_migration` have not run, so ready stays false.
    MigrationNotReady,
    /// Ready, fingerprint approved, and assigned to the employee.
    ReadyAssigned,
    /// Ready, then the assignment is removed.
    ReadyUnassigned,
}

fn source() -> ToolSource {
    ToolSource {
        server: SERVER.into(),
        kind: SourceKind::Stdio,
        display_name: Some("Example".into()),
        enabled: true,
        auth_mode: AuthMode::Company,
        default_policy: DefaultPolicy::AskAll,
        origin: Origin::Manual,
        added_at: AT.into(),
        added_by: "admin".into(),
        updated_at: AT.into(),
        updated_by: "admin".into(),
    }
}

fn definition() -> Value {
    json!({"command": "python3", "args": ["-m", "example-mcp"], "env": {"TOKEN": "fixture"}})
}

fn string_args(definition: &Value) -> Vec<String> {
    definition
        .get("args")
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn install_definition(home: &Path) -> Value {
    let definition = definition();
    let dir = home.join("agents").join(AGENT);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(".mcp.json"),
        json!({"mcpServers": {SERVER: &definition}}).to_string(),
    )
    .unwrap();
    definition
}

fn seed_rows(writer: &mut company_tools::store::RegistryWriter<'_>, fingerprint: &str) -> Result<(), Unreadable> {
    writer.upsert_source(&source())?;
    writer.approve_fingerprint(SERVER, fingerprint, AT, "admin")?;
    writer.assign(SERVER, AGENT, AT, "admin")
}

/// Migration transaction, then the gateway's config marker, success audit and
/// `complete_migration`. State 2 stops after the transaction on purpose.
fn prepare(home: &Path, state: RegistryState) {
    let definition = install_definition(home);
    if matches!(state, RegistryState::NotInitialized) {
        return;
    }
    duduclaw_core::identity_token::ensure_key(home).unwrap();
    let fingerprint = crate::company_tools_gate::mcp_fingerprint(
        home,
        AGENT,
        SERVER,
        &definition,
        &duduclaw_core::resolve_duduclaw_bin(),
    )
    .expect("stdio definition must fingerprint");
    if matches!(state, RegistryState::MigrationNotReady) {
        company_tools::store::migrate(home, false, |writer, _legacy| seed_rows(writer, &fingerprint)).unwrap();
        return;
    }
    crate::company_tools_migrate::initialize_fixture(home, |writer| seed_rows(writer, &fingerprint)).unwrap();
    if matches!(state, RegistryState::ReadyUnassigned) {
        company_tools::store::write(home, |writer| writer.unassign(SERVER, AGENT)).unwrap();
    }
}

/// `duduclaw mcp-proxy` startup (`mcp_proxy.rs`): `authority::transport_lease`,
/// then `ThirdPartyGate::upstream_cwd`. The writer then holds
/// `ThirdPartyGate::transport_lease` across the forwarded frame.
fn stdio_proxy_admits(home: &Path, definition: &Value) -> bool {
    if company_tools::authority::transport_lease(home).is_err() {
        return false;
    }
    let gate = crate::third_party_tools::ThirdPartyGate::new(home, AGENT, SERVER, "proxy");
    let command = definition.get("command").and_then(Value::as_str).unwrap_or("");
    let env = definition.get("env").cloned().unwrap_or_else(|| json!({}));
    gate.upstream_cwd(command, &string_args(definition), &env).is_ok() && gate.transport_lease().is_ok()
}

/// Remote bridge transport (`remote_mcp/bridge.rs` `post_with_refresh` /
/// `open_get_stream`, and `connect.rs` company auth): `authority::transport_lease`
/// plus the bridge gate's `registered_for_spawn` and `transport_lease`.
fn bridge_transport_admits(home: &Path) -> bool {
    if company_tools::authority::transport_lease(home).is_err() {
        return false;
    }
    let gate = crate::third_party_tools::ThirdPartyGate::new(home, AGENT, SERVER, "bridge");
    gate.registered_for_spawn() && gate.transport_lease().is_ok()
}

/// API tool loop (`runtime/third_party_mcp/tool_loop.rs`): `servers_for_tool_loop`
/// mounts only what `gated_servers_for_spawn` kept after `filter_rewritten`.
/// A spawn-gate error is fail-closed.
async fn tool_loop_admits(home: &Path) -> bool {
    let agent_dir = home.join("agents").join(AGENT);
    match crate::runtime::third_party_mcp::tool_loop::servers_for_tool_loop(AGENT, home, &agent_dir, &[]).await {
        Ok(servers) => servers.iter().any(|server| server.name == SERVER),
        Err(_) => false,
    }
}

#[tokio::test]
async fn company_tool_channels_agree_on_registry_state() {
    let cases = [
        (RegistryState::NotInitialized, false),
        (RegistryState::MigrationNotReady, false),
        (RegistryState::ReadyAssigned, true),
        (RegistryState::ReadyUnassigned, false),
    ];
    for (state, admitted) in cases {
        let home = tempfile::tempdir().unwrap();
        prepare(home.path(), state);
        let definition = definition();
        let proxy = stdio_proxy_admits(home.path(), &definition);
        let bridge = bridge_transport_admits(home.path());
        let tool_loop = tool_loop_admits(home.path()).await;
        assert_eq!(
            (proxy, bridge, tool_loop),
            (admitted, admitted, admitted),
            "{state:?}: stdio proxy, remote bridge transport, and API tool loop must agree"
        );
    }
}

fn member_source() -> ToolSource {
    ToolSource {
        server: MEMBER_SERVER.into(),
        kind: SourceKind::Remote,
        display_name: None,
        enabled: true,
        auth_mode: AuthMode::Member,
        default_policy: DefaultPolicy::AskAll,
        origin: Origin::Manual,
        added_at: AT.into(),
        added_by: "admin".into(),
        updated_at: AT.into(),
        updated_by: "admin".into(),
    }
}

fn member_secrets(token: &str) -> crate::remote_mcp::member_store::MemberSecrets {
    crate::remote_mcp::member_store::MemberSecrets {
        access_token: Zeroizing::new(token.into()),
        refresh_token: Some(Zeroizing::new(format!("refresh-{token}"))),
        scope: None,
    }
}

fn member_turn(agent: &str, user_id: &str, turn: &str) -> crate::run_identity::RunRecord {
    crate::run_identity::RunRecord {
        agent_id: agent.into(),
        employee_id: None,
        incarnation: None,
        principal: crate::run_identity::Principal::Human { user_id: user_id.into() },
        session_id: None,
        turn_id: turn.into(),
        task_id: None,
        runtime: "claude".into(),
        bridge_explore: false,
        bridge_egress_turn: None,
        issued_at: 0,
        issued_at_exact: chrono::Utc::now(),
        expires_at: u64::MAX,
    }
}

/// `deliver` is the grant the member-credential IPC route returns to the bridge.
async fn member_bearer(home: &Path, run: &crate::run_identity::RunRecord) -> Result<String, &'static str> {
    let grant = crate::remote_mcp::member_credential::deliver(
        home,
        run,
        crate::remote_mcp::member_credential::Request {
            agent: run.agent_id.clone(),
            server: MEMBER_SERVER.into(),
            force_refresh: false,
            seen_digest: None,
        },
        &|| true,
    )
    .await?;
    Ok(grant.authorization.as_str().to_owned())
}

#[tokio::test]
async fn two_members_get_only_their_own_member_tokens() {
    let home = tempfile::tempdir().unwrap();
    let (user_a, user_b) = {
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let user_a = db.create_user("a@example.test", "Member A", "password123", duduclaw_auth::UserRole::Employee).unwrap();
        let user_b = db.create_user("b@example.test", "Member B", "password123", duduclaw_auth::UserRole::Employee).unwrap();
        (user_a.id, user_b.id)
    };
    crate::company_tools_migrate::initialize_fixture(home.path(), |writer| {
        writer.upsert_source(&member_source())?;
        writer.assign(MEMBER_SERVER, AGENT, AT, "admin")?;
        writer.set_consent(&user_a, MEMBER_SERVER, AGENT, Some(AT))?;
        writer.set_consent(&user_b, MEMBER_SERVER, AGENT, Some(AT))
    })
    .unwrap();
    let store = crate::remote_mcp::member_store::store_path(home.path());
    for (user, token) in [(&user_a, TOKEN_A), (&user_b, TOKEN_B)] {
        crate::remote_mcp::member_store::upsert(
            home.path(),
            crate::remote_mcp::member_store::MemberServerRecord::new(user, MEMBER_SERVER, None),
            &member_secrets(token),
        )
        .unwrap();
    }
    let sealed = std::fs::read_to_string(&store).unwrap();
    assert!(!sealed.contains(TOKEN_A) && !sealed.contains(TOKEN_B), "member tokens must stay encrypted");

    let turn_a = member_turn(AGENT, &user_a, "turn-a");
    let turn_b = member_turn(AGENT, &user_b, "turn-b");
    assert_eq!(member_bearer(home.path(), &turn_a).await.unwrap(), format!("Bearer {TOKEN_A}"));
    assert_eq!(member_bearer(home.path(), &turn_b).await.unwrap(), format!("Bearer {TOKEN_B}"));

    let mut background = turn_a.clone();
    for kind in ["schedule", "unattributed"] {
        background.principal = crate::run_identity::Principal::Background { kind: kind.into() };
        assert!(member_bearer(home.path(), &background).await.is_err(), "{kind}");
    }
    let outsider = member_turn("other", &user_a, "turn-other");
    assert!(member_bearer(home.path(), &outsider).await.is_err());
}

fn legacy_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents").join(AGENT);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "# v1.87 home\n[integrations]\ngoogle_workspace = false\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".mcp.json"),
        json!({"mcpServers": {
            "files": {"command": "npx", "args": ["-y", "example-mcp"], "env": {"TOKEN": "fixture-env-secret"}},
            "duduclaw": {"command": "duduclaw", "args": ["mcp-server"]}
        }})
        .to_string(),
    )
    .unwrap();
    home
}

fn migration_report(home: &Path) -> Value {
    let conn = rusqlite::Connection::open_with_flags(
        company_tools::database_path(home),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let raw: String = conn.query_row("SELECT value FROM meta WHERE key='migration_report'", [], |row| row.get(0)).unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn upgrade_fixture_consumes_legacy_window_once() {
    let home = legacy_home();
    assert!(company_tools::CompanyTools::load(home.path()).is_err());
    // Reading creates the namespace epoch ("0"); the legacy window stays uninitialized.
    assert!(!company_tools::authority::initialized(home.path()).unwrap());
    assert_eq!(std::fs::read_to_string(home.path().join(".company-tools-authority/epoch")).unwrap(), "0");

    let first = crate::company_tools_migrate::initialize_on_boot(home.path());
    assert_eq!(first.registry_state, crate::company_tools_migrate::RegistryState::Ok);
    company_tools::authority::require_migration_ready(home.path()).unwrap();
    let registry = company_tools::CompanyTools::load(home.path()).unwrap();
    let source = registry.source("files").unwrap().unwrap();
    assert_eq!(
        (source.kind, source.auth_mode, source.default_policy, source.origin, source.enabled),
        (SourceKind::Stdio, AuthMode::Company, DefaultPolicy::Legacy, Origin::Migrated, true)
    );
    assert_eq!(source.added_by, "system:migration");
    assert!(registry.assigned_agents("files").unwrap().iter().any(|agent| agent == AGENT));
    let fingerprint = crate::company_tools_gate::current_mcp_fingerprint(home.path(), AGENT, "files").unwrap();
    assert!(registry.fingerprint_ok("files", &fingerprint));
    assert_eq!(registry.state_of("duduclaw"), SourceState::NotRegistered);
    let report = migration_report(home.path());
    assert_eq!(report["stdio"], 1);
    assert_eq!(report["assignments"], 1);
    let epoch = std::fs::read_to_string(home.path().join(".company-tools-authority").join("epoch")).unwrap();
    assert_eq!(epoch, "1:1:1:1");
    let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(config.contains("# v1.87 home"));
    let parsed: toml::Table = config.parse().unwrap();
    assert_eq!(parsed["company_tools"]["registry_initialized"].as_bool(), Some(true));

    let mcp_path = home.path().join("agents").join(AGENT).join(".mcp.json");
    let mut mcp: Value = serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
    mcp["mcpServers"]["late"] = json!({"command": "node", "args": ["late.js"]});
    std::fs::write(&mcp_path, mcp.to_string()).unwrap();

    let second = crate::company_tools_migrate::initialize_on_boot(home.path());
    assert_eq!(second.registry_state, crate::company_tools_migrate::RegistryState::Ok);
    company_tools::authority::require_migration_ready(home.path()).unwrap();
    assert_eq!(std::fs::read_to_string(home.path().join(".company-tools-authority").join("epoch")).unwrap(), epoch);
    let registry = company_tools::CompanyTools::load(home.path()).unwrap();
    assert_eq!(registry.state_of("late"), SourceState::NotRegistered);
    assert_eq!(registry.sources().unwrap().len(), 1);
    assert!(registry.fingerprint_ok("files", &crate::company_tools_gate::current_mcp_fingerprint(home.path(), AGENT, "files").unwrap()));
    assert_eq!(migration_report(home.path())["stdio"], 1);
    let imported = duduclaw_security::audit::read_recent_events(home.path(), 100)
        .into_iter()
        .filter(|event| event.event_type == "company_tools_migrated")
        .count();
    assert_eq!(imported, 1);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap_or_default();
    assert!(!audit.contains("fixture-env-secret"));
}
