-- No source, record, version, member, payload or result survives in this table.
CREATE TABLE autopilot_odoo_replay(
    digest TEXT PRIMARY KEY CHECK(length(digest)=64),
    max_grant INTEGER NOT NULL CHECK(max_grant>=0)
) WITHOUT ROWID;
CREATE INDEX idx_odoo_retention ON autopilot_odoo_inbox(finished) WHERE finished IS NOT NULL;
