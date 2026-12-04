//! Live dashboard Admin + session-bound password/TOTP proof, never CLI approval.
use super::*;
use duduclaw_auth::acl::ContextOrigin;
use crate::redaction_leak_test::{self as harness, Input};

const METHOD: &str = "redaction.leak_test.run";
const REFUSED: &str = "Leak test requires a live dashboard Admin and fresh password/MFA confirmation.";
const FAILED: &str = "Leak test could not complete. No request contents were retained.";
static RUN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub(super) fn owns(method: &str) -> bool {
    method.split('.').take(2).eq(["redaction", "leak_test"])
}

fn dashboard_actor(ctx: &UserContext) -> Result<(), &'static str> {
    if ctx.origin != ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
        || !ctx.is_admin() || ctx.must_change_password {
        return Err(REFUSED);
    }
    Ok(())
}

fn authorize_execution(home: &Path, db: &UserDb, ctx: &UserContext, session: &str, input: &Input) -> Result<Option<String>, String> {
    dashboard_actor(ctx)?;
    super::system_update_config::require_live_admin_at_commit(home, ctx)?;
    let owner = crate::personal_visibility::live_personal_owner(home, &input.agent)
        .map_err(|_| REFUSED)?;
    if owner.as_deref().is_some_and(|owner| owner != ctx.user_id) { return Err(REFUSED.into()); }
    let now = chrono::Utc::now().timestamp();
    let proof = db.migration_confirmation_session(&ctx.user_id, session, ctx.credential_epoch, now)
        .map_err(|_| REFUSED)?.ok_or(REFUSED)?;
    super::isolation_connectors_rpc::authorize_step_up(Some(&proof), &ctx.user_id, &input.step_up_csrf, now)
        .map_err(str::to_owned)?;
    Ok(owner)
}

impl MethodHandler {
    pub(crate) async fn handle_redaction_leak_test(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if method != METHOD || dashboard_actor(ctx).is_err() {
            return WsFrame::error_response("", REFUSED);
        }
        let session = match crate::google_personal::session_for(&ctx.user_id) {
            Ok(value) => value,
            Err(_) => return WsFrame::error_response("", REFUSED),
        };
        let input: Input = match serde_json::from_value(params) {
            Ok(value) => value,
            Err(_) => return WsFrame::error_response("", "Invalid leak-test inputs."),
        };
        if harness::validate(&input).is_err() {
            return WsFrame::error_response("", "Invalid leak-test inputs.");
        }
        let Some(db) = self.user_db.read().await.clone() else {
            return WsFrame::error_response("", REFUSED);
        };
        let owner = match authorize_execution(&self.home_dir, &db, ctx, &session, &input) {
            Ok(owner) => owner,
            Err(_) => return WsFrame::error_response("", REFUSED),
        };
        let permit = match RUN.try_acquire() {
            Ok(permit) => permit,
            Err(_) => return WsFrame::error_response("", "A leak test is already running."),
        };
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        let runtime = tokio::runtime::Handle::current();
        // Own the permit, cleanup and final audit independently of the socket.
        // Blocking file parsers cannot stall the dashboard's async executor.
        // Even if a filesystem read stalls, no second run can enter until the
        // first worker really leaves; the RPC itself still has a deadline.
        let work = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // Driver/provider diagnostics can contain SQL or parser excerpts.
            // Only the explicit, fixed-schema database audit may survive.
            tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || runtime.block_on(async move {
                execute(&home, &db, &ctx, &session, &input, owner).await
            }))
        });
        match tokio::time::timeout(std::time::Duration::from_secs(125), work).await {
            Ok(Ok(Ok(summary))) => WsFrame::ok_response("", summary),
            Ok(Ok(Err(_))) | Ok(Err(_)) | Err(_) => WsFrame::error_response("", FAILED),
        }
    }
}

// Kept separate so tests can revoke authority after admission but before the
// scheduled worker enters. Never trust the connection's cached Admin role.
async fn execute(home: &Path, db: &UserDb, ctx: &UserContext, session: &str, input: &Input, admitted_owner: Option<String>) -> Result<Value, String> {
    use futures_util::FutureExt;
    if authorize_execution(home, db, ctx, session, input)? != admitted_owner { return Err(REFUSED.into()); }
    db.log_action(Some(&ctx.user_id), "redaction.leak_test.requested", None, None, None)
        .map_err(|_| FAILED.to_string())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    // A blocked synchronous reader cannot be forcibly cancelled. Keep the
    // permit and stop subsequent work as soon as it returns after the deadline.
    let authorized = || std::time::Instant::now() < deadline
        && authorize_execution(home, db, ctx, session, input).is_ok_and(|owner| owner == admitted_owner);
    let outcome = std::panic::AssertUnwindSafe(tokio::time::timeout(
        std::time::Duration::from_secs(120), harness::run(home, input, &authorized)))
        .catch_unwind().await;
    let completed = matches!(&outcome, Ok(Ok(Ok(_)))) && authorized();
    let summary = match outcome {
        Ok(Ok(Ok(checks))) if completed => checks.summary(),
        _ => harness::Assertions::default().summary(),
    };
    let retained = input.keep && completed && authorized() && harness::retain_summary(home, &summary).is_ok();
    // Fixed schema only: no agent input, query, user text, diagnostic or capture.
    db.log_action(Some(&ctx.user_id), METHOD, None,
        Some(&json!({"completed": completed, "retained": retained, "summary": summary}).to_string()), None)
        .map_err(|_| FAILED.to_string())?;
    if !completed || (input.keep && !retained) { return Err(FAILED.to_string()); }
    Ok(summary)
}

#[cfg(test)]
mod tests;
