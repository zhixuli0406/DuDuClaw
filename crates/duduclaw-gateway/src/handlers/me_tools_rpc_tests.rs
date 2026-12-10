use super::*;
use std::collections::HashMap;
use crate::remote_mcp::{company_store::{self, CompanyDefinition, CompanySecrets, CompanyServerRecord, OAuthClientDefinition},
    member_store::{MemberSecrets, MemberServerRecord}, store::AuthKind};
use zeroize::Zeroizing;

struct Stub { barrier: Arc<TokenBarrier>, base: String, requests: Arc<std::sync::Mutex<Vec<(String, String)>>>, task: tokio::task::JoinHandle<()> }
impl Drop for Stub { fn drop(&mut self) { self.task.abort(); } }
#[derive(Default)]
struct TokenBarrier { hold: std::sync::atomic::AtomicBool, started: tokio::sync::Notify, release: tokio::sync::Notify }
async fn stub() -> Stub {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let barrier = Arc::new(TokenBarrier::default());
    let gate = barrier.clone();
    let (url, calls) = (base.clone(), requests.clone());
    let app = axum::Router::new().fallback(axum::routing::any(move |uri: axum::http::Uri, body: axum::body::Bytes| {
        let (base, calls, gate) = (url.clone(), calls.clone(), gate.clone());
        async move {
            let path = uri.path();
            calls.lock().unwrap().push((path.to_owned(), String::from_utf8_lossy(&body).into_owned()));
            let result = match path {
                "/.well-known/oauth-protected-resource/mcp" | "/.well-known/oauth-protected-resource" => json!({"resource":format!("{base}/mcp"),"authorization_servers":[base],"scopes_supported":["read"]}),
                "/.well-known/oauth-authorization-server" => json!({"issuer":base,"authorization_endpoint":format!("{base}/authorize"),
                    "token_endpoint":format!("{base}/token"),"registration_endpoint":format!("{base}/register"),"revocation_endpoint":format!("{base}/revoke"),
                    "code_challenge_methods_supported":["S256"],"token_endpoint_auth_methods_supported":["none"],"authorization_response_iss_parameter_supported":true}),
                "/register" => json!({"client_id":"fixture-client","token_endpoint_auth_method":"none"}),
                "/token" => {
                    if gate.hold.load(std::sync::atomic::Ordering::SeqCst) {
                        gate.started.notify_one(); gate.release.notified().await;
                    }
                    let fields: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
                    assert_eq!(fields.get("grant_type").map(String::as_str), Some("authorization_code"));
                    assert!(fields.get("code_verifier").is_some_and(|v| v.len() >= 43));
                    assert_eq!(fields.get("resource"), Some(&format!("{base}/mcp")));
                    json!({"access_token":"member-access-fixture","refresh_token":"member-refresh-fixture","token_type":"Bearer","expires_in":3600})
                }
                "/revoke" => json!({}),
                "/mcp" => {
                    let frame: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let result = match frame["method"].as_str().unwrap_or("") {
                        "server/discover" => json!({"resultType":"complete","ttlMs":0,"cacheScope":"private","supportedVersions":[duduclaw_llm::mcp_protocol::MODERN],"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
                        "initialize" => json!({"protocolVersion":frame["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
                        "tools/list" => json!({"tools":[{"name":"lookup","description":"Fixture","inputSchema":{"type":"object"}}]}),
                        _ => json!({}),
                    };
                    json!({"jsonrpc":"2.0","id":frame["id"],"result":result})
                }
                _ => json!({}),
            };
            axum::Json(result)
        }
    }));
    let task = tokio::spawn(async move { axum::serve(socket, app).await.unwrap(); });
    Stub { base, requests, task, barrier }
}
struct Fixture { home: tempfile::TempDir, handler: MethodHandler, db: Arc<UserDb>, alice: UserContext, bob: UserContext, admin: UserContext, session: String }
async fn fixture(stub: &Stub) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent=''\n").unwrap();
    crate::company_tools_migrate::initialize_fixture(home.path(), |_| Ok(())).unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let alice = db.create_user("alice@test.invalid", "Alice", "fixture-password", UserRole::Employee).unwrap();
    let bob = db.create_user("bob@test.invalid", "Bob", "fixture-password", UserRole::Employee).unwrap();
    let admin = db.create_user("admin@test.invalid", "Admin", "fixture-password", UserRole::Admin).unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"company-member-test-signing-secret"))).await;
    let context = |user: &str| { let mut ctx = db.live_user_context(user).unwrap().unwrap(); ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession; ctx };
    let admin = context(&admin.id);
    payload(handler.handle_agents_create_as(json!({"name":"bot","display_name":"Bot"}), Some(&admin)).await);
    db.bind_agent(&alice.id, "bot", AccessLevel::Operator).unwrap();
    db.bind_agent(&bob.id, "bot", AccessLevel::Viewer).unwrap();
    let alice = context(&alice.id); let bob = context(&bob.id);
    seed(home.path(), "crm", &stub.base);
    Fixture { home, handler, db, alice, bob, admin, session:uuid::Uuid::new_v4().to_string() }
}
fn seed(home: &std::path::Path, server: &str, base: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    company_tools::store::write(home, |writer| {
        writer.upsert_source(&company_tools::ToolSource { server:server.into(),kind:SourceKind::Remote,display_name:None,
            enabled:true,auth_mode:AuthMode::Member,default_policy:company_tools::DefaultPolicy::AskAll,origin:company_tools::Origin::Remote,
            added_at:now.clone(),updated_at:now.clone(),added_by:"fixture".into(),updated_by:"fixture".into() })?;
        writer.assign(server, "bot", &now, "fixture")
    }).unwrap();
    company_store::upsert(home, CompanyServerRecord::new(server, AuthMode::Member, AuthKind::Oauth), &CompanySecrets {
        definition:CompanyDefinition { url:Zeroizing::new(format!("{base}/mcp")), headers:vec![], oauth:Some(OAuthClientDefinition {
            issuer:Zeroizing::new(base.into()),token_endpoint:Zeroizing::new(format!("{base}/token")),client_id:Zeroizing::new("fixture-client".into()),
            client_secret:None,token_endpoint_auth:"none".into(),resource:Zeroizing::new(format!("{base}/mcp")),scope:None,
            revocation_endpoint:Some(Zeroizing::new(format!("{base}/revoke"))),redirect_uri:Some(format!("http://localhost:18889{}",flow::CALLBACK_PATH)),
        }) }, ..Default::default()
    }).unwrap();
}
fn payload(frame: WsFrame) -> Value {
    match frame { WsFrame::Response { ok:true,payload:Some(value),.. } => value, other => panic!("expected success: {other:?}") }
}
fn refused(frame: WsFrame) { assert!(matches!(frame, WsFrame::Response {ok:false,..}), "{frame:?}"); }
async fn rpc(f: &Fixture, ctx: &UserContext, method: &str, args: Value) -> WsFrame {
    let value = crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), f.session.clone())),
        f.handler.handle(method, args, ctx)).await;
    let raw = serde_json::to_string(&value).unwrap();
    for secret in ["member-access-fixture", "member-refresh-fixture"] { assert!(!raw.contains(secret)); }
    value
}
async fn start(f: &Fixture) -> Value {
    payload(rpc(f, &f.alice, "me.tools.connect_start", json!({"server":"crm","redirect_origin":"http://localhost:18889"})).await)
}
async fn connect(f: &Fixture, stub: &Stub) {
    let started = start(f).await;
    flow::receive(f.home.path(), started["state"].as_str().unwrap(), "fixture-code", Some(&stub.base)).unwrap();
    payload(rpc(f, &f.alice, "me.tools.connect_finish", json!({"server":"crm","state":started["state"]})).await);
}

#[tokio::test]
async fn connect_only_by_signed_in_self() {
    let s = stub().await; let f = fixture(&s).await;
    refused(f.handler.handle("me.tools.connect_start", json!({"server":"crm"}), &f.alice).await);
    for ctx in [&f.alice, &f.admin] {
        refused(rpc(&f, ctx, "me.tools.connect_start", json!({"server":"crm","user_id":f.alice.user_id,"redirect_origin":"http://localhost:18889"})).await);
    }
    let started = start(&f).await;
    let nonce = started["state"].as_str().unwrap();
    let authorize = url::Url::parse(started["authorize_url"].as_str().unwrap()).unwrap();
    let fields: HashMap<_, _> = authorize.query_pairs().into_owned().collect();
    assert_eq!(fields["code_challenge_method"], "S256");
    assert_eq!(fields["state"], nonce);
    assert!(flow::receive(f.home.path(), nonce, "wrong", Some("https://wrong.invalid")).is_err());
    flow::receive(f.home.path(), nonce, "fixture-code", Some(&s.base)).unwrap();
    refused(rpc(&f, &f.admin, "me.tools.connect_finish", json!({"server":"crm","state":nonce})).await);
    seed(f.home.path(), "other", &s.base);
    refused(rpc(&f, &f.alice, "me.tools.connect_finish", json!({"server":"other","state":nonce})).await);
    let other_session = uuid::Uuid::new_v4().to_string();
    refused(crate::google_personal::DASHBOARD_SESSION.scope(Some((f.alice.user_id.clone(), other_session)),
        f.handler.handle("me.tools.connect_finish", json!({"server":"crm","state":nonce}), &f.alice)).await);
    payload(rpc(&f, &f.alice, "me.tools.connect_finish", json!({"server":"crm","state":nonce})).await);
    refused(rpc(&f, &f.alice, "me.tools.connect_finish", json!({"server":"crm","state":nonce})).await);
    assert!(member_store::get(f.home.path(), &f.admin.user_id, "crm").unwrap().is_none());
    let posted = s.requests.lock().unwrap();
    let exchange = posted.iter().find(|(path, _)| path == "/token").unwrap();
    let form: HashMap<_,_> = url::form_urlencoded::parse(exchange.1.as_bytes()).into_owned().collect();
    assert_eq!(crate::remote_mcp::oauth::pkce_challenge(&form["code_verifier"]), fields["code_challenge"]);
}

#[tokio::test]
async fn member_api_key_refused() {
    let s = stub().await; let f = fixture(&s).await;
    for method in METHODS {
        assert!(super::super::member_contract::member_key_method(method).is_none());
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Employee));
        let mut key = f.alice.clone(); key.origin = duduclaw_auth::acl::ContextOrigin::MemberKey; key.member_key_id = Some("key".into());
        refused(rpc(&f, &key, method, json!({"server":"crm"})).await);
        let mut ai = f.admin.clone(); ai.origin = duduclaw_auth::acl::ContextOrigin::Other;
        refused(rpc(&f, &ai, method, json!({"server":"crm"})).await);
    }
    assert_eq!(super::super::dashboard_scope::minimum_role("me.tools.future"), Some(UserRole::Admin));
}

#[tokio::test]
async fn consent_requires_assignment_and_chat_access() {
    let s = stub().await; let f = fixture(&s).await; connect(&f, &s).await;
    let args = json!({"server":"crm","agent_id":"bot","allowed":true,"confirm_shared_access":true});
    refused(rpc(&f, &f.alice, "me.tools.consents.set", json!({"server":"crm","agent_id":"bot","allowed":true})).await);
    member_store::upsert(f.home.path(), MemberServerRecord::new(&f.bob.user_id,"crm",None), &MemberSecrets {
        access_token:Zeroizing::new("bob-fixture".into()),..Default::default()
    }).unwrap();
    refused(rpc(&f, &f.bob, "me.tools.consents.set", args.clone()).await);
    payload(rpc(&f, &f.alice, "me.tools.consents.set", args.clone()).await);
    assert_eq!(registry(f.home.path()).unwrap().consented_agents(&f.alice.user_id,"crm").unwrap(), vec!["bot"]);
    company_tools::store::write(f.home.path(), |writer| writer.unassign("crm","bot")).unwrap();
    refused(rpc(&f, &f.alice, "me.tools.consents.set", args).await);
    assert!(registry(f.home.path()).unwrap().consented_agents(&f.alice.user_id,"crm").unwrap().is_empty());
}

#[tokio::test]
async fn personal_edition_rejects_me_tools() {
    let s = stub().await; let f = fixture(&s).await;
    f.handler.set_test_edition(Some(duduclaw_core::EditionProfile::Personal)).await;
    for method in METHODS { refused(rpc(&f, &f.alice, method, json!({"server":"crm"})).await); }
}

#[tokio::test]
async fn disconnect_revokes_and_clears_cache() {
    let s = stub().await; let f = fixture(&s).await; connect(&f, &s).await;
    payload(rpc(&f, &f.alice, "me.tools.consents.set", json!({"server":"crm","agent_id":"bot","allowed":true,"confirm_shared_access":true})).await);
    let pending = start(&f).await;
    let result = payload(rpc(&f, &f.alice, "me.tools.disconnect", json!({"server":"crm"})).await);
    assert_eq!(result["provider_revocation"], "accepted");
    assert!(member_store::get(f.home.path(), &f.alice.user_id, "crm").unwrap().is_none());
    assert!(registry(f.home.path()).unwrap().consented_agents(&f.alice.user_id,"crm").unwrap().is_empty());
    assert!(flow::receive(f.home.path(),pending["state"].as_str().unwrap(),"late-code",Some(&s.base)).is_err());
    assert!(s.requests.lock().unwrap().iter().any(|(p,b)| p == "/revoke" && b.contains("member-refresh-fixture")));
    let raw = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    assert!(raw.contains("member_tool_disconnected")); assert!(!raw.contains("member-refresh-fixture"));
}

#[tokio::test]
async fn invalid_redirect_origin_refused_and_paste_bound_to_session() {
    let s = stub().await; let f = fixture(&s).await;
    for origin in ["javascript:alert(1)","https://user:pass@example.com", "https://example.com/?token=x"] {
        refused(rpc(&f, &f.alice, "me.tools.connect_start", json!({"server":"crm","redirect_origin":origin})).await);
    }
    let mut record = company_store::get(f.home.path(),"crm").unwrap().unwrap();
    let mut definition = company_store::load_definition(f.home.path(),"crm").unwrap();
    definition.oauth.as_mut().unwrap().redirect_uri = Some(format!("http://127.0.0.1:18889{}",flow::CALLBACK_PATH));
    record.updated_at = chrono::Utc::now().to_rfc3339();
    company_store::upsert(f.home.path(),record,&CompanySecrets {definition,..Default::default()}).unwrap();
    let begun = payload(rpc(&f,&f.alice,"me.tools.connect_start",json!({"server":"crm","redirect_origin":"http://192.168.1.5:18889"})).await);
    assert_eq!(begun["completion"],"paste");
    let mut callback = url::Url::parse(begun["redirect_uri"].as_str().unwrap()).unwrap();
    callback.query_pairs_mut().append_pair("state",begun["state"].as_str().unwrap()).append_pair("code","pasted-code").append_pair("iss",&s.base);
    refused(rpc(&f,&f.admin,"me.tools.connect_paste",json!({"server":"crm","url":callback.as_str()})).await);
    payload(rpc(&f,&f.alice,"me.tools.connect_paste",json!({"server":"crm","url":callback.as_str()})).await);
}

#[tokio::test]
async fn remote_and_external_add_assign_probe() {
    let s = stub().await; let f = fixture(&s).await;
    let added = payload(rpc(&f,&f.admin,"company_tools.enable",json!({"server":"member-new","kind":"remote",
        "definition":{"url":format!("{}/mcp",s.base),"auth":"oauth"},"redirect_origin":"http://localhost:18889"})).await);
    assert_eq!(added["auth_mode"],"member");
    assert_eq!(s.requests.lock().unwrap().iter().filter(|(p,_)| p == "/register").count(),1);
    let assigned = payload(rpc(&f,&f.admin,"company_tools.assign",json!({"server":"member-new","agent_id":"bot"})).await);
    assert_eq!(assigned["probe"]["ok"],false,"Admin has no personal credential; never borrow Alice's");
    for kind in ["remote","external"] {
        let server = format!("probe-{kind}");
        let definition = if kind == "remote" { json!({"url":format!("{}/mcp",s.base),"auth":"none"}) }
            else { json!({"url":format!("{}/mcp",s.base)}) };
        payload(rpc(&f,&f.admin,"company_tools.enable",json!({"server":server,"kind":kind,"definition":definition})).await);
        let assigned = payload(rpc(&f,&f.admin,"company_tools.assign",json!({"server":server,"agent_id":"bot"})).await);
        assert_eq!(assigned["probe"]["ok"],true,"{kind}: {assigned}");
        assert_eq!(assigned["probe"]["tool_count"],1);
        assert_eq!(registry(f.home.path()).unwrap().snapshot_summary(&server).unwrap().unwrap().1,1);
    }
}

#[tokio::test]
async fn remove_revokes_all_members_at_provider() {
    let s = stub().await; let f = fixture(&s).await; connect(&f,&s).await;
    member_store::upsert(f.home.path(),MemberServerRecord::new(&f.bob.user_id,"crm",None),&MemberSecrets {
        access_token:Zeroizing::new("bob-access-fixture".into()),refresh_token:Some(Zeroizing::new("bob-refresh-fixture".into())),scope:None,
    }).unwrap();
    let pending = start(&f).await;
    let removed = payload(rpc(&f,&f.admin,"company_tools.remove",json!({"server":"crm","confirmed":true})).await);
    assert_eq!(removed["member_provider_revocations"],json!(["accepted","accepted"]));
    assert!(member_store::load_all(f.home.path()).unwrap().is_empty());
    assert!(company_store::get(f.home.path(),"crm").unwrap().is_none());
    assert!(flow::receive(f.home.path(),pending["state"].as_str().unwrap(),"late",Some(&s.base)).is_err());
    assert_eq!(s.requests.lock().unwrap().iter().filter(|(p,_)| p == "/revoke").count(),2);
}

#[tokio::test]
async fn auth_mode_change_cancels_pending_member_callback() {
    let s = stub().await; let f = fixture(&s).await;
    let pending = start(&f).await;
    refused(rpc(&f,&f.admin,"company_tools.set_auth_mode",json!({"server":"crm","auth_mode":"company"})).await);
    payload(rpc(&f,&f.admin,"company_tools.set_auth_mode",json!({"server":"crm","auth_mode":"company","acknowledge_shared_risk":true})).await);
    assert!(flow::receive(f.home.path(),pending["state"].as_str().unwrap(),"late",Some(&s.base)).is_err());
    payload(rpc(&f,&f.admin,"company_tools.set_auth_mode",json!({"server":"crm","auth_mode":"member"})).await);
    assert!(member_store::load_all(f.home.path()).unwrap().is_empty());
}

#[tokio::test]
async fn disconnect_during_exchange_cannot_resurrect_credential() {
    let s = stub().await; let f = fixture(&s).await;
    let begun = start(&f).await;
    let nonce = begun["state"].as_str().unwrap();
    flow::receive(f.home.path(),nonce,"racing-code",Some(&s.base)).unwrap();
    s.barrier.hold.store(true,std::sync::atomic::Ordering::SeqCst);
    let finish = rpc(&f,&f.alice,"me.tools.connect_finish",json!({"server":"crm","state":nonce}));
    let disconnect = async {
        s.barrier.started.notified().await;
        payload(rpc(&f,&f.alice,"me.tools.disconnect",json!({"server":"crm"})).await);
        s.barrier.release.notify_one();
    };
    let (result,()) = tokio::time::timeout(std::time::Duration::from_secs(10),async { tokio::join!(finish,disconnect) }).await.unwrap();
    refused(result);
    assert!(member_store::get(f.home.path(),&f.alice.user_id,"crm").unwrap().is_none());
    assert!(s.requests.lock().unwrap().iter().any(|(p,_)| p == "/revoke"),"unpublished grant is revoked too");
}

#[tokio::test]
async fn credential_epoch_change_rejects_pending_connection() {
    let s = stub().await; let mut f = fixture(&s).await;
    // Password changes retain legacy epoch zero; establish a revocable session
    // through the real credential lifecycle before starting the connection.
    f.db.mfa_operator_reset("alice@test.invalid").unwrap();
    f.alice = f.db.live_user_context(&f.alice.user_id).unwrap().unwrap();
    f.alice.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    assert!(f.alice.credential_epoch > 0);
    let begun = start(&f).await;
    let nonce = begun["state"].as_str().unwrap();
    flow::receive(f.home.path(),nonce,"old-session-code",Some(&s.base)).unwrap();
    f.db.apply_user_update(&f.alice.user_id,&duduclaw_auth::UserUpdate {
        password:Some("changed-fixture-password"),..Default::default()
    }).unwrap();
    assert!(f.db.get_user(&f.alice.user_id).unwrap().unwrap().credential_epoch > f.alice.credential_epoch);
    refused(rpc(&f,&f.alice,"me.tools.connect_finish",json!({"server":"crm","state":nonce})).await);
    assert!(member_store::get(f.home.path(),&f.alice.user_id,"crm").unwrap().is_none());
    assert!(!s.requests.lock().unwrap().iter().any(|(p,_)| p == "/token"));
}
