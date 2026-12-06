//! Transaction-scoped CRUD for standing-mail evidence (M87-A1 / 028-P21).
//! All writes use the caller's approval transaction; errors must abort that
//! transaction. There is no autonomous commit, send permission or physical
//! delete API. Revoke is the logical delete, retaining the audit evidence.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::{Grant, Outcome, Recipients, SourceKind, State, SubjectMode, Tool, Use};
use crate::approval::verify_live_io;

fn nonempty(value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err("empty or invalid standing-send field".into());
    }
    Ok(())
}

fn validate_grant(grant: &Grant) -> Result<(), String> {
    for value in [
        &grant.grant_id, &grant.owner_user_id, &grant.agent_id, &grant.sender_account,
        &grant.source_id, &grant.source_revision_hash, &grant.created_from_approval_id,
        &grant.policy_revision,
    ] { nonempty(value)?; }
    match (&grant.skill_name, &grant.skill_hash) {
        (Some(name), Some(hash)) => { nonempty(name)?; nonempty(hash)?; }
        (None, None) => {}
        _ => return Err("standing-send skill name and hash must be paired".into()),
    }
    if grant.attachments_allowed || !(1..=200).contains(&grant.daily_cap)
        || grant.epoch < 1 || grant.expires_at <= grant.created_at
        || grant.subject_value.chars().any(char::is_control)
        || (grant.subject_mode == SubjectMode::Prefix
            && (grant.subject_value.trim().is_empty() || grant.subject_value.chars().count() > 200))
    {
        return Err("invalid standing-send limits".into());
    }
    if grant.recipients != grant.recipients.clone().canonicalize()
        || (grant.recipients.to.is_empty() && grant.recipients.cc.is_empty() && grant.recipients.bcc.is_empty())
    {
        return Err("standing-send recipients must be nonempty and canonical".into());
    }
    for address in grant.recipients.to.iter().chain(&grant.recipients.cc).chain(&grant.recipients.bcc) {
        let parts: Vec<_> = address.split('@').collect();
        if !matches!(parts.as_slice(), [local, domain] if !local.is_empty() && !domain.is_empty())
            || address.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';'))
        {
            return Err("invalid standing-send mailbox".into());
        }
    }
    if grant.state == State::Suspended {
        nonempty(grant.suspend_reason.as_deref().ok_or("missing suspension reason")?)?;
    }
    if grant.state == State::Revoked {
        nonempty(grant.revoked_by.as_deref().ok_or("missing revoker")?)?;
        nonempty(grant.revoke_reason.as_deref().ok_or("missing revocation reason")?)?;
        if grant.revoked_at.is_none() { return Err("missing revocation time".into()); }
    } else if grant.revoked_at.is_some() || grant.revoked_by.is_some() || grant.revoke_reason.is_some() {
        return Err("unexpected revocation evidence".into());
    }
    Ok(())
}

fn decode_error(error: impl ToString) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0, rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string())),
    )
}

fn timestamp(row: &Row<'_>, name: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&row.get::<_, String>(name)?)
        .map(|at| at.with_timezone(&Utc)).map_err(decode_error)
}

pub(super) fn read_grant(row: &Row<'_>) -> rusqlite::Result<Grant> {
    let revoked_at: Option<String> = row.get("revoked_at")?;
    let grant = Grant {
        grant_id: row.get("grant_id")?,
        owner_user_id: row.get("owner_user_id")?,
        agent_id: row.get("agent_id")?,
        tool: Tool::parse(&row.get::<_, String>("tool")?).map_err(decode_error)?,
        sender_account: row.get("sender_account")?,
        mail_binding: row.get::<_, Option<String>>("mail_binding_json")?
            .map(|s| serde_json::from_str(&s).map_err(decode_error)).transpose()?,
        employee_incarnation: row.get("employee_incarnation")?,
        source_kind: SourceKind::parse(&row.get::<_, String>("source_kind")?).map_err(decode_error)?,
        source_id: row.get("source_id")?,
        source_revision_hash: row.get("source_revision_hash")?,
        skill_name: row.get("skill_name")?,
        skill_hash: row.get("skill_hash")?,
        recipients: serde_json::from_str::<Recipients>(&row.get::<_, String>("recipients_json")?).map_err(decode_error)?,
        subject_mode: SubjectMode::parse(&row.get::<_, String>("subject_mode")?).map_err(decode_error)?,
        subject_value: row.get("subject_value")?,
        attachments_allowed: row.get("attachments_allowed")?,
        daily_cap: row.get("daily_cap")?,
        created_from_approval_id: row.get("created_from_approval_id")?,
        created_at: timestamp(row, "created_at")?,
        expires_at: timestamp(row, "expires_at")?,
        state: State::parse(&row.get::<_, String>("state")?).map_err(decode_error)?,
        epoch: row.get("epoch")?,
        suspend_reason: row.get("suspend_reason")?,
        revoked_at: revoked_at.map(|at| DateTime::parse_from_rfc3339(&at)
            .map(|at| at.with_timezone(&Utc)).map_err(decode_error)).transpose()?,
        revoked_by: row.get("revoked_by")?,
        revoke_reason: row.get("revoke_reason")?,
        policy_revision: row.get("policy_revision")?,
    };
    validate_grant(&grant).map_err(decode_error)?;
    Ok(grant)
}

/// The service must verify owner identity, policy limits and the sample card
/// before calling. A stored grant is not an authorization proof on its own.
/// No upsert: an existing or terminal grant can never be overwritten.
pub(crate) fn create(tx: &Transaction<'_>, grant: &Grant) -> Result<(), String> {
    verify_live_io()?;
    validate_grant(grant)?;
    if grant.state != State::Active || grant.epoch != 1 || grant.suspend_reason.is_some() {
        return Err("new standing-send grant must be active at epoch 1".into());
    }
    let recipients = serde_json::to_string(&grant.recipients).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO standing_send_grants (
            grant_id, owner_user_id, agent_id, tool, sender_account, source_kind, source_id,
            source_revision_hash, skill_name, skill_hash, recipients_json, subject_mode,
            subject_value, attachments_allowed, daily_cap, created_from_approval_id,
            created_at, expires_at, state, epoch, policy_revision, mail_binding_json, employee_incarnation
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,0,?14,?15,?16,?17,'active',1,?18,?19,?20)",
        params![grant.grant_id, grant.owner_user_id, grant.agent_id, grant.tool.as_str(),
            grant.sender_account, grant.source_kind.as_str(), grant.source_id,
            grant.source_revision_hash, grant.skill_name, grant.skill_hash, recipients,
            grant.subject_mode.as_str(), grant.subject_value, grant.daily_cap,
            grant.created_from_approval_id, grant.created_at.to_rfc3339(),
            grant.expires_at.to_rfc3339(), grant.policy_revision,
            grant.mail_binding.as_ref().map(serde_json::to_string).transpose().map_err(|e| e.to_string())?,
            grant.employee_incarnation],
    ).map_err(|e| format!("create standing-send grant: {e}"))?;
    super::lifecycle::seal(tx, grant)?;
    Ok(())
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<Option<Grant>, String> {
    verify_live_io()?;
    conn.query_row("SELECT * FROM standing_send_grants WHERE grant_id=?1", [id], read_grant)
        .optional().map_err(|e| format!("read standing-send grant: {e}"))
}

pub(crate) fn list_for_owner(conn: &Connection, owner: &str) -> Result<Vec<Grant>, String> {
    verify_live_io()?;
    let mut stmt = conn.prepare(
        "SELECT * FROM standing_send_grants WHERE owner_user_id=?1 ORDER BY created_at, grant_id",
    ).map_err(|e| e.to_string())?;
    stmt.query_map([owner], read_grant).map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())
}

fn changed(count: usize) -> Result<(), String> {
    if count == 1 { Ok(()) } else { Err("standing-send row missing, stale or transition refused".into()) }
}

// Legacy callers already hold a DB write transaction. Never wait for the file
// lease in that order (a sender may own it while waiting for this transaction).
// A single nonblocking try participates in the same lease; on contention,
// persist revocation immediately, as with a timed-out outer revocation lease.
fn mutation_lease(conn: &Connection) -> Result<Option<super::lease::SendLease>, String> {
    let Some(home) = conn.path().filter(|p| !p.is_empty()).map(std::path::Path::new)
        .and_then(duduclaw_core::private_sqlite::database_home) else { return Ok(None); };
    super::lease::SendLease::for_revocation(home, std::time::Duration::ZERO)
}

/// Suspension does not release the live-source uniqueness slot. Restoration
/// requires a separately verified sample-card flow; CRUD offers no activation.
pub(crate) fn suspend(tx: &Transaction<'_>, id: &str, epoch: i64, reason: &str) -> Result<(), String> {
    verify_live_io()?;
    let _lease = mutation_lease(tx)?;
    nonempty(reason)?;
    changed(tx.execute(
        "UPDATE standing_send_grants SET state='suspended', suspend_reason=?3
         WHERE grant_id=?1 AND epoch=?2 AND state='active'",
        params![id, epoch, reason],
    ).map_err(|e| e.to_string())?)
}

/// Logical delete. The epoch increment invalidates outstanding use evidence.
/// Repeated revoke is refused and cannot increment the epoch a second time.
pub(crate) fn revoke(
    tx: &Connection, id: &str, epoch: i64, by: &str, reason: &str, at: DateTime<Utc>,
) -> Result<(), String> {
    verify_live_io()?;
    if tx.is_autocommit() { return Err("revocation requires a write transaction".into()); }
    let _lease = mutation_lease(tx)?;
    nonempty(by)?;
    nonempty(reason)?;
    if epoch.checked_add(1).is_none() { return Err("standing-send epoch overflow".into()); }
    changed(tx.execute(
        "UPDATE standing_send_grants SET state='revoked', epoch=epoch+1,
            revoked_at=?3, revoked_by=?4, revoke_reason=?5
         WHERE grant_id=?1 AND epoch=?2 AND state IN ('active','suspended')",
        params![id, epoch, at.to_rfc3339(), by, reason],
    ).map_err(|e| e.to_string())?)
}

pub(crate) fn expire(tx: &Transaction<'_>, id: &str, epoch: i64, at: DateTime<Utc>) -> Result<(), String> {
    verify_live_io()?;
    let _lease = mutation_lease(tx)?;
    changed(tx.execute(
        "UPDATE standing_send_grants SET state='expired'
         WHERE grant_id=?1 AND epoch=?2 AND state IN ('active','suspended')
         AND julianday(expires_at) <= julianday(?3)",
        params![id, epoch, at.to_rfc3339()],
    ).map_err(|e| e.to_string())?)
}

fn validate_use(entry: &Use) -> Result<(), String> {
    for value in [&entry.use_id, &entry.grant_id, &entry.approval_id, &entry.run_id, &entry.payload_digest] {
        nonempty(value)?;
    }
    if entry.epoch < 1 { return Err("invalid standing-send use epoch".into()); }
    match entry.outcome {
        Outcome::Authorized if entry.refusal.is_none() => {}
        Outcome::Refused if entry.message_id.is_none() => {
            nonempty(entry.refusal.as_deref().ok_or("missing refusal reason")?)?;
        }
        _ => return Err("invalid standing-send use outcome".into()),
    }
    if let Some(message) = &entry.message_id { nonempty(message)?; }
    Ok(())
}

/// Must share the transaction that creates/decides the bound approval. The
/// caller verifies the payload/source/policy; this layer enforces ledger shape,
/// epoch, expiry and the stored cap. Refusal evidence never consumes the cap.
pub(crate) fn insert_use(tx: &Transaction<'_>, entry: &Use) -> Result<(), String> {
    verify_live_io()?;
    validate_use(entry)?;
    if entry.message_id.is_some() { return Err("send receipt must be recorded after authorization".into()); }
    changed(tx.execute(
        "INSERT INTO standing_send_uses
            (use_id, grant_id, epoch, approval_id, run_id, payload_digest, day_bucket, outcome, refusal, used_at)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10
         FROM standing_send_grants g WHERE g.grant_id=?2 AND g.epoch=?3
         AND EXISTS(SELECT 1 FROM approvals WHERE id=?4)
         AND (?8='refused' OR (g.state='active'
            AND julianday(g.created_at) <= julianday(?10) AND julianday(?10) < julianday(g.expires_at)
            AND (SELECT count(*) FROM standing_send_uses u
                WHERE u.grant_id=g.grant_id AND u.day_bucket=?7 AND u.outcome='authorized') < g.daily_cap))",
        params![entry.use_id, entry.grant_id, entry.epoch, entry.approval_id, entry.run_id,
            entry.payload_digest, entry.day_bucket.to_string(), entry.outcome.as_str(),
            entry.refusal, entry.used_at.to_rfc3339()],
    ).map_err(|e| format!("record standing-send use: {e}"))?)
}

fn read_use(row: &Row<'_>) -> rusqlite::Result<Use> {
    let entry = Use {
        use_id: row.get("use_id")?, grant_id: row.get("grant_id")?, epoch: row.get("epoch")?,
        approval_id: row.get("approval_id")?, run_id: row.get("run_id")?,
        payload_digest: row.get("payload_digest")?,
        day_bucket: row.get::<_, String>("day_bucket")?.parse().map_err(decode_error)?,
        outcome: Outcome::parse(&row.get::<_, String>("outcome")?).map_err(decode_error)?,
        refusal: row.get("refusal")?, message_id: row.get("message_id")?,
        used_at: timestamp(row, "used_at")?,
    };
    validate_use(&entry).map_err(decode_error)?;
    Ok(entry)
}

pub(crate) fn use_for_approval(conn: &Connection, approval_id: &str) -> Result<Option<Use>, String> {
    verify_live_io()?;
    conn.query_row("SELECT * FROM standing_send_uses WHERE approval_id=?1", [approval_id], read_use)
        .optional().map_err(|e| e.to_string())
}

pub(crate) fn uses_for_grant(conn: &Connection, id: &str) -> Result<Vec<Use>, String> {
    verify_live_io()?;
    let mut stmt = conn.prepare(
        "SELECT * FROM standing_send_uses WHERE grant_id=?1 ORDER BY used_at, use_id",
    ).map_err(|e| e.to_string())?;
    stmt.query_map([id], read_use).map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())
}

/// A send may finish after revocation; preserve that receipt without changing
/// the authorization evidence or granting another send. The receipt is write-once.
pub(crate) fn record_message(tx: &Transaction<'_>, use_id: &str, message_id: &str) -> Result<(), String> {
    verify_live_io()?;
    nonempty(message_id)?;
    changed(tx.execute(
        "UPDATE standing_send_uses SET message_id=?2
         WHERE use_id=?1 AND outcome='authorized' AND message_id IS NULL",
        params![use_id, message_id],
    ).map_err(|e| e.to_string())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::ApprovalStore;
    use rusqlite::types::Value;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&Utc)
    }

    fn grant() -> Grant {
        Grant {
            grant_id: "grant-1".into(), owner_user_id: "owner-1".into(), agent_id: "assistant".into(),
            tool: Tool::MailSend, sender_account: "owner@example.com".into(),
            mail_binding: None, employee_incarnation: None,
            source_kind: SourceKind::Cron, source_id: "daily-report".into(),
            source_revision_hash: "source-hash".into(), skill_name: Some("report".into()),
            skill_hash: Some("skill-hash".into()),
            recipients: Recipients {
                to: vec!["recipient@example.com".into()], cc: vec![], bcc: vec![],
            },
            subject_mode: SubjectMode::Prefix, subject_value: "每日報告 📬".into(),
            attachments_allowed: false, daily_cap: 2, created_from_approval_id: "sample-1".into(),
            created_at: at("2026-12-02T00:00:00Z"), expires_at: at("2027-01-02T00:00:00Z"),
            state: State::Active, epoch: 1, suspend_reason: None,
            revoked_at: None, revoked_by: None, revoke_reason: None, policy_revision: "policy-1".into(),
        }
    }

    fn entry(id: &str) -> Use {
        Use {
            use_id: format!("use-{id}"), grant_id: "grant-1".into(), epoch: 1,
            approval_id: id.into(), run_id: "run-1".into(), payload_digest: "payload-hash".into(),
            day_bucket: "2026-12-02".parse().unwrap(), outcome: Outcome::Authorized,
            refusal: None, message_id: None, used_at: at("2026-12-02T01:00:00Z"),
        }
    }

    fn approval(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO approvals(id,agent_id,action_kind,summary,created_at)
             VALUES (?1,'assistant','mcp_call','sample','2026-12-02T00:00:00Z')", [id],
        ).unwrap();
    }

    fn catalog(conn: &Connection) -> Vec<(String, String)> {
        conn.prepare("SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
            .unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap()
    }

    #[tokio::test]
    async fn migration_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let store = ApprovalStore::open(home.path()).unwrap();
        let before = {
            let mut conn = store.conn.lock().await;
            let tx = conn.transaction().unwrap();
            create(&tx, &grant()).unwrap();
            approval(&tx, "approval-1");
            insert_use(&tx, &entry("approval-1")).unwrap();
            tx.commit().unwrap();
            catalog(&conn)
        };
        drop(store);
        let reopened = ApprovalStore::open(home.path()).unwrap();
        let conn = reopened.conn.lock().await;
        assert_eq!(before, catalog(&conn));
        assert_eq!(get(&conn, "grant-1").unwrap(), Some(grant()));
        assert_eq!(use_for_approval(&conn, "approval-1").unwrap(), Some(entry("approval-1")));
    }

    #[tokio::test]
    async fn v186_upgrade_preserves_old_columns_and_downgrade_queries() {
        let home = tempfile::tempdir().unwrap();
        let old = Connection::open(home.path().join("approvals.db")).unwrap();
        old.execute_batch(include_str!("../../../../duduclaw-import/src/approvals-v186.sql")).unwrap();
        // Terminal evidence is unaffected by the existing startup invalidation sweep.
        old.execute(
            "INSERT INTO approvals(id,agent_id,action_kind,summary,payload,status,created_at,
                decided_at,decided_by,notify_channel,notify_chat_id,answer_json)
             VALUES ('old','assistant','mcp_call','舊資料','{}','denied','2026-12-01T00:00:00Z',
                '2026-12-01T00:01:00Z','dashboard:owner','telegram','dm','{}')", [],
        ).unwrap();
        let columns: Vec<String> = old.prepare("PRAGMA table_info(approvals)").unwrap()
            .query_map([], |row| row.get(1)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        let query = format!("SELECT {} FROM approvals WHERE id='old'", columns.join(","));
        let snapshot = |conn: &Connection| -> Vec<Value> {
            conn.query_row(&query, [], |row| (0..columns.len()).map(|i| row.get(i)).collect()).unwrap()
        };
        let before = snapshot(&old);
        drop(old);
        let upgraded = ApprovalStore::open(home.path()).unwrap();
        assert_eq!(before, snapshot(&*upgraded.conn.lock().await));
        {
            let conn = upgraded.conn.lock().await;
            let names: Vec<String> = conn.prepare("PRAGMA table_info(standing_send_grants)").unwrap()
                .query_map([], |r| r.get(1)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            assert!(names.ends_with(&["mail_binding_json".into(), "employee_incarnation".into()]));
        }
        drop(upgraded);
        // A v1.86 connection can still read every old column. Its additive
        // initializer ignores unknown tables; this is a SQL compatibility
        // check, not execution of the old binary.
        let downgraded = Connection::open(duduclaw_core::private_sqlite::approvals_db_path(home.path())).unwrap();
        assert_eq!(before, snapshot(&downgraded));
    }

    #[tokio::test]
    async fn b5_upgrade_preserves_legacy_grant_as_unbound_and_repeats_safely() {
        let home = crate::fs_safe::gateway_private_test_home();
        // Seed the platform-specific ApprovalStore location.
        let (old, _) = crate::approval::open_private_sqlite(home.path(),
            duduclaw_core::private_sqlite::APPROVALS_DB, "approval").unwrap();
        old.execute_batch(include_str!("../../../../duduclaw-import/src/approvals-v186.sql")).unwrap();
        old.execute_batch(include_str!("../../../../duduclaw-import/src/approvals-standing-send-v187.sql")).unwrap();
        old.execute_batch("INSERT INTO standing_send_grants(grant_id,owner_user_id,agent_id,tool,sender_account,
            source_kind,source_id,source_revision_hash,recipients_json,subject_mode,subject_value,daily_cap,
            created_from_approval_id,created_at,expires_at,state,policy_revision)
            VALUES('legacy','owner','assistant','gmail_send_draft','owner@example.com','cron','daily','hash',
            '{\"to\":[\"recipient@example.com\"],\"cc\":[],\"bcc\":[]}', 'exact','Report',2,'sample',
            '2026-12-01T00:00:00Z','2099-01-01T00:00:00Z','active','policy');").unwrap();
        super::super::lifecycle::ensure_journal_for_tests(home.path()).unwrap();
        drop(old);
        let upgraded = ApprovalStore::open(home.path()).unwrap();
        let schema = {
            let conn = upgraded.conn.lock().await;
            let legacy = get(&conn, "legacy").unwrap().unwrap();
            assert!(legacy.mail_binding.is_none());
            assert!(legacy.employee_incarnation.is_none());
            assert!(conn.execute("UPDATE standing_send_grants SET employee_incarnation='backfill' WHERE grant_id='legacy'", []).is_err());
            assert!(conn.execute("UPDATE standing_send_grants SET mail_binding_json='{}' WHERE grant_id='legacy'", []).is_err());
            super::super::lifecycle::refresh(&conn, home.path()).unwrap();
            assert_eq!(get(&conn, "legacy").unwrap().unwrap().state, State::Suspended);
            catalog(&conn)
        };
        drop(upgraded);
        let reopened = ApprovalStore::open(home.path()).unwrap();
        let conn = reopened.conn.lock().await;
        assert_eq!(catalog(&conn), schema);
        assert_eq!(get(&conn, "legacy").unwrap().unwrap().state, State::Suspended);
    }

    #[tokio::test]
    async fn live_source_unique_constraint_includes_suspended() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        let original = grant();
        create(&tx, &original).unwrap();
        let mut duplicate = original.clone();
        duplicate.grant_id = "grant-2".into();
        duplicate.sender_account = "other@example.com".into();
        assert!(create(&tx, &duplicate).is_err());
        suspend(&tx, "grant-1", 1, "source changed").unwrap();
        assert!(create(&tx, &duplicate).is_err());
        revoke(&tx, "grant-1", 1, "owner-1", "withdrawn", original.created_at).unwrap();
        create(&tx, &duplicate).unwrap();
        duplicate.grant_id = "grant-3".into();
        duplicate.owner_user_id = "owner-2".into();
        create(&tx, &duplicate).unwrap();
        assert_eq!(list_for_owner(&tx, "owner-1").unwrap().len(), 2);
        assert_eq!(list_for_owner(&tx, "owner-2").unwrap().len(), 1);
    }

    #[tokio::test]
    async fn revoked_cannot_reactivate() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        create(&tx, &grant()).unwrap();
        revoke(&tx, "grant-1", 1, "owner-1", "withdrawn", grant().created_at).unwrap();
        assert!(tx.execute("UPDATE standing_send_grants SET state='active', revoked_at=NULL,
            revoked_by=NULL, revoke_reason=NULL WHERE grant_id='grant-1'", []).is_err());
        assert!(create(&tx, &grant()).is_err());
        assert!(suspend(&tx, "grant-1", 2, "changed").is_err());
        assert!(tx.execute("DELETE FROM standing_send_grants WHERE grant_id='grant-1'", []).is_err());
        assert_eq!(get(&tx, "grant-1").unwrap().unwrap().state, State::Revoked);
    }

    #[tokio::test]
    async fn epoch_increments_on_revoke() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        create(&tx, &grant()).unwrap();
        assert!(revoke(&tx, "grant-1", 9, "owner-1", "withdrawn", grant().created_at).is_err());
        suspend(&tx, "grant-1", 1, "policy changed").unwrap();
        assert_eq!(get(&tx, "grant-1").unwrap().unwrap().epoch, 1);
        revoke(&tx, "grant-1", 1, "owner-1", "withdrawn", grant().created_at).unwrap();
        let revoked = get(&tx, "grant-1").unwrap().unwrap();
        assert_eq!(revoked.epoch, 2);
        assert_eq!(revoked.revoked_by.as_deref(), Some("owner-1"));
        assert_eq!(revoked.revoke_reason.as_deref(), Some("withdrawn"));
        assert_eq!(revoked.revoked_at, Some(grant().created_at));
        assert!(revoke(&tx, "grant-1", 2, "owner-1", "again", grant().created_at).is_err());
        assert_eq!(get(&tx, "grant-1").unwrap().unwrap().epoch, 2);
    }

    #[tokio::test]
    async fn expired_cannot_reactivate_and_releases_source_slot() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        create(&tx, &grant()).unwrap();
        assert!(expire(&tx, "grant-1", 1, grant().created_at).is_err());
        expire(&tx, "grant-1", 1, grant().expires_at).unwrap();
        assert!(tx.execute("UPDATE standing_send_grants SET state='active' WHERE grant_id='grant-1'", []).is_err());
        assert!(revoke(&tx, "grant-1", 1, "owner-1", "late", grant().expires_at).is_err());
        let mut replacement = grant();
        replacement.grant_id = "grant-2".into();
        create(&tx, &replacement).unwrap();
    }

    #[tokio::test]
    async fn use_ledger_is_unique_retained_and_receipt_is_write_once() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        create(&tx, &grant()).unwrap();
        approval(&tx, "approval-1");
        insert_use(&tx, &entry("approval-1")).unwrap();
        let mut duplicate = entry("approval-1");
        duplicate.use_id = "use-2".into();
        assert!(insert_use(&tx, &duplicate).is_err());
        assert!(tx.execute("DELETE FROM standing_send_uses", []).is_err());
        assert!(tx.execute("UPDATE standing_send_uses SET payload_digest='changed'", []).is_err());
        revoke(&tx, "grant-1", 1, "owner-1", "withdrawn", grant().created_at).unwrap();
        record_message(&tx, "use-approval-1", "provider-message").unwrap();
        assert!(record_message(&tx, "use-approval-1", "replacement").is_err());
        let uses = uses_for_grant(&tx, "grant-1").unwrap();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].message_id.as_deref(), Some("provider-message"));
        assert_eq!(uses[0].epoch, 1);
    }

    #[tokio::test]
    async fn stale_expired_missing_and_over_cap_uses_fail_closed() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        let mut limited = grant();
        limited.daily_cap = 1;
        create(&tx, &limited).unwrap();
        assert!(insert_use(&tx, &entry("missing-approval")).is_err());
        approval(&tx, "approval-1");
        approval(&tx, "approval-2");
        let mut bad = entry("approval-1");
        bad.epoch = 2;
        assert!(insert_use(&tx, &bad).is_err());
        bad.epoch = 1;
        bad.used_at = limited.expires_at;
        assert!(insert_use(&tx, &bad).is_err());
        insert_use(&tx, &entry("approval-1")).unwrap();
        assert!(insert_use(&tx, &entry("approval-2")).is_err());
        let mut refused = entry("approval-2");
        refused.outcome = Outcome::Refused;
        refused.refusal = Some("daily cap".into());
        insert_use(&tx, &refused).unwrap();
        assert!(record_message(&tx, &refused.use_id, "not-sent").is_err());
        assert_eq!(use_for_approval(&tx, "approval-2").unwrap(), Some(refused));
        assert_eq!(uses_for_grant(&tx, "grant-1").unwrap().len(), 2);
    }

    #[tokio::test]
    async fn approval_and_use_rollback_together() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        {
            let tx = conn.transaction().unwrap();
            create(&tx, &grant()).unwrap();
            tx.commit().unwrap();
        }
        {
            let tx = conn.transaction().unwrap();
            approval(&tx, "approval-1");
            tx.execute("UPDATE approvals SET status='approved', decided_by='standing:grant-1:1'
                WHERE id='approval-1'", []).unwrap();
            insert_use(&tx, &entry("approval-1")).unwrap();
            tx.rollback().unwrap();
        }
        assert!(use_for_approval(&conn, "approval-1").unwrap().is_none());
        assert_eq!(conn.query_row("SELECT count(*) FROM approvals WHERE id='approval-1'", [],
            |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert!(get(&conn, "grant-1").unwrap().is_some());
    }

    #[tokio::test]
    async fn invalid_constraints_and_corrupt_rows_fail_closed() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let mut conn = store.conn.lock().await;
        let tx = conn.transaction().unwrap();
        for cap in [0, 201] {
            let mut invalid = grant();
            invalid.daily_cap = cap;
            assert!(create(&tx, &invalid).is_err());
        }
        let mut invalid = grant();
        invalid.attachments_allowed = true;
        assert!(create(&tx, &invalid).is_err());
        invalid = grant();
        invalid.skill_hash = None;
        assert!(create(&tx, &invalid).is_err());
        invalid = grant();
        invalid.recipients.to = vec!["B@EXAMPLE.COM".into(), "a@example.com".into()];
        assert!(create(&tx, &invalid).is_err());
        invalid.recipients = invalid.recipients.canonicalize();
        create(&tx, &invalid).unwrap();
        assert_eq!(get(&tx, "grant-1").unwrap(), Some(invalid));
        assert!(Tool::parse("direct_execute").is_err());
        assert!(SourceKind::parse("interactive").is_err());
        assert!(tx.execute("UPDATE standing_send_grants SET epoch=epoch+1", []).is_err());
        assert!(tx.execute("UPDATE standing_send_grants SET recipients_json='{}'", []).is_err());
        // Simulate an externally damaged ledger: parsing never yields a grant.
        tx.execute_batch("DROP TRIGGER standing_send_grant_binding_immutable;
            UPDATE standing_send_grants SET recipients_json='{}';").unwrap();
        assert!(get(&tx, "grant-1").is_err());
        assert!(list_for_owner(&tx, "owner-1").is_err());
    }
}

pub(crate) fn list_all(conn: &rusqlite::Connection) -> Result<Vec<Grant>, String> {
    let mut stmt = conn.prepare("SELECT DISTINCT owner_user_id FROM standing_send_grants ORDER BY owner_user_id").map_err(|e| e.to_string())?;
    let owners = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for owner in owners { rows.extend(list_for_owner(conn, &owner)?); }
    Ok(rows)
}
