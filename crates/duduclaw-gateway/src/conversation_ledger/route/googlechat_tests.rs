use super::*;
use crate::{
    agent_channels::e2e_gchat_tests as chat,
    approval::{
        ApprovalBroker, ApprovalStatus, DecisionContext, TrustedReplyTarget,
        action_grant::{ACTION_GRANT_KEY, ActionGrant},
    },
    channel_routes::InboundRoute,
};
use duduclaw_auth::{AccessLevel, UserDb, UserRole};
use duduclaw_knowledge::requester::RequesterIdentity;
use std::sync::OnceLock;

const SPACE: &str = "spaces/Ledger";
const THREAD: &str = "spaces/Ledger/threads/Exact";
const SENDER: &str = "users/42";
const BODY: &str = "synthetic ledger body";

struct Fixture {
    home: tempfile::TempDir,
    state: Arc<RouteState>,
    ctx: Arc<crate::channel_reply::ReplyContext>,
    fake: chat::Fake,
    broker: ApprovalBroker,
    user: String,
    audit_user: Option<String>,
    email: String,
    session: String,
    _registration: (
        crate::turn_context::TurnGuard,
        crate::knowledge::turn_requesters::RequesterGuard,
    ),
    _runner: crate::runtime_dispatch::testing::RegistryGuard,
    route: InboundRoute,
    request: Request,
    key: String,
    token: String,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_auditor(false).await
    }

    async fn with_auditor(setup_audit: bool) -> Self {
        let (home, ctx, runner, _) = crate::channel_reply::entry_gate_test_helpers::owned_channel(
            duduclaw_core::types::RuntimeType::Codex,
        )
        .await;
        let ctx = Arc::new(ctx);
        let fake = chat::start_fake().await;
        chat::echo_confirmation_thread(&fake);
        let email = format!("ledger-{}@test.invalid", uuid::Uuid::new_v4().simple());
        let app = chat::service_account(&fake, &email);
        let path = home.path().join("agents/worker/agent.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        let app = chat::googlechat_section(home.path(), "123456789", &app);
        std::fs::write(&path, format!(
            "{config}\n[capabilities]\nallowed_tools=['mcp__duduclaw__*']\nrecipients=['googlechat:{SPACE}']\n{app}"
        )).unwrap();
        let path = home.path().join("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{config}\n[security]\nrecipient_guard='ask'\negress_guard='off'\n[takeover]\nenabled=true\nduration_minutes=10\n")).unwrap();

        let users = UserDb::new(&home.path().join("users.db")).unwrap();
        let person = users
            .create_user(
                "ledger-route@example.test",
                "Reviewer",
                "Synthetic-234567",
                UserRole::Admin,
            )
            .unwrap();
        users
            .bind_channel_identity(&person.id, "googlechat", SENDER, true)
            .unwrap();
        users
            .bind_agent(&person.id, "worker", AccessLevel::Operator)
            .unwrap();
        users.record_googlechat_dm(&email, SPACE, SENDER).unwrap();
        let conversation = format!("googlechat:{SPACE}:thread:{THREAD}");
        let audit_user = setup_audit.then(|| {
            users
                .create_user(
                    "ledger-auditor@example.test",
                    "Audit admin",
                    "Synthetic-234568",
                    UserRole::Admin,
                )
                .unwrap()
                .id
        });
        let other = format!("googlechat:{SPACE}:thread:{}", audit_tests::OTHER_THREAD);
        let mut bindings = vec![(
            "googlechat",
            email.as_str(),
            conversation.as_str(),
            SENDER,
            person.id.as_str(),
            "worker",
        )];
        if setup_audit {
            bindings.push(("googlechat", &email, &other, SENDER, &person.id, "worker"));
        }
        let (plan, hash) =
            crate::channel_routes::fixture_plan(home.path(), "ledger-fixture", &bindings);
        crate::channel_routes::apply(home.path(), &plan, &hash).unwrap();
        let route = crate::channel_routes::admit(&ctx, "googlechat", &email, &conversation, SENDER)
            .await
            .unwrap();
        if setup_audit {
            let sibling = crate::channel_routes::admit(&ctx, "googlechat", &email, &other, SENDER)
                .await
                .unwrap();
            sibling.open_turn_session(&ctx, &other).await.unwrap();
        }
        let row = route.open_turn_session(&ctx, &conversation).await.unwrap();
        let session = row.id;
        let turn = uuid::Uuid::new_v4().to_string();
        let requester = RequesterIdentity::ChannelUser {
            user_id: Some(person.id.clone()),
            channel: "googlechat".into(),
            sender: SENDER.into(),
            chat: conversation.clone(),
            attested_private: true,
        };
        let request_registration =
            crate::knowledge::turn_requesters::register("worker", &turn, requester.clone())
                .unwrap();
        let trusted = TrustedReplyTarget::new(
            DecisionContext {
                channel: "googlechat".into(),
                account_id: email.clone(),
                conversation_id: format!("{SPACE}:{THREAD}"),
                principal_id: SENDER.into(),
            },
            "synthetic-inbound-token".into(),
            SPACE.into(),
            Some(THREAD.into()),
        )
        .unwrap()
        .with_chat_type(Some("jwt_http_dm"));
        let app = crate::googlechat_agents::agent_creds(home.path(), "worker")
            .await
            .unwrap();
        let mut event = chat::message_event(SPACE, "synthetic prompt");
        event["message"]["thread"]["name"] = json!(THREAD);
        let reply_registration = crate::googlechat::with_ledger_turn_app_fixture(
            app,
            event,
            crate::approval::scope_trusted_reply(
                Ok(trusted),
                crate::channel_routes::scope(
                    Some(route.clone()),
                    crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(
                        requester,
                        duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(
                            Some(session.clone()),
                            crate::channel_reply::OUTBOUND_TURN_GENERATION.scope(
                                Arc::new(OnceLock::from(row.created_at)),
                                async {
                                    crate::turn_context::register("worker", &turn, &conversation)
                                        .unwrap()
                                },
                            ),
                        ),
                    ),
                ),
            ),
        )
        .await;
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let arguments = json!({"channel":"googlechat","chat_id":SPACE,"text":BODY});
        let mut payload = json!({"name":"send_message","arguments":arguments,
            "egress_guard":{"sources":[],"recipient_guard":"outside_allowed_recipients"}});
        payload[ACTION_GRANT_KEY] =
            ActionGrant::build("worker", "send_message", &payload).to_json();
        let approval = crate::on_behalf_of::scope_first(
            Some(format!("user:{}", person.id)),
            crate::approval::scope_turn(
                &session,
                &turn,
                broker.request("worker", "mcp_call", "send", payload, 300),
            ),
        )
        .await
        .unwrap();
        let admin = users.live_user_context(&person.id).unwrap().unwrap();
        broker
            .decide_egress_dashboard(&approval, &admin, true)
            .await
            .unwrap();
        let request = Request {
            op: "send_message".into(),
            arguments,
            turn_id: Some(turn),
            approval_id: Some(approval.as_str().to_owned()),
        };
        let identity = duduclaw_core::ensure_identity_key(home.path()).unwrap();
        let key = crate::mcp_internal_key::ensure_internal_mcp_key_for_gateway(
            home.path(),
            "127.0.0.1:18789".parse().unwrap(),
            true,
            None,
        )
        .unwrap();
        let token = duduclaw_core::mint_identity_token(&identity, "worker");
        let state = Arc::new(RouteState {
            home: home.path().to_owned(),
            reply: Some(ctx.clone()),
            registry: ctx.registry.clone(),
            replay: ReplayGuard::default(),
            rate: RateLimiter::default(),
            http: reqwest::Client::new(),
        });
        Self {
            home,
            state,
            ctx,
            fake,
            broker,
            user: person.id,
            audit_user,
            email,
            session,
            _registration: (reply_registration, request_registration),
            _runner: runner,
            route,
            request,
            key: key.to_string(),
            token,
        }
    }

    async fn submit(&self, request: &Request) -> Value {
        let body = serde_json::to_vec(request).unwrap();
        let timestamp = chrono::Utc::now().timestamp().to_string();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let signature = duduclaw_core::internal_request_signature(
            self.key.as_bytes(),
            "worker",
            &self.token,
            &timestamp,
            &nonce,
            &body,
        );
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (auth::AGENT_ID_HEADER, "worker"),
            (auth::TIMESTAMP_HEADER, &timestamp),
            (auth::NONCE_HEADER, &nonce),
            (auth::SIGNATURE_HEADER, &signature),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        let response = handle(
            State(self.state.clone()),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            headers,
            Bytes::from(body),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn receipt(&self) -> (String, Option<String>) {
        let db = rusqlite::Connection::open(
            self.home
                .path()
                .join(".google-authority/googlechat-ledger-receipts.db"),
        )
        .unwrap();
        db.query_row(
            "SELECT request_id,provider_receipt FROM googlechat_ledger_receipts_v1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    async fn take_over(&self) {
        crate::session::routed_takeover::with_event(
            Some("provider-human-message".into()),
            crate::session::routed_takeover::intercept(&self.ctx, &self.route, "owner takeover"),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            !crate::session::routed_takeover::allows_ordinary(self.home.path(), &self.route,).await
        );
    }

    async fn approved(&self) -> crate::approval::ApprovalRecord {
        let id = crate::approval::ApprovalId::from(self.request.approval_id.clone().unwrap());
        self.broker.get(&id).await.unwrap().unwrap()
    }
}

#[tokio::test]
async fn exact_googlechat_ledger_delivery_is_confirmed_once() {
    let f = Fixture::new().await;
    let original = f.approved().await;
    assert_eq!(f.submit(&f.request).await["ok"], true);
    let calls = chat::chat_calls(&f.fake);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "POST");
    assert_eq!(calls[0].1, format!("/{SPACE}/messages"));
    assert_eq!(calls[0].2, format!("Bearer tok-{}", f.email));
    assert_eq!(calls[0].3["thread"]["name"], THREAD);
    assert_eq!(calls[0].3["text"], BODY);
    assert_eq!(calls[0].3["markupSyntax"], crate::googlechat::GOOGLE_CHAT_MARKUP_SYNTAX_CHAT);
    let (request, receipt) = f.receipt();
    assert_eq!(request, original.id.as_str());
    let receipt = receipt.unwrap();
    assert!(receipt.starts_with(&format!("{SPACE}/messages/client-")));
    assert_eq!(f.approved().await.expires_at(), original.expires_at());
    assert_eq!(f.approved().await.status, ApprovalStatus::Invalidated);

    assert_eq!(f.submit(&f.request).await["ok"], false);
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
    let read = Request {
        op: "read_receipt".into(),
        arguments: json!({"request_id":request}),
        turn_id: None,
        approval_id: None,
    };
    let denied = f.submit(&read).await;
    assert_eq!(denied["ok"], false);
    assert!(!denied.to_string().contains(&receipt));
}

#[tokio::test]
async fn exact_googlechat_ledger_refuses_foreign_turn_and_revoked_route() {
    let f = Fixture::new().await;
    let original = f.approved().await;
    let other = Request {
        op: "send_message".into(),
        arguments: f.request.arguments.clone(),
        turn_id: Some("other-turn".into()),
        approval_id: f.request.approval_id.clone(),
    };
    assert_eq!(f.submit(&other).await["not_dispatched"], true);
    assert!(chat::chat_calls(&f.fake).is_empty());
    {
        let _foreign = crate::knowledge::turn_requesters::register(
            "worker",
            f.request.turn_id.as_deref().unwrap(),
            RequesterIdentity::ChannelUser {
                user_id: Some("foreign-user".into()),
                channel: "googlechat".into(),
                sender: "users/43".into(),
                chat: SPACE.into(),
                attested_private: true,
            },
        )
        .unwrap();
        assert_eq!(f.submit(&f.request).await["not_dispatched"], true);
        assert!(chat::chat_calls(&f.fake).is_empty());
    }
    let gate = chat::gate_chat_token(&f.fake);
    let revoke = async {
        chat::chat_token_started(&f.fake).await;
        UserDb::new(&f.home.path().join("users.db"))
            .unwrap()
            .bind_channel_identity(&f.user, "googlechat", SENDER, false)
            .unwrap();
        gate.add_permits(1);
    };
    let (denied, ()) = tokio::join!(f.submit(&f.request), revoke);
    assert_eq!(denied["ok"], false);
    assert!(chat::chat_calls(&f.fake).is_empty());
    let current = f.approved().await;
    assert_eq!(current.status, ApprovalStatus::Approved);
    assert_eq!(current.expires_at(), original.expires_at());
}

#[tokio::test]
async fn exact_googlechat_ledger_preserves_unspent_approval_during_takeover() {
    let f = Fixture::new().await;
    let original = f.approved().await;
    f.take_over().await;
    let denied = f.submit(&f.request).await;
    assert_eq!(denied["ok"], false);
    assert_eq!(denied["not_dispatched"], true);
    assert!(chat::chat_calls(&f.fake).is_empty());
    let approved = f.approved().await;
    assert_eq!(approved.status, ApprovalStatus::Approved);
    assert_eq!(approved.expires_at(), original.expires_at());
}

#[tokio::test]
async fn exact_googlechat_ledger_retains_confirmation_across_takeover() {
    let f = Fixture::new().await;
    let gate = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
    let take_over = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), gate.0.notified())
            .await
            .unwrap();
        f.take_over().await;
        gate.1.notify_one();
    };
    let (response, ()) = tokio::join!(
        routed::AFTER_CONFIRM.scope(gate.clone(), f.submit(&f.request)),
        take_over,
    );
    assert_eq!(response["ok"], true);
    assert!(f.receipt().1.is_some());
    let messages = f
        .ctx
        .session_manager
        .get_messages(&f.session)
        .await
        .unwrap();
    assert_eq!(
        messages.len(),
        1,
        "only the verified human takeover writes history"
    );
    assert_eq!(messages[0].role, "user");
    assert_eq!(f.submit(&f.request).await["ok"], false);
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
}

#[tokio::test]
async fn exact_googlechat_ledger_never_retries_unknown_provider_outcome() {
    let f = Fixture::new().await;
    chat::placeholder_post_behavior(&f.fake, None, true);
    let result = f.submit(&f.request).await;
    assert_eq!(result["ok"], false);
    assert_eq!(result["not_dispatched"], false);
    assert_eq!(f.receipt().1, None);
    assert_eq!(f.submit(&f.request).await["ok"], false);
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
}

#[path = "receipt_audit_tests.rs"]
mod audit_tests;
