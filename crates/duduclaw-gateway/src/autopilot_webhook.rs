//! A rule selects a sealed operator registration. No rule or event supplies
//! transport settings. All errors crossing this module are fixed strings.
mod credentials;
mod projection;
#[cfg(test)]
mod tests;
mod transport;

use crate::autopilot_fields::{FieldContext, placeholder_allowed, valid_segment};
use projection::{ApprovedField, ScalarKind};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    net::IpAddr,
    path::Path,
};
pub(crate) use transport::{Delivery, Ready};
use url::Url;

const DENIED: &str = "webhook registration or field permission denied";
const LIMIT: usize = 16 * 1024;
const CONTEXT: FieldContext<'static> = FieldContext {
    cep_then_event: None,
    tick_fields: &[],
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    #[serde(rename = "type")]
    kind: String,
    destination: String,
    revision: String,
    fields: Vec<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn is_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn selection(action: &Value) -> Option<Selection> {
    let s: Selection = serde_json::from_value(action.clone()).ok()?;
    (s.kind == "webhook"
        && valid_segment(&s.destination)
        && is_digest(&s.revision)
        && (1..=32).contains(&s.fields.len())
        && s.fields.iter().all(|f| valid_segment(f))
        && s.fields.iter().collect::<BTreeSet<_>>().len() == s.fields.len())
    .then_some(s)
}

pub(crate) fn validate_step(action: &Value) -> Result<(), String> {
    selection(action)
        .map(|_| ())
        .ok_or_else(|| "invalid managed webhook step".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    name: String,
    path: String,
    kind: ScalarKind,
}

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
enum Network {
    Public {
        addresses: Vec<IpAddr>,
    },
    Private {
        address: IpAddr,
        leaf_sha256: String,
        ca_der_hex: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    destination: String,
    nonce: String,
    admin: String,
    event: String,
    url: String,
    network: Network,
    fields: Vec<Field>,
    #[serde(default)]
    use_bearer: bool,
    #[serde(default)]
    bearer_source: credentials::Source,
}

// The service pins public policy bytes. No credential is accepted in JSON.
fn registered(home: &Path, s: &Selection) -> Option<Vec<u8>> {
    let pin = std::env::var(format!(
        "DUDUCLAW_WEBHOOK_SHA256_{}",
        s.destination.to_ascii_uppercase()
    ))
    .ok()?;
    read_registration(s, &pin, home)
}

fn read_registration(s: &Selection, pin: &str, home: &Path) -> Option<Vec<u8>> {
    if pin != s.revision || !valid_segment(&s.destination) || !home.is_absolute() {
        return None;
    }
    // The caller supplies only the gateway home. Neither env nor rule can
    // move the directory into an employee workspace.
    let root = crate::fs_safe::SafeDir::open_nofollow(home, false).ok()?;
    let dir = root.private_child_dir("managed-webhooks", false).ok()??;
    let file = dir
        .open_read_checked(&format!("{}.json", s.destination), true)
        .ok()??;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().ok()?;
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o7777 != 0o600
            || dir.metadata().ok()?.mode() & 0o7777 != 0o700
        {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            use duduclaw_core::identity_token::reject_macos_acl;
            reject_macos_acl(&std::fs::File::from(dir.duplicate_fd().ok()?)).ok()?;
            reject_macos_acl(&file).ok()?;
        }
    }
    #[cfg(windows)]
    {
        use duduclaw_core::windows_sqlite_security::{
            token_information, validate_entry, validate_security,
        };
        let user = token_information(windows_sys::Win32::Security::TokenUser).ok()?;
        validate_entry(&file, false).ok()?;
        validate_security(&file, &user, true).ok()?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    return None;
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 65536 && digest(&bytes) == pin).then_some(bytes)
}

// Enumerate operator pins only. A policy must authorize every field it lists.
// No URL, IP, CA, token, keychain reference or raw registration crosses RPC.
pub(crate) fn catalog(home: &Path, owner: &str) -> Vec<Value> {
    let mut result = Vec::new();
    for (key, pin) in std::env::vars_os() {
        let Some(name) = key
            .to_str()
            .and_then(|k| k.strip_prefix("DUDUCLAW_WEBHOOK_SHA256_"))
        else {
            continue;
        };
        let Some(pin) = pin.to_str().filter(|p| is_digest(p)) else {
            continue;
        };
        let id = name.to_ascii_lowercase();
        if !valid_segment(&id) || name != id.to_ascii_uppercase() {
            continue;
        }
        let mut selection = Selection {
            kind: "webhook".into(),
            destination: id,
            revision: pin.into(),
            fields: vec![],
        };
        let Some(bytes) = registered(home, &selection) else {
            continue;
        };
        let Ok(r) = serde_json::from_slice::<Registration>(&bytes) else {
            continue;
        };
        selection.fields = r.fields.iter().map(|f| f.name.clone()).collect();
        if r.authorize(&selection, &r.event, owner).is_none() || r.endpoint().is_none() {
            continue;
        }
        result.push(serde_json::json!({"destination":selection.destination,"revision":pin,"fields":selection.fields,
            "event":r.event,"private":matches!(r.network,Network::Private{..})}));
    }
    result.sort_by(|a, b| a["destination"].as_str().cmp(&b["destination"].as_str()));
    result
}

impl Registration {
    fn authorize(
        &self,
        s: &Selection,
        event: &str,
        owner: &str,
    ) -> Option<BTreeMap<&str, ApprovedField<'_>>> {
        if !self.bearer_source.available(self.use_bearer)
            || self.destination != s.destination
            || !is_digest(&self.nonce)
            || self.admin != owner
            || owner.trim().is_empty()
            || self.event != event
            || !matches!(
                event,
                "task_created"
                    | "task_updated"
                    | "task_status_changed"
                    | "drive_file"
                    | "security_event"
            )
            || !(1..=32).contains(&self.fields.len())
        {
            return None;
        }
        let mut map = BTreeMap::new();
        for f in &self.fields {
            if !valid_segment(&f.name)
                || !placeholder_allowed(event, &f.path.split('.').collect::<Vec<_>>(), &CONTEXT)
                || map
                    .insert(
                        f.name.as_str(),
                        ApprovedField {
                            event_path: &f.path,
                            kind: f.kind,
                        },
                    )
                    .is_some()
            {
                return None;
            }
        }
        s.fields
            .iter()
            .all(|key| map.contains_key(key.as_str()))
            .then_some(map)
    }
}

fn load(
    home: &Path,
    action: &Value,
    event: &str,
    owner: &str,
) -> Option<(Selection, Registration, Url)> {
    let s = selection(action)?;
    let r: Registration = serde_json::from_slice(&registered(home, &s)?).ok()?;
    r.authorize(&s, event, owner)?;
    let url = r.endpoint()?;
    Some((s, r, url))
}

pub(crate) fn validate_registration(
    home: &Path,
    action: &Value,
    event: &str,
    owner: &str,
) -> Result<(), String> {
    load(home, action, event, owner)
        .map(|_| ())
        .ok_or_else(|| DENIED.into())
}

pub(crate) async fn prepare(
    home: &Path,
    action: &Value,
    event: &str,
    owner: &str,
    data: &Value,
) -> Option<Ready> {
    let (s, r, url) = load(home, action, event, owner)?;
    let fields = r.authorize(&s, event, owner)?;
    let selected: Vec<_> = s.fields.iter().map(String::as_str).collect();
    let payload = projection::project(event, &CONTEXT, data, &fields, &selected, LIMIT).ok()?;
    let body = serde_json::to_vec(&payload).ok()?;
    tokio::time::timeout(
        std::time::Duration::from_secs(8),
        transport::connect_pinned(s, r, url, body),
    )
    .await
    .ok()?
}
