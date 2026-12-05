-- L1-B5: append-only snapshot bindings; existing rows remain NULL.
ALTER TABLE standing_send_grants ADD COLUMN mail_binding_json TEXT;
ALTER TABLE standing_send_grants ADD COLUMN employee_incarnation TEXT;
CREATE TRIGGER IF NOT EXISTS standing_send_b5_binding_immutable
            BEFORE UPDATE OF mail_binding_json, employee_incarnation ON standing_send_grants
            BEGIN SELECT RAISE(ABORT, 'standing-send B5 binding is immutable'); END;

-- L1-B4: receipt proofs are installation-local; legacy rows remain NULL.
ALTER TABLE chat_admin_cards ADD COLUMN proof_id TEXT;
