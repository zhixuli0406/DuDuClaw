//! Bounded, ordered timeline traffic with coalesced transient updates.
use super::*;
use crate::channel_reply::{ProgressEvent, StepPhase};
use crate::thinking::{ThinkingKind, ThinkingPhase};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAX_VISIBLE_BLOCKS: usize = 64;
const PROGRESS_CAPACITY: usize = 256;
// Match the gate's 24,000 character ceiling even for four-byte UTF-8 text.
const ANSWER_BYTES_CAPACITY: usize = 24_000 * 4;

type SequencedProgress = (Option<u64>, ProgressEvent);

#[derive(Default)]
struct PendingProgress {
    events: VecDeque<SequencedProgress>,
    timeline: super::timeline::Timeline,
    answer_stopped: bool,
    answer_bytes: usize,
}

pub(super) struct ProgressInbox {
    record_timeline: bool,
    pending: Mutex<PendingProgress>,
    ready: tokio::sync::Notify,
    redacted: AtomicBool,
    model: Mutex<Option<String>>,
}

fn protected(event: &ProgressEvent) -> bool {
    matches!(event, ProgressEvent::Narration(_) | ProgressEvent::AnswerDelta(_)
        | ProgressEvent::AnswerReset { .. })
        || matches!(event, ProgressEvent::Thinking(t) if t.kind == ThinkingKind::Redacted)
}

fn update(event: &ProgressEvent) -> bool {
    matches!(event, ProgressEvent::Thinking(t)
        if t.phase == ThinkingPhase::Update && t.kind != ThinkingKind::Redacted)
}

fn coalesces(a: &ProgressEvent, b: &ProgressEvent) -> bool {
    match (a, b) {
        (ProgressEvent::Thinking(a), ProgressEvent::Thinking(b)) =>
            a.phase == ThinkingPhase::Update && b.phase == ThinkingPhase::Update
                && a.kind != ThinkingKind::Redacted && b.kind != ThinkingKind::Redacted
                && a.block_id == b.block_id,
        (ProgressEvent::Keepalive, ProgressEvent::Keepalive)
        | (ProgressEvent::TodoUpdate { .. }, ProgressEvent::TodoUpdate { .. })
        | (ProgressEvent::Interim { .. }, ProgressEvent::Interim { .. })
        | (ProgressEvent::ToolUse { .. }, ProgressEvent::ToolUse { .. }) => true,
        _ => false,
    }
}

impl Default for ProgressInbox {
    fn default() -> Self { Self::new(true) }
}

impl ProgressInbox {
    pub(super) fn new(record_timeline: bool) -> Self {
        Self { record_timeline, pending: Mutex::default(), ready: tokio::sync::Notify::new(),
            redacted: AtomicBool::new(false), model: Mutex::new(None) }
    }

    pub(super) fn process(&self, level: crate::thinking::SinkLevel, agent: Option<&str>, widget: bool) -> Option<serde_json::Value> {
        self.pending.lock().ok()?.timeline.process(level, agent, widget)
    }

    /// Called synchronously by on_progress. Sequence assignment and insertion
    /// share a lock so concurrent callbacks cannot reverse the wire order.
    pub(super) fn push(&self, mut event: ProgressEvent, dropped: &AtomicU64) {
        if let ProgressEvent::ModelInfo { model } = event {
            *self.model.lock().unwrap() = Some(model);
            return;
        }
        if matches!(&event, ProgressEvent::Thinking(t) if t.kind == ThinkingKind::Redacted) {
            self.redacted.store(true, Ordering::Release);
        }
        let mut pending = self.pending.lock().unwrap();
        if let ProgressEvent::AnswerDelta(delta) = &event {
            if pending.answer_stopped {
                dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            pending.answer_bytes = pending.answer_bytes.saturating_add(delta.text.len());
            if pending.answer_bytes > ANSWER_BYTES_CAPACITY {
                dropped.fetch_add(1, Ordering::Relaxed);
                event = ProgressEvent::AnswerReset { reason: "overflow" };
            }
        }
        if matches!(&event, ProgressEvent::AnswerReset { .. }) {
            if pending.answer_stopped { return; }
            pending.answer_stopped = true;
        }
        let seq = if self.record_timeline { pending.timeline.record(&event) } else { None };
        // Only adjacent answer deltas may concatenate. Crossing a narration,
        // thinking or tool boundary would change the visible order.
        if let (Some((old_seq, ProgressEvent::AnswerDelta(old))), ProgressEvent::AnswerDelta(new))
            = (pending.events.back_mut(), &event)
        {
            if old.block == new.block && old.epoch == new.epoch {
                old.text.push_str(&new.text);
                old.ts_ms = new.ts_ms;
                *old_seq = seq;
                return;
            }
        }
        // Updates are snapshots. Move the replacement to its actual arrival
        // position; retaining the old position would reverse seq order.
        if let Some(index) = pending.events.iter().position(|(_, old)| coalesces(old, &event)) {
            pending.events.remove(index);
            dropped.fetch_add(1, Ordering::Relaxed);
        }
        if pending.events.len() == PROGRESS_CAPACITY {
            if matches!(&event, ProgressEvent::AnswerDelta(_))
                && pending.events.iter().all(|(_, old)| protected(old))
            {
                dropped.fetch_add(1, Ordering::Relaxed);
                pending.answer_stopped = true;
                event = ProgressEvent::AnswerReset { reason: "overflow" };
            }
            let evict = pending.events.iter().position(|(_, old)| update(old))
                .or_else(|| pending.events.iter().position(|(_, old)|
                    matches!(old, ProgressEvent::Step(s) if s.phase == StepPhase::End)))
                .or_else(|| pending.events.iter().position(|(_, old)| !protected(old)))
                .or_else(|| pending.events.iter().position(|(_, old)| matches!(old, ProgressEvent::Narration(_))))
                // A reset invalidates queued answer text, so it can replace a
                // delta. Redaction's atomic barrier survives an evicted marker.
                .or_else(|| matches!(&event, ProgressEvent::AnswerReset { .. }).then(||
                    pending.events.iter().position(|(_, old)| matches!(old,
                        ProgressEvent::AnswerDelta(_) | ProgressEvent::Thinking(_)))).flatten())
                .or_else(|| matches!(&event, ProgressEvent::Thinking(t) if t.kind == ThinkingKind::Redacted).then(||
                    pending.events.iter().position(|(_, old)| matches!(old,
                        ProgressEvent::Thinking(t) if t.kind == ThinkingKind::Redacted))).flatten());
            if let Some(index) = evict {
                pending.events.remove(index);
                dropped.fetch_add(1, Ordering::Relaxed);
            } else {
                dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        pending.events.push_back((seq, event));
        self.ready.notify_one();
    }

    pub(super) fn try_recv(&self) -> Option<SequencedProgress> {
        self.pending.lock().unwrap().events.pop_front()
    }

    pub(super) async fn recv(&self) -> SequencedProgress {
        loop {
            let ready = self.ready.notified();
            if let Some(event) = self.try_recv() { return event; }
            ready.await;
        }
    }

    pub(super) fn finish(&self, dropped: &AtomicU64) -> Option<String> {
        let mut pending = self.pending.lock().unwrap();
        dropped.fetch_add(pending.events.len() as u64, Ordering::Relaxed);
        pending.events.clear();
        self.model.lock().unwrap().take()
    }
}

#[derive(Default)]
pub(super) struct ThinkingVisibility {
    blocks: Vec<String>,
    revoked: bool,
}

impl ThinkingVisibility {
    pub(super) fn admit(&mut self, inbox: &ProgressInbox, block: &str) -> bool {
        if self.revoked || inbox.redacted.load(Ordering::Acquire) { return false; }
        if !self.blocks.iter().any(|seen| seen == block) {
            if self.blocks.len() == MAX_VISIBLE_BLOCKS { return false; }
            self.blocks.push(block.into());
        }
        true
    }

    pub(super) async fn flush_redaction(&mut self, inbox: &ProgressInbox, sink: &mut TurnSink) {
        if self.revoked || !inbox.redacted.load(Ordering::Acquire) { return; }
        self.revoked = true;
        // Every previously admitted block is bounded and cleared, including a
        // snapshot already in the writer. Later thinking is suppressed entirely.
        for block in &self.blocks {
            let frame = serde_json::json!({
                "type":"thinking", "phase":"end", "kind":"redacted", "block":block,
            });
            if sink.send(Message::Text(frame.to_string().into())).await.is_err() {
                sink.progress_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thinking::{ThinkingEvent, ThinkingKind, ThinkingPhase};

    fn narration(id: usize) -> ProgressEvent {
        ProgressEvent::Narration(crate::channel_reply::NarrationEvent {
            id: format!("n{id}"), text: Some("先查看資料".into()),
            withheld: false, truncated: false, source: "claude_cli", ts_ms: 1,
        })
    }

    fn thinking(block: &str, phase: ThinkingPhase) -> ProgressEvent {
        ProgressEvent::Thinking(ThinkingEvent::new(block, phase, ThinkingKind::Summary, "test"))
    }

    fn step(phase: StepPhase) -> ProgressEvent {
        ProgressEvent::Step(crate::channel_reply::StepEvent {
            phase, tool: "Read".into(), summary: None, depth: 0, ts_ms: 2,
        })
    }

    fn answer(block: usize, epoch: u64, text: &str) -> ProgressEvent {
        ProgressEvent::AnswerDelta(crate::channel_reply::AnswerDeltaEvent {
            block, epoch, text: text.into(), ts_ms: 3,
        })
    }

    #[test]
    fn answer_delta_coalesces_by_concat() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        for event in [answer(0, 0, "你"), answer(0, 0, "好📁"), narration(0),
            answer(0, 0, "後"), answer(1, 0, "段"), answer(1, 1, "重試")]
        {
            inbox.push(event, &dropped);
        }
        let (seq, event) = inbox.try_recv().unwrap();
        assert_eq!(seq, Some(2));
        assert!(matches!(event, ProgressEvent::AnswerDelta(d) if d.text == "你好📁"));
        assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::Narration(_)));
        for (expected_seq, block, epoch, text) in [(4, 0, 0, "後"), (5, 1, 0, "段"), (6, 1, 1, "重試")] {
            let (seq, event) = inbox.try_recv().unwrap();
            assert_eq!(seq, Some(expected_seq));
            assert!(matches!(event, ProgressEvent::AnswerDelta(d)
                if d.block == block && d.epoch == epoch && d.text == text));
        }
        assert!(inbox.try_recv().is_none());
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        let process = inbox.process(crate::thinking::SinkLevel::Summary, None, false).unwrap();
        let items = process["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "narration");
    }

    #[test]
    fn answer_delta_never_evicted_by_steps() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        for block in 0..PROGRESS_CAPACITY { inbox.push(answer(block, 0, "答"), &dropped); }
        for _ in 0..1000 {
            inbox.push(step(StepPhase::Start), &dropped);
            inbox.push(step(StepPhase::End), &dropped);
        }
        assert_eq!(inbox.pending.lock().unwrap().events.len(), PROGRESS_CAPACITY);
        for block in 0..PROGRESS_CAPACITY {
            assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::AnswerDelta(d) if d.block == block));
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 2000);
    }

    #[tokio::test]
    async fn overflow_emits_reset_and_stops() {
        let inbox = ProgressInbox::default();
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "webchat:member", Some("c".into()), "m").acknowledged();
        let mut visibility = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        for block in 0..=PROGRESS_CAPACITY { inbox.push(answer(block, 0, "答"), &sink.progress_dropped); }
        inbox.push(answer(PROGRESS_CAPACITY + 1, 0, "discard"), &sink.progress_dropped);
        assert_eq!(inbox.pending.lock().unwrap().events.len(), PROGRESS_CAPACITY);
        let mut resets = 0;
        let mut chunks = 0;
        while let Some((seq, event)) = inbox.try_recv() {
            if matches!(event, ProgressEvent::AnswerReset { reason: "overflow" }) { resets += 1; }
            forward(seq, event, &inbox, &mut visibility, &mut meta, &mut sink, Some("c".into()), false).await;
            let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "assistant_chunk" { chunks += 1; }
            else {
                assert_eq!(value["type"], "assistant_stream_reset");
                assert_eq!(value["reason"], "overflow");
            }
        }
        assert_eq!(chunks, PROGRESS_CAPACITY - 1);
        assert_eq!(resets, 1);
        inbox.push(answer(999, 0, "still stopped"), &sink.progress_dropped);
        assert!(inbox.try_recv().is_none());
    }

    #[tokio::test]
    async fn widget_drops_answer_frames() {
        for (session, widget) in [("webchat:visitor", true), ("odoolivechat:visitor", false), ("ag-ui:session", false)] {
            let (tx, mut rx) = outbound_channel();
            let mut sink = TurnSink::new(tx, session, None, "m");
            let inbox = ProgressInbox::default();
            let mut visible = ThinkingVisibility::default();
            let mut meta = crate::thinking::DoneMetaBuilder::default();
            for event in [answer(0, 0, "hidden"), ProgressEvent::AnswerReset { reason: "withheld" }] {
                forward(Some(1), event, &inbox, &mut visible, &mut meta, &mut sink, None, widget).await;
            }
            sink.frame(ChatMessage::error_coded("sentinel", "test")).await;
            let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
            assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"], "error");
        }
    }

    #[tokio::test]
    async fn answer_frames_share_timeline_order_and_member_correlation() {
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "webchat:member", Some("c".into()), "m").acknowledged();
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        for event in [narration(0), answer(0, 0, "first"), step(StepPhase::Start),
            thinking("t", ThinkingPhase::Start), answer(1, 0, "second")]
        {
            inbox.push(event, &sink.progress_dropped);
        }
        drain(&inbox, &mut visible, &mut meta, &mut sink, Some("c".into()), false).await;
        sink.frame(ChatMessage::AssistantDone {
            content: "authoritative".into(), tokens_used: 1, model: None,
            conv: Some("c".into()), agent: None, artifact: None, citations: None,
            thinking: None, task: None, cards: None, process: None, agent_name: None,
        }).await;
        for (index, kind) in ["narration", "assistant_chunk", "step", "thinking", "assistant_chunk", "assistant_done"].iter().enumerate() {
            let frame = rx.recv().await.unwrap();
            assert!(frame.ack.is_none());
            let Message::Text(text) = frame.message else { panic!("text"); };
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["type"], *kind);
            assert_eq!(value["session_id"], "webchat:member");
            assert_eq!(value["conv"], "c");
            assert_eq!(value["msg_id"], "m");
            if index < 5 { assert_eq!(value["seq"], index + 1); }
            if *kind == "assistant_done" { assert_eq!(value["content"], "authoritative"); }
        }
    }

    #[test]
    fn concatenated_answer_bytes_are_bounded() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        let text = "字".repeat(ANSWER_BYTES_CAPACITY / 3);
        inbox.push(answer(0, 0, &text), &dropped);
        inbox.push(answer(0, 0, "overflow"), &dropped);
        inbox.push(answer(0, 0, "later"), &dropped);
        assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::AnswerDelta(d) if d.text.len() == ANSWER_BYTES_CAPACITY));
        assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::AnswerReset { reason: "overflow" }));
        assert!(inbox.try_recv().is_none());
    }

    #[tokio::test]
    async fn slow_consumer_preserves_narration_boundaries_and_redaction_in_order() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        inbox.push(narration(0), &dropped);
        inbox.push(step(StepPhase::Start), &dropped);
        inbox.push(thinking("t0", ThinkingPhase::Start), &dropped);
        for _ in 0..1000 { inbox.push(thinking("t0", ThinkingPhase::Update), &dropped); }
        inbox.push(thinking("t0", ThinkingPhase::End), &dropped);
        inbox.push(narration(1), &dropped);
        inbox.push(ProgressEvent::Thinking(ThinkingEvent::new(
            "t0", ThinkingPhase::End, ThinkingKind::Redacted, "test",
        )), &dropped);
        for _ in 0..1000 { inbox.push(ProgressEvent::Keepalive, &dropped); }
        let mut got = Vec::new();
        while let Some(event) = inbox.try_recv() { got.push(event); }
        assert_eq!(got.len(), 8);
        assert!(matches!(&got[0].1, ProgressEvent::Narration(n) if n.id == "n0"));
        assert!(matches!(&got[1].1, ProgressEvent::Step(s) if s.phase == StepPhase::Start));
        assert!(matches!(&got[5].1, ProgressEvent::Narration(n) if n.id == "n1"));
        assert!(matches!(&got[6].1, ProgressEvent::Thinking(t) if t.kind == ThinkingKind::Redacted));
        let seq: Vec<u64> = got.iter().filter_map(|(seq, _)| *seq).collect();
        assert!(seq.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(dropped.load(Ordering::Relaxed), 1998);
    }

    #[test]
    fn updates_coalesce_per_block_and_move_to_their_arrival_position() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        inbox.push(thinking("a", ThinkingPhase::Update), &dropped);
        inbox.push(narration(0), &dropped);
        inbox.push(thinking("b", ThinkingPhase::Update), &dropped);
        inbox.push(thinking("a", ThinkingPhase::Update), &dropped);
        assert_eq!(inbox.try_recv().unwrap().0, Some(2));
        assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::Thinking(t) if t.block_id == "b"));
        assert_eq!(inbox.try_recv().unwrap().0, Some(4));
        assert!(inbox.try_recv().is_none());
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn capacity_evicts_updates_before_step_end_and_preserves_protected_events() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        inbox.push(step(StepPhase::End), &dropped);
        inbox.push(thinking("t0", ThinkingPhase::Update), &dropped);
        for id in 0..PROGRESS_CAPACITY - 2 { inbox.push(narration(id), &dropped); }
        inbox.push(narration(254), &dropped);
        assert!(matches!(inbox.pending.lock().unwrap().events.front().unwrap().1,
            ProgressEvent::Step(_)));
        inbox.push(ProgressEvent::Thinking(ThinkingEvent::new(
            "t0", ThinkingPhase::End, ThinkingKind::Redacted, "test",
        )), &dropped);
        let pending = inbox.pending.lock().unwrap();
        assert_eq!(pending.events.len(), PROGRESS_CAPACITY);
        assert!(pending.events.iter().all(|(_, event)| protected(event)));
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn protected_only_saturation_evicts_oldest_narration_without_unbounded_growth() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        for id in 0..=PROGRESS_CAPACITY { inbox.push(narration(id), &dropped); }
        assert_eq!(inbox.pending.lock().unwrap().events.len(), PROGRESS_CAPACITY);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        for id in 1..=PROGRESS_CAPACITY {
            assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::Narration(n) if n.id == format!("n{id}")));
        }
    }

    #[tokio::test]
    async fn redaction_only_saturation_keeps_barrier_and_counts_drops() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        let mut visible = ThinkingVisibility::default();
        assert!(visible.admit(&inbox, "visible"));
        for id in 0..=PROGRESS_CAPACITY {
            inbox.push(ProgressEvent::Thinking(ThinkingEvent::new(
                &format!("r{id}"), ThinkingPhase::End, ThinkingKind::Redacted, "test",
            )), &dropped);
        }
        inbox.push(narration(0), &dropped);
        assert_eq!(inbox.pending.lock().unwrap().events.len(), PROGRESS_CAPACITY);
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
        assert_eq!(inbox.pending.lock().unwrap().events.front().unwrap().0, Some(2));
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "s", None, "m").acknowledged();
        // Even clearing all queued markers cannot erase the revocation signal.
        inbox.finish(&dropped);
        visible.flush_redaction(&inbox, &mut sink).await;
        assert!(!visible.admit(&inbox, "later"));
        let frame = rx.recv().await.unwrap();
        assert!(frame.ack.is_none());
        let Message::Text(text) = frame.message else { panic!("text"); };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["kind"], "redacted");
        assert_eq!(value["block"], "visible");
    }

    #[tokio::test]
    async fn sequenced_frames_survive_the_socket_progress_slot_and_widget_is_filtered() {
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "s", Some("c".into()), "m").acknowledged();
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        for (seq, event) in [(1, narration(0)), (2, step(StepPhase::Start)),
            (3, thinking("t0", ThinkingPhase::Start)), (4, narration(1))] {
            forward(Some(seq), event, &inbox, &mut visible, &mut meta,
                &mut sink, Some("c".into()), false).await;
        }
        forward(Some(5), narration(2), &inbox, &mut visible, &mut meta,
            &mut sink, Some("c".into()), true).await;
        for event in [step(StepPhase::Start), step(StepPhase::End)] {
            forward(Some(6), event, &inbox, &mut visible, &mut meta,
                &mut sink, Some("c".into()), true).await;
        }
        sink.frame(ChatMessage::error_coded("test terminal", "test")).await;
        for expected in 1..=4 {
            let frame = rx.recv().await.unwrap();
            assert!(frame.ack.is_none());
            let Message::Text(text) = frame.message else { panic!("text"); };
            let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["seq"], expected);
        }
        let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"], "error");
    }

    #[tokio::test]
    async fn step_frame_masks_raw_callback_summaries() {
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "s", None, "m").acknowledged();
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        let mut event = step(StepPhase::Start);
        if let ProgressEvent::Step(step) = &mut event {
            step.summary = Some("curl token=private-frame-token 查詢📁".into());
        }
        forward(Some(1), event, &inbox, &mut visible, &mut meta, &mut sink, None, false).await;
        let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
        let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(frame["type"], "step");
        let summary = frame["summary"].as_str().unwrap();
        assert!(!summary.contains("private-frame-token"));
        assert!(summary.contains("查詢📁"));
    }

    #[tokio::test(start_paused = true)]
    async fn saturated_timeline_drain_delivers_answer_without_ack_waits() {
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "s", None, "m").acknowledged();
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        for id in 0..=PROGRESS_CAPACITY { inbox.push(narration(id), &sink.progress_dropped); }
        let started = tokio::time::Instant::now();
        drain(&inbox, &mut visible, &mut meta, &mut sink, None, false).await;
        assert_eq!(tokio::time::Instant::now(), started);
        // One inbox eviction, then all frames beyond the socket lane capacity.
        let expected = 1 + PROGRESS_CAPACITY - super::super::outbound::CONTROL_CAPACITY;
        assert_eq!(sink.progress_dropped.load(Ordering::Relaxed), expected as u64);
        let answer = tokio::spawn(async move {
            sink.send(Message::Text(r#"{"type":"assistant_done","content":"answer"}"#.into())).await
        });
        for expected_seq in 2..=super::super::outbound::CONTROL_CAPACITY + 1 {
            let frame = rx.recv().await.unwrap();
            assert!(frame.ack.is_none());
            let Message::Text(text) = frame.message else { panic!("text"); };
            assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["seq"], expected_seq);
        }
        let frame = rx.recv().await.unwrap();
        let Message::Text(text) = &frame.message else { panic!("text"); };
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["type"], "assistant_done");
        assert_eq!(value["content"], "answer");
        assert_eq!(value["progress_dropped"], expected);
        assert!(frame.ack.is_some());
        assert!(!answer.is_finished());
        let accepting = futures_util::sink::unfold((), |(), _: Message| async { Ok::<_, ()>(()) });
        frame.deliver(&mut BoundedSocketSink(Box::pin(accepting))).await.unwrap();
        answer.await.unwrap().unwrap();
        assert_eq!(tokio::time::Instant::now(), started);
    }

    #[tokio::test]
    async fn closed_timeline_sink_counts_drops_and_drain_continues() {
        let (tx, rx) = outbound_channel();
        drop(rx);
        let mut sink = TurnSink::new(tx, "s", None, "m").acknowledged();
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        inbox.push(narration(0), &sink.progress_dropped);
        inbox.push(step(StepPhase::Start), &sink.progress_dropped);
        inbox.push(thinking("t0", ThinkingPhase::Start), &sink.progress_dropped);
        drain(&inbox, &mut visible, &mut meta, &mut sink, None, false).await;
        assert!(inbox.try_recv().is_none());
        assert_eq!(sink.progress_dropped.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn overwritten_redaction_is_drained_before_terminal_even_when_work_finishes() {
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "s", None, "m");
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        assert!(visible.admit(&inbox, "t0"));
        // A previously visible snapshot is also pending in the outbound slot.
        sink.send(Message::Text(r#"{"type":"thinking","block":"t0","kind":"summary","text":"old"}"#.into())).await.unwrap();
        inbox.push(ProgressEvent::Thinking(ThinkingEvent::new(
            "t0", ThinkingPhase::End, ThinkingKind::Redacted, "test",
        )), &sink.progress_dropped);
        for _ in 0..1000 { inbox.push(ProgressEvent::Keepalive, &sink.progress_dropped); }
        // Exercise the same final drain used when work wins the select race.
        inbox.finish(&sink.progress_dropped);
        let mut protected_sink = sink.clone().acknowledged();
        tokio::time::timeout(std::time::Duration::from_millis(100),
            visible.flush_redaction(&inbox, &mut protected_sink)).await
            .expect("redaction must enqueue as control without waiting for ack");
        assert!(!visible.admit(&inbox, "t1"));
        sink.send(Message::Text(r#"{"type":"progress"}"#.into())).await.unwrap();
        sink.send(Message::Text(r#"{"type":"assistant_done"}"#.into())).await.unwrap();
        let frame = rx.recv().await.unwrap();
        assert!(frame.ack.is_none());
        let Message::Text(text) = frame.message else { panic!("text"); };
        let clear: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(clear["kind"], "redacted");
        assert_eq!(clear["block"], "t0");
        let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"], "assistant_done");
    }

    #[test]
    fn tracked_thinking_blocks_are_bounded() {
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        for index in 0..MAX_VISIBLE_BLOCKS { assert!(visible.admit(&inbox, &index.to_string())); }
        assert!(!visible.admit(&inbox, "overflow"));
        assert!(visible.admit(&inbox, "0"));
        assert_eq!(visible.blocks.len(), MAX_VISIBLE_BLOCKS);
    }
}

/// Drain accepted events best-effort without delaying the answer for socket acks.
pub(super) async fn drain(
    progress: &ProgressInbox,
    visibility: &mut ThinkingVisibility,
    meta: &mut crate::thinking::DoneMetaBuilder,
    sink: &mut TurnSink,
    conv: Option<String>,
    widget: bool,
) {
    while let Some((seq, event)) = progress.try_recv() {
        visibility.flush_redaction(progress, sink).await;
        forward(seq, event, progress, visibility, meta, sink, conv.clone(), widget).await;
    }
}

/// Forward one sequenced event without allowing widget narration or bypassing
/// the existing non-lossy redaction barrier.
pub(super) async fn forward(
    seq: Option<u64>,
    ev: ProgressEvent,
    progress: &ProgressInbox,
    thinking_visibility: &mut ThinkingVisibility,
    thinking_meta: &mut crate::thinking::DoneMetaBuilder,
    sink: &mut TurnSink,
    conv_nonce: Option<String>,
    widget_visitor: bool,
) {
    use crate::channel_reply::ProgressEvent;
    let content = ev.to_display();
    let msg = match ev {
        ProgressEvent::AnswerDelta(_) | ProgressEvent::AnswerReset { .. }
            if widget_visitor || !sink.answer_session() => return,
        ProgressEvent::AnswerDelta(delta) => ChatMessage::AssistantChunk {
            content: delta.text, conv: conv_nonce.clone(), seq,
            block: Some(delta.block), epoch: Some(delta.epoch),
        },
        ProgressEvent::AnswerReset { reason } => ChatMessage::AssistantStreamReset {
            conv: conv_nonce.clone(), reason: reason.into(),
        },
        ProgressEvent::ModelInfo { .. } => return,
        ProgressEvent::ToolUse { tool, detail } => ChatMessage::Progress {
            content, kind: Some("tool".into()), tool: Some(tool), detail,
            conv: conv_nonce.clone(),
        },
        ProgressEvent::TodoUpdate { .. } => ChatMessage::Progress {
            content, kind: Some("todo".into()), tool: None, detail: None,
            conv: conv_nonce.clone(),
        },
        ProgressEvent::Keepalive => ChatMessage::Progress {
            content, kind: Some("keepalive".into()), tool: None, detail: None,
            conv: conv_nonce.clone(),
        },
        ProgressEvent::Interim { .. } => ChatMessage::Progress {
            content, kind: Some("status".into()), tool: None, detail: None,
            conv: conv_nonce.clone(),
        },
        // Already gated (masked / truncated) by the
        // turn's thinking sink; widget visitors get
        // nothing at all.
        ProgressEvent::Thinking(t) => {
            let widget = widget_visitor;
            if widget { return; }
            if !thinking_visibility.admit(progress, &t.block_id) {
                sink.progress_dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            thinking_meta.observe(&t);
            match thinking_frame(t, conv_nonce.clone(), widget) {
                Some(mut frame) => {
                    if let ChatMessage::Thinking { seq: frame_seq, .. } = &mut frame {
                        *frame_seq = seq;
                    }
                    frame
                },
                None => return,
            }
        }
        ProgressEvent::Narration(event) => match narration_frame(
            event, seq, conv_nonce.clone(), widget_visitor,
        ) {
            Some(frame) => frame,
            None => return,
        },
        // C-P1: structured step boundary → dedicated `step` frame.
        ProgressEvent::Step(_) if widget_visitor => return,
        ProgressEvent::Step(step) => ChatMessage::Step {
            seq,
            phase: step.phase.as_str().to_string(),
            tool: step.tool,
            summary: step.summary.map(|summary| crate::thinking::sanitize::mask_text(
                &crate::run_steps::mask_secretish(&summary), None,
            )),
            depth: step.depth,
            ts: step.ts_ms,
            conv: conv_nonce.clone(),
        },
    };
    let sent = match serde_json::to_string(&msg) {
        Ok(json) => sink.send(Message::Text(json.into())).await,
        Err(_) => Err(()),
    };
    if sent.is_err() { sink.progress_dropped.fetch_add(1, Ordering::Relaxed); }
}
