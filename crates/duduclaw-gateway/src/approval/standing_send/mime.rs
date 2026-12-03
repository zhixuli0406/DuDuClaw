//! Deliberately narrow MIME evidence for standing sends. Unknown syntax is
//! not an error for a human card, but can never establish standing authority.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use super::{Recipients, matcher::mailbox};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MailBinding {
    pub from: String,
    pub reply_to: Option<String>,
    pub sender: Option<String>,
    pub in_reply_to: Vec<String>,
    pub references: Vec<String>,
    pub thread_id: Option<String>,
    pub shape: String,
}

fn message_ids(value: Option<&String>) -> Result<Vec<String>, String> {
    let Some(value) = value else { return Ok(vec![]); };
    let ids: Vec<_> = value.split_ascii_whitespace().collect();
    if ids.is_empty() { return Err("empty message IDs".into()); }
    for id in &ids {
        let inner = id.strip_prefix('<').and_then(|s| s.strip_suffix('>')).ok_or("invalid message ID")?;
        mailbox(inner)?;
    }
    // Message IDs are opaque and case sensitive, unlike mailbox domains.
    Ok(ids.into_iter().map(str::to_owned).collect())
}

pub(crate) fn from_raw(bytes: &[u8], message: &Value) -> Result<MailBinding, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "non UTF-8 MIME")?;
    let (block, _) = text.split_once("\r\n\r\n").or_else(|| text.split_once("\n\n"))
        .ok_or("MIME header terminator missing")?;
    if block.len() > 32 * 1024 { return Err("MIME headers too large".into()); }
    let mut headers = std::collections::BTreeMap::<String, String>::new();
    let mut previous = None::<String>;
    for line in block.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with([' ', '\t']) {
            let key = previous.as_ref().ok_or("orphan continuation")?;
            let value = headers.get_mut(key).ok_or("missing header")?;
            value.push(' ');
            value.push_str(line.trim());
            continue;
        }
        let (name, value) = line.split_once(':').ok_or("malformed MIME header")?;
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return Err("invalid MIME header name".into());
        }
        let name = name.to_ascii_lowercase();
        // Resent-*, forwarding extensions and unknown routing fields cannot
        // borrow a grant. Do not silently discard them while proving identity.
        if !matches!(name.as_str(), "from" | "sender" | "reply-to" | "to" | "cc" | "bcc"
            | "subject" | "date" | "message-id" | "in-reply-to" | "references"
            | "mime-version" | "content-type" | "content-transfer-encoding"
            | "content-disposition" | "content-id") {
            return Err("unknown MIME header".into());
        }
        if headers.insert(name.clone(), value.trim().into()).is_some() { return Err("duplicate MIME header".into()); }
        previous = Some(name);
    }
    if headers.values().any(|v| v.chars().any(char::is_control)) { return Err("invalid MIME header value".into()); }
    let from = mailbox(headers.get("from").ok_or("From missing")?)?;
    let reply_to = headers.get("reply-to").map(|s| mailbox(s)).transpose()?;
    let sender = headers.get("sender").map(|s| mailbox(s)).transpose()?;
    let roles = |key: &str| -> Result<Vec<String>, String> {
        match headers.get(key) {
            None => Ok(vec![]),
            Some(v) => v.split(',').map(mailbox).collect(),
        }
    };
    let actual = Recipients { to: roles("to")?, cc: roles("cc")?, bcc: roles("bcc")? }.canonicalize();
    // Prove that the displayed provider roles/subject describe the raw MIME.
    let provider = &message["payload"]["headers"];
    let mut displayed = serde_json::json!({});
    for key in ["from", "sender", "reply-to", "to", "cc", "bcc", "subject", "in-reply-to", "references"] {
        let rows: Vec<_> = provider.as_array().ok_or("provider headers missing")?.iter().filter(|h|
            h["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(key))).collect();
        if rows.len() > 1 { return Err("duplicate provider header".into()); }
        let value = rows.first().map(|h| h["value"].as_str().ok_or("invalid provider header")).transpose()?;
        if value.map(str::trim) != headers.get(key).map(|s| s.as_str()) { return Err("raw/display headers differ".into()); }
        if let Some(v) = value { displayed[key] = serde_json::json!(v); }
    }
    if actual != super::matcher::recipients(&displayed)? { return Err("raw recipients differ".into()); }
    let in_reply_to = message_ids(headers.get("in-reply-to"))?;
    let references = message_ids(headers.get("references"))?;
    let subject = headers.get("subject").ok_or("subject missing")?.to_lowercase();
    let prefix = subject.split_once(':').map(|(p, _)| p.trim());
    let reply = !in_reply_to.is_empty() || !references.is_empty() || prefix == Some("re");
    let forward = matches!(prefix, Some("fw" | "fwd"));
    if reply && forward { return Err("ambiguous reply/forward".into()); }
    let thread_id = match message.get("threadId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(s.clone()),
        _ => return Err("invalid thread ID".into()),
    };
    Ok(MailBinding { from, reply_to, sender, in_reply_to, references, thread_id,
        shape: if forward { "forward" } else if reply { "reply" } else { "new" }.into() })
}

/// Gmail's full payload tree belongs to the same immutable message ID as raw.
/// Metadata uncertainty counts as an attachment rather than an empty list.
pub(crate) fn part_is_attachment(node: &Value) -> bool {
    if !node.is_object() { return true; }
    if node.get("filename").is_some_and(|v| v.as_str().is_none_or(|s| !s.is_empty()))
        || node.pointer("/body/attachmentId").is_some() { return true; }
    let mime = node["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
    let empty = Vec::new();
    let headers = node["headers"].as_array().unwrap_or(&empty);
    for header in headers {
        let (Some(name), Some(value)) = (header["name"].as_str(), header["value"].as_str()) else { return true; };
        if name.eq_ignore_ascii_case("Content-Disposition") {
            let disposition = value.split(';').next().unwrap_or("").trim();
            if disposition.eq_ignore_ascii_case("attachment") || disposition.eq_ignore_ascii_case("inline")
                || !disposition.is_empty() { return true; }
        }
        if name.eq_ignore_ascii_case("Content-ID") && !matches!(mime.as_str(), "text/plain" | "text/html") { return true; }
    }
    if let Some(parts) = node.get("parts") {
        if !parts.is_array() { return true; }
    }
    mime == "message/rfc822"
}

pub(crate) fn has_attachments(node: &Value) -> bool {
    let media = node["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
    let valid_media = matches!(media.as_str(), "text/plain" | "text/html" | "multipart/alternative" | "multipart/mixed" | "multipart/related");
    !valid_media || !node["headers"].is_array() || part_is_attachment(node)
        || node["parts"].as_array().is_some_and(|parts| parts.iter().any(has_attachments))
}
