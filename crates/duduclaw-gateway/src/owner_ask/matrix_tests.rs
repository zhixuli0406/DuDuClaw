//! Three sources × three outcomes. Persistence, the sticky tool pause, resume,
//! approval separation, `[owner_ask]` timeouts and stats are checked together.
use chrono::Utc;
use super::{
    background, channel, chat, config::TimeoutAction, dispatch_barrier, schedule, state::{Answer, State, VerifiedAnswer},
    surface, test_support::Fixture, timeout,
};
use super::route::Kind;

#[derive(Clone, Copy)]
enum Source { Chat, Goal, Schedule }

#[derive(Clone, Copy)]
enum Outcome { OptionClick, FreeText, Timeout(TimeoutAction) }

fn kind_of(source: Source) -> Kind {
    match source { Source::Chat => Kind::Chat, Source::Goal => Kind::Goal, Source::Schedule => Kind::Schedule }
}

fn write_policy(home: &std::path::Path, policy: TimeoutAction) {
    let action = match policy { TimeoutAction::Default => "default", TimeoutAction::Pause => "pause" };
    std::fs::write(home.join("config.toml"), format!("[owner_ask]\ntimeout_action='{action}'\n[people]\nmember_threads=true\n")).unwrap();
}

async fn bind_goal(f: &Fixture) {
    let tasks = crate::task_store::TaskStore::open(f.home.path()).unwrap();
    let mut task = crate::task_store::TaskRow::new(f.ask.ref_id.clone(), "Report".into(), "Prepare".into(),
        "medium".into(), "worker".into(), "owner".into());
    task.goal_mode = true;
    task.status = "in_progress".into();
    task.claimed_by = Some("worker".into());
    task.on_behalf_of = Some(format!("user:{}", f.user));
    tasks.insert_task(&task).await.unwrap();
    tasks.bind_owner_ask(&f.ask).await.unwrap();
}

async fn bind_schedule(f: &Fixture) {
    let source = f.ask.execution_source.clone().unwrap();
    crate::execution_source::scope("worker", Some(source), async {
        let row = crate::cron_store::CronStore::open(f.home.path()).unwrap().get(&f.ask.ref_id).await.unwrap().unwrap();
        let run = schedule::start(f.home.path(), &row, "Continue the report").unwrap().unwrap();
        schedule::bind(f.home.path(), &f.ask).unwrap();
        schedule::finish(f.home.path(), &run, "已讀取原始資料，但尚未寄出。").unwrap().unwrap();
    }).await;
    let runs = schedule::active_runs(f.home.path()).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].prior_attempt.contains("尚未寄出"));
}

fn sticky_pause(home: &std::path::Path, turn: &str) {
    let lease = dispatch_barrier::acquire(home, "worker", turn, true).unwrap();
    assert!(dispatch_barrier::acquire(home, "worker", turn, false).is_err(), "further tool calls stay blocked while the question is pending");
    assert!(dispatch_barrier::mark_attempt(home, "worker", turn).unwrap());
    assert!(lease.attempted().unwrap());
    drop(lease);
    assert!(dispatch_barrier::attempted(home, "worker", turn).unwrap(), "the pause remains after the ask returns");
    assert!(dispatch_barrier::acquire(home, "worker", turn, false).is_err());
}

async fn deliver_persisted(f: &Fixture) {
    let before = f.store.get(&f.ask.id).unwrap().unwrap();
    assert_eq!(before.state, State::Waiting);
    assert!(before.delivered_surface.is_none(), "the question row exists before any card is sent");
    let targets = surface::candidates(f.home.path(), &before, Utc::now()).await.unwrap();
    match before.kind.as_str() {
        "chat" => {
            assert_eq!(targets[0].session.as_deref(), Some(f.session.as_str()));
            let (_id, text) = chat::finish_turn(&f.context(), &f.session, "worker", &before.turn_id, Some(&f.generation), false)
                .await.unwrap().unwrap();
            assert!(text.contains(&before.question));
            let after = f.store.get(&before.id).unwrap().unwrap();
            assert_eq!(after.id, before.id);
            assert_eq!(after.delivered_surface.as_deref(), Some(f.session.as_str()));
        }
        "schedule" => {
            assert!(targets.is_empty(), "the legacy schedule has no routed delivery proof");
            assert!(channel::deliver(f.home.path(), &before).await.is_err());
            let after = f.store.get(&before.id).unwrap().unwrap();
            assert_eq!(after.id, before.id);
            assert_eq!(after.question, before.question);
            assert!(after.delivered_surface.is_none());
        }
        "goal" => {
            let _ = channel::deliver(f.home.path(), &before).await;
            let after = f.store.get(&before.id).unwrap().unwrap();
            assert_eq!(after.id, before.id);
            assert_eq!(after.question, before.question);
        }
        other => panic!("unexpected source {other}"),
    }
}

fn assert_not_grant(prompt: &str) {
    assert!(prompt.contains("不核准任何待審批動作"));
    assert!(prompt.contains("不改變你的權限"));
}

async fn resume_count(f: &Fixture) -> i64 {
    f.store.connection().unwrap().query_row("SELECT count(*) FROM owner_ask_chat_resume", [], |r| r.get(0)).unwrap()
}

async fn apply_answer(f: &Fixture, outcome: Outcome) {
    let answer = match outcome {
        Outcome::OptionClick => Answer::Option(0),
        Outcome::FreeText => Answer::Text("改成直式表格".into()),
        Outcome::Timeout(_) => unreachable!("timeout is applied by the deadline engine"),
    };
    match f.ask.kind.as_str() {
        "chat" => {
            let resolved = f.store.answer_and_queue_chat(&f.ask.id, VerifiedAnswer {
                by: &f.user, surface: "webchat", answer, elsewhere: false,
            }, Utc::now()).unwrap().unwrap();
            let prompt = chat::answer_prompt(&resolved);
            assert_not_grant(&prompt);
            match outcome {
                Outcome::OptionClick => {
                    assert_eq!(resolved.state, State::AnsweredOption);
                    assert_eq!(resolved.picked_index, Some(0));
                    assert!(prompt.contains("picked=\"0\""));
                    assert!(prompt.contains("Text"));
                }
                Outcome::FreeText => {
                    assert_eq!(resolved.state, State::AnsweredText);
                    assert!(resolved.free_text);
                    assert!(resolved.picked_index.is_none());
                    assert!(prompt.contains("free_text"));
                    assert!(prompt.contains("改成直式表格"));
                }
                Outcome::Timeout(_) => unreachable!(),
            }
            let queued: String = f.store.connection().unwrap().query_row(
                "SELECT state FROM owner_ask_chat_resume WHERE ask_id=?1", [&f.ask.id], |r| r.get(0)).unwrap();
            assert_eq!(queued, "pending");
            assert!(f.store.answer(&f.ask.id, VerifiedAnswer {
                by: &f.user, surface: "webchat", answer: Answer::Option(1), elsewhere: false,
            }, Utc::now()).unwrap().is_none());
        }
        "goal" => {
            background::answer(f.home.path(), &f.ask.id, &f.user, "dashboard", answer, None).await.unwrap();
            let resolved = f.store.get(&f.ask.id).unwrap().unwrap();
            let prompt = chat::answer_prompt(&resolved);
            assert_not_grant(&prompt);
            let task = crate::task_store::TaskStore::open(f.home.path()).unwrap().get_task(&f.ask.ref_id).await.unwrap().unwrap();
            assert_eq!(task.status, "pending");
            let feedback = task.judge_feedback.unwrap();
            assert!(feedback.contains(&prompt.as_str()));
            match outcome {
                Outcome::OptionClick => assert!(feedback.contains("picked=\"0\"") && feedback.contains("Text")),
                Outcome::FreeText => assert!(feedback.contains("free_text") && feedback.contains("改成直式表格")),
                Outcome::Timeout(_) => unreachable!(),
            }
            assert!(background::answer(f.home.path(), &f.ask.id, &f.user, "dashboard", Answer::Option(1), None).await.is_err());
            assert!(!crate::task_store::TaskStore::open(f.home.path()).unwrap().apply_owner_ask_resolution(&resolved).await.unwrap());
        }
        "schedule" => {
            background::answer(f.home.path(), &f.ask.id, &f.user, "dashboard", answer, None).await.unwrap();
            let resolved = f.store.get(&f.ask.id).unwrap().unwrap();
            let prompt = chat::answer_prompt(&resolved);
            assert_not_grant(&prompt);
            let run = schedule::active_runs(f.home.path()).unwrap().remove(0);
            assert!(schedule::claim(f.home.path(), &run).unwrap());
            let resumed = schedule::resume_prompt(f.home.path(), &run).unwrap();
            assert!(resumed.contains("<prior_attempt>"));
            assert!(resumed.contains("尚未寄出"));
            assert!(resumed.contains(&prompt.as_str()));
            match outcome {
                Outcome::OptionClick => assert!(resumed.contains("picked=\"0\"")),
                Outcome::FreeText => assert!(resumed.contains("改成直式表格")),
                Outcome::Timeout(_) => unreachable!(),
            }
            assert!(!schedule::claim(f.home.path(), &run).unwrap());
        }
        other => panic!("unexpected source {other}"),
    }
}

async fn apply_timeout(f: &Fixture, policy: TimeoutAction) {
    write_policy(f.home.path(), policy);
    assert_eq!(super::config::Config::load(f.home.path(), "worker").timeout_action, policy);
    duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
    timeout::tick(f.home.path(), Utc::now()).await.unwrap();
    let resolved = f.store.get(&f.ask.id).unwrap().unwrap();
    match policy {
        TimeoutAction::Default => {
            assert_eq!(resolved.state, State::TimeoutDefault);
            assert_eq!(resolved.picked_index, Some(resolved.default_index));
            if !timeout::notice_sent(f.home.path(), &f.ask.id).unwrap() {
                match f.ask.kind.as_str() {
                    "chat" => panic!("chat timeout notice is delivered on the webchat session before resume"),
                    "goal" | "schedule" => {
                        assert!(!timeout::continuation_ready(f.home.path(), &f.ask.id).unwrap());
                        timeout::mark_notice_sent(f.home.path(), &f.ask.id).unwrap();
                        timeout::tick(f.home.path(), Utc::now()).await.unwrap();
                    }
                    other => panic!("unexpected source {other}"),
                }
            }
            assert!(timeout::notice_sent(f.home.path(), &f.ask.id).unwrap());
            assert!(timeout::continuation_ready(f.home.path(), &f.ask.id).unwrap());
            let prompt = chat::answer_prompt(&f.store.get(&f.ask.id).unwrap().unwrap());
            assert!(prompt.contains("by=\"timeout\""));
            assert_not_grant(&prompt);
            match f.ask.kind.as_str() {
                "chat" => {
                    assert!(f.sessions.get_messages(&f.session).await.unwrap().iter().any(|row| row.content.contains("採用預設選項：Table")));
                    let queued: String = f.store.connection().unwrap().query_row(
                        "SELECT state FROM owner_ask_chat_resume WHERE ask_id=?1", [&f.ask.id], |r| r.get(0)).unwrap();
                    assert_eq!(queued, "pending");
                }
                "goal" => {
                    let task = crate::task_store::TaskStore::open(f.home.path()).unwrap().get_task(&f.ask.ref_id).await.unwrap().unwrap();
                    assert_eq!(task.status, "pending");
                    assert!(task.judge_feedback.unwrap().contains("by=\"timeout\""));
                }
                "schedule" => {
                    let run = schedule::active_runs(f.home.path()).unwrap().remove(0);
                    assert!(schedule::claim(f.home.path(), &run).unwrap());
                    let resumed = schedule::resume_prompt(f.home.path(), &run).unwrap();
                    assert!(resumed.contains("by=\"timeout\""));
                    assert!(resumed.contains("<prior_attempt>"));
                    assert_not_grant(&resumed);
                    assert!(!schedule::claim(f.home.path(), &run).unwrap());
                }
                other => panic!("unexpected source {other}"),
            }
        }
        TimeoutAction::Pause => {
            assert_eq!(resolved.state, State::TimeoutPaused);
            assert!(resolved.picked_index.is_none());
            assert!(!timeout::continuation_ready(f.home.path(), &f.ask.id).unwrap());
            match f.ask.kind.as_str() {
                "chat" => {
                    assert_eq!(resume_count(f).await, 0);
                    assert!(f.sessions.get_messages(&f.session).await.unwrap().iter().any(|row| row.content.contains("AI 已停下")));
                }
                "goal" => {
                    let task = crate::task_store::TaskStore::open(f.home.path()).unwrap().get_task(&f.ask.ref_id).await.unwrap().unwrap();
                    assert_eq!(task.status, "needs_human");
                    assert_eq!(task.pause_reason.as_deref(), Some("blocked_needs_decision"));
                }
                "schedule" => {
                    let run = schedule::active_runs(f.home.path()).unwrap().remove(0);
                    assert!(!schedule::claim(f.home.path(), &run).unwrap());
                    assert!(schedule::resume_prompt(f.home.path(), &run).is_err());
                }
                other => panic!("unexpected source {other}"),
            }
        }
    }
}

fn assert_stats(f: &Fixture, outcome: Outcome) {
    let stats = f.store.stats(&["worker".into()], 7, Utc::now()).unwrap();
    assert_eq!(stats.len(), 1);
    let row = &stats[0];
    assert_eq!(row.asked, 1);
    match outcome {
        Outcome::OptionClick => {
            assert_eq!(row.answered, 1);
            assert_eq!(row.option_answers, 1);
            assert_eq!(row.picked_default, 0);
            assert_eq!(row.timeout_default, 0);
            assert_eq!(row.timeout_paused, 0);
        }
        Outcome::FreeText => {
            assert_eq!(row.answered, 1);
            assert_eq!(row.option_answers, 0);
            assert_eq!(row.picked_default, 0);
            assert_eq!(row.timeout_default, 0);
            assert_eq!(row.timeout_paused, 0);
        }
        Outcome::Timeout(TimeoutAction::Default) => {
            assert_eq!(row.answered, 0);
            assert_eq!(row.option_answers, 0);
            assert_eq!(row.picked_default, 0);
            assert_eq!(row.timeout_default, 1);
            assert_eq!(row.timeout_paused, 0);
        }
        Outcome::Timeout(TimeoutAction::Pause) => {
            assert_eq!(row.answered, 0);
            assert_eq!(row.option_answers, 0);
            assert_eq!(row.picked_default, 0);
            assert_eq!(row.timeout_default, 0);
            assert_eq!(row.timeout_paused, 1);
        }
    }
}

async fn run_case(source: Source, outcome: Outcome) {
    let f = Fixture::new(kind_of(source)).await;
    match source {
        Source::Chat => {}
        Source::Goal => bind_goal(&f).await,
        Source::Schedule => bind_schedule(&f).await,
    }
    let persisted = f.store.get(&f.ask.id).unwrap().unwrap();
    assert_eq!(persisted.state, State::Waiting);
    assert!(persisted.delivered_surface.is_none());
    sticky_pause(f.home.path(), &persisted.turn_id);
    let broker = crate::approval::ApprovalBroker::open(f.home.path()).unwrap();
    let approval = broker.request("worker", "mcp_call", "Write requires approval",
        serde_json::json!({"name":"write_file","arguments":{"path":"report.txt","content":"test"}}), 300).await.unwrap();
    deliver_persisted(&f).await;
    match outcome {
        Outcome::OptionClick | Outcome::FreeText => apply_answer(&f, outcome).await,
        Outcome::Timeout(policy) => apply_timeout(&f, policy).await,
    }
    let row = broker.get(&approval).await.unwrap().unwrap();
    assert_eq!(row.status, crate::approval::ApprovalStatus::Pending);
    assert!(row.decided_by.is_none());
    assert_stats(&f, outcome);
}

#[tokio::test]
async fn matrix_chat_option_click() { run_case(Source::Chat, Outcome::OptionClick).await; }

#[tokio::test]
async fn matrix_chat_free_text() { run_case(Source::Chat, Outcome::FreeText).await; }

#[tokio::test]
async fn matrix_chat_timeout_honours_default() {
    run_case(Source::Chat, Outcome::Timeout(TimeoutAction::Default)).await;
}

#[tokio::test]
async fn matrix_goal_option_click() { run_case(Source::Goal, Outcome::OptionClick).await; }

#[tokio::test]
async fn matrix_goal_free_text() { run_case(Source::Goal, Outcome::FreeText).await; }

#[tokio::test]
async fn matrix_goal_timeout_honours_pause() {
    run_case(Source::Goal, Outcome::Timeout(TimeoutAction::Pause)).await;
}

#[tokio::test]
async fn matrix_schedule_option_click() { run_case(Source::Schedule, Outcome::OptionClick).await; }

#[tokio::test]
async fn matrix_schedule_free_text() { run_case(Source::Schedule, Outcome::FreeText).await; }

#[tokio::test]
async fn matrix_schedule_timeout_honours_default() {
    run_case(Source::Schedule, Outcome::Timeout(TimeoutAction::Default)).await;
}
