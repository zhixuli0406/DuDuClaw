# DuDuClaw 特色功能介紹

> DuDuClaw v1.89.0 | 最後更新：2026-12-25

本目錄收錄 DuDuClaw 各項特色功能的詳細介紹。每篇文章以設計理念、系統行為與運作流程為主軸：面向想深入了解「系統如何運作」的開發者，無需閱讀原始碼。

---

## 功能索引

| # | 文章 | 一句話摘要 |
|---|------|-----------|
| 1 | [預測驅動演化引擎](01-prediction-driven-evolution.md) | 90% 的對話以零 LLM 成本完成演化 |
| 3 | [信心路由器與本地推論引擎](03-confidence-router.md) | 智慧模型選擇，節省 80% 以上 API 費用 |
| 4 | [檔案式 IPC 訊息匯流排](04-file-based-ipc.md) | 結構化跨 Agent 委派 + TaskSpec 工作流 |
| 5 | [安全防線](05-security-defense.md) | 四道現役守衛各跑在哪裡，以及它們都擋不住什麼 |
| 7 | [多帳號輪替與跨供應商容錯](07-account-rotation.md) | 跨 Claude/Codex 的認證資料智慧排程 |
| 8 | [瀏覽器自動化與 Computer Use](08-browser-automation.md) | agent 自行選擇的兩個抓取工具與可選的瀏覽器 server，加上透過九個 `computer_*` MCP 工具驅動的電腦操作 session；沒有自動路由器 |
| 9 | [行為契約與紅隊測試](09-behavioral-contracts.md) | 可機器執行的 Agent 行為邊界 |
| 10 | [認知記憶系統](10-cognitive-memory.md) | 仿人腦記憶設計，具備遺忘曲線 |
| 11 | [Prompt 預算強制](11-token-compression.md) | 估算 prompt、走三個階段，不然就拒絕 |
| 12 | [產業模板與 Odoo ERP 橋接](12-industry-templates.md) | 開箱即用的商業智慧 |
| 13 | [Multi-Runtime Agent 執行](13-multi-runtime.md) | Claude / Codex / Grok / OpenAI-compat 等多種後端統一（Gemini CLI 已移除） |
| 14 | [語音管線](14-voice-pipeline.md) | 兩條分開接線的 STT／TTS 路徑：fail-closed 的 HTTP 端點與寫死供應商的 Telegram handler |
| 15 | [Skill 生命週期引擎](15-skill-lifecycle.md) | 6 階段自動化技能萃取與管理 |
| 16 | [Session 記憶堆疊](16-session-memory-stack.md) | Instruction Pinning + Snowball Recap + Key-Fact Accumulator |
| 17 | [Wiki 知識分層](17-wiki-knowledge-layer.md) | L0-L3 四層信任加權知識，自動注入系統 prompt |
| 19 | [Agent Client Protocol (ACP/A2A)](19-agent-client-protocol.md) | `duduclaw acp` 說 Agent Client Protocol v1，供 IDE 面板（Zed / JetBrains / nvim）使用；`duduclaw acp server` 是 A2A stdio 介面 |
| 20 | [記憶智能](20-memory-intelligence.md) | 時序事實 + Reflexion 迴圈 + 批次擷取（v1.19.0） |
| 23 | [Autopilot 規則引擎](23-autopilot-engine.md) | 事件驅動自動化 + 斷路器 |
| 24 | [任務看板與活動動態](24-task-board.md) | Agent 即隊友的任務管理 |
| 25 | [身分解析](25-identity-resolution.md) | WikiCache / Notion / Chained 供應器（RFC-21 §1） |
| 26 | [MCP HTTP/SSE 傳輸](26-mcp-http-sse.md) | Bearer 認證 REST + SSE 端點（W20） |
| 27 | [一次性 PTY 呼叫](27-pty-pool-runtime.md) | 給需要真終端機的 CLI 一個 PTY；連線池已於 2026-09 移除 |
| 28 | [即時執行分支（Live Forking）](28-live-forking.md) | 並行分支與 AI 評審；複本篩選、保留分支實際採用及測試逾時清理 |
| 29 | [演化事件](29-evolution-events.md) | 黑盒紀錄器，批次 + 重試遞送 |
| 30 | [自訂儀表板小工具](30-custom-widgets.md) | AI 引導或原始 HTML 的儀表板卡片，沙箱內執行 |
| 31 | [辦公文件套件](31-office-document-suite.md) | 真實 docx/xlsx/pptx/pdf 產出：DELIVER 交付協定、歸檔與預覽 |
| 32 | [專家包](32-expert-packs.md) | 可安裝的 AI 團隊：內建目錄、LLM 引導自製、部門×階級組織對位 |
| 33 | [OS 感知與主動關懷](33-os-native-perception.md) | 檔案監看＋前景感知 → 足跡記憶、關懷檢查、一鍵自動化 |
| 34 | [自主目標迴圈](34-goal-loop.md) | /goal → MAV 驗收，記錄逐輪狀態與成本；週報存活表明示樣本限制 |
| 35 | [照片 → 桌寵](35-photo-desktop-pet.md) | 本地照片轉像素桌寵：Codex Pets 動作表＋漫遊引擎 |
| 36 | [錄製 → 技能](36-recording-to-skill.md) | 瀏覽器/桌面錄製蒸餾成審批制 SKILL.md 草稿 |
| 37 | [部門與階級隔離](37-delegation-isolation.md) | 組織邊界委派政策：階級 / 部門 / 白名單強制 |
| 38 | [自主進化 v3：AEE + Playbook](38-aee-playbook-evolution.md) | 自主進化引擎(以閘道/評估二分法組織的行為規則) |
| 39 | [校準式預測 + held-out 學習閘](39-calibrated-forward-model.md) | 合理計分校準＋樣本外規則晉升 |
| 40 | [通知治理](40-notification-governance.md) | 跨通道的通知治理 |
| 41 | [常駐感知＋訊號喚醒](41-resident-sensing.md) | 外部資料流只在規則命中時才喚醒 AI 員工 |
| 42 | [真人接手對話](42-human-takeover.md) | 人工接手（支援 `/takeover` 生命週期，選用） |
| 43 | [Telegram 審批詳情卡](43-telegram-miniapp.md) | 在 Telegram 內展開審批詳情卡（預覽版，預設關閉） |
| 44 | [工作狀態（Working State）](44-working-state.md) | 每個 AI 員工跨喚醒的唯一權威狀態，解決幽靈記憶問題 |
| 45 | [本地模型市集](45-local-model-marketplace.md) | 依用途選擇、硬體適配綠黃紅燈、一鍵安裝與 MoE 雙軌 |
| 46 | [信念迴圈](46-belief-loop.md) | 對外部世界的結構化預測，與實際對比計分 |
| 47 | [信箱](47-agent-mail.md) | 每個 AI 員工獨立的郵件收件夾，待寄件夾中的回覆需人工確認才送出 |
| 48 | [目標意圖路由器](48-goal-intent-router.md) | 聊天通道察覺交辦意圖後提議建立目標，絕不自動建立 |
| 49 | [程式碼安全稽核](49-code-security-audit.md) | `duduclaw secaudit`：靜態掃描器＋AI 深度稽核＋對抗式覆核＋沙盒 PoC |
| 50 | [DuDuClaw OS 值班機](50-duduclaw-os-appliance.md) | 可開機的值班機映像：區網儀表板引導、裝置頁、sysd 權限分離、webhook relay |
| 51 | [DuDuClaw OS 快捷鍵總表](51-os-keyboard-shortcuts.md) | DuDuClaw OS 全部快捷鍵：compositor 全域綁定、殼 UI、首次設定、鎖定畫面 |
| 52 | [DuDuClaw OS 桌面版](52-desktop-edition.md) | 人與 AI 共用一台機器：影子工作區、人輸入永遠優先、明確交還、共駕預設關閉 |
| 53 | [裝置上的本地模型](53-local-models.md) | 六個查證過的 GGUF，一鍵下載、一鍵啟用；預設 hybrid，速度誠實不灌水 |
| 54 | [微調與後訓練](54-finetune.md) | 資料在這裡整理、訓練到別的 GPU 上跑、GGUF／LoRA 再收回來，這台機器不做訓練 |
| 55 | [資料來源與原生資料庫連接器](55-data-sources.md) | 任何 `db_field` 規則都能指向的登錄表，讓客戶自接的外部 MCP server 也去識別化的 proxy，以及第一方的唯讀 PostgreSQL／MySQL／SQLite 連接器 |
| 56 | [團隊即員工（Team-as-Agent）](56-team-as-agent.md) | 一位員工內部分 規劃／執行／審核／合成 四個角色，各自綁定自己的 runtime 與模型。開關預設開啟，但要在 `[team.roles]` 指名第二家廠商才會真的成團；可拆性閘逐任務判定，角色之間交換 TaskPacket 而不是逐字稿 |
| 57 | [UCCI 校準串接](57-ucci-calibrated-cascade.md) | 實驗性、需主動開啟的本地路由層：以 isotonic 校準的 router，依 token margin 不確定度決定 LocalFast→LocalStrong→雲端的升級，取代舊的 post-hoc 信心閘；離線擬合，預設關閉 |
| 58 | [夜間引擎](58-night-engine.md) | 閒置時段的記憶整理：四個子階段（兩個確定性、兩個走輔助模型）、每 pass 花費上限與每日斷路器，兩道各自獨立的開關預設全關；有成果的整理會顯示於 Activity Feed |
| 59 | [本機 proxy](59-local-proxy.md) | `duduclaw proxy`：OpenAI 相容的 localhost 端點，讓 Aider／Cline／Codex 借用帳號池；強制 Bearer、預設綁 loopback，並誠實揭露訂閱制 OAuth 席次無法轉發 |
| 60 | [Discovery 探索](60-discovery.md) | 核准工作區探索、預算與樹狀帳本、雜湊驗證成品、零 LLM held-out 策略比較；整合驗證中 |
| 61 | [Odoo 網站線上客服](61-odoo-livechat.md) | AI 員工以客服人員身分回覆 Odoo 線上客服訪客；分眾規則決定每位訪客由誰回覆；真人接手與轉接 |
| 62 | [用 @ 呼叫 AI 員工](62-calling-ai-staff.md) | 用 `@名字` 把一則訊息交給別位 AI 員工，只叫得到有權限的員工；WebChat、LINE、Telegram 的 @ 名單；先點名再交辦；只回提及的群組 |
| 63 | [文件知識庫](63-knowledge-base.md) | 公司文件依集合存放、各集合自訂權限（使用者、部門、AI 員工、通道）；沙箱內解析、可標出頁碼與列號的關鍵字搜尋、唯讀 `knowledge_*` MCP 工具、`duduclaw knowledge eval` |
| 64 | [思考過程顯示](64-thinking-display.md) | WebChat 對每個 runtime 都顯示即時思考計時；登入的 dashboard 使用者可看遮蔽、截短後的思考摘要；通訊軟體永遠收不到 |
| 65 | [思考內容從哪裡來](65-thinking-sources.md) | 哪些 runtime 會回報思考（Claude CLI、Codex、OpenAI 相容 API、Anthropic Direct API）、各顯示什麼、請求什麼時候會改 |
| 66 | [通訊軟體的思考顯示](66-thinking-in-messaging-apps.md) | Telegram、Discord、Slack、Teams、LINE 等平台上的計時與遮蔽後摘要；`[thinking] channel_audience`／`channel_group_display` |
| 67 | [在聊天裡交辦任務](67-assigning-tasks.md) | `/交辦 @員工 任務`（`/assign`）以發話者名義建立目標任務，只能交辦給有權限的員工；進度回到原對話；`/交辦 狀態`；「目標」頁的「我交辦的」；dashboard 交辦入口改開新對話，任務頁仍可透過直接連結開啟 |
| 69 | [資料外送防護](69-egress-guard.md) | v1.77.0：每回合 MCP 私人讀取紀錄、外送核准與常設授權限制 |
| 70 | [對話憑證稽核](70-credential-audit.md) | 憑證中繼資料、依路由登錄持有者、遮罩與 Admin 查閱 |
| 72 | [群組近期對話](72-group-context.md) | 逐群啟用的短期保留、員工讀取權限與 Discord 可選名單 |
| 73 | [會議逐字稿](73-meeting-transcripts.md) | 錄音／錄影轉為臺灣繁體中文，附時間戳與選用講者標籤 |
| 76 | [組織圖編輯](76-org-chart-editing.md) | 調整回報對象與部門：管理員確認前後後直接套用，經理提出申請由管理員核准；共用的循環／存在／部門檢查；`org.*` RPC 與組織圖頁面的「調整位置」面板（v1.81.0） |
| 77 | [原生 Linux 受保護模式（預計在之後的版本提供）](77-protected-mode.md) | 目前版本無法使用。每位 AI 員工在原生 Linux 使用自己的帳號與執行環境：個人與共用員工、連接器、註銷／還原／接手／清除規則、錄製開關與實機驗收狀態 |
| 78 | [完成說法檢查](78-action-claim-check.md) | 聊天回覆說已寄信、已建立活動或任務、已寫入試算表或文件時，對照同一段對話的工具紀錄；預設附上只給內部人員看的提醒，`[action_claims] mode = "shadow"` 只記錄 |
| 79 | [管理員 AI 設定](79-admin-ai-settings.md) | 批次修改日常設定，僅提案者可在儀表板確認 |
| 81 | [AI 帳號、模型清單與模型等級](81-ai-accounts-and-model-tiers.md) | 帳號依廠商分組，列出各帳號可用模型、本月用量與預算；廠商每月預算；Codex 使用公司 API 金鑰；只列有帳號模型的選單；企業版模型等級與成員、部門上限（v1.88.0） |
| 82 | [公司工具](82-company-tools.md) | 內建整合與第三方工具合成一張清單：公司啟用、指派給 AI 員工、公司共用或每位同仁授權、「我的連線」的工具帳號、權限表的第三方工具列；取代「整合」頁與應用市集（v1.88.0） |
| 83 | [接續原生對話](83-native-session-resume.md) | Codex 與 Grok 員工接續自己的工作階段，只送新的一輪；限管理員設定、限有沙箱的員工，加密保存、改回完整帶入的原因、刪除時機與 Grok 舊紀錄清除（v1.88.0） |
| 84 | [AI 主動詢問](84-owner-ask.md) | `ask_owner` 問題卡（2～4 個選項與預設）、逾時處理、管理員設定、首頁統計、`goal_ask` 棄用（v1.88.0） |
| 85 | [AI 回覆邊寫邊顯示](85-answer-streaming.md) | 網頁對話與主控台邊寫邊顯示回覆，動作前的文字收進「工作過程」；支援的引擎、公司與個別員工開關、改用備援與安全規則時的重設、限制（v1.88.0） |
| 87 | [Google 帳號自動建置與分步卡片引導（預計於 v1.90.0 提供）](87-google-auto-setup.md) | 預計於 `v1.90.0` 提供（預發佈規格・`v1.89.0` 尚未開放）：`RM-247` 有頭瀏覽器三個人工節點自動建置、Zero-Exposure 機密遮蔽、封閉 `BrowserFamily` Tauri 原生啟動器（`google_headed_browser_*`）與個人／企業版 Fail-Closed 移交機制 |
---

## 補充文章

| 文章 | 一句話摘要 |
|------|-----------|
| [Live Forking 使用情境](live-forking.md) | 28 的使用情境姊妹篇：什麼時候該用、什麼時候別用，以及跟 `duduclaw eval` 的差異 |
| [ERP / CRM 支援矩陣](erp-support-matrix.md) | 業務與客戶對談用的一頁覆蓋範圍速查表 |

---

## 完整功能清單

所有功能（不限特色功能）的完整清單，請參閱 [feature-inventory.md](feature-inventory.md)。
