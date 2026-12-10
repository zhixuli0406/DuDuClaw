//! Shared by the remote MCP integration tests. Since RM-036 every remote
//! connection is served only when the company tools registry lists it as an
//! enabled remote source assigned to the employee. Mirrors the crate-private
//! `remote_mcp::connect::tests::bridge_test_token` fixture, which integration
//! tests cannot reach.
use std::path::Path;

/// Register every legacy per-employee remote connection under `home` as a
/// migrated company source assigned to its employee, then mark the migration
/// ready. Unlike the crate's `initialize_fixture` it only sets the audit
/// acknowledgement flag (no audit event, no `registry_initialized` config
/// marker, no migration file lock); no path these tests exercise reads those.
pub fn register_remote_rows(home: &Path) {
    use duduclaw_core::company_tools::{
        authority, store, AuthMode, DefaultPolicy, Origin, SourceKind, ToolSource,
    };
    let rows = duduclaw_gateway::remote_mcp::store::load_all(home).unwrap();
    store::migrate(home, false, |writer, _| {
        for row in &rows {
            let at = duduclaw_gateway::remote_mcp::store::now_rfc3339();
            writer.upsert_source(&ToolSource {
                server: row.server.clone(), kind: SourceKind::Remote, display_name: None, enabled: true,
                auth_mode: AuthMode::Company, default_policy: DefaultPolicy::Legacy, origin: Origin::Migrated,
                added_at: at.clone(), updated_at: at.clone(), added_by: "fixture".into(), updated_by: "fixture".into(),
            })?;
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
