//! Request-local authority for user-supplied query arguments. Only a live,
//! authenticated ingress can register a sender; MCP can only resolve that turn.
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}};
use duduclaw_redaction::UserInputAuthority;
use duduclaw_knowledge::requester::RequesterIdentity;

type Key = (PathBuf, String, String);
#[derive(Clone)]
struct Turn {
    session: String,
    authority: UserInputAuthority,
    sessions: Arc<crate::session::SessionManager>,
}
fn turns() -> &'static Mutex<HashMap<Key, Turn>> {
    static TURNS: OnceLock<Mutex<HashMap<Key, Turn>>> = OnceLock::new();
    TURNS.get_or_init(Default::default)
}
pub(crate) struct Guard { key: Key, authority: UserInputAuthority }
impl Guard {
    pub(crate) fn authority(&self) -> UserInputAuthority { self.authority.clone() }
}
impl Drop for Guard {
    fn drop(&mut self) { if let Ok(mut turns) = turns().lock() { turns.remove(&self.key); } }
}

pub(crate) fn register(home: &Path, agent: &str, turn: &str, session: &str,
    generation: Option<&str>, sessions: Arc<crate::session::SessionManager>) -> Option<Guard> {
    let requester = crate::knowledge::turn_requesters::current_requester();
    // A delegated/background requester is not the human who supplied this input.
    if !matches!(&requester, RequesterIdentity::DashboardUser { .. } | RequesterIdentity::ChannelUser { .. }) {
        return None;
    }
    let principal_id = crate::on_behalf_of::principal_for_requester(home, &requester)?;
    if crate::on_behalf_of::current().as_deref() != Some(principal_id.as_str()) { return None; }
    let authority = UserInputAuthority { principal_id, conversation_incarnation: generation?.into() };
    if !authority.is_valid() || !duduclaw_redaction::egress::is_real_conversation(Some(session)) || turn.is_empty() {
        return None;
    }
    let key = (home.canonicalize().ok()?, agent.into(), turn.into());
    let mut turns = turns().lock().ok()?;
    if turns.len() >= 4096 || turns.contains_key(&key) { return None; }
    turns.insert(key.clone(), Turn { session: session.into(), authority: authority.clone(), sessions });
    Some(Guard { key, authority })
}

/// The route authenticates the employee. Turn/session are selectors only:
/// neither the principal nor the generation is accepted from the request.
pub async fn resolve(home: &Path, agent: &str, turn: &str, session: &str) -> Option<UserInputAuthority> {
    let key = (home.canonicalize().ok()?, agent.into(), turn.into());
    let entry = turns().lock().ok()?.get(&key)?.clone();
    if entry.session != session { return None; }
    let current = entry.sessions.turn_generation(session).await.ok()??;
    if current != entry.authority.conversation_incarnation { return None; }
    let turns = turns().lock().ok()?;
    let live = turns.get(&key)?;
    (live.session == session && live.authority == entry.authority).then_some(entry.authority)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_turn_binds_sender_home_employee_session_and_generation() {
        let home = tempfile::tempdir().unwrap();
        let sessions = Arc::new(crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let session = sessions.get_or_create("telegram:group", "sales").await.unwrap();
        let requester = RequesterIdentity::ChannelUser {
            channel:"telegram".into(), chat:"group".into(), sender:"alice-platform-id".into(),
            user_id:Some("alice".into()), attested_private:false,
        };
        let guard = crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(requester,
            crate::on_behalf_of::scope_first(Some("user:alice".into()), async {
                register(home.path(), "sales", "turn-a", "telegram:group", Some(&session.created_at), sessions.clone()).unwrap()
            })).await;
        let authority = resolve(home.path(), "sales", "turn-a", "telegram:group").await.unwrap();
        assert_eq!(authority.principal_id, "user:alice");
        assert_eq!(authority.conversation_incarnation, session.created_at);
        assert!(resolve(home.path(), "other", "turn-a", "telegram:group").await.is_none());
        assert!(resolve(home.path(), "sales", "turn-b", "telegram:group").await.is_none());
        assert!(resolve(home.path(), "sales", "turn-a", "telegram:other").await.is_none());
        let other = tempfile::tempdir().unwrap();
        assert!(resolve(other.path(), "sales", "turn-a", "telegram:group").await.is_none());
        sessions.acquire().await.execute("UPDATE sessions SET created_at='next-generation' WHERE id='telegram:group'", []).unwrap();
        assert!(resolve(home.path(), "sales", "turn-a", "telegram:group").await.is_none());
        sessions.acquire().await.execute("UPDATE sessions SET created_at=?1 WHERE id='telegram:group'", [&session.created_at]).unwrap();
        drop(guard);
        assert!(resolve(home.path(), "sales", "turn-a", "telegram:group").await.is_none());
    }

    #[tokio::test]
    async fn dashboard_principal_must_agree_with_host_and_have_a_generation() {
        let home = tempfile::tempdir().unwrap();
        let sessions = Arc::new(crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let session = sessions.get_or_create("webchat:test", "sales").await.unwrap();
        crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(
            RequesterIdentity::DashboardUser { user_id:"alice".into() }, async {
                for human in [None, Some("user:bob".into())] {
                    crate::on_behalf_of::scope_first(human, async {
                        assert!(register(home.path(), "sales", "turn", "webchat:test", Some(&session.created_at), sessions.clone()).is_none());
                    }).await;
                }
                crate::on_behalf_of::scope_first(Some("user:alice".into()), async {
                    assert!(register(home.path(), "sales", "turn", "webchat:test", None, sessions.clone()).is_none());
                    let guard = register(home.path(), "sales", "turn", "webchat:test", Some(&session.created_at), sessions.clone()).unwrap();
                    assert_eq!(guard.authority().principal_id, "user:alice");
                }).await;
            }).await;
    }
}
