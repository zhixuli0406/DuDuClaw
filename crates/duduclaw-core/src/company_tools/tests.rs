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

fn fingerprint_home() -> &'static Path {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let home = tempfile::tempdir().unwrap();
        crate::identity_token::ensure_key(home.path()).unwrap();
        home
    }).path()
}

fn fp(def: &serde_json::Value) -> String {
    fingerprint::of_mcp(fingerprint_home(), "example", def, Path::new("/opt/duduclaw"), None).unwrap()
}

fn finish_migration(home: &Path) {
    use std::io::Write;
    // Core has no gateway audit backend. Model its durable write before using
    // the same acknowledgement/publication APIs; never edit the authority state.
    let (generation, recorded) = authority::success_audit_state(home).unwrap();
    if !recorded {
        let path = home.join("migration-success.fixture");
        crate::with_file_lock(&path, || {
            let mut file = std::fs::File::create(&path)?;
            writeln!(file, "company_tools_migrated:{generation}")?;
            file.sync_all()
        }).unwrap();
        authority::record_success_audit(home, generation).unwrap();
    }
    authority::complete_migration(home).unwrap();
}

fn seed(home: &Path, fingerprint: &str) {
    store::migrate(home, false, |writer, _| {
        writer.upsert_source(&source())?;
        writer.approve_fingerprint("example", fingerprint, AT, "admin")?;
        writer.assign("example", "employee", AT, "admin")?;
        writer.set_snapshot("example", AT, "proxy", &json!([{"name":"read", "description":"Read"}]))?;
        writer.set_meta("migrated_at", AT)
    }).unwrap();
    finish_migration(home);
}

#[test]
fn fresh_install_first_boot_reaches_ready() {
    let home = tempfile::tempdir().unwrap();
    assert!(!authority::initialized(home.path()).unwrap());
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(store::write(home.path(), |_| Ok(())).is_err());
    store::initialize(home.path(), |writer| {
        assert!(authority::transport_lease(home.path()).is_err());
        writer.upsert_source(&source())?;
        assert!(writer.source("example")?.is_some());
        Ok(())
    }).unwrap();
    assert!(CompanyTools::check_storage(home.path()).is_ok());
    assert!(authority::initialized(home.path()).unwrap());
    assert!(CompanyTools::load(home.path()).is_err());
    assert!(store::write(home.path(), |_| Ok(())).is_err());
    assert!(authority::complete_migration(home.path()).is_err());
    finish_migration(home.path());
    authority::require_migration_ready(home.path()).unwrap();
    assert!(CompanyTools::load(home.path()).unwrap().source("example").unwrap().is_some());
    store::write(home.path(), |_| Ok(())).unwrap();

    // Migration bypasses readiness, never the exclusive writer lease.
    let lease = authority::transport_lease(home.path()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(30);
    assert!(crate::fs_lock::with_lock_deadline(deadline, ||
        store::initialize::<()>(home.path(), |_| panic!("migration bypassed the transport lease"))).is_err());
    drop(lease);
    authority::require_migration_ready(home.path()).unwrap();

    // An initialized, audited registry still closes normal operations while
    // migration-scoped reads and writes run, including on subsequent boots.
    store::migrate(home.path(), false, |writer, legacy| {
        assert!(!legacy);
        assert!(authority::require_migration_ready(home.path()).is_err());
        assert!(writer.source("example")?.is_some());
        writer.set_meta("boot_verified", "1")
    }).unwrap();
    assert!(store::write(home.path(), |_| Ok(())).is_err());
    assert!(CompanyTools::load(home.path()).is_err());
    finish_migration(home.path());
    authority::require_migration_ready(home.path()).unwrap();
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
fn migration_completion_requires_success_audit_and_legacy_state_is_unready() {
    let home = tempfile::tempdir().unwrap();
    authority::record_initialized(home.path()).unwrap();
    assert!(authority::complete_migration(home.path()).is_err());
    assert!(authority::require_migration_ready(home.path()).is_err());

    let epoch_path = home.path().join(".company-tools-authority").join("epoch");
    for legacy_state in ["1:1:1", "1:1:1:0"] {
        std::fs::write(&epoch_path, legacy_state).unwrap();
        assert!(authority::require_migration_ready(home.path()).is_err());
        assert_eq!(std::fs::read_to_string(&epoch_path).unwrap(), "1:1:0:0");
    }
}

#[test]
fn unknown_user_version_reads_unreadable() {
    let home = tempfile::tempdir().unwrap();
    store::initialize(home.path(), |_| Ok(())).unwrap();
    finish_migration(home.path());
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
fn fingerprint_changes_on_env_value_and_ignores_agent_arg() {
    let a = stdio("npx", json!(["-y", "package"]));
    let mut b = a.clone();
    b["env"] = json!({"OTHER":"rotated", "TOKEN":"different"});
    assert_ne!(fp(&a), fp(&b));
    let mut c = a.clone();
    c["env"] = json!({"OTHER":"rotated", "TOKEN":"different", "NEW":"value"});
    assert_ne!(fp(&a), fp(&c));
    let bridge = |agent: &str| json!({"command":"/opt/duduclaw",
        "args":["mcp-remote-bridge", "--agent", agent, "--server", "example"]});
    let remote = |def: &serde_json::Value| fingerprint::of_mcp(fingerprint_home(), "example", def,
        Path::new("/opt/duduclaw"), Some("https://example.com/mcp")).unwrap();
    assert_eq!(remote(&bridge("alice")), remote(&bridge("bob")));
    let mut extra = bridge("alice");
    extra["args"].as_array_mut().unwrap().push(json!("--help"));
    assert!(fingerprint::of_mcp(fingerprint_home(), "example", &extra, Path::new("/opt/duduclaw"), Some("https://example.com/mcp")).is_err());
    let mut impostor = bridge("alice");
    impostor["command"] = json!("/tmp/other");
    assert_ne!(fp(&impostor), remote(&bridge("alice")));
    assert!(fingerprint::of_mcp(fingerprint_home(), "example", &bridge("alice"), Path::new("/opt/duduclaw"), None).is_err());
}

#[test]
fn fingerprint_changes_on_command_or_args() {
    let a = stdio("npx", json!(["-y", "package"]));
    assert_ne!(fp(&a), fp(&stdio("other", json!(["-y", "package"]))));
    assert_ne!(fp(&a), fp(&stdio("npx", json!(["-y", "changed"]))));
    assert_ne!(fp(&a), fp(&stdio("npx", json!(["package", "-y"]))));
    let mut cwd = a.clone();
    let directory = tempfile::tempdir().unwrap();
    cwd["cwd"] = json!(directory.path());
    assert_ne!(fp(&a), fp(&cwd));
    let mut invalid = a.clone();
    invalid["args"] = json!(["-y", 42]);
    assert!(fingerprint::of_mcp(fingerprint_home(), "example", &invalid, Path::new("/opt/duduclaw"), None).is_err());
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
    let external = |url: &str| fingerprint::of_external(fingerprint_home(), "example", &json!({"url":url})).unwrap();
    let bridge = json!({"command":"/opt/duduclaw", "args":["mcp-remote-bridge", "--agent", "alice", "--server", "example"]});
    let remote = |url: &str| fingerprint::of_mcp(fingerprint_home(), "example", &bridge, Path::new("/opt/duduclaw"), Some(url)).unwrap();
    for changed in ["http://example.com/mcp", "https://example.com:8443/mcp",
        "https://example.com/other", "https://example.com/mcp?tenant=other"] {
        assert_ne!(external("https://example.com/mcp"), external(changed));
        assert_ne!(remote("https://example.com/mcp"), remote(changed));
    }
    assert!(fingerprint::of_external(fingerprint_home(), "example", &json!({"url":"https://example.com", "command":"npx"})).is_err());
    assert!(fingerprint::of_mcp(fingerprint_home(), "example", &json!({"url":"https://example.com"}), Path::new("/opt/duduclaw"), None).is_err());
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
    finish_migration(home.path());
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


#[test]
fn fingerprint_changes_on_env_value() {
    for key in ["BASE_URL", "PATH", "NODE_OPTIONS", "LD_PRELOAD", "API_TOKEN"] {
        let mut def = stdio("node", json!(["server.js"]));
        def["env"] = json!({key:"first"});
        let before = fp(&def);
        def["env"][key] = json!("second");
        assert_ne!(before, fp(&def), "{key}");
    }
    let mut def = stdio("node", json!([]));
    def["env"] = json!({"TOKEN":"secret://vault/one","KEY":"env://API_KEY"});
    let before = fp(&def);
    // Fingerprints consume references, with no environment/backend lookup.
    assert_eq!(before, fp(&def));
    def["env"]["TOKEN"] = json!("secret://vault/two");
    assert_ne!(before, fp(&def));
    def["env"]["KEY"] = json!("env://OTHER_KEY");
    assert_ne!(before, fp(&def));
}

#[test]
fn external_filter_loosening_changes_fingerprint() {
    let fingerprint = |def: &serde_json::Value| fingerprint::of_external(fingerprint_home(), "example", def).unwrap();
    let def = json!({"url":"https://example.test/mcp", "allowed_tools":["read","list"],
        "denied_tools":["delete"], "headers":{"X-Tenant":"one"}, "bearer_token":"env://TOKEN"});
    let before = fingerprint(&def);
    for key in ["allowed_tools", "denied_tools", "headers", "bearer_token"] {
        let mut changed = def.clone();
        changed.as_object_mut().unwrap().remove(key);
        assert_ne!(before, fingerprint(&changed), "{key}");
    }
    let mut reordered = def.clone();
    reordered["allowed_tools"] = json!(["list","read","list"]);
    reordered["headers"] = json!({"x-tenant":"one"});
    assert_eq!(before, fingerprint(&reordered));
    reordered["headers"] = json!({"x-tenant":"two"});
    assert_ne!(before, fingerprint(&reordered));
    for (field, value) in [
        ("allowed_tools", json!(["read"])), ("denied_tools", json!([])),
        ("headers", json!({"X-Tenant":"secret://vault/tenant"})),
        ("bearer_token", json!("env://OTHER_TOKEN")),
    ] {
        let mut changed = def.clone();
        changed[field] = value;
        assert_ne!(before, fingerprint(&changed), "{field}");
    }
    let mut invalid = def;
    invalid["allowed_tools"] = json!("read");
    assert!(fingerprint::of_external(fingerprint_home(), "example", &invalid).is_err());
}

#[test]
fn literal_fingerprints_are_installation_keyed_and_missing_key_denies() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    crate::identity_token::ensure_key(a.path()).unwrap();
    crate::identity_token::ensure_key(b.path()).unwrap();
    let literal = json!({"command":"node", "env":{"TOKEN":"1234"}});
    let digest = |home: &Path, def: &serde_json::Value|
        fingerprint::of_mcp(home, "example", def, Path::new("/opt/duduclaw"), None);
    let first = digest(a.path(), &literal).unwrap();
    assert_eq!(first, digest(a.path(), &literal).unwrap());
    assert_ne!(first, digest(b.path(), &literal).unwrap());
    let reference = json!({"command":"node", "env":{"TOKEN":"secret://vault/token"}});
    assert_eq!(digest(a.path(), &reference).unwrap(), digest(b.path(), &reference).unwrap());
    std::fs::remove_file(crate::identity_token::identity_key_path(a.path())).unwrap();
    assert!(digest(a.path(), &literal).is_err());
    assert!(!crate::identity_token::identity_key_path(a.path()).exists());
}

#[test]
fn concurrent_readers_without_a_writer_are_all_admitted() {
    // Pipelined requests on one bridge or proxy take leases concurrently; with
    // no writer waiting, reader/reader INTENT collisions must never deny.
    let home = tempfile::tempdir().unwrap();
    seed(home.path(), &fp(&stdio("node", json!([]))));
    let home = home.path();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8).map(|_| scope.spawn(move || {
            (0..200).filter_map(|_| authority::transport_lease(home).err().map(|e| e.to_string()))
                .collect::<Vec<_>>()
        })).collect();
        let refused: Vec<String> = workers.into_iter().flat_map(|w| w.join().unwrap()).collect();
        assert!(refused.is_empty(), "readers refused each other without a writer: {} {:?}",
            refused.len(), refused.iter().collect::<std::collections::BTreeSet<_>>());
    });
}

#[test]
fn waiting_writer_blocks_new_transport_leases_and_revokes_under_traffic() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
    use std::time::{Duration, Instant};
    for disable in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let fingerprint = fp(&stdio("node", json!([])));
        seed(home.path(), &fingerprint);
        let old = authority::transport_lease(home.path()).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        std::thread::scope(|scope| {
            let (sent, received) = mpsc::channel();
            let home = home.path();
            scope.spawn(move || {
                let result = store::write(home, |writer| {
                    if disable {
                        let mut source = source();
                        source.enabled = false;
                        writer.upsert_source(&source)
                    } else { writer.unassign("example", "employee") }
                });
                sent.send(result).unwrap();
            });
            let until = Instant::now() + Duration::from_secs(3);
            // The old resource is shared, so refusal here proves writer intent.
            loop {
                if authority::transport_lease(home).is_err() { break; }
                assert!(Instant::now() < until, "writer never closed admission");
                std::thread::yield_now();
            }
            for _ in 0..4 {
                let stop = stop.clone();
                scope.spawn(move || {
                    while !stop.load(Ordering::Acquire) && Instant::now() < until {
                        drop(authority::transport_lease(home));
                        std::thread::yield_now();
                    }
                });
            }
            assert!(received.try_recv().is_err(), "writer must wait for the old lease");
            drop(old);
            let result = received.recv_timeout(Duration::from_secs(3));
            stop.store(true, Ordering::Release);
            result.expect("continuous readers starved revocation").unwrap();
        });
        let registry = CompanyTools::load(home.path()).unwrap();
        assert!(registry.lease_for_source("example", "employee", &fingerprint).is_err());
    }
}

#[test]
fn cwd_ownership_uses_directory_identities() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    for relative in ["agents/alice/work", "agents/bob/work", "agents/alice-evil", "secure-db", "run"] {
        std::fs::create_dir_all(home.path().join(relative)).unwrap();
    }
    for (cwd, allowed) in [
        (home.path().join("agents/alice"), true),
        (home.path().join("agents/alice/work"), cfg!(unix)),
        (outside.path().to_path_buf(), cfg!(unix)),
        (home.path().join("agents/bob/work"), false),
        (home.path().join("agents/alice-evil"), false),
        (home.path().join("secure-db"), false),
        (home.path().join("run"), false),
        (home.path().to_path_buf(), false),
    ] {
        let def = json!({"command":"node", "cwd":cwd});
        let result = fingerprint::spawn_cwd(home.path(), "alice", &def);
        assert_eq!(result.is_ok(), allowed, "{cwd:?}");
        if allowed { assert_eq!(result.unwrap().map(|cwd| cwd.fingerprint_path().to_owned()), Some(cwd.canonicalize().unwrap())); }
        else { assert_eq!(result.unwrap_err().0, fingerprint::CWD_NEEDS_ADMIN_REVIEW); }
    }
}

#[cfg(unix)]
#[test]
fn cwd_ownership_refuses_symlinks_before_admission() {
    let home = tempfile::tempdir().unwrap();
    let alice = home.path().join("agents/alice");
    let bob = home.path().join("agents/bob");
    std::fs::create_dir_all(&alice).unwrap();
    std::fs::create_dir_all(&bob).unwrap();
    std::os::unix::fs::symlink(&bob, alice.join("linked")).unwrap();
    let def = json!({"command":"node", "cwd":alice.join("linked")});
    assert_eq!(fingerprint::spawn_cwd(home.path(), "alice", &def).unwrap_err().0,
        fingerprint::CWD_NEEDS_ADMIN_REVIEW);
}

#[test]
fn relative_command_without_pinned_cwd_refused() {
    let mut relative = json!({"command":"./server","args":[]});
    assert!(fingerprint::spawn_cwd(fingerprint_home(), "alice", &relative).is_err());
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(fingerprint_home().join("agents/alice")).unwrap();
    let own = fingerprint_home().join("agents/alice");
    let path = if cfg!(windows) { own.as_path() } else { dir.path() };
    relative["cwd"] = json!(path);
    assert_eq!(fingerprint::spawn_cwd(fingerprint_home(), "alice", &relative).unwrap().map(|cwd| cwd.fingerprint_path().to_owned()), Some(path.canonicalize().unwrap()));
    let absolute_command = std::env::current_exe().unwrap();
    for (command, arguments) in [("npx", json!(["-y","package"])), ("node", json!(["server.js"])),
        (absolute_command.to_str().unwrap(), json!(["server.js"])), ("python", json!(["-m","server"]))] {
        let mut def = json!({"command":command,"args":arguments});
        assert!(fingerprint::spawn_cwd(fingerprint_home(), "alice", &def).unwrap().is_none());
        def["cwd"] = json!(path);
        assert_eq!(fingerprint::spawn_cwd(fingerprint_home(), "alice", &def).unwrap().map(|cwd| cwd.fingerprint_path().to_owned()), Some(path.canonicalize().unwrap()));
        def["cwd"] = json!(".");
        assert!(fingerprint::spawn_cwd(fingerprint_home(), "alice", &def).is_err());
    }
}

#[test]
fn marker_cannot_be_downgraded_by_any_writer() {
    let home = tempfile::tempdir().unwrap();
    let before = "[company_tools]\nregistry_initialized = true\n";
    authority::guard_config_write(home.path(), "", before).unwrap();
    for after in ["", "[company_tools]\nregistry_initialized=false\n",
        "[company_tools]\nregistry_initialized='true'\n", "company_tools = 1\n"] {
        assert!(authority::guard_config_write(home.path(), before, after).is_err());
        // The protected tombstone still denies even after config.toml is lost.
        assert!(authority::guard_config_write(home.path(), "", after).is_err());
    }
    assert!(authority::config_initialized(home.path(), "").unwrap());
    assert!(authority::guard_config_write(home.path(), before, before).is_ok());
    assert!(crate::authority_coordinator::is_authority_namespace(".company-tools-authority"));
    assert!(crate::authority_coordinator::is_authority_namespace(".COMPANY-TOOLS-AUTHORITY. "));
}

#[test]
fn revocation_between_check_and_spawn_aborts() {
    let home = tempfile::tempdir().unwrap();
    let fingerprint = fp(&stdio("node", json!([])));
    seed(home.path(), &fingerprint);
    let registry = CompanyTools::load(home.path()).unwrap();
    assert!(registry.source_view("example", "employee", Some(&fingerprint)).denial_reason().is_none());
    store::write(home.path(), |w| w.unassign("example", "employee")).unwrap();
    assert!(registry.lease_for_source("example", "employee", &fingerprint).is_err());

}

#[test]
fn transport_lease_excludes_revocation_until_credentials_are_delivered() {
    let home = tempfile::tempdir().unwrap();
    seed(home.path(), &fp(&stdio("node", json!([]))));
    let lease = authority::transport_lease(home.path()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(30);
    assert!(crate::fs_lock::with_lock_deadline(deadline, ||
        store::write(home.path(), |w| w.unassign("example", "employee"))).is_err());
    drop(lease);
    store::write(home.path(), |w| w.unassign("example", "employee")).unwrap();
}
