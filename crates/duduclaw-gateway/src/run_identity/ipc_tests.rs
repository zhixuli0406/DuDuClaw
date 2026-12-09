//! Re-exec the native test binary, so all three CI platforms need no shell/network.
use super::*;
use tokio::io::AsyncWriteExt;

const FIXTURE: &str = "run_identity::ipc_tests::process_tree_fixture";
const ROLE: &str = "DUDUCLAW_IDENTITY_TEST_ROLE";
const RESULTS: &str = "DUDUCLAW_IDENTITY_TEST_RESULTS";

fn command(role: &str, endpoint: &str, server: &str, token: &str, results: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", FIXTURE, "--nocapture"])
        .env(ROLE, role).env(RESULTS, results).env(ENV_IDENTITY_ENDPOINT, endpoint)
        .env(ENV_IDENTITY_SERVER, server).env(ENV_RUN_CREDENTIAL, token).env_remove(ENV_IDENTITY_URL)
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit()).kill_on_drop(true);
    cmd
}

#[test]
fn process_tree_fixture() {
    let Ok(role) = std::env::var(ROLE) else { return; };
    if role == "root" || role == "redirected-client" {
        let mut go = String::new();
        assert!(std::io::stdin().read_line(&mut go).unwrap() > 0);
    }
    let endpoint = std::env::var(ENV_IDENTITY_ENDPOINT).unwrap();
    let server = std::env::var(ENV_IDENTITY_SERVER).unwrap();
    let token = std::env::var(ENV_RUN_CREDENTIAL).unwrap();
    let results = std::path::PathBuf::from(std::env::var_os(RESULTS).unwrap());
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        if matches!(role.as_str(), "member-root" | "member-outsider" | "member-descendant") {
            let member_proof = if role == "member-root" {
                let mut bootstrap = ipc::read_frame(&mut tokio::io::stdin(), ipc::MAX_REQUEST).await.unwrap();
                match bootstrap.get_mut("credential").map(serde_json::Value::take).unwrap() {
                    serde_json::Value::String(value) => value, _ => panic!("missing bootstrap proof"),
                }
            } else { token.clone() };
            let credential = crate::remote_mcp::member_credential::BridgeCredential::from_values(
                member_proof.clone(), endpoint.clone(), server.clone()).unwrap();
            let home = std::path::PathBuf::from(std::env::var_os("DUDUCLAW_FIXTURE_HOME").unwrap());
            let result = credential.auth(&home, "worker", "service", false, None).await;
            let received = result.is_ok_and(|auth| {
                let upstream = crate::remote_mcp::connect::apply_upstream_headers(
                    reqwest::Client::new().post(auth.url.clone()), &auth).build().unwrap();
                assert!(upstream.headers().values().all(|value| !value.as_bytes().windows(token.len()).any(|v| v == token.as_bytes())));
                auth.authorization.as_deref() == Some("Bearer alice-token") && auth.headers.is_empty()
            });
            std::fs::write(results.join(&role), if received { b"yes".as_slice() } else { b"no".as_slice() }).unwrap();
            if role == "member-root" {
                // Even a native descendant with a stolen capability is not the
                // gateway-registered bridge process generation.
                let mut descendant = command("member-descendant", &endpoint, &server, &member_proof, &results);
                descendant.env("DUDUCLAW_FIXTURE_HOME", &home);
                assert!(descendant.status().await.unwrap().success());
                std::fs::write(results.join("ready"), b"ready").unwrap();
                let mut retry = String::new();
                assert!(std::io::stdin().read_line(&mut retry).unwrap() > 0);
                assert!(credential.auth(&home, "worker", "service", false, None).await.is_err());
                std::fs::write(results.join("member-revoked"), b"refused").unwrap();
            }
            return;
        }
        if role == "fake-server" {
            fake_server(&endpoint, &results).await;
            return;
        }
        if role == "redirected-client" {
            let result = ipc::request(&endpoint, &server, &serde_json::json!({
                "version": 1, "operation": "introspect", "credential": token,
            })).await;
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            std::fs::write(results.join("refused"), b"refused").unwrap();
            return;
        }
        let identity = ipc::request(&endpoint, &server, &serde_json::json!({
            "version": 1, "operation": "introspect", "credential": token,
        })).await.unwrap();
        let reference = ipc::request(&endpoint, &server, &serde_json::json!({
            "version": 1, "operation": "tool-reference", "credential": token,
            "reference": {"tool_name": "docs_create", "ref_kind": "google_doc",
                "ref_id": format!("doc-{role}"), "label": role},
        })).await.unwrap();
        std::fs::write(results.join(&role), serde_json::to_vec(&serde_json::json!({
            "identity": identity["active"], "reference": reference["active"],
        })).unwrap()).unwrap();
        let next = match role.as_str() { "root" => Some("child"), "child" => Some("grandchild"), _ => None };
        if let Some(next) = next {
            let mut child = command(next, &endpoint, &server, &token, &results).spawn().unwrap();
            assert!(tokio::time::timeout(Duration::from_secs(15), child.wait()).await.unwrap().unwrap().success());
        }
    });
    if role == "root" || role == "member-root" {
        std::fs::write(results.join("ready"), b"ready").unwrap();
        // Keep the bound root alive while the unrelated token holder is tested.
        let mut finish = String::new();
        assert!(std::io::stdin().read_line(&mut finish).unwrap() > 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_tree_allows_root_child_grandchild_and_denies_same_user_token_thief() {
    // A short home also fits macOS's 104-byte sockaddr_un path budget.
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let results = tempfile::tempdir().unwrap();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let listener = start_listener_with(home.path(), registry.clone()).await.unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("session-1", "alice").await.unwrap();
    let lease = registry.issue(super::tests::record(), 60).unwrap();
    let endpoint = lease.identity_endpoint.as_ref().unwrap();
    let mut root = command("root", endpoint, &lease.identity_server, lease.credential.expose(), results.path()).spawn().unwrap();
    lease.binding.bind_spawn(RootProcess::capture(root.id().unwrap()).unwrap()).unwrap();
    root.stdin.as_mut().unwrap().write_all(b"go\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !results.path().join("ready").exists() {
            assert!(root.try_wait().unwrap().is_none(), "fixture root exited early");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    for role in ["root", "child", "grandchild"] {
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(results.path().join(role)).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"identity": true, "reference": true}), "{role}");
    }
    // Spawned by the test parent, not by root. Same account, exact same token/endpoint.
    let mut thief = command("outsider", endpoint, &lease.identity_server, lease.credential.expose(), results.path()).spawn().unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(10), thief.wait()).await.unwrap().unwrap().success());
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(results.path().join("outsider")).unwrap()).unwrap();
    assert_eq!(value, serde_json::json!({"identity": false, "reference": false}));
    let references = sessions.tool_refs_context("session-1").await.unwrap();
    assert!(!references.contains("doc-outsider"));
    assert!(references.contains("doc-grandchild"));
    root.stdin.as_mut().unwrap().write_all(b"finish\n").await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(5), root.wait()).await.unwrap().unwrap().success());
    assert!(lease.binding.root().is_none());
    drop(listener);
}

#[cfg(unix)]
type ClientStream = tokio::net::UnixStream;
#[cfg(windows)]
type ClientStream = tokio::net::windows::named_pipe::NamedPipeClient;

async fn connect(endpoint: &str) -> ClientStream {
    let path = ipc::endpoint_path(endpoint).unwrap();
    #[cfg(unix)]
    { tokio::net::UnixStream::connect(path).await.unwrap() }
    #[cfg(windows)]
    {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
                    Ok(stream) => break stream,
                    Err(e) if e.raw_os_error() == Some(231) => tokio::time::sleep(Duration::from_millis(10)).await,
                    Err(e) => panic!("local pipe connect failed: {e}"),
                }
            }
        }).await.unwrap()
    }
}

#[tokio::test]
async fn ipc_rejects_http_oversize_and_slow_frames_and_closes_after_one_request() {
    use tokio::io::AsyncReadExt;
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let _listener = start_listener_with(home.path(), registry.clone()).await.unwrap();
    let lease = registry.issue(super::tests::record(), 60).unwrap();
    lease.binding.bind_spawn(RootProcess::capture(std::process::id()).unwrap()).unwrap();
    let endpoint = lease.identity_endpoint.as_ref().unwrap();
    for header in [((ipc::MAX_REQUEST + 1) as u32).to_be_bytes(), *b"POST"] {
        let mut stream = connect(endpoint).await;
        stream.write_all(&header).await.unwrap();
        let response = ipc::read_frame(&mut stream, ipc::MAX_RESPONSE).await.unwrap();
        assert_eq!(response, serde_json::json!({"active": false}));
        stream.write_u8(1).await.unwrap();
    }
    let mut stream = connect(endpoint).await;
    let request = serde_json::json!({"version": 1, "operation": "introspect", "credential": lease.credential.expose()});
    ipc::write_frame(&mut stream, &request, ipc::MAX_REQUEST).await.unwrap();
    assert_eq!(ipc::read_frame(&mut stream, ipc::MAX_RESPONSE).await.unwrap()["active"], true);
    stream.write_u8(1).await.unwrap();
    let _ = ipc::write_frame(&mut stream, &request, ipc::MAX_REQUEST).await;
    assert!(tokio::time::timeout(Duration::from_secs(5), ipc::read_frame(&mut stream, ipc::MAX_RESPONSE))
        .await.unwrap().is_err());
    let mut slow = connect(endpoint).await;
    slow.write_u32(100).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(5), slow.read_u8()).await.unwrap().is_err());
}

// The attacker is a separate native process under the same OS account.
async fn fake_server(endpoint: &str, results: &Path) {
    use tokio::io::AsyncReadExt;
    let path = ipc::endpoint_path(endpoint).unwrap();
    #[cfg(unix)]
    let listener = {
        let directory = Path::new(path).parent().unwrap();
        std::fs::rename(directory, directory.with_extension("retired")).unwrap();
        std::fs::create_dir(directory).unwrap();
        tokio::net::UnixListener::bind(path).unwrap()
    };
    #[cfg(windows)]
    let mut stream = super::windows::create(path, true).unwrap();
    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        #[cfg(unix)]
        let mut stream = {
            std::fs::write(results.join("fake-ready"), b"ready").unwrap();
            listener.accept().await.unwrap().0
        };
        #[cfg(windows)]
        {
            let mut connect = Box::pin(stream.connect());
            let mut announced = false;
            std::future::poll_fn(|cx| {
                // Queue ConnectNamedPipe before allowing the client to connect/close.
                let result = std::future::Future::poll(connect.as_mut(), cx);
                if !announced {
                    std::fs::write(results.join("fake-ready"), b"ready").unwrap();
                    announced = true;
                }
                result
            }).await.unwrap();
        }
        let result = stream.read_to_end(&mut received).await;
        if let Err(error) = result {
            assert!(matches!(error.kind(), std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset));
        }
    }).await.unwrap();
    // Stronger than searching for the token: not even a frame header may escape.
    assert!(received.is_empty(), "fake server received credential frame bytes");
    std::fs::write(results.join("fake-bytes"), received).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legitimate_descendant_refuses_replaced_socket_or_impersonated_pipe_without_sending() {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let results = tempfile::tempdir().unwrap();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let _listener = start_listener_with(home.path(), registry.clone()).await.unwrap();
    let lease = registry.issue(super::tests::record(), 60).unwrap();
    #[cfg(unix)]
    let endpoint = lease.identity_endpoint.as_ref().unwrap().clone();
    #[cfg(windows)]
    let endpoint = format!(r"pipe:v1:\\.\pipe\duduclaw-identity-{}", uuid::Uuid::new_v4().simple());
    let mut client = command("redirected-client", &endpoint, &lease.identity_server,
        lease.credential.expose(), results.path()).spawn().unwrap();
    lease.binding.bind_spawn(RootProcess::capture(client.id().unwrap()).unwrap()).unwrap();
    let mut fake = command("fake-server", &endpoint, &lease.identity_server, "", results.path()).spawn().unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !results.path().join("fake-ready").exists() {
            assert!(fake.try_wait().unwrap().is_none(), "fake server exited early");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    client.stdin.as_mut().unwrap().write_all(b"go\n").await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(10), client.wait()).await.unwrap().unwrap().success());
    assert!(tokio::time::timeout(Duration::from_secs(10), fake.wait()).await.unwrap().unwrap().success());
    assert!(results.path().join("refused").exists());
    assert!(std::fs::read(results.path().join("fake-bytes")).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_route_delivers_only_to_exact_bridge_not_native_descendant_or_sibling() {
    let fixture = crate::remote_mcp::member_credential::tests::fixture();
    let Principal::Human { user_id } = fixture.run.principal.clone() else { panic!() };
    let home = fixture.home;
    let results = tempfile::tempdir().unwrap();
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let _listener = start_listener_with(home.path(), registry.clone()).await.unwrap();
    let lease = registry.issue(fixture.run, 60).unwrap();
    let endpoint = lease.identity_endpoint.as_ref().unwrap();
    let mut cmd = command("member-root", endpoint, &lease.identity_server, lease.credential.expose(), results.path());
    cmd.env("DUDUCLAW_FIXTURE_HOME", home.path());
    let mut child = cmd.spawn().unwrap();
    lease.binding.bind_spawn(RootProcess::capture(child.id().unwrap()).unwrap()).unwrap();
    let binding = SpawnBinding::pending(Instant::now() + Duration::from_secs(60));
    binding.bind_spawn(RootProcess::capture(child.id().unwrap()).unwrap()).unwrap();
    let (capability, _cap_guard) = registry.bridge_capability(lease.hash, binding, "service").unwrap();
    ipc::write_frame(child.stdin.as_mut().unwrap(), &serde_json::json!({"credential":capability.expose()}), ipc::MAX_REQUEST).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !results.path().join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    assert_eq!(std::fs::read(results.path().join("member-root")).unwrap(), b"yes");
    assert_eq!(std::fs::read(results.path().join("member-descendant")).unwrap(), b"no");
    let mut thief = command("member-outsider", endpoint, &lease.identity_server, capability.expose(), results.path());
    thief.env("DUDUCLAW_FIXTURE_HOME", home.path());
    assert!(tokio::time::timeout(Duration::from_secs(10), thief.status()).await.unwrap().unwrap().success());
    assert_eq!(std::fs::read(results.path().join("member-outsider")).unwrap(), b"no");
    let write_home = home.path().to_owned();
    tokio::task::spawn_blocking(move || duduclaw_core::company_tools::store::write(&write_home,
        |w| w.set_consent(&user_id, "service", "worker", None))).await.unwrap().unwrap();
    child.stdin.as_mut().unwrap().write_all(b"retry\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !results.path().join("member-revoked").exists() {
            assert!(child.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    child.stdin.as_mut().unwrap().write_all(b"finish\n").await.unwrap();
    assert!(child.wait().await.unwrap().success());
}
