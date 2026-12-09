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

API キーは各アカウント自身のものを使い、固定の公式エンドポイントだけに送信します。OAuth／サブスクリプションは CLI ヘルプまたは既存カタログを使います。検出した CLI ログインと環境キーは読み取り専用の `cli:<runtime>`、`env:<vendor>` として表示します。`[account_loading] inherit_host_credentials = false` はホストの認証情報による取得を無効にします。

`accounts.list` は `vendor`、`probe_models`、`models`、`probe` を返します。情報源は `account_api`、`cli_help`、`cli_probe`、`cli_catalog`、`cli_bundled`、`fallback`、`price_table` です。失敗時は以前のモデルの情報源と `fetched_at` を維持し、`attempted_at`、`error`、`http_status` に失敗した試行を記録します。以前の結果がなければ静的カタログまたは料金表を使います。401／403 は `error: "auth"` として記録し、認証状態やアカウントの利用可否を変更しません。

HTTP 取得は 10 秒、2 MiB、同時四アカウントまでに制限し、HTTP 200 の JSON だけを受け付けます。リダイレクトと環境プロキシは無効です。キーはヘッダーにのみ送り、URL には入れません。未対応のベンダーや `base_url` を持つアカウントには、この経路でリクエストを送りません。

`account_models.json` にはモデル情報、情報源、時刻、固定分類のエラーのみを保存します。一時ファイルからのリネームで置換し、Unix の権限は 0600 です。認証情報やエンドポイント URL は保存しません。既存のランタイムモデルキャッシュは独立して残ります。
