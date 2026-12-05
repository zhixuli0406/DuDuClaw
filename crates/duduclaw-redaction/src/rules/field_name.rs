//! Exact object-key rules for structured tool results.

use std::collections::HashSet;
use serde_json::Value;
use crate::error::{RedactionError, Result};
use crate::rules::{Match, RestoreScope, Rule, RuleKind, RuleSpec, ScanBudget};
use crate::rules::json_path::{push_token, MAX_PATH_DEPTH};

#[derive(Debug)]
pub struct FieldNameRule {
    spec: RuleSpec,
    names: HashSet<String>,
}

impl FieldNameRule {
    pub fn compile(spec: RuleSpec) -> Result<Self> {
        let RuleKind::FieldName { names } = &spec.kind else {
            return Err(RedactionError::rule_compile(&spec.id, "expected FieldName kind"));
        };
        if names.is_empty() || names.len() > 64
            || names.iter().any(|name| name.trim().is_empty() || name.len() > 512)
        {
            return Err(RedactionError::rule_compile(
                &spec.id, "field names require 1..64 non-empty keys of at most 512 bytes",
            ));
        }
        // Only fold ASCII case: spaces, punctuation and Unicode are literal.
        let names = names.iter().map(|name| name.to_ascii_lowercase()).collect();
        Ok(Self { spec, names })
    }

    /// The pipeline validates size/depth before resolution; keep this walk
    /// bounded as well for engine callers inspecting untrusted samples.
    pub fn resolve_pointers(&self, value: &Value) -> Vec<String> {
        let mut pending = vec![(String::new(), value, 0)];
        let mut hits = Vec::new();
        while let Some((pointer, node, depth)) = pending.pop() {
            if depth >= MAX_PATH_DEPTH { continue; }
            match node {
                Value::Object(map) => {
                    for (key, child) in map.iter().rev() {
                        let child_pointer = push_token(&pointer, key);
                        if self.names.contains(&key.to_ascii_lowercase()) {
                            hits.push(child_pointer);
                        } else {
                            pending.push((child_pointer, child, depth + 1));
                        }
                    }
                }
                Value::Array(array) => {
                    for (index, child) in array.iter().enumerate().rev() {
                        pending.push((push_token(&pointer, &index.to_string()), child, depth + 1));
                    }
                }
                _ => {}
            }
        }
        hits
    }
}

impl Rule for FieldNameRule {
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

    fn match_text_checked(&self, _text: &str, budget: &mut ScanBudget) -> Result<Vec<Match>> {
        // No text search or result allocation: only charge the dispatch.
        budget.search(1)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(names: &[&str]) -> RuleSpec {
        let mut spec: RuleSpec = toml::from_str("type = 'field_name'\ncategory = 'EMAIL'\nnames = ['email']").unwrap();
        spec.kind = RuleKind::FieldName { names: names.iter().map(|s| s.to_string()).collect() };
        spec
    }

    #[test]
    fn field_name_exact_ascii_case_and_escaped_pointers() {
        let rule = FieldNameRule::compile(spec(&["EMAIL", "信箱", "a/b~c", "Ä"])).unwrap();
        let value = serde_json::json!({"items": [{"Email": 123, "信箱": "x", "a/b~c": true,
            "other_email": "keep", "email_address": "keep", " email ": "keep", "ä": "keep"}]});
        let hits = rule.resolve_pointers(&value);
        assert_eq!(hits.len(), 3);
        for pointer in ["/items/0/Email", "/items/0/信箱", "/items/0/a~1b~0c"] {
            assert!(hits.iter().any(|hit| hit == pointer), "{hits:?}");
        }
        assert!(rule.match_text("Email: x").unwrap().is_empty());
    }

    #[test]
    fn field_name_invalid_config_fails_closed() {
        for names in [vec![], vec![""], vec!["   "]] {
            assert!(FieldNameRule::compile(spec(&names)).is_err());
        }
        assert!(FieldNameRule::compile(spec(&[&"字".repeat(513)])).is_err());
        assert!(FieldNameRule::compile(spec(&vec!["email"; 65])).is_err());
        let mut wrong = spec(&["email"]);
        wrong.kind = RuleKind::Regex { pattern: "x".into() };
        assert!(FieldNameRule::compile(wrong).is_err());
    }
}
