//! Delivery of an approved same-turn Google Chat message. The approval claim
//! and the gateway receipt journal stay outside conversation history.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use rusqlite::params;
use serde_json::json;

use super::{Message, Request};
use crate::{
    approval::{
        ApprovalBroker, ApprovalRecord,
        action_grant::{ActionGrant, consume_routed_message},
    },
    channel_reply::ReplyContext,
    channel_routes::{InboundRoute, LiveTransportCheck},
    egress_client::SinkLease,
    googlechat::RoutedTakeoverNotice,
};

// Reuse the host-local Google authority namespace kept outside archive,
// migration and restore. SQLite is opened with the gateway's secure opener.
pub(crate) const RECEIPT_DIRECTORY: &str = ".google-authority";
pub(crate) const RECEIPT_DB: &str = "googlechat-ledger-receipts.db";

pub(super) enum Outcome {
    Review,
    Confirmed,
    Uncertain,
}

struct Dispatch {
    ctx: Arc<ReplyContext>,
    route: InboundRoute,
    generation: String,
    turn: String,
    space: String,
    target: Arc<RoutedTakeoverNotice>,
    app: Arc<crate::googlechat::GoogleChatCreds>,
    credential: String,
    approval: ApprovalRecord,
    grant: ActionGrant,
    lease: SinkLease,
    claimed: AtomicBool,
    handoff: AtomicBool,
}

impl Dispatch {
    async fn current(&self) -> bool {
        let home = &self.ctx.home_dir;
        let (_, account, _, sender) = self.route.transport_subject();
        let owner = self.route.scoped_takeover_person();
        let same_turn = crate::turn_context::googlechat_ledger_turn(
            self.route.agent(),
            &self.turn,
            &self.space,
        )
        .is_some_and(|(route, generation, app)| {
            route.owner_digest() == self.route.owner_digest()
                && route.stamp() == self.route.stamp()
                && generation == self.generation
                && Arc::ptr_eq(&app, &self.app)
        });
        // The default config reader is permissive on read errors.
        let config = std::fs::read_to_string(home.join("config.toml"))
            .ok()
            .and_then(|raw| raw.parse::<toml::Table>().ok());
        let takeover_readable = config.is_some_and(|config| {
            config.get("takeover").is_none_or(|section| {
                section
                    .clone()
                    .try_into::<duduclaw_core::takeover_state::TakeoverConfig>()
                    .is_ok()
            })
        });
        let same_requester = matches!(
            crate::knowledge::turn_requesters::lookup(self.route.agent(), &self.turn),
            Some(duduclaw_knowledge::requester::RequesterIdentity::ChannelUser {
                channel, sender: live_sender, user_id: Some(user), attested_private: true, ..
            }) if channel == "googlechat" && live_sender == sender && user == owner
        );
        same_turn
            && same_requester
            && takeover_readable
            && self
                .approval
                .expires_at()
                .is_some_and(|expiry| chrono::Utc::now() < expiry)
            && self.target.ledger_credential().await.as_deref() == Some(self.credential.as_str())
            && crate::product_policy::require_channel(home, "googlechat").is_ok()
            && crate::decision_notify::open_user_db_read_only(home)
                .ok()
                .flatten()
                .is_some_and(|users| {
                    users
                        .matches_googlechat_dm(owner, account, &self.space, sender)
                        .unwrap_or(false)
                })
            && super::message_access(
                home,
                self.route.agent(),
                Some(&self.turn),
                "googlechat",
                &self.space,
            )
            .await
            .is_ok_and(|decision| {
                decision != duduclaw_core::recipient_policy::Decision::Ask
                    || self
                        .approval
                        .payload
                        .pointer("/egress_guard/recipient_guard")
                        .is_some_and(|value| !value.is_null())
            })
            && self
                .route
                .session_current(&self.ctx, &self.route.session_id(), &self.generation)
                .await
            && self.target.still_valid().await
    }

    fn require_original_turn(&self, tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
        let original_turn = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM approvals a
             JOIN approval_authorized_turn_origins o ON o.approval_id=a.id
             WHERE a.id=?1 AND a.origin_session_id=?2 AND a.origin_turn_id=?3
                AND o.session_id=?2 AND o.turn_id=?3
                AND NOT EXISTS (SELECT 1 FROM cancelled_approval_turns c
                  WHERE c.session_id=?2 AND c.turn_id=?3))",
            params![
                self.approval.id.as_str(),
                self.route.session_id(),
                self.turn
            ],
            |row| row.get::<_, bool>(0),
        )?;
        if !original_turn {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }

    fn journal_claim(&self) -> Result<(), String> {
        let db =
            crate::fs_safe::sqlite::open(&self.ctx.home_dir.join(RECEIPT_DIRECTORY), RECEIPT_DB)?;
        db.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| error.to_string())?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS googlechat_ledger_receipts_v1 (
                request_id TEXT PRIMARY KEY NOT NULL,
                session_id TEXT NOT NULL,
                route_owner TEXT NOT NULL,
                route_stamp TEXT NOT NULL,
                generation TEXT NOT NULL,
                provider_receipt TEXT
            )",
        )
        .map_err(|error| error.to_string())?;
        db.execute(
            "INSERT INTO googlechat_ledger_receipts_v1
             (request_id,session_id,route_owner,route_stamp,generation) VALUES (?1,?2,?3,?4,?5)",
            params![
                self.approval.id.as_str(),
                self.route.session_id(),
                self.route.owner_digest(),
                self.route.stamp(),
                self.generation
            ],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn preserve_confirmation(&self, receipt: &str) -> bool {
        let directory = self.ctx.home_dir.join(RECEIPT_DIRECTORY);
        let db_directory = crate::fs_safe::sqlite::database_path(&directory, RECEIPT_DB);
        let Some(directory) = db_directory.parent() else {
            return false;
        };
        let Ok(db) = crate::fs_safe::sqlite::open_existing(
            directory,
            RECEIPT_DB,
            crate::fs_safe::sqlite::Access::ReadWrite,
        ) else {
            return false;
        };
        // After acceptance this is bookkeeping for an already-performed
        // effect. It cannot publish history or grant another provider attempt.
        if db.busy_timeout(std::time::Duration::from_secs(2)).is_err() {
            return false;
        }
        db.execute(
            "UPDATE googlechat_ledger_receipts_v1 SET provider_receipt=?2
             WHERE request_id=?1 AND provider_receipt IS NULL AND session_id=?3
               AND route_owner=?4 AND route_stamp=?5 AND generation=?6",
            params![
                self.approval.id.as_str(),
                receipt,
                self.route.session_id(),
                self.route.owner_digest(),
                self.route.stamp(),
                self.generation
            ],
        )
        .is_ok_and(|rows| rows == 1)
    }
}

#[async_trait::async_trait]
impl LiveTransportCheck for Dispatch {
    async fn valid(&self) -> bool {
        if self.claimed.load(Ordering::Acquire) || !self.current().await {
            return false;
        }
        let Ok(broker) = ApprovalBroker::open(&self.ctx.home_dir) else {
            return false;
        };
        if Box::pin(consume_routed_message(
            &broker,
            &self.approval,
            &self.grant,
            |tx| self.require_original_turn(tx),
        ))
        .await
        .is_err()
        {
            return false;
        }
        self.claimed.store(true, Ordering::Release);
        // The approval is durably single-use. Refusal after the claim never
        // authorizes a retry, including when the process is cancelled.
        if self.journal_claim().is_err() || !self.current().await {
            return false;
        }
        self.handoff.store(true, Ordering::Release);
        self.lease.dispatched();
        crate::egress_client::builtin_dispatch_started();
        true
    }
}

pub(super) async fn send(
    ctx: &Arc<ReplyContext>,
    agent: &str,
    request: &Request,
    message: &Message,
    approval: &ApprovalRecord,
    lease: SinkLease,
) -> Outcome {
    let Some(turn) = request.turn_id.as_deref() else {
        return Outcome::Review;
    };
    let Some((route, generation, app)) =
        crate::turn_context::googlechat_ledger_turn(agent, turn, &message.chat_id)
    else {
        return Outcome::Review;
    };
    let expected_owner = duduclaw_core::HumanPrincipal::user(route.scoped_takeover_person())
        .map(|owner| owner.to_string());
    if expected_owner.is_none() || approval.on_behalf_of != expected_owner {
        return Outcome::Review;
    }
    let Some(target) =
        crate::googlechat::prepare_ledger_message(ctx, &route, &generation, app.clone()).await
    else {
        return Outcome::Review;
    };
    let Some(credential) = target.ledger_credential().await else {
        return Outcome::Review;
    };
    let dispatch = Arc::new(Dispatch {
        ctx: ctx.clone(),
        route,
        generation,
        turn: turn.into(),
        space: message.chat_id.clone(),
        target,
        app,
        credential,
        approval: approval.clone(),
        grant: ActionGrant::build(
            agent,
            "send_message",
            &json!({"arguments":request.arguments}),
        ),
        lease,
        claimed: AtomicBool::new(false),
        handoff: AtomicBool::new(false),
    });
    if !dispatch.current().await {
        return Outcome::Review;
    }
    let key = crate::channel_ingress::digest(&["googlechat-ledger", approval.id.as_str()]);
    let message_id = format!("client-{}", duduclaw_core::truncate_chars(&key, 48));
    let receipt = dispatch
        .target
        .send_ledger_message(&message.text, &message_id, dispatch.clone())
        .await;
    if let Some(receipt) = receipt {
        #[cfg(test)]
        if let Ok(barrier) = AFTER_CONFIRM.try_with(Clone::clone) {
            barrier.0.notify_one();
            barrier.1.notified().await;
        }
        if dispatch.preserve_confirmation(&receipt) {
            // Same-turn MCP delivery has no separate synthetic notice; the
            // normal reply pipeline remains the sole history writer.
            dispatch.lease.terminal_response();
            return Outcome::Confirmed;
        }
        tracing::warn!("Confirmed Google Chat ledger receipt could not be retained");
    }
    if dispatch.handoff.load(Ordering::Acquire) {
        Outcome::Uncertain
    } else {
        Outcome::Review
    }
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static AFTER_CONFIRM: Arc<(tokio::sync::Notify, tokio::sync::Notify)>;
}
