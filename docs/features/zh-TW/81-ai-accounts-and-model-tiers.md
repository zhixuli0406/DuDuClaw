# AI 帳號與模型清單

每個帳號都有自己的模型清單，記錄該憑證能取得的模型。取得清單不會改變輪替、憑證健康狀態或每月花費。

## 更新與停用探測

閘道啟動時及每 12 小時更新。`accounts.add` 或 `accounts.update` 成功後，只排入異動帳號。管理員可呼叫 `accounts.refresh_models { "account_id": "work" }`；省略 `account_id` 就更新全部帳號。

要停用探測，在既有 `[[accounts]]` 項目加入：

```toml
probe_models = false
```

省略時預設啟用。`accounts.add` 和 `accounts.update` 也接受這個布林欄位。停用後使用該廠商的價目表模型，包含已載入的價目表覆寫。`[[accounts]]` 陣列及 `[account_budget] timezone` 維持既有格式。

## 清單來源與錯誤

API 金鑰帳號只會用自己的金鑰查詢固定的官方端點。OAuth／訂閱帳號使用 CLI 說明或既有模型目錄。偵測到的 CLI 登入及環境金鑰以唯讀 `cli:<runtime>`、`env:<vendor>` 項目呈現；`[account_loading] inherit_host_credentials = false` 會停用這些主機憑證的探測。

`accounts.list` 增加 `vendor`、`probe_models`、`models` 與 `probe`。來源包括 `account_api`、`cli_help`、`cli_probe`、`cli_catalog`、`cli_bundled`、`fallback`、`price_table`。失敗時保留舊模型的來源及 `fetched_at`，用 `attempted_at`、`error`、`http_status` 記錄失敗嘗試；沒有舊結果就退回靜態目錄或該廠商價目表。401／403 記為 `error: "auth"`，不會因此改變帳號的憑證狀態或可用性。

HTTP 探測限制為 10 秒、2 MiB，同時最多探測四個帳號，只接受 HTTP 200 的 JSON 回應。不跟隨轉址、不使用環境代理；金鑰只放標頭，不放網址。不支援的廠商及帶有 `base_url` 的帳號不會經此路徑送出請求。

`account_models.json` 只保存模型資訊、來源、時間與固定類別的錯誤，以暫存檔加重新命名更新，Unix 權限為 0600；不存憑證或端點網址。既有引擎模型快取仍獨立保留。
