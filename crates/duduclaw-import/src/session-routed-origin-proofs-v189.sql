CREATE TABLE IF NOT EXISTS scheduled_route_proofs_v1 (
    proof TEXT PRIMARY KEY NOT NULL,
    account TEXT NOT NULL,
    address TEXT NOT NULL,
    stamp TEXT NOT NULL,
    binding_hash TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS scheduled_route_proofs_delete_v1
    AFTER DELETE ON schedule_origin_proofs BEGIN
    DELETE FROM scheduled_route_proofs_v1 WHERE proof = OLD.id;
END;
