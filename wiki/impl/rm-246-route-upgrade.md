# RM-246 通道路由與升級

本輪固定基準為 `a808a9e310889cc16662c4a933868ada55ccce78`，開工於 `2026-12-15T14:55:17Z`。起始工作樹乾淨，核對本地 `origin/main` 為 `a536cab4e8faf2b9ff393442d0383dd3a82a9b8c`。依第一輪研究、Daybreak Blue 在固定基準的四項結論及 Owner e3472 的兩項產品決策執行。使用合成資料，未部署、推送或連接客戶通道。

## 實作與切換

- `duduclaw route-upgrade preview` 在候選 CLI 的離線啟動分支進入，可讀舊版資料副本。顯示設定來源、筆數、狀態和修正提示。帶入管理員手寫計畫時，列新增、移除、變更數、受阻索引與確認摘要。Dashboard 繼續提供管理員唯讀預覽。兩個入口都不輸出真人、對話內容、憑證或通道帳號。
- `apply` 驗管理員手動選定的通道、bot、對話、發訊人、已驗證組織帳號和員工權限。套用一份完整路由表，以 authority writer、目標檔鎖及 SQLite IMMEDIATE 鎖防止並行寫入。以原子替換發布新設定、前一版及操作回執，重試對應同一操作與摘要。復原寫入新世代，只接受仍為當前的操作，並持續使用當前身分與員工狀態。
- `general.default_agent`、Main 角色、`allowed_channels` 與通道白名單保留各自用途。明確外部路由由專用入口檢查，CLI 及背景工作沿用既有 resolver。成員可以空 primary 建立，或清除沒有 avatar 的成員的 primary。現有 avatar 所有權及與 primary 的鎖定維持原契約。WebChat 使用已有的登入授權及候選選擇。
- `agent_bindings.json` 中有效的已兌換路由及仍有效的邀請會阻止封存。與新路由、主機預設、Discord、Odoo 參照一起在既有權威寫鎖內檢查。檔案無法讀取或解析時拒絕封存。管理員先解除或改綁再封存。
- 入口處在最早能證明來源的地方取得路由。Telegram 與 Slack 只將取得路由的普通事件交到模型佇列。LINE 與 Google Chat Pub/Sub 的持久事件含路由與 ACL 世代。重試重驗相同世代，舊事件或撤銷後重播由入口隔離。共用回覆入口重驗目前授權和目標，媒體路徑另驗下載及落盤，回覆附有路由交付檢查。
- Telegram 群組的標註和路由不讀私人綁定；附件先驗授權再查 `getFile`，實際下載與落盤前各自重驗，進模型之前再驗一次。共用附件預檢對 `TurnDecision::Reply` 核對當前處理目標、存在的 session owner 與發訊者呼叫權限。找不到或不符即跳過附件。

## 支援通道與需要驗收的接線

| 通道 | 本輪實際入口 | 待驗 |
| --- | --- | --- |
| Telegram | long poll 入口、群組／論壇 topic、共用和專屬 bot、`/ask`、原生媒體、配對／綁定及有權控制 | 合成驗簽迴圈、發訊權撤銷與舊新路由媒體案例、既有控制套件 |
| Discord | Gateway 實際頻道／thread 回查、真人、一般事件、`/ask`、附件與出站守門 | thread 建立及舊設定相容。嚴格入口目前不從父頻道自動建串 |
| Slack | Socket Mode bot 身分、DM、各頻道／thread、`/ask` 與附件；佇列攜帶已授權路由 | Slack app 設定對應及授權群組控制的完整合成入口 |
| LINE | 簽章 webhook 拒絕前不保存一般 payload；持久 snapshot、dispatch、late delivery 全部查驗世代 | 原有可併單的訊息在此版逐筆派送。重送、停機後恢復和操作員重試需驗 |
| Google Chat | 已驗證 HTTP、Pub/Sub 以平台回查取得權威發訊者；space／thread、附件與排程重驗 | HTTP／Pub/Sub 合成重播、一般群組未綁定時的提示行為 |
| WhatsApp | 已驗簽 webhook 且 phone ID 精確相符，DM、下載與員工資料夾 | 媒體下載與轉錄的合成競態，既有控制套件 |
| Feishu | 已驗證 webhook 實際真人、chat ID、附件、共用回覆 | Feishu 既有簽章／token 組合及專屬／群組 scope |
| Teams | 已驗證 Bot Framework audience、Teams tenant、真人、conversation ID，核准引用保留獨立處理 | service URL 及 Bot Framework 回執、租戶與老活動 |
| WeCom | 已解密／驗簽的 webhook、corp 與應用 AgentID、FromUserName | 運行中的傳輸換綁及正常控制 |
| DingTalk | 已驗簽 webhook、robotCode、實際 conversationId 和真人；出站參考只在受理後保存 | 真實形狀的合成 webhook／stream payload 與控制 |
| WebChat | 既有登入授權候選、空 primary 與 avatar 分離，維持既有公開 widget 路徑 | 舊對話／登入登出回歸需由整體驗收補足 |
| Odoo Live Chat | 明確訪客預設或分眾；已指派 session 綁訪客及規則指紋，政策異動時拒絕接續 | 原版訪客會話相容、真人接手、公開授權與既有 greeting |

## 測試與發布證據

| 執行範圍 | 狀態 |
| --- | --- |
| `npm --prefix web test -- src/pages/ChannelsPage.test.tsx src/pages/users/AddMembersPage.test.tsx src/pages/UsersPage.test.tsx -t 'route upgrade preview\|empty primary\|clears a primary'` | 首次於 `2026-12-15T15:24:52Z` 退出 127，缺 Vitest。協調者授權後於 `2026-12-15T15:28:24Z` 用既有鎖檔執行 `npm ci --offline --legacy-peer-deps`，安裝成功。於 `2026-12-15T15:28:42Z` 重跑聚焦案例，3 檔 3 案通過、91 則未選，退出 0。 |
| `cargo test -j 4 -p duduclaw-agent --lib rm246_` | 排程待授權，未啟動。精確 Discord 通道與衝突、封存目標回歸。 |
| `cargo test -j 4 -p duduclaw-gateway --lib rm246_` | 排程待授權，未啟動。離線計畫、封存、撤銷／重配媒體、群組與私人綁定隔離、附件 session owner、舊對話及 LINE／Google Chat／Odoo 目標案例。 |
| `cargo test -j 4 -p duduclaw-auth --lib rm246_` | 排程待授權，未啟動。成員初始 primary 可留空。 |

[公開營運指南](../../docs/guides/zh-TW/channel-route-upgrade.md)包含升級前預覽、資料備份、套用／重試／回滾和每種通道的路由欄位。正式復原須配置一致的資料快照。發布前應用固定增量 SHA 交 Daybreak 回查，優先驗證舊會話跨 bot 或同 AI 換人時的歸屬、群組共享緩衝與已發出的通知、外部控制入口、處理中的附件和回覆。發現失效路由時先暫停入站、撤銷原 grant、隔離未完成佇列，確認舊路由沒有可用的待送回執後再復流。原生升級、正式 bundle、已上線通道及客戶資料的實測均待發布流程安排。

`2026-12-15T15:35:21Z` 的 `git diff --check` 通過。兩個新 Rust 模組的 `rustfmt --edition 2024 --config skip_children=true --check` 通過。全受影響 Rust 檔同指令回傳 1，候選有 1770 組格式差異、基準有 1662 組，兩者解析 stderr 皆為 0 行。未趁本輪重排既有檔案。


## 第三輪複審修正

固定基準為 `1b54eda22f612c8672d4b01ae697992fb77fa717`，乾淨工作樹的開工核對時間為 `2026-12-15T15:42:38Z`。本輪沿用前次 Daybreak 已通過的媒體前置、封存、群組與 queue gate。在此基準的增量核對如下。

| 範圍 | 已接線與合成目標 |
| --- | --- |
| 設定與回執 | `channel_routes::{valid_store,apply,rollback}` 驗所有巢狀欄位、操作 ID、摘要與單調不重複世代。回執明示 current／superseded／rolled_back。CLI 對非當前 apply 回執退出 1，並輸出當前版本。對 A→B→重試 A、回滾後重試、當前重試及 ID 碰撞有獨立斷言。 |
| 路由與歷史 | 佇列比較完整通道、app、會話和發訊者。模型會話使用由已驗證真人、app、範圍及員工產生的所有權摘要。存取既有會話及本次會話建立均檢查該摘要。回覆 lease 有原始會話代與現行 route／ACL 代，異 app 或同一員工換真人仍會拒絕。舊版外部會話無可信摘要時須另開授權範圍；Odoo 有另外的既有訪客回查。 |
| 文字與檔案 | Teams／Feishu／Google Chat 取得 token 後仍過送出守門。Discord 一般、單串回覆、互動原訊息修改與去引用重送、Slack response URL、WhatsApp 文字、Telegram 音訊，以及 LINE Reply 和 Push 保留回覆 lease。Telegram text、Slack 一般 chunk、WeCom 每次送出與 DingTalk 降級原已有近送出守門，沿用。Native 文件、Slack 上傳 URL→bytes→完成、WhatsApp upload→send、Feishu 上傳→訊息透過 HTTP 傳輸守門延續同一票據。Telegram topic／Slack thread 傳遞到送檔目標，Google Chat 受保護回覆禁止改投新串。 |
| 本機落盤 | 使用原有 `SafeDir` 的固定目錄、獨占建立與不覆蓋原子移動。先在閘道私有暫存目錄同步寫入，再依共同 authority → users.db IMMEDIATE 鎖序核對當前 grant，才發布檔案與來源回執。預覽既有設定仍使用 `read_regular_config` 的 no-follow；路由資料本身改用 capped、拒絕多硬連結的 descriptor read。兩個路由寫入入口共享既有釘住的 authority resource，移除可被替換且沒有外部讀取者的第二個路由 sidecar lock。跨檔系統 rename 失敗時不發布。已起送的外部 HTTP 屬 in-flight。 |
| Odoo Live Chat | 舊空 revision 從 Odoo 同一實例、同 session 的歷史核對原訪客及舊 bot 回答，僅在同 audience、同 PublicVisitor session owner 和仍可用的同一員工時保存新 revision。已有人接手、訪客不同、混合外客、audience 選到其他人或撤銷時封閉。Greeting 先寫一次性回執才送，無路由分支只有固定指引。配置切換或重新啟動時沿用保存的有效 revision。共用 JSON-2 使用獨立 bot username/key 的 legacy 連線時仍可服務，其餘以狀態拒絕。啟動、儲存、測試、送出及關機更新共用這項檢查，RM-245 的共享 config／RPC 與公司工具檔案未改動。 |
| Discord | 父頻道需有現行 grant、auto_thread 啟用，且來源 message ID 已有同 app／actor 的子串 grant。建串前讀兩個 scope 的 SQL 政策，建立後向 Discord 讀回 ID、guild 和 parent，再驗同一子串 grant 和當前政策。恢復父頻道的暫時指引與 session commands 引導。沒有子串 grant 時不建串、不從父頻道補回覆；正常關閉時沿用父頻道。從已存在的訊息建串時，子串 ID 等於訊息 ID，見 [Discord 平台規格](https://docs.discord.com/developers/resources/channel#start-thread-from-message)。 |
| 快速 ACK 與控制 | Teams JWT 驗證使用當前配置的 audience 和可信 issuer，另確定 activity 的 recipient app、Teams tenant 及真人 Entra 身分。Feishu 驗既有簽章／驗證 token 與事件 header 的精確 app。DingTalk 要求 robotCode，WeCom 要求已驗簽解密的 corp 與 AgentID。DingTalk／Teams／WeCom 有效控制用具上限的背景工作與 provider event 去重，原 webhook 立即 ACK。只有固定 setup notice 的傳送用 2 秒等候上限。Decision fast lane 獨立核對新鮮 SQL 設定、已驗證真人、請求綁定的 actor/account/conversation，不需要普通 AI grant。合成案例涵蓋超過 2 秒、同事件重試、app 不符和普通文字。 |

以 `2026-12-15T16:03:17Z` 啟動上一輪同一個 Vitest 聚焦指令，3 檔 3 案通過、91 則未選。沒有重跑 npm 安裝，沒有改鎖檔。Rust 仍按照協調者排序，本輪未啟動任何 Cargo build/test。原三條 `cargo test -j 4 -p duduclaw-{agent,gateway,auth} --lib rm246_` 各自執行；本輪 CLI 回執有實作但無新增 CLI binary 執行證據，Gateway 的 `rm246_` 覆蓋回執狀態及資料形狀。

發布驗收仍需用合成原生傳輸測試確認各 provider 的實際 payload、重播後狀態、Odoo 舊資料回查、Discord 子串及撤銷中的媒體上傳。本輪快速 ACK 去重是程序內、在重試時窗內有效；程序終止後依各底層 control 的持久 idempotency，跨程序中斷續跑尚未以合成入口驗證。舊版一對一對話缺少可核對所有權時，若同一 provider 無法另開一個同 bot 私訊，管理員需配置新的授權接收範圍；本輪不會自動搬移舊歷史。

固定程式摘錄

- Teams 在 [msteams.rs](../../crates/duduclaw-gateway/src/msteams.rs#L416) 將現行 app ID 傳給 JWT verifier 做 audience 檢查。驗證回傳該 app ID，接著 [teams_source](../../crates/duduclaw-gateway/src/msteams.rs#L655) 複驗 recipient、tenant 與非空 Entra actor。
- Feishu 在 [feishu.rs](../../crates/duduclaw-gateway/src/feishu.rs#L270) 驗 token，接受既有挑戰的 root token 或新版事件的 header token。一般事件的 header app ID 須精確等於現行配置值才交給 handler。
- [decision_notify.rs](../../crates/duduclaw-gateway/src/decision_notify.rs#L1685) 的 fast lane 先核對當前通道授權。已知核准控制時，持久 request 的 `binding.decision_context` 須與實際 app、發訊者和對話完全相同。
- [media.rs](../../crates/duduclaw-gateway/src/media.rs#L191) 先暫存同步再移動。實際送出的會話回查以 [session_origin/store.rs](../../crates/duduclaw-gateway/src/session_origin/store.rs#L245) 的 agent、generation、route owner 三欄為準。

`2026-12-15T16:08:09Z` 的 `git diff --check` 和中央路由、CLI 模組的 `rustfmt --check` 通過。全受影響 Rust 檔同指令回傳 1，候選與基準分別有 1236 與 1149 組表示格式差異的輸出，解析 stderr 均為 0 行。

## 第三次複審修正

固定基準 `bbaa675b6ab1243dcc36a8c83d8ae4e9e4d69588`。本輪在原隔離工作樹開工於 2026-12-15 16:12:19 UTC。複審逐項查核後沿用原有 route-upgrade 預覽／套用／回滾、授權鎖及備份格式，Odoo 公司 JSON-2 專用連線沿用原本已過審查的分流。程式只用合成資料。

| 入口 | 本輪修改、保留與待驗 |
| --- | --- |
| Telegram、Slack、LINE、Google Chat | 入口與共用 writer 比對已驗證的 app／bot、對話、真人發訊者。LINE 重播另對照佇列的 destination 與 route stamp。既有帶所有權憑證的會話續用。無可信歷史所有權或改派時原子封存舊資料、開新世代，舊平台引用不能把資料送入新世代。Google Chat 仍以其原有的同 space、同 thread、會話建立時間及已綁定回執控制遠端引用。 |
| WhatsApp | 驗簽後記錄手機號 ID、真人與當前會話世代。遠端中繼資料、媒體下載、已讀／輸入狀態與暫存正式發布各自重查。暫存最後提交同時持有路由、身分及會話世代的檢查。 |
| Discord | 授權父頻道用當次訊息 ID 建立子串。寫入不可重複的建串回執，收到 Discord 的真實 guild／parent／child 後才允許 dispatch；撤銷、拒絕和不明結果沒有 AI 內容或附件發布。管理員可用實際串發布明確授權來恢復，既有直接子串授權維持生效。繼承憑證以父路由所在計畫版本為界，重新套用路由表後可重新授權既有串。 |
| DingTalk、WeCom、Teams、飛書 | 驗證來源與 app 後，控制事件先持久化、再快速 ACK。慢工作自行完成，同對話的已記錄事件循序處理，忙碌時回可重試。重啟不重做可能已作用的事件，通知未確認有獨立狀態。回執不含訊息與憑證，管理員可在安全核對後以候選 CLI 離線解除阻塞。Teams 保留成功讀到設定才可判為多租戶的既有契約。 |
| Odoo Live Chat | 舊路由要求可信順序、相同訪客、同分眾與舊資料所有權。邀請先保存 pending 回執，RPC 返回後重查實際 Odoo 會話、訪客、人工介入、資料庫世代、AI、政策和連線，狀態採精確比對更新，不能接著通知另一個會話。失敗／不明時保持人工核對狀態，重新確認授權才可 greeting。 |
| WebChat、訪客入口、組織 primary | 保留登入選擇、公開訪客驗證與既有 avatar 權屬。空 primary 與升級預覽從既有前端測試執行驗證。 |

前端實際執行於 2026-12-15 16:24:33–16:24:35 UTC，`npm --prefix web test -- src/pages/ChannelsPage.test.tsx src/pages/users/AddMembersPage.test.tsx src/pages/UsersPage.test.tsx -t 'route upgrade preview|empty primary|clears a primary'` 通過 3 檔、3 案，91 案未選。鎖檔未修改。Rust 只做語法、局部格式和 Git diff 檢查。2026-12-15 16:35:13–16:35:17 UTC 的靜態檢查解析 23 檔，5 檔通過整檔格式，18 檔在固定基準已有整檔差異，無新整檔格式違規。

待重建時段的精確指令維持 `cargo test -j 4 -p duduclaw-agent --lib rm246_`、`cargo test -j 4 -p duduclaw-gateway --lib rm246_` 與 `cargo test -j 4 -p duduclaw-auth --lib rm246_`。Gateway 精準新增或擴充案例為 `rm246_legacy_and_reassigned_channel_history_use_distinct_generations`、`rm246_whatsapp_media_rechecks_after_provider_metadata`、`rm246_discord_child_creation_requires_exact_parent_actor_and_verified_child`、`rm246_control_receipt_restart_and_conversation_order`、`rm246_control_offline_reconciliation_preserves_deduplication`、`rm246_verified_control_runs_past_two_seconds_once_without_the_receiver`、`rm246_teams_distinguishes_multi_tenant_from_unavailable_configuration` 與 `rm246_odoo_legacy_visitor_and_greeting_receipts_are_bound_to_one_session`。各 Rust 測試未啟動。

交接複審應優先驗證 provider 實際重送與逾時、掛起回執的離線排除、Discord 建串中撤權的無內容行為，以及 Odoo 邀請中重啟、換訪客或人工接手的競態。Odoo 的 RPC 回應與固定整合版本仍待合成測試，現行分支沿用既有 API。正式套件、真實通道與正式資料均未驗，也未推送。
