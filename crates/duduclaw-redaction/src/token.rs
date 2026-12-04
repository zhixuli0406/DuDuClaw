//! Redaction token type — `<REDACT:CATEGORY:HASH32>`.
//!
//! The token format is intentionally LLM-friendly:
//! - bracketed (`<` / `>`) so models tend not to truncate or paraphrase
//! - the category survives in plain text so the model retains type context
//!   ("this is an email address")
//! - the 32-hex hash carries 128 bits of session-scoped entropy. A short
//!   (32-bit) hash had a ~50% birthday-collision chance at ~77k distinct
//!   values; a collision lets one vault mapping clobber another, leaking
//!   cross-entity PII or losing data. 128 bits makes that negligible.

use std::fmt;
use std::str::FromStr;

use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::error::{RedactionError, Result};

pub use duduclaw_core::redaction_text::{
    CATEGORY_MAX_LEN, TOKEN_HASH_LEN, TOKEN_PREFIX, TOKEN_SUFFIX,
};

/// A redaction token.
///
/// Internally stored as the canonical wire string `<REDACT:CAT:hash>` so
/// `Display`, comparisons, and serialisation are trivially equal to the
/// in-text form.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Token(String);

impl Token {
    /// Construct a token from a `(category, hash)` pair. Both inputs are
    /// validated: category must be A-Z/0-9/`_`, hash must be exactly
    /// 32 lowercase hex chars.
    pub fn new(category: &str, hash: &str) -> Result<Self> {
        validate_category(category)?;
        validate_hash(hash)?;
        Ok(Token(format!("{TOKEN_PREFIX}{category}:{hash}{TOKEN_SUFFIX}")))
    }

    /// Try to parse a token from its wire form. Returns `None` if the input
    /// does not look like a token; returns `Err` if the prefix/suffix match
    /// but the body is malformed.
    pub fn parse(s: &str) -> Option<Self> {
        duduclaw_core::redaction_text::token_parts(s)?;
        Some(Token(s.to_string()))
    }

    /// Token category (e.g. `"EMAIL"`).
    pub fn category(&self) -> &str {
        let body = &self.0[TOKEN_PREFIX.len()..self.0.len() - TOKEN_SUFFIX.len()];
        body.split_once(':').map(|(c, _)| c).unwrap_or("")
    }

    /// Token hash (32 lowercase hex chars).
    pub fn hash(&self) -> &str {
        let body = &self.0[TOKEN_PREFIX.len()..self.0.len() - TOKEN_SUFFIX.len()];
        body.split_once(':').map(|(_, h)| h).unwrap_or("")
    }

    /// Raw wire string. Identical to `Display`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Token {
    type Err = RedactionError;

    fn from_str(s: &str) -> Result<Self> {
        Token::parse(s).ok_or_else(|| RedactionError::InvalidToken(s.to_string()))
    }
}

fn validate_category(category: &str) -> Result<()> {
    if category.is_empty() || category.len() > CATEGORY_MAX_LEN {
        return Err(RedactionError::InvalidToken(format!(
            "category length out of range: {}",
            category.len()
        )));
    }
    if !category
        .bytes()
        .all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
    {
        return Err(RedactionError::InvalidToken(format!(
            "category contains invalid characters: {category}"
        )));
    }
    Ok(())
}

fn validate_hash(hash: &str) -> Result<()> {
    if hash.len() != TOKEN_HASH_LEN {
        return Err(RedactionError::InvalidToken(format!(
            "hash length must be {TOKEN_HASH_LEN}, got {}",
            hash.len()
        )));
    }
    if !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(RedactionError::InvalidToken(format!(
            "hash must be lowercase hex: {hash}"
        )));
    }
    Ok(())
}

/// Number of HMAC output bytes used for the session hash (16 bytes = 128 bits).
const SESSION_HASH_BYTES: usize = TOKEN_HASH_LEN / 2;

/// Compute the 32-hex-char session hash for a given (salt, original) pair.
///
/// Uses HMAC-SHA256 truncated to the first 16 bytes (128 bits), encoded as
/// lowercase hex. The same salt + original always produce the same hash, which
/// is what allows redact-side determinism (same value within a session → same
/// token). 128 bits keeps the birthday-collision probability negligible even
/// for very large vaults, preventing one mapping from clobbering another.
pub fn session_hash(salt: &[u8], original: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, salt);
    let sig = hmac::sign(&key, original);
    let bytes = &sig.as_ref()[..SESSION_HASH_BYTES];
    hex_lower(bytes)
}

/// Derive the per-session salt for an agent. The salt is the full
/// HMAC-SHA256(agent_key, "session:" + session_id) output, used by
/// [`session_hash`] for per-session tokens.
pub fn derive_session_salt(agent_key: &[u8], session_id: &str) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, agent_key);
    let sig = hmac::sign(&key, format!("session:{session_id}").as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(sig.as_ref());
    out
}

/// Derive the cross-session stable salt for an agent — used by rules
/// marked `cross_session_stable = true` so the same organisational
/// vocabulary (project codenames, team aliases) gets a consistent token
/// across conversations.
pub fn derive_stable_salt(agent_key: &[u8]) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, agent_key);
    let sig = hmac::sign(&key, b"stable");
    let mut out = [0u8; 32];
    out.copy_from_slice(sig.as_ref());
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Replace every well-formed `<REDACT:CATEGORY:hash>` token in `text` with a
/// human-readable placeholder `〔已遮蔽·CATEGORY〕`, **without** consulting the
/// vault.
///
/// For text that is shown to a person but must never carry the original
/// value — for example an employee's thinking summary in the dashboard chat.
/// Unlike [`crate::RedactionPipeline::restore`] this never restores
/// anything, whoever the viewer is. Malformed wrappers stay verbatim, but any
/// valid tokens inside them are masked too.
pub fn mask_tokens_for_display(text: &str) -> String {
    if !text.contains(TOKEN_PREFIX) {
        return text.to_string();
    }
    crate::pipeline::rewrite_tokens(text, |tok| {
        crate::pipeline::TokenAction::Replace(display_placeholder(tok.category()))
    })
}

/// Recursively mask display strings, including untrusted JSON object keys.
pub fn mask_json_tokens_for_display(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => *text = mask_tokens_for_display(text),
        Value::Array(items) => items.iter_mut().for_each(mask_json_tokens_for_display),
        Value::Object(fields) => {
            let old = std::mem::take(fields);
            for (key, mut value) in old {
                mask_json_tokens_for_display(&mut value);
                fields.insert(mask_tokens_for_display(&key), value);
            }
        }
        _ => {}
    }
}

/// Search has no reason to match even a token's category. Remove the entire
/// span before matching/ranking; display projections still use the placeholder.
pub fn text_for_display_search(text: &str) -> String {
    duduclaw_core::redaction_text::text_for_display_search(text)
}

/// The placeholder [`mask_tokens_for_display`] uses for one category.
pub fn display_placeholder(category: &str) -> String {
    format!("〔已遮蔽·{category}〕")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_tokens_for_display_never_restores() {
        let text = format!("寄給 <REDACT:EMAIL:{H32}> 與 <REDACT:PHONE:{H32}>，完成");
        assert_eq!(
            mask_tokens_for_display(&text),
            "寄給 〔已遮蔽·EMAIL〕 與 〔已遮蔽·PHONE〕，完成"
        );
        // Untouched when there is nothing to mask, and malformed tokens stay.
        assert_eq!(mask_tokens_for_display("plain 文字"), "plain 文字");
        let bad = "<REDACT:EMAIL:short> and <REDACT:EMAIL:";
        assert_eq!(mask_tokens_for_display(bad), bad);
    }

    #[test]
    fn vault_display_json_and_search_remove_handles_recursively() {
        let token = format!("<REDACT:EMAIL:{H32}>");
        let mut value = serde_json::json!({(token.clone()): [token.clone(), {"nested":token.clone()}]});
        mask_json_tokens_for_display(&mut value);
        assert!(!value.to_string().contains(H32));
        assert_eq!(value["〔已遮蔽·EMAIL〕"][1]["nested"], "〔已遮蔽·EMAIL〕");
        assert_eq!(text_for_display_search(&format!("before {token} after")), "before   after");
        assert_eq!(text_for_display_search("public EMAIL fragment"), "public EMAIL fragment");
    }

    #[test]
    fn display_search_masks_nested_and_adjacent_tokens() {
        let token = format!("<REDACT:EMAIL:{H32}>");
        for (text, expected) in [
            (format!("{token}{token}"), "  "),
            (format!("前綴{token}後綴 東京🦀"), "前綴 後綴 東京🦀"),
            (format!("<REDACT:OUTER:{token}>tail{token}"), "<REDACT:OUTER: >tail "),
            (format!("<REDACT:{token}"), "<REDACT: "),
            (format!("<REDACT:broken>{token}"), "<REDACT:broken> "),
        ] {
            let projected = text_for_display_search(&text);
            assert_eq!(projected, expected);
            assert!(!projected.contains("EMAIL"));
            assert!(!projected.contains(H32));
            let masked = mask_tokens_for_display(&text);
            assert!(masked.contains("〔已遮蔽·EMAIL〕"));
            assert!(!masked.contains(H32));
        }
        assert_eq!(mask_tokens_for_display(&format!("<REDACT:OUTER:{token}>")),
            "<REDACT:OUTER:〔已遮蔽·EMAIL〕>");
        assert_eq!(text_for_display_search("<REDACT:EMAIL:short>"), "<REDACT:EMAIL:short>");
        assert_eq!(text_for_display_search("<REDACT:EMAIL:unfinished"), "<REDACT:EMAIL:unfinished");
        let mut json = serde_json::json!({"nested":format!("<REDACT:OUTER:{token}>")});
        mask_json_tokens_for_display(&mut json);
        assert_eq!(json["nested"], "<REDACT:OUTER:〔已遮蔽·EMAIL〕>");
    }

    // A valid 32-hex-char hash literal for tests.
    const H32: &str = "a3f9b2c10123abcd0123abcda3f9b2c1";

    #[test]
    fn new_and_display_round_trip() {
        let t = Token::new("EMAIL", H32).unwrap();
        assert_eq!(t.to_string(), format!("<REDACT:EMAIL:{H32}>"));
        assert_eq!(t.category(), "EMAIL");
        assert_eq!(t.hash(), H32);
    }

    #[test]
    fn parse_valid_token() {
        let t = Token::parse(&format!("<REDACT:CUSTOMER_EMAIL:{H32}>")).unwrap();
        assert_eq!(t.category(), "CUSTOMER_EMAIL");
        assert_eq!(t.hash(), H32);
    }

    #[test]
    fn parse_rejects_bad_prefix() {
        assert!(Token::parse(&format!("REDACT:EMAIL:{H32}")).is_none());
        assert!(Token::parse(&format!("<REDACTX:EMAIL:{H32}>")).is_none());
    }

    #[test]
    fn parse_rejects_bad_hash() {
        // Too short (the old 8-char width is no longer valid).
        assert!(Token::parse("<REDACT:EMAIL:a3f9b2c1>").is_none());
        assert!(Token::parse("<REDACT:EMAIL:short>").is_none());
        // Uppercase / non-hex chars at the correct length.
        assert!(Token::parse("<REDACT:EMAIL:A3F9B2C10123ABCD0123ABCDA3F9B2C1>").is_none());
        assert!(Token::parse("<REDACT:EMAIL:zz337799zz337799zz337799zz337799>").is_none());
    }

    #[test]
    fn parse_rejects_bad_category() {
        assert!(Token::parse(&format!("<REDACT:lowercase:{H32}>")).is_none());
        assert!(Token::parse(&format!("<REDACT:HAS SPACE:{H32}>")).is_none());
        assert!(Token::parse(&format!("<REDACT::{H32}>")).is_none());
    }

    #[test]
    fn session_hash_is_deterministic_per_salt() {
        let salt = b"some-salt-bytes-32-bytes-long-xx";
        let h1 = session_hash(salt, b"alice@acme.com");
        let h2 = session_hash(salt, b"alice@acme.com");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), TOKEN_HASH_LEN);
    }

    #[test]
    fn session_hash_is_128_bits() {
        // 32 hex chars == 16 bytes == 128 bits of entropy. This is the
        // core defence against birthday collisions in the vault.
        let h = session_hash(b"some-salt-bytes-32-bytes-long-xx", b"value");
        assert_eq!(h.len(), 32);
        assert_eq!(TOKEN_HASH_LEN, 32);
        assert!(h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn session_hash_differs_across_salts() {
        let h1 = session_hash(b"salt-A--padding-to-make-it-32byt", b"alice@acme.com");
        let h2 = session_hash(b"salt-B--padding-to-make-it-32byt", b"alice@acme.com");
        assert_ne!(h1, h2);
    }

    #[test]
    fn from_str_works() {
        let t: Token = format!("<REDACT:EMAIL:{H32}>").parse().unwrap();
        assert_eq!(t.category(), "EMAIL");
    }

    #[test]
    fn new_rejects_invalid_inputs() {
        assert!(Token::new("lower", H32).is_err());
        assert!(Token::new("EMAIL", "tooshort").is_err());
        assert!(Token::new("EMAIL", "abcdef01").is_err()); // old 8-char width rejected
        assert!(Token::new("EMAIL", "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ").is_err());
        assert!(Token::new("", H32).is_err());
    }
}
