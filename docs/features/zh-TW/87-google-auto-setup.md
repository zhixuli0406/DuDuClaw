# Google 帳號自動建置與分步卡片引導（預計於 v1.90.0 提供）

> 預計於 `v1.90.0` 提供（預發佈規格・`v1.89.0` 尚未開放） · [English](../87-google-auto-setup.md) · [日本語](../ja-JP/87-google-auto-setup.md)

> **狀態：規劃中之預發佈規格（`RM-247`）；底層元件已於獨立分支完成實作，預設桌面精靈入口（`autoBuilderRuntime`）串接與驗收尚待完成。現行 `v1.89.0` 版本尚未開放。**
>
> 現行主線版本為 `v1.89.0`。`RM-247` 的底層元件——4 支原生 Tauri IPC 指令（`google_headed_browser_*`）、`tauriHeadedLauncher`、`autoBuilderRuntime`、閘道建置處理器與企業移交卡片——已於獨立分支完成實作並規劃於 `v1.90.0` 提供；但預設桌面入口（`GoogleIntegrationPage` 開啟 `GoogleSetupWizard`）尚未注入 `autoBuilderRuntime`（預設仍走既有橋接，探測不可用時顯示預覽）。這些功能在 `v1.89.0` 並未開放，正式可用以預設桌面入口串接收斂、完成驗收與 `v1.90.0` 發佈公告為準。

Google 帳號自動建置（`RM-247`）讓使用者與企業管理員更輕鬆地把 DuDuClaw 接到自有 Google Cloud OAuth 用戶端應用程式。待預設桌面入口完成串接後，桌面版可在獨立隔離的本機有頭瀏覽器中，自動代為選擇或建立專案、啟用必要 API 並建立 OAuth 用戶端，免去手動翻找數十個 GCP Console 選單；只有在 Google 帳號登入、兩步驟驗證（2FA）、OAuth 同意畫面確認、必要計費或組織授權，以及最終 OAuth 授權等少數節點，才交由本人操作。網頁版或無桌面環境的主機則提供同步步驟的分步卡片與零曝露 `client_secret_*.json` 拖放匯入流程。

現行 `v1.89.0` 的 Google 連線操作，請參閱[Google 連線權威 SOP](../../guides/zh-TW/google-setup.md)、[Google Workspace 整合](../../guides/zh-TW/google-workspace.md)、[企業個人 Google 連線](../../guides/zh-TW/google-personal-connections.md)與[個人版與企業版差異](../../guides/zh-TW/editions.md)。

## 1. 文件狀態與版本範圍

下方列出的路由、RPC 命名空間、狀態轉換與 Tauri IPC 指令皆對應於獨立分支完成底層實作的 `RM-247` 預定規格（預設桌面精靈 `autoBuilderRuntime` 串接尚待完成），目標為 `v1.90.0`，在 `v1.89.0` 尚未開放。

| 目標版本 | 路線圖編號 | 範圍摘要 | 目前狀態 |
|---|---|---|---|
| `v1.89.0` | 現行主線 | 既有的手動 Google OAuth 精靈、企業個人連線、Service Account 委派與 Apps Script 橋接 | 已發佈（未含 `RM-247`） |
| `v1.90.0` | `RM-247`（WP1–WP4） | 閘道 8 步驟狀態紀錄（`google.onboarding.*`、`google.client.import_json`、`google.personal_accounts.*`）、三種 `entryMode` 入口卡片、三個人工節點有頭瀏覽器自動建置、JSON 拖放區與 Fail-Closed 企業移交卡片（預設 `GoogleIntegrationPage` -> `GoogleSetupWizard` `autoBuilderRuntime` 串接尚待完成） | 預計提供／預發佈規格（`v1.89.0` 尚未開放） |
| `v1.90.0` | `RM-247`（WP5） | Tauri 桌面端原生有頭瀏覽器啟動器（4 支 `google_headed_browser_*` IPC 指令）、封閉 `BrowserFamily` 枚舉、限 `main` 視窗 ACL、正規化網址白名單與 Unix `O_NOFOLLOW` 下載區覆寫清除 | 預計提供／預發佈規格（`v1.89.0` 尚未開放） |

## 2. 設計目標與有頭瀏覽器少量人工介入流程

### 2.1 入口模式、回呼規則與桌面串接現況

手動完成 Google Workspace OAuth 設定通常得建立或挑選 Google Cloud 專案、逐一啟用 8 至 10 項 API、設定 Google Auth Platform 同意畫面、登錄回呼重導向 URI，再下載匯入 `client_secret_*.json`。`RM-247` 把重複步驟留在客戶本機自動化處理，絕不把 Google 憑證送給原廠伺服器或寫入 LLM 對話：

- **入口模式一 — `reuse_existing`（`preflight_reuse_check`）**：啟動瀏覽器前，精靈先確認客戶閘道是否已保存可用的 OAuth 用戶端。若設定已存在，使用者可直接沿用既有應用程式進行 OAuth 授權或新增其他個人帳號，無須重複建立 Google Cloud 專案。
- **入口模式二 — `desktop_auto`（桌面版有頭瀏覽器自動建置）**：在 DuDuClaw 桌面應用將 `autoBuilderRuntime` 注入 `GoogleSetupWizard` 後，系統於專屬隔離網域 `user-headed-oauth-builder` 啟動本機有頭 Chromium 家族瀏覽器，與 AI 員工的 `computer_use_sessions`、Docker 沙箱及 LLM 視覺迴圈完全實體隔離。惟於目前實作分支中，`GoogleIntegrationPage` 開啟 `GoogleSetupWizard` 尚未注入 `autoBuilderRuntime`（預設仍走既有 `google-onboarding-bridge.ts` 探測，探測不可用時顯示預覽），正式入口串接待後續收斂。自動化流程會在建置前動態鎖定 GCP 專案 ID、一次啟用 8 項核心 Google Workspace API（`gmail.googleapis.com`、`calendar-json.googleapis.com`、`sheets.googleapis.com`、`drive.googleapis.com`、`docs.googleapis.com`、`slides.googleapis.com`、`forms.googleapis.com`、`tasks.googleapis.com`，另可選配 `chat.googleapis.com` 與 `meet.googleapis.com`），並在建立 OAuth 用戶端頁面強制帶入 `hl=en` 維持穩定選取器，勾選 AI-powered agent 選項並寫入三條回呼 URI（`/api/mcp/oauth/callback`、`/api/me/google/callback`、`/api/login/google/callback`）。
- **三個純人工介入節點**：自動建置只會在 `google_signin`（帳號登入、2FA 驗證與必要計費或組織確認）、`oauth_consent`（Google Auth Platform 政策與受眾確認）與 `oauth_authorization`（最終即時 OAuth 授權；與憑證匯入解耦，避免把「已匯入憑證」誤報為「已連線」）暫停，交由本人操作確認。
- **入口模式三 — `external_stepper`（外部分步卡片與 JSON 拖放區）**：在自架網頁伺服器、無桌面環境，或有頭自動建置降級至分步卡片（`degraded_to_step_cards`）或失敗後由使用者手動切換時，精靈改以分步卡片提供預填參數的 Google Cloud Console 連結，並透過 `client_secret_*.json` 拖放區（含選用貼上 JSON 輸入框）匯入。手動匯入 `web` JSON 時，Home 回呼（`/api/mcp/oauth/callback`）為必填、成員回呼（`/api/me/google/callback`）限企業版必填、登入回呼（`/api/login/google/callback`）限企業版且設定 `public_url` 時必填，其餘建議預先登錄；手動匯入 `installed` JSON 則僅限個人版、`public_url` 未設定或留白且無設定錯誤、於本機迴路執行、啟用 `allow_installed` 且具備迴路回呼 URI 時才放行。
- **次要非 OAuth 企業替代方案**：除上述三種 OAuth `entryMode` 外，若企業政策禁止互動式 OAuth 用戶端，管理員仍可於次要選項改選 Service Account 全網域委派或 Apps Script 橋接。

### 2.2 端到端架構與控制流程

```mermaid
flowchart TB
    subgraph HUMAN["真人操作者（三個純人工節點）"]
        U["帳號登入、2FA 驗證、OAuth 同意確認與最終授權"]
    end

    subgraph DESKTOP["DuDuClaw 桌面應用（僅限 main 視窗）"]
        UI["GoogleSetupWizard（串接 autoBuilderRuntime 後啟用）與分步卡片"]
        SM["自動建置狀態機（零曝露擷取）"]
        IPC["Tauri 原生啟動器（4 支 google_headed_browser_* IPC 指令）"]
    end

    subgraph BROWSER["獨立有頭瀏覽器（user-headed-oauth-builder）"]
        CDP["僅限本機迴路 CDP（127.0.0.1 非特權連接埠 >= 1024）"]
        DIR["原子建立 0700 隔離設定與下載目錄"]
    end

    subgraph GATEWAY["客戶自有受信任閘道（/api/google/onboarding/*）"]
        API["管理員 REST 與 RPC 閘門（google.onboarding.*, google.client.import_json）"]
        STORE["加密憑證儲存區與 0600 狀態檔"]
    end

    U -->|"本人登入與同意確認"| BROWSER
    UI -->|"選擇 desktop_auto、external_stepper 或 reuse_existing"| SM
    SM -->|"僅傳封閉 BrowserFamily 枚舉"| IPC
    IPC -->|"Command::new 參數陣列（零 Shell）"| BROWSER
    SM -->|"本機迴路 ws://127.0.0.1 控制"| CDP
    DIR -->|"讀取 client_secret JSON 後覆寫清除下載檔"| SM
    SM -->|"本機迴路 HTTP 或客戶 HTTPS 匯入（回傳遮蔽摘要）"| API
    UI -->|"外部 JSON 拖放匯入客戶閘道"| API
    API -->|"Zeroizing 解析與加密保存"| STORE
```

## 3. Zero-Exposure 零曝露安全模型與 Tauri 原生啟動器防線

### 3.1 Zero-Exposure 信任邊界與雙端機密遮蔽

`RM-247` 嚴格區分三層信任邊界——(a) 原廠伺服器與 LLM 對話、(b) 客戶自有受信任閘道，以及 (c) 回應摘要、狀態檔與診斷日誌：

- **原廠伺服器、LLM 對話、日誌與狀態檔嚴格不曝露**：明文 OAuth `client_secret`（含 `GOCSPX-...`）、Refresh／Access Token（`1//...`）、`Authorization`（含 `Basic` 與 `Bearer`）、`Proxy-Authorization`、`Cookie` 與 `Set-Cookie` 標頭絕不送往原廠伺服器、絕不回傳至前端日誌、絕不寫入 LLM 對話紀錄、絕不寫入磁碟上的 `google-onboarding-state.json`（`0600`），也絕不透過提示詞要求使用者手動貼上金鑰。
- **客戶自有受信任閘道匯入與介面可見邊界**：執行匯入（`google.client.import_json`／`POST /api/google/onboarding/import-json`）時，TypeScript 前端讀取 `payload.clientSecret` 序列化為 JSON 內的 `client_secret`，再以 `json_content` 送至客戶自有受信任閘道（透過本機迴路 HTTP 或客戶自架 HTTPS 連線）；閘道強制套用 64 KiB 上限、鎖定官方 Google HTTPS `auth_uri` 與 `token_uri`、明示拒絕 Service Account JSON 並引導改走委派流程、以 `Zeroizing<String>` 包覆記憶體中的 `client_secret`；撤銷狀態未確定且安全鎖生效時，閘道拒絕匯入，不寫入憑證；通過檢查後才加密保存。閘道回應附上 `Cache-Control: no-store`，回傳完整公開 `client_id`（Dropzone 介面亦可見）與 `client_secret_masked`，再由前端自 `client_secret_masked` 萃取 `secretLast4`；僅在使用者主動展開 `GoogleClientJsonDropzone` 的選用貼上 JSON 輸入框時，欄位才會顯示使用者自行貼入的原始文字。
- **編譯期禁止截圖與原始文字擷取**：有頭瀏覽器 `BrowserDriver` 介面在型別層將 `screenshot`、`captureScreenshot`、`capturePageSnapshot`、`getOuterHtml` 與 `readDomText` 宣告為 `never`，防止任何視覺或純文字擷取路徑意外側錄一次性 OAuth 機密。
- **雙端遮蔽與傳輸閘門**：TypeScript（`containsSensitiveWireData` 與 `redactLauncherText`）及 Rust（`redact_sensitive_text`）雙端皆採 Fail-Closed 拒收敏感傳輸鍵，並在錯誤訊息與診斷輸出前同步遮蔽 `GOCSPX-`、`Bearer`、`Authorization: Basic`、`Proxy-Authorization:`、多組 `Cookie:`、`Set-Cookie:`、`1//` 權杖與 JSON 機密字串。

### 3.2 封閉瀏覽器啟動契約與四支 Tauri 原生 IPC 指令

為根除任意本機執行檔注入風險，TypeScript 與 Rust 雙端絕不接受任意本機可執行檔路徑：`preferred_browser_executable` 與 `browser_executable` 已從傳輸契約徹底移除並永久禁止。呼叫端只能傳入封閉的 `BrowserFamily` 枚舉（`chrome`、`chromium`、`edge`、`brave`、`arc`），由 Rust 端僅依作業系統固定標準安裝路徑解析真實瀏覽器，再以 `Command::new` 直接傳遞參數陣列啟動，全程不經過任何 Shell（絕不呼叫 `sh -c` 或 `cmd /C`）。

| Tauri IPC 指令 | 接受的輸入契約 | 執行的安全閘門 |
|---|---|---|
| `google_headed_browser_probe` | 空 JSON 物件 `{}` 或 `null`（`HeadedBrowserProbeRequest`） | 限 `main` 視窗 ACL（`window.label() == "main"`，排除 `mascot`）；以 `tauri::ipc::Request` 強制執行期 `deny_unknown_fields`；唯讀探測回傳 `supported`、`browser_family`、`platform` 與 `reason`，絕不洩漏本機執行檔路徑 |
| `google_headed_browser_launch` | `initial_url`、`isolation_domain`、`headless`、`enforce_dir_mode_0700`、`preferred_browser_family`（封閉 `BrowserFamily` 枚舉） | 限 `main` 視窗 ACL（排除 `mascot`）；執行期 `deny_unknown_fields`；強制 `isolation_domain == "user-headed-oauth-builder"` 與 `headless == false`；正規化 HTTPS 網址白名單（僅限 `console.cloud.google.com` 或核准的 `accounts.google.com` 路徑，拒收非標準埠、userinfo `@` 與前後空白）；單一同時上限 `MAX_CONCURRENT_SESSIONS = 1`（`session_limit_reached`）；CDP 僅限 `127.0.0.1` 非特權埠（`>= 1024`，無 query／fragment） |
| `google_headed_browser_cdp_endpoint` | `session_id`（`HeadedBrowserCdpEndpointRequest`） | 限 `main` 視窗 ACL（排除 `mascot`）；執行期 `deny_unknown_fields`；精確比對 `session_id`（拒收 `..` 路徑遍歷）；驗證現行端點為合法本機迴路 `ws://127.0.0.1:<port>/devtools/...`（無 query、fragment 或內嵌憑證） |
| `google_headed_browser_cleanup` | `session_id`、選填 `cleanup_mode`、選填 `reason`（`HeadedBrowserCleanupRequest`；TS 標準呼叫固定傳入 `cleanup_mode = "secure_wipe_and_remove"`） | 限 `main` 視窗 ACL（排除 `mascot`）；執行期 `deny_unknown_fields`；Rust 端於收到非 `null` 值（`Some`，即使空字串亦會進入比對並遭拒絕）時強制驗證 `cleanup_mode == "secure_wipe_and_remove"`；終止瀏覽器子程序；針對 `downloads/` 下非空一般檔案以 Unix `O_NOFOLLOW` 與 `dev`/`ino` 檢核執行兩輪覆寫＋`sync_all`（空檔直接刪除），其餘隔離根目錄與 `profile/` 以 `remove_dir_all` 移除；並掛鉤 `RunEvent::ExitRequested` 與 `Drop` |

其他啟動器縱深防禦與清理範圍邊界：

- **最小權限視窗邊界**：`src-tauri/capabilities/google-headed-browser.json` 將四支指令權限嚴格限定於 `"windows": ["main"]`（排除 `"mascot"`），搭配 Rust 端 `window.label() != "main"` 雙層 Fail-Closed 檢核。
- **執行期嚴格反序列化**：四支指令均直接檢驗 `tauri::ipc::Request`，拒絕 `InvokeBody::Raw` 二進位酬載，並透過 `#[serde(deny_unknown_fields)]` 擋下任何未知鍵、路徑鍵或機密鍵。
- **精確平台 `O_NOFOLLOW`、`downloads/` 覆寫範圍與誠實記帳**：Unix 防符號連結常數嚴格對齊平台 ABI——macOS 為 `0x0100`、Linux `x86_64`/`x86` 為 `0x20000`、Linux `aarch64` 為 `0x8000`（非 arm64 Linux 屬 `O_DIRECT` 的 `0x10000`），其餘未明列 Unix 架構以 `compile_error!` 在編譯期 Fail-Closed 阻斷。隔離目錄以原子 `0700` 權限建立（`DirBuilderExt::mode(0o700)`）避免 umask 空窗。狀態機 `finally` 區塊僅於實際啟動過瀏覽器（`browserLaunched`）時呼叫 `driver.close()` 且不覆寫主結果；至於原生啟動失敗（已建暫存目錄後 CDP 埠或程序啟動失敗）、CDP 連線失敗時主動呼叫 `cleanup`，以及 `RunEvent::ExitRequested`／`Drop` 回收均另行處理。兩輪覆寫與 `sync_all` 僅針對 `downloads/` 下的非空一般檔案（0 位元組空檔直接刪除並計入 `files_wiped`），其餘隔離目錄（含瀏覽器 `profile/`）以 `remove_dir_all` 移除。因此 `files_wiped` 代表下載區成功覆寫／刪除的檔案數，不可單獨視為整個隔離根目錄皆完成兩輪覆寫之保證。

### 3.3 自動建置與分步卡片狀態生命週期

```mermaid
stateDiagram-v2
    [*] --> PreflightReuse: "檢查是否已有 OAuth 用戶端"
    PreflightReuse --> AwaitOAuthAuth: "沿用既有設定（未啟動瀏覽器）"
    PreflightReuse --> LaunchHeadedBrowser: "以封閉 BrowserFamily 展開新建流程"
    LaunchHeadedBrowser --> AwaitGoogleSignin: "本機迴路 CDP 與 0700 目錄就緒"
    LaunchHeadedBrowser --> StepCardsFallback: "已接通降級處理且收到明確自動降級事件（autoDegraded = true）"
    LaunchHeadedBrowser --> Failed: "未轉換之啟動錯誤（未接降級回呼或拋出一般啟動錯誤）"
    AwaitGoogleSignin --> ProjectAndApis: "本人完成登入與 2FA"
    AwaitGoogleSignin --> StepCardsFallback: "登入逾時後自動降級"
    AwaitGoogleSignin --> SecureCleanup: "使用者取消"
    ProjectAndApis --> AwaitOAuthConsent: "鎖定專案 ID 並啟用 API"
    ProjectAndApis --> StepCardsFallback: "專案配額不足或介面變動時自動降級"
    ProjectAndApis --> Failed: "未預期之專案或 API 失敗"
    AwaitOAuthConsent --> ZeroExposureCapture: "本人確認 OAuth 同意畫面"
    AwaitOAuthConsent --> StepCardsFallback: "同意逾時後自動降級"
    AwaitOAuthConsent --> SecureCleanup: "使用者取消"
    ZeroExposureCapture --> AwaitOAuthAuth: "匯入客戶閘道（回傳遮蔽摘要）並清除下載檔"
    ZeroExposureCapture --> Failed: "發生 DOWNLOAD_TIMEOUT 等 ZeroExposureError"
    AwaitOAuthAuth --> Completed: "即時 OAuth 授權驗證通過"
    AwaitOAuthAuth --> StepCardsFallback: "授權逾時後自動降級"
    AwaitOAuthAuth --> SecureCleanup: "使用者取消"
    Failed --> StepCardsFallback: "使用者手動切換至分步卡片"
    Failed --> SecureCleanup: "若曾啟動瀏覽器則執行清理"
    StepCardsFallback --> SecureCleanup: "若曾啟動瀏覽器則執行清理"
    Completed --> SecureCleanup: "若曾啟動瀏覽器則執行清理（沿用路徑略過）"
    SecureCleanup --> [*]: "依清理結果確認（process_terminated、temp_dir_removed、files_wiped）"
```

`ZeroExposureCapture` 絕不會直接跳轉到 `Completed`：憑證匯入與即時 OAuth 授權維持嚴格解耦，使 `credentials_stored_awaiting_oauth` 絕不會被誤報為 `connected`。僅當符合明確 `autoDegraded == true` 條件（例如人工節點逾時或配額限制）才自動切至 `StepCardsFallback`，一般 `ZeroExposureError`（如 `DOWNLOAD_TIMEOUT`）或未轉換之啟動錯誤會進入 `Failed` 並提供手動切換分步卡片選項；狀態機 `finally` 僅於 `browserLaunched` 為真時呼叫 `driver.close()` 且不覆寫主結果，原生啟動失敗、CDP 連線失敗主動呼叫 `cleanup` 與退出／`Drop` 回收則另行處理。

## 4. 個人版與企業版角色權限分工與專案歸屬

### 4.1 版本權限矩陣與企業移交機制

`RM-247` 嚴格區隔個人版自助設定與企業版管理員統一建置、成員安全移交的責任邊界，且前端一律以 `useAuthStore` 的權威登入狀態做 Fail-Closed 判斷：

| 版本／角色 | 允許的建置與授權操作 | 主要介面入口與路由 | 憑證與移交資訊可見範圍 | Fail-Closed 防護規則 |
|---|---|---|---|---|
| **個人版（擁有者）** | 自助執行桌面有頭自動建置、外部分步卡片、JSON 拖放區（支援 `web` JSON；`installed` JSON 僅限 `public_url` 未設定或留白且無設定錯誤、本機迴路、啟用 `allow_installed` 與迴路回呼時才放行）及多帳號管理（`google.personal_accounts.*`） | 建置精靈與個人帳號切換介面 | 可見完整公開 `client_id` 與遮蔽後 `secretLast4`／`client_secret_masked`；回應與日誌絕不出現明文 `client_secret`（選用貼上框僅顯示使用者自行貼入文字） | 當 `edition !== "enterprise"` 時 `GoogleEnterpriseHandoffCard` 直接回傳 `null`；未知 RPC 一律拒絕 |
| **企業版（管理員）** | 統一建置或匯入公司共用 `web` OAuth 用戶端（Fail-Closed 拒收 `installed` JSON）、鎖定共用 GCP 專案 ID、透過 `google.personal_accounts.list`（`GET /api/google/onboarding/accounts`）查詢企業檢視、複製成員授權連結並移交至 Google Chat 設定（`/manage/channels?channel=googlechat&projectId=...`） | 管理員建置精靈、企業移交卡片、`/manage/channels` | 可見公開 `client_id`、遮蔽後 `secretLast4`、鎖定專案 ID 與限定於 `https://console.cloud.google.com` 的導向連結；絕不回傳明文機密 | 須具備已登入的 `user.role === "admin"`；`google.personal_accounts.list` 回傳企業檢視，而寫入分支（`connect_start`、`set_default`、`bind_agent`、`remove`）由 `!is_personal` 封鎖（`personal_edition_only`） |
| **企業版（一般成員／主管）** | 透過公司已就緒的共用 OAuth 用戶端授權自己的 Google 帳號，並逐項確認用途範圍 | 唯讀企業移交卡片、`/me/connections` 與 `/me/google/authorize` 票證確認流程 | 僅見唯讀授權說明與個人連線狀態；**絕不**揭露管理員 GCP 憑證、管理員專屬連結或 JSON 匯入控制項 | `isAdmin = user.role === "admin" && isAdminProp !== false`；外部傳入 `isAdmin={true}` 絕不可把 `employee` 或 `manager` 提權為管理員 |
| **未登入狀態（`user === null`）** | 無 | 僅顯示登入畫面 | 不顯示任何企業就緒狀態、專案 ID 或 `/me/connections` 移交卡片 | `if (edition !== "enterprise" \|\| !user) return null`（未登入嚴格零資訊外洩） |

### 4.2 原廠研發與客戶自管 Google Cloud 專案邊界

DuDuClaw 軟體由原廠 **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** 研發維護；而使用者或企業管理員透過 `RM-247` 建立或選擇的每一個 Google Cloud 專案、OAuth 用戶端應用程式、同意畫面與 API 配額，皆完全歸屬於使用者或企業自有的 Google 帳號。

- **杜絕共用原廠憑證風險**：**嘟嘟數位科技有限公司 / Dudu Technology Ltd.** 不在產品內建跨租戶共用的 OAuth 用戶端機密，也不透過原廠伺服器代管或轉送客戶的 Google 權杖。
- **客戶資料主權與影響範圍隔離**：個人與企業可直接在自家 Google Cloud Console 掌控 IAM 權限、OAuth 受眾（內部或外部）、憑證撤銷與稽核紀錄，互不影響。

## 5. 常見異常排查指引

| 異常現象／診斷碼 | 常見原因 | 建議排查與處置方式 |
|---|---|---|
| `browser_not_found` 或 `unsupported_platform` | 本機標準安裝路徑未找到支援的 Chromium 家族瀏覽器（`chrome`、`chromium`、`edge`、`brave`、`arc`），或閘道執行於無桌面的網頁伺服器。 | 安裝任一支援的桌面瀏覽器後重新探測，或直接改用 `external_stepper`（外部分步卡片＋`client_secret_*.json` 拖放區）完成匯入。 |
| `oauth_admin_policy_enforced`、`gcp_project_quota_exceeded` 或 `gcp_project_inaccessible` | Google Workspace 組織政策封鎖未驗證應用程式或限制建立 GCP 專案，或帳號專案數量已達上限。 | 請 Google Workspace 管理員將應用程式設為受信任或開通專案建立權限、改選既有的核准 GCP 專案 ID，或改採次要的企業版 Service Account 全網域委派。 |
| `gcp_page_timeout`、`gcp_account_mismatch` 或 `DOWNLOAD_TIMEOUT` | Google 登入或 2FA 驗證逾時、登入了非預期的 Google 帳號，或 `client_secret_*.json` 下載逾時（`ZeroExposureError`）。 | 人工節點逾時（`autoDegraded == true`）會自動降級至分步卡片（`degraded_to_step_cards`）；一般 `ZeroExposureError`（如 `DOWNLOAD_TIMEOUT`）會進入 `failed` 並可由使用者手動切換至分步卡片。確認 `authuser` 後可沿用已保存的專案 ID 續跑。 |
| `oauth_access_denied`、`oauth_invalid_scope` 或測試使用者名額限制 | OAuth 同意畫面處於外部測試模式但未將該帳號加入測試使用者，或缺少目前版本與部署模式所需的必填重導向 URI。 | 於 Google Auth Platform 受眾頁加入測試使用者（企業 Workspace 建議設為「內部」），確認必填回呼網址（Home `/api/mcp/oauth/callback`；企業版另加 `/api/me/google/callback`，搭配 `public_url` 再加 `/api/login/google/callback`）均已登錄後重新授權。 |
| 中途取消或回報 `session_limit_reached` | 使用者中途取消流程或直接關閉視窗，單一有頭工作階段名額（`MAX_CONCURRENT_SESSIONS = 1`）尚未釋放。 | `google_headed_browser_cleanup`（TS 傳入 `secure_wipe_and_remove`）、`RunEvent::ExitRequested` 與 `Drop` 會終止子程序、覆寫刪除 `downloads/` 檔案並移除 `0700` 隔離根目錄。確認 `process_terminated`、`temp_dir_removed` 與 `files_wiped` 後再重新啟動即可。 |

## 6. 誠實驗證狀態與尚未驗證項目

驗證證據依提交與分支嚴格區分歸屬：(a) WP5 R2（`feat/v190-rm247-wp5-tauri-launcher` 上之 `d3da64395`）留有歷史自測與盲審紀錄，涵蓋 `tsc --noEmit`、30 份 Vitest 測試套件（374／374 全數通過）、前端正式建置、`check_spawn_inventory.py` 與 `gitleaks`；(b) WP5 R3（`17063972f`）跨供應商盲審 `GO` 僅涵蓋該筆兩檔靜態差異與該差異之 `gitleaks` 掃描（其樹中不含本套文件腳本）；(c) 本獨立文件分支（`docs/v190-rm247-google-auto-setup-trilingual-docs`）則於嚴格零 Cargo、零 Node 規範下通過純 Python 契約檢查與回歸測試。

以下項目目前仍屬**尚未驗證（Not Verified）**，正式發佈 `v1.90.0` 前必須逐項補齊：

1. **`duduclaw-gateway` 三組定向單元測試尚未執行**：`duduclaw-gateway` 的三組定向測試（`google_onboarding`、`personal_accounts`、`model_tier::primitive_parity_tests`）尚未執行，待雲端 CI 或本機單槽淨空後補驗。
2. **`src-tauri` Cargo 編譯與單元測試尚未執行**：`src-tauri/` 下的 `cargo check --tests` 與 `google_headed_browser::tests` 在本輪零 Cargo 作業中尚未執行，待單槽 Cargo 佇列釋放後實測。
3. **真實 Google Workspace 企業管理員隔離測試帳號端對端實測尚未執行**：尚未以真實 Google Workspace 企業測試租戶走完整條管理員建置與一般成員移交授權流程。
4. **預設桌面精靈入口串接與 Windows／Linux 實體桌面端有頭瀏覽器實測尚未完成**：`GoogleIntegrationPage` 開啟 `GoogleSetupWizard` 注入 `autoBuilderRuntime` 的預設桌面入口尚未正式串接並端對端驗收；原生瀏覽器探測、本機迴路 CDP 啟動、子程序終止與 `downloads/` 安全清除（含真實 Linux `aarch64` `O_NOFOLLOW = 0x8000` 與 Windows 檔案釋放（file handle））亦尚未於實體 Windows／Linux 桌面主機實測。
5. **主人親測驗收與發版放行尚未完成**：本功能尚未經過主人實機操作驗收，亦尚未核准 `v1.90.0` 發版。
