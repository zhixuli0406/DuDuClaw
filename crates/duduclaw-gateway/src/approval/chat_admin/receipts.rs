//! Durable delivery receipts. Failure to read a receipt is never proof of delivery.

use rusqlite::{OptionalExtension, params};

use crate::approval::{ApprovalId, ApprovalStore, begin_live_write, commit_live_write, verify_live_io};

/// Times use RFC3339, matching the approvals table. purpose is reserved for
/// shared delivery infrastructure, isolated by rm143 / rm028 purpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Receipt {
    pub(crate) proof_id: Option<String>,
    pub(crate) card_id: String,
    pub(crate) approval_id: String,
    pub(crate) purpose: String,
    pub(crate) user_id: String,
    pub(crate) channel: String,
    pub(crate) account: String,
    pub(crate) principal: String,
    pub(crate) dm: String,
    pub(crate) message_id: Option<String>,
    pub(crate) digest: String,
    pub(crate) tier: String,
    pub(crate) valid_until: String,
    pub(crate) status: String,
    pub(crate) sent_at: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TerminalStatus {
    Consumed,
    Retired,
    Expired,
}

impl TerminalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Consumed => "consumed",
            Self::Retired => "retired",
            Self::Expired => "expired",
        }
    }
}

const COLUMNS: &str = "card_id, approval_id, purpose, user_id, channel, account, principal,
    dm, message_id, digest, tier, valid_until, status, sent_at, proof_id";

pub(crate) async fn by_card_id(store: &ApprovalStore, card_id: &str) -> Result<Option<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    conn.query_row(&format!("SELECT {COLUMNS} FROM chat_admin_cards WHERE card_id=?1 AND purpose='rm143'"),
        [card_id], from_row).optional().map_err(|e| format!("read chat-admin receipt: {e}"))
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Receipt> {
    Ok(Receipt {
        proof_id: row.get(14)?,
        card_id: row.get(0)?, approval_id: row.get(1)?, purpose: row.get(2)?,
        user_id: row.get(3)?, channel: row.get(4)?, account: row.get(5)?,
        principal: row.get(6)?, dm: row.get(7)?, message_id: row.get(8)?,
        digest: row.get(9)?, tier: row.get(10)?, valid_until: row.get(11)?,
        status: row.get(12)?, sent_at: row.get(13)?,
    })
}

pub(crate) fn matches_proof(receipt: &Receipt, proof: &duduclaw_auth::otp::ChatApprovalProof) -> bool {
    receipt.proof_id.as_deref().is_some_and(|id| !id.is_empty() && Some(id) == proof.proof_id.as_deref())
        && receipt.channel == proof.channel && receipt.account == proof.proof_account
        && receipt.principal == proof.channel_user_id && receipt.dm == proof.proof_dm
}

/// Called synchronously by both revoke endpoints after committing identity
/// revocation. A crash between databases is fail-closed via the proof id check;
/// the existing owner-card maintenance sweep also retires such orphaned cards.
/// Must run on a blocking thread (never across an async mutex guard).
pub(crate) fn retire_revoked_proofs(home: &std::path::Path, user: &str) -> Result<(), String> {
    #[cfg(not(windows))]
    if !duduclaw_core::private_sqlite::approvals_db_path(&home).try_exists().map_err(|e| e.to_string())? { return Ok(()); }
    #[cfg(windows)]
    if !duduclaw_core::private_sqlite::approval_store_status(home).exists()? { return Ok(()); }
    let db = crate::decision_notify::open_user_db_read_only(home)?.ok_or("identity unavailable")?;
    let proofs = db.approval_proofs(user)?;
    let store = ApprovalStore::open(home)?;
    let mut conn = store.conn.blocking_lock();
    let tx = begin_live_write(&mut conn)?;
    let cards = {
        let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
            WHERE user_id=?1 AND purpose='rm028' AND status='live'")).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([user], from_row).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    for receipt in cards {
        if !proofs.iter().any(|proof| matches_proof(&receipt, proof)) {
            tx.execute("UPDATE chat_admin_cards SET status='retired'
                WHERE card_id=?1 AND purpose='rm028' AND status='live'", [&receipt.card_id])
                .map_err(|e| e.to_string())?;
        }
    }
    commit_live_write(tx)
}

/// Only future delivery code may call this, after a successful channel send.
/// Identity/destination must come from the caller-verified proof, not payloads.
pub(crate) async fn insert(store: &ApprovalStore, receipt: &Receipt) -> Result<(), String> {
    if !matches!(receipt.purpose.as_str(), "rm143" | "rm028") || receipt.status != "live"
        || (receipt.purpose == "rm143" && !matches!(receipt.tier.as_str(), "T1" | "T2"))
        || uuid::Uuid::parse_str(&receipt.user_id).is_err()
        || super::ledger::parse_channel(&receipt.channel).is_err() {
        return Err("invalid chat-admin delivery receipt".into());
    }
    if receipt.purpose == "rm028" && (receipt.tier != "owner"
        || !matches!(receipt.channel.as_str(), "telegram" | "googlechat")
        || receipt.proof_id.as_deref().is_none_or(str::is_empty)
        || receipt.message_id.as_deref().is_none_or(str::is_empty)
        || uuid::Uuid::parse_str(&receipt.approval_id).ok().is_none_or(|id| id.to_string() != receipt.approval_id)) {
        return Err("invalid owner delivery receipt".into());
    }
    let mut conn = store.conn.lock().await;
    let tx = begin_live_write(&mut conn)?;
    tx.execute(
        &format!("INSERT INTO chat_admin_cards ({COLUMNS})
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"),
        params![receipt.card_id, receipt.approval_id, receipt.purpose, receipt.user_id,
            receipt.channel, receipt.account, receipt.principal, receipt.dm, receipt.message_id,
            receipt.digest, receipt.tier, receipt.valid_until, receipt.status, receipt.sent_at, receipt.proof_id],
    ).map_err(|e| format!("insert chat-admin receipt: {e}"))?;
    commit_live_write(tx)
}

/// Exact delivery coordinates; callers must still check purpose, status and proof.
pub(crate) async fn lookup_message(
    store: &ApprovalStore, channel: &str, account: &str, dm: &str, message_id: &str,
) -> Result<Option<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM chat_admin_cards
            WHERE channel = ?1 AND account = ?2 AND dm = ?3 AND message_id = ?4 AND purpose = 'rm143'"),
        params![channel, account, dm, message_id], from_row,
    ).optional().map_err(|e| format!("lookup chat-admin receipt: {e}"))
}

/// LINE has no message ID. Return all exact matches rather than arbitrarily
/// choosing between multiple deliveries; callers must disambiguate by proof/card.
pub(crate) async fn lookup_without_message_id(
    store: &ApprovalStore, approval_id: &ApprovalId, user_id: &str, dm: &str,
) -> Result<Vec<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE approval_id = ?1 AND user_id = ?2 AND dm = ?3 AND message_id IS NULL AND purpose = 'rm143'
        ORDER BY sent_at, card_id"))
        .map_err(|e| format!("prepare chat-admin receipt lookup: {e}"))?;
    let rows = stmt.query_map(params![approval_id.as_str(), user_id, dm], from_row)
        .map_err(|e| format!("lookup chat-admin receipts: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("read chat-admin receipts: {e}"))
}

pub(crate) async fn list_live(store: &ApprovalStore, approval_id: &ApprovalId) -> Result<Vec<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE approval_id = ?1 AND purpose = 'rm143' AND status = 'live' ORDER BY sent_at, card_id"))
        .map_err(|e| format!("prepare live chat-admin receipts: {e}"))?;
    let rows = stmt.query_map([approval_id.as_str()], from_row)
        .map_err(|e| format!("list live chat-admin receipts: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("read live chat-admin receipts: {e}"))
}

/// A delivered card stays in the receipt-bound route even after retirement.
pub(crate) async fn has_for_approval(store: &ApprovalStore, approval_id: &ApprovalId) -> Result<bool, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    conn.query_row("SELECT EXISTS(SELECT 1 FROM chat_admin_cards WHERE approval_id=?1 AND purpose='rm143')",
        [approval_id.as_str()], |r| r.get(0))
        .map_err(|e| format!("read chat-admin receipt ownership: {e}"))
}

/// Only RM-143 owns these maintenance edits; never sweep another purpose.
pub(crate) async fn list_all_live(store: &ApprovalStore) -> Result<Vec<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE purpose = 'rm143' AND status = 'live' ORDER BY sent_at, card_id"))
        .map_err(|e| format!("prepare live chat-admin card sweep: {e}"))?;
    let rows = stmt.query_map([], from_row)
        .map_err(|e| format!("list live chat-admin card sweep: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("read live chat-admin card sweep: {e}"))
}

/// Terminal transitions never revive a receipt. Successful approval decisions
/// use ledger::insert_and_consume instead, in the approval write transaction.
pub(crate) async fn mark(
    store: &ApprovalStore, card_id: &str, status: TerminalStatus,
) -> Result<bool, String> {
    let mut conn = store.conn.lock().await;
    let tx = begin_live_write(&mut conn)?;
    let n = tx.execute("UPDATE chat_admin_cards SET status = ?1 WHERE card_id = ?2 AND purpose = 'rm143' AND status = 'live'",
        params![status.as_str(), card_id])
        .map_err(|e| format!("mark chat-admin receipt: {e}"))?;
    commit_live_write(tx)?;
    Ok(n == 1)
}

/// Receipt existence remains authoritative after retirement and proof revocation.
pub(crate) async fn has_owner_for_approval(store: &ApprovalStore, id: &ApprovalId) -> Result<bool, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    conn.query_row("SELECT EXISTS(SELECT 1 FROM chat_admin_cards WHERE approval_id=?1 AND purpose='rm028')",
        [id.as_str()], |r| r.get(0)).map_err(|e| format!("read owner receipt ownership: {e}"))
}

/// RM-028 has its own exact-message lookup; never broaden RM-143 queries.
pub(crate) async fn lookup_owner_message(
    store: &ApprovalStore, channel: &str, account: &str, dm: &str, message: &str,
) -> Result<Option<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE purpose='rm028' AND channel=?1 AND account=?2 AND dm=?3 AND message_id=?4"))
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![channel, account, dm, message], from_row)
        .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    if rows.len() > 1 { return Err("ambiguous owner receipt".into()); }
    Ok(rows.into_iter().next())
}

/// State synchronization alone may enumerate RM-028 receipts. Decision and
/// feature-off queries above remain purpose-isolated.
pub(super) async fn live_owner_cards(store: &ApprovalStore) -> Result<Vec<Receipt>, String> {
    let conn = store.conn.lock().await;
    verify_live_io()?;
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE purpose='rm028' AND status='live' ORDER BY sent_at, card_id"))
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], from_row).map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

/// Claim elapsed edit windows and their retired cards in one transaction.
/// Includes rows expired by a late reply, which still need a provider rewrite.
pub(super) async fn expire_owner_edits(store: &ApprovalStore) -> Result<Vec<Receipt>, String> {
    let mut conn = store.conn.lock().await;
    let tx = begin_live_write(&mut conn)?;
    let cards = {
        let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM chat_admin_cards
            WHERE purpose='rm028' AND status='retired' AND card_id IN
            (SELECT card_id FROM owner_edit_replies WHERE status='expired'
                OR (status IN ('awaiting','claimed') AND deadline<=?1))"))
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([chrono::Utc::now().timestamp_millis()], from_row)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    for card in &cards {
        tx.execute("UPDATE owner_edit_replies SET status='expired' WHERE card_id=?1",
            [&card.card_id]).map_err(|e| e.to_string())?;
        tx.execute("UPDATE chat_admin_cards SET status='expired'
            WHERE card_id=?1 AND purpose='rm028' AND status='retired'",
            [&card.card_id]).map_err(|e| e.to_string())?;
    }
    commit_live_write(tx)?;
    Ok(cards)
}

pub(super) async fn mark_owner_sync(
    store: &ApprovalStore, card: &str, status: TerminalStatus,
    home: &std::path::Path, expected: &crate::approval::ApprovalRecord,
) -> Result<bool, String> {
    let mut conn = store.conn.lock().await;
    let tx = begin_live_write(&mut conn)?;
    let current = crate::approval::store::record_in_connection(&tx, &expected.id)?;
    if current.as_ref().is_none_or(|row|
        crate::approval::decision_digest_at(home, row) != crate::approval::decision_digest_at(home, expected)) {
        return Ok(false);
    }
    let n = tx.execute("UPDATE chat_admin_cards SET status=?1
        WHERE purpose='rm028' AND card_id=?2 AND status='live'",
        params![status.as_str(), card]).map_err(|e| e.to_string())?;
    commit_live_write(tx)?;
    Ok(n == 1)
}

pub(crate) async fn retire_owner(store: &ApprovalStore, card: &str) -> Result<bool, String> {
    let mut conn = store.conn.lock().await;
    let tx = begin_live_write(&mut conn)?;
    let n = tx.execute("UPDATE chat_admin_cards SET status='retired'
        WHERE purpose='rm028' AND card_id=?1 AND status='live'", [card]).map_err(|e| e.to_string())?;
    commit_live_write(tx)?;
    Ok(n == 1)
}

pub(crate) fn owner_in_connection(conn: &rusqlite::Connection, card: &str) -> Option<Receipt> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE card_id=?1 AND purpose='rm028'"), [card], from_row).ok()
}

/// Compare the entire trusted receipt again inside the decision transaction.
pub(in crate::approval) fn owner_matches(conn: &rusqlite::Connection, receipt: &Receipt) -> bool {
    conn.query_row(&format!("SELECT {COLUMNS} FROM chat_admin_cards
        WHERE card_id=?1 AND purpose='rm028'"), [&receipt.card_id], from_row)
        .is_ok_and(|stored| stored == *receipt)
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    #[tokio::test]
    async fn rm143_queries_ignore_rm028_receipts() {
        let store = ApprovalStore::open_in_memory().unwrap();
        let id = ApprovalId::new();
        let receipt = Receipt {
            proof_id: Some(uuid::Uuid::new_v4().to_string()),
            card_id:uuid::Uuid::new_v4().to_string(), approval_id:id.to_string(), purpose:"rm028".into(),
            user_id:uuid::Uuid::new_v4().to_string(), channel:"telegram".into(), account:"telegram".into(),
            principal:"123".into(), dm:"123".into(), message_id:Some("42".into()), digest:"digest".into(),
            tier:"owner".into(), valid_until:"2999-01-01T00:00:00Z".into(), status:"live".into(),
            sent_at:chrono::Utc::now().to_rfc3339(),
        };
        insert(&store, &receipt).await.unwrap();
        assert!(by_card_id(&store, &receipt.card_id).await.unwrap().is_none());
        assert!(lookup_message(&store, "telegram", "telegram", "123", "42").await.unwrap().is_none());
        assert!(lookup_without_message_id(&store, &id, &receipt.user_id, "123").await.unwrap().is_empty());
        assert!(list_live(&store, &id).await.unwrap().is_empty());
        assert!(list_all_live(&store).await.unwrap().is_empty());
        assert!(!has_for_approval(&store, &id).await.unwrap());
        assert!(has_owner_for_approval(&store, &id).await.unwrap());
        assert!(!mark(&store, &receipt.card_id, TerminalStatus::Retired).await.unwrap());
        let status: String = store.conn.lock().await.query_row("SELECT status FROM chat_admin_cards WHERE card_id=?1",
            [&receipt.card_id], |r| r.get(0)).unwrap();
        assert_eq!(status, "live");
        let mut invalid = receipt.clone();
        invalid.purpose = "other".into();
        assert!(insert(&store, &invalid).await.is_err());
        invalid.purpose = "rm028".into(); invalid.message_id = None;
        assert!(insert(&store, &invalid).await.is_err());
    }
}
