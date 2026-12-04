//! Human-facing memory search over the masked projection, never raw FTS.
use super::*;
use crate::display_index;

impl SqliteMemoryEngine {
    pub async fn search_display(
        &self, agent_id: &str, query: &str, limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        self.search_display_scoped(agent_id, query, limit, RowScope::All).await
    }

    /// Same substring/visibility/ranking semantics as the original masked scan.
    /// FTS only selects candidates; every candidate is rechecked in Rust and
    /// there is no candidate cap. Short terms use the stored masked column.
    pub async fn search_display_scoped(
        &self, agent_id: &str, query: &str, limit: usize, scope: RowScope<'_>,
    ) -> Result<Vec<MemoryEntry>> {
        let query = query.chars().take(500).collect::<String>().to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        if limit == 0 || terms.is_empty() || query.contains("<redact:") {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().await;
        crate::isolation_io::verify()?;
        display_index::drain_pending(&conn)?;
        // Readiness and candidate reads share a snapshot: another connection
        // cannot invalidate content between the check and the query.
        let tx = conn.unchecked_transaction().map_err(display_index::error)?;
        display_index::require_ready(&tx)?;
        let now = Utc::now();
        let now_rfc = now.to_rfc3339();
        let session = scope.session();
        let expression = display_index::match_expression(&terms);
        let mut bound: Vec<&dyn rusqlite::ToSql> = vec![&agent_id, &now_rfc];
        if scope.is_scoped() { bound.push(&session); }
        let mut sql = format!(
            "SELECT {}, d.masked_text FROM memories_display d
             JOIN memories m ON m.id = d.memory_id
             WHERE m.agent_id = ?1 AND m.quarantined = 0
               AND (m.valid_until IS NULL OR m.valid_until > ?2){}",
            Self::SELECT_COLS, scope.and_visible("m", "?3"),
        );
        if !expression.is_empty() {
            bound.push(&expression);
            sql.push_str(&format!(
                " AND d.rowid IN (SELECT rowid FROM memories_display_fts
                                  WHERE memories_display_fts MATCH ?{})", bound.len(),
            ));
        }
        for term in &terms {
            // FTS query strings cannot carry NUL; retain exact old semantics
            // for this exceptional input with instr + the Rust recheck.
            if term.chars().count() < 3 || term.contains('\0') {
                bound.push(term);
                sql.push_str(&format!(" AND instr(d.masked_text, ?{}) > 0", bound.len()));
            }
        }
        sql.push_str(" ORDER BY m.id");
        let mut stmt = tx.prepare(&sql).map_err(display_index::error)?;
        let rows = stmt.query_map(bound.as_slice(), |row| {
            Ok((Self::row_to_entry(row)?, row.get::<_, String>(10)?))
        }).map_err(display_index::error)?;
        let mut best: Vec<(f64, MemoryEntry)> = Vec::new();
        for row in rows {
            let (entry, text) = row.map_err(display_index::error)?;
            if !terms.iter().all(|term| text.contains(*term)) { continue; }
            let score = Self::base_relevance_score(&entry, now, &self.retrieval_weights);
            best.push((score, entry));
            best.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
            best.truncate(limit);
        }
        Ok(best.into_iter().map(|(_, entry)| entry).collect())
    }
}
