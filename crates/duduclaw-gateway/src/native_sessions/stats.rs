//! Bounded, content-free Prometheus labels. Agent/day totals live in SQLite.
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use duduclaw_core::types::RuntimeType;
use super::ResumeDecision;

type Labels = (&'static str, &'static str, &'static str);
static COUNTERS: OnceLock<Mutex<BTreeMap<Labels, u64>>> = OnceLock::new();

pub(crate) fn increment(runtime: RuntimeType, decision: ResumeDecision) {
    let (outcome, reason) = decision.labels();
    if let Ok(mut counters) = COUNTERS.get_or_init(Default::default).lock() {
        *counters.entry((runtime.as_str(), outcome, reason)).or_default() += 1;
    }
}

pub(crate) fn render() -> String {
    let mut text = String::from("# HELP native_resume_total Native conversation continuation decisions.\n# TYPE native_resume_total counter\n");
    if let Ok(counters) = COUNTERS.get_or_init(Default::default).lock() {
        for ((runtime, outcome, reason), count) in counters.iter() {
            text.push_str(&format!("native_resume_total{{runtime=\"{runtime}\",outcome=\"{outcome}\",reason=\"{reason}\"}} {count}\n"));
        }
    }
    text
}
