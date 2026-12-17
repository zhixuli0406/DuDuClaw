DROP TRIGGER IF EXISTS approval_rule_event_resolved;

CREATE TABLE IF NOT EXISTS approval_rule_receipts (
    sequence INTEGER PRIMARY KEY,
    generation TEXT NOT NULL,
    approval_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    phase TEXT NOT NULL,
    status TEXT NOT NULL,
    occurred_at TEXT NOT NULL,
    acked INTEGER NOT NULL DEFAULT 0 CHECK(acked IN (0,1)),
    CHECK((phase = 'created' AND status = 'pending') OR
          (phase = 'resolved' AND status IN ('approved','denied','expired','cancelled'))),
    UNIQUE(generation, phase)
);
CREATE INDEX IF NOT EXISTS idx_approval_rule_receipts_pending
    ON approval_rule_receipts(sequence) WHERE acked = 0;
CREATE TRIGGER IF NOT EXISTS approval_rule_receipt_immutable
BEFORE UPDATE OF sequence, generation, approval_id, agent_id, phase, status, occurred_at ON approval_rule_receipts
BEGIN SELECT RAISE(ABORT, 'approval rule receipt is immutable'); END;
CREATE TRIGGER IF NOT EXISTS approval_rule_receipt_ack_final
BEFORE UPDATE OF acked ON approval_rule_receipts WHEN OLD.acked = 1 AND NEW.acked <> 1
BEGIN SELECT RAISE(ABORT, 'approval rule receipt already acknowledged'); END;
CREATE TRIGGER IF NOT EXISTS approval_rule_receipt_retained
BEFORE DELETE ON approval_rule_receipts
BEGIN SELECT RAISE(ABORT, 'approval rule receipt retained'); END;

CREATE TABLE IF NOT EXISTS approval_rule_turn_origins (
    generation TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    PRIMARY KEY(generation, session_id, turn_id)
);

CREATE VIEW IF NOT EXISTS approval_current_turn_origins AS
    SELECT o.approval_id, o.session_id, o.turn_id
    FROM approval_turn_origins o JOIN approvals a ON a.id = o.approval_id
    WHERE NOT EXISTS (
        SELECT 1 FROM approval_rule_receipts r
        WHERE r.generation = a.lifecycle_generation AND r.phase = 'created'
            AND r.approval_id = a.id AND r.agent_id = a.agent_id
    ) OR EXISTS (
        SELECT 1 FROM approval_rule_turn_origins g WHERE g.generation = a.lifecycle_generation
            AND g.session_id = o.session_id AND g.turn_id = o.turn_id
    );
