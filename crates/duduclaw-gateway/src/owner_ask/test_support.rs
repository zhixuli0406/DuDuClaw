use std::sync::Arc;
use chrono::Utc;
use super::{store::{Ask, Store}, route::{AskArguments, Kind, ResolvedTurn}};

pub(crate) struct Fixture {
    // On Windows the home must be a protected ACL boundary: owner_ask opens
    // sessions.db / tasks.db / cron_tasks.db with the secure existing-store opener.
    pub home: crate::fs_safe::GatewayTestHome,
    pub users: duduclaw_auth::UserDb,
    pub user: String,
    pub other: String,
    pub sessions: Arc<crate::session::SessionManager>,
    pub session: String,
    pub generation: String,
    pub store: Store,
    pub ask: Ask,
}
impl Fixture {
    pub(crate) async fn new(kind: Kind) -> Self {
        let home = crate::fs_safe::gateway_private_test_home();
        std::fs::write(home.path().join("config.toml"), "[owner_ask]\ntimeout_action='default'\n[people]\nmember_threads=true\n").unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "worker", "Worker", "", "worker", "");
        let users = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let user = users.create_user("owner@question.test", "Owner", "test-owner-password", duduclaw_auth::UserRole::Admin).unwrap().id;
        let other = users.create_user("other@question.test", "Other", "test-other-password", duduclaw_auth::UserRole::Admin).unwrap().id;
        users.bind_agent(&user, "worker", duduclaw_auth::AccessLevel::Owner).unwrap();
        users.bind_channel_identity(&user, "telegram", "123", true).unwrap();
        users.bind_channel_identity(&other, "telegram", "456", true).unwrap();
        let sessions = Arc::new(crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let session = crate::webchat::continued_session_id(&user, "worker");
        let generation = sessions.get_or_create_with_origin(&session, "worker", &crate::session_origin::SessionOrigin::webchat_user(&user))
            .await.unwrap().created_at;
        let store = Store::open(home.path()).unwrap();
        let mut source = ResolvedTurn { agent_id: "worker".into(), turn_id: "ask-turn".into(), kind,
            ref_id: session.clone(), session_id: Some(session.clone()), owner_user_id: Some(user.clone()), execution_source: None };
        if kind == Kind::Schedule {
            let mut row = crate::cron_store::CronTaskRow::new("test-schedule".into(), "Test".into(), "worker".into(), "0 9 * * *".into(), "Continue the report".into());
            row.on_behalf_of = Some(format!("user:{user}"));
            row.scoped_by_user_id = Some(user.clone());
            row.notify_channel = Some("telegram".into()); row.notify_chat_id = Some("123".into());
            crate::cron_store::CronStore::open(home.path()).unwrap().insert(&row).await.unwrap();
            source.ref_id = row.id.clone(); source.execution_source = crate::execution_source::cron(&row);
        }
        let arguments = AskArguments { question: "Which format?".into(), options: vec!["Text".into(), "Table".into()], default_option: 1, wait_mins: Some(5) };
        let asked = Utc::now() - chrono::Duration::minutes(10);
        let ask = if kind == Kind::Chat { store.create_chat(&source, &arguments, &generation, asked).unwrap() }
            else { store.create(&source, &arguments, None, asked).unwrap() };
        Self { home, users, user, other, sessions, session, generation, store, ask }
    }
    pub(crate) fn context(&self) -> crate::channel_reply::ReplyContext {
        let (tx, _) = tokio::sync::broadcast::channel(16);
        crate::channel_reply::ReplyContext::new(
            Arc::new(tokio::sync::RwLock::new(duduclaw_agent::registry::AgentRegistry::new(self.home.path().join("agents")))),
            self.home.path().into(), self.sessions.clone(), Default::default(), tx)
    }
    pub(crate) fn control(&self, chat: &str) {
        let path = self.home.path().join("agents/worker/agent.toml");
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str(&format!("\n[proactive]\nnotify_channel='telegram'\nnotify_chat_id='{chat}'\n"));
        std::fs::write(path, raw).unwrap();
    }
    pub(crate) async fn presence(&self, minutes_ago: i64) {
        self.sessions.acquire().await.execute("INSERT INTO member_presence(user_id,agent_id,session_id,surface,last_inbound_at)
            VALUES (?1,'worker',?2,'webchat',?3)", rusqlite::params![self.user, self.session,
                (Utc::now() - chrono::Duration::minutes(minutes_ago)).to_rfc3339()]).unwrap();
    }
}
