//! Host-owned provenance for scheduled runs. No environment or tool argument
//! can install a source. Queue/task handoffs use private, immutable receipts;
//! consumers still read only the live turn registry.
use std::future::Future;
use std::path::Path;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSource {
    pub kind: String,
    pub id: String,
    pub revision_hash: String,
    pub skill: Option<(String, String)>,
    pub owner_user_id: String,
    /// Host-only run intent, persisted in immutable receipts and live turn registrations.
    #[serde(default)]
    pub trial: bool,
}

tokio::task_local! {
    pub(crate) static EXECUTION_SOURCE: Option<ExecutionSource>;
    static SOURCE_AGENT: String;
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ExecutionSource {
    fn valid(&self) -> bool {
        matches!(self.kind.as_str(), "cron" | "assign_schedule" | "autopilot_rule")
            && (!self.trial || self.kind == "cron")
            && crate::turn_context::valid_turn_id(&self.id)
            && valid_hash(&self.revision_hash)
            && duduclaw_core::HumanPrincipal::user(&self.owner_user_id).is_some()
            && self.skill.as_ref().is_none_or(|(name, hash)|
                duduclaw_agent::skill_state::validate_skill_name(name).is_ok() && valid_hash(hash))
            && (self.kind != "autopilot_rule" || self.skill.is_some())
    }
}

/// The target restriction prevents nested calls to another employee from
/// borrowing the parent's scheduled-run authority.
pub(crate) async fn scope<F: Future>(agent: &str, source: Option<ExecutionSource>, future: F) -> F::Output {
    SOURCE_AGENT.scope(agent.to_owned(), EXECUTION_SOURCE.scope(source.filter(ExecutionSource::valid), future)).await
}

pub(crate) fn current_for(agent: &str) -> Option<ExecutionSource> {
    if SOURCE_AGENT.try_with(|target| target == agent).ok()? {
        EXECUTION_SOURCE.try_with(Clone::clone).ok().flatten().filter(ExecutionSource::valid)
    } else { None }
}

pub(crate) fn skill_hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn cron(row: &crate::cron_store::CronTaskRow) -> Option<ExecutionSource> {
    let owner = row.on_behalf_of.as_deref()?.strip_prefix("user:")?;
    // Legacy/MCP-created rows without a host-recorded person are unknown.
    if row.scoped_by_user_id.as_deref().or(row.created_by_user_id.as_deref()) != Some(owner) {
        return None;
    }
    let source = ExecutionSource {
        kind: "cron".into(), id: row.id.clone(),
        revision_hash: crate::approval::payload_hash(&crate::isolation_background::material::cron(row)),
        skill: None, owner_user_id: owner.into(), trial: false,
    };
    source.valid().then_some(source)
}

pub(crate) fn assign_schedule(row: &crate::task_store::AssignScheduleRow) -> Option<ExecutionSource> {
    // Exclude per-fire counters, next slot and automatic status transitions.
    let material = json!({"id":row.id, "agent":row.agent_id, "owner":row.creator_user_id,
        "kind":row.kind, "title":row.title, "payload":row.payload_json,
        "schedule":row.schedule_json, "timezone":row.timezone, "created_via":row.created_via,
        "source_channel":row.source_channel, "source_chat_id":row.source_chat_id,
        "created_at":row.created_at});
    let source = ExecutionSource { kind:"assign_schedule".into(), id:row.id.clone(),
        revision_hash:crate::approval::payload_hash(&material), skill:None,
        trial:false, owner_user_id:row.creator_user_id.clone() };
    source.valid().then_some(source)
}

pub(crate) fn autopilot_rule(row: &crate::autopilot_store::AutopilotRuleRow,
    name: &str, hash: &str) -> Option<ExecutionSource> {
    let source = ExecutionSource { kind:"autopilot_rule".into(), id:row.id.clone(),
        revision_hash:crate::autopilot_approval::rule_revision_hash(row),
        skill:Some((name.into(), hash.into())), trial:false, owner_user_id:row.created_by_user_id.clone()? };
    source.valid().then_some(source)
}

const STORE: &str = "execution_sources.db";
// Old handoffs lose only scheduled-mail qualification, never the work itself.
const RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;

fn open_store(home: &Path) -> Result<crate::fs_safe::sqlite::Connection, String> {
    // Revalidate the private path on every open. Persist the migration version
    // in SQLite instead of caching a pathname that might have been replaced.
    let mut conn = crate::fs_safe::sqlite::open(home, STORE)?;
    conn.busy_timeout(std::time::Duration::from_millis(500)).map_err(|e| e.to_string())?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if version == 1 { return Ok(conn); }
    if version != 0 { return Err("unknown execution source schema".into()); }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if version == 0 {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS execution_sources (
            kind TEXT NOT NULL, record_id TEXT NOT NULL, agent TEXT NOT NULL,
            material_hash TEXT NOT NULL, source TEXT NOT NULL,
            PRIMARY KEY(kind, record_id));
            ALTER TABLE execution_sources ADD COLUMN recorded_at INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX execution_sources_age ON execution_sources(recorded_at);
            PRAGMA user_version=1;").map_err(|e| e.to_string())?;
    } else if version != 1 {
        return Err("unknown execution source schema".into());
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(conn)
}

fn save(home: &Path, kind: &str, id: &str, agent: &str, material: &Value,
    source: &ExecutionSource) -> Result<(), String> {
    if !source.valid() || !duduclaw_core::is_valid_agent_id(agent) {
        return Err("invalid execution source".into());
    }
    let mut conn = open_store(home)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let now = chrono::Utc::now().timestamp();
    tx.execute("DELETE FROM execution_sources WHERE recorded_at<=?1", [now - RETENTION_SECONDS])
        .map_err(|e| e.to_string())?;
    let hash = crate::approval::payload_hash(material);
    let encoded = serde_json::to_string(source).map_err(|e| e.to_string())?;
    tx.execute("INSERT OR IGNORE INTO execution_sources
        (kind,record_id,agent,material_hash,source,recorded_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![kind, id, agent, hash, encoded, now]).map_err(|e| e.to_string())?;
    let exact: bool = tx.query_row("SELECT agent=?3 AND material_hash=?4 AND source=?5
        FROM execution_sources WHERE kind=?1 AND record_id=?2",
        params![kind, id, agent, hash, encoded], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exact { return Err("execution source receipt mismatch".into()); }
    tx.commit().map_err(|e| e.to_string())
}

fn load(home: &Path, kind: &str, id: &str, agent: &str, material: &Value) -> Option<ExecutionSource> {
    let path = crate::fs_safe::sqlite::database_path(home, STORE);
    let conn = crate::fs_safe::sqlite::open_existing(path.parent()?, STORE,
        crate::fs_safe::sqlite::Access::ReadOnly).ok()?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).ok()?;
    if version != 1 { return None; }
    let encoded: Option<String> = conn.query_row("SELECT source FROM execution_sources
        WHERE kind=?1 AND record_id=?2 AND agent=?3 AND material_hash=?4 AND length(source)<=4096
        AND recorded_at>?5 AND recorded_at<=?6",
        params![kind, id, agent, crate::approval::payload_hash(material),
            chrono::Utc::now().timestamp() - RETENTION_SECONDS, chrono::Utc::now().timestamp()], |r| r.get(0)).optional().ok()?;
    let source: ExecutionSource = serde_json::from_str(&encoded?).ok()?;
    source.valid().then_some(source)
}

async fn record(home: &Path, kind: &'static str, id: &str, agent: &str, material: Value,
    source: Option<ExecutionSource>) {
    let Some(source) = source else { return; };
    let home = home.to_owned();
    let id = id.to_owned();
    let agent = agent.to_owned();
    let result = tokio::task::spawn_blocking(move || save(&home, kind, &id, &agent, &material, &source))
        .await.map_err(|e| e.to_string()).and_then(|result| result);
    if let Err(error) = result {
        tracing::warn!(%error, kind, "execution source receipt unavailable; work continues without scheduled qualification");
    }
}

pub(crate) async fn record_task(home: &Path, task: &crate::task_store::TaskRow) {
    record(home, "task", &task.id, &task.assigned_to,
        crate::isolation_background::material::task(task), current_for(&task.assigned_to)).await;
}

fn approval_material(rec: &crate::approval::ApprovalRecord) -> Value {
    json!({"binding":rec.binding, "payload":rec.payload,
        "kind":rec.request_kind, "action":rec.action_kind, "owner":rec.on_behalf_of})
}

/// Only a live gateway turn may attest a scheduled card. In particular, an
/// ingress-shaped binding relabelled by a caller is not a scheduled context.
fn live_approval_source(rec: &crate::approval::ApprovalRecord) -> Option<ExecutionSource> {
    let binding = rec.binding.as_ref()?;
    if binding.run_origin_kind != "scheduled" || binding.actor_principal != rec.agent_id {
        return None;
    }
    binding.validate(&rec.payload).ok()?;
    let source = crate::turn_context::execution_source_for(&rec.agent_id, &binding.run_id)?;
    let context = &binding.decision_context;
    if context.channel != "webchat" || context.account_id != "gateway"
        || context.conversation_id != format!("scheduled:{}:{}", source.kind, source.id)
        || context.principal_id != source.owner_user_id
        || rec.on_behalf_of.as_deref() != Some(format!("user:{}", source.owner_user_id).as_str()) {
        return None;
    }
    Some(source)
}

/// Reuse P22's immutable private receipts for the final card, after the host
/// has added taint and built the binding. Multiple cards in one run have
/// separate receipts; neither a payload edit nor a new run can reuse one.
pub(crate) async fn record_approval(home: &Path, rec: &crate::approval::ApprovalRecord,
    source: &ExecutionSource) {
    // Keep the source captured before card creation; a replacement registration
    // during the insert must not attest the old card as a newer scheduled run.
    if live_approval_source(rec).as_ref() != Some(source) { return; }
    record(home, "approval", rec.id.as_str(), &rec.agent_id, approval_material(rec),
        Some(source.clone())).await;
}

/// Read only, with no schema creation or refresh of receipt age. Ended runs,
/// replaced registrations and missing/stale/unreadable receipts all deny.
pub(crate) fn source_for_approval(home: &Path, rec: &crate::approval::ApprovalRecord) -> Option<ExecutionSource> {
    let stored = load(home, "approval", rec.id.as_str(), &rec.agent_id, &approval_material(rec))?;
    let live = live_approval_source(rec)?;
    (stored == live).then_some(stored)
}

async fn load_receipt(home: &Path, kind: &'static str, id: &str, agent: &str, material: Value) -> Option<ExecutionSource> {
    let home = home.to_owned();
    let id = id.to_owned();
    let agent = agent.to_owned();
    tokio::task::spawn_blocking(move || load(&home, kind, &id, &agent, &material)).await.ok().flatten()
}

pub(crate) async fn source_for_task(home: &Path, task: &crate::task_store::TaskRow) -> Option<ExecutionSource> {
    if !task.approval_eligible() { return None; }
    load_receipt(home, "task", &task.id, &task.assigned_to,
        crate::isolation_background::material::task(task)).await
}

pub(crate) fn queue_material(msg: &crate::message_queue::QueueMessage) -> Value {
    // Include all enqueue-time identity/content fields; delivery counters are mutable.
    json!({"sender":msg.sender, "target":msg.target, "payload":msg.payload,
        "turn":msg.turn_id, "session":msg.session_id, "lane":msg.lane,
        "depth":msg.delegation_depth, "origin":msg.origin_agent, "reply":msg.reply_channel,
        "sender_agent":msg.sender_agent, "unknown":msg.upstream_unknown,
        "owner":msg.on_behalf_of, "department":msg.autopilot_department,
        "rule":msg.autopilot_rule_id})
}

pub(crate) async fn record_queue(home: &Path, msg: &crate::message_queue::QueueMessage,
    source: Option<ExecutionSource>) {
    if source.is_some() {
        let mut stored = msg.clone();
        stored.payload = duduclaw_security::credential_detect::mask(&stored.payload);
        record(home, "queue", &stored.id, &stored.target, queue_material(&stored), source).await;
    }
}

/// Re-read the actual definition, not a source name in a prompt. Any mismatch
/// removes provenance; it never substitutes a newer revision for this run.
async fn still_current(home: &Path, agent: &str, source: &ExecutionSource) -> bool {
    let home = home.to_owned();
    let agent = agent.to_owned();
    let source = source.clone();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || runtime.block_on(still_current_blocking(&home, &agent, &source)))
        .await.unwrap_or(false)
}

// User/definition stores have synchronous SQLite opens and filesystem reads.
// Keep the entire revalidation off the async worker, including those opens.
async fn still_current_blocking(home: &Path, agent: &str, source: &ExecutionSource) -> bool {
    let context = crate::approval::DecisionContext { channel:"webchat".into(), account_id:"gateway".into(),
        conversation_id:format!("scheduled:{}:{}", source.kind, source.id),
        principal_id:source.owner_user_id.clone() };
    if crate::approval::mail_requester::requester_user(home, &context, agent).as_deref()
        != Some(source.owner_user_id.as_str()) { return false; }
    let current = match source.kind.as_str() {
        "assign_schedule" => match crate::task_store::TaskStore::open(home) {
            Ok(store) => store.get_assign_schedule(&source.id).await.ok().flatten()
                .filter(|r| r.agent_id == agent && matches!(r.status.as_str(), "active" | "done"))
                .and_then(|r| assign_schedule(&r)),
            Err(_) => None,
        },
        "autopilot_rule" => {
            let Some((name, hash)) = &source.skill else { return false; };
            let path = home.join("agents").join(agent).join("SKILLS").join(format!("{name}.md"));
            if std::fs::read(path).ok().map(|b| skill_hash(&b)).as_deref() != Some(hash.as_str())
                || duduclaw_agent::skill_state::read_disabled(home, agent).is_disabled(name) { return false; }
            match crate::autopilot_store::AutopilotStore::open(home) {
                Ok(store) => store.get_rule(&source.id).await.ok().flatten()
                    .filter(|r| r.enabled).and_then(|r| autopilot_rule(&r, name, hash)),
                Err(_) => None,
            }
        }
        // Cron authority belongs to its original live invocation only. A task
        // or queue handoff (including one from that invocation) cannot prove
        // it is still the same fire or manual run, so it deliberately loses
        // scheduled qualification rather than borrowing the cron definition.
        "cron" => None,
        _ => None,
    };
    current.as_ref() == Some(source)
}

pub(crate) async fn task_scope<F: Future>(home: &Path, task: &crate::task_store::TaskRow,
    future: F) -> F::Output {
    let mut source = source_for_task(home, task).await;
    if let Some(candidate) = &source {
        if !still_current(home, &task.assigned_to, candidate).await { source = None; }
    }
    scope(&task.assigned_to, source, future).await
}

pub(crate) async fn queue_scope<F: Future>(home: &Path, msg: &crate::message_queue::QueueMessage,
    future: F) -> F::Output {
    let mut source = load_receipt(home, "queue", &msg.id, &msg.target, queue_material(msg)).await;
    // The heartbeat lives in the agent crate and writes directly to SQLite.
    // A marker alone is not proof: compare its entire host-rendered wake-up
    // against the receipted task before accepting a scheduled assignment.
    if source.is_none() && msg.sender == crate::responsibility::HEARTBEAT_SENDER
        && msg.sender_agent.as_deref() == Some("heartbeat")
        && msg.origin_agent.as_deref() == Some("heartbeat") && msg.delegation_depth == 0 {
        if let Some(id) = crate::dispatcher::extract_heartbeat_task_id(&msg.payload) {
            let task_home = home.to_owned();
            let id = id.to_owned();
            let runtime = tokio::runtime::Handle::current();
            let task = tokio::task::spawn_blocking(move || runtime.block_on(async {
                crate::task_store::TaskStore::open(&task_home).ok()?.get_task(&id).await.ok().flatten()
            })).await.ok().flatten();
            if let Some(task) = task {
                if task.assigned_to == msg.target && task.on_behalf_of == msg.on_behalf_of
                    && (msg.payload == duduclaw_agent::heartbeat::task_pull_prompt(&task.id, &task.title, &task.priority)
                        || msg.payload == duduclaw_agent::heartbeat::task_stall_prompt(&task.id, &task.title)) {
                    source = source_for_task(home, &task).await;
                }
            }
        }
    }
    if let Some(candidate) = &source {
        if !still_current(home, &msg.target, candidate).await { source = None; }
    }
    scope(&msg.target, source, future).await
}

#[cfg(test)]
mod tests;
