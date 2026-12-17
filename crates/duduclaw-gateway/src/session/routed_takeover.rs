//! Durable takeover state bound to the verified route and session generation.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use duduclaw_auth::models::{UserRole, UserStatus};
use duduclaw_core::takeover_state::{MAX_EXTENSION_MINUTES, TakeoverConfig};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{Session, SessionManager};
use crate::channel_ingress::digest;
use crate::channel_reply::ReplyContext;
use crate::channel_routes::{self, InboundRoute};

pub(super) const SCHEMA: &str = include_str!("../../../duduclaw-import/src/session-routed-takeover-v189.sql");
const LATEST: &str = r#"
    SELECT kind, window_key, deadline FROM routed_takeover_events_v1
    WHERE scope = ?1 ORDER BY seq DESC LIMIT 1
"#;
const RECORD: &str = r#"
    INSERT INTO routed_takeover_events_v1(scope, source, event, kind, window_key, deadline, notice)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
"#;

type StoreResult<T> = Result<T, String>;

struct Current {
    kind: String,
    window: String,
    deadline: Option<i64>,
}

impl Current {
    fn active(&self, now: i64) -> bool {
        self.deadline.is_some_and(|deadline| now < deadline)
    }
}

enum Action<'a> {
    Ordinary(&'a str),
    Extend(&'a str, i64),
    End(&'a str),
    Expire(&'a str),
}

impl Action<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Self::Ordinary(_) => "ordinary",
            Self::Extend(_, _) => "extend",
            Self::End(_) => "end",
            Self::Expire(_) => "expire",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Applied {
    Recorded,
    AlreadyRecorded,
    NoMatchingWindow,
}

enum SendResult {
    Sent,
    DefinitelyNotSent,
    Uncertain,
}

fn storage(error: rusqlite::Error) -> String {
    format!("takeover storage: {error}")
}

struct ScopedSession<'a> {
    ctx: &'a ReplyContext,
    route: &'a InboundRoute,
    row: &'a Session,
    source: String,
    sender: &'a str,
}

impl<'a> ScopedSession<'a> {
    fn verified(
        ctx: &'a ReplyContext,
        route: &'a InboundRoute,
        row: &'a Session,
        (channel, account, conversation, sender): (&str, &str, &str, &'a str),
    ) -> StoreResult<Self> {
        if !route.matches(channel, account, conversation, sender)
            || !route.matches_turn(conversation, sender)
            || route.session_id() != row.id
            || row.agent_id != route.agent()
        {
            return Err("takeover session or transport does not belong to the route".into());
        }
        // Keep provider event deduplication across route and session changes.
        let source = digest(&[
            "routed-takeover-source-v1",
            channel,
            account,
            conversation,
            sender,
        ]);
        Ok(Self {
            ctx,
            route,
            row,
            source,
            sender,
        })
    }
    /// Never create, archive or claim a provider conversation to do a takeover.
    async fn transaction<T>(
        &self,
        operate: impl FnOnce(&Connection, &str) -> StoreResult<T>,
    ) -> StoreResult<T> {
        let mut conn = self.ctx.session_manager.acquire().await;
        let home = &self.ctx.home_dir;
        channel_routes::commit_local(home, self.route, || {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            let owner = self.route.owner_digest();
            let stamp = self.route.stamp();
            let row = self.row;
            let identity =
                crate::session_origin::store::inbound_identity(&tx, &row.id).map_err(storage)?;
            if !identity.is_some_and(|(agent, generation, identity_owner)| {
                agent == row.agent_id
                    && generation == row.created_at
                    && identity_owner.as_deref() == Some(owner.as_str())
            }) {
                return Err("takeover session authority changed".into());
            }
            crate::isolation_label_stores::check_session_writable(&tx, &row.id)?;
            SessionManager::check_delivery_incarnation_in(&tx, &row.id, Some(&row.created_at))
                .map_err(|err| err.to_string())?;
            let scope = scope_digest(&owner, &stamp, &row.id, &row.created_at, &row.agent_id);
            let result = operate(&tx, &scope)?;
            tx.commit().map_err(storage)?;
            Ok(result)
        })
    }

    fn require_manager(&self) -> StoreResult<()> {
        // commit_local pins the users DB write epoch. Read the role of the
        // actual verified person on a read-only connection under that epoch.
        let db = crate::decision_notify::open_user_db_read_only(&self.ctx.home_dir)?
            .ok_or("takeover identity database unavailable")?;
        let user = db
            .get_user(self.route.scoped_takeover_person())?
            .ok_or("takeover identity unavailable")?;
        if user.status == UserStatus::Active
            && matches!(user.role, UserRole::Admin | UserRole::Manager)
        {
            return Ok(());
        }
        Err("takeover requires a current manager".into())
    }

    async fn current(&self) -> StoreResult<Option<Current>> {
        self.transaction(latest).await
    }

    async fn apply(&self, event: &str, now: i64, action: Action<'_>) -> StoreResult<Applied> {
        let event = event_key(event)?;
        self.transaction(|db, scope| {
            self.require_manager()?;
            let kind = action.kind();
            let replay: Option<(String, String)> = db.query_row(
                "SELECT scope, kind FROM routed_takeover_events_v1 WHERE source=?1 AND event=?2",
                params![self.source, event], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().map_err(storage)?;
            if let Some((previous_scope, previous_kind)) = replay {
                return if previous_scope == scope && previous_kind == kind {
                    Ok(Applied::AlreadyRecorded)
                } else {
                    Err("takeover event belongs to a different scope or operation".into())
                };
            }

            let cfg = TakeoverConfig::from_home(&self.ctx.home_dir);
            if !cfg.enabled && !matches!(&action, Action::Expire(_)) {
                return Err("takeover is disabled".into());
            }
            let current = latest(db, scope)?;
            let active = current.as_ref().filter(|row| row.active(now));
            let (window, deadline, notice) = match action {
                Action::Ordinary(text) => {
                    if text.trim().is_empty() {
                        return Err("ordinary takeover is unavailable".into());
                    }
                    let text = duduclaw_security::credential_detect::mask(text);
                    let content = format!("{}{}]\n{text}", crate::channel_reply::SENDER_PREFIX_OPEN, self.sender);
                    let tokens = crate::channel_reply::estimate_tokens_public(&content);
                    SessionManager::insert_delivery_message(
                        db,
                        &self.row.id,
                        "user",
                        &content,
                        tokens,
                        None,
                        false,
                        None,
                        None,
                        &chrono::Utc::now().to_rfc3339(),
                    )
                    .map_err(|err| err.to_string())?;
                    let until = now.saturating_add(cfg.duration_minutes * 60);
                    match active {
                        Some(hold) => (hold.window.as_str(), Some(until), "none"),
                        None => (event.as_str(), Some(until), "pending"),
                    }
                }
                Action::Extend(expected, minutes) => {
                    let Some(hold) = active.filter(|row| row.window == expected) else {
                        return Ok(Applied::NoMatchingWindow);
                    };
                    let extension = minutes.clamp(1, MAX_EXTENSION_MINUTES) * 60;
                    let ceiling = now.saturating_add(cfg.max_duration_minutes * 60);
                    let until = hold
                        .deadline
                        .unwrap_or(now)
                        .saturating_add(extension)
                        .min(ceiling);
                    (hold.window.as_str(), Some(until), "none")
                }
                Action::End(expected) => {
                    let Some(hold) = active.filter(|row| row.window == expected) else {
                        return Ok(Applied::NoMatchingWindow);
                    };
                    (hold.window.as_str(), None, "pending")
                }
                Action::Expire(expected) => {
                    let Some(hold) = current.as_ref().filter(|row| {
                        row.window == expected
                            && row.deadline.is_some_and(|deadline| deadline <= now)
                    }) else {
                        return Ok(Applied::NoMatchingWindow);
                    };
                    (hold.window.as_str(), None, "pending")
                }
            };
            let (channel, account, conversation, sender) = self.route.transport_subject();
            db.execute(
                "INSERT OR IGNORE INTO routed_takeover_scopes_v1
                 (scope, channel, account, conversation, sender, person, agent, owner, stamp, session, generation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![scope, channel, account, conversation, sender, self.route.scoped_takeover_person(),
                    self.row.agent_id, self.route.owner_digest(), self.route.stamp(), self.row.id, self.row.created_at],
            ).map_err(storage)?;
            db.execute(
                RECORD,
                params![scope, self.source, event, kind, window, deadline, notice],
            )
            .map_err(storage)?;
            Ok(Applied::Recorded)
        })
        .await
    }

    /// An interrupted attempt cannot be claimed again. Only a positive
    /// definitely-not-sent result can make its notice eligible for retry.
    #[cfg(test)]
    async fn claim_notice(&self, event: &str, now: i64) -> StoreResult<Option<String>> {
        self.claim_notice_key(&event_key(event)?, now).await
    }

    async fn claim_notice_key(&self, event: &str, now: i64) -> StoreResult<Option<String>> {
        self.transaction(|db, scope| {
            self.require_manager()?;
            let notice = db
                .query_row(
                    "SELECT kind, window_key FROM routed_takeover_events_v1
                 WHERE scope=?1 AND event=?2 AND notice='pending'",
                    params![scope, event],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(storage)?;
            let Some((kind, window)) = notice else {
                return Ok(None);
            };
            let applies = notice_applies(latest(db, scope)?, &kind, &window, now);
            if applies && db.execute(
                "INSERT INTO routed_takeover_notice_attempts_v2(scope,event,attempts)
                 VALUES (?1,?2,1) ON CONFLICT(scope,event) DO UPDATE SET attempts=attempts+1 WHERE attempts<5",
                params![scope,event],
            ).map_err(storage)? != 1 {
                db.execute(
                    "UPDATE routed_takeover_events_v1 SET notice='review' WHERE scope=?1 AND event=?2 AND notice='pending'",
                    params![scope,event],
                ).map_err(storage)?;
                return Ok(None);
            }
            let attempt = uuid::Uuid::new_v4().to_string();
            db.execute(
                "UPDATE routed_takeover_events_v1 SET notice=?3, attempt=?4
                 WHERE scope=?1 AND event=?2 AND notice='pending'",
                params![
                    scope,
                    event,
                    if applies { "attempting" } else { "cancelled" },
                    applies.then_some(attempt.as_str())
                ],
            )
            .map_err(storage)?;
            Ok(applies.then_some(attempt))
        })
        .await
    }

    #[cfg(test)]
    async fn notice_current(&self, event: &str, attempt: &str, now: i64) -> StoreResult<bool> {
        let event = event_key(event)?;
        self.transaction(|db, scope| {
            self.require_manager()?;
            let notice = db
                .query_row(
                    "SELECT kind, window_key FROM routed_takeover_events_v1
                 WHERE scope=?1 AND event=?2 AND notice='attempting' AND attempt=?3",
                    params![scope, event, attempt],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(storage)?;
            let Some((kind, window)) = notice else {
                return Ok(false);
            };
            Ok(notice_applies(latest(db, scope)?, &kind, &window, now))
        })
        .await
    }

    #[cfg(test)]
    async fn finish_notice(
        &self,
        event: &str,
        attempt: &str,
        result: SendResult,
    ) -> StoreResult<bool> {
        // An already-attempted request may complete after route revocation.
        // Recording its verdict cannot grant another send or touch history.
        let scope = scope_digest(
            &self.route.owner_digest(),
            &self.route.stamp(),
            &self.row.id,
            &self.row.created_at,
            &self.row.agent_id,
        );
        record_outcome(
            &self.ctx.session_manager,
            &scope,
            &event_key(event)?,
            attempt,
            result,
        )
        .await
    }
}

fn scope_digest(owner: &str, stamp: &str, session: &str, generation: &str, agent: &str) -> String {
    digest(&[
        "routed-takeover-v1",
        owner,
        stamp,
        session,
        generation,
        agent,
    ])
}

async fn record_outcome(
    manager: &SessionManager,
    scope: &str,
    event: &str,
    attempt: &str,
    result: SendResult,
) -> StoreResult<bool> {
    let notice = match result {
        SendResult::Sent => "sent",
        SendResult::DefinitelyNotSent => "pending",
        SendResult::Uncertain => "uncertain",
    };
    let conn = manager.acquire().await;
    Ok(conn
        .execute(
            "UPDATE routed_takeover_events_v1 SET notice=?4, attempt=NULL
         WHERE scope=?1 AND event=?2 AND notice='attempting' AND attempt=?3",
            params![scope, event, attempt, notice],
        )
        .map_err(storage)?
        == 1)
}

pub(crate) const BACKGROUND_REVIEW: &str = "background destination requires route verification";

/// Old ordinary background work has no verified source app, actor or session
/// generation. Keep the original in its owning store and record a stable
/// reference for review, without copying any reply text or credentials.
pub(crate) fn is_routed_channel(channel: &str) -> bool {
    matches!(
        channel,
        "telegram"
            | "discord"
            | "slack"
            | "line"
            | "googlechat"
            | "feishu"
            | "dingtalk"
            | "teams"
            | "msteams"
            | "wecom"
            | "whatsapp"
    )
}

pub(crate) fn hold_unverified_background(
    home: &std::path::Path,
    kind: &str,
    channel: &str,
    conversation: &str,
    source: &str,
) -> bool {
    if !is_routed_channel(channel) {
        return false;
    }
    if let Err(error) = record_background_review(home, kind, channel, conversation, source) {
        tracing::warn!(%error, kind, "background review could not be recorded");
    }
    true
}

pub(crate) fn record_background_review(
    home: &std::path::Path,
    kind: &str,
    channel: &str,
    conversation: &str,
    source: &str,
) -> Result<(), String> {
    let target = digest(&["background-destination-v1", channel, conversation]);
    let reference = digest(&["background-source-v1", kind, &target, source]);
    crate::session_origin::store::open_existing_sessions(
        home,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .and_then(|conn| {
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO routed_background_review_v1
             (id,kind,source_ref,destination_hash,first_seen)
             SELECT ?1,?2,?3,?4,?5
             WHERE (SELECT COUNT(*) FROM routed_background_review_v1) < 50000",
                params![
                    reference,
                    kind,
                    source,
                    target,
                    chrono::Utc::now().timestamp()
                ],
            )
            .map_err(storage)?;
        if changed == 0
            && !conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM routed_background_review_v1 WHERE id=?1)",
                    [&reference],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(storage)?
        {
            return Err(
                "background review index is at capacity; source must remain in its current store"
                    .into(),
            );
        }
        Ok(())
    })
}

pub(crate) const SAVE_REFUSED: &str = "本次接手未儲存。";

tokio::task_local! {
    static PROVIDER_EVENT: String;
}

/// Bind a stable provider event after transport authentication, never text,
/// a display name, a bot token or a synthetic retry id.
pub(crate) async fn with_event<F: std::future::Future>(
    event: Option<String>,
    future: F,
) -> F::Output {
    match event {
        Some(event) => PROVIDER_EVENT.scope(event, Box::pin(future)).await,
        None => future.await,
    }
}

pub(crate) fn provider_event() -> Option<String> {
    PROVIDER_EVENT
        .try_with(Clone::clone)
        .ok()
        .or_else(|| channel_routes::scoped_route().flatten()?.provider_event())
}

pub(crate) fn ordinary_delivery_allowed(home: &std::path::Path, route: &InboundRoute) -> bool {
    if !TakeoverConfig::from_home(home).enabled {
        return true;
    }
    let Ok(conn) = crate::session_origin::store::open_existing_sessions(
        home,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return false;
    };
    let session = route.session_id();
    match crate::session_origin::store::inbound_identity(&conn, &session) {
        Ok(None) => true,
        Ok(Some((agent, generation, owner)))
            if agent == route.agent()
                && owner.as_deref() == Some(route.owner_digest().as_str()) =>
        {
            let scope = scope_digest(
                &route.owner_digest(),
                &route.stamp(),
                &session,
                &generation,
                &agent,
            );
            latest(&conn, &scope)
                .is_ok_and(|row| row.is_none_or(|row| !row.active(chrono::Utc::now().timestamp())))
        }
        _ => false,
    }
}

pub(crate) async fn allows_ordinary(home: &std::path::Path, route: &InboundRoute) -> bool {
    let (home, route) = (home.to_owned(), route.clone());
    tokio::task::spawn_blocking(move || ordinary_delivery_allowed(&home, &route))
        .await
        .unwrap_or(false)
}

fn newest_route_event(home: &std::path::Path, route: &InboundRoute) -> StoreResult<Option<i64>> {
    let conn = crate::session_origin::store::open_existing_sessions(
        home,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    conn.query_row(
        "SELECT MAX(e.seq) FROM routed_takeover_events_v1 e
         JOIN routed_takeover_scopes_v1 s ON s.scope=e.scope WHERE s.session=?1 AND s.stamp=?2",
        params![route.session_id(), route.stamp()],
        |row| row.get(0),
    )
    .map_err(storage)
}

struct OrdinaryDeliveryLease {
    home: std::path::PathBuf,
    route: InboundRoute,
    watermark: StoreResult<Option<i64>>,
}

impl std::fmt::Debug for OrdinaryDeliveryLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OrdinaryDeliveryLease")
    }
}

impl duduclaw_llm::CcrDeliveryLease for OrdinaryDeliveryLease {
    fn still_valid(&self) -> bool {
        self.watermark.as_ref().is_ok_and(|expected| {
            newest_route_event(&self.home, &self.route).is_ok_and(|latest| &latest == expected)
        }) && ordinary_delivery_allowed(&self.home, &self.route)
    }
}

pub(crate) async fn ordinary_delivery_lease(
    home: &std::path::Path,
    route: InboundRoute,
) -> duduclaw_llm::CcrDeliveryGuards {
    let home = home.to_owned();
    let lease = tokio::task::spawn_blocking(move || {
        let watermark = newest_route_event(&home, &route);
        OrdinaryDeliveryLease {
            home,
            route,
            watermark,
        }
    })
    .await;
    let mut guards = duduclaw_llm::CcrDeliveryGuards::default();
    match lease {
        Ok(lease) => guards.push(Arc::new(lease)),
        Err(_) => guards.push(Arc::new(Denied)),
    }
    guards
}

#[derive(Debug)]
struct Denied;
impl duduclaw_llm::CcrDeliveryLease for Denied {
    fn still_valid(&self) -> bool {
        false
    }
}

pub(crate) async fn intercept(
    ctx: &ReplyContext,
    route: &InboundRoute,
    text: &str,
) -> Option<Result<(), String>> {
    if !TakeoverConfig::from_home(&ctx.home_dir).enabled || text.trim().is_empty() {
        return None;
    }
    let (channel, account, conversation, sender) = route.transport_subject();
    if crate::takeover::manager_display_name(&ctx.home_dir, channel, sender).is_none() {
        return (!allows_ordinary(&ctx.home_dir, route).await).then_some(Ok(()));
    }
    let event = match provider_event() {
        Some(event) => event,
        None => return Some(Err("verified takeover event unavailable".into())),
    };
    // Read the receipt key before touching the live history for a replay.
    let source = digest(&[
        "routed-takeover-source-v1",
        channel,
        account,
        conversation,
        sender,
    ]);
    let replay = {
        let conn = ctx.session_manager.acquire().await;
        match event_key(&event).and_then(|key| {
            conn.query_row(
                "SELECT 1 FROM routed_takeover_events_v1 WHERE source=?1 AND event=?2",
                params![source, key],
                |_| Ok(()),
            )
            .optional()
            .map_err(storage)
        }) {
            Ok(replay) => replay,
            Err(error) => return Some(Err(error)),
        }
    };
    if replay.is_some() {
        return Some(Ok(()));
    }
    let Some(row) = route.open_turn_session(ctx, conversation).await else {
        return Some(Err("verified takeover session unavailable".into()));
    };
    let scope = match ScopedSession::verified(ctx, route, &row, route.transport_subject()) {
        Ok(scope) => scope,
        Err(error) => return Some(Err(error)),
    };
    Some(
        scope
            .apply(
                &event,
                chrono::Utc::now().timestamp(),
                Action::Ordinary(text),
            )
            .await
            .map(|_| ()),
    )
}

pub(crate) async fn command(
    ctx: &ReplyContext,
    route: &InboundRoute,
    event: Option<String>,
    command: &crate::chat_commands::TakeoverCommand,
) -> String {
    use crate::chat_commands::TakeoverCommand;
    if !TakeoverConfig::from_home(&ctx.home_dir).enabled {
        return "此系統未啟用真人接手功能。".into();
    }
    let (channel, _, _, sender) = route.transport_subject();
    if !route.current(ctx).await {
        return String::new();
    }
    if !matches!(command, TakeoverCommand::Status)
        && crate::takeover::manager_display_name(&ctx.home_dir, channel, sender).is_none()
    {
        return "您沒有變更接手狀態的權限。".into();
    }
    // Status and denied controls never start or claim a session.
    let row = {
        let conn = ctx.session_manager.acquire().await;
        match crate::session_origin::store::select_session(&conn, &route.session_id()) {
            Ok(row) => row,
            Err(error) => {
                let missing = matches!(
                    crate::session_origin::store::inbound_identity(&conn, &route.session_id()),
                    Ok(None)
                );
                return if missing {
                    "目前沒有人接手這個對話。".into()
                } else {
                    tracing::warn!(%error, "takeover session unavailable");
                    String::new()
                };
            }
        }
    };
    let Ok(scope) = ScopedSession::verified(ctx, route, &row, route.transport_subject()) else {
        return String::new();
    };
    let now = chrono::Utc::now().timestamp();
    let current = match scope.current().await {
        Ok(Some(current)) if current.active(now) => current,
        Ok(_) => return "目前沒有人接手這個對話。".into(),
        Err(_) => return String::new(),
    };
    let action = match command {
        TakeoverCommand::Status => {
            return format!(
                "👤 目前由真人接手中，還有約 {} 分鐘。",
                (current.deadline.unwrap_or(now).saturating_sub(now) / 60).max(1)
            );
        }
        TakeoverCommand::Extend(minutes) => Action::Extend(&current.window, *minutes),
        TakeoverCommand::End => Action::End(&current.window),
    };
    let Some(event) = event else {
        return SAVE_REFUSED.into();
    };
    match scope.apply(&event, now, action).await {
        Ok(Applied::Recorded) if matches!(command, TakeoverCommand::End) => {
            "已儲存交還 AI 的操作。".into()
        }
        Ok(Applied::Recorded) => "👤 已延長這條路由的接手時間。".into(),
        Ok(Applied::AlreadyRecorded) => String::new(),
        Ok(Applied::NoMatchingWindow) => "目前沒有人接手這個對話。".into(),
        Err(_) => {
            if route.current(ctx).await {
                SAVE_REFUSED.into()
            } else {
                String::new()
            }
        }
    }
}

#[derive(Clone)]
struct Work {
    scope: String,
    channel: String,
    account: String,
    conversation: String,
    sender: String,
    person: String,
    agent: String,
    owner: String,
    stamp: String,
    session: String,
    generation: String,
    event: String,
    kind: String,
    window: String,
    notice: String,
}

impl Work {
    async fn route(&self, ctx: &ReplyContext) -> Option<InboundRoute> {
        channel_routes::admit(
            ctx,
            &self.channel,
            &self.account,
            &self.conversation,
            &self.sender,
        )
        .await
        .filter(|route| {
            route.owner_digest() == self.owner
                && route.stamp() == self.stamp
                && route.agent() == self.agent
                && route.scoped_takeover_person() == self.person
                && route.session_id() == self.session
        })
    }
}

async fn work(ctx: &ReplyContext, now: i64) -> StoreResult<Vec<Work>> {
    let conn = ctx.session_manager.acquire().await;
    let mut query = conn.prepare(
        "SELECT s.scope,s.channel,s.account,s.conversation,s.sender,s.person,s.agent,s.owner,s.stamp,
                s.session,s.generation,e.event,e.kind,e.window_key,e.notice
         FROM routed_takeover_scopes_v1 s JOIN routed_takeover_events_v1 e ON e.scope=s.scope
         WHERE e.notice='pending'
            OR (e.notice<>'review' AND e.deadline<=?1 AND e.seq=(SELECT MAX(seq) FROM routed_takeover_events_v1 WHERE scope=s.scope))
         ORDER BY e.seq LIMIT 64"
    ).map_err(storage)?;
    let rows = query
        .query_map([now], |r| {
            Ok(Work {
                scope: r.get(0)?,
                channel: r.get(1)?,
                account: r.get(2)?,
                conversation: r.get(3)?,
                sender: r.get(4)?,
                person: r.get(5)?,
                agent: r.get(6)?,
                owner: r.get(7)?,
                stamp: r.get(8)?,
                session: r.get(9)?,
                generation: r.get(10)?,
                event: r.get(11)?,
                kind: r.get(12)?,
                window: r.get(13)?,
                notice: r.get(14)?,
            })
        })
        .map_err(storage)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(storage)
}

async fn put_for_review(ctx: &ReplyContext, work: &Work) -> StoreResult<()> {
    // This is a disposition of an old receipt, not a route or history write.
    // A stale expiry must stop filling the sweeper's bounded scan too.
    let conn = ctx.session_manager.acquire().await;
    conn.execute(
        "UPDATE routed_takeover_events_v1 SET notice='review'
         WHERE scope=?1 AND event=?2 AND notice IN ('none','pending')",
        params![work.scope, work.event],
    )
    .map_err(storage)?;
    Ok(())
}

struct NoticeLease {
    ctx: Arc<ReplyContext>,
    work: Work,
    attempt: String,
    refused: AtomicBool,
}

#[async_trait::async_trait]
impl channel_routes::LiveTransportCheck for NoticeLease {
    async fn valid(&self) -> bool {
        let allowed = async {
            if self.refused.load(Ordering::Acquire)
                || !TakeoverConfig::from_home(&self.ctx.home_dir).enabled
            {
                return None;
            }
            let route = self.work.route(&self.ctx).await?;
            if !route
                .session_current(&self.ctx, &self.work.session, &self.work.generation)
                .await
                || crate::takeover::manager_display_name(
                    &self.ctx.home_dir,
                    &self.work.channel,
                    &self.work.sender,
                )
                .is_none()
            {
                return None;
            }
            let conn = self.ctx.session_manager.acquire().await;
            let live = conn
                .query_row(
                    "SELECT 1 FROM routed_takeover_events_v1
                 WHERE scope=?1 AND event=?2 AND notice='attempting' AND attempt=?3",
                    params![self.work.scope, self.work.event, self.attempt],
                    |_| Ok(()),
                )
                .optional()
                .ok()
                .flatten()
                .is_some();
            (live
                && notice_applies(
                    latest(&conn, &self.work.scope).ok()?,
                    &self.work.kind,
                    &self.work.window,
                    chrono::Utc::now().timestamp(),
                ))
            .then_some(())
        }
        .await
        .is_some();
        if !allowed {
            self.refused.store(true, Ordering::Release);
        }
        allowed
    }
}

pub(crate) async fn sweep(ctx: Arc<ReplyContext>) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if !TakeoverConfig::from_home(&ctx.home_dir).enabled {
            continue;
        }
        if let Err(error) = sweep_once(&ctx).await {
            tracing::warn!(%error, "routed takeover check failed");
        }
    }
}

async fn sweep_once(ctx: &Arc<ReplyContext>) -> StoreResult<()> {
    let now = chrono::Utc::now().timestamp();
    for pending in work(ctx, now).await? {
        let Some(route) = pending.route(ctx).await else {
            put_for_review(ctx, &pending).await?;
            continue;
        };
        let row = {
            let conn = ctx.session_manager.acquire().await;
            crate::session_origin::store::select_session(&conn, &pending.session)
        };
        let Ok(row) = row else {
            put_for_review(ctx, &pending).await?;
            continue;
        };
        if row.created_at != pending.generation {
            put_for_review(ctx, &pending).await?;
            continue;
        }
        let scope = ScopedSession::verified(ctx, &route, &row, route.transport_subject())?;
        let current = scope.current().await?;
        if current
            .as_ref()
            .is_some_and(|c| c.deadline.is_some_and(|d| d <= now))
        {
            // Scope-specific release. Active_at already stops suppression
            // at the deadline, independent of the notification scheduler.
            let expired = current.as_ref().unwrap();
            let event = format!("expiry:{}:{}", pending.scope, expired.window);
            if scope
                .apply(&event, now, Action::Expire(&expired.window))
                .await
                .is_err()
            {
                put_for_review(ctx, &pending).await?;
            } else if pending.notice == "pending" {
                put_for_review(ctx, &pending).await?;
            }
            continue;
        }
        if pending.notice != "pending" {
            continue;
        }
        // Only a connector whose app can be compared to the original verified
        // account can send. Ingress reply tokens and legacy roster/token
        // cascades are intentionally not reusable here.
        if pending.channel != "googlechat" {
            put_for_review(ctx, &pending).await?;
            continue;
        }
        let Some(target) =
            crate::googlechat::prepare_routed_takeover_notice(ctx, &route, &row.created_at).await
        else {
            put_for_review(ctx, &pending).await?;
            continue;
        };
        let Some(attempt) = scope.claim_notice_key(&pending.event, now).await? else {
            continue;
        };
        let message = if pending.kind == "ordinary" {
            "👤 真人已接手對話。"
        } else {
            "🤖 AI 已恢復回應。"
        };
        let lease = Arc::new(NoticeLease {
            ctx: ctx.clone(),
            work: pending,
            attempt,
            refused: AtomicBool::new(false),
        });
        let result = channel_routes::check_transport(lease.clone(), target.send(message)).await;
        let outcome = if result.is_ok() {
            SendResult::Sent
        } else if lease.refused.load(Ordering::Acquire) || target.refused_before_send() {
            SendResult::DefinitelyNotSent
        } else {
            SendResult::Uncertain
        };
        record_outcome(
            &ctx.session_manager,
            &lease.work.scope,
            &lease.work.event,
            &lease.attempt,
            outcome,
        )
        .await?;
    }
    Ok(())
}

fn notice_applies(current: Option<Current>, kind: &str, window: &str, now: i64) -> bool {
    current.is_some_and(|row| {
        row.window == window
            && if kind == "ordinary" {
                row.active(now)
            } else {
                row.kind == kind
            }
    })
}

fn event_key(event: &str) -> StoreResult<String> {
    if event.trim().is_empty() || event.len() > 1024 || event.chars().any(char::is_control) {
        return Err("invalid verified takeover event".into());
    }
    Ok(digest(&["routed-takeover-event-v1", event]))
}

fn latest(db: &Connection, scope: &str) -> StoreResult<Option<Current>> {
    db.query_row(LATEST, [scope], |row| {
        Ok(Current {
            kind: row.get(0)?,
            window: row.get(1)?,
            deadline: row.get(2)?,
        })
    })
    .optional()
    .map_err(storage)
}

#[cfg(test)]
#[path = "routed_takeover_tests.rs"]
mod tests;
