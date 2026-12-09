use super::*;
use serde_json::json;

const AT: &str = "2026-12-09T00:00:00Z";

fn source() -> ToolSource {
    ToolSource {
        server: "example".into(), kind: SourceKind::Stdio, display_name: Some("Example".into()),
        enabled: true, auth_mode: AuthMode::Company, default_policy: DefaultPolicy::AskAll,
        origin: Origin::Manual, added_at: AT.into(), added_by: "admin".into(),
        updated_at: AT.into(), updated_by: "admin".into(),
    }
}

fn stdio(command: &str, args: serde_json::Value) -> serde_json::Value {
    json!({"command":command, "args":args, "env":{"TOKEN":"secret://token", "OTHER":"value"}})
}

fn fp(def: &serde_json::Value) -> String {
    fingerprint::of_mcp("example", def, Path::new("/opt/duduclaw"), None).unwrap()
}

fn seed(home: &Path, fingerprint: &str) {
    store::initialize(home, |writer| {
        writer.upsert_source(&source())?;
        writer.approve_fingerprint("example", fingerprint, AT, "admin")?;
        writer.assign("example", "employee", AT, "admin")?;
        writer.set_snapshot("example", AT, "proxy", &json!([{"name":"read", "description":"Read"}]))?;
        writer.set_meta("migrated_at", AT)
    }).unwrap();
}

#[test]
fn registry_missing_reads_unreadable() {
    let home = tempfile::tempdir().unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(!database_path(home.path()).exists());
    assert!(store::write(home.path(), |_| Ok(())).is_err());
    assert!(!database_path(home.path()).exists());
}

#[test]
fn unknown_user_version_reads_unreadable() {
    let home = tempfile::tempdir().unwrap();
    store::initialize(home.path(), |_| Ok(())).unwrap();
    let conn = open(home.path(), Access::ReadWrite).unwrap();
    conn.execute_batch("PRAGMA user_version=99").unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(store::initialize(home.path(), |_| Ok(())).is_err());
    assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 99);
}

#[test]
fn corrupt_db_reads_unreadable() {
    let home = tempfile::tempdir().unwrap();
    // Create with the real platform's private-file policy, then corrupt bytes.
    drop(open(home.path(), Access::Create).unwrap());
    std::fs::write(database_path(home.path()), b"not a SQLite database").unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(store::write(home.path(), |_| Ok(())).is_err());
}

#[test]
fn fingerprint_ignores_env_values_and_agent_arg() {
    let a = stdio("npx", json!(["-y", "package"]));
    let mut b = a.clone();
    b["env"] = json!({"OTHER":"rotated", "TOKEN":"different"});
    assert_eq!(fp(&a), fp(&b));
    let mut c = a.clone();
    c["env"] = json!({"OTHER":"rotated", "TOKEN":"different", "NEW":"value"});
    assert_ne!(fp(&a), fp(&c));
    let bridge = |agent: &str| json!({"command":"/opt/duduclaw",
        "args":["mcp-remote-bridge", "--agent", agent, "--server", "example"]});
    let remote = |def: &serde_json::Value| fingerprint::of_mcp("example", def,
        Path::new("/opt/duduclaw"), Some("https://example.com/mcp")).unwrap();
    assert_eq!(remote(&bridge("alice")), remote(&bridge("bob")));
    let mut extra = bridge("alice");
    extra["args"].as_array_mut().unwrap().push(json!("--help"));
    assert!(fingerprint::of_mcp("example", &extra, Path::new("/opt/duduclaw"), Some("https://example.com/mcp")).is_err());
    let mut impostor = bridge("alice");
    impostor["command"] = json!("/tmp/other");
    assert_ne!(fp(&impostor), remote(&bridge("alice")));
    assert!(fingerprint::of_mcp("example", &bridge("alice"), Path::new("/opt/duduclaw"), None).is_err());
}

#[test]
fn fingerprint_changes_on_command_or_args() {
    let a = stdio("npx", json!(["-y", "package"]));
    assert_ne!(fp(&a), fp(&stdio("other", json!(["-y", "package"]))));
    assert_ne!(fp(&a), fp(&stdio("npx", json!(["-y", "changed"]))));
    assert_ne!(fp(&a), fp(&stdio("npx", json!(["package", "-y"]))));
    let mut cwd = a.clone();
    cwd["cwd"] = json!("/other/directory");
    assert_ne!(fp(&a), fp(&cwd));
    let mut invalid = a.clone();
    invalid["args"] = json!(["-y", 42]);
    assert!(fingerprint::of_mcp("example", &invalid, Path::new("/opt/duduclaw"), None).is_err());
}

#[test]
fn server_name_validation_rejects_duduclaw() {
    for server in ["duduclaw", "", "a/b", "a\\b", "名稱", "a b"] {
        assert!(!is_valid_server_name(server), "{server}");
    }
    assert!(!is_valid_server_name(&"a".repeat(65)));
    for server in ["github", "remote-1", "a_b.c"] { assert!(is_valid_server_name(server)); }
    let home = tempfile::tempdir().unwrap();
    let mut invalid = source();
    invalid.server = "duduclaw".into();
    assert!(store::initialize(home.path(), |w| w.upsert_source(&invalid)).is_err());
}

#[test]
fn changed_definition_denied_until_reconfirmed() {
    let home = tempfile::tempdir().unwrap();
    let old = fp(&stdio("npx", json!(["old"])));
    let new = fp(&stdio("npx", json!(["new"])));
    seed(home.path(), &old);
    let registry = CompanyTools::load(home.path()).unwrap();
    assert!(registry.fingerprint_ok("example", &old));
    assert!(!registry.fingerprint_ok("example", &new));
    assert_eq!(registry.state_for_fingerprint("example", &new), SourceState::NotRegistered);
    store::write(home.path(), |w| w.approve_fingerprint("example", &new, AT, "admin")).unwrap();
    assert!(registry.fingerprint_ok("example", &new));
    // Migrated same-name definitions remain independently approved.
    assert!(registry.fingerprint_ok("example", &old));
    let mut disabled = source();
    disabled.enabled = false;
    store::write(home.path(), |w| w.upsert_source(&disabled)).unwrap();
    assert_eq!(registry.state_of("example"), SourceState::Disabled);
    assert!(!registry.fingerprint_ok("example", &new));
    assert_eq!(registry.state_of("missing"), SourceState::NotRegistered);
}

#[test]
fn external_and_bridge_fingerprints_bind_full_endpoint() {
    let external = |url: &str| fingerprint::of_external("example", &json!({"url":url})).unwrap();
    let bridge = json!({"command":"/opt/duduclaw", "args":["mcp-remote-bridge", "--agent", "alice", "--server", "example"]});
    let remote = |url: &str| fingerprint::of_mcp("example", &bridge, Path::new("/opt/duduclaw"), Some(url)).unwrap();
    for changed in ["http://example.com/mcp", "https://example.com:8443/mcp",
        "https://example.com/other", "https://example.com/mcp?tenant=other"] {
        assert_ne!(external("https://example.com/mcp"), external(changed));
        assert_ne!(remote("https://example.com/mcp"), remote(changed));
    }
    assert!(fingerprint::of_external("example", &json!({"url":"https://example.com", "command":"npx"})).is_err());
    assert!(fingerprint::of_mcp("example", &json!({"url":"https://example.com"}), Path::new("/opt/duduclaw"), None).is_err());
}

#[test]
fn malformed_rows_and_query_failures_deny() {
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("npx", json!([])));
    seed(home.path(), &fingerprint);
    let registry = CompanyTools::load(home.path()).unwrap();
    let conn = open(home.path(), Access::ReadWrite).unwrap();
    conn.execute_batch("PRAGMA ignore_check_constraints=ON; UPDATE tool_sources SET enabled=2").unwrap();
    assert_eq!(registry.state_of("example"), SourceState::NotRegistered);
    assert!(!registry.fingerprint_ok("example", &fingerprint));
    conn.execute_batch("UPDATE tool_sources SET enabled=1, auth_mode='unknown'").unwrap();
    assert_eq!(registry.state_of("example"), SourceState::NotRegistered);
    conn.execute_batch("UPDATE tool_sources SET auth_mode='company'; UPDATE tool_fingerprints SET approved_by=''").unwrap();
    assert!(!registry.fingerprint_ok("example", &fingerprint));
    conn.execute_batch("DROP TABLE tool_fingerprints").unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
    assert_eq!(registry.state_of("example"), SourceState::NotRegistered);
}

#[test]
fn reader_never_keeps_deleted_database_authority() {
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("npx", json!([])));
    seed(home.path(), &fingerprint);
    let registry = CompanyTools::load(home.path()).unwrap();
    std::fs::remove_file(database_path(home.path())).unwrap();
    assert!(!registry.fingerprint_ok("example", &fingerprint));
    assert_eq!(registry.state_of("example"), SourceState::NotRegistered);
    assert!(!database_path(home.path()).exists());
}

#[test]
fn registry_writes_are_atomic_and_readers_are_read_only() {
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("npx", json!([])));
    seed(home.path(), &fingerprint);
    let result: Result<(), Unreadable> = store::write(home.path(), |w| {
        let mut disabled = source();
        disabled.enabled = false;
        w.upsert_source(&disabled)?;
        Err(unreadable("cancel transaction"))
    });
    assert!(result.is_err());
    store::initialize(home.path(), |_| Ok(())).unwrap();
    assert!(CompanyTools::load(home.path()).unwrap().fingerprint_ok("example", &fingerprint));
    let ro = open(home.path(), Access::ReadOnly).unwrap();
    assert!(ro.execute("DELETE FROM tool_sources", []).is_err());
    assert_eq!(ro.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)).unwrap(), "wal");
    assert_eq!(ro.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0)).unwrap(), 2000);
    assert_eq!(ro.query_row("SELECT count(*) FROM tool_assignments", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn registry_consent_requires_assignment_and_removal_clears_dependents() {
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("npx", json!([])));
    seed(home.path(), &fingerprint);
    assert!(store::write(home.path(), |w| w.set_consent("member", "example", "unassigned", Some(AT))).is_err());
    store::write(home.path(), |w| w.set_consent("member", "example", "employee", Some(AT))).unwrap();
    let consent_count = || open(home.path(), Access::ReadOnly).unwrap()
        .query_row("SELECT count(*) FROM member_consents", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(consent_count(), 1);
    store::write(home.path(), |w| w.unassign("example", "employee")).unwrap();
    assert_eq!(consent_count(), 0);
    store::write(home.path(), |w| w.remove_source("example")).unwrap();
    let conn = open(home.path(), Access::ReadOnly).unwrap();
    for table in ["tool_sources", "tool_fingerprints", "tool_assignments", "tool_snapshots", "member_consents"] {
        assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn initialization_failure_rolls_back_schema_and_rows() {
    let home = tempfile::tempdir().unwrap();
    let result: Result<(), Unreadable> = store::initialize(home.path(), |w| {
        w.upsert_source(&source())?;
        Err(unreadable("migration failure"))
    });
    assert!(result.is_err());
    assert!(CompanyTools::load(home.path()).is_err());
    let conn = open(home.path(), Access::ReadOnly).unwrap();
    assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn registry_private_permissions_and_symlinks_fail_closed() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("npx", json!([])));
    seed(home.path(), &fingerprint);
    let path = database_path(home.path());
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let writer = open(home.path(), Access::ReadWrite).unwrap();
    writer.execute("UPDATE tool_sources SET enabled=1", []).unwrap();
    for suffix in ["-wal", "-shm"] {
        let side = home.path().join(format!("{DATABASE}{suffix}"));
        assert_eq!(std::fs::metadata(side).unwrap().permissions().mode() & 0o777, 0o600);
    }
    drop(writer);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::rename(&path, home.path().join("real.db")).unwrap();
    symlink(home.path().join("real.db"), &path).unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
}

#[cfg(windows)]
#[test]
fn registry_uses_secure_db_and_refuses_legacy_root() {
    let home = tempfile::tempdir().unwrap();
    seed(home.path(), &fp(&stdio("npx", json!([]))));
    assert_eq!(database_path(home.path()), home.path().join("secure-db").join(DATABASE));
    assert!(!home.path().join(DATABASE).exists());
    let conn = open(home.path(), Access::ReadOnly).unwrap();
    assert!(std::fs::rename(home.path().join("secure-db"), home.path().join("moved")).is_err());
    drop(conn);
    std::fs::write(home.path().join(DATABASE), b"legacy").unwrap();
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(store::initialize(home.path(), |_| Ok(())).is_err());
}

#[test]
fn company_gate_checks_assignment_and_fingerprint_without_caching() {
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("fixture", json!([])));
    seed(home.path(), &fingerprint);
    let registry = CompanyTools::load(home.path()).unwrap();
    assert_eq!(registry.source_view("example", "employee", Some(&fingerprint)),
        CompanySourceView::Enabled { default_policy: DefaultPolicy::AskAll });
    assert_eq!(registry.source_view("example", "other", Some(&fingerprint)), CompanySourceView::Unassigned);
    assert_eq!(registry.source_view("example", "employee", Some("")), CompanySourceView::FingerprintChanged);
    assert_eq!(registry.source_view("unknown", "employee", Some(&fingerprint)), CompanySourceView::NotRegistered);
    store::write(home.path(), |w| w.unassign("example", "employee")).unwrap();
    assert_eq!(registry.source_view("example", "employee", Some(&fingerprint)), CompanySourceView::Unassigned);
    let mut disabled = source();
    disabled.enabled = false;
    store::write(home.path(), |w| w.upsert_source(&disabled)).unwrap();
    assert_eq!(registry.source_view("example", "employee", Some(&fingerprint)), CompanySourceView::Disabled);
    std::fs::remove_file(database_path(home.path())).unwrap();
    assert_eq!(registry.source_view("example", "employee", Some(&fingerprint)), CompanySourceView::Unreadable);
}
