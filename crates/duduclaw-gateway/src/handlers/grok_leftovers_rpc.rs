//! Explicit cleanup of pre-isolation Grok data. No client-supplied paths,
//! content reads, prefix matching, or automatic deletion.
use super::*;
use crate::fs_safe::{EntryKind, SafeDir};
use duduclaw_auth::acl::ContextOrigin;
use duduclaw_auth::mfa::MigrationConfirmationSession;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

const REFUSED: &str = "Grok cleanup requires a current administrator dashboard session.";
const FAILED: &str = "Grok cleanup could not be completed safely. Scan again.";
const TTL: std::time::Duration = std::time::Duration::from_secs(300);
const MAX_ENTRIES: usize = 100_000;

pub(super) fn owns(method: &str) -> bool {
    method.split('.').next() == Some("grok_leftovers")
        || method.split('.').take(2).eq(["system", "grok_leftovers"])
}

fn dashboard_actor(ctx: &UserContext) -> Result<(), &'static str> {
    if ctx.origin != ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
        || !ctx.is_admin() || ctx.must_change_password || ctx.user_id == "system" {
        return Err(REFUSED);
    }
    Ok(())
}

fn authorize_purge(ctx: &UserContext, proof: Option<&MigrationConfirmationSession>, csrf: &[u8; 32], now: i64)
    -> Result<(), &'static str> {
    dashboard_actor(ctx)?;
    super::isolation_connectors_rpc::authorize_step_up(proof, &ctx.user_id, csrf, now)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
struct Counts { directories: u64, files: u64, bytes: u64 }
impl Counts {
    fn add(&mut self, other: &Self) {
        self.directories += other.directories;
        self.files += other.files;
        self.bytes += other.bytes;
    }
}

#[derive(serde::Serialize)]
struct Row { agent_id: String, kind: &'static str, counts: Counts }

struct Target {
    // Pinned at scan time. Purge never reconstructs a target from RPC input.
    parent: SafeDir,
    name: String,
    manifest: Vec<String>,
    counts: Counts,
}
struct Scan {
    targets: Vec<Target>,
    rows: Vec<Row>,
    total: Counts,
    memory_unverified: bool,
}
struct Ticket {
    home: PathBuf,
    user: String,
    session: String,
    epoch: u64,
    created: Instant,
    scan: Scan,
}
fn tickets() -> &'static Mutex<HashMap<String, Ticket>> {
    static TICKETS: OnceLock<Mutex<HashMap<String, Ticket>>> = OnceLock::new();
    TICKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn optional_dir(path: &Path) -> Result<Option<SafeDir>, String> {
    match SafeDir::open_nofollow(path, false) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(FAILED.into()),
    }
}

fn bounded_entries(dir: &SafeDir, remaining: &mut usize) -> Result<Vec<crate::fs_safe::EntryInfo>, String> {
    let (entries, more) = dir.list_bounded(*remaining).map_err(|_| FAILED)?;
    if more || entries.len() > *remaining { return Err(FAILED.into()); }
    *remaining -= entries.len();
    Ok(entries)
}

// Metadata only. A link or special file invalidates the whole scan/target.
// The manifest also detects replacements between scan and confirmation.
fn inventory(dir: &SafeDir, depth: usize, remaining: &mut usize, manifest: &mut Vec<String>) -> Result<Counts, String> {
    if depth > 64 { return Err(FAILED.into()); }
    let metadata = dir.metadata().map_err(|_| FAILED)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        manifest.push(format!("dir:{}:{}", metadata.dev(), metadata.ino()));
    }
    #[cfg(not(unix))]
    manifest.push(format!("dir:{:?}", metadata.created().ok()));
    let mut result = Counts { directories: 1, ..Counts::default() };
    for entry in bounded_entries(dir, remaining)? {
        manifest.push(format!("{:?}:{}:{}:{:?}", entry.kind, entry.name, entry.size,
            dir.modified(&entry.name).map_err(|_| FAILED)?));
        match entry.kind {
            EntryKind::Dir => {
                let child = dir.child_dir(&entry.name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
                result.add(&inventory(&child, depth + 1, remaining, manifest)?);
            }
            EntryKind::File if entry.nlink == 1 => {
                result.files += 1;
                result.bytes = result.bytes.checked_add(entry.size).ok_or(FAILED)?;
            }
            _ => return Err(FAILED.into()),
        }
    }
    manifest.push("end".into());
    Ok(result)
}

fn scan(home: &Path, user_home: &Path, override_home: Option<&str>) -> Result<Scan, String> {
    let mut scan = Scan { targets: vec![], rows: vec![], total: Counts::default(), memory_unverified: false };
    let Some(home_dir) = optional_dir(home)? else { return Err(FAILED.into()); };
    let Some(agents) = home_dir.child_dir("agents", false).map_err(|_| FAILED)? else { return Ok(scan); };
    let mut remaining = MAX_ENTRIES;
    let mut seen = BTreeSet::new();
    for agent in bounded_entries(&agents, &mut remaining)? {
        if agent.kind != EntryKind::Dir || !duduclaw_core::is_valid_agent_id(&agent.name)
            || duduclaw_core::is_internal_agent_dir(&agent.name) { continue; }
        let agent_dir = agents.child_dir(&agent.name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
        if !agent_dir.entry("agent.toml").map_err(|_| FAILED)?
            .is_some_and(|entry| entry.kind == EntryKind::File && entry.nlink == 1) { continue; }
        let cwd = home.join("agents").join(&agent.name);
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&cwd)?;
        let configured = crate::runtime::grok::session_files::grok_home(user_home, override_home, &cwd);
        // Old installations used both the host home and an agent-local home.
        for root in BTreeSet::from([user_home.join(".grok"), configured, cwd.join(".grok")]) {
            if !seen.insert((root.clone(), encoded.clone())) { continue; }
            let Some(root_dir) = optional_dir(&root)? else { continue; };
            // Grok memory-v2 uses a repository identity (shared across clones),
            // not encoded cwd. Until that mapping has verified ownership evidence,
            // report incomplete coverage and never guess a slug/hash to delete.
            if let Some(memory) = root_dir.child_dir("memory-v2", false).map_err(|_| FAILED)? {
                if let Some(workspaces) = memory.child_dir("workspaces", false).map_err(|_| FAILED)? {
                    let (entries, _) = workspaces.list_bounded(1).map_err(|_| FAILED)?;
                    scan.memory_unverified |= !entries.is_empty();
                }
            }
            let Some(sessions) = root_dir.child_dir("sessions", false).map_err(|_| FAILED)? else { continue; };
            let Some(target) = sessions.child_dir(&encoded, false).map_err(|_| FAILED)? else { continue; };
            let mut manifest = vec![];
            let counts = inventory(&target, 0, &mut remaining, &mut manifest)?;
            scan.total.add(&counts);
            scan.rows.push(Row { agent_id: agent.name.clone(), kind: "sessions", counts: counts.clone() });
            scan.targets.push(Target { parent: sessions, name: encoded.clone(), manifest, counts });
            if scan.targets.len() > 256 { return Err(FAILED.into()); }
        }
    }
    Ok(scan)
}

fn current_scan(home: &Path) -> Result<Scan, String> {
    let user_home = crate::runtime::grok::resolve_user_home(home, std::env::var("HOME").ok().as_deref());
    scan(home, &user_home, std::env::var("GROK_HOME").ok().as_deref())
}

fn check_target(target: &Target) -> Result<(), String> {
    let dir = target.parent.child_dir(&target.name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
    let mut manifest = vec![];
    let mut remaining = MAX_ENTRIES;
    let counts = inventory(&dir, 0, &mut remaining, &mut manifest)?;
    if counts != target.counts || manifest != target.manifest { return Err(FAILED.into()); }
    Ok(())
}

// Count only successful unlinks, including partial failure. All operations use
// no-follow handles; unlinking a raced-in symlink cannot affect its referent.
fn remove_target(parent: &SafeDir, name: &str, depth: usize, deleted: &mut Counts, remaining: &mut usize)
    -> Result<(), String> {
    if depth > 64 { return Err(FAILED.into()); }
    let dir = parent.child_dir(name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
    for entry in bounded_entries(&dir, remaining)? {
        match entry.kind {
            EntryKind::Dir => remove_target(&dir, &entry.name, depth + 1, deleted, remaining)?,
            EntryKind::File if entry.nlink == 1 => {
                dir.remove_file(&entry.name).map_err(|_| FAILED)?;
                deleted.files += 1;
                deleted.bytes += entry.size;
            }
            _ => return Err(FAILED.into()),
        }
    }
    drop(dir);
    parent.remove_empty_dir(name).map_err(|_| FAILED)?;
    deleted.directories += 1;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeRequest { scan_id: String, step_up_csrf: [u8; 32] }

impl MethodHandler {
    pub(crate) async fn handle_grok_leftovers(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if dashboard_actor(ctx).is_err() { return WsFrame::error_response("", REFUSED); }
        let Ok(session) = crate::google_personal::session_for(&ctx.user_id) else {
            return WsFrame::error_response("", REFUSED);
        };
        let Some(db) = self.user_db.read().await.clone() else { return WsFrame::error_response("", REFUSED); };
        let (home, ctx, method) = (self.home_dir.clone(), ctx.clone(), method.to_owned());
        match tokio::task::spawn_blocking(move || serve(&home, &db, &ctx, &session, &method, params)).await {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(e)) => WsFrame::error_response("", e),
            Err(_) => WsFrame::error_response("", FAILED),
        }
    }
}

fn serve(home: &Path, db: &UserDb, ctx: &UserContext, session: &str, method: &str, params: Value) -> Result<Value, String> {
    dashboard_actor(ctx)?;
    super::system_update_config::require_live_admin_at_commit(home, ctx)?;
    match method {
        "grok_leftovers.scan" | "system.grok_leftovers.scan" => {
            if !params.as_object().is_some_and(|p| p.is_empty()) { return Err(FAILED.into()); }
            let scan = current_scan(home)?;
            let id = uuid::Uuid::new_v4().to_string();
            let result = json!({ "scan_id": id, "rows": scan.rows, "total": scan.total,
                "memory_unverified": scan.memory_unverified, "expires_in_seconds": 300 });
            let mut cache = tickets().lock().map_err(|_| FAILED)?;
            cache.retain(|_, ticket| ticket.created.elapsed() < TTL
                && !(ticket.home == home && ticket.user == ctx.user_id && ticket.session == session));
            if cache.len() >= 16 { return Err(FAILED.into()); }
            cache.insert(id, Ticket { home: home.to_owned(), user: ctx.user_id.clone(), session: session.into(),
                epoch: ctx.credential_epoch, created: Instant::now(), scan });
            Ok(result)
        }
        "grok_leftovers.purge" | "system.grok_leftovers.purge" => {
            let input: PurgeRequest = serde_json::from_value(params).map_err(|_| FAILED)?;
            let authorize = || -> Result<(), String> {
                super::system_update_config::require_live_admin_at_commit(home, ctx)?;
                let now = Utc::now().timestamp();
                let proof = db.migration_confirmation_session(&ctx.user_id, session, ctx.credential_epoch, now)
                    .map_err(|_| REFUSED)?;
                authorize_purge(ctx, proof.as_ref(), &input.step_up_csrf, now).map_err(str::to_owned)
            };
            authorize()?;
            let ticket = {
                let mut cache = tickets().lock().map_err(|_| FAILED)?;
                let ticket = cache.get(&input.scan_id).ok_or(FAILED)?;
                if ticket.home != home || ticket.user != ctx.user_id || ticket.session != session
                    || ticket.epoch != ctx.credential_epoch || ticket.created.elapsed() >= TTL { return Err(FAILED.into()); }
                cache.remove(&input.scan_id).ok_or(FAILED)?
            };
            // Preflight every target before deleting any. A changed tree needs
            // another scan and confirmation; the ticket is single-use.
            for target in &ticket.scan.targets { check_target(target)?; }
            db.log_action(Some(&ctx.user_id), "grok_leftovers.purge_requested", None,
                Some(&serde_json::to_string(&ticket.scan.total).map_err(|_| FAILED)?), None).map_err(|_| FAILED)?;
            let mut deleted = Counts::default();
            let mut failed = false;
            let mut remaining = MAX_ENTRIES;
            for target in &ticket.scan.targets {
                if authorize().and_then(|_| check_target(target))
                    .and_then(|_| remove_target(&target.parent, &target.name, 0, &mut deleted, &mut remaining)).is_err() {
                    failed = true;
                    break;
                }
            }
            let result = json!({ "deleted": deleted, "complete": !failed, "memory_unverified": ticket.scan.memory_unverified });
            db.log_action(Some(&ctx.user_id), "grok_leftovers.purged", None,
                Some(&result.to_string()), None).map_err(|_| FAILED)?;
            Ok(result)
        }
        _ => Err(REFUSED.into()),
    }
}

pub(super) async fn doctor_check(home: &Path) -> Value {
    let language = crate::prompt_identity::read_default_language(home).await;
    let path = home.to_owned();
    let result = tokio::task::spawn_blocking(move || current_scan(&path)).await;
    let (status, message) = match result {
        Ok(Ok(scan)) => {
            let status = if scan.total.directories > 0 || scan.memory_unverified { "warn" } else { "pass" };
            let message = match language.as_deref() {
                Some("en") => format!("Grok: {} directories, {} files, {} bytes. Scan and confirm cleanup in system health. Workspace memory ownership is not verified; memory is retained.", scan.total.directories, scan.total.files, scan.total.bytes),
                Some("ja") | Some("ja-JP") => format!("Grok：{} フォルダー、{} ファイル、{} バイト。システム診断でスキャンして削除を確認してください。ワークスペースメモリの所有関係は未確認のため保持します。", scan.total.directories, scan.total.files, scan.total.bytes),
                _ => format!("Grok：{} 個資料夾、{} 個檔案、{} 位元組。可在系統健康頁掃描並確認清除。工作區記憶的歸屬尚未驗證，因此保留。", scan.total.directories, scan.total.files, scan.total.bytes),
            };
            (status, message)
        }
        _ => ("warn", match language.as_deref() {
            Some("en") => "Grok leftovers could not be checked safely. Nothing was deleted.",
            Some("ja") | Some("ja-JP") => "Grok の旧データを安全に確認できませんでした。削除は行っていません。",
            _ => "無法安全檢查 Grok 舊紀錄，未刪除任何資料。",
        }.into()),
    };
    json!({ "name": "grok_leftovers", "status": status, "message": message, "can_repair": false })
}
