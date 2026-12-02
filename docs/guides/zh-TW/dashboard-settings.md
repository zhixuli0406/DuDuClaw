# 儀表板設定對照表（v1.86.0）

## 常設寄信授權設定（v1.87.0 RPC）

`approvals.standing_send.get` 回傳 `settings`、實際生效的 `enabled`、`readable`、`hash` 及風險說明。使用中的管理員登入儀表板後，可呼叫 `approvals.standing_send.set`，帶入 `expected_hash`、`enabled`、`max_daily_per_grant`、`max_grants_per_user`、`max_valid_days` 與 `acknowledge_risk`。儲存開啟的設定時必須帶 `acknowledge_risk: true`，由閘道記錄管理員 ID 與時間；設定雜湊已改變時拒絕覆寫。原始編輯器及 `system.update_config` 不能變更此區塊。

| `[approval.standing_send]` 鍵 | 預設 | 允許值 |
|---|---|---|
| `enabled` | `false` | 布林值，只能透過管理員專用 RPC 寫入 |
| `max_daily_per_grant` | `20` | 整數，1～200 |
| `max_grants_per_user` | `10` | 整數，1～50 |
| `max_valid_days` | `90` | 整數，1～365，也是授權預設有效天數 |
| `enabled_ack` | 無 | 閘道寫入 `{ by, at }`；確認風險的管理員須仍為使用中 |

設定缺少、格式錯誤或無法讀取時，不會開啟常設寄信。管理員可用 `approvals.standing_send.list` 查看全部授權，用 `approvals.standing_send.revoke { grant_id }` 撤銷單張，或 `{ all: true }` 撤銷全部有效或暫停的授權。本人使用 `me.standing_sends.list`、`revoke { grant_id }`、`reauthorize { grant_id }` 管理自己的授權。重新授權只把暫停授權標為等待新樣張，狀態仍為暫停；必須再由本人確認新的排程樣張才可寄信。設定、建立、撤銷及重新授權都保留變更前後的稽核資料。以上操作只接受瀏覽器 JWT session，本人 API 金鑰、外部／內部 MCP 金鑰與共用管理 token 均不能使用。管理介面另包交付。

每日日期使用 `[general].company_timezone`；未設定時用 UTC，無效時退回逐封確認。傳送限制見[安全防護說明](../../features/zh-TW/05-security-defense.md)。

## 成員自建 AI 設定（企業版，v1.87.0 基礎）

此包提供管理員設定與公司範本開放 RPC。成員建立流程及 Dashboard 操作介面由後續套件提供，單獨開啟設定尚不會提供成員建立入口。

| `[member_self_create]` 設定 | 預設 | 用途 |
|---|---|---|
| `enabled` | `false` | 成員自建 AI 的總開關，預設關閉。 |
| `per_member_limit` | `1` | 每位成員可保有的自建 AI 員工數，範圍 1～20。 |
| `hourly_create_limit` | `3` | 每位成員每小時的建立嘗試次數，範圍 1～20。 |
| `account_pool` | `[]` | 優先使用的已設定公司帳號 ID；空陣列表示全公司帳號池。這是優先順序，不是隔離邊界；池內沒有可用帳號時，可能改用其他公司帳號。 |

先以 `templates.self_create.get` 讀取設定，再呼叫 `templates.self_create.set_settings`，將回傳的 `hash` 帶入 `expected_hash`。開啟總開關、調高任一上限或擴大帳號池，都必須閱讀風險說明並傳送 `acknowledge_risk:true`；關閉或縮小範圍不必確認。每次成功變更都記錄 `member_self_create_settings_changed`，放寬時另記確認者與時間。設定讀不到或格式無效時，功能關閉。原始設定編輯器、`system.update_config` 與通用設定寫入均拒絕新增、修改或刪除此區段，請使用專用 RPC。

開放公司範本前，先呼叫 `templates.self_create.preview` 查看拒絕原因、強制關閉能力及保留權限。`templates.self_create.open` 必須帶入 `company:<key>` ID、已檢視的 revision、明確的 `kept_permissions` 與 `acknowledge_risk:true`；開放稽核包含 `forced_off` 與確認的管理員。範本修改後，舊開放紀錄失效，須重新檢視並開放新版本。`templates.self_create.close` 可關閉開放紀錄，不必確認風險。這五個 RPC 限目前仍有效的企業版管理員使用，不接受本人 API 金鑰。

## 部門與主要 AI 員工權限設定（企業版，v1.86.0）

| 位置 | 操作與目前狀態 |
|---|---|
| 成員（`/manage/users`）→ 主管列 → 部門管理授權 | 可選排程、自動化規則、技能、用量、對外傳送審核五組權限。新增須確認；撤銷不會停止既有排程。 |
| 主要 AI 員工編輯頁 → 可使用的人 | 管理員維護預設為空的對話與一般工作開放名單。只在受保護模式且員工工作已隔離執行時生效；其他情況下這些入口只限管理員。原生 Linux 員工隔離目前客戶主機還無法啟用，所以這一版的名單可以先設定，但不會生效。 |
| 自動化（`/routines`） | 有排程授權的主管可依部門管理符合條件的例行工作、提醒與排程交辦，只可建立純提示例行工作。「部門自動化規則」只提供任務建立、任務更新、任務狀態改變三種觸發。成員可看唯讀的「作用在我的 AI 員工上的規則」。排程可顯示「建立者已無權限」。 需要管理員同步組織資料的員工會計入提醒。 |
| 技能 | 有授權的主管可啟用、停用、移除、還原技能，並替員工「提出安裝申請」。安裝仍須管理員核准。 |
| 預算／帳務 → 部門用量 | 有授權的主管可選擇部門與七天、三十天或九十天，查看逐員工用量、合計與近期紀錄。這項授權不能修改預算。 |

新增或擴大授權、將成員加入主要 AI 員工名單前，都須閱讀風險說明並勾選「我了解」。變更有稽核紀錄。部門授權只適用於儀表板登入，本人 API 金鑰與聊天軟體不適用；對方不再是使用中的主管時自動撤銷。主要 AI 員工名單會提醒，被加入的人可能問到包含管理員對話的記憶；本人 API 金鑰一律不能使用主要 AI 員工。替主要 AI 員工排程、建立員工與修改員工設定仍只限管理員。

完整權限、規則執行限制、撤銷與既有工作的處理方式，請見[部門主管](../../features/zh-TW/79-department-managers.md)。全公司分析與帳務彙總仍對所有主管可見。

`agents.main_access.get {}`／`agents.main_access.set {user_ids, expected_hash, acknowledged?}` 的 `users[]` 每筆增加 `granted_by_name` 與 `granted_at`，可顯示授權人與時間；查不到姓名時為 `null`。

Get 與成功的 set 回應另有頂層字串 `hash`。Set 必填 `expected_hash`，值須沿用管理員載入設定頁時 get 回傳的 `hash`。它是 `users.db` 內 `main_agent_users` 原始資料列的 SHA-256 小寫十六進位摘要：依 `user_id` 排序，以精簡 JSON 編碼 `[user_id, granted_by, granted_at]` 元組陣列。名單與摘要在同一讀取快照取得，比對與替換則在同一個 IMMEDIATE 寫入交易完成。缺漏、非字串或過期摘要都拒絕儲存，不變更名單；衝突後請重新載入並確認內容。

```javascript
const snapshot = await rpc('agents.main_access.get', {});
await rpc('agents.main_access.set', {
  user_ids: selectedUserIds, acknowledged: true, expected_hash: snapshot.hash,
});
```

有自動化權限的部門主管可用 `autopilot.template_fields {trigger_event}`，僅接受 `task_created`、`task_updated`、`task_status_changed`，不能帶 `sequence`；`autopilot.runs.list {rule_id, limit?}` 只能查看已授權自動化部門的規則。`autopilot.template_fields` 回傳 `{fields:[...]}`；`autopilot.runs.list` 回傳 `{runs:[...]}`，`limit` 預設 20，接受 1～100。`autopilot.runs.cancel` 仍限管理員。管理員或該部門有權限的主管可用 `autopilot.notify_destinations {owner_department}`，回傳 `{destinations:[{channel, chat_id, kind, agent_id, label}]}`。`kind` 為 `self` 或 `agent`，`agent_id` 可為 `null`；清單只包含呼叫者建立部門規則時可以通知的對象，畫面請顯示 `label`。`autopilot.list` 與 `autopilot.affecting_me` 的規則增加 `creator_access_lost`，值為 `true`、`false` 或無法判定時的 `null`，只供顯示，不代表授權結果。

## v1.86.0 畫面位置

| 位置 | 設定與確認方式 |
|---|---|
| 設定 → 進階設定 → 委派權限 | 角色例外首次勾選須確認風險；單向配對分別說明兩個方向。 |
| 設定 → 進階設定 → 委派權限 → 管理員 AI（底部卡片） | 啟用須勾選「我了解」，關閉立即生效。 |
| 收件匣 | 「管理員 AI 設定變更確認」倒數十分鐘，處理結果區分完成／部分完成／已作廢。已處理卡片在有資料時顯示「決定者」與決定時間。 |
| 安全設定 → 在聊天軟體核准 | Telegram 與 Google Chat；再次確認類別預設全勾選，取消須確認風險；卡片有效時間 1–720 小時。個人版只供檢視。 |
| 我的連線 → 聊天軟體連結 | 用一次性代碼完成本人連結。「撤銷本人證明」只清除本人證明。 |
| `/approvals/confirm` | 從聊天卡片開啟，需要時先登入；核准須密碼與驗證器代碼，拒絕不需密碼。 |
| 整合 → Google → 雲端硬碟寫入 | 四種動作、各動作的核准模式與資料夾清單。就緒檢查顯示委派權限範圍、個別員工測試與公司帳號同意。 |
| 整合 → Google → 公司 Google 帳號登入 | 網域、管理員核准或直接建立、每日上限、分身範本、核准時的 MFA 預先授權、重新導向 URI 與檢查清單。除了關閉，每次儲存都須密碼與代碼。 |
| 我的連線 | 「雲端硬碟寫入」連結與寫入確認卡；「Google 登入」輸入本人密碼後開啟或關閉；「Odoo」填本人登入名稱與金鑰，管理員開放前顯示「由管理員設定」。 |
| 日誌 → 歷史日誌 → 雲端硬碟寫入 | 快速篩選雲端硬碟寫入紀錄。 |
| 成員（`/manage/users`） | 「待開通」核准／拒絕 Google 申請。Google 登入／Odoo／AI 分身標章；多選「批次確認 Google 登入」；列選單「取消 Google 登入」「撤銷 Odoo 帳號」。聊天身分顯示「本人確認／管理員代填」。 |
| 登入頁／首頁／帳號頁 | 公司 Google 登入只在啟用且有公開網址時顯示。透過 Google 開通的成員在首頁「還差幾步」看到五個步驟，Odoo 連到「我的連線」。無密碼帳號在帳號頁變更兩步驟驗證前須重新驗證 Google。 |
| 組織異動 | 收件匣組織異動卡、組織圖確認與員工部門欄位顯示「影響範圍」。 |
| 設定 → 進階設定 → 自動化 | 在「設定 → 進階設定 → 自動化」設定最多五個步驟（委派、通知、執行技能、等待）、執行時段與技能參數；參數可用「插入事件欄位」，執行紀錄可逐步查看與取消。舊規則標示「升級前建立」。 |
| AI 團隊（`/experts`） | 「自家技能來源」新增須風險確認與密碼／代碼；移除可一併停用技能。「核准期限」1–30 天。 |
| 外部系統存取（`/me/external-access`） | 成員在「外部系統存取」（`/me/external-access`）建立金鑰時，勾選「包含我的對話內容」與外部工具權限，之後只能縮小範圍。管理員在同頁使用兩個總開關。 |
| 整合 → Odoo／員工編輯頁 → 整合 → Odoo | 「整合 → Odoo」提供升級通知、權限模式（引擎資料表或跟隨 Odoo 帳號，須確認風險）、「一律不允許」（預設分類顯示，移除須確認，五項固定拒絕仍保留）、「全公司帳號給哪些 AI」，以及預設關閉的「同仁本人 Odoo 帳號」與成員憑證清單。「員工編輯頁 → 整合 → Odoo」提供「權限收窄」、「使用當下請求者的 Odoo 帳號」，以及各資料表的「活動／內部備註／通知追蹤者／附件」，各項都須確認。 |


## 技能封存還原

技能不再因閒置而被標成過時或自動封存。`[skill_curator]` 設定仍可讀取，但所有值都無作用，每個程序會警告一次。Gateway 啟動時會將有紀錄的封存技能搬回原位並恢復使用，不覆蓋既有技能；衝突檔留在 `skills-archive`，由管理員處理。Linux 與 macOS 的兩種模式都透過目錄描述符還原全域與員工的平面技能，並拒絕符號連結路徑；其他平台保留封存檔，供管理員手動還原。


請用 `skill_list` 查看已載入技能。發生同名衝突時，先處理衝突再重試還原；還原成功前保留封存檔。下次 gateway 啟動時會重試有紀錄的封存技能。


## 自動化 → 執行、排程與檔案審查限制（v1.82.0）

三張卡片僅限管理員儲存，沿用有鎖定保護的設定寫入流程。儲存後從下一次執行、檢查或送審生效，不需重新啟動。

| 卡片／欄位 | `config.toml` 設定 | 預設值／範圍 |
|---|---|---|
| 單次執行／預設秒數 | `[runtime] default_timeout_secs` | 可留空；30 秒至 `max_timeout_secs`。留空會移除覆寫，所有執行環境都是 1800 秒（不超過最高上限）。v1.84.0 以前，Claude 以外的執行環境是 300 秒。 |
| 單次執行／最高秒數 | `[runtime] max_timeout_secs` | 3600；60～14400 秒。提高上限會讓長時間工作消耗更多額度。 |
| 單次執行／預設步數 | `[runtime] default_max_turns` | 50；1 至最高步數上限。步數增加可能消耗更多額度與時間。 |
| 單次執行／最高步數 | `[runtime] max_turns_limit` | 200；1～10000，僅管理員可變更。 |
| 排程交辦／每人啟用上限 | `[goal_defaults] assign_schedule_max_active` | 20；0～200。0 禁止新增與恢復排程。 |
| 排程交辦／最短間隔 | `[goal_defaults] assign_schedule_min_interval_minutes` | 60；非管理員為 60～10080 分鐘。管理員最短仍為 5 分鐘。 |
| 檔案審查／每日總上限 | `[agent_files] review_daily_limit` | 200；0～100000。 |
| 檔案審查／每人每日上限 | `[agent_files] review_daily_limit_per_user` | 40；0～100000。 |
| 檔案審查／每位員工每日上限 | `[agent_files] review_daily_limit_per_agent` | 60；0～100000。 |
| 檔案檢查／每人每分鐘上限 | `[agent_files] checks_per_minute` | 10；1～1000。 |
| 檔案審核／每人待審申請上限 | `[agent_files] max_pending_per_user` | 20；1～200。 |

員工既有的 `[runtime] timeout_secs` 現在也適用於 Claude，員工頁會顯示生效秒數與最高上限。超出最高上限的值會在儲存時拒絕，執行時則縮至上限。全域逾時設定無法驗證時，會記錄警告並恢復硬性預設（所有執行環境 1800 秒、最高 3600 秒），不會無限執行。有效的全域預設只取代未個別設定員工的執行環境預設；未設定時的預設值也受最高上限約束。任務本身與沙箱的限制仍可能提早結束執行；目標任務個別設定可從 30 秒至 `min(max_timeout_secs, 3600)`，最多一小時。

網頁對話依目標員工的生效時限（受全域上限約束）加上 30 秒交付緩衝等待。例行工作的常數與角色覆寫維持不變。審查額度用完仍至少警告（或阻擋），不會略過審查；沒有暫時放寬開關。未設定員工個別值時，非管理員負責人只能設定 300 秒以下，並須遵守更低的全域預設值或最高上限。

## 進階設定與公司資訊（v1.80.0）

兩個版本的管理員都可開啟「設定 → 進階設定」（`/app/system/settings/advanced`）。較少使用的設定集中在同一頁，分成下列四組。搜尋會依目前語言（繁體中文、英文、日文）即時篩選區塊名稱、說明與欄位文字；展開符合的區塊即可編輯，沿用原有儲存方式、重啟提示及 RPC 權限。「一般、帳號、語音、主動通知」保留在常用設定。非管理員看不到兩個新頁面的導覽，也無法直接開啟。

| 分組 | 設定與固定錨點 |
|---|---|
| 系統與帳務 | 系統 `#system`、帳號輪替 `#rotation`、診斷 `#doctor`、帳務 `#billing`、設定檔編輯 `#configRaw` |
| 安全與紀錄 | 沙箱、檔案存取、信任、追蹤及秘密管理 `#security`；日誌等級 `#logging`；容器 `#container`；委派 `#delegation`；去識別化 `#redaction`；瀏覽器 `#browser` |
| AI 模型 | 背景模型 `#utility`、知識搜尋 `#knowledgeSearch` |
| 實驗功能 | 心跳 `#heartbeat`、自動化 `#automation`、校準 `#calibration`、自動駕駛 `#autopilot`、技能合成 `#skillSynthesis` |

舊設定連結如 `?tab=system`、`?tab=automation`、`?tab=configRaw` 會轉到對應錨點。一般設定不再重複提供帳號輪替與日誌等級，改為連到新位置。下方對照表仍描述相同的設定鍵，編輯入口已集中到這一頁。

「設定 → 公司資訊」（`/app/system/settings/company`）可設定最多 120 字的公司名稱（不接受控制字元、換行分隔字元與 Unicode 格式／雙向控制字元），以及不超過 1 MiB 的 PNG、JPG 或 WebP 標誌。SVG 與動畫圖片會被拒絕。伺服器檢查實際圖片內容，限制原圖最大 4096 × 4096，解碼後移除中繼資料，再產生不超過 256 × 256 的 PNG 縮圖。儲存時先透過 RPC 更新名稱與選填的移除標誌操作，再透過 HTTP 上傳選取的圖片；兩者不是單一交易。圖片上傳失敗時，已儲存的名稱仍會保留，選取的檔案也會保留供重試，畫面不會顯示全部儲存成功。名稱留空時使用產品名稱；沒有公司標誌或標誌載入失敗時，沿用產品標誌。

側欄與登入頁上方顯示公司識別，邀請信及寄送前預覽也使用公司名稱與標誌。簽章驗證的經銷商產品識別保留在關於頁與登入頁下方，不會被公司設定改寫。設定清單的公司名稱項目改讀這份公司資訊並連到此頁；原本的一般顯示名稱仍用於 gateway 的區網名稱。

`company.get` 與 `company.update` 都需要管理員權限；後者只接受 `name` 與選填的 `remove_logo`，拒絕 `logo_base64`。標誌透過 `POST /api/company/logo` 傳送原始二進位檔，將已儲存的 access token 放在 `Authorization: Bearer`，不使用 Cookie。gateway 在讀取內容前驗證 JWT 與目前的管理員帳號；路由和串流讀取各自執行 1 MiB 上限，Content-Type 必須符合 PNG、JPEG 或 WebP 檔頭。每個帳號與 TCP 來源 IP 各限 60 秒內六次（代理後方的用戶共用該 IP 額度）。IP 限流先於身分驗證，超額直接回 429、不逐筆稽核；通過此限制的請求與結果才會稽核。帳號限流在即時管理員驗證後執行。內容讀取逾時 30 秒，同時最多兩項上傳工作。全域 WebSocket 訊息上限維持 1 MiB。更新透過既有鎖定設定寫入流程儲存 `[company] name`、`logo_hash`，清理後的圖片位於 `<home>/company_logos/`。公開的 `/api/company` 僅回傳名稱與標誌網址，供登入頁顯示。公開讀取器只開啟標誌一次，在同一檔案描述符上確認一般檔案、單一連結與大小上限，再驗證 PNG 內容與 SHA-256 雜湊。標誌網址含該雜湊，以 PNG 和 `nosniff` 回應並允許快取一年。舊縮圖即使移除後仍保留，供已寄出的邀請信與快取頁面使用，請視為公開素材。儲存的分頁立即更新，其他分頁重新取得焦點或重連時會重新讀取。

**Codex 外部設定檢查（v1.80.0 起）：** 外部設定不存在或未定義 MCP 時，一般員工、Explore、utility、Task Sandbox 與 Discovery 可執行；偵測到 MCP 或既有設定無法讀取／解析時，回報來源並拒絕。明確指定的 Codex 判官遭拒時，驗收失敗，不改用預設判官。這是啟動前的本機／快取快照檢查，無法保證後續雲端更新的完整隔離；[來源範圍與限制](../../architecture/extension-gates.md)。

儀表板放在路徑前綴下時，請在 `config.toml` 設定 `[dashboard] public_url = "https://host/agents"`，網址必須包含路徑。nginx 範例：`location /agents/ { proxy_pass http://127.0.0.1:18889/; }`；Google Cloud 請登記 `https://host/agents/api/me/google/callback`（遠端 MCP 使用 `https://host/agents/oauth/mcp/callback`）。只有公開網址與瀏覽器已驗證的儀表板 origin 相同時，OAuth 才會套用這個前綴；區網存取與貼回網址流程維持原行為。升級至包含此修正的版本並更新已登記的回呼網址後，可移除 v1.79.1 為無前綴 `/api/me/google/callback` 與 `/me/connections` 加上的 nginx 暫時規則。

企業版設定（v1.76.0，管理 → 進階設定 → 成員頁的「組織設定」卡片；成員頁只在企業版提供）：`users.org_settings.get/update` 管理 `[people] manager_team_history`，有效設定檔預設開，變更立即生效；重新開啟會重設時間窗，進階編輯器也列為受保護稽核鍵。開啟前請先告知職員。見[主管唯讀團隊對話](../../features/zh-TW/68-manager-team-history.md)。

對話保存（v1.81.0，企業版，管理 → 進階設定 → 成員頁的「組織設定」卡片，管理員）：同一組 RPC 也讀寫 `[sessions] archive_after_days`（「對話多久沒有動靜就收起」，預設 30 天，0＝不收起，最多 3650）與 `[sessions] purge_after_days`（「收起後多久清除內容」，預設 0＝永不清除，從收起當下起算，最多 3650）。不用重啟：每 6 小時的整理工作每次都重新讀取；設定檔讀不到或數值不正確時照預設收起、絕不清除。兩個鍵在進階編輯器也是受保護稽核鍵，超出 0–3650 會被擋下。收起的對話不在一般清單，但有新訊息就會自動回來；同仁可在 WebChat 歷史對話選單的「已收起的對話」還原自己的對話（`chat.sessions.restore`），主管在「團隊對話」還原（`users.team_history.restore`）。「團隊紀錄起算時間」（`team_history_since`，2020-01-01 到現在）決定主管從何時起看得到；往前調會讓主管看到更早的對話，需要再輸入管理員自己的登入密碼（啟用兩步驟驗證時另需驗證碼），每次變更都記錄稽核事件 `team_history_since_changed`。升級提醒：舊版固定為 3 天收起、收起 90 天後刪除。

這份文件列出 v1.68.0 起可以在儀表板設定的項目：在哪一頁、寫到哪個設定鍵、存檔後是否要重啟 gateway。最後一節說明「設定檔進階編輯」，用來修改沒有專屬控制項的鍵。

英文版：[../dashboard-settings.md](../dashboard-settings.md)　日文版：[../ja-JP/dashboard-settings.md](../ja-JP/dashboard-settings.md)

**保護模式公開網頁（原生 Linux 隔離架構，預計在之後的版本提供；僅能透過設定檔）：** AI 員工在保護模式下的執行是否可使用 `web_fetch_cached` 與 `web_extract`，須依員工在 `agents/<id>/agent.toml` 設定 `[isolation] public_web = true`（預設 `false`，不可存取網頁）。目前儀表板沒有對應控制項：請直接編輯該檔案，或使用管理員設定編輯器（`agent:<id>`），該編輯器會將此鍵列為受保護變更。員工表單的鍵值編輯器會拒絕 `[isolation]` 區段，非管理員的 `agents.update` 無法變更它，員工自行編輯檔案中的該區段也會被拒絕。此開關與員工表單的**網路存取**（`[container] network_access`）互相獨立，後者仍只控制任務沙箱的網路。即使啟用，保護模式下的擷取也只能連到公開的 HTTPS 網站（不可使用 IP 位址、內部名稱或重新導向）。未處於保護模式的安裝會忽略此鍵。

目標費用與重複呼叫防護目前在「設定檔進階編輯」設定，沒有獨立的自動化控制項。`config.toml [goal_loop]` 的 `default_cost_cap_cents = 0` 是未設定個別上限的目標所使用的美分上限（`0`＝不限額）；`tool_streak_pause = 8` 表示一輪結束後，相同工具與參數連續呼叫達此次數就暫停（`0`＝關閉）。透過進階編輯器儲存會重新載入目標迴圈；直接修改 `config.toml` 則需重新啟動 gateway。`tool_streak_advisory` 另行控制既有提醒。個別上限可在交辦目標時填寫；`/goals` 顯示費用，並讓有權限的操作者提高暫停目標的上限後重試。


## 公司設定清單與 AI 分身

企業版管理員可從「管理」或首頁入口卡片開啟「設定清單」（`/setup`）。個人版及其他角色不顯示此頁。清單分成「公司、人員、能力」，各項連到既有設定頁；清單本身只讀取資料。必填項目包含公司名稱、知識庫、AI 帳號、未封存的 AI 員工、至少兩名啟用中的使用者、已連線的通道、每位一般員工使用者都有 AI 員工綁定、技能。Google、Odoo、自動化為選填，不計入「已完成 N / M」。讀取失敗顯示「無法確認」，不算完成。必填項目全部完成後，首頁卡片自動隱藏；也可關閉卡片，選擇會儲存在目前瀏覽器的本機儲存空間。之後仍可從「管理」開啟清單。

非管理員開啟新的網頁對話時，會優先使用仍有負責人或操作綁定、可呼叫、已載入且不是主代理的 AI 分身。沒有可用分身時，退回原有的已綁定主要 AI，再依原規則選擇唯一可呼叫的非主代理；沒有符合的員工或仍有多位可選時，不會開始對話。請聯絡管理員設定 AI 分身。未設分身的成員仍可在側欄選「設為預設 AI 員工」，已有分身則不能自行切換。啟用隔離的受保護模式下，管理員只能將個人 AI 員工指定為其擁有者的分身。

公司共用的 Telegram bot 私訊會優先使用已驗證帳號的 AI 分身，沒有有效分身時退回原有主要 AI 規則。員工綁定連結仍優先，群組仍使用原有通道規則。AI 必須仍可供該帳號操作；找不到可用對象時維持原有預設路由。詳見[用 @ 呼叫 AI 員工](../../features/zh-TW/62-calling-ai-staff.md)。

非管理員成員（Employee、Manager）在側欄、對話篩選、指令面板、WebChat 的 `@` 建議與其他員工選擇器，只會看到 `agents.callable` 明確標示可選取的員工。主 AI 員工預設不顯示，除非該回應明確允許選取。只有 `agents.callable` 依即時 Admin 身分確認 `unrestricted: true` 後，才顯示完整名單，包含個人版的本機管理員。所有帳號在初次載入或讀取失敗時都不顯示員工。頁面可見時每 60 秒、恢復可見及開啟選單時會刷新權限；刷新期間保留同一身分已確認的名單，失敗則清空。檔案與設定選擇器另須直接存取權，團隊呼叫權不會增加檔案或設定權限。新對話仍由伺服器決定指派對象。這次 dashboard 過濾不變更 RPC 授權。

## 員工健康（v1.80.0）

管理員與主管可在兩種版本開啟「員工健康」（`/employee-health`）。頁面先顯示摘要，展開各位員工後可查看最近一次有紀錄的回覆、過去 24 小時或 7 天的失敗分類、等你決定或暫停中的目標，以及帳號可用狀態。失敗分成空白回覆、額度或預算限制、請求過於頻繁、認證失效、逾時、權限檢查拒絕、傳送失敗與其他錯誤。帳號狀態只反映符合員工明確設定 `account_pool` 的帳號；未設定帳號池時顯示無法確認，也不會測試 CLI 本身的登入狀態或即時連線服務商。

最近一次成功回覆代表共用通道回覆流程已產生非空白內容，**不代表通道已送達**；舊紀錄可能無法確認這個時間。失敗次數合併 `channel_failures.jsonl` 與獨立的 `employee_health.jsonl` 回合紀錄，各最多讀取最後 4 MiB，結果約快取 30 秒。顯示資料不完整時，代表紀錄無法取得或已達讀取上限，所選時間窗內的次數可能不齊全。工具呼叫成功或已有費用紀錄，都不會當成回覆成功。

健康提醒沿用各通道共用的回覆流程。預設連續五次回覆失敗，或收到訊息後持續六小時沒有成功產生回覆，就提醒一次；成功回覆後重設。已有認證中斷提醒時，不再重複發送只有認證失效的健康提醒。通知透過既有推播與勿擾時段流程，送給啟用中的管理員及該員工擁有者所連結、已驗證的通道。傳送前會先記錄這段異常已提醒，因此每段異常最多嘗試一次；傳送失敗也不會重試，須等成功回覆後才重設。沒有已連結或可到達的通知對象時，無法保證送達；已嘗試提醒也不等於通知已送達。

管理員可在既有「設定檔進階編輯」調整 `config.toml`，健康頁本身不提供另一份設定表單：

```toml
[employee_health]
enabled = true
consecutive_failures = 5 # 1..100
no_success_hours = 6    # 1..168
```

設定檔不存在或省略這個區段時，使用以上預設值；其他讀取錯誤或設定無效時，關閉健康提醒。關閉提醒不會增加員工權限，也不改變任務執行；健康頁仍為唯讀。

## 員工編輯頁 → 工具與權限 → 工具權限（v1.81.0）

員工編輯頁的「工具與權限」分頁有兩個子分頁：**工具權限**與**權限變更紀錄**。表格依分類列出所有目錄中的工具，欄位為「可使用」與「需審批」，並提供各分類全選（`N/M 可使用`）與搜尋。修改先存在草稿：已修改的列會標示，底部固定列提供「捨棄變更」／「儲存」，按儲存會開啟確認視窗，列出新增可使用、移除可使用、需審批的數量與每個工具的前後差異。確認後透過一般的 `agents.update` `capabilities` 內容寫入。只有管理員能修改；其他帳號看到相同表格但為唯讀，所有勾選框停用，沒有全選與儲存列。

表格與 `agent.toml [capabilities]` 的對應：

- **可使用**＝未被 `denied_tools` 命中，且 `allowed_tools` 為空或命中該工具（與閘道本身的規則相同：封鎖永遠優先，非空允許清單即為允許清單模式）。比對採錨定且支援萬用字元，例如 `mcp__duduclaw__*`。
- 取消勾選一律是把工具**加入 `denied_tools`**；`allowed_tools` 不會被縮減或改寫，所以萬用字元允許清單維持原樣，它涵蓋的工具都顯示為可使用。重新勾選會移除那筆封鎖項目。被*萬用字元*封鎖項目涵蓋的工具無法在此開啟（該列鎖定），請到「進階設定」修改該項目。
- **需審批**＝`approval_required_tools`（工具的簡短名稱），也就是 MCP 派送閘門對每個工具實際執行的清單。已被審批清單萬用字元或 `action_rules` 的 `ask` 規則要求審批的工具會顯示為需審批但鎖定。「可使用」關閉時，此勾選框停用。

原本的允許清單、封鎖清單、動作規則、審批清單區塊，現在收在分頁底部收合的「進階設定」，並與表格同步。

**權限變更紀錄**（僅管理員）依 `agent_authority_changed` 稽核紀錄，列出這位員工的權限變更：時間、操作人，以及每個工具的舊狀態（刪除線）→ 新狀態。不是從表格儲存的變更會標示「從進階設定修改」（表格推出前的舊變更也會如此標示）。此分頁由僅限管理員的 `agents.permission_history` RPC（`agent_id`、最多 100 的 `limit`、`cursor`）提供，與 `security.audit_log` 讀取同一份稽核紀錄。

## 一般員工側欄

非個人版的一般員工依序看到儀表板、收件匣、自動化、技能庫、記憶、AI 虛擬辦公室與唯讀組織圖，再接綁定的 AI 員工與對話紀錄。搜尋開啟既有命令面板。AI 分身（未設定時使用原有主要 AI）排在最前，其餘依 Owner、Operator、Viewer 排序，最多顯示八位。收件匣只保留一個入口。個人選單顯示綁定 Email、我的連線、設定、亮暗度、語言、取得幫助與登出；語言會開啟帳號設定的語言選擇。伺服器提供經銷商資訊時，「取得幫助」連到該入口，否則開啟產品指南。員工版只在「關於」顯示版本號。管理員、主管與個人版維持原有導覽配置。

自動化由伺服器逐筆檢查：員工可讀取本人建立的紀錄與直接綁定 AI 員工的紀錄；Viewer 綁定只能查看，Operator、Owner 綁定可管理。建立時仍須能操作目標 AI 員工，解除綁定會在下一次請求生效。組織圖只提供組織結構欄位，不提供模型、預算、憑證、聯絡資料或編輯控制。

成員建立的 cron 例行工作未指定時區時，使用沒有夏令時間的公司時區；若公司時區有夏令時間，則以 UTC 儲存並提示。仍僅能使用未啟用任務沙箱、在主機執行的 AI 員工；每人最多 20 筆啟用排程、每位 AI 員工 50 筆，每帳號滾動一小時最多建立 20 筆，最短間隔 15 分鐘。新增／更新訊息會經過對話輸入防護，拒絕時留下稽核。組織圖只顯示直接綁定與本人部門，範圍外上級只提供名稱與角色。Admin 既有行為不變。

這些限制也適用於經 MCP 新增或修改、帶人類來源的排程；成員來源的 MCP 例行工作未指定時區時，使用沒有夏令時間的公司時區；若公司時區有夏令時間，則以 UTC 儲存並提示。明確指定有夏令時間的時區仍會被拒絕，帶有這類時區的舊排程會被略過，直到 Admin 修改。被略過的排程會在「自動化」頁標示「已略過」並說明原因，管理員會收到一次通知。新的 Admin／背景排程未指定時區時使用公司時區，未設定或無效時使用 UTC；既有排程維持原有行為。手動執行每 10 分鐘最多受理每排程 3 次、每帳號 10 次，每帳號最多 2 件、全域最多 4 件未完成工作；忙碌時立即拒絕。手動執行的窗口在 gateway 重啟後重置。員工 cron 表達式上限為 256 bytes。

新對話列出目前帳號最近送出使用、且仍可使用的最多五個技能及簡短說明。可連續點選多個標籤，把 `/技能名稱` 帶入草稿，再補充需求並送出；點選本身不會執行。紀錄由伺服器在對話或任務受理後保存，讀取時重新檢查技能權限，不代表 AI 已成功執行技能。交辦任務頁在啟用時也使用同一份紀錄。

任務看板（`/tasks`）、目標任務（`/goals`）與交辦任務（`/assign`）入口對所有角色隱藏，包含管理員與個人版。側欄主要按鈕和手機底部中央的 ＋ 都會開啟新對話；原本帶入的文字成為尚未送出的草稿。`/assign` 轉到 `/chat`。仍可透過原有連結開啟 `/tasks`、`/tasks/:id` 與 `/goals`，通知和任務卡片的連結保留，權限照舊。任務資料、排程與後端 API 沒有移除。「責任」（`/responsibilities`）與「預見」（`/foresight`）維持原有可見性與權限。

`config.toml [dashboard] task_entries` 是所有角色、兩種版本共用的任務入口設定，預設 `false`。只有布林值 `true` 才啟用；設定讀不到或格式錯誤時回傳 `false`。管理員可透過 `system.update_config` 寫入 `dashboard.task_entries`（平面或巢狀參數），寫入會留下稽核紀錄，下次讀取 `system.status` 即反映新值，不必重啟。前端入口接線與專用開關畫面另行提供，本工作包仍維持上述入口隱藏行為。此設定不授予權限，也不改動任務資料。

`employee_tasks` 自 v1.87.0 起棄用，保留至 v1.88.x，預計 v1.89.0 移除。未設定 `task_entries` 時，舊鍵對一般同仁「責任」「預見」的影響照舊；設定新鍵後以新鍵為準，相容欄位 `system.status.employee_tasks` 也跟隨新值。讀到 `employee_tasks = true` 時每個行程警告一次；透過原始編輯器變更舊鍵時記錄 `config_value_deprecated`。新設定請使用 `task_entries`，相容期間 `system.status` 同時回傳兩個欄位。

```toml
[dashboard]
task_entries = false
```
## 網頁對話的 AI 員工存取

所有版本的非管理員都不再看到對話上方的員工選擇列。標題、歷史紀錄與對話清單會跟隨伺服器決定的員工。輸入 `@` 仍會列出可呼叫的員工，但不包含角色為主代理的員工，也不包含閘道的預設員工；即使有明確綁定，非管理員仍不能操作它們。每則訊息都會再次檢查，綁定變更最遲在既有的 60 秒權限快取到期後生效。繼續舊的主代理對話時，會顯示與其他不可用員工相同的訊息，不會偷偷換成其他員工。沒有可用員工時，輸入框停用。管理員（含個人版的單一使用者）與舊式管理員權杖連線維持原有聊天行為。任何版本的非管理員帳號都不能透過 `agents.callable` 或儀表板工作 RPC 使用主代理，也不能啟用主代理、決定其審批，或恢復及交還其電腦操作工作階段。

佇列工作缺少發送者時會遭拒並留下稽核紀錄。發往主代理或閘道預設員工的工作若沒有使用者身分，僅接受既定系統發送者（例如 cron、heartbeat），不受 `[delegation]` 模式影響。已知限制：佇列資料尚未簽章，因此擁有同一作業系統使用者之無限制檔案存取權的員工仍可偽造系統發送者；閘道簽章入列機制預計於 v1.80 處理。

## 選用的獨立計畫審查

在 `config.toml [goal_loop]` 設定 `plan_review = "goldfish"`，即可在計畫生成成功後、顯示給人核准前加入獨立審查。預設為 `"off"`；未設定或格式錯誤也視為關閉。三次全新的呼叫在目前任務內並行，各有 45 秒逾時，最多增加 45 秒：重述目標並找出不清楚的地方、刪減不必要的工作、檢查執行所需的決策、權限與資料。每位審查者只收到經 XML 跳脫的目標、驗收標準與計畫，這些內容都視為資料；不帶入對話、記憶、SOUL 或員工身分。回覆要求繁體中文、最多五個條列，每個視角保留最多 400 字元。

呼叫以 `goal-plan-review` 記為系統工具用量，沿用系統的供應商解析方式，不傳入員工目錄，**不計入員工預算**。具版本的 `plan_review` JSON 只供人閱讀，不改寫 `plan_pending` 或 `judge_feedback`，不放進執行或驗收提示，也不取代人工核准。失敗、空白或逾時都顯示「未執行」；即使三者全部失敗，任務仍停在 `needs_human`。任務詳情與收件匣會顯示預設收合的「獨立審查意見（未看過對話）」。通道只顯示已完成視角數量與儀表板提示，不帶審查文字；該數字是完成的視角數，並非逐條意見數。

## 每位員工的工具清單精簡

管理員可在員工總覽的「工具清單精簡」卡片選擇模式、展開未使用工具與查看預估節省量；啟用時可還原清單。模式選單沿用既有員工更新流程。`agents.tool_pruning_status {agent_id}` 與 `agents.tool_pruning_restore {agent_id}` 都限 Admin。估算方式是各候選工具定義序列化後的長度除以四，不是 tokenizer 的實際結果，也不代表供應商實測省下的用量。

```toml
# agent.toml
[capabilities]
tool_pruning = "shadow" # "off" | "shadow" | "on"
```

預設 `shadow` 僅觀察與回報，`tools/list` 回覆與 `off` 完全相同。未知或格式錯誤的值視為 `off`，並警告一次。只有 `on` 會在所有既有清單篩選之後隱藏符合條件的工具。這不會授予或撤銷權限：隱藏工具仍可通過原有 dispatch 閘呼叫；成功呼叫後，工具會經 `notifications/tools/list_changed` 重新出現在清單。

計算只讀取 `tool_calls.jsonl` 最後 5 MB。紀錄不存在、無法讀取或不足十個已記錄回合時，不精簡任何工具。工具至少連續十個回合未使用且跨兩個 session，或跨五個 session 未使用，才符合條件。記憶、任務、工作狀態、訊息、核准、wiki 讀取、工具探索、Admin／未知效果類別工具，以及有有效任務範圍授權的工具都保留。回合以主機寫入的 `(session_id, turn_id)` 唯一組合計算，不是 log 行數。頻道呼叫使用對話 session 與 turn；派工作業使用自身的 dispatch session 與 run，一次 run 算一回合。舊紀錄缺少這些欄位時，不建立回合樣本，但成功使用仍會重設該工具的未使用期間。門檻從各工具最後一次成功使用之後開始計算。每個行程快取五分鐘。還原會寫入該員工的重設標記，不再採計標記時間之前的使用紀錄，讓符合既有權限的完整清單回來；原有權限篩選仍適用。

Claude CLI 的 `minimal_context` 透過 `--tools` 控制內建 CLI 工具，不影響 MCP 工具定義；此流程維持原樣。

## 帳號角色與可見的 AI 員工

給 AI 員工 Bash 或機器操作工具，就代表綁定者可以指揮它使用這些工具。綁定前請先確認這位員工能做什麼，只授權給合適的人；管理員仍可授予一般 AI 員工原生工具。

使用 `system-operator` 預設組的員工只供管理員使用，伺服器會檢查解析後的預設組綁定。非管理員不能綁定、聊天、建立交辦任務或目標，也不能以自己的身分派工給它；`agents.callable` 不會列出它。既有綁定保留，但使用時拒絕。非管理員即使保留 `system-operator` 員工的舊綁定或團隊授權，也讀不到它的對話紀錄、任務、記憶、檔案、自有知識集合與匯出，也收不到即時更新、執行步驟或審批卡片；綁定紀錄保留。非管理員先前建立的交辦排程不再為這位員工建立任務或目標，觸發時自動暫停，恢復時會拒絕。外送審批卡片（CLI 內建工具與 MCP 工具都算）僅供管理員查看，主管不再看到遮罩後的卡片。通道與 Mini App 僅顯示純文字通知，不再顯示外送審批卡片、摘要或操作按鈕。管理員與已授權的無人值守工作維持原有行為。Personal 只有在帳號資料庫不存在、沒有帳號，或僅有一個已完成首次密碼變更的啟用中 Admin 帳號時才適用單一擁有者豁免；停權與離職帳號也計入總數。多帳號部署即使因付費授權到期而回到 Personal，仍須有效管理員身分；帳號資料庫無法讀取時也一樣。

一般員工帳號只看自己直接綁定的 AI 員工。主管也能在側欄、AI 員工清單、時間軸與執行紀錄看到部屬綁定的 AI 員工，並標示為團隊成員的 AI 員工。這些團隊項目只能查看：時間軸顯示工作卡片與時間，執行紀錄顯示狀態與時間，不含對話內容或工具步驟。經由部屬取得的權限不能開啟記憶、員工設定或人格檔案；最高仍是 Operator。直接綁定沿用原有等級，組織入口的人數門檻會合計直接綁定與團隊員工。

在「管理 → 成員」可以逐一查看每個帳號直接綁定的 AI 員工、權限等級，並移除綁定。新增時必須自行選擇 AI 員工，不會預選第一位；預設權限是 Operator。`users.bind_agent` 未填 `access_level` 時也使用 Operator。既有綁定不會自動更動，請在此檢查並移除不該保留的權限。解除綁定後，下一次 RPC 或檔案請求立即採用新權限；舊 token 的下載與預覽連結也一樣。

共享 Wiki 依成員設定中的帳號部門判斷（`users.db` 的 `users.department`）。非管理員可讀公司頁面，以及自己部門的頁面，也必須符合 `visible_to_departments` 限制；未設定部門的帳號只能讀公司頁面。清單、搜尋、頁面內容、統計與匯出都使用相同規則。讀不到權限或可見範圍設定損壞時拒絕讀取。管理員仍可讀全部公司頁面。分享頁面仍需要來源 AI 員工的 Owner 綁定或管理員權限。

公司用量（`billing.usage`）與每日成長報告需要主管權限。小工具生成與模型刷新會使用模型額度或連線到服務商，也需要主管權限。系統日誌需要管理員；一般同仁的自動化依上述逐筆權限開放。報表與首頁的費用區塊、專家頁的上傳安裝按鈕只對管理員顯示；其他角色不會載入這些受限內容。

## Codex CLI 更新

在 macOS 與 Linux，一般員工以 WorkspaceWrite 權限執行時需要 Codex CLI 0.164.0 以上。已安裝版本過舊或無法確認時，Admin 會在儀表板各頁上方看到目前版本與「**更新 Codex CLI**」按鈕。按下後會在閘道主機執行 `npm install -g @openai/codex` 並顯示進度。確認更新成功後，提示會消失，不必重啟閘道。

npm 未安裝或安裝失敗時，提示會提供完整的手動指令與複製按鈕。如果優先找到的仍是 Homebrew 或獨立安裝的舊版，提示會顯示該執行檔路徑；請更新或移除那份舊版，再按「重新偵測」。無法確認版本時也會另行說明，不會顯示成功。Windows 不適用這項版本要求。

## 存檔的共通規則

- 系統設定（`config.toml`）透過 `system.update_config` 寫入，只有管理員能用。頁面只送出有改動的欄位；沒有改動時不送出，顯示「沒有變更，不需要儲存。」
- 寫入前會鎖檔並重新讀取。如果檔案在你讀取之後被其他寫入者改過，這次存檔會被拒絕，重新載入後再存即可。
- `config.toml` 無法解析時，`system.update_config`、常駐感知資料來源與設定檔進階編輯都會拒絕寫入，請先在設定檔進階編輯修好語法。其他會寫 `config.toml` 的設定頁（通道、帳號、Odoo 等）也一樣拒絕寫入。
- 存檔是原地修改檔案，只改你動到的鍵。你寫的註解、空行、鍵的順序和沒動到的鍵的排版都原樣保留，改了值的那一行行尾註解也還在。新增的鍵放在所屬區段的最後，新增的區段放在檔案最後。所有會寫 `config.toml` 或 `inference.toml` 的設定頁都是這樣，不只設定檔進階編輯。
- 需要重啟才生效的鍵會出現在回應的 `restart_required`。系統設定頁與通道管理頁上方會顯示「以下設定要重啟 gateway 才生效」，gateway 重啟後自動消失，也可以手動關閉。推理頁與 AI 員工編輯頁不顯示這條提示。
- 下列鍵每次改動都會另寫一筆稽核事件 `config_protected_key_changed`（含改動前後的值）：`acp.trusted`、`tick.allow_command_sources`、`container.sandbox.when_unavailable`、`container.sandbox.script_when_unavailable`、`memory.supersession_trust_guard`、`dashboard.public_url`。

## 系統設定 → 一般 → 公司時區（v1.86.0）

管理員可在「系統設定 → 一般」設定「公司時區」（`[general] company_timezone`），值為 `Asia/Taipei` 這類 IANA 名稱。新建例行工作、交辦排程與聊天排程以此為預設；儀表板時間、提醒確認、頻道通知、AI 喚醒資訊及資料匯出日期也依此顯示或計算。未設定或無效時，新排程使用 UTC 並在確認訊息說明；儀表板時間則依各自瀏覽器時區顯示。

v1.86 gateway 第一次啟動時，若 `config.toml` 存在且尚未設定此鍵，會從主機時區自動帶入一次，並標示「自動帶入，請確認」。偵測失敗時維持未設定。之後不會再次偵測，管理員清空也不會重新帶入。成員在有夏令時間的公司時區建立例行工作時，會以 UTC 儲存並收到提示；成員明確指定時區的限制維持不變。既有排程不會移動：未帶時區的例行工作仍以 UTC 執行，v1.86 以前建立且未帶時區的交辦排程仍使用主機時區。

Heartbeat 的 `cron_timezone`、摘要的 `timezone`、主動通知勿擾時段的 `[proactive] timezone` 各自維持原意；留空不代表公司時區。

## 系統設定 → 一般 → 控制台公開網址

管理員在這裡設定 `[dashboard] public_url`：外部連到控制台的完整網址，含反向代理子路徑，例如 `https://example.com/agents/`。必須使用 HTTPS；只有 `localhost`、`127.0.0.0/8` 或 `::1` 可用 HTTP。網址不可含帳號密碼、查詢字串（`?`）、片段（`#`）、`..` 或編碼後的 `/`、`\`。儲存時 gateway 會拒絕其他格式；若 `config.toml` 裡手動寫入了不合格的值，OAuth 連結會拒絕開始，直到修正為止（絕不會默默改用沒有子路徑的網址）。清空欄位即移除這個鍵。立即生效，每次改動都會寫入 `config_protected_key_changed`。

設定 public_url 後，所有 OAuth 回呼與返回連結都會使用它，並保留子路徑：

| 流程 | 服務商導回的回呼網址 | 完成後瀏覽器回到 |
|---|---|---|
| 遠端 MCP 伺服器（整合 → MCP → 遠端伺服器） | `<public_url>/oauth/mcp/callback`（動態用戶端註冊會自動登記） | `<public_url>/manage/integrations?tab=mcp&mcp_tab=remote` |
| 個人 Google 帳號（我的連線） | `<public_url>/api/me/google/callback` | `<public_url>/me/connections` |
| 內建 Google Workspace、GitHub、Notion、Slack OAuth | `<public_url>/api/mcp/oauth/callback` | 結果頁連回 `<public_url>/manage/integrations?tab=google`（Google）或 `?tab=mcp` |

- **註冊新的回呼網址。** 設定或變更 public_url 後，請到每個使用中的 OAuth 應用程式加入新的回呼網址：Google Cloud Console → 憑證 → 你的 OAuth 用戶端 → 已授權的重新導向 URI；GitHub OAuth App 的 Authorization callback URL（GitHub OAuth App 只有一個回呼網址，請直接替換）。Notion 與 Slack 應用程式也一樣。整合頁會顯示要註冊的確切網址。已經進行中的連結會用開始時的網址完成。
- 仍會先檢查瀏覽器本身的來源：只有在控制台以本機位址或 `[gateway] allowed_origins` 內的 https 來源開啟時才直接導回；否則照舊改走 `http://127.0.0.1:<port>/…` 的貼上返回網址流程（這個本機位址不加子路徑）。若控制台以 public_url 以外的允許來源開啟，仍會導回 public_url，gateway 只記錄一次警告。
- 聊天訊息（通知、決定卡片）裡的儀表板連結，依序採用 `[dashboard]`、`[general]`、`[gateway]` 中第一個有效的 `public_url`（http 或 https、不是 localhost 或本機迴路位址、不含帳號、查詢字串或片段）。都無效時，容器裡的閘道不附連結，一般主機上的閘道連到 `http://localhost:<port>`（v1.84.0）。詳見 [Google Chat](channels-googlechat-teams.md#私訊決定按鈕與儀表板連結v184)。
- 未設定 public_url 時行為不變：遠端 MCP 與個人 Google 回到瀏覽器來源（不含路徑），內建服務商使用 `http://localhost:<port>/api/mcp/oauth/callback`。
- 反向代理：把 `<子路徑>/oauth/mcp/callback` 與 `<子路徑>/api/…` 去掉子路徑後轉給 gateway。
- 限制：控制台網頁本身是為根路徑建置的，會載入 `/assets/…`、呼叫 `/api/…` 與 `/ws`，頁面路由也沒有基底路徑。因此放在子路徑下時，代理還必須把這些根路徑轉給 gateway，或改用獨立主機名稱。public_url 修正的是 OAuth 回呼與返回網址，不會讓控制台網頁本身支援子路徑。若頁面有同來源的 `<base href>`（例如由代理插入），控制台會在開始 OAuth 與邀請成員時附上該子路徑，gateway 仍會再次驗證。

## 系統設定 → 進階設定 → 自動化引擎

| 區塊 → 控制項 | 設定鍵 | 生效時機 |
|---|---|---|
| 目標迴圈與派工 → 派工策略，新增「一員工四角色（規劃／執行／審核／合成）」 | `[dispatch] policy = "role_team"` | 立即（派工引擎重新啟動） |
| 目標迴圈與派工 → 驗收判官使用的 AI 執行環境 | `[dispatch] judge_provider` | 立即 |
| 目標迴圈與派工 → 驗收判官使用的模型 | `[dispatch] judge_model` | 立即 |
| 知識與記憶 → 夜間整理（模型階段） | `[night] llm_enabled` | 立即 |
| 真人接手（獨立卡片） | `[takeover] enabled`、`duration_minutes`、`max_duration_minutes`（暫停時間不可超過上限） | 立即 |
| AI 員工信箱（獨立卡片） | `[mail] enabled`、`gmail_enabled`、`dropfolder_enabled`、`default_agent`、`auto_trigger` | 立即 |
| 一員工四角色（全域預設） | `[team] enabled`、`gate`、`[team.roles.<角色>] runtime`／`model`／`effort`（畫面上的「合成」存成 `utility`） | 下一個 goal |
| 常駐感知 → 啟用、預設節奏、允許「執行指令」類來源、網址解析快取（秒） | `[tick] enabled`、`preset`、`allow_command_sources`、`dns_ttl_secs` | gateway 已載入常駐感知時立即重新啟動資料來源，否則要重啟 |
| 常駐感知 → 資料來源（新增、編輯、刪除） | `[[tick.sources]]`，RPC `tick.sources.list` / `upsert` / `remove`（管理員） | 同上；`headers` 的值不會回傳，只回傳數量。寫入 `command` 類來源另記 `config_protected_key_changed` |

## 系統設定 → 進階設定 → 系統

| 區塊 → 控制項 | 設定鍵 | 生效時機 |
|---|---|---|
| 全域背景工作 → 全域輔助後端／模型 | `[runtime] utility_provider`／`utility_model` | 立即生效（每次呼叫重新讀取） |
| 一般 → 日誌格式 | `[logging] format`（`json`；其他值都是純文字） | 重啟 |
| 一般 → AI 員工回覆語言（預設） | `[general] default_language`（`zh-TW`、`zh-CN`、`en`、`ja-JP`；留空或選「跟隨輸入語言」＝依使用者語言回覆）。固定所有 AI 員工的回覆語言，並在每一輪結尾加一行提醒，避免讀了大量其他語言的內容後偏離 | 下一則訊息 |
| 編輯 AI 員工 → 一般 → 身分 → 回覆語言 | 員工 `agent.toml` 的 `[prompt] reply_language`（`auto`、`zh-TW`、`zh-CN`、`en`、`ja-JP`；也可用 `agents.update` 的 `reply_language` 或 MCP `agent_update` 工具設定）。「沿用整體設定」會移除這個鍵並回到 `[general] default_language`；`auto` 讓這位員工依使用者語言回覆，即使整體已固定語言。其他值一律拒絕 | 下一則訊息 |

回覆語言適用於通道回覆、交辦任務、排程、目標迴圈、子代理及 task sandbox 的系統提示詞。使用者明確要求其他語言時，以該要求為準。回覆語言判定結果正好是 `zh-TW` 時，聊天通道、網頁對話、AG-UI 與 Odoo 線上客服的最終回覆也會經過[轉換指南](memory-convert-script.md)說明的簡體轉繁體（程式碼、網址與檔案路徑不變；混用兩種字體時，共用的字可能改變字形，例如「了解」變成「瞭解」）。設為 `auto`、沒有設定或其他語言時不轉換；排程結果、目標任務通知與提醒不經過這道轉換。只有管理員能修改員工的 `reply_language`，員工不能自行編輯該鍵。RPC／MCP 拒絕選項以外的值；磁碟中既有的無效值會記錄警告並沿用整體設定。整體語言代碼必須符合 `^[A-Za-z]{2,3}([-_][A-Za-z0-9]{2,8}){0,2}$`；只有已辨識的中文、英文與日文代碼會產生提示詞指令或提醒。

固定失敗訊息與操作機器的拒絕訊息支援繁中、簡中、英文與日文。員工選 `auto` 時，這些訊息因無法偵測使用者語言而沿用整體語言；整體未設定或不支援時使用繁中。其他系統通知（包含通道 `@` 路由通知）目前只支援繁中／英／日，選簡中時仍使用繁中。

| 顯示名稱 | `[general] name` | 重啟（區網廣播在開機時建立） |
| 帳號健康檢查間隔 | `[rotation] health_check_interval_seconds` | 重啟 |
| 任務沙箱 → 沙箱映像、沙箱無法使用時（任務）、沙箱無法使用時（程式碼執行） | `[container.sandbox] image`、`when_unavailable`、`script_when_unavailable` | 立即（逐任務讀取） |
| 任務沙箱 → 資源上限 | `memory_bytes`、`tmp_bytes`、`workspace_bytes`、`pids`、`cpu_millis`、`max_turns`；整段一起驗證（`tmp_bytes + workspace_bytes` 不可超過 `memory_bytes`） | 立即 |
| 任務沙箱 → 電腦操作映像 | `[computer_use] image` | 立即 |
| 記憶、追蹤與信任 → 記憶可信度守門 | `[memory] supersession_trust_guard` | 新的工作階段 |
| 記憶、追蹤與信任 → OpenTelemetry 追蹤送往 | `[telemetry] otlp_endpoint`；只有編譯時含 `otel` 功能的版本才顯示（`system.status` 的 `otel_compiled`） | 重啟 |
| 記憶、追蹤與信任 → GitHub 工具 | `[integrations] github`（也可以關閉） | 立即 |
| 記憶、追蹤與信任 → 信任外部 A2A 請求（只有管理員看得到） | `[acp] trusted` | 立即 |
| 地端檔案根目錄 | `[files] allowed_roots`（完整路徑，不接受檔案系統根目錄，最多 64 個） | 立即 |
| 密鑰管理 → 進階：密鑰後端 | 1Password：`onepassword_host`、`onepassword_vault`、存取權杖；Infisical：`infisical_addr`、`infisical_project_id`、`infisical_environment`、存取權杖。權杖加密存成 `*_enc` | 不回報需要重啟 |

沒有指定員工的全域背景工作（例如選擇執行員工、建立遮罩規則）預設使用 Claude／`claude-haiku-4-5`。選擇支援的後端並填入相容模型；伺服器拒絕已移除的 `gemini` 與未知後端。清空模型會移除設定鍵：Claude 使用 `claude-haiku-4-5`，OpenAI 相容端點必須指定模型。Codex 也可用受限輔助模式執行，模型留白時使用 CLI 預設值。Grok 與通用 CLI 即使可儲存設定，執行時仍拒絕。非 Claude 後端填入已知其他廠商的模型時，頁面會顯示警告。儲存需要管理員權限，沿用既有設定寫入流程。所選全域後端為 Claude、且沒有員工使用 Claude 執行環境時，頁面會顯示警告；這不代表系統已檢查 Claude 登入狀態。

`[general] log_level`（設定 → 進階 → 安全與紀錄 → 日誌等級）存檔後立即套用；只有在環境變數 `RUST_LOG` 已設定時無法套用，這時回報需要重啟。帳號輪替策略與限流冷卻時間存檔後會清掉輪替快取，下一次呼叫就用新設定（之前最多延遲 30 分鐘）。

### 記憶語言與背景工作（v1.84.0）

**對話任務備註**在設定檔調整：`config.toml [memory] pinned_task = "first_message"`（預設）或 `"off"`。員工 `agent.toml` 的同名設定只能進一步關閉，不能覆蓋全域的 `"off"`。關閉後，下一則訊息起不再萃取或注入。未知值視為關閉，每個程序只警告一次；設定讀不到或格式有誤也會停用。有效備註只在一對一對話作為不可信參考資料，距上次更新滿 24 小時後過期；無效舊備註只忽略，不改寫內容。詳見[對話記憶堆疊](../../features/zh-TW/16-session-memory-stack.md)。

| 頁面 → 控制項 | 設定鍵 | 生效時機 |
|---|---|---|
| 系統設定 → 一般 → 記憶語言（在預設回覆語言下方） | `config.toml [memory] language`：`auto`（「跟隨回覆語言」）、`zh-TW`、`zh-CN`、`en`、`ja-JP` | 立即生效 |
| 編輯 AI 員工 → 一般 → 身分 → 記憶語言（在回覆語言下方） | `agent.toml [memory] language`，選項相同；也可用 `agents.update` 的 `memory_language`（空字串清除） | 立即生效 |
| 編輯 AI 員工 → 腦袋與引擎 → 用哪個執行引擎 → 背景整理工作改用的服務（只有員工的引擎不支援背景整理工作，或已經設定過值時才會出現） | `agent.toml [runtime] utility_provider`：`claude`、`codex`、`openai_compat` 或不使用；也可用 `agents.update` 的 `runtime.utility_provider`（空字串清除） | 下一次背景工作 |

這三個設定只有管理員能修改；其他帳號看到的選單是停用的，RPC 也會拒絕。AI 員工不能透過 `agent_update` 或修改自己的 `agent.toml` 變更自己的記憶語言。

**記憶語言**決定系統自己寫進記憶的內容用什麼語言：已固定的指示、重點事實、對話摘要、對話整理後保留的事實，以及自動建檔的知識頁面標題與摘要。語言依序取自員工的記憶語言、全域記憶語言、員工的回覆語言（或全域預設語言）；都沒設定時，跟著對話的語言。設為 `auto` 等於交給下一層決定，所以員工頁的「跟隨回覆語言」在有全域記憶語言時會先用全域記憶語言。結果是繁體中文時，仍含有簡體字的內容在存入前會用內建的 OpenCC 詞組字典轉成台灣繁體（用詞、程式碼、網址與檔案路徑不變；細節與限制見[轉換指南](memory-convert-script.md)）；都沒設定但對話以繁體中文為主、而且沒有日文假名時，也會用繁體中文。v1.84.0 以前存下的記憶不會改變；要轉換既有的簡體字記憶，請見[把簡體字記憶轉成繁體字](memory-convert-script.md)。

**背景整理工作**（重點事實、已固定的指示、對話摘要、標題、對話整理與知識建檔、情境判斷）在員工的執行引擎是 Claude、Codex 或 OpenAI 相容引擎時，由員工自己的引擎處理。Grok 與其他 CLI 引擎做不了這些工作：這類員工會改用員工頁指定的服務；沒有指定時，只有 `config.toml` 裡確實寫了 `[runtime] utility_provider`、而且是這三種服務之一，才會改用它。其他情況一律略過。v1.84.0 以前，這類員工會在沒有提示的情況下改用 Claude。員工頁會顯示目前使用哪個服務或已略過，系統檢查的「略過背景整理工作的員工」也會列出名單。對話內容會送到所選的服務。模型依序是：員工的 `[model] utility`（屬於該服務時）、全域 `[runtime] utility_model`（全域服務相同時）、Claude 用 `claude-haiku-4-5`，其他服務用它自己的預設模型。

**模型和引擎對不上。** 在有宣告模型前綴的其他引擎上、但儲存的模型是 Claude 簡稱（`opus`、`sonnet`、`haiku`、`fable`）的員工，現在會改用該引擎的預設模型執行（提示中 Codex 稱為「ChatGPT」）。員工頁與系統檢查的「員工模型與執行引擎」會提示你重新選擇模型；這個提示要在服務啟動後、這位員工至少執行過一次才會出現。

**新安裝的引擎。** 從儀表板安裝的引擎不需要重新啟動服務就能立即使用。重新偵測（`runtime.detect`）只有在偵測結果有變動時才會重建引擎清單，每個資料目錄最多每分鐘一次；員工的執行引擎或備援引擎找不到時，最多每分鐘重新檢查一次。

## 設定 → 進階 → 安全與紀錄 → 記憶：個人話題

| 控制項 | 設定鍵 | 生效時機 |
|---|---|---|
| 自動記憶不記錄的內容（1.81 新功能）→ 健康／家庭／個人財務／薪資 | `[memory_privacy] excluded_categories`（`health`、`family`、`personal_finance`、`salary`） | 立即（每次寫入時讀取，下一則訊息就套用） |
| 自動記憶不記錄的內容 → 自訂關鍵字（每個類別） | `[memory_privacy.custom_keywords]` | 立即 |

四個開關預設全開，`config.toml` 沒有 `[memory_privacy]` 區段的既有安裝也一樣。開啟的類別，自動記憶一律不保存，包括對話蒸餾、個人偏好、數位足跡蒸餾、Reflexion 規則與 persona-induction 橋接。同仁明確要求 AI 員工記住的內容仍會保存。比對依關鍵字進行，所以提到這些話題的工作內容也可能被略過（例如「健康檢查報告模板」）。儲存需要管理員權限。這張卡片上的每個變更都會立即儲存（會顯示「已儲存」；閘道拒絕時，卡片會回到原本的狀態並顯示訊息），不屬於頁面底部「儲存」按鈕的範圍。想補上公司習慣的用語，展開類別下的「自訂關鍵字」，輸入後按「新增」；按關鍵字旁的 × 即可移除。`config.toml` 中設定的自訂類別會原樣保留。

### 我的記憶（所有登入的使用者）

**我的記憶**（側邊欄的「設定」群組，`/me/memory`；員工從帳號選單進入）列出 AI 員工記下、和目前登入者有關的內容。每一筆顯示內容、AI 員工、時間與來源標籤（對話、明確要求記住、其他）。可依來源或 AI 員工篩選，按「載入更多」查看較早的項目，並刪除不想被記住的內容：確認後，AI 員工不會再自動學回這筆內容；之後若你明確要求它記住，還是會重新記錄。篩選只針對已載入的項目，「已顯示 N 筆」是已載入的筆數。

自訂類別與額外關鍵字在進階設定編輯器的 `[memory_privacy.custom_keywords]` 設定（例如 `legal_dispute = ["訴訟", "lawsuit"]`），再列入 `excluded_categories`。未知的類別名稱在儲存時會被拒絕。`config.toml` 讀不到或區段無效時，閘道會套用四個預設類別並記錄警告，`system.config` 會回報 `memory_privacy.load_state = "failed_closed"`。細節與「我的記憶」RPC 見[記憶智慧](../../features/zh-TW/20-memory-intelligence.md)中的「自動記憶不保存的個人話題」一節。

## 設定 → 進階 → 安全與紀錄 → 委派權限

僅限管理員（`delegation.get`／`delegation.set`）。儲存後下一次委派判斷就生效，不需重新啟動。

直接呼叫 RPC 時，須先載入並核對對應的 `delegation.get` 或 `google.drive_write.get` 快照，儲存時將該快照的 `hash` 傳入 `expected_hash`（v1.86.0）。以下 `rpc` 代表已登入的 RPC 用戶端；範例會關閉所有雲端硬碟寫入，請先核對目前設定再決定變更。版本衝突時須重新載入並核對，不可直接重試。`delegation.effective` 的 `configured_policy` 僅向管理員回傳，其他讀者的回應省略此欄位；僅限管理員的 `delegation.get` 維持回傳原始值。

```javascript
const delegation = await rpc('delegation.get', {});
await rpc('delegation.set', {
  policy: 'hierarchy', allow: [], expected_hash: delegation.hash,
});

const drive = await rpc('google.drive_write.get', {});
await rpc('google.drive_write.set', {
  create: false, modify: false, move: false, trash: false,
  approval: { create: 'member', modify: 'member', move: 'member', trash: 'member' },
  folders: [], acknowledge_risk: false, expected_hash: drive.hash,
});
```

| 控制項 | 設定鍵 | 生效時機 |
|---|---|---|
| 委派模式 → 部門模式（預設）／階層模式／開放模式／不允許委派（v1.82） | `config.toml [delegation] policy` = `department`／`hierarchy`／`open`／`none` | 下一次委派 |
| 跨部門協作 → 配對 | `[delegation] allow = [["a", "b"], …]` | 下一次委派 |

**不允許委派（`none`，v1.82.0）。** 除非符合下述 v1.86.0 角色例外，AI 員工之間不能互相委派、傳訊、呼叫、建立員工或指派工作：`send_to_agent`、`spawn_agent`、`spawn_ephemeral`、`create_agent`、指派給其他員工的 `tasks_create`／`create_task`、改派任務、替其他員工排程，以及工作佇列的分派閘門都會拒絕。前四個工具不會出現在員工的工具清單；`tasks_create`、`create_task` 仍列出，供員工處理自己的工作。跨部門配對會保留但不生效（頁面會標示）。人與你設定的排程（儀表板、cron、heartbeat、目標循環）仍可把工作交給員工。團隊模式（同一位員工的規劃、執行、檢查角色在同一回合內交換任務封包）照常運作。

**不受委派範圍限制的角色（v1.86.0）。** 可勾選管理員或主管，預設全不勾選。管理員在成員管理中指派給該成員本人的 AI 分身，能在本人於該次對話中親自要求時，交辦給任何 AI 員工，也能替任何人建立任務、排程與提醒。對方不會因此取得反向交辦的權利。每次判斷都重新檢查帳號狀態與角色。這個例外只適用於本人在該次對話中親自提出要求時；這位 AI 的排程、提醒與其他背景工作，在所有模式下都依一般委派規則判斷，受保護模式也一樣。

只有管理員與主管（`admin`／`manager`）能使用這個例外。不提供一般成員，是因為勾選後會讓所有一般成員的 AI 分身都不受委派範圍限制；既有 `unrestricted_roles` 中的 `employee` 會被忽略。新增角色前，須閱讀風險說明並勾選「我了解」才能儲存。透過 `delegation.set` 或原始設定編輯器 `config.raw.set` 新增角色時，閘道也會要求 `acknowledge_risk: true`。`delegation_config_changed` 稽核紀錄會記下新增的角色（`roles_added`）、啟用者的使用者 ID（`acknowledged_by`）及伺服器產生的 RFC3339 時間（`acknowledged_at`）。移除角色不需風險確認，仍會留下稽核紀錄。

角色例外在「不允許委派」下仍有效，勾選角色時頁面會警告；雙向與單向配對在這個模式都不生效。交辦給自己、其他擁有者的個人員工、非管理員請求對主代理的限制、機器員工、關閉「允許跨 AI 員工通訊」的員工，仍不可放行；人類委託者驗證規則照常適用。判斷順序是這些邊界、角色例外、配對、委派模式。

**跨部門配對。** 每列可選雙向或單向 A → B，並用交換按鈕反轉方向。既有配對維持雙向。單向只允許 A → B，不會同時授予 B → A 的權利；反向仍可能由其他適用規則放行。

**儲存與拒絕說明。** 儲存任何委派設定，都會讓綁定該設定的待核准卡片失效，並暫停已啟用的工作流程，直到下一次執行。委派被拒時，AI 與使用者收到一致的說明：目前規則、這組交辦被拒的原因，以及下一步。

人從儀表板建立的排程、任務與技能，以及 webhook、定時與自動化規則，都是操作者的指令，不受 AI 員工之間的委派範圍限制。

**無法辨識的值一律視為不允許委派（v1.82.0 行為變更）。** `policy` 不是這四個值之一（打錯字、數字）、`[delegation]` 不是區段，或 `config.toml` 存在但讀不到、格式錯誤時，一律以 `none` 執行。v1.82.0 以前會改用較寬的 `department`。閘道每個程序只記錄一次警告；頁面會在警告區列出，`delegation.get` 以 `configured_policy` 回傳原始值；檔案無法解析時，`delegation.get` 與 `delegation.set` 都回傳錯誤，不會寫入任何內容。請在設定檔進階編輯修正。

**讀取失敗不會蓋掉設定（v1.82.0）。** 頁面讀不到目前設定時會顯示錯誤，所有選項與「儲存」都停用，直到「再試一次」成功為止；不會送出沒有讀到的內容。

**警告載荷（v1.86.0 RPC 契約）。** `delegation.get.warnings` 是 `{code, message}` 物件陣列；訊息不含設定文字或員工識別碼。代碼為 `section_invalid`、`policy_unknown`、`policy_not_string`、`allow_not_list`、`allow_pair_invalid`、`allow_pair_same_agent`、`allow_one_way_not_list`、`allow_one_way_pair_invalid`、`allow_one_way_pair_same_agent`、`allow_one_way_limit` 與 `exempt_roles_unknown`。配對訊息可能包含從 1 開始的位置。`delegation.effective {agent_id}` 以 `policy_warning: null | {code, message}` 回傳相同的政策分類；`allow_warning_count` 維持不變，詳細的 `allow_warnings` 與 `config_error_detail` 僅管理員可見。

**員工頁 → 總覽 → 委派範圍（v1.82.0）。** 唯讀卡片顯示這位員工實際適用的設定：生效的委派模式、來自全公司設定還是員工自己的「允許跨 AI 員工通訊」開關（`[permissions] can_send_cross_agent = false` 會讓這位員工視為 `none`）、能否建立員工或臨時助手、和他有關的配對（目前模式下不生效的另外列出），以及設定檔的問題。管理員與有權查看這位員工的經理可以看到（`delegation.effective {agent_id}`，唯讀）。配對設定有寫錯而被忽略的項目時，卡片只顯示數量（「委派設定有 N 則警告，管理員可以到「設定」查看」）；要修改請到本頁或員工編輯頁。

卡片也會顯示角色例外，以及單向配對的「可交辦給」與「可接受來自」。每次請求仍會檢查當下的帳號與工作來源。

`delegation.effective {agent_id}` 另回傳 `owner_display_name`，供卡片顯示負責人的姓名；查不到時為 `null`，不要改用內部帳號識別碼顯示。

**管理員 AI。** 啟用位置是 **設定 → 進階設定 → 委派權限 → 管理員 AI（底部卡片）**。`admin_ai.get {}` 回傳 `config_state: "ok" | "unreadable" | "malformed"`；只有 `ok` 才可能啟用，其餘的 `enabled` 均為 `false`。若有 `enabled_ack`，其中的 `by_name`（可為 `null`）與 `at` 可顯示啟用者及時間。詳見[管理員 AI 設定](../../features/zh-TW/79-admin-ai-settings.md)。

## 通道管理

- 群組「只回提及」（`mention_only`，每個群組各自設定）：v1.76 起，LINE 群組開啟後只回應用 `@` 叫 AI 員工（或要 @ 名單）的訊息，以及被點名員工正在等的那一則；以前開了會整個群組沒有回應。Telegram 共用 bot 也接受員工名字。見[用 @ 呼叫 AI 員工](../../features/zh-TW/62-calling-ai-staff.md)。
- 網站聊天元件：「開放網站聊天元件」寫 `[webchat] public_widget`，「元件金鑰」寫 `[webchat] widget_key`（16 到 256 個可見 ASCII 字元，有「產生」按鈕；開啟元件時必須有金鑰；金鑰不會在回應中回傳）。立即生效。元件金鑰以明文存在 `config.toml`：它是公開的金鑰，會出現在網站的頁面原始碼裡，所以不當成密鑰處理。**開放前請檢查負責回覆的 AI 員工**：訪客的訊息由這位員工處理，可以使用哪些工具由這位員工自己的工具與權限設定決定，系統不會因為對象是訪客就另外限制這位員工的指令執行與檔案工具（知識庫與公司帳號的使用另有訪客限制）。對外開放的員工請不要開放指令執行（Bash）、檔案寫入等不需要的工具。
- WhatsApp、飛書、Google Chat、Teams、企業微信、釘釘：六條 webhook 路由一律掛著。通道設定好之前回 404；設定好之後會驗證平台的簽章，簽章錯誤回 401。`channels.add` 不必重啟就會啟動通道，`channels.add` 回 `hot_started` 與 `restart_required: false`；憑證不完整時附 `not_started_reason`。個別員工的 Slack bot 也會在新增時直接啟動。
- 通訊軟體的思考顯示（沒有專屬控制項，在設定檔進階編輯裡設定，每次回覆都重新讀取）：`[thinking] channel_audience` = `internal`（預設：通道身分已驗證、帳號啟用中，且是管理員或綁定回答員工的發話者看得到計時與遮蔽後的摘要，其他人只看計時）、`all`（一對一聊天的所有發話者都看得到摘要）或 `none`（都不顯示）；`[thinking] channel_group_display` = `status`（預設：群組聊天只顯示計時）、`summary` 或 `off`。`[thinking] display` 與回答員工的 `[model] show_thinking` 取較嚴格者，仍是兩者的上限。`config.toml` 讀不到或值不認得時都不顯示。網站訪客（Odoo 線上客服、WebChat 網站小工具）永遠看不到思考。詳見[通訊軟體的思考顯示](../../features/zh-TW/66-thinking-in-messaging-apps.md)。

### WebChat 協定與並行回合

`/ws/chat` 沿用 `auth` 與 `user_message` 訊框。同一條連線的不同 session 可同時執行；同一 session 的訊息依接收順序排隊，跨連線也一樣。session 所有權與員工存取權檢查仍會執行。每個使用者及 gateway 全域上限可在設定檔進階編輯裡調整：

```toml
[webchat]
max_in_flight_turns = 3
max_global_turns = 10
```

`max_in_flight_turns` 每位使用者預設 **3**；`max_global_turns` 整個 gateway 預設 **10**。兩者都允許 **1–64**，執行中、排隊中與斷線後仍在執行的回合都計入。使用者額度跨連線合計，任一額度超限立即回傳 `error`／`turn_limit`；設定值錯誤或設定檔無法讀取時拒絕新回合。連線另有上限：驗證前每個 IP 3 條，dashboard JWT 驗證後每位使用者 3 條，全域 10 條。Widget 訪客在整段連線期間仍占每個 IP 的 3 條額度；重新連線取得新的訪客身分，也不能繞過全域回合上限。

接受新回合時，先原子保留記憶體中的使用者與全域名額，再用共用 broker 在 blocking pool 查詢持久化配額；拒絕時釋放名額，通過後才加入對話 FIFO。每個登入帳號在滾動一小時內最多 **100 個已開始回合的取消紀錄**；Widget 訪客以來源 IP 合計。同一 NAT 後方的訪客共用配額，限制最晚在最後一筆計入的取消滿一小時後解除。重新連線或 gateway 重啟不會歸零。配額只限制該帳號或 IP，全域封鎖紀錄筆數不會拒絕新回合，舊版 NULL principal 不計入任何配額。配額超限或資料庫無法讀取時回 `turn_limit`，以 `request_id` 指出被拒絕的訊息。既有回合仍可取消；從未開始工作的排隊回合取消時不寫封鎖紀錄，也不消耗取消配額。

暫時無法確認登入狀態（`Unavailable`）時，若連線仍可傳送訊框，回傳終端 `error`／`identity_unavailable`，含 `msg_id`、`request_id`、`conv`、`session_id`；只帶固定提示，不含回覆、思考、附件或 session 查詢結果。接受回合前的提示為「暫時無法確認登入狀態，這則訊息沒有送出，請稍後再試。」；交付階段為「暫時無法確認登入狀態，無法交付回覆，請稍後再試。」。原回合憑證無法確認時仍拒絕交付並回滾，包含 writer 最後重查發現的失效；如果只有其中一條接收連線失效，則跳過該連線並保留原回合的歷史。憑證已撤銷時不發這個通知，維持關閉失效連線。

重開最後一則仍是使用者訊息的對話時，儀表板會顯示未回覆提示，前兩分鐘每 5 秒重讀歷史，之後每 30 秒重讀，最多 30 分鐘；收到同 session 的完成訊框會立即重讀。離開、卸載、開始新回合或讀到回覆即停止，自動重讀不會改動草稿。期限過後提示可重新傳送或請管理員查紀錄。送出後 60 秒沒有回合活動（包含斷線重連後），顯示每分鐘更新的溫和等待提示；keepalive 心跳不算回合活動。其他對話失敗只顯示固定通知，不終止目前回合；失敗文字不寫入對話歷史。

用戶端讀取較慢時，進度、思考與步驟更新會合併，只保留最新待送更新。思考文字被拒絕後，清除通知會保留在控制通道，於終態之前清掉先前顯示的文字；每回合最多顯示 64 個思考區塊。終態有獨立保留容量的有界通道，同回合較早的控制訊框仍先於終態傳送。尚未開始寫入就過期的訊框只算該回合未交付，writer 繼續服務其他回合；socket 寫入失敗才關閉。終態訊框的 `progress_dropped` 記錄略過的更新數量。回覆完成後先確認已存入對話歷史，再嘗試即時傳送；傳送逾時、writer 關閉或未收到確認，不再撤回歷史回覆與封存副本。真正的來源撤銷、回合取消及原登入憑證失效，仍保留拒絕交付與回滾機制。

驗證後可送 `{"type":"subscribe","session_id":"<自己的 session>","conv":"<本機對話識別>"}`，讓新連線接收該對話的完成回覆。沿用續聊的擁有權與員工權限檢查；`session_id: null` 清除訂閱，切換訂閱也會使尚在佇列的舊交付失效。只有同一登入使用者、訂閱完全相同 session 的連線能收到回覆。Widget 身分仍逐連線產生，不能接續另一訪客的 session。送出訊息會自動訂閱；舊用戶端最多保留 64 個對話訂閱，超過時移除最舊訂閱，歷史仍可讀取。

使用者訊息會把用戶端 `msg_id` 存為 `client_msg_id`；保存後的 `turn_accepted` 回傳該列 `user_row_id`、實際 `session_id`、`conv` 與 `msg_id`。復原先確認精確的 session 與 `user` 角色，再比對已確認的訊息列 ID；若接收確認遺失，則要求回傳歷史中只有一筆使用者訊息符合該持久化用戶端訊息 ID；識別不唯一時不自動復原。純附件與重複文字也適用，不以內容或前綴猜測；沒有精確匹配時保留本機訊息。重連會沿用伺服器回傳的 session ID，包含 `@` 路由。若從未收到路由後的 session ID，也無法由已知對話確定，自動復原便無法找到該對話，不會猜測 `@` 目標。自己的回合已接受但歷史列尚未建立時也能訂閱；拒絕時回 `subscription_unavailable`，不應清除本機對話畫面。

連線可寫入後，writer 再次確認使用者能否使用實際回答的 AI 員工，接著在短暫的 `BEGIN IMMEDIATE` 交易內比對 ACL 版本並同步呼叫 `start_send`，讓權限修改與訊框交付有明確先後。交易不跨越等待連線或非同步 flush；先獲准交付的資料無法因之後的撤銷收回。助理歷史列預設帶有待確認的隱藏標記，最後權限與來源檢查通過才公開；被拒絕的列即使清除內容失敗、日後重新授權，仍不出現在歷史。單純傳送失敗仍保留已授權回覆。本項修正尚待後端編譯、原生平台與真實 socket 驗收，不能以程式修改視為已通過。

明確登出或切換帳號會先送 `{"type":"logout"}` 再關閉聊天連線。伺服器收到後撤銷該連線發起的在途回合，以及重連後以相同 session 與原本 `conv` 接續的回合，包含等待交付的回覆；其他分頁使用不同 `conv`，不受影響。一般斷線不送此訊框；若網路已中斷，登出通知無法送達，仍依憑證檢查與對話擁有權隔離。

WebChat 與儀表板 RPC 連線原本就由伺服器每 30 秒送出 WebSocket protocol ping，收到 pong 算存活；超過 60 秒無回應時於心跳檢查關閉。protocol pong 不需要網頁 JavaScript 計時器，作業系統休眠仍可能中斷網路。現在分頁回到前景會立即重連、重新訂閱目前對話並讀取歷史；已有回覆就結束等待顯示，尚未回覆則沿用有期限的歷史輪詢。

網頁聊天重連後會保留原本對話與伺服器端工作階段，下一則訊息也會接續；空白的新對話則採用新連線的工作階段。輸入框旁會顯示連線中、重新連線中或已斷線，手機也看得到。送出失敗時會提示，未送出的文字與附件仍留在輸入框。回覆因斷線中斷且 10 秒內未恢復時，會停止等待動畫並提示 AI 可能仍在處理；後續回覆仍可收到或從歷史補回，不會因此取消伺服器工作或自動重送。自動重試停止後可按「重新連線」。網路恢復、分頁回到前景或從瀏覽器上一頁／下一頁快取還原時，都會重設重試次數並立即重連。

既有訊框欄位不變。回合訊框增加 `session_id`、`conv` 與 `msg_id`，供用戶端把進度、回覆及錯誤送回原本的回合。每個 `user_message` 應使用不同的 `msg_id`；若以 session 指定回合，使用伺服器回傳的 session id：

```json
{"type":"user_message","content":"你好","conv":"c1","msg_id":"m1"}
{"type":"cancel","conv":"c1","msg_id":"m1"}
```

命令開始執行後不能取消。取消訊框必須指定 `session_id` 或 `conv`，`msg_id` 可省略；省略時選取正在執行的回合。對話指向不明確、其他使用者的 session、找不到回合、已接受取消，或回合已進入回覆交付階段時，回傳 `turn_not_found`，不取消任何回合。控制請求回覆使用 `request_id`，與目標回合的 `msg_id` 分開；`turn_not_found`、`duplicate_message` 不代表目標回合結束。`turn_limit` 以 `request_id` 指出被拒絕的送出訊息。

發出取消的連線會盡力收到帶 `request_id` 的 `cancel_accepted`；不保證它與終態的先後順序。最後結果送到回合原本的連線：`error`／`cancelled` 會攜帶取消請求的同一個 `request_id`，紀錄、核准或交辦佇列清理失敗時回 `cancel_failed`。用戶端無論先收到哪個訊框，都可對應取消請求。排隊中的訊息會等前一回合結束後完成清理。若取消前已有核准通過，`cancelled` 會在 `approved_before_cancel` 列出這些核准 id；先前獲准的動作可能已經執行。

取消會停止該回合的 CLI 行程群組；只在對話已存在時寫入內部取消標記，歷史訊息與壓縮摘要都不讀取它。尚未開始的排隊回合被取消時，不會因此建立新對話。同一回合尚未決定的核准，會與取消封鎖紀錄在同一交易內撤回（`decided_by = system:cancel:webchat_turn`）。封鎖紀錄從取消時間起固定保留 24 小時，不再依核准 TTL 延長，帶回合來源的核准也不再有 30 日 TTL 上限。由持有 gateway lock 的程序共用每小時維護迴圈清理，不依賴儀表板活動；每次最多刪除 1,000 筆；超過 100,000 筆時，也會由最舊開始逐出超過一小時的紀錄並記錄警告。未滿一小時的紀錄絕不逐出，因此筆數可能暫時超過上限。接受新回合時不做 migration 或清理。封鎖紀錄防止終止程序期間競爭插入的晚到核准，並阻擋競爭入列交辦的派送；透過 `setsid` 逃離行程群組的程序屬非沙箱邊界，不在此保證內。對話取消標記保留期限取 session 保留期限與 90 日的較短者，每個 session 最多 1,000 筆；永久刪除對話時一併移除。已完成的動作與已建立的任務不會回復。取消不會繞過資料外送防護：尚未送出或已確認結束的外送照常釋放保護；已送出但結果未確認，或 MCP 行程被停止而未能釋放的保護，仍按既有規則保留最多 6 小時。

取消也會停止同一 session／回合仍在交辦佇列等待的工作，`cancelled` 以 `delegations_cancelled` 回報筆數；交辦佇列清理失敗時回 `cancel_failed`。若還有符合來源的交辦正在執行，同一個 `type: error, code: cancelled` 訊框會再帶上 `downstream_running` 與一次性、不透明的 `downstream_ref`；沒有這類工作時，兩個欄位都省略。用戶端只收到數量，不會收到員工名稱、工作內容或訊息 id。

已登入的用戶端可接著送出 `{"type":"cancel_downstream","downstream_ref":"<識別值>","request_id":"<可省略的 id>"}`。閘道重新檢查目前憑證，在背景執行停止，最多等待 15 秒，以 `type: downstream_stopped` 回傳 `request_id`、`stopped` 與 `still_stopping`；仍在收尾的不算已停止。識別值綁定原使用者與操作身分，10 分鐘後失效；gateway 重啟或有界儲存空間逐出舊項目時也會遺失。未知、他人、過期及已使用的識別值一律回 `downstream_ref_unknown`，不停止工作。憑證查詢失敗回可重試的 `credential_check_unavailable`，憑證遭撤銷則拒絕。Widget 訪客不會收到詢問，也不能使用 `cancel_downstream`。若原回合是因憑證撤銷而取消，則直接要求停止可追溯的交辦，不再詢問。

不傳送訊框就讓執行中的交辦繼續，沒有「拒絕」訊框。既有取消封鎖有效期間，這些執行仍不能再次交辦或新增核准。停止只追蹤相同來源對話與回合，排除歸屬其他人的工作。已執行的外部動作無法追回；本回合建立的任務板任務、目標不會跟著停止；遺失來源資訊的執行也找不到。配額檢查尚未通過、尚未加入 FIFO 的回合不可取消，此時回 `turn_not_found`。[終端控制室](tui.md#聊天與輸入焦點)可在清單焦點回答這項詢問。

主機提供的核准來源若不完整或無效，會拒絕建立核准；只有完全未提供來源時才保留舊版無回合綁定的行為。透過環境變數繼承的核准來源尚未簽章。具有不受限 Bash 的員工可以偽造這些變數；Bash 守門只是減速帶，不能當作隔離。需要實際隔離時，應不授予 Bash 或使用任務沙箱。

關閉連線**不會取消**已接受的回合，排隊中的訊息也會繼續執行至完成。登入儀表板的使用者重新連線後可繼續自己的 session，或取消仍在執行的回合。Widget 訪客重新連線會取得新身分，無法繼續或取消前一條連線的回合；那些回合仍計入全域額度。儀表板會顯示排隊中的訊息與各則的取消按鈕，並提供停止目前前景回覆的按鈕；支援此協定的用戶端也可直接傳送 `cancel`。


## 整合 → Odoo → 連線設定

「允許連到內網的 Odoo」寫入 `[odoo] allow_private_network`（只有管理員能改，預設關閉；隨連線設定由 `odoo.configure` 一起儲存，「測試連線」用畫面上的開關值）。關閉時，Odoo 網址（全域或個別員工）必須是 HTTPS 且指向公開主機（只有 `localhost` 可用 `http://`）。開啟後允許 192.168.x.x、10.x.x.x 這類內網位址，HTTPS 或 HTTP 都可以；本機位址、link-local 與雲端 metadata 位址（169.254.169.254、`metadata.google.internal`）仍一律拒絕，連線會釘在解析時檢查過的位址上，也不走代理。升級後第一次開機時，若已設定的 Odoo 網址解析到內網位址，系統會自動把它打開（稽核事件 `odoo_allow_private_network_auto_enabled`），舊客戶不會斷線。下次連線時生效。

## 整合 → Odoo → 結構快照

「**重新掃描 Odoo 結構**」呼叫 `odoo.schema_scan`，只有管理員可用，RPC 也會檢查相同角色。請先儲存連線設定；掃描使用已存的全域連線及每位員工的有效設定，不使用表單尚未儲存的值。畫面顯示上次掃描時間、掃描時伺服器版本、模型／欄位數、是否截斷、最近失敗及差異摘要。版本不同時建議重掃。不修改 Odoo 資料、權限或共享 Wiki。 手動掃描（含失敗）每個已存 profile 每 60 秒最多嘗試一次，重啟不重設；提早重試會顯示還要等幾秒。 兩個 dashboard 動作（`odoo.schema_scan`、`odoo.discover_schema`）共用此限速與掃描鎖。Wiki 流程寫入前會驗證名稱、篩查標籤，明示外部中繼資料只能當作資料參考，並保留技術名稱、欄位類型與關聯。

重新掃描會涵蓋已儲存的全域連線，以及每位員工合併後的 `[odoo]` 設定與公司範圍。同一連線身分只掃描一次，同時最多掃描兩個連線；畫面逐一顯示各員工「已準備好」或失敗原因。不同 Odoo 使用者的快照各自隔離。兩個儀表板掃描動作共用持久保存的 60 秒手動冷卻時間。成功準備後，只有在所有有效身分都能確認時才清理過期快照資料；清理會持有目錄鎖再刪除閒置鎖檔，執行中的掃描與鎖檔都會保留。

持有執行個體鎖的 gateway 啟動後，每 30 分鐘檢查所有有效連線；快照缺少、不完整、伺服器版本不同、已安裝模組名稱／版本變更或缺少權限中繼資料時，會在背景掃描。掃描成功或明確失敗後才計入每小時一次的自動掃描額度，中途取消不占額度。MCP 對話程序不啟動掃描；準備期間可先用 `odoo_schema_fields` 查詢單一資料表。版本與模組清單都沒變的純欄位客製，仍需手動重新掃描；已連線員工可用 `odoo_connect` 更新即時欄位快取。

總覽不帶篩選時只列模型名稱與短標籤，上限 16 KiB；指定 `model` 或查詢只命中最多五個有權限的模型時才回傳欄位，上限 32 KiB。回應保留符合條件的模型總數及截斷標記。共享 Wiki 摘要上限 16 KiB；`odoo/schema-fields` 僅作為搜尋用的 `deep` 參考頁，上限 32 KiB，不會自動放入員工上下文。

## 整合 → Odoo → 員工權限

到員工編輯頁勾選可用資料表，並新增動作規則。沒有勾選資料表代表不增加資料表限制；沒有動作規則代表不增加動作限制。Odoo 自己的 ACL、功能模組開關與內建敏感資料表封鎖仍然有效。每條規則選擇一個資料表（或「所有資料表」）及動作：「查詢與讀取」同時儲存 `read`、`search`；「新增」、「修改」、「刪除」、「按鈕動作」、「其他方法」分別儲存 `create`、`write`、`unlink`、`action`、`execute`。通用 `odoo_execute` 呼叫的按鈕動作包含確認、驗證、封存等 `action_*`、`button_*`、`toggle_*` 方法；所有資料表用 `action`，指定資料表用 `action:sale.order`。其餘方法仍使用 `execute`。設定格式不變：所有資料表用單一動詞，指定資料表用 `verb:model`，例如 `read:hr.employee`、`search:hr.employee`。

`hr.employee` 等標示「敏感」的資料表含有敏感資料，選取時需要確認。在資料表清單勾選或在動作規則選取，確認後都會自動加入該員工的封鎖例外；移除最後一個使用處時，會一起移除例外。員工頁不再有獨立的解鎖欄位。`ir.model`、`ir.model.fields`、`ir.attachment` 即使確認後仍然唯讀。全域 Odoo 頁也改用敏感資料表核取清單與相同確認流程；它影響全域連線，員工覆寫的例外清單則會取代全域值。

資料表選項使用已存全域連線的 `odoo.schema_scan` 快照。管理員專用的 `odoo.permission_options` RPC 驗證連線後讀取既有快取（連線最多等 10 秒），回傳資料表名稱、標籤及快取的帳號權限；`odoo.config` 也會回傳後端維護的敏感與唯讀清單。開啟編輯頁會沿用快取；首次連線若沒有帳號權限資料，會排程背景掃描。尚未掃描或連線失敗時可按掃描按鈕，已設定的資料表與敏感資料表仍會保留在畫面上。若員工連到其他資料庫，也能保留全域掃描未列出的既有資料表名稱。

可用動作來自連線所用 Odoo 帳號本身的讀取、新增、修改與刪除權限，於連線或結構掃描時探測，並連同時間戳記快取。若在 Odoo 調整帳號權限，請按「重新掃描」。按鈕動作與其他方法都以修改權限作為可用提示，實際能執行哪些操作由 Odoo 判斷，資料列規則仍由 Odoo 檢查。沒有權限的動作無法勾選；無法確認的動作保留可選並顯示提示。已儲存但無權限的動作保留勾選與警告，可取消勾選移除。「所有資料表」不限制勾選，因各表實際權限不同；DuDuClaw 禁止讀取的資料表不會送出探測。 動作可用性使用已儲存的全域連線；若員工使用獨立連線、憑證或公司範圍，編輯器會顯示無法確認，不會套用其他帳號的拒絕結果。

舊規則依資料表分組。只有 `read` 或 `search` 的舊設定顯示「查詢與讀取／僅部分」，儲存時補成一對。既有 `action` 規則顯示為可編輯的「按鈕動作」。不認得的項目列在唯讀的「其他設定」，可逐項移除；未移除就原樣保留。伺服器只允許保留已存在的舊值，新增的不合法規則仍會拒絕。Odoo 總覽以「資料表：動作、動作」呈現每條規則。

`agents.update` 的 `odoo.allowed_actions` 接受 `activity:<model>`、`note:<model>`、`message:<model>`、`attach:<model>`。這四種操作都要指定完整資料表名稱；新增規則不能只寫動作名稱，也不能使用萬用字元。通用設定寫入若會放寬員工的 Odoo 權限，會拒絕並引導管理員前往該員工的編輯頁。

本人 Odoo 連線預設關閉；`[odoo] member_credentials` 只有明確設為 `true` 才算開放。關閉時不使用已存的本人憑證，本人金鑰呼叫會收到 `odoo_member_credentials_off`。分身或啟用 `act_as_requester` 的 AI 員工若沒有可用的自有憑證或獲准使用的公司憑證，員工身分路由也回傳此代碼，訊息為「公司尚未開放同仁連接自己的 Odoo 帳號，請洽管理員。」開關為 `true` 時，同樣缺少連線的情況回傳 `odoo_not_connected`。

## 整合 → Odoo → 網站線上客服

用自己的儲存按鈕透過 `odoo.livechat.set`（管理員）寫入 `[odoo_livechat]`。它和 `[odoo]` 分開，因為儲存 Odoo 連線設定時會整段改寫 `[odoo]`。機器人 API 金鑰加密存成 `bot_api_key_enc`，不會回傳；欄位留空表示不變。每次儲存與每次「交回 AI」都寫入稽核紀錄。詳見 [features/zh-TW/61-odoo-livechat.md](../../features/zh-TW/61-odoo-livechat.md)。

| 控制項 | 設定鍵 | 生效時機 |
|---|---|---|
| 啟用網站線上客服 | `enabled` | 幾秒內（每次輪詢都重讀設定；關閉時機器人在 Odoo 改為離線） |
| 機器人帳號／API 金鑰 | `bot_username`、`bot_api_key_enc` | 下一次輪詢（重新連線） |
| 預設 AI 員工、開場白、檢查間隔 | `default_agent`、`greeting`、`poll_interval_seconds`（2～60） | 下一次輪詢 |
| 服務的線上客服頻道 | `livechat_channel_ids` | 下一次輪詢 |
| 轉接真人 | `handoff_user_ids`、`handoff_keywords`、`handoff_message` | 下一次輪詢 |
| 分眾規則 | `[[odoo_livechat.audience_rules]]`（`name`、`agent`、`enabled`、`livechat_channel_ids`、`chatbot_script_ids`、`country_codes`、`langs`、`visitor`、`partner_tags`、`keywords`）；指定的 AI 員工必須存在，否則拒絕儲存 | 新對話（已分派的對話維持原本的 AI 員工） |

## 本地推理

存檔（`inference.update`，管理員）成功後 gateway 會重設推理引擎，下一則回覆就用新設定，不必重啟。

- 信心路由 (Router) → 進階：`[router] local_tools`、`ucci_fast_router`、`ucci_strong_router`、`ucci_observations`、`ucci_shadow_strong`、`ucci_shadow_max_inflight`（1 到 16）、`ucci_drop_stop_token`；`[generation] capture_logprobs`、`capture_top_logprobs`。
- llamafile 本機伺服器：`[llamafile] enabled`、`dir`、`default_file`、`host`、`port`、`gpu_layers`、`context_size`、`extra_args`。已知限制：在畫面上清空欄位不會刪除已存的值，要清除請用設定檔進階編輯。

## AI 員工編輯頁

這頁用 `agents.update` 寫入該員工的 `agent.toml`，只送出有改動的欄位，所以存檔不會再把心跳排程（`[heartbeat] cron`）清空。

### 技能內容預算

`[evolution] skill_budget_unlimited` 預設為 `false`，既有設定檔沒寫這個鍵時也一樣。管理員可在員工的「技能」設定開啟「技能內容不設上限」。開啟後，所有選中的 Layer 2（全文）及 Layer 1（摘要）都會帶入，不受 `skill_token_budget` 限制；分層選取規則不變。關閉時，`skill_token_budget` 預設 2500 tokens，0 代表不帶入 Layer 1／2 內容；Layer 0 技能名稱清單仍不設上限。選中卻因預算放不下的技能會集中列在一行「Skills omitted for length」提示中，最多列出 10 個名稱，其餘以「and N more」表示。舊的全文載入路徑上限改為 `max(10_000, skill_token_budget * 4)` bytes，至少保留原本的 10 KB；開啟不設上限則不裁減，裁減提示也會指向員工設定。每則回覆都會帶入所有選中的技能全文，token 費用與回應時間會增加，超過模型可接收的長度時回覆可能失敗。

| 分頁 → 區塊 | 設定鍵 |
|---|---|
| 預算 → 每日上限 | `[budget] daily_cap_cents` |
| 預算 → 費用資料讀不到時 | `[budget] when_unavailable`（`allow` / `deny`） |
| 技能 → 這位員工的技能（v1.76.0） | 不是設定鍵：開關存在 `<home>/skill_state/<agent_id>.json`（`skills.set_enabled`），移除的技能搬到 `<home>/skill_archive/<agent_id>/`（`skills.remove`／`skills.restore`）；需員工負責人或管理員。見[技能庫頁面](../../features/zh-TW/15-skill-lifecycle.md) |
| 工具與權限 → 需要把關的工具（一律等人核可、視為不可逆、先由判官判斷、需任務授權） | `[capabilities] approval_required_tools`、`irreversible_tools`、`maybe_irreversible_tools`、`scoped_tools` |
| 工具與權限 → 平行分支 | `[fork] enabled` |
| 工具與權限 → 出站內容防護 | `[guardrails] enabled`、`block_secrets`、`block_injection_echo`、`redact_pii`、`deny_phrases` |
| 工具與權限 → 權限 | `[permissions]` 四個旗標（見下方） |
| 腦袋與引擎 → 推理力度 | `[model] effort` |
| 腦袋與引擎 → AI 後端／備援後端 | `[runtime] provider`／`fallback`，新增 qwen、kimi、copilot、kiro、cursor、vibe、opencode |
| 腦袋與引擎 → 精簡啟動內容 | `[runtime] minimal_context` |
| 腦袋與引擎 → 單次執行時間上限 | `[runtime] timeout_secs`: 30 秒至全域最高上限；Claude 與其他執行環境皆適用。預設值與驗證方式見上方 v1.82.0 限制說明。 |
| 腦袋與引擎 → 輔助模型 | `[model] utility`：Codex 與 OpenAI 相容 API 留白時沿用主要模型；Claude 預設 `claude-haiku-4-5`；Grok 與通用 CLI 改用全域背景設定 |
| 腦袋與引擎 → 一員工四角色 | `[team] enabled`、`[team.roles.<角色>]` |
| 自動化 → 夜間整理 | `[night_engine] enabled` |
| 自動化 → 任務建議 → 在對話中主動建議建立任務 | `[goal_intent] enabled`：預設開啟，關閉後只停止這位員工的任務建議。開關顯示納入全域設定後這位員工目前是否啟用建議；儲存時寫入員工自己的值。`agent.toml` 中員工自己的值優先於 `config.toml` 的全域值；員工未設定時沿用全域值，兩者都未設定時為開啟。 |
| 整合 → 專屬通道（v1.76.0） | `[channels.telegram] bot_token_enc`、`[channels.googlechat] project_number`／`service_account_json_enc`，經 `agents.channels.*` 設定（管理員設定，負責人看得到狀態；見[專屬通道](per-employee-channels.md)） |
| 通道與整合 → 讓外部聯絡人用 @ 呼叫（v1.76） | `[channels] public_trigger`（只限管理員；見[用 @ 呼叫 AI 員工](../../features/zh-TW/62-calling-ai-staff.md)） |
| 自動化 → 記憶 → 決策延續、決定保留天數 | `[memory] decision_continuity`、`decision_ttl_days`（1 到 3650） |
| 進階 → 模型進階 → 進階鍵值 | 任意 `[區段] 鍵`，每列帶型別（字串、整數、小數、布林、字串陣列）；寫入前用完整的 `AgentConfig` 解析，失敗整筆拒絕。`agent`、`capabilities`、`container`、`permissions`、`channels`、`odoo`、`mcp`、`runtime`、`prompt`、`os_watch`、`budget` 區段不能在這裡改（v1.76.0：新增 `prompt`、`os_watch`、`budget`，裡面有只限管理員的設定，例如 `prompt.cli_bare_mode`，管理員改用設定檔進階編輯修改） |

**員工預算。** `[budget] daily_cap_cents` 與 `monthly_limit_cents` 分別比對最近 24 小時與 30 天的已記錄花費，`hard_stop = true` 時達上限就拒絕下一次模型呼叫；0 代表不限額，執行中的呼叫仍可能超過上限。檢查涵蓋 Claude 與其他員工後端、派工與排程、提醒、郵件、心跳、輔助工作及 CLI 分支／評測。短期員工的已記錄花費也算進父員工，先以千分之一美分加總，再換算美分。員工設定檔可讀時，`[budget] when_unavailable = "allow"`（未填時的預設值）會在費用資料庫或查詢讀不到時留下明確警告與稽核紀錄並繼續；設成 `"deny"` 則在模型呼叫前拒絕。設定檔本身讀不到或無法解析時，無法確認這項政策，一律拒絕。未知政策值按 `"deny"` 處理並警告。無法檢查會顯示自己的原因與稽核事件，不會說成「花費達上限」，也不會發出斷路器開關通知。預算拒絕不觸發帳號輪替或備援。沒有員工 id 的呼叫不適用此政策。 指定員工目錄的輔助呼叫，以有效設定的 `[agent].name` 檢查預算並記錄後續花費，即使呼叫端原本使用作業名稱。舊有只記在作業名稱下的費用，無法可靠回填到各員工。

單次執行時間上限與容器任務的逾時設定分開儲存。伺服器會拒絕非整數或超出 30 秒至全域最高上限的值；手動編輯檔案時，超出範圍的整數會調整到界線，型別錯誤則用預設值，兩者都會記錄警告。OpenAI 相容 API 員工需要在 `utility` 或 `preferred` 指定模型；Codex 可使用 CLI 預設模型；Grok 與通用 CLI 員工改用全域背景設定。輔助模型與 runtime 的廠商家族不符時，畫面會提醒對話壓縮、事實擷取等背景工作將失敗。

提高 `timeout_secs` 的實際上限需要管理員。員工擁有者可降低上限；清空設定會還原為全域預設（未設全域預設時所有執行環境都是 1800 秒；任何員工（包括 Claude）原本設定低於這個預設值時，清空就等於調高），若因此高於目前上限，同樣需要管理員。

Claude 輔助呼叫使用 CLI 可用憑證走輕量路徑，不進入帳號輪替；一般對話仍保留原有帳號輪替。

輔助呼叫（含分類與評審）使用專用執行模式。Claude 使用無工具、單回合的輕量路徑；OpenAI 相容 API 只送出一次不帶工具的請求，不進入工具迴圈。Codex 使用受限模式：唯讀沙箱、不注入平台 MCP 設定、每次建立只有擁有者能存取的空白暫存工作目錄、忽略使用者設定，且不保存工作階段。呼叫結束後刪除暫存目錄，包含錯誤與逾時；系統提示放進 prompt，不寫入 `AGENTS.md`。明確指定 Codex 的 judge 與團隊 verifier 也使用此模式。Grok 與通用 CLI 仍不支援輔助執行，員工背景工作改用全域輔助後端／模型（預設 Claude／`claude-haiku-4-5`），每個員工／後端組合記錄一次警告。全域後端必須是 Claude、Codex 或 OpenAI 相容 API；不支援的全域後端或明確指定會被拒絕。明確指定的 Codex 判官遭拒時直接使驗收失敗，不以預設判官重試；其他後端維持既有降級策略。Codex 可能保留內建讀取工具，剩餘風險見[安全防禦](../../features/zh-TW/05-security-defense.md)。

**只限管理員的欄位。** `[agent] reports_to`、`department`、`name`，整個 `[capabilities]`，`[container] sandbox_enabled`、`network_access`、`readonly_project`，`[permissions]` 的五個旗標（`can_modify_own_soul`、`can_create_agents`、`can_send_cross_agent`、`can_schedule_tasks`、`can_modify_own_skills`）與（v1.76.0）`[permissions] allowed_channels`，`[guardrails] enabled` 與 `block_secrets`，`[channels] public_trigger`（v1.76），以及（v1.76.0）各員工自己的 bot token `[channels.discord]`、`[channels.telegram]`、`[channels.slack]`、`[channels.googlechat]`、整個 `[odoo]`、`[runtime] provider` 與 `fallback`、`[prompt] cli_bare_mode`、整個 `[os_watch]`、`[model] account_pool`、設成或取消 `role = "main"`，還有放寬預算：調高 `monthly_limit_cents` 或 `daily_cap_cents`、拿掉上限（0 代表不限）、關閉 `hard_stop`、開啟技能內容不設上限（`[evolution] skill_budget_unlimited`），或把 `when_unavailable` 從 `deny` 改成 `allow`。員工的負責人仍可以新增或調低上限、打開 `hard_stop`、關閉技能內容不設上限。非管理員送出改動會被拒絕，管理員改動成功後寫稽核事件 `agent_authority_changed`，被拒絕的嘗試寫 `agent_authority_refused`。換模型會自動切換執行環境時，非管理員會看到說明。`org.toml` 只在 `reports_to` 或 `department` 真的變了才更新。`agents.inspect` 以 `admin_only_fields` 回傳對應的表單欄位，編輯頁對非管理員停用這些欄位。

**誰能存檔（v1.76.0，行為變更）。** `agents.update` 每次存檔都從帳號資料庫重新讀取呼叫者的角色與員工綁定，寫入前在檔案鎖內再讀一次。解除綁定、停用帳號或要求改密碼，在對方下一次存檔就生效，不用等登入過期。任何途徑寫 `agent.toml`（這頁、聊天裡的 `/model`、設定檔進階編輯、系統自動修改）都會保留註解與鍵的順序、留下版本（見[設定檔](#設定檔v1760)），並寫 `agent_file_changed`。存檔後無法重新載入員工清單時，訊息改為「已儲存，但暫時無法立即套用；請稍後重新整理，仍未生效請重新啟動服務」（系統沒有定期重新載入）。

**權限旗標開始生效（行為變更）。** `can_create_agents`、`can_send_cross_agent`、`can_modify_own_skills`、`can_schedule_tasks` 以前沒有任何讀取端。v1.68.0 起，寫成 `false` 的旗標會在 MCP 分派閘擋下對應工具（`create_agent`；`send_to_agent`、`spawn_agent`；`create_reminder`、帶 `schedule` 的 `tasks_create`；`skill_hub_install`、`shared_skill_adopt`、`skill_graduate`、`skill_from_recording`），沒寫或型別錯誤時放行。`can_create_agents` 例外：從 v1.81.0 起，沒寫這個鍵時只有 `main` 員工視為 `true`，其他員工視為 `false`；v1.68 的開機遷移不再替非 main 員工打開它；透過 MCP `create_agent` 建立的員工一律為 `false`（見[安全防線](../../features/zh-TW/05-security-defense.md)）。從 v1.82.0 起，這頁的開關顯示閘門實際套用的值（`agents.inspect` 的 `effective_permissions`，和 MCP 閘門用同一個讀取函式）：非 main 員工沒寫 `can_create_agents` 時顯示為關閉，`agent.toml` 讀不到、或舊版 gateway 沒有回傳 `effective_permissions` 時全部顯示為關閉（不沿用檔案內的值）。沒有動過的開關不會在儲存時送出，所以沒改動的表單不會改變任何權限。因為舊範本常把這些旗標寫成 `false`，gateway 升級後第一次開機會對每位員工做一次遷移：`[permissions]` 裡沒有 `permissions_enforced_since` 標記的檔案，四個旗標中的 `false` 一律改成 `true`，並加上 `permissions_enforced_since = "1.68.0"`，每次重設寫稽核事件 `permission_flags_reset`。之後在這頁或設定檔進階編輯寫入的 `false` 才算操作者的決定。臨時角色成員（`agents/.ephemeral/`）不在遷移範圍內，維持最小權限。

## 管理 → 成員：直屬主管與組織圖（企業版，1.76.0）

只限管理員。個人版沒有這一頁。

| 控制項 | 寫入 | 效果 |
|---|---|---|
| 新增／編輯成員 → 直屬主管 | `users.create`／`users.update` 的 `manager_user_id`（選「未指定」＝清除） | 存檔後下一則訊息與下一次 dashboard 操作就照新的主管關係判斷。下拉選單只列在職、角色是主管或管理員的人，不含本人和他底下的人；伺服器仍會再檢查一次，拒絕時以白話說明原因：會繞成一圈、超過 8 層、主管角色不足，或（把有部屬的人改成一般員工時）還有直屬部屬。 |
| 清單 → 角色欄 | — | 顯示「主管：○○」。 |
| 清單／組織圖 | — | 只改變顯示方式。組織圖依直屬主管畫出上下層，每個人旁邊列出他綁定的 AI 員工；沒有主管也沒有部屬的人放在「未指定主管」。離職的人不顯示，停權的人照常顯示並標示。點名字可以編輯。 |

主管能從部屬那裡拿到什麼，見[用 @ 呼叫 AI 員工](../../features/zh-TW/62-calling-ai-staff.md#主管叫得到團隊的員工)。

## 組織 → 我的團隊（企業版，1.76.0）

角色是主管或管理員的人才看得到（側欄「組織」）。頁面列出向你回報的人（往下最多 8 層，停權的人照列，離職的不列），以及透過每個人你叫得到的 AI 員工：

- 標籤「可交辦」或「只能對話」：部屬的綁定是 Owner 或 Operator 時，你拿到的是 Operator，可以交辦；是 Viewer 時只能對話。
- 「進行中 N 件」：指派給這位員工、還沒完成、取消或失敗的任務。
- **對話**：開啟 WebChat，輸入框先填好 `@名字 `。員工停用時不能按。
- **新對話**：取代原本的交辦按鈕，開啟新的網頁對話，不建立任務。

資料來自 RPC `users.my_team`，和每一次呼叫、交辦用的是同一套判斷，所以列出來的都叫得到。個人版與一般員工呼叫這個 RPC 會被拒絕。

## AI 員工 → 暫停／恢復

暫停或恢復員工（`agents.pause`／`agents.resume`，參數 `agent_id`）須同時具備 Manager 角色及該員工的直接 Operator 或 Owner 綁定；管理員維持完整存取權限。寫入前會從 `users.db` 重新讀取角色與綁定，缺少或找不到員工編號、權限資料無法讀取時一律拒絕。主管經由部屬取得的權限不包含這項操作。

## 員工頁 → 資料來源（v1.76.0）

綁定這位員工的人（檢視者以上）都看得到；新增與移除檔案需要這位員工的擁有者綁定或管理員身分（每次呼叫都重新從帳號資料庫讀取），而且還要是員工專用集合的編輯者或擁有者。

| 操作 | 寫入 | 生效 |
|---|---|---|
| 新增檔案（第一次）：敏感度、「也讓目前和這位員工一起工作的同事讀取」 | `knowledge.db` 裡新的集合 `<顯示名稱> 的資料`、它的授權，以及員工設定裡既有的 `[knowledge] collections` 清單 | 立即。授權：建立的人（擁有者）、這位員工（檢視者），勾選時再加上所有綁定這位員工的有效帳號（擁有者 → 擁有者，操作者／檢視者 → 檢視者）。 |
| 新增檔案 | 員工專用集合裡的一份來源 | 背景讀取；還有檔案在讀取時，清單每 3 秒更新。 |
| 移除（可勾選「也請這位員工忘記」） | 刪除來源；勾選時送出遺忘申請給管理員 | 立即查不到；遺忘申請要等核准。 |
| 在文件知識庫管理 | — | 打開這個集合（權限、試搜尋、存取紀錄、設定）。 |

封存或刪除員工時，專用集合一起封存（只有身為擁有者的同事保留存取）；恢復員工時，放回封存時移除的授權。第一次上傳也會把集合加進既有的 `[knowledge] collections` 清單，之後的上傳不再動這份清單。細節見[文件知識庫](../../features/zh-TW/63-knowledge-base.md#在儀表板操作)。

## 員工頁 → 連線（v1.76.0）

綁定這位員工的人（檢視者以上）都看得到它用哪個 Google 帳號、現在能不能用（`agents.google_identity_get`）。變更與「測試連線」只有管理員能做。

| 控制項 | 寫入 | 生效 |
|---|---|---|
| 變更 → 公司共用帳號／代表某位同事（網域委派）／不使用 | `agent.toml [google] identity` = `home`／`delegate:<email>`／`none`（`agents.google_identity_set`） | 下一次 Google 工具呼叫。`none` 會讓這位員工看不到 19 個 Google 工具（工具清單會變）。信箱必須在允許的網域內。 |
| 「萬一這位同事的帳號用不了，改用公司共用帳號」 | `[google] fallback = "home"`（不勾就不寫這個欄位） | 只涵蓋：還沒匯入金鑰、同事停權或離職、Google 拒絕或連不上。發問者沒有權限、設定錯誤、憑證保護的問題一律不改用。 |
| 測試連線 | 不寫入 | 替同事取權杖（先完整清單，再逐一服務），確認 Gmail 回報同一個信箱。不寄任何東西。 |

`[google] requesters`（預設 `bound_people`，另有 `owner_only`、`anyone`）這一頁還沒有控制項，用 `agents.google_identity_set`（`anyone` 要加 `confirm_anyone: true`）或設定檔進階編輯（管理員）設定。非管理員的擁有者改 `agent.toml` 時，`[google]` 只能改得更窄（改成 `none`、拿掉 `fallback`、收緊 `requesters`）。細節見[每位 AI 員工用不同的 Google 帳號](google-workspace.md#每位-ai-員工用不同的-google-帳號公司授權代表v1760)。

## 整合 → 工具伺服器：MCP API 金鑰（v1.82）

只有管理員。金鑰存在 `<home>/mcp_keys.db`，只保存每把金鑰的 SHA-256 指紋；完整金鑰只在建立後顯示一次。這一頁的任何操作都不會寫入 `config.toml`。下列每一項變更都會連同操作者記入安全稽核紀錄（`security_audit.jsonl`）；非管理員的嘗試被拒絕時也會記錄。

| 控制項 | 寫入 | 生效 |
|---|---|---|
| 建立金鑰：名稱、金鑰用途、用戶端 ID／AI 員工代號、環境、權限範圍、到期 | `mcp_keys.db` 新增一列（`mcp_keys.create`） | 立即。名稱必填、不可重複（不分大小寫），最多 60 個字元。**外部整合**（以用戶端 ID）：一律是外部金鑰（`is_external: false` 會被拒絕）；用戶端 ID 不能是 AI 員工的代號或名稱，也不能是系統保留名稱（`dashboard`、`cron`、`default`、`gateway-internal`……）；權限範圍只有伺服器列出可給外部金鑰的那幾項（`memory:read`、`memory:write`、`wiki:read`、`wiki:write`、`messaging:send`），其他範圍會被拒絕並註明是哪一項。**AI 員工自己的金鑰**（`agent_id`；RFC-21 的每位員工專用金鑰、v1.76 的 Google 專用金鑰）：代表該員工的內部金鑰，可帶 v1.81 對話框提供過的權限範圍，不能帶 `admin`；同仁的個人專屬員工只有擁有者，或重新驗證身分並留下稽核的管理員能建立（個人專屬員工屬於尚未提供的原生 Linux 員工隔離，目前的安裝沒有這類員工）。到期可選 30 天、90 天（預設）、365 天、自訂日期（到當天結束為止）或**不過期**。選不過期會顯示風險說明，必須勾選確認；稽核紀錄會記下誰在何時確認。 |
| 重新命名 | 該列名稱（`mcp_keys.rename`） | 立即。用這把金鑰同意過的 OAuth 連線不受影響。 |
| 變更到期日 | 該列到期日（`mcp_keys.set_expiry`） | 下一次呼叫。選項同建立時；延長已到期的金鑰會讓它恢復可用。到期通知會重新計算。 |
| 停用／啟用 | `disabled_at`／`disabled_by`（`mcp_keys.disable`／`mcp_keys.enable`） | 下一次呼叫，閘道與所有執行中的 `mcp-server`／`http-server` 都一樣（它們每次呼叫都重讀儲存區）。停用與到期的金鑰收到相同的「已到期或已停用」拒絕訊息。 |
| 刪除（需確認） | 將該列標為已刪除（`mcp_keys.delete`） | 下一次呼叫。該列從清單消失；指紋保留，所以舊的金鑰副本（例如還原的 `config.toml` 備份）永遠不會復活。 |
| 橫幅：7 天內到期的金鑰 | 無 | 列出到期日在 7 天內的使用中金鑰。有驗證過聊天通道的管理員也會在到期前 7 天與 1 天收到訊息。通知送到管理員（或排入勿擾時段佇列）才算完成；失敗會在之後以遞增間隔重試，每把金鑰每個門檻最多送達一次；金鑰已到期、已刪除或到期日已改時直接結束、不再發送。變更到期日、停用或刪除金鑰時，會在同一次變更裡關閉它尚未送出的通知（包括已被檢查認領、正要送出的那則）；每則通知送出前都會再核對金鑰 ID、到期日與版本號，所以不會發出舊日期的通知。 |
| 橫幅：檢查搬移過來的金鑰（一次性）→ 知道了 | `mcp_api_key_meta`（`mcp_keys.dismiss_migration_hint`，寫入稽核） | 升級把金鑰搬出 `config.toml` 後顯示。所有搬移過來的金鑰都改過到期日後也會自動消失。 |
| 橫幅：仍在 config.toml 等待搬移的金鑰 | 無 | 升級時記為「待搬移」但尚未搬完的項目（搬完前仍可使用）。請查看閘道紀錄，下次啟動會再試。 |
| 橫幅：被忽略的 config.toml 項目 | 無 | 金鑰儲存區不認得的 `[mcp_keys]` 項目（搬移完成後才加入的，或閘道從未記錄過的 `gateway-internal` 項目），只顯示提示。它們永遠不會通過驗證，請從 `config.toml` 刪除。 |

欄位：名稱（附 `ddc_<env>_…<末 4 碼>` 提示、用戶端 ID 與權限範圍，對外部金鑰永遠無效的已存範圍，例如搬移過來的金鑰上的 `odoo:read`，會加刪除線並列出）、建立者、建立時間、到期日、最後使用（記在 `<home>/mcp_keys_usage.db`，由 MCP 伺服器每把金鑰每分鐘最多寫一次，列出清單時讀取，只供顯示）、狀態（使用中／已停用／已到期）。

**從 v1.81 升級。** 閘道第一次啟動時，會在同一筆交易裡把 `config.toml` 中 `gateway-internal` 以外的每個 `[mcp_keys.<金鑰>]` 指紋記為「待搬移」，再逐一搬進 `mcp_keys.db`（只存指紋；原有的 `name` 或 `label` 欄位成為名稱，否則為 `migrated-<id>`；保留用戶端、外部旗標、權限範圍與建立時間）。到期時間就是 v1.81 開始拒絕它的那一刻（建立時間 + 31 天，以秒為單位），所以有效期間不變。寫好稽核紀錄後才從 `config.toml` 移除該項，檔案其餘內容保持原樣。搬移或稽核失敗的項目會留在 `config.toml`、維持「待搬移」並繼續可用，下次啟動再試。全部搬完後寫下「搬移完成」標記，從此非內部金鑰不再參考 `config.toml`。gateway-internal 金鑰仍留在 `config.toml`，但只接受閘道記錄在 `mcp_keys.db` 的那把。唯一的例外是 `mcp_keys.db` 還不存在的資料夾（從未啟動過 v1.82 閘道）：在閘道建立儲存區之前，`[mcp_keys]` 依 v1.81 規則驗證。若 `mcp_keys.db` 存在但無法讀取或結構不符，所有金鑰都會被拒絕，包括 gateway-internal 金鑰。

**降級。** 金鑰的搬移是單向的。v1.81 看不到 `mcp_keys.db`，降級後外部金鑰必須重新發行。請不要為此還原舊的 `config.toml`：那會讓已在 v1.82 刪除或停用的金鑰重新生效。

## 整合 → Google → 公司授權代表（v1.76.0）

只有管理員，兩個版本都有。

| 控制項 | 寫入 | 生效 |
|---|---|---|
| 匯入金鑰檔／換一個金鑰檔 | `<home>/protected/google-service-account.sealed`，用憑證保護金鑰封存（`google.delegation.import_key`） | 立即。「安全 → 憑證保護」還沒改放系統金鑰圈時會被拒。金鑰不會傳回瀏覽器；面板顯示服務帳號、用戶端 ID、權限清單與管理控制台路徑。 |
| 移除 | 刪除封存的金鑰（`google.delegation.remove_key`，要確認） | 所有代表同事的員工停止使用 Google（允許改用公司帳號的會改用）。 |
| 允許代表的網域 | `config.toml [integrations.google_identity] allowed_subject_domains`（`google.delegation.settings_set`） | 下一次呼叫。網域完全相同才算。空白時只允許 `[integrations.google_service_account] subject` 的網域，沒有就一律不行。 |
| （無控制項）`default_identity` | `[integrations.google_identity] default_identity` = `home`（預設）／`none` | 沒寫 `[google]` 的員工用什麼。 |

最下方列出每位代表同事的員工，以及目前不能用的原因。

## 系統設定 → 進階設定 → 文件知識庫搜尋

只限管理員（1.76.0 新增）。顯示文件知識庫目前是依語意搜尋還是只比對關鍵字；只比對關鍵字時會說明原因，並顯示已有向量的段落比例。

| 控制項 | 寫入 | 效果 |
|---|---|---|
| 計算方式：本機模型／OpenAI／Google Gemini／關閉 | `[knowledge.embedding] provider`（雲端另加 `cloud_model`、`cloud_account`） | 下一次搜尋生效。選雲端供應商會開啟對話框，寫明會收到段落的供應商與主機；勾選確認框之前，**改用 …** 按鈕維持停用，確認結果存成 `cloud_disclosure_ack`。去識別化沒有啟用時，對話框會提醒（此時什麼都不會送出）。改選其他方式會移除這份確認。 |
| 安裝（大小） | 下載到 `models/embedding/<model>/` 與 `lib/onnxruntime/` | 背景下載並顯示進度；按**取消**後再安裝，中斷的檔案會重新下載；完成後替每一段排入建立向量的工作。 |
| 重新檢查（離線安裝） | — | 先用發行金鑰驗證離線安裝包的簽章（`.tar` 加 `.tar.minisig`，不要解壓，放在 `models/embedding/`），通過才解開、逐檔比對雜湊值，再標示為已安裝。 |
| 改用這個模型 | `local_model` | 切換本機模型；背景會替每一段建立新模型的向量（前一個模型的向量會保留，但不會拿來比對）。 |
| 移除 | 刪除模型檔 | 搜尋改為只比對關鍵字並顯示原因；執行環境函式庫保留。 |
| 補齊尚未建立的向量 | — | 替所有還缺向量的來源排入處理。 |

詳見[文件知識庫](../../features/zh-TW/63-knowledge-base.md#向量模型)。

## 設定檔（v1.76.0）

RPC `agent_files.list / get / diff / history / save / rollback / withdraw / pending_get`；員工編輯頁的「行為界線」也走同一套（`contract.update`）。檔案：人格設定（`SOUL.md`）、自我介紹（`IDENTITY.md`）、服務對象（`USER.md`，key `user`，最多 4,000 個 Unicode 字元）、工作規則（`INSTRUCTIONS.md`）、行為界線（`CONTRACT.toml`）、基本設定（`agent.toml`，這裡只能看，機密遮蔽；要改請到編輯頁，管理員也可用設定檔進階編輯），以及這位員工自己的技能（`SKILLS/` 底下已經存在的 `.md`，檔案代號 `skill:<路徑>`，例如 `skill:quote/SKILL.md`）。技能在這裡只能修改，不能新增或刪除（新增請用自建技能流程），旁邊的程式檔不會被碰到；路徑每一層都必須是單一名稱、不能有 `..`、不能有看不見的字元（零寬、方向控制等）、最多四層；捷徑（symlink）與硬連結一律拒絕，存檔時在檔案鎖內確認資料夾沒有被換掉才寫入（鎖檔放在員工資料夾外）。其他寫技能檔的途徑（自建技能、員工自己的技能工具、技能畢業）不經過這裡，沒有版本紀錄，也不拿同一把鎖。上限：Markdown 與技能每檔 64 KB，`CONTRACT.toml` 32 KB，`must_not` 與 `must_always` 各最多 100 條、每條最多 500 字。

- **設定檔分頁：** 員工詳情頁的「設定檔」分頁（`/agents/<員工>/files`）。左邊是白話的檔案清單，小字灰色是實際檔名，標記「等待審核」「在系統外被改過」「你只能檢視」；右邊先以唯讀方式顯示，負責人與管理員按「編輯」後可以修改，下方顯示大小與上限，按鈕有「檢視差異」「儲存並檢查」「捨棄修改」。檢查結果用同一個確認對話框。存檔時若別人剛存過，會並排顯示你的內容與目前內容，可以「複製我的內容」再「重新載入」。「版本紀錄」（Operator 以上）列出時間、修改人與來源，可以檢視、和目前內容比較或還原。還沒存的修改在切換檔案、切換分頁或關閉頁面前會先詢問（從側邊欄等其他連結離開時目前不會詢問）。只能檢視的人會看到「你可以檢視；只有這位員工的負責人或管理員可以修改。」
- **工作規則與 AGENTS.md／Agent.md：** 清單與標題把「工作規則」寫成「工作規則（AGENTS.md／Agent.md）」，因為很多人用業界通用的名字找它；實際檔名仍是小字的 `INSTRUCTIONS.md`。匯入功能把 AGENTS.md、CLAUDE.md、GEMINI.md、Agent.md、copilot-instructions 的內容合併進這份檔案，每次對話都會交給員工，不論它用哪一種執行環境。新員工沒有這個檔案時，分頁顯示「建立工作規則」（只有負責人與管理員看得到按鈕），按下去帶出一段短範本，按「儲存並檢查」才會寫入，走的是同一條存檔、檢查與送審流程，沒有另開寫入路徑。
- **執行環境自動產生的檔案（唯讀）：** 分頁最下方收合的區塊，第一次展開才讀取，顯示建立員工時替它的執行環境產生的 `CLAUDE.md` 與 `AGENTS.md`（RPC `agent_files.runtime_files`，Viewer 以上；只列這兩個固定檔名，沿用員工資料夾的檢查，捷徑與非一般檔案一律不讀，每檔最多顯示 64 KB）。這裡不能修改，要改規則請改工作規則。
- **搜尋：** 命令面板（⌘K）輸入 `agent.md`、`agents.md`、`CLAUDE.md` 或「工作規則」，每位員工會有一列「<員工> · 設定檔」，直接開啟該員工的設定檔分頁。
- **誰能做什麼：** 綁定這位員工的人都能看檔案；Operator 以上能看版本與差異；員工的負責人與管理員能存檔。每次呼叫都重讀帳號資料庫，不看登入時的快照。審核只有管理員能決定。
- **每次存檔都檢查：** 先跑固定規則（大小、控制字元、嚴格解析 `CONTRACT.toml`、隱藏或看不見的內容、這次新增的文字或新的 `must_always` 裡的注入句型、像金鑰的文字、人格設定被刪掉大半、行為界線刪改 `must_not`／`must_always` 或調高／取消工具次數上限；技能另外檢查：開頭的 `---` 設定區要能照技能載入器的格式讀出，`name` 必須是單一名稱，技能掃描器在這次新增的行上找到的執行指令、外送資料、注入句型會升級為高風險（以實際新增的行判斷，同類的第二行照樣算新的），裸露的網址與提到行為界線禁止的事項只標為需要注意；原本就在檔案裡的高風險內容會列為「這個技能裡原本就有可疑內容」；技能在上次儲存後被系統外改過時整份重新檢查，並和上次在這裡存的版本比較），再請部署的輔助模型看一次差異（`[runtime] utility_provider`／`utility_model`，可用 `[agent_files] review_provider`／`review_model` 指定；費用記在部署的 `agent-file-review`，不扣員工預算）。模型只能讓結果更嚴。結果：`pass` 直接套用；`warn` 要寫理由（至少 4 個字）或送管理員審核；`block` 非管理員只能送審，管理員要寫理由並勾「我了解風險」才能套用（稽核記為 Critical）。檢查沒完成時（沒有輔助模型、逾時、回答無法使用、額度用完），或內容太長只檢查了一部分，結果至少是 `warn`（設 `[agent_files] on_analysis_failure = "block"` 則是 `block`），非管理員只能送管理員審核，管理員要勾「我了解風險」才能套用；不會默默放行，也不能關掉。每天的額度：整個部署 200 次、每人 40 次、每位員工 60 次（`review_daily_limit`、`review_daily_limit_per_user`、`review_daily_limit_per_agent`），另外每人每分鐘最多檢查 10 次（`checks_per_minute`）；同一份修改 15 分鐘內再檢查沿用上次結果。確認時不再跑一次模型；確認必須是同一人、同一檔、同一個起始版本與同樣內容，並在 15 分鐘內，固定規則用你現在的權限重跑（比檢查時嚴就要重新檢查），確認高風險的修改時會在檔案鎖內再確認一次你仍是管理員。在系統外被改過的 SOUL.md、IDENTITY.md、USER.md 或 INSTRUCTIONS.md 會整份重新檢查，並和上次核可的版本比較（原因「在系統外被改過」）。
- **存檔：** 在檔案鎖內比對編輯器讀到的雜湊（`base_hash`），期間被別人改過就當作衝突拒絕。新內容從員工的下一則對話開始生效，通道的下一則回覆會附一行提示。
- **版本：** 存在員工資料夾外的 `<home>/agent_file_history/<員工>/<檔案>/`（只有擁有者能讀），每檔預設保留 20 份（`[agent_files] history_keep`，5–100）。第一次修改也會留下修改前的內容。還原版本會跑同樣的檢查。刪除員工時版本整份移到 `agent_file_history/_trash/`，之後同一個代號的新員工從零開始。
- **核可基準：** 存 SOUL.md、IDENTITY.md、USER.md 或 INSTRUCTIONS.md 會更新核可指紋（INSTRUCTIONS.md 現在也有，heartbeat 以 `_instructions_integrity_drift` 回報）。在系統外被改過的檔案會標示出來，可以還原到上次核可版本，或檢查後接受目前內容（照原樣再存一次：整份重新檢查，至少要寫理由確認或送審，確認後不改寫檔案，只把目前內容記成一個版本並設為核可基準；沒有被改過的檔案照原樣存一次仍然是「沒有變動」）。員工改名會同步 SOUL.md／IDENTITY.md 裡的名字，原本核可的 SOUL 維持核可，原本已在系統外被改過的 SOUL 仍然標示。名字必須是純文字（1–64 字，不能換行、不能有看不見的字元或 `< > [ ] { }`、反引號），改名後的內容若被固定規則標出問題就不同步（列在 `identity_files_skipped`）。
- **送審：** 種類 `agent_file_change`，由目前仍是管理員的人在儀表板決定（開啟[在聊天軟體核准](#安全--在聊天軟體核准v186)後，完成本人連結的管理員也能按聊天卡片決定，預設要再確認一次），期限 3 天（逾期視為拒絕）。通道只收通知、沒有按鈕。提出的內容存在 `<home>/agent_file_pending/`，申請結束就刪除。核准時先套用；申請期間檔案被改過，申請會被拒絕，需要申請者重新送出。
- **稽核：** `agent_file_changed`、`agent_file_change_refused`、`agent_file_review_failed`、`agent_file_change_requested`（只記雜湊，不記內容）。

### 建立之後修改員工的人格設定（v1.82.0）

建立時給的人格設定（空白建立表單裡選填的「人格設定」、`agents.create` 的 `soul_md` 欄位，或板模的 SOUL.md）只是起點。從 v1.82.0 起，有給人格設定就一定會寫入，寫不進去就整個建立失敗，不會再被換成預設的一句話。之後要修改：

- **儀表板：** 員工頁 →「設定檔」→「人格設定（`SOUL.md`）」→「編輯」→「儲存並檢查」。
- **RPC：** 先呼叫 `agent_files.get {agent_id, file: "soul"}`，拿到目前的 `content` 與它的 `hash`；再呼叫 `agent_files.save {agent_id, file: "soul", content, base_hash: <剛才的 hash>}`。只有這位員工的負責人與管理員能存檔，AI 員工自己永遠不能改自己的 SOUL.md。
- **存檔會經過審查，不是直接套用。** 會跑上面「每次存檔都檢查」的流程，回應的 `status` 說明結果：`applied`（從員工的下一則對話開始生效）、`unchanged`、`needs_confirmation`（再送一次並帶 `action: "confirm"`、`review.analysis_id` 與至少 4 個字的 `reason`）、`blocked`（非管理員再送一次並帶 `action: "request_approval"`，會得到 `pending_approval` 與 `approval_id`，由管理員在儀表板決定；管理員要帶 `reason` 與 `acknowledge_risk: true` 才能確認）、`conflict`（別人先存了：重新 `get` 再改一次），或 `rejected`（被固定規則拒絕，請修改內容）。
- 每次套用的修改都會留下版本，可以用 `agent_files.history`／`agent_files.rollback` 還原先前的人格設定。

- **匯出設定檔：** Manager 與管理員可從有權檢視的員工頁選單選擇「匯出設定檔」，支援 DuDuClaw、OpenClaw、Hermes、AGENTS.md 與 Claude Code subagent。服務對象介紹預設不包含，要明確勾選。OpenClaw／Hermes 請逐一下載並放入同一個資料夾。秘密、通道、能力、權限、帳號池與記憶不會匯出。見 [Agent File 參考](../../spec/zh-TW/agent-file-spec.md)。
- **服務對象：** 使用相同的鎖定、版本與審查流程儲存。提示詞以 `<user_profile>` 資料區塊載入，明確註明不是指令，並經過與人格相同的輸入檢查。最多 4,000 個字，優先於一般 Markdown 的位元組上限。

## 排程交辦（v1.76.0）

可透過聊天交辦或 RPC 建立一次性或週期排程，管理員另可用自訂 cron。儀表板的建立表單已隱藏。設定當下不建立任務，時間到才重新確認建立者權限並交辦。

直接開啟 `/goals` 的「我交辦的 → 排程」可暫停、恢復與刪除，管理員可切換看所有人的排程。暫停或刪除先於任務落地，就不會建立該輪任務；已落地的任務需另外停止。恢復會重驗建立者權限與目前執行間隔限制。

管理員可在「設定 → 自動化 → 排程交辦限制」調整設定檔 `[goal_defaults] assign_schedule_max_active`，預設每人 20 個（0–200）；`assign_schedule_min_interval_minutes` 預設非管理員最短 60 分鐘，只能調高，既有排程下次執行也會檢查。詳見[排程交辦](../../features/zh-TW/67-assigning-tasks.md)。

## 系統 → 系統更新（v1.76.2）

這一頁照同一個順序更新整套安裝。桌面 App 連到不是自己啟動的 gateway 時（launchd／systemd／企業版 gateway，或遠端 gateway），頁面會列出兩個元件：gateway 的目前版本與要更新到的版本，桌面 App 的目前版本與已下載版本。一個按鈕先更新 gateway，等它重新上線，再更新 App。App 只會更新到 gateway 的版本；App 下載到較新的版本時會先等著，頁面會說明原因。App 自己帶 gateway sidecar 時，兩者照舊一起更新。

磁碟上已經有較新的 gateway binary 但還沒執行時（npm 安裝、手動換檔、更新後沒重新啟動），按鈕會顯示「重新啟動 gateway 套用 v…」，呼叫 `system.restart_pending_update`（管理員）。gateway 只有在磁碟版本確實不同於執行中版本時才接受；容器與桌面 sidecar 由各自的擁有者重新啟動，這裡會拒絕。重開桌面 App 不會重啟外部 gateway。

### macOS：DuDuClaw Gateway.app（v1.81.0）

macOS 上的 gateway 改為已簽章的 App「DuDuClaw Gateway.app」（識別碼 `ai.duduclaw.gateway`，社群版與企業版相同）。macOS 會在更新後保留 App 的資料夾、自動化與完整磁碟取用權限，只要授權一次，不必每次發版都重新授權。App 安裝只會從發行版中已簽章的 `duduclaw-darwin-<arch>.app.zip` 更新。換上新版前，gateway 會比對簽章是否來自 DuDuClaw 開發者、是否符合目前已安裝 App 的簽章，並確認 App 的識別碼、版本與版別都和簽章的發行版一致。新版以原子方式換上並先執行一次（`version`）。任何一項檢查沒通過就不更新，已安裝的 App 維持原樣或換回。

還在以單一執行檔（獨立安裝或 npm）執行的 gateway，可用三種方式移到 App：

- 開啟自動更新、由登入服務（launchd）啟動時，v1.81 第一次啟動會自動移轉一次。
- 這一頁的「移到 DuDuClaw Gateway.app」（`system.migrate_bundle`，管理員）。
- 在終端機執行 `duduclaw service migrate-bundle`，再執行 `duduclaw service restart`。

移轉會把 App 安裝到 `~/Applications/`（npm 安裝則放在 npm 平台套件內），並把原本的執行檔換成指向 App 的連結，現有指令照常可用。登入服務也會改為啟動 App，並從 App 重新啟動 gateway。之後 macOS 會針對新的 App 詢問一次資料夾存取權限，頁面會在移轉後提示一次。

## 管理 → 進階設定 → 授權：同步與 AI 員工名額（v1.84.0）

**重新整理。** 管理員按**重新整理**時，系統會向原廠取得目前的授權（RPC `license.sync`，限管理員），並在按鈕下方顯示結果：已更新、已是最新、授權已被撤銷、等待原廠核准換機、尚未安裝商用授權、這台主機上有授權檔但內容無法讀取（請重新匯入授權，或請管理員檢查該檔案）、目前連不上原廠，或這次同步沒有完成（最後兩種會自動再試）。兩次同步至少間隔 30 秒，儀表板與系統的自動檢查共用這個間隔；在間隔內按下會提示還要等幾秒。請求本身失敗時，頁面維持顯示目前的授權。主管按這個按鈕只會重新讀取畫面上的資料。

**名額。** 頁面顯示「AI 員工上限」（數字或「不限」）與「目前使用」（封存的員工也算在內）。無法確定數值時該列不顯示，頁面不會顯示估計的數字。能開啟這一頁的人（主管以上）都看得到名額資訊。

**AI 分身不佔名額。** 須為啟用成員本人擁有、經驗證的 Personal AI，且一人一分身；封存仍佔名額。`avatars_exempt` 與 `seats_used` 分開顯示。詳見[AI 分身與授權名額](user-management-and-first-login.md#ai-分身與授權名額)。

**需要重新啟動的提示。** 管理員按下「重新整理」後，若同步結果讓版本和服務啟動時不同，會出現黃色提示，說明要重新啟動服務才會完全套用新方案；AI 員工名額與到期日則立即生效。

**變更多久會生效。** 在同一個資料目錄執行 `duduclaw license activate`、`import`、`refresh` 或 `deactivate` 寫入的授權，執行中的服務約一分鐘內自動套用，不需重新啟動；`activate` 與 `refresh` 執行完會印出這句說明。服務也會定期詢問原廠授權是否有變動：啟動後 2 到 5 分鐘第一次，之後每 25 到 35 分鐘一次，只有原廠回報有變動時才下載並驗證新授權。原廠調整的內容（例如名額）因此約半小時內就會到達。原廠服務不支援這項檢查時，服務改為每天再確認一次，授權仍依方案原本的更新週期（最長 7 天）更新。只有持有執行個體鎖的那個閘道會做這項檢查，而且要已安裝授權。排程同步發現另一次同步剛失敗或連不上原廠時，約一小時後再試（55 到 65 分鐘）；它自己的請求失敗時，等到原本的更新週期。服務啟動時最多等授權檔 45 秒，超過就先當作讀不到授權啟動，等檔案可以讀取時再套用。無法解析的授權檔會在 15 分鐘後、檔案變動時與每次同步時重新讀取。同時最多兩個授權檔操作，其他操作會回報授權檔正被使用。

**授權檔。** `license.json` 可以是指向一般檔案的符號連結，例如掛載進來的機密檔。其他特殊檔案與超過 64 KiB 的檔案會被拒絕。服務或指令存入新授權時，會把連結換成一般檔案，不會透過連結寫入原本的檔案，也不會備份連結指向的檔案。原廠回應的大小上限是 256 KiB。

## 思考過程顯示

目前沒有專用控制項，請在下方的設定檔進階編輯修改。兩個檔案每輪都重新讀取，改完下一則回覆就生效。

| 檔案 | 設定鍵 | 值 |
|---|---|---|
| `config.toml` | `[thinking] display` | `summary`（預設：WebChat 顯示計時、token 與遮蔽後的思考文字）、`status`（只有計時與 token）、`off`（不送思考訊框；WebChat 自己的計時仍在） |
| `config.toml` | `[thinking] max_chars` | 每輪思考文字上限，預設 4000，限制在 200–20000 |
| `config.toml` | `[thinking] anthropic_display` | `summarized`（預設）或 `updates`（beta，只有部分 Claude 模型支援） |
| `agent.toml` | `[model] show_thinking` | `summary`／`status`／`off`；不設定就跟隨 `[thinking] display`。兩者取較嚴格的 |

`config.toml` 讀不到、解析失敗，或 `display` 值看不懂，都當成 `status`。思考文字只給登入 dashboard 的 WebChat 使用者，以及通訊軟體上 `[thinking] channel_audience` 允許的發話者（見「通道管理」段）。細節見[思考過程顯示](../../features/zh-TW/64-thinking-display.md)。

對於能看摘要的 Claude CLI 使用者，Claude Code ≥ 2.1.317（暫定門檻）或版本未知時，DuDuClaw 會加上 `--thinking-display summarized` 要求摘要；已知較舊的版本會略過。若 CLI 在輸出 stream-json 前因不認得這個選項而拒絕執行，會使用同一帳號、移除選項重試一次，不會觸發冷卻或輪替。Linux 受保護模式使用獨立的 root-owned 啟動計畫；本次變更不會透過該計畫要求摘要。

## 設定檔進階編輯

位置：系統設定 → 進階設定 → 設定檔進階編輯。只有管理員看得到，RPC 是 `config.raw.get` / `config.raw.set`。

- **可編輯的檔案**：系統設定（`config.toml`）、推理設定（`inference.toml`），以及每位 AI 員工的 `agent.toml`（必須是 `agents/` 底下的實際目錄，不接受符號連結）。
- **密鑰遮罩**：鍵名以 `_enc` 結尾、名為 `key` 或以 `_key` 結尾、或含 token、secret、password、passwd、api_key、apikey、widget_key、private_key、credential、service_account_json 的值，以及 `headers`、`otlp_headers`、`env` 表格裡的每個值、帶密碼的網址，都顯示成 `«set»`。存檔時原樣保留 `«set»` 就保留原值；原本沒有值卻寫 `«set»` 會被拒絕。`[mcp_keys]` 整段不顯示（v1.82 起這裡只剩閘道自己的內部金鑰；儀表板金鑰存在 `mcp_keys.db`）。
- **驗證**：先檢查 TOML 語法，錯誤會指出第幾行第幾欄；再用對應的型別（系統設定的各區段驗證、`InferenceConfig`、`AgentConfig`）檢查，失敗就不寫入。不能在這裡改員工的 `[agent] name`。
- **文件知識庫**：集合、文件、分享與存取紀錄在側邊欄「公司 → 文件知識庫」管理；`[knowledge]` 這些全域上限還沒有設定頁，它的各個鍵（`enabled`、`max_source_bytes`、`max_source_chars`、`max_sources_per_collection`、`max_collections`、`max_chunks_total`、`extract_timeout_secs`、`extract_memory_mb`、`access_log_retention_days`、`max_collection_bytes`、`max_total_bytes`，`extract_when_unavailable` = `refuse`／`run_unsandboxed`、`auto_retrieve`、`inject_budget_chars_max`）在這裡會檢查型別。`[knowledge.embedding]` 的各個鍵（`provider` = `local`／`openai`／`gemini`／`none`、`local_model`、`cloud_model`、`cloud_account`、`cloud_base_url`、`allow_private_endpoint`、`batch_size`、`threads`、`max_vector_rows`、`idle_unload_minutes`）也一樣；揭露確認紀錄 `cloud_disclosure_ack` 不能在這裡改（存檔會被拒絕），只能經由「文件知識庫搜尋」的揭露對話框寫入。員工的 `[knowledge] collections` 在「AI 員工 → 編輯設定 → 工具與權限 → 文件知識庫」設定（只能選已分享給它的集合），也可以直接改該員工的 `agent.toml`；回覆相關的 `auto_retrieve`、`answer_mode` = `assist`／`kb_only`、`top_k`、`inject_budget_chars` 也在那裡。詳見[文件知識庫](../../features/zh-TW/63-knowledge-base.md)。
- **衝突**：開啟時取得檔案內容的雜湊值，存檔時帶回。檔案在這段時間被改過就拒絕，請重新載入再改。
- **備份**：寫入前備份成 `<檔名>.bak-<Unix 時間>`（權限 0600），保留最近 5 份。
- **稽核**：每次寫入記 `config_raw_edited`。改到 `[delegation]`、`[acp]`，或員工的 `[agent]`、`[capabilities]`、`sandbox_enabled`、`network_access`、`can_modify_own_soul` 時等級為 Warning。
- **重啟清單**：存檔後列出需要重啟的部分。`config.toml` 的 `[gateway]`、`[server]`、`[telemetry]`、`[logging]`、`[channels]`、`[wiki]`、`[relay]`、`[decision]` 只在開機時讀；`general.name`、`rotation.health_check_interval_seconds`、`goal_loop.resume_on_restart`、`knowledge.max_source_bytes`（上傳路由的大小上限依它決定）也要重啟；日誌等級、常駐感知、去識別化能立即套用時就不列。`inference.toml` 存檔後一律立即重設推理引擎。員工檔案只有 `heartbeat.max_concurrent_runs` 需要重啟。

## 維修 SSH 儀表板（v1.75.0）

到「裝置 → 維修模式」，由管理員選期限與功能、重新輸入密碼，
再輸入 `MAINTENANCE`。勾選 SSH 還需要貼上一把技術人員的 OpenSSH
公開金鑰。畫面先檢查格式；誤貼私鑰會立即清空，不會送出。閘道與
裝置輔助程式仍會各自驗證。RSA 須為 3072–8192 位元。無法確認支援、
舊版或更新不完整的映像會停用 SSH 選項，診斷詳情仍可使用。
密碼連錯 5 次後，15 分鐘內不能開啟。

視窗開啟後會顯示 `ssh duduclaw-maint@duduclaw.local`、可用的私有
IPv4 位址、技術人員與本機指紋、到期時間、連線與登入失敗次數。
登入前請核對管理員推播中的兩個指紋；沒有推播通道時，到裝置本機
螢幕核對，無法只靠此儀表板確認裝置身分。已設定通道不代表推播
已送達。22 埠只接受私有／連結本機來源與 VPN CGNAT `100.64.0.0/10`，
不接受全域 IPv6；來源位址符合範圍不代表可信。維修選單可查指定
診斷資料、重啟本地模型或閘道；重啟閘道會關窗並中斷 SSH。

關閉未獲裝置確認時會持續顯示警告。展開「維修紀錄」可查最近的
視窗金鑰指紋與連線事件。畫面每 30 秒讀取一次狀態，到期或裝置
自行關閉可能要等下次讀取才顯示。完整 OS 映像、真實 SSH 與推播


## 安全 → 憑證保護（v1.76.0）

「安全」頁的「憑證保護」卡片（管理員，兩版都有）顯示一行：「憑證保護：檔案」
或「憑證保護：系統金鑰圈（…）」，下面說明代表什麼。它只管讓 AI 員工代表特定人
的憑證；不論卡片顯示什麼，其他設定都照舊運作。

- **改放系統金鑰圈**（`security.credential_protection_enable`）在 macOS 金鑰圈
  或 Windows 認證管理員建立保護金鑰。一般的 Docker 或 Linux 安裝顯示「檔案
  （此處無法使用個人帳號）」，沒有按鈕。
- **開啟憑證保護**：用 person-credentials 疊加設定啟動的 Docker 會顯示這個按鈕
  （見 [Docker 指南](docker.md#74-個人帳號person-credentials-疊加設定)）。金鑰是
  啟動時交給 gateway 的獨立根金鑰，那一行顯示「獨立金鑰（AI 員工讀不到）」。
  啟動檢查沒過時，卡片顯示「獨立金鑰無法使用」與原因（例如掛載了 Docker
  socket），不提供按鈕。持有這把金鑰期間，NER 去識別化、本機知識庫向量與
  Kokoro 語音會關閉。這裡的「換一把新金鑰」不會換掉根金鑰，換根金鑰見 Docker 指南。
- **需要重新授權**：macOS 升級後或金鑰圈鎖著時出現。在那台 Mac 的終端機執行
  `duduclaw credentials authorize`，允許一次對話框即可。
- **保護金鑰不見了／被更換／設定錯誤**：個人帳號停用。按**重新啟用**
  （`reset: true`）會產生新金鑰，已保存的個人憑證作廢，大家要重新連結。
- **換一把新金鑰**（同樣是 `reset: true`）在一切正常時也提供，用於懷疑金鑰和記錄
  一起被換掉的情況，效果和重新啟用相同。macOS 執行檔沒開 hardened runtime 時，那一行
  會顯示「同一個帳號的程式讀得到」，因為注入 DuDuClaw 的程式碼讀得到金鑰。
- **停用**（`security.credential_protection_disable`，`confirm: true`，需輸入
  確認文字）刪除金鑰，已保存的個人憑證作廢。

[原生 Linux 受保護服務](linux-protected-service.md#容器引擎介面暴露後的恢復)的卡片也會顯示最近的根金鑰撤銷、UTC 時間與具體的引擎 socket 診斷。介面暴露期間個人帳號暫停；預設每隔 60 秒檢查，連續通過三次後正常關機，再由 root 啟動器重新交接金鑰，每個滾動小時最多四次恢復重啟。狀態檔讀寫失敗會阻止自動恢復。本次沒有新增儀表板開關；要維持人工重啟方式，請在 `config.toml` 設定 `[credential_protection] auto_recover = false`。

終端機用 `duduclaw credentials status`（腳本可加 `--json`）看同樣的狀態。細節見
[安全防護](../../features/zh-TW/05-security-defense.md#指定人的憑證放系統金鑰圈v1760)。

直接綁定歷史隱私：`[people] bound_history_privacy = true` 預設開啟，缺值或格式錯誤也維持限制。管理員可在進階編輯器明確設 `false` 過渡，恢復先前 Viewer／Operator 的廣泛歷史讀取。Owner／Admin 及聊天／呼叫權限不變；搜尋、匯出、附件與 NER 限制見功能 68。

## 安全 → 資料外送防護（v1.77.0）

安全頁可把 `config.toml [security] egress_guard` 設成四種值：**關閉**（`off`）、**僅記錄**（`shadow`，預設）、**先詢問**（`ask`）、**直接阻擋**（`block`）。存檔沿用既有加鎖的 `system.update_config` 寫入；每次呼叫時由防護讀取設定。員工的 `agent.toml [capabilities] egress_guard` 只能更嚴格（`off < shadow < ask < block`）。沒有 `config.toml` 時採用預設的僅記錄；設定無效或讀不到時，該次呼叫會被阻擋。

AI 員工在同一回合成功讀過私人資料後，之後的外送呼叫會先經過防護。僅記錄會在稽核寫下 `would_ask` 與讀過的工具，照常執行；先詢問會開出一次性的核准單，列出目的地、完整內容、讀過的工具與到期時間，由目前具 Admin 權限的儀表板帳號核准；符合下方資格的 `mail_send` 交辦人也僅可在一對一對話或已登入的儀表板 WebChat 確認；直接阻擋則拒絕。涵蓋平台 MCP 呼叫與第三方 MCP 代理，不涵蓋 Claude CLI 內建工具與其他 runtime 的原生工具；以回合為單位追蹤。詳見[資料外送防護](../../features/zh-TW/69-egress-guard.md)。

設定下方的僅 Admin 可讀觀察報表，可選最近 7 或 30 天，查看去重後的預估核准單數、員工／工具／來源／日期分類，以及 CLI 內建工具與 MCP 入口的數量。原本會拒絕的紀錄不增加預估開單數；沒有觀察紀錄或收集失敗不代表安全。`duduclaw doctor` 可看租約健康；停止所有 gateway 與外送動作後，可用 `duduclaw egress-leases list` 取得確認 token，再用 `clear` 離線復原。完整步驟見資料外送防護的復原章節。

## 安全 → 寄信交辦人核准

**讓寄信交辦人在對話中確認** 透過限 Admin 的鎖定寫入流程 `system.update_config` 保存 `config.toml [security] mail_requester_approval`。只接受布林值，預設 `true`；檔案或鍵不存在時使用預設。設定無法讀取、格式錯誤、值無效或設為 `false` 時，恢復僅儀表板 Admin 核准。

開啟時，只有 gateway 證實為發起本回合、已驗證的公司帳號，且目前仍有該 AI 員工 Operator 操作權限的人，僅可在一對一對話或已登入的儀表板 WebChat 確認等待核准的 `mail_send`。卡片顯示完整收件人、主旨、內文摘要及私人資料讀取狀態。群組其他人、外部或未驗證使用者、自動回合都不能決定；儀表板 Admin 仍可決定。其他外送工具維持原規則，參數綁定、單次使用、執行前重驗與逾期拒絕均保留。詳見[完整規則](../../features/zh-TW/05-security-defense.md#寄信由交辦人在原對話確認)。群組對話與未知聊天類型仍須儀表板 Admin 核准，公開 WebChat 小工具訪客不適用。不符資格的通道通知不含收件人、主旨或內文，完整內容只留在儀表板。

本人確認卡只會送到你完成本人握手證明的 Telegram 或 Google Chat 私訊，並使用證明所記錄的 bot／app。群組只收到前往私訊或網頁的提示。沒有本人證明或送達失敗不會授權；失敗會記錄在活動與安全稽核中。可在原始私訊卡按「送出／取消」（028-P18）。轉傳、其他帳號、過期卡與重複決定都會被拒絕；內容改變要重新確認新卡。「我改一下」目前只顯示回覆提示，修改意見處理留給 P19，現階段請到網頁提交修改。成員不因此取得 RM-143 管理員核准權限。

## 安全 → 在聊天軟體核准（v1.86）

在「安全設定 → 在聊天軟體核准」設定 Telegram 與 Google Chat。各類別預設全勾選再次確認，取消勾選須確認風險；卡片有效時間為 1–720 小時。個人版只供檢視。管理員在「我的連線 → 聊天軟體連結」用一次性代碼完成本人連結；「撤銷本人證明」只清除本人證明。「成員」的聊天身分標示「本人確認／管理員代填」。聊天卡片連到 `/approvals/confirm`，需要時先登入，再輸入密碼與驗證器代碼核准；拒絕不需密碼。已處理的收件匣卡片會顯示「決定者」與決定時間。

預設關閉，只限管理員。這一段只能透過專用的設定呼叫寫入；設定檔進階編輯與一般設定寫入都會拒絕任何對 `[approval.chat_admin]` 的修改，所以不經風險畫面無法開啟。開啟只需要確認風險（「我了解」），不用輸入密碼。完整規則見[安全防護](../../features/zh-TW/05-security-defense.md#在聊天軟體核准v186)。

| 設定 | `config.toml [approval.chat_admin]` | 說明 |
|---|---|---|
| 在聊天軟體核准 | `enabled`（預設 `false`）與 `enabled_ack = { by, at }` | `enabled_ack` 由設定呼叫寫入，記錄確認風險的管理員；缺少或該使用者已不是有效管理員時，功能視為關閉 |
| 通道 | `channels`（預設 `["telegram", "googlechat"]`） | 本版只開放 Telegram 與 Google Chat；其他值會被忽略並警告 |
| 需要再確認的類別 | `step_up_exempt_kinds`（預設空白＝所有 T2 類別都要） | 每一項是要免除的 T2 類別；免除時要逐類確認風險並留下稽核，恢復也會稽核 |
| 再確認方式 | `step_up_methods`（預設 `["web"]`；可加 `"dm_totp"`） | web＝回儀表板的一次性連結，輸入密碼與驗證器 App 的驗證碼；`dm_totp`＝在 Telegram 私訊輸入 6 位數驗證碼（Google Chat 不提供；含驗證碼的訊息會被刪除） |
| 卡片有效時數 | `card_valid_hours`（預設 `168`，1～720） | 不會超過審批本身的期限 |

讀取或解析失敗、未知的鍵或值，功能一律視為關閉；畫面會把所有 T2 類別顯示為需要再確認，並在修好設定檔前拒絕儲存。每次修改都寫入設定變更紀錄與稽核 `approval_chat_admin_settings_changed`。這一段也會列出尚未完成本人連結的管理員，以及確認連結能不能用（需要對外的 https 網址）。

**我的連線 → 聊天軟體連結。** 成員自助連結預設關閉，由管理員在此卡片確認帳號遭接管的風險後開啟，變更會留稽核。強制 MFA 時須先設定因素。關閉開關會作廢成員未完成的代碼，但仍可查看及撤銷已有的本人證明。連結不會授予管理員核准權。 產生代碼後，在 10 分鐘內到列出的機器人或 Chat app 私訊貼上，再回到這裡按「是我」。管理員代填的綁定在成員頁會標示「尚未本人確認」。「撤銷本人證明」只清除本人證明。

`approvals.list {status?, limit?, agent_id?, action_kind?}` 接受 `status: "pending"`（預設）或 `"decided"`。已處理紀錄只開放給目前仍有權限的管理員，預設 50 筆，由新到舊排列。`limit` 須為 1～100；待處理清單未帶此欄位時不限制筆數。`approvals.list` 與 `approvals.get {id}` 的可見紀錄增加 `decided_at` 與 `execution_result`。管理員 AI 設定卡的執行結果為 `{outcome, reason, completed, not_executed, message, items:[{seq,result,error}]}`，`outcome` 為 `complete`、`partial` 或 `voided`。其他類別為 `null`；受限卡片也可能只回傳 `null`。

`approvals.chat_admin.get {}` 的 `kinds[]` 包含 `admin_ai_settings`，`label` 提供 `zh-TW`、`en`、`ja` 三語名稱；`impact` 說明一次變更多位 AI 員工設定會影響之後的行為，目前是繁中單一字串。

`POST /api/me/approvals/step-up` 成功時回傳 `{status:"done", decision:"approve"|"reject", decided_by_display:string|null}`。原本的 `decided_by` 已移除，畫面請顯示 `decided_by_display`。

## 完成說法檢查（只能在設定檔進階編輯修改）

`config.toml [action_claims] mode` 沒有設定頁開關，由管理員在「系統設定 → 進階設定 → 設定檔進階編輯」修改。可用值：`"notice"`（預設）或 `"shadow"`。檔案、區段或鍵不存在時使用預設；編輯器會拒絕其他值，手動寫入的未知值一律當成 `"shadow"`，並在 gateway 日誌記一次警告。每次回覆都會重新讀取，不需要重新啟動。

- `notice`：聊天回覆說已寄信、已建立行事曆活動或任務、已寫入試算表或 Google 文件，但這段對話查不到對應的成功紀錄時，回覆最後會加一段簡短提醒。只有公司內部人員看得到（在 WebChat 已登入的儀表板帳號，以及通訊軟體一對一對話中、已驗證身分且是管理員或綁定此員工帳號的人）；訪客、群組與未驗證的傳訊者收到的回覆不變。
- `shadow`：只記錄，不改動回覆。

兩種模式都會把每筆沒有成功紀錄的說法寫入 gateway 日誌與安全稽核日誌。詳見[完成說法檢查](../../features/zh-TW/78-action-claim-check.md)。

## 安全 → 資料刪除收據

斷開通道、Google 帳戶、資料庫來源或 Remote MCP 時，會自動準備記憶刪除申請。「已斷開」與「記憶已刪除」是兩個不同的結果。

1. 在對應設定頁斷開服務。批次建立後，回應會提供「查看審批」。若 `[memory] forget_source` 已關閉，或設定無法讀取，就不建立計畫；規劃失敗也會另外回報。
2. 管理員到收件匣開啟卡片，查看每位 AI 員工的筆數。批次七天後到期；執行前刪除範圍擴大，需要重新核准，範圍縮小可繼續。
3. 核准結果存妥後，gateway 建立持久的背景工作，重試未完成步驟，重啟後也會繼續。刪除或必要後續步驟尚未完成時，不會產生收據。
4. 開啟**系統 → 安全 → 資料刪除收據**，展開連線並按「下載 JSON」。可重新整理查看新完成的工作。筆數分開列出已刪記憶、關鍵事實、封存副本、無法歸屬，以及保留的系統紀錄。

Google 個人連線依實際使用憑證的使用者歸屬，收據則按 AI 員工列出刪除筆數。沒有連線標記的舊記憶無法事後確定歸屬。對話原文、`tool_calls.jsonl`、wiki、備份不在此次刪除範圍。Remote MCP 原有 `forget` 選項是刪除已儲存的連線紀錄；獨立的 `forget_memories` 選項控制記憶申請，預設啟用。

非 Google 的 OAuth 撤銷目前沒有連線歸屬，會回報略過記憶刪除。清除 Google 設定的憑證路徑，不會同時撤銷另一份獨立儲存的 OAuth 授權；請用該授權自己的斷開操作處理。

連線來源標記會保留來源與角色；單純佐證不會取得刪除所有權。另一個仍連線的來源也提供過同一筆記憶時，該記憶會保留，計畫、管理員核准卡與收據以 `retained_shared` 逐員工列出數量。只有全部擁有來源的連線都已斷開，且沒有其他仍有效的直接來源，才會刪除；因此第二個連線斷開時，才可能選入先前保留的共享記憶。歸屬不明的記憶（包含無法還原角色的舊標記）保留並計入無法歸屬。衍生記憶也逐筆檢查來源。規劃與套用前會重新核對連線狀態；透過平台重新連線時，會先撤銷舊的斷線證據再發布連線。

核准會綁定排序後的孤兒實體向量識別值，不只綁定數量；即使數量相同，替換成其他實體也必須重新核准。未完成工作會持久保存嘗試次數與下次執行時間，以 60／120／240／480 秒退避，並公平選取已到期工作。連續五次失敗或執行中斷後會隔離；管理員可在「資料刪除收據」查看不含記憶內容的失敗原因並按「重試」。重試沿用既有核准並重查範圍，擴大時仍須重新核准。


## 對話憑證

Admin 可在「系統 → 安全 → 憑證稽核」查看中繼資料、篩選、編輯服務、標記誤判，以及匯出有稽核紀錄的本頁 CSV。旁邊的清冊以唯讀方式列出系統設定憑證。透過 `system.update_config` 的 `security.chat_credentials` 或設定編輯器設定 `[security] chat_credentials = "audit" | "mask"`。預設 `audit`；未知值視為 `mask`。稽核模式保留對話原文；遮罩模式只改新進站訊息中偵測到的值，不改舊紀錄。兩種模式都遮罩衍生儲存中偵測到的值。偵測限制與登錄配額見[憑證稽核](../../features/zh-TW/70-credential-audit.md)。服務名稱與備註不可填入真正的憑證。

## 管理 → 整合 → Google 設定

管理員可在 `/manage/integrations?tab=google` 開啟可續接的設定精靈，依情況選公司委派、Internal OAuth、Apps Script 或個人 External OAuth。進階表單仍可使用。替換生效路徑前須確認；OAuth 權杖保留到明確中斷連線。測試逐項回報服務結果，Sheets、Docs 僅檢查權限時標記未驗證。主控台步驟、遠端轉送與 Testing 到期見[連接 Google](google-setup.md)。

`google.identity.test` 的雲端硬碟寫入檢查，會用公司 OAuth 連線另行取得的寫入憑證。管理員必須先完成公司雲端硬碟寫入授權，只有一般公司 OAuth 連線還不夠。Apps Script 仍不支援這項寫入檢查。

## 收件匣與工作時間軸

收件匣的「待處理」只列出還需要你處理的事，先排快到期的項目，再排高風險、員工提問與等你決定的任務、預算通知。「等太久」列出已等超過一天的待處理事項。點選或用鍵盤才會開啟並標記已讀，滑鼠移過不會切換內容。核准、安裝申請與等你決定的任務，必須先處理才能封存；其他項目可在任何分頁封存，包含沒完成的工作。在收件匣頁面按 ⌘Z 或 Ctrl+Z 復原封存，輸入文字時保留原本的復原功能；U 標記未讀。處理後會顯示結果，不再顯示同意、拒絕按鈕；電腦與手機的決策按鈕都固定在詳情底部。清單與詳情在畫面可用高度內各自捲動，選另一項時從詳情頂端開始。首頁沿用收件匣的急迫排序，包含核准期限與風險。側邊欄、手機鈴鐺、收件匣標題與首頁共用待辦數，排除已處理與已封存的項目；沒有待辦時仍可點手機鈴鐺。員工提問目前只檢查前 12 位員工，頁面會提示涵蓋範圍與載入失敗。

工作時間軸回答「這段時間誰完成了什麼、誰卡住、哪件在等我」。點選「完成、進行中、等你決定、沒做完」可篩選下方員工卡片。等你決定的員工排最前，其中距上次更新最久的先列出，再來是沒做完、進行中與沒有工作紀錄的員工。等待時間標示為「已等 N 天（距上次更新）」。點任務名稱就能查看任務；距上次更新的時間可用來判斷是否等太久，但不代表精準的狀態開始時間。「查看時間分布」預設收合，顏色與不同形狀共同代表狀態，長條表示任務開啟多久，不代表實際工作時數。任務長條可用鍵盤或觸控開啟。

## 雙因素驗證強制設定

```toml
[auth]
mfa_enforced = true
```

新的團隊安裝預設強制 MFA；既有安裝保留目前政策，尚無 MFA 政策紀錄的舊版也不會自動開啟。Admin 可在儀表板「使用者 → 雙因素登入管理」的專用開關啟用或停用強制。新團隊的第一位 Admin 以密碼登入後，可透過「第一位管理員首次設定」在儀表板完成驗證器、通行金鑰或 Email 註冊（Email 需要 SMTP 或授權代寄），**不論從哪台電腦開啟儀表板，都一定需要一次性首次設定碼**。請在主機取得設定碼：在執行 DuDuClaw 的電腦上開啟終端機，執行 `duduclaw ops users mfa-setup-code`（Docker 請在容器內執行，例如 `docker exec -it <容器> duduclaw ops users mfa-setup-code`）。這個指令只把設定碼印到互動式終端機；輸出被導向檔案或管線、或在 AI 工作階段中執行時會拒絕。閘道本身從不顯示或記錄設定碼：啟動時只在紀錄寫一行「第一位管理員首次設定等待中」與要執行的指令，所以設定碼不會出現在 journald 或 `docker logs`。設定碼 30 分鐘內有效、只能使用一次，產生新的一組會讓舊的失效，不需要另一位 Admin 核發註冊碼。沒有「我在這台電腦上」的捷徑：同一台主機上的反向代理會讓每個連線看起來都來自本機，連線來源證明不了任何事。這個首次設定只提供給第一位（bootstrap owner）Admin，只在強制驗證開啟、尚無任何管理員設定任何驗證方式時有效，而且**每套安裝只能用一次**：一旦有管理員有了驗證方式就永久關閉（尚未使用的設定碼同時作廢），之後即使移除該驗證方式、降級、停用或刪除管理員也不會重新開放，主機指令也會拒絕再核發設定碼。之後若管理員遺失兩步驟驗證，請在主機執行 `duduclaw ops users mfa-reset <email>`。以上都無法使用時，仍可由主機操作員執行 `duduclaw ops users mfa-enrollment-code <email> <challenge_ref>` 核發註冊碼。既有未強制的安裝可繼續自願註冊，開啟前請查看 `mfa.overview`、確認通道送達並測試主機救援。兩種 dashboard 設定寫入都要求目前有效的 Admin。註冊及後續憑證變更透過帳號 epoch 作廢舊 JWT；單純切換強制則讓既有 access token 自然到期，拒絕未註冊者 refresh。強制時拒絕舊共用 token WebSocket 登入。

設定使用啟動時載入的記憶體快照；dashboard 寫入後更新，外部檔案每 30 秒重載。失敗時警告並保留最後有效值，任何版本從未載入有效值都拒絕；啟動時既有政策資料庫無法讀取或已損壞也會拒絕。缺少 `[auth]` 表格或設定鍵時保留資料庫中的政策；新團隊初始化會在設定檔及帳號資料庫明確記錄 true。所有版本都依儲存的政策強制驗證，授權過期、驗證失敗回退或指定 Personal 啟動都不會停用；只有 Admin 主動關閉才取消強制。沒有政策資料庫的全新 Personal 安裝仍預設不強制；本機自動登入不能略過已啟用的強制驗證。Personal 同樣可使用主機救援。證明欄位、工作階段綁定及 `duduclaw ops users mfa-reset`／`mfa-enrollment-code` 主機救援見[安全防禦](../../features/zh-TW/05-security-defense.md)。金鑰輪替不在本階段範圍。

啟用前請從 `mfa.overview` 檢查通道綁定時間；只有早於強制啟用的已驗證綁定可作註冊證明。持有密碼者在強制前植入的綁定仍無法辨識。請將回傳的 12 字元 `challenge_ref` 讀給另一位 Admin，以 `users.mfa_enrollment_code {user_id,challenge_ref}`，或主機 `duduclaw ops users mfa-enrollment-code <email> <challenge_ref>` 核發該次註冊碼。重載失敗會在 `mfa.overview.policy` 及 `system.status.mfa_policy` 顯示；最後有效值為 false 就保持 false。兩個設定寫入路徑都在寫入鎖內重查 Admin。CLI 匯入也會在搬移資料前檢查目前資料庫政策；團隊匯入若包含 users.db 或其 SQLite 附屬檔，設定檔須明確保留目前的 mfa_enforced 值，避免備份中的資料庫改變強制設定。

CLI 家目錄匯入以同一份私有快照檢查並解壓縮，壓縮備份上限為 8 GiB。兩階段皆沿用備份還原的預設上限：最多 200,000 個 tar 項目、單項 2 GiB、解壓總量 8 GiB。先檢查原始標頭，再讓 tar 解析 GNU／PAX 中繼資料；中繼資料單項限 1 MiB，大小檢查包含 PAX 覆寫的實際值。第三方 PAX 備份若因大小覆寫而無法逐一讀取原始標頭，可能被拒絕；本程式匯出的 GNU 長路徑仍可匯入。路徑元件去除尾端點與空白，先做 NFC 正規化，再以大寫轉小寫的鍵值比對。不採 NFKC，因此全形 `ｃｏｎｆｉｇ.toml` 不視為 `config.toml` 的別名。所有平台皆拒絕受保護檔名別名（如 `Config.toml.`）與重複目的地；只有 Windows 拒絕冒號（含 NTFS 替代資料串流）、DOS 保留名稱與 `CONFIG~1.TOM` 等可能的 8.3 短檔名。Unix 合法的 `aux`、`notes/2026-11-04T07:00` 可匯出再匯入；所有平台仍拒絕反斜線與非一般路徑元件。`--force` 搬動原本的員工資料夾前，會先完成拒絕條件檢查與必要的強制設定持久寫入，發布失敗時 `agents/` 保持原位。目前強制雙因素驗證且替換帳號資料庫或 SQLite 附屬檔時，略過備份內的設定檔，即使文字相同也一樣；Windows 使用等待寫入完成的替換方式。

儀表板一次只接受一份待套用還原；已有待處理還原時，請先重新啟動閘道套用，沒有取消還原的 RPC。每次還原先在獨立隨機目錄解壓與驗證，全程持有該資料目錄的還原鎖，成功後先同步所有一般檔案與目錄，再改名發布、同步資料目錄、持久寫入標記並再次同步資料目錄，全部成功才刪除上傳檔。Windows 因 std 不支援目錄同步，僅同步檔案。失敗只清除該次暫存，不會修改已發布資料；若發布後寫入標記失敗，會保留資料並拒絕後續覆寫，提示管理員檢查。

備份還原會保留還原前目前有效的 `auth.mfa_enforced`，只覆寫備份中的這個設定鍵，其餘資料照常還原。讀不到目前設定時採嚴格值（所有版本強制啟用）；備份值不同時儀表板會提示，還原後記錄 `backup_restore_mfa_policy_preserved` 稽核。需要變更時請使用雙因素驗證專用開關；設定匯入仍會直接拒絕變更這個值。每次啟動都只在早期嘗試取得一次執行鎖，即使當時沒有還原標記也一樣；若失敗，即使稍後才出現標記且其他閘道退出，該行程也不會重試。還原在讀取目前政策或修改暫存資料前，必須已獨占閘道資料目錄；若另一個閘道仍在使用，會延後還原，保留還原標記與暫存資料；閘道仍依既有降級模式啟動，該行程整個生命週期都不執行工作流程復原、派工與清理，即使其他閘道退出也不會重新取鎖，須重新啟動才套用待處理還原。還原保留現有執行鎖目錄，不換入備份中的鎖，避免政策檢查與資料換入之間覆蓋 Admin 剛完成的開關操作。

### Email 驗證碼、通行金鑰與保持登入（v1.80.0 起）

在「設定 → 帳號」可保留原有驗證器 App，再加入 Email 驗證碼或多把具名的通行金鑰（Passkey）。新增或移除前需輸入目前密碼。Email 設定會將六位數代碼寄到帳號信箱，驗證成功才啟用。系統優先使用既有 `[channels.email]` SMTP 寄信設定（`smtp_host`、`from_addr`，以及寄信服務需要的帳密）。未設定 SMTP 時，已綁定本機且有效的付費授權可透過 DuDuClaw 代寄驗證碼；NFR 授權不適用，且須啟用下述代寄設定。因素變更會留下稽核；安全設定變更通知仍只使用已設定的 SMTP。

#### Email 驗證碼代寄設定

在 gateway 的 `config.toml` 設定：

```toml
[mfa]
email_relay = true
```

`email_relay` 預設為 `true`。設為 `false` 只停用授權代寄，不會停用自有 SMTP，也不會關閉兩步驟驗證強制政策。OpenSource、Hobby 試用版、Partner、NFR、未綁定機器的 OEM、無效或過期授權都不能代寄，請設定 SMTP。Partner 即使是標示 `nfr = false` 的舊授權，也不提供代寄。代寄使用編譯時固定的官方主機，與授權更新設定分開；`DUDUCLAW_CONTROL_URL`、授權中的 `control_url`、設定檔及環境變數都不能變更代寄目的地。專用傳輸只使用 HTTPS 443、釘選公開 DNS 解析結果、禁用 proxy 與重新導向，逾時為 10 秒，回應上限為 4 KiB。

第一次符合資格的寄送會以挑戰－回應方式註冊：gateway 先為所屬訂閱取得一次性 challenge，再送出簽章授權、機器指紋、challenge 與簽發時間，並附上安裝金鑰（見下節）的 Ed25519 簽章；安裝識別碼由伺服器依核准的公鑰推導。註冊會取代既有代寄憑證時，請求另以同一份簽章內容的 HMAC 證明持有該憑證。回應內容存放在固定容量、釋放時清零的緩衝區；HTTP 與 TLS 函式庫內部的副本無法清除。憑證存於 `<home>/state/mfa-relay.json`，僅限擁有者存取：Unix 使用 0600 權限，macOS 另拒絕擴充 ACL；Windows 使用私有 DACL 與釘選控制代碼。寫入透過釘選目錄控制代碼、拒絕符號連結，再以原子改名發布。後續寄送只包含收件信箱、驗證碼與語言，HMAC 簽章綁定方法、路徑、時間、nonce 及實際請求內容，不會再次傳送授權。所有註冊嘗試共用持久保存的每小時一次上限，初次註冊失敗也計入，重啟 gateway 不會重設額度。收到 `403 relay_not_allowed` 時，若額度允許，該次寄送最多重新註冊並重送一次。每份訂閱只保留一組有效代寄憑證，且只有帳號擁有者核准其金鑰的安裝能註冊。

#### 安裝金鑰與授權控制台核准

每個安裝都有自己的 Ed25519 金鑰，存於 `<home>/state/installation.key`（32 bytes 種子，與代寄憑證相同的僅限擁有者存取保護），與 `identity.key` 分開。只有檔案不存在時才會建立：從 CLI 啟用授權、授權更新（gateway 自動更新或 `duduclaw license refresh`），或執行 `duduclaw license installation-key` 時。無法讀取、格式錯誤或不安全的檔案（擁有者或權限不符、符號連結、多重硬連結、擴充 ACL）只會回報錯誤，絕不覆寫；修正或還原前代寄維持不可用。AI 員工無法透過檔案守門讀取 `state/` 下的任何檔案。備份資料目錄時請一併保留此金鑰。

授權更新與換綁請求會以 `installation_pubkey` 送出公鑰。授權內含相同的已簽章公鑰後才能代寄。授權服務未見過的金鑰會在授權控制台建立待核准申請，並通知帳號擁有者。等待核准期間付費功能照常運作，SMTP 也仍可寄送驗證碼，只有代寄需要等待。每個既有安裝都要核准一次。

核准前請比對金鑰指紋。在 gateway 主機執行：

```bash
duduclaw license installation-key
```

第一行是 16 字元指紋，例如 `1a2b-3c4d-5e6f-7a8b`：對 32 bytes 原始公鑰計算 SHA-256 後取前 16 個十六進位字元，每 4 個一組。公鑰與核准狀態等詳細資訊輸出到 stderr。等待核准期間，管理員也會在「設定 → 帳號」的 Email 說明下方看到此指紋。只有控制台顯示的指紋相同時才核准；不認得的申請代表有人持有授權檔副本，請拒絕。

金鑰遺失時（例如換機但沒有帶走資料目錄），下一次授權更新會產生新金鑰並重新申請核准。已登入的帳號擁有者可在控制台預先授權一個指紋，24 小時內相同指紋的更新會自動核准。若只遺失代寄憑證，可在控制台使用「重設代寄憑證」，下一次註冊視為首次註冊。

等待核准時，Email 說明會顯示此安裝正等待核准（授權尚未含金鑰），或此安裝的金鑰與核准的金鑰不同（例如還原到另一台機器）。

代寄僅使用固定驗證碼信件，不能自訂主旨或內文。驗證碼與代寄秘密不寫入日誌；gateway 的收件者紀錄使用既有每個資料目錄專屬的稽核金鑰，以獨立用途標記計算 HMAC，無法取得金鑰時只記錄固定值 `unavailable`。控制平面另有寄送額度；看到「寄送太頻繁，請稍後再試」時請等待，其他寄送失敗可稍後再試或聯絡管理員。已在本機簽發的驗證碼，即使之後寄送服務不可用，仍可驗證。代寄的可用資格不保證信件已送達，實際代寄仍須另行驗收。

Email 選項停用時，介面會說明沒有可用寄信方式、代寄已關閉、此授權類型不提供代寄（NFR 或未綁定的 OEM），或安裝金鑰正等待授權控制台核准，並提示管理員在此之前先設定 SMTP。通行金鑰停用時，介面會區分非安全連線與瀏覽器不支援：以 `http://` 區網位址開啟者，請改用設定好的 HTTPS 網址或在 gateway 主機使用 localhost；瀏覽器不支援者，請改用支援通行金鑰的瀏覽器。

各選項需要的條件：

- **驗證器 App**：可產生六位數 TOTP 代碼的 App；強制註冊時也需要畫面要求的獨立通道／管理員證明。
- **Email 驗證碼**：能收取帳號信箱的郵件，且伺服器已設定 SMTP。管理員可到「設定 → 進階 → 設定檔進階編輯」（`/app/system/settings/advanced#configRaw`），在 `[channels.email]` 設定 `smtp_host`、`from_addr` 與必要的 SMTP 憑證。尚未設定時，停用選項旁會說明設定位置。
- **通行金鑰**：支援 WebAuthn 的瀏覽器，以及 HTTPS 網址；localhost 可用 HTTP。`http://` 區網位址不符合安全連線條件，畫面會提示改用 HTTPS；瀏覽器不支援時會顯示另一則原因。伺服器也須完成下方說明的通行金鑰來源／RP 設定。

登入、註冊與帳號設定都會顯示停用原因。Email 缺少寄件設定時僅回傳 `no_smtp` 原因碼；可用狀態不代表信件已實際送達。

輸入密碼後，可選擇已設定的驗證方式，預選上次成功使用的方式。Email 驗證碼限用一次、10 分鐘到期，每次登入挑戰最多嘗試五次；每分鐘可重寄一次，每個帳號每小時最多五次。通行金鑰使用裝置鎖定、指紋、臉部辨識或安全金鑰驗證。管理員需將公開儀表板網址設定於 `[dashboard] public_url`，並以完全相同的 HTTPS 來源開啟儀表板；只有本機 localhost 可用 HTTP。每把金鑰可命名、個別移除，建議另留一種驗證方式，以免失去裝置後無法登入。首次只註冊通行金鑰不會產生復原碼，既有驗證器復原碼維持有效。首次 Email 註冊會顯示一次復原碼，確認保存後才能繼續。

強制兩步驟驗證接受任何一種已設定因素，也會拒絕移除最後一種。原有驗證器與復原碼不需重新註冊。強制 MFA 時，首次註冊 Email 與驗證器、通行金鑰一樣，需要獨立的通道／管理員證明，或符合資格的第一位管理員首次設定碼。須先以 `proof_code` 提交註冊證明，才會寄送 Email 驗證碼；只有收信權無法完成首次註冊。系統會在啟用因素與核發工作階段憑證的同一筆交易重新檢查，拒絕過期、重用、未驗證或憑證已變更的證明。已通過 MFA 的工作階段新增 Email 不需另一組註冊碼；未強制時的自願註冊維持原流程。Google 登入仍不能使用 Email 作為第二因素。以通道碼完成第一步登入者還需目前密碼。管理員重設會清除所有因素與保持登入的裝置。重設**一般成員**時，操作者仍可用目前密碼或新的驗證器／復原碼確認。重設**其他管理員**（包含 7 天內剛被降為一般成員者）時，必須用操作者自己的第二因素：新的驗證器驗證碼或未用過的復原碼，只輸入密碼會被拒絕。驗證碼檢查不接受通行金鑰，而首次註冊通行金鑰不會發給復原碼，因此沒有驗證器 App 的管理員（只用通行金鑰或只用 Email 驗證碼）改用「密碼加上寄到你信箱的確認碼」：先輸入目前密碼，再輸入寄到自己信箱的 6 位數確認碼（5 分鐘內有效、只能用一次、綁定這次要重設的對象，與 Email 登入碼共用寄送次數限制；需要 SMTP 或授權代寄）。操作者還必須依管理員資格紀錄，連續 7 天具備管理員資格（身為管理員且已設定第二因素）；剛升為管理員、7 天內自己的驗證方式被重設過，以及新安裝前 7 天內的所有管理員都會被拒絕。**全新安裝的前 7 天內，沒有任何管理員能在儀表板重設另一位管理員的兩步驟驗證**，只能在主機執行 `duduclaw ops users mfa-reset <email>`。之後若唯一的另一位管理員也未滿 7 天，同樣改用這個主機救援指令。這些規則由閘道對所有呼叫者強制；讀不到驗證資料或管理員資格紀錄時一律拒絕。每次嘗試（成功或被拒，包括讀不到帳號資料或登入設定、找不到儀表板工作階段、嘗試太頻繁等最早期的拒絕）都會留下剛好一筆紀錄，記下嘗試編號、操作者、對象、結果與原因，不含密碼或驗證碼。紀錄先寫進 `users.db` 的稽核待送區（完成的重設與它的紀錄在同一筆交易寫入），再送進安全稽核紀錄，送達後才刪除；安全稽核暫時寫不進去時，紀錄會留著，下一次重設嘗試或閘道啟動時補送（重送的紀錄帶相同的嘗試編號）。`users.db` 本身無法使用時，拒絕紀錄直接寫入安全稽核。待送區最多 1,000 筆，滿了會拒絕新的重設嘗試。

登入頁的「保持登入」預設不勾選。勾選後以輪替的瀏覽器 Cookie 保持登入，預設採 180 天滑動續期：每次成功更新登入，都從該次使用時間重新計算到期日。管理員可在「安全 → 保持登入」設定 1 至 365 的整數，預設 180 天。政策永久存入 `users.db`；讀取失敗或值無效時回到 180 天，不會變成無限期。變更設定不立即改動既有到期日，下次成功續期才改為該次使用時間加上新天數，縮短天數也一樣適用。開發版原有的 `[auth] remember_days` 不再讀取。未勾選時維持原有工作階段行為。帳號設定的「已登入的裝置」列出保持登入的裝置、建立與最近使用日期及已記錄的 IP，可個別撤銷或「登出所有裝置」。密碼、因素、帳號狀態或角色變更、兩步驟驗證重設及刪除帳號都會撤銷保持登入；登出會撤銷目前裝置。

管理員可在「同仁 → 編輯同仁」開啟帳號詳情，按「登出此同仁的所有裝置」並確認，立即撤銷該帳號所有一般及保持登入工作階段。停用或移除同仁也會撤銷登入；既有 access token 會被拒絕，已連線的 WebSocket 在既有即時撤銷檢查（含下一次心跳）停止，不必等到180天到期。僅限管理員的 `sessions.policy`、`sessions.policy_update`、`users.revoke_sessions` 會重查目前權限；變更在認證稽核中記錄操作者、目標與結果，不記錄憑證。

| 控制項 | 儲存位置／RPC | 生效時間 |
|---|---|---|
| 安全 → 保持登入天數，僅限管理員 | `users.db` → `remembered_policy_state.days`；`sessions.policy`／`sessions.policy_update` | 不需重啟，新登入及下次成功續期生效；1–365，預設 180。 |
| 同仁 → 編輯同仁 → 登出此同仁的所有裝置，僅限管理員 | `users.revoke_sessions`；憑證版本、裝置撤銷及認證稽核 | 確認後立即寫入撤銷；既有連線在原有檢查點停止。登出自己走既有帳號 HTTP 端點，避免連線撤銷後收不到成功回覆。 |

使用 Cookie 驗證的登入請求必須帶有 `X-DuDuClaw-CSRF: 1`，並完整比對 Origin 的通訊協定、主機與有效連接埠。內建 HTTP loopback Origin 只接受閘道的監聽連接埠；反向代理請在 `[gateway] allowed_origins`（或 `DUDUCLAW_ALLOWED_ORIGINS`）列出完整的 `https://主機[:連接埠]` Origin，這些端點不接受只有主機名稱的設定。更新登入與登出會在變更工作階段前，拒絕跨連接埠頁面與一般 HTML 表單。

更新登入以經過簽章驗證的 family 世代編號輪替，每個 family 只保留目前一筆 token 雜湊；重用有效的舊世代憑證會撤銷該裝置，偽造世代編號則無法撤銷。獨立的 `users.remember-key` 簽章金鑰僅限檔案擁有者讀寫，備份與還原時必須與 `users.db` 一起保存；已有世代工作階段卻遺失金鑰，或金鑰損壞時，認證資料庫會拒絕開啟。世代功能前的開發版工作階段會在升級時撤銷。每個帳號最多保留 20 台有效裝置及 100 筆 family 紀錄（含已撤銷裝置）；達到紀錄上限時，請先使用一般登入，等候舊紀錄到期。紀錄在最後續期的到期日再加七天後，於下一次成功的保持登入操作清除。以帳號登入的管理介面與 WebChat 連線最長存活 24 小時，之後須重新連線驗證；原有較短的 MFA 到期限制仍適用，避免舊連線存活超過撤銷紀錄保留期限。


長期憑證不放入 localStorage，JavaScript 也無法讀取：Cookie 使用 HttpOnly、SameSite=Strict，範圍限定 `/api/session`，HTTPS 下加上 Secure。伺服器只保存雜湊，每次使用就輪替；舊憑證重用會撤銷整個憑證家族。Cookie 端點會檢查 Origin，儀表板 WebSocket 升級也會檢查 Origin。

實際 SMTP／授權代寄送達、各平台瀏覽器的通行金鑰註冊與登入、跨平台 Rust 建置、依賴稽核及完整 gateway 整合測試仍待驗收；介面程式與已撰寫測試不代表上述項目已通過。

### 儀表板雙因素登入

Enterprise 與強制驗證中的 Personal 使用者在「設定 → 帳號」選擇「設定雙因素登入」，輸入目前密碼，以驗證器 App 掃描 QR Code（或手動輸入密鑰），再輸入六位數代碼確認。複製或下載十組復原碼，勾選「我已保存復原碼」後繼續。密鑰與復原碼只保留在元件記憶體，離開畫面即清除；複製及下載需自行按下按鈕。註冊與停用會換發目前工作階段的權杖並保留連線，其他工作階段則失效。復原碼會顯示到你確認保存或離開畫面。權杖簽發與 MFA 變更在同一交易提交；簽發失敗時不會完成註冊或停用，可重試。重產復原碼及停用需提供新的驗證器代碼或未使用復原碼；停用另需目前密碼，強制期間無法停用。

密碼與通道驗證碼登入保留原表單，只有 gateway 要求第二因素時才顯示驗證器代碼步驟，可切換使用單次復原碼。登入要求五分鐘內有效，最多五次嘗試。強制註冊會要求獨立的通道／管理員代碼，以及目前密碼（通道登入必填）；只把畫面上的註冊識別碼交給管理員，勿分享註冊憑證。新安裝的第一位管理員則會看到「第一位管理員首次設定」（見上方），畫面會顯示主機要執行的指令；輸入指令印出的設定碼後，註冊碼欄位就會消失。

Admin 在「使用者 → 雙因素登入管理」查看註冊狀態與通道驗證時間，重設其他帳號（確認方式見上方規則，表單只提供該帳號允許的確認方式），或依對方這次的註冊識別碼核發一次性代碼。不能自我重設或自我核發。重設後，被重設的人會收到 Email（SMTP）與已綁定通訊頻道的通知；兩者都送不到時，管理面板會顯示提醒 30 天，請直接聯絡對方，失敗也會寫入安全稽核紀錄。只有一位管理員時，面板會建議再指派一位。強制開關顯示未設定帳號數、登入受阻警告，並要求輸入畫面上的確認文字。確認開啟時固定本次動作，重新整理會清除確認；切換 RPC 必須提供 `expected_state`，設定鎖內發現狀態不同就拒絕。設定重載降級時會警告並停用開關。新團隊安裝一開始就強制驗證。既有仍關閉的安裝，請先確認註冊、通道送達與主機救援流程，再由 Admin 開啟。Personal 在政策要求註冊或帳號已註冊時顯示帳號 MFA 設定；未強制且未註冊時仍隱藏。強制中的 Personal，Admin 可從「系統 → 安全 → 雙因素登入管理」使用同一套管理面板與專用開關主動取消強制。所有版本皆可由主機操作員執行 `duduclaw ops users mfa-reset <email>` 救援帳號；重設帳號不會關閉強制政策。
Enterprise 使用者在「設定 → 帳號」選擇「設定雙因素登入」，輸入目前密碼，以驗證器 App 掃描 QR Code（或手動輸入密鑰），再輸入六位數代碼確認。複製或下載十組復原碼，勾選「我已保存復原碼」後繼續。密鑰與復原碼只保留在元件記憶體，離開畫面即清除；複製及下載需自行按下按鈕。註冊與停用會換發目前工作階段的權杖並保留連線，其他工作階段則失效。復原碼會顯示到你確認保存或離開畫面。權杖簽發與 MFA 變更在同一交易提交；簽發失敗時不會完成註冊或停用，可重試。重產復原碼及停用需提供新的驗證器代碼或未使用復原碼；停用另需目前密碼，強制期間不能移除最後一種驗證方式。

密碼與通道驗證碼登入保留原表單，只有 gateway 要求第二因素時才顯示驗證器代碼步驟，可切換使用單次復原碼。登入要求五分鐘內有效，最多五次嘗試。強制註冊會要求獨立的通道／管理員代碼，以及目前密碼（通道登入必填）；只把畫面上的註冊識別碼交給管理員，勿分享註冊憑證。新安裝的第一位管理員則會看到「第一位管理員首次設定」（見上方），畫面會顯示主機要執行的指令；輸入指令印出的設定碼後，註冊碼欄位就會消失。

Admin 在「使用者 → 雙因素登入管理」查看註冊狀態與通道驗證時間，重設其他帳號（確認方式見上方規則），或依對方這次的註冊識別碼核發一次性代碼。不能自我重設或自我核發。強制開關顯示未設定帳號數、登入受阻警告，並要求輸入畫面上的確認文字。確認開啟時固定本次動作，重新整理會清除確認；切換 RPC 必須提供 `expected_state`，設定鎖內發現狀態不同就拒絕。設定重載降級時會警告並停用開關。新團隊安裝一開始就強制驗證。既有仍關閉的安裝，請先確認註冊、通道送達與主機救援流程，再由 Admin 開啟。Personal 可自願設定驗證方式，本機自動登入維持原狀。

呼叫端連線會在註冊／停用的成功回應取得新權杖，並在一般送出檢查前完成身分交接；HTTP 註冊也在註冊交易提交前簽發權杖。發版驗收仍須完成真實瀏覽器／WebSocket 驗證，包括跨過心跳後復原碼仍可見，以及另一工作階段失效；行程內 handler 與前端單元測試不能代表這些驗收通過。

## 語音合成

`auto` 依序嘗試已安裝 Piper → 已安裝 Kokoro → MiniMax → OpenAI → Azure，並遵守產品政策。指定供應商時只用該供應商；`off` 停用合成。`duduclaw doctor` 會列出可用供應商，不發送合成請求。

從 **設定 → 語音** 下載 Kokoro（約 134 MB，Apache-2.0）。安裝會驗證檔案與共用 ONNX Runtime，下載中斷或取消後，下次會重新下載；模型權重不內含於執行檔。模型位於 `<home>/models/kokoro-zh/`。預設聲音為 `zf_001`，另提供 `zm_010` 與純英文用的 `af_maple`。中文帶有中國大陸口音，多音字可能誤讀。繁體字與數字會正規化，但發音規則無法涵蓋所有詞語。輸入上限 2,000 字，每段最多 500 tokens，段落間加入 150 ms 靜音。Kokoro 輸出 24 kHz WAV；Telegram 透過 `sendAudio` 收到 `reply.wav`。

Azure 會將文字傳送至 Microsoft。請在 gateway 環境設定 `AZURE_SPEECH_KEY` 與 `AZURE_SPEECH_REGION`。預設中文聲音為 `zh-TW-HsiaoChenNeural`，英文為 `en-US-AriaNeural`，輸出 MP3。`tts_voice` 可指定該供應商支援的聲音。

Admin 專用 RPC：`voice.kokoro_status` 回報安裝狀態、缺少的檔案、大小、執行環境、進度與錯誤；`voice.kokoro_install` 以可重複呼叫的方式啟動背景安裝。語音下載卡會輪詢狀態並顯示安裝錯誤。

## 在 WebChat 回覆期間繼續傳訊息

AI 員工回覆時，你仍可輸入並送出下一則訊息。同一個對話中的新訊息會顯示「排隊中，這一輪結束後處理」，等目前的回覆結束後再處理，不會插入正在進行的回覆。該則訊息開始傳回進度或回覆時，排隊標示就會消失。透過 `@` 呼叫另一位員工時，可能由另一條處理佇列執行。

按等待訊息上的「取消排隊」可取消該則訊息；按送出旁的「停止」可停止目前的回覆。取消結果以伺服器確認為準，送出取消請求不代表已經取消完成。附件使用方式維持不變。

預設每位使用者最多可同時有三則處理中或排隊中的訊息。超過上限時，訊息會顯示錯誤並保留原文。等目前的回覆完成後，按「重新填入輸入框」即可編輯並再次送出。

## 邀請成員加入

管理員在「管理 → 成員 → 新增成員」勾選「寄送邀請信」，確認信件預覽後建立帳號。邀請帳號沒有可用密碼。已有帳號若仍在職，且尚未設定密碼，可以選「重新寄送」。清單會標示「邀請中」及「邀請已過期」。

在 `config.toml` 設定 `[gateway] public_url = "https://ai.example.com"`，填入成員能連到的儀表板網址。未設定時，儀表板會以管理員目前瀏覽器的來源網址傳入 `public_url`。Gateway 不會採用 HTTP Host 或 Origin 標頭產生連結。沒有網址會回覆 `public_url_required`；設定的網址格式錯誤時會拒絕寄送。所有邀請公開網址一律要求 HTTPS，包含 `localhost`、`127.0.0.1` 與 `::1`。

邀請信沿用 `[channels.email]` 的 SMTP 設定，支援既有加密憑證；目前儲存庫沒有 Resend 或 SendGrid 寄件程式。信內連結七天有效，限用一次。尚未設定寄信或寄送失敗時，管理員會看到一次可複製連結；寄送成功不會回傳連結。關閉結果視窗後不再顯示。重新寄送會撤銷之前未使用的連結，保留歷史紀錄。

收件者開啟 `/invite#<token>`，設定並確認密碼（至少八個字元，最多 1,024 UTF-8 位元組），再走一般登入流程。此頁不會直接登入，原有 MFA 註冊與驗證要求仍適用。過期、已使用、已撤銷及不存在的連結顯示相同結果。停權或離職帳號不能使用邀請。變更帳號信箱、密碼或停用帳號，也會撤銷未使用的邀請。

員工首頁在個人連線尚未完成時顯示「還差幾步」連線提醒卡片，各項連往「我的連線」。這張卡片與新同仁第一次登入的上手引導卡片標題相同，但只追蹤個人連線。全部完成或讀取失敗時不顯示，也可以在目前瀏覽器關閉卡片。系統記錄建立、寄送結果、使用與撤銷事件，不記錄權杖或連結。頁面讀取網址片段後立即從瀏覽紀錄移除，只在元件狀態保留權杖。公開 `/invite` 頁面不受登入或 FirstRunGate 限制。API 僅提供 `POST /api/invite/check`，以 `{token}` 回傳 `{valid,email_masked?}`，以及 `POST /api/invite/redeem`，接收 `{token,password}`；不再提供帶權杖的 API 路徑。請勿記錄請求本文。同一 TCP 來源 IP 與權杖 SHA-256 前 16 個十六進位字元共用每 15 分鐘 10 次額度；不設來源 IP 的總額度，避免反向代理後的使用者互相阻擋。記憶體表最多保存 10,000 個桶；容量滿時優先淘汰過期桶；沒有過期桶時，才淘汰最早插入的桶。排序索引讓每次請求都不必掃描全表。不採用轉送標頭。

## 使用者 → 驗證身分：通訊軟體身分（v1.82）

在某位同仁那一列按 **驗證身分**（僅管理員），把他在通訊軟體上的帳號對應到這個 dashboard 帳號。綁定後，從那個帳號傳來的訊息就當作這位同仁本人：他能用 `@` 叫哪些 AI 員工，以及誰能透過 AI 員工使用公司授權代表或同仁本人的 Google 帳號（`[google] requesters`）。

| 通道 | 可以綁定 | 能收登入／雙因素驗證碼 |
|---|---|---|
| Telegram、LINE、Discord、Slack | 可以 | 可以 |
| Google Chat（v1.82） | 可以 | **不行** |

- **Google Chat**：填 `users/` 後接一串數字，或只填那串數字；系統一律存成 `users/<數字>`。其他格式（Email、`users/app`）會被拒絕。通常可請 Google Workspace 管理員在管理控制台打開這位同仁的帳號，網址最後那串數字就是。
- **預設只認手動綁定**：只有管理員在這裡綁定的 Chat 使用者代號，傳訊者才會被認出是同仁。
- **可選：從同仁自己的 Google 帳號自動認出（預設關閉、尚未驗證）**：管理員可在「管理 → 整合 → Google」開啟 **用連結的 Google 帳號認出 Google Chat 傳訊者**（`config.toml [google] chat_identity_from_account = true`；預設 `false`；設定不存在當作關閉，`config.toml` 讀不到或值不是布林值則視為錯誤，修正前不會認出任何 Google Chat 傳訊者）。開啟後，同仁在 **我的連線** 連結自己的 Google 帳號，不必手動綁定 Google Chat 也會認出是他：系統會把 Chat 傳訊者的代號與同仁連結的 Google 帳號代號比對，相同就視為本人。**這項比對尚未以真實 Google Workspace 驗證**：如果 Google Chat 的使用者代號和登入帳號代號其實是兩套不同的編號，碰巧相同時可能把別人認成這位同仁，所以預設關閉。除非您已在自己的 Workspace 確認兩種代號一致，否則請保持關閉。開啟期間，自動認出的身分會在他那一列帶連結符號顯示，不能在這裡移除：同仁中斷 Google 連結、帳號被停用／離職／刪除，或關閉這個設定時就會失效。變更這個設定會以 `config_changed` 寫入安全稽核紀錄。
- **一個 Chat 使用者只對應一位同仁**：要綁定的 Chat 代號已綁給別人時會被拒絕並說明原因；自動認出開啟時，已由另一位同仁自己的 Google 帳號認出的代號也會被拒絕。手動綁定與某人自己的 Google 帳號若指向不同的人，兩個都不採用，傳訊者當作不認識的人。自動認出開啟而讀不到 Google 帳號連結紀錄時，Google Chat 的傳訊者一律當作不認識的人。
- **不能綁定給非啟用中的帳號**：帳號已停用、已離職或已刪除時，任何通道身分都不能綁定（HTTP 409；帳號不存在時 404）。
- **Google Chat 身分只用來認人**：DuDuClaw 主動發出的通知、簽核卡片、摘要等訊息，不會寄到 Google Chat 使用者代號，仍然送到同仁的 Telegram／LINE／Discord／Slack 等私訊。只綁了 Google Chat 的同仁，在 Google Chat 傳訊時會被認出，但不會從那裡收到主動通知。其他 Chat 應用程式（傳訊者不是真人）傳來的訊息一律忽略。
- **移除**：游標移到 Google Chat 身分上按 ×。這一頁只能移除管理員建立的 Google Chat 綁定；其他通道維持原本的做法。
- Google Chat 身分的綁定與移除會寫入安全稽核紀錄（`googlechat_identity_bound`、`googlechat_identity_unbound`），也會記在帳號稽核紀錄。

API（管理員 JWT）：`POST /api/channel-identity/bind {user_id, channel, channel_user_id}`、`POST /api/channel-identity/unbind {user_id, channel: "googlechat", channel_user_id}`、`GET /api/channel-identity/list?user_id=`（由 Google 帳號自動認出的項目帶 `"source": "google_account"`，只在自動認出開啟時列出）。設定由 `google.credentials.get`（`chat_identity_from_account`）讀取，僅管理員可透過 `google.integration.set {chat_identity_from_account: bool}` 寫入。沒有任何自助途徑能建立 Google Chat 綁定。

`GET /api/channel-identity/list?user_id=` 的 `identities[]` 每筆增加 `proof_status` 與 `proven_at`。本人完成確認時，`proof_status` 為 `self_confirmed`；否則為 `admin_prefilled`。`proven_at` 是 RFC 3339 時間或 `null`。由 Google 帳號自動辨識的項目為 `admin_prefilled`，且 `proven_at: null`。

## 成員的 AI 分身

管理員在「使用者 → 編輯 → AI 分身」選擇該成員已綁定、具有負責人或操作權限的 AI，或選「無」，再按「設定 AI 分身」。同一位 AI 只能擔任一位成員的分身。此按鈕只儲存分身；其他帳號欄位請另外按「儲存」。設定分身會同步設為該成員的主要 AI；清除分身則保留主要 AI。成員離職後會釋出分身，原有綁定移轉照舊。設定分身不會改變對話與記憶的存取權限。

升級只會帶過「恰好一位在職成員選為主要，且仍有負責人或操作權限」的 AI。多人共用的主要 AI 保留原狀，會列在管理員的「待處理的 AI 分身衝突」清單，請編輯各成員，分別指定不同分身。升級帶入只執行一次，刻意清除的分身不會在重啟後被補回。

`users.set_avatar {user_id, agent_id: string|null}` 與 `users.avatar_conflicts {}` 只限管理員。衝突清單回傳 `{conflicts: [{agent_id, user_ids}]}`。指定時會確認 AI 存在、成員目前有操作權限且尚未成為他人的分身，留下稽核紀錄，並讓開啟中的連線重新讀取設定。`users.me`、`users.list` 與登入／工作階段的使用者資料新增可為空的 `avatar_agent_id`，既有 `primary_agent_id` 輸出保留。新增成員 RPC 可選填 `avatar_agent_id`；儀表板表單會將所選分身與操作綁定一起建立。

啟用原生 Linux 員工隔離（預計在之後的版本提供，目前版本無法使用）時，管理員可以直接讀取成員目前 AI 分身的對話與記憶，不必額外輸入密碼或 TOTP 驗證碼，包含對話清單、對話與記憶搜尋，以及相關即時更新。每次管理員讀取都會記錄讀取者、分身、所屬成員與操作；稽核寫入失敗就拒絕讀取。其他成員不會因此取得權限。不是目前分身的個人專屬員工，仍需要五分鐘內的密碼加 TOTP 驗證及 `step_up_csrf`。解除分身、失去有效的擁有者綁定，或讀不到分身狀態時，立即恢復較嚴格的規則。寫入、還原對話、交辦工作、設定、檔案與 Wiki 存取維持原有規則。

`users.set_primary_agent {agent_id: string|null, user_id?: string}` 為相容舊版而保留。已有分身的帳號會收到 `avatar_primary_locked` 與中英文說明，須請管理員改設分身。未設分身的帳號維持原有行為，可在側欄使用「設為預設 AI 員工」。指定他人帳號仍須為目前有效的管理員。

舊版主要 AI 補設與分身指定分開處理。首次透過互動綁定取得負責人或操作權限時，可補上空白的主要 AI；migration、restore 與個人員工建立不會新增主要 AI 偏好。`users.repair_primary_agents` 只限管理員：`{}` 預覽 `{members, preview_digest, excluded_personal_count, changed:false}`；`{preview_digest}` 在寫入交易中確認相同有序名單後套用，不會指定分身。受保護模式會排除個人專屬員工的補設候選，管理員選單也會略過無法代設的綁定。`users.list` 若讀不到綁定，會拒絕整份清單。`users.update` 不接受 `primary_agent_id` 或 `avatar_agent_id`，請使用各自的專用方法。

### Google Chat 回覆與預覽連結

私訊預設回覆在主畫面；使用者在討論串內傳送的訊息（`threadReply = true`）仍回覆在原討論串。聊天室維持既有討論串行為。管理員可到「通道 → Google Chat → 行為 → 私訊回覆位置」選擇「主畫面」（預設）或「一律回覆在討論串」。此設定僅能由儀表板修改，儲存在通道設定資料庫，請勿加入 `config.toml`。對話 session 仍以整個聊天室為單位。

Google 文件／試算表的預覽連結會作為不可信訊息文字交給 AI，移除重複連結後最多保留 10 個 HTTPS 連結，每個上限 2048 位元組，含控制字元的連結會捨棄。閘道不會抓取連結。Chat 讀取工具的 `links` 陣列也納入內容掃描。缺少名稱時顯示可讀的替代文字；資源名稱與附件儲存路徑僅供工具操作，不應轉述給使用者。附件保留原始檔名，不需要新增 OAuth 權限。

## 單次執行步數

執行步數另行設定：全域 `[runtime] default_max_turns` 預設 **50**，`max_turns_limit` 預設 **200**（整數 **1～10000**）。員工可設定 `[runtime] max_turns`，範圍從 **1** 至全域最高步數上限；留空採用全域預設，**0 不代表無限**。設定讀取、解析或型別錯誤時，生效步數最多 50 步（OpenAI 相容工具迴圈最多 10 輪），並保留有效的較低限制，依員工、設定值與生效上限去除重複警告，每個程序最多保留 256 組；缺檔或缺鍵則採用預設；超出上限的值在執行時縮至上限，儀表板儲存時拒絕。提高員工步數需要管理員；擁有者可降低，清空後若因繼承預設而提高，也需要管理員。兩個全域鍵同樣由管理員變更，沿用既有設定提交與稽核流程。儀表板欄位位於時間上限旁；步數增加可能消耗更多額度、延長執行時間。Claude 通道回覆、員工的排程與交辦工作、終端聊天皆套用此值。系統在背景做的演化、摘要與評估等整理工作維持最多 50 步，設定較低時仍採用較低值；原生 Linux 受保護模式支援前，受保護的 Claude gateway 呼叫最多 50 步。OpenAI 相容工具迴圈只有在員工明確設定 `max_turns` 時才採用該值，否則維持 10 輪；用盡時回傳獨立的步數上限錯誤。無人值守的 Claude／Grok 執行會停用互動提問工具；Claude 系統提示會提醒接近步數上限時整理進度並正常結束。主動檢查仍使用獨立的 `[proactive] max_turns`，接受 **1～64**。

網頁對話依目標員工的生效時限（受全域 `max_timeout_secs` 約束）加上 30 秒交付緩衝決定；預設 1800 秒的員工為 1830 秒。目標任務的 `timeout_secs` 可設為 **30 秒**至 `min(max_timeout_secs, 3600)`；即使提高全域上限，目標任務仍最多一小時。

## 無進展時限與續作

全域 `[runtime] default_idle_timeout_secs` 預設為 **900 秒**；員工可用 `[runtime] idle_timeout_secs` 覆寫，未設定時沿用全域值。**0 表示停用**，其他值必須介於 **60 秒至 `max_timeout_secs`**。全域值未設定而最高上限較低時，預設值也會隨之縮小。讀取或解析設定失敗時採用內建 900 秒。提高或停用員工的無進展時限需要管理員權限；清除設定後若會沿用更長或已停用的全域值，也需要管理員權限，降低則不需要。儀表板的員工編輯頁與全域執行上限區塊都將此欄位放在時間上限旁。

Claude 的通道與背景執行、Codex JSONL 執行，以及 OpenAI 相容 API 的 SSE 回覆，若在指定時間內沒有收到任何事件，就會停止。工具事件也算進展；每 90 秒發出的進度通知不算。有尚未完成的工具呼叫時，提醒會帶出最後一個工具名稱。Grok 與非串流的 OpenAI 相容請求／工具迴圈在這些路徑沒有即時事件流，仍使用總時間上限。

步數用盡（`max_turns`）、總逾時（`timeout_total`）與無進展逾時（`timeout_no_progress`）都會結束本輪，不會扣帳號健康度、切換帳號，或改用其他模型／執行環境重跑。即使工具已執行，逾時也會明確說明「時限內未產生最終答案」。一般通道使用者會先收到已擷取的部分文字，再看到停止提醒；部分文字會存入對話的助理回合，回覆「繼續」即可帶著上下文接著做。Claude 步數提醒會列出這輪實際套用的上限。公開訪客只會看到安全的通用訊息與參考編號，不會收到部分文字、步數、原因代碼或操作提示。

失敗提醒最後會附上固定的小寫原因代碼與本輪參考編號前 8 碼；稽核紀錄保留 `reason_code` 與完整 `reference_id`，背景執行使用派工的執行參考編號。Goal loop 會以 `max_turns`、`timeout_total` 或 `timeout_no_progress` 標示這些工作結果，不會累計成系統派工故障。

### v1.85 Google 身分選項

員工連線分頁新增 `delegate:owner`（管理員確認主要負責人信箱，預設 `owner_only`，不可退回共用帳號）、個人連線的管理員測試，以及可選填 120 字伺服器名稱的 `external`。Google 整合頁列出目前負責人與信箱認證狀態，確認操作須完成管理員二次驗證。精靈預先勾選 Chat 讀取，按儲存才生效，設定預設仍關閉；我的連線會提醒缺少 Chat 權限的已連結成員重新連結。逐服務權限、認證步驟與測試限制見 [Google Workspace](google-workspace.md)。

## 知識庫免核准加入

管理員開啟 `[knowledge] owner_self_add`（預設關閉），再由集合擁有者在集合設定開啟「我的 AI 加入免核准」。集合必須只授權給該擁有者與其 AI 分身；每集合每小時最多 10 筆。交易內重新檢查權限與本輪交辦人身分，讀取失敗時改開核准卡。

在已驗證的擁有者本人回合中，自己的 AI 分身可免核准加入已開啟此設定的專屬集合，不限制內容來源：貼上的文字、網址、本輪或先前的附件、工具結果、AI 自己寫的摘要都適用。文字不能為空，但沒有至少 8 個字的限制。系統執行、代跑工作與其他成員的回合不適用。

每份免核准加入的新來源都會持久保存一筆擁有者通知，只含標題與來源編號，不含文件內容或預覽；送到擁有者已驗證的私訊，失敗會重試，同一來源重複提交不會再建立通知。沒有可送達的已驗證私訊時，通知會保留待送。

已知風險：開啟此功能代表接受一項中度風險，擁有者回合中取得的內容（例如網頁）可能引導 AI 不經核准卡就加入資料。擁有者可以關閉集合開關。

## 公司 Google 登入

`[google_signin]` 由 `google.signin.set` 管理。在「整合 → Google → 公司 Google 帳號登入」設定網域、管理員核准或直接建立、每日上限、分身範本及核准時的 MFA 預先授權。卡片提供要登記的重新導向 URI 與檢查清單；除了關閉功能，每次儲存都須輸入密碼與驗證器代碼。啟用且已設定公開網址時，登入頁會顯示「使用公司 Google 帳號登入」。在「成員」（`/manage/users`）的「待開通」核准或拒絕申請，勾選多人後可用「批次確認 Google 登入」，列選單可「取消 Google 登入」。成員列有 Google 登入、Odoo 與 AI 分身標章。本人在「我的連線 → Google 登入」輸入密碼後開啟或關閉。透過 Google 開通的成員會在首頁「還差幾步」看到五個步驟，Odoo 步驟連到「我的連線」。沒有密碼的帳號須先在帳號頁重新驗證 Google，才能變更兩步驟驗證方式。個人版不提供此功能。啟用登入、切換為直接建立帳號，或開啟核准時授權 MFA 註冊，均須明確確認風險。登入也需要公司 Google OAuth 用戶端及有效的 `[dashboard] public_url`。

`google.signin.get {}` 回傳 `{settings, checks, redirect_uri, hash}`；`google.signin.set` 儲存成功回傳 `{settings, hash}`。`hash` 為讀取到的整份 `config.toml` 文字摘要（字串）。Set 除了既有設定、`step_up_csrf` 與風險確認，還必填該次 get 的 `expected_hash`，在設定提交鎖內原子比對；單純關閉登入也須比對。缺漏、非字串或過期摘要均拒絕寫入，既有再次驗證豁免、風險確認與範本版本檢查維持不變。

```javascript
const snapshot = await rpc('google.signin.get', {});
await rpc('google.signin.set', { ...signinForm, expected_hash: snapshot.hash });
```

| 設定鍵 | 預設值／用途 |
|---|---|
| `enabled` | `false`。要求啟用 Google 登入；須有風險確認紀錄及非空白的有效網域清單才會生效。 |
| `enabled_ack` | 預設不存在。`{ by, at }` 記錄管理員與時間，兩者皆須為非空白字串；僅由專用設定方法寫入。 |
| `allowed_hd` | 空清單。設定方法接受 1～50 個 ASCII 網域，去除首尾空白、轉小寫並去重。完整比對經驗證的 ID token `hd`，不涵蓋子網域。 |
| `approval` | `"admin"` 為申請核准；`"direct"` 為直接建立帳號。 |
| `daily_new_accounts` | `20`，範圍 1～200。滾動 24 小時的新增帳號上限，含待核准申請。 |
| `avatar_template` | 未設定或 `""` 使用空白分身；`"company:<key>"` 選擇非付費的公司單一員工範本。 |
| `avatar_template_revision` | 公司範本必填正整數版本。版本不符時等待管理員。 |
| `approval_grants_mfa_enrollment` | `false`。允許管理員核准時明確授權首次 MFA 註冊，72 小時內限用一次。單獨開啟此鍵不會核發授權。 |

開始登入、回呼及完成登入時都會重讀設定。設定檔無法讀取或解析時關閉登入。`enabled` 缺漏或型別錯誤、確認紀錄缺漏或欄位空白、`allowed_hd` 為空或無效時也關閉；任何一個網域格式錯誤會使整份清單無效。只有完整的 `"direct"` 值會直接建立帳號，其他核准模式值皆要求管理員核准。上限未設定時採 20，無效值轉為 0 並阻擋新增申請或帳號。無效範本會阻擋分身建立，不會自動改用空白分身。MFA 預先授權僅在值為布林 `true` 時開啟。原始設定編輯器只能關閉登入、移除風險確認紀錄或刪除整段，無法啟用或擴大此功能。

管理員專用的 `users.list {}` 在 `users[]` 每筆增加 `google_signin_linked`（是否連結 Google 登入）、`google_signin_linked_at`、`google_signin_last_signin_at`（時間可為 `null`），以及 `has_password`（是否設有密碼）。`signin_avatar` 為 `null` 或 `{state, reason, retry_allowed}`。`state` 為 `pending`、`creating`、`retrying`、`waiting_admin`、`done`；`reason` 為 `done`、`name_taken`、`policy_changed`、`failed`、`protected_mode`、`template_changed`、`template_invalid`、`seats_full`、`not_eligible`、`unknown` 或 `null`。是否提供重試，請依布林值 `retry_allowed`，不要只看原因自行推斷。

## 本人金鑰與 Odoo 權限設定（v1.86.0）

成員在「外部系統存取」（`/me/external-access`）建立金鑰時，勾選「包含我的對話內容」與外部工具權限，之後只能縮小範圍。管理員在同頁使用兩個總開關。「整合 → Odoo」提供升級通知、權限模式（引擎資料表或跟隨 Odoo 帳號，須確認風險）、「一律不允許」（預設分類顯示，移除須確認，五項固定拒絕仍保留）、「全公司帳號給哪些 AI」，以及預設關閉的「同仁本人 Odoo 帳號」與成員憑證清單。「員工編輯頁 → 整合 → Odoo」提供「權限收窄」、「使用當下請求者的 Odoo 帳號」，以及各資料表的「活動／內部備註／通知追蹤者／附件」，各項都須確認。成員在「我的連線 → Odoo」填自己的登入名稱與金鑰；管理員開放前顯示「由管理員設定」。管理員可在「成員 → 列選單 → 撤銷 Odoo 帳號」撤銷憑證。

| 區段／鍵 | 預設與用途 |
| --- | --- |
| `[member_api_keys] allow_conversation_content` | `false`；允許建立 `include_conversations=true` 的金鑰，只管建立時授權，不會移除既有權限。升級前的金鑰保留對話權限並標示已遷移。 |
| `[member_api_keys] allow_mcp_scopes` | `[]`；只接受 `tasks:read`、`agents:status`、`odoo:read`、`odoo:write`。每次使用時與金鑰範圍取交集。 |
| `[odoo] member_credentials` | `false`；是否允許同仁連接本人 Odoo 帳號。透過 `odoo.member_credentials.set_enabled` 啟用時須帶 `acknowledge_risk=true`。 |
| `[odoo_access] permission_mode` | 預設 `"engine"`，也可設為 `"follow_odoo_account"`；後者只對本人身分生效且須有有效確認紀錄，員工／公司帳號仍用引擎模式。 |
| `[odoo_access] permission_mode_ack` | 預設無。管理員 RPC 記錄 `{by, at}`，包含操作人與 RFC 3339 時間。缺少或無效時退回引擎模式。 |
| `[odoo_access] company_key_agents` | `[]`；允許使用公司帳號的 AI 員工 ID。 |
| `[odoo_access] company_key_agents_migrated` | 遷移前為空，由系統維護的完成標記。 |
| `[odoo_access] upgrade_notice_pending` | 預設 `false`，升級補入清單時設為 `true`；權限 RPC 的 `dismiss_upgrade_notice=true` 可清除。 |
| `[odoo_access] always_refuse` | 預設清單如下，所有模式均適用。移除規則須確認風險，F1～F5 固定拒絕仍保留。 |
| `[odoo_access] attachment_max_mb` | `10` MiB，範圍 1～25；原始檔與重新編碼後的附件都須符合。 |
| 員工 `[odoo] permission_override` | 預設 `"inherit"`，也可選 `"engine"`、`"read_only"`，只能收窄。未知值視為唯讀。 |
| 員工 `[odoo] act_as_requester` | `false`；允許使用經驗證請求者的本人 Odoo 身分，分身不能借用別人的帳號。 |

引擎模式下，`odoo_execute` 與按鈕動作（含 `odoo_sale_confirm`）維持 v1.85 的核准行為：仍套用員工審批清單、動作規則與效果分類，不額外強制核准。「依 Odoo 帳號」模式下，非讀取的 `odoo_execute` 及所有 `action_*`、`button_*`、`toggle_*` 按鈕動作（含 `odoo_sale_confirm`）都須人工核准。通知追蹤者的訊息（`odoo_message_send`）在所有模式一律須核准。Allow 規則不能略過這些強制核准；核准綁定工具與完整參數，而且只能使用一次。

將 `[odoo_access] permission_mode` 改為 `follow_odoo_account`、新增或修改 `permission_mode_ack`、移除有效的 `always_refuse` 項目，以及開啟 `[odoo] member_credentials`，只能在 Odoo 設定頁或其專用 RPC（`odoo.access_set`／`odoo.member_credentials.set_enabled`）確認風險後變更，原始設定編輯器與通用設定寫入路徑均會拒絕這些擴權操作。

備份還原與 CLI 匯入會先收窄權限，讓復原繼續進行：依 Odoo 帳號模式退回引擎模式、移除風險確認紀錄，原本未開啟的同仁 Odoo 帳號開關維持關閉。`always_refuse` 保留目前安裝與備份兩邊的有效規則，未指定清單時採用預設清單。AI 備份中的 `act_as_requester` 會關閉，`permission_override` 僅保留 `engine`／`read_only`，備份漏掉的現有覆寫限制也會補回。發生收窄時會提示管理員到 Odoo 設定頁重新確認；不需收窄的設定保留原有格式。

`always_refuse` 預設清單：`unlink:*`, `create:ir.*`, `write:ir.*`, `execute:ir.*`, `create:res.users`, `write:res.users`, `create:res.groups`, `write:res.groups`, `method:execute_import`, `method:signal_workflow`。

管理員瀏覽器 RPC `odoo.access_get {}`、`odoo.access_set` 用於讀取／更新設定。Set 必填 `expected_hash`，另接受 `permission_mode`、`company_key_agents`、`always_refuse`、`attachment_max_mb`、`dismiss_upgrade_notice`、`acknowledge_risk`。切換為依 Odoo 帳號、新增公司帳號 AI 或移除拒絕規則須帶 `acknowledge_risk=true`。變更有稽核紀錄，稽核失敗不寫入；權限設定格式錯誤則拒絕 Odoo 操作。引擎模式下，新工具須在 `allowed_models` 明列目標模型，並在 `allowed_actions` 明列 `activity:<model>`、`note:<model>`、`message:<model>` 或 `attach:<model>`；空清單不授予這些操作。

正常 get／set 回應包含頂層字串 `hash`，代表整份 `config.toml` 文字摘要。Set 必填從該次 get 沿用的 `expected_hash`，在設定提交鎖內比對並寫入。`{readable:false, message}` 不含 hash。缺漏或非字串回傳「設定頁的資料已過期，請重新整理後再儲存。」；過期摘要回傳「設定已被其他人變更，請重新整理後再儲存。」，均不寫入設定。本指南這三組設定 RPC 共用上述拒絕訊息；遇到衝突請重新載入並確認內容。

```javascript
const snapshot = await rpc('odoo.access_get', {});
await rpc('odoo.access_set', { attachment_max_mb: 5, expected_hash: snapshot.hash });
```

個別員工透過管理員瀏覽器 RPC `odoo.agent_access_set {agent_id, permission_override?, act_as_requester?, acknowledge_risk?}` 調整；override 僅接受 `inherit`、`engine`、`read_only`，啟用請求者身分或放寬 override 須帶 `acknowledge_risk=true`。此操作只改這兩個欄位，重新確認有效的管理員工作階段，先寫稽核再儲存；稽核失敗不變更設定。`odoo.agent_config_get` 回傳這兩個欄位，原始／個人檔案設定寫入仍拒絕擴權，操作畫面在「員工編輯頁 → 整合 → Odoo」。

已有公司 Odoo URL／資料庫的安裝在升級時會一次將所有沒有自己 Odoo 帳號的既有正式 AI 補入 `company_key_agents`，記錄完成標記與升級提示，不更改權限模式。自身 Odoo 帳號設定不完整的 AI 不會加入，必須由管理員明確指派。 新 AI 不會自動加入，升級後請檢查清單。

同仁透過瀏覽器限定的 `me.odoo.status`、`me.odoo.connect {login, api_key}`、`me.odoo.test {}`、`me.odoo.disconnect {}` 管理連線。先讀 status 查看伺服器／資料庫；位址變更後，須在同一瀏覽器工作階段重新讀取再驗證。Connect 與 test 共用每位同仁每分鐘五次限制，包含失敗與格式錯誤。改密碼、登出所有裝置或停權後須重新輸入金鑰。管理員可用 `odoo.member_credentials.list`、`.revoke {user_id}` 列出／撤銷，但不能代填別人的秘密。

降回 v1.85.x 前，請移除 `[member_api_keys]` 的 `allow_conversation_content`、`allow_mcp_scopes`。舊版會將未知鍵視為整段無效，停用所有本人金鑰。v1.85 忽略 `[odoo_access]` 並退回全域 Odoo 帳號，新版公司帳號清單與拒絕政策不會保護降版後的安裝。

管理員登入儀表板後，可用 `member_keys.policy_get {}` 與 `member_keys.policy_set {allow_conversation_content?: bool, allow_mcp_scopes?: string[], acknowledge_risk?: bool}`；即使本人金鑰已停用仍可管理。兩者正常回傳 `{readable:true, enabled, allow_conversation_content, allow_mcp_scopes, available_mcp_scopes, risk:{conversation,mcp_scopes}}`。設定讀不到或格式錯誤時，讀取回傳 `{readable:false, message}`，儲存則拒絕。`[member_api_keys]` 若不是設定表，也視為讀取失敗並停用金鑰。不接受未知欄位或明確傳入的 `null`。

開放對話內容或增加工具使用範圍時，須帶 `acknowledge_risk:true`；縮減範圍不用。儲存前先寫入 `member_keys_policy_changed` 稽核紀錄，記錄失敗就不儲存。`config.raw.set`、`system.update_config`、`google.integration.set` 及所有一般設定儲存都不能放寬這兩項權限。備份還原與命令列匯入會移除擴大的權限並顯示提示，請管理員再透過專用設定確認。

`me.member_keys.list {limit?, cursor?}` 另回傳 `policy:{allow_conversation_content,allow_mcp_scopes}`。對話內容開關只管建立金鑰時的授權；工具權限則每次呼叫都取金鑰原有範圍與目前 `allow_mcp_scopes` 的交集。重新開放某範圍後，建立時已有該範圍的舊金鑰也會恢復使用。

`odoo.access_get {}` 在權限設定讀不到或格式有誤時，回傳 `{readable:false, message}`；此時 `odoo.access_set` 仍拒絕儲存。正常讀取與儲存的回應增加 `readable:true` 及 `follow_mode_impact:{avatars_with_personal_credentials,agents_acting_as_requester}`。兩個數字分別計算：已有分身且存有本人 Odoo 憑證的啟用中成員（包含待重新驗證的憑證），以及設定成代交辦人操作的 AI 員工。 這些數字僅供提示；計算失敗時，`follow_mode_impact` 為 `null`，讀取與儲存仍可成功，有效的設定變更仍會正常儲存。

## 排程來源驗證（v1.87.0 基礎）

執行來源蓋章沒有儀表板開關，也不能由 AI 員工填設定指定。系統會從實際排程工作取得來源；舊工作若無法確認擁有者或缺少私有來源收據，就不具備常設寄信授權資格。常設寄信設定與樣張確認已提供專用 RPC，操作介面另包交付。
## 通知紀錄設定

以下設定只在原始設定編輯器修改，沒有獨立設定卡片。

```toml
[channels]
record_outbound_notices = true

[redaction.sources]
outbound_notice = "on"
```

- `record_outbound_notices` 預設 `true`。只有布林值 `false` 會停止在對話中保留已透過通訊軟體送出的通知副本。網頁對話的交付不受影響，排程結果與提醒仍會照常送達。設定缺少、讀不到或格式錯誤時維持 `true`，因為這是紀錄偏好，不是授權閘。既有引用對照仍可使用。
- `outbound_notice` 預設 `"on"`。這項設定指定記錄已送出文字時，依落點對話擁有者的規則重新遮蔽。處理失敗時只存固定的內容未載入句子，不存原文。未啟用去識別化時保留原文。
- 來源模式接受 `on`、`off`、`selective`、`inherit`，以及既有的類別篩選設定表格式。只有 `on` 會重新遮蔽通知，其餘三種模式都讓原文通過。不認得的值由既有去識別化設定解析器拒絕。

排程結果、提醒、心跳檢查與符合條件的員工工作通知已接上這些設定。延後通知在實際送達時才記錄。網頁排程結果與提醒也會在寫入前重新去識別化名稱及內容；關閉記錄時，這些網頁通知也不再新增。去識別化失敗時只寫入內容已擋下的固定文字。

## 網頁對話任務寫回（v1.87.0 後端）

`[dashboard] task_webchat_writeback` 在設定可讀且缺少此鍵時預設開啟。設定無法讀取、格式錯誤或值非布林時停止寫回。僅管理員可透過 `system.update_config` 寫入此布林鍵（支援平面或巢狀參數）；變更會留下稽核，下一次送達時生效。`system.status.task_webchat_writeback` 提供生效值，切換介面尚未包含在本包。詳見[交辦任務](../../features/zh-TW/67-assigning-tasks.md#網頁對話任務寫回設定)。

## 寄信網域分類（`approval.confirm_policy`）

`internal_domains = ["example.com"]` 只有在所有收件人網域經 IDN、大小寫與尾點正規化後，都精確符合清單時才判為內部。子網域須另列，不接受萬用字元。空清單、缺少或無法判定的收件人，或任何一位不符合時，套用 `mail_external`；其餘套用 `mail_internal`。`mail_send` 檢查 To／Cc／Bcc，Gmail 使用 gateway 從 MIME 取得的完整收件人快照。兩類可設 `owner`（出廠值）或 `approver`，並在 `[approval.confirm_policy.agents."<agent_id>"]` 覆寫。設定讀取或驗證失敗時全部由指定的人核准；既有寄信本人確認與禁止自批開關仍有效。分類不開放直接執行或常設寄信授權。通用設定寫入器拒絕修改此表，專用設定 RPC／畫面由後續工作包提供。
## 需要確認的動作（v1.87 後端）

兩種版本的 `approvals.confirm_policy.get`、`approvals.confirm_policy.set` 都只接受目前有效的管理員儀表板工作階段。成員金鑰、系統呼叫、主管與一般同仁都不能讀寫設定表。安全設定頁的操作介面由後續工作包提供。

`get {}` 回傳公司設定與員工覆寫 `policy`、套用舊設定限制後的 `effective`、`readable`、`hash`、`mail_requester_approval`、`forbid_self_approval`、`fixed_categories`，不包含其他原始設定。讀不到或格式錯誤時顯示全部由指定的人核准。若 TOML 有效但設定表內容錯誤，仍提供 hash，讓管理員重新儲存設定表；檔案無法讀取或 TOML 損壞時，須先修復檔案。

`set` 接受 `{ expected_hash, policy, acknowledge_risk?: true }`，以 `policy` 整張取代 `[approval.confirm_policy]`。使用 `get` 回傳的 hash；設定已被別人修改時須重新整理。省略公司欄位會套用出廠值，省略員工覆寫會刪除覆寫，這些操作也可能構成放寬。送回讀取結果前，須移除由伺服器管理的 `loosened_ack`。

| 設定鍵 | 值與預設 |
|---|---|
| `mail_external`、`mail_internal` | `owner`（本人確認）或 `approver`（指定的人核准）；預設 `owner`，涵蓋 Gmail 寄出草稿，管理員可改回 `approver` |
| `chat_on_behalf` | `owner` 或 `approver`；預設 `owner` |
| `odoo_message` | `owner` 或 `approver`；預設 `approver` |
| `external_api`、`delete`、`purchase` | 固定 `approver` |
| `internal_domains` | 小寫完整 DNS 網域，精確比對；預設 `[]`，所有收件人視為外部 |
| `agents."<agent_id>"` | 覆寫七種動作欄位；省略的欄位繼承公司設定，員工 ID 必須有效 |
| `loosened_ack` | 伺服器記錄最近一次放寬的 `{ by, at }`，用戶端不得提供 |

任何由指定的人核准改成本人確認，都要帶 `acknowledge_risk: true`，包括移除覆寫後繼承較寬鬆的公司設定，以及變更網域後讓收件人的確認方式放寬。伺服器記下管理員與時間；收緊不需風險確認。專用 writer 以鎖與 hash 比對寫入，生效前先持久記錄稽核意圖，`approval_confirm_policy_changed` 包含 `by`、`before`、`after`、`acknowledged`。一般設定更新與原始編輯器拒絕變更此表。

`[security] mail_requester_approval = false` 會把兩種寄信強制改為指定的人核准；`forbid_self_approval` 會讓全部動作由指定的人核准。RPC 顯示限制後的結果，不會修改這些開關。`drive_write` 不在此表，請到「整合 → Google → 雲端硬碟寫入」設定。
## 去識別化設定 RPC（v1.87）

一致代碼設定使用僅限管理員的 `redaction.consistency.get/set`，預設為 `scope = "employee"`、`categories = []`。先取得目前的 `hash` 與 `risk_notice`，再傳入 `expected_hash`、`scope`、`categories`；儲存全公司範圍時，`acknowledge_risk` 必須包含完整風險文字。伺服器記下管理員與時間，在設定鎖內比對雜湊後寫入，並立即套用新的管理器。未知值，或身分、設定、金鑰、稽核儲存無法讀寫時，都拒絕變更。

`redaction.update` 的 `tool_egress.<tool>.restore_args = "user_supplied"` 只接受固定唯讀工具清單，預設關閉；`restore_form` 預設 `original`，也可設為 `normalized`。必須開啟 `user_input` 保護才會產生使用者輸入來源紀錄。原始編輯器拒絕修改一致代碼與使用者提供值的還原設定；`redaction.update` 也拒絕修改一致代碼設定。專用操作畫面另包實作。完整六項執行期檢查與限制見[資料來源](../../features/zh-TW/55-data-sources.md#使用者提供的查詢值)。


## 成員自建 AI（企業版，限管理員）

到「設定 → 進階 → 成員自建 AI」設定，總開關預設關閉。可調整每人上限（1～20，預設 1）、每位成員每小時建立嘗試次數（1～20，預設 3）及優先使用的公司帳號。建立失敗也計入每小時限制。未勾選帳號表示使用全公司帳號；指定帳號無法使用時，可能改用其他公司帳號。另受公司授權名額限制；能取得資料時，設定卡會顯示公司名額實際用量。

開啟、調高上限或放寬帳號池，必須先閱讀風險說明並勾選「我了解」。關閉或收窄可直接儲存；已建立的 AI 員工不受影響，會照常運作。設定讀不到時視為關閉；若儲存衝突，須重新讀取並確認目前設定。

到「範本」選公司範本，打開「開放成員自建」。內建、付費、團隊及未限定工具的範本不能開放。先檢視強制關閉的能力、禁用工具數量、每月花費上限及四項可選的保留權限，再勾選確認。範本修改後暫停開放，須由管理員重新檢視並開放目前版本；關閉不需確認。受保護模式下，成員改用「申請個人專屬員工」。

功能開啟時，成員頁會顯示每人的自建數。目前後端將預設每月花費上限固定為 1000 分；範本有更低上限時取較小值，尚未提供公司預設上限的可寫設定。此儀表板尚無自建 AI 與擁有者的管理清單，以及離職成員 AI 的清理介面：整合分支未提供管理員可讀取的正式清單 API。介面不會從成員綁定推測擁有者或自建來源。
