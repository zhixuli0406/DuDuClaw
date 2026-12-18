
    CREATE TABLE IF NOT EXISTS routed_takeover_scopes_v1 (
        scope TEXT PRIMARY KEY,
        channel TEXT NOT NULL,
        account TEXT NOT NULL,
        conversation TEXT NOT NULL,
        sender TEXT NOT NULL,
        person TEXT NOT NULL,
        agent TEXT NOT NULL,
        owner TEXT NOT NULL,
        stamp TEXT NOT NULL,
        session TEXT NOT NULL,
        generation TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS routed_takeover_events_v1 (
        seq INTEGER PRIMARY KEY,
        scope TEXT NOT NULL REFERENCES routed_takeover_scopes_v1(scope),
        source TEXT NOT NULL,
        event TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('ordinary', 'extend', 'end', 'expire')),
        window_key TEXT NOT NULL,
        deadline INTEGER,
        notice TEXT NOT NULL CHECK(notice IN ('none', 'pending', 'attempting',
                                             'sent', 'uncertain', 'cancelled', 'review')),
        attempt TEXT,
        CHECK((notice = 'attempting') = (attempt IS NOT NULL)),
        UNIQUE(source, event)
    );
    CREATE TABLE IF NOT EXISTS routed_background_review_v1 (
        id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        source_ref TEXT NOT NULL,
        destination_hash TEXT NOT NULL,
        first_seen INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS routed_takeover_notice_attempts_v2 (
        scope TEXT NOT NULL,
        event TEXT NOT NULL,
        attempts INTEGER NOT NULL CHECK(attempts BETWEEN 1 AND 5),
        PRIMARY KEY(scope,event)
    );
    CREATE INDEX IF NOT EXISTS routed_takeover_scope_target_v1
        ON routed_takeover_scopes_v1(channel, conversation);
    CREATE INDEX IF NOT EXISTS routed_takeover_scope_latest_v1
        ON routed_takeover_events_v1(scope, seq DESC);
