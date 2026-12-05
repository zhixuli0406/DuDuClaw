//! Category-specific canonical values for token HMAC input only.
//!
//! The vault must retain the matched original. Invalid candidates fall back
//! to trimming Unicode whitespace; no partial normalisation is applied.

/// Canonicalise a matched value using the fixed category table. This does not
/// detect PII or change a rule's scope, and must not be used as a log value.
pub fn normalize(category: &str, original: &str) -> String {
    let trimmed = original.trim();
    let candidate = match category {
        "TW_MOBILE" | "TW_LANDLINE" => {
            let compact: String = trimmed.chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '.' | '(' | ')' | '（' | '）'))
                .map(|c| ascii_digit(c).unwrap_or(c))
                .collect();
            let number = if let Some(rest) = compact.strip_prefix("+886")
                .or_else(|| compact.strip_prefix("886"))
            {
                format!("0{}", rest.strip_prefix('0').unwrap_or(rest))
            } else {
                compact
            };
            let mut chars = number.chars();
            let first = chars.next();
            let second = chars.next();
            let valid = first == Some('0') && number.chars().all(|c| c.is_ascii_digit())
                && match category {
                    "TW_MOBILE" => second == Some('9') && number.len() == 10,
                    _ => matches!(second, Some('2'..='8')) && (8..=10).contains(&number.len()),
                };
            valid.then_some(number)
        }
        "EMAIL" => {
            trimmed.split_once('@').filter(|(_, domain)| !domain.contains('@'))
                .map(|(local, domain)| format!("{local}@{}", domain.to_ascii_lowercase()))
        }
        "TW_ID" => {
            let id: String = trimmed.chars().filter(|c| !c.is_whitespace())
                .map(|c| c.to_ascii_uppercase()).collect();
            let mut chars = id.chars();
            let valid = matches!(chars.next(), Some('A'..='Z'))
                && matches!(chars.next(), Some('1' | '2'))
                && id.len() == 10 && chars.all(|c| c.is_ascii_digit());
            valid.then_some(id)
        }
        "CREDIT_CARD" | "TW_NHI" | "TW_BIZ_ID" => {
            let mut conforming = true;
            let digits: String = trimmed.chars().filter_map(|c| {
                if matches!(c, ' ' | '-' | '\u{3000}' | '\u{FF0D}') {
                    None
                } else if let Some(digit) = ascii_digit(c) {
                    Some(digit)
                } else {
                    conforming = false;
                    Some(c)
                }
            }).collect();
            let length = match category {
                "CREDIT_CARD" => 16,
                "TW_NHI" => 12,
                _ => 8,
            };
            (conforming && digits.len() == length && digits.chars().all(|c| c.is_ascii_digit()))
                .then_some(digits)
        }
        _ => None,
    };
    candidate.unwrap_or_else(|| trimmed.to_string())
}

fn ascii_digit(c: char) -> Option<char> {
    match c {
        '0'..='9' => Some(c),
        '０'..='９' => char::from_u32('0' as u32 + c as u32 - '０' as u32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn normalize_mobile_formats() {
        for value in [
            "0912345678", "0912-345-678", "０９１２３４５６７８",
            "+886912345678", "886912345678", "+8860912345678", "8860912345678",
            "\u{3000}+８８６（０）９１２.３４５.６７８\u{3000}", "(0912) 345\t678",
        ] {
            assert_eq!(normalize("TW_MOBILE", value), "0912345678");
        }
    }

    #[test]
    fn normalize_landline_formats_and_lengths() {
        for value in ["0223456789", "(02)2345-6789", "（０２）２３４５.６７８９",
            "+886 2 2345 6789", "886223456789", "+886(02)2345.6789", "8860223456789"]
        {
            assert_eq!(normalize("TW_LANDLINE", value), "0223456789");
        }
        for value in ["02123456", "031234567", "0812345678"] {
            assert_eq!(normalize("TW_LANDLINE", value), value);
        }
    }

    #[test]
    fn normalize_email_and_id() {
        assert_eq!(normalize("EMAIL", "\u{3000}Alice@Acme.COM\n"), "Alice@acme.com");
        assert_eq!(normalize("EMAIL", "Éric@EXAMPLE.COM"), "Éric@example.com");
        assert_ne!(normalize("EMAIL", "Admin@corp.example"), normalize("EMAIL", "admin@corp.example"));
        // The contract requires exactly one @, not a deliverability check.
        assert_eq!(normalize("EMAIL", "A@"), "A@");
        assert_eq!(normalize("TW_ID", " a 1２3456789 "), "a 1２3456789");
        assert_eq!(normalize("TW_ID", "\u{3000}a 1234\t56789\n"), "A123456789");
        assert_eq!(normalize("TW_ID", "z223456789"), "Z223456789");
    }

    #[test]
    fn normalize_digit_categories() {
        for (category, value, expected) in [
            ("CREDIT_CARD", "４１１１-１１１１ １１１１-１１１１", "4111111111111111"),
            ("TW_NHI", "１２３４ ５６７８-９０１２", "123456789012"),
            ("TW_BIZ_ID", "１２３４-５６７８", "12345678"),
        ] {
            assert_eq!(normalize(category, value), expected);
            assert_eq!(normalize(category, expected), expected);
        }
    }

    #[test]
    fn normalize_digit_categories_preserves_nonconforming_values() {
        for category in ["CREDIT_CARD", "TW_NHI", "TW_BIZ_ID"] {
            let digits = match category {
                "CREDIT_CARD" => "1234567890123456",
                "TW_NHI" => "123456789012",
                _ => "12345678",
            };
            let with_letters = match category {
                "CREDIT_CARD" => "1234AB567890123456",
                "TW_NHI" => "1234AB56789012",
                _ => "1234AB5678",
            };
            assert_eq!(normalize(category, with_letters), with_letters);
            assert_ne!(normalize(category, with_letters), normalize(category, digits));
        }
    }

    #[test]
    fn normalize_digit_categories_strips_only_specified_separators() {
        for (category, value, expected) in [
            ("CREDIT_CARD", "１２３４-５６７８ ９０１２－３４５６", "1234567890123456"),
            ("TW_NHI", "１２３４　５６７８-９０１２", "123456789012"),
            ("TW_BIZ_ID", "１２３４－５６７８", "12345678"),
        ] {
            assert_eq!(normalize(category, value), expected);
        }
    }

    #[test]
    fn normalize_invalid_candidates_only_trim() {
        for (category, values) in [
            ("TW_MOBILE", vec!["09-123", "+88609123456789", "+88600912345678", "0912345678 ext 1",
                "＋８８６９１２３４５６７８", "0912/345678", "0912😀345678", "0812345678"]),
            ("TW_LANDLINE", vec!["(01)23456789", "(09)23456789", "(02)12345", "(02)123456789",
                "+886(02)23456789 ext 1", "(０２)２３４５．６７８９"]),
            ("EMAIL", vec!["Alice.Acme.COM", "Alice@@Acme.COM"]),
            ("TW_ID", vec!["a 323456789", "ab12345678", "a12345678", "a1234567890", "Ａ１２３４５６７８９"]),
            ("CREDIT_CARD", vec!["4111-1111-1111-111", "4111-1111-1111-11111"]),
            ("TW_NHI", vec!["1234-5678-901", "1234-5678-90123"]),
            ("TW_BIZ_ID", vec!["1234-567", "1234-56789", "١٢٣٤٥٦٧٨"]),
        ] {
            for value in values {
                assert_eq!(normalize(category, &format!("\u{3000}\t{value}\n")), value);
            }
        }
    }

    #[test]
    fn normalize_other_categories_only_trim() {
        for category in ["DB_FIELD", "PERSON", "CUSTOM", "EMAIL_ALIAS", "tw_mobile"] {
            assert_eq!(normalize(category, "\u{3000} 王 小明😀 ０９１２-ABC \n"), "王 小明😀 ０９１２-ABC");
        }
        for category in ["TW_MOBILE", "TW_LANDLINE", "EMAIL", "TW_ID", "CREDIT_CARD", "TW_NHI", "TW_BIZ_ID", "PERSON"] {
            assert_eq!(normalize(category, "\u{3000}\t\n"), "");
        }
    }
}
