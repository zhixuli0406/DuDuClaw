use axum::{
    Router,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    extract::Path,
    routing::get,
};
use std::io::Read;
use axum::http::HeaderMap;
use flate2::read::GzDecoder;
use axum::Extension;

#[derive(Clone, Copy)]
enum Encoding { Identity, Gzip }
type AssetTable = &'static [(&'static str, Encoding, &'static [u8])];
include!(concat!(env!("OUT_DIR"), "/dashboard_assets.rs"));

#[cfg(test)]
mod embed_build;

fn asset(table: AssetTable, path: &str) -> Option<(Encoding, &'static [u8])> {
    table.binary_search_by_key(&path, |entry| entry.0).ok()
        .map(|index| (table[index].1, table[index].2))
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut explicit = None;
    let mut wildcard = false;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else { continue };
        for item in value.split(',') {
            let mut parts = item.split(';');
            let name = parts.next().unwrap_or("").trim();
            let mut quality = 1.0_f32;
            for parameter in parts {
                if let Some((key, value)) = parameter.split_once('=') {
                    if key.trim().eq_ignore_ascii_case("q") {
                        quality = value.trim().parse::<f32>()
                            .ok().filter(|q| q.is_finite() && (0.0..=1.0).contains(q)).unwrap_or(0.0);
                    }
                } else if parameter.trim().eq_ignore_ascii_case("q") {
                    quality = 0.0;
                }
            }
            if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                // An explicit refusal wins over wildcard and duplicate aliases.
                explicit = Some(explicit.unwrap_or(true) && quality > 0.0);
            } else if name == "*" && quality > 0.0 {
                wildcard = true;
            }
        }
    }
    explicit.unwrap_or(wildcard)
}

/// Returns the Axum router for serving the dashboard SPA.
pub fn dashboard_router() -> Router { dashboard_router_at(String::new()) }

/// Prefix comes only from the gateway's validated administrator public URL.
pub fn dashboard_router_at(base_path: String) -> Router {
    router_with_assets(base_path, DASHBOARD_ASSETS)
}

fn router_with_assets(base_path: String, assets: AssetTable) -> Router {
    Router::new()
        .route("/assets/{*path}", get(static_handler))
        .route("/web-push-sw.js", get(push_worker))
        .route("/web-push.webmanifest", get(push_manifest))
        .fallback(get(index_handler))
        .layer(Extension(base_path))
        .layer(Extension(assets))
}

/// Common security headers for all dashboard responses (MW-H7).
fn security_headers(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header("X-Content-Type-Options", "nosniff")
        .header("X-Frame-Options", "DENY")
        .header("X-XSS-Protection", "1; mode=block")
        .header("Referrer-Policy", "no-referrer")
        .header(
            "Content-Security-Policy",
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; img-src 'self' data:;",
        )
}

async fn index_handler(Extension(base): Extension<String>, Extension(assets): Extension<AssetTable>) -> impl IntoResponse {
    match asset(assets, "index.html") {
        Some((_, content)) => {
            let html = std::str::from_utf8(content)
                .unwrap_or("")
                .to_string();
            let escaped=base.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;");
            let html=html.replace("/assets/", &format!("{escaped}/assets/"))
                .replace("href=\"/web-push.webmanifest\"", &format!("href=\"{escaped}/web-push.webmanifest\""))
                .replace("<head>", &format!("<head><meta name=\"duduclaw-base\" content=\"{escaped}\">"));
            security_headers(Response::builder())
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::from(html))
                .unwrap()
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(axum::body::Body::from("Dashboard not built"))
            .unwrap(),
    }
}

async fn static_handler(
    Path(path): Path<String>,
    Extension(assets): Extension<AssetTable>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let path = format!("assets/{}", path);
    asset_response(assets, &path, &headers, "public, max-age=31536000, immutable", None)
}

async fn push_worker(Extension(assets): Extension<AssetTable>, headers: HeaderMap) -> Response {
    asset_response(assets, "web-push-sw.js", &headers, "no-cache", Some("text/javascript"))
}

async fn push_manifest(Extension(assets): Extension<AssetTable>, headers: HeaderMap) -> Response {
    asset_response(assets, "web-push.webmanifest", &headers, "no-cache", Some("application/manifest+json"))
}

fn asset_response(
    assets: AssetTable, path: &str, headers: &HeaderMap, cache: &str, content_type: Option<&str>,
) -> Response {
    match asset(assets, path) {
        Some((encoding, content)) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            let mut builder = security_headers(Response::builder())
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type.unwrap_or(mime.as_ref()))
                .header(header::CACHE_CONTROL, cache)
                .header(header::VARY, "Accept-Encoding");
            let body = match encoding {
                Encoding::Gzip if accepts_gzip(headers) => {
                    builder = builder.header(header::CONTENT_ENCODING, "gzip");
                    content.to_vec()
                }
                Encoding::Gzip => {
                    let mut decoded = Vec::new();
                    if GzDecoder::new(content).read_to_end(&mut decoded).is_err() {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    decoded
                }
                Encoding::Identity => content.to_vec(),
            };
            builder.body(axum::body::Body::from(body)).unwrap()
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(axum::body::Body::from("Not found"))
            .unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::{Body, to_bytes}, http::{Method, Request}};
    use tower::ServiceExt;
    use std::sync::OnceLock;

    const SCRIPT: &str = "console.log('dashboard');\n";
    const HTML: &[u8] = b"<head><link rel=\"manifest\" href=\"/web-push.webmanifest\"></head><script src=\"/assets/app.js\"></script>";

    fn fixture() -> AssetTable {
        static TABLE: OnceLock<AssetTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            let (_, gzip) = embed_build::encode_asset("app.js", SCRIPT.repeat(100).as_bytes()).unwrap();
            Box::leak(Box::new([
                ("assets/app.js", Encoding::Gzip, &*Box::leak(gzip.into_boxed_slice())),
                ("assets/font.woff2", Encoding::Identity, &b"font bytes"[..]),
                ("index.html", Encoding::Identity, HTML),
                ("web-push-sw.js", Encoding::Identity, &b"// service worker"[..]),
                ("web-push.webmanifest", Encoding::Identity, &b"{}"[..]),
            ]))
        })
    }

    async fn request(path: &str, encoding: Option<&str>, method: Method) -> Response {
        let mut request = Request::builder().uri(path).method(method);
        if let Some(encoding) = encoding {
            request = request.header(header::ACCEPT_ENCODING, encoding);
        }
        router_with_assets("/team&\"".into(), fixture()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap()
    }

    async fn bytes(response: Response) -> Vec<u8> {
        to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()
    }

    #[tokio::test]
    async fn accepts_gzip_response() {
        for encoding in ["gzip", " X-GZip ; Q=0.5, br", "br, GZIP;q=1"] {
            let response = request("/assets/app.js", Some(encoding), Method::GET).await;
            assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
            assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/javascript");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "public, max-age=31536000, immutable");
            assert_eq!(response.headers()["X-Content-Type-Options"], "nosniff");
            assert_eq!(response.headers()["X-Frame-Options"], "DENY");
            assert_eq!(response.headers()["X-XSS-Protection"], "1; mode=block");
            assert_eq!(response.headers()["Referrer-Policy"], "no-referrer");
            assert!(response.headers().contains_key("Content-Security-Policy"));
            assert!(!response.headers().contains_key(header::ETAG));
            let length = response.headers()[header::CONTENT_LENGTH].to_str().unwrap().parse::<usize>().unwrap();
            let compressed = bytes(response).await;
            assert_eq!(length, compressed.len());
            let mut decoded = String::new();
            GzDecoder::new(&compressed[..]).read_to_string(&mut decoded).unwrap();
            assert_eq!(decoded, SCRIPT.repeat(100));
        }
    }

    #[tokio::test]
    async fn absent_accept_encoding_returns_original_length() {
        let response = request("/assets/app.js", None, Method::GET).await;
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(response.headers()[header::CONTENT_LENGTH], SCRIPT.repeat(100).len().to_string());
        assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(bytes(response).await, SCRIPT.repeat(100).as_bytes());
    }

    #[tokio::test]
    async fn refuses_gzip() {
        for encoding in ["gzip;q=0", "br", "gzip;q=0, *;q=1", "x-gzip;q=0, *", "gzip;q=0, x-gzip", "gzip;q=invalid", "gzip;q=2", "*;q=0"] {
            let response = request("/assets/app.js", Some(encoding), Method::GET).await;
            assert!(!response.headers().contains_key(header::CONTENT_ENCODING), "{encoding}");
            assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
            assert_eq!(bytes(response).await, SCRIPT.repeat(100).as_bytes());
        }
    }

    #[tokio::test]
    async fn wildcard_accepts_gzip() {
        let response = request("/assets/app.js", Some("br, *;q=0.2"), Method::GET).await;
        assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    }

    #[tokio::test]
    async fn woff2_stays_raw() {
        let response = request("/assets/font.woff2", Some("gzip, *"), Method::GET).await;
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(response.headers()[header::CONTENT_TYPE], "font/woff2");
        assert_eq!(bytes(response).await, b"font bytes");
    }

    #[tokio::test]
    async fn index_rewrites_base_and_disables_cache() {
        for path in ["/", "/spa/route"] {
            let response = request(path, Some("gzip"), Method::GET).await;
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
            let html = String::from_utf8(bytes(response).await).unwrap();
            assert!(html.contains("src=\"/team&amp;&quot;/assets/app.js\""));
            assert!(html.contains("href=\"/team&amp;&quot;/web-push.webmanifest\""));
            assert!(html.contains("<meta name=\"duduclaw-base\" content=\"/team&amp;&quot;\">"));
        }
    }

    #[tokio::test]
    async fn web_push_assets_have_their_own_content_type_and_revalidate() {
        for (path, mime) in [
            ("/web-push-sw.js", "text/javascript"),
            ("/web-push.webmanifest", "application/manifest+json"),
        ] {
            let response = request(path, None, Method::GET).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
            assert!(!response.headers().contains_key("Service-Worker-Allowed"));
        }
        let missing = router_with_assets(String::new(), &[]).oneshot(
            Request::builder().uri("/web-push-sw.js").body(Body::empty()).unwrap(),
        ).await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn unknown_asset_is_not_found() {
        assert_eq!(request("/assets/missing.js", None, Method::GET).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn head_has_get_headers_and_no_body() {
        for path in ["/assets/app.js", "/assets/font.woff2", "/"] {
            for encoding in [None, Some("gzip")] {
                let get = request(path, encoding, Method::GET).await;
                let head = request(path, encoding, Method::HEAD).await;
                assert_eq!(head.status(), get.status());
                assert_eq!(head.headers(), get.headers());
                assert!(bytes(head).await.is_empty());
            }
        }
    }
}
