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

/// Find canonical tokens, including tokens inside malformed wrappers.
/// Invalid candidates advance past ONLY the ASCII `<`, never over inner tokens.
/// Ranges are UTF-8 boundaries found from ASCII delimiters. Candidate lookahead
/// is bounded by the maximum canonical token length to keep nested input linear.
pub fn token_spans(text: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str, &str)> {
    let mut offset = 0;
    std::iter::from_fn(move || {
        while let Some(start) = text.get(offset..)?.find(TOKEN_PREFIX) {
            let start = offset + start;
            let from = text.get(start..)?;
            offset = start + 1;
            let max_len = TOKEN_PREFIX.len() + CATEGORY_MAX_LEN + 1 + TOKEN_HASH_LEN + TOKEN_SUFFIX.len();
            let Some(end) = from.as_bytes().iter().take(max_len).position(|b| *b == b'>') else {
                continue;
            };
            let candidate = from.get(..end + 1)?;
            if let Some((category, hash)) = token_parts(candidate) {
                offset = start + end + 1;
                return Some((start..offset, category, hash));
            }
        }
        None
    })
}

/// Rewrite valid token spans once; replacement text is never scanned again.
pub fn rewrite_tokens(text: &str, mut replace: impl FnMut(&str, &str, &str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (range, category, hash) in token_spans(text) {
        out.push_str(text.get(cursor..range.start).expect("scanner boundary"));
        out.push_str(&replace(text.get(range.clone()).expect("scanner boundary"), category, hash));
        cursor = range.end;
    }
    out.push_str(text.get(cursor..).expect("scanner boundary"));
    out
}

/// Replace each valid token span with exactly one ASCII space, without a vault.
pub fn text_for_display_search(text: &str) -> String {
    rewrite_tokens(text, |_, _, _| " ".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_text_nested_adjacent_and_malformed() {
        let hash = "a3f9b2c10123abcd0123abcda3f9b2c1";
        let token = format!("<REDACT:EMAIL:{hash}>");
        for (text, expected) in [
            (format!("前<REDACT:OUTER:{token}>後"), "前<REDACT:OUTER: >後"),
            (format!("前{token}{token}後"), "前  後"),
            (format!("<REDACT:broken>{token}<REDACT:unfinished"), "<REDACT:broken> <REDACT:unfinished"),
            (format!("<REDACT:{token}"), "<REDACT: "),
        ] {
            let projected = text_for_display_search(&text);
            assert_eq!(projected, expected);
            assert!(!projected.contains("EMAIL"));
            assert!(!projected.contains(hash));
            for (range, category, actual_hash) in token_spans(&text) {
                assert_eq!(text.get(range).unwrap(), token);
                assert_eq!((category, actual_hash), ("EMAIL", hash));
            }
        }
        for malformed in [
            format!("<REDACT:email:{hash}>"),
            format!("<REDACT:EMAIL:{}>", hash.to_uppercase()),
            format!("<REDACT:{}:{hash}>", "A".repeat(33)),
            "<REDACT::中>".into(),
            "ordinary CJK 中文\0text".into(),
        ] {
            assert_eq!(text_for_display_search(&malformed), malformed);
        }
        assert_eq!(text_for_display_search("中<REDACT:EMAIL:short>🦀"), "中<REDACT:EMAIL:short>🦀");
    }
}
