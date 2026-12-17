# RM-245 Odoo 18 與 19 唯讀驗收

## 已有證據

協調者在隔離網路，以 Docker Official Images 的 Odoo 18.0-20261203、19.0-20261203 和 PostgreSQL 16.16 驗證舊 RPC 登入。Odoo 19 的原生 `account.move/search_count` 以未驗證、一般內部員工和開票角色分別得到 401、403、200。開票角色讀到空帳套筆數 0。這組回執涵蓋 Odoo 服務本身，候選版的 Gateway 與 MCP 入口需另跑下列矩陣。

本段的公司與個人連線只在明確設定 `protocol = "json2"` 時使用 JSON-2。個人憑證以通訊協定、URL、DB、UID、登入名稱、憑證修訂和 DuDuClaw 成員身分核對。公司連線使用既有授權名單及 Engine 或唯讀限制，成員使用既有 Follow、Engine 或唯讀限制。兩種帳號都由 Odoo 裁定 ACL、record rules 與欄位權限。JSON-2 沿用既有公司範圍設定和 Odoo 預設公司。

## 候選版測試

重型 Rust 驗收資源釋出後執行。

```sh
cargo test --locked -p duduclaw-odoo --lib rpc::json2::tests
cargo test --locked -p duduclaw-cli --lib odoo_json2_invoice_tools_keep_legacy_and_enforce_credential_and_acl
cargo test --locked -p duduclaw-gateway --lib odoo_member_
cargo test --locked -p duduclaw-gateway --lib odoo_json2_test_config_requires_api_key_mode_and_pinned_destination
npm --prefix web test -- src/pages/OdooPage.test.tsx src/components/connections/OdooConnectionCard.test.tsx
```

Gateway 測試使用瀏覽器成員 RPC handler、臨時資料庫與本機 HTTP 測試伺服器。CLI 測試以同一既有發票工具測舊 RPC、JSON-2 與個人 MCP 工具分派，會計模型的回覆來自測試伺服器。

## 合成帳套的正常入口

1. 在專用隔離環境重建上述映像，記下各映像 digest、模組版本和測試帳套。每個版本各裝 `account`，建立一般內部使用者與開票使用者（`account.group_account_invoice`），兩者均無系統設定管理權。由 fixture 預建一張有固定辨識字的草稿發票、一張帳單與一筆付款狀態已知的測試發票，記下合成 ID。API key 只經 Odoo 管理介面發給各帳號，並經 DuDuClaw 表單輸入或既有加密儲存。停用外送郵件、金流與 webhook。
2. 分別用 `scripts/live-test/make-home.sh "$RM245_HOME" --port "$RM245_PORT"` 建三個乾淨 DuDuClaw home，依腳本輸出啟動候選 binary。使用 Odoo 18 JSON-RPC、Odoo 19 JSON-RPC 與 Odoo 19 JSON-2。從「管理 → 公司工具 → Odoo」測試、儲存，重讀通訊協定及連線狀態，將 `prod-shaped` 加入公司帳號授權名單。開啟會計功能並明列該員工的 `account.move` 和查詢許可。個人入口另從「我的連線」以瀏覽器登入、輸入自己的 key，再測一次連線。驗證關閉公司允許名單後，同一個人 MCP key 仍只使用持有人之前已驗證的 Odoo 身分。
3. 以候選 binary 走 `.mcp.json` 簽發的員工入口。三組皆用相同工具與參數，並比對合成發票的名稱、ID、狀態和總額。測試腳本列出成功或拒絕。要核對成功的會計欄位時，在測試 MCP 用戶端重讀 `tools/call` result。

   ```sh
   DUDUCLAW_BIN="$RM245_BIN" scripts/live-test/mcp-probe.sh "$RM245_HOME" prod-shaped \
     'odoo_invoice_list={"status":"draft","limit":3}' \
     "odoo_payment_status={\"invoice_id\":$RM245_INVOICE_ID}" \
     'odoo_search={"model":"ir.config_parameter"}'
   ```

   預期第三項由 DuDuClaw 拒絕且無該模型的 Odoo 請求。個人通道以合成會員 key 的 `odoo:read` scope，透過 MCP HTTP `tools/call` 對 `odoo_invoice_list` 和 `odoo_payment_status` 送同一份參數。拒絕案例使用獨立測次，核對 Gateway 或 MCP 的錯誤，並比對 Odoo 只看到預期的模型、資料庫和合成 UID。
4. JSON-2 依序測無可用本機憑證、已撤銷 key（Odoo 回 401）、未具會計權限的有效 key（Odoo 回 403）、禁止模型、會計模組開關關閉、登入名稱與 key 主體不符、帳套名稱不存在或被 dbfilter 排除，以及個人 key 切換協定後需重新輸入。三組身份權限分別走公司 Engine、個人 Follow 和個人唯讀。核對 HTTP 請求沒有 `/jsonrpc` 備援、其他資料庫或其他帳號，禁止模型與寫入沒有送到 Odoo。回讀審計，只記錄合成身份、判定與狀態，並檢查日誌沒有 key、Authorization 值或 Odoo traceback。
5. 再用空帳套確認發票清單回空陣列。以有日期、金額與 partner 的 fixture 確認資料形狀可映射。如果 Odoo 回 404、422 或不符合預期 JSON 型別，Gateway 或 MCP 應回明確錯誤。完成後清理此次建立的 home、容器、資料卷與網路，保留去識別的回執。

## 後續財會與模組範圍

- 在兩個合成公司建立不同發票、帳單與同名科目，使用單公司和跨公司角色驗 Odoo 記錄隔離、已設定公司範圍、欄位 ACL 與撤權。另驗會計模組關閉、員工唯讀、一直拒絕清單與個人 Follow 的交集。
- 財會寫入驗收待產品權限核准。合成測資包含草稿、附件、折讓、部分付款、匯差、手續費、部分對帳與取消、沖銷、鎖帳期、稅及分析帳。報表需核對總帳、試算表、資產負債表與損益表和底層分錄。採購、銷售、HR 與管理各建一組模型 ACL 允許／拒絕樣本，核對實例 `/doc` 所列安裝模組和簽名。
- 待決事項包括客戶版別和外部 API 方案、已安裝的企業會計模組、跨公司 record rules、真人授權與核准角色、既有 CRUD 的遷移與支援期、是否使用單一 Odoo 交易方法或安裝專用模組，以及「登記付款」是否包含啟動真正匯款。各高影響動作在合成帳套驗核准後撤權、參數變更、未知結果、重送和重啟，分別回讀意圖、Odoo 交易及唯一結果。每個 JSON-2 請求有獨立交易。 [Odoo 19 官方參考](https://www.odoo.com/documentation/19.0/developer/reference/external_api.html)

## Daybreak 第一輪增量

- `OdooConfig::transport()` 透過 `Protocol::from_str` 接受 `jsonrpc` 與 `json2` 的 ASCII 大小寫變體，拒絕其他值。缺少設定的預設是 `jsonrpc`。同一管理表單由 `connection_input` 解析協定、URL、DB、登入及所選憑證。測試和儲存共用 `credential_admission`。只要已有公司憑證，變更協定、端點、資料庫、登入、驗證方式或內網設定就須重填選中的憑證。無公司憑證的個人配置仍可儲存，測試公司連線時會提示缺少憑證。 [協定解析](../../crates/duduclaw-odoo/src/rpc.rs#L29-L49) · [共同表單與憑證範圍](../../crates/duduclaw-gateway/src/handlers/odoo_config.rs#L7-L67)
- 簽名的員工身分請求先驗簽名、nonce 與會話。MCP 個人 key 以認證結果的 `ctx.user_id` 取憑證，送出結果前再核對即時 scope。個人憑證仍只屬於經驗證的持有人。Gateway 回傳選中的通訊協定。自有帳號的 Agent 固定 legacy，嚴格解析拒絕明示 JSON-2 的員工設定。第一輪在尚未解出身分時使用共同唯讀範圍。第二輪新增對已設定、符合自身權限的 legacy Agent 候選進行預檢。啟動與執行使用該次身分決策或已選定的 bound connector，並保留 Engine、Follow 與 ReadOnly。 [員工簽名與成員 scope](../../crates/duduclaw-gateway/src/odoo_identity/route.rs#L113-L200) · [身分選擇](../../crates/duduclaw-gateway/src/odoo_identity/resolve.rs#L122-L179) · [Agent 解析與覆寫](../../crates/duduclaw-odoo/src/agent_config.rs#L193-L243) · [MCP admission](../../crates/duduclaw-cli/src/mcp/odoo_access.rs#L324-L515) · [實際公司協定核對](../../crates/duduclaw-cli/src/odoo_pool.rs#L313-L343)
- JSON-2 的兩段確認以同一個敏感 Bearer 標頭和 `X-Odoo-Database` 完成。先用固定 `res.users/context_get` 取正整數 UID，再 `read` 此 UID，核對唯一一筆回覆的 ID 與完整登入名稱。核對前後重查授權。個人連線在同一目的地重新驗證時再比對原 UID。401、403、404、422 結束該次嘗試，5xx／408 沿同一傳輸驗證最多嘗試三次，回傳固定安全訊息。業務讀取仍是單次呼叫。 [JSON-2 HTTP 與 principal 驗證](../../crates/duduclaw-odoo/src/rpc/json2.rs#L150-L261) · [有界驗證重試](../../crates/duduclaw-odoo/src/rpc.rs#L51-L72) · [個人重驗](../../crates/duduclaw-gateway/src/handlers/odoo_member_rpc.rs#L281-L359)
- 舊指紋仍為 `SHA256("{url}|{db}")`。JSON-2 使用 `json2-` 標記與不同雜湊輸入，CLI 會依已簽發的 URL、DB、協定重算。這組指紋是 DuDuClaw 儲存的目的地與協定綁定。TLS 沿用 HTTP client 的伺服器驗證，連線位址依既有 DNS 防護計畫固定，這段未加入 TLS 憑證或 SPKI pin。密文 AAD 綁定成員 ID。資料庫以 live 成員、epoch、狀態、目的地指紋與 CAS revision 閘住取用和重驗；本段未改密文格式。 [指紋與對照值](../../crates/duduclaw-odoo/src/rpc/json2.rs#L15-L27) · [CLI 指紋重算](../../crates/duduclaw-cli/src/mcp/odoo_identity_client.rs#L45-L65) · [DNS 防護](../../crates/duduclaw-odoo/src/url_guard.rs#L198-L237) · [既有儲存及取用](../../crates/duduclaw-auth/src/odoo_credentials.rs#L73-L189)
- `odoo.configure` 與 `odoo.test` 都有管理員閘門。公司 JSON-2 使用 `api_key_enc`。legacy 公司連線依驗證方式選 `api_key_enc` 或 `password_enc`。員工測試自有 legacy 憑證時，解密失敗直接拒絕，避免把公司 JSON-2 key 帶到 legacy。 [WebSocket 授權](../../crates/duduclaw-gateway/src/handlers/dispatch_system.rs#L728-L735) · [具名憑證選擇](../../crates/duduclaw-odoo/src/config.rs#L110-L125) · [員工測試憑證來源](../../crates/duduclaw-gateway/src/handlers/odoo_agent_rpc.rs#L268-L291)

本輪僅跑原訂三個前端聚焦測試檔、Rust 語法解析與 diff check。新增 Rust 測試涵蓋雙向切換、所選憑證、無公司 key、HTTP 暫時失敗、指紋對照值、Gateway 簽名路由及 MCP admission。Rust 編譯、測試與 Odoo 真實候選驗收留由協調者排程。

## Daybreak 第二輪增量

- `odoo.agent_test` 先合併有效設定，再以 `effective.credential_fields()` 選定一組欄位。只要員工檔案明列該組欄位，來源便固定為員工檔案。舊明文 companion 仍可使用，加密欄解密失敗當次拒絕。沒有員工所選欄位時，`effective.same_credential_scope(&global)` 須同時核對協定、URL、DB、登入、驗證方式與內網設定，才可沿用公司檔案。公司測試、儲存沿用同一比較。Schema 掃描與支援匯出也依有效欄位選來源。 [共用比較器](../../crates/duduclaw-odoo/src/config.rs#L118-L139) · [共用管理與員工來源規則](../../crates/duduclaw-gateway/src/handlers/odoo_config.rs#L49-L92) · [正常員工測試 RPC](../../crates/duduclaw-gateway/src/handlers/odoo_agent_rpc.rs#L215-L283) · [解密閘門](../../crates/duduclaw-gateway/src/handlers/odoo_schema.rs#L430-L470) · [掃描與匯出](../../crates/duduclaw-gateway/src/handlers/odoo_schema.rs#L30-L70) · [匯出選擇欄位](../../crates/duduclaw-gateway/src/decision_odoo_export.rs#L90-L132)
- 普通 MCP 的 legacy Agent 候選須有合法目的地、登入和有效設定所選的自有憑證欄位。公司設為 JSON-2 時，該候選可依自己的 Engine 或唯讀規則列舉及預檢。候選仍須由 Gateway 選定，確認後才會解析憑證。若實際選到 JSON-2，仍拒絕該協定不支援的操作。Company 回應缺協定會在 CLI 解析時拒絕，舊版 Agent 與通過指紋核對的舊版 Personal 保留 legacy 語意。 [候選判斷](../../crates/duduclaw-cli/src/mcp/odoo_access.rs#L95-L101) · [列舉與預檢](../../crates/duduclaw-cli/src/mcp/odoo_access.rs#L319-L379) · [缺協定的判定](../../crates/duduclaw-cli/src/mcp/odoo_identity_client.rs#L116-L155) · [先做 admission，再解析秘密](../../crates/duduclaw-cli/src/mcp/odoo.rs#L905-L944) · [Company 與 Agent 來源](../../crates/duduclaw-cli/src/odoo_pool.rs#L237-L261)
- 受保護的 runtime boot 從產品帳號計畫建立 `OdooConnectorProvider`，由 `CliOdooExecutorFactory` 建立 bound executor。ProductConnectorAccount::Personal 的 Odoo 私有註冊核對 `agent.toml` 的自有 legacy 登入及所選欄位。普通 MCP 員工呼叫經 `OdooActor::Employee` 交 Gateway 決定，可選到 Dashboard 成員的 `IdentityKind::Personal`。成員 API key 在 `dispatch_tool_call` 提前分派至 `person_tools::call`，走 `OdooActor::Person`，依成員身分向 Gateway 取已驗證的個人憑證。這兩種普通入口都用 Gateway 簽發的個人 URL、DB、UID、login 和 key 建 connector。受保護入口繼續使用其已登錄的產品帳號。 [runtime boot](../../crates/duduclaw-gateway/src/isolation_connector_boot.rs#L726-L733) · [CLI factory](../../crates/duduclaw-cli/src/mcp_isolation_connector_factory.rs#L17-L22) · [私有註冊](../../crates/duduclaw-gateway/src/isolation_connector_odoo.rs#L55-L75) · [普通員工派工](../../crates/duduclaw-cli/src/mcp/dispatch.rs#L1144-L1149) · [成員 key 分派](../../crates/duduclaw-cli/src/mcp_dispatch.rs#L705-L724) · [兩種 actor](../../crates/duduclaw-cli/src/mcp/odoo_actor.rs#L47-L70) · [普通個人連線](../../crates/duduclaw-cli/src/odoo_pool.rs#L299-L344)
- `selected_protocol` 仍逐次進入 `selected_config`，首先執行 `selected.verify_call(call)?`。授權記錄、工具、參數、provider、account、binding 及目前授權世代須一致。準備連接器時再次驗證。I/O 前及每次驗證重試保留來源快照與 `selected.recheck()`。一般 connector 和成員驗證的 HTTP client 均有 30 秒請求期限。驗證重試上限為三次，退避 100 ms、500 ms，408 和 5xx 才屬會重試的 HTTP 狀態。 [驗證所選 connector](../../crates/duduclaw-gateway/src/isolation_connector_odoo.rs#L92-L143) · [call 與授權世代核對](../../crates/duduclaw-gateway/src/isolation_connectors.rs#L716-L760) · [connector HTTP 期限及驗證](../../crates/duduclaw-odoo/src/connector.rs#L362-L416) · [成員驗證期限](../../crates/duduclaw-gateway/src/handlers/odoo_member_rpc.rs#L168-L182) · [重試與分類](../../crates/duduclaw-odoo/src/rpc.rs#L51-L72)

待排程的聚焦 Rust 測試包含 `odoo_agent_test_uses_only_selected_credential_and_matching_company_scope`、`credential_reuse_is_bound_to_the_complete_connection_scope`、`ordinary_mcp_admits_legacy_agent_in_json2_home_and_rechecks_selected_identity`、`odoo_json2_invoice_tools_keep_legacy_and_enforce_credential_and_acl` 及 `authentication_retry_does_not_exceed_three_attempts`。普通 MCP 的測試 fixture 涵蓋 Dashboard 成員與成員 key 的 JSON-2 發票讀取，並經同一工具入口比對 legacy Agent 的正例、選到 JSON-2 Company 的拒絕，以及 Company 缺協定的拒絕。後續仍須在候選 binary 搭配兩套合成 Odoo 帳套執行，並重驗 native protected 產品帳號註冊及執行。

## Daybreak 第三輪增量

基準為 `04116b373ddf25b153254188e7a8cddfb7a50792`。原訂三個 Vitest 檔案共 65 案通過，五個變更的 Rust 檔案通過 `rustfmt --edition 2024 --config skip_children=true --emit stdout` 語法解析，`git diff --check` 通過。以下 Rust 案例均待排程。

| 路徑 | 合成案例與預期結果 |
| --- | --- |
| 支援匯出 | 既有支援模型匯出經 `connect_for_agent` 核對宣告的 profile，與員工連線測試共用 effective 設定及來源選擇。合成 loopback server 在相同 scope、另設帳套與登入、公司使用 JSON-2 的情況，分別驗自有 legacy 明文。也驗舊明文殘留時只用所選密文，以及無自有欄位時的同範圍公司密文。空字串、純空白、錯型、密文解密失敗、缺少該 profile、變更 DB 但缺少所選欄位、JSON-2 的不完整覆寫及只有公司明文，皆預期在任何 Odoo 請求前拒絕。 [匯出接線與單欄解析](../../crates/duduclaw-gateway/src/decision_odoo_export.rs#L71-L150) · [共用來源及 profile 檢查](../../crates/duduclaw-gateway/src/handlers/odoo_config.rs#L67-L122) · [合成測試](../../crates/duduclaw-gateway/src/decision_odoo_export.rs#L484) |
| 受保護的共用帳號 | API key 和 password 分別測相同範圍、端點、DB、登入、驗證方式變動。所選加密欄位空字串、純空白和錯型預期在解析秘密前拒絕。缺少所選欄位或僅有另一驗證方式的欄位時，只有範圍完全相同才可沿用公司的所選欄位。明確選中的有效自有欄位可用於其設定範圍。 [受保護的有效欄位](../../crates/duduclaw-gateway/src/isolation_connector_odoo.rs#L38-L75) · [完整範圍比較](../../crates/duduclaw-odoo/src/config.rs#L133-L139) · [合成測試](../../crates/duduclaw-gateway/src/isolation_connector_odoo.rs#L195) |
| 受保護的私有帳號 | 公司設定為 JSON-2 時，選擇仍取自已註冊 Agent 的自有 legacy key 或 password 欄位。僅有明文、沒有自有欄位或所選欄位空白時預期拒絕。 `selected_protocol` 和 `prepare` 皆先進入 `selected_config` 核對 `selected.verify_call(call)`、帳號和快照。解析秘密前後及 Odoo I/O 前保留 live 授權及快照重查。 [選定呼叫與 I/O 閘門](../../crates/duduclaw-gateway/src/isolation_connector_odoo.rs#L131-L160) · [授權核對](../../crates/duduclaw-gateway/src/isolation_connectors.rs#L716-L760) · [合成測試](../../crates/duduclaw-gateway/src/isolation_connector_odoo.rs#L244) |

```sh
cargo test --locked -p duduclaw-gateway --lib approved_export_uses_only_selected_credential_in_its_scope
cargo test --locked -p duduclaw-gateway --lib a_mismatched_profile_is_refused_rather_than_silently_ignored
cargo test --locked -p duduclaw-gateway --lib odoo_agent_test_uses_only_selected_credential_and_matching_company_scope
cargo test --locked -p duduclaw-gateway --lib protected_shared_odoo_requires_actual_selected_reference_and_complete_scope
cargo test --locked -p duduclaw-gateway --lib protected_private_odoo_still_uses_only_own_legacy_reference
cargo test --locked -p duduclaw-cli --lib protected_execute_refuses_local_policy_before_secret_or_connection
```

候選版仍待驗證普通 MCP 的 Dashboard 成員 JSON-2 唯讀與受保護 Agent 自有 legacy 的正常入口。支援匯出保留既有模型和日期範圍，以及既有公司密文要求。 [匯出模型和日期限制](../../crates/duduclaw-gateway/src/decision_odoo_export.rs#L207-L220)
