# 028-P2：主人綁定卡建立路由

日期：2026-12-02。狀態：實作與測試案例已寫入，未編譯、未執行測試。L2 內部開發紀錄。

## 交付範圍

- `egress_guard/mail_approval.rs::create_owner_bound` 接受 P1 種類表中目前允許主人確認的工具，包括 Gmail、Google Chat、Odoo 訊息與 RM-131 允許 Member 確認的 Drive 工具。種類與政策共用 `owner_confirm` 判斷，不複製另一份工具白名單。本包沿用整合分支的 P1 固定政策（其中 Odoo 訊息目前允許 owner）；可設定政策表仍屬後續 P12。
- 要求有效 turn ID、物件 arguments、與工具／員工／參數完全相符的 ActionGrant，以及 1～`DEFAULT_TTL_SECONDS`（目前 3600）秒的 TTL。無 live turn、無已驗證本人、訪客、非私密 ingress 或政策不允許時回 `None`；格式與 grant 不符回錯誤。兩者均不代表允許執行。
- gateway 從 turn registry 取得 session、本人、對話範圍與排程來源，保留 task snapshot、taint、policy revision、simulation。建立前先以最終 binding／payload 寫入 P22 排程 receipt，再執行 P1 `eligible`；receipt 寫入失敗時，新工具不能取得主人卡。沒有卡片列的 receipt 不構成批准權限。
- `egress_client::request_owner_confirmation` 與同名 broker 方法供呼叫端使用。一般 MCP 程序沿用現有簽章 loopback URL、回應驗簽與 conversation turn ID；gateway 內的原生工具使用 task-local turn 呼叫相同建立函式，仍由 live registry 重解身分。原 `request_mail_approval`、`request_mail_requester` 保留相容入口。
- 依本次交辦，一併完成 `google_workspace/native_confirmation.rs` 的 Gmail 接線：主人卡 TTL 300 秒；回 `None` 或錯誤時，退回原 `mcp_call` approver 卡與 90 秒 TTL。block 規則仍在建卡前執行，批准後仍執行 `self.current()` 與 `verify_and_consume`。
- `mail_send` 保留 v1.86 requester route 的條件與群組／Admin 綁定行為，既有 simulation、task、LINE、widget、群組、簽章與 replay 測試保留，另補原交辦者核准後僅能消耗一次的回歸案例。

## 範圍界線

本包建立卡片，不增加 owner 決定 RPC、owner 帳本或 standing-send 自動批准。CLI 一般工具的 Category 路由切換仍屬 P3；本次僅提前接入明確交辦的 Gmail 原生路由。owner 決定與消耗授權仍需後續工作包整合，因此尚不能宣稱使用者已可完成主人確認寄信。未增加 CHANGELOG 項目。

## 驗證交接

依交辦限制，未執行任何 gateway／CLI 編譯或測試，未執行 `cargo fmt`。已重讀變更函式的 scope、型別、imports 與 async context，搜尋改名型別的所有建構點及呼叫點；未修改 enum variants。`git diff --check` 通過。

交辦者可執行以下實際模組 filters：

```sh
cargo test -p duduclaw-gateway --lib egress_guard::mail_approval::tests
cargo test -p duduclaw-gateway --lib approval::owner_confirm::tests
cargo test -p duduclaw-gateway --lib approval::mail_requester::tests
cargo test -p duduclaw-gateway --lib google_workspace::native_confirmation::tests
cargo test -p duduclaw-gateway --lib egress_client::tests::schedule_origin_request_carries_conversation_turn_and_egress_keeps_alias -- --exact
```

主要新增案例：`owner_bound_card_for_google_chat_and_odoo_message`、`turn_not_live_returns_none`、`grant_mismatch_rejected`、`ttl_bounds_enforced`、`owner_policy_and_unknown_tools_fall_back_without_cards`、`owner_bound_drive_tools_keep_rm131_policy`、`scheduled_gmail_owner_card_requires_persisted_source_receipt`、`mail_send_v186_requester_decision_and_single_use_regression`，以及 Gmail 主人卡、approver fallback、路由錯誤 fallback 與 block-rule 案例。

未驗證：Rust 編譯／測試結果、實際 Gmail 寄信、通道通知、owner 決定端到端及原生平台驗收。安全審查由交辦者安排。
