//! Account writes that touch several fields at once — `users.create` and
//! `users.update` — committed as ONE `BEGIN IMMEDIATE` transaction, so a
//! refused manager or a refused demotion leaves every other field of the
//! same request untouched, and a created account never exists without the
//! manager it was created with.

use chrono::Utc;
use rusqlite::{params, Connection, TransactionBehavior};
use uuid::Uuid;

use crate::db::{hash_password, UserDb};
use crate::models::{User, UserRole};
use crate::org::OrgError;
use crate::org_write::{reports_count, validate_manager, write_manager};
use crate::user_row::{bump_acl_generation, load_user};

/// Why a combined account write was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserWriteError {
    /// A reporting-line rule (coded; see [`OrgError::code`]).
    Org(OrgError),
    /// Anything else: bad input, duplicate email, storage error.
    Other(String),
}

impl std::fmt::Display for UserWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Org(e) => write!(f, "{e}"),
            Self::Other(e) => write!(f, "{e}"),
        }
    }
}

impl From<OrgError> for UserWriteError {
    fn from(e: OrgError) -> Self {
        Self::Org(e)
    }
}

fn other(e: impl std::fmt::Display) -> UserWriteError {
    UserWriteError::Other(e.to_string())
}

/// Fields of one `users.update`. `None` = leave as it is; for the two
/// clearable fields `Some(None)` = clear.
#[derive(Debug, Clone, Default)]
pub struct UserUpdate<'a> {
    pub display_name: Option<&'a str>,
    pub role: Option<UserRole>,
    pub password: Option<&'a str>,
    pub department: Option<Option<&'a str>>,
    pub manager: Option<Option<&'a str>>,
    pub preview_digest: Option<&'a str>,
    /// Live host setting, never a client-supplied preview value.
    pub preview_history_enabled: Option<bool>,
}

/// A new account (`users.create`).
#[derive(Debug, Clone)]
pub struct NewUser<'a> {
    pub email: &'a str,
    pub display_name: &'a str,
    pub password: &'a str,
    pub role: UserRole,
    pub department: Option<&'a str>,
    pub manager: Option<&'a str>,
}

fn clean_department(d: Option<&str>) -> Option<&str> {
    d.map(str::trim).filter(|d| !d.is_empty())
}

pub(crate) fn apply_update(
    tx: &Connection,
    user_id: &str,
    update: &UserUpdate<'_>,
    password_hash: Option<&str>,
) -> Result<bool, UserWriteError> {
    let now = Utc::now().to_rfc3339();
    let before = load_user(tx, user_id)
        .map_err(other)?
        .ok_or(UserWriteError::Org(OrgError::UserNotFound))?;
    if let Some(expected) = update.preview_digest {
        // A role change has authority effects not described by this preview.
        if update.role.is_some() { return Err(other("preview cannot include a role change")); }
        let history = update.preview_history_enabled.ok_or(OrgError::PreviewStale)?;
        let actual = crate::org::manager_change_digest_on(tx, user_id, update.manager, update.department, history)?;
        if expected != actual { return Err(OrgError::PreviewStale.into()); }
    }
    // Check the stored credential before any field changes, including a
    // password supplied in this same request. All role writers use this path.
    if matches!(update.role, Some(UserRole::Admin | UserRole::Manager)) {
        let has_password: bool = tx.query_row("SELECT password_hash <> '' FROM users WHERE id=?1",
            [user_id], |r| r.get(0)).map_err(other)?;
        if !has_password { return Err(other("role_requires_local_password")); }
    }
    // An Employee cannot be anyone's manager (Q2).
    if update.role == Some(UserRole::Employee) && reports_count(tx, user_id).map_err(other)? > 0 {
        return Err(OrgError::HasReports.into());
    }
    if let Some(Some(m)) = update.manager {
        validate_manager(tx, Some(user_id), m)?;
    }
    if let Some(name) = update.display_name {
        tx.execute(
            "UPDATE users SET display_name = ?1, updated_at = ?2 WHERE id = ?3",
            params![name, now, user_id],
        )
        .map_err(other)?;
    }
    let mut revoked = false;
    if let Some(r) = update.role {
        tx.execute(
            "UPDATE users SET role = ?1, updated_at = ?2 WHERE id = ?3",
            params![r.to_string(), now, user_id],
        )
        .map_err(other)?;
        // Read effective policy after the role write: demoting its acknowledging
        // Admin may itself turn the policy off. Errors narrow authority too.
        if before.role == UserRole::Admin && r != UserRole::Admin
            && !crate::chat_link::read_member_policy(tx).is_ok_and(|policy| policy.enabled) {
            revoked = crate::chat_link::revoke_member_self_links(tx, user_id).map_err(other)?;
        }
    }
    if let Some(hash) = password_hash {
        // Changing the password clears the forced-change flag (C1 fix).
        tx.execute(
            "UPDATE users SET password_hash = ?1, updated_at = ?2, must_change_password = 0 WHERE id = ?3",
            params![hash, now, user_id],
        )
        .map_err(other)?;
    }
    if let Some(dept) = update.department {
        tx.execute(
            "UPDATE users SET department = ?1, updated_at = ?2 WHERE id = ?3",
            params![clean_department(dept), now, user_id],
        )
        .map_err(other)?;
    }
    if let Some(manager) = update.manager {
        write_manager(tx, user_id, manager)?;
    }
    // Role, the forced-change flag and the manager are live-context input.
    if update.role.is_some() || update.password.is_some() || update.manager.is_some() || update.department.is_some() {
        bump_acl_generation(tx).map_err(other)?;
    }
    Ok(revoked)
}

impl UserDb {
    /// Apply every field of `update` or none of them. Refusals: the user
    /// does not exist ([`OrgError::UserNotFound`]), a demotion to Employee
    /// while direct reports exist ([`OrgError::HasReports`]), and every
    /// [`Self::set_manager`] refusal for the manager field.
    pub fn apply_user_update(&self, user_id: &str, update: &UserUpdate<'_>) -> Result<(), UserWriteError> {
        self.apply_user_update_as(None, user_id, update)
    }

    /// [`Self::apply_user_update`] attributed to the acting Admin in the
    /// admin eligibility log, in the same transaction (F6 S1/S2: a role
    /// change records who promoted or demoted the account).
    pub fn apply_user_update_as(&self, actor: Option<&str>, user_id: &str, update: &UserUpdate<'_>) -> Result<(), UserWriteError> {
        self.apply_user_update_as_with_history(actor, user_id, update, || Ok(update.preview_history_enabled)).map(|_| ())
    }

    /// Read the live config under the same authority lease as the commit.
    /// The gateway supplies this reader, not a value from the request.
    /// Returns the revoked user ID only after commit, for receipt retirement.
    pub fn apply_user_update_as_with_history(
        &self, actor: Option<&str>, user_id: &str, update: &UserUpdate<'_>,
        history: impl FnOnce() -> Result<Option<bool>, String>,
    ) -> Result<Option<String>, UserWriteError> {
        let _authority = self.google_authority_write().map_err(UserWriteError::Other)?;
        let mut checked = update.clone();
        if checked.preview_digest.is_some() {
            checked.preview_history_enabled = history().map_err(UserWriteError::Other)?;
        }
        let update = &checked;
        // Hash before taking the write lock: argon2 is slow on purpose.
        let password_hash = update.password.map(hash_password).transpose().map_err(UserWriteError::Other)?;
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(other)?;
        let since = crate::admin_eligibility::high_water(&tx).map_err(other)?;
        let before = load_user(&tx, user_id).map_err(other)?.ok_or(OrgError::UserNotFound)?;
        let revoked = apply_update(&tx, user_id, update, password_hash.as_deref())?;
        // Authority and its audit commit together. Audit failure rolls back
        // every field, including legacy updates that carry no preview digest.
        let detail = serde_json::json!({
            "manager_before": before.manager_user_id,
            "manager_after": update.manager.unwrap_or(before.manager_user_id.as_deref()),
            "department_before": before.department,
            "department_after": update.department.map(clean_department).unwrap_or(before.department.as_deref()),
            "preview_digest": update.preview_digest,
        }).to_string();
        for action in [Some("user.update"), update.manager.map(|_| "user.set_manager")].into_iter().flatten() {
            tx.execute("INSERT INTO auth_audit_log (user_id, action, target, detail, ip, timestamp)
                VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                params![actor, action, user_id, detail, Utc::now().to_rfc3339()]).map_err(other)?;
        }
        if let Some(actor) = actor { crate::admin_eligibility::stamp_actor(&tx, since, actor).map_err(other)?; }
        tx.commit().map_err(other)?;
        Ok(revoked.then(|| user_id.to_owned()))
    }

    /// Self-service password change by the account holder in their own
    /// authenticated session (`users.change_password`, `ctx.user_id ==
    /// user_id`; the caller verified the current password). Same write as
    /// [`Self::update_user`] with only the password, plus the F6 Q3 stamp:
    /// the `credential_changes` row is marked owner-authenticated in the
    /// same transaction (F6d), so a later Personal restore accepts it.
    pub fn change_own_password(&self, user_id: &str, new_password: &str) -> Result<(), String> {
        let _authority = self.google_authority_write()?;
        let password_hash = hash_password(new_password)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| format!("update error: {e}"))?;
        let since = crate::credential_changes::high_water(&tx)?;
        let update = UserUpdate { password: Some(new_password), ..UserUpdate::default() };
        apply_update(&tx, user_id, &update, Some(&password_hash)).map_err(|e| match e {
            UserWriteError::Org(OrgError::UserNotFound) => "user not found".to_string(),
            other => format!("update error: {other}"),
        })?;
        crate::credential_changes::stamp_owner(&tx, since, user_id)?;
        tx.commit().map_err(|e| format!("update error: {e}"))
    }

    /// Create an account with its department and manager in one
    /// transaction: a manager that fails the [`Self::set_manager`] checks
    /// means no account is created at all.
    pub fn create_user_with(&self, new: &NewUser<'_>) -> Result<User, UserWriteError> {
        self.create_user_with_credentials(None, new, false)
    }

    /// Create an invitation-only account. An empty stored hash is not a valid
    /// Argon2 hash, so no password (including an empty one) can authenticate.
    /// The supplied `NewUser.password` is deliberately ignored.
    pub fn create_invited_user_with(&self, new: &NewUser<'_>) -> Result<User, UserWriteError> {
        self.create_user_with_credentials(None, new, true)
    }

    /// [`Self::create_user_with`] / [`Self::create_invited_user_with`]
    /// attributed to the acting Admin in the admin eligibility log (an Admin
    /// creation records its creator, F6 S2).
    pub fn create_user_as(&self, actor: Option<&str>, new: &NewUser<'_>, invite: bool) -> Result<User, UserWriteError> {
        self.create_user_with_credentials(actor, new, invite)
    }

    fn create_user_with_credentials(&self, actor: Option<&str>, new: &NewUser<'_>, invite: bool) -> Result<User, UserWriteError> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let password_hash = if invite {
            String::new()
        } else {
            hash_password(new.password).map_err(UserWriteError::Other)?
        };
        let department = clean_department(new.department);
        let mut conn = self.conn();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(other)?;
        let since = crate::admin_eligibility::high_water(&tx).map_err(other)?;
        tx.execute(
            "INSERT INTO users (id, email, display_name, password_hash, role, status, created_at, updated_at, department, must_change_password)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?6, ?7, ?8)",
            params![id, new.email, new.display_name, password_hash, new.role.to_string(), now, department, invite],
        )
        .map_err(|e| UserWriteError::Other(format!("failed to create user: {e}")))?;
        if let Some(m) = new.manager {
            validate_manager(&tx, Some(&id), m)?;
            write_manager(&tx, &id, Some(m))?;
            bump_acl_generation(&tx).map_err(other)?;
        }
        if let Some(actor) = actor { crate::admin_eligibility::stamp_actor(&tx, since, actor).map_err(other)?; }
        // Return the row as stored (timestamps included).
        let user = load_user(&tx, &id)
            .map_err(other)?
            .ok_or_else(|| other("created user vanished"))?;
        tx.commit().map_err(other)?;
        Ok(user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chat_link, test_support::test_db, UserStatus};

    fn self_link(db: &UserDb, user: &str) -> crate::otp::ChatApprovalProof {
        let started = chat_link::start(db, user, "telegram", "session").unwrap();
        chat_link::match_code(db, "telegram", &chat_link::parse_code(&started.code).unwrap(),
            "123", "bot", "123", "Admin", true).unwrap();
        chat_link::confirm(db, user, &started.handshake_id, "session").unwrap()
    }

    #[test]
    fn user_update_demotion_revokes_self_links_and_sessions_even_when_suspended() {
        for suspended in [false, true] {
            for role in [UserRole::Employee, UserRole::Manager] {
                let (db, _home) = test_db();
                let user = db.create_user("admin@example.test", "Admin", "test-password", UserRole::Admin).unwrap();
                let proof = self_link(&db, &user.id);
                let otp = db.request_otp(&user.email).unwrap().unwrap();
                let pending = chat_link::start(&db, &user.id, "telegram", "session").unwrap();
                db.mfa_challenge(&user.id, crate::mfa::FirstFactor::Password, true, Utc::now().timestamp()).unwrap();
                let (family, secret, _) = db.remember_create(&user.id, user.credential_epoch,
                    &Uuid::new_v4().to_string(), "Browser", None, 180, 1000, false,
                    |_, _, family| Ok(family.to_owned())).unwrap();
                // Include damaged legacy provenance and preserve admin-prefilled bindings.
                db.bind_channel_identity(&user.id, "googlechat", "users/123", true).unwrap();
                db.conn().execute("UPDATE channel_identities SET proof_method='chat_handshake'
                    WHERE user_id=?1 AND channel='googlechat'", [&user.id]).unwrap();
                db.bind_channel_identity(&user.id, "slack", "prefilled", true).unwrap();
                if suspended { db.set_user_status(&user.id, UserStatus::Suspended).unwrap(); }
                let epoch = db.get_user(&user.id).unwrap().unwrap().credential_epoch;
                let revoked = db.apply_user_update_as_with_history(None, &user.id,
                    &UserUpdate { role: Some(role), ..Default::default() }, || Ok(None)).unwrap();
                assert_eq!(revoked, Some(user.id.clone()));
                let current = db.get_user(&user.id).unwrap().unwrap();
                assert_eq!(current.role, role);
                assert_eq!(current.credential_epoch, epoch + 1);
                assert!(proof.proof_id.is_some());
                assert!(db.approval_proofs(&user.id).unwrap().is_empty());
                let bindings = db.channel_identities_for_user(&user.id).unwrap();
                assert_eq!(bindings.len(), 1);
                assert_eq!(bindings[0].channel_user_id, "prefilled");
                assert!(db.verify_otp(&otp.challenge_id, &otp.code).is_err());
                assert!(!db.remember_session_valid(Some(&family), &user.id, 1001).unwrap());
                assert!(db.remember_rotate(&secret, 1001, false, |_, _, _| Ok(())).is_err());
                assert_eq!(db.conn().query_row("SELECT COUNT(*) FROM mfa_challenges WHERE user_id=?1",
                    [&user.id], |r| r.get::<_, i64>(0)).unwrap(), 0);
                assert_eq!(chat_link::status(&db, &user.id, &pending.handshake_id).unwrap().unwrap().status,
                    chat_link::HandshakeStatus::Rejected);
                if suspended {
                    db.set_user_status(&user.id, UserStatus::Active).unwrap();
                    assert!(db.approval_proofs(&user.id).unwrap().is_empty());
                    assert!(db.verify_otp(&otp.challenge_id, &otp.code).is_err());
                }
            }
        }
    }

    #[test]
    fn user_update_demotion_keeps_self_link_only_with_effective_enabled_policy() {
        for policy in ["enabled", "unreadable", "ack_demoted"] {
            let (db, _home) = test_db();
            let actor = db.create_user("actor@example.test", "Actor", "test-password", UserRole::Admin).unwrap();
            let user = db.create_user("admin@example.test", "Admin", "test-password", UserRole::Admin).unwrap();
            let acknowledger = if policy == "ack_demoted" { &user } else { &actor };
            chat_link::set_member_policy(&db, &acknowledger.id, acknowledger.credential_epoch, 0, true, true).unwrap();
            let proof = self_link(&db, &user.id);
            if policy == "unreadable" { db.conn().execute("DELETE FROM chat_link_policy", []).unwrap(); }
            let revoked = db.apply_user_update_as_with_history(Some(&actor.id), &user.id,
                &UserUpdate { role: Some(UserRole::Employee), ..Default::default() }, || Ok(None)).unwrap();
            if policy == "enabled" {
                assert_eq!(revoked, None);
                assert_eq!(db.approval_proof(&user.id, "telegram").unwrap(), Some(proof));
                assert_eq!(db.get_user(&user.id).unwrap().unwrap().credential_epoch, user.credential_epoch);
            } else {
                assert_eq!(revoked, Some(user.id.clone()));
                assert!(db.channel_identities_for_user(&user.id).unwrap().is_empty());
                assert_eq!(db.get_user(&user.id).unwrap().unwrap().credential_epoch, user.credential_epoch + 1);
            }
        }
    }

    #[test]
    fn user_update_revocation_failure_rolls_back_entire_demotion() {
        for injection in ["BEFORE DELETE ON channel_identities", "BEFORE UPDATE ON otp_challenges",
            "BEFORE UPDATE OF credential_epoch ON users", "BEFORE DELETE ON mfa_challenges",
            "BEFORE UPDATE ON chat_link_handshakes", "BEFORE UPDATE ON auth_meta"] {
            let (db, _home) = test_db();
            let user = db.create_user("admin@example.test", "Admin", "test-password", UserRole::Admin).unwrap();
            let proof = self_link(&db, &user.id);
            let otp = db.request_otp(&user.email).unwrap().unwrap();
            chat_link::start(&db, &user.id, "telegram", "session").unwrap();
            db.mfa_challenge(&user.id, crate::mfa::FirstFactor::Password, true, Utc::now().timestamp()).unwrap();
            db.conn().execute_batch(&format!("CREATE TRIGGER fail_revoke {injection}
                BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;")).unwrap();
            assert!(db.apply_user_update(&user.id, &UserUpdate {
                role: Some(UserRole::Employee), display_name: Some("Changed"), ..Default::default()
            }).is_err(), "{injection}");
            db.conn().execute_batch("DROP TRIGGER fail_revoke").unwrap();
            let current = db.get_user(&user.id).unwrap().unwrap();
            assert_eq!(current.role, UserRole::Admin, "{injection}");
            assert_eq!(current.display_name, user.display_name);
            assert_eq!(current.credential_epoch, user.credential_epoch);
            assert_eq!(db.approval_proof(&user.id, "telegram").unwrap(), Some(proof));
            assert!(db.verify_otp(&otp.challenge_id, &otp.code).is_ok());
        }
    }
}
