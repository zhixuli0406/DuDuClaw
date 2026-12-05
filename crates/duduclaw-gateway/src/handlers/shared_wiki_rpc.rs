//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

/// One department gate shared by dashboard RPCs and private exports. Human
/// departments come from `users.department`, never from an AI employee or JWT.
pub(crate) struct SharedWikiReader {
    admin: bool,
    department: Option<String>,
    policy: duduclaw_core::DepartmentVisibilityPolicy,
    policy_source: Option<String>,
}

impl SharedWikiReader {
    pub(crate) fn new(home: &Path, ctx: &UserContext) -> Result<Self, ()> {
        let live = super::task_privacy::live_reader_context(home, ctx)?;
        if live.requires_password_change() {
            return Err(());
        }
        let loaded = load_shared_wiki_policy(home)?;
        if live.is_admin() {
            return Ok(Self {
                admin: true,
                department: None,
                policy: duduclaw_core::DepartmentVisibilityPolicy::empty(),
                policy_source: loaded.source,
            });
        }
        let db_path = home.join("users.db");
        if !db_path.is_file() {
            return Err(());
        }
        let db = crate::review_evidence::audience::readonly_db(&db_path).map_err(|_| ())?;
        let department: Option<String> = db.query_row(
            "SELECT department FROM users WHERE id = ?1 AND status = 'active' AND must_change_password = 0",
            [&live.user_id],
            |row| row.get(0),
        ).map_err(|_| ())?;
        let policy = duduclaw_core::DepartmentVisibilityPolicy::parse(loaded.source.as_deref().unwrap_or("")).map_err(|_| ())?;
        let policy_source = loaded.source;
        Ok(Self { admin: false, department, policy, policy_source })
    }

    /// Refuse a response built under a different human authority or policy.
    pub(crate) fn recheck(&self, home: &Path, ctx: &UserContext) -> Result<(), ()> {
        let current = Self::new(home, ctx)?;
        if self.admin != current.admin
            || self.department != current.department
            || self.policy_source != current.policy_source
        {
            return Err(());
        }
        Ok(())
    }

    pub(crate) fn page_visible(&self, path: &str) -> bool {
        if self.admin {
            return true;
        }
        // Normalise by refusing alternate spellings before applying the
        // namespace rule. Global indexes/logs can name hidden department pages.
        if path.contains('\\')
            || path.split(['/', '\\']).any(|part| part.is_empty() || part == "." || part == "..")
            || path.split(['/', '\\']).any(|part| part.starts_with('_') || part.starts_with('.'))
        {
            return false;
        }
        self.policy.page_visible(path, self.department.as_deref())
    }
}

impl MethodHandler {
    // ── Shared Wiki ─────────────────────────────────────────

    pub(crate) async fn handle_shared_wiki_pages(&self, ctx: &UserContext) -> WsFrame {
        let reader = match SharedWikiReader::new(&self.home_dir, ctx) {
            Ok(reader) => reader,
            Err(()) => return WsFrame::error_response("", "permission denied"),
        };
        let wiki_dir = self.home_dir.join("shared").join("wiki");
        if !wiki_dir.exists() {
            return WsFrame::ok_response("", json!({ "pages": [], "exists": false }));
        }

        let store = duduclaw_memory::WikiStore::new_shared(&self.home_dir);
        match store.list_pages() {
            Ok(pages) => {
                let items: Vec<Value> = pages
                    .iter()
                    .filter(|p| reader.page_visible(&p.path))
                    .map(|p| {
                        json!({
                            "path": p.path,
                            "title": p.title,
                            "updated": p.updated.to_rfc3339(),
                            "tags": p.tags,
                        })
                    })
                    .collect();
                if reader.recheck(&self.home_dir, ctx).is_err() {
                    return WsFrame::error_response("", "permission denied");
                }
                WsFrame::ok_response("", json!({ "pages": items, "exists": true }))
            }
            Err(e) => {
                WsFrame::error_response("", &format!("Failed to list shared wiki pages: {e}"))
            }
        }
    }

    pub(crate) async fn handle_shared_wiki_read(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let reader = match SharedWikiReader::new(&self.home_dir, ctx) {
            Ok(reader) => reader,
            Err(()) => return WsFrame::error_response("", "permission denied"),
        };
        let page_path = params
            .get("page_path")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let canonical = match duduclaw_memory::wiki_path::canonical_page_argument(page_path) {
            Ok(id) => id,
            Err(_) => return WsFrame::error_response("", "Invalid page_path"),
        };
        let page_path = canonical.as_str();
        if page_path.is_empty() {
            return WsFrame::error_response("", "Missing 'page_path' parameter");
        }

        if !reader.page_visible(page_path) {
            return WsFrame::error_response("", "permission denied");
        }
        let wiki_dir = self.home_dir.join("shared/wiki");
        let target = match duduclaw_memory::wiki_path::resolve_wiki_page(&wiki_dir, page_path, false) {
            Ok(target) if reader.page_visible(&target.id) => target,
            _ => return WsFrame::error_response("", "permission denied"),
        };
        let page_path = target.id.as_str();
        let store = duduclaw_memory::WikiStore::new_shared(&self.home_dir);
        match store.read_raw(page_path) {
            Ok(content) => {
                if reader.recheck(&self.home_dir, ctx).is_err() {
                    return WsFrame::error_response("", "permission denied");
                }
                WsFrame::ok_response("", json!({ "content": content, "path": page_path }))
            }
            Err(e) => WsFrame::error_response("", &format!("Failed to read shared wiki page: {e}")),
        }
    }

    pub(crate) async fn handle_shared_wiki_search(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let reader = match SharedWikiReader::new(&self.home_dir, ctx) {
            Ok(reader) => reader,
            Err(()) => return WsFrame::error_response("", "permission denied"),
        };
        let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let limit = (params.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize).min(100);
        let agent_id = params
            .get("agent_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let conversation_id = params
            .get("conversation_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());

        if query.is_empty() {
            return WsFrame::error_response("", "Missing 'query' parameter");
        }

        let wiki_dir = self.home_dir.join("shared").join("wiki");
        if !wiki_dir.exists() {
            return WsFrame::ok_response("", json!({ "hits": [] }));
        }

        let store = duduclaw_memory::WikiStore::new_shared(&self.home_dir);
        let result = match (conversation_id, !agent_id.is_empty()) {
            (Some(conv_id), true) if reader.admin => {
                let tracker = duduclaw_memory::feedback::global_tracker();
                store.search_display_with_citation(query, limit, agent_id, conv_id, &tracker, duduclaw_redaction::token::text_for_display_search)
            }
            // Filter before applying the caller's limit, so hidden matches do
            // not crowd their department's results out of the response.
            _ => store.search_display(query, if reader.admin { limit } else { usize::MAX }, duduclaw_redaction::token::text_for_display_search),
        };
        match result {
            Ok(hits) => {
                let items: Vec<Value> = hits
                    .iter()
                    .filter(|h| reader.page_visible(&h.path))
                    .take(limit)
                    .map(|h| {
                        json!({
                            "path": h.path,
                            "title": h.title,
                            "score": h.score,
                            "weighted_score": h.weighted_score,
                            "trust": h.trust,
                            "layer": h.layer.to_string(),
                            "source_type": h.source_type.to_string(),
                            "context_lines": h.context_lines,
                        })
                    })
                    .collect();
                if reader.recheck(&self.home_dir, ctx).is_err() {
                    return WsFrame::error_response("", "permission denied");
                }
                WsFrame::ok_response("", json!({ "hits": items }))
            }
            Err(e) => WsFrame::error_response("", &format!("Shared wiki search failed: {e}")),
        }
    }

    pub(crate) async fn handle_shared_wiki_stats(&self, ctx: &UserContext) -> WsFrame {
        let reader = match SharedWikiReader::new(&self.home_dir, ctx) {
            Ok(reader) => reader,
            Err(()) => return WsFrame::error_response("", "permission denied"),
        };
        let wiki_dir = self.home_dir.join("shared").join("wiki");
        if !wiki_dir.exists() {
            return WsFrame::ok_response("", json!({ "exists": false, "total_pages": 0 }));
        }

        let store = duduclaw_memory::WikiStore::new_shared(&self.home_dir);
        let pages = match store.list_pages() {
            Ok(p) => p.into_iter().filter(|p| reader.page_visible(&p.path)).collect::<Vec<_>>(),
            Err(e) => {
                return WsFrame::error_response(
                    "",
                    &format!("Failed to list shared wiki pages: {e}"),
                );
            }
        };

        let mut by_author: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut by_dir: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

        for p in &pages {
            // Count by author from the WikiPage.author field
            let author = p.author.as_deref().unwrap_or("unknown");
            *by_author.entry(author.to_string()).or_default() += 1;

            let dir = std::path::Path::new(&p.path)
                .parent()
                .and_then(|d| d.to_str())
                .unwrap_or("root")
                .to_string();
            *by_dir.entry(dir).or_default() += 1;
        }

        let most_recent = pages.first().map(|p| {
            json!({
                "title": p.title,
                "path": p.path,
                "updated": p.updated.to_rfc3339(),
                "author": p.author,
            })
        });

        if reader.recheck(&self.home_dir, ctx).is_err() {
            return WsFrame::error_response("", "permission denied");
        }
        WsFrame::ok_response(
            "",
            json!({
                "exists": true,
                "total_pages": pages.len(),
                "by_author": by_author,
                "by_directory": by_dir,
                "most_recent": most_recent,
            }),
        )
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    fn payload(frame: WsFrame) -> Value {
        match frame {
            WsFrame::Response { ok: true, payload: Some(payload), .. } => payload,
            other => panic!("expected success: {other:?}"),
        }
    }

    fn denied(frame: WsFrame) {
        assert!(matches!(frame, WsFrame::Response { ok: false, .. }));
    }

    #[tokio::test]
    async fn employee_shared_wiki_reads_use_the_humans_live_department() {
        let home = tempfile::tempdir().unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user("reader@test.invalid", "Reader", "test-password", UserRole::Employee).unwrap();
        db.set_department(&user.id, Some("sales")).unwrap();
        db.bind_agent(&user.id, "sales", AccessLevel::Operator).unwrap();
        let ctx = UserContext {
            origin: duduclaw_auth::acl::ContextOrigin::Other,
            member_key_id: None,
            credential_epoch: 0,
            user_id: user.id.clone(),
            email: user.email.clone(),
            role: UserRole::Employee,
            agent_access: HashMap::new(),
            team_access: HashMap::new(),
            must_change_password: false,
            acl_generation: 0,
        };
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        let store = duduclaw_memory::WikiStore::new_shared(home.path());
        store.ensure_scaffold().unwrap();
        for path in ["company.md", "departments/sales/own.md", "departments/hr/secret.md", "legal/secret.md"] {
            store.write_page(path, "# Handbook\nhandbook content").unwrap();
        }
        store.write_page("departments/hr/secret.md", "# HR confidential handbook\nconfidential HR-only-snippet").unwrap();
        store.write_page("legal/secret.md", "# Legal confidential handbook\nconfidential legal-only-snippet").unwrap();
        std::fs::write(home.path().join("shared/wiki/.scope.toml"), "[namespaces.legal]\nvisible_to_departments = [\"hr\"]\n").unwrap();

        let list = payload(handler.handle("shared_wiki.pages", json!({}), &ctx).await);
        assert_eq!(list["pages"].as_array().unwrap().len(), 2);
        for path in ["departments/hr/secret.md", "legal/secret.md", "_index.md", "./departments/hr/secret.md"] {
            denied(handler.handle("shared_wiki.read", json!({"page_path": path}), &ctx).await);
        }
        #[cfg(unix)]
        for path in [r"departments\hr\secret.md", r"departments/hr\secret.md", r".\departments\hr\secret.md"] {
            let response = handler.handle("shared_wiki.read", json!({"page_path": path}), &ctx).await;
            assert!(!format!("{response:?}").contains("HR-only-snippet"));
            denied(response);
            // Direct handler calls are boundaries too, not just the dispatcher.
            denied(handler.handle_shared_wiki_read(json!({"page_path": path}), &ctx).await);
        }
        let hits = payload(handler.handle("shared_wiki.search", json!({"query": "handbook"}), &ctx).await);
        assert_eq!(hits["hits"].as_array().unwrap().len(), 2);
        assert!(hits["hits"].as_array().unwrap().iter().all(|hit| {
            matches!(hit["path"].as_str(), Some("company.md" | "departments/sales/own.md"))
        }));
        let stats = payload(handler.handle("shared_wiki.stats", json!({}), &ctx).await);
        assert_eq!(stats["total_pages"], 2);
        assert!(stats["by_directory"].get("departments/hr").is_none());
        payload(handler.handle("shared_wiki.read", json!({"page_path": "departments/sales/own.md"}), &ctx).await);

        let query = json!({"agent_id": "sales", "sources": ["wiki"], "q": "handbook", "limit": 2});
        let found = payload(handler.handle("search.query", query.clone(), &ctx).await);
        assert_eq!(found["hits"].as_array().unwrap().len(), 2);
        let serialized = found.to_string();
        for hidden in ["departments/hr", "legal/secret", "_index.md", "HR confidential", "HR-only-snippet", "legal-only-snippet"] {
            assert!(!serialized.contains(hidden), "hidden path leaked: {serialized}");
        }
        let limited = payload(handler.handle("search.query", json!({"agent_id": "sales", "sources": ["wiki"], "q": "handbook confidential", "limit": 1}), &ctx).await);
        assert_eq!(limited["hits"].as_array().unwrap().len(), 1);
        assert!(matches!(limited["hits"][0]["id"].as_str(), Some("company.md" | "departments/sales/own.md")));
        let initial_reader = SharedWikiReader::new(home.path(), &ctx).unwrap();

        // The same logged-in account loses department visibility immediately.
        db.set_department(&user.id, None).unwrap();
        assert!(initial_reader.recheck(home.path(), &ctx).is_err());
        let found = payload(handler.handle("search.query", query.clone(), &ctx).await);
        assert_eq!(found["hits"].as_array().unwrap().len(), 1);
        denied(handler.handle("shared_wiki.read", json!({"page_path": "departments/sales/own.md"}), &ctx).await);
        let list = payload(handler.handle("shared_wiki.pages", json!({}), &ctx).await);
        assert_eq!(list["pages"].as_array().unwrap().len(), 1);
        assert_eq!(list["pages"][0]["path"], "company.md");
        denied(handler.handle("wiki.share", json!({"agent_id": "sales", "page_path": "auto/test.md"}), &ctx).await);

        for raw in ["[broken", "[namespaces.legal]\nvisible_to_departments = true\n"] {
            let reader = SharedWikiReader::new(home.path(), &ctx).unwrap();
            std::fs::write(home.path().join("shared/wiki/.scope.toml"), raw).unwrap();
            assert!(reader.recheck(home.path(), &ctx).is_err());
            denied(handler.handle("search.query", query.clone(), &ctx).await);
            denied(handler.handle("shared_wiki.read", json!({"page_path": "company.md"}), &ctx).await);
            denied(handler.handle("shared_wiki.pages", json!({}), &ctx).await);
            std::fs::write(home.path().join("shared/wiki/.scope.toml"), "").unwrap();
        }
    }
}

fn load_shared_wiki_policy(home: &Path) -> Result<duduclaw_core::scope_policy::ScopePolicy, ()> {
    duduclaw_core::scope_policy::load(&home.join("shared/wiki/.scope.toml")).map_err(|_| ())
}

#[cfg(test)]
#[test]
fn rm209_dashboard_reader_policy_matrix() {
    let home = tempfile::tempdir().unwrap();
    let wiki = home.path().join("shared/wiki");
    std::fs::create_dir_all(&wiki).unwrap();
    let path = wiki.join(".scope.toml");
    let allowed = || { load_shared_wiki_policy(home.path()).is_ok() };
    assert!(allowed(), "missing file retains no-policy behavior");
    for raw in ["not [ valid toml", "namespaces = 42", "[namespaces.notes]\nvisible_to_departments = [7]", "[namespaces.notes]\nmode = false"] {
        std::fs::write(&path, raw).unwrap();
        assert!(!allowed(), "malformed policy must deny: {raw}");
    }
    std::fs::write(&path, "").unwrap();
    assert!(allowed(), "empty valid policy");
    std::fs::remove_file(&path).unwrap();
    let target = home.path().join("target.toml");
    std::fs::write(&target, "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &path).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&target, &path) {
        eprintln!("RM-209: skipping link cases: Windows symlink permission unavailable: {error}");
        return;
    }
    #[cfg(any(unix, windows))]
    {
        assert!(!allowed(), "valid symlink must deny");
        std::fs::remove_file(&target).unwrap();
        assert!(!allowed(), "dangling symlink must deny");
    }
}
