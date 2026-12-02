-- Gateway turn correlation is installation-local and must never be imported.
CREATE TABLE IF NOT EXISTS approval_turn_origins (
                 approval_id TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 turn_id TEXT NOT NULL,
                 PRIMARY KEY(approval_id, session_id, turn_id)
             );
             CREATE INDEX IF NOT EXISTS idx_approval_turn_origins_turn
                 ON approval_turn_origins(session_id, turn_id);
