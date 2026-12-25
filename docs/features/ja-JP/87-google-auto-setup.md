# Google アカウント自動セットアップとステップカード案内（v1.90.0 で提供予定）

> `v1.90.0` で提供予定（リリース前仕様書・`v1.89.0` では利用不可） · [English](../87-google-auto-setup.md) · [繁體中文](../zh-TW/87-google-auto-setup.md)

> **状態：計画およびローカル実装済みのリリース前仕様書（`RM-247`）。現在の `v1.89.0` リリースでは利用できません。**
>
> 現在のメインラインリリースは `v1.89.0` です。本書で説明するローカル有頭ブラウザ自動セットアップ、ステップカードへのフォールバック、エンタープライズ引き継ぎカード、Tauri ネイティブ起動器は、`v1.90.0` 向けに計画された `RM-247` の仕様であり、`v1.89.0` では提供されていません。正式な提供開始時期と最終仕様は `v1.90.0` リリース案内および受入検証の結果に従います。

Google アカウント自動セットアップ（`RM-247`）は、顧客自身が所有する Google Cloud OAuth クライアントアプリと DuDuClaw の連携手順を大幅に簡素化します。デスクトップ版ではローカルで隔離された有頭 Chromium 系ブラウザがプロジェクト選択、API 有効化、OAuth クライアント作成を代行し、Google サインイン、二要素認証（2FA）、OAuth 同意画面の確認、必要な課金・組織承認といった最小限の工程だけを人間が直接操作します。サーバー環境やヘッドレス環境では、同期されたステップカードと Zero-Exposure の `client_secret_*.json` ドロップゾーンを提供します。

現行 `v1.89.0` での Google 連携手順については、[Google セットアップ SOP](../../guides/ja-JP/google-setup.md)、[Google Workspace 連携](../../guides/ja-JP/google-workspace.md)、[エンタープライズ個人 Google 接続](../../guides/ja-JP/google-personal-connections.md)、および[個人版とエンタープライズ版の違い](../../guides/ja-JP/editions.md)を参照してください。

## 1. 文書ステータスと対象範囲

以下に記載するルート、RPC 名前空間、状態遷移、および Tauri IPC コマンドは、ローカル実装とクロスベンダー盲検レビューを完了した `v1.90.0` 向け `RM-247` 仕様であり、`v1.89.0` では有効になりません。

| 対象バージョン | ロードマップ ID | 予定スコープ | 現在の状態 |
|---|---|---|---|
| `v1.89.0` | 現行メインライン | 既存の手動 Google OAuth セットアップウィザード、エンタープライズ個人接続、Service Account 委任、Apps Script ブリッジ | リリース済み（`RM-247` 未収録） |
| `v1.90.0` | `RM-247`（WP1–WP4） | ゲートウェイ 8 ステップ状態管理（`google.onboarding.*`、`google.client.import_json`、`google.personal_accounts.*`）、3 経路エントリーカード、3 つの人手チェックポイント付き有頭ブラウザ自動構築、Zero-Exposure JSON ドロップゾーン、Fail-Closed エンタープライズ引き継ぎカード | 提供予定／リリース前仕様（`v1.89.0` 未収録） |
| `v1.90.0` | `RM-247`（WP5） | Tauri デスクトップ向けネイティブ有頭ブラウザ起動器（4 つの `google_headed_browser_*` IPC コマンド）、閉じた `BrowserFamily` 列挙型、`main` ウィンドウ限定 ACL、正規化 URL 許可リスト、Unix `O_NOFOLLOW` 安全消去 | 提供予定／リリース前仕様（`v1.89.0` 未収録） |

## 2. 設計目標と有頭ブラウザによる最小限の人手介入フロー

### 2.1 3 つの導入経路と既存設定の再利用

Google Workspace OAuth を手動で設定する場合、Google Cloud プロジェクトの作成・選択、8〜10 個の API 有効化、Google Auth Platform 同意画面の設定、3 つの正確なリダイレクト URI 登録、そして `client_secret_*.json` の取り込みが必要です。`RM-247` は AI モデルや外部サーバーに Google 認証情報を一切触れさせずに手作業を最小化します。

- **事前再利用チェック（`preflight_reuse_check`）**：ブラウザを起動する前に、ゲートウェイに有効な OAuth クライアントが保存済みかを確認します。既存アプリがある場合は重複してプロジェクトを作成せず、そのまま OAuth 認可や個人アカウント追加へ進めます。
- **経路 1 — デスクトップ有頭ブラウザ自動セットアップ**：DuDuClaw デスクトップアプリでは、AI 社員の `computer_use_sessions`、Docker サンドボックス、LLM ビジョンループから物理的に分離された `user-headed-oauth-builder` 隔離ドメインで有頭 Chromium 系ブラウザを起動します。作成直前に動的 GCP プロジェクト ID を確定し、コア 8 種（`gmail.googleapis.com`、`calendar-json.googleapis.com`、`sheets.googleapis.com`、`drive.googleapis.com`、`docs.googleapis.com`、`slides.googleapis.com`、`forms.googleapis.com`、`tasks.googleapis.com`、および任意の `chat.googleapis.com`・`meet.googleapis.com`）の API を有効化します。OAuth クライアント作成画面では安定したセレクタのため `hl=en` を強制し、AI-powered agent を選択して必須 3 本のコールバック URI（`/api/mcp/oauth/callback`、`/api/me/google/callback`、`/api/login/google/callback`）を自動登録します。
- **3 つの人手専用チェックポイント**：自動構築は `google_signin`（サインイン、2FA、課金または組織確認）、`oauth_consent`（Google Auth Platform ポリシーおよび対象確認）、`oauth_authorization`（認証情報取り込みと分離された最終 OAuth 認可。保存済み認証情報を接続済みと誤認しない）のみで停止し、操作を人間へ委ねます。
- **経路 2 — 外部ステップカードと JSON ドロップゾーン**：セルフホスト Web サーバーやヘッドレス環境、または自動構築がステップカードへフォールバックした場合（`degraded_to_step_cards`）は、パラメータ付き Google Cloud Console リンクを並べるステップカードと Zero-Exposure の `client_secret_*.json` ドロップゾーンへ切り替わります。
- **経路 3 — エンタープライズ非 OAuth 経路**：社内ポリシーにより対話型 OAuth クライアントを利用できない場合でも、管理者はエントリーカードから Service Account ドメイン全体委任または Apps Script ブリッジを直接選択できます。

### 2.2 エンドツーエンド構成と制御フロー

```mermaid
flowchart TB
    subgraph HUMAN["人間の操作者（3 つの人手チェックポイント）"]
        U["サインイン、2FA、OAuth 同意確認、最終認可"]
    end

    subgraph DESKTOP["DuDuClaw デスクトップアプリ（main ウィンドウ限定）"]
        UI["GoogleSetupWizard とステップカードフォールバック"]
        SM["自動構築ステートマシン（Zero-Exposure キャプチャ）"]
        IPC["Tauri ネイティブ起動器（4 つの google_headed_browser_* IPC）"]
    end

    subgraph BROWSER["隔離有頭ブラウザ（user-headed-oauth-builder）"]
        CDP["ループバック限定 CDP（127.0.0.1 非特権ポート >= 1024）"]
        DIR["アトミック 0700 一時プロファイル・ダウンロード領域"]
    end

    subgraph GATEWAY["DuDuClaw ゲートウェイ（/api/google/onboarding/*）"]
        API["管理者 REST・RPC ゲート（google.onboarding.*, google.client.import_json）"]
        STORE["暗号化認証情報ストアと 0600 状態ファイル"]
    end

    U -->|"対話型認証とポリシー同意"| BROWSER
    UI -->|"自動構築またはステップカード選択"| SM
    SM -->|"閉じた BrowserFamily 列挙型のみ送信"| IPC
    IPC -->|"Command::new 引数配列（シェル不使用）"| BROWSER
    SM -->|"ループバック ws://127.0.0.1 制御"| CDP
    DIR -->|"client_secret JSON 読取後に安全消去"| SM
    SM -->|"HTTPS またはループバック取り込み（マスク応答）"| API
    UI -->|"外部 JSON ドロップゾーン経由の取り込み"| API
    API -->|"Zeroizing 検証と暗号化保存"| STORE
```

## 3. Zero-Exposure ゼロ露出セキュリティモデルと Tauri ネイティブ起動器の防御

### 3.1 Zero-Exposure 原則と双方向シークレットマスキング

`RM-247` はブラウザドライバ、フロントエンド、Tauri デスクトップシェル、Rust ゲートウェイ全体で厳格な Zero-Exposure 境界を強制します。

- **シークレットの厳格な非露出**：平文の OAuth `client_secret`（`GOCSPX-...` など）、リフレッシュ／アクセストークン（`1//...`）、`Authorization`（`Basic`・`Bearer` を含む）、`Proxy-Authorization`、`Cookie`、`Set-Cookie` ヘッダーは、フロントエンドログへ返却されず、LLM 会話履歴へ書き込まれず、`google-onboarding-state.json`（`0600`）へ保存されず、プロンプトでユーザーに秘密鍵の手動貼り付けを求めることも一切ありません。
- **コンパイル時の視覚・生テキスト取得禁止**：有頭ブラウザドライバの型定義では `screenshot`、`snapshot`、および生 DOM テキスト読み取りメソッドを `never` に固定し、ワンタイム OAuth シークレットを誤って取得する経路を排除します。
- **ゲートウェイ側のゼロ化検証と暗号化保存**：`google.client.import_json`（`POST /api/google/onboarding/import-json`）は 64 KiB のサイズ上限を強制し、`auth_uri` と `token_uri` を公式 Google HTTPS エンドポイントに固定します。Service Account JSON は委任手順への案内付きで拒否し、`client_secret` を `Zeroizing<String>` で保持、失効未確定ロック中は取り込みを拒否し、`Cache-Control: no-store` 付きでマスク済みメタデータ（`secretLast4`／`client_secret_masked`）のみ返却します。
- **双方向マスキングとワイヤ検査**：TypeScript（`containsSensitiveWireData` および `redactLauncherText`）と Rust（`redact_sensitive_text`）の両方で機密キーを Fail-Closed 拒否し、エラー返却や診断出力の前に `GOCSPX-`、`Bearer`、`Authorization: Basic`、`Proxy-Authorization:`、複数組の `Cookie:`、`Set-Cookie:`、`1//` トークン、および JSON シークレット文字列を自動マスキングします。

### 3.2 閉じたブラウザ起動契約と 4 つの Tauri ネイティブ IPC コマンド

任意のローカル実行ファイル起動インジェクションを根絶するため、TypeScript と Rust の双方は任意の実行ファイルパス文字列を受け付けません（`preferred_browser_executable` と `browser_executable` はワイヤ契約から完全に削除・禁止されています）。呼び出し側は閉じた `BrowserFamily` 列挙型（`chrome`、`chromium`、`edge`、`brave`、`arc`）のみ指定でき、Rust 起動器は OS 固有の標準インストール先からブラウザを解決し、`Command::new` に引数配列を直接渡してシェル不使用（`sh -c` や `cmd /C` 不使用）で起動します。

| Tauri IPC コマンド | 受け付ける入力契約 | 強制されるセキュリティゲート |
|---|---|---|
| `google_headed_browser_probe` | 空の JSON オブジェクト `{}` または `null`（`HeadedBrowserProbeRequest`） | `main` ウィンドウ限定 ACL（`mascot` 除外）；`tauri::ipc::Request` による実行時 `deny_unknown_fields`；読み取り専用プローブでブラウザ種別とプラットフォームのみ返し実行ファイルパスは露出しない |
| `google_headed_browser_launch` | `initial_url`、`isolation_domain`、`headless`、`enforce_dir_mode_0700`、`preferred_browser_family`（閉じた `BrowserFamily` 列挙型） | `main` ウィンドウ限定 ACL；実行時 `deny_unknown_fields`；`isolation_domain == "user-headed-oauth-builder"` と `headless == false` を必須化；正規化 HTTPS 許可リスト（`console.cloud.google.com` または承認済み `accounts.google.com` パスのみ、非標準ポート・userinfo `@`・前後空白を拒否）；同時実行上限 `MAX_CONCURRENT_SESSIONS = 1`；ループバック限定 CDP（`127.0.0.1`、ポート `>= 1024`、クエリ・フラグメント禁止） |
| `google_headed_browser_cdp_endpoint` | `session_id`（`HeadedBrowserCdpEndpointRequest`） | `main` ウィンドウ限定 ACL；実行時 `deny_unknown_fields`；厳密な `session_id` 照合（`..` を拒否）；有効なループバック `ws://127.0.0.1:<port>/devtools/...`（クエリ・フラグメント・認証情報なし）を検証 |
| `google_headed_browser_cleanup` | `session_id`、`cleanup_mode`、`reason`（`HeadedBrowserCleanupRequest`） | `main` ウィンドウ限定 ACL；実行時 `deny_unknown_fields`；`cleanup_mode == "secure_wipe_and_remove"` を要求；子プロセスを終了し、Unix `O_NOFOLLOW` と `dev`/`ino` 照合でシンボリックリンク攻撃を防ぎつつ乱数＋ゼロの 2 パス上書き後に削除；`RunEvent::ExitRequested` と `Drop` にも接続 |

追加の起動器防御不変条件：

- **最小権限ウィンドウ境界**：`src-tauri/capabilities/google-headed-browser.json` は 4 つの権限を `"windows": ["main"]` のみに限定し、Rust 側の `window.label() != "main"` チェックと二重の Fail-Closed を構成します。
- **厳格な実行時 IPC デシリアライズ**：全 4 コマンドが `tauri::ipc::Request` を直接検証し、`InvokeBody::Raw` バイナリペイロードや未知キー・パスキー・シークレットキーを `#[serde(deny_unknown_fields)]` で拒否します。
- **プラットフォーム正確な `O_NOFOLLOW` と誠実な消去計上**：Unix シンボリックリンク防止フラグは ABI に厳密一致させます（macOS `0x0100`、Linux `x86_64`/`x86` `0x20000`、Linux `aarch64` `0x8000`—arm64 Linux で `O_DIRECT` にあたる `0x10000` ではない—、未列挙 Unix ターゲットは `compile_error!` で Fail-Closed）。アトミック `0700` ディレクトリ作成（`DirBuilderExt::mode(0o700)`）で umask の隙間を防ぎ、`files_wiped` は 2 パス上書き・`sync_all`・削除がすべて成功した場合のみ加算します。

### 3.3 自動セットアップとステップカードの状態ライフサイクル

```mermaid
stateDiagram-v2
    [*] --> PreflightReuse: "保存済み OAuth クライアントを確認"
    PreflightReuse --> AwaitOAuthAuth: "既存クライアントを再利用"
    PreflightReuse --> LaunchHeadedBrowser: "閉じた BrowserFamily で新規構築を開始"
    LaunchHeadedBrowser --> AwaitGoogleSignin: "ループバック CDP と 0700 領域を準備完了"
    LaunchHeadedBrowser --> StepCardsFallback: "ブラウザ未導入または起動拒否"
    AwaitGoogleSignin --> ProjectAndApis: "人間がサインインと 2FA を完了"
    AwaitGoogleSignin --> StepCardsFallback: "サインイン期限切れまたはポリシー制限"
    AwaitGoogleSignin --> SecureCleanup: "ユーザーがキャンセル"
    ProjectAndApis --> AwaitOAuthConsent: "プロジェクト ID 確定と API 有効化"
    ProjectAndApis --> StepCardsFallback: "上限超過または画面構造変更"
    AwaitOAuthConsent --> ZeroExposureCapture: "人間が OAuth 同意画面を承認"
    AwaitOAuthConsent --> StepCardsFallback: "同意期限切れまたはポリシー制限"
    AwaitOAuthConsent --> SecureCleanup: "ユーザーがキャンセル"
    ZeroExposureCapture --> AwaitOAuthAuth: "マスク送信完了とローカル秘密消去"
    ZeroExposureCapture --> StepCardsFallback: "ダウンロード未検出または取り込み拒否"
    AwaitOAuthAuth --> Completed: "実 OAuth 認可の検証完了"
    AwaitOAuthAuth --> StepCardsFallback: "認可期限切れまたはアクセス拒否"
    AwaitOAuthAuth --> SecureCleanup: "ユーザーがキャンセル"
    StepCardsFallback --> SecureCleanup: "ブラウザ終了と一時領域の安全消去"
    Completed --> SecureCleanup: "有頭セッション終了と一時領域の安全消去"
    SecureCleanup --> [*]: "プロセス終了済みかつ一時領域削除済み"
```

`ZeroExposureCapture` から `Completed` へ直接遷移することは決してありません。認証情報の取り込みと実 OAuth 認可を分離することで、`credentials_stored_awaiting_oauth` を `connected` と誤報告しない設計です。キャンセル、フォールバック、完了のいずれの経路も必ず `SecureCleanup`（`google_headed_browser_cleanup` および終了・`Drop` フック）を通過します。

## 4. 個人版・エンタープライズ版のロール境界とプロジェクト帰属

### 4.1 エディション別権限マトリクスとエンタープライズ引き継ぎ

`RM-247` は個人版のセルフサービス設定とエンタープライズ版の管理者構築・メンバー安全引き継ぎを厳格に分離し、フロントエンドでは `useAuthStore` の権威ある認証状態に基づき Fail-Closed で判定します。

| エディション／ロール | 許可される操作 | 主な UI 入口とルート | 認証情報・引き継ぎ情報の可視範囲 | Fail-Closed 防御ルール |
|---|---|---|---|---|
| **個人版（オーナー）** | デスクトップ有頭自動セットアップ、外部ステップカード、Zero-Exposure JSON ドロップゾーン（`web`・`installed` 両対応）、複数アカウント管理（`google.personal_accounts.*`） | セットアップウィザードと個人アカウント切替 | マスク済み `client_id`・`secretLast4` のみ表示；平文 `client_secret` は UI・ログともに非表示 | `edition !== "enterprise"` のとき `GoogleEnterpriseHandoffCard` は `null` を返却；未知 RPC は拒否 |
| **エンタープライズ版（管理者）** | 企業共有の `web` OAuth クライアント作成・取り込み（`installed` JSON は Fail-Closed 拒否）、共有 GCP プロジェクト ID 確定、メンバー向け接続リンク共有、Google Chat 設定への引き継ぎ（`/manage/channels?channel=googlechat&projectId=...`） | 管理者ウィザード、エンタープライズ引き継ぎカード、`/manage/channels` | マスク済みクライアント情報、確定プロジェクト ID、`https://console.cloud.google.com` に限定されたリンクを表示；平文シークレットは返却しない | 認証済み `user.role === "admin"` を必須化；REST・RPC が管理者セッションを強制し `personal_accounts.*` を拒否 |
| **エンタープライズ版（一般メンバー／マネージャー）** | 会社が設定済みの OAuth クライアントに対して自身の Google アカウントを認可し、用途ごとの同意を確認 | 読み取り専用メンバー引き継ぎカードおよび `/me/connections`（`/google-authorization` チケット確認画面を含む） | 読み取り専用の接続手順と自身の接続状態のみ表示；管理者の GCP 認証情報、管理リンク、JSON 取り込み機能は**一切露出しない** | `isAdmin = user.role === "admin" && isAdminProp !== false`；`isAdmin={true}` を渡しても `employee`・`manager` への権限昇格は不可 |
| **未ログイン（`user === null`）** | なし | ログイン画面のみ | エンタープライズ準備状況、プロジェクト ID、`/me/connections` カードを一切表示しない | `if (edition !== "enterprise" \|\| !user) return null`（未認証時の情報露出ゼロ） |

### 4.2 開発元と顧客管理 Google Cloud プロジェクトの責任境界

DuDuClaw ソフトウェアの開発元は **嘟嘟數位科技有限公司 / Dudu Technology Ltd.** です。一方、`RM-247` を通じて作成または選択される Google Cloud プロジェクト、OAuth クライアントアプリ、同意画面、API クォータは、すべてユーザーまたは企業自身が所有する Google アカウントに帰属します。

- **共有ベンダー認証情報の排除**：**嘟嘟數位科技有限公司 / Dudu Technology Ltd.** は複数顧客で共有する OAuth クライアントシークレットを製品に組み込まず、顧客の Google リフレッシュトークンを開発元サーバー経由で中継することもありません。
- **顧客主権と影響範囲の分離**：IAM 権限、OAuth 公開範囲（内部／外部）、失効処理、監査ログはすべて顧客自身の Google Cloud Console で独立して管理できます。

## 5. よくある障害とトラブルシューティング

| 症状／診断コード | 主な原因 | 推奨される対処 |
|---|---|---|
| `browser_not_found` または `unsupported_platform` | OS の標準インストール先にサポート対象 Chromium 系ブラウザ（`chrome`、`chromium`、`edge`、`brave`、`arc`）が存在しない、またはヘッドレス Web サーバー上で稼働している。 | 対応デスクトップブラウザを導入して再プローブするか、外部ステップカードと Zero-Exposure `client_secret_*.json` ドロップゾーンへ切り替えて取り込みます。 |
| `oauth_admin_policy_enforced`、`gcp_project_quota_exceeded`、または `gcp_project_inaccessible` | Google Workspace の組織ポリシーが未確認アプリや GCP プロジェクト作成を制限している、またはプロジェクト作成上限に達している。 | Google Workspace 管理者にアプリの信頼設定またはプロジェクト作成権限を依頼するか、承認済みの既存 GCP プロジェクト ID を指定、もしくは Service Account 委任経路を利用します。 |
| `gcp_page_timeout` または `gcp_account_mismatch` | Google サインインや 2FA 認証がタイムアウトした、または想定外の Google アカウントでサインインした。 | 自動構築はステップカード（`degraded_to_step_cards`）へ安全にフォールバックし、`google_headed_browser_cleanup` を実行します。対象アカウント（`authuser`）を確認し、プロジェクトを作り直さず途中から再開します。 |
| `oauth_access_denied`、`oauth_invalid_scope`、またはテストユーザー上限 | OAuth 同意画面が外部テストモードのままで利用者がテストユーザー未登録、または必須 3 本のリダイレクト URI のいずれかが不足している。 | Google Auth Platform の対象画面にテストユーザーを追加し（Google Workspace では「内部」を推奨）、3 本のコールバック URI（`/api/mcp/oauth/callback`、`/api/me/google/callback`、`/api/login/google/callback`）登録を確認してから再認可します。 |
| 途中キャンセルまたは `MAX_CONCURRENT_SESSIONS` ビジー | ユーザーが途中でキャンセルしたかウィンドウを閉じ、直前の有頭セッション解放が完了していない。 | `google_headed_browser_cleanup`（`secure_wipe_and_remove`）、`RunEvent::ExitRequested`、`Drop` がブラウザ終了と `0700` 一時領域の 2 パス消去を行います。`process_terminated`・`temp_dir_removed`・`files_wiped` を確認してから再実行してください。 |

## 6. 検証状況と未検証項目の明示

`RM-247` 実装ブランチ（`feat/v190-rm247-wp5-tauri-launcher` @ `17063972f`）は、クロスベンダー盲検セキュリティレビュー（`GO`）、TypeScript 型検査（`tsc --noEmit`）、30 ファイル 374 件の Vitest テスト、フロントエンド本番ビルド、`check_spawn_inventory.py`、`gitleaks`、および本三語文書契約テストを通過しています。

一方で、以下の項目は現時点で**未検証（Not Verified）**であり、`v1.90.0` リリース承認前に完了させる必要があります。

1. **`duduclaw-gateway` の 3 組の定向ユニットテストと `src-tauri` Cargo 実行**：`duduclaw-gateway` の定向テスト 3 組（`google_onboarding`、`personal_accounts`、`model_tier::primitive_parity_tests`）および `src-tauri` の Cargo ビルド・テスト（`google_headed_browser::tests`）は、本ゼロ Cargo 文書作業では未実行であり、クラウド CI または単一スロット Cargo キュー解放後の補完検証待ちです。
2. **実 Google Workspace エンタープライズ管理者隔離テストアカウントでの E2E 実機検証**：実 Google Workspace テストテナントを用いた管理者セットアップおよびメンバー引き継ぎの一貫実機検証は未実施です。
3. **Windows および Linux 実機デスクトップでの有頭ブラウザ検証**：実機 Windows／Linux デスクトップにおけるネイティブブラウザ検出、ループバック CDP 起動、プロセス終了、一時領域安全消去（実 Linux `aarch64` での `O_NOFOLLOW = 0x8000` および Windows ファイルハンドル解放を含む）は未検証です。
4. **オーナー実機受入テストおよびリリース承認**：プロダクトオーナーによる実機確認と `v1.90.0` リリース承認はまだ完了していません。
