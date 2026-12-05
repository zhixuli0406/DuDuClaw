# 自主目標迴圈

> 在聊天裡丟下一個目標;agent 規劃、執行、由獨立判官驗收直到完成,或者某條硬界限觸發,交給人裁決。

---

## 這是什麼

目標迴圈(v1.37)把一問一答變成「給一個目標 → agent 迴圈跑到完成 → 卡住就升級給人」。從任何已連接的通道(Telegram / Discord / Slack / LINE / ……)輸入:

```
/goal <goal description> || <acceptance criteria>
/goal 產出 Q3 月報 || 含每月營收圖表 || outcome:files:report.docx
/goal status
```

這會在 Task Board 上建立一個 `goal_mode` 任務,蓋上來源通道與聊天室的戳記,進度會推回發起它的那段對話。省略 `||` 段落時,目標描述本身就是驗收基準,回覆同時會附一段四要素引導(目標/輸入/輸出格式/約束)與 3-5 條 outcome 式驗收標準建議,幫助下次交付得更精確;可選的第三段 `outcome:<spec>` 加上一份機器可驗的產出契約(JSON Schema 子集或 workdir 檔案 glob),在判官*之前*以零 LLM 成本、確定性地執行。結構上不合格的產出直接彈回修改,不花一次判官呼叫。

驗收標準在建立當下就會凍結成不可變的基準,判官與下方的第一階段評估器一律讀這份凍結基準;agent 身分呼叫 `tasks_update` 想改自己 goal 任務的驗收標準、標題或描述會被拒絕並留審計紀錄,只有儀表板操作者能編輯顯示用的可變副本(但不會回頭改變凍結基準)。

派工引擎自 v1.59 起**預設開啟**(閒置時只做週期性 SQLite 輪詢,零 LLM 成本);不想要時在 `config.toml` 設 `[dispatch] enabled = false`,或到儀表板「設定 → 自動化」關閉「派工引擎」開關(免重啟熱生效)。

## Driver

`GoalLoopDriver`(`goal_loop.rs`)是外層迴圈。每 30 秒(`tick_secs` 可調)找出等待執行的 `goal_mode` 任務,把一則工作訊息排進既有的 message queue(與通道訊息同一條喚醒軌),agent 於是循原封不動的管線認領、執行、完成。閉環如下:

```
driver enqueue ─▶ dispatcher ─▶ agent works ─▶ goal task → review
     ▲                                              │
     └── reject → pending (+judge feedback) ◀── acceptance judge ──▶ pass → done
```

被駁回時,任務帶著判官回饋回到 `pending`;下一個 tick 立即把該回饋放進工作訊息重新派工:一個 Generator-Verifier 重試迴圈。每次狀態轉換都往來源對話推一則簡短(1–3 行)進度,同狀態去重。

## 驗收判官：絕不採信自我宣告

「完成」只由 verifier 宣告,不由 worker。agent 回報完成後,任務進入 `review`。先跑一個便宜的**第一階段評估器**(無工具、單次 LLM 呼叫),輸出三選一 JSON 判定(`continue`／`candidate_complete`／`blocked`):`continue` 跳過判官團,直接拿評估器的 `next_step` 當回饋重新派工(計入迭代上限);`blocked` 直接轉 `needs_human`;只有 `candidate_complete` 才進下面的判官團。評估器故障(逾時/解析失敗/呼叫錯誤)一律降級直接跑判官團,絕不因此自動通過或自動拒絕。設定 `[dispatch] two_stage_judge`(預設 `true`;`false` 退回每輪都跑判官團的舊行為)。

進判官團後,`DispatchEngine` 跑一個**三面向 MAV 判官團**(正確性、完整性、安全性),一次 LLM 呼叫,走帳號輪替器。三項全過才算通過;解析失敗、面板 JSON 截斷/畸形、或判官錯誤都會把任務停在 `needs_human`,絕不自動通過(fail-closed)。截斷的 JSON 片段不會再落到舊版單一 token 掃描器,不會被片段裡剛好出現的 `pass` 字樣誤判通過。這是對經典 loop trap(agent 自述成功、系統照單全收)的防禦。

判官團 prompt 也內建四條紀律(無 config 開關,永遠套用):**反棘輪**(驗收標準沒變時不得每輪找新毛病)、**只稽核不自建證據**(只能比對 agent 提交的證據與工具稽核摘要,不得自行想像補寫)、**反契約外擴張**(驗收標準沒寫的事項不得作為駁回理由)、**agent 自稱完成不是證據**。

每一條驗收標準另外在逐條驗收帳本（`C1`、`C2`……）裡有一個狀態，worker 每輪回報，判官與任務詳情頁都讀得到。帳本怎麼建立、有哪幾種模式（`[goal_loop] criteria_ledger`，預設 `report`）、判官怎麼使用它，見目標迴圈指南的[驗收帳本一節](../../guides/zh-TW/goal-loop.md#驗收帳本逐條驗收標準)。

判官深度隨目標難度縮放(本地、零 LLM 的啟發式):簡單的單步目標用兩面向檢查(正確性 + 安全性)與較低的迭代上限;困難目標用完整判官團。安全面向在任何深度都不會被拿掉。

## 輪次紀錄與週報（v1.67.0）

每次派工會保存評估器與判官判決、派工序號、Solo／Team 模式與閘門輸入、狀態及設定快照，以及暫停原因。接受輪保留有長度上限的工作節錄；人工重試新增未結算紀錄，已封存判決維持可查，解除暫停後也保留原原因。用量歸屬到任務與輪次。

`duduclaw weekly-report --days 30 --format json` 會按重試上限及 Solo／Team 分組提供目標統計：各輪截點會失去多少已接受任務、省下多少輪，以及已接受任務中在該輪以前達標的比例與 95% Wilson 區間。取消及仍在執行的任務另列；舊資料的設定快照維持未知，小樣本明示「無法與運氣區分」。這張表描述既有紀錄，不能證明調整重試上限會改善成果。

`duduclaw knobs survival --days 30 --format json` 是專屬唯讀歷史報表，依紀錄中的重試上限、派工當時的難度、Solo／Team 與經驗證的人工重試分組。歷史快照缺漏或不一致時維持未知。人工成果核准另列，證據來自通過身分驗證的成果決策；一般活動訊息與允許目標開跑不算成果核准。核准未綁定輪次時只另計件數，不補造輪次。

指令讀取任務帳本的私人複本，擷取前後核對來源雜湊與檔案識別，不遷移或更新任務、成本與稽核資料庫。來源有非空 WAL 或 journal 時明示無法讀取，需先由正常服務完成 checkpoint。資料缺失、毀損、擷取時改變或超過報表上限時明示錯誤，不回傳成功的空報表。預設輸出至 stdout；`--output` 只寫指定報表，拒絕資料庫及 sidecar 的別名路徑。表格計算邏輯判決輪次，不是總派工數或改善重試策略的實驗；人工介入與設定未知的資料仍保留這個限制。

超過上限會拒絕整份報表，不回傳截斷子集：來源資料庫 64 MiB、所選區間 5,000 件任務、2,000 筆輪次紀錄、每個文字欄位 64 KiB、保留文字合計 8 MiB、邏輯輪次最高 1,000、兩組表格合計 2,000 列。擷取、SQL 與彙總共用兩秒期限。Unix 的檔案輸出使用目錄描述符保護；其他平台明示不支援 `--output`，可改用 stdout。資料庫與三種 sidecar 的四個保留檔名不能用作輸出檔名。

## 硬防護：界限由 driver 持有

終止由 driver 保證,不靠信任模型:

| 防護 | 預設 | 觸發時 |
|---|---|---|
| 迭代上限(每任務派工數) | 5(困難目標)、3(簡單目標) | `needs_human` |
| 自建立起算的 wall clock | 24 h | `needs_human` |
| 目標費用上限（`cost_cap_cents`，未填用 `default_cost_cap_cents`） | 預設不限額（`0`） | 任務樹已量測費用達上限：`needs_human`／`budget_exhausted`；費用讀不到：延後派工；用量未量測：暫停請人決定 |
| 並行目標任務數 | 3 | 排隊,不派工 |
| 停滯偵測 | 連續兩輪駁回回饋的 **gap 指紋**相同(從回饋抽取 `path:line` 引用與反引號關鍵詞正規化而成,不是逐字比對,換句話說的同一個 gap 也算;抽不到任何引用/關鍵詞才退回逐字比對) | 提前 `needs_human` |
| 提前收工偵測 | 九條 zh+en 正則比對 agent 最後一段非空文字(如自簽 `VERDICT:`、「請稍後再來查看」、「請你審核一下」) | 記遙測與 activity 事件,提示帶進下一輪判官/評估器輸入,但不會自己駁回或卡住任務 |
| In-flight 去重 | 已派工但未認領的任務在停滯逾時(600 s)前不重新排入 | 重新派工 |
| 派工失敗（工作訊息根本沒送到 runtime：CLI 缺、本地引擎未就緒、憑證被拒） | 下一個 tick 立即釋放名額與 edition lease；退避 60 → 120 → 240 秒；連續 3 次 | `needs_human`（`infra`），錯誤文字寫進任務時間軸 |
| 跨程序斷路器(`dispatch_guard`) | 60 s 滑動視窗內 20 次派工 | 冷卻拒絕 |
| 委派 hop 深度 | 5 | 拒絕派工 |
| gateway 重啟時的復活行為(`resume_on_restart`) | `pause`(**預設**):開機把所有 in-flight `goal_mode` 任務轉 `needs_human`(原因 `gateway_restart`) | `auto` 時重啟後 in-flight 任務照常接續(這項設定出現前的唯一行為);可在 `config.toml` 或儀表板「設定→自動化」切換(`system.update_config` 只收 `"auto"`/`"pause"`) |
| 逾時進度通報(`progress_report_minutes`) | 已認領任務靜默 10 分鐘(以 Activity Feed 訊號為準,不是會被 lease renewer 定期刷新的 `updated_at`) | 推一則「仍在執行、未回報進度」通知到 Activity Feed ＋來源對話,同一輪最多一次,不重派工、不升級、不取消;`0` 關閉 |
| 工具連擊（`tool_streak_pause`、`tool_streak_advisory`） | 一輪內相同呼叫連續 8 次即暫停，`0` 關閉暫停；啟用 advisory 時仍有 3／5／8 次提醒 | 回合結束後轉 `needs_human`／`no_progress`，附工具與次數；未達暫停門檻只提醒 |
| ephemeral spawn 准入(`[dispatch] admission`) | 撞到並發上限(`ephemeral_max_active`,預設 32) | `"queue"`(**預設**)有界 FIFO 持久排隊而非直接拒絕(佇列深度上限、每張票 TTL、全數落稽核);`"fail"` 退回 H19 之前的立即拒絕 |

全部在 `config.toml` 的 `[goal_loop]` / `[dispatch_guard]` / `[dispatch]` 之下,區段缺席時使用內建預設。

## 目標費用上限與重複呼叫暫停

透過 `tasks_create`、`kind="goal"` 設定正整數 `cost_cap_cents`；儀表板的交辦表單目前隱藏。例如 `500` 代表 5 美元。既有目標不會自動寫入上限；沒有個別上限時，使用 `[goal_loop] default_cost_cap_cents`，預設 `0` 代表不限額。

每輪開始前，驅動器會透過持續職責共用的費用來源，讀取目標與已記錄子任務的費用總額。達到或超過上限就暫停為 `needs_human`／`budget_exhausted`，原因文字會列出已用金額與上限。費用讀不到時會跳過這輪派工。任務樹有用量紀錄卻沒有 token 數時，會暫停為 `needs_human`／`blocked_needs_decision`，明確顯示 runtime 未回報用量、無法套用花費上限；只提高上限不會解決未知花費。一般目標沒有持續職責的預留額度替代計算；未知用量不會估算，也不能當作零元。這是回合之間的防護，不是帳單保證：執行中的回合與同時執行的子任務仍可能超支，沒有回報的費用也不會變成已量測費用；目標費用上限與員工預算分開設定。

`/goals` 會顯示已用費用與生效上限；讀不到費用時會明確標示。暫停卡片會完整顯示原因。若 `[goal_loop] default_cost_cap_cents` 格式錯誤或設定讀不到，所有目標（包括未填上限者）都延後派工，`/goals` 會顯示設定問題，修正後提示即消失。有管理權限的操作者可填入較高上限，按「提高上限並重試」：先透過 `tasks.update` 儲存上限，再走既有 `tasks.goal_decide` 重試流程，儲存失敗就不恢復。MCP `tasks_update` 也接受此欄位；員工只能新增或收緊上限，操作者可以提高。儀表板排程交辦也會把上限帶入每次建立的目標。

`[goal_loop] tool_streak_pause = 8` 會在一輪結束後，檢查同一工具、同一組遮罩後參數是否連續呼叫至少 8 次；達標就以 `no_progress` 暫停，原因帶有工具名稱與次數。設為 `0` 可獨立關閉這道暫停防護，不影響 `tool_streak_advisory`；未達暫停門檻時，仍保留原本 3／5／8 次的提醒（須啟用 advisory）。不會中途打斷工具呼叫。透過儀表板的設定檔進階編輯器儲存後，目標迴圈會重新載入；直接修改 `config.toml` 則需重新啟動 gateway。

## 目標的單次執行時限

每次 CLI 執行（含 Claude）和每次 OpenAI 相容 API 請求，都受員工的「單次執行時間上限」限制（`agent.toml [runtime] timeout_secs`，最低 30 秒，最高為全域 `[runtime] max_timeout_secs`）。未設定時採用全域 `[runtime] default_timeout_secs`；全域預設也未設定時，所有執行環境都是 1800 秒（v1.84.0 起；在此之前 Claude 以外是 300 秒），仍受全域最高上限約束。比較複雜的目標可以另外給時限，不必改員工設定：在 `tasks_create`、`kind="goal"` 帶 `timeout_secs`（30 秒至 `min(max_timeout_secs, 3600)`，最多一小時）。這個目標的每一輪都用它；開了任務沙箱的員工，沙箱逾時也改用它。每次執行與沙箱均受目前全域 `[runtime] max_timeout_secs` 約束。

只有管理員可以設得比員工本身的上限更長，跟在員工編輯頁調高上限的規則一樣。儀表板 Operator、所有 MCP 呼叫者，以及建立者已不是管理員的排程交辦，最多只能用員工本身的上限（排程每次觸發都重新套用）。時限在目標建立時就固定，`tasks_update` 會拒絕修改。目標改派給其他員工時（任何改派方式）會清除時限，新負責人改用自己的上限。任務詳情頁會以標籤顯示。

## needs_human 升級

任務停在 `needs_human` 時,除了既有的自由文字 `judge_feedback`,同時會蓋上一個六選一的封閉分類 `pause_reason`:`no_progress`／`budget_exhausted`／`blocked_needs_decision`／`infra`／`restart`／`unknown`,在觸發現場靜態標記(絕不從判官/評估器的敘述反解)。`/goals` 看板與任務詳情頁渲染成分類 chip,通道審批訊息多一行「類型」;未分類或既有舊任務一律讀成 `unknown`(安全預設)。`goal_notify.rs` 往來源對話推送一則帶四個動作的審批訊息(**重試 / 標記完成 / 中止 / 交給我**,fallback 到該 agent 的 `[proactive]` 控制通道)。一則訊息主要動作上限 3 個,因此重試/標記完成留在主要層,中止/交給我收進各平台自己的次要層:Telegram、Discord 各是第二排按鈕,Slack 是原生 `overflow` 選單;LINE 沒有對應的次要選單機制,這兩個動作不會出現在 LINE 的快速回覆裡,改以文字說明並附儀表板連結。其他無按鈕通道用文字 fallback,儀表板也有一欄 needs_human 看板。

**交給我**只認領任務(`claimed_by`),不解決它:任務仍留在 `needs_human`,而驅動器的派工候選查詢本就不看這個狀態,所以不需要額外的狀態轉換就已經停止自動重試。這是目前實作的第一層(停止自動迴圈＋標記＋收斂卡片);把整段對話控制權轉交給人是後續階段的功能,尚未實作。

決策具冪等性且 fail-closed:重試/標記完成/中止只從 `needs_human` 狀態轉出,所以過期或重複按下都是 no-op;交給我沒有終態可比對,重複按(甚至換另一位有權限的人按)就是重新認領,不會報錯。

## 「想一想」計畫模式(I-1c)

透過 `tasks.goal_create` 帶 `plan_first: true`，或聊天交辦指令加上 `|| 想一想` 使用；儀表板的交辦表單目前隱藏：後端不會立刻派工,而是先同步呼叫工具用 LLM,依目標描述與驗收標準產出一份簡短(3-8 條、純文字)的執行計畫,任務直接誕生在 `needs_human`(沿用既有的 `blocked_needs_decision` 分類,沒有新增分類),核准前不會進入驅動器的派工候選查詢,連一輪都不會跑。

計畫存在獨立欄位 `plan_pending`,刻意與 `judge_feedback` 分開:任何 `needs_human` 任務用來恢復執行的「重試」動作會用你的核准備註覆寫 `judge_feedback`,若共用同一欄位,核准當下計畫就會被自己的核准動作洗掉、永遠傳不到第一輪派工。核准就是既有的「重試」按鈕,沒有新增按鈕種類。核准後的第一輪派工會把 `plan_pending` 的內容包成 `<execution_plan>` 區塊注入工作提示,注入後立刻清空,後續輪次不再重複貼。計畫是指引,不是免驗收憑證;執行結果仍要通過與其他目標任務相同的兩段式驗收裁決／MAV 判官團。

若規劃器呼叫本身失敗(逾時、傳輸錯誤、空回覆),任務照樣 fail-closed 停在 `needs_human`,但分類改成 `infra` 而非 `blocked_needs_decision`,且不帶 `plan_pending`,核准動作永遠不會在沒有計畫的情況下悄悄開始執行。

### 選用的獨立計畫審查

在 `config.toml [goal_loop]` 設定 `plan_review = "goldfish"`，即可在計畫生成成功後、顯示給人核准前加入獨立審查。預設為 `"off"`；未設定或格式錯誤也視為關閉。三次全新的呼叫在目前任務內並行，各有 45 秒逾時，最多增加 45 秒：重述目標並找出不清楚的地方、刪減不必要的工作、檢查執行所需的決策、權限與資料。每位審查者只收到經 XML 跳脫的目標、驗收標準與計畫，這些內容都視為資料；不帶入對話、記憶、SOUL 或員工身分。回覆要求繁體中文、最多五個條列，每個視角保留最多 400 字元。

呼叫以 `goal-plan-review` 記為系統工具用量，沿用系統的供應商解析方式，不傳入員工目錄，**不計入員工預算**。具版本的 `plan_review` JSON 只供人閱讀，不改寫 `plan_pending` 或 `judge_feedback`，不放進執行或驗收提示，也不取代人工核准。失敗、空白或逾時都顯示「未執行」；即使三者全部失敗，任務仍停在 `needs_human`。任務詳情與收件匣會顯示預設收合的「獨立審查意見（未看過對話）」。通道只顯示已完成視角數量與儀表板提示，不帶審查文字；該數字是完成的視角數，並非逐條意見數。

## 自主等級

每個 agent 的韁繩長度就是一顆旋鈕:`agent.toml [capabilities] autonomy_level`。缺席或無法解析時,預設為保守的 `approver`。

| 等級 | 行為 |
|---|---|
| `operator` | 迴圈永不自動驅動;任務停著,直到有人推它。 |
| `collaborator` / `consultant` | 首次派工需要人類的開工核准(ApprovalBroker,1 h TTL,過期即拒絕)。之後自主跑到完成。 |
| `approver` | **預設。** 沒有開工閘;只在 `needs_human` 時諮詢人類。 |
| `observer` | 完全自主;`needs_human` 只通知,不等待。 |

## 內部模組

驅動器與它的輔助模組都放在 `crates/duduclaw-gateway/src/goal_loop/`:

| 模組 | 內容 |
|---|---|
| `goal_loop.rs` | `GoalLoopDriver` 本體,也就是外層迴圈。 |
| `goal_loop/signals.rs` | 四個零 LLM 成本的回合訊號抽取器:gap 指紋(H4)、`(state, action)` 造訪圖(A2)、單輪內工具連擊提示(H10)、提前收工正則面板(H5)。 |
| `goal_loop/state.rs` | 結構化 `<state>` 區塊(A1)、`needs_human` 的封閉暫停原因分類(H11)、預算耗盡時的「最佳輪」挑選器(WP-4F)。 |
| `goal_loop/plan.rs` | 目標拆解與「想一想」計畫模式的規劃器。 |

2026-09 之前這些是 crate 根目錄下的八個獨立模組(`goal_state`、`goal_visit_graph`、`goal_gap_fingerprint`、`goal_budget_best_round`、`goal_bail_detect`、`goal_tool_streak`、`goal_plan`、`pause_reason`)。2026-09 功能盤點(O8)依職責把它們併起來;舊的 `crate::goal_*` / `crate::pause_reason` 路徑以 re-export 形式再保留一個版本,行為、config 鍵、測試都沒有變動。

## ActionGuard:三值不可逆性

再往上疊一層,按工具呼叫生效(`approval.rs`,承 Magentic-UI 的 ActionGuard):

- `irreversible_tools` — **一律**需要人類核准。
- `maybe_irreversible_tools` — 由 LLM 判官針對*這一次的呼叫*裁決;有風險(或判官失敗/逾時)就升級給人,安全則自動放行。Fail-closed。
- 未列出 — 走既有的 allowed/denied/policy 流程,不加新摩擦。

與舊有 `approval_required_tools` 的合併採取其嚴者,既有設定的語意原封不動。

完整操作參考,包括 config key、派工政策、平行子任務 DAG、outcome schema,見 [`docs/guides/goal-loop.md`](../../guides/goal-loop.md)。

## 單次執行步數

執行步數另行設定：全域 `[runtime] default_max_turns` 預設 **50**，`max_turns_limit` 預設 **200**（整數 **1～10000**）。員工可設定 `[runtime] max_turns`，範圍從 **1** 至全域最高步數上限；留空採用全域預設，**0 不代表無限**。設定讀取、解析或型別錯誤時，生效步數最多 50 步（OpenAI 相容工具迴圈最多 10 輪），並保留有效的較低限制，依員工、設定值與生效上限去除重複警告；缺檔或缺鍵則採用預設；超出上限的值在執行時縮至上限，儀表板儲存時拒絕。提高員工步數需要管理員；擁有者可降低，清空後若因繼承預設而提高，也需要管理員。兩個全域鍵同樣由管理員變更，沿用既有設定提交與稽核流程。儀表板欄位位於時間上限旁；步數增加可能消耗更多額度、延長執行時間。Claude 通道回覆、背景工作與終端聊天皆套用此值；在原生 Linux 受保護模式支援之前，受保護模式維持 50 步。OpenAI 相容工具迴圈只有在員工明確設定 `max_turns` 時才採用該值，否則維持 10 輪；用盡時回傳獨立的步數上限錯誤。無人值守的 Claude／Grok 執行會停用互動提問工具；Claude 系統提示會提醒接近步數上限時整理進度並正常結束。主動檢查仍使用獨立的 `[proactive] max_turns`，接受 **1～64**。

網頁對話依目標員工的生效時限（受全域 `max_timeout_secs` 約束）加上 30 秒交付緩衝決定；預設 1800 秒的員工為 1830 秒。目標任務的 `timeout_secs` 可設為 **30 秒**至 `min(max_timeout_secs, 3600)`；即使提高全域上限，目標任務仍最多一小時。

## 無進展時限與續作

全域 `[runtime] default_idle_timeout_secs` 預設為 **900 秒**；員工可用 `[runtime] idle_timeout_secs` 覆寫，未設定時沿用全域值。**0 表示停用**，其他值必須介於 **60 秒至 `max_timeout_secs`**。全域值未設定而最高上限較低時，預設值也會隨之縮小。讀取或解析設定失敗時採用內建 900 秒。提高或停用員工的無進展時限需要管理員權限；清除設定後若會沿用更長或已停用的全域值，也需要管理員權限，降低則不需要。儀表板的員工編輯頁與全域執行上限區塊都將此欄位放在時間上限旁。

Claude 的通道與背景執行、Codex JSONL 執行，以及 OpenAI 相容 API 的 SSE 回覆，若在指定時間內沒有收到任何事件，就會停止。工具事件也算進展；每 90 秒發出的進度通知不算。有尚未完成的工具呼叫時，提醒會帶出最後一個工具名稱。Grok 與非串流的 OpenAI 相容請求／工具迴圈在這些路徑沒有即時事件流，仍使用總時間上限。

步數用盡（`max_turns`）、總逾時（`timeout_total`）與無進展逾時（`timeout_no_progress`）都會結束本輪，不會扣帳號健康度、切換帳號，或改用其他模型／執行環境重跑。即使工具已執行，逾時也會明確說明「時限內未產生最終答案」。一般通道使用者會先收到已擷取的部分文字，再看到停止提醒；部分文字會存入對話的助理回合，回覆「繼續」即可帶著上下文接著做。Claude 步數提醒會列出這輪實際套用的上限。公開訪客只會看到安全的通用訊息與參考編號，不會收到部分文字、步數、原因代碼或操作提示。

失敗提醒最後會附上固定的小寫原因代碼與本輪參考編號前 8 碼；稽核紀錄保留 `reason_code` 與完整 `reference_id`，背景執行使用派工的執行參考編號。Goal loop 會以 `max_turns`、`timeout_total` 或 `timeout_no_progress` 標示這些工作結果，不會累計成系統派工故障。

## 我的任務（v1.87.0）

管理員在「設定 → 一般設定」開啟「任務功能」後，企業版與個人版導覽都會出現「我的任務」（`/my-tasks`）。這裡只列出目前登入帳號交辦的目標任務，跨 AI 員工分成「進行中」「等我處理」「已結束」，不包含已封存的任務。每列顯示任務名稱、負責的 AI 員工、狀態與最後更新；點任務名稱可看詳情。「等我處理」中，有通過來源驗證的網頁對話時，可按「開到對話」回到該任務最新的對話卡片。各分頁都有空狀態，讀取失敗可重試，清單較長時可按「顯示更多」。關閉任務功能後入口消失，直接開啟 `/my-tasks` 會轉到 `/chat`。開關只影響導覽，不改變任務權限。
