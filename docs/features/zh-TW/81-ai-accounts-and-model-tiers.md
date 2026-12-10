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

## 模型選單

員工表單、職務範本與個人 AI 設定的選單，預設只列出有可用帳號的雲端模型，本機模型也須符合適用的等級上限。勾選「顯示全部」可查看沒有可用帳號的模型；瀏覽器會依登入使用者分別記住偏好。瀏覽器無法儲存時，仍可在目前選單切換。

已設定的模型若符合等級上限，但沒有可用帳號，會保留在最上方並標註「目前設定（沒有可用帳號）」，開啟選單不會清掉原值。沒有符合條件的模型時，可切換「顯示全部」或請管理員加入 AI 帳號；管理員會看到帳號頁連結。

等級上限屬於授權限制。預設選單與「顯示全部」都不會顯示 `within_cap: false` 的模型，已儲存的模型也一樣；切換只解除帳號篩選。每筆模型除了帳號欄位，也可能帶有 `tier`（`{id, label}` 或 `null`）與 `within_cap`。

模型清單合併引擎探測與目前帳號的探測結果，包含廠商、有無可用帳號、帳號數、最新探測來源與時間，不會公開帳號 ID。Codex 可使用主機 CLI 登入、允許繼承的環境憑證及啟用 `cli_use` 的受管 OpenAI API 帳號；僅供 API 使用的帳號不會讓 Codex 模型變成可用。Grok 暫不支援受管 API 帳號：員工帳號池內只要有 xAI 帳號啟用 `cli_use`，就拒絕啟動並提示 `managed accounts are not supported for Grok yet`，即使模型清單顯示有帳號也一樣，不會改用主機登入。池內沒有這類帳號時，既有主機登入行為不變，仍須允許繼承主機憑證。

## 每家廠商的每月預算

管理員可以替每家廠商設定每月總預算，合併計算該廠商所有按量帳號與環境變數 API 金鑰的花費。例如 `[vendor_budgets.openai] monthly_cents = 20000` 表示 OpenAI 每月最多花費 200 美元。月份沿用 `[account_budget] timezone`，未設定時使用主機時區。廠商或個別 API 金鑰帳號未設預算時都不限花費；明確設為零會停用按量請求。

管理員透過 `accounts.vendor_budget.set` 傳入 `{ "vendor": "openai", "monthly_cents": 20000 }`，將金額改為 `null` 可移除上限。儲存設定時會在檔案鎖內再次確認管理員身分。`accounts.budget_summary` 的 `vendors` 列出廠商、本月花費（`spent_cents`）、已設定的上限（`budget_cents`）、按量帳號數（`metered_accounts`）與訂閱 token 用量（`subscription_tokens`）。

廠商預算只計算帳本中 `billing = "metered"` 的花費。訂閱用量另外顯示，不扣金額預算。達到上限後，該廠商的按量帳號暫停使用，備援鏈繼續嘗試下一段；員工整體預算用完時仍會停止整條鏈。尚無帳本代表花費為零；既有帳本無法讀取時，設有上限的按量請求暫停。廠商預算設定無法讀取時，所有按量帳號暫停，訂閱帳號照常使用。
