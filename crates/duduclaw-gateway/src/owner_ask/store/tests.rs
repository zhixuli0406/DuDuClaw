use super::*;
use std::sync::{Arc, Barrier};

fn fixture() -> (tempfile::TempDir, Store) {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::write(home.path().join("config.toml"), "[owner_ask]\ntimeout_action='default'\n").unwrap();
    std::fs::create_dir_all(home.path().join("agents/employee")).unwrap();
    std::fs::write(home.path().join("agents/employee/agent.toml"), "").unwrap();
    let store = Store::open(home.path()).unwrap();
    (home, store)
}

fn now() -> DateTime<Utc> { DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z").unwrap().with_timezone(&Utc) }

fn context(turn: &str) -> ResolvedTurn {
    ResolvedTurn { agent_id: "employee".into(), turn_id: turn.into(), kind: Kind::Chat,
        ref_id: "session".into(), session_id: Some("session".into()), owner_user_id: Some("owner".into()),
        execution_source: None }
}

fn args() -> AskArguments {
    AskArguments { question: "下一步怎麼做？".into(), options: vec!["繼續".into(), "稍後再做".into()],
        default_option: 1, wait_mins: Some(5) }
}

fn answer(option: usize) -> VerifiedAnswer<'static> {
    VerifiedAnswer { by: "owner", surface: "webchat", answer: Answer::Option(option), elsewhere: false }
}

fn totals(store: &Store) -> Daily { store.daily(now().date_naive(), now().date_naive()).unwrap().remove(0) }

#[test]
fn ask_requires_two_to_four_options() {
    let (_home, store) = fixture();
    for count in 0..=5 {
        let mut input = args();
        input.options = (0..count).map(|i| format!("選項{i}")).collect();
        input.default_option = 0;
        assert_eq!(store.create(&context(&format!("turn-{count}")), &input, None, now()).is_ok(),
            (2..=4).contains(&count));
    }
    for text in [String::new(), " ".into(), "中".repeat(61), "bad\0option".into()] {
        let mut input = args();
        input.options[0] = text;
        assert!(store.create(&context("invalid-option"), &input, None, now()).is_err());
    }
    for text in [String::new(), "中".repeat(1001), "bad\0question".into()] {
        let mut input = args(); input.question = text;
        assert!(store.create(&context("invalid-question"), &input, None, now()).is_err());
    }
    let mut input = args(); input.question = "中".repeat(1000); input.options[0] = "😀".repeat(60);
    assert!(store.create(&context("unicode-boundary"), &input, None, now()).is_ok());
    assert_eq!(totals(&store).asked, 4);
}

#[test]
fn ask_requires_valid_default_index() {
    let (_home, store) = fixture();
    for index in [2, 4, usize::MAX] {
        let mut input = args(); input.default_option = index;
        assert!(store.create(&context("invalid-default"), &input, None, now()).is_err());
    }
    for index in [0, 1] {
        let mut input = args(); input.default_option = index;
        let ask = store.create(&context(&format!("turn-{index}")), &input, None, now()).unwrap();
        assert_eq!(ask.default_index, index);
    }
}

#[test]
fn wait_clamped_to_bounds_and_deadline() {
    let (_home, store) = fixture();
    for (turn, wait, expected) in [("low", Some(0), 5), ("high", Some(u64::MAX), 1440), ("default", None, 30)] {
        let mut input = args(); input.wait_mins = wait;
        let ask = store.create(&context(turn), &input, None, now()).unwrap();
        assert_eq!(ask.expires_at, (now() + chrono::Duration::minutes(expected)).timestamp_millis());
    }
    let deadline = now() + chrono::Duration::seconds(30);
    let ask = store.create(&context("deadline"), &args(), Some(deadline), now()).unwrap();
    assert_eq!(ask.expires_at, deadline.timestamp_millis());
    assert!(store.create(&context("late"), &args(), Some(now()), now()).is_err());
    assert!(store.timeout(&ask.id, now()).unwrap().is_none());
    assert!(store.timeout(&ask.id, deadline).unwrap().is_some());
}

#[test]
fn answer_and_timeout_race_single_winner() {
    let (_home, store) = fixture();
    // Independent handles reopen SQLite on two threads; the in-process route
    // reservation is deliberately not involved in this answer race.
    for i in 0..12 {
        let ask = store.create(&context(&format!("race-{i}")), &args(), None, now()).unwrap();
        let at = now() + chrono::Duration::minutes(5);
        let barrier = Arc::new(Barrier::new(2));
        let (a, b) = std::thread::scope(|s| {
            let answer_store = store.clone(); let answer_barrier = barrier.clone(); let id = ask.id.clone();
            let a = s.spawn(move || { answer_barrier.wait(); answer_store.answer(&id, answer(1), at).unwrap() });
            let timeout_store = store.clone(); let id = ask.id.clone();
            let b = s.spawn(move || { barrier.wait(); timeout_store.timeout(&id, at).unwrap() });
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a.is_some(), b.is_some());
        assert!(store.answer(&ask.id, answer(0), at).unwrap().is_none());
        assert!(store.timeout(&ask.id, at).unwrap().is_none());
        let conn = store.connection().unwrap();
        let events: i64 = conn.query_row("SELECT COUNT(*) FROM owner_ask_audit WHERE ask_id=?1", [&ask.id], |r| r.get(0)).unwrap();
        assert_eq!(events, 2);
    }
    let counts = totals(&store);
    assert_eq!(counts.asked, 12);
    assert_eq!(counts.answered + counts.timeout_default, 12);
    assert_eq!(counts.picked_default, counts.answered);
}

#[test]
fn timeout_action_unreadable_is_pause() {
    let (home, store) = fixture();
    let first = store.create(&context("first"), &args(), None, now()).unwrap();
    std::fs::remove_file(home.path().join("config.toml")).unwrap();
    assert_eq!(Config::load(home.path(), "employee").timeout_action, TimeoutAction::Pause);
    assert_eq!(store.timeout(&first.id, now() + chrono::Duration::minutes(5)).unwrap().unwrap().state, State::TimeoutPaused);
    for (i, raw) in ["[broken", "owner_ask=4", "[owner_ask]\ntimeout_action='invalid'", "[owner_ask]\ntimeout_action=1"].iter().enumerate() {
        std::fs::write(home.path().join("config.toml"), raw).unwrap();
        let ask = store.create(&context(&format!("bad-config-{i}")), &args(), None, now()).unwrap();
        assert_eq!(ask.timeout_action, TimeoutAction::Pause);
    }
    std::fs::write(home.path().join("config.toml"), "[owner_ask]\ntimeout_action='default'\n").unwrap();
    // A previously paused question still permits an explicit human answer.
    assert_eq!(store.answer(&first.id, answer(1), now() + chrono::Duration::minutes(6)).unwrap().unwrap().state, State::AnsweredOption);
    assert_eq!(totals(&store).timeout_paused, 0);
    let second = store.get(&store.due(now() + chrono::Duration::minutes(5)).unwrap()[0].id).unwrap().unwrap();
    assert_eq!(store.timeout(&second.id, now() + chrono::Duration::minutes(5)).unwrap().unwrap().state, State::TimeoutPaused);
}

#[test]
fn agent_override_can_only_tighten() {
    let (home, _store) = fixture();
    for (global, local, expected) in [("default", "default", TimeoutAction::Default),
        ("default", "pause", TimeoutAction::Pause), ("pause", "default", TimeoutAction::Pause),
        ("pause", "pause", TimeoutAction::Pause), ("pause", "invalid", TimeoutAction::Pause),
        ("default", "invalid", TimeoutAction::Pause)] {
        std::fs::write(home.path().join("config.toml"), format!("[owner_ask]\ntimeout_action='{global}'\n")).unwrap();
        std::fs::write(home.path().join("agents/employee/agent.toml"), format!("[owner_ask]\ntimeout_action='{local}'\n")).unwrap();
        assert_eq!(Config::load(home.path(), "employee").timeout_action, expected);
    }
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    std::fs::write(home.path().join("agents/employee/agent.toml"), "[invalid").unwrap();
    assert_eq!(Config::load(home.path(), "employee").timeout_action, TimeoutAction::Pause);
}

#[test]
fn agent_config_requires_valid_inheritance() {
    let (home, _store) = fixture();
    let path = home.path().join("agents/employee/agent.toml");
    for (raw, expected) in [("", TimeoutAction::Default), ("[owner_ask]\n", TimeoutAction::Default),
        ("owner_ask=42", TimeoutAction::Pause), ("[owner_ask]\ntimeout_action=42", TimeoutAction::Pause),
        ("[invalid", TimeoutAction::Pause)] {
        std::fs::write(&path, raw).unwrap();
        assert_eq!(Config::load(home.path(), "employee").timeout_action, expected, "{raw}");
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(Config::load(home.path(), "employee").timeout_action, TimeoutAction::Pause);
    // A directory makes read_to_string fail on all platforms, including root.
    std::fs::create_dir(&path).unwrap();
    assert_eq!(Config::load(home.path(), "employee").timeout_action, TimeoutAction::Pause);
}

#[test]
fn local_pause_then_corrupt_config_pauses_existing_default() {
    let (home, store) = fixture();
    let ask = store.create(&context("local-corrupt"), &args(), None, now()).unwrap();
    assert_eq!(ask.timeout_action, TimeoutAction::Default);
    let path = home.path().join("agents/employee/agent.toml");
    std::fs::write(&path, "[owner_ask]\ntimeout_action='pause'\n").unwrap();
    assert_eq!(Config::load(home.path(), "employee").timeout_action, TimeoutAction::Pause);
    std::fs::write(path, "[owner_ask\n").unwrap();
    let resolved = store.timeout(&ask.id, now() + chrono::Duration::minutes(5)).unwrap().unwrap();
    assert_eq!(resolved.state, State::TimeoutPaused);
    assert_eq!(resolved.picked_index, None);
    assert_eq!(totals(&store).timeout_default, 0);
    assert_eq!(totals(&store).timeout_paused, 1);
}

#[test]
fn text_masked_before_store() {
    let (_home, store) = fixture();
    let secret = format!("sk-{}", "x".repeat(40));
    let mut input = args(); input.question = format!("使用 {secret}？"); input.options[0] = secret.clone();
    let ask = store.create(&context("masked"), &input, None, now()).unwrap();
    let text = format!("{{\"api_key\":\"{secret}\"}}");
    let answer = VerifiedAnswer { by: "owner", surface: "telegram", answer: Answer::Text(text), elsewhere: false };
    store.answer(&ask.id, answer, now()).unwrap().unwrap();
    let stored = store.get(&ask.id).unwrap().unwrap();
    assert!(!stored.question.contains(&secret));
    assert!(!stored.options[0].contains(&secret));
    let answer = stored.answer_text.unwrap();
    assert!(!answer.contains(&secret));
    assert!(serde_json::from_str::<serde_json::Value>(&answer).is_ok());
    let conn = store.connection().unwrap();
    let raw: String = conn.query_row("SELECT group_concat(metadata_json) FROM owner_ask_audit", [], |r| r.get(0)).unwrap();
    assert!(!raw.contains(&secret));
    assert!(!raw.contains("question"));
    assert!(!raw.contains("answer_text"));
}

#[test]
fn daily_separates_owner_default_from_timeout_and_survives_purge() {
    let (_home, store) = fixture();
    let later = now() + chrono::Duration::minutes(5);
    let owner = store.create(&context("owner"), &args(), None, now()).unwrap();
    store.answer(&owner.id, answer(1), later).unwrap().unwrap();
    let other = store.create(&context("other"), &args(), None, now()).unwrap();
    let mut pick = answer(0); pick.elsewhere = true;
    assert_eq!(store.answer(&other.id, pick, later).unwrap().unwrap().state, State::AnsweredElsewhere);
    let text = store.create(&context("text"), &args(), None, now()).unwrap();
    let reply = VerifiedAnswer { by: "owner", surface: "webchat", answer: Answer::Text("稍後再討論".into()), elsewhere: false };
    assert_eq!(store.answer(&text.id, reply, later).unwrap().unwrap().state, State::AnsweredText);
    let timeout = store.create(&context("timeout"), &args(), None, now()).unwrap();
    store.timeout(&timeout.id, later).unwrap().unwrap();
    let cancelled = store.create(&context("cancelled"), &args(), None, now()).unwrap();
    store.cancel(&cancelled.id, later).unwrap().unwrap();
    assert!(store.answer(&cancelled.id, answer(1), later).unwrap().is_none());
    let counts = totals(&store);
    assert_eq!((counts.asked, counts.answered, counts.option_answers, counts.picked_default, counts.timeout_default), (5, 3, 2, 1, 1));
    let conn = store.connection().unwrap();
    let raw: String = conn.query_row("SELECT metadata_json FROM owner_ask_audit WHERE ask_id=?1 AND event='owner_ask_answered'",
        [&owner.id], |r| r.get(0)).unwrap();
    let audit: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(audit["picked_index"], 1); assert_eq!(audit["default_index"], 1);
    drop(conn);
    assert_eq!(store.purge_session("session").unwrap(), 5);
    assert_eq!(totals(&store), counts);
}

#[test]
fn sending_completion_cannot_reopen_resolved_ask() {
    let (_home, store) = fixture();
    let ask = store.create(&context("delivery"), &args(), None, now()).unwrap();
    assert!(store.begin_sending(&ask.id).unwrap());
    assert!(!store.begin_sending(&ask.id).unwrap());
    assert_eq!(store.get(&ask.id).unwrap().unwrap().state, State::Sending);
    assert!(store.finish_sending(&ask.id, "telegram").unwrap());
    assert_eq!(store.get(&ask.id).unwrap().unwrap().delivered_surface.as_deref(), Some("telegram"));
    assert!(!store.begin_sending(&ask.id).unwrap(), "a delivered question cannot be claimed again");
    let ask = store.create(&context("delivery-race"), &args(), None, now()).unwrap();
    assert!(store.begin_sending(&ask.id).unwrap());
    store.answer(&ask.id, answer(0), now()).unwrap().unwrap();
    assert!(!store.finish_sending(&ask.id, "webchat").unwrap());
    assert!(!store.begin_sending(&ask.id).unwrap());
}

#[test]
fn migration_idempotent_and_duplicate_turn_refused() {
    let (home, store) = fixture();
    let ask = store.create(&context("unique"), &args(), None, now()).unwrap();
    let reopened = Store::open(home.path()).unwrap();
    assert!(reopened.create(&context("unique"), &args(), None, now()).is_err());
    assert_eq!(reopened.get(&ask.id).unwrap().unwrap().question, ask.question);
    assert_eq!(totals(&store).asked, 1);
    let count: i64 = store.connection().unwrap().query_row("SELECT COUNT(*) FROM owner_ask_migrations WHERE name=?1",
        [MIGRATION], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn unreadable_store_fails_closed_without_recreation() {
    let (home, store) = fixture();
    let ask = store.create(&context("missing"), &args(), None, now()).unwrap();
    let path = sqlite::database_path(home.path(), DATABASE);
    std::fs::rename(&path, path.with_extension("saved")).unwrap();
    assert!(!store.available());
    assert!(store.create(&context("new"), &args(), None, now()).is_err());
    assert!(store.answer(&ask.id, answer(1), now()).is_err());
    assert!(store.timeout(&ask.id, now() + chrono::Duration::minutes(5)).is_err());
    assert!(!path.exists());
    std::fs::write(&path, b"not a sqlite database").unwrap();
    assert!(!store.available());
    assert!(Store::open(home.path()).is_err());
}

#[test]
fn audit_failure_rolls_back_answer_and_counters() {
    let (_home, store) = fixture();
    let ask = store.create(&context("rollback"), &args(), None, now()).unwrap();
    store.connection().unwrap().execute_batch("CREATE TRIGGER reject_audit BEFORE INSERT ON owner_ask_audit
        BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END;").unwrap();
    assert!(store.answer(&ask.id, answer(1), now()).is_err());
    assert_eq!(store.get(&ask.id).unwrap().unwrap().state, State::Waiting);
    assert_eq!(totals(&store).answered, 0);
}

#[test]
fn disabled_config_refuses_create_and_pauses_existing_ask() {
    let (home, store) = fixture();
    let ask = store.create(&context("existing"), &args(), None, now()).unwrap();
    std::fs::write(home.path().join("config.toml"), "[owner_ask]\nenabled=false\ntimeout_action='default'\n").unwrap();
    assert!(store.create(&context("disabled"), &args(), None, now()).is_err());
    assert_eq!(store.timeout(&ask.id, now() + chrono::Duration::minutes(5)).unwrap().unwrap().state, State::TimeoutPaused);
}
