// These frames use the real Dashboard JWT and socket dispatcher. The journal
// row is local synthetic data; no provider or ledger send is invoked.
use std::path::Path;

const RECEIPT_METHOD: &str = "conversation_receipts.get";
const AUDIT_GRANT_METHOD: &str = "conversation_receipts.audit_grant.set";
const AUDIT_ACCOUNT: &str = "offline-chat@example.test";
const AUDIT_SPACE: &str = "spaces/LocalAudit";
const AUDIT_THREAD: &str = "spaces/LocalAudit/threads/Exact";
const AUDIT_SENDER: &str = "users/42";
const AUDIT_REQUEST: &str = "local-receipt-handoff";
const AUDIT_RECEIPT: &str = "spaces/LocalAudit/messages/client-local";

struct ReceiptSocket {
    socket: MfaSocket,
    ctx: Arc<crate::channel_reply::ReplyContext>,
    route: crate::channel_routes::InboundRoute,
    expiry: chrono::DateTime<chrono::Utc>,
    login_session: String,
    other_admin: Option<MfaSocket>,
}

impl ReceiptSocket {
    async fn new() -> Self {
        Self::with_other_admin(false).await
    }

    async fn with_other_admin(create_other: bool) -> Self {
        let (home, ctx, runner, _) = crate::channel_reply::entry_gate_test_helpers::owned_channel(
            duduclaw_core::types::RuntimeType::Codex,
        )
        .await;
        // Turn handling is out of scope for this test.
        drop(runner);
        let config = home.path().join("config.toml");
        let original = std::fs::read_to_string(&config).unwrap();
        std::fs::write(config, format!("{original}\n[auth]\nmfa_enforced=false\n")).unwrap();
        let ctx = Arc::new(ctx);
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db
            .create_user(
                "ledger-socket@example.test",
                "Receipt audit",
                "offline-socket-password",
                duduclaw_auth::UserRole::Admin,
            )
            .unwrap();
        let other_admin = create_other.then(|| {
            db.create_user(
                "other-auditor@example.test",
                "Other admin",
                "offline-other-audit-password",
                duduclaw_auth::UserRole::Admin,
            )
            .unwrap()
        });
        db.bind_channel_identity(&user.id, "googlechat", AUDIT_SENDER, true)
            .unwrap();
        db.bind_agent(&user.id, "worker", duduclaw_auth::AccessLevel::Operator)
            .unwrap();
        db.record_googlechat_dm(AUDIT_ACCOUNT, AUDIT_SPACE, AUDIT_SENDER)
            .unwrap();
        let address = format!("googlechat:{AUDIT_SPACE}:thread:{AUDIT_THREAD}");
        let (plan, hash) = crate::channel_routes::fixture_plan(
            home.path(),
            "socket-audit",
            &[(
                "googlechat",
                AUDIT_ACCOUNT,
                &address,
                AUDIT_SENDER,
                &user.id,
                "worker",
            )],
        );
        crate::channel_routes::apply(home.path(), &plan, &hash).unwrap();
        let route =
            crate::channel_routes::admit(&ctx, "googlechat", AUDIT_ACCOUNT, &address, AUDIT_SENDER)
                .await
                .unwrap();
        let row = route.open_turn_session(&ctx, &address).await.unwrap();
        Self::seed(home.path(), &route, &row.created_at);

        let jwt = Arc::new(JwtConfig::new(b"synthetic-receipts-socket-secret-32"));
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_user_db(db.clone(), jwt.clone()).await;
        handler
            .set_edition_override(Some(duduclaw_core::EditionProfile::Enterprise))
            .await;
        handler.set_reply_ctx(ctx.clone()).await;
        let (tx, _) = broadcast::channel(4);
        let (event_tx, _) = broadcast::channel(4);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(handler),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db: db,
            jwt_config: jwt,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.path().to_path_buf(),
                reqwest::Client::new(),
            )),
            home_dir: home.path().to_path_buf(),
        });
        let login_session = uuid::Uuid::new_v4().to_string();
        let (token, _, _) = state
            .user_db
            .remember_create(
                &user.id,
                user.credential_epoch,
                &login_session,
                "receipt socket",
                None,
                1,
                chrono::Utc::now().timestamp(),
                false,
                |row, access, family| {
                    state
                        .jwt_config
                        .issue_access_token_in_session(row, access, Some(family))
                },
            )
            .unwrap();
        let actor = authenticate_jwt(&state, &token).unwrap();
        let socket =
            MfaSocket::connect_credential(Arc::new(home), state, user, json!({"jwt":token}), actor)
                .await;
        // Issuing an API session advances the host authority epoch. Both
        // logins must exist before the receipt grant captures that epoch.
        let other_admin = if let Some(other) = other_admin {
            Some(MfaSocket::connect(socket._home.clone(), socket.state.clone(), other).await)
        } else {
            None
        };
        let expiry = chrono::Utc::now() + chrono::Duration::minutes(5);
        let mut result = Self {
            socket,
            ctx,
            route,
            expiry,
            login_session,
            other_admin,
        };
        let grant = result.grant();
        let reply = result.socket.rpc(AUDIT_GRANT_METHOD, grant).await;
        assert_eq!(reply["ok"], true, "{reply}");
        result
    }

    fn journal(home: &Path) -> crate::fs_safe::sqlite::Connection {
        use crate::conversation_ledger::route::{RECEIPT_DB, RECEIPT_DIRECTORY};
        crate::fs_safe::sqlite::open(&home.join(RECEIPT_DIRECTORY), RECEIPT_DB).unwrap()
    }

    fn seed(home: &Path, route: &crate::channel_routes::InboundRoute, generation: &str) {
        let db = Self::journal(home);
        db.execute_batch(
            "CREATE TABLE googlechat_ledger_receipts_v1 (
                request_id TEXT PRIMARY KEY NOT NULL, session_id TEXT NOT NULL,
                route_owner TEXT NOT NULL, route_stamp TEXT NOT NULL,
                generation TEXT NOT NULL, provider_receipt TEXT
            )",
        )
        .unwrap();
        db.execute(
            "INSERT INTO googlechat_ledger_receipts_v1 VALUES (?1,?2,?3,?4,?5,?6)",
            rusqlite::params![
                AUDIT_REQUEST,
                route.session_id(),
                route.owner_digest(),
                route.stamp(),
                generation,
                AUDIT_RECEIPT
            ],
        )
        .unwrap();
    }

    fn target() -> Value {
        json!({"account": AUDIT_ACCOUNT, "space": AUDIT_SPACE,
            "thread": AUDIT_THREAD, "sender": AUDIT_SENDER})
    }

    fn read() -> Value {
        json!({"route": Self::target(), "request_id": AUDIT_REQUEST})
    }

    fn grant(&self) -> Value {
        json!({"action": "grant", "route": Self::target(),
            "auditor": self.socket.user.id, "expires_at": self.expiry})
    }

    async fn pause_after_queue(&mut self) -> tokio::sync::oneshot::Sender<()> {
        let (entered, queued) = tokio::sync::oneshot::channel();
        let (resume, release) = tokio::sync::oneshot::channel();
        *self.socket.probe.receipt_pause.lock().unwrap() = Some((entered, release));
        self.socket.client.send(ClientMessage::Text(json!({
            "type": "req", "id": RECEIPT_METHOD, "method": RECEIPT_METHOD, "params": Self::read(),
        }).to_string().into())).await.unwrap();
        assert!(
            tokio::time::timeout(SOCKET_FRAME_DEADLINE, queued)
                .await
                .unwrap()
                .unwrap(),
            "the normal dispatcher must have prepared this receipt before the pause"
        );
        resume
    }

    async fn denied(&mut self, resume: tokio::sync::oneshot::Sender<()>) {
        resume.send(()).unwrap();
        let reply = next_json(&mut self.socket.client).await;
        assert_eq!(reply["id"], RECEIPT_METHOD);
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["error"], "Receipt audit unavailable for this route");
        assert!(reply["payload"].is_null());
        assert!(!reply.to_string().contains(AUDIT_RECEIPT));
        self.unchanged_receipt().await;
    }

    async fn unchanged_receipt(&self) {
        assert!(
            self.ctx
                .session_manager
                .get_messages(&self.route.session_id())
                .await
                .unwrap()
                .is_empty()
        );
        let journal = Self::journal(&self.socket.state.home_dir);
        let (count, receipt): (i64, String) = journal
            .query_row(
                "SELECT count(*),provider_receipt FROM googlechat_ledger_receipts_v1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((count, receipt.as_str()), (1, AUDIT_RECEIPT));
    }

    async fn confirmed(&mut self) {
        let value = self.socket.rpc(RECEIPT_METHOD, Self::read()).await;
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(
            value["payload"],
            json!({"request_id": AUDIT_REQUEST,
            "delivery": {"status": "confirmed", "provider_receipt": AUDIT_RECEIPT}})
        );
    }
}

#[tokio::test]
async fn receipt_socket_rechecks_queued_grant_and_refuses_reissued_grant() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    fixture.confirmed().await;
    let resume = fixture.pause_after_queue().await;
    let mut admin = fixture.socket.other_connection().await;
    let revoke = json!({"action": "revoke", "route": ReceiptSocket::target(),
        "auditor": fixture.socket.user.id});
    assert_eq!(
        admin.rpc(AUDIT_GRANT_METHOD, revoke.clone()).await["ok"],
        true
    );
    fixture.denied(resume).await;

    assert_eq!(
        admin.rpc(AUDIT_GRANT_METHOD, fixture.grant()).await["ok"],
        true
    );
    let resume = fixture.pause_after_queue().await;
    assert_eq!(admin.rpc(AUDIT_GRANT_METHOD, revoke).await["ok"], true);
    assert_eq!(
        admin.rpc(AUDIT_GRANT_METHOD, fixture.grant()).await["ok"],
        true
    );
    fixture.denied(resume).await;
    fixture.confirmed().await;
}

#[tokio::test]
async fn receipt_socket_rechecks_grant_expiry_after_queue() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    fixture.confirmed().await;
    let resume = fixture.pause_after_queue().await;
    // Place the synthetic grant past its cutoff without a wall-clock sleep.
    ReceiptSocket::journal(&fixture.socket.state.home_dir)
        .execute(
            "UPDATE googlechat_ledger_audit_grants_v1 SET expires_ms=0 WHERE auditor=?1",
            [&fixture.socket.user.id],
        )
        .unwrap();
    fixture.denied(resume).await;
}

#[tokio::test]
async fn receipt_socket_rechecks_local_session_generation_after_queue() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    fixture.confirmed().await;
    let session = fixture.route.session_id();
    let old_generation = fixture
        .ctx
        .session_manager
        .turn_generation(&session)
        .await
        .unwrap()
        .unwrap();
    let resume = fixture.pause_after_queue().await;
    fixture
        .ctx
        .session_manager
        .clear_routed_history(
            &fixture.socket.state.home_dir,
            &fixture.route,
            &fixture.route.session_id(),
            false,
            false,
            || Ok(()),
        )
        .await
        .unwrap()
        .unwrap();
    let new_session = fixture
        .route
        .open_turn_session(&fixture.ctx, &session)
        .await
        .unwrap();
    assert_ne!(new_session.created_at, old_generation);
    fixture.denied(resume).await;
}

#[tokio::test]
async fn receipt_socket_rechecks_remembered_login_after_queue() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    fixture.confirmed().await;
    let resume = fixture.pause_after_queue().await;
    fixture
        .socket
        .state
        .user_db
        .remember_revoke(&fixture.socket.user.id, Some(&fixture.login_session))
        .unwrap();
    fixture.denied(resume).await;
}

#[tokio::test]
async fn receipt_socket_other_current_admin_cannot_use_the_granted_principal() {
    let mut fixture = Box::pin(ReceiptSocket::with_other_admin(true)).await;
    fixture.confirmed().await;
    let mut other = fixture.other_admin.take().unwrap();
    assert!(other.ctx.is_admin());
    assert_ne!(other.ctx.user_id, fixture.socket.ctx.user_id);
    let denied = other.rpc(RECEIPT_METHOD, ReceiptSocket::read()).await;
    assert_eq!(denied["ok"], false);
    assert_eq!(denied["error"], "Receipt audit unavailable for this route");
    assert!(denied["payload"].is_null());
    assert!(!denied.to_string().contains(AUDIT_RECEIPT));
    fixture.confirmed().await;
    fixture.unchanged_receipt().await;
}

#[tokio::test]
async fn receipt_socket_legacy_grant_is_read_only_until_normal_reissue() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    let journal = ReceiptSocket::journal(&fixture.socket.state.home_dir);
    journal
        .execute_batch("ALTER TABLE googlechat_ledger_audit_grants_v1 DROP COLUMN grant_revision")
        .unwrap();
    let has_revision = |conn: &crate::fs_safe::sqlite::Connection| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('googlechat_ledger_audit_grants_v1')
             WHERE name='grant_revision')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    };
    fixture.confirmed().await;
    assert!(
        !has_revision(&journal),
        "lookup must not migrate legacy grants"
    );
    let grant = fixture.grant();
    assert_eq!(
        fixture.socket.rpc(AUDIT_GRANT_METHOD, grant).await["ok"],
        true
    );
    assert!(has_revision(&journal));
    let revision: String = journal
        .query_row(
            "SELECT grant_revision FROM googlechat_ledger_audit_grants_v1 WHERE auditor=?1",
            [&fixture.socket.user.id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(uuid::Uuid::parse_str(&revision).is_ok());
    fixture.confirmed().await;
    fixture.unchanged_receipt().await;
}

// The production receipt-only transport driver is exercised with a local
// scripted sink. No socket timeout or kernel backpressure is manufactured.
mod receipt_transport_fixture {
    use super::{Message, deliver_receipt_socket};
    use futures_util::Sink;
    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll},
        time::Duration,
    };
    use tokio::sync::oneshot;

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct Gate {
        entered: Option<oneshot::Sender<()>>,
        release: oneshot::Receiver<Result<(), ()>>,
    }

    impl Gate {
        fn new() -> (Self, oneshot::Receiver<()>, oneshot::Sender<Result<(), ()>>) {
            let (entered, observe) = oneshot::channel();
            let (proceed, release) = oneshot::channel();
            (
                Self {
                    entered: Some(entered),
                    release,
                },
                observe,
                proceed,
            )
        }

        fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
            }
            Pin::new(&mut self.release)
                .poll(cx)
                .map(|value| value.unwrap_or(Err(())))
        }
    }

    struct FakeSocket {
        ready: Gate,
        flush: Gate,
        fence: Arc<AtomicBool>,
        calls: Log,
        accepts: bool,
    }

    impl Sink<Message> for FakeSocket {
        type Error = ();

        fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
            assert!(!self.fence.load(Ordering::SeqCst));
            self.ready.poll(cx)
        }

        fn start_send(self: Pin<&mut Self>, _message: Message) -> Result<(), ()> {
            assert!(self.fence.load(Ordering::SeqCst));
            self.calls.lock().unwrap().push("start_send");
            if self.accepts { Ok(()) } else { Err(()) }
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
            assert!(!self.fence.load(Ordering::SeqCst));
            self.flush.poll(cx)
        }

        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
            panic!("receipt handoff must not wait on close")
        }
    }

    struct Fence(Arc<AtomicBool>);
    impl Drop for Fence {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn receipt_transport_releases_fence_and_does_not_retry_on_errors() {
        let deadline = Duration::from_secs(5);
        for (ready_ok, accepts, flush_ok) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
            (true, true, true),
        ] {
            let (ready, ready_entered, ready_release) = Gate::new();
            let (flush, flush_entered, flush_release) = Gate::new();
            let fence = Arc::new(AtomicBool::new(false));
            let checked = fence.clone();
            let calls = Arc::new(Mutex::new(Vec::new()));
            let socket = FakeSocket {
                ready,
                flush,
                fence: fence.clone(),
                calls: calls.clone(),
                accepts,
            };
            let delivery = tokio::spawn(deliver_receipt_socket(socket, move |socket| {
                assert!(!checked.swap(true, Ordering::SeqCst));
                let _lease = Fence(checked);
                Pin::new(socket).start_send(Message::Text("synthetic receipt".into()))
            }));
            tokio::time::timeout(deadline, ready_entered)
                .await
                .unwrap()
                .unwrap();
            assert!(!fence.load(Ordering::SeqCst));
            assert!(calls.lock().unwrap().is_empty());
            ready_release
                .send(if ready_ok { Ok(()) } else { Err(()) })
                .unwrap();

            if ready_ok && accepts {
                tokio::time::timeout(deadline, flush_entered)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(!fence.load(Ordering::SeqCst));
                flush_release
                    .send(if flush_ok { Ok(()) } else { Err(()) })
                    .unwrap();
            }
            let outcome = tokio::time::timeout(deadline, delivery)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(outcome.is_ok(), ready_ok && accepts && flush_ok);
            assert!(!fence.load(Ordering::SeqCst));
            let calls = calls.lock().unwrap();
            assert_eq!(
                calls.as_slice(),
                if ready_ok { &["start_send"][..] } else { &[] }
            );
        }
    }
}

#[tokio::test]
async fn receipt_socket_rejects_retired_credential_epoch_after_queue() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    fixture.confirmed().await;
    let resume = fixture.pause_after_queue().await;
    let db = &fixture.socket.state.user_db;
    let user = &fixture.socket.user;
    db.remember_revoke(&user.id, None).unwrap();
    let updated = db.get_user(&user.id).unwrap().unwrap();
    assert_ne!(updated.credential_epoch, user.credential_epoch);
    fixture.denied(resume).await;
}

#[tokio::test]
async fn receipt_socket_rejects_reissued_exact_route_incarnation_after_queue() {
    let mut fixture = Box::pin(ReceiptSocket::new()).await;
    fixture.confirmed().await;
    let resume = fixture.pause_after_queue().await;
    let home = &fixture.socket.state.home_dir;
    let addr = format!("googlechat:{AUDIT_SPACE}:thread:{AUDIT_THREAD}");
    let (plan, digest) = crate::channel_routes::fixture_plan(
        home,
        "socket-audit-rotation",
        &[(
            "googlechat",
            AUDIT_ACCOUNT,
            &addr,
            AUDIT_SENDER,
            &fixture.socket.user.id,
            "worker",
        )],
    );
    crate::channel_routes::apply(home, &plan, &digest).unwrap();
    let current = crate::channel_routes::admit(
        &fixture.ctx,
        "googlechat",
        AUDIT_ACCOUNT,
        &addr,
        AUDIT_SENDER,
    )
    .await
    .unwrap();
    assert_eq!(current.owner_digest(), fixture.route.owner_digest());
    assert_ne!(current.stamp(), fixture.route.stamp());
    assert_ne!(current.session_id(), fixture.route.session_id());
    fixture.denied(resume).await;
}
