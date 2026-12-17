CREATE TABLE IF NOT EXISTS autopilot_approval_queue (
    message_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    step_index INTEGER NOT NULL,
    step_key TEXT NOT NULL,
    started_at TEXT NOT NULL,
    rule_hash TEXT NOT NULL,
    target TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('delegate','run_skill')),
    material_hash TEXT NOT NULL,
    skill_name TEXT,
    skill_hash TEXT,
    claimed INTEGER NOT NULL DEFAULT 0 CHECK(claimed IN (0,1)),
    UNIQUE(run_id,step_index),
    CHECK((kind='delegate' AND skill_name IS NULL AND skill_hash IS NULL)
        OR (kind='run_skill' AND skill_name IS NOT NULL AND skill_hash IS NOT NULL))
);
CREATE TRIGGER IF NOT EXISTS autopilot_approval_queue_immutable
BEFORE UPDATE OF message_id, run_id, step_index, step_key, started_at, rule_hash, target,
    kind, material_hash, skill_name, skill_hash ON autopilot_approval_queue
BEGIN SELECT RAISE(ABORT, 'approval queue receipt is immutable'); END;
CREATE TRIGGER IF NOT EXISTS autopilot_approval_queue_claim_final
BEFORE UPDATE OF claimed ON autopilot_approval_queue WHEN OLD.claimed=1 AND NEW.claimed<>1
BEGIN SELECT RAISE(ABORT, 'approval queue receipt already claimed'); END;
CREATE TRIGGER IF NOT EXISTS autopilot_approval_queue_retained
BEFORE DELETE ON autopilot_approval_queue
BEGIN SELECT RAISE(ABORT, 'approval queue receipt retained'); END;
