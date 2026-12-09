use super::*;

#[test]
fn windows_cwd_policy_uses_volume_and_file_id_not_spelling() {
    let owner = (7, 11, 13);
    // A differently spelled directory with the same volume/file ID is allowed.
    assert!(windows_owner_matches((7, 11, 13), owner));
    for other in [(8, 11, 13), (7, 12, 13), (7, 11, 14)] {
        // Outside home, another employee and a child directory all have a
        // different identity. Even a matching file ID on another volume fails.
        assert!(!windows_owner_matches(other, owner));
    }
}

#[cfg(unix)]
#[test]
fn symlink_swap_after_admission_keeps_spawn_in_opened_directory() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let approved = home.join("agents/alice/work");
    let moved = home.join("agents/alice/held");
    let bob = home.join("agents/bob");
    std::fs::create_dir_all(&approved).unwrap();
    std::fs::create_dir_all(&bob).unwrap();
    let before = std::fs::metadata(&approved).unwrap();
    let definition = serde_json::json!({"command":"/bin/sh", "cwd":approved});
    let cwd = super::super::fingerprint::spawn_cwd(&home, "alice", &definition).unwrap().unwrap();
    let script = root.path().join("fake-server.sh");
    std::fs::write(&script, "#!/bin/sh\npwd -P\n").unwrap();
    let mut command = Command::new("/bin/sh");
    command.arg(&script);
    cwd.apply(&mut command).unwrap();
    assert!(command.get_current_dir().is_none());
    // The command itself owns the Unix pin even if the admission object drops.
    drop(cwd);
    std::fs::rename(&approved, &moved).unwrap();
    symlink(&bob, &approved).unwrap();
    let output = command.output().unwrap();
    assert!(output.status.success());
    let reported = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    let after = std::fs::metadata(&reported).unwrap();
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    assert_eq!(reported, moved.canonicalize().unwrap());
    assert!(super::super::fingerprint::spawn_cwd(&home, "alice", &definition).is_err());
}

#[cfg(unix)]
#[test]
fn cwd_open_refuses_symlinks_in_every_untrusted_component() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let owner = home.join("agents/alice");
    std::fs::create_dir_all(owner.join("work")).unwrap();
    symlink(&home, root.path().join("alias")).unwrap();
    symlink(owner.join("work"), owner.join("linked")).unwrap();
    for path in [root.path().join("alias/agents/alice/work"), owner.join("linked")] {
        assert!(AuthorizedCwd::open(&home, "alice", &path).is_err());
    }
    let cwd = AuthorizedCwd::open(&home, "alice", &owner.join("work/..")).unwrap();
    assert_eq!(cwd.fingerprint_path(), owner.canonicalize().unwrap());
    std::fs::rename(&owner, home.join("agents/held")).unwrap();
    symlink(home.join("agents/held"), &owner).unwrap();
    assert!(AuthorizedCwd::open(&home, "alice", &owner).is_err());
}

#[cfg(windows)]
#[test]
fn windows_cwd_pins_owner_until_spawn_and_refuses_other_directories() {
    let root = tempfile::tempdir().unwrap();
    let owner = root.path().join("agents/alice");
    let bob = root.path().join("agents/bob");
    std::fs::create_dir_all(owner.join("work")).unwrap();
    std::fs::create_dir_all(&bob).unwrap();
    for path in [root.path().to_path_buf(), bob, owner.join("work")] {
        assert!(AuthorizedCwd::open(root.path(), "alice", &path).is_err());
    }
    let cwd = AuthorizedCwd::open(root.path(), "alice", &owner).unwrap();
    let moved = root.path().join("agents/moved");
    assert!(std::fs::rename(&owner, &moved).is_err());
    assert_eq!(cwd.fingerprint_path(), owner.canonicalize().unwrap());
    drop(cwd);
    std::fs::rename(owner, moved).unwrap();
}
