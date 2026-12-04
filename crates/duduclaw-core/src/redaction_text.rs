//! Lightweight wire-token grammar and vault-free search projection.

pub const TOKEN_PREFIX: &str = "<REDACT:";
pub const TOKEN_SUFFIX: &str = ">";
pub const TOKEN_HASH_LEN: usize = 32;
pub const CATEGORY_MAX_LEN: usize = 32;

/// Parse only canonical tokens. Malformed look-alikes are ordinary text.
pub fn token_parts(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix(TOKEN_PREFIX)?.strip_suffix(TOKEN_SUFFIX)?;
    let (category, hash) = body.split_once(':')?;
    if category.is_empty() || category.len() > CATEGORY_MAX_LEN
        || !category.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
        || hash.len() != TOKEN_HASH_LEN
        || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((category, hash))
}

/// Replace each valid token span with exactly one ASCII space, without a vault.
/// Consume through the first `>` even for malformed/nested candidates, matching
/// the redaction pipeline's rewrite traversal. Unterminated candidates stay.
pub fn text_for_display_search(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(TOKEN_PREFIX) {
        // All offsets come from ASCII delimiter searches, hence UTF-8 boundaries.
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let Some(end) = from.find(TOKEN_SUFFIX) else {
            out.push_str(from);
            return out;
        };
        let (candidate, after) = from.split_at(end + TOKEN_SUFFIX.len());
        if token_parts(candidate).is_some() {
            out.push(' ');
        } else {
            out.push_str(candidate);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}
