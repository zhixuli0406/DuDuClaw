//! The shared Google Chat app with no employee to answer refuses instead of
//! running a turn with an empty agent id, with the neutral line for anyone
//! not verified as internal.
use super::*;

fn test_ctx(home: &std::path::Path) -> ReplyContext {
    let registry = Arc::new(tokio::sync::RwLock::new(
        duduclaw_agent::AgentRegistry::new(home.join("agents")),
    ));
    let sessions = Arc::new(crate::session::SessionManager::new(&home.join("sessions.db")).unwrap());
    let status: ChannelStatusMap = Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new()));
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    ReplyContext::new(registry, home.to_path_buf(), sessions, status, tx)
}

#[tokio::test]
async fn shared_google_chat_app_without_an_employee_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = test_ctx(dir.path());
    let reply = Box::pin(build_reply_with_session_inner(
        "hello", &ctx, None, "googlechat:spaces/A", "users/x", None,
    ))
    .await;
    // `users/x` is not a verified company member: the neutral line.
    assert_eq!(reply, no_responder_public_text(None));
}

#[derive(Default)]
struct FileSender {
    docs: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
}
#[async_trait::async_trait]
impl crate::channel_sender::ChannelSender for FileSender {
    async fn send_text(&self, _: &str) -> Result<(), crate::channel_sender::ChannelSendError> { Ok(()) }
    async fn send_photo(&self, _: &[u8], _: &str) -> Result<(), crate::channel_sender::ChannelSendError> {
        panic!("document delivery must not send a photo")
    }
    async fn send_document(&self, data: &[u8], name: &str, _: &str) -> Result<(), crate::channel_sender::ChannelSendError> {
        self.docs.lock().unwrap().push((name.into(), data.to_vec()));
        Ok(())
    }
    async fn request_confirmation(&self, _: &str, _: Option<&[u8]>, _: u64) -> Result<bool, crate::channel_sender::ChannelSendError> { Ok(false) }
    fn channel_type(&self) -> &'static str { "googlechat" }
}

async fn delivery_context(home: &std::path::Path) -> ReplyContext {
    std::fs::write(home.join("config.toml"), "[general]\ndefault_agent='main'\n").unwrap();
    for (id, role) in [("main", "main"), ("sales", "specialist")] {
        crate::trigger_route::tests::write_agent(&home.join("agents"), id, id, &format!("@{id}"), role, "");
        std::fs::write(home.join("agents").join(id).join("report.pdf"), format!("%PDF-1.7\n{id} private report")).unwrap();
    }
    let ctx = test_ctx(home);
    ctx.registry.write().await.scan().await.unwrap();
    ctx
}

#[tokio::test]
async fn shared_google_chat_delivers_only_answering_sales_files() {
    for (answerer, routed, declared) in [(Some("sales"), Some("main"), false), (None, Some("sales"), false), (Some("sales"), None, true)] {
        let home = tempfile::tempdir().unwrap();
        let ctx = delivery_context(home.path()).await;
        let sender = FileSender::default();
        let text = if declared {
            format!("已產生檔案。\n📎DELIVER: {}", home.path().join("agents/sales/report.pdf").display())
        } else { "已產生 report.pdf 檔案。".into() };
        let mut guarded = GuardedReply::new(text.clone(), None, vec![], None).await;
        guarded.answered_by = answerer.map(|id| crate::trigger_route::AnsweredBy {
            id: id.into(), display_name: id.into(), via_trigger: false, session_id: "googlechat:spaces/A".into(),
        });
        let reply = deliver_documents_for_reply_guarded(&ctx, routed, text.into(), &sender, Some(&guarded)).await;
        assert!(!reply.contains("無法確認"));
        let docs = sender.docs.lock().unwrap();
        assert_eq!(docs.len(), 1, "{reply}");
        assert_eq!(docs[0].0, "report.pdf");
        assert_eq!(docs[0].1, b"%PDF-1.7\nsales private report");
        assert!(!home.path().join("agents/main/attachments").exists());
    }
}

#[tokio::test]
async fn shared_google_chat_unknown_answerer_refuses_without_main_sweep() {
    for answerer in [None, Some(""), Some("missing")] {
        for text in ["已產生 report.pdf 檔案。", "已產生檔案。\n📎DELIVER: report.pdf"] {
            let home = tempfile::tempdir().unwrap();
            let ctx = delivery_context(home.path()).await;
            let sender = FileSender::default();
            let guarded = GuardedReply::new(text.into(), None, vec![], None).await;
            let reply = deliver_documents_for_reply_guarded(&ctx, answerer, text.into(), &sender, Some(&guarded)).await;
            assert!(reply.contains("無法確認產生檔案的 AI 員工"));
            assert!(!reply.contains("📎DELIVER:"));
            assert!(sender.docs.lock().unwrap().is_empty());
            assert!(!home.path().join("agents/main/attachments").exists());
            assert!(!home.path().join("agents/sales/attachments").exists());
        }
    }
}
