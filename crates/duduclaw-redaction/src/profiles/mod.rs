//! Built-in redaction profiles, embedded into the binary at compile time.
//!
//! Profile TOML lives next to this module file (`general.toml`,
//! `taiwan_strict.toml`, ...). Operators can reference them by name from
//! `agent.toml [redaction] profiles = ["taiwan_strict"]`.

use std::collections::HashMap;

use crate::config::Profile;
use crate::error::Result;

/// All built-in profiles bundled in this build. Keyed by profile name.
pub fn builtin_profiles() -> HashMap<&'static str, &'static str> {
    let mut map = HashMap::new();
    map.insert("general", include_str!("general.toml"));
    map.insert("taiwan_strict", include_str!("taiwan_strict.toml"));
    map.insert("taiwan_minimal", include_str!("taiwan_minimal.toml"));
    map.insert("field_names_tw", include_str!("field_names_tw.toml"));
    map.insert("financial", include_str!("financial.toml"));
    map.insert("developer", include_str!("developer.toml"));
    // 2026-09 — needs the NER model installed; `Profile::requires_model()`
    // is what the dashboard asks rather than hard-coding this name.
    map.insert("ai_pii", include_str!("ai_pii.toml"));
    map
}

/// Parse a built-in profile by name.
pub fn load_builtin(name: &str) -> Result<Option<Profile>> {
    match builtin_profiles().get(name) {
        Some(body) => Ok(Some(Profile::from_toml_str(body)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_parses() {
        for (name, body) in builtin_profiles() {
            let prof = Profile::from_toml_str(body)
                .unwrap_or_else(|e| panic!("profile '{name}' failed to parse: {e}"));
            assert!(!prof.meta.name.is_empty(), "profile '{name}' missing meta.name");
            assert!(
                !prof.rules.is_empty(),
                "profile '{name}' should declare at least one rule"
            );
        }
    }

    #[test]
    fn only_ai_pii_requires_the_model() {
        for (name, body) in builtin_profiles() {
            let prof = Profile::from_toml_str(body).unwrap();
            assert_eq!(
                prof.requires_model(),
                name == "ai_pii",
                "profile '{name}' disagrees about needing a model download"
            );
        }
    }

    #[test]
    fn ai_pii_declares_one_ner_rule_below_every_pattern_rule() {
        let prof = load_builtin("ai_pii").unwrap().unwrap();
        assert_eq!(prof.rules.len(), 1);
        let rule = prof.rules.values().next().unwrap();
        assert!(matches!(
            rule.kind,
            crate::rules::RuleKind::Ner { ref labels, .. } if labels.is_empty()
        ));
        assert_eq!(rule.priority, crate::ner::DEFAULT_NER_PRIORITY);
        // Every other built-in must out-rank it, or a precise pattern could
        // lose an overlap to a fuzzy model span.
        for (name, body) in builtin_profiles() {
            if name == "ai_pii" {
                continue;
            }
            let other = Profile::from_toml_str(body).unwrap();
            for (id, spec) in &other.rules {
                assert!(
                    spec.priority > rule.priority,
                    "{name}.{id} has priority {} which does not beat the NER rule's {}",
                    spec.priority,
                    rule.priority
                );
            }
        }
    }

    #[test]
    fn ai_pii_advertises_all_eight_real_categories_not_the_placeholder() {
        // What the dashboard renders as chips. Reading the rule's declared
        // `category` would show a category called "PII" that no token ever
        // carries.
        let prof = load_builtin("ai_pii").unwrap().unwrap();
        let cats = prof.categories();
        assert_eq!(
            cats,
            vec![
                "ACCOUNT_NUMBER", "ADDRESS", "DATE", "EMAIL", "PERSON", "PHONE", "SECRET", "URL",
            ]
        );
        assert!(!cats.iter().any(|c| c == "PII"), "placeholder must not leak: {cats:?}");
    }

    #[test]
    fn a_narrowed_ner_rule_advertises_only_what_it_asks_for() {
        let prof = Profile::from_toml_str(
            r#"
[meta]
name = "names only"
[rules.names]
type = "ner"
category = "PII"
labels = ["private_person"]
"#,
        )
        .unwrap();
        assert_eq!(prof.categories(), vec!["PERSON"]);
    }

    #[test]
    fn a_pattern_profile_still_advertises_its_declared_categories() {
        let prof = load_builtin("general").unwrap().unwrap();
        let cats = prof.categories();
        assert!(cats.contains(&"EMAIL".to_string()), "{cats:?}");
        assert!(cats.windows(2).all(|w| w[0] <= w[1]), "must be sorted: {cats:?}");
    }

    #[test]
    fn field_names_profile_is_opt_in_and_all_rules_are_structured() {
        assert!(!crate::config::RedactionConfig::default().profiles.iter().any(|name| name == "field_names_tw"));
        let profile = load_builtin("field_names_tw").unwrap().unwrap();
        let engine = crate::engine::RuleEngine::from_specs(profile.into_specs()).unwrap();
        assert_eq!(engine.rule_count(), 3);
        assert_eq!(engine.structured_rule_count(), 3);
        assert_eq!(engine.rule_catalogue().len(), 3);
    }

    #[test]
    fn unknown_profile_returns_none() {
        assert!(load_builtin("does_not_exist").unwrap().is_none());
    }

    #[test]
    fn taiwan_national_id_has_alnum_boundaries() {
        use crate::engine::RuleEngine;
        use crate::source::Source;

        let prof = load_builtin("taiwan_strict").unwrap().unwrap();
        let engine = RuleEngine::from_specs(prof.into_specs()).unwrap();
        let src = Source::ToolResult { tool_name: "x".into() };

        // A clean, delimited national ID still matches.
        let hits = engine.apply("id is A123456789 thanks", &src).unwrap();
        assert!(
            hits.iter().any(|m| m.span.original == "A123456789"),
            "well-formed national ID must match"
        );

        // A longer alnum run must NOT yield a national-ID substring match.
        let over = engine.apply("XA1234567890", &src).unwrap();
        assert!(
            !over.iter().any(|m| m.rule.category() == "TW_ID"),
            "national ID must not over-match inside a longer token, got {over:?}"
        );
    }

    fn assert_taiwan_golden(
        engine: &crate::engine::RuleEngine,
        input: &str,
        expected: &[(&str, &str)],
        masked: &str,
    ) {
        let source = crate::source::Source::ToolResult { tool_name: "golden".into() };
        let hits = engine.apply(input, &source).unwrap();
        let checked = engine.apply_checked(input, &source, &mut crate::rules::ScanBudget::default())
            .expect("golden inputs must not exhaust the scan budget");
        assert_eq!(
            hits.iter().map(|hit| (hit.rule.id(), &hit.span)).collect::<Vec<_>>(),
            checked.iter().map(|hit| (hit.rule.id(), &hit.span)).collect::<Vec<_>>(),
            "{input}",
        );
        let actual: Vec<_> = hits.iter()
            .map(|hit| (hit.rule.category(), hit.span.original.as_str()))
            .collect();
        assert_eq!(actual, expected, "{input}");
        let mut output = String::new();
        let mut cursor = 0;
        for (hit, (_, value)) in hits.into_iter().zip(expected) {
            let start = cursor + input.get(cursor..).unwrap().find(*value).unwrap();
            assert_eq!((hit.span.start, hit.span.end), (start, start + value.len()), "{input}");
            assert_eq!(input.get(hit.span.start..hit.span.end), Some(hit.span.original.as_str()));
            output.push_str(input.get(cursor..hit.span.start).unwrap());
            output.push_str(&format!("[{}]", hit.rule.category()));
            cursor = hit.span.end;
        }
        output.push_str(input.get(cursor..).unwrap());
        assert_eq!(output, masked, "{input}");
    }

    #[test]
    fn taiwan_profiles_preserve_exact_spans_after_embedded_digit_runs() {
        for name in ["taiwan_strict", "taiwan_minimal"] {
            let profile = load_builtin(name).unwrap().unwrap();
            let engine = crate::engine::RuleEngine::from_specs(profile.into_specs()).unwrap();
            let input = "訂單1234567890123456789012345。身分證7A1234567890。";
            assert_taiwan_golden(&engine, input, &[], input);
            assert_taiwan_golden(
                &engine,
                "訂單1234567890123456789012345。身分證A123456789。卡號4111 1111 1111 1111。",
                &[("TW_ID", "A123456789"), ("CREDIT_CARD", "4111 1111 1111 1111")],
                "訂單1234567890123456789012345。身分證[TW_ID]。卡號[CREDIT_CARD]。",
            );
        }
    }

    #[test]
    fn taiwan_card_rejected_prefix_and_fullwidth_golden() {
        for name in ["taiwan_strict", "taiwan_minimal"] {
            let profile = load_builtin(name).unwrap().unwrap();
            let engine = crate::engine::RuleEngine::from_specs(profile.into_specs()).unwrap();
            for (input, card, masked) in [
                ("2026 4111 1111 1111 1111", "4111 1111 1111 1111", "2026 [CREDIT_CARD]"),
                ("🙂2026 ４１１１ １１１１ １１１１ １１１１。", "４１１１ １１１１ １１１１ １１１１", "🙂2026 [CREDIT_CARD]。"),
                ("卡４１１１１１１１１１１１１１１１。", "４１１１１１１１１１１１１１１１", "卡[CREDIT_CARD]。"),
            ] {
                assert_taiwan_golden(&engine, input, &[("CREDIT_CARD", card)], masked);
            }
        }
    }

    #[test]
    fn taiwan_strict_wave0_golden_spans_and_categories() {
        let profile = load_builtin("taiwan_strict").unwrap().unwrap();
        assert_eq!(profile.meta.version, "1.1.0");
        let engine = crate::engine::RuleEngine::from_specs(profile.into_specs()).unwrap();
        let cases: &[(&str, &[(&str, &str)], &str)] = &[
            ("手機+886912345678。", &[("TW_MOBILE", "+886912345678")], "手機[TW_MOBILE]。"),
            ("電話(02)2345-6789。", &[("TW_LANDLINE", "(02)2345-6789")], "電話[TW_LANDLINE]。"),
            ("統編12345678。", &[("TW_BIZ_ID", "12345678")], "統編[TW_BIZ_ID]。"),
            ("聯絡alice@acme.com", &[("EMAIL", "alice@acme.com")], "聯絡[EMAIL]"),
            ("身分證A123456789", &[("TW_ID", "A123456789")], "身分證[TW_ID]"),
            ("0912-345-678,0912345678", &[("TW_MOBILE", "0912-345-678"), ("TW_MOBILE", "0912345678")], "[TW_MOBILE],[TW_MOBILE]"),
            ("Alice@Acme.com,alice@acme.com", &[("EMAIL", "Alice@Acme.com"), ("EMAIL", "alice@acme.com")], "[EMAIL],[EMAIL]"),
        ];
        for (input, expected, masked) in cases {
            assert_taiwan_golden(&engine, input, expected, masked);
        }
    }

    #[test]
    fn taiwan_profiles_cover_chinese_neighbors_and_adjacent_values() {
        let cases = [
            ("tw_mobile", "TW_MOBILE", "0912345678", "0923456789"),
            ("tw_landline", "TW_LANDLINE", "(02)2345-6789", "（03）234-5678"),
            ("tw_national_id", "TW_ID", "A123456789", "B223456789"),
            ("tw_company_id", "TW_BIZ_ID", "12345678", "23456789"),
            ("tw_nhi_card", "TW_NHI", "123456789012", "234567890123"),
            ("credit_card", "CREDIT_CARD", "4111-1111-1111-1111", "5555 5555 5555 4444"),
            ("email", "EMAIL", "alice@acme.com", "bob+work@sub.acme.com"),
        ];
        for name in ["taiwan_strict", "taiwan_minimal"] {
            let profile = load_builtin(name).unwrap().unwrap();
            assert_eq!(profile.meta.version, "1.1.0");
            let engine = crate::engine::RuleEngine::from_specs(profile.clone().into_specs()).unwrap();
            for (id, category, first, second) in cases {
                if !profile.rules.contains_key(id) {
                    continue;
                }
                assert_taiwan_golden(
                    &engine, &format!("前{first}後"), &[(category, first)],
                    &format!("前[{category}]後"),
                );
                assert_taiwan_golden(
                    &engine, &format!("{first},{second}"), &[(category, first), (category, second)],
                    &format!("[{category}],[{category}]"),
                );
            }
        }
    }

    #[test]
    fn taiwan_strict_phone_country_codes_and_parentheses() {
        let profile = load_builtin("taiwan_strict").unwrap().unwrap();
        let engine = crate::engine::RuleEngine::from_specs(profile.into_specs()).unwrap();
        for value in [
            "+886912345678", "886912345678", "+886-912-345-678",
            "+886 0912 345 678", "8860912345678", "0912 345 678",
        ] {
            assert_taiwan_golden(&engine, value, &[("TW_MOBILE", value)], "[TW_MOBILE]");
        }
        for value in [
            "(02)2345-6789", "（02）2345-6789", "02-2345-6789", "03 234 5678",
            "+886223456789", "886-2-2345-6789", "+886 (2) 2345-6789",
        ] {
            assert_taiwan_golden(&engine, value, &[("TW_LANDLINE", value)], "[TW_LANDLINE]");
        }
    }

    #[test]
    fn taiwan_profiles_reject_embedded_numbers_and_invalid_cards() {
        use crate::rules::{RegexRule, Rule};

        let samples = [
            ("tw_mobile", "0912345678"),
            ("tw_landline", "0223456789"),
            ("tw_national_id", "A123456789"),
            ("tw_company_id", "12345678"),
            ("tw_nhi_card", "123456789012"),
            ("credit_card", "4111111111111111"),
        ];
        for name in ["taiwan_strict", "taiwan_minimal"] {
            let profile = load_builtin(name).unwrap().unwrap();
            for spec in profile.clone().into_specs() {
                let Some((_, value)) = samples.iter().find(|(id, _)| *id == spec.id) else {
                    continue;
                };
                let rule = RegexRule::compile(spec).unwrap();
                for text in [format!("7{value}"), format!("{value}7")] {
                    assert!(rule.match_text(&text).unwrap().is_empty(), "{name}: {text}");
                }
                if rule.category() == "TW_ID" {
                    for text in ["XA123456789", "A123456789z"] {
                        assert!(rule.match_text(text).unwrap().is_empty(), "{name}: {text}");
                    }
                }
                if rule.category() == "CREDIT_CARD" {
                    for text in ["4111111111111112", "1234-5678-9012-3456"] {
                        assert!(rule.match_text(text).unwrap().is_empty(), "{name}: {text}");
                    }
                }
            }
            let engine = crate::engine::RuleEngine::from_specs(profile.into_specs()).unwrap();
            for text in [
                "數量42，金額1234567，日期2026-12-02。", "訂單1234567890123456789012345。",
                "0912345678901234567", "4111111111111112", "1234-5678-9012-3456",
            ] {
                assert_taiwan_golden(&engine, text, &[], text);
            }
        }
    }
}
