use super::*;

fn secrets(token: &str) -> MemberSecrets {
    MemberSecrets {
        access_token: Zeroizing::new(token.into()),
        refresh_token: Some(Zeroizing::new(format!("refresh-{token}"))),
        scope: Some(Zeroizing::new("read write".into())),
    }
}

fn save(home: &Path, user: &str, server: &str, token: &str) {
    upsert(home, MemberServerRecord::new(user, server, Some(2_000_000_000)), &secrets(token)).unwrap();
}

#[test]
fn member_store_encrypts_tokens_or_refuses_write() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    save(home, "alice", "service", "access-marker");
    let raw = std::fs::read_to_string(store_path(home)).unwrap();
    assert!(!raw.contains("access-marker"));
    assert!(!raw.contains("refresh-access-marker"));
    let (_, tokens) = load_connected(home, "alice", "service").unwrap();
    assert_eq!(tokens.access_token.as_str(), "access-marker");
    assert_eq!(tokens.refresh_token.as_ref().unwrap().as_str(), "refresh-access-marker");
    assert!(!format!("{tokens:?}").contains("access-marker"));

    let broken = tempfile::tempdir().unwrap();
    std::fs::write(broken.path().join(".keyfile"), b"invalid-key").unwrap();
    assert!(upsert(broken.path(), MemberServerRecord::new("alice", "service", None), &secrets("never-written")).is_err());
    assert!(!store_path(broken.path()).exists());
    assert_eq!(std::fs::read(broken.path().join(".keyfile")).unwrap(), b"invalid-key");
}

#[test]
fn member_store_key_is_user_and_server() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (user, server, token) in [("alice", "one", "alice-one"), ("bob", "one", "bob-one"), ("alice", "two", "alice-two")] {
        save(home, user, server, token);
        assert_eq!(load_connected(home, user, server).unwrap().1.access_token.as_str(), token);
    }
    assert_eq!(load_all(home).unwrap().len(), 3);
    assert!(load_connected(home, "bob", "two").is_err());
    let source = get(home, "alice", "one").unwrap().unwrap();
    let mut moved = source.clone();
    moved.user_id = "bob".into();
    assert!(open(home, &moved).is_err());
    moved = source.clone();
    moved.server = "two".into();
    assert!(open(home, &moved).is_err());
    moved = source.clone();
    moved.status = ConnStatus::NeedsReauth;
    assert!(open(home, &moved).is_err());
    moved = source;
    moved.access_expires_at = None;
    assert!(open(home, &moved).is_err());
}

#[test]
fn member_store_files_are_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    save(dir.path(), "alice", "service", "t");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [store_path(dir.path()), dir.path().join(".keyfile")] {
            assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(std::fs::metadata(dir.path().join("remote_mcp")).unwrap().permissions().mode() & 0o777, 0o700);
    }
}

#[test]
fn member_store_missing_or_changed_key_fails_closed_without_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert!(load_connected(home, "alice", "one").is_err());
    assert!(!home.join(".keyfile").exists());
    save(home, "alice", "one", "t");
    let original = std::fs::read(store_path(home)).unwrap();
    std::fs::remove_file(home.join(".keyfile")).unwrap();
    assert!(load_connected(home, "alice", "one").is_err());
    assert!(upsert(home, MemberServerRecord::new("bob", "two", None), &secrets("u")).is_err());
    assert!(!home.join(".keyfile").exists());
    assert_eq!(std::fs::read(store_path(home)).unwrap(), original);
    std::fs::write(home.join(".keyfile"), [7; 32]).unwrap();
    assert!(load_connected(home, "alice", "one").is_err());
}

#[test]
fn member_store_rejects_corruption_unknown_versions_duplicates_and_plaintext() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    save(home, "alice", "one", "t");
    let original: serde_json::Value = serde_json::from_slice(&std::fs::read(store_path(home)).unwrap()).unwrap();
    let mut unknown = original.clone();
    unknown["version"] = 42.into();
    let mut duplicate = original.clone();
    duplicate["servers"].as_array_mut().unwrap().push(original["servers"][0].clone());
    for raw in ["{".into(), "{}".into(), unknown.to_string(), duplicate.to_string()] {
        std::fs::write(store_path(home), &raw).unwrap();
        assert!(load_all(home).is_err());
        assert!(upsert(home, MemberServerRecord::new("bob", "two", None), &secrets("u")).is_err());
        assert_eq!(std::fs::read_to_string(store_path(home)).unwrap(), raw);
    }
    std::fs::write(store_path(home), original.to_string()).unwrap();
    let mut record = get(home, "alice", "one").unwrap().unwrap();
    record.secret_enc = "plain-access-token".into();
    assert!(open(home, &record).is_err());
    // A valid legacy ciphertext is also rejected: it has no member AAD.
    record.secret_enc = crate::config_crypto::encrypt_value("{}", home).unwrap();
    assert!(open(home, &record).is_err());
}

#[test]
fn member_store_removal_preserves_others_and_update_cannot_resurrect() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    save(home, "alice", "one", "alice-one");
    save(home, "bob", "one", "bob-one");
    save(home, "alice", "two", "alice-two");
    assert!(update(home, "alice", "one", |record, tokens| {
        record.status = ConnStatus::NeedsReauth;
        tokens.access_token = Zeroizing::new("rotated".into());
        Ok(true)
    }).unwrap());
    assert!(load_connected(home, "alice", "one").is_err());
    assert_eq!(open(home, &get(home, "alice", "one").unwrap().unwrap()).unwrap().access_token.as_str(), "rotated");
    assert!(super::super::connect::disconnect_member(home, "alice", "one").unwrap());
    assert!(!update(home, "alice", "one", |_, _| panic!("removed row must not be refreshed")).unwrap());
    assert!(load_connected(home, "bob", "one").is_ok());
    // Local revocation must work even after loss of the key.
    std::fs::remove_file(home.join(".keyfile")).unwrap();
    assert_eq!(super::super::connect::disconnect_members_for_server(home, "one").unwrap(), 1);
    assert_eq!(load_all(home).unwrap().len(), 1);
    assert!(get(home, "alice", "two").unwrap().is_some());
    assert!(!std::fs::read_to_string(store_path(home)).unwrap().contains("bob"));
}

#[test]
fn member_store_update_identity_changes_are_rejected_atomically() {
    let dir = tempfile::tempdir().unwrap();
    save(dir.path(), "alice", "one", "t");
    let before = std::fs::read(store_path(dir.path())).unwrap();
    assert!(update(dir.path(), "alice", "one", |record, _| {
        record.user_id = "bob".into();
        Ok(true)
    }).is_err());
    assert_eq!(std::fs::read(store_path(dir.path())).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn member_store_rejects_symlinks_and_non_regular_paths() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::create_dir(home.join("remote_mcp")).unwrap();
    symlink(home.join("missing"), store_path(home)).unwrap();
    assert!(load_all(home).is_err());
    assert!(upsert(home, MemberServerRecord::new("alice", "one", None), &secrets("t")).is_err());
    std::fs::remove_file(store_path(home)).unwrap();
    std::fs::create_dir(store_path(home)).unwrap();
    assert!(load_all(home).is_err());
}

#[test]
fn member_store_invalid_ids_are_rejected() {
    for (user, server) in [("", "one"), ("../alice", "one"), ("system", "one"), ("alice", "../one"), ("alice", "duduclaw")] {
        assert!(validate_ids(user, server).is_err());
    }
}

#[test]
fn member_store_concurrent_writes_preserve_every_member() {
    let dir = tempfile::tempdir().unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let workers: Vec<_> = (0..4).map(|index| {
        let home = dir.path().to_path_buf();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            save(&home, &format!("member-{index}"), "one", &format!("token-{index}"));
        })
    }).collect();
    for worker in workers { worker.join().unwrap(); }
    assert_eq!(load_all(dir.path()).unwrap().len(), 4);
    for index in 0..4 {
        assert_eq!(load_connected(dir.path(), &format!("member-{index}"), "one").unwrap().1.access_token.as_str(), format!("token-{index}"));
    }
}
