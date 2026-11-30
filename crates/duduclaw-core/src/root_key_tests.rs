use super::*;

fn valid() -> AttestationInputs {
    AttestationInputs {
        mode: AttestationMode::Container, native: NativeInputs::default(),
        pid: 1, uids: Some([1000; 3]), gids: Some([1000; 3]),
        ppid: 0, pid1_child: false, init_parent: None,
        no_new_privs: Some(1), capabilities: [Some(0); 5], dumpable: 0,
        key_path_denied: true, sockets_absent: true, docker_host_absent: true,
    }
}

#[test]
fn all_required_attestations_pass() { assert_eq!(attest(&valid()), Ok(())); }

const INIT_STATUS: &str = "Name:\tduduclaw\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nNoNewPrivs:\t1\nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nCapAmb:\t0000000000000000\n";
const INIT_STAT: &str = "1 (duduclaw) S 0 1 1 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 123 0 0\n";

fn valid_init_child() -> AttestationInputs {
    AttestationInputs {
        pid: 2, ppid: 1, pid1_child: true,
        init_parent: parse_init_parent_facts(INIT_STATUS, INIT_STAT), ..valid()
    }
}

#[test]
fn container_accepts_builtin_init_child_and_legacy_pid_one() {
    assert_eq!(attest(&valid()), Ok(()));
    assert_eq!(attest(&valid_init_child()), Ok(()));
    // Parent facts never affect the legacy PID 1 path or native-systemd mode.
    let mut inputs = valid_init_child();
    inputs.pid = 1;
    inputs.init_parent.as_mut().unwrap().uids = [0; 4];
    assert_eq!(attest(&inputs), Ok(()));
    assert_eq!(attest(&valid_native()), Ok(()));
}

#[test]
fn container_init_child_fails_closed_with_specific_codes() {
    let cases: &[(&str, fn(&mut AttestationInputs))] = &[
        ("not_pid_one", |i| i.ppid = 7),
        ("not_pid_one", |i| i.pid1_child = false),
        ("init_parent", |i| i.init_parent = None),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().uids = [0; 4]),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().uids = [1001; 4]),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().gids = [0; 4]),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().gids = [1001; 4]),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().no_new_privs = 0),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().comm = "other".into()),
        ("init_parent", |i| i.init_parent.as_mut().unwrap().comm = "duduclaw) fake".into()),
    ];
    for (reason, mutate) in cases {
        let mut inputs = valid_init_child();
        mutate(&mut inputs);
        assert_eq!(attest(&inputs), Err(*reason));
    }
    for n in 0..4 {
        for group in [false, true] {
            let mut inputs = valid_init_child();
            let parent = inputs.init_parent.as_mut().unwrap();
            if group { parent.gids[n] = 1001; } else { parent.uids[n] = 1001; }
            assert_eq!(attest(&inputs), Err("init_parent"));
        }
    }
    for n in 0..5 {
        for bit in 0..64 {
            let mut inputs = valid_init_child();
            inputs.init_parent.as_mut().unwrap().capabilities[n] = 1 << bit;
            assert_eq!(attest(&inputs), Err("init_parent"));
        }
    }
    for code in ["not_pid_one", "init_parent"] {
        assert!(!recovery::recoverable(code));
        assert_eq!(recovery::RevocationReason::from(code).as_str(), code);
    }
}

#[test]
fn init_parent_status_parser_requires_complete_unique_well_formed_fields() {
    assert_eq!(parse_init_parent_facts(INIT_STATUS, INIT_STAT), Some(InitParentFacts {
        uids: [1000; 4], gids: [1000; 4], no_new_privs: 1,
        capabilities: [0; 5], comm: "duduclaw".into(),
    }));
    for line in INIT_STATUS.lines().skip(1) {
        let missing = INIT_STATUS.replace(&format!("{line}\n"), "");
        let duplicate = format!("{INIT_STATUS}{line}\n");
        let (name, _) = line.split_once(':').unwrap();
        for status in [missing, duplicate, INIT_STATUS.replace(line, &format!("{name}: invalid"))] {
            let mut inputs = valid_init_child();
            inputs.init_parent = parse_init_parent_facts(&status, INIT_STAT);
            assert!(inputs.init_parent.is_none(), "{status}");
            assert_eq!(attest(&inputs), Err("init_parent"));
        }
    }
    for name in ["Uid", "Gid"] {
        for ids in ["", "1000 1000 1000", "1000 1000 1000 1000 1000",
            "1000 1000 1000 -1", "1000 1000 1000 +1000", "1000 1000 1000 4294967296"] {
            let status = INIT_STATUS.replace(&format!("{name}:\t1000\t1000\t1000\t1000"),
                &format!("{name}: {ids}"));
            assert!(parse_init_parent_facts(&status, INIT_STAT).is_none());
        }
    }
    for value in ["", "+0", "-0", "0x0", "0 0", "10000000000000000"] {
        let status = INIT_STATUS.replace("CapEff:\t0000000000000000", &format!("CapEff: {value}"));
        assert!(parse_init_parent_facts(&status, INIT_STAT).is_none());
    }
    let status = INIT_STATUS.replace("CapEff:\t0000000000000000", "CapEff: aF");
    assert_eq!(parse_init_parent_facts(&status, INIT_STAT).unwrap().capabilities[2], 0xaf);
}

#[test]
fn init_parent_stat_parser_uses_first_open_and_last_close_parenthesis() {
    assert_eq!(parse_init_parent_stat_comm(INIT_STAT), Some("duduclaw"));
    for comm in ["duduclaw) fake", "du(du)claw", "嘟嘟) claw"] {
        let stat = format!("1 ({comm}) S 0 1 1\n");
        assert_eq!(parse_init_parent_stat_comm(&stat), Some(comm));
        let mut inputs = valid_init_child();
        inputs.init_parent = parse_init_parent_facts(INIT_STATUS, &stat);
        assert_eq!(attest(&inputs), Err("init_parent"));
    }
    for stat in ["", "1 duduclaw S 0", "1 (duduclaw", "1 duduclaw) S 0",
        "1 () S 0", "2 (duduclaw) S 0", "1 (duduclaw)", "1 (duduclaw) ", "1 (duduclaw)S 0"] {
        assert!(parse_init_parent_stat_comm(stat).is_none(), "{stat}");
        assert!(parse_init_parent_facts(INIT_STATUS, stat).is_none());
    }
}

#[test]
fn each_attestation_failure_is_closed_and_specific() {
    let cases: &[(&str, fn(&mut AttestationInputs))] = &[
        ("not_pid_one", |i| i.pid = 2),
        ("user_ids", |i| i.uids = Some([0; 3])),
        ("user_ids", |i| i.uids = Some([1000, 1000, 0])),
        ("user_ids", |i| i.uids = Some([1000, 1001, 1000])),
        ("user_ids", |i| i.uids = None),
        ("group_ids", |i| i.gids = Some([0; 3])),
        ("group_ids", |i| i.gids = Some([1000, 1000, 0])),
        ("group_ids", |i| i.gids = Some([1000, 1001, 1000])),
        ("group_ids", |i| i.gids = None),
        ("proc_status", |i| i.no_new_privs = None),
        ("no_new_privs", |i| i.no_new_privs = Some(0)),
        ("no_new_privs", |i| i.no_new_privs = Some(2)),
        ("dumpable", |i| i.dumpable = 1),
        ("dumpable", |i| i.dumpable = -1),
        ("key_path_accessible", |i| i.key_path_denied = false),
        ("engine_socket", |i| i.sockets_absent = false),
        ("docker_host", |i| i.docker_host_absent = false),
    ];
    for (reason, mutate) in cases {
        let mut inputs = valid();
        mutate(&mut inputs);
        assert_eq!(attest(&inputs), Err(*reason));
    }
    for (n, reason) in ["cap_inh", "cap_prm", "cap_eff", "cap_bnd", "cap_amb"].into_iter().enumerate() {
        let mut inputs = valid();
        inputs.capabilities[n] = None;
        assert_eq!(attest(&inputs), Err("proc_status"));
        for bit in 0..64 {
            inputs.capabilities[n] = Some(1 << bit);
            assert_eq!(attest(&inputs), Err(reason));
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn refusal_closes_fd_three_even_when_hardening_is_inactive_or_contract_invalid() {
    // Isolate descriptor 3 and the one-shot global from the test harness.
    const CHILD: &str = "DUDUCLAW_ROOT_KEY_TEST_CHILD";
    if let Ok(case) = std::env::var(CHILD) {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(unsafe { libc::dup2(file.as_raw_fd(), 3) }, 3);
        // Only descriptor 3 is intentionally transferred to intake.
        if file.as_raw_fd() == 3 { std::mem::forget(file); }
        intake(Some("inactive"));
        assert_eq!(state_kind(), StateKind::Refused);
        assert_eq!(refused_reason(), Some(if case == "invalid" { "fd_contract" } else { "inactive" }));
        assert_eq!(unsafe { libc::fcntl(3, libc::F_GETFD) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
        assert!(with_key(|_| ()).is_none());
        return;
    }
    for (case, offered) in [("inactive", "3"), ("invalid", "03")] {
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "root_key::tests::refusal_closes_fd_three_even_when_hardening_is_inactive_or_contract_invalid"])
            .env(CHILD, case).env(FD_ENV, offered).status().unwrap().success());
    }
}

fn mount_line(path: &str) -> String {
    format!("42 21 0:31 / {path} rw,nosuid shared:5 - tmpfs tmpfs rw\n")
}

#[test]
fn mountinfo_allows_inspected_regular_mounts_and_optional_fields() {
    let mounts = format!("{}{}", mount_line("/"), mount_line("/var/lib/duduclaw-protected"));
    let mut inspected = Vec::new();
    assert!(mountinfo_sockets_absent(Some(&mounts), |path| {
        inspected.push(path.to_path_buf());
        Ok(false)
    }));
    assert_eq!(inspected, [std::path::PathBuf::from("/"), std::path::PathBuf::from("/var/lib/duduclaw-protected")]);
}

#[test]
fn mountinfo_refuses_custom_socket_and_engine_named_mounts() {
    let mounts = mount_line("/unusual/control");
    assert!(!mountinfo_sockets_absent(Some(&mounts), |path| {
        assert_eq!(path, std::path::Path::new("/unusual/control"));
        Ok(true)
    }));
    for path in ["/custom/engine.sock", "/custom/docker", "/custom/docker.socket",
        "/custom/docker-engine", "/custom/podman", "/custom/containerd", "/run/containerd/control"] {
        assert!(!mountinfo_sockets_absent(Some(&mount_line(path)), |_| Ok(false)), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn mountinfo_refuses_real_unix_socket_with_an_unrelated_name() {
    use std::os::unix::{fs::FileTypeExt, net::UnixListener};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("control");
    let _listener = UnixListener::bind(&socket).unwrap();
    let mount = mount_line(&socket.to_str().unwrap().replace('\\', "\\134").replace(' ', "\\040"));
    assert!(!mountinfo_sockets_absent(Some(&mount), |path| {
        std::fs::metadata(path).map(|metadata| metadata.file_type().is_socket())
    }));
}

#[test]
fn mountinfo_decodes_kernel_escaped_paths_before_inspection() {
    let mounts = mount_line(r"/odd\040name\011tab\012line\134slash/control");
    assert!(!mountinfo_sockets_absent(Some(&mounts), |path| {
        assert_eq!(path, std::path::Path::new("/odd name\ttab\nline\\slash/control"));
        Ok(true)
    }));
    assert!(!mountinfo_sockets_absent(Some(&mount_line(r"/odd\040name/control.sock")), |_| Ok(false)));
}

#[test]
fn mountinfo_unreadable_malformed_or_uninspectable_is_refused() {
    assert!(!mountinfo_sockets_absent(None, |_| Ok(false)));
    for input in ["", "\n", "42 21", "42 21 0:31 / / rw - tmpfs tmpfs",
        "x 21 0:31 / / rw - tmpfs tmpfs rw", "42 21 0:31 / relative rw - tmpfs tmpfs rw"] {
        assert!(!mountinfo_sockets_absent(Some(input), |_| Ok(false)), "{input:?}");
    }
    for path in [r"/bad\", r"/bad\04", r"/bad\999", r"/bad\000"] {
        assert!(!mountinfo_sockets_absent(Some(&mount_line(path)), |_| Ok(false)), "{path}");
    }
    for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::NotFound] {
        assert!(!mountinfo_sockets_absent(Some(&mount_line("/custom/control")), |_| Err(kind.into())));
    }
}

fn mountinfo_sockets_absent(
    input: Option<&str>,
    mut is_socket: impl FnMut(&std::path::Path) -> std::io::Result<bool>,
) -> bool {
    check_mountinfo(input, |path| is_socket(path).map(|socket| (socket, true))).is_ok()
}

#[test]
fn mountinfo_refuses_engine_source_root_and_source_device() {
    for input in [
        "42 21 8:1 /run/docker /control rw - ext4 /dev/sda1 rw",
        "42 21 8:1 /run/containerd /control rw - ext4 /dev/sda1 rw",
        "42 21 8:1 /var/run/docker-engine /control rw - ext4 /dev/sda1 rw",
        "42 21 8:1 /run/user/1000/podman /control rw - ext4 /dev/sda1 rw",
        "42 21 8:1 / /control rw - ext4 /run/docker rw",
        "42 21 8:1 / /control rw - ext4 /run/containerd rw",
        "42 21 8:1 / /control rw - ext4 /run/user/1000/podman rw",
        "42 21 8:1 / /control rw - ext4 /var/run/docker-engine rw",
    ] {
        assert_eq!(check_mountinfo(Some(input), |_| Ok((false, true))), Err("engine_socket"));
    }
}

#[test]
fn normal_container_overlay_and_standard_system_mounts_are_allowed() {
    let input = "29 1 0:25 / / rw,relatime - overlay overlay rw,lowerdir=/var/lib/docker/overlay2/l/ABC,upperdir=/var/lib/docker/overlay2/123/diff,workdir=/var/lib/docker/overlay2/123/work
30 29 0:26 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw
31 29 0:27 / /dev rw,nosuid - tmpfs tmpfs rw,size=65536k,mode=755
32 31 0:28 / /dev/pts rw,nosuid,noexec,relatime - devpts devpts rw,gid=5,mode=620,ptmxmode=666
33 29 0:29 / /sys ro,nosuid,nodev,noexec,relatime - sysfs sysfs ro
34 33 0:30 / /sys/fs/cgroup ro,nosuid,nodev,noexec,relatime - cgroup2 cgroup rw
35 31 0:31 / /dev/mqueue rw,nosuid,nodev,noexec,relatime - mqueue mqueue rw
36 31 0:32 / /dev/shm rw,nosuid,nodev,noexec,relatime - tmpfs shm rw,size=65536k
38 29 8:1 /var/lib/docker/volumes/duduclaw-data/_data /app/data rw,relatime - ext4 /dev/sda1 rw
39 29 8:1 /var/lib/docker/volumes/duduclaw-protected-key/_data /var/lib/duduclaw-protected rw,relatime - ext4 /dev/sda1 rw
37 29 8:1 /var/lib/docker/containers/abc/hostname /etc/hostname rw,relatime - ext4 /dev/sda1 rw
";
    let mut inspected = Vec::new();
    assert_eq!(check_mountinfo(Some(input), |path| {
        inspected.push(path.to_path_buf());
        Ok((false, path != std::path::Path::new("/etc/hostname")))
    }), Ok(()));
    assert_eq!(inspected, ["/", "/proc", "/dev", "/dev/pts", "/sys", "/sys/fs/cgroup",
        "/dev/mqueue", "/dev/shm", "/app/data", "/var/lib/duduclaw-protected", "/etc/hostname"]
        .map(std::path::PathBuf::from));
}


fn valid_native() -> AttestationInputs {
    AttestationInputs {
        mode: AttestationMode::NativeSystemd,
        native: NativeInputs {
            initial_user_namespace: true, container_environment_absent: true,
            ppid: 1, cgroup: CgroupState::Unit, executable: ExecutableState::Protected,
            supplementary_groups: Some(0), engine_sockets_denied: true, engine_scan_complete: true, engine_socket_detail: None,
        },
        pid: 1234, sockets_absent: false, ..valid()
    }
}

#[test]
fn native_attestation_accepts_systemd_and_inaccessible_engine_sockets() {
    assert_eq!(attest(&valid_native()), Ok(()));
}

#[test]
fn native_attestation_refuses_each_missing_kernel_guarantee() {
    let cases: &[(&str, fn(&mut AttestationInputs))] = &[
        ("mode", |i| i.mode = AttestationMode::Invalid),
        ("user_namespace", |i| i.native.initial_user_namespace = false),
        ("container_environment", |i| i.native.container_environment_absent = false),
        ("not_systemd_child", |i| i.native.ppid = 2),
        ("cgroup_v1", |i| i.native.cgroup = CgroupState::V1),
        ("cgroup_unit", |i| i.native.cgroup = CgroupState::Invalid),
        ("exe_stat", |i| i.native.executable = ExecutableState::Unreadable),
        ("exe_type", |i| i.native.executable = ExecutableState::NotRegular),
        ("exe_owner", |i| i.native.executable = ExecutableState::Owner),
        ("exe_writable", |i| i.native.executable = ExecutableState::Writable),
        ("exe_ancestor_type", |i| i.native.executable = ExecutableState::AncestorType),
        ("exe_ancestor_owner", |i| i.native.executable = ExecutableState::AncestorOwner),
        ("exe_ancestor_writable", |i| i.native.executable = ExecutableState::AncestorWritable),
        ("supplementary_groups", |i| i.native.supplementary_groups = Some(1)),
        ("supplementary_groups", |i| i.native.supplementary_groups = None),
        ("engine_socket_reachable", |i| i.native.engine_sockets_denied = false),
        ("user_ids", |i| i.uids = Some([0; 3])),
        ("group_ids", |i| i.gids = Some([0; 3])),
        ("no_new_privs", |i| i.no_new_privs = Some(0)),
        ("dumpable", |i| i.dumpable = 1),
        ("key_path_accessible", |i| i.key_path_denied = false),
        ("docker_host", |i| i.docker_host_absent = false),
    ];
    for (reason, mutate) in cases {
        let mut inputs = valid_native();
        mutate(&mut inputs);
        assert_eq!(attest(&inputs), Err(*reason));
    }
    for (n, reason) in ["cap_inh", "cap_prm", "cap_eff", "cap_bnd", "cap_amb"].into_iter().enumerate() {
        let mut inputs = valid_native();
        inputs.capabilities[n] = Some(1);
        assert_eq!(attest(&inputs), Err(reason));
    }
}

#[test]
fn mode_selection_cannot_downgrade_container_rules() {
    use std::ffi::OsStr;
    for mode in [None, Some(OsStr::new("")), Some(OsStr::new("native-systemd")), Some(OsStr::new("other"))] {
        assert_eq!(attestation_mode(true, mode), AttestationMode::Container);
    }
    for mode in [None, Some(OsStr::new("")), Some(OsStr::new("container")), Some(OsStr::new("native-systemd "))] {
        assert_eq!(attestation_mode(false, mode), AttestationMode::Invalid);
    }
    assert_eq!(attestation_mode(false, Some(OsStr::new("native-systemd"))), AttestationMode::NativeSystemd);
    let mut inputs = valid_native();
    inputs.mode = AttestationMode::Container;
    assert_eq!(attest(&inputs), Err("not_pid_one"));
    inputs.pid = 1;
    assert_eq!(attest(&inputs), Err("engine_socket"));
}

#[test]
fn native_cgroup_parser_requires_exact_single_unified_unit() {
    let valid = "0::/system.slice/duduclaw-gateway.service";
    assert_eq!(native::parse_cgroup(Some(valid)), CgroupState::Unit);
    assert_eq!(native::parse_cgroup(Some(&format!("{valid}\n"))), CgroupState::Unit);
    for text in ["1:name=systemd:/system.slice/duduclaw-gateway.service".to_string(),
        format!("{valid}\n2:cpu,cpuacct:/system.slice/duduclaw-gateway.service\n")] {
        assert_eq!(native::parse_cgroup(Some(&text)), CgroupState::V1);
    }
    assert_eq!(native::parse_cgroup(None), CgroupState::Invalid);
    for text in ["".to_string(), "0::/user.slice/duduclaw-gateway.service".to_string(),
        "0::/system.slice/duduclaw-gateway.service/child".to_string(),
        "0::/system.slice/duduclaw-gateway.service.evil".to_string(),
        "0::/system.slice/duduclaw.service".to_string(), format!(" {valid}"),
        format!("{valid} "), format!("{valid}\n\n"), format!("{valid}\n{valid}\n"),
        format!("{valid}\r\n"), "0:cpu:/system.slice/duduclaw-gateway.service".to_string()] {
        assert_eq!(native::parse_cgroup(Some(&text)), CgroupState::Invalid, "{text:?}");
    }
}


#[cfg(target_os = "linux")]
#[test]
fn offered_fd_triggers_gateway_hardening_without_container_marker() {
    const CHILD: &str = "DUDUCLAW_NATIVE_HARDEN_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) }, 0);
        assert!(!crate::ns_guard::gateway_process_is_non_dumpable());
        crate::ns_guard::harden_gateway_process().unwrap();
        assert!(crate::ns_guard::gateway_process_is_non_dumpable());
        assert_eq!(refused_reason(), Some("fd_contract"));
        return;
    }
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "root_key::tests::offered_fd_triggers_gateway_hardening_without_container_marker"])
        .env_remove("DUDUCLAW_IN_CONTAINER").env(CHILD, "1")
        .env(FD_ENV, "invalid").env(MODE_ENV, "native-systemd")
        .status().unwrap().success());
}

#[test]
fn initial_user_namespace_requires_one_full_identity_map() {
    for input in ["0 0 4294967295", "         0          0 4294967295\n", "\t0\t0\t4294967295\n"] {
        assert!(initial_user_namespace_map(Some(input)));
    }
    for input in [None, Some(""), Some("0 1000 1\n"), Some("0 0 1\n"),
        Some("0 0 4294967295\n1 1 1\n"), Some("0 0 4294967295\n\n"),
        Some("0\n0\n4294967295"), Some("0 0 4294967296"), Some("0 0 4294967295 extra")] {
        assert!(!initial_user_namespace_map(input), "{input:?}");
    }
}

#[test]
fn root_key_revocation_removes_access_until_restart() {
    const CHILD: &str = "DUDUCLAW_REVOKE_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(STATE.set(Mutex::new(State::Held(Box::new(Zeroizing::new([7; 32]))))).is_ok());
        assert_eq!(with_key(|key| key[0]), Some(7));
        revoke_state(&mut locked_state().unwrap(), "engine_socket_reachable");
        assert_eq!(state_kind(), StateKind::Refused);
        assert_eq!(refused_reason(), Some("engine_socket_reachable"));
        assert!(with_key(|_| ()).is_none());
        intake(None);
        assert_eq!(state_kind(), StateKind::Refused);
        return;
    }
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "root_key::tests::root_key_revocation_removes_access_until_restart"])
        .env(CHILD, "1").status().unwrap().success());
}

#[test]
fn root_key_operation_holds_revocation_lock_through_completion() {
    const CHILD: &str = "DUDUCLAW_ROOT_KEY_LOCK_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(STATE.set(Mutex::new(State::Held(Box::new(Zeroizing::new([7; 32]))))).is_ok());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || with_key(|key| {
            entered_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
            assert_eq!(key[0], 7);
        }));
        entered_rx.recv().unwrap();
        assert!(matches!(STATE.get().unwrap().try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        finish_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Some(()));
        revoke_state(&mut locked_state().unwrap(), "engine_socket_reachable");
        let mut ran = false;
        assert!(with_key(|_| { ran = true; }).is_none());
        assert!(!ran);
        return;
    }
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "root_key::tests::root_key_operation_holds_revocation_lock_through_completion"])
        .env(CHILD, "1").status().unwrap().success());
}

#[test]
fn root_key_failed_reattest_atomically_revokes_only_held_state() {
    let state = Mutex::new(State::Held(Box::new(Zeroizing::new([42; 32]))));
    {
        let mut guard = state.lock().unwrap();
        assert!(revoke_if_held(&mut guard, "engine_socket_reachable"));
        assert!(matches!(*guard, State::Refused("engine_socket_reachable")));
        assert!(!revoke_if_held(&mut guard, "other_failure"));
        assert!(matches!(*guard, State::Refused("engine_socket_reachable")));
    }
    let mut absent = State::NotOffered;
    assert!(!revoke_if_held(&mut absent, "other_failure"));
    assert!(matches!(absent, State::NotOffered));
}


#[test]
fn root_key_warn_policy_intake_keeps_only_confirmed_socket_exception() {
    use policy::EngineSocketAction::{Revoke, Warn};
    let mut reachable = valid_native();
    reachable.native.engine_sockets_denied = false;
    reachable.native.engine_socket_detail = Some("@docker: peer uid=0 (root)".into());
    assert_eq!(attest_with_policy(&reachable, Revoke), Err("engine_socket_reachable"));
    assert_eq!(attest_with_policy(&reachable, Warn), Ok(()));
    // Simultaneous failures must be checked even after accepting the socket.
    let cases: &[(&str, fn(&mut AttestationInputs))] = &[
        ("user_namespace", |i| i.native.initial_user_namespace = false),
        ("container_environment", |i| i.native.container_environment_absent = false),
        ("not_systemd_child", |i| i.native.ppid = 2),
        ("cgroup_v1", |i| i.native.cgroup = CgroupState::V1),
        ("cgroup_unit", |i| i.native.cgroup = CgroupState::Invalid),
        ("exe_owner", |i| i.native.executable = ExecutableState::Owner),
        ("exe_writable", |i| i.native.executable = ExecutableState::Writable),
        ("supplementary_groups", |i| i.native.supplementary_groups = Some(1)),
        ("engine_socket_probe_failed", |i| i.native.engine_scan_complete = false),
        ("key_path_accessible", |i| i.key_path_denied = false),
        ("no_new_privs", |i| i.no_new_privs = Some(0)),
        ("dumpable", |i| i.dumpable = 1),
        ("docker_host", |i| i.docker_host_absent = false),
        ("user_ids", |i| i.uids = Some([0; 3])),
        ("group_ids", |i| i.gids = Some([0; 3])),
        ("proc_status", |i| i.no_new_privs = None),
    ];
    for (reason, change) in cases {
        let mut inputs = reachable.clone(); change(&mut inputs);
        assert_eq!(attest_with_policy(&inputs, Warn), Err(*reason));
    }
    for (n, reason) in ["cap_inh", "cap_prm", "cap_eff", "cap_bnd", "cap_amb"].into_iter().enumerate() {
        let mut inputs = reachable.clone(); inputs.capabilities[n] = Some(1);
        assert_eq!(attest_with_policy(&inputs, Warn), Err(reason));
    }
    reachable.mode = AttestationMode::Container; reachable.pid = 1;
    assert_eq!(attest_with_policy(&reachable, Warn), Err("engine_socket"));
}

#[test]
fn root_key_warn_policy_periodic_decision_table() {
    use policy::EngineSocketAction::{Revoke, Warn};
    for action in [Revoke, Warn] {
        assert!(native::periodic_decision(Ok(()), action).is_ok());
        for reason in ["engine_socket_reachable", "engine_socket_probe_failed", "supplementary_groups",
            "exe_owner", "exe_writable", "cgroup_unit", "user_namespace", "container_environment",
            "key_path_accessible", "engine_socket", "unknown"] {
            let result = native::periodic_decision(Err(Refusal { reason, detail: Some("probe".into()) }), action);
            assert_eq!(result.is_ok(), action == Warn && reason == "engine_socket_reachable", "{reason}");
        }
    }
}
