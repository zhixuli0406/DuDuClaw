//! Ordered source bytes for engine version fingerprints (RM-230).
//! Concatenate without separators; order is part of the persisted contract.

macro_rules! fingerprint_groups {
    ($($name:ident => [$($path:literal),+ $(,)?]),+ $(,)?) => {
        #[allow(dead_code)]
        pub const GROUPS: &[(&str, &[&str])] = &[
            $((stringify!($name), &[$($path),+]),)+
        ];

        #[cfg(test)]
        #[test]
        fn source_fingerprint_matches_embedded_sources() {
            use sha2::{Digest, Sha256};
            $(
                let mut hash = Sha256::new();
                $(hash.update(include_bytes!($path));)+
                assert_eq!(
                    format!("{:x}", hash.finalize()),
                    crate::source_fingerprints::$name,
                    stringify!($name),
                );
            )+
        }
    };
}

fingerprint_groups! {
    CALIBRATION_SHA256 => [
        "decision_calibration.rs",
    ],
    OUTCOME_CALIBRATION_SHA256 => [
        "decision_calibration.rs",
        "decision_outcome_calibration.rs",
    ],
    DASHBOARD_SHA256 => [
        "decision_dashboard.rs",
    ],
    OPERATOR_IMPORT_SHA256 => [
        "decision_operator_import.rs",
    ],
    SYNTHETIC_SHA256 => [
        "decision_synthetic.rs",
    ],
    EVENT_SHA256 => [
        "decision_event.rs",
    ],
    EMPIRICAL_SHA256 => [
        "decision_empirical.rs",
    ],
    INGEST_SHA256 => [
        "decision_ingest.rs",
    ],
    MODEL_CANDIDATE_SHA256 => [
        "decision_model_candidate.rs",
    ],
    MODEL_REVIEW_SHA256 => [
        "decision_model_review.rs",
    ],
    POLICY_SHA256 => [
        "decision_policy.rs",
    ],
    SIM_SHA256 => [
        "decision_sim.rs",
    ],
    SHADOW_SCREEN_SHA256 => [
        "decision_shadow_screen.rs",
    ],
    SLA_SHADOW_SCREEN_SHA256 => [
        "decision_sla_shadow_screen.rs",
        "decision_store/mod.rs",
        "decision_store/assess.rs",
        "decision_store/blob.rs",
        "decision_store/dashboard.rs",
        "decision_store/empirical.rs",
        "decision_store/forecast.rs",
        "decision_store/outcome.rs",
        "decision_store/replay.rs",
        "decision_store/retention.rs",
        "decision_store/review.rs",
        "decision_store/run.rs",
        "decision_store/schema.rs",
        "decision_store/score.rs",
        "decision_store/shadow_policy.rs",
        "decision_store/shadow_validate.rs",
        "decision_store/sla_forecast.rs",
        "decision_store/sla_score.rs",
        "decision_store/snapshot.rs",
        "decision_store/test_support.rs",
        "decision_store/types.rs",
        "decision_store/types_run.rs",
        "decision_store/validation.rs",
        "decision_store/tests/mod.rs",
        "decision_store/tests/causal.rs",
        "decision_store/tests/observed.rs",
        "decision_store/tests/outcome.rs",
        "decision_store/tests/replay.rs",
        "decision_store/tests/shadow_forecast.rs",
        "decision_store/tests/shadow_reserve.rs",
        "decision_store/tests/shadow_screen.rs",
        "decision_store/tests/shadow_window.rs",
        "decision_store/tests/store_basics.rs",
    ],
}

#[cfg(test)]
#[test]
fn source_fingerprint_covers_decision_store_directory() {
    use std::collections::BTreeSet;
    use std::path::Path;

    fn collect(dir: &Path, source_root: &Path, files: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(dir).expect("read decision store directory") {
            let path = entry.expect("read decision store entry").path();
            if path.is_dir() {
                collect(&path, source_root, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.insert(
                    path.strip_prefix(source_root).unwrap().to_str().unwrap().replace('\\', "/"),
                );
            }
        }
    }

    let source_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut actual = BTreeSet::new();
    collect(&source_root.join("decision_store"), &source_root, &mut actual);
    let (_, paths) = GROUPS.iter().find(|(name, _)| *name == "SLA_SHADOW_SCREEN_SHA256").unwrap();
    assert_eq!(paths[0], "decision_sla_shadow_screen.rs");
    let expected: BTreeSet<String> = paths[1..].iter().map(|path| (*path).to_owned()).collect();
    assert_eq!(expected.len(), paths.len() - 1, "duplicate store source");
    assert_eq!(actual, expected, "update the ordered SLA fingerprint group when adding store files");
}
