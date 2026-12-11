# 本人的通訊軟體對話

對話紀錄 RPC 在 Filtered 模式提供直接綁定員工的 Viewer、Operator 本人已驗證的通訊軟體歷史，並在 Full 模式提供 Admin 與直接綁定 Owner 的通道欄位。本頁也涵蓋儀表板來源標示、接續按鈕、對話來源記憶，以及成員頁綁定告知。管理員可在「設定 → 一般設定」關閉本人通道對話；預設開啟。

## Full 模式權限與欄位

Admin 與直接綁定 Owner 的對話清單、全文讀取範圍維持原樣。儲存來源為通訊軟體的對話會標為唯讀，包含他人私訊與群組。Full 讀取仍包含綁定之前的訊息，也保留原始標題。網頁對話清單列的回應格式維持原樣；接續對話的歷史會新增下述來源連結。

## 讀取介面上的保管庫代碼

對話搜尋比對的是顯示文字：保管庫代碼會先換成類別標籤（例如 `〔已遮蔽·EMAIL〕`）再比對，所以無法拿代碼雜湊找到某段對話。執行預覽、對話標題、隱藏訊息搜尋、各種隱私模式下的對話匯出，以及從對話衍生的記憶／wiki 預覽，都用同一個不還原原值的顯示遮罩。微調用的對話匯出也會遮罩代碼。儲存的對話原文與模型接續對話用的上下文維持原樣。只有經本人授權的 `chat.sessions.history` 路徑可以還原原值。去識別化稽核紀錄只保存代碼的 SHA-256 摘要、類別與次數，不保存可重放的代碼；讀取近期稽核時，舊紀錄裡的代碼也會遮罩。

## Full 模式 API 欄位

`chat.sessions.list` 在一般與已收起清單中，為儲存來源為 `channel` 的列加入以下欄位：

| 欄位 | 意義 |
|---|---|
| `channel` | 平台名稱，例如 `telegram`；通道列的識別碼不一致時為 `null`。不新增私訊對象的識別碼。 |
| `read_only` | 通道對話一律為 `true`。 |
| `own_channel` | 依目前帳號資料與設定，能否證明這是有效檢視者已驗證綁定的本人私訊。 |
| `continue_available` | 與 `own_channel` 相同，供接續流程使用，不授予寫入原通道對話的權限。 |

`chat.sessions.history` 回傳相同欄位，並加上 `privacy_mode: "full_channel"`。既有的 Full 全文與附件授權仍適用，收起對話的還原權限也不因這些欄位改變。來源不明、內部、未蓋來源章與網頁對話，不會只憑識別碼外觀被歸為本人通道。

`[people] own_channel_history` 預設開啟。管理員可在「設定 → 一般設定」透過有稽核的設定提交路徑切換。關閉、設定格式錯誤、讀不到綁定資料或無法證明綁定時，本人與接續旗標都為 `false`，不會移除 Full 檢視者原有的全文權限。讀不到儲存的對話來源時，請求會被拒絕。成員自助連結預設關閉，屬於另一項設定。

## Filtered 模式：身分與可見期間

讀者必須是啟用中的帳號、沒有待修改密碼，且目前仍有該 AI 員工的存取權。管理員代填或本人連結的已驗證聊天帳號都適用；對話的儲存來源必須為 `channel`。群組與 Discord 私訊不歸屬個人，不能只憑對話識別碼的外觀取得權限。

只回傳驗證時間起的訊息。舊綁定沒有驗證時間時採建立時間；Google Chat 採帳號綁定與已驗證私訊空間兩者較晚的時間，包含有效的討論串變體。SQL 先依時間篩選，再套用訊息筆數限制。Filtered 清單一律不回傳儲存的通道標題，改用通用的通道對話標題；訊息筆數也只計算可見期間。

每次請求重新載入綁定，回傳前再確認。讀取途中解除、移轉綁定或改變截止時間，會回傳 `history authority changed; refresh`。後續讀取依當下分類處理；原本的本人對話仍可能透過既有的外部對話遮蔽模式開啟。無法讀取綁定資料時，不會因此開放全文。

## Filtered 模式 RPC 契約

本人通道清單一律使用通道通用標題，即使所有訊息都在綁定之後也一樣。清單保留輪數與時間，不回傳取材自訊息內容的標題。

- `chat.sessions.list`：本人通道列採不透明的 `session_id`，包含 `channel`、`own_channel: true`、`read_only: true`、`continue_available: true`、`history_from`（RFC 3339）。其他受限清單列的 `own_channel` 與 `continue_available` 為 `false`。
- `chat.sessions.history`：回傳 `privacy_mode: "own_channel"`、`read_only: true`、`channel`、`history_from`、`continue_available: true`，以及可見期間內、不經外部對話遮蔽的訊息。通知保留 `notice_kind` 與顯示文字。接續旗標表示資格；接續 RPC 見下節，可在儀表板按「在網頁接著聊」。
- 每次成功讀取全文，都必須先寫入 `own_channel_history_viewed` 稽核，記錄讀者、員工、通道與對話摘要識別碼，不含本文；寫入失敗就拒絕回傳，重複讀取也不省略稽核。
- `chat.sessions.restore` 對本人通道回傳 `session not found`。這次變更不授予附件下載權限。

## Filtered 模式設定與原有權限

`[people] own_channel_history` 只有在一般設定檔可讀、解析成功且未指定此鍵時，才預設為 `true`；檔案不存在、無法讀取、不是一般檔案、TOML 格式錯誤或值不是布林值時，停用本人通道升級。設為 `false` 會沿用外部對話的遮蔽檢視，不修改已儲存的訊息。

成員 API 金鑰不能列出或讀取本人通道。主管團隊檢視維持既有的遮蔽與時間範圍。這次後端變更不改 Full 模式、搜尋、執行紀錄或匯出的權限。另見[直接綁定的歷史隱私](68-manager-team-history.md)與[身分解析](25-identity-resolution.md)。

## 成員對話串（v1.88）

在對話紀錄開啟本人已驗證的 Telegram、LINE、Slack 或 Google Chat 一對一對話，點「在工作台接著聊」。每位同仁與每位 AI 員工共用一個對話串，畫面會合併這個串的工作台訊息與符合條件的通道私訊，並標示每則訊息的來源。其他網頁對話仍各自獨立。

在工作台發問，回覆就留在工作台；回通訊軟體發問，回覆就留在該通訊軟體。兩邊都能帶入串內可用的前文，工作台訊息不會代發到通訊軟體。通道訊息在串內只能閱讀，既有的編輯與隱藏操作只適用於工作台訊息。連線中有新內容會更新畫面；離線期間的內容，下次開啟時再載入。

只有本人目前已驗證綁定的私訊能加入。驗證前、已隱藏或撤回的訊息、群組對話與背景任務都不包含在內；Discord 與 WhatsApp 私訊也不支援。每次讀取與合併前文都會重查綁定與生效時間，移除或改綁後原連結立即失效。管理員與主管也不能藉此讀取他人的對話串。成員 API 金鑰不能列出、開啟、讀取或接收串的即時更新；開啟時還須具備與該 AI 員工聊天的權限。無法確認身分、擁有權、設定或必要稽核時，會拒絕存取。

`[people] member_threads` 為布林值，有效且可讀的設定檔中預設為 `true`。管理員可透過有稽核的設定更新或進階設定編輯器修改。設為 `false`、設定檔遺失／無法讀取／不是一般檔案、TOML 格式錯誤、值型別錯誤，或 `own_channel_history=false`，都會停用對話串與即時更新。有效設定未填此鍵則採預設值。修改後下次操作即生效，不必重啟。只關閉對話串時，只要本人通道歷史仍開啟，仍可另開新對話、一次帶入前情。詳見[設定說明](../../guides/dashboard-settings.md#member-threads-v188)。

API 用法：

| 方法 | 請求 | 回應 |
|---|---|---|
| `chat.threads.list` | `{}` | 本人的串：`thread_id`、`agent_id`、`surfaces: [{channel, history_from}]`、`last_active` |
| `chat.threads.open` | `{agent_id}` | 本人的串 ID、工作台 `session_id` 與來源清單 |
| `chat.threads.history` | `{thread_id, before?, limit?}` | 合併後的 `messages`、來源清單與 `next_before`；筆數預設／上限皆為 50 |

每則訊息含 `surface`、`read_only`、`notice_kind`。將 `next_before` 當成 `before` 可讀取更早的訊息。本人 socket 收到 `thread.updated {thread_id}` 後重新讀取歷史，送出更新前會重查擁有權。開啟與歷史讀取成功前，必須寫入 `member_thread_opened`／`member_thread_viewed` 稽核。模型前文沿用 48 KiB 上限，從最近內容保留完整輪次，因此不保證包含畫面上全部歷史。

## 在新的網頁對話接著聊

在儀表板另開新對話接續時，可選「重點摘要」（預設）或「逐則帶入」。API 可傳 `carry: "summary"` 或 `carry: "transcript"`，也接受 `"verbatim"`；省略 `carry` 時，處理器會逐則帶入；要摘要的 API 呼叫請明確傳 `carry: "summary"`。來源先去識別化，再交由該員工的工具類模型摘要，等待上限 30 秒、輸出上限 4,000 字；結果再次遮蔽後，以 `<continued_context ... kind="summary">` 保存。空白結果、逾時或失敗會回 `summary unavailable; retry with carry=verbatim`，對話框可明確改選逐則帶入，不會自動換成全文。未知的 `carry` 值會拒絕。此方式會複製前情、另開獨立對話；需要持續共用前文時，請使用成員對話串。



`chat.sessions.continue` 接受 `{session_id}`，可使用來源 handle 或原始識別碼。只有啟用中、已驗證綁定該私訊的本人可以接續，Admin 與 Owner 也相同；還須通過該員工的 WebChat resume 權限與個人員工擁有者檢查。群組、他人對話、成員 API 金鑰、設定關閉或無法確認權限，一律回 `session not found`。請求期間綁定變更則回 `history authority changed; refresh`。

回應為 `{session_id, agent_id, continued_from: {session_id, channel}}`。外層是可由 socket resume 的新網頁對話，內層是來源的不透明 handle，不回傳來源通道的原始識別碼。每次呼叫各開一段新對話，與本人歷史讀取共用每分鐘 20 次、每小時 120 次的額度；超過時回 `history rate limited`。

新對話歸呼叫者所有，第一則是可見的 `continued_from` 前情通知。選擇逐則帶入時，取綁定截止後最後 20 則可見使用者／AI 訊息，Full 讀者也套用截止。每則先以新對話為範圍套用通知重新遮蔽政策，再由共用編碼器截短、跳脫並包成 `<continued_context>` 資料區塊。遮蔽失敗只保存固定的內容未載入提示。隱藏、撤回、工具訊息與截止前內容不帶入；歷史畫面可見的失敗通知仍視為資料。原通道對話完全不寫入，Telegram 等通訊軟體看不到後續網頁內容。

新 session、僅供伺服器使用的 `continued_from` 原始來源欄位與首則通知同交易寫入；來源變動、授權撤回或必要的 `own_channel_continued` 稽核失敗都不提交。稽核只含呼叫者、員工及來源／新對話 digest，不含本文。讀取新對話歷史時，仍有來源本人綁定才重新簽發來源 handle；失去綁定不會因此取得來源權限。儀表板提供「在網頁接著聊」，新對話可查看接續前情與原對話連結。

<a id="memory-from-personal-messaging-conversations"></a>
## 來自本人通訊軟體對話的記憶

`me.memory.from_conversations` 接受 `{cursor?, limit?}`（預設 20 筆、上限 50），回傳 `{facts: [{id, content, agent_id, channel, observed_at}], next_cursor}`。最低角色與 `me.memory.list` 相同，只供已登入的個人 Dashboard 帳號使用。這是唯讀清單，沒有對應的 forget 方法；既有依主詞列出與刪除本人記憶的 API 不變，可在「我的記憶」查看來自對話的記憶。

伺服器只採用可證明本人綁定的通道私訊，並要求目前仍有員工 Viewer 以上權限、通過個人員工擁有權檢查。本人或他人的 WebChat、他人私訊、群組、Discord 私訊、未知來源與使用者已清除的對話都排除，Admin／Owner 也不例外。掃描通道 session 超過 10,000 列就回錯誤，不回傳部分授權結果；因保存期限封存的對話仍可在本人綁定有效時列入。

唯讀 SQL 使用既有 `memory_origins` 索引，以員工與 session 共同篩選 `memories`／`key_facts`。每個已記錄來源都必須屬於本人授權清單，且 `source_observed_at` 不早於該綁定截止；混有他人、未知或截止前來源的記憶不回傳。隔離、已替代、過期與未生效的記憶版本也不回傳。讀取不執行 migration、不修改 schema 或存取次數；沒有 memory.db 時回空頁，讀取或 schema 錯誤則拒絕。

記憶 ID 與游標皆不透明且綁定呼叫者；游標隨歷史 handle 快取到期，偽造、過期、跨人或其他 RPC 的游標都會被拒絕。每頁重新計算來源並共用本人歷史讀取額度，在必要的 `own_channel_memory_listed` 稽核前後重查帳號、綁定、員工權限及 session 來源。每次成功讀取（含空頁）都記錄讀者與筆數，不含本文；稽核失敗或授權變動就不回傳內容。`own_channel_history` 關閉或不可讀時拒絕此 RPC。成員 API 金鑰即使開啟對話內容也不能呼叫，主管團隊檢視不變。
## LINE 與 WhatsApp 引用訊息

| 通道 | 可帶入的引用原文 | 找不到時 |
|---|---|---|
| LINE | 本機有收據的 bot 回覆、排程通知與使用者先前訊息 | 顯示「使用者引用了一則較早的訊息，內容無法取得」。引用審批卡並回覆「同意／拒絕」仍走既有審批流程。 |
| WhatsApp | 本機有收據的 bot 回覆、排程通知與使用者先前訊息；平台只提供訊息 ID，不提供引用原文 | 保留「WhatsApp 未附引用原文，請從近期對話推斷所指內容」提示。轉發標註與聊天指令維持原有行為。 |

引用只查同通道帳號、同一基底對話的精確訊息對照。隱藏、撤回、尚未交付、已清除或缺少對照的訊息不帶入；未叫 bot 的群組訊息不會因此新增紀錄。引用原文剝除通知封套、隱藏連結代碼與驗證碼後，由共用編碼器以一次跳脫的資料區塊帶入，上限 2000 位元組，不取得可信通知身分。

舊版未綁帳號的收據不回填。LINE 使用通道 token 的不可逆摘要區分帳號，換 token 後舊收據無法解析；WhatsApp 依接收電話號碼 ID 區分帳號。此項實作的目標測試與真實平台驗收仍待執行。
## Google Chat 引用訊息

| 來源 | 解析與限制 |
|---|---|
| `message.quotedMessageMetadata.name` | 經驗證的快照 → 本機收據 → 以接收事件的 Chat app 憑證呼叫一次 `spaces.messages.get`。完整 `spaces/<id>/messages/<id>`、space、thread 與實際路由的 session 必須相符。 |

本機收據以完整服務帳號 email 與訊息 resource name 綁定可見且已交付的 session 列。已隱藏、撤回、等待交付、清除及舊版未綁 app 的收據不會透過 API 回退取回原文。沒有本機收據的快照或 API 回應，必須包含相符的訊息名稱、thread、標準 HUMAN 發送者及不早於本次 session 建立時間的 `createTime`。bot 訊息須有本機收據證明發送 app；其他 app 的 bot 訊息無法取得。設定讀不到或服務帳號身分已變更時，不查遠端。

引用只在組合本輪 prompt 時帶入，經共享的不可信引用編碼器跳脫一次，本文上限 2000 位元組；剝除通知封套、隱藏連結代碼與驗證碼，不提升為可信通知，也不額外存成使用者訊息。取不到時顯示「〔使用者引用了一則較早的訊息，內容無法取得〕」。遠端查詢總逾時 5 秒、回應上限 256 KiB、不跟隨重新導向。平台是否提供原文快照及真實 Google Chat 引用尚未驗證。
## Feishu 與 Slack 討論串引用

| 通道 | 帶入的內容 | 無法取得時 |
|---|---|---|
| Feishu | 以租戶 token 查詢精確的 `parent_id`，核對租戶、聊天、根訊息與討論串。文字訊息帶入原文，其他型別使用非文字占位。 | 固定提示較早的引用內容無法取得。 |
| Slack | `thread_ts` 不等於 `ts` 時，以目前 bot token 與已驗證的 workspace 呼叫 `conversations.replies`，只取一則父訊息。bot 自己的父訊息標示為「你（bot）先前發送的訊息」。 | 不加引用區塊，沿用 session 歷史。 |

引用經共用編碼器跳脫一次，作為不可信資料放入 prompt，不寫進本輪使用者訊息，也不會成為可信通知。ledger 收據包含租戶／workspace、聊天／頻道、根訊息／討論串與訊息 id，查詢另要求目前員工 session 精確相符；不使用缺少範圍資訊的舊收據。ledger 讀取失敗或目前 session 不可用時不帶入原文；已知收據若屬於其他員工 session，或原列已隱藏／撤回，不以 API 原文繞過。只有實際進入回覆流程的入站訊息會記收據，未叫 bot 的群組訊息不因此留存。API 取得的文字只供本輪使用，不快取到 ledger。真實 Feishu 與 Slack 帳號的討論串引用尚未完成端到端驗證。

平台 id 嚴格驗證。每次請求逾時五秒、回應上限 256 KiB、不跟隨重新導向；每輪最多查詢一則父訊息（Feishu 必要時先更新租戶 token）。外部範圍、權限不足與錯誤回應不會帶出其他對話。
