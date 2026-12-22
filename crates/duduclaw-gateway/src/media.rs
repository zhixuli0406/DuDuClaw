//! Media processing pipeline — image resize, MIME detection, base64 encoding.
//!
//! Handles attachments from channel messages (Telegram photos, Discord attachments,
//! LINE image messages) and prepares them for Claude Vision API.

use base64::Engine;
use tracing::warn;

/// Maximum image dimension (Claude Vision recommendation).
const MAX_IMAGE_DIM: u32 = 1568;

/// Maximum file size in bytes (20MB).
pub const MAX_FILE_SIZE: u64 = 20 * 1024 * 1024;

/// Supported media types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaType {
    Image,
    Audio,
    Video,
    File,
}

/// An attachment from a channel message.
#[derive(Debug, Clone)]
pub struct MediaAttachment {
    pub media_type: MediaType,
    pub data: Vec<u8>,
    pub mime: String,
    pub filename: Option<String>,
    pub size_bytes: u64,
}

/// Detect MIME type from magic bytes.
pub fn detect_mime(data: &[u8]) -> String {
    if data.len() < 4 {
        return "application/octet-stream".to_string();
    }

    match &data[..4] {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg".to_string(),
        [0x89, 0x50, 0x4E, 0x47] => "image/png".to_string(),
        [0x47, 0x49, 0x46, 0x38] => "image/gif".to_string(),
        [0x52, 0x49, 0x46, 0x46] => {
            // Could be WebP or WAV
            if data.len() >= 12 && &data[8..12] == b"WEBP" {
                "image/webp".to_string()
            } else if data.len() >= 12 && &data[8..12] == b"WAVE" {
                "audio/wav".to_string()
            } else {
                "application/octet-stream".to_string()
            }
        }
        // OGG (Opus voice messages from Telegram)
        [0x4F, 0x67, 0x67, 0x53] => "audio/ogg".to_string(),
        // MP3 (ID3 tag)
        [0x49, 0x44, 0x33, ..] => "audio/mpeg".to_string(),
        // MP3 (sync word)
        [0xFF, 0xFB, ..] | [0xFF, 0xF3, ..] | [0xFF, 0xF2, ..] => "audio/mpeg".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

/// Resize an image to fit within MAX_IMAGE_DIM, maintaining aspect ratio.
/// Returns JPEG bytes at 85% quality.
pub fn resize_image(data: &[u8], max_dim: u32) -> Result<Vec<u8>, String> {
    resize_image_with_isolation(data, max_dim, duduclaw_parse_worker::client::required())
}

fn resize_image_with_isolation(data: &[u8], max_dim: u32, isolation_required: bool) -> Result<Vec<u8>, String> {
    if isolation_required {
        return duduclaw_parse_worker::media_adapters::resize_image(data, max_dim)
            .map_err(|_| "圖片無法在隔離環境中完成轉換。".to_string());
    }
    let img = image::load_from_memory(data).map_err(|e| format!("Failed to decode image: {e}"))?;

    let (w, h) = (img.width(), img.height());
    let max_side = w.max(h);

    let resized = if max_side > max_dim {
        img.resize(max_dim, max_dim, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };

    // Encode as JPEG at 85% quality
    let mut buf = std::io::Cursor::new(Vec::new());
    resized
        .write_to(&mut buf, image::ImageFormat::Jpeg)
        .map_err(|e| format!("Failed to encode image: {e}"))?;

    Ok(buf.into_inner())
}

/// Convert image data to base64 data URI for Claude Vision API.
pub fn to_base64_data_uri(data: &[u8], mime: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(data);
    format!("data:{mime};base64,{b64}")
}

/// Process an image attachment for Claude Vision: resize + encode.
pub fn prepare_image_for_vision(attachment: &MediaAttachment) -> Result<(String, String), String> {
    if attachment.size_bytes > MAX_FILE_SIZE {
        return Err(format!(
            "Image too large: {} bytes (max {})",
            attachment.size_bytes, MAX_FILE_SIZE
        ));
    }

    // Always detect MIME from content, don't trust external claim
    let mime = detect_mime(&attachment.data);

    // Resize if needed
    let processed = match resize_image(&attachment.data, MAX_IMAGE_DIM) {
        Ok(resized) => resized,
        Err(e) => {
            if duduclaw_parse_worker::client::required() { return Err(e); }
            warn!("Image resize failed, using original: {e}");
            attachment.data.clone()
        }
    };

    let data_uri = to_base64_data_uri(&processed, "image/jpeg");
    Ok((data_uri, mime))
}

/// Build a Claude Vision API content block from an image.
pub fn vision_content_block(base64_data: &str, media_type: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": media_type,
            "data": base64_data.strip_prefix(&format!("data:{media_type};base64,")).unwrap_or(base64_data),
        }
    })
}

// ── Attachment persistence ──────────────────────────────────────

/// Save attachment bytes to `{home_dir}/attachments/{unique_name}` and return the
/// absolute path. Creates the directory if it does not exist.
///
/// The saved path can be included in the message text so that Claude Code's
/// `Read` tool can access the file directly.
pub async fn save_attachment_to_disk(
    home_dir: &std::path::Path,
    data: &[u8],
    filename: &str,
) -> Result<std::path::PathBuf, String> {
    save_attachment_in_base(home_dir, data, filename).await
}

/// Save attachment bytes to `{base_dir}/attachments/{unique_name}`.
///
/// The generalisation of [`save_attachment_to_disk`]: `base_dir` may be the
/// shared home dir (legacy fallback) or a per-agent dir
/// ([`agent_attachment_base`]). The returned path is absolute.
/// Every caller of this function is an *inbound* path (a channel handing us a
/// file a human sent in), so the saved file is recorded as
/// [`crate::artifacts::ArtifactOrigin::Uploaded`] — I-2b provenance, written
/// once at the single chokepoint rather than at eight channel call sites.
///
/// The outbound `📎DELIVER:` archive in `office_docs` must NOT be labelled that
/// way, so it uses [`save_attachment_in_base_untracked`] and records its own
/// (declared / swept) origin.
pub async fn save_attachment_in_base(
    base_dir: &std::path::Path,
    data: &[u8],
    filename: &str,
) -> Result<std::path::PathBuf, String> {
    let (path, directory) = save_attachment_pinned(base_dir, data, filename).await?;
    // The 「加入知識庫」 chat command accepts only files saved here (an
    // inbound adapter), claimed by the message that carries them.
    if let Err(error) = crate::artifacts::record_saved_bytes(
        base_dir,
        &path,
        filename,
        data,
        &crate::artifacts::SaveContext::uploaded(None),
    ) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) { let _ = directory.remove_file(name); }
        return Err(error);
    }
    crate::knowledge::chat_attachments::note_saved_bytes(&path, filename, data);
    Ok(path)
}

/// Stage in a private gateway directory. The final rename and provenance
/// run under the exact inbound route's local publication fence.
pub(crate) async fn save_routed_attachment(
    ctx: &crate::channel_reply::ReplyContext, route: Option<&crate::channel_routes::InboundRoute>,
    data: &[u8], filename: &str,
) -> Result<std::path::PathBuf, String> {
    save_routed_attachment_for_turn(ctx, route, data, filename, None).await
}

pub(crate) async fn save_routed_attachment_for_turn(
    ctx: &crate::channel_reply::ReplyContext,
    route: Option<&crate::channel_routes::InboundRoute>,
    data: &[u8],
    filename: &str,
    turn: Option<(&str, &str)>,
) -> Result<std::path::PathBuf, String> {
    let route = route.ok_or("attachment route unavailable")?;
    let base = if let Some((session, generation)) = turn {
        if !route.session_current(ctx, session, generation).await {
            return Err("attachment session changed".into());
        }
        ctx.registry
            .read()
            .await
            .get(route.agent())
            .map(|agent| agent.dir.clone())
    } else {
        crate::channel_routes::media_base(ctx, Some(route)).await
    }.ok_or("attachment route unavailable")?;
    if data.len() as u64 > MAX_FILE_SIZE { return Err("Attachment size limit exceeded".into()); }
    let home = ctx.home_dir.clone();
    let route = route.clone();
    let data = data.to_owned();
    let filename = filename.to_owned();
    let turn = turn.map(|(_, generation)| (route.session_id(), generation.to_owned()));
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let directory = crate::fs_safe::SafeDir::open_nofollow(&home.join(".route-attachment-staging"), true)
            .map_err(|_| "attachment staging unavailable")?;
        let staged = StagedAttachment { directory, name: uuid::Uuid::new_v4().to_string() };
        let mut file = staged.directory.open_create_new(&staged.name).map_err(|_| "attachment staging unavailable")?;
        file.write_all(&data).and_then(|_| file.sync_all()).map_err(|_| "attachment staging failed")?;
        drop(file);
        crate::channel_routes::commit_local(&home, &route, || {
            if !crate::session::routed_takeover::ordinary_delivery_allowed(&home, &route) {
                return Err("attachment route is paused".into());
            }
            let publish = || {
            let dir = base.join("attachments");
            let target = crate::fs_safe::SafeDir::open_nofollow(&dir, true).map_err(|_| "attachment destination unavailable")?;
            let name = unique_attachment_name(&filename);
            staged.directory.rename_noreplace(&staged.name, &target, &name).map_err(|_| "attachment publication failed")?;
            let path = dir.join(&name);
            if let Err(error) = crate::artifacts::record_saved_bytes(&base, &path, &filename, &data, &crate::artifacts::SaveContext::uploaded(None)) {
                let _ = target.remove_file(&name);
                return Err(error);
            }
            crate::knowledge::chat_attachments::note_saved_bytes(&path, &filename, &data);
            record_ext_gap_signal(&base, &filename);
            Ok(path)
            };
            match &turn {
                Some((session, generation)) => {
                    crate::session_origin::store::commit_inbound_generation(
                        &home,
                        session,
                        route.agent(),
                        &route.owner_digest(),
                        generation,
                        publish,
                    )
                }
                None => publish(),
            }
        })
    }).await.map_err(|_| "attachment publication unavailable")?
}

struct StagedAttachment {
    directory: crate::fs_safe::SafeDir,
    name: String,
}

impl Drop for StagedAttachment {
    fn drop(&mut self) { let _ = self.directory.remove_file(&self.name); }
}

/// Authenticated WebChat's inbound-only save. The principal task-local is
/// installed by the socket host, never by a model or attachment filename.
pub(crate) async fn save_webchat_attachment_in_base(base_dir:&std::path::Path,data:&[u8],filename:&str)->Result<std::path::PathBuf,String> {
    let (path, directory)=save_attachment_pinned(base_dir,data,filename).await?;
    if let Err(error) = crate::artifacts::record_saved_bytes(base_dir,&path,filename,data,&crate::artifacts::SaveContext::uploaded(Some("webchat"))) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) { let _ = directory.remove_file(name); }
        return Err(error);
    }
    crate::knowledge::chat_attachments::note_saved_bytes(&path,filename,data);
    Ok(path)
}

/// [`save_attachment_in_base`] without the provenance row — for callers that
/// know the file's real origin and record it themselves.
pub async fn save_attachment_in_base_untracked(
    base_dir: &std::path::Path,
    data: &[u8],
    filename: &str,
) -> Result<std::path::PathBuf, String> {
    save_attachment_pinned(base_dir, data, filename).await.map(|(path, _)| path)
}

async fn save_attachment_pinned(
    base_dir: &std::path::Path,
    data: &[u8],
    filename: &str,
) -> Result<(std::path::PathBuf, crate::fs_safe::SafeDir), String> {
    if data.len() as u64 > MAX_FILE_SIZE { return Err("Attachment size limit exceeded".into()); }
    let dir = base_dir.join("attachments");
    let directory = crate::fs_safe::SafeDir::open_nofollow(&dir, true)
        .map_err(|e| format!("Failed to open attachments dir: {e}"))?;

    let unique_name = unique_attachment_name(filename);
    let path = dir.join(&unique_name);
    create_attachment_new(&directory, &unique_name, data).await?;

    // WP2.6 §5: record an extension-based capability-gap signal at this single
    // chokepoint. Best-effort + fire-and-forget — a failure here never affects
    // the attachment save. Only fires for per-agent bases
    // (`<home>/agents/<id>`); the shared-home fallback carries no agent context.
    record_ext_gap_signal(base_dir, filename);

    Ok((path, directory))
}

fn unique_attachment_name(filename: &str) -> String {
    let safe: String = filename.chars().map(|c|
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    format!("{}_{}", uuid::Uuid::new_v4(), duduclaw_core::truncate_bytes(&safe, 180))
}

async fn create_attachment_new(directory: &crate::fs_safe::SafeDir, name: &str, data: &[u8]) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let file = directory.open_create_new(name)
        .map_err(|e| format!("Failed to create attachment: {e}"))?;
    let mut file = tokio::fs::File::from_std(file);
    let result = async {
        file.write_all(data).await.map_err(|e| format!("Failed to write attachment: {e}"))?;
        file.sync_all().await.map_err(|e| format!("Failed to sync attachment: {e}"))?;
        Ok(())
    }.await;
    if result.is_err() {
        drop(file);
        let _ = directory.remove_file(name);
    }
    result
}

/// Derive `(home_dir, agent_id)` from a per-agent attachment base
/// (`<home>/agents/<id>`) and record an extension-gap observation. No-op when
/// the base is not an `agents/<id>` dir or the extension isn't gap-signalling.
fn record_ext_gap_signal(base_dir: &std::path::Path, filename: &str) {
    let Some(agent_id) = base_dir.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let Some(parent) = base_dir.parent() else {
        return;
    };
    if parent.file_name().and_then(|n| n.to_str()) != Some("agents") {
        return; // shared-home fallback — no agent to attribute the gap to.
    }
    let Some(home_dir) = parent.parent() else {
        return;
    };
    let _ = duduclaw_agent::skill_ext_gap::record_attachment(home_dir, agent_id, filename);
}

/// Format an attachment reference for inclusion in message text sent to the agent.
///
/// Returns a markdown-style line like `[📎 photo.jpg (image)](file:///path/to/file)`.
pub fn format_attachment_ref(
    media_type: &MediaType,
    filename: &str,
    path: &std::path::Path,
) -> String {
    let emoji = match media_type {
        MediaType::Image => "🖼️",
        MediaType::Audio => "🎵",
        MediaType::Video => "🎬",
        MediaType::File => "📎",
    };
    let type_label = match media_type {
        MediaType::Image => "image",
        MediaType::Audio => "audio",
        MediaType::Video => "video",
        MediaType::File => "file",
    };
    let hint = data_file_tool_hint(filename);
    let filename = attachment_display_name(filename);
    format!(
        "[{emoji} {filename} ({type_label})]({}){hint}",
        path.display()
    )
}

/// Display labels are plain, single-line text, never Markdown syntax. Use
/// fullwidth punctuation so legacy references remain parseable without an
/// ambiguous backslash escape grammar.
pub(crate) fn attachment_display_name(filename: &str) -> String {
    filename.chars().map(|c| match c {
        '[' => '［', ']' => '］', '(' => '（', ')' => '）',
        '{' => '｛', '}' => '｝', '\\' => '＼',
        c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => ' ',
        c => c,
    }).collect()
}

/// Extensions whose content must reach the model through an MCP tool, never
/// through the built-in `Read`. RFC-23 §14.2/§14.4: only the MCP route passes
/// the redaction choke point, and for the spreadsheet family the
/// `data-file-guard` hook actively refuses the built-in one — so an
/// attachment reference that did not say which tool to use would hand the
/// model a path it is about to be blocked from opening.
const DATA_FILE_HINT_EXTENSIONS: &[&str] = &[
    "csv", "tsv", "xlsx", "xlsm", "xls", "ods", "txt", "md", "json",
];

/// The sentence appended to an attachment reference for a readable data file.
/// Empty for every other extension, so those references stay byte-identical.
fn data_file_tool_hint(filename: &str) -> &'static str {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if DATA_FILE_HINT_EXTENSIONS.contains(&ext.as_str()) {
        " 請用 csv_read／xlsx_read／file_read 讀取"
    } else {
        ""
    }
}

/// Whole-request bound for one attachment download (connect, headers, body).
const DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Connect bound for one attachment download.
const DOWNLOAD_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Download a file from a URL with an optional auth header.
///
/// Callers pass externally-supplied URLs (e.g. LINE external content
/// providers), which must never reach internal hosts or cloud metadata
/// endpoints, so every download:
///
/// 1. passes the pattern-level gate [`crate::web_fetch::validate_url`];
/// 2. resolves the host now through [`crate::web_fetch::resolve_public_addrs`]
///    (every answer must be public, otherwise the whole answer is refused) and
///    pins the connection to exactly those addresses, so a DNS rebind between
///    the check and the dial cannot redirect it;
/// 3. uses a one-shot client with no redirects and no ambient proxy. A 3xx is
///    returned as-is and refused by [`check_download_status`]; the auth header
///    therefore never leaves the origin it was meant for;
/// 4. reads the body chunk by chunk and aborts as soon as `max_bytes` is
///    exceeded, whatever `Content-Length` claims.
///
/// No channel that calls this is known (in code or comments) to need a
/// redirect from its media endpoint; if one ever does, it must validate and
/// re-pin every hop itself rather than loosen this function.
pub async fn download_url(
    url: &str,
    auth_header: Option<(&str, &str)>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    use crate::isolation_http::LiveRequest;

    let parsed = crate::web_fetch::validate_url(url).map_err(|e| format!("URL blocked: {e}"))?;
    let client = pinned_download_client(&parsed).await?;
    let mut req = client
        .get(parsed.as_str())
        // Same defence as web_fetch: a GCP metadata server refuses requests
        // carrying this header value.
        .header("Metadata-Flavor", "none");
    if let Some((key, value)) = auth_header {
        req = req.header(key, value);
    }
    let resp = req
        .send_authorized()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;

    download_response(resp, max_bytes).await
}

/// A one-shot client for `url`: no redirects, no proxy, and (for a host name)
/// the connection pinned to the public addresses resolved right now. An IP
/// literal needs no DNS; `validate_url` has already refused internal ones.
async fn pinned_download_client(url: &reqwest::Url) -> Result<reqwest::Client, String> {
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "URL blocked: no port".to_string())?;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(DOWNLOAD_TIMEOUT)
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT);
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let addrs = crate::web_fetch::resolve_public_addrs(domain, port)
                .await
                .map_err(|e| format!("URL blocked: {e}"))?;
            builder = builder.resolve_to_addrs(domain, &addrs);
        }
        Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_)) => {}
        None => return Err("URL blocked: missing host".into()),
    }
    builder
        .build()
        .map_err(|e| format!("Download client unavailable: {e}"))
}

async fn download_response(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    check_download_status(resp.status())?;

    // Early refusal only; the running total below is the real bound because
    // a chunked response has no length and a declared one may lie.
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!("File too large: {len} bytes (max {max_bytes})"));
        }
    }

    let mut body = BoundedBody::new(max_bytes);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download bytes: {e}"))?
    {
        body.push(&chunk)?;
    }
    Ok(body.into_inner())
}

/// Response-body accumulator with a checked running total. The first chunk
/// that would take the total past `max_bytes` fails the download before it
/// is copied, so memory never grows past the cap.
struct BoundedBody {
    buf: Vec<u8>,
    max_bytes: usize,
}

impl BoundedBody {
    fn new(max_bytes: usize) -> Self {
        Self { buf: Vec::new(), max_bytes }
    }

    fn push(&mut self, chunk: &[u8]) -> Result<(), String> {
        let within_cap = self
            .buf
            .len()
            .checked_add(chunk.len())
            .is_some_and(|total| total <= self.max_bytes);
        if !within_cap {
            return Err(format!("File too large: more than {} bytes", self.max_bytes));
        }
        self.buf.extend_from_slice(chunk);
        Ok(())
    }

    fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

fn check_download_status(status: reqwest::StatusCode) -> Result<(), String> {
    if status.is_success() {
        Ok(())
    } else {
        tracing::warn!(status = status.as_u16(), "Attachment download rejected by HTTP status");
        Err("附件下載失敗，伺服器未回傳成功狀態。".into())
    }
}

pub(crate) fn attachment_download_failed(filename: &str) -> String {
    format!("[附件「{filename}」下載失敗]")
}

/// Infer media type from MIME string.
pub fn media_type_from_mime(mime: &str) -> MediaType {
    if mime.starts_with("image/") {
        MediaType::Image
    } else if mime.starts_with("audio/") {
        MediaType::Audio
    } else if mime.starts_with("video/") {
        MediaType::Video
    } else {
        MediaType::File
    }
}

/// Infer a file extension from MIME type.
///
/// Covers the office document family (docx/xlsx/pptx/csv) in addition to the
/// image/audio/video/pdf types so channel-inbound office files land with the
/// right extension — that extension is what the WP1.2 attachment→skill router
/// keys on.
pub fn extension_from_mime(mime: &str) -> &str {
    match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "audio/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "audio/aac" => "aac",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "application/pdf" => "pdf",
        // Office Open XML (the modern .docx/.xlsx/.pptx zip containers).
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        // Legacy binary Office formats.
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        // Tabular / text.
        "text/csv" => "csv",
        "text/plain" => "txt",
        "text/markdown" => "md",
        _ => "bin",
    }
}

/// Infer a MIME type from a file extension (case-insensitive, leading dot
/// tolerated). Inverse of [`extension_from_mime`] for the office/document
/// family — used by the outbound `send_document` path to set a correct
/// `Content-Type` from a generated file's name. Unknown extensions fall back
/// to `application/octet-stream`.
pub fn mime_from_extension(ext: &str) -> &'static str {
    let e = ext.trim_start_matches('.').to_ascii_lowercase();
    match e.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Per-agent attachment directory: `{home}/agents/{agent_id}/attachments`.
///
/// WP1.3 lands channel-inbound files in the owning agent's directory so the
/// agent's CLI (whose cwd is the agent dir) can `Read` them by relative path,
/// and so the outbound `📎DELIVER:` path validator can treat the agent dir as
/// the trusted root. `agent_id` is assumed already validated by the registry;
/// callers hold a resolved agent id, never raw user input.
pub fn agent_attachment_base(home_dir: &std::path::Path, agent_id: &str) -> std::path::PathBuf {
    home_dir.join("agents").join(agent_id)
}

// ── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_isolation_rejects_malformed_image_and_preserves_legacy() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut png, image::ImageFormat::Png).unwrap();
        let bytes = png.into_inner();
        assert_eq!(resize_image_with_isolation(b"invalid image", 1, true).unwrap_err(),
            "圖片無法在隔離環境中完成轉換。");
        let legacy = resize_image_with_isolation(&bytes, 1, false).unwrap();
        assert_eq!(detect_mime(&legacy), "image/jpeg");
    }

    #[tokio::test]
    async fn download_response_never_returns_provider_error_body_as_attachment() {
        for code in [302, 403, 404, 429, 500] {
            let response = reqwest::Response::from(axum::http::Response::builder()
                .status(code).body("private provider error body").unwrap());
            let error = download_response(response, 1024).await.unwrap_err();
            assert!(!error.contains("private provider"));
            assert!(error.contains("下載失敗"));
        }
        let response = reqwest::Response::from(axum::http::Response::builder()
            .status(200).body("attachment bytes").unwrap());
        assert_eq!(download_response(response, 1024).await.unwrap(), b"attachment bytes");
        let response = reqwest::Response::from(axum::http::Response::builder()
            .status(200).body("too large").unwrap());
        assert!(download_response(response, 2).await.is_err());
    }

    #[test]
    fn bounded_body_refuses_the_chunk_that_crosses_the_cap() {
        let mut body = BoundedBody::new(8);
        body.push(b"1234").unwrap();
        body.push(b"5678").unwrap();
        // Exactly at the cap is fine; one more byte is not, and the refused
        // chunk is never copied.
        assert!(body.push(b"9").is_err());
        assert_eq!(body.into_inner(), b"12345678");
        let mut huge = BoundedBody::new(usize::MAX);
        huge.push(b"x").unwrap();
        assert!(huge.push(&[]).is_ok());
    }

    /// One-shot local HTTP fixture: answers every connection with `respond`
    /// and counts the requests it saw.
    async fn spawn_fixture<F>(respond: F) -> (std::net::SocketAddr, std::sync::Arc<std::sync::atomic::AtomicUsize>, tokio::task::JoinHandle<()>)
    where
        F: Fn(usize, u16) -> Vec<Vec<u8>> + Send + Sync + 'static,
    {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                let index = seen.fetch_add(1, Ordering::SeqCst);
                for part in respond(index, local.port()) {
                    if stream.write_all(&part).await.is_err() {
                        break;
                    }
                }
                let _ = stream.shutdown().await;
            }
        });
        (local, requests, server)
    }

    fn chunked_parts(chunk: usize, count: usize) -> Vec<Vec<u8>> {
        let mut parts = vec![b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec()];
        for _ in 0..count {
            let mut part = format!("{chunk:x}\r\n").into_bytes();
            part.extend(std::iter::repeat_n(b'a', chunk));
            part.extend_from_slice(b"\r\n");
            parts.push(part);
        }
        parts.push(b"0\r\n\r\n".to_vec());
        parts
    }

    #[tokio::test]
    async fn download_url_streams_chunked_body_and_aborts_past_the_cap() {
        let (local, _, server) = spawn_fixture(|_, _| chunked_parts(1024, 256)).await;
        let host = "m4-chunked.example.net";
        crate::web_fetch::test_dns::answer_unvetted(host, vec![local]);
        let url = format!("http://{host}:{}/file", local.port());
        // 256 KiB announced without Content-Length; the cap is 4 KiB.
        let error = download_url(&url, None, 4096).await.unwrap_err();
        assert!(error.contains("too large"), "{error}");
        // The same stream under a generous cap arrives intact.
        let bytes = download_url(&url, None, 512 * 1024).await.unwrap();
        assert_eq!(bytes.len(), 256 * 1024);
        server.abort();
    }

    #[tokio::test]
    async fn download_url_never_follows_a_redirect() {
        let host = "m3-redirect.example.net";
        let (local, requests, server) = spawn_fixture(move |index, port| {
            if index == 0 {
                vec![format!("HTTP/1.1 302 Found\r\nLocation: http://{host}:{port}/followed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()]
            } else {
                vec![b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nfollowed".to_vec()]
            }
        }).await;
        crate::web_fetch::test_dns::answer_unvetted(host, vec![local]);
        let url = format!("http://{host}:{}/start", local.port());
        let error = download_url(&url, Some(("Authorization", "Bearer secret")), 1024).await.unwrap_err();
        assert!(error.contains("下載失敗"), "{error}");
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1, "the Location was not fetched");
        server.abort();
    }

    #[tokio::test]
    async fn download_url_refuses_a_name_that_resolves_to_an_internal_address() {
        let (local, requests, server) = spawn_fixture(|_, _| {
            vec![b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret".to_vec()]
        }).await;
        for (host, addr) in [
            ("m3-rebind-loopback.example.net", local),
            ("m3-rebind-metadata.example.net", "169.254.169.254:80".parse().unwrap()),
            ("m3-rebind-private.example.net", "10.0.0.5:80".parse().unwrap()),
        ] {
            // The screened answer: the public-address check still applies.
            crate::web_fetch::test_dns::answer(host, vec![addr]);
            let url = format!("http://{host}:{}/file", local.port());
            let error = download_url(&url, None, 1024).await.unwrap_err();
            assert!(error.starts_with("URL blocked"), "{host}: {error}");
        }
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was dialled");
        // Literal internal addresses stay refused by the pattern gate.
        assert!(download_url("http://127.0.0.1:1/x", None, 1024).await.is_err());
        assert!(download_url("http://169.254.169.254/latest", None, 1024).await.is_err());
        server.abort();
    }

    #[tokio::test]
    async fn download_url_evaluates_live_transport_fence_at_get_handoff() {
        struct ToggleFence(std::sync::Arc<std::sync::atomic::AtomicBool>);

        #[async_trait::async_trait]
        impl crate::channel_routes::LiveTransportCheck for ToggleFence {
            async fn valid(&self) -> bool {
                self.0.load(std::sync::atomic::Ordering::SeqCst)
            }
        }

        let (local, requests, server) = spawn_fixture(|index, _| {
            if index == 0 {
                vec![
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\npayload"
                        .to_vec(),
                ]
            } else {
                vec![
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                ]
            }
        })
        .await;
        let host = format!("m5-auth-handoff-{}.example.net", local.port());
        crate::web_fetch::test_dns::answer_unvetted(&host, vec![local]);
        let url = format!("http://{host}:{}/file", local.port());

        let allowed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let revoked_err = crate::channel_routes::check_transport(
            std::sync::Arc::new(ToggleFence(allowed.clone())),
            download_url(&url, Some(("Authorization", "Bearer tok")), 1024),
        )
        .await
        .unwrap_err();
        assert!(
            revoked_err.contains("channel reply authority changed"),
            "{revoked_err}"
        );
        assert_eq!(
            requests.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "revoked fence must block before any GET is transmitted"
        );

        allowed.store(true, std::sync::atomic::Ordering::SeqCst);
        let bytes = crate::channel_routes::check_transport(
            std::sync::Arc::new(ToggleFence(allowed.clone())),
            download_url(&url, Some(("Authorization", "Bearer tok")), 1024),
        )
        .await
        .unwrap();
        assert_eq!(bytes, b"payload");
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);

        let status_err = crate::channel_routes::check_transport(
            std::sync::Arc::new(ToggleFence(allowed)),
            download_url(&url, Some(("Authorization", "Bearer tok")), 1024),
        )
        .await
        .unwrap_err();
        assert_eq!(status_err, "附件下載失敗，伺服器未回傳成功狀態。");
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 2);
        server.abort();
    }

    #[test]
    fn download_status_rejects_error_and_redirect_bodies() {
        for code in [301, 302, 400, 403, 404, 429, 500, 503] {
            let error = check_download_status(reqwest::StatusCode::from_u16(code).unwrap()).unwrap_err();
            assert_eq!(error, "附件下載失敗，伺服器未回傳成功狀態。");
        }
        for code in [200, 201, 204, 206] {
            assert!(check_download_status(reqwest::StatusCode::from_u16(code).unwrap()).is_ok());
        }
    }

    #[test]
    fn test_detect_mime_jpeg() {
        assert_eq!(detect_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
    }

    #[test]
    fn test_detect_mime_png() {
        assert_eq!(detect_mime(&[0x89, 0x50, 0x4E, 0x47]), "image/png");
    }

    #[test]
    fn test_detect_mime_gif() {
        assert_eq!(detect_mime(&[0x47, 0x49, 0x46, 0x38]), "image/gif");
    }

    #[test]
    fn test_detect_mime_ogg() {
        assert_eq!(detect_mime(&[0x4F, 0x67, 0x67, 0x53]), "audio/ogg");
    }

    #[test]
    fn test_detect_mime_unknown() {
        assert_eq!(
            detect_mime(&[0x00, 0x00, 0x00, 0x00]),
            "application/octet-stream"
        );
    }

    #[test]
    fn test_detect_mime_short() {
        assert_eq!(detect_mime(&[0xFF]), "application/octet-stream");
    }

    #[test]
    fn test_to_base64_data_uri() {
        let data = b"hello";
        let uri = to_base64_data_uri(data, "text/plain");
        assert!(uri.starts_with("data:text/plain;base64,"));
    }

    #[test]
    fn test_extension_from_mime_office_family() {
        // WP1.2: the office MIME → extension mappings that feed the skill router.
        assert_eq!(
            extension_from_mime(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            ),
            "docx"
        );
        assert_eq!(
            extension_from_mime(
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            ),
            "xlsx"
        );
        assert_eq!(
            extension_from_mime(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            ),
            "pptx"
        );
        assert_eq!(extension_from_mime("text/csv"), "csv");
        assert_eq!(extension_from_mime("application/msword"), "doc");
        assert_eq!(extension_from_mime("application/vnd.ms-excel"), "xls");
        assert_eq!(extension_from_mime("application/pdf"), "pdf");
        // Unknown stays generic.
        assert_eq!(extension_from_mime("application/x-weird"), "bin");
    }

    #[test]
    fn test_mime_from_extension_roundtrip() {
        // Case-insensitive + leading-dot tolerant.
        assert_eq!(
            mime_from_extension("docx"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        );
        assert_eq!(
            mime_from_extension(".XLSX"),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
        assert_eq!(mime_from_extension("pdf"), "application/pdf");
        assert_eq!(mime_from_extension("csv"), "text/csv");
        assert_eq!(mime_from_extension("unknown"), "application/octet-stream");
    }

    #[test]
    fn attachment_ref_hints_the_mcp_tool_for_data_files() {
        let path = std::path::Path::new("/a/customers.csv");
        let line = format_attachment_ref(&MediaType::File, "customers.csv", path);
        assert!(line.contains("customers.csv"));
        assert!(line.contains("/a/customers.csv"));
        assert!(
            line.ends_with("請用 csv_read／xlsx_read／file_read 讀取"),
            "line: {line}"
        );
    }

    #[test]
    fn attachment_ref_hint_covers_every_readable_extension_case_insensitively() {
        for name in [
            "a.csv",
            "a.tsv",
            "a.XLSX",
            "a.xlsm",
            "a.xls",
            "a.ods",
            "a.txt",
            "notes.MD",
            "data.json",
            "客戶清單.xlsx",
        ] {
            let line = format_attachment_ref(&MediaType::File, name, std::path::Path::new("/a"));
            assert!(line.contains("csv_read"), "{name} should be hinted: {line}");
        }
    }

    #[test]
    fn attachment_ref_is_unchanged_for_other_extensions() {
        for (mt, name) in [
            (MediaType::Image, "photo.png"),
            (MediaType::Audio, "voice.ogg"),
            (MediaType::Video, "clip.mp4"),
            (MediaType::File, "report.pdf"),
            (MediaType::File, "deck.pptx"),
            (MediaType::File, "no-extension"),
        ] {
            let path = std::path::Path::new("/a/x");
            let line = format_attachment_ref(&mt, name, path);
            assert!(!line.contains("csv_read"), "{name} must stay plain: {line}");
            assert!(line.ends_with(')'), "{name}: {line}");
        }
    }

    #[test]
    fn test_agent_attachment_base() {
        let home = std::path::Path::new("/home/x/.duduclaw");
        let base = agent_attachment_base(home, "sales");
        assert_eq!(base, std::path::Path::new("/home/x/.duduclaw/agents/sales"));
    }

    #[tokio::test]
    async fn test_save_attachment_in_base_writes_under_attachments() {
        let tmp = std::env::temp_dir().join(format!("dd-media-{}", uuid::Uuid::new_v4()));
        let path = save_attachment_in_base(&tmp, b"hello", "report.xlsx")
            .await
            .unwrap();
        assert!(path.is_file());
        assert!(path.starts_with(tmp.join("attachments")));
        assert!(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("_report.xlsx")
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_webchat_uploads_same_name_have_distinct_uuid_and_content_binding() {
        use sha2::{Digest, Sha256};
        let home = crate::fs_safe::private_test_home().unwrap();
        let base = home.path().join("agents/sales");
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(32));
        let mut jobs = tokio::task::JoinSet::new();
        for i in 0..32 {
            let base = base.clone();
            let barrier = barrier.clone();
            jobs.spawn(async move {
                let owner = format!("user-{i}");
                let data = format!("private-content-{i}");
                let path = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(owner.clone(), async {
                    barrier.wait().await;
                    save_webchat_attachment_in_base(&base, data.as_bytes(), "same report.txt").await.unwrap()
                }).await;
                (owner, data, path)
            });
        }
        let mut saved = Vec::new();
        let mut names = std::collections::HashSet::new();
        while let Some(result) = jobs.join_next().await {
            let (owner, data, path) = result.unwrap();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let (id, original) = name.split_once('_').unwrap();
            assert!(uuid::Uuid::parse_str(id).is_ok());
            assert_eq!(original, "same_report.txt");
            assert!(names.insert(name.clone()));
            assert_eq!(std::fs::read(&path).unwrap(), data.as_bytes());
            saved.push((owner, data, name));
        }
        let index = crate::artifacts::HistoryIndex::load(home.path(), Some("sales"));
        for (owner, data, name) in saved {
            let provenance = index.provenance(&name).unwrap();
            assert_eq!(provenance.owner_user_id.as_deref(), Some(owner.as_str()));
            assert_eq!(provenance.content_hash.as_deref(), Some(hex::encode(Sha256::digest(data.as_bytes())).as_str()));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn attachment_upload_refuses_symlinked_parents_without_outside_write() {
        for part in ["agents", "agents/sales", "agents/sales/attachments"] {
            let root = crate::fs_safe::private_test_home().unwrap();
            let home = root.path().canonicalize().unwrap();
            let outside = crate::fs_safe::private_test_home().unwrap();
            let planted = home.join(part);
            std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(outside.path(), planted).unwrap();
            assert!(save_attachment_in_base_untracked(&home.join("agents/sales"), b"data", "report.txt").await.is_err());
            assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn attachment_create_new_never_overwrites_existing_or_symlink() {
        let home = crate::fs_safe::private_test_home().unwrap();
        let path = home.path().join("same.txt");
        std::fs::write(&path, b"original").unwrap();
        let directory = crate::fs_safe::SafeDir::open_nofollow(home.path(), false).unwrap();
        assert!(create_attachment_new(&directory, "same.txt", b"replacement").await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        let link = home.path().join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(create_attachment_new(&directory, "link.txt", b"replacement").await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }

}

#[cfg(all(test, not(any(unix, windows))))]
#[tokio::test]
async fn attachment_save_fails_closed_without_nofollow_support() {
    let home = crate::fs_safe::private_test_home().unwrap();
    assert!(save_attachment_in_base_untracked(home.path(), b"private", "file.txt").await.is_err());
    assert!(!home.path().join("attachments").exists());
}
