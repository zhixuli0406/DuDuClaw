//! Dashboard-only member Inbox. Dispatch binds the viewer to a live session;
//! each operation checks current installation, account and source authority.
use super::*;
use crate::member_notifications::{self as store, Source, Target};
use crate::webchat::access::{TargetPolicy, authorize_resume_target};
use duduclaw_auth::{User, UserStatus, acl::ContextOrigin};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use std::fs::File;

const UNAVAILABLE: &str = "member notification unavailable";
const INVALID: &str = "invalid member notification parameters";
const FORBIDDEN: &str = "member notifications require a dashboard session";
const ADMIN_REQUIRED: &str = "member notification administration requires an admin";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    recipient_id: String,
    source_agent: String,
    event_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    include_id: Option<String>,
    before_id: Option<String>,
}

impl List {
    fn candidates(
        &self,
        conn: &Connection,
        target: &Target<'_>,
    ) -> rusqlite::Result<(Vec<store::Row>, Option<String>)> {
        store::list(
            conn,
            target,
            self.before_id.as_deref(),
            self.include_id.as_deref(),
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ById {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    id: String,
    read: bool,
}

enum Request {
    Send(Send),
    List(List),
    Open(ById),
    Read(Read),
    Cancel(ById),
}

fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id)
        .is_ok_and(|parsed| parsed.get_version_num() == 4 && parsed.to_string() == id)
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, &'static str> {
    serde_json::from_value(params).map_err(|_| INVALID)
}

impl Request {
    fn parse(method: &str, params: Value) -> Result<Self, &'static str> {
        match method {
            "member_notifications.send" => {
                let send: Send = parse(params)?;
                if !valid_id(&send.recipient_id)
                    || !valid_id(&send.event_key)
                    || !duduclaw_core::is_valid_agent_id(&send.source_agent)
                {
                    return Err(INVALID);
                }
                Ok(Self::Send(send))
            }
            "member_notifications.list" => {
                let list: List = parse(params)?;
                if [list.include_id.as_deref(), list.before_id.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|id| !valid_id(id))
                {
                    return Err(INVALID);
                }
                Ok(Self::List(list))
            }
            "member_notifications.open" | "member_notifications.cancel" => {
                let item: ById = parse(params)?;
                if !valid_id(&item.id) {
                    return Err(INVALID);
                }
                if method == "member_notifications.open" {
                    Ok(Self::Open(item))
                } else {
                    Ok(Self::Cancel(item))
                }
            }
            "member_notifications.set_read" => {
                let read: Read = parse(params)?;
                if !valid_id(&read.id) {
                    return Err(INVALID);
                }
                Ok(Self::Read(read))
            }
            _ => Err(INVALID),
        }
    }

    fn requires_admin(&self) -> bool {
        matches!(self, Self::Send(_) | Self::Cancel(_))
    }
}

fn active_account(db: &UserDb, id: &str) -> Result<User, &'static str> {
    db.get_user(id)
        .map_err(|_| UNAVAILABLE)?
        .filter(|u| u.status == UserStatus::Active && !u.must_change_password)
        .ok_or(UNAVAILABLE)
}

fn scoped<'a>(tenant: &'a str, member: &'a User) -> Target<'a> {
    Target {
        tenant,
        recipient: &member.id,
        department: member.department.as_deref(),
    }
}

fn web_source(
    conn: &Connection,
    user: &str,
    agent: &str,
    exact: Option<&Source>,
) -> Result<Option<Source>, &'static str> {
    // Match the stored WebChat origin and full member ID. The existing chat
    // owner tag is an additional consistency check, never identity evidence.
    let stored: Option<(String, String)> = conn.query_row(
        "SELECT s.id,s.created_at FROM sessions s
         WHERE s.origin_kind='webchat_user' AND s.owner_user_id=?1 AND s.agent_id=?2
           AND s.archived_at IS NULL AND s.user_cleared_at IS NULL AND s.archive_reason IS NOT 'user'
           AND (?3 IS NULL OR (s.id=?3 AND s.created_at=?4))
           AND NOT EXISTS(SELECT 1 FROM member_threads t WHERE t.anchor_session=s.id)
         ORDER BY s.last_active DESC,s.id LIMIT 1",
        params![user, agent, exact.map(|s| &s.id), exact.map(|s| &s.generation)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(|_| UNAVAILABLE)?;
    Ok(stored.and_then(|(id, generation)| {
        (crate::webchat::owns_webchat_session(&id, &crate::webchat::webchat_owner_tag(user))
            && !crate::webchat::is_thread_anchor(&id))
        .then(|| Source {
            agent: agent.into(),
            id,
            generation,
        })
    }))
}

fn source_allowed(home: &std::path::Path, user: &str, agent: &str) -> bool {
    crate::isolation_label_stores::check_label_writable(home, agent).is_ok()
        && (!crate::runtime_readiness::isolation_active()
            || crate::personal_visibility::live_personal_owner(home, agent)
                .is_ok_and(|owner| owner.is_none_or(|owner| owner == user)))
}

async fn target_policy(
    rc: &crate::channel_reply::ReplyContext,
    db: Arc<UserDb>,
    user: &str,
    agent: &str,
) -> Option<TargetPolicy> {
    // Adoption rekeys old references to an internal quarantine key.
    if !duduclaw_core::is_valid_agent_id(agent) || rc.registry.read().await.get(agent).is_none() {
        return None;
    }
    authorize_resume_target(rc, db, user, agent).await.ok()
}

/// Fence against account changes and source deletion or replacement using
/// the same users.db → sessions.db ordering as the member-thread RPCs.
/// Account reads use a separate read-only connection inside the lease.
fn transaction<T>(
    users: &UserDb,
    ctx: &UserContext,
    conn: &mut Connection,
    home: &std::path::Path,
    work: impl FnOnce(&Connection) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let deadline = std::time::Instant::now() + duduclaw_auth::ACL_DELIVERY_WAIT;
    let edition = crate::team_edition::snapshot(home).map_err(|_| UNAVAILABLE)?;
    let result = users.with_acl_generation(ctx.acl_generation, || {
        edition
            .with_current(|| {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() || crate::team_edition::is_personal(home) {
                    return Err(UNAVAILABLE);
                }
                conn.busy_timeout(duduclaw_auth::busy_timeout_at_least(remaining))
                    .map_err(|_| UNAVAILABLE)?;
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|_| UNAVAILABLE)?;
                let value = work(&tx)?;
                tx.commit().map_err(|_| UNAVAILABLE)?;
                Ok(value)
            })
            .map_err(|_| UNAVAILABLE)?
    });
    if let Err(error) = conn.busy_timeout(std::time::Duration::from_secs(5)) {
        tracing::warn!(%error, "Member inbox connection timeout restore failed");
    }
    result.map_err(|_| UNAVAILABLE)?
}

pub(crate) struct PushScope<'a> {
    pub tenant: &'a str,
    pub member: &'a str,
    pub session: &'a str,
    pub epoch: u64,
    pub department: Option<&'a str>,
    pub id: &'a str,
    pub expires: i64,
}

/// Admit a device attempt under the same account, source and policy fences as
/// the Inbox projection. The callback performs only bounded local work.
pub(crate) async fn admit_push<T>(
    rc: &crate::channel_reply::ReplyContext,
    users: &Arc<UserDb>,
    scope: &PushScope<'_>,
    claim: impl FnOnce() -> Result<T, &'static str>,
) -> Result<Option<T>, &'static str> {
    let home = &rc.home_dir;
    let reader = UserDb::open_read_only(&home.join("users.db")).map_err(|_| UNAVAILABLE)?;
    let Some(mut ctx) = reader.live_user_context(scope.member).map_err(|_| UNAVAILABLE)? else {
        return Ok(None);
    };
    ctx.origin = ContextOrigin::DashboardSession;
    if ctx.must_change_password || ctx.credential_epoch != scope.epoch {
        return Ok(None);
    }
    let user = active_account(&reader, scope.member)?;
    if user.department.as_deref() != scope.department {
        return Ok(None);
    }
    let target = scoped(scope.tenant, &user);
    let row = {
        let conn = rc.session_manager.acquire().await;
        store::get(&conn, &target, scope.id).map_err(|_| UNAVAILABLE)?
    };
    let Some(row) = row.filter(store::Row::is_webchat_session) else { return Ok(None); };
    let Some(policy) = target_policy(rc, users.clone(), scope.member, &row.source.agent).await else {
        return Ok(None);
    };
    let mut conn = rc.session_manager.acquire().await;
    transaction(users, &ctx, &mut conn, home, |tx| {
        let now = chrono::Utc::now().timestamp();
        if !crate::team_edition::team_grants_enabled(home)
            || reader.isolation_tenant_id().map_err(|_| UNAVAILABLE)? != scope.tenant
            // Direct department and some credential writes do not bump the
            // ACL generation. Read them while their writer is excluded.
            || !reader.get_user(scope.member).map_err(|_| UNAVAILABLE)?.is_some_and(|current|
                current.status == UserStatus::Active && !current.must_change_password
                && current.credential_epoch == scope.epoch && current.department.as_deref() == scope.department)
            || !reader.remember_session_valid(Some(scope.session), scope.member, now)
                .map_err(|_| UNAVAILABLE)?
            || now >= scope.expires
        {
            return Ok(None);
        }
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM member_notifications
             WHERE id=?1 AND tenant_id=?2 AND recipient_id=?3 AND department IS ?4
               AND canceled_at IS NULL AND first_read_at IS NULL)",
            params![scope.id, scope.tenant, scope.member, target.department],
            |row| row.get(0),
        ).map_err(|_| UNAVAILABLE)?;
        if !pending {
            return Ok(None);
        }
        policy.with_current(|| {
            if !source_allowed(home, scope.member, &row.source.agent)
                || crate::history_privacy::mode(home, &ctx, &row.source.agent).is_err()
                || web_source(tx, scope.member, &row.source.agent, Some(&row.source))?.is_none()
            {
                return Ok(None);
            }
            claim().map(Some)
        }).map_err(|_| UNAVAILABLE)?
    })
}

/// A failure rule is visible only to the original live Admin recipient. This
/// reuses the Inbox's exact origin checks; no device credentials reach a rule.
pub(crate) fn delivery_failure_source(
    home: &std::path::Path, reader: &UserDb, scope: &PushScope<'_>,
) -> Result<Option<(String, String)>, &'static str> {
    let now = chrono::Utc::now().timestamp();
    if !crate::team_edition::team_grants_enabled(home) || now >= scope.expires
        || reader.isolation_tenant_id().map_err(|_| UNAVAILABLE)? != scope.tenant
    {
        return Ok(None);
    }
    let Some(mut ctx) = reader.live_user_context(scope.member).map_err(|_| UNAVAILABLE)? else { return Ok(None); };
    ctx.origin = ContextOrigin::DashboardSession;
    if !ctx.is_admin() || ctx.must_change_password || ctx.credential_epoch != scope.epoch
        || !reader.remember_session_valid(Some(scope.session), scope.member, now).map_err(|_| UNAVAILABLE)?
    {
        return Ok(None);
    }
    let Some(user) = reader.get_user(scope.member).map_err(|_| UNAVAILABLE)? else { return Ok(None); };
    if user.status != UserStatus::Active || user.department.as_deref() != scope.department {
        return Ok(None);
    }
    let conn = crate::session_origin::store::open_existing_sessions(home, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| UNAVAILABLE)?;
    let Some(row) = store::get(&conn, &scoped(scope.tenant, &user), scope.id)
        .map_err(|_| UNAVAILABLE)?.filter(store::Row::is_webchat_session)
    else { return Ok(None); };
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM member_notifications
         WHERE id=?1 AND tenant_id=?2 AND recipient_id=?3 AND department IS ?4
           AND producer_kind='dashboard_admin' AND canceled_at IS NULL AND first_read_at IS NULL)",
        params![scope.id, scope.tenant, scope.member, scope.department], |row| row.get(0),
    ).map_err(|_| UNAVAILABLE)?;
    if !pending || !source_allowed(home, scope.member, &row.source.agent)
        || crate::history_privacy::mode(home, &ctx, &row.source.agent).is_err()
        || web_source(&conn, scope.member, &row.source.agent, Some(&row.source))?.is_none()
        || reader.acl_generation().map_err(|_| UNAVAILABLE)? != ctx.acl_generation
    {
        return Ok(None);
    }
    Ok(Some((user.id, row.source.agent)))
}

impl MethodHandler {
    pub(super) async fn handle_member_notifications(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
    ) -> WsFrame {
        match self.member_notifications(method, params, ctx).await {
            Ok(result) => WsFrame::ok_response("", result),
            Err(error) => WsFrame::error_response("", error),
        }
    }

    async fn member_notifications(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
    ) -> Result<Value, &'static str> {
        if ctx.origin != ContextOrigin::DashboardSession
            || ctx.member_key_id.is_some()
            || !valid_id(&ctx.user_id)
        {
            return Err(FORBIDDEN);
        }
        let request = Request::parse(method, params)?;
        if request.requires_admin() && !ctx.is_admin() {
            return Err(ADMIN_REQUIRED);
        }
        let mut contended_config = None;
        let result = self.member_notification_attempt(&request, ctx, &mut contended_config).await;
        let (Err(UNAVAILABLE), Some(lock)) = (&result, contended_config) else {
            return result;
        };

        // The failed attempt has released its database, edition and target guards.
        // Wait for the writer without carrying the shared lease into the new attempt.
        tokio::time::timeout(duduclaw_auth::ACL_DELIVERY_WAIT, async {
            loop {
                match fs2::FileExt::try_lock_shared(&lock) {
                    Ok(()) => break,
                    Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    Err(_) => return Err(UNAVAILABLE),
                }
            }
            drop(lock);
            self.member_notification_attempt(&request, ctx, &mut None).await
        })
        .await
        .unwrap_or(Err(UNAVAILABLE))
    }

    async fn member_notification_attempt(
        &self,
        request: &Request,
        ctx: &UserContext,
        contended_config: &mut Option<File>,
    ) -> Result<Value, &'static str> {
        let users = self.user_db.read().await.clone().ok_or(UNAVAILABLE)?;
        let rc = self.reply_ctx.read().await.clone().ok_or(UNAVAILABLE)?;
        let reader =
            UserDb::open_read_only(&self.home_dir.join("users.db")).map_err(|_| UNAVAILABLE)?;
        let tenant = reader.isolation_tenant_id().map_err(|_| UNAVAILABLE)?;
        let account = active_account(&reader, &ctx.user_id)?;
        let target = scoped(&tenant, &account);
        let mut policies = HashMap::new();
        let send_policies = match request {
            Request::Send(send) => {
                let actor = target_policy(&rc, users.clone(), &ctx.user_id, &send.source_agent)
                    .await
                    .ok_or(UNAVAILABLE)?;
                let recipient =
                    target_policy(&rc, users.clone(), &send.recipient_id, &send.source_agent)
                        .await
                        .ok_or(UNAVAILABLE)?;
                Some((actor, recipient))
            }
            Request::Cancel(_) => None,
            _ => {
                let rows = {
                    let conn = rc.session_manager.acquire().await;
                    match request {
                        Request::List(list) => {
                            list.candidates(&conn, &target).map(|(rows, _)| rows)
                        }
                        Request::Open(item) => store::get(&conn, &target, &item.id)
                            .map(|item| item.into_iter().collect()),
                        Request::Read(item) => store::get(&conn, &target, &item.id)
                            .map(|item| item.into_iter().collect()),
                        _ => unreachable!(),
                    }
                    .map_err(|_| UNAVAILABLE)?
                };
                for row in rows.into_iter().filter(store::Row::is_webchat_session) {
                    if !policies.contains_key(&row.source.agent) {
                        let policy =
                            target_policy(&rc, users.clone(), &ctx.user_id, &row.source.agent)
                                .await;
                        policies.insert(row.source.agent, policy);
                    }
                }
                None
            }
        };
        let mut conn = rc.session_manager.acquire().await;
        transaction(&users, ctx, &mut conn, &self.home_dir, |tx| {
            let account = active_account(&reader, &ctx.user_id)?;
            if !duduclaw_auth::mfa::credential_epoch_matches(
                ctx.credential_epoch,
                account.credential_epoch,
            ) || reader.isolation_tenant_id().map_err(|_| UNAVAILABLE)? != tenant
            {
                return Err(UNAVAILABLE);
            }
            if request.requires_admin() && account.role != UserRole::Admin {
                return Err(ADMIN_REQUIRED);
            }
            let now = chrono::Utc::now().to_rfc3339();
            let target = scoped(&tenant, &account);
            let mut deliver = |row: store::Row, mark_read| -> Result<_, &'static str> {
                let Some(Some(policy)) = policies.get(&row.source.agent) else {
                    return Ok(None);
                };
                let write = || {
                    if !row.is_webchat_session()
                        || !source_allowed(&self.home_dir, &account.id, &row.source.agent)
                        || crate::history_privacy::mode(&self.home_dir, ctx, &row.source.agent)
                            .is_err()
                        || web_source(tx, &account.id, &row.source.agent, Some(&row.source))?
                            .is_none()
                    {
                        return Ok(None);
                    }
                    let source_id = row.source.id.clone();
                    let agent_id = row.source.agent.clone();
                    let item = row
                        .deliver(tx, &target, &now, mark_read)
                        .map_err(|_| UNAVAILABLE)?;
                    Ok(Some((item, source_id, agent_id)))
                };
                if matches!(request, Request::Open(_)) {
                    policy.with_current_observing_config(write, contended_config)
                } else {
                    policy.with_current(write)
                }
                .unwrap_or(Ok(None))
            };

            match request {
                Request::Send(send) => {
                    let recipient = active_account(&reader, &send.recipient_id)?;
                    let recipient_history = reader
                        .live_user_context(&recipient.id)
                        .map_err(|_| UNAVAILABLE)?
                        .ok_or(UNAVAILABLE)?;
                    crate::history_privacy::mode(
                        &self.home_dir,
                        &recipient_history,
                        &send.source_agent,
                    )
                    .map_err(|_| UNAVAILABLE)?;
                    let (actor_policy, recipient_policy) =
                        send_policies.as_ref().ok_or(UNAVAILABLE)?;
                    // The Admin may address a member's shared employee. The
                    // sender receipt never discloses the source ID or content.
                    if !source_allowed(&self.home_dir, &ctx.user_id, &send.source_agent)
                        || !source_allowed(&self.home_dir, &recipient.id, &send.source_agent)
                    {
                        return Err(UNAVAILABLE);
                    }
                    let receipt = actor_policy
                        .with_current(|| {
                            recipient_policy.with_current(|| {
                                let target = scoped(&tenant, &recipient);
                                let previous = store::previous_source(
                                    tx,
                                    &target,
                                    &ctx.user_id,
                                    &send.event_key,
                                    &send.source_agent,
                                )
                                .map_err(|_| UNAVAILABLE)?;
                                let source = web_source(
                                    tx,
                                    &recipient.id,
                                    &send.source_agent,
                                    previous.as_ref(),
                                )?
                                .ok_or(UNAVAILABLE)?;
                                store::send(
                                    tx,
                                    &target,
                                    &ctx.user_id,
                                    &send.event_key,
                                    &source,
                                    &now,
                                )
                                .map_err(|_| UNAVAILABLE)?
                                .ok_or(UNAVAILABLE)
                            })
                        })
                        .map_err(|_| UNAVAILABLE)?
                        .map_err(|_| UNAVAILABLE)??;
                    Ok(json!(receipt))
                }
                Request::List(list) => {
                    let (rows, next_before) =
                        list.candidates(tx, &target).map_err(|_| UNAVAILABLE)?;
                    let mut items = Vec::new();
                    for row in rows {
                        if let Some((item, _, _)) = deliver(row, None)? {
                            items.push(item);
                        }
                    }
                    Ok(json!({ "items": items, "next_before": next_before }))
                }
                Request::Read(read) => {
                    let row = store::get(tx, &target, &read.id)
                        .map_err(|_| UNAVAILABLE)?
                        .ok_or(UNAVAILABLE)?;
                    let (item, _, _) = deliver(row, Some(read.read))?.ok_or(UNAVAILABLE)?;
                    Ok(json!(item))
                }
                Request::Open(item) => {
                    let row = store::get(tx, &target, &item.id)
                        .map_err(|_| UNAVAILABLE)?
                        .ok_or(UNAVAILABLE)?;
                    let (_, session_id, agent_id) = deliver(row, None)?.ok_or(UNAVAILABLE)?;
                    Ok(
                        json!({ "source": { "kind": "webchat_session", "session_id": session_id, "agent_id": agent_id } }),
                    )
                }
                Request::Cancel(item) => {
                    let canceled_at = store::cancel(tx, &tenant, &ctx.user_id, &item.id, &now)
                        .map_err(|_| UNAVAILABLE)?
                        .ok_or(UNAVAILABLE)?;
                    Ok(json!({ "canceled_at": canceled_at }))
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "member_notifications_tests.rs"]
mod tests;
