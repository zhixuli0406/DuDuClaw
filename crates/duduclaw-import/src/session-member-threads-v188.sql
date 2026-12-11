-- Source-local thread links and presence are recognized, never imported as authority.
CREATE TABLE member_presence (
        user_id TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
        surface TEXT NOT NULL, last_inbound_at TEXT NOT NULL,
        PRIMARY KEY(user_id, agent_id, session_id));
CREATE TABLE member_thread_links (
        session_id TEXT PRIMARY KEY NOT NULL,
        thread_id TEXT NOT NULL REFERENCES member_threads(id) ON DELETE CASCADE,
        channel TEXT NOT NULL, since TEXT NOT NULL, linked_at TEXT NOT NULL,
        last_verified_at TEXT NOT NULL);
CREATE TABLE member_threads (
        id TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, agent_id TEXT NOT NULL,
        anchor_session TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL,
        UNIQUE(user_id, agent_id));
CREATE INDEX member_thread_links_thread ON member_thread_links(thread_id);
