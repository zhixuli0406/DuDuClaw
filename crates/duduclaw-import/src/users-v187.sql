-- v1.87 UserDb schema, pinned from reviewed initializer DDL (no source data).
-- MFA restore email codes are secrets: recognize their schema, never carry their rows.
-- All new authority tables are recognition-only: self-create grants, ownership,
-- attempts and chat-link policy/handshakes are never read, copied or archived.
-- Only the existing user/binding proposals are emitted; fresh confirmation is required.
CREATE TABLE account_email_history (
            email TEXT NOT NULL,
            user_id TEXT NOT NULL,
            first_seen TEXT NOT NULL,
            PRIMARY KEY (email, user_id));

CREATE TABLE admin_eligibility_log (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id TEXT NOT NULL,
            eligible INTEGER NOT NULL CHECK (eligible IN (0, 1)),
            reason TEXT NOT NULL,
            actor_user_id TEXT,
            notice_address TEXT,
            at INTEGER NOT NULL);

CREATE TABLE auth_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id TEXT,
                action TEXT NOT NULL,
                target TEXT,
                detail TEXT,
                ip TEXT,
                timestamp TEXT NOT NULL
            );

CREATE TABLE auth_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);

CREATE TABLE avatar_seat_grants(agent_name TEXT PRIMARY KEY NOT NULL,
        owner_user_id TEXT NOT NULL, nonce TEXT NOT NULL);

CREATE TABLE channel_identities (
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                channel TEXT NOT NULL,
                channel_user_id TEXT NOT NULL,
                verified INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL, verified_at INTEGER, proof_method TEXT, proof_user_id TEXT, proven_at INTEGER, proof_account TEXT, proof_dm TEXT,
                PRIMARY KEY (channel, channel_user_id)
            );

CREATE TABLE chat_link_attempts (
        sender_key BLOB NOT NULL, window_start INTEGER NOT NULL,
        failures INTEGER NOT NULL CHECK(failures > 0), blocked_until INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(sender_key,window_start));

CREATE TABLE chat_link_handshakes (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        channel TEXT NOT NULL,
        code_digest BLOB NOT NULL,
        session_hash TEXT NOT NULL,
        status TEXT NOT NULL CHECK(status IN ('waiting','matched','confirmed','rejected','expired')),
        expires_at INTEGER NOT NULL,
        matched_principal TEXT, matched_account TEXT, matched_dm TEXT, matched_display TEXT,
        created_at INTEGER NOT NULL);

CREATE TABLE chat_link_policy (
        id INTEGER PRIMARY KEY CHECK(id=1),
        enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
        revision INTEGER NOT NULL CHECK(revision >= 0),
        enabled_by TEXT, enabled_at INTEGER,
        CHECK(enabled=0 OR (enabled_by IS NOT NULL AND enabled_at > 0)));

CREATE TABLE credential_changes (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id TEXT NOT NULL,
            field TEXT NOT NULL CHECK (field IN ('password', 'email', 'totp', 'passkey', 'email_factor')),
            actor_user_id TEXT,
            owner_authenticated INTEGER NOT NULL DEFAULT 0 CHECK (owner_authenticated IN (0, 1)),
            at INTEGER NOT NULL,
            CHECK (owner_authenticated = 0 OR actor_user_id = user_id));

CREATE TABLE department_manager_grants (
            user_id TEXT NOT NULL, department TEXT NOT NULL,
            grp TEXT NOT NULL CHECK (grp IN ('schedules','automation','skills','skills_install','cost','egress_review')),
            granted_by TEXT NOT NULL, granted_at TEXT NOT NULL,
            PRIMARY KEY (user_id, department, grp));

CREATE TABLE google_delegate_attestations (
            agent_id TEXT PRIMARY KEY,
            subject TEXT NOT NULL,
            user_id TEXT NOT NULL,
            email_at_attestation TEXT NOT NULL,
            credential_seq INTEGER NOT NULL,
            attested_by TEXT NOT NULL,
            attested_at TEXT NOT NULL,
            employee_id TEXT,
            employee_incarnation INTEGER, employee_nonce TEXT);

CREATE TABLE google_employee_incarnations (
        agent_id TEXT PRIMARY KEY NOT NULL, nonce TEXT NOT NULL);

CREATE TABLE google_identity_consents (
           user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
           agent_name TEXT NOT NULL,
           state TEXT NOT NULL CHECK (state IN ('allowed', 'declined')),
           decided_at TEXT NOT NULL,
           decided_by TEXT NOT NULL,
           CHECK (decided_by = user_id),
           PRIMARY KEY (user_id, agent_name)
         );

CREATE TABLE google_signin_attestations (
        user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        email_at_attestation TEXT NOT NULL, credential_seq INTEGER NOT NULL,
        attested_by TEXT NOT NULL, attested_at INTEGER NOT NULL, expires_at INTEGER NOT NULL
    );

CREATE TABLE google_signin_links (
        user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        google_sub TEXT NOT NULL UNIQUE CHECK(google_sub GLOB '[0-9]*' AND google_sub NOT GLOB '*[^0-9]*' AND length(google_sub) BETWEEN 1 AND 255 AND instr(google_sub,char(0))=0),
        hd TEXT NOT NULL, email_at_link TEXT NOT NULL,
        linked_via TEXT NOT NULL CHECK(linked_via IN ('jit_direct','jit_approved','self_link','admin_attest')),
        linked_by TEXT NOT NULL, linked_at INTEGER NOT NULL, last_signin_at INTEGER
    );

CREATE TABLE google_signin_requests (
        id TEXT PRIMARY KEY,
        google_sub TEXT NOT NULL UNIQUE CHECK(google_sub GLOB '[0-9]*' AND google_sub NOT GLOB '*[^0-9]*' AND length(google_sub) BETWEEN 1 AND 255 AND instr(google_sub,char(0))=0),
        email TEXT NOT NULL, hd TEXT NOT NULL, display_name TEXT NOT NULL,
        status TEXT NOT NULL CHECK(status IN ('pending','approved','rejected','expired')),
        requested_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, decided_by TEXT, decided_at INTEGER,
        user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
        mfa_preauthorized INTEGER NOT NULL DEFAULT 0 CHECK(mfa_preauthorized IN (0,1))
    );

CREATE TABLE invitation_content (
        locale TEXT PRIMARY KEY, content TEXT NOT NULL
    );

CREATE TABLE isolation_personal_agent_removals (
            agent_name TEXT PRIMARY KEY NOT NULL,
            owner_user_id TEXT NOT NULL
         );

CREATE TABLE isolation_personal_agents (
            agent_name TEXT PRIMARY KEY NOT NULL CHECK (length(agent_name) > 0),
            owner_user_id TEXT NOT NULL CHECK (length(owner_user_id) > 0),
            created_at TEXT NOT NULL
         );

CREATE TABLE main_agent_users (
            user_id TEXT PRIMARY KEY, granted_by TEXT NOT NULL, granted_at TEXT NOT NULL);

CREATE TABLE member_api_keys (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            token_hash TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            credential_epoch INTEGER NOT NULL,
            last_used_at TEXT,
            revoked_at TEXT,
            include_conversations INTEGER NOT NULL DEFAULT 0,
            mcp_scopes TEXT NOT NULL DEFAULT '',
            conversations_migrated INTEGER NOT NULL DEFAULT 0
         );

CREATE TABLE member_key_audit_agg (
            token_id TEXT NOT NULL,
            result TEXT NOT NULL,
            window_start INTEGER NOT NULL,
            user_id TEXT NOT NULL,
            audit_id INTEGER,
            count INTEGER NOT NULL,
            employees INTEGER NOT NULL,
            first_seen TEXT NOT NULL,
            last_seen TEXT NOT NULL,
            last_ip TEXT,
            PRIMARY KEY (token_id, result, window_start)
         );

CREATE TABLE member_key_create_proofs (
            token_hash TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            session TEXT NOT NULL,
            credential_epoch INTEGER NOT NULL,
            password_hash TEXT NOT NULL,
            method TEXT NOT NULL,
            issued_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
         );

CREATE TABLE member_odoo_credentials (
        user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        login TEXT NOT NULL, odoo_uid INTEGER NOT NULL, odoo_name TEXT NOT NULL,
        secret_ct BLOB NOT NULL, server_fp TEXT NOT NULL,
        credential_epoch INTEGER NOT NULL DEFAULT -1,
        rev INTEGER NOT NULL, state TEXT NOT NULL CHECK (state IN ('ok','invalid','needs_reverify')),
        verified_at TEXT NOT NULL, last_used_at TEXT, updated_at TEXT NOT NULL);

CREATE TABLE member_self_create_attempts (
        user_id TEXT NOT NULL, attempted_at INTEGER NOT NULL);

CREATE TABLE member_self_created_agents (
        agent_name TEXT PRIMARY KEY, owner_user_id TEXT NOT NULL,
        template_key TEXT NOT NULL, template_revision INTEGER NOT NULL,
        created_at TEXT NOT NULL, deleted_at TEXT);

CREATE TABLE member_template_openings (
        template_key TEXT PRIMARY KEY,
        revision INTEGER NOT NULL CHECK (revision > 0),
        kept_permissions TEXT NOT NULL DEFAULT '[]',
        opened_by TEXT NOT NULL, opened_at TEXT NOT NULL);

CREATE TABLE mfa_bootstrap_state (
            id INTEGER PRIMARY KEY CHECK(id=1),
            completed_at INTEGER NOT NULL,
            reason TEXT NOT NULL);

CREATE TABLE mfa_bootstrap_tokens (
            id INTEGER PRIMARY KEY CHECK(id=1),
            user_id TEXT NOT NULL,
            token_hash TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0);

CREATE TABLE mfa_challenges (
        token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL, first_factor TEXT NOT NULL,
        purpose TEXT NOT NULL CHECK(purpose IN ('login','enroll')), expires_at INTEGER NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0, consumed INTEGER NOT NULL DEFAULT 0);

CREATE TABLE mfa_credentials (
        user_id TEXT PRIMARY KEY, secret_enc TEXT NOT NULL, last_step INTEGER NOT NULL,
        failed_attempts INTEGER NOT NULL DEFAULT 0, failure_window INTEGER NOT NULL DEFAULT 0);

CREATE TABLE mfa_email_codes (
        token_hash TEXT PRIMARY KEY,user_id TEXT NOT NULL,email TEXT NOT NULL,
        code_hash TEXT NOT NULL,expires_at INTEGER NOT NULL);

CREATE TABLE mfa_email_credentials (
        user_id TEXT PRIMARY KEY,email TEXT NOT NULL,verified_at INTEGER NOT NULL);

CREATE TABLE mfa_email_sends (user_id TEXT NOT NULL,sent_at INTEGER NOT NULL);

CREATE TABLE mfa_enrollment_codes (
        user_id TEXT PRIMARY KEY, code_hash TEXT NOT NULL, expires_at INTEGER NOT NULL, challenge TEXT);

CREATE TABLE mfa_enrollment_proofs (
        token_hash TEXT PRIMARY KEY, session TEXT, code_hash TEXT, kind TEXT NOT NULL,
        verified INTEGER NOT NULL DEFAULT 0, credential_epoch INTEGER);

CREATE TABLE mfa_factor_failures (user_id TEXT PRIMARY KEY,attempts INTEGER NOT NULL,window INTEGER NOT NULL);

CREATE TABLE mfa_factor_preferences (user_id TEXT PRIMARY KEY,last_used TEXT NOT NULL);

CREATE TABLE mfa_passkey_ceremonies (
        token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL, purpose TEXT NOT NULL,
        state TEXT NOT NULL, origin TEXT NOT NULL, binding TEXT NOT NULL,
        session TEXT, epoch INTEGER NOT NULL, expires_at INTEGER NOT NULL, name TEXT NOT NULL);

CREATE TABLE mfa_passkeys (
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL, name TEXT NOT NULL,
        credential TEXT NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE mfa_pending (
        user_id TEXT PRIMARY KEY, binding TEXT NOT NULL, secret_enc TEXT NOT NULL,
        expires_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0);

CREATE TABLE mfa_policy_state (
        id INTEGER PRIMARY KEY CHECK(id=1), enforced INTEGER NOT NULL, enforced_at INTEGER);

CREATE TABLE mfa_recovery_codes (
        user_id TEXT NOT NULL, code_hash TEXT NOT NULL, PRIMARY KEY(user_id, code_hash));

CREATE TABLE mfa_restore_email_codes (
        token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL, purpose TEXT NOT NULL, email TEXT NOT NULL,
        code_hash TEXT NOT NULL, epoch INTEGER NOT NULL, expires_at INTEGER NOT NULL);

CREATE TABLE mfa_reset_audit_outbox (
            attempt_id TEXT PRIMARY KEY,
            actor_user_id TEXT NOT NULL,
            target_user_id TEXT,
            proof TEXT NOT NULL,
            outcome TEXT NOT NULL,
            reason TEXT NOT NULL,
            target_admin INTEGER CHECK(target_admin IS NULL OR target_admin IN (0,1)),
            held INTEGER NOT NULL DEFAULT 0 CHECK(held IN (0,1)),
            created_at INTEGER NOT NULL,
            delivery_from INTEGER CHECK(delivery_from IS NULL OR delivery_from>=0));

CREATE TABLE migration_dashboard_proofs (
        user_id TEXT NOT NULL, session_hash TEXT NOT NULL, epoch INTEGER NOT NULL,
        verified_at INTEGER NOT NULL, csrf BLOB NOT NULL,
        PRIMARY KEY(user_id,session_hash));

CREATE TABLE migration_step_up_attempts (
        user_id TEXT PRIMARY KEY, window INTEGER NOT NULL, attempts INTEGER NOT NULL);

CREATE TABLE otp_challenges (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                code_hash TEXT NOT NULL,
                channel TEXT NOT NULL,
                channel_user_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                consumed INTEGER NOT NULL DEFAULT 0
            );

CREATE TABLE remembered_families (
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL, epoch INTEGER NOT NULL, login_session TEXT NOT NULL UNIQUE,
        label TEXT NOT NULL, created_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL, ip TEXT, revoked INTEGER NOT NULL DEFAULT 0,
        generation INTEGER NOT NULL DEFAULT 0);

CREATE TABLE remembered_policy_state (
        id INTEGER PRIMARY KEY CHECK(id=1), days INTEGER NOT NULL CHECK(days BETWEEN 1 AND 365));

CREATE TABLE remembered_tokens (
        hash TEXT PRIMARY KEY, family TEXT NOT NULL REFERENCES remembered_families(id) ON DELETE CASCADE,
        used INTEGER NOT NULL DEFAULT 0);

CREATE TABLE setup_claim_rate (
            id INTEGER PRIMARY KEY CHECK(id = 1), window_start INTEGER NOT NULL,
            attempts INTEGER NOT NULL
        );

CREATE TABLE setup_tokens (
                id TEXT PRIMARY KEY,
                token_hash TEXT NOT NULL,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                consumed INTEGER NOT NULL DEFAULT 0
            , recovery INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0);

CREATE TABLE skill_trust_pin_proofs (
        token_hash TEXT PRIMARY KEY,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        credential_epoch INTEGER NOT NULL,
        password_hash TEXT NOT NULL,
        purpose TEXT NOT NULL,
        mfa_active INTEGER NOT NULL,
        issued_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL
    );

CREATE TABLE status_token_audit_agg (
            token_id TEXT NOT NULL,
            result TEXT NOT NULL,
            window_start INTEGER NOT NULL,
            user_id TEXT NOT NULL,
            audit_id INTEGER,
            count INTEGER NOT NULL,
            employees INTEGER NOT NULL,
            first_seen TEXT NOT NULL,
            last_seen TEXT NOT NULL,
            last_ip TEXT,
            PRIMARY KEY (token_id, result, window_start)
         );

CREATE TABLE status_tokens (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            token_hash TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            last_used_at TEXT,
            revoked_at TEXT
         );

CREATE TABLE user_agent_bindings (
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                agent_name TEXT NOT NULL,
                access_level TEXT NOT NULL DEFAULT 'owner',
                bound_at TEXT NOT NULL, is_primary INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
                PRIMARY KEY (user_id, agent_name)
            );

CREATE TABLE user_invites (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id),
            token_sha256 TEXT UNIQUE NOT NULL,
            created_by TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            used_at INTEGER,
            revoked_at INTEGER
         );

CREATE TABLE user_onboarding (
        user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        dismissed INTEGER NOT NULL DEFAULT 0,
        channel TEXT NOT NULL DEFAULT 'pending',
        google TEXT NOT NULL DEFAULT 'pending',
        example TEXT NOT NULL DEFAULT 'pending',
        capabilities TEXT NOT NULL DEFAULT 'pending'
    , source TEXT, avatar TEXT, google_chat TEXT, odoo TEXT, mfa TEXT, avatar_agent_name TEXT, avatar_attempts INTEGER NOT NULL DEFAULT 0, avatar_next_at INTEGER, avatar_error TEXT);

CREATE TABLE users (
                id TEXT PRIMARY KEY,
                email TEXT UNIQUE NOT NULL,
                display_name TEXT NOT NULL,
                password_hash TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'employee',
                status TEXT NOT NULL DEFAULT 'active',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_login TEXT,
                must_change_password INTEGER NOT NULL DEFAULT 0,
                bootstrap_owner INTEGER NOT NULL DEFAULT 0
            , credential_epoch INTEGER NOT NULL DEFAULT 0, department TEXT, manager_user_id TEXT, primary_agent_id TEXT, avatar_agent_id TEXT);

CREATE TABLE verified_googlechat_dms (
                account_id TEXT NOT NULL, space_id TEXT NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                principal_id TEXT NOT NULL, verified_at TEXT NOT NULL,
                PRIMARY KEY(account_id, space_id)
            );

CREATE INDEX chat_link_user_created ON chat_link_handshakes(user_id,created_at);

CREATE INDEX chat_link_waiting ON chat_link_handshakes(channel,status,expires_at);

CREATE INDEX idx_admin_eligibility_log_at ON admin_eligibility_log(at);

CREATE INDEX idx_admin_eligibility_log_user ON admin_eligibility_log(user_id, seq);

CREATE INDEX idx_audit_timestamp ON auth_audit_log(timestamp);

CREATE INDEX idx_audit_user ON auth_audit_log(user_id);

CREATE INDEX idx_bindings_agent ON user_agent_bindings(agent_name);

CREATE UNIQUE INDEX idx_bindings_primary ON user_agent_bindings(agent_name) WHERE is_primary = 1;

CREATE INDEX idx_chid_user ON channel_identities(user_id);

CREATE INDEX idx_credential_changes_user ON credential_changes(user_id, at);

CREATE INDEX idx_member_api_keys_user ON member_api_keys(user_id);

CREATE INDEX idx_member_key_audit_agg_window
             ON member_key_audit_agg(window_start);

CREATE INDEX idx_mfa_challenges_user ON mfa_challenges(user_id);

CREATE INDEX idx_mfa_email_sends ON mfa_email_sends(user_id,sent_at);

CREATE INDEX idx_mfa_passkey_ceremonies_user ON mfa_passkey_ceremonies(user_id);

CREATE INDEX idx_mfa_passkeys_user ON mfa_passkeys(user_id);
CREATE INDEX idx_mfa_restore_email_codes_user ON mfa_restore_email_codes(user_id, purpose);

CREATE INDEX idx_otp_created ON otp_challenges(created_at);

CREATE INDEX idx_otp_user ON otp_challenges(user_id);

CREATE INDEX idx_self_create_attempts ON member_self_create_attempts(user_id, attempted_at);

CREATE INDEX idx_self_created_owner ON member_self_created_agents(owner_user_id);

CREATE INDEX idx_status_audit_agg_window
             ON status_token_audit_agg(window_start);

CREATE INDEX idx_status_tokens_user ON status_tokens(user_id);

CREATE INDEX idx_user_invites_user ON user_invites(user_id);

CREATE UNIQUE INDEX idx_users_avatar
        ON users(avatar_agent_id) WHERE avatar_agent_id IS NOT NULL;

CREATE INDEX idx_users_manager ON users(manager_user_id);

CREATE INDEX remembered_token_family ON remembered_tokens(family);

CREATE INDEX remembered_user ON remembered_families(user_id);

CREATE TRIGGER account_email_history_no_delete BEFORE DELETE ON account_email_history
         BEGIN SELECT RAISE(ABORT, 'account email history is append-only'); END;

CREATE TRIGGER account_email_history_no_update BEFORE UPDATE ON account_email_history
         BEGIN SELECT RAISE(ABORT, 'account email history is append-only'); END;

CREATE TRIGGER account_email_history_user_email AFTER UPDATE OF email ON users
         WHEN OLD.email IS NOT NEW.email BEGIN INSERT INTO account_email_history(email,user_id,first_seen) SELECT OLD.email,OLD.id,strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE OLD.email IS NOT NULL AND NOT EXISTS(SELECT 1 FROM account_email_history WHERE email=OLD.email AND user_id=OLD.id); INSERT INTO account_email_history(email,user_id,first_seen) SELECT NEW.email,NEW.id,strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE NEW.email IS NOT NULL AND NOT EXISTS(SELECT 1 FROM account_email_history WHERE email=NEW.email AND user_id=NEW.id); END;

CREATE TRIGGER account_email_history_user_insert AFTER INSERT ON users
         BEGIN INSERT INTO account_email_history(email,user_id,first_seen) SELECT NEW.email,NEW.id,strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE NEW.email IS NOT NULL AND NOT EXISTS(SELECT 1 FROM account_email_history WHERE email=NEW.email AND user_id=NEW.id); END;

CREATE TRIGGER admin_eligibility_factor_lockout_insert AFTER INSERT ON mfa_factor_failures
         WHEN NEW.attempts>=5 AND EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'lockout',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_factor_lockout_update AFTER UPDATE OF attempts ON mfa_factor_failures
         WHEN NEW.attempts>=5 AND OLD.attempts<5 AND EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'lockout',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_log_actor_once BEFORE UPDATE ON admin_eligibility_log
         WHEN OLD.actor_user_id IS NOT NULL OR NEW.actor_user_id IS NULL OR NEW.seq IS NOT OLD.seq
            OR NEW.user_id IS NOT OLD.user_id OR NEW.eligible IS NOT OLD.eligible OR NEW.reason IS NOT OLD.reason
            OR NEW.notice_address IS NOT OLD.notice_address OR NEW.at IS NOT OLD.at
         BEGIN SELECT RAISE(ABORT, 'admin eligibility log is append-only'); END;

CREATE TRIGGER admin_eligibility_log_no_delete BEFORE DELETE ON admin_eligibility_log
         BEGIN SELECT RAISE(ABORT, 'admin eligibility log is append-only'); END;

CREATE TRIGGER admin_eligibility_mfa_credentials_delete AFTER DELETE ON mfa_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=OLD.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(OLD.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=OLD.user_id),0),'mfa_removed',NULL,(SELECT email FROM users WHERE id=OLD.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_mfa_credentials_insert AFTER INSERT ON mfa_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'mfa_enrolled',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_mfa_email_credentials_delete AFTER DELETE ON mfa_email_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=OLD.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(OLD.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=OLD.user_id),0),'email_factor_removed',NULL,(SELECT email FROM users WHERE id=OLD.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_mfa_email_credentials_insert AFTER INSERT ON mfa_email_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'email_factor_added',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_mfa_email_credentials_update
         AFTER UPDATE ON mfa_email_credentials WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'email_factor_changed',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_mfa_passkeys_delete AFTER DELETE ON mfa_passkeys
             WHEN EXISTS(SELECT 1 FROM users WHERE id=OLD.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(OLD.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=OLD.user_id),0),'passkey_removed',NULL,(SELECT email FROM users WHERE id=OLD.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_mfa_passkeys_insert AFTER INSERT ON mfa_passkeys
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin') BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'passkey_added',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_totp_lockout AFTER UPDATE OF failed_attempts ON mfa_credentials
         WHEN NEW.failed_attempts>=5 AND OLD.failed_attempts<5 AND EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
         BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.user_id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.user_id),0),'lockout',NULL,(SELECT email FROM users WHERE id=NEW.user_id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_user_delete AFTER DELETE ON users
         WHEN OLD.role='admin' BEGIN
            INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at)
            VALUES(OLD.id,0,'deleted',NULL,OLD.email,CAST(strftime('%s','now') AS INTEGER));
         END;

CREATE TRIGGER admin_eligibility_user_insert AFTER INSERT ON users
         WHEN NEW.role='admin' BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.id),0),'admin_created',NULL,(SELECT email FROM users WHERE id=NEW.id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER admin_eligibility_user_update
         AFTER UPDATE OF role, status, must_change_password, email ON users
         WHEN (OLD.role='admin' OR NEW.role='admin') AND (OLD.role IS NOT NEW.role OR OLD.status IS NOT NEW.status
            OR OLD.must_change_password IS NOT NEW.must_change_password OR OLD.email IS NOT NEW.email)
         BEGIN INSERT INTO admin_eligibility_log(user_id,eligible,reason,actor_user_id,notice_address,at) VALUES(NEW.id,COALESCE((SELECT (ae_u.role='admin' AND ae_u.status='active' AND ae_u.must_change_password=0 AND (EXISTS(SELECT 1 FROM mfa_credentials ae_m WHERE ae_m.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_passkeys ae_p WHERE ae_p.user_id=ae_u.id) OR EXISTS(SELECT 1 FROM mfa_email_credentials ae_e WHERE ae_e.user_id=ae_u.id AND ae_e.email=ae_u.email))) FROM users ae_u WHERE ae_u.id=NEW.id),0),CASE WHEN OLD.role IS NOT NEW.role THEN 'role' WHEN OLD.status IS NOT NEW.status THEN 'status' WHEN OLD.must_change_password IS NOT NEW.must_change_password THEN 'forced_password' ELSE 'email' END,NULL,(SELECT email FROM users WHERE id=NEW.id),CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_email AFTER UPDATE OF email ON users
         WHEN OLD.email IS NOT NEW.email BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(NEW.id,'email',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_credentials_delete AFTER DELETE ON mfa_credentials BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(OLD.user_id,'totp',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_credentials_insert AFTER INSERT ON mfa_credentials BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(NEW.user_id,'totp',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_email_credentials_delete AFTER DELETE ON mfa_email_credentials BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(OLD.user_id,'email_factor',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_email_credentials_insert AFTER INSERT ON mfa_email_credentials BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(NEW.user_id,'email_factor',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_email_credentials_update
         AFTER UPDATE OF email ON mfa_email_credentials WHEN OLD.email IS NOT NEW.email BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(NEW.user_id,'email_factor',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_passkeys_delete AFTER DELETE ON mfa_passkeys BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(OLD.user_id,'passkey',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_mfa_passkeys_insert AFTER INSERT ON mfa_passkeys BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(NEW.user_id,'passkey',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_no_delete BEFORE DELETE ON credential_changes
         BEGIN SELECT RAISE(ABORT, 'credential change log is append-only'); END;

CREATE TRIGGER credential_changes_password AFTER UPDATE OF password_hash ON users
         WHEN OLD.password_hash IS NOT NEW.password_hash BEGIN INSERT INTO credential_changes(user_id,field,actor_user_id,owner_authenticated,at) VALUES(NEW.id,'password',NULL,0,CAST(strftime('%s','now') AS INTEGER)); END;

CREATE TRIGGER credential_changes_stamp_once BEFORE UPDATE ON credential_changes
         WHEN OLD.actor_user_id IS NOT NULL OR NEW.actor_user_id IS NULL OR NEW.seq IS NOT OLD.seq
            OR NEW.user_id IS NOT OLD.user_id OR NEW.field IS NOT OLD.field OR NEW.at IS NOT OLD.at
         BEGIN SELECT RAISE(ABORT, 'credential change log is append-only'); END;

CREATE TRIGGER department_grants_user_delete
         AFTER DELETE ON users
         BEGIN
            INSERT INTO auth_audit_log(user_id, action, target, detail, ip, timestamp)
            SELECT 'system', 'dept_grant_revoked', OLD.id,
                json_object('reason', 'user_deleted', 'actor_unknown', json('true')),
                NULL, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
            WHERE EXISTS(SELECT 1 FROM department_manager_grants WHERE user_id=OLD.id)
               OR EXISTS(SELECT 1 FROM main_agent_users WHERE user_id=OLD.id);
            DELETE FROM department_manager_grants WHERE user_id=OLD.id;
            DELETE FROM main_agent_users WHERE user_id=OLD.id;
         END;

CREATE TRIGGER department_grants_user_update
         AFTER UPDATE OF role, status ON users
         WHEN NEW.role != 'manager' OR NEW.status != 'active'
         BEGIN
            INSERT INTO auth_audit_log(user_id, action, target, detail, ip, timestamp)
            SELECT 'system', 'dept_grant_revoked', OLD.id,
                json_object('reason', 'role_or_status_changed', 'actor_unknown', json('true'),
                    'old_role', OLD.role, 'new_role', NEW.role,
                    'old_status', OLD.status, 'new_status', NEW.status),
                NULL, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
            WHERE EXISTS(SELECT 1 FROM department_manager_grants WHERE user_id=OLD.id)
               OR (NEW.status != 'active' AND EXISTS(SELECT 1 FROM main_agent_users WHERE user_id=OLD.id));
            DELETE FROM department_manager_grants WHERE user_id=OLD.id;
            DELETE FROM main_agent_users WHERE user_id=OLD.id AND NEW.status != 'active';
         END;

CREATE TRIGGER google_attestation_owner_delete AFTER DELETE ON user_agent_bindings
         WHEN OLD.access_level = 'owner' BEGIN
           DELETE FROM google_delegate_attestations WHERE agent_id = OLD.agent_name;
         END;

CREATE TRIGGER google_attestation_owner_insert AFTER INSERT ON user_agent_bindings
         WHEN NEW.access_level = 'owner' BEGIN
           DELETE FROM google_delegate_attestations WHERE agent_id = NEW.agent_name;
         END;

CREATE TRIGGER google_attestation_owner_update AFTER UPDATE OF access_level, is_primary, user_id, agent_name ON user_agent_bindings
         WHEN OLD.access_level = 'owner' OR NEW.access_level = 'owner' BEGIN
           DELETE FROM google_delegate_attestations WHERE agent_id IN (OLD.agent_name, NEW.agent_name);
         END;

CREATE TRIGGER google_primary_owner_insert BEFORE INSERT ON user_agent_bindings
           WHEN NEW.is_primary = 1 AND NEW.access_level != 'owner' BEGIN SELECT RAISE(ABORT, 'primary binding must be owner'); END;

CREATE TRIGGER google_primary_owner_update BEFORE UPDATE ON user_agent_bindings
           WHEN NEW.is_primary = 1 AND NEW.access_level != 'owner' BEGIN SELECT RAISE(ABORT, 'primary binding must be owner'); END;

CREATE TRIGGER isolation_personal_agents_exclusive_insert
           BEFORE INSERT ON isolation_personal_agents
           WHEN EXISTS(SELECT 1 FROM user_agent_bindings
                       WHERE agent_name = NEW.agent_name AND user_id != NEW.owner_user_id)
           BEGIN SELECT RAISE(ABORT, 'personal agent binding conflict'); END;

CREATE TRIGGER isolation_personal_agents_guarded_delete
           BEFORE DELETE ON isolation_personal_agents
           WHEN NOT EXISTS(SELECT 1 FROM isolation_personal_agent_removals
                           WHERE agent_name = OLD.agent_name AND owner_user_id = OLD.owner_user_id)
           BEGIN SELECT RAISE(ABORT, 'personal agent mirror removal requires the lifecycle path'); END;

CREATE TRIGGER isolation_personal_agents_no_replace
           BEFORE INSERT ON isolation_personal_agents
           WHEN EXISTS(SELECT 1 FROM isolation_personal_agents WHERE agent_name = NEW.agent_name)
           BEGIN SELECT RAISE(ABORT, 'personal agent mirror is immutable'); END;

CREATE TRIGGER isolation_personal_agents_no_update
           BEFORE UPDATE ON isolation_personal_agents
           BEGIN SELECT RAISE(ABORT, 'personal agent mirror is immutable'); END;

CREATE TRIGGER isolation_personal_binding_insert
           BEFORE INSERT ON user_agent_bindings
           WHEN EXISTS(SELECT 1 FROM isolation_personal_agents
                       WHERE agent_name = NEW.agent_name AND owner_user_id != NEW.user_id)
           BEGIN SELECT RAISE(ABORT, 'personal agent binding conflict'); END;

CREATE TRIGGER isolation_personal_binding_update
           BEFORE UPDATE OF user_id, agent_name ON user_agent_bindings
           WHEN EXISTS(SELECT 1 FROM isolation_personal_agents
                       WHERE agent_name = NEW.agent_name AND owner_user_id != NEW.user_id)
           BEGIN SELECT RAISE(ABORT, 'personal agent binding conflict'); END;

CREATE TRIGGER member_api_keys_revoke_offboarded
         AFTER UPDATE OF status ON users
         WHEN NEW.status = 'offboarded' AND OLD.status != NEW.status
         BEGIN
             UPDATE member_api_keys SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE user_id = NEW.id AND revoked_at IS NULL;
         END;

CREATE TRIGGER member_keys_acl_delete AFTER DELETE ON member_api_keys
         BEGIN
             UPDATE auth_meta SET value=value+1 WHERE key='acl_generation';
         END;

CREATE TRIGGER member_keys_acl_update
        AFTER UPDATE OF revoked_at, expires_at, credential_epoch, include_conversations, mcp_scopes ON member_api_keys
        BEGIN UPDATE auth_meta SET value=value+1 WHERE key='acl_generation'; END;

CREATE TRIGGER member_keys_password_epoch
         AFTER UPDATE OF password_hash ON users
         WHEN OLD.password_hash != NEW.password_hash AND OLD.credential_epoch=0
              AND EXISTS(SELECT 1 FROM member_api_keys WHERE user_id=NEW.id)
         BEGIN
             UPDATE users SET credential_epoch=CASE WHEN credential_epoch=0 THEN 1 ELSE credential_epoch END WHERE id=NEW.id;
         END;

CREATE TRIGGER member_odoo_credentials_offboarded AFTER UPDATE OF status ON users
        WHEN NEW.status = 'offboarded' BEGIN DELETE FROM member_odoo_credentials WHERE user_id = NEW.id; END;

CREATE TRIGGER mfa_bootstrap_end_admin_promoted AFTER UPDATE OF role ON users
         WHEN NEW.role='admin' AND (EXISTS(SELECT 1 FROM mfa_credentials WHERE user_id=NEW.id)
            OR EXISTS(SELECT 1 FROM mfa_passkeys WHERE user_id=NEW.id)
            OR EXISTS(SELECT 1 FROM mfa_email_credentials WHERE user_id=NEW.id))
         BEGIN DELETE FROM mfa_bootstrap_tokens; END;

CREATE TRIGGER mfa_bootstrap_end_mfa_credentials_insert AFTER INSERT ON mfa_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
             BEGIN DELETE FROM mfa_bootstrap_tokens; END;

CREATE TRIGGER mfa_bootstrap_end_mfa_email_credentials_insert AFTER INSERT ON mfa_email_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
             BEGIN DELETE FROM mfa_bootstrap_tokens; END;

CREATE TRIGGER mfa_bootstrap_end_mfa_email_credentials_update AFTER UPDATE ON mfa_email_credentials
         WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
         BEGIN DELETE FROM mfa_bootstrap_tokens; END;

CREATE TRIGGER mfa_bootstrap_end_mfa_passkeys_insert AFTER INSERT ON mfa_passkeys
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
             BEGIN DELETE FROM mfa_bootstrap_tokens; END;

CREATE TRIGGER mfa_bootstrap_end_owner_deleted AFTER DELETE ON users
         WHEN EXISTS(SELECT 1 FROM mfa_bootstrap_tokens WHERE user_id=OLD.id)
         BEGIN DELETE FROM mfa_bootstrap_tokens; END;

CREATE TRIGGER mfa_bootstrap_latch_admin_created AFTER INSERT ON users
         WHEN NEW.role='admin' AND (EXISTS(SELECT 1 FROM mfa_credentials WHERE user_id=NEW.id)
        OR EXISTS(SELECT 1 FROM mfa_passkeys WHERE user_id=NEW.id)
        OR EXISTS(SELECT 1 FROM mfa_email_credentials WHERE user_id=NEW.id))
         BEGIN INSERT INTO mfa_bootstrap_state(id,completed_at,reason)
        SELECT 1,CAST(strftime('%s','now') AS INTEGER),'admin_created_with_factor'
        WHERE NOT EXISTS(SELECT 1 FROM mfa_bootstrap_state); END;

CREATE TRIGGER mfa_bootstrap_latch_admin_promoted AFTER UPDATE OF role ON users
         WHEN NEW.role='admin' AND (EXISTS(SELECT 1 FROM mfa_credentials WHERE user_id=NEW.id)
        OR EXISTS(SELECT 1 FROM mfa_passkeys WHERE user_id=NEW.id)
        OR EXISTS(SELECT 1 FROM mfa_email_credentials WHERE user_id=NEW.id))
         BEGIN INSERT INTO mfa_bootstrap_state(id,completed_at,reason)
        SELECT 1,CAST(strftime('%s','now') AS INTEGER),'admin_promoted_with_factor'
        WHERE NOT EXISTS(SELECT 1 FROM mfa_bootstrap_state); END;

CREATE TRIGGER mfa_bootstrap_latch_mfa_credentials_insert AFTER INSERT ON mfa_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
             BEGIN INSERT INTO mfa_bootstrap_state(id,completed_at,reason)
        SELECT 1,CAST(strftime('%s','now') AS INTEGER),'admin_factor'
        WHERE NOT EXISTS(SELECT 1 FROM mfa_bootstrap_state); END;

CREATE TRIGGER mfa_bootstrap_latch_mfa_email_credentials_insert AFTER INSERT ON mfa_email_credentials
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
             BEGIN INSERT INTO mfa_bootstrap_state(id,completed_at,reason)
        SELECT 1,CAST(strftime('%s','now') AS INTEGER),'admin_factor'
        WHERE NOT EXISTS(SELECT 1 FROM mfa_bootstrap_state); END;

CREATE TRIGGER mfa_bootstrap_latch_mfa_email_credentials_update AFTER UPDATE ON mfa_email_credentials
         WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
         BEGIN INSERT INTO mfa_bootstrap_state(id,completed_at,reason)
        SELECT 1,CAST(strftime('%s','now') AS INTEGER),'admin_factor'
        WHERE NOT EXISTS(SELECT 1 FROM mfa_bootstrap_state); END;

CREATE TRIGGER mfa_bootstrap_latch_mfa_passkeys_insert AFTER INSERT ON mfa_passkeys
             WHEN EXISTS(SELECT 1 FROM users WHERE id=NEW.user_id AND role='admin')
             BEGIN INSERT INTO mfa_bootstrap_state(id,completed_at,reason)
        SELECT 1,CAST(strftime('%s','now') AS INTEGER),'admin_factor'
        WHERE NOT EXISTS(SELECT 1 FROM mfa_bootstrap_state); END;

CREATE TRIGGER mfa_bootstrap_state_no_delete BEFORE DELETE ON mfa_bootstrap_state
         BEGIN SELECT RAISE(ABORT, 'first administrator setup is closed for good'); END;

CREATE TRIGGER mfa_bootstrap_state_no_update BEFORE UPDATE ON mfa_bootstrap_state
         BEGIN SELECT RAISE(ABORT, 'first administrator setup is closed for good'); END;

CREATE TRIGGER mfa_email_address_changed AFTER UPDATE OF email ON users
        WHEN OLD.email != NEW.email BEGIN
            DELETE FROM mfa_email_credentials WHERE user_id=NEW.id;
            DELETE FROM mfa_email_codes WHERE user_id=NEW.id;
            DELETE FROM mfa_challenges WHERE user_id=NEW.id;
            UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=NEW.id;
            UPDATE auth_meta SET value=value+1 WHERE key='acl_generation';
        END;

CREATE TRIGGER mfa_email_enrollment_epoch
        AFTER INSERT ON mfa_enrollment_proofs BEGIN
            UPDATE mfa_enrollment_proofs SET credential_epoch=(
                SELECT u.credential_epoch FROM users u JOIN mfa_challenges c ON c.user_id=u.id
                WHERE c.token_hash=NEW.token_hash)
            WHERE token_hash=NEW.token_hash;
        END;

CREATE TRIGGER mfa_email_user_deleted AFTER DELETE ON users BEGIN
            DELETE FROM mfa_email_credentials WHERE user_id=OLD.id;
            DELETE FROM mfa_email_codes WHERE user_id=OLD.id;
            DELETE FROM mfa_email_sends WHERE user_id=OLD.id;
            DELETE FROM mfa_factor_preferences WHERE user_id=OLD.id;
            DELETE FROM mfa_factor_failures WHERE user_id=OLD.id;
        END;

CREATE TRIGGER mfa_restore_email_codes_user_deleted AFTER DELETE ON users BEGIN
            DELETE FROM mfa_restore_email_codes WHERE user_id=OLD.id;
        END;

CREATE TRIGGER mfa_password_epoch AFTER UPDATE OF password_hash ON users
        WHEN OLD.password_hash != NEW.password_hash
        BEGIN
            UPDATE users SET credential_epoch=CASE WHEN credential_epoch>0 THEN credential_epoch+1 ELSE 0 END WHERE id=NEW.id;
            DELETE FROM mfa_pending WHERE user_id=NEW.id;
            DELETE FROM mfa_challenges WHERE user_id=NEW.id;
            UPDATE auth_meta SET value=value+1 WHERE key='acl_generation';
        END;

CREATE TRIGGER remembered_delivery_change
        AFTER UPDATE OF revoked,epoch,user_id,expires_at ON remembered_families
        WHEN OLD.revoked != NEW.revoked OR OLD.epoch != NEW.epoch
            OR OLD.user_id != NEW.user_id OR NEW.expires_at < OLD.expires_at
        BEGIN INSERT INTO auth_meta(key,value) VALUES('acl_generation',2)
            ON CONFLICT(key) DO UPDATE SET value=value+1; END;

CREATE TRIGGER remembered_delivery_delete AFTER DELETE ON remembered_families
        BEGIN INSERT INTO auth_meta(key,value) VALUES('acl_generation',2)
            ON CONFLICT(key) DO UPDATE SET value=value+1; END;

CREATE TRIGGER remembered_user_change AFTER UPDATE OF password_hash,credential_epoch,status,role ON users
        WHEN OLD.password_hash != NEW.password_hash OR OLD.credential_epoch != NEW.credential_epoch
            OR OLD.status != NEW.status OR OLD.role != NEW.role
        BEGIN UPDATE remembered_families SET revoked=1 WHERE user_id=NEW.id; END;

CREATE TRIGGER remembered_user_delete BEFORE DELETE ON users
        BEGIN UPDATE remembered_families SET revoked=1 WHERE user_id=OLD.id; END;

CREATE TRIGGER session_delete_acl AFTER DELETE ON users
        BEGIN INSERT INTO auth_meta(key,value) VALUES('acl_generation',2)
            ON CONFLICT(key) DO UPDATE SET value=value+1; END;

CREATE TRIGGER session_status_epoch AFTER UPDATE OF status ON users
        WHEN OLD.status != NEW.status AND NEW.status != 'active'
        BEGIN UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=NEW.id; END;

CREATE TRIGGER status_tokens_revoke_offboarded
         AFTER UPDATE OF status ON users
         WHEN NEW.status = 'offboarded' AND OLD.status != NEW.status
         BEGIN
             UPDATE status_tokens SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE user_id = NEW.id AND revoked_at IS NULL;
         END;

CREATE TRIGGER user_invites_revoke_account_change
         AFTER UPDATE OF email,password_hash,status ON users
         WHEN OLD.email != NEW.email OR OLD.password_hash != NEW.password_hash
              OR NEW.status != 'active'
         BEGIN
             INSERT INTO auth_audit_log(user_id,action,target,detail,timestamp)
                 SELECT NEW.id,'user_invite.revoked',NEW.id,id,strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 FROM user_invites WHERE user_id=NEW.id AND used_at IS NULL AND revoked_at IS NULL;
             UPDATE user_invites SET revoked_at=CAST(strftime('%s','now') AS INTEGER)
                 WHERE user_id=NEW.id AND used_at IS NULL AND revoked_at IS NULL;
         END;
