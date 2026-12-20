//! The shared Google Chat app with no employee to answer refuses instead of
//! running a turn with an empty agent id, with the neutral line for anyone
//! not verified as internal.
use super::*;

fn test_ctx(home: &std::path::Path) -> ReplyContext {
    let registry = Arc::new(tokio::sync::RwLock::new(
        duduclaw_agent::AgentRegistry::new(home.join("agents")),
    ));
    let sessions =
        Arc::new(crate::session::SessionManager::new(&home.join("sessions.db")).unwrap());
    let status: ChannelStatusMap =
        Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new()));
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    ReplyContext::new(registry, home.to_path_buf(), sessions, status, tx)
}

#[tokio::test]
async fn shared_google_chat_app_without_an_employee_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = test_ctx(dir.path());
    let spy = NoImplicitCloud::at(dir.path());
    let reply = Box::pin(build_reply_with_session_inner(
        "hello",
        &ctx,
        None,
        "googlechat:spaces/A",
        "users/x",
        None,
    ))
    .await;
    assert_eq!(reply, crate::channel_routes::SETUP_NOTICE);
    assert_ne!(
        reply, NO_RESPONDER_TEXT,
        "no employee configuration disclosed"
    );
    assert!(
        ctx.session_manager
            .session_agent("googlechat:spaces/A")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        ctx.session_manager
            .get_messages("googlechat:spaces/A")
            .await
            .unwrap()
            .is_empty()
    );
    super::super::entry_gate_test_helpers::assert_no_saved_attachments(dir.path());
    assert_eq!(spy.counts(), [0, 0]);
}

const ACCOUNT: &str = "delivery-app@example.test";
const SENDER: &str = "users/42";
const SESSION: &str = "googlechat:spaces/A";
const OTHER_SESSION: &str = "googlechat:spaces/B";
const SALES_PDF: &[u8] = b"%PDF-1.7\nsales private report";

#[derive(Debug, PartialEq, Eq)]
struct FileReceipt {
    account: String,
    session: String,
    name: String,
    bytes: Vec<u8>,
}

struct FileSender {
    account: &'static str,
    session: &'static str,
    docs: std::sync::Mutex<Vec<FileReceipt>>,
}

impl FileSender {
    fn new(account: &'static str, session: &'static str) -> Self {
        Self {
            account,
            session,
            docs: Default::default(),
        }
    }
}

#[async_trait::async_trait]
impl crate::channel_sender::ChannelSender for FileSender {
    async fn send_text(&self, _: &str) -> Result<(), crate::channel_sender::ChannelSendError> {
        Ok(())
    }
    async fn send_photo(
        &self,
        _: &[u8],
        _: &str,
    ) -> Result<(), crate::channel_sender::ChannelSendError> {
        panic!("document delivery must not send a photo")
    }
    async fn send_document(
        &self,
        data: &[u8],
        name: &str,
        _: &str,
    ) -> Result<(), crate::channel_sender::ChannelSendError> {
        assert!(
            crate::channel_routes::transport_fence().is_some(),
            "missing transport lease"
        );
        assert!(
            crate::channel_routes::before_transport().await,
            "stale lease reached sender"
        );
        self.docs.lock().unwrap().push(FileReceipt {
            account: self.account.into(),
            session: self.session.into(),
            name: name.into(),
            bytes: data.to_vec(),
        });
        Ok(())
    }
    async fn request_confirmation(
        &self,
        _: &str,
        _: Option<&[u8]>,
        _: u64,
    ) -> Result<bool, crate::channel_sender::ChannelSendError> {
        Ok(false)
    }
    fn channel_type(&self) -> &'static str {
        "googlechat"
    }
}

async fn delivery_context(home: &std::path::Path) -> ReplyContext {
    std::fs::write(
        home.join("config.toml"),
        "[general]\ndefault_agent='main'\n",
    )
    .unwrap();
    for (id, role) in [("main", "main"), ("sales", "specialist")] {
        crate::trigger_route::tests::write_agent(
            &home.join("agents"),
            id,
            id,
            &format!("@{id}"),
            role,
            "",
        );
        std::fs::write(
            home.join("agents").join(id).join("report.pdf"),
            format!("%PDF-1.7\n{id} private report"),
        )
        .unwrap();
    }
    let ctx = test_ctx(home);
    ctx.registry.write().await.scan().await.unwrap();
    crate::agent_channels::e2e_gchat_tests::install_googlechat_routes(
        home,
        &[
            (ACCOUNT, SESSION, "sales"),
            (ACCOUNT, OTHER_SESSION, "sales"),
        ],
    );
    crate::agent_channels::e2e_seam::arm(home);
    ctx
}

async fn delivery_turn(
    ctx: &ReplyContext,
    session: &str,
) -> (crate::channel_routes::InboundRoute, GuardedReply) {
    let route = crate::channel_routes::admit(ctx, "googlechat", ACCOUNT, session, SENDER)
        .await
        .unwrap();
    assert!(route.matches("googlechat", ACCOUNT, session, SENDER));
    assert!(route.current(ctx).await);
    assert_eq!(route.agent(), "sales");
    let guarded = crate::channel_routes::guarded(
        ctx,
        Some(&route),
        ACCOUNT,
        build_guarded_reply_for_agent(
            "synthetic document request",
            ctx,
            "sales",
            session,
            SENDER,
            None,
        ),
    )
    .await;
    assert!(guarded.still_valid().await);
    let answerer = guarded
        .answered_by
        .as_ref()
        .expect("expected a real routed answer");
    assert_eq!(answerer.id, "sales");
    assert_eq!(answerer.session_id, route.session_id());
    assert_ne!(answerer.session_id, session);
    (route, guarded)
}

fn assert_no_delivery(ctx: &ReplyContext, sender: &FileSender) {
    assert!(sender.docs.lock().unwrap().is_empty());
    for agent in ["main", "sales"] {
        assert!(
            !ctx.home_dir
                .join("agents")
                .join(agent)
                .join("attachments")
                .exists()
        );
        assert!(crate::artifacts::provenance_index(&ctx.home_dir, Some(agent)).is_empty());
    }
}

#[tokio::test]
async fn shared_google_chat_delivers_only_answering_sales_files() {
    for routed in [Some("main"), None] {
        let home = tempfile::tempdir().unwrap();
        let ctx = delivery_context(home.path()).await;
        let (route, guarded) = delivery_turn(&ctx, SESSION).await;
        let sender = FileSender::new(ACCOUNT, SESSION);
        let prose = "已產生 report.pdf 檔案。";
        let reply = deliver_documents_for_reply_guarded(
            &ctx,
            routed,
            prose.into(),
            &sender,
            Some(&guarded),
        )
        .await;
        assert_eq!(reply, prose);
        assert_no_delivery(&ctx, &sender);

        let foreign = home.path().join("agents/main/report.pdf");
        let marker = format!("已產生檔案。\n📎DELIVER: {}", foreign.display());
        let reply =
            deliver_documents_for_reply_guarded(&ctx, routed, marker, &sender, Some(&guarded))
                .await;
        assert!(!reply.contains("📎DELIVER:"));
        assert_no_delivery(&ctx, &sender);

        let path = home.path().join("agents/sales/report.pdf");
        let text = format!("已產生檔案。\n📎DELIVER: {}", path.display());
        let reply =
            deliver_documents_for_reply_guarded(&ctx, routed, text, &sender, Some(&guarded)).await;
        assert!(!reply.contains("無法確認"));
        assert!(!reply.contains("📎DELIVER:"));
        assert!(route.allows_session(&ctx, SESSION).await);
        assert!(!route.covers_session(OTHER_SESSION));
        let docs = sender.docs.lock().unwrap();
        assert_eq!(docs.len(), 1, "{reply}");
        assert_eq!(docs[0].name, "report.pdf");
        assert_eq!(docs[0].bytes.as_slice(), SALES_PDF);
        assert_eq!(docs[0].account, ACCOUNT);
        assert_eq!(docs[0].session, SESSION);
        assert!(!home.path().join("agents/main/attachments").exists());
        assert!(crate::artifacts::provenance_index(home.path(), Some("main")).is_empty());
        let archives = crate::artifacts::provenance_index(home.path(), Some("sales"));
        assert_eq!(archives.len(), 1);
        let (name, archive) = archives.first_key_value().unwrap();
        assert_eq!(archive.display_name, "report.pdf");
        assert_eq!(archive.channel.as_deref(), Some("googlechat"));
        assert_eq!(archive.origin, crate::artifacts::ArtifactOrigin::Declared);
        assert_eq!(
            std::fs::read(home.path().join("agents/sales/attachments").join(name)).unwrap(),
            SALES_PDF
        );
    }
}

#[tokio::test]
async fn shared_google_chat_unknown_answerer_refuses_without_main_sweep() {
    for answerer in [None, Some(""), Some("missing"), Some("sales")] {
        let home = tempfile::tempdir().unwrap();
        let ctx = delivery_context(home.path()).await;
        let (_, mut guarded) = delivery_turn(&ctx, SESSION).await;
        guarded.answered_by = None;
        let sender = FileSender::new(ACCOUNT, SESSION);
        let prose = "已產生 report.pdf 檔案。";
        let reply = deliver_documents_for_reply_guarded(
            &ctx,
            answerer,
            prose.into(),
            &sender,
            Some(&guarded),
        )
        .await;
        assert_eq!(reply, prose);
        assert_no_delivery(&ctx, &sender);

        let path = home.path().join("agents/sales/report.pdf");
        let marker = format!("已產生檔案。\n📎DELIVER: {}", path.display());
        let reply = deliver_documents_for_reply_guarded(
            &ctx,
            answerer,
            marker,
            &sender,
            Some(&guarded),
        )
        .await;
        assert!(reply.contains("無法確認產生檔案的 AI 員工"));
        assert!(!reply.contains("📎DELIVER:"));
        assert_no_delivery(&ctx, &sender);
    }
}

#[tokio::test]
async fn shared_google_chat_delivery_refuses_a_different_session_or_revoked_route() {
    let home = tempfile::tempdir().unwrap();
    let ctx = delivery_context(home.path()).await;
    let (route, original) = delivery_turn(&ctx, SESSION).await;
    let (other, _other_turn) = delivery_turn(&ctx, OTHER_SESSION).await;
    assert!(other.allows_session(&ctx, OTHER_SESSION).await);
    assert!(!route.allows_session(&ctx, OTHER_SESSION).await);
    let other_session_id = other.session_id();
    let generation = ctx
        .session_manager
        .turn_generation(&other_session_id)
        .await
        .unwrap()
        .unwrap();
    let path = home.path().join("agents/sales/report.pdf");
    let marker = format!("已產生檔案。\n📎DELIVER: {}", path.display());
    let crossed = GuardedReply::new(
        marker.clone(),
        None,
        vec![crate::channel_routes::session_delivery_lease(
            &ctx.home_dir,
            route.clone(),
            &other_session_id,
            &generation,
        )],
        None,
    )
    .await;
    let other_sender = FileSender::new(ACCOUNT, OTHER_SESSION);
    assert!(!crossed.still_valid().await);
    let reply = deliver_documents_for_reply_guarded(
        &ctx,
        Some("sales"),
        marker.clone(),
        &other_sender,
        Some(&crossed),
    )
    .await;
    assert_eq!(reply, CCR_DELIVERY_REFUSED_TEXT);
    assert_no_delivery(&ctx, &other_sender);

    let (plan, digest) =
        crate::channel_routes::fixture_plan(home.path(), "gchat-file-revoked", &[]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    assert!(!route.current(&ctx).await);
    assert!(!original.still_valid().await);
    let sender = FileSender::new(ACCOUNT, SESSION);
    let reply =
        deliver_documents_for_reply_guarded(&ctx, Some("sales"), marker, &sender, Some(&original))
            .await;
    assert_eq!(reply, CCR_DELIVERY_REFUSED_TEXT);
    assert_no_delivery(&ctx, &sender);
}
