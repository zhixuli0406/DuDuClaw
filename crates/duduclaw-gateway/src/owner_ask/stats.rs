//! Content-free UTC ask-day cohorts. Only caller-authorized employees are read.
use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use serde::Serialize;
use super::store::Store;

#[derive(Debug, Serialize)]
pub(crate) struct Stats {
    pub agent_id: String,
    pub asked: i64,
    pub answered: i64,
    pub option_answers: i64,
    pub picked_default: i64,
    pub timeout_default: i64,
    pub timeout_paused: i64,
    pub answer_rate: Option<f64>,
    pub default_pick_rate: Option<f64>,
    pub timeout_default_rate: Option<f64>,
    pub median_answer_ms: Option<f64>,
    pub median_answer_samples: usize,
}

fn rate(numerator: i64, denominator: i64) -> Option<f64> {
    (denominator > 0).then(|| numerator as f64 / denominator as f64)
}

impl Store {
    pub(crate) fn stats(&self, agents: &[String], days: i64, now: DateTime<Utc>) -> Result<Vec<Stats>, String> {
        if !matches!(days, 7 | 30) { return Err("invalid owner ask range".into()); }
        let through = now.date_naive();
        let from = through - Duration::days(days - 1);
        let start = from.and_hms_opt(0, 0, 0).ok_or("invalid owner ask range")?.and_utc().timestamp_millis();
        let mut conn = self.connection()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut result = Vec::new();
        for agent in agents {
            let mut stats = tx.query_row("SELECT COALESCE(SUM(asked),0),COALESCE(SUM(answered),0),
                COALESCE(SUM(option_answers),0),COALESCE(SUM(picked_default),0),
                COALESCE(SUM(timeout_default),0),COALESCE(SUM(timeout_paused),0)
                FROM owner_ask_daily WHERE agent_id=?1 AND day>=?2 AND day<=?3",
                params![agent, from.to_string(), through.to_string()], |r| Ok(Stats {
                    agent_id: agent.clone(), asked: r.get(0)?, answered: r.get(1)?,
                    option_answers: r.get(2)?, picked_default: r.get(3)?, timeout_default: r.get(4)?,
                    timeout_paused: r.get(5)?, answer_rate: None, default_pick_rate: None,
                    timeout_default_rate: None, median_answer_ms: None, median_answer_samples: 0,
                })).map_err(|e| e.to_string())?;
            let resolved = stats.answered + stats.timeout_default + stats.timeout_paused;
            stats.answer_rate = rate(stats.answered, resolved);
            stats.default_pick_rate = rate(stats.picked_default, stats.option_answers);
            stats.timeout_default_rate = rate(stats.timeout_default, resolved);
            // Purging a session removes its answer-time samples, but not daily
            // counters. Return the sample count so this is never implied to be
            // a median of already-deleted answers. Timeouts are not answers.
            let mut stmt = tx.prepare("SELECT resolved_at-asked_at FROM owner_asks
                WHERE agent_id=?1 AND asked_at>=?2 AND asked_at<=?3
                AND state IN ('answered_option','answered_text','answered_elsewhere')
                AND resolved_at>=asked_at AND resolved_at<=?3 ORDER BY resolved_at-asked_at")
                .map_err(|e| e.to_string())?;
            let times = stmt.query_map(params![agent, start, now.timestamp_millis()], |r| r.get::<_, i64>(0))
                .map_err(|e| e.to_string())?.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
            let count = times.len();
            stats.median_answer_samples = count;
            if count > 0 {
                stats.median_answer_ms = Some((times[(count - 1) / 2] as f64 + times[count / 2] as f64) / 2.0);
            }
            result.push(stats);
        }
        result.sort_by(|a, b| b.asked.cmp(&a.asked).then_with(|| a.agent_id.cmp(&b.agent_id)));
        Ok(result)
    }
}
