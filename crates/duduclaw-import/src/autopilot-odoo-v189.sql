CREATE TABLE IF NOT EXISTS autopilot_odoo_inbox(
    id TEXT PRIMARY KEY,
    rule_id TEXT NOT NULL,
    rule_hash TEXT NOT NULL,
    source TEXT NOT NULL,
    model TEXT NOT NULL CHECK(model IN ('crm.lead','sale.order')),
    record_id INTEGER NOT NULL CHECK(record_id>0),
    version TEXT NOT NULL,
    received INTEGER NOT NULL,
    max_grant INTEGER NOT NULL,
    lease TEXT,
    due INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    frozen TEXT,
    last_error TEXT,
    result TEXT,
    finished INTEGER
);
CREATE INDEX IF NOT EXISTS idx_odoo_due ON autopilot_odoo_inbox(finished,due,received);
CREATE TABLE IF NOT EXISTS autopilot_odoo_grants(
    serial INTEGER PRIMARY KEY AUTOINCREMENT,
    member TEXT NOT NULL,
    rule_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    generation TEXT NOT NULL,
    allowed INTEGER NOT NULL CHECK(allowed IN (0,1)),
    UNIQUE(member,rule_id)
);
CREATE TABLE IF NOT EXISTS autopilot_odoo_poll(
    source TEXT NOT NULL, model TEXT NOT NULL, position TEXT NOT NULL,
    PRIMARY KEY(source,model)
);
