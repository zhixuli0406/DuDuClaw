-- Single-installation employee identities and deletion ownership are not imported.
ALTER TABLE member_self_created_agents ADD COLUMN employee_nonce TEXT;
CREATE TABLE IF NOT EXISTS employee_incarnation_heads (
            agent_id TEXT PRIMARY KEY NOT NULL, nonce TEXT);
        INSERT OR IGNORE INTO employee_incarnation_heads(agent_id,nonce)
            SELECT agent_id,nonce FROM google_employee_incarnations;
        CREATE TRIGGER IF NOT EXISTS employee_incarnation_head_insert
        AFTER INSERT ON google_employee_incarnations BEGIN
            INSERT INTO employee_incarnation_heads(agent_id,nonce) VALUES(NEW.agent_id,NEW.nonce)
            ON CONFLICT(agent_id) DO UPDATE SET nonce=excluded.nonce;
        END;
        CREATE TRIGGER IF NOT EXISTS employee_incarnation_head_update
        AFTER UPDATE OF nonce ON google_employee_incarnations BEGIN
            INSERT INTO employee_incarnation_heads(agent_id,nonce) VALUES(NEW.agent_id,NEW.nonce)
            ON CONFLICT(agent_id) DO UPDATE SET nonce=excluded.nonce;
        END;
