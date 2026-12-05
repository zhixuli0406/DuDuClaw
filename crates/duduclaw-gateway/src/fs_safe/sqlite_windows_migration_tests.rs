use super::*;
use duduclaw_core::private_sqlite::{approval_store_status, private_store_status, StoreStatus};

fn legacy(home: &Path, name: &str) {
    let conn = rusqlite::Connection::open(home.join(name)).unwrap();
    conn.execute_batch("CREATE TABLE grants(state TEXT); INSERT INTO grants VALUES('active')").unwrap();
}

fn state(conn: &rusqlite::Connection) -> String {
    conn.query_row("SELECT state FROM grants", [], |r| r.get(0)).unwrap()
}

fn prepared(home: &Path, name: &str) -> (SafeDir, SafeDir, UserToken, Vec<LegacyFile>) {
    let (home, directory, user) = private_directory(home).unwrap();
    let legacy = SafeDir::open_nofollow(&home, false).unwrap();
    let pins = pin_legacy(&legacy, name, &user).unwrap();
    let digest = legacy_digest(&legacy, name, &pins).unwrap();
    snapshot(&home, &directory, name, &pins, &user).unwrap();
    let staging = format!("{name}.migrating");
    let verified = Verified { version: 1, legacy: digest, deleting: false,
        staging: secure_digest(&directory, &staging, &user).unwrap() };
    write_marker(&directory, &format!("{staging}.verified"), &verified, &user).unwrap();
    (directory, legacy, user, pins)
}

#[test]
fn both_locations_refuse_gateway_core_status_and_existing_readers() {
    for name in ["approvals.db", "autopilot.db"] {
        let home = super::super::tests::home();
        legacy(home.path(), name);
        drop(open(home.path(), name).unwrap());
        let error = open_migrating(home.path(), name).err().unwrap();
        assert!(error.contains("both a legacy and a secure"), "{error}");
        assert!(matches!(private_store_status(home.path(), name), StoreStatus::Unavailable(reason)
            if reason.contains("administrator must remove the stale one")));
        assert!(super::super::private_exists(home.path(), name).is_err());
        let path = super::super::super::database_path(home.path(), name);
        assert!(super::super::open_existing(path.parent().unwrap(), name,
            super::super::super::Access::ReadOnly).is_err());
        if name == "approvals.db" {
            let error = duduclaw_core::private_sqlite::windows::open_approvals(home.path()).err().unwrap();
            assert!(error.to_string().contains("both a legacy and a secure approvals database"));
        }
        assert!(home.path().join(name).is_file());
        assert!(path.is_file());
    }
}

#[test]
fn verified_staging_without_legacy_is_published_after_crash() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (directory, _, _, pins) = prepared(home.path(), "approvals.db");
    assert!(delete_legacy(&pins).is_ok());
    drop(pins);
    assert!(matches!(approval_store_status(home.path()), StoreStatus::Unavailable(_)));
    let conn = open_migrating(home.path(), "approvals.db").unwrap();
    assert_eq!(state(&conn), "active");
    assert!(directory.entry("approvals.db.migrating").unwrap().is_none());
    assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_none());
    assert!(!home.path().join("approvals.db").exists());
}

#[test]
fn staging_without_marker_is_discarded_and_rebuilt_from_legacy() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (directory, _, user, pins) = prepared(home.path(), "approvals.db");
    drop(pins);
    remove_if_present(&directory, "approvals.db.migrating.verified", &user).unwrap();
    let conn = rusqlite::Connection::open(home.path().join("approvals.db")).unwrap();
    conn.execute("UPDATE grants SET state='revoked'", []).unwrap();
    drop(conn);
    let conn = open_migrating(home.path(), "approvals.db").unwrap();
    assert_eq!(state(&conn), "revoked");
}

#[test]
fn changed_legacy_rebuilds_verified_snapshot_before_any_deletion() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (_, _, _, pins) = prepared(home.path(), "approvals.db");
    drop(pins);
    let conn = rusqlite::Connection::open(home.path().join("approvals.db")).unwrap();
    conn.execute("UPDATE grants SET state='revoked'", []).unwrap();
    drop(conn);
    let conn = open_migrating_with(home.path(), "approvals.db", || {
        assert!(home.path().join("approvals.db").is_file());
        let staging = open(home.path(), "approvals.db.migrating").unwrap();
        assert_eq!(state(&staging), "revoked", "new revocation must survive before deletion");
    }).unwrap();
    assert_eq!(state(&conn), "revoked");
}

#[test]
fn unchanged_verified_snapshot_resumes_deletion() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    drop(prepared(home.path(), "approvals.db"));
    let conn = open_migrating(home.path(), "approvals.db").unwrap();
    assert_eq!(state(&conn), "active");
    assert!(!home.path().join("approvals.db").exists());
}

#[test]
fn original_pins_deny_writes_and_new_sidecar_aborts_without_deleting_legacy() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    // Existing sidecars must be pinned too; leave SHM absent to inject a
    // file-set change after the verified backup, through the test hook.
    for suffix in ["-wal", "-journal"] {
        std::fs::write(home.path().join(format!("approvals.db{suffix}")), []).unwrap();
    }
    let original = std::fs::read(home.path().join("approvals.db")).unwrap();
    let error = open_migrating_with(home.path(), "approvals.db", || {
        for suffix in ["", "-wal", "-journal"] {
            let path = home.path().join(format!("approvals.db{suffix}"));
            assert!(OpenOptions::new().write(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&path).is_err(), "writer unexpectedly admitted: {suffix}");
            assert!(std::fs::rename(&path, path.with_extension("moved")).is_err());
        }
        std::fs::write(home.path().join("approvals.db-shm"), b"late sidecar").unwrap();
    }).err().unwrap();
    assert!(error.contains(CHANGED), "{error}");
    assert_eq!(std::fs::read(home.path().join("approvals.db")).unwrap(), original);
    assert_eq!(std::fs::read(home.path().join("approvals.db-shm")).unwrap(), b"late sidecar");
    for suffix in ["", ".migrating", ".migrating.verified", ".migrating.source"] {
        assert!(!super::super::super::database_path(home.path(), &format!("approvals.db{suffix}")).exists());
    }
}

#[test]
fn existing_legacy_writer_refuses_before_snapshot() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let writer = rusqlite::Connection::open(home.path().join("approvals.db")).unwrap();
    writer.execute("UPDATE grants SET state='revoked'", []).unwrap();
    assert!(open_migrating(home.path(), "approvals.db").is_err());
    assert_eq!(state(&writer), "revoked");
    assert!(!super::super::super::database_path(home.path(), "approvals.db").exists());
}

#[test]
fn status_distinguishes_absence_legacy_invalid_directory_and_staging() {
    let home = super::super::tests::home();
    assert_eq!(approval_store_status(home.path()), StoreStatus::Absent);
    legacy(home.path(), "approvals.db");
    assert!(matches!(approval_store_status(home.path()), StoreStatus::Unavailable(_)));
    std::fs::remove_file(home.path().join("approvals.db")).unwrap();
    std::fs::create_dir(home.path().join("secure-db")).unwrap();
    // Inherited but unprotected ACL must not be treated as an empty store.
    assert!(matches!(approval_store_status(home.path()), StoreStatus::Unavailable(_)));
    std::fs::remove_dir(home.path().join("secure-db")).unwrap();
    std::fs::write(home.path().join("secure-db"), b"invalid directory").unwrap();
    assert!(matches!(approval_store_status(home.path()), StoreStatus::Unavailable(_)));
    std::fs::remove_file(home.path().join("secure-db")).unwrap();
    drop(open(home.path(), "approvals.db.migrating").unwrap());
    assert!(matches!(approval_store_status(home.path()), StoreStatus::Unavailable(_)));
}

#[test]
fn corrupted_verified_staging_without_legacy_never_publishes() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (_, _, _, pins) = prepared(home.path(), "approvals.db");
    assert!(delete_legacy(&pins).is_ok());
    drop(pins);
    let staging = open(home.path(), "approvals.db.migrating").unwrap();
    staging.execute("UPDATE grants SET state='corrupt'", []).unwrap();
    drop(staging);
    assert!(open_migrating(home.path(), "approvals.db").is_err());
    assert!(!super::super::super::database_path(home.path(), "approvals.db").exists());
}

#[test]
fn crash_after_publication_removes_marker_only_after_digest_check() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (directory, _, _, pins) = prepared(home.path(), "approvals.db");
    assert!(delete_legacy(&pins).is_ok());
    drop(pins);
    std::fs::rename(super::super::super::database_path(home.path(), "approvals.db.migrating"),
        super::super::super::database_path(home.path(), "approvals.db")).unwrap();
    let conn = open_migrating(home.path(), "approvals.db").unwrap();
    assert_eq!(state(&conn), "active");
    assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_none());
}

#[test]
fn interrupted_deletion_never_rebuilds_from_a_partial_legacy_set() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (directory, _, user, pins) = prepared(home.path(), "approvals.db");
    drop(pins);
    let mut marker = read_marker(&directory, "approvals.db.migrating.verified", &user).unwrap().unwrap();
    marker.deleting = true;
    replace_marker(home.path(), &directory, "approvals.db.migrating.verified", &marker, &user).unwrap();
    // A changed file set after the deletion commitment is ambiguous: it
    // could be an incomplete rollback, so preserve both sources for recovery.
    std::fs::write(home.path().join("approvals.db-wal"), []).unwrap();
    let error = open_migrating(home.path(), "approvals.db").err().unwrap();
    assert!(error.contains("changed after deletion began"), "{error}");
    assert!(home.path().join("approvals.db").is_file());
    assert!(directory.entry("approvals.db.migrating").unwrap().is_some());
    assert!(directory.entry("approvals.db").unwrap().is_none());
}
