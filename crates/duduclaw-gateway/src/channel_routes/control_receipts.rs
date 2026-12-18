//! Receiver-independent receipts for verified webhook callbacks.

use std::{future::Future, path::Path};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{fingerprint, valid_identifier};

const MAX_OPEN_RECEIPTS: i64 = 4096;
mod capacity;
pub(super) use capacity::{extend as extend_capacity, preview as preview_capacity};

const DATABASE: &str = "channel-control-receipts.db";
static CAPACITY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);

#[derive(PartialEq, Eq)]
pub(crate) enum CallbackAuthority {
    Current,
    Stale,
    Unavailable,
}

impl CallbackAuthority {
    pub(crate) fn compare(actual: Option<String>, expected: &str) -> Self {
        match actual.as_deref() {
            Some(value) if value == expected => Self::Current,
            Some(_) => Self::Stale,
            None => Self::Unavailable,
        }
    }
}

pub(crate) enum ControlOutcome {
    Finished,
    NotApplied,
    NotificationUnconfirmed,
    RetryableBeforeEffect,
}

impl ControlOutcome {
    fn disposition(&self) -> Option<&'static str> {
        match self {
            Self::NotApplied => Some("not_applied"),
            _ => None,
        }
    }

    fn state(&self) -> &'static str {
        match self {
            Self::Finished | Self::NotApplied => "finished",
            Self::NotificationUnconfirmed => "notification_unconfirmed",
            Self::RetryableBeforeEffect => "retryable",
        }
    }
}

fn open(home: &Path) -> Result<Connection, ()> {
    let conn = duduclaw_core::private_sqlite::open(
        home,
        DATABASE,
        duduclaw_core::private_sqlite::Access::Create,
    )
    .map_err(|_| ())?
    .ok_or(())?;
    conn.busy_timeout(std::time::Duration::from_millis(200))
        .map_err(|_| ())?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS control_receipt (
            event TEXT PRIMARY KEY, conversation TEXT NOT NULL, channel TEXT NOT NULL,
            state TEXT NOT NULL CHECK(state IN
                ('executing', 'finished', 'notification_unconfirmed', 'retryable', 'reconciled')),
            executor TEXT NOT NULL, actor TEXT NOT NULL, updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS control_receipt_lane ON control_receipt(conversation, state);",
    )
    .map_err(|_| ())?;
    for (name, sql) in [
        (
            "kind",
            "ALTER TABLE control_receipt ADD COLUMN kind TEXT NOT NULL DEFAULT 'unknown'",
        ),
        (
            "disposition",
            "ALTER TABLE control_receipt ADD COLUMN disposition TEXT",
        ),
        (
            "ack_ready",
            "ALTER TABLE control_receipt ADD COLUMN ack_ready INTEGER NOT NULL DEFAULT 0 CHECK(ack_ready IN (0,1))",
        ),
    ] {
        let exists =
            || {
                conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('control_receipt') WHERE name=?1)",
            [name], |row| row.get::<_, bool>(0),
        ).map_err(|_| ())
            };
        if !exists()? && conn.execute_batch(sql).is_err() && !exists()? {
            return Err(());
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS control_receipt_state ON control_receipt(state)",
    )
    .map_err(|_| ())?;
    Ok(conn)
}

enum Claim {
    Duplicate,
    InFlight,
    Execute,
}

fn claim(
    home: &Path,
    event: &str,
    conversation: &str,
    channel: &str,
    executor: &str,
    actor: &str,
    kind: &str,
    limits: capacity::Limits,
) -> Result<Claim, ()> {
    let mut conn = open(home)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| ())?;
    let previous: Option<(String, String, String, bool)> = tx
        .query_row(
            "SELECT state, actor, kind, ack_ready FROM control_receipt WHERE event=?1",
            [event],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|_| ())?;
    if let Some((state, prior_actor, prior_kind, ack_ready)) = previous {
        if prior_actor != actor || (prior_kind != "unknown" && prior_kind != kind) {
            return Err(());
        }
        if state != "retryable" {
            return Ok(
                if state == "executing" && (kind == "message" || !ack_ready) {
                    Claim::InFlight
                } else {
                    Claim::Duplicate
                },
            );
        }
    } else {
        let limit = capacity::limit(&tx, limits).map_err(|_| ())?;
        let usage = capacity::usage(&tx).map_err(|_| ())?;
        if usage.receipts >= limit || usage.unresolved >= MAX_OPEN_RECEIPTS {
            capacity::report_pressure(usage, limit, limits);
            return Err(());
        }
        let pending: i64 = tx.query_row(
            "SELECT count(*) FROM control_receipt WHERE conversation=?1 AND (kind='message')=(?2='message') AND state IN ('retryable','executing')",
            params![conversation, kind], |row| row.get(0),
        ).map_err(|_| ())?;
        if pending >= 32 {
            return Err(());
        }
        tx.execute(
            "INSERT INTO control_receipt(event,conversation,channel,state,executor,actor,updated_at,kind)
             VALUES (?1,?2,?3,'retryable',?4,?5,unixepoch(),?6)",
            params![event, conversation, channel, executor, actor, kind],
        ).map_err(|_| ())?;
    }
    let blocked: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM control_receipt WHERE conversation=?1
         AND (kind='message')=(?3='message')
         AND (state='executing' OR (state='retryable' AND rowid <
               (SELECT rowid FROM control_receipt WHERE event=?2))))",
            params![conversation, event, kind],
            |row| row.get(0),
        )
        .map_err(|_| ())?;
    if blocked {
        // Keep the order of events that reached the durable lane. The provider
        // still owns the payload and must retry this unacknowledged event.
        tx.commit().map_err(|_| ())?;
        return Err(());
    }
    tx.execute(
        "UPDATE control_receipt SET state='executing', executor=?2, kind=?3, ack_ready=0, updated_at=unixepoch()
         WHERE event=?1 AND state='retryable'",
        params![event, executor, kind],
    )
    .map_err(|_| ())?;
    tx.commit().map_err(|_| ())?;
    Ok(Claim::Execute)
}

fn mark_accepted(home: &Path, event: &str, executor: &str) -> Result<(), ()> {
    let conn = open(home)?;
    let changed = conn.execute(
        "UPDATE control_receipt SET ack_ready=1 WHERE event=?1 AND executor=?2 AND state='executing' AND ack_ready=0",
        params![event, executor],
    ).map_err(|_| ())?;
    if changed == 1 { Ok(()) } else { Err(()) }
}

fn finish(home: &Path, event: &str, executor: &str, outcome: ControlOutcome) -> Result<(), ()> {
    let conn = open(home)?;
    let affected = conn
        .execute(
            "UPDATE control_receipt SET state=?1, disposition=?4, updated_at=unixepoch()
         WHERE event=?2 AND executor=?3 AND state='executing'",
            params![outcome.state(), event, executor, outcome.disposition()],
        )
        .map_err(|_| ())?;
    if affected == 1 { Ok(()) } else { Err(()) }
}

pub(crate) fn pending_receipts(
    home: &Path,
    event: Option<&str>,
) -> Result<serde_json::Value, String> {
    let conn = duduclaw_core::private_sqlite::open(
        home,
        DATABASE,
        duduclaw_core::private_sqlite::Access::ReadOnly,
    )
    .map_err(|_| "cannot read control receipts")?;
    let Some(conn) = conn else {
        return Ok(serde_json::json!([]));
    };
    let modern: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('control_receipt') WHERE name='disposition')",
        [], |row| row.get(0),
    ).map_err(|_| "cannot read control receipts")?;
    let projection = if modern {
        "kind, disposition"
    } else {
        "'unknown', NULL"
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT event, channel, state, executor, updated_at, conversation, {projection} FROM control_receipt
        WHERE (?1 IS NULL AND state IN ('executing','retryable','notification_unconfirmed'))
           OR event=?1 ORDER BY rowid LIMIT 500",
    )).map_err(|_| "cannot read control receipts")?;
    let rows = stmt
        .query_map([event], |row| {
            let event: String = row.get(0)?;
            let channel: String = row.get(1)?;
            let state: String = row.get(2)?;
            let executor: String = row.get(3)?;
            let updated_at: i64 = row.get(4)?;
            let conversation: String = row.get(5)?;
            let kind: String = row.get(6)?;
            let disposition: Option<String> = row.get(7)?;
            Ok((
                event,
                channel,
                state,
                executor,
                updated_at,
                conversation,
                kind,
                disposition,
            ))
        })
        .map_err(|_| "cannot read control receipts")?;
    let mut pending = Vec::new();
    for row in rows {
        let (event, channel, state, executor, updated_at, conversation, kind, disposition) =
            row.map_err(|_| "cannot read control receipts")?;
        let confirm = fingerprint(&(&event, &state, &executor, updated_at))?;
        pending.push(serde_json::json!({"event":event,"channel":channel,"state":state,"updated_at":updated_at,"confirm":confirm,"conversation":conversation,"kind":kind,"disposition":disposition}));
    }
    Ok(serde_json::Value::Array(pending))
}

pub(crate) fn agree_reconciled(
    home: &Path,
    event: &str,
    confirm: &str,
    disposition: &str,
) -> Result<serde_json::Value, String> {
    if !super::valid_digest(event)
        || !super::valid_digest(confirm)
        || !matches!(disposition, "applied" | "abandoned_not_applied")
    {
        return Err("invalid control receipt identifier".into());
    }
    // No live gateway may hold or acquire the singleton lock while this
    // process reconciles a potentially in-flight action.
    if duduclaw_core::gateway_instance::held(home) {
        return Err("stop the gateway before reconciling controls".into());
    }
    duduclaw_core::gateway_instance::acquire_for_restore(home)?;
    let mut conn = open(home).map_err(|_| "cannot open control receipts")?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "cannot lock control receipts")?;
    let (state, executor, updated_at): (String, String, i64) = tx
        .query_row(
            "SELECT state, executor, updated_at FROM control_receipt WHERE event=?1",
            [event],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| "control receipt missing")?;
    if !matches!(
        state.as_str(),
        "executing" | "retryable" | "notification_unconfirmed"
    ) || fingerprint(&(event, &state, &executor, updated_at))? != confirm
    {
        return Err("control receipt changed; review it again".into());
    }
    tx.execute(
        "UPDATE control_receipt SET state='reconciled', disposition=?2, updated_at=unixepoch() WHERE event=?1",
        params![event, disposition],
    )
    .map_err(|_| "cannot reconcile control receipt")?;
    tx.commit().map_err(|_| "cannot commit control receipt")?;
    Ok(serde_json::json!({"event":event,"state":"reconciled","disposition":disposition}))
}

/// Persist the execution claim before ACK. A failure to acquire the lane
/// returns a retryable response. A vanished executor leaves a durable
/// ambiguous receipt: redelivery never repeats a potentially applied action.
pub(crate) async fn run_verified_callback(
    home: &Path,
    channel: &str,
    account: &str,
    conversation: &str,
    sender: &str,
    event: &str,
    kind: &'static str,
    preflight: impl Future<Output = CallbackAuthority> + Send + 'static,
    job: impl Future<Output = ControlOutcome> + Send + 'static,
) -> Result<(), ()> {
    if ![channel, account, conversation, sender, event]
        .into_iter()
        .all(valid_identifier)
    {
        return Err(());
    }
    let provider_event = event.to_owned();
    let event = fingerprint(&(channel, account, conversation, event)).map_err(|_| ())?;
    let actor = fingerprint(&(channel, account, sender)).map_err(|_| ())?;
    let conversation = fingerprint(&(channel, account, conversation)).map_err(|_| ())?;
    let home = home.to_owned();
    let channel = channel.to_owned();
    let executor = uuid::Uuid::new_v4().to_string();
    let (ack, response) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let Ok(permit) = CAPACITY.try_acquire() else {
            return;
        };
        let key = event.clone();
        let marker = executor.clone();
        let route_home = home.clone();
        match tokio::task::spawn_blocking(move || {
            claim(
                &route_home,
                &key,
                &conversation,
                &channel,
                &marker,
                &actor,
                kind,
                capacity::LIMITS,
            )
        })
        .await
        {
            Ok(Ok(Claim::Duplicate)) => {
                let _ = ack.send(Ok(()));
            }
            Ok(Ok(Claim::Execute)) => {
                let authority = preflight.await;
                if authority != CallbackAuthority::Current {
                    let result = match authority {
                        CallbackAuthority::Stale => ControlOutcome::NotApplied,
                        _ => ControlOutcome::RetryableBeforeEffect,
                    };
                    let _ = tokio::task::spawn_blocking(move || {
                        finish(&home, &event, &executor, result)
                    })
                    .await;
                    let _ = ack.send(Err(()));
                    return;
                }
                if kind != "message" {
                    let (scope, identity, owner) = (home.clone(), event.clone(), executor.clone());
                    if !matches!(
                        tokio::task::spawn_blocking(move || mark_accepted(
                            &scope, &identity, &owner
                        ))
                        .await,
                        Ok(Ok(()))
                    ) {
                        let _ = ack.send(Err(()));
                        return;
                    }
                }
                // Ordinary callbacks keep waiting for a durable finish. If the
                // response window closes, the detached attempt settles once
                // and the provider can retry the same event ID.
                let deadline_ack = if kind == "message" {
                    Some(ack)
                } else {
                    let _ = ack.send(Ok(()));
                    None
                };
                let outcome = crate::session::routed_takeover::with_event(Some(provider_event), job).await;
                let retryable = matches!(outcome, ControlOutcome::RetryableBeforeEffect);
                let finished = matches!(
                    tokio::task::spawn_blocking(move || finish(&home, &event, &executor, outcome))
                        .await,
                    Ok(Ok(()))
                );
                if let Some(ack) = deadline_ack {
                    let _ = ack.send(if finished && !retryable {
                        Ok(())
                    } else {
                        Err(())
                    });
                }
                if !finished {
                    tracing::warn!("Verified channel callback receipt remains unconfirmed");
                }
            }
            _ => {
                let _ = ack.send(Err(()));
            }
        }
        drop(permit);
    });
    response.await.map_err(|_| ())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(
        home: &Path,
        event: &str,
        conversation: &str,
        channel: &str,
        executor: &str,
        actor: &str,
        kind: &str,
    ) -> Result<Claim, ()> {
        super::claim(
            home,
            event,
            conversation,
            channel,
            executor,
            actor,
            kind,
            capacity::LIMITS,
        )
    }

    #[tokio::test]
    async fn rm246_callback_waits_for_ordinary_outcome_and_rechecks_before_control_ack() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let changed = run_verified_callback(
            home,
            "teams",
            "app",
            "chat",
            "actor",
            "control",
            "decision",
            async { CallbackAuthority::Stale },
            async {
                panic!("stale control executed");
            },
        )
        .await;
        assert!(changed.is_err());
        let event = fingerprint(&("teams", "app", "chat", "control")).unwrap();
        let row = pending_receipts(home, Some(&event)).unwrap();
        assert_eq!(row[0]["kind"], "decision");
        assert_eq!(row[0]["disposition"], "not_applied");

        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let running = run_verified_callback(
            home,
            "teams",
            "app",
            "chat",
            "actor",
            "ordinary",
            "message",
            async { CallbackAuthority::Current },
            async {
                started.send(()).unwrap();
                released.await.unwrap();
                ControlOutcome::Finished
            },
        );
        tokio::pin!(running);
        tokio::select! {
            result = &mut running => panic!("acknowledged before the effect settled: {result:?}"),
            result = ready => result.unwrap(),
        }
        let replay = || {
            run_verified_callback(
                home,
                "teams",
                "app",
                "chat",
                "actor",
                "ordinary",
                "message",
                async { CallbackAuthority::Current },
                async {
                    panic!("provider replay executed twice");
                },
            )
        };
        assert!(replay().await.is_err());
        // An ordinary turn can wait for one of these independent decisions.
        assert!(
            run_verified_callback(
                home,
                "teams",
                "app",
                "chat",
                "actor",
                "second-control",
                "decision",
                async { CallbackAuthority::Current },
                async { ControlOutcome::Finished },
            )
            .await
            .is_ok()
        );
        release.send(()).unwrap();
        assert!(running.await.is_ok());
        assert!(replay().await.is_ok());
    }

    #[test]
    fn rm246_control_offline_reconciliation_preserves_deduplication() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let event = fingerprint(&"instance-fixture").unwrap();
        assert!(matches!(
            claim(
                home, &event, "thread", "teams", "executor", "actor", "decision"
            ),
            Ok(Claim::Execute)
        ));
        let pending = pending_receipts(home, None).unwrap();
        assert_eq!(pending[0]["event"], event);
        assert_eq!(pending[0]["state"], "executing");
        let confirm = pending[0]["confirm"].as_str().unwrap();
        assert_eq!(
            agree_reconciled(home, &event, confirm, "applied").unwrap()["state"],
            "reconciled"
        );
        assert!(matches!(
            claim(
                home, &event, "thread", "teams", "later", "actor", "decision"
            ),
            Ok(Claim::Duplicate)
        ));
        assert!(matches!(
            claim(
                home, "next", "thread", "teams", "later", "actor", "decision"
            ),
            Ok(Claim::Execute)
        ));
    }

    #[test]
    fn rm246_control_receipt_restart_and_conversation_order() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert!(matches!(
            claim(
                home, "one", "thread", "teams", "before", "actor", "decision"
            ),
            Ok(Claim::Execute)
        ));
        assert!(matches!(
            claim(home, "one", "thread", "teams", "after", "actor", "decision"),
            Ok(Claim::InFlight)
        ));
        mark_accepted(home, "one", "before").unwrap();
        assert!(matches!(
            claim(home, "one", "thread", "teams", "after", "actor", "decision"),
            Ok(Claim::Duplicate)
        ));
        assert!(
            claim(
                home,
                "one",
                "thread",
                "teams",
                "after",
                "wrong-actor",
                "decision"
            )
            .is_err()
        );
        assert!(claim(home, "two", "thread", "teams", "after", "actor", "decision").is_err());
        assert!(
            claim(
                home, "three", "thread", "teams", "after", "actor", "decision"
            )
            .is_err()
        );
        assert!(matches!(
            claim(
                home,
                "other",
                "second-thread",
                "teams",
                "after",
                "actor",
                "decision"
            ),
            Ok(Claim::Execute)
        ));
        assert!(finish(home, "one", "after", ControlOutcome::Finished).is_err());
        finish(home, "one", "before", ControlOutcome::RetryableBeforeEffect).unwrap();
        assert!(claim(home, "two", "thread", "teams", "after", "actor", "decision").is_err());
        assert!(matches!(
            claim(home, "one", "thread", "teams", "after", "actor", "decision"),
            Ok(Claim::Execute)
        ));
        finish(
            home,
            "one",
            "after",
            ControlOutcome::NotificationUnconfirmed,
        )
        .unwrap();
        assert!(matches!(
            claim(home, "one", "thread", "teams", "after", "actor", "decision"),
            Ok(Claim::Duplicate)
        ));
        assert!(
            claim(
                home, "three", "thread", "teams", "after", "actor", "decision"
            )
            .is_err()
        );
        assert!(matches!(
            claim(home, "two", "thread", "teams", "after", "actor", "decision"),
            Ok(Claim::Execute)
        ));
        finish(home, "two", "after", ControlOutcome::Finished).unwrap();
        assert!(matches!(
            claim(
                home, "three", "thread", "teams", "after", "actor", "decision"
            ),
            Ok(Claim::Execute)
        ));
    }
}
