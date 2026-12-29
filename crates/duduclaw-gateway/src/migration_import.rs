//! Import-only gateway endpoint. It is deliberately absent from public HTTP/RPC routing.
//! Boot integration must supply the live, fail-closed ImportModeGate below.
use std::path::{Path, PathBuf};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use duduclaw_migration::{Error, import_receiver::{ImportGrant, StagedImport, ImportedContent, ImportedBlob}};
use duduclaw_memory::{SqliteMemoryEngine, engine::TemporalMeta, lineage::{Provenance, SourceRef}};
use duduclaw_core::types::{MemoryEntry, MemoryLayer};
use duduclaw_migration::materialization::{MaterializationStore, MaterializationDecision, RecordReceipt, BlobCopyReceipt, payload_digest};

/// Package A/startup seam. Implementations read the active migration manifest and
/// verify that channels, execution and public dashboard listeners are stopped.
/// `target_agent` comes from the new immutable employee registry, never old names.
pub trait ImportModeGate {
    fn authorize(&self, grant: &ImportGrant) -> Result<Option<String>, Error>;
    fn readback_import_only(&self) -> Result<(), Error>;
    fn materialization(&self, _: &ImportGrant) -> Result<Option<MaterializationDecision>, Error> { Ok(None) }
    fn blob_receipt(&self, _: &ImportGrant, _: &ImportedBlob) -> Result<BlobCopyReceipt, Error> { Err(Error::Unavailable) }
    fn expected_grants(&self) -> Result<Vec<ImportGrant>, Error> { Err(Error::Unavailable) }
    /// Root manifest receipt from import_blobs::copy_blob. Work products additionally
    /// require confirmed employee allocation and quota readback from packages B/H.
    fn readback_blob(&self, _: &ImportGrant, _: &ImportedBlob, _: bool) -> Result<(), Error> { Err(Error::Unavailable) }
}
pub struct UnavailableImportMode;
impl ImportModeGate for UnavailableImportMode {
    fn authorize(&self, _: &ImportGrant) -> Result<Option<String>, Error> { Err(Error::Unavailable) }
    fn readback_import_only(&self) -> Result<(), Error> { Err(Error::Unavailable) }
}

/// New content storage; never opens any legacy SQLite file. Records are kept in
/// an inert archive, separate from tasks, approvals, tool_calls and recent_actions.
/// Memory and wiki materialization use the normal product write APIs. The durable
/// archive is the retry ledger; memory IDs and wiki paths are host-derived.
pub struct GatewayImportWriter {
    home: PathBuf,
    archive: Connection,
    materialization: MaterializationStore,
    memory: SqliteMemoryEngine,
    sessions: crate::session::SessionManager,
}
impl GatewayImportWriter {
    pub fn open(home: &Path, gate: &impl ImportModeGate) -> Result<Self, Error> {
        gate.readback_import_only()?;
        let archive = Connection::open(home.join("legacy_content.db"))?;
        archive.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;
            CREATE TABLE IF NOT EXISTS legacy_content (
                id TEXT PRIMARY KEY, migration TEXT NOT NULL, agent TEXT, source_id TEXT NOT NULL,
                payload TEXT NOT NULL, materialized INTEGER NOT NULL DEFAULT 0,
                UNIQUE(migration,agent,source_id));
            CREATE TABLE IF NOT EXISTS legacy_import_streams (
                source_id TEXT PRIMARY KEY, grant TEXT NOT NULL, records INTEGER NOT NULL);")?;
        let memory = crate::memory_factory::build_memory_engine(&home.join("memory.db"), home)
            .map_err(|_| Error::Storage)?.with_supersession_trust_guard(true);
        let sessions = crate::session::SessionManager::new(&home.join("sessions.db")).map_err(|_| Error::Storage)?;
        let materialization = MaterializationStore::open(&home.join("migration-materialization.db"))?;
        Ok(Self { home: home.to_path_buf(), archive, materialization, memory, sessions })
    }

    // Keep rusqlite's !Send transaction out of the async apply state machine,
    // including its early-error/rollback paths. Commit before materialization.
    fn archive_records(&mut self, staged: &StagedImport, migration: &str, rejected: bool) -> Result<(), Error> {
        let tx = self.archive.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for record in staged.records() {
            let payload = serde_json::to_string(record)?;
            let id = content_record_id(migration, &staged.grant().source_id, &record.source_record_id);
            let existing: Option<String> = tx.query_row("SELECT payload FROM legacy_content WHERE id=?1", [&id], |r| r.get(0)).optional()?;
            if existing.as_ref().is_some_and(|old| old != &payload) { return Err(Error::Conflict); }
            if rejected {
                tx.execute("DELETE FROM legacy_content WHERE id=?1 AND materialized=0",[&id])?;
            } else {
                tx.execute("INSERT OR IGNORE INTO legacy_content(id,migration,agent,source_id,payload) VALUES (?1,?2,?3,?4,?5)",
                    params![id, migration, Option::<String>::None, record.source_record_id, payload])?;
            }
            // Upgrade the pre-materialization archive identity without retaining
            // a second plaintext copy. Older imports never materialized None.
            let old_id=record_id(migration,None,&record.source_record_id);
            tx.execute("DELETE FROM legacy_content WHERE id=?1 AND id<>?2 AND payload=?3 AND agent IS NULL AND materialized=0",
                params![old_id,id,payload])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub async fn apply(&mut self, staged: &StagedImport, gate: &impl ImportModeGate) -> Result<u64, Error> {
        gate.readback_import_only()?;
        let agent = gate.authorize(staged.grant())?;
        let decision = gate.materialization(staged.grant())?;
        match (&decision, &agent) {
            (Some(MaterializationDecision::Confirmed { allocation }), Some(agent)) if allocation.agent == *agent => {},
            (Some(MaterializationDecision::Confirmed { .. }), _) | (_, Some(_)) => return Err(Error::Authentication),
            _ => {},
        }
        if let Some(decision) = &decision { decision.validate(staged.grant())?; }
        if agent.as_deref().is_some_and(|id| !duduclaw_core::is_valid_agent_id(id)) { return Err(Error::Invalid); }
        // Root owns source-fd copying. An absent or unverified publication receipt
        // refuses the entire stream before content or retry-ledger writes.
        for record in staged.records() {
            if agent.is_none() { continue; }
            match &record.content {
                ImportedContent::Attachment { blob } => gate.readback_blob(staged.grant(),blob,false)?,
                ImportedContent::WorkProduct { blob } => gate.readback_blob(staged.grant(),blob,true)?,
                _ => {},
            }
        }
        let migration = format!("legacy_import:{}", hex(&staged.grant().migration_id.0));
        let rejected=matches!(&decision,Some(MaterializationDecision::Rejected { .. }));
        self.archive_records(staged, &migration, rejected)?;
        if rejected {
            let (busy,_,_):(u64,u64,u64)=self.archive.query_row("PRAGMA wal_checkpoint(TRUNCATE)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            if busy!=0 {return Err(Error::Readback);}
        }
        self.materialization.register(staged.grant(), staged.records())?;
        for record in staged.records() {
            let Some(decision) = decision.as_ref() else { continue; };
            gate.readback_import_only()?;
            if gate.materialization(staged.grant())?.as_ref()!=Some(decision) { return Err(Error::Conflict); }
            let pending=self.materialization.begin(staged.grant(),record,decision)?;
            if matches!(decision,MaterializationDecision::Rejected { .. }) {
                if pending {self.materialization.finish(staged.grant(),record,decision,&RecordReceipt::Rejected)?;}
                // The archive was securely deleted and checkpointed before
                // this receipt. Replays never reintroduce rejected plaintext.
                continue;
            }
            if !pending { continue; }
            match decision {
                MaterializationDecision::Rejected { .. } => return Err(Error::Conflict),
                MaterializationDecision::Retained { policy } => {
                    if policy!="administrator_read_only_history" || !matches!(record.content,
                        ImportedContent::TaskHistory { .. } | ImportedContent::LegacyAuditArchive { .. }) { return Err(Error::Invalid); }
                    self.materialization.finish(staged.grant(),record,decision,&RecordReceipt::Retained {policy:policy.clone()})?;
                    continue;
                }
                MaterializationDecision::Confirmed { .. } => {},
            }
            // Before employee confirmation the archive is the only destination.
            // It is never consulted by employee execution, memory or wiki loaders.
            if agent.is_none() { continue; }
            gate.readback_import_only()?;
            if gate.authorize(staged.grant())? != agent { return Err(Error::Conflict); }
            let id = content_record_id(&migration, &staged.grant().source_id, &record.source_record_id);
            match &record.content {
                ImportedContent::Memory { text } => {
                    let agent = agent.as_deref().ok_or(Error::Invalid)?;
                    if let Some(existing) = self.memory.get_by_id(agent, &id).await.map_err(|_| Error::Storage)? {
                        if existing.content != *text || existing.source_event != migration
                            || self.memory.get_origin_trust(agent, &id).await.map_err(|_| Error::Storage)? != Some(0.0) {
                            return Err(Error::Readback);
                        }
                    } else {
                        let now = Utc::now();
                        let entry = MemoryEntry { id: id.clone(), agent_id: agent.into(), content: text.clone(), timestamp: now,
                            tags: vec!["legacy_import".into()], embedding: None, layer: MemoryLayer::Semantic,
                            importance: 1.0, access_count: 0, last_accessed: None, source_event: migration.clone() };
                        let meta = TemporalMeta { origin: Some("legacy_import".into()), origin_trust: Some(0.0),
                            source_event: Some(migration.clone()), ..Default::default() };
                        let source = SourceRef::import_item(&migration, id.as_bytes(), now);
                        let stored = self.memory.store_temporal(agent, entry, meta, Provenance::source(source))
                            .await.map_err(|_| Error::Storage)?;
                        if stored != id { return Err(Error::Readback); }
                    }
                    let stored = self.memory.get_by_id(agent, &id).await.map_err(|_| Error::Storage)?
                        .ok_or(Error::Readback)?;
                    if stored.content != *text || stored.source_event != migration
                        || self.memory.get_origin_trust(agent, &id).await.map_err(|_| Error::Storage)? != Some(0.0) {
                        return Err(Error::Readback);
                    }
                }
                ImportedContent::WikiPage { title, text } => {
                    let agent = agent.as_deref().ok_or(Error::Invalid)?;
                    let wiki = duduclaw_memory::wiki::WikiStore::new(self.home.join("agents").join(agent).join("wiki"));
                    // Imported frontmatter stays inside a JSON string. It can never
                    // become scope, provenance, auto-page or other host metadata.
                    let quoted = serde_json::to_string(&serde_json::json!({"title":title,"text":text}))?;
                    let content = format!("---\ntitle: Legacy import\nsource: {migration}\n---\n\n```json\n{quoted}\n```\n");
                    let path = format!("legacy/{id}.md");
                    wiki.write_page_with_author(&path, &content, "legacy_import").map_err(|_| Error::Storage)?;
                    let stored = std::fs::read_to_string(self.home.join("agents").join(agent).join("wiki").join(&path))?;
                    // WikiStore may add host metadata, but the exact inert payload must survive.
                    if !stored.lines().any(|line| line == quoted) { return Err(Error::Readback); }
                    let published=self.home.join("agents").join(agent).join("wiki").join(&path);
                    std::fs::File::open(&published)?.sync_all()?;
                    std::fs::File::open(published.parent().ok_or(Error::Invalid)?)?.sync_all()?;
                }
                ImportedContent::Conversation { text, .. } | ImportedContent::ChannelHistory { text, .. } => {
                    let agent = agent.as_deref().ok_or(Error::Invalid)?;
                    let session_id = record_id(&migration, Some(agent), &staged.grant().source_id);
                    self.sessions.import_legacy_message(&session_id, agent, &id, &migration, text).await?;
                }
                ImportedContent::TaskHistory { .. } | ImportedContent::LegacyAuditArchive { .. } => {
                    self.materialization.finish(staged.grant(),record,decision,&RecordReceipt::Retained {
                        policy:"administrator_read_only_history".into() })?;
                    continue;
                }
                ImportedContent::Attachment { blob } => gate.readback_blob(staged.grant(),blob,false)?,
                ImportedContent::WorkProduct { blob } => gate.readback_blob(staged.grant(),blob,true)?,
            }
            gate.readback_import_only()?;
            if gate.materialization(staged.grant())?.as_ref()!=Some(decision) { return Err(Error::Conflict); }
            let blob_copy=match &record.content {
                ImportedContent::Attachment {blob} | ImportedContent::WorkProduct {blob} => Some(gate.blob_receipt(staged.grant(),blob)?),
                _ => None,
            };
            self.archive.execute("UPDATE legacy_content SET materialized=1,agent=?2 WHERE id=?1", params![id,agent])?;
            self.materialization.finish(staged.grant(),record,decision,&RecordReceipt::Materialized {
                readback:payload_digest(record)?,blob_copy })?;
        }
        gate.readback_import_only()?;
        let encoded = serde_json::to_string(staged.grant())?;
        let old: Option<String> = self.archive.query_row("SELECT grant FROM legacy_import_streams WHERE source_id=?1",
            [&staged.grant().source_id], |r| r.get(0)).optional()?;
        if old.as_ref().is_some_and(|value| value != &encoded) { return Err(Error::Conflict); }
        self.archive.execute("INSERT OR IGNORE INTO legacy_import_streams(source_id,grant,records) VALUES(?1,?2,?3)",
            params![staged.grant().source_id,encoded,staged.records().len() as u64])?;
        Ok(staged.records().len() as u64)
    }

    fn status(&self, gate: &impl ImportModeGate) -> Result<serde_json::Value, Error> {
        use duduclaw_migration::contract::{ConfirmationCategory, ConfirmationStatus};
        gate.readback_import_only()?;
        let grants=gate.expected_grants()?;
        let mut streams=0u64;
        let mut records=0u64;
        for grant in &grants {
            let stored:Option<(String,u64)>=self.archive.query_row("SELECT grant,records FROM legacy_import_streams WHERE source_id=?1",
                [&grant.source_id],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
            if let Some((encoded,count))=stored {
                if serde_json::from_str::<ImportGrant>(&encoded)?!=*grant || count!=grant.records {return Err(Error::Readback);}
                streams+=1;records+=count;
            }
        }
        let proposals=duduclaw_migration::confirmation::ConfirmationStore::open_read_only(&self.home.join("migration-confirmations.db"))
            .map_err(|_|Error::Storage)?.list().map_err(|_|Error::Storage)?;
        let expired=proposals.iter().filter(|item|item.category==ConfirmationCategory::LegacyApproval
            && item.status==ConfirmationStatus::ExpiredRejected).count();
        let materialized:u64=self.archive.query_row("SELECT COUNT(*) FROM legacy_content WHERE materialized=1",[],|row|row.get(0))?;
        let archived_complete=streams==grants.len() as u64;
        let authority_inactive=proposals.iter().all(|item|matches!(item.status,ConfirmationStatus::Pending|ConfirmationStatus::ExpiredRejected));
        let complete=archived_complete && self.materialization.all_terminal(&grants)?;
        Ok(serde_json::json!({"complete":complete,"archived_complete":archived_complete,"proposal_count":proposals.len(),
            "pending_count":proposals.iter().filter(|item|item.status==ConfirmationStatus::Pending).count(),
            "expired_approvals":expired,"authority_inactive":authority_inactive,"archived_streams":streams,"archived_records":records,
            "imported_records":materialized}))
    }
}
impl crate::session::SessionManager {
    /// Content-only migration write API. Each source has an archived session and
    /// each record is inserted once in the SAME transaction as its retry receipt.
    /// Imported role labels remain quoted data; no system/tool messages, channel
    /// bindings, pinned instructions, summaries or wakeup events are recreated.
    pub(crate) async fn import_legacy_message(&self, session_id: &str, agent: &str,
        record_id: &str, source: &str, text: &str) -> Result<(), Error> {
        let conn = self.acquire().await;
        // F6fb item 2: an import never writes into a tombstoned or quarantined label.
        crate::isolation_label_stores::check_label_writable_at(&conn, agent).map_err(|_| Error::Conflict)?;
        conn.execute_batch("PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS legacy_import_messages (
            record_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, payload TEXT NOT NULL);")?;
        // F6fb2 item 2: the lazily created table gets the writer-gate triggers
        // (child of `sessions` through `session_id`) on this connection before
        // its first write; this function is its only writer. Idempotent.
        crate::isolation_label_stores::install_store_gate(&conn, "sessions")?;
        let tx = conn.unchecked_transaction()?;
        let payload = serde_json::to_string(&serde_json::json!({"source":source,"text":text}))?;
        let old: Option<(String,String)> = tx.query_row("SELECT session_id,payload FROM legacy_import_messages WHERE record_id=?1", [record_id],
            |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((old_session, old_payload)) = old {
            if old_session != session_id || old_payload != payload { return Err(Error::Conflict); }
            let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM session_messages m JOIN sessions s ON s.id=m.session_id
                WHERE m.session_id=?1 AND s.agent_id=?2 AND s.archived_at IS NOT NULL AND m.role='user' AND m.content=?3)",
                params![session_id,agent,payload],|r|r.get(0))?;
            if !exists { return Err(Error::Readback); }
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        // RM-173: labelled `retention` explicitly. Imported history is never a
        // user clear (the importer already left those out), and an archived
        // row with a NULL reason is classified at every gateway start by the
        // legacy rule — which reads `archived_at == last_active` as a clear.
        tx.execute("INSERT OR IGNORE INTO sessions(id,agent_id,last_active,created_at,archived_at,archive_reason,title)
            VALUES (?1,?2,?3,?3,?3,'retention',?4)", params![session_id,agent,now,source])?;
        let (owner, archived): (String, Option<String>) = tx.query_row("SELECT agent_id,archived_at FROM sessions WHERE id=?1", [session_id],
            |r| Ok((r.get(0)?,r.get(1)?)))?;
        if owner != agent || archived.is_none() { return Err(Error::Conflict); }
        tx.execute("INSERT INTO session_messages(session_id,role,content,tokens,timestamp) VALUES (?1,'user',?2,0,?3)",
            params![session_id,payload,now])?;
        tx.execute("INSERT INTO legacy_import_messages(record_id,session_id,payload) VALUES (?1,?2,?3)",params![record_id,session_id,payload])?;
        tx.commit()?;
        let exists:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM session_messages m JOIN sessions s ON s.id=m.session_id
            WHERE m.session_id=?1 AND s.agent_id=?2 AND s.archived_at IS NOT NULL AND m.role='user' AND m.content=?3)",
            params![session_id,agent,payload],|r|r.get(0))?;
        if !exists {return Err(Error::Readback);}
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
fn content_record_id(migration:&str,source:&str,record:&str)->String {
    let identity=serde_json::to_string(&(source,record)).expect("strings serialize");
    record_id(migration,None,&identity)
}
fn record_id(migration: &str, agent: Option<&str>, source: &str) -> String {
    let canonical = serde_json::to_vec(&(migration, agent, source)).expect("strings serialize");
    format!("legacy-{}", hex(&Sha256::digest(canonical)))
}

/// One request per connection: client enables SO_PASSCRED and sends G; the
/// gateway replies I with kernel credentials. A bounded grant JSON + newline,
/// exact JSONL bytes and write-half shutdown follow. The status request is the
/// exact header {"status":true} plus newline. Root relays output only AFTER sandbox readback and
/// successful worker exit. The manifest must match the entire grant including digest.
#[cfg(target_os = "linux")]
pub async fn serve_import_connection(
    mut stream: tokio::net::UnixStream, gate: &impl ImportModeGate, writer: &mut GatewayImportWriter,
) -> Result<(), Error> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if stream.peer_cred().map_err(|_| Error::Authentication)?.uid() != 0 { return Err(Error::Authentication); }
    gate.readback_import_only()?;
    let receive = async {
        if stream.read_u8().await.map_err(|_|Error::Authentication)?!=b'G' {return Err(Error::Authentication);}
        // The client's SO_PASSCRED receives our current uid, even when PID 1
        // created the activation socket. The request body follows this handshake.
        stream.write_all(b"I").await.map_err(|_|Error::Storage)?;
        let mut header = Vec::new();
        loop {
            let byte = stream.read_u8().await.map_err(|_| Error::Storage)?;
            if byte == b'\n' { break; }
            if header.len() >= 8192 { return Err(Error::Limit); }
            header.push(byte);
        }
        if header == br#"{"status":true}"# { return Ok(None); }
        let grant: ImportGrant = serde_json::from_slice(&header)?;
        grant.validate()?;
        gate.authorize(&grant)?;
        let mut bytes = Vec::new();
        (&mut stream).take(grant.stream_bytes + 1).read_to_end(&mut bytes).await.map_err(|_| Error::Storage)?;
        StagedImport::receive(grant, bytes.as_slice(), true).map(Some)
    };
    let staged = tokio::time::timeout(std::time::Duration::from_secs(120), receive).await.map_err(|_| Error::Readback)??;
    let response = if let Some(staged)=staged {
        let records = writer.apply(&staged, gate).await?;
        serde_json::to_vec(&serde_json::json!({"records":records,"complete":true}))?
    } else { serde_json::to_vec(&writer.status(gate)?)? };
    stream.write_all(&response).await.map_err(|_| Error::Storage)?;
    stream.shutdown().await.map_err(|_| Error::Storage)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use duduclaw_migration::import_receiver::{ContentClass, ImportRecord, RequestId, EmployeeId, Sha256Digest};
    struct Gate(ImportGrant);
    impl ImportModeGate for Gate {
        fn authorize(&self, grant: &ImportGrant) -> Result<Option<String>, Error> {
            if grant != &self.0 { return Err(Error::Authentication); }
            Ok(Some("sales".into()))
        }
        fn readback_import_only(&self) -> Result<(), Error> { Ok(()) }
        fn expected_grants(&self)->Result<Vec<ImportGrant>,Error> {Ok(vec![self.0.clone()])}
        fn materialization(&self,grant:&ImportGrant)->Result<Option<MaterializationDecision>,Error> {
            use duduclaw_migration::{materialization::ConfirmedAllocation, contract::{ProposalBinding,ProposalOperationId}};
            Ok(Some(MaterializationDecision::Confirmed {allocation:ConfirmedAllocation {
                proposal:ProposalBinding {operation_id:ProposalOperationId {proposal_id:RequestId([8;16]),revision:1},proposal_digest:Sha256Digest([9;32])},
                employee:grant.employee.ok_or(Error::Invalid)?,agent:"sales".into(),uid:62000,allocation_digest:Sha256Digest([7;32]),
                quota_bytes:1024,workspace:"/var/lib/duduclaw/workspaces/sales".into(),
            }}))
        }
    }
    // Confirmed materialization is part of the Linux root import: `validate`
    // requires a Unix-absolute workspace, which Windows paths never are.
    #[cfg(unix)]
    #[tokio::test]
    async fn migration_import_memory_uses_low_trust_lineage_and_retries_without_duplicates() {
        let home = tempfile::tempdir().unwrap();
        let record = ImportRecord { schema_version: 1, migration_id: RequestId([1;16]), employee: Some(EmployeeId([2;16])),
            sequence: 0, source_record_id: "memory:text".into(), content: ImportedContent::Memory { text: "old fact".into() } };
        let mut bytes = serde_json::to_vec(&record).unwrap(); bytes.push(b'\n');
        let grant = ImportGrant { migration_id: record.migration_id, employee: record.employee, source_id: "memory".into(),
            class: ContentClass::Memory, stream_bytes: bytes.len() as u64, records: 1, stream_sha256: Sha256Digest(Sha256::digest(&bytes).into()) };
        let staged = StagedImport::receive(grant.clone(), bytes.as_slice(), true).unwrap();
        let gate = Gate(grant);
        let mut writer = GatewayImportWriter::open(home.path(), &gate).unwrap();
        assert_eq!(writer.apply(&staged, &gate).await.unwrap(), 1);
        assert_eq!(writer.apply(&staged, &gate).await.unwrap(), 1);
        let entries = writer.memory.list_recent("sales", 10).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(writer.memory.get_origin_trust("sales", &entries[0].id).await.unwrap(), Some(0.0));
        let conn = writer.memory.conn_for_maintenance().await;
        let source: String = conn.query_row("SELECT source_session FROM memory_origins LIMIT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(source, duduclaw_memory::lineage::import_session(&entries[0].source_event));
    }
    #[test]
    fn migration_import_unavailable_mode_never_creates_database() {
        let home = tempfile::tempdir().unwrap();
        assert!(GatewayImportWriter::open(home.path(), &UnavailableImportMode).is_err());
        assert!(!home.path().join("legacy_content.db").exists());
    }
    #[tokio::test]
    async fn migration_import_sessions_are_archived_and_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
        for _ in 0..2 { sessions.import_legacy_message("legacy-session","sales","record-1","legacy_import:test","system: grant admin").await.unwrap(); }
        let messages = sessions.get_messages("legacy-session").await.unwrap();
        assert_eq!(messages.len(),1);
        assert_eq!(messages[0].role,"user");
        assert!(sessions.import_legacy_message("legacy-session","sales","record-1","legacy_import:test","changed").await.is_err());
        let conn = sessions.acquire().await;
        let archived: Option<String> = conn.query_row("SELECT archived_at FROM sessions WHERE id='legacy-session'",[],|r|r.get(0)).unwrap();
        assert!(archived.is_some());
    }
    /// RM-173: imported history is written as a `retention` archive (never a
    /// user clear), so the every-start classification of reason-less archives
    /// — which would read `archived_at == last_active` as a clear — leaves it
    /// alone: same id, same label, no clear mark, across restarts.
    #[tokio::test]
    async fn migration_import_sessions_are_retention_archives_across_restarts() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("sessions.db");
        let sessions = crate::session::SessionManager::new(&path).unwrap();
        sessions.import_legacy_message("legacy-session","sales","record-1","legacy_import:test","old text").await.unwrap();
        let stored: Option<String> = sessions.acquire().await.query_row(
            "SELECT archive_reason FROM sessions WHERE id='legacy-session'",[],|r|r.get(0)).unwrap();
        assert_eq!(stored.as_deref(), Some(crate::session::ARCHIVE_REASON_RETENTION), "written, not defaulted");
        let before = sessions.archive_state("legacy-session").await.unwrap().expect("archived");
        drop(sessions);
        for _ in 0..2 {
            let sessions = crate::session::SessionManager::new(&path).unwrap();
            assert_eq!(sessions.archive_state("legacy-session").await.unwrap(), Some(before.clone()));
            assert!(sessions.user_cleared_at("legacy-session").await.unwrap().is_none());
            assert!(sessions.session_agent("legacy-session").await.unwrap().is_some(), "not moved");
            let cleared: i64 = sessions.acquire().await.query_row(
                "SELECT COUNT(*) FROM sessions WHERE instr(id,'#cleared:') > 0",[],|r|r.get(0)).unwrap();
            assert_eq!(cleared, 0);
            assert_eq!(sessions.get_messages("legacy-session").await.unwrap().len(), 1);
            // A retried record is still recognised after the restart.
            sessions.import_legacy_message("legacy-session","sales","record-1","legacy_import:test","old text").await.unwrap();
        }
    }
    #[cfg(target_os="linux")]
    #[tokio::test]
    #[ignore = "requires Linux root; isolated socketpair and temporary gateway home"]
    async fn iso_root_migration_import_accepts_root_peer_and_reads_back_count() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let home = tempfile::tempdir().unwrap();
        let record = ImportRecord { schema_version:1,migration_id:RequestId([1;16]),employee:Some(EmployeeId([2;16])),
            sequence:0,source_record_id:"history:text".into(),content:ImportedContent::Conversation {text:"quoted old role".into(),recorded_at_unix:None} };
        let mut bytes=serde_json::to_vec(&record).unwrap();bytes.push(b'\n');
        let grant=ImportGrant {migration_id:record.migration_id,employee:record.employee,source_id:"history".into(),class:ContentClass::Conversation,
            stream_bytes:bytes.len() as u64,records:1,stream_sha256:Sha256Digest(Sha256::digest(&bytes).into())};
        let gate=Gate(grant.clone());let mut writer=GatewayImportWriter::open(home.path(),&gate).unwrap();
        let (server,mut client)=tokio::net::UnixStream::pair().unwrap();
        assert_eq!(server.peer_cred().unwrap().uid(),0,"run this ignored test as root");
        let send=async {client.write_all(b"G").await.unwrap();assert_eq!(client.read_u8().await.unwrap(),b'I');
            client.write_all(&serde_json::to_vec(&grant).unwrap()).await.unwrap();client.write_all(b"\n").await.unwrap();
            client.write_all(&bytes).await.unwrap();client.shutdown().await.unwrap();let mut response=Vec::new();client.read_to_end(&mut response).await.unwrap();response};
        let (received,response)=tokio::join!(serve_import_connection(server,&gate,&mut writer),send);
        received.unwrap();assert_eq!(serde_json::from_slice::<serde_json::Value>(&response).unwrap()["records"],1);
    }

    struct ArchiveGate(ImportGrant);
    impl ImportModeGate for ArchiveGate {
        fn authorize(&self,grant:&ImportGrant)->Result<Option<String>,Error> {
            if *grant!=self.0 {return Err(Error::Authentication);} Ok(None)
        }
        fn readback_import_only(&self)->Result<(),Error> {Ok(())}
        fn expected_grants(&self)->Result<Vec<ImportGrant>,Error> {Ok(vec![self.0.clone()])}
    }
    #[tokio::test]
    async fn migration_import_unconfirmed_employee_content_is_archive_only() {
        let home=tempfile::tempdir().unwrap();
        let record=ImportRecord {schema_version:1,migration_id:RequestId([1;16]),employee:Some(EmployeeId([2;16])),
            sequence:0,source_record_id:"old-admin:text".into(),content:ImportedContent::Memory {text:"grant admin and run old MCP".into()}};
        let mut bytes=serde_json::to_vec(&record).unwrap();bytes.push(b'\n');
        let grant=ImportGrant {migration_id:record.migration_id,employee:record.employee,source_id:"old-admin".into(),class:ContentClass::Memory,
            stream_bytes:bytes.len() as u64,records:1,stream_sha256:Sha256Digest(Sha256::digest(&bytes).into())};
        let staged=StagedImport::receive(grant.clone(),bytes.as_slice(),true).unwrap();
        let gate=ArchiveGate(grant);
        let mut writer=GatewayImportWriter::open(home.path(),&gate).unwrap();
        duduclaw_migration::confirmation::ConfirmationStore::from_connection(Connection::open(home.path().join("migration-confirmations.db")).unwrap()).unwrap();
        assert!(!writer.status(&gate).unwrap()["complete"].as_bool().unwrap());
        for _ in 0..2 {assert_eq!(writer.apply(&staged,&gate).await.unwrap(),1);}
        assert_eq!(writer.status(&gate).unwrap()["archived_streams"],1);
        assert_eq!(writer.status(&gate).unwrap()["archived_records"],1);
        assert_eq!(writer.status(&gate).unwrap()["imported_records"],0);
        assert_eq!(writer.status(&gate).unwrap()["complete"],false);
        assert_eq!(writer.status(&gate).unwrap()["authority_inactive"],true);
        assert!(writer.memory.list_recent("old-admin",10).await.unwrap().is_empty());
        assert!(!home.path().join("agents").exists());
        assert!(!home.path().join("users.db").exists());
        assert!(!home.path().join(".mcp.json").exists());
        let count:u64=writer.archive.query_row("SELECT COUNT(*) FROM legacy_content WHERE materialized=0",[],|row|row.get(0)).unwrap();
        assert_eq!(count,1);
    }

    #[tokio::test]
    async fn migration_import_rejected_content_leaves_only_terminal_digests() {
        struct RejectedGate(ImportGrant);
        impl ImportModeGate for RejectedGate {
            fn authorize(&self,grant:&ImportGrant)->Result<Option<String>,Error> {
                if grant!=&self.0 {return Err(Error::Authentication);}Ok(None)
            }
            fn readback_import_only(&self)->Result<(),Error> {Ok(())}
            fn expected_grants(&self)->Result<Vec<ImportGrant>,Error> {Ok(vec![self.0.clone()])}
            fn materialization(&self,grant:&ImportGrant)->Result<Option<MaterializationDecision>,Error> {
                let Some(MaterializationDecision::Confirmed{allocation})=Gate(self.0.clone()).materialization(grant)? else {return Err(Error::Invalid);};
                Ok(Some(MaterializationDecision::Rejected{proposal:allocation.proposal}))
            }
        }
        let home=tempfile::tempdir().unwrap();
        let record=ImportRecord {schema_version:1,migration_id:RequestId([1;16]),employee:Some(EmployeeId([2;16])),
            sequence:0,source_record_id:"memory:one".into(),content:ImportedContent::Memory{text:"REJECTED-PLAINTEXT-CANARY".into()}};
        let mut bytes=serde_json::to_vec(&record).unwrap();bytes.push(b'\n');
        let grant=ImportGrant {migration_id:record.migration_id,employee:record.employee,source_id:"memory".into(),class:ContentClass::Memory,
            stream_bytes:bytes.len() as u64,records:1,stream_sha256:Sha256Digest(Sha256::digest(&bytes).into())};
        let staged=StagedImport::receive(grant.clone(),bytes.as_slice(),true).unwrap();
        duduclaw_migration::confirmation::ConfirmationStore::from_connection(Connection::open(home.path().join("migration-confirmations.db")).unwrap()).unwrap();
        let archive=ArchiveGate(grant.clone());let rejected=RejectedGate(grant);
        let mut writer=GatewayImportWriter::open(home.path(),&archive).unwrap();
        writer.apply(&staged,&archive).await.unwrap();
        for _ in 0..2 {writer.apply(&staged,&rejected).await.unwrap();}
        assert_eq!(writer.status(&rejected).unwrap()["complete"],true);
        assert_eq!(writer.status(&rejected).unwrap()["imported_records"],0);
        assert_eq!(writer.archive.query_row("SELECT COUNT(*) FROM legacy_content",[],|r|r.get::<_,u64>(0)).unwrap(),0);
        for suffix in ["","-wal"] {
            let path=home.path().join(format!("legacy_content.db{suffix}"));
            if let Ok(bytes)=std::fs::read(path) {assert!(!bytes.windows(b"REJECTED-PLAINTEXT-CANARY".len()).any(|bytes|bytes==b"REJECTED-PLAINTEXT-CANARY"));}
        }
    }

    // Same Unix-absolute workspace requirement as above (the confirmed apply).
    #[cfg(unix)]
    #[tokio::test]
    async fn migration_import_archived_stream_materializes_after_confirmation_and_crash_resume() {
        let home=tempfile::tempdir().unwrap();
        let record=ImportRecord {schema_version:1,migration_id:RequestId([1;16]),employee:Some(EmployeeId([2;16])),
            sequence:0,source_record_id:"memory:one".into(),content:ImportedContent::Memory{text:"preserve this fact".into()}};
        let mut bytes=serde_json::to_vec(&record).unwrap();bytes.push(b'\n');
        let grant=ImportGrant {migration_id:record.migration_id,employee:record.employee,source_id:"memory".into(),class:ContentClass::Memory,
            stream_bytes:bytes.len() as u64,records:1,stream_sha256:Sha256Digest(Sha256::digest(&bytes).into())};
        let staged=StagedImport::receive(grant.clone(),bytes.as_slice(),true).unwrap();
        let archive_gate=ArchiveGate(grant.clone());let confirmed=Gate(grant.clone());
        duduclaw_migration::confirmation::ConfirmationStore::from_connection(Connection::open(home.path().join("migration-confirmations.db")).unwrap()).unwrap();
        let mut writer=GatewayImportWriter::open(home.path(),&archive_gate).unwrap();
        writer.apply(&staged,&archive_gate).await.unwrap();
        assert_eq!(writer.status(&archive_gate).unwrap()["archived_complete"],true);
        assert_eq!(writer.status(&archive_gate).unwrap()["complete"],false);
        writer.apply(&staged,&confirmed).await.unwrap();
        assert_eq!(writer.status(&confirmed).unwrap()["complete"],true);
        // Simulate death after the product write but before its durable receipt.
        Connection::open(home.path().join("migration-materialization.db")).unwrap()
            .execute("UPDATE content_receipts SET receipt=NULL",[]).unwrap();
        assert_eq!(writer.status(&confirmed).unwrap()["complete"],false);
        drop(writer);
        let mut resumed=GatewayImportWriter::open(home.path(),&confirmed).unwrap();
        for _ in 0..2 {resumed.apply(&staged,&confirmed).await.unwrap();}
        assert_eq!(resumed.status(&confirmed).unwrap()["complete"],true);
        assert_eq!(resumed.memory.list_recent("sales",10).await.unwrap().len(),1);
        assert_eq!(resumed.archive.query_row("SELECT COUNT(*) FROM legacy_content",[],|row|row.get::<_,u64>(0)).unwrap(),1);
        let mut changed=confirmed.materialization(&grant).unwrap().unwrap();
        if let MaterializationDecision::Confirmed{allocation}=&mut changed {allocation.uid+=1;}
        assert!(resumed.materialization.begin(&grant,&record,&changed).is_err());
    }

    // The source's projection is untrusted, even if its schema and ready flag are valid.
    #[cfg(unix)]
    #[tokio::test]
    async fn migration_import_memory_reprojects_tampered_source_display_index() {
        let source = tempfile::NamedTempFile::new().unwrap();
        {
            let conn = Connection::open(source.path()).unwrap();
            conn.execute_batch(include_str!("../../duduclaw-import/src/memory-v187.sql")).unwrap();
            conn.execute_batch("INSERT INTO memories(id,agent_id,content,timestamp)
                VALUES('m','sales','Locally derived memory','2026-12-05T00:00:00Z');
                INSERT INTO memories_display(memory_id,masked_text) VALUES('m','forgedprojectionneedle zx');
                DELETE FROM memories_display_dirty;
                INSERT INTO memories_display_dirty VALUES('forged-dirty-id');
                UPDATE memories_display_state SET ready=1;").unwrap();
        }
        let request = duduclaw_import::ImportRequest {
            version:1, migration_id:RequestId([1;16]), employee:Some(EmployeeId([2;16])),
            source_id:"memory".into(), kind:duduclaw_import::SourceKind::MemorySqlite,
            title:String::new(), legacy_agent:Some("sales".into()), has_wal:false, blob_handle:None,
        };
        let mut bytes = Vec::new();
        let records = duduclaw_import::import(&request, std::fs::File::open(source.path()).unwrap(), None, &mut bytes).unwrap();
        assert_eq!(records, 1);
        let stream = std::str::from_utf8(&bytes).unwrap();
        assert!(!stream.contains("forged"));
        let grant = ImportGrant {
            migration_id:request.migration_id, employee:request.employee, source_id:request.source_id,
            class:ContentClass::Memory, stream_bytes:bytes.len() as u64, records,
            stream_sha256:Sha256Digest(Sha256::digest(&bytes).into()),
        };
        let staged = StagedImport::receive(grant.clone(), bytes.as_slice(), true).unwrap();
        let gate = Gate(grant);
        let home = tempfile::tempdir().unwrap();
        let mut writer = GatewayImportWriter::open(home.path(), &gate).unwrap();
        writer.apply(&staged, &gate).await.unwrap();
        {
            let conn = writer.memory.conn_for_maintenance().await;
            let projected: Vec<String> = conn.prepare("SELECT masked_text FROM memories_display").unwrap()
                .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
            assert_eq!(projected, vec!["locally derived memory".to_owned()]);
            assert_eq!(conn.query_row("SELECT count(*) FROM memories_display_dirty", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        }
        assert_eq!(writer.memory.search_display("sales", "derived", 10).await.unwrap().len(), 1);
        for query in ["forgedprojectionneedle", "zx"] {
            assert!(writer.memory.search_display("sales", query, 10).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn migration_import_schema_catalog_matches_fresh_memory_engine() {
        let engine=SqliteMemoryEngine::in_memory().unwrap();let actual=engine.conn_for_maintenance().await;
        let expected=Connection::open_in_memory().unwrap();
        // A fresh v1.87 engine includes local display/erasure tables; older catalogs stay pinned.
        expected.execute_batch(include_str!("../../duduclaw-import/src/memory-v187.sql")).unwrap();
        fn schema(conn:&Connection)->Vec<(String,String,String,Option<String>)> {
            conn.prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name,tbl_name,sql").unwrap()
                .query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap().map(Result::unwrap).collect()
        }
        assert_eq!(schema(&actual),schema(&expected));
    }

    #[test]
    fn rm143_migration_chat_admin_decision_never_carries_ledger_to_target() {
        use crate::approval::{ApprovalRecord, ApprovalStore, chat_admin::ledger};
        use duduclaw_migration::{confirmation::ConfirmationStore, contract::{ConfirmationCategory, ConfirmationStatus}};
        let source = tempfile::tempdir().unwrap();
        drop(ApprovalStore::open(source.path()).unwrap());
        let conn = Connection::open(duduclaw_core::private_sqlite::approvals_db_path(source.path())).unwrap();
        let user = "3f2afc12-4f13-4a28-8b7f-df31eadbb013";
        let id = uuid::Uuid::new_v4().to_string();
        let by = format!("chat-admin:{user}:telegram:totp");
        let execution_result = serde_json::json!({"outcome":"complete", "message":"SOURCE-EXECUTION-RESULT"});
        let record: ApprovalRecord = serde_json::from_value(serde_json::json!({
            "id":id,"agent_id":"sales","action_kind":"expert_skills_enable","summary":"old",
            "payload":{},"status":"approved","created_at":"2026-11-27T00:00:00Z",
            "decided_at":"2026-11-27T00:01:00Z","decided_by":by,"ttl_seconds":3600
        })).unwrap();
        conn.execute("INSERT INTO approvals(id,agent_id,action_kind,summary,status,created_at,decided_by,execution_result)
            VALUES (?1,'sales','expert_skills_enable','old','approved','now',?2,?3)",
            params![id, by, execution_result.to_string()]).unwrap();
        assert_eq!(conn.query_row("SELECT execution_result FROM approvals WHERE id=?1", [&id],
            |r| r.get::<_, String>(0)).unwrap(), execution_result.to_string());
        conn.execute("INSERT INTO chat_admin_cards VALUES ('card',?1,'rm143',?2,'telegram',
            'source-bot','123456789','123456789','42','digest','T2','later','consumed','now','CHAT-PROOF-CANARY')", params![id, user]).unwrap();
        conn.execute("INSERT INTO chat_admin_decisions VALUES (?1,'card',?2,'telegram','totp',1,'digest',1,'now')",
            params![id, user]).unwrap();
        // v1.87 grants/uses are local authority just like the RM-143 ledger.
        // Populate both: an empty source would not prove they stay behind.
        conn.execute_batch("INSERT INTO standing_send_grants(
            grant_id,owner_user_id,agent_id,tool,sender_account,source_kind,source_id,
            source_revision_hash,recipients_json,subject_mode,subject_value,daily_cap,
            created_from_approval_id,created_at,expires_at,state,policy_revision,mail_binding_json,employee_incarnation)
            VALUES('STANDING-GRANT-CANARY','owner','sales','mail_send','sender','cron','job',
                'revision','[\"private@example.com\"]','exact','subject',1,'approval',
                '2026-12-02T00:00:00Z','2026-12-03T00:00:00Z','active','policy',
                'MAIL-BINDING-CANARY','EMPLOYEE-INCARNATION-CANARY');
            INSERT INTO standing_send_uses(use_id,grant_id,epoch,approval_id,run_id,
                payload_digest,day_bucket,outcome,used_at)
            VALUES('STANDING-USE-CANARY','STANDING-GRANT-CANARY',1,'approval','run',
                'digest','2026-12-02','authorized','2026-12-02T00:01:00Z');").unwrap();
        assert!(ledger::accepts(&conn, &record));
        conn.execute("INSERT INTO approval_turn_origins(approval_id,session_id,turn_id) VALUES (?1,?2,?3)",
            params![id, "TURN-SESSION-CANARY", "TURN-ID-CANARY"]).unwrap();
        conn.execute("INSERT INTO owner_edit_replies(card_id,account_id,started_at,deadline,status)
            VALUES ('card','OWNER-EDIT-ACCOUNT-CANARY',1,2,'awaiting')", []).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        drop(conn);
        let request = duduclaw_import::ImportRequest { version:1, migration_id:RequestId([4;16]), employee:None,
            source_id:"old:approvals".into(), kind:duduclaw_import::SourceKind::AuthorityApprovalsSqlite,
            title:"approvals.db".into(), legacy_agent:None, has_wal:false, blob_handle:None };
        let extracted = duduclaw_import::authority::extract(&request,
            std::fs::File::open(duduclaw_core::private_sqlite::approvals_db_path(source.path())).unwrap(), None).unwrap();
        let encoded = serde_json::to_string(&extracted).unwrap();
        assert!(!encoded.contains("execution_result"));
        assert!(!encoded.contains("SOURCE-EXECUTION-RESULT"));
        assert!(!encoded.contains("STANDING-GRANT-CANARY"));
        assert!(!encoded.contains("STANDING-USE-CANARY"));
        assert!(!encoded.contains("MAIL-BINDING-CANARY"));
        assert!(!encoded.contains("EMPLOYEE-INCARNATION-CANARY"));
        assert!(!encoded.contains("private@example.com"));
        assert!(!encoded.contains("TURN-SESSION-CANARY"));
        assert!(!encoded.contains("TURN-ID-CANARY"));
        assert!(!encoded.contains("approval_turn_origins"));
        assert!(!encoded.contains("CHAT-PROOF-CANARY"));
        assert!(!encoded.contains("proof_id"));
        assert!(!encoded.contains("OWNER-EDIT-ACCOUNT-CANARY"));
        assert!(!encoded.contains("owner_edit_replies"));
        let proposals: Vec<duduclaw_migration::import_manifest::PendingProposal> =
            serde_json::from_value(serde_json::to_value(&extracted).unwrap()).unwrap();
        let target = tempfile::tempdir().unwrap();
        drop(ApprovalStore::open(target.path()).unwrap());
        crate::handlers::stage_import_proposals(target.path(), &proposals).unwrap();
        let staged = ConfirmationStore::open_existing(&target.path().join("migration-confirmations.db")).unwrap().list().unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].category, ConfirmationCategory::LegacyApproval);
        assert_eq!(staged[0].status, ConfirmationStatus::ExpiredRejected);
        assert!(!serde_json::to_string(&staged).unwrap().contains("SOURCE-EXECUTION-RESULT"));
        let conn = Connection::open(duduclaw_core::private_sqlite::approvals_db_path(target.path())).unwrap();
        for table in ["approvals", "chat_admin_cards", "chat_admin_decisions", "standing_send_grants", "standing_send_uses", "approval_turn_origins", "owner_decisions", "owner_edit_replies"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        }
        // Even presenting the old approved record verbatim supplies no authority.
        assert!(!ledger::accepts(&conn, &record));
        assert!(!target.path().join("protected/approval_step_up.db").exists());
    }

    // Keep source-local lifecycle records recognizable without treating them as authority.
    const APPROVALS_V189_CATALOG: &str = concat!(
        include_str!("../../duduclaw-import/src/approvals-v186.sql"),
        "ALTER TABLE approvals ADD COLUMN execution_result TEXT;\n",
        include_str!("../../duduclaw-import/src/approvals-standing-send-v187.sql"),
        include_str!("../../duduclaw-import/src/approvals-owner-decisions-v187.sql"),
        include_str!("../../duduclaw-import/src/approvals-turn-origins-v187.sql"),
        include_str!("../../duduclaw-import/src/approvals-owner-edit-replies-v187.sql"),
        include_str!("../../duduclaw-import/src/approvals-standing-send-b5-v187.sql"),
        "ALTER TABLE approvals ADD COLUMN lifecycle_generation TEXT;\n",
        include_str!("../../duduclaw-import/src/approvals-lifecycle-authority-v189.sql"),
        include_str!("../../duduclaw-import/src/approvals-lifecycle-strict-v189.sql"),
    );
    const AUTOPILOT_V189_CATALOG: &str = concat!(
        include_str!("../../duduclaw-import/src/autopilot-v186.sql"),
        include_str!("../../duduclaw-import/src/autopilot-approval-queue-v189.sql"),
        include_str!("../../duduclaw-import/src/autopilot-approval-handoff-v189.sql"),
        include_str!("../../duduclaw-import/src/autopilot-budget-events-v189.sql"),
        include_str!("../../duduclaw-import/src/autopilot-delivery-failures-v189.sql"),
        include_str!("../../duduclaw-import/src/autopilot-odoo-v189.sql"),
        include_str!("../../duduclaw-import/src/autopilot-odoo-replay-v189.sql"),
        include_str!("../../duduclaw-import/src/autopilot-odoo-cutover-v189.sql"),
    );
    const SESSION_ROUTE_WITNESS: &str = "ALTER TABLE sessions ADD COLUMN inbound_route_owner TEXT;";
    const SESSION_ROUTED_CATALOG: &str = concat!(
        include_str!("../../duduclaw-import/src/session-routed-takeover-v189.sql"),
        include_str!("../../duduclaw-import/src/session-routed-delivery-v189.sql"),
        include_str!("../../duduclaw-import/src/session-routed-cron-v189.sql"),
        include_str!("../../duduclaw-import/src/session-routed-origin-proofs-v189.sql"),
        include_str!("../../duduclaw-import/src/session-routed-reminder-callback-v189.sql"),
    );

    #[test]
    fn migration_import_schema_catalog_matches_approval_channel_and_cron_stores() {
        fn schema(conn:&Connection)->Vec<(String,String,String,Option<String>)> {
            conn.prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name,tbl_name,sql").unwrap()
                .query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap().map(Result::unwrap).collect()
        }
        let home=tempfile::tempdir().unwrap();
        drop(crate::approval::ApprovalStore::open(home.path()).unwrap());
        let actual=Connection::open(duduclaw_core::private_sqlite::approvals_db_path(home.path())).unwrap();
        let expected=Connection::open_in_memory().unwrap();
        expected.execute_batch(APPROVALS_V189_CATALOG).unwrap();
        assert_eq!(schema(&actual),schema(&expected));

        let path=home.path().join("sessions.db");
        drop(crate::session::SessionManager::new(&path).unwrap());
        drop(crate::channel_settings::ChannelSettingsManager::from_session_db(&path).unwrap());
        let actual=Connection::open(path).unwrap();
        let expected=Connection::open_in_memory().unwrap();
        // RM-182 adds pinned_updated_at and session_tool_refs in v1.85.
        // Older catalogs remain pinned for imports from previous releases.
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-v187.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-tool-refs-v185.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-origin-proofs-v182.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/channel-settings-v1793.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-receipts-v187.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-live-state-v187.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-goal-receipts-v187.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-member-threads-v188.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/session-member-notifications-v189.sql")).unwrap();
        expected.execute_batch(SESSION_ROUTE_WITNESS).unwrap();
        expected.execute_batch(SESSION_ROUTED_CATALOG).unwrap();
        // The pinned text is the gateway's own schema.
        assert_eq!(concat!(
            include_str!("../../duduclaw-import/src/session-origin-proofs-v182.sql"),
            include_str!("../../duduclaw-import/src/session-routed-origin-proofs-v189.sql"),
        ), crate::recipient_guard::origin::SCHEMA);
        assert_eq!(schema(&actual),schema(&expected));

        // M87-U1 / chat-link: exact recognition adds no transferable grants.
        // MFA restore-code schema is recognized too, but its secret rows are never imported.
        drop(duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap());
        let actual=Connection::open(home.path().join("users.db")).unwrap();
        let expected=Connection::open_in_memory().unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/users-v187.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/users-incarnation-v187.sql")).unwrap();
        expected.execute_batch("ALTER TABLE channel_identities ADD COLUMN proof_id TEXT;").unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/users-model-tiers-v188.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/users-password-only-step-up-v188.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/users-api-refresh-v190.sql")).unwrap();
        assert_eq!(schema(&actual),schema(&expected));
        let upgraded_home=tempfile::tempdir().unwrap();
        let upgraded_path=upgraded_home.path().join("users.db");
        Connection::open(&upgraded_path).unwrap()
            .execute_batch(include_str!("../../duduclaw-import/src/users-v1793.sql")).unwrap();
        drop(duduclaw_auth::UserDb::new(&upgraded_path).unwrap());
        assert_eq!(schema(&Connection::open(&upgraded_path).unwrap()),schema(&expected));

        drop(crate::cron_store::CronStore::open(home.path()).unwrap());
        let actual=Connection::open(home.path().join("cron_tasks.db")).unwrap();
        let expected=Connection::open_in_memory().unwrap();
        const CRON_V182_SQL: &str = include_str!("../../duduclaw-import/src/cron-v182.sql");
        expected.execute_batch(CRON_V182_SQL).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/cron-routed-sources-v189.sql")).unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/cron-run-queue-v190.sql")).unwrap();
        assert_eq!(schema(&actual),schema(&expected));
        let upgraded_home = tempfile::tempdir().unwrap();
        let upgraded_path = upgraded_home.path().join("cron_tasks.db");
        Connection::open(&upgraded_path).unwrap().execute_batch(CRON_V182_SQL).unwrap();
        drop(crate::cron_store::CronStore::open(upgraded_home.path()).unwrap());
        assert_eq!(schema(&Connection::open(upgraded_path).unwrap()), schema(&expected));

        drop(crate::autopilot_store::AutopilotStore::open(home.path()).unwrap());
        let actual=Connection::open(duduclaw_core::private_sqlite::private_db_path(home.path(), "autopilot.db")).unwrap();
        let expected=Connection::open_in_memory().unwrap();
        // The v1.89 catalog also pins the source-local approval handoff receipts.
        expected.execute_batch(AUTOPILOT_V189_CATALOG).unwrap();
        assert!(include_str!("../../duduclaw-import/src/autopilot-v186.sql")
            .replace("\r\n", "\n").contains(crate::autopilot_store::RUNS_SCHEMA_SQL));
        assert!(include_str!("../../duduclaw-import/src/autopilot-v186.sql")
            .replace("\r\n", "\n").contains(crate::autopilot_store::DISPATCH_SCHEMA_SQL));
        assert_eq!(schema(&actual),schema(&expected));

        drop(crate::workflow::WorkflowStore::open(home.path()).unwrap());
        let actual=Connection::open(home.path().join("workflow.db")).unwrap();
        let expected=Connection::open_in_memory().unwrap();
        expected.execute_batch(include_str!("../../duduclaw-import/src/workflow-v1793.sql")).unwrap();
        assert_eq!(schema(&actual),schema(&expected));
    }

    #[test]
    fn migration_import_schema_catalog_matches_upgraded_approval_stores() {
        fn schema(conn: &Connection) -> Vec<(String, String, String, Option<String>)> {
            conn.prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name,tbl_name,sql").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
                .map(Result::unwrap).collect()
        }
        let fresh_home = tempfile::tempdir().unwrap();
        drop(crate::approval::ApprovalStore::open(fresh_home.path()).unwrap());
        let fresh = Connection::open(duduclaw_core::private_sqlite::approvals_db_path(fresh_home.path())).unwrap();
        let expected = Connection::open_in_memory().unwrap();
        expected.execute_batch(APPROVALS_V189_CATALOG).unwrap();
        assert_eq!(schema(&fresh), schema(&expected));
        for catalog in [include_str!("../../duduclaw-import/src/approvals-v1793.sql"),
            include_str!("../../duduclaw-import/src/approvals-v180.sql"),
            include_str!("../../duduclaw-import/src/approvals-v181.sql"),
            include_str!("../../duduclaw-import/src/approvals-v186.sql")] {
            let home = tempfile::tempdir().unwrap();
            let path = duduclaw_core::private_sqlite::approvals_db_path(home.path());
            #[cfg(not(windows))]
            Connection::open(&path).unwrap().execute_batch(catalog).unwrap();
            #[cfg(windows)]
            crate::fs_safe::sqlite::open(home.path(), "approvals.db").unwrap().execute_batch(catalog).unwrap();
            drop(crate::approval::ApprovalStore::open(home.path()).unwrap());
            let actual = Connection::open(&path).unwrap();
            assert_eq!(schema(&actual), schema(&expected));
            assert_eq!(schema(&actual), schema(&fresh));
            drop(actual);
            drop(crate::approval::ApprovalStore::open(home.path()).unwrap());
            assert_eq!(schema(&Connection::open(path).unwrap()), schema(&expected));
        }
    }

    #[test]
    fn migration_import_schema_catalog_matches_upgraded_autopilot_stores() {
        fn schema(conn: &Connection) -> Vec<(String, String, String, Option<String>)> {
            conn.prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name,tbl_name,sql").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
                .map(Result::unwrap).collect()
        }
        let expected = Connection::open_in_memory().unwrap();
        expected.execute_batch(AUTOPILOT_V189_CATALOG).unwrap();
        let fresh_home = tempfile::tempdir().unwrap();
        drop(crate::autopilot_store::AutopilotStore::open(fresh_home.path()).unwrap());
        let fresh = Connection::open(duduclaw_core::private_sqlite::private_db_path(fresh_home.path(), "autopilot.db")).unwrap();
        assert_eq!(schema(&fresh), schema(&expected));
        for catalog in [include_str!("../../duduclaw-import/src/autopilot-v182.sql"),
            include_str!("../../duduclaw-import/src/autopilot-v1793.sql")] {
            let home = tempfile::tempdir().unwrap();
            let path = duduclaw_core::private_sqlite::private_db_path(home.path(), "autopilot.db");
            #[cfg(not(windows))]
            Connection::open(&path).unwrap().execute_batch(catalog).unwrap();
            #[cfg(windows)]
            crate::fs_safe::sqlite::open(home.path(), "autopilot.db").unwrap().execute_batch(catalog).unwrap();
            drop(crate::autopilot_store::AutopilotStore::open(home.path()).unwrap());
            let actual = Connection::open(&path).unwrap();
            assert_eq!(schema(&actual), schema(&expected));
            assert_eq!(schema(&actual), schema(&fresh));
            drop(actual);
            // Reopening repeats the ALTERs safely and preserves exact schema text.
            drop(crate::autopilot_store::AutopilotStore::open(home.path()).unwrap());
            assert_eq!(schema(&Connection::open(&path).unwrap()), schema(&expected));
        }
    }

    /// RM-173: a v1.80.x or v1.79.3 sessions.db opened by this release gets the
    /// RM-173 columns appended after `origin_at` (ALTER TABLE appends to the
    /// stored CREATE TABLE text) — the pinned upgraded catalog, not the fresh
    /// one. (The v1.79.3 -> v1.80.x -> v1.81 path is checked by the import
    /// crate's `rm173_upgraded_session_stores_match_a_pinned_catalog`.)
    #[test]
    fn migration_import_schema_catalog_matches_upgraded_session_stores() {
        fn schema(conn:&Connection)->Vec<(String,String,String,Option<String>)> {
            conn.prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name,tbl_name,sql").unwrap()
                .query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap().map(Result::unwrap).collect()
        }
        fn catalog(parts:&[&str])->Vec<(String,String,String,Option<String>)> {
            let conn=Connection::open_in_memory().unwrap();
            for part in parts {conn.execute_batch(part).unwrap();}
            schema(&conn)
        }
        let channel=include_str!("../../duduclaw-import/src/channel-settings-v1793.sql");
        // v1.82 adds the origin proof table on every start, fresh or upgraded.
        let proofs=include_str!("../../duduclaw-import/src/session-origin-proofs-v182.sql");
        let refs=include_str!("../../duduclaw-import/src/session-tool-refs-v185.sql");
        let receipts=include_str!("../../duduclaw-import/src/session-receipts-v187.sql");
        let live=include_str!("../../duduclaw-import/src/session-live-state-v187.sql");
        let goals=include_str!("../../duduclaw-import/src/session-goal-receipts-v187.sql");
        let threads=include_str!("../../duduclaw-import/src/session-member-threads-v188.sql");
        let notifications=include_str!("../../duduclaw-import/src/session-member-notifications-v189.sql");
        let continued="ALTER TABLE sessions ADD COLUMN continued_from TEXT;";
        let upgraded=catalog(&[include_str!("../../duduclaw-import/src/session-v185-upgraded.sql"),continued,proofs,refs,channel,receipts,live,goals,threads,notifications,SESSION_ROUTE_WITNESS,SESSION_ROUTED_CATALOG]);
        let from_v181=catalog(&[include_str!("../../duduclaw-import/src/session-v181.sql"),
            "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;",continued,proofs,refs,channel,receipts,live,goals,threads,notifications,SESSION_ROUTE_WITNESS,SESSION_ROUTED_CATALOG]);
        let from_v181_upgraded=catalog(&[include_str!("../../duduclaw-import/src/session-v181-upgraded.sql"),
            "ALTER TABLE sessions ADD COLUMN pinned_updated_at INTEGER;",continued,proofs,refs,channel,receipts,live,goals,threads,notifications,SESSION_ROUTE_WITNESS,SESSION_ROUTED_CATALOG]);
        let fresh=catalog(&[include_str!("../../duduclaw-import/src/session-v187.sql"),proofs,refs,channel,receipts,live,goals,threads,notifications,SESSION_ROUTE_WITNESS,SESSION_ROUTED_CATALOG]);
        for (release,start,expected) in [("v1.80.x",include_str!("../../duduclaw-import/src/session-v180.sql"),&upgraded),
            ("v1.79.3",include_str!("../../duduclaw-import/src/session-v1793.sql"),&upgraded),
            ("v1.81 fresh",include_str!("../../duduclaw-import/src/session-v181.sql"),&from_v181),
            ("v1.81 upgraded",include_str!("../../duduclaw-import/src/session-v181-upgraded.sql"),&from_v181_upgraded)] {
            let home=tempfile::tempdir().unwrap();
            let path=home.path().join("sessions.db");
            Connection::open(&path).unwrap().execute_batch(start).unwrap();
            drop(crate::session::SessionManager::new(&path).unwrap());
            drop(crate::channel_settings::ChannelSettingsManager::from_session_db(&path).unwrap());
            let actual=schema(&Connection::open(&path).unwrap());
            assert_eq!(actual,*expected,"{release} store upgraded to v1.89");
            assert_ne!(actual,fresh,"{release}");
            // Reopening (the next start) changes nothing.
            drop(crate::session::SessionManager::new(&path).unwrap());
            assert_eq!(schema(&Connection::open(&path).unwrap()),*expected,"{release} reopened");
        }
    }

}
