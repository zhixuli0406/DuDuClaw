-- Exact CronStore objects for installation-local routing authority.
CREATE TABLE IF NOT EXISTS cron_routed_sources_v1(
            cron_id TEXT PRIMARY KEY,
            proof TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            generation INTEGER NOT NULL DEFAULT 1
        );
CREATE TRIGGER IF NOT EXISTS cron_routed_source_generation_v1 AFTER UPDATE ON cron_tasks
            WHEN OLD.enabled IS NOT NEW.enabled
                OR OLD.name IS NOT NEW.name
                OR OLD.agent_id IS NOT NEW.agent_id
                OR OLD.cron IS NOT NEW.cron
                OR OLD.task IS NOT NEW.task
                OR OLD.cron_timezone IS NOT NEW.cron_timezone
                OR OLD.trigger_kind IS NOT NEW.trigger_kind
                OR OLD.condition_script IS NOT NEW.condition_script
                OR OLD.watch_command IS NOT NEW.watch_command
                OR OLD.notify_channel IS NOT NEW.notify_channel
                OR OLD.notify_chat_id IS NOT NEW.notify_chat_id
                OR OLD.notify_thread_id IS NOT NEW.notify_thread_id
                OR OLD.notify_sender IS NOT NEW.notify_sender
                OR OLD.notify_origin IS NOT NEW.notify_origin
                OR OLD.notify_origin_proof IS NOT NEW.notify_origin_proof
                OR OLD.on_behalf_of IS NOT NEW.on_behalf_of
                OR OLD.created_by_user_id IS NOT NEW.created_by_user_id
                OR OLD.scoped_by_user_id IS NOT NEW.scoped_by_user_id
            BEGIN
                UPDATE cron_routed_sources_v1 SET generation=generation+1 WHERE cron_id=OLD.id;
            END;
