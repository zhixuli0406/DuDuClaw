# 本人的通訊軟體對話

對話紀錄 RPC 在 Filtered 模式提供直接綁定員工的 Viewer、Operator 本人已驗證的通訊軟體歷史，並在 Full 模式提供 Admin 與直接綁定 Owner 的通道欄位。本頁整合兩者的後端讀取契約；儀表板來源標示、接續按鈕及對話來源記憶介面另行交付。

## Full 模式權限與欄位

Admin 與直接綁定 Owner 的對話清單、全文讀取範圍維持原樣。儲存來源為通訊軟體的對話會標為唯讀，包含他人私訊與群組。Full 讀取仍包含綁定之前的訊息，也保留原始標題。網頁對話列的回應格式維持原樣。

## Full 模式 API 欄位

`chat.sessions.list` 在一般與已收起清單中，為儲存來源為 `channel` 的列加入以下欄位：

| 欄位 | 意義 |
|---|---|
| `channel` | 平台名稱，例如 `telegram`；通道列的識別碼不一致時為 `null`。不新增私訊對象的識別碼。 |
| `read_only` | 通道對話一律為 `true`。 |
| `own_channel` | 依目前帳號資料與設定，能否證明這是有效檢視者已驗證綁定的本人私訊。 |
| `continue_available` | 與 `own_channel` 相同，供另外實作的接續流程使用，不授予寫入原通道對話的權限。 |

`chat.sessions.history` 回傳相同欄位，並加上 `privacy_mode: "full_channel"`。既有的 Full 全文與附件授權仍適用，收起對話的還原權限也不因這些欄位改變。來源不明、內部、未蓋來源章與網頁對話，不會只憑識別碼外觀被歸為本人通道。

`[people] own_channel_history` 預設開啟。關閉、設定格式錯誤、讀不到綁定資料或無法證明綁定時，本人與接續旗標都為 `false`，不會移除 Full 檢視者原有的全文權限。讀不到儲存的對話來源時，請求會被拒絕。成員自助連結預設關閉，屬於另一項設定；這次後端變更沒有開啟自助連結，也尚未加入規劃中的管理員儀表板開關。

## Filtered 模式：身分與可見期間

讀者必須是啟用中的帳號、沒有待修改密碼，且目前仍有該 AI 員工的存取權。管理員代填或本人連結的已驗證聊天帳號都適用；對話的儲存來源必須為 `channel`。群組與 Discord 私訊不歸屬個人，不能只憑對話識別碼的外觀取得權限。

只回傳驗證時間起的訊息。舊綁定沒有驗證時間時採建立時間；Google Chat 採帳號綁定與已驗證私訊空間兩者較晚的時間，包含有效的討論串變體。SQL 先依時間篩選，再套用訊息筆數限制。只要對話有任何綁定前的訊息，就不讀取儲存的標題，清單改用通用的通道對話標題；訊息筆數也只計算可見期間。

每次請求重新載入綁定，回傳前再確認。讀取途中解除、移轉綁定或改變截止時間，會回傳 `history authority changed; refresh`。後續讀取依當下分類處理；原本的本人對話仍可能透過既有的外部對話遮蔽模式開啟。無法讀取綁定資料時，不會因此開放全文。

## Filtered 模式 RPC 契約

- `chat.sessions.list`：本人通道列採不透明的 `session_id`，包含 `channel`、`own_channel: true`、`read_only: true`、`continue_available: true`、`history_from`（RFC 3339）。其他受限清單列的 `own_channel` 與 `continue_available` 為 `false`。
- `chat.sessions.history`：回傳 `privacy_mode: "own_channel"`、`read_only: true`、`channel`、`history_from`、`continue_available: true`，以及可見期間內、不經外部對話遮蔽的訊息。通知保留 `notice_kind` 與顯示文字。接續旗標表示資格；接續 RPC 與儀表板按鈕另行交付。
- 每次成功讀取全文，都必須先寫入 `own_channel_history_viewed` 稽核，記錄讀者、員工、通道與對話摘要識別碼，不含本文；寫入失敗就拒絕回傳，重複讀取也不省略稽核。
- `chat.sessions.restore` 對本人通道回傳 `session not found`。這次變更不授予附件下載權限。

## Filtered 模式設定與原有權限

`[people] own_channel_history` 在檔案或鍵不存在時預設為 `true`；檔案無法讀取、TOML 格式錯誤或值不是布林值時，停用本人通道升級。設為 `false` 會沿用外部對話的遮蔽檢視，不修改已儲存的訊息。

成員 API 金鑰不能列出或讀取本人通道。主管團隊檢視維持既有的遮蔽與時間範圍。這次後端變更不改 Full 模式、搜尋、執行紀錄或匯出的權限。另見[直接綁定的歷史隱私](68-manager-team-history.md)與[身分解析](25-identity-resolution.md)。
