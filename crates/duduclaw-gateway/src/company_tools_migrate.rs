//! First-boot import and explicit Admin recovery of the company registry.
//!
//! A missing registry is not evidence of a fresh installation: the monotonic
//! config marker must also be absent. Existing databases are never reimported.
//! The RPC/UI package consumes `registry_status` and calls `rebuild` with its
//! authenticated context; neither entry point accepts a caller-supplied actor.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use duduclaw_auth::acl::{self, UserContext};
use duduclaw_auth::UserRole;
use duduclaw_core::company_tools::{
    self, fingerprint, store, AuthMode, CompanyTools, DefaultPolicy, Origin,
    SourceKind, ToolSource, Unreadable,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::handlers::config_commit;
use crate::remote_mcp::{bridge_def, store as remote_store};
use crate::third_party_tools::{ToolsSnapshot, SNAPSHOT_DIR};

const MIGRATION_ACTOR: &str = "system:migration";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryState { Ok, Missing, Unreadable, MigrationFailed }

/// Safe to return from the Admin list RPC. Never includes source file contents,
/// endpoint URLs, credentials, or raw parser/SQLite errors.
#[derive(Debug, Clone, Serialize)]
pub struct RegistryStatus {
    pub registry_state: RegistryState,
    pub admin_error: Option<String>,
}

impl RegistryStatus {
    fn new(state: RegistryState) -> Self {
        let message = match state {
            RegistryState::Ok => None,
            RegistryState::Missing => Some("公司工具清單遺失，請從備份還原，或由管理員確認後重新建立。"),
            RegistryState::Unreadable => Some("公司工具清單無法讀取，請從備份還原，或由管理員確認後重新建立。"),
            RegistryState::MigrationFailed => Some("公司工具清單建立失敗，請由管理員檢查設定後重試。"),
        };
        Self { registry_state: state, admin_error: message.map(str::to_owned) }
    }
}

fn failures() -> &'static Mutex<BTreeMap<PathBuf, String>> {
    static FAILURES: OnceLock<Mutex<BTreeMap<PathBuf, String>>> = OnceLock::new();
    FAILURES.get_or_init(Default::default)
}

fn remember(home: &Path, error: Option<String>) {
    if error.is_some() {
        // Readers in bridge/proxy processes must deny too. If authority is
        // unreadable, its own readiness check already fails closed.
        let _ = company_tools::authority::fail_migration(home);
    }
    if let Ok(mut failures) = failures().lock() {
        if let Some(error) = error { failures.insert(home.to_path_buf(), error); }
        else { failures.remove(home); }
    }
}

/// Recheck disk on every call; a successful boot never caches authority.
pub fn registry_status(home: &Path) -> RegistryStatus {
    match failures().lock() {
        Ok(failures) => if let Some(error) = failures.get(home) {
            return RegistryStatus { registry_state: RegistryState::MigrationFailed, admin_error: Some(error.clone()) };
        },
        Err(_) => return RegistryStatus::new(RegistryState::MigrationFailed),
    }
    if CompanyTools::load(home).is_ok() {
        return RegistryStatus::new(RegistryState::Ok);
    }
    if CompanyTools::check_storage(home).is_ok() {
        return RegistryStatus::new(RegistryState::MigrationFailed);
    }
    RegistryStatus::new(match database_present(home) {
        Ok(false) => RegistryState::Missing,
        _ => RegistryState::Unreadable,
    })
}

/// All counts describe registry rows, not credential material. Skip reasons are
/// fixed codes, never errors interpolated from an untrusted configuration.
#[derive(Debug, Default, Clone, Serialize)]
pub struct MigrationReport {
    pub stdio: usize,
    pub remote: usize,
    pub external: usize,
    pub fingerprints: usize,
    pub assignments: usize,
    pub snapshots: usize,
    pub skipped: BTreeMap<String, usize>,
    pub needs_admin_review: Vec<MigrationReview>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationReview {
    pub agent: String,
    pub server: String,
    pub reason: &'static str,
}

impl MigrationReport {
    fn skip(&mut self, reason: &str) { *self.skipped.entry(reason.to_string()).or_default() += 1; }
}

#[derive(Default)]
struct Import {
    sources: BTreeMap<String, ToolSource>,
    fingerprints: BTreeSet<(String, String)>,
    assignments: BTreeSet<(String, String)>,
    snapshots: BTreeMap<String, ToolsSnapshot>,
    report: MigrationReport,
}

impl Import {
    fn source(&mut self, agent: &str, server: &str, kind: SourceKind, auth: AuthMode) -> &mut ToolSource {
        self.assignments.insert((server.to_owned(), agent.to_owned()));
        let now = chrono::Utc::now().to_rfc3339();
        let source = self.sources.entry(server.to_owned()).or_insert_with(|| ToolSource {
            server: server.to_owned(), kind, display_name: None, enabled: true,
            auth_mode: auth, default_policy: DefaultPolicy::Legacy, origin: Origin::Migrated,
            added_at: now.clone(), added_by: MIGRATION_ACTOR.into(),
            updated_at: now, updated_by: MIGRATION_ACTOR.into(),
        });
        // A shared name can have several pre-upgrade definitions. Preserve all
        // approvals. Remote wins the display kind so its company auth survives.
        if kind == SourceKind::Remote { source.kind = kind; }
        if auth == AuthMode::Company { source.auth_mode = auth; }
        source
    }

    fn add(&mut self, agent: &str, server: &str, kind: SourceKind, auth: AuthMode, fp: String) {
        self.source(agent, server, kind, auth);
        self.fingerprints.insert((server.to_owned(), fp));
    }

    fn review_cwd(&mut self, agent: &str, server: &str, kind: SourceKind) {
        // A shared server name stays disabled regardless of import order.
        self.source(agent, server, kind, AuthMode::Company).enabled = false;
        self.report.needs_admin_review.push(MigrationReview {
            agent: agent.into(), server: server.into(), reason: fingerprint::CWD_NEEDS_ADMIN_REVIEW,
        });
    }

    fn finish(&mut self) {
        self.report.stdio = 0;
        self.report.remote = 0;
        self.report.external = 0;
        for source in self.sources.values() {
            match source.kind {
                SourceKind::Stdio => self.report.stdio += 1,
                SourceKind::Remote => self.report.remote += 1,
                SourceKind::External => self.report.external += 1,
            }
        }
        self.report.fingerprints = self.fingerprints.len();
        self.report.assignments = self.assignments.len();
        self.report.snapshots = self.snapshots.len();
    }

    fn write(&self, writer: &mut store::RegistryWriter<'_>) -> Result<(), Unreadable> {
        let now = chrono::Utc::now().to_rfc3339();
        for source in self.sources.values() { writer.upsert_source(source)?; }
        for (server, fp) in &self.fingerprints {
            writer.approve_fingerprint(server, fp, &now, MIGRATION_ACTOR)?;
        }
        for (server, agent) in &self.assignments {
            writer.assign(server, agent, &now, MIGRATION_ACTOR)?;
        }
        for snapshot in self.snapshots.values() {
            let tools = serde_json::to_value(&snapshot.tools)
                .map_err(|_| Unreadable("invalid migration snapshot".into()))?;
            writer.set_snapshot(&snapshot.server, &snapshot.observed_at, &snapshot.seen_by, &tools)?;
        }
        writer.set_meta("migrated_at", &now)?;
        writer.set_meta("migration_report", &serde_json::to_string(&self.report)
            .map_err(|_| Unreadable("invalid migration report".into()))?)
    }
}

fn database_present(home: &Path) -> Result<bool, String> {
    #[cfg(windows)]
    { duduclaw_core::private_sqlite::private_store_status(home, company_tools::DATABASE).exists() }
    #[cfg(not(windows))]
    {
        match std::fs::symlink_metadata(company_tools::database_path(home)) {
            Ok(_) => Ok(true), // Symlinks (including dangling ones) are not absence.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for suffix in ["-wal", "-shm", "-journal"] {
                    match std::fs::symlink_metadata(home.join(format!("{}{suffix}", company_tools::DATABASE))) {
                        Ok(_) => return Err("公司工具清單有未完成的資料庫檔案。".into()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                        Err(_) => return Err("無法檢查公司工具清單。".into()),
                    }
                }
                Ok(false)
            }
            Err(_) => Err("無法檢查公司工具清單。".into()),
        }
    }
}

fn initialized(home: &Path) -> Result<bool, String> {
    let raw = config_commit::read_text_or_empty(&home.join("config.toml"))
        .map_err(|_| "無法讀取公司工具初始化設定。".to_string())?;
    company_tools::authority::config_initialized(home, &raw).map_err(|e| e.to_string())
}

fn locked<T>(home: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    duduclaw_core::with_file_lock(&home.join("company_tools.migration"), || Ok(f()))
        .map_err(|_| "無法鎖定公司工具清單，請稍後重試。".to_string())?
}

/// Caller must hold gateway.lock. Kept synchronous for startup spawn_blocking.
/// A completed DB with a missing marker is a crash between the two commits:
/// finish the marker and success audit, never reimport or overwrite a disabled source.
pub fn initialize_on_boot(home: &Path) -> RegistryStatus {
    let result = locked(home, || {
        let present = match database_present(home) {
            Ok(present) => present,
            Err(_) => return Ok(false), // Not a successful migration; retain failures.
        };
        if present {
            if CompanyTools::check_storage(home).is_err() { return Ok(false); }
            crate::company_tool_definition::migrate(home, false)?;
            config_commit::mark_company_tools_initialized(home)
                .map_err(|_| "無法儲存公司工具初始化標記。".to_string())?;
            ensure_success_audit(home)?;
            company_tools::authority::complete_migration(home).map_err(|e| e.to_string())?;
            return Ok(true);
        }
        if initialized(home)? { return Ok(false); }
        import_new(home, MIGRATION_ACTOR, false).map(|_| true)
    });
    match result {
        Ok(true) => remember(home, None),
        Ok(false) => {},
        Err(error) => remember(home, Some(format!("公司工具清單建立失敗：{error}"))),
    }
    registry_status(home)
}

/// Recovery core for `company_tools.rebuild` (the Admin RPC is wired in P5).
/// Healthy registries are never reset: recovery must not re-enable disabled
/// sources or turn newly installed ask_all/member sources into legacy/company.
/// Existing unreadable files are preserved in a private recovery directory.
pub fn rebuild(home: &Path, ctx: &UserContext, confirmed: bool) -> Result<MigrationReport, String> {
    rebuild_inner(home, ctx, confirmed, false)
}

/// Explicit destructive recovery, separate from retrying a legacy upgrade.
/// Both confirmations are mandatory; old ciphertext is preserved, never opened.
pub fn discard_and_rebuild(home: &Path, ctx: &UserContext, confirmed: bool,
    discard_confirmed: bool) -> Result<MigrationReport, String>
{
    acl::require_role(ctx, UserRole::Admin)?;
    if !discard_confirmed {
        return Err("請再次確認放棄舊公司工具清單；無法恢復定義的工具將停用，需管理員重新確認。".into());
    }
    rebuild_inner(home, ctx, confirmed, true)
}

fn rebuild_inner(home: &Path, ctx: &UserContext, confirmed: bool, discard: bool) -> Result<MigrationReport, String> {
    acl::require_role(ctx, UserRole::Admin)?;
    if !confirmed { return Err("重新建立可能重新啟用既有工具，請再次確認。".into()); }
    if !duduclaw_core::gateway_instance::held(home) {
        return Err("請在持有啟動鎖定的閘道重新建立公司工具清單。".into());
    }
    let mut attempted = false;
    let result = locked(home, || {
        if CompanyTools::load(home).is_ok() {
            return Err("公司工具清單可正常讀取，無需重新建立。".into());
        }
        attempted = true;
        if !discard && CompanyTools::check_storage(home).is_ok() {
            // Confirmed Admin recovery of a readable old registry is the only
            // legacy upgrade entry point. Preserve rows, policy and assignments.
            crate::company_tool_definition::migrate(home, true)?;
            config_commit::mark_company_tools_initialized(home)?;
            ensure_success_audit(home)?;
            company_tools::authority::complete_migration(home).map_err(|e| e.to_string())?;
            duduclaw_security::audit::append_audit_event(home,
                &duduclaw_security::audit::AuditEvent::new("company_tool_definitions_upgraded",
                    "system", duduclaw_security::audit::Severity::Info, json!({"actor":ctx.user_id})));
            return Ok(MigrationReport::default());
        }
        // Validate all input before moving the old registry out of the way.
        initialized(home)?;
        let mut import = collect(home)?;
        // Serialize recovery/removal with any transport admission.
        {
            let _lease = company_tools::authority::rebuild_lease(home).map_err(|e| e.to_string())?;
            if discard {
                // SQLite readers may create WAL sidecars; audit before opening the old registry.
                duduclaw_security::audit::try_append_audit_event(home,
                    &duduclaw_security::audit::AuditEvent::new("company_tool_registry_discard_confirmed",
                        "system", duduclaw_security::audit::Severity::Warning,
                        json!({"actor":ctx.user_id,"confirmed":true,"discard_confirmed":true})))
                    .map_err(|_| "無法記錄公司工具清單放棄確認；未變更舊清單。".to_string())?;
                // A readable failed migration still has a trustworthy name/kind
                // inventory. Do not read definition:* or any old approvals.
                if CompanyTools::check_storage(home).is_ok() {
                    for mut source in CompanyTools::recovery_placeholders(home).map_err(|e| e.to_string())? {
                        if import.sources.contains_key(&source.server) { continue; }
                        source.updated_at = chrono::Utc::now().to_rfc3339();
                        source.updated_by = ctx.user_id.clone();
                        import.report.needs_admin_review.push(MigrationReview {
                            agent: "system".into(), server: source.server.clone(),
                            reason: "definition_needs_admin_review",
                        });
                        import.sources.insert(source.server.clone(), source);
                    }
                    import.finish();
                }
            }
            company_tools::authority::record_rebuild(home).map_err(|e| e.to_string())?;
            preserve_unreadable(home)?;
        }
        publish_import(home, import, &ctx.user_id, true)
    });
    match &result {
        Ok(_) => remember(home, None),
        Err(error) if attempted => remember(home, Some(error.clone())),
        Err(_) => {},
    }
    result
}

fn import_new(home: &Path, actor: &str, rebuilt: bool) -> Result<MigrationReport, String> {
    let import = collect(home)?;
    publish_import(home, import, actor, rebuilt)
}

fn publish_import(home: &Path, import: Import, actor: &str, rebuilt: bool) -> Result<MigrationReport, String> {
    if database_present(home)? { return Err("公司工具清單已存在，未覆寫。".into()); }
    // Nothing is visible before P1 commits the schema, rows and meta together.
    // A crash before commit leaves an unreadable DB, requiring explicit recovery.
    let success = duduclaw_security::audit::AuditEvent::new(
        if rebuilt { "company_tool_rebuilt" } else { "company_tools_migrated" },
        "system", duduclaw_security::audit::Severity::Info,
        json!({"actor": actor, "report": import.report}));
    if store::migrate(home, false, |writer, _| {
        import.write(writer)?;
        writer.set_meta("migration_success_event", &serde_json::to_string(&success)
            .map_err(|_| Unreadable("invalid success event".into()))?)
    }).is_err() {
        remove_failed_import(home)?;
        return Err("無法寫入公司工具清單。".into());
    }
    if config_commit::mark_company_tools_initialized(home).is_err() {
        // This file was created by this attempt. Never clean up a preexisting
        // registry, and never clear a marker that was already true on entry.
        remove_failed_import(home)?;
        return Err("無法儲存公司工具初始化標記。".into());
    }
    for review in &import.report.needs_admin_review {
        duduclaw_security::audit::append_audit_event(home,
            &duduclaw_security::audit::AuditEvent::new("company_tool_needs_admin_review",
                &review.agent, duduclaw_security::audit::Severity::Warning,
                json!({"actor":actor,"agent":review.agent,"server":review.server,"reason":review.reason})));
    }
    ensure_success_audit(home)?;
    company_tools::authority::complete_migration(home).map_err(|e| e.to_string())?;
    Ok(import.report)
}

/// Caller holds the migration lock. Persist the acknowledgement only after a
/// strict, generation-deduplicated audit write, including crash recovery.
fn ensure_success_audit(home: &Path) -> Result<(), String> {
    let (generation, recorded) = company_tools::authority::success_audit_state(home)
        .map_err(|e| e.to_string())?;
    if recorded { return Ok(()); }
    let raw = store::migrate(home, false, |writer, _| writer.meta("migration_success_event"))
        .map_err(|e| e.to_string())?;
    let mut event = match raw {
        Some(raw) => serde_json::from_str::<duduclaw_security::audit::AuditEvent>(&raw)
            .map_err(|_| "無法讀取公司工具清單建立結果。".to_string())?,
        // Older registries have no saved event or acknowledgement. Record the
        // recovery explicitly rather than treating readability as audit proof.
        None => duduclaw_security::audit::AuditEvent::new(
            if generation > 1 { "company_tool_rebuilt" } else { "company_tools_migrated" },
            "system", duduclaw_security::audit::Severity::Info,
            json!({"actor":MIGRATION_ACTOR,"recovered_on_boot":true})),
    };
    if !matches!(event.event_type.as_str(), "company_tool_rebuilt" | "company_tools_migrated")
        || !event.details.is_object()
    {
        return Err("無法讀取公司工具清單建立結果。".into());
    }
    event.details["authority_generation"] = json!(generation);
    duduclaw_security::audit::try_append_audit_event_once(home, &event, 0, &|line| {
        line["event_type"] == event.event_type
            && line["details"]["authority_generation"] == generation
    }).map_err(|_| "無法記錄公司工具清單建立結果；清單尚未就緒。".to_string())?;
    company_tools::authority::record_success_audit(home, generation).map_err(|e| e.to_string())
}

/// Seed test rows through the production migration, config and durable audit
/// sequence. Repeated fixture calls remain serialized and retain existing rows.
#[cfg(test)]
pub(crate) fn initialize_fixture<T>(home: &Path,
    write: impl FnOnce(&mut store::RegistryWriter<'_>) -> Result<T, Unreadable>) -> Result<T, String>
{
    locked(home, || {
        let result = store::migrate(home, false, |writer, _| write(writer)).map_err(|e| e.to_string())?;
        config_commit::mark_company_tools_initialized(home)?;
        ensure_success_audit(home)?;
        company_tools::authority::complete_migration(home).map_err(|e| e.to_string())?;
        Ok(result)
    })
}

fn database_files(home: &Path) -> Vec<PathBuf> {
    let path = company_tools::database_path(home);
    ["", "-wal", "-shm", "-journal"].into_iter()
        .map(|suffix| path.with_file_name(format!("{}{suffix}", company_tools::DATABASE))).collect()
}

fn remove_failed_import(home: &Path) -> Result<(), String> {
    let _lease = company_tools::authority::rebuild_lease(home).map_err(|e| e.to_string())?;
    // All P1 connections/transactions have been dropped before this runs.
    for path in database_files(home) {
        match std::fs::remove_file(path) {
            Ok(()) => {},
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return Err("公司工具清單建立失敗，請由管理員還原或重新建立。".into()),
        }
    }
    Ok(())
}

fn preserve_unreadable(home: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    for path in database_files(home) {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => files.push(path),
            Ok(_) => return Err("公司工具資料庫必須是一般檔案，請先還原備份。".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return Err("無法保存原公司工具清單。".into()),
        }
    }
    if files.is_empty() { return Ok(()); }
    // Keep the original ACL by moving files within the database directory.
    // On Windows that is secure-db, whose protected DACL is inheritable.
    let database = company_tools::database_path(home);
    let parent = database.parent().ok_or("無法保存原公司工具清單。")?;
    let backup = tempfile::Builder::new().prefix("company-tools-recovery-")
        .tempdir_in(parent).map_err(|_| "無法保存原公司工具清單。")?;
    // Retain even a partially moved backup. Never delete the original evidence.
    let backup = backup.keep();
    for path in files {
        let name = path.file_name().ok_or("無法保存原公司工具清單。")?;
        std::fs::rename(&path, backup.join(name)).map_err(|_| "無法保存原公司工具清單。")?;
    }
    Ok(())
}

fn regular_text(path: &Path) -> Result<Option<String>, ()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= 4 * 1024 * 1024 =>
            std::fs::read_to_string(path).map(Some).map_err(|_| ()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(()),
    }
}

fn employees(home: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = match std::fs::read_dir(home.join("agents")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("無法讀取 AI 員工清單。".into()),
    };
    let mut agents = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| "無法讀取 AI 員工清單。")?;
        let Some(agent) = entry.file_name().to_str().map(str::to_owned) else { continue; };
        if !duduclaw_core::is_valid_agent_id(&agent)
            || duduclaw_core::is_internal_agent_dir(&agent)
            || crate::ephemeral::is_ephemeral_id(&agent)
        { continue; }
        let kind = entry.file_type().map_err(|_| "無法讀取 AI 員工目錄。")?;
        if kind.is_symlink() { return Err("AI 員工目錄不能是符號連結。".into()); }
        if kind.is_dir() { agents.push((agent, entry.path())); }
    }
    agents.sort();
    Ok(agents)
}

/// Pin before approving; a failed publication leaves no fingerprint that could
/// authorize the old artifact. Rejected definitions remain unchanged, including
/// their literal env values; only eligible definitions enter secret protection.
fn pin_mcp_cwds(home: &Path, agent: &str, dir: &Path) -> Result<(), String> {
    let path = dir.join(".mcp.json");
    duduclaw_agent::mcp_template::with_mcp_config_lock(&path, || {
        let Ok(Some(raw)) = regular_text(&path) else { return Ok(()); };
        let Ok(mut config) = serde_json::from_str::<Value>(&raw) else { return Ok(()); };
        if !config.get("mcpServers").is_some_and(Value::is_object) { return Ok(()); }
        let before = config.clone();
        let mut rejected = serde_json::Map::new();
        if let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) {
            let names: Vec<String> = servers.iter().filter(|(_, def)|
                fingerprint::authorized_cwd(home, agent, def).is_err()).map(|(name, _)| name.clone()).collect();
            for name in names {
                if let Some(def) = servers.remove(&name) { rejected.insert(name, def); }
            }
        }
        duduclaw_agent::mcp_template::protect_mcp_config_env(home, agent, &mut config)?;
        let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) else { return Ok(()); };
        let cwd = dir.canonicalize().map_err(|_| "無法固定工具工作目錄。")?;
        let mut changed = false;
        for (name, def) in servers.iter_mut() {
            if duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(name)
                || !company_tools::is_valid_server_name(name) || def.get("command").and_then(Value::as_str).is_none()
                || def.get("url").is_some() || def.get("cwd").is_some() { continue; }
            def["cwd"] = json!(cwd);
            changed = true;
        }
        servers.extend(rejected);
        if changed || config != before {
            let text = serde_json::to_string_pretty(&config).map_err(|_| "無法儲存工具工作目錄。")?;
            config_commit::commit_text_locked(&path, &config_commit::content_hash(&raw), &text)?;
        }
        // The host path is derived from the enumerated employee, never config.
        debug_assert_eq!(dir, home.join("agents").join(agent));
        Ok(())
    })
}

fn pin_external_cwds(home: &Path, agent: &str, dir: &Path) -> Result<(), String> {
    let cwd = dir.canonicalize().map_err(|_| "無法固定工具工作目錄。")?;
    let cwd = cwd.to_str().ok_or("工具工作目錄不是有效文字。")?;
    // Persist both the editable source and any materialized preset artifact.
    for path in [dir.join("agent.toml"), duduclaw_core::preset::agent_resolved_path(home, agent)] {
        let Ok(Some(raw)) = regular_text(&path) else { continue; };
        let Ok(mut doc) = raw.parse::<toml_edit::DocumentMut>() else { continue; };
        let Some(entries) = doc.get_mut("mcp").and_then(|mcp| mcp.get_mut("external"))
            .and_then(toml_edit::Item::as_array_of_tables_mut) else { continue; };
        let mut changed = false;
        for entry in entries.iter_mut() {
            if entry.get("command").and_then(toml_edit::Item::as_str).is_some()
                && !entry.contains_key("cwd") && !entry.contains_key("url") && !entry.contains_key("preset") {
                entry["cwd"] = toml_edit::value(cwd);
                changed = true;
            }
        }
        if changed {
            config_commit::commit_text_locked(&path, &config_commit::content_hash(&raw), &doc.to_string())?;
        }
    }
    Ok(())
}

fn collect(home: &Path) -> Result<Import, String> {
    duduclaw_core::identity_token::ensure_key(home).map_err(|_| "無法讀取安裝指紋金鑰。")?;
    let mut import = Import::default();
    let agents = employees(home)?;
    let remote = remote_store::load_all(home).map_err(|_| "無法讀取既有遠端工具紀錄。")?;
    let mut records = BTreeMap::new();
    for record in &remote {
        if !company_tools::is_valid_server_name(&record.server)
            || !agents.iter().any(|(id, _)| id == &record.agent_id)
        {
            import.report.skip("remote_invalid_identity");
            continue;
        }
        if records.insert((record.agent_id.clone(), record.server.clone()), record).is_some() {
            return Err("既有遠端工具有重複紀錄，請先檢查設定。".into());
        }
    }
    let exe = duduclaw_core::resolve_duduclaw_bin();
    for (agent, dir) in &agents {
        pin_mcp_cwds(home, agent, dir)?;
        let definitions = match regular_text(&dir.join(".mcp.json")) {
            Ok(None) => Some(serde_json::Map::new()),
            Ok(Some(raw)) => serde_json::from_str::<Value>(&raw).ok()
                .and_then(|v| {
                    let root = v.as_object()?;
                    match root.get("mcpServers") {
                        None => Some(serde_json::Map::new()),
                        Some(servers) => servers.as_object().cloned(),
                    }
                }),
            Err(()) => None,
        };
        if let Some(definitions) = definitions {
            for (server, def) in &definitions {
                if server == "duduclaw" { continue; }
                if !company_tools::is_valid_server_name(server) {
                    import.report.skip("invalid_server_name");
                    continue;
                }
                let bridge = serde_json::from_value::<duduclaw_agent::mcp_template::McpServerDef>(def.clone())
                    .ok().is_some_and(|d| bridge_def::is_bridge_def(&d));
                if fingerprint::authorized_cwd(home, agent, def).is_err() {
                    import.review_cwd(agent, server, if bridge { SourceKind::Remote } else { SourceKind::Stdio });
                    continue;
                }
                if bridge {
                    // Bind both the installed argv and the encrypted record to
                    // this employee. Do not bless candidate/direct URL entries.
                    if bridge_def::installed_target(def).as_ref() != Some(&(agent.clone(), server.clone())) {
                        import.report.skip("invalid_bridge_target");
                        continue;
                    }
                    if let Some(record) = records.get(&(agent.clone(), server.clone())) {
                        import_remote(home, &exe, record, def, &mut import)?;
                    } else { import.report.skip("bridge_without_record"); }
                } else {
                    match fingerprint::of_mcp(home, server, def, &exe, None) {
                        Ok(fp) => import.add(agent, server, SourceKind::Stdio,
                            if def.get("env").and_then(Value::as_object).is_some_and(|e| !e.is_empty())
                                { AuthMode::Company } else { AuthMode::None }, fp),
                        Err(_) => import.report.skip("invalid_mcp_definition"),
                    }
                }
            }
            // A saved remote record can precede installation. Keep its company
            // registration without replacing a present (possibly invalid) entry.
            for ((id, server), record) in &records {
                if id != agent || definitions.contains_key(server) { continue; }
                let def = bridge_def::installed_def(home, agent, server)
                    .and_then(|d| serde_json::to_value(d).map_err(|_| "invalid bridge".into()))
                    .map_err(|_| "無法讀取既有遠端工具定義。")?;
                import_remote(home, &exe, record, &def, &mut import)?;
            }
        } else { import.report.skip("unreadable_mcp_config"); }
        collect_external(home, agent, dir, &mut import)?;
    }
    collect_snapshots(home, &mut import);
    import.finish();
    Ok(import)
}

fn import_remote(home: &Path, exe: &Path, record: &remote_store::RemoteServerRecord,
    def: &Value, import: &mut Import) -> Result<(), String>
{
    if fingerprint::authorized_cwd(home, &record.agent_id, def).is_err() {
        import.review_cwd(&record.agent_id, &record.server, SourceKind::Remote);
        return Ok(());
    }
    let secrets = remote_store::open(home, record).map_err(|_| "無法解密既有遠端工具紀錄。")?;
    // URL validation is local only; migration never connects to an endpoint or
    // refreshes a token. The existing encrypted per-agent record stays intact.
    crate::remote_mcp::url_policy::validate_remote_url(&secrets.url)
        .map_err(|_| "既有遠端工具端點格式有誤。")?;
    match fingerprint::of_mcp(home, &record.server, def, exe, Some(&secrets.url)) {
        Ok(fp) => import.add(&record.agent_id, &record.server, SourceKind::Remote, AuthMode::Company, fp),
        Err(_) => import.report.skip("invalid_remote_definition"),
    }
    Ok(())
}

fn collect_external(home: &Path, agent: &str, dir: &Path, import: &mut Import) -> Result<(), String> {
    pin_external_cwds(home, agent, dir)?;
    // Match the runtime's preset-resolved agent artifact, when present.
    let raw = match duduclaw_core::agent_toml::read_effective_text(dir) {
        Ok(raw) if raw.len() <= 4 * 1024 * 1024 && raw.parse::<toml::Table>().is_ok() => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => { import.report.skip("unreadable_agent_config"); return Ok(()); }
    };
    let sections = duduclaw_core::agent_toml::parse(&raw);
    // Check the source before the runtime parser can discard an invalid cwd or
    // resolve it into a different representation. Preserve the source artifact.
    let mut rejected = BTreeSet::new();
    for entry in &sections.mcp.external {
        let Some(cwd) = &entry.cwd else { continue; };
        let name = entry.name.as_deref().filter(|name| !name.trim().is_empty())
            .or_else(|| entry.preset.as_deref().map(str::trim).filter(|name| !name.is_empty()));
        let Some(name) = name.filter(|name| company_tools::is_valid_server_name(name)) else { continue; };
        if fingerprint::authorized_cwd(home, agent, &json!({"cwd":cwd})).is_err() {
            import.review_cwd(agent, name, SourceKind::External);
            rejected.insert(name.to_owned());
        }
    }
    let external = crate::mcp_external::parse_external_servers(&sections);
    for _ in external.len()..sections.mcp.external.len() { import.report.skip("inactive_external_definition"); }
    for server in external {
        if rejected.contains(&server.name) { continue; }
        if fingerprint::authorized_cwd(home, agent, &server.registration_definition).is_err() {
            import.review_cwd(agent, &server.name, SourceKind::External);
            continue;
        }
        match crate::company_tools_gate::external_fingerprint(home, agent, &server) {
            Some(fp) => import.add(agent, &server.name, SourceKind::External,
                if !server.env.is_empty() || !server.headers.is_empty() || server.bearer_token.is_some()
                    { AuthMode::Company } else { AuthMode::None }, fp),
            None => import.report.skip("invalid_external_definition"),
        }
    }
    Ok(())
}

fn collect_snapshots(home: &Path, import: &mut Import) {
    for (server, agent) in &import.assignments {
        let path = home.join(SNAPSHOT_DIR).join(agent).join(format!("{server}.json"));
        let snapshot = match regular_text(&path) {
            Ok(None) => continue,
            Ok(Some(raw)) => serde_json::from_str::<ToolsSnapshot>(&raw).ok(),
            Err(()) => None,
        };
        let Some(snapshot) = snapshot else { import.report.skip("invalid_snapshot"); continue; };
        let observed = chrono::DateTime::parse_from_rfc3339(&snapshot.observed_at).ok();
        if snapshot.server != *server || observed.is_none() || snapshot.tools.len() > 500
            || snapshot.seen_by.trim().is_empty() || snapshot.seen_by.contains('\0')
            || snapshot.tools.iter().any(|t| t.name.trim().is_empty() || t.name.contains('\0'))
        { import.report.skip("invalid_snapshot"); continue; }
        let newer = import.snapshots.get(server).is_none_or(|old|
            observed > chrono::DateTime::parse_from_rfc3339(&old.observed_at).ok());
        if newer { import.snapshots.insert(server.clone(), snapshot); }
    }
}

#[cfg(test)]
#[path = "company_tools_migrate_tests.rs"]
mod tests;
