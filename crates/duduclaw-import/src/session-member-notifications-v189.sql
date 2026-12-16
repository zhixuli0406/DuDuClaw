-- Installation-local notification receipts are recognized as schema only.
CREATE TABLE IF NOT EXISTS member_notifications (
            sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            id TEXT NOT NULL UNIQUE,
            tenant_id TEXT NOT NULL,
            producer_kind TEXT NOT NULL CHECK (producer_kind <> ''),
            producer_id TEXT NOT NULL,
            event_key TEXT NOT NULL,
            recipient_id TEXT NOT NULL,
            department TEXT,
            source_kind TEXT NOT NULL,
            source_agent TEXT NOT NULL,
            source_id TEXT NOT NULL,
            source_generation TEXT NOT NULL,
            written_at TEXT NOT NULL,
            delivered_at TEXT,
            read_at TEXT,
            first_read_at TEXT,
            canceled_at TEXT,
            UNIQUE (tenant_id, producer_kind, producer_id, event_key)
        );
        CREATE INDEX IF NOT EXISTS member_notifications_recipient
            ON member_notifications (tenant_id, recipient_id, department, sequence DESC)
            WHERE canceled_at IS NULL;
