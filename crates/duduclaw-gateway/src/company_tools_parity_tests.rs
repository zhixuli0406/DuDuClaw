//! Registry admission must be the same decision on every company-tool channel.
//! Rows are seeded only through migration and the durable success audit.
use std::path::Path;

use duduclaw_core::company_tools::{
    self, AuthMode, DefaultPolicy, Origin, SourceKind, ToolSource, Unreadable,
};
use serde_json::{json, Value};

const AT: &str = "2026-12-09T00:00:00Z";
const AGENT: &str = "employee";
const SERVER: &str = "example";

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
