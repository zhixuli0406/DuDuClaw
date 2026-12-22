-- Live automation receipts are recognized for import validation only.
CREATE TABLE IF NOT EXISTS autopilot_task_receipts (
    run_id TEXT NOT NULL,
    step_index INTEGER NOT NULL CHECK (step_index BETWEEN 0 AND 4),
    task_id TEXT NOT NULL UNIQUE,
    intent_sha256 TEXT NOT NULL CHECK (length(intent_sha256) = 64),
    PRIMARY KEY (run_id, step_index)
);
