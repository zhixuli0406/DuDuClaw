//! Whole-message native tables, with List HTML fallback owned by telegram_send.
use crate::isolation_http::LiveRequest;
use crate::telegram_send::{DeliveryEvidence, Options, response_evidence};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

/// Non-acceptance leaves the original source available to the ordinary
/// sender. Unknown transport results remain visible to delivery settlement.
pub(crate) async fn try_send(
    client: &reqwest::Client, api_base: &str, chat_id: &str, markdown: &str,
    options: &Options<'_>, deadline: Instant,
) -> DeliveryEvidence {
    // Keep a literal notification prefix outside the first Markdown block so
    // a table at the start of a scheduled result remains a table.
    let source = options.literal_prefix.filter(|prefix| !prefix.is_empty()).map(|prefix| {
        let escaped: String = prefix.chars().flat_map(|ch| {
            if ch.is_ascii_punctuation() { vec!['\\', ch] } else { vec![ch] }
        }).collect();
        format!("{escaped}\n\n{markdown}")
    });
    let Some(plan) = crate::markdown_render::telegram_rich_plan(source.as_deref().unwrap_or(markdown)) else {
        return DeliveryEvidence::NotAttempted;
    };
    let mut body = json!({"chat_id": chat_id, "rich_message": plan});
    if let Some(thread) = options.thread { body["message_thread_id"] = json!(thread); }
    if let Some(reply) = options.reply_to { body["reply_parameters"] = json!({"message_id": reply}); }
    if let Some(markup) = &options.markup { body["reply_markup"] = markup.clone(); }
    if Instant::now() >= deadline || crate::channel_reply::guard_lost(options.guarded).await { return DeliveryEvidence::NotAttempted; }
    let result = tokio::time::timeout_at(deadline.min(Instant::now() + Duration::from_secs(45)), async {
        let response = client.post(format!("{api_base}/sendRichMessage")).json(&body).send_authorized().await.ok()?;
        let status = response.status().as_u16();
        let data = response.json::<Value>().await.unwrap_or(Value::Null);
        Some((status, data))
    }).await.ok().flatten();
    let evidence = result.as_ref().map_or(DeliveryEvidence::Unknown,
        |(status, body)| response_evidence(*status, body));
    if let Some((_, data)) = &result
        && evidence == DeliveryEvidence::Accepted
    {
        let source = format!("{}{markdown}", options.literal_prefix.unwrap_or(""));
        let plain = crate::markdown_render::untrusted_preview("telegram", &source, source.chars().count());
        crate::telegram_send::record_accepted(&plain, options);
        let id = data["result"]["message_id"].as_i64().map(|id| id.to_string());
        crate::channel_reply::group_buffer::delivered(&plain, id.as_deref()).await;
        return evidence;
    }
    let status = result.as_ref().map(|(status, _)| *status);
    tracing::warn!(kind = options.kind, ref_id = options.ref_id, http_status = ?status,
        "Telegram rich message not acknowledged; falling back to list");
    let record = json!({"event":"telegram_send_failed", "channel":"telegram", "chat_id":chat_id,
        "kind":options.kind, "ref_id":options.ref_id, "http_status":status,
        "failure_kind":"rich_rejected", "delivery_evidence":evidence.code(), "timestamp":chrono::Utc::now().to_rfc3339()});
    if let Err(error) = crate::trajectory_guard::append_anomaly(options.home, &record) {
        tracing::warn!(%error, "telegram: rich failure record could not be written");
    }
    evidence
}

#[cfg(test)]
#[path = "telegram_rich_tests.rs"]
pub(crate) mod tests;
