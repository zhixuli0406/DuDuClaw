//! Event bridge — Odoo changes → DuDuClaw bus events.
//!
//! [O-4a] Polling mode: periodically query Odoo for changes since last poll.
//! [O-4b] Webhook mode: receive HTTP POST from Odoo automated actions.
//! [O-4c] Routes 6 event types to bus_queue.jsonl.

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::info;

use crate::connector::OdooConnector;

/// An Odoo event detected by the bridge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OdooEvent {
    pub event_type: String,
    pub model: String,
    pub record_id: i64,
    pub data: Value,
    pub timestamp: String,
}

/// Supported event types.
pub const EVENT_TYPES: &[&str] = &[
    "odoo.crm.lead_created",
    "odoo.crm.stage_changed",
    "odoo.sale.order_confirmed",
    "odoo.sale.payment_received",
    "odoo.inventory.low_stock",
    "odoo.invoice.overdue",
];

const POLL_DATE_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

/// Ordered continuation key for Odoo's second-precision write timestamps.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PollPosition {
    write_date: String,
    record_id: i64,
}

impl PollPosition {
    fn at(time: DateTime<Utc>) -> Self {
        Self { write_date: time.format(POLL_DATE_FORMAT).to_string(), record_id: 0 }
    }

    fn from_record(record: &Value) -> Result<Self, String> {
        let write_date = record["write_date"].as_str().ok_or("Odoo poll record has no write date")?;
        let date = NaiveDateTime::parse_from_str(write_date, POLL_DATE_FORMAT)
            .map_err(|_| "Odoo poll record has invalid write date")?;
        let record_id = record["id"].as_i64().filter(|id| *id > 0)
            .ok_or("Odoo poll record has invalid id")?;
        Ok(Self { write_date: date.format(POLL_DATE_FORMAT).to_string(), record_id })
    }

    fn domain(&self, cutoff: &Self) -> Value {
        json!([
            "&", ["write_date", "<", cutoff.write_date],
            "|", ["write_date", ">", self.write_date],
            "&", ["write_date", "=", self.write_date], ["id", ">", self.record_id]
        ])
    }

    fn advance(self, cutoff: Self, records: &[Value], limit: usize) -> Result<Self, String> {
        if records.len() > limit {
            return Err("Odoo poll page exceeds the requested limit".into());
        }
        let mut last = self;
        for record in records {
            let current = Self::from_record(record)?;
            if current <= last || current >= cutoff {
                return Err("Odoo poll page is unordered or outside the requested range".into());
            }
            last = current;
        }

        // An exact-sized page may be truncated. Resume after its last row.
        Ok(if records.len() == limit { last } else { cutoff })
    }
}

/// Polling state tracker — stores a per-model continuation key.
#[derive(Clone)]
pub struct PollTracker {
    last_poll: HashMap<String, PollPosition>,
    /// Maximum records to fetch per poll. Default: 500.
    pub poll_limit: Option<usize>,
}

impl Default for PollTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PollTracker {
    pub fn new() -> Self {
        Self { last_poll: HashMap::new(), poll_limit: None }
    }

    #[allow(dead_code)]
    pub fn with_limit(limit: usize) -> Self {
        Self { last_poll: HashMap::new(), poll_limit: Some(limit) }
    }

    /// A separate durable reader may resume the same ordered, exclusive
    /// cursor without changing the ordinary event feed's in-memory tracker.
    pub fn resume_position(&mut self, model: &str, date: &str, id: i64) -> Result<(), String> {
        if id < 0 || NaiveDateTime::parse_from_str(date, POLL_DATE_FORMAT)
            .map_or(true, |d| d.format(POLL_DATE_FORMAT).to_string() != date) {
            return Err("invalid Odoo poll position".into());
        }
        self.last_poll.insert(model.to_owned(), PollPosition { write_date: date.to_owned(), record_id: id });
        Ok(())
    }

    pub fn position(&self, model: &str) -> Option<(&str, i64)> {
        self.last_poll.get(model).map(|p| (p.write_date.as_str(), p.record_id))
    }

    /// Poll a model for records modified since last poll.
    pub async fn poll_model(
        &mut self,
        conn: &OdooConnector,
        model: &str,
        fields: &[&str],
    ) -> Result<Vec<Value>, String> {
        self.poll_model_at(conn, model, fields, Utc::now()).await
    }

    async fn poll_model_at(
        &mut self,
        conn: &OdooConnector,
        model: &str,
        fields: &[&str],
        now: DateTime<Utc>,
    ) -> Result<Vec<Value>, String> {
        let since = self.last_poll.get(model).cloned()
            .unwrap_or_else(|| PollPosition::at(now - chrono::Duration::minutes(5)));
        // Use an exclusive upper bound. Records written in the cutoff second
        // stay eligible for the next poll even if they are not visible yet.
        let cutoff = PollPosition::at(now);
        if cutoff <= since {
            return Ok(Vec::new());
        }
        let limit = self.poll_limit.unwrap_or(500);
        if limit == 0 {
            return Err("Odoo poll limit must be positive".into());
        }

        let mut fields = fields.to_vec();
        for required in ["id", "write_date"] {
            if !fields.contains(&required) {
                fields.push(required);
            }
        }
        let data = conn.execute_kw(model, "search_read", vec![since.domain(&cutoff)],
            json!({"fields": fields, "limit": limit, "order": "write_date asc, id asc"})).await?;
        let Value::Array(records) = data else {
            return Err("Odoo poll returned an invalid page".into());
        };
        let next = since.advance(cutoff, &records, limit)?;
        self.last_poll.insert(model.to_string(), next);

        if !records.is_empty() {
            info!(model, count = records.len(), "Polled changes from Odoo");
        }
        Ok(records)
    }
}

/// Classify a changed record into an event type.
pub fn classify_event(model: &str, record: &Value, _previous: Option<&Value>) -> Option<OdooEvent> {
    let id = record["id"].as_i64().unwrap_or(0);
    let ts = Utc::now().to_rfc3339();

    match model {
        "crm.lead" => {
            // If create_date ≈ write_date (within 2 seconds), it's a new lead (MW-M2)
            let create = record["create_date"].as_str().unwrap_or("");
            let write = record["write_date"].as_str().unwrap_or("");
            let is_new = if create.is_empty() || write.is_empty() {
                false
            } else {
                // Parse timestamps; treat as "new" if difference < 2 seconds
                chrono::NaiveDateTime::parse_from_str(create, "%Y-%m-%d %H:%M:%S")
                    .and_then(|c| {
                        chrono::NaiveDateTime::parse_from_str(write, "%Y-%m-%d %H:%M:%S")
                            .map(|w| (w - c).num_seconds().abs() < 2)
                    })
                    .unwrap_or(create == write)
            };
            let event_type = if is_new {
                "odoo.crm.lead_created"
            } else {
                "odoo.crm.stage_changed"
            };
            Some(OdooEvent {
                event_type: event_type.to_string(),
                model: model.to_string(),
                record_id: id,
                data: record.clone(),
                timestamp: ts,
            })
        }
        "sale.order" => {
            let state = record["state"].as_str().unwrap_or("");
            let event_type = match state {
                "sale" => "odoo.sale.order_confirmed",
                _ => return None,
            };
            Some(OdooEvent {
                event_type: event_type.to_string(),
                model: model.to_string(),
                record_id: id,
                data: record.clone(),
                timestamp: ts,
            })
        }
        "account.move" => {
            let payment = record["payment_state"].as_str().unwrap_or("");
            if payment == "paid" {
                Some(OdooEvent {
                    event_type: "odoo.sale.payment_received".to_string(),
                    model: model.to_string(),
                    record_id: id,
                    data: record.clone(),
                    timestamp: ts,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Write an Odoo event to bus_queue.jsonl for agent consumption.
pub fn write_event_to_bus(home_dir: &Path, event: &OdooEvent) {
    let queue_path = home_dir.join("bus_queue.jsonl");
    let entry = json!({
        "type": "odoo_event",
        "event_type": event.event_type,
        "model": event.model,
        "record_id": event.record_id,
        "data": event.data,
        "timestamp": event.timestamp,
    });

    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&queue_path)
    {
        let _ = writeln!(f, "{}", entry);
    }
}

/// Incoming webhook payload from Odoo automated action.
#[derive(Debug, Deserialize)]
pub struct WebhookPayload {
    pub event: String,
    pub model: Option<String>,
    pub record_id: Option<i64>,
    pub data: Option<Value>,
    pub secret: Option<String>,
}

/// Constant-time byte-slice equality check to prevent timing attacks.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        acc |= x ^ y;
    }
    acc == 0
}

/// Validate and convert a webhook payload into an OdooEvent.
pub fn parse_webhook(payload: &WebhookPayload, expected_secret: &str) -> Result<OdooEvent, String> {
    // Always verify webhook secret — reject all requests if no secret configured
    if expected_secret.is_empty() {
        return Err("Webhook secret not configured — rejecting request".to_string());
    }
    let provided = payload.secret.as_deref().unwrap_or("");
    if !constant_time_eq(provided.as_bytes(), expected_secret.as_bytes()) {
        return Err("Invalid webhook secret".to_string());
    }

    Ok(OdooEvent {
        event_type: payload.event.clone(),
        model: payload.model.clone().unwrap_or_default(),
        record_id: payload.record_id.unwrap_or(0),
        data: payload.data.clone().unwrap_or(Value::Null),
        timestamp: Utc::now().to_rfc3339(),
    })
}

// ── Proactive Notification Formatting (Phase F2) ───────────────

/// Sanitize a string field from Odoo for safe display in notifications.
fn sanitize_odoo_field(s: &str, max_len: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(max_len)
        .collect::<String>()
        .replace('\n', " ")
}

/// Format an Odoo event into a human-readable proactive notification.
///
/// Returns `None` for event types that don't warrant proactive notification.
pub fn format_proactive_notification(event: &OdooEvent) -> Option<String> {
    match event.event_type.as_str() {
        "odoo.inventory.low_stock" => {
            let name = sanitize_odoo_field(
                event.data.get("name").and_then(|v| v.as_str()).unwrap_or("Unknown"),
                100,
            );
            let qty = event.data.get("qty_available").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let reorder = event.data.get("reorder_level").and_then(|v| v.as_f64()).unwrap_or(0.0);
            Some(format!(
                "📦 庫存警告：{name} 剩餘 {qty:.0} 件，低於安全水位 {reorder:.0} 件"
            ))
        }
        "odoo.sale.order_confirmed" => {
            let amount = event.data.get("amount_total").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let partner = sanitize_odoo_field(
                event.data.get("partner_name").and_then(|v| v.as_str()).unwrap_or("Unknown"),
                100,
            );
            Some(format!(
                "🛒 新訂單確認：{partner} — ${amount:.2}"
            ))
        }
        "odoo.invoice.overdue" => {
            let partner = sanitize_odoo_field(
                event.data.get("partner_name").and_then(|v| v.as_str()).unwrap_or("Unknown"),
                100,
            );
            let days = event.data.get("days_overdue").and_then(|v| v.as_i64()).unwrap_or(0);
            let amount = event.data.get("amount_residual").and_then(|v| v.as_f64()).unwrap_or(0.0);
            Some(format!(
                "⚠️ 付款逾期：{partner} 已逾期 {days} 天，未付金額 ${amount:.2}"
            ))
        }
        "odoo.crm.lead_created" => {
            let name = sanitize_odoo_field(
                event.data.get("name").and_then(|v| v.as_str()).unwrap_or("New Lead"),
                100,
            );
            let source = sanitize_odoo_field(
                event.data.get("source").and_then(|v| v.as_str()).unwrap_or("unknown"),
                100,
            );
            Some(format!(
                "🎯 新商機：{name}（來源：{source}）"
            ))
        }
        _ => None, // Other events don't trigger proactive notifications
    }
}

/// Deduplicate Odoo events — returns only events not seen in the last `dedup_hours`.
pub fn dedup_events(events: &[OdooEvent], seen_keys: &mut HashMap<String, String>, dedup_hours: u32) -> Vec<OdooEvent> {
    let now = Utc::now();
    let cutoff = now - chrono::Duration::hours(dedup_hours as i64);

    // Prune old entries
    seen_keys.retain(|_, ts| {
        chrono::DateTime::parse_from_rfc3339(ts)
            .map(|dt| dt.with_timezone(&Utc) > cutoff)
            .unwrap_or(false)
    });

    let mut result = Vec::new();
    for event in events {
        let key = format!("{}:{}:{}", event.event_type, event.model, event.record_id);
        if let std::collections::hash_map::Entry::Vacant(e) = seen_keys.entry(key) {
            e.insert(now.to_rfc3339());
            result.push(event.clone());
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_webhook_rejects_empty_secret() {
        let payload = WebhookPayload {
            event: "test".to_string(),
            model: None,
            record_id: None,
            data: None,
            secret: None,
        };
        assert!(parse_webhook(&payload, "").is_err());
    }

    #[test]
    fn parse_webhook_rejects_wrong_secret() {
        let payload = WebhookPayload {
            event: "test".to_string(),
            model: None,
            record_id: None,
            data: None,
            secret: Some("wrong".to_string()),
        };
        assert!(parse_webhook(&payload, "correct").is_err());
    }

    #[test]
    fn parse_webhook_accepts_correct_secret() {
        let payload = WebhookPayload {
            event: "lead_created".to_string(),
            model: Some("crm.lead".to_string()),
            record_id: Some(42),
            data: None,
            secret: Some("my-secret".to_string()),
        };
        let event = parse_webhook(&payload, "my-secret").unwrap();
        assert_eq!(event.event_type, "lead_created");
        assert_eq!(event.model, "crm.lead");
        assert_eq!(event.record_id, 42);
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn poll_tracker_new() {
        let tracker = PollTracker::new();
        assert!(tracker.poll_limit.is_none());
    }

    #[test]
    fn poll_tracker_with_limit() {
        let tracker = PollTracker::with_limit(200);
        assert_eq!(tracker.poll_limit, Some(200));
    }

    fn poll_time(value: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(value, POLL_DATE_FORMAT).unwrap().and_utc()
    }

    fn poll_fields_metadata() -> Value {
        json!({"id":{"type":"integer"},"write_date":{"type":"datetime"},"name":{"type":"char"}})
    }

    #[tokio::test]
    async fn poll_resumes_a_full_page_inside_the_same_second() {
        let connector = crate::connector::mocked_connector(vec![
            Ok(poll_fields_metadata()),
            Ok(json!([{"id":21,"write_date":"2026-12-17 00:57:00"},
                      {"id":22,"write_date":"2026-12-17 00:57:00"}])),
            Ok(json!([{"id":23,"write_date":"2026-12-17 00:57:00"}])),
        ]);
        let mut tracker = PollTracker::with_limit(2);
        let first = tracker.poll_model_at(&connector, "crm.lead", &["name"],
                                          poll_time("2026-12-17 01:00:00")).await.unwrap();
        let second = tracker.poll_model_at(&connector, "crm.lead", &["name"],
                                           poll_time("2026-12-17 01:01:00")).await.unwrap();
        assert_eq!(first.iter().chain(&second).map(|row| row["id"].as_i64().unwrap())
            .collect::<Vec<_>>(), vec![21, 22, 23]);
        let requests = connector.mocked_requests();
        assert_eq!(requests[1].3, json!({"fields":["name","id","write_date"],"limit":2,"order":"write_date asc, id asc"}));
        assert_eq!(requests[2].2, vec![json!([
            "&",["write_date","<","2026-12-17 01:01:00"],
            "|",["write_date",">","2026-12-17 00:57:00"],
            "&",["write_date","=","2026-12-17 00:57:00"],["id",">",22]
        ])]);
        assert_eq!(tracker.last_poll["crm.lead"], PollPosition::at(poll_time("2026-12-17 01:01:00")));
    }

    #[tokio::test]
    async fn poll_preserves_cursor_if_a_page_is_invalid() {
        let connector = crate::connector::mocked_connector(vec![
            Ok(poll_fields_metadata()),
            Ok(json!([{"id":22,"write_date":"2026-12-17 00:57:00"},
                      {"id":21,"write_date":"2026-12-17 00:57:00"}])),
            Ok(json!([{"id":22,"write_date":"2026-12-17 01:00:00"}])),
            Ok(json!({"status":"unexpected"})),
            Ok(json!([{"id":22}])),
        ]);
        let mut tracker = PollTracker::with_limit(2);
        let now = poll_time("2026-12-17 01:00:00");
        for _ in 0..4 {
            assert!(tracker.poll_model_at(&connector, "crm.lead", &["id"], now).await.is_err());
            assert!(tracker.last_poll.is_empty());
        }
    }

    #[tokio::test]
    async fn poll_includes_the_prior_cutoff_second_next_time() {
        let connector = crate::connector::mocked_connector(vec![
            Ok(poll_fields_metadata()), Ok(json!([])),
            Ok(json!([{"id":91,"write_date":"2026-12-17 01:00:00"}])),
        ]);
        let mut tracker = PollTracker::new();
        let now = poll_time("2026-12-17 01:00:00");
        assert!(tracker.poll_model_at(&connector, "crm.lead", &["id"], now).await.unwrap().is_empty());
        let records = tracker.poll_model_at(&connector, "crm.lead", &["id"],
                                            poll_time("2026-12-17 01:01:00")).await.unwrap();
        assert_eq!(records[0]["id"], 91);
        let request = &connector.mocked_requests()[2];
        assert_eq!(request.2[0][5], json!(["write_date", "=", "2026-12-17 01:00:00"]));
        assert_eq!(request.2[0][6], json!(["id", ">", 0]));
    }

    #[tokio::test]
    async fn poll_does_not_issue_an_unbounded_request() {
        let connector = crate::connector::mocked_connector(Vec::new());
        let mut tracker = PollTracker::with_limit(0);
        assert!(tracker.poll_model_at(&connector, "crm.lead", &[],
                                      poll_time("2026-12-17 01:00:00")).await.is_err());
        assert!(connector.mocked_requests().is_empty());
    }

    #[test]
    fn proactive_notification_format() {
        let event = OdooEvent {
            event_type: "odoo.inventory.low_stock".into(),
            model: "product.product".into(),
            record_id: 42,
            data: json!({"name": "Widget A", "qty_available": 5, "reorder_level": 20}),
            timestamp: "2026-04-02T10:00:00Z".into(),
        };
        let msg = format_proactive_notification(&event);
        assert!(msg.is_some());
        assert!(msg.unwrap().contains("Widget A"));
    }
}
