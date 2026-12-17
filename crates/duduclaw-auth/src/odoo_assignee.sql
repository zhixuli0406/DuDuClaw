-- Count identities before checking employee bindings. A second live identity
-- without an employee must never make the first one look unique.
WITH candidates AS (
    SELECT u.id, c.login, c.rev, c.credential_epoch, c.verified_at,
           coalesce(nullif(u.primary_agent_id, ''), u.avatar_agent_id) AS target,
           nullif(u.primary_agent_id, '') IS NULL AS fallback
    FROM member_odoo_credentials c JOIN users u ON u.id=c.user_id
    WHERE c.server_fp=?1 AND c.odoo_uid=?2 AND c.odoo_uid>0
      AND u.status='active' AND u.must_change_password=0 AND c.state='ok' AND c.rev>0
      AND c.credential_epoch>=0 AND c.credential_epoch=u.credential_epoch
    LIMIT 2
)
SELECT id, login, rev, credential_epoch, verified_at, target, fallback
FROM candidates m
WHERE (SELECT count(*) FROM candidates)=1
  AND EXISTS (SELECT 1 FROM user_agent_bindings b
              WHERE b.user_id=m.id AND b.agent_name=m.target
                AND b.access_level IN ('owner','operator'))
  AND NOT EXISTS (SELECT 1 FROM users other
                  WHERE other.id<>m.id
                    AND other.avatar_agent_id=m.target)
  AND NOT EXISTS (SELECT 1 FROM isolation_personal_agents p
                  WHERE p.agent_name=m.target AND (p.owner_user_id<>m.id OR NOT EXISTS (
                      SELECT 1 FROM user_agent_bindings b WHERE b.user_id=m.id
                      AND b.agent_name=m.target AND b.access_level='owner')))
