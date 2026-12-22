//! Editable thinking-status messages for Telegram, Discord and Slack
//! ([`super::channel_presenter::StatusSurface`]). Best effort: a failed post
//! or edit is logged at debug level and never affects the reply.

use crate::isolation_http::LiveRequest;
use async_trait::async_trait;
use serde_json::{Value, json};

use super::channel_format::{self, StatusView};
use super::channel_status::{PostOutcome, StatusSurface};

const DISCORD_API: &str = "https://discord.com/api/v10";
const SLACK_API: &str = "https://slack.com/api";

/// Test builds route a synthetic token's requests to a local fixture.
fn routed(token: &str, url: String) -> String {
    #[cfg(test)]
    {
        crate::test_channel_provider::url(token, &url)
    }
    #[cfg(not(test))]
    {
        let _ = token;
        url
    }
}

async fn send_status_change(req: reqwest::RequestBuilder, what: &'static str) {
    if let Err(e) = req.send_authorized().await {
        tracing::debug!(error = %e, what, "thinking status request failed");
    }
}

/// Send a post request whose JSON body says `ok` (Telegram, Slack): refused
/// or unreachable ⇒ `Failed`; accepted but the id is missing or the body is
/// unreadable ⇒ `Unknown` (the message may exist — never post it again).
async fn post_outcome(
    req: reqwest::RequestBuilder,
    what: &'static str,
    id_of: impl Fn(&Value) -> Option<String>,
) -> PostOutcome {
    let resp = match req.send_authorized().await {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!(error = %e, what, "thinking status post failed");
            return PostOutcome::Failed;
        }
    };
    let status = resp.status();
    let Ok(data) = resp.json::<Value>().await else {
        return if status.is_success() {
            PostOutcome::Unknown
        } else {
            PostOutcome::Failed
        };
    };
    if data.get("ok").and_then(Value::as_bool) != Some(true) {
        return PostOutcome::Failed;
    }
    id_of(&data).map_or(PostOutcome::Unknown, PostOutcome::Posted)
}

/// Telegram: `sendMessage` / `editMessageText` / `deleteMessage` against the
/// bot's `api_base` (`https://api.telegram.org/bot<token>`).
pub struct TelegramStatus {
    pub http: reqwest::Client,
    pub api_base: String,
    pub chat_id: i64,
    pub thread_id: Option<i64>,
}

#[async_trait]
impl StatusSurface for TelegramStatus {
    async fn post(&self, view: &StatusView) -> PostOutcome {
        let (text, mode) = channel_format::telegram(view);
        let mut body = json!({"chat_id": self.chat_id, "text": text, "parse_mode": mode,
            "disable_notification": true});
        if let Some(tid) = self.thread_id {
            body["message_thread_id"] = json!(tid);
        }
        let req = self
            .http
            .post(format!("{}/sendMessage", self.api_base))
            .json(&body);
        post_outcome(req, "telegram sendMessage", |data| {
            data.pointer("/result/message_id")
                .and_then(Value::as_i64)
                .map(|id| id.to_string())
        })
        .await
    }

    async fn edit(&self, id: &str, view: &StatusView) {
        let Ok(message_id) = id.parse::<i64>() else {
            return;
        };
        let (text, mode) = channel_format::telegram(view);
        let req = self
            .http
            .post(format!("{}/editMessageText", self.api_base))
            .json(&json!({"chat_id": self.chat_id, "message_id": message_id,
                "text": text, "parse_mode": mode}));
        let _ = req.send_authorized().await;
    }

    async fn delete(&self, id: &str) {
        let Ok(message_id) = id.parse::<i64>() else {
            return;
        };
        let req = self
            .http
            .post(format!("{}/deleteMessage", self.api_base))
            .json(&json!({"chat_id": self.chat_id, "message_id": message_id}));
        let _ = req.send_authorized().await;
    }
}

/// Discord: channel messages, mentions disabled (a summary can never ping).
pub struct DiscordStatus {
    pub http: reqwest::Client,
    pub token: String,
    pub channel_id: String,
}

impl DiscordStatus {
    fn url(&self, suffix: &str) -> String {
        routed(
            &self.token,
            format!("{DISCORD_API}/channels/{}/messages{suffix}", self.channel_id),
        )
    }

    fn body(view: &StatusView) -> Value {
        json!({"content": channel_format::discord(view), "allowed_mentions": {"parse": []}})
    }
}

#[async_trait]
impl StatusSurface for DiscordStatus {
    async fn post(&self, view: &StatusView) -> PostOutcome {
        let req = self
            .http
            .post(self.url(""))
            .header("Authorization", format!("Bot {}", self.token))
            .json(&Self::body(view));
        match req.send_authorized().await {
            Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                Ok(data) => match data.get("id").and_then(Value::as_str) {
                    Some(id) => PostOutcome::Posted(id.to_string()),
                    None => PostOutcome::Unknown,
                },
                Err(_) => PostOutcome::Unknown,
            },
            Ok(_) => PostOutcome::Failed,
            Err(e) => {
                tracing::debug!(error = %e, "thinking status: discord post failed");
                PostOutcome::Failed
            }
        }
    }

    async fn edit(&self, id: &str, view: &StatusView) {
        let req = self
            .http
            .patch(self.url(&format!("/{id}")))
            .header("Authorization", format!("Bot {}", self.token))
            .json(&Self::body(view));
        let _ = req.send_authorized().await;
    }

    async fn delete(&self, id: &str) {
        let req = self
            .http
            .delete(self.url(&format!("/{id}")))
            .header("Authorization", format!("Bot {}", self.token));
        if let Err(e) = req.send_authorized().await {
            tracing::debug!(error = %e, "thinking status: discord delete failed");
        }
    }
}

/// Slack: `chat.postMessage` / `chat.update` / `chat.delete` in the thread.
pub(crate) struct SlackStatus {
    http: reqwest::Client,
    token: String,
    channel: String,
    thread_ts: Option<String>,
    posted_ts: tokio::sync::Mutex<Option<String>>,
}

impl SlackStatus {
    pub(crate) fn new(
        http: reqwest::Client,
        token: String,
        channel: String,
        thread_ts: Option<String>,
    ) -> Self {
        Self { http, token, channel, thread_ts, posted_ts: tokio::sync::Mutex::new(None) }
    }

    fn call(&self, method: &str, body: Value) -> reqwest::RequestBuilder {
        self.http
            .post(routed(&self.token, format!("{SLACK_API}/{method}")))
            .header("Authorization", format!("Bearer {}", self.token))
            .json(&body)
    }
}

#[async_trait]
impl StatusSurface for SlackStatus {
    async fn post(&self, view: &StatusView) -> PostOutcome {
        let mut posted_ts = self.posted_ts.lock().await;
        if posted_ts.is_some() {
            return PostOutcome::Failed;
        }
        let (text, blocks) = channel_format::slack(view);
        let mut body = json!({"channel": self.channel, "text": text, "blocks": blocks});
        if let Some(th) = &self.thread_ts {
            body["thread_ts"] = json!(th);
        }
        let outcome = post_outcome(self.call("chat.postMessage", body), "slack post", |data| {
            data.get("ts").and_then(Value::as_str).filter(|ts| !ts.is_empty()).map(str::to_string)
        }).await;
        if let PostOutcome::Posted(id) = &outcome {
            *posted_ts = Some(id.clone());
        }
        outcome
    }

    async fn edit(&self, id: &str, view: &StatusView) {
        let posted_ts = self.posted_ts.lock().await;
        if posted_ts.as_deref() != Some(id) {
            return;
        }
        let (text, blocks) = channel_format::slack(view);
        let body = json!({"channel": self.channel, "ts": id, "text": text, "blocks": blocks});
        send_status_change(self.call("chat.update", body), "slack update").await;
    }

    async fn delete(&self, id: &str) {
        let mut posted_ts = self.posted_ts.lock().await;
        if posted_ts.as_deref() != Some(id) {
            return;
        }
        posted_ts.take();
        let body = json!({"channel": self.channel, "ts": id});
        send_status_change(self.call("chat.delete", body), "slack delete").await;
    }
}

#[cfg(test)]
#[path = "channel_surfaces_tests.rs"]
mod tests;
