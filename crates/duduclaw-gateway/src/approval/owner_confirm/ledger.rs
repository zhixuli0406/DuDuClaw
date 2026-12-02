//! Owner markers are never authority without matching transactional evidence.
use std::{fmt, path::Path, str::FromStr};
use rusqlite::{Connection, params};
use serde_json::Value;
use super::{OwnerProof, eligible::eligible_in_connection};
use crate::approval::{ApprovalId, ApprovalRecord, ApprovalStatus, decision_digest_at, payload_hash};

const REFUSED: &str = "沒有權限決定這張卡，或確認資格已變更。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface { Web, Telegram, Googlechat }
impl Surface {
    pub(crate) fn as_str(self) -> &'static str {
        match self { Self::Web => "web", Self::Telegram => "telegram", Self::Googlechat => "googlechat" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecidedBy { user_id: String, surface: Surface }
impl DecidedBy {
    pub(crate) fn user_id(&self) -> &str { &self.user_id }
    pub(crate) fn surface(&self) -> Surface { self.surface }
}
impl FromStr for DecidedBy {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let parts: Vec<_> = value.split(':').collect();
        let ["owner", user_id, surface] = parts.as_slice() else { return Err("invalid owner marker"); };
        uuid::Uuid::parse_str(user_id).map_err(|_| "invalid owner user id")?;
        let surface = match *surface {
            "web" => Surface::Web, "telegram" => Surface::Telegram, "googlechat" => Surface::Googlechat,
            _ => return Err("invalid owner surface"),
        };
        Ok(Self { user_id: (*user_id).to_owned(), surface })
    }
}
impl fmt::Display for DecidedBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "owner:{}:{}", self.user_id, self.surface.as_str())
    }
}

/// Issued by the JWT path or the verified receipt-bound channel handler only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WebDecision {
    approval_id: String,
    digest: String,
    approve: bool,
    credential_epoch: u64,
    session: String,
    edit_note: Option<String>,
    receipt: Option<super::super::chat_admin::receipts::Receipt>,
    edit_reply: bool,
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;").replace('\'', "&#39;")
}

impl OwnerProof {
    pub(crate) fn for_web_decision(mut self, rec: &ApprovalRecord, ctx: &duduclaw_auth::UserContext,
        approve: bool, digest: Option<&str>, edit_note: Option<&str>,
    ) -> Result<Self, String> {
        if ctx.user_id != self.user_id() || ctx.user_id == "system" || ctx.member_key_id.is_some()
            || ctx.must_change_password { return Err(REFUSED.into()); }
        let session = crate::google_personal::session_for(&ctx.user_id).map_err(|_| REFUSED)?;
        if approve && digest.is_none() { return Err("approve requires expected_digest".into()); }
        if let Some(digest) = digest {
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return Err("expected_digest must be a lowercase SHA-256 hex digest".into());
            }
        }
        let edit_note = match edit_note {
            Some(note) if !approve && !note.trim().is_empty() && note.chars().count() <= 500 => Some(duduclaw_core::prepared_prompt::PreparedPrompt::data(note).to_string()),
            Some(_) => return Err("edit_note requires a denial and 1–500 characters".into()),
            None => None,
        };
        // Denials also bind the snapshot that was authorized, even when the
        // caller did not supply an optimistic digest.
        self.decision = Some(WebDecision { approval_id: rec.id.to_string(),
            digest: digest.map(str::to_owned).unwrap_or_else(|| crate::approval::decision_digest(rec)),
            approve, credential_epoch: ctx.credential_epoch, session, edit_note, receipt: None, edit_reply: false });
        Ok(self)
    }
    pub(super) fn for_channel_decision(mut self, rec: &ApprovalRecord,
        receipt: &super::super::chat_admin::receipts::Receipt, approve: bool,
    ) -> Result<Self, String> {
        if receipt.user_id != self.user_id() || receipt.approval_id != rec.id.as_str()
            || receipt.purpose != "rm028" || receipt.tier != "owner"
            || !matches!(receipt.channel.as_str(), "telegram" | "googlechat") {
            return Err(REFUSED.into());
        }
        self.decision = Some(WebDecision { approval_id:rec.id.to_string(), digest:receipt.digest.clone(),
            approve, credential_epoch:0, session:String::new(), edit_note:None, receipt:Some(receipt.clone()), edit_reply:false });
        Ok(self)
    }
    pub(super) fn for_channel_edit(self, rec: &ApprovalRecord,
        receipt: &super::super::chat_admin::receipts::Receipt, note: Option<&str>,
    ) -> Result<Self, String> {
        let mut proof = self.for_channel_decision(rec, receipt, false)?;
        let decision = proof.decision.as_mut().ok_or(REFUSED)?;
        decision.edit_reply = true;
        decision.edit_note = note.map(super::edit_reply::comment_answer).transpose()?;
        Ok(proof)
    }
    pub(crate) fn surface(&self) -> &str {
        self.decision.as_ref().and_then(|d| d.receipt.as_ref()).map_or("web", |r| r.channel.as_str())
    }
    pub(crate) fn expected_digest(&self) -> Option<(String, String)> {
        self.decision.as_ref().map(|d| (d.approval_id.clone(), d.digest.clone()))
    }
    pub(crate) fn decided_by(&self) -> Result<String, String> {
        self.decision.as_ref().ok_or(REFUSED)?;
        let marker = format!("owner:{}:{}", self.user_id(), self.surface());
        marker.parse::<DecidedBy>().map_err(str::to_owned)?;
        Ok(marker)
    }
    pub(crate) fn answer(&self) -> Option<Value> {
        self.decision.as_ref()?.edit_note.as_ref().map(|note| Value::String(note.clone()))
    }
}

fn validate_proof(home: &Path, rec: &ApprovalRecord, proof: &OwnerProof, approve: bool,
    fresh: Option<OwnerProof>,
) -> Result<(), String> {
    let fresh = fresh.ok_or(REFUSED)?;
    let d = proof.decision.as_ref().ok_or(REFUSED)?;
    if fresh.user_id() != proof.user_id() || fresh.category() != proof.category()
        || d.approval_id != rec.id.as_str() || approve != d.approve || (approve && d.edit_note.is_some()) {
        return Err(REFUSED.into());
    }
    if let Some(receipt) = &d.receipt {
        if receipt.status != (if d.edit_reply { "retired" } else { "live" })
            || (d.edit_reply && approve) || receipt.user_id != proof.user_id()
            || receipt.approval_id != rec.id.as_str() || receipt.digest != d.digest
            || !chrono::DateTime::parse_from_rfc3339(&receipt.valid_until)
                .is_ok_and(|at| at > chrono::Utc::now())
            || !super::deliver::receipt_identity(home, rec, receipt) { return Err(REFUSED.into()); }
    } else {
        if crate::google_personal::session_for(proof.user_id()).ok().as_deref() != Some(d.session.as_str()) {
            return Err(REFUSED.into());
        }
        let db = crate::decision_notify::open_user_db_read_only(home).map_err(|_| REFUSED)?.ok_or(REFUSED)?;
        let live = db.live_user_context(proof.user_id()).map_err(|_| REFUSED)?.ok_or(REFUSED)?;
        if live.must_change_password || live.credential_epoch != d.credential_epoch { return Err(REFUSED.into()); }
    }
    // State is checked by the service; the snapshot is checked at both reads.
    if rec.status == ApprovalStatus::Pending && (rec.answer.is_some() || d.digest != decision_digest_at(home, rec)) {
        return Err("approval digest mismatch; refetch the approval before deciding".into());
    }
    Ok(())
}

pub(in crate::approval) fn validate_decision(home: &Path, rec: &ApprovalRecord, proof: &OwnerProof,
    approve: bool,
) -> Result<(), String> {
    validate_proof(home, rec, proof, approve, super::eligible(home, rec))
}

pub(in crate::approval) fn validate_in_transaction(home: &Path, conn: &Connection,
    rec: &ApprovalRecord, proof: &OwnerProof, approve: bool,
) -> Result<(), String> {
    validate_proof(home, rec, proof, approve, eligible_in_connection(home, conn, rec))?;
    // Starting an edit permanently fences approval of this old card, including
    // a simultaneous web decision. A revised payload needs a fresh card.
    if approve && conn.query_row("SELECT EXISTS(SELECT 1 FROM owner_edit_replies e
        JOIN chat_admin_cards c ON c.card_id=e.card_id WHERE c.purpose='rm028' AND c.approval_id=?1)",
        [rec.id.as_str()], |r| r.get::<_, bool>(0)).map_err(|_| REFUSED)? {
        return Err(REFUSED.into());
    }
    if proof.decision.as_ref().and_then(|d| d.receipt.as_ref())
        .is_some_and(|r| !super::super::chat_admin::receipts::owner_matches(conn, r)) {
        return Err(REFUSED.into());
    }
    if let Some(d) = &proof.decision {
        if d.edit_reply && d.receipt.as_ref().is_none_or(|r|
            !super::edit_reply::claimed_in_connection(conn, &r.card_id)) {
            return Err(REFUSED.into());
        }
    }
    Ok(())
}

pub(in crate::approval) fn insert(tx: &rusqlite::Transaction<'_>, id: &ApprovalId, approve: bool,
    proof: &OwnerProof, answer: Option<&Value>, decided_at: &str,
) -> Result<(), String> {
    let d = proof.decision.as_ref().ok_or(REFUSED)?;
    if d.approval_id != id.as_str() || approve != d.approve || answer != proof.answer().as_ref() { return Err(REFUSED.into()); }
    tx.execute("INSERT INTO owner_decisions
        (approval_id,user_id,surface,card_id,digest,approve,edit_note_digest,decided_at)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id.as_str(), proof.user_id(), proof.surface(), d.receipt.as_ref().map(|r| &r.card_id),
            d.digest, approve, answer.map(payload_hash), decided_at])
        .map_err(|e| format!("insert owner decision: {e}"))?;
    if let Some(receipt) = &d.receipt {
        if !super::super::chat_admin::receipts::owner_matches(tx, receipt) { return Err(REFUSED.into()); }
        let n = tx.execute("UPDATE chat_admin_cards SET status='consumed'
            WHERE card_id=?1 AND purpose='rm028' AND status=?2",
            params![receipt.card_id, if d.edit_reply { "retired" } else { "live" }])
            .map_err(|e| e.to_string())?;
        if n != 1 { return Err(REFUSED.into()); }
        if d.edit_reply {
            let n = tx.execute("UPDATE owner_edit_replies SET status='finished'
                WHERE card_id=?1 AND status='claimed'", [&receipt.card_id]).map_err(|e| e.to_string())?;
            if n != 1 { return Err(REFUSED.into()); }
        }
    }
    Ok(())
}

/// Called by a consumer inside its existing approvals.db transaction, before
/// single-use consumption. Never opens or migrates a second approval store.
pub(crate) fn accepts(conn: &Connection, rec: &ApprovalRecord) -> bool {
    if crate::approval::verify_live_io().is_err()
        || rec.expires_at().is_none_or(|expires| chrono::Utc::now() >= expires) { return false; }
    let Some(home) = conn.path().filter(|p| !p.is_empty()).map(Path::new).and_then(Path::parent) else { return false; };
    let Some(by) = rec.decided_by.as_deref().and_then(|s| s.parse::<DecidedBy>().ok()) else { return false; };
    let approve = match rec.status {
        ApprovalStatus::Approved => true, ApprovalStatus::Denied => false, _ => return false,
    };
    if eligible_in_connection(home, conn, rec).is_none_or(|p| p.user_id() != by.user_id) { return false; }
    let mut pending = rec.clone();
    pending.status = ApprovalStatus::Pending;
    pending.answer = None;
    pending.decided_by = None;
    pending.decided_at = None;
    let digest = decision_digest_at(home, &pending);
    conn.query_row("SELECT user_id,surface,card_id,digest,approve,edit_note_digest,decided_at
        FROM owner_decisions WHERE approval_id=?1", [rec.id.as_str()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?, row.get::<_, i64>(4)?, row.get::<_, Option<String>>(5)?,
            row.get::<_, String>(6)?))
    }).is_ok_and(|(user, surface, card, saved_digest, approved, note, at)| {
        let receipt_matches = match by.surface {
            Surface::Web => card.is_none(),
            Surface::Telegram | Surface::Googlechat => card.as_ref().is_some_and(|card| {
                super::super::chat_admin::receipts::owner_in_connection(conn, card).is_some_and(|receipt|
                    receipt.approval_id == rec.id.as_str() && receipt.user_id == user
                    && receipt.channel == surface && receipt.digest == saved_digest && receipt.status == "consumed"
                    && receipt.tier == "owner"
                    && chrono::DateTime::parse_from_rfc3339(&receipt.valid_until).is_ok_and(|at| at > chrono::Utc::now())
                    && super::deliver::receipt_identity(home, rec, &receipt))
            }),
        };
        user == by.user_id && surface == by.surface.as_str() && receipt_matches
            && saved_digest == digest && approved == i64::from(approve)
            && note == rec.answer.as_ref().map(payload_hash)
            && (!approve || rec.answer.is_none())
            && rec.decided_at.as_deref() == Some(at.as_str())
    })
}
