use super::*;

#[tokio::test]
async fn error_after_chunks_sends_reset_first() {
    let (tx, mut rx) = outbound_channel();
    let mut sink = TurnSink::new(tx, "webchat:member", Some("c".into()), "m").acknowledged();
    sink.send(Message::Text(r#"{"type":"assistant_chunk","content":"prefix","seq":1,"block":0,"epoch":0}"#.into())).await.unwrap();
    let failed = tokio::spawn(async move {
        sink.send(Message::Text(r#"{"type":"error","message":"failed"}"#.into())).await
    });
    for kind in ["assistant_chunk", "assistant_stream_reset", "error"] {
        let frame = rx.recv().await.unwrap();
        let Message::Text(text) = &frame.message else { panic!("text"); };
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["type"], kind);
        assert_eq!(value["conv"], "c");
        assert_eq!(value["session_id"], "webchat:member");
        assert_eq!(value["msg_id"], "m");
        if kind == "assistant_stream_reset" { assert_eq!(value["reason"], "failed"); }
        if kind == "error" { frame.ack.unwrap().send(true).unwrap(); }
        else { assert!(frame.ack.is_none()); }
    }
    failed.await.unwrap().unwrap();
}

#[tokio::test]
async fn silent_after_chunks_sends_reset() {
    let (tx, mut rx) = outbound_channel();
    let mut sink = TurnSink::new(tx, "webchat:member", None, "m").acknowledged();
    sink.send(Message::Text(r#"{"type":"assistant_chunk","content":"prefix"}"#.into())).await.unwrap();
    // The deliberate-silence branch calls this without sending a done/error.
    sink.clone().reset_answer_if_sent().await;
    sink.reset_answer_if_sent().await;
    sink.send(Message::Text(r#"{"type":"assistant_chunk","content":"late"}"#.into())).await.unwrap();
    sink.value(serde_json::json!({"type":"sentinel"})).await;
    for kind in ["assistant_chunk", "assistant_stream_reset", "sentinel"] {
        let frame = rx.recv().await.unwrap();
        assert!(frame.ack.is_none());
        let Message::Text(text) = frame.message else { panic!("text"); };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], kind);
        if kind == "assistant_stream_reset" { assert_eq!(value["reason"], "failed"); }
    }
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "webchat:member", None, "empty");
    sink.reset_answer_if_sent().await;
    sink.frame(ChatMessage::error_coded("sentinel", "test")).await;
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"], "error");
}

#[tokio::test]
async fn sessions_run_concurrently_and_same_session_is_fifo_across_sockets() {
    let registry = Arc::new(Registry::default());
    let first = registry
        .admit("alice", "a", Some("a".into()), "1", 3, 10)
        .unwrap();
    let mut second = registry
        .admit("alice", "a", Some("a".into()), "2", 3, 10)
        .unwrap();
    let other = registry
        .admit("alice", "b", Some("b".into()), "3", 3, 10)
        .unwrap();
    assert!(first.predecessor.is_none());
    assert!(other.predecessor.is_none());
    let predecessor = second.predecessor.as_mut().unwrap();
    assert_eq!(
        predecessor.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    drop(first);
    assert!(second.predecessor.take().unwrap().await.is_ok());
    drop(second);
    drop(other);
    assert!(registry.entries.lock().unwrap().is_empty());
}

#[test]
fn cap_is_per_authenticated_user_and_counts_queued_turns() {
    let registry = Arc::new(Registry::default());
    let _a = registry.admit("alice", "socket1-a", None, "1", 2, 10).unwrap();
    let _b = registry.admit("alice", "socket2-b", None, "2", 2, 10).unwrap();
    assert!(matches!(
        registry.admit("alice", "socket2-c", None, "3", 2, 10),
        Err(AdmissionError { .. })
    ));
    assert!(registry.admit("bob", "socket3-a", None, "1", 2, 10).is_ok());
}

#[tokio::test]
async fn cancel_is_owned_exact_and_refuses_ambiguous_or_delivery_turns() {
    let registry = Arc::new(Registry::default());
    let a = registry
        .admit("alice", "a", Some("a".into()), "1", 3, 10)
        .unwrap();
    let b = registry
        .admit("alice", "a", Some("a".into()), "2", 3, 10)
        .unwrap();
    assert!(registry.cancel("bob", Some("a"), None, Some("1"), None).is_err());
    assert!(
        registry
            .cancel("alice", Some("missing"), None, None, None)
            .is_err()
    );
    assert!(registry.cancel("alice", Some("a"), None, None, None).is_ok());
    assert!(registry.cancel("alice", None, Some("a"), Some("1"), None).is_err());
    assert!(a.cancel.is_cancelled());
    assert!(!b.cancel.is_cancelled());
    assert!(!a.begin_delivery());
    assert!(b.begin_delivery());
    assert!(
        registry
            .cancel("alice", Some("a"), None, Some("2"), None)
            .is_err()
    );
}

#[test]
fn config_defaults_and_invalid_values_fail_closed() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(configured_limit(home.path()), 3);
    for (value, expected) in [("2", 2), ("0", 0), ("65", 0), ("'bad'", 0)] {
        std::fs::write(
            home.path().join("config.toml"),
            format!("[webchat]\nmax_in_flight_turns={value}\n"),
        )
        .unwrap();
        assert_eq!(configured_limit(home.path()), expected);
    }
}

#[tokio::test]
async fn outbound_frames_keep_correlation_and_wait_for_actual_send() {
    let (tx, mut rx) = outbound_channel();
    let mut sink = TurnSink::new(tx, "session", Some("conv".into()), "message").acknowledged();
    let task = tokio::spawn(async move {
        sink.send(Message::Text(
            r#"{"type":"assistant_done","content":"ok","tokens_used":0}"#.into(),
        ))
        .await
    });
    let frame = rx.recv().await.unwrap();
    assert!(!task.is_finished());
    let Message::Text(text) = frame.message else {
        panic!("expected text")
    };
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["session_id"], "session");
    assert_eq!(value["conv"], "conv");
    assert_eq!(value["msg_id"], "message");
    frame.ack.unwrap().send(true).unwrap();
    assert!(task.await.unwrap().is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_process_records_session_and_withdraws_own_approval() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("session", "bot").await.unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let other = crate::approval::scope_turn(
        "other",
        "other",
        broker.request("bot", "test", "other", serde_json::Value::Null, 600),
    )
    .await
    .unwrap();
    let registry = Arc::new(Registry::default());
    let ticket = registry
        .admit("alice", "session", None, "message", 3, 10)
        .unwrap();
    let id = ticket.id.clone();
    let (ready, started) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (cancelled, cleanup) = run_cancellable("session", &ticket, async {
            let approval = broker
                .request("bot", "test", "own", serde_json::Value::Null, 600)
                .await
                .unwrap();
            let mut command = tokio::process::Command::new("sleep");
            command.arg("60").kill_on_drop(true);
            let (mut child, _group) = crate::process_group::spawn_guarded(&mut command).unwrap();
            ready.send((child.id().unwrap(), approval)).unwrap();
            let _ = child.wait().await;
        })
        .await;
        assert!(cancelled);
        cleanup.unwrap();
        ticket
    });
    let (pid, approval) = started.await.unwrap();
    registry
        .cancel("alice", Some("session"), None, Some("message"), None)
        .unwrap();
    let ticket = task.await.unwrap();
    let queue = crate::message_queue::MessageQueue::open(home.path()).unwrap();
    let conn = rusqlite::Connection::open(home.path().join("message_queue.db")).unwrap();
    conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id)
        VALUES ('delegation','bot','other','work',datetime('now'),'session',?1)", [&ticket.id]).unwrap();
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "session", None, "message");
    finish_cancel(home.path(), Some(&crate::approval::ApprovalBroker::open(home.path()).unwrap()), &sessions, "session", "bot", &ticket, &sink, Ok(())).await;
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let own = broker.get(&approval).await.unwrap().unwrap();
    assert_eq!(own.status, crate::approval::ApprovalStatus::Denied);
    assert_eq!(
        own.decided_by.as_deref(),
        Some("system:cancel:webchat_turn")
    );
    assert_eq!(
        broker.get(&other).await.unwrap().unwrap().status,
        crate::approval::ApprovalStatus::Pending
    );
    assert!(sessions.get_messages("session").await.unwrap().is_empty());
    let stored: String = sessions.acquire().await.query_row(
        "SELECT turn_id FROM webchat_turn_cancellations WHERE session_id='session'", [], |r| r.get(0),
    ).unwrap();
    assert_eq!(stored, id);
    let frame = rx.recv().await.unwrap();
    let Message::Text(text) = frame.message else {
        panic!("expected text")
    };
    let terminal: serde_json::Value = serde_json::from_str(&text).unwrap();
    persist_failure(&sessions, home.path(), "session", &ticket.id, crate::channel_reply::TurnFailureReason::Internal).await;
    let notices = sessions.webchat_history("session").await.unwrap();
    assert!(notices.is_empty(), "no question was stored for this cancellation");
    assert_eq!(terminal["code"], "cancelled");
    assert_eq!(terminal["delegations_cancelled"], 1);
    assert_eq!(terminal, serde_json::json!({"type":"error", "code":"cancelled", "message":"Turn cancelled",
        "cancel_outcome":"running", "approved_before_cancel":[], "delegations_cancelled":1, "request_id":null,
        "session_id":"session", "conv":null, "msg_id":"message", "progress_dropped":0}));
    assert!(queue.pending_messages(10).await.unwrap().is_empty());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .output()
                .unwrap()
                .status
                .success();
            if !alive {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cancelled process must terminate");
    drop(ticket);
}

#[tokio::test]
async fn cancellation_cleanup_failure_never_reports_success() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions
        .get_or_create("session", "actual-owner")
        .await
        .unwrap();
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "session", None, "message");
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "session", None, "message", 3, 10).unwrap();
    ticket.started.store(true, Ordering::Release);
    finish_cancel(home.path(),
        Some(&crate::approval::ApprovalBroker::open(home.path()).unwrap()),
        &sessions,
        "session",
        "bot",
        &ticket,
        &sink,
        Err("injected row revocation failure".into()),
    )
    .await;
    let Message::Text(text) = rx.recv().await.unwrap().message else {
        panic!("expected text")
    };
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["code"], "cancel_failed");
    assert_eq!(
        sessions.session_agent("session").await.unwrap().as_deref(),
        Some("actual-owner")
    );
    assert!(
        sessions
            .get_messages("session")
            .await
            .unwrap()
            .iter()
            .all(|m| !m.content.contains("cancelled"))
    );
}

#[test]
fn global_turn_limit_survives_new_widget_identities_and_queued_work() {
    let registry = Arc::new(Registry::default());
    let first = registry.admit("widget:1", "s", None, "1", 3, 2).unwrap();
    let queued = registry.admit("widget:2", "s", None, "2", 3, 2).unwrap();
    assert!(queued.predecessor.is_some());
    assert!(matches!(registry.admit("widget:3", "new-socket", None, "3", 3, 2), Err(AdmissionError { .. })));
    drop(first);
    assert!(registry.admit("widget:3", "new-socket", None, "3", 3, 2).is_ok());
}

#[test]
fn global_turn_config_fails_closed() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(configured_global_limit(home.path()), 10);
    for (value, expected) in [("1",1), ("64",64), ("65",0), ("0",0), ("true",0)] {
        std::fs::write(home.path().join("config.toml"), format!("[webchat]\nmax_global_turns={value}\n")).unwrap();
        assert_eq!(configured_global_limit(home.path()), expected);
    }
    std::fs::remove_file(home.path().join("config.toml")).unwrap();
    std::fs::create_dir(home.path().join("config.toml")).unwrap();
    assert_eq!(configured_global_limit(home.path()), 0);
}

#[tokio::test(start_paused = true)]
async fn stalled_socket_ack_and_writer_are_bounded() {
    let (tx, mut rx) = outbound_channel();
    let mut sink = TurnSink::new(tx, "s", None, "m").acknowledged();
    let task = tokio::spawn(async move { sink.send(Message::Text("{}".into())).await });
    let expired = rx.recv().await.unwrap();
    tokio::time::advance(SEND_TIMEOUT).await;
    assert!(task.await.unwrap().is_err());
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let capture = sent.clone();
    let accepting = futures_util::sink::unfold(capture, |count, _: Message| async move {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok::<_, ()>(count)
    });
    assert!(expired.deliver(&mut BoundedSocketSink(Box::pin(accepting))).await.is_ok());
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 0);
    let stalled = futures_util::sink::unfold((), |(), _: Message| async {
        std::future::pending::<Result<(), ()>>().await
    });
    let mut writer = BoundedSocketSink(Box::pin(stalled));
    assert!(writer.send(Message::Ping(vec![].into())).await.is_err());
}

#[tokio::test]
async fn panic_emits_correlated_terminal_frame_after_cleanup() {
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "s", Some("conv".into()), "m");
    let file = tempfile::NamedTempFile::new().unwrap();
    let sessions = crate::session::SessionManager::new(file.path()).unwrap();
    let session = sessions.get_or_create("s", "bot").await.unwrap();
    sessions.append_message("s", "user", "question", 1).await.unwrap();
    crate::channel_reply::FAILURE_SESSION.scope(Arc::new(std::sync::Mutex::new(Some(("s".into(), session.created_at, "bot".into())))), async {
    supervise(&sink, async {
        crate::channel_reply::with_delivery_cleanup(async { panic!("injected turn panic") }).await;
    }, || persist_failure(&sessions, std::path::Path::new("/nonexistent"), "s", "turn", crate::channel_reply::TurnFailureReason::Internal)).await;
    }).await;
    let stored = sessions.webchat_history("s").await.unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1].notice_kind.as_deref(), Some("turn_failure"));
    assert!(stored[1].message.content.starts_with(crate::channel_reply::TurnFailureReason::Internal.text(None)));
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text") };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "internal_error");
    assert_eq!(frame["session_id"], "s");
    assert_eq!(frame["conv"], "conv");
    assert_eq!(frame["msg_id"], "m");
}

#[tokio::test]
async fn panic_frame_survives_failure_notice_write_error() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let sessions = crate::session::SessionManager::new(file.path()).unwrap();
    let session = sessions.get_or_create("s", "bot").await.unwrap();
    sessions.append_message("s", "user", "question", 1).await.unwrap();
    let conn = rusqlite::Connection::open(file.path()).unwrap();
    conn.execute("DROP TABLE session_messages", []).unwrap();
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "s", None, "m");
    crate::channel_reply::FAILURE_SESSION.scope(Arc::new(std::sync::Mutex::new(Some(("s".into(), session.created_at, "bot".into())))), async {
    supervise(&sink, async { panic!("injected panic") },
        || persist_failure(&sessions, std::path::Path::new("/nonexistent"), "s", "turn", crate::channel_reply::TurnFailureReason::Internal)).await;
    }).await;
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text") };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "internal_error");
    assert_eq!(frame["message"], "Internal turn error");
}

#[tokio::test]
async fn queued_cancel_keeps_fifo_and_never_creates_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let registry = Arc::new(Registry::default());
    let first = registry.admit("alice", "s", None, "1", 3, 10).unwrap();
    let mut queued = registry.admit("alice", "s", None, "2", 3, 10).unwrap();
    registry.cancel("alice", Some("s"), None, Some("2"), None).unwrap();
    assert_eq!(queued.predecessor.as_mut().unwrap().try_recv(), Err(oneshot::error::TryRecvError::Empty));
    drop(first);
    queued.predecessor.take().unwrap().await.unwrap();
    let (cancelled, cleanup) = run_cancellable("s", &queued, async { panic!("queued model must not run") }).await;
    assert!(cancelled);
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), None, &sessions, "s", "bot", &queued,
        &TurnSink::new(tx, "s", None, "2"), cleanup).await;
    assert!(sessions.session_agent("s").await.unwrap().is_none());
    crate::fs_safe::sqlite::ensure_private_directory_for_tests(home.path());
    let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(home.path())).unwrap();
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='cancelled_approval_turns')", [], |r| r.get(0)).unwrap();
    assert!(!exists, "never-started cancellation must not even open the approval store");
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text") };
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["code"], "cancelled");
}

#[test]
fn duplicate_at_capacity_is_never_a_terminal_limit_error() {
    let registry = Arc::new(Registry::default());
    let _active = registry.admit("alice", "s", None, "m", 1, 1).unwrap();
    assert!(matches!(registry.admit("alice", "s", None, "m", 1, 1), Err(AdmissionError { reason: AdmissionReason::DuplicateMessage, .. })));
}

#[tokio::test]
async fn explicit_selection_rechecks_access_without_extra_resume_requirements() {
    let cancel = CancellationToken::new();
    assert!(recheck_turn_access(&cancel, false, async { true }, async {
        panic!("a plain explicit selection must not run the operational/may_call predicate")
    }).await);
    assert!(!recheck_turn_access(&cancel, false, async { false }, async { true }).await);
    assert!(!recheck_turn_access(&cancel, true, async { true }, async { false }).await);
}

#[tokio::test]
async fn cancellation_during_acl_recheck_records_cancelled_and_never_runs_model() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("session", "bot").await.unwrap();
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "session", None, "message", 3, 10).unwrap();
    let (started, waiting) = oneshot::channel();
    let recheck = recheck_turn_access(&ticket.cancel, true, async {
        started.send(()).unwrap();
        std::future::pending::<bool>().await
    }, async { false });
    let cancellation = async {
        waiting.await.unwrap();
        registry.cancel("alice", Some("session"), None, Some("message"), None).unwrap();
    };
    let (allowed, ()) = tokio::join!(recheck, cancellation);
    assert!(allowed, "cancellation must proceed to the terminal cleanup instead of ACL denial");
    let (cancelled, cleanup) = run_cancellable("session", &ticket, async {
        panic!("a turn cancelled during ACL recheck must not start the model")
    }).await;
    assert!(cancelled);
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), Some(&crate::approval::ApprovalBroker::open(home.path()).unwrap()), &sessions, "session", "bot", &ticket,
        &TurnSink::new(tx, "session", Some("conversation".into()), "message"), cleanup).await;
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text") };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "cancelled");
    assert_eq!(frame["session_id"], "session");
    assert_eq!(frame["msg_id"], "message");
    let recorded: String = sessions.acquire().await.query_row(
        "SELECT turn_id FROM webchat_turn_cancellations WHERE session_id='session'", [], |r| r.get(0),
    ).unwrap();
    assert_eq!(recorded, ticket.id);
}

#[test]
fn persistent_cancel_quota_refuses_admission_but_inflight_cancel_still_fences() {
    crate::test_support::run_on_big_stack(
        persistent_cancel_quota_refuses_admission_but_inflight_cancel_still_fences_body,
        false,
    );
}

async fn persistent_cancel_quota_refuses_admission_but_inflight_cancel_still_fences_body() {
    let home = tempfile::tempdir().unwrap();
    let registry = Arc::new(Registry::default());
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let ticket = registry.admit_persistent(Some(&broker), "user:alice", "alice", "session", None, "active", 3, 10)
        .await.unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let (started, cleanup) = run_cancellable("session", &ticket, async {
        crate::approval::scope_turn("session", &ticket.id,
            broker.request("bot", "test", "pending", serde_json::Value::Null, 600)).await.unwrap();
    }).await;
    assert!(!started);
    cleanup.unwrap();
    for n in 0..100 {
        broker.withdraw_turn_for_principal("history", &format!("cancel-{n}"), Some("user:alice")).await.unwrap();
    }
    drop(broker);
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    // A new registry and broker emulate restart: no in-memory quota survives.
    let restarted = Arc::new(Registry::default());
    assert!(matches!(restarted.admit_persistent(Some(&broker), "user:alice", "alice", "new", None, "next", 3, 10).await,
        Err(AdmissionError { reason: AdmissionReason::CancelQuota, limit: 100, .. })));
    assert!(restarted.entries.lock().unwrap().is_empty(), "quota refusal must release the slot");
    assert!(restarted.admit_persistent(Some(&broker), "user:bob", "bob", "other", None, "next", 3, 10).await.is_ok());
    assert!(matches!(registry.admit_persistent(Some(&broker), "user:alice", "alice", "session", None, "active", 3, 10).await,
        Err(AdmissionError { reason: AdmissionReason::DuplicateMessage, .. })));
    registry.cancel("alice", Some("session"), None, Some("active"), None).unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), Some(&crate::approval::ApprovalBroker::open(home.path()).unwrap()), &sessions, "session", "bot", &ticket,
        &TurnSink::new(tx, "session", None, "active"), Ok(())).await;
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text") };
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["code"], "cancelled");
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    assert!(crate::approval::scope_turn("session", &ticket.id,
        broker.request("bot", "test", "late", serde_json::Value::Null, 600)).await.is_err());
    let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(home.path())).unwrap();
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM cancelled_approval_turns WHERE principal='user:alice'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 101);
    conn.execute("UPDATE cancelled_approval_turns SET cancelled_at=datetime('now','-61 minutes')", []).unwrap();
    assert!(restarted.admit_persistent(Some(&broker), "user:alice", "alice", "new", None, "next", 3, 10).await.is_ok());
}

#[tokio::test]
async fn tombstone_row_cap_never_refuses_new_turns() {
    let home = tempfile::tempdir().unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::approvals_db_path(home.path())).unwrap();
    conn.execute("WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<100000)
        INSERT INTO cancelled_approval_turns(session_id,turn_id,cancelled_at)
        SELECT 'old',CAST(n AS TEXT),datetime('now') FROM ids", []).unwrap();
    let registry = Arc::new(Registry::default());
    assert!(registry.admit_persistent(Some(&broker), "user:alice", "alice", "s", None, "new", 3, 10).await.is_ok());
    broker.withdraw_turn_for_principal("s", "inflight", Some("user:alice")).await.unwrap();
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM cancelled_approval_turns", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 100001);
}

#[test]
fn cancel_quota_principal_uses_account_or_transport_ip() {
    let ip = "192.0.2.1".parse().unwrap();
    assert_eq!(cancel_principal("widget-visitor:first", ip), "ip:192.0.2.1");
    assert_eq!(cancel_principal("widget-visitor:second", ip), "ip:192.0.2.1");
    assert_eq!(cancel_principal("alice", ip), "user:alice");
    assert_eq!(cancel_principal("alice", "192.0.2.2".parse().unwrap()), "user:alice");
}


#[tokio::test]
async fn over_memory_caps_never_reads_persistent_quota() {
    let home = tempfile::tempdir().unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let _active = registry.admit_persistent(Some(&broker), "user:alice", "alice", "s", None, "active", 1, 2).await.unwrap();
    assert_eq!(registry.quota_reads.load(Ordering::Relaxed), 1);
    for n in 0..1000 {
        assert!(matches!(registry.admit_persistent(Some(&broker), "user:alice", "alice", "s", None, &n.to_string(), 1, 2).await, Err(AdmissionError { .. })));
        assert!(matches!(registry.admit_persistent(Some(&broker), "user:bob", "bob", "b", None, &n.to_string(), 1, 1).await, Err(AdmissionError { .. })));
    }
    assert_eq!(registry.quota_reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn refused_reservation_releases_slot_without_breaking_fifo() {
    let registry = Arc::new(Registry::default());
    let first = registry.admit("alice", "s", None, "first", 3, 10).unwrap();
    let rejected = registry.reserve("alice", "s", None, "rejected", 3, 10).unwrap();
    let mut last = registry.admit("alice", "s", None, "last", 3, 10).unwrap();
    drop(rejected);
    assert_eq!(registry.entries.lock().unwrap().len(), 2);
    tokio::task::yield_now().await;
    assert_eq!(last.predecessor.as_mut().unwrap().try_recv(), Err(oneshot::error::TryRecvError::Empty));
    drop(first);
    last.predecessor.take().unwrap().await.unwrap();
}

#[tokio::test]
async fn quota_waiting_reservation_cannot_be_cancelled_until_joining_fifo() {
    let home = tempfile::tempdir().unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    // Exercise the reserved state held throughout the quota await, without
    // relying on blocking-pool scheduling or a sleep to expose the race.
    let registry = Arc::new(Registry::default());
    let mut ticket = registry.reserve("alice", "s", Some("c".into()), "m", 3, 10).unwrap();
    for (sid, conv, msg) in [(Some("s"), None, Some("m")), (None, Some("c"), Some("m")), (Some("s"), None, None)] {
        assert!(registry.cancel("alice", sid, conv, msg, None).is_err());
    }
    assert!(!ticket.cancel.is_cancelled());
    broker.check_webchat_turn_admission("user:alice").await.unwrap();
    ticket.join_lane("s");
    assert!(registry.cancel("alice", Some("s"), None, Some("m"), None).is_ok());
}

#[tokio::test]
async fn delegation_queue_failure_reports_cancel_failed_after_fence_commits() {
    let home = tempfile::tempdir().unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    std::fs::create_dir(home.path().join("message_queue.db")).unwrap();
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    ticket.started.store(true, Ordering::Release);
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), Some(&broker), &sessions, "s", "bot", &ticket,
        &TurnSink::new(tx, "s", None, "m"), Ok(())).await;
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("expected text"); };
    assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["code"], "cancel_failed");
    assert!(crate::approval::is_turn_cancelled(home.path(), "s", &ticket.id).await.unwrap());
}

#[tokio::test]
async fn revoked_or_unavailable_identity_withholds_queued_frames_and_rejects_ack() {
    use crate::handlers::live_context::{SocketRecovery, SocketValidity};
    for validity in [SocketValidity::Revoked, SocketValidity::Unavailable] {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = sent.clone();
        let accepting = futures_util::sink::unfold(captured, |captured, message: Message| async {
            captured.lock().unwrap().push(message);
            Ok::<_, ()>(captured)
        });
        let mut writer = BoundedSocketSink(Box::pin(accepting));
        let (ack, received) = oneshot::channel();
        let frame = Outbound { route: None, identity_notice: None, message: Message::Text("sensitive".into()), ack: Some(ack),
            deadline: Some(tokio::time::Instant::now() + SEND_TIMEOUT) };
        let mut recovery = SocketRecovery::default();
        let result = frame.deliver_authorized(validity, &mut recovery, &mut writer).await;
        assert!(!received.await.unwrap());
        assert!(sent.lock().unwrap().iter().all(|message| matches!(message, Message::Close(_))));
        assert_eq!(recovery.closed(), validity == SocketValidity::Revoked);
        assert_eq!(result.is_err(), validity == SocketValidity::Revoked);
        if validity == SocketValidity::Unavailable {
            Outbound { route: None, identity_notice: None, message: Message::Text("recovered".into()), ack: None, deadline: None }
                .deliver_authorized(SocketValidity::Valid, &mut recovery, &mut writer).await.unwrap();
            assert!(matches!(&sent.lock().unwrap()[0], Message::Text(text) if text.as_str() == "recovered"));
        }
    }
}

struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
}

#[tokio::test(start_paused = true)]
async fn credential_watcher_three_failures_reset_and_ends_with_turn() {
    use crate::handlers::live_context::SocketValidity::{Unavailable, Valid};
    for results in [vec![Unavailable, Unavailable, Unavailable], vec![Unavailable, Unavailable, Valid, Unavailable, Unavailable, Unavailable]] {
        let registry = Arc::new(Registry::default());
        let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let work_dropped = Arc::new(AtomicBool::new(false));
        let mut results = std::collections::VecDeque::from(results);
        let expected = results.len();
        let watcher = async {
            let _guard = DropFlag(dropped.clone());
            watch_credential(&ticket, || {
                reads.fetch_add(1, Ordering::SeqCst);
                std::future::ready(results.pop_front().expect("no checks after cancellation"))
            }).await;
        };
        let work = async {
            let _guard = DropFlag(work_dropped.clone());
            std::future::pending::<()>().await;
        };
        let (cancelled, cleanup) = run_cancellable("s", &ticket, credential_watched(work, watcher)).await;
        assert!(cancelled);
        cleanup.unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), expected);
        assert!(work_dropped.load(Ordering::SeqCst));
        assert!(dropped.load(Ordering::SeqCst));
        tokio::time::advance(CREDENTIAL_CHECK_INTERVAL * 4).await;
        assert_eq!(reads.load(Ordering::SeqCst), expected);
    }
    // Completing work drops an in-progress check without waiting for it.
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    let watcher_dropped = Arc::new(AtomicBool::new(false));
    let watcher = async {
        let _guard = DropFlag(watcher_dropped.clone());
        watch_credential(&ticket, || std::future::pending()).await;
    };
    let started = tokio::time::Instant::now();
    let (cancelled, cleanup) = run_cancellable("s", &ticket, credential_watched(async {}, watcher)).await;
    assert!(!cancelled);
    cleanup.unwrap();
    assert!(watcher_dropped.load(Ordering::SeqCst));
    assert_eq!(tokio::time::Instant::now(), started);
}

async fn credential_fixture(home: &std::path::Path) -> Arc<WebChatState> {
    crate::team_edition::record(home, duduclaw_core::EditionProfile::Enterprise);
    std::fs::create_dir_all(home.join("agents")).unwrap();
    let db = UserDb::new(&home.join("users.db")).unwrap();
    db.create_user("credential-admin@test.invalid", "Credential Admin", "Test-Password-12345", duduclaw_auth::UserRole::Admin).unwrap();
    // Enterprise credentials require a successfully loaded policy, as at boot.
    std::fs::write(home.join("config.toml"), "").unwrap();
    crate::mfa::reload_policy(home);
    assert!(!crate::mfa::enforced(home, false).unwrap());
    Arc::new(WebChatState::new(
        crate::agent_channels::e2e_tests::reply_ctx(home).await,
        Arc::new(JwtConfig::new(b"turn-credential-test-key")),
        Arc::new(db),
    ))
}

#[test]
fn credential_revocation_drops_work_and_fences_even_without_socket() {
    crate::test_support::run_on_big_stack(
        credential_revocation_drops_work_and_fences_even_without_socket_body,
        true,
    );
}

async fn credential_revocation_drops_work_and_fences_even_without_socket_body() {
    for disconnected in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let state = credential_fixture(home.path()).await;
        let user = state.user_db.create_user("alice@test.invalid", "Alice", "Test-Password-12345", duduclaw_auth::UserRole::Admin).unwrap();
        let token = crate::auth_config::issue_test_access_token(&state.user_db, &state.jwt_config, &user, &[]);
        let claims = state.jwt_config.verify_access_token(&token).unwrap();
        assert_eq!(state.credential_validity(Some(&claims), true).await, crate::handlers::live_context::SocketValidity::Valid);
        let ticket = state.turns.admit("alice", "session", None, "m", 3, 10).unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        let broker = state.approvals.as_ref().unwrap();
        let (ready, started) = oneshot::channel();
        let work = async {
            let _guard = DropFlag(dropped.clone());
            let id = broker.request("bot", "test", "pending", serde_json::Value::Null, 600).await.unwrap();
            ready.send(id).unwrap();
            std::future::pending::<()>().await;
        };
        let watcher = watch_credential(&ticket, || state.credential_validity(Some(&claims), true));
        let revoke = async {
            let id = started.await.unwrap();
            state.user_db.mfa_operator_reset("alice@test.invalid").unwrap();
            id
        };
        let ((cancelled, cleanup), id) = tokio::join!(
            run_cancellable("session", &ticket, credential_watched(work, watcher)), revoke,
        );
        assert!(cancelled);
        assert!(dropped.load(Ordering::SeqCst));
        let (tx, rx) = outbound_channel();
        let mut rx = if disconnected { drop(rx); None } else { Some(rx) };
        let sink = TurnSink::new(tx, "session", None, "m").acknowledged();
        finish_cancel(home.path(), Some(broker), &state.ctx.session_manager, "session", "bot", &ticket, &sink, cleanup).await;
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Denied);
        assert!(broker.decide(&id, true, "human:test").await.is_err());
        assert!(crate::approval::is_turn_cancelled(home.path(), "session", &ticket.id).await.unwrap());
        if !disconnected {
            // The normal writer still refuses every frame after revocation,
            // including the cancelled frame; cleanup has already committed.
            let output = rx.as_mut().unwrap().recv().await.unwrap();
            let sent = Arc::new(AtomicBool::new(false));
            let captured = sent.clone();
            let writer = futures_util::sink::unfold(captured, |captured, message: Message| async move {
                assert!(matches!(message, Message::Close(_)), "revoked turn data must stay blocked");
                captured.store(true, Ordering::SeqCst);
                Ok::<_, ()>(captured)
            });
            // A Close frame is allowed, turn data is not.
            let Message::Text(text) = &output.message else { panic!("text") };
            assert_eq!(serde_json::from_str::<serde_json::Value>(text).unwrap()["code"], "cancelled");
            let _ = output.deliver_authorized(crate::handlers::live_context::SocketValidity::Revoked,
                &mut Default::default(), &mut BoundedSocketSink(Box::pin(writer))).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn plain_disconnect_and_recovered_credential_do_not_cancel_work() {
    use crate::handlers::live_context::SocketValidity::{Unavailable, Valid};
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    let (tx, rx) = outbound_channel();
    let _sink = TurnSink::new(tx, "s", None, "m");
    drop(rx);
    let reads = std::sync::atomic::AtomicUsize::new(0);
    let watcher = watch_credential(&ticket, || {
        let n = reads.fetch_add(1, Ordering::SeqCst);
        std::future::ready(if n < 2 { Unavailable } else { Valid })
    });
    let (cancelled, cleanup) = run_cancellable("s", &ticket, credential_watched(async {
        tokio::time::sleep(CREDENTIAL_CHECK_INTERVAL * 5).await;
    }, watcher)).await;
    assert!(!cancelled);
    cleanup.unwrap();
    assert!(reads.load(Ordering::SeqCst) >= 3);
}

fn credential_input(state: Arc<WebChatState>) -> TurnInput {
    let user = state.user_db.get_user_by_email("credential-admin@test.invalid").unwrap().unwrap();
    TurnInput {
        state, auth_user: user.id, credential: None,
        user_id: "alice".into(), agent_id: "dudu".into(), requested_agent: None,
        effective_agent: None, sid: "session".into(), conv_nonce: None,
        content: "Hello".into(), context: None, attachments: Vec::new(), assign_event: None,
        resume_acl: false, arrival_seq: 1,
    }
}

#[tokio::test]
async fn unavailable_at_each_start_gate_is_terminal_and_releases_fifo_without_model() {
    use crate::handlers::live_context::SocketValidity::{Unavailable, Valid};
    for stage in ["after_admission", "fifo_resume", "before_run"] {
        let home = tempfile::tempdir().unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "dudu", "Main", "@dudu", "main", "");
        let state = credential_fixture(home.path()).await;
        let input = credential_input(state.clone());
        assert!(state.authorize_target(&input.auth_user, "dudu", false).await.is_ok(),
            "credential tests must pass agent admission before testing identity failures");
        let mut gate = crate::agent_channels::e2e_seam::arm_waiting(home.path());
        let first = state.turns.admit("alice", "session", None, "first", 3, 10).unwrap();
        let next = state.turns.admit("alice", "session", None, "next", 3, 10).unwrap();
        assert!(next.predecessor.is_some());
        let (tx, mut rx) = outbound_channel();
        let first_sink = TurnSink::new(tx.clone(), "session", None, "first");
        state.credential_results.lock().unwrap().extend(
            if stage == "before_run" { vec![Valid, Unavailable] } else { vec![Unavailable] },
        );
        if stage == "after_admission" {
            assert!(!credential_allows_turn(state.credential_validity(None, true).await, &first_sink).await);
            drop(first);
        } else {
            execute(credential_input(state.clone()), first_sink, first).await;
        }
        assert!(gate.entered.try_recv().is_err(), "{stage}: refused turn must never call the model");
        assert!(state.ctx.session_manager.session_agent("session").await.unwrap().is_none(), "{stage}: no session write before rejection");
        let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text") };
        let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(frame["type"], "error", "{stage}");
        assert_eq!(frame["code"], "identity_unavailable", "{stage}");
        assert_eq!(frame["msg_id"], "first", "{stage}");
        assert!(frame["message"].as_str().unwrap().contains("稍後再試"));
        let next_task = tokio::spawn(execute(credential_input(state.clone()), TurnSink::new(tx, "session", None, "next"), next));
        let entered = tokio::time::timeout(std::time::Duration::from_secs(5), gate.entered.recv()).await.unwrap().unwrap();
        assert_eq!(entered.session_id, "session");
        entered.release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), next_task).await.unwrap().unwrap();
        assert!(state.turns.entries.lock().unwrap().is_empty(), "{stage}: all tickets released");
    }
}

#[tokio::test]
async fn revoked_start_gate_has_no_terminal_frame() {
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "s", None, "m");
    assert!(!credential_allows_turn(crate::handlers::live_context::SocketValidity::Revoked, &sink).await);
    drop(sink);
    assert!(rx.recv().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn credential_watcher_preserves_delivery_until_work_completes() {
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    let completed = Arc::new(AtomicBool::new(false));
    let prematurely_dropped = Arc::new(AtomicBool::new(false));
    struct DeliveryGuard {
        completed: Arc<AtomicBool>,
        prematurely_dropped: Arc<AtomicBool>,
    }
    impl Drop for DeliveryGuard {
        fn drop(&mut self) {
            if !self.completed.load(Ordering::SeqCst) {
                self.prematurely_dropped.store(true, Ordering::SeqCst);
            }
        }
    }
    let reads = std::sync::atomic::AtomicUsize::new(0);
    let work = async {
        let _guard = DeliveryGuard {
            completed: completed.clone(), prematurely_dropped: prematurely_dropped.clone(),
        };
        assert!(ticket.begin_delivery());
        tokio::time::sleep(CREDENTIAL_CHECK_INTERVAL * 3).await;
        assert!(!ticket.cancel.is_cancelled());
        assert_eq!(reads.load(Ordering::SeqCst), 1, "watching stops after delivery wins");
        completed.store(true, Ordering::SeqCst);
    };
    let watcher = watch_credential(&ticket, || {
        reads.fetch_add(1, Ordering::SeqCst);
        std::future::ready(crate::handlers::live_context::SocketValidity::Revoked)
    });
    credential_watched(work, watcher).await;
    assert!(completed.load(Ordering::SeqCst));
    assert!(!prematurely_dropped.load(Ordering::SeqCst));
    assert!(!ticket.cancel.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn credential_watcher_cancellation_prevents_delivery() {
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    watch_credential(&ticket, || {
        std::future::ready(crate::handlers::live_context::SocketValidity::Revoked)
    }).await;
    assert!(ticket.cancel.is_cancelled());
    assert!(!ticket.begin_delivery());
}

#[test]
fn credential_cancellation_and_delivery_cannot_both_win() {
    for _ in 0..128 {
        let registry = Arc::new(Registry::default());
        let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (cancelled, delivering) = std::thread::scope(|scope| {
            let cancel = scope.spawn(|| {
                barrier.wait();
                ticket.cancel_for_cause(CancelCause::CredentialRevoked)
            });
            barrier.wait();
            let delivering = ticket.begin_delivery();
            (cancel.join().unwrap(), delivering)
        });
        assert_ne!(cancelled, delivering, "exactly one transition must win");
        assert_eq!(ticket.cancel.is_cancelled(), cancelled);
    }
}

#[tokio::test]
async fn execute_revoked_running_credential_withdraws_and_refuses_card() {
    let home = tempfile::tempdir().unwrap();
    crate::trigger_route::tests::write_agent(&home.path().join("agents"), "dudu", "Main", "@dudu", "main", "");
    let state = credential_fixture(home.path()).await;
    let user = state.user_db.create_user("alice@test.invalid", "Alice", "Test-Password-12345", duduclaw_auth::UserRole::Admin).unwrap();
    let token = crate::auth_config::issue_test_access_token(&state.user_db, &state.jwt_config, &user, &[]);
    let claims = state.jwt_config.verify_access_token(&token).unwrap();
    assert_eq!(state.credential_validity(Some(&claims), true).await,
        crate::handlers::live_context::SocketValidity::Valid);
    let mut gate = crate::agent_channels::e2e_seam::arm_waiting(home.path());
    let ticket = state.turns.admit(&user.id, "session", None, "m", 3, 10).unwrap();
    let turn_id = ticket.id.clone();
    let mut input = credential_input(state.clone());
    input.auth_user = user.id.clone();
    input.credential = Some(claims.into());
    let (tx, mut rx) = outbound_channel();
    let mut task = tokio::spawn(execute(input, TurnSink::new(tx, "session", None, "m"), ticket));
    // The seam sender stays alive even if admission refuses the turn. Observe
    // that exit as well as a deadline instead of waiting forever for the model.
    let entered = tokio::select! {
        result = &mut task => panic!("turn ended before the model started: {result:?}"),
        entered = tokio::time::timeout(std::time::Duration::from_secs(5), gate.entered.recv()) =>
            entered.expect("model admission timed out").expect("model seam closed"),
    };
    let broker = state.approvals.as_ref().unwrap();
    // Simulate a tool's card while the real execute pipeline is inside the model.
    let id = crate::approval::scope_turn("session", &turn_id,
        broker.request("dudu", "test", "pending", serde_json::Value::Null, 600),
    ).await.unwrap();
    state.user_db.mfa_operator_reset("alice@test.invalid").unwrap();
    tokio::time::timeout(CREDENTIAL_CHECK_INTERVAL * 4, task).await
        .expect("revocation must finish the turn").unwrap();
    assert!(entered.release.is_closed(), "the running model future must be dropped");
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Denied);
    assert!(broker.decide(&id, true, "human:test").await.is_err());
    assert!(crate::approval::is_turn_cancelled(home.path(), "session", &turn_id).await.unwrap());
    assert!(state.turns.entries.lock().unwrap().is_empty());
    let mut cancelled = false;
    while let Some(output) = rx.recv().await {
        if let Message::Text(text) = output.message {
            let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_ne!(frame["type"], "assistant_done");
            cancelled |= frame["code"] == "cancelled";
        }
    }
    assert!(cancelled);
}

#[path = "identity_tests.rs"]
mod identity_tests;

#[tokio::test]
async fn webchat_revocation_stops_downstream_without_offer_and_audits_cause() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("s", "bot").await.unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    ticket.started.store(true, Ordering::Release);
    let guard = crate::downstream_runs::register(home.path(), Some("s"), Some(&ticket.id), Some("user:alice")).unwrap().unwrap();
    let worker = tokio::spawn(async move { guard.run(std::future::pending::<()>()).await });
    assert!(ticket.cancel_for_cause(CancelCause::CredentialRevoked));
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "s", None, "m");
    finish_cancel(home.path(), Some(&broker), &sessions, "s", "bot", &ticket, &sink, Ok(())).await;
    worker.await.unwrap().unwrap_err();
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!() };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "cancelled");
    assert!(frame.get("downstream_ref").is_none());
    let audit = std::fs::read_to_string(home.path().join("tool_calls.jsonl")).unwrap();
    assert!(audit.contains("credential_revoked"));
    assert!(audit.contains("downstream_stop"));
    assert!(audit.contains("user:alice"));
}

#[tokio::test]
async fn webchat_unavailable_cancel_preserves_downstream_but_revocation_stops_it() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("s", "bot").await.unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let unavailable = registry.admit("alice", "s", None, "unavailable", 3, 10).unwrap();
    unavailable.started.store(true, Ordering::Release);
    let unavailable_guard = crate::downstream_runs::register(home.path(), Some("s"), Some(&unavailable.id), Some("user:alice")).unwrap().unwrap();
    assert!(unavailable.cancel_for_cause(CancelCause::CredentialUnavailable));
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), Some(&broker), &sessions, "s", "bot", &unavailable,
        &TurnSink::new(tx, "s", None, "unavailable"), Ok(())).await;
    assert_eq!(unavailable_guard.run(async { "still running" }).await.unwrap(), "still running");
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!() };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "cancelled");
    assert!(frame.get("downstream_ref").is_none());
    assert!(!home.path().join("tool_calls.jsonl").exists());

    let revoked = registry.admit("alice", "s", None, "revoked", 3, 10).unwrap();
    revoked.started.store(true, Ordering::Release);
    let revoked_guard = crate::downstream_runs::register(home.path(), Some("s"), Some(&revoked.id), Some("user:alice")).unwrap().unwrap();
    let worker = tokio::spawn(async move { revoked_guard.run(std::future::pending::<()>()).await });
    assert!(revoked.cancel_for_cause(CancelCause::CredentialRevoked));
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), Some(&broker), &sessions, "s", "bot", &revoked,
        &TurnSink::new(tx, "s", None, "revoked"), Ok(())).await;
    worker.await.unwrap().unwrap_err();
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!() };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "cancelled");
    assert!(frame.get("downstream_ref").is_none());
    assert!(std::fs::read_to_string(home.path().join("tool_calls.jsonl")).unwrap().contains("credential_revoked"));
}

#[tokio::test]
async fn webchat_person_cancel_offers_count_but_leaves_run_alive() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("s", "bot").await.unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let ticket = registry.admit("alice", "s", None, "m", 3, 10).unwrap();
    ticket.started.store(true, Ordering::Release);
    let guard = crate::downstream_runs::register(home.path(), Some("s"), Some(&ticket.id), Some("user:alice")).unwrap().unwrap();
    let foreign = crate::downstream_runs::register(home.path(), Some("s"), Some(&ticket.id), Some("user:bob")).unwrap().unwrap();
    registry.cancel("alice", Some("s"), None, Some("m"), None).unwrap();
    let (tx, mut rx) = outbound_channel();
    let sink = TurnSink::new(tx, "s", None, "m");
    finish_cancel(home.path(), Some(&broker), &sessions, "s", "bot", &ticket, &sink, Ok(())).await;
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!() };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["downstream_running"], 1);
    assert!(uuid::Uuid::parse_str(frame["downstream_ref"].as_str().unwrap()).is_ok());
    assert_eq!(guard.run(async { "still running" }).await.unwrap(), "still running");
    assert_eq!(foreign.run(async { "still running" }).await.unwrap(), "still running");
}

#[tokio::test]
async fn webchat_downstream_outage_notice_is_content_free_and_retryable() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let writer = futures_util::sink::unfold(captured.clone(), |captured, message: Message| async {
        captured.lock().unwrap().push(message);
        Ok::<_, ()>(captured)
    });
    let mut sink = BoundedSocketSink(Box::pin(writer));
    let notice = IdentityUnavailable::downstream(Some("request".into()));
    let frame = Outbound { route: None, message: Message::Text("secret content must never escape".into()),
        ack: None, deadline: None, identity_notice: Some(notice) };
    frame.deliver_authorized(crate::handlers::live_context::SocketValidity::Unavailable,
        &mut crate::handlers::live_context::SocketRecovery::default(), &mut sink).await.unwrap();
    let frames = captured.lock().unwrap();
    let Message::Text(text) = &frames[0] else { panic!() };
    let value: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(value["code"], "credential_check_unavailable");
    assert_eq!(value["retryable"], true);
    assert_eq!(value["request_id"], "request");
    assert!(!text.contains("secret"));
}

#[tokio::test]
async fn webchat_widget_credential_cancel_uses_real_lineage_not_ip_quota() {
    let home = tempfile::tempdir().unwrap();
    let user = "widget-visitor:real-visitor";
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    sessions.get_or_create("s", "bot").await.unwrap();
    let broker = crate::approval::ApprovalBroker::open(home.path()).unwrap();
    let registry = Arc::new(Registry::default());
    let mut ticket = registry.admit_persistent(Some(&broker), "ip:192.0.2.1", user, "s", None, "m", 3, 10).await.unwrap();
    ticket.lineage_principal = Some(downstream::lineage_principal(home.path(), user, "s"));
    let requester = crate::knowledge::requester_map::map_requester("s", user, Some(user), |_, _| None);
    let row_principal = crate::on_behalf_of::principal_for_requester(home.path(), &requester).unwrap();
    assert!(row_principal.starts_with("unmapped:widget:"));
    assert_eq!(ticket.lineage_principal.as_deref(), Some(row_principal.as_str()));
    assert_eq!(ticket.principal, "ip:192.0.2.1");
    assert_eq!(downstream::lineage_principal(home.path(), "", "s"), "lineage-unavailable");
    ticket.started.store(true, Ordering::Release);
    let guard = crate::downstream_runs::register(home.path(), Some("s"), Some(&ticket.id), Some(&row_principal)).unwrap().unwrap();
    let worker = tokio::spawn(async move { guard.run(std::future::pending::<()>()).await });
    assert!(ticket.cancel_for_cause(CancelCause::CredentialRevoked));
    let (tx, mut rx) = outbound_channel();
    finish_cancel(home.path(), Some(&broker), &sessions, "s", "bot", &ticket,
        &TurnSink::new(tx, "s", None, "m"), Ok(())).await;
    worker.await.unwrap().unwrap_err();
    let Message::Text(text) = rx.recv().await.unwrap().message else { panic!() };
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["code"], "cancelled");
    assert!(frame.get("downstream_ref").is_none());
}

#[test]
fn logout_revokes_only_the_origin_connection_including_delivery() {
    let registry = Arc::new(Registry::default());
    let own = registry.admit("alice", "s1", None, "m1", 3, 10).unwrap();
    own.set_origin("dudu", "tab-1");
    let other_tab = registry.admit("alice", "s2", None, "m2", 3, 10).unwrap();
    other_tab.set_origin("dudu", "tab-2");
    let other_user = registry.admit("bob", "s3", None, "m3", 3, 10).unwrap();
    other_user.set_origin("dudu", "tab-1");
    assert!(own.begin_delivery());
    registry.logout_origin("alice", "tab-1", &[]);
    assert!(own.delivery_cancel.is_cancelled());
    assert!(!own.cancel.is_cancelled(), "delivery must finish persistence before rollback");
    assert!(!other_tab.cancel.is_cancelled());
    assert!(!other_user.cancel.is_cancelled());
}


#[test]
fn logout_after_reconnect_matches_owned_original_conversation_nonce() {
    let registry = Arc::new(Registry::default());
    let own = registry.admit("alice", "s1", Some("original".into()), "m1", 3, 10).unwrap();
    own.set_origin("dudu", "old-socket");
    let other = registry.admit("alice", "s1", Some("other-tab".into()), "m2", 3, 10).unwrap();
    other.set_origin("dudu", "other-socket");
    let foreign = registry.admit("bob", "s1", Some("original".into()), "m3", 3, 10).unwrap();
    foreign.set_origin("dudu", "foreign-socket");
    registry.logout_origin("alice", "new-socket", &[("s1".into(), Some("original".into()))]);
    assert!(own.cancel.is_cancelled());
    assert!(!other.cancel.is_cancelled());
    assert!(!foreign.cancel.is_cancelled());
}

#[tokio::test]
async fn empty_reply_notice_is_fixed_idempotent_and_excluded_from_the_next_prompt() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let session = sessions.get_or_create("webchat:empty", "bot").await.unwrap();
    sessions.append_message("webchat:empty", "user", "question", 1).await.unwrap();
    crate::channel_reply::FAILURE_SESSION.scope(Arc::new(std::sync::Mutex::new(Some(("webchat:empty".into(), session.created_at, "bot".into())))), async {
    for _ in 0..2 {
        persist_failure(&sessions, home.path(), "webchat:empty", "turn", crate::channel_reply::TurnFailureReason::Internal).await;
    }
    }).await;
    let history = sessions.webchat_history("webchat:empty").await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].notice_kind.as_deref(), Some("turn_failure"));
    assert!(history[1].message.content.starts_with(crate::channel_reply::TurnFailureReason::Internal.text(None)));
    assert_eq!(sessions.read_last_n_turns_text("webchat:empty", 10).await.unwrap(), "user: question\n");
}

#[tokio::test]
async fn panic_after_clear_does_not_write_into_the_replacement_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let session = sessions.get_or_create("webchat:cleared", "bot").await.unwrap();
    let target = Arc::new(std::sync::Mutex::new(Some(("webchat:cleared".into(), session.created_at, "bot".into()))));
    sessions.acquire().await.execute("UPDATE sessions SET created_at='replacement' WHERE id='webchat:cleared'", []).unwrap();
    crate::channel_reply::FAILURE_SESSION.scope(target, async {
        persist_failure(&sessions, home.path(), "webchat:cleared", "turn", crate::channel_reply::TurnFailureReason::Internal).await;
    }).await;
    assert!(sessions.webchat_history("webchat:cleared").await.unwrap().is_empty());
}

#[tokio::test]
async fn unbound_cancel_or_panic_after_new_never_writes_to_the_replacement() {
    let home = tempfile::tempdir().unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let session = sessions.get_or_create("webchat:new", "bot").await.unwrap();
    let mut ticket = Arc::new(Registry::default()).admit("alice", "webchat:new", None, "msg", 3, 10).unwrap();
    ticket.admission_generation = Some(session.created_at);
    sessions.acquire().await.execute("UPDATE sessions SET created_at='replacement' WHERE id='webchat:new'", []).unwrap();
    crate::channel_reply::FAILURE_SESSION.scope(Arc::new(std::sync::Mutex::new(None)), async {
        for reason in [crate::channel_reply::TurnFailureReason::Cancelled, crate::channel_reply::TurnFailureReason::Internal] {
            persist_admitted_failure(&sessions, home.path(), "webchat:new", &ticket.id, reason, ticket.admission_generation.as_deref()).await;
        }
    }).await;
    assert!(sessions.webchat_history("webchat:new").await.unwrap().is_empty());
}


#[tokio::test]
async fn waiting_cancel_releases_slot_without_touching_running_handles_or_fifo() {
    let registry = Arc::new(Registry::default());
    let first = registry.admit("alice", "s", None, "A", 2, 2).unwrap();
    let running_cancel = first.cancel.clone();
    let running_delivery = first.delivery_cancel.clone();
    let waiting = registry.admit("alice", "s", None, "B", 2, 2).unwrap();
    let first_id = first.id.clone();
    assert!(matches!(registry.cancel("alice", Some("s"), None, Some("B"), None), Ok(CancelOutcome::Waiting)));
    // B no longer consumes either cap even before cleanup or Drop.
    let mut third = registry.admit("alice", "s", None, "C", 2, 2).unwrap();
    assert!(!running_cancel.is_cancelled());
    assert!(!running_delivery.is_cancelled());
    assert_eq!(registry.entries.lock().unwrap().get(&first_id).unwrap().msg_id, "A");
    drop(waiting);
    tokio::task::yield_now().await;
    assert_eq!(third.predecessor.as_mut().unwrap().try_recv(), Err(oneshot::error::TryRecvError::Empty));
    drop(first);
    third.predecessor.take().unwrap().await.unwrap();
}

#[tokio::test]
async fn arriving_after_cancelled_waiter_cleanup_still_waits_for_running_turn() {
    let registry = Arc::new(Registry::default());
    let first = registry.admit("alice", "s", None, "A", 2, 2).unwrap();
    let waiting = registry.admit("alice", "s", None, "B", 2, 2).unwrap();
    registry.cancel("alice", Some("s"), None, Some("B"), None).unwrap();
    drop(waiting);
    tokio::task::yield_now().await;
    let mut third = registry.admit("alice", "s", None, "C", 2, 2).unwrap();
    assert_eq!(third.predecessor.as_mut().unwrap().try_recv(), Err(oneshot::error::TryRecvError::Empty));
    assert!(!first.cancel.is_cancelled());
    drop(first);
    third.predecessor.take().unwrap().await.unwrap();
}

#[tokio::test]
async fn admission_reasons_counts_and_refusal_record_are_structured() {
    let registry = Arc::new(Registry::default());
    let _running = registry.admit("alice", "s", None, "A", 2, 4).unwrap();
    let _waiting = registry.admit("alice", "s", None, "B", 2, 4).unwrap();
    let error = registry.admit("alice", "other", None, "C", 2, 4).err().unwrap();
    assert_eq!(error.reason, AdmissionReason::UserLimit);
    assert_eq!((error.limit, error.running, error.queued), (2, 1, 1));
    let record = error.record("alice", "employee");
    assert_eq!(record["event"], "webchat_turn_refused");
    assert_eq!(record["user"], "alice");
    assert_eq!(record["employee"], "employee");
    assert_eq!(record["reason"], "user_limit");
    assert_eq!(record["limit"], 2);
    assert_eq!(record["running"], 1);
    assert_eq!(record["queued"], 1);
    assert!(chrono::DateTime::parse_from_rfc3339(record["timestamp"].as_str().unwrap()).is_ok());
    let global = registry.admit("bob", "b", None, "C", 3, 2).err().unwrap();
    assert_eq!(global.reason, AdmissionReason::GlobalLimit);
    assert_eq!((global.limit, global.running, global.queued), (2, 1, 1));
    let invalid = registry.admit("bob", "b", None, "C", 0, 4).err().unwrap();
    assert_eq!(invalid.reason, AdmissionReason::ConfigInvalid);
    let unavailable = registry.admit_persistent(None, "user:bob", "bob", "b", None, "C", 3, 4).await.err().unwrap();
    assert_eq!(unavailable.reason, AdmissionReason::StoreUnavailable);
    assert_eq!(unavailable.limit, 3);
}

#[tokio::test]
async fn queued_supplements_merge_in_arrival_order_and_leave_cjk_over_cap_for_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let state = credential_fixture(home.path()).await;
    let mut input = credential_input(state.clone());
    input.content = "第一則".into();
    let user = input.auth_user.clone();
    let first = state.turns.admit(&user, "session", None, "A", 8, 8).unwrap();
    let mut leader = state.turns.admit(&user, "session", None, "B", 8, 8).unwrap();
    leader.stage(&input);
    leader.set_origin("dudu", "alice");
    let second = state.turns.admit(&user, "session", None, "C", 8, 8).unwrap();
    let mut supplement = credential_input(state.clone());
    supplement.content = "再補充日本語😀".into();
    second.stage(&supplement);
    second.set_origin("dudu", "alice");
    let third = state.turns.admit(&user, "session", None, "D", 8, 8).unwrap();
    supplement.content = "界".repeat(MAX_MERGED_CHARS);
    third.stage(&supplement);
    third.set_origin("dudu", "alice");
    drop(first);
    leader.predecessor.take().unwrap().await.unwrap();
    assert!(leader.merge_waiting(&mut input));
    assert_eq!(input.content, format!("第一則{MERGE_SEPARATOR}再補充日本語😀"));
    assert_eq!(leader.originals, vec![("B".into(), "第一則".into(), 0), ("C".into(), "再補充日本語😀".into(), 0)]);
    assert_eq!(leader.merged, vec!["C"]);
    assert!(state.turns.entries.lock().unwrap().get(&third.id).unwrap().merged_into.is_none());
    assert!(state.turns.cancel(&user, Some("session"), None, Some("C"), None).is_err());
    // The claimed follower does not dispatch a second model call.
    drop(leader);
    let mut second = second;
    second.predecessor.take().unwrap().await.unwrap();
    assert!(!second.merge_waiting(&mut supplement));
    drop(second);
    let mut third = third;
    third.predecessor.take().unwrap().await.unwrap();
    assert!(third.merge_waiting(&mut supplement));
    assert_eq!(supplement.content.chars().count(), MAX_MERGED_CHARS);
}


#[test]
fn refusals_emit_structured_gateway_log_records() {
    #[derive(Clone)]
    struct Writer(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let writer = Writer(buffer.clone());
    let subscriber = tracing_subscriber::fmt().json().with_writer(move || writer.clone()).finish();
    tracing::subscriber::with_default(subscriber, || {
        AdmissionError { reason: AdmissionReason::UserLimit, limit: 3, running: 2, queued: 1 }
            .log_refusal("alice", "dudu");
    });
    let output = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    let event: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let record: serde_json::Value = serde_json::from_str(event["fields"]["record"].as_str().unwrap()).unwrap();
    assert_eq!(event["fields"]["event"], "webchat_turn_refused");
    assert_eq!(record["user"], "alice");
    assert_eq!(record["employee"], "dudu");
    assert_eq!(record["reason"], "user_limit");
    assert_eq!(record["limit"], 3);
    assert_eq!(record["running"], 2);
    assert_eq!(record["queued"], 1);
    assert!(record["timestamp"].as_str().is_some());
}

#[tokio::test]
async fn merge_budget_preserves_exact_cjk_boundary_and_public_paths_do_not_merge() {
    let home = tempfile::tempdir().unwrap();
    let state = credential_fixture(home.path()).await;
    let mut input = credential_input(state.clone());
    let user = input.auth_user.clone();
    let running = state.turns.admit(&user, "session", None, "A", 8, 8).unwrap();
    let mut leader = state.turns.admit(&user, "session", None, "B", 8, 8).unwrap();
    input.content = "界".repeat(MAX_MERGED_CHARS - MERGE_SEPARATOR.chars().count() - 1);
    leader.stage(&input);
    let follower = state.turns.admit(&user, "session", None, "C", 8, 8).unwrap();
    let mut next = credential_input(state.clone());
    next.content = "😀".into();
    follower.stage(&next);
    let remaining = state.turns.admit(&user, "session", None, "D", 8, 8).unwrap();
    next.content = "中".into();
    remaining.stage(&next);
    drop(running);
    leader.predecessor.take().unwrap().await.unwrap();
    assert!(leader.merge_waiting(&mut input));
    assert_eq!(input.content.chars().count(), MAX_MERGED_CHARS);
    assert!(input.content.ends_with("😀"));
    assert_eq!(leader.merged, vec!["C"]);
    assert!(state.turns.entries.lock().unwrap().get(&remaining.id).unwrap().pending.is_some());
    // Public visitors preserve their existing one-message-per-turn path.
    for (user, sid) in [("widget-visitor:test", "widget-session"), ("operator", "odoolivechat:test")] {
        let public = state.turns.admit(user, sid, None, "public", 8, 8).unwrap();
        next.auth_user = user.into();
        next.sid = sid.into();
        public.stage(&next);
        assert!(state.turns.entries.lock().unwrap().get(&public.id).unwrap().pending.is_none());
        assert!(public.queue_notice(8).is_none());
    }
}
