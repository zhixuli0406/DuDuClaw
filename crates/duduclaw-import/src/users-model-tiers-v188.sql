-- Source-local model caps and epochs are recognized only; they are never transferred.
CREATE TABLE IF NOT EXISTS model_tier_caps (
            scope TEXT NOT NULL CHECK (scope IN ('user','department')),
            subject TEXT NOT NULL,
            level_id TEXT NOT NULL,
            set_by TEXT NOT NULL,
            set_at TEXT NOT NULL,
            PRIMARY KEY (scope, subject));
         CREATE TRIGGER IF NOT EXISTS model_tier_caps_user_delete AFTER DELETE ON users
         BEGIN
            UPDATE auth_meta SET value=value+1 WHERE key='acl_generation'
                AND EXISTS(SELECT 1 FROM model_tier_caps WHERE scope='user' AND subject=OLD.id);
            DELETE FROM model_tier_caps WHERE scope='user' AND subject=OLD.id;
         END;
CREATE TABLE model_tier_authority (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), incarnation TEXT NOT NULL);
DROP TRIGGER IF EXISTS model_tier_epoch_users_0;
                 CREATE TRIGGER model_tier_epoch_users_0 BEFORE INSERT ON users
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_users_1;
                 CREATE TRIGGER model_tier_epoch_users_1 BEFORE UPDATE OF id, role, status, department ON users
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_users_2;
                 CREATE TRIGGER model_tier_epoch_users_2 BEFORE DELETE ON users
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_user_agent_bindings_0;
                 CREATE TRIGGER model_tier_epoch_user_agent_bindings_0 BEFORE INSERT ON user_agent_bindings
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_user_agent_bindings_1;
                 CREATE TRIGGER model_tier_epoch_user_agent_bindings_1 BEFORE UPDATE ON user_agent_bindings
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_user_agent_bindings_2;
                 CREATE TRIGGER model_tier_epoch_user_agent_bindings_2 BEFORE DELETE ON user_agent_bindings
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_model_tier_caps_0;
                 CREATE TRIGGER model_tier_epoch_model_tier_caps_0 BEFORE INSERT ON model_tier_caps
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_model_tier_caps_1;
                 CREATE TRIGGER model_tier_epoch_model_tier_caps_1 BEFORE UPDATE ON model_tier_caps
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
DROP TRIGGER IF EXISTS model_tier_epoch_model_tier_caps_2;
                 CREATE TRIGGER model_tier_epoch_model_tier_caps_2 BEFORE DELETE ON model_tier_caps
                 BEGIN
                   SELECT CASE WHEN EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch'))
            AND EXISTS(SELECT 1 FROM auth_meta))
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT 'model_tier_authority_epoch',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_epoch')
        ON CONFLICT(key) DO NOTHING;
                   UPDATE auth_meta SET value=value+2 WHERE key='model_tier_authority_epoch';
                 END;
