//! RM-028 P19: verified HTTP reply-to-card admission.
use super::*;
use serde_json::json;

#[tokio::test]
async fn edit_reply_must_reply_to_card() {
    crate::approval::owner_confirm::edit_reply::tests::edit_reply_must_reply_to_card("googlechat").await;
}

#[tokio::test]
async fn edit_reply_expires() {
    crate::approval::owner_confirm::edit_reply::tests::edit_reply_expires("googlechat").await;
}

#[tokio::test]
async fn edit_reply_identity_and_snapshot_rechecked() {
    crate::approval::owner_confirm::edit_reply::tests::edit_reply_identity_and_snapshot_rechecked("googlechat").await;
}

#[tokio::test]
async fn edit_reply_cancel_and_race() {
    crate::approval::owner_confirm::edit_reply::tests::edit_reply_cancel_and_race("googlechat").await;
}

#[tokio::test]
async fn edit_reply_limits_and_transaction_recheck() {
    crate::approval::owner_confirm::edit_reply::tests::edit_reply_limits_and_transaction_recheck("googlechat").await;
}

fn reply_event() -> serde_json::Value {
    json!({"type":"MESSAGE", "space":{"name":"spaces/dm","spaceType":"DIRECT_MESSAGE","singleUserBotDm":true},
        "message":{"name":"spaces/dm/messages/reply","space":{"name":"spaces/dm"},
            "sender":{"name":"users/123","type":"HUMAN"},"text":"修改",
            "createTime":chrono::Utc::now().to_rfc3339(),
            "quotedMessageMetadata":{"name":"spaces/dm/messages/42"}}})
}

#[test]
fn edit_reply_requires_exact_quote_and_verified_dm() {
    let event = reply_event();
    let origin = owner_reply_origin(&event, "spaces/dm", None, true, true);
    assert!(origin.private);
    assert_eq!(origin.message_id.as_deref(), Some("spaces/dm/messages/42"));
    assert!(!owner_reply_origin(&event, "spaces/dm", None, true, false).private);
    assert!(!owner_reply_origin(&event, "spaces/dm", None, false, true).private);
    for (pointer, value) in [("/message/sender/type", json!("BOT")),
        ("/message/sender/name", json!("forged")), ("/message/name", json!("spaces/other/messages/reply")),
        ("/message/space/name", json!("spaces/other")), ("/type", json!("CARD_CLICKED"))] {
        let mut changed = event.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        assert!(!owner_reply_origin(&changed, "spaces/dm", None, true, true).private);
    }
    let mut changed = event;
    changed["message"]["quotedMessageMetadata"]["name"] = json!("spaces/other/messages/42");
    assert!(owner_reply_origin(&changed, "spaces/dm", None, true, true).message_id.is_none());
    changed["message"].as_object_mut().unwrap().remove("quotedMessageMetadata");
    changed["message"]["thread"] = json!({"name":"spaces/dm/threads/42"});
    assert!(owner_reply_origin(&changed, "spaces/dm", None, true, true).message_id.is_none());
}

#[tokio::test]
async fn forged_jwks_owner_edit_callback_and_reply_rejected() {
    use crate::agent_channels::e2e_gchat_tests::{chat_jwt_with, service_account, start_fake};
    use crate::approval::owner_confirm::press::tests::PressFixture;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let mut f = PressFixture::new("googlechat").await;
    let fake = start_fake().await;
    let email = format!("owner-edit-{}@example.invalid", uuid::Uuid::new_v4());
    let sa = service_account(&fake, &email);
    let creds = GoogleChatCreds::candidate(&sa).unwrap();
    f.context.account_id = email;
    assert!(f.press("edit").await.refused_reason.is_none());
    let state = Arc::new(GoogleChatState { ctx:Arc::new(f.ctx), creds:Arc::new(creds), agent:None });
    let app = Router::new().route("/webhook/googlechat", axum::routing::post(webhook_handler)).with_state(state);
    let now = chrono::Utc::now().timestamp();
    let issuer = "chat@system.gserviceaccount.com";
    let action = format!("duduclaw:decide:own:edit:{}", f.row.id);
    let click = json!({"type":"CARD_CLICKED", "user":{"name":"users/123","type":"HUMAN"},
        "space":{"name":"spaces/dm","spaceType":"DIRECT_MESSAGE","singleUserBotDm":true},
        "message":{"name":"spaces/dm/messages/42","sender":{"type":"BOT"}},
        "common":{"invokedFunction":crate::channel_format::GOOGLECHAT_DECISION_FUNCTION,"parameters":{"decision":action}}});
    for event in [reply_event(), click] {
        for token in [chat_jwt_with(issuer, "123456789012", now+600, false),
            chat_jwt_with(issuer, "wrong-project", now+600, true),
            chat_jwt_with("wrong-issuer", "123456789012", now+600, true),
            chat_jwt_with(issuer, "123456789012", now-3600, true)] {
            let response = app.clone().oneshot(Request::builder().method("POST").uri("/webhook/googlechat")
                .header("content-type","application/json").header("authorization",format!("Bearer {token}"))
                .body(Body::from(event.to_string())).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            let conn = f.f.broker.connection_for_tests().lock().await;
            assert_eq!(conn.query_row("SELECT status FROM owner_edit_replies WHERE card_id=?1", [&f.receipt.card_id],
                |r| r.get::<_, String>(0)).unwrap(), "awaiting");
            assert_eq!(conn.query_row("SELECT count(*) FROM owner_decisions WHERE approval_id=?1", [f.row.id.as_str()],
                |r| r.get::<_, i64>(0)).unwrap(), 0);
        }
    }
    // Positive control: the same receipt and body reach the one-shot handler
    // with Google's test signer, rather than all requests failing before JWT.
    let response = app.oneshot(Request::builder().method("POST").uri("/webhook/googlechat")
        .header("content-type","application/json")
        .header("authorization",format!("Bearer {}",chat_jwt_with(issuer,"123456789012",now+600,true)))
        .body(Body::from(reply_event().to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 16384).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_ne!(body["text"], crate::channel_decision_route::DECISION_REFUSED);
    let row = f.f.broker.get(&f.row.id).await.unwrap().unwrap();
    assert_eq!(row.status, crate::approval::ApprovalStatus::Denied);
    let answer = row.answer.as_ref().and_then(serde_json::Value::as_str).unwrap();
    assert_eq!(answer, "修改");
    let feedback = f.f.broker.owner_edit_feedback(&f.row.id).await.unwrap().unwrap();
    assert!(feedback.contains(&format!("<approval_edit_note>\n{answer}\n</approval_edit_note>")));
    assert_eq!(feedback.matches("<approval_edit_note>").count(), 1);

}
