//! Sender wiring: prepare a landing before I/O, append only accepted text.

use std::path::Path;
use super::{Landing, OutboundNotice};
use crate::session_notice::NoticeKind;

tokio::task_local! {
    static DELIVERED_IDS: std::cell::RefCell<Vec<String>>;
}

/// Receipt collection is isolated to the delivery future, never global state.
pub(crate) fn note_receipts(ids: &[String]) {
    let _ = DELIVERED_IDS.try_with(|out| out.borrow_mut().extend_from_slice(ids));
}

/// Match the existing transport selection, including inherited bot credentials.
pub(crate) async fn sender_agent(
    home: &Path, channel: &str, chat: &str, explicit: Option<&str>, cascade: Option<&str>,
) -> Option<String> {
    if channel == "googlechat" {
        use crate::agent_channels::gchat_spaces::{self, SpaceApp};
        if let Some(agent) = explicit.filter(|id| crate::agent_channels::store::agent_has_googlechat_section(home, id)) {
            return Some(agent.to_owned());
        }
        return match gchat_spaces::app_for_space(home, chat) {
            Some(SpaceApp::Agent(agent)) => Some(agent),
            _ => None,
        };
    }
    if channel == "telegram" {
        if let Some(agent) = explicit { return Some(agent.to_owned()); }
    }
    if !crate::channel_sender::sender_self_configures(channel) {
        if let Some(agent) = cascade {
            return crate::config_crypto::resolve_agent_channel_token_owner_via_reports_to(home, agent, channel)
                .await.map(|(owner, _)| owner);
        }
    }
    None
}

/// History failures never change the send result. Telegram supplies accepted
/// chunks even when a later chunk fails; other senders return the complete text.
pub(crate) async fn record_delivery<E>(
    home: &Path, landing: Option<&Landing>, channel: &str,
    kind: NoticeKind, source: &str, name: &str,
    send: impl std::future::Future<Output = Result<String, E>>,
) -> Result<(), E> {
    let ((result, accepted), platform_ids) = DELIVERED_IDS.scope(std::cell::RefCell::new(Vec::new()), async {
        let delivered = crate::telegram_send::track_delivered(send).await;
        let ids = DELIVERED_IDS.with(|out| out.borrow().clone());
        (delivered, ids)
    }).await;
    let text = if channel == "telegram" { accepted } else {
        result.as_ref().ok().cloned().unwrap_or_default()
    };
    if let Some(landing) = landing.filter(|_| !text.is_empty()) {
        let notice = OutboundNotice { kind, source: source.to_owned(), name: name.to_owned(), text,
            sent_at: chrono::Utc::now().to_rfc3339(), platform_ids };
        let _ = Box::pin(super::record_outbound(home, landing, &notice)).await;
    }
    result.map(|_| ())
}

/// Only work notifications are eligible. Security, health, approval and unknown
/// types fail closed, including older deferred queue rows.
pub(crate) fn employee_notice_allowed(notify_type: &str) -> bool {
    matches!(notify_type, "responsibility.notice" | "skill_gap.digest" | "evolution.stagnation")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) async fn seed(home: &Path, agent: &str, session: &str) {
        let manager = crate::session::SessionManager::new(&home.join("sessions.db")).unwrap();
        crate::session_origin::ensure_turn_session(&manager, session, agent).await.unwrap();
    }

    pub(crate) fn notices(home: &Path) -> Vec<(String, String, String)> {
        let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
        let mut stmt = conn.prepare("SELECT session_id, notice_kind, content FROM session_messages WHERE notice_kind IS NOT NULL ORDER BY id").unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap()
    }

    #[test]
    fn employee_categories_exclude_security_health_approvals_and_unknown() {
        for kind in ["responsibility.notice", "skill_gap.digest", "evolution.stagnation"] {
            assert!(employee_notice_allowed(kind));
        }
        for kind in ["computer_use.injection", "channel_ingress", "budget.breaker", "budget.anomaly",
            "auth.outage", "update_report", "digest.daily", "goal.needs_human", "otp", "unknown"] {
            assert!(!employee_notice_allowed(kind), "{kind}");
        }
    }

    #[tokio::test]
    async fn sender_identity_follows_inherited_token_and_explicit_bot() {
        let home = tempfile::tempdir().unwrap();
        for (agent, config) in [
            ("worker", "[agent]\nreports_to='boss'\n"),
            ("boss", "[agent]\nreports_to=''\n[channels.telegram]\nbot_token='boss-token'\n"),
        ] {
            let dir = home.path().join("agents").join(agent);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("agent.toml"), config).unwrap();
        }
        assert_eq!(sender_agent(home.path(), "telegram", "42", None, Some("worker")).await.as_deref(), Some("boss"));
        assert_eq!(sender_agent(home.path(), "telegram", "42", Some("worker"), None).await.as_deref(), Some("worker"));
        assert_eq!(sender_agent(home.path(), "telegram", "42", None, None).await, None);
    }

    #[tokio::test]
    async fn line_fixture_records_only_successful_eligible_notice_content() {
        for (kind, text, excluded) in [
            (NoticeKind::EmployeeNotice, "工作進度", Some("健康告警")),
            (NoticeKind::Reminder, "記得開會🙂", None),
        ] {
            for mode in ["success", "failure", "disabled"] {
                let home = tempfile::tempdir().unwrap();
                seed(home.path(), "agnes", "line:U42").await;
                let landing = super::super::resolve_landing(
                    home.path(), "line", "U42", None, None, "agnes", None,
                ).await.unwrap();
                if mode == "disabled" {
                    std::fs::write(
                        home.path().join("config.toml"),
                        "[channels]\nrecord_outbound_notices=false\n",
                    ).unwrap();
                }
                let result = record_delivery(
                    home.path(), Some(&landing), "line", kind, "fixture", "", async {
                        if mode == "failure" { Err("send failed") } else { Ok(text.to_owned()) }
                    },
                ).await;
                assert_eq!(result.is_ok(), mode != "failure");

                if let Some(health) = excluded {
                    assert!(!employee_notice_allowed("auth.outage"));
                    assert!(employee_notice_allowed("responsibility.notice"));
                    // The caller skips the landing when the notification kind is ineligible.
                    record_delivery(
                        home.path(), None, "line", NoticeKind::EmployeeNotice, "fixture", "",
                        async { Ok::<_, ()>(health.to_owned()) },
                    ).await.unwrap();
                }

                let rows = notices(home.path());
                if mode != "success" {
                    assert!(rows.is_empty(), "{mode}");
                    continue;
                }
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].0, "line:U42");
                assert_eq!(rows[0].1, kind.as_str());
                assert_eq!(crate::session_notice::strip_envelope(&rows[0].2), text);
                if let Some(health) = excluded {
                    assert!(!rows[0].2.contains(health));
                }
            }
        }
    }

    #[tokio::test]
    async fn delivery_error_and_disabled_recording_leave_no_notice() {
        let home = tempfile::tempdir().unwrap();
        seed(home.path(), "agnes", "line:U42").await;
        let landing = super::super::resolve_landing(home.path(), "line", "U42", None, None, "agnes", None).await.unwrap();
        let result = record_delivery(home.path(), Some(&landing), "line", NoticeKind::Reminder, "reminder", "",
            async { Err::<String, _>("send failed") }).await;
        assert_eq!(result, Err("send failed"));
        std::fs::write(home.path().join("config.toml"), "[channels]\nrecord_outbound_notices=false\n").unwrap();
        let sent = std::cell::Cell::new(false);
        record_delivery(home.path(), Some(&landing), "line", NoticeKind::Reminder, "reminder", "",
            async { sent.set(true); Ok::<_, ()>("delivered".to_owned()) }).await.unwrap();
        assert!(sent.get(), "disabling history must not skip channel delivery");
        assert!(notices(home.path()).is_empty());
    }
}
