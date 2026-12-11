//! Reconciliation of outbound-gated progress, recorded before queue coalescing.
//! Never accepts runtime/model output: callers use the installed sink's callback.
use crate::channel_reply::{ProgressEvent, StepPhase};
use crate::thinking::{SinkLevel, ThinkingKind};
use serde::{Deserialize, Serialize};

const MAX_ITEMS: usize = 200;
const MAX_BYTES: usize = 32 * 1024;
// Reserve room for the version, employee identity and envelope fields.
const ITEMS_BYTES: usize = MAX_BYTES - 1024;

fn is_false(value: &bool) -> bool { !*value }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TimelineItem {
    pub seq: u64,
    pub kind: String,
    pub id: String,
    pub started_ts: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub withheld: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub depth: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kind_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "is_false", default)]
    pub truncated: bool,
    // Once discarded for size, text must not be reintroduced by an update.
    #[serde(skip)]
    text_discarded: bool,
    #[serde(skip)]
    serialized_bytes: usize,
}

impl TimelineItem {
    fn new(seq: u64, kind: &str, id: String, started_ts: u64) -> Self {
        Self { seq, kind: kind.into(), id, started_ts, text: None, withheld: None,
            tool: None, summary: None, depth: None, phase: None, kind_detail: None,
            duration_ms: None, tokens: None, truncated: false, text_discarded: false, serialized_bytes: 0 }
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    next_seq: u64,
    items: Vec<TimelineItem>,
    truncated: bool,
    thinking_revoked: bool,
    item_bytes: usize,
}

impl Timeline {
    /// Called under the inbox lock: record and assign seq before any eviction.
    pub(super) fn record(&mut self, event: &ProgressEvent) -> Option<u64> {
        if !matches!(event, ProgressEvent::Narration(_) | ProgressEvent::Step(_)
            | ProgressEvent::Thinking(_) | ProgressEvent::TodoUpdate { .. }
            | ProgressEvent::AnswerDelta(_) | ProgressEvent::AnswerReset { .. }) { return None; }
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        // Answer frames share wire order, but never enter persisted process data.
        if matches!(event, ProgressEvent::AnswerDelta(_) | ProgressEvent::AnswerReset { .. }) {
            return Some(seq);
        }
        match event {
            ProgressEvent::Narration(n) => {
                let index = self.upsert(seq, "narration", &n.id, n.ts_ms);
                self.update(index, |item| {
                    // Withheld is authoritative even if a malformed callback has text.
                    item.text = if n.withheld || item.text_discarded { None } else { n.text.clone() };
                    item.withheld = Some(n.withheld);
                    item.truncated |= n.truncated;
                });
            }
            ProgressEvent::Thinking(t) => {
                if t.kind == ThinkingKind::Redacted {
                    // Match ProgressInbox's whole-turn barrier, including already
                    // evicted blocks and all future ids. No unbounded id set.
                    self.thinking_revoked = true;
                    for index in 0..self.items.len() {
                        if self.items[index].kind == "thinking" {
                            self.update(index, |item| {
                                item.text = None;
                                item.kind_detail = Some("redacted".into());
                            });
                        }
                    }
                }
                let revoked = self.thinking_revoked;
                let index = self.upsert(seq, "thinking", &t.block_id, t.started_at.unwrap_or_else(crate::thinking::now_ms));
                self.update(index, |item| {
                    item.phase = Some(t.phase.as_str().into());
                    item.kind_detail = Some(if revoked { "redacted" } else { t.kind.as_str() }.into());
                    // The gate emits complete snapshots. A text-less snapshot
                    // revokes the prior text too (for example a tightened ceiling).
                    item.text = if revoked || item.text_discarded { None } else { t.text.clone() };
                    if t.duration_ms.is_some() { item.duration_ms = t.duration_ms; }
                    if t.tokens.is_some() { item.tokens = t.tokens; }
                    item.truncated |= t.truncated;
                });
            }
            ProgressEvent::Step(s) => {
                let open = if s.phase == StepPhase::End {
                    self.items.iter().rposition(|item| item.kind == "step"
                        && item.tool.as_deref() == Some(s.tool.as_str()) && item.depth == Some(s.depth)
                        && item.phase.as_deref() == Some("start"))
                } else { None };
                if let Some(index) = open {
                    self.update(index, |item| {
                        item.phase = Some("end".into());
                        item.duration_ms = Some(s.ts_ms.saturating_sub(item.started_ts));
                    });
                } else {
                    let mut item = TimelineItem::new(seq, "step", format!("s{seq}"), s.ts_ms);
                    item.tool = Some(s.tool.clone());
                    item.summary = s.summary.as_ref().map(|summary| crate::thinking::sanitize::mask_text(
                        &crate::run_steps::mask_secretish(summary), None,
                    ));
                    item.depth = Some(s.depth);
                    item.phase = Some(s.phase.as_str().into());
                    self.push(item);
                }
            }
            ProgressEvent::TodoUpdate { .. } => {
                let index = self.upsert(seq, "todo", "todo", crate::thinking::now_ms());
                self.update(index, |item| item.text = Some(event.to_display()));
            }
            _ => unreachable!(),
        }
        self.bound();
        // Todo remains a legacy progress frame with no wire seq; its first
        // timeline position still shares this turn's monotonic sequence.
        (!matches!(event, ProgressEvent::TodoUpdate { .. })).then_some(seq)
    }

    fn upsert(&mut self, seq: u64, kind: &str, id: &str, ts: u64) -> usize {
        let index = match self.items.iter().position(|item| item.kind == kind && item.id == id) {
            Some(index) => index,
            None => {
                self.push(TimelineItem::new(seq, kind, id.into(), ts));
                self.items.len() - 1
            }
        };
        index
    }

    fn push(&mut self, mut item: TimelineItem) {
        item.serialized_bytes = serialized_size(&item);
        self.item_bytes += item.serialized_bytes;
        self.items.push(item);
    }

    fn update(&mut self, index: usize, mutate: impl FnOnce(&mut TimelineItem)) {
        let item = &mut self.items[index];
        self.item_bytes -= item.serialized_bytes;
        mutate(item);
        item.serialized_bytes = serialized_size(item);
        self.item_bytes += item.serialized_bytes;
    }

    fn over_budget(&self) -> bool {
        // Array brackets and commas preserve the previous serialized budget.
        self.items.len() > MAX_ITEMS
            || self.item_bytes + 2 + self.items.len().saturating_sub(1) > ITEMS_BYTES
    }

    fn bound(&mut self) {
        if !self.over_budget() { return; }
        self.truncated = true;
        // Shed content in priority order, preserving timing/token metadata.
        for index in 0..self.items.len() {
            if self.items[index].kind == "thinking" && self.items[index].text.is_some() {
                self.update(index, |item| {
                    item.text = None;
                    item.truncated = true;
                    item.text_discarded = true;
                });
            }
            if !self.over_budget() { return; }
        }
        for index in 0..self.items.len() {
            if self.items[index].kind == "step" && self.items[index].summary.is_some() {
                self.update(index, |item| {
                    item.summary = None;
                    item.truncated = true;
                });
            }
            if !self.over_budget() { return; }
        }
        // Final truncation drops whole oldest items; never splits UTF-8 or JSON.
        while !self.items.is_empty() && self.over_budget() {
            self.item_bytes -= self.items.remove(0).serialized_bytes;
        }
    }

    pub(super) fn process(&self, level: SinkLevel, agent: Option<&str>, widget: bool) -> Option<serde_json::Value> {
        if widget || level == SinkLevel::Signal || agent.is_some_and(|id| id.len() > 256) { return None; }
        let items = filter_for(level, &self.items);
        if items.is_empty() { return None; }
        let value = serde_json::json!({ "version": 1, "agent": agent,
            "items": items, "truncated": self.truncated });
        (serde_json::to_vec(&value).ok()?.len() <= MAX_BYTES).then_some(value)
    }
}

/// Count only changed items, without allocating a serialized copy under the
/// inbox lock. TimelineItem contains only infallibly serializable primitives.
fn serialized_size(item: &TimelineItem) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut counter = Counter(0);
    if serde_json::to_writer(&mut counter, item).is_err() { return ITEMS_BYTES + 1; }
    counter.0
}

/// Used both for terminal reconciliation and P8's read-time history projection.
/// Unknown kinds are never replayed. Signal is never a dashboard audience.
pub(crate) fn filter_for(level: SinkLevel, items: &[TimelineItem]) -> Vec<TimelineItem> {
    items.iter().filter_map(|item| {
        match (level, item.kind.as_str()) {
            (SinkLevel::Signal, _) => return None,
            (_, "step" | "todo") => {},
            (SinkLevel::Summary | SinkLevel::Status, "narration" | "thinking") => {},
            _ => return None,
        }
        let mut item = item.clone();
        if item.kind == "thinking" && level != SinkLevel::Summary {
            item.text = None;
            item.phase = None;
            item.kind_detail = None;
            item.summary = None;
            item.tool = None;
            item.depth = None;
            item.withheld = None;
        }
        if item.kind_detail.as_deref() == Some("redacted") || item.withheld == Some(true) {
            item.text = None;
        }
        Some(item)
    }).collect()
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
