# 028-P5：本人確認的單次授權消耗

狀態：PARTIAL，程式與回歸案例已撰寫，尚未編譯、執行測試或活體驗證。使用指定分支 `feat/v187-028-p5-20261202`，未提交，未更新 CHANGELOG。

## 行為

- `approval/action_grant.rs::verify_and_consume` 保留傳入 grant 的 employee／tool／arguments digest 核對。在既有 IMMEDIATE 交易取得鎖後重讀卡片，比對決定摘要、完整 payload、action kind、交辦人、決定者與決定時間，拒絕等待鎖期間的修改。
- `owner` token 必須通過 P4 的 `owner_confirm::accepts`，在同一筆交易內檢查完整 marker、帳本、本人資格與期限。不接受只有字串、缺列、缺表、不相符的決定或失效權限；所有工具的 owner 決定都適用，不能退回舊 mail requester 判斷。
- bound mail 的檔案、政策、environment hash 與 task snapshot 在消耗交易內再次驗證。舊通道決定須精確符合原始 decision context 才能使用 requester 資格；既有 dashboard 與 RM-143 分支保留。
- `google_identity/member_card.rs` 與 Chat／Drive 的 `decided_by_member` 明確接收消耗交易連線，接受通過帳本驗證的 owner 決定，保留各自帳號／憑證／操作快照資格。Drive 移除交易前重複的 decider 判斷，由 ActionGrant 交易完成最終核對。
- 核准仍以 CAS 從 approved 轉為 invalidated，理由為 `consumed:action_grant:<uuid>`。第二次消耗或競爭輸家拒絕；原 approval ID、decided_by、decided_at 與 `owner_decisions.approval_id` 保留關聯。這是授權最多消耗一次，不保證外部供應商已成功執行，也不提供失敗自動重送。
- Gmail 原生確認的正式流程不改，仍使用 `verify_and_consume`。三個 T3 consumer 的正式授權判斷不改，僅新增 owner 拒絕測試。沒有組裝 prompt，沒有新增公開工具或 standing-send 消耗路由（後者屬 P23）。

## 檔案

以下 Rust 路徑相對於 `crates/duduclaw-gateway/src/`：

- `approval/action_grant.rs`、`google_identity/{member_card,chat_send}.rs`、`google_identity/drive_write/approval.rs`：正式消耗路徑；ActionGrant 的顯示摘要另改用安全字元截取。
- `approval/action_grant_owner_tests.rs`、`approval/owner_confirm/{mod,consumer_test_support}.rs`：本人決定 fixture 與消耗案例。
- `google_identity/drive_write/approval_tests.rs`、`google_personal/chat_send_tests.rs`、`google_workspace/native_confirmation.rs`：Google 消耗案例及呼叫簽章同步。
- `approval/operator_cli_gate_tests.rs`、`isolation_background/store.rs`、`disconnect_forget_tests.rs`：三個 T3 拒絕 owner 的案例。
- `docs/features/05-security-defense.md` 與 `zh-TW/`、`ja-JP/` 對應頁：更新本人確認階段、消耗條件與未驗證界線。
- `wiki/duduclaw-kb/architecture/subsystem-reference.md`、本文件：模組位置與交接紀錄。

## 測試交接

依交辦未執行任何 gateway／cli cargo，也未執行 cargo fmt。以下命令交由 Claude 執行，不能視為已通過：

已重讀變更函式，搜尋 `decided_by_member` 全部呼叫點、`ActionGrant`／`OwnerProof`／`DecisionEnv` 建構點及 `GrantRefusal` matches（含測試與 CLI）；未新增 enum variant 或 struct 欄位。`git diff --check` 通過，新檔另確認沒有行尾空白；這些檢查不等於 Rust 編譯或測試通過。

```sh
cargo test -p duduclaw-gateway --lib approval::action_grant
cargo test -p duduclaw-gateway --lib google_identity
cargo test -p duduclaw-gateway --lib google_personal::chat_send_tests::owner_decided_chat_consumed_once_and_rechecks_authority
cargo test -p duduclaw-gateway --lib google_workspace::native_confirmation::tests::gmail_send_draft_owner_card_when_live_private_turn
cargo test -p duduclaw-gateway --lib google_workspace::native_confirmation::tests::gmail_send_draft_scheduled_owner_card_without_standing_grant
cargo test -p duduclaw-gateway --lib t3_consumers_refuse_owner
```

前兩項為工作包指定 filters；其餘涵蓋位於其他模組的本包案例。T3 filter 對應 `approval::operator_cli_gate::tests`、`isolation_background::store::tests`、`disconnect_forget::tests`；背景委派案例限 Unix。

新增 ActionGrant 案例：`owner_decided_mail_consumed_once`、`owner_prefix_without_ledger_refused`、`owner_consumption_rechecks_payload_ledger_expiry_and_revocation`、`owner_edit_denial_cannot_be_consumed`、`owner_odoo_grant_requires_explicit_policy_and_consumes_once`。涵蓋兩個 broker 的單次消耗、缺失／不符／不可讀帳本、偽造或畸形 marker、改參數／grant／重綁 payload、改摘要／answer、卡片與 binding 逾期、撤銷卡片、政策收緊／損壞、自我核准禁令、缺 users.db、權限降級、修改後重送拒絕，以及明確開啟 Odoo owner 政策。

Google 案例涵蓋 Drive／Chat 本人決定成功後的重播拒絕，以及缺帳本、改參數、權限／同意撤銷與 Drive 改為雙人政策的拒絕；Gmail 互動與排程確認加入實際本人決定與 grant 消耗，互動案例另驗證寄出內容摘要改變會拒絕。T3 案例刻意寫入 owner marker，分別無帳本／有相符欄位帳本，仍須拒絕。

未驗證：Rust 編譯與測試結果、真實 MCP run 恢復、寄信排入佇列及實際寄出、Google Chat／Drive I/O、UI 與通道按鈕、跨平台結果及獨立安全審查。未開 sub-agent、未另做自審。
