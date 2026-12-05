-- Owner edit replies are installation-local authority. Recognize this schema
-- without reading or importing its pending/claimed reply state.
CREATE TABLE IF NOT EXISTS owner_edit_replies (
                 card_id TEXT PRIMARY KEY REFERENCES chat_admin_cards(card_id),
                 account_id TEXT NOT NULL,
                 started_at INTEGER NOT NULL,
                 deadline INTEGER NOT NULL,
                 status TEXT NOT NULL CHECK(status IN ('awaiting','claimed','finished','expired')),
                 reply_id TEXT
             );
