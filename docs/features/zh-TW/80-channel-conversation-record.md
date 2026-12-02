# 本人的通訊軟體對話

對話紀錄 RPC 在 Filtered 模式提供直接綁定員工的 Viewer、Operator 本人已驗證的通訊軟體歷史，並在 Full 模式提供 Admin 與直接綁定 Owner 的通道欄位。本頁整合後端讀取與接續契約；儀表板來源標示、接續按鈕及對話來源記憶介面另行交付。

## Full 模式權限與欄位

Admin 與直接綁定 Owner 的對話清單、全文讀取範圍維持原樣。儲存來源為通訊軟體的對話會標為唯讀，包含他人私訊與群組。Full 讀取仍包含綁定之前的訊息，也保留原始標題。網頁對話清單列的回應格式維持原樣；接續對話的歷史會新增下述來源連結。

## Full 模式 API 欄位

`chat.sessions.list` 在一般與已收起清單中，為儲存來源為 `channel` 的列加入以下欄位：

| 欄位 | 意義 |
|---|---|
| `channel` | 平台名稱，例如 `telegram`；通道列的識別碼不一致時為 `null`。不新增私訊對象的識別碼。 |
| `read_only` | 通道對話一律為 `true`。 |
| `own_channel` | 依目前帳號資料與設定，能否證明這是有效檢視者已驗證綁定的本人私訊。 |
| `continue_available` | 與 `own_channel` 相同，供接續流程使用，不授予寫入原通道對話的權限。 |

`chat.sessions.history` 回傳相同欄位，並加上 `privacy_mode: "full_channel"`。既有的 Full 全文與附件授權仍適用，收起對話的還原權限也不因這些欄位改變。來源不明、內部、未蓋來源章與網頁對話，不會只憑識別碼外觀被歸為本人通道。

`[people] own_channel_history` 預設開啟。關閉、設定格式錯誤、讀不到綁定資料或無法證明綁定時，本人與接續旗標都為 `false`，不會移除 Full 檢視者原有的全文權限。讀不到儲存的對話來源時，請求會被拒絕。成員自助連結預設關閉，屬於另一項設定；這次後端變更沒有開啟自助連結，也尚未加入規劃中的管理員儀表板開關。

## Filtered 模式：身分與可見期間

讀者必須是啟用中的帳號、沒有待修改密碼，且目前仍有該 AI 員工的存取權。管理員代填或本人連結的已驗證聊天帳號都適用；對話的儲存來源必須為 `channel`。群組與 Discord 私訊不歸屬個人，不能只憑對話識別碼的外觀取得權限。

只回傳驗證時間起的訊息。舊綁定沒有驗證時間時採建立時間；Google Chat 採帳號綁定與已驗證私訊空間兩者較晚的時間，包含有效的討論串變體。SQL 先依時間篩選，再套用訊息筆數限制。Filtered 清單一律不回傳儲存的通道標題，改用通用的通道對話標題；訊息筆數也只計算可見期間。

每次請求重新載入綁定，回傳前再確認。讀取途中解除、移轉綁定或改變截止時間，會回傳 `history authority changed; refresh`。後續讀取依當下分類處理；原本的本人對話仍可能透過既有的外部對話遮蔽模式開啟。無法讀取綁定資料時，不會因此開放全文。

## Filtered 模式 RPC 契約

本人通道清單一律使用通道通用標題，即使所有訊息都在綁定之後也一樣。清單保留輪數與時間，不回傳取材自訊息內容的標題。

- `chat.sessions.list`：本人通道列採不透明的 `session_id`，包含 `channel`、`own_channel: true`、`read_only: true`、`continue_available: true`、`history_from`（RFC 3339）。其他受限清單列的 `own_channel` 與 `continue_available` 為 `false`。
- `chat.sessions.history`：回傳 `privacy_mode: "own_channel"`、`read_only: true`、`channel`、`history_from`、`continue_available: true`，以及可見期間內、不經外部對話遮蔽的訊息。通知保留 `notice_kind` 與顯示文字。接續旗標表示資格；接續 RPC 見下節，儀表板按鈕另行交付。
- 每次成功讀取全文，都必須先寫入 `own_channel_history_viewed` 稽核，記錄讀者、員工、通道與對話摘要識別碼，不含本文；寫入失敗就拒絕回傳，重複讀取也不省略稽核。
- `chat.sessions.restore` 對本人通道回傳 `session not found`。這次變更不授予附件下載權限。

## Filtered 模式設定與原有權限

`[people] own_channel_history` 只有在一般設定檔可讀、解析成功且未指定此鍵時，才預設為 `true`；檔案不存在、無法讀取、不是一般檔案、TOML 格式錯誤或值不是布林值時，停用本人通道升級。設為 `false` 會沿用外部對話的遮蔽檢視，不修改已儲存的訊息。

成員 API 金鑰不能列出或讀取本人通道。主管團隊檢視維持既有的遮蔽與時間範圍。這次後端變更不改 Full 模式、搜尋、執行紀錄或匯出的權限。另見[直接綁定的歷史隱私](68-manager-team-history.md)與[身分解析](25-identity-resolution.md)。

## 在新的網頁對話接著聊

`chat.sessions.continue` 接受 `{session_id}`，可使用來源 handle 或原始識別碼。只有啟用中、已驗證綁定該私訊的本人可以接續，Admin 與 Owner 也相同；還須通過該員工的 WebChat resume 權限與個人員工擁有者檢查。群組、他人對話、成員 API 金鑰、設定關閉或無法確認權限，一律回 `session not found`。請求期間綁定變更則回 `history authority changed; refresh`。

回應為 `{session_id, agent_id, continued_from: {session_id, channel}}`。外層是可由 socket resume 的新網頁對話，內層是來源的不透明 handle，不回傳來源通道的原始識別碼。每次呼叫各開一段新對話，與本人歷史讀取共用每分鐘 20 次、每小時 120 次的額度；超過時回 `history rate limited`。

新對話歸呼叫者所有，第一則是可見的 `continued_from` 前情通知，取綁定截止後最後 20 則可見使用者／AI 訊息，Full 讀者也套用截止。每則先以新對話為範圍套用通知重新遮蔽政策，再由共用編碼器截短、跳脫並包成 `<continued_context>` 資料區塊。遮蔽失敗只保存固定的內容未載入提示。隱藏、撤回、工具訊息與截止前內容不帶入；歷史畫面可見的失敗通知仍視為資料。原通道對話完全不寫入，Telegram 等通訊軟體看不到後續網頁內容。

新 session、僅供伺服器使用的 `continued_from` 原始來源欄位與首則通知同交易寫入；來源變動、授權撤回或必要的 `own_channel_continued` 稽核失敗都不提交。稽核只含呼叫者、員工及來源／新對話 digest，不含本文。讀取新對話歷史時，仍有來源本人綁定才重新簽發來源 handle；失去綁定不會因此取得來源權限。儀表板按鈕與連結顯示另行交付。

## Feishu 與 Slack 討論串引用（165-P11）

| 通道 | 帶入的內容 | 無法取得時 |
|---|---|---|
| Feishu | 以租戶 token 查詢精確的 `parent_id`，核對租戶、聊天、根訊息與討論串。文字訊息帶入原文，其他型別使用非文字占位。 | 固定提示較早的引用內容無法取得。 |
| Slack | `thread_ts` 不等於 `ts` 時，以目前 bot token 與已驗證的 workspace 呼叫 `conversations.replies`，只取一則父訊息。bot 自己的父訊息標示為「你（bot）先前發送的訊息」。 | 不加引用區塊，沿用 session 歷史。 |

引用經共用編碼器跳脫一次，作為不可信資料放入 prompt，不寫進本輪使用者訊息，也不會成為可信通知。ledger 收據包含租戶／workspace、聊天／頻道、根訊息／討論串與訊息 id，查詢另要求目前員工 session 精確相符；不使用缺少範圍資訊的舊收據。ledger 讀取失敗或目前 session 不可用時不帶入原文；已知收據若屬於其他員工 session，或原列已隱藏／撤回，不以 API 原文繞過。只有實際進入回覆流程的入站訊息會記收據，未叫 bot 的群組訊息不因此留存。API 取得的文字只供本輪使用，不快取到 ledger。

平台 id 嚴格驗證。每次請求逾時五秒、回應上限 256 KiB、不跟隨重新導向；每輪最多查詢一則父訊息（Feishu 必要時先更新租戶 token）。外部範圍、權限不足與錯誤回應不會帶出其他對話。本包 gateway 測試及真實 Feishu／Slack 驗收尚未執行。
