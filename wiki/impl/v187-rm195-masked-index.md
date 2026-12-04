# v1.87 RM-195 遮罩記憶索引實作交接

狀態：程式與測試已撰寫，第一輪審查的 rowid 耦合缺陷已修正，未提交。已嘗試 `CARGO_INCREMENTAL=0 cargo test --locked -p duduclaw-memory --lib -j 2 display`，因沙箱無權開啟 `/Volumes/Build/cargo-build/0f/7bcb885adb926a/debug/.cargo-build-lock`（Operation not permitted）而停止，尚未編譯或執行測試；未執行 cargo fmt。測試與審查由 Claude 接手。

## Schema 與搜尋

- `memories_display(rowid INTEGER PRIMARY KEY, memory_id TEXT UNIQUE NOT NULL, masked_text TEXT NOT NULL)`：rowid 為 SQLite 自動配發的投影主鍵，以 memory_id 關聯原始記憶 id，不依賴可能因 VACUUM／重建而改變的 memories.rowid，內容為 core 投影後的 Rust `to_lowercase()`。
- `memories_display_fts(masked_text)`：獨立 FTS5 表，`tokenize='trigram case_sensitive 1'`，只保存遮罩小寫文字；不使用原本的 `memories_fts`。
- `memories_display_dirty(memory_id TEXT PRIMARY KEY)`：僅保存待重建 id，不存原文。
- `memories_display_state(singleton, version, ready)`：目前 version 1（本輪不變更表定義），回填完成才 ready。
- core `redaction_text::text_for_display_search` 與 redaction 共用 token grammar；每個有效 token 替換為一個 ASCII 空白。維持原有「第一個 `>` 結束候選」的 traversal，格式錯誤、巢狀／未閉合候選保留原文。**有效 token** 的類別與 hash 不入索引；格式錯誤的文字依舊可搜尋，這是既有語意。完全不讀取 vault、不還原原值。
- query 先取 500 個字元，再 Rust 小寫與 `split_whitespace`；limit 0、空詞與含 `<redact:` 回傳空結果。3 字以上的詞各自以 FTS 字串引用（雙引號加倍），AND 組合；短詞用儲存欄位 `instr()`。含 NUL 的例外詞不能放進 FTS 查詢字串，改用 `instr()`，避免 FTS parser 在 NUL 截斷而改變舊語意。
- 所有候選由 Rust 再做全部詞的 substring 驗證，沿用 `base_relevance_score`、id tie-break、top limit；沒有候選 cap。agent、quarantined、valid_until、RowScope 的判斷仍在原始列上，不複製進索引。wiki 搜尋未更動。

## 維護與失敗處理

內容寫入採 **Rust 同連線、同交易投影**。持久化 **純 SQL trigger** 負責插入／內容或 id 更新時刪除舊投影、加入 dirty；刪除記憶時刪除投影及 dirty。原表 trigger 僅以 memory_id 刪除投影；sync_row 依 id 讀取內容、刪除舊投影，再省略 rowid 插入新投影。投影表 INSERT／DELETE trigger 以投影 rowid 同步 FTS；INSERT 先清除此新鍵上殘留的孤兒 FTS 列。孤兒 FTS 指 rowid 沒有對應投影列的資料。沒有註冊 scalar function，原生 SQLite、舊程式與維護連線不會因缺少函式而寫入失敗。直接 SQL 更新後不會繼續使用過期索引；引擎搜尋會先處理 dirty。

建構引擎時，在既有 schema 交易提交後建立索引 schema，先檢查 ready／version、dirty 與原表／投影／FTS 列數；完整時直接結束，不逐列讀取內容。需修復時標 ready=0，再以 rowid keyset 每 256 列一個交易檢查並回填缺列、FTS 缺列／內容不一致及 dirty，分批清孤兒。既有完整列不重做投影。最後標 ready=1。中斷會留下已提交批次，下次開啟接續修復；失敗直接讓引擎開啟失敗。

搜尋先分批處理 dirty，再開啟讀取交易，同一快照內檢查 ready／dirty 與讀候選。若有其他連線在處理 dirty 後、快照建立前寫入，回傳明確「index is not ready」錯誤，下次搜尋可重試；不回傳不完整結果。缺表／SQLite 錯誤同樣向上傳遞。**沒有退回掃描，也不把失敗當零筆結果。gateway 跨來源 `search.query` 的 memory 分支也將開啟／搜尋錯誤向上回傳，避免原本 `if let Ok` 靜默略過 memory 來源。** 索引表是引擎維護的衍生資料；任意外部直接破壞索引表不在正常寫入契約內，重新開啟會檢查／修復缺列。

## 正式寫入路徑

下列路徑包含一般 grep 找不到的 `main.{table}` 動態 SQL 與 `hdst` 附加資料庫。所有操作均沿用原交易。

| 檔案／函式 | 寫入 | 維護 |
|---|---|---|
| `engine.rs::update_content` | UPDATE content | 成功更新後 `sync_row`，投影失敗整筆 rollback |
| `engine.rs::store_temporal_locked_for` | INSERT | `sync_row`；包含一般 temporal store、import 與 supersession 新列 |
| `engine.rs` 的 `MemoryEngine::store` | INSERT | `sync_row` |
| `engine/script_conversion.rs::write_script_text` | UPDATE content | `sync_row`；繁簡轉換與 restore 共用 |
| `gdpr.rs::gdpr_erase` | INSERT erasure record | `sync_row`，同 GDPR transaction |
| `lifecycle.rs::reassign_agent_cross_db` | INSERT hdst.memories | `sync_attached_row` 讀取實際目的地列，在同一 ATTACH transaction 投影 |
| `gateway/memory_migrate.rs::copy_all_tables` → `insert_pending` | INSERT main.{table}，table=memories | 每個 new_memory_id 呼叫公開 `display_index::sync_row` |
| `engine.rs::forget` | DELETE memories | DELETE trigger 同步移除投影、FTS、dirty；archive 不屬於搜尋索引 |
| `engine/forget_source/apply.rs` | DELETE memories | 同上，來源遺忘的原交易 |
| `engine/subject_listing.rs` | DELETE memories | 同上，主體批次遺忘 |
| `gdpr.rs::gdpr_erase` | DELETE memories | 同上，GDPR 刪除 |
| `decay.rs::run_decay` | DELETE memories | 同上，衰退封存後清除 |
| `lifecycle.rs::reassign_agent_cross_db` | DELETE main.memories | 同上，來源清除與目的地寫入同交易 |

其餘 `UPDATE memories` 都只更新資格／排名／血緣／向量欄位，不變更 content 或 id。`engine.rs` 的 supersession、promotion、quarantine release、origin rollback／reassign、expire 與 access count，`engine/namespace_migration.rs` 的 namespace／supersession、`engine/profile_subjects.rs` 的 subject migration，`lifecycle.rs` 的同庫 agent reassignment，`forget_source/apply.rs`／`subject_listing.rs` 的 supersession chain repair，`vector.rs` 的 embedding 更新，均直接由搜尋 JOIN 的原始列生效，不需重投影。`user_code.rs` 的 supersedes 更新位於測試。

`memory/src/import.rs`、CLI 的檔案／agent／平台匯入、gateway `migration_import.rs` 走引擎 temporal store；沒有另一個直接 content 寫入。`duduclaw-import/src/sqlite.rs` 是唯讀來源擷取，其直接 INSERT 位於測試。`python/` 查無直接 INSERT／REPLACE／UPDATE／DELETE `memories`（含多行、schema prefix 與大小寫搜尋）；Python 記憶工具透過 RPC 寫入。

測試中的原生 SQL 若建在完整引擎 DB 上，沿用 SQL trigger 與 dirty catch-up；若是自行建立的最小 schema，會在首次引擎開啟時回填。沒有其他正式 `INSERT OR REPLACE INTO memories` 路徑；新測試另覆蓋原生連線的 REPLACE。

## 測試交接（全部未執行）

新增於 `crates/duduclaw-memory/src/engine/display_index_tests.rs`：

- `masked_index_matches_reference_scan_and_scope`：舊 scan reference 等價性，CJK 1／2／3+ 字、大小寫、Unicode、相鄰／多 token、token category/hash miss、FTS 引號與運算子、NUL、隔離／過期／其他 agent、同／異對話與 import lineage、500 字截斷、300 筆候選後的最高分、不同 limit。
- `masked_index_store_update_delete_and_rollback`：store／update 立即同步、projection／FTS 不含有效 token 類別及 32-hex、索引失敗導致 content rollback、forget 刪除。
- `masked_index_supersession_and_forget_source`：supersession 資格及索引完整性、forget-by-source 同步刪除。
- `masked_index_backfill_partial_repair_and_failure_is_explicit`：600 列舊 DB、每批 256、第二批失敗時第一批保留、未就緒搜尋報錯、恢復、新投影鍵上的孤兒 FTS 修復、缺 FTS 列／整表、重複開啟冪等。
- `masked_index_survives_memory_rowid_renumbering_and_vacuum`：刪除部分記憶、原生連線明確重編 rowid 並執行 VACUUM，再新增會重用原表 rowid 的記憶，逐筆與 reference scan 比對並驗證投影／FTS 同步。
- `masked_index_raw_connection_invalidates_without_sql_functions`：另一個未註冊函式的原生連線更新／REPLACE／刪除，ready 拒絕 dirty、搜尋補建。

新增於 redaction `token.rs`：`display_search_core_projection_matches_pipeline_bytes`，與 pipeline `rewrite_tokens` 逐 byte 比對相鄰 token、malformed／大小寫／長度、CJK、巢狀及未閉合候選。

既有 `mcp_memory_handlers.rs` 的 `vault_search_conversation_imports_match_miss_including_total` 與 `rm195_*` 未更改，須由 Claude 執行。gateway `memory_rpc.rs` 約 573 行是 **wiki** 測試，依範圍保留 `project` 參數；只有 engine 呼叫移除參數。

靜態 `git diff --check` 通過；此結果不代表 Rust 已編譯或測試通過。沒有自行建立 worktree，依交辦保留現有 worktree 與未提交差異供審查。

## 全量 SQL 寫入位置盤點

以下由 `crates/`、`python/` 的大小寫不敏感、多行 SQL 搜尋產生，列出每個命中的 INSERT／REPLACE／UPDATE／DELETE（含測試）。另補動態 SQL。行號以本次修改後為準。

維護代碼：**R**＝上述正式 Rust 同交易投影；**D**＝刪除 trigger；**J**＝非內容欄位，由原始列 JOIN 生效；**T**＝測試寫入，完整 schema 的內容寫入由 trigger 失效／dirty 處理，最小 schema 由開啟回填。

| 寫入位置 | SQL 開頭 | 維護 |
|---|---|---|
| `crates/duduclaw-cli/src/memory_namespace_cmd/tests.rs:299` | `INSERT INTO memories(id, agent_id, content, timestamp) VALUES (?1, ?1, '用户记忆', '2026-11-21')` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:329` | `INSERT INTO memories VALUES ('m1','sales','episodic','秘密','user',NULL,'2026-10-11T00:00:00Z',0,NULL); INSERT INTO key_fa` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:336` | `DELETE FROM memories WHERE id='m1'` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:538` | `INSERT INTO memories VALUES (?1,'sales','episodic','中文記憶','user',NULL,'2026-10-11T00:00:00Z',0,NULL)` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:598` | `INSERT INTO memories VALUES ('null','sales','episodic','null','user',NULL,'2026-10-11T00:00:00Z',0,NULL); INSERT INTO me` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:599` | `INSERT INTO memories VALUES ('future','sales','episodic','future','user','2099-01-01T00:00:00Z','2026-10-11T00:00:00Z',0` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:600` | `INSERT INTO memories VALUES ('past','sales','episodic','past','user','2000-01-01T00:00:00Z','2026-10-11T00:00:00Z',0,NUL` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:601` | `INSERT INTO memories VALUES ('scheduled','sales','episodic','scheduled','user',NULL,'2026-10-11T00:00:00Z',0,'2099-01-01` | T |
| `crates/duduclaw-gateway/src/data_exports/tests.rs:602` | `INSERT INTO memories VALUES ('other','other','episodic','other','user',NULL,'malformed-other-time',0,NULL); INSERT INTO ` | T |
| `crates/duduclaw-gateway/src/handlers/my_memory_conversations_tests.rs:59` | `INSERT INTO memories(id,agent_id,content,timestamp) VALUES (?1,?2,?1,?3)` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_f6fb2_tests.rs:49` | `INSERT INTO memories (id, agent_id, content, timestamp, source_event, predicate) VALUES ('planted', ?1, 'planted', 'now'` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:719` | `UPDATE memories SET content = 'planted' WHERE agent_id = ?1` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:720` | `UPDATE memories SET content = 'edited' WHERE agent_id = ?1` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:721` | `UPDATE memories SET agent_id = ?1 WHERE agent_id = ?2` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:723` | `UPDATE memories SET agent_id = ?1 WHERE agent_id = ?2` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:726` | `UPDATE memories SET valid_until = '2026-01-01T00:00:00Z' WHERE agent_id = ?1` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:728` | `UPDATE memories SET supersedes = NULL WHERE agent_id = ?1` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:729` | `UPDATE memories SET origin_trust = 0.05 WHERE agent_id = ?1` | T |
| `crates/duduclaw-gateway/src/isolation_label_stores_tests.rs:730` | `UPDATE memories SET origin_trust = 0.9 WHERE agent_id = ?1` | T |
| `crates/duduclaw-gateway/src/server/data_exports_http_tests.rs:172` | `INSERT INTO memories(id,agent_id,content,timestamp,source_event) VALUES ('export-memory-1',?1,'示範記憶：匯出時保留繁體中文、換行與引號。',?2` | T |
| `crates/duduclaw-gateway/src/server.rs:14518` | `INSERT INTO memories (id,agent_id,content,timestamp) VALUES ('m1','agent-a','synthetic note','2026-01-01T00:00:00Z');` | T |
| `crates/duduclaw-import/src/sqlite.rs:380` | `INSERT INTO memories(id,agent_id,content,timestamp,origin_trust) VALUES ('m','sales','legacy text','now',1.0); INSERT IN` | T |
| `crates/duduclaw-import/src/sqlite.rs:382` | `INSERT INTO memories(id,agent_id,content,timestamp,quarantined) VALUES ('q','sales','quarantined','now',1);` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:304` | `INSERT INTO memories (id,agent_id,content,timestamp) VALUES ('m1','agent-a','A changes B','2026-01-01T00:00:00Z');` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:386` | `UPDATE memories SET content='A changes C' WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:406` | `DELETE FROM memories WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:474` | `UPDATE memories SET content='A changes C' WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:550` | `UPDATE memories SET quarantined=1 WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:580` | `UPDATE memories SET quarantined=0 WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:586` | `UPDATE memories SET content='A now changes C' WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:596` | `DELETE FROM memories WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/causal_memory.rs:613` | `UPDATE memories SET valid_until='2099-01-01T00:00:00Z' WHERE id='m1'` | T |
| `crates/duduclaw-memory/src/decay.rs:215` | `DELETE FROM memories WHERE id IN ({in_list})` | D |
| `crates/duduclaw-memory/src/engine/conversation_scope.rs:565` | `UPDATE memories SET source_event = NULL WHERE id = ?1` | T |
| `crates/duduclaw-memory/src/engine/conversation_scope.rs:567` | `UPDATE memories SET source_event = ?1 WHERE id = ?2` | T |
| `crates/duduclaw-memory/src/engine/display_index_tests.rs:199` | `INSERT INTO memories(id, agent_id, content, timestamp) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')` | T |
| `crates/duduclaw-memory/src/engine/display_index_tests.rs:239` | `UPDATE memories SET content = ?1 WHERE id = 'external'` | T |
| `crates/duduclaw-memory/src/engine/display_index_tests.rs:248` | `INSERT OR REPLACE INTO memories(id, agent_id, content, timestamp) VALUES ('external', ?1, 'replacementneedle', '2026-01-` | T |
| `crates/duduclaw-memory/src/engine/display_index_tests.rs:253` | `DELETE FROM memories WHERE id = 'external'` | T |
| `crates/duduclaw-memory/src/engine/forget_source/apply.rs:340` | `DELETE FROM memories WHERE agent_id = ?1 AND id IN (SELECT id FROM temp.forget_ids WHERE store = 'memories')` | D |
| `crates/duduclaw-memory/src/engine/forget_source/apply.rs:416` | `UPDATE memories SET superseded_by = NULL, metadata = CASE WHEN json_valid(metadata) THEN json_set(metadata, '$.lineage_c` | J |
| `crates/duduclaw-memory/src/engine/forget_source/apply.rs:422` | `UPDATE memories SET supersedes = NULL, metadata = CASE WHEN json_valid(metadata) THEN json_set(metadata, '$.lineage_chai` | J |
| `crates/duduclaw-memory/src/engine/forget_source/connector.rs:490` | `DELETE FROM memories WHERE id=?1` | T |
| `crates/duduclaw-memory/src/engine/forget_source/connector.rs:567` | `DELETE FROM memories WHERE id=?1` | T |
| `crates/duduclaw-memory/src/engine/forget_source/connector.rs:592` | `DELETE FROM memories WHERE id IN (?1,?2)` | T |
| `crates/duduclaw-memory/src/engine/forget_source/tests.rs:84` | `INSERT INTO memories (id, agent_id, content, timestamp) VALUES (?1, ?2, 'old untracked row', '2026-01-01T00:00:00Z')` | T |
| `crates/duduclaw-memory/src/engine/forget_source/tests.rs:89` | `INSERT INTO memories (id, agent_id, content, timestamp, derived_from) VALUES (?1, ?2, 'old binary derived row', '2026-01` | T |
| `crates/duduclaw-memory/src/engine/forget_source/tests_gt34.rs:366` | `INSERT INTO memories (id, agent_id, content, timestamp, layer) VALUES (?1, ?2, ?3, '2026-10-04T14:00:00Z', 'semantic')` | T |
| `crates/duduclaw-memory/src/engine/forget_source/tests_gt34.rs:457` | `INSERT INTO memories (id, agent_id, content, timestamp, derived_from) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z', ?4)` | T |
| `crates/duduclaw-memory/src/engine/forget_source/tests_gt34.rs:554` | `INSERT INTO memories (id, agent_id, content, timestamp, metadata) VALUES ('dec-old', ?1, 'decision', '2026-10-04T13:30:0` | T |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:318` | `UPDATE memories SET agent_id = ?1, metadata = ?2 WHERE id = ?3 AND agent_id = ?4` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:427` | `UPDATE memories SET metadata = ?1, access_count = access_count + 1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:435` | `UPDATE memories SET valid_until = ?1, superseded_by = ?2, invalidated_by_event = 'namespace_migration_duplicate', invali` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:463` | `UPDATE memories SET valid_until = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:502` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = 'namespace_migration_duplicate_held', invalidated_at = ?1 W` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:539` | `UPDATE memories SET subject = NULL, predicate = NULL, object = NULL, quarantined = 1 WHERE id = ?1 AND agent_id = ?2` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:553` | `UPDATE memories SET valid_until = ?1, superseded_by = ?2, invalidated_by_event = 'namespace_migration', invalidated_at =` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:565` | `UPDATE memories SET supersedes = COALESCE(supersedes, ?1) WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine/namespace_migration.rs:606` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = 'namespace_archived', invalidated_at = ?1, tags = ?2 WHERE ` | J |
| `crates/duduclaw-memory/src/engine/profile_subjects.rs:146` | `UPDATE memories SET subject = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:65` | `UPDATE memories SET content = ?1, embedding = NULL WHERE id = ?2 AND agent_id = ?3` | R |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:189` | `INSERT INTO memories(id, agent_id, content, timestamp, embedding, embedding_model) VALUES (?1, ?1, '用户记忆', '2026-11-21',` | T |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:229` | `INSERT INTO memories(id, agent_id, content, timestamp) VALUES ('m', 'a', '记忆', '2026-11-21'); CREATE TEMP TRIGGER refuse` | T |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:248` | `INSERT INTO memories(id, agent_id, content, timestamp, embedding, embedding_model) VALUES (?1, 'a', ?2, '2026-11-21', X'` | T |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:312` | `UPDATE memories SET content = 'edited' WHERE id = 'm'` | T |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:319` | `UPDATE memories SET content = '用戶記憶' WHERE id = 'm'` | T |
| `crates/duduclaw-memory/src/engine/script_conversion.rs:358` | `UPDATE memories SET source_event = 'conversation_distill' WHERE id = ?1` | T |
| `crates/duduclaw-memory/src/engine/subject_listing.rs:314` | `DELETE FROM memories WHERE agent_id = ?1 AND id IN ({in_list})` | D |
| `crates/duduclaw-memory/src/engine/subject_listing.rs:351` | `UPDATE memories SET superseded_by = NULL WHERE agent_id = ?1 AND superseded_by IN ({in_list})` | J |
| `crates/duduclaw-memory/src/engine/subject_listing.rs:359` | `UPDATE memories SET supersedes = NULL WHERE agent_id = ?1 AND supersedes IN ({in_list})` | J |
| `crates/duduclaw-memory/src/engine.rs:1714` | `UPDATE memories SET content = ?1 WHERE id = ?2 AND agent_id = ?3` | R |
| `crates/duduclaw-memory/src/engine.rs:1741` | `UPDATE memories SET metadata = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:1853` | `UPDATE memories SET importance = ?1, tags = ?2 WHERE id = ?3 AND agent_id = ?4` | J |
| `crates/duduclaw-memory/src/engine.rs:1896` | `UPDATE memories SET tags = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:1990` | `DELETE FROM memories WHERE id = ?1 AND agent_id = ?2` | D |
| `crates/duduclaw-memory/src/engine.rs:2552` | `UPDATE memories SET metadata = ?1, access_count = access_count + 1, confidence = MIN(COALESCE(confidence, 1.0) + 0.1, 1.` | J |
| `crates/duduclaw-memory/src/engine.rs:2562` | `UPDATE memories SET metadata = ?1, access_count = access_count + 1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:2636` | `UPDATE memories SET valid_until = ?1, superseded_by = ?2, invalidated_by_event = ?3, invalidated_at = ?4 WHERE id = ?5` | J |
| `crates/duduclaw-memory/src/engine.rs:2691` | `INSERT INTO memories (id, agent_id, content, timestamp, tags, layer, importance, access_count, last_accessed, source_eve` | R |
| `crates/duduclaw-memory/src/engine.rs:2897` | `UPDATE memories SET quarantined = 0 WHERE id = ?1 AND agent_id = ?2` | J |
| `crates/duduclaw-memory/src/engine.rs:2927` | `UPDATE memories SET metadata = ?1, access_count = access_count + 1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:2933` | `UPDATE memories SET quarantined = 0, valid_until = ?1, superseded_by = ?2, invalidated_by_event = 'quarantine_release_re` | J |
| `crates/duduclaw-memory/src/engine.rs:2956` | `UPDATE memories SET quarantined = 0, valid_until = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:2984` | `UPDATE memories SET subject = NULL, predicate = NULL, object = NULL, metadata = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:3008` | `UPDATE memories SET valid_until = ?1, superseded_by = ?2, invalidated_by_event = 'quarantine_release', invalidated_at = ` | J |
| `crates/duduclaw-memory/src/engine.rs:3017` | `UPDATE memories SET quarantined = 0, supersedes = COALESCE(?1, supersedes) WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:3054` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = ?2, invalidated_at = ?1, origin_trust = MIN(origin_trust, 0` | J |
| `crates/duduclaw-memory/src/engine.rs:3539` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = 'trust_review_stale', invalidated_at = ?1 WHERE id = ?2 AND` | J |
| `crates/duduclaw-memory/src/engine.rs:3586` | `UPDATE memories SET valid_until = ?1, superseded_by = ?2, invalidated_by_event = 'trust_review_promoted', invalidated_at` | J |
| `crates/duduclaw-memory/src/engine.rs:3643` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = ?2, invalidated_at = ?1, origin_trust = MIN(origin_trust, 0` | J |
| `crates/duduclaw-memory/src/engine.rs:3834` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = 'origin_purge', invalidated_at = ?1 WHERE agent_id = ?2 AND` | J |
| `crates/duduclaw-memory/src/engine.rs:3879` | `UPDATE memories SET origin_trust = ?1 WHERE id = ?2 AND agent_id = ?3` | J |
| `crates/duduclaw-memory/src/engine.rs:3957` | `UPDATE memories SET valid_until = ?1, invalidated_by_event = ?2, invalidated_at = ?1 WHERE agent_id = ?3 AND subject = ?` | J |
| `crates/duduclaw-memory/src/engine.rs:4155` | `UPDATE memories SET valid_until = ?1 WHERE agent_id = ?2 AND subject = ?3 AND predicate != 'status' AND valid_until IS N` | J |
| `crates/duduclaw-memory/src/engine.rs:4185` | `UPDATE memories SET valid_until = ?1 WHERE agent_id = ?2 AND valid_until IS NULL AND subject LIKE 'decision:%' AND subje` | J |
| `crates/duduclaw-memory/src/engine.rs:4215` | `UPDATE memories SET valid_until = ?1 WHERE agent_id = ?2 AND subject = ?3 AND valid_until IS NULL` | J |
| `crates/duduclaw-memory/src/engine.rs:4645` | `UPDATE memories SET access_count = access_count + 1, last_accessed = ?1 WHERE id = ?2` | J |
| `crates/duduclaw-memory/src/engine.rs:5237` | `INSERT INTO memories (id, agent_id, content, timestamp, tags, layer, importance, access_count, last_accessed, source_eve` | R |
| `crates/duduclaw-memory/src/engine.rs:7762` | `INSERT INTO memories (id, agent_id, content, timestamp, tags, layer, importance, access_count, source_event, valid_from,` | T |
| `crates/duduclaw-memory/src/gdpr.rs:315` | `DELETE FROM memories WHERE id IN ({in_list})` | D |
| `crates/duduclaw-memory/src/gdpr.rs:392` | `INSERT INTO memories (id, agent_id, content, timestamp, tags, layer, importance, source_event, subject, predicate, valid` | R |
| `crates/duduclaw-memory/src/label_gate_tests.rs:37` | `INSERT INTO memories (id, agent_id, content, timestamp, source_event, predicate) VALUES (?1, ?2, 'planted', 'now', 'gdpr` | T |
| `crates/duduclaw-memory/src/label_gate_tests.rs:106` | `INSERT INTO memories (id, agent_id, content, timestamp, importance) VALUES ('q-old', ?1, 'old', ?2, 0.5)` | T |
| `crates/duduclaw-memory/src/lifecycle.rs:192` | `UPDATE memories SET agent_id = ?1 WHERE agent_id = ?2{}` | J |
| `crates/duduclaw-memory/src/lifecycle.rs:380` | `INSERT INTO hdst.memories (id, agent_id, content, timestamp, tags, created_at, layer, importance, access_count, last_acc` | R |
| `crates/duduclaw-memory/src/lifecycle.rs:528` | `DELETE FROM main.memories WHERE agent_id = ?1{nf_mem}` | D |
| `crates/duduclaw-memory/src/lineage/conversations_tests.rs:13` | `INSERT INTO memories(id,agent_id,content,timestamp) VALUES (?1,?2,?1,?3)` | T |
| `crates/duduclaw-memory/src/lineage/conversations_tests.rs:46` | `UPDATE memories SET quarantined=1 WHERE id='quarantined'` | T |
| `crates/duduclaw-memory/src/lineage/conversations_tests.rs:47` | `UPDATE memories SET valid_until=?1 WHERE id='expired'` | T |
| `crates/duduclaw-memory/src/lineage/conversations_tests.rs:48` | `UPDATE memories SET superseded_by='new' WHERE id='superseded'` | T |
| `crates/duduclaw-memory/src/lineage/conversations_tests.rs:49` | `UPDATE memories SET valid_from='2099-01-01T00:00:00Z' WHERE id='future'` | T |
| `crates/duduclaw-memory/src/lineage/tests.rs:183` | `INSERT INTO memories (id, agent_id, content, timestamp) VALUES ('legacy', ?1, 'old', '2026-01-01T00:00:00Z')` | T |
| `crates/duduclaw-memory/src/lineage/tests.rs:560` | `INSERT INTO memories (id, agent_id, content, timestamp) VALUES (?1, ?2, 'back', 'x')` | T |
| `crates/duduclaw-memory/src/novelty_gate.rs:272` | `INSERT INTO memories (id, agent_id, layer, quarantined) VALUES (?1, ?2, ?3, 0)` | T |
| `crates/duduclaw-memory/src/novelty_gate.rs:393` | `UPDATE memories SET valid_until = '2020-01-01T00:00:00Z' WHERE id = 'm1'` | T |
| `crates/duduclaw-memory/src/user_code.rs:1069` | `UPDATE memories SET supersedes = ?1 WHERE id = ?2` | T |
| `crates/duduclaw-memory/src/vector.rs:198` | `UPDATE memories SET embedding = ?1, embedding_model = ?2 WHERE id = ?3 AND agent_id = ?4` | J |
| `crates/duduclaw-memory/tests/supersession_trust_guard.rs:571` | `UPDATE memories SET origin_trust = 1.0 WHERE id = ?1` | T |
| `crates/duduclaw-memory/tests/supersession_trust_guard.rs:968` | `UPDATE memories SET ingested_at = '2020-01-01T00:00:00+00:00', timestamp = '2020-01-01T00:00:00+00:00' WHERE id = ?1` | T |
| `crates/duduclaw-memory/tests/supersession_trust_guard.rs:1002` | `UPDATE memories SET origin = NULL, origin_trust = 1.0 WHERE id = ?1` | T |
| `crates/duduclaw-gateway/src/memory_migrate.rs:333` | `INSERT INTO main.{table}`, table=`memories` | R |

## 變更檔案

- `CHANGELOG.md`
- `crates/duduclaw-cli/src/mcp_memory_handlers.rs`
- `crates/duduclaw-core/src/lib.rs`
- `crates/duduclaw-gateway/src/handlers/memory_rpc.rs`
- `crates/duduclaw-gateway/src/handlers/search_rpc.rs`
- `crates/duduclaw-gateway/src/memory_migrate.rs`
- `crates/duduclaw-memory/src/engine.rs`
- `crates/duduclaw-memory/src/engine/script_conversion.rs`
- `crates/duduclaw-memory/src/gdpr.rs`
- `crates/duduclaw-memory/src/lib.rs`
- `crates/duduclaw-memory/src/lifecycle.rs`
- `crates/duduclaw-redaction/src/token.rs`
- `docs/features/10-cognitive-memory.md`
- `docs/features/55-data-sources.md`
- `docs/features/ja-JP/10-cognitive-memory.md`
- `docs/features/ja-JP/55-data-sources.md`
- `docs/features/zh-TW/10-cognitive-memory.md`
- `docs/features/zh-TW/55-data-sources.md`
- `wiki/duduclaw-kb/architecture/subsystem-reference.md`
- `crates/duduclaw-core/src/redaction_text.rs`
- `crates/duduclaw-memory/src/display_index.rs`
- `crates/duduclaw-memory/src/engine/display_index_tests.rs`
- `crates/duduclaw-memory/src/engine/display_search.rs`
- `wiki/impl/v187-rm195-masked-index.md`
