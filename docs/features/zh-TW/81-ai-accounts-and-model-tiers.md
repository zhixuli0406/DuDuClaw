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

API 金鑰帳號使用自己的金鑰查詢官方端點或已驗證的自訂服務網址。OAuth／訂閱帳號使用 CLI 說明或既有模型目錄。偵測到的 CLI 登入及環境金鑰以唯讀 `cli:<runtime>`、`env:<vendor>` 項目呈現；`[account_loading] inherit_host_credentials = false` 會停用這些主機憑證的探測。

`accounts.list` 增加 `vendor`、`probe_models`、`models` 與 `probe`。來源包括 `account_api`、`cli_help`、`cli_probe`、`cli_catalog`、`cli_bundled`、`fallback`、`price_table`。失敗時保留舊模型的來源及 `fetched_at`，用 `attempted_at`、`error`、`http_status` 記錄失敗嘗試；沒有舊結果就退回靜態目錄或該廠商價目表。401／403 記為 `error: "auth"`，不會因此改變帳號的憑證狀態或可用性。

HTTP 探測限制為 10 秒、2 MiB，同時最多探測四個帳號，只接受 HTTP 200 的 JSON 回應。不跟隨轉址、不使用環境代理；金鑰只放標頭，不放網址。不支援的廠商不會經此路徑送出請求。

`account_models.json` 只保存模型資訊、來源、時間與固定類別的錯誤，以暫存檔加重新命名更新，Unix 權限為 0600；不存憑證或端點網址。既有引擎模型快取仍獨立保留。

## 自架與其他相容服務

管理員可加入 `provider = "compat"` 的 API 金鑰帳號，必填 `label`（顯示名稱）及 `base_url`。儀表板也允許 OpenAI 相容預設廠商填自訂服務網址：OpenAI、xAI、DeepSeek、MiniMax、Groq、Together、Mistral、OpenRouter、Qwen。OAuth 與其他協定不接受自訂端點。

公開服務須使用 HTTPS。本機與私有網路須由管理員明確勾選確認（`allow_private_network = true`），才能使用 HTTP 或 HTTPS；HTTP 會以明文傳送金鑰與內容。即使已確認，link-local、雲端中繼資料、多播與保留服務位址仍會被拒絕。網址不得含帳密、查詢字串或片段。儲存時會驗證 DNS，因此主機名稱當下必須能解析。

```toml
[[accounts]]
id = "local-ai"
provider = "compat"
label = "辦公室推論服務"
base_url = "http://127.0.0.1:8080/v1"
allow_private_network = true
api_key = "secret://env/OFFICE_AI_KEY"
```

模型探測與 OpenAI 相容執行路徑共用端點規則。每次請求都檢查全部 DNS 結果，只連到已檢查的 IP，TLS 仍驗證原主機名稱。不跟隨轉址、不使用環境代理；模型清單、完成回應及串流回應每次上限皆為 2 MiB。金鑰只送往已驗證的來源。透過 `accounts.update` 變更 `base_url` 時必須重新提供 `key`，稽核只記錄新舊主機名稱。

執行時優先選擇與員工 `preferred_provider` 相符的可用受管帳號，包含 `compat`，用量與花費歸入該帳號。已設定的帳號池若超預算或憑證不可用，不會改用環境金鑰繞過限制。只支援官方端點的呼叫者不會取得自訂端點帳號的金鑰。員工引擎設為 `openai_compat`、廠商設為 `compat`，模型填服務提供的模型 ID。隔離執行 worker 維持原有端點支援範圍，不會取得自訂端點帳號憑證。
