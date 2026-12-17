use super::*;
use crate::{session::SessionManager, session_origin::SessionOrigin};
use duduclaw_auth::AccessLevel;

struct Fixture {
    home: tempfile::TempDir,
    db: Arc<UserDb>,
    admin: UserContext,
    member: UserContext,
    other: UserContext,
}

impl Fixture {
    fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[general]\n").unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let admin = db
            .create_user(
                "inbox-admin@test.invalid",
                "Admin",
                "synthetic-password",
                UserRole::Admin,
            )
            .unwrap();
        let member = db
            .create_user(
                "inbox-member@test.invalid",
                "Member",
                "synthetic-password",
                UserRole::Employee,
            )
            .unwrap();
        let other = db
            .create_user(
                "inbox-other@test.invalid",
                "Other",
                "synthetic-password",
                UserRole::Manager,
            )
            .unwrap();
        for user in [&member, &other] {
            db.set_department(&user.id, Some("sales")).unwrap();
            db.bind_agent(&user.id, "sales", AccessLevel::Operator)
                .unwrap();
        }
        let agents = home.path().join("agents");
        crate::trigger_route::tests::write_agent(
            &agents,
            "sales",
            "Sales",
            "@sales",
            "specialist",
            "",
        );
        let dashboard = |user: &User| {
            let mut live = db.live_user_context(&user.id).unwrap().unwrap();
            live.origin = ContextOrigin::DashboardSession;
            live
        };
        let admin = dashboard(&admin);
        let member = dashboard(&member);
        let other = dashboard(&other);
        Self {
            home,
            db,
            admin,
            member,
            other,
        }
    }

    async fn gateway(&self) -> (MethodHandler, Arc<SessionManager>) {
        let home = self.home.path();
        let handler = MethodHandler::new(home.into()).await;
        handler
            .set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise))
            .await;
        handler
            .set_user_db(
                self.db.clone(),
                Arc::new(JwtConfig::new(b"synthetic-notification-test-secret")),
            )
            .await;
        let sessions = Arc::new(SessionManager::new(&home.join("sessions.db")).unwrap());
        let mut registry = duduclaw_agent::AgentRegistry::new(home.join("agents"));
        registry.scan().await.unwrap();
        let (events, _) = tokio::sync::broadcast::channel(16);
        handler
            .set_reply_ctx(Arc::new(crate::channel_reply::ReplyContext::new(
                Arc::new(RwLock::new(registry)),
                home.into(),
                sessions.clone(),
                Arc::new(RwLock::new(HashMap::new())),
                events,
            )))
            .await;
        (handler, sessions)
    }

    async fn conversation(&self, sessions: &SessionManager, suffix: &str) -> String {
        let tag = crate::webchat::webchat_owner_tag(&self.member.user_id);
        let id = format!("webchat:webchat:{tag}:{suffix}#agent:sales");
        sessions
            .get_or_create_with_origin(
                &id,
                "sales",
                &SessionOrigin::webchat_user(&self.member.user_id),
            )
            .await
            .unwrap();
        id
    }

    fn send(&self) -> Value {
        json!({
            "recipient_id": self.member.user_id,
            "source_agent": "sales",
            "event_key": uuid::Uuid::new_v4().to_string(),
        })
    }
}

fn ok(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response {
            ok: true,
            payload: Some(value),
            ..
        } => value,
        other => panic!("expected successful member Inbox response: {other:?}"),
    }
}

fn denied(frame: WsFrame) {
    assert!(
        matches!(frame, WsFrame::Response { ok: false, .. }),
        "{frame:?}"
    );
}

async fn list(gateway: &MethodHandler, who: &UserContext) -> Vec<Value> {
    ok(gateway
        .handle("member_notifications.list", json!({}), who)
        .await)["items"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn member_notifications_delivery_update_rechecks_target_and_cancellation() {
    let mut conn = Connection::open_in_memory().unwrap();
    store::migrate(&conn).unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let target = Target {
        tenant: "tenant",
        recipient: "member",
        department: None,
    };
    let source = Source {
        agent: "sales".into(),
        id: "session".into(),
        generation: "created".into(),
    };
    let receipt = store::send(&tx, &target, "admin", "event", &source, "written")
        .unwrap()
        .unwrap();
    let get_row = || store::get(&tx, &target, &receipt.id).unwrap().unwrap();

    for (tenant, recipient, department) in [
        ("other-tenant", target.recipient, target.department),
        (target.tenant, "other-member", target.department),
        (target.tenant, target.recipient, Some("other-department")),
    ] {
        let wrong = Target {
            tenant,
            recipient,
            department,
        };
        assert!(matches!(
            get_row().deliver(&tx, &wrong, "wrong", Some(true)),
            Err(rusqlite::Error::QueryReturnedNoRows)
        ));
    }

    let item = get_row().deliver(&tx, &target, "delivered", None).unwrap();
    assert_eq!(item.delivered_at, "delivered");
    assert_eq!(item.read_at, None);

    let row = get_row();
    store::cancel(&tx, target.tenant, "admin", &receipt.id, "canceled")
        .unwrap()
        .unwrap();
    assert!(matches!(
        row.deliver(&tx, &target, "after-cancel", Some(true)),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));
    tx.commit().unwrap();
}

#[tokio::test]
async fn member_notifications_explicit_recipient_replay_cancel_and_restart() {
    let f = Fixture::new();
    let (gateway, sessions) = f.gateway().await;
    let conversation = f.conversation(&sessions, "original").await;
    let send = f.send();
    let (first, second) = tokio::join!(
        gateway.handle("member_notifications.send", send.clone(), &f.admin),
        gateway.handle("member_notifications.send", send.clone(), &f.admin),
    );
    let (first, second) = (ok(first), ok(second));
    let id = &first["id"];
    assert_eq!(id, &second["id"]);
    assert_ne!(first["duplicate"], second["duplicate"]);
    assert!(first["delivered_at"].is_null());
    assert!(first.get("source").is_none());
    // Both an ordinary member in the same department and a sender Admin lack
    // mailbox access to the addressed member, even knowing the exact ID.
    for who in [&f.other, &f.admin] {
        assert!(list(&gateway, who).await.is_empty());
        denied(
            gateway
                .handle("member_notifications.open", json!({ "id": id }), who)
                .await,
        );
        denied(
            gateway
                .handle(
                    "member_notifications.set_read",
                    json!({ "id": id, "read": true }),
                    who,
                )
                .await,
        );
    }

    let fetched = list(&gateway, &f.member).await;
    assert_eq!(fetched.len(), 1);
    assert!(fetched[0]["delivered_at"].is_string());
    assert!(fetched[0]["read_at"].is_null());
    assert!(fetched[0].get("session_id").is_none());
    let read = ok(gateway
        .handle(
            "member_notifications.set_read",
            json!({ "id": id, "read": true }),
            &f.member,
        )
        .await);
    assert!(read["read_at"].is_string());

    drop(gateway);
    drop(sessions);
    let (gateway, sessions) = f.gateway().await;
    assert_eq!(list(&gateway, &f.member).await, vec![read]);
    f.conversation(&sessions, "newer").await;
    let replay = ok(gateway
        .handle("member_notifications.send", send.clone(), &f.admin)
        .await);
    assert_eq!(&replay["id"], id);
    assert!(replay["delivered_at"].is_string());
    let opened = ok(gateway
        .handle("member_notifications.open", json!({ "id": id }), &f.member)
        .await);
    assert_eq!(opened["source"]["session_id"], conversation);
    denied(
        gateway
            .handle("member_notifications.cancel", json!({ "id": id }), &f.other)
            .await,
    );
    let canceled = ok(gateway
        .handle("member_notifications.cancel", json!({ "id": id }), &f.admin)
        .await);
    let replay = ok(gateway
        .handle("member_notifications.send", send, &f.admin)
        .await);
    assert_eq!(replay["canceled_at"], canceled["canceled_at"]);
    assert!(list(&gateway, &f.member).await.is_empty());
    denied(
        gateway
            .handle("member_notifications.open", json!({ "id": id }), &f.member)
            .await,
    );
}

#[tokio::test]
async fn member_notifications_rechecks_department_source_tenant_and_live_access() {
    let f = Fixture::new();
    let (gateway, sessions) = f.gateway().await;
    let conversation = f.conversation(&sessions, "before").await;
    let receipt = ok(gateway
        .handle("member_notifications.send", f.send(), &f.admin)
        .await);
    let id = receipt["id"].clone();
    let open = || gateway.handle("member_notifications.open", json!({ "id": id }), &f.member);

    f.db.set_department(&f.member.user_id, Some("operations"))
        .unwrap();
    assert!(list(&gateway, &f.member).await.is_empty());
    denied(open().await);
    f.db.set_department(&f.member.user_id, Some("sales"))
        .unwrap();

    f.db.unbind_agent(&f.member.user_id, "sales").unwrap();
    assert!(list(&gateway, &f.member).await.is_empty());
    denied(open().await);
    denied(
        gateway
            .handle("member_notifications.send", f.send(), &f.admin)
            .await,
    );
    f.db.bind_agent(&f.member.user_id, "sales", AccessLevel::Operator)
        .unwrap();

    // Replacing only the session store with records from another installation
    // cannot transplant its notification audience.
    let tenant = f.db.isolation_tenant_id().unwrap();
    sessions
        .acquire()
        .await
        .execute(
            "UPDATE member_notifications SET tenant_id='foreign' WHERE id=?1",
            [id.as_str().unwrap()],
        )
        .unwrap();
    assert!(list(&gateway, &f.member).await.is_empty());
    denied(open().await);
    sessions
        .acquire()
        .await
        .execute(
            "UPDATE member_notifications SET tenant_id=?1 WHERE id=?2",
            params![tenant, id.as_str().unwrap()],
        )
        .unwrap();

    sessions
        .acquire()
        .await
        .execute(
            "UPDATE sessions SET archived_at=last_active WHERE id=?1",
            [&conversation],
        )
        .unwrap();
    f.conversation(&sessions, "replacement").await;
    denied(open().await);
    assert!(list(&gateway, &f.member).await.is_empty());

    f.db.set_user_status(&f.member.user_id, UserStatus::Suspended)
        .unwrap();
    denied(
        gateway
            .handle("member_notifications.list", json!({}), &f.member)
            .await,
    );
    denied(
        gateway
            .handle("member_notifications.send", f.send(), &f.admin)
            .await,
    );
}

#[tokio::test]
async fn web_push_admission_rechecks_inbox_authority_and_first_read() {
    let f = Fixture::new();
    let (gateway, sessions) = f.gateway().await;
    crate::team_edition::record(f.home.path(), duduclaw_core::EditionProfile::Enterprise);
    let conversation = f.conversation(&sessions, "push").await;
    let rc = gateway.reply_ctx.read().await.clone().unwrap();
    let tenant = f.db.isolation_tenant_id().unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let revoked_session = uuid::Uuid::new_v4().to_string();
    f.db.remember_create(
        &f.member.user_id, f.member.credential_epoch, &revoked_session, "Test device", None, 1,
        chrono::Utc::now().timestamp(), false, |_, _, _| Ok(()),
    ).unwrap();
    let send = || gateway.handle("member_notifications.send", f.send(), &f.admin);
    let receipts = [ok(send().await), ok(send().await), ok(send().await)];
    let scope = |index: usize| PushScope {
        tenant: &tenant,
        member: &f.member.user_id,
        session: &session,
        epoch: f.member.credential_epoch,
        department: Some("sales"),
        id: receipts[index]["id"].as_str().unwrap(),
        expires: chrono::Utc::now().timestamp() + 60,
    };
    let [eligible, processed, canceled] = [0, 1, 2].map(scope);

    assert_eq!(admit_push(&rc, &f.db, &eligible, || Ok(1)).await.unwrap(), Some(1));
    {
        struct RestoreProtected(Option<bool>);
        impl Drop for RestoreProtected {
            fn drop(&mut self) {
                crate::isolation_label_stores::TEST_PROTECTED.with(|flag| flag.set(self.0));
            }
        }

        let directory = f.home.path().join("migration-authority");
        std::fs::create_dir_all(&directory).unwrap();
        let index = directory.join("apply.db");
        std::fs::write(&index, b"unavailable lifecycle index").unwrap();
        let _protected = RestoreProtected(
            crate::isolation_label_stores::TEST_PROTECTED.with(|flag| flag.replace(Some(true))),
        );
        assert_eq!(
            admit_push(&rc, &f.db, &eligible, || panic!("source must be available"))
                .await
                .unwrap(),
            None::<()>,
        );
        std::fs::remove_file(index).unwrap();
    }
    assert_eq!(admit_push(&rc, &f.db, &eligible, || Ok(1)).await.unwrap(), Some(1));
    let logged_out = PushScope { session: &revoked_session, ..scope(0) };
    assert_eq!(admit_push(&rc, &f.db, &logged_out, || Ok(1)).await.unwrap(), Some(1));
    f.db.remember_revoke(&f.member.user_id, Some(&revoked_session)).unwrap();
    assert_eq!(admit_push(&rc, &f.db, &logged_out, || panic!("must deny")).await.unwrap(), None::<()>);
    for read in [true, false] {
        ok(gateway.handle("member_notifications.set_read", json!({"id":processed.id,"read":read}), &f.member).await);
    }
    ok(gateway.handle("member_notifications.cancel", json!({"id":canceled.id}), &f.admin).await);
    for scope in [&processed, &canceled] {
        assert_eq!(admit_push(&rc, &f.db, scope, || panic!("must deny")).await.unwrap(), None::<()>);
    }

    f.db.unbind_agent(&f.member.user_id, "sales").unwrap();
    assert_eq!(admit_push(&rc, &f.db, &eligible, || panic!("must deny")).await.unwrap(), None::<()>);
    f.db.bind_agent(&f.member.user_id, "sales", AccessLevel::Operator).unwrap();
    sessions.acquire().await.execute("UPDATE sessions SET archived_at=last_active WHERE id=?1", [&conversation]).unwrap();
    assert_eq!(admit_push(&rc, &f.db, &eligible, || panic!("must deny")).await.unwrap(), None::<()>);
}

#[tokio::test]
async fn web_push_reloads_credentials_and_department_inside_delivery_fence() {
    use std::{future::{Future, poll_fn}, task::Poll};

    let f = Fixture::new();
    let (gateway, sessions) = f.gateway().await;
    crate::team_edition::record(f.home.path(), duduclaw_core::EditionProfile::Enterprise);
    f.conversation(&sessions, "push-stale-acl").await;
    let receipt = ok(gateway.handle("member_notifications.send", f.send(), &f.admin).await);
    let rc = gateway.reply_ctx.read().await.clone().unwrap();
    let tenant = f.db.isolation_tenant_id().unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let scope = PushScope {
        tenant: &tenant, member: &f.member.user_id, session: &session, epoch: f.member.credential_epoch,
        department: Some("sales"), id: receipt["id"].as_str().unwrap(),
        expires: chrono::Utc::now().timestamp() + 60,
    };
    for change_department in [true, false] {
        let generation = f.db.live_user_context(scope.member).unwrap().unwrap().acl_generation;
        // The engaged registry writer parks the admission future after its
        // initial account reads and before it acquires the DB write fences.
        let registry = rc.registry.write().await;
        let mut claim = std::pin::pin!(admit_push(&rc, &f.db, &scope, || panic!("stale authority")));
        poll_fn(|cx| {
            assert!(claim.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        }).await;
        if change_department {
            f.db.set_department(scope.member, Some("engineering")).unwrap();
        } else {
            let writer = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
            writer.execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [scope.member]).unwrap();
        }
        assert_eq!(f.db.live_user_context(scope.member).unwrap().unwrap().acl_generation, generation);
        drop(registry);
        assert_eq!(claim.await.unwrap(), None::<()>);
        if change_department {
            f.db.set_department(scope.member, Some("sales")).unwrap();
        }
    }
}

#[tokio::test]
async fn member_notifications_refuses_untrusted_targets_and_non_dashboard_credentials() {
    let f = Fixture::new();
    let (gateway, sessions) = f.gateway().await;
    let send = f.send();
    denied(
        gateway
            .handle("member_notifications.send", send.clone(), &f.admin)
            .await,
    ); // no source
    f.conversation(&sessions, "valid").await;
    denied(
        gateway
            .handle("member_notifications.send", send.clone(), &f.other)
            .await,
    );
    let mut external_url = send.clone();
    external_url["url"] = json!("https://example.invalid/");
    denied(
        gateway
            .handle("member_notifications.send", external_url, &f.admin)
            .await,
    );
    let mut chat_identity = send.clone();
    chat_identity["recipient_id"] = json!("telegram:123");
    denied(
        gateway
            .handle("member_notifications.send", chat_identity, &f.admin)
            .await,
    );
    let mut admin_token = f.admin.clone();
    admin_token.origin = ContextOrigin::AdminToken;
    denied(
        gateway
            .handle("member_notifications.send", send, &admin_token)
            .await,
    );
    let mut non_dashboard = f.member.clone();
    non_dashboard.origin = ContextOrigin::Other;
    denied(
        gateway
            .handle("member_notifications.list", json!({}), &non_dashboard)
            .await,
    );
    gateway
        .set_test_edition(Some(duduclaw_core::EditionProfile::Personal))
        .await;
    denied(
        gateway
            .handle("member_notifications.list", json!({}), &f.member)
            .await,
    );
}
