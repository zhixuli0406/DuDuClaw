//! Scripted OpenAI Chat Completions fixture; never contacts a model provider.
//!
//! Start with `FakeModel::start(script, capture_path)`, point the runtime at
//! `base_url()`, and call `shutdown()` before reading the final capture. Scripts
//! can also be deserialized from JSON. A typical script is a `tool_call` step
//! followed by `echo_tokens`. Placeholders in argument string leaves resolve
//! against the last user message of the current captured request only.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Steps are consumed once, in request order. Errors never advance the script.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Step {
    ToolCall { tool_suffix: String, arguments: Value },
    EchoTokens,
    Text { content: String },
}

struct ScriptState {
    steps: VecDeque<Step>,
    capture_path: PathBuf,
    seq: u64,
    authorization: String,
}

/// Owns the ephemeral listener. Dropping it also stops the fixture task.
pub(crate) struct FakeModel {
    address: SocketAddr,
    api_key: String,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<io::Result<()>>>,
}

impl FakeModel {
    pub(crate) async fn start(steps: Vec<Step>, capture_path: &Path) -> io::Result<Self> {
        if let Some(parent) = capture_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut capture = OpenOptions::new();
        capture.create_new(true).write(true);
        #[cfg(unix)]
        { use std::os::unix::fs::OpenOptionsExt; capture.mode(0o600); }
        capture.open(capture_path)?;
        // No bind-address argument: callers cannot accidentally expose the fixture.
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let api_key = uuid::Uuid::new_v4().to_string();
        let state = Arc::new(Mutex::new(ScriptState {
            steps: steps.into(),
            capture_path: capture_path.to_owned(),
            seq: 0,
            authorization: format!("Bearer {api_key}"),
        }));
        let app = Router::new()
            .route("/v1/chat/completions", post(complete))
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(state);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async { let _ = stopped.await; })
                .await
        });
        Ok(Self { address, api_key, stop: Some(stop), task: Some(task) })
    }

    pub(crate) fn api_key(&self) -> &str { &self.api_key }

    #[cfg(test)]
    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    pub(crate) async fn shutdown(mut self) -> io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.as_mut() {
            task.await.map_err(io::Error::other)??;
        }
        self.task.take();
        Ok(())
    }
}

impl Drop for FakeModel {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": {"message": message, "type": "fake_model_error"}})))
        .into_response()
}

async fn complete(
    State(state): State<Arc<Mutex<ScriptState>>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let parsed = serde_json::from_slice::<Value>(&bytes);
    let mut state = state.lock().await;
    // Only this in-process harness may advance or inject captured requests.
    // The random bearer stays in memory, never in copied config or capture.
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(state.authorization.as_str()) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized fixture request");
    }
    state.seq += 1;
    let seq = state.seq;
    // Capture before script validation, including malformed JSON. Never persist
    // header values: Authorization is represented solely by a redacted marker.
    let record = json!({
        "seq": seq,
        "time": chrono::Utc::now().to_rfc3339(),
        "body": parsed.as_ref().ok(),
        "invalid_json": if parsed.is_err() { Some(String::from_utf8_lossy(&bytes)) } else { None },
        "headers": if headers.contains_key("authorization") {
            json!({"authorization": "[REDACTED]"})
        } else { json!({}) },
    });
    let captured = duduclaw_core::with_file_lock(&state.capture_path, || {
        let mut file = OpenOptions::new().append(true).open(&state.capture_path)?;
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        file.write_all(&line)?;
        file.flush()
    });
    if captured.is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "capture write failed");
    }
    let body = match parsed {
        Ok(body) => body,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let Some(step) = state.steps.front() else {
        return error(StatusCode::CONFLICT, "script exhausted");
    };
    let message = match render(step, &body, seq) {
        Ok(message) => message,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    state.steps.pop_front();
    drop(state);

    let finish = if message.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
    let id = format!("chatcmpl-fake-{seq}");
    let created = chrono::Utc::now().timestamp();
    let model = body.get("model").and_then(Value::as_str).unwrap_or("fake-model");
    if body.get("stream").and_then(Value::as_bool) == Some(true) {
        let mut delta = message.clone();
        if let Some(calls) = delta.get_mut("tool_calls").and_then(Value::as_array_mut) {
            for (index, call) in calls.iter_mut().enumerate() {
                call["index"] = json!(index);
            }
            delta.as_object_mut().unwrap().remove("content");
        }
        let chunk = |delta: Value, finish: Option<&str>| json!({
            "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
        });
        let events: Vec<Result<Event, Infallible>> = vec![
            Ok(Event::default().data(chunk(delta, None).to_string())),
            Ok(Event::default().data(chunk(json!({}), Some(finish)).to_string())),
            Ok(Event::default().data("[DONE]")),
        ];
        Sse::new(futures_util::stream::iter(events)).into_response()
    } else {
        Json(json!({
            "id": id, "object": "chat.completion", "created": created, "model": model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}
        })).into_response()
    }
}

fn render(step: &Step, body: &Value, seq: u64) -> Result<Value, &'static str> {
    let messages = body.get("messages").and_then(Value::as_array).ok_or("messages required")?;
    match step {
        Step::ToolCall { tool_suffix, arguments } => {
            if tool_suffix.is_empty() {
                return Err("empty tool suffix");
            }
            let tools = body.get("tools").and_then(Value::as_array).ok_or("tools required")?;
            let names: Vec<&str> = tools.iter()
                .filter(|tool| tool.get("type").and_then(Value::as_str) == Some("function"))
                .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
                .filter(|name| name.rsplit("__").next() == Some(tool_suffix.as_str()))
                .collect();
            if names.len() != 1 {
                return Err("tool suffix must match exactly one advertised function");
            }
            let user = messages.iter().rev()
                .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
                .ok_or("user message required")?;
            let mut arguments = arguments.clone();
            substitute(&mut arguments, &tokens_in(&user["content"]))?;
            Ok(json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": format!("call_fake_{seq}"), "type": "function",
                "function": {"name": names[0], "arguments": arguments.to_string()}
            }]}))
        }
        Step::EchoTokens => {
            // Only echo tool results after the most recent user turn, excluding
            // old conversation history and assistant-authored tokens.
            let current: Vec<&Value> = messages.iter().rev()
                .take_while(|message| message.get("role").and_then(Value::as_str) != Some("user"))
                .filter(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
                .collect();
            if current.is_empty() {
                return Err("tool result required");
            }
            let tokens: Vec<String> = current.into_iter().rev()
                .flat_map(|message| tokens_in(&message["content"]))
                .map(|token| token.to_string()).collect();
            Ok(json!({"role": "assistant", "content": format!("ECHO:{}", tokens.join(" "))}))
        }
        Step::Text { content } => Ok(json!({"role": "assistant", "content": content})),
    }
}

fn tokens_in(value: &Value) -> Vec<duduclaw_redaction::Token> {
    let mut tokens = Vec::new();
    match value {
        Value::String(text) => {
            for (start, _) in text.match_indices("<REDACT:") {
                let tail = text.get(start..).unwrap_or("");
                if let Some(end) = tail.find('>') {
                    if let Some(token) = tail.get(..=end).and_then(duduclaw_redaction::Token::parse) {
                        tokens.push(token);
                    }
                }
            }
        }
        Value::Array(values) => values.iter().for_each(|value| tokens.extend(tokens_in(value))),
        Value::Object(values) => values.values().for_each(|value| tokens.extend(tokens_in(value))),
        _ => {}
    }
    tokens
}

fn substitute(value: &mut Value, tokens: &[duduclaw_redaction::Token]) -> Result<(), &'static str> {
    match value {
        Value::String(text) => {
            let mut rest = text.as_str();
            let mut output = String::new();
            while let Some((before, after)) = rest.split_once("{{first_token:") {
                output.push_str(before);
                let (category, tail) = after.split_once("}}").ok_or("unclosed token placeholder")?;
                let token = tokens.iter().find(|token| token.category() == category)
                    .ok_or("placeholder token missing from last user message")?;
                output.push_str(token.as_str());
                rest = tail;
            }
            output.push_str(rest);
            *text = output;
        }
        Value::Array(values) => {
            for value in values { substitute(value, tokens)?; }
        }
        Value::Object(values) => {
            for value in values.values_mut() { substitute(value, tokens)?; }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOBILE: &str = "<REDACT:TW_MOBILE:0123456789abcdef0123456789abcdef>";
    const OTHER: &str = "<REDACT:TW_MOBILE:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa>";
    const EMAIL: &str = "<REDACT:EMAIL:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb>";

    fn script() -> Vec<Step> {
        // Exercise the serialized script contract used by black-box fixtures.
        serde_json::from_value(json!([
            {"kind": "tool_call", "tool_suffix": "db_select", "arguments": {
                "table": "candidates", "filters": [{"mobile": "{{first_token:TW_MOBILE}}"}]
            }},
            {"kind": "echo_tokens"}
        ])).unwrap()
    }

    fn request(stream: bool) -> Value {
        json!({
            "model": "fake-test", "stream": stream,
            "messages": [
                {"role": "user", "content": OTHER},
                {"role": "assistant", "content": "old turn"},
                {"role": "user", "content": format!("Find {MOBILE} then {OTHER}")}
            ],
            "tools": [{"type": "function", "function": {
                "name": "mcp__duduclaw__db_select", "parameters": {"type": "object"}
            }}]
        })
    }

    async fn post(client: &reqwest::Client, model: &FakeModel, body: &Value) -> reqwest::Response {
        client.post(format!("{}/chat/completions", model.base_url()))
            .bearer_auth(model.api_key()).json(body).send().await.unwrap()
    }

    fn chunks(text: &str) -> Vec<Value> {
        let data: Vec<&str> = text.lines().filter_map(|line| line.strip_prefix("data: ")).collect();
        assert_eq!(data.last(), Some(&"[DONE]"));
        data.into_iter().filter(|line| *line != "[DONE]")
            .map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    async fn round_trip(stream: bool) {
        let temp = tempfile::tempdir().unwrap();
        let capture = temp.path().join("capture/requests.jsonl");
        let model = FakeModel::start(script(), &capture).await.unwrap();
        // Disable proxy discovery so tests cannot use a configured external proxy.
        let client = reqwest::Client::builder().no_proxy()
            .timeout(std::time::Duration::from_secs(5)).build().unwrap();
        let mut body = request(stream);
        let response = post(&client, &model, &body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let call = if stream {
            assert!(response.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
            let events = chunks(&response.text().await.unwrap());
            assert_eq!(events.len(), 2);
            assert_eq!(events[1]["choices"][0]["finish_reason"], "tool_calls");
            assert_eq!(events[0]["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
            events[0]["choices"][0]["delta"]["tool_calls"][0].clone()
        } else {
            let completion: Value = response.json().await.unwrap();
            assert_eq!(completion["object"], "chat.completion");
            assert_eq!(completion["choices"][0]["finish_reason"], "tool_calls");
            completion["choices"][0]["message"]["tool_calls"][0].clone()
        };
        assert_eq!(call["function"]["name"], "mcp__duduclaw__db_select");
        let arguments: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(arguments["filters"][0]["mobile"], MOBILE);
        let messages = body["messages"].as_array_mut().unwrap();
        messages.push(json!({"role": "assistant", "content": null, "tool_calls": [call.clone()]}));
        messages.push(json!({
            "role": "tool", "tool_call_id": call["id"],
            "content": format!("Private text must not be echoed {MOBILE} {EMAIL} {MOBILE}")
        }));
        let response = post(&client, &model, &body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let expected = format!("ECHO:{MOBILE} {EMAIL} {MOBILE}");
        if stream {
            let events = chunks(&response.text().await.unwrap());
            assert_eq!(events[0]["choices"][0]["delta"]["content"], expected);
            assert_eq!(events[1]["choices"][0]["finish_reason"], "stop");
        } else {
            let completion: Value = response.json().await.unwrap();
            assert_eq!(completion["choices"][0]["message"]["content"], expected);
            assert_eq!(completion["choices"][0]["finish_reason"], "stop");
        }
        let api_key = model.api_key().to_owned();
        model.shutdown().await.unwrap();
        let text = std::fs::read_to_string(capture).unwrap();
        assert!(!text.contains(&api_key));
        let records: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["seq"], 1);
        assert_eq!(records[1]["seq"], 2);
        assert!(chrono::DateTime::parse_from_rfc3339(records[0]["time"].as_str().unwrap()).is_ok());
        assert_eq!(records[0]["body"], request(stream));
        assert_eq!(records[1]["body"], body);
        assert_eq!(records[0]["headers"]["authorization"], "[REDACTED]");
    }

    #[tokio::test]
    async fn fake_model_non_streaming_and_capture_jsonl() {
        round_trip(false).await;
    }

    #[tokio::test]
    async fn fake_model_streaming_and_capture_jsonl() {
        round_trip(true).await;
    }

    #[test]
    fn fake_model_tool_name_suffix_match() {
        let step = Step::ToolCall { tool_suffix: "db_select".into(), arguments: json!({}) };
        let mut body = request(false);
        assert!(render(&step, &body, 1).is_ok());
        body["tools"][0]["function"]["name"] = json!("mcp__duduclaw__db_select_extra");
        assert!(render(&step, &body, 1).is_err());
        body["tools"][0]["function"]["name"] = json!("db_select");
        assert!(render(&step, &body, 1).is_ok());
        body["tools"].as_array_mut().unwrap().push(json!({
            "type": "function", "function": {"name": "other__db_select"}
        }));
        assert!(render(&step, &body, 1).is_err());
    }

    #[test]
    fn fake_model_first_token_replacement() {
        let steps = script();
        let mut body = request(false);
        let message = render(&steps[0], &body, 1).unwrap();
        let args: Value = serde_json::from_str(message["tool_calls"][0]["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["filters"][0]["mobile"], MOBILE);
        // Earlier user tokens cannot satisfy a placeholder in the current turn.
        body["messages"][2]["content"] = json!("no current token");
        assert!(render(&steps[0], &body, 1).is_err());
        let mut nested = json!({"args": ["前{{first_token:TW_MOBILE}}後{{first_token:EMAIL}}"]});
        substitute(&mut nested, &tokens_in(&json!(format!("{MOBILE} {EMAIL}")))).unwrap();
        assert_eq!(nested["args"][0], format!("前{MOBILE}後{EMAIL}"));
        assert!(substitute(&mut json!("{{first_token:TW_MOBILE"), &[]).is_err());
    }

    #[tokio::test]
    async fn fake_model_binding_is_loopback_only() {
        let temp = tempfile::tempdir().unwrap();
        let model = FakeModel::start(vec![], &temp.path().join("requests.jsonl")).await.unwrap();
        assert_eq!(model.address().ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(model.address().port(), 0);
        assert_eq!(model.base_url(), format!("http://127.0.0.1:{}/v1", model.address().port()));
        model.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn fake_model_rejects_unrelated_loopback_callers_without_capturing_body() {
        let temp = tempfile::tempdir().unwrap();
        let capture = temp.path().join("requests.jsonl");
        let model = FakeModel::start(script(), &capture).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for key in ["", "local-leak-test-fixture"] {
            let response = client.post(format!("{}/chat/completions", model.base_url()))
                .bearer_auth(key).json(&request(false)).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(std::fs::read_to_string(&capture).unwrap().is_empty());
        assert_eq!(post(&client, &model, &request(false)).await.status(), StatusCode::OK);
        model.shutdown().await.unwrap();
        assert_eq!(std::fs::read_to_string(capture).unwrap().lines().count(), 1);
    }

    #[tokio::test]
    async fn fake_model_bounded_requests_and_script_errors() {
        let temp = tempfile::tempdir().unwrap();
        let capture = temp.path().join("requests.jsonl");
        let model = FakeModel::start(script(), &capture).await.unwrap();
        let client = reqwest::Client::builder().no_proxy()
            .timeout(std::time::Duration::from_secs(5)).build().unwrap();
        let oversized = client.post(format!("{}/chat/completions", model.base_url()))
            .body(vec![b' '; MAX_REQUEST_BYTES + 1]).send().await.unwrap();
        assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let mut bad = request(false);
        bad["tools"] = json!([]);
        assert_eq!(post(&client, &model, &bad).await.status(), StatusCode::BAD_REQUEST);
        // Failed script validation is captured but does not consume the step.
        assert_eq!(post(&client, &model, &request(false)).await.status(), StatusCode::OK);
        assert_eq!(post(&client, &model, &request(false)).await.status(), StatusCode::BAD_REQUEST);
        model.shutdown().await.unwrap();
        assert_eq!(std::fs::read_to_string(capture).unwrap().lines().count(), 3);
    }
}
