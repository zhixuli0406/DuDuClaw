use super::*;
use duduclaw_core::company_tools::SourceState;

const AT: &str = "2026-10-01T00:00:00Z";
const REMOTE_URL: &str = "https://mcp.example.com/private-path-fixture?key=fixture-url-secret";

#[test]
fn fresh_install_first_boot_reaches_ready() {
    let home = tempfile::tempdir().unwrap();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    assert!(!database_present(home.path()).unwrap());
    assert!(!initialized(home.path()).unwrap());
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    company_tools::authority::require_migration_ready(home.path()).unwrap();
    assert!(CompanyTools::load(home.path()).unwrap().sources().unwrap().is_empty());
    assert_eq!(company_tools::authority::success_audit_state(home.path()).unwrap(), (1, true));
    let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert_eq!(config.parse::<toml::Table>().unwrap()["company_tools"]["registry_initialized"].as_bool(), Some(true));
    store::write(home.path(), |_| Ok(())).unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let events = duduclaw_security::audit::read_recent_events(home.path(), 100);
    let successes: Vec<_> = events.iter().filter(|event| event.event_type == "company_tools_migrated").collect();
    assert_eq!(successes.len(), 1);
    assert_eq!(successes[0].details["authority_generation"], 1);
}

fn employee(home: &Path, agent: &str, servers: Value, external: &str) {
    let dir = home.join("agents").join(agent);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".mcp.json"), json!({"mcpServers": servers}).to_string()).unwrap();
    std::fs::write(dir.join("agent.toml"), external).unwrap();
}

fn local_definition(command: &str) -> Value {
    json!({"command": command, "args": ["-y", "example-mcp"],
        "env": {"TOKEN": "fixture-env-secret"}})
}

fn legacy_remote(home: &Path, agent: &str, server: &str) -> Value {
    let secrets = remote_store::RemoteSecrets {
        url: REMOTE_URL.into(), bearer: Some("fixture-bearer-secret".into()), ..Default::default()
    };
    remote_store::upsert(home, remote_store::RemoteServerRecord {
        agent_id: agent.into(), server: server.into(), auth: remote_store::AuthKind::Bearer,
        host: "mcp.example.com".into(), status: remote_store::ConnStatus::Connected,
        created_at: AT.into(), updated_at: AT.into(), access_expires_at: None,
        has_refresh_token: false, server_stream: false, header_names: vec![],
        secret_enc: remote_store::seal(home, &secrets).unwrap(),
    }).unwrap();
    serde_json::to_value(bridge_def::installed_def(home, agent, server).unwrap()).unwrap()
}

/// Representative on-disk v1.87 home: per-agent JSON, encrypted remote store,
/// external mounts, snapshots and unrelated config, with no company registry.
/// Encryption is generated for this isolated home; no real credentials fixture.
fn v187_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"),
        "# Keep this comment\n[integrations]\ngoogle_workspace = false\n[company_tools]\nnew_server_default = 'ask'\n").unwrap();
    let remote = legacy_remote(home.path(), "sales", "crm");
    employee(home.path(), "sales", json!({
        "files": local_definition("npx"), "crm": remote,
        "duduclaw": {"command":"duduclaw", "args":["mcp-server"]}
    }), "[[mcp.external]]\nname='erp'\ncommand='erp-mcp'\nenv={TOKEN='secret://local/erp'}\n\
        [[mcp.external]]\nname='public_api'\nurl='https://api.example.com/mcp'\n");
    employee(home.path(), "support", json!({"files": local_definition("node")}), "");
    employee(home.path(), ".ephemeral/temporary", json!({"temporary": local_definition("npx")}), "");
    snapshot(home.path(), "sales", "files", "2026-10-01T00:00:00Z", "old");
    // Timestamp ordering must use instants, not the RFC3339 string ordering.
    snapshot(home.path(), "support", "files", "2026-09-30T23:30:00-02:00", "new");
    home
}

fn snapshot(home: &Path, agent: &str, server: &str, at: &str, tool: &str) {
    let dir = home.join(SNAPSHOT_DIR).join(agent);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{server}.json")), json!({
        "server":server, "seen_by":"proxy", "observed_at":at,
        "tools":[{"name":tool,"description":"Fixture tool"}]
    }).to_string()).unwrap();
}

fn reader(home: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(company_tools::database_path(home),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn assert_legacy(registry: &CompanyTools, server: &str, kind: SourceKind, auth: AuthMode) {
    let source = registry.source(server).unwrap().unwrap();
    assert_eq!(source.kind, kind);
    assert_eq!(source.auth_mode, auth);
    assert!(source.enabled);
    assert_eq!(source.default_policy, DefaultPolicy::Legacy);
    assert_eq!(source.origin, Origin::Migrated);
    assert_eq!(source.added_by, MIGRATION_ACTOR);
}

#[test]
fn spawn_rejects_cross_employee_cwd_even_with_old_approval() {
    let home = tempfile::tempdir().unwrap();
    let bob = home.path().join("agents/bob");
    std::fs::create_dir_all(&bob).unwrap();
    let def = json!({"command":"node", "args":[], "cwd":bob});
    employee(home.path(), "alice", json!({"local":def.clone()}),
        &format!("[[mcp.external]]\nname='external'\ncommand='node'\ncwd={}\n",
            toml::Value::String(bob.to_str().unwrap().to_owned())));
    // Seed the old, path-only digest as if approved before this boundary existed.
    let fp = fingerprint::of_mcp(home.path(), "local", &def,
        &duduclaw_core::resolve_duduclaw_bin(), None).unwrap();
    crate::company_tools_gate::fixtures::register(home.path(), "alice", "local", &fp,
        SourceKind::Stdio, DefaultPolicy::Legacy);
    let external_fp = fingerprint::of_external(home.path(), "external", &def).unwrap();
    crate::company_tools_gate::fixtures::register(home.path(), "alice", "external", &external_fp,
        SourceKind::External, DefaultPolicy::Legacy);
    let gate = crate::third_party_tools::ThirdPartyGate::new(home.path(), "alice", "local", "proxy");
    assert!(!gate.registered_for_spawn());
    assert!(gate.upstream_cwd("node", &[], &json!({})).is_err());
    assert!(gate.transport_lease().is_err());
    let ext = crate::mcp_external::load_external_mcp_servers(&home.path().join("agents/alice")).remove(0);
    let external_gate = crate::third_party_tools::ThirdPartyGate::for_external(home.path(), "alice", &ext);
    assert!(!external_gate.registered_for_spawn());
    assert!(external_gate.transport_lease().is_err());
}

#[test]
fn migration_cwd_review_is_not_reenabled_by_shared_name_order() {
    for rejected_agent in ["alice", "zoe"] {
        let home = tempfile::tempdir().unwrap();
        let blocked = home.path().join("run");
        std::fs::create_dir_all(&blocked).unwrap();
        for agent in ["alice", "zoe"] {
            let own = home.path().join("agents").join(agent);
            std::fs::create_dir_all(&own).unwrap();
            let cwd = if agent == rejected_agent { &blocked } else { &own };
            employee(home.path(), agent, json!({"shared":{"command":"node", "cwd":cwd}}), "");
        }
        assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
        assert_eq!(CompanyTools::load(home.path()).unwrap().state_of("shared"), SourceState::Disabled);
    }
}

#[test]
fn migration_cwd_ownership_matrix_preserves_rejected_configs() {
    for target in ["agents/bob/work", "agents/alice-evil", "secure-db", "run", "agents/alice", "agents/alice/work", "outside"] {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let cwd = if target == "outside" { outside.path().to_path_buf() } else { home.path().join(target) };
        // On Windows `secure-db` is the private database directory. Production
        // creates it protected; a plain pre-created directory is (correctly)
        // never promoted, so create it the way the secure opener does.
        if target == "secure-db" { crate::fs_safe::sqlite::ensure_private_directory_for_tests(home.path()); }
        std::fs::create_dir_all(&cwd).unwrap();
        let allowed = target == "agents/alice" || (cfg!(unix) && matches!(target, "agents/alice/work" | "outside"));
        assert_migrated_cwd(home.path(), &cwd, allowed);
    }
}

#[cfg(unix)]
#[test]
fn migration_cwd_symlink_to_other_employee_needs_review() {
    let home = tempfile::tempdir().unwrap();
    let alice = home.path().join("agents/alice");
    let bob = home.path().join("agents/bob/work");
    std::fs::create_dir_all(&alice).unwrap();
    std::fs::create_dir_all(&bob).unwrap();
    let link = alice.join("linked");
    std::os::unix::fs::symlink(&bob, &link).unwrap();
    assert_migrated_cwd(home.path(), &link, false);
}

fn assert_migrated_cwd(home: &Path, cwd: &Path, allowed: bool) {
    employee(home, "alice", json!({"local":{
        "command":"node", "args":[], "env":{"TOKEN":"fixture-private-value"}, "cwd":cwd
    }}), &format!("[[mcp.external]]\nname='external'\ncommand='node'\ncwd={}\n",
        toml::Value::String(cwd.to_str().unwrap().to_owned())));
    let dir = home.join("agents/alice");
    let original_mcp = std::fs::read(dir.join(".mcp.json")).unwrap();
    let original_agent = std::fs::read(dir.join("agent.toml")).unwrap();
    assert_eq!(initialize_on_boot(home).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home).unwrap();
    let gate = crate::third_party_tools::ThirdPartyGate::new(home, "alice", "local", "proxy");
    let ext = crate::mcp_external::load_external_mcp_servers(&dir).remove(0);
    let external_gate = crate::third_party_tools::ThirdPartyGate::for_external(home, "alice", &ext);
    assert_eq!(gate.registered_for_spawn(), allowed);
    assert_eq!(external_gate.registered_for_spawn(), allowed);
    if allowed {
        let installed = crate::company_tools_gate::current_mcp_definition(home, "alice", "local").unwrap();
        let lease = gate.transport_lease().unwrap();
        assert_eq!(gate.upstream_cwd("node", &[], &installed["env"]).unwrap().map(|cwd| cwd.fingerprint_path().to_owned()), Some(cwd.canonicalize().unwrap()));
        drop(lease);
        assert!(external_gate.transport_lease().is_ok());
    } else {
        assert_eq!(std::fs::read(dir.join(".mcp.json")).unwrap(), original_mcp);
        assert_eq!(std::fs::read(dir.join("agent.toml")).unwrap(), original_agent);
        let conn = reader(home);
        let report: String = conn.query_row("SELECT value FROM meta WHERE key='migration_report'", [], |r| r.get(0)).unwrap();
        let report: Value = serde_json::from_str(&report).unwrap();
        for server in ["local", "external"] {
            assert_eq!(registry.state_of(server), SourceState::Disabled);
            assert!(report["needs_admin_review"].as_array().unwrap().iter().any(|item|
                item["agent"] == "alice" && item["server"] == server
                    && item["reason"] == fingerprint::CWD_NEEDS_ADMIN_REVIEW));
            let count: i64 = conn.query_row("SELECT count(*) FROM tool_fingerprints WHERE server=?1", [server], |r| r.get(0)).unwrap();
            assert_eq!(count, 0);
        }
        let audit = std::fs::read_to_string(home.join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("company_tool_needs_admin_review"));
        assert!(audit.contains(fingerprint::CWD_NEEDS_ADMIN_REVIEW));
        assert!(!audit.contains("fixture-private-value"));
        assert!(gate.transport_lease().is_err());
        assert!(external_gate.transport_lease().is_err());
    }
}

#[test]
fn migration_common_commands_and_external_fields_match_runtime_gate() {
    let home = tempfile::tempdir().unwrap();
    for (agent, command, args) in [("npm", "npx", json!(["-y","package"])),
        ("py", "python", json!(["-m","module"])), ("js", "node", json!(["server.js"]))] {
        employee(home.path(), agent, json!({"local":{"command":command,"args":args}}),
            &format!("[[mcp.external]]\nname='external'\ncommand='{command}'\nargs={}\n\
                [[mcp.external]]\nname='http'\nurl='https://example.test/mcp'\n\
                headers={{X-Tenant='tenant',X-Key='secret://vault/key'}}\n\
                bearer_token='secret://vault/bearer'\nallowed_tools=['read','list']\ndenied_tools=['delete']\n", args));
    }
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    for agent in ["npm", "py", "js"] {
        let dir = home.path().join("agents").join(agent);
        let def = crate::company_tools_gate::current_mcp_definition(home.path(), agent, "local").unwrap();
        let args: Vec<String> = serde_json::from_value(def["args"].clone()).unwrap();
        let gate = crate::third_party_tools::ThirdPartyGate::new(home.path(), agent, "local", "proxy");
        let lease = gate.transport_lease().unwrap();
        let cwd = gate.upstream_cwd(def["command"].as_str().unwrap(), &args, &json!({})).unwrap();
        assert_eq!(cwd.map(|cwd| cwd.fingerprint_path().to_owned()), Some(dir.canonicalize().unwrap()));
        drop(lease);
        let external = crate::mcp_external::load_external_mcp_servers(&dir);
        assert_eq!(external.len(), 2);
        for ext in &external {
            let gate = crate::third_party_tools::ThirdPartyGate::for_external(home.path(), agent, ext);
            assert!(gate.registered_for_spawn());
            let lease = gate.transport_lease().unwrap();
            if ext.url.is_none() { assert_eq!(ext.cwd.as_ref().map(|path| path.canonicalize().unwrap()), Some(dir.canonicalize().unwrap())); }
            drop(lease);
        }
        let http = external.iter().find(|s| s.name == "http").unwrap();
        for field in ["headers", "bearer", "allow", "deny"] {
            let mut changed = http.clone();
            match field {
                "headers" => changed.registration_definition["headers"]["X-Key"] = json!("secret://vault/other"),
                "bearer" => changed.registration_definition["bearer_token"] = json!("secret://vault/other"),
                "allow" => { changed.filter.allowed.pop(); }
                _ => changed.filter.denied.clear(),
            }
            assert!(!crate::third_party_tools::ThirdPartyGate::for_external(home.path(), agent, &changed).registered_for_spawn());
        }
    }
}

#[test]
fn migration_registers_existing_stdio_remote_external_as_legacy() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert!(initialized(home.path()).unwrap());
    let registry = CompanyTools::load(home.path()).unwrap();
    assert_legacy(&registry, "files", SourceKind::Stdio, AuthMode::Company);
    assert_legacy(&registry, "crm", SourceKind::Remote, AuthMode::Company);
    assert_legacy(&registry, "erp", SourceKind::External, AuthMode::Company);
    assert_legacy(&registry, "public_api", SourceKind::External, AuthMode::None);
    assert_eq!(registry.state_of("temporary"), SourceState::NotRegistered);
    assert_eq!(registry.state_of("duduclaw"), SourceState::NotRegistered);
    let conn = reader(home.path());
    assert_eq!(conn.query_row("SELECT count(*) FROM tool_assignments", [], |r| r.get::<_, i64>(0)).unwrap(), 5);
    let report: String = conn.query_row("SELECT value FROM meta WHERE key='migration_report'", [], |r| r.get(0)).unwrap();
    let report: Value = serde_json::from_str(&report).unwrap();
    assert_eq!(report["stdio"], 1);
    assert_eq!(report["remote"], 1);
    assert_eq!(report["external"], 2);
    let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(config.contains("# Keep this comment"));
    let config: toml::Table = config.parse().unwrap();
    assert_eq!(config_commit::toml_at(&config, "integrations.google_workspace").and_then(toml::Value::as_bool), Some(false));
}

#[test]
fn migration_keeps_all_fingerprints_for_same_name() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home.path()).unwrap();
    for agent in ["sales", "support"] {
        let fp = crate::company_tools_gate::current_mcp_fingerprint(home.path(), agent, "files").unwrap();
        assert!(registry.fingerprint_ok("files", &fp));
    }
    let conn = reader(home.path());
    assert_eq!(conn.query_row("SELECT count(*) FROM tool_fingerprints WHERE server='files'", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

#[test]
fn missing_db_with_marker_does_not_auto_rebuild() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home.path()).unwrap();
    let mut source = registry.source("files").unwrap().unwrap();
    source.enabled = false;
    store::write(home.path(), |w| w.upsert_source(&source)).unwrap();
    remove_failed_import(home.path()).unwrap();
    for _ in 0..2 {
        let status = initialize_on_boot(home.path());
        assert_eq!(status.registry_state, RegistryState::Missing);
        assert!(status.admin_error.unwrap().contains("遺失"));
        assert!(!database_present(home.path()).unwrap());
        assert!(initialized(home.path()).unwrap());
        assert!(CompanyTools::load(home.path()).is_err());
    }
}

#[test]
fn migration_failure_leaves_no_db_and_no_marker() {
    // Corrupt remote records abort before any authority is published.
    let home = v187_home();
    std::fs::write(remote_store::store_path(home.path()), "invalid JSON").unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(!database_present(home.path()).unwrap());
    assert!(!initialized(home.path()).unwrap());

    // Failure after the first source was inserted rolls back every table and
    // schema, then removes only this attempt's empty database.
    let home = v187_home();
    let mut import = collect(home.path()).unwrap();
    import.sources.get_mut("public_api").unwrap().added_at = "invalid".into();
    assert!(publish_import(home.path(), import, MIGRATION_ACTOR, false).is_err());
    assert!(!database_present(home.path()).unwrap());
    assert!(!initialized(home.path()).unwrap());

    // An invalid initialization section fails closed before importing.
    let home = v187_home();
    std::fs::write(home.path().join("config.toml"), "company_tools = 'invalid table'\n").unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(!database_present(home.path()).unwrap());
    assert!(initialized(home.path()).is_err());
}

#[test]
fn migration_is_idempotent() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home.path()).unwrap();
    let mut source = registry.source("files").unwrap().unwrap();
    source.enabled = false;
    source.default_policy = DefaultPolicy::AskAll;
    store::write(home.path(), |w| w.upsert_source(&source)).unwrap();
    let report_before: String = reader(home.path()).query_row(
        "SELECT value FROM meta WHERE key='migration_report'", [], |r| r.get(0)).unwrap();
    employee(home.path(), "new_employee", json!({"new_tool":local_definition("npx")}), "");
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert_eq!(registry.source("files").unwrap().unwrap(), source);
    assert_eq!(registry.state_of("new_tool"), SourceState::NotRegistered);
    let report_after: String = reader(home.path()).query_row(
        "SELECT value FROM meta WHERE key='migration_report'", [], |r| r.get(0)).unwrap();
    assert_eq!(report_before, report_after);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(audit.lines().filter(|line| line.contains("company_tools_migrated")).count(), 1);
}

#[test]
fn upgrade_from_v187_home_keeps_every_server_callable() {
    let home = v187_home();
    let expected = collect(home.path()).unwrap();
    let remote_before = std::fs::read(remote_store::store_path(home.path())).unwrap();
    let agent_before = std::fs::read(home.path().join("agents/sales/.mcp.json")).unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home.path()).unwrap();
    for (server, fp) in &expected.fingerprints {
        // This is the P1 authority predicate P3 will compose with the unchanged
        // action/lane gates. No live server is executed by this fixture test.
        assert!(matches!(registry.state_for_fingerprint(server, fp),
            SourceState::Enabled { default_policy: DefaultPolicy::Legacy, .. }), "{server}");
    }
    for (server, agent) in &expected.assignments {
        let count: i64 = reader(home.path()).query_row(
            "SELECT count(*) FROM tool_assignments WHERE server=?1 AND agent_id=?2",
            [server, agent], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
    }
    assert_eq!(std::fs::read(remote_store::store_path(home.path())).unwrap(), remote_before);
    assert_eq!(std::fs::read(home.path().join("agents/sales/.mcp.json")).unwrap(), agent_before);
    let record = remote_store::get(home.path(), "sales", "crm").unwrap().unwrap();
    assert_eq!(record.status, remote_store::ConnStatus::Connected);
    assert_eq!(remote_store::open(home.path(), &record).unwrap().bearer.as_deref(), Some("fixture-bearer-secret"));
    let tools: String = reader(home.path()).query_row(
        "SELECT tools_json FROM tool_snapshots WHERE server='files'", [], |r| r.get(0)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&tools).unwrap()[0]["name"], "new");
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    let report: String = reader(home.path()).query_row(
        "SELECT value FROM meta WHERE key='migration_report'", [], |r| r.get(0)).unwrap();
    for secret in [REMOTE_URL, "fixture-bearer-secret", "fixture-env-secret", "private-path-fixture"] {
        assert!(!audit.contains(secret));
        assert!(!report.contains(secret));
    }
}

#[test]
fn invalid_json_and_direct_url_entries_never_gain_approval() {
    let home = tempfile::tempdir().unwrap();
    employee(home.path(), "sales", json!({
        "direct": {"type":"http", "url":"https://example.com/mcp"},
        "mixed": {"command":"npx", "url":"https://example.com/mcp"},
        "valid": local_definition("npx")
    }), "");
    let bridge = legacy_remote(home.path(), "broken", "remote_from_broken_json");
    employee(home.path(), "broken", json!({"remote_from_broken_json":bridge}), "");
    std::fs::write(home.path().join("agents/broken/.mcp.json"), "invalid JSON").unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home.path()).unwrap();
    for server in ["direct", "mixed", "remote_from_broken_json"] {
        assert_eq!(registry.state_of(server), SourceState::NotRegistered);
    }
    assert!(registry.source("valid").unwrap().is_some());
}

#[test]
fn existing_corrupt_or_unknown_schema_is_never_auto_rebuilt() {
    for corrupt in [false, true] {
        let home = v187_home();
        assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
        if corrupt {
            std::fs::write(company_tools::database_path(home.path()), "corrupt registry").unwrap();
        } else {
            let conn = rusqlite::Connection::open(company_tools::database_path(home.path())).unwrap();
            conn.execute_batch("PRAGMA user_version=99").unwrap();
        }
        let before = std::fs::read(company_tools::database_path(home.path())).unwrap();
        assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Unreadable);
        assert_eq!(std::fs::read(company_tools::database_path(home.path())).unwrap(), before);
        assert!(initialized(home.path()).unwrap());
    }
}

#[test]
fn committed_registry_without_marker_only_repairs_marker() {
    let home = v187_home();
    let mut import = collect(home.path()).unwrap();
    import.sources.get_mut("files").unwrap().enabled = false;
    store::migrate(home.path(), false, |w, _| import.write(w)).unwrap();
    employee(home.path(), "late", json!({"late":local_definition("npx")}), "");
    // The durable authority tombstone precedes config, audit and readiness.
    assert!(company_tools::authority::initialized(home.path()).unwrap());
    assert!(company_tools::authority::require_migration_ready(home.path()).is_err());
    let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(config.parse::<toml::Table>().unwrap()["company_tools"].get("registry_initialized").is_none());
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert!(initialized(home.path()).unwrap());
    let registry = CompanyTools::load(home.path()).unwrap();
    assert_eq!(registry.state_of("files"), SourceState::Disabled);
    assert_eq!(registry.state_of("late"), SourceState::NotRegistered);
}

#[test]
fn rebuild_requires_admin_confirmation_and_preserves_corrupt_database() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    std::fs::write(company_tools::database_path(home.path()), "corrupt registry").unwrap();
    let admin = UserContext::admin_fallback();
    let mut member = admin.clone();
    member.role = UserRole::Employee;
    assert!(rebuild(home.path(), &member, true).is_err());
    assert!(rebuild(home.path(), &admin, false).is_err());
    assert_eq!(std::fs::read_to_string(company_tools::database_path(home.path())).unwrap(), "corrupt registry");
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    assert!(rebuild(home.path(), &admin, true).is_ok());
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::Ok);
    let db = company_tools::database_path(home.path());
    let backups: Vec<_> = std::fs::read_dir(db.parent().unwrap()).unwrap().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("company-tools-recovery-")).collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(backups[0].path().join(company_tools::DATABASE)).unwrap(), "corrupt registry");
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("company_tool_rebuilt"));
    // A second confirmed request must not reset a healthy registry.
    assert!(rebuild(home.path(), &admin, true).is_err());
}


#[test]
fn missing_db_with_removed_false_or_wrong_marker_never_reimports() {
    for replacement in ["", "[company_tools]\nregistry_initialized=false\n",
        "[company_tools]\nregistry_initialized='true'\n"] {
        let home = v187_home();
        assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
        remove_failed_import(home.path()).unwrap();
        std::fs::write(home.path().join("config.toml"), replacement).unwrap();
        for _ in 0..2 {
            assert_ne!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
            assert!(!database_present(home.path()).unwrap());
            assert!(company_tools::authority::initialized(home.path()).unwrap());
        }
    }
}


#[test]
fn definition_failure_blocks_status_transports_mutations_and_assignments_until_commit() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let registry = CompanyTools::load(home.path()).unwrap();
    let bad = crate::company_tool_definition::seal(home.path(), "other", SourceKind::Stdio, "{}").unwrap();
    store::write(home.path(), |w| w.set_meta("definition:files", &bad)).unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(CompanyTools::load(home.path()).is_err());
    assert_eq!(registry.source_view("crm", "sales", None), company_tools::CompanySourceView::Unreadable);
    assert!(registry.assigned_agents("crm").is_err());
    assert!(company_tools::authority::transport_lease(home.path()).is_err());
    assert!(store::write(home.path(), |w| w.assign("crm", "support", AT, "admin")).is_err());

    // Repairing the DB alone must not clear a recorded/persisted failure.
    let conn = rusqlite::Connection::open(company_tools::database_path(home.path())).unwrap();
    let fixed = crate::company_tool_definition::seal(home.path(), "files", SourceKind::Stdio, "{}").unwrap();
    conn.execute("UPDATE meta SET value=?1 WHERE key='definition:files'", [&fixed]).unwrap();
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    conn.execute_batch("PRAGMA user_version=99").unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    conn.execute_batch("PRAGMA user_version=1").unwrap();
    drop(conn);
    // Simulate loss of process-local diagnostics: the protected state still denies.
    remember(home.path(), None);
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(CompanyTools::load(home.path()).is_err());
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert!(registry.assigned_agents("crm").is_ok());
    assert!(store::write(home.path(), |_| Ok(())).is_ok());
}

#[test]
fn definition_migration_waits_for_config_commit_before_reporting_ready() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let path = home.path().join("config.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, "invalid = [").unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(CompanyTools::load(home.path()).is_err());
    std::fs::write(&path, config).unwrap();
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
}

#[test]
fn legacy_upgrade_requires_confirmed_admin_and_preserves_policy() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let old = crate::config_crypto::encrypt_value(&local_definition("vendor").to_string(), home.path()).unwrap();
    let mut source = CompanyTools::load(home.path()).unwrap().source("files").unwrap().unwrap();
    source.enabled = false;
    store::write(home.path(), |w| { w.upsert_source(&source)?; w.set_meta("definition:files", &old) }).unwrap();
    std::fs::write(home.path().join(".company-tools-authority/epoch"), "1").unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let admin = UserContext::admin_fallback();
    let mut member = admin.clone();
    member.role = UserRole::Employee;
    assert!(rebuild(home.path(), &member, true).is_err());
    assert!(rebuild(home.path(), &admin, false).is_err());
    rebuild(home.path(), &admin, true).unwrap();
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::Ok);
    assert_eq!(CompanyTools::load(home.path()).unwrap().source("files").unwrap().unwrap(), source);
    assert!(rebuild(home.path(), &admin, true).is_err());
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::Ok);
}

#[test]
fn legacy_decrypt_and_validation_failures_keep_registry_unready() {
    for plaintext in [None, Some("not json"), Some(r#"{"command":42}"#)] {
        let home = v187_home();
        assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
        let sealed = plaintext.map(|s| crate::config_crypto::encrypt_value(s, home.path()).unwrap())
            .unwrap_or_else(|| "corrupt".into());
        store::write(home.path(), |w| w.set_meta("definition:files", &sealed)).unwrap();
        std::fs::write(home.path().join(".company-tools-authority/epoch"), "1").unwrap();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        assert!(rebuild(home.path(), &UserContext::admin_fallback(), true).is_err());
        assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
        assert!(CompanyTools::load(home.path()).is_err());
        assert!(store::write(home.path(), |_| Ok(())).is_err());
    }
}

#[test]
fn discard_old_registry_audit_failure_preserves_legacy_eligibility_and_files() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let old = crate::config_crypto::encrypt_value(&local_definition("old-vendor").to_string(), home.path()).unwrap();
    store::write(home.path(), |w| w.set_meta("definition:files", &old)).unwrap();
    let epoch = home.path().join(".company-tools-authority/epoch");
    // An unconsumed legacy grant is not ready; a refused discard must preserve both.
    std::fs::write(&epoch, "1:0:0").unwrap();
    let original_epoch = std::fs::read(&epoch).unwrap();
    let original_files: Vec<_> = database_files(home.path()).into_iter()
        .map(|path| {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => panic!("cannot read registry fixture: {e}"),
            };
            (path, bytes)
        }).collect();
    let config = std::fs::read(home.path().join("config.toml")).unwrap();
    let audit = home.path().join("security_audit.jsonl");
    std::fs::rename(&audit, home.path().join("security_audit.saved.jsonl")).unwrap();
    std::fs::create_dir(&audit).unwrap();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();

    let error = discard_and_rebuild(home.path(), &UserContext::admin_fallback(), true, true).unwrap_err();
    assert_eq!(error, "無法記錄公司工具清單放棄確認；未變更舊清單。");
    assert_eq!(std::fs::read(&epoch).unwrap(), original_epoch);
    assert!(company_tools::authority::require_migration_ready(home.path()).is_err());
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    assert_eq!(std::fs::read(home.path().join("config.toml")).unwrap(), config);
    for (path, bytes) in original_files {
        match bytes {
            Some(bytes) => assert_eq!(std::fs::read(path).unwrap(), bytes),
            None => assert!(!path.exists()),
        }
    }
    let db = company_tools::database_path(home.path());
    assert!(!std::fs::read_dir(db.parent().unwrap()).unwrap().flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("company-tools-recovery-")));
    let conn = reader(home.path());
    assert_eq!(conn.query_row("SELECT value FROM meta WHERE key='definition:files'", [],
        |r| r.get::<_, String>(0)).unwrap(), old);
}

#[test]
fn rebuild_success_audit_failure_keeps_registry_unready_until_boot_retry() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let admin = UserContext::admin_fallback();
    let import = collect(home.path()).unwrap();
    // Exercise publication directly to fail only the success event, after the
    // discard confirmation and destructive steps have already succeeded.
    duduclaw_security::audit::try_append_audit_event(home.path(),
        &duduclaw_security::audit::AuditEvent::new("company_tool_registry_discard_confirmed",
            "system", duduclaw_security::audit::Severity::Warning,
            json!({"actor":admin.user_id,"confirmed":true,"discard_confirmed":true}))).unwrap();
    {
        let _lease = company_tools::authority::rebuild_lease(home.path()).unwrap();
        company_tools::authority::record_rebuild(home.path()).unwrap();
        preserve_unreadable(home.path()).unwrap();
    }
    let epoch = home.path().join(".company-tools-authority/epoch");
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "2:1:0:0");
    let audit = home.path().join("security_audit.jsonl");
    let saved_audit = home.path().join("security_audit.saved.jsonl");
    std::fs::rename(&audit, &saved_audit).unwrap();
    std::fs::create_dir(&audit).unwrap();

    let error = publish_import(home.path(), import, &admin.user_id, true).unwrap_err();
    assert_eq!(error, "無法記錄公司工具清單建立結果；清單尚未就緒。");
    assert!(CompanyTools::check_storage(home.path()).is_ok());
    assert!(initialized(home.path()).unwrap());
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "2:1:0:0");
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(company_tools::authority::require_migration_ready(home.path()).is_err());
    assert!(company_tools::authority::transport_lease(home.path()).is_err());
    assert!(CompanyTools::load(home.path()).is_err());

    // Simulate a new process: erase the process-local error cache. The disk
    // acknowledgement must independently prevent readiness while audit is broken.
    remember(home.path(), None);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(company_tools::authority::transport_lease(home.path()).is_err());
    assert_eq!(company_tools::authority::success_audit_state(home.path()).unwrap(), (2, false));

    std::fs::remove_dir(&audit).unwrap();
    std::fs::rename(&saved_audit, &audit).unwrap();
    remember(home.path(), None);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "2:1:1:1");
    assert!(company_tools::authority::require_migration_ready(home.path()).is_ok());
    assert!(company_tools::authority::transport_lease(home.path()).is_ok());
    assert!(CompanyTools::load(home.path()).is_ok());
    // Lost acknowledgement after append must not duplicate a rebuild event,
    // nor reuse the earlier generation's migration success event.
    std::fs::write(&epoch, "2:1:0:0").unwrap();
    remember(home.path(), None);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let events = duduclaw_security::audit::read_recent_events(home.path(), 100);
    let events: Vec<_> = events.iter().filter(|event| event.event_type == "company_tool_rebuilt").collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].details["actor"], admin.user_id);
    assert_eq!(events[0].details["authority_generation"], 2);
}

#[test]
fn migration_success_audit_failure_boot_retry_is_fail_closed_and_deduplicated() {
    let home = v187_home();
    let audit = home.path().join("security_audit.jsonl");
    std::fs::create_dir(&audit).unwrap();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(CompanyTools::check_storage(home.path()).is_ok());
    assert!(initialized(home.path()).unwrap());
    for _ in 0..2 {
        remember(home.path(), None);
        assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::MigrationFailed);
        assert!(CompanyTools::load(home.path()).is_err());
        assert!(company_tools::authority::transport_lease(home.path()).is_err());
        assert_eq!(company_tools::authority::success_audit_state(home.path()).unwrap(), (1, false));
    }
    std::fs::remove_dir(&audit).unwrap();
    remember(home.path(), None);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    assert!(CompanyTools::load(home.path()).is_ok());
    assert_eq!(company_tools::authority::success_audit_state(home.path()).unwrap(), (1, true));

    // Model a crash after durable append but before persisting the acknowledgement.
    std::fs::write(home.path().join(".company-tools-authority/epoch"), "1:1:0:0").unwrap();
    remember(home.path(), None);
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let events = duduclaw_security::audit::read_recent_events(home.path(), 100);
    let events: Vec<_> = events.iter().filter(|event| event.event_type == "company_tools_migrated").collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].details["actor"], MIGRATION_ACTOR);
    assert_eq!(events[0].details["report"]["stdio"], 1);
    assert_eq!(events[0].details["authority_generation"], 1);
}

#[test]
fn consumed_legacy_grant_allows_confirmed_discard_rebuild_without_importing_ciphertext() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    let old = crate::config_crypto::encrypt_value(&local_definition("old-vendor").to_string(), home.path()).unwrap();
    let mut missing = CompanyTools::load(home.path()).unwrap().source("files").unwrap().unwrap();
    missing.server = "missing_definition".into();
    store::write(home.path(), |w| {
        w.upsert_source(&missing)?;
        w.set_meta("definition:files", &old)?;
        w.set_meta("definition:missing_definition", "corrupt")
    }).unwrap();
    let epoch = home.path().join(".company-tools-authority/epoch");
    std::fs::write(&epoch, "1").unwrap();
    let admin = UserContext::admin_fallback();
    let mut member = admin.clone();
    member.role = UserRole::Employee;
    assert!(discard_and_rebuild(home.path(), &admin, true, true).is_err()); // No gateway lock.
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    assert!(rebuild(home.path(), &admin, true).is_err());
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "1:1:0:0");
    assert!(CompanyTools::check_storage(home.path()).is_ok());
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    // Repairing the corrupt row does not restore import eligibility.
    let conn = reader(home.path());
    assert_eq!(conn.query_row("SELECT value FROM meta WHERE key='definition:files'", [],
        |r| r.get::<_, String>(0)).unwrap(), old);
    drop(conn);
    let conn = rusqlite::Connection::open(company_tools::database_path(home.path())).unwrap();
    conn.execute("UPDATE meta SET value=?1 WHERE key='definition:missing_definition'", [&old]).unwrap();
    drop(conn);
    assert!(rebuild(home.path(), &admin, true).is_err());
    assert!(discard_and_rebuild(home.path(), &member, true, true).is_err());
    assert!(discard_and_rebuild(home.path(), &admin, false, true).is_err());
    assert!(discard_and_rebuild(home.path(), &admin, true, false).is_err());
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "1:1:0:0");

    let config_path = home.path().join("config.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, "invalid = [").unwrap();
    assert!(discard_and_rebuild(home.path(), &admin, true, true).is_err());
    assert!(CompanyTools::check_storage(home.path()).is_ok());
    assert!(company_tools::authority::require_migration_ready(home.path()).is_err());
    std::fs::write(&config_path, config).unwrap();

    let report = discard_and_rebuild(home.path(), &admin, true, true).unwrap();
    assert!(report.needs_admin_review.iter().any(|r| r.server == "missing_definition"
        && r.reason == "definition_needs_admin_review"));
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::Ok);
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "2:1:1:1");
    assert!(std::fs::read_to_string(home.path().join("config.toml")).unwrap().contains("registry_initialized = true"));
    let registry = CompanyTools::load(home.path()).unwrap();
    assert_eq!(registry.state_of("missing_definition"), SourceState::Disabled);
    assert!(registry.assigned_agents("missing_definition").unwrap().is_empty());
    assert!(registry.source("files").unwrap().unwrap().enabled);
    assert!(registry.meta("definition:files").unwrap().is_none());
    assert!(registry.meta("definition:missing_definition").unwrap().is_none());
    let db = company_tools::database_path(home.path());
    let backups: Vec<_> = std::fs::read_dir(db.parent().unwrap()).unwrap().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("company-tools-recovery-")).collect();
    assert_eq!(backups.len(), 1);
    let evidence = rusqlite::Connection::open_with_flags(backups[0].path().join(company_tools::DATABASE),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(evidence.query_row("SELECT value FROM meta WHERE key='definition:files'", [],
        |r| r.get::<_, String>(0)).unwrap(), old);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("company_tool_registry_discard_confirmed"));
    assert!(audit.contains("company_tool_rebuilt"));
    assert!(company_tools::authority::transport_lease(home.path()).is_ok());
    // A healthy registry cannot be reset, even with both confirmations.
    assert!(discard_and_rebuild(home.path(), &admin, true, true).is_err());
    // Restoring legacy bytes after recovery must never reopen the import window.
    store::write(home.path(), |w| w.set_meta("definition:files", &old)).unwrap();
    assert!(crate::company_tool_definition::migrate(home.path(), true).is_err());
    assert_eq!(std::fs::read_to_string(&epoch).unwrap(), "2:1:0:1");
    assert!(CompanyTools::load(home.path()).is_err());
}


#[test]
fn recorded_migration_failure_closes_an_otherwise_readable_registry() {
    let home = v187_home();
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
    remember(home.path(), Some("migration failed before transaction".into()));
    assert!(CompanyTools::check_storage(home.path()).is_ok());
    assert_eq!(registry_status(home.path()).registry_state, RegistryState::MigrationFailed);
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(store::write(home.path(), |_| Ok(())).is_err());
    assert_eq!(initialize_on_boot(home.path()).registry_state, RegistryState::Ok);
}
