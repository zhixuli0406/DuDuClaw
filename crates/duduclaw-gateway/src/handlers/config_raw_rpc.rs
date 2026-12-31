//! v1.68.0 — `config.raw.get` / `config.raw.set` (admin): the "設定檔進階編輯"
//! raw TOML editor for `config.toml`, `inference.toml` and one employee's
//! `agent.toml`.
//!
//! * **Masking.** Every value whose key ends in `_enc` or names a secret
//!   (`token`, `secret`, `password`, `api_key`, `widget_key`, `*_key`, …), every
//!   value inside a `headers` / `otlp_headers` / `env` table, and every URL
//!   carrying a password in its userinfo is shown as `«set»`. `[mcp_keys]` is
//!   left out entirely: its *table keys* are the secrets. Formatting and
//!   comments survive (`toml_edit`).
//! * **Restore.** On `set`, a value that is exactly `«set»` takes the stored
//!   value at the same place (array-of-tables entries are matched by their
//!   `id` / `name`, so reordering `[[accounts]]` cannot hand one account the
//!   other's key). `[mcp_keys]` is re-attached from disk.
//! * **Validation.** The result must parse with the typed loader for the file
//!   (`AgentConfig`; `InferenceConfig` + `validate()`; for `config.toml`, which
//!   has no single typed loader at boot, every section validator the gateway
//!   applies at use time: task sandbox, computer-use image, tick sources, team,
//!   takeover, redaction, database sources). Errors carry line and column.
//! * **Write.** Backup `<file>.bak-<unix ts>` (last five kept), locked atomic
//!   write refused when the file changed since it was read, security audit
//!   row `config_raw_edited`, the same hot reloads `system.update_config`
//!   performs, and `restart_required` for the boot-only sections that changed.

#[allow(unused_imports)]
use super::*;

use toml_edit::{DocumentMut, Item, Table as EditTable, Value as EditValue};

use super::config_commit::{RAW_SECRET_MASK, commit_text_locked_with_guard, content_hash, read_text_or_empty, write_backup};

/// Why a `config.raw.set` call failed: a plain message (validation, stale
/// hash, write error) or a ready structured frame (the subscription-risk
/// refusal, which carries its own `code`).
enum RawSetError {
    Message(String),
    Frame(WsFrame),
}

impl From<String> for RawSetError {
    fn from(e: String) -> Self {
        Self::Message(e)
    }
}

impl From<&str> for RawSetError {
    fn from(e: &str) -> Self {
        Self::Message(e.to_string())
    }
}

/// Largest raw file the editor accepts (the real files are a few KB).
const MAX_RAW_BYTES: usize = 1024 * 1024;

/// Tables whose every string value is a credential, whatever the key.
const SECRET_CONTAINERS: &[&str] = &["headers", "otlp_headers", "env"];

/// Tables hidden from the editor because their keys are secrets.
const HIDDEN_SECTIONS: &[&str] = &["mcp_keys", "skill_trust"];

/// `config.toml` sections read once at boot (a raw edit needs a restart).
const CONFIG_BOOT_SECTIONS: &[&str] = &[
    "gateway", "server", "telemetry", "logging", "channels", "wiki", "relay", "decision",
];

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RawFile {
    Config,
    Inference,
    Agent(String),
}

impl RawFile {
    fn kind(&self) -> &'static str {
        match self {
            RawFile::Config => "config",
            RawFile::Inference => "inference",
            RawFile::Agent(_) => "agent",
        }
    }
}

/// Is `key` the name of a secret value?
pub(crate) fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.ends_with("_enc")
        || k == "key"
        || k.ends_with("_key")
        || [
            "token", "secret", "password", "passwd", "api_key", "apikey", "widget_key", "private_key",
            "credential", "service_account_json",
        ]
        .iter()
        .any(|p| k.contains(p))
}

/// `scheme://user:password@host…` — a URL that carries a password.
pub(crate) fn url_has_password(s: &str) -> bool {
    let Some((_, rest)) = s.split_once("://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.rsplit_once('@').is_some_and(|(userinfo, _)| userinfo.contains(':'))
}

fn is_secret_query_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["token", "key", "secret", "password", "sig", "auth"].iter().any(|p| n.contains(p))
}

/// A URL whose query string carries a credential-named parameter.
pub(crate) fn url_has_secret_query(s: &str) -> bool {
    if !s.contains("://") {
        return false;
    }
    let Some((_, q)) = s.split_once('?') else { return false };
    let q = q.split('#').next().unwrap_or("");
    q.split('&').any(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        !v.is_empty() && is_secret_query_name(k)
    })
}

/// Display form of a URL: userinfo and credential-named query values
/// replaced by the mask. Not reversible — for read-only views.
pub(crate) fn mask_url_for_display(s: &str) -> String {
    let Some((scheme, rest)) = s.split_once("://") else { return s.to_string() };
    let (before_frag, frag) = match rest.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (rest, None),
    };
    let (main, query) = match before_frag.split_once('?') {
        Some((m, q)) => (m, Some(q)),
        None => (before_frag, None),
    };
    let (authority, path) = match main.find('/') {
        Some(i) => (&main[..i], &main[i..]),
        None => (main, ""),
    };
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) => format!("{RAW_SECRET_MASK}@{host}"),
        None => authority.to_string(),
    };
    let mut out = format!("{scheme}://{authority}{path}");
    if let Some(q) = query {
        let parts: Vec<String> = q
            .split('&')
            .map(|kv| match kv.split_once('=') {
                Some((k, v)) if !v.is_empty() && is_secret_query_name(k) => format!("{k}={RAW_SECRET_MASK}"),
                _ => kv.to_string(),
            })
            .collect();
        out.push('?');
        out.push_str(&parts.join("&"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() { key.to_string() } else { format!("{path}.{key}") }
}

/// Identity of an array-of-tables entry: `id=…` / `name=…`, if present.
fn table_identity(t: &dyn toml_edit::TableLike) -> Option<String> {
    ["id", "name"]
        .iter()
        .find_map(|k| t.get(k).and_then(|i| i.as_str()).map(|v| format!("{k}={v}")))
}

fn masked_string(old: &EditValue) -> EditValue {
    let mut v = EditValue::from(RAW_SECRET_MASK);
    *v.decor_mut() = old.decor().clone();
    v
}

// ── Masking ─────────────────────────────────────────────────────────────────

fn mask_value(v: &mut EditValue, key: &str, path: &str, force: bool, masked: &mut Vec<String>) {
    let secret = force || is_secret_key(key);
    match v {
        EditValue::String(s) => {
            let text = s.value().clone();
            if !text.is_empty() && (secret || url_has_password(&text) || url_has_secret_query(&text)) {
                *v = masked_string(v);
                masked.push(path.to_string());
            }
        }
        EditValue::Array(arr) => {
            for (i, e) in arr.iter_mut().enumerate() {
                mask_value(e, key, &format!("{path}[{i}]"), secret, masked);
            }
        }
        EditValue::InlineTable(t) => {
            let container = secret || SECRET_CONTAINERS.contains(&key);
            for (k, e) in t.iter_mut() {
                let k = k.get().to_string();
                mask_value(e, &k, &join(path, &k), container, masked);
            }
        }
        _ => {}
    }
}

fn mask_table(t: &mut EditTable, path: &str, force: bool, masked: &mut Vec<String>) {
    for (k, item) in t.iter_mut() {
        let k = k.get().to_string();
        mask_item(item, &k, &join(path, &k), force, masked);
    }
}

fn mask_item(item: &mut Item, key: &str, path: &str, force: bool, masked: &mut Vec<String>) {
    // Table names are not judged by `is_secret_key` (`[secret_manager]`
    // would otherwise hide its addresses); each key inside is judged itself.
    let container = force || SECRET_CONTAINERS.contains(&key);
    match item {
        Item::Value(v) => mask_value(v, key, path, force, masked),
        Item::Table(t) => mask_table(t, path, container, masked),
        Item::ArrayOfTables(a) => {
            for (i, t) in a.iter_mut().enumerate() {
                let seg = table_identity(t).unwrap_or_else(|| i.to_string());
                mask_table(t, &format!("{path}[{seg}]"), container, masked);
            }
        }
        Item::None => {}
    }
}

/// Mask `text` for display. Returns the masked text and the masked paths.
pub(crate) fn mask_raw_toml(text: &str) -> Result<(String, Vec<String>, Vec<String>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| parse_error(text, &e))?;
    let mut hidden = Vec::new();
    for s in HIDDEN_SECTIONS {
        if doc.remove(s).is_some() {
            hidden.push((*s).to_string());
        }
    }
    let mut masked = Vec::new();
    mask_table(doc.as_table_mut(), "", false, &mut masked);
    Ok((doc.to_string(), masked, hidden))
}

// ── Restore ─────────────────────────────────────────────────────────────────

/// Keys naming where a secret in the same table is sent. A kept («set»)
/// secret is refused when one of these changed in the same edit — otherwise
/// the stored secret would go to a host the editor just chose.
pub(crate) fn is_destination_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(k.as_str(), "url" | "host" | "addr" | "base_url" | "endpoint" | "server" | "api_base" | "hostname")
        || k.ends_with("_url")
        || k.ends_with("_addr")
        || k.ends_with("_host")
        || k.ends_with("_endpoint")
}

/// What a restore pass learned: every secret value it put back (so error
/// messages can be scrubbed of them).
#[derive(Default)]
pub(crate) struct RestoreCtx {
    pub restored: Vec<String>,
}

impl RestoreCtx {
    /// Replace every restored secret in `msg` with the mask.
    pub(crate) fn scrub(&self, msg: &str) -> String {
        let mut out = msg.to_string();
        for s in &self.restored {
            if s.len() >= 4 {
                out = out.replace(s.as_str(), RAW_SECRET_MASK);
            }
        }
        out
    }
}

fn plain(item: Option<&Item>) -> Option<String> {
    item.and_then(|i| i.as_value()).map(|v| {
        let mut v = v.clone();
        v.decor_mut().clear();
        v.to_string()
    })
}

/// The first destination key whose value differs between the new and the
/// stored table (`None` when every destination key is unchanged).
fn changed_destination(new: &dyn toml_edit::TableLike, old: Option<&dyn toml_edit::TableLike>) -> Option<String> {
    let mut keys: Vec<String> = new.iter().map(|(k, _)| k.to_string()).collect();
    if let Some(o) = old {
        keys.extend(o.iter().map(|(k, _)| k.to_string()));
    }
    keys.into_iter().filter(|k| is_destination_key(k)).find(|k| {
        // A masked destination (a URL carrying a password) is itself being
        // restored, not changed.
        if new.get(k).and_then(|i| i.as_str()) == Some(RAW_SECRET_MASK) {
            return false;
        }
        let n = plain(new.get(k));
        let o = plain(old.and_then(|o| o.get(k)));
        // Clearing the destination sends nothing anywhere.
        n.is_some() && n != o
    })
}

fn restore_value(
    v: &mut EditValue,
    old: Option<&Item>,
    path: &str,
    dest_changed: Option<&str>,
    ctx: &mut RestoreCtx,
) -> Result<(), String> {
    match v {
        EditValue::String(s) if s.value() == RAW_SECRET_MASK => {
            if let Some(dest) = dest_changed {
                return Err(format!(
                    "`{path}` keeps its stored secret («set») but `{dest}` changed in the same edit — re-enter the secret for the new destination"
                ));
            }
            match old.and_then(|o| o.as_value()) {
                Some(prev @ EditValue::String(ps)) => {
                    ctx.restored.push(ps.value().clone());
                    let decor = v.decor().clone();
                    *v = prev.clone();
                    *v.decor_mut() = decor;
                    Ok(())
                }
                _ => Err(format!(
                    "`{path}` is «set» but nothing is stored there to keep — type the real value"
                )),
            }
        }
        EditValue::Array(arr) => {
            let old_arr = old.and_then(|o| o.as_array());
            for (i, e) in arr.iter_mut().enumerate() {
                // Tables inside an inline array have no identity: never
                // restore a secret into one by position.
                let prev = if matches!(e, EditValue::InlineTable(_)) {
                    None
                } else {
                    old_arr.and_then(|a| a.get(i)).map(|x| Item::Value(x.clone()))
                };
                restore_value(e, prev.as_ref(), &format!("{path}[{i}]"), dest_changed, ctx)?;
            }
            Ok(())
        }
        EditValue::InlineTable(t) => {
            let old_t = old.and_then(|o| o.as_table_like());
            let own = changed_destination(t, old_t);
            let dest = dest_changed.map(str::to_string).or(own);
            for (k, e) in t.iter_mut() {
                let k = k.get().to_string();
                restore_value(e, old_t.and_then(|ot| ot.get(&k)), &join(path, &k), dest.as_deref(), ctx)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn restore_table(
    t: &mut EditTable,
    old: Option<&dyn toml_edit::TableLike>,
    path: &str,
    dest_changed: Option<&str>,
    ctx: &mut RestoreCtx,
) -> Result<(), String> {
    let own = changed_destination(t, old);
    let dest = dest_changed.map(str::to_string).or(own);
    for (k, item) in t.iter_mut() {
        let k = k.get().to_string();
        restore_item(item, old.and_then(|o| o.get(&k)), &join(path, &k), dest.as_deref(), ctx)?;
    }
    Ok(())
}

fn restore_item(
    item: &mut Item,
    old: Option<&Item>,
    path: &str,
    dest_changed: Option<&str>,
    ctx: &mut RestoreCtx,
) -> Result<(), String> {
    match item {
        Item::Value(v) => restore_value(v, old, path, dest_changed, ctx),
        Item::Table(t) => restore_table(t, old.and_then(|o| o.as_table_like()), path, dest_changed, ctx),
        Item::ArrayOfTables(a) => {
            let old_arr = old.and_then(|o| o.as_array_of_tables());
            let mut seen = std::collections::HashSet::new();
            for t in a.iter() {
                if let Some(id) = table_identity(t)
                    && !seen.insert(id.clone())
                {
                    return Err(format!("`{path}` has two entries with {id}"));
                }
            }
            for (i, t) in a.iter_mut().enumerate() {
                let ident = table_identity(t);
                // Entries are matched by id/name only — never by position.
                let prev = match (&ident, old_arr) {
                    (Some(id), Some(oa)) => {
                        let mut hits = oa.iter().filter(|ot| table_identity(*ot).as_deref() == Some(id.as_str()));
                        let first = hits.next();
                        if hits.next().is_some() {
                            return Err(format!("the stored `{path}` has two entries with {id}; fix it by re-entering their secrets"));
                        }
                        first
                    }
                    _ => None,
                };
                let seg = ident.clone().unwrap_or_else(|| i.to_string());
                restore_table(t, prev.map(|p| p as &dyn toml_edit::TableLike), &format!("{path}[{seg}]"), dest_changed, ctx)
                    .map_err(|e| {
                        if ident.is_none() && e.contains("nothing is stored") {
                            format!("`{path}[{i}]` has no `id` or `name`, so a «set» value cannot be matched to a stored one — type the real value")
                        } else {
                            e
                        }
                    })?;
            }
            Ok(())
        }
        Item::None => Ok(()),
    }
}

/// Turn the submitted (masked) text back into the text to write: placeholders
/// take their stored values and hidden sections come back from disk.
#[cfg(test)]
pub(crate) fn restore_raw_toml(submitted: &str, stored: &str) -> Result<String, String> {
    restore_raw_toml_ctx(submitted, stored, &mut RestoreCtx::default())
}

pub(crate) fn restore_raw_toml_ctx(submitted: &str, stored: &str, ctx: &mut RestoreCtx) -> Result<String, String> {
    let mut doc: DocumentMut = submitted.parse().map_err(|e: toml_edit::TomlError| parse_error(submitted, &e))?;
    let old: DocumentMut = if stored.trim().is_empty() {
        DocumentMut::new()
    } else {
        stored.parse().map_err(|e: toml_edit::TomlError| {
            // Line/column only: the stored text holds real secrets.
            let p = parse_error(stored, &e);
            format!("the stored file does not parse ({p}) — fix it from the terminal")
        })?
    };
    for s in HIDDEN_SECTIONS {
        if doc.get(s).is_some() {
            if *s == "skill_trust" {
                return Err("請到「AI 團隊」頁的「自家技能來源」變更自動放行清單。".into());
            }
            return Err(format!("[{s}] is managed on its own page and cannot be edited here"));
        }
    }
    restore_table(doc.as_table_mut(), Some(old.as_table() as &dyn toml_edit::TableLike), "", None, ctx)?;
    for s in HIDDEN_SECTIONS {
        if let Some(item) = old.get(s) {
            doc.insert(s, item.clone());
        }
    }
    Ok(doc.to_string())
}

/// `TOML parse error at line L, column C: …`.
fn parse_error(text: &str, e: &toml_edit::TomlError) -> String {
    let (line, col) = e
        .span()
        .map(|span| {
            let before = &text[..span.start.min(text.len())];
            let line = before.matches('\n').count() + 1;
            let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            (line, col)
        })
        .unwrap_or((0, 0));
    format!("TOML parse error at line {line}, column {col}: {}", e.message())
}

/// Credential replacement belongs to the gateway-owned credential RPC. Check
/// the submitted representation before restoring masks, so even a ciphertext
/// copied from elsewhere cannot be injected through the raw editor.
fn prepare_google_stt_credential_edit(submitted: &str) -> Result<String, String> {
    let mut doc: DocumentMut = submitted.parse().map_err(|e: toml_edit::TomlError| {
        // Preserve useful locations without echoing secret-bearing input.
        let offset = e.span().map_or(0, |span| span.start.min(submitted.len()));
        let before = &submitted[..offset];
        format!("Invalid config TOML at line {}, column {}",
            before.matches('\n').count() + 1,
            before.rsplit('\n').next().map_or(1, |line| line.chars().count() + 1))
    })?;
    if let Some(section) = doc.get_mut("transcription_credentials") {
        let section = section.as_table_like_mut()
            .ok_or("[transcription_credentials] must be a table")?;
        for key in ["google_stt_key", "google_stt_key_enc"] {
            let Some(value) = section.get(key) else { continue };
            match value.as_str() {
                Some(RAW_SECRET_MASK) => {}
                Some("") => { section.remove(key); }
                _ => return Err("Google STT credentials can only be kept masked or cleared here; use Meeting transcription settings to replace them".into()),
            }
        }
    }
    Ok(doc.to_string())
}

/// Clearing an old plaintext value must not copy it into a new backup.
/// Existing backups are left untouched; this only sanitizes the new backup.
fn google_stt_safe_backup(stored: &str) -> Result<String, String> {
    let mut doc: DocumentMut = stored.parse()
        .map_err(|_| "The stored config does not parse".to_string())?;
    if let Some(section) = doc.get_mut("transcription_credentials").and_then(Item::as_table_like_mut) {
        if section.remove("google_stt_key").is_some() {
            return Ok(doc.to_string());
        }
    }
    Ok(stored.to_string())
}

/// An agent's `[permissions]` edited here is an operator decision: add the
/// v1.68 marker so the boot migration never resets it.
fn mark_permissions_if_edited(new_text: &str, stored: &str) -> Result<String, String> {
    let mut doc: DocumentMut = new_text.parse().map_err(|e: toml_edit::TomlError| parse_error(new_text, &e))?;
    let old_perms = stored
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("permissions").cloned());
    let new_perms = new_text.parse::<toml::Table>().ok().and_then(|t| t.get("permissions").cloned());
    let key = super::agents_update_v168::PERMISSIONS_MARKER_KEY;
    if new_perms.is_some() && new_perms != old_perms {
        if let Some(p) = doc.get_mut("permissions").and_then(|i| i.as_table_like_mut())
            && !p.contains_key(key)
        {
            p.insert(key, toml_edit::value(super::agents_update_v168::PERMISSIONS_MARKER_VALUE));
        }
    }
    Ok(doc.to_string())
}

// ── Typed validation ────────────────────────────────────────────────────────

/// Validate a `config.toml` with the section validators the gateway itself
/// applies when it reads each section.
pub(crate) fn validate_config_table(table: &toml::Table) -> Result<(), String> {
    duduclaw_agent::account_rotator::configured_timezone(table)?;
    if let Some(approval) = table.get("approval") {
        let approval = approval.as_table().ok_or("[approval] must be a table")?;
        if let Some(value) = approval.get("external_url") {
            let raw = value.as_str().ok_or("approval.external_url must be a string")?;
            if !raw.trim().is_empty() && crate::deep_link::valid_external_approval_base(raw).is_none() {
                return Err(crate::deep_link::INVALID_EXTERNAL_APPROVAL_BASE.into());
            }
        }
    }
    if let Some(security) = table.get("security") {
        let security = security.as_table().ok_or("[security] must be a table")?;
        if security.get("mail_requester_approval").is_some_and(|v| !v.is_bool()) {
            return Err("security.mail_requester_approval must be a boolean".into());
        }
    }
    if let Some(people)=table.get("people") {
        let people=people.as_table().ok_or("[people] must be a table")?;
        if people.get("manager_team_history").is_some_and(|v|!v.is_bool()) {return Err("people.manager_team_history must be a boolean".into());}
        if people.get("bound_history_privacy").is_some_and(|v|!v.is_bool()) {return Err("people.bound_history_privacy must be a boolean".into());}
    }
    for (section, key) in [("thinking", "persist"), ("people", "own_channel_history"), ("people", "member_threads"),
        ("dashboard", "task_webchat_writeback")] {
        if let Some(value) = table.get(section) {
            let values = value.as_table().ok_or_else(|| format!("[{section}] must be a table"))?;
            if values.get(key).is_some_and(|v| !v.is_bool()) {
                return Err(format!("{section}.{key} must be a boolean"));
            }
        }
    }
    // RM-173: conversation retention. The reader treats an invalid purge value
    // as "never purge"; refuse it here so the editor never saves a silent no-op.
    crate::session_retention::validate_table(table)?;
    if let Some(office) = table.get("office") {
        let office = office.as_table().ok_or("[office] must be a table")?;
        if let Some(sweep) = office.get("undeclared_file_sweep") {
            let sweep = sweep.as_table().ok_or("[office.undeclared_file_sweep] must be a table")?;
            for (channel, value) in sweep {
                if !crate::channel_capabilities::supports(channel, crate::channel_capabilities::Capability::FileUpload) {
                    return Err(format!(
                        "[office.undeclared_file_sweep] {channel} does not support automatic delivery of undeclared files. Google Chat Drive links require an explicit 📎DELIVER: declaration."
                    ));
                }
                if !value.is_bool() {
                    return Err(format!("[office.undeclared_file_sweep] {channel} must be a boolean"));
                }
            }
        }
    }
    crate::task_sandbox::settings::parse(table).map_err(|e| format!("[container.sandbox]: {e}"))?;
    if table.contains_key("computer_use") {
        crate::computer_use_image::parse(table).map_err(|e| format!("[computer_use]: {e}"))?;
    }
    if let Some(tick) = table.get("tick") {
        let tick = tick.as_table().ok_or("[tick] must be a table")?;
        if let Some(sources) = tick.get("sources") {
            let arr = sources.as_array().ok_or("[[tick.sources]] must be an array of tables")?;
            let mut ids = std::collections::HashSet::new();
            for entry in arr {
                let entry = entry.as_table().ok_or("[[tick.sources]] entries must be tables")?;
                let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                if !ids.insert(id.to_string()) {
                    return Err(format!("[[tick.sources]] duplicate id `{id}`"));
                }
                super::tick_sources_rpc::validate_source_entry(entry, tick)
                    .map_err(|e| format!("[[tick.sources]] `{id}`: {e}"))?;
            }
        }
    }
    if let Some(team) = table.get("team") {
        team.clone()
            .try_into::<duduclaw_core::types::TeamConfig>()
            .map_err(|e| format!("[team]: {}", e.message()))?;
    }
    if let Some(t) = table.get("takeover") {
        t.clone()
            .try_into::<duduclaw_core::takeover_state::TakeoverConfig>()
            .map_err(|e| format!("[takeover]: {}", e.message()))?;
    }
    if let Some(r) = table.get("redaction") {
        r.clone()
            .try_into::<duduclaw_redaction::RedactionConfig>()
            .map_err(|e| format!("[redaction]: {}", e.message()))?;
    }
    if let Some(sm) = table.get("secret_manager") {
        sm.clone()
            .try_into::<duduclaw_security::secret_manager::SecretManagerConfig>()
            .map_err(|e| format!("[secret_manager]: {}", e.message()))?;
    }
    // `LivechatConfig::from_toml` falls back to the default (disabled) for a
    // section that does not deserialize, so a raw-editor typo would silently
    // switch the Live Chat bridge off. Refuse it here with the same limits the
    // dashboard settings page enforces.
    if let Some(lc) = table.get(duduclaw_odoo::livechat::SECTION) {
        let cfg = lc
            .clone()
            .try_into::<duduclaw_odoo::livechat::LivechatConfig>()
            .map_err(|e| format!("[odoo_livechat]: {}", e.message()))?;
        cfg.validate().map_err(|e| format!("[odoo_livechat]: {e}"))?;
    }
    let db = duduclaw_db::parse_db_sources(table);
    if let Some(err) = db.errors.first() {
        return Err(format!("[db_sources.{}]: {}", err.name, err.message));
    }
    // RM-039: the gate falls back to the defaults on an invalid section (fail
    // closed), so a typo would silently re-enable categories the admin
    // unticked — refuse it at write time instead.
    if table.contains_key(crate::memory_privacy::SECTION) {
        crate::memory_privacy::MemoryPrivacyConfig::from_table(table)?;
    }
    Ok(())
}

fn patch_undeclared_file_sweep(stored: &str, patch: &Value) -> Result<String, String> {
    let channel = patch.get("channel").and_then(Value::as_str).ok_or("Expected a channel name")?;
    let enabled = patch.get("enabled").and_then(Value::as_bool).ok_or("Expected a boolean sweep setting")?;
    if !crate::channel_capabilities::supports(channel, crate::channel_capabilities::Capability::FileUpload) {
        return Err(format!("{channel} does not support automatic delivery of undeclared files. Google Chat Drive links require an explicit 📎DELIVER: declaration."));
    }
    let (masked, _, _) = mask_raw_toml(stored)?;
    let mut table: toml::Table = masked.parse().map_err(|_: toml::de::Error| "The config does not parse")?;
    super::config_commit::table_at_mut(&mut table, &["office", "undeclared_file_sweep"])?
        .insert(channel.to_owned(), toml::Value::Boolean(enabled));
    super::config_commit::render_preserving(&masked, &table)
}

/// ` (line L, column C)` for a toml deserialisation error, or "".
fn de_location(text: &str, e: &toml::de::Error) -> String {
    e.span()
        .map(|span| {
            let before = &text[..span.start.min(text.len())];
            format!(
                " (line {}, column {})",
                before.matches('\n').count() + 1,
                before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1
            )
        })
        .unwrap_or_default()
}

/// Validate `text` as the given file kind. Returns the parsed table.
#[cfg(test)]
pub(crate) fn validate_raw(file: &RawFile, text: &str) -> Result<toml::Table, String> {
    validate_raw_with_stored(file, text, None)
}

fn validate_raw_with_stored(file: &RawFile, text: &str, stored: Option<&toml::Table>) -> Result<toml::Table, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        let (line, col) = e
            .span()
            .map(|span| {
                let before = &text[..span.start.min(text.len())];
                (
                    before.matches('\n').count() + 1,
                    before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1,
                )
            })
            .unwrap_or((0, 0));
        format!("TOML parse error at line {line}, column {col}: {}", e.message())
    })?;
    match file {
        RawFile::Config => {
            super::org_chart_settings_rpc::refuse_scope_change(
                stored.unwrap_or(&toml::Table::new()), &table)?;
            super::redaction_consistency_rpc::refuse_raw_change(
                stored.unwrap_or(&toml::Table::new()), &table)?;
            crate::approval::confirm_policy::refuse_subtable_change(
                stored.unwrap_or(&toml::Table::new()), &table)?;
            super::standing_send_rpc::refuse_subtable_change(
                stored.unwrap_or(&toml::Table::new()), &table)?;
            super::self_create_admin_rpc::refuse_settings_change(
                stored.unwrap_or(&toml::Table::new()), &table)?;
            super::chat_admin_settings_rpc::refuse_subtable_change(
                stored.unwrap_or(&toml::Table::new()), &table)?;
            super::config_schema::check_config_types_with_stored(text, &table, stored)?;
            validate_config_table(&table)?;
            duduclaw_inference::transcription::config::TranscriptionConfig::from_toml(text)?;
            if let Some(credentials) = table.get("transcription_credentials") {
                let credentials = credentials.as_table().ok_or("[transcription_credentials] must be a table")?;
                if credentials.contains_key("google_stt_key") {
                    return Err("Plaintext Google STT credentials cannot be saved; clear the field and use Meeting transcription settings".into());
                }
            }
        }
        RawFile::Inference => {
            let cfg: duduclaw_inference::config::InferenceConfig = toml::Value::Table(table.clone())
                .try_into()
                .map_err(|e| format!("inference.toml does not match the inference config: {}", e.message()))?;
            cfg.validate().map_err(|e| e.to_string())?;
        }
        RawFile::Agent(_) => {
            // `e.message()` + location only: the error's Display quotes the
            // offending source line, which may hold a restored secret.
            toml::from_str::<duduclaw_core::types::AgentConfig>(text).map_err(|e| {
                format!(
                    "agent.toml does not match the employee config{}: {}",
                    de_location(text, &e),
                    e.message()
                )
            })?;
        }
    }
    Ok(table)
}

/// Keys that name a command, a binary or an outbound path. Changing any of
/// them is audited as `config_protected_key_changed`. Operator executables
/// and the gateway-owned registry marker cannot be changed in the raw editor.
const RAW_REFUSED_KEYS: &[&str] = &[
    "dispatch.judge_command", "evolution.eval_binary", "company_tools.registry_initialized",
];
const RAW_CONFIG_SENSITIVE_KEYS: &[&str] = &[
    "approval.external_url",
    "knowledge.owner_self_add",
    "people.manager_team_history",
    "people.bound_history_privacy",
    "people.own_channel_history",
    "people.member_threads",
    "thinking.persist",
    "dashboard.task_webchat_writeback",
    // RM-173: conversation retention (purge deletes content irreversibly).
    "sessions.archive_after_days",
    "sessions.purge_after_days",
    "container.sandbox.when_unavailable",
    "container.sandbox.script_when_unavailable",
    "tick.allow_command_sources",
    "voice.stt_command",
];
const RAW_INFERENCE_SENSITIVE_KEYS: &[&str] = &[
    "llamafile.dir",
    "llamafile.default_file",
    "llamafile.extra_args",
    "llamafile.host",
    "router.ucci_observations",
    "voice.tts_command",
];

/// `(key, before, after)` for every sensitive key that changed; `Err` for a
/// change to a key the raw editor may not touch.
pub(crate) fn sensitive_key_changes(
    file: &RawFile,
    before: &toml::Table,
    after: &toml::Table,
) -> Result<Vec<(String, Value, Value)>, String> {
    use super::config_commit::toml_at_json;
    let mut out = Vec::new();
    let mut check = |key: &str, out: &mut Vec<(String, Value, Value)>| {
        let (b, a) = (toml_at_json(before, key), toml_at_json(after, key));
        if b != a {
            let (b, a) = if key == "approval.external_url" {
                (crate::deep_link::external_approval_audit_value(&b), crate::deep_link::external_approval_audit_value(&a))
            } else {
                (b, a)
            };
            out.push((key.to_string(), b, a));
        }
    };
    match file {
        RawFile::Config => {
            for key in RAW_REFUSED_KEYS {
                if toml_at_json(before, key) != toml_at_json(after, key) {
                    if *key == "company_tools.registry_initialized" {
                        return Err("公司工具初始化標記由系統管理，不能從原始設定編輯器修改。".into());
                    }
                    return Err(format!(
                        "`{key}` names an executable and can only be changed from the operator terminal (edit config.toml directly)"
                    ));
                }
            }
            for key in RAW_CONFIG_SENSITIVE_KEYS {
                check(key, &mut out);
            }
            // Tick `command` argv, matched by source id.
            let commands = |t: &toml::Table| -> std::collections::BTreeMap<String, Value> {
                super::config_commit::toml_at(t, "tick.sources")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| e.as_table())
                            .filter_map(|e| {
                                let id = e.get("id")?.as_str()?.to_string();
                                let cmd = e.get("command").and_then(|c| serde_json::to_value(c).ok())?;
                                Some((id, cmd))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let (bc, ac) = (commands(before), commands(after));
            let mut ids: Vec<&String> = bc.keys().chain(ac.keys()).collect();
            ids.sort();
            ids.dedup();
            for id in ids {
                let (b, a) = (bc.get(id).cloned().unwrap_or(Value::Null), ac.get(id).cloned().unwrap_or(Value::Null));
                if b != a {
                    out.push((format!("tick.sources[{id}].command"), b, a));
                }
            }
        }
        RawFile::Inference => {
            for key in RAW_INFERENCE_SENSITIVE_KEYS {
                check(key, &mut out);
            }
        }
        RawFile::Agent(_) => {}
    }
    Ok(out)
}

/// Top-level sections whose content differs.
pub(crate) fn changed_sections(before: &toml::Table, after: &toml::Table) -> Vec<String> {
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().filter(|k| before.get(*k) != after.get(*k)).cloned().collect()
}

/// The cloud-embedding disclosure record is written only by the disclosure
/// dialog (`knowledge.embedding.select` with `acknowledge_disclosure`), so it
/// always names who agreed to which vendor and host. The raw editor may
/// remove it (that only narrows: cloud embedding stops), never add or
/// change it.
pub(crate) const DISCLOSURE_ACK_PATH: &str = "knowledge.embedding.cloud_disclosure_ack";

pub(crate) fn refuse_disclosure_ack_edit(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    let new = super::config_commit::toml_at(after, DISCLOSURE_ACK_PATH);
    if new.is_some() && new != super::config_commit::toml_at(before, DISCLOSURE_ACK_PATH) {
        return Err(
            "[knowledge.embedding] cloud_disclosure_ack cannot be edited here; choose the cloud provider in Settings → Knowledge base search, which records the acknowledgement"
                .to_string(),
        );
    }
    Ok(())
}

/// Drive write consent is issued only by the dedicated Admin dialog.
/// Removing the complete section is the only permitted raw edit.
pub(crate) fn refuse_drive_write_edit(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    // Table-only lookup cannot inspect consent hidden in arrays or other shapes.
    if after.get("google").is_some_and(|google| !google.is_table())
        && after.get("google") != before.get("google")
    {
        return Err("設定中的 google 區段格式不正確，沒有變更設定。".into());
    }
    let new = super::config_commit::toml_at(after, "google.drive_write");
    if new.is_some() && new != super::config_commit::toml_at(before, "google.drive_write") {
        return Err("請到 Google 整合設定頁調整雲端硬碟寫入權限。".into());
    }
    Ok(())
}

const MEMBER_KEY_WIDENING_REFUSED: &str = "本人金鑰的開放範圍只能在「外部系統存取」頁確認風險後變更。";

/// Generic writers may only narrow the creation policy, never produce consent.
pub(crate) fn refuse_member_key_widening_edit(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    use super::config_commit::toml_at;
    if after.get("member_api_keys").is_some_and(|value| !value.is_table())
        && after.get("member_api_keys") != before.get("member_api_keys") {
        return Err(MEMBER_KEY_WIDENING_REFUSED.into());
    }
    if toml_at(after, "member_api_keys.allow_conversation_content").and_then(toml::Value::as_bool) == Some(true)
        && toml_at(before, "member_api_keys.allow_conversation_content").and_then(toml::Value::as_bool) != Some(true) {
        return Err(MEMBER_KEY_WIDENING_REFUSED.into());
    }
    let new = match toml_at(after, "member_api_keys.allow_mcp_scopes") {
        None => return Ok(()), // Removing the key/section is always narrowing.
        Some(toml::Value::Array(values)) => values.iter().map(|value|
            value.as_str().ok_or_else(|| MEMBER_KEY_WIDENING_REFUSED.to_owned())).collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(MEMBER_KEY_WIDENING_REFUSED.into()),
    };
    // An invalid old list grants nothing; replacing it with an empty list is safe.
    let old = toml_at(before, "member_api_keys.allow_mcp_scopes").and_then(toml::Value::as_array)
        .and_then(|values| values.iter().map(toml::Value::as_str).collect::<Option<Vec<_>>>())
        .unwrap_or_default();
    if new.iter().any(|scope| !old.contains(scope)) { return Err(MEMBER_KEY_WIDENING_REFUSED.into()); }
    Ok(())
}

const ODOO_WIDENING_REFUSED: &str = "這項 Odoo 權限設定只能在 Odoo 設定頁確認風險後變更。";
const ODOO_AGENT_WIDENING_REFUSED: &str = "這位 AI 員工的 Odoo 權限只能在該 AI 員工的編輯頁確認風險後變更。";

/// Compare raw acknowledgements (never normalized policy) and effective refusals.
/// Missing refusal lists inherit the defaults, including on section removal.
pub(crate) fn refuse_odoo_widening_edit(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    use super::config_commit::toml_at;
    for table in [before, after] {
        for section in ["odoo_access", "odoo"] {
            if table.get(section).is_some_and(|value| !value.is_table()) {
                return Err(ODOO_WIDENING_REFUSED.into());
            }
        }
    }
    let mode = toml_at(after, "odoo_access.permission_mode");
    let ack = toml_at(after, "odoo_access.permission_mode_ack");
    if (mode.and_then(toml::Value::as_str) == Some("follow_odoo_account")
        && mode != toml_at(before, "odoo_access.permission_mode"))
        || (ack.is_some() && ack != toml_at(before, "odoo_access.permission_mode_ack"))
        || (toml_at(after, "odoo.member_credentials").and_then(toml::Value::as_bool) == Some(true)
            && toml_at(before, "odoo.member_credentials").and_then(toml::Value::as_bool) != Some(true))
    {
        return Err(ODOO_WIDENING_REFUSED.into());
    }
    fn refusals(table: &toml::Table) -> Result<Vec<&str>, String> {
        match super::config_commit::toml_at(table, "odoo_access.always_refuse") {
            None => Ok(duduclaw_odoo::access_policy::DEFAULT_ALWAYS_REFUSE.to_vec()),
            Some(toml::Value::Array(values)) => values.iter().map(|value|
                value.as_str().ok_or_else(|| ODOO_WIDENING_REFUSED.to_owned())).collect(),
            Some(_) => Err(ODOO_WIDENING_REFUSED.into()),
        }
    }
    let old = refusals(before)?;
    let new = refusals(after)?;
    if old.iter().any(|entry| !new.contains(entry)) {
        return Err(ODOO_WIDENING_REFUSED.into());
    }
    Ok(())
}

/// Generic agent raw/profile writers always refuse widening. Only the dedicated
/// `odoo.agent_access_set` profile adapter can change these two keys after live
/// Admin verification, risk acknowledgement and write-ahead audit.
pub(crate) fn refuse_odoo_agent_widening_edit(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    use super::config_commit::toml_at;
    use duduclaw_odoo::access_policy::PermissionOverride;
    for table in [before, after] {
        if table.get("odoo").is_some_and(|value| !value.is_table()) {
            return Err(ODOO_AGENT_WIDENING_REFUSED.into());
        }
    }
    let override_mode = |table: &toml::Table| -> Result<PermissionOverride, String> {
        let value = toml_at(table, "odoo.permission_override");
        if value.is_some_and(|value| !value.is_str()) {
            return Err(ODOO_AGENT_WIDENING_REFUSED.into());
        }
        Ok(PermissionOverride::from_config(value.and_then(toml::Value::as_str)))
    };
    if (toml_at(after, "odoo.act_as_requester").and_then(toml::Value::as_bool) == Some(true)
        && toml_at(before, "odoo.act_as_requester").and_then(toml::Value::as_bool) != Some(true))
        || (override_mode(after)?.restriction_rank() < override_mode(before)?.restriction_rank())
    {
        return Err(ODOO_AGENT_WIDENING_REFUSED.into());
    }
    Ok(())
}

/// Reject widening params even when a generic RPC would otherwise ignore them.
/// Project only protected keys; nested and dotted spellings share the same guard.
pub(crate) fn refuse_odoo_widening_params(home: &Path, params: &Value) -> Result<(), String> {
    const KEYS: &[&str] = &["odoo_access.permission_mode", "odoo_access.permission_mode_ack",
        "odoo_access.always_refuse", "odoo.member_credentials"];
    fn collect<'a>(value: &'a Value, path: &str, edits: &mut Vec<(String, &'a Value)>) {
        let related = |key: &str, prefix: &str| key == prefix
            || key.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'));
        if !path.is_empty() && !KEYS.iter().any(|key| related(key, path) || related(path, key)) {
            return;
        }
        if !path.is_empty() && (KEYS.contains(&path) || !value.is_object()) {
            edits.push((path.to_owned(), value));
        } else if let Some(object) = value.as_object() {
            for (key, value) in object {
                let next = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                collect(value, &next, edits);
            }
        }
    }
    let mut edits = Vec::new();
    collect(params, "", &mut edits);
    if edits.is_empty() { return Ok(()); }
    let raw = super::config_commit::read_text_or_empty(&home.join("config.toml"))
        .map_err(|_| ODOO_WIDENING_REFUSED.to_owned())?;
    let before: toml::Table = raw.parse().map_err(|_| ODOO_WIDENING_REFUSED.to_owned())?;
    let mut after = before.clone();
    for (path, value) in edits {
        let mut parts: Vec<_> = path.split('.').collect();
        let key = parts.pop().ok_or(ODOO_WIDENING_REFUSED)?;
        let section = super::config_commit::table_at_mut(&mut after, &parts)
            .map_err(|_| ODOO_WIDENING_REFUSED.to_owned())?;
        if value.is_null() {
            section.remove(key);
        } else {
            section.insert(key.into(), toml::Value::try_from(value)
                .map_err(|_| ODOO_WIDENING_REFUSED.to_owned())?);
        }
    }
    refuse_odoo_widening_edit(&before, &after)
}

/// Reject nested and dotted policy widening even if the generic writer ignores it.
pub(crate) fn refuse_member_key_widening_params(home: &Path, params: &Value) -> Result<(), String> {
    const KEYS: &[&str] = &["member_api_keys.allow_conversation_content", "member_api_keys.allow_mcp_scopes"];
    fn collect<'a>(value: &'a Value, path: &str, edits: &mut Vec<(String, &'a Value)>) {
        let related = |key: &str, prefix: &str| key == prefix
            || key.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'));
        if !path.is_empty() && !KEYS.iter().any(|key| related(key, path) || related(path, key)) {
            return;
        }
        if !path.is_empty() && (KEYS.contains(&path) || !value.is_object()) {
            edits.push((path.to_owned(), value));
        } else if let Some(object) = value.as_object() {
            for (key, value) in object {
                let next = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                collect(value, &next, edits);
            }
        }
    }
    let mut edits = Vec::new();
    collect(params, "", &mut edits);
    if edits.is_empty() { return Ok(()); }
    let raw = std::fs::read_to_string(home.join("config.toml"))
        .map_err(|_| MEMBER_KEY_WIDENING_REFUSED.to_owned())?;
    let before: toml::Table = raw.parse().map_err(|_| MEMBER_KEY_WIDENING_REFUSED.to_owned())?;
    let mut after = before.clone();
    for (path, value) in edits {
        let mut parts: Vec<_> = path.split('.').collect();
        let key = parts.pop().ok_or(MEMBER_KEY_WIDENING_REFUSED)?;
        let section = super::config_commit::table_at_mut(&mut after, &parts)
            .map_err(|_| MEMBER_KEY_WIDENING_REFUSED.to_owned())?;
        if value.is_null() {
            section.remove(key);
        } else {
            section.insert(key.into(), toml::Value::try_from(value)
                .map_err(|_| MEMBER_KEY_WIDENING_REFUSED.to_owned())?);
        }
    }
    refuse_member_key_widening_edit(&before, &after)
}

/// Generic settings RPCs must not silently accept a misplaced consent edit.
pub(crate) fn refuse_drive_write_params(params: &Value) -> Result<(), String> {
    let forbidden = params.as_object().is_some_and(|object| object.keys().any(|key| {
        let parts: Vec<_> = key.split('.').collect();
        matches!(parts.as_slice(), ["google", "drive_write", ..] | ["drive_write", ..])
    })) || params.get("google").and_then(Value::as_object).is_some_and(|object| {
        object.keys().any(|key| key.split('.').next() == Some("drive_write"))
    });
    if forbidden { return Err("請到 Google 整合設定頁調整雲端硬碟寫入權限。".into()); }
    Ok(())
}

/// RM-027 round 3: a raw `agent.toml` save that changes the org pair must
/// not carry along a field the admin left alone while that field differs
/// from the authority (the mirror drifted — possibly tampered by the
/// employee). Returns the zh-TW refusal, or `None` when every unchanged
/// field already equals the authority.
pub(crate) fn raw_org_drift(
    before: &duduclaw_core::OrgEntry,
    after: &duduclaw_core::OrgEntry,
    authority: &duduclaw_core::OrgEntry,
) -> Option<String> {
    let shown = |v: &str| if v.is_empty() { "（無）".to_string() } else { format!("「{}」", duduclaw_core::truncate_chars(v, 64)) };
    let mut drifted: Vec<String> = Vec::new();
    if before.reports_to == after.reports_to && after.reports_to != authority.reports_to {
        drifted.push(format!(
            "主管 reports_to：agent.toml 是{}，組織權威資料是{}",
            shown(&after.reports_to),
            shown(&authority.reports_to)
        ));
    }
    if before.department == after.department && after.department != authority.department {
        drifted.push(format!(
            "部門 department：agent.toml 是{}，組織權威資料是{}",
            shown(&after.department),
            shown(&authority.department)
        ));
    }
    if drifted.is_empty() {
        return None;
    }
    Some(format!(
        "這位 AI 員工的 agent.toml 和組織權威資料（org.toml）不一致（{}），而這次的修改沒有要變更它。\
         為了不把未經確認的值寫進權威資料，這次沒有儲存。請先處理不一致：在這次編輯中把它改成權威資料的值、\
         在組織圖重新套用這位 AI 員工的位置，或由管理員在終端機執行 `duduclaw org sync` 採用 agent.toml 的值，然後再試。",
        drifted.join("；")
    ))
}

fn key_changed(before: &toml::Table, after: &toml::Table, path: &str) -> bool {
    super::config_commit::toml_at(before, path) != super::config_commit::toml_at(after, path)
}

/// Protected sections/keys per file kind.
pub(crate) fn protected_changed(file: &RawFile, before: &toml::Table, after: &toml::Table, sections: &[String]) -> bool {
    match file {
        RawFile::Config => sections.iter().any(|s| s == "delegation" || s == "acp")
            || key_changed(before, after, "approval.external_url"),
        RawFile::Inference => false,
        RawFile::Agent(_) => {
            sections.iter().any(|s| s == "agent" || s == "capabilities")
                || ["container.sandbox_enabled", "container.network_access", "permissions.can_modify_own_soul",
                    "isolation.public_web"]
                    .iter()
                    .any(|p| key_changed(before, after, p))
        }
    }
}

impl MethodHandler {
    /// Resolve `file` to a path. `agent:<id>` must name an existing employee
    /// directory directly under `<home>/agents` (no symlinks, no escape).
    pub(crate) fn resolve_raw_file(&self, file: &str) -> Result<(RawFile, PathBuf), String> {
        match file {
            "config" => Ok((RawFile::Config, self.home_dir.join("config.toml"))),
            "inference" => Ok((RawFile::Inference, self.home_dir.join("inference.toml"))),
            other => {
                let Some(id) = other.strip_prefix("agent:") else {
                    return Err("file must be \"config\", \"inference\" or \"agent:<id>\"".into());
                };
                if !duduclaw_core::is_valid_agent_id(id) || id.starts_with(['.', '_']) {
                    return Err(format!("invalid agent id `{id}`"));
                }
                let agents = self.home_dir.join("agents");
                let dir = agents.join(id);
                let path = dir.join("agent.toml");
                for p in [&dir, &path] {
                    match std::fs::symlink_metadata(p) {
                        Ok(m) if m.file_type().is_symlink() => {
                            return Err(format!("agent `{id}` is a symlink and cannot be edited here"));
                        }
                        Ok(_) => {}
                        Err(_) => return Err(format!("agent `{id}` not found")),
                    }
                }
                let canon_agents = std::fs::canonicalize(&agents).map_err(|_| "agents directory not found".to_string())?;
                let canon = std::fs::canonicalize(&path).map_err(|_| format!("agent `{id}` not found"))?;
                if canon.parent() != Some(canon_agents.join(id).as_path()) {
                    return Err(format!("agent `{id}` resolves outside the agents directory"));
                }
                Ok((RawFile::Agent(id.to_string()), path))
            }
        }
    }

    /// `config.raw.get { file }` → `{ file, exists, content, masked[], hidden_sections[], hash }`.
    pub(crate) async fn handle_config_raw_get(&self, params: Value) -> WsFrame {
        let file = params.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let (kind, path) = match self.resolve_raw_file(file) {
            Ok(r) => r,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let text = match read_text_or_empty(&path) {
            Ok(t) => t,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let (content, masked, hidden) = match mask_raw_toml(&text) {
            Ok(r) => r,
            Err(e) => {
                // Never fall back to the unmasked text.
                return WsFrame::error_response("", &format!("{file} does not parse, cannot display it safely: {e}"));
            }
        };
        let mut result = json!({
            "file": file,
            "exists": path.exists(),
            "content": content,
            "masked": masked,
            "hidden_sections": hidden,
            // Send back as `base_hash` so a concurrent edit is detected.
            "hash": content_hash(&text),
        });
        if kind == RawFile::Config && params.get("include_undeclared_file_sweep").and_then(Value::as_bool) == Some(true) {
            let table = match text.parse::<toml::Table>() {
                Ok(table) => table,
                Err(_) => return WsFrame::error_response("", "The config does not parse"),
            };
            for channel in ["telegram", "discord", "slack", "whatsapp", "feishu", "webchat"] {
                result["undeclared_file_sweep"][channel] = Value::Bool(
                    crate::office_docs::undeclared_sweep_enabled_in(&table, channel),
                );
            }
        }
        WsFrame::ok_response("", result)
    }

    /// `config.raw.set { file, content | undeclared_file_sweep, base_hash }`.
    pub(crate) async fn handle_config_raw_set(&self, params: Value, ctx: &UserContext) -> WsFrame {
        match self.config_raw_set_inner(&params, ctx).await {
            Ok(v) => WsFrame::ok_response("", v),
            Err(RawSetError::Message(e)) => WsFrame::error_response("", &e),
            Err(RawSetError::Frame(frame)) => frame,
        }
    }

    async fn config_raw_set_inner(&self, params: &Value, ctx: &UserContext) -> Result<Value, RawSetError> {
        let file = params.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let (kind, path) = self.resolve_raw_file(file)?;
        let stored = read_text_or_empty(&path)?;
        let stored_hash = content_hash(&stored);
        // `base_hash` (from `config.raw.get`) is required: an edit made
        // against a file that changed since it was opened is refused.
        let base = params
            .get("base_hash")
            .and_then(|v| v.as_str())
            .ok_or("`base_hash` (the `hash` returned by config.raw.get) is required")?;
        if base != stored_hash {
            return Err(format!("{file} changed since it was opened — reload and try again").into());
        }
        let patched;
        let submitted = if let Some(patch) = params.get("undeclared_file_sweep") {
            if kind != RawFile::Config || params.get("content").is_some() {
                return Err("A sweep patch applies only to config.toml and cannot be combined with content".into());
            }
            patched = patch_undeclared_file_sweep(&stored, patch)?;
            patched.as_str()
        } else {
            params.get("content").and_then(Value::as_str).ok_or("`content` (the TOML text) is required")?
        };
        if submitted.len() > MAX_RAW_BYTES {
            return Err(format!("content is larger than {MAX_RAW_BYTES} bytes").into());
        }
        let prepared;
        let submitted = if matches!(kind, RawFile::Config) {
            prepared = prepare_google_stt_credential_edit(submitted)?;
            prepared.as_str()
        } else {
            submitted
        };
        let mut rctx = RestoreCtx::default();
        let mut new_text = restore_raw_toml_ctx(submitted, &stored, &mut rctx)?;
        if matches!(kind, RawFile::Agent(_)) {
            new_text = mark_permissions_if_edited(&new_text, &stored).map_err(|e| rctx.scrub(&e))?;
        }
        // Every validation message is scrubbed of restored secrets.
        let before: toml::Table = stored.parse().unwrap_or_default();
        let mut after = validate_raw_with_stored(&kind, &new_text, Some(&before)).map_err(|e| rctx.scrub(&e))?;
        let delegation_roles_added = if matches!(kind, RawFile::Config) {
            let (before_roles, _) = duduclaw_core::delegation_policy::delegation_config_from_table(&before).resolve_overrides();
            let (after_roles, _) = duduclaw_core::delegation_policy::delegation_config_from_table(&after).resolve_overrides();
            super::delegation_rpc::require_delegation_role_ack(&before_roles.unrestricted_roles, &after_roles.unrestricted_roles,
                params.get("acknowledge_risk").and_then(Value::as_bool) == Some(true))?
        } else { Vec::new() };
        let admin_ai_changed = if matches!(kind, RawFile::Config) {
            let changed = super::admin_ai_rpc::prepare_admin_ai_change(&before, &mut after,
                params.get("acknowledge_risk").and_then(Value::as_bool) == Some(true), &ctx.user_id)?;
            if changed { new_text = super::config_commit::render_preserving(&new_text, &after)?; }
            changed
        } else { false };
        if matches!(kind, RawFile::Agent(_)) {
            if let Some(value) = super::config_commit::toml_at(&after, "runtime.timeout_secs") {
                let max = crate::runtime_config::TimeoutPolicy::load(&self.home_dir).max_secs;
                if !value.as_integer().is_some_and(|n| (30..=max as i64).contains(&n)) {
                    return Err(format!("[runtime] timeout_secs must be an integer between 30 and {max} (global ceiling)").into());
                }
            }
        }
        if matches!(kind, RawFile::Config) {
            crate::mfa::refuse_policy_change(&stored, &new_text)?;
        }
        crate::product_policy::validate_write(&self.home_dir, &path, &stored, &new_text)?;
        let sensitive = sensitive_key_changes(&kind, &before, &after)?;
        if let RawFile::Agent(id) = &kind {
            let name_before = super::config_commit::toml_at(&before, "agent.name");
            if name_before.is_some() && name_before != super::config_commit::toml_at(&after, "agent.name") {
                return Err(format!("[agent] name cannot be changed here (it is the employee id `{id}`)").into());
            }
        }
        if matches!(kind, RawFile::Config) {
            refuse_disclosure_ack_edit(&before, &after)?;
            crate::google_signin::config::refuse_google_signin_widening(&before, &after)?;
            refuse_drive_write_edit(&before, &after)?;
            refuse_odoo_widening_edit(&before, &after)?;
            refuse_member_key_widening_edit(&before, &after)?;
        }
        if matches!(kind, RawFile::Agent(_)) {
            refuse_odoo_agent_widening_edit(&before, &after)?;
        }
        // B11 L3: the raw editor follows the same one-bot / one-app rule as
        // the dashboard bind, under the same lock.
        let _bind = crate::agent_channels::binding_lock().await;
        if let RawFile::Agent(id) = &kind
            && let Some(msg) = crate::agent_channels::conflicts::raw_agent_edit_conflict(
                &self.home_dir,
                &self.registry,
                id,
                &before,
                &after,
            )
            .await
        {
            return Err(msg.into());
        }
        if matches!(kind, RawFile::Config) {
            let project = |t: &toml::Table| {
                super::config_commit::toml_at(t, "channels.googlechat_project_number")
                    .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
            };
            if let Some(p) = project(&after).filter(|p| !p.is_empty() && Some(p) != project(&before).as_ref())
                && let Some(msg) =
                    crate::agent_channels::conflicts::shared_project_conflict(&self.registry, &p).await
            {
                return Err(msg.into());
            }
        }
        let sections = changed_sections(&before, &after);
        // A submission whose parsed content equals the stored file is a true
        // no-op (the hidden [mcp_keys] re-attached at the end, or a pure
        // whitespace/comment difference, does not count): no write, no
        // backup, no audit row, the same hash back.
        if sections.is_empty() && !stored.trim().is_empty() {
            return Ok(json!({
                "success": true,
                "unchanged": true,
                "changed_sections": [],
                "protected_changed": false,
                "restart_required": [],
                "hot_reloaded": [],
                "backup": null,
                "hash": stored_hash,
            }));
        }
        // A raw edit that adds a subscription (oauth) account needs the same
        // risk acknowledgment as `accounts.add` type `oauth`
        // (`subscription_risk_gate`). Checked before anything is written.
        if matches!(kind, RawFile::Config) {
            let added = crate::subscription_risk_gate::new_oauth_accounts(&before, &after);
            crate::subscription_risk_gate::require_acceptance_for_new_accounts(
                &self.home_dir,
                params,
                ctx,
                &added,
            )
            .map_err(RawSetError::Frame)?;
        }
        let protected = protected_changed(&kind, &before, &after, &sections);
        if matches!(kind,RawFile::Config) && key_changed(&before,&after,"people.manager_team_history") {
            if let Some(db)=self.user_db.read().await.as_ref() {
                crate::team_oversight::observe_window(&self.home_dir,db,&ctx.user_id)?;
            }
        }

        // RM-027: a raw edit that moves `[agent] reports_to` / `department`
        // is an org change like `agents.update`'s — same global org lock,
        // same whole-tree rule (existence, self, cycle) against the
        // authority re-read inside the lock, authority committed BEFORE the
        // agent.toml mirror, and a refused/failed write puts it back. A
        // validation failure refuses the raw save. An edit that leaves the
        // pair as it was is not an org write and never touches the authority.
        let org_pair = |t: &toml::Table| {
            let get = |p: &str| {
                super::config_commit::toml_at(t, p).and_then(|v| v.as_str()).unwrap_or("").to_string()
            };
            duduclaw_core::OrgEntry::new(get("agent.reports_to"), get("agent.department"))
        };
        let mut org_lock = None;
        let mut org_prewrite: Option<(Option<duduclaw_core::OrgEntry>, duduclaw_core::OrgEntry)> = None;
        if let RawFile::Agent(id) = &kind {
            let (org_before, org_after) = (org_pair(&before), org_pair(&after));
            if org_before != org_after {
                let lock = super::org_change_rpc::lock_org(&self.home_dir).await?;
                let store = lock.load().map_err(|e| e.to_string())?;
                let reports_to_changed = org_before.reports_to != org_after.reports_to;
                // RM-027 round 3: the file being edited is the (tamperable)
                // mirror. A field the admin did not change must already
                // equal the authority, or saving would promote the mirror's
                // value into the authority: refuse and ask for an explicit
                // drift resolution instead.
                let authority = duduclaw_core::org_change::effective_in(&store, &self.home_dir, id).unwrap_or_default();
                if let Some(drift) = raw_org_drift(&org_before, &org_after, &authority) {
                    return Err(drift.into());
                }
                duduclaw_core::org_change::validate_org_change_in(
                    &store,
                    &self.home_dir,
                    id,
                    reports_to_changed.then_some(org_after.reports_to.as_str()),
                    None,
                )
                .map_err(|e| e.to_string())?;
                let prior = store.get(id).cloned();
                lock.upsert(id, org_after.clone()).map_err(|e| e.to_string())?;
                org_prewrite = Some((prior, org_after));
                org_lock = Some(lock);
            }
        }

        let mut backup = None;
        if let RawFile::Agent(id) = &kind {
            // agent.toml goes through the profile file writer (version kept
            // outside the employee directory, `agent_file_changed` audit).
            let text = new_text.clone();
            // RM-027 round 5: while the global org lock is held, the
            // agent.toml lock wait is bounded — a stuck writer turns into a
            // refused save (authority put back below), never a pinned org lock.
            let lock_wait = org_lock.as_ref().map(|_| crate::org_change_approval::mirror_lock_wait(&self.home_dir));
            let committed = crate::agent_files::writer::commit_within(
                &self.registry,
                crate::agent_files::writer::Commit {
                    home: &self.home_dir,
                    agent_id: id,
                    key: crate::agent_files::FileKey::AgentToml,
                    expected_hash: Some(&stored_hash),
                    meta: crate::agent_files::writer::CommitMeta::new(&ctx.user_id, "config.raw"),
                    baseline: crate::agent_files::writer::Baseline::Accept,
                },
                move |_| Ok(text),
                || {
                    super::system_update_config::require_live_admin_at_commit(&self.home_dir, ctx)?;
                    // The writer holds the profile lock and lifecycle barrier here.
                    // A drain timeout must neither create nor prune raw backups.
                    if !stored.is_empty() {
                        backup = Some(write_backup(&path, &stored, chrono::Utc::now().timestamp())?);
                    }
                    Ok(())
                },
                lock_wait,
            )
            .await
            .map_err(|e| rctx.scrub(&e.message()));
            if let Err(e) = committed {
                // The mirror was not written: put the authority back.
                if let (Some(lock), Some((prior, _))) = (&org_lock, &org_prewrite)
                    && let Err(re) = lock.restore(id, prior.clone())
                {
                    return Err(format!(
                        "{e}（另外，組織權威資料沒有還原成功：{re}；請管理員在組織圖確認這位 AI 員工的位置）"
                    )
                    .into());
                }
                return Err(e.into());
            }
        } else {
            let backup_text = if stored.is_empty() {
                None
            } else if matches!(kind, RawFile::Config) {
                Some(google_stt_safe_backup(&stored)?)
            } else {
                Some(stored.clone())
            };
            let (p, h, t) = (path.clone(), stored_hash.clone(), new_text.clone());
            let home = self.home_dir.clone();
            let actor = ctx.clone();
            backup = tokio::task::spawn_blocking(move || {
                let mut backup = None;
                commit_text_locked_with_guard(&p, &h, &t, || {
                    super::system_update_config::require_live_admin_at_commit(&home, &actor)?;
                    // Authorization and the file CAS precede backup creation/pruning.
                    if let Some(text) = backup_text {
                        backup = Some(write_backup(&p, &text, chrono::Utc::now().timestamp())?);
                    }
                    Ok(())
                })?;
                Ok::<_, String>(backup)
            })
                .await
                .map_err(|e| format!("write task failed: {e}"))??;
        }

        if matches!(kind, RawFile::Config) && before.get("delegation") != after.get("delegation") {
            crate::security_autopilot::audit_and_emit(&self.home_dir,
                &duduclaw_security::audit::AuditEvent::new("delegation_config_changed", "dashboard",
                    duduclaw_security::audit::Severity::Warning,
                    super::delegation_rpc::delegation_audit_details(ctx,
                        json!(before.get("delegation")), json!(after.get("delegation")), &delegation_roles_added)));
        }
        if admin_ai_changed {
            super::admin_ai_rpc::audit_admin_ai_toggle(&self.home_dir, &ctx.user_id, &before, &after);
        }
        // Committed (authority first, then mirror): release the org lock.
        drop(org_lock);
        let backup_name = backup
            .as_ref()
            .and_then(|b| b.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string);
        crate::security_autopilot::audit_and_emit(
            &self.home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "config_raw_edited",
                match &kind {
                    RawFile::Agent(id) => id.as_str(),
                    _ => ctx.user_id.as_str(),
                },
                if protected {
                    duduclaw_security::audit::Severity::Warning
                } else {
                    duduclaw_security::audit::Severity::Info
                },
                json!({
                    "file": kind.kind(),
                    "agent_id": match &kind { RawFile::Agent(id) => Value::String(id.clone()), _ => Value::Null },
                    "changed_sections": sections,
                    "protected_changed": protected,
                    "backup": backup_name,
                    "user_id": ctx.user_id,
                }),
            ),
        );
        for (key, b, a) in &sensitive {
            crate::security_autopilot::audit_and_emit(
                &self.home_dir,
                &duduclaw_security::audit::AuditEvent::new(
                    "config_protected_key_changed",
                    ctx.user_id.as_str(),
                    duduclaw_security::audit::Severity::Warning,
                    json!({ "key": key, "before": b, "after": a, "file": kind.kind(), "user_id": ctx.user_id, "source": "config.raw.set" }),
                ),
            );
        }
        if matches!(kind, RawFile::Config)
            && key_changed(&before, &after, "dashboard.employee_tasks")
            && super::config_commit::toml_at(&after, "dashboard.employee_tasks").is_some()
        {
            crate::security_autopilot::audit_and_emit(
                &self.home_dir,
                &duduclaw_security::audit::AuditEvent::new(
                    "config_value_deprecated",
                    ctx.user_id.as_str(),
                    duduclaw_security::audit::Severity::Warning,
                    json!({
                        "key": "dashboard.employee_tasks", "replacement": "dashboard.task_entries",
                        "deprecated_since": "1.87.0", "removal_version": "1.89.0",
                        "before": super::config_commit::toml_at_json(&before, "dashboard.employee_tasks"),
                        "after": super::config_commit::toml_at_json(&after, "dashboard.employee_tasks"),
                        "user_id": ctx.user_id, "source": "config.raw.set",
                    }),
                ),
            );
        }
        crate::security_autopilot::emit_config_changed();

        let (hot_reloaded, restart_required) = self.apply_raw_reloads(&kind, &before, &after, &sections).await;
        if matches!(kind,RawFile::Config) && key_changed(&before,&after,"people.manager_team_history") {
            if let Some(db)=self.user_db.read().await.as_ref() {
                crate::team_oversight::observe_window(&self.home_dir,db,&ctx.user_id)?;
            }
        }
        info!(file = kind.kind(), ?sections, ?restart_required, "config.raw.set completed");
        Ok(json!({
            "success": true,
            "unchanged": false,
            "hash": content_hash(&new_text),
            "changed_sections": sections,
            "protected_changed": protected,
            "backup": backup_name,
            "hot_reloaded": hot_reloaded,
            "restart_required": restart_required,
        }))
    }

    /// Apply what can be applied live after a raw write; report the rest.
    async fn apply_raw_reloads(
        &self,
        kind: &RawFile,
        before: &toml::Table,
        after: &toml::Table,
        sections: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let mut hot: Vec<String> = Vec::new();
        let mut restart: Vec<String> = Vec::new();
        let has = |s: &str| sections.iter().any(|x| x == s);
        match kind {
            RawFile::Config => {
                for s in CONFIG_BOOT_SECTIONS {
                    // These channel settings are read at send time. Removing
                    // only these keys must leave boot-time settings identical.
                    let send_time_only = if *s == "channels" && has("channels") {
                        let mut b = before.get("channels").and_then(toml::Value::as_table).cloned().unwrap_or_default();
                        let mut a = after.get("channels").and_then(toml::Value::as_table).cloned().unwrap_or_default();
                        for key in ["telegram_table_format", "googlechat_file_delivery", "googlechat_file_folder_id", "googlechat_file_share_with_requester"] {
                            b.remove(key);
                            a.remove(key);
                        }
                        b == a
                    } else {
                        false
                    };
                    if has(s) && !send_time_only {
                        restart.push((*s).to_string());
                    }
                }
                if key_changed(before, after, "approval.external_url") {
                    hot.push("approval.external_url".into());
                }
                if key_changed(before, after, "general.name") {
                    restart.push("general.name".into());
                }
                if key_changed(before, after, "general.log_level") {
                    let level = super::config_commit::toml_at(after, "general.log_level").and_then(|v| v.as_str());
                    match level.map(crate::log::apply_log_level) {
                        Some(Ok(crate::log::LogLevelApply::Applied)) => hot.push("general.log_level".into()),
                        _ => restart.push("general.log_level".into()),
                    }
                }
                if key_changed(before, after, "rotation.health_check_interval_seconds") {
                    restart.push("rotation.health_check_interval_seconds".into());
                }
                if key_changed(before, after, "goal_loop.resume_on_restart") {
                    restart.push("goal_loop.resume_on_restart".into());
                }
                // The upload route's body cap is sized from it at boot.
                if key_changed(before, after, "knowledge.max_source_bytes") {
                    restart.push("knowledge.max_source_bytes".into());
                }
                if has("rotation") || has("accounts") || has("account_loading") || has("account_budget") || has("api") {
                    crate::claude_runner::invalidate_rotator_cache().await;
                    hot.push("rotation".into());
                }
                if has("dispatch") || has("task_forward_model") {
                    self.respawn_dispatch_engine().await;
                    self.respawn_goal_loop_driver().await;
                    hot.push("dispatch".into());
                } else if has("goal_loop") {
                    self.respawn_goal_loop_driver().await;
                    hot.push("goal_loop".into());
                }
                if has("topology_evolution") {
                    self.respawn_topology_driver().await;
                    hot.push("topology_evolution".into());
                }
                if has("tick") {
                    if self.respawn_tick_sources().await.is_some() {
                        hot.push("tick".into());
                    } else {
                        restart.push("tick".into());
                    }
                }
                if has("redaction") {
                    let (applied, _) = self.apply_redaction_hot_reload(after).await;
                    if applied {
                        hot.push("redaction".into());
                    } else {
                        restart.push("redaction".into());
                    }
                }
            }
            RawFile::Inference => {
                crate::claude_runner::reset_inference_engine().await;
                hot.push("inference".into());
            }
            RawFile::Agent(id) => {
                // The org pair was committed to the authority inside the org
                // lock before the mirror (see `config_raw_set_inner`).
                let rescanned = self.registry.write().await.scan().await.is_ok();
                if rescanned {
                    hot.push("registry".into());
                } else {
                    restart.push("registry".into());
                }
                if key_changed(before, after, "heartbeat.max_concurrent_runs") {
                    restart.push("heartbeat.max_concurrent_runs".into());
                }
                if has("channels") {
                    let changed: Vec<&str> = ["discord", "telegram", "slack"]
                        .into_iter()
                        .filter(|c| key_changed(before, after, &format!("channels.{c}")))
                        .collect();
                    if !changed.is_empty() {
                        self.hot_restart_agent_channels(&changed, id).await;
                        hot.push("channels".into());
                    }
                }
                if rescanned && (has("os_watch") || has("capabilities")) {
                    self.hot_reload_os_watcher(id).await;
                }
            }
        }
        restart.sort();
        restart.dedup();
        (hot, restart)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_editor_refuses_company_tools_registry_initialized_changes() {
        let parse = |text: &str| text.parse::<toml::Table>().unwrap();
        let empty = parse("");
        let initialized = parse("[company_tools]\nregistry_initialized = true");
        let dotted = parse("company_tools.registry_initialized = true");
        for after in ["", "[company_tools]\nregistry_initialized = false",
            "company_tools.registry_initialized = false", "company_tools = {}",
            "company_tools = 'invalid'", "[company_tools]\nregistry_initialized = 'true'"] {
            assert!(sensitive_key_changes(&RawFile::Config, &initialized, &parse(after)).is_err());
        }
        assert!(sensitive_key_changes(&RawFile::Config, &empty, &initialized).is_err());
        assert!(sensitive_key_changes(&RawFile::Config, &initialized, &dotted).is_ok());
        let unrelated = parse("[company_tools]\nregistry_initialized = true\nnew_server_default = 'ask'");
        assert!(sensitive_key_changes(&RawFile::Config, &initialized, &unrelated).is_ok());
    }

    #[tokio::test]
    async fn employee_tasks_raw_write_audits_deprecation() {
        let home = tempfile::tempdir().unwrap();
        let _users = UserDb::new(&home.path().join("users.db")).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let mut original = String::new();
        for value in [true, false] {
            let content = format!("[dashboard]\nemployee_tasks = {value}\n");
            let frame = handler.handle_config_raw_set(json!({
                "file": "config", "content": content, "base_hash": content_hash(&original),
            }), &UserContext::admin_fallback()).await;
            assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
            original = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        }
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        let rows: Vec<Value> = audit.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let deprecated: Vec<_> = rows.iter().filter(|row| row["event_type"] == "config_value_deprecated").collect();
        assert_eq!(deprecated.len(), 2);
        assert!(audit.contains("dashboard.task_entries"));
        assert!(audit.contains("1.89.0"));
    }

    #[test]
    fn account_budget_timezone_raw_validation() {
        for settings in ["", "[account_budget]", "[account_budget]\ntimezone = 'Asia/Taipei'", "[account_budget]\ntimezone = 'America/New_York'"] {
            let text = format!("{settings}\n[[accounts]]\nid = 'existing'\nprovider = 'openai'\n");
            let table = validate_raw(&RawFile::Config, &text).unwrap();
            assert!(table["accounts"].is_array());
        }
        for text in ["account_budget = 42", "[[account_budget]]\ntimezone = 'Asia/Taipei'",
            "[account_budget]\ntimezone = 'Mars/Olympus'", "[account_budget]\ntimezone = 42",
            "[account_budget]\ntimezone = true", "[account_budget]\ntimezone = []"] {
            assert!(validate_raw(&RawFile::Config, text).is_err(), "{text}");
            assert!(validate_config_table(&text.parse().unwrap()).is_err(), "{text}");
        }
    }

    #[test]
    fn approval_url_raw_editor_validates_and_audits() {
        let before = toml::Table::new();
        let parse = |raw: &str| format!("[approval]\nexternal_url = {raw}").parse::<toml::Table>().unwrap();
        for valid in ["''", "'   '", "'https://workbench.example/approvals/'", "'http://127.0.0.2:8080'"] {
            assert!(validate_config_table(&parse(valid)).is_ok(), "{valid}");
        }
        for invalid in ["true", "'http://workbench.example'", "'https://workbench.example/%2e'", "'https://u:p@workbench.example'"] {
            let error = validate_config_table(&parse(invalid)).unwrap_err();
            assert!(error.starts_with("approval.external_url"));
            assert!(!error.contains("workbench.example"));
        }
        let after = parse("'https://workbench.example/approvals'");
        let changes = sensitive_key_changes(&RawFile::Config, &before, &after).unwrap();
        assert_eq!(changes, vec![("approval.external_url".into(), json!(false), json!(true))]);
    }

    #[test]
    fn dashboard_relaxations_raw_editor_validates_and_audits() {
        let empty = toml::Table::new();
        for (section, key) in [("thinking", "persist"), ("people", "own_channel_history"), ("people", "member_threads"),
            ("dashboard", "task_webchat_writeback")] {
            for value in ["true", "false"] {
                let table = format!("[{section}]\n{key}={value}\n").parse::<toml::Table>().unwrap();
                validate_config_table(&table).unwrap();
                let changes = sensitive_key_changes(&RawFile::Config, &empty, &table).unwrap();
                assert!(changes.iter().any(|(path, _, _)| path == &format!("{section}.{key}")));
            }
            for value in ["'true'", "1", "[]"] {
                let table = format!("[{section}]\n{key}={value}\n").parse::<toml::Table>().unwrap();
                assert!(validate_config_table(&table).is_err());
            }
        }
    }

    #[test]
    fn member_key_guard_refuses_widening_and_malformed_scopes() {
        let parse = |text: &str| text.parse::<toml::Table>().unwrap();
        for after in ["member_api_keys=[]", "[member_api_keys]\nallow_conversation_content=true",
            "[member_api_keys]\nallow_mcp_scopes=['tasks:read']",
            "[member_api_keys]\nallow_mcp_scopes='tasks:read'",
            "[member_api_keys]\nallow_mcp_scopes=[1]"] {
            assert_eq!(refuse_member_key_widening_edit(&parse(""), &parse(after)).unwrap_err(), MEMBER_KEY_WIDENING_REFUSED);
        }
        let before = parse("[member_api_keys]\nallow_conversation_content=true\nallow_mcp_scopes=['tasks:read','odoo:read']");
        for after in ["", "[member_api_keys]", "[member_api_keys]\nallow_conversation_content=false",
            "[member_api_keys]\nallow_mcp_scopes=['tasks:read']"] {
            assert!(refuse_member_key_widening_edit(&before, &parse(after)).is_ok());
        }
        assert!(refuse_member_key_widening_edit(&before, &before).is_ok());
        assert!(refuse_member_key_widening_edit(&parse("member_api_keys=[]"), &parse("member_api_keys=[]")).is_ok());
        assert!(refuse_member_key_widening_edit(&parse("[member_api_keys]\nallow_mcp_scopes=[1]"), &parse("")).is_ok());
    }


    #[tokio::test]
    async fn raw_delegation_role_addition_requires_acknowledgement() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let original = "[delegation]\npolicy='none'\nunrestricted_roles=['employee']\n";
        std::fs::write(&path, original).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let params = json!({"file": "config", "base_hash": content_hash(original),
            "content": "[delegation]\npolicy='none'\nunrestricted_roles=['admin','employee']\n"});
        let response = handler.handle_config_raw_set(params, &UserContext::admin_fallback()).await;
        assert!(matches!(&response, WsFrame::Response { ok: false, .. }), "{response:?}");
        assert!(serde_json::to_string(&response).unwrap().contains("新增不受委派範圍限制的角色前，請先確認風險。"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let rows = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap_or_default();
        assert!(!rows.lines().map(|l| serde_json::from_str::<Value>(l).unwrap())
            .any(|v| v["event_type"] == "delegation_config_changed"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn config_raw_lifecycle_timeout_leaves_backups_and_profile_unchanged() {
        use duduclaw_core::autonomy_gate::{admit, AutonomyPath};
        let home = tempfile::tempdir().unwrap();
        let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let created = handler.handle_agents_create_as(
            json!({"name": "a1", "display_name": "A1"}), Some(&UserContext::admin_fallback()),
        ).await;
        assert!(matches!(created, WsFrame::Response { ok: true, .. }), "{created:?}");
        let path = home.path().join("agents/a1/agent.toml");
        let original = std::fs::read_to_string(&path).unwrap();
        // Fill the retention window so an early backup would also prune a file.
        for n in 0..super::super::config_commit::RAW_BACKUPS_KEPT {
            write_backup(&path, &format!("backup {n}"), n as i64).unwrap();
        }
        let snapshot = || {
            let mut entries: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("agent.toml.bak-"))
                .map(|p| (p.file_name().unwrap().to_os_string(), std::fs::read(&p).unwrap()))
                .collect();
            entries.sort();
            entries
        };
        let before = snapshot();
        let mut table: toml::Table = original.parse().unwrap();
        table.get_mut("agent").unwrap().as_table_mut().unwrap()
            .insert("status".into(), toml::Value::String("archived".into()));
        let edited = super::super::config_commit::render_preserving(&original, &table).unwrap();
        let shared = admit(home.path(), "a1", AutonomyPath::Background).await.unwrap();
        // Exercise the real 30-second barrier timeout, not a simulated error.
        let response = handler.handle_config_raw_set(json!({
            "file": "agent:a1", "base_hash": content_hash(&original), "content": edited,
        }), &UserContext::admin_fallback()).await;
        assert!(matches!(&response, WsFrame::Response { ok: false, .. }), "{response:?}");
        assert!(serde_json::to_string(&response).unwrap().contains("admission_wait_timeout"), "{response:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert_eq!(snapshot(), before);
        drop(shared);
        // A later successful save must still create a backup of the old bytes.
        let response = handler.handle_config_raw_set(json!({
            "file": "agent:a1", "base_hash": content_hash(&original), "content": edited,
        }), &UserContext::admin_fallback()).await;
        assert!(matches!(response, WsFrame::Response { ok: true, .. }), "{response:?}");
        let after = snapshot();
        assert_eq!(after.len(), before.len());
        assert_ne!(after, before);
        assert!(after.iter().any(|(_, bytes)| bytes == original.as_bytes()));
    }

    #[test]
    fn raw_google_stt_credentials_accept_only_masks_or_clear() {
        for field in ["google_stt_key", "google_stt_key_enc"] {
            for value in ["'private-key-canary'", "'copied-ciphertext'", "42", "[]", "{}"] {
                let submitted = format!("[transcription_credentials]\n{field}={value}");
                let error = prepare_google_stt_credential_edit(&submitted).unwrap_err();
                assert!(!error.contains("private-key-canary"));
                assert!(!error.contains("copied-ciphertext"));
            }
            assert!(prepare_google_stt_credential_edit(&format!(
                "transcription_credentials={{ {field}='private-key-canary' }}"
            )).is_err());
            let cleared = prepare_google_stt_credential_edit(&format!(
                "[transcription_credentials]\n{field}=''"
            )).unwrap();
            assert!(!cleared.contains(field));
        }
        let stored = "[transcription_credentials]\ngoogle_stt_key_enc='existing-ciphertext'";
        let (masked, _, _) = mask_raw_toml(stored).unwrap();
        let prepared = prepare_google_stt_credential_edit(&masked).unwrap();
        let restored = restore_raw_toml(&prepared, stored).unwrap();
        assert!(restored.contains("existing-ciphertext"));
        assert!(validate_raw(&RawFile::Config, &restored).is_ok());
        assert!(restore_raw_toml(&prepared, "").is_err());
        assert!(prepare_google_stt_credential_edit(stored).is_err(), "even an existing raw ciphertext must be masked");
        let plaintext = "[transcription_credentials]\ngoogle_stt_key='private-key-canary'";
        assert!(validate_raw(&RawFile::Config, plaintext).is_err());
        assert!(!google_stt_safe_backup(plaintext).unwrap().contains("private-key-canary"));
    }

    #[test]
    fn raw_transcription_validation_rejects_invalid_policy() {
        for text in [
            "[transcription]\nengine='typo'",
            "[transcription]\nmax_bytes=0",
            "[transcription]\nmax_concurrent_jobs=3",
            "[transcription]\nengine='google_stt'",
            "[transcription]\nengine='google_stt'\n[transcription.google_stt]\nproject_id='project-a'\nbucket='meeting-audio'\nlocation='evil.test'",
            "[transcription]\nengine='google_stt'\n[transcription.google_stt]\nproject_id='project-a'\nbucket='meeting-audio'\ndiarization=true",
        ] {
            assert!(validate_raw(&RawFile::Config, text).is_err(), "{text}");
        }
        assert!(validate_raw(&RawFile::Config,
            "[transcription]\nengine='google_stt'\n[transcription.google_stt]\nproject_id='project-a'\nbucket='meeting-audio'"
        ).is_ok());
    }

    #[tokio::test]
    async fn raw_google_stt_injection_never_writes_or_creates_backups() {
        let home = tempfile::tempdir().unwrap();
        let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let path = home.path().join("config.toml");
        let original = "[transcription_credentials]\ngoogle_stt_key_enc='existing-ciphertext'\n";
        std::fs::write(&path, original).unwrap();
        for field in ["google_stt_key", "google_stt_key_enc"] {
            let response = handler.handle_config_raw_set(json!({
                "file": "config", "base_hash": content_hash(original),
                "content": format!("[transcription_credentials]\n{field}='private-key-canary'"),
            }), &UserContext::admin_fallback()).await;
            assert!(matches!(response, WsFrame::Response { ok: false, .. }));
            assert!(!serde_json::to_string(&response).unwrap().contains("private-key-canary"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            assert!(!std::fs::read_dir(home.path()).unwrap().any(|e| {
                e.unwrap().file_name().to_string_lossy().starts_with("config.toml.bak-")
            }));
        }
        let response = handler.handle_config_raw_set(json!({
            "file": "config", "base_hash": content_hash(original),
            "content": "[transcription_credentials]\ngoogle_stt_key_enc='«set»'",
        }), &UserContext::admin_fallback()).await;
        assert!(matches!(response, WsFrame::Response { ok: true, .. }), "{response:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let response = handler.handle_config_raw_set(json!({
            "file": "config", "base_hash": content_hash(original),
            "content": "[transcription_credentials]\ngoogle_stt_key_enc=''",
        }), &UserContext::admin_fallback()).await;
        assert!(matches!(response, WsFrame::Response { ok: true, .. }), "{response:?}");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("google_stt_key_enc"));
    }

    #[tokio::test]
    async fn raw_clearing_legacy_google_stt_plaintext_sanitizes_new_backup() {
        let home = tempfile::tempdir().unwrap();
        let _db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let path = home.path().join("config.toml");
        let original = "[transcription_credentials]\ngoogle_stt_key='legacy-private-key-canary'\n";
        std::fs::write(&path, original).unwrap();
        let response = handler.handle_config_raw_set(json!({
            "file": "config", "base_hash": content_hash(original),
            "content": "[transcription_credentials]\ngoogle_stt_key=''",
        }), &UserContext::admin_fallback()).await;
        assert!(matches!(response, WsFrame::Response { ok: true, .. }), "{response:?}");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("legacy-private-key-canary"));
        let backups: Vec<_> = std::fs::read_dir(home.path()).unwrap().map(Result::unwrap)
            .filter(|e| e.file_name().to_string_lossy().starts_with("config.toml.bak-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(!std::fs::read_to_string(backups[0].path()).unwrap().contains("legacy-private-key-canary"));
    }

    #[test]
    fn bound_history_transition_key_is_boolean_and_security_audited() {
        for value in ["true","false"] {
            let table=format!("[people]\nbound_history_privacy={value}").parse::<toml::Table>().unwrap();
            assert!(validate_config_table(&table).is_ok());
        }
        let bad="[people]\nbound_history_privacy='false'".parse::<toml::Table>().unwrap();
        assert!(validate_config_table(&bad).is_err());
        assert!(RAW_CONFIG_SENSITIVE_KEYS.contains(&"people.bound_history_privacy"));
    }

    #[test]
    fn rm173_retention_keys_are_range_checked_and_security_audited() {
        let ok = "[sessions]\narchive_after_days = 0\npurge_after_days = 3650\n".parse::<toml::Table>().unwrap();
        assert!(validate_config_table(&ok).is_ok());
        for bad in [
            "[sessions]\npurge_after_days = 3651\n",
            "[sessions]\narchive_after_days = -1\n",
            "[sessions]\npurge_after_days = '30'\n",
        ] {
            assert!(validate_config_table(&bad.parse::<toml::Table>().unwrap()).is_err(), "{bad}");
        }
        for key in ["sessions.archive_after_days", "sessions.purge_after_days"] {
            assert!(RAW_CONFIG_SENSITIVE_KEYS.contains(&key));
        }
        let before = "[sessions]\npurge_after_days = 0\n".parse::<toml::Table>().unwrap();
        let after = "[sessions]\npurge_after_days = 30\n".parse::<toml::Table>().unwrap();
        let changes = sensitive_key_changes(&RawFile::Config, &before, &after).unwrap();
        assert!(changes.iter().any(|(k, _, a)| k == "sessions.purge_after_days" && *a == json!(30)));
    }

    #[test]
    fn memory_privacy_section_is_validated_on_write() {
        let ok = "[memory_privacy]\nexcluded_categories = [\"health\", \"salary\"]\n"
            .parse::<toml::Table>()
            .unwrap();
        assert!(validate_config_table(&ok).is_ok());
        let unknown = "[memory_privacy]\nexcluded_categories = [\"religion\"]\n"
            .parse::<toml::Table>()
            .unwrap();
        let e = validate_config_table(&unknown).unwrap_err();
        assert!(e.contains("memory_privacy") && e.contains("religion"), "{e}");
        let custom = "[memory_privacy]\nexcluded_categories = [\"religion\"]\n\
                      [memory_privacy.custom_keywords]\nreligion = [\"宗教\"]\n"
            .parse::<toml::Table>()
            .unwrap();
        assert!(validate_config_table(&custom).is_ok());
    }


    const SAMPLE: &str = r#"# operator comment
[gateway]
auth_token_enc = "c2VjcmV0"
bind = "127.0.0.1"

[webchat]
widget_key = "0123456789abcdef"

[db_sources.crm]
url = "postgres://app:hunter2@db.local/crm"

[[accounts]]
id = "a1"
api_key_enc = "AAAA"

[[accounts]]
id = "a2"
api_key_enc = "BBBB"

[[tick.sources]]
id = "feed"
kind = "http_poll"
url = "https://example.com/x"
headers = { Authorization = "Bearer xyz" }

[mcp_keys."ddc_live_secret"]
client_id = "x"
"#;

    #[test]
    fn mask_hides_every_secret_and_keeps_comments() {
        let (masked, paths, hidden) = mask_raw_toml(SAMPLE).unwrap();
        for secret in ["c2VjcmV0", "0123456789abcdef", "hunter2", "AAAA", "BBBB", "Bearer xyz", "ddc_live_secret"] {
            assert!(!masked.contains(secret), "{secret} leaked:\n{masked}");
        }
        assert!(masked.contains("# operator comment"));
        assert!(masked.contains("bind = \"127.0.0.1\""));
        assert_eq!(hidden, vec!["mcp_keys".to_string()]);
        assert!(paths.contains(&"accounts[id=a2].api_key_enc".to_string()), "{paths:?}");
    }

    /// What `agent_files.get` shows a Viewer of `agent.toml`: every
    /// credential an employee file can hold is masked.
    #[test]
    fn agent_toml_secrets_are_masked() {
        let agent = r#"
[agent]
name = "a1"

[channels.discord]
bot_token = "PLAIN-DISCORD-TOKEN"
bot_token_enc = "ENC-DISCORD"

[channels.telegram]
bot_token_enc = "ENC-TELEGRAM"

[channels.slack]
app_token = "xapp-PLAIN"
bot_token = "xoxb-PLAIN"

[odoo]
url = "https://user:odoo-pass@erp.example.com"
api_key = "ODOO-API-KEY"
password_enc = "ENC-ODOO-PW"
username = "bot"

[container.env]
OPENAI_API_KEY = "sk-env-secret"
"#;
        let (masked, _, _) = mask_raw_toml(agent).unwrap();
        for secret in ["PLAIN-DISCORD-TOKEN", "ENC-DISCORD", "ENC-TELEGRAM", "xapp-PLAIN", "xoxb-PLAIN", "odoo-pass", "ODOO-API-KEY", "ENC-ODOO-PW", "sk-env-secret"] {
            assert!(!masked.contains(secret), "{secret} leaked:\n{masked}");
        }
        assert!(masked.contains("username = \"bot\""), "non-secret kept");
    }

    #[test]
    fn round_trip_restores_secrets_even_when_entries_are_reordered() {
        let (masked, _, _) = mask_raw_toml(SAMPLE).unwrap();
        // Swap the two [[accounts]] blocks and change bind.
        let a1 = "[[accounts]]\nid = \"a1\"\napi_key_enc = \"«set»\"\n";
        let a2 = "[[accounts]]\nid = \"a2\"\napi_key_enc = \"«set»\"\n";
        let edited = masked
            .replace(a1, "TMP_A1")
            .replace(a2, a1)
            .replace("TMP_A1", a2)
            .replace("127.0.0.1", "0.0.0.0");
        let restored = restore_raw_toml(&edited, SAMPLE).unwrap();
        let t: toml::Table = restored.parse().unwrap();
        let accounts = t["accounts"].as_array().unwrap();
        assert_eq!(accounts[0]["id"].as_str(), Some("a2"));
        assert_eq!(accounts[0]["api_key_enc"].as_str(), Some("BBBB"));
        assert_eq!(accounts[1]["api_key_enc"].as_str(), Some("AAAA"));
        assert_eq!(t["gateway"]["bind"].as_str(), Some("0.0.0.0"));
        assert_eq!(t["gateway"]["auth_token_enc"].as_str(), Some("c2VjcmV0"));
        assert_eq!(t["db_sources"]["crm"]["url"].as_str(), Some("postgres://app:hunter2@db.local/crm"));
        assert!(t["mcp_keys"].as_table().unwrap().contains_key("ddc_live_secret"));
        assert!(restored.contains("# operator comment"));
    }

    #[test]
    fn placeholder_without_stored_value_is_refused() {
        let err = restore_raw_toml("[gateway]\nnew_token = \"«set»\"\n", SAMPLE).unwrap_err();
        assert!(err.contains("gateway.new_token"), "{err}");
    }

    #[test]
    fn hidden_section_cannot_be_submitted() {
        assert!(restore_raw_toml("[mcp_keys.\"x\"]\nclient_id = \"y\"\n", SAMPLE).is_err());
    }

    #[test]
    fn parse_errors_carry_line_and_column() {
        let err = mask_raw_toml("a = 1\nb = = 2\n").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        let err = validate_raw(&RawFile::Config, "a = 1\nb = \n").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn config_raw_refuses_user_supplied_settings_changes() {
        let empty = toml::Table::new();
        let text = "[redaction.tool_egress.db_select]\nrestore_args='user_supplied'\nrestore_form='original'\n";
        let stored: toml::Table = text.parse().unwrap();
        assert!(validate_raw_with_stored(&RawFile::Config, text, Some(&empty)).is_err());
        assert!(validate_raw_with_stored(&RawFile::Config, "", Some(&stored)).is_err());
        assert!(validate_raw_with_stored(&RawFile::Config,
            &text.replace("original", "normalized"), Some(&stored)).is_err());
        assert!(validate_raw_with_stored(&RawFile::Config,
            &text.replace("user_supplied", "restore"), Some(&stored)).is_err());
        assert!(validate_raw_with_stored(&RawFile::Config,
            &format!("log_level='debug'\n{text}"), Some(&stored)).is_ok());
        let invalid = "[redaction.tool_egress.third_party]\nrestore_args='user_supplied'\n";
        assert!(validate_raw_with_stored(&RawFile::Config, invalid, Some(&empty)).is_err());
    }

    #[test]
    fn raw_editor_cannot_write_redaction_consistency() {
        let empty = toml::Table::new();
        let stored: toml::Table = "[redaction.consistency]\nscope='employee'".parse().unwrap();
        for text in ["[redaction.consistency]\nscope='organization'",
            "redaction.consistency.categories=['EMAIL']", "[redaction.consistency]\n", ""] {
            if !text.is_empty() {
                assert!(validate_raw_with_stored(&RawFile::Config, text, Some(&empty)).is_err());
            }
            assert!(validate_raw_with_stored(&RawFile::Config, text, Some(&stored)).is_err());
        }
        assert!(validate_raw_with_stored(&RawFile::Config,
            "log_level='debug'\n[redaction.consistency]\nscope='employee'", Some(&stored)).is_ok());
    }

    #[test]
    fn raw_editor_cannot_change_org_chart_member_scope() {
        for before in ["", "[org_chart]\nmember_scope='own'", "[org_chart]\nmember_scope='company'"] {
            let stored: toml::Table = before.parse().unwrap();
            for after in ["", "[org_chart]\nmember_scope='own'", "[org_chart]\nmember_scope='company'"] {
                if before == after { continue; }
                assert!(validate_raw_with_stored(&RawFile::Config, after, Some(&stored)).is_err());
            }
            assert!(validate_raw_with_stored(&RawFile::Config,
                &format!("log_level='debug'\n{before}"), Some(&stored)).is_ok());
        }
    }

    #[test]
    fn raw_editor_cannot_write_confirm_policy() {
        let empty = toml::Table::new();
        let stored: toml::Table = "[approval.confirm_policy]\nmail_external='approver'".parse().unwrap();
        for text in ["[approval.confirm_policy]\nmail_external='owner'",
            "[approval.confirm_policy.agents.alice]\nmail_external='owner'",
            "approval.confirm_policy.mail_external='owner'", ""] {
            if !text.is_empty() {
                assert!(validate_raw_with_stored(&RawFile::Config, text, Some(&empty)).is_err());
            }
            assert!(validate_raw_with_stored(&RawFile::Config, text, Some(&stored)).is_err());
        }
        assert!(validate_raw_with_stored(&RawFile::Config,
            "log_level='debug'\n[approval.confirm_policy]\nmail_external='approver'", Some(&stored)).is_ok());
    }

    #[test]
    fn raw_editor_cannot_enable_chat_admin() {
        let empty = toml::Table::new();
        let off: toml::Table = "[approval.chat_admin]\nenabled=false".parse().unwrap();
        let on = "[approval.chat_admin]\nenabled=true";
        for before in [&empty, &off] {
            assert!(validate_raw_with_stored(&RawFile::Config, on, Some(before)).is_err());
        }
        assert!(validate_raw_with_stored(&RawFile::Config, "", Some(&off)).is_err());
        assert!(validate_raw_with_stored(&RawFile::Config,
            "[approval.chat_admin]\nenabled=false\ncard_valid_hours=1", Some(&off)).is_err());
        assert!(validate_raw_with_stored(&RawFile::Config,
            "[approval]\nskill_ttl_days=8\n[approval.chat_admin]\nenabled=false", Some(&off)).is_ok());
    }

    #[test]
    fn mail_requester_approval_raw_config_requires_boolean() {
        for raw in ["[security]\nmail_requester_approval='true'", "[security]\nmail_requester_approval=1", "security=false"] {
            assert!(validate_raw(&RawFile::Config, raw).is_err());
        }
        for raw in ["[security]\nmail_requester_approval=true", "[security]\nmail_requester_approval=false"] {
            assert!(validate_raw(&RawFile::Config, raw).is_ok());
        }
    }

    #[test]
    fn rm263_structured_patch_preserves_other_toml_including_inline_tables() {
        let stored = "# keep\noffice = { undeclared_file_sweep = { slack = true } }\n[general]\nname = 'keep'\n";
        let patch = json!({"channel":"telegram","enabled":true});
        let written = patch_undeclared_file_sweep(stored, &patch).unwrap();
        assert!(written.starts_with("# keep"));
        let table = validate_raw(&RawFile::Config, &written).unwrap();
        assert_eq!(table["general"]["name"].as_str(), Some("keep"));
        for channel in ["slack", "telegram"] {
            assert!(crate::office_docs::undeclared_sweep_enabled_in(&table, channel));
        }
        assert!(patch_undeclared_file_sweep(stored, &json!({"channel":"googlechat","enabled":true})).is_err());
        assert!(patch_undeclared_file_sweep(stored, &json!({"channel":"telegram","enabled":"yes"})).is_err());
    }

    #[test]
    fn rm263_raw_config_requires_native_channels_and_boolean_sweep_settings() {
        let section = "[office.undeclared_file_sweep]";
        for channel in ["telegram", "discord", "slack", "whatsapp", "feishu", "webchat"] {
            for enabled in [false, true] {
                validate_raw(&RawFile::Config, &format!("{section}\n{channel} = {enabled}")).unwrap();
            }
        }
        for channel in ["googlechat", "line", "teams", "wecom", "dingtalk", "unknown"] {
            for enabled in [false, true] {
                let err = validate_raw(&RawFile::Config, &format!("{section}\n{channel} = {enabled}")).unwrap_err();
                assert!(err.contains("does not support automatic delivery"), "{err}");
                assert!(err.contains(channel), "{err}");
            }
        }
        for config in ["office = false", "[office]\nundeclared_file_sweep = true",
            "[office.undeclared_file_sweep]\ntelegram = 'yes'"]
        {
            assert!(validate_raw(&RawFile::Config, config).is_err(), "{config}");
        }
    }

    #[test]
    fn config_validation_uses_the_section_validators() {
        assert!(validate_raw(&RawFile::Config, "[container.sandbox]\nbogus = 1\n").is_err());
        assert!(validate_raw(&RawFile::Config, "[[tick.sources]]\nid = \"x\"\nkind = \"command\"\ncommand = [\"/bin/true\"]\n").is_err());
        assert!(validate_raw(&RawFile::Config, "[takeover]\nduration_minutes = \"long\"\n").is_err());
        assert!(validate_raw(&RawFile::Config, "[odoo_livechat]\nenabled = \"yes\"\n").is_err());
        assert!(validate_raw(&RawFile::Config, "[odoo_livechat]\nhandoff_keywords = [\"  \"]\n").is_err());
        assert!(validate_raw(&RawFile::Config, "[odoo_livechat]\nenabled = true\ndefault_agent = \"helper\"\n").is_ok());
        assert!(validate_raw(&RawFile::Config, "[general]\nname = \"box\"\n").is_ok());
    }

    #[test]
    fn inference_validation_is_typed() {
        assert!(validate_raw(&RawFile::Inference, "enabled = \"yes\"\n").is_err());
        assert!(validate_raw(&RawFile::Inference, "enabled = true\n[router]\nenabled = true\nfast_threshold = 0.2\nstrong_threshold = 0.5\n").is_err());
        assert!(validate_raw(&RawFile::Inference, "enabled = false\n[embedding]\nanything = 1\n").is_ok(), "unknown sections stay tolerated");
    }

    #[test]
    fn secret_key_detection() {
        for k in ["bot_token_enc", "api_key", "app_secret", "widget_key", "encoding_aes_key", "key", "oauth_token"] {
            assert!(is_secret_key(k), "{k}");
        }
        for k in ["bind", "default_agent", "allowed_origins", "url", "id"] {
            assert!(!is_secret_key(k), "{k}");
        }
        assert!(url_has_password("postgres://u:p@h/db"));
        assert!(!url_has_password("https://user@h/x"));
        assert!(!url_has_password("https://h/x?a=b@c"));
    }

    #[test]
    fn changed_and_protected_sections() {
        let b: toml::Table = toml::from_str("[acp]\ntrusted = false\n[general]\nname = \"a\"\n").unwrap();
        let a: toml::Table = toml::from_str("[acp]\ntrusted = true\n[general]\nname = \"a\"\n").unwrap();
        let s = changed_sections(&b, &a);
        assert_eq!(s, vec!["acp".to_string()]);
        assert!(protected_changed(&RawFile::Config, &b, &a, &s));
    }
}
