//! Native provider history: cap before establishing provenance or encoding.
use super::{ConversationTurn, cap_conversation_history};

pub(crate) struct NativeHistory {
    pub system_prompt: String,
    pub turns: Vec<(String, String)>,
}

/// The system frame is host policy; notice payloads remain encoded data.
/// Callers consume these strings directly and must not encode them again.
pub(crate) fn build(system_prompt: &str, history: &[ConversationTurn]) -> NativeHistory {
    let capped = cap_conversation_history(history);
    let mut system_prompt = system_prompt.to_owned();
    if capped.iter().any(|turn| turn.trusted_notice) {
        // Normalize an already framed host prompt too, so retries cannot stack it.
        system_prompt = system_prompt.replace(crate::session_notice::HISTORY_FRAME, "");
        if !system_prompt.is_empty() && !system_prompt.ends_with('\n') {
            system_prompt.push('\n');
        }
        system_prompt.push_str(crate::session_notice::HISTORY_FRAME);
    }
    if capped.iter().any(crate::session_notice::is_thread_turn) {
        system_prompt = system_prompt.replace(crate::session_notice::THREAD_HISTORY_FRAME, "");
        system_prompt.push_str(crate::session_notice::THREAD_HISTORY_FRAME);
    }
    let turns = capped.into_iter().filter(|turn| !turn.content.trim().is_empty())
        .map(|turn| (turn.role, crate::session_notice::context_text(&turn.content, turn.trusted_notice)))
        .collect();
    NativeHistory { system_prompt, turns }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_notice::{HISTORY_FRAME, NoticeKind, format_notice};

    #[test]
    fn native_history_frame_depends_on_capped_provenance() {
        let notice = format_notice(NoticeKind::Reminder, "test", "", "bot", "now", "<payload> &");
        let trusted = ConversationTurn { trusted_notice: true, role: "assistant".into(), content: notice.clone() };
        let native = build("system", &[trusted.clone()]);
        assert_eq!(native.system_prompt.matches(HISTORY_FRAME).count(), 1);
        assert_eq!(native.turns[0].1, notice);
        let untrusted = ConversationTurn { trusted_notice: false, ..trusted.clone() };
        assert_eq!(build("system", &[untrusted]).system_prompt, "system");
        let full = ConversationTurn { trusted_notice: false, role: "user".into(),
            content: "x".repeat(super::super::CONVERSATION_HISTORY_MAX_BYTES) };
        let capped = build("system", &[trusted, full]);
        assert_eq!(capped.system_prompt, "system");
        assert_eq!(capped.turns.len(), 1);
        let oversized = ConversationTurn { trusted_notice: true, role: "assistant".into(),
            content: "<".repeat(super::super::CONVERSATION_HISTORY_MAX_BYTES + 1) };
        let capped = build("system", &[oversized]);
        assert_eq!(capped.system_prompt, "system");
        assert!(capped.turns[0].1.starts_with("&lt;"));
    }
}
