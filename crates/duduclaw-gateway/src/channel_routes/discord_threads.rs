//! Durable receipts for threads started from an authorized Discord message.

use std::path::Path;

use duduclaw_core::private_sqlite::{self, Access};
use rusqlite::{Connection, OptionalExtension, params};

use super::{Grant, InboundRoute, Subject, commit_local, fingerprint};

const DATABASE: &str = "discord-thread-routes.db";

fn key(child: &Subject) -> Option<String> {
    fingerprint(child).ok()
}

fn open(home: &Path) -> Result<Connection, String> {
    let conn = private_sqlite::open(home, DATABASE, Access::Create)
        .map_err(|_| "thread routing receipt unavailable")?
        .ok_or("thread routing receipt unavailable")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_receipt (
             key TEXT PRIMARY KEY, guild TEXT NOT NULL, parent TEXT NOT NULL, message TEXT NOT NULL,
             incarnation INTEGER NOT NULL, binding TEXT NOT NULL, provider_id TEXT,
             state TEXT NOT NULL CHECK(state IN ('creating', 'ready', 'needs_reconciliation'))
         );
         CREATE TABLE IF NOT EXISTS thread_attempt (
             receipt TEXT PRIMARY KEY REFERENCES thread_receipt(key), title TEXT NOT NULL
         );",
    )
    .map_err(|_| "thread routing receipt unavailable")?;
    Ok(conn)
}

/// Record provider-confirmed compensation without deleting the audit trail.
pub(crate) fn record_compensated(home: &Path, key: &str, thread: &str) -> Result<(), String> {
    let conn = open(home)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_compensation (
         receipt TEXT PRIMARY KEY REFERENCES thread_receipt(key),
         provider_id TEXT NOT NULL, confirmed_at INTEGER NOT NULL
    )",
    )
    .map_err(|_| "thread compensation unavailable")?;
    let changed = conn
        .execute(
            "INSERT OR IGNORE INTO thread_compensation
         SELECT key,provider_id,unixepoch() FROM thread_receipt
         WHERE key=?1 AND provider_id=?2 AND state='needs_reconciliation'",
            params![key, thread],
        )
        .map_err(|_| "thread compensation unavailable")?;
    if changed == 1 {
        Ok(())
    } else {
        Err("thread receipt changed".into())
    }
}

/// Reserve this provider operation before POST. A repeated attempt or an
/// interrupted POST must be reconciled with Discord before starting again.
pub(crate) fn reserve(
    home: &Path,
    parent: &InboundRoute,
    guild: &str,
    message: &str,
    title: &str,
) -> Result<String, String> {
    let mut child = parent.2.clone();
    child.conversation = format!("discord:thread:{message}");
    let key = key(&child).ok_or("thread routing receipt unavailable")?;
    commit_local(home, parent, || {
        let mut conn = open(home)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| "thread routing receipt unavailable")?;
        let count = tx
            .execute(
                "INSERT OR IGNORE INTO thread_receipt VALUES (?1,?2,?3,?4,?5,?6,NULL,'creating')",
                params![
                    key,
                    guild,
                    parent.2.conversation,
                    message,
                    parent.revision(),
                    parent.owner_digest()
                ],
            )
            .map_err(|_| "thread routing receipt unavailable")?;
        if count != 1 {
            return Err("thread creation is already recorded".into());
        }
        tx.execute(
            "INSERT INTO thread_attempt VALUES (?1,?2)",
            params![key, title],
        )
        .map_err(|_| "thread routing receipt unavailable")?;
        tx.commit()
            .map_err(|_| "thread routing receipt unavailable".into())
    })?;
    Ok(key)
}

pub(crate) fn record(
    home: &Path,
    key: &str,
    created: Option<&str>,
    ready: bool,
) -> Result<(), String> {
    let conn = open(home)?;
    let state = if ready {
        "ready"
    } else {
        "needs_reconciliation"
    };
    let count = conn.execute(
        "UPDATE thread_receipt SET provider_id=?2, state=?3 WHERE key=?1
             AND (state='creating' OR (state='ready' AND ?3='needs_reconciliation' AND provider_id=?2))",
        params![key, created, state],
    ).map_err(|_| "thread routing receipt unavailable")?;
    if count != 1 {
        return Err("thread creation receipt changed".into());
    }
    Ok(())
}

pub(crate) fn verified_source(
    home: &Path,
    route: &InboundRoute,
    parent: &str,
    guild: &str,
) -> bool {
    let Ok(Some(conn)) = private_sqlite::open(home, DATABASE, Access::ReadOnly) else {
        return false;
    };
    let Some(key) = key(&route.2) else {
        return false;
    };
    let Some(message) = route.2.conversation.strip_prefix("discord:thread:") else {
        return false;
    };
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_receipt WHERE key=?1 AND parent=?2
         AND guild=?3 AND message=?4 AND provider_id=message AND state='ready' AND incarnation=?5)",
        params![
            key,
            format!("discord:{parent}"),
            guild,
            message,
            route.revision()
        ],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

pub(super) fn inherited(home: &Path, child: &Subject, grants: Vec<Grant>) -> Option<Grant> {
    if child.channel != "discord" {
        return None;
    }
    let message = child.conversation.strip_prefix("discord:thread:")?;
    let conn = private_sqlite::open(home, DATABASE, Access::ReadOnly)
        .ok()
        .flatten()?;
    let (guild, parent, incarnation, binding): (String, String, u64, String) = conn
        .query_row(
            "SELECT guild, parent, incarnation, binding FROM thread_receipt
         WHERE key=?1 AND message=?2 AND provider_id=message AND state='ready'",
            params![key(child)?, message],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .ok()
        .flatten()?;
    // Read the published policy, not the adapter's settings cache.
    let channels = crate::session_origin::store::open_existing_sessions(
        home,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    let setting = |scope: &str, option: &str| {
        channels.query_row(
            "SELECT value FROM channel_settings WHERE channel_type='discord' AND scope_id=?1 AND key=?2",
            params![scope, option], |row| row.get::<_, String>(0),
        ).optional().ok()
    };
    let scoped = |option| Some(setting(&guild, option)?.or(setting("global", option)?));
    let list = |value: Option<String>| {
        value
            .map(|value| serde_json::from_str::<Vec<String>>(&value))
            .transpose()
            .ok()
            .map(Option::unwrap_or_default)
    };
    let guilds = list(setting("global", "allowed_guilds")?)?;
    let parents = list(scoped("allowed_channels")?)?;
    let users = list(setting("global", "allowed_users")?)?;
    let blocked = list(setting("global", "blocked_users")?)?;
    let parent_id = parent.strip_prefix("discord:")?;
    if scoped(crate::channel_settings::keys::AUTO_THREAD)?.as_deref() != Some("true")
        || (!guilds.is_empty() && !guilds.contains(&guild))
        || (!parents.is_empty() && !parents.iter().any(|id| id == parent_id))
        || (!users.is_empty() && !users.contains(&child.sender) && !users.contains(&parent))
        || blocked
            .iter()
            .any(|id| id == &child.sender || id == &child.conversation || id == &parent)
    {
        return None;
    }
    let expected = Subject {
        conversation: parent,
        ..child.clone()
    };
    let mut grant = grants.into_iter().find(|grant| {
        grant.incarnation == incarnation
            && grant.binding.subject == expected
            && fingerprint(&grant.binding).ok().as_deref() == Some(binding.as_str())
    })?;
    grant.binding.subject = child.clone();
    Some(grant)
}
