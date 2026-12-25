# Google 帳號自動建置與分步卡片引導（預計於 v1.90.0 提供）

> 預計於 `v1.90.0` 提供（預發佈規格・`v1.89.0` 尚未開放） · [English](../87-google-auto-setup.md) · [日本語](../ja-JP/87-google-auto-setup.md)

> **狀態：規劃與本機完成實作之預發佈規格（`RM-247`）。目前在現行 `v1.89.0` 版本尚未開放。**
>
> 目前主線版本為 `v1.89.0`。本頁說明的本機有頭瀏覽器自動建置、分步卡片降級引導、企業移交卡片與 Tauri 原生啟動器屬於規劃中的 `v1.90.0`（`RM-247`）項目，在 `v1.89.0` 並未開放；正式可用時間與完整行為以 `v1.90.0` 發佈公告與驗收結果為準。

Google 帳號自動建置（`RM-247`）讓使用者與企業管理員更輕鬆地把 DuDuClaw 接到自有 Google Cloud OAuth 用戶端應用程式。桌面版會在獨立隔離的本機有頭瀏覽器中，自動代為選擇或建立專案、啟用必要 API 並建立 OAuth 用戶端，免去手動翻找數十個 GCP Console 選單；只有在 Google 帳號登入、兩步驟驗證（2FA）、OAuth 同意畫面確認與必要計費或組織授權等少數節點，才交由真人親自操作。網頁版或無桌面環境的主機則提供同步步驟的分步卡片與零曝露 `client_secret_*.json` 拖放匯入流程。

現行 `v1.89.0` 的 Google 連線操作，請參閱[Google 連線權威 SOP](../../guides/zh-TW/google-setup.md)、[Google Workspace 整合](../../guides/zh-TW/google-workspace.md)、[企業個人 Google 連線](../../guides/zh-TW/google-personal-connections.md)與[個人版與企業版差異](../../guides/zh-TW/editions.md)。

## 1. 文件狀態與版本範圍

下方列出的路由、RPC 命名空間、狀態轉換與 Tauri IPC 指令皆對應已完成本機實作與跨供應商盲審的 `RM-247` 預定規格，目標為 `v1.90.0`，在 `v1.89.0` 尚未開放。

| 目標版本 | 路線圖編號 | 範圍摘要 | 目前狀態 |
|---|---|---|---|
| `v1.89.0` | 現行主線 | 既有的手動 Google OAuth 精靈、企業個人連線、Service Account 委派與 Apps Script 橋接 | 已發佈（未含 `RM-247`） |
| `v1.90.0` | `RM-247`（WP1–WP4） | 閘道 8 步驟狀態紀錄（`google.onboarding.*`、`google.client.import_json`、`google.personal_accounts.*`）、三路徑入口卡片、三個人工節點有頭瀏覽器自動建置、零曝露 JSON 拖放區與 Fail-Closed 企業移交卡片 | 預計提供／預發佈規格（`v1.89.0` 尚未開放） |
| `v1.90.0` | `RM-247`（WP5） | Tauri 桌面端原生有頭瀏覽器啟動器（4 支 `google_headed_browser_*` IPC 指令）、封閉 `BrowserFamily` 枚舉、限 `main` 視窗 ACL、正規化網址白名單與 Unix `O_NOFOLLOW` 安全覆寫清除 | 預計提供／預發佈規格（`v1.89.0` 尚未開放） |

## 2. 設計目標與有頭瀏覽器少量人工介入流程

### 2.1 三路徑入口與既有設定沿用

手動完成 Google Workspace OAuth 設定通常得建立或挑選 Google Cloud 專案、逐一啟用 8 至 10 項 API、設定 Google Auth Platform 同意畫面、登錄三條精確的重導向 URI，最後再下載匯入 `client_secret_*.json`。`RM-247` 把重複操作交給本機自動化處理，同時不讓任何 AI 模型或遠端伺服器接觸 Google 憑證：

- **前置沿用檢查（`preflight_reuse_check`）**：啟動瀏覽器前，精靈會先確認閘道是否已保存可用的 OAuth 用戶端。若設定已存在，使用者可直接沿用既有應用程式進行 OAuth 授權或新增其他個人帳號，不必重複建立 Google Cloud 專案。
- **路徑一 — 桌面版有頭瀏覽器自動建置**：在 DuDuClaw 桌面應用中，系統於專屬隔離網域 `user-headed-oauth-builder` 啟動本機有頭 Chromium 家族瀏覽器，與 AI 員工的 `computer_use_sessions`、Docker 沙箱及 LLM 視覺迴圈完全實體隔離。自動化流程會在建置前動態鎖定 GCP Project ID、一次啟用 8 項核心 Google Workspace API（`gmail.googleapis.com`、`calendar-json.googleapis.com`、`sheets.googleapis.com`、`drive.googleapis.com`、`docs.googleapis.com`、`slides.googleapis.com`、`forms.googleapis.com`、`tasks.googleapis.com`，另可選配 `chat.googleapis.com` 與 `meet.googleapis.com`），並在建立 OAuth 用戶端頁面強制帶入 `hl=en` 維持穩定選取器，勾選 AI-powered agent 選項並寫入三條必要回呼 URI（`/api/mcp/oauth/callback`、`/api/me/google/callback`、`/api/login/google/callback`）。
- **三個純人工介入節點**：自動建置只會在 `google_signin`（帳號登入、2FA 驗證與必要計費或組織確認）、`oauth_consent`（Google Auth Platform 政策與受眾確認）與 `oauth_authorization`（最終即時 OAuth 授權；與憑證匯入解耦，避免把「已匯入憑證」誤報為「已連線」）暫停，交由使用者親自點擊確認。
- **路徑二 — 外部分步卡片與 JSON 拖放區**：在自架網頁伺服器、無桌面環境，或有頭自動建置遇阻自動降級（`degraded_to_step_cards`）時，精靈改以分步卡片列出預填參數的 Google Cloud Console 連結，並透過零曝露 `client_secret_*.json` 拖放區完成匯入。
- **路徑三 — 企業非 OAuth 替代方案**：若企業政策禁止互動式 OAuth 用戶端，管理員仍可在入口卡片直接改選 Service Account 全網域委派或 Apps Script 橋接。

### 2.2 端到端架構與控制流程

```mermaid
flowchart TB
    subgraph HUMAN["真人操作者（三個純人工節點）"]
        U["帳號登入、2FA 驗證、OAuth 同意確認與最終授權"]
    end

    subgraph DESKTOP["DuDuClaw 桌面應用（僅限 main 視窗）"]
        UI["GoogleSetupWizard 與分步卡片降級介面"]
        SM["自動建置狀態機（零曝露擷取）"]
        IPC["Tauri 原生啟動器（4 支 google_headed_browser_* IPC 指令）"]
    end

    subgraph BROWSER["獨立有頭瀏覽器（user-headed-oauth-builder）"]
        CDP["僅限本機迴路 CDP（127.0.0.1 非特權連接埠 >= 1024）"]
        DIR["原子建立 0700 隔離設定與下載目錄"]
    end

    subgraph GATEWAY["DuDuClaw 閘道（/api/google/onboarding/*）"]
        API["管理員 REST 與 RPC 閘門（google.onboarding.*, google.client.import_json）"]
        STORE["加密憑證儲存區與 0600 狀態檔"]
    end

    U -->|"親自登入與同意確認"| BROWSER
    UI -->|"選擇自動建置或分步卡片"| SM
    SM -->|"僅傳封閉 BrowserFamily 枚舉"| IPC
    IPC -->|"Command::new 參數陣列（零 Shell）"| BROWSER
    SM -->|"本機迴路 ws://127.0.0.1 控制"| CDP
    DIR -->|"讀取 client_secret JSON 後覆寫刪除"| SM
    SM -->|"HTTPS 或本機迴路匯入（僅回傳遮蔽摘要）"| API
    UI -->|"外部 JSON 拖放降級匯入"| API
    API -->|"Zeroizing 解析與加密保存"| STORE
```

## 3. Zero-Exposure 零曝露安全模型與 Tauri 原生啟動器防線

### 3.1 Zero-Exposure 零曝露原則與雙端機密遮蔽

`RM-247` 在瀏覽器驅動層、前端介面、Tauri 桌面殼層與 Rust 閘道貫徹嚴格的零曝露安全邊界：

- **機密嚴格不曝露**：明文 OAuth `client_secret`（例如 `GOCSPX-...`）、Refresh／Access Token（`1//...`）、`Authorization`（含 `Basic` 與 `Bearer`）、`Proxy-Authorization`、`Cookie` 與 `Set-Cookie` 標頭絕不回傳至前端日誌、絕不寫入 LLM 對話紀錄、絕不寫入磁碟上的 `google-onboarding-state.json`（`0600`），也絕不透過提示詞要求使用者手動貼上金鑰。
- **編譯期禁止截圖與原始文字擷取**：有頭瀏覽器驅動介面在型別層將 `screenshot`、`snapshot` 與原始 DOM 文字讀取函式宣告為 `never`，防止任何視覺或純文字擷取路徑意外側錄一次性 OAuth 機密。
- **閘道端歸零解析與加密匯入**：`google.client.import_json`（`POST /api/google/onboarding/import-json`）強制套用 64 KiB 檔案大小上限、鎖定官方 Google HTTPS `auth_uri` 與 `token_uri`、明示拒絕 Service Account JSON 並引導改走委派流程、以 `Zeroizing<String>` 包覆記憶體中的 `client_secret`，在撤銷不確定安全鎖生效時拒絕匯入，且僅回傳遮蔽後的中繼資料（`secretLast4`／`client_secret_masked`）並附上 `Cache-Control: no-store`。
- **雙端遮蔽與傳輸閘門**：TypeScript（`containsSensitiveWireData` 與 `redactLauncherText`）及 Rust（`redact_sensitive_text`）雙端皆採 Fail-Closed 拒收敏感傳輸鍵，並在錯誤訊息與診斷輸出前同步遮蔽 `GOCSPX-`、`Bearer`、`Authorization: Basic`、`Proxy-Authorization:`、多組 `Cookie:`、`Set-Cookie:`、`1//` 權杖與 JSON 機密字串。

### 3.2 封閉瀏覽器啟動契約與四支 Tauri 原生 IPC 指令

為根除任意本機執行檔注入風險，TypeScript 與 Rust 雙端絕不接受任意本機可執行檔路徑——`preferred_browser_executable` 與 `browser_executable` 已從傳輸契約徹底移除並永久禁止。呼叫端只能傳入封閉的 `BrowserFamily` 枚舉（`chrome`、`chromium`、`edge`、`brave`、`arc`），由 Rust 端僅依作業系統固定標準安裝路徑解析真實瀏覽器，再以 `Command::new` 直接傳遞參數陣列啟動，全程不經過任何 Shell（絕不呼叫 `sh -c` 或 `cmd /C`）。

| Tauri IPC 指令 | 接受的輸入契約 | 執行的安全閘門 |
|---|---|---|
| `google_headed_browser_probe` | 空 JSON 物件 `{}` 或 `null`（`HeadedBrowserProbeRequest`） | 限 `main` 視窗 ACL（僅允許 `main`，排除 `mascot`）；以 `tauri::ipc::Request` 強制執行期 `deny_unknown_fields`；唯讀探測僅回傳瀏覽器家族與平台，絕不洩漏本機執行檔路徑 |
| `google_headed_browser_launch` | `initial_url`、`isolation_domain`、`headless`、`enforce_dir_mode_0700`、`preferred_browser_family`（封閉 `BrowserFamily` 枚舉） | 限 `main` 視窗 ACL；執行期 `deny_unknown_fields`；強制 `isolation_domain == "user-headed-oauth-builder"` 與 `headless == false`；正規化 HTTPS 網址白名單（僅限 `console.cloud.google.com` 或核准的 `accounts.google.com` 路徑，拒收非標準埠、userinfo `@` 與前後空白）；單一同時上限 `MAX_CONCURRENT_SESSIONS = 1`；CDP 僅限 `127.0.0.1` 非特權埠（`>= 1024`，無 query／fragment） |
| `google_headed_browser_cdp_endpoint` | `session_id`（`HeadedBrowserCdpEndpointRequest`） | 限 `main` 視窗 ACL；執行期 `deny_unknown_fields`；精確比對 `session_id`（拒收 `..` 路徑遍歷）；驗證現行端點為合法本機迴路 `ws://127.0.0.1:<port>/devtools/...`（無 query、fragment 或內嵌憑證） |
| `google_headed_browser_cleanup` | `session_id`、`cleanup_mode`、`reason`（`HeadedBrowserCleanupRequest`） | 限 `main` 視窗 ACL；執行期 `deny_unknown_fields`；要求 `cleanup_mode == "secure_wipe_and_remove"`；終止瀏覽器子程序；以 Unix `O_NOFOLLOW` 與 `dev`/`ino` 比對防範符號連結攻擊，執行隨機與全零兩輪覆寫後移除隔離目錄；並掛鉤 `RunEvent::ExitRequested` 與 `Drop` |

其他啟動器縱深防禦重點：

- **最小權限視窗邊界**：`src-tauri/capabilities/google-headed-browser.json` 將四支指令權限嚴格限定於 `"windows": ["main"]`，搭配 Rust 端 `window.label() != "main"` 雙層 Fail-Closed 檢核。
- **執行期嚴格反序列化**：四支指令均直接檢驗 `tauri::ipc::Request`，拒絕 `InvokeBody::Raw` 二進位酬載，並透過 `#[serde(deny_unknown_fields)]` 擋下任何未知鍵、路徑鍵或機密鍵。
- **精確平台 `O_NOFOLLOW` 與誠實覆寫記帳**：Unix 防符號連結常數嚴格對齊平台 ABI——macOS 為 `0x0100`、Linux `x86_64`/`x86` 為 `0x20000`、Linux `aarch64` 為 `0x8000`（非 arm64 Linux 屬 `O_DIRECT` 的 `0x10000`），其餘未明列 Unix 架構以 `compile_error!` 在編譯期 Fail-Closed 阻斷。隔離目錄以原子 `0700` 權限建立（`DirBuilderExt::mode(0o700)`）避免 umask 空窗，且僅於兩輪覆寫、`sync_all` 與刪檔皆成功時才計入 `files_wiped`。

### 3.3 自動建置與分步卡片狀態生命週期

```mermaid
stateDiagram-v2
    [*] --> PreflightReuse: "檢查是否已有 OAuth 用戶端"
    PreflightReuse --> AwaitOAuthAuth: "沿用既有設定"
    PreflightReuse --> LaunchHeadedBrowser: "以封閉 BrowserFamily 展開新建流程"
    LaunchHeadedBrowser --> AwaitGoogleSignin: "本機迴路 CDP 與 0700 目錄就緒"
    LaunchHeadedBrowser --> StepCardsFallback: "未安裝瀏覽器或啟動遭拒"
    AwaitGoogleSignin --> ProjectAndApis: "真人完成登入與 2FA"
    AwaitGoogleSignin --> StepCardsFallback: "登入逾時或受組織政策阻擋"
    AwaitGoogleSignin --> SecureCleanup: "使用者取消"
    ProjectAndApis --> AwaitOAuthConsent: "鎖定專案編號並啟用 API"
    ProjectAndApis --> StepCardsFallback: "專案配額不足或介面變動"
    AwaitOAuthConsent --> ZeroExposureCapture: "真人確認 OAuth 同意畫面"
    AwaitOAuthConsent --> StepCardsFallback: "同意逾時或遭政策阻擋"
    AwaitOAuthConsent --> SecureCleanup: "使用者取消"
    ZeroExposureCapture --> AwaitOAuthAuth: "遮蔽上傳完成並覆寫清除本機檔案"
    ZeroExposureCapture --> StepCardsFallback: "未偵測到下載或匯入遭拒"
    AwaitOAuthAuth --> Completed: "即時 OAuth 授權驗證通過"
    AwaitOAuthAuth --> StepCardsFallback: "授權逾時或存取遭拒"
    AwaitOAuthAuth --> SecureCleanup: "使用者取消"
    StepCardsFallback --> SecureCleanup: "結束瀏覽器並安全清除暫存目錄"
    Completed --> SecureCleanup: "關閉有頭工作階段並安全清除暫存目錄"
    SecureCleanup --> [*]: "程序已終止且暫存目錄已移除"
```

特別注意：`ZeroExposureCapture` 絕不會直接跳轉到 `Completed`。憑證匯入與即時 OAuth 授權保持解耦，使 `credentials_stored_awaiting_oauth` 絕不會被誤判為 `connected`；所有取消、降級與完成路徑都必須經過 `SecureCleanup`（`google_headed_browser_cleanup` 及退出／`Drop` 回收機制）。

## 4. 個人版與企業版角色權限分工與專案歸屬

### 4.1 版本權限矩陣與企業移交機制

`RM-247` 嚴格區隔個人版自助設定與企業版管理員統一建置、成員安全移交的責任邊界，且前端一律以 `useAuthStore` 的權威登入狀態做 Fail-Closed 判斷：

| 版本／角色 | 允許的建置與授權操作 | 主要介面入口與路由 | 憑證與移交資訊可見範圍 | Fail-Closed 防護規則 |
|---|---|---|---|---|
| **個人版（擁有者）** | 自助執行桌面有頭自動建置、外部分步卡片、零曝露 JSON 拖放區（支援 `web` 與 `installed` 用戶端 JSON）及多帳號管理（`google.personal_accounts.*`） | 建置精靈與個人帳號切換介面 | 僅見遮蔽後的 `client_id` 與 `secretLast4`，介面與日誌絕不顯示明文 `client_secret` | 當 `edition !== "enterprise"` 時 `GoogleEnterpriseHandoffCard` 直接回傳 `null`；未知 RPC 一律拒絕 |
| **企業版（管理員）** | 統一建置或匯入公司共用 `web` OAuth 用戶端（Fail-Closed 拒收 `installed` JSON）、鎖定共用 GCP Project ID、複製成員授權連結並移交至 Google Chat 設定（`/manage/channels?channel=googlechat&projectId=...`） | 管理員建置精靈、企業移交卡片、`/manage/channels` | 可檢視遮蔽後的用戶端摘要、鎖定專案編號與限定於 `https://console.cloud.google.com` 的導向連結；絕不回傳明文機密 | 須具備已登入的 `user.role === "admin"`；REST／RPC 強制驗證管理員工作階段並封鎖 `personal_accounts.*` |
| **企業版（一般成員／主管）** | 透過公司已就緒的共用 OAuth 用戶端授權自己的 Google 帳號，並逐項確認用途範圍 | 唯讀企業移交卡片與 `/me/connections`（含 `/google-authorization` 票證確認頁） | 僅見唯讀授權說明與個人連線狀態；**絕不**揭露管理員 GCP 憑證、管理員專屬連結或 JSON 匯入控制項 | `isAdmin = user.role === "admin" && isAdminProp !== false`；外部傳入 `isAdmin={true}` 絕不可把 `employee` 或 `manager` 提權為管理員 |
| **未登入狀態（`user === null`）** | 無 | 僅顯示登入畫面 | 不顯示任何企業就緒狀態、專案編號或 `/me/connections` 移交卡片 | `if (edition !== "enterprise" \|\| !user) return null`（未登入嚴格零資訊外洩） |

### 4.2 原廠研發與客戶自管 Google Cloud 專案邊界

DuDuClaw 軟體由原廠 **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** 研發維護；而使用者或企業管理員透過 `RM-247` 建立或選擇的每一個 Google Cloud 專案、OAuth 用戶端應用程式、同意畫面與 API 配額，皆完全歸屬於使用者或企業自有的 Google 帳號。

- **杜絕共用原廠憑證風險**：**嘟嘟數位科技有限公司 / Dudu Technology Ltd.** 不在產品內建跨租戶共用的 OAuth 用戶端機密，也不透過原廠伺服器代管或轉送客戶的 Google 權杖。
- **客戶資料主權與爆炸半徑隔離**：個人與企業可直接在自家 Google Cloud Console 掌控 IAM 權限、OAuth 受眾（內部或外部）、憑證撤銷與稽核紀錄，互不影響。

## 5. 常見異常排查指引

| 異常現象／診斷碼 | 常見原因 | 建議排查與處置方式 |
|---|---|---|
| `browser_not_found` 或 `unsupported_platform` | 本機標準安裝路徑未找到支援的 Chromium 家族瀏覽器（`chrome`、`chromium`、`edge`、`brave`、`arc`），或閘道運行於無桌面的網頁伺服器。 | 安裝任一支援的桌面瀏覽器後重新探測，或直接改用「外部分步卡片＋零曝露 `client_secret_*.json` 拖放區」完成匯入。 |
| `oauth_admin_policy_enforced`、`gcp_project_quota_exceeded` 或 `gcp_project_inaccessible` | Google Workspace 組織政策封鎖未驗證應用程式或限制建立 GCP 專案，或帳號專案數量已達上限。 | 請 Google Workspace 管理員將應用程式設為受信任或開通專案建立權限、改選既有的核准 GCP 專案編號，或改採企業版 Service Account 全網域委派。 |
| `gcp_page_timeout` 或 `gcp_account_mismatch` | Google 登入、2FA 驗證逾時，或瀏覽器內登入了非預期的 Google 帳號。 | 系統會自動降級至分步卡片（`degraded_to_step_cards`）並呼叫 `google_headed_browser_cleanup` 清除暫存目錄。確認目標帳號（`authuser`）後自原步驟續跑即可，無須重建專案。 |
| `oauth_access_denied`、`oauth_invalid_scope` 或測試使用者名額限制 | OAuth 同意畫面處於外部測試模式但未將該帳號加入測試使用者，或缺少三條必要重導向 URI 之一。 | 於 Google Auth Platform 受眾頁加入測試使用者（企業 Workspace 建議設為「內部」），確認三條回呼網址（`/api/mcp/oauth/callback`、`/api/me/google/callback`、`/api/login/google/callback`）均已登錄後重新授權。 |
| 中途取消或回報 `MAX_CONCURRENT_SESSIONS` 忙碌 | 使用者中途取消流程或直接關閉視窗，前一次有頭工作階段尚未完全釋放。 | `google_headed_browser_cleanup`（`secure_wipe_and_remove`）、`RunEvent::ExitRequested` 與 `Drop` 會終止子程序並兩輪覆寫清除 `0700` 暫存目錄。確認 `process_terminated`、`temp_dir_removed` 與 `files_wiped` 後再重新啟動即可。 |

## 6. 誠實驗證狀態與尚未驗證項目

`RM-247` 實作分支（`feat/v190-rm247-wp5-tauri-launcher` @ `17063972f`）已完成跨供應商盲審 `GO`、TypeScript 型別檢查（`tsc --noEmit`）、30 份 Vitest 測試套件（374／374 全數通過）、前端正式建置、`check_spawn_inventory.py`、`gitleaks` 與本三語文件契約驗證。

以下項目目前仍屬**尚未驗證（Not Verified）**，正式發佈 `v1.90.0` 前必須逐項補齊：

1. **`duduclaw-gateway` 三組定向單元測試與 `src-tauri` Cargo 實測**：`duduclaw-gateway` 的三組定向測試（`google_onboarding`、`personal_accounts`、`model_tier::primitive_parity_tests`）與 `src-tauri` Cargo 編譯／單元測試（`google_headed_browser::tests`）在本輪零 Cargo 文件任務中尚未執行，待雲端 CI 或本機單槽淨空後補驗。
2. **真實 Google Workspace 企業管理員隔離測試帳號端對端實測**：尚未以真實 Google Workspace 企業測試租戶走完整條管理員建置與一般成員移交授權流程。
3. **Windows 與 Linux 實體桌面端有頭瀏覽器實測**：原生瀏覽器探測、本機迴路 CDP 啟動、子程序終止與暫存目錄安全清除（含真實 Linux `aarch64` `O_NOFOLLOW = 0x8000` 與 Windows 檔案釋放（file handle））尚未於實體 Windows／Linux 桌面主機實測。
4. **主人親測驗收與發版放行**：本功能尚未經過主人實機操作驗收，亦尚未核准 `v1.90.0` 發版。
