//! `type = "ner"` — model-backed detection of shapeless PII.
//!
//! One `[rules.<id>]` block with `type = "ner"` compiles into **one rule per
//! requested label**, each carrying its own DuDuClaw category. That is what
//! lets the rest of the pipeline stay unchanged: `Rule::category()` is a
//! single string, source filters are per-category, and an operator who only
//! wants names can write `labels = ["private_person"]`.
//!
//! The eight rules share one [`NerEngine`], and the engine caches by text, so
//! the eight `match_text` calls a single turn makes cost **one** inference.
//!
//! The spec's own `category` field is not used: each match is categorised by
//! the label the model assigned it (design §5). It stays in the schema
//! because every other rule kind needs it.

use std::sync::Arc;

use crate::error::{RedactionError, Result};
use crate::ner::decode::RawSpan;
use crate::ner::install::InstallDirs;
use crate::ner::labels::{self, NerLabel};
use crate::ner::runtime::NerEngine;
use crate::ner::NerConfig;
use crate::rules::{Match, RestoreScope, Rule, RuleKind, RuleSpec, ScanBudget};

/// One label's worth of a compiled `ner` rule.
#[derive(Debug)]
pub struct NerRule {
    spec: RuleSpec,
    label: &'static str,
    engine: NerEngine,
    min_chars: usize,
    max_chars: usize,
}

impl NerRule {
    /// Compile a `ner` spec into one rule per requested label.
    ///
    /// **Fail-closed.** An uninstalled model, an unknown label, or an
    /// unsupported platform is an `Err`, which the engine turns into a
    /// load failure and the gateway into the poison state. It never returns
    /// an empty vector — a rule that matches nothing looks exactly like a
    /// working one at runtime, which is the failure mode this whole pipeline
    /// exists to avoid.
    pub fn compile(
        spec: RuleSpec,
        dirs: &InstallDirs,
        config: &NerConfig,
    ) -> Result<Vec<Arc<dyn Rule>>> {
        let (requested, min_chars, max_chars) = match &spec.kind {
            RuleKind::Ner {
                labels,
                min_chars,
                max_chars,
            } => (
                labels.clone(),
                min_chars.unwrap_or(config.min_chars),
                max_chars.unwrap_or(config.max_chars),
            ),
            other => {
                return Err(RedactionError::rule_compile(
                    &spec.id,
                    format!("expected Ner kind, got {other:?}"),
                ));
            }
        };

        let resolved: Vec<&'static NerLabel> = labels::resolve_labels(&requested)
            .map_err(|e| RedactionError::rule_compile(&spec.id, e))?;

        let engine = NerEngine::open(dirs, config)
            .map_err(|e| RedactionError::rule_compile(&spec.id, e.to_string()))?;

        // A max_chars under the min is a config mistake that would silently
        // disable the rule; clamp so the rule still works and the operator's
        // intent (a long minimum) is honoured.
        let max_chars = max_chars.max(min_chars.max(1));

        let mut out: Vec<Arc<dyn Rule>> = Vec::with_capacity(resolved.len());
        for label in resolved {
            let mut per_label = spec.clone();
            per_label.category = label.category.to_string();
            out.push(Arc::new(NerRule {
                spec: per_label,
                label: label.model_label,
                engine: engine.clone(),
                min_chars,
                max_chars,
            }));
        }
        Ok(out)
    }

    /// The model label this rule surfaces.
    pub fn label(&self) -> &str {
        self.label
    }
}

impl Rule for NerRule {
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

    fn match_text_checked(&self, text: &str, budget: &mut ScanBudget) -> Result<Vec<Match>> {
        budget.search(text.len())?;
        let chars = text.chars().count();
        if chars < self.min_chars {
            return Ok(Vec::new());
        }
        // Charge the input before invoking the model/cache, then bound the
        // conversion of model spans into owned rule matches separately.
        budget.search(text.len())?;
        let spans = match self.engine.spans(text, self.max_chars) {
            Ok(s) => s,
            Err(e) => {
                // Propagate inference failures so disclosure callers withhold
                // the input instead of treating an incomplete scan as clean.
                tracing::error!(
                    rule = %self.spec.id,
                    label = %self.label,
                    chars,
                    error = %e,
                    "NER inference failed — this text was not scanned by the model"
                );
                return Err(RedactionError::config("NER inference failed"));
            }
        };
        match_spans(text, &spans, self.label, budget)
    }

    fn engine_kind(&self) -> &'static str {
        "ner"
    }

    fn model_revision(&self) -> Option<&str> {
        Some(self.engine.model_revision())
    }
}

/// Keep result conversion independently testable without loading the model.
fn match_spans(text: &str, spans: &[RawSpan], label: &str, budget: &mut ScanBudget) -> Result<Vec<Match>> {
    let mut matches = Vec::new();
    for span in spans {
        budget.search(1)?;
        if span.label != label {
            continue;
        }
        budget.search(8)?;
        let (start, end) = crate::ner::safe_bounds(text, span.start, span.end);
        if end <= start {
            continue;
        }
        budget.search(end - start)?;
        budget.candidate()?;
        matches.push(Match {
            start,
            end,
            original: text[start..end].to_string(),
        });
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ner::{DEFAULT_MAX_CHARS, DEFAULT_MIN_CHARS, DEFAULT_NER_PRIORITY};

    fn spec(labels: Vec<String>) -> RuleSpec {
        RuleSpec {
            id: "ai_pii".into(),
            category: "PII".into(),
            restore_scope: RestoreScope::Owner,
            priority: DEFAULT_NER_PRIORITY,
            cross_session_stable: false,
            apply_to_system_prompt: false,
            enabled: true,
            boundary: Default::default(),
            checksum: Default::default(),
            kind: RuleKind::Ner {
                labels,
                min_chars: None,
                max_chars: None,
            },
        }
    }

    #[test]
    fn model_span_conversion_stops_at_shared_budget() {
        let spans: Vec<RawSpan> = (0..10).map(|_| RawSpan {
            label: "private_person".into(), start: 0, end: 3,
        }).collect();
        let mut budget = ScanBudget { candidates: 2, ..Default::default() };
        let work = budget.work;
        let error = match_spans("台", &spans, "private_person", &mut budget).unwrap_err();
        assert!(error.to_string().contains("match budget"));
        assert_eq!(budget.candidates, 0);
        // Only the permitted matches and one refused candidate are visited.
        assert_eq!(budget.work, work - 3 * (1 + 8 + 3));

        let mut budget = ScanBudget { work: 2, ..Default::default() };
        let limit = budget.candidates;
        let error = match_spans("台", &spans, "private_address", &mut budget).unwrap_err();
        assert!(error.to_string().contains("work budget"));
        assert_eq!(budget.candidates, limit);
    }

    #[test]
    fn model_span_conversion_preserves_labels_and_utf8_bounds() {
        let text = "İ王小明";
        let spans = [
            RawSpan { label: "private_person".into(), start: 3, end: 10 },
            RawSpan { label: "private_address".into(), start: 0, end: text.len() },
            RawSpan { label: "private_person".into(), start: text.len(), end: text.len() },
        ];
        let mut budget = ScanBudget { candidates: 1, ..Default::default() };
        assert_eq!(match_spans(text, &spans, "private_person", &mut budget).unwrap(), vec![
            Match { start: 2, end: text.len(), original: "王小明".into() },
        ]);
        assert_eq!(budget.candidates, 0);
    }

    #[test]
    fn compile_fails_closed_when_the_model_is_not_installed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dirs = InstallDirs::under_home(tmp.path());
        let err = NerRule::compile(spec(vec![]), &dirs, &NerConfig::default()).unwrap_err();
        match err {
            RedactionError::RuleCompile { rule_id, reason } => {
                assert_eq!(rule_id, "ai_pii");
                assert!(!reason.is_empty());
            }
            other => panic!("expected a rule-compile error, got {other:?}"),
        }
    }

    #[test]
    fn compile_rejects_an_unknown_label_before_touching_the_model() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dirs = InstallDirs::under_home(tmp.path());
        let err = NerRule::compile(spec(vec!["private_persons".into()]), &dirs, &NerConfig::default())
            .unwrap_err();
        assert!(format!("{err}").contains("private_persons"), "{err}");
    }

    #[test]
    fn compile_rejects_a_non_ner_spec() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dirs = InstallDirs::under_home(tmp.path());
        let mut s = spec(vec![]);
        s.kind = RuleKind::Regex { pattern: "a".into() };
        let err = NerRule::compile(s, &dirs, &NerConfig::default()).unwrap_err();
        assert!(format!("{err}").contains("expected Ner kind"), "{err}");
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        assert_eq!(DEFAULT_MIN_CHARS, 24);
        assert_eq!(DEFAULT_MAX_CHARS, 32_000);
        assert_eq!(DEFAULT_NER_PRIORITY, 30);
    }
}
