//! A read-only [`ChatProvider`] decorator that reports a tool loop's
//! reasoning as thinking events, interim text as gated narration, and tool
//! boundaries through the sink step channel.
//!
//! Wraps the provider a `duduclaw-llm` tool loop calls (openai-compat
//! runtime, operator Direct-API loop). It never changes a request or the
//! response handed back to the loop: reasoning parts (and their signatures /
//! redacted data) go back exactly as the provider returned them — only a
//! read-only copy of the text is reported, and signatures are never read.
//!
//! - Default: after each `complete()`, every `Reasoning` part is one block
//!   (`text_kind`, or `Omitted` when empty), every `RedactedReasoning` part a
//!   `Redacted` block; for open models (`Raw`) a leading inline `<think>`
//!   block in the answer text is reported too.
//! - `live` providers, when the turn's viewer reads thinking or answers live:
//!   the call goes through the
//!   provider's `stream()` instead, `ReasoningDelta`s (and inline `<think>`
//!   text) are reported as they arrive. Answer text enters the answer gate
//!   with one block per tool-loop round, and the stream's final
//!   [`StreamEvent::Done`] response is what the loop gets.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use duduclaw_llm::{ChatProvider, ChatRequest, ChatResponse, ContentPart, LlmError, StopReason, StreamEvent};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;

use crate::channel_reply::{StepEvent, StepPhase, summarize_tool_input};

use super::event::ThinkingKind;
use super::recorder::Recorder;
use super::think_tags::{ThinkSplitter, leading_think_text};

/// See the module docs.
pub struct ReasoningTap<P> {
    inner: P,
    text_kind: ThinkingKind,
    live: bool,
    /// One recorder for the whole loop, so block ids stay unique across
    /// rounds.
    rec: Mutex<Recorder>,
    process: Arc<LoopProcess>,
    answer: super::answer_stream::AnswerProducer,
    answer_block: std::sync::atomic::AtomicUsize,
}

impl<P> ReasoningTap<P> {
    /// `source` names the producer (`openai_compat`, `anthropic_api`);
    /// `text_kind` is what a reasoning text is (`Raw` for open models,
    /// `Summary` for vendor summaries); `live` allows the streaming path.
    pub fn new(inner: P, source: &'static str, text_kind: ThinkingKind, live: bool) -> Self {
        Self::with_recorder(inner, Recorder::new(source), text_kind, live)
    }

    pub fn with_recorder(inner: P, rec: Recorder, text_kind: ThinkingKind, live: bool) -> Self {
        Self {
            inner,
            text_kind,
            live,
            rec: Mutex::new(rec),
            process: Arc::new(LoopProcess::default()),
            answer: super::answer_stream::AnswerProducer::default(),
            answer_block: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn rec(&self) -> std::sync::MutexGuard<'_, Recorder> {
        self.rec.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Report a finished response's reasoning (non-streaming path).
    fn report_parts(&self, resp: &ChatResponse) {
        let mut rec = self.rec();
        let mut any = false;
        for part in &resp.parts {
            match part {
                ContentPart::Reasoning { text, .. } => {
                    any = true;
                    let shown = Some(text.as_str()).filter(|t| !t.trim().is_empty());
                    let kind = if shown.is_some() {
                        self.text_kind
                    } else {
                        ThinkingKind::Omitted
                    };
                    rec.oneshot(kind, shown, None);
                }
                ContentPart::RedactedReasoning { .. } => {
                    any = true;
                    rec.oneshot(ThinkingKind::Redacted, None, None);
                }
                _ => {}
            }
        }
        if !any && self.text_kind == ThinkingKind::Raw {
            if let Some(inline) = leading_think_text(&resp.text()) {
                rec.oneshot(ThinkingKind::Raw, Some(inline), None);
            }
        }
    }

    /// Drain a stream, reporting reasoning as it arrives; the `Done`
    /// response is returned untouched.
    async fn drain(
        &self,
        req: &ChatRequest,
        mut stream: BoxStream<'static, Result<StreamEvent, LlmError>>,
        block: usize,
    ) -> Result<ChatResponse, LlmError> {
        let mut splitter = ThinkSplitter::new();
        let mut live_text = false;
        while let Some(ev) = stream.next().await {
            let ev = match ev {
                Ok(ev) => ev,
                Err(e) => {
                    self.close_open();
                    return Err(e);
                }
            };
            if self.answer.is_stale() {
                if let StreamEvent::Done(resp) = ev {
                    return Ok(with_estimated_usage(req, resp));
                }
                continue;
            }
            match ev {
                StreamEvent::ReasoningDelta(d) => {
                    live_text |= self.live_delta(&d);
                }
                StreamEvent::TextDelta(t) if self.text_kind == ThinkingKind::Raw => {
                    let reasoning = splitter.push(&t);
                    live_text |= self.live_delta(&reasoning);
                    self.answer.emit(&splitter.take_answer(), block, "llm_api");
                }
                StreamEvent::TextDelta(t) => {
                    self.answer.emit(&t, block, "llm_api");
                }
                StreamEvent::ToolCallStart { .. } => {
                    self.answer.flush();
                }
                StreamEvent::Done(resp) => {
                    let tail = splitter.finish();
                    live_text |= self.live_delta(&tail);
                    self.answer.flush();
                    let mut rec = self.rec();
                    if rec.is_open() {
                        rec.end_as(self.text_kind, None, None);
                    }
                    drop(rec);
                    if !live_text {
                        self.report_parts(&resp);
                    }
                    self.process.report(&resp, req);
                    return Ok(with_estimated_usage(req, resp));
                }
                _ => {}
            }
        }
        // A stream without its `Done` event is a broken response.
        self.close_open();
        Err(LlmError::Parse("stream ended without a final response".into()))
    }

    fn close_open(&self) {
        let mut rec = self.rec();
        if rec.is_open() {
            rec.end_as(self.text_kind, None, None);
        }
    }

    /// Report one live reasoning delta; `true` when it carried text.
    fn live_delta(&self, delta: &str) -> bool {
        if delta.is_empty() {
            return false;
        }
        let mut rec = self.rec();
        if !rec.is_open() {
            rec.start(self.text_kind);
        }
        rec.delta(delta);
        true
    }
}

/// Side-channel state only: never edits provider responses or arguments.
#[derive(Default)]
struct LoopProcess {
    pending: Mutex<Vec<StepEvent>>,
}

impl LoopProcess {
    fn end_steps(&self) {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|p| p.into_inner()));
        for mut step in pending {
            step.phase = StepPhase::End;
            step.summary = None;
            step.ts_ms = super::now_ms();
            super::emit_step(step);
        }
    }

    fn report(&self, response: &ChatResponse, request: &ChatRequest) {
        super::set_step_tools(request.tools.iter().map(|tool| tool.name.as_str()));
        if response.stop != StopReason::ToolUse {
            return;
        }
        for part in &response.parts {
            if let ContentPart::Text(text) = part {
                super::emit_narration(text, "tool_loop");
            }
        }
        for part in &response.parts {
            if let ContentPart::ToolCall { name, args, .. } = part {
                super::note_dispatch_tool(name);
                let step = StepEvent {
                    phase: StepPhase::Start,
                    tool: name.clone(),
                    summary: summarize_tool_input(&serde_json::json!({"input": args})),
                    // Calls in one response are siblings, not nested calls.
                    depth: 0,
                    ts_ms: super::now_ms(),
                };
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).push(step.clone());
                super::emit_step(step);
            }
        }
    }
}

impl<P> Drop for ReasoningTap<P> {
    fn drop(&mut self) {
        self.process.end_steps();
    }
}

/// A streamed response whose provider sent no usage chunk (input and output
/// both 0) gets a token estimate instead of 0, and the call is flagged as
/// estimated for cost telemetry (`cost_telemetry::mark_usage_estimated`).
/// A response that carries any usage is returned unchanged.
fn with_estimated_usage(req: &ChatRequest, mut resp: ChatResponse) -> ChatResponse {
    if resp.usage.input_tokens != 0 || resp.usage.output_tokens != 0 {
        return resp;
    }
    let output: u64 = resp
        .parts
        .iter()
        .map(|p| match p {
            ContentPart::Text(t) => duduclaw_llm::estimate_tokens(t),
            ContentPart::Reasoning { text, .. } => duduclaw_llm::estimate_tokens(text),
            ContentPart::ToolCall { name, args, .. } => {
                duduclaw_llm::estimate_tokens(name)
                    + duduclaw_llm::estimate_tokens(&args.to_string())
            }
            _ => 0,
        })
        .sum();
    resp.usage.input_tokens = req.estimate_input_tokens();
    resp.usage.output_tokens = output;
    crate::cost_telemetry::mark_usage_estimated();
    tracing::debug!(
        provider = %resp.provider,
        input = resp.usage.input_tokens,
        output = resp.usage.output_tokens,
        "streamed response carried no usage — recorded an estimate"
    );
    resp
}

#[async_trait]
impl<P: ChatProvider> ChatProvider for ReasoningTap<P> {
    fn id(&self) -> &str {
        self.inner.id()
    }

    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, LlmError> {
        self.process.end_steps();
        crate::isolation_readiness::check_execution().map_err(LlmError::InvalidRequest)?;
        let block = self.answer_block.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.live && (super::policy().wants_live() || super::policy().wants_answer_stream()) {
            match self.inner.stream(req).await {
                Ok(stream) => return self.drain(req, stream, block).await,
                // A backend that cannot stream this request (no SSE, rejects
                // `stream_options`, …) must not fail a turn that worked
                // before thinking display: answer this call without
                // streaming. An error after the first event is returned as
                // is (the call may already have had effects upstream).
                Err(e) => tracing::debug!(
                    provider = self.inner.id(),
                    error = %e,
                    "thinking display: streaming refused — falling back to a plain call"
                ),
            }
        }
        crate::isolation_readiness::check_execution().map_err(LlmError::InvalidRequest)?;
        let resp = self.inner.complete(req).await?;
        self.report_parts(&resp);
        self.process.report(&resp, req);
        Ok(resp)
    }

    async fn stream(
        &self,
        req: &ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
        self.process.end_steps();
        crate::isolation_readiness::check_execution().map_err(LlmError::InvalidRequest)?;
        let process = Arc::clone(&self.process);
        let request = req.clone();
        let stream = self.inner.stream(req).await?;
        Ok(Box::pin(stream.map(move |event| {
            if let Ok(StreamEvent::Done(response)) = &event {
                process.report(response, &request);
            }
            event
        })))
    }
}

#[cfg(test)]
#[path = "llm_tap_tests.rs"]
mod tests;
