use super::*;
use crate::{handlers::MethodHandler, protocol::WsFrame};
use duduclaw_auth::{UserContext, UserStatus, acl::ContextOrigin};

pub(super) const OTHER_THREAD: &str = "spaces/Ledger/threads/Other";
const SET: &str = "conversation_receipts.audit_grant.set";
const GET: &str = "conversation_receipts.get";
const LOGIN: &str = "00000000-0000-4000-8000-000000000076";

struct Audit {
    handler: MethodHandler,
    users: Arc<UserDb>,
    admin: UserContext,
    auditor: UserContext,
    route: Value,
    request_id: String,
}

impl Audit {
    async fn new(f: &Fixture) -> Self {
        let handler = MethodHandler::new(f.home.path().to_path_buf()).await;
        handler.set_reply_ctx(f.ctx.clone()).await;
        let users = Arc::new(UserDb::new(&f.home.path().join("users.db")).unwrap());
        handler
            .set_user_db(
                users.clone(),
                Arc::new(duduclaw_auth::JwtConfig::new(
                    b"synthetic-jwt-key-for-audit-tests",
                )),
            )
            .await;
        let live = |id| {
            let mut user = users.live_user_context(id).unwrap().unwrap();
            user.origin = ContextOrigin::DashboardSession;
            user
        };
        let admin = live(&f.user);
        let auditor = live(f.audit_user.as_deref().unwrap());
        Self {
            handler,
            users,
            admin,
            auditor,
            route: json!({"account": f.email, "space": SPACE, "thread": THREAD, "sender": SENDER}),
            request_id: f.request.approval_id.clone().unwrap(),
        }
    }

    async fn rpc(&self, caller: &UserContext, method: &str, payload: Value) -> Option<Value> {
        let expiry = chrono::Utc::now().timestamp() as u64 + 300;
        let reply = crate::mfa::ACCESS_EXPIRY
            .scope(
                Some(expiry),
                crate::google_personal::DASHBOARD_SESSION.scope(
                    Some((caller.user_id.clone(), LOGIN.into())),
                    self.handler.handle(method, payload, caller),
                ),
            )
            .await;
        match reply {
            WsFrame::Response {
                ok: true, payload, ..
            } => payload,
            WsFrame::Response {
                ok: false, payload, ..
            } => {
                assert!(payload.is_none());
                None
            }
            other => panic!("unexpected receipt RPC frame {other:?}"),
        }
    }

    async fn grant(&self, route: Value) -> Option<Value> {
        self.rpc(&self.admin, SET, json!({"action": "grant", "route": route,
            "auditor": self.auditor.user_id, "expires_at": chrono::Utc::now() + chrono::Duration::minutes(5),
        })).await
    }

    async fn read(&self, caller: &UserContext, route: Value) -> Option<Value> {
        self.rpc(
            caller,
            GET,
            json!({"route": route, "request_id": self.request_id}),
        )
        .await
    }
}

fn journal(f: &Fixture) -> crate::fs_safe::sqlite::Connection {
    let name = super::super::RECEIPT_DB;
    let path = crate::fs_safe::sqlite::database_path(
        &f.home.path().join(super::super::RECEIPT_DIRECTORY),
        name,
    );
    crate::fs_safe::sqlite::open_existing(
        path.parent().unwrap(),
        name,
        crate::fs_safe::sqlite::Access::ReadWrite,
    )
    .unwrap()
}

#[tokio::test]
async fn receipt_audit_confirms_only_the_explicit_exact_route_after_takeover() {
    let f = Box::pin(Fixture::with_auditor(true)).await;
    let audit = Box::pin(Audit::new(&f)).await;
    assert_eq!(
        audit.grant(audit.route.clone()).await,
        Some(json!({"ok": true}))
    );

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

    let (id, original): (String, String) = journal(&f)
        .query_row(
            "SELECT request_id,provider_receipt FROM googlechat_ledger_receipts_v1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let expected = json!({"request_id": id,
        "delivery": {"status": "confirmed", "provider_receipt": original}});
    assert_eq!(
        audit.read(&audit.auditor, audit.route.clone()).await,
        Some(expected)
    );
    assert_eq!(audit.read(&audit.admin, audit.route.clone()).await, None);

    for (field, value) in [
        ("account", "different-account@example.test"),
        ("space", "spaces/Other"),
        ("thread", OTHER_THREAD),
        ("sender", "users/43"),
    ] {
        let mut outside = audit.route.clone();
        outside[field] = json!(value);
        if field == "thread" {
            // Prove this is an admitted sibling with a grant, not simply an
            // invalid route. Its grant cannot expose the original receipt.
            assert_eq!(
                audit.grant(outside.clone()).await,
                Some(json!({"ok": true}))
            );
        }
        assert_eq!(audit.read(&audit.auditor, outside).await, None, "{field}");
    }
    let mut other_space = audit.route.clone();
    other_space["space"] = json!("spaces/Other");
    other_space["thread"] = json!("spaces/Other/threads/Exact");
    assert_eq!(audit.read(&audit.auditor, other_space).await, None);
    audit
        .users
        .set_user_status(&audit.auditor.user_id, UserStatus::Suspended)
        .unwrap();
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);
    let history = f
        .ctx
        .session_manager
        .get_messages(&f.session)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].role, "user");
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
    assert_eq!(f.submit(&f.request).await["ok"], false);
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
}

#[tokio::test]
async fn receipt_audit_rejects_revoked_expired_and_old_generation_grants() {
    let f = Box::pin(Fixture::with_auditor(true)).await;
    let audit = Box::pin(Audit::new(&f)).await;
    assert_eq!(f.submit(&f.request).await["ok"], true);
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);
    let expired = json!({"action": "grant", "route": audit.route,
        "auditor": audit.auditor.user_id, "expires_at": "2000-01-01T00:00:00Z"});
    assert_eq!(audit.rpc(&audit.admin, SET, expired).await, None);
    assert!(audit.grant(audit.route.clone()).await.is_some());
    assert!(
        audit
            .read(&audit.auditor, audit.route.clone())
            .await
            .is_some()
    );

    let revoke =
        json!({"action": "revoke", "route": audit.route, "auditor": audit.auditor.user_id});
    assert_eq!(
        audit.rpc(&audit.admin, SET, revoke).await,
        Some(json!({"ok": true}))
    );
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);

    assert!(audit.grant(audit.route.clone()).await.is_some());
    journal(&f)
        .execute(
            "UPDATE googlechat_ledger_audit_grants_v1 SET expires_ms=0",
            [],
        )
        .unwrap();
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);

    assert!(audit.grant(audit.route.clone()).await.is_some());
    // Simulate an otherwise-valid route whose local history has advanced.
    let sessions = crate::session_origin::store::open_existing_sessions(
        f.home.path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    sessions
        .execute(
            "UPDATE sessions SET created_at=?2 WHERE id=?1",
            [&f.session, &"2000-01-01T00:00:00+00:00".to_owned()],
        )
        .unwrap();
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);
    assert!(audit.grant(audit.route.clone()).await.is_some());
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);
    assert!(
        f.ctx
            .session_manager
            .get_messages(&f.session)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
}

#[tokio::test]
async fn receipt_audit_never_promotes_unknown_and_rechecks_live_actor() {
    let f = Box::pin(Fixture::with_auditor(true)).await;
    let audit = Box::pin(Audit::new(&f)).await;
    assert!(audit.grant(audit.route.clone()).await.is_some());

    let unsigned_dashboard = audit
        .handler
        .handle(
            GET,
            json!({"route": audit.route, "request_id": audit.request_id}),
            &audit.auditor,
        )
        .await;
    assert!(matches!(
        unsigned_dashboard,
        WsFrame::Response { ok: false, .. }
    ));
    assert_eq!(
        audit
            .read(&UserContext::admin_fallback(), audit.route.clone())
            .await,
        None
    );

    chat::placeholder_post_behavior(&f.fake, None, true);
    let response = f.submit(&f.request).await;
    assert_eq!(response["ok"], false);
    assert_eq!(response["not_dispatched"], false);
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);
    let unknown: Option<String> = journal(&f)
        .query_row(
            "SELECT provider_receipt FROM googlechat_ledger_receipts_v1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(unknown, None);
    audit
        .users
        .set_user_status(&audit.auditor.user_id, UserStatus::Suspended)
        .unwrap();
    assert_eq!(audit.read(&audit.auditor, audit.route.clone()).await, None);
    assert_eq!(f.submit(&f.request).await["ok"], false);
    assert_eq!(chat::chat_calls(&f.fake).len(), 1);
}
