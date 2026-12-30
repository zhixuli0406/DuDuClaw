use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::autopilot_store::delivery_failures;

use super::{CleanupProof, Config, DeviceKeys, Identity, UNAVAILABLE};

pub(super) const LIFETIME: i64 = 15 * 60;
const MAX_ATTEMPTS: i64 = 5;
const RETENTION: i64 = 30 * 86400;
const DEVICES: i64 = 10;

const DB_NAME: &str = "web-push.db";

pub(super) fn open(home: &Path) -> Result<crate::fs_safe::sqlite::Connection, &'static str> {
    let root = crate::fs_safe::SafeDir::open_nofollow(home, false).map_err(|_| UNAVAILABLE)?;
    let dir = root.private_child_dir("web-push", false).map_err(|_| UNAVAILABLE)?.ok_or(UNAVAILABLE)?;
    #[cfg(not(unix))]
    let _ = &dir;
    let private = home.join("web-push");
    #[cfg(unix)]
    verify_private_files(&dir, &private)?;
    let mut conn = crate::fs_safe::sqlite::open(&private, DB_NAME).map_err(|_| UNAVAILABLE)?;
    #[cfg(unix)]
    verify_private_files(&dir, &private)?;
    conn.busy_timeout(std::time::Duration::ZERO).map_err(|_| UNAVAILABLE)?;
    // The secure opener checks any sidecars before SQLite can recover them.
    // Keep a crash-safe rollback journal and refuse persistent/WAL modes.
    let journal: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0)).map_err(|_| UNAVAILABLE)?;
    if journal != "delete" {
        return Err(UNAVAILABLE);
    }
    conn.pragma_update(None, "secure_delete", true).map_err(|_| UNAVAILABLE)?;
    schema(&conn).map_err(|_| UNAVAILABLE)?;
    if !delivery_failures::schema_is_current(&conn).map_err(|_| UNAVAILABLE)? {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| UNAVAILABLE)?;
        delivery_failures::install_schema(&tx).map_err(|_| UNAVAILABLE)?;
        tx.commit().map_err(|_| UNAVAILABLE)?;
    }
    Ok(conn)
}

pub(super) fn read(home: &Path) -> Result<Option<crate::fs_safe::sqlite::Connection>, &'static str> {
    use crate::fs_safe::sqlite::{self, Access};
    let root = crate::fs_safe::SafeDir::open_nofollow(home, false).map_err(|_| UNAVAILABLE)?;
    let Some(dir) = root.private_child_dir("web-push", false).map_err(|_| UNAVAILABLE)? else {
        return Ok(None);
    };
    #[cfg(not(unix))]
    let _ = &dir;
    let directory = home.join("web-push");
    match std::fs::symlink_metadata(directory.join(DB_NAME)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE),
        Ok(_) => (),
    }
    #[cfg(unix)]
    verify_private_files(&dir, &directory)?;
    let conn = sqlite::open_existing(&directory, DB_NAME, Access::ReadOnly).map_err(|_| UNAVAILABLE)?;
    #[cfg(unix)]
    verify_private_files(&dir, &directory)?;
    if !delivery_failures::schema_is_current(&conn).map_err(|_| UNAVAILABLE)? {
        return Ok(None);
    }
    Ok(Some(conn))
}

#[cfg(unix)]
fn verify_private_files(safe_dir: &crate::fs_safe::SafeDir, dir: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let uid = nix::unistd::geteuid().as_raw();
    let dir_meta = safe_dir.metadata().map_err(|_| UNAVAILABLE)?;
    if dir_meta.uid() != uid || dir_meta.mode() & 0o7777 != 0o700 {
        return Err(UNAVAILABLE);
    }
    #[cfg(target_os = "macos")]
    {
        use duduclaw_core::identity_token::reject_macos_acl;
        reject_macos_acl(&std::fs::File::from(safe_dir.duplicate_fd().map_err(|_| UNAVAILABLE)?))
            .map_err(|_| UNAVAILABLE)?;
    }
    for name in [DB_NAME, "web-push.db-journal", "web-push.db-wal", "web-push.db-shm"] {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(meta) if meta.is_file() && meta.uid() == uid
                && meta.nlink() == 1 && meta.mode() & 0o7777 == 0o600 =>
            {
                #[cfg(target_os = "macos")]
                {
                    use duduclaw_core::identity_token::reject_macos_acl;
                    let file = safe_dir
                        .open_read_checked(name, true)
                        .map_err(|_| UNAVAILABLE)?
                        .ok_or(UNAVAILABLE)?;
                    reject_macos_acl(&file).map_err(|_| UNAVAILABLE)?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(UNAVAILABLE),
        }
    }
    Ok(())
}

pub(super) fn schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS web_push_devices (
            id TEXT PRIMARY KEY,
            tenant TEXT NOT NULL,
            member TEXT NOT NULL,
            session TEXT NOT NULL,
            epoch INTEGER NOT NULL,
            department TEXT,
            base TEXT NOT NULL,
            vapid_key TEXT NOT NULL,
            proof_hash BLOB NOT NULL,
            endpoint TEXT UNIQUE,
            p256dh BLOB,
            auth BLOB,
            expires INTEGER NOT NULL,
            valid_until INTEGER NOT NULL,
            after_sequence INTEGER,
            revoked INTEGER
        );
        CREATE INDEX IF NOT EXISTS web_push_devices_member
            ON web_push_devices (tenant, member) WHERE revoked IS NULL;
        CREATE TABLE IF NOT EXISTS web_push_attempts (
            attempt TEXT PRIMARY KEY,
            device TEXT NOT NULL UNIQUE
        );
        CREATE TABLE IF NOT EXISTS web_push_retired_sessions (
            tenant TEXT NOT NULL, base TEXT NOT NULL, member TEXT NOT NULL,
            session TEXT NOT NULL, epoch INTEGER NOT NULL,
            PRIMARY KEY (tenant, base, member, session, epoch)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS web_push_cursor (
            tenant TEXT PRIMARY KEY,
            sequence INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS web_push_vapid (
            audience TEXT PRIMARY KEY,
            public_key TEXT NOT NULL,
            subject TEXT NOT NULL,
            jwt TEXT NOT NULL,
            refresh_at INTEGER NOT NULL,
            expires INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS web_push_receipts (
            tenant TEXT NOT NULL,
            notification TEXT NOT NULL,
            device TEXT NOT NULL,
            expires INTEGER NOT NULL,
            state TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            due INTEGER NOT NULL,
            last_result TEXT,
            PRIMARY KEY (tenant, notification, device)
        );
        CREATE INDEX IF NOT EXISTS web_push_due
            ON web_push_receipts (tenant, due) WHERE state IN ('queued','retry','sending');",
    )
}

fn attempt_key(who: &Identity<'_>, config: &Config, attempt: &str) -> String {
    use std::fmt::Write;

    // UUID-only keys from the earlier candidate cannot collide with this namespace.
    // Length-prefixed components and a distinct null marker keep tuples unambiguous.
    let epoch = who.epoch.to_string();
    let mut key = String::from("v2:");
    for field in [
        Some(who.tenant), Some(who.member), Some(who.session), Some(epoch.as_str()),
        who.department, Some(config.base.as_str()), Some(config.public_key.as_str()), Some(attempt),
    ] {
        match field {
            Some(value) => write!(&mut key, "{}:{value}", value.len()).expect("write to String"),
            None => key.push('-'),
        }
    }
    key
}

pub(super) fn reserve(
    conn: &mut Connection,
    identity: &Identity<'_>,
    config: &Config,
    attempt: &str,
) -> rusqlite::Result<Option<(String, CleanupProof)>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if retired(&tx, identity, config.base.as_str())? {
        return Ok(None);
    }
    let key = attempt_key(identity, config, attempt);
    let existing: Option<String> = tx.query_row(
        "SELECT d.id FROM web_push_attempts a JOIN web_push_devices d ON d.id=a.device
         WHERE a.attempt IN (?1,?2) AND d.tenant=?3 AND d.member=?4 AND d.session=?5
           AND d.epoch=?6 AND d.department IS ?7 AND d.base=?8 AND d.vapid_key=?9
         ORDER BY (a.attempt=?1) DESC LIMIT 1",
        params![key, attempt, identity.tenant, identity.member, identity.session, identity.epoch,
            identity.department, config.base.as_str(), config.public_key],
        |row| row.get(0),
    ).optional()?;
    if let Some(device) = existing {
        let proof = config.cleanup_proof(&device);
        let eligible = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM web_push_devices
             WHERE id=?1 AND tenant=?2 AND member=?3 AND session=?4 AND epoch=?5 AND department IS ?6
               AND base=?7 AND vapid_key=?8 AND proof_hash=?9 AND after_sequence IS NULL
               AND revoked IS NULL AND expires>unixepoch())",
            params![device, identity.tenant, identity.member, identity.session, identity.epoch,
                identity.department, config.base.as_str(), config.public_key, proof_hash(&proof)],
            |row| row.get::<_, bool>(0),
        )?;
        return Ok(eligible.then_some((device, proof)));
    }
    // Only first-use attempts consume quota. A lost reply leaves no endpoint
    // and a retry does not extend the original reservation.
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM web_push_devices WHERE tenant=?1 AND member=?2 AND revoked IS NULL
         AND expires>unixepoch()",
        params![identity.tenant, identity.member],
        |r| r.get(0),
    )?;
    if count >= DEVICES {
        return Ok(None);
    }
    let device = uuid::Uuid::new_v4().to_string();
    let proof = config.cleanup_proof(&device);
    tx.execute(
        "INSERT INTO web_push_devices
          (id, tenant, member, session, epoch, department, base, vapid_key, proof_hash, expires, valid_until)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,unixepoch()+300,unixepoch()+300)",
        params![device, identity.tenant, identity.member, identity.session, identity.epoch,
            identity.department, config.base.as_str(), config.public_key, proof_hash(&proof)],
    )?;
    tx.execute("INSERT INTO web_push_attempts VALUES (?1,?2)", params![key, device])?;
    tx.commit()?;
    Ok(Some((device, proof)))
}

pub(super) fn activate(
    conn: &Connection, inbox: &Connection, who: &Identity<'_>,
    config: &Config, id: &str, attempt: &str, keys: &DeviceKeys, expires: i64,
) -> rusqlite::Result<bool> {
    let head = inbox.query_row(
        "SELECT COALESCE(max(sequence),0) FROM member_notifications WHERE tenant_id=?1",
        [who.tenant], |r| r.get::<_, i64>(0),
    )?;
    // A repeat of the same activation preserves its original watermark and expiry.
    conn.execute(
        "UPDATE web_push_devices SET expires=CASE WHEN after_sequence IS NULL THEN ?10 ELSE expires END,
               valid_until=CASE WHEN after_sequence IS NULL THEN ?10 ELSE valid_until END,
               after_sequence=COALESCE(after_sequence,?8), endpoint=?11,p256dh=?12,auth=?13
         WHERE id=?1 AND tenant=?2 AND member=?3 AND session=?4 AND epoch=?5 AND department IS ?6
           AND base=?7 AND vapid_key=?9 AND revoked IS NULL AND expires>unixepoch() AND ?10>unixepoch()
           AND NOT EXISTS (SELECT 1 FROM web_push_retired_sessions
             WHERE tenant=?2 AND base=?7 AND member=?3 AND session=?4 AND epoch=?5)
           AND EXISTS(SELECT 1 FROM web_push_attempts a WHERE a.device=?1 AND a.attempt IN (?14,?15))
           AND (after_sequence IS NULL OR (endpoint=?11 AND p256dh=?12 AND auth=?13))",
        params![id, who.tenant, who.member, who.session, who.epoch, who.department,
            config.base.as_str(), head, config.public_key, expires, keys.endpoint, keys.p256dh, keys.auth,
            attempt_key(who, config, attempt), attempt],
    ).map(|n| n == 1)
}

pub(super) fn active(conn: &Connection, who: &Identity<'_>, config: &Config, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM web_push_devices
         WHERE id=?1 AND tenant=?2 AND member=?3 AND session=?4 AND epoch=?5 AND department IS ?6
           AND base=?7 AND vapid_key=?8 AND revoked IS NULL AND after_sequence IS NOT NULL
           AND expires>unixepoch())",
        params![id, who.tenant, who.member, who.session, who.epoch, who.department,
            config.base.as_str(), config.public_key],
        |r| r.get(0),
    )
}

fn proof_hash(proof: &CleanupProof) -> Vec<u8> {
    Sha256::digest(proof.0.as_ref()).to_vec()
}

pub(super) fn revoke(conn: &Connection, tenant: &str, base: &str, id: &str, proof: &CleanupProof) -> rusqlite::Result<bool> {
    conn.execute(
        "UPDATE web_push_devices SET revoked=COALESCE(revoked,unixepoch()),endpoint=NULL,p256dh=NULL,auth=NULL
         WHERE tenant=?1 AND base=?2 AND id=?3 AND proof_hash=?4",
        params![tenant, base, id, proof_hash(proof)],
    ).map(|matched| matched == 1)
}

pub(super) fn retired_device(
    conn: &Connection, tenant: &str, base: &str, id: &str, proof: &CleanupProof,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM web_push_devices d JOIN web_push_retired_sessions r
         USING (tenant, base, member, session, epoch)
         WHERE d.tenant=?1 AND d.base=?2 AND d.id=?3 AND d.proof_hash=?4)",
        params![tenant, base, id, proof_hash(proof)], |row| row.get(0),
    )
}

fn retired(conn: &Connection, who: &Identity<'_>, base: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM web_push_retired_sessions
         WHERE tenant=?1 AND base=?2 AND member=?3 AND session=?4 AND epoch=?5)",
        params![who.tenant, base, who.member, who.session, who.epoch], |row| row.get(0),
    )
}

pub(super) fn retire(conn: &mut Connection, who: &Identity<'_>, base: &str) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A refresh can retain the same login session, so an access-token
    // expiration alone is never a safe retention bound for this row.
    tx.execute(
        "INSERT INTO web_push_retired_sessions VALUES (?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
        params![who.tenant, base, who.member, who.session, who.epoch],
    )?;
    tx.execute(
        "UPDATE web_push_devices SET revoked=COALESCE(revoked,unixepoch()),endpoint=NULL,p256dh=NULL,auth=NULL
         WHERE tenant=?1 AND base=?2 AND member=?3 AND session=?4 AND epoch=?5",
        params![who.tenant, base, who.member, who.session, who.epoch],
    )?;
    tx.commit()
}

pub(super) struct DeliveryDevice {
    pub member: String,
    pub session: String,
    pub epoch: u64,
    pub department: Option<String>,
}

pub(super) fn delivery_device_vapid_key(
    conn: &Connection, tenant: &str, base: &str, id: &str, proof: &CleanupProof,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT vapid_key FROM web_push_devices
         WHERE tenant=?1 AND base=?2 AND id=?3 AND proof_hash=?4
           AND revoked IS NULL AND endpoint IS NOT NULL AND after_sequence IS NOT NULL AND expires>unixepoch()",
        params![tenant, base, id, proof_hash(proof)],
        |row| row.get(0),
    ).optional()
}

pub(super) fn delivery_device(
    conn: &Connection, tenant: &str, base: &str, public_key: &str, id: &str, proof: &CleanupProof,
) -> rusqlite::Result<Option<DeliveryDevice>> {
    conn.query_row(
        "SELECT member, session, epoch, department FROM web_push_devices
         WHERE tenant=?1 AND base=?2 AND vapid_key=?3 AND id=?4 AND proof_hash=?5
           AND revoked IS NULL AND endpoint IS NOT NULL AND after_sequence IS NOT NULL AND expires>unixepoch()",
        params![tenant, base, public_key, id, proof_hash(proof)],
        |row| Ok(DeliveryDevice { member: row.get(0)?, session: row.get(1)?, epoch: row.get(2)?, department: row.get(3)? }),
    ).optional()
}

pub(super) fn vapid(
    conn: &mut Connection, audience: &str, config: &Config, subject: &str, now: i64,
    sign: impl FnOnce(i64) -> Result<String, &'static str>,
) -> Result<String, &'static str> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| UNAVAILABLE)?;
    tx.execute(
        "DELETE FROM web_push_vapid WHERE expires<=?1 OR public_key<>?2 OR subject<>?3",
        params![now, config.public_key, subject],
    ).map_err(|_| UNAVAILABLE)?;
    let existing = tx.query_row(
        "SELECT jwt FROM web_push_vapid WHERE audience=?1 AND refresh_at>?2 AND expires<=?3",
        params![audience, now, now + 86400], |r| r.get(0),
    ).optional().map_err(|_| UNAVAILABLE)?;
    let jwt = match existing {
        Some(jwt) => jwt,
        None => {
            let expires = now + 7200;
            let jwt = sign(expires)?;
            tx.execute(
                "INSERT INTO web_push_vapid VALUES (?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(audience) DO UPDATE SET jwt=excluded.jwt,refresh_at=excluded.refresh_at,expires=excluded.expires",
                params![audience, config.public_key, subject, jwt, now + 5400, expires],
            ).map_err(|_| UNAVAILABLE)?;
            jwt
        }
    };
    tx.commit().map_err(|_| UNAVAILABLE)?;
    Ok(jwt)
}

/// The caller holds an Inbox write reservation through the independent
/// cursor/outbox commit. Inbox writers and browser activation cannot pass it.
pub(super) fn scan(conn: &mut Connection, inbox: &Connection, tenant: &str, config: &Config, now: i64) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "DELETE FROM web_push_vapid WHERE expires<=?1 OR public_key<>?2 OR subject<>?3",
        params![now, config.public_key, config.base.origin().ascii_serialization()],
    )?;
    tx.execute(
        "UPDATE web_push_devices SET revoked=?2,endpoint=NULL,p256dh=NULL,auth=NULL
         WHERE tenant=?1 AND revoked IS NULL AND (expires<=?2 OR base<>?3 OR vapid_key<>?4)",
        params![tenant, now, config.base.as_str(), config.public_key],
    )?;
    tx.execute(
        "UPDATE web_push_receipts SET state=CASE WHEN state='sending' OR last_result='unknown'
               THEN 'unknown' ELSE 'canceled' END
         WHERE tenant=?1 AND state IN ('queued','retry','sending') AND NOT EXISTS (
           SELECT 1 FROM web_push_devices d WHERE d.id=device AND d.tenant=?1 AND d.revoked IS NULL)",
        [tenant],
    )?;
    tx.execute(
        "UPDATE web_push_receipts SET state=CASE WHEN state='sending' OR last_result='unknown'
               THEN 'unknown' ELSE 'expired' END
         WHERE tenant=?1 AND state IN ('queued','retry','sending') AND expires<=?2",
        params![tenant, now],
    )?;
    tx.execute("DELETE FROM web_push_receipts WHERE tenant=?1 AND expires<?2", params![tenant, now - RETENTION])?;
    tx.execute("DELETE FROM web_push_devices WHERE tenant=?1 AND revoked<?2", params![tenant, now - RETENTION])?;
    tx.execute(
        "DELETE FROM web_push_attempts WHERE NOT EXISTS(SELECT 1 FROM web_push_devices d WHERE d.id=web_push_attempts.device)",
        [],
    )?;

    let cursor = tx.query_row("SELECT sequence FROM web_push_cursor WHERE tenant=?1", [tenant], |r| r.get::<_, i64>(0))
        .optional()?;
    let start = match cursor {
        Some(cursor) => cursor,
        None => {
            // First deployment skips anything before the earliest live opt-in.
            let enrolled: Option<i64> = tx.query_row(
                "SELECT min(after_sequence) FROM web_push_devices WHERE tenant=?1 AND revoked IS NULL",
                [tenant], |r| r.get(0),
            )?;
            match enrolled {
                Some(sequence) => sequence,
                None => inbox.query_row(
                    "SELECT COALESCE(max(sequence),0) FROM member_notifications WHERE tenant_id=?1",
                    [tenant], |r| r.get(0),
                )?,
            }
        }
    };
    let mut next = start;
    let mut page = inbox.prepare(
        "SELECT sequence,id,recipient_id,department,unixepoch(written_at),
                canceled_at IS NULL AND first_read_at IS NULL AND source_kind='webchat_session'
         FROM member_notifications WHERE tenant_id=?1 AND sequence>?2 ORDER BY sequence LIMIT 256",
    )?;
    let mut rows = page.query(params![tenant, start])?;
    while let Some(row) = rows.next()? {
        next = row.get(0)?;
        let written: Option<i64> = row.get(4)?;
        let eligible: bool = row.get(5)?;
        let Some(written) = written.filter(|time| eligible && *time <= now && now - time < LIFETIME) else { continue; };
        tx.execute(
            "INSERT INTO web_push_receipts (tenant,notification,device,expires,state,due)
             SELECT tenant,?2,id,?3,'queued',?4 FROM web_push_devices
             WHERE tenant=?1 AND member=?5 AND department IS ?6 AND revoked IS NULL
               AND after_sequence<?7 AND expires>?4
             ON CONFLICT DO NOTHING",
            params![tenant, row.get::<_, String>(1)?, written + LIFETIME, now,
                row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?, next],
        )?;
    }
    tx.execute(
        "INSERT INTO web_push_cursor VALUES (?1,?2)
         ON CONFLICT(tenant) DO UPDATE SET sequence=excluded.sequence",
        params![tenant, next],
    )?;
    tx.commit()
}

pub(super) struct Job {
    pub id: String,
    pub device: String,
    pub member: String,
    pub session: String,
    pub epoch: u64,
    pub department: Option<String>,
    pub expires: i64,
    pub attempts: i64,
    pub keys: DeviceKeys,
}

pub(super) fn next_batch(conn: &Connection, tenant: &str, now: i64) -> rusqlite::Result<Vec<Job>> {
    let mut stmt = conn.prepare(
        "SELECT r.notification,r.device,d.member,d.session,d.epoch,r.expires,r.attempts,d.endpoint,d.p256dh,d.auth,d.department
         FROM web_push_receipts r JOIN web_push_devices d ON d.id=r.device AND d.tenant=r.tenant
         WHERE r.tenant=?1 AND r.due<=?2 AND r.expires>?2 AND d.expires>?2 AND d.revoked IS NULL
           AND r.state IN ('queued','retry') AND d.after_sequence IS NOT NULL
         ORDER BY r.due,r.notification,r.device LIMIT 8",
    )?;
    let rows = stmt.query_map(params![tenant, now], |row| {
        Ok(Job {
            id: row.get(0)?, device: row.get(1)?, member: row.get(2)?, session: row.get(3)?,
            epoch: row.get(4)?, expires: row.get(5)?, attempts: row.get(6)?,
            keys: DeviceKeys { endpoint: row.get(7)?, p256dh: row.get(8)?, auth: row.get(9)? },
            department: row.get(10)?,
        })
    })?;
    rows.collect()
}

pub(super) fn recover(conn: &Connection, tenant: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE web_push_receipts SET state=CASE WHEN attempts>=?3 THEN 'unknown' ELSE 'retry' END,
               last_result='unknown' WHERE tenant=?1 AND state='sending' AND due<=?2",
        params![tenant, now, MAX_ATTEMPTS],
    )?;
    Ok(())
}

pub(super) fn ready(conn: &Connection, tenant: &str, job: &Job, config: &Config, now: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM web_push_receipts r JOIN web_push_devices d ON d.id=r.device AND d.tenant=r.tenant
           WHERE r.tenant=?1 AND r.notification=?2 AND r.device=?3 AND r.due<=?4 AND r.expires>?4
             AND r.expires=?5 AND r.attempts=?6 AND r.attempts<?7 AND r.state IN ('queued','retry')
             AND d.member=?8 AND d.session=?9 AND d.epoch=?10 AND d.department IS ?11
             AND d.base=?12 AND d.vapid_key=?13 AND d.endpoint=?14 AND d.p256dh=?15 AND d.auth=?16
             AND d.revoked IS NULL AND d.after_sequence IS NOT NULL AND d.expires>?4
         )",
        params![tenant, job.id, job.device, now, job.expires, job.attempts, MAX_ATTEMPTS,
            job.member, job.session, job.epoch, job.department, config.base.as_str(), config.public_key,
            job.keys.endpoint, job.keys.p256dh, job.keys.auth],
        |row| row.get(0),
    )
}

pub(super) fn claim(conn: &mut Connection, tenant: &str, job: &Job, config: &Config, now: i64) -> rusqlite::Result<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !ready(&tx, tenant, job, config, now)? {
        return Ok(false);
    }
    tx.execute(
        "UPDATE web_push_receipts SET state='sending', attempts=attempts+1, due=?4+30
         WHERE tenant=?1 AND notification=?2 AND device=?3",
        params![tenant, job.id, job.device, now],
    )?;
    tx.commit()?;
    Ok(true)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Outcome {
    Accepted,
    Gone,
    Expired,
    Rejected,
    ConfirmedRejection,
    Retry(i64),
    Unknown,
}

pub(super) fn complete(
    conn: &mut Connection, tenant: &str, job: &Job, at: chrono::DateTime<chrono::Utc>, outcome: Outcome,
) -> rusqlite::Result<()> {
    let now = at.timestamp();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let backoff = 15 * (1_i64 << job.attempts.clamp(0, 4));
    let budget = job.attempts + 1 < MAX_ATTEMPTS;
    let (state, result, due) = match outcome {
        Outcome::Accepted => ("accepted", "accepted", now),
        Outcome::Gone => ("canceled", "subscription_gone", now),
        Outcome::Expired => ("expired", "expired", now),
        Outcome::Rejected => ("failed", "provider_refused", now),
        Outcome::ConfirmedRejection if now < job.expires => ("failed", "confirmed_rejection", now),
        Outcome::ConfirmedRejection => ("expired", "expired", now),
        Outcome::Retry(delay) if budget && now + delay.max(backoff) < job.expires =>
            ("retry", "provider_retry", now + delay.max(backoff)),
        Outcome::Retry(_) => ("failed", "retry_exhausted", now),
        Outcome::Unknown if budget && now + backoff < job.expires => ("retry", "unknown", now + backoff),
        Outcome::Unknown => ("unknown", "unknown", now),
    };
    let changed = tx.execute(
        "UPDATE web_push_receipts SET
           state=CASE WHEN last_result='unknown' AND ?4 IN ('failed','canceled','expired') THEN 'unknown' ELSE ?4 END,
           last_result=CASE WHEN last_result='unknown' AND ?4<>'accepted' THEN 'unknown' ELSE ?5 END,due=?6
         WHERE tenant=?1 AND notification=?2 AND device=?3 AND state='sending' AND attempts=?7",
        params![tenant, job.id, job.device, state, result, due, job.attempts + 1],
    )?;
    if changed == 1 && result == "confirmed_rejection" && tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM web_push_receipts r
         JOIN web_push_devices d ON d.tenant=r.tenant AND d.id=r.device
         WHERE r.tenant=?1 AND r.notification=?2 AND r.device=?3 AND r.state='failed'
           AND r.last_result='confirmed_rejection' AND r.expires>?4 AND d.revoked IS NULL AND d.expires>?4)",
        params![tenant, job.id, job.device, now], |row| row.get::<_, bool>(0),
    )? {
        delivery_failures::reject_push(&tx, &job.id, &job.device, at)?;
    }
    if outcome == Outcome::Gone {
        tx.execute(
            "UPDATE web_push_devices SET revoked=?3,endpoint=NULL,p256dh=NULL,auth=NULL WHERE tenant=?1 AND id=?2",
            params![tenant, job.device, now],
        )?;
    }
    tx.commit()
}

pub(super) struct FailedDevice {
    pub member: String,
    pub session: String,
    pub epoch: u64,
    pub department: Option<String>,
    pub expires: i64,
}

pub(super) fn failed_device(
    conn: &Connection, tenant: &str, notification: &str, device: &str, config: &Config, now: i64,
) -> rusqlite::Result<Option<FailedDevice>> {
    conn.query_row(
        "SELECT d.member,d.session,d.epoch,d.department,r.expires
         FROM web_push_receipts r JOIN web_push_devices d ON d.tenant=r.tenant AND d.id=r.device
         WHERE r.tenant=?1 AND r.notification=?2 AND r.device=?3 AND r.state='failed'
           AND r.last_result='confirmed_rejection' AND r.expires>?4 AND d.expires>?4
           AND d.revoked IS NULL AND d.base=?5 AND d.vapid_key=?6 AND d.after_sequence IS NOT NULL",
        params![tenant, notification, device, now, config.base.as_str(), config.public_key],
        |row| Ok(FailedDevice {
            member: row.get(0)?, session: row.get(1)?, epoch: row.get(2)?,
            department: row.get(3)?, expires: row.get(4)?,
        }),
    ).optional()
}

pub(super) fn skip(conn: &Connection, tenant: &str, job: &Job, reason: &str, retry: bool, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE web_push_receipts SET
           state=CASE WHEN ?5 THEN 'retry' WHEN last_result='unknown' THEN 'unknown' ELSE 'canceled' END,
           due=?6,last_result=CASE WHEN last_result='unknown' THEN last_result ELSE ?4 END
         WHERE tenant=?1 AND notification=?2 AND device=?3 AND state IN ('queued','retry')
           AND attempts=?7 AND expires=?8",
        params![tenant, job.id, job.device, reason, retry, now + 15, job.attempts, job.expires],
    )?;
    Ok(())
}
