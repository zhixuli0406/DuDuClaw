use super::*;

#[test]
fn shared_dispatches_overlap_but_exclude_ask() {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::create_dir_all(home.path().join("agents/worker")).unwrap();
    let first = acquire(home.path(), "worker", "turn", false).unwrap();
    let second = acquire(home.path(), "worker", "turn", false).unwrap();
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    let writer = dir.open_read_checked("dispatch.lock", true).unwrap().unwrap();
    assert!(FileExt::try_lock_exclusive(&writer).is_err());
    // A different turn must never wait for this question.
    let _other = acquire(home.path(), "worker", "other-turn", true).unwrap();
    drop(first);
    assert!(FileExt::try_lock_exclusive(&writer).is_err());
    drop(second);
    FileExt::try_lock_exclusive(&writer).unwrap();
}

#[test]
fn dispatch_barrier_child() {
    let Some(home) = std::env::var_os("DUDUCLAW_OWNER_ASK_BARRIER_TEST_HOME") else { return; };
    let home = std::path::PathBuf::from(home);
    let dir = directory(&home, "worker", "turn", false).unwrap().unwrap();
    let contender = dir.open_read_checked("dispatch.lock", true).unwrap().unwrap();
    assert!(FileExt::try_lock_shared(&contender).is_err());
    drop(contender);
    assert!(acquire(&home, "worker", "turn", false).is_err());
    assert!(attempted(&home, "worker", "turn").unwrap());
}

#[test]
fn dispatch_barrier_and_attempt_survive_client_process_boundary() {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::create_dir_all(home.path().join("agents/worker")).unwrap();
    let lease = acquire(home.path(), "worker", "turn", true).unwrap();
    let mut child = Child(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "owner_ask::dispatch_barrier::tests::dispatch_barrier_child"])
        .env("DUDUCLAW_OWNER_ASK_BARRIER_TEST_HOME", home.path()).spawn().unwrap());
    // The new process sees the reservation even before submission.
    child.success();
    assert!(!lease.attempted().unwrap());
    assert!(mark_attempt(home.path(), "worker", "turn").unwrap());
    assert!(lease.attempted().unwrap());
    drop(lease);
    assert!(!attempted(home.path(), "worker", "other-turn").unwrap());
}

#[cfg(unix)]
#[test]
fn host_owned_private_namespace_rejects_symlinks() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let home = crate::fs_safe::private_test_home().unwrap();
    let lease = acquire(home.path(), "worker", "turn", false).unwrap();
    assert!(!home.path().join("agents").exists());
    let path = home.path().join("run/owner-ask/worker")
        .join(hex::encode(Sha256::digest(b"turn")));
    for dir in [home.path().join("run/owner-ask"), path.parent().unwrap().into(), path.clone()] {
        assert_eq!(std::fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
    }
    drop(lease);
    std::fs::remove_file(path.join("dispatch.lock")).unwrap();
    symlink(home.path().join("untouched"), path.join("dispatch.lock")).unwrap();
    assert!(acquire(home.path(), "worker", "turn", true).is_err());
    assert!(!home.path().join("untouched").exists());
    assert!(attempted(home.path(), "worker", "turn").unwrap_or(true));
}

#[cfg(unix)]
#[test]
fn replaced_lock_before_ask_open_is_refused() {
    for name in ["dispatch.lock", "intent.lock"] {
        let home = crate::fs_safe::private_test_home().unwrap();
        let _holder = acquire(home.path(), "worker", "turn", false).unwrap();
        let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
        // The old holder still exists. The new path must not create a second
        // successful exclusive domain, even when ask opens AFTER replacement.
        dir.remove_file(name).unwrap();
        dir.create_file_new(name, b"").unwrap();
        assert!(acquire_for(home.path(), "worker", "turn", true, Duration::from_millis(100)).is_err());
        assert!(state(&dir).unwrap().paused);
        assert!(attempted(home.path(), "worker", "turn").unwrap_or(true));
    }
}

#[cfg(unix)]
#[test]
fn replaced_lock_between_open_and_lock_is_refused() {
    let home = crate::fs_safe::private_test_home().unwrap();
    drop(acquire(home.path(), "worker", "turn", false).unwrap());
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    let result = acquire_with(home.path(), "worker", "turn", true, WAIT, || {
        dir.remove_file("dispatch.lock").unwrap();
        dir.create_file_new("dispatch.lock", b"").unwrap();
    }, || {});
    assert!(result.is_err());
    assert!(state(&dir).unwrap().paused);
}

#[test]
fn marker_removal_or_recreation_cannot_unpause_other_clients() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let holder = acquire(home.path(), "worker", "turn", true).unwrap();
    assert!(mark_attempt(home.path(), "worker", "turn").unwrap());
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    for recreate in [false, true] {
        dir.remove_file("attempted").unwrap();
        if recreate { dir.create_file_new("attempted", b"").unwrap(); }
        assert!(attempted(home.path(), "worker", "turn").unwrap());
        let mut child = Child::spawn(home.path(), "paused", "marker");
        child.success();
        assert!(!mark_attempt(home.path(), "worker", "turn").unwrap());
    }
    drop(holder);
}

#[test]
fn writer_timeout_durably_pauses_without_exclusive_lease() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let holder = acquire(home.path(), "worker", "turn", false).unwrap();
    let error = acquire_for(home.path(), "worker", "turn", true, Duration::from_millis(30)).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(attempted(home.path(), "worker", "turn").unwrap());
    let mut child = Child::spawn(home.path(), "paused", "timeout");
    child.success();
    drop(holder);
    assert!(acquire(home.path(), "worker", "turn", false).is_err());
    assert!(attempted(home.path(), "worker", "turn").unwrap());
}

// Kill on panic too: a failed assertion must not leave reader processes behind.
struct Child(std::process::Child);
impl Child {
    fn spawn(home: &Path, role: &str, id: &str) -> Self {
        Self(std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "owner_ask::dispatch_barrier::tests::reader_stream_child"])
            .env("DUDUCLAW_DISPATCH_STREAM_HOME", home)
            .env("DUDUCLAW_DISPATCH_STREAM_ROLE", role)
            .env("DUDUCLAW_DISPATCH_STREAM_ID", id).spawn().unwrap())
    }
    fn success(&mut self) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() { assert!(status.success()); return; }
            assert!(Instant::now() < until, "barrier child timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Child { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
fn await_file(path: &Path) {
    let until = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(Instant::now() < until, "child did not reach {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn reader_stream_child() {
    let Some(home) = std::env::var_os("DUDUCLAW_DISPATCH_STREAM_HOME") else { return; };
    let home = std::path::PathBuf::from(home);
    let id = std::env::var("DUDUCLAW_DISPATCH_STREAM_ID").unwrap();
    match std::env::var("DUDUCLAW_DISPATCH_STREAM_ROLE").unwrap().as_str() {
        "paused" => {
            assert!(attempted(&home, "worker", "turn").unwrap());
            for exclusive in [false, true] {
                assert_eq!(acquire_for(&home, "worker", "turn", exclusive, Duration::from_millis(30))
                    .err().unwrap().kind(), io::ErrorKind::PermissionDenied);
            }
        }
        "admission-writer" => {
            assert_eq!(acquire_for(&home, "worker", "turn", true, Duration::from_millis(30))
                .err().unwrap().kind(), io::ErrorKind::TimedOut);
        }
        "writer" => {
            let _lease = acquire_with(&home, "worker", "turn", true, Duration::from_secs(5), || {}, || {
                std::fs::write(home.join("writer-intent"), b"ready").unwrap();
            }).unwrap();
            assert!(mark_attempt(&home, "worker", "turn").unwrap());
            std::fs::write(home.join("writer-done"), b"paused").unwrap();
        }
        "reader" => {
            let until = Instant::now() + Duration::from_secs(8);
            loop {
                assert!(Instant::now() < until, "reader never observed writer pause");
                let _lease = match acquire_for(&home, "worker", "turn", false, Duration::from_secs(5)) {
                    Ok(lease) => lease,
                    Err(error) => {
                        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                        assert!(attempted(&home, "worker", "turn").unwrap());
                        return;
                    }
                };
                if attempted(&home, "worker", "turn").unwrap() { return; }
                std::fs::write(home.join(format!("reader-{id}")), b"ready").unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        role => panic!("unknown child role: {role}"),
    }
}

#[test]
fn multiprocess_reader_stream_cannot_starve_writer() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let holder = acquire(home.path(), "worker", "turn", false).unwrap();
    let mut readers: Vec<_> = (0..4).map(|id| Child::spawn(home.path(), "reader", &id.to_string())).collect();
    for id in 0..4 { await_file(&home.path().join(format!("reader-{id}"))); }
    let mut writer = Child::spawn(home.path(), "writer", "writer");
    await_file(&home.path().join("writer-intent"));
    // Keep an old reader active to make writer-intent observable. A later
    // reader must observe the sticky fence instead of passing that writer.
    assert_eq!(acquire_for(home.path(), "worker", "turn", false, Duration::from_millis(50))
        .err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    assert!(!home.path().join("writer-done").exists());
    drop(holder);
    writer.success();
    for reader in &mut readers { reader.success(); }
    assert!(home.path().join("writer-done").exists());
}

static SWEEP_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn cleanup_requires_last_guard_grace_and_no_holders_or_waiters() {
    let _serial = SWEEP_TEST.lock().unwrap();
    let home = crate::fs_safe::private_test_home().unwrap();
    let agent = format!("cleanup-{}", uuid::Uuid::new_v4().simple());
    let first = crate::turn_context::register(&agent, "turn", "webchat:test").unwrap();
    let last = crate::turn_context::register(&agent, "turn", "webchat:test").unwrap();
    let holder = acquire(home.path(), &agent, "turn", false).unwrap();
    let future = SystemTime::now() + GRACE + Duration::from_secs(5);
    drop(first);
    sweep(home.path(), future).unwrap();
    let dir = directory(home.path(), &agent, "turn", false).unwrap().unwrap();
    assert!(dir.entry("finished").unwrap().is_none());
    drop(last);
    sweep(home.path(), future).unwrap();
    assert!(dir.entry("finished").unwrap().is_some());
    assert!(dir.entry("dispatch.lock").unwrap().is_some(), "live holder must not be unlinked");
    drop(holder);
    sweep(home.path(), SystemTime::now()).unwrap();
    assert!(dir.entry("dispatch.lock").unwrap().is_some(), "grace must pass");
    // Simulate a non-protocol waiter/holder: per-turn try-exclusive is still
    // required even with exclusive namespace admission.
    let waiting = open(&dir, "dispatch.lock").unwrap();
    FileExt::lock_shared(&waiting).unwrap();
    sweep(home.path(), future).unwrap();
    assert!(dir.entry("dispatch.lock").unwrap().is_some());
    drop(waiting);
    drop(dir); // Windows directory pins must close before removal.
    sweep(home.path(), future).unwrap();
    assert!(directory(home.path(), &agent, "turn", false).unwrap().is_none());
}

#[test]
fn cleanup_keeps_turns_without_positive_completion_evidence() {
    let _serial = SWEEP_TEST.lock().unwrap();
    let home = crate::fs_safe::private_test_home().unwrap();
    drop(acquire(home.path(), "worker", "orphan", false).unwrap());
    sweep(home.path(), SystemTime::now() + GRACE + GRACE).unwrap();
    assert!(directory(home.path(), "worker", "orphan", false).unwrap().is_some());
}

#[test]
fn admission_timeout_pauses_a_fresh_process_before_and_after_unlock() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let root = namespace(home.path(), true).unwrap().unwrap();
    let admission = root_lock(&root, "admission.lock", true).unwrap();
    let mut writer = Child::spawn(home.path(), "admission-writer", "timeout");
    writer.success();
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    assert!(dir.entry("state").unwrap().is_none(), "writer never reached catalog initialization");
    let mut blocked = Child::spawn(home.path(), "paused", "admission-held");
    blocked.success();
    drop(admission);
    let mut later = Child::spawn(home.path(), "paused", "admission-released");
    later.success();
    assert!(acquire(home.path(), "worker", "other-turn", false).is_ok());
}

#[test]
fn missing_pause_state_cannot_unpause_a_turn() {
    let home = crate::fs_safe::private_test_home().unwrap();
    drop(acquire(home.path(), "worker", "turn", true).unwrap());
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    dir.remove_file("pause").unwrap();
    assert!(attempted(home.path(), "worker", "turn").unwrap_or(true));
    assert!(acquire(home.path(), "worker", "turn", false).is_err());
}

#[cfg(unix)]
#[test]
fn replaced_pause_lock_cannot_unpause_a_turn() {
    let home = crate::fs_safe::private_test_home().unwrap();
    drop(acquire(home.path(), "worker", "turn", true).unwrap());
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    let _original = open(&dir, "pause.lock").unwrap();
    dir.remove_file("pause.lock").unwrap();
    dir.create_file_new("pause.lock", b"").unwrap();
    assert!(attempted(home.path(), "worker", "turn").unwrap_or(true));
    assert!(acquire(home.path(), "worker", "turn", false).is_err());
}

#[test]
fn reader_rechecks_pause_after_waiting_for_dispatch() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let result = acquire_with(home.path(), "worker", "turn", false, WAIT, || {}, || {
        // This reader has passed admission and holds intent. The writer can
        // still publish its pause independently, then times out on intent.
        assert_eq!(acquire_for(home.path(), "worker", "turn", true, Duration::from_millis(30))
            .err().unwrap().kind(), io::ErrorKind::TimedOut);
    });
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn cleanup_scan_never_holds_global_admission() {
    let _serial = SWEEP_TEST.lock().unwrap();
    let home = crate::fs_safe::private_test_home().unwrap();
    drop(acquire(home.path(), "worker", "turn", false).unwrap());
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    dir.write_file_atomic("finished", "1").unwrap();
    drop(dir);
    let root = namespace(home.path(), false).unwrap().unwrap();
    let mut scans = 0;
    sweep_with(home.path(), SystemTime::now(), || {
        let admission = open(&root, "admission.lock").unwrap();
        FileExt::try_lock_exclusive(&admission).expect("scan must not hold global admission");
        drop(admission);
        drop(acquire_for(home.path(), "unrelated", "turn", false, Duration::from_millis(30)).unwrap());
        scans += 1;
    }).unwrap();
    assert!(scans > 1);
    assert!(directory(home.path(), "worker", "turn", false).unwrap().is_none());
}

#[test]
fn cleanup_cursor_bounds_batch_and_reaches_later_turns() {
    let _serial = SWEEP_TEST.lock().unwrap();
    let home = crate::fs_safe::private_test_home().unwrap();
    let total = SWEEP_BATCH + 5;
    for index in 0..total {
        let turn = format!("turn-{index}");
        drop(acquire(home.path(), "worker", &turn, false).unwrap());
        let dir = directory(home.path(), "worker", &turn, false).unwrap().unwrap();
        dir.write_file_atomic("finished", "1").unwrap();
    }
    let root = namespace(home.path(), false).unwrap().unwrap();
    let parent = root.private_child_dir("worker", false).unwrap().unwrap();
    let remaining = || parent.list().unwrap().into_iter()
        .filter(|entry| entry.kind == crate::fs_safe::EntryKind::Dir).count();
    sweep(home.path(), SystemTime::now()).unwrap();
    assert!(remaining() > 0);
    assert!(total - remaining() <= SWEEP_BATCH);
    for _ in 0..4 { sweep(home.path(), SystemTime::now()).unwrap(); }
    assert_eq!(remaining(), 0);
}

#[test]
fn cleanup_reclaims_completed_pause_only_turn_after_admission_timeout() {
    let _serial = SWEEP_TEST.lock().unwrap();
    let home = crate::fs_safe::private_test_home().unwrap();
    let root = namespace(home.path(), true).unwrap().unwrap();
    let admission = root_lock(&root, "admission.lock", true).unwrap();
    assert_eq!(acquire_for(home.path(), "worker", "turn", true, Duration::from_millis(30))
        .err().unwrap().kind(), io::ErrorKind::TimedOut);
    drop(admission);
    let dir = directory(home.path(), "worker", "turn", false).unwrap().unwrap();
    dir.write_file_atomic("finished", "1").unwrap();
    drop(dir);
    sweep(home.path(), SystemTime::now()).unwrap();
    assert!(directory(home.path(), "worker", "turn", false).unwrap().is_none());
}
