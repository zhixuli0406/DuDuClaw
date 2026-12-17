# 升級 v1.89.0 前準備通道路由

外部通訊軟體的一般訊息需要兩項設定。通道身分須連到已驗證、仍可登入的真人帳號，且該真人須在特定 bot、對話或 thread 有明確指定的 AI 員工與 Owner／Operator 權限。共用 bot 和專屬 bot 都適用。Telegram 的連結兌換與各通道的配對是建立信任的控制操作，還需補上對話路由才能開始傳訊息。有效的核准仍走原有的授權流程。

網頁對話依登入帳號可用的 AI 和對話所有權判定。成員未指定 primary 時可走既有的有權候選與手動選擇。公開 WebChat 依原有訪客授權，Odoo 訪客依 Odoo Live Chat 明確設定的預設或符合的分眾規則。

Google Chat 普通路由須有管理員為同一位成員建立的已驗證手動綁定。若啟用 Google 帳號自動辨識，預覽、套用及新版入口會拒絕互相衝突或無法查證的身分。只連結 Google 帳號無法建立路由。

新版 sessions.db 的匯入預覽會辨識完整且吻合的路由資料表結構。路由證明、接手權限與排程投遞回執留在來源主機，新主機仍依正常流程重建與核准授權。

## 預覽、備份與套用

1. 以主機管理員身分，對舊版資料的一致副本執行候選版的 CLI。當前 Gateway 可繼續使用。請使用 SQLite 的一致備份機制取得 `users.db` 和 `sessions.db`，以及同一次資料切點的主機設定、員工設定、`agent_bindings.json` 與已有的 `channel-routes-v1.json`。無法取得一致快照時，短暫停寫再複製，並保留資料原有權限。若啟用 Google 帳號自動辨識，也要納入同一切點的 `person_credentials/store.json`，並依原有規則保護憑證備份。
2. 先執行清冊預覽。它只列來源、通道、狀態與筆數。以成員的已驗證通道身分、通道管理員提供的 bot／對話 ID 和已授權的 AI 配對填寫計畫。計畫須包含此次生效的**全部**外部路由。未列出的既有路由會被移除，連結、白名單、Main 角色、主機預設和成員 primary 均不會自動轉成新路由。
3. 帶計畫再次預覽。檢查新增、修改和移除筆數。若 `blocked_rows` 有值，依從零開始的索引核對真人驗證、直接 Owner／Operator 權限和員工狀態。妥善保管、限制計畫檔權限。清冊和回執可以用於交接，計畫檔含私人識別資料，應留在受控的營運目錄。
4. 正式切換前停止舊 Gateway 和其他會編輯通道設定的程序，先確認備份完好。在實際資料目錄重新預覽、確認差異，再套用該次預覽 SHA-256。若權限或路由版本已變更，重新預覽。套用後保存回執，啟動新版，再用隔離合成資料驗收所用的通道。
5. 重試使用同一操作 ID、計畫檔及原確認摘要。回執的 `state` 為 `current` 時代表該操作仍生效。若原操作已被更新或已回滾，工具分別回傳 `superseded` 或 `rolled_back` 與當前版本，`apply` 會以非零狀態結束。操作 ID 只能用於同一份計畫。復原只接受仍是當前版本的操作，並產生新的版本及復原回執。復原只還原路由表，停權、撤銷身分、解除權限或已封存員工仍會被拒絕。若要回到舊二進位，先維持外部入口停用並用備份驗證復原；舊二進位使用舊版路由行為。

```sh
/path/to/candidate/duduclaw route-upgrade preview --home /private/consistent-copy
/path/to/candidate/duduclaw route-upgrade preview --home /private/consistent-copy --plan /private/channel-plan.json
/path/to/candidate/duduclaw route-upgrade preview --home /private/gateway-data --plan /private/channel-plan.json
/path/to/candidate/duduclaw route-upgrade apply --home /private/gateway-data --plan /private/channel-plan.json --confirm '<preview_digest>'
/path/to/candidate/duduclaw route-upgrade rollback --home /private/gateway-data --operation 'synthetic-upgrade-01' --revision 1
```

```json
{
  "operation": "synthetic-upgrade-01",
  "bindings": [
    {
      "subject": {
        "channel": "telegram",
        "account": "telegram|1234",
        "conversation": "telegram:42",
        "sender": "42"
      },
      "user": "synthetic-member-id",
      "agent": "support"
    }
  ]
}
```

## 路由欄位

| `channel` | `account` | `conversation` | `sender` |
| --- | --- | --- | --- |
| `telegram` | 狀態標籤、`\|`、Telegram bot ID。共用標籤為 `telegram`，專屬為 `telegram:<AI ID>` | `telegram:<chat ID>` 或 `telegram:<chat ID>:<topic ID>` | 真人 Telegram user ID |
| `discord` | Discord application ID | `discord:<channel ID>` 或 `discord:thread:<thread ID>` | Discord user ID |
| `slack` | 狀態標籤、工作區 ID、bot user ID、app ID，以 `\|` 相隔 | `slack:<user ID>`、`slack:group:<channel ID>` 或 `slack:thread:<channel ID>:<timestamp>`。原生 `/ask` 用 channel ID | Slack user ID |
| `line` | webhook 的 `destination` | `line:<user、group 或 room ID>` | LINE user ID |
| `googlechat` | Chat app 的服務帳戶 client email | `googlechat:spaces/<space ID>` 或該值加上 `:thread:<完整 thread 資源名稱>` | 已驗證的 `users/<ID>` |
| `whatsapp` | WhatsApp Business phone number ID | `whatsapp:<wa_id>` | 發訊者 wa_id |
| `feishu` | 已配置的 Feishu app ID | `feishu:<chat ID>` | 發訊者 open_id |
| `teams` | Bot Framework app ID、冒號、Teams tenant ID | `teams:<conversation ID>` | 帶有 Entra 物件識別的 Teams 發訊者的 `from.id` |
| `wecom` | WeCom corp ID、冒號、應用程式 AgentID | `wecom:<FromUserName>` | WeCom FromUserName |
| `dingtalk` | DingTalk app key，須與 robotCode 相同 | `dingtalk:<conversationId>` | senderStaffId，有提供時優先使用，否則採 senderId |

群組和 thread 各自授權。Discord 父頻道啟用自動建串時，符合父頻道政策的已綁定發訊者，可用當次訊息建立新串。Gateway 以 Discord 回傳的串 ID、父頻道和伺服器驗證來源，授予同一 bot、同一真人、同一 AI 使用該串。已存在的其他串仍可在計畫內明確授權。撤銷父路由或關閉自動建串後，原先繼承的授權會失效。建立結果不確定或驗證失敗時，Gateway 會停止傳送，並保留建串回執供管理員核對該串是否存在。

Discord 的 `/agent` 與員工選單可供有「管理伺服器」權限的成員儲存既有伺服器偏好。當前對話仍依已套用的 application ID、對話或 thread、發訊者與 AI 員工綁定。要改綁時，由主機管理員編輯完整計畫，保留其他路由，依上方流程預覽及套用。再核對回執的 `state` 和 `current_revision`，並用該 app、對話及已驗證成員的正常訊息確認實際回覆的員工。

首次收到已授權的一般訊息時，只有會話已記錄相同通道、bot、對話、發訊者、真人和 AI 所有權才會續用歷史。無法證明舊會話所有權，或綁定已換人、換 bot 或換 AI 時，Gateway 會封存舊紀錄並在原入口建立新會話。請保留既有備份，依組織政策處理封存紀錄、舊佇列和附件。若需要封存 AI 員工，先解除或改綁通道計畫、共用 bot 連結、Discord 或 Odoo 的既有引用，以及主機預設。

Teams 的回覆目的地須與已簽章的 Connector 位址相符。WhatsApp 附件只從 Meta 的附件端點下載。若收到重新導向或另一個端點，Gateway 會略過該附件。

## 延後的 Discord 目標通知

舊版純文字目標通知若缺原路由證明，Gateway 會先把原內容保存到主機資料目錄下的私有 `notify-review-v189`，並以雜湊登記待查證。通知不會自動補送。若保留或登記失敗，原佇列保持原狀，待修復儲存後再處理。

無法解析的佇列行會留在原檔，跳過投遞，等待具主機資料存取權的管理員處理。

回到舊版二進位前，先停止 Gateway 及其他佇列寫入程序，備份 `notify_queue.jsonl`、`notify-review-v189` 及 `sessions.db`。須先確認主動佇列沒有缺原路由證明的 Discord 目標通知，也沒有無法辨識的資料行。尚未釐清時請維持外部入口與投遞停用。勿將保存檔或未經核對的舊佇列備份還原到主動投遞佇列。

## 控制處理與復原

在已綁定的對話中，通道管理員仍可在模型設定有誤時使用安全指令停止或恢復該對話。

DingTalk、WeCom、Teams 與飛書的已驗證控制事件會先寫入回執並重查授權，再回應 webhook。一般訊息等處理結果已寫入回執才回成功。若回應窗口內尚未完成，供應商可重送同一事件，Gateway 以應用程式、對話、發訊者及事件識別碼去重。一般訊息與控制指令分開排隊，等待核准的對話仍可收到核准指令。Teams 多租戶設定仍以實際 app 與 tenant 組合查找綁定。

回執保存雜湊及固定操作種類。總量上限和未結案上限都會使新事件收到 503。查詢容量可確認是哪一項達到上限。未結案達上限時，請先核對並處理待結案事件。總量達上限時，可依下方流程擴容。已存在的事件仍依原回執去重。控制回執及 Discord 建串回執屬營運資料，應隨主機資料備份。

- 用 `duduclaw route-upgrade control-receipts --home /private/gateway-data` 讀取待核對回執。以 `--event '<event>'` 可查單筆，並讀回查證結論。先在原通道核對操作結果，停止 Gateway 後用 `duduclaw route-upgrade reconcile-control --home /private/gateway-data --event '<event>' --confirm '<confirm>' --observed applied` 確認已生效。確定尚未生效且要結束原事件時，使用 `--observed abandoned_not_applied`。兩種結果均保留去重回執。如需執行新操作，請以新事件提交。
- `discord-thread-routes.db` 的 `thread_receipt` 記錄父頻道、訊息和已知串 ID，`thread_attempt` 記錄此次嘗試的標題。建串後撤權時，Gateway 只封存可確認由本次嘗試建立的串，Discord 確認後寫入 `thread_compensation`。若 `creating` 或 `needs_reconciliation` 缺少補償回執，請在 Discord 核對串 ID、父頻道及本次標題，再保留、封存，或透過路由計畫明確授權已確認的串。
- Odoo Live Chat 會暫停仍在 `invite_pending` 的對話。管理員先核對 Odoo 內是否已加入人工客服，再決定維持人工接手或從 Live Chat 管理頁恢復 AI。

### 擴充控制回執容量

先在 Gateway 所在主機查詢容量。此查詢可在 Gateway 運行時執行，會列出目前總量、剩餘筆數、未結案筆數與兩種上限。

```sh
duduclaw route-upgrade control-receipt-capacity --home /private/gateway-data
```

停止 Gateway 並保留最新一致備份，然後預覽擴容。每次確認增加 262,144 筆，最高可擴至 2,097,152 筆。預覽列出新上限、資料磁碟須有的可用位元組數，以及 `proposal.confirmation`。可用空間檢查採每一個擴容後尚可使用的名額 4 KiB，再加 64 MiB 的預留空間。

```sh
duduclaw route-upgrade control-receipt-capacity --home /private/gateway-data --preview
duduclaw route-upgrade extend-control-receipt-capacity --home /private/gateway-data --confirm '<proposal.confirmation>'
duduclaw route-upgrade control-receipt-capacity --home /private/gateway-data
```

擴容會在同一個耐久交易內，重驗資料目錄、預覽時的回執快照與可用空間，再寫入容量回執。回執、未結案工作和去重索引會保留。若套用期間中斷，可用原確認摘要重試。`already_applied` 表示同一份擴容已生效，`superseded` 顯示當前容量與原容量回執。若預覽失效或空間不足，請查詢原因並重新預覽。確認容量後啟動 Gateway。若已到產品支援的最高總量，容量查詢會顯示 `can_extend: false`。請保留回執，交由 Gateway 管理員處理後續容量規劃。

公司 Odoo 連線若選用 JSON-2 唯讀，Live Chat 需要獨立配置經授權的舊版 bot 帳號與 bot 金鑰。原有使用舊版 RPC 的部署可繼續使用既有 Live Chat 連線。
