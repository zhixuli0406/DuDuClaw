//! Gateway-owned company Drive watches. No employee or extension write surface.
use super::*;
use crate::drive_watch::{CompanyDrive, DriveError, store::{self, DriveWatch}};
use duduclaw_security::audit::{AuditEvent, Severity};

pub(super) fn minimum_role(_method: &str) -> UserRole {
    UserRole::Admin
}

fn authorize(method: &str, ctx: &UserContext) -> Result<(), String> {
    if ctx.must_change_password { return Err("permission denied".into()); }
    acl::require_role(ctx, minimum_role(method))
}

fn audit(home: &Path, method: &str, ctx: &UserContext, status: &str, id: Option<&str>, count: usize) {
    crate::security_autopilot::audit_and_emit(home, &AuditEvent::new(
        "drive_watch", "dashboard", Severity::Info,
        json!({"actor_user_id":ctx.user_id,"method":method,"status":status,"watch_id":id,"count":count}),
    ));
}

/// Audit the final list response, including denials by gates before dispatch.
pub(super) fn audit_list_response(home: &Path, ctx: &UserContext, frame: &WsFrame) -> Result<(), String> {
    let (status, count) = match frame {
        WsFrame::Response { ok: true, payload: Some(payload), .. } => (
            "ok", payload.get("watches").and_then(Value::as_array).map_or(0, Vec::len),
        ),
        _ => ("refused", 0),
    };
    crate::security_autopilot::try_audit_and_emit(home, &AuditEvent::new(
        "drive_watch", "dashboard", Severity::Info,
        json!({"actor_user_id":ctx.user_id,"method":"drive_watch.list","status":status,"watch_id":null,"count":count}),
    ))
}

fn error_code(error: DriveError) -> &'static str {
    match error {
        DriveError::Auth => "reconnect",
        DriveError::ConnectionChanged => "connection_changed",
        DriveError::Unavailable => "unavailable",
        DriveError::InvalidResponse => "invalid_response",
        DriveError::NotFolder => "not_folder",
        DriveError::Capacity => "capacity",
    }
}

/// Explicit DTO: cursor, connection identity, membership and receipts stay private.
fn public_watch(watch: &DriveWatch) -> Value {
    let reason = [DriveError::Auth, DriveError::ConnectionChanged, DriveError::Unavailable,
        DriveError::InvalidResponse, DriveError::NotFolder, DriveError::Capacity]
        .into_iter().find(|error| watch.last_error.as_deref() == Some(error.message()))
        .map(error_code).or_else(|| (watch.last_error.as_deref() == Some(store::LEGACY_RECREATE)).then_some("recreate"));
    json!({"id":watch.id,"folder_id":watch.folder_id,"folder_name":watch.folder_name,
        "state":watch.state,"last_ok":watch.last_ok,"last_error":watch.last_error,
        "error_code":reason,"backoff_secs":watch.backoff_secs,"next_poll_at":watch.next_poll_at})
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AddParams { folder_id: String }
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IdParams { id: String }

impl MethodHandler {
    pub(crate) async fn handle_drive_watch_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(error) = authorize(method, ctx) {
            if method != "drive_watch.list" {
                audit(&self.home_dir, method, ctx, "refused", None, 0);
            }
            return WsFrame::error_response("", &error);
        }
        let result = self.drive_watch_operation(method, params, ctx).await;
        // List audit lives at the outer RPC boundary so early denials count too.
        if method != "drive_watch.list" {
            let id = result.as_ref().ok().and_then(|value| value.get("id")).and_then(Value::as_str);
            audit(&self.home_dir, method, ctx, if result.is_ok() { "ok" } else { "failed" }, id, 0);
        }
        match result {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => WsFrame::error_response("", &error),
        }
    }

    async fn drive_watch_operation(&self, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
        match method {
            "drive_watch.list" => {
                let watches = store::load_all(&self.home_dir)?;
                let connection_error = CompanyDrive::check_connection(&self.home_dir).await.err().map(error_code);
                let live = self.live_context(ctx).await.map_err(|_| "permission denied")?;
                authorize(method, &live)?;
                Ok(json!({"watches":watches.iter().map(public_watch).collect::<Vec<_>>(),
                    "limit":store::MAX_WATCHES,"connection_error":connection_error}))
            }
            "drive_watch.add" => {
                let args: AddParams = serde_json::from_value(params).map_err(|_| "invalid Drive watch parameters")?;
                if !store::valid_id(&args.folder_id) { return Err("invalid Drive folder id".into()); }
                if store::load_all(&self.home_dir)?.len() >= store::MAX_WATCHES { return Err("Drive watch limit reached".into()); }
                // prepare_watch checks files.get's exact folder MIME before
                // requesting a start token, capturing the baseline, or writing.
                let watch = CompanyDrive::prepare_watch(&self.home_dir, &args.folder_id, &ctx.user_id)
                    .await.map_err(|error| format!("drive_watch.{}", error_code(error)))?;
                // The network round trip must not outlive the caller's authority.
                let live = self.live_context(ctx).await.map_err(|_| "permission denied")?;
                authorize(method, &live)?;
                store::insert(&self.home_dir, watch.clone())?;
                Ok(json!({"id":watch.id,"watch":public_watch(&watch)}))
            }
            "drive_watch.remove" | "drive_watch.resume" => {
                let args: IdParams = serde_json::from_value(params).map_err(|_| "invalid Drive watch parameters")?;
                if !store::valid_id(&args.id) { return Err("invalid Drive watch id".into()); }
                if method == "drive_watch.remove" {
                    let removed = store::remove(&self.home_dir, &args.id)?.is_some();
                    Ok(json!({"id":args.id,"removed":removed}))
                } else {
                    let watch = store::get(&self.home_dir, &args.id)?.ok_or("Drive watch not found")?;
                    CompanyDrive::verify_watch(&self.home_dir, &watch).await
                        .map_err(|error| format!("drive_watch.{}", error_code(error)))?;
                    let live = self.live_context(ctx).await.map_err(|_| "permission denied")?;
                    authorize(method, &live)?;
                    let resumed = store::resume(&self.home_dir, &watch)?;
                    Ok(json!({"id":args.id,"watch":public_watch(&resumed)}))
                }
            }
            _ => Err("unknown Drive watch method".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive_watch;

    struct Fixture {
        _dir: crate::fs_safe::GatewayTestHome,
        home: PathBuf,
        handler: MethodHandler,
        db: Arc<UserDb>,
        bob: UserContext,
    }

    async fn fixture() -> Fixture {
        let dir = crate::fs_safe::gateway_private_test_home();
        let home = dir.path().to_path_buf();
        duduclaw_core::identity_token::ensure_key(&home).unwrap();
        std::fs::write(home.join("config.toml"), "[general]\ndefault_agent = \"dudu\"\n").unwrap();
        let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let user = db.create_user("manager@test.invalid", "Manager", "isolated-test-password", UserRole::Manager).unwrap();
        let mut bob = UserContext::admin_fallback();
        bob.user_id = user.id;
        bob.role = UserRole::Manager;
        let handler = MethodHandler::new(home.clone()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"drive-watch-test-secret-at-least-32-bytes"))).await;
        Fixture { _dir: dir, home, handler, db, bob }
    }

    fn admin(f: &Fixture) -> UserContext {
        let user = f.db.create_user("admin@test.invalid", "Admin", "isolated-test-password", UserRole::Admin).unwrap();
        let mut ctx = UserContext::admin_fallback();
        ctx.user_id = user.id;
        ctx
    }

    #[tokio::test]
    async fn add_admin_only() {
        let f = fixture().await;
        for role in [UserRole::Employee, UserRole::Manager] {
            f.db.update_user(&f.bob.user_id, None, Some(role), None).unwrap();
            let frame = f.handler.handle("drive_watch.add", json!({"folder_id":"folder"}), &f.bob).await;
            assert!(matches!(frame, WsFrame::Response {ok:false, error:Some(ref e), ..}
                if e.as_str().is_some_and(|s| s.contains("permission denied"))), "{frame:?}");
        }
        assert!(!store::store_path(&f.home).exists());
        let root = admin(&f);
        assert!(authorize("drive_watch.add", &root).is_ok());
        let frame = f.handler.handle("drive_watch.add", json!({"folder_id":"../bad"}), &root).await;
        assert!(matches!(frame, WsFrame::Response {ok:false, error:Some(ref e), ..} if e == "invalid Drive folder id"));
        // A stale Admin JWT does not retain write authority after demotion.
        f.db.update_user(&root.user_id, None, Some(UserRole::Manager), None).unwrap();
        let frame = f.handler.handle("drive_watch.add", json!({"folder_id":"folder"}), &root).await;
        assert!(matches!(frame, WsFrame::Response {ok:false, error:Some(ref e), ..}
            if e.as_str().is_some_and(|s| s.contains("permission denied"))));
    }

    #[test]
    fn folder_mime_checked() {
        let folder = json!({"id":"folder","name":"Reports","mimeType":"application/vnd.google-apps.folder","trashed":false});
        assert_eq!(drive_watch::checked_folder(&folder, "folder").unwrap().0, "Reports");
        for mime in [Value::Null, json!("text/plain"), json!("application/vnd.google-apps.shortcut"),
            json!("application/vnd.google-apps.folder.evil")] {
            let mut value = folder.clone();
            value["mimeType"] = mime;
            assert_eq!(drive_watch::checked_folder(&value, "folder"), Err(DriveError::NotFolder));
        }
        let mut trashed = folder.clone();
        trashed["trashed"] = json!(true);
        assert_eq!(drive_watch::checked_folder(&trashed, "folder"), Err(DriveError::NotFolder));
        assert_eq!(drive_watch::checked_folder(&folder, "other"), Err(DriveError::NotFolder));
    }

    #[tokio::test]
    async fn manager_cannot_list_or_modify() {
        let f = fixture().await;
        let watch = DriveWatch::new("folder".into(), "admin".into(), "private-connection".into(),
            "private-cursor".into(), chrono::Utc::now().to_rfc3339());
        store::insert(&f.home, watch.clone()).unwrap();
        for method in ["drive_watch.list", "drive_watch.add", "drive_watch.remove", "drive_watch.resume", "drive_watch.future"] {
            assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
            assert!(authorize(method, &f.bob).is_err());
            let frame = f.handler.handle(method, json!({"id":watch.id}), &f.bob).await;
            assert!(matches!(frame, WsFrame::Response {ok:false, error:Some(ref e), ..}
                if e.as_str().is_some_and(|s| s.contains("permission denied"))), "{frame:?}");
        }
        assert_eq!(store::get(&f.home, &watch.id).unwrap(), Some(watch));
        let denied = list_audits(&f.home);
        assert_eq!(denied, vec![json!({"actor_user_id":f.bob.user_id,"method":"drive_watch.list",
            "status":"refused","watch_id":null,"count":0})]);
        f.db.update_user(&f.bob.user_id, None, Some(UserRole::Employee), None).unwrap();
        assert!(matches!(f.handler.handle("drive_watch.list", json!({}), &f.bob).await, WsFrame::Response {ok:false, ..}));
    }

    fn list_audits(home: &Path) -> Vec<Value> {
        std::fs::read_to_string(home.join("security_audit.jsonl")).unwrap().lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["event_type"] == "drive_watch"
                && event["details"]["method"] == "drive_watch.list")
            .map(|event| event["details"].clone()).collect()
    }

    #[tokio::test]
    async fn admin_list_is_audited_without_private_state() {
        let f = fixture().await;
        let root = admin(&f);
        let watch = DriveWatch::new("folder".into(), root.user_id.clone(), "private-connection".into(),
            "private-cursor".into(), chrono::Utc::now().to_rfc3339());
        store::insert(&f.home, watch.clone()).unwrap();
        let frame = f.handler.handle("drive_watch.list", json!({}), &root).await;
        let WsFrame::Response {ok:true, payload:Some(payload), ..} = frame else { panic!("{frame:?}") };
        assert_eq!(payload["watches"][0]["id"], watch.id);
        for field in ["cursor", "start_page_token", "members", "connection_id", "observed_new_files"] {
            assert!(payload["watches"][0].get(field).is_none());
        }
        assert_eq!(list_audits(&f.home), vec![json!({"actor_user_id":root.user_id,"method":"drive_watch.list",
            "status":"ok","watch_id":null,"count":1})]);
        f.db.update_user(&root.user_id, None, Some(UserRole::Manager), None).unwrap();
        assert!(matches!(f.handler.handle("drive_watch.list", json!({}), &root).await, WsFrame::Response {ok:false, ..}));
        assert_eq!(list_audits(&f.home)[1]["status"], "refused");
        assert_eq!(list_audits(&f.home)[1]["count"], 0);
    }

    #[tokio::test]
    async fn list_denial_before_dispatch_is_audited() {
        let f = fixture().await;
        let mut unknown = f.bob.clone();
        unknown.user_id = "missing-user".into();
        assert!(matches!(f.handler.handle("drive_watch.list", json!({}), &unknown).await,
            WsFrame::Response {ok:false, ..}));
        assert_eq!(list_audits(&f.home), vec![json!({"actor_user_id":"missing-user","method":"drive_watch.list",
            "status":"refused","watch_id":null,"count":0})]);
    }

    #[tokio::test]
    async fn list_payload_is_refused_when_audit_cannot_be_written() {
        let f = fixture().await;
        let root = admin(&f);
        let watch = DriveWatch::new("folder".into(), root.user_id.clone(), "private-connection".into(),
            "private-cursor".into(), chrono::Utc::now().to_rfc3339());
        store::insert(&f.home, watch).unwrap();
        let audit_path = f.home.join("security_audit.jsonl");
        std::fs::remove_file(&audit_path).unwrap();
        std::fs::create_dir(&audit_path).unwrap();

        let frame = f.handler.handle("drive_watch.list", json!({}), &root).await;
        assert!(matches!(frame, WsFrame::Response {ok:false, payload:None, error:Some(ref e), ..}
            if e == "audit unavailable"), "{frame:?}");
    }

    #[test]
    fn resume_preserves_cursor_and_refuses_stale_state() {
        let dir = crate::fs_safe::gateway_private_test_home();
        duduclaw_core::identity_token::ensure_key(dir.path()).unwrap();
        let mut watch = DriveWatch::new("folder".into(), "admin".into(), "company:test".into(),
            "start".into(), chrono::Utc::now().to_rfc3339());
        watch.cursor = "later".into();
        watch.members.insert("file".into(), store::Member { name: "Report".into(), mime_type: "text/plain".into(), modified_time: chrono::Utc::now().to_rfc3339() });
        watch.state = store::WatchState::Paused;
        watch.last_error = Some(DriveError::Auth.message().into());
        watch.failures = 5;
        store::insert(dir.path(), watch.clone()).unwrap();
        let resumed = store::resume(dir.path(), &watch).unwrap();
        assert_eq!(resumed.cursor, watch.cursor);
        assert_eq!(resumed.members, watch.members);
        assert_eq!(resumed.state, store::WatchState::Active);
        assert_eq!(resumed.last_error, None);
        assert!(store::resume(dir.path(), &watch).is_err());
        let mut legacy = resumed;
        legacy.last_error = Some(store::LEGACY_RECREATE.into());
        assert_eq!(store::resume(dir.path(), &legacy).unwrap_err(), "drive_watch.recreate");
    }

}
