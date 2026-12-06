//! Durable invalidation fences. This journal commits independently of a mail
//! consumption transaction: refusing/rolling back a send must not undo a fence.
//! Suspensions never reactivate when a setting, credential or source is restored.
use std::path::Path;
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use super::{Grant, SourceKind, State, store};

const JOURNAL: &str = "standing_send_lifecycle.db";

fn journal(home: &Path, create: bool) -> Result<crate::fs_safe::sqlite::Connection, String> {
    let conn = if create { crate::fs_safe::sqlite::open(home, JOURNAL)? } else {
        crate::fs_safe::sqlite::open_existing(
            crate::fs_safe::sqlite::database_path(home, JOURNAL).parent().ok_or("missing journal directory")?,
            JOURNAL, crate::fs_safe::sqlite::Access::ReadWrite)?
    };
    conn.busy_timeout(std::time::Duration::from_millis(500)).map_err(|e| e.to_string())?;
    conn.pragma_update(None, "synchronous", "FULL").map_err(|e| e.to_string())?;
    if create {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS seals (
            grant_id TEXT PRIMARY KEY, credential_epoch TEXT NOT NULL, employee_hash TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS invalidations (
                grant_id TEXT PRIMARY KEY, owner TEXT NOT NULL, agent TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('suspended','expired')), reason TEXT NOT NULL,
                at TEXT NOT NULL, notified INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS events (
                grant_id TEXT NOT NULL, owner TEXT NOT NULL, agent TEXT NOT NULL,
                state TEXT NOT NULL, reason TEXT NOT NULL, at TEXT NOT NULL,
                event_type TEXT NOT NULL, details TEXT NOT NULL CHECK(json_valid(details)),
                audited INTEGER NOT NULL DEFAULT 0, notified INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(grant_id,state));
            CREATE TRIGGER IF NOT EXISTS events_immutable BEFORE UPDATE OF grant_id,owner,agent,state,reason,at,event_type,details ON events
                BEGIN SELECT RAISE(ABORT,'immutable standing event'); END;
            CREATE TRIGGER IF NOT EXISTS events_retained BEFORE DELETE ON events
                BEGIN SELECT RAISE(ABORT,'retained standing event'); END;
            CREATE TRIGGER IF NOT EXISTS seals_immutable BEFORE UPDATE ON seals
                BEGIN SELECT RAISE(ABORT,'immutable standing seal'); END;
            CREATE TRIGGER IF NOT EXISTS seals_retained BEFORE DELETE ON seals
                BEGIN SELECT RAISE(ABORT,'retained standing seal'); END;
            CREATE TRIGGER IF NOT EXISTS invalidation_immutable BEFORE UPDATE OF
                grant_id,owner,agent,state,reason,at ON invalidations
                BEGIN SELECT RAISE(ABORT,'immutable standing invalidation'); END;
            CREATE TRIGGER IF NOT EXISTS invalidation_retained BEFORE DELETE ON invalidations
                BEGIN SELECT RAISE(ABORT,'retained standing invalidation'); END;")
            .map_err(|e| e.to_string())?;
    }
    // L1-B5: append only; an old seal remains unbound until a new sample.
    if create {
        let has_nonce: bool = conn.prepare("PRAGMA table_info(seals)").map_err(|e| e.to_string())?
            .query_map([], |r| r.get::<_, String>(1)).map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?
            .iter().any(|name| name == "employee_incarnation");
        if !has_nonce { conn.execute_batch("ALTER TABLE seals ADD COLUMN employee_incarnation TEXT;").map_err(|e| e.to_string())?; }
    }
    Ok(conn)
}

#[cfg(test)]
pub(crate) fn ensure_journal_for_tests(home: &Path) -> Result<(), String> {
    drop(journal(home, true)?);
    Ok(())
}

pub(crate) fn employee_incarnation(home: &Path, agent: &str) -> Result<String, String> {
    if !duduclaw_core::is_valid_agent_id(agent) { return Err("invalid employee".into()); }
    crate::decision_notify::open_user_db_read_only(home)?.ok_or("identity unavailable")?
        .google_employee_nonce(agent)?.filter(|s| !s.is_empty()).ok_or_else(|| "employee incarnation unavailable".into())
}

fn employee_hash(home: &Path, agent: &str) -> Result<String, String> {
    if !duduclaw_core::is_valid_agent_id(agent) { return Err("invalid employee".into()); }
    let bytes = std::fs::read(home.join("agents").join(agent).join("agent.toml"))
        .map_err(|_| "employee missing or unreadable")?;
    Ok(crate::execution_source::skill_hash(&bytes))
}

/// Low-level migration/CRUD fixtures may have no identity DB. Such rows remain
/// readable, but without a seal they can never authorize mail. P25's creation
/// path must provide a live owner/sample before calling the store.
pub(super) fn seal(conn: &Connection, grant: &Grant) -> Result<(), String> {
    let Some(home) = conn.path().filter(|p| !p.is_empty()).map(Path::new).and_then(duduclaw_core::private_sqlite::database_home) else { return Ok(()); };
    let Some(db) = crate::decision_notify::open_user_db_read_only(home)? else { return Ok(()); };
    let user = db.get_user(&grant.owner_user_id)?.ok_or("standing owner missing")?;
    if user.status != duduclaw_auth::UserStatus::Active { return Err("standing owner inactive".into()); }
    let hash = employee_hash(home, &grant.agent_id)?;
    let nonce = employee_incarnation(home, &grant.agent_id)?;
    if grant.employee_incarnation.as_deref() != Some(nonce.as_str()) { return Err("employee incarnation changed".into()); }
    let journal = journal(home, true)?;
    let authority = owner_seal(&db, grant, &user)?;
    journal.execute("INSERT OR IGNORE INTO seals(grant_id,credential_epoch,employee_hash,employee_incarnation) VALUES (?1,?2,?3,?4)",
        params![grant.grant_id, authority, hash, nonce]).map_err(|e| e.to_string())?;
    let exact: bool = journal.query_row("SELECT credential_epoch=?2 AND employee_hash=?3 AND employee_incarnation=?4 FROM seals WHERE grant_id=?1",
        params![grant.grant_id, authority, hash, nonce], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exact { return Err("standing seal already bound to different identity".into()); }
    Ok(())
}

fn owner_seal(db: &duduclaw_auth::UserDb, grant: &Grant, user: &duduclaw_auth::User) -> Result<String, String> {
    let binding = db.get_user_agents(&grant.owner_user_id)?.into_iter().find(|b| b.agent_name == grant.agent_id);
    Ok(serde_json::json!({"credential_epoch":user.credential_epoch,"role":user.role,
        "binding":binding.map(|b| (b.access_level, b.bound_at))}).to_string())
}

fn current_source(home: &Path, grant: &Grant) -> Result<crate::execution_source::ExecutionSource, String> {
    use crate::fs_safe::sqlite::{Access, open_existing};
    let source = match grant.source_kind {
        SourceKind::Cron => {
            let db = open_existing(home, "cron_tasks.db", Access::ReadOnly)?;
            let row = crate::cron_store::CronStore::row_in_transaction(&db, &grant.source_id)?.ok_or("schedule removed")?;
            if !row.enabled || row.agent_id != grant.agent_id { return Err("schedule disabled or employee changed".into()); }
            crate::execution_source::cron(&row)
        }
        SourceKind::AssignSchedule => {
            let db = open_existing(home, "tasks.db", Access::ReadOnly)?;
            let row = crate::task_store::TaskStore::schedule_in_connection(&db, &grant.source_id)?
                .ok_or("schedule removed")?;
            // A one-shot source naturally becomes done while its queued run is
            // still sending. Explicit pause/removal is fenced by the writer.
            if matches!(row.status.as_str(), "paused" | "removed") || row.agent_id != grant.agent_id {
                return Err("schedule disabled or employee changed".into());
            }
            crate::execution_source::assign_schedule(&row)
        }
        SourceKind::AutopilotRule => {
            let path = duduclaw_core::private_sqlite::private_db_path(home, "autopilot.db");
            let db = open_existing(path.parent().ok_or("no autopilot directory")?, "autopilot.db", Access::ReadOnly)?;
            let row = db.query_row(crate::autopilot_store::RULE_SELECT, [&grant.source_id],
                crate::autopilot_store::row_to_rule).optional().map_err(|e| e.to_string())?.ok_or("rule removed")?;
            if !row.enabled { return Err("rule disabled".into()); }
            let name = grant.skill_name.as_deref().ok_or("skill missing")?;
            let hash = live_skill_hash(home, &grant.agent_id, name)?;
            crate::execution_source::autopilot_rule(&row, name, &hash)
        }
    };
    source.ok_or_else(|| "source identity unavailable".into())
}

pub(super) fn validate_sample_source(home: &Path, grant: &Grant) -> Result<(), String> {
    let source = current_source(home, grant)?;
    if source.owner_user_id != grant.owner_user_id || source.revision_hash != grant.source_revision_hash
        || source.skill.as_ref().map(|(n, h)| (n, h)) != grant.skill_name.as_ref().zip(grant.skill_hash.as_ref()) {
        return Err("sample source changed".into());
    }
    Ok(())
}

fn live_skill_hash(home: &Path, agent: &str, name: &str) -> Result<String, String> {
    duduclaw_agent::skill_state::validate_skill_name(name).map_err(|e| e.to_string())?;
    let dir = home.join("agents").join(agent).join("SKILLS").canonicalize().map_err(|e| e.to_string())?;
    let path = dir.join(format!("{name}.md")).canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(&dir) { return Err("skill outside employee".into()); }
    if duduclaw_agent::skill_state::read_disabled(home, agent).is_disabled(name) { return Err("skill disabled".into()); }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(crate::execution_source::skill_hash(&bytes))
}

fn live_reason(home: &Path, conn: &Connection, grant: &Grant) -> Result<(), String> {
    if grant.mail_binding.is_none() || grant.employee_incarnation.is_none() { return Err("new sample required for MIME/incarnation binding".into()); }
    super::matcher::settings(home, Utc::now())?;
    // Classify the sealed To/Cc/Bcc against today's internal domains. A change
    // to an unrelated category must not suspend an otherwise valid grant.
    let policy = crate::approval::confirm_policy::load(home);
    let recipients: Vec<_> = grant.recipients.to.iter().chain(&grant.recipients.cc)
        .chain(&grant.recipients.bcc).map(|address| format!("mail:{address}")).collect();
    let payload = serde_json::json!({"name":grant.tool.as_str(), "arguments":{
        "to":grant.recipients.to.join(","), "cc":grant.recipients.cc.join(","),
        "bcc":grant.recipients.bcc.join(","), "recipients":recipients}});
    let category = crate::approval::owner_confirm::category_for_payload(&payload, &policy)
        .ok_or("mail confirmation category unavailable")?;
    if policy.mode(&grant.agent_id, category) != crate::approval::confirm_policy::ConfirmMode::Owner {
        return Err("mail confirmation policy changed".into());
    }
    let db = crate::decision_notify::open_user_db_read_only(home)?.ok_or("identity unavailable")?;
    let user = db.get_user(&grant.owner_user_id)?.ok_or("owner removed")?;
    if user.status != duduclaw_auth::UserStatus::Active { return Err("owner inactive".into()); }
    if user.role != duduclaw_auth::UserRole::Admin && !db.check_agent_access(&grant.owner_user_id, &grant.agent_id)?
        .is_some_and(|level| level.at_least(duduclaw_auth::AccessLevel::Operator)) {
        return Err("owner access removed".into());
    }
    let (epoch, hash): (String, String) = conn.query_row(
        "SELECT credential_epoch,employee_hash FROM seals WHERE grant_id=?1", [&grant.grant_id],
        |r| Ok((r.get(0)?, r.get(1)?))).map_err(|_| "invalidation seal unavailable")?;
    if epoch != owner_seal(&db, grant, &user)? { return Err("owner credentials or access changed".into()); }
    if hash != employee_hash(home, &grant.agent_id)? { return Err("employee changed".into()); }
    let sealed_nonce: Option<String> = conn.query_row("SELECT employee_incarnation FROM seals WHERE grant_id=?1",
        [&grant.grant_id], |r| r.get(0)).map_err(|_| "employee incarnation seal unavailable")?;
    let nonce = employee_incarnation(home, &grant.agent_id)?;
    if sealed_nonce.as_deref() != Some(nonce.as_str()) || grant.employee_incarnation != sealed_nonce {
        return Err("employee incarnation changed".into());
    }
    if crate::approval::policy_revision(home, &grant.agent_id)? != grant.policy_revision { return Err("policy changed".into()); }
    let source = current_source(home, grant)?;
    if source.owner_user_id != grant.owner_user_id || source.revision_hash != grant.source_revision_hash {
        return Err("source changed".into());
    }
    if let Some(name) = &grant.skill_name {
        if Some(live_skill_hash(home, &grant.agent_id, name)?) != grant.skill_hash { return Err("skill changed".into()); }
    }
    Ok(())
}

fn record(journal: &Connection, grant: &Grant, state: &str, reason: &str) -> Result<(), String> {
    let details = serde_json::json!({"grant_id":grant.grant_id,"owner":grant.owner_user_id,
        "agent":grant.agent_id,"tool":grant.tool.as_str(),
        "source":{"kind":grant.source_kind.as_str(),"id":grant.source_id},
        "by":"gateway:lifecycle","reason":reason});
    journal.execute("INSERT OR IGNORE INTO events(grant_id,owner,agent,state,reason,at,event_type,details)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8)", params![grant.grant_id, grant.owner_user_id, grant.agent_id,
            state, reason, Utc::now().to_rfc3339(), format!("standing_send_grant_{state}"), details.to_string()])
        .map_err(|e| e.to_string())?;
    journal.execute("INSERT OR IGNORE INTO invalidations(grant_id,owner,agent,state,reason,at)
        VALUES (?1,?2,?3,?4,?5,?6)", params![grant.grant_id, grant.owner_user_id, grant.agent_id,
            state, reason, Utc::now().to_rfc3339()]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Each row is both a durable audit event and an owner-notice outbox entry.
/// Inactive owners retain their pending notice until they can receive it.
fn dispatch(home: &Path) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return; };
    let home = home.to_owned();
    runtime.spawn(async move {
        if let Err(error) = deliver_pending(&home).await {
            tracing::warn!(%error, "standing authorization invalidation notice pending");
        }
    });
}

pub(crate) async fn deliver_pending(home: &Path) -> Result<(), String> {
    static DELIVERY: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _delivery = DELIVERY.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;
    // The immutable journal is the durable audit. Project it into the existing
    // security log as well; that API is best effort and does not grant authority.
    {
        let conn = journal(home, false)?;
        let audits: Vec<(String, String, String, String, String)> = {
            let mut stmt = conn.prepare("SELECT grant_id,state,agent,event_type,details FROM events WHERE audited=0 LIMIT 100")
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))
                .map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
            rows
        };
        for (id, state, agent, event, details) in audits {
            duduclaw_security::audit::append_audit_event(home, &duduclaw_security::audit::AuditEvent::new(
                event, agent, duduclaw_security::audit::Severity::Info,
                serde_json::from_str(&details).map_err(|e| e.to_string())?,
            ));
            conn.execute("UPDATE events SET audited=1 WHERE grant_id=?1 AND state=?2", params![id,state])
                .map_err(|e| e.to_string())?;
        }
    }
    let entries: Vec<(String, String, String, String)> = {
        let conn = journal(home, false)?;
        let mut stmt = conn.prepare("SELECT grant_id,owner,agent,state FROM events WHERE notified=0 ORDER BY at")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
        rows
    };
    for (id, owner, agent, state) in entries {
        let db = crate::decision_notify::open_user_db_read_only(home)?.ok_or("identity unavailable")?;
        if !db.get_user(&owner)?.is_some_and(|u| u.status == duduclaw_auth::UserStatus::Active) { continue; }
        let facts = crate::google_workspace::native_confirmation::escaped(&serde_json::json!({"員工":agent}));
        let status = if state == "expired" { "已到期" } else { "已暫停" };
        crate::notify_push::push_person_notice(home, &owner, &format!(
            "你的常設寄信授權{status}，後續郵件需要逐封確認。\n{facts}\n請到「我的連線」查看，並重新確認樣張後授權。"
        )).await;
        journal(home, false)?.execute("UPDATE events SET notified=1 WHERE grant_id=?1 AND state=?2", params![id, state])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Mirror durable fences into the approval ledger. The independent journal
/// remains authoritative even when the caller rolls back this mirror update.
pub(crate) fn refresh(conn: &Connection, home: &Path) -> Result<(), String> {
    // A journal invalidation is a revocation too. Legacy transaction callers
    // (including the sender that already owns the file lease) must never wait
    // for that lease while holding SQLite's writer lock: try once, then persist
    // the fence on contention. Later senders recheck it before their POST.
    let wait = if conn.is_autocommit() { super::lease::WAIT } else { std::time::Duration::ZERO };
    let _lease = super::lease::SendLease::for_revocation(home, wait)?;
    if conn.is_autocommit() {
        let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        refresh_locked(&tx, home)?;
        return tx.commit().map_err(|e| e.to_string());
    }
    refresh_locked(conn, home)
}

fn refresh_locked(conn: &Connection, home: &Path) -> Result<(), String> {
    crate::approval::verify_live_io()?;
    let grants = {
        let mut stmt = conn.prepare("SELECT * FROM standing_send_grants WHERE state IN ('active','suspended')")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], store::read_grant).map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
        rows
    };
    if grants.is_empty() {
        if crate::fs_safe::sqlite::database_path(home, JOURNAL).try_exists().map_err(|e| e.to_string())? { dispatch(home); }
        return Ok(());
    }
    let journal = journal(home, false)?;
    for grant in grants {
        let existing: Option<(String, String)> = journal.query_row(
            "SELECT state,reason FROM invalidations WHERE grant_id=?1", [&grant.grant_id],
            |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())?;
        let invalid = if Utc::now() >= grant.expires_at {
            Some(("expired".to_string(), "authorization expired".to_string()))
        } else if existing.is_some() { existing } else if grant.state == State::Active {
            live_reason(home, &journal, &grant).err().map(|reason| ("suspended".to_string(), reason))
        } else { None };
        if let Some((state, reason)) = invalid {
            record(&journal, &grant, &state, &reason)?;
            if state == "expired" || grant.state == State::Active {
                conn.execute("UPDATE standing_send_grants SET state=?2,suspend_reason=?3
                    WHERE grant_id=?1 AND state IN ('active','suspended')", params![grant.grant_id, state, reason])
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    dispatch(home);
    Ok(())
}

/// Invalidate BEFORE publishing a mutation. If the journal cannot commit,
/// refuse the mutation. A later mutation failure may conservatively suspend.
/// Selectors are exact identifiers, never substring routing.
pub(crate) fn invalidate(home: &Path, field: &str, id: &str, reason: &str) -> Result<(), String> {
    drop(invalidate_hold(home, field, id, reason)?);
    Ok(())
}

fn invalidate_hold(home: &Path, field: &str, id: &str, reason: &str) -> Result<Option<super::lease::SendLease>, String> {
    crate::approval::verify_live_io()?;
    #[cfg(not(windows))]
    if !duduclaw_core::private_sqlite::approvals_db_path(home).try_exists().map_err(|e| e.to_string())? { return Ok(None); }
    #[cfg(windows)]
    if !crate::fs_safe::sqlite::private_exists(home, duduclaw_core::private_sqlite::APPROVALS_DB)? { return Ok(None); }
    let predicate = match field {
        "owner" => "owner_user_id=?1", "agent" => "agent_id=?1", "skill" => "skill_name=?1",
        "cron" => "source_kind='cron' AND source_id=?1",
        "assign_schedule" => "source_kind='assign_schedule' AND source_id=?1",
        "autopilot_rule" => "source_kind='autopilot_rule' AND source_id=?1",
        "all" => "?1 IS NOT NULL", _ => return Err("unknown invalidation selector".into()),
    };
    let lease = super::lease::SendLease::for_revocation(home, super::lease::WAIT)?;
    let mut connection = super::lease::open_ledger(home)?;
    let conn = crate::approval::begin_live_write(&mut connection)?;
    let mut stmt = conn.prepare(&format!("SELECT * FROM standing_send_grants WHERE state='active' AND ({predicate})"))
        .map_err(|e| e.to_string())?;
    let grants = stmt.query_map([id], store::read_grant).map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    if grants.is_empty() {
        if crate::fs_safe::sqlite::database_path(home, JOURNAL).try_exists().map_err(|e| e.to_string())? { dispatch(home); }
        drop(stmt);
        crate::approval::commit_live_write(conn)?;
        return Ok(lease);
    }
    let mut journal = journal(home, true)?;
    let tx = journal.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    for grant in &grants { record(&tx, grant, "suspended", reason)?; }
    tx.commit().map_err(|e| e.to_string())?;
    for grant in &grants {
        conn.execute("UPDATE standing_send_grants SET state='suspended',suspend_reason=?2 WHERE grant_id=?1 AND state='active'",
            params![grant.grant_id, reason]).map_err(|e| e.to_string())?;
    }
    drop(stmt);
    // Persist fences even after a lease timeout, before publishing the change.
    // No SQLite transaction is retained by the returned publication guard.
    crate::approval::commit_live_write(conn)?;
    dispatch(home);
    Ok(lease)
}

/// Source stores use this before writing, including MCP and dashboard paths.
pub(crate) fn invalidate_source(conn: &Connection, kind: &str, id: &str) -> Result<(), String> {
    let Some(home) = conn.path().filter(|p| !p.is_empty()).map(Path::new).and_then(duduclaw_core::private_sqlite::database_home) else { return Ok(()); };
    invalidate(home, kind, id, "來源已修改、停用或移除")
}

/// Shared publication fence for policy/profile/skill file writers. Invalidation
/// precedes the replacement so A -> B -> A cannot revive an old authorization.
pub(crate) fn file_change(path: &Path, before: &str, after: &str) -> Result<Option<super::lease::SendLease>, String> {
    if before == after { return Ok(None); }
    let name = path.file_name().and_then(|n| n.to_str());
    if matches!(name, Some("config.toml" | "org.toml" | "KILLSWITCH.toml" | "preset_bindings.toml")) {
        let Some(home) = path.parent() else { return Err("missing policy home".into()); };
        if name == Some("config.toml") {
            let parse = |s: &str| s.parse::<toml::Table>().map_err(|_| "policy unreadable".to_string());
            if let (Ok(old), Ok(new)) = (parse(before), parse(after)) {
                let keys = ["approval", "delegation", "acp", "provenance", "integrations", "redaction", "security"];
                if keys.iter().all(|key| old.get(*key) == new.get(*key)) { return Ok(None); }
            }
        }
        return invalidate_hold(home, "all", "*", "政策或常設寄信設定已變更");
    }
    // Profile files live directly under agents/<employee>; skills under SKILLS.
    let Some(parent) = path.parent() else { return Ok(None); };
    let dir = if parent.file_name().and_then(|n| n.to_str()) == Some("SKILLS") {
        parent.parent()
    } else { Some(parent) };
    let Some(dir) = dir else { return Ok(None); };
    let Some(agents) = dir.parent().filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("agents")) else { return Ok(None); };
    let home = agents.parent().ok_or("missing employee home")?;
    let agent = dir.file_name().and_then(|n| n.to_str()).ok_or("invalid employee")?;
    invalidate_hold(home, "agent", agent, "員工設定或技能內容已變更")
}

#[cfg(test)]
mod tests;
