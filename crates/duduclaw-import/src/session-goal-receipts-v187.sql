-- Goal delivery deduplication belongs to the source gateway, never the target.
CREATE TABLE IF NOT EXISTS goal_webchat_receipts (
        task_id TEXT NOT NULL, event TEXT NOT NULL, revision TEXT NOT NULL,
        session_id TEXT NOT NULL, session_message_id INTEGER NOT NULL,
        PRIMARY KEY(task_id, event, revision)
    );
