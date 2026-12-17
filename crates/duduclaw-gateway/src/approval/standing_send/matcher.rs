//! Conditional authorization only: this module never dispatches a mail.
use std::path::Path;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{Connection, Transaction, params};
use serde::Deserialize;
use serde_json::Value;
use super::{Grant, Outcome, Recipients, State, SubjectMode, Tool, Use, store};
use crate::approval::{ApprovalBroker, ApprovalId, ApprovalRecord, ApprovalStatus, RequestKind};
use crate::execution_source::ExecutionSource;

const FALLBACK: &str = "這次內容和授權的格式不同，請逐封確認。";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_cap")]
    pub max_daily_per_grant: u32,
    #[serde(default = "default_grants")]
    pub max_grants_per_user: u32,
    #[serde(default = "default_days")]
    pub max_valid_days: u32,
    pub enabled_ack: Option<Ack>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ack { pub by: String, pub at: DateTime<Utc> }
fn default_cap() -> u32 { 20 }
fn default_grants() -> u32 { 10 }
fn default_days() -> u32 { 90 }

pub(crate) fn settings(home: &Path, now: DateTime<Utc>) -> Result<Settings, String> {
    let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| "settings unreadable")?;
    let table: toml::Table = raw.parse().map_err(|_| "settings malformed")?;
    let value = table.get("approval").and_then(|v| v.get("standing_send")).ok_or("standing send disabled")?;
    let settings = parse_settings(Some(value))?;
    if !settings.enabled { return Err("standing send disabled".into()); }
    let ack = settings.enabled_ack.as_ref().ok_or("risk acknowledgement missing")?;
    if ack.at > now { return Err("risk acknowledgement in future".into()); }
    let db = crate::decision_notify::open_user_db_read_only(home)?.ok_or("identity unavailable")?;
    let admin = db.get_user(&ack.by)?.ok_or("acknowledging Admin missing")?;
    if admin.status != duduclaw_auth::UserStatus::Active || admin.role != duduclaw_auth::UserRole::Admin {
        return Err("acknowledging Admin inactive".into());
    }
    Ok(settings)
}

pub(crate) fn parse_settings(value: Option<&toml::Value>) -> Result<Settings, String> {
    let settings: Settings = match value {
        Some(v) => v.clone().try_into().map_err(|_| "standing settings malformed")?,
        None => Settings { enabled:false, max_daily_per_grant:20, max_grants_per_user:10,
            max_valid_days:90, enabled_ack:None },
    };
    if !(1..=200).contains(&settings.max_daily_per_grant)
        || !(1..=50).contains(&settings.max_grants_per_user) || !(1..=365).contains(&settings.max_valid_days) {
        return Err("invalid standing settings limits".into());
    }
    Ok(settings)
}

pub(super) fn day_bucket(home: &Path, now: DateTime<Utc>) -> Result<NaiveDate, String> {
    use duduclaw_core::company_timezone::{self, CompanyZone};
    match company_timezone::read(home) {
        CompanyZone::Set(tz) => Ok(now.with_timezone(&tz).date_naive()),
        CompanyZone::Unset => Ok(now.date_naive()),
        CompanyZone::Invalid => Err("invalid company timezone".into()),
    }
}

pub(crate) fn mailbox(value: &str) -> Result<String, String> {
    let value = value.trim().to_lowercase();
    if value.chars().any(|c| c.is_control() || c.is_whitespace()
        || matches!(c, '*' | '?' | '<' | '>' | ',' | ';' | ':' | '"' | '(' | ')' | '\\')) {
        return Err("ambiguous mailbox".into());
    }
    duduclaw_auth::db::validate_account_email(&value).map_err(|_| "invalid mailbox")?;
    Ok(value)
}

// Conservative mailbox-only grammar. Display-name/group/quoted syntax goes
// back to a human card; never guess which substring represents an address.
fn addresses(value: Option<&Value>) -> Result<Vec<String>, String> {
    let raw: Vec<&str> = match value {
        None => vec![],
        Some(Value::String(s)) if s.trim().is_empty() => vec![],
        Some(Value::String(s)) => s.split(',').collect(),
        Some(Value::Array(a)) => a.iter().map(|v| v.as_str().ok_or("invalid recipients"))
            .collect::<Result<_, _>>()?,
        _ => return Err("invalid recipients".into()),
    };
    raw.into_iter().map(mailbox).collect()
}

pub(crate) fn recipients(args: &Value) -> Result<Recipients, String> {
    let recipients = Recipients { to:addresses(args.get("to"))?, cc:addresses(args.get("cc"))?, bcc:addresses(args.get("bcc"))? }.canonicalize();
    if recipients.to.is_empty() && recipients.cc.is_empty() && recipients.bcc.is_empty() {
        return Err("recipients missing".into());
    }
    Ok(recipients)
}

pub(super) fn match_fields(grant: &Grant, rec: &ApprovalRecord, source: &ExecutionSource, now: DateTime<Utc>, cap: u32) -> Result<(), String> {
    let binding = rec.binding.as_ref().ok_or("binding missing")?;
    let tool = rec.payload["name"].as_str().ok_or("tool missing")?;
    let args = &rec.payload["arguments"];
    if grant.state != State::Active || grant.created_at > now || now >= grant.expires_at { return Err("grant inactive or expired".into()); }
    if grant.owner_user_id != source.owner_user_id { return Err("owner changed".into()); }
    if grant.agent_id != rec.agent_id { return Err("employee changed".into()); }
    if grant.tool.as_str() != tool { return Err("tool changed".into()); }
    if grant.source_kind.as_str() != source.kind || grant.source_id != source.id
        || grant.source_revision_hash != source.revision_hash { return Err("source changed".into()); }
    if grant.skill_name.as_ref().zip(grant.skill_hash.as_ref()) != source.skill.as_ref().map(|(name, hash)| (name, hash)) {
        return Err("skill changed".into());
    }
    if grant.policy_revision != binding.policy_revision { return Err("policy changed".into()); }
    if grant.daily_cap == 0 || grant.daily_cap > cap { return Err("daily cap invalid".into()); }
    // Legacy mail_send creates an outbox draft, without an attested sending
    // account. An argument claiming an account cannot supply that evidence.
    if tool == "mail_send" { return Err("sender account not attested by outbox transport".into()); }
    if rec.payload["native_google_confirmation"] != true
        || args["content_hash"].as_str().is_none_or(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
        || args["draft_id"].as_str().is_none_or(str::is_empty) {
        return Err("provider snapshot missing".into());
    }
    if mailbox(args["account"].as_str().ok_or("sender account missing")?)? != mailbox(&grant.sender_account)? {
        return Err("sender account changed".into());
    }
    let bound = grant.mail_binding.as_ref().ok_or("MIME binding missing; reauthorize")?;
    let actual_binding: super::mime::MailBinding = serde_json::from_value(args["mail_binding"].clone())
        .map_err(|_| "MIME identity or routing unproven")?;
    if bound != &actual_binding { return Err("MIME identity or routing changed".into()); }
    if grant.employee_incarnation.as_deref().filter(|s| !s.is_empty())
        != args["employee_incarnation"].as_str().filter(|s| !s.is_empty())
        || grant.employee_incarnation.is_none() { return Err("employee incarnation missing or changed".into()); }
    if args["mime_has_attachments"] != false { return Err("MIME attachments unproven or present".into()); }
    let actual = recipients(args)?;
    if actual != grant.recipients { return Err("recipients changed".into()); }
    // The provider snapshot also covers every occurrence of To/Cc/Bcc in the
    // MIME headers. A first-header display must not hide extra recipients.
    let mut envelope = args["recipients"].as_array().ok_or("provider recipients missing")?.iter()
        .map(|v| mailbox(v.as_str().and_then(|s| s.strip_prefix("mail:")).ok_or("invalid provider recipient")?))
        .collect::<Result<Vec<_>, String>>()?;
    envelope.sort();
    envelope.dedup();
    let mut expected: Vec<_> = actual.to.iter().chain(&actual.cc).chain(&actual.bcc).cloned().collect();
    expected.sort();
    expected.dedup();
    if envelope != expected { return Err("provider recipients differ from displayed roles".into()); }
    if grant.attachments_allowed || !args["attachments"].as_array().is_some_and(Vec::is_empty) {
        return Err("attachments not allowed".into());
    }
    let subject = args["subject"].as_str().ok_or("subject missing")?;
    if subject.chars().any(char::is_control) { return Err("invalid subject".into()); }
    let matches = match grant.subject_mode {
        SubjectMode::Exact => subject == grant.subject_value,
        // This is the explicitly authorized anchored subject prefix, never
        // recipient/source matching. Count Unicode characters, not bytes.
        SubjectMode::Prefix => !grant.subject_value.trim().is_empty()
            && subject.strip_prefix(grant.subject_value.as_str()).is_some() && subject.chars().count() <= 200,
    };
    if !matches { return Err("subject changed".into()); }
    Ok(())
}

pub(crate) fn live(home: &Path, rec: &ApprovalRecord) -> Result<ExecutionSource, String> {
    if rec.request_kind != RequestKind::Approval || !matches!(rec.action_kind.as_str(), "bound_action" | "mcp_call") {
        return Err("not a bound mail card".into());
    }
    let binding = rec.binding.as_ref().ok_or("binding missing")?;
    binding.validate(&rec.payload)?;
    binding.validate_host_files()?;
    if binding.run_origin_kind != "scheduled" || binding.resume_handler != "live_only_v1"
        || binding.actor_principal != rec.agent_id
        || !rec.expires_at().is_some_and(|expiry| Utc::now() < expiry)
        || crate::approval::policy_revision(home, &rec.agent_id)? != binding.policy_revision
        || crate::approval::mail_requester::environment_hash(home, &rec.agent_id, &binding.run_id)? != binding.environment_hash {
        return Err("execution binding changed".into());
    }
    let tool = rec.payload["name"].as_str().ok_or("tool missing")?;
    Tool::parse(tool)?;
    // Re-read effective confirmation policy and internal domains at every
    // decision/consumption fence, including config edits outside config_commit.
    if !crate::approval::owner_confirm::owner_payload_enabled(home, &rec.agent_id, &rec.payload)
        || !crate::approval::action_grant::ActionGrant::build(&rec.agent_id, tool, &rec.payload)
            .matches_stored(&rec.payload["action_grant"]) { return Err("mail authority changed".into()); }
    let source = crate::execution_source::source_for_approval(home, rec).ok_or("source receipt unavailable")?;
    if crate::approval::owner_confirm::requester_user(home, &binding.decision_context, &rec.agent_id).as_deref()
        != Some(source.owner_user_id.as_str())
        || rec.on_behalf_of.as_deref() != Some(format!("user:{}", source.owner_user_id).as_str()) {
        return Err("owner inactive or access removed".into());
    }
    Ok(source)
}

/// Called only by the owner-card insertion path, inside its IMMEDIATE write
/// transaction. No generic broker request can opt into this by payload flags.
pub(crate) fn decide_in_transaction(tx: &Transaction<'_>, home: &Path, rec: &ApprovalRecord) -> Result<(), String> {
    if rec.status != ApprovalStatus::Pending || Tool::parse(rec.payload["name"].as_str().unwrap_or("")).is_err() { return Ok(()); }
    let Some(binding) = rec.binding.as_ref().filter(|b| b.run_origin_kind == "scheduled") else { return Ok(()); };
    let Some(source) = crate::execution_source::source_for_approval(home, rec) else { return Ok(()); };
    // Trial intent is read from the host receipt, never payload/tool flags.
    // Even an existing active grant cannot send the trial sample automatically.
    if source.trial { return Ok(()); }
    // Select the same named source slot; other employees/tools/owners' grants
    // are never borrowed. A changed revision still leaves refusal evidence.
    let lifecycle = super::lifecycle::refresh(tx, home);
    let grants: Vec<_> = store::list_for_owner(tx, &source.owner_user_id)?.into_iter().filter(|g| g.agent_id == rec.agent_id
        && g.tool.as_str() == rec.payload["name"].as_str().unwrap_or("")
        && g.source_kind.as_str() == source.kind && g.source_id == source.id).collect();
    let Some(grant) = grants.iter().find(|g| g.state == State::Active).or_else(|| grants.last()) else { return Ok(()); };
    let now = Utc::now();
    let day = day_bucket(home, now);
    let result = (|| {
        lifecycle?;
        let settings = settings(home, now)?;
        let source = live(home, rec)?;
        match_fields(grant, rec, &source, now, settings.max_daily_per_grant)?;
        let bucket = day.as_ref().map_err(Clone::clone)?;
        let count: u32 = tx.query_row("SELECT count(*) FROM standing_send_uses
            WHERE grant_id=?1 AND day_bucket=?2 AND outcome='authorized'",
            params![grant.grant_id, bucket.to_string()], |r| r.get(0)).map_err(|e| e.to_string())?;
        if count >= grant.daily_cap { return Err("daily cap reached".into()); }
        if grant.grant_id.split(':').count() != 1 { return Err("invalid grant id".into()); }
        Ok(())
    })();
    let entry = Use { use_id:uuid::Uuid::new_v4().to_string(), grant_id:grant.grant_id.clone(), epoch:grant.epoch,
        approval_id:rec.id.to_string(), run_id:binding.run_id.clone(), payload_digest:crate::approval::payload_hash(&rec.payload),
        // Invalid timezone cannot authorize. UTC dates on refusal-only evidence
        // never affect a daily allowance.
        day_bucket:day.unwrap_or_else(|_| now.date_naive()), outcome:if result.is_ok() { Outcome::Authorized } else { Outcome::Refused },
        refusal:result.err(), message_id:None, used_at:now };
    store::insert_use(tx, &entry)?;
    let changed = if entry.outcome == Outcome::Authorized {
        tx.execute("UPDATE approvals SET status='approved',decided_by=?2,decided_at=?3 WHERE id=?1 AND status='pending'",
            params![rec.id.as_str(), format!("standing:{}:{}", grant.grant_id, grant.epoch), now.to_rfc3339()])
            .map_err(|e| e.to_string())?
    } else {
        tx.execute("UPDATE approvals SET summary=?2 || char(10) || summary WHERE id=?1 AND status='pending'",
            params![rec.id.as_str(), FALLBACK]).map_err(|e| e.to_string())?
    };
    if changed != 1 { return Err("standing card changed during decision".into()); }
    if entry.outcome == Outcome::Authorized {
        crate::approval::lifecycle::record_resolution(tx, &rec.id, ApprovalStatus::Approved)?;
    }
    Ok(())
}

pub(crate) fn is_standing(rec: &ApprovalRecord) -> bool {
    rec.decided_by.as_deref().is_some_and(|by| by.split(':').next() == Some("standing"))
}

/// Re-run under the consumer's write lock. Marker strings are never authority.
pub(crate) fn accepts(conn: &Connection, rec: &ApprovalRecord) -> bool {
    fn check(conn: &Connection, rec: &ApprovalRecord) -> Result<(), String> {
        crate::approval::verify_live_io()?;
        if rec.status != ApprovalStatus::Approved { return Err("not approved".into()); }
        let home = conn.path().filter(|p| !p.is_empty()).map(Path::new).and_then(duduclaw_core::private_sqlite::database_home).ok_or("no policy home")?;
        super::lifecycle::refresh(conn, home)?;
        let now = Utc::now();
        let settings = settings(home, now)?;
        let source = live(home, rec)?;
        if source.trial { return Err("trial requires owner confirmation".into()); }
        let mut parts = rec.decided_by.as_deref().ok_or("missing marker")?.split(':');
        if parts.next() != Some("standing") { return Err("not a standing decision".into()); }
        let id = parts.next().ok_or("missing grant")?;
        let epoch = parts.next().ok_or("missing epoch")?.parse::<i64>().map_err(|_| "invalid epoch")?;
        if parts.next().is_some() || rec.decided_by.as_deref() != Some(format!("standing:{id}:{epoch}").as_str()) { return Err("invalid marker".into()); }
        let grant = store::get(conn, id)?.ok_or("grant missing")?;
        let entry = store::use_for_approval(conn, rec.id.as_str())?.ok_or("use missing")?;
        if grant.epoch != epoch || entry.grant_id != id || entry.epoch != epoch || entry.outcome != Outcome::Authorized
            || entry.message_id.is_some() || entry.payload_digest != crate::approval::payload_hash(&rec.payload)
            || entry.run_id != rec.binding.as_ref().ok_or("binding missing")?.run_id
            || rec.decided_at.as_deref() != Some(entry.used_at.to_rfc3339().as_str()) {
            return Err("use evidence mismatch".into());
        }
        match_fields(&grant, rec, &source, now, settings.max_daily_per_grant)
    }
    check(conn, rec).is_ok()
}

/// The provider success callback records a write-once message receipt, then
/// sends an owner-only notice. It cannot authorize or dispatch another mail.
pub(crate) async fn sent(broker: &ApprovalBroker, id: &ApprovalId, message: &str) -> Result<(), String> {
    let notice = {
        let mut conn = broker.store.conn.lock().await;
        let tx = crate::approval::begin_live_write(&mut conn)?;
        let rec = crate::approval::store::record_in_connection(&tx, id)?.ok_or("card missing")?;
        if !is_standing(&rec) { return Ok(()); }
        if !consumed(&rec) { return Err("mail was not consumed".into()); }
        let entry = store::use_for_approval(&tx, id.as_str())?.ok_or("use missing")?;
        if entry.payload_digest != crate::approval::payload_hash(&rec.payload) || entry.outcome != Outcome::Authorized {
            return Err("mail receipt mismatch".into());
        }
        if let Some(existing) = entry.message_id {
            return if existing == message { Ok(()) } else { Err("mail receipt already recorded".into()) };
        }
        let grant = store::get(&tx, &entry.grant_id)?.ok_or("grant missing")?;
        store::record_message(&tx, &entry.use_id, message)?;
        crate::approval::commit_live_write(tx)?;
        (grant.owner_user_id, rec.agent_id, grant.recipients, rec.payload["arguments"]["subject"].clone())
    };
    let home = broker.home_dir().ok_or("missing notice home")?;
    crate::notify_push::push_standing_send_notice(&home, &notice.0, &notice.1, &notice.2, &notice.3, Utc::now()).await;
    Ok(())
}

fn consumed(rec: &ApprovalRecord) -> bool {
    rec.status == ApprovalStatus::Invalidated && rec.invalidated_reason.as_deref()
        .and_then(|s| s.strip_prefix(crate::approval::action_grant::CONSUMED_PREFIX))
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

/// Additional native fence immediately before the provider mutation, after
/// its account/MIME refresh. It does not spend a second use.
pub(crate) async fn recheck_consumed(broker: &ApprovalBroker, id: &ApprovalId) -> Result<Option<super::lease::SendLease>, String> {
    // Ordinary confirmed sends do not use the standing ledger or its lease.
    // Standing cards are still re-read under the lease and write transaction.
    let rec = broker.get(id).await?.ok_or("card missing")?;
    if !is_standing(&rec) { return Ok(None); }
    let home = broker.home_dir().ok_or("missing approval home")?;
    let id = id.clone();
    let authority = duduclaw_mcp_boundary::io_authority::capture();
    tokio::task::spawn_blocking(move || authority.run(|| {
        let mut conn = super::lease::open_ledger(&home)?;
        let lease = super::lease::SendLease::acquire(&home)?;
        let tx = crate::approval::begin_live_write(&mut conn)?;
        let mut rec = crate::approval::store::record_in_connection(&tx, &id)?.ok_or("card missing")?;
        if !is_standing(&rec) || !consumed(&rec) { return Err("standing mail not consumed".into()); }
        rec.status = ApprovalStatus::Approved;
        if !accepts(&tx, &rec) { return Err("standing authorization changed before send".into()); }
        // Consumption already spent the use. Commit this final recheck/mirror
        // before returning; only the file guard survives across the Gmail POST.
        crate::approval::commit_live_write(tx)?;
        Ok(Some(lease))
    })).await.map_err(|_| "standing lease task failed")?
}
