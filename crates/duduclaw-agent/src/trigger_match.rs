//! `@`-mention matching for calling an AI employee by name.
//!
//! Pure text logic, no registry and no authorization: the caller supplies the
//! employees a mention may name ([`MentionTarget`]) and a predicate telling
//! which of them the sender may call. Routing and refusal policy live in the
//! gateway (`trigger_route`).
//!
//! Rules (replacing the old unanchored `contains` match, coding convention 2):
//! - A mention starts with `@` (or the full-width `＠`) at the start of the
//!   text or after a character that cannot end an e-mail local part, so
//!   `ann@example.com` is never a mention.
//! - After the `@` the longest employee name (trigger without its `@`,
//!   display name, or employee id) that matches case-insensitively wins, so
//!   `@財務小幫手` beats `@財務` when both exist. At equal length an id beats
//!   a trigger and a trigger beats a display name; a name still shared by
//!   several employees asks for the list (or is refused when none of them is
//!   callable), never routes to the one callable employee among them.
//! - A name must end at a boundary: end of text, or any character unless both
//!   the name's last character and the next one are ASCII word characters.
//!   A CJK name may be followed directly by text (`@財務小幫手幫我算帳`); an
//!   ASCII name may not run into more ASCII (`@ann` does not match `@anna`).
//! - The earliest mention of an employee the sender may call wins. A mention
//!   of an employee the sender may not call is reported only when no callable
//!   employee is mentioned.
//! - `@` alone, or `@` plus the start of one or more callable names, is a
//!   request for the list; a partial name never routes silently.

/// Which kind of name matched. When one token names several employees, the
/// most specific kind wins: an employee id beats a trigger, a trigger beats
/// a display name (display names are free text and may be duplicated).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameTier {
    Id,
    Trigger,
    Display,
}

/// An employee a mention may name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionTarget {
    /// Employee id (`[agent] name`).
    pub id: String,
    /// Names that call this employee, without a leading `@`.
    pub names: Vec<String>,
    /// The kind of each entry in `names` (same order).
    pub tiers: Vec<NameTier>,
}

impl MentionTarget {
    /// Build a target from an employee's id, display name and trigger. Empty
    /// names are dropped, a leading `@`/`＠` is removed from each, and a
    /// duplicate keeps its most specific kind.
    pub fn new(id: &str, display_name: &str, trigger: &str) -> Self {
        let mut names: Vec<String> = Vec::new();
        let mut tiers: Vec<NameTier> = Vec::new();
        for (raw, tier) in [
            (id, NameTier::Id),
            (trigger, NameTier::Trigger),
            (display_name, NameTier::Display),
        ] {
            let name = strip_at(raw.trim()).trim();
            if !name.is_empty() && !names.iter().any(|n| eq_ci(n, name)) {
                names.push(name.to_string());
                tiers.push(tier);
            }
        }
        Self {
            id: id.to_string(),
            names,
            tiers,
        }
    }
}

/// One full mention found in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionHit {
    /// The employee id.
    pub id: String,
    /// Byte offset of the `@`.
    pub start: usize,
    /// Byte offset just after the matched name.
    pub end: usize,
}

/// What the text asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentionScan {
    /// No usable mention.
    None,
    /// The earliest mention of an employee the sender may call.
    Hit(MentionHit),
    /// Only employees the sender may not call are mentioned; the first one.
    Forbidden(MentionHit),
    /// `@` alone or a partial / ambiguous name: the callable employees it
    /// could mean, in target order. `token` is what followed the `@`.
    Partial {
        token: String,
        candidates: Vec<String>,
    },
}

/// Longest token taken after a bare `@` when looking for a partial name.
const MAX_PARTIAL_CHARS: usize = 32;

/// Scan `text` for mentions of `targets`. `may_call(id)` says whether the
/// sender may call that employee.
pub fn scan_mentions(
    text: &str,
    targets: &[MentionTarget],
    may_call: &dyn Fn(&str) -> bool,
) -> MentionScan {
    scan_mentions_at(text, targets, may_call, mention_starts(text))
}

/// Parse only the first token of an authored message. The same name and
/// boundary rules apply, without interpreting mentions inside the task.
pub fn scan_leading_mention(
    text: &str,
    targets: &[MentionTarget],
    may_call: &dyn Fn(&str) -> bool,
) -> MentionScan {
    let text = text.trim_start();
    if !text.starts_with(is_at) {
        return MentionScan::None;
    }
    scan_mentions_at(text, targets, may_call, [0])
}

/// Whether the first authored token has a name after its mention marker.
pub fn has_leading_named_mention(text: &str) -> bool {
    let text = text.trim_start();
    let rest = strip_at(text);
    rest.len() != text.len() && !partial_token(rest).is_empty()
}

fn scan_mentions_at(
    text: &str,
    targets: &[MentionTarget],
    may_call: &dyn Fn(&str) -> bool,
    starts: impl IntoIterator<Item = usize>,
) -> MentionScan {
    let mut forbidden: Option<MentionHit> = None;
    let mut partial: Option<MentionScan> = None;
    for at in starts {
        let after = at + at_len(text, at);
        let rest = &text[after..];
        match longest_names_at(rest, targets) {
            Some((len, ids)) => {
                let end = after + len;
                let callable: Vec<&String> = ids.iter().filter(|id| may_call(id)).collect();
                match (ids.len(), callable.as_slice()) {
                    (1, [one]) => {
                        return MentionScan::Hit(MentionHit {
                            id: (*one).clone(),
                            start: at,
                            end,
                        });
                    }
                    (_, []) => {
                        if forbidden.is_none() {
                            forbidden = Some(MentionHit {
                                id: ids[0].clone(),
                                start: at,
                                end,
                            });
                        }
                    }
                    (_, some) => {
                        // The same name, at the same specificity, belongs to
                        // several employees: never guess, and never pick the
                        // one callable employee among names someone else
                        // also answers to. Offer the callable ones.
                        if partial.is_none() {
                            partial = Some(MentionScan::Partial {
                                token: rest[..len].to_string(),
                                candidates: some.iter().map(|s| (*s).clone()).collect(),
                            });
                        }
                    }
                }
            }
            None => {
                if partial.is_none() {
                    let token = partial_token(rest);
                    // A lone `@` asks for the list only when nothing but
                    // whitespace follows it (`@`, `找誰 @`), so prose such as
                    // `meet @ 5pm` is never a list request.
                    if token.is_empty() && !rest.trim().is_empty() {
                        continue;
                    }
                    let candidates: Vec<String> = targets
                        .iter()
                        .filter(|t| may_call(&t.id))
                        .filter(|t| {
                            token.is_empty() || t.names.iter().any(|n| starts_with_ci(n, token))
                        })
                        .map(|t| t.id.clone())
                        .collect();
                    if !candidates.is_empty() {
                        partial = Some(MentionScan::Partial {
                            token: token.to_string(),
                            candidates,
                        });
                    }
                }
            }
        }
    }
    if let Some(hit) = forbidden {
        return MentionScan::Forbidden(hit);
    }
    partial.unwrap_or(MentionScan::None)
}

/// Whether text contains a nonempty mention token, including an unknown
/// employee. Uses the same boundaries as routing so email addresses and
/// prose such as `meet @ 5pm` are not treated as target selection.
pub fn has_named_mention(text: &str) -> bool {
    mention_starts(text).into_iter().any(|at| {
        !partial_token(&text[at + at_len(text, at)..]).is_empty()
    })
}

/// The text with the mention at `hit` removed, trimmed of whitespace and of
/// the separators people type after a name (`,` `:` `，` `：` …). Empty means
/// the message only called the employee and carries no task.
pub fn task_text_without(text: &str, hit: &MentionHit) -> String {
    let joined = format!("{}{}", &text[..hit.start], &text[hit.end..]);
    joined
        .trim_matches(|c: char| c.is_whitespace() || is_separator(c))
        .to_string()
}

fn is_separator(c: char) -> bool {
    matches!(
        c,
        ',' | ':'
            | ';'
            | '.'
            | '!'
            | '?'
            | '，'
            | '：'
            | '；'
            | '。'
            | '！'
            | '？'
            | '、'
            | '~'
            | '～'
    )
}

fn strip_at(s: &str) -> &str {
    s.strip_prefix('@')
        .or_else(|| s.strip_prefix('＠'))
        .unwrap_or(s)
}

fn is_at(c: char) -> bool {
    c == '@' || c == '＠'
}

fn at_len(text: &str, at: usize) -> usize {
    text[at..].chars().next().map(char::len_utf8).unwrap_or(1)
}

/// Byte offsets of every `@` that may start a mention.
fn mention_starts(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut prev: Option<char> = None;
    for (i, c) in text.char_indices() {
        if is_at(c) && prev.is_none_or(|p| !is_email_char(p)) {
            out.push(i);
        }
        prev = Some(c);
    }
    out
}

/// Characters that can end an e-mail local part (or a handle glued to `@`).
fn is_email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@')
}

fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Length in bytes of `rest`'s prefix that equals `name` case-insensitively,
/// when that prefix ends at a valid boundary.
fn match_name_at(rest: &str, name: &str) -> Option<usize> {
    let mut rest_chars = rest.char_indices();
    let mut last_name_char = None;
    for n in name.chars() {
        let (_, r) = rest_chars.next()?;
        if !chars_eq_ci(r, n) {
            return None;
        }
        last_name_char = Some(n);
    }
    let end = rest_chars.next().map(|(i, _)| i).unwrap_or(rest.len());
    let next = rest[end..].chars().next();
    match (last_name_char, next) {
        (Some(l), Some(c)) if is_ascii_word(l) && is_ascii_word(c) => None,
        (None, _) => None,
        _ => Some(end),
    }
}

/// The longest name matching at the start of `rest`, and every employee id
/// that matches there with that length at the most specific [`NameTier`].
fn longest_names_at(rest: &str, targets: &[MentionTarget]) -> Option<(usize, Vec<String>)> {
    // (length, tier, ids)
    let mut best: Option<(usize, NameTier, Vec<String>)> = None;
    for t in targets {
        let own = t
            .names
            .iter()
            .zip(&t.tiers)
            .filter_map(|(n, tier)| match_name_at(rest, n).map(|len| (len, *tier)))
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let Some((len, tier)) = own else { continue };
        match &mut best {
            Some((b, bt, ids)) if *b == len && *bt == tier => {
                if !ids.contains(&t.id) {
                    ids.push(t.id.clone());
                }
            }
            Some((b, bt, _)) if *b > len || (*b == len && *bt < tier) => {}
            _ => best = Some((len, tier, vec![t.id.clone()])),
        }
    }
    best.map(|(len, _, ids)| (len, ids))
}

/// What followed a bare `@`, up to a space or punctuation, capped.
fn partial_token(rest: &str) -> &str {
    let mut end = 0;
    for (count, (i, c)) in rest.char_indices().enumerate() {
        if count >= MAX_PARTIAL_CHARS || c.is_whitespace() || is_token_break(c) {
            return &rest[..i];
        }
        end = i + c.len_utf8();
    }
    &rest[..end]
}

fn is_token_break(c: char) -> bool {
    (c.is_ascii_punctuation() && !matches!(c, '-' | '_' | '.'))
        || is_separator(c)
        || is_at(c)
        || matches!(c, '「' | '」' | '（' | '）' | '【' | '】')
}

fn chars_eq_ci(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.chars().count() == b.chars().count()
        && a.chars().zip(b.chars()).all(|(x, y)| chars_eq_ci(x, y))
}

fn starts_with_ci(name: &str, prefix: &str) -> bool {
    let mut n = name.chars();
    prefix
        .chars()
        .all(|p| n.next().is_some_and(|c| chars_eq_ci(c, p)))
}

#[cfg(test)]
#[path = "trigger_match_tests.rs"]
mod tests;
