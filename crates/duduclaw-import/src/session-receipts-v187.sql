-- M87-S1: source delivery/reply routing is installation-local, never imported.
-- Message text and notice metadata are imported separately as inert conversation data.
ALTER TABLE message_session_map ADD COLUMN session_message_id INTEGER;
ALTER TABLE message_session_map ADD COLUMN direction TEXT;
ALTER TABLE message_session_map ADD COLUMN conversation TEXT;
