//! Best-effort history for successfully delivered channel notices.
//! Resolve before delivery to capture a session generation; record only after
//! success, once per logical message (or only its actually delivered portion).

pub mod config;
pub mod route;
pub(crate) mod landing;
mod write;
pub(crate) mod delivery;
pub(crate) mod quote;
pub(crate) use quote::quoted;

pub(crate) use landing::{Landing, resolve_landing};
pub(crate) use write::{OutboundNotice, record_outbound, append_webchat_goal, migrate_goal_receipts};

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutboundSkip { NoLanding, Cleared, RedactionFailed, Disabled, Db }

impl OutboundSkip {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NoLanding => "no_landing", Self::Cleared => "cleared",
            Self::RedactionFailed => "redaction_failed", Self::Disabled => "disabled", Self::Db => "db",
        }
    }

    fn observed(self) -> Self {
        SKIPPED[self as usize].fetch_add(1, Ordering::Relaxed);
        tracing::warn!(reason = self.reason(), "Outbound notice history skipped or withheld");
        self
    }
}

static RECORDED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn render_metrics() -> String {
    let mut out = format!("# TYPE outbound_notice_recorded_total counter\noutbound_notice_recorded_total {}\n# TYPE outbound_notice_skipped_total counter\n", RECORDED.load(Ordering::Relaxed));
    for reason in [OutboundSkip::NoLanding, OutboundSkip::Cleared, OutboundSkip::RedactionFailed,
        OutboundSkip::Disabled, OutboundSkip::Db]
    {
        out.push_str(&format!("outbound_notice_skipped_total{{reason=\"{}\"}} {}\n",
            reason.reason(), SKIPPED[reason as usize].load(Ordering::Relaxed)));
    }
    out
}

#[cfg(test)]
mod tests;
