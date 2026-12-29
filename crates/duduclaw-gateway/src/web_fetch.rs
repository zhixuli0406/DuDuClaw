//! HTTP fetch with caching, rate limiting, and SSRF prevention.
//!
//! Implements the L1 layer of the browser automation pipeline — plain HTTP
//! fetch before escalating to headless browsers or computer use.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Maximum response body size (5 MB).
const MAX_RESPONSE_SIZE: u64 = 5 * 1024 * 1024;

/// Maximum number of HTTP 3xx redirect hops followed for non-workflow fetches.
const MAX_REDIRECTS: usize = 5;

/// Default cache TTL in seconds (24 hours).
const DEFAULT_TTL_SECONDS: u64 = 86_400;

/// HTTP client timeout in seconds.
const CLIENT_TIMEOUT_SECONDS: u64 = 30;

/// Default rate limit: requests per minute per agent.
const DEFAULT_RATE_LIMIT: usize = 10;

/// Rate limit sliding window duration.
const RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Errors returned by the web fetch layer.
#[derive(Debug)]
pub enum FetchError {
    /// The URL targets an internal/dangerous resource.
    SsrfBlocked(String),
    /// The agent has exceeded its rate limit.
    RateLimited,
    /// The response body exceeds `MAX_RESPONSE_SIZE`.
    TooLarge,
    /// The request timed out.
    Timeout,
    /// Non-2xx HTTP response.
    HttpError(u16, String),
    /// Filesystem or serialization I/O error.
    IoError(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SsrfBlocked(reason) => write!(f, "SSRF blocked: {reason}"),
            Self::RateLimited => write!(f, "rate limit exceeded"),
            Self::TooLarge => write!(f, "response exceeds {MAX_RESPONSE_SIZE} bytes"),
            Self::Timeout => write!(f, "request timed out"),
            Self::HttpError(code, msg) => write!(f, "HTTP {code}: {msg}"),
            Self::IoError(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for FetchError {}

// ---------------------------------------------------------------------------
// Result type
// ---------------------------------------------------------------------------

/// Successful fetch result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchResult {
    pub url: String,
    pub status_code: u16,
    pub content_type: String,
    pub body: String,
    pub cached: bool,
    pub fetched_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// SSRF prevention
// ---------------------------------------------------------------------------

/// Validate that a URL is safe to fetch (not targeting internal resources).
///
/// Public so other download paths (`media::download_url`) can share the same
/// SSRF gate. Note this is the pattern-level check only — the DNS-rebind
/// defence is [`resolve_public_addrs`], which callers that actually dial
/// (here, and the resident-sensing tick sources) run immediately before
/// connecting.
pub fn validate_url(url: &str) -> Result<reqwest::Url, FetchError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| FetchError::SsrfBlocked(format!("invalid URL: {e}")))?;

    // Block dangerous schemes.
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(FetchError::SsrfBlocked(format!(
            "blocked scheme: {scheme}://"
        )));
    }

    // Resolve the host.
    let host = parsed
        .host_str()
        .ok_or_else(|| FetchError::SsrfBlocked("missing host".into()))?;

    // Block well-known internal hostnames (strip any trailing DNS root dot).
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower == "0.0.0.0"
    {
        return Err(FetchError::SsrfBlocked(format!(
            "blocked host: {host_lower}"
        )));
    }

    // Block cloud metadata endpoints (GCP, AWS, Azure). Callers that perform
    // network I/O additionally enforce per-hop DNS re-pinning via
    // `resolve_public_addrs` and send `Metadata-Flavor: none`.
    let blocked_metadata_hosts = [
        "metadata.google.internal",
        "169.254.169.254",
        "metadata.azure.com",
        "metadata.azure.internal",
        "instance-data.ec2.internal",
        "169.254.170.2",
    ];
    if blocked_metadata_hosts.iter().any(|h| host_lower == *h) {
        return Err(FetchError::SsrfBlocked(format!(
            "blocked metadata endpoint: {host_lower}"
        )));
    }

    // Try to parse as IP and check for internal ranges.
    // Strip trailing dot and IPv6 brackets (`host_str` returns `"[::1]"` for IPv6).
    let host_bare = host
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']');
    if let Ok(ip) = host_bare.parse::<IpAddr>() {
        if is_internal_ip(&ip) {
            return Err(FetchError::SsrfBlocked(format!(
                "blocked internal IP: {ip}"
            )));
        }
    }

    Ok(parsed)
}

/// Returns `true` if the IP address is not a public internet address.
///
/// Delegates to [`duduclaw_core::net_addr::is_public_ip`], the single
/// workspace-wide classifier (private, shared/CGNAT, loopback, link-local,
/// documentation, benchmarking, multicast, reserved, and IPv6 forms that
/// embed one of those IPv4 addresses). `pub(crate)` so every outbound path in
/// the gateway classifies an address with ONE implementation — a second copy
/// of "which ranges are internal" is exactly how an SSRF gate rots out of
/// sync with itself.
pub(crate) fn is_internal_ip(ip: &IpAddr) -> bool {
    !duduclaw_core::net_addr::is_public_ip(ip)
}

// ---------------------------------------------------------------------------
// DNS re-pin (shared)
// ---------------------------------------------------------------------------

/// Screen an already-resolved address set: the whole set is refused unless
/// **every** address is public.
///
/// All-or-nothing rather than "filter out the internal ones" on purpose. A
/// hostname that answers with one public and one internal address is either
/// misconfigured or actively rebinding; connecting to the public half of that
/// answer would leave the rebinding attempt silently half-successful. Pure (no
/// I/O) so the policy is testable without a resolver.
pub(crate) fn vet_resolved_addrs(
    host: &str,
    addrs: Vec<std::net::SocketAddr>,
) -> Result<Vec<std::net::SocketAddr>, FetchError> {
    if addrs.is_empty() {
        return Err(FetchError::SsrfBlocked(format!(
            "DNS returned no results for {host}"
        )));
    }
    if let Some(bad) = addrs.iter().find(|a| is_internal_ip(&a.ip())) {
        return Err(FetchError::SsrfBlocked(format!(
            "DNS rebinding detected: {host} resolved to private IP {}",
            bad.ip()
        )));
    }
    Ok(addrs)
}

/// Resolve `host:port` **now** and return every address, having proved they are
/// all public ([`vet_resolved_addrs`]).
///
/// This is the DNS re-pin primitive shared by [`web_fetch_cached`] and the
/// resident-sensing tick sources: the caller pins the returned addresses into
/// the connection it is about to make (reqwest `resolve_to_addrs`, or a
/// `TcpStream` dialled straight at them), so the address that was validated is
/// the address that is dialled — closing the window between "validated the
/// name" and "connected to whatever the name resolves to now".
pub(crate) async fn resolve_public_addrs(
    host: &str,
    port: u16,
) -> Result<Vec<std::net::SocketAddr>, FetchError> {
    #[cfg(test)]
    if let Some((addrs, unvetted)) = test_dns::lookup(host) {
        return if unvetted { Ok(addrs) } else { vet_resolved_addrs(host, addrs) };
    }
    let target = format!("{host}:{port}");
    // `to_socket_addrs` blocks; keep it off the async executor exactly as the
    // original inline implementation here did.
    let resolved: Vec<std::net::SocketAddr> = tokio::task::spawn_blocking(move || {
        target
            .to_socket_addrs()
            .map(|iter| iter.collect::<Vec<_>>())
            .map_err(|e| FetchError::SsrfBlocked(format!("DNS resolution failed: {e}")))
    })
    .await
    .map_err(|e| FetchError::SsrfBlocked(format!("DNS task failed: {e}")))??;

    let vetted = vet_resolved_addrs(host, resolved);
    if let Err(e) = &vetted {
        warn!(host = %host, error = %e, "DNS re-pin refused the resolved address set");
    }
    vetted
}

/// Test-only DNS answers for [`resolve_public_addrs`] (compiled out of
/// production). Use a unique host per test: tests share the process.
#[cfg(test)]
pub(crate) mod test_dns {
    use std::{collections::HashMap, net::SocketAddr, sync::Mutex};
    static ANSWERS: Mutex<Option<HashMap<String, (Vec<SocketAddr>, bool)>>> = Mutex::new(None);
    fn set(host: &str, addrs: Vec<SocketAddr>, unvetted: bool) {
        ANSWERS.lock().unwrap().get_or_insert_with(HashMap::new).insert(host.to_owned(), (addrs, unvetted));
    }
    /// Answer `host` with `addrs`; the public-address screen still applies.
    pub(crate) fn answer(host: &str, addrs: Vec<SocketAddr>) { set(host, addrs, false) }
    /// Answer `host` with `addrs` and skip the screen, so a loopback fixture
    /// server can stand in for a public origin in redirect tests.
    pub(crate) fn answer_unvetted(host: &str, addrs: Vec<SocketAddr>) { set(host, addrs, true) }
    pub(super) fn lookup(host: &str) -> Option<(Vec<SocketAddr>, bool)> {
        ANSWERS.lock().unwrap().as_ref().and_then(|answers| answers.get(host).cloned())
    }
}

// ---------------------------------------------------------------------------
// Cache helpers
// ---------------------------------------------------------------------------

/// Normalize a URL for consistent cache key derivation (R4-M1).
///
/// Lowercases the host, removes trailing slashes from the path, and sorts
/// query parameters so that semantically equivalent URLs map to the same key.
fn normalize_cache_url(url: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(url) {
        // Lowercase the host
        if let Some(host) = parsed.host_str() {
            let lower_host = host.to_lowercase();
            let _ = parsed.set_host(Some(&lower_host));
        }
        // Remove trailing slash from non-root path
        let path = parsed.path().trim_end_matches('/').to_string();
        parsed.set_path(if path.is_empty() { "/" } else { &path });
        // Sort query parameters
        if let Some(query) = parsed.query() {
            if !query.is_empty() {
                let mut params: Vec<&str> = query.split('&').collect();
                params.sort_unstable();
                parsed.set_query(Some(&params.join("&")));
            }
        }
        parsed.to_string()
    } else {
        url.to_string()
    }
}

/// Derive a cache file path from the URL.
fn cache_path(url: &str, cache_dir: &Path) -> PathBuf {
    let normalized = normalize_cache_url(url);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let hash = hex::encode(hasher.finalize());
    cache_dir.join(hash)
}

/// Metadata stored alongside the cached body.
#[derive(Debug, Serialize, Deserialize)]
struct CacheMeta {
    url: String,
    status_code: u16,
    content_type: String,
    fetched_at: DateTime<Utc>,
}

/// Try to load a cached response if it exists and hasn't expired.
fn load_cache(url: &str, ttl_seconds: u64, cache_dir: &Path) -> Option<FetchResult> {
    let body_path = cache_path(url, cache_dir);
    let meta_path = body_path.with_extension("meta.json");

    let meta_bytes = std::fs::read(&meta_path).ok()?;
    let meta: CacheMeta = serde_json::from_slice(&meta_bytes).ok()?;

    // Check TTL.
    let age = Utc::now().signed_duration_since(meta.fetched_at);
    if age.num_seconds() as u64 > ttl_seconds {
        return None;
    }

    let body = std::fs::read_to_string(&body_path).ok()?;

    Some(FetchResult {
        url: meta.url,
        status_code: meta.status_code,
        content_type: meta.content_type,
        body,
        cached: true,
        fetched_at: meta.fetched_at,
    })
}

/// Protected reads are bounded before allocation and bind metadata to the
/// exact requested URL, even when legacy key normalization merges two URLs.
fn load_protected_cache(url: &str, ttl_seconds: u64, cache_dir: &Path) -> Option<FetchResult> {
    use std::io::Read;
    let body_path = cache_path(url, cache_dir);
    let mut metadata = Vec::new();
    std::fs::File::open(body_path.with_extension("meta.json")).ok()?
        .take(16 * 1024 + 1).read_to_end(&mut metadata).ok()?;
    if metadata.len() > 16 * 1024 { return None; }
    let meta: CacheMeta = serde_json::from_slice(&metadata).ok()?;
    let age = Utc::now().signed_duration_since(meta.fetched_at).num_seconds();
    if meta.url != url || !(200..300).contains(&meta.status_code) || age < 0 || age as u64 > ttl_seconds {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(body_path).ok()?.take(MAX_RESPONSE_SIZE + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_RESPONSE_SIZE { return None; }
    Some(FetchResult { url: meta.url, status_code: meta.status_code, content_type: meta.content_type,
        body: String::from_utf8(bytes).ok()?, cached: true, fetched_at: meta.fetched_at })
}

/// Persist a fetch result to the cache directory.
fn save_cache(result: &FetchResult, cache_dir: &Path) -> Result<(), FetchError> {
    verify_fetch_authority()?;
    std::fs::create_dir_all(cache_dir).map_err(|e| FetchError::IoError(e.to_string()))?;

    let body_path = cache_path(&result.url, cache_dir);
    let meta_path = body_path.with_extension("meta.json");

    let meta = CacheMeta {
        url: result.url.clone(),
        status_code: result.status_code,
        content_type: result.content_type.clone(),
        fetched_at: result.fetched_at,
    };

    let meta_json =
        serde_json::to_vec_pretty(&meta).map_err(|e| FetchError::IoError(e.to_string()))?;

    verify_fetch_authority()?;
    std::fs::write(&body_path, &result.body).map_err(|e| FetchError::IoError(e.to_string()))?;
    verify_fetch_authority()?;
    std::fs::write(&meta_path, &meta_json).map_err(|e| FetchError::IoError(e.to_string()))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Rate limiter
// ---------------------------------------------------------------------------

/// Sliding-window rate limiter keyed by agent ID.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
    max_requests: usize,
}

impl RateLimiter {
    /// Create a new rate limiter with the default limit.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_requests: DEFAULT_RATE_LIMIT,
        }
    }

    /// Create a rate limiter with a custom per-agent limit.
    pub fn with_limit(max_requests: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_requests,
        }
    }

    /// Returns `true` if the request is allowed, `false` if rate-limited.
    pub fn check(&self, agent_id: &str) -> bool {
        let mut map = self.inner.lock().expect("rate limiter lock poisoned");
        let window = map.entry(agent_id.to_string()).or_default();
        let now = Instant::now();

        // Discard entries older than the sliding window.
        while let Some(&front) = window.front() {
            if now.duration_since(front) > RATE_WINDOW {
                window.pop_front();
            } else {
                break;
            }
        }

        if window.len() >= self.max_requests {
            return false;
        }

        window.push_back(now);
        true
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Fetch a URL with disk caching and SSRF validation.
///
/// Checks the local cache first; on miss, performs an HTTP GET and stores the
/// response. The cache key is the SHA-256 of the URL.
pub async fn web_fetch_cached(
    url: &str,
    ttl_seconds: u64,
    cache_dir: &Path,
) -> Result<FetchResult, FetchError> {
    web_fetch_inner(url, ttl_seconds, cache_dir, false, false).await
}

/// Protected MCP fetches may only contact the granted origin. Do not follow
/// redirects or reuse a cache populated by the legacy redirecting client.
pub async fn web_fetch_protected_cached(url: &str, ttl_seconds: u64, cache_dir: &Path)
    -> Result<FetchResult, FetchError> {
    validate_workflow_public_url(url)?;
    web_fetch_inner(url, ttl_seconds, &cache_dir.join("protected-no-redirect-v1"), false, true).await
}

/// One gateway-wide 10/minute budget shared by protected fetch and extraction,
/// including cache hits. Recreating a per-run factory cannot reset this limit.
pub fn admit_protected_tool_fetch() -> bool {
    static LIMITER: std::sync::LazyLock<RateLimiter> = std::sync::LazyLock::new(RateLimiter::new);
    LIMITER.check("protected-mcp")
}

/// Workflow-only public-page read: same URL/DNS/SSRF limits, no redirects,
/// no credential forwarding and no stale cache or disk effect.
/// The CLI validates the exact URL against its immutable workflow step first.
pub fn validate_workflow_public_url(url: &str) -> Result<reqwest::Url, FetchError> {
    // Reject userinfo before URL logging, DNS, HTTP or source evidence. Reqwest
    // otherwise extracts it and automatically sends HTTP Basic Authorization.
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| FetchError::SsrfBlocked("invalid workflow public URL".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(FetchError::SsrfBlocked(
            "workflow public URL must not contain userinfo".into(),
        ));
    }
    // Preserve the existing scheme/host/IP policy. Its errors contain only a
    // classified reason, never the supplied full credential-bearing URL.
    validate_url(url)
}
pub async fn web_fetch_workflow(url: &str) -> Result<FetchResult, FetchError> {
    validate_workflow_public_url(url)?;
    web_fetch_inner(url, 0, Path::new(""), true, false).await
}

async fn web_fetch_inner(
    url: &str,
    ttl_seconds: u64,
    cache_dir: &Path,
    workflow: bool,
    protected: bool,
) -> Result<FetchResult, FetchError> {
    verify_fetch_authority()?;
    // 1. SSRF check.
    let validated = validate_url(url)?;

    // 2. Cache lookup.
    let ttl = if ttl_seconds == 0 {
        DEFAULT_TTL_SECONDS
    } else {
        ttl_seconds
    };

    if !workflow {
        let cached = if protected { load_protected_cache(url, ttl, cache_dir) }
            else { load_cache(url, ttl, cache_dir) };
        if let Some(hit) = cached {
            info!(url, "web_fetch cache hit");
            return Ok(hit);
        }
    }

    // 3. Live fetch.
    // Isolated/protected fetches never use an ambient proxy. An ordinary
    // workflow read keeps the product's staging-proxy contract (the workflow
    // executor only injects an explicit 127.0.0.1 proxy for a staging home).
    let direct = protected || duduclaw_mcp_boundary::io_authority::is_scoped();
    let (status, content_type, bytes) = fetch_live(
        url,
        validated,
        workflow || protected,
        direct,
        MAX_RESPONSE_SIZE,
        CLIENT_TIMEOUT_SECONDS,
        "DuDuClaw/1.0",
    )
    .await?;

    let body = if workflow {
        String::from_utf8(bytes)
            .map_err(|_| FetchError::IoError("workflow page body is not UTF-8".into()))?
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let result = FetchResult {
        url: url.to_string(),
        status_code: status,
        content_type,
        body,
        cached: false,
        fetched_at: Utc::now(),
    };

    verify_fetch_authority()?;
    // 4. Persist to cache (best-effort).
    if !workflow {
        if let Err(e) = save_cache(&result, cache_dir) {
            warn!(%e,"failed to save web_fetch cache");
        }
    }

    Ok(result)
}


fn verify_fetch_authority() -> Result<(), FetchError> {
    duduclaw_mcp_boundary::io_authority::verify_before_io()
        .map_err(|_| FetchError::IoError("isolated fetch authority unavailable".into()))
}

/// Resolve a relative redirect and apply the same URL policy as the initial GET.
fn resolve_redirect_hop(
    current_url: &reqwest::Url,
    location: &str,
) -> Result<reqwest::Url, FetchError> {
    let next = current_url
        .join(location)
        .map_err(|e| FetchError::SsrfBlocked(format!("invalid redirect target: {e}")))?;
    validate_url(next.as_str())
}

/// Live fetch of a validated URL: per-hop URL validation, DNS re-pinning,
/// bounded manual redirect handling (`Policy::none()`), and size cap.
/// Returns `(status, content type, body bytes)`; non-2xx is an error.
async fn fetch_live(
    url: &str,
    validated: reqwest::Url,
    no_redirect: bool,
    direct: bool,
    max_bytes: u64,
    timeout_secs: u64,
    user_agent: &str,
) -> Result<(u16, String, Vec<u8>), FetchError> {
    info!(url, "web_fetch cache miss — fetching");

    let mut current_url = validated;
    let mut redirects = 0usize;

    let (status, mut response) = loop {
        // DNS rebinding defence: resolve the hostname for this hop now, verify
        // every answer is public, then pin those addresses into a one-shot
        // client with redirects disabled so every hop is independently pinned.
        let host = current_url
            .host_str()
            .ok_or_else(|| FetchError::SsrfBlocked("missing host".into()))?
            .to_string();
        let port = current_url.port_or_known_default().unwrap_or(443);
        let resolved_addrs = resolve_public_addrs(&host, port).await?;

        let mut client_builder = reqwest::Client::builder();
        // Redirect-following, protected and isolated fetches connect directly
        // to the screened addresses. The workflow staging proxy is limited
        // to requests with redirects disabled.
        if direct || !no_redirect {
            client_builder = client_builder.no_proxy();
        }
        let pinned_client = client_builder
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &resolved_addrs)
            .build()
            .map_err(|e| FetchError::IoError(format!("failed to build pinned client: {e}")))?;

        verify_fetch_authority()?;
        let resp = pinned_client
            .get(current_url.as_str())
            .header("User-Agent", user_agent)
            // Blocks GCP metadata server from responding to SSRF requests.
            // See: https://cloud.google.com/compute/docs/metadata/querying-metadata
            .header("Metadata-Flavor", "none")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    FetchError::Timeout
                } else {
                    FetchError::IoError(e.to_string())
                }
            })?;

        let status = resp.status().as_u16();
        if !no_redirect && matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc_header) = resp.headers().get(reqwest::header::LOCATION) {
                if redirects >= MAX_REDIRECTS {
                    return Err(FetchError::SsrfBlocked("too many redirects".into()));
                }
                let location = loc_header.to_str().map_err(|_| {
                    FetchError::SsrfBlocked("invalid redirect Location header".into())
                })?;
                current_url = resolve_redirect_hop(&current_url, location)?;
                redirects += 1;
                continue;
            }
        }
        break (status, resp);
    };

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();

    // Check Content-Length before downloading.
    if let Some(len) = response.content_length() {
        if len > max_bytes {
            warn!(url, len, "response too large");
            return Err(FetchError::TooLarge);
        }
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        if e.is_timeout() {
            FetchError::Timeout
        } else {
            FetchError::IoError(e.to_string())
        }
    })? {
        if bytes.len().saturating_add(chunk.len()) as u64 > max_bytes {
            return Err(FetchError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }

    if !(200..300).contains(&status) {
        return Err(FetchError::HttpError(
            status,
            String::from_utf8_lossy(&bytes).into_owned(),
        ));
    }

    Ok((status, content_type, bytes))
}

/// Public-page read that returns the raw body bytes (for callers that
/// decode the charset themselves): the workflow rules — no userinfo, no
/// redirects, no cache, internal addresses refused, DNS pinned, 5 MB.
pub async fn web_fetch_public_bytes(url: &str) -> Result<(String, Vec<u8>), FetchError> {
    let validated = validate_workflow_public_url(url)?;
    let (_, content_type, bytes) = fetch_live(
        url,
        validated,
        true,
        true,
        MAX_RESPONSE_SIZE,
        CLIENT_TIMEOUT_SECONDS,
        "DuDuClaw/1.0",
    )
    .await?;
    Ok((content_type, bytes))
}

/// Fetch a remote UTF-8 text resource (skill vetting / MCP import) with
/// per-hop SSRF validation, DNS re-pinning, and bounded response size.
pub(crate) async fn fetch_remote_text(
    url: &str,
    max_bytes: usize,
    timeout_secs: u64,
    user_agent: &str,
) -> Result<String, String> {
    let validated = validate_url(url).map_err(|e| e.to_string())?;
    let (_, _, bytes) = fetch_live(
        url,
        validated,
        false,
        duduclaw_mcp_boundary::io_authority::is_scoped(),
        max_bytes as u64,
        timeout_secs,
        user_agent,
    )
    .await
    .map_err(|e| match e {
        FetchError::TooLarge => format!("response too large (max {max_bytes} bytes)"),
        other => other.to_string(),
    })?;
    String::from_utf8(bytes).map_err(|_| "response is not valid UTF-8 text".to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workflow_public_url_refuses_userinfo_without_echoing_credentials() {
        for url in [
            "https://fixture-user:fixture-password@example.com/page",
            "https://fixture-user@example.com/page",
            "https://:fixture-password@example.com/page",
            "https://fixture-user:@example.com/page",
            "https://%66ixture-user:%66ixture-password@example.com/page",
            "https://:%66ixture-password@example.com/page",
        ] {
            let error = validate_workflow_public_url(url).unwrap_err().to_string();
            assert!(
                !error.contains("fixture-user")
                    && !error.contains("fixture-password")
                    && !error.contains(url)
            );
        }
        assert!(validate_workflow_public_url("https://example.com/page").is_ok());
        assert!(validate_workflow_public_url("http://127.0.0.1/page").is_err());
        // Ordinary behavior remains the existing URL policy.
        assert!(validate_url("https://fixture-user:fixture-password@example.com/page").is_ok());
    }

    // -- DNS re-pin (shared with the resident-sensing tick sources) --

    fn addr(s: &str) -> std::net::SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn vetting_keeps_every_address_when_all_are_public() {
        let addrs = vec![addr("93.184.216.34:443"), addr("[2606:2800:220:1::1]:443")];
        let kept = vet_resolved_addrs("example.com", addrs.clone()).unwrap();
        assert_eq!(
            kept, addrs,
            "a dual-stack answer keeps both records, so the fallback survives"
        );
    }

    #[test]
    fn vetting_refuses_the_whole_set_if_any_address_is_internal() {
        // All-or-nothing: connecting to the public half of a half-rebound
        // answer would leave the attempt silently half-successful.
        for internal in [
            "127.0.0.1:443",
            "169.254.169.254:80",
            "10.1.2.3:443",
            "192.168.1.10:443",
            "172.16.0.9:443",
            "[::1]:443",
            "[fd00::1]:443",
            "0.0.0.0:443",
        ] {
            let addrs = vec![addr("93.184.216.34:443"), addr(internal)];
            let err = vet_resolved_addrs("rebind.example", addrs)
                .expect_err("{internal} must refuse the whole set");
            assert!(
                matches!(err, FetchError::SsrfBlocked(_)),
                "{internal} → {err}"
            );
        }
    }

    #[test]
    fn vetting_refuses_an_empty_answer() {
        let err = vet_resolved_addrs("nxdomain.invalid", Vec::new()).unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resolving_a_loopback_name_is_refused() {
        // `localhost` resolves from the hosts file, so this needs no network.
        let err = resolve_public_addrs("localhost", 8080)
            .await
            .expect_err("loopback must never survive the re-pin screen");
        assert!(matches!(err, FetchError::SsrfBlocked(_)), "{err}");
    }

    // -- SSRF validation tests --

    #[test]
    fn blocks_file_scheme() {
        let err = validate_url("file:///etc/passwd").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_javascript_scheme() {
        let err = validate_url("javascript:alert(1)").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_data_scheme() {
        let err = validate_url("data:text/html,<h1>hi</h1>").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_localhost() {
        let err = validate_url("http://localhost/secret").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_zero_address() {
        let err = validate_url("http://0.0.0.0/").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_loopback_ipv4() {
        let err = validate_url("http://127.0.0.1/admin").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_private_10() {
        let err = validate_url("http://10.0.0.1/").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_private_172() {
        let err = validate_url("http://172.16.0.1/").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_private_192() {
        let err = validate_url("http://192.168.1.1/").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_link_local() {
        let err = validate_url("http://169.254.169.254/metadata").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    #[test]
    fn blocks_ipv6_loopback() {
        let err = validate_url("http://[::1]/").unwrap_err();
        assert!(matches!(err, FetchError::SsrfBlocked(_)));
    }

    /// S1 regression: IPv6 spellings that embed an internal IPv4 (mapped,
    /// NAT64, 6to4) and the IPv4 ranges the old check missed are refused by
    /// the real URL gate.
    #[test]
    fn blocks_embedded_ipv4_and_previously_missed_ranges() {
        for url in [
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:127.0.0.1]:8080/",
            "http://[::ffff:a9fe:a9fe]/latest/meta-data/",
            "http://[::127.0.0.1]/",
            "http://[64:ff9b::a9fe:a9fe]/",
            "http://[2002:7f00:1::]/",
            "http://[2001::1]/",
            "http://[fe80::1]/",
            "http://[ff02::1]/",
            "http://[::]/",
            "http://0.1.2.3/",
            "http://100.64.0.1/",
            "http://100.100.100.100/",
            "http://192.0.0.1/",
            "http://192.0.2.1/",
            "http://198.18.0.1/",
            "http://198.51.100.1/",
            "http://203.0.113.1/",
            "http://224.0.0.1/",
            "http://240.0.0.1/",
            "http://255.255.255.255/",
        ] {
            let err = validate_url(url).expect_err(url);
            assert!(matches!(err, FetchError::SsrfBlocked(_)), "{url} → {err}");
        }
    }

    /// S1 regression: a resolved answer of `::ffff:169.254.169.254` (an
    /// AAAA record pointing at the metadata service) is refused by the
    /// vetting step and by the re-pin entry point that dials it.
    #[tokio::test]
    async fn resolved_ipv4_mapped_metadata_is_refused() {
        let err = vet_resolved_addrs("evil.example", vec![addr("[::ffff:169.254.169.254]:80")])
            .expect_err("mapped metadata must be refused");
        assert!(matches!(err, FetchError::SsrfBlocked(_)), "{err}");
        let err = vet_resolved_addrs("evil.example", vec![addr("[::ffff:127.0.0.1]:443")])
            .expect_err("mapped loopback must be refused");
        assert!(matches!(err, FetchError::SsrfBlocked(_)), "{err}");
        // A bracketed literal goes through `to_socket_addrs` without DNS.
        let err = resolve_public_addrs("[::ffff:169.254.169.254]", 80)
            .await
            .expect_err("re-pin must refuse a mapped metadata address");
        assert!(matches!(err, FetchError::SsrfBlocked(_)), "{err}");
    }

    #[test]
    fn allows_public_https() {
        assert!(validate_url("https://example.com/page").is_ok());
    }

    #[test]
    fn allows_public_http() {
        assert!(validate_url("http://example.com").is_ok());
    }

    // -- Cache tests --

    #[test]
    fn cache_miss_then_hit() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.com/test";

        // Initially no cache.
        assert!(load_cache(url, DEFAULT_TTL_SECONDS, dir.path()).is_none());

        // Save a result.
        let result = FetchResult {
            url: url.to_string(),
            status_code: 200,
            content_type: "text/html".to_string(),
            body: "<h1>Hello</h1>".to_string(),
            cached: false,
            fetched_at: Utc::now(),
        };
        save_cache(&result, dir.path()).unwrap();

        // Now it should hit.
        let hit = load_cache(url, DEFAULT_TTL_SECONDS, dir.path()).unwrap();
        assert!(hit.cached);
        assert_eq!(hit.body, "<h1>Hello</h1>");
        assert_eq!(hit.status_code, 200);
    }

    #[test]
    fn cache_expired() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.com/expire";

        let result = FetchResult {
            url: url.to_string(),
            status_code: 200,
            content_type: "text/plain".to_string(),
            body: "old".to_string(),
            cached: false,
            fetched_at: Utc::now() - chrono::Duration::hours(25),
        };
        save_cache(&result, dir.path()).unwrap();

        // With 24h TTL the entry is stale.
        assert!(load_cache(url, DEFAULT_TTL_SECONDS, dir.path()).is_none());
    }

    // -- Rate limiter tests --

    #[test]
    fn rate_limiter_allows_within_limit() {
        let limiter = RateLimiter::with_limit(3);
        assert!(limiter.check("agent-1"));
        assert!(limiter.check("agent-1"));
        assert!(limiter.check("agent-1"));
        // Fourth should be denied.
        assert!(!limiter.check("agent-1"));
    }

    #[test]
    fn rate_limiter_isolates_agents() {
        let limiter = RateLimiter::with_limit(1);
        assert!(limiter.check("agent-a"));
        assert!(!limiter.check("agent-a"));
        // Different agent is unaffected.
        assert!(limiter.check("agent-b"));
    }

    #[test]
    fn rate_limiter_default_is_ten() {
        let limiter = RateLimiter::new();
        for _ in 0..10 {
            assert!(limiter.check("agent-x"));
        }
        assert!(!limiter.check("agent-x"));
    }
}

#[cfg(test)]
mod i1c_protected_tests {
    use super::*;

    fn result(url: &str) -> FetchResult {
        FetchResult { url: url.into(), status_code: 200, content_type: "text/html".into(),
            body: "<p>safe cached bytes</p>".into(), cached: false, fetched_at: Utc::now() }
    }
    #[tokio::test]
    async fn i1c_protected_cache_is_separate_and_userinfo_is_refused_before_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.com/page";
        save_cache(&result(url), dir.path()).unwrap();
        let protected = dir.path().join("protected-no-redirect-v1");
        assert!(load_protected_cache(url, 60, &protected).is_none());
        save_cache(&result(url), &protected).unwrap();
        let fetched = web_fetch_protected_cached(url, 60, dir.path()).await.unwrap();
        assert!(fetched.cached);
        assert_eq!(fetched.body, "<p>safe cached bytes</p>");
        let credential_url = "https://user:password@example.com/page";
        save_cache(&result(credential_url), &protected).unwrap();
        assert!(matches!(web_fetch_protected_cached(credential_url, 60, dir.path()).await,
            Err(FetchError::SsrfBlocked(_))));
    }
    // Worker snapshots bind a (dev, inode) identity (`duduclaw_mcp_boundary::
    // resources::file_identity`), which is Unix-only and refuses elsewhere.
    #[cfg(unix)]
    #[tokio::test]
    async fn i1c_product_factory_passes_cached_html_fd_to_worker_and_preserves_result() {
        use std::io::Read;
        use duduclaw_isolation::{bounded::{List, Text}, capability::{CapabilityId, CapabilityRecord,
            EmployeeBinding, Lane, Principal, ResourceGrant}, ids::{EmployeeId, RunId, Sha256Digest},
            worker::{ParseResponse, ParseResult, ParsedItem}};
        use duduclaw_mcp_boundary::{RequestContext, VerificationError,
            tool_policy::{ResourceResolver, ToolPolicy}, worker_execution::{WorkerToolBridge, WorkerReply}};
        struct Resolver(Vec<ResourceGrant>);
        impl ResourceResolver for Resolver {
            fn resolve(&self, _: &RequestContext, _: &ToolPolicy, _: &serde_json::Value)
                -> Result<Vec<ResourceGrant>, VerificationError> { Ok(self.0.clone()) }
        }
        let home = tempfile::tempdir().unwrap();
        let url = "https://example.com/page";
        let cache = home.path().join("web_cache/protected-no-redirect-v1");
        save_cache(&result(url), &cache).unwrap();
        let resources = vec![ResourceGrant::Employee { id: EmployeeId([2; 16]) },
            ResourceGrant::UrlOrigin { origin: Text::new("https://example.com".into()).unwrap() }];
        struct Live;
        impl duduclaw_isolation::capability::LiveRequestVerifier for Live {
            fn verify_live(&self, _: &CapabilityRecord, _: u64) -> Result<(), VerificationError> { Ok(()) }
        }
        let context = RequestContext::with_live_verifier(CapabilityRecord {
            id: CapabilityId(Sha256Digest([1; 32])), employee: EmployeeId([2; 16]), run: RunId([3; 16]),
            task: None, principal: Principal::Human { user_id: Text::new("owner".into()).unwrap(), generation: 1 },
            employee_binding: EmployeeBinding::Personal(Text::new("owner".into()).unwrap()), lane: Lane::Standard,
            tools: List::new(vec![Text::new("web_extract".into()).unwrap()]).unwrap(),
            resources: List::new(resources.clone()).unwrap(), policy_revision: 1, gateway_epoch: [4; 16],
            issued_at: 1, not_before: 1, expires_at: u64::MAX, nonce: [5; 32], jti: [6; 16],
        }, Arc::new(Live));
        let bridge = WorkerToolBridge::new(Arc::new(crate::isolation_worker_plans::GatewayWorkerPlans::new(
            home.path().into()).unwrap()), Arc::new(Resolver(resources)), Arc::new(|plan| {
            let (request, mut file) = plan.into_parts()?;
            let mut input = String::new();
            file.read_to_string(&mut input).unwrap();
            assert_eq!(input, "<p>safe cached bytes</p>");
            // Fixture transport only: this test proves production plan/result
            // wiring, not parser execution, systemd confinement or retirement.
            Ok(WorkerReply { response: ParseResponse { version: request.version,
                request_id: request.request_id, result: ParseResult::Complete { items: List::new(vec![
                    ParsedItem::Html { input_slot: 0, query: Text::new("result".into()).unwrap(),
                        value: Text::new("\"safe cached bytes\"".into()).unwrap() },
                ]).unwrap() } }, outputs: vec![] })
        }));
        let response = bridge.execute(&context, "web_extract", &serde_json::json!({"url":url,"selector":"p"})).await;
        assert_ne!(response["isError"], true, "{response}");
        let report: serde_json::Value = serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(report["cached"], true);
        assert_eq!(report["results"], serde_json::json!(["safe cached bytes"]));
    }

    #[test]
    fn i1c_protected_cache_rejects_url_aliases_bad_status_and_oversize() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://example.com/page";
        save_cache(&result(url), dir.path()).unwrap();
        assert!(load_protected_cache("https://example.com/page/", 60, dir.path()).is_none());
        let mut bad = result(url);
        bad.status_code = 302;
        save_cache(&bad, dir.path()).unwrap();
        assert!(load_protected_cache(url, 60, dir.path()).is_none());
        bad.status_code = 200;
        bad.body = "x".repeat(MAX_RESPONSE_SIZE as usize + 1);
        save_cache(&bad, dir.path()).unwrap();
        assert!(load_protected_cache(url, 60, dir.path()).is_none());
        bad.body = "ok".into();
        bad.fetched_at = Utc::now() + chrono::Duration::hours(1);
        save_cache(&bad, dir.path()).unwrap();
        assert!(load_protected_cache(url, 60, dir.path()).is_none());
    }
}

/// H7 (D-H2): the host fetch behind a `PublicOrigins` grant. The grant only
/// selects the origin; these properties keep it from reaching anything else.
#[cfg(test)]
mod h7_protected_fetch_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn addr(value: &str) -> std::net::SocketAddr { value.parse().unwrap() }

    #[tokio::test]
    async fn web_fetch_refuses_private_address_after_dns() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("h7-dns-private.example.net", vec![addr("10.0.0.5:443")]),
            ("h7-dns-metadata.example.net", vec![addr("169.254.169.254:443")]),
            ("h7-dns-loopback.example.net", vec![addr("127.0.0.1:443")]),
            ("h7-dns-mapped.example.net", vec![addr("[::ffff:127.0.0.1]:443")]),
            ("h7-dns-linklocal.example.net", vec![addr("[fe80::1]:443")]),
            ("h7-dns-cgnat.example.net", vec![addr("100.64.0.1:443")]),
            // A half-rebound answer refuses the whole set.
            ("h7-dns-mixed.example.net", vec![addr("93.184.216.34:443"), addr("192.168.1.10:443")]),
        ];
        for (host, answer) in cases {
            test_dns::answer(host, answer);
            let url = format!("https://{host}/page");
            assert!(validate_workflow_public_url(&url).is_ok(), "the name alone passes the pattern gate");
            let err = web_fetch_protected_cached(&url, 60, dir.path()).await.expect_err(host);
            assert!(matches!(err, FetchError::SsrfBlocked(_)), "{host} → {err}");
        }
        // Nothing reached the cache.
        let protected = dir.path().join("protected-no-redirect-v1");
        assert!(!protected.exists() || std::fs::read_dir(&protected).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn web_fetch_refuses_redirect() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        let host = "h7-redirect.example.net";
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        // Same pinned origin: if the client followed the Location, the second
        // request would land here too and return 200.
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return; };
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await { Ok(0) | Err(_) => break, Ok(n) => request.extend_from_slice(&buffer[..n]) }
                }
                let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
                let response = if first {
                    format!("HTTP/1.1 302 Found\r\nLocation: http://{host}:{}/followed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", local.port())
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 8\r\nConnection: close\r\n\r\nfollowed".to_owned()
                };
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        test_dns::answer_unvetted(host, vec![local]);
        let dir = tempfile::tempdir().unwrap();
        let url = format!("http://{host}:{}/start", local.port());
        let err = web_fetch_protected_cached(&url, 60, dir.path()).await.expect_err("redirect must not be followed");
        assert!(matches!(err, FetchError::HttpError(302, _)), "{err}");
        assert_eq!(requests.load(Ordering::SeqCst), 1, "exactly one request; the Location was not fetched");
        assert!(load_protected_cache(&url, 60, &dir.path().join("protected-no-redirect-v1")).is_none());
        server.abort();
    }

    #[test]
    fn web_fetch_validate_url_blocks_trailing_dot_sub_localhost_and_cloud_imds() {
        for blocked in [
            "http://localhost./secret",
            "http://sub.localhost/secret",
            "http://sub.localhost./secret",
            "http://metadata.google.internal./",
            "http://metadata.azure.com./",
            "http://metadata.azure.internal/metadata/instance",
            "http://metadata.azure.internal./metadata/instance",
            "http://instance-data.ec2.internal/latest/meta-data/",
            "http://instance-data.ec2.internal./latest/meta-data/",
            "http://168.63.129.16/machine",
            "http://[::ffff:168.63.129.16]/machine",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://[fd00:ec2::1]/latest/meta-data/",
        ] {
            let err = validate_url(blocked).expect_err(blocked);
            assert!(matches!(err, FetchError::SsrfBlocked(_)), "{blocked} -> {err}");
        }
    }

    #[test]
    fn web_fetch_redirect_hop_resolves_relative_url_and_validates_destination() {
        let base = reqwest::Url::parse("https://example.com/a/b").unwrap();
        let next = resolve_redirect_hop(&base, "../final?ok=1").unwrap();
        assert_eq!(next.as_str(), "https://example.com/final?ok=1");

        for evil in [
            "http://localhost./secret",
            "http://sub.localhost/secret",
            "http://metadata.azure.internal/metadata",
            "http://instance-data.ec2.internal/latest",
            "http://168.63.129.16/machine",
            "file:///etc/passwd",
        ] {
            let err = resolve_redirect_hop(&base, evil).expect_err(evil);
            assert!(matches!(err, FetchError::SsrfBlocked(_)), "{evil} -> {err}");
        }
    }

    #[tokio::test]
    async fn web_fetch_cached_repins_and_blocks_ssrf_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        let origin_host = "high01-origin.example.net";
        test_dns::answer_unvetted(origin_host, vec![local]);
        test_dns::answer("high01-rebind-loopback.example.net", vec![addr("127.0.0.1:80")]);
        test_dns::answer("high01-rebind-private.example.net", vec![addr("10.0.0.5:80")]);
        test_dns::answer("high01-rebind-imds.example.net", vec![addr("169.254.169.254:80")]);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return; };
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&req);
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let location = match path {
                    "/to-localhost-dot" => "http://localhost./secret",
                    "/to-sub-localhost" => "http://evil.localhost/secret",
                    "/to-azure-imds" => "http://metadata.azure.internal/metadata",
                    "/to-aws-imds" => "http://instance-data.ec2.internal/latest",
                    "/to-wireserver" => "http://168.63.129.16/machine",
                    "/to-rebind-loopback" => "http://high01-rebind-loopback.example.net/admin",
                    "/to-rebind-private" => "http://high01-rebind-private.example.net/internal",
                    "/to-rebind-imds" => "http://high01-rebind-imds.example.net/latest",
                    _ => "",
                };
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        for path in [
            "/to-localhost-dot",
            "/to-sub-localhost",
            "/to-azure-imds",
            "/to-aws-imds",
            "/to-wireserver",
            "/to-rebind-loopback",
            "/to-rebind-private",
            "/to-rebind-imds",
        ] {
            let url = format!("http://{origin_host}:{}{path}", local.port());
            let err = web_fetch_cached(&url, 60, dir.path())
                .await
                .expect_err(path);
            assert!(matches!(err, FetchError::SsrfBlocked(_)), "{path} -> {err}");
        }
        server.abort();
    }

    #[tokio::test]
    async fn web_fetch_cached_follows_up_to_five_relative_redirects_and_stops_at_six() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        let host = "high01-hops.example.net";
        test_dns::answer_unvetted(host, vec![local]);
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return; };
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                seen.fetch_add(1, Ordering::SeqCst);
                let head = String::from_utf8_lossy(&req);
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let response = if let Some(n) = path.strip_prefix("/ok/").and_then(|s| s.parse::<usize>().ok()) {
                    if n < 5 {
                        format!(
                            "HTTP/1.1 303 See Other\r\nLocation: /ok/{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            n + 1
                        )
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\nreached".to_owned()
                    }
                } else if let Some(n) = path.strip_prefix("/loop/").and_then(|s| s.parse::<usize>().ok()) {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: /loop/{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        n + 1
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                };
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let ok_url = format!("http://{host}:{}/ok/0", local.port());
        let fetched = web_fetch_cached(&ok_url, 60, dir.path()).await.unwrap();
        assert_eq!(fetched.body, "reached");
        assert_eq!(requests.load(Ordering::SeqCst), 6);

        requests.store(0, Ordering::SeqCst);
        let loop_url = format!("http://{host}:{}/loop/0", local.port());
        let err = web_fetch_cached(&loop_url, 60, dir.path())
            .await
            .expect_err("6th redirect hop must be refused");
        assert!(matches!(err, FetchError::SsrfBlocked(_)), "{err}");
        assert_eq!(requests.load(Ordering::SeqCst), 6);
        server.abort();
    }
}
