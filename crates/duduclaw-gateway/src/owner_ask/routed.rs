//! Private routed presence observed by the host after saving an inbound turn.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::{
    channel_routes::InboundRoute,
    recipient_guard::origin::{self, OriginProof},
};

use super::{
    chat::REFUSED,
    store::{Ask, Store},
    surface::Target,
};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS owner_ask_routed_presence_v1 (
        owner TEXT NOT NULL, agent TEXT NOT NULL, session TEXT NOT NULL,
        seen_at INTEGER NOT NULL, target_json TEXT NOT NULL, credential_hash TEXT NOT NULL,
        PRIMARY KEY(owner, agent, session));
        CREATE INDEX IF NOT EXISTS owner_ask_routed_presence_recent_v1
        ON owner_ask_routed_presence_v1(owner,agent,seen_at);",
    )
    .map_err(|e| e.to_string())
}

pub(super) fn review(home: &Path, ask: &Ask, target: &Target) {
    crate::session::routed_takeover::hold_unverified_background(
        home,
        "owner-question",
        &target.channel,
        &target.chat,
        &ask.id,
    );
}

fn destination(route: &InboundRoute) -> Option<(String, Option<String>)> {
    let (channel, _, address, sender) = route.transport_subject();
    match channel {
        "googlechat" => Some((
            crate::googlechat_conversation::space_from_session(address)?.to_owned(),
            crate::googlechat_conversation::thread_from_session(address).map(str::to_owned),
        )),
        "discord" => {
            let chat = address.strip_prefix("discord:")?;
            chat.parse::<u64>().ok().filter(|id| *id > 0)?;
            Some((chat.to_owned(), None))
        }
        "telegram" | "slack" | "line" if duduclaw_core::is_private_session(address, sender) => {
            Some((sender.to_owned(), None))
        }
        _ => None,
    }
}

pub(crate) async fn observe_turn(
    home: &Path,
    session: &str,
    agent: &str,
    generation: Option<&str>,
) {
    let (Some(route), Some(generation)) =
        (crate::channel_routes::scoped_route().flatten(), generation)
    else {
        return;
    };
    if route.agent() != agent || route.session_id() != session {
        return;
    }
    let Some((chat, thread)) = destination(&route) else {
        return;
    };
    let (channel, account, _, sender) = route.transport_subject();
    if matches!(channel, "googlechat" | "discord")
        && !crate::ccr_runtime::current_one_to_one_attestation()
            .is_some_and(|attestation| attestation.matches(channel, &chat, sender))
    {
        return;
    }
    let target = Target {
        channel: channel.into(),
        chat,
        thread,
        account_id: Some(account.into()),
        session: Some(session.into()),
        generation: Some(generation.into()),
        principal: Some(sender.into()),
        proof: None,
        private_turn: false,
    };
    let (home, generation) = (home.to_owned(), generation.to_owned());
    let Some(credential) = Credential::load(&home, agent, channel, account).await else {
        return;
    };
    let Some(hash) = credential.fingerprint().await else {
        return;
    };
    let previous = stored_presence(&home, route.scoped_takeover_person(), agent, session)
        .ok()
        .flatten();
    let already_verified = previous
        .is_some_and(|(old, old_hash)| old.account_id == target.account_id && old_hash == hash);
    if !already_verified && !credential.attest(channel, account).await {
        return;
    }
    if !tokio::task::spawn_blocking(move || {
        save_presence(&home, &route, &generation, target, &hash)
    })
    .await
    .is_ok_and(|result| result.is_ok())
    {
        tracing::warn!("Owner question routed presence unavailable");
    }
}

fn save_presence(
    home: &Path,
    route: &InboundRoute,
    generation: &str,
    mut target: Target,
    hash: &str,
) -> Result<(), String> {
    let owner = route.scoped_takeover_person();
    let agent = route.agent();
    let session = route.session_id();
    let store = Store::existing(home)?;
    let previous = stored_presence(home, owner, agent, &session)?;
    let recipient =
        duduclaw_core::recipient_policy::channel_recipient(&target.channel, &target.chat)
            .ok_or(REFUSED)?;
    let proof = previous.and_then(|(mut previous, old_hash)| {
        let id = previous.proof.take()?;
        if previous != target || old_hash != hash {
            return None;
        }
        let (proof, current) =
            origin::verify_scheduled_route(home, agent, &recipient, Some(&id)).ok()?;
        (proof.generation == generation && current.stamp() == route.stamp()).then_some(id)
    });
    target.proof = Some(match proof {
        Some(id) => id,
        None => origin::mint_owner_question_route(home, route, generation)?,
    });
    let json = serde_json::to_string(&target).map_err(|e| e.to_string())?;
    let mut conn = store.connection()?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    tx.execute("INSERT INTO owner_ask_routed_presence_v1(owner,agent,session,seen_at,target_json,credential_hash)
        VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(owner,agent,session) DO UPDATE
        SET seen_at=excluded.seen_at,target_json=excluded.target_json,credential_hash=excluded.credential_hash",
        params![owner, agent, session, Utc::now().timestamp(), json, hash],
    ).map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM owner_ask_routed_presence_v1 WHERE owner=?1 AND agent=?2 AND session NOT IN (
        SELECT session FROM owner_ask_routed_presence_v1 WHERE owner=?1 AND agent=?2
        ORDER BY seen_at DESC,session LIMIT 32)",
        params![owner, agent],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

fn stored_presence(
    home: &Path,
    owner: &str,
    agent: &str,
    session: &str,
) -> Result<Option<(Target, String)>, String> {
    let row: Option<(String, String)> = Store::existing(home)?
        .connection()?
        .query_row(
            "SELECT target_json,credential_hash FROM owner_ask_routed_presence_v1
        WHERE owner=?1 AND agent=?2 AND session=?3",
            params![owner, agent, session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    row.map(|(json, hash)| {
        Ok((
            serde_json::from_str(&json).map_err(|e| e.to_string())?,
            hash,
        ))
    })
    .transpose()
}

pub(super) fn recent_targets(
    home: &Path,
    ask: &Ask,
    now: DateTime<Utc>,
    window: u64,
) -> Result<Vec<Target>, String> {
    let owner = ask.owner_user_id.as_deref().ok_or(REFUSED)?;
    let now = now.timestamp();
    let since = now.saturating_sub(i64::try_from(window.saturating_mul(60)).unwrap_or(i64::MAX));
    let conn = Store::existing(home)?.connection()?;
    let mut statement = conn
        .prepare(
            "SELECT target_json FROM owner_ask_routed_presence_v1
        WHERE owner=?1 AND agent=?2 AND seen_at BETWEEN ?3 AND ?4 ORDER BY seen_at DESC,session",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(params![owner, ask.agent_id, since, now], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|e| e.to_string())?;
    rows.map(|row| {
        serde_json::from_str(&row.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    })
    .collect()
}

pub(super) fn verify(
    home: &Path,
    ask: &Ask,
    target: &Target,
) -> Result<(OriginProof, InboundRoute), String> {
    let owner = ask.owner_user_id.as_deref().ok_or(REFUSED)?;
    let (Some(session), Some(generation), Some(principal), Some(account), Some(proof)) = (
        target.session.as_deref(),
        target.generation.as_deref(),
        target.principal.as_deref(),
        target.account_id.as_deref(),
        target.proof.as_deref(),
    ) else {
        return Err(REFUSED.into());
    };
    let (recorded, _) = stored_presence(home, owner, &ask.agent_id, session)?.ok_or(REFUSED)?;
    if recorded != *target || ask.kind == "chat" {
        return Err(REFUSED.into());
    }
    let recipient =
        duduclaw_core::recipient_policy::channel_recipient(&target.channel, &target.chat)
            .ok_or(REFUSED)?;
    let (proof, route) =
        origin::verify_scheduled_route(home, &ask.agent_id, &recipient, Some(proof))
            .map_err(|_| REFUSED)?;
    if proof.user_id != owner
        || proof.session != session
        || proof.generation != generation
        || proof.channel_user_id != principal
        || proof.channel != target.channel
        || route.account() != account
        || destination(&route).as_ref() != Some(&(target.chat.clone(), target.thread.clone()))
    {
        return Err(REFUSED.into());
    }
    if target.channel == "googlechat" {
        let users = crate::decision_notify::open_user_db_read_only(home)?.ok_or(REFUSED)?;
        if !users.matches_googlechat_dm(owner, account, &target.chat, principal)? {
            return Err(REFUSED.into());
        }
    }
    // The generic takeover loader falls back to defaults on unreadable config.
    let config = std::fs::read_to_string(home.join("config.toml")).map_err(|_| REFUSED)?;
    let config = config.parse::<toml::Table>().map_err(|_| REFUSED)?;
    if let Some(section) = config.get("takeover") {
        let _: duduclaw_core::takeover_state::TakeoverConfig =
            section.clone().try_into().map_err(|_| REFUSED)?;
    }
    if !crate::session::routed_takeover::ordinary_delivery_allowed(home, &route) {
        return Err(REFUSED.into());
    }
    Ok((proof, route))
}

enum Credential {
    GoogleChat(Arc<crate::googlechat::GoogleChatCreds>),
    Bot {
        token: String,
        label: String,
        owner: Option<String>,
    },
}

impl Credential {
    async fn load(home: &Path, agent: &str, channel: &str, account: &str) -> Option<Self> {
        if channel == "googlechat" {
            return crate::googlechat::prepare_routed_owner_question(home, agent, account)
                .await
                .map(Self::GoogleChat);
        }
        let field = crate::otp_delivery::token_field(channel)?;
        let (owner, token) =
            match crate::config_crypto::resolve_agent_channel_token_owner_via_reports_to(
                home, agent, channel,
            )
            .await
            {
                Some((owner, token)) => (Some(owner), token.expose_owned()),
                None => (
                    None,
                    crate::config_crypto::read_encrypted_config_field(home, "channels", field)
                        .await?,
                ),
            };
        let label = crate::chat_link_intercept::account_label(channel, owner.as_deref());
        Some(Self::Bot {
            token,
            label,
            owner,
        })
    }

    async fn fingerprint(&self) -> Option<String> {
        match self {
            Self::GoogleChat(creds) => creds.owner_question_credential_fingerprint().await,
            Self::Bot { token, label, .. } if !token.is_empty() => {
                Some(crate::channel_ingress::digest(&[
                    "owner-question-bot",
                    label,
                    token,
                ]))
            }
            _ => None,
        }
    }

    async fn still_matches(&self, home: &Path, channel: &str, fingerprint: &str) -> bool {
        if self.fingerprint().await.as_deref() != Some(fingerprint) {
            return false;
        }
        let Self::Bot { owner, token, .. } = self else {
            return true;
        };
        let current = match owner {
            Some(owner) => {
                let config =
                    duduclaw_security::secret_manager::SecretManagerConfig::load_from_home(home)
                        .await;
                crate::config_crypto::read_agent_channel_token(home, owner, channel, &config)
                    .await
                    .map(|secret| secret.expose_owned())
            }
            None => match crate::otp_delivery::token_field(channel) {
                Some(field) => {
                    crate::config_crypto::read_encrypted_config_field(home, "channels", field).await
                }
                None => return false,
            },
        };
        current.as_deref() == Some(token.as_str())
    }

    async fn attest(&self, channel: &str, account: &str) -> bool {
        let Self::Bot { token, .. } = self else {
            return channel == "googlechat";
        };
        let http = reqwest::Client::new();
        match channel {
            "telegram" => crate::telegram::get_bot_account_id(
                &http,
                &crate::telegram::telegram_poll_api_base(token),
            )
            .await
            .is_some_and(|id| {
                account
                    .rsplit_once('|')
                    .is_some_and(|(_, actual)| actual == id)
            }),
            "discord" => {
                crate::discord::application_for_token(&http, token)
                    .await
                    .as_deref()
                    == Some(account)
            }
            "slack" => crate::slack::owner_question_token_matches(&http, token, account).await,
            "line" => {
                let response = http
                    .get(crate::line::line_api_url("/info"))
                    .bearer_auth(token)
                    .send()
                    .await;
                let Ok(response) = response.and_then(reqwest::Response::error_for_status) else {
                    return false;
                };
                response
                    .json::<serde_json::Value>()
                    .await
                    .is_ok_and(|info| info["userId"].as_str() == Some(account))
            }
            _ => false,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::GoogleChat(creds) => creds.owner_question_account_label(),
            Self::Bot { label, .. } => label.clone(),
        }
    }
}

pub(super) struct Transport {
    check: Arc<SendCheck>,
}

struct SendCheck {
    home: PathBuf,
    ask: Ask,
    target: Target,
    credential: Credential,
    fingerprint: String,
    takeover: duduclaw_llm::CcrDeliveryGuards,
}

impl SendCheck {
    async fn current(&self) -> bool {
        let target = &self.target;
        let (Some(owner), Some(session)) =
            (self.ask.owner_user_id.as_deref(), target.session.as_deref())
        else {
            return false;
        };
        let Ok(Some((recorded, hash))) =
            stored_presence(&self.home, owner, &self.ask.agent_id, session)
        else {
            return false;
        };
        if recorded != *target || hash != self.fingerprint {
            return false;
        }
        let window =
            super::config::Config::load(&self.home, &self.ask.agent_id).presence_window_mins;
        if !recent_targets(&self.home, &self.ask, Utc::now(), window)
            .is_ok_and(|targets| targets.contains(target))
        {
            return false;
        }
        self.credential
            .still_matches(&self.home, &target.channel, &self.fingerprint)
            .await
            && self.takeover.still_valid().await
            && super::surface::validate(&self.home, &self.ask, target).is_ok()
    }
}

#[async_trait::async_trait]
impl crate::channel_routes::LiveTransportCheck for SendCheck {
    async fn valid(&self) -> bool {
        let current = self.current().await;
        if !current {
            review(&self.home, &self.ask, &self.target);
        }
        current
    }
}

impl Transport {
    pub(super) async fn prepare(home: &Path, ask: &Ask, target: &Target) -> Result<Self, String> {
        let result = Self::prepare_inner(home, ask, target).await;
        if result.is_err() {
            review(home, ask, target);
        }
        result
    }

    async fn prepare_inner(home: &Path, ask: &Ask, target: &Target) -> Result<Self, String> {
        crate::product_policy::require_channel(home, &target.channel)?;
        let (proof, route) = verify(home, ask, target)?;
        let (_, fingerprint) =
            stored_presence(home, &proof.user_id, &proof.agent, &proof.session)?.ok_or(REFUSED)?;
        let takeover =
            crate::session::routed_takeover::ordinary_delivery_lease(home, route.clone()).await;
        let credential = Credential::load(home, &ask.agent_id, &target.channel, route.account())
            .await
            .ok_or(REFUSED)?;
        let check = Arc::new(SendCheck {
            home: home.to_owned(),
            ask: ask.clone(),
            target: target.clone(),
            credential,
            fingerprint,
            takeover,
        });
        if !check.current().await {
            return Err(REFUSED.into());
        }
        Ok(Self { check })
    }

    pub(super) fn label(&self) -> String {
        self.check.credential.label()
    }

    pub(super) async fn send(
        self,
        text: &str,
        markup: Option<serde_json::Value>,
    ) -> Result<Option<crate::decision_card::PushedMessage>, String> {
        let target = &self.check.target;
        let result = crate::channel_routes::check_transport(self.check.clone(), async {
            match &self.check.credential {
                Credential::GoogleChat(creds) => creds
                    .send_routed_owner_question(
                        &target.chat,
                        target.thread.as_deref(),
                        text,
                        markup,
                    )
                    .await
                    .map_err(|e| e.to_string())
                    .map(|id| {
                        id.map(|message_id| crate::decision_card::PushedMessage {
                            edit_chat_id: target.chat.clone(),
                            message_id,
                        })
                    }),
                Credential::Bot { token, .. } => {
                    crate::channel_sender::send_owner_question(
                        &reqwest::Client::new(),
                        &target.channel,
                        token,
                        &target.chat,
                        text,
                        markup,
                        target.thread.as_deref(),
                        target.channel == "discord",
                    )
                    .await
                }
            }
        })
        .await;
        if result.is_err() {
            review(&self.check.home, &self.check.ask, target);
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        channel_routes,
        owner_ask::{channel, route::Kind, test_support::Fixture},
        session::routed_takeover,
        test_channel_provider::TestChannelProvider,
    };

    pub(crate) async fn setup() -> (
        Fixture,
        TestChannelProvider,
        crate::channel_reply::ReplyContext,
        InboundRoute,
        Target,
    ) {
        let fixture = Fixture::new(Kind::Schedule).await;
        let provider = TestChannelProvider::start().await;
        std::fs::write(
            fixture.home.path().join("config.toml"),
            format!(
                "[takeover]\nenabled=true\n[channels]\ntelegram_bot_token={:?}\n",
                provider.token,
            ),
        )
        .unwrap();
        provider.enqueue_response(
            "/getMe",
            serde_json::json!({"ok": true, "result": {"id": 7, "first_name": "Bot"}}),
        );
        let ctx = fixture.context();
        ctx.registry.write().await.scan().await.unwrap();
        let (plan, digest) = channel_routes::fixture_plan(
            fixture.home.path(),
            "owner-question-route",
            &[(
                "telegram",
                "telegram|7",
                "telegram:123",
                "123",
                &fixture.user,
                "worker",
            )],
        );
        channel_routes::apply(fixture.home.path(), &plan, &digest).unwrap();
        let route = channel_routes::admit(&ctx, "telegram", "telegram|7", "telegram:123", "123")
            .await
            .unwrap();
        let row = route.open_turn_session(&ctx, "telegram:123").await.unwrap();
        channel_routes::scope(
            Some(route.clone()),
            observe_turn(
                fixture.home.path(),
                &row.id,
                "worker",
                Some(&row.created_at),
            ),
        )
        .await;
        let targets =
            super::super::surface::candidates(fixture.home.path(), &fixture.ask, Utc::now())
                .await
                .unwrap();
        assert_eq!(targets.len(), 1);
        let target = targets.into_iter().next().unwrap();
        assert_eq!(target.session.as_deref(), Some(row.id.as_str()));
        assert_eq!(target.generation.as_deref(), Some(row.created_at.as_str()));
        assert!(target.proof.is_some());
        (fixture, provider, ctx, route, target)
    }

    fn reviews(fixture: &Fixture) -> i64 {
        crate::session_origin::store::open_existing_sessions(
            fixture.home.path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row(
            "SELECT count(*) FROM routed_background_review_v1 WHERE kind='owner-question'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn current_proof_delivers_once_through_the_attested_account() {
        let (fixture, provider, _, _, target) = setup().await;
        provider.enqueue_response(
            "/sendMessage",
            serde_json::json!({"ok":true,"result":{"message_id":13}}),
        );
        let initial = provider.requests().len();
        let (left, right) = tokio::join!(
            channel::deliver(fixture.home.path(), &fixture.ask),
            channel::deliver(fixture.home.path(), &fixture.ask),
        );
        assert_eq!(left.or(right).unwrap(), target);
        assert_eq!(
            channel::deliver(fixture.home.path(), &fixture.ask)
                .await
                .unwrap(),
            target
        );
        let requests = provider.requests();
        assert_eq!(requests.len(), initial + 1);
        assert!(requests[initial].path.ends_with("/sendMessage"));
        assert_eq!(requests[initial].body["chat_id"], "123");
        assert!(
            requests[initial].body["text"]
                .as_str()
                .unwrap()
                .contains(&fixture.ask.question)
        );
    }

    #[tokio::test]
    async fn incomplete_or_mismatched_proofs_only_enter_review() {
        let (fixture, provider, _, _, target) = setup().await;
        let mut other_owner = fixture.ask.clone();
        other_owner.owner_user_id = Some(fixture.other.clone());
        let cases = [
            (
                &fixture.ask,
                Target {
                    proof: None,
                    ..target.clone()
                },
            ),
            (
                &fixture.ask,
                Target {
                    proof: Some("invalid".into()),
                    ..target.clone()
                },
            ),
            (
                &fixture.ask,
                Target {
                    chat: "456".into(),
                    ..target.clone()
                },
            ),
            (
                &fixture.ask,
                Target {
                    session: Some("telegram:123".into()),
                    ..target.clone()
                },
            ),
            (
                &fixture.ask,
                Target {
                    generation: Some("stale".into()),
                    ..target.clone()
                },
            ),
            (
                &fixture.ask,
                Target {
                    account_id: Some("telegram|8".into()),
                    ..target.clone()
                },
            ),
            (
                &fixture.ask,
                Target {
                    principal: Some("456".into()),
                    ..target.clone()
                },
            ),
            (&other_owner, target.clone()),
        ];
        let initial = provider.requests().len();
        // Candidate collection also finds a legacy schedule destination.
        let before = reviews(&fixture);
        for (ask, invalid) in cases {
            assert!(
                channel::send(fixture.home.path(), ask, &invalid, "never send", true)
                    .await
                    .is_err()
            );
        }
        assert_eq!(provider.requests().len(), initial);
        assert!(reviews(&fixture) > before);
        assert!(
            fixture
                .store
                .get(&fixture.ask.id)
                .unwrap()
                .unwrap()
                .delivered_surface
                .is_none()
        );
    }

    #[tokio::test]
    async fn takeover_or_revocation_at_handoff_only_enters_review() {
        for takeover in [false, true] {
            let (fixture, provider, ctx, route, target) = setup().await;
            let transport = Transport::prepare(fixture.home.path(), &fixture.ask, &target)
                .await
                .unwrap();
            let before = provider.requests().len();
            if takeover {
                routed_takeover::with_event(
                    Some("owner-question-test-event".into()),
                    routed_takeover::intercept(&ctx, &route, "Human takeover"),
                )
                .await
                .unwrap()
                .unwrap();
                assert!(!routed_takeover::allows_ordinary(fixture.home.path(), &route).await);
            } else {
                fixture
                    .users
                    .unbind_channel_identity("telegram", "123")
                    .unwrap();
            }
            assert!(transport.send("never send", None).await.is_err());
            assert_eq!(provider.requests().len(), before);
            assert!(reviews(&fixture) > 0);
        }
    }

    #[tokio::test]
    async fn credential_or_config_drift_never_reselects_a_transport_account() {
        for missing in [false, true] {
            let (fixture, current, _, _, target) = setup().await;
            let prepared = Transport::prepare(fixture.home.path(), &fixture.ask, &target)
                .await
                .unwrap();
            let replacement = TestChannelProvider::start().await;
            let config = fixture.home.path().join("config.toml");
            if missing {
                std::fs::remove_file(config).unwrap();
            } else {
                std::fs::write(
                    config,
                    format!(
                        "[takeover]\nenabled=true\n[channels]\ntelegram_bot_token={:?}\n",
                        replacement.token
                    ),
                )
                .unwrap();
            }
            let before = current.requests().len();
            assert!(prepared.send("never send", None).await.is_err());
            assert_eq!(current.requests().len(), before);
            assert!(replacement.requests().is_empty());
            assert_eq!(reviews(&fixture), 1);
        }
    }
}
