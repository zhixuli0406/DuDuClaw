-- Exact CronStore queue DDL. Queue rows are installation-local execution state.
CREATE TABLE IF NOT EXISTS cron_run_queue (
             id                  TEXT PRIMARY KEY,
             task_id             TEXT NOT NULL,
             trigger_source      TEXT NOT NULL CHECK (trigger_source IN ('scheduled', 'owner_ask_resume')),
             scheduled_slot_unix INTEGER,
             dedupe_key          TEXT NOT NULL UNIQUE,
             priority            INTEGER NOT NULL DEFAULT 0,
             status              TEXT NOT NULL CHECK (status IN (
                                     'queued', 'running', 'completed', 'failed',
                                     'queue_timed_out', 'cancelled'
                                 )),
             substatus           TEXT,
             enqueued_at         INTEGER NOT NULL,
             queue_deadline_at   INTEGER NOT NULL,
             first_deferred_at   INTEGER,
             started_at          INTEGER,
             finished_at         INTEGER,
             worker_instance_id  TEXT,
             owner_user_id       TEXT,
             error               TEXT,
             notified_timeout    INTEGER NOT NULL DEFAULT 0 CHECK (notified_timeout IN (0, 1)),
             delivery_slot_json  TEXT,
             updated_at          INTEGER NOT NULL
         );

         CREATE INDEX IF NOT EXISTS idx_cron_queue_dispatch
             ON cron_run_queue(status, priority DESC, enqueued_at ASC)
             WHERE status = 'queued';

         CREATE INDEX IF NOT EXISTS idx_cron_queue_task_active
             ON cron_run_queue(task_id, status)
             WHERE status IN ('queued', 'running');

         CREATE INDEX IF NOT EXISTS idx_cron_queue_recovery
             ON cron_run_queue(status, queue_deadline_at)
             WHERE status IN ('queued', 'running');

         CREATE INDEX IF NOT EXISTS idx_cron_queue_finished
             ON cron_run_queue(finished_at)
             WHERE finished_at IS NOT NULL;
