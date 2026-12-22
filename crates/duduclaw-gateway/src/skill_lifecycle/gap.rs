//! Skill gap detection — writes detected gaps to feedback.jsonl
//! for the evolution engine to pick up and generate new skills.

use std::path::Path;

use chrono::Utc;
use tracing::warn;

use super::diagnostician::SkillGap;

/// Inject a skill gap signal into feedback.jsonl.
///
/// This signal is consumed by the Meso reflection's external factors
/// collector, feeding into the evolution engine's candidate_skills generation.
///
/// The discriminator key is `type` — the canonical `feedback.jsonl` field that
/// [`crate::external_factors::submit_feedback`] writes and
/// [`crate::external_factors`]'s collector reads. Until 2026-09 this module
/// wrote `signal_type` instead, so every row it produced surfaced as
/// `unknown` on the consuming side (H2). Readers still accept the legacy
/// `signal_type` spelling for rows written before that fix.
pub fn inject_skill_gap(gap: &SkillGap, home_dir: &Path, agent_id: &str) {
    let signal = serde_json::json!({
        "type": "skill_gap",
        "agent_id": agent_id,
        "detail": format!(
            "Skill gap detected: '{}' — {}. Evidence: {}",
            gap.suggested_name,
            gap.suggested_description,
            gap.evidence.join("; ")
        ),
        "channel": "evolution",
        "timestamp": Utc::now().to_rfc3339(),
    });

    let feedback_path = home_dir.join("feedback.jsonl");
    if let Err(error) =
        crate::external_factors::append_feedback_record(&feedback_path, &signal.to_string())
    {
        warn!(path = %feedback_path.display(), %error, "Failed to append or flush skill gap record");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn skill_gap_and_external_feedback_append_to_the_same_log() {
        let home = tempfile::tempdir().unwrap();
        let gap = SkillGap {
            suggested_name: "list inventory".into(),
            suggested_description: "Read available inventory".into(),
            evidence: vec!["first\nsecond".into()],
        };
        let other = crate::external_factors::submit_feedback(
            home.path(),
            "worker",
            "rating",
            "test",
            "positive",
        );
        let (other, ()) = tokio::join!(other, async {
            inject_skill_gap(&gap, home.path(), "worker");
        });
        other.unwrap();

        let content = std::fs::read_to_string(home.path().join("feedback.jsonl")).unwrap();
        let records: Vec<_> = content
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        let skill = records
            .iter()
            .find(|row| row["type"] == "skill_gap")
            .unwrap();
        assert_eq!(skill["channel"], "evolution");
        assert_eq!(skill["agent_id"], "worker");
        assert!(skill["detail"].as_str().unwrap().contains("first\nsecond"));
        assert!(records.iter().any(|row| row["type"] == "rating"));
    }
}
