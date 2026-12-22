//! A company rule conveys no authority over a Personal employee. A request
//! exposes only a matched rule to its member. Approval is prospective only.
use super::*;
use crate::autopilot_approval::rule_revision_hash;
use crate::autopilot_store::odoo;
use rusqlite::{OptionalExtension, params};

const STORAGE: &str = "odoo_assignment_storage_unavailable";
const GET: &str = "SELECT serial,generation,digest,allowed FROM autopilot_odoo_grants WHERE member=?1 AND rule_id=?2";
const REPLACE: &str = "INSERT OR REPLACE INTO autopilot_odoo_grants(member,rule_id,digest,generation,allowed) VALUES(?1,?2,?3,?4,?5)";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    rule_id: String,
    generation: String,
    digest: String,
    allow: bool,
}

fn preview(
    home: &Path,
    rule: &AutopilotRuleRow,
    fp: &str,
    m: &OdooAssignee,
) -> Check<Option<(String, Value)>> {
    let owner =
        crate::personal_visibility::live_personal_owner(home, &m.target).map_err(|_| DENIED)?;
    if !m.fallback && owner.is_none() {
        return Ok(None);
    }
    if owner
        .as_ref()
        .is_some_and(|id| id != &m.member || rule.owner_department.is_some())
    {
        return Err(DENIED);
    }
    let db = crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    let live = db
        .live_user_context(&m.member)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    if live.requires_password_change()
        || i64::try_from(live.credential_epoch).ok() != Some(m.epoch)
        || live.owner_only_denied(&m.target)
        || !live.has_agent_access(&m.target, duduclaw_auth::AccessLevel::Operator)
        || crate::personal_visibility::delegation_refusal_for_user(home, true, &m.member, &m.target)
            .is_some()
        || db.acl_generation().map_err(|_| DENIED)? != live.acl_generation
    {
        return Err(DENIED);
    }
    let action: Value = serde_json::from_str(&rule.action).map_err(|_| DENIED)?;
    let mut skills = Map::new();
    for step in action["steps"].as_array().ok_or(DENIED)? {
        if step["type"] != "run_skill" {
            continue;
        }
        let name = step["skill_name"].as_str().ok_or(DENIED)?;
        duduclaw_agent::skill_state::validate_skill_name(name).map_err(|_| DENIED)?;
        if duduclaw_agent::skill_state::read_disabled(home, &m.target).is_disabled(name) {
            return Err(DENIED);
        }
        let dir = home
            .join("agents")
            .join(&m.target)
            .join("SKILLS")
            .canonicalize()
            .map_err(|_| DENIED)?;
        let path = dir
            .join(format!("{name}.md"))
            .canonicalize()
            .map_err(|_| DENIED)?;
        if path.parent() != Some(dir.as_path()) {
            return Err(DENIED);
        }
        skills.insert(
            name.into(),
            json!(crate::execution_source::skill_hash(
                &std::fs::read(path).map_err(|_| DENIED)?
            )),
        );
    }
    let display = json!({"rule":rule.name,"conditions":serde_json::from_str::<Value>(&rule.conditions).map_err(|_|DENIED)?,
        "action":action,"skills":skills,"employee":m.target,"personal":owner.is_some(),
        "department":rule.owner_department,"active_window":rule.active_window,"run_policy":rule.run_policy});
    if !crate::autopilot_approval::credential_free(&display) {
        return Err(DENIED);
    }
    Ok(Some((
        payload_hash(&json!([rule_revision_hash(rule), binding(fp, m), display])),
        display,
    )))
}

pub(super) fn proof(
    home: &Path,
    rule: &AutopilotRuleRow,
    fp: &str,
    m: &OdooAssignee,
    max_grant: i64,
    request: bool,
) -> Check<Option<Value>> {
    let Some((digest, _)) = preview(home, rule, fp, m)? else {
        return Ok(None);
    };
    let conn = odoo::open(home).map_err(|_| STORAGE)?;
    let current = conn
        .query_row(GET, params![m.member, rule.id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })
        .optional()
        .map_err(|_| STORAGE)?;
    if let Some((serial, generation, saved, allowed)) = current.as_ref() {
        if saved == &digest {
            if *allowed && *serial <= max_grant {
                return Ok(Some(json!([digest, generation])));
            }
            return Err("odoo_owner_consent_required");
        }
    }
    if request {
        // Never overwrite a grant changed while we were evaluating the rule.
        odoo::edit_grants(home, |tx| {
            let present = tx
                .query_row(GET, params![m.member, rule.id], |r| r.get::<_, i64>(0))
                .optional()
                .map_err(|_| STORAGE)?;
            if !odoo::rules(tx)?
                .iter()
                .any(|r| r.id == rule.id && rule_revision_hash(r) == rule_revision_hash(rule))
            {
                return Err(CHANGED.into());
            }
            if present == current.map(|v| v.0) {
                tx.execute(
                    REPLACE,
                    params![
                        m.member,
                        rule.id,
                        digest,
                        uuid::Uuid::new_v4().to_string(),
                        false
                    ],
                )
                .map_err(|_| STORAGE)?;
            }
            Ok(())
        })
        .map_err(|_| STORAGE)?;
    }
    Err("odoo_owner_consent_required")
}

fn active_preview(home: &Path, user: &str, rule: &AutopilotRuleRow) -> Check<(String, Value)> {
    authorized(home, rule)?;
    let server = crate::odoo_identity::server::company_server(home)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    if !crate::odoo_identity::server::member_credentials_enabled(home) {
        return Err(DENIED);
    }
    let db = crate::decision_notify::open_user_db_read_only(home)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    let uid = db
        .odoo_credential_status(user)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?
        .odoo_uid;
    let m = mapping(home, &server.fp, uid)?;
    if m.member != user {
        return Err(DENIED);
    }
    let fields = json!({"agent_id":m.target});
    check_target(home, rule, fields.as_object().ok_or(DENIED)?, &m)?;
    preview(home, rule, &server.fp, &m)?.ok_or(DENIED)
}

pub(crate) fn manage(
    home: &Path,
    user: &str,
    change: Option<Change>,
    session: impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    odoo::edit_grants(home, |tx| {
        session()?;
        if let Some(c) = change {
            if c.allow {
                let rule = odoo::rules(tx)?
                    .into_iter()
                    .find(|r| r.id == c.rule_id)
                    .ok_or(DENIED)?;
                if active_preview(home, user, &rule)?.0 != c.digest {
                    return Err(CHANGED.into());
                }
            }
            // Revocation never depends on the rule, employee, server or key
            // still being available. A stale browser cannot revive an old grant.
            let removed=tx.execute("DELETE FROM autopilot_odoo_grants WHERE member=?1 AND rule_id=?2 AND generation=?3 AND digest=?4",
                params![user,c.rule_id,c.generation,c.digest]).map_err(|_|STORAGE)?;
            if removed != 1 {
                return Err(CHANGED.into());
            }
            if c.allow {
                tx.execute(
                    REPLACE,
                    params![
                        user,
                        c.rule_id,
                        c.digest,
                        uuid::Uuid::new_v4().to_string(),
                        true
                    ],
                )
                .map_err(|_| STORAGE)?;
            }
            session()?;
            return Ok(json!({"allowed":c.allow}));
        }
        let rules = odoo::rules(tx)?;
        let mut stmt=tx.prepare("SELECT rule_id,generation,digest,allowed FROM autopilot_odoo_grants WHERE member=?1 ORDER BY rule_id").map_err(|_|STORAGE)?;
        let mut rows = stmt.query([user]).map_err(|_| STORAGE)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|_| STORAGE)? {
            let rule: String = row.get(0).map_err(|_| STORAGE)?;
            let generation: String = row.get(1).map_err(|_| STORAGE)?;
            let digest: String = row.get(2).map_err(|_| STORAGE)?;
            let allowed: bool = row.get(3).map_err(|_| STORAGE)?;
            let display = rules
                .iter()
                .find(|r| r.id == rule)
                .and_then(|r| active_preview(home, user, r).ok())
                .filter(|(d, _)| d == &digest)
                .map(|(_, value)| value);
            out.push(json!({"rule_id":rule,"generation":generation,"digest":digest,"allowed":allowed,"preview":display}));
        }
        session()?;
        Ok(json!(out))
    })
}
