//! Credential-bearing account endpoints. Errors intentionally contain no input.
use std::{net::{IpAddr, Ipv4Addr, SocketAddr}, time::Duration};
use reqwest::{Url, Method, RequestBuilder};

pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

pub fn supports_base_url(provider: &str) -> bool {
    matches!(provider, "compat" | "openai" | "xai" | "deepseek" | "minimax" |
        "groq" | "together" | "mistral" | "openrouter" | "qwen")
}

pub fn validate_account_endpoint(row: &toml::Table) -> Result<(), &'static str> {
    let provider = row.get("provider").and_then(|v| v.as_str()).unwrap_or("anthropic");
    let allow = match row.get("allow_private_network") {
        None => false,
        Some(v) => v.as_bool().ok_or("allow_private_network must be a boolean")?,
    };
    if provider == "compat" && row.get("label").and_then(|v| v.as_str()).is_none_or(|s| s.trim().is_empty()) {
        return Err("compat requires a label");
    }
    if let Some(base) = row.get("base_url") {
        if !supports_base_url(provider) || row.get("type").and_then(|v| v.as_str()) == Some("oauth") {
            return Err("base_url requires an OpenAI-compatible API-key account");
        }
        validate_base_url(base.as_str().ok_or("base_url must be a string")?, allow)?;
    } else if provider == "compat" || allow {
        return Err("base_url is required");
    }
    Ok(())
}

/// Syntax and literal-address checks; the async validator also checks DNS.
pub fn validate_base_url(raw: &str, allow_private: bool) -> Result<Url, &'static str> {
    if raw.len() > 2048 || raw.chars().any(|c| c.is_control() || c == '\\') {
        return Err("invalid base_url");
    }
    let url = Url::parse(raw).map_err(|_| "invalid base_url")?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty()
        || url.password().is_some() || url.fragment().is_some() || url.query().is_some()
    { return Err("base_url must be HTTP(S) without credentials, query or fragment"); }
    let host = host_name(&url)?;
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if ["metadata", "metadata.google.internal", "metadata.goog", "instance-data", "instance-data.ec2.internal"]
        .iter().any(|blocked| name == *blocked || name.ends_with(&format!(".{blocked}")))
    { return Err("metadata endpoint denied"); }
    if let Ok(ip) = host.parse() { check_ip(ip, url.scheme(), allow_private)?; }
    if url.scheme() == "http" && !allow_private { return Err("HTTP requires explicit private-network acknowledgement"); }
    if url.port_or_known_default().is_none_or(|p| p == 0) { return Err("invalid endpoint port"); }
    Ok(url)
}

fn host_name(url: &Url) -> Result<String, &'static str> {
    Ok(url.host_str().ok_or("base_url requires a host")?.trim_start_matches('[').trim_end_matches(']').to_owned())
}

fn v4_kind(ip: Ipv4Addr) -> Result<bool, &'static str> {
    let [a,b,c,d] = ip.octets();
    // Cloud platform virtual/metadata services remain denied even with LAN consent.
    if ip.is_link_local() || ip.is_unspecified() || a == 0 || a >= 224
        || (a == 100 && (64..=127).contains(&b)) || (a == 198 && (b == 18 || b == 19))
        || (a == 192 && b == 0 && c == 0) || ip.is_documentation()
        || [a,b,c,d] == [168,63,129,16] {
        return Err("non-public service address denied");
    }
    Ok(ip.is_loopback() || ip.is_private())
}

fn check_ip(ip: IpAddr, scheme: &str, allow_private: bool) -> Result<(), &'static str> {
    let private = match ip {
        IpAddr::V4(ip) => v4_kind(ip)?,
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() { return check_ip(v4.into(), scheme, allow_private); }
            let s = ip.segments();
            if ip.is_loopback() { true }
            else if (s[0] & 0xfe00) == 0xfc00 {
                if ip == "fd00:ec2::254".parse::<std::net::Ipv6Addr>().unwrap() {
                    return Err("metadata endpoint denied");
                }
                true
            } else {
                // Only ordinary global unicast; exclude transition/tunnel/documentation ranges.
                if (s[0] & 0xe000) != 0x2000 || s[0] == 0x2002
                    || (s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
                    || (s[0] == 0x3fff && s[1] < 0x1000)
                { return Err("non-public service address denied"); }
                false
            }
        }
    };
    if private && !allow_private { return Err("private network requires administrator acknowledgement"); }
    if !private && scheme != "https" { return Err("public endpoints require HTTPS"); }
    Ok(())
}

/// All answers are checked, and the returned transport uses ONLY those answers.
/// A new client per request prevents pooled sockets or a second DNS lookup from
/// changing the destination. TLS still verifies the original hostname.
async fn checked(raw: &str, allow_private: bool) -> Result<(Url, String, Vec<SocketAddr>), &'static str> {
    let url = validate_base_url(raw, allow_private)?;
    let host = host_name(&url)?;
    let port = url.port_or_known_default().ok_or("invalid endpoint port")?;
    let addresses: Vec<_> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host.as_str(), port)))
            .await.map_err(|_| "endpoint DNS timed out")?
            .map_err(|_| "endpoint DNS failed")?.take(65).collect()
    };
    validate_addresses(&url, &addresses, allow_private)?;
    Ok((url, host, addresses))
}

fn validate_addresses(url: &Url, addresses: &[SocketAddr], allow_private: bool) -> Result<(), &'static str> {
    if addresses.is_empty() || addresses.len() > 64 { return Err("invalid endpoint DNS answers"); }
    for address in addresses { check_ip(address.ip(), url.scheme(), allow_private)?; }
    Ok(())
}

pub async fn validate_resolved_base_url(raw: &str, allow_private: bool) -> Result<(), &'static str> {
    checked(raw, allow_private).await.map(|_| ())
}

#[derive(Clone, Copy)]
pub enum Resource { Models, ChatCompletions }

/// Derive only a fixed path from the validated base; callers cannot change origin.
pub async fn guarded_request(raw: &str, allow_private: bool, resource: Resource, timeout: Duration)
    -> Result<RequestBuilder, &'static str>
{
    let (url, host, addresses) = checked(raw, allow_private).await?;
    request_for_checked(url, &host, &addresses, resource, timeout)
}

fn request_for_checked(mut url: Url, host: &str, addresses: &[SocketAddr], resource: Resource, timeout: Duration)
    -> Result<RequestBuilder, &'static str>
{
    let suffix = match resource { Resource::Models => "models", Resource::ChatCompletions => "chat/completions" };
    url.set_path(&format!("{}/{suffix}", url.path().trim_end_matches('/')));
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, addresses).timeout(timeout).connect_timeout(Duration::from_secs(10))
        .build().map_err(|_| "endpoint transport unavailable")?;
    let method = match resource { Resource::Models => Method::GET, Resource::ChatCompletions => Method::POST };
    Ok(client.request(method, url))
}

/// Keeps transport classification without formatting URLs in diagnostics.
pub enum BodyError { TooLarge, Read(reqwest::Error) }
impl std::fmt::Debug for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::TooLarge => "response too large", Self::Read(_) => "response read failed" })
    }
}

pub async fn bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, BodyError> {
    if response.content_length().is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) { return Err(BodyError::TooLarge); }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(BodyError::Read)? {
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) { return Err(BodyError::TooLarge); }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base_url_rejects_link_local_and_metadata() {
        for host in ["169.254.169.254", "169.254.1.2", "[fe80::1]", "[fd00:ec2::254]", "metadata.google.internal", "metadata.google.internal.", "100.100.100.200", "168.63.129.16", "[::ffff:169.254.169.254]", "[64:ff9b::a9fe:a9fe]"] {
            assert!(validate_base_url(&format!("https://{host}/v1"), true).is_err(), "{host}");
        }
    }
    #[test]
    fn http_allowed_only_for_private_hosts() {
        for host in ["127.0.0.1", "10.0.0.1", "172.16.0.1", "192.168.1.1", "[::1]", "[fd12::1]"] {
            assert!(validate_base_url(&format!("http://{host}/v1"), true).is_ok());
            assert!(validate_base_url(&format!("http://{host}/v1"), false).is_err());
        }
        assert!(validate_base_url("http://8.8.8.8/v1", true).is_err());
    }
    #[test]
    fn base_url_with_credentials_rejected() {
        for raw in ["https://user:secret@example.com", "https://user@example.com", "https://example.com/?key=secret", "https://example.com/#secret"] {
            assert!(validate_base_url(raw, false).is_err());
        }
    }
    #[test]
    fn all_dns_answers_must_pass_policy() {
        let url = validate_base_url("https://example.com/v1", false).unwrap();
        let public = "8.8.8.8:443".parse().unwrap();
        assert!(validate_addresses(&url, &[public], false).is_ok());
        for denied in ["10.0.0.1:443", "169.254.169.254:443", "[::1]:443"] {
            assert!(validate_addresses(&url, &[public, denied.parse().unwrap()], false).is_err());
        }
        assert!(validate_addresses(&url, &[], false).is_err());
    }
    #[tokio::test]
    async fn checked_dns_is_pinned_and_redirects_never_receive_credentials() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = destination.local_addr().unwrap();
        let redirect_addr = redirect.local_addr().unwrap();
        // .invalid cannot resolve: success proves the checked address was used.
        let url = validate_base_url(&format!("http://fixture.invalid:{}/v1", addr.port()), true).unwrap();
        validate_addresses(&url, &[addr], true).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = destination.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            let response = format!("HTTP/1.1 302 Found\r\nLocation: http://{redirect_addr}/stolen\r\nContent-Length: 0\r\n\r\n");
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(bytes).unwrap()
        });
        let response = request_for_checked(url, "fixture.invalid", &[addr], Resource::Models, Duration::from_secs(2))
            .unwrap().bearer_auth("fixture-secret").send().await.unwrap();
        assert_eq!(response.status(), 302);
        let request = server.await.unwrap();
        assert!(request.starts_with("GET /v1/models HTTP/1.1"));
        assert!(request.contains("fixture.invalid:"));
        assert!(request.contains("Bearer fixture-secret"));
        assert!(tokio::time::timeout(Duration::from_millis(30), redirect.accept()).await.is_err());
    }

}
