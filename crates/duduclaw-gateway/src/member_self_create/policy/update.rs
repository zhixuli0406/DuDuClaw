//! Recheck member-created employees at the locked settings write boundary.
use super::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::Path;

pub(crate) const REFUSED: &str = "自建 AI 員工只能縮小權限、工具、帳號範圍與預算，不能超過範本或一般員工的限制。請管理員協助調整。";
const UNAVAILABLE: &str = "無法確認自建 AI 員工的範本與權限限制，設定未儲存。請管理員確認。";

/// These exact fields may pass the ordinary admin-only diff only after this
/// module has proven narrowing against both the stored file and P2 baseline.
pub(crate) fn narrowing_exception(path: &str) -> bool {
    path == "model.account_pool" || KEEPABLE_PERMISSIONS.iter().copied()
        .chain(["can_create_agents"])
        .any(|key| path == format!("permissions.{key}"))
}

fn at<'a>(table: &'a Table, section: &str, key: &str) -> Option<&'a Value> {
    table.get(section)?.as_table()?.get(key)
}

fn only_narrows(before: &Table, after: &Table) -> Result<()> {
    for key in KEEPABLE_PERMISSIONS.iter().copied().chain(["can_create_agents"]) {
        let b = at(before, "permissions", key).and_then(Value::as_bool)
            .ok_or(PolicyViolation::InvalidPolicy)?;
        let a = at(after, "permissions", key).and_then(Value::as_bool)
            .ok_or(PolicyViolation::InvalidPolicy)?;
        if a && !b { return Err(PolicyViolation::InvalidPolicy); }
    }
    let b = string_list(section(before, "model")?, "account_pool")?;
    let a = string_list(section(after, "model")?, "account_pool")?;
    if !b.is_empty() && (a.is_empty() || a.iter().any(|id| !b.contains(id))) {
        return Err(PolicyViolation::InvalidPolicy);
    }
    if duduclaw_core::agent_toml::authority::authority_diff(before, after).iter()
        .any(|change| !narrowing_exception(&change.key)) {
        return Err(PolicyViolation::InvalidPolicy);
    }
    // These nested restrictions are not all covered by the shared authority
    // list. Preserve them until a monotonic rule is explicitly defined.
    for section_name in ["guardrails", "container"] {
        let b = section(before, section_name)?;
        let a = section(after, section_name)?;
        for (key, value) in b.into_iter().flatten() {
            if a.and_then(|table| table.get(key)) != Some(value) {
                return Err(PolicyViolation::InvalidPolicy);
            }
        }
    }
    Ok(())
}

/// Reuse P2's template narrowing, including its forced-off grants and budget
/// cap. Check the resulting artifact, not the submitted RPC fields.
pub(super) fn verify_update(before: &Table, after: &mut Table, ctx: &PolicyContext<'_>) -> Result<()> {
    only_narrows(before, after)?;
    let baseline = narrow(template_table(ctx.template, ctx.kept_permissions)?, ctx)?;
    // The template constrains authority, not editable display/model preferences.
    let mut ceiling = after.clone();
    for key in ["permissions", "capabilities", "budget", "container", "guardrails"] {
        match baseline.get(key) {
            Some(value) => { ceiling.insert(key.into(), value.clone()); },
            None => { ceiling.remove(key); },
        }
    }
    section_mut(&mut ceiling, "model")?.insert("account_pool".into(), strings(ctx.account_pool.to_vec()));
    only_narrows(&ceiling, after)?;
    for (section_name, key) in forced_off_fields() {
        if at(after, section_name, key).and_then(Value::as_bool) != Some(false) {
            return Err(PolicyViolation::InvalidPolicy);
        }
    }
    if at(after, "agent", "role").and_then(Value::as_str) != Some("specialist")
        || FORBIDDEN_SECTIONS.iter().any(|key| after.contains_key(*key)) {
        return Err(PolicyViolation::InvalidPolicy);
    }
    // Turning a permission off also installs P2's matching tool denials.
    // The checks above already refused removal of any existing denial.
    let permissions = section(after, "permissions")?.ok_or(PolicyViolation::InvalidPolicy)?;
    let denied = denied_tools(after, permissions)?;
    section_mut(after, "capabilities")?.insert("denied_tools".into(), strings(denied));
    let mut checked = after.clone();
    // The settings writer's migration marker is metadata, not a permission.
    section_mut(&mut checked, "permissions")?.remove("permissions_enforced_since");
    validate_config(&checked)?;
    Ok(())
}

/// Called inside the agent file lock. A missing/corrupt identity store cannot
/// make a member-created employee look like an ordinary employee. Admins retain
/// their existing authority, including recovery when the template is gone.
pub(crate) fn check_locked(home: &Path, agent: &str, admin: bool,
    before: &Table, after: &mut Table) -> std::result::Result<bool, String> {
    if admin { return Ok(false); }
    let conn = Connection::open_with_flags(home.join("users.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| UNAVAILABLE.to_string())?;
    let record: Option<(String, i64)> = conn.query_row(
        "SELECT template_key, template_revision FROM member_self_created_agents WHERE agent_name=?1",
        [agent], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(|_| UNAVAILABLE.to_string())?;
    let Some((key, revision)) = record else { return Ok(false); };
    let opening = duduclaw_auth::self_create::openings_in(&conn)
        .map_err(|_| UNAVAILABLE.to_string())?.into_iter()
        .find(|opening| opening.template_key == key && opening.revision == revision)
        .ok_or_else(|| UNAVAILABLE.to_string())?;
    let settings = crate::member_self_create::settings::Settings::read(home);
    if !settings.valid { return Err(UNAVAILABLE.into()); }
    crate::company_templates::with_current(home, &key, |template| {
        if revision <= 0 || template.revision != revision as u64 { return Err(UNAVAILABLE.into()); }
        let display = at(after, "agent", "display_name").and_then(Value::as_str).unwrap_or("").to_owned();
        let reports = at(before, "agent", "reports_to").and_then(Value::as_str).filter(|v| !v.is_empty());
        let ctx = PolicyContext { template: &template, opening_revision: revision,
            kept_permissions: &opening.kept_permissions, agent_name: agent, display_name: &display,
            reports_to: reports, account_pool: &settings.account_pool,
            monthly_limit_cents: DEFAULT_MONTHLY_LIMIT_CENTS };
        verify_update(before, after, &ctx).map_err(|_| REFUSED.to_string())?;
        Ok(true)
    }).map_err(|error| if error == REFUSED { error } else { UNAVAILABLE.into() })
}
