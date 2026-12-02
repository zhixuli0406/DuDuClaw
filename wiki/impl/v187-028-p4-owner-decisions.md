# 028-P4：主人決定 RPC 與帳本

狀態：程式與測試案例已撰寫，尚未編譯或執行測試。分支為 `feat/v187-028-p4-20261202`；本包不提交、不更新 CHANGELOG。

## 已實作行為

- `me.approvals.list/get/decide` 僅接受已登入本人的 JWT session。成員金鑰、沒有 JWT session 的內外部 MCP 呼叫、`system` fallback、其他人的 session、失效憑證與待改密碼帳號均拒絕。註冊 member contract `since: 1.87.0`，在 extension 分派前保留整個 namespace，並明列成員金鑰拒絕規則。原 `approvals.decide` 的 Manager+ gate 不變。
- list 只回傳本人仍符合資格且未逾期的待決卡；get 在重驗資格後回傳明列欄位與 `digest`。提供寄信／聊天／Drive 的基本顯示欄位，不回傳原始 payload、execution binding、grant 或來源證明。
- `Decider::Owner(OwnerProof)` 走獨立的 bound 決定路徑，使用既有 `decision_lock`。proof 綁定本人、卡片 ID、摘要、JWT session、credential epoch、核准／拒絕選擇與修改意見；資格 proof 本身無法直接決定。
- 核准必帶小寫 SHA-256 `expected_digest`；拒絕未帶摘要時，仍綁定 gateway 本次讀取的快照。決定服務與交易內都重新檢查資格、摘要及憑證版本；RM-143 收據查詢使用同一條交易連線，不另開舊快照。workflow activation 不可取得 owner 權限。
- `owner_decisions` 為 approvals.db 的新增表。狀態、逸出後的 `answer` 與帳本同交易寫入；任一寫入失敗全部回滾。`edit_note` 僅接受拒絕，1～500 個 Unicode 字元，帳本只存逸出後 answer 的雜湊。
- `owner:<user_id>:<surface>` 以完整 `split(':')` 與精確 token 解析，只認 UUID 與 `web/telegram/googlechat`。本包 JWT 入口只鑄造 `web`，不接受呼叫者指定 surface；沒有任何 owner 決定借用 `dashboard:` 或 `chat-admin:` 身分。
- `owner_confirm::accepts(conn, rec)` 供 P5 在消耗交易內呼叫：核對完整 marker、帳本身分／surface／card／digest／決定／意見摘要／時間與目前資格、期限。重建待決快照比對原摘要；缺表、讀取錯誤、政策／權限變更皆拒絕。通道列另須有相符且已 consumed 的 `rm028` 收據。
- 寫入 `approval_owner_decided` 與 `approval.owner_decision`，不含修改意見內容；RPC 失敗記錄遮罩 principal 的 `approval_owner_refused`，同一人每分鐘至多五筆。決定提交後若附加稽核失敗，明確回報「決定已記錄」，不宣稱回滾。

## 範圍界線

P5 才接上寄信／Google Chat／Drive 等實際消耗端；本包提供驗證函式及交易內驗證案例，未新增 owner 執行捷徑。P6～P9 負責共用完整主人投影、可見性及各工具細節，P10 負責工具／草稿修改後重送，P17～P19 負責 Telegram／Google Chat 的 proof 鑄造與按鈕流程，P25 負責 `standing`。這些參數與通道決定入口不在本包放行。

## 修改檔案

路徑均相對於 `crates/duduclaw-gateway/src/`：

- `approval/owner_confirm/{mod,eligible,ledger,audit}.rs`：proof、資格重驗、帳本驗證與稽核。
- `approval/{binding,store}.rs`：bound authority、同交易決定／帳本與 schema。
- `approval/decision_service/{mod,identity,files_org}.rs`：Owner 分支及管理用途明確拒絕。
- `approval/decision_service/owner_tests.rs`：proof、交易、帳本與資格撤銷案例。
- `handlers/{mod,dispatch_org,member_contract}.rs`：分派、namespace 與金鑰限制。
- `handlers/owner_approvals_rpc{,_tests}.rs`：RPC、基本投影與交辦案例。
- 本文件：`wiki/impl/v187-028-p4-owner-decisions.md`。

## 驗證交接

依交辦未執行 gateway／CLI 編譯或測試，未執行 `cargo fmt`。已重讀變更函式，搜尋 `OwnerProof`／`WebDecision` 建構點及 `Decider`／`BoundAuthority` matches（含測試）；沒有開 sub-agent 或另做自審。`git diff --check` 通過（未追蹤的新檔另檢查行尾空白）。

交辦的兩個精確模組 filters：

```sh
cargo test -p duduclaw-gateway --lib handlers::owner_approvals_rpc
cargo test -p duduclaw-gateway --lib approval::decision_service
```

新增 RPC 案例：`employee_decides_own_card`、`employee_cannot_decide_others_card`、`approve_requires_expected_digest`、`digest_drift_refused`、`double_decide_once`、`dashboard_and_owner_race_one_winner`、`member_key_refused`、`edit_note_bounded_and_escaped`、`dispatch_owner_methods_and_keep_approvals_manager_gate`。

服務案例位於 `approval::decision_service::owner_tests`，涵蓋完整 marker 解析、未鑄造決定 proof 的拒絕、等待決策鎖後權限撤銷、交易未提交 RM-143 收據與 credential epoch 重驗、帳本寫入失敗回滾、帳本每欄竄改／缺列／政策收緊／權限撤銷，以及跨卡、拒絕轉核准、管理種類與 activation 拒絕。

未驗證：Rust 編譯／測試結果、實際 JWT WebSocket 與 UI、真實寄信或 Google 操作、通道按鈕、原生平台與獨立安全審查；以上由交辦者驗證。既有 P1 eligibility 回歸可另使用 `cargo test -p duduclaw-gateway --lib approval::owner_confirm`，本 session 未執行。
