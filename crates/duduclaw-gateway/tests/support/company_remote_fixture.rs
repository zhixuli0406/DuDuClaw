//! Shared by the remote MCP integration tests. Since RM-036 every remote
//! connection is served only when the company tools registry lists it as an
//! enabled remote source assigned to the employee, and the bridge also checks
//! that the employee's `.mcp.json` carries the installed bridge definition
//! with an approved fingerprint. Mirrors the crate-private fixtures
//! `remote_mcp::connect::tests::bridge_test_token` and
//! `company_tools_gate::fixtures::register_config`, which integration tests
//! cannot reach.
use std::path::Path;

use serde_json::{Value, json};

/// Register every legacy per-employee remote connection under `home` as a
/// migrated company source assigned to its employee, with the installed
/// bridge definition written to the employee's `.mcp.json` and its
/// fingerprint approved, then mark the migration ready. Unlike the crate's
/// `initialize_fixture` it only sets the audit acknowledgement flag (no audit
/// event, no `registry_initialized` config marker, no migration file lock);
/// no path these tests exercise reads those.
pub fn register_remote_rows(home: &Path) {
    use duduclaw_core::company_tools::{
        authority, fingerprint, store, AuthMode, DefaultPolicy, Origin, SourceKind, ToolSource,
    };
    use duduclaw_gateway::remote_mcp::{bridge_def, store as remote};
    // Fingerprints are keyed by the identity key, like register_config.
    duduclaw_core::ensure_identity_key(home).unwrap();
    let exe = duduclaw_core::resolve_duduclaw_bin();
    let mut approved = Vec::new();
    for row in remote::load_all(home).unwrap() {
        let def = serde_json::to_value(bridge_def::installed_def(home, &row.agent_id, &row.server).unwrap()).unwrap();
        let path = home.join("agents").join(&row.agent_id).join(".mcp.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut config: Value = std::fs::read(&path).ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_else(|| json!({"mcpServers":{}}));
        config["mcpServers"][&row.server] = def.clone();
        std::fs::write(&path, config.to_string()).unwrap();
        let url = remote::open(home, &row).unwrap().url;
        let fp = fingerprint::of_mcp(home, &row.server, &def, &exe, Some(&url)).unwrap();
        approved.push((row, fp));
    }
    store::migrate(home, false, |writer, _| {
        for (row, fp) in &approved {
            let at = remote::now_rfc3339();
            writer.upsert_source(&ToolSource {
                server: row.server.clone(), kind: SourceKind::Remote, display_name: None, enabled: true,
                auth_mode: AuthMode::Company, default_policy: DefaultPolicy::Legacy, origin: Origin::Migrated,
                added_at: at.clone(), updated_at: at.clone(), added_by: "fixture".into(), updated_by: "fixture".into(),
            })?;
            writer.approve_fingerprint(&row.server, fp, &at, "fixture")?;
            writer.assign(&row.server, &row.agent_id, &at, "fixture")?;
        }
        Ok(())
    })
    .unwrap();
    let (generation, recorded) = authority::success_audit_state(home).unwrap();
    if !recorded {
        authority::record_success_audit(home, generation).unwrap();
    }
    authority::complete_migration(home).unwrap();
}
