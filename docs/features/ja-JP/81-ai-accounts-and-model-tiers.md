# AI アカウントとモデル一覧

アカウントごとの一覧には、その認証情報で取得できたモデルを記録します。取得処理はローテーション、認証状態、月間費用を変更しません。

## 更新と取得の停止

起動時と 12 時間ごとに更新します。`accounts.add` または `accounts.update` の成功後は変更したアカウントだけを更新キューに入れます。管理者は `accounts.refresh_models { "account_id": "work" }` を呼び出せます。`account_id` を省略すると全アカウントが対象です。

既存の `[[accounts]]` に次を追加すると取得を停止します。

```toml
probe_models = false
```

省略時は有効です。`accounts.add` と `accounts.update` もこの真偽値を受け付けます。停止したアカウントには、そのベンダーの料金表モデルを使用します。読み込み済みの料金表上書きも反映されます。`[[accounts]]` 配列と `[account_budget] timezone` の形式は変わりません。

## 情報源とエラー

各アカウントの API キーは公式エンドポイント、または検証済みのサービス URL に送信します。OAuth／サブスクリプションは CLI ヘルプまたは既存カタログを使います。検出した CLI ログインと環境キーは読み取り専用の `cli:<runtime>`、`env:<vendor>` として表示します。`[account_loading] inherit_host_credentials = false` はホストの認証情報による取得を無効にします。

`accounts.list` は `vendor`、`probe_models`、`models`、`probe` を返します。情報源は `account_api`、`cli_help`、`cli_probe`、`cli_catalog`、`cli_bundled`、`fallback`、`price_table` です。失敗時は以前のモデルの情報源と `fetched_at` を維持し、`attempted_at`、`error`、`http_status` に失敗した試行を記録します。以前の結果がなければ静的カタログまたは料金表を使います。401／403 は `error: "auth"` として記録し、認証状態やアカウントの利用可否を変更しません。

HTTP 取得は 10 秒、2 MiB、同時四アカウントまでに制限し、HTTP 200 の JSON だけを受け付けます。リダイレクトと環境プロキシは無効です。キーはヘッダーにのみ送り、URL には入れません。未対応のベンダーには、この経路でリクエストを送りません。

`account_models.json` にはモデル情報、情報源、時刻、固定分類のエラーのみを保存します。一時ファイルからのリネームで置換し、Unix の権限は 0600 です。認証情報やエンドポイント URL は保存しません。既存のランタイムモデルキャッシュは独立して残ります。

## 自前・その他の互換サービス

管理者は `provider = "compat"`、空でない `label`（表示名）、`base_url` を指定して API キーのアカウントを追加できます。OpenAI、xAI、DeepSeek、MiniMax、Groq、Together、Mistral、OpenRouter、Qwen のプリセットもサービス URL を指定できます。OAuth や別のプロトコルではカスタム URL を使用できません。

公開サービスは HTTPS が必須です。ループバックとプライベート LAN は管理者の明示的な確認（`allow_private_network = true`）が必要です。この場合のみ HTTP を許可しますが、キーと内容は暗号化されません。リンクローカル、クラウドメタデータ、マルチキャスト、予約サービスアドレスは確認後も拒否します。URL に認証情報、クエリ、フラグメントは指定できません。保存時にも DNS を検証するため、その時点で名前解決が必要です。

```toml
[[accounts]]
id = "local-ai"
provider = "compat"
label = "社内推論サービス"
base_url = "http://127.0.0.1:8080/v1"
allow_private_network = true
api_key = "secret://env/OFFICE_AI_KEY"
```

モデル取得と OpenAI 互換ランタイムは同じ検証を使用します。毎回すべての DNS 応答を検証し、確認済み IP に接続を固定します。TLS は元のホスト名を検証します。リダイレクトと環境プロキシは無効です。モデル一覧、応答、ストリームはいずれも 1 回につき 2 MiB までです。キーは確認済みのオリジンにのみ送信します。`accounts.update` で `base_url` を変更する場合は `key` の再入力が必要です。監査には新旧のホスト名だけを記録します。

ランタイムは従業員の `preferred_provider` に一致する利用可能な管理アカウントを優先し、利用量と費用をそのアカウントに計上します。予算超過や認証情報の問題は環境キーで回避できません。公式エンドポイント専用の呼び出し元にはカスタム URL のキーを渡しません。ランタイムに `openai_compat`、プロバイダーに `compat`、モデルにサービス側のモデル ID を指定してください。隔離実行ワーカーの対応エンドポイントは従来どおりです。カスタム URL の認証情報はワーカーに渡しません。
