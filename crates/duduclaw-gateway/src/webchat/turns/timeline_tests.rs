use super::*;
use crate::channel_reply::{NarrationEvent, StepEvent};
use crate::thinking::{ThinkingEvent, ThinkingPhase};

fn narration(id: usize, text: &str) -> ProgressEvent {
    ProgressEvent::Narration(NarrationEvent {
        id: format!("n{id}"), text: Some(text.into()), withheld: false,
        truncated: false, source: "test", ts_ms: 10,
    })
}

fn step(phase: StepPhase, ts_ms: u64) -> ProgressEvent {
    ProgressEvent::Step(StepEvent {
        phase, tool: "Read".into(), summary: Some("token=private-token 查看📁".into()),
        depth: 0, ts_ms,
    })
}

fn thinking(id: &str, kind: ThinkingKind, text: Option<&str>) -> ProgressEvent {
    let mut event = ThinkingEvent::new(id, ThinkingPhase::End, kind, "test");
    event.text = text.map(str::to_owned);
    event.duration_ms = Some(20);
    event.tokens = Some(3);
    ProgressEvent::Thinking(event)
}

#[test]
fn upsert_keeps_first_position_and_masks_steps() {
    let mut recorder = Timeline::default();
    assert_eq!(recorder.record(&narration(0, "說明")), Some(1));
    assert_eq!(recorder.record(&step(StepPhase::Start, 10)), Some(2));
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some("摘要")));
    recorder.record(&step(StepPhase::End, 40));
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some("最後摘要")));
    let items = filter_for(SinkLevel::Summary, &recorder.items);
    assert_eq!(items.len(), 3);
    assert_eq!(items[1].duration_ms, Some(30));
    assert!(!items[1].summary.as_ref().unwrap().contains("private-token"));
    assert!(items[1].summary.as_ref().unwrap().contains("查看📁"));
    assert_eq!(items[2].seq, 3);
    assert_eq!(items[2].text.as_deref(), Some("最後摘要"));
}

#[test]
fn redaction_cannot_resurrect_text_even_after_eviction() {
    let mut recorder = Timeline::default();
    recorder.record(&thinking("before", ThinkingKind::Summary, Some("old")));
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some("secret")));
    recorder.record(&thinking("t1", ThinkingKind::Summary, Some("later")));
    recorder.record(&thinking("t0", ThinkingKind::Redacted, None));
    for id in 0..250 { recorder.record(&narration(id, "說明")); }
    recorder.record(&thinking("t1", ThinkingKind::Summary, Some("resurrected")));
    recorder.record(&thinking("new", ThinkingKind::Summary, Some("future")));
    assert!(recorder.items.iter().filter(|i| i.kind == "thinking").all(|i|
        i.text.is_none() && i.kind_detail.as_deref() == Some("redacted")));
    assert!(!serde_json::to_string(&recorder.items).unwrap().contains("resurrected"));
}

#[test]
fn limits_remove_thinking_then_oldest_step_summary_then_items() {
    let mut recorder = Timeline::default();
    recorder.record(&step(StepPhase::Start, 10));
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some(&"思📁".repeat(10000))));
    assert!(recorder.items.iter().find(|i| i.kind == "thinking").unwrap().text.is_none());
    assert!(recorder.items[0].summary.is_some());
    for id in 0..200 { recorder.record(&narration(id, &"說明📁\n\"".repeat(100))); }
    assert!(recorder.truncated);
    assert!(recorder.items.len() <= MAX_ITEMS);
    let value = recorder.process(SinkLevel::Summary, Some("a"), false).unwrap();
    assert!(serde_json::to_vec(&value).unwrap().len() <= MAX_BYTES);
    assert_eq!(value["truncated"], true);
}

#[test]
fn filters_do_not_mutate_recorded_values_and_widget_has_no_process() {
    let mut recorder = Timeline::default();
    recorder.record(&narration(0, "說明"));
    recorder.record(&step(StepPhase::Start, 10));
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some("摘要")));
    recorder.record(&ProgressEvent::TodoUpdate { todos: vec![] });
    let status = filter_for(SinkLevel::Status, &recorder.items);
    let t = status.iter().find(|i| i.kind == "thinking").unwrap();
    assert!(t.text.is_none());
    assert_eq!(t.duration_ms, Some(20));
    assert_eq!(t.tokens, Some(3));
    assert_eq!(status.len(), 4);
    assert_eq!(filter_for(SinkLevel::Off, &recorder.items).len(), 2);
    assert!(filter_for(SinkLevel::Signal, &recorder.items).is_empty());
    assert!(recorder.process(SinkLevel::Summary, Some("a"), true).is_none());
    assert!(recorder.process(SinkLevel::Signal, Some("a"), false).is_none());
    assert!(recorder.items.iter().any(|i| i.text.as_deref() == Some("摘要")));
}

#[test]
fn todo_snapshot_and_withheld_narration_replace_previous_text() {
    let mut recorder = Timeline::default();
    recorder.record(&ProgressEvent::TodoUpdate { todos: vec![] });
    recorder.record(&ProgressEvent::TodoUpdate { todos: vec![crate::channel_reply::TodoItem {
        content: "已檢查".into(), status: "completed".into(), active_form: None,
    }] });
    recorder.record(&narration(0, "old"));
    let mut revoked = narration(0, "must not survive");
    if let ProgressEvent::Narration(n) = &mut revoked { n.withheld = true; }
    recorder.record(&revoked);
    assert_eq!(recorder.items.len(), 2);
    assert_eq!(recorder.items[0].seq, 1);
    assert!(recorder.items[0].text.as_ref().unwrap().contains("已檢查"));
    assert!(recorder.items[1].text.is_none());
}

#[test]
fn reconciliation_survives_queue_loss_with_matching_frame_sequences() {
    use std::sync::atomic::AtomicU64;
    let inbox = super::super::progress::ProgressInbox::default();
    let dropped = AtomicU64::new(0);
    for id in 0..300 { inbox.push(narration(id, "說明"), &dropped); }
    let value = inbox.process(SinkLevel::Summary, Some("a"), false).unwrap();
    let items = value["items"].as_array().unwrap();
    assert_eq!(items.len(), MAX_ITEMS);
    while let Some((seq, event)) = inbox.try_recv() {
        if let ProgressEvent::Narration(n) = event {
            if let Some(item) = items.iter().find(|i| i["id"] == n.id) {
                assert_eq!(item["seq"].as_u64(), seq);
            }
        }
    }
    assert_eq!(items.last().unwrap()["seq"], 300);
}

#[test]
fn byte_budget_sheds_oldest_step_summaries_before_whole_items() {
    let mut recorder = Timeline::default();
    recorder.record(&step(StepPhase::Start, 10));
    recorder.record(&step(StepPhase::Start, 20));
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some("摘要")));
    recorder.record(&narration(0, ""));
    let before = serde_json::to_vec(&recorder.items).unwrap().len();
    let mut without_text = recorder.items.clone();
    without_text.iter_mut().find(|i| i.id == "t0").unwrap().text = None;
    let saving = before - serde_json::to_vec(&without_text).unwrap().len();
    // Account for the truncated flag added when the thinking text is shed.
    let filler = "x".repeat(ITEMS_BYTES - before + saving + 1);
    recorder.record(&narration(0, &filler));
    assert!(recorder.items.iter().find(|i| i.id == "s1").unwrap().summary.is_none());
    assert!(recorder.items.iter().find(|i| i.id == "s2").unwrap().summary.is_some());
    assert!(recorder.items.iter().find(|i| i.id == "t0").unwrap().text.is_none());
    assert_eq!(recorder.items.len(), 4);
}

#[test]
fn widget_recorder_is_disabled_and_finish_keeps_reconciliation() {
    use std::sync::atomic::AtomicU64;
    let dropped = AtomicU64::new(0);
    let widget = super::super::progress::ProgressInbox::new(false);
    widget.push(narration(0, "hidden"), &dropped);
    assert!(widget.process(SinkLevel::Summary, Some("a"), false).is_none());
    let inbox = super::super::progress::ProgressInbox::default();
    inbox.push(narration(0, "說明"), &dropped);
    inbox.finish(&dropped);
    let value = inbox.process(SinkLevel::Summary, Some("a"), false).unwrap();
    assert_eq!(value["items"][0]["seq"], 1);
    assert_eq!(value["items"][0]["text"], "說明");
}

#[tokio::test]
async fn assistant_done_process_matches_forwarded_frames_and_omits_widget_process() {
    use super::super::progress::{forward, ProgressInbox, ThinkingVisibility};
    use crate::webchat::ChatMessage;
    use axum::extract::ws::Message;
    let (tx, mut rx) = super::super::outbound_channel();
    let mut sink = super::super::TurnSink::new(tx, "webchat:s", None, "m").acknowledged();
    let inbox = ProgressInbox::default();
    let mut visible = ThinkingVisibility::default();
    let mut meta = crate::thinking::DoneMetaBuilder::default();
    for event in [narration(0, "先查看"), step(StepPhase::Start, 10),
        thinking("t0", ThinkingKind::Summary, Some("摘要")), narration(1, "已查看")]
    {
        inbox.push(event, &sink.progress_dropped);
    }
    while let Some((seq, event)) = inbox.try_recv() {
        forward(seq, event, &inbox, &mut visible, &mut meta, &mut sink, None, false).await;
    }
    inbox.finish(&sink.progress_dropped);
    let make_done = |widget| ChatMessage::AssistantDone {
        process: inbox.process(SinkLevel::Summary, Some("a"), widget),
        content: "答案".into(), tokens_used: 1, conv: None, model: None,
        artifact: None, agent: Some("a".into()), agent_name: None, citations: None,
        thinking: None, task: None, cards: None,
    };
    let done = serde_json::to_value(make_done(false)).unwrap();
    assert_eq!(done["type"], "assistant_done");
    assert_eq!(done["process"]["version"], 1);
    for item in done["process"]["items"].as_array().unwrap() {
        let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
        let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(frame["seq"], item["seq"]);
        assert_eq!(frame["type"], item["kind"]);
    }
    assert!(serde_json::to_value(make_done(true)).unwrap().get("process").is_none());
}

#[test]
fn textless_gated_snapshot_clears_previous_thinking_text() {
    let mut recorder = Timeline::default();
    recorder.record(&thinking("t0", ThinkingKind::Summary, Some("previous")));
    recorder.record(&thinking("t0", ThinkingKind::Summary, None));
    assert!(recorder.items[0].text.is_none());
}

#[test]
fn incremental_bytes_preserve_exact_budget_boundary() {
    let mut recorder = Timeline::default();
    recorder.record(&narration(0, ""));
    let overhead = serde_json::to_vec(&recorder.items).unwrap().len();
    let text = "x".repeat(ITEMS_BYTES - overhead);
    recorder.record(&narration(0, &text));
    assert_eq!(serde_json::to_vec(&recorder.items).unwrap().len(), ITEMS_BYTES);
    assert_eq!(recorder.item_bytes + 2, ITEMS_BYTES);
    assert!(!recorder.over_budget());
    assert!(!recorder.truncated);
    recorder.record(&narration(0, &(text + "x")));
    assert!(recorder.truncated);
    assert!(recorder.items.is_empty());
    assert_eq!(recorder.item_bytes, 0);
}

#[test]
fn incremental_bytes_follow_updates_redaction_and_eviction() {
    let mut recorder = Timeline::default();
    let check = |recorder: &Timeline| {
        assert_eq!(recorder.item_bytes + 2 + recorder.items.len().saturating_sub(1),
            serde_json::to_vec(&recorder.items).unwrap().len());
    };
    for event in [narration(0, "引號\"\n🦀"), step(StepPhase::Start, 10),
        step(StepPhase::End, 20), thinking("t", ThinkingKind::Summary, Some("摘要🦀")),
        thinking("u", ThinkingKind::Summary, Some("另一個摘要")),
        thinking("t", ThinkingKind::Redacted, None), ProgressEvent::TodoUpdate { todos:vec![] }] {
        recorder.record(&event);
        check(&recorder);
    }
    for id in 0..MAX_ITEMS + 5 {
        recorder.record(&narration(id, &"多行\n\"🦀".repeat(100)));
        check(&recorder);
    }
}
