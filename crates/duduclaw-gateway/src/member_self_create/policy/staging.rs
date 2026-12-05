//! The sole member-created agent.toml writer. The lock capability cannot be
//! constructed outside this module or escape the revision-locked callback.
use std::{io::Write, path::Path};
use duduclaw_auth::self_create::{require_opening_in, TemplateOpening};
use super::{PolicyContext, VerifiedAgentToml};

pub(crate) struct RevisionWriter<'a> {
    template: &'a crate::company_templates::CompanyTemplate,
}

pub(crate) fn with_revision<T>(home: &Path, key: &str,
    run: impl FnOnce(RevisionWriter<'_>) -> Result<T, String>) -> Result<T, String> {
    let mut entered = false;
    let result = crate::company_templates::with_current(home, key, |template| {
        entered = true;
        run(RevisionWriter { template: &template })
    });
    if !entered { return Err("self_create_template_changed".into()); }
    result
}

impl RevisionWriter<'_> {
    /// Ownership of `verified` is intentional: raw text cannot call this writer.
    /// The template lock and caller's IMMEDIATE transaction cover validation,
    /// the temp-file write and atomic rename. No mutation follows verification.
    pub(crate) fn write_staged(&self, verified: VerifiedAgentToml, stage: &Path,
        ctx: &PolicyContext<'_>, opening: &TemplateOpening, conn: &rusqlite::Connection,
    ) -> Result<(), String> {
        if conn.is_autocommit() { return Err("self_create_policy_violation".into()); }
        require_opening_in(conn, opening)?;
        if verified.template_id != self.template.id || verified.template_revision != self.template.revision
            || verified.opening_revision != opening.revision || opening.template_key != self.template.id
            || opening.revision <= 0 || opening.revision as u64 != self.template.revision
            || ctx.kept_permissions != opening.kept_permissions {
            return Err("self_create_template_changed".into());
        }
        let current = PolicyContext { template: self.template, opening_revision: opening.revision,
            kept_permissions: &opening.kept_permissions, agent_name: ctx.agent_name,
            display_name: ctx.display_name, reports_to: ctx.reports_to,
            account_pool: ctx.account_pool, monthly_limit_cents: ctx.monthly_limit_cents };
        let checked = super::verify_final(verified.content.clone(), &current).map_err(|e| e.to_string())?;
        if checked.context_digest != verified.context_digest {
            return Err("self_create_template_changed".into());
        }
        let target = stage.join("agent.toml");
        match std::fs::symlink_metadata(&target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            _ => return Err("self_create_policy_violation".into()),
        }
        let temp = stage.join(format!(".agent-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
            let mut file = options.open(&temp)?;
            file.write_all(verified.content.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temp, &target)
        })();
        if result.is_err() { let _ = std::fs::remove_file(&temp); }
        result.map_err(|_| "self_create_retry".into())
    }
}
