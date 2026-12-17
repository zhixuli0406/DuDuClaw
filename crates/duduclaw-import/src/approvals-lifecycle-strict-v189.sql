DROP VIEW IF EXISTS approval_current_turn_origins;

CREATE VIEW IF NOT EXISTS approval_authorized_turn_origins AS
    SELECT o.approval_id, o.session_id, o.turn_id
    FROM approval_turn_origins o JOIN approvals a ON a.id = o.approval_id
    WHERE a.lifecycle_generation IS NULL OR (
        EXISTS (
            SELECT 1 FROM approval_rule_receipts r
            WHERE r.generation = a.lifecycle_generation AND r.phase = 'created' AND r.status = 'pending'
                AND r.approval_id = a.id AND r.agent_id = a.agent_id
        )
        AND EXISTS (
            SELECT 1 FROM approval_rule_turn_origins g WHERE g.generation = a.lifecycle_generation
                AND g.session_id = o.session_id AND g.turn_id = o.turn_id
        )
    );
