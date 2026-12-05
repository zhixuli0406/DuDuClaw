# 195-P3：代碼輸入正規化

類型：實作紀錄；機密層級：L2 Internal；日期：2026-12-02。

本包新增 `duduclaw-redaction/src/normalize.rs`，由 `lib.rs` 匯出 `normalize(category, original)`，並在 `pipeline.rs::mint_token` 計算 HMAC 前使用。文字比對與結構化欄位沿用同一個 mint 路徑；沒有新增設定或變更規則偵測範圍。

## 行為契約

- `TW_MOBILE`、`TW_LANDLINE`：全形數字轉 ASCII，移除 Unicode 空白、連字號、ASCII 句點與半形／全形括號。台灣國碼 `+886`、`886` 可帶一個國內前導 `0`，統一為國內格式。手機須為 `09` 加八位 ASCII 數字；市話須為 `0`、區碼首位 `2`～`8`、再六到八位 ASCII 數字。
- `EMAIL`：去頭尾 Unicode 空白、ASCII 小寫化，只接受恰好一個 `@`。這不是完整的信箱有效性檢查。
- `TW_ID`：去 Unicode 空白、ASCII 大寫化，接受一個 `A`～`Z`、一個 `1` 或 `2`、八位 ASCII 數字。這一類不轉全形字母或數字，也不新增檢查碼驗證。
- `CREDIT_CARD`、`TW_NHI`、`TW_BIZ_ID`：只保留 ASCII／全形數字並轉為 ASCII，分別要求 16、12、8 位。此處不負責檢查碼；規則層另行處理。
- 任何不合格的候選值均退回原文只去頭尾 Unicode 空白；其他類別也只去頭尾空白。未新增字串 byte-index slicing。

只以正規化結果計算代碼，保管庫仍加密保存比對到的完整原文。同一代碼與保管庫主鍵再次寫入時，既有 `INSERT OR REPLACE` 會保留最近一次的原文格式，還原也回傳該格式。

HMAC 演算法、輸入標籤與 token 格式不變：對話 salt 仍由 root 與 `session:<id>` 導出，跨對話 salt 仍由員工 root 與 `stable` 導出，沒有使用 P4 的 HKDF 加密子金鑰產生代碼。已是標準形式的值保留原代碼；需正規化的值可能換代碼，仍在保管庫有效期內的舊代碼可照常還原。寫入保管庫失敗仍回傳錯誤，呼叫端必須丟棄該次 payload；沒有新增明文或金鑰日誌。

## 工作包邊界

本包保留 `rule.cross_session_stable` 的既有語意，穩定代碼仍限每員工。P5 負責 `consistency.categories`、範圍設定、管理員確認紀錄及 `<home>/redaction/org/token.key`；P7／P17 負責管理員入口與風險說明。全公司範圍未在本包啟用，不能把 P4 的跨員工查詢能力當作已取得全公司代碼授權。

正規化只處理已命中的值；內建規則能否完整抓到國碼、括號電話或緊接中文的值仍屬 P1／P2，數字欄位與新增欄位規則屬 P8。本包不新增 CHANGELOG；使用者可見的設定介面交付時一併記錄。

## 驗證與交接

測試包含分類表正反例、全形數字與 Unicode 空白、無效值保持區別、文字與結構化欄位共用代碼、固定 root 的舊版 HMAC 黃金值（對話／穩定兩種）、保留最近原文格式、舊代碼還原、跨對話一致但跨員工隔離，以及損壞金鑰時拒絕並不產生成功遮蔽稽核。

實際執行 `cargo test -p duduclaw-redaction normalize`：10 項通過、0 失敗；`cargo test -p duduclaw-redaction pipeline::tests`：36 項通過、0 失敗（其中 4 項與前一篩選重疊）。兩次的 `e2e`、`ner_live` 都沒有符合篩選的測試。編譯僅見既有 dependency patch、unsafe 與 dead-code 警告。

已重讀修改函式，搜尋 `RedactionPipeline`、`RuleSpec` 的 struct literal 與類別 match（包含測試）；沒有改動既有 struct 欄位或 enum。未執行 `cargo fmt`、未提交。

未編譯或測試 gateway／CLI；本包沒有新增 gateway 測試篩選。P5 的全公司確認流程與跨員工還原、P1／P2 偵測整合、原生 Windows／Linux、模型實際送出內容均留待整合驗收。
