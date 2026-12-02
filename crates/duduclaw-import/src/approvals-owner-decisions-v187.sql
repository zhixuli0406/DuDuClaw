-- RM-028: recognize the ledger schema only. Owner decisions are single-use,
-- live-turn authority, like approval_turn_origins and chat-admin evidence.
-- The import reader never reads these rows or recreates consumable decisions.
CREATE TABLE IF NOT EXISTS owner_decisions (
                 approval_id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL,
                 surface TEXT NOT NULL CHECK(surface IN ('web','telegram','googlechat')),
                 card_id TEXT,
                 digest TEXT NOT NULL,
                 approve INTEGER NOT NULL CHECK(approve IN (0,1)),
                 edit_note_digest TEXT,
                 decided_at TEXT NOT NULL
             );
