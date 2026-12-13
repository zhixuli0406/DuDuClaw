use super::*;
use duduclaw_isolation::{bounded::Text, ids::RunId};

fn registration(runtime: RuntimeKind) -> RuntimeRegistration {
    #[cfg(not(windows))]
    let path = PathBuf::from("/opt/duduclaw/bin/duduclaw-mcp-bridge");
    #[cfg(windows)]
    let path = PathBuf::from(r"C:\duduclaw\duduclaw-mcp-bridge");
    RuntimeRegistration { runtime, version: "1.2.3".into(), runtime_digest: Sha256Digest([1; 32]),
        bridge_digest: Sha256Digest([2; 32]), bridge_executable: path }
}

#[test]
fn bridge_projection_has_no_bearer_env_or_legacy_server_command() {
    let registration = registration(RuntimeKind::Claude);
    let config = bridge_server_config(&registration.bridge_executable).unwrap();
    assert_eq!(config.as_object().unwrap().len(), 2);
    assert_eq!(config["args"], serde_json::json!([]));
    for command in ["duduclaw-mcp-bridge", "duduclaw", "/tmp/duduclaw", "/tmp/../duduclaw-mcp-bridge"] {
        assert!(bridge_server_config(Path::new(command)).is_err());
    }
}

#[test]
#[cfg(unix)]
fn claude_projection_matches_offline_signer_vector() {
    let mut registration = registration(RuntimeKind::Claude);
    registration.version = "2.1.346".into();
    registration.bridge_executable = "/runtime/duduclaw-mcp-bridge".into();
    let projection = runtime_projection(registration).unwrap();
    assert_eq!(projection.digest().0, [
        0xfc, 0xc4, 0x12, 0x3a, 0x6b, 0x66, 0xe3, 0xfc,
        0x7e, 0x80, 0x2d, 0xf1, 0xff, 0x29, 0x5f, 0xba,
        0x3d, 0xe3, 0xda, 0x94, 0x6d, 0xc0, 0x44, 0xd7,
        0x85, 0x3e, 0x14, 0xf3, 0x5f, 0x1b, 0x76, 0x8f,
    ]);
}

#[test]
fn claude_selects_the_config_path_visible_inside_the_run() {
    let projection = runtime_projection(registration(RuntimeKind::Claude)).unwrap();
    // B2 installs the detached projection at /config after pivot_root. A host
    // /run path would pass schema validation but fail in the actual employee.
    assert_eq!(projection.arguments, ["--strict-mcp-config", "--mcp-config", "/config/mcp.json"]);
    assert_eq!(projection.files.len(), 1);
    assert_eq!(projection.files[0].destination, ConfigDestination::RunConfig);
    assert_eq!(projection.files[0].relative_target, "mcp.json");
}

#[test]
fn registered_cli_projection_requires_versioned_adapter_and_exact_fixed_protocol() {
    let runtime = RuntimeKind::Registered(Text::new("generic-cli-v1.qwen".into()).unwrap());
    let projection = runtime_projection(registration(runtime.clone())).unwrap();
    assert_eq!(registered_cli_name(&runtime), Some("qwen"));
    assert_eq!(projection.arguments, ["--duduclaw-protocol", "generic-cli-v1", "--runtime", "qwen",
        "--mcp-config", "/config/mcp.json"]);
    assert_eq!(projection.files.len(), 1);
    assert_eq!(projection.files[0].destination, ConfigDestination::RunConfig);
    assert_eq!(projection.files[0].relative_target, "mcp.json");
    for name in ["qwen", "generic-cli-v2.qwen", "generic-cli-v1.", "generic-cli-v1../qwen",
        "generic-cli-v1.Qwen", "generic-cli-v1.qwen\n", "xgeneric-cli-v1.qwen"] {
        let runtime = RuntimeKind::Registered(Text::new(name.into()).unwrap());
        assert!(registered_cli_name(&runtime).is_none(), "{name}");
        assert!(runtime_projection(registration(runtime)).is_err(), "{name}");
    }
}

#[test]
fn api_worker_projection_binds_its_exact_protocol_and_native_acceptance() {
    let projection = runtime_projection(registration(RuntimeKind::OpenAiCompat)).unwrap();
    assert_eq!(projection.arguments, ["--duduclaw-protocol", "openai-compat-v1", "--mcp-config", "/config/mcp.json"]);
    assert_eq!(projection.files.len(), 1);
    let run = RunHandle(RunId([3; 16]));
    let employee = EmployeeId([4; 16]);
    assert!(prepare(&Registry { fault: 0 }, &RuntimeKind::OpenAiCompat, run, employee).is_ok());
    for fault in 1..=13 {
        assert!(prepare(&Registry { fault }, &RuntimeKind::OpenAiCompat, run, employee).is_err(), "fault {fault}");
    }
}

#[test]
fn registered_cli_preparation_retains_every_native_acceptance_gate() {
    let kind = RuntimeKind::Registered(Text::new("generic-cli-v1.qwen".into()).unwrap());
    let run = RunHandle(RunId([3; 16]));
    let employee = EmployeeId([4; 16]);
    assert!(prepare(&Registry { fault: 0 }, &kind, run, employee).is_ok());
    for fault in 1..=13 {
        assert!(prepare(&Registry { fault }, &kind, run, employee).is_err(), "fault {fault}");
    }
}

#[test]
fn every_native_projection_is_fresh_secret_free_and_bound_to_binary_bytes() {
    for runtime in [RuntimeKind::Claude, RuntimeKind::Codex, RuntimeKind::Grok, RuntimeKind::OpenAiCompat] {
        let projection = runtime_projection(registration(runtime)).unwrap();
        assert_eq!(projection.inherited_mcp_fd, 3);
        assert!(!projection.files.is_empty());
        for file in &projection.files {
            assert!(!file.contents.contains("DUDUCLAW_"));
            assert!(!file.contents.contains("mcp-server"));
            assert!(file.contents.contains("duduclaw-mcp-bridge"));
        }
        let mut changed = projection.clone();
        changed.registration.runtime_digest = Sha256Digest([9; 32]);
        assert_ne!(projection.digest(), changed.digest());
        changed = projection.clone();
        changed.files[0].contents.push(' ');
        assert_ne!(projection.digest(), changed.digest());
        changed = projection.clone();
        changed.arguments.push("--unsafe-overlay".into());
        assert_ne!(projection.digest(), changed.digest());
    }
    assert!(runtime_projection(registration(RuntimeKind::Registered(Text::new("unknown".into()).unwrap()))).is_err());
    let mut missing = registration(RuntimeKind::Claude);
    missing.runtime_digest = Sha256Digest([0; 32]);
    assert!(runtime_projection(missing).is_err());
}

/// HX5 (Q5 = A): every runtime whose config can express it gets a ≥ 305 s
/// tool timeout in its projected file; the value is covered by the digest.
#[test]
fn cli_tool_timeout_projection_at_least_305s() {
    assert!(CLI_TOOL_TIMEOUT_MS >= 305_000);
    assert!(CLI_TOOL_TIMEOUT_MS >= duduclaw_isolation::ipc::MAX_HELPER_TIMEOUT_MS + 5_000);
    for runtime in [RuntimeKind::Claude, RuntimeKind::Codex, RuntimeKind::Grok] {
        let projection = runtime_projection(registration(runtime.clone())).unwrap();
        assert!(projection.tool_timeout_ms.is_some_and(|ms| ms >= 305_000), "{runtime:?}");
        let primary = &projection.files[0].contents;
        match runtime {
            RuntimeKind::Claude => {
                let config: serde_json::Value = serde_json::from_str(primary).unwrap();
                assert!(config["mcpServers"]["duduclaw"]["timeout"].as_u64().is_some_and(|ms| ms >= 305_000));
                assert_eq!(config["mcpServers"]["duduclaw"]["args"], serde_json::json!([]));
            }
            _ => {
                let line = primary.lines().find(|line| line.starts_with("tool_timeout_sec = ")).unwrap();
                let seconds: u64 = line.trim_start_matches("tool_timeout_sec = ").parse().unwrap();
                assert!(seconds >= 305, "{runtime:?}");
            }
        }
        let mut changed = projection.clone();
        changed.tool_timeout_ms = Some(60_000);
        assert_ne!(projection.digest(), changed.digest(), "the timeout is part of the accepted projection");
    }
    // The API worker's exact projection is unchanged (no tool-timeout key).
    let api = runtime_projection(registration(RuntimeKind::OpenAiCompat)).unwrap();
    assert_eq!(api.tool_timeout_ms, None);
    assert!(!api.files[0].contents.contains("timeout"));
}

struct Registry { fault: u8 }
impl RuntimeBridgeRegistry for Registry {
    fn registration(&self, runtime: &RuntimeKind) -> Result<RuntimeRegistration, VerificationError> {
        if self.fault == 1 { return Err(VerificationError::Unavailable); }
        Ok(registration(runtime.clone()))
    }
    fn publish_for_run(&self, run: RunHandle, employee: EmployeeId, projection: &BridgePlan)
        -> Result<ProjectionReceipt, VerificationError> {
        let mut receipt = ProjectionReceipt {
            run, employee, projection_digest: projection.digest(), recursive_readonly: true,
            root_owned_ancestors: true, delivery: DeliveryProof::Inherited(FdInheritanceReceipt {
                registration: projection.registration().clone(), projection_digest: projection.digest(),
                inherited_fd: 3, initializes_mcp: true, survives_parent_exec: true,
                survives_mcp_child_exec: true, config_is_exclusive: true,
            }),
        };
        let DeliveryProof::Inherited(h) = &mut receipt.delivery else { unreachable!() };
        match self.fault {
            2 => receipt.run = RunHandle(RunId([8; 16])),
            3 => receipt.employee = EmployeeId([8; 16]),
            4 => receipt.projection_digest = Sha256Digest([8; 32]),
            5 => receipt.recursive_readonly = false,
            6 => receipt.root_owned_ancestors = false,
            7 => h.registration.runtime_digest = Sha256Digest([8; 32]),
            8 => h.inherited_fd = 4,
            9 => h.initializes_mcp = false,
            10 => h.survives_parent_exec = false,
            11 => h.survives_mcp_child_exec = false,
            12 => h.config_is_exclusive = false,
            13 => h.projection_digest = Sha256Digest([8; 32]),
            _ => {},
        }
        Ok(receipt)
    }
}

#[test]
fn runtime_preparation_refuses_every_missing_or_mismatched_readback() {
    let run = RunHandle(RunId([3; 16]));
    let employee = EmployeeId([4; 16]);
    let prepared = prepare(&Registry { fault: 0 }, &RuntimeKind::Claude, run, employee).unwrap();
    assert_eq!(prepared.receipt().run, run);
    for fault in 1..=13 {
        assert!(prepare(&Registry { fault }, &RuntimeKind::Claude, run, employee).is_err(), "fault {fault}");
    }
    #[cfg(not(target_os = "linux"))]
    assert!(prepare_runtime_bridge(&Registry { fault: 0 }, &RuntimeKind::Claude, run, employee).is_err());
}

#[test]
fn native_cli_projections_have_closed_names_and_exact_adapter_protocols() {
    for (kind, protocol, names) in [
        (RuntimeKind::Codex, "codex-v1", vec!["codex-home.toml"]),
        (RuntimeKind::Grok, "grok-v1", vec!["grok-home.toml", "grok-project.toml", "project-mcp.json"]),
    ] {
        let projection = runtime_projection(registration(kind)).unwrap();
        assert_eq!(projection.arguments, ["--duduclaw-protocol",protocol]);
        assert_eq!(projection.files.iter().map(|f| projection_name(f).unwrap()).collect::<Vec<_>>(), names);
        let mut bad = projection.files[0].clone();
        bad.relative_target = "../config.toml";
        assert!(projection_name(&bad).is_err());
        bad.relative_target = "mcp.json";
        assert!(projection_name(&bad).is_err());
    }
}

#[cfg(unix)]
#[test]
fn claude_v2_has_an_exclusive_registration_and_digest() {
    use duduclaw_isolation::claude_bridge::{COMMAND, FLAG, VERSION};
    let mut r = registration(RuntimeKind::Claude);
    r.bridge_executable = COMMAND.into();
    r.version = VERSION.into();
    let v1 = runtime_projection(r.clone()).unwrap();
    let v2 = ClaudeBridgeV2::new(r.clone()).unwrap();
    assert_ne!(v1.digest(), v2.digest());
    assert_ne!(v2.0.digest(), v2.digest());
    assert_eq!(v2.registration(), &r);
    assert_eq!(v2.arguments(), v1.arguments);
    let mut expect: serde_json::Value = serde_json::from_str(&v1.files[0].contents).unwrap();
    expect["mcpServers"]["duduclaw"]["args"] = serde_json::json!([FLAG]);
    expect.sort_all_objects();
    assert_eq!(v2.file().contents, expect.to_string());
    let mut wrong = r.clone();
    wrong.runtime = RuntimeKind::Codex;
    assert!(ClaudeBridgeV2::new(wrong).is_err());
    let mut wrong = r.clone();
    wrong.version.push('0');
    assert!(ClaudeBridgeV2::new(wrong).is_err());
    let mut wrong = r.clone();
    wrong.bridge_executable = "/tmp/duduclaw-mcp-bridge".into();
    assert!(ClaudeBridgeV2::new(wrong).is_err());
    let mut wrong = r.clone();
    wrong.bridge_digest = r.runtime_digest;
    assert!(ClaudeBridgeV2::new(wrong).is_err());
    r.bridge_digest = Sha256Digest([0; 32]);
    assert!(ClaudeBridgeV2::new(r).is_err());
}

#[cfg(unix)]
#[test]
fn claude_v2_preparation_requires_matching_live_socket_receipt() {
    struct V2(u8);
    impl RuntimeBridgeRegistry for V2 {
        fn registration(&self, kind: &RuntimeKind) -> Result<RuntimeRegistration, VerificationError> {
            let mut r = registration(kind.clone());
            r.version = duduclaw_isolation::claude_bridge::VERSION.into();
            r.bridge_executable = duduclaw_isolation::claude_bridge::COMMAND.into();
            Ok(r)
        }
        fn plan(&self, kind: &RuntimeKind) -> Result<BridgePlan, VerificationError> {
            ClaudeBridgeV2::new(self.registration(kind)?).map(BridgePlan::SocketV2)
        }
        fn publish_for_run(&self, run: RunHandle, employee: EmployeeId, projection: &BridgePlan)
            -> Result<ProjectionReceipt, VerificationError> {
            let mut result = ProjectionReceipt { run, employee, projection_digest: projection.digest(),
                recursive_readonly: true, root_owned_ancestors: true,
                delivery: DeliveryProof::SocketV2 { bridge_ns_pid: 9, transcript_digest: Sha256Digest([5; 32]) } };
            match self.0 {
                1 => result.run = RunHandle(RunId([0; 16])),
                2 => result.employee = EmployeeId([0; 16]),
                3 => result.recursive_readonly = false,
                4 => result.root_owned_ancestors = false,
                5 => result.projection_digest = runtime_projection(projection.registration().clone())?.digest(),
                6 => result.delivery = Registry { fault: 0 }.publish_for_run(run, employee, projection)?.delivery,
                7..=9 => result.delivery = DeliveryProof::SocketV2 {
                    bridge_ns_pid: if self.0 == 7 { 1 } else if self.0 == 8 { 4194305 } else { 8 },
                    transcript_digest: Sha256Digest([if self.0 == 9 { 0 } else { 5 }; 32]),
                },
                _ => {}
            }
            Ok(result)
        }
    }
    let check = |fault| prepare(&V2(fault), &RuntimeKind::Claude, RunHandle(RunId([2;16])), EmployeeId([3;16]));
    assert!(check(0).unwrap().projection().sealed_stdin());
    for fault in 1..=9 { assert!(check(fault).is_err(), "fault {fault}"); }
}
