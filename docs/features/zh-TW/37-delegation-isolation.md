# 部門與階級隔離

「設定 → 進階設定 → 委派權限」提供角色例外與單向配對。首次勾選角色須確認風險；每組配對分別說明兩個方向，A → B 允許 A 交辦給 B，反方向另行判斷。

> AI 員工的委派管制：誰能叫誰做事，由 `reports_to` 階層、部門與白名單決定。

DuDuClaw 1.52 引入一套針對多人團隊的委派管制。你的 AI 員工現在需要遵循組織結構，不是對任何人都言聽計從。

---

## 問題狀況

早期版本只有單層父子檢查：祖父無法直接指派工作給孫層員工（越級被拒），同部門同事互派也被擋。後端路徑（任務隊列、自動化規則、外部 A2A 呼叫）根本沒檢查，任何人都可以偽造委派指令。

---

## 四種政策，自主選擇

在 `config.toml` 或儀表板「進階設定」裡配置 `[delegation] policy`：

| 政策 | 行為 | 用途 |
|------|------|------|
| `department`（預設） | 上下級可派工、同部門橫向協作、白名單配對都允許 | 大多數團隊 |
| `hierarchy` | 只允許上下級與白名單配對，沒有同部門橫向 | 嚴格的指揮鏈 |
| `open` | 在下述永遠不能放行的邊界內允許交辦 | 緊急回退用 |
| `none`（v1.82） | 除符合下述角色例外外，AI 員工之間不能互相委派、傳訊、呼叫、建立員工或指派工作；白名單配對不生效。人與排程（儀表板、cron、heartbeat、目標循環）仍可把工作交給員工 | 每位員工各自工作，只由人派工 |

白名單配對在 `department` 與 `hierarchy` 兩種政策下都有效；`open` 用不到它（本來就全開），`none` 則忽略它。

預設值 `department` 適合一般協作：既已修正越級指派漏洞，同時保留同事互相支援的彈性。

**`none` 的細節（v1.82.0）。** 以下限制適用於不符合下述角色例外的情況。下面所有路徑都由同一個判斷函式決定，所以 `send_to_agent`、`spawn_agent`、指派給其他員工的 `tasks_create`／`tasks_update`、`create_task` 步驟、替別人排的例行工作、改動其他員工的紀錄、co-drive 郵件交辦，以及 bus 分派閘門，都會以 `delegation_disabled` 拒絕。MCP 分派閘門也會對所有員工拒絕 `spawn_ephemeral` 與 `create_agent`（受保護模式下 `spawn_ephemeral` 的子工作也不會放行）；員工的工具清單不再列出 `send_to_agent`、`spawn_agent`、`spawn_ephemeral`、`create_agent`，`tasks_create`、`create_task` 仍列出供員工處理自己的工作。`list_agents` 不再因白名單配對而看得到更多員工。另一個例外是團隊模式（Team-as-Agent）：同一位員工的規劃、執行、檢查角色在同一回合內透過 `team_handoff` 交換任務封包。在任何委派模式下，`team_handoff` 只接受經過驗證的團隊成員，gateway 在 `agents/.ephemeral/eph-*` 建立、`[team_member]` 記錄的上層員工與 `ephemeral.toml` 一致的角色成員；一般 AI 員工會被拒絕（`not_a_team_member`），也看不到這個工具，即使在自己的 `agent.toml` 寫入 `[team_member]` 也一樣（員工本來就不能修改這個區段）。呼叫者的身分還必須通過身分權杖驗證（`DUDUCLAW_AGENT_TOKEN`）：管理員開啟 30 天過渡寬鬆模式（`require_identity_token = false`）時，沒有有效權杖的程序以「未驗證」身分執行，這時只宣告一個既有的 `eph-*` id 既不能呼叫、也看不到這個工具，也拿不到 `none` 模式的例外（`not_a_team_member`）；寬鬆模式下其他行為不變。角色成員由團隊編排器自己執行，不經過委派判斷。另外在 `none` 模式下：`agent_update` 不能改另一位員工的 `status`、`heartbeat_enabled`、`heartbeat_cron`（這些會啟動或重排對方的背景工作；其他模式下也要通過委派判斷，並在寫入鎖內再檢查一次）；`channel_config` 不能把 `agent_override` 指向另一位員工；ACP 只能把工作交給預設（main）員工。

**邊界。** `none` 與所有寄件者檢查，都建立在 AI 員工無法寫入 gateway 的佇列檔（`bus_queue.jsonl`、`message_queue.db` 及其附屬檔）之上：佇列列沒有准入簽章，能以 gateway 的作業系統使用者身分寫入這些檔案的程序就能冒充系統寄件者。員工檔案防護會在 Write／Edit 與 Bash 擋下這類寫入，但擁有不受限 Bash 的員工不在這個邊界內；原生 Linux 員工隔離（尚未提供）才提供這個邊界。

**無法辨識的值一律不允許委派（v1.82.0）。** `policy` 不是這四個值之一、不是文字、`[delegation]` 不是區段，或 `config.toml` 存在但讀不到、格式錯誤時，都以 `none` 執行（v1.82.0 以前會改用 `department`）。閘道每個程序只記錄一次警告，儀表板會顯示原因。

---

## 工作流程受影響的地方

派工的每一條路徑都受管制：

**1. 直接指派**，從儀表板、Telegram 或 API 呼叫 `send_to_agent` / `spawn_agent`

- 頭目能指派給直屬下級，也能指派給孫層（祖父→孫現已允許）
- 同部門員工之間可互相指派
- 其他情況被拒，收到明確錯誤訊息說明是誰對誰、缺什麼關係

**2. 任務派遣**，在任務板建立任務（`tasks_create`）或改派（`tasks_update` 的 `assigned_to`）時指派給某人

- 檢查同 1，拒絕時任務創建/改派失敗
- 接手未指派、或本來就指派給自己的任務（`tasks_claim`）不受限；接手指派給其他員工的任務，要與該員工有同樣的關係
- Dashboard 的指派操作不受限（都是人類操作）

**2b. 多步驟計畫與例行工作**，`create_task` 的每個步驟可以指定執行者、帶 `schedule` 的 `tasks_create` 可以幫別人排定期工作

- 兩者都是委派，建立當下就檢查；`create_task` 的步驟另外在真正派工前再檢查一次
- 幫自己排程、指定自己執行不受限

**2c. 變更或觸發別人的紀錄**，作用在已經屬於某位 AI 員工的紀錄上的工具

以前只有建立時會檢查，變更既有紀錄不會，所以用更新就能做到建立時被拒絕的事。下列工具現在用同一個述詞，比對呼叫者與紀錄擁有者：

| 工具 | 紀錄的擁有者 |
|------|------------|
| `tasks_update`、`tasks_claim`、`tasks_complete`、`tasks_block`、帶 `task_id` 的 `activity_post` | 任務的受派者（受派者、認領者、建立者何時不需要關係就能操作，見任務看板頁） |
| `update_cron_task`、`delete_cron_task`、`pause_cron_task`、`run_cron_task` | 這筆例行工作以哪位員工身分執行 |
| `create_reminder` | `agent_id` 指定的員工（省略時就是呼叫者自己） |

- 操作自己的紀錄不受限；其他情況由委派關係決定
- 無法判定擁有者的紀錄一律拒絕（未指派、未認領的任務：先認領）
- 操作者（不對應任何 AI 員工的 MCP 金鑰，且行程不是為某位員工啟動的）不受限
- 內部共用金鑰、但行程沒有員工身分時，行為者是內部 client id；它不是組織圖上的任何節點，所以碰任何人的紀錄都會被拒絕
- cron 工具一次只作用於一筆：用 `name` 指定時，多筆同名的例行工作會被拒絕，回覆會列出候選 id（這次修改之前，`delete_cron_task` 與 `pause_cron_task` 會作用在所有同名的列，`update_cron_task` 則作用在第一筆）

**3. 自動化規則**，autopilot 規則裡的 delegate 動作

- 用 `autopilot` 系統身分檢查，自動放行
- 規則本身由儀表板守門，需要管理員設定

**4. 外部 A2A 呼叫**，其他系統透過 ACP 協議呼叫 `message/send` 委派任務

- 預設被拒（fail-closed）
- 如果信任的外部夥伴需要，設定 `[acp] trusted = true` 才開通
- 一旦開通，外部呼叫用 `a2a-client` 身分，同樣受委派政策管制

---

## 同部門是什麼

每個 AI 員工的 `agent.toml [agent] department` 欄位定義所屬部門。

- 同 department 值的員工被視為「同部門」，在 `department` 政策下可互相指派
- 欄位留空或不設 = 無部門，不會與任何人算同部門
- 部門值是純文字對比，例如 `sales` 與 `Sales` 視為不同部門

---

## 跨部門合作：白名單配對

銷售部主管和倉庫主管不同部門，但要彼此派工？使用白名單：

```toml
[delegation]
policy = "department"
allow = [
  ["sales-lead", "warehouse-lead"],
  ["HR-manager", "finance-lead"]
]
```

- 每筆是一對兩個員工 ID，無序（`["A", "B"]` 等於 `["B", "A"]`）
- 配對後兩人可互相指派，不需上下級關係
- 自我配對（`["x", "x"]`）會被忽略
- 手動編輯設定檔時，格式壞掉的項目（不是恰好兩個字串、有空字串）會被忽略並警告，不影響其他配對；ID 拼錯不會被偵測，只是那組配對不會生效
- 從儀表板存檔時規則更嚴：任何一個 ID 找不到對應的 AI 員工就整筆拒絕儲存並指出是哪一個，而且一次最多 200 組配對

儀表板「設定 → 進階設定 → 委派權限」卡提供編輯界面，每個配對同時顯示兩方部門徽章，一眼看出協作意圖。

---

## 角色例外與單向配對（v1.86.0）

管理員可在「設定 → 進階設定 → 委派權限 → 不受委派範圍限制的角色」勾選管理員或主管，預設全不勾選。這個例外只給成員本人的 AI 分身，也就是管理員在成員管理中指派給他的 AI。當本人在該次對話中親自要求時，分身可以交辦給任何 AI 員工，也能替任何人建立任務、排程與提醒。對方不會因此取得反向交辦的權利。

只有管理員與主管（`admin`／`manager`）能使用這個例外。不提供一般成員，是因為勾選後會讓所有一般成員的 AI 分身都不受委派範圍限制；既有 `unrestricted_roles` 中的 `employee` 會被忽略。新增角色前，須閱讀風險說明並勾選「我了解」才能儲存。透過 `delegation.set` 或原始設定編輯器 `config.raw.set` 新增角色時，閘道也會要求 `acknowledge_risk: true`。`delegation_config_changed` 稽核紀錄會記下新增的角色（`roles_added`）、啟用者的使用者 ID（`acknowledged_by`）及伺服器產生的 RFC3339 時間（`acknowledged_at`）。移除角色不需風險確認，仍會留下稽核紀錄。

每次判斷都重新確認帳號狀態與角色。停用帳號，或將角色改為未勾選的角色，例外立即失效。這個例外只適用於本人在該次對話中親自提出要求時；這位 AI 的排程、提醒與其他背景工作，在所有模式下都依一般委派規則判斷，受保護模式也一樣。

跨部門配對可選「雙向」或「單向 A → B」，既有配對維持雙向。單向只讓 A 交辦給 B，不會同時允許 B 交辦給 A；B → A 仍可能由其他適用規則放行。按交換按鈕可反轉方向。

判斷順序如下：

1. 先檢查永遠不能放行的邊界：交辦給自己、其他擁有者的個人員工、非管理員請求對主代理的限制、機器員工，以及關閉「允許跨 AI 員工通訊」的員工。要求驗證人類委託者的規則也照常適用。
2. 再檢查角色例外，以及本人親自提出要求的這一回合是否符合資格。
3. 再依配對方向檢查跨部門配對；「不允許委派」模式跳過這一步。
4. 最後套用委派模式。

角色例外在「不允許委派」下仍有效；在這個模式勾選角色時，儀表板會顯示警告。雙向與單向跨部門配對都不生效。前文對這個模式的限制，適用於不符合角色例外的情況。


委派被拒時，AI 與使用者收到一致的白話說明：目前適用的規則、這位發送者不能交辦給對方的原因，以及下一步。請管理員查看「委派權限」或員工的「委派範圍」，不要繞過拒絕。

---

## 儀表板設定（僅管理員）

**設定 → 進階設定 → 委派權限**

四個控制項：

1. **政策選擇**（單選）：department / hierarchy / open / 不允許委派（`none`，v1.82）
   - 每項附一句說明
   - `open` 附紅色風險警語：「允許廣泛的跨員工交辦」
   - `none` 會說明下面的配對不生效、團隊模式照常運作

2. **跨部門協作**（配對列表）
   - 每列顯示兩個 AI 員工名稱 + 部門徽章，可選雙向或單向，並用交換按鈕反轉方向
   - 點「+」新增配對（agent picker 下拉）、點「✕」刪除
   - 變更立即生效，無需重啟

3. **不受委派範圍限制的角色**（v1.86.0）
   - 管理員／主管，預設全不勾選
   - 只適用於管理員指派給成員本人的 AI 分身，以及本人在該次對話中親自提出的要求；對方不會因此能反向交辦
   - 「不允許委派」下仍適用，頁面會警告；所有模式下的背景工作都依一般規則判斷

4. **狀態指示**
   - 當前政策、配對數量
   - 若有設定警告（例如無效 ID、無法辨識的政策值）會顯示

讀不到目前設定時，頁面會顯示錯誤，所有選項與「儲存」都停用，直到重新讀取成功（v1.82.0）；以前讀取失敗會在畫面上留下「部門模式、沒有配對」，按儲存就會蓋掉真正的設定。`config.toml` 不是有效的 TOML 時，`delegation.set` 會拒絕且不寫入。

**員工頁 → 總覽 → 委派範圍（v1.82.0）。** 唯讀卡片（`delegation.effective {agent_id}`，管理員與有權查看該員工的經理）顯示這位員工實際適用的政策、來自全公司設定還是員工自己的 `[permissions] can_send_cross_agent` 開關（`false` 會讓這位員工視為 `none`）、能否建立員工、和他有關的配對（不生效的另外列出），以及設定問題（`config_error`／政策值警告）。寫錯的配對設定所產生的警告會引用原始內容，可能出現任何員工的 id，所以卡片只收到數量（`allow_warning_count`，顯示「委派設定有 N 則警告，管理員可以到「設定」查看」）；原文只給管理員查看者（`allow_warnings`），`delegation.get`（僅管理員）照舊有完整警告。設定問題也一樣：`config_error` 只是一個類別，`unreadable`／`unparsable`（config.toml）、`permissions_unreadable`（這位員工的 `[permissions]`）或 `unknown`，卡片依類別顯示固定說明，因為詳細原因可能引用設定檔原文（TOML 解析錯誤的片段）。詳細原因只給管理員查看者（`config_error_detail`），卡片不顯示；管理員可在「設定 → 進階設定 → 委派權限」透過 `delegation.get` 看到。

卡片也會顯示角色例外，以及單向配對的「可交辦給」與「可接受來自」。這是資格提示；每次請求仍會檢查當下的帳號與工作來源。

---

## 審計與除錯

拒絕的委派嘗試都會留痕，依攔截點分成兩個檔案：

- 派工真正要開始執行時被擋（bus 隊列、多步驟計畫）→ `~/.duduclaw/security_audit.jsonl`，事件型別 `delegation_denied`
- MCP 工具當下被擋（`send_to_agent` / `spawn_agent` / `tasks_create` / `tasks_update` / `tasks_claim` / `tasks_complete` / `tasks_block` / `activity_post` / `create_task` / cron 管理工具 / `create_reminder`）→ `~/.duduclaw/tool_calls.jsonl`，同樣是 `delegation_denied`；`create_agent` / `agent_update` 的組織調整被擋則是 `org_placement_denied`
- 與關係本身無關的紀錄變更拒絕也記在 `tool_calls.jsonl`，帶 `reason`：`owner_unknown`、`caller_unknown`、`system_sender_identity`、`reserved_tag_change`、`goal_contract_frozen`。AI 員工透過 `agent_update` 改自己的權限類設定，記為 `agent_authority_refused`（reason `self_authority_change`）

`security_audit.jsonl` 的一筆長這樣：

```json
{
  "timestamp": "2026-08-06T10:30:00Z",
  "event_type": "delegation_denied",
  "agent_id": "bob",
  "severity": "warning",
  "details": {
    "sender": "alice",
    "target": "bob",
    "reason": "different_department",
    "policy": "department",
    "path_kind": "bus_dispatch",
    "task_id": "…",
    "message": "委派遭拒：…"
  }
}
```

協助排查：

- 檢查 agent 的 `department` 欄位有沒有拼對
- 核對白名單配對是否正確（大小寫敏感）
- 若整個團隊交不通工作，改成 `hierarchy` 或 `open` 確認是部門隔離問題

---

## 升級須知

升級到 v1.86.0：角色預設全不勾選，既有配對維持雙向。儲存任何委派設定，都會讓綁定該設定的待核准卡片失效，並暫停已啟用的工作流程，直到下一次執行。

從早期版本升級到 1.52 時：

- **前門路徑零回歸**：父子派工全部仍然通過（新政策更寬鬆）
- **後門路徑變嚴**：直接 append bus_queue.jsonl（有帶發送者欄位時）、任務板指派、多步驟計畫、例行工作、外部 A2A 呼叫這些之前無檢查的路徑現在都會執行隔離
  - 若有自動化腳本依賴舊的「任意人派任意人」行為，會看到拒絕錯誤
  - 解法：設定 `policy = "open"` 暫時回退，或補齊組織結構（加 department、補白名單）
- **`[acp] trusted` 預設 false**：外部 A2A 呼叫現在被拒，需明確開通

建議保持預設 `department` 政策。即使舊版本沒有任何檢查，新政策對現有合法指派零影響，只在不合理的穿插嘗試時發出警告。

升級到 1.82 時：

- **無法辨識的 `[delegation] policy` 現在代表不允許委派。** 打錯字（例如 `policy = "departement"`）、數字，或 `config.toml` 讀不到，以前會改用 `department`，現在一律以 `none` 執行。升級前請確認設定值是 `department`、`hierarchy`、`open` 或 `none`。儀表板的「委派權限」頁與員工頁的「委派範圍」會顯示問題。

---

## 技術細節

### 誰視為「系統」（不受隔離管制）

以下身分的指派自動放行：

- `dashboard`（儀表板操作，人類身分）
- `webhook`（來自 webhook 的排程任務）
- `goal-loop-driver`（自主目標迴圈）
- `cron`（排定任務）
- `heartbeat`（心跳回應）
- `autopilot`（自動化規則，前提是規則本身經驗證）

外部 A2A 呼叫預設用 `a2a-client` 身分，**不在清單內**。僅當 `[acp] trusted = true` 時才納入。

`[acp] trusted = true` 等於信任每一個能以 gateway 的作業系統使用者身分啟動 ACP 伺服器（`duduclaw acp server`）的本機程序：伺服器從標準輸入讀取 JSON-RPC，不驗證呼叫者。v1.82 起 ACP 伺服器不能在 AI 員工的工作階段中啟動，偵測到 AI 工作階段環境變數，或員工身分（`DUDUCLAW_AGENT_ID`、`DUDUCLAW_AGENT_TOKEN`、`DUDUCLAW_HOOK_TOKEN`）時拒絕，Bash 防護也不讓員工執行這個指令。ACP 工作階段沒有綁定單一員工（每則訊息由 `contextId` 指定對象），所以在 `none` 模式下 ACP 只能把工作交給預設（main）員工，其他對象一律拒絕。

上述名稱（加上 `a2a-client`、`default`、以及任何 `__` 開頭的名稱）是**保留字**，不能拿來建立 AI 員工，否則等於幫自己發一張通行證。

這些名稱也不會被接受為 MCP 行程的身分。MCP 的 `create_agent` 工具、儀表板與 `duduclaw agent create` 指令建立員工時都拒絕這些名稱，gateway 啟動員工的 MCP server 時也一律帶上該員工的目錄 id；在沒有員工使用這些名稱的情況下，宣稱自己是 `dashboard`、`cron`、`goal-loop-driver`、`heartbeat`、`autopilot` 或 `webhook` 的行程，只可能是自己宣稱的。這樣的行程會被解析成不受信任的身分，上面的紀錄檢查也會拒絕它。替換發生時，`tool_calls.jsonl` 會留一筆紀錄（工具 `mcp_identity`、reason `system_sender_identity`），寫明被宣稱的名稱與來源（`env` 代表 `DUDUCLAW_AGENT_ID`，`config` 代表 `[general] default_agent`），同一個行程只記一次。

### 這道防線管得到什麼、管不到什麼

管得到：AI 員工之間透過平台功能互相派工的每一條路徑（MCP 工具、任務板、多步驟計畫、例行工作、任務隊列、外部 A2A）。這是**組織權限邊界**，讓「誰能叫誰做事」跟著組織圖走。

管不到（設計上的已知邊界，不是 bug）：

- **舊格式任務**：1.52 版對完全沒有發送者欄位的隊列任務仍然放行，只記一筆 warning（避免升級時把還在排隊的工作全部打掉）。下一版改為拒絕。
- **設定檔層級的改動**：從 v1.52 起，PreToolUse hook 凍結了敏感的組織資料欄位：agent 無法透過 Write/Edit/Bash 工具改寫 `agent.toml` 的 `name` / `reports_to` / `department`、整段 `[capabilities]` 權限範圍（Team-as-Agent 審查後加入）、`config.toml` 的 `[delegation]` / `[acp]` 段、`.claude/settings.json` 或 `identity.key`。2026-10 起，AI 員工完全不能寫自己目錄裡任何一個 `.mcp.json`（不只身分區塊），也不能寫那裡的 CLI 設定（任何一層的 `.claude/` 與 `.claude.json`，最上層的 `.codex/`、`.gemini/`、`.grok/`、`.agents/`）；管理者仍只檢查 `.mcp.json` 的身分欄位。更改這些設定必須走儀表板或 `agent_update` MCP 工具，由經過審驗的正式管道進行。同一個 hook 也讓 AI 員工改不了自己 `agent.toml` 的安全設定，也碰不到 DuDuClaw 資料目錄裡的狀態，規則與限制見[安全防護](05-security-defense.md)。跨員工檔案修改（例如改別人的 SOUL.md）亦被拒絕。非 Claude runtime（codex 等）在 workspace-write 沙箱下無法寫入 `~/.duduclaw/` 目錄，提供沙箱層防線。只有 FullAccess 沙箱例外，屬操作者顯式選擇的極端權限。
- **系統與人類發起的操作**：人從儀表板建立的排程、任務與技能，以及 webhook、定時與自動化規則，都是操作者的指令，不受 AI 員工之間的委派範圍限制。

### 可見範圍過濾

`list_agents` 和 `agent_status` 指令只回傳 caller 有權看見的員工清單。

根據政策，可見範圍包括：

- 自己
- 自己的整個子樹
- 自己的所有祖先
- （`department` 政策）同部門的所有員工
- （所有政策）白名單配對夥伴

試圖探測不可見員工（例如 `agent_status bob` 但 alice 無權看 bob）會回「not found or not visible」，不區分兩者。

### 禁止自助提權

`create_agent` 建立新員工時，caller 只能把新員工掛在自己或自己子樹內的節點。

- 頭目只能建立自己的直屬下級，或接在下級底下
- 不能建立員工掛到主管底下（除非操作者就是那個主管或更上層）
- Dashboard 建立員工不受限（人類操作）

`agent_update` 對員工自己的設定也有對應規則。AI 員工不能對自己送出 `reports_to`、`db_sources`、`db_sources_add`、`db_sources_remove`、`budget_cents` 或 `role`：整個呼叫會被拒絕，並記為 `agent_authority_refused`。這些設定決定員工向誰負責、可以讀哪些資料庫、可以花多少錢，以及是否被當成主 agent，由它的主管（委派政策允許的上級）或操作者調整。修改下屬的設定與以前相同；AI 員工仍可修改自己非權限類的欄位（顯示名稱、模型、心跳等）。

### 被移除員工的名稱仍被保留

`agent_remove` 不會刪除員工：它把目錄移到 `~/.duduclaw/agents/_trash/<id>_<14 位數時間戳>`。如果沒有再加一條規則，主管可以先移除一個下屬，再用 `create_agent` 建立同名員工，新的席位會帶著那個名稱，卻沒有操作者替舊席位設下的任何控制（`CONTRACT.toml`、`[capabilities]` 限制、沙箱設定）。

所以 AI 呼叫端不能建立名稱符合以下任一條件的員工：

- `_trash/` 裡有對應項目（比對完整 id），
- 目錄已不存在，但 `org.toml` 仍記錄這個名稱，或
- 因為無法列出 `_trash/` 而無法檢查（fail closed）。

每個 MCP 呼叫端都算 AI 呼叫端。CLI 的建立路徑（`duduclaw agent create`、pack 安裝、`migrate from`）在環境裡看到 agent 身分（`DUDUCLAW_AGENT_ID`／`DUDUCLAW_AGENT_TOKEN`）時套用同一條規則，`agent-file-guard` hook 也會擋下 Bash 的 `duduclaw agent create <保留的名稱>`。換一個名稱永遠可以。`agent_remove` 會告訴 AI 該員工已被移除、管理員可以還原、名稱已被保留；它不再回傳 trash 路徑或 `rm -rf` 提示。

操作者不受限制：Dashboard 與坐在終端機前的人可以重用這個名稱。還原或清除被移除的員工，要手動處理 `~/.duduclaw/agents/_trash/<id>_<時間戳>`，Dashboard 沒有對應的控制項。拒絕會以 `agent_name_reserved` 記進 `security_audit.jsonl`（`requested_name`、`path_kind` = `mcp_create_agent`／`cli_scaffold`／`cli_bash_agent_create`、`reason` = `removed_to_trash`／`dangling_org_record`／`trash_unlistable`）；移除則記為 `agent_removed`（`subject`、`moved_to_trash`）。

限制：Claude 與 Codex 員工的身分放在 `.mcp.json`，不在 Bash 環境裡，所以 CLI 無法得知從它們的 Bash 執行的 `pack install` 或 `migrate from` 是 AI session；Bash 的規則是啟發式判斷，真正的隔離是不給 agent Bash。已用員工自己的註冊資訊經真的 MCP server 實測（移除、同名重建被拒、換名字可建立、hook 的攔阻、稽核紀錄）；CLI 建立員工的那條路徑只有單元測試。

透過 HTTP、使用非內部 MCP 金鑰呼叫的 `create_agent` 與 `agent_remove`，改以該金鑰自己的 client id 判定（以前會被當成伺服器行程的預設 agent），所以上面的子樹檢查會套用在真正的呼叫端上。

---

## 身分驗證（進階）

### MCP 身分 Token 機制

從 v1.52 起，每個 agent 的 MCP 呼叫都帶上一組簽名身分 token，防止冒充。

**工作原理**：

1. Gateway 啟動時在 `~/.duduclaw/identity.key` 生成 256-bit 隨機密鑰（Unix 權限 0600；Windows 使用受限 ACL）
2. Spawn 子 agent 時，gateway 產生簽名 token（HMAC-SHA256，綁定 agent ID）
3. Token 注入環境變數 `DUDUCLAW_AGENT_TOKEN`，子 agent 啟動時帶著它
4. MCP server 端驗證 token 有效性與授權者身分

**v1.80.0 起預設嚴格模式**，既有安裝未填設定時也適用：`config.toml [delegation] require_identity_token = true`。缺少或無效權杖會拒絕 MCP 啟動；設定讀不到或格式錯誤也拒絕身分。只有明確填入布林值 `false` 並提供有效寬限期限才啟用寬鬆模式，閘道每次啟動都會警告。寬鬆模式接受未驗證的員工宣告，仍有冒充風險，只適合短暫升級過渡。

寬鬆模式必須同時設定 `require_identity_token = false` 與 `[delegation] identity_token_grace_until`：後者須為加引號的 RFC3339 UTC 時間（`Z` 或 `+00:00`），晚於現在且不超過未來 30 天。缺少、無效、非 UTC、過期或超過上限時會恢復嚴格模式，每個行程只記錄一次錯誤。身分驗證會重查期限，即使呼叫端曾快取寬鬆模式也一樣。Unix 另從已開啟的檔案描述元要求擁有者等於有效 UID、硬連結數為 1；macOS 拒絕任何延伸 ACL 項目，ACL 查詢失敗也拒絕（ENOENT 表示沒有 ACL）。其他 Unix 的延伸 ACL 未檢查。一旦觀察到某個 home 的期限過期或無效，該行程就會持續對此 home 強制嚴格模式；回撥時鐘或修改期限都無法重新放寬。此鎖定不會跨行程重啟保存。

閘道會為既有及新建金鑰記錄 `identity.key.initialized`。標記存在後金鑰遺失，或金鑰讀不到、格式或權限錯誤時，兩種模式都拒絕身分。初始化失敗會停止閘道啟動。建立程序使用跨行程鎖、不可預測的私有暫存檔，以及不覆寫目的地的原子安裝。Unix 要求 `0600`；Windows 從已開啟的 handle 驗證 reparse 狀態、擁有者及 ACL。系統與佇列寄件者名稱即使帶有有效權杖，也不能成為已驗證員工。

**升級步驟**：保留原本金鑰及標記，先重啟閘道以重新產生員工 MCP 設定，再重啟舊員工行程。若暫時設為 `false`，重啟完成後改回 `true` 或移除設定。Windows 舊金鑰若授權過寬，需先修復 ACL。遺失金鑰時請還原原檔，不要刪除標記。首次初始化中斷可能需要管理員復原。復原方式、平台限制與同帳號威脅範圍見[安全防護](05-security-defense.md#mcp-員工身分驗證)。

### 組織資料保護

#### 凍結目標

Agent 經檔案工具（Write/Edit/Bash）的變更會被 PreToolUse hook 攔截：

| 檔案 | 欄位 / 區塊 | 原因 |
|------|-----------|------|
| `agent.toml` | `[agent]` 的 `name`, `reports_to`, `department` | 改這些等於改組織圖，自助提權漏洞 |
| `agent.toml` | 整段 `[capabilities]` | 這是權限範圍（`allowed_tools`／`denied_tools`、`computer_use`／`browser_via_bash`／`os_native`／`git_credentials` 四個開關、`db_sources`、審批／不可逆／task-scoped 工具清單、`autonomy_level`、`wiki_visible_to`）。團隊角色成員以員工工作區為 cwd 執行，hook 因此把它判成員工本人，這裡曾是便宜的第三方模型唯一能放寬「約束自己那份 envelope」的地方。比對走兩邊鍵的聯集，之後版本新增的權限鍵也一併凍結 |
| `config.toml` | `[delegation]`, `[acp]` 全段 | 政策設定涉及全團隊安全，不能隨意改 |
| `.mcp.json`（員工目錄內任何一層） | AI 員工：整個檔案；管理者：`DUDUCLAW_AGENT_ID`、`DUDUCLAW_AGENT_TOKEN` | CLI 會以管理者的系統使用者身分啟動檔案列出的每一個伺服器，所以 AI 員工完全不能寫；管理者只檢查身分令牌（改掉等於冒充別人） |
| `.claude/`、`.claude.json`（任何一層），`.codex/`、`.gemini/`、`.grok/`、`.agents/`（最上層） | AI 員工：全部 | 裡面的設定、hook、自訂指令與子代理會在 CLI 於該目錄啟動時載入。複製到員工目錄裡的專案也算：專案的 `.claude/` 可以讀，不能寫 |
| `.claude/settings.json` | 整個檔案 | 權限清單等敏感設定統一由儀表板管理 |
| `identity.key` | （整個檔案） | 簽章密鑰，任何更動都破壞身分驗證 |

對 AI 員工身分的呼叫者，hook 另外凍結員工自己 `agent.toml` 的安全設定與 DuDuClaw 資料目錄裡的狀態，見[安全防護](05-security-defense.md)。

#### 正確的變更管道

需要改這些設定時：

- **修改 `name`、`reports_to`、`department`** → 儀表板「AI 員工 → 詳情 → 編輯」，或用 MCP `agent_update` 工具（AI 員工可以用它改下屬，不能改自己的 `reports_to`，見上文）
- **調整權限或新增工具** → 儀表板「AI 員工 → 進階設定」、MCP `agent_update` 工具，或由操作者用一般編輯器改 `agent.toml [capabilities]`。這三條都不經這個 hook（hook 只看得到 Claude Code 自己的 Write／Edit／Bash 呼叫），所以員工（含它的團隊角色成員）無法從 session 內走這條路。透過 `agent_update`，AI 員工可以把資料庫來源授權給下屬，但不能授權給自己
- **調整權限或新增工具** → 儀表板「AI 員工 → 進階設定」，或編輯 `agent.toml [capabilities]` 再手動指定（不走檔案工具）
- **改委派政策或白名單** → 儀表板「設定 → 進階設定 → 委派權限」，或直接編輯 `config.toml [delegation]` 再重啟 gateway
- **新增 MCP server** → 管理者在儀表板「進階設定 → MCP 伺服器」新增，或在儀表板提出 MCP 安裝申請、由管理者核准。AI 員工不能靠編輯 `.mcp.json` 新增；管理者手動修改請用一般編輯器，不要在員工目錄裡啟動 `claude`（那個 session 會被當成該員工判定）。升級後請執行 `duduclaw doctor`，它會列出員工 `.mcp.json` 裡不是 DuDuClaw 寫入的每一個伺服器

攔截會記在 `~/.duduclaw/tool_calls.jsonl` 帶 `org_placement_denied` 標記，便於除錯。

#### 系統身分無限制

系統發送者（dashboard、webhook、cron、autopilot）操作不受限，可改任何設定。這是由設計保證的：這些來源都是操作者的意志體現。這只適用於 gateway 自己的路徑；宣稱自己是這些名稱的 MCP 行程，會被當成不受信任的身分（見上文「誰視為系統」）。

### 白名單輸入的彈性

Dashboard 委派權限卡編輯配對時，兩個欄位都接受：

- **AI 員工顯示名**（`agent.toml [agent] display_name`）：例如「Alice」
- **目錄名**（`agent.toml [agent] id`）：例如「alice-engineer」

輸入時檢索會同時掃描兩個欄位，但儲存一律正規化為目錄名，保證配對穩定不會因為顯示名改動而失效。

### 團隊部署時的自動部門

使用儀表板的「部署新團隊」功能時，不需要逐一編輯成員的 department 欄位：

1. 上傳或選擇產業範本（`team.toml` 會定義 `[team] industry`，例如 `retail`, `healthcare`）
2. 部署時所有前台 agent（客服、銷售等）+ 背景 worker（資料整理、報表等）的 `department` 自動設為該產業代碼
3. 產業包單獨安裝時也帶上 department，新員工加進去時手動指定同部門或用儀表板一次改多個

這樣全隊自動同部門，符合大多數產業團隊的組織結構。需要跨部門協作再補白名單配對。

---

## 常見 Q&A

**Q：升級後員工派不動工作了**

A：檢查錯誤訊息。若是「不同部門」，補齊 `department` 欄位或加白名單配對。若訊息寫「層級不足」，檢查 `reports_to` 樹結構。

**Q：要不要開啟 `policy = "open"`**

A：不建議。預設 `department` 等同「人人有權派下屬，同事可幫忙」，這是常見協作模式。回到 `open` 只應該是臨時除錯用。

**Q：白名單配對有數量上限嗎**

A：從儀表板存檔時一次最多 200 組。需要更多，通常代表該調整組織結構或部門劃分，不宜繼續加例外。

**Q：新員工 `department` 欄位要填什麼**

A：填部門代碼就行（例如 `sales`、`engineering`、`hr`）。字面對比，大小寫敏感。空值或不設 = 無部門，不與任何人算同部門，只能透過上下級或白名單協作。

---

## 組織資料的權威來源

從 v1.52 起，組織結構有一個中央權威儲存，防止多人編輯導致不一致。

### `org.toml`，組織圖的單一事實來源

Gateway 首次啟動時，自動掃描所有 agent 目錄下的 `agent.toml`，把組織資料（`reports_to`、`department`）匯入到 `~/.duduclaw/org.toml` 中央檔案。之後所有對組織結構的變更都透過這個檔案進行：

```toml
# ~/.duduclaw/org.toml，v1.52+ 新增
[agents."alice-engineer"]
display_name = "Alice"
reports_to = "sales-lead"
department = "sales"

[agents."bob-qa"]
display_name = "Bob"
reports_to = "alice-engineer"
department = "sales"
```

這個檔案由 gateway 管理，直接編輯時格式壞掉可能導致啟動失敗，建議改用指令。

### 三個指令管理組織結構

#### 1. `duduclaw org sync`，同步本機 agent.toml 到權威檔

操作者在終端執行（**不是 AI 員工工作階段裡執行**）：

```bash
duduclaw org sync
```

掃描所有 agent 目錄下 `agent.toml [agent]` 的 `reports_to` / `department` 欄位，更新到 `~/.duduclaw/org.toml`。如有衝突（例如 alice-engineer 在權威檔裡是 sales，但本機 `agent.toml` 寫的是 engineering），指令會列出每一筆差異並提示確認。

**什麼時候用**：

- 手動編輯了某個 agent.toml 的組織欄位，想把改動同步到權威檔
- 從舊版本升級來，agent.toml 還有組織資料但權威檔空空的

#### 2. `duduclaw org show`，檢視目前的組織結構

```bash
duduclaw org show
```

以樹狀或表格顯示所有員工、誰匯報給誰、各員工的部門。便於確認組織圖是否符合預期。

#### 3. `duduclaw doctor`，診斷組織資料不一致

```bash
duduclaw doctor
```

掃描並回報以下問題：

- 權威檔遺失或格式錯誤
- agent.toml 中的 `reports_to` 或 `department` 與權威檔不一致（稱為「漂移」）
- 懸空的 reports_to（指向不存在的員工）
- 循環依賴（A→B→C→A）

輸出格式清楚列舉每個問題與建議修復步驟。

### 為什麼要搬：組織結構是決策，不是數據

舊版本允許 agent 手改自己目錄下的 `agent.toml [agent]` 欄位，直接影響委派判定（例如改 `reports_to` 就改了上司）。這創造了一個漏洞：一個員工可以自助改組織圖，達成提權目的。

新版本把組織資料改成**中央權威**，代表：

- **誰決定誰匯報給誰**：是操作者（人類），不是 AI 員工
- **手改不生效**：編輯 agent.toml 的組織欄位只會被 doctor 檢舉漂移，不會自動改變委派行為
- **改組織要走流程**：儀表板或 `duduclaw org sync` 指令，確保每一次變更都有人類的簽核意圖

---

## 跨員工檔案隔離

AI 員工之間應該涇渭分明，一個員工不應能改動另一個員工的檔案。

### 檔案工具禁止跨境

v1.52 之後，Write / Edit / Bash 工具對檔案路徑有邊界檢查：

- **同員工目錄內 ✅**：alice-engineer 能讀寫 `~/.duduclaw/agents/alice-engineer/` 下的所有檔案
- **其他員工目錄內 ❌**：alice-engineer 試圖修改 bob-qa 的 SOUL.md 或記憶檔 → **工具執行被拒**，寫入 `tool_calls.jsonl` 帶 `access_denied` 標記
- **全局敏感檔 ❌**：alice-engineer 無法改 `~/.duduclaw/config.toml`、`org.toml`、`identity.key` 等全局檔案

### PreToolUse hook 攔截層

任何檔案 Write / Edit / Bash 操作都經 hook 檢查，拒絕後立即返回錯誤。無需等到檔案 I/O，防止競態與日誌洩漏。

### 沙箱層防線，非 Claude runtime

Codex 等非 Claude runtime，在 `workspace-write` 沙箱下無法寫入 `~/.duduclaw/` 目錄。即使 PreToolUse 有漏洞，沙箱會在系統層阻止。只有 FullAccess 沙箱（操作者顯式選擇的極端權限）會開放，此時應視為授予該員工臨時全域存取。

### 合法跨員工變更的管道

若需改動另一個員工的設定（例如主管調整下屬的 department）：

1. **員工基本資料**，儀表板「AI 員工 → 詳情 → 編輯」（由人類/系統操作者進行）
2. **組織結構**，`duduclaw org sync` 或儀表板「進階設定 → 組織結構」
3. **能力權限**，儀表板「AI 員工 → 進階設定」或用 MCP `agent_update` 工具（需管理員驗證）

這些管道都是人類決策的體現，不會被員工自助繞過。

管理員 AI 設定在提出者確認後，透過儀表板管理路徑執行，不經過 AI 對 AI 的委派，因此委派政策不授予也不限制這條寫入路徑。`agent_update` 的獨立限制仍適用於所有委派政策。詳見[管理員 AI 設定](79-admin-ai-settings.md)。
