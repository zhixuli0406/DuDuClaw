# Google アカウント自動セットアップとステップカード案内（v1.90.0 で提供予定）

> `v1.90.0` で提供予定（リリース前仕様書・`v1.89.0` では利用不可） · [English](../87-google-auto-setup.md) · [繁體中文](../zh-TW/87-google-auto-setup.md)

> **状態：計画中のリリース前仕様書（`RM-247`）。基盤コンポーネントは独立ブランチで実装済みですが、既定デスクトップウィザード入口（`autoBuilderRuntime`）の接続と受入検証は未完了です。現在の `v1.89.0` リリースでは利用できません。**
>
> 現在のメインラインリリースは `v1.89.0` です。`RM-247` の基盤コンポーネント——4 つのネイティブ Tauri IPC コマンド（`google_headed_browser_*`）、`tauriHeadedLauncher`、`autoBuilderRuntime`、ゲートウェイのオンボーディング処理、エンタープライズ引き継ぎカード——は `v1.90.0` 向けの独立ブランチに実装済みですが、既定デスクトップ入口（`GoogleIntegrationPage` から `GoogleSetupWizard` を開く経路）にはまだ `autoBuilderRuntime` が注入されていません（既定では従来のブリッジを使い、未対応時はプレビュー表示となります）。これらの機能は `v1.89.0` では提供されておらず、正式提供は既定デスクトップ入口の接続、受入検証、および `v1.90.0` リリース案内に従います。

Google アカウント自動セットアップ（`RM-247`）は、顧客自身が所有する Google Cloud OAuth クライアントアプリと DuDuClaw の連携手順を大幅に簡素化します。既定デスクトップ入口の接続完了後は、デスクトップ版の隔離された有頭 Chromium 系ブラウザがプロジェクト選択、API 有効化、OAuth クライアント作成を代行し、Google サインイン、二要素認証（2FA）、OAuth 同意画面の確認、必要な課金・組織承認、および最終 OAuth 認可といった最小限の工程だけを本人が操作します。サーバー環境やヘッドレス環境では、同期されたステップカードと Zero-Exposure の `client_secret_*.json` ドロップゾーンを提供します。

現行 `v1.89.0` での Google 連携手順については、[Google セットアップ SOP](../../guides/ja-JP/google-setup.md)、[Google Workspace 連携](../../guides/ja-JP/google-workspace.md)、[エンタープライズ個人 Google 接続](../../guides/ja-JP/google-personal-connections.md)、および[個人版とエンタープライズ版の違い](../../guides/ja-JP/editions.md)を参照してください。

## 1. 文書ステータスと対象範囲

以下に記載するルート、RPC 名前空間、状態遷移、および Tauri IPC コマンドは、`v1.90.0` 向けに独立ブランチで基盤実装された `RM-247` 仕様（既定デスクトップウィザードの `autoBuilderRuntime` 注入は未完了）を説明するものであり、`v1.89.0` では有効になりません。

| 対象バージョン | ロードマップ ID | 予定スコープ | 現在の状態 |
|---|---|---|---|
| `v1.89.0` | 現行メインライン | 既存の手動 Google OAuth セットアップウィザード、エンタープライズ個人接続、Service Account 委任、Apps Script ブリッジ | リリース済み（`RM-247` 未収録） |
| `v1.90.0` | `RM-247`（WP1–WP4） | ゲートウェイ 8 ステップ状態管理（`google.onboarding.*`、`google.client.import_json`、`google.personal_accounts.*`）、3 種の `entryMode` エントリーカード、3 つの人手チェックポイント付き有頭ブラウザ自動構築、JSON ドロップゾーン、Fail-Closed エンタープライズ引き継ぎカード（既定 `GoogleIntegrationPage` -> `GoogleSetupWizard` の `autoBuilderRuntime` 接続は未完了） | 提供予定／リリース前仕様（`v1.89.0` 未収録） |
| `v1.90.0` | `RM-247`（WP5） | Tauri デスクトップ向けネイティブ有頭ブラウザ起動器（4 つの `google_headed_browser_*` IPC コマンド）、閉じた `BrowserFamily` 列挙型、`main` ウィンドウ限定 ACL、正規化 URL 許可リスト、Unix `O_NOFOLLOW` ダウンロード領域消去 | 提供予定／リリース前仕様（`v1.89.0` 未収録） |

## 2. 設計目標と有頭ブラウザによる最小限の人手介入フロー

### 2.1 導入モード、コールバック条件とデスクトップ接続状況

Google Workspace OAuth を手動で設定する場合、Google Cloud プロジェクトの作成・選択、8〜10 個の API 有効化、Google Auth Platform 同意画面の設定、コールバックリダイレクト URI の登録、そして `client_secret_*.json` の取り込みが必要です。`RM-247` は開発元サーバーや LLM 会話へ Google 認証情報を一切送らずに反復操作をローカルで自動化します。

- **導入モード 1 — `reuse_existing`（`preflight_reuse_check`）**：ブラウザを起動する前に、顧客ゲートウェイに有効な OAuth クライアントが保存済みかを確認します。既存アプリがある場合は重複してプロジェクトを作成せず、そのまま OAuth 認可や個人アカウント追加へ進めます。
- **導入モード 2 — `desktop_auto`（デスクトップ有頭ブラウザ自動セットアップ）**：DuDuClaw デスクトップアプリで `GoogleSetupWizard` に `autoBuilderRuntime` を注入すると、AI 社員の `computer_use_sessions`、Docker サンドボックス、LLM ビジョンループから物理的に分離された `user-headed-oauth-builder` 隔離ドメインで有頭 Chromium 系ブラウザを起動します。なお現在の実装ブランチでは `GoogleIntegrationPage` が `GoogleSetupWizard` を開く際に `autoBuilderRuntime` をまだ注入しておらず（既定では従来の `google-onboarding-bridge.ts` を使い、プローブ不可時はプレビュー表示）、既定デスクトップ入口の正式接続は未完了です。自動構築は作成直前に動的 GCP プロジェクト ID を確定し、コア 8 種（`gmail.googleapis.com`、`calendar-json.googleapis.com`、`sheets.googleapis.com`、`drive.googleapis.com`、`docs.googleapis.com`、`slides.googleapis.com`、`forms.googleapis.com`、`tasks.googleapis.com`、および任意の `chat.googleapis.com`・`meet.googleapis.com`）の API を有効化します。OAuth クライアント作成画面では安定したセレクタのため `hl=en` を強制し、AI-powered agent を選択して 3 本のコールバック URI（`/api/mcp/oauth/callback`、`/api/me/google/callback`、`/api/login/google/callback`）を自動登録します。
- **3 つの人手専用チェックポイント**：自動構築は `google_signin`（サインイン、2FA、課金または組織確認）、`oauth_consent`（Google Auth Platform ポリシーおよび対象確認）、`oauth_authorization`（認証情報取り込みと分離された最終 OAuth 認可。保存済み認証情報を接続済みと誤認しない）のみで停止し、操作を本人へ委ねます。
- **導入モード 3 — `external_stepper`（外部ステップカードと JSON ドロップゾーン）**：セルフホスト Web サーバーやヘッドレス環境、または自動構築がステップカードへ降格した場合（`degraded_to_step_cards`）や失敗後に手動切替した場合は、パラメータ付き Google Cloud Console リンクを並べるステップカードと `client_secret_*.json` ドロップゾーン（任意の JSON 貼り付け欄付き）を使用します。手動の `web` JSON 取り込みでは Home コールバック（`/api/mcp/oauth/callback`）が常に必須、メンバー用コールバック（`/api/me/google/callback`）はエンタープライズ版で必須、会社サインイン用コールバック（`/api/login/google/callback`）はエンタープライズ版かつ `public_url` 設定時に必須（その他は事前登録推奨）です。手動の `installed` JSON 取り込みは個人版かつ `public_url` が未設定または空白で設定エラーがなく、ループバック稼働、`allow_installed` 有効、ループバック用リダイレクト URI 含有の場合のみ許可されます。
- **副次的な非 OAuth エンタープライズ代替経路**：上記 3 種の OAuth `entryMode` とは別に、社内ポリシーにより対話型 OAuth クライアントを利用できない場合、管理者は副次選択肢から Service Account ドメイン全体委任または Apps Script ブリッジを選択できます。

### 2.2 エンドツーエンド構成と制御フロー

```mermaid
flowchart TB
    subgraph HUMAN["人間の操作者（3 つの人手チェックポイント）"]
        U["サインイン、2FA、OAuth 同意確認、最終認可"]
    end

    subgraph DESKTOP["DuDuClaw デスクトップアプリ（main ウィンドウ限定）"]
        UI["GoogleSetupWizard（autoBuilderRuntime 接続後）とステップカード"]
        SM["自動構築ステートマシン（Zero-Exposure キャプチャ）"]
        IPC["Tauri ネイティブ起動器（4 つの google_headed_browser_* IPC）"]
    end

    subgraph BROWSER["隔離有頭ブラウザ（user-headed-oauth-builder）"]
        CDP["ループバック限定 CDP（127.0.0.1 非特権ポート >= 1024）"]
        DIR["アトミック 0700 一時プロファイル・ダウンロード領域"]
    end

    subgraph GATEWAY["顧客所有の信頼済みゲートウェイ（/api/google/onboarding/*）"]
        API["管理者 REST・RPC ゲート（google.onboarding.*, google.client.import_json）"]
        STORE["暗号化認証情報ストアと 0600 状態ファイル"]
    end

    U -->|"対話型認証とポリシー同意"| BROWSER
    UI -->|"desktop_auto・external_stepper・reuse_existing を選択"| SM
    SM -->|"閉じた BrowserFamily 列挙型のみ送信"| IPC
    IPC -->|"Command::new 引数配列（シェル不使用）"| BROWSER
    SM -->|"ループバック ws://127.0.0.1 制御"| CDP
    DIR -->|"client_secret JSON 読取後にダウンロード領域を消去"| SM
    SM -->|"ループバック HTTP または顧客 HTTPS 取り込み（マスク要約返却）"| API
    UI -->|"外部 JSON ドロップゾーン経由で顧客ゲートウェイへ取り込み"| API
    API -->|"Zeroizing 検証と暗号化保存"| STORE
```

## 3. Zero-Exposure ゼロ露出セキュリティモデルと Tauri ネイティブ起動器の防御

### 3.1 Zero-Exposure 信頼境界と双方向シークレットマスキング

`RM-247` は 3 つの信頼境界——(a) 開発元サーバーおよび LLM 会話、(b) 顧客所有の信頼済みゲートウェイ、(c) 応答要約・永続状態・診断ログ——を明確に分離します。

- **開発元サーバー・LLM 履歴・ログ・状態ファイルへの厳格な非露出**：平文の OAuth `client_secret`（`GOCSPX-...` を含む）、リフレッシュ／アクセストークン（`1//...`）、`Authorization`（`Basic`・`Bearer` を含む）、`Proxy-Authorization`、`Cookie`、`Set-Cookie` ヘッダーは、開発元サーバーへ送信されず、フロントエンドログへ返却されず、LLM 会話履歴へ書き込まれず、`google-onboarding-state.json`（`0600`）へ保存されず、プロンプトでユーザーに秘密鍵の手動貼り付けを求めることも一切ありません。
- **顧客所有の信頼済みゲートウェイへの取り込みと UI 可視範囲**：取り込み時（`google.client.import_json`／`POST /api/google/onboarding/import-json`）には、TypeScript クライアントが `payload.clientSecret` を読み取って JSON 内の `client_secret` へシリアライズし、`json_content` として顧客自身の信頼済みゲートウェイ（ループバック HTTP または顧客ホスト HTTPS 経由）へ送信します。ゲートウェイは 64 KiB 上限を強制し、`auth_uri` と `token_uri` を公式 Google HTTPS へ固定、Service Account JSON を委任案内付きで拒否、`Zeroizing<String>` で保持します。失効状態が未確定でロック中の場合は、取り込みを拒否し、認証情報を保存しません。検証に合格した場合のみ暗号化して保存します。ゲートウェイ応答は `Cache-Control: no-store` 付きで公開 `client_id` 全文（Dropzone UI でも表示）と `client_secret_masked` を返し、フロントエンドが `client_secret_masked` から `secretLast4` を抽出します。また、ユーザーが `GoogleClientJsonDropzone` の任意貼り付け欄を明示的に開いた場合のみ、自身で貼り付けた生 JSON 文字列が入力欄に表示されます。
- **コンパイル時の視覚・生テキスト取得禁止**：有頭ブラウザ `BrowserDriver` の型定義では `screenshot`、`captureScreenshot`、`capturePageSnapshot`、`getOuterHtml`、`readDomText` を `never` に固定し、ワンタイム OAuth シークレットを誤って読み取る経路を排除します。
- **双方向マスキングとワイヤ検査**：TypeScript（`containsSensitiveWireData` および `redactLauncherText`）と Rust（`redact_sensitive_text`）の両方で機密キーを Fail-Closed 拒否し、エラー返却や診断出力の前に `GOCSPX-`、`Bearer`、`Authorization: Basic`、`Proxy-Authorization:`、複数組の `Cookie:`、`Set-Cookie:`、`1//` トークン、および JSON シークレット文字列を自動マスキングします。

### 3.2 閉じたブラウザ起動契約と 4 つの Tauri ネイティブ IPC コマンド

任意のローカル実行ファイル起動インジェクションを根絶するため、TypeScript と Rust の双方は任意の実行ファイルパス文字列を受け付けません。`preferred_browser_executable` と `browser_executable` はワイヤ契約から完全に削除・禁止されています。呼び出し側は閉じた `BrowserFamily` 列挙型（`chrome`、`chromium`、`edge`、`brave`、`arc`）のみ指定でき、Rust 起動器は OS 固有の標準インストール先からブラウザを解決し、`Command::new` に引数配列を直接渡してシェル不使用（`sh -c` や `cmd /C` 不使用）で起動します。

| Tauri IPC コマンド | 受け付ける入力契約 | 強制されるセキュリティゲート |
|---|---|---|
| `google_headed_browser_probe` | 空の JSON オブジェクト `{}` または `null`（`HeadedBrowserProbeRequest`） | `main` ウィンドウ限定 ACL（`window.label() == "main"`、`mascot` 除外）；`tauri::ipc::Request` による実行時 `deny_unknown_fields`；読み取り専用プローブで `supported`、`browser_family`、`platform`、`reason` を返し実行ファイルパスは露出しない |
| `google_headed_browser_launch` | `initial_url`、`isolation_domain`、`headless`、`enforce_dir_mode_0700`、`preferred_browser_family`（閉じた `BrowserFamily` 列挙型） | `main` ウィンドウ限定 ACL（`mascot` 除外）；実行時 `deny_unknown_fields`；`isolation_domain == "user-headed-oauth-builder"` と `headless == false` を強制；正規化 HTTPS 許可リスト（`console.cloud.google.com` または承認済み `accounts.google.com` パスのみ、非標準ポート・userinfo `@`・前後空白を拒否）；同時実行上限 `MAX_CONCURRENT_SESSIONS = 1`（`session_limit_reached`）；ループバック限定 CDP（`127.0.0.1`、ポート `>= 1024`、クエリ・フラグメント禁止） |
| `google_headed_browser_cdp_endpoint` | `session_id`（`HeadedBrowserCdpEndpointRequest`） | `main` ウィンドウ限定 ACL（`mascot` 除外）；実行時 `deny_unknown_fields`；厳密な `session_id` 照合（`..` を拒否）；有効なループバック `ws://127.0.0.1:<port>/devtools/...`（クエリ・フラグメント・認証情報なし）を検証 |
| `google_headed_browser_cleanup` | `session_id`、任意の `cleanup_mode`、任意の `reason`（`HeadedBrowserCleanupRequest`。TS 標準呼び出しは常に `cleanup_mode = "secure_wipe_and_remove"` を送信） | `main` ウィンドウ限定 ACL（`mascot` 除外）；実行時 `deny_unknown_fields`；Rust は非 `null` 値（`Some`。空文字列も照合対象となり拒否）が指定された場合に `cleanup_mode == "secure_wipe_and_remove"` を検証；子プロセスを終了し、`downloads/` 配下の非空通常ファイルを Unix `O_NOFOLLOW` と `dev`/`ino` 照合付きで 2 パス上書き＋`sync_all`（空ファイルは直接削除）、残りのルート・`profile/` は `remove_dir_all` で削除；`RunEvent::ExitRequested` と `Drop` にも接続 |

追加の起動器防御不変条件とクリーンアップ範囲：

- **最小権限ウィンドウ境界**：`src-tauri/capabilities/google-headed-browser.json` は 4 つの権限を `"windows": ["main"]` のみに限定し（`"mascot"` 除外）、Rust 側の `window.label() != "main"` チェックと二重の Fail-Closed を構成します。
- **厳格な実行時 IPC デシリアライズ**：全 4 コマンドが `tauri::ipc::Request` を直接検証し、`InvokeBody::Raw` バイナリペイロードや未知キー・パスキー・シークレットキーを `#[serde(deny_unknown_fields)]` で拒否します。
- **プラットフォーム正確な `O_NOFOLLOW`・`downloads/` 消去範囲と誠実な計上**：Unix シンボリックリンク防止フラグは ABI に厳密一致させます（macOS `0x0100`、Linux `x86_64`/`x86` `0x20000`、Linux `aarch64` `0x8000`—arm64 Linux で `O_DIRECT` にあたる `0x10000` ではない—、未列挙 Unix ターゲットは `compile_error!` で Fail-Closed）。アトミック `0700` ディレクトリ作成（`DirBuilderExt::mode(0o700)`）で umask の隙間を防ぎます。ステートマシンの `finally` ブロックで `driver.close()` を呼ぶ条件は `browserLaunched` が真の場合のみであり、主結果を上書きしません。一方、一時領域作成後のネイティブ起動失敗（CDP ポート確保やプロセス起動失敗）、CDP 接続失敗時の能動的な `cleanup` 呼び出し、および `RunEvent::ExitRequested`・`Drop` による回収は別途実行されます。2 パス上書き＋`sync_all` の対象は `downloads/` 配下の非空通常ファイル（0 バイト空ファイルは直接削除し `files_wiped` に計上）であり、残りのセッション領域（ブラウザ `profile/` を含む）は `remove_dir_all` で削除されます。したがって `files_wiped` はダウンロード領域の成功計数であり、単独でルート領域全体の 2 パス上書きを保証するものではありません。

### 3.3 自動セットアップとステップカードの状態ライフサイクル

```mermaid
stateDiagram-v2
    [*] --> PreflightReuse: "保存済み OAuth クライアントを確認"
    PreflightReuse --> AwaitOAuthAuth: "既存クライアントを再利用（ブラウザ未起動）"
    PreflightReuse --> LaunchHeadedBrowser: "閉じた BrowserFamily で新規構築を開始"
    LaunchHeadedBrowser --> AwaitGoogleSignin: "ループバック CDP と 0700 領域を準備完了"
    LaunchHeadedBrowser --> StepCardsFallback: "降格ハンドラ接続済みかつ明示的自動降格イベント（autoDegraded = true）受信時"
    LaunchHeadedBrowser --> Failed: "未変換の起動エラー（降格コールバック未接続または一般起動エラー）"
    AwaitGoogleSignin --> ProjectAndApis: "本人がサインインと 2FA を完了"
    AwaitGoogleSignin --> StepCardsFallback: "サインイン期限切れ時に自動降格"
    AwaitGoogleSignin --> SecureCleanup: "ユーザーがキャンセル"
    ProjectAndApis --> AwaitOAuthConsent: "プロジェクト ID 確定と API 有効化"
    ProjectAndApis --> StepCardsFallback: "上限超過または画面構造変更時に自動降格"
    ProjectAndApis --> Failed: "予期しないプロジェクト・API 失敗"
    AwaitOAuthConsent --> ZeroExposureCapture: "本人が OAuth 同意画面を承認"
    AwaitOAuthConsent --> StepCardsFallback: "同意期限切れ時に自動降格"
    AwaitOAuthConsent --> SecureCleanup: "ユーザーがキャンセル"
    ZeroExposureCapture --> AwaitOAuthAuth: "顧客ゲートウェイへ取り込み（マスク要約返却）後にダウンロード領域を消去"
    ZeroExposureCapture --> Failed: "DOWNLOAD_TIMEOUT 等の ZeroExposureError"
    AwaitOAuthAuth --> Completed: "実 OAuth 認可の検証完了"
    AwaitOAuthAuth --> StepCardsFallback: "認可期限切れ時に自動降格"
    AwaitOAuthAuth --> SecureCleanup: "ユーザーがキャンセル"
    Failed --> StepCardsFallback: "ユーザーが手動でステップカードへ切替"
    Failed --> SecureCleanup: "ブラウザ起動済みならクリーンアップ実行"
    StepCardsFallback --> SecureCleanup: "ブラウザ起動済みならクリーンアップ実行"
    Completed --> SecureCleanup: "ブラウザ起動済みならクリーンアップ実行（再利用時は不要）"
    SecureCleanup --> [*]: "クリーンアップ結果を確認（process_terminated・temp_dir_removed・files_wiped）"
```

`ZeroExposureCapture` から `Completed` へ直接遷移することは決してありません。認証情報の取り込みと実 OAuth 認可を分離することで、`credentials_stored_awaiting_oauth` を `connected` と誤報告しない設計です。自動降格（`StepCardsFallback`）は人手タイムアウトや上限超過など `autoDegraded == true` の条件に限られ、`DOWNLOAD_TIMEOUT` などの一般的な `ZeroExposureError` や未変換の起動エラーは `Failed` へ遷移しステップカードへの手動切替を提供します。ステートマシンの `finally` における `driver.close()` 呼び出しは `browserLaunched` が真の場合のみで主結果を上書きせず、ネイティブ起動失敗、CDP 接続失敗時の `cleanup`、および終了・`Drop` 回収は別途処理されます。

## 4. 個人版・エンタープライズ版のロール境界とプロジェクト帰属

### 4.1 エディション別権限マトリクスとエンタープライズ引き継ぎ

`RM-247` は個人版のセルフサービス設定とエンタープライズ版の管理者構築・メンバー安全引き継ぎを厳格に分離し、フロントエンドでは `useAuthStore` の権威ある認証状態に基づき Fail-Closed で判定します。

| エディション／ロール | 許可される操作 | 主な UI 入口とルート | 認証情報・引き継ぎ情報の可視範囲 | Fail-Closed 防御ルール |
|---|---|---|---|---|
| **個人版（オーナー）** | デスクトップ有頭自動セットアップ、外部ステップカード、JSON ドロップゾーン（`web` JSON、および `public_url` が未設定または空白で設定エラーがなく・ループバック稼働・`allow_installed` 有効・ループバック URI 含有時のみ `installed` JSON 対応）、複数アカウント管理（`google.personal_accounts.*`） | セットアップウィザードと個人アカウント切替 | 公開 `client_id` 全文とマスク済み `secretLast4`／`client_secret_masked` を表示；応答・ログに平文 `client_secret` は出力しない（任意貼り付け欄には本人入力分のみ表示） | `edition !== "enterprise"` のとき `GoogleEnterpriseHandoffCard` は `null` を返却；未知 RPC は拒否 |
| **エンタープライズ版（管理者）** | 企業共有の `web` OAuth クライアント作成・取り込み（`installed` JSON は Fail-Closed 拒否）、共有 GCP プロジェクト ID 確定、`google.personal_accounts.list`（`GET /api/google/onboarding/accounts`）によるエンタープライズ一覧参照、メンバー向け接続リンク共有、Google Chat 設定への引き継ぎ（`/manage/channels?channel=googlechat&projectId=...`） | 管理者ウィザード、エンタープライズ引き継ぎカード、`/manage/channels` | 公開 `client_id`、マスク済み `secretLast4`、確定プロジェクト ID、`https://console.cloud.google.com` に限定されたリンクを表示；平文シークレットは返却しない | 認証済み `user.role === "admin"` を必須化；`google.personal_accounts.list` はエンタープライズビューを返し、書き込み分岐（`connect_start`・`set_default`・`bind_agent`・`remove`）は `!is_personal`（`personal_edition_only`）で拒否 |
| **エンタープライズ版（一般メンバー／マネージャー）** | 会社が設定済みの OAuth クライアントに対して自身の Google アカウントを認可し、用途ごとの同意を確認 | 読み取り専用メンバー引き継ぎカード、`/me/connections`、および `/me/google/authorize` チケット確認フロー | 読み取り専用の接続手順と自身の接続状態のみ表示；管理者の GCP 認証情報、管理リンク、JSON 取り込み機能は**一切露出しない** | `isAdmin = user.role === "admin" && isAdminProp !== false`；`isAdmin={true}` を渡しても `employee`・`manager` を管理者に昇格させることはできません |
| **未ログイン（`user === null`）** | なし | ログイン画面のみ | エンタープライズ準備状況、プロジェクト ID、`/me/connections` カードを一切表示しない | `if (edition !== "enterprise" \|\| !user) return null`（未認証時の情報露出ゼロ） |

### 4.2 開発元と顧客管理 Google Cloud プロジェクトの責任境界

DuDuClaw ソフトウェアの開発元は **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** です。一方、`RM-247` を通じて作成または選択される Google Cloud プロジェクト、OAuth クライアントアプリ、同意画面、API クォータは、すべてユーザーまたは企業自身が所有する Google アカウントに帰属します。

- **共有ベンダー認証情報の排除**：**嘟嘟數位科技有限公司 / Dudu Technology Ltd.** は複数顧客で共有する OAuth クライアントシークレットを製品に組み込まず、顧客の Google リフレッシュトークンを開発元サーバー経由で中継することもありません。
- **顧客主権と影響範囲の分離**：IAM 権限、OAuth 公開範囲（内部／外部）、失効処理、監査ログはすべて顧客自身の Google Cloud Console で独立して管理できます。

## 5. よくある障害とトラブルシューティング

| 症状／診断コード | 主な原因 | 推奨される対処 |
|---|---|---|
| `browser_not_found` または `unsupported_platform` | OS の標準インストール先にサポート対象 Chromium 系ブラウザ（`chrome`、`chromium`、`edge`、`brave`、`arc`）が存在しない、またはヘッドレス Web サーバー上で稼働している。 | 対応デスクトップブラウザを導入して再プローブするか、`external_stepper`（外部ステップカードと `client_secret_*.json` ドロップゾーン）へ切り替えて取り込みます。 |
| `oauth_admin_policy_enforced`、`gcp_project_quota_exceeded`、または `gcp_project_inaccessible` | Google Workspace の組織ポリシーが未確認アプリや GCP プロジェクト作成を制限している、またはプロジェクト作成上限に達している。 | Google Workspace 管理者にアプリの信頼設定またはプロジェクト作成権限を依頼するか、承認済みの既存 GCP プロジェクト ID を指定、もしくは副次的な Service Account 委任経路を利用します。 |
| `gcp_page_timeout`、`gcp_account_mismatch`、または `DOWNLOAD_TIMEOUT` | Google サインインや 2FA 認証がタイムアウトした、想定外のアカウントでサインインした、または `client_secret_*.json` のダウンロードがタイムアウトした（`ZeroExposureError`）。 | 人手チェックポイントのタイムアウト（`autoDegraded == true`）はステップカード（`degraded_to_step_cards`）へ自動降格します。`DOWNLOAD_TIMEOUT` などの一般的な `ZeroExposureError` は `failed` に入り、手動でステップカードへ切り替えられます。`authuser` を確認し、保存済みプロジェクト ID があれば再利用してください。 |
| `oauth_access_denied`、`oauth_invalid_scope`、またはテストユーザー上限 | OAuth 同意画面が外部テストモードのままで利用者がテストユーザー未登録、または現在のエディション・公開設定に必要なリダイレクト URI が不足している。 | Google Auth Platform の対象画面にテストユーザーを追加し（Google Workspace では「内部」を推奨）、必須コールバック URI（Home `/api/mcp/oauth/callback`、エンタープライズ版 `/api/me/google/callback`、`public_url` 利用時 `/api/login/google/callback`）を確認して再認可します。 |
| 途中キャンセルまたは `session_limit_reached` | ユーザーが途中でキャンセルしたかウィンドウを閉じ、単一の有頭ブラウザ枠（`MAX_CONCURRENT_SESSIONS = 1`）が未解放のまま残っている。 | `google_headed_browser_cleanup`（TS は `secure_wipe_and_remove` を送信）、`RunEvent::ExitRequested`、`Drop` がブラウザ終了、`downloads/` 領域の消去、および `0700` ルート削除を行います。`process_terminated`・`temp_dir_removed`・`files_wiped` を確認してから再実行してください。 |

## 6. 検証状況と未検証項目の明示

検証証跡はコミットとブランチごとに厳密に区別されます。(a) WP5 R2（`feat/v190-rm247-wp5-tauri-launcher` 上の `d3da64395`）には、TypeScript 型検査（`tsc --noEmit`）、30 ファイル 374 件の Vitest テスト、フロントエンド本番ビルド、`check_spawn_inventory.py`、`gitleaks` の履歴記録があります。(b) WP5 R3（`17063972f`）のクロスベンダー盲検レビュー（`GO`）は 2 ファイルの静的差分とその差分 `gitleaks` 検査のみを対象としています（当該ツリーに本文書スクリプトは含まれません）。(c) 本独立文書ブランチ（`docs/v190-rm247-google-auto-setup-trilingual-docs`）は、ゼロ Cargo・ゼロ Node 規定のもと純 Python 契約検査と回帰テストで検証しています。

一方で、以下の項目は現時点で**未検証（Not Verified）**であり、`v1.90.0` リリース承認前に完了させる必要があります。

1. **`duduclaw-gateway` の対象を絞ったユニットテスト 3 組は未実行**：`duduclaw-gateway` の対象を絞ったユニットテスト 3 組（`google_onboarding`、`personal_accounts`、`model_tier::primitive_parity_tests`）は未実行であり、クラウド CI または単一スロット Cargo キュー解放後の補完検証待ちです。
2. **`src-tauri` の Cargo ビルドおよびユニットテストは未実行**：`src-tauri/` 配下の `cargo check --tests` および `google_headed_browser::tests` は本ゼロ Cargo 作業では未実行であり、単一スロット Cargo 検証待ちです。
3. **実 Google Workspace エンタープライズ管理者隔離テストアカウントでの E2E 実機検証は未実施**：実 Google Workspace テストテナントを用いた管理者セットアップおよびメンバー引き継ぎの一貫実機検証は未実施です。
4. **既定デスクトップウィザード入口の接続および Windows／Linux 実機デスクトップでの有頭ブラウザ検証は未完了**：既定の `GoogleIntegrationPage` -> `GoogleSetupWizard` 入口への `autoBuilderRuntime` 注入はまだ接続・E2E 検証されておらず、実機 Windows／Linux デスクトップでのネイティブブラウザ検出、ループバック CDP 起動、プロセス終了、`downloads/` 安全消去（実 Linux `aarch64` での `O_NOFOLLOW = 0x8000` および Windows ファイルハンドル解放を含む）も未検証です。
5. **オーナー実機受入テストおよびリリース承認は未完了**：プロダクトオーナーによる実機受入確認と `v1.90.0` リリース承認はまだ完了していません。
