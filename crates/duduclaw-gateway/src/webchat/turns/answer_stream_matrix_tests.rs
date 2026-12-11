//! 234-P11: who receives which answer frames.
//! Connection identity, runtime fixture, stream_reply settings, and failover.
//!
//! A flushed chunk stops the turn: one `assistant_stream_reset` (`fallback`)
//! and no next-hop text (`fallback_after_stream_resets_and_stops`). An unsent
//! prefix only advances the epoch (`fallback_before_stream_bumps_epoch`);
//! the old Codex / OpenAI producer is then stale and its later text is dropped.
//! Claude's parser does not bind an epoch, so that row drops the old parser
//! before the bump and starts a new one.
use super::*;
use crate::channel_reply::ProgressEvent;
use crate::thinking::claude_stream::tests::PARTIAL_FIXTURE;
use crate::thinking::claude_stream::ClaudeStreamThinking;
use crate::thinking::llm_tap::ReasoningTap;
use crate::thinking::{self, SinkCtx, ThinkingKind};
use async_trait::async_trait;
use duduclaw_auth::acl::ContextOrigin;
use duduclaw_auth::{AccessLevel, UserRole};
use duduclaw_llm::{
    ChatProvider, ChatRequest, ChatResponse, ContentPart, LlmError, NormalizedUsage, StopReason,
    StreamEvent,
};
use futures_util::stream::BoxStream;
use std::sync::atomic::AtomicU64;

const AGENT: &str = "staff";
const SESSION: &str = "webchat:staff:1";
const NEXT_HOP: &str = "備援文字。 ";
const STALE_OPENAI: &str = "舊答案。 ";
const CODEX_NEXT: &str = "新的答案";
const CODEX_STALE: &str = "未送前綴舊答案";

#[derive(Clone, Copy, Debug)]
enum RuntimeKind {
    Claude,
    Codex,
    OpenAiCompat,
}

#[derive(Clone, Copy, Debug)]
enum Failover {
    /// Primary flushed at least one chunk, then the attempt failed.
    AfterSent,
    /// Primary held an unsent prefix, then the attempt failed.
    UnsentPrefix,
}

#[derive(Clone, Copy, Debug)]
enum ViewerKind {
    OwnerAdmin,
    MemberOwn,
    OtherMember,
}

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Chunk { content: String, block: usize, epoch: u64 },
    Reset { reason: String },
}

struct Scripted {
    events: Vec<StreamEvent>,
    /// Call `attempt_started` when this event index is pulled, before the event.
    bump_before: Option<usize>,
}

fn done(text: &str) -> ChatResponse {
    ChatResponse {
        parts: vec![ContentPart::Text(text.into())],
        stop: StopReason::EndTurn,
        usage: NormalizedUsage::default(),
        model_used: "fixture".into(),
        provider: "openai_compat".into(),
    }
}

#[async_trait]
impl ChatProvider for Scripted {
    fn id(&self) -> &str { "openai_compat" }

    async fn complete(&self, _req: &ChatRequest) -> Result<ChatResponse, LlmError> {
        Ok(done(""))
    }

    async fn stream(
        &self, _req: &ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
        let bump = self.bump_before;
        let events = self.events.clone();
        let stream = futures_util::stream::iter(events.into_iter().enumerate().map(move |(index, event)| {
            if bump == Some(index) {
                thinking::attempt_started("openai_compat");
            }
            Ok(event)
        }));
        Ok(Box::pin(stream))
    }
}

fn feed_claude(parser: &mut ClaudeStreamThinking, lines: &[&str]) {
    for line in lines {
        parser.observe(&serde_json::from_str(line).unwrap());
    }
}

fn write_company(home: &std::path::Path, on: bool) {
    std::fs::write(home.join("config.toml"), format!(
        "[general]\nlog_level = \"info\"\ndefault_language = \"zh-TW\"\n\n\
         [gateway]\nbind = \"127.0.0.1\"\nport = 18889\n\n\
         [thinking]\ndisplay = \"off\"\n\n\
         [webchat]\nstream_reply = {on}\n"
    )).unwrap();
}

fn write_staff(home: &std::path::Path, follow: bool) {
    let agents = home.join("agents");
    crate::trigger_route::tests::write_agent(&agents, AGENT, "專員", "@專員", "specialist", "");
    let path = agents.join(AGENT).join("agent.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    let patched = text.replacen(
        "api_mode = \"cli\"\n",
        if follow {
            "api_mode = \"cli\"\nshow_thinking = \"off\"\n"
        } else {
            "api_mode = \"cli\"\nshow_thinking = \"off\"\nstream_reply = false\n"
        },
        1,
    );
    assert_ne!(text, patched, "agent.toml marker missing");
    std::fs::write(&path, patched).unwrap();
    std::fs::write(agents.join(AGENT).join("CONTRACT.toml"), "[boundaries]\nmust_not = ['private report']\n").unwrap();
}

async fn produce(home: &std::path::Path, runtime: RuntimeKind, failover: Failover) -> Vec<ProgressEvent> {
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let slot = captured.clone();
    let agent_dir = home.join("agents").join(AGENT);
    let policy = thinking::policy::resolve(home, Some(&agent_dir), SESSION, false);
    let callback: crate::channel_reply::ProgressCallback = Box::new(move |event| {
        slot.lock().unwrap().push(event);
    });
    let (_inner, sink) = thinking::install(policy, Some(callback), SinkCtx {
        home: home.to_path_buf(), agent_id: AGENT.into(), redaction: None,
    });
    thinking::scope_turn(sink, async {
        match (runtime, failover) {
            (RuntimeKind::Claude, Failover::AfterSent) => {
                let mut parser = ClaudeStreamThinking::new();
                feed_claude(&mut parser, PARTIAL_FIXTURE);
                parser.finish();
                thinking::attempt_started("claude_cli");
                let mut next = ClaudeStreamThinking::new();
                feed_claude(&mut next, PARTIAL_FIXTURE);
                next.finish();
            }
            (RuntimeKind::Claude, Failover::UnsentPrefix) => {
                // Drop before the bump. A later observe on this parser would
                // not check the epoch.
                {
                    let mut parser = ClaudeStreamThinking::new();
                    feed_claude(&mut parser, &PARTIAL_FIXTURE[..10]);
                }
                thinking::attempt_started("claude_cli");
                let mut next = ClaudeStreamThinking::new();
                feed_claude(&mut next, PARTIAL_FIXTURE);
                next.finish();
            }
            (RuntimeKind::Codex, Failover::AfterSent) => {
                let mut old = crate::runtime::codex::process_tests::CodexLineFixture::new();
                old.agent_message("item.completed", "a", "第一段🐾");
                old.agent_message("item.completed", "b", "第二段");
                thinking::attempt_started("codex");
                old.agent_message("item.completed", "a", "第一段🐾舊尾巴");
                let mut next = crate::runtime::codex::process_tests::CodexLineFixture::new();
                next.agent_message("item.completed", "c", NEXT_HOP);
            }
            (RuntimeKind::Codex, Failover::UnsentPrefix) => {
                let mut old = crate::runtime::codex::process_tests::CodexLineFixture::new();
                old.agent_message("item.updated", "a", "未送前綴");
                thinking::attempt_started("codex");
                old.agent_message("item.completed", "a", CODEX_STALE);
                let mut next = crate::runtime::codex::process_tests::CodexLineFixture::new();
                next.agent_message("item.completed", "b", CODEX_NEXT);
            }
            (RuntimeKind::OpenAiCompat, Failover::AfterSent) => {
                let tap = ReasoningTap::new(Scripted {
                    bump_before: None,
                    events: vec![
                        StreamEvent::ReasoningDelta("PRIVATE-REASONING".into()),
                        StreamEvent::TextDelta("逐字".into()),
                        StreamEvent::TextDelta("答案🐾".into()),
                        StreamEvent::Done(done("逐字答案🐾")),
                    ],
                }, "openai_compat", ThinkingKind::Summary, true);
                tap.complete(&ChatRequest::new("fixture")).await.unwrap();
                thinking::attempt_started("openai_compat");
                let next = ReasoningTap::new(Scripted {
                    bump_before: None,
                    events: vec![
                        StreamEvent::TextDelta(NEXT_HOP.into()),
                        StreamEvent::Done(done(NEXT_HOP)),
                    ],
                }, "openai_compat", ThinkingKind::Summary, true);
                next.complete(&ChatRequest::new("fixture")).await.unwrap();
            }
            (RuntimeKind::OpenAiCompat, Failover::UnsentPrefix) => {
                let tap = ReasoningTap::new(Scripted {
                    bump_before: Some(2),
                    events: vec![
                        StreamEvent::ReasoningDelta("PRIVATE-REASONING".into()),
                        StreamEvent::TextDelta("逐字".into()),
                        StreamEvent::TextDelta(STALE_OPENAI.into()),
                        StreamEvent::Done(done("逐字舊答案。 ")),
                    ],
                }, "openai_compat", ThinkingKind::Summary, true);
                tap.complete(&ChatRequest::new("fixture")).await.unwrap();
                let next = ReasoningTap::new(Scripted {
                    bump_before: None,
                    events: vec![
                        StreamEvent::TextDelta("逐字".into()),
                        StreamEvent::TextDelta("答案🐾".into()),
                        StreamEvent::Done(done("逐字答案🐾")),
                    ],
                }, "openai_compat", ThinkingKind::Summary, true);
                next.complete(&ChatRequest::new("fixture")).await.unwrap();
            }
        }
    }).await;
    captured.lock().unwrap().clone()
}

fn expect(runtime: RuntimeKind, failover: Failover) -> Vec<Seen> {
    match (runtime, failover) {
        (RuntimeKind::Claude, Failover::AfterSent) => vec![
            Seen::Chunk { content: "兩份報表一致。".into(), block: 0, epoch: 0 },
            Seen::Reset { reason: "fallback".into() },
        ],
        (RuntimeKind::Codex, Failover::AfterSent) => vec![
            Seen::Chunk { content: "第一段🐾".into(), block: 0, epoch: 0 },
            Seen::Chunk { content: "第二段".into(), block: 1, epoch: 0 },
            Seen::Reset { reason: "fallback".into() },
        ],
        (RuntimeKind::OpenAiCompat, Failover::AfterSent) => vec![
            Seen::Chunk { content: "逐字答案🐾".into(), block: 0, epoch: 0 },
            Seen::Reset { reason: "fallback".into() },
        ],
        (RuntimeKind::Claude, Failover::UnsentPrefix) => vec![
            Seen::Chunk { content: "兩份報表一致。".into(), block: 0, epoch: 1 },
        ],
        (RuntimeKind::Codex, Failover::UnsentPrefix) => vec![
            Seen::Chunk { content: CODEX_NEXT.into(), block: 0, epoch: 1 },
        ],
        (RuntimeKind::OpenAiCompat, Failover::UnsentPrefix) => vec![
            Seen::Chunk { content: "逐字答案🐾".into(), block: 0, epoch: 1 },
        ],
    }
}

async fn deliver(events: &[ProgressEvent]) -> Vec<Seen> {
    let inbox = super::progress::ProgressInbox::new(true);
    let dropped = AtomicU64::new(0);
    for event in events {
        inbox.push(event.clone(), &dropped);
    }
    let (tx, mut rx) = super::outbound_channel();
    let mut sink = TurnSink::new(tx, SESSION, Some("conv".into()), "msg");
    let mut visibility = super::progress::ThinkingVisibility::default();
    let mut meta = crate::thinking::DoneMetaBuilder::default();
    while let Some((seq, event)) = inbox.try_recv() {
        super::progress::forward(seq, event, &inbox, &mut visibility, &mut meta, &mut sink,
            Some("conv".into()), false).await;
    }
    drop(sink);
    let mut seen = Vec::new();
    while let Some(frame) = rx.recv().await {
        let Message::Text(text) = frame.message else { panic!("answer frame is text"); };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["session_id"], SESSION);
        assert_eq!(value["msg_id"], "msg");
        for secret in ["sk-ant", "PRIVATE", "未送前綴", CODEX_STALE, STALE_OPENAI, NEXT_HOP, "<think", "先比對"] {
            assert!(!text.contains(secret), "{secret} leaked in {text}");
        }
        match value["type"].as_str() {
            Some("assistant_chunk") => seen.push(Seen::Chunk {
                content: value["content"].as_str().unwrap().to_owned(),
                block: value["block"].as_u64().unwrap() as usize,
                epoch: value["epoch"].as_u64().unwrap(),
            }),
            Some("assistant_stream_reset") => seen.push(Seen::Reset {
                reason: value["reason"].as_str().unwrap().to_owned(),
            }),
            other => panic!("unexpected frame {other:?}: {value}"),
        }
    }
    seen
}

struct People {
    state: WebChatState,
    admin: String,
    member: String,
    other: String,
    // The registry holds weak references; keep each subscription and its receiver alive.
    _subscriptions: Vec<std::sync::Arc<super::subscriptions::Subscription>>,
    _receivers: Vec<super::outbound::OutboundReceiver>,
    _home: tempfile::TempDir,
}

async fn people() -> People {
    let home = tempfile::tempdir().unwrap();
    duduclaw_core::write_minimal_config(home.path(), "127.0.0.1", 18889).unwrap();
    crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
    write_company(home.path(), true);
    write_staff(home.path(), true);
    let ctx = crate::agent_channels::e2e_tests::reply_ctx(home.path()).await;
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let admin = db.create_user("admin@matrix.test", "Admin", "EmpPass-12345", UserRole::Admin).unwrap();
    let member = db.create_user("member@matrix.test", "Member", "EmpPass-12345", UserRole::Employee).unwrap();
    db.bind_agent(&member.id, AGENT, AccessLevel::Operator).unwrap();
    let other = db.create_user("other@matrix.test", "Other", "EmpPass-12345", UserRole::Employee).unwrap();
    let state = WebChatState::new(
        ctx,
        std::sync::Arc::new(duduclaw_auth::JwtConfig::new(b"test-secret-test-secret-test-sec")),
        std::sync::Arc::new(db),
    );
    let fence = crate::channel_reply::ReplyDeliveryFence::test_live();
    let (mut subscriptions, mut receivers) = (Vec::new(), Vec::new());
    for id in [&admin.id, &member.id, &other.id] {
        let (tx, rx) = super::outbound_channel();
        let sub = state.subscriptions.register(id, tx);
        sub.subscribe(SESSION, Some("conv".into()));
        subscriptions.push(sub);
        receivers.push(rx);
    }
    assert_eq!(state.subscriptions.sinks(&admin.id, SESSION, "msg", Some(AGENT), None, fence.clone()).len(), 1);
    assert!(state.subscriptions.sinks("nobody", SESSION, "msg", Some(AGENT), None, fence).is_empty());
    People {
        state, admin: admin.id, member: member.id, other: other.id,
        _subscriptions: subscriptions, _receivers: receivers, _home: home,
    }
}

#[tokio::test]
async fn answer_stream_matrix_covers_identity_runtime_settings_and_failover() {
    let people = people().await;
    let home = people._home.path();
    for company in [true, false] {
        for follow in [true, false] {
            write_company(home, company);
            write_staff(home, follow);
            let streaming = company && follow;
            for runtime in [RuntimeKind::Claude, RuntimeKind::Codex, RuntimeKind::OpenAiCompat] {
                for failover in [Failover::AfterSent, Failover::UnsentPrefix] {
                    let events = crate::webchat::MAIN_CREDENTIAL_ORIGIN.scope(
                        ContextOrigin::DashboardSession,
                        produce(home, runtime, failover),
                    ).await;
                    let answer_events = events.iter().filter(|event| matches!(event,
                        ProgressEvent::AnswerDelta(_) | ProgressEvent::AnswerReset { .. })).count();
                    assert_eq!(answer_events > 0, streaming, "{runtime:?} {failover:?} company={company} follow={follow}");
                    let want = if streaming { expect(runtime, failover) } else { Vec::new() };
                    for viewer in [ViewerKind::OwnerAdmin, ViewerKind::MemberOwn, ViewerKind::OtherMember] {
                        let (user, origin, may_view) = match viewer {
                            ViewerKind::OwnerAdmin => (people.admin.as_str(), ContextOrigin::DashboardSession, true),
                            ViewerKind::MemberOwn => (people.member.as_str(), ContextOrigin::MemberKey, true),
                            ViewerKind::OtherMember => (people.other.as_str(), ContextOrigin::MemberKey, false),
                        };
                        let allowed = crate::webchat::MAIN_CREDENTIAL_ORIGIN.scope(origin, async {
                            people.state.authorize_turn(user, Some(AGENT), false).await.is_ok()
                        }).await;
                        assert_eq!(allowed, may_view, "{viewer:?}");
                        let seen = if allowed { deliver(&events).await } else { Vec::new() };
                        let expected: &[Seen] = if may_view { &want } else { &[] };
                        assert_eq!(seen.as_slice(), expected, "{viewer:?} {runtime:?} {failover:?} company={company} follow={follow}");
                    }
                }
            }
        }
    }
}
