# v1.87 RM-195 遮罩記憶索引實作交接

狀態：三項 NO-GO 修正的程式、測試與文件已撰寫，未提交。此次嘗試 `CARGO_INCREMENTAL=0 cargo test --locked -p duduclaw-core --lib -j 2 redaction_text`，在編譯前因沙箱無權開啟 `/Volumes/Build/cargo-build/0f/7bcb885adb926a/debug/.cargo-build-lock`（Operation not permitted）而停止；未重試、未改 target 路徑，redaction／memory 測試也未執行。gateway／CLI 建置依交辦留給 Claude，未執行 cargo fmt。以下是實作交接，不能作為測試通過或安全審查放行的證據。

## Schema 與搜尋

- `memories_display(rowid INTEGER PRIMARY KEY, memory_id TEXT UNIQUE NOT NULL, masked_text TEXT NOT NULL)`：rowid 為 SQLite 自動配發的投影主鍵，以 memory_id 關聯原始記憶 id，不依賴可能因 VACUUM／重建而改變的 memories.rowid，內容為 core 投影後的 Rust `to_lowercase()`。
- `memories_display_fts(masked_text)`：獨立 FTS5 表，`tokenize='trigram case_sensitive 1'`，只保存遮罩小寫文字；不使用原本的 `memories_fts`。
- `memories_display_dirty(memory_id TEXT PRIMARY KEY)`：僅保存待重建 id，不存原文。
- `memories_display_state(singleton, version, ready)`：目前 version 2，舊版投影全數排入 dirty 後分批重建，回填完成才 ready；中斷後沿 dirty 清單續跑。
- core `redaction_text::token_spans` 是唯一有效 token 掃描器。候選以第一個 `>` 結束；有效就輸出 range/category/hash 並跳到結尾，無效只越過 ASCII `<`，繼續尋找內層 token。候選檢查受最大 canonical token 長度限制，巢狀輸入維持線性掃描；range 來自 ASCII delimiter，保證 UTF-8 boundary。core rewrite helper 保留 span 以外的原文、不重掃替代文字，搜尋投影把每個有效 token 換成一個 ASCII 空白，完全不讀 vault。格式錯誤的外層仍可搜尋，但內層有效 token 的類別／hash 不入投影。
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

## NO-GO 修正（2026-12-04）

### 1. 巢狀 token 與掃描點盤點

| 原掃描點 | 處理 |
|---|---|
| core `redaction_text::text_for_display_search` | 經 core rewrite helper 使用共用 scanner |
| redaction `pipeline::rewrite_tokens` | 刪除自有 traversal，委派 core；display、JSON mask、restore 一起生效 |
| redaction `pipeline::token_spans` | 改收集共用 scanner 的 ranges，保護內層有效 token 不被重複去識別化 |
| redaction `locate::scan_tokens` | 改用共用 scanner，定位／驗證不漏內層 token |
| redaction `egress::extract_tokens_from_str` | 改用共用 scanner，egress 核准與 scope 檢查納入內層 token |
| redaction `egress::replace_in_str` | 委派 pipeline rewrite，保留原先 Keep／Replace 決策 |
| gateway `thinking/narration::mask_tokens` | 原本 split／rsplit traversal 已能找內層，仍收斂為 core helper，維持無類別的 `〔已遮蔽〕` |
| redaction `token::mask_tokens_for_display` 的 `contains` | 保留無 prefix 的快速返回；有 prefix 一律交共用 rewrite，不會跳過內層 |
| CLI `mcp_redaction::args_contain_tokens`、gateway `redaction_proxy::args_contain_tokens` | 保留寬鬆 prefix 快篩，遇到 malformed 外層仍進入 egress；實際辨識已收斂 |
| gateway `redaction_sources::restore_for_user`、`channel_reply/entry.rs` | 保留無 prefix 的快速返回；實際還原使用 pipeline |
| CLI `mcp_dispatch.rs` workflow prefix 檢查 | 保留更嚴格的拒絕規則：任何 token-shaped prefix 都拒絕，無跳過有效 token 的遍歷 |
| gateway `team_history/mask.rs` 的 `<REDACT:[^>\r\n]*(?:>|$)` regex | 保留故意較寬的遮罩：整段（包含 malformed／內層 hash）被覆蓋；跨換行時 regex 會另找內層，不是保留候選的漏洞 traversal |
| core `token_parts`、redaction `Token` 建構／accessors | 單一 canonical token 的 grammar／已驗證欄位讀取，非任意字串遍歷，保留 |
| 其他字面值與 prefix 命中 | 測試 fixtures／assertions；auth status、OAuth、refresh、credential prefix 是不同協定，未變更 |

盤點使用 `TOKEN_PREFIX`、`"<REDACT:"` 與 `find("<REDACT` 搜尋 `crates/`。restore 的行為刻意改變：malformed wrapper 內的有效 token 會經既有 vault、scope 與 target 檢查後還原，顯示則遮罩。不改授權規則。新增真實 pipeline round-trip 與 egress 替換測試；沒有找到需要維持「跳過內層」的 restore 測試，唯一撤換的是上述 byte-parity 測試。

### 2. FTS5 實體刪除與舊資料清理

- `memories_fts`、`key_facts_fts`、`memories_display_fts` 在各自 schema init 執行持久的 `secure-delete=1`。key-facts FTS 建表失敗不再忽略。另有 `wiki_fts` 位於 wiki DB，不是本次 memory.db 的 GDPR／forget-source FTS。
- 依 [SQLite 官方文件](https://sqlite.org/fts5.html#the_secure_delete_configuration_option)，FTS5 secure-delete 自 3.42.0 提供；core `PRAGMA secure_delete` 仍須另外開啟。Cargo.lock 的 libsqlite3-sys 0.39.1 本機 bundled 標頭為 SQLite 3.54.1，支援此功能。程式檢查 runtime version，設定失敗帶明確錯誤停止開庫，不退回未保護模式。使用這項 FTS 格式後不支援 SQLite <3.42.0 直接降版讀寫。
- GDPR 與 forget-source 刪除在交易前開啟 core secure_delete。第二輪修正後，成功必須等 finalize 完成才還原原值；pending 保留 ON，rollback 且沒有其他 pending 才還原。讀取／還原 pragma 失敗會回報錯誤，不使用預設值或忽略錯誤。
- 顯示投影升級亦在 core secure_delete ON 下執行，移除舊版可能含 hash 的投影。
- 顯示 backfill 完成後，`secure_delete::cleanup_legacy` 先在 immediate transaction 內領取工作，再以獨立 immediate transaction 對三張 FTS 執行 optimize。WAL 模式再執行 TRUNCATE checkpoint，檢查回傳 busy/log/checkpointed，不能只看 SQL 有無報錯。
- `memory_fts_erasure_state(singleton=1, version=1)` 只在 optimize 與 checkpoint 全部成功後記錄；失敗向上傳至 engine open，中斷可重跑，完成後每次開庫只檢查 marker，不重做 optimize。這不承諾清除外部備份、快照或其他儲存副本。

### 3. 搜尋錯誤不洩漏索引資訊

- core 新增 `DuDuClawError::MemoryIndexNotReady`，memory 公開 `display_index::is_not_ready` 以型別判斷，沒有比對 SQLite 訊息。
- gateway `search_rpc::memory_search_error` 用 `tracing::warn!` 記錄 agent id 與完整 error，不附 query 或記憶本文。
- WS error 使用 `{code, message}`：未就緒為 `memory_index_not_ready`／「記憶搜尋索引正在整理，請稍後再試」；其餘為 `memory_search_unavailable`／「記憶搜尋暫時無法使用」。
- `search.query` 與 `memory.search` 的 engine open、search_display 錯誤都使用此回應；`memory.search` 的開庫分支於第二輪補齊。其他 handler 未重構。

### 本輪變更檔案（相對 cf115dc80）

- core：`src/redaction_text.rs`、`src/error.rs`。
- redaction：`src/pipeline.rs`、`src/token.rs`、`src/locate.rs`、`src/egress.rs`。
- memory：`src/secure_delete.rs`（新增）、`src/display_index.rs`、`src/engine.rs`、`src/engine/display_index_tests.rs`、`src/engine/forget_source/apply.rs`、`src/gdpr.rs`、`src/lib.rs`。
- gateway：`src/handlers/search_rpc.rs`、`src/handlers/memory_rpc.rs`、`src/thinking/narration.rs`。
- 文件：本檔、`CHANGELOG.md`、`docs/features/{,zh-TW/,ja-JP/}{10-cognitive-memory,55-data-sources}.md` 六份。55-data-sources 原本沒有 GDPR／來源遺忘保證，本次補的是 nested token 搜尋／遮罩語意；10-cognitive-memory 三語補上實體移除索引及範圍限制。

### 本輪新增驗證（尚未執行）

- core：nested／adjacent／malformed、UTF-8 ranges、grammar 邊界。
- redaction：明確投影輸出、nested placeholder、JSON mask、locate、保護 span、pipeline restore、egress 收集／還原。
- memory：nested 的 email／完整 hash／長短 hash 片段零命中、前後文字仍命中；三表 `_config` secure-delete=1；GDPR／forget-source 前先確認 canary 存在，刪後掃描 `_data`／`_content`／`_docsize` 每個 text/blob 欄位確認無 canary，pragma OFF／FAST 還原。
- memory：v1 含 hash 的投影重建、歷史刪除 segment 清理、成功 marker 一次性、marker 寫入失敗使開庫失敗並可重試、busy checkpoint 不標成功並可重試、typed not-ready、GDPR rollback 還原 pragma。
- gateway：固定 code/message 與 private SQL 訊息不入回應的單元測試；依交辦未建置或執行。

## 測試交接（全部未執行）

新增於 `crates/duduclaw-memory/src/engine/display_index_tests.rs`：

- `masked_index_matches_reference_scan_and_scope`：舊 scan reference 等價性，CJK 1／2／3+ 字、大小寫、Unicode、相鄰／多 token、token category/hash miss、FTS 引號與運算子、NUL、隔離／過期／其他 agent、同／異對話與 import lineage、500 字截斷、300 筆候選後的最高分、不同 limit。
- `masked_index_store_update_delete_and_rollback`：store／update 立即同步、projection／FTS 不含有效 token 類別及 32-hex、索引失敗導致 content rollback、forget 刪除。
- `masked_index_supersession_and_forget_source`：supersession 資格及索引完整性、forget-by-source 同步刪除。
- `masked_index_backfill_partial_repair_and_failure_is_explicit`：600 列舊 DB、每批 256、第二批失敗時第一批保留、未就緒搜尋報錯、恢復、新投影鍵上的孤兒 FTS 修復、缺 FTS 列／整表、重複開啟冪等。
- `masked_index_survives_memory_rowid_renumbering_and_vacuum`：刪除部分記憶、原生連線明確重編 rowid 並執行 VACUUM，再新增會重用原表 rowid 的記憶，逐筆與 reference scan 比對並驗證投影／FTS 同步。
- `masked_index_raw_connection_invalidates_without_sql_functions`：另一個未註冊函式的原生連線更新／REPLACE／刪除，ready 拒絕 dirty、搜尋補建。

redaction `token.rs` 的 `display_search_core_projection_matches_pipeline_bytes` 已移除，改成 `display_search_masks_nested_and_adjacent_tokens` 的行為斷言。舊測試比較兩個具有相同缺陷的 traversal，不能證明保密性；新測試明確斷言內層 token 消失、顯示 placeholder、搜尋投影不含類別／hash，並保留 malformed／未閉合文字的斷言。大小寫／類別長度／Unicode 等 grammar 行為也由 core 新測試涵蓋。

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


## NO-GO 第二輪修正（2026-12-04）

### 實體清除與回傳狀態

- GDPR 與 forget-by-source 共用 `secure_delete::finalize_erasure`。刪除交易提交前，在既有 `memory_fts_erasure_state` 寫入隨機 `cleanup_token`，與刪除一起提交；即使提交後程序中斷，下一次開啟仍能重試。
- 提交後保持 core `secure_delete=ON`，執行 `wal_checkpoint(TRUNCATE)` 並檢查回傳列：WAL 模式必須 `busy == 0`、`log >= 0` 且 `log == checkpointed`；非 WAL 模式不需 checkpoint。只有成功後才清除相同 token 的標記；並行刪除換了 token 時，不能清掉後來那筆的工作。
- checkpoint 或清標記失敗會保留 pending，回傳 `cleanup_pending=true` 並在伺服器記錄細節。正常成功才還原原本 OFF／ON／FAST；pending 時選擇保留 ON。重試成功後也可能繼續 ON，採較安全的連線政策，不持久化跨連線的舊 pragma 模式。
- 引擎開啟時先檢查標記並重試；GDPR 與來源刪除進入前也重試，包括已套用的來源計畫。每次刪除不再 optimize：三張 FTS 已啟用 FTS5 secure-delete。
- `GdprEraseSummary`、`ApplyReport` 新增 `cleanup_pending`；持久化 apply report 在提交前記為 pending，讀取報告時依目前 DB 標記覆寫，避免歷史狀態誤導。此狀態保守地涵蓋整個 memory DB。
- CLI `memory forget-source apply/resume` 顯示「已刪除；實體清除尚未完成，稍後會自動重試」與 DEGRADED（沿用結束碼 3）；GDPR 把該訊息加入未完成項目，後續 review/session 清除照常執行，最終非零結束。gateway apply 稽核帶 cleanup_pending；斷線忘記流程在 pending 時保留未完成狀態，不寫完成收據。重試時機是引擎開啟／下一次刪除，並未新增定時清除服務。

### 舊索引清理狀態機

既有 singleton 表保留 version，補上 state、claimed_at、claim_id、cleanup_token。欄位升級與領取各在 `BEGIN IMMEDIATE` 下執行；領取鎖內重新檢查 version 與 running 時間，version=1 直接略過，十分鐘內的 running 略過，pending／過期 running 才換新 claim_id 並提交。接著另開寫入交易確認 claim 所有權、optimize 三張 FTS、寫 pending 標記、提交，再執行共用 finalize；成功後才將相同 claim 標為 completed／version=1。失敗設回 pending，程序直接死亡則留下可在十分鐘後重新領取的 running。第二個 opener 不等第一個 optimize 完成。

### 搜尋錯誤

`memory.search` 的 engine open 錯誤改走 `memory_search_error`；`search.query` 的 open 與 search 原本已走同一 helper。用戶端只得到 `memory_index_not_ready` 或 `memory_search_unavailable` 與固定繁體中文訊息；原始錯誤只記在伺服器。mapping 測試加上含私有路徑的 open 錯誤案例。

### 測試與驗證限制

新增檔案型 WAL 測試，GDPR／forget-source 各覆蓋正常與 busy：先證明 canary 已落在主 DB，刪除後掃描主 DB 與 -wal；busy 時保留第二連線的讀取交易，確認結果、標記與 ON，關閉 reader 後保留原引擎再開新引擎，驗證標記清除與 canary 消失。另測已套用來源計畫重試、兩個連線並行領取僅執行一次 optimize 路徑、過期 claim 恢復、舊兩欄表升級、清標記出錯時維持 pending／ON。既有 legacy busy 測試改檢查可恢復狀態。

本輪只嘗試指定指令 `CARGO_INCREMENTAL=0 cargo test --locked -p duduclaw-memory --lib -j 2`。Cargo 在開啟 `/Volumes/Build/cargo-build/0f/7bcb885adb926a/debug/.cargo-build-lock` 時被沙箱拒絕（Operation not permitted），尚未編譯或執行測試；未重試或改 target。gateway／CLI 建置與其測試留給 Claude。本輪未執行 cargo fmt，未 commit；此記錄不代表測試通過或安全放行。
