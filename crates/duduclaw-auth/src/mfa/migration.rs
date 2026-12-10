//! Five-minute migration authorization; never accepts client-supplied MFA state.
use super::*;
use subtle::ConstantTimeEq;

pub struct MigrationConfirmationSession {
    pub verified_at: u64,
    pub csrf: [u8; 32],
}

fn current_admin(conn: &Connection, user: &str, epoch: u64) -> Result<crate::User> {
    let user = crate::user_row::load_user(conn, user)?.ok_or(DENIED)?;
    if user.status != crate::UserStatus::Active || user.role != UserRole::Admin
        || user.credential_epoch != epoch {
        return Err(DENIED.into());
    }
    Ok(user)
}

impl UserDb {
    /// Password and an enrolled TOTP are both required. Failure counters and TOTP
    /// replay prevention share the same transaction as the persisted proof.
    #[allow(clippy::too_many_arguments)]
    pub fn migration_step_up(&self, user: &str, session: &str, epoch: u64,
        password: &str, code: &str, cipher: &dyn MfaCipher, now: i64,
    ) -> Result<MigrationConfirmationSession> {
        if session.is_empty() || session.len() > 128 || password.len() > 4096 || now < 0 {
            return Err(DENIED.into());
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| DENIED)?;
        current_admin(&tx, user, epoch)?;
        let (window, attempts): (i64, u32) = tx.query_row(
            "SELECT window,attempts FROM migration_step_up_attempts WHERE user_id=?1",
            [user], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|_| DENIED)?.unwrap_or((now, 0));
        if window > now || (now - window < 60 && attempts >= 5) { return Err(DENIED.into()); }
        tx.execute("INSERT INTO migration_step_up_attempts VALUES(?1,?2,?3)
            ON CONFLICT(user_id) DO UPDATE SET window=excluded.window,attempts=excluded.attempts",
            params![user, if now-window >= 60 {now} else {window},
                if now-window >= 60 {1} else {attempts+1}]).map_err(|_| DENIED)?;
        let password_hash: String = tx.query_row("SELECT password_hash FROM users WHERE id=?1", [user], |r| r.get(0)).map_err(|_| DENIED)?;
        if verify_password_hash(password, &password_hash).is_err() {
            audit(&tx, user, "migration.step_up_failed", None)?;
            tx.commit().map_err(|_| DENIED)?;
            return Err(DENIED.into());
        }
        if check_factor(&tx, user, code, false, cipher, now).is_err() {
            audit(&tx, user, "migration.step_up_failed", None)?;
            tx.commit().map_err(|_| DENIED)?;
            return Err(DENIED.into());
        }
        tx.execute("DELETE FROM migration_dashboard_proofs WHERE verified_at<?1 OR verified_at>?2",
            params![now - TTL, now]).map_err(|_| DENIED)?;
        let count: u32 = tx.query_row("SELECT COUNT(*) FROM migration_dashboard_proofs WHERE user_id=?1", [user], |r| r.get(0)).map_err(|_| DENIED)?;
        if count >= 20 { return Err(DENIED.into()); }
        let mut csrf = [0; 32];
        SystemRandom::new().fill(&mut csrf).map_err(|_| DENIED)?;
        tx.execute("INSERT INTO migration_dashboard_proofs VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(user_id,session_hash) DO UPDATE SET epoch=excluded.epoch,
            verified_at=excluded.verified_at,csrf=excluded.csrf",
            params![user, token_hash(session), epoch, now, csrf.as_slice()]).map_err(|_| DENIED)?;
        audit(&tx, user, "migration.step_up", None)?;
        tx.commit().map_err(|_| DENIED)?;
        Ok(MigrationConfirmationSession { verified_at: now as u64, csrf })
    }

    pub fn migration_confirmation_session(&self, user: &str, session: &str,
        epoch: u64, now: i64,
    ) -> Result<Option<MigrationConfirmationSession>> {
        let conn = self.conn();
        current_admin(&conn, user, epoch)?;
        if session.is_empty() || session.len() > 128 || now < 0 { return Err(DENIED.into()); }
        let row: Option<(i64, Vec<u8>)> = conn.query_row(
            "SELECT verified_at,csrf FROM migration_dashboard_proofs
             WHERE user_id=?1 AND session_hash=?2 AND epoch=?3 AND verified_at<=?4
             AND verified_at>=?5 AND EXISTS(SELECT 1 FROM mfa_credentials WHERE user_id=?1)",
            params![user, token_hash(session), epoch, now, now - TTL],
            |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|_| DENIED)?;
        row.map(|(at, csrf)| Ok(MigrationConfirmationSession {
            verified_at: at as u64, csrf: csrf.try_into().map_err(|_| DENIED)?,
        })).transpose()
    }
}

/// Password-only dashboard step-up. Refused while any MFA factor exists, and
/// stored apart from [`UserDb::migration_confirmation_session`] so a TOTP
/// admin cannot satisfy the password+TOTP proof with this row.
#[derive(Debug, PartialEq, Eq)]
pub enum PasswordOnlyStepUpError {
    Unavailable,
    WrongPassword,
    FactorPresent,
}

fn charge_step_up_attempt(tx: &Connection, user: &str, now: i64) -> std::result::Result<(), PasswordOnlyStepUpError> {
    let (window, attempts): (i64, u32) = tx.query_row(
        "SELECT window,attempts FROM migration_step_up_attempts WHERE user_id=?1",
        [user], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(|_| PasswordOnlyStepUpError::Unavailable)?.unwrap_or((now, 0));
    if window > now || (now.saturating_sub(window) < 60 && attempts >= 5) {
        return Err(PasswordOnlyStepUpError::Unavailable);
    }
    let fresh = now.saturating_sub(window) >= 60;
    tx.execute(
        "INSERT INTO migration_step_up_attempts VALUES(?1,?2,?3)
         ON CONFLICT(user_id) DO UPDATE SET window=excluded.window,attempts=excluded.attempts",
        params![user, if fresh { now } else { window }, if fresh { 1 } else { attempts + 1 }],
    ).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
    Ok(())
}

/// Read a password-only proof. When a factor is enrolled, every password-only
/// row for this user is deleted in the caller's transaction.
fn read_password_only_proof(
    tx: &Connection, user: &str, session: &str, epoch: u64, csrf: &[u8; 32], now: i64,
) -> std::result::Result<MigrationConfirmationSession, PasswordOnlyStepUpError> {
    if session.is_empty() || session.len() > 128 || now < 0 {
        return Err(PasswordOnlyStepUpError::Unavailable);
    }
    current_admin(tx, user, epoch).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
    if super::any_factor(tx, user).map_err(|_| PasswordOnlyStepUpError::Unavailable)? {
        tx.execute("DELETE FROM password_only_dashboard_proofs WHERE user_id=?1", [user])
            .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        return Err(PasswordOnlyStepUpError::FactorPresent);
    }
    let row: Option<(i64, Vec<u8>)> = tx.query_row(
        "SELECT verified_at,csrf FROM password_only_dashboard_proofs
         WHERE user_id=?1 AND session_hash=?2 AND epoch=?3 AND verified_at<=?4 AND verified_at>=?5",
        params![user, token_hash(session), epoch, now, now - TTL],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
    let Some((at, stored)) = row else { return Err(PasswordOnlyStepUpError::Unavailable); };
    let stored: [u8; 32] = stored.try_into().map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
    let matches: bool = stored.ct_eq(csrf).into();
    if !matches {
        return Err(PasswordOnlyStepUpError::Unavailable);
    }
    Ok(MigrationConfirmationSession { verified_at: at as u64, csrf: stored })
}

fn commit_factor_delete(
    tx: rusqlite::Transaction<'_>,
) -> std::result::Result<(), PasswordOnlyStepUpError> {
    tx.commit().map_err(|_| PasswordOnlyStepUpError::Unavailable)
}

impl UserDb {
    /// Verify the current password and store a five-minute proof bound to this
    /// session hash, credential epoch and a new CSRF token. No row is written
    /// when any MFA factor is already enrolled.
    pub fn issue_password_only_step_up(
        &self, user: &str, session: &str, epoch: u64, password: &str, now: i64,
    ) -> std::result::Result<MigrationConfirmationSession, PasswordOnlyStepUpError> {
        if session.is_empty() || session.len() > 128 || password.is_empty() || password.len() > 4096 || now < 0 {
            return Err(PasswordOnlyStepUpError::Unavailable);
        }
        let email = {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
            let admin = current_admin(&tx, user, epoch).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
            if super::any_factor(&tx, user).map_err(|_| PasswordOnlyStepUpError::Unavailable)? {
                tx.execute("DELETE FROM password_only_dashboard_proofs WHERE user_id=?1", [user])
                    .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
                commit_factor_delete(tx)?;
                return Err(PasswordOnlyStepUpError::FactorPresent);
            }
            charge_step_up_attempt(&tx, user, now)?;
            let email = admin.email;
            tx.commit().map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
            email
        };
        let verified = match self.verify_password(&email, password) {
            Ok(verified) if verified.id == user && verified.credential_epoch == epoch => verified,
            Ok(_) => return Err(PasswordOnlyStepUpError::Unavailable),
            Err(_) => return Err(PasswordOnlyStepUpError::WrongPassword),
        };
        let _ = verified;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        current_admin(&tx, user, epoch).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        if super::any_factor(&tx, user).map_err(|_| PasswordOnlyStepUpError::Unavailable)? {
            tx.execute("DELETE FROM password_only_dashboard_proofs WHERE user_id=?1", [user])
                .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
            commit_factor_delete(tx)?;
            return Err(PasswordOnlyStepUpError::FactorPresent);
        }
        tx.execute("DELETE FROM password_only_dashboard_proofs WHERE verified_at<?1 OR verified_at>?2",
            params![now - TTL, now]).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        let count: u32 = tx.query_row(
            "SELECT COUNT(*) FROM password_only_dashboard_proofs WHERE user_id=?1",
            [user], |r| r.get(0),
        ).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        if count >= 20 {
            return Err(PasswordOnlyStepUpError::Unavailable);
        }
        let mut csrf = [0u8; 32];
        SystemRandom::new().fill(&mut csrf).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        tx.execute(
            "INSERT INTO password_only_dashboard_proofs(user_id,session_hash,epoch,verified_at,csrf)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(user_id,session_hash) DO UPDATE SET epoch=excluded.epoch,
             verified_at=excluded.verified_at,csrf=excluded.csrf",
            params![user, token_hash(session), epoch, now, csrf.as_slice()],
        ).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        tx.commit().map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        Ok(MigrationConfirmationSession { verified_at: now as u64, csrf })
    }

    /// Fresh password-only proof for this session. Does not consume it.
    /// Enrolling any factor deletes leftover password-only rows and refuses.
    pub fn password_only_confirmation_session(
        &self, user: &str, session: &str, epoch: u64, csrf: &[u8; 32], now: i64,
    ) -> std::result::Result<MigrationConfirmationSession, PasswordOnlyStepUpError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        match read_password_only_proof(&tx, user, session, epoch, csrf, now) {
            Ok(proof) => {
                tx.commit().map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
                Ok(proof)
            }
            Err(PasswordOnlyStepUpError::FactorPresent) => {
                commit_factor_delete(tx)?;
                Err(PasswordOnlyStepUpError::FactorPresent)
            }
            Err(error) => Err(error),
        }
    }

    /// Single-use: the matching proof row is deleted in the same transaction.
    pub fn consume_password_only_step_up(
        &self, user: &str, session: &str, epoch: u64, csrf: &[u8; 32], now: i64,
    ) -> std::result::Result<MigrationConfirmationSession, PasswordOnlyStepUpError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        let proof = match read_password_only_proof(&tx, user, session, epoch, csrf, now) {
            Ok(proof) => proof,
            Err(PasswordOnlyStepUpError::FactorPresent) => {
                commit_factor_delete(tx)?;
                return Err(PasswordOnlyStepUpError::FactorPresent);
            }
            Err(error) => return Err(error),
        };
        let deleted = tx.execute(
            "DELETE FROM password_only_dashboard_proofs
             WHERE user_id=?1 AND session_hash=?2 AND epoch=?3 AND verified_at=?4",
            params![user, token_hash(session), epoch, proof.verified_at as i64],
        ).map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        if deleted != 1 {
            return Err(PasswordOnlyStepUpError::Unavailable);
        }
        tx.commit().map_err(|_| PasswordOnlyStepUpError::Unavailable)?;
        Ok(proof)
    }

    pub fn discard_password_only_proofs(&self, user: &str) -> Result<()> {
        self.conn().execute("DELETE FROM password_only_dashboard_proofs WHERE user_id=?1", [user])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
