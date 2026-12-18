
CREATE TABLE IF NOT EXISTS routed_cron_occurrences_v1 (
    cron_id TEXT NOT NULL,
    trigger_kind TEXT NOT NULL CHECK(trigger_kind IN ('slot','manual')),
    trigger_key TEXT NOT NULL,
    revision TEXT NOT NULL,
    proof TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('running','ready','attempting','sent','uncertain','review')),
    body TEXT,
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts BETWEEN 0 AND 5),
    ticket TEXT,
    recorded_at INTEGER NOT NULL,
    next_check INTEGER NOT NULL,
    CHECK ((state='attempting') = (ticket IS NOT NULL)),
    PRIMARY KEY(cron_id, trigger_kind, trigger_key)
);
CREATE TABLE IF NOT EXISTS routed_cron_execution_v1 (
    cron_id TEXT NOT NULL,
    trigger_kind TEXT NOT NULL,
    trigger_key TEXT NOT NULL,
    origin_session TEXT NOT NULL,
    origin_generation TEXT NOT NULL,
    execution_session TEXT NOT NULL UNIQUE,
    run_key TEXT NOT NULL UNIQUE,
    PRIMARY KEY(cron_id,trigger_kind,trigger_key)
);
CREATE INDEX IF NOT EXISTS routed_cron_ready_v1
ON routed_cron_occurrences_v1(next_check,recorded_at) WHERE state='ready';
