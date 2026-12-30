//! Bounded second-stage ranking over already-authorized candidates.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::normalize::{Term, latin_word_offsets, match_form, query_terms};

pub const DEFAULT_CANDIDATES: usize = 30;
pub const MAX_CANDIDATES: usize = 50;
pub const MAX_QUERY_CHARS: usize = 512;
const MAX_PASSAGE_CHARS: usize = 2_000;
const MAX_LABEL_CHARS: usize = 256;
const DEFAULT_MIN_SCORE: f64 = 0.18;
const VECTOR_CONFIDENCE_FLOOR: f32 = 0.80;
const VECTOR_STRONG_SCORE: f32 = 0.90;
const VECTOR_MEDIAN_GAP: f32 = 0.05;
const LEXICAL_PEAK_GAP: f32 = 0.08;
const QUERY_FOCUS_BONUS: f32 = 0.12;
const PROXIMITY_BYTES: usize = 96;
const INLINE_SECTION_LABEL_LIMIT: usize = 6;
const CORROBORATING_SCORE_RATIO: f32 = 0.75;
pub const BACKENDS: &[&str] = &["lexical", "external"];
pub const NO_RELEVANT_GUIDANCE: &str = "Report that the knowledge base has no relevant data. Do not use unrelated passages to construct an answer.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Lexical,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchSettings {
    pub rerank_enabled: bool,
    pub rerank_candidates: usize,
    pub abstention_enabled: bool,
    pub min_relevance_score: f64,
    pub backend: Backend,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            rerank_enabled: true,
            rerank_candidates: DEFAULT_CANDIDATES,
            abstention_enabled: true,
            min_relevance_score: DEFAULT_MIN_SCORE,
            backend: Backend::Lexical,
        }
    }
}

impl SearchSettings {
    pub fn candidate_limit(self) -> usize {
        self.rerank_candidates.clamp(1, MAX_CANDIDATES)
    }

    pub fn legacy(self) -> bool {
        !self.rerank_enabled && !self.abstention_enabled
    }

    fn from_table(table: &toml::Table) -> Self {
        let defaults = Self::default();
        let flag = |key, default| {
            table
                .get(key)
                .and_then(toml::Value::as_bool)
                .unwrap_or(default)
        };
        Self {
            rerank_enabled: flag("rerank_enabled", defaults.rerank_enabled),
            abstention_enabled: flag("abstention_enabled", defaults.abstention_enabled),
            rerank_candidates: table
                .get("rerank_candidates")
                .and_then(toml::Value::as_integer)
                .filter(|n| (1..=MAX_CANDIDATES as i64).contains(n))
                .map_or(DEFAULT_CANDIDATES, |n| n as usize),
            min_relevance_score: table
                .get("min_relevance_score")
                .and_then(score_number)
                .filter(|n| (0.0..=1.0).contains(n))
                .unwrap_or(DEFAULT_MIN_SCORE),
            backend: match table.get("reranker").and_then(toml::Value::as_str) {
                Some("external") => Backend::External,
                _ => Backend::Lexical,
            },
        }
    }

    pub(crate) fn from_knowledge(table: &toml::Table) -> Self {
        table
            .get("search")
            .and_then(toml::Value::as_table)
            .map_or_else(Self::default, Self::from_table)
    }
}

fn score_number(value: &toml::Value) -> Option<f64> {
    value
        .as_float()
        .or_else(|| value.as_integer().map(|n| n as f64))
}

/// The config editor rejects invalid explicit settings. The runtime reader
/// falls back per key so manually edited files retain safe defaults.
pub fn validate_config(root: &toml::Table) -> Result<(), String> {
    let Some(value) = root.get("knowledge").and_then(|t| t.get("search")) else {
        return Ok(());
    };
    let table = value
        .as_table()
        .ok_or("[knowledge] search must be a table")?;
    if let Some(n) = table.get("rerank_candidates")
        && !n
            .as_integer()
            .is_some_and(|n| (1..=MAX_CANDIDATES as i64).contains(&n))
    {
        return Err(format!(
            "[knowledge.search] rerank_candidates must be an integer between 1 and {MAX_CANDIDATES}"
        ));
    }
    if let Some(n) = table.get("min_relevance_score")
        && !score_number(n).is_some_and(|n| (0.0..=1.0).contains(&n))
    {
        return Err(
            "[knowledge.search] min_relevance_score must be a finite number between 0 and 1".into(),
        );
    }
    for key in ["rerank_enabled", "abstention_enabled"] {
        if table.get(key).is_some_and(|v| !v.is_bool()) {
            return Err(format!("[knowledge.search] {key} must be true or false"));
        }
    }
    if table
        .get("reranker")
        .is_some_and(|v| !v.as_str().is_some_and(|s| BACKENDS.contains(&s)))
    {
        return Err("[knowledge.search] reranker must be lexical or external".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelevanceStatus {
    Found,
    NoRelevantData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbstentionReason {
    NoCandidates,
    BelowScoreFloor,
    WeakDistribution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relevance {
    pub relevance_status: RelevanceStatus,
    pub abstained: bool,
    pub reranked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abstention_reason: Option<AbstentionReason>,
}

impl Default for Relevance {
    fn default() -> Self {
        Self::new(false, None)
    }
}

impl Relevance {
    pub fn new(reranked: bool, reason: Option<AbstentionReason>) -> Self {
        let abstained = reason.is_some();
        Self {
            relevance_status: if abstained {
                RelevanceStatus::NoRelevantData
            } else {
                RelevanceStatus::Found
            },
            abstained,
            reranked,
            abstention_reason: reason,
        }
    }
}

pub struct Candidate<'a> {
    pub title: &'a str,
    pub heading: &'a str,
    pub passage: &'a str,
    /// Calibrated first-stage score in [0, 1].
    pub first_stage: f32,
    pub cosine: Option<f32>,
}

/// Opt-in second-stage implementation, for example an in-process ONNX model.
/// Receives bounded, authorized text. Return None to use lexical ranking for
/// the whole batch. Providers are installed by the caller, never by config.
pub trait Reranker: Send + Sync {
    fn scores(&self, query: &str, candidates: &[Candidate<'_>]) -> Option<Vec<f32>>;
}

pub struct Ranked {
    /// Candidate offsets in presentation order.
    pub indices: Vec<usize>,
    pub relevance: Relevance,
}

#[derive(Default)]
struct Evidence {
    confidence: f32,
    focused_terms: bool,
    coverage: f32,
    matched_terms: usize,
    phrase_chars: usize,
    semantic: bool,
}

fn prefix(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| duduclaw_core::truncate_bytes(text, end))
}

fn clean_unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Feature {
    Word,
    Bigram,
    Phrase,
}

fn features(query: &str) -> Vec<(String, Feature)> {
    let mut ordered = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |text: String, kind| {
        if seen.insert((text.clone(), kind)) {
            ordered.push((text, kind));
        }
    };
    for term in query_terms(query) {
        match term {
            Term::Latin(word) if word.chars().count() >= 2 => push(word, Feature::Word),
            Term::Cjk(run) => {
                let chars: Vec<_> = run.chars().collect();
                for window in chars.windows(2) {
                    push(window.iter().collect(), Feature::Bigram);
                }
                for size in 3..=5 {
                    for window in chars.windows(size) {
                        push(window.iter().collect(), Feature::Phrase);
                    }
                }
            }
            _ => {}
        }
    }
    ordered
}

fn candidate_evidence(
    features: &[(String, Feature)],
    candidate: &Candidate<'_>,
    cosine_median: f32,
) -> Evidence {
    let title = match_form(candidate.title);
    let heading = match_form(candidate.heading);
    let passage = match_form(candidate.passage);
    let mut label_words = HashSet::new();
    let mut body_words = HashMap::new();
    if features.iter().any(|(_, kind)| *kind == Feature::Word) {
        label_words.extend(
            latin_word_offsets(&title)
                .chain(latin_word_offsets(&heading))
                .map(|(word, _)| word),
        );
        for (word, start) in latin_word_offsets(&passage) {
            body_words.entry(word).or_insert(start);
        }
    }
    let section = heading.rsplit(" > ").next().unwrap_or(&heading);
    let inline_sections: Vec<_> = passage
        .lines()
        .filter_map(|line| line.trim().split_once(':').map(|(label, _)| label.trim()))
        .filter(|label| {
            label.chars().count() <= INLINE_SECTION_LABEL_LIMIT
                && label.chars().all(crate::normalize::is_cjk)
        })
        .collect();
    let mut section_matched = false;
    let mut matched = 0;
    let mut labels = 0;
    let mut terms: usize = 0;
    let mut longest = 0;
    let mut head_matched = false;
    let mut head_anchored = false;
    let mut locations = Vec::new();
    let mut cjk_locations = Vec::new();
    for (index, (text, kind)) in features.iter().enumerate() {
        let (label, body) = if *kind == Feature::Word {
            (label_words.contains(text), body_words.get(text).copied())
        } else {
            (
                title.contains(text) || heading.contains(text),
                passage.find(text),
            )
        };
        if *kind == Feature::Phrase {
            if label || body.is_some() {
                longest = longest.max(text.chars().count());
            }
            continue;
        }
        terms += 1;
        labels += usize::from(label);
        let term_matched = label || body.is_some();
        matched += usize::from(term_matched);
        let section_match = *kind == Feature::Bigram
            && (section.contains(text)
                || inline_sections.iter().any(|label| label.starts_with(text)));
        section_matched |= section_match;
        if index == 0 && *kind == Feature::Bigram && term_matched {
            head_matched = true;
            let snippet = passage.trim();
            let bare_heading = title.is_empty()
                && heading.is_empty()
                && snippet.starts_with(text)
                && snippet.chars().count() <= 24
                && snippet.chars().all(crate::normalize::is_cjk);
            head_anchored = label || bare_heading || section_match;
        }
        locations.extend(body);
        if *kind == Feature::Bigram {
            cjk_locations.extend(body);
        }
    }
    locations.sort_unstable();
    let near = locations
        .windows(2)
        .filter(|w| w[1] - w[0] <= PROXIMITY_BYTES)
        .count();
    cjk_locations.sort_unstable();
    // Two distinct CJK bigrams in one small span can anchor a match even
    // when a question starts with generic wording.
    let clustered_topic = cjk_locations
        .windows(2)
        .any(|w| (6..=PROXIMITY_BYTES).contains(&(w[1] - w[0])));
    let coverage = matched as f32 / terms.max(1) as f32;
    // An explicit local section label identifies what this passage is
    // about. Count it in the raw structure signal for every candidate.
    let label_coverage = if section_matched {
        1.0
    } else {
        labels as f32 / terms.max(1) as f32
    };
    let phrase = longest as f32 / 5.0;
    let proximity = near as f32 / terms.saturating_sub(1).max(1) as f32;
    let lexical = 0.57 * coverage + 0.27 * phrase + 0.08 * label_coverage + 0.08 * proximity;
    let semantic = candidate.cosine.is_some_and(|s| {
        s >= VECTOR_CONFIDENCE_FLOOR
            && (s >= VECTOR_STRONG_SCORE || s >= cosine_median + VECTOR_MEDIAN_GAP)
    });
    let semantic_score = candidate
        .cosine
        .filter(|_| semantic)
        .map_or(0.0, |s| 0.42 + 0.5 * (s - VECTOR_CONFIDENCE_FLOOR));
    Evidence {
        confidence: lexical.max(semantic_score),
        // One interior occurrence of the leading bigram is not a topic
        // anchor. A lone term needs a structural position in the passage.
        focused_terms: (head_matched && terms > 2 && (matched >= 2 || head_anchored))
            || clustered_topic,
        coverage,
        matched_terms: matched,
        phrase_chars: longest,
        semantic,
    }
}

/// Select a ranked prefix. Confidence is independent of first-stage rank and
/// optional model scores: either can improve order, but cannot authenticate
/// a weak result. Weaker lexical and semantic signals need separation from
/// the rest of their candidate distribution.
pub fn rank(
    query: &str,
    candidates: &[Candidate<'_>],
    settings: SearchSettings,
    external: Option<&dyn Reranker>,
) -> Ranked {
    let query = prefix(query, MAX_QUERY_CHARS);
    if candidates.is_empty() || query.trim().is_empty() {
        return Ranked {
            indices: Vec::new(),
            relevance: Relevance::new(false, Some(AbstentionReason::NoCandidates)),
        };
    }
    if settings.legacy() {
        return Ranked {
            indices: (0..candidates.len()).collect(),
            relevance: Relevance::new(false, None),
        };
    }
    let candidate_count = candidates.len();
    let candidates: Vec<_> = candidates
        .iter()
        .take(settings.candidate_limit())
        .map(|c| Candidate {
            title: prefix(c.title, MAX_LABEL_CHARS),
            heading: prefix(c.heading, MAX_LABEL_CHARS),
            passage: prefix(c.passage, MAX_PASSAGE_CHARS),
            first_stage: clean_unit(c.first_stage),
            cosine: c
                .cosine
                .filter(|s| s.is_finite())
                .map(|s| s.clamp(-1.0, 1.0)),
        })
        .collect();
    let features = features(query);
    let mut cosines: Vec<_> = candidates.iter().filter_map(|c| c.cosine).collect();
    cosines.sort_by(f32::total_cmp);
    let cosine_median = cosines
        .get(cosines.len().saturating_sub(1) / 2)
        .copied()
        .unwrap_or(0.0);
    let evidence: Vec<_> = candidates
        .iter()
        .map(|c| candidate_evidence(&features, c, cosine_median))
        .collect();
    let floor = if (0.0..=1.0).contains(&settings.min_relevance_score) {
        settings.min_relevance_score as f32
    } else {
        DEFAULT_MIN_SCORE as f32
    };
    let mut distribution: Vec<_> = evidence.iter().map(|e| e.confidence).collect();
    distribution.sort_by(f32::total_cmp);
    // Compare with the lower median of the other candidates. An isolated
    // exact phrase can answer a long query whose unmatched words would
    // otherwise dilute its coverage. Incidental short terms still need
    // broader coverage, and flat weak distributions still abstain.
    let background = if distribution.len() > 1 {
        distribution[(distribution.len() - 2) / 2]
    } else {
        0.0
    };
    let primary = |e: &Evidence| {
        e.confidence >= floor && (e.semantic || e.coverage >= 0.12 || e.phrase_chars >= 3)
    };
    let found_primary = evidence.iter().any(|e| {
        primary(e)
            && (e.semantic || e.coverage >= 0.35 || e.confidence >= background + LEXICAL_PEAK_GAP)
    });
    // Additional CJK topic evidence can confirm a sparse match without
    // raising the background median or reordering candidates that
    // qualified on their broader match.
    let focused = |e: &Evidence| {
        let focused_score = clean_unit(e.confidence + QUERY_FOCUS_BONUS);
        e.focused_terms
            && e.coverage >= 0.12
            && focused_score >= floor
            && e.confidence >= background + LEXICAL_PEAK_GAP
    };
    let found = found_primary || evidence.iter().any(focused);
    let reason = if settings.abstention_enabled && !found {
        Some(if distribution[distribution.len() - 1] < floor {
            AbstentionReason::BelowScoreFloor
        } else {
            AbstentionReason::WeakDistribution
        })
    } else {
        None
    };
    if reason.is_some() {
        return Ranked {
            indices: Vec::new(),
            relevance: Relevance::new(false, reason),
        };
    }

    let mut indices: Vec<_> = (0..candidates.len())
        .filter(|&i| {
            let e = &evidence[i];
            !settings.abstention_enabled
                || primary(e)
                || focused(e)
                || (e.confidence >= floor * CORROBORATING_SCORE_RATIO
                    && e.matched_terms >= 2
                    && e.coverage >= 0.12)
        })
        .collect();
    if settings.rerank_enabled {
        let external_scores = external
            .filter(|_| settings.backend == Backend::External)
            .and_then(|e| e.scores(query, &candidates))
            .filter(|scores| {
                scores.len() == candidates.len()
                    && scores
                        .iter()
                        .all(|s| s.is_finite() && (0.0..=1.0).contains(s))
            });
        let score = |i: usize| {
            let local = 0.85 * evidence[i].confidence + 0.15 * candidates[i].first_stage;
            external_scores
                .as_ref()
                .map_or(local, |scores| 0.5 * local + 0.5 * scores[i])
        };
        let secondary = |i: usize| {
            settings.abstention_enabled
                && if found_primary {
                    !primary(&evidence[i])
                } else {
                    !focused(&evidence[i])
                }
        };
        indices.sort_by(|&a, &b| {
            secondary(a)
                .cmp(&secondary(b))
                .then_with(|| score(b).total_cmp(&score(a)))
                .then(a.cmp(&b))
        });
    }
    if !settings.abstention_enabled {
        indices.extend(candidates.len()..candidate_count);
    }
    Ranked {
        indices,
        relevance: Relevance::new(settings.rerank_enabled, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(passage: &str) -> Candidate<'_> {
        Candidate {
            title: "",
            heading: "",
            passage,
            first_stage: 0.5,
            cosine: None,
        }
    }

    fn default_rank(query: &str, hits: &[Candidate<'_>]) -> Ranked {
        rank(query, hits, SearchSettings::default(), None)
    }

    #[test]
    fn traditional_chinese_phrase_beats_disjoint_bigrams() {
        let query = "\u{4f11}\u{5047}\u{7533}\u{8acb}";
        let distractor = candidate("\u{4f11}\u{5047} / \u{5047}\u{7533} / \u{7533}\u{8acb}");
        assert_eq!(
            default_rank(query, &[distractor, candidate(query)]).indices[0],
            1
        );
    }

    #[test]
    fn exact_title_boosts_an_equal_passage() {
        let body = "replacement valve";
        let hits = [
            candidate(body),
            Candidate {
                title: "replacement valve",
                ..candidate(body)
            },
        ];
        assert_eq!(default_rank(body, &hits).indices, vec![1, 0]);
    }

    #[test]
    fn heading_matches_can_provide_evidence() {
        let hits = [Candidate {
            heading: "calibration",
            ..candidate("see details")
        }];
        assert!(!default_rank("calibration", &hits).relevance.abstained);
    }

    #[test]
    fn clustered_matches_outrank_distant_matches() {
        let far = format!("shaft {} tolerance", "measurement ".repeat(20));
        let hits = [candidate(&far), candidate("shaft tolerance")];
        assert_eq!(default_rank("shaft tolerance", &hits).indices, vec![1, 0]);
    }

    #[test]
    fn more_query_terms_outrank_partial_overlap() {
        let hits = [candidate("shaft"), candidate("shaft tolerance calibration")];
        assert_eq!(
            default_rank("shaft tolerance calibration", &hits).indices[0],
            1
        );
    }

    #[test]
    fn an_exact_phrase_supports_a_long_query_despite_low_global_coverage() {
        let phrase = "\u{6cb9}\u{58d3}\u{6cf5}";
        let query =
            format!("{phrase} operating pressure how often inspect model spindle screw flange");
        let hits = [
            candidate("inspect manual"),
            candidate(phrase),
            candidate("see index"),
        ];
        assert_eq!(default_rank(&query, &hits).indices, vec![1]);
    }

    #[test]
    fn exact_leading_cjk_topic_can_anchor_a_factoid_question() {
        let bearing =
            candidate("\u{8ef8}\u{627f}\u{8ca0}\u{8f09}\u{8207}\u{6efe}\u{73e0}\u{6aa2}\u{4fee}");
        let query = "\u{8ef8}\u{627f}\u{7570}\u{97f3}\u{600e}\u{9ebc}\u{6392}\u{67e5}";
        assert_eq!(default_rank(query, &[bearing]).indices, vec![0]);
    }

    #[test]
    fn equally_weak_leading_cjk_anchors_do_not_establish_a_peak() {
        let query = "\u{8ef8}\u{627f}\u{7570}\u{97f3}\u{600e}\u{9ebc}\u{6392}\u{67e5}";
        let hits = [
            candidate("\u{8ef8}\u{627f} manual"),
            candidate("\u{8ef8}\u{627f} overview"),
            candidate("\u{8ef8}\u{627f} index"),
        ];
        let ranked = default_rank(query, &hits);
        assert_eq!(
            ranked.relevance.relevance_status,
            RelevanceStatus::NoRelevantData
        );
        assert!(ranked.indices.is_empty());
    }

    #[test]
    fn isolated_interior_leading_bigram_is_not_an_anchor() {
        let query = "\u{53ef}\u{4ee5}\u{63a8}\u{85a6}\u{96fb}\u{5f71}\u{55ce}";
        let hit = candidate(
            "Policy: \u{9605}\u{8b80}\u{8005}\u{53ef}\u{4ee5}\u{67e5}\u{95b1}\u{6587}\u{4ef6}",
        );
        let ranked = default_rank(query, &[hit]);
        assert_eq!(
            ranked.relevance.relevance_status,
            RelevanceStatus::NoRelevantData
        );
        assert!(ranked.indices.is_empty());
    }

    #[test]
    fn a_leading_bigram_in_prose_is_not_a_document_heading() {
        let query = "\u{53ef}\u{4ee5}\u{63a8}\u{85a6}\u{96fb}\u{5f71}\u{55ce}";
        let hit = Candidate {
            title: "Handbook",
            ..candidate("\u{53ef}\u{4ee5}\u{9605}\u{8b80}\u{6587}\u{4ef6}\u{3002}")
        };
        let ranked = default_rank(query, &[hit]);
        assert_eq!(
            ranked.relevance.relevance_status,
            RelevanceStatus::NoRelevantData
        );
        assert!(ranked.indices.is_empty());
    }

    #[test]
    fn section_label_supplies_raw_evidence_over_an_incidental_match() {
        let query = "\u{8ef8}\u{627f}\u{7570}\u{97f3}\u{600e}\u{9ebc}\u{6e2c}\u{6eab}";
        let incidental = candidate("Maintenance mentions \u{6e2c}\u{6eab} once");
        let section = candidate("\u{8ef8}\u{627f}\u{6aa2}\u{4fee}: service procedure");
        let ranked = default_rank(query, &[incidental, section]);
        assert_eq!(ranked.indices, vec![1]);
    }

    #[test]
    fn local_cjk_cluster_can_anchor_a_query_with_generic_opening() {
        let topic = "\u{8ef8}\u{627f} \u{6e2c}\u{6eab}";
        let query = format!(
            "\u{8acb}\u{8aaa}\u{660e} {topic} method tolerance operating time materials pressure safety review"
        );
        let clustered = candidate(topic);
        let distant = format!(
            "\u{8ef8}\u{627f} {} \u{6e2c}\u{6eab}",
            "context ".repeat(16)
        );
        assert_eq!(default_rank(&query, &[clustered]).indices, vec![0]);
        assert!(
            default_rank(&query, &[candidate(&distant)])
                .relevance
                .abstained
        );
    }

    #[test]
    fn corroborating_passages_require_multiple_matches_after_a_found_result() {
        let query = "shaft torque calibration tolerance measurement finish inspection housing";
        let hits = [
            candidate(query),
            candidate("shaft torque"),
            candidate("shaft"),
        ];
        assert_eq!(default_rank(query, &hits).indices, vec![0, 1]);
        assert!(default_rank(query, &hits[1..]).relevance.abstained);
    }

    #[test]
    fn full_width_text_is_normalized() {
        let query = "\u{ff21}\u{ff0d}\u{ff11}\u{ff12}";
        assert!(
            !default_rank(query, &[candidate("a-12")])
                .relevance
                .abstained
        );
    }

    #[test]
    fn latin_substrings_do_not_count_as_whole_words() {
        assert!(
            default_rank("oil", &[candidate("boiler")])
                .relevance
                .abstained
        );
    }

    #[test]
    fn latin_proximity_uses_the_whole_word_position() {
        let padding = "spacer ".repeat(20);
        let near = format!("boiler {padding} oil pressure");
        let far = format!("oil {padding} pressure");
        let hits = [candidate(&far), candidate(&near)];
        assert_eq!(default_rank("oil pressure", &hits).indices, vec![1, 0]);
    }

    #[test]
    fn repeated_terms_do_not_inflate_coverage() {
        let hits = [candidate("oil"), candidate("oil pressure")];
        assert_eq!(default_rank("oil oil oil pressure", &hits).indices[0], 1);
    }

    #[test]
    fn ties_keep_first_stage_order() {
        let hits = [candidate("shaft"), candidate("shaft"), candidate("shaft")];
        assert_eq!(default_rank("shaft", &hits).indices, vec![0, 1, 2]);
    }

    #[test]
    fn first_stage_breaks_equal_lexical_scores() {
        let hits = [
            candidate("shaft"),
            Candidate {
                first_stage: 0.75,
                ..candidate("shaft")
            },
        ];
        assert_eq!(default_rank("shaft", &hits).indices, vec![1, 0]);
    }

    #[test]
    fn non_finite_inputs_cannot_supply_evidence() {
        let hits = [Candidate {
            first_stage: f32::NAN,
            cosine: Some(f32::INFINITY),
            ..candidate("valve")
        }];
        assert!(default_rank("shaft", &hits).relevance.abstained);
    }

    #[test]
    fn threshold_settings_with_non_finite_values_fall_back() {
        let settings = SearchSettings {
            min_relevance_score: f64::INFINITY,
            ..Default::default()
        };
        assert!(
            !rank("shaft", &[candidate("shaft")], settings, None)
                .relevance
                .abstained
        );
    }

    #[test]
    fn empty_query_and_no_candidates_abstain() {
        for ranked in [
            default_rank("", &[candidate("shaft")]),
            default_rank("shaft", &[]),
        ] {
            assert_eq!(
                ranked.relevance.abstention_reason,
                Some(AbstentionReason::NoCandidates)
            );
            assert!(ranked.indices.is_empty());
        }
    }

    #[test]
    fn absolute_floor_rejects_unrelated_results() {
        let ranked = default_rank("shaft", &[candidate("valve")]);
        assert_eq!(
            ranked.relevance.abstention_reason,
            Some(AbstentionReason::BelowScoreFloor)
        );
    }

    #[test]
    fn flat_weak_distribution_is_rejected_even_at_a_lower_floor() {
        let settings = SearchSettings {
            min_relevance_score: 0.1,
            ..Default::default()
        };
        let hits = [candidate("shaft"), candidate("shaft"), candidate("shaft")];
        let query = "shaft material tolerance wear";
        assert_eq!(
            rank(query, &hits, settings, None)
                .relevance
                .abstention_reason,
            Some(AbstentionReason::WeakDistribution)
        );
    }

    #[test]
    fn separated_peak_at_lower_floor_is_kept() {
        let settings = SearchSettings {
            min_relevance_score: 0.1,
            ..Default::default()
        };
        let hits = [candidate("shaft"), candidate("valve"), candidate("oil")];
        assert_eq!(
            rank("shaft material tolerance wear", &hits, settings, None).indices,
            vec![0]
        );
    }

    #[test]
    fn strong_vector_supports_paraphrases() {
        let hits = [Candidate {
            cosine: Some(0.96),
            ..candidate("valve")
        }];
        assert_eq!(default_rank("control flow", &hits).indices, vec![0]);
    }

    #[test]
    fn moderate_vectors_need_separation_from_other_cosines() {
        let vector = |cosine| Candidate {
            cosine: Some(cosine),
            ..candidate("unrelated")
        };
        let flat = [vector(0.83), vector(0.82), vector(0.81)];
        assert!(default_rank("shaft", &flat).relevance.abstained);
        let separated = [vector(0.84), vector(0.72), vector(0.66)];
        assert_eq!(default_rank("shaft", &separated).indices, vec![0]);
    }

    #[test]
    fn low_vector_similarity_is_filtered_even_below_a_relevant_hit() {
        let hits = [
            candidate("valve"),
            Candidate {
                cosine: Some(0.60),
                ..candidate("oil")
            },
        ];
        assert_eq!(default_rank("valve", &hits).indices, vec![0]);
    }

    #[test]
    fn disabled_gate_preserves_the_unscored_tail() {
        let settings = SearchSettings {
            abstention_enabled: false,
            rerank_candidates: 1,
            ..Default::default()
        };
        let hits = [candidate("valve"), candidate("shaft"), candidate("oil")];
        assert_eq!(rank("shaft", &hits, settings, None).indices, vec![0, 1, 2]);
    }

    #[test]
    fn passage_and_candidate_limits_are_enforced() {
        let long = format!("{} shaft", "\u{5c71}".repeat(MAX_PASSAGE_CHARS));
        let settings = SearchSettings {
            rerank_candidates: MAX_CANDIDATES + 1,
            ..Default::default()
        };
        let mut hits: Vec<_> = (0..MAX_CANDIDATES).map(|_| candidate(&long)).collect();
        hits.push(candidate("shaft"));
        assert!(rank("shaft", &hits, settings, None).relevance.abstained);
    }

    #[test]
    fn query_limit_counts_unicode_scalars() {
        let long = format!("{} shaft", "\u{5c71}".repeat(MAX_QUERY_CHARS));
        assert!(
            default_rank(&long, &[candidate("shaft")])
                .relevance
                .abstained
        );
    }

    struct TestReranker(Vec<f32>);

    impl Reranker for TestReranker {
        fn scores(&self, _: &str, _: &[Candidate<'_>]) -> Option<Vec<f32>> {
            Some(self.0.clone())
        }
    }

    #[test]
    fn injected_backend_is_explicit_and_invalid_batch_falls_back() {
        let settings = SearchSettings {
            backend: Backend::External,
            ..Default::default()
        };
        let hits = [candidate("valve"), candidate("valve")];
        let normal = TestReranker(vec![0.0, 1.0]);
        assert_eq!(
            rank("valve", &hits, settings, Some(&normal)).indices,
            vec![1, 0]
        );
        assert_eq!(
            rank("valve", &hits, SearchSettings::default(), Some(&normal)).indices,
            vec![0, 1]
        );
        let invalid = TestReranker(vec![f32::NAN, 1.0]);
        assert_eq!(
            rank("valve", &hits, settings, Some(&invalid)).indices,
            vec![0, 1]
        );
    }

    #[test]
    fn invalid_search_settings_are_rejected_by_editor() {
        for line in [
            "min_relevance_score=nan",
            "min_relevance_score=inf",
            "min_relevance_score=-0.1",
            "min_relevance_score=1.1",
            "rerank_candidates=0",
            "rerank_candidates=51",
            "rerank_enabled=1",
            "abstention_enabled='false'",
            "reranker='unknown'",
        ] {
            let table = format!("[knowledge.search]\n{line}").parse().unwrap();
            assert!(validate_config(&table).is_err(), "{line}");
        }
    }

    #[test]
    fn manual_config_uses_defaults_for_invalid_values() {
        let cfg = crate::limits::KnowledgeConfig::from_toml_str(
            "[knowledge.search]\nmin_relevance_score=nan\nrerank_candidates=-1\nrerank_enabled=false",
        );
        assert_eq!(
            cfg.search,
            SearchSettings {
                rerank_enabled: false,
                ..Default::default()
            }
        );
    }

    #[test]
    fn settings_allow_explicit_legacy_behavior() {
        let cfg = crate::limits::KnowledgeConfig::from_toml_str(
            "[knowledge.search]\nmin_relevance_score=1\nrerank_candidates=50\nrerank_enabled=false\nabstention_enabled=false",
        );
        assert!(cfg.search.legacy());
        assert_eq!(cfg.search.min_relevance_score, 1.0);
        assert_eq!(cfg.search.candidate_limit(), 50);
        assert_eq!(
            rank("shaft", &[candidate("valve")], cfg.search, None).indices,
            vec![0]
        );
    }
}
