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
    let pins = pin_legacy(&legacy, name, &user, false).unwrap();
    let members = legacy_members(&legacy, name, &pins).unwrap();
    snapshot(&home, &directory, name, &pins, &user).unwrap();
    let staging = format!("{name}.migrating");
    let verified = Verified { version: 2, legacy: members, deleting: false,
        staging: secure_digest(&directory, &staging, &user).unwrap() };
    write_marker(&home, &directory, &format!("{staging}.identity"), &verified, &user).unwrap();
    write_marker(&home, &directory, &format!("{staging}.verified"), &verified, &user).unwrap();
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
    write_marker(home.path(), &directory, "approvals.db.migrating.verified", &marker, &user).unwrap();
    // A changed file set after the deletion commitment is ambiguous: it
    // could be an incomplete rollback, so preserve both sources for recovery.
    std::fs::write(home.path().join("approvals.db-wal"), []).unwrap();
    let error = open_migrating(home.path(), "approvals.db").err().unwrap();
    assert!(error.contains("changed after deletion began"), "{error}");
    assert!(home.path().join("approvals.db").is_file());
    assert!(directory.entry("approvals.db.migrating").unwrap().is_some());
    assert!(directory.entry("approvals.db").unwrap().is_none());
}

fn deleting(home: &Path) -> (SafeDir, SafeDir, UserToken, Vec<LegacyFile>) {
    legacy(home, "approvals.db");
    for suffix in ["-wal", "-journal"] {
        std::fs::write(home.join(format!("approvals.db{suffix}")), []).unwrap();
    }
    let prepared = prepared(home, "approvals.db");
    let (directory, _, user, _) = &prepared;
    let mut marker = read_marker(directory, "approvals.db.migrating.verified", user).unwrap().unwrap();
    marker.deleting = true;
    write_marker(home, directory, "approvals.db.migrating.verified", &marker, user).unwrap();
    prepared
}

fn crash_after_deleting(pins: Vec<LegacyFile>, suffix: &str) {
    let (deleted, remaining): (Vec<_>, Vec<_>) = pins.into_iter().partition(|pin| pin.suffix == suffix);
    assert_eq!(deleted.len(), 1);
    assert!(delete_legacy(&deleted).is_ok());
    drop(deleted);
    drop(remaining);
}

fn assert_published(home: &Path, directory: &SafeDir) {
    let conn = open_migrating(home, "approvals.db").unwrap();
    assert_eq!(state(&conn), "active");
    for suffix in SUFFIXES {
        assert!(!home.join(format!("approvals.db{suffix}")).exists());
    }
    for suffix in [".migrating", ".migrating.verified", ".migrating.identity", ".migrating.verified.next"] {
        assert!(directory.entry(&format!("approvals.db{suffix}")).unwrap().is_none());
    }
}

#[test]
fn crash_after_main_deletion_resumes_with_sidecars_remaining() {
    let home = super::super::tests::home();
    let (directory, _, _, pins) = deleting(home.path());
    crash_after_deleting(pins, "");
    assert!(!home.path().join("approvals.db").exists());
    assert!(home.path().join("approvals.db-wal").exists());
    assert_published(home.path(), &directory);
}

#[test]
fn crash_after_partial_sidecar_deletion_resumes_with_main_remaining() {
    let home = super::super::tests::home();
    let (directory, _, _, pins) = deleting(home.path());
    crash_after_deleting(pins, "-wal");
    assert!(home.path().join("approvals.db").exists());
    assert!(!home.path().join("approvals.db-wal").exists());
    assert_published(home.path(), &directory);
}

#[test]
fn unexpected_or_tampered_member_after_partial_deletion_preserves_every_remaining_file() {
    for suffix in ["-shm", "-journal"] {
        let home = super::super::tests::home();
        let (directory, _, user, pins) = deleting(home.path());
        crash_after_deleting(pins, "-wal");
        std::fs::write(home.path().join(format!("approvals.db{suffix}")), b"tampered").unwrap();
        let original = std::fs::read(home.path().join("approvals.db")).unwrap();
        let staging = secure_digest(&directory, "approvals.db.migrating", &user).unwrap();
        let error = open_migrating(home.path(), "approvals.db").err().unwrap();
        assert!(error.contains("changed after deletion began"), "{error}");
        assert_eq!(std::fs::read(home.path().join("approvals.db")).unwrap(), original);
        assert_eq!(std::fs::read(home.path().join(format!("approvals.db{suffix}"))).unwrap(), b"tampered");
        assert!(home.path().join("approvals.db-journal").exists());
        assert_eq!(secure_digest(&directory, "approvals.db.migrating", &user).unwrap(), staging);
        assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_some());
        assert!(directory.entry("approvals.db.migrating.identity").unwrap().is_some());
        assert!(directory.entry("approvals.db").unwrap().is_none());
    }
}

#[test]
fn replaced_identical_member_after_partial_deletion_refuses_recovery() {
    let home = super::super::tests::home();
    let (directory, _, user, pins) = deleting(home.path());
    crash_after_deleting(pins, "-wal");

    let path = home.path().join("approvals.db");
    let original = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, &original).unwrap();

    let staging = secure_digest(&directory, "approvals.db.migrating", &user).unwrap();
    let error = open_migrating(home.path(), "approvals.db").err().unwrap();
    assert!(error.contains("changed after deletion began"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(secure_digest(&directory, "approvals.db.migrating", &user).unwrap(), staging);
    assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_some());
    assert!(directory.entry("approvals.db.migrating.identity").unwrap().is_some());
    assert!(directory.entry("approvals.db").unwrap().is_none());
}

fn damage_marker(home: &Path, bytes: &[u8]) {
    std::fs::write(super::super::super::database_path(home, "approvals.db.migrating.verified"), bytes).unwrap();
}

#[test]
fn unparsable_marker_with_intact_legacy_is_discarded_and_rebuilt() {
    for bytes in [b"{\"version\":2,".as_slice(), b"not JSON".as_slice()] {
        let home = super::super::tests::home();
        legacy(home.path(), "approvals.db");
        let (directory, _, _, pins) = prepared(home.path(), "approvals.db");
        drop(pins);
        damage_marker(home.path(), bytes);
        // Prove recovery rebuilds from the intact legacy, not the old staging.
        let staging = open(home.path(), "approvals.db.migrating").unwrap();
        staging.execute("UPDATE grants SET state='corrupt'", []).unwrap();
        drop(staging);
        assert_published(home.path(), &directory);
    }
}

#[test]
fn unparsable_marker_rebuilds_updated_bytes_with_unchanged_legacy_identities() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    drop(prepared(home.path(), "approvals.db"));
    let conn = rusqlite::Connection::open(home.path().join("approvals.db")).unwrap();
    conn.execute("UPDATE grants SET state='revoked'", []).unwrap();
    drop(conn);
    damage_marker(home.path(), b"{");
    let conn = open_migrating(home.path(), "approvals.db").unwrap();
    assert_eq!(state(&conn), "revoked");
}

#[test]
fn unparsable_marker_with_missing_legacy_members_refuses_without_further_deletion() {
    for suffix in ["", "-wal"] {
        let home = super::super::tests::home();
        let (directory, _, _, pins) = deleting(home.path());
        crash_after_deleting(pins, suffix);
        damage_marker(home.path(), b"{");
        assert!(open_migrating(home.path(), "approvals.db").is_err());
        assert!(home.path().join("approvals.db-journal").exists());
        assert!(directory.entry("approvals.db.migrating").unwrap().is_some());
        assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_some());
        assert!(directory.entry("approvals.db").unwrap().is_none());
    }
    let home = super::super::tests::home();
    let (directory, _, _, pins) = deleting(home.path());
    assert!(delete_legacy(&pins).is_ok());
    drop(pins);
    damage_marker(home.path(), b"{");
    assert!(open_migrating(home.path(), "approvals.db").is_err());
    assert!(directory.entry("approvals.db.migrating").unwrap().is_some());
    assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_some());
    assert!(directory.entry("approvals.db").unwrap().is_none());
}

#[test]
fn unparsable_marker_with_replaced_legacy_identity_refuses() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (directory, _, _, pins) = prepared(home.path(), "approvals.db");
    drop(pins);
    let path = home.path().join("approvals.db");
    let bytes = std::fs::read(&path).unwrap();
    std::fs::rename(&path, home.path().join("original.db")).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    damage_marker(home.path(), b"{");
    assert!(open_migrating(home.path(), "approvals.db").is_err());
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert!(directory.entry("approvals.db.migrating").unwrap().is_some());
    assert!(directory.entry("approvals.db").unwrap().is_none());
}

#[test]
fn unparsable_marker_without_identity_evidence_refuses() {
    let home = super::super::tests::home();
    legacy(home.path(), "approvals.db");
    let (directory, _, user, pins) = prepared(home.path(), "approvals.db");
    drop(pins);
    remove_if_present(&directory, "approvals.db.migrating.identity", &user).unwrap();
    damage_marker(home.path(), b"{");
    assert!(open_migrating(home.path(), "approvals.db").is_err());
    assert!(home.path().join("approvals.db").exists());
    assert!(directory.entry("approvals.db.migrating").unwrap().is_some());
    assert!(directory.entry("approvals.db.migrating.verified").unwrap().is_some());
    assert!(directory.entry("approvals.db").unwrap().is_none());
}

#[test]
fn leftover_next_is_ignored_with_or_without_a_committed_marker() {
    for committed in [false, true] {
        let home = super::super::tests::home();
        let (directory, _, user, pins) = deleting(home.path());
        if committed {
            crash_after_deleting(pins, "");
        } else {
            drop(pins);
            remove_if_present(&directory, "approvals.db.migrating.verified", &user).unwrap();
        }
        let mut next = create_secure(&directory, "approvals.db.migrating.verified.next", &user).unwrap();
        next.write_all(b"{\"version\":").unwrap();
        next.sync_all().unwrap();
        drop(next);
        assert_published(home.path(), &directory);
    }
}

#[test]
fn status_does_not_wait_for_migration_lock() {
    for name in ["approvals.db", "autopilot.db"] {
        let home = super::super::tests::home();
        let path = super::super::super::database_path(home.path(), name);
        let (_home, _directory, _user) = private_directory(home.path()).unwrap();
        let lock = duduclaw_core::private_sqlite::windows::migration_lock(path.parent().unwrap(), name).unwrap();
        let start = std::time::Instant::now();
        let status = private_store_status(home.path(), name);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(status, StoreStatus::Unavailable("migration in progress".into()));
        // Reproduce the overlap deterministically: a settled database and live
        // connection, with another opener holding the migration lock throughout
        // all status queries. The old immediate try-lock denied every query.
        let live = open(home.path(), name).unwrap();
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..4 {
                let home = home.path();
                workers.push(scope.spawn(move || {
                    for _ in 0..16 {
                        assert_eq!(private_store_status(home, name), StoreStatus::Present);
                        if name == "approvals.db" {
                            assert_eq!(approval_store_status(home), StoreStatus::Present);
                        }
                    }
                }));
            }
            for worker in workers { worker.join().unwrap(); }
        });
        drop(lock);
        assert_eq!(private_store_status(home.path(), name), StoreStatus::Present);
        drop(live);
    }
}

#[test]
fn contended_status_refuses_migration_debris_legacy_and_invalid_sidecars() {
    for name in ["approvals.db", "autopilot.db"] {
        let home = super::super::tests::home();
        let live = open(home.path(), name).unwrap();
        let path = super::super::super::database_path(home.path(), name);
        let directory = path.parent().unwrap();
        let lock = duduclaw_core::private_sqlite::windows::migration_lock(directory, name).unwrap();
        for suffix in [".migrating", ".migrating.verified", ".migrating.verified.next", ".migrating.source",
            ".migrating.identity", ".migrating.identity.next",
            ".migrating-wal", ".migrating-shm", ".migrating-journal",
            ".migrating.source-wal", ".migrating.source-shm", ".migrating.source-journal"] {
            let debris = directory.join(format!("{name}{suffix}"));
            std::fs::write(&debris, b"incomplete migration").unwrap();
            assert!(matches!(private_store_status(home.path(), name), StoreStatus::Unavailable(_)), "{suffix}");
            std::fs::remove_file(debris).unwrap();
        }
        for suffix in SUFFIXES {
            let legacy = home.path().join(format!("{name}{suffix}"));
            std::fs::write(&legacy, b"legacy state").unwrap();
            assert!(matches!(private_store_status(home.path(), name), StoreStatus::Unavailable(_)), "legacy {suffix}");
            std::fs::remove_file(legacy).unwrap();
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = directory.join(format!("{name}{suffix}"));
            std::fs::create_dir(&sidecar).unwrap();
            assert!(matches!(private_store_status(home.path(), name), StoreStatus::Unavailable(_)), "invalid {suffix}");
            std::fs::remove_dir(sidecar).unwrap();
        }
        assert_eq!(private_store_status(home.path(), name), StoreStatus::Present);
        drop(lock);
        drop(live);
    }
}

#[test]
fn settled_status_and_secondary_opens_coexist_with_live_approval_store() {
    let home = super::super::tests::home();
    let live = crate::approval::ApprovalStore::open(home.path()).unwrap();
    let writer = open_migrating(home.path(), "approvals.db").unwrap();
    writer.execute_batch(
        "INSERT INTO cancelled_approval_turns(session_id, turn_id, cancelled_at)
         VALUES ('session', 'turn', '2026-12-06T00:00:00Z')").unwrap();
    drop(writer);
    let autopilot = open_migrating(home.path(), "autopilot.db").unwrap();
    autopilot.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sentinel(value)").unwrap();
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for index in 0..8 {
            let home = home.path();
            let start = &start;
            workers.push(scope.spawn(move || {
                start.wait();
                for _ in 0..16 {
                    match index % 4 {
                        0 => {
                            assert_eq!(approval_store_status(home), StoreStatus::Present);
                            assert_eq!(private_store_status(home, "autopilot.db"), StoreStatus::Present);
                        }
                        1 => { drop(crate::approval::ApprovalStore::open(home).unwrap()); }
                        2 => { drop(open_migrating(home, "autopilot.db").unwrap()); }
                        _ => {
                            assert!(approval_store_status(home).exists().unwrap());
                            let path = super::super::super::database_path(home, "approvals.db");
                            let reader = super::super::open_existing(path.parent().unwrap(), "approvals.db",
                                super::super::super::Access::ReadOnly).unwrap();
                            assert_eq!(reader.query_row("SELECT count(*) FROM cancelled_approval_turns",
                                [], |row| row.get::<_, i64>(0)).unwrap(), 1);
                            let core = duduclaw_core::private_sqlite::windows::open_approvals(home).unwrap().unwrap();
                            assert_eq!(core.query_row("SELECT count(*) FROM cancelled_approval_turns",
                                [], |row| row.get::<_, i64>(0)).unwrap(), 1);
                        }
                    }
                }
            }));
        }
        for worker in workers { worker.join().unwrap(); }
    });
    drop(autopilot);
    drop(live);
}
