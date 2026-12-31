//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;
use crate::history_privacy::{self as privacy, Mode};

/// Keep storage diagnostics on the server; clients receive a stable contract.
pub(super) fn memory_search_error(agent_id: &str, error: &duduclaw_core::error::DuDuClawError) -> WsFrame {
    tracing::warn!(agent_id, error = %error, "memory display search unavailable");
    let (code, message) = if duduclaw_memory::display_index::is_not_ready(error) {
        ("memory_index_not_ready", "記憶搜尋索引正在整理，請稍後再試")
    } else {
        ("memory_search_unavailable", "記憶搜尋暫時無法使用")
    };
    WsFrame::Response {
        id: String::new(), ok: false, payload: None,
        error: Some(json!({ "code": code, "message": message })),
    }
}

fn rank_wiki(
    query: &str,
    hits: Vec<duduclaw_memory::wiki::SearchHit>,
    settings: duduclaw_knowledge::relevance::SearchSettings,
) -> (Vec<duduclaw_memory::wiki::SearchHit>, duduclaw_knowledge::relevance::Relevance) {
    use duduclaw_knowledge::relevance::{Candidate, rank};

    let count = hits.len().min(settings.candidate_limit());
    let excerpts: Vec<_> = hits.iter().take(count).map(|h| h.relevance_excerpt()).collect();
    let best = hits.first().map_or(1.0, |h| h.weighted_score.max(f64::EPSILON));
    let candidates: Vec<_> = hits.iter().take(count).zip(&excerpts).map(|(h, passage)| Candidate {
        title: &h.title,
        heading: "",
        passage,
        first_stage: (h.weighted_score / best) as f32,
        cosine: None,
    }).collect();
    let ranked = rank(query, &candidates, settings, None);
    let mut slots: Vec<_> = hits.into_iter().map(Some).collect();
    let mut ordered: Vec<_> = ranked.indices.into_iter().filter_map(|i| slots[i].take()).collect();
    if !settings.abstention_enabled {
        ordered.extend(slots.into_iter().skip(count).flatten());
    }
    (ordered, ranked.relevance)
}

impl MethodHandler {
    // ── I-5: cross-source content search (⌘K backend) ────────

    /// `search.query` — one bounded, CJK-safe query fanned out across four
    /// surfaces: conversation turns, delivered/received files (the I-2b
    /// provenance ledger), agent memory, and knowledge (agent-local + shared
    /// wiki). Every hit is self-labelled (`source`) and carries a `jump`
    /// target so the dashboard can navigate straight to it.
    ///
    /// Sources degrade independently — a missing db/dir/file contributes
    /// zero rows, never an error for the whole query (walk-through 4 in the
    /// design doc: "找回上週的產物" must work even on a fresh install where
    /// nothing has happened yet). Admin gate is enforced by the dispatch
    /// arm's `check_agent_filter!`; the re-check here is defense-in-depth so
    /// a future call site cannot reach this method by skipping that macro.
    pub(crate) async fn handle_search_query(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let query = params
            .get("q")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return WsFrame::error_response("", "q is required");
        }
        let agent_id = params
            .get("agent_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(a) = agent_id
            && !is_valid_agent_id(a)
        {
            return WsFrame::error_response("", "Invalid agent_id format");
        }
        if !ctx.is_admin() && agent_id.is_none() {
            return WsFrame::error_response("", "agent_id parameter is required");
        }

        let per_source_limit = crate::search_index::clamp_limit(
            params
                .get("limit")
                .and_then(|v| v.as_u64())
                .and_then(|n| usize::try_from(n).ok()),
        );

        // Optional source allowlist (`["conversations","artifacts","memory","wiki"]`).
        // Absent ⇒ every source is queried.
        let wanted: Option<Vec<String>> =
            params.get("sources").and_then(|v| v.as_array()).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            });
        let wants = |s: &str| wanted.as_ref().is_none_or(|w| w.iter().any(|x| x == s));
        let wiki_only = matches!(wanted.as_deref(), Some([source]) if source == "wiki");

        let mut hits: Vec<crate::search_index::SearchHit> = Vec::new();

        let live=match self.bound_history_live(ctx) { Ok(c)=>c, Err(e)=>return WsFrame::error_response("",&e) };
        let mode=if let Some(a)=agent_id { match privacy::mode(&self.home_dir,&live,a) { Ok(m)=>m,Err(e)=>return WsFrame::error_response("",&e) } } else if live.is_admin() {Mode::Full} else {return WsFrame::error_response("","agent_id required");};
        // Shared wiki authority is independent of the selected AI employee.
        let shared_reader = if wants("wiki") {
            match SharedWikiReader::new(&self.home_dir, &live) {
                Ok(reader) => Some(reader),
                Err(()) => return WsFrame::error_response("", "permission denied"),
            }
        } else {
            None
        };
        if wants("conversations") {
            if mode==Mode::Filtered {
                match self.bound_conversation_search(&live,agent_id.unwrap(),query,per_source_limit).await {Ok(found)=>hits.extend(found),Err(e)=>return WsFrame::error_response("",&e)}
            } else {
                hits.extend(crate::search_index::search_conversations(&self.home_dir.join("sessions.db"),agent_id,query,per_source_limit));
            }
        }

        let avatar_scope = agent_id.is_some_and(|agent|
            crate::personal_visibility::avatar_read_granted(&self.home_dir, &live.user_id, agent));
        if wants("artifacts") && !avatar_scope {
            let found = crate::search_index::search_artifacts(
                &self.home_dir,
                agent_id,
                query,
                per_source_limit,
            );
            // F5-D: a deliverable's name belongs to its task; hits the
            // reader may not see (task audience, private archive binding)
            // are left out, through the same gates as the task's own RPCs.
            let reader = match TaskReader::new(&self.home_dir, ctx) {
                Ok(r) => r,
                Err(f) => return f,
            };
            let workflows = self.workflow_store().await.ok();
            let tasks = self.task_store().await.ok();
            for hit in found {
                if let Some(task_id) = hit.jump.get("task_id").and_then(Value::as_str) {
                    let owner = match &tasks {
                        Some(t) => t.get_task(task_id).await.ok().flatten().map(|t| t.assigned_to),
                        None => None,
                    };
                    let readable = match owner {
                        Some(o) => reader.can_read(task_id, &o),
                        // A removed task's deliverable: admins only.
                        None => reader.live().is_admin(),
                    };
                    if !readable {
                        continue;
                    }
                }
                let agent = hit.agent_id.clone();
                let allowed = match &workflows {
                    Some(w) => crate::review_evidence::download::authorize_artifact_access(
                        &self.home_dir,
                        w,
                        reader.live(),
                        agent.as_deref(),
                        &hit.id,
                    )
                    .await
                    .is_ok(),
                    None => false,
                };
                if allowed {
                    hits.push(hit);
                }
            }
        }

        // Memory is one SQLite db per agent — a true cross-agent memory
        // search would mean opening every agent's db per keystroke, so (like
        // `memory.search` itself) this source requires a bound agent even
        // for admins. Omitting `agent_id` simply yields zero memory hits,
        // never an error.
        if wants("memory")
            && let Some(a) = agent_id
        {
            let db_path = self.agent_memory_db_path(a);
            if db_path.exists() {
                let mut engine = match SqliteMemoryEngine::new(&db_path) {
                    Ok(engine) => engine,
                    Err(e) => return memory_search_error(a, &e),
                };
                engine.retrieval_weights = self.memory_retrieval_weights();
                let entries = match engine.search_display(a, query, per_source_limit).await {
                    Ok(entries) => entries,
                    Err(e) => return memory_search_error(a, &e),
                };
                hits.extend(crate::search_index::memory_hits(a, &entries, per_source_limit));
            }
        }

        let mut wiki_relevance = Vec::new();
        if wants("wiki") {
            let settings = duduclaw_knowledge::limits::KnowledgeConfig::from_home(&self.home_dir).search;
            let wiki_query = duduclaw_core::truncate_chars(query, duduclaw_knowledge::relevance::MAX_QUERY_CHARS);
            let candidates = if settings.legacy() {
                per_source_limit
            } else {
                per_source_limit.max(settings.candidate_limit())
            };
            let mut rank_wiki_hits = |source: &'static str, scope: &'static str, found: Vec<_>| {
                // Record evidence only after projection and access filtering.
                // An empty candidate set says nothing about the scope.
                if found.is_empty() {
                    return found;
                }
                let (ordered, relevance) = rank_wiki(&wiki_query, found, settings);
                wiki_relevance.push((source, scope, relevance));
                ordered
            };
            if let Some(a) = agent_id.filter(|_| !avatar_scope) {
                let wiki_dir = self.home_dir.join("agents").join(a).join("wiki");
                let found = if wiki_dir.exists() {
                    let store = duduclaw_memory::WikiStore::new(wiki_dir);
                    store.search_display(&wiki_query, candidates, duduclaw_redaction::token::text_for_display_search).ok()
                } else {
                    Some(Vec::new())
                };
                if let Some(wh) = found {
                    let wh = rank_wiki_hits(crate::search_index::SOURCE_WIKI, "personal", wh);
                    hits.extend(crate::search_index::wiki_hits(
                        crate::search_index::SOURCE_WIKI, Some(a), &wh, per_source_limit,
                    ));
                }
            }
            let shared_dir = self.home_dir.join("shared").join("wiki");
            let found = if shared_dir.exists() {
                let shared = duduclaw_memory::WikiStore::new_shared(&self.home_dir);
                shared.search_display(&wiki_query, usize::MAX, duduclaw_redaction::token::text_for_display_search).ok()
            } else {
                Some(Vec::new())
            };
            if let Some(wh) = found {
                let wh: Vec<_> = wh.into_iter()
                    .filter(|hit| shared_reader.as_ref().is_some_and(|r| r.page_visible(&hit.path)))
                    .take(candidates)
                    .collect();
                let wh = rank_wiki_hits(crate::search_index::SOURCE_SHARED_WIKI, "shared", wh);
                hits.extend(crate::search_index::wiki_hits(
                    crate::search_index::SOURCE_SHARED_WIKI, None, &wh, per_source_limit,
                ));
            }
        }

        // v1.81 P1: an unscoped (Admin) search hides Personal employees the
        // caller does not own; a scoped one was gated at dispatch.
        if agent_id.is_none() {
            // D4 only reveals conversation/memory hits. Never let the same
            // request grant reveal files or employee-local wiki hits.
            if crate::runtime_readiness::isolation_active() {
                let hidden = match crate::personal_visibility::hidden_from(&self.home_dir, true, &live.user_id) {
                    Ok(hidden) => hidden,
                    Err(_) => return WsFrame::error_response("", crate::personal_visibility::OWNERSHIP_UNAVAILABLE),
                };
                hits.retain(|hit| hit.agent_id.as_ref().is_none_or(|agent|
                    !hidden.contains(agent) || matches!(hit.source, crate::search_index::SOURCE_CONVERSATION | crate::search_index::SOURCE_MEMORY)));
            }
            match self.personal_hidden_agents(&live).await {
                Ok(hidden) if !hidden.is_empty() => hits
                    .retain(|hit| hit.agent_id.as_ref().is_none_or(|agent| !hidden.contains(agent))),
                Ok(_) => {}
                Err(e) => return WsFrame::error_response("", e),
            }
        }
        let still_allowed=if let Some(a)=agent_id { self.bound_history_recheck(&live,a,mode).is_ok() } else {self.bound_history_live(&live).is_ok_and(|c|c.is_admin())};
        if !still_allowed { return WsFrame::error_response("","history authority changed; refresh"); }
        if shared_reader.as_ref().is_some_and(|reader| reader.recheck(&self.home_dir, &live).is_err()) {
            return WsFrame::error_response("", "permission denied");
        }
        let (hits, truncated) = crate::search_index::merge_and_cap(hits);
        // Cross-source metadata may describe only scopes visible in the final
        // hits. A dedicated Wiki search can also explain why readable
        // candidates were rejected by the relevance gate.
        let wiki_relevance: serde_json::Map<String, Value> = wiki_relevance
            .into_iter()
            .filter_map(|(source, scope, relevance)| {
                let visible = if relevance.abstained {
                    wiki_only
                } else {
                    hits.iter().any(|hit| hit.source == source)
                };
                if !visible {
                    return None;
                }
                let mut metadata = json!(relevance);
                if relevance.abstained {
                    metadata["guidance"] = json!(duduclaw_knowledge::relevance::NO_RELEVANT_GUIDANCE);
                }
                Some((scope.to_string(), metadata))
            })
            .collect();
        let rows: Vec<Value> = hits
            .iter()
            .map(|h| serde_json::to_value(h).unwrap_or_else(|_| json!({})))
            .collect();
        let mut response = json!({ "query": duduclaw_redaction::token::mask_tokens_for_display(query), "hits": rows, "truncated": truncated });
        if !wiki_relevance.is_empty() {
            response["wiki_relevance"] = Value::Object(wiki_relevance);
        }
        WsFrame::ok_response("", response)
    }
}

#[cfg(test)]
mod memory_search_error_tests {
    use super::*;

    #[test]
    fn open_and_search_errors_map_to_stable_codes_without_raw_text() {
        for (error, code, message) in [
            (duduclaw_core::error::DuDuClawError::MemoryIndexNotReady,
             "memory_index_not_ready", "記憶搜尋索引正在整理，請稍後再試"),
            (duduclaw_core::error::DuDuClawError::Memory("Failed to open memory db: /private/canary.db SQLite diagnostic".into()),
             "memory_search_unavailable", "記憶搜尋暫時無法使用"),
            (duduclaw_core::error::DuDuClawError::Memory("private SQLite path and index".into()),
             "memory_search_unavailable", "記憶搜尋暫時無法使用"),
        ] {
            let WsFrame::Response { ok, error: Some(payload), .. } = memory_search_error("agent", &error) else {
                panic!("expected error response");
            };
            assert!(!ok);
            assert_eq!(payload, json!({ "code": code, "message": message }));
            assert!(!payload.to_string().contains("private"));
            assert!(!payload.to_string().contains("SQLite"));
        }
    }
}
