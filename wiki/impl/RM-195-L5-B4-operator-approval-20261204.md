# RM-195 L5-B4：leak-test 操作者核准交接

分類：L2 Internal／實作交接。分支：`feat/v187-195-b4gate-20261204`，交辦基底 `3768fb79a`。

狀態：程式、測試案例與文件已修改；編譯、測試及活體驗證尚未執行，待 reviewer 驗收。沒有 commit、CHANGELOG 變更、cargo／cargo fmt／vitest 執行，也沒有開 sub-agent 或新增 worktree。

## 設計

1. `redaction_leak_test` 加入 `OPERATOR_CLI_KINDS`，使用既有 `KindSpec`、`Binding`、`Filing`、`gate()` 與原子 `consume_approved`。既有 Dashboard 核准、可見性、聊天通道拒絕及通知流程皆由此 registry 取得政策。
2. 保留第一次送單、提示到 Dashboard、非零退出、核准後重跑同一指令的既有操作方式。沒有新增可自行傳入的 `--approved` 或跳過核准開關。
3. gateway 的 `/api/internal/operator/redaction-leak-test` 才能在產品流程中消耗核准。CLI 不直接開啟核准資料庫。請求與回應使用既有 HMAC helper，以 installation identity key 簽章，分離 request/response domain；請求有時間、nonce、loopback、重播及速率檢查，HTTP 禁用 proxy／redirect、5 秒 timeout、4 KiB 大小上限。核准成功的回應綁定本次 nonce、請求摘要、核准 ID、核准者與 15 秒回應期限，不能把舊回應帶到下一次呼叫。
4. CLI 將 canonical deployment home、cwd、員工、工具、原始 `--arg` 陣列（含順序與表示法）、`--user-text`、`--out`、`--keep` 序列化後，以長度前綴 SHA-256 helper 綁定。核准 kind／action 固定為 leak-test。非 UTF-8 路徑不能序列化時拒絕，不採 lossy conversion。取得核准後沿用同一個 home 與輸出路徑基準執行。
5. 請求建立後 300 秒到期；共用 gate 同時限制核准決定後 5 分鐘。已使用、過期或不同參數不會執行測試；如同既有命令，可另建待核准請求。消耗核准前後均從 `users.db` 確認核准者仍是 Active Admin；不存在、撤權或資料庫不可讀時拒絕，不接受 bootstrap `system` fallback。
6. CLI 在讀取規則／資料設定並複製部署資料、建立測試 home、啟動假模型／測試 gateway、寫出報告之前，先完成授權。缺少 key、無法解析設定、gateway 不可達或回應無法驗證都拒絕。首次送單不產生 FAIL 報告，因為測試尚未開始。
7. 核准卡只保存員工、工具、keep 與參數摘要；不保存查詢原值、測試文字、輸出路徑。CLI 在拒絕時顯示相同摘要，供操作人員與卡片比對。原有 env／Bash／PowerShell 檢查保留為輔助防線。

本次沿用既有 operator gate 的信任邊界：保護產品執行路徑，並非 OS 隔離。擁有不受限的同帳號檔案權限、能直接修改核准／使用者資料庫或讀取 installation key 的程序，不在此流程能單獨阻止的範圍。未執行活體攻擊驗證，不宣稱 L5-B4 已經 reviewer 判定 FIXED／GO。

## 修改檔案與定位

| 檔案：行 | 變更 |
| --- | --- |
| `crates/duduclaw-cli/src/redaction_leak_test/mod.rs:418` | 執行前 gateway 授權、精確參數綁定、固定 home／cwd；576 行起增加 CLI 回歸案例 |
| `crates/duduclaw-cli/src/ai_session_guard.rs:14` | 說明 leak-test 也需要 Dashboard 核准 |
| `crates/duduclaw-gateway/src/redaction_leak_approval.rs:15` | 新 kind、短效一次性 gate、live Admin 查驗、簽章 loopback route／client |
| `crates/duduclaw-gateway/src/redaction_leak_approval_tests.rs:20` | 授權生命週期、不同參數、Admin／可見性、HTTP 及簽章回歸案例 |
| `crates/duduclaw-gateway/src/approval/operator_cli_gate.rs:120` | 註冊新 kind |
| `crates/duduclaw-gateway/src/lib.rs:267` | 匯出模組 |
| `crates/duduclaw-gateway/src/server.rs:3635` | 真實 gateway 掛載 route |
| `web/src/components/inbox/ApprovalDetailPanel.tsx:113` | 新 kind 的說明渲染 |
| `web/src/components/inbox/ApprovalDetailPanel.test.tsx:1160` | en／zh-TW／ja-JP 標籤與說明測試 |
| `web/src/i18n/en.json:4224` | 英文 kind 標籤；4713 行為核准說明 |
| `web/src/i18n/zh-TW.json:4224` | 繁體中文 kind 標籤；4713 行為核准說明 |
| `web/src/i18n/ja-JP.json:4224` | 日文 kind 標籤；4713 行為核准說明 |
| `docs/features/55-data-sources.md:641` | 英文操作步驟、期限、綁定與拒絕行為 |
| `docs/features/zh-TW/55-data-sources.md:641` | 繁體中文同步；修正「移除標記仍必定被 hook 阻擋」舊敘述 |
| `docs/features/ja-JP/55-data-sources.md:641` | 日文同步 |
| `docs/guides/dashboard-settings.md:1444` | 英文核准收件匣說明 |
| `docs/guides/zh-TW/dashboard-settings.md:1354` | 繁體中文核准收件匣說明 |
| `docs/guides/ja-JP/dashboard-settings.md:1362` | 日文核准收件匣說明 |
| `docs/guides/mcp-tools.md:1266` | 說明這是需要 Dashboard 核准的 CLI，沒有新增 MCP 工具 |
| `wiki/impl/RM-195-L5-B4-operator-approval-20261204.md:1` | 本交接報告 |

已執行 `git diff --check`，未發現空白格式錯誤；此結果不代表 Rust／TypeScript 已編譯或測試通過。

## Reviewer 要執行的精確測試

以下都尚未執行；依交辦，交由 reviewer 執行。Rust 指令從 repo 根目錄執行：

```bash
cargo test -p duduclaw-gateway --lib redaction_leak_approval::tests
cargo test -p duduclaw-gateway --lib approval::operator_cli_gate::tests
cargo test -p duduclaw-cli --lib redaction_leak_test::tests
cd web
npx vitest run src/components/inbox/ApprovalDetailPanel.test.tsx -t 'redaction leak-test operator approval'
```

新增案例覆蓋：

- 未核准：第一次只送單、第二次待核准仍不執行；CLI 不寫報告。
- 有效核准只執行一次；再次呼叫只能重新送單。
- 過期核准失效；不同摘要、工具、員工或 keep 不能使用既有核准。
- CLI 逐一變更 home、cwd、員工、工具、原始參數／順序、測試文字、輸出與 keep，摘要皆不同。
- live Admin 被降權／不存在／身分資料庫缺少時拒絕。
- 新 kind 為 Dashboard-only，讀取政策為 Admin，Manager／Employee 不能通過核准者檢查。
- 真實 loopback HTTP round trip 的送單、核准、消耗、重用拒絕。
- gateway 不可達；unsigned／偽造／過期／跨 nonce／跨參數回應拒絕。
- route 拒絕 unsigned、非 loopback、body 被替換及重播請求。
- 三語 kind 標籤與核准限制說明渲染。

既有 shared gate tests 同時涵蓋所有 registry kinds 的 channel／owner 決定拒絕與並發一次性消耗；本次未擴大修改共用 gate 行為。實際編譯與測試結果仍待 reviewer 提供。

## 額外盤點：仍依靠環境標記及靜態 shell 辨識的操作者邊界

這是針對已接入 operator-command guards 的原始碼盤點，不是全 repo 新一輪安全審查，也未動態驗證繞過。下列列的是「誰是操作者」的判斷；資料格式、檔案安全或業務限制不等於真人授權。依交辦，其他命令均未修改。

| 命令 | 證據 | 現況／額外限制 |
| --- | --- | --- |
| `agent pause/resume/freeze/unfreeze` | `crates/duduclaw-cli/src/agent_control_cmd.rs:81` | 明文註解即載明不送核准，環境標記＋Bash 為 speed bump |
| `agent export` | `crates/duduclaw-cli/src/agent_export_cmd.rs:14` | env gate 後直接匯出；另有輸出內容掃描與新檔案限制 |
| `meeting transcribe` | `crates/duduclaw-cli/src/meeting_cmd.rs:28` | env gate 後直接載入轉錄設定並執行；沒有 Dashboard 操作者核准 |
| `computer-profiles list` | `crates/duduclaw-cli/src/computer_profiles_cmd.rs:27` | env gate 後讀取 metadata；不解密／匯出登入 archive |
| `acp server`／`maintenance acp server` | `crates/duduclaw-cli/src/acp/server.rs:498` | session／identity env gate 後啟動 stdio server |
| `ops users mfa-reset`／`mfa-enrollment-code` | `crates/duduclaw-cli/src/users_mfa_cmd.rs:91` | env gate 後進入本機帳號資料庫；enrollment 另有 challenge 綁定，但沒有 live Admin CLI 授權 |
| `ops users mfa-setup-code` | `crates/duduclaw-cli/src/users_mfa_cmd.rs:63` | env gate，另限制 TTY 與首次設定狀態；非 Dashboard 核准 |
| `mcp init` | `crates/duduclaw-cli/src/mcp_init_cmd.rs:318` | env gate 後產生本機 token／client 設定；互動確認不構成 live Admin 核准 |
| `egress-leases list/clear` | `crates/duduclaw-cli/src/egress_leases_cmd.rs:30` | env gate；另要求 gateway 已停止，clear 綁定確認 token／備份；離線復原政策不能直接套本次線上 gate |
| 舊式 `import` | `crates/duduclaw-cli/src/portability.rs:120` | env gate；另拒絕隔離主機／禁止的舊式解析模式，並有鎖與安全匯入限制 |
| `license activate/refresh/import/deactivate/rebind/installation-key` | `crates/duduclaw-cli/src/license.rs:108` | 本機操作者區分仍靠 env＋Bash；gateway home、授權簽章及控制台 rebind 核准等是額外政策，不能概括為遠端授權也可繞過 |

另有相同類型、但使用 `bash_lane.rs:292` 的獨立 literal memory matcher，而非 `operator_cmd.rs` registry：`memory migrate-namespace`（`memory_namespace_cmd.rs:130`）與 `memory convert-script`（同檔 776 行）仍以 env gate 判斷操作者。

已受核准保護的命令也有不經 Admin 核准的查詢／準備子命令：`channel-ingress list/show`（`channel_ingress_cmd.rs:190`）、`computer-workspaces list`（`computer_workspaces_cmd.rs:252`）、`responsibility` 的查詢／未 confirm 預覽（`responsibility_cmd.rs:196`）、`publishers list`（`publishers_cmd.rs:96`）、`memory forget-source list/show/plan`（`memory_forget_cmd.rs:249`）。它們仍主要靠原有操作者 env／shell guard；真正 apply／變更流程另有既有核准，不列為「所有子命令都缺核准」。

額外發現：`mcp issue-refresh-token` 雖列入 `MCP_KEY_COMMANDS`（`crates/duduclaw-core/src/org_field_guard/operator_cmd.rs:46`），`crates/duduclaw-cli/src/lib.rs:12748` 的分支直接呼叫 `issue_refresh_token`，`mcp_refresh.rs:126` 也沒有 env gate。此路徑比「env＋literal」還少一層；本次僅列出，未變更其憑證發行政策。

不列為僅靠 env／literal 的案例：`tui` 另走 gateway 登入與 session（`tui_cmd.rs:60`）；`channels googlechat` 的持久寫入走 authenticated Admin RPC／MFA（`googlechat_cmd.rs:1`）；既有 channel-ingress、responsibility、forget-source apply、computer-workspaces 變更與 publishers add/remove 已有 operator approval gate。未對這些機制做第二輪完整安全審查。
