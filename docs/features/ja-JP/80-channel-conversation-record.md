# 本人のメッセージアプリの会話

会話履歴 RPC は、AI スタッフに直接バインドされた Viewer／Operator に、本人の検証済み Telegram、LINE、Slack、Google Chat の一対一会話を提供します。今回の変更はバックエンドの読み取り契約です。ダッシュボードの出典表示、継続ボタン、会話由来のメモリ画面は別途提供されます。

## 本人確認と表示期間

アカウントが有効で、パスワード変更待ちではなく、現在も対象スタッフへの権限が必要です。管理者による登録と本人による連携のいずれも、検証済みのチャットアカウントのみ対象です。保存された会話の起点は `channel` である必要があります。グループと Discord DM は個人に帰属しません。ID の形だけでは権限を得られません。

検証時刻以降のメッセージのみ返します。検証時刻のない古いバインドには作成時刻を使います。Google Chat はアカウントと検証済み DM スペースの遅い方を使い、有効なスレッドも対象です。SQL で期間を絞ってから件数制限を適用します。バインド前のメッセージが一つでもあれば保存済みタイトルを読み込まず、汎用のチャネル会話名を表示します。件数も可視期間のみです。

毎回バインドを読み直し、応答前にも確認します。読み取り中の解除、別人への移管、開始時刻の変更は `history authority changed; refresh` で拒否します。その後は現在の分類に従い、以前の本人会話は従来のマスク済み外部会話として閲覧できる場合があります。バインドを読み込めない場合に全文アクセスを許可することはありません。

## RPC 契約

- `chat.sessions.list`：本人チャネルは不透明な `session_id` と `channel`、`own_channel: true`、`read_only: true`、`continue_available: true`、`history_from`（RFC 3339）を返します。他の制限付き一覧行の `own_channel` と `continue_available` は `false` です。
- `chat.sessions.history`：`privacy_mode: "own_channel"`、`read_only: true`、`channel`、`history_from`、`continue_available: true` と、期間内のマスクされていない本文を返します。通知は `notice_kind` と表示テキストを保持します。継続フラグは資格を示し、継続 RPC と画面操作は別の変更です。
- 全文を返す前に毎回 `own_channel_history_viewed` を永続化します。閲覧者、スタッフ、チャネル、セッションダイジェストを記録し、本文は記録しません。監査失敗時は本文を拒否し、重複閲覧も省略しません。
- `chat.sessions.restore` は本人チャネルに `session not found` を返します。添付ダウンロード権限は追加しません。

## 設定と既存の境界

`[people] own_channel_history` はファイルまたはキーがない場合 `true` です。読み取り不能、不正な TOML、非 boolean 値では本人チャネルへの昇格を無効にします。`false` では従来のマスク済み外部表示を使い、保存済みメッセージは変えません。

メンバー API キーは本人チャネルを一覧表示・閲覧できません。上司のチーム閲覧は既存のマスクと期間を維持します。今回のバックエンド変更では Full モード、検索、実行履歴、エクスポートの権限は変わりません。[直接バインドの履歴保護](68-manager-team-history.md)と[アイデンティティ解決](25-identity-resolution.md)を参照してください。
