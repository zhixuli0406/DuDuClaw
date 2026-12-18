//! Provider endpoints are browser credentials. Keep their URLs, crypto
//! material, response bodies and HTTP errors out of application logs.
use std::time::{Duration, SystemTime};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use openssl::{bn::BigNumContext, ec::{EcGroup, EcKey, EcPoint}, nid::Nid};
use reqwest::{Client, Request, StatusCode, Url, header};
use serde::Serialize;

use super::{Config, DeviceKeys, UNAVAILABLE, store::{self, Job, Outcome}};

const TIMEOUT: Duration = Duration::from_secs(8);

fn apple_host(host: &str) -> bool {
    // Apple documents *.push.apple.com for Web Push. Require one DNS label
    // beneath that exact namespace, independently of DNS and TLS checks.
    host.strip_suffix(".push.apple.com").is_some_and(|label| {
        !label.is_empty() && label.len() <= 63
            && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

fn endpoint(raw: &str) -> Option<Url> {
    if raw.len() > 2048 {
        return None;
    }
    let url = crate::web_fetch::validate_url(raw).ok()?;
    if raw != url.as_str() || url.scheme() != "https" || url.port().is_some()
        || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    let token = match url.host_str()? {
        "fcm.googleapis.com" => url.path().strip_prefix("/fcm/send/"),
        "updates.push.services.mozilla.com" => url.path().strip_prefix("/wpush/v2/"),
        host if apple_host(host) => url.path().strip_prefix('/'),
        _ => None,
    }?;
    if token.len() < 16 || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-:".contains(&b)) {
        return None;
    }
    Some(url)
}

pub(super) fn subscription(raw_endpoint: String, public: &str, secret: &str) -> Option<DeviceKeys> {
    endpoint(&raw_endpoint)?;
    if public.len() != 87 || secret.len() != 22 {
        return None;
    }
    let p256dh = URL_SAFE_NO_PAD.decode(public).ok()?;
    let auth = URL_SAFE_NO_PAD.decode(secret).ok()?;
    if p256dh.len() != 65 || p256dh[0] != 4 || auth.len() != 16 {
        return None;
    }
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).ok()?;
    let mut context = BigNumContext::new().ok()?;
    let point = EcPoint::from_bytes(&group, &p256dh, &mut context).ok()?;
    EcKey::from_public_key(&group, &point).ok()?.check_key().ok()?;
    Some(DeviceKeys { endpoint: raw_endpoint, p256dh, auth })
}

pub(super) enum Preparation {
    Retry,
    Refused,
}

pub(super) struct Prepared {
    client: Client,
    request: Request,
    expires: i64,
    apple: bool,
}

#[derive(Serialize)]
struct Claims {
    aud: String,
    sub: String,
    exp: i64,
}

pub(super) fn authorization(
    conn: &mut rusqlite::Connection, config: &Config, job: &Job, now: i64,
) -> Result<header::HeaderValue, &'static str> {
    let url = endpoint(&job.keys.endpoint).ok_or(UNAVAILABLE)?;
    let aud = url.origin().ascii_serialization();
    let sub = config.base.origin().ascii_serialization();
    let jwt = store::vapid(conn, &aud, config, &sub, now, |exp| {
        let claims = Claims { aud: aud.clone(), sub: sub.clone(), exp };
        jsonwebtoken::encode(&jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256), &claims, &config.signing_key)
            .map_err(|_| UNAVAILABLE)
    })?;
    let mut authorization = header::HeaderValue::from_str(&format!("vapid t={jwt}, k={}", config.public_key))
        .map_err(|_| UNAVAILABLE)?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

pub(super) async fn prepare(job: &Job, authorization: header::HeaderValue) -> Result<Prepared, Preparation> {
    use Preparation::{Refused, Retry};
    let url = endpoint(&job.keys.endpoint).ok_or(Refused)?;
    let host = url.host_str().ok_or(Refused)?.to_owned();
    let apple = apple_host(&host);
    let addresses = tokio::time::timeout(TIMEOUT, crate::web_fetch::resolve_public_addrs(&host, 443))
        .await.map_err(|_| Retry)?.map_err(|_| Retry)?;
    // Pin the shared SSRF gate's entire public DNS result to this TLS client.
    // Proxies, redirects and transparent HTTP retries cannot choose another route.
    // Keep the token-bearing request path out of HTTP/2 frame debug logs.
    let client = Client::builder()
        .https_only(true)
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .resolve_to_addrs(&host, &addresses)
        .timeout(TIMEOUT)
        .build().map_err(|_| Retry)?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "type": "member_notification",
        "id": job.id,
        "device": job.device,
        "expires": job.expires,
    })).map_err(|_| Refused)?;
    let body = ece::encrypt(&job.keys.p256dh, &job.keys.auth, &payload).map_err(|_| Refused)?;
    let notification = uuid::Uuid::parse_str(&job.id).map_err(|_| Refused)?;
    let request = client.post(url)
        .header(header::AUTHORIZATION, authorization)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_ENCODING, "aes128gcm")
        .header("Topic", URL_SAFE_NO_PAD.encode(notification.as_bytes()))
        .header("Urgency", if apple { "high" } else { "normal" })
        .body(body)
        .build().map_err(|_| Refused)?;
    Ok(Prepared { client, request, expires: job.expires, apple })
}

fn retry_after(headers: &header::HeaderMap, now: SystemTime) -> i64 {
    let Some(raw) = headers.get(header::RETRY_AFTER).and_then(|value| value.to_str().ok()) else { return 0; };
    raw.parse::<u64>().ok().or_else(|| {
        httpdate::parse_http_date(raw).ok()?.duration_since(now).ok().map(|delay| delay.as_secs())
    }).unwrap_or(0).min(86400) as i64
}

fn result(status: StatusCode, headers: &header::HeaderMap, now: SystemTime, apple: bool) -> Outcome {
    match status {
        StatusCode::CREATED | StatusCode::ACCEPTED | StatusCode::OK => Outcome::Accepted,
        StatusCode::PAYLOAD_TOO_LARGE => Outcome::ConfirmedRejection,
        StatusCode::GONE => Outcome::Gone,
        StatusCode::NOT_FOUND if !apple => Outcome::Gone,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => Outcome::Retry(retry_after(headers, now)),
        status if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => Outcome::Unknown,
        _ => Outcome::Rejected,
    }
}

impl Prepared {
    pub(super) async fn send(mut self) -> Outcome {
        let ttl = self.expires - chrono::Utc::now().timestamp();
        if ttl <= 0 {
            return Outcome::Expired;
        }
        let Ok(ttl) = header::HeaderValue::from_str(&ttl.to_string()) else { return Outcome::Rejected; };
        self.request.headers_mut().insert("TTL", ttl);
        match self.client.execute(self.request).await {
            Ok(response) => result(response.status(), response.headers(), SystemTime::now(), self.apple),
            Err(error) if error.is_connect() => Outcome::Retry(0),
            Err(_) => Outcome::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_push_uses_only_canonical_provider_endpoints() {
        for url in [
            "https://web.push.apple.com/synthetic_token_1234",
            "https://other-label.push.apple.com/synthetic_token_1234",
            "https://fcm.googleapis.com/fcm/send/synthetic:token-1234",
            "https://updates.push.services.mozilla.com/wpush/v2/synthetic-token_1234",
        ] {
            assert!(endpoint(url).is_some(), "{url}");
        }
        for url in [
            "http://web.push.apple.com/synthetic_token_1234",
            "https://web.push.apple.com.example/synthetic_token_1234",
            "https://web.push.apple.com./synthetic_token_1234",
            "https://WEB.push.apple.com/synthetic_token_1234",
            "https://push.apple.com/synthetic_token_1234",
            "https://web.push.apple.com:443/synthetic_token_1234",
            "https://nested.web.push.apple.com/synthetic_token_1234",
            "https://bad_label.push.apple.com/synthetic_token_1234",
            "https://fcm.googleapis.com./fcm/send/synthetic-token_1234",
            "https://fcm.googleapis.com/fcm/send/synthetic%2ftoken_1234",
            "https://updates.push.services.mozilla.com/wpush/v1/synthetic-token_1234",
            "https://updates.push.services.mozilla.com/wpush/v2/synthetic-token_1234#fragment",
            "https://fcm.googleapis.com/other/synthetic_token_1234",
            "https://web.push.apple.com@127.0.0.1/synthetic_token_1234",
            "https://web.push.apple.com:444/synthetic_token_1234",
            "https://web.push.apple.com/synthetic_token_1234?next=http://localhost/",
            "https://web.push.apple.com/subdirectory/synthetic_token_1234",
        ] {
            assert!(endpoint(url).is_none(), "{url}");
        }
    }

    #[test]
    fn web_push_provider_receipts_classify_no_redirect_and_unknown() {
        let now = SystemTime::UNIX_EPOCH;
        let mut headers = header::HeaderMap::new();
        headers.insert(header::RETRY_AFTER, header::HeaderValue::from_static("90"));
        assert_eq!(result(StatusCode::CREATED, &headers, now, true), Outcome::Accepted);
        assert_eq!(result(StatusCode::GONE, &headers, now, true), Outcome::Gone);
        assert_eq!(result(StatusCode::PAYLOAD_TOO_LARGE, &headers, now, true), Outcome::ConfirmedRejection);
        assert_eq!(result(StatusCode::UNAUTHORIZED, &headers, now, true), Outcome::Rejected);
        assert_eq!(result(StatusCode::REQUEST_TIMEOUT, &headers, now, true), Outcome::Unknown);
        assert_eq!(result(StatusCode::NOT_FOUND, &headers, now, true), Outcome::Rejected);
        assert_eq!(result(StatusCode::NOT_FOUND, &headers, now, false), Outcome::Gone);
        assert_eq!(result(StatusCode::TOO_MANY_REQUESTS, &headers, now, false), Outcome::Retry(90));
        assert_eq!(result(StatusCode::SERVICE_UNAVAILABLE, &headers, now, true), Outcome::Retry(90));
        assert_eq!(result(StatusCode::BAD_GATEWAY, &headers, now, true), Outcome::Unknown);
        assert_eq!(result(StatusCode::TEMPORARY_REDIRECT, &headers, now, true), Outcome::Rejected);
        headers.insert(header::RETRY_AFTER, header::HeaderValue::from_static("999999"));
        assert_eq!(result(StatusCode::SERVICE_UNAVAILABLE, &headers, now, true), Outcome::Retry(86400));
        headers.insert(header::RETRY_AFTER, header::HeaderValue::from_static("Thu, 01 Jan 1970 00:02:00 GMT"));
        assert_eq!(result(StatusCode::SERVICE_UNAVAILABLE, &headers, now, true), Outcome::Retry(120));
    }

    #[tokio::test]
    async fn web_push_prepares_only_public_dns_and_keeps_original_tls_name() {
        use crate::web_fetch::test_dns;
        let blocked = "synthetic-mixed.push.apple.com";
        let allowed = "synthetic-public.push.apple.com";
        test_dns::answer(blocked, vec!["1.1.1.1:443".parse().unwrap(), "127.0.0.1:443".parse().unwrap()]);
        test_dns::answer(allowed, vec!["1.1.1.1:443".parse().unwrap()]);
        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
        let p256dh = EcKey::generate(&group).unwrap().public_key().to_bytes(
            &group, openssl::ec::PointConversionForm::UNCOMPRESSED, &mut BigNumContext::new().unwrap(),
        ).unwrap();
        let mut job = Job {
            id: uuid::Uuid::new_v4().to_string(), device: uuid::Uuid::new_v4().to_string(),
            member: "member".into(), session: "session".into(), epoch: 1, department: None,
            expires: chrono::Utc::now().timestamp() + 900, attempts: 0,
            keys: DeviceKeys {
                endpoint: format!("https://{blocked}/synthetic-device-token"),
                p256dh, auth: vec![1; 16],
            },
        };
        let authorization = || {
            let mut value = header::HeaderValue::from_static("vapid t=synthetic,k=synthetic");
            value.set_sensitive(true);
            value
        };
        assert!(matches!(prepare(&job, authorization()).await, Err(Preparation::Retry)));
        job.keys.endpoint = format!("https://{allowed}/synthetic-device-token");
        let Ok(first) = prepare(&job, authorization()).await else { panic!("provider request not prepared"); };
        let Ok(second) = prepare(&job, authorization()).await else { panic!("provider retry not prepared"); };
        assert_eq!(first.request.url().host_str(), Some(allowed));
        assert_eq!(first.request.url().port_or_known_default(), Some(443));
        assert_eq!(first.request.headers()["Urgency"], "high");
        assert!(first.request.headers()[header::AUTHORIZATION].is_sensitive());
        assert_eq!(first.request.headers()["Topic"], second.request.headers()["Topic"]);
        // Neither prepared request is executed.
    }
}
