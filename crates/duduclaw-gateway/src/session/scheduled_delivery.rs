//! Durable delivery claims for routed, occurrence-based external work.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::channel_reply::ReplyContext;
use crate::channel_routes::{self, InboundRoute, LiveTransportCheck};
use crate::recipient_guard::origin::{OriginProof, verify_scheduled_route};

pub(super) const SCHEMA: &str = include_str!("../../../duduclaw-import/src/session-routed-delivery-v189.sql");

const LIMIT: i64 = 50_000;
const CLAIM_UPDATE: &str = r#"
UPDATE scheduled_delivery_v1 SET state='attempting', ticket=?5, attempts=attempts+1, updated_at=?6
WHERE kind=?1 AND occurrence=?2 AND proof=?3 AND payload_hash=?4
AND state='ready' AND attempts<5
"#;
const FINALIZE: &str = r#"
UPDATE scheduled_delivery_v1
SET state=CASE WHEN ?4='ready' AND attempts=5 THEN 'review' ELSE ?4 END, ticket=NULL, updated_at=?5
WHERE kind=?1 AND occurrence=?2 AND ticket=?3 AND state='attempting'
"#;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Sent,
    RetryBeforeSend,
    ReceiptPending,
    Review,
}

#[derive(Debug, PartialEq, Eq)]
enum Claim {
    New(String),
    Sent,
    InFlight,
    Review,
}

fn claim(
    conn: &mut rusqlite::Connection,
    occurrence: &str,
    proof: &str,
    payload_hash: &str,
) -> rusqlite::Result<Claim> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let kind = "reminder";
    let current: Option<(String, String, String)> = tx.query_row(
        "SELECT proof,payload_hash,state FROM scheduled_delivery_v1 WHERE kind=?1 AND occurrence=?2",
        params![kind, occurrence],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    let now = chrono::Utc::now().timestamp();
    let ticket = uuid::Uuid::new_v4().to_string();
    if let Some((old_proof, old_hash, state)) = current {
        if old_proof != proof || old_hash != payload_hash {
            return Ok(Claim::Review);
        }
        if state == "sent" {
            return Ok(Claim::Sent);
        }
        if state == "attempting" {
            return Ok(Claim::InFlight);
        }
        if tx.execute(
            CLAIM_UPDATE,
            params![kind, occurrence, proof, payload_hash, ticket, now],
        )? != 1
        {
            return Ok(Claim::Review);
        }
    } else {
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM scheduled_delivery_v1", [], |row| {
            row.get(0)
        })?;
        if count >= LIMIT {
            return Ok(Claim::Review);
        }
        if tx.execute(
            "INSERT INTO scheduled_delivery_v1(kind,occurrence,proof,payload_hash,state,attempts,ticket,updated_at)
             VALUES (?1,?2,?3,?4,'attempting',1,?5,?6) ON CONFLICT(proof) DO NOTHING",
            params![kind, occurrence, proof, payload_hash, ticket, now],
        )? != 1 {
            return Ok(Claim::Review);
        }
    }
    tx.commit()?;
    Ok(Claim::New(ticket))
}

struct BeforeSend {
    ctx: Arc<ReplyContext>,
    origin: OriginProof,
    occurrence: String,
    ticket: String,
    payload_hash: String,
    refused: AtomicBool,
}

#[async_trait::async_trait]
impl LiveTransportCheck for BeforeSend {
    async fn valid(&self) -> bool {
        let (home, origin, occurrence, ticket) = (
            self.ctx.home_dir.clone(),
            self.origin.clone(),
            self.occurrence.clone(),
            self.ticket.clone(),
        );
        let payload_hash = self.payload_hash.clone();
        let valid = tokio::task::spawn_blocking(move || {
            if !crate::reminder_scheduler::pending_scheduled_delivery(
                &home,
                &occurrence,
                &payload_hash,
            ) || crate::product_policy::require_channel(&home, "googlechat").is_err()
                || verify_scheduled_route(&home, &origin.agent, &origin.recipient, Some(&origin.id))
                    .is_err()
                || crate::recipient_guard::admit_owner_question(
                    &home,
                    &origin.agent,
                    &origin.recipient,
                    Some(&origin.recipient),
                )
                .is_err()
            {
                return false;
            }
            crate::session_origin::store::open_existing_sessions(
                &home,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT 1 FROM scheduled_delivery_v1 WHERE kind='reminder' AND occurrence=?1
                     AND proof=?2 AND ticket=?3 AND state='attempting'",
                    params![occurrence, origin.id, ticket],
                    |_| Ok(()),
                )
                .ok()
            })
            .is_some()
        })
        .await
        .unwrap_or(false);
        if !valid {
            self.refused.store(true, Ordering::Release);
        }
        valid
    }
}

pub(crate) async fn send_googlechat_reminder(
    ctx: &Arc<ReplyContext>,
    origin: OriginProof,
    route: &InboundRoute,
    id: &str,
    payload_hash: &str,
    text: &str,
    mode: crate::reminder_scheduler::ReminderMode,
) -> Result<Delivery, String> {
    if !crate::session::routed_takeover::allows_ordinary(&ctx.home_dir, route).await {
        return Ok(Delivery::RetryBeforeSend);
    }
    let Some(target) =
        crate::googlechat::prepare_scheduled_route_delivery(ctx, route, &origin.generation).await
    else {
        return Ok(Delivery::Review);
    };
    let target = match mode {
        crate::reminder_scheduler::ReminderMode::AgentCallback => target.for_autonomous_callback(),
        crate::reminder_scheduler::ReminderMode::Direct => target,
    };
    let outcome = {
        let mut conn = ctx.session_manager.acquire().await;
        channel_routes::commit_local(&ctx.home_dir, route, || {
            let same = crate::session_origin::store::inbound_identity(&conn, &origin.session)
                .map_err(|error| error.to_string())?
                .is_some_and(|(agent, generation, owner)| {
                    agent == origin.agent
                        && generation == origin.generation
                        && owner.as_deref() == Some(route.owner_digest().as_str())
                });
            if !same {
                return Ok(Claim::Review);
            }
            claim(&mut conn, id, &origin.id, payload_hash).map_err(|error| error.to_string())
        })?
    };
    let ticket = match outcome {
        Claim::New(ticket) => ticket,
        Claim::Sent => return Ok(Delivery::Sent),
        Claim::InFlight => return Ok(Delivery::ReceiptPending),
        Claim::Review => return Ok(Delivery::Review),
    };
    let check = Arc::new(BeforeSend {
        ctx: ctx.clone(),
        origin,
        occurrence: id.into(),
        ticket: ticket.clone(),
        payload_hash: payload_hash.into(),
        refused: AtomicBool::new(false),
    });
    let result = channel_routes::check_transport(check.clone(), target.send(text)).await;
    let state = if result.is_ok() {
        "sent"
    } else if target.refused_before_send() || check.refused.load(Ordering::Acquire) {
        "ready"
    } else {
        "uncertain"
    };
    let state = finish(&ctx.home_dir, id, &ticket, state).await?;
    Ok(match state.as_str() {
        "sent" => Delivery::Sent,
        "ready" => Delivery::RetryBeforeSend,
        _ => Delivery::Review,
    })
}

/// Receipt state projected onto a row the caller has already authorized.
pub(crate) fn review_state(
    conn: &rusqlite::Connection,
    id: &str,
    proof: &str,
    hash: &str,
) -> rusqlite::Result<Option<&'static str>> {
    let row = conn.query_row(
        "SELECT proof,payload_hash,state FROM scheduled_delivery_v1 WHERE kind='reminder' AND occurrence=?1",
        [id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
    ).optional()?;
    Ok(match row {
        Some((stored, payload, _)) if stored != proof || payload != hash => {
            Some("scheduled_route_receipt_mismatch")
        }
        Some((_, _, state)) if state == "attempting" => Some("scheduled_route_receipt_unresolved"),
        Some((_, _, state)) if state == "uncertain" || state == "review" => {
            Some("scheduled_route_outcome_requires_review")
        }
        _ => None,
    })
}

async fn finish(
    home: &Path,
    occurrence: &str,
    ticket: &str,
    verdict: &str,
) -> Result<String, String> {
    let (home, occurrence, ticket, verdict) = (
        home.to_owned(),
        occurrence.to_owned(),
        ticket.to_owned(),
        verdict.to_owned(),
    );
    tokio::task::spawn_blocking(move || {
        let mut conn = crate::session_origin::store::open_existing_sessions(
            &home,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| error.to_string())?;
        if tx
            .execute(
                FINALIZE,
                params![
                    "reminder",
                    occurrence,
                    ticket,
                    verdict,
                    chrono::Utc::now().timestamp()
                ],
            )
            .map_err(|error| error.to_string())?
            != 1
        {
            return Err("scheduled delivery receipt changed".into());
        }
        let state = tx
            .query_row(
                "SELECT state FROM scheduled_delivery_v1 WHERE kind='reminder' AND occurrence=?1",
                [occurrence],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        tx.commit().map_err(|error| error.to_string())?;
        Ok(state)
    })
    .await
    .map_err(|_| "scheduled delivery receipt unavailable".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scoped_reminder_claim_survives_reopen_without_an_ambiguous_resend() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("sessions.db");
        {
            let mut db = rusqlite::Connection::open(&path).unwrap();
            db.execute_batch(SCHEMA).unwrap();
            assert!(matches!(
                claim(&mut db, "a", "proof-a", "hash-a").unwrap(),
                Claim::New(_)
            ));
        }
        let mut db = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            claim(&mut db, "a", "proof-a", "hash-a").unwrap(),
            Claim::InFlight
        );
        assert_eq!(
            claim(&mut db, "b", "proof-a", "hash-a").unwrap(),
            Claim::Review
        );
        assert_eq!(
            claim(&mut db, "a", "proof-b", "hash-a").unwrap(),
            Claim::Review
        );
        assert!(matches!(
            claim(&mut db, "b", "proof-b", "hash-b").unwrap(),
            Claim::New(_)
        ));
        let ticket: String = db
            .query_row(
                "SELECT ticket FROM scheduled_delivery_v1 WHERE occurrence='b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(finish(home.path(), "b", "wrong", "sent").await.is_err());
        assert_eq!(
            finish(home.path(), "b", &ticket, "ready").await.unwrap(),
            "ready"
        );
        let Claim::New(retry) = claim(&mut db, "b", "proof-b", "hash-b").unwrap() else {
            panic!("no retry")
        };
        assert_ne!(ticket, retry);
        assert_eq!(
            finish(home.path(), "b", &retry, "sent").await.unwrap(),
            "sent"
        );
        assert_eq!(
            claim(&mut db, "b", "proof-b", "hash-b").unwrap(),
            Claim::Sent
        );
        assert_eq!(
            claim(&mut db, "b", "proof-b", "changed").unwrap(),
            Claim::Review
        );
    }
}
