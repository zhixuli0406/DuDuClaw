CREATE TABLE IF NOT EXISTS routed_reminder_callbacks_v1 (
    reminder_id TEXT PRIMARY KEY NOT NULL,
    proof TEXT NOT NULL UNIQUE,
    payload_hash TEXT NOT NULL,
    origin_session TEXT NOT NULL,
    origin_generation TEXT NOT NULL,
    execution_session TEXT NOT NULL UNIQUE,
    run_key TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('running', 'ready', 'sent', 'review')),
    body TEXT,
    CHECK ((state = 'ready') = (body IS NOT NULL)),
    CHECK (body IS NULL OR length(CAST(body AS BLOB)) BETWEEN 1 AND 32768)
);
