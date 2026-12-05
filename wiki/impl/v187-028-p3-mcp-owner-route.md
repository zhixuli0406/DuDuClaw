# 028-P3：MCP 本人確認路由

日期：2026-12-02。L2 內部開發紀錄。程式與測試案例已寫入；未編譯、未執行測試。

## 實作範圍

- `crates/duduclaw-cli/src/mcp/approval.rs`：通用人工核准路徑不再只對 `mail_send + egress_guard` 嘗試本人路由。必須有 ActionGrant、`ApprovalSubject::ToolCall` 與 payload 的工具名稱完全一致、gateway 的種類與有效政策允許 owner，才呼叫 `request_owner_confirmation`。
- `crates/duduclaw-gateway/src/approval/mail_requester.rs`：新增 broker 預檢方法 `owner_confirmation_enabled`，直接使用既有 `owner_confirm::owner_tool_enabled`。不公開 OwnerProof、不複製種類表，也不將預檢當成身分授權；無持久儲存的 broker 回 false。正式建卡仍由 gateway 重驗 live turn、本人、grant、政策與 binding。
- route 回 `None` 或錯誤時，保留既有 approver 建卡、TTL、simulation、等待決定與單次授權消耗。失敗不會直接放行。
- `mcp_dispatch.rs` 現有 Policy Ask 已傳入 `ActionGrant::build` 的結果與 300 秒 TTL，無需改碼。P2 已完成的原生 Gmail 路由維持 300 秒本人卡、90 秒備援卡，block 規則仍先於建卡。
- `google_workspace/native_confirmation.rs` 只新增測試：P22 證實的排程來源在沒有常設授權時，經原生 Gmail 建卡入口產生 `scheduled` 的 Pending 本人卡，期限 300 秒。
- 三語安全功能文件與 subsystem reference 同步建卡行為、備援及未完成範圍。沒有新增工具或修改參數，所以 MCP 工具清單不變；未修改 CHANGELOG。

## 測試交接

依交辦限制，以下指令均未執行，由交辦者執行：

```sh
cargo test -p duduclaw-gateway --lib google_workspace::native_confirmation
cargo test -p duduclaw-cli --lib mcp::approval
```

CLI 新案例位於 `mcp::approval::owner_tests`：

- `generic_owner_tools_create_bound_cards_without_egress_marker`：Gmail、Google Chat、明確設為 owner 的 Odoo 訊息，以及既有 mail_send 建立綁定卡，保留參數、grant 與 simulation，待確認時不放行。
- `generic_owner_route_none_and_error_keep_approver_card`：無登錄回合與不合法 arguments 分別觸發 `None`／錯誤，仍建立原 approver 卡。
- `generic_owner_route_requires_grant_and_matching_tool_subject`：缺 grant、subject 不相符、install 類別不能進入本人建卡。
- `generic_owner_policy_override_retains_approver_card_with_live_turn`：已有真人回合仍服從逐員工 approver 覆寫。
- `owner_preflight_uses_live_policy_and_exact_categories`：精確工具種類、出廠政策、既有開關、逐員工政策、未知鍵、壞設定、不可讀設定與記憶體 broker。

Gateway 新案例：`google_workspace::native_confirmation::tests::gmail_send_draft_scheduled_owner_card_without_standing_grant`。沿用 P2 既有 `gmail_send_draft_owner_card_when_live_private_turn`、`gmail_send_draft_falls_back_to_admin_card`、`gmail_owner_route_error_retains_approver_card`、`gmail_block_rule_still_wins_before_owner_route`。

## 未驗證與界線

未執行 gateway／CLI build 或測試、`cargo fmt`、實際 Gmail 寄信、外部 MCP 程序的簽章 loopback 活測、本人決定端到端與原生平台驗收。新的本人決定 RPC、帳本、下游接受與常設授權自動寄送屬其他工作包。沒有提交或自審；交付前僅依交辦重讀變更函式、搜尋相關型別／呼叫點與檢查空白錯誤。
