//! Gateway-owned model receipts for route-bound reminder callbacks.
use std::{path::Path, sync::Arc};

use duduclaw_agent::registry::AgentRegistry;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::RwLock;

use crate::{
    channel_reply::ReplyContext,
    channel_routes::{self, InboundRoute, LiveTransportCheck},
    cron_scheduler::routed::{self, ExecutionIdentity},
    recipient_guard::origin::{OriginProof, verify_scheduled_route},
    reminder_scheduler::{AUTONOMY_PAUSED, Reminder, pending_scheduled_delivery, reminder_autonomy_check},
    session::scheduled_delivery::{self, Delivery},
};

pub(crate) const SCHEMA: &str =
    include_str!("../../duduclaw-import/src/session-routed-reminder-callback-v189.sql");
const MAX_BODY_BYTES: usize = 32_768;
const MAX_STAGED_BYTES: i64 = 32 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Claim {
    Run,
    Deferred,
    InFlight,
    Ready(String),
    Sent,
    Review,
}

struct Occurrence {
    id: String,
    payload_hash: String,
    origin: OriginProof,
    route: InboundRoute,
    execution: ExecutionIdentity,
}

impl Occurrence {
    fn new(
        reminder: &Reminder,
        payload_hash: &str,
        origin: OriginProof,
        route: InboundRoute,
    ) -> Self {
        let run = crate::channel_ingress::digest(&[
            "routed-reminder-callback-v1",
            &reminder.id,
            payload_hash,
            &origin.id,
            &origin.session,
            &origin.generation,
            &route.owner_digest(),
        ]);
        Self {
            id: reminder.id.clone(),
            payload_hash: payload_hash.into(),
            origin,
            route,
            execution: ExecutionIdentity {
                session: format!("routed-reminder:{run}"),
                run,
            },
        }
    }

    fn claim(&self, db: &Connection) -> rusqlite::Result<Claim> {
        let (id, proof, hash) = (&self.id, &self.origin.id, &self.payload_hash);
        let existing = db.query_row(
            "SELECT proof,payload_hash,origin_session,origin_generation,execution_session,run_key,state,body
             FROM routed_reminder_callbacks_v1 WHERE reminder_id=?1",
            [id],
            |row| Ok((
                row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?,
                row.get::<_, String>(6)?, row.get::<_, Option<String>>(7)?,
            )),
        ).optional()?;
        if let Some((saved_proof, saved_hash, session, generation, execution, run, state, body)) =
            existing
        {
            if &saved_proof != proof
                || &saved_hash != hash
                || session != self.origin.session
                || generation != self.origin.generation
                || execution != self.execution.session
                || run != self.execution.run
            {
                return Ok(Claim::Review);
            }
            return Ok(match (state.as_str(), body) {
                ("ready", Some(body)) => Claim::Ready(body),
                ("sent", _) => Claim::Sent,
                // A crashed or parallel model invocation is never reclaimed.
                ("running", _) => Claim::InFlight,
                _ => Claim::Review,
            });
        }

        let inserted = db.execute(
            "INSERT INTO routed_reminder_callbacks_v1(
                reminder_id,proof,payload_hash,origin_session,origin_generation,execution_session,run_key,state
             ) SELECT ?1,?2,?3,?4,?5,?6,?7,'running'
             WHERE (SELECT COUNT(*) FROM routed_reminder_callbacks_v1)<50000 ON CONFLICT DO NOTHING",
            params![id, proof, hash, self.origin.session, self.origin.generation,
                self.execution.session, self.execution.run],
        )?;
        Ok(if inserted == 1 {
            Claim::Run
        } else {
            Claim::Review
        })
    }

    fn stage(&self, db: &Connection, body: &str) -> rusqlite::Result<bool> {
        Ok(db.execute(
            "UPDATE routed_reminder_callbacks_v1 SET state='ready',body=?2
             WHERE reminder_id=?1 AND run_key=?3 AND state='running'
             AND (SELECT COALESCE(SUM(length(CAST(body AS BLOB))),0)
                  FROM routed_reminder_callbacks_v1) + ?4 <= ?5",
            params![
                self.id,
                body,
                self.execution.run,
                body.len() as i64,
                MAX_STAGED_BYTES
            ],
        )? == 1)
    }

    async fn local<T>(
        self: &Arc<Self>,
        ctx: &Arc<ReplyContext>,
        effect: impl FnOnce(&Occurrence, &Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String>
    where
        T: Send + 'static,
    {
        let home = ctx.home_dir.clone();
        let source = self.clone();
        tokio::task::spawn_blocking(move || {
            if !pending_scheduled_delivery(&home, &source.id, &source.payload_hash) {
                return Err("Reminder occurrence changed".into());
            }
            let (origin, route) = verify_scheduled_route(
                &home,
                &source.origin.agent,
                &source.origin.recipient,
                Some(&source.origin.id),
            )
            .map_err(|error| error.to_string())?;
            if origin != source.origin || route.owner_digest() != source.route.owner_digest() {
                return Err("Reminder route changed".into());
            }
            let mut conn = crate::session_origin::store::open_existing_sessions(
                &home,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
            conn.pragma_update(None, "synchronous", "FULL")
                .map_err(|e| e.to_string())?;
            channel_routes::commit_local(&home, &route, || {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| e.to_string())?;
                let matches = crate::session_origin::store::inbound_identity(&tx, &origin.session)
                    .map_err(|e| e.to_string())?
                    .is_some_and(|(agent, generation, owner)| {
                        agent == origin.agent
                            && generation == origin.generation
                            && owner.as_deref() == Some(route.owner_digest().as_str())
                    });
                if !matches {
                    return Err("Reminder session changed".into());
                }
                let value = effect(&source, &tx).map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                Ok(value)
            })
        })
        .await
        .map_err(|_| "Reminder receipt worker unavailable".to_owned())?
    }

    async fn close(
        self: &Arc<Self>,
        ctx: &Arc<ReplyContext>,
        state: &'static str,
        previous: &'static str,
    ) -> Result<(), String> {
        self.local(ctx, move |row, db| {
            db.execute(
                "UPDATE routed_reminder_callbacks_v1 SET state=?2,body=NULL
                 WHERE reminder_id=?1 AND run_key=?3 AND state=?4",
                params![row.id, state, row.execution.run, previous],
            )
        })
        .await
        .map(|_| ())
    }
}

struct BeforeModel {
    home: std::path::PathBuf,
    source: Arc<Occurrence>,
    target: crate::googlechat::RoutedTakeoverNotice,
    authority: duduclaw_mcp_boundary::io_authority::CapturedAuthority,
}

#[async_trait::async_trait]
impl LiveTransportCheck for BeforeModel {
    async fn valid(&self) -> bool {
        let home = self.home.clone();
        let source = self.source.clone();
        let running = tokio::task::spawn_blocking(move || {
            if !pending_scheduled_delivery(&home, &source.id, &source.payload_hash) {
                return false;
            }
            let matches_source = verify_scheduled_route(
                &home, &source.origin.agent, &source.origin.recipient, Some(&source.origin.id),
            ).is_ok_and(|(origin, route)| {
                origin == source.origin && route.owner_digest() == source.route.owner_digest()
            });
            if !matches_source {
                return false;
            }
            crate::session_origin::store::open_existing_sessions(
                &home,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ).is_ok_and(|db| db.query_row(
                "SELECT EXISTS(SELECT 1 FROM routed_reminder_callbacks_v1
                 WHERE reminder_id=?1 AND run_key=?2 AND state='running')",
                params![source.id, source.execution.run],
                |r| r.get(0),
            ).unwrap_or(false))
        }).await.unwrap_or(false);
        running && self.target.still_valid().await && self.authority.verify().is_ok()
    }
}

async fn run_callback(
    ctx: &Arc<ReplyContext>,
    registry: &Arc<RwLock<AgentRegistry>>,
    reminder: &Reminder,
    source: &Arc<Occurrence>,
) -> Result<Claim, String> {
    let home = &ctx.home_dir;
    let principal = reminder.on_behalf_of.as_deref();
    let agent = &reminder.agent_id;
    if crate::recipient_guard::scheduled_agent(registry, agent).await? != *agent {
        return Err("Reminder employee changed".into());
    }
    match reminder_autonomy_check(home, registry, reminder).await {
        Ok(effective) if effective == *agent => {},
        Ok(_) => return Err("Reminder employee changed".into()),
        Err(error) if error.starts_with(AUTONOMY_PAUSED) => return Ok(Claim::Deferred),
        Err(error) => return Err(error),
    }
    if crate::task_sandbox::sandbox_enabled_in_registry(registry, agent).await {
        return Err("This routed callback cannot run in the employee sandbox".into());
    }
    if crate::runtime_readiness::isolation_active() {
        let (home, target, principal) =
            (home.clone(), agent.clone(), reminder.on_behalf_of.clone());
        let refusal = tokio::task::spawn_blocking(move || {
            crate::personal_visibility::fire_time_refusal(
                &home,
                true,
                &[principal.as_deref()],
                None,
                &target,
            )
        })
        .await
        .unwrap_or(Some(crate::personal_visibility::OWNERSHIP_UNAVAILABLE));
        if let Some(reason) = refusal {
            return Err(reason.to_owned());
        }
    }
    if crate::on_behalf_of::access::requires_main_restriction(home, principal)? {
        let registry = registry.read().await;
        let employee = registry.get(agent).ok_or("Reminder employee unavailable")?;
        crate::on_behalf_of::access::check_loaded_main_target(home, principal, employee).await?;
    }
    let prompt = reminder
        .prompt
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or("Reminder callback prompt unavailable")?;
    if duduclaw_security::input_guard::scan_input(
        prompt,
        duduclaw_security::input_guard::DEFAULT_BLOCK_THRESHOLD,
    )
    .blocked
    {
        return Err("Reminder callback prompt refused".into());
    }

    let claim = source.local(ctx, Occurrence::claim).await?;
    if claim != Claim::Run {
        return Ok(claim);
    }

    let generated = async {
        let target = crate::googlechat::prepare_scheduled_route_delivery(
            ctx,
            &source.route,
            &source.origin.generation,
        )
        .await
        .ok_or("Reminder callback route changed")?;
        let check = Arc::new(BeforeModel {
            home: home.clone(),
            source: source.clone(),
            target,
            authority: duduclaw_mcp_boundary::io_authority::capture(),
        });
        if reminder_autonomy_check(home, registry, reminder).await? != *agent || !check.valid().await {
            return Err("Reminder callback authority changed".to_owned());
        }
        let prompt = format!("[Reminder Callback: {}] {prompt}", reminder.id);
        let body = crate::autonomous_runtime::scope_with_handoff_check(
            home,
            agent,
            check,
            routed::scope_reminder_execution(
                source.execution.clone(),
                crate::process_group::with_class(
                    duduclaw_core::execution_gate::ExecutionClass::Reminder,
                    crate::claude_runner::call_claude_for_agent_with_type(
                        home,
                        registry,
                        agent,
                        &prompt,
                        crate::cost_telemetry::RequestType::Cron,
                    ),
                ),
            ),
        )
        .await
        .map_err(|_| "Reminder callback model did not produce a confirmed result".to_owned())?;
        duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
        if body.trim().is_empty()
            || body.len() > MAX_BODY_BYTES
            || body.contains(crate::office_docs::DELIVER_MARKER)
        {
            return Err(
                "Reminder callback output is unavailable or outside text delivery bounds".into(),
            );
        }
        let persisted = body.clone();
        if !source
            .local(ctx, move |row, db| row.stage(db, &persisted))
            .await?
        {
            return Err("Reminder callback result could not be staged".into());
        }
        Ok(Claim::Ready(body))
    }
    .await;
    if generated.is_err() {
        let _ = source.close(ctx, "review", "running").await;
    }
    generated
}

pub(crate) async fn deliver(
    ctx: &Arc<ReplyContext>,
    registry: &Arc<RwLock<AgentRegistry>>,
    semaphore: &Arc<tokio::sync::Semaphore>,
    reminder: &Reminder,
    payload_hash: &str,
    origin: OriginProof,
    route: InboundRoute,
) -> Result<Delivery, String> {
    let home = &ctx.home_dir;
    if !crate::session::routed_takeover::allows_ordinary(home, &route).await {
        return Ok(Delivery::RetryBeforeSend);
    }
    let source = Arc::new(Occurrence::new(reminder, payload_hash, origin, route));
    let principal = crate::on_behalf_of::from_stored(
        home,
        reminder.on_behalf_of.as_deref(),
        &reminder.agent_id,
        "reminder",
    );
    let material = crate::isolation_background::material::reminder(reminder);
    crate::on_behalf_of::scope_first(
        principal,
        crate::isolation_background::scope_record(
            home,
            "reminder",
            &reminder.id,
            &reminder.agent_id,
            reminder.on_behalf_of.as_deref(),
            &material,
            crate::autonomous_runtime::scope(home, &reminder.agent_id, &[], async {
                if crate::isolation_background::approval_pending() {
                    return Ok(Delivery::RetryBeforeSend);
                }
                if let Some(reason) = crate::isolation_background::refusal_reason() {
                    return Err(reason.to_owned());
                }
                let body = match run_callback(ctx, registry, reminder, &source).await? {
                    Claim::Ready(body) => body,
                    Claim::Deferred => return Ok(Delivery::RetryBeforeSend),
                    Claim::Sent => return Ok(Delivery::Sent),
                    Claim::InFlight => return Ok(Delivery::ReceiptPending),
                    Claim::Review => return Ok(Delivery::Review),
                    Claim::Run => return Err("Reminder callback has no staged result".into()),
                };
                let _permit = semaphore
                    .acquire()
                    .await
                    .map_err(|_| "Reminder delivery queue closed")?;
                let delivered = scheduled_delivery::send_googlechat_reminder(
                    ctx,
                    source.origin.clone(),
                    &source.route,
                    &source.id,
                    &source.payload_hash,
                    &body,
                    crate::reminder_scheduler::ReminderMode::AgentCallback,
                )
                .await?;
                match &delivered {
                    Delivery::Sent => source.close(ctx, "sent", "ready").await?,
                    Delivery::Review => source.close(ctx, "review", "ready").await?,
                    _ => {}
                }
                Ok(delivered)
            }),
        ),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_channels::{e2e_gchat_tests as chat, e2e_tests};

    #[tokio::test]
    async fn routed_callback_reopen_preserves_one_claim_and_original_output() {
        let home = tempfile::tempdir().unwrap();
        let app = "callback-fixture@example.test";
        let address = "googlechat:spaces/CALLBACK";
        let agent = "worker";
        let sender = "users/42";
        let fake = chat::start_fake().await;
        let account = chat::service_account(&fake, app);
        crate::trigger_route::tests::write_agent(
            &home.path().join("agents"),
            agent,
            agent,
            "",
            "specialist",
            &chat::googlechat_section(home.path(), "111111111", &account),
        );
        chat::install_googlechat_routes(home.path(), &[(app, address, agent)]);
        let ctx = e2e_tests::reply_ctx(home.path()).await;
        let route = channel_routes::admit(&ctx, "googlechat", app, address, sender)
            .await
            .unwrap();
        let origin = OriginProof {
            id: "callback-proof".into(),
            agent: agent.into(),
            recipient: "googlechat:spaces/CALLBACK".into(),
            user_id: route.scoped_takeover_person().into(),
            channel: "googlechat".into(),
            channel_user_id: sender.into(),
            session: route.session_id().into(),
            generation: "first-generation".into(),
            minted_at: 0,
        };
        let reminder: Reminder = serde_json::from_value(serde_json::json!({
            "id": "callback-occurrence", "agent_id": agent, "trigger_at": chrono::Utc::now(),
            "channel": "googlechat", "chat_id": "spaces/CALLBACK", "mode": "agent_callback",
            "prompt": "fixture text", "isolation_bound": true,
        }))
        .unwrap();
        let occurrence = Occurrence::new(&reminder, "original-hash", origin.clone(), route.clone());
        let path = home.path().join("callback-receipts-fixture.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        assert_eq!(occurrence.claim(&db).unwrap(), Claim::Run);
        drop(db);

        let db = Connection::open(&path).unwrap();
        assert_eq!(occurrence.claim(&db).unwrap(), Claim::InFlight);
        let changed = Occurrence::new(&reminder, "changed-hash", origin.clone(), route.clone());
        assert_eq!(changed.claim(&db).unwrap(), Claim::Review);
        let mut other = reminder.clone();
        other.id = "another-occurrence".into();
        let reused_proof = Occurrence::new(&other, "original-hash", origin, route);
        assert_eq!(reused_proof.claim(&db).unwrap(), Claim::Review);
        assert!(occurrence.stage(&db, "first output").unwrap());
        assert!(!occurrence.stage(&db, "replacement output").unwrap());
        drop(db);

        let db = Connection::open(&path).unwrap();
        assert_eq!(
            occurrence.claim(&db).unwrap(),
            Claim::Ready("first output".into())
        );
        assert!(routed::is_routed_run_session(&occurrence.execution.session));
        routed::scope_reminder_execution(occurrence.execution.clone(), async {
            assert_eq!(
                routed::current_execution().unwrap().run,
                occurrence.execution.run
            );
        })
        .await;
        assert!(routed::current_execution().is_none());
    }
}
