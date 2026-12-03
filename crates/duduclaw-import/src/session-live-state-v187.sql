-- Host turn ids, live card references and continuation links never transfer authority.
ALTER TABLE session_messages ADD COLUMN turn_id TEXT;
ALTER TABLE session_messages ADD COLUMN card_ref TEXT;
ALTER TABLE session_messages ADD COLUMN process_json TEXT NULL;
CREATE INDEX IF NOT EXISTS idx_sessions_continued_from
                 ON sessions(continued_from) WHERE continued_from IS NOT NULL;
             CREATE TRIGGER IF NOT EXISTS sessions_continued_from_rekey
                 AFTER UPDATE OF id ON sessions WHEN OLD.id != NEW.id BEGIN
                 UPDATE sessions SET continued_from=NEW.id WHERE continued_from=OLD.id;
             END;
             CREATE TRIGGER IF NOT EXISTS sessions_continued_from_delete
                 AFTER DELETE ON sessions BEGIN
                 UPDATE sessions SET continued_from=NULL WHERE continued_from=OLD.id;
             END;
