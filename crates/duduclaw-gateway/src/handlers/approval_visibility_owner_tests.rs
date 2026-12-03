use super::*;
use crate::approval::{mail_requester::tests::Fixture, owner_confirm};
use crate::handlers::task_privacy_tests::payload;
use std::sync::Arc;

fn owner(f: &Fixture) -> UserContext {
    let mut ctx = f.db.live_user_context(&f.uid).unwrap().unwrap();
    ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    ctx
}

async fn handler(f: &Fixture) -> MethodHandler {
    let handler = MethodHandler::new(f.home.path().to_path_buf()).await;
    handler.set_user_db(
        Arc::new(duduclaw_auth::UserDb::new(&f.home.path().join("users.db")).unwrap()),
        Arc::new(duduclaw_auth::JwtConfig::new(b"owner-visibility-test-secret-32-bytes")),
    ).await;
    handler
}

async fn owner_rpc(handler: &MethodHandler, ctx: &UserContext, method: &str, params: Value) -> WsFrame {
    crate::google_personal::DASHBOARD_SESSION.scope(
        Some((ctx.user_id.clone(), "00000000-0000-4000-8000-000000000001".into())),
        handler.handle(method, params, ctx),
    ).await
}

#[tokio::test]
async fn owner_reads_owner_projection_only() {
    let f = Fixture::new();
    let (id, _) = f.request("mail_send").await;
    let rec = f.broker.get(&id).await.unwrap().unwrap();
    let ctx = owner(&f);
    let handler = handler(&f).await;
    let visibility = ApprovalVisibility::load(f.home.path(), &rec, &ctx);
    assert!(visibility.may_read(&rec, &ctx, None));
    assert!(!ApprovalVisibility::load_shared(f.home.path(), &rec).may_read(&rec, &ctx, None));

    let view = payload(owner_rpc(&handler, &ctx, "me.approvals.get", json!({"id":id.as_str()})).await);
    let mut expected = owner_confirm::card::project(f.home.path(), &rec);
    // This fixture has no eligible standing grant; owner RPCs still carry the slot.
    expected["standing_offer"] = Value::Null;
    assert_eq!(view, expected);
    assert_eq!(view["display"]["subject"], "A real subject");
    for key in ["payload", "binding", "action_grant", "on_behalf_of", "simulation",
        "notify_channel", "notify_chat_id", "decided_by", "execution_result"] {
        assert!(view.get(key).is_none(), "{key}");
    }
    assert!(!view.to_string().contains("recipient_guard"));
    assert!(!view.to_string().contains("memory_read"));
    let mut with_extras = rec.clone();
    with_extras.payload["arguments"]["attachments"] = json!([{
        "filename":"report.txt", "size":42, "path":"PRIVATE_PATH", "content":"PRIVATE_BYTES",
    }]);
    with_extras.payload["arguments"]["unknown"] = json!("PRIVATE_ARGUMENT");
    let projected = owner_confirm::card::project(f.home.path(), &with_extras);
    assert_eq!(projected["display"]["attachments"], json!([{"name":"report.txt", "size":42}]));
    for secret in ["PRIVATE_PATH", "PRIVATE_BYTES", "PRIVATE_ARGUMENT"] {
        assert!(!projected.to_string().contains(secret));
    }
    let listed = payload(owner_rpc(&handler, &ctx, "me.approvals.list", json!({})).await);
    assert_eq!(listed["approvals"], json!([view]));
    // Direct internal callers must not get the managerial projection either.
    for response in [handler.handle_approvals_list(json!({}), &ctx).await,
        handler.handle_approvals_list(json!({"id":id.as_str()}), &ctx).await,
        handler.handle_approvals_get(json!({"id":id.as_str()}), &ctx).await] {
        assert_eq!(payload(response), json!({"approvals":[], "count":0}));
    }
    for method in ["approvals.list", "approvals.get", "approvals.decide"] {
        assert!(matches!(owner_rpc(&handler, &ctx, method,
            json!({"id":id.as_str(), "approve":false})).await, WsFrame::Response { ok:false, .. }));
    }

    let line = serde_json::to_string(&WsFrame::event("approval.created",
        json!({"id":id.as_str(), "payload":"PRIVATE_CANARY"}))).unwrap();
    let prepared = Arc::new(super::super::push_filter::PreparedPush::prepare(
        f.home.path().to_path_buf(), line).await.unwrap());
    let mut gate = super::super::push_filter::PushGate::new(f.home.path(), &ctx, false);
    let pushed = gate.filter_prepared(prepared.clone()).await.unwrap();
    assert!(!pushed.contains("PRIVATE_CANARY"));
    assert!(!pushed.contains("A real subject"));
    f.db.unbind_agent(&ctx.user_id, "alice").unwrap();
    assert!(gate.filter_prepared(prepared).await.is_none());
    assert!(matches!(owner_rpc(&handler, &ctx, "me.approvals.get", json!({"id":id.as_str()})).await,
        WsFrame::Response { ok:false, .. }));
}

#[tokio::test]
async fn owner_cannot_list_admin_only_cards() {
    let f = Fixture::new();
    let (id, _) = f.request("mail_send").await;
    let rec = f.broker.get(&id).await.unwrap().unwrap();
    let ctx = owner(&f);
    let handler = handler(&f).await;
    let other = f.db.create_user("other@example.com", "Other", "test-password", UserRole::Employee).unwrap();
    f.db.bind_agent(&other.id, "alice", AccessLevel::Operator).unwrap();
    let mut other = f.db.live_user_context(&other.id).unwrap().unwrap();
    other.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
    let snapshot = ApprovalVisibility::load(f.home.path(), &rec, &ctx);
    assert!(!snapshot.may_read(&rec, &other, None));
    assert!(!snapshot.for_reader(f.home.path(), &rec, &other).may_read(&rec, &other, None));
    assert_eq!(payload(owner_rpc(&handler, &other, "me.approvals.list", json!({})).await)["approvals"], json!([]));
    assert!(matches!(owner_rpc(&handler, &other, "me.approvals.get", json!({"id":id.as_str()})).await,
        WsFrame::Response { ok:false, .. }));

    let admin = f.db.create_user("card-admin@example.com", "Admin", "test-password", UserRole::Admin).unwrap();
    for kind in ["dynamic_unknown_kind", "support_pilot_review", crate::admin_ai::card::ACTION_KIND,
        crate::isolation_background::PERSONAL_DELEGATION_KIND] {
        let id = f.broker.request("alice", kind, "ADMIN_ONLY_CANARY", json!({"admin_user_id":admin.id}), 300).await.unwrap();
        let admin_card = f.broker.get(&id).await.unwrap().unwrap();
        assert!(!ApprovalVisibility::load(f.home.path(), &admin_card, &ctx).may_read(&admin_card, &ctx, None));
        assert!(matches!(owner_rpc(&handler, &ctx, "me.approvals.get", json!({"id":id.as_str()})).await,
            WsFrame::Response { ok:false, .. }));
    }
    let listed = payload(owner_rpc(&handler, &ctx, "me.approvals.list", json!({})).await);
    assert_eq!(listed["approvals"].as_array().unwrap().len(), 1);
    assert!(!listed.to_string().contains("ADMIN_ONLY_CANARY"));
    for flag in ["chat_member_confirmation", "drive_write_member_confirmation"] {
        let mut member = rec.clone();
        member.payload[flag] = json!(true);
        assert!(!ApprovalVisibility::load(f.home.path(), &member, &ctx).may_read(&member, &ctx, None));
    }
    let mut key = ctx.clone();
    key.member_key_id = Some("key".into());
    let mut password = ctx.clone();
    password.must_change_password = true;
    let mut non_session = ctx.clone();
    non_session.origin = duduclaw_auth::acl::ContextOrigin::Other;
    for denied in [key, password, non_session] {
        assert!(!ApprovalVisibility::load(f.home.path(), &rec, &denied).may_read(&rec, &denied, None));
    }
    std::fs::write(f.home.path().join("config.toml"), "invalid = [").unwrap();
    assert!(!ApprovalVisibility::load(f.home.path(), &rec, &ctx).may_read(&rec, &ctx, None));
}

#[tokio::test]
async fn manager_view_unchanged() {
    let f = Fixture::new();
    let handler = handler(&f).await;
    let ordinary = f.broker.request("alice", "dynamic_review_kind", "Review", json!({"ordinary":"visible"}), 300).await.unwrap();
    let restricted = f.broker.request("alice", "support_pilot_review", "Admin review", json!({}), 300).await.unwrap();
    for (role, email) in [(UserRole::Manager, "manager@example.com"), (UserRole::Admin, "admin@example.com")] {
        let user = f.db.create_user(email, "Reader", "test-password", role).unwrap();
        f.db.bind_agent(&user.id, "alice", AccessLevel::Viewer).unwrap();
        let mut ctx = f.db.live_user_context(&user.id).unwrap().unwrap();
        ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        let rec = f.broker.get(&ordinary).await.unwrap().unwrap();
        let visibility = ApprovalVisibility::load(f.home.path(), &rec, &ctx);
        assert!(visibility.owner_reader.is_none());
        assert!(visibility.may_read(&rec, &ctx, None));
        let view = payload(handler.handle_approvals_get(json!({"id":ordinary.as_str()}), &ctx).await);
        assert_eq!(view["count"], 1);
        assert_eq!(view["approvals"][0]["payload"], json!({"ordinary":"visible"}));
        assert!(view["approvals"][0].get("display").is_none());
        assert!(view["approvals"][0].get("standing_offer").is_none());
        let admin_card = f.broker.get(&restricted).await.unwrap().unwrap();
        assert_eq!(ApprovalVisibility::load(f.home.path(), &admin_card, &ctx).may_read(&admin_card, &ctx, None), role == UserRole::Admin);
        let listed = payload(handler.handle_approvals_list(json!({"id":restricted.as_str()}), &ctx).await);
        assert_eq!(listed["count"], if role == UserRole::Admin { 1 } else { 0 });
    }
}
