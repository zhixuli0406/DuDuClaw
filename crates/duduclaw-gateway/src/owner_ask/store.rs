//! M88-O1: durable questions, conditional transitions and content-free counters.
//! Reopen existing files for every operation; a missing/corrupt store is never
//! replaced with an empty one after initialization. No approval APIs are used.
use std::path::{Path, PathBuf};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use super::{config::{Config, TimeoutAction}, route::{AskArguments, Kind, ResolvedTurn},
    state::{Answer, State, VerifiedAnswer}};
use crate::fs_safe::sqlite::{self, Access, Connection};
use crate::task_store::mask_derived_text;

pub(crate) const DATABASE: &str = "owner_asks.db";
pub(crate) const MIGRATION: &str = "m188_owner_asks_v1";
type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Ask {
    pub id: String,
    pub agent_id: String,
    pub turn_id: String,
    pub kind: String,
    pub ref_id: String,
    pub session_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub question: String,
    pub options: Vec<String>,
    pub default_index: usize,
    /// Unix milliseconds, in UTC.
    pub asked_at: i64,
    pub expires_at: i64,
    pub state: State,
    pub picked_index: Option<usize>,
    pub free_text: bool,
    pub answer_text: Option<String>,
    pub answered_by: Option<String>,
    pub answered_surface: Option<String>,
    pub resolved_at: Option<i64>,
    pub delivered_surface: Option<String>,
    pub timeout_action: TimeoutAction,
    pub execution_source: Option<crate::execution_source::ExecutionSource>,
}

/// Cohorts use the UTC day the question was asked. Retention removes content,
/// not these counts. Option answers are separate from text answers so C6's
/// denominator remains available after the question itself has been purged.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Daily {
    pub agent_id: String,
    pub day: String,
    pub asked: i64,
    pub answered: i64,
    pub option_answers: i64,
    pub picked_default: i64,
    pub timeout_default: i64,
    pub timeout_paused: i64,
}

#[derive(Clone)]
pub(crate) struct Store { home: PathBuf }

const COLUMNS: &str = "id,agent_id,turn_id,kind,ref_id,session_id,owner_user_id,question,
    options_json,default_index,asked_at,expires_at,state,picked_index,free_text,answer_text,
    answered_by,answered_surface,resolved_at,delivered_surface,timeout_action,execution_source_json";

fn sql_error(e: impl std::fmt::Display) -> String { e.to_string() }

fn decode_error(message: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())))
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Ask> {
    let options: Vec<String> = serde_json::from_str(&r.get::<_, String>(8)?)
        .map_err(|e| decode_error(e.to_string()))?;
    let default_index: usize = r.get(9)?;
    let picked_index: Option<usize> = r.get(13)?;
    if !(2..=4).contains(&options.len()) || default_index >= options.len()
        || picked_index.is_some_and(|i| i >= options.len()) {
        return Err(decode_error("invalid owner ask options"));
    }
    let timeout_action = match r.get::<_, String>(20)?.as_str() {
        "default" => TimeoutAction::Default, "pause" => TimeoutAction::Pause,
        _ => return Err(decode_error("invalid owner ask timeout policy")),
    };
    let execution_source = r.get::<_, Option<String>>(21)?
        .map(|raw| serde_json::from_str(&raw)).transpose().map_err(|e| decode_error(e.to_string()))?;
    Ok(Ask { id: r.get(0)?, agent_id: r.get(1)?, turn_id: r.get(2)?, kind: r.get(3)?,
        ref_id: r.get(4)?, session_id: r.get(5)?, owner_user_id: r.get(6)?, question: r.get(7)?,
        options, default_index, asked_at: r.get(10)?, expires_at: r.get(11)?,
        state: State::parse(&r.get::<_, String>(12)?).map_err(decode_error)?,
        picked_index, free_text: r.get(14)?, answer_text: r.get(15)?, answered_by: r.get(16)?,
        answered_surface: r.get(17)?, resolved_at: r.get(18)?, delivered_surface: r.get(19)?,
        timeout_action, execution_source })
}

impl Store {
    /// Called once by the gateway at startup. Migration is transactional and
    /// idempotent across simultaneous initializers, including its named marker.
    pub fn open(home: &Path) -> Result<Self> {
        let mut conn = sqlite::open(home, DATABASE)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(sql_error)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(sql_error)?;
        if version == 0 {
            tx.execute_batch("CREATE TABLE owner_ask_migrations(name TEXT PRIMARY KEY);
                CREATE TABLE owner_asks (
                    id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, turn_id TEXT NOT NULL,
                    kind TEXT NOT NULL CHECK(kind IN ('chat','goal','schedule')), ref_id TEXT NOT NULL,
                    session_id TEXT, owner_user_id TEXT, question TEXT NOT NULL, options_json TEXT NOT NULL,
                    default_index INTEGER NOT NULL CHECK(default_index BETWEEN 0 AND 3),
                    asked_at INTEGER NOT NULL, expires_at INTEGER NOT NULL CHECK(expires_at > asked_at),
                    state TEXT NOT NULL CHECK(state IN ('waiting','sending','answered_option','answered_text',
                        'timeout_default','timeout_paused','cancelled','answered_elsewhere')),
                    picked_index INTEGER CHECK(picked_index BETWEEN 0 AND 3),
                    free_text INTEGER NOT NULL DEFAULT 0 CHECK(free_text IN (0,1)), answer_text TEXT,
                    answered_by TEXT, answered_surface TEXT, resolved_at INTEGER, delivered_surface TEXT,
                    timeout_action TEXT NOT NULL CHECK(timeout_action IN ('default','pause')),
                    execution_source_json TEXT, UNIQUE(agent_id,turn_id),
                    CHECK ((free_text=0 AND answer_text IS NULL) OR
                        (free_text=1 AND answer_text IS NOT NULL AND picked_index IS NULL)));
                CREATE INDEX owner_asks_due ON owner_asks(state,expires_at);
                CREATE INDEX owner_asks_source ON owner_asks(kind,ref_id,state);
                CREATE INDEX owner_asks_session ON owner_asks(session_id);
                CREATE TABLE owner_ask_daily (
                    agent_id TEXT NOT NULL, day TEXT NOT NULL, asked INTEGER NOT NULL DEFAULT 0,
                    answered INTEGER NOT NULL DEFAULT 0, option_answers INTEGER NOT NULL DEFAULT 0,
                    picked_default INTEGER NOT NULL DEFAULT 0, timeout_default INTEGER NOT NULL DEFAULT 0,
                    timeout_paused INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(agent_id,day),
                    CHECK(asked>=0 AND answered>=0 AND option_answers>=0 AND picked_default>=0
                        AND timeout_default>=0 AND timeout_paused>=0));
                CREATE TABLE owner_ask_audit (
                    sequence INTEGER PRIMARY KEY, ask_id TEXT NOT NULL, event TEXT NOT NULL,
                    at INTEGER NOT NULL, metadata_json TEXT NOT NULL);
                PRAGMA user_version=1;").map_err(sql_error)?;
            tx.execute("INSERT INTO owner_ask_migrations(name) VALUES (?1)", [MIGRATION]).map_err(sql_error)?;
        } else if version != 1 { return Err("unknown owner ask schema".into()); }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS owner_ask_chat (
            ask_id TEXT PRIMARY KEY, generation TEXT NOT NULL);
            CREATE TRIGGER IF NOT EXISTS owner_ask_chat_delete AFTER DELETE ON owner_asks
            BEGIN DELETE FROM owner_ask_chat WHERE ask_id=OLD.id; END;").map_err(sql_error)?;
        super::schedule::migrate(&tx)?;
        super::surface::migrate(&tx)?;
        super::channel::migrate(&tx)?;
        super::timeout::migrate(&tx)?;
        super::resume::migrate(&tx)?;
        tx.commit().map_err(sql_error)?;
        let store = Self { home: home.into() };
        store.connection()?;
        Ok(store)
    }

    pub(super) fn connection(&self) -> Result<Connection> {
        let path = sqlite::database_path(&self.home, DATABASE);
        let conn = sqlite::open_existing(path.parent().ok_or("invalid owner ask path")?, DATABASE, Access::ReadWrite)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(sql_error)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(sql_error)?;
        if version != 1 { return Err("unknown owner ask schema".into()); }
        let marker: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM owner_ask_migrations WHERE name=?1)",
            [MIGRATION], |r| r.get(0)).map_err(sql_error)?;
        if !marker { return Err("owner ask migration missing".into()); }
        // Check the effective schema, not just its version label.
        conn.prepare(&format!("SELECT {COLUMNS} FROM owner_asks LIMIT 0")).map_err(sql_error)?;
        conn.prepare("SELECT asked,answered,option_answers,picked_default,timeout_default,timeout_paused
            FROM owner_ask_daily LIMIT 0").map_err(sql_error)?;
        conn.prepare("SELECT ask_id,event,at,metadata_json FROM owner_ask_audit LIMIT 0").map_err(sql_error)?;
        Ok(conn)
    }

    pub fn available(&self) -> bool { self.connection().is_ok() }

    /// Normal operations never initialize or replace a missing database.
    pub fn existing(home: &Path) -> Result<Self> {
        let store = Self { home: home.into() };
        store.connection()?;
        Ok(store)
    }

    pub fn source_questions(&self, kind: &str) -> Result<Vec<Ask>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM owner_asks
            WHERE kind=?1 AND state!='cancelled' ORDER BY asked_at,id")).map_err(sql_error)?;
        let rows = stmt.query_map([kind], row).map_err(sql_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql_error)
    }

    pub fn chat_generation(&self, id: &str) -> Result<Option<String>> {
        self.connection()?.query_row("SELECT generation FROM owner_ask_chat WHERE ask_id=?1",
            [id], |r| r.get(0)).optional().map_err(sql_error)
    }

    pub fn chat_questions(&self, session: &str) -> Result<Vec<Ask>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM owner_asks
            WHERE kind='chat' AND session_id=?1 AND state IN ('waiting','sending','timeout_paused')
            ORDER BY asked_at,id")).map_err(sql_error)?;
        let rows = stmt.query_map([session], row).map_err(sql_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql_error)
    }

    pub fn pending_chat_sessions(&self) -> Result<Vec<String>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare("SELECT DISTINCT session_id FROM owner_asks WHERE kind='chat'
            AND session_id IS NOT NULL AND state IN ('waiting','sending','timeout_paused')").map_err(sql_error)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(sql_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql_error)
    }

    pub fn create_chat(&self, context: &ResolvedTurn, args: &AskArguments, generation: &str,
        now: DateTime<Utc>) -> Result<Ask> {
        if context.kind != Kind::Chat || generation.is_empty() { return Err("invalid chat binding".into()); }
        self.create_bound(context, args, None, now, Some(generation))
    }

    pub fn create(&self, context: &ResolvedTurn, args: &AskArguments, deadline: Option<DateTime<Utc>>,
        now: DateTime<Utc>) -> Result<Ask> {
        self.create_bound(context, args, deadline, now, None)
    }

    fn create_bound(&self, context: &ResolvedTurn, args: &AskArguments, deadline: Option<DateTime<Utc>>,
        now: DateTime<Utc>, generation: Option<&str>) -> Result<Ask> {
        validate_arguments(args)?;
        if !duduclaw_core::is_valid_agent_id(&context.agent_id)
            || !crate::turn_context::valid_turn_id(&context.turn_id) || context.ref_id.is_empty()
            || context.owner_user_id.as_deref().is_some_and(|id| duduclaw_core::HumanPrincipal::user(id).is_none()) {
            return Err("invalid owner ask context".into());
        }
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
        if generation.is_some() {
            let pending: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM owner_asks
                WHERE kind='chat' AND session_id=?1 AND state IN ('waiting','sending','timeout_paused'))",
                [&context.session_id], |r| r.get(0)).map_err(sql_error)?;
            if pending { return Err("chat already awaits an owner answer".into()); }
        }
        let config = Config::load(&self.home, &context.agent_id);
        if !config.enabled { return Err("owner asks disabled".into()); }
        let expires_at = config.expires_at(args.wait_mins, now, deadline)?;
        let kind = match context.kind { Kind::Chat => "chat", Kind::Goal => "goal", Kind::Schedule => "schedule" };
        let ask = Ask { id: uuid::Uuid::new_v4().to_string(), agent_id: context.agent_id.clone(),
            turn_id: context.turn_id.clone(), kind: kind.into(), ref_id: context.ref_id.clone(),
            session_id: context.session_id.clone(), owner_user_id: context.owner_user_id.clone(),
            question: mask_derived_text(&args.question),
            options: args.options.iter().map(|s| mask_derived_text(s)).collect(),
            default_index: args.default_option, asked_at: now.timestamp_millis(),
            expires_at: expires_at.timestamp_millis(), state: State::Waiting,
            picked_index: None, free_text: false, answer_text: None, answered_by: None,
            answered_surface: None, resolved_at: None, delivered_surface: None,
            timeout_action: config.timeout_action, execution_source: context.execution_source.clone() };
        tx.execute("INSERT INTO owner_asks (id,agent_id,turn_id,kind,ref_id,session_id,owner_user_id,
            question,options_json,default_index,asked_at,expires_at,state,timeout_action,execution_source_json)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'waiting',?13,?14)",
            params![ask.id, ask.agent_id, ask.turn_id, ask.kind, ask.ref_id, ask.session_id, ask.owner_user_id,
                ask.question, serde_json::to_string(&ask.options).map_err(sql_error)?, ask.default_index,
                ask.asked_at, ask.expires_at, action_name(ask.timeout_action),
                ask.execution_source.as_ref().map(serde_json::to_string).transpose().map_err(sql_error)?])
            .map_err(sql_error)?;
        tx.execute("INSERT INTO owner_ask_daily(agent_id,day,asked) VALUES (?1,?2,1)
            ON CONFLICT(agent_id,day) DO UPDATE SET asked=asked+1",
            params![ask.agent_id, cohort(&ask)?]).map_err(sql_error)?;
        if let Some(generation) = generation {
            tx.execute("INSERT INTO owner_ask_chat(ask_id,generation) VALUES (?1,?2)",
                params![ask.id, generation]).map_err(sql_error)?;
        }
        audit(&tx, &ask, "owner_ask_asked", now)?;
        tx.commit().map_err(sql_error)?;
        self.publish_audit(&ask, "owner_ask_asked");
        Ok(ask)
    }

    pub fn get(&self, id: &str) -> Result<Option<Ask>> {
        // Bind first: in `&expr?` the expected `rusqlite::Connection` reaches the `?`
        // value itself, so the Windows wrapper's Deref coercion never applies.
        let conn = self.connection()?;
        get(&conn, id)
    }

    pub fn due(&self, now: DateTime<Utc>) -> Result<Vec<Ask>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM owner_asks
            WHERE state IN ('waiting','sending') AND expires_at<=?1 ORDER BY expires_at,id LIMIT 500"))
            .map_err(sql_error)?;
        let rows = stmt.query_map([now.timestamp_millis()], row).map_err(sql_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql_error)
    }

    /// Claim delivery without granting an answer. Answers and timeouts can win
    /// while the network send is in flight; finishing delivery cannot reopen it.
    pub fn begin_sending(&self, id: &str) -> Result<bool> {
        self.connection()?.execute("UPDATE owner_asks SET state='sending' WHERE id=?1 AND state='waiting' AND delivered_surface IS NULL",
            [id]).map(|n| n == 1).map_err(sql_error)
    }

    pub fn finish_sending(&self, id: &str, surface: &str) -> Result<bool> {
        validate_label(surface)?;
        self.connection()?.execute("UPDATE owner_asks SET state='waiting',delivered_surface=?2
            WHERE id=?1 AND state='sending'", params![id, surface]).map(|n| n == 1).map_err(sql_error)
    }

    /// Returns None when another resolver already won. Identity/role checks
    /// belong to the authenticated answer handler, before constructing this input.
    pub fn answer(&self, id: &str, input: VerifiedAnswer<'_>, now: DateTime<Utc>) -> Result<Option<Ask>> {
        self.answer_inner(id, input, now, false)
    }

    pub(crate) fn answer_and_queue_chat(&self, id: &str, input: VerifiedAnswer<'_>, now: DateTime<Utc>) -> Result<Option<Ask>> {
        self.answer_inner(id, input, now, true)
    }

    fn answer_inner(&self, id: &str, input: VerifiedAnswer<'_>, now: DateTime<Utc>, queue_chat: bool) -> Result<Option<Ask>> {
        if duduclaw_core::HumanPrincipal::user(input.by).is_none() { return Err("invalid answer identity".into()); }
        validate_label(input.surface)?;
        self.resolve(id, now, queue_chat, |ask| {
            if queue_chat && ask.kind != "chat" { return Err("not a chat ask".into()); }
            if !ask.state.answerable() { return Ok(false); }
            match input.answer {
                Answer::Option(index) => {
                    if index >= ask.options.len() { return Err("invalid answer option".into()); }
                    ask.picked_index = Some(index);
                    ask.state = State::AnsweredOption;
                }
                Answer::Text(text) => {
                    validate_text(&text, 2000)?;
                    ask.free_text = true;
                    ask.answer_text = Some(mask_derived_text(&text));
                    ask.state = State::AnsweredText;
                }
            }
            if input.elsewhere { ask.state = State::AnsweredElsewhere; }
            ask.answered_by = Some(input.by.into());
            ask.answered_surface = Some(input.surface.into());
            Ok(true)
        })
    }

    pub fn timeout(&self, id: &str, now: DateTime<Utc>) -> Result<Option<Ask>> {
        self.resolve(id, now, false, |ask| {
            if !ask.state.pending() || ask.expires_at > now.timestamp_millis() { return Ok(false); }
            // Re-read mutable admin policy. Once narrowed, an existing question
            // cannot acquire automatic continuation through a later widening.
            let config = Config::load(&self.home, &ask.agent_id);
            if config.enabled && config.timeout_action == TimeoutAction::Default
                && ask.timeout_action == TimeoutAction::Default {
                ask.state = State::TimeoutDefault;
                ask.picked_index = Some(ask.default_index);
            } else { ask.state = State::TimeoutPaused; }
            Ok(true)
        })
    }

    pub fn cancel(&self, id: &str, now: DateTime<Utc>) -> Result<Option<Ask>> {
        self.resolve(id, now, false, |ask| {
            if !ask.state.answerable() { return Ok(false); }
            ask.state = State::Cancelled;
            Ok(true)
        })
    }

    /// Work cancellation may race an answer; resolved data must not resurrect
    /// a stopped/deleted source. Aggregate answer counts remain historical.
    pub(crate) fn cancel_work(&self, id: &str, now: DateTime<Utc>) -> Result<Option<Ask>> {
        self.resolve(id, now, false, |ask| {
            if ask.kind == "chat" || ask.state == State::Cancelled { return Ok(false); }
            ask.state = State::Cancelled;
            Ok(true)
        })
    }

    /// Admin changes can narrow even a resolved-but-not-yet-consumed default.
    pub(crate) fn restrict_timeout(&self, id: &str) -> Result<()> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
        let Some(ask) = get(&tx, id)? else { return Ok(()); };
        let config = Config::load(&self.home, &ask.agent_id);
        if ask.state != State::TimeoutDefault || (config.enabled && config.timeout_action == TimeoutAction::Default) { return Ok(()); }
        tx.execute("UPDATE owner_asks SET state='timeout_paused',picked_index=NULL WHERE id=?1 AND state='timeout_default'", [id]).map_err(sql_error)?;
        tx.execute("UPDATE owner_ask_daily SET timeout_default=timeout_default-1,timeout_paused=timeout_paused+1
            WHERE agent_id=?1 AND day=?2", params![ask.agent_id, cohort(&ask)?]).map_err(sql_error)?;
        tx.execute("UPDATE owner_ask_timeouts SET notice_sent=0,done=0 WHERE ask_id=?1", [id]).map_err(sql_error)?;
        let mut paused = ask; paused.state = State::TimeoutPaused; paused.picked_index = None;
        audit(&tx, &paused, "owner_ask_timeout", Utc::now())?;
        tx.commit().map_err(sql_error)
    }

    pub(crate) fn cancel_resolved(&self, id: &str, now: DateTime<Utc>) -> Result<Option<Ask>> {
        self.resolve(id, now, false, |ask| {
            if ask.state == State::Cancelled { return Ok(false); }
            ask.state = State::Cancelled;
            Ok(true)
        })
    }

    fn resolve(&self, id: &str, now: DateTime<Utc>, queue_chat: bool, change: impl FnOnce(&mut Ask) -> Result<bool>)
        -> Result<Option<Ask>> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
        let Some(mut ask) = get(&tx, id)? else { return Ok(None); };
        let previous = ask.state;
        if !change(&mut ask)? { return Ok(None); }
        ask.resolved_at = Some(now.timestamp_millis());
        let changed = tx.execute("UPDATE owner_asks SET state=?2,picked_index=?3,free_text=?4,answer_text=?5,
            answered_by=?6,answered_surface=?7,resolved_at=?8 WHERE id=?1 AND state=?9",
            params![id, ask.state.as_str(), ask.picked_index, ask.free_text, ask.answer_text,
                ask.answered_by, ask.answered_surface, ask.resolved_at, previous.as_str()]).map_err(sql_error)?;
        if changed != 1 { return Ok(None); }
        let answered = matches!(ask.state, State::AnsweredOption | State::AnsweredText | State::AnsweredElsewhere);
        let option = answered && ask.picked_index.is_some();
        let picked_default = option && ask.picked_index == Some(ask.default_index);
        let event = match ask.state {
            State::TimeoutDefault | State::TimeoutPaused => "owner_ask_timeout",
            State::Cancelled => "owner_ask_cancelled",
            _ => "owner_ask_answered",
        };
        let updated = tx.execute("UPDATE owner_ask_daily SET answered=answered+?3,
            option_answers=option_answers+?4,picked_default=picked_default+?5,
            timeout_default=timeout_default+?6,timeout_paused=timeout_paused+?7
            WHERE agent_id=?1 AND day=?2", params![ask.agent_id, cohort(&ask)?, answered as i64,
                option as i64, picked_default as i64, (ask.state == State::TimeoutDefault) as i64,
                (ask.state == State::TimeoutPaused) as i64 - (previous == State::TimeoutPaused) as i64])
            .map_err(sql_error)?;
        if updated != 1 { return Err("owner ask daily cohort missing".into()); }
        if queue_chat && answered {
            tx.execute("INSERT OR IGNORE INTO owner_ask_chat_resume(ask_id,state) VALUES (?1,'pending')", [id]).map_err(sql_error)?;
        }
        if matches!(ask.state, State::TimeoutDefault | State::TimeoutPaused) {
            tx.execute("INSERT OR IGNORE INTO owner_ask_timeouts(ask_id) VALUES (?1)", [id]).map_err(sql_error)?;
        }
        audit(&tx, &ask, event, now)?;
        tx.commit().map_err(sql_error)?;
        self.publish_audit(&ask, event);
        Ok(Some(ask))
    }

    pub fn daily(&self, from: NaiveDate, through: NaiveDate) -> Result<Vec<Daily>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare("SELECT agent_id,day,asked,answered,option_answers,picked_default,
            timeout_default,timeout_paused FROM owner_ask_daily WHERE day>=?1 AND day<=?2 ORDER BY agent_id,day")
            .map_err(sql_error)?;
        let rows = stmt.query_map(params![from.to_string(), through.to_string()], |r| Ok(Daily {
            agent_id: r.get(0)?, day: r.get(1)?, asked: r.get(2)?, answered: r.get(3)?,
            option_answers: r.get(4)?, picked_default: r.get(5)?, timeout_default: r.get(6)?, timeout_paused: r.get(7)?,
        })).map_err(sql_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql_error)
    }

    /// Called by session retention integration after stopping pending work.
    /// Historical aggregates and content-free audit evidence intentionally stay.
    pub fn purge_session(&self, session: &str) -> Result<usize> {
        self.connection()?.execute("DELETE FROM owner_asks WHERE session_id=?1", [session]).map_err(sql_error)
    }

    pub fn purge_expired_content(&self, now: DateTime<Utc>) -> Result<usize> {
        let cutoff = now.checked_sub_signed(chrono::Duration::days(180)).ok_or("invalid retention date")?;
        self.connection()?.execute("DELETE FROM owner_asks WHERE asked_at<=?1", [cutoff.timestamp_millis()]).map_err(sql_error)
    }

    fn publish_audit(&self, ask: &Ask, event: &str) {
        // The atomic SQLite audit is authoritative even if the shared audit
        // sink fails after commit. Never log question, option or answer text.
        duduclaw_security::audit::append_audit_event(&self.home,
            &duduclaw_security::audit::AuditEvent::new(event, &ask.agent_id,
                duduclaw_security::audit::Severity::Info, metadata(ask)));
    }
}

fn get(conn: &rusqlite::Connection, id: &str) -> Result<Option<Ask>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM owner_asks WHERE id=?1"), [id], row)
        .optional().map_err(sql_error)
}

fn action_name(action: TimeoutAction) -> &'static str {
    match action { TimeoutAction::Default => "default", TimeoutAction::Pause => "pause" }
}

fn cohort(ask: &Ask) -> Result<String> {
    DateTime::<Utc>::from_timestamp_millis(ask.asked_at).map(|t| t.date_naive().to_string())
        .ok_or_else(|| "invalid owner ask timestamp".into())
}

fn metadata(ask: &Ask) -> serde_json::Value {
    serde_json::json!({"id": ask.id, "agent_id": ask.agent_id, "kind": ask.kind, "ref_id": ask.ref_id,
        "state": ask.state, "surface": ask.answered_surface.as_ref().or(ask.delivered_surface.as_ref()),
        "answered_by": ask.answered_by, "picked_index": ask.picked_index, "default_index": ask.default_index})
}

fn audit(tx: &Transaction<'_>, ask: &Ask, event: &str, now: DateTime<Utc>) -> Result<()> {
    tx.execute("INSERT INTO owner_ask_audit(ask_id,event,at,metadata_json) VALUES (?1,?2,?3,?4)",
        params![ask.id, event, now.timestamp_millis(), metadata(ask).to_string()]).map_err(sql_error)?;
    Ok(())
}

fn validate_text(text: &str, max: usize) -> Result<()> {
    if text.trim().is_empty() || text.chars().count() > max || text.contains('\0') {
        Err("invalid owner ask text".into())
    } else { Ok(()) }
}

fn validate_label(text: &str) -> Result<()> { validate_text(text, 512) }

fn validate_arguments(args: &AskArguments) -> Result<()> {
    validate_text(&args.question, 1000)?;
    if !(2..=4).contains(&args.options.len()) { return Err("owner ask requires 2–4 options".into()); }
    if args.default_option >= args.options.len() { return Err("invalid default option".into()); }
    for option in &args.options { validate_text(option, 60)?; }
    Ok(())
}

#[cfg(test)]
mod tests;
