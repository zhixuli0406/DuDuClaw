# TODO: 其餘通道的引用/回覆上下文缺口（全通道掃描結果）

> 狀態：Open · 類型：功能缺口（平台）· 優先：Medium
> 來源：2026-08-12 修 [TODO-telegram-reply-context.md](TODO-telegram-reply-context.md) 時的全通道同類掃描。
> 已修：Telegram / Discord / Slack（分享訊息）/ Teams（blockquote）；LINE／WhatsApp 支援本機已有訊息對照的引用（165-P9，目標測試與活體待驗證）。
> 本文件追蹤剩餘項——共同點是**需要額外 API 往返、平台根本不給內容、或需要前端配合**，
> 不適合和零成本修復混在同一批。

## 統一格式（已存在，直接複用）

`channel_format::format_quoted_context(who, excerpt)` + `QUOTED_SELF_LABEL`（bot 自己的訊息）。
所有後續修復一律走這個 helper，勿再各自發明格式。

## 剩餘缺口清單

### 需額外 API 往返才拿得到內容（P2）

| 通道 | 平台欄位 | 現況 | 修法 |
|------|----------|------|------|
| LINE | `message.quotedMessageId` | 已接本機 `message_session_map`；只取同通道帳號、同基底對話的可見且未撤回訊息 | 165-P9 實作待驗證：一般回覆與入站訊息記錄平台 id；已有通知收據也可引用。查不到（包括 `/new` 後）固定標示「使用者引用了一則較早的訊息，內容無法取得」。未叫 bot 的群組訊息不新增 session 紀錄。 |
| WhatsApp | `message.context.id` | 已接同帳號、同對話的本機收據；平台不附引用本文 | 165-P9 實作待驗證。命中時帶入原文，查不到保留既有「WhatsApp 未附引用原文」提示；轉發與 `/` 指令維持既有處理。 |
| Feishu | `message.parent_id` / `root_id` / `thread_id` | 只收 `content`，未宣告 | `GET /im/v1/messages/{id}` 拉原文；注意租戶權限 scope |
| Google Chat | `message.quotedMessageMetadata` | 165-P10 已接驗證快照、本機 app 收據與受限 `spaces.messages.get`；實作待驗證 | 同 space／thread／session／app，5 秒、256 KiB、每輪一次；失敗固定占位。bot 無本機收據不取原文；快照欄位與真機待驗證。 |
| Slack（thread 深度） | `conversations.replies` | thread_ts 只當 session key；thread 內歷史靠 session 記憶 | 使用者在 bot 未參與過的舊 thread 中 @bot 時看不到前文——評估首次進入 thread 時抓 N 則歷史 |
| LINE | `message.quotedMessageId` | 已接本機 `message_session_map`；只取同通道、同基底對話的可見且未撤回訊息 | 165-P8 實作待驗證：一般回覆與入站訊息記錄平台 id；已有通知收據也可引用。查不到（包括 `/new` 後）固定標示「使用者引用了一則較早的訊息，內容無法取得」。未叫 bot 的群組訊息不新增 session 紀錄。 |
| Feishu | `message.parent_id` / `root_id` / `thread_id` | 165-P11 已接父訊息 API 與具範圍收據，待測試／活驗 | 核對租戶、聊天、根訊息與討論串；非文字占位，錯誤使用固定無法取得提示。 |
| Google Chat | `message.quotedMessageMetadata` | 只用 `thread.name` 掛回覆 | `spaces.messages.get` 拉原文；同時評估 thread 歷史（`spaces.messages.list`）要不要抓 |
| Slack（thread 父訊息） | `conversations.replies` | 165-P11 已接一則父訊息，待測試／活驗 | workspace、channel、thread 與目前員工 session 限定；API 失敗不加區塊。N 則歷史不在本包範圍。 |

### 平台不提供引用資訊（記錄在案，無法修）

- **WeCom（企業微信）**：被動訊息 XML 不含引用內容。
- **DingTalk（釘釘）**：機器人 callback 不帶引用原文。

### 需自訂 schema / 前端配合（P3）

- **WebChat**：`ChatMessage::UserMessage` 無 reply/quote 概念——需擴充 WS schema + dashboard 前端 UI（長按引用）。

### 其他同族

- **Email**：`InboundEmail` 未解析 `In-Reply-To` / `References` header，郵件串聯完全斷裂（email.rs:64）。
- **Telegram 引用照片**（原修法第 3 步選配）：`reply_to_message.photo` 目前給文字占位；可比照現有 photo 附件流程下載最大尺寸，讓「引用一張圖問問題」成立。
- **ACP `message_send.rs`**：`taskId` 多輪延續回 `-32004 Unsupported` 是刻意設計限制（非缺漏）；若日後開 A2A 多輪再一併考慮引用語意。

## LINE／WhatsApp 本機引用限制（165-P9）

LINE／WhatsApp 的一般引用會帶入已儲存的 bot 回覆、自己先前的訊息，以及已有送出收據的通知。審批卡引用加「同意／拒絕」仍走既有審批流程。引用原文會剝除通知封套、隱藏連結代碼與驗證碼，再以跳脫的資料區塊交給 AI；本文上限 2000 位元組。缺少對照、已隱藏、已撤回、正在等待交付或已清除的訊息不帶入原文；舊版對照不回填。

165-P9 將 LINE／WhatsApp 送出收據接入通知落帳；只在送達且有原文列時建立引用對照。帳號範圍與平台 id 一起形成精確鍵，舊版未綁帳號收據不回填。LINE 換 token 後舊鍵失效；WhatsApp 依接收電話號碼 ID 隔離。Google Chat 仍待 P10。真實 LINE／WhatsApp 平台與 LINE 審批回歸尚未驗證；本文件仍追蹤其他通道缺口，不整份結案。
cron、提醒等通知的實際留痕由各送出工作包接線；僅有平台送出紀錄而未保存 `session_message_id`，不能取得原文。WhatsApp 在 P8 只建立收據與入站對照，尚未啟用引用原文解析。Google Chat 的 P10 解析已另行接線，限制見[通道對話紀錄](../features/zh-TW/80-channel-conversation-record.md#google-chat-引用訊息)。真實 LINE 平台與審批回歸尚未驗證。

## 測試計畫（實作時逐通道比照 Telegram）

- [ ] 單元：帶引用欄位的 payload 能反序列化且 input 前置引用區塊。
- [ ] 單元：無引用時行為與現況 byte-identical。
- [ ] 活體：真機引用 bot 訊息追問，agent 覆述得出被引用內容。

## 文件同步（實作時）

- `CHANGELOG.md` → `Added`/`Fixed` 對應條目；本檔逐項打勾，全清後改狀態 Resolved。
