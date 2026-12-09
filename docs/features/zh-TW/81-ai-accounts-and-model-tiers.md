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

## 模型選單

員工表單、職務範本與個人 AI 設定的選單，預設只列出有可用帳號的雲端模型，本機模型仍會顯示。勾選「顯示全部」可查看其餘模型；瀏覽器會依登入使用者分別記住偏好。瀏覽器無法儲存時，仍可在目前選單切換。

已設定的模型若沒有可用帳號，會保留在最上方並標註「目前設定（沒有可用帳號）」，開啟選單不會清掉原值。沒有符合條件的模型時，可切換「顯示全部」或請管理員加入 AI 帳號；管理員會看到帳號頁連結。

模型清單合併引擎探測與目前帳號的探測結果，包含廠商、有無可用帳號、帳號數、最新探測來源與時間，不會公開帳號 ID。Codex 與 Grok 只計入主機 CLI 登入、允許繼承的環境憑證及啟用 CLI 使用的受管 API 帳號；僅供 API 使用的帳號不會讓這兩個引擎的模型變成可用。
