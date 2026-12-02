-- M87-A1: schema recognition only. Grants and use receipts stay on the source,
-- like the RM-143 decision ledger; new installations must establish fresh authority.
CREATE TABLE IF NOT EXISTS standing_send_grants (
                grant_id TEXT PRIMARY KEY NOT NULL CHECK(length(trim(grant_id)) > 0),
                owner_user_id TEXT NOT NULL CHECK(length(trim(owner_user_id)) > 0),
                agent_id TEXT NOT NULL CHECK(length(trim(agent_id)) > 0),
                tool TEXT NOT NULL CHECK(tool IN ('mail_send','gmail_send_draft')),
                sender_account TEXT NOT NULL CHECK(length(trim(sender_account)) > 0),
                source_kind TEXT NOT NULL CHECK(source_kind IN ('cron','assign_schedule','autopilot_rule')),
                source_id TEXT NOT NULL CHECK(length(trim(source_id)) > 0),
                source_revision_hash TEXT NOT NULL CHECK(length(trim(source_revision_hash)) > 0),
                skill_name TEXT,
                skill_hash TEXT,
                recipients_json TEXT NOT NULL CHECK(json_valid(recipients_json)),
                subject_mode TEXT NOT NULL CHECK(subject_mode IN ('exact','prefix')),
                subject_value TEXT NOT NULL,
                attachments_allowed INTEGER NOT NULL DEFAULT 0 CHECK(attachments_allowed = 0),
                daily_cap INTEGER NOT NULL CHECK(daily_cap BETWEEN 1 AND 200),
                created_from_approval_id TEXT NOT NULL CHECK(length(trim(created_from_approval_id)) > 0),
                created_at TEXT NOT NULL CHECK(julianday(created_at) IS NOT NULL),
                expires_at TEXT NOT NULL CHECK(julianday(expires_at) IS NOT NULL
                    AND julianday(expires_at) > julianday(created_at)),
                state TEXT NOT NULL CHECK(state IN ('active','suspended','revoked','expired')),
                epoch INTEGER NOT NULL DEFAULT 1 CHECK(typeof(epoch) = 'integer' AND epoch >= 1),
                suspend_reason TEXT,
                revoked_at TEXT,
                revoked_by TEXT,
                revoke_reason TEXT,
                policy_revision TEXT NOT NULL CHECK(length(trim(policy_revision)) > 0),
                CHECK((skill_name IS NULL AND skill_hash IS NULL) OR
                    (skill_name IS NOT NULL AND length(trim(skill_name)) > 0
                     AND skill_hash IS NOT NULL AND length(trim(skill_hash)) > 0)),
                CHECK(subject_mode != 'prefix' OR (length(trim(subject_value)) > 0 AND length(subject_value) <= 200)),
                CHECK(state != 'suspended' OR (suspend_reason IS NOT NULL AND length(trim(suspend_reason)) > 0)),
                CHECK((state = 'revoked' AND revoked_at IS NOT NULL AND julianday(revoked_at) IS NOT NULL
                    AND revoked_by IS NOT NULL AND length(trim(revoked_by)) > 0
                    AND revoke_reason IS NOT NULL AND length(trim(revoke_reason)) > 0)
                    OR (state != 'revoked' AND revoked_at IS NULL AND revoked_by IS NULL AND revoke_reason IS NULL))
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_standing_send_live_source
                ON standing_send_grants(owner_user_id, agent_id, tool, source_kind, source_id)
                WHERE state IN ('active','suspended');
            CREATE INDEX IF NOT EXISTS idx_standing_send_owner
                ON standing_send_grants(owner_user_id, created_at, grant_id);
            CREATE TABLE IF NOT EXISTS standing_send_uses (
                use_id TEXT PRIMARY KEY NOT NULL CHECK(length(trim(use_id)) > 0),
                grant_id TEXT NOT NULL REFERENCES standing_send_grants(grant_id),
                epoch INTEGER NOT NULL CHECK(typeof(epoch) = 'integer' AND epoch >= 1),
                approval_id TEXT NOT NULL UNIQUE CHECK(length(trim(approval_id)) > 0),
                run_id TEXT NOT NULL CHECK(length(trim(run_id)) > 0),
                payload_digest TEXT NOT NULL CHECK(length(trim(payload_digest)) > 0),
                day_bucket TEXT NOT NULL CHECK(date(day_bucket) IS NOT NULL AND date(day_bucket) = day_bucket),
                outcome TEXT NOT NULL CHECK(outcome IN ('authorized','refused')),
                refusal TEXT,
                message_id TEXT,
                used_at TEXT NOT NULL CHECK(julianday(used_at) IS NOT NULL),
                CHECK((outcome = 'authorized' AND refusal IS NULL) OR
                    (outcome = 'refused' AND refusal IS NOT NULL AND length(trim(refusal)) > 0 AND message_id IS NULL)),
                CHECK(message_id IS NULL OR length(trim(message_id)) > 0)
            );
            CREATE INDEX IF NOT EXISTS idx_standing_send_daily_uses
                ON standing_send_uses(grant_id, day_bucket, outcome);
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_terminal
                BEFORE UPDATE ON standing_send_grants WHEN OLD.state IN ('revoked','expired')
                BEGIN SELECT RAISE(ABORT, 'standing-send terminal grant'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_transition
                BEFORE UPDATE OF state, epoch ON standing_send_grants
                WHEN NOT ((OLD.state = 'active' AND NEW.state IN ('suspended','revoked','expired'))
                    OR (OLD.state = 'suspended' AND NEW.state IN ('revoked','expired')))
                    OR NEW.epoch != OLD.epoch + CASE WHEN NEW.state = 'revoked' THEN 1 ELSE 0 END
                BEGIN SELECT RAISE(ABORT, 'invalid standing-send transition'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_binding_immutable
                BEFORE UPDATE OF grant_id, owner_user_id, agent_id, tool, sender_account, source_kind,
                    source_id, source_revision_hash, skill_name, skill_hash, recipients_json,
                    subject_mode, subject_value, attachments_allowed, daily_cap,
                    created_from_approval_id, created_at, expires_at, policy_revision ON standing_send_grants
                BEGIN SELECT RAISE(ABORT, 'standing-send binding is immutable'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_grant_retained
                BEFORE DELETE ON standing_send_grants
                BEGIN SELECT RAISE(ABORT, 'standing-send grant is retained'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_use_immutable
                BEFORE UPDATE ON standing_send_uses
                WHEN NEW.use_id IS NOT OLD.use_id OR NEW.grant_id IS NOT OLD.grant_id
                    OR NEW.epoch IS NOT OLD.epoch OR NEW.approval_id IS NOT OLD.approval_id
                    OR NEW.run_id IS NOT OLD.run_id OR NEW.payload_digest IS NOT OLD.payload_digest
                    OR NEW.day_bucket IS NOT OLD.day_bucket OR NEW.outcome IS NOT OLD.outcome
                    OR NEW.refusal IS NOT OLD.refusal OR NEW.used_at IS NOT OLD.used_at
                    OR OLD.message_id IS NOT NULL OR NEW.message_id IS NULL OR OLD.outcome != 'authorized'
                BEGIN SELECT RAISE(ABORT, 'standing-send use is immutable'); END;
            CREATE TRIGGER IF NOT EXISTS standing_send_use_retained
                BEFORE DELETE ON standing_send_uses
                BEGIN SELECT RAISE(ABORT, 'standing-send use is retained'); END;
