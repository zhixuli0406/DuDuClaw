use super::*;

fn bound() -> SpawnBinding {
    let binding = SpawnBinding::pending(Instant::now() + Duration::from_secs(60));
    binding.bind_spawn(RootProcess::capture(std::process::id()).unwrap()).unwrap();
    binding
}
fn request() -> Request {
    Request { agent:"alice".into(), server:"service".into(), force_refresh:false, seen_digest:None }
}
fn run(registry: &Arc<Registry>) -> RunGuard {
    let run = registry.issue(super::super::tests::record(), 60).unwrap();
    run.binding.bind_spawn(RootProcess::capture(std::process::id()).unwrap()).unwrap();
    run
}

#[test]
fn bridge_capability_binds_exact_pid_birth_agent_server_and_run() {
    let registry = Arc::new(Registry::default());
    let surviving = run(&registry);
    let run = run(&registry);
    let peer = RootProcess::capture(std::process::id()).unwrap();
    let (cap, guard) = registry.bridge_capability(run.hash, bound(), "service").unwrap();
    assert!(registry.bridge_lookup(&cap, &peer, &request(), false).unwrap().is_some());
    // A tree-scoped proof has no authority in the bridge capability namespace.
    assert!(registry.bridge_lookup(&run.credential, &peer, &request(), false).unwrap().is_none());
    let mut other = request(); other.agent = "bob".into();
    assert!(registry.bridge_lookup(&cap, &peer, &other, false).unwrap().is_none());
    other = request(); other.server = "other".into();
    assert!(registry.bridge_lookup(&cap, &peer, &other, false).unwrap().is_none());
    for pid_changed in [true, false] {
        let mut bridges = registry.bridges.lock().unwrap();
        let entry = bridges.get_mut(&guard.hash).unwrap();
        entry.peer = peer.identity();
        if pid_changed { entry.peer.pid = entry.peer.pid.wrapping_add(1); }
        else { entry.peer.birth = entry.peer.birth.wrapping_add(1); }
        drop(bridges);
        assert!(registry.bridge_lookup(&cap, &peer, &request(), false).unwrap().is_none());
    }
    registry.bridges.lock().unwrap().get_mut(&guard.hash).unwrap().peer = peer.identity();
    run.binding.revoke();
    assert!(registry.lookup(&surviving.credential).is_some(), "another run cannot extend this capability");
    assert!(registry.bridge_lookup(&cap, &peer, &request(), false).unwrap().is_none());
    drop(guard);
    assert!(registry.bridges.lock().unwrap().is_empty());
}

#[test]
fn dropped_bridge_and_expired_run_revoke_capabilities() {
    let registry = Arc::new(Registry::default());
    let run = run(&registry);
    let peer = RootProcess::capture(std::process::id()).unwrap();
    let (cap, guard) = registry.bridge_capability(run.hash, bound(), "service").unwrap();
    guard.binding.revoke();
    assert!(registry.bridge_lookup(&cap, &peer, &request(), false).unwrap().is_none());
    let (cap, _guard) = registry.bridge_capability(run.hash, bound(), "service").unwrap();
    registry.runs.lock().unwrap().get_mut(&run.hash).unwrap().deadline = Instant::now();
    assert!(registry.bridge_lookup(&cap, &peer, &request(), false).unwrap().is_none());
}

#[tokio::test]
async fn member_junk_cannot_drain_valid_runs_and_runs_have_independent_buckets() {
    let registry = Arc::new(Registry::default());
    let peer = RootProcess::capture(std::process::id()).unwrap();
    let first = run(&registry);
    let second = run(&registry);
    let (cap, _guard) = registry.bridge_capability(first.hash, bound(), "service").unwrap();
    let (other, _other_guard) = registry.bridge_capability(second.hash, bound(), "service").unwrap();
    let (same_run, _same_run_guard) = registry.bridge_capability(first.hash, bound(), "service").unwrap();
    let junk = json!({"version":1,"operation":MEMBER_CREDENTIAL_ROUTE,"credential":"bad",
        "params":{"agent":"alice","server":"service"}});
    for _ in 0..RATE_PER_MINUTE * 3 {
        assert_eq!(dispatch_member(&registry, Some(&peer), junk.clone(), None).await, json!({"active":false}));
    }
    assert_eq!(registry.member_rate.lock().unwrap().1, RATE_PER_MINUTE);
    assert_eq!(registry.runs.lock().unwrap().get(&first.hash).unwrap().rate.1, 0);
    for _ in 0..RATE_PER_MINUTE {
        assert!(registry.bridge_lookup(&cap, &peer, &request(), true).unwrap().is_some());
    }
    assert!(registry.bridge_lookup(&cap, &peer, &request(), true).is_err());
    assert!(registry.bridge_lookup(&same_run, &peer, &request(), true).is_err());
    assert!(registry.bridge_lookup(&other, &peer, &request(), true).unwrap().is_some());
    assert!(registry.member_circuit());
    assert!(CIRCUIT_PER_MINUTE >= RATE_PER_MINUTE * 100);
}

#[test]
fn native_bridge_command_has_no_run_credential_or_capability_environment() {
    let home = tempfile::tempdir().unwrap();
    let mut run = super::super::tests::record();
    run.bridge_explore = true;
    let cmd = native_command(home.path(), &run, "service").unwrap();
    for (key, value) in cmd.as_std().get_envs() {
        if [ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_URL, ENV_IDENTITY_SERVER].iter()
            .any(|name| key.to_string_lossy().eq_ignore_ascii_case(name)) { assert!(value.is_none()); }
        assert!(!value.is_some_and(|value| value.to_string_lossy().contains(duduclaw_core::run_credential::PREFIX)));
    }
    assert!(cmd.as_std().get_envs().any(|(key, value)| key == duduclaw_core::ENV_LANE
        && value == Some(std::ffi::OsStr::new(duduclaw_core::LANE_EXPLORE))));
}


#[test]
fn long_lived_relays_reserve_listener_capacity_for_member_requests() {
    let registry = Registry::default();
    let permits: Vec<_> = (0..MAX_CONNECTIONS / 2).map(|_| registry.bridge_slots.try_acquire().unwrap()).collect();
    assert!(registry.bridge_slots.try_acquire().is_err());
    assert!(permits.len() < MAX_CONNECTIONS);
    drop(permits);
    assert!(registry.bridge_slots.try_acquire().is_ok());
}
