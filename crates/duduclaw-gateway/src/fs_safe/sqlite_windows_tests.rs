use super::*;

pub(crate) struct TestHome {
    _parent: tempfile::TempDir,
    path: PathBuf,
}

impl TestHome {
    pub(crate) fn path(&self) -> &Path { &self.path }
}

pub(crate) fn home() -> TestHome {
    let parent = crate::fs_safe::private_test_home().unwrap();
    let directory = SafeDir::open_nofollow(parent.path(), false).unwrap();
    let user = token_information(TokenUser).unwrap();
    let security = descriptor(&user, true).unwrap();
    // The fresh child is protected atomically at creation; no TEMP/profile
    // ACL is trusted and no previously exposed directory is promoted.
    let home = directory.child_dir_secure("home", &security.descriptor).unwrap();
    assert!(validate_security(home.directory_file(), &user, true).unwrap().protected);
    let path = parent.path().join("home");
    TestHome { _parent: parent, path }
}

fn dacl(file: &File) -> Vec<u8> {
    let mut acl = null_mut();
    let mut security = null_mut();
    check(unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), &mut acl, null_mut(), &mut security) }).unwrap();
    let _security = unsafe { LocalAllocation::from_raw(security) };
    assert!(!acl.is_null());
    unsafe { std::slice::from_raw_parts(acl.cast::<u8>(), (*acl).AclSize as usize).to_vec() }
}

fn directory_acl_handle(path: &Path) -> File {
    OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).unwrap()
}

fn add_inheritable_users_read(file: &File) {
    let mut acl = null_mut();
    let mut security = null_mut();
    check(unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), &mut acl, null_mut(), &mut security) }).unwrap();
    let _security = unsafe { LocalAllocation::from_raw(security) };
    let mut users = [0u32; 17];
    let mut size = std::mem::size_of_val(&users) as u32;
    assert_ne!(unsafe { CreateWellKnownSid(WinBuiltinUsersSid, null_mut(), users.as_mut_ptr().cast(), &mut size) }, 0);
    let grant = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_GENERIC_READ, grfAccessMode: GRANT_ACCESS,
        grfInheritance: OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
        Trustee: TRUSTEE_W { pMultipleTrustee: null_mut(), MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID, TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: users.as_mut_ptr().cast() },
    };
    let mut expanded = null_mut();
    check(unsafe { SetEntriesInAclW(1, &grant, acl, &mut expanded) }).unwrap();
    let _expanded = unsafe { LocalAllocation::from_raw(expanded.cast()) };
    // SetSecurityInfo propagates this grant to existing unprotected children.
    check(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), expanded, null_mut()) }).unwrap();
}

#[test]
fn private_sqlite_blocks_late_home_acl_inheritance_for_database_and_sidecars() {
    for wal in [false, true] {
        let home = home();
        let db = open(home.path(), "state.db").unwrap();
        db.execute_batch("CREATE TABLE example(value)").unwrap();
        let user = token_information(TokenUser).unwrap();
        let private = db._directory.directory_file();
        let before_acl = dacl(private);
        // This sibling proves the ACL update really propagated, rather than
        // passing only because open handles prevented all propagation.
        let control = home.path().join("inheritance-control");
        std::fs::create_dir(&control).unwrap();
        validate_security(&directory_acl_handle(&control), &user, false).unwrap();
        add_inheritable_users_read(&directory_acl_handle(home.path()));
        assert!(validate_security(&directory_acl_handle(&control), &user, false).is_err());
        assert_eq!(dacl(private), before_acl);
        validate_security(private, &user, true).unwrap();
        if wal { db.execute_batch("PRAGMA journal_mode=WAL").unwrap(); }
        db.execute_batch("BEGIN IMMEDIATE; INSERT INTO example VALUES(1)").unwrap();
        for suffix in if wal { vec!["", "-wal", "-shm"] } else { vec!["", "-journal"] } {
            let file = db._directory.open_read_checked(&format!("state.db{suffix}"), true)
                .unwrap().expect("write transaction must create the sidecar");
            validate_entry(&file, false).unwrap();
            validate_security(&file, &user, suffix.is_empty()).unwrap();
        }
        db.execute_batch("COMMIT").unwrap();
    }
}

#[test]
fn private_sqlite_accepts_home_with_inheritable_users_read() {
    let home = home();
    let home_handle = directory_acl_handle(home.path());
    add_inheritable_users_read(&home_handle);
    let before_acl = dacl(&home_handle);
    let db = open(home.path(), "state.db").unwrap();
    db.execute_batch("CREATE TABLE example(value); INSERT INTO example VALUES(1)").unwrap();
    validate_security(db._directory.directory_file(), &token_information(TokenUser).unwrap(), true).unwrap();
    assert_eq!(dacl(&home_handle), before_acl);
}

#[test]
fn private_sqlite_refuses_unprotected_directory_without_repair() {
    let home = home();
    let path = home.path().join(super::super::PRIVATE_DIRECTORY);
    std::fs::create_dir(&path).unwrap();
    let file = directory_acl_handle(&path);
    let user = token_information(TokenUser).unwrap();
    // The inherited ACL is otherwise trusted; only protection is missing.
    validate_security(&file, &user, false).unwrap();
    assert!(validate_security(&file, &user, true).is_err());
    let before_acl = dacl(&file);
    assert!(open(home.path(), "state.db").is_err());
    assert_eq!(dacl(&file), before_acl);
    assert!(validate_security(&file, &user, true).is_err());
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
}

#[test]
fn private_sqlite_refuses_secure_directory_junction() {
    let home = home();
    let outside = crate::fs_safe::private_test_home().unwrap();
    let path = home.path().join(super::super::PRIVATE_DIRECTORY);
    junction(outside.path(), &path);
    assert!(open(home.path(), "state.db").is_err());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    std::fs::remove_dir(&path).unwrap();
}

#[test]
fn private_sqlite_creates_private_database_and_reopens() {
    // Exercise the real inherited temp ACL, including elevated default owners.
    let home = crate::fs_safe::private_test_home().unwrap();
    let db = open(home.path(), "state.db").unwrap();
    validate_security(&db._file, &token_information(TokenUser).unwrap(), true).unwrap();
    db.execute_batch("CREATE TABLE example(value); INSERT INTO example VALUES(1)").unwrap();
    drop(db);
    let db = open(home.path(), "state.db").unwrap();
    assert_eq!(db.query_row("SELECT value FROM example", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn private_sqlite_reopen_preserves_live_connection_locks() {
    for wal in [false, true] {
        let home = home();
        let live = open(home.path(), "state.db").unwrap();
        live.execute_batch("CREATE TABLE example(value)").unwrap();
        if wal { live.execute_batch("PRAGMA journal_mode=WAL").unwrap(); }
        live.execute_batch("BEGIN IMMEDIATE; INSERT INTO example VALUES(1)").unwrap();
        let other = open(home.path(), "state.db").unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert_eq!(other.execute_batch("BEGIN IMMEDIATE").unwrap_err().sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy), "WAL={wal}");
        drop(other);
        let other = open(home.path(), "state.db").unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert_eq!(other.execute_batch("BEGIN IMMEDIATE").unwrap_err().sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy), "WAL={wal}");
        live.execute_batch("COMMIT").unwrap();
        other.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
    }
}

fn junction(target: &Path, link: &Path) {
    // cmd's mklink does not accept canonical verbatim paths.
    let target = local_home(target).unwrap();
    let link = local_home(link).unwrap();
    let output = std::process::Command::new("cmd").args(["/d", "/c", "mklink", "/J"])
        .arg(&link).arg(&target).output().unwrap();
    assert!(output.status.success(), "mklink /J failed: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn private_sqlite_refuses_ancestor_and_database_junctions() {
    let home = home();
    let outside = home.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let alias = home.path().join("alias");
    junction(&outside, &alias);
    assert!(open(&alias, "state.db").is_err());
    assert!(!outside.join("state.db").exists());
    std::fs::remove_dir(&alias).unwrap();
    drop(open(home.path(), "prepare.db").unwrap());
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let entry = super::super::database_path(home.path(), &format!("state.db{suffix}"));
        junction(&outside, &entry);
        assert!(open(home.path(), "state.db").is_err(), "{suffix}");
        std::fs::remove_dir(entry).unwrap();
    }
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn private_sqlite_refuses_hardlinked_database() {
    let home = home();
    drop(open(home.path(), "state.db").unwrap());
    let path = super::super::database_path(home.path(), "state.db");
    let before = std::fs::read(&path).unwrap();
    std::fs::hard_link(&path, home.path().join("alias")).unwrap();
    assert!(open(home.path(), "state.db").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn private_sqlite_refuses_extra_ace_without_repairing_it() {
    let home = home();
    drop(open(home.path(), "state.db").unwrap());
    let path = super::super::database_path(home.path(), "state.db");
    let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path).unwrap();
    let user = token_information(TokenUser).unwrap();
    let security = descriptor(&user, false).unwrap();
    let mut acl = null_mut();
    let mut present = 0;
    let mut defaulted = 0;
    assert_ne!(unsafe { GetSecurityDescriptorDacl(security.as_ptr(), &mut present, &mut acl, &mut defaulted) }, 0);
    // Add Everyone read while retaining the original private grants.
    let mut everyone = [0u32; 17];
    let mut size = std::mem::size_of_val(&everyone) as u32;
    assert_ne!(unsafe { CreateWellKnownSid(WinWorldSid, null_mut(), everyone.as_mut_ptr().cast(), &mut size) }, 0);
    let grant = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_GENERIC_READ, grfAccessMode: GRANT_ACCESS, grfInheritance: 0,
        Trustee: TRUSTEE_W { pMultipleTrustee: null_mut(), MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID, TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: everyone.as_mut_ptr().cast() },
    };
    let mut expanded = null_mut();
    check(unsafe { SetEntriesInAclW(1, &grant, acl, &mut expanded) }).unwrap();
    let _expanded = unsafe { LocalAllocation::from_raw(expanded.cast()) };
    check(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT,
        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), expanded, null_mut()) }).unwrap();
    let before_acl = dacl(&file);
    let before_bytes = std::fs::read(&path).unwrap();
    assert!(open(home.path(), "state.db").is_err());
    assert_eq!(dacl(&file), before_acl);
    assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
}

#[test]
fn private_sqlite_pins_database_and_ancestor_chain_until_close() {
    let root = home();
    let ancestor = root.path().join("ancestor");
    let home = ancestor.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let db = open(&home, "state.db").unwrap();
    assert!(std::fs::rename(super::super::database_path(&home, "state.db"), home.join("moved.db")).is_err());
    assert!(std::fs::rename(home.join(super::super::PRIVATE_DIRECTORY), home.join("moved-secure-db")).is_err());
    assert!(std::fs::rename(&home, ancestor.join("moved")).is_err());
    assert!(std::fs::rename(&ancestor, root.path().join("moved")).is_err());
    drop(db);
    std::fs::rename(super::super::database_path(&home, "state.db"), home.join("moved.db")).unwrap();
    std::fs::rename(&ancestor, root.path().join("moved")).unwrap();
}

#[test]
fn private_sqlite_refuses_invalid_home_and_names() {
    for path in ["relative", "C:relative", "\\\\server\\share\\home", "\\\\?\\UNC\\server\\share",
        "\\\\.\\C:\\home", "\\\\?\\GLOBALROOT\\Device\\HarddiskVolume1", "C:\\home\\..\\other", "C:\\home\\.\\other"] {
        assert!(open(Path::new(path), "state.db").is_err(), "{path}");
    }
    let home = home();
    for name in ["../state.db", "state.db:stream", "NUL", "state.db."] {
        assert!(open(home.path(), name).is_err(), "{name}");
    }
}

#[test]
fn private_sqlite_acl_policy_rejects_foreign_owner_and_unprotected_database() {
    let user = b"user".as_slice();
    let trusted = [(0, user), (0, SYSTEM_SID), (0, ADMINISTRATORS_SID)];
    assert!(acl_allowed(user, user, true, true, trusted));
    for owner in [b"foreign".as_slice(), SYSTEM_SID, ADMINISTRATORS_SID] {
        assert!(!acl_allowed(owner, user, true, true, trusted));
    }
    assert!(acl_allowed(ADMINISTRATORS_SID, user, true, false, trusted));
    assert!(!acl_allowed(b"foreign", user, true, false, trusted));
    assert!(!acl_allowed(user, user, false, true, trusted));
    assert!(!acl_allowed(user, user, true, true, [(0, b"foreign".as_slice())]));
}


fn plain_database(home: &Path) {
    let db = rusqlite::Connection::open(home.join("state.db")).unwrap();
    db.execute_batch("CREATE TABLE example(value); INSERT INTO example VALUES(1)").unwrap();
}

fn existing_refused(home: &Path) {
    for access in [super::super::Access::ReadOnly, super::super::Access::ReadWrite] {
        assert_eq!(super::super::open_existing(home, "state.db", access).err().as_deref(),
            Some("secure database open unavailable"));
    }
}

fn add_allow_ace(file: &File, sid_kind: WELL_KNOWN_SID_TYPE) {
    add_allow_ace_with_inheritance(file, sid_kind, 0);
}

fn add_allow_ace_with_inheritance(file: &File, sid_kind: WELL_KNOWN_SID_TYPE, inheritance: u32) {
    let mut acl = null_mut();
    let mut security = null_mut();
    check(unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), &mut acl, null_mut(), &mut security) }).unwrap();
    let _security = unsafe { LocalAllocation::from_raw(security) };
    let mut sid = [0u32; 17];
    let mut size = std::mem::size_of_val(&sid) as u32;
    assert_ne!(unsafe { CreateWellKnownSid(sid_kind, null_mut(), sid.as_mut_ptr().cast(), &mut size) }, 0);
    let grant = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_GENERIC_READ, grfAccessMode: GRANT_ACCESS, grfInheritance: inheritance,
        Trustee: TRUSTEE_W { pMultipleTrustee: null_mut(), MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID, TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: sid.as_mut_ptr().cast() },
    };
    let mut expanded = null_mut();
    check(unsafe { SetEntriesInAclW(1, &grant, acl, &mut expanded) }).unwrap();
    let _expanded = unsafe { LocalAllocation::from_raw(expanded.cast()) };
    check(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), expanded, null_mut()) }).unwrap();
}

fn ace_records(file: &File) -> Vec<Vec<u8>> {
    let mut acl = null_mut();
    let mut security = null_mut();
    check(unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), &mut acl, null_mut(), &mut security) }).unwrap();
    let _security = unsafe { LocalAllocation::from_raw(security) };
    assert!(!acl.is_null());
    (0..unsafe { (*acl).AceCount }).map(|index| {
        let mut raw = null_mut();
        assert_ne!(unsafe { GetAce(acl, u32::from(index), &mut raw) }, 0);
        let size = unsafe { (*raw.cast::<ACE_HEADER>()).AceSize } as usize;
        unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), size).to_vec() }
    }).collect()
}

fn has_everyone_allow(file: &File) -> bool {
    // Binary S-1-1-0; these fixtures use only ordinary allow/deny ACEs.
    const EVERYONE: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    ace_records(file).iter().any(|ace| {
        ace[std::mem::offset_of!(ACE_HEADER, AceType)] == 0
            && ace.get(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart)..) == Some(EVERYONE)
    })
}

#[test]
fn existing_sqlite_refuses_untrusted_directory_between_database_and_boundary() {
    use super::super::{Access, open_existing, check_home_boundary};
    let root = home();
    let ancestor = root.path().join("ancestor");
    let path = ancestor.join("home");
    std::fs::create_dir_all(&path).unwrap();
    plain_database(&path);
    let file = directory_acl_handle(&ancestor);
    let user = token_information(TokenUser).unwrap();
    assert!(!validate_security(&file, &user, false).unwrap().protected);
    assert!(!validate_security(&directory_acl_handle(&path), &user, false).unwrap().protected);
    assert_eq!(check_home_boundary(&path), Ok(()));
    for access in [Access::ReadOnly, Access::ReadWrite] {
        drop(open_existing(&path, "state.db", access).unwrap());
    }
    // Only the intermediate directory is untrusted; its non-inheritable ACE
    // leaves the database directory and database themselves trusted.
    add_allow_ace(&file, WinWorldSid);
    validate_security(&directory_acl_handle(&path), &user, false).unwrap();
    validate_security(&File::open(path.join("state.db")).unwrap(), &user, false).unwrap();
    let before = dacl(&file);
    existing_refused(&path);
    assert!(check_home_boundary(&path).is_err());
    assert_eq!(dacl(&file), before, "neither the opener nor diagnostic may repair ACLs");
}

#[test]
fn check_home_boundary_is_read_only_and_refuses_untrusted_home_grants() {
    use super::super::check_home_boundary;
    for sid in [WinWorldSid, WinAuthenticatedUserSid] {
        let home = home();
        let file = directory_acl_handle(home.path());
        let before = dacl(&file);
        assert_eq!(check_home_boundary(home.path()), Ok(()));
        assert_eq!(dacl(&file), before);
        add_allow_ace(&file, sid);
        let before = dacl(&file);
        assert!(check_home_boundary(home.path()).is_err());
        assert_eq!(dacl(&file), before);
    }
}

#[test]
fn existing_sqlite_nested_authority_validates_every_directory_through_boundary() {
    use super::super::{Access, open_existing};
    let home = home();
    let authority = home.path().join("migration-authority");
    std::fs::create_dir(&authority).unwrap();
    plain_database(&authority);
    std::fs::rename(authority.join("state.db"), authority.join("apply.db")).unwrap();
    let file = directory_acl_handle(&authority);
    let user = token_information(TokenUser).unwrap();
    assert!(!validate_security(&file, &user, false).unwrap().protected);
    for access in [Access::ReadOnly, Access::ReadWrite] {
        drop(open_existing(&authority, "apply.db", access).unwrap());
    }
}

#[test]
fn existing_sqlite_nested_authority_refuses_untrusted_unprotected_subdirectory() {
    use super::super::{Access, open_existing};
    for sid in [WinWorldSid, WinAuthenticatedUserSid] {
        let home = home();
        let authority = home.path().join("migration-authority");
        std::fs::create_dir(&authority).unwrap();
        plain_database(&authority);
        std::fs::rename(authority.join("state.db"), authority.join("apply.db")).unwrap();
        let file = directory_acl_handle(&authority);
        let user = token_information(TokenUser).unwrap();
        assert!(!validate_security(&file, &user, false).unwrap().protected);
        add_allow_ace(&file, sid);
        let before = dacl(&file);
        // Non-inheritable grant leaves the database itself trusted.
        let database = File::open(authority.join("apply.db")).unwrap();
        validate_security(&database, &user, false).unwrap();
        for access in [Access::ReadOnly, Access::ReadWrite] {
            assert!(open_existing(&authority, "apply.db", access).is_err());
        }
        assert_eq!(dacl(&file), before);
    }
}

#[test]
fn existing_sqlite_protected_home_blocks_late_ancestor_inheritance() {
    use super::super::{Access, open_existing};
    for wal in [false, true] {
        let home = home();
        let path = home.path();
        let parent = home._parent.path();
        plain_database(path);
        let db = open_existing(path, "state.db", Access::ReadWrite).unwrap();
        let home_acl = dacl(db._directory.directory_file());
        let database_acl = dacl(&db._file);
        // A sibling proves the ancestor's change actually propagates.
        let control = parent.join("inheritance-control");
        std::fs::create_dir(&control).unwrap();
        plain_database(&control);
        add_allow_ace_with_inheritance(&directory_acl_handle(parent), WinWorldSid,
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE);
        assert!(has_everyone_allow(&File::open(control.join("state.db")).unwrap()));
        assert_eq!(dacl(db._directory.directory_file()), home_acl);
        assert_eq!(dacl(&db._file), database_acl);
        assert!(!has_everyone_allow(db._directory.directory_file()));
        assert!(!has_everyone_allow(&db._file));
        // Exercise journals opened lazily after the ancestor ACL change.
        if wal { db.execute_batch("PRAGMA journal_mode=WAL").unwrap(); }
        db.execute_batch("BEGIN IMMEDIATE; INSERT INTO example VALUES(2)").unwrap();
        let user = token_information(TokenUser).unwrap();
        for suffix in if wal { vec!["-wal", "-shm"] } else { vec!["-journal"] } {
            let sidecar = db._directory.open_read_checked(&format!("state.db{suffix}"), true)
                .unwrap().expect("write transaction must create sidecar");
            assert!(!has_everyone_allow(&sidecar));
            validate_security(&sidecar, &user, false).unwrap();
        }
        db.execute_batch("COMMIT").unwrap();
        for access in [Access::ReadOnly, Access::ReadWrite] {
            let fresh = open_existing(path, "state.db", access).unwrap();
            assert_eq!(fresh.query_row("SELECT COUNT(*) FROM example", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        }
    }
}

#[test]
fn existing_sqlite_missing_database_and_directory_are_never_created() {
    let home = home();
    existing_refused(home.path());
    assert!(!home.path().join("state.db").exists());
    assert!(!home.path().join(super::super::PRIVATE_DIRECTORY).exists());
    let missing = home.path().join("missing");
    existing_refused(&missing);
    assert!(!missing.exists());
}

#[test]
fn existing_sqlite_accepts_plain_inherited_database_and_enforces_access() {
    use super::super::{Access, open_existing};
    let home = home();
    plain_database(home.path());
    let db = open_existing(home.path(), "state.db", Access::ReadOnly).unwrap();
    let user = token_information(TokenUser).unwrap();
    validate_security(&db._file, &user, false).unwrap();
    // The fixture really has an inherited, unprotected DACL.
    assert!(validate_security(&db._file, &user, true).is_err());
    assert_eq!(db.query_row("SELECT value FROM example", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(db.execute("INSERT INTO example VALUES(2)", []).unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::ReadOnly));
    drop(db);
    let mut db = open_existing(home.path(), "state.db", Access::ReadWrite).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute("INSERT INTO example VALUES(2)", []).unwrap();
    tx.commit().unwrap();
    assert_eq!(db.query_row("SELECT COUNT(*) FROM example", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    assert!(!home.path().join(super::super::PRIVATE_DIRECTORY).exists());
}

#[test]
fn existing_sqlite_pins_database_directory_and_ancestors_until_close() {
    use super::super::{Access, open_existing};
    for access in [Access::ReadOnly, Access::ReadWrite] {
        let root = home();
        let ancestor = root.path().join("ancestor");
        let home = ancestor.join("home");
        std::fs::create_dir_all(&home).unwrap();
        plain_database(&home);
        let path = home.join("state.db");
        let db = open_existing(&home, "state.db", access).unwrap();
        assert!(std::fs::remove_file(&path).is_err());
        assert!(std::fs::rename(&path, home.join("moved.db")).is_err());
        assert!(std::fs::rename(&home, ancestor.join("moved-home")).is_err());
        assert!(std::fs::rename(&ancestor, root.path().join("moved-ancestor")).is_err());
        drop(db);
        std::fs::rename(&path, home.join("moved.db")).unwrap();
        std::fs::remove_file(home.join("moved.db")).unwrap();
        std::fs::rename(&home, ancestor.join("moved-home")).unwrap();
        std::fs::rename(&ancestor, root.path().join("moved-ancestor")).unwrap();
    }
}

#[test]
fn existing_sqlite_refuses_hardlinked_database() {
    let home = home();
    plain_database(home.path());
    std::fs::hard_link(home.path().join("state.db"), home.path().join("alias.db")).unwrap();
    existing_refused(home.path());
}

#[test]
fn existing_sqlite_refuses_untrusted_database_and_sidecar_grants_without_repair() {
    for sid in [WinWorldSid, WinAuthenticatedUserSid] {
        for suffix in ["", "-wal", "-journal", "-shm"] {
            let home = home();
            plain_database(home.path());
            let path = home.path().join(format!("state.db{suffix}"));
            if !suffix.is_empty() { std::fs::write(&path, []).unwrap(); }
            let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path).unwrap();
            add_allow_ace(&file, sid);
            let before = dacl(&file);
            existing_refused(home.path());
            assert_eq!(dacl(&file), before);
        }
    }
}

#[test]
fn existing_sqlite_refuses_untrusted_directory_grants_without_repair() {
    for sid in [WinWorldSid, WinAuthenticatedUserSid] {
        let home = home();
        plain_database(home.path());
        let file = directory_acl_handle(home.path());
        // Non-inheritable grant: only the parent, not the database, is unsafe.
        add_allow_ace(&file, sid);
        let before = dacl(&file);
        existing_refused(home.path());
        assert_eq!(dacl(&file), before);
    }
}

#[test]
fn existing_sqlite_refuses_directory_database_and_junction_ancestor() {
    let home = home();
    std::fs::create_dir(home.path().join("state.db")).unwrap();
    existing_refused(home.path());
    let outside = home.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    plain_database(&outside);
    let alias = home.path().join("alias");
    junction(&outside, &alias);
    existing_refused(&alias);
    std::fs::remove_dir(&alias).unwrap();
}

#[test]
fn existing_sqlite_refuses_invalid_home_and_names() {
    use super::super::{Access, open_existing};
    for path in ["relative", "C:relative", "\\\\server\\share\\home", "\\\\?\\UNC\\server\\share",
        "\\\\.\\C:\\home", "\\\\?\\GLOBALROOT\\Device\\HarddiskVolume1", "C:\\home\\..\\other", "C:\\home\\.\\other"] {
        existing_refused(Path::new(path));
    }
    let home = home();
    for name in ["../state.db", "state.db:stream", "NUL", "state.db."] {
        for access in [Access::ReadOnly, Access::ReadWrite] {
            assert_eq!(open_existing(home.path(), name, access).err().as_deref(),
                Some("secure database open unavailable"));
        }
    }
}

#[test]
fn existing_sqlite_confirmation_store_retains_connection_guard() {
    use duduclaw_migration::confirmation::ConfirmationStore;
    let home = home();
    let path = home.path().join("state.db");
    drop(ConfirmationStore::from_connection(rusqlite::Connection::open(&path).unwrap()).unwrap());
    let db = super::super::open_existing(home.path(), "state.db", super::super::Access::ReadOnly).unwrap();
    let store = ConfirmationStore::from_read_only_connection(db).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(std::fs::rename(&path, home.path().join("moved.db")).is_err());
    assert!(std::fs::remove_file(&path).is_err());
    drop(store);
    std::fs::rename(&path, home.path().join("moved.db")).unwrap();
}

#[test]
fn approval_store_uses_shared_secure_path_and_keeps_pins() {
    let home = home();
    let path = duduclaw_core::private_sqlite::approvals_db_path(home.path());
    assert_eq!(path, super::super::database_path(home.path(), "approvals.db"));
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    assert_eq!(broker.home_dir().as_deref(), Some(home.path()));
    assert!(path.is_file());
    assert!(!home.path().join("approvals.db").exists());
    assert!(std::fs::rename(&path, home.path().join("moved.db")).is_err());
    assert!(std::fs::rename(path.parent().unwrap(), home.path().join("moved-private")).is_err());
    let ledger = super::super::open_existing(path.parent().unwrap(), "approvals.db",
        super::super::Access::ReadWrite).unwrap();
    assert!(ledger.query_row("SELECT count(*) FROM approvals", [], |row| row.get::<_, i64>(0)).is_ok());
    drop(ledger);
    drop(broker);
    std::fs::rename(&path, home.path().join("moved.db")).unwrap();
    let autopilot = crate::autopilot_store::AutopilotStore::open(home.path()).unwrap();
    let path = super::super::database_path(home.path(), "autopilot.db");
    assert!(path.is_file());
    assert!(!home.path().join("autopilot.db").exists());
    assert!(std::fs::remove_file(&path).is_err());
    drop(autopilot);
    std::fs::remove_file(&path).unwrap();
}

fn legacy_ledger(home: &Path, name: &str) {
    let db = rusqlite::Connection::open(home.join(name)).unwrap();
    db.execute_batch("PRAGMA journal_mode=PERSIST;
        CREATE TABLE approvals(id TEXT PRIMARY KEY, status TEXT);
        INSERT INTO approvals VALUES ('one', 'approved'), ('two', 'pending');
        CREATE TABLE standing_send_grants(id TEXT PRIMARY KEY, state TEXT, agent_id TEXT, suspend_reason TEXT);
        INSERT INTO standing_send_grants VALUES ('grant', 'active', 'alice', NULL);").unwrap();
    drop(db);
    // Present, empty sidecars exercise cleanup without requiring an active
    // legacy writer (which migration deliberately refuses).
    for suffix in ["-wal", "-shm"] { std::fs::write(home.join(format!("{name}{suffix}")), []).unwrap(); }
}

#[test]
fn legacy_private_ledgers_migrate_rows_sidecars_and_reopen_idempotently() {
    for name in ["approvals.db", "autopilot.db"] {
        let home = home();
        legacy_ledger(home.path(), name);
        let user = token_information(TokenUser).unwrap();
        let file = File::open(home.path().join(name)).unwrap();
        assert!(!validate_legacy_security(&file, &user).unwrap().protected);
        drop(file);
        let (db, path) = crate::approval::open_private_sqlite(home.path(), name, "test").unwrap();
        assert_eq!(path, super::super::database_path(home.path(), name));
        assert_eq!(db.query_row("SELECT count(*) FROM approvals", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        assert_eq!(db.query_row("SELECT state FROM standing_send_grants", [], |r| r.get::<_, String>(0)).unwrap(), "active");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            assert!(!home.path().join(format!("{name}{suffix}")).exists());
        }
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let (db, _) = crate::approval::open_private_sqlite(home.path(), name, "test").unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM approvals", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        drop(db);
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

fn add_everyone_write(file: &File) {
    let mut acl = null_mut();
    let mut security = null_mut();
    check(unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), &mut acl, null_mut(), &mut security) }).unwrap();
    let _security = unsafe { LocalAllocation::from_raw(security) };
    let mut sid = [0u32; 17];
    let mut size = std::mem::size_of_val(&sid) as u32;
    assert_ne!(unsafe { CreateWellKnownSid(WinWorldSid, null_mut(), sid.as_mut_ptr().cast(), &mut size) }, 0);
    let grant = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_GENERIC_WRITE, grfAccessMode: GRANT_ACCESS, grfInheritance: 0,
        Trustee: TRUSTEE_W { pMultipleTrustee: null_mut(), MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID, TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: sid.as_mut_ptr().cast() },
    };
    let mut expanded = null_mut();
    check(unsafe { SetEntriesInAclW(1, &grant, acl, &mut expanded) }).unwrap();
    let _expanded = unsafe { LocalAllocation::from_raw(expanded.cast()) };
    check(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), expanded, null_mut()) }).unwrap();
}

#[test]
fn legacy_migration_refuses_hardlinks_reparse_points_and_foreign_writers() {
    for name in ["approvals.db", "autopilot.db"] {
        for attack in ["hardlink", "reparse", "write-ace"] {
            let home = home();
            let path = home.path().join(name);
            if attack == "reparse" {
                let target = home.path().join("outside");
                std::fs::create_dir(&target).unwrap();
                std::fs::write(target.join("untouched"), b"original").unwrap();
                junction(&target, &path);
            } else {
                legacy_ledger(home.path(), name);
                if attack == "hardlink" { std::fs::hard_link(&path, home.path().join("alias")).unwrap(); }
                else {
                    let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path).unwrap();
                    add_everyone_write(&file);
                }
            }
            let before = if attack == "reparse" { None } else { Some(std::fs::read(&path).unwrap()) };
            let error = crate::approval::open_private_sqlite(home.path(), name, "test").unwrap_err();
            assert!(error.contains("unsafe permissions") && error.contains("administrator"), "{error}");
            assert!(!super::super::database_path(home.path(), name).exists());
            if let Some(before) = before { assert_eq!(std::fs::read(&path).unwrap(), before); }
            else {
                assert_eq!(std::fs::read(path.join("untouched")).unwrap(), b"original");
                std::fs::remove_dir(&path).unwrap();
            }
        }
    }
}

#[test]
fn corrupt_legacy_migration_keeps_source_and_removes_staging() {
    let home = home();
    let legacy = home.path().join("approvals.db");
    std::fs::write(&legacy, b"not a SQLite database").unwrap();
    assert!(crate::approval::open_private_sqlite(home.path(), "approvals.db", "approval").is_err());
    assert_eq!(std::fs::read(&legacy).unwrap(), b"not a SQLite database");
    for name in ["approvals.db", "approvals.db.migrating"] {
        assert!(!super::super::database_path(home.path(), name).exists());
    }
}

#[test]
fn failed_legacy_cleanup_keeps_originals_and_removes_verified_destination() {
    let home = home();
    legacy_ledger(home.path(), "approvals.db");
    let originals: Vec<_> = ["", "-wal", "-shm", "-journal"].into_iter().map(|suffix| {
        let path = home.path().join(format!("approvals.db{suffix}"));
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    }).collect();
    let held = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ)
        .open(home.path().join("approvals.db")).unwrap();
    assert!(crate::approval::open_private_sqlite(home.path(), "approvals.db", "approval").is_err());
    for (path, bytes) in originals { assert_eq!(std::fs::read(path).unwrap(), bytes); }
    for name in ["approvals.db", "approvals.db.migrating"] {
        assert!(!super::super::database_path(home.path(), name).exists());
    }
    drop(held);
    drop(crate::approval::open_private_sqlite(home.path(), "approvals.db", "approval").unwrap());
}

#[test]
fn core_fence_only_skips_absence_and_refuses_tampered_ledger() {
    let home = home();
    assert!(duduclaw_core::private_sqlite::windows::open_approvals(home.path()).unwrap().is_none());
    assert!(!super::super::private_exists(home.path(), "approvals.db").unwrap());
    duduclaw_core::employee_incarnation::deleted(home.path(), "alice").unwrap();
    legacy_ledger(home.path(), "approvals.db");
    assert!(super::super::private_exists(home.path(), "approvals.db").is_err());
    assert!(duduclaw_core::private_sqlite::windows::open_approvals(home.path()).is_err());
    assert!(duduclaw_core::employee_incarnation::deleted(home.path(), "alice").is_err());
    drop(crate::approval::open_private_sqlite(home.path(), "approvals.db", "approval").unwrap());
    let path = duduclaw_core::private_sqlite::approvals_db_path(home.path());
    let conn = duduclaw_core::private_sqlite::windows::open_approvals(home.path()).unwrap().unwrap();
    assert!(std::fs::rename(&path, home.path().join("moved.db")).is_err());
    assert!(std::fs::rename(path.parent().unwrap(), home.path().join("moved-secure-db")).is_err());
    drop(conn);
    duduclaw_core::employee_incarnation::deleted(home.path(), "alice").unwrap();
    let conn = duduclaw_core::private_sqlite::windows::open_approvals(home.path()).unwrap().unwrap();
    assert_eq!(conn.query_row("SELECT state FROM standing_send_grants", [], |r| r.get::<_, String>(0)).unwrap(), "suspended");
    drop(conn);
    std::fs::hard_link(&path, home.path().join("alias")).unwrap();
    assert!(super::super::private_exists(home.path(), "approvals.db").is_err());
    assert!(duduclaw_core::private_sqlite::windows::open_approvals(home.path()).is_err());
    assert!(duduclaw_core::employee_incarnation::deleted(home.path(), "alice").is_err());
    std::fs::remove_file(home.path().join("alias")).unwrap();
    let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path).unwrap();
    add_everyone_write(&file);
    assert!(duduclaw_core::private_sqlite::windows::open_approvals(home.path()).is_err());
    assert!(duduclaw_core::employee_incarnation::deleted(home.path(), "alice").is_err());
}

#[test]
fn migration_child_process() {
    let Some(home) = std::env::var_os("DUDUCLAW_TEST_MIGRATION_HOME") else { return; };
    let (db, _) = crate::approval::open_private_sqlite(Path::new(&home), "approvals.db", "approval").unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM approvals", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

#[test]
fn migration_serializes_gateway_and_mcp_processes() {
    let home = home();
    legacy_ledger(home.path(), "approvals.db");
    let spawn = || std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fs_safe::sqlite::windows::tests::migration_child_process", "--nocapture"])
        .env("DUDUCLAW_TEST_MIGRATION_HOME", home.path()).spawn().unwrap();
    let mut gateway = spawn();
    let mut mcp = spawn();
    assert!(gateway.wait().unwrap().success());
    assert!(mcp.wait().unwrap().success());
    assert!(!home.path().join("approvals.db").exists());
    let db = open(home.path(), "approvals.db").unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM approvals", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

#[test]
fn legacy_read_grants_are_allowed_but_do_not_reach_the_new_database() {
    let home = home();
    legacy_ledger(home.path(), "approvals.db");
    let path = home.path().join("approvals.db");
    let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path).unwrap();
    add_allow_ace(&file, WinWorldSid);
    drop(file);
    let (db, path) = crate::approval::open_private_sqlite(home.path(), "approvals.db", "approval").unwrap();
    let file = File::open(path).unwrap();
    assert!(!has_everyone_allow(&file));
    assert_eq!(db.query_row("SELECT count(*) FROM approvals", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}
