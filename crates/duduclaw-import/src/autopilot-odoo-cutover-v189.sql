-- Empty key is the installation mode. Other keys are one-way record digests.
CREATE TABLE autopilot_odoo_cutover(
    scope TEXT PRIMARY KEY,
    boundary INTEGER NOT NULL CHECK(typeof(boundary)='integer' AND
      ((scope='' AND boundary IN (0,1)) OR (length(scope)=64 AND boundary>0)))
) WITHOUT ROWID;
CREATE TRIGGER autopilot_odoo_cutover_fixed_update BEFORE UPDATE ON autopilot_odoo_cutover
BEGIN SELECT RAISE(ABORT,'immutable Odoo cutover'); END;
CREATE TRIGGER autopilot_odoo_cutover_fixed_delete BEFORE DELETE ON autopilot_odoo_cutover
BEGIN SELECT RAISE(ABORT,'immutable Odoo cutover'); END;
CREATE TRIGGER autopilot_odoo_cutover_fixed_insert BEFORE INSERT ON autopilot_odoo_cutover
WHEN EXISTS(SELECT 1 FROM autopilot_odoo_cutover WHERE scope=NEW.scope)
BEGIN SELECT RAISE(ABORT,'immutable Odoo cutover'); END;
ALTER TABLE autopilot_odoo_inbox ADD COLUMN observe_only INTEGER NOT NULL DEFAULT 0
    CHECK(observe_only IN (0,1) AND (observe_only=0 OR max_grant=0));
