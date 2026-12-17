//! Source-first real Discord handler routing regression cases. UNRUN.
use super::*;
use duduclaw_core::types::RuntimeType;
use std::sync::Mutex;

#[derive(Clone, Debug)]
struct Call {
    agent: String,
    utility: bool,
    model: String,
    dir: Option<std::path::PathBuf>,
}
// The route store checks the provider channel ID shape; mirror this ID in fake REST payloads.
fn discord_binding(kind: &str) -> toml::Value {
    toml::Value::Table(
        format!("[discord]\n[[discord.bindings]]\nkind='{kind}'\nid='7101001001'\n")
            .parse()
            .unwrap(),
    )
}
struct CountedRuntime {
    kind: RuntimeType,
    calls: Arc<Mutex<Vec<Call>>>,
    provider: std::sync::Weak<crate::test_channel_provider::TestChannelProvider>,
    require_typing: Arc<std::sync::atomic::AtomicBool>,
    success_reply: Arc<Mutex<Option<String>>>,
}
#[async_trait::async_trait]
impl crate::runtime::AgentRuntime for CountedRuntime {
    fn name(&self) -> &str {
        self.kind.as_str()
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn execute_prepared(
        &self,
        _: &crate::session_notice::PreparedPrompt,
        ctx: &crate::runtime::RuntimeContext,
    ) -> Result<crate::runtime::RuntimeResponse, String> {
        self.calls.lock().unwrap().push(Call {
            agent: ctx.agent_id.clone(),
            utility: crate::runtime_dispatch::in_utility_call(),
            model: ctx.model.clone(),
            dir: ctx.agent_dir.clone(),
        });
        // A normal handler must actually send typing to our owned fixture.
        // An unmapped external attempt cannot silently fail then count as PASS.
        if self.require_typing.load(Ordering::SeqCst) {
            let provider = self
                .provider
                .upgrade()
                .expect("owned transport must remain live during dispatch");
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while !provider
                    .requests()
                    .iter()
                    .any(|r| r.method == "POST" && r.path.ends_with("/typing"))
                {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("real typing POST must reach the owned Discord fixture");
        }
        let reply = self.success_reply.lock().unwrap().clone();
        if let Some(content) = reply {
            Ok(crate::runtime::RuntimeResponse {
                partial_timeout_secs: None,
                content,
                model_used: ctx.model.clone(),
                runtime_name: self.kind.as_str().into(),
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
            })
        } else {
            Err("401 invalid bearer token; owned runtime auth failure".into())
        }
    }
}

struct Fixture {
    ctx: Arc<ReplyContext>,
    provider: Arc<crate::test_channel_provider::TestChannelProvider>,
    token: String,
    calls: Arc<Mutex<Vec<Call>>>,
    typing: Arc<std::sync::atomic::AtomicBool>,
    success_reply: Arc<Mutex<Option<String>>>,
    cloud: crate::channel_reply::NoImplicitCloud,
    _registry: crate::runtime_dispatch::testing::RegistryGuard,
    _transport: routing_test_transport::ScopedTransport,
    _home: tempfile::TempDir,
}
impl Fixture {
    async fn new() -> Self {
        let temp = crate::fs_safe::private_test_home().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let provider = Arc::new(crate::test_channel_provider::TestChannelProvider::start().await);
        let (token, transport) = routing_test_transport::install(&home, &provider.token);
        std::fs::write(
            home.join("config.toml"),
            "[general]\ninference_mode='claude'\n[goal_intent]\nenabled=false\nmode='off'\n",
        )
        .unwrap();
        for (name, role, display, model, runtime) in [
            ("main", "main", "Wrong Main", "claude-sonnet-4-6", "claude"),
            ("worker", "specialist", "Actual Worker", "gpt-5.4", "codex"),
        ] {
            let dir = home.join("agents").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let config = format!(
                r#"[agent]
name='{name}'
display_name='{display}'
role='{role}'
status='active'
trigger='@{name}'
reports_to=''
icon='🤖'
[model]
preferred='{model}'
fallback=''
account_pool=[]
[runtime]
provider='{runtime}'
[container]
timeout_ms=1800000
[heartbeat]
enabled=false
interval_seconds=3600
max_concurrent_runs=1
cron=''
[budget]
monthly_limit_cents=5000
warn_threshold_percent=80
hard_stop=true
[permissions]
can_create_agents=false
can_send_cross_agent=false
can_modify_own_skills=false
can_modify_own_soul=false
can_schedule_tasks=false
allowed_channels=[]
[goal_intent]
enabled=false
mode='off'
[evolution]
enabled=false
"#
            );
            toml::from_str::<duduclaw_core::types::AgentConfig>(&config).unwrap();
            std::fs::write(dir.join("agent.toml"), config).unwrap();
        }
        let mut registry = duduclaw_agent::AgentRegistry::new(home.join("agents"));
        registry.scan().await.unwrap();
        assert_eq!(registry.list().len(), 2);
        let sessions =
            Arc::new(crate::session::SessionManager::new(&home.join("sessions.db")).unwrap());
        let (tx, _) = tokio::sync::broadcast::channel(16);
        let ctx = Arc::new(ReplyContext::new(
            Arc::new(tokio::sync::RwLock::new(registry)),
            home.clone(),
            sessions,
            Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            tx,
        ));
        // Real owned identity store, not a privileged test identity injection.
        let users = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
        let admin = users
            .create_user(
                "discord-owned@example.test",
                "Owned Admin",
                "FixturePass-123",
                duduclaw_auth::UserRole::Admin,
            )
            .unwrap();
        users
            .bind_channel_identity(&admin.id, "discord", "H1", true)
            .unwrap();
        for (key, value) in [
            (keys::MENTION_ONLY, "false"),
            (keys::AUTO_THREAD, "false"),
            (keys::ADMIN_USERS, "[\"H1\"]"),
        ] {
            ctx.channel_settings
                .set("discord", "global", key, value)
                .await
                .unwrap();
        }
        ctx.channel_settings.set("discord", "G1", keys::DISCORD_AGENT_CHOICES, r#"["worker"]"#).await.unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let typing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let success_reply = Arc::new(Mutex::new(None));
        let mut runtimes: std::collections::HashMap<
            RuntimeType,
            Box<dyn crate::runtime::AgentRuntime>,
        > = std::collections::HashMap::new();
        for kind in [RuntimeType::Codex, RuntimeType::OpenAiCompat] {
            runtimes.insert(
                kind,
                Box::new(CountedRuntime {
                    kind,
                    calls: calls.clone(),
                    provider: Arc::downgrade(&provider),
                    require_typing: typing.clone(),
                    success_reply: success_reply.clone(),
                }),
            );
        }
        let owned_registry = crate::runtime_dispatch::testing::RegistryGuard::install(
            &home,
            crate::runtime::RuntimeRegistry::with_runtimes(runtimes),
        )
        .await;
        let cloud = crate::channel_reply::NoImplicitCloud::at(&home);
        Self {
            ctx,
            provider,
            token,
            calls,
            typing,
            success_reply,
            cloud,
            _registry: owned_registry,
            _transport: transport,
            _home: temp,
        }
    }
    async fn select(&self, scope: &str, name: &str) {
        self.ctx
            .channel_settings
            .set("discord", scope, keys::AGENT_OVERRIDE, name)
            .await
            .unwrap();
    }
    fn bytes(&self, name: &str) -> Vec<u8> {
        std::fs::read(
            self.ctx
                .home_dir
                .join("agents")
                .join(name)
                .join("agent.toml"),
        )
        .unwrap()
    }
    async fn edit(&self, name: &str, edit: impl FnOnce(&mut toml::Table)) {
        let path = self
            .ctx
            .home_dir
            .join("agents")
            .join(name)
            .join("agent.toml");
        let mut table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        edit(&mut table);
        std::fs::write(path, toml::to_string(&table).unwrap()).unwrap();
        self.ctx.registry.write().await.scan().await.unwrap();
        assert_eq!(self.ctx.registry.read().await.list().len(), 2);
    }
    async fn grant(&self, agent: &str, thread: bool) {
        let home = &self.ctx.home_dir;
        let users = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
        let person = users
            .find_verified_user_id_by_channel("discord", "H1")
            .unwrap()
            .unwrap();
        users
            .bind_agent(&person, agent, duduclaw_auth::AccessLevel::Operator)
            .unwrap();
        let session = if thread {
            "discord:thread:7101001001"
        } else {
            "discord:7101001001"
        };
        let (plan, digest) = crate::channel_routes::fixture_plan(
            home,
            "discord-route-fixture",
            &[("discord", "A1", session, "H1", &person, agent)],
        );
        crate::channel_routes::apply(home, &plan, &digest).unwrap();
        self.assert_grant(session, agent).await;
        let sibling = if thread {
            "discord:7101001001"
        } else {
            "discord:thread:7101001001"
        };
        for (account, conversation, sender) in [
            ("A2", session, "H1"),
            ("A1", sibling, "H1"),
            ("A1", session, "H2"),
        ] {
            assert!(
                crate::channel_routes::admit(&self.ctx, "discord", account, conversation, sender)
                    .await
                    .is_none()
            );
        }
    }

    async fn assert_grant(&self, session: &str, agent: &str) {
        let route = crate::channel_routes::admit(&self.ctx, "discord", "A1", session, "H1")
            .await
            .expect("the actual adapter tuple must have a grant");
        assert_eq!(route.agent(), agent);
        assert!(route.matches("discord", "A1", session, "H1"));
        assert!(route.current(&self.ctx).await);
    }

    async fn no_ordinary_effects(&self, session: &str) {
        self.no_model_or_cloud();
        assert!(self.ctx.session_manager.list_sessions(None, 1).await.unwrap().is_empty());
        assert!(
            self.ctx
                .session_manager
                .session_agent(session)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !self
                .ctx
                .home_dir
                .join(crate::artifacts::ARTIFACTS_FILE)
                .exists()
        );
        assert!(!self.provider.requests().iter().any(|request| {
            request.path.ends_with("/typing")
                || request.path.ends_with("/threads")
                || request
                    .content_type
                    .as_deref()
                    .is_some_and(|kind| kind.starts_with("multipart/"))
        }));
    }

    async fn message(&self, text: &str, bound: Option<&str>, guild: bool, thread: bool) {
        self.typing.store(true, Ordering::SeqCst);
        self.provider.enqueue_response(
            "/channels/7101001001",
            if guild {
                json!({"id":"7101001001","type":if thread {11} else {0},"guild_id":"G1"})
            } else {
                json!({"id":"7101001001","type":1})
            },
        );
        let mut data = json!({"id":uuid::Uuid::new_v4().to_string(),"channel_id":"7101001001","author":{"id":"H1","username":"Owned Human","bot":false},"content":text});
        if guild {
            data["guild_id"] = json!("G1");
        }
        Box::pin(handle_message_create(
            &data,
            "BOT",
            &reqwest::Client::new(),
            &self.token,
            &self.ctx,
            bound,
            "A1",
        ))
        .await;
    }
    async fn ask(&self, text: &str, bound: Option<&str>, guild: bool) {
        self.typing.store(false, Ordering::SeqCst);
        let mut data = json!({"type":2,"id":uuid::Uuid::new_v4().to_string(),"token":self.token,"channel_id":"7101001001","data":{"name":"ask","options":[{"name":"prompt","value":text}]}});
        if guild {
            self.provider.enqueue_response(
                "/channels/7101001001", json!({"id": "7101001001", "guild_id": "G1", "type": 0}),
            );
            data["guild_id"] = json!("G1");
            data["member"] =
                json!({"user":{"id":"H1","username":"Owned Human"},"permissions":"32"});
        } else {
            data["user"] = json!({"id":"H1","username":"Owned Human"});
        }
        Box::pin(handle_interaction(
            &data,
            "BOT",
            "A1",
            &reqwest::Client::new(),
            &self.token,
            &self.ctx,
            bound,
        ))
        .await;
    }
    async fn agent_control(&self, control: &str, permissions: &str) -> Value {
        let id = uuid::Uuid::new_v4().to_string();
        let (kind, payload) = match control {
            "agent" => (
                2,
                json!({"name": "agent", "options": [{"name": "name", "value": "worker"}]}),
            ),
            "agent_menu" => (3, json!({"custom_id": "duduclaw:agent_menu"})),
            "agent_select" => (
                3,
                json!({"custom_id": "duduclaw:agent_select", "values": ["worker"]}),
            ),
            _ => panic!("unknown fixture control"),
        };
        let data = json!({
            "type": kind, "id": id, "token": self.token, "application_id": "A1",
            "guild_id": "G1", "channel_id": "7101001001",
            "member": {"user": {"id": "H1"}, "permissions": permissions}, "data": payload
        });
        Box::pin(handle_interaction(
            &data,
            "BOT",
            "A1",
            &reqwest::Client::new(),
            &self.token,
            &self.ctx,
            None,
        ))
        .await;
        let path = format!("/interactions/{id}/{}/callback", self.token);
        self.provider
            .requests()
            .into_iter()
            .find(|request| request.method == "POST" && request.path.ends_with(&path))
            .expect("the provider must receive the interaction callback")
            .body
    }

    fn final_bodies(&self) -> String {
        self.provider
            .requests()
            .into_iter()
            .filter(|r| r.path.ends_with("/messages") || r.path.ends_with("/messages/@original"))
            .map(|r| r.body.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn worker_called_once(&self, webhook: bool, expected_reply: &str) {
        let calls = self.calls.lock().unwrap();
        // Pinning and other background jobs may arrive before or after this
        // snapshot. Exactly one reply is required; every observed call must
        // still belong to the worker, including any utility calls.
        assert_eq!(calls.iter().filter(|call| !call.utility).count(), 1, "{calls:?}");
        let expected_dir = self.ctx.home_dir.join("agents/worker");
        for call in calls.iter() {
            assert_eq!(call.agent, "worker", "{calls:?}");
            assert_eq!(call.model, "gpt-5.4", "{calls:?}");
            assert_eq!(call.dir.as_deref(), Some(expected_dir.as_path()), "{calls:?}");
        }
        assert_eq!(self.cloud.counts(), [0, 0]);
        let body = self.final_bodies();
        assert!(body.contains(expected_reply), "{body}");
        assert!(
            !body.contains("Wrong Main") && !body.contains("/login"),
            "{body}"
        );
        if webhook {
            assert!(
                self.provider
                    .requests()
                    .iter()
                    .any(|r| r.method == "PATCH" && r.path.ends_with("/messages/@original"))
            );
        }
    }
    fn no_model_or_cloud(&self) {
        assert!(self.calls.lock().unwrap().is_empty());
        assert_eq!(self.cloud.counts(), [0, 0]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn real_normal_handler_perbot_priority_keeps_worker_for_chat_and_development() {
    for text in ["普通訊息", "直接開始開發"] {
        let f = Fixture::new().await;
        f.select("G1", "main").await;
        f.select("global", "main").await;
        f.message(text, Some("worker"), true, false).await;
        f.no_ordinary_effects("discord:7101001001").await;
        f.grant("worker", false).await;
        f.message(text, Some("worker"), true, false).await;
        f.worker_called_once(false, "Actual Worker");
    }
}
#[tokio::test(flavor = "current_thread")]
async fn real_normal_handler_guild_and_global_override_require_guild_choices() {
    for mode in ["guild", "empty"] {
        for text in ["普通訊息", "直接開始開發"] {
            let f = Fixture::new().await;
            f.select(
                "global",
                if mode == "guild" || mode == "dm_scope" {
                    "main"
                } else {
                    "worker"
                },
            )
            .await;
            f.select("G1", if mode == "guild" { "worker" } else { "" })
                .await;
            if mode == "dm_scope" {
                f.select("dm", "worker").await;
            }
            assert_eq!(
                agent_selection::explicit_agent(&f.ctx, None, "G1").await,
                Ok(Some("worker".into())),
            );
            f.message(text, None, true, false).await;
            f.no_ordinary_effects("discord:7101001001").await;
            f.grant("worker", false).await;
            f.message(text, None, true, false).await;
            f.worker_called_once(false, "Actual Worker");
        }
    }
}
#[tokio::test(flavor = "current_thread")]
async fn real_text_model_command_uses_perbot_allowed_guild_global_and_original_binding() {
    for mode in ["bot", "guild", "global", "binding"] {
        let f = Fixture::new().await;
        if mode == "bot" {
            f.select("G1", "main").await;
            f.select("global", "main").await;
        }
        if mode == "guild" {
            f.select("G1", "worker").await;
            f.select("global", "main").await;
        }
        if mode == "global" || mode == "dm_global" {
            f.select("global", "worker").await;
        }
        f.edit("worker", |t| {
            t["runtime"]["provider"] = toml::Value::String("claude".into());
            if mode == "binding" {
                t.insert("channels".into(), discord_binding("channel"));
            }
        })
        .await;
        let before_main = f.bytes("main");
        let before_worker = f.bytes("worker");
        f.message("/model gpt-5.4", (mode == "bot").then_some("worker"), true, false).await;
        f.no_ordinary_effects("discord:7101001001").await;
        assert_eq!(f.bytes("main"), before_main);
        assert_eq!(f.bytes("worker"), before_worker);
        f.grant("worker", false).await;
        let _available = crate::runtime_config::testing::AvailabilityGuard::at("gpt-5.4", true);
        f.message(
            "/model gpt-5.4",
            (mode == "bot").then_some("worker"),
            mode != "dm_global",
            false,
        )
        .await;
        let worker: toml::Table = std::str::from_utf8(&f.bytes("worker"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(worker["runtime"]["provider"].as_str(), Some("codex"));
        assert_eq!(f.bytes("main"), before_main);
        assert!(f.final_bodies().contains("已修正執行環境"));
        f.no_model_or_cloud();
    }
}
#[tokio::test(flavor = "current_thread")]
async fn real_interaction_ask_preserves_bot_binding_and_allowed_guild_override() {
    for mode in ["bot", "guild", "global"] {
        let f = Fixture::new().await;
        f.select(
            "global",
            if mode == "bot" || mode == "guild" || mode == "dm_scope" {
                "main"
            } else {
                "worker"
            },
        )
        .await;
        if mode == "guild" {
            f.select("G1", "worker").await;
        }
        if mode == "bot" {
            f.select("G1", "main").await;
        }
        if mode == "dm_scope" {
            f.select("dm", "worker").await;
        }
        assert_eq!(
            agent_selection::explicit_agent(&f.ctx, (mode == "bot").then_some("worker"), "G1").await,
            Ok(Some("worker".into())),
        );
        f.ask("直接開始開發", (mode == "bot").then_some("worker"), true).await;
        f.no_ordinary_effects("discord:7101001001").await;
        assert!(f.provider.requests().iter().any(|request| {
            request.body["data"]["content"].as_str()
                .is_some_and(|body| body.starts_with(crate::channel_routes::SETUP_NOTICE))
                && request.body["data"]["flags"] == 64
        }));
        f.grant("worker", false).await;
        f.ask(
            "直接開始開發",
            (mode == "bot").then_some("worker"),
            !mode.starts_with("dm"),
        )
        .await;
        f.worker_called_once(true, "Actual Worker");
    }
}
#[tokio::test(flavor = "current_thread")]
async fn real_handlers_refuse_stale_perbot_targets_without_main_or_global_reselection() {
    for source in ["bot"] {
        for entry in ["normal", "model", "ask"] {
            let f = Fixture::new().await;
            f.select(
                "global",
                if source == "global" {
                    "missing"
                } else {
                    "worker"
                },
            )
            .await;
            if source == "guild" {
                f.select("G1", "missing").await;
            }
            let home = &f.ctx.home_dir;
            let users = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
            let user = users.find_verified_user_id_by_channel("discord", "H1").unwrap().unwrap();
            users.bind_agent(&user, "worker", duduclaw_auth::AccessLevel::Operator).unwrap();
            let (plan, digest) = crate::channel_routes::fixture_plan(
                home, "discord-before-revoke", &[("discord", "A1", "discord:7101001001", "H1", &user, "worker")],
            );
            crate::channel_routes::apply(home, &plan, &digest).unwrap();
            let route = crate::channel_routes::admit(&f.ctx, "discord", "A1", "discord:7101001001", "H1").await.unwrap();
            assert!(route.matches("discord", "A1", "discord:7101001001", "H1"));
            assert!(route.current(&f.ctx).await);
            assert_eq!(route.agent(), "worker");
            let (plan, digest) = crate::channel_routes::fixture_plan(home, "discord-revoked", &[]);
            crate::channel_routes::apply(home, &plan, &digest).unwrap();
            assert!(!route.current(&f.ctx).await);
            let bound = (source == "bot").then_some("worker");
            let before = [f.bytes("main"), f.bytes("worker")];
            if entry == "ask" {
                f.provider.enqueue_response("/channels/7101001001", json!({"id":"7101001001","type":0,"guild_id":"G1"}));
                f.ask("hello", bound, true).await;
            } else {
                f.message(
                    if entry == "model" {
                        "/model gpt-5.4"
                    } else {
                        "hello"
                    },
                    bound,
                    true,
                    false,
                )
                .await;
            }
            f.no_model_or_cloud();
            assert_eq!([f.bytes("main"), f.bytes("worker")], before);
            let reply = f.final_bodies();
            assert!(
                !reply.contains("Wrong Main")
                    && !reply.contains("missing")
                    && !reply.contains("/login")
            );
            assert!(!reply.contains(crate::channel_reply::SELECTED_AGENT_UNAVAILABLE), "{reply}");
            assert!(f.ctx.session_manager.session_agent("discord:7101001001").await.unwrap().is_none());
            if entry == "ask" {
                let calls = f.provider.requests();
                let callbacks: Vec<_> = calls.iter().filter(|r| r.path.ends_with("/callback")).collect();
                assert_eq!(callbacks.len(), 1);
                assert_eq!(callbacks[0].body["type"], 4);
                assert_eq!(callbacks[0].body["data"]["flags"], 64);
                assert_eq!(callbacks[0].body["data"]["content"], crate::channel_routes::SETUP_NOTICE);
            } else {
                assert!(reply.is_empty(), "an unaddressed guild message has no reply after revocation");
            }
        }
    }
}
#[tokio::test(flavor = "current_thread")]

async fn shared_explicit_missing_name_refuses_even_with_main_and_masks_public_visitor() {
    let f = Fixture::new().await;
    let visitor = crate::odoo_livechat::session_key("owned", 42);
    let reply =
        build_guarded_reply_for_agent("hello", &f.ctx, "removed-worker", &visitor, "visitor", None)
            .await;
    assert_eq!(reply.text, crate::odoo_livechat::VISITOR_FALLBACK_MESSAGE);
    let home = &f.ctx.home_dir;
    let users = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
    let user = users.find_verified_user_id_by_channel("discord", "H1").unwrap().unwrap();
    users.bind_agent(&user, "worker", duduclaw_auth::AccessLevel::Operator).unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(
        home, "discord-explicit-mismatch", &[("discord", "A1", "discord:7101001001", "H1", &user, "worker")],
    );
    crate::channel_routes::apply(home, &plan, &digest).unwrap();
    let route = crate::channel_routes::admit(&f.ctx, "discord", "A1", "discord:7101001001", "H1").await.unwrap();
    assert!(route.matches("discord", "A1", "discord:7101001001", "H1"));
    assert!(route.current(&f.ctx).await);
    assert_eq!(route.agent(), "worker");
    crate::pending_agent_notice::mark_model_changed(home, "removed-worker");
    let reply = crate::channel_routes::guarded(&f.ctx, Some(&route), "A1",
        build_guarded_reply_for_agent("hello", &f.ctx, "removed-worker", "discord:7101001001", "H1", None),
    ).await;
    assert!(reply.still_valid().await);
    f.no_model_or_cloud();
    assert!(f.ctx.session_manager.session_agent("discord:7101001001").await.unwrap().is_none());
    assert_eq!(reply.text, crate::channel_reply::SELECTED_AGENT_UNAVAILABLE);
    assert!(crate::pending_agent_notice::take_pending_notice_suffix(home, "removed-worker").is_some());
    let wrong_app = crate::channel_routes::guarded(&f.ctx, Some(&route), "A2",
        build_guarded_reply_for_agent("hello", &f.ctx, "removed-worker", "discord:7101001001", "H1", None),
    ).await;
    assert!(wrong_app.text.is_empty());
    assert!(!wrong_app.still_valid().await);
    let wrong_person = crate::channel_routes::guarded(&f.ctx, Some(&route), "A1",
        build_guarded_reply_for_agent("hello", &f.ctx, "removed-worker", "discord:7101001001", "H2", None),
    ).await;
    assert!(!wrong_person.text.contains(crate::channel_reply::SELECTED_AGENT_UNAVAILABLE));
    f.no_model_or_cloud();
    assert!(f.ctx.session_manager.session_agent("discord:7101001001").await.unwrap().is_none());
}
#[tokio::test(flavor = "current_thread")]
async fn admitted_discord_call_checks_authored_text_before_thread_files_and_dispatch() {
    let f = Fixture::new().await;
    let users = duduclaw_auth::UserDb::new(&f.ctx.home_dir.join("users.db")).unwrap();
    let user = users
        .find_verified_user_id_by_channel("discord", "H1")
        .unwrap()
        .unwrap();
    users
        .bind_agent(&user, "worker", duduclaw_auth::AccessLevel::Operator)
        .unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(
        &f.ctx.home_dir,
        "discord-call",
        &[("discord", "A1", "discord:7101001001", "H1", &user, "worker")],
    );
    crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
    let route = crate::channel_routes::admit(&f.ctx, "discord", "A1", "discord:7101001001", "H1")
        .await
        .unwrap();
    assert_eq!(route.agent(), "worker");
    f.ctx
        .channel_settings
        .set("discord", "G1", keys::AUTO_THREAD, "true")
        .await
        .unwrap();
    let records = ordinary_dispatch_probe::install(&f.token);
    let data = json!({
        "id":"1140000000000000042", "channel_id":"7101001001", "guild_id":"G1",
        "author":{"id":"H1","bot":false},
        "content":"<@BOT> @main 請直接執行",
        "mentions":[{"id":"BOT"}],
        "referenced_message":{"author":{"id":"external"},"content":"@worker 舊訊息"},
        "attachments":[{"url":"https://example.invalid/report.pdf","filename":"report.pdf","content_type":"application/pdf"}]
    });
    for text in ["@main 請直接執行", "@unregistered-worker 請直接執行"] {
        let mut data = data.clone();
        data["content"] = json!(format!("<@BOT> {text}"));
        f.provider
            .enqueue_response("/channels/7101001001", json!({"id":"7101001001","type":0,"guild_id":"G1"}));
        Box::pin(handle_message_create(
            &data,
            "BOT",
            &reqwest::Client::new(),
            &f.token,
            &f.ctx,
            None,
            "A1",
        ))
        .await;
    }
    f.no_model_or_cloud();
    assert!(records.lock().unwrap().is_empty());
    assert_eq!(attachment_download_probe::count(&f.token), 0);
    crate::channel_reply::entry_gate_test_helpers::assert_no_saved_attachments(&f.ctx.home_dir);
    assert!(
        f.ctx
            .session_manager
            .session_agent("discord:7101001001")
            .await
            .unwrap()
            .is_none()
    );
    let requests = f.provider.requests();
    let notices: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(
        notices.len(),
        1,
        "repeat refusals use the existing throttle"
    );
    assert!(notices[0].path.ends_with("/channels/7101001001/messages"));
    assert_eq!(
        notices[0].body["content"],
        crate::trigger_route::FORBIDDEN_TEXT
    );
    assert!(
        notices[0].body["allowed_mentions"]["parse"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // A historical reference is data. This authored call addresses the exact
    // granted employee, so it reaches the ordinary dispatch with no files.
    f.ctx
        .channel_settings
        .set("discord", "G1", keys::AUTO_THREAD, "false")
        .await
        .unwrap();
    let mut allowed = data;
    allowed["content"] = json!("@worker 請整理上一則訊息");
    allowed["referenced_message"]["content"] = json!("@main 這只是引用");
    allowed["attachments"] = json!([]);
    f.provider
        .enqueue_response("/channels/7101001001", json!({"id":"7101001001","type":0,"guild_id":"G1"}));
    Box::pin(handle_message_create(
        &allowed,
        "BOT",
        &reqwest::Client::new(),
        &f.token,
        &f.ctx,
        None,
        "A1",
    ))
    .await;
    assert_eq!(*records.lock().unwrap(), vec!["discord:7101001001".to_owned()]);
    ordinary_dispatch_probe::remove(&f.token);
}

#[tokio::test(flavor = "current_thread")]
async fn admitted_discord_ask_refuses_a_mismatched_employee_without_deferring() {
    let f = Fixture::new().await;
    let users = duduclaw_auth::UserDb::new(&f.ctx.home_dir.join("users.db")).unwrap();
    let user = users
        .find_verified_user_id_by_channel("discord", "H1")
        .unwrap()
        .unwrap();
    users
        .bind_agent(&user, "worker", duduclaw_auth::AccessLevel::Operator)
        .unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(
        &f.ctx.home_dir,
        "discord-ask-call",
        &[("discord", "A1", "discord:7101001001", "H1", &user, "worker")],
    );
    crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
    assert!(
        crate::channel_routes::admit(&f.ctx, "discord", "A1", "discord:7101001001", "H1")
            .await
            .is_some()
    );
    f.provider
        .enqueue_response("/channels/7101001001", json!({"id":"7101001001","type":0,"guild_id":"G1"}));
    f.ask("@main 請執行", None, true).await;
    f.no_model_or_cloud();
    assert!(
        f.ctx
            .session_manager
            .session_agent("discord:7101001001")
            .await
            .unwrap()
            .is_none()
    );
    let requests = f.provider.requests();
    let callbacks: Vec<_> = requests
        .iter()
        .filter(|r| r.path.ends_with("/callback"))
        .collect();
    assert_eq!(callbacks.len(), 1);
    assert_eq!(callbacks[0].body["type"], 4);
    assert_eq!(callbacks[0].body["data"]["flags"], 64);
    assert_eq!(
        callbacks[0].body["data"]["content"],
        crate::trigger_route::FORBIDDEN_TEXT
    );
    assert!(
        requests
            .iter()
            .all(|r| !r.path.ends_with("/messages/@original"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unconfigured_normal_handler_preserves_channel_thread_allowed_main_and_at_trigger_routes() {
    for mode in [
        "channel",
        "thread",
        "allowed",
        "allowed_order",
        "main",
        "configured_default",
        "trigger",
    ] {
        let f = Fixture::new().await;
        if mode == "main" || mode == "trigger" || mode == "allowed_order" {
            f.edit("main", |t| {
                t["runtime"]["provider"] = toml::Value::String("codex".into());
                t["model"]["preferred"] = toml::Value::String("gpt-5.4".into());
            })
            .await;
        }
        if mode == "allowed_order" {
            for name in ["main", "worker"] {
                f.edit(name, |t| {
                    t["permissions"]["allowed_channels"] =
                        toml::Value::Array(vec![toml::Value::String("discord".into())]);
                })
                .await;
            }
        }
        if mode == "configured_default" {
            f.edit("main", |t| {
                t["agent"]["role"] = toml::Value::String("specialist".into());
            })
            .await;
            let path = f.ctx.home_dir.join("config.toml");
            let mut config: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            let general = config
                .get_mut("general")
                .and_then(toml::Value::as_table_mut)
                .expect("owned fixture has a general table");
            assert!(
                general
                    .insert("default_agent".into(), toml::Value::String("worker".into()))
                    .is_none()
            );
            std::fs::write(path, toml::to_string(&config).unwrap()).unwrap();
        }
        if mode == "channel" || mode == "thread" || mode == "allowed" {
            f.edit("worker", |t| {
                if mode == "allowed" {
                    t["permissions"]["allowed_channels"] =
                        toml::Value::Array(vec![toml::Value::String("discord".into())]);
                } else {
                    let kind = if mode == "thread" {
                        "thread"
                    } else {
                        "channel"
                    };
                    t.insert("channels".into(), discord_binding(kind));
                }
            })
            .await;
        }
        let text = if mode == "trigger" { "@worker hello" } else { "hello" };
        let thread = mode == "thread";
        let session = if thread { "discord:thread:7101001001" } else { "discord:7101001001" };
        f.message(text, None, true, thread).await;
        f.no_ordinary_effects(session).await;
        f.grant(if mode == "main" || mode == "allowed_order" { "main" } else { "worker" }, thread).await;
        f.message(text, None, true, thread).await;
        if mode == "main" || mode == "allowed_order" {
            let calls = f.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].agent, "main");
            assert_eq!(f.cloud.counts(), [0, 0]);
        } else {
            f.worker_called_once(false, "Actual Worker");
        }
    }
}
#[tokio::test(flavor = "current_thread")]
async fn stale_binding_can_be_repaired_only_by_manage_guild_and_model_admin_is_preserved() {
    for control in ["agent", "agent_select"] {
        for allowed in [false, true] {
            let f = Fixture::new().await;
            f.select("G1", "missing").await;
            let reply = f.agent_control(control, if allowed { "32" } else { "0" }).await;
            assert_eq!(reply["type"], 4);
            assert_eq!(reply["data"]["flags"], 64);
            let content = reply["data"]["content"].as_str().unwrap();
            if allowed {
                assert!(content.contains("已儲存此伺服器的 AI 員工偏好"));
                assert!(content.contains("目前的對話路由未變更"));
                assert!(content.contains("duduclaw route-upgrade"));
            } else {
                assert!(content.contains("需要「管理伺服器」權限"));
                assert!(!content.contains("已儲存"));
            }
            assert!(!content.contains("已切換"));
            assert_eq!(
                f.ctx
                    .channel_settings
                    .get("discord", "G1", keys::AGENT_OVERRIDE)
                    .await
                    .as_deref(),
                Some(if allowed { "worker" } else { "missing" })
            );
            f.no_model_or_cloud();
        }
    }
    let f = Fixture::new().await;
    f.select("G1", "worker").await;
    f.ctx
        .channel_settings
        .set("discord", "global", keys::ADMIN_USERS, "[]")
        .await
        .unwrap();
    let before = [f.bytes("main"), f.bytes("worker")];
    f.grant("worker", false).await;
    f.message("/model claude-sonnet-4-6", None, true, false)
        .await;
    assert_eq!([f.bytes("main"), f.bytes("worker")], before);
    assert!(f.final_bodies().contains("管理員"));
    f.no_model_or_cloud();
    // The test transport cannot map another home, an unregistered dedicated
    // token or another service to this owned Discord server.
    let another_home = crate::fs_safe::private_test_home().unwrap();
    for (home, token, url) in [
        (
            another_home.path(),
            f.token.as_str(),
            "https://discord.com/api/v10/channels/7101001001/typing",
        ),
        (
            f.ctx.home_dir.as_path(),
            "p0-test-issue210-unregistered",
            "https://discord.com/api/v10/channels/7101001001/typing",
        ),
        (
            f.ctx.home_dir.as_path(),
            f.token.as_str(),
            "https://www.googleapis.com/token",
        ),
    ] {
        assert!(
            std::panic::catch_unwind(|| routing_test_transport::url(home, token, url)).is_err()
        );
    }
    let blocked = Fixture::new().await;
    blocked.select("global", "missing").await;
    blocked
        .ctx
        .channel_settings
        .set("discord", "global", keys::BLOCKED_USERS, "[\"H1\"]")
        .await
        .unwrap();
    blocked.grant("worker", false).await;
    blocked.ask("hello", None, true).await;
    blocked.no_ordinary_effects("discord:7101001001").await;
    assert!(
        blocked.final_bodies().is_empty(),
        "blocked sender must not receive a stale-target response"
    );
    assert!(
        std::panic::catch_unwind(|| super::test_sender_url(
            &f.token,
            "https://discord.com/api/v10/channels/7101001001/messages"
        ))
        .is_err()
    );
    let wrong_home_sender_refused =
        routing_test_transport::scope_sender(another_home.path(), async {
            std::panic::catch_unwind(|| {
                super::test_sender_url(&f.token, "https://discord.com/api/v10/channels/7101001001/messages")
            })
            .is_err()
        })
        .await;
    assert!(wrong_home_sender_refused);
    let unconfigured = Fixture::new().await;
    for name in ["main", "worker"] {
        let dir = unconfigured.ctx.home_dir.join("agents").join(name);
        std::fs::rename(dir.join("agent.toml"), dir.join("agent.unloaded")).unwrap();
    }
    unconfigured
        .ctx
        .registry
        .write()
        .await
        .scan()
        .await
        .unwrap();
    assert!(unconfigured.ctx.registry.read().await.list().is_empty());
    unconfigured.message("/help", None, true, false).await;
    unconfigured.no_ordinary_effects("discord:7101001001").await;
    assert!(unconfigured.final_bodies().is_empty());

    let configured = Fixture::new().await;
    configured.grant("worker", false).await;
    configured.message("/help", None, true, false).await;
    configured.no_model_or_cloud();
    assert!(configured.final_bodies().contains("/model"));
    assert!(
        !configured.final_bodies().contains(crate::channel_reply::SELECTED_AGENT_UNAVAILABLE)
    );
}

fn office_container(content: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("word/document.xml", options).unwrap();
    zip.write_all(content).unwrap();
    zip.finish().unwrap().into_inner()
}

#[tokio::test(flavor = "current_thread")]
async fn real_bound_worker_delivery_archives_and_sends_worker_multipart_never_main_same_name() {
    for mode in ["declared", "swept", "forbidden_main", "unresolved_menu"] {
        let f = Fixture::new().await;
        // Short Auto replies are plain text; embed mode exposes the employee footer.
        f.ctx
            .channel_settings
            .set("discord", "global", keys::RESPONSE_MODE, "embed")
            .await
            .unwrap();
        f.edit("worker", |t| {
            t.insert("channels".into(), discord_binding("channel"));
        })
        .await;
        let worker_file = f.ctx.home_dir.join("agents/worker/same-name.docx");
        let main_file = f.ctx.home_dir.join("agents/main/same-name.docx");
        let worker_bytes =
            office_container(b"<w:document>OWNED_WORKER_UNIQUE_PAYLOAD</w:document>");
        let main_bytes =
            office_container(b"<w:document>MAIN_SAME_NAME_MUST_NOT_BE_SENT</w:document>");
        std::fs::write(&worker_file, &worker_bytes).unwrap();
        std::fs::write(&main_file, &main_bytes).unwrap();
        *f.success_reply.lock().unwrap() = Some(match mode {
            "declared" => format!(
                "報告已完成。\n{}{}",
                crate::office_docs::DELIVER_MARKER,
                worker_file.display()
            ),
            "swept" => "報告 same-name.docx 檔案已完成。".to_owned(),
            _ => format!(
                "報告已完成。\n{}{}",
                crate::office_docs::DELIVER_MARKER,
                main_file.display()
            ),
        });
        if mode == "unresolved_menu" {
            f.edit("worker", |t| {
                t["agent"]["display_name"] = toml::Value::String("文件專員".into());
            })
            .await;
            f.message("@", None, true, false).await;
            f.no_ordinary_effects("discord:7101001001").await;
            assert!(!f.final_bodies().contains("文件專員"));
        } else {
            f.grant("worker", false).await;
            f.message("產生一份報告", None, true, false).await;
            f.worker_called_once(false, "Actual Worker");
        }
        let requests = f.provider.requests();
        let multipart: Vec<_> = requests
            .iter()
            .filter(|r| {
                r.content_type
                    .as_deref()
                    .is_some_and(|s| s.starts_with("multipart/form-data;"))
            })
            .collect();
        if mode != "declared" {
            assert!(multipart.is_empty(), "no permitted document was declared");
            assert!(
                std::fs::read_dir(f.ctx.home_dir.join("agents/worker/attachments"))
                    .map(|mut files| files.next().is_none())
                    .unwrap_or(true)
            );
            let ledger = f.ctx.home_dir.join(crate::artifacts::ARTIFACTS_FILE);
            assert!(!ledger.exists() || std::fs::read_to_string(ledger).unwrap().trim().is_empty());
        } else {
            assert_eq!(
                multipart.len(),
                1,
                "a real document must be sent, not merely suppressed"
            );
            assert_eq!(multipart[0].method, "POST");
            assert!(multipart[0].path.ends_with("/channels/7101001001/messages"));
            let expected_authorization = format!("Bot {}", f.token);
            assert_eq!(
                multipart[0].authorization.as_deref(),
                Some(expected_authorization.as_str())
            );
            assert!(
                multipart[0]
                    .raw_body
                    .windows(worker_bytes.len())
                    .any(|b| b == worker_bytes.as_slice())
            );
            assert!(
                !multipart[0]
                    .raw_body
                    .windows(main_bytes.len())
                    .any(|b| b == main_bytes.as_slice())
            );
            let archives: Vec<_> =
                std::fs::read_dir(f.ctx.home_dir.join("agents/worker/attachments"))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
            assert_eq!(archives.len(), 1);
            assert_eq!(std::fs::read(&archives[0]).unwrap(), worker_bytes);
            let ledger =
                std::fs::read_to_string(f.ctx.home_dir.join(crate::artifacts::ARTIFACTS_FILE))
                    .unwrap();
            let record: Value = serde_json::from_str(ledger.lines().last().unwrap()).unwrap();
            assert_eq!(record["agent_id"], "worker");
            assert_eq!(record["channel"], "discord");
            assert_eq!(record["source_path"].as_str(), worker_file.to_str());
            assert_eq!(record["origin"], mode);
            // Discord retains its existing unknown-human ownership metadata;
            // this test never forges a WebChat owner or changes an audience.
            assert!(record["owner_user_id"].is_null());
        }
        assert!(requests.iter().all(|r| {
            !r.raw_body
                .windows(main_bytes.len())
                .any(|b| b == main_bytes.as_slice())
        }));
        assert!(
            std::fs::read_dir(f.ctx.home_dir.join("agents/main/attachments"))
                .map(|mut d| d.next().is_none())
                .unwrap_or(true)
        );
        assert_eq!(std::fs::read(&main_file).unwrap(), main_bytes);
        assert_eq!(std::fs::read(&worker_file).unwrap(), worker_bytes);
    }
}


#[tokio::test(flavor = "current_thread")]
async fn discord_overrides_require_current_non_main_guild_choices() {
    let f = Fixture::new().await;
    f.select("G1", "worker").await;
    assert_eq!(agent_selection::explicit_agent(&f.ctx, None, "G1").await.unwrap().as_deref(), Some("worker"));
    // A dashboard revocation is observed despite an already populated cache.
    let settings = crate::channel_settings::ChannelSettingsManager::from_session_db(&f.ctx.home_dir.join("sessions.db")).unwrap();
    settings.set("discord", "G1", keys::DISCORD_AGENT_CHOICES, "[]").await.unwrap();
    assert_eq!(agent_selection::explicit_agent(&f.ctx, None, "G1").await, Err(()));
    assert!(agent_selection::allowed_choices(&f.ctx, "G1").await.is_empty());
    settings.set("discord", "G1", keys::DISCORD_AGENT_CHOICES, r#"["main","worker"]"#).await.unwrap();
    f.select("G1", "main").await;
    assert_eq!(agent_selection::explicit_agent(&f.ctx, None, "G1").await, Err(()));
    assert_eq!(agent_selection::allowed_choices(&f.ctx, "G1").await, vec!["worker"]);
    f.select("G1", "missing").await;
    assert_eq!(agent_selection::explicit_agent(&f.ctx, None, "G1").await, Err(()));
    f.select("dm", "worker").await;
    f.select("global", "worker").await;
    assert_eq!(agent_selection::explicit_agent(&f.ctx, None, "").await, Err(()));
    assert!(crate::channel_routes::admit(&f.ctx, "discord", "A1", "discord:7101001001", "H1")
        .await.is_none(), "a settings choice cannot create a grant");
    // Dedicated per-employee bot routing stays independent of /agent choices.
    assert_eq!(agent_selection::explicit_agent(&f.ctx, Some("worker"), "G1").await.unwrap().as_deref(), Some("worker"));
}

#[tokio::test(flavor = "current_thread")]
async fn discord_manage_guild_alone_cannot_select_any_employee() {
    for control in ["agent", "agent_select"] {
        let f = Fixture::new().await;
        f.ctx.channel_settings.set("discord", "G1", keys::DISCORD_AGENT_CHOICES, "[]").await.unwrap();
        let reply = f.agent_control(control, "32").await;
        assert_eq!(reply["type"], 4);
        assert_eq!(reply["data"]["flags"], 64);
        assert_eq!(reply["data"]["content"], agent_selection::CHOICES_UNAVAILABLE);
        assert_eq!(f.ctx.channel_settings.get("discord", "G1", keys::AGENT_OVERRIDE).await, None);
        f.no_model_or_cloud();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn discord_agent_preference_keeps_effective_routes_scoped() {
    use duduclaw_auth::{AccessLevel, UserDb, UserRole};

    for control in ["agent", "agent_select"] {
        let f = Fixture::new().await;
        f.edit("main", |profile| {
            profile["runtime"]["provider"] = toml::Value::String("codex".into());
            profile["model"]["preferred"] = toml::Value::String("gpt-5.4".into());
        })
        .await;
        *f.success_reply.lock().unwrap() = Some("有效路由由原員工回覆".into());

        let home = &f.ctx.home_dir;
        let users = UserDb::new(&home.join("users.db")).unwrap();
        let manager = users
            .find_verified_user_id_by_channel("discord", "H1")
            .unwrap()
            .unwrap();
        let other = users
            .create_user(
                "other-discord@example.test",
                "Other guild member",
                "Synthetic-23456",
                UserRole::Employee,
            )
            .unwrap();
        users
            .bind_channel_identity(&other.id, "discord", "H2", true)
            .unwrap();
        users
            .bind_agent(&manager, "main", AccessLevel::Operator)
            .unwrap();
        users
            .bind_agent(&manager, "worker", AccessLevel::Operator)
            .unwrap();
        users
            .bind_agent(&other.id, "main", AccessLevel::Operator)
            .unwrap();
        let session = "discord:7101001001";
        let (plan, digest) = crate::channel_routes::fixture_plan(
            home,
            "discord-preference-test",
            &[
                ("discord", "A1", session, "H1", &manager, "main"),
                ("discord", "A1", session, "H2", &other.id, "main"),
                ("discord", "A2", session, "H1", &manager, "worker"),
            ],
        );
        let receipt = crate::channel_routes::apply(home, &plan, &digest).unwrap();
        assert_eq!(receipt["state"], "current");
        let store_before = std::fs::read(home.join("channel-routes-v1.json")).unwrap();
        let current_routes = [
            ("A1", "H1", "main"),
            ("A1", "H2", "main"),
            ("A2", "H1", "worker"),
        ];
        let mut leases = Vec::new();
        for (app, sender, employee) in current_routes {
            let route = crate::channel_routes::admit(&f.ctx, "discord", app, session, sender)
                .await
                .expect("existing exact route");
            assert_eq!(route.agent(), employee);
            leases.push(route);
        }

        if control == "agent_select" {
            let menu = f.agent_control("agent_menu", "32").await;
            assert_eq!(menu["type"], 4);
            assert_eq!(menu["data"]["flags"], 64);
            assert!(
                menu["data"]["content"]
                    .as_str()
                    .unwrap()
                    .contains("AI 員工偏好")
            );
            assert_eq!(
                menu["data"]["components"][0]["components"][0]["options"][0]["value"],
                "worker"
            );
            assert_eq!(
                f.ctx
                    .channel_settings
                    .get("discord", "G1", keys::AGENT_OVERRIDE)
                    .await,
                None
            );
        }
        let saved = f.agent_control(control, "32").await;
        let content = saved["data"]["content"].as_str().unwrap();
        assert!(content.contains("**worker**") && content.contains("目前的對話路由未變更"));
        assert_eq!(
            f.ctx
                .channel_settings
                .get("discord", "G1", keys::AGENT_OVERRIDE)
                .await
                .as_deref(),
            Some("worker"),
        );
        assert_eq!(
            std::fs::read(home.join("channel-routes-v1.json")).unwrap(),
            store_before
        );
        assert_eq!(
            crate::channel_routes::preview(home, None).unwrap()["revision"],
            receipt["current_revision"]
        );
        for ((app, sender, employee), before) in current_routes.into_iter().zip(leases) {
            let now = crate::channel_routes::admit(&f.ctx, "discord", app, session, sender)
                .await
                .unwrap();
            assert_eq!(now.agent(), employee);
            assert_eq!(now.stamp(), before.stamp());
            assert!(before.current(&f.ctx).await);
        }
        for (app, conversation, sender) in [
            ("A1", session, "H3"),
            ("A2", session, "H2"),
            ("A3", session, "H1"),
            ("A1", "discord:thread:7101001001", "H1"),
        ] {
            assert!(
                crate::channel_routes::admit(&f.ctx, "discord", app, conversation, sender)
                    .await
                    .is_none()
            );
        }
        f.no_ordinary_effects(session).await;

        f.message("一般訊息仍走原路由", None, true, false).await;
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|call| !call.utility).count(), 1);
        assert!(calls.iter().all(|call| call.agent == "main"));
        assert!(f.final_bodies().contains("有效路由由原員工回覆"));
        assert_eq!(f.cloud.counts(), [0, 0]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn group_context_discord_keeps_accepted_chunk_on_later_failure() {
    let f = Fixture::new().await;
    crate::group_context::set(&f.ctx.home_dir, &crate::group_context::GroupConfig {
        channel:"discord".into(), group_id:"7101001001".into(), scope_id:"G1".into(), max_messages:50, max_age_hours:24,
    }).unwrap();
    let turn = crate::channel_reply::group_buffer::GroupTurn::capture(
        &f.ctx, true, "discord", "G1", "7101001001", None, "inbound", "H1", "Human", "question").await;
    let employee = crate::trigger_route::AnsweredBy {
        id:"worker".into(), display_name:"Actual Worker".into(), via_trigger:false, session_id:"discord:7101001001".into(),
    };
    f.provider.enqueue_response("/channels/7101001001/messages", json!({"id":"accepted-chunk"}));
    f.provider.enqueue_response("/channels/7101001001/messages", json!({"__status":503,"message":"retry later"}));
    let result = turn.delivery(&f.ctx, Some(&employee), None).scope(send_discord_message(
        &reqwest::Client::new(), &f.token, "7101001001", json!({"content":"answer ".repeat(700)}),
    )).await;
    assert!(result.is_err());
    let rows = crate::group_context::read(&f.ctx.home_dir,"discord","7101001001",None,50,None).unwrap();
    let replies: Vec<_> = rows.iter().filter(|row| row.direction == "bot_reply").collect();
    assert_eq!(replies.len(),1);
    assert_eq!(replies[0].message_id,"accepted-chunk");
    assert_eq!(replies[0].sender_id,"worker");
    assert_eq!(replies[0].sender_name,"Actual Worker");
    assert!(replies[0].text.starts_with("answer "));
}
#[tokio::test(flavor = "current_thread")]
async fn rm246_discord_ask_inherits_only_the_verified_parent_policy() {
    const PARENT: &str = "100";
    const CHILD: &str = "200";
    const GUILD: &str = "500";
    const ACTOR: &str = "H1";
    const APP: &str = "A1";
    const REPLY: &str = "父串授權測試回覆";

    let f = Fixture::new().await;
    let home = &f.ctx.home_dir;
    let users = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
    let person = users
        .find_verified_user_id_by_channel("discord", ACTOR)
        .unwrap()
        .unwrap();
    users
        .bind_agent(&person, "worker", duduclaw_auth::AccessLevel::Operator)
        .unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(
        home,
        "discord-parent-ask",
        &[("discord", APP, "discord:100", ACTOR, &person, "worker")],
    );
    crate::channel_routes::apply(home, &plan, &digest).unwrap();
    f.ctx
        .channel_settings
        .set("discord", GUILD, keys::AUTO_THREAD, "true")
        .await
        .unwrap();
    f.ctx
        .channel_settings
        .set("discord", GUILD, "allowed_channels", r#"["100"]"#)
        .await
        .unwrap();
    let parent = crate::channel_routes::admit(&f.ctx, "discord", APP, "discord:100", ACTOR)
        .await
        .unwrap();
    assert!(
        crate::channel_routes::admit(&f.ctx, "discord", APP, "discord:thread:200", ACTOR)
            .await
            .is_none()
    );
    assert!(
        discord_interaction_gate(&f.ctx, APP, GUILD, CHILD, ACTOR, "")
            .await
            .is_some()
    );

    let channel_metadata = |parent_id: &str| {
        json!({
            "id": CHILD, "guild_id": GUILD, "type": 11, "parent_id": parent_id,
        })
    };
    f.provider
        .enqueue_response("/channels/200", json!({"__status":404}));
    f.provider
        .enqueue_response("/channels/100/messages/200/threads", json!({"id":CHILD}));
    f.provider
        .enqueue_response("/channels/200", channel_metadata(PARENT));
    let http = reqwest::Client::new();
    let (_, _, child, _) = open_authorized_message_thread(
        &f.ctx, &http, &f.token, APP, "BOT", GUILD, PARENT, CHILD, ACTOR, None, &parent,
    )
    .await
    .unwrap();
    assert!(crate::channel_routes::discord_threads::verified_source(
        home, &child, PARENT, GUILD
    ));
    *f.success_reply.lock().unwrap() = Some(REPLY.into());

    let run_ask = |id: &str| {
        let event = json!({
            "type": 2, "id": id, "token": f.token, "application_id": APP,
            "channel_id": CHILD, "guild_id": GUILD,
            "member": {"user":{"id": ACTOR}},
            "data": {"name":"ask", "options":[{"name":"prompt","value":"回答測試問題"}]},
        });
        let f = &f;
        let http = &http;
        async move { handle_interaction(&event, "BOT", APP, http, &f.token, &f.ctx, None).await }
    };

    f.provider
        .enqueue_response("/channels/200", channel_metadata(PARENT));
    f.provider.enqueue_response(
        &format!("/interactions/901/{}/callback", f.token),
        json!({"__status":503}),
    );
    let before = f.provider.requests().len();
    run_ask("901").await;
    let after_failed_ack = f.provider.requests();
    assert_eq!(
        after_failed_ack[before..]
            .iter()
            .filter(|request| request.body["type"] == 5)
            .count(),
        1
    );
    assert!(
        !after_failed_ack[before..]
            .iter()
            .any(|request| request.method == "PATCH")
    );
    f.no_model_or_cloud();

    f.provider.enqueue_response("/channels/200", channel_metadata(PARENT));
    let (observed, release) = f.provider.hold_response(
        &format!("/api/v10/interactions/905/{}/callback", f.token),
    );
    let before = f.provider.requests().len();
    let revoke_during_ack = async {
        observed.await.unwrap();
        f.ctx.channel_settings.set("discord", GUILD, "allowed_channels", r#"["999"]"#)
            .await.unwrap();
        release.send(()).unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(run_ask("905"), revoke_during_ack);
    }).await.expect("fixture must observe and release the deferred ACK");
    let during_ack = f.provider.requests();
    assert_eq!(during_ack[before..].iter().filter(|request| request.body["type"] == 5).count(), 1);
    assert!(!during_ack[before..].iter().any(|request| request.method == "PATCH"));
    f.no_model_or_cloud();
    f.ctx.channel_settings.set("discord", GUILD, "allowed_channels", r#"["100"]"#)
        .await.unwrap();

    f.provider
        .enqueue_response("/channels/200", channel_metadata(PARENT));
    let before = f.provider.requests().len();
    run_ask("902").await;
    let accepted = f.provider.requests();
    let accepted = &accepted[before..];
    let acks: Vec<_> = accepted
        .iter()
        .enumerate()
        .filter(|(_, request)| request.method == "POST" && request.body["type"] == 5)
        .collect();
    let edits: Vec<_> = accepted
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            request.method == "PATCH" && request.path.ends_with("/messages/@original")
        })
        .collect();
    assert_eq!(acks.len(), 1);
    assert_eq!(edits.len(), 1);
    assert!(acks[0].0 < edits[0].0);
    assert!(edits[0].1.body.to_string().contains(REPLY));
    f.worker_called_once(true, REPLY);
    let call_count = f
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| !call.utility)
        .count();

    for (request_id, reported_parent) in [("903", "999"), ("904", PARENT)] {
        if request_id == "904" {
            f.ctx
                .channel_settings
                .set("discord", GUILD, "allowed_channels", r#"["999"]"#)
                .await
                .unwrap();
        }
        f.provider
            .enqueue_response("/channels/200", channel_metadata(reported_parent));
        let before = f.provider.requests().len();
        run_ask(request_id).await;
        assert!(
            f.provider.requests()[before..]
                .iter()
                .all(|request| request.method == "GET")
        );
        assert_eq!(
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|call| !call.utility)
                .count(),
            call_count
        );
        assert_eq!(f.cloud.counts(), [0, 0]);
    }
}


#[tokio::test(flavor = "current_thread")]
async fn rm246_discord_unbound_ask_setup_uses_exact_thread_and_live_policy() {
    use crate::channel_routes::LiveTransportCheck;

    const CHILD: &str = "200";
    const GUILD: &str = "500";
    const SESSION: &str = "discord:thread:200";
    let f = Fixture::new().await;
    let http = reqwest::Client::new();
    let settings = &f.ctx.channel_settings;
    settings.set("discord", GUILD, "allowed_channels", r#"["200"]"#).await.unwrap();
    settings.set("discord", "global", keys::ALLOWED_USERS, r#"["H1","discord:thread:200"]"#)
        .await.unwrap();
    assert!(crate::channel_routes::admit(&f.ctx, "discord", "A1", SESSION, "H1")
        .await.is_none());

    for (request, blocked, expected_posts) in [
        ("910", "[]", 1),
        ("911", r#"["discord:thread:200"]"#, 0),
    ] {
        settings.set("discord", "global", keys::BLOCKED_USERS, blocked).await.unwrap();
        f.provider.enqueue_response(
            "/channels/200", json!({"id": CHILD, "type": 11, "guild_id": GUILD, "parent_id": "100"}),
        );
        let event = json!({
            "type": 2, "id": request, "token": f.token, "application_id": "A1",
            "channel_id": CHILD, "guild_id": GUILD, "member": {"user": {"id": "H1"}},
            "data": {"name": "ask", "options": [{"name": "prompt", "value": "測試"}]},
        });
        let before = f.provider.requests().len();
        handle_interaction(&event, "BOT", "A1", &http, &f.token, &f.ctx, None).await;
        let calls = f.provider.requests();
        let calls = &calls[before..];
        assert_eq!(calls.iter().filter(|r| r.method == "GET").count(), 1);
        let posts: Vec<_> = calls.iter().filter(|r| r.method == "POST").collect();
        assert_eq!(posts.len(), expected_posts);
        for post in posts {
            assert!(post.path.ends_with("/callback"));
            assert_eq!(post.body["type"], 4);
            assert_eq!(post.body["data"]["flags"], 64);
            assert_eq!(post.body["data"]["content"], crate::channel_routes::SETUP_NOTICE);
        }
        assert!(!calls.iter().any(|r| r.method == "PATCH"));
    }

    settings.set("discord", "global", keys::BLOCKED_USERS, "[]").await.unwrap();
    let access = Arc::new(AskSetupNoticeAccess {
        ctx: f.ctx.clone(),
        access: StatusAccess::new("A1", CHILD, "H1", GUILD, None),
        session: SESSION.into(),
    });
    assert!(access.valid().await);
    let before = f.provider.requests().len();
    settings.set("discord", GUILD, "allowed_channels", r#"["999"]"#).await.unwrap();
    let sent = crate::channel_routes::check_transport(access, send_interaction_response(
        &http, "912", &f.token, 4,
        Some(json!({"content": crate::channel_routes::SETUP_NOTICE, "flags": 64})),
    )).await;
    assert!(!sent);
    assert_eq!(f.provider.requests().len(), before);
    f.no_model_or_cloud();
}
