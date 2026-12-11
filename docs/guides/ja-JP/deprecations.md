# 非推奨と削除

<a id="owner-question-mcp-tool"></a>
## オーナーへの質問 MCP ツール

| 非推奨名 | 代替 | 非推奨開始 | 削除予定 |
|---|---|---|---|
| `goal_ask` | `ask_owner` | v1.88.0 | v1.90.0 |

`goal_ask` は v1.89.x まで既存の目標ラウンド条件に従って一覧表示・呼び出しでき、説明に `[deprecated → ask_owner]` が付きます。選択肢が 2～4 件なら `ask_owner` に転送し、0 番目を既定値にします。`ttl_secs` は分単位に切り上げてからゲートウェイの待機時間制限を適用します。0～1 件なら従来の処理を維持します。新しい呼び出しでは `ask_owner` を使用し、必須の `default_option` を明示してください。[MCP ツール](mcp-tools.md)を参照してください。

## 従来の従業員メモリファイル

`MEMORY.md` は legacy として扱います。対話型 agent runner と `claude_runner` の経路が引き続き注入し、チャネル、最小モード、タスクサンドボックスでは読み込みません。Agent File のエクスポートにも含めません。管理者が維持する利用者の紹介にはネイティブの `USER.md` を、学習した事実には既存のメモリツールを使用してください。既存ファイルの移動や削除は行わず、削除予定のバージョンもありません。


このページは、名前が変わった、または統合された公開名称について、すでに削除されたもの
と、まだ非推奨期間にあるものを一覧にしています。

**方針**: 非推奨の名称は **マイナーバージョン 2 つ分** 残り、その後に削除されます。
方針に変更はありません。v1.69.0 では、v1.66.0 で非推奨になった項目をすべて削除しました。
例外は [引き続き非推奨](#引き続き非推奨) と
[非推奨リストから外した名称](#非推奨リストから外した名称) に記載しています。

非推奨期間中の、各面での示し方:

| 面 | 示し方 | まだ使える？ |
|---|---|---|
| MCP ツール | `description` の先頭に `[deprecated → <新ツール> <パラメータ>]`、`tool_catalog` で `deprecated: true` | 使える。`tools/list` に残り呼び出しも可能。ツールを隠すと呼び出せなくなり、非推奨期間の目的に反するため |
| CLI サブコマンド | clap の `hide = true`。`--help` には出ないが解析される | 使える |
| `config.toml` の値 | 読み込み時にプロセスごとに `warn!` を 1 回、書き込み時は監査イベントも記録 | 使える。設定された動作が黙って置き換えられることはない |
| ダッシュボード | 新しい名称だけを提示する。保存済みの旧い値は「非推奨」ラベル付きで表示 | 使える |
| エージェントランタイム | 読み込み時にプロセスごとに `warn!` を 1 回。ダッシュボード経由の書き込みでは `runtime_provider_deprecated` の監査イベントも記録。ダッシュボードは提示をやめ、保存済みの値に「非推奨」ラベルを付ける | 使える。これまでどおり解析・実行される |

---

## 非推奨期間なしの変更（v1.84.0）

移行期間のない動作の変更です。名前の変更ではないため、引き続き受け付ける旧名はありません。

| 変更 | バージョン | 対応 |
|---|---|---|
| Grok や汎用 CLI エンジンを使う社員のバックグラウンド処理（重要な事実、要約、タイトル、会話の整理）は、Claude に自動で送られなくなりました。サービスを指定するまでスキップします | v1.84.0 | 社員ページで「バックグラウンド整理に使うサービス」（`agent.toml [runtime] utility_provider`）を選ぶか、`config.toml` に `[runtime] utility_provider` を書きます。該当する社員はシステムチェックに表示されます。[ダッシュボード設定の対応表](dashboard-settings.md#記憶の言語とバックグラウンド処理v1840)を参照してください。 |
| Grok、汎用 CLI エンジン、OpenAI 互換エンジンが実行時間の上限に達しても、設定した予備エンジンに切り替えなくなりました | v1.84.0 | 長い実行に時間が必要なら、社員の時間上限（`[runtime] timeout_secs`）を引き上げてください。[マルチランタイム](../../features/ja-JP/13-multi-runtime.md#予備エンジンが動くときv1840)を参照してください。 |

## 非推奨期間なしの変更（v1.74.0）

以下の変更は既存の呼び出し元を壊しますが、名前の変更ではなく抜け道を塞ぐものなので、2 バージョンの猶予期間はありません。

### サブスクリプションログイン RPC の `accept_subscription_risk`

独自の WebSocket／RPC クライアントは、次の呼び出しで `accept_subscription_risk: true`（JSON の真偽値）を送る必要があります。送らないと gateway はエラーコード `subscription_risk_not_accepted` で拒否します。

- `auth.cli_login.start`
- `accounts.setup_token_start`
- `type = "oauth"` の `accounts.add`
- 送信した `config.toml` が保存済みファイルにない `type = "oauth"` の `[[accounts]]` を追加する `config.raw.set`

利用者がサブスクリプションログインのリスク説明を読んだ後にだけ送ってください。API キーのアカウントとそれ以外の raw 編集は変わりません。ダッシュボードはチェック後にすでにこのフラグを送ります。運用者向けコマンド `duduclaw auth device --provider copilot` には `--accept-subscription-risk` が必要になりました。これを呼ぶスクリプトにはフラグを追加してください。

DuDuClaw OS の初回セットアップ（OOBE）も `auth.cli_login.start` を呼びます。v0.4.0 までの OS イメージはプラットフォーム v1.73.4 を内蔵しているため影響はありません。OS shell がフラグを送る変更は [DuDuClaw-OS #21](https://github.com/zhixuli0406/DuDuClaw-OS/pull/21) にあり、OS イメージがプラットフォーム v1.74.0 以降を内蔵する前に出荷する必要があります。

`config.raw.set` が同意を求めるのは新しいアカウント id が現れたときだけです。raw エディタで既存の `oauth` アカウントを編集しても（token の差し替えや `provider` の変更）、もう一度は聞かれません。詳細は[サブスクリプションログインのリスク開示](../../features/ja-JP/13-multi-runtime.md#サブスクリプションログインのリスク開示)を参照してください。

---

## v1.69.0 で削除したもの

### MCP ツール

8 つのツール名は宣言されなくなり、`tools/list` に出ません。呼び出すと、置き換え先の
呼び出し方を示すツールエラーが返ります。ツールの総数は 249 から 241 になりました。

| 削除されたもの | 代わりに使うもの |
|---|---|
| `shared_wiki_ls` | `wiki_ls`（`scope="shared"` を付ける） |
| `shared_wiki_read` | `wiki_read`（`scope="shared"` を付ける） |
| `shared_wiki_write` | `wiki_write`（`scope="shared"` を付ける） |
| `shared_wiki_search` | `wiki_search`（`scope="shared"` を付ける） |
| `shared_wiki_stats` | `wiki_stats`（`scope="shared"` を付ける） |
| `shared_wiki_lint` | `wiki_lint`（`scope="shared"` を付ける） |
| `schedule_task` | `tasks_create`（`schedule="<cron 式>"` を付ける） |
| `skill_bank_search` | `skill_search`（`source="bank"` を付ける） |

`shared_wiki_delete` と `wiki_share` はもともとエイリアスではありません。名前は
そのままで、影響を受けません。

**削除されたツール名を従業員がまだ使っている場合**: `agent.toml [capabilities]` の
ツール一覧、プロンプト、スキルに旧い名前が残っていることがあります。旧い名前の効果は
一覧ごとに異なります。

| 旧い名前を書いている場所 | アップグレード後の効果 |
|---|---|
| `allowed_tools` | この項目はどのツールにも一致しなくなる。旧い名前だけを許可リストに載せている従業員は、その能力を失う。新しい名前に置き換える |
| `denied_tools` | MCP のゲートは、対応する新しい呼び方（例: `scope="shared"` を付けた `wiki_write`）を引き続き拒否する。Claude CLI のフラグは一致しなくなるので、すべての場所で拒否するには新しい名前を書く |
| `approval_required_tools`、`irreversible_tools`、`maybe_irreversible_tools` | ゲートは対応する新しい呼び方に引き続き適用される。`scope="shared"` を付けない `wiki_write` は影響を受けない |
| `scoped_tools` | 対応する新しい呼び方には、引き続きタスク単位の付与が必要。付与は一覧に書かれた名前で申請され、記録される |
| `config.toml [provenance] sensitive_tools` | ゲートウェイは、この新しい名前を引き続き代わりに保護する |

`allowed_tools` 以外では、旧い名前は引き続き保護として働きますが、名前が古くなって
いるため、新しい名前に置き換えることを勧めます。`duduclaw doctor` には削除済みの
ツール名を探す検査があります。対象は、各従業員の `agent.toml [capabilities]` の一覧、
従業員ディレクトリ直下のプロンプトファイル（`SOUL.md`、`IDENTITY.md`、`CLAUDE.md`、
`AGENTS.md`、`GEMINI.md`、`CONTRACT.toml`）、`SKILLS/` と `wiki/` 以下の Markdown、
`config.toml` の `[provenance]` と `[[ccr.allowed_sources]]` です。スケジュール済み
タスクや自動化ルール内のプロンプト文、`evals/` と playbook のツールアサーション、
`.mcp.json`、共有ナレッジベースは検査の対象外です。

統合された 3 つの入口は、これまでと同じ動作です。

- **wiki**: `wiki_*` は `scope: "agent" | "shared"` を受け取り、既定は `agent` です。
  既存の `wiki_*` 呼び出しは変わりません。`.scope.toml` の名前空間ポリシー、
  `wiki_visible_to` の可視性、削除時の「作成者本人またはメインエージェントのみ」の
  ルールも変わっていません。
- **作業の作成**: `tasks_create` は `kind`（既定の `"task"`、または `"goal"`）と
  `schedule`（5 または 6 フィールドの cron 式は定期作業、`2026-10-01T09:00:00+08:00`
  のような RFC3339 時刻は 1 回限りの起動）を受け取ります。どちらの形式も結果を届ける
  ために `notify_channel` と `notify_chat_id` が必要で、欠けていると拒否されます。
  `kind="goal"` と `schedule` の併用も拒否されます。委任ポリシーの検査（部門と階層）は、
  この入口でどの分岐よりも先に 1 回だけ行われます。
  `goals_create`（Initiative、Project、Issue 階層のノード）と `create_task`（明示的な
  `steps` を持つ複数ステップの計画を TaskSpec ディスパッチャーに渡す）は用途の異なる
  ツールで、非推奨になったことはありません。
- **スキル検索**: `skill_search` は `source` を受け取ります。`"all"`（既定。ハブと学習
  済みスキルバンクを、スキル名で重複排除）、`"github"`、`"hub"`、`"bank"` です。学習
  済みスキルバンクは今もメモリ上の空のスタブなので、`source="bank"` は空であることを
  返します。

### CLI の旧い綴り

次の綴りは今も解析されますが、新しい綴りを示す 1 行を表示し、終了コード 2 で終了します。
何も実行されません。

| 削除されたもの | 代わりに使うもの |
|---|---|
| `duduclaw migrate-from <プラットフォーム>` | `duduclaw migrate from <プラットフォーム>` |
| `duduclaw audit …` | `duduclaw export audit …` |
| `duduclaw gdpr export <連絡先>` | `duduclaw export gdpr <連絡先>` |
| `duduclaw playbook export --agent <従業員>` | `duduclaw export playbook --agent <従業員>` |
| `duduclaw acp-server` | `duduclaw acp server` |
| `duduclaw expert install <ソース>` | `duduclaw pack install <ソース>` |

`duduclaw expert install` と `duduclaw pack install` は同じインストール処理を実行する
ので、インストールされる結果は変わりません。ダッシュボードのワンクリックインストール、
アップロードインストール、AI ドラフトのインストールは、`pack install` を呼ぶようになり
ました。`duduclaw gdpr erase` と `duduclaw playbook migrate-soul` は影響を受けません。

### `config.toml [dispatch] judge`

`evaluator_only` と `human_only`（およびエイリアスの `evaluator`、`human`）は削除
されました。有効な値は `mav`（既定）と `external` だけです。ダッシュボードと
`system.update_config` は、削除された値の書き込みを拒否します。

`config.toml` に旧い値が残っている場合、ゲートウェイは次のように扱います。

| 旧い値 | ゲートウェイの現在の動作 | 対応 |
|---|---|---|
| `evaluator_only` | 検収に `mav` を使う。以前より厳しくなり、判定の費用が増える。`[dispatch] two_stage_judge`（既定で有効）は引き続き安価な evaluator を先に走らせ、完了候補のときだけパネルの費用を払う | `judge = "mav"` に変更する |
| `human_only` | 機械による検収には戻らない。検収に回ったすべての作業が `needs_human` で止まり、一時停止の理由はシステムの問題として表示され、直し方が添えられる | `judge = "mav"` または `external` に変更する。人の確認が必要な従業員には、従業員ごとの `[capabilities] autonomy_level` と `approval_required_tools` を使う。止まった作業を進めるには、タスクで「完了にする」を押すか、設定を直してから「再試行」を押す（再試行はタスクを `pending` に戻し、保存済みの結果の要約と担当の取得を消し、任意のメモを次のラウンドへの指示として使う。ラウンドの数え方は続きから始まり、すでに書き出されたファイルは削除されない） |

どちらの値も、プロセスごとに警告を 1 回記録します。ゲートウェイのプロセスごと、
データディレクトリごとに 1 回、最初の作業が検収に入ったときに、監査イベント
`judge_mode_removed` を 1 件と Activity Feed の通知を 1 件書き込みます。ゲートウェイを
再起動すると、もう一度書き込みます。監査イベント `judge_mode_deprecated` は発生しなく
なりました。`duduclaw doctor` がこの状況を一覧表示します。`human_only` は、検収に回った
すべての作業が止まるため失敗として、`evaluator_only` は警告として表示されます。
`config.toml` を読めない、または解析できないときは、検査できなかったことを示す警告に
なります。

### アップグレード前の確認

1. エージェントのプロンプト、スキル、自動化から、削除された 8 つの MCP ツール名を
   grep し、各 `agent.toml [capabilities]` のツール一覧も確認する。
2. スクリプト、cron エントリ、systemd unit から、削除された 6 つの CLI の綴りを grep
   する。削除された綴りは、実行されずに終了コード 2 で終了するようになります。
3. `config.toml [dispatch] judge` が `evaluator_only` や `human_only` のままでないか確認
   する。
4. `duduclaw doctor` を実行する。残っている削除済みツール名と、削除された judge の値
   が一覧表示されます。

---

## 削除された CLI ランタイム

| ランタイム | 削除バージョン | 非推奨期間 | 運用者の対応 |
|---|---|---|---|
| Gemini CLI（`gemini`） | v1.75.0 | v1.67.0 から非推奨 | 対応するランタイムと互換モデルを明示的に選択 |
| Antigravity（`antigravity`、`agy`） | v1.77.1 | なし | 対応するランタイムと互換モデルを明示的に選択 |

社員の `[runtime] provider` と fallback、judge、`[team.roles]`、
`config.toml [runtime] utility_provider` が削除済みのランタイムを指定している場合、
実行を拒否し、別のランタイムとモデルの選択を求めます。他社への自動移行は行いません。
`gemini-*` モデル id は CLI ランタイムに対応しなくなります。ランタイムカタログ、
実行経路、ダッシュボードの選択肢、Docker イメージからも削除しました。

Gemini API プロバイダー（`generateContent`）、`GEMINI_API_KEY`、OpenAI 互換の
Gemini プリセットは引き続き利用できます。ローカルに残った CLI 設定ファイルや、
OS ユーザーの CLI 設定に追加された許可ルールは自動削除しません。必要に応じて
運用者が手動で清掃してください。

## 引き続き非推奨

### タスク入口の設定

| 旧名称 | 代替名 | 非推奨開始 | 削除予定 |
|---|---|---|---|
| `[dashboard] employee_tasks` | `[dashboard] task_entries` | v1.87.0 | v1.89.0 |

### スキル curator 設定

未使用期間によるスキルの stale 化、自動アーカイブ、curator の Wiki レポートは削除されました。未使用期間にかかわらず、スキルは引き続き読み込めます。

Linux と macOS では、単一 gateway ロックを持つプロセスが gateway 起動時に、アーカイブの記録があるすべてのスキルを自動で Active に戻します。復元ではシンボリックリンクをたどらず、既存のスキルを上書きしません。他のプラットフォームでは自動復元できないため、アーカイブを手動復元用に残します。同名のスキルがすでにある場合やファイルの移動に失敗した場合は復元をスキップし、アーカイブを残して gateway のログにスキル名を記録します。手動で復元するには、gateway を停止してからファイルを移動してください。会社共通のスキルは `<home>/skills-archive/global/<file>` から `<home>/skills/` へ、社員のスキルは `<home>/skills-archive/agent-<agent_id>/<file>` から `<home>/agents/<agent_id>/SKILLS/` へ移動します。

| 名称 | 互換動作 | 削除目標／対応 |
|---|---|---|
| `config.toml [skill_curator]` | 引き続き受け付けますが全設定を無視し、読み取り時にプロセスごとに一度警告します | このセクションを削除してください。自動アーカイブは有効にできません |

### 旧式の対話型 agent セッション

サブコマンドなしの `duduclaw agent` と `duduclaw agent run <name>` は、gateway
を経由しない旧式の対話型セッションを開始します。非推奨期間中も利用でき、stderr
に通知を表示します。対話操作には `duduclaw tui` を使用してください。`run` は解析
されますがヘルプには表示されません。他の `duduclaw agent` サブコマンドには影響
しません。v1.81.0 でも両方の形式は残っており、新しい削除バージョンは未定です。
stderr の通知には「v1.81.0 で削除予定」と表示されたままですが、この記述は古くなっています。

### パックの旧形式

パックの旧マニフェスト `expert.toml`、`team.toml`、業種パックのディレクトリ構成は非推奨
です。v1.69.0 でもこれらはすべて読み込まれ、削除されたものはありません。書き直された
有料テンプレートと一緒に、今後のバージョンで削除されます。バージョン番号は未定です。

**残している理由**: 新形式の `pack.toml` は、現時点では職務プリセット
（`kind = "preset"`）としてしかインストールできません。`duduclaw pack install` は
`pack.toml` のチームパックや業種パックを読み取れますが、その後ディレクトリをエキスパート
パックのインストーラーに渡します。このインストーラーは `expert.toml`（または Claude Code
プラグイン、単体の Agent Skill）だけを認識し、それ以外はすべて拒否します。インストーラー
が `pack.toml` のチームパックと業種パックをインストールできるようになるまで、旧形式は
外せません。現時点での書き方は [独自パックの作り方](build-your-own-pack.md) を参照して
ください。

| 現状 | 状態 |
|---|---|
| `expert.toml`（チームパックと業種パック） | そのまま使う。非推奨だが読み込まれる |
| `team.toml`、業種パックのディレクトリ | 非推奨。そのまま読み込まれる。ディスク上の移行は行わない |
| `pack.toml` で `kind = "preset"` | 職務プリセットの現行形式 |
| `pack.toml` で `kind = "team"` または `"template"` | 読み取りと確認（`pack inspect`）はできる。まだインストールはできない |

## 非推奨リストから外した名称

次の名称は、いったん非推奨と告知されましたが、現在は通常のサポート対象の動作です。

| 名称 | 状態 | 理由 |
|---|---|---|
| `duduclaw data-migrate` | `duduclaw migrate data` の隠しエイリアスとして維持 | 出荷済みの DuDuClaw OS イメージが、読み取り専用ルートファイルシステム上の起動 unit から `duduclaw data-migrate --run` を実行するため、この綴りは使えなければならない。新しいスクリプトでは `duduclaw migrate data` を使う |
| `duduclaw migrate` | サポート。`duduclaw migrate schema` と同じ | 引数なしの形はドキュメント化された動作 |
| `duduclaw export --out …` | サポート。`duduclaw export data --out …` と同じ | 引数なしの形はドキュメント化された動作 |
| `duduclaw acp` | サポート。`duduclaw acp client` と同じ | 引数なしの形はドキュメント化された動作 |
| `duduclaw expert list` | 維持 | インストール済みの記録を一覧表示するもので、`duduclaw pack list`（インストール済みのパックとインストール可能なもの）の表示内容とは異なる |
| `preset.toml` | 維持 | 職務プリセットの保存形式。`pack.toml` に `kind = "preset"` を付ける書き方は、もう一つの作成方法 |

`preset_bindings.toml`（どの従業員にどのプリセットを適用したか）は状態でありパック形式
ではないため、非推奨になったことはありません。作成側のコマンド `expert pack`、
`publish`、`export`、`convert-teams`、`hooks`、`remove` は `duduclaw expert` の下に
残ります。

## MFA

MFAフェーズ1では `/api/login` と `/api/otp/verify` に条件付き応答を追加します。未登録かつ非強制の場合は従来の `access_token`、`refresh_token`、`user` を維持します。登録済みなら `mfa_required`、`challenge_id` のみ、強制中の未登録なら `mfa_enrollment_required`、`enrollment_token` のみです。クライアントは `/api/mfa/verify` または `/api/mfa/enroll/*` を完了してからログイン成功と判断してください。既存端点は削除せず、Dashboardは次フェーズで対応します。

## v1.81.0 で削除

### 音声プロバイダー設定

`edge-tts` と `edge` の互換値は受け付けなくなりました。既存設定にどちらかが残っている場合、TTS は利用不可となり、プロセスごとに一度だけ警告します。代わりに `kokoro` を選択してください。`system.update_config` も削除済みの値を拒否します。

## v1.86.0 で削除

### MCP ツール

| 削除したもの | 代わりに使うもの |
|---|---|
| `skill_curator_status` | 読み込まれたスキルは `skill_list` で確認し、アーカイブの競合は手動で解消してください。 |
| `skill_pin` | ピン留めは不要です。Linux と macOS では、単一 gateway ロックを持つプロセスが gateway 起動時に、アーカイブの記録があるすべてのスキルを自動で Active に戻します。復元ではシンボリックリンクをたどらず、既存のスキルを上書きしません。他のプラットフォームでは自動復元できないため、アーカイブを手動復元用に残します。同名のスキルがすでにある場合やファイルの移動に失敗した場合は復元をスキップし、アーカイブを残して gateway のログにスキル名を記録します。手動で復元するには、gateway を停止してからファイルを移動してください。会社共通のスキルは `<home>/skills-archive/global/<file>` から `<home>/skills/` へ、社員のスキルは `<home>/skills-archive/agent-<agent_id>/<file>` から `<home>/agents/<agent_id>/SKILLS/` へ移動します。 |

## 外部 MCP の環境変数資格情報

旧版は `secret://` 参照を資格情報の文字列として送る可能性があるため、移行済みの社員をそのまま旧版で動かすことはできません。アップグレード前に `<home>` 全体をコピーし、旧版へ戻すときは Gateway を停止してそのコピーを復元してください。コピーがない場合は、旧版を起動する前に `.mcp.json` の参照を実際のキーへ置き換えてください。`<home>/backups/mcp-migrate/*.enc` を復号するコマンドはありません。これらのファイルは手動復旧用で、元の `.keyfile` がなければ読み取れません。

`.keyfile` を失うと資格情報ストアは読み取れず、`<home>/secrets/mcp` または `<home>/backups/mcp-migrate` に `.enc` ファイルが残っている間は新しいキーも作成されません。これらのファイルを `<home>` の外へ移動してから、サードパーティのキーを再入力してください。

<a id="rpc-methods"></a>

## RPC メソッド

[メンバー向け RPC 契約の草案](../../api/member-contract.md)では、1.85.0 から対象となるメンバー向けメソッド名と主要なレスポンス項目を公開しています。ネイティブ UI の候補一覧は公開済みで、総代理店が実際に使う一覧は確認待ちです。草案であっても、掲載済みのメソッドは互換性の約束の対象です。

掲載済みのメソッドや主要項目の名前変更・削除は、そのリリースの `CHANGELOG.md` の **Deprecated** セクションで告知し、代替手段、非推奨にしたバージョン、最も早い削除バージョンを明記します。旧メソッドは引き続き呼び出せるようにし、旧項目は代替手段と 2 つのマイナーバージョンの間併存させます。1.85 で非推奨にしたものは 1.86 まで残り、削除は早くても 1.87 からです。実際の削除は **Removed** で告知します。項目の追加は可能で、クライアントは未知の項目を無視してください。契約表やスナップショットを更新しても、この併存期間の代わりにはなりません。

既存のロール、紐付け、レコード所有者、プライバシー、エディション、機能のチェックはそのまま適用されます。契約自体は権限を付与しません。本人用 API キーについては契約の[本人用 API キー](../../api/member-contract.md#personal-member-api-keys-1850)の節を参照してください。掲載済みの名前や項目を変更するときは、契約メタデータ、互換性テスト、ドキュメント、非推奨記録を同じ変更で更新します。
