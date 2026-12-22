CREATE TABLE autopilot_delivery_receipts (
    id TEXT PRIMARY KEY NOT NULL,
    source TEXT NOT NULL CHECK(source IN ('cron', 'web_push')),
    subject TEXT NOT NULL,
    generation TEXT NOT NULL,
    occurrence INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('claimed', 'closed', 'rejected')),
    occurred_at TEXT,
    acked INTEGER NOT NULL DEFAULT 0 CHECK(acked IN (0, 1)),
    UNIQUE(source, subject, generation, occurrence),
    CHECK((state = 'rejected') = (occurred_at IS NOT NULL)),
    CHECK(acked = 0 OR state = 'rejected')
);
CREATE INDEX idx_autopilot_delivery_pending ON autopilot_delivery_receipts(source, occurred_at, id)
    WHERE state = 'rejected' AND acked = 0;
CREATE TRIGGER autopilot_delivery_update BEFORE UPDATE ON autopilot_delivery_receipts
WHEN NEW.id IS NOT OLD.id OR NEW.source IS NOT OLD.source OR NEW.subject IS NOT OLD.subject
    OR NEW.generation IS NOT OLD.generation OR NEW.occurrence IS NOT OLD.occurrence
    OR NOT (
        (OLD.state = 'claimed' AND NEW.state IN ('closed', 'rejected') AND NEW.acked = 0)
        OR (OLD.state = 'rejected' AND NEW.state = 'rejected'
            AND NEW.occurred_at IS OLD.occurred_at AND OLD.acked = 0 AND NEW.acked = 1)
    )
BEGIN SELECT RAISE(ABORT, 'invalid delivery receipt transition'); END;
CREATE TRIGGER autopilot_delivery_no_delete BEFORE DELETE ON autopilot_delivery_receipts
BEGIN SELECT RAISE(ABORT, 'delivery receipt is retained'); END;
