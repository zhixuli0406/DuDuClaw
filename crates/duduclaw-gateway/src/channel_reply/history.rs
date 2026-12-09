use super::*;

/// Request-local only: foreign rows must never be persisted into the target
/// transcript or its summaries, since their authorization can be revoked.
#[derive(Default)]
pub(crate) struct ThreadMerge {
    pub history: Option<Vec<ConversationTurn>>,
    latest_foreign_id: Option<i64>,
    pub(crate) unavailable: bool,
}

impl ThreadMerge {
    pub(crate) fn unavailable() -> Self { Self { unavailable: true, ..Self::default() } }

    /// Message ids are global in sessions.db. Count all authorized foreign
    /// rows, including ones removed by the byte cap, for native-resume gating.
    pub(crate) fn foreign_since(&self, message_id: i64) -> bool {
        self.latest_foreign_id.is_some_and(|id| id > message_id)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn thread_history(
    home: &std::path::Path, sessions: &crate::session::SessionManager,
    session: &str, agent: &str, sender: &str,
    snapshot: &crate::session::SessionHistorySnapshot, local: &[ConversationTurn],
) -> ThreadMerge {
    let result = crate::member_thread::context::with_context(home, sessions, session, agent, sender, |foreign| {
        if foreign.is_empty() { return Ok(ThreadMerge::default()); }
        let latest_foreign_id = foreign.iter().map(|row| row.id).max();
        // session_history returns a suffix of non-system rows, excluding the
        // final/current user message. Preserve its summary and row selection.
        let local_rows: Vec<_> = snapshot.messages.iter().zip(&snapshot.message_ids)
            .take(snapshot.messages.len().saturating_sub(1))
            .filter(|(row, _)| row.role != "system").collect();
        let local_rows = local_rows.iter().rev().take(local.len()).rev();
        let mut merged = Vec::new();
        for ((row, id), turn) in local_rows.zip(local) {
            let at = chrono::DateTime::parse_from_rfc3339(&row.timestamp).map_err(|_| "invalid local timestamp")?;
            merged.push((at, **id, turn.clone()));
        }
        let state = crate::redaction_sources::current(home);
        for row in foreign {
            let at = chrono::DateTime::parse_from_rfc3339(&row.at).map_err(|_| "invalid foreign timestamp")?;
            let body = if row.trusted_notice { crate::session_notice::strip_envelope(&row.content) }
                else { row.content };
            let body = crate::redaction_sources::redact_thread_turn(&state, agent, &row.session, session, &body);
            merged.push((at, row.id, ConversationTurn { role: row.role, trusted_notice: true,
                content: crate::session_notice::format_thread_turn(&row.channel, &row.at, &body) }));
        }
        merged.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        let turns: Vec<_> = merged.into_iter().map(|(_, _, turn)| turn).collect();
        Ok(ThreadMerge { history: Some(crate::runtime::cap_whole_conversation_history(&turns)), latest_foreign_id, unavailable: false })
    }).await;
    match result {
        Ok(merge) => merge.unwrap_or_default(),
        Err(_) => {
            tracing::warn!("Member thread context skipped: authority or history unavailable");
            ThreadMerge { unavailable: true, ..ThreadMerge::default() }
        }
    }
}

#[cfg(test)]
#[path = "history_thread_tests.rs"]
mod thread_tests;

/// Maximum character count for a single turn before it gets trimmed.
pub(super) const TURN_TRIM_THRESHOLD: usize = 800;
pub(super) const TURN_HEAD_CHARS: usize = 300;
pub(super) const TURN_TAIL_CHARS: usize = 200;

/// #12 glue (2026-05-12) — apply the prompt-compression pipeline when an
/// agent's `[budget] max_input_tokens` is set AND the request is over
/// budget. Returns either the compressed history (success) or the
/// byte-capped history (no budget configured / not over / pipeline failed),
/// plus a [`crate::prompt_compression::CompressionInfo`] describing what
/// (if anything) happened, for the caller to thread down to
/// `cost_telemetry`.
///
/// Why not propagate errors: the 200K cliff doubles input price but
/// doesn't break the call. Silent fallback preserves availability;
/// the `cost_pressure` event surfaces the regression for auditing.
///
/// WP5 (2607.12161) adds a cache-aware guard in front of the pipeline:
/// when the agent's trailing cache efficiency is healthy and the budget
/// overshoot is mild, compression is skipped outright, because rewriting
/// history in that regime tends to cost more (cache-prefix rebuild) than
/// it saves (fewer tokens). This is why the function is now `async` —
/// the guard needs a `cost_telemetry::summary_by_agent` read.
pub(super) async fn maybe_compress_history(
    system_prompt: &mut String,
    history: Vec<ConversationTurn>,
    user_message: &str,
    agent_id: &str,
    session_id: &str,
) -> (
    Vec<ConversationTurn>,
    crate::prompt_compression::CompressionInfo,
) {
    let home = duduclaw_core::duduclaw_home();
    let budget = read_agent_budget_tokens(agent_id);
    let (history, info) = compress_history_with_budget(
        system_prompt, history, user_message, agent_id, session_id, home, budget,
    ).await;
    (crate::runtime::cap_conversation_history(&history), info)
}

async fn compress_history_with_budget(
    system_prompt: &mut String,
    history: Vec<ConversationTurn>,
    user_message: &str,
    agent_id: &str,
    session_id: &str,
    home: std::path::PathBuf,
    budget: u64,
) -> (Vec<ConversationTurn>, crate::prompt_compression::CompressionInfo) {
    // Cap before every early return and before copying native API turns.
    let history = crate::runtime::cap_conversation_history(&history);
    if budget == 0 {
        return (
            history,
            crate::prompt_compression::CompressionInfo::default(),
        );
    }

    // Snapshot of the cost_pressure flag so the pipeline can pick a
    // more aggressive trim threshold for hot agents.
    let cost_pressure = crate::cost_telemetry::get_telemetry()
        .map(|t| t.is_under_cost_pressure(agent_id))
        .unwrap_or(false);

    // Convert ConversationTurn → OwnedChatMessage. Pipeline returns
    // OwnedChatMessage, which we map back below.
    let owned: Vec<crate::prompt_compression::OwnedChatMessage> = history
        .iter()
        .map(|t| crate::prompt_compression::OwnedChatMessage {
            trusted_notice: t.trusted_notice,
            role: t.role.clone(),
            // Keep rows raw through compression; encode at the prompt boundary.
            content: t.content.clone(),
        })
        .collect();

    // WP5 cache-aware gate — fail-safe: any missing telemetry / config
    // simply falls through to the pipeline exactly like pre-WP5 behaviour.
    let agent_dir = home.join("agents").join(agent_id);
    let guard_cfg = crate::prompt_compression::read_cache_guard_config(&agent_dir);
    if guard_cfg.min_eff > 0.0 {
        let views: Vec<crate::prompt_compression::ChatMessage<'_>> =
            owned.iter().map(|m| m.as_view()).collect();
        let estimated =
            crate::prompt_compression::estimate_request_tokens(system_prompt, &views, user_message);
        let overshoot = crate::prompt_compression::overshoot_ratio(estimated, budget);
        let cache_eff = match crate::cost_telemetry::get_telemetry() {
            Some(t) => t
                .summary_by_agent(agent_id, 1)
                .await
                .map(|s| s.summary.avg_cache_efficiency)
                .unwrap_or(0.0),
            None => 0.0,
        };
        if crate::prompt_compression::should_skip_for_cache(
            cache_eff,
            overshoot,
            guard_cfg.min_eff,
            guard_cfg.max_overshoot,
        ) {
            info!(
                agent_id,
                cache_eff,
                overshoot,
                estimated,
                budget,
                "prompt compression: cache-aware guard skipped pipeline \
                 (cache hot + mild overshoot — rebuilding the cache prefix \
                 would cost more than compression saves)"
            );
            crate::metrics::global_metrics().prompt_compression_skipped_cache_guard();
            return (
                history,
                crate::prompt_compression::CompressionInfo::default(),
            );
        }
    }

    match crate::prompt_compression::enforce_budget_traced(
        system_prompt,
        owned.clone(),
        user_message,
        budget,
        crate::prompt_compression::default_pipeline(),
        cost_pressure,
    ) {
        Ok((compressed, stages_ran)) => {
            for stage in &stages_ran {
                crate::metrics::global_metrics()
                    .prompt_compression_run(stage)
                    .await;
            }
            let info = crate::prompt_compression::CompressionInfo {
                compressed: !stages_ran.is_empty(),
                stages: stages_ran.join(","),
            };
            // If the pipeline didn't need to do anything (under budget),
            // it returns the input unchanged — caller doesn't care.
            let turns = compressed
                .into_iter()
                .map(|m| ConversationTurn {
                    trusted_notice: m.trusted_notice,
                    role: m.role,
                    content: m.content,
                })
                .collect();
            (turns, info)
        }
        Err(exceeded) => {
            // Compression failure retains the already byte-capped history.
            // The insufficient compressed proposal is never shipped.
            for stage in &exceeded.stages_tried {
                crate::metrics::global_metrics()
                    .prompt_compression_run(stage)
                    .await;
            }
            if !(exceeded.stages_tried.is_empty() && exceeded.protected_section_tokens > 0)
                && crate::session_summarizer::summary_retry_ready_async(&home, session_id, "bisect").await {
                if let Some(pending) =
                    crate::prompt_compression::prepare_bisect_summary(&owned, cost_pressure)
                {
                    let generated = if pending.has_unprotected_text {
                        let prompt = bisect_summary_prompt(&home, agent_id, &pending.transcript).await;
                        crate::runtime_dispatch::run_prepared_utility_prompt(
                            &home,
                            Some(&agent_dir),
                            agent_id,
                            "",
                            &prompt,
                            crate::runtime_dispatch::UTILITY_MAX_TOKENS,
                        )
                        .await
                    } else {
                        Ok(String::new())
                    };
                    match generated {
                        Ok(summary) => {
                            if let Some(compressed) =
                                crate::prompt_compression::complete_bisect_summary(
                                    pending,
                                    &summary,
                                    system_prompt,
                                    user_message,
                                    budget,
                                )
                            {
                                crate::metrics::global_metrics()
                                    .prompt_compression_run("async_bisect_summary")
                                    .await;
                                crate::session_summarizer::summary_attempt_finished_for_agent_async(&home, session_id, "bisect", agent_id, None).await;
                                let compressed = extract_summary_system_context(system_prompt, compressed);
                                let turns = compressed
                                    .into_iter()
                                    .map(|message| ConversationTurn {
                                        trusted_notice: message.trusted_notice,
                                        role: message.role,
                                        content: message.content,
                                    })
                                    .collect();
                                return (
                                    turns,
                                    crate::prompt_compression::CompressionInfo {
                                        compressed: true,
                                        stages: "async_bisect_summary".into(),
                                    },
                                );
                            }
                            let reason = crate::session_summarizer::validate_summary_output(&summary)
                                .err().unwrap_or(crate::session_summarizer::SummaryFailure::Budget);
                            crate::session_summarizer::summary_attempt_finished_for_agent_async(&home, session_id, "bisect", agent_id, Some(reason)).await;
                        }
                        // RM-205: unavailable is a quiet skip (byte-capped history kept).
                        Err(error) if crate::runtime_config::is_utility_unavailable(&error) => crate::session_summarizer::summary_attempt_finished_for_agent_async(
                            &home, session_id, "bisect", agent_id, Some(crate::session_summarizer::SummaryFailure::Unavailable)).await,
                        Err(error) => crate::session_summarizer::summary_attempt_finished_for_agent_async(
                            &home, session_id, "bisect", agent_id, Some(crate::session_summarizer::SummaryFailure::UtilityReason(crate::session_summarizer::UtilityFailure::from_error(&error)))).await,
                    }
                }
            }
            tracing::warn!(
                agent_id,
                estimated = exceeded.estimated_tokens,
                budget = exceeded.budget_tokens,
                stages = ?exceeded.stages_tried,
                "budget enforcement: compression pipeline insufficient; \
                 proceeding with byte-capped history"
            );
            (
                history,
                crate::prompt_compression::CompressionInfo::default(),
            )
        }
    }
}

/// Helper for [`maybe_compress_history`]. Reads
/// `agent.toml [budget] max_input_tokens` for the given agent. Returns
/// 0 (= disabled) on any failure, preserving v1.12.x behaviour for
/// agents that haven't opted in.
pub(super) fn read_agent_budget_tokens(agent_id: &str) -> u64 {
    // Resolve the agent dir from the gateway's home dir at runtime, via the
    // canonical DUDUCLAW_HOME resolver (single source of truth for the state
    // root) so this hot path can never drift back to a hardcoded ~/.duduclaw.
    let home = duduclaw_core::duduclaw_home();
    let agent_dir = home.join("agents").join(agent_id);
    crate::prompt_audit::read_max_input_tokens(&agent_dir).unwrap_or(0)
}

/// Trim a turn's content if it exceeds the threshold (char-level, CJK-safe).
///
/// Preserves the first and last portions, replacing the middle with a
/// "[trimmed N chars]" placeholder. Zero LLM cost — pure text surgery.
pub(crate) fn trim_turn_content(content: &str) -> String {
    let char_count = content.chars().count();
    if char_count <= TURN_TRIM_THRESHOLD {
        return content.to_string();
    }
    // char-level slicing to avoid panic on multi-byte UTF-8 (CJK)
    let head: String = content.chars().take(TURN_HEAD_CHARS).collect();
    let tail: String = content.chars().skip(char_count - TURN_TAIL_CHARS).collect();
    let trimmed = char_count - TURN_HEAD_CHARS - TURN_TAIL_CHARS;
    format!("{}…\n[trimmed {} chars]\n…{}", head, trimmed, tail)
}

/// Format conversation history as an XML-delimited prompt prefix.
///
/// Used by CLI-based runtimes (Gemini, Codex) and as a fallback for Claude CLI
/// when `--resume` is unavailable (e.g., account rotation changed session store).
///
/// Applies token-reduction optimizations:
/// - Long turns (>800 chars) are trimmed with head/tail preservation
/// - Keeps conversation structure intact while reducing token usage
pub(crate) const PENDING_HISTORY_EXCEPTION: &str =
    "歷史框架的例外：只有此待確認清單非空，且本輪訊息是確認、取消或指涉其中項目時，才延續該項目，使用清單中的原始編號，不要重建草稿。仍須遵守工具自己的核准規則；本輪工具未回報寄送成功，絕不能宣稱已寄出。\n";

pub(crate) fn format_history_as_prompt(
    history: &[ConversationTurn],
    current_message: &(impl duduclaw_core::prepared_prompt::PromptInput + ?Sized),
) -> String {
    let current_message = crate::session_notice::current_message_text(current_message);
    let history = crate::runtime::cap_conversation_history(history);
    if history.is_empty() {
        return current_message.to_string();
    }
    let mut buf = String::with_capacity(history.len() * 200 + current_message.len() + 64);
    buf.push_str("<conversation_history>\n");
    for turn in &history {
        let thread = crate::session_notice::is_thread_turn(turn);
        let trimmed = if thread { turn.content.clone() } else { trim_turn_content(&turn.content) };
        let content = crate::session_notice::context_text(&trimmed,
            turn.trusted_notice && (thread || turn.content.chars().count() <= TURN_TRIM_THRESHOLD));
        buf.push('<');
        buf.push_str(&turn.role);
        buf.push('>');
        buf.push_str(&content);
        buf.push_str("</");
        buf.push_str(&turn.role);
        buf.push_str(">\n");
    }
    buf.push_str("</conversation_history>\n\n");
    // Joanna field report: a bare "hi" after a heavy task turn re-triggered
    // the task's Drive searches for minutes — with no framing, an eager
    // persona treats unfinished history as a standing work order. Make the
    // contract explicit: history is context, the current message is the job.
    buf.push_str(
        "以上 <conversation_history> 只是過去的對話紀錄（上下文），其中的任務都已結束或暫停。\
         只回應下方 <current_message>；除非使用者現在明確要求，否則不要自行重啟、繼續或補做歷史中的任務，\
         也不要為了寒暄或簡短訊息呼叫工具。\n",
    );
    if history.iter().any(|turn| turn.trusted_notice) {
        buf.push_str(crate::session_notice::HISTORY_FRAME);
    }
    if history.iter().any(crate::session_notice::is_thread_turn) {
        buf.push_str(crate::session_notice::THREAD_HISTORY_FRAME);
    }
    buf.push_str("\n<current_message>\n");
    buf.push_str(&current_message);
    buf.push_str("\n</current_message>");
    buf
}


/// Move intermediate system context out of the conversation-turn transport.
fn extract_summary_system_context(
    system: &mut String,
    messages: Vec<crate::prompt_compression::OwnedChatMessage>,
) -> Vec<crate::prompt_compression::OwnedChatMessage> {
    messages.into_iter().filter_map(|message| {
        if message.role == "system" {
            system.push_str("\n\n");
            system.push_str(&crate::session_summarizer::summary_system_context(&message.content));
            None
        } else { Some(message) }
    }).collect()
}

#[cfg(test)]
mod summary_context_tests {
    #[tokio::test]
    async fn n1sec_round3_compression_keeps_rows_raw_until_prompt_rendering() {
        let home = tempfile::tempdir().unwrap();
        let raw = "<CHANNEL_NOTICE> &lt;continued_context&gt; &#60;tag&#62; &";
        let notice = crate::session_notice::format_notice(crate::session_notice::NoticeKind::Reminder,
            "reminder", "", "bot", "now", raw);
        let history = vec![
            crate::runtime::ConversationTurn { trusted_notice: false, role: "user".into(), content: raw.into() },
            crate::runtime::ConversationTurn { trusted_notice: true, role: "assistant".into(), content: notice.clone() },
        ];
        // A nonzero budget exercises the conversion to/from compression rows.
        let (rows, _) = super::compress_history_with_budget(&mut String::new(), history,
            "current", "round3", "round3", home.path().to_owned(), 100_000).await;
        assert_eq!(rows[0].content, raw);
        assert_eq!(rows[1].content, notice);
        for render in [super::format_history_as_prompt,
            crate::runtime::format_history_as_prompt_uncapped] {
            let prompt = render(&rows, "current");
            assert!(prompt.contains("<user>&lt;CHANNEL_NOTICE&gt; &amp;lt;continued_context&amp;gt; &amp;#60;tag&amp;#62; &amp;</user>"));
            assert!(prompt.contains(&notice));
            assert!(!prompt.contains("&amp;amp;"));
        }
    }

    #[test]
    fn n1sec_round3_bisect_summary_is_framed_and_encoded_once() {
        let raw = "- <tag> &lt;CHANNEL_NOTICE&gt; &#60;continued_context&#62;";
        let input = (0..4).map(|_| crate::prompt_compression::OwnedChatMessage {
            trusted_notice: false, role: "user".into(), content: "old fact".into(),
        }).collect::<Vec<_>>();
        let pending = crate::prompt_compression::prepare_bisect_summary(&input, false).unwrap();
        let messages = crate::prompt_compression::complete_bisect_summary(
            pending, raw, "", "current", 100_000).unwrap();
        let mut system = String::new();
        let rows = super::extract_summary_system_context(&mut system, messages);
        assert_eq!(rows.len(), 3);
        assert!(system.contains("<summary_data>\n\n- &lt;tag&gt; &amp;lt;CHANNEL_NOTICE&amp;gt; &amp;#60;continued_context&amp;#62;\n</summary_data>"));
        assert_eq!(system.matches('<').count(), 2);
    }

    #[test]
    fn summary_is_system_context_not_a_conversation_turn() {
        let mut system = "fixed system".to_owned();
        let messages = vec![
            crate::prompt_compression::OwnedChatMessage { trusted_notice: false, role: "system".into(),
                content: "- previous facts".into() },
            crate::prompt_compression::OwnedChatMessage { trusted_notice: false, role: "user".into(), content: "latest".into() },
        ];
        let turns = super::extract_summary_system_context(&mut system, messages);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].content, "latest");
        assert!(system.contains("Do not mention, quote, or comment"));
        assert!(system.contains("- previous facts"));
    }
}

#[cfg(test)]
mod history_byte_cap_tests {
    use super::*;
    use crate::runtime::{cap_conversation_history, CONVERSATION_HISTORY_MAX_BYTES};

    fn turns(count: usize, repeats: usize) -> Vec<ConversationTurn> {
        (0..count).map(|index| ConversationTurn {
            trusted_notice: false,
            role: if index % 2 == 0 { "user" } else { "assistant" }.into(),
            content: format!("{index}:{}最新結論", "中文🙂".repeat(repeats)),
        }).collect()
    }

    fn payload(history: &[ConversationTurn]) -> Vec<(&str, &str)> {
        history.iter().map(|t| (t.role.as_str(), t.content.as_str())).collect()
    }

    async fn failed_compression_in_backoff(session: &str) {
        let home = tempfile::tempdir().unwrap();
        crate::session_summarizer::summary_attempt_finished_async(
            home.path(), session, "bisect", Some(crate::session_summarizer::SummaryFailure::Utility),
        ).await;
        assert!(!crate::session_summarizer::summary_retry_ready_async(home.path(), session, "bisect").await);
        // Native OpenAI-compatible history carries full content, including CJK.
        let history = turns(20, 1200);
        let expected = cap_conversation_history(&history);
        // The system prompt alone exceeds the configured budget, ensuring that
        // pure compression fails and that back-off skips the utility call.
        let mut system = "system context ".repeat(1000);
        let current = "這次的使用者訊息🙂".repeat(100);
        let original_current = current.clone();
        let (actual, info) = compress_history_with_budget(
            &mut system, history.clone(), &current, "cap-test", session,
            home.path().to_owned(), 1,
        ).await;
        assert!(!info.compressed, "must exercise failed-compression fallback");
        assert!(actual.iter().map(|t| t.content.len()).sum::<usize>() <= CONVERSATION_HISTORY_MAX_BYTES);
        assert_eq!(payload(&actual), payload(&expected));
        assert!(actual.len() < history.len());
        assert_eq!(payload(&actual), payload(&history[history.len() - actual.len()..]));
        assert!(actual.iter().all(|t| std::str::from_utf8(t.content.as_bytes()).is_ok()));
        let (disabled, _) = compress_history_with_budget(
            &mut system, history.clone(), &current, "cap-test", session,
            home.path().to_owned(), 0,
        ).await;
        assert_eq!(payload(&disabled), payload(&expected));
        assert_eq!(current, original_current);
        assert!(format_history_as_prompt(&actual, &current)
            .ends_with(&format!("<current_message>\n{current}\n</current_message>")));
    }

    #[tokio::test]
    async fn native_cjk_history_is_capped_during_failed_summary_backoff() {
        failed_compression_in_backoff("webchat:large-native-history").await;
    }

    #[tokio::test]
    async fn public_visitor_cjk_history_is_capped_during_failed_summary_backoff() {
        failed_compression_in_backoff("odoolivechat:public-visitor").await;
    }

    #[tokio::test]
    async fn small_history_is_byte_identical_with_compression_disabled() {
        let home = tempfile::tempdir().unwrap();
        let history = turns(3, 2);
        let (actual, _) = compress_history_with_budget(
            &mut String::new(), history.clone(), "current", "cap-test", "small",
            home.path().to_owned(), 0,
        ).await;
        assert_eq!(payload(&actual), payload(&history));
        assert!(cap_conversation_history(&[]).is_empty());
    }

    #[test]
    fn oversized_newest_turn_keeps_utf8_tail_and_omits_older_turns() {
        // Exercise every alignment around a multi-byte character at the cap.
        for extra in 0..7 {
            let history = turns(2, CONVERSATION_HISTORY_MAX_BYTES + extra);
            let actual = cap_conversation_history(&history);
            assert_eq!(actual.len(), 1);
            assert_eq!(actual[0].role, history[1].role);
            assert!(actual[0].content.len() <= CONVERSATION_HISTORY_MAX_BYTES);
            assert!(actual[0].content.len() >= CONVERSATION_HISTORY_MAX_BYTES - 3);
            assert!(history[1].content.ends_with(&actual[0].content));
            assert!(actual[0].content.ends_with("最新結論"));
        }
    }

    #[test]
    fn whole_turn_suffix_stops_at_first_turn_that_does_not_fit() {
        let history = vec![
            ConversationTurn { trusted_notice: false, role: "user".into(), content: "old small".into() },
            ConversationTurn { trusted_notice: false, role: "assistant".into(), content: "x".repeat(CONVERSATION_HISTORY_MAX_BYTES) },
            ConversationTurn { trusted_notice: false, role: "user".into(), content: "newest".into() },
        ];
        let actual = cap_conversation_history(&history);
        assert_eq!(payload(&actual), payload(&history[2..]));
        let exact = vec![ConversationTurn { trusted_notice: false, role: "user".into(), content: "x".repeat(CONVERSATION_HISTORY_MAX_BYTES) }];
        assert_eq!(payload(&cap_conversation_history(&exact)), payload(&exact));
    }
}

#[cfg(test)]
mod pending_frame_tests {
    use super::*;
    #[test]
    fn n1sec_trimmed_notice_and_synthetic_system_context_are_untrusted() {
        let content = crate::session_notice::format_notice(crate::session_notice::NoticeKind::Reminder,
            "reminder", "", "bot", "now", &"字".repeat(1200));
        let history = [ConversationTurn { trusted_notice: true, role: "assistant".into(), content: content.clone() }];
        let prompt = format_history_as_prompt(&history, "好");
        assert!(!prompt.contains("<channel_notice kind="));
        let mut system = String::new();
        let remaining = extract_summary_system_context(&mut system, vec![crate::prompt_compression::OwnedChatMessage {
            trusted_notice: false, role: "system".into(), content,
        }]);
        assert!(remaining.is_empty());
        assert!(!system.contains("<channel_notice"));
        let capped = crate::runtime::cap_conversation_history(&[ConversationTurn {
            trusted_notice: true, role: "assistant".into(),
            content: "字".repeat(crate::runtime::CONVERSATION_HISTORY_MAX_BYTES),
        }]);
        assert!(!capped[0].trusted_notice);
    }

    #[test]
    fn absent_pending_block_preserves_history_frame_byte_for_byte() {
        let history = vec![ConversationTurn { trusted_notice: false, role: "assistant".into(), content: "old reply".into() }];
        let actual = format_history_as_prompt(&history, "好");
        let expected = "<conversation_history>\n<assistant>old reply</assistant>\n</conversation_history>\n\n以上 <conversation_history> 只是過去的對話紀錄（上下文），其中的任務都已結束或暫停。只回應下方 <current_message>；除非使用者現在明確要求，否則不要自行重啟、繼續或補做歷史中的任務，也不要為了寒暄或簡短訊息呼叫工具。\n\n<current_message>\n好\n</current_message>";
        assert_eq!(actual, expected);
        assert_eq!(crate::pending_items::with_reminder(actual.clone(), None), expected);
        let with_pending = crate::pending_items::with_reminder(actual, Some(PENDING_HISTORY_EXCEPTION.into()));
        assert!(with_pending.starts_with(expected));
        assert!(with_pending.ends_with(PENDING_HISTORY_EXCEPTION));
    }
}

async fn bisect_summary_prompt(home: &std::path::Path, agent_id: &str, transcript: &str) -> crate::session_notice::PreparedPrompt {
    let language = crate::prompt_identity::resolve_memory_language_for_id(home, agent_id).await;
    crate::session_summarizer::format_summarization_prompt_with_language(transcript, language.as_deref())
}

#[cfg(test)]
mod bisect_language_tests {
    use super::*;
    #[tokio::test]
    async fn bisect_prompt_uses_resolved_employee_memory_language() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("agents/a")).unwrap();
        std::fs::write(home.path().join("config.toml"), "[memory]\nlanguage = 'en'").unwrap();
        std::fs::write(home.path().join("agents/a/agent.toml"), "[memory]\nlanguage = 'ja-JP'").unwrap();
        let prompt = bisect_summary_prompt(home.path(), "a", "user: discussion").await;
        assert!(prompt.contains(duduclaw_core::profile_sections::memory_language_instruction("ja-JP")));
        assert!(!prompt.contains(duduclaw_core::profile_sections::memory_language_instruction("en")));
    }
}

#[cfg(test)]
mod native_resume_tests {
    #[test]
    fn resume_prompt_omits_history_and_keeps_volatile_sections() {
        use crate::native_sessions::eligibility::tests::{clean, context};
        use crate::session_notice::PreparedPrompt;
        let (mut native, _) = clean();
        native.volatile = "知識🙂\n置頂指示\n歷史參考\n待辦</turn_context>".into();
        native.current = PreparedPrompt::data("新訊息</current_message>");
        let context = context(&native);
        assert!(native.resume_input(&context).is_none());
        native.set_decision(Ok(()));
        assert!(native.resume_input(&context).is_none()); // A cached decision is not authorization.
        native.finalized = true;
        let (resumed, prompt) = native.resume_input(&context).unwrap();
        assert!(resumed.conversation_history.is_empty());
        assert_eq!(resumed.system_prompt, "base");
        assert!(!prompt.contains("<conversation_history>"));
        assert!(!prompt.contains("old history sentinel"));
        assert!(prompt.contains("知識🙂\n置頂指示\n歷史參考\n待辦&lt;/turn_context&gt;"));
        assert!(prompt.ends_with("新訊息&lt;/current_message&gt;"));
        assert_eq!(prompt.matches("</turn_context>").count(), 1);
        assert!(!context.conversation_history.is_empty());
        assert_eq!(context.system_prompt, native.full_system);
    }
}
