//! Owner-addressed invalidations. Never put thread identifiers on the global bus.
use super::*;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::broadcast;
use rusqlite::OptionalExtension;

type Bus = broadcast::Sender<Update>;
type Key = (std::path::PathBuf, String);
static SOCKETS: LazyLock<Mutex<HashMap<Key, Weak<Bus>>>> = LazyLock::new(Default::default);

#[derive(Clone, Debug)]
pub(crate) struct Update {
    pub thread_id: String,
    pub agent_id: String,
    pub session_id: String,
}

pub(crate) fn subscribe(home: &Path, owner: &str) -> (Arc<Bus>, broadcast::Receiver<Update>) {
    let mut sockets = SOCKETS.lock().unwrap();
    sockets.retain(|_, bus| bus.strong_count() > 0);
    let key = (home.to_path_buf(), owner.to_owned());
    let bus = sockets.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
        let bus = Arc::new(broadcast::channel(64).0);
        sockets.insert(key, Arc::downgrade(&bus));
        bus
    });
    let receiver = bus.subscribe();
    (bus, receiver)
}

/// Call after inbound persistence and at turn completion. Stored links are only
/// hints: revoked/rebound channels must not cause even an identifier to escape.
pub(crate) async fn changed(home: &Path, sessions: &SessionManager, session: &str) {
    let _ = emit(home, sessions, session).await;
}

async fn emit(home: &Path, sessions: &SessionManager, session: &str) -> Result<(), String> {
    if !configured(home) { return Ok(()); }
    let hint: Option<(String, String)> = {
        let conn = store::open(sessions).await?;
        conn.query_row("SELECT user_id,agent_id FROM member_threads t WHERE anchor_session=?1
            OR EXISTS(SELECT 1 FROM member_thread_links l WHERE l.thread_id=t.id AND l.session_id=?1)",
            [session], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())?
    };
    let Some((owner, agent)) = hint else { return Ok(()); };
    let authority = link::Authority::load(home, &owner)?;
    let Some(snapshot) = read(home, sessions, &authority.user, &agent).await? else { return Ok(()); };
    if session != snapshot.thread.anchor_session && !snapshot.links.iter().any(|l| l.session_id == session) {
        return Ok(());
    }
    authority.recheck(home)?;
    let bus = SOCKETS.lock().unwrap().get(&(home.to_path_buf(), owner)).and_then(Weak::upgrade);
    if let Some(bus) = bus {
        let _ = bus.send(Update { thread_id: snapshot.thread.id, agent_id: agent, session_id: session.into() });
    }
    Ok(())
}

/// Revalidate queued invalidations after transport delays and identity changes.
pub(crate) async fn visible(home: &Path, sessions: &SessionManager, user: &UserContext, update: &Update) -> bool {
    if user.member_key_id.is_some() || user.origin == duduclaw_auth::acl::ContextOrigin::MemberKey { return false; }
    matches!(read(home, sessions, user, &update.agent_id).await, Ok(Some(s))
        if s.thread.id == update.thread_id && (s.thread.anchor_session == update.session_id
            || s.links.iter().any(|l| l.session_id == update.session_id)))
}

/// An id prefix is never sufficient to send into a thread, including for admins.
/// Ordinary WebChat sessions retain their previous behavior.
pub(crate) async fn authorize_anchor(home: &Path, sessions: &SessionManager,
    user: &str, agent: &str, session: &str, member_key: bool) -> Result<bool, String> {
    let stored = {
        let conn = store::open(sessions).await?;
        conn.query_row("SELECT EXISTS(SELECT 1 FROM member_threads WHERE anchor_session=?1)",
            [session], |r| r.get::<_, bool>(0)).map_err(|e| e.to_string())?
    };
    if !stored && !crate::webchat::is_thread_anchor(session) { return Ok(false); }
    if !configured(home) { return Err("member threads disabled".into()); }
    if member_key { return Err("member keys cannot use member threads".into()); }
    let authority = link::Authority::load(home, user)?;
    let snapshot = read(home, sessions, &authority.user, agent).await?.ok_or("thread not found")?;
    if snapshot.thread.anchor_session != session { return Err("thread not found".into()); }
    authority.recheck(home)?;
    Ok(true)
}
