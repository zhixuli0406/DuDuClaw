//! Sample-card issuance only. No caller can supply recipients or execution provenance.
use std::path::Path;
use chrono::{Duration, Utc};
use rusqlite::Transaction;
use serde::Deserialize;
use serde_json::{Value, json};
use duduclaw_security::audit::{AuditEvent, Severity};
use super::{Grant, SourceKind, State, SubjectMode, Tool, matcher, store};
use crate::approval::{ApprovalRecord, ApprovalStatus};

pub(crate) const AWAITING_SAMPLE: &str = "awaiting_sample";
tokio::task_local! { pub(crate) static SAMPLE_GRANT: Grant; }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request { subject_mode: String, daily_cap: u32, valid_days: Option<u32> }

fn audit_projection(grant: &Grant, salt: &str) -> Value {
    // The random event-local salt is deliberately not persisted. No address,
    // sender account, subject, body or MIME routing header enters the audit.
    json!({"grant_id":grant.grant_id, "owner":grant.owner_user_id, "agent":grant.agent_id,
        "state":grant.state, "epoch":grant.epoch, "tool":grant.tool.as_str(),
        "source":{"kind":grant.source_kind.as_str(), "id":grant.source_id},
        "recipient_counts":{"to":grant.recipients.to.len(), "cc":grant.recipients.cc.len(), "bcc":grant.recipients.bcc.len()},
        "digest":duduclaw_core::google_identity::google_arguments_digest(&json!([salt, grant]))})
}

pub(crate) fn event(kind: &str, by: &str, before: Option<&Grant>, after: &Grant, reason: &str) -> AuditEvent {
    let salt = uuid::Uuid::new_v4().to_string();
    AuditEvent::new(kind, &after.agent_id, Severity::Warning, json!({
        "phase":"intent", "change_id":uuid::Uuid::new_v4().to_string(),
        "grant_id":after.grant_id, "owner":after.owner_user_id, "agent":after.agent_id,
        "tool":after.tool.as_str(), "source":{"kind":after.source_kind.as_str(), "id":after.source_id},
        "by":by, "reason":reason, "before":before.map(|g| audit_projection(g, &salt)),
        "after":audit_projection(after, &salt), "at":Utc::now().to_rfc3339(),
    }))
}

pub(crate) fn audit(home: &Path, event: &AuditEvent) -> Result<(), String> {
    duduclaw_security::audit::try_append_audit_event(home, event)
        .map_err(|_| "常設授權稽核寫入失敗，請重新整理確認結果。".into())
}

/// Validate the actual definition as well as the live turn's host receipt.
async fn current_source(home: &Path, rec: &ApprovalRecord, source: &crate::execution_source::ExecutionSource) -> Result<(), String> {
    let actual = match source.kind.as_str() {
        "cron" => crate::cron_store::CronStore::open(home)?.get(&source.id).await?
            .filter(|row| row.enabled && row.agent_id == rec.agent_id).and_then(|row| crate::execution_source::cron(&row)),
        "assign_schedule" => crate::task_store::TaskStore::open(home)?.get_assign_schedule(&source.id).await?
            .filter(|row| row.agent_id == rec.agent_id && matches!(row.status.as_str(), "active" | "done"))
            .and_then(|row| crate::execution_source::assign_schedule(&row)),
        "autopilot_rule" => {
            let (name, hash) = source.skill.as_ref().ok_or("skill missing")?;
            duduclaw_agent::skill_state::validate_skill_name(name)?;
            let path = home.join("agents").join(&rec.agent_id).join("SKILLS").join(format!("{name}.md"));
            if crate::execution_source::skill_hash(&std::fs::read(path).map_err(|_| "skill unreadable")?) != *hash
                || duduclaw_agent::skill_state::read_disabled(home, &rec.agent_id).is_disabled(name) {
                return Err("skill changed or disabled".into());
            }
            crate::autopilot_store::AutopilotStore::open(home)?.get_rule(&source.id).await?
                .filter(|row| row.enabled).and_then(|row| crate::execution_source::autopilot_rule(&row, name, hash))
        }
        _ => None,
    };
    let actual = actual.map(|mut actual| { actual.trial = source.trial; actual });
    if actual.as_ref() != Some(source) { return Err("scheduled source missing or changed".into()); }
    Ok(())
}

pub(crate) async fn prepare(home: &Path, rec: &ApprovalRecord, owner: &str, value: Value) -> Result<Grant, String> {
    if value.as_object().is_none_or(|o| o.values().any(Value::is_null)) { return Err("invalid standing request".into()); }
    let req: Request = serde_json::from_value(value).map_err(|_| "invalid standing request")?;
    let now = Utc::now();
    let cfg = matcher::settings(home, now)?;
    let days = req.valid_days.unwrap_or(cfg.max_valid_days);
    if req.daily_cap == 0 || req.daily_cap > cfg.max_daily_per_grant || days == 0 || days > cfg.max_valid_days {
        return Err("standing limits exceeded".into());
    }
    if rec.status != ApprovalStatus::Pending { return Err("sample is not pending".into()); }
    let source = matcher::live(home, rec)?;
    if source.owner_user_id != owner { return Err("sample owner mismatch".into()); }
    current_source(home, rec, &source).await?;
    let args = &rec.payload["arguments"];
    let (skill_name, skill_hash) = source.skill.clone().map(|(n,h)| (Some(n),Some(h))).unwrap_or((None,None));
    let grant = Grant { grant_id:uuid::Uuid::new_v4().to_string(), owner_user_id:owner.into(), agent_id:rec.agent_id.clone(),
        tool:Tool::parse(rec.payload["name"].as_str().ok_or("mail tool missing")?)?,
        sender_account:matcher::mailbox(args["account"].as_str().ok_or("sender account missing")?)?,
        mail_binding:Some(serde_json::from_value(args["mail_binding"].clone()).map_err(|_| "unproven MIME binding")?),
        employee_incarnation:Some(super::lifecycle::employee_incarnation(home, &rec.agent_id)?),
        source_kind:SourceKind::parse(&source.kind)?, source_id:source.id.clone(), source_revision_hash:source.revision_hash.clone(),
        skill_name, skill_hash, recipients:matcher::recipients(args)?, subject_mode:SubjectMode::parse(&req.subject_mode)?,
        subject_value:args["subject"].as_str().ok_or("subject missing")?.into(), attachments_allowed:false,
        daily_cap:req.daily_cap, created_from_approval_id:rec.id.to_string(), created_at:now, expires_at:now+Duration::days(i64::from(days)),
        state:State::Active, epoch:1, suspend_reason:None, revoked_at:None, revoked_by:None, revoke_reason:None,
        policy_revision:rec.binding.as_ref().ok_or("binding missing")?.policy_revision.clone() };
    matcher::match_fields(&grant, rec, &source, now, cfg.max_daily_per_grant)?;
    Ok(grant)
}

/// Called only after the owner proof is checked, in the sample's decision transaction.
pub(crate) fn in_transaction(home: &Path, tx: &Transaction<'_>, rec: &ApprovalRecord, owner: &str, approve: bool) -> Result<Vec<AuditEvent>, String> {
    let Some(grant) = SAMPLE_GRANT.try_with(Clone::clone).ok() else { return Ok(vec![]); };
    if !approve || grant.owner_user_id != owner || grant.created_from_approval_id != rec.id.as_str() {
        return Err("standing authorization requires its owner-approved sample".into());
    }
    let now = Utc::now();
    let cfg = matcher::settings(home, now)?;
    let source = matcher::live(home, rec)?;
    matcher::match_fields(&grant, rec, &source, now, cfg.max_daily_per_grant)?;
    if grant.expires_at > now + Duration::days(i64::from(cfg.max_valid_days)) { return Err("validity limit changed".into()); }
    let rows = store::list_for_owner(tx, owner)?;
    let replacement = rows.iter().find(|g| matches!(g.state, State::Active | State::Suspended)
        && g.agent_id == grant.agent_id && g.tool == grant.tool && g.source_kind == grant.source_kind && g.source_id == grant.source_id);
    if replacement.is_some_and(|g| g.state != State::Suspended || g.suspend_reason.as_deref() != Some(AWAITING_SAMPLE)) {
        return Err("source already has a standing authorization".into());
    }
    let count = rows.iter().filter(|g| matches!(g.state, State::Active | State::Suspended) && g.expires_at > now
        && replacement.is_none_or(|old| old.grant_id != g.grant_id)).count();
    if count >= cfg.max_grants_per_user as usize { return Err("standing grant limit reached".into()); }
    let mut events = Vec::new();
    if let Some(old) = replacement {
        store::revoke(tx, &old.grant_id, old.epoch, owner, "replaced_by_sample", now)?;
        let after = store::get(tx, &old.grant_id)?.ok_or("grant missing")?;
        events.push(event("standing_send_grant_revoked", owner, Some(old), &after, "replaced_by_sample"));
    }
    // Recheck the effective source inside the owner decision transaction: an
    // edit between prepare and decision must never seal the stale sample.
    super::lifecycle::validate_sample_source(home, &grant)?;
    if super::lifecycle::employee_incarnation(home, &grant.agent_id)?.as_str()
        != grant.employee_incarnation.as_deref().ok_or("employee incarnation missing")? {
        return Err("employee incarnation changed".into());
    }
    store::create(tx, &grant)?;
    events.push(event("standing_send_grant_created", owner, None, &grant, "owner_sample"));
    for event in &events { audit(home, event)?; }
    Ok(events)
}
