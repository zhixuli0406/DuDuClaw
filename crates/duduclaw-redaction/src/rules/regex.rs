//! Regex-based rule — the simplest matcher, covers structured PII
//! (emails, phone numbers, national IDs, credit cards, API keys).
//!
//! Patterns are length-capped (4096 chars) to reduce ReDoS surface;
//! operator-supplied free-form patterns should still be vetted by review.

use regex::Regex;

use crate::error::{RedactionError, Result};
use crate::rules::{Boundary, Checksum, Match, RestoreScope, Rule, RuleKind, RuleSpec};

/// Maximum allowed pattern length. Beyond this we refuse to compile.
pub const MAX_PATTERN_LEN: usize = 4096;

/// Compiled regex rule.
#[derive(Debug)]
pub struct RegexRule {
    spec: RuleSpec,
    compiled: Regex,
    has_value_capture: bool,
}

impl RegexRule {
    /// Compile `spec` into a runtime [`RegexRule`].
    ///
    /// Returns [`RedactionError::RuleCompile`] if the spec's kind is not
    /// `Regex`, the pattern is too long, or the regex crate rejects it.
    pub fn compile(spec: RuleSpec) -> Result<Self> {
        let pattern = match &spec.kind {
            RuleKind::Regex { pattern } => pattern.clone(),
            other => {
                return Err(RedactionError::rule_compile(
                    &spec.id,
                    format!("expected Regex kind, got {other:?}"),
                ));
            }
        };

        if pattern.len() > MAX_PATTERN_LEN {
            return Err(RedactionError::rule_compile(
                &spec.id,
                format!("pattern too long ({} > {MAX_PATTERN_LEN})", pattern.len()),
            ));
        }

        let compiled = Regex::new(&pattern)
            .map_err(|e| RedactionError::rule_compile(&spec.id, e.to_string()))?;

        let has_value_capture = compiled.capture_names().any(|name| name == Some("v"));
        Ok(RegexRule { spec, compiled, has_value_capture })
    }
}

/// Reject malformed values rather than silently dropping unexpected characters.
fn passes_luhn(value: &str) -> bool {
    let mut count = 0;
    let mut sum = 0;
    for ch in value.chars().rev() {
        if ch == '-' || ch.is_whitespace() {
            continue;
        }
        let mut digit = match ch {
            '0'..='9' => ch as u32 - '0' as u32,
            '０'..='９' => ch as u32 - '０' as u32,
            _ => return false,
        };
        if count % 2 == 1 {
            digit *= 2;
            if digit > 9 {
                digit -= 9;
            }
        }
        sum = (sum + digit) % 10;
        count += 1;
    }
    count >= 2 && sum == 0
}

fn blocks_boundary(boundary: Boundary, ch: char) -> bool {
    match boundary {
        Boundary::None => false,
        Boundary::Digit => ch.is_numeric(),
        Boundary::Alnum => ch.is_ascii_alphabetic() || ch.is_numeric(),
    }
}

impl Rule for RegexRule {
    fn id(&self) -> &str {
        &self.spec.id
    }

    fn category(&self) -> &str {
        &self.spec.category
    }

    fn restore_scope(&self) -> &RestoreScope {
        &self.spec.restore_scope
    }

    fn priority(&self) -> i32 {
        self.spec.priority
    }

    fn cross_session_stable(&self) -> bool {
        self.spec.cross_session_stable
    }

    fn apply_to_system_prompt(&self) -> bool {
        self.spec.apply_to_system_prompt
    }

    fn match_text(&self, text: &str) -> Vec<Match> {
        let mut matches = Vec::new();
        let mut offset = 0;
        while let Some(captures) = self.compiled.captures_at(text, offset) {
            let whole = captures.get(0).expect("regex captures include the whole match");
            // A missing/empty named value never falls back to captured context.
            let value = if self.has_value_capture { captures.name("v") } else { Some(whole) };
            let accepted = value.filter(|m| {
                if self.has_value_capture && m.is_empty() { return false; }
                let before = text.get(..m.start()).and_then(|s| s.chars().next_back());
                let after = text.get(m.end()..).and_then(|s| s.chars().next());
                !before.into_iter().chain(after).any(|ch| blocks_boundary(self.spec.boundary, ch))
                    && (self.spec.checksum != Checksum::Luhn || passes_luhn(m.as_str()))
            });
            if let Some(m) = accepted {
                matches.push(Match { start: m.start(), end: m.end(), original: m.as_str().to_owned() });
                if !whole.is_empty() {
                    offset = whole.end();
                    continue;
                }
            }
            // Rejected candidates may overlap a real value. Advance exactly
            // one Unicode scalar from the candidate start, never into UTF-8.
            let Some(ch) = text.get(whole.start()..).and_then(|s| s.chars().next()) else { break; };
            offset = whole.start() + ch.len_utf8();
        }
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(pattern: &str, options: &str) -> RegexRule {
        let spec: RuleSpec = toml::from_str(&format!(
            "type = \"regex\"\ncategory = \"TEST\"\npattern = '''{pattern}'''\n{options}"
        )).unwrap();
        RegexRule::compile(spec).unwrap()
    }

    fn assert_value(rule: &RegexRule, text: &str, value: &str) {
        let hits = rule.match_text(text);
        assert_eq!(hits.len(), 1, "{text}");
        assert_eq!(hits[0].original, value);
        let start = text.find(value).unwrap();
        assert_eq!((hits[0].start, hits[0].end), (start, start + value.len()));
        assert_eq!(text.get(hits[0].start..hits[0].end), Some(value));
    }

    #[test]
    fn named_value_preserves_chinese_and_punctuation() {
        let rule = configured(r"(?:^|[^0-9])(?P<v>\d{8})(?:[^0-9]|$)", "");
        assert_value(&rule, "統編12345678。", "12345678");
        assert_value(&rule, "🙂12345678。", "12345678");
    }

    #[test]
    fn missing_named_value_never_falls_back_to_whole_match() {
        let rule = configured(r"(?P<v>\d+)|SECRET", "");
        assert!(rule.match_text("SECRET").is_empty());
        let empty = configured(r"prefix(?P<v>\d*)", "");
        assert!(empty.match_text("prefix").is_empty());
    }

    #[test]
    fn boundary_alnum_handles_chinese_id_and_rejects_embedded_id() {
        let rule = configured(r"[A-Z][12]\d{8}", "boundary = \"alnum\"");
        assert_value(&rule, "身分證A123456789。", "A123456789");
        for text in ["XA123456789", "A1234567890", "aA123456789", "A123456789z"] {
            assert!(rule.match_text(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn ascii_email_does_not_swallow_chinese_label() {
        let rule = configured(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", "");
        assert_value(&rule, "聯絡alice@acme.com。", "alice@acme.com");
    }

    #[test]
    fn international_mobile_includes_plus() {
        let rule = configured(r"(?:\+?886[-\s]?0?|0)9\d{2}[-\s]?\d{3}[-\s]?\d{3}", "boundary = \"digit\"");
        assert_value(&rule, "手機+886912345678。", "+886912345678");
        assert_eq!(rule.match_text("0912345678,0923456789").len(), 2);
        assert!(rule.match_text("109123456789").is_empty());
    }

    #[test]
    fn wave_zero_values_drive_replacement_and_mobile_beats_nhi() {
        let patterns = [
            ("id", "TW_ID", r"[A-Z][12]\d{8}", "alnum", 100),
            ("email", "EMAIL", r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", "none", 50),
            ("biz", "TW_BIZ_ID", r"(?:^|[^0-9])(?P<v>\d{8})(?:[^0-9]|$)", "digit", 55),
            ("mobile", "TW_MOBILE", r"(?:\+?886[-\s]?0?|0)9\d{2}[-\s]?\d{3}[-\s]?\d{3}", "digit", 80),
            ("nhi", "TW_NHI", r"\d{12}", "digit", 60),
        ];
        let specs = patterns.into_iter().map(|(id, category, pattern, boundary, priority)| {
            toml::from_str::<RuleSpec>(&format!(
                "id = '{id}'\ntype = 'regex'\ncategory = '{category}'\npattern = '''{pattern}'''\nboundary = '{boundary}'\npriority = {priority}"
            )).unwrap()
        }).collect();
        let engine = crate::engine::RuleEngine::from_specs(specs).unwrap();
        for (text, value, category, replaced) in [
            ("身分證A123456789", "A123456789", "TW_ID", "身分證[VALUE]"),
            ("聯絡alice@acme.com", "alice@acme.com", "EMAIL", "聯絡[VALUE]"),
            ("統編12345678。", "12345678", "TW_BIZ_ID", "統編[VALUE]。"),
            ("+886912345678", "+886912345678", "TW_MOBILE", "[VALUE]"),
        ] {
            let hits = engine.apply(text, &crate::source::Source::CronContext);
            assert_eq!(hits.len(), 1, "{text}");
            let hit = &hits[0];
            assert_eq!(hit.rule.category(), category);
            assert_eq!(hit.span.original, value);
            let mut output = text.to_string();
            output.replace_range(hit.span.start..hit.span.end, "[VALUE]");
            assert_eq!(output, replaced);
        }
    }

    #[test]
    fn digit_boundary_checks_value_not_consumed_context() {
        let rule = configured(r".(?P<v>\d{8}).", "boundary = \"digit\"");
        assert_value(&rule, "編12345678。", "12345678");
        assert!(rule.match_text("1123456789").is_empty());
        let rule = configured(r"\d{8}", "boundary = \"digit\"");
        assert_value(&rule, "A12345678z", "12345678");
        assert_eq!(rule.match_text("12345678,87654321").len(), 2);
        assert!(rule.match_text("123456789").is_empty());
    }

    #[test]
    fn luhn_accepts_valid_cards_and_rejects_invalid_values() {
        let rule = configured(r"(?P<v>[0-9 -]{16,19})", "checksum = \"luhn\"");
        for value in ["4111111111111111", "4111-1111-1111-1111", "4111 1111 1111 1111"] {
            assert_value(&rule, value, value);
        }
        assert!(rule.match_text("4111111111111112").is_empty());
        let labeled = configured(r"卡號(?P<v>[0-9-]+)。", "checksum = 'luhn'\nboundary = 'digit'");
        assert_value(&labeled, "卡號4111-1111-1111-1111。", "4111-1111-1111-1111");
        let rule = configured(r".+", "checksum = \"luhn\"");
        for value in ["0", "---", "4111111111111111x"] {
            assert!(rule.match_text(value).is_empty(), "{value}");
        }
    }

    #[test]
    fn rejected_candidates_rescan_at_unicode_boundaries() {
        let rule = configured(r"(?P<v>\d{4}[\s-]?\d{4}[\s-]?\d{4}[\s-]?\d{4})",
            "checksum = 'luhn'\nboundary = 'digit'");
        assert_value(&rule, "🙂2026 4111 1111 1111 1111", "4111 1111 1111 1111");
        assert_value(&rule, "２０２６ ４１１１ １１１１ １１１１ １１１１", "４１１１ １１１１ １１１１ １１１１");
        for text in ["１4111111111111111", "4111111111111111１", "١4111111111111111"] {
            assert!(rule.match_text(text).is_empty(), "{text}");
        }
        // A rejected boundary match must not consume the next bounded value.
        let bounded = configured(r"\d{2} ?\d{2}", "boundary = 'digit'");
        assert_value(&bounded, "123 45 67", "45 67");
        assert!(configured(r"(?P<v>)", "").match_text("🙂").is_empty());
    }

    #[test]
    fn options_default_to_legacy_and_unknown_values_fail_closed() {
        let rule = configured(r"(\d{8})。", "");
        assert_value(&rule, "12345678。", "12345678。");
        let explicit_none = configured(r"(\d{8})。", "boundary = 'none'\nchecksum = 'none'");
        assert_value(&explicit_none, "112345678。", "12345678。");
        let original = configured(r"(?P<v>[0-9-]+)", "boundary = 'alnum'\nchecksum = 'luhn'");
        let serialized = toml::to_string(&original.spec).unwrap();
        let parsed: RuleSpec = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed.boundary, Boundary::Alnum);
        assert_eq!(parsed.checksum, Checksum::Luhn);
        assert_value(&RegexRule::compile(parsed).unwrap(), "卡4111111111111111。", "4111111111111111");
        for option in ["boundary = 'unicode'", "checksum = 'other'", "boundary = 1"] {
            let input = format!("type = 'regex'\ncategory = 'X'\npattern = 'x'\n{option}");
            assert!(toml::from_str::<RuleSpec>(&input).is_err(), "{option}");
        }
    }

    fn email_spec() -> RuleSpec {
        RuleSpec {
            id: "email".into(),
            category: "EMAIL".into(),
            restore_scope: RestoreScope::Owner,
            priority: 50,
            cross_session_stable: false,
            apply_to_system_prompt: false,
            enabled: true,
            boundary: Default::default(),
            checksum: Default::default(),
            kind: RuleKind::Regex {
                pattern: r"[\w.+-]+@[\w-]+\.[\w.-]+".into(),
            },
        }
    }

    #[test]
    fn compile_then_match_email() {
        let rule = RegexRule::compile(email_spec()).unwrap();
        let hits = rule.match_text("ping alice@acme.com and bob@example.org plz");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].original, "alice@acme.com");
        assert_eq!(hits[1].original, "bob@example.org");
    }

    #[test]
    fn empty_text_yields_no_matches() {
        let rule = RegexRule::compile(email_spec()).unwrap();
        assert!(rule.match_text("").is_empty());
    }

    #[test]
    fn invalid_regex_rejected() {
        let bad = RuleSpec {
            id: "bad".into(),
            category: "X".into(),
            restore_scope: RestoreScope::Owner,
            priority: 50,
            cross_session_stable: false,
            apply_to_system_prompt: false,
            enabled: true,
            boundary: Default::default(),
            checksum: Default::default(),
            kind: RuleKind::Regex { pattern: "(unclosed".into() },
        };
        let err = RegexRule::compile(bad).unwrap_err();
        assert!(matches!(err, RedactionError::RuleCompile { .. }));
    }

    #[test]
    fn oversized_pattern_rejected() {
        let huge = "a".repeat(MAX_PATTERN_LEN + 1);
        let bad = RuleSpec {
            id: "huge".into(),
            category: "X".into(),
            restore_scope: RestoreScope::Owner,
            priority: 50,
            cross_session_stable: false,
            apply_to_system_prompt: false,
            enabled: true,
            boundary: Default::default(),
            checksum: Default::default(),
            kind: RuleKind::Regex { pattern: huge },
        };
        assert!(RegexRule::compile(bad).is_err());
    }

    #[test]
    fn rule_metadata_passthrough() {
        let rule = RegexRule::compile(email_spec()).unwrap();
        assert_eq!(rule.id(), "email");
        assert_eq!(rule.category(), "EMAIL");
        assert_eq!(rule.priority(), 50);
        assert!(!rule.cross_session_stable());
    }

    #[test]
    fn taiwan_id_pattern() {
        let spec = RuleSpec {
            id: "tw_id".into(),
            category: "TW_ID".into(),
            restore_scope: RestoreScope::Owner,
            priority: 100,
            cross_session_stable: false,
            apply_to_system_prompt: false,
            enabled: true,
            boundary: Default::default(),
            checksum: Default::default(),
            kind: RuleKind::Regex { pattern: r"[A-Z][12]\d{8}".into() },
        };
        let rule = RegexRule::compile(spec).unwrap();
        assert_eq!(rule.match_text("A123456789").len(), 1);
        // Z987654321 doesn't match (second char must be 1 or 2). B299999999 does.
        assert_eq!(rule.match_text("Z987654321 plus B299999999").len(), 1);
        assert_eq!(rule.match_text("A123456789 and B299999999").len(), 2);
        assert!(rule.match_text("no id here").is_empty());
    }
}
