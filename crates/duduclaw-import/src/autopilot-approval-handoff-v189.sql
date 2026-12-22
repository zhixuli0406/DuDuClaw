CREATE TABLE IF NOT EXISTS autopilot_approval_handoff_owners (
    message_id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS autopilot_approval_handoff_owner_immutable
BEFORE UPDATE ON autopilot_approval_handoff_owners
BEGIN SELECT RAISE(ABORT, 'approval handoff owner immutable'); END;
CREATE TRIGGER IF NOT EXISTS autopilot_approval_handoff_owner_retained
BEFORE DELETE ON autopilot_approval_handoff_owners
BEGIN SELECT RAISE(ABORT, 'approval handoff owner retained'); END;
