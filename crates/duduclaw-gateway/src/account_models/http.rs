//! Credential-bearing requests use the shared endpoint guard.

use super::store::AccountModel;
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use std::time::Duration;

pub(super) const MAX_BYTES: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

/// No request URL, response body, header, or library error can escape in an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProbeError {
    pub kind: &'static str,
    pub status: Option<u16>,
}

impl ProbeError {
    pub(super) fn new(kind: &'static str) -> Self { Self { kind, status: None } }
}

fn endpoint(vendor: &str) -> Option<&'static str> {
    Some(match vendor {
        "anthropic" => "https://api.anthropic.com/v1/models",
        "openai" => "https://api.openai.com/v1/models",
        "xai" => "https://api.x.ai/v1/models",
        "gemini" => "https://generativelanguage.googleapis.com/v1beta/models",
        "minimax" => "https://api.minimax.io/v1/models",
        "deepseek" => "https://api.deepseek.com/v1/models",
        "openrouter" => "https://openrouter.ai/api/v1/models",
        "groq" => "https://api.groq.com/openai/v1/models",
        "mistral" => "https://api.mistral.ai/v1/models",
        "together" => "https://api.together.xyz/v1/models",
        "qwen" => "https://dashscope.aliyuncs.com/compatible-mode/v1/models",
        // No fixed model endpoint is defined for Azure or self-hosted compat.
        _ => return None,
    })
}

pub(crate) async fn probe(vendor: &str, key: &str) -> Result<Vec<AccountModel>, ProbeError> {
    let url = endpoint(vendor).ok_or_else(|| ProbeError::new("unsupported"))?;
    let base = url.strip_suffix("/models").ok_or_else(|| ProbeError::new("endpoint"))?;
    probe_guarded(base, false, vendor, key).await
}

pub(crate) async fn probe_custom(base: &str, allow_private: bool, key: &str) -> Result<Vec<AccountModel>, ProbeError> {
    probe_guarded(base, allow_private, "compat", key).await
}

async fn probe_guarded(base: &str, allow_private: bool, vendor: &str, key: &str) -> Result<Vec<AccountModel>, ProbeError> {
    tokio::time::timeout(TIMEOUT, async {
        let req = duduclaw_core::base_url_policy::guarded_request(base, allow_private,
            duduclaw_core::base_url_policy::Resource::Models, TIMEOUT).await
            .map_err(|_| ProbeError::new("endpoint"))?;
        request_builder(req, vendor, key, TIMEOUT).await
    }).await.map_err(|_| ProbeError::new("timeout"))?
}

#[cfg(test)]
fn client(timeout: Duration, https_only: bool) -> Result<reqwest::Client, ProbeError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(https_only)
        // Do not let a host proxy environment variable redirect account secrets.
        .no_proxy()
        .timeout(timeout)
        .connect_timeout(timeout)
        .build().map_err(|_| ProbeError::new("transport"))
}

// Private: only production `probe` and local fixture tests can supply a URL.
#[cfg(test)]
async fn request(
    client: &reqwest::Client, url: &str, vendor: &str, key: &str, timeout: Duration,
) -> Result<Vec<AccountModel>, ProbeError> {
    request_builder(client.get(url), vendor, key, timeout).await
}

async fn request_builder(mut req: reqwest::RequestBuilder, vendor: &str, key: &str, timeout: Duration) -> Result<Vec<AccountModel>, ProbeError> {
    if key.is_empty() { return Err(ProbeError::new("credential")); }
    let value = if matches!(vendor, "anthropic" | "gemini") {
        key.to_owned()
    } else {
        format!("Bearer {key}")
    };
    let mut secret = HeaderValue::from_str(&value).map_err(|_| ProbeError::new("credential"))?;
    secret.set_sensitive(true);
    req = req.header("accept", "application/json");
    req = match vendor {
        "anthropic" => req.header("x-api-key", secret).header("anthropic-version", "2023-06-01"),
        "gemini" => req.header("x-goog-api-key", secret),
        _ => req.header(AUTHORIZATION, secret),
    };
    tokio::time::timeout(timeout, async {
        let mut response = req.send().await.map_err(transport_error)?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(ProbeError { kind: if matches!(status, 401 | 403) { "auth" } else { "http" }, status: Some(status) });
        }
        let json_type = response.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next()).map(str::trim)
            .is_some_and(|v| v.eq_ignore_ascii_case("application/json"));
        if !json_type { return Err(ProbeError::new("json")); }
        if response.content_length().is_some_and(|size| size > MAX_BYTES as u64) {
            return Err(ProbeError::new("size"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > MAX_BYTES.saturating_sub(bytes.len()) {
                return Err(ProbeError::new("size"));
            }
            bytes.extend_from_slice(&chunk);
        }
        parse(vendor, &bytes, key)
    }).await.map_err(|_| ProbeError::new("timeout"))?
}

fn transport_error(error: reqwest::Error) -> ProbeError {
    ProbeError::new(if error.is_timeout() { "timeout" } else { "transport" })
}

fn valid_model_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._:/".contains(&c))
        && id.split(['/', ':']).all(|part| !part.is_empty() && !matches!(part, "." | ".."))
}

pub(super) fn parse(vendor: &str, bytes: &[u8], key: &str) -> Result<Vec<AccountModel>, ProbeError> {
    if bytes.len() > MAX_BYTES { return Err(ProbeError::new("size")); }
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| ProbeError::new("json"))?;
    let rows = value.get(if vendor == "gemini" { "models" } else { "data" })
        .and_then(|v| v.as_array()).ok_or_else(|| ProbeError::new("json"))?;
    let mut models = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for row in rows {
        let Some(raw_id) = row.get(if vendor == "gemini" { "name" } else { "id" }).and_then(|v| v.as_str()) else { continue; };
        let id = if vendor == "gemini" { raw_id.strip_prefix("models/").unwrap_or(raw_id) } else { raw_id };
        // Structured API ids are not prose scraped from a CLI menu. Providers
        // may use aliases without digits or qualified repository/deployment ids.
        if !valid_model_id(id) || (!key.is_empty() && id.contains(key)) { continue; }
        let label = row.get(if vendor == "gemini" { "displayName" } else if vendor == "anthropic" { "display_name" } else { "name" })
            .and_then(|v| v.as_str()).filter(|v| !v.is_empty()).unwrap_or(id);
        // Even an upstream echo of the credential must never enter a cache.
        let label = if !key.is_empty() && label.contains(key) { id } else { label };
        let label: String = label.chars().filter(|c| !c.is_control()).collect();
        if seen.insert(id.to_owned()) {
            models.push(AccountModel::new(id, &duduclaw_core::truncate_chars(&label, 80)));
        }
    }
    if !rows.is_empty() && models.is_empty() { return Err(ProbeError::new("models")); }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn parse_vendor_responses() {
        for (vendor, body, id, label) in [
            ("anthropic", r#"{"data":[{"id":"claude-sonnet-4-5","display_name":"Sonnet"}]}"#, "claude-sonnet-4-5", "Sonnet"),
            ("openai", r#"{"data":[{"id":"gpt-5.5"}]}"#, "gpt-5.5", "gpt-5.5"),
            ("xai", r#"{"data":[{"id":"grok-4.1"}]}"#, "grok-4.1", "grok-4.1"),
            ("gemini", r#"{"models":[{"name":"models/gemini-3.1-pro","displayName":"Gemini"}]}"#, "gemini-3.1-pro", "Gemini"),
            ("compat", r#"{"data":[{"id":"MiniMax-M2.5","name":"MiniMax"}]}"#, "MiniMax-M2.5", "MiniMax"),
        ] {
            let models = parse(vendor, body.as_bytes(), "fixture-secret").unwrap();
            assert_eq!(models.len(), 1);
            assert_eq!((&*models[0].id, &*models[0].label), (id, label));
        }
        assert!(parse("openai", br#"{"data":[{"id":"https://attacker.test"}]}"#, "key").is_err());
        let label = "字".repeat(100);
        let body = serde_json::json!({"data":[{"id":"gpt-5.5", "name":label}]}).to_string();
        assert_eq!(parse("openai", body.as_bytes(), "key").unwrap()[0].label.chars().count(), 80);
    }

    async fn fixture(response: String, delay: Duration) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/models", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            loop {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 { break; }
                received.extend_from_slice(&buf[..n]);
                if received.windows(4).any(|w| w == b"\r\n\r\n") { break; }
            }
            tokio::time::sleep(delay).await;
            let _ = stream.write_all(response.as_bytes()).await;
            String::from_utf8(received).unwrap()
        });
        (url, task)
    }

    #[tokio::test]
    async fn probe_respects_size_and_timeout() {
        let client = client(Duration::from_secs(1), false).unwrap();
        let (url, task) = fixture(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", MAX_BYTES + 1), Duration::ZERO).await;
        assert_eq!(request(&client, &url, "openai", "fixture", Duration::from_secs(1)).await.unwrap_err().kind, "size");
        task.await.unwrap();
        // No Content-Length: enforce the limit while reading chunks too.
        let (url, task) = fixture(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}", "x".repeat(MAX_BYTES + 1)), Duration::ZERO).await;
        assert_eq!(request(&client, &url, "openai", "fixture", Duration::from_secs(1)).await.unwrap_err().kind, "size");
        task.await.unwrap();
        let (url, task) = fixture(String::new(), Duration::from_millis(100)).await;
        assert_eq!(request(&client, &url, "openai", "fixture", Duration::from_millis(10)).await.unwrap_err().kind, "timeout");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn probe_no_cross_host_redirect() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (url, task) = fixture(format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{}/stolen\r\nContent-Length: 0\r\n\r\n", target.local_addr().unwrap().port()), Duration::ZERO).await;
        let client = client(Duration::from_secs(1), false).unwrap();
        let error = request(&client, &url, "anthropic", "fixture-secret", Duration::from_secs(1)).await.unwrap_err();
        assert_eq!(error.status, Some(302));
        assert!(task.await.unwrap().contains("x-api-key: fixture-secret"));
        assert!(tokio::time::timeout(Duration::from_millis(30), target.accept()).await.is_err());
    }

    #[tokio::test]
    async fn account_key_is_in_header_only_and_status_is_sanitized() {
        let client = client(Duration::from_secs(1), false).unwrap();
        for vendor in ["anthropic", "openai", "xai", "gemini", "minimax"] {
            let (url, task) = fixture("HTTP/1.1 401 Unauthorized\r\nContent-Length: 14\r\n\r\nfixture-secret".into(), Duration::ZERO).await;
            let err = request(&client, &url, vendor, "fixture-secret", Duration::from_secs(1)).await.unwrap_err();
            assert_eq!(err, ProbeError { kind: "auth", status: Some(401) });
            let received = task.await.unwrap();
            assert!(!received.lines().next().unwrap().contains("fixture-secret"));
            let header = match vendor { "anthropic" => "x-api-key: fixture-secret", "gemini" => "x-goog-api-key: fixture-secret", _ => "authorization: Bearer fixture-secret" };
            assert!(received.contains(header));
        }
    }

    #[tokio::test]
    async fn custom_probe_requires_consent_and_uses_guarded_client() {
        let body = r#"{"data":[{"id":"local-model"}]}"#;
        let (url, server) = fixture(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()), Duration::ZERO).await;
        let base = url.strip_suffix("/models").unwrap();
        assert_eq!(probe_custom(base, false, "fixture-secret").await.unwrap_err().kind, "endpoint");
        assert_eq!(probe_custom(base, true, "fixture-secret").await.unwrap()[0].id, "local-model");
        let sent = server.await.unwrap();
        assert!(sent.contains("authorization: Bearer fixture-secret"));
        let (url, server) = fixture(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", MAX_BYTES + 1), Duration::ZERO).await;
        assert_eq!(probe_custom(url.strip_suffix("/models").unwrap(), true, "fixture").await.unwrap_err().kind, "size");
        server.await.unwrap();
    }

    #[test]
    fn official_endpoints_only() {
        for vendor in ["anthropic", "openai", "xai", "gemini", "minimax", "deepseek", "openrouter", "groq", "mistral"] {
            let url = reqwest::Url::parse(endpoint(vendor).unwrap()).unwrap();
            assert_eq!(url.scheme(), "https");
            assert!(url.query().is_none());
            assert!(url.username().is_empty());
        }
        for vendor in ["compat", "openai.evil.com", "http://127.0.0.1", "azure"] { assert!(endpoint(vendor).is_none()); }
    }

    #[test]
    fn structured_model_ids_accept_aliases_and_qualified_names_without_accepting_urls() {
        for id in ["local-model", "default", "org/model-name:latest", "deployment_name", "o3"] {
            let body = serde_json::json!({"data":[{"id":id}]}).to_string();
            assert_eq!(parse("compat", body.as_bytes(), "fixture-secret").unwrap()[0].id, id);
        }
        for id in ["https://attacker.test/model", "../model", "org//model", "model name", "model\n", ""] {
            let body = serde_json::json!({"data":[{"id":id}]}).to_string();
            assert!(parse("compat", body.as_bytes(), "fixture-secret").is_err(), "{id:?}");
        }
    }

    #[test]
    fn echoed_key_is_not_a_model_or_label() {
        let key = "sk-secret-123";
        let body = serde_json::json!({"data":[{"id":key},{"id":"gpt-5.5","name":format!("echo {key}")}]}).to_string();
        let serialized = serde_json::to_string(&parse("openai", body.as_bytes(), key).unwrap()).unwrap();
        assert!(!serialized.contains(key));
    }
}
