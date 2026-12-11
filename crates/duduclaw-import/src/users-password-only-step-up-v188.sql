-- Password-only dashboard step-up proofs (RM-211 P9) are recognized only; rows are never imported.
CREATE TABLE IF NOT EXISTS password_only_dashboard_proofs (
        user_id TEXT NOT NULL, session_hash TEXT NOT NULL, epoch INTEGER NOT NULL,
        verified_at INTEGER NOT NULL, csrf BLOB NOT NULL,
        PRIMARY KEY(user_id, session_hash));
DROP TRIGGER IF EXISTS mfa_password_epoch;
CREATE TRIGGER mfa_password_epoch AFTER UPDATE OF password_hash ON users
        WHEN OLD.password_hash != NEW.password_hash
        BEGIN
            UPDATE users SET credential_epoch=CASE WHEN credential_epoch>0 THEN credential_epoch+1 ELSE 0 END WHERE id=NEW.id;
            DELETE FROM mfa_pending WHERE user_id=NEW.id;
            DELETE FROM mfa_challenges WHERE user_id=NEW.id;
            DELETE FROM password_only_dashboard_proofs WHERE user_id=NEW.id;
            UPDATE auth_meta SET value=value+1 WHERE key='acl_generation';
        END;
