//! Explicit cleanup of pre-isolation Grok data. No client-supplied paths,
//! content reads, prefix matching, or automatic deletion.
use super::*;
use crate::fs_safe::{EntryKind, SafeDir};
use duduclaw_auth::acl::ContextOrigin;
use duduclaw_auth::mfa::MigrationConfirmationSession;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

const REFUSED: &str = "只有目前登入的管理員可以查看或清除 Grok 舊紀錄。";
const FAILED: &str = "無法安全完成這次操作，請重新掃描後再試。";
/// A symlink, special file, or hard link. The target is left in place.
const UNSAFE: &str = "unsafe";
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
    /// A link or shared file was seen. That folder is not a purge target.
    links_refused: bool,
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
            // Do not open it. The caller drops this whole folder.
            _ => return Err(UNSAFE.into()),
        }
    }
    manifest.push("end".into());
    Ok(result)
}

/// A real directory, or absence. A link or special file is `UNSAFE` and is
/// not opened.
fn owned_dir(parent: &SafeDir, name: &str) -> Result<Option<SafeDir>, String> {
    match parent.entry(name).map_err(|_| FAILED)? {
        None => Ok(None),
        Some(entry) if entry.kind == EntryKind::Dir => parent.child_dir(name, false).map_err(|_| FAILED),
        Some(_) => Err(UNSAFE.into()),
    }
}

fn skip_unsafe(scan: &mut Scan, result: Result<Option<SafeDir>, String>) -> Result<Option<SafeDir>, String> {
    match result {
        Err(e) if e == UNSAFE => {
            scan.links_refused = true;
            Ok(None)
        }
        other => other,
    }
}

fn scan(home: &Path, user_home: &Path, override_home: Option<&str>) -> Result<Scan, String> {
    let mut scan = Scan {
        targets: vec![], rows: vec![], total: Counts::default(),
        memory_unverified: false, links_refused: false,
    };
    let Some(home_dir) = optional_dir(home)? else { return Err(FAILED.into()); };
    let Some(agents) = skip_unsafe(&mut scan, owned_dir(&home_dir, "agents"))? else { return Ok(scan); };
    let mut remaining = MAX_ENTRIES;
    let mut seen = BTreeSet::new();
    for agent in bounded_entries(&agents, &mut remaining)? {
        if agent.kind != EntryKind::Dir || !duduclaw_core::is_valid_agent_id(&agent.name)
            || duduclaw_core::is_internal_agent_dir(&agent.name) { continue; }
        let Some(agent_dir) = skip_unsafe(&mut scan, owned_dir(&agents, &agent.name))? else { continue; };
        match agent_dir.entry("agent.toml").map_err(|_| FAILED)? {
            Some(entry) if entry.kind == EntryKind::File && entry.nlink == 1 => {}
            // A link or shared marker is not an employee. Leave the folder and say so.
            Some(_) => {
                scan.links_refused = true;
                continue;
            }
            None => continue,
        }
        let cwd = home.join("agents").join(&agent.name);
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&cwd).map_err(|_| FAILED)?;
        let configured = crate::runtime::grok::session_files::grok_home(user_home, override_home, &cwd);
        // Old installations used both the host home and an agent-local home.
        for root in BTreeSet::from([user_home.join(".grok"), configured, cwd.join(".grok")]) {
            if !seen.insert((root.clone(), encoded.clone())) { continue; }
            let Some(root_dir) = optional_dir(&root)? else { continue; };
            // Grok memory-v2 uses a repository identity (shared across clones),
            // not encoded cwd. Until that mapping has verified ownership evidence,
            // report incomplete coverage and never guess a slug/hash to delete.
            if let Some(memory) = skip_unsafe(&mut scan, owned_dir(&root_dir, "memory-v2"))? {
                if let Some(workspaces) = skip_unsafe(&mut scan, owned_dir(&memory, "workspaces"))? {
                    let (entries, _) = workspaces.list_bounded(1).map_err(|_| FAILED)?;
                    scan.memory_unverified |= !entries.is_empty();
                }
            }
            let Some(sessions) = skip_unsafe(&mut scan, owned_dir(&root_dir, "sessions"))? else { continue; };
            let Some(target) = skip_unsafe(&mut scan, owned_dir(&sessions, &encoded))? else { continue; };
            let mut manifest = vec![];
            match inventory(&target, 0, &mut remaining, &mut manifest) {
                Err(e) if e == UNSAFE => scan.links_refused = true,
                Err(e) => return Err(e),
                Ok(counts) => {
                    scan.total.add(&counts);
                    scan.rows.push(Row { agent_id: agent.name.clone(), kind: "sessions", counts: counts.clone() });
                    scan.targets.push(Target { parent: sessions, name: encoded.clone(), manifest, counts });
                    if scan.targets.len() > 256 { return Err(FAILED.into()); }
                }
            }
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
    let counts = inventory(&dir, 0, &mut remaining, &mut manifest).map_err(|_| FAILED)?;
    if counts != target.counts || manifest != target.manifest { return Err(FAILED.into()); }
    Ok(())
}

// Count only successful unlinks, including partial failure. A link or shared
// file stops this folder; the entry is left in place and is never opened.
fn remove_target(parent: &SafeDir, name: &str, depth: usize, deleted: &mut Counts, remaining: &mut usize)
    -> Result<(), String> {
    if depth > 64 { return Err(FAILED.into()); }
    let dir = parent.child_dir(name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
    for entry in bounded_entries(&dir, remaining)? {
        match entry.kind {
            EntryKind::Dir => remove_target(&dir, &entry.name, depth + 1, deleted, remaining)?,
            EntryKind::File if entry.nlink == 1 => {
                // Re-check immediately. unlinkat does not follow, and a link
                // that appeared after the listing is left in place.
                match dir.entry(&entry.name).map_err(|_| FAILED)? {
                    Some(fresh) if fresh.kind == EntryKind::File && fresh.nlink == 1 => {
                        dir.remove_file(&entry.name).map_err(|_| FAILED)?;
                        deleted.files += 1;
                        deleted.bytes = deleted.bytes.checked_add(fresh.size).ok_or(FAILED)?;
                    }
                    _ => return Err(FAILED.into()),
                }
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
                "memory_unverified": scan.memory_unverified, "links_refused": scan.links_refused,
                "expires_in_seconds": 300 });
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
            let result = json!({ "deleted": deleted, "complete": !failed,
                "memory_unverified": ticket.scan.memory_unverified, "links_refused": ticket.scan.links_refused });
            db.log_action(Some(&ctx.user_id), "grok_leftovers.purged", None,
                Some(&result.to_string()), None).map_err(|_| FAILED)?;
            Ok(result)
        }
        _ => Err(REFUSED.into()),
    }
}

fn doctor_message(language: Option<&str>, scan: &Scan, found: bool) -> String {
    let (mut message, memory, links) = match language {
        Some("en") => (
            if found {
                format!("Old Grok data: {} folders, {} files, {} bytes. Review it on the health page before deleting.", scan.total.directories, scan.total.files, scan.total.bytes)
            } else {
                "No old Grok data from DuDuClaw employees.".to_string()
            },
            "Workspace memory could not be matched to an employee, so it was left in place.",
            "A link or shared file was found. Those folders were left in place.",
        ),
        Some("ja") | Some("ja-JP") => (
            if found {
                format!("古い Grok データ：フォルダー {}、ファイル {}、{} バイト。削除する前にシステム診断で内容を確認してください。", scan.total.directories, scan.total.files, scan.total.bytes)
            } else {
                "DuDuClaw の社員に対応する古い Grok データはありません。".to_string()
            },
            "ワークスペースメモリを社員のフォルダーと照合できなかったため、残しています。",
            "リンクまたは共有ファイルがあったため、そのフォルダーは残しています。",
        ),
        _ => (
            if found {
                format!("Grok 舊紀錄：{} 個資料夾、{} 個檔案、{} 位元組。刪除前請先在系統健康頁確認。", scan.total.directories, scan.total.files, scan.total.bytes)
            } else {
                "沒有屬於 DuDuClaw 員工的 Grok 舊紀錄。".to_string()
            },
            "工作區記憶對不上員工資料夾，所以保留。",
            "發現連結或共用檔案，那些資料夾已保留。",
        ),
    };
    if scan.memory_unverified {
        message.push(' ');
        message.push_str(memory);
    }
    if scan.links_refused {
        message.push(' ');
        message.push_str(links);
    }
    message
}

pub(super) async fn doctor_check(home: &Path) -> Value {
    let language = crate::prompt_identity::read_default_language(home).await;
    let path = home.to_owned();
    let result = tokio::task::spawn_blocking(move || current_scan(&path)).await;
    let (status, message) = match result {
        Ok(Ok(scan)) => {
            let found = scan.total.directories > 0 || scan.total.files > 0;
            let status = if found || scan.memory_unverified || scan.links_refused { "warn" } else { "pass" };
            let message = doctor_message(language.as_deref(), &scan, found);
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    const SESSION: &str = "21100000-0000-4000-8000-000000000009";
    const CSRF: [u8; 32] = [7; 32];

    struct Fix {
        _root: crate::fs_safe::GatewayTestHome,
        home: PathBuf,
        user_home: PathBuf,
        handler: MethodHandler,
        db: Arc<UserDb>,
        admin: UserContext,
    }

    async fn fix() -> Fix {
        let root = crate::fs_safe::gateway_test_home();
        let user_home = root.path().to_path_buf();
        let home = user_home.join(".duduclaw");
        std::fs::create_dir_all(&home).unwrap();
        let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let user = db.create_user("admin@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
        let raw = rusqlite::Connection::open(home.join("users.db")).unwrap();
        raw.execute(
            "INSERT INTO mfa_credentials(user_id,secret_enc,last_step) VALUES(?1,'test-only-unusable-secret',0)",
            [&user.id],
        ).unwrap();
        let mut admin = db.live_user_context(&user.id).unwrap().unwrap();
        admin.origin = ContextOrigin::DashboardSession;
        raw.execute(
            "INSERT INTO migration_dashboard_proofs(user_id,session_hash,epoch,verified_at,csrf) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                admin.user_id,
                format!("{:x}", sha2::Sha256::digest(SESSION.as_bytes())),
                admin.credential_epoch,
                chrono::Utc::now().timestamp(),
                CSRF.as_slice(),
            ],
        ).unwrap();
        let handler = MethodHandler::new(home.clone()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"grok-leftover-test-secret-1234567890"))).await;
        Fix { _root: root, home, user_home, handler, db, admin }
    }

    fn agent_dir(home: &Path, id: &str) -> PathBuf {
        let dir = home.join("agents").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "name = \"employee\"\n").unwrap();
        dir
    }

    fn session_dir(user_home: &Path, agent_dir: &Path) -> PathBuf {
        let encoded = crate::runtime::grok::session_files::encoded_cwd(agent_dir).unwrap();
        let dir = user_home.join(".grok").join("sessions").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn call(fix: &Fix, ctx: &UserContext, method: &str, params: Value) -> WsFrame {
        crate::google_personal::DASHBOARD_SESSION.scope(
            Some((ctx.user_id.clone(), SESSION.into())),
            fix.handler.handle_grok_leftovers(method, params, ctx),
        ).await
    }

    fn denied(frame: WsFrame) {
        assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
    }

    fn payload(frame: WsFrame) -> Value {
        match frame {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected a result, got {other:?}"),
        }
    }

    fn purge_body(scan_id: &str) -> Value {
        json!({ "scan_id": scan_id, "step_up_csrf": CSRF.to_vec() })
    }

    #[tokio::test]
    async fn scan_lists_only_duduclaw_agent_dirs() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let session = session_dir(&fix.user_home, &writer);
        std::fs::write(session.join("note.txt"), "TRANSCRIPT-SECRET").unwrap();
        let scratch = fix.home.join("agents").join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let scratch_note = session_dir(&fix.user_home, &scratch).join("draft.txt");
        std::fs::write(&scratch_note, "NOT-AN-EMPLOYEE").unwrap();
        let internal = agent_dir(&fix.home, "_cache");
        std::fs::write(session_dir(&fix.user_home, &internal).join("cache.txt"), "INTERNAL-SECRET").unwrap();
        let foreign = fix.user_home.join(".grok").join("sessions").join("personal-notes");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("mine.txt"), "FOREIGN-SECRET").unwrap();
        let memory = fix.user_home.join(".grok").join("memory-v2").join("workspaces").join("repo");
        std::fs::create_dir_all(&memory).unwrap();
        std::fs::write(memory.join("fact.txt"), "MEMORY-SECRET").unwrap();

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        for secret in ["TRANSCRIPT-SECRET", "NOT-AN-EMPLOYEE", "INTERNAL-SECRET", "FOREIGN-SECRET", "MEMORY-SECRET"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(scan["rows"].as_array().unwrap().len(), 1);
        assert_eq!(scan["rows"][0]["agent_id"], "writer");
        assert_eq!(scan["rows"][0]["kind"], "sessions");
        assert_eq!(scan["total"]["files"], 1_u64);
        assert_eq!(scan["total"]["bytes"], "TRANSCRIPT-SECRET".len() as u64);
        assert_eq!(scan["memory_unverified"], true);
        assert_eq!(scan["links_refused"], false);
        assert!(scan.get("scan_id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()));

        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(purged["complete"], true);
        assert_eq!(purged["deleted"]["files"], 1_u64);
        assert!(!session.join("note.txt").exists());
        assert_eq!(std::fs::read_to_string(foreign.join("mine.txt")).unwrap(), "FOREIGN-SECRET");
        assert_eq!(std::fs::read_to_string(memory.join("fact.txt")).unwrap(), "MEMORY-SECRET");
        assert_eq!(std::fs::read_to_string(&scratch_note).unwrap(), "NOT-AN-EMPLOYEE");
        let internal_note = fix.user_home.join(".grok/sessions")
            .join(crate::runtime::grok::session_files::encoded_cwd(&fix.home.join("agents/_cache")).unwrap())
            .join("cache.txt");
        assert_eq!(std::fs::read_to_string(internal_note).unwrap(), "INTERNAL-SECRET");
        let audit = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purged"), 10).unwrap();
        let detail = audit.first().unwrap().detail.as_deref().unwrap();
        assert!(detail.contains("\"files\":1") || detail.contains("\"files\": 1"));
        assert!(!detail.contains("TRANSCRIPT-SECRET"));
        assert!(!detail.contains("MEMORY-SECRET"));
        assert_eq!(super::super::dashboard_scope::minimum_role("system.grok_leftovers.scan"), Some(UserRole::Admin));
        assert_eq!(super::super::dashboard_scope::minimum_role("grok_leftovers.purge"), Some(UserRole::Admin));
    }

    #[tokio::test]
    async fn purge_requires_admin_step_up() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap().to_owned();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", json!({"scan_id": scan_id})).await);
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", json!({"scan_id": scan_id, "step_up_csrf": [8u8; 32].to_vec()})).await);
        let mut employee = fix.admin.clone();
        employee.role = UserRole::Employee;
        denied(call(&fix, &employee, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        let member = fix.db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
        let mut member = fix.db.live_user_context(&member.id).unwrap().unwrap();
        member.origin = ContextOrigin::DashboardSession;
        denied(call(&fix, &member, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        let raw = rusqlite::Connection::open(fix.home.join("users.db")).unwrap();
        raw.execute("UPDATE migration_dashboard_proofs SET verified_at=0", []).unwrap();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
        assert!(fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purge_requested"), 10).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purge_never_follows_symlink() {
        use std::os::unix::fs::symlink;
        let fix = fix().await;
        let outside = fix.user_home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "OUTSIDE-SECRET").unwrap();
        let writer = agent_dir(&fix.home, "writer");
        let session = session_dir(&fix.user_home, &writer);
        std::fs::write(session.join("local.txt"), "local-body").unwrap();
        let linked = agent_dir(&fix.home, "linked");
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&linked).unwrap();
        let link_path = fix.user_home.join(".grok").join("sessions").join(&encoded);
        symlink(&outside, &link_path).unwrap();

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        assert!(!text.contains("OUTSIDE-SECRET"), "{text}");
        assert!(!text.contains("local-body"), "{text}");
        assert_eq!(scan["links_refused"], true);
        assert_eq!(scan["rows"].as_array().unwrap().len(), 1);
        assert_eq!(scan["rows"][0]["agent_id"], "writer");
        symlink(outside.join("keep"), session.join("escape")).unwrap();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(std::fs::read_to_string(outside.join("keep")).unwrap(), "OUTSIDE-SECRET");
        assert_eq!(std::fs::read_to_string(session.join("local.txt")).unwrap(), "local-body");
        assert!(link_path.symlink_metadata().unwrap().file_type().is_symlink());
    }

    #[tokio::test]
    async fn member_key_rejected() {
        let fix = fix().await;
        std::fs::write(fix.home.join("config.toml"), "[member_api_keys]\nenabled=true\nrate_per_minute=30\n").unwrap();
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let member = fix.db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
        let member = fix.db.live_user_context(&member.id).unwrap().unwrap();
        let issued = fix.db.member_key_create(&member.user_id, "phone", 30, member.credential_epoch, false, &[]).unwrap();
        let key = crate::member_keys::authenticate(&fix.home, &fix.db, &issued.secret).unwrap();
        let frame = fix.handler.handle("system.grok_leftovers.scan", json!({}), &key).await;
        match frame {
            WsFrame::Response { ok: false, error: Some(error), .. } => {
                assert_eq!(error["code"], "member_key_forbidden");
            }
            other => panic!("expected a member-key refusal, got {other:?}"),
        }
        let mut admin_key = fix.admin.clone();
        admin_key.member_key_id = Some("member-key".into());
        denied(call(&fix, &admin_key, "system.grok_leftovers.purge", purge_body("no-such-scan")).await);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
    }
}
