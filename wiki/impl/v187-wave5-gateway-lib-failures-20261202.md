# v1.87 wave-5 gateway lib 失敗修正交接

日期：2026-12-02。分支：`feat/v187-w5integ-20261202`。

狀態：PARTIAL（修正已寫入，未編譯、未執行測試）。本次依 `.w5-failures.txt` 的 40 個 panic 與原始碼追查；下列根因是靜態分析結論，不能當成測試通過證據。原始失敗清單保留，沒有修改或刪除。

## 逐群判斷

以下 gateway 路徑均以 `crates/duduclaw-gateway/src/` 為基準。

| 失敗群／數量 | 判斷與根因 | 修正與檔案 |
|---|---|---|
| Owner decision audit：12 | 測試 fixture 錯。`DecisionEnv.users=None`，而 `owner_confirm::audit::decided` 要求安全 audit 與使用者活動 audit 都成功；不是 owner ledger migration 失敗。 | `approval/owner_confirm/consumer_test_support.rs` 注入真實 `UserDb`；`approval/action_grant_owner_tests.rs` 的 edit-denial fixture 同步。涵蓋 action-grant 8、Google Chat 2、native confirmation 2。 |
| Drive owner confirmation：2 | 測試 fixture 錯。未提供 trusted reply target，正式程式依契約將 audience 設為 MultiParty，owner eligibility 正確拒絕。 | `google_identity/drive_write/approval_tests.rs` 的兩個 owner case 改用已驗證 Telegram 身分與明確 Private target；其餘無 target／群組 case 不變。 |
| Mail requester／egress single-use：3 | 正式程式錯。決定寫入 `requester:<channel>:<principal>`，消費 grant 的第二次權限檢查卻比對 `<channel>:<principal>`。 | `approval/action_grant.rs` 修正精確 marker 比對；即時 requester、policy、payload、ledger、expiry 與單次消費檢查保留。涵蓋 mail_requester 2 與 egress mail regression 1。 |
| Self-create delete retry：7 | 正式程式錯。`delete_self_created_under` 持有 users.db IMMEDIATE transaction；publication／compensation 又經 `replace_owner_only` 開第二條 SQLite writer 執行 policy fence，導致 busy timeout。 | `handlers/config_commit.rs` 增加綁定目標路徑的 `FencedReplacement`；`handlers/agents_archive.rs` 在現有 org／authority／profile／lifecycle locks 內、users.db 交易前先 durable fence，發布與補償共用該 fence。`handlers/tests/self_create_member_tests.rs` 補上交易失敗後 epoch 不回退的斷言。涵蓋 admin departed owner、committed retry cleanup、recreated incarnation、confirm quota、finalize failure、key failure、deleted profile pending record。 |
| Self-create INSERT column count：1 | 測試 fixture 錯。新增 `employee_nonce` 後，沒有欄位清單的六欄 INSERT SELECT 不再合法。 | `handlers/tests/self_create_member_tests.rs` 列明六個測試欄位；偽造 shared row 不取得 nonce，仍應被拒絕。 |
| Self-create edition／identity：1 | 測試 fixture 錯。停權會撤銷舊 credential epoch；恢復 active 不會使舊憑證復活，RPC 因而在 edition gate 前拒絕。 | 同檔在恢復 active 後建立新的 DashboardSession context，再測 Personal edition 拒絕。 |
| Migration schema catalog：3 | 正式 catalog 遺漏，加上 fresh-store 契約 fixture 過時。缺 `pending_question_json`、`continued_from` 與 triggers、message `turn_id`／`card_ref`、self-create nonce 與 incarnation heads／triggers。CCR references 已存在舊 catalog，不重複新增。 | `migration_import.rs`、`handlers/migration_authority_categories.rs` 更新預期 schema；import crate 增加完整精確 pins，保留舊 pins，區別 fresh／upgrade 欄位順序。詳見下節。 |
| Personal gate inventory：2 | 測試 inventory／來源碼契約過時。P1e 漏列 `chat.sessions.continue`、`users.manager_change_preview`；P1g 還比對舊 task-local 表達式與縮排。 | `handlers/personal_p1e_tests.rs` 記錄既有 handler gate：continue 先解析 session employee、重驗 own-channel／WebChat authority；manager preview 是 Enterprise-only Admin 人員 metadata。`handlers/personal_p1g_tests.rs` 對準 `authorize_snapshot_target` 與顯式 `origin`，仍確認 Personal 拒絕在 Admin shortcut 前，MemberKey 不走 shortcut。沒有擴大正式 allowlist。 |
| Run identity source contract：1 | 測試錯。runtime trait 入口已改名 `execute_prepared`，舊測試尋找 `execute` 而 unwrap None。 | `run_identity/tests.rs` 更新入口；protected branch 禁止發 run credentials／傳 env 的斷言保留。 |
| Goal question revision：1 | 測試錯。needs_human → pending 會觸發 task authority epoch 更新，回答後 revision 應加一。 | `task_store/review.rs` 改成 `pending.authority_revision + 1`；不修改正式 authority trigger。 |
| Goal create webchat proof：1 | 測試 fixture 不完整。缺可載入的 employee profile 與 gateway config，main-target gate 無法證明普通員工而拒絕。 | `goal_create_core.rs` 使用現有 `write_agent` fixture 建立 specialist，補可讀 config；無效 proof 留 task 且禁止通知的斷言保留。 |
| Chat sessions continue：2 | 測試錯。dispatch 的 MemberKey gate 比 handler 更早拒絕，回傳結構化 `member_key_forbidden`；audit failure fixture 又假設 setup 尚未建立 audit 檔。 | `handlers/chat_sessions_continue_tests.rs` 區分 adapter／dispatch 錯誤契約；只在該測試 temp home 先移除既有 audit 檔，再建同名目錄注入失敗。session／首則 notice rollback 斷言保留。 |
| Approval visibility owner：1 | 測試 fixture 錯。Admin AI card 的 durable rate gate 需要 `admin_user_id`，空 payload 無法建立合法 card。 | `handlers/approval_visibility_owner_tests.rs` 建立真實 Admin 並提供 payload 身分；owner 看不到 Admin-only cards 的斷言保留。 |
| Soft delete history：1 | 測試 fixture 錯。實際 panic 是 permission denied；新刪除 adapter 需要 handler 已注入 UserDb，原 fixture 只建立磁碟 DB。 | `handlers/tests/agent_files_rpc_tests.rs` 僅在此 case 注入 UserDb／JwtConfig；history 移入 trash 的斷言保留。 |
| Narration fail-closed：1 | 測試 fixture 錯。CONTRACT 是選用檔，缺檔代表空 contract；失敗 case 不應用「沒有建立檔案」模擬損壞。 | `channel_reply/cli_env_narration_tests.rs` 改寫入無效 TOML；仍要求 withheld 且沒有文字。 |
| Tool-loop step gate：1 | 測試 fixture 錯。回應 usage 全為零，streaming tap 會補估算 usage，整個 ChatResponse equality 因而失敗。 | `thinking/llm_tap_tests.rs` 提供非零 usage，隔離 display gate 的不變性測試；仍精確比較 response，檢查 18 個 step 的名稱與完整參數遮蔽。 |

## Migration catalog 與不匯入決策

修改 `crates/duduclaw-import/src/catalog.rs`、`catalog_tests.rs`，新增：

- `session-v187.sql`：fresh sessions 的欄位順序。
- `session-live-state-v187.sql`：message turn/card references 與 continuation index/triggers。
- `tasks-v187.sql`：fresh tasks 的 question 欄位順序、既有 origin proof 與 listing index。
- `users-incarnation-v187.sql`：self-create nonce 與 incarnation head table/triggers。

新增五種 session shapes（fresh、直接升級 <=1.80、來自 1.85 fresh、1.81 fresh、1.81 upgraded），兩種 task shapes（fresh、舊表追加 question），及 users wave-5 shape。既有 pins 保留，沒有把比對改為寬鬆或忽略額外欄位／trigger。

`pending_question_json`、`turn_id`、`card_ref`、`continued_from`、`employee_nonce`、incarnation heads 與相關 self-create 授權資料只辨識 schema，不新增 importer authorizer 讀取權限。它們是 live workflow／一次性卡片／原機身分資料，不匯入成新機可執行權限。既有 import regressions 已加入新 pins，但本次未執行。

## 驗證與剩餘工作

- 已執行：`git diff --check`，exit 0，無輸出。
- 未執行：編譯、gateway lib tests、import tests、cargo fmt。依交辦明確禁止編譯與測試執行，僅做靜態分析及修改。
- 沒有 rsync、Git 寫入指令、commit、merge、建立／移除 worktree 或 sub-agent。
- 沒有另外擱置的已知根因；40 個失敗都有對應修改。**40 個 case 是否通過仍全部未驗證**，schema fresh／upgrade 的 exact sqlite_schema 比對也需由驗證方實跑確認。
- 正式程式的主要修改為 mail requester 精確身分比對、self-delete policy fence／SQLite 交易邊界，以及 import schema catalog。這些修改及測試結果交由原派工方審查與驗證。
