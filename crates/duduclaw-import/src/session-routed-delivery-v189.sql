
CREATE TABLE IF NOT EXISTS scheduled_delivery_v1 (
    kind TEXT NOT NULL,
    occurrence TEXT NOT NULL,
    proof TEXT NOT NULL UNIQUE,
    payload_hash TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('ready', 'attempting', 'sent', 'uncertain', 'review')),
    attempts INTEGER NOT NULL CHECK (attempts BETWEEN 1 AND 5),
    ticket TEXT,
    updated_at INTEGER NOT NULL,
    CHECK ((state = 'attempting') = (ticket IS NOT NULL)),
    PRIMARY KEY(kind, occurrence)
);
