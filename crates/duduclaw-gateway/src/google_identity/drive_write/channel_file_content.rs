//! Mandatory channel-upload content check, independent of the office gate.
use super::transport::ChannelFileMime;

pub(super) fn matches(name: &str, data: &[u8], mime: ChannelFileMime) -> bool {
    let ext = std::path::Path::new(name).extension().and_then(|v| v.to_str())
        .unwrap_or("").to_ascii_lowercase();
    let (expected, content_ok) = match ext.as_str() {
        "pdf" => ("application/pdf", data.starts_with(b"%PDF-")),
        "png" => ("image/png", data.starts_with(b"\x89PNG\r\n\x1a\n")),
        "jpg" | "jpeg" => ("image/jpeg", data.starts_with(&[0xff, 0xd8, 0xff])),
        "gif" => ("image/gif", data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")),
        "webp" => ("image/webp", data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP")
            && matches!(data.get(12..16), Some(b"VP8 ") | Some(b"VP8L") | Some(b"VP8X"))),
        "docx" => ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", ooxml(data, "word/document.xml")),
        "xlsx" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", ooxml(data, "xl/workbook.xml")),
        "pptx" => ("application/vnd.openxmlformats-officedocument.presentationml.presentation", ooxml(data, "ppt/presentation.xml")),
        "csv" => ("text/csv", text(data)),
        "txt" => ("text/plain", text(data)),
        "md" => ("text/markdown", text(data)),
        _ => return false,
    };
    content_ok && mime.as_str() == expected
}

fn text(data: &[u8]) -> bool {
    !data.contains(&0) && std::str::from_utf8(data).is_ok()
        && !data.iter().any(|b| b.is_ascii_control() && !matches!(*b, b'\t' | b'\n' | b'\r'))
        && !data.starts_with(b"%PDF-") && !data.starts_with(b"GIF87a") && !data.starts_with(b"GIF89a")
        && !(data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"))
}

fn ooxml(data: &[u8], expected_part: &str) -> bool {
    if !data.starts_with(b"PK\x03\x04") { return false; }
    let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(data)) else { return false; };
    // Inspect exact package parts without inflating unbounded document content.
    for part in ["[Content_Types].xml", expected_part] {
        let Ok(entry) = zip.by_name(part) else { return false; };
        if !entry.is_file() || entry.size() == 0 { return false; }
    }
    // Reject mixed document families instead of accepting a renamed package.
    for other in ["word/document.xml", "xl/workbook.xml", "ppt/presentation.xml"] {
        if other != expected_part && zip.by_name(other).is_ok() { return false; }
    }
    true
}
