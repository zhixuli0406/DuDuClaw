# RM-195 L5-B4：gateway 洩漏診斷

分類：L2 Internal／實作交接。舊 operator-CLI 核准、HMAC loopback 回覆與 CLI 指令已移除。

目前由 Dashboard RPC `redaction.leak_test.run` 執行：live Admin、綁定工作階段的密碼＋TOTP，以及每個檢查點重新讀取的 Personal owner 邊界；不提供 break-glass。harness 不建立暫存 home，規則、原文對照、金鑰與模型請求留在記憶體，只可保存固定格式摘要。

來源使用同一個已驗證 handle；Linux／macOS 以 handle 實際路徑與檔案身分檢查，其他平台拒絕。SQLite 使用最多 64 MiB 的唯讀記憶體快照，拒絕 WAL／側錄檔與涵蓋部署 home 的檔案允許根目錄。操作契約見 [資料來源說明](../../docs/features/zh-TW/55-data-sources.md#驗證實際模型請求)。

本輪依交辦未執行 cargo、cargo fmt、vitest 或原生驗收，未 commit；編譯、測試與安全放行由 reviewer 負責。
