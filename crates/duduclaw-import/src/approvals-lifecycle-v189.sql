CREATE TABLE IF NOT EXISTS approval_rule_events (
    sequence INTEGER PRIMARY KEY,
    generation TEXT NOT NULL,
    approval_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    phase TEXT NOT NULL CHECK(phase IN ('created','resolved')),
    status TEXT NOT NULL,
    occurred_at TEXT NOT NULL,
    UNIQUE(generation, phase)
);

CREATE TRIGGER IF NOT EXISTS approval_rule_event_resolved
AFTER UPDATE OF status ON approvals
WHEN OLD.lifecycle_generation IS NOT NULL AND OLD.status = 'pending'
     AND NEW.status IN ('approved','denied','expired') AND NEW.decided_at IS NOT NULL
BEGIN
    INSERT INTO approval_rule_events
        (generation, approval_id, agent_id, phase, status, occurred_at)
    VALUES (OLD.lifecycle_generation, OLD.id, OLD.agent_id, 'resolved',
        CASE WHEN NEW.status = 'denied' AND NEW.decided_by = 'system:cancel:webchat_turn'
            AND OLD.origin_session_id IS NOT NULL AND OLD.origin_turn_id IS NOT NULL
            AND EXISTS (SELECT 1 FROM approval_turn_origins WHERE approval_id = OLD.id)
            AND NOT EXISTS (
                SELECT 1 FROM approval_turn_origins o WHERE o.approval_id = OLD.id
                AND NOT EXISTS (SELECT 1 FROM cancelled_approval_turns c
                    WHERE c.session_id = o.session_id AND c.turn_id = o.turn_id)
            )
        THEN 'cancelled' ELSE NEW.status END,
        NEW.decided_at)
    ON CONFLICT(generation, phase) DO NOTHING;
END;
