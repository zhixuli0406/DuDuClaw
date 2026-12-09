//! Bound repeated outage replies by installation, session and outage start.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const CAPACITY: usize = 2_000;

#[derive(Default)]
struct ReplyGate {
    entries: VecDeque<(PathBuf, String, String)>,
}

impl ReplyGate {
    fn allow(&mut self, home: &Path, session: &str, since: &str) -> bool {
        if crate::thinking::policy::is_webchat_session(session) { return true; }
        let key = (home.to_path_buf(), session.to_string(), since.to_string());
        if let Some(index) = self.entries.iter().position(|entry| entry == &key) {
            let entry = self.entries.remove(index).unwrap();
            self.entries.push_back(entry);
            return false;
        }
        if self.entries.len() == CAPACITY { self.entries.pop_front(); }
        self.entries.push_back(key);
        true
    }

    fn clear(&mut self, home: &Path) {
        self.entries.retain(|(path, _, _)| path != home);
    }
}

fn gate() -> &'static Mutex<ReplyGate> {
    static GATE: OnceLock<Mutex<ReplyGate>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(ReplyGate::default()))
}

pub(crate) fn allow(home: &Path, session: &str, since: &str) -> bool {
    gate().lock().unwrap_or_else(|error| error.into_inner()).allow(home, session, since)
}

pub(crate) fn clear(home: &Path) {
    gate().lock().unwrap_or_else(|error| error.into_inner()).clear(home);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_message_same_outage_silent() {
        let mut gate = ReplyGate::default();
        let home = Path::new("test-home");
        for session in ["line:dm", "telegram:group:42"] {
            assert!(gate.allow(home, session, "first"));
            assert!(!gate.allow(home, session, "first"));
            assert!(gate.allow(home, session, "next"));
        }
        for i in 0..CAPACITY { gate.allow(home, &format!("line:{i}"), "first"); }
        assert_eq!(gate.entries.len(), CAPACITY);
        assert!(gate.allow(home, "line:dm", "first"));
        assert!(gate.allow(Path::new("other-home"), "line:dm", "first"));
    }

    #[tokio::test]
    async fn recovery_clears() {
        use crate::auth_outage::{self, NoticeDelivery, OutageCause, OutageTransition};
        let home = tempfile::tempdir().unwrap();
        auth_outage::record_outage_for(OutageCause::Quota, home.path(), "a", "", |_| async {
            NoticeDelivery::FeedOnly
        }).await;
        let (since, _) = auth_outage::reply_outage(home.path(), true).unwrap();
        assert!(allow(home.path(), "line:dm", &since));
        assert!(!allow(home.path(), "line:dm", &since));
        assert_eq!(auth_outage::record_recovery_for(OutageCause::Quota, home.path(), "a", |_| async {
            NoticeDelivery::FeedOnly
        }).await, OutageTransition::Recovered);
        assert!(allow(home.path(), "line:dm", &since));
        clear(home.path());
    }

    #[test]
    fn webchat_not_throttled() {
        let mut gate = ReplyGate::default();
        for _ in 0..3 { assert!(gate.allow(Path::new("test-home"), "webchat:user", "first")); }
        assert!(gate.entries.is_empty());
    }
}
