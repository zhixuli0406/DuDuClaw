//! Bounded, ordered timeline traffic with coalesced transient updates.
use super::*;
use crate::channel_reply::{ProgressEvent, StepPhase};
use crate::thinking::{ThinkingKind, ThinkingPhase};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAX_VISIBLE_BLOCKS: usize = 64;
const PROGRESS_CAPACITY: usize = 256;

type SequencedProgress = (Option<u64>, ProgressEvent);

#[derive(Default)]
struct PendingProgress {
    events: VecDeque<SequencedProgress>,
    next_seq: u64,
}

#[derive(Default)]
pub(super) struct ProgressInbox {
    pending: Mutex<PendingProgress>,
    ready: tokio::sync::Notify,
    redacted: AtomicBool,
    overflowed: AtomicBool,
    model: Mutex<Option<String>>,
}

fn timeline(event: &ProgressEvent) -> bool {
    matches!(event, ProgressEvent::Narration(_) | ProgressEvent::Step(_) | ProgressEvent::Thinking(_))
}

fn protected(event: &ProgressEvent) -> bool {
    matches!(event, ProgressEvent::Narration(_))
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

impl ProgressInbox {
    /// Called synchronously by on_progress. Sequence assignment and insertion
    /// share a lock so concurrent callbacks cannot reverse the wire order.
    pub(super) fn push(&self, event: ProgressEvent, dropped: &AtomicU64) {
        if let ProgressEvent::ModelInfo { model } = event {
            *self.model.lock().unwrap() = Some(model);
            return;
        }
        if matches!(&event, ProgressEvent::Thinking(t) if t.kind == ThinkingKind::Redacted) {
            self.redacted.store(true, Ordering::Release);
        }
        let mut pending = self.pending.lock().unwrap();
        if self.overflowed.load(Ordering::Acquire) {
            dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let seq = if timeline(&event) {
            pending.next_seq += 1;
            Some(pending.next_seq)
        } else { None };
        // Updates are snapshots. Move the replacement to its actual arrival
        // position; retaining the old position would reverse seq order.
        if let Some(index) = pending.events.iter().position(|(_, old)| coalesces(old, &event)) {
            pending.events.remove(index);
            dropped.fetch_add(1, Ordering::Relaxed);
        }
        if pending.events.len() == PROGRESS_CAPACITY {
            let evict = pending.events.iter().position(|(_, old)| update(old))
                .or_else(|| pending.events.iter().position(|(_, old)|
                    matches!(old, ProgressEvent::Step(s) if s.phase == StepPhase::End)))
                .or_else(|| pending.events.iter().position(|(_, old)| !protected(old)));
            if let Some(index) = evict {
                pending.events.remove(index);
                dropped.fetch_add(1, Ordering::Relaxed);
            } else if protected(&event) {
                // A synchronous callback cannot await capacity (the consumer
                // can be polling the producer itself). Fail the turn explicitly
                // rather than silently lose protected events or grow unbounded.
                self.overflowed.store(true, Ordering::Release);
                dropped.fetch_add(1, Ordering::Relaxed);
                self.ready.notify_one();
                return;
            } else {
                dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        pending.events.push_back((seq, event));
        self.ready.notify_one();
    }

    pub(super) fn overflowed(&self) -> bool { self.overflowed.load(Ordering::Acquire) }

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
            let _ = sink.send(Message::Text(frame.to_string().into())).await;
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
            withheld: false, source: "claude_cli", ts_ms: 1,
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
        assert!(!inbox.overflowed());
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
        assert!(!inbox.overflowed());
    }

    #[test]
    fn protected_only_saturation_fails_explicitly_without_unbounded_growth() {
        let inbox = ProgressInbox::default();
        let dropped = AtomicU64::new(0);
        for id in 0..=PROGRESS_CAPACITY { inbox.push(narration(id), &dropped); }
        assert!(inbox.overflowed());
        assert_eq!(inbox.pending.lock().unwrap().events.len(), PROGRESS_CAPACITY);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        for id in 0..PROGRESS_CAPACITY {
            assert!(matches!(inbox.try_recv().unwrap().1, ProgressEvent::Narration(n) if n.id == format!("n{id}")));
        }
    }

    #[tokio::test]
    async fn sequenced_frames_survive_the_socket_progress_slot_and_widget_is_filtered() {
        let (tx, mut rx) = outbound_channel();
        let mut sink = TurnSink::new(tx, "s", Some("c".into()), "m");
        let inbox = ProgressInbox::default();
        let mut visible = ThinkingVisibility::default();
        let mut meta = crate::thinking::DoneMetaBuilder::default();
        for (seq, event) in [(1, narration(0)), (2, step(StepPhase::Start)), (3, narration(1))] {
            forward(Some(seq), event, &inbox, &mut visible, &mut meta,
                &mut sink, Some("c".into()), false).await.unwrap();
        }
        forward(Some(4), narration(2), &inbox, &mut visible, &mut meta,
            &mut sink, Some("c".into()), true).await.unwrap();
        sink.frame(ChatMessage::error_coded("test terminal", "test")).await;
        for expected in 1..=3 {
            let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
            let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["seq"], expected);
        }
        let Message::Text(text) = rx.recv().await.unwrap().message else { panic!("text"); };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["type"], "error");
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

/// Drain accepted events before a terminal, including an explicit overflow.
pub(super) async fn drain(
    progress: &ProgressInbox,
    visibility: &mut ThinkingVisibility,
    meta: &mut crate::thinking::DoneMetaBuilder,
    sink: &mut TurnSink,
    conv: Option<String>,
    widget: bool,
) -> Result<(), ()> {
    while let Some((seq, event)) = progress.try_recv() {
        visibility.flush_redaction(progress, sink).await;
        forward(seq, event, progress, visibility, meta, sink, conv.clone(), widget).await?;
    }
    Ok(())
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
) -> Result<(), ()> {
    use crate::channel_reply::ProgressEvent;
    let content = ev.to_display();
    let msg = match ev {
        ProgressEvent::ModelInfo { .. } => return Ok(()),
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
            if widget { return Ok(()); }
            if !thinking_visibility.admit(progress, &t.block_id) {
                sink.progress_dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok(());
            }
            thinking_meta.observe(&t);
            match thinking_frame(t, conv_nonce.clone(), widget) {
                Some(mut frame) => {
                    if let ChatMessage::Thinking { seq: frame_seq, .. } = &mut frame {
                        *frame_seq = seq;
                    }
                    frame
                },
                None => return Ok(()),
            }
        }
        ProgressEvent::Narration(event) => match narration_frame(
            event, seq, conv_nonce.clone(), widget_visitor,
        ) {
            Some(frame) => frame,
            None => return Ok(()),
        },
        // C-P1: structured step boundary → dedicated `step` frame.
        ProgressEvent::Step(step) => ChatMessage::Step {
            seq,
            phase: step.phase.as_str().to_string(),
            tool: step.tool,
            summary: step.summary,
            depth: step.depth,
            ts: step.ts_ms,
            conv: conv_nonce.clone(),
        },
    };
    let json = serde_json::to_string(&msg).map_err(|_| ())?;
    sink.send(Message::Text(json.into())).await
}
