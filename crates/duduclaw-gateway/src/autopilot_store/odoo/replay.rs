//! A durable first admission is terminal for further ingress, even when no run
//! was created. Consumers retry the original inbox row, never the sender's copy.
use super::*;

pub(super) const DDL: &str =
    include_str!("../../../../duduclaw-import/src/autopilot-odoo-replay-v189.sql");

const REMEMBER: &str = "INSERT INTO autopilot_odoo_replay(digest,max_grant) VALUES(?1,?2)
    ON CONFLICT(digest) DO UPDATE SET max_grant=min(max_grant,excluded.max_grant)";
const EARLIEST: &str = "SELECT min(max_grant) FROM autopilot_odoo_replay WHERE digest IN (?1,?2)";

fn digest(scope: &str, model: &str, id: i64, version: &str) -> String {
    payload_hash(&json!(["odoo-admission-v1", scope, model, id, version]))
}

// Old receipts have only the exact configuration fingerprint. Map it to the
// database only when it matches the current configuration. Never guess which
// database an inactive configuration belonged to.
pub(super) fn upgrade(tx: &Connection, home: &Path) -> Result<(), String> {
    let db = Connection::open_in_memory().map_err(|_| STORE)?;
    db.execute_batch(SCHEMA).map_err(|_| STORE)?;
    if definition(tx)? != definition(&db)? {
        db.execute_batch(DDL).map_err(|_| STORE)?;
        if definition(tx)? == definition(&db)? {
            return Ok(()); // R4 already has the replay catalog.
        }
        return Err(STORE.into());
    }
    tx.execute_batch(DDL).map_err(|_| STORE)?;
    // A pending legacy sibling must not consume a newer grant than an
    // earlier retained receipt for the same version, even after its cleanup.
    tx.execute_batch(
        "WITH limits AS (
           SELECT json_extract(source,'$.section') AS scope, model, record_id, version,
                  min(max_grant) AS cap FROM autopilot_odoo_inbox GROUP BY 1,2,3,4
         )
         UPDATE autopilot_odoo_inbox AS i SET max_grant=limits.cap FROM limits
          WHERE i.finished IS NULL AND i.max_grant>limits.cap
            AND json_extract(i.source,'$.section')=limits.scope
            AND i.model=limits.model AND i.record_id=limits.record_id AND i.version=limits.version",
    )
    .map_err(|_| STORE)?;
    let current = Source::replay_namespace(home);
    let mut query = tx
        .prepare(
            "SELECT json_extract(source,'$.section'),model,record_id,version,min(max_grant)
        FROM autopilot_odoo_inbox GROUP BY 1,2,3,4",
        )
        .map_err(|_| STORE)?;
    let mut rows = query.query([]).map_err(|_| STORE)?;
    let mut insert = tx.prepare(REMEMBER).map_err(|_| STORE)?;
    while let Some(row) = rows.next().map_err(|_| STORE)? {
        let section: String = row.get(0).map_err(|_| STORE)?;
        let model: String = row.get(1).map_err(|_| STORE)?;
        let id: i64 = row.get(2).map_err(|_| STORE)?;
        let version: String = row.get(3).map_err(|_| STORE)?;
        let cap: i64 = row.get(4).map_err(|_| STORE)?;
        let scope = current
            .as_ref()
            .filter(|(s, _)| s == &section)
            .map_or(&section, |(_, db)| db);
        insert
            .execute(params![digest(scope, &model, id, &version), cap])
            .map_err(|_| STORE)?;
    }
    Ok(())
}

type Pending = (String, i64, String, i64, bool);

// Called inside the same BEGIN IMMEDIATE as the inbox, capacity check and
// cursor CAS. No timestamp or sender-supplied receipt is an authority input.
pub(super) fn reserve(
    tx: &Connection,
    source: &Source,
    section: &str,
    database: &str,
    batch: Vec<(String, i64, String)>,
) -> Result<Vec<Pending>, String> {
    use cutover::Decision;
    let legacy_gate = cutover::required(tx)?;
    let mut fresh = Vec::new();
    let mut historical = None;
    let mut lookup = tx.prepare(EARLIEST).map_err(|_| STORE)?;
    let mut insert = tx.prepare(REMEMBER).map_err(|_| STORE)?;
    let cap: i64 = tx
        .query_row(
            "SELECT COALESCE(max(serial),0) FROM autopilot_odoo_grants",
            [],
            |r| r.get(0),
        )
        .map_err(|_| STORE)?;
    for (model, id, version) in batch {
        let decision = if legacy_gate {
            cutover::classify(tx, database, &model, id, &version, source.polled())?
        } else {
            Decision::Admit
        };
        // The immutable boundary already excludes this entire interval.
        // Do not retain a separate digest for each stale hint.
        if decision == Decision::Reject {
            continue;
        }
        let key = digest(database, &model, id, &version);
        let legacy = digest(section, &model, id, &version);
        let prior: Option<i64> = lookup
            .query_row(params![key, legacy], |r| r.get(0))
            .map_err(|_| STORE)?;
        let prior = if prior.is_some() {
            prior
        } else {
            // R3 may have already purged the detail. A matching final rejection
            // history key is still positive evidence. It cannot grant authority.
            if historical.is_none() {
                historical = Some(History::new(tx, source)?);
            }
            historical
                .as_ref()
                .ok_or(STORE)?
                .rejected(tx, &model, id, &version)?
                .then_some(0)
        };
        let ceiling = prior.unwrap_or(if decision == Decision::Admit { cap } else { 0 });
        insert.execute(params![key, ceiling]).map_err(|_| STORE)?;
        if prior.is_none() {
            fresh.push((
                model,
                id,
                version,
                ceiling,
                decision == Decision::ObserveOnly,
            ));
        }
    }
    Ok(fresh)
}

// The legacy key included the exact rule revision and serialized source.
// A poll can also recognize a previously rejected webhook for this section.
struct History {
    sources: Vec<String>,
    revisions: Vec<(String, String)>,
}

impl History {
    fn new(tx: &Connection, source: &Source) -> Result<Self, String> {
        let mut sources = vec![serde_json::to_string(source).map_err(|_| STORE)?];
        if source.polled() {
            sources.push(serde_json::to_string(&source.webhook_source()).map_err(|_| STORE)?);
        }
        let revisions = rules(tx)?
            .into_iter()
            .map(|r| {
                let revision = rule_revision_hash(&r);
                (r.id, revision)
            })
            .collect();
        Ok(Self { sources, revisions })
    }

    fn rejected(
        &self,
        tx: &Connection,
        model: &str,
        id: i64,
        version: &str,
    ) -> Result<bool, String> {
        let mut query = tx
            .prepare(
                "SELECT EXISTS(SELECT 1 FROM autopilot_history
            WHERE id=?1 AND rule_id=?2 AND result='odoo_rejected')",
            )
            .map_err(|_| STORE)?;
        for raw in &self.sources {
            for (rule, rev) in &self.revisions {
                let key = payload_hash(&json!([raw, model, id, version, rule, rev]));
                if query
                    .query_row(params![format!("odoo:{key}:final"), rule], |r| {
                        r.get::<_, bool>(0)
                    })
                    .map_err(|_| STORE)?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
