//! Read-only dashboard projections. Never supplies authority to the send path.
use std::path::Path;
use serde_json::{Value, json};
use super::{Grant, matcher, issuance};
use crate::approval::{ApprovalBroker, ApprovalRecord};

fn label(value: Option<String>) -> Value {
    value.filter(|s| !s.trim().is_empty()).map(|s| json!(crate::google_workspace::native_confirmation::card_field(&json!(s)))).unwrap_or(Value::Null)
}

fn base_row(home: &Path, grant: &Grant) -> Result<Value, String> {
    let mut row = serde_json::to_value(grant).map_err(|e| e.to_string())?;
    let db = crate::review_evidence::audience::readonly_db(&duduclaw_core::private_sqlite::approvals_db_path(&home))?;
    row["uses_today"] = matcher::day_bucket(home, chrono::Utc::now()).ok().and_then(|day|
        db.query_row("SELECT count(*) FROM standing_send_uses WHERE grant_id=?1 AND day_bucket=?2 AND outcome='authorized'",
            rusqlite::params![grant.grant_id, day.to_string()], |r| r.get::<_, u32>(0)).ok()).map_or(Value::Null, |n| json!(n));
    drop(db);
    row["owner_name"] = label(crate::review_evidence::audience::readonly_db(&home.join("users.db")).ok()
        .and_then(|db| db.query_row("SELECT display_name FROM users WHERE id=?1", [&grant.owner_user_id], |r| r.get::<_, String>(0)).ok()));
    row["agent_name"] = if duduclaw_core::is_valid_agent_id(&grant.agent_id) {
        label(std::fs::read_to_string(home.join("agents").join(&grant.agent_id).join("agent.toml")).ok()
            .and_then(|s| s.parse::<toml::Table>().ok()).and_then(|t| t.get("agent").and_then(|a| a.get("display_name"))
                .or_else(|| t.get("display_name")).and_then(|v| v.as_str()).map(str::to_owned)))
    } else { Value::Null };
    Ok(row)
}

pub(crate) fn row(home: &Path, grant: &Grant) -> Result<Value, String> {
    let mut row = base_row(home, grant)?;
    // Missing source files stay missing. Read labels without creating or migrating stores.
    let source_name = match grant.source_kind {
        super::SourceKind::Cron => crate::review_evidence::audience::readonly_db(&home.join("cron_tasks.db")).ok()
            .and_then(|db| crate::cron_store::CronStore::row_in_transaction(&db, &grant.source_id).ok().flatten()).map(|r| r.name),
        super::SourceKind::AssignSchedule => crate::review_evidence::audience::readonly_db(&home.join("tasks.db")).ok()
            .and_then(|db| crate::task_store::TaskStore::schedule_in_connection(&db, &grant.source_id).ok().flatten()).map(|r| r.title),
        super::SourceKind::AutopilotRule => crate::review_evidence::audience::readonly_db(&duduclaw_core::private_sqlite::private_db_path(home, "autopilot.db")).ok()
            .and_then(|db| db.query_row(crate::autopilot_store::RULE_SELECT, [&grant.source_id], crate::autopilot_store::row_to_rule).ok()).map(|r| r.name),
    };
    row["source_name"] = label(source_name);
    Ok(row)
}

pub(crate) async fn offer(home: &Path, rec: &ApprovalRecord, owner: &str) -> Option<Value> {
    let cfg = matcher::settings(home, chrono::Utc::now()).ok()?;
    let rows = ApprovalBroker::open(home).ok()?.list_standing_send_grants(Some(owner)).await.ok()?;
    // Reuse issuance validation rather than infer eligibility from displayed mail fields.
    let sample = issuance::prepare(home, rec, owner, json!({"subject_mode":"exact", "daily_cap":1, "valid_days":1})).await.ok()?;
    let replacement = rows.iter().find(|g| g.agent_id == sample.agent_id && g.source_kind == sample.source_kind
        && g.source_id == sample.source_id && g.tool == sample.tool && matches!(g.state, super::State::Active | super::State::Suspended));
    if replacement.is_some_and(|g| g.state != super::State::Suspended || g.suspend_reason.as_deref() != Some(issuance::AWAITING_SAMPLE)) { return None; }
    let count = rows.iter().filter(|g| matches!(g.state, super::State::Active | super::State::Suspended)
        && g.expires_at > chrono::Utc::now() && replacement.is_none_or(|old| old.grant_id != g.grant_id)).count();
    Some(json!({"max_daily_per_grant":cfg.max_daily_per_grant, "max_valid_days":cfg.max_valid_days,
        "max_grants_per_user":cfg.max_grants_per_user, "limit_reached":count >= cfg.max_grants_per_user as usize}))
}
