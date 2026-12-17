CREATE TABLE IF NOT EXISTS autopilot_budget_periods (
    vendor TEXT NOT NULL,
    month_key TEXT NOT NULL,
    period_start INTEGER NOT NULL,
    period_end INTEGER NOT NULL CHECK(period_end > period_start),
    cap INTEGER NOT NULL CHECK(cap >= 0),
    suppressed INTEGER NOT NULL CHECK(suppressed IN (0,1)),
    event_id TEXT UNIQUE,
    occurred_at TEXT,
    acked INTEGER NOT NULL DEFAULT 0 CHECK(acked IN (0,1)),
    CHECK((event_id IS NULL) = (occurred_at IS NULL)),
    CHECK(acked=0 OR event_id IS NOT NULL),
    PRIMARY KEY(vendor, month_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_autopilot_budget_pending
    ON autopilot_budget_periods(occurred_at, event_id) WHERE event_id IS NOT NULL AND acked=0;

CREATE TRIGGER IF NOT EXISTS autopilot_budget_period_insert
BEFORE INSERT ON autopilot_budget_periods
WHEN NEW.event_id IS NOT NULL OR NEW.occurred_at IS NOT NULL OR NEW.acked <> 0
    OR EXISTS (
        SELECT 1 FROM autopilot_budget_periods
        WHERE vendor=NEW.vendor AND month_key=NEW.month_key)
BEGIN SELECT RAISE(ABORT, 'budget period must start without a receipt and cannot be replaced'); END;

CREATE TRIGGER IF NOT EXISTS autopilot_budget_period_immutable
BEFORE UPDATE OF vendor, month_key, period_start, period_end, cap ON autopilot_budget_periods
WHEN OLD.vendor IS NOT NEW.vendor OR OLD.month_key IS NOT NEW.month_key
    OR OLD.period_start IS NOT NEW.period_start OR OLD.period_end IS NOT NEW.period_end OR OLD.cap IS NOT NEW.cap
BEGIN SELECT RAISE(ABORT, 'budget period identity is immutable'); END;

CREATE TRIGGER IF NOT EXISTS autopilot_budget_suppression_final
BEFORE UPDATE OF suppressed ON autopilot_budget_periods
WHEN OLD.suppressed=1 AND NEW.suppressed<>1
BEGIN SELECT RAISE(ABORT, 'budget period is already suppressed'); END;

CREATE TRIGGER IF NOT EXISTS autopilot_budget_event_assignment
BEFORE UPDATE OF event_id, occurred_at ON autopilot_budget_periods
WHEN (OLD.event_id IS NOT NULL AND (OLD.event_id IS NOT NEW.event_id OR OLD.occurred_at IS NOT NEW.occurred_at))
    OR (OLD.event_id IS NULL AND NEW.event_id IS NOT NULL AND
        (NEW.suppressed<>0 OR OLD.suppressed<>0 OR OLD.cap=0 OR NEW.acked<>0 OR EXISTS (
            SELECT 1 FROM autopilot_budget_periods WHERE event_id=NEW.event_id)))
BEGIN SELECT RAISE(ABORT, 'budget receipt can only be issued once for an eligible period'); END;

CREATE TRIGGER IF NOT EXISTS autopilot_budget_ack_final
BEFORE UPDATE OF acked ON autopilot_budget_periods
WHEN OLD.acked=1 AND NEW.acked<>1
BEGIN SELECT RAISE(ABORT, 'budget receipt is already acknowledged'); END;

CREATE TRIGGER IF NOT EXISTS autopilot_budget_period_retained
BEFORE DELETE ON autopilot_budget_periods
BEGIN SELECT RAISE(ABORT, 'budget periods and receipts are retained'); END;
