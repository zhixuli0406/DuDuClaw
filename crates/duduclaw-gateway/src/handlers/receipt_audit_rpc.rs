//! Dashboard-only Google Chat ledger receipt grants and confirmed reads.
use std::{cell::RefCell, future::Future, path::Path};

use duduclaw_auth::{AccessLevel, acl::ContextOrigin};
use rusqlite::{OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{MethodHandler, UserContext, WsFrame};
use crate::{
    channel_routes::{self, InboundRoute},
    conversation_ledger::route::{RECEIPT_DB, RECEIPT_DIRECTORY},
    fs_safe::sqlite::{self, Access},
    session_origin::store::{inbound_identity, open_existing_sessions},
};

const DENIED: &str = "Receipt audit unavailable for this route";
const SET: &str = "conversation_receipts.audit_grant.set";
pub(crate) const GET: &str = "conversation_receipts.get";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    account: String,
    space: String,
    thread: String,
    sender: String,
}

impl Target {
    fn conversation(&self) -> Result<String, String> {
        let address = format!("googlechat:{}:thread:{}", self.space, self.thread);
        if crate::googlechat_conversation::space_from_session(&address) != Some(self.space.as_str())
            || crate::googlechat_conversation::thread_from_session(&address)
                != Some(self.thread.as_str())
        {
            return Err(DENIED.into());
        }
        Ok(address)
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Grant {
        route: Target,
        auditor: String,
        expires_at: chrono::DateTime<chrono::Utc>,
    },
    Revoke {
        route: Target,
        auditor: String,
    },
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    route: Target,
    request_id: String,
}

enum Request {
    Change(Change),
    Read(Read),
}

impl Request {
    fn parse(method: &str, params: Value) -> Result<Self, String> {
        match method {
            SET => serde_json::from_value(params).map(Self::Change),
            GET => serde_json::from_value(params).map(Self::Read),
            _ => return Err(DENIED.into()),
        }
        .map_err(|_| DENIED.into())
    }

    fn target(&self) -> &Target {
        match self {
            Self::Change(Change::Grant { route, .. } | Change::Revoke { route, .. })
            | Self::Read(Read { route, .. }) => route,
        }
    }
}

fn current_admin(home: &Path, caller: &UserContext) -> Result<UserContext, String> {
    let live = crate::review_evidence::audience::fresh_dashboard_context(home, caller)?;
    if live.is_admin() && !live.must_change_password {
        Ok(live)
    } else {
        Err(DENIED.into())
    }
}

fn receipt_db(home: &Path, access: Access) -> Result<sqlite::Connection, String> {
    let path = sqlite::database_path(&home.join(RECEIPT_DIRECTORY), RECEIPT_DB);
    sqlite::open_existing(path.parent().ok_or(DENIED)?, RECEIPT_DB, access)
}

fn with_current_route<T>(
    home: &Path,
    route: &InboundRoute,
    target: &Target,
    caller: &UserContext,
    access_expiry: u64,
    operation: impl FnOnce(&UserContext, &str, &str) -> Result<T, String>,
) -> Result<T, String> {
    // This fence serializes route/identity changes and all grant mutations.
    // Pin the existing session row under the same lock order as local
    // publication. Neither fence is held across any provider I/O.
    channel_routes::commit_local(home, route, || {
        let live = current_admin(home, caller)?;
        if !live.has_agent_access(route.agent(), AccessLevel::Viewer) {
            return Err(DENIED.into());
        }
        // A restored route/session database can contain an earlier generation.
        // The host-local authority epoch advances independently of restore.
        let authority_epoch = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home)
            .epoch()
            .map_err(|_| DENIED)?;
        crate::product_policy::require_channel(home, "googlechat")
            .map_err(|_| DENIED.to_string())?;
        let users = crate::decision_notify::open_user_db_read_only(home)?.ok_or(DENIED)?;
        if !users.matches_googlechat_dm(
            route.scoped_takeover_person(),
            &target.account,
            &target.space,
            &target.sender,
        )? {
            return Err(DENIED.into());
        }

        let mut sessions = open_existing_sessions(home, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = sessions
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DENIED)?;
        let (agent, generation, owner) = inbound_identity(&tx, &route.session_id())
            .map_err(|_| DENIED)?
            .ok_or(DENIED)?;
        if agent != route.agent() || owner.as_deref() != Some(route.owner_digest().as_str()) {
            return Err(DENIED.into());
        }
        if access_expiry <= chrono::Utc::now().timestamp().max(0) as u64 {
            return Err(DENIED.into());
        }
        operation(&live, &generation, &authority_epoch)
    })
}

fn change(
    home: &Path,
    route: &InboundRoute,
    actor: &UserContext,
    generation: &str,
    authority_epoch: &str,
    change: &Change,
) -> Result<Value, String> {
    let session = route.session_id();
    let owner = route.owner_digest();
    match change {
        Change::Grant {
            auditor,
            expires_at,
            ..
        } => {
            let expires = expires_at.timestamp_millis();
            if expires <= chrono::Utc::now().timestamp_millis() || auditor == "system" {
                return Err(DENIED.into());
            }
            let recipient =
                crate::review_evidence::audience::trusted_dashboard_principal(home, auditor)?;
            if !recipient.is_admin()
                || recipient.must_change_password
                || !recipient.has_agent_access(route.agent(), AccessLevel::Viewer)
            {
                return Err(DENIED.into());
            }

            let mut db = sqlite::open(&home.join(RECEIPT_DIRECTORY), RECEIPT_DB)?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DENIED)?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS googlechat_ledger_audit_grants_v1 (
                    session_id TEXT NOT NULL,
                    route_owner TEXT NOT NULL,
                    auditor TEXT NOT NULL,
                    route_stamp TEXT NOT NULL,
                    generation TEXT NOT NULL,
                    credential_epoch TEXT NOT NULL,
                    authority_epoch TEXT NOT NULL,
                    expires_ms INTEGER NOT NULL,
                    changed_by TEXT NOT NULL,
                    revoked INTEGER NOT NULL CHECK (revoked IN (0,1)),
                    grant_revision TEXT,
                    PRIMARY KEY (session_id, route_owner, auditor)
                )",
            )
            .map_err(|_| DENIED)?;
            if !has_grant_revision(&tx)? {
                tx.execute_batch(
                    "ALTER TABLE googlechat_ledger_audit_grants_v1 ADD COLUMN grant_revision TEXT",
                )
                .map_err(|_| DENIED)?;
            }
            tx.execute(
                "INSERT INTO googlechat_ledger_audit_grants_v1
                    (session_id,route_owner,auditor,route_stamp,generation,
                     credential_epoch,authority_epoch,expires_ms,changed_by,revoked,grant_revision)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,0,?10)
                 ON CONFLICT (session_id,route_owner,auditor) DO UPDATE SET
                    route_stamp=excluded.route_stamp, generation=excluded.generation,
                    credential_epoch=excluded.credential_epoch, authority_epoch=excluded.authority_epoch,
                    expires_ms=excluded.expires_ms,
                    changed_by=excluded.changed_by, revoked=0, grant_revision=excluded.grant_revision",
                params![
                    session,
                    owner,
                    auditor,
                    route.stamp(),
                    generation,
                    recipient.credential_epoch.to_string(),
                    authority_epoch,
                    expires,
                    actor.user_id,
                    uuid::Uuid::new_v4().to_string()
                ],
            )
            .map_err(|_| DENIED)?;
            tx.commit().map_err(|_| DENIED)?;
        }
        Change::Revoke { auditor, .. } => {
            let db = receipt_db(home, Access::ReadWrite)?;
            db.execute(
                "UPDATE googlechat_ledger_audit_grants_v1 SET revoked=1, changed_by=?4
                 WHERE session_id=?1 AND route_owner=?2 AND auditor=?3",
                params![session, owner, auditor, actor.user_id],
            )
            .map_err(|_| DENIED)?;
        }
    }
    Ok(json!({"ok": true}))
}

// Old grants have no revision. A reissue, including after revocation,
// always gives the replacement a fresh identity. The read path does not migrate.
fn has_grant_revision(db: &rusqlite::Connection) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('googlechat_ledger_audit_grants_v1')
            WHERE name='grant_revision')",
        [],
        |row| row.get(0),
    )
    .map_err(|_| DENIED.into())
}

struct Confirmation {
    payload: Value,
    grant_revision: Option<String>,
    expires_ms: i64,
}

pub(crate) struct QueuedReceipt {
    route: InboundRoute,
    request: Read,
    user: String,
    session: String,
    access_expiry: u64,
    credential_epoch: u64,
    generation: String,
    authority_epoch: String,
    grant_revision: Option<String>,
    expires_ms: i64,
}

tokio::task_local! {
    static RECEIPT_HANDOFF: RefCell<Option<Box<QueuedReceipt>>>;
}

pub(crate) async fn queue_receipt(
    call: impl Future<Output = WsFrame>,
) -> (WsFrame, Option<Box<QueuedReceipt>>) {
    RECEIPT_HANDOFF
        .scope(RefCell::new(None), async {
            let response = call.await;
            if matches!(&response, WsFrame::Response { ok: true, .. }) {
                let pending = RECEIPT_HANDOFF.with(|slot| slot.borrow_mut().take());
                // No successful receipt body is retained in the RPC queue.
                (WsFrame::error_response("", DENIED), pending)
            } else {
                (response, None)
            }
        })
        .await
}

impl QueuedReceipt {
    /// The caller must already have a ready, unbuffered socket sink. Only the
    /// synchronous submission runs inside the authorization fence.
    pub(crate) fn submit_at_handoff(
        self: Box<Self>,
        home: &Path,
        caller: &UserContext,
        session: Option<&(String, String)>,
        access_expiry: Option<u64>,
        id: &str,
        mut submit: impl FnMut(String) -> Result<(), ()>,
    ) -> Result<(), ()> {
        if caller.origin != ContextOrigin::DashboardSession
            || caller.member_key_id.is_some()
            || caller.user_id != self.user
            || caller.credential_epoch != self.credential_epoch
            || !session
                .is_some_and(|(user, session)| user == &self.user && session == &self.session)
            || access_expiry != Some(self.access_expiry)
        {
            return submit(denial_text(id)?);
        }
        let result = with_current_route(
            home,
            &self.route,
            &self.request.route,
            caller,
            self.access_expiry,
            |live, generation, authority_epoch| {
                if generation != self.generation
                    || authority_epoch != self.authority_epoch
                    || live.credential_epoch != self.credential_epoch
                {
                    return Err(DENIED.into());
                }
                let users = crate::decision_notify::open_user_db_read_only(home)?.ok_or(DENIED)?;
                if !users
                    .remember_session_valid(
                        Some(&self.session),
                        &self.user,
                        chrono::Utc::now().timestamp(),
                    )
                    .unwrap_or(false)
                {
                    return Err(DENIED.into());
                }
                let value = confirmed(
                    home,
                    &self.route,
                    live,
                    generation,
                    authority_epoch,
                    &self.request,
                )?;
                if value.grant_revision != self.grant_revision
                    || value.expires_ms != self.expires_ms
                {
                    return Err(DENIED.into());
                }
                let text = serde_json::to_string(&WsFrame::ok_response(id, value.payload))
                    .map_err(|_| DENIED)?;
                // The grant and route fence still protects this submission.
                // Read the clock only after serialization, with the raw sink
                // already ready. The success text never escapes on expiry.
                Ok(submit_serialized_receipt(
                    text,
                    id,
                    self.access_expiry,
                    self.expires_ms,
                    chrono::Utc::now,
                    &mut submit,
                ))
            },
        );
        match result {
            Ok(submitted) => submitted,
            Err(_) => submit(denial_text(id)?),
        }
    }
}

fn denial_text(id: &str) -> Result<String, ()> {
    serde_json::to_string(&WsFrame::error_response(id, DENIED)).map_err(|_| ())
}

fn submit_serialized_receipt(
    text: String,
    id: &str,
    login_expiry: u64,
    grant_expiry_ms: i64,
    clock: impl FnOnce() -> chrono::DateTime<chrono::Utc>,
    submit: &mut impl FnMut(String) -> Result<(), ()>,
) -> Result<(), ()> {
    let now = clock();
    if now.timestamp().max(0) as u64 >= login_expiry || now.timestamp_millis() >= grant_expiry_ms {
        return submit(denial_text(id)?);
    }
    submit(text)
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use chrono::DateTime;

    #[test]
    fn final_clock_rejects_serialized_receipt_at_either_deadline() {
        let epoch = 1_800_000_000_u64;
        let epoch_ms = (epoch as i64) * 1000;
        let id = "receipt-rpc";
        let encoded = serde_json::to_string(&WsFrame::ok_response(
            id,
            json!({
                "request_id": "offline-receipt", "delivery": {"status": "confirmed"}
            }),
        ))
        .unwrap();
        for (login, grant, now, allowed) in [
            (epoch + 1, epoch_ms + 2000, epoch_ms + 999, true),
            (epoch + 1, epoch_ms + 2000, epoch_ms + 1000, false),
            (epoch + 2, epoch_ms + 1001, epoch_ms + 1000, true),
            (epoch + 2, epoch_ms + 1001, epoch_ms + 1001, false),
        ] {
            let mut sent = Vec::new();
            submit_serialized_receipt(
                encoded.clone(),
                id,
                login,
                grant,
                || DateTime::from_timestamp_millis(now).unwrap(),
                &mut |wire| {
                    sent.push(wire);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(sent.len(), 1);
            if allowed {
                assert_eq!(sent[0], encoded);
            } else {
                assert_eq!(sent[0], denial_text(id).unwrap());
                assert!(!sent[0].contains("offline-receipt"));
            }
        }
    }
}

fn confirmed(
    home: &Path,
    route: &InboundRoute,
    actor: &UserContext,
    generation: &str,
    authority_epoch: &str,
    request: &Read,
) -> Result<Confirmation, String> {
    let db = receipt_db(home, Access::ReadOnly)?;
    // Match the current admission and the exact persisted auditor grant in
    // the same query as the receipt. NULL represents an unknown outcome.
    let revision = if has_grant_revision(&db)? {
        "g.grant_revision"
    } else {
        "NULL"
    };
    let (request_id, provider_receipt, grant_revision, expires_ms) = db
        .query_row(
            &format!("SELECT r.request_id,r.provider_receipt,{revision},g.expires_ms FROM googlechat_ledger_receipts_v1 r
         JOIN googlechat_ledger_audit_grants_v1 g
           ON g.session_id=r.session_id AND g.route_owner=r.route_owner
          AND g.route_stamp=r.route_stamp AND g.generation=r.generation
         WHERE r.request_id=?1 AND r.session_id=?2 AND r.route_owner=?3
           AND r.route_stamp=?4 AND r.generation=?5 AND g.auditor=?6
           AND g.credential_epoch=?7 AND g.authority_epoch=?8 AND g.revoked=0 AND g.expires_ms>?9
           AND r.provider_receipt IS NOT NULL AND length(r.provider_receipt)>0"),
            params![
                request.request_id,
                route.session_id(),
                route.owner_digest(),
                route.stamp(),
                generation,
                actor.user_id,
                actor.credential_epoch.to_string(),
                authority_epoch,
                chrono::Utc::now().timestamp_millis()
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, i64>(3)?)),
        )
        .optional()
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    if !crate::googlechat_inbox::parse_message_resource_name(&provider_receipt)
        .is_some_and(|(space, _)| request.route.space == format!("spaces/{space}"))
    {
        return Err(DENIED.into());
    }
    Ok(Confirmation {
        payload: json!({"request_id": request_id,
            "delivery": {"status": "confirmed", "provider_receipt": provider_receipt}}),
        grant_revision,
        expires_ms,
    })
}

impl MethodHandler {
    pub(super) async fn handle_receipt_audit(
        &self,
        method: &str,
        params: Value,
        caller: &UserContext,
    ) -> WsFrame {
        let result: Result<(Value, Option<Box<QueuedReceipt>>), String> = async {
            // A legacy Admin token, member key or fallback context cannot
            // administer grants or stand in for a human auditor.
            if caller.user_id == "system"
                || caller.origin != ContextOrigin::DashboardSession
                || caller.member_key_id.is_some()
                || !caller.is_admin()
            {
                return Err(DENIED.into());
            }
            let session = crate::google_personal::session_for(&caller.user_id)?;
            let access_expiry = crate::mfa::ACCESS_EXPIRY
                .try_with(|expiry| *expiry)
                .ok()
                .flatten()
                .ok_or(DENIED)?;
            let request = Request::parse(method, params)?;
            let ctx = self.reply_ctx.read().await.clone().ok_or(DENIED)?;
            let target = request.target();
            let address = target.conversation()?;
            let route = channel_routes::admit(
                &ctx,
                "googlechat",
                &target.account,
                &address,
                &target.sender,
            )
            .await
            .ok_or(DENIED)?;
            let home = self.home_dir.clone();
            let caller = caller.clone();
            tokio::task::spawn_blocking(move || {
                with_current_route(
                    &home,
                    &route,
                    request.target(),
                    &caller,
                    access_expiry,
                    |live, generation, authority_epoch| match &request {
                        Request::Change(update) => {
                            change(&home, &route, live, generation, authority_epoch, update)
                                .map(|value| (value, None))
                        }
                        Request::Read(read) => {
                            let value =
                                confirmed(&home, &route, live, generation, authority_epoch, read)?;
                            let pending = Box::new(QueuedReceipt {
                                route: route.clone(),
                                request: read.clone(),
                                user: live.user_id.clone(),
                                session,
                                access_expiry,
                                credential_epoch: live.credential_epoch,
                                generation: generation.into(),
                                authority_epoch: authority_epoch.into(),
                                grant_revision: value.grant_revision,
                                expires_ms: value.expires_ms,
                            });
                            Ok((value.payload, Some(pending)))
                        }
                    },
                )
            })
            .await
            .map_err(|_| DENIED)?
        }
        .await;
        match result {
            Ok((value, pending)) => {
                let _ = RECEIPT_HANDOFF.try_with(|slot| *slot.borrow_mut() = pending);
                WsFrame::ok_response("", value)
            }
            Err(_) => WsFrame::error_response("", DENIED),
        }
    }
}
