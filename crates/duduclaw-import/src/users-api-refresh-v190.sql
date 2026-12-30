-- Recognition only: these session records never enter migration proposals.
DROP TRIGGER IF EXISTS mfa_password_epoch;
        CREATE TRIGGER mfa_password_epoch AFTER UPDATE OF password_hash ON users
        WHEN OLD.password_hash != NEW.password_hash
        BEGIN
            UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=NEW.id;
            DELETE FROM mfa_pending WHERE user_id=NEW.id;
            DELETE FROM mfa_challenges WHERE user_id=NEW.id;
            DELETE FROM password_only_dashboard_proofs WHERE user_id=NEW.id;
            INSERT INTO auth_meta(key,value) VALUES('acl_generation',2)
                ON CONFLICT(key) DO UPDATE SET value=value+1;
        END;

DROP TRIGGER IF EXISTS member_keys_password_epoch;

         CREATE TABLE IF NOT EXISTS api_refresh_families (
             id                  TEXT PRIMARY KEY,
             user_id             TEXT NOT NULL,
             credential_epoch    INTEGER NOT NULL,
             generation          INTEGER NOT NULL DEFAULT 0,
             state               TEXT NOT NULL DEFAULT 'active'
                                 CHECK (state IN ('active', 'exchanged', 'revoked')),
             current_token_hash  TEXT NOT NULL UNIQUE,
             prev_token_hash     TEXT,
             prev_generation     INTEGER,
             grace_until         INTEGER NOT NULL DEFAULT 0,
             rotated_by_fp       TEXT,
             grace_hits          INTEGER NOT NULL DEFAULT 0,
             grace_access_exp    INTEGER,
             access_valid_until  INTEGER,
             label               TEXT NOT NULL DEFAULT '',
             ip                  TEXT,
             created_at          INTEGER NOT NULL,
             last_used_at        INTEGER NOT NULL,
             idle_expires_at     INTEGER NOT NULL,
             absolute_expires_at INTEGER NOT NULL,
             revoked_at          INTEGER,
             revoked_reason      TEXT
         );

         CREATE INDEX IF NOT EXISTS idx_api_refresh_user_state
             ON api_refresh_families(user_id, state, idle_expires_at);
         CREATE INDEX IF NOT EXISTS idx_api_refresh_cleanup
             ON api_refresh_families(absolute_expires_at);

         CREATE TABLE IF NOT EXISTS api_refresh_legacy_upgrades (
             legacy_jti          TEXT PRIMARY KEY,
             user_id             TEXT NOT NULL,
             family_id           TEXT NOT NULL,
             upgraded_at         INTEGER NOT NULL,
             legacy_exp          INTEGER NOT NULL
         );

         CREATE TABLE IF NOT EXISTS api_refresh_role_fences (
             user_id             TEXT PRIMARY KEY,
             role_changed_at     INTEGER NOT NULL
         );

         CREATE TRIGGER IF NOT EXISTS api_refresh_role_fence
         AFTER UPDATE OF role ON users
         WHEN OLD.role != NEW.role
         BEGIN
             INSERT INTO api_refresh_role_fences(user_id, role_changed_at)
                 VALUES(NEW.id, CAST(strftime('%s','now') AS INTEGER))
                 ON CONFLICT(user_id) DO UPDATE SET role_changed_at = excluded.role_changed_at;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_user_change
         AFTER UPDATE OF password_hash, credential_epoch, status, role ON users
         WHEN OLD.password_hash != NEW.password_hash
           OR OLD.credential_epoch != NEW.credential_epoch
           OR OLD.status != NEW.status
           OR OLD.role != NEW.role
         BEGIN
             UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, CAST(strftime('%s','now') AS INTEGER)),
                    revoked_reason = COALESCE(revoked_reason, 'user_changed')
              WHERE user_id = NEW.id AND state != 'revoked';
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_user_delete
         BEFORE DELETE ON users
         BEGIN
             UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, CAST(strftime('%s','now') AS INTEGER)),
                    revoked_reason = COALESCE(revoked_reason, 'user_deleted')
              WHERE user_id = OLD.id AND state != 'revoked';
             DELETE FROM api_refresh_role_fences WHERE user_id = OLD.id;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_acl_invalidation
         AFTER UPDATE OF state, credential_epoch, user_id ON api_refresh_families
         WHEN (OLD.state != NEW.state AND NEW.state = 'revoked')
           OR OLD.credential_epoch != NEW.credential_epoch
           OR OLD.user_id != NEW.user_id
         BEGIN
             INSERT INTO auth_meta(key, value) VALUES('acl_generation', 2)
                 ON CONFLICT(key) DO UPDATE SET value = value + 1;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_acl_delete
         AFTER DELETE ON api_refresh_families
         BEGIN
             INSERT INTO auth_meta(key, value) VALUES('acl_generation', 2)
                 ON CONFLICT(key) DO UPDATE SET value = value + 1;
         END;

         CREATE TRIGGER IF NOT EXISTS api_refresh_remembered_revocation
         AFTER UPDATE OF revoked ON remembered_families
         WHEN OLD.revoked = 0 AND NEW.revoked != 0
         BEGIN
             UPDATE api_refresh_families
                SET state = 'revoked',
                    revoked_at = COALESCE(revoked_at, unixepoch()),
                    revoked_reason = COALESCE(revoked_reason, 'remembered_revoked')
              WHERE id = NEW.id AND user_id = NEW.user_id AND state = 'exchanged';
         END;

         UPDATE api_refresh_families
            SET state = 'revoked',
                revoked_at = COALESCE(revoked_at, unixepoch()),
                revoked_reason = COALESCE(revoked_reason, 'remembered_revoked')
          WHERE state = 'exchanged'
            AND EXISTS (
                SELECT 1 FROM remembered_families r
                 WHERE r.id = api_refresh_families.id
                   AND r.user_id = api_refresh_families.user_id AND r.revoked != 0
            );

         INSERT OR IGNORE INTO auth_meta(key, value) VALUES('api_refresh_schema_version', 1);
         INSERT OR IGNORE INTO auth_meta(key, value)
             VALUES('api_refresh_cutover_at', CAST(strftime('%s','now') AS INTEGER));
