//! Cron receipts owned by the Gateway. CronStore remains the authority for
//! the editable schedule; this store never upgrades an old destination hint.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    channel_reply::ReplyContext,
    channel_routes::{self, InboundRoute, LiveTransportCheck},
    cron_store::{CronStore, CronTaskRow},
    recipient_guard::origin::{self, OriginProof},
};

pub(crate) const SCHEMA: &str = include_str!("../../../duduclaw-import/src/session-routed-cron-v189.sql");
const BEGIN: &str = r#"
INSERT INTO routed_cron_occurrences_v1(cron_id,trigger_kind,trigger_key,revision,proof,state,recorded_at,next_check)
SELECT ?1,?2,?3,?4,?5,'running',?6,?6 WHERE
(SELECT COUNT(*) FROM routed_cron_occurrences_v1)<50000
ON CONFLICT(cron_id,trigger_kind,trigger_key) DO NOTHING
"#;
const STAGE: &str = r#"
UPDATE routed_cron_occurrences_v1 SET body=?6,state=?7,next_check=?8
WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3 AND revision=?4 AND proof=?5 AND state='running'
"#;
const CLAIM: &str = r#"
UPDATE routed_cron_occurrences_v1 SET state='attempting',ticket=?7,attempts=attempts+1
WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3 AND revision=?4 AND proof=?5 AND body=?6
AND state='ready' AND next_check<=?8 AND attempts<5
"#;
const FINISH: &str = r#"
UPDATE routed_cron_occurrences_v1
SET state=CASE WHEN ?5='ready' AND attempts=5 THEN 'review' ELSE ?5 END,
    ticket=NULL,next_check=?6,body=CASE WHEN ?5='sent' THEN NULL ELSE body END
WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3 AND ticket=?4 AND state='attempting'
RETURNING state
"#;
const RECOVER_READY: &str = r#"
SELECT cron_id,trigger_kind,trigger_key,revision,proof,body FROM routed_cron_occurrences_v1
WHERE state='ready' AND next_check<=?1 AND body IS NOT NULL ORDER BY next_check,recorded_at LIMIT 16
"#;
const RETRY_DELAY: i64 = 60;

#[derive(Clone)]
pub(super) enum Trigger {
    Slot(DateTime<Utc>),
    Manual {
        request: String,
        actor: String,
        credential_epoch: u64,
        schedule_revision: String,
    },
}

#[derive(Clone)]
pub(super) struct Launch {
    pub ctx: Arc<ReplyContext>,
    pub trigger: Trigger,
}

#[derive(Clone)]
pub(super) struct Occurrence {
    execution: Option<ExecutionIdentity>,
    cron_id: String,
    kind: String,
    key: String,
    revision: String,
    proof: String,
}

#[derive(Clone)]
pub(crate) struct ExecutionIdentity {
    pub session: String,
    pub run: String,
}

/// This prefix identifies a restricted context and never grants access.
pub fn is_routed_run_session(session: &str) -> bool {
    session.split_once(':').is_some_and(|(kind, _)| matches!(kind, "routed-cron" | "routed-reminder"))
}

pub(crate) fn current_execution() -> Option<ExecutionIdentity> {
    REMINDER_EXECUTION.try_with(Clone::clone).ok()
        .or_else(|| ACTIVE.try_with(|active| active.as_ref()?.1.execution.clone()).ok().flatten())
}

fn execution_identity(proof: &OriginProof, row: &CronTaskRow, kind: &str, key: &str, revision: &str)
    -> ExecutionIdentity
{
    let digest = crate::channel_ingress::digest(&[
        "routed-cron-runtime-v1", &proof.session, &proof.generation, &row.id, kind, key, revision,
    ]);
    ExecutionIdentity { session: format!("routed-cron:{digest}"), run: digest }
}

tokio::task_local! {
    static REMINDER_EXECUTION: ExecutionIdentity;
    pub(super) static START_REPLY: std::cell::RefCell<Option<tokio::sync::oneshot::Sender<Result<(), String>>>>;
    pub(super) static LAUNCH: Launch;
    pub(super) static ACTIVE: Option<(Launch, Occurrence)>;
}

pub(crate) async fn scope_reminder_execution<F: std::future::Future>(
    identity: ExecutionIdentity,
    future: F,
) -> F::Output {
    REMINDER_EXECUTION.scope(identity, future).await
}

pub(super) fn finish_admission(result: Result<(), String>) -> bool {
    START_REPLY.try_with(|slot| slot.borrow_mut().take().is_none_or(|sender| sender.send(result).is_ok()))
        .unwrap_or(true)
}

fn revision(row: &CronTaskRow, generation: i64) -> String {
    crate::approval::payload_hash(&serde_json::json!({
        "schedule": crate::isolation_background::material::cron(row),
        "proof": row.notify_origin_proof,
        "enabled": row.enabled,
        "generation": generation,
    }))
}

fn sessions(home: &Path, mode: OpenFlags) -> Result<Connection, String> {
    let conn = crate::session_origin::store::open_existing_sessions(home, mode)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    if mode.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(|error| error.to_string())?;
    }
    Ok(conn)
}

fn within_session<T>(
    home: &Path,
    route: &InboundRoute,
    origin: &OriginProof,
    operation: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> Result<T, String> {
    let mut conn = sessions(home, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    channel_routes::commit_local(home, route, || {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| error.to_string())?;
        let valid = crate::session_origin::store::inbound_identity(&tx, &origin.session)
            .map_err(|error| error.to_string())?
            .is_some_and(|(agent, generation, owner)| {
                agent == origin.agent
                    && generation == origin.generation
                    && owner.as_deref() == Some(route.owner_digest().as_str())
            });
        if !valid {
            return Err("cron session changed".into());
        }
        let result = operation(&tx).map_err(|error| error.to_string())?;
        tx.commit().map_err(|error| error.to_string())?;
        Ok(result)
    })
}

async fn source(
    home: &Path,
    store: &CronStore,
    row: &CronTaskRow,
) -> Result<(OriginProof, InboundRoute), String> {
    if !row.enabled
        || row.agent_id == "default"
        || row.notify_channel.as_deref() != Some("googlechat")
        || store.workflow_binding(&row.id).await?.is_some()
        || store.routed_source_generation(row).await?.is_none()
    {
        return Err("cron source is not currently eligible".into());
    }
    let (home, row) = (home.to_owned(), row.clone());
    tokio::task::spawn_blocking(move || {
        crate::product_policy::require_channel(&home, "googlechat")?;
        let recipient = duduclaw_core::recipient_policy::channel_recipient(
            "googlechat",
            row.notify_chat_id
                .as_deref()
                .ok_or("cron destination missing")?,
        )
        .ok_or("cron destination malformed")?;
        if row.notify_origin.as_deref() != Some(recipient.as_str()) {
            return Err("cron delivery does not target its original conversation".into());
        }
        let (proof, route) = origin::verify_scheduled_route(
            &home,
            &row.agent_id,
            &recipient,
            row.notify_origin_proof.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        if row.on_behalf_of.as_deref() != Some(format!("user:{}", proof.user_id).as_str())
            || row
                .created_by_user_id
                .as_deref()
                .is_some_and(|person| person != proof.user_id)
            || row
                .scoped_by_user_id
                .as_deref()
                .is_some_and(|person| person != proof.user_id)
            || row.notify_thread_id.as_deref().is_some_and(|thread| {
                crate::googlechat_conversation::thread_from_session(route.conversation())
                    != Some(thread)
            })
        {
            return Err("cron actor or thread differs from the verified route".into());
        }
        crate::recipient_guard::admit_owner_question(
            &home,
            &proof.agent,
            &recipient,
            Some(&recipient),
        )?;
        Ok((proof, route))
    })
    .await
    .map_err(|_| "cron source unavailable".to_string())?
}

async fn live(
    home: &Path,
    store: &CronStore,
    occurrence: &Occurrence,
) -> Result<(OriginProof, InboundRoute), String> {
    let row = store
        .get(&occurrence.cron_id)
        .await?
        .ok_or("cron schedule removed")?;
    let generation = store
        .routed_source_generation(&row)
        .await?
        .ok_or("cron route generation missing")?;
    if revision(&row, generation) != occurrence.revision {
        return Err("cron schedule changed".into());
    }
    let authorized = source(home, store, &row).await?;
    if store.routed_source_generation(&row).await? != Some(generation) {
        return Err("cron schedule changed during authorization".into());
    }
    Ok(authorized)
}

fn check_manual_credential(home: &Path, actor: &str, epoch: u64, agent: &str) -> Result<(), String> {
    let current = crate::review_evidence::audience::trusted_dashboard_principal(home, actor)?;
    if !duduclaw_auth::mfa::credential_epoch_matches(epoch, current.credential_epoch)
        || !current.has_agent_access(agent, duduclaw_auth::AccessLevel::Operator)
    {
        return Err("manual Cron caller no longer has current Operator access".into());
    }
    Ok(())
}

pub(super) async fn check_manual_actor(
    ctx: &Arc<ReplyContext>,
    store: &CronStore,
    snapshot: &CronTaskRow,
    actor: &duduclaw_auth::UserContext,
) -> Result<String, String> {
    if actor.member_key_id.is_some() || actor.user_id == "system" || actor.must_change_password {
        return Err("routed Cron requires an authenticated dashboard user".into());
    }
    check_manual_credential(&ctx.home_dir, &actor.user_id, actor.credential_epoch, &snapshot.agent_id)?;
    let row = store.get(&snapshot.id).await?.ok_or("cron schedule removed")?;
    if row.trigger_kind != "time" || row.condition_script.is_some() || row.watch_command.is_some() {
        return Err("routed Cron run-now requires a time-based prompt".into());
    }
    let generation = store.routed_source_generation(&row).await?
        .ok_or("cron route generation missing")?;
    let accepted_revision = revision(&row, generation);
    if revision(snapshot, generation) != accepted_revision {
        return Err("cron schedule changed before admission".into());
    }
    let (proof, route) = source(&ctx.home_dir, store, &row).await?;
    if actor.user_id != proof.user_id {
        return Err("manual Cron caller is not the original route actor".into());
    }
    if crate::googlechat::prepare_scheduled_route_delivery(ctx, &route, &proof.generation)
        .await.is_none()
    {
        return Err("cron app, route pause or space policy refuses launch".into());
    }
    if store.routed_source_generation(&row).await? != Some(generation) {
        return Err("cron schedule changed during admission".into());
    }
    Ok(accepted_revision)
}

pub(super) enum Admission {
    Legacy,
    AlreadyRecorded,
    Claimed(Launch, Occurrence),
}

pub(super) async fn begin(
    home: &Path,
    store: &CronStore,
    effective: &CronTaskRow,
) -> Result<Admission, String> {
    if !store.has_routed_source(&effective.id).await? {
        if START_REPLY.try_with(|_| ()).is_ok() {
            return Err("cron route disappeared before launch".into());
        }
        return Ok(Admission::Legacy);
    }
    // An existing owner answer is authorized by its own durable attempt.
    // Keep that control path, but do not mint an ordinary delivery occurrence
    // from it without a durable link to the exact original Cron launch.
    if crate::owner_ask::schedule::current_resume().is_some()
        || super::MAIL_TRIAL.try_with(|trial| *trial).unwrap_or(false)
    {
        let stored = store
            .get(&effective.id)
            .await?
            .ok_or("cron schedule removed")?;
        source(home, store, &stored).await?;
        return Ok(Admission::Legacy);
    }
    let launch = LAUNCH
        .try_with(Clone::clone)
        .map_err(|_| "cron launch lacks verified trigger authority")?;
    if launch.ctx.home_dir != home {
        return Err("cron launch comes from another gateway".into());
    }
    let row = store
        .get(&effective.id)
        .await?
        .ok_or("cron schedule removed")?;
    let generation = store
        .routed_source_generation(&row)
        .await?
        .ok_or("cron route generation missing")?;
    if revision(effective, generation) != revision(&row, generation) {
        return Err("cron schedule changed before launch".into());
    }
    let (proof, route) = source(home, store, &row).await?;
    let (kind, key) = match &launch.trigger {
        Trigger::Slot(slot) => ("slot", slot.timestamp().to_string()),
        Trigger::Manual { request, actor, credential_epoch, schedule_revision } if actor == &proof.user_id => {
            if schedule_revision != &revision(&row, generation) {
                return Err("cron schedule changed while awaiting manual execution".into());
            }
            check_manual_credential(home, actor, *credential_epoch, &row.agent_id)?;
            (
                "manual",
                crate::channel_ingress::digest(&["routed-cron-manual-v1", request]),
            )
        }
        Trigger::Manual { .. } => {
            return Err("cron manual caller differs from the original route actor".into());
        }
    };
    if crate::googlechat::prepare_scheduled_route_delivery(&launch.ctx, &route, &proof.generation)
        .await
        .is_none()
    {
        return Err("cron app, route pause or space policy refuses launch".into());
    }
    if !store
        .get(&row.id)
        .await?
        .is_some_and(|live| revision(&live, generation) == revision(&row, generation))
        || store.routed_source_generation(&row).await? != Some(generation)
    {
        return Err("cron schedule changed while authorizing launch".into());
    }
    let revision = revision(&row, generation);
    let execution = execution_identity(&proof, &row, kind, &key, &revision);
    let occurrence = Occurrence {
        execution: Some(execution.clone()),
        cron_id: row.id.clone(),
        kind: kind.into(),
        key,
        revision,
        proof: proof.id.clone(),
    };
    let (home, claim) = (home.to_owned(), occurrence.clone());
    let (written, exists) = tokio::task::spawn_blocking(move || {
        within_session(&home, &route, &proof, |conn| {
            let written = conn.execute(
                BEGIN,
                params![claim.cron_id,claim.kind,claim.key,claim.revision,claim.proof,Utc::now().timestamp()],
            )?;
            if written == 1 {
                conn.execute(
                    "INSERT INTO routed_cron_execution_v1(cron_id,trigger_kind,trigger_key,origin_session,
                     origin_generation,execution_session,run_key) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![claim.cron_id,claim.kind,claim.key,proof.session,proof.generation,execution.session,execution.run],
                )?;
            }
            let exists = written == 0 && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM routed_cron_occurrences_v1 WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3)",
                params![claim.cron_id,claim.kind,claim.key], |row| row.get::<_,bool>(0)
            )?;
            Ok((written,exists))
        })
    }).await.map_err(|_| "cron launch receipt unavailable".to_string())??;
    match (written, exists) {
        (1, _) => Ok(Admission::Claimed(launch, occurrence)),
        (0, true) => Ok(Admission::AlreadyRecorded),
        _ => Err("cron occurrence storage at capacity".into()),
    }
}

/// Recheck after asynchronous runtime preparation as well as before triggers.
pub(super) async fn before_model(home: &Path, store: &CronStore) -> bool {
    let Some((_, row)) = ACTIVE.try_with(Clone::clone).ok().flatten() else {
        return true;
    };
    let Ok((proof, route)) = live(home, store, &row).await else {
        return false;
    };
    let Some((launch, _)) = ACTIVE.try_with(Clone::clone).ok().flatten() else {
        return false;
    };
    if crate::googlechat::prepare_scheduled_route_delivery(&launch.ctx, &route, &proof.generation)
        .await.is_none()
    {
        return false;
    }
    match launch.trigger {
        Trigger::Slot(_) => true,
        Trigger::Manual { actor, credential_epoch, .. } =>
            actor == proof.user_id && check_manual_credential(home, &actor, credential_epoch, route.agent()).is_ok(),
    }
}

impl Occurrence {
    pub(super) async fn seal_unstaged(self, home: &Path) {
        let home = home.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            sessions(&home, OpenFlags::SQLITE_OPEN_READ_WRITE)?
                .execute(
                    "UPDATE routed_cron_occurrences_v1 SET state='review'
                WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3 AND state='running'",
                    params![self.cron_id, self.kind, self.key],
                )
                .map_err(|error| error.to_string())
        })
        .await;
        if !matches!(result, Ok(Ok(_))) {
            tracing::warn!("Cron occurrence remains unsealed for review");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Sent,
    Pending,
    Review,
}

pub(super) async fn stage_and_deliver(
    store: &Arc<CronStore>,
    title: &str,
    response: &str,
) -> Option<Result<Delivery, String>> {
    let (launch, row) = ACTIVE.try_with(Clone::clone).ok().flatten()?;
    // Staging mask protects local receipts as well as outbound text. A
    // document marker or oversized result must not enter an unguarded sender.
    let text = duduclaw_security::credential_detect::mask(&format!("⏰ [{title}] {response}"));
    let eligible = !response.trim().is_empty()
        && text.len() <= 3000
        && !response.contains(crate::office_docs::DELIVER_MARKER);
    let body = duduclaw_core::truncate_bytes(&text, 32768).to_owned();
    let (home, stored) = (launch.ctx.home_dir.clone(), row.clone());
    let stored_body = body.clone();
    let staged = tokio::task::spawn_blocking(move || {
        sessions(&home, OpenFlags::SQLITE_OPEN_READ_WRITE)?
            .execute(
                STAGE,
                params![
                    stored.cron_id,
                    stored.kind,
                    stored.key,
                    stored.revision,
                    stored.proof,
                    stored_body,
                    if eligible { "ready" } else { "review" },
                    Utc::now().timestamp()
                ],
            )
            .map_err(|error| error.to_string())
    })
    .await;
    Some(match staged {
        Ok(Ok(1)) if eligible => deliver(&launch.ctx, store, row, body).await,
        Ok(Ok(1)) => Ok(Delivery::Review),
        Ok(Err(error)) => Err(error),
        _ => Err("cron result does not match a durable launch".into()),
    })
}

struct SendCheck {
    ctx: Arc<ReplyContext>,
    store: Arc<CronStore>,
    row: Occurrence,
    ticket: String,
    refused: AtomicBool,
}

#[async_trait::async_trait]
impl LiveTransportCheck for SendCheck {
    async fn valid(&self) -> bool {
        let (home, row, ticket) = (
            self.ctx.home_dir.clone(),
            self.row.clone(),
            self.ticket.clone(),
        );
        let authorized = if let Ok((proof, _)) = live(&home, &self.store, &row).await {
            duduclaw_core::autonomy_gate::check(
                &home,
                &proof.agent,
                duduclaw_core::autonomy_gate::AutonomyPath::Background,
            )
            .is_ok()
                && duduclaw_mcp_boundary::io_authority::verify_before_io().is_ok()
        } else {
            false
        };
        let valid = authorized && tokio::task::spawn_blocking(move || {
            sessions(&home, OpenFlags::SQLITE_OPEN_READ_ONLY).ok().is_some_and(|conn| conn.query_row(
                "SELECT 1 FROM routed_cron_occurrences_v1 WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3
                 AND revision=?4 AND proof=?5 AND ticket=?6 AND state='attempting'",
                params![row.cron_id,row.kind,row.key,row.revision,row.proof,ticket], |_| Ok(())
            ).is_ok())
        }).await.unwrap_or(false);
        if !valid {
            self.refused.store(true, Ordering::Release);
        }
        valid
    }
}

async fn wait_or_review(home: &Path, row: Occurrence, review: bool) -> Result<Delivery, String> {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        sessions(&home, OpenFlags::SQLITE_OPEN_READ_WRITE)?.execute(
            "UPDATE routed_cron_occurrences_v1 SET state=?6,next_check=?7
             WHERE cron_id=?1 AND trigger_kind=?2 AND trigger_key=?3 AND revision=?4 AND proof=?5 AND state='ready'",
            params![row.cron_id,row.kind,row.key,row.revision,row.proof,if review{"review"}else{"ready"},Utc::now().timestamp()+RETRY_DELAY],
        ).map_err(|error| error.to_string())?;
        Ok(if review { Delivery::Review } else { Delivery::Pending })
    }).await.map_err(|_| "cron ready receipt unavailable".to_string())?
}

async fn deliver(
    ctx: &Arc<ReplyContext>,
    store: &Arc<CronStore>,
    row: Occurrence,
    body: String,
) -> Result<Delivery, String> {
    let home = &ctx.home_dir;
    let Ok((proof, route)) = live(home, store, &row).await else {
        return wait_or_review(home, row, true).await;
    };
    if duduclaw_core::autonomy_gate::check(
        home,
        &proof.agent,
        duduclaw_core::autonomy_gate::AutonomyPath::Background,
    )
    .is_err()
        || !crate::session::routed_takeover::allows_ordinary(home, &route).await
    {
        return wait_or_review(home, row, false).await;
    }
    let Some(target) =
        crate::googlechat::prepare_scheduled_route_delivery(ctx, &route, &proof.generation).await
    else {
        return wait_or_review(home, row, true).await;
    };
    let ticket = uuid::Uuid::new_v4().to_string();
    let (home_db, claim, claim_ticket, claimed_body) =
        (home.clone(), row.clone(), ticket.clone(), body.clone());
    let claimed = tokio::task::spawn_blocking(move || {
        within_session(&home_db, &route, &proof, |conn| {
            conn.execute(
                CLAIM,
                params![
                    claim.cron_id,
                    claim.kind,
                    claim.key,
                    claim.revision,
                    claim.proof,
                    claimed_body,
                    claim_ticket,
                    Utc::now().timestamp()
                ],
            )
        })
    })
    .await
    .map_err(|_| "cron attempt receipt unavailable".to_string())??;
    if claimed != 1 {
        return Ok(Delivery::Pending);
    }
    let check = Arc::new(SendCheck {
        ctx: ctx.clone(),
        store: store.clone(),
        row: row.clone(),
        ticket: ticket.clone(),
        refused: AtomicBool::new(false),
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(45),
        channel_routes::check_transport(check.clone(), target.send(&body)),
    )
    .await;
    let state = match result {
        Ok(Ok(_)) => "sent",
        Ok(Err(_)) if target.refused_before_send() || check.refused.load(Ordering::Acquire) => {
            "ready"
        }
        _ => "uncertain",
    };
    let home = home.clone();
    tokio::task::spawn_blocking(move || {
        let conn = sessions(&home, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let actual: String = conn
            .query_row(
                FINISH,
                params![
                    row.cron_id,
                    row.kind,
                    row.key,
                    ticket,
                    state,
                    Utc::now().timestamp() + RETRY_DELAY
                ],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        Ok(match actual.as_str() {
            "sent" => Delivery::Sent,
            "ready" => Delivery::Pending,
            _ => Delivery::Review,
        })
    })
    .await
    .map_err(|_| "cron delivery outcome unavailable".to_string())?
}

pub(super) async fn recover(ctx: &Arc<ReplyContext>, store: &Arc<CronStore>) -> Result<(), String> {
    let home = ctx.home_dir.clone();
    let work = tokio::task::spawn_blocking(move || {
        let conn = sessions(&home,OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut query = conn.prepare(RECOVER_READY).map_err(|error| error.to_string())?;
        let rows = query.query_map([Utc::now().timestamp()], |row| Ok((
            Occurrence {execution:None,cron_id:row.get(0)?,kind:row.get(1)?,key:row.get(2)?,revision:row.get(3)?,proof:row.get(4)?},
            row.get::<_,String>(5)?
        ))).map_err(|error| error.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| error.to_string())
    }).await.map_err(|_| "cron ready scan unavailable".to_string())??;
    for (row, body) in work {
        if let Err(error) = deliver(ctx, store, row, body).await {
            tracing::warn!(%error, "Cron ready receipt needs review");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_channels::{e2e_gchat_tests as chat, e2e_tests};
    use crate::cron_scheduler::{AgentInvoker, dispatch_cron_task};
    use duduclaw_agent::registry::AgentRegistry;
    use duduclaw_knowledge::requester::RequesterIdentity;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::RwLock;

    const ADDRESS: &str = "googlechat:spaces/CRON:thread:spaces/CRON/threads/T";
    const RECIPIENT: &str = "googlechat:spaces/CRON";
    const OTHER_TOPIC: &str = "googlechat:spaces/CRON:thread:spaces/CRON/threads/U";
    const APP: &str = "cron-route-test@example.test";
    const SENDER: &str = "users/42";
    const AGENT: &str = "worker";

    struct Fixture {
        home: tempfile::TempDir,
        ctx: Arc<ReplyContext>,
        fake: chat::Fake,
        store: Arc<CronStore>,
        row: CronTaskRow,
    }

    impl Fixture {
        async fn new() -> Self {
            Self::new_with_acl(|_| ()).await.0
        }

        async fn new_with_acl<T>(prepare_accounts: impl FnOnce(&Path) -> T) -> (Self, T) {
            let home = tempfile::tempdir().unwrap();
            let fake = chat::start_fake().await;
            let sa = chat::service_account(&fake, APP);
            crate::trigger_route::tests::write_agent(
                &home.path().join("agents"),
                AGENT,
                AGENT,
                "",
                "specialist",
                &chat::googlechat_section(home.path(), "111111111", &sa),
            );
            chat::install_googlechat_routes(home.path(), &[(APP, ADDRESS, AGENT), (APP, OTHER_TOPIC, AGENT)]);
            // All fixture grants must exist before the host captures the route's ACL generation.
            let prepared = prepare_accounts(home.path());
            let ctx = e2e_tests::reply_ctx(home.path()).await;
            let route = channel_routes::admit(&ctx, "googlechat", APP, ADDRESS, SENDER)
                .await
                .unwrap();
            let session = route.open_turn_session(&ctx, ADDRESS).await.unwrap();
            let human = route.scoped_takeover_person().to_owned();
            let requester = RequesterIdentity::ChannelUser {
                channel: "googlechat".into(),
                chat: "spaces/CRON".into(),
                sender: SENDER.into(),
                user_id: Some(human.clone()),
                attested_private: false,
            };
            let proof = channel_routes::scope(
                Some(route),
                crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(
                    requester,
                    duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some(session.id), async {
                        let _turn = crate::turn_context::register(AGENT, "cron-test-turn", ADDRESS)
                            .unwrap();
                        origin::mint(home.path(), AGENT, "cron-test-turn", RECIPIENT).unwrap()
                    }),
                ),
            )
            .await;
            let store = Arc::new(CronStore::open(home.path()).unwrap());
            let mut row = CronTaskRow::new(
                "cron-routed".into(),
                "Report".into(),
                AGENT.into(),
                "*/15 * * * *".into(),
                "Summarize".into(),
            );
            row.notify_channel = Some("googlechat".into());
            row.notify_chat_id = Some("spaces/CRON".into());
            row.notify_origin = Some(RECIPIENT.into());
            row.notify_origin_proof = Some(proof);
            row.on_behalf_of = Some(format!("user:{human}"));
            store.insert(&row).await.unwrap();
            assert_eq!(store.routed_source_generation(&row).await.unwrap(), Some(1));
            (Self {
                home,
                ctx,
                fake,
                store,
                row,
            }, prepared)
        }

        fn launch(&self) -> Launch {
            Launch {
                ctx: self.ctx.clone(),
                trigger: Trigger::Slot(Utc::now()),
            }
        }

        async fn stage_for_recovery(&self, text: &str) -> Occurrence {
            let Admission::Claimed(_, occurrence) = LAUNCH
                .scope(
                    self.launch(),
                    begin(self.home.path(), &self.store, &self.row),
                )
                .await
                .unwrap()
            else {
                panic!("fixture could not claim occurrence")
            };
            let conn = sessions(self.home.path(), OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
            assert_eq!(
                conn.execute(
                    STAGE,
                    params![
                        occurrence.cron_id,
                        occurrence.kind,
                        occurrence.key,
                        occurrence.revision,
                        occurrence.proof,
                        text,
                        "ready",
                        Utc::now().timestamp()
                    ]
                )
                .unwrap(),
                1
            );
            occurrence
        }
    }

    struct Invoker(AtomicUsize);
    #[async_trait::async_trait]
    impl AgentInvoker for Invoker {
        async fn invoke(
            &self,
            _: &Path,
            _: &Arc<RwLock<AgentRegistry>>,
            _: &str,
            _: &str,
        ) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("Synthetic Cron result".into())
        }
    }

    #[tokio::test]
    async fn cron_member_run_now_acknowledges_actual_exact_route_and_deduplicates() {
        let (f, wrong_id) = Fixture::new_with_acl(|home| {
            let users = duduclaw_auth::UserDb::new(&home.join("users.db")).unwrap();
            let wrong = users.create_user(
                "another-member@example.test",
                "Another member",
                "Synthetic-Pass-12345",
                duduclaw_auth::UserRole::Employee,
            ).unwrap();
            users.bind_agent(&wrong.id, AGENT, duduclaw_auth::AccessLevel::Operator).unwrap();
            wrong.id
        }).await;
        let home = f.home.path();
        // The member gate reads the gateway default even for a specialist.
        // Give the fixture a real Main distinct from the scheduled employee.
        std::fs::write(home.join("config.toml"), "[general]\ndefault_agent='main'\n").unwrap();
        crate::trigger_route::tests::write_agent(
            &home.join("agents"), "main", "Main", "", "main", "",
        );
        {
            let mut registry = f.ctx.registry.write().await;
            registry.scan().await.unwrap();
            assert_eq!(registry.main_agent().unwrap().config.agent.name, "main");
            assert_eq!(registry.get(AGENT).unwrap().config.agent.role, duduclaw_core::types::AgentRole::Specialist);
        }
        let user = f
            .row
            .on_behalf_of
            .as_deref()
            .unwrap()
            .strip_prefix("user:")
            .unwrap();
        let member =
            crate::review_evidence::audience::trusted_dashboard_principal(home, user).unwrap();
        assert!(!member.is_admin());
        assert!(member.has_agent_access(AGENT, duduclaw_auth::AccessLevel::Operator));
        let wrong =
            crate::review_evidence::audience::trusted_dashboard_principal(home, &wrong_id).unwrap();
        assert_ne!(wrong.user_id, member.user_id);
        assert!(!wrong.is_admin());
        assert!(wrong.has_agent_access(AGENT, duduclaw_auth::AccessLevel::Operator));

        let handler = crate::handlers::MethodHandler::new(home.to_path_buf()).await;
        handler.registry().write().await.scan().await.unwrap();
        handler.set_cron_store(f.store.clone()).await;
        let invoker = Arc::new(Invoker(AtomicUsize::new(0)));
        let mut scheduler = crate::cron_scheduler::CronScheduler::new(
            home.to_path_buf(),
            f.store.clone(),
            f.ctx.registry.clone(),
        );
        scheduler.reply_context = Some(f.ctx.clone());
        scheduler.test_manual_invoker = Some(invoker.clone());
        handler.set_cron_scheduler(Arc::new(scheduler)).await;
        let mut legacy = f.row.clone();
        legacy.id = "legacy-cron-no-proof".into();
        legacy.notify_origin_proof = None;
        f.store.insert(&legacy).await.unwrap();
        let manual = handler
            .handle_cron_run_now(serde_json::json!({"id":legacy.id}))
            .await;
        assert!(matches!(
            manual,
            crate::protocol::WsFrame::Response { ok: false, .. }
        ));
        let (launch_proof, launch_route) = origin::verify_scheduled_route(
            home, AGENT, RECIPIENT, f.row.notify_origin_proof.as_deref(),
        ).expect("the foreign Operator fixture must not stale the original proof");
        assert_eq!(launch_route.transport_subject(), ("googlechat", APP, ADDRESS, SENDER));
        assert_eq!(launch_proof.user_id, member.user_id);
        assert!(launch_route.session_current(&f.ctx, &launch_proof.session, &launch_proof.generation).await);

        let params = serde_json::json!({"id":f.row.id, "request_id":"stable-click"});
        let before = handler
            .handle_scoped_cron("cron.run_now", params.clone(), &wrong)
            .await;
        assert!(matches!(
            before,
            crate::protocol::WsFrame::Response { ok: false, .. }
        ));
        let no_request = handler
            .handle_scoped_cron("cron.run_now", serde_json::json!({"id":f.row.id}), &member)
            .await;
        assert!(matches!(
            no_request,
            crate::protocol::WsFrame::Response { ok: false, .. }
        ));
        assert_eq!(invoker.0.load(Ordering::SeqCst), 0);
        assert!(chat::chat_calls(&f.fake).is_empty());

        let result = handler
            .handle_scoped_cron("cron.run_now", params.clone(), &member)
            .await;
        assert!(
            matches!(result, crate::protocol::WsFrame::Response { ok: true, .. }),
            "{result:?}"
        );
        let again = handler
            .handle_scoped_cron("cron.run_now", params.clone(), &member)
            .await;
        assert!(
            matches!(again, crate::protocol::WsFrame::Response { ok: false, .. }),
            "{again:?}"
        );
        let proof = origin::verify_scheduled_route(
            home,
            AGENT,
            RECIPIENT,
            f.row.notify_origin_proof.as_deref(),
        )
        .unwrap()
        .0;
        let conn = sessions(home, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let (stored_session, generation, runtime, run_key): (String, String, String, String) = conn
            .query_row(
                "SELECT origin_session,origin_generation,execution_session,run_key
             FROM routed_cron_execution_v1 WHERE trigger_kind='manual'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (stored_session, generation),
            (proof.session, proof.generation)
        );
        assert_eq!(runtime, format!("routed-cron:{run_key}"));
        assert_eq!(invoker.0.load(Ordering::SeqCst), 1);
        chat::wait_text(&f.fake, &format!("Bearer tok-{APP}"), "Synthetic Cron result").await;
        let calls = chat::chat_calls(&f.fake);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].3["thread"]["name"], "spaces/CRON/threads/T");
        let second = handler
            .handle_scoped_cron(
                "cron.run_now",
                serde_json::json!({"id":f.row.id, "request_id":"second-click"}),
                &member,
            )
            .await;
        assert!(
            matches!(second, crate::protocol::WsFrame::Response { ok: true, .. }),
            "{second:?}"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while chat::chat_calls(&f.fake).len() < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("second admitted occurrence did not deliver");
        assert_eq!(invoker.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(DISTINCT run_key) FROM routed_cron_execution_v1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );

        duduclaw_auth::UserDb::new(&home.join("users.db"))
            .unwrap()
            .unbind_channel_identity("googlechat", SENDER)
            .unwrap();
        let after = handler
            .handle_scoped_cron(
                "cron.run_now",
                serde_json::json!({"id":f.row.id, "request_id":"after-revoke"}),
                &member,
            )
            .await;
        assert!(matches!(
            after,
            crate::protocol::WsFrame::Response { ok: false, .. }
        ));
        assert_eq!(invoker.0.load(Ordering::SeqCst), 2);
        assert_eq!(chat::chat_calls(&f.fake).len(), 2);
    }

    #[tokio::test]
    async fn cron_manual_claim_revalidates_before_runtime_entry() {
        let f = Fixture::new().await;
        let home = f.home.path();
        let user = f
            .row
            .on_behalf_of
            .as_deref()
            .unwrap()
            .strip_prefix("user:")
            .unwrap();
        let member =
            crate::review_evidence::audience::trusted_dashboard_principal(home, user).unwrap();
        let schedule_revision = check_manual_actor(&f.ctx, &f.store, &f.row, &member)
            .await
            .unwrap();
        let trigger = Trigger::Manual {
            request: "queued-click".into(),
            actor: user.into(),
            credential_epoch: member.credential_epoch,
            schedule_revision,
        };
        let cron = rusqlite::Connection::open(home.join("cron_tasks.db")).unwrap();
        cron.execute("UPDATE cron_tasks SET enabled=0 WHERE id=?1", [&f.row.id])
            .unwrap();
        cron.execute("UPDATE cron_tasks SET enabled=1 WHERE id=?1", [&f.row.id])
            .unwrap();
        drop(cron);
        let stale = Launch {
            ctx: f.ctx.clone(),
            trigger,
        };
        assert!(matches!(
            LAUNCH.scope(stale, begin(home, &f.store, &f.row)).await,
            Err(error) if error.contains("schedule changed")
        ));
        let schedule_revision = check_manual_actor(&f.ctx, &f.store, &f.row, &member)
            .await
            .unwrap();
        let trigger = Trigger::Manual {
            request: "fresh-click".into(),
            actor: user.into(),
            credential_epoch: member.credential_epoch,
            schedule_revision,
        };
        let Admission::Claimed(launch, receipt) = LAUNCH
            .scope(
                Launch {
                    ctx: f.ctx.clone(),
                    trigger,
                },
                begin(home, &f.store, &f.row),
            )
            .await
            .unwrap()
        else {
            panic!("claim missing")
        };
        ACTIVE
            .scope(Some((launch.clone(), receipt.clone())), async {
                assert!(before_model(home, &f.store).await);
                duduclaw_auth::UserDb::new(&home.join("users.db"))
                    .unwrap()
                    .unbind_channel_identity("googlechat", SENDER)
                    .unwrap();
                assert!(!before_model(home, &f.store).await);
            })
            .await;
        receipt.seal_unstaged(home).await;
        let conn = sessions(home, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            conn.query_row("SELECT state FROM routed_cron_occurrences_v1", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "review"
        );
        assert!(chat::chat_calls(&f.fake).is_empty());
    }

    #[tokio::test]
    async fn cron_runtime_provenance_has_no_same_employee_session_bucket() {
        let f = Fixture::new().await;
        let home = f.home.path();
        let (proof, route) = origin::verify_scheduled_route(
            home,
            AGENT,
            RECIPIENT,
            f.row.notify_origin_proof.as_deref(),
        )
        .unwrap();
        assert_eq!(
            route.transport_subject(),
            ("googlechat", APP, ADDRESS, SENDER)
        );
        assert!(
            channel_routes::admit(
                &f.ctx,
                "googlechat",
                "wrong-app@example.test",
                ADDRESS,
                SENDER
            )
            .await
            .is_none()
        );
        let current = execution_identity(&proof, &f.row, "manual", "request-1", "revision-1");
        let exact = execution_identity(&proof, &f.row, "manual", "request-1", "revision-1");
        let mut other_generation = proof.clone();
        other_generation.generation.push_str("-next");
        let topic = channel_routes::admit(&f.ctx, "googlechat", APP, OTHER_TOPIC, SENDER)
            .await
            .unwrap();
        let topic_session = topic.open_turn_session(&f.ctx, OTHER_TOPIC).await.unwrap();
        let mut other_route = proof.clone();
        other_route.session = topic_session.id;
        assert_eq!(current.run, exact.run);
        for other in [
            execution_identity(&proof, &f.row, "manual", "request-2", "revision-1"),
            execution_identity(&proof, &f.row, "slot", "request-1", "revision-1"),
            execution_identity(&proof, &f.row, "manual", "request-1", "revision-2"),
            execution_identity(
                &other_generation,
                &f.row,
                "manual",
                "request-1",
                "revision-1",
            ),
            execution_identity(&other_route, &f.row, "manual", "request-1", "revision-1"),
        ] {
            assert_ne!(other.session, current.session);
            assert_ne!(other.run, current.run);
        }
        assert!(!is_routed_run_session("cron:worker"));

        let Admission::Claimed(launch, receipt) = LAUNCH
            .scope(f.launch(), begin(home, &f.store, &f.row))
            .await
            .unwrap()
        else {
            panic!("claim missing")
        };
        let stamp = receipt.execution.clone().unwrap();
        ACTIVE
            .scope(Some((launch, receipt)), async {
                crate::claude_runner::invoke_recorded(
                    home,
                    AGENT,
                    "Synthetic prompt",
                    crate::cost_telemetry::RequestType::Cron,
                    async {
                        let env = crate::claude_runner::mcp_client_envs_in(AGENT, home);
                        assert!(env.contains(&(
                            duduclaw_core::ENV_DISPATCH_SESSION.into(),
                            stamp.session.clone()
                        )));
                        assert!(env.contains(&(
                            duduclaw_core::ENV_DISPATCH_RUN_ID.into(),
                            stamp.run.clone()
                        )));
                        Ok("Scoped runtime".into())
                    },
                )
                .await
                .unwrap();
            })
            .await;
    }

    #[tokio::test]
    async fn cron_reopen_preserves_all_six_receipt_states_and_retries_only_ready() {
        let f = Fixture::new().await;
        let ready = f.stage_for_recovery("Retryable result").await;
        let home = f.home.path();
        let conn = sessions(home, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        for state in ["running", "attempting", "sent", "uncertain", "review"] {
            let ticket = (state == "attempting").then_some("existing-ticket");
            conn.execute(
                "INSERT INTO routed_cron_occurrences_v1
                 (cron_id,trigger_kind,trigger_key,revision,proof,state,body,ticket,attempts,recorded_at,next_check)
                 VALUES (?1,?2,?3,?4,?5,?3,'Keep for review',?6,?7,0,0)",
                params![ready.cron_id,ready.kind,state,ready.revision,ready.proof,ticket,i64::from(ticket.is_some())],
            ).unwrap();
        }
        drop(conn);
        for _ in 0..2 {
            let reopened = Arc::new(CronStore::open(home).unwrap());
            recover(&f.ctx, &reopened).await.unwrap();
        }
        let calls = chat::chat_calls(&f.fake);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].3["text"], "Retryable result");
        let conn = sessions(home, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        for state in ["running", "attempting", "sent", "uncertain", "review"] {
            let actual: (String, Option<String>, String) = conn
                .query_row(
                    "SELECT state,ticket,body FROM routed_cron_occurrences_v1 WHERE trigger_key=?1",
                    [state],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                actual,
                (
                    state.into(),
                    (state == "attempting").then(|| "existing-ticket".into()),
                    "Keep for review".into()
                )
            );
        }
    }

    async fn configure_distinct_main(f: &Fixture) {
        const MAIN: &str = "main";
        crate::trigger_route::tests::write_agent(
            &f.home.path().join("agents"), MAIN, MAIN, "", "main", "",
        );
        std::fs::write(f.home.path().join("config.toml"), "[general]\ndefault_agent='main'\n").unwrap();
        let mut registry = f.ctx.registry.write().await;
        registry.scan().await.unwrap();
        assert!(registry.get(MAIN).is_some_and(|agent| {
            agent.config.agent.role == duduclaw_core::types::AgentRole::Main
        }));
        assert!(registry.get(AGENT).is_some_and(|agent| {
            agent.config.agent.role == duduclaw_core::types::AgentRole::Specialist
        }));
        let member = f.row.on_behalf_of.as_deref().unwrap().strip_prefix("user:").unwrap();
        let users = crate::decision_notify::open_user_db_read_only(f.home.path()).unwrap().unwrap();
        assert_eq!(users.get_user(member).unwrap().unwrap().role, duduclaw_auth::UserRole::Employee);
    }

    async fn report_cron_preflight(f: &Fixture) {
        let home = f.home.path();
        let default = match crate::webchat::access::gateway_default_id(home).await {
            Ok(value) if value == "main" && value != f.row.agent_id => "distinct_main",
            Ok(_) => "unexpected_default",
            Err(_) => "default_unreadable",
        };
        let registry = f.ctx.registry.read().await;
        let host_target = super::super::scoped_cron_target_allowed(&registry, &f.row.agent_id);
        let main_gate = if let Some(agent) = registry.get(&f.row.agent_id) {
            crate::on_behalf_of::access::check_loaded_main_target(
                home, f.row.on_behalf_of.as_deref(), agent,
            ).await.is_ok()
        } else {
            false
        };
        drop(registry);
        let launch_source = source(home, &f.store, &f.row).await;
        let (source_code, target_code) = match launch_source {
            Ok((proof, route)) => {
                let valid = crate::googlechat::prepare_scheduled_route_delivery(
                    &f.ctx, &route, &proof.generation,
                ).await.is_some();
                ("source_current", if valid { "target_current" } else { "target_refused" })
            }
            Err(_) => ("source_refused", "not_checked"),
        };
        eprintln!("cron75080 preflight default={default} host_target={host_target} main_gate={main_gate} {source_code} {target_code}");
    }

    async fn report_cron_slot(f: &Fixture, launch: &Launch, pass: usize, invocations: usize) {
        let Trigger::Slot(slot) = &launch.trigger else { return; };
        let key = slot.timestamp().to_string();
        let row = f.store.get(&f.row.id).await.ok().flatten();
        let schedule = match row.as_ref().and_then(|row| row.last_status.as_deref()) {
            None if row.is_some() => "schedule_unset",
            Some("success") => "schedule_success",
            Some("failure") => "schedule_failed",
            Some("skipped") if row.as_ref().and_then(|row| row.last_error.as_deref())
                == Some("主代理僅管理員可以使用。") => "main_gate_refused",
            Some("skipped") if row.as_ref().and_then(|row| row.last_error.as_deref())
                == Some(super::super::SCOPED_SCHEDULE_SKIPPED) => "cadence_refused",
            Some("skipped") => "schedule_skipped",
            _ => "schedule_unclassified",
        };
        let enabled = row.as_ref().is_some_and(|row| row.enabled);
        let Ok(conn) = sessions(f.home.path(), OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            eprintln!("cron75080 pass={pass} invocations={invocations} {schedule} enabled={enabled} receipt_unreadable");
            return;
        };
        let occurrence = conn.query_row(
            "SELECT state,attempts,body IS NOT NULL,ticket IS NOT NULL
             FROM routed_cron_occurrences_v1 WHERE cron_id=?1 AND trigger_kind='slot' AND trigger_key=?2",
            params![f.row.id, key], |row| Ok((
                match row.get::<_, String>(0)?.as_str() {
                    "running" => "running", "ready" => "ready", "attempting" => "attempting",
                    "sent" => "sent", "uncertain" => "uncertain", "review" => "review",
                    _ => "invalid",
                },
                row.get::<_, i64>(1)?, row.get::<_, bool>(2)?, row.get::<_, bool>(3)?,
            )),
        );
        let occurrence = match occurrence {
            Ok((state, attempts, body, ticket)) => format!("{state}/{attempts}/body={body}/ticket={ticket}"),
            Err(rusqlite::Error::QueryReturnedNoRows) => "absent".into(),
            Err(_) => "unreadable".into(),
        };
        let execution_count = conn.query_row(
            "SELECT COUNT(*) FROM routed_cron_execution_v1
             WHERE cron_id=?1 AND trigger_kind='slot' AND trigger_key=?2",
            params![f.row.id, key], |row| row.get::<_, i64>(0),
        ).ok();
        let origin_matches = origin::verify_scheduled_route(
            f.home.path(), AGENT, RECIPIENT, f.row.notify_origin_proof.as_deref(),
        ).ok().and_then(|(proof, _)| conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM routed_cron_execution_v1
             WHERE cron_id=?1 AND trigger_kind='slot' AND trigger_key=?2
                AND origin_session=?3 AND origin_generation=?4)",
            params![f.row.id, key, proof.session, proof.generation],
            |row| row.get::<_, bool>(0),
        ).ok());
        eprintln!("cron75080 pass={pass} invocations={invocations} {schedule} enabled={enabled} occurrence={occurrence} execution_count={execution_count:?} origin_matches={origin_matches:?}");
    }

    #[tokio::test]
    async fn cron_same_slot_launches_once_and_sends_to_the_original_thread() {
        let f = Fixture::new().await;
        configure_distinct_main(&f).await;
        report_cron_preflight(&f).await;
        let invoke = Invoker(AtomicUsize::new(0));
        let launch = f.launch();
        for pass in 1..=2 {
            LAUNCH
                .scope(
                    launch.clone(),
                    Box::pin(dispatch_cron_task(
                        f.home.path(),
                        &f.store,
                        &f.ctx.registry,
                        &f.row,
                        &invoke,
                    )),
                )
                .await;
            report_cron_slot(&f, &launch, pass, invoke.0.load(Ordering::SeqCst)).await;
        }
        assert_eq!(invoke.0.load(Ordering::SeqCst), 1);
        let calls = chat::chat_calls(&f.fake);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].3["thread"]["name"], "spaces/CRON/threads/T");
        assert!(
            calls[0].3["text"]
                .as_str()
                .unwrap()
                .contains("Synthetic Cron result")
        );
        assert!(
            chat::chat_queries(&f.fake)
                .iter()
                .any(|(_, query)| query.contains("messageReplyOption=REPLY_MESSAGE_OR_FAIL"))
        );
        let conn = sessions(f.home.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let receipt: (String, i64) = conn
            .query_row(
                "SELECT state,attempts FROM routed_cron_occurrences_v1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(receipt, ("sent".into(), 1));
    }

    #[tokio::test]
    async fn cron_reopen_sends_only_ready_results_and_does_not_repeat_a_receipt() {
        let f = Fixture::new().await;
        f.stage_for_recovery("Persisted result").await;
        let reopened = Arc::new(CronStore::open(f.home.path()).unwrap());
        recover(&f.ctx, &reopened).await.unwrap();
        recover(&f.ctx, &reopened).await.unwrap();
        let calls = chat::chat_calls(&f.fake);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].3["text"], "Persisted result");
    }

    #[tokio::test]
    async fn cron_reopen_with_revoked_route_preserves_body_without_sending() {
        let f = Fixture::new().await;
        f.stage_for_recovery("Retain for review").await;
        duduclaw_auth::UserDb::new(&f.home.path().join("users.db"))
            .unwrap()
            .unbind_channel_identity("googlechat", SENDER)
            .unwrap();
        let reopened = Arc::new(CronStore::open(f.home.path()).unwrap());
        recover(&f.ctx, &reopened).await.unwrap();
        assert!(chat::chat_calls(&f.fake).is_empty());
        let conn = sessions(f.home.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let (state, saved): (String, String) = conn
            .query_row(
                "SELECT state,body FROM routed_cron_occurrences_v1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "review");
        assert_eq!(saved, "Retain for review");
    }

    #[tokio::test]
    async fn cron_pause_resume_and_manual_other_actor_cannot_borrow_a_route() {
        let f = Fixture::new().await;
        f.stage_for_recovery("Prior generation").await;
        let conn = rusqlite::Connection::open(f.home.path().join("cron_tasks.db")).unwrap();
        conn.execute("UPDATE cron_tasks SET enabled=0 WHERE id=?1", [&f.row.id])
            .unwrap();
        conn.execute("UPDATE cron_tasks SET enabled=1 WHERE id=?1", [&f.row.id])
            .unwrap();
        drop(conn);
        assert_eq!(
            f.store.routed_source_generation(&f.row).await.unwrap(),
            Some(3)
        );
        recover(&f.ctx, &f.store).await.unwrap();
        let other = Launch {
            ctx: f.ctx.clone(),
            trigger: Trigger::Manual {
                request: "request-1".into(),
                actor: "other".into(),
                credential_epoch: 0,
                schedule_revision: revision(&f.row, 3),
            },
        };
        assert!(
            LAUNCH
                .scope(other, begin(f.home.path(), &f.store, &f.row))
                .await
                .is_err()
        );
        assert!(chat::chat_calls(&f.fake).is_empty());
    }
}
