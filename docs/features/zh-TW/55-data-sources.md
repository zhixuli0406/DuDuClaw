# 資料來源與原生資料庫連接器

> 去識別化規則能遮的欄位，前提是它找得到那個欄位。這篇講的就是「找得到」這件事怎麼做到：不論資料是從你自己的 MCP server 回來、從客戶自己的 MCP server 回來,還是 DuDuClaw 直接接進去的資料庫。

---

## 這個功能補上的缺口

2026-09 之前,`db_field` 規則(`fields = ["res.partner.name", "hr.employee.*"]`)只認得 Odoo。`model.field` 這套寫法是 `json_path` 規則的語法糖,而它展開時要對照的表(哪個工具會回傳哪張表、記錄在回傳 JSON 裡的哪個位置、欄位名經過 mapper 轉換後還在不在)是寫死在 Rust 常數 `ODOO_TOOLS` 裡的一張表。`db_field` 沒有辦法指向 Odoo 以外的任何東西。

底下還有一層更深的缺口。去識別化從頭到尾只攔得到 DuDuClaw 自己的 MCP server,節流點只有 `duduclaw mcp-server` 內的單一一處。客戶**自己**接的 MCP server(Postgres MCP、MySQL MCP、鼎新 ERP bridge,寫在 agent 的 `.mcp.json` 裡)是 Claude CLI 直接啟動的,回傳結果從來沒有經過這條管線。就算把 Odoo 那張表改成可插拔,對這些 server 一樣沒有幫助,因為資料根本沒有機會走到去識別化這一步。

這個功能同時補上兩塊:一份任何 `db_field` 規則都能指向的**登錄表**,以及兩種讓資料來源的記錄真的流經去識別化的路徑:給已經在用的 MCP server 用的**proxy**,以及給沒有 MCP server 的資料庫用的**原生連接器**。

---

## 兩種資料來源

| 類型 | 描述的內容 | 記錄從哪裡來 | 設定位置 |
|---|---|---|---|
| 經工具回傳的登錄項 | 哪些 MCP 工具會回傳哪張表的記錄,以及記錄在回傳 JSON 裡的位置 | 任何 MCP server(DuDuClaw 自己的,或是透過 MCP proxy 接進來的外部 server) | `[redaction.data_sources.<name>]` |
| 原生資料庫連線 | DuDuClaw 自己開的一條 PostgreSQL / MySQL / SQLite 連線 | DuDuClaw 自己的 `db_select` / `db_query` MCP 工具,不經過任何外部 server | `[db_sources.<name>]` |

兩種來源用同一套命名方式引用:`db_field` 規則的 `source` 欄位,以及儀表板上同一張「資料來源」卡片,兩種都會列在裡面。

---

## 第一層:資料來源登錄表

`[redaction.data_sources.<name>]` 描述三件 `db_field` 規則自己帶不了的事實:哪些工具會回傳一張表的記錄、每次呼叫時表名怎麼判斷、記錄放在回傳 JSON 的哪個位置:

```toml
[redaction.data_sources.crm_pg]
label = "客戶 CRM 資料庫"
tools = ["pg_query", "pg_select"]          # 至少一個,精確名稱或尾碼 * glob
table_arg = "table"                        # 跟固定的 `table = "customers"` 二擇一
record_paths = ["$.rows[*]", "$[*]", "$"]  # 這已經是預設值
key_alias = { name = "customer_name" }     # 只有工具會改欄位名時才需要
```

`db_field` 規則接著引用它:

```toml
[redaction.rules.crm_customers]
type = "db_field"
source = "crm_pg"          # `connector` 仍可用,是已棄用的別名
fields = ["customers.name", "customers.address", "orders.*"]
category = "DB_FIELD"
```

有兩個來源是內建的,不能被重新定義:`odoo`(原本的 `ODOO_TOOLS` 表,現在改用登錄項表達,共九個工具,固定表與動態表混合,經過 mapper struct 轉換的工具各自帶欄位別名)與 `duduclaw_db`(綁定 `db_select`,下面會說明)。`source` 與 `connector` 兩個都不填,仍然預設是 `odoo`,所以登錄表出現前的舊設定不會變意思。

表名不再一定要有點號。`db_field` 的驗證規則從 Odoo 的 `model.model` 形狀放寬,也接受一般的 SQL 識別字(`customers`、`public.customers`)。除此之外 `db_field` 的 fail-closed 行為不變:未知的 `source`、空的 `tools` 清單、寫錯的 `record_paths`、不符樣式的 `table.column` 字串,一律載入失敗,不會悄悄跳過。

---

## 第二層 a:MCP proxy,連別人寫的 server 也一起遮

`duduclaw mcp-proxy --server <name> -- <cmd> [args…]` 是一個隱藏的內部子指令:一支坐在 Claude CLI 與某個外部 MCP server 之間的 stdio JSON-RPC 轉發程式。當某個 agent 這一輪的去識別化是生效的,gateway 會改寫那個 agent 的 per-spawn `.mcp.json`,讓每個非 `duduclaw` 的**stdio** server 改成透過這支 proxy 啟動,而不是直接啟動。這次涵蓋通道回覆的 Claude CLI spawn(一般 spawn 與 one-shot PTY 備援,都在 `channel_reply.rs`),也涵蓋派工／cron／心跳／goal-loop 輪次的 spawn(`claude_runner.rs` 的 `prepare_claude_cmd`,經同一個共用的 `mcp_proxy_cli_args`)。proxy 套用的正是內建節流點在做的那兩個操作:

- `tools/call` 請求的 `arguments` 走一樣的 egress 決策(`Deny` 直接在這裡以 JSON-RPC 錯誤回覆,呼叫永遠不會到 upstream;`Allow` 可能會把白名單工具的 `<REDACT:…>` token 還原成真值);
- 對應回應的 `result` 走一樣的 `redact_value` 管線,工具名稱以 `<server>.<tool>` 加上命名空間,讓 `match_tool = "crm_pg.pg_select"` 不會意外命中同名的 DuDuClaw 工具。

其餘一切,包括 `initialize`、`tools/list`、通知、upstream 主動發起的請求,以及任何無法解析成 JSON 的行,一律原樣轉發。被包裝的 server 原本 `env` 區塊裡的憑證透過環境變數 `DUDUCLAW_MCP_PROXY_ENV`(一段 JSON)傳遞,不走 `argv`,因為 Linux 上 `/proc/<pid>/cmdline` 是任何人可讀,`/proc/<pid>/environ` 則不是。這裡一樣是 fail-closed:proxy 跑的是跟 `duduclaw mcp-server` 完全相同的 `McpRedactionLayer::try_init` 三種結果,去識別化未啟用就是純轉發,設定壞掉就是拒絕啟動,絕不轉發任何未遮蔽的內容。

**目前還沒涵蓋的部分:**

- **HTTP/SSE 型 MCP server。**這種 server 沒有子行程可以包,所以改寫邏輯直接放過它們,只留一行警告日誌,它們的工具結果照樣未遮蔽地送進模型。
- *(已不再是缺口:PTY session pool 已於 2026-09 移除,現在每次 Claude spawn 都是改寫機制本來就掛得上的單次 spawn。)*
- **codex。**這幾個 runtime 自己的 MCP 註冊完全還沒接上 proxy。

---

## 第二層 b:direct-API 工具迴圈(openai-compat)

CLI 類後端靠 `duduclaw mcp-server` 或 `duduclaw mcp-proxy` 拿到去識別化;透過 `duduclaw-llm` 的 `run_tool_loop` 驅動的模型(openai-compat runtime,例如 API 模式的 Grok/DeepSeek/MiniMax agent)是直接跟行程內的 `ToolRegistry`對話,沒有子行程可以攔。`duduclaw-llm` 為此新增了 `ToolInterceptor` trait:`before_call(server, tool, args)` 可以在派發前拒絕或改寫引數,`after_call(server, tool, args, &mut result)` 可以在事後改寫模型會看到的結果。gateway 的 `RedactionToolInterceptor` 就是這個 trait 的實作,對接的是管線其他地方共用的同一個 `RedactionManager`,所以同一條規則不管模型是透過 `duduclaw mcp-server`、MCP proxy,還是這條行程內路徑接觸到工具,行為都一致。還有一條工具派發路徑兩邊都還接不到:`local_llm.rs`,本機推論模型呼叫工具的迴圈,它的工具結果目前一樣沒有被遮蔽。

---

## 原生連接器(`duduclaw-db`)

對完全沒有 MCP server、只有一顆 PostgreSQL / MySQL / SQLite 資料庫的客戶,`duduclaw-db` crate 是一套第一方、唯讀的 SQL 連接器,自帶四個 MCP 工具。因為它是透過 DuDuClaw 自己的 MCP server 派發,結果直接抵達去識別化節流點,不需要多跳一次 proxy。

### 三道各自獨立的唯讀保證

1. **語句守門**:最便宜、單獨看也最不可信的一層,必須是單一語句,以 `SELECT` 或 `WITH` 開頭,字串字面值以外不得有 `;`。一個會寫資料的 CTE(`WITH x AS (DELETE … RETURNING *) SELECT * FROM x`)故意能通過這一層,因為它就是單一的 `WITH` 語句,真正擋下它的是第二層。
2. **driver 層唯讀**:PostgreSQL 跑 `BEGIN READ ONLY`,MySQL 跑 `START TRANSACTION READ ONLY`,SQLite 以唯讀檔案控制代碼開啟。讓寫入真的不可能發生的是這一層,不是上面那個像解析器的守門。
3. **上限**:`max_rows`(預設 200,硬上限 1000)與 `timeout_ms`(預設 10 秒,下限 100 毫秒,上限 120 秒)限制單次呼叫能花多少成本。

### 設定一個來源

```toml
[db_sources.crm_pg]
label = "客戶 CRM 資料庫"
driver = "postgres"                       # postgres | mysql | sqlite
url = "secret://env/CRM_PG_DSN"           # 或 url_enc = "<密文>"
allowed_tables = ["customers", "orders"]  # 必填、不可空;["*"] 代表全部
max_rows = 200
timeout_ms = 10000
```

`url` 走專案的 `secret://<backend>/<name>` 憑證慣例。除非 driver 是 `sqlite`(此時值是檔案路徑而非憑證),否則明文連線字串會在載入時被拒絕:一條帶密碼的 DSN,本來就不該躺在 `config.toml` 裡。

`allowed_tables = ["*"]` 是允許的,而且是唯一會連帶解鎖 `db_query`(下面會說)的設定:一份真正的資料表清單代表「可以碰,但只能透過 `db_select`,而 `db_select` 的資料表是驗證過、綁定過的識別字」;沒有真正的 SQL 解析器,自由 SQL 沒辦法對照一份資料表白名單來檢查,所以只要有白名單,整個工具就整支拒用,不做半調子過濾。

### 授權某個 agent 存取

跟其他所有 capability 一樣,預設拒絕。現在通常不用再手改 `agent.toml`:可以在儀表板「設定 → 去識別化」的新增精靈第 4 步,或資料來源列表上的授權對話框勾選;也可以到該 agent 設定頁「工具與權限」分頁的「可使用的資料庫來源」清單勾選;或者直接在對話裡跟 agent 說「把這個來源開給你」,MCP 工具 `agent_update` 認得 `db_sources`／`db_sources_add`／`db_sources_remove`。三條路最後都落在同一個地方:

```toml
# agent.toml
[capabilities]
db_sources = ["crm_pg"]
```

MCP 派發節流點每次呼叫都重讀這份設定,所以不管走哪條路,授權變更立即生效,新的一輪對話馬上就看得到工具,不用重啟 gateway。

兩道關卡,兩個都要過:`Scope::DbRead`(`db:read`,第二十三個 MCP scope)加上這份非空授權清單,在 MCP 派發節流點就先檢查一次,任何工具處理函式執行前;接著在處理函式內部再檢查一次指定的 `source` 名稱,所以就算授權清單是 `["crm"]`,也碰不到剛好用同一種 driver 的 `payroll` 來源。

### 四個工具

| 工具 | 引數 | 回傳 |
|---|---|---|
| `db_sources` | 無 | `[{name, label, driver}]`:只列這個 agent 被授權**且**真的載入得起來的來源;已授權但壞掉的來源會附上原因,不會被悄悄漏掉 |
| `db_tables` | `source` | `{tables: [{name, columns: [{name, type}]}]}`,依 `allowed_tables` 過濾 |
| `db_select` | `source`、`table`、`columns?`、`filter?`(`[{column, op, value}]`,`op` 為 `= != < <= > >= like in` 之一)、`order_by?`、`limit?` | `{rows, row_count, truncated}`:識別字經過驗證並引號化,每個值都以參數綁定 |
| `db_query` | `source`、`sql`、`limit?` | 同樣的形狀。**只有來源的 `allowed_tables` 剛好等於 `["*"]` 才能用**,否則連連線都不開就直接拒絕 |

欄位值的轉換是刻意設計過的,不是 driver 解出什麼就照樣送:布林維持布林;整數與浮點數變成 JSON number;`NUMERIC`/`DECIMAL` 變成**字串**(用浮點數會讓金額進位跑掉);時間戳記變成 ISO-8601 字串;`bytea`/`BLOB` 變成 base64;JSON 欄位解析後回傳,不會被二次編碼。遇到任何一種這裡不認得的型別,會回傳誠實的佔位字串 `"<unsupported type: NAME>"`,不會用猜的、也不會悄悄丟掉:丟掉一個欄位鍵,會讓針對那個欄位寫的去識別化規則靜靜地什麼都命不中,沒有人會發現。

SQLite 查詢（含診斷快照）的每個 TEXT／BLOB 與 SQLite 編碼資料列上限為 1 MiB；SQL 文字上限為 64 KiB，欄數最多 128、運算式深度最多 64、函式參數最多 32。每份查詢結果有 4 MiB 預算，計入欄名、JSON 跳脫、base64 膨脹，以及保守估計的每列與每值額外空間。欄位會在轉換前檢查，超過位元組預算時，整筆查詢回傳錯誤。既有列數上限（以 `truncated` 標示）與逾時限制仍適用。

連線池是每次呼叫現開,不做快取,所以憑證輪替或 `[db_sources.…]` 設定的修改,下一次呼叫就生效,不用等重啟。

### 內建的 `duduclaw_db` 登錄來源

`duduclaw_db` 只綁一個工具 `db_select`,表名讀呼叫本身的 `table` 引數,記錄位置在 `$.rows[*]`,欄位名原樣通過不改名。這代表對**任何**一個 `[db_sources.*]` 連線寫 `db_field` 規則,都可以重用這一個內建來源,寫成 `source = "duduclaw_db", fields = ["customers.name"]` 即可,不用另外登錄任何東西,因為這個綁定只認 `table` 這個引數本身,不管是哪一個 `db_sources` 連線發出的呼叫。如果剛好有兩個不同連線都有一張叫 `customers` 的表,而你只想遮其中一個,就要改寫成一條明確的 `json_path` 規則,加上 `match_args = { source = "crm_pg", table = "customers" }`(`source` 與 `table` 都是 `db_select` 呼叫本身的頂層引數,可以任選一個或兩個都用來限定命中範圍)。`db_query` 在登錄表裡刻意不綁任何規則:一段自由 SQL 回傳的欄位由語句本身的投影決定,光看呼叫本身沒有真正的解析器,沒辦法知道「這一列屬於哪張表」。

---

## 地端檔案(CSV／Excel／文字)

`db_field` 規則能遮 Postgres 或 Odoo 的欄位,是因為兩條路徑最後都會走到一次 MCP 工具呼叫,那是去識別化唯一看得到 key 名稱的地方。agent 自己磁碟上的檔案,預設沒有這道節流點:Claude CLI 內建的 `Read`(以及透過 `Bash` 跑的 `head`／`cat`)不是 MCP 工具,`customers.csv` 這樣讀進來會整份原樣進模型的上下文,任何規則都看不到。通道附件讓這個缺口更明顯,不是更輕:`format_attachment_ref` 只把存檔路徑附在訊息文字後面,agent 照樣得靠 `Read` 才能打開它。`office_script`／`sheets_read` 雖然已經經過節流點,但只有樣態規則,一樣沒有欄位概念。PostToolUse hook 又改不了工具已經回傳的結果,「事後遮」從來就不是一個選項,唯一的路是把讀檔本身變成 MCP 呼叫,再把內建那條回頭路擋住。

### 三個工具,一道路徑圍欄

| 工具 | 引數 | 回傳 | 上限 |
|---|---|---|---|
| `file_read` | `path`、`max_bytes?` | `{path, table, text, truncated}` | 512 KiB,僅限純文字 |
| `csv_read` | `path`、`delimiter?`、`has_header?`(預設 `true`)、`limit?`(預設 200)、`offset?` | `{path, table, columns, rows, row_count, truncated}` | 檔案 ≤ 64 MiB,`limit` 上限 2000 |
| `xlsx_read` | `path`、`sheet?`、`limit?`、`offset?` | 同上形狀,另加 `sheet` 與 `sheets` | 檔案 ≤ 32 MiB(試算表解析器展開後遠大於磁碟大小,所以上限比 CSV 更緊) |

`table` 一律是檔名本身含副檔名,`customers.csv`,不是 `customers`。每個路徑在讀一個位元組之前都先過同一道圍欄:canonicalize,然後要求落在 agent 自己的目錄、`<agent_dir>/attachments`、`<home>/attachments`,或 operator 在 `config.toml [files] allowed_roots` 額外宣告的目錄之一。`..` 或逃出圍欄的 symlink 在 canonicalize 之前就先被拒絕,錯誤訊息才能點到真正的問題,而不是含糊的「不在允許範圍內」。這道圍欄上面沒有額外的 per-agent capability 關卡(跟 `db_sources` 不同),因為圍欄本身已經回答了「這是誰的資料」,所以三個工具一律列在 `tools/list` 裡,只受 `files:read` scope(`Scope::FilesRead`,第 24 個 MCP scope)把關。

`csv_read` 用 workspace 既有的 `csv` crate 讀取,沒有表頭時退回 `c1..cN` 欄位名。`xlsx_read` 一律透過隔離的解析程序讀取 xlsx／xlsm／xls／ods，先檢查壓縮檔限制，再用 `calamine` 解析；解析程序無法使用時會拒絕讀取，不會退回主程序解析。cell 依序映射成 JSON 數字、布林、null(空值)、ISO-8601 字串(日期時間)、字串。兩個工具的稽核紀錄都不帶 cell 內容,只留 `path`／`table`／`row_count`,是「讀了什麼形狀」的紀錄,跟 `mcp_db.rs` 對 filter 值的規矩一樣。

### 內建的 `duduclaw_files` 來源

登錄表內建一個已經綁好兩個結構化讀取工具的來源:`table` 讀自工具的**回傳結果**,不是引數(`table_result = "/table"`),記錄位置在 `$.rows[*]`,`free_form_names = true`,檔案的表名與欄位名不必是識別字。就是這個旗標讓下面這種規則合法:

```toml
[redaction.rules.customer_files]
type = "db_field"
source = "duduclaw_files"
fields = ["customers.csv.name", "客戶清單.xlsx.地址"]
category = "DB_FIELD"
```

每一條都以**最後一個點**切開,`customers.csv.name` 是資料表 `customers.csv` 的 `name` 欄。因為資料表就是檔名本身,裡面沒有工作表資訊,`客戶清單.xlsx.地址` 這條規則不管 `xlsx_read` 當次打開的是哪張工作表都會生效,沒有工作表層級可比對,等於涵蓋整份活頁簿的所有工作表。中文欄位名底層會編譯成引號路徑形式(`$.rows[*]['地址']`),JsonPath 語法新增的 `['key']` 段落接受除了引號與換行以外的任何 Unicode 字元,就是為這個情境加的;純 `.key` 寫法仍然只接受 ASCII。`file_read` 沒有綁定任何規則,它回傳的是未結構化文字,只有樣態比對 pass 對它讀到的內容生效,不會有欄位規則。

### 資料檔守門

`[redaction] data_file_guard = "on" | "read_only" | "off"`,預設 `on`,只在發起呼叫的那個 agent 去識別化真的生效時才作用。它是一個 PreToolUse hook(`duduclaw hook data-file-guard`,隨既有安全 hook 一起註冊),讀 `DUDUCLAW_DATA_FILE_GUARD` 這個環境變數,由 gateway 在 spawn 時設定,不是 agent 自己讀得到或改得了的設定值。`on` 擋內建 `Read` 讀 `.csv/.tsv/.xlsx/.xlsm/.xls/.ods` 路徑,也擋指令文字裡含這些副檔名檔名的 `Bash`;`read_only` 只擋 `Read`;`off` 什麼都不擋。擋下時回傳的拒絕訊息是「此檔案受去識別化保護,請改用 csv_read／xlsx_read／file_read」。

一個限制老實講清楚,不含糊帶過:`Bash` 那道檢查是檔名啟發式判斷,一條動態組出路徑的指令(`python -c "open(chr(99)+...)"`)直接繞過去。這不是待修 bug,而是 PreToolUse hook 這種機制本來就只能做到這樣:降低模型不小心走上未遮蔽路徑的機率。

另一個限制已經補掉了。這個 hook 原本是一支 shell script,在沒有 `bash` 在 `PATH` 上的 Windows 主機,hook 指令本身會執行失敗,Claude Code 把非 2 的結束碼當放行——守門就在最沒人會發現的地方消失。2026-09 功能盤點把它改寫成 Rust 子指令(跟姊妹 `agent-file-guard` 一樣),binary 跑得到的平台它就跑得到。改版前安裝的 agent 不受影響:下次 spawn 時 installer 會換掉 hook 設定,並把殘留的 `.claude/hooks/data-file-guard.sh` 刪掉。真正的保護面是 MCP 工具本身,一條綁定 `duduclaw_files` 的規則只有在值進了 `$.rows[*]` 以後才看得到,守門上游有沒有擋下什麼都不影響這一點。

### 附件提示

`format_attachment_ref`,也就是 gateway 附加在通道附件參照後面那行文字,現在對 csv/tsv/xlsx/xls/ods/txt/md/json 多加了一句提示:「請用 csv_read／xlsx_read／file_read 讀取」。其他所有副檔名(圖片、音訊、影片)維持跟以前一模一樣。這只是個提醒,不是強制層,真正擋下錯誤工具的是上面那道守門。

### 為什麼 `file_read` 拒讀試算表

`file_read` 回傳的是一整塊文字;而綁定 `duduclaw_files` 的 `db_field` 規則,對應的是**結構化**回傳裡的 `$.rows[*].<column>`。要是讓試算表的原始位元組走 `file_read`,`客戶清單.xlsx.地址` 這種欄位規則根本找不到 `.rows[*]` 可以比對,會原樣過關,只剩樣態規則在保護。所以 `file_read` 一開始就先檢查副檔名,csv/tsv/xlsx/xlsm/xls/ods 一律直接拒絕,把呼叫端導去用 `csv_read`／`xlsx_read`,而不是悄悄回傳一份沒有保護的內容。

---

## 自訂規則:你自己的識別碼,不必寫正規表示式

資料來源告訴去識別化一個欄位*在哪裡*,自訂規則告訴它一個值*長什麼樣子*:公司內部才有、任何內建規則集都不可能知道的識別碼,像是員工編號、內部專案代號、客戶代碼、合約字首。

2026-09 之前,五個內建規則集(`general`／`taiwan_strict`／`taiwan_minimal`／`financial`／`developer`)是一份固定清單,只能勾選,不能擴充。自訂規則集檔案技術上在開機時就會被解析,但產品裡沒有任何介面能建立一份——你只能手寫 TOML,不然就是沒有自訂規則。

### 一條規則 = 一個資料類型名稱 + 一種辨識方式

每條規則帶一個你自己輸入的**資料類型名稱**(`員工編號`、`Employee ID`,最長 32 個字元)和恰好一種比對方式:

- **關鍵字清單**:零語法路線。一行貼一個詞,每個至少兩個字元。ASCII 詞邊界做整詞比對,CJK 做子字串比對,一律不分大小寫(跟 `keyword` 規則種類一直以來的語意相同)。
- **樣式**:正規表示式,認樣態而不是認清單。

每條規則還有一個**啟用**開關,規則可以先擱著不刪。`enabled` 是規則規格新增的欄位,對*每一種*規則種類都生效——`regex`、`keyword`、`identity`、`json_path` 或 `db_field` 規則只要 `enabled = false`,就在引擎編譯階段被跳過,不是在比對階段才過濾掉。沒填就是 `true`,所以你現有的規則不會有任何變化。

### 正規表示式的原值範圍與驗證

TOML 正規表示式規則可用 `(?P<v>...)` 指定要替換、存入保管庫的原值。沒有 `v` 時沿用整段比對，包含樣式吃進的邊界字元；未命名群組不改變舊行為。有 `v` 但該次未擷取到值或值為空時，略過該筆比對。

`boundary` 接受 `"none"`（預設）、`"digit"`、`"alnum"`，檢查原值前後緊鄰的字元。`digit` 遇到 ASCII 數字就排除，`alnum` 遇到 ASCII 英文字母或數字就排除；中文字與標點不會擋住比對。`checksum` 接受 `"none"`（預設）或 `"luhn"`，後者忽略空白與連字號後驗證原值的 Luhn 檢查碼。未知選項值會使設定載入失敗。這些選項適用於正規表示式規則；未設定時維持舊行為。

可匹配空字串的正規表示式會在載入時拒絕。掃描只向前進，僅對短候選允許有限的重疊重試；同一份內容共用工作量與匹配數預算，耗盡時整份扣留。

```toml
[rules.business_id]
type = "regex"
category = "TW_BIZ_ID"
pattern = '統編(?P<v>[0-9]{8})'
boundary = "digit"
checksum = "none"
```

此例只替換「統編12345678。」中的 `12345678`，保留「統編」與句號。

內建 `taiwan_strict` 規則集（1.1.0）涵蓋 `0`、`886` 或 `+886` 開頭的台灣手機，可含空白或連字號；國內與國碼格式的市話，包含 `(02)2345-6789` 與 `（02）2345-6789`；身分證字號；八位數統編；十二位數健保卡號；通過 Luhn 檢查的十六位數信用卡號；以及含子網域的 ASCII 電子郵件地址。號碼、身分證與電子郵件緊接中文字時也能偵測，並保留標籤與標點。手機規則優先於重疊的健保卡號，因此 `+886912345678` 會完整歸為 `TW_MOBILE`。

`taiwan_minimal`（1.1.0）同步使用相同的身分證與信用卡規則。兩者都拒絕緊鄰 ASCII 英數字的身分證，數字規則也不會擷取較長 ASCII 數字串中的片段。這些規則依樣式判斷：統編與健保卡號沒有檢查碼驗證，一般數字若剛好符合相同樣式，仍可能被遮蔽。

### 常見欄位名稱與結構化結果

`field_names_tw`（常見欄位名稱）依 JSON 欄位名稱遮蔽欄位值，數字型別也涵蓋。此規則集預設不啟用，可加入使用中的清單，例如 `profiles = ["taiwan_strict", "field_names_tw"]`。

| 類別 | 完全比對的欄位名稱 |
|---|---|
| `TW_MOBILE` | `phone`、`mobile`、`cell`、`tel`、`telephone`、`手機`、`電話`、`行動電話` |
| `EMAIL` | `email`、`e_mail`、`mail`、`信箱`、`電子郵件` |
| `TW_ID` | `id_number`、`national_id`、`身分證`、`身分證字號` |

鍵名只做 ASCII 大小寫正規化，再完整比對：`Mobile` 會命中 `mobile`，`mobile_number` 不會；空白與標點仍須一致。命中的純量值會換成代碼；陣列與物件保留結構，逐一遮蔽其中非空的純量值。`null` 與空字串維持原樣。自訂規則使用 `type = "field_name"`、`names = ["customer_phone"]` 與 `category`；每條規則接受 1～64 個非空白名稱，每個最多 512 位元組。

涵蓋原生 JSON、文字內嵌 JSON 與 MCP `structuredContent`。`structuredContent` 也會另外作為 `db_field`、`json_path` 的記錄根處理，讓文字與結構化輸出中的同一筆資料都受到保護，並保留外層 MCP 信封。既有來源與類別篩選仍然適用。代碼沿用文字規則的類別正規化與一致性設定，跨對話一致仍須另外啟用。

結構化輸入的鍵名、字串與節點額外用量合計上限為 4 MiB，巢狀深度須小於 64 層；內嵌 JSON 也受相同限制，最多連續解碼 64 層。超限時遮蔽失敗並扣留結果，不會把未處理欄位送出。

### 放在哪裡

自訂規則是一份**規則集檔案**,不是內嵌的 `[redaction.rules.*]` 項目——操作者的心智模型是「再多一套規則集」,規則集檔案本來就會出現在你勾選的規則集清單裡:

```toml
# ~/.duduclaw/redaction/profiles/custom.toml
[meta]
name = "我的規則"
description = "在儀表板建立的自訂規則"
version = "1"

[meta.labels]                        # category id → what a human sees
CUSTOM_EMPLOYEE_ID = "員工編號"
CUSTOM_01 = "內部專案代號"

[rules.employee_id]
type = "regex"
pattern = 'EMP-\d{4}-\d{4}'
category = "CUSTOM_EMPLOYEE_ID"
priority = 60
enabled = true
```

有兩件事值得講清楚。

**`[meta.labels]` 是新的。** 一個 token 類別依構造本來就長得像機器碼(`[A-Z0-9_]{1,32}`),所以一份自創類別的規則集需要一個地方寫清楚這些類別代表什麼。全 ASCII 的資料類型名稱會變成 `CUSTOM_<SLUG>`;沒有任何 ASCII 字母的名稱,像「內部專案代號」,會拿下一個沒用過的兩位數編號變成 `CUSTOM_NN`,可讀的名稱就記在這裡。`redaction.get` 會把目前所有已列出規則集的對照表合併成 `category_labels` 回傳;dashboard 解析一個類別時,先查這份對照表,查不到再查自己內建的翻譯,最後才退回原始 id。

**優先順序 60** 把自訂規則排在預設區間(50)之上——你自己的員工編號規則會贏過通用的連續數字規則——也排在精確的內建規則(100)之下,所以身分證字號這類樣態遇到重疊時還是內建規則贏。

寫入會經過 advisory 檔案鎖與「暫存檔 + 原子 rename」,規則集名稱如果還沒列在 `config.toml [redaction] profiles` 裡就會自動補上,而且立即重建現行管線——跟 `redaction.update` 用的是同一套熱重載,不用重啟 gateway。

### 用範例產生樣式

不會寫正規表示式的話,貼 2 到 5 個真實值(`EMP-2024-0133`、`EMP-2025-0007`),外加最多 3 個反例——長得像但*不該*被遮的東西——`redaction.suggest_pattern` 會幫你把樣式寫出來。

系統依序嘗試三種引擎,回應會告訴你是哪一種答的:

1. **本機推論**,如果本機後端真的連得上。
2. **雲端輔助模型**,走帳號輪替器。
3. **啟發式**,完全不用模型:把每個範例拆成數字/大寫字母/小寫字母的連續片段與字面分隔符,要求所有範例共用同一種形狀,產出 `\d{4}`、`[A-Z]{2,4}`、跳脫過的分隔符。嚴格比對對不齊範例的話,會再放寬一輪,把每段英數字元連續片段一律當成 `[A-Za-z0-9]` 重試。

不管是哪個引擎產生的,樣式**在回傳前都必須通過驗證**:每個範例都要能完整命中(錨定比對),沒有一個反例可以在任何位置命中。反例檢查刻意不做錨定——因為實際引擎是用搜尋而不是錨定比對,所以一個只在反例*內部*觸發的樣式一樣會把它遮起來。模型第一次答案沒通過驗證,會拿到剛好一次重試機會,並把沒過的檢查項當回饋帶進去;再失敗就換下一個引擎。要是沒有一個引擎能產出通過驗證的樣式,回應就是 `pattern: null`、`all_ok: false`——誠實回報查無,絕不亂編一個。

你貼進去的範例值只會進到 prompt 裡,不會去別的地方:絕不寫進 log 或稽核紀錄。在 prompt 內部,這些值會用 XML 分隔符包起來,並明確標示成資料而不是指令。這支 RPC 每位操作者每分鐘限 10 次呼叫。

### 匯入規則包

`redaction.profiles.import` 接收一份 TOML 規則包(貼上或上傳),落地成第二份自訂規則集,存在 `~/.duduclaw/redaction/profiles/<slug>.toml`——這是給要把同一套規則佈署給很多個客戶的整合商用的路徑。

磁碟上的 slug 是 `[a-z0-9_-]{1,40}`,依三個步驟決定:明確指定的 `name` 參數;沒有指定就用 `[meta] name` 轉出的 ASCII slug(前提是這個 slug 還沒被用掉);兩者都不行,就用 `pack_<正規化後的 [meta] name 做 SHA-256、取前 8 碼十六進位>`。台灣的規則包通常會走到最後一步——像「製造業客戶包」完全沒有 ASCII 字元可以轉 slug——而且這個結果是決定性的,所以重新匯入同一份規則包會覆蓋上次建立的規則集,而不是疊出第二份。這整套推導完全不影響人類看得懂的 `[meta] name`:它照樣是 dashboard 各處顯示的規則集標籤,只有檔名被改造成機器可讀的形式。**明確指定**的 `name` 如果不合法或跟內建規則集撞名,算錯誤(是你自己打的,你可以改);自動推導出來的 slug 則絕不會卡死,因為匯入對話框根本沒有名稱欄位可以拒絕。

規則逐條驗證,壞掉的規則會**連同原因與它的 `[rules.<id>]` 表頭所在行號一起被跳過**,不會讓整份匯入失敗:樣式編譯不過、關鍵字不到兩個字元、不合法的規則 id、不合法的類別,都算。卡片自己不擁有的規則種類(`json_path`、`db_field`、`identity`)會實際拿現行引擎選項去編譯它們來驗證,所以一條會毒化下一次重載的規則在這裡就會被攔下來,不會先落到磁碟上。一份**零條**可用規則的規則包算錯誤,不是空規則集——在 dashboard 列出一套什麼都不遮的規則集,會比直接拒絕更糟。

帶 `dry_run: true` 可以拿到完整報告——名稱、匯入筆數、逐條規則的跳過原因、涵蓋的類別——什麼都不會寫入。

`redaction.profiles.remove` 會刪除一份自訂規則集檔案,把它從 `[redaction] profiles` 移除並重載。內建規則集一律拒絕:它們是編譯進 binary 裡的,沒有檔案可刪,悄悄把它從清單拿掉,看起來會像刪除成功了,但其實不是。

### Fail-closed 讀取

如果 `custom.toml` 存在但讀不出來或解析不了,`redaction.custom_rules.list` 會回傳**錯誤**,絕不會退化成一份空清單。操作者看到「你沒有任何規則」,會以為自己的規則被刪了,但事實上規則還好好在磁碟上,是整條管線被同一個解析失敗給毒化了。

### 存檔前先試跑規則

精靈的最後一步,會拿你剛建好的規則跑一次樣本——**在**任何東西被寫入之前。`redaction.dry_run` 為此多了兩個選填參數:

- **`sample_text`**:用一段白話文字取代 `sample_json`。它在內部會包成一個 JSON 字串值(就是 `JSON.stringify(text)`),所以樣本走的還是跟真實工具結果一樣的管線路徑。兩者都給的話,`sample_json` 優先。
- **`draft_rules`**:一組 `{ id, label?, category, kind, keywords?, pattern? }` 陣列,驗證邏輯跟儲存(upsert)用的是同一套程式碼(所以預覽絕不可能放行一個存檔會拒絕的東西)。它們會被編譯成一份候選規則集,**只為這一次呼叫**存在,疊在現行設定的內嵌規則之上——草稿如果跟既有規則共用同一個 id,就會蓋過它,這正是「預覽一次編輯」的意思。什麼都不會寫進任何地方:候選管線在這次呼叫回傳後就丟棄,已儲存的規則集不受影響。

草稿產生的命中,`rule_id` 會帶草稿自己的 `id`,方便 UI 統計「這條規則 · N 處」。其他一切——內建規則集、欄位規則——回報方式跟以前完全一樣。一份無效的草稿會讓整次呼叫報錯,絕不會只跑一部分:一次預覽如果悄悄丟掉一條規則,回報的涵蓋範圍就會跟存檔後的規則集實際能做到的不一樣。

### 跨對話一致代碼

內建個資類別預設仍是每段對話各自一組代碼。管理員可以透過 `redaction.consistency.set` 逐類別開啟跨對話一致，預設範圍為 `employee`，不同 AI 員工仍使用不同代碼。既有規則的 `cross_session_stable = true` 保持原有行為；有效條件是規則已開啟，或類別列在 `consistency.categories` 中。

`redaction.consistency.get` 回傳 `consistency`、`effective_scope`、目前設定的 `hash` 與 `risk_notice`。設定操作以 `{ expected_hash, step_up_csrf, scope: "employee" | "organization", categories: [...], acknowledge_risk?: string }` 取代整份一致性設定。類別代號須符合 `[A-Z0-9_]{1,32}`，最多 32 項。每次儲存全公司範圍，`acknowledge_risk` 都須完整符合 get 回傳的 `risk_notice` 文字；布林值或一般確認字句會被拒絕。伺服器會把已驗證的管理員 ID 與 RFC3339 時間寫入 `organization_ack`，不接受呼叫端自行提供紀錄。原始編輯器、`system.update_config`、`redaction.update` 與一般設定寫入器均拒絕變更此區塊。設定畫面使用這個專用操作。專用寫入器在設定鎖內比對原始雜湊並重查管理員身分。`log_action` 在發布前記錄 `consistency_changed` 的 `by`、`before`、`after`；稽核失敗就不寫入。這筆紀錄代表授權，安全稽核中的 `redaction_consistency_changed` 才代表發布成功。

全公司範圍讓不同員工能辨識同一筆資料，也能在既有還原權限允許時還原共用代碼。代碼金鑰位於 `<home>/redaction/org/token.key`（Unix 權限 0600），與各員工的加密金鑰分開。執行期讀不到金鑰或金鑰無效時會失敗關閉。確認紀錄缺漏或格式錯誤時，範圍退回員工，並在每個行程記一次 `consistency_scope_unacknowledged`。設定影響新產生的代碼；既有保管庫紀錄保留原範圍直到到期。 從全公司範圍切回逐員工範圍，不會回溯解除既有全公司範圍紀錄的關聯，也不會撤銷這些紀錄原有的跨員工辨識與還原能力；既有紀錄仍保留原範圍，直到 TTL 到期。

文字規則與欄位規則須同時啟用跨對話一致，且類別與正規化後的值相同，才會產生同一代碼。Email 只將網域轉成小寫，保留 `@` 前帳號的大小寫，因此 `Admin@corp.example` 與 `admin@corp.example` 會產生不同代碼。保管庫保留第一筆原文；若還原範圍內的同一代碼對應到不同原文（包含格式差異），會標記為歧義，並以 `[ambiguous redaction token: restore refused]` 拒絕還原。再次寫入或輪替金鑰都不會清除歧義標記。

每次變更一致代碼設定，都必須和金鑰輪替一樣，提供綁定目前登入工作階段的密碼與雙因素驗證證明 `step_up_csrf`。設定畫面會在儲存前要求驗證；伺服器取得設定鎖後，以及正式寫入前，都會重新讀取並驗證證明。證明過期、撤銷、不符或缺漏時，這次設定不會生效。

保管庫與員工金鑰只在首次使用時初始化。系統會保存首次使用標記，並檢查資料庫中的金鑰世代紀錄與保留的歷史金鑰，避免把檔案遺失當成新安裝。使用過的金鑰或保管庫遺失、無法讀取時，去識別化會停止；請管理員從備份還原保管庫及對應金鑰，並確認檔案權限，不要刪除使用標記來略過復原。Schema v4 保留沒有 AAD 的舊紀錄（`aead_version = 0`）；新紀錄會驗證代碼、員工、對話、類別、規則、還原範圍、跨對話旗標、金鑰世代、代碼範圍與歧義標記。輪替員工金鑰時，該員工的紀錄會在同一交易內升級為 AAD 第 1 版。

### 對話紀錄中的原值

在儀表板重新打開自己的對話時，訊息裡的去識別化代碼會還原成原值。系統依對話儲存的使用者 ID 判定本人，不以 AI 員工的存取權限判定。已驗證綁定的通訊軟體私訊，只還原綁定可讀期間內的訊息。其他有權查看的人，包括查看別人對話的管理員，都看到 `〔已遮蔽·類別〕`。

還原前會確認目前身分與對話歸屬、去識別化狀態、金鑰與保管庫，並要求成功寫入稽核。無法取得、已過期、有歧義或超出範圍的對照維持遮蔽；員工與全公司代碼範圍仍照原規則判定。每次還原記錄 `RestoreOk`，`target = "history"`，不記原值。這只影響儀表板的訊息顯示；工作過程、匯出、API 金鑰讀取與模型前情不會因此取得還原值，儲存的歷史內容也不會改寫。

### 使用者提供的查詢值

`restore_args = "user_supplied"` 讓唯讀查詢使用使用者在本對話中輸入的值，模型仍只看得到代碼。預設關閉，管理員可在「去識別化」的資料庫或 Odoo 設定中開啟「查詢時可使用使用者提供的值」。請使用僅限管理員的 `redaction.update` RPC 設定：

```json
{"tool_egress":{"db_select":{"restore_args":"user_supplied","restore_form":"original","audit_reveal":false}}}
```

RPC 只接受固定允許清單中的工具；`restore_form` 預設為 `original`，也可設為 `normalized`。未知模式、格式、欄位與錯誤型別一律拒絕。原始編輯器只能原樣保留這些設定，不能啟用、修改或刪除；請改用 `redaction.update`。

含有代碼的呼叫必須通過以下六項檢查；任一項失敗，就拒絕整個呼叫：

1. 原生工具名稱必須精確符合 `db_select`、`db_query`、`odoo_search`、`odoo_partner_search`、`odoo_crm_leads`、`odoo_sale_orders` 或 `odoo_invoice_list`，且呼叫效果分類為 `Read`。此模式不接受別名、萬用字元設定或 `<server>.<tool>` 等第三方工具名稱。
2. 原生派送端必須有真實對話 ID。缺漏、空白或退回值 `mcp-session` 都拒絕。MCP 代理與 openai-compat 攔截器一律不啟用此模式。
3. 每個代碼都必須有未過期的保管庫對照，且 `user_supplied` 表中有相同員工、對話世代與原始提供者的有效來源紀錄。提供者由主機驗證：網頁聊天使用已登入的 Dashboard 使用者；通訊平台使用已驗證的發話者身分（已綁定的使用者 ID，或限於該平台的加密摘要）。缺少身分或世代綁定的舊紀錄不可還原。只有使用者通道輸入被遮蔽時才寫入；資料庫回傳或直接貼上代碼不會產生這份紀錄。跨對話一致代碼不會放寬對話或員工限制。
4. 即使還原範圍是 `Owner`，也必須符合上述提供者與對話世代綁定；其他範圍仍須符合既有 `AnyScope`／`AllScopes` 要求。
5. `restore_form` 決定使用保管庫原文格式（預設），或依類別正規化後的值。未知格式在解析設定時拒絕。
6. 每個還原代碼都記入 `user_supplied_restore`，包含員工、對話、工具、類別、代碼與格式，不記原值。即使 `audit_reveal = false` 也必須記錄；稽核無法使用或寫入失敗就拒絕呼叫。

閘門使用代碼化參數判定。這些查詢工具的人工核准只保存不含值的參數結構，以及綁定完整代碼化參數的摘要指紋；任何參數改變都必須重新核准。核准畫面對所有檢視者（包含管理員）遮罩保管庫代碼。若持久化執行綁定的 payload 會因遮罩而改變，系統會拒絕保存，避免改寫已綁定的動作。通過最後檢查後，派送器重新確認活躍對話、設定與加密對照憑據，才建立含原值的獨立執行副本。查詢稽核只保存結構與計數。

Dashboard／RPC 的記憶、wiki（含共用 wiki）與跨來源搜尋，會先排除完整保管庫代碼區段，再比對、排名與限制結果數。記憶搜尋依可見文字詞彙比對，並以新近程度與重要性排名，不使用原始 FTS 或圖譜排名。記憶搜尋使用只以遮罩、小寫文字建立的 trigram 索引；一、兩字的詞直接比對儲存的遮罩文字。候選資料沒有數量上限，每筆會重新比對後再排名；只在代碼內命中的資料不會擠掉可見結果，也不影響回傳筆數。既有記憶在開啟資料庫時分批建立索引；索引未完成或失敗時回報錯誤，不回傳不完整的結果。wiki 搜尋維持遮罩後掃描。對話模式的 MCP 記憶搜尋也採用相同規則，因為明確儲存或匯入的記憶可能來自其他人；員工自己的非對話搜尋維持原行為。Finetune 的 SFT 與偏好 JSONL 在最終序列化前，會先遞迴遮罩所有字串欄位的保管庫代碼（包含系統指示），再遮罩憑證。

格式錯誤的外層文字若包住有效保管庫代碼，內層代碼仍會遮罩，其類別與雜湊不會進入搜尋投影；升級時會重新投影既有遮罩索引。

保管庫結構 v5 保留原有對照與來源紀錄，新增提供者及對話世代綁定。來源紀錄與保管庫對照會在同一筆交易寫入，使用相同到期時間。只有資料庫來源的代碼會收到「查詢只能使用使用者在這段對話中提供的值」，不會留下字面代碼繼續查詢。資料庫回傳的值，只有在使用者也於本對話提供過相同值時才符合條件。不合法的工具設定會使設定驗證失敗。既有 `restore_args = true` 維持原本的範圍檢查，不會取得這項例外。

### RPC

| 方法 | 參數 | 回傳 |
|---|---|---|
| `redaction.custom_rules.list` | — | `{ rules: [{ id, category, label, kind, keywords, pattern, example, enabled }] }` |
| `redaction.custom_rules.upsert` | `{ id?, label, category?, kind, keywords?, pattern?, enabled? }` | 儲存後的那一列,加上熱重載回傳的 `applied`／`warning` |
| `redaction.custom_rules.remove` | `{ id }` | `{ ok, removed, applied, warning }` |
| `redaction.custom_rules.set_enabled` | `{ id, enabled }` | 更新後的那一列 |
| `redaction.suggest_pattern` | `{ examples: [2..5], counter_examples?: [0..3] }` | `{ pattern, engine, checks: [{ value, kind, matched, ok }], all_ok }` |
| `redaction.profiles.import` | `{ toml, name?, dry_run? }` | `{ name, imported, skipped: [{ rule_id, line?, reason }], categories, dry_run }` |
| `redaction.profiles.remove` | `{ name }` | `{ ok, removed, applied, warning }` |
| `redaction.dry_run`(擴充)| `{ sample_json? \| sample_text?, tool?, args?, draft_rules? }` | `{ hits: [{ pointer, rule_id, category, token }], token_count, restored_ok }` |

這七個 RPC 全都跟 `redaction.*` 其他 RPC 一樣,擋在同一道 admin 權限門後:每一個都在改動決定「什麼東西會離開這套部署」的規則集。

清單裡每一列的 **example** 欄位值得說明一下。關鍵字規則,它就是第一個關鍵字——一個你自己輸入、看了就認得的真實值。樣式規則,它是**從樣式合成出來的**,不是從表單記下來的:`EMP-\d{4}-\d{4}` 會呈現成 `EMP-0000-0000`(字面文字原樣保留,字元類別取一個代表字元,重複次數取最小值、沒有上限就取 4,交替分支取第一個分支,錨點不呈現任何東西)。你貼進精靈裡的值刻意不存在任何地方,所以能顯示的只有重建出來的結果。合成失敗的情況——樣式展開會超過 128 個字元,或者根本解析不了——這一列就直接顯示樣式本身,誠實勝過假裝正確。

---

## AI 智慧偵測(OpenAI Privacy Filter)

上面每一種規則認的都是「樣態」:身分證字號、信用卡卡號、API 金鑰、你指名的欄位。姓名、地址、生日、帳號這些東西沒有樣態可言。在這之前,唯一抓得到它們的方法,就是知道它們躺在哪個資料庫欄位裡——這招在你自己的 ERP 上有效,碰到貼上來的信件串、多出一個意外欄位的試算表、或是一則聊天訊息,就完全沒轍。

`ai_pii` 規則集(「AI 智慧偵測」)補上這一塊。它跑的是 [OpenAI 的 Privacy Filter](https://huggingface.co/openai/privacy-filter)——一個 1.5B 參數(50M 啟用)的雙向 token 分類器,Apache-2.0 授權——**在本機**跑,透過 ONNX Runtime。什麼都不會送出去:沒有 API、沒有遙測、推論當下完全沒有網路連線。

### 偵測什麼

八個標籤,對應到去識別化的類別,所以模型命中跟同種類的正規表示式命中會 token 化成一模一樣的東西(模型找到的 `EMAIL` 跟 `general` 規則集正規表示式找到的 `EMAIL` 是同一個類別,所以一條指名 `EMAIL` 的來源篩選規則,兩邊都涵蓋):

| 模型標籤 | 類別 | |
|---|---|---|
| `private_person` | `PERSON` | 姓名 |
| `private_address` | `ADDRESS` | 街道地址 |
| `private_email` | `EMAIL` | |
| `private_phone` | `PHONE` | |
| `private_url` | `URL` | |
| `private_date` | `DATE` | 生日與其他個人日期 |
| `account_number` | `ACCOUNT_NUMBER` | 銀行/客戶帳號 |
| `secret` | `SECRET` | 密碼、金鑰、token |

### 它不是什麼

**它不是去識別化保證,一定會漏掉東西。** model card 自己都說這是資料最小化的元件,不是合規控管,我們自己實測的結果也一樣。在我們 25 句 zh-TW 句子、119 個 span 的測試裡:

| | 召回率 |
|---|---|
| 整體 | **79.8%**(不要求標籤正確的話是 89.1%) |
| 電話、email | 100% |
| 地址 | 88% |
| URL | 83% |
| **人名** | **72%**(不看標籤是否正確則 76%) |
| 日期 | 58% |
| 帳號 | 60%(不看標籤是否正確則 100%——台灣的銀行帳號常被標成 `private_phone`,但兩種標籤都會被遮,資料還是遮住了) |
| 長篇多語言文件(3K 字) | 88.0% / 95.1%,零誤判 |

誤判率是 5.5%(110 個裡 6 個),全部都是 span 往回多吃了一個中文欄位標籤,像是「出生日期」——是多遮了,不是漏了。另外還有兩個我們測試中觀察到的已知行為:一個人名緊接著一個日期,有時會合併成一個 span(日期還是有被涵蓋,只是標籤變成 `private_person`);email 的 span 有時會把前面那個空白也吃進去。

其他人在更難的語料(網路爬蟲、病歷、法律文件)上做的獨立基準測試,召回率落在 10% 到 38% 之間。**差距幾乎全部出在召回率上**,這正是這個規則集優先順序訂在 30——排在所有樣式規則之下——的原因,也是為什麼你應該讓 `general`／`taiwan_strict` 跟它一起開著。它是第二層防護,不是取代品。

### 安裝模型

release 版的執行檔本身既沒帶模型,也沒帶 ONNX Runtime。第一次勾選「AI 智慧偵測」時,卡片會跳出下載模型的提示:

| 檔案 | 大小 | 來源 |
|---|---|---|
| 模型(6 個檔案) | 約 945 MB,主要是 `onnx/model_q4.onnx_data` | Hugging Face `openai/privacy-filter`,釘死在一個 commit |
| ONNX Runtime | 依平台 7–75 MB(改走 NuGet 時約 125 MB) | Microsoft 官方 GitHub release,固定版本 1.24.2;GitHub 下載失敗時改用官方 NuGet 套件 `Microsoft.ML.OnnxRuntime` 1.24.2(所有平台共用一個檔案)。兩種來源都比對固定的大小與 SHA-256 |

每個檔案的 URL、位元組長度、SHA-256 都寫死在執行檔裡。下載會先串流進 `<name>.part`,支援用 HTTP `Range` 標頭續傳,雜湊驗證過了才會 rename 到正式路徑——所以只要檔案出現在最終路徑上,它就一定是驗證過的檔案。雜湊對不上就刪掉下載到一半的檔案,整個安裝算失敗,不存在「裝了大半個模型」這種狀態。`installed.json` 這個標記檔最後才寫,裡面記著版本;所以裝到一半算**未安裝**,不是「壞掉的安裝」。

```
~/.duduclaw/models/privacy-filter/     config.json, tokenizer.json, tokenizer_config.json,
                                       viterbi_calibration.json, onnx/model_q4.onnx(+_data),
                                       installed.json
~/.duduclaw/lib/onnxruntime/1.24.2/    libonnxruntime.dylib | libonnxruntime.so | onnxruntime.dll
```

**平台支援。** macOS(Apple Silicon)、Linux(x86-64 與 arm64)、Windows(x64 與 arm64)。**Intel 版 macOS 不支援**:Microsoft 在 ONNX Runtime 1.24 沒有發布 `osx-x86_64` 版本,沒有東西可以老實裝上去。卡片會如實說明,規則會 fail closed,不會裝樣子。

### 效能與記憶體

在一台 10 核心 Apple Silicon 機器上實測,ONNX Runtime CPU、4 條 intra-op 執行緒、`q4` 圖:

- 一般 zh-TW 句子 **63–161 毫秒**;長文件約每 1,000 字 214 毫秒。
- 載入期間常駐記憶體約 **1.1–1.7 GB**。`idle_unload_minutes`(預設 10 分鐘)沒有推論就會把 session 卸載,下次用到再重新載入,閒置時的部署可以把記憶體要回來。
- 如果機器記憶體不夠,權重被換出到硬碟,單一句子可能要花**幾秒**而不是幾毫秒。要嘛給它足夠的記憶體空間,要嘛就把這個規則集關掉。

結果依文字內容快取(256 筆,LRU),這件事比聽起來重要:一條 `ner` 規則會編譯成**每個標籤各一條**規則,八條共用同一份快取,所以一輪對話只花一次推論,不是八次。

### 設定

在「偵測規則集」裡勾選「AI 智慧偵測」,或者自己手動加規則集:

```toml
[redaction]
profiles = ["taiwan_strict", "ai_pii"]     # keep the pattern rules on

[redaction.ner]                            # every key optional
threads = 4                 # ONNX Runtime intra-op threads
idle_unload_minutes = 10    # 0 disables unloading
min_chars = 24              # shorter text never reaches the model
max_chars = 32000           # longer text is chunked on paragraph boundaries
cache_entries = 256
# model_dir = "/some/other/place"          # default: <home>/models/privacy-filter
```

你也可以自己寫一條規則,把要偵測的標籤縮小範圍:

```toml
[redaction.rules.names_only]
type = "ner"
category = "PII"            # unused: each match is categorised by its label
labels = ["private_person", "private_address"]
priority = 30
```

`min_chars` 和 `max_chars` 都可以逐條規則覆寫。標籤打錯是載入錯誤,不是規則被跳過。

### Fail-closed 行為

跟整條管線的其他部分一致:**跑不動的規則,絕不能看起來像跑得動。**

- 勾了規則集但沒裝模型,`ner` 規則就會編譯失敗,連帶整個 `RedactionManager` 都建不起來——gateway 進入[毒化狀態](#儀表板),`duduclaw mcp-server` 會拒絕啟動,不會在規則集根本沒在跑的情況下,還把工具結果送出去。存檔前卡片會先警告你。
- 在不支援的平台上,或是編譯時沒開 `ner` 這個 feature 的版本上,結果一樣。規則種類本身在任何地方都還是能被*解析*的,所以一份規則集在不同版本之間仍然是可攜的;它只是在跑不動的地方拒絕編譯。
- 移除模型(`redaction.model.remove`)會立刻重建管線,所以狀態是馬上可見的,不會潛伏到下次重啟才發作。

### 稽核模型命中

`AuditEvent::Redact` 現在會記錄是哪個引擎找到每一個 span:

```json
{"ts":"2026-09-24T…","event":"redact","rule_id":"ai_pii","category":"PERSON",
 "token":"<REDACT:PERSON:…>","engine":"ner",
 "model_revision":"7ffa9a043d54d1be65afb281eddf0ffbe629385b"}
```

`engine` 對每一種決定性比對器都是 `"rule"`,模型命中則是 `"ner"`;`model_revision` 只有模型命中才會出現。這次發布之前寫下的稽核紀錄沒有 `engine` 欄位,讀回來一律當作 `"rule"`。

### RPC

| 方法 | 參數 | 回傳 |
|---|---|---|
| `redaction.model.status` | — | `{ installed, model_revision, ort_version, size_bytes, state, progress, error, avg_latency_ms, p50_latency_ms, calls, last_used_at, platform_supported, reason }` |
| `redaction.model.install` | — | `{ started, installed }`——冪等;下載中再呼叫一次會回傳 `started: false` |
| `redaction.model.cancel` | — | `{ cancelled }`——下載到一半的檔案會保留,下次安裝從中斷處續傳 |
| `redaction.model.remove` | — | `{ removed }`——刪掉模型,保留 ONNX Runtime 函式庫 |

`state` 是 `absent`／`downloading`／`ready`／`loaded`／`error` 其中之一。`avg_latency_ms` 和 `p50_latency_ms` 來自最近 100 次真實推論的滾動視窗,第一次推論之前是 `null`——絕不是用估算值充數。`redaction.get` 的 `available_profiles[]` 裡,任何帶 `ner` 規則的規則集都會標 `requires_model: true`,所以匯入規則包裡如果用到 `ner`,一樣會跳出跟 `ai_pii` 一樣的下載提示。

以上四個 RPC 全都跟 `redaction.*` 其他 RPC 一樣,擋在同一道 admin 權限門後。

---

## 儀表板

**設定 → 去識別化**,原本分開的「外部系統」與「資料來源」兩張卡已合併成一張「外部系統與資料來源」:

- **資料表欄位規則卡**:每條規則一張卡(id、類別、kind 標籤、一行涵蓋摘要)。*新增*在兩種模式之間切換:**資料表欄位(簡易)**,一個 `source` 下拉、多值欄位清單(支援 `*`,並提示會保留 `id`)、類別、誰能還原;以及**JSON 路徑(進階)**,`match_tool`、`match_args`、`paths`、`exclude_keys`,涵蓋簡易表單表達不了的情境。下拉一律只顯示顯示名稱(Odoo ERP、地端檔案,以及你自己定義的每個系統名稱),三個內建登錄 id(`odoo`／`duduclaw_db`／`duduclaw_files`)永遠不會以原始值出現;有真實資料庫連線的來源仍會把資料表欄位變成由 `db_sources.tables` 撐起的資料表/欄位選擇器。每次儲存都會先對整份解析後的規則集試編一次,路徑寫錯或來源未知會就地顯示,什麼都不會寫入。**試跑**按鈕貼一段 JSON 樣本(加上模擬的工具名稱與引數)跑過真實管線,顯示一張命中表:位置、規則 id、類別、token,**絕不顯示原值**。
- **外部系統與資料來源卡**:取代原本分開的「外部系統」與「資料來源」兩張卡,鼎新／Salesforce／HubSpot 這幾個固定樣板已移除,改由通用的「自訂 MCP 工具」類型涵蓋同樣情境。卡片依序列出:**Odoo ERP**(依 `odoo.status` 顯示已連線／未連線,未連線時只有一個跳轉到整合頁的連結,連線本身仍在那裡設定)、每個 `db_sources` 連線各一列、每個自訂 `data_sources` 登錄項各一列,最後固定一列「地端檔案(CSV／Excel)」免設定。三個內建登錄名 `odoo`／`duduclaw_db`／`duduclaw_files` 不會各自成一列,它們是上面四類列背後的底層對照,操作者看不到。每一列固定兩欄:**讀進來**(人話摘要,例如 Odoo 的固定資料表清單,或資料庫連線的允許資料表清單)與**寫回去**(還原政策三值下拉加稽核勾選;資料庫連線與地端檔案是唯讀,顯示「不適用」);每列還有一個可點的「N 條欄位規則」徽章,點下去跳到「資料表欄位規則」卡並套用篩選。資料庫連線那一列另外多一個「N 位 AI 員工可用」徽章(零位時顯示提醒色的「尚未授權任何 AI 員工」),點下去彈出一個小對話框,用跟精靈第 4 步一樣的勾選清單決定誰能用。如果有 AI 員工還在引用一個已經被刪除的資料來源,卡片上會列出一段簡短提示,寫明是哪一位、引用了哪些 id,修正要到那位 AI 員工自己的設定頁進行。

  寫回政策存進 `tool_egress` 的 key 由系統自動推導,操作者看不到 key 本身:Odoo 固定用 `odoo_*`;自訂工具來源看它的 `tools` 有沒有共同前綴(經 `duduclaw mcp-proxy` 命名的 `<server>.<tool>` 形狀就有),有就收成一個 `<server>.*`,沒有就每個工具各自用精確 key,但存檔時全部套同一條規則。歸不進上述任一列的舊 `tool_egress` key,收進卡片底部一個可折疊的「其他寫回規則(進階)」。

  **新增資料來源精靈,固定四步**:1. **類型**,資料庫／Odoo／自訂 MCP 工具三選一(Odoo 只顯示說明並連去整合頁;地端檔案只顯示說明,不可選,它是免設定的固定列)。2. **連線／工具**,依類型只問必要欄位(資料庫問顯示名稱、驅動、連線字串、允許的資料表;自訂工具問顯示名稱、工具清單、資料表怎麼認),`record_paths`／`table_result`／欄位別名／逾時收進「進階設定」折疊。3. **測試**,資料庫類型真的連線並列出資料表逐一勾選,自訂工具類型貼樣本 JSON 試跑;**這一步在自訂工具類型可以跳過**(按鈕文字變成「跳過」),因為新來源通常還沒有規則引用它。4. **寫回**,資料庫連線的第 4 步已經不是「不適用」單一畫面:改成問「哪些 AI 員工可以使用這個資料庫」的勾選清單,編輯既有來源時會照目前的授權預先勾好,已封存的 AI 員工排在清單最後並淡化顯示,旁邊註記資料庫連線本身唯讀、AI 無法寫回;自訂工具的第 4 步不變,問的還是還原政策與稽核勾選。同一份勾選清單也出現在 AI 員工設定頁的「工具與權限」分頁,兩邊擇一操作都會即時生效;清單裡如果有已勾選、但設定裡已經不存在的來源 id,會標「已不存在」,提醒操作者自己取消勾選,不會被悄悄拿掉。**編輯既有來源一律從第 2 步開始**,類型只在新增時能選。系統識別碼由顯示名稱自動產生(純中文名稱會得到 `source_xxxxxx`／`db_xxxxxx` 這類代號),只在「進階設定」唯讀顯示,介面上一律用顯示名稱。

  **已知限制**:自訂資料來源沒有持久化的「已驗證」狀態,精靈第 3 步的測試結果只存在對話框開著的當下;自訂工具來源在第 3 步試跑,沒有規則引用時一律顯示 0 命中(規則庫還沒有規則可套用,連線本身正常);所有資料庫連線一律對應同一個內建通用來源 `duduclaw_db`,「資料表欄位規則」表單裡的「選擇連線」子選單只用來決定資料表建議來自哪一條連線,規則本身不記錄對應哪條連線。
- **毒化橫幅**:當 gateway 的去識別化 manager 從一份「解析得出來但壞掉」的 `[redaction]` 設定建不起來(或者整個設定檔根本解析不了),卡片最上方會出現一則危險色調的橫幅:標題「去識別化保護未能啟動」,底下原文顯示錯誤原因(不翻譯,錯誤訊息本來是什麼語言就顯示什麼語言),最後一行「\<時間\> 起‧稽核與活動紀錄已留痕」。gateway 照常服務聊天流量(不經工具、沒有外洩面),但所有 MCP 工具在設定修好並存檔之前都不可用;存檔並熱重載成功會清掉這則橫幅,不需要重啟。

---

## 走一遍:從零開始遮 PostgreSQL 的 `customers.name`

1. **登錄連線。**可以在儀表板「外部系統與資料來源 → 新增資料來源 → 類型:資料庫」填(精靈第 3 步會先測試連線),也可以直接寫進 `config.toml`:

   ```toml
   [db_sources.crm_pg]
   label = "客戶 CRM 資料庫"
   driver = "postgres"
   url = "secret://env/CRM_PG_DSN"
   allowed_tables = ["customers", "orders"]
   max_rows = 200
   timeout_ms = 10000
   ```

   在 gateway 行程自己的環境變數裡設 `CRM_PG_DSN`,值是真正的 `postgres://user:pass@host/db` 連線字串,這樣它就永遠不會以明文形式出現在 `config.toml` 裡。

2. **授權 agent。**可以在「外部系統與資料來源 → 新增資料來源」精靈第 4 步的勾選清單裡完成(編輯既有來源會照目前授權預先勾好),也可以直接跟 agent 說「把這個資料庫開給你」;兩者最後都等同於把 id 寫進該 agent 的 `agent.toml`:

   ```toml
   [capabilities]
   db_sources = ["crm_pg"]
   ```

3. **寫欄位規則**,重用內建的 `duduclaw_db` 登錄來源(一般情況不需要另外登錄):

   ```toml
   [redaction.rules.crm_customer_names]
   type = "db_field"
   source = "duduclaw_db"
   fields = ["customers.name"]
   category = "DB_FIELD"
   restore_scope = { kind = "owner" }
   ```

   這在載入時會展開成一條綁定 `db_select` 的 `json_path` 規則,以 `args.table == "customers"` 為條件,遮蔽 `$.rows[*].name`。

4. **證明它生效。**可以在儀表板的試跑按鈕貼樣本(工具填 `db_select`,引數填 `{"table": "customers"}`),也可以從終端機:

   ```bash
   duduclaw redaction verify --file sample.json --tool db_select --arg table=customers
   ```

   加上 `--as-deployed`，會依部署中的 `config.toml [redaction]` 來源設定檢查：已關閉的來源與總開關維持關閉，也不會補上預設規則集。未加旗標時維持原行為，強制開啟 `user_input`、`tool_results`，未設定規則集時使用 `general`。`--profile` 仍可明確指定要使用的規則集。文字／CSV 樣本走 `user_input`，JSON 樣本走 `tool_results`。

   報告會顯示有效的代碼範圍：`employee`（每位 AI 員工）或 `organization`（全公司，須有有效確認）。此範圍適用於已設定跨對話一致的代碼，其他代碼仍限同一段對話。JSON 樣本可以是含 `content` 與／或 `structuredContent` 的完整 MCP 回傳；驗證會保留外層封裝，對結構化記錄套用欄位規則。單純 JSON 記錄則維持原本封裝為文字內容的處理方式。

   報告會列出每個命中的 JSON pointer、規則 id、遮罩後仍看得出型態的原值(如「王**」)、token、類別,以及一次來回的還原驗證,跟去識別化管線其他地方用的證據格式一致。

5. **問 agent 一個會碰到 `customers` 的問題。**`name` 這個欄位現在送到模型手上時已經是 token;通道回覆給擁有者時,一樣會在受信的外送邊界把它還原成真值,跟其他被遮蔽的欄位沒有兩樣。

### 附件 CSV 三步驟

通道附件不需要 `db_sources` 授權,也不需要連線字串,檔案本來就已經在磁碟上,一開始就落在圍欄裡。

1. **寫規則**,重用內建的 `duduclaw_files` 來源,不用另外登錄:

   ```toml
   [redaction.rules.attachment_customers]
   type = "db_field"
   source = "duduclaw_files"
   fields = ["customers.csv.name", "customers.csv.email"]
   category = "DB_FIELD"
   ```

2. **送出檔案。**使用者在通道裡附上 `customers.csv`,agent 看到的附件那行文字帶著「請用 csv_read／xlsx_read／file_read 讀取」的提示,守門若是 `on`,對那個路徑的 `Read` 直接被拒絕。
3. **agent 呼叫 `csv_read`。**`name` 與 `email` 兩欄送到模型手上時已經是 token;通道回覆給檔案擁有者時,一樣在同一個受信的外送邊界還原成真值,跟其他被遮蔽的欄位沒有兩樣。

---

## 通知寫入對話前重新遮蔽

| 來源設定 | 預設值 | 保護範圍 |
|---|---|---|
| `[redaction.sources] outbound_notice` | `"on"` | 設定已送出的通知寫進對話紀錄前，是否依指定模式去識別化。 |

這項設定說明通知寫入對話紀錄時應如何處理。送到通訊軟體的內容可能已為使用者還原成原文；套用重新遮蔽時，會使用落點對話擁有者的規則，並將對照資料存於該擁有者與該段對話下。去識別化稽核來源為送出通知的 AI 員工。

`on` 模式下，預期的失敗處理是只保存 `[通知內容未載入：去識別化處理失敗，原文已依安全設定擋下]`，不以原文作為備援。未啟用去識別化時，和一般通道回覆一樣保留原文。`off`、`inherit`、`selective` 都讓通知原文通過（`selective` 只對系統提示生效）；不認得的模式會依既有設定解析規則拒絕。類別篩選沿用來源設定的格式。

這個來源只在原始設定編輯器修改。`[channels] record_outbound_notices = false` 可停止新增通知紀錄，既有紀錄與引用對照不會刪除。詳見[儀表板設定](../../guides/zh-TW/dashboard-settings.md#通知紀錄設定)。

## 邊界

- **還有三個缺口,誠實列出。**HTTP/SSE 型 MCP server(沒有子行程可包,留警告日誌)。codex 這幾個 runtime,自己的 MCP 註冊完全沒接上 proxy。以及本機推論的工具迴圈(`local_llm.rs`),本機模型的工具呼叫,proxy 與 `ToolInterceptor` 都碰不到。通道回覆(一般 spawn 與 one-shot PTY)與派工／cron／心跳／goal-loop 輪次都已涵蓋;以上三項還沒有。(第四個缺口 PTY session pool 隨著該連線池於 2026-09 移除而消失。)
- **登錄表描述的是形狀,不是語意。**`record_paths` 或 `table_arg` 打錯字不會讓某個欄位悄悄少一層保護,寫錯的項目要嘛直接載入失敗(fail-closed),要嘛什麼都命不中,而後者「試跑」會如實顯示零命中。
- **`db_query` 只在 operator 明確寫下 `allowed_tables = ["*"]` 的來源上才存在。**沒有針對自由 SQL 的半調子或盡力而為的白名單檢查,設計上是整支工具直接拒用,不會假裝有在過濾。
- **連線池是每次呼叫現開,不快取。**對一個 agent 一輪只會呼叫幾次的工具來說,這是對的取捨,而且代表憑證輪替或改設定會立刻生效,不用重啟 gateway。
- **AI 偵測會漏,這是量出來的,不是修辭。**zh-TW 整體召回率約 80%、人名約 72%,換到長得跟我們完全不像的語料上只會更差。樣式規則集請一直開著,把 `ai_pii` 當成疊在它們之上的第二層,絕不要當成「開了就合規」的那個東西。它載入時還要吃掉約 1.1–1.7 GB 記憶體、每句 60–160 毫秒,而且在 Intel 版 macOS 上根本不存在。
- **資料檔守門是提醒,不是沙箱。**`Bash` 那道檢查是檔名啟發式判斷,一條動態組出路徑的指令(`python -c "open(chr(99)+...)"`)直接繞過去。這個限制不是後來才發現的,守門自己的原始碼裡寫得清清楚楚。(旁邊那個 Windows 漏洞——shell script 在沒有 `bash` 時靜默失效——已在 2026-09 盤點改寫成 Rust 子指令補掉。)真正讓地端檔案的欄位值留在去識別化範圍內的,是 MCP 工具本身(`file_read`／`csv_read`／`xlsx_read`),不是前面那道守門。
- **db_sources 授權立即生效。**MCP 派發節流點每次呼叫都重讀 `agent.toml`,一輪新對話馬上看得到工具,因為每一輪都是全新 spawn 的 CLI 行程。(唯一的例外原本是 pooled REPL——要等 session 回收才刷新工具清單;該連線池已於 2026-09 移除。)
- **`db_sources_remove` 刻意不對照設定檔驗證。**`db_sources`／`db_sources_add` 都要求 id 在 `config.toml [db_sources.<id>]` 裡存在,`db_sources_remove` 不用,這樣即使來源已經被刪掉,agent 手上那份過時的授權還是撤得掉。

---

## 一句話總結

`db_field` 以前的意思是「只認 Odoo」。現在的意思是「這個 agent 被允許透過任何工具看到的任何一張表」,不論是客戶自己的 MCP server(隔著 proxy 遮),還是 DuDuClaw 自己接進去的資料庫(從源頭就遮)。兩條路徑最後都落在同一份登錄表、同一張儀表板卡片、規則裡同一個 `source =` 欄位上,operator 只要寫一次遮蔽政策,不需要知道也不需要在乎資料實際上是走哪條路過來的。

## 結構化結果限制

啟用工具結果去識別化時，每份結果及解析出的內嵌 JSON 都受 4 MiB 檢查預算限制：計入字串與鍵名的 UTF-8 位元組數，以及每個 JSON 節點 16 位元組。深度必須小於 `MAX_PATH_DEPTH = 64`，根節點為 0，允許 0～63。超過任一限制就拒絕放行：MCP proxy 與直接 API 攔截器會把整份結果換成 `[redaction failed — value withheld]`，不回傳原文或部分遮罩的內容。試跑與驗證會回報錯誤，逐字稿儲存則拒絕寫入。請縮小查詢結果或減少巢狀層數後重試。

## 送出檢查

啟用去識別化後，gateway 會在遮蔽完成後檢查使用者訊息、系統提示、排程脈絡，以及直接 API 與本機模型的工具結果。來源遮蔽開關關閉時仍會檢查。殘留個資預設只記錄；金絲雀命中預設扣留整份工具結果。使用者輸入、系統提示、排程脈絡、子代理回覆與對外通知命中時，只以固定佔位文字局部扣留並記錄摘要稽核，不建立全域事件或警示。金絲雀設定讀不到、偵測失敗或檢查稽核寫入失敗時，也會擋下內容。

管理員可用 `redaction.canaries.list {}` 與 `redaction.canaries.set { values: [...] }` 管理自己編的假資料：最多 50 筆，每筆 4～128 個 Unicode 字元，建議使用不存在的號碼或 `mail.invalid` 信箱。設定明文存於 `<home>/redaction/canaries.toml`，下次檢查即生效。值只能寫入，無法讀回；限管理員讀取的清單只回傳 `{ count, ids }`，識別碼為完整 SHA-256 摘要，不含原值或前綴。修改時透過 `set` 替換整份清單，空清單代表全部清除；稽核只記筆數與操作人，不記值或訊息內容。

`redaction.model_checks.summary {}` 回傳 `last_24_hours`、`last_7_days`、最近 50 筆事件 `recent` 與警示 `banner`。各時段統計檢查筆數、含殘留的內容筆數、含金絲雀的內容筆數與未遮蔽工具結果筆數，涵蓋目前保留的稽核檔與前一份輪替檔（`coverage = "retained_audit_files"`）；已被清除的舊事件無法補算。金絲雀警示另外保存，不會因稽核輪替消失。管理員使用目前 `banner.incident_id` 呼叫 `redaction.canaries.acknowledge { incident_id }` 表示「已處理」，操作會記入稽核；若期間發生新事件，舊代碼無法清除新警示。這些 RPC 都要求目前有效的管理員身分，可在「去識別化 → 送出檢查」查看摘要與處理警示。

`[redaction] residual_action = "audit"`、`canary_action = "withhold"` 為預設值，兩者僅接受 `audit` 與 `withhold`。管理員明確將金絲雀改成 `audit` 時，工具結果會允許送出，仍記稽核與顯示警示；非工具來源仍只局部扣留。只有工具結果命中會建立全域警示。第三方 MCP 的 JSON-RPC 錯誤會檢查完整物件；命中金絲雀或檢查失敗時，整份錯誤改為固定代碼與通用訊息。檢查涵蓋不到 Claude CLI 內建 Read、Bash、WebFetch 的輸出；摘要沒有命中，只能證明 gateway 檢查過的內容，無法證明外部 CLI 的全部請求。要驗證實際送出的請求，請搭配部署環境的洩漏測試。

### 驗證實際模型請求

以 Admin 登入，開啟「設定 → 進階 → 去識別化 → 執行洩漏測試」（`/app/system/settings/advanced#redaction`）。填入員工 ID、唯讀工具（`db_select`、`db_query`、`csv_read` 或 `xlsx_read`）、每行一組 `KEY=VALUE` 參數，以及選填的使用者文字。例如選擇 `db_select`，分別輸入 `source=crm`、`table=candidates`、`limit=2`。值會先嘗試解析為 JSON，否則視為字串；重複的鍵會被拒絕。確認畫面上的輸入後，以密碼與驗證器代碼確認身分。

Dashboard 呼叫 `redaction.leak_test.run`，參數為 `{ agent, tool, args: string[], user_text?: string, keep: boolean, step_up_csrf: number[32] }`。必須具備已驗證的 Dashboard 工作階段、目前有效的 Admin 身分，以及五分鐘內、綁定該工作階段與憑證版本的密碼＋TOTP 驗證。gateway 在排程後、開始執行前再次檢查授權。會員金鑰、員工 token、舊式 Admin token 與未登入呼叫者均無法執行；擴充套件也無法接管這組 RPC。先前規劃的 `duduclaw redaction leak-test` 子命令與終端機核准路徑已移除，測試由 Admin 從儀表板觸發並在 gateway 內執行。

接受請求、排程後、每次讀取來源前、讀取後，以及回傳或保存結果前，gateway 都會重新讀取目前的 Admin 與 Personal 歸屬證據。只允許共用員工或呼叫者自己的 Personal 員工；屬於他人、歸屬無法讀取或執行途中歸屬變更時均拒絕。本診斷不提供 break-glass 例外。

gateway 在程序內執行 harness，不啟動 CLI。它將部署中的規則、誘餌值、資料庫／檔案設定與所選員工的授權讀入記憶體，不建立暫存 home。原文對照、暫用金鑰與擷取的模型請求只存在記憶體，使用記憶體 SQLite 保管庫，SQLite 暫存資料也不落盤。本機、僅綁定 loopback 的假 OpenAI 相容模型會呼叫一次所選工具，再回傳其 token。測試沿用正式的模型請求序列化、工具迴圈、來源遮蔽、工具攔截與回覆還原，以及 gateway 自有的唯讀資料庫與有上限的檔案讀取 adapter，不註冊 CLI callback；範圍是這個隔離工具迴圈，不涵蓋完整 WebChat 路由／傳輸或外部頻道。模型連線不讀取 proxy 環境設定，也不接受重新導向。假模型每次使用僅存於記憶體的隨機憑證，其他 loopback 請求會在擷取前被拒絕。不使用真實模型、供應商憑證、部署保管庫或原本的 SOUL。

本機來源只開啟一次，以已開啟 handle 的身分與實際路徑驗證，再從同一 handle 讀取。檔案允許根目錄若涵蓋部署 home，或位於 home 內，即使執行資料庫測試也會拒絕。目前支援 Linux／macOS 的 handle 路徑驗證，其他平台直接拒絕。SQLite 診斷從已驗證 handle 讀取最多 64 MiB 的快照，交給唯讀記憶體連線，保留資料表授權、查詢限制、筆數與時間上限。請使用沒有並行寫入、採 rollback journal 模式的 SQLite；WAL 模式標頭或任何 `-wal`、`-shm`、`-journal` 側錄檔都會被拒絕。

使用者文字會附加測試用電話與 Email；關閉輸入保護或缺少對應規則時，檢查會失敗。請自行準備合適的測試資料。全域或員工保護停用、`secret://`、加密 DSN、缺少規則資源，以及指向部署 home 內的檔案／SQLite 來源都會被拒絕；Unix 也會拒絕具有硬連結的本機來源。本機路徑必須為絕對路徑，SQLite 不接受 URI 選項。檔案測試使用有資源與時間上限的隔離解析服務；服務不可用就失敗。若員工設有 scoped／需核准／不可逆工具政策，測試會保守拒絕，不額外授權，也不沿用環境變數中的還原權限。

同時只允許一項測試。harness 的期限為 120 秒，RPC 最多等待 125 秒；若檔案系統工作仍卡住，會持續佔用單次執行名額，直到工作實際離開。稽核記錄操作人、時間、是否完成與固定格式摘要，不記錄請求本文、查詢值或使用者文字。

結果包含 `schema_version`、`passed`、`requests`、`mappings`，以及四個布林檢查：`canaries_absent`、`originals_absent`、`residuals_absent`、`reply_restored`。它檢查擷取的實際請求中是否出現誘餌值、記憶體保管庫原值、植入測試值、token 以外的殘留命中，並驗證回覆能精確還原。沒有請求或工具 token 也算失敗。設定、傳輸或清理失敗只回傳固定錯誤，不顯示敏感診斷內容。

勾選「在 gateway 保留摘要」時，會在最後一次授權檢查後，保存已完成的檢查（包含檢查未通過的結果）；設定失敗或授權遭撤銷不保存。只會寫入由 gateway 命名的 `<home>/redaction-leak-summaries/<uuid>.summary.json`；呼叫者不能指定輸出路徑。該檔案與 Dashboard 結果只含數量與布林值，不含請求本文、參數、使用者文字或 token。Unix 保存的摘要權限為 0600。harness 不建立含有原文、對照、金鑰或請求的暫存檔，執行結束後釋放記憶體；這不涵蓋作業系統 swap、core dump 或可直接讀取 gateway 程序記憶體的攻擊者。

`verify`、Dashboard 試跑與 `verify --as-deployed` 仍用於樣本遮蔽驗證。洩漏測試只提供所選員工與工具這一輪的證據，不代表所有未來資料、CLI 內建工具或外部頻道顯示都受保護。
