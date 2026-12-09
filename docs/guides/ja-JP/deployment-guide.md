# DuDuClaw デプロイガイド

公式 Linux CLI バイナリには **glibc ≥ 2.31** が必要です。Ubuntu 20.04+、Debian 11+、RHEL/Rocky Linux 9+ をサポートします。古いシステムでは Docker を使用してください。この基準は CLI/gateway（デスクトップ版の CLI sidecar を含む）に適用され、デスクトップ GUI には別途 WebKitGTK などのシステムライブラリが必要です。

> 更新日：2026-03-30 ｜ バージョン：v0.10.0

---

## macOS へのインストール

macOS では npm よりも `install.sh` を推奨します。署名済み Gateway App を固定の場所に配置できます。インストーラーは macOS 標準のツールに加え、リリース署名の検証に [minisign](https://jedisct1.github.io/minisign/) を使用します（`brew install minisign`、Debian/Ubuntu では `sudo apt install minisign`）。minisign がない場合は検証を省略せずに停止します。

```bash
curl -fsSL https://raw.githubusercontent.com/zhixuli0406/DuDuClaw/main/scripts/install.sh | bash
```

インストーラーは署名・公証済みの `.app.zip` をダウンロードし、固定のリリース公開鍵で minisign 署名と SHA-256 を検証し、展開前にアーカイブの内容を確認したうえで、App の Developer ID 署名・識別子・バージョン・エディションを確認してから `~/Applications/DuDuClaw Gateway.app` に配置します。CLI の `~/.duduclaw/bin/duduclaw` は `DuDuClaw Gateway.app/Contents/MacOS/duduclaw` へのシンボリックリンクです。`~/.duduclaw/bin` を `PATH` に追加してください。

`DUDUCLAW_APP_DIR` で App の配置先、`DUDUCLAW_HOME` で CLI のホームを変更できます。`.app.zip` のない旧リリースでは従来の tarball を使用します。npm の macOS プラットフォームパッケージにも App が含まれます。

## 1. ローカル開発

```bash
# Build
cargo build --release

# Run (starts gateway + channels + heartbeat + cron + dispatcher)
duduclaw run

# Access Dashboard
open http://localhost:18889
```

デフォルトポート：`18889`。`~/.duduclaw/config.toml` で設定します。

アップグレード時に、明示した `DUDUCLAW_PORT` や既存の `[gateway] port` は書き換えません。
旧デフォルトの `18789` を使用しているインストールは、管理者が変更するまでそのポートを
維持します。未設定の新規インストールだけが `18889` を使用します。

既存の Docker データボリュームでは、現在のポートマッピングとヘルスチェックを維持して
ください。移行する場合は、同じメンテナンス時間内に `[gateway] port`、Compose の
`ports` マッピング、ヘルスチェック URL をまとめて `18889` に変更し、新規インストール用
Compose テンプレートだけを置き換えないでください。

```toml
[gateway]
bind = "127.0.0.1"
port = 18889
```

### ヘルスチェック

```bash
curl http://localhost:18889/health
# {"status":"ok","version":"0.10.0","uptime_seconds":42,"agents_loaded":2,"channels_connected":["telegram","discord"]}

curl http://localhost:18889/health/ready  # 200 when agents loaded
curl http://localhost:18889/health/live   # 200 always (liveness probe)
```

---

## 2. Tailscale Funnel（LINE Webhook 向けに推奨）

LINE Messaging API の webhook には**公開 HTTPS URL** が必要です。Tailscale
Funnel を使えば、VPS も固定 IP もドメインも用意せずにこの URL を得られます。

### セットアップ

```bash
# 1. Install Tailscale
brew install tailscale       # macOS
curl -fsSL https://tailscale.com/install.sh | sh  # Linux

# 2. Authenticate
tailscale up

# 3. Enable HTTPS + Funnel
tailscale funnel 18889

# This gives you a URL like:
# https://your-machine.tail12345.ts.net/
```

### LINE の設定

1. [LINE Developers Console](https://developers.line.biz/) を開く
2. 対象の Messaging API チャネルを選択する
3. Webhook URL を `https://your-machine.tail12345.ts.net/webhook/line` に設定する
4. 「Use webhook」を有効にする
5. 「Verify」ボタンをクリックして検証する

### 常駐 Funnel

```bash
# Run as background service
tailscale funnel --bg 18889

# Or via systemd (Linux)
# Add to duduclaw.service After=tailscaled.service
```

---

## 3. ngrok（代替手段）

```bash
# 1. Install
brew install ngrok        # macOS
snap install ngrok        # Linux

# 2. Authenticate (free account)
ngrok config add-authtoken YOUR_TOKEN

# 3. Start tunnel
ngrok http 18889

# Copy the HTTPS URL (e.g., https://abc123.ngrok-free.app)
# Set as LINE Webhook URL: https://abc123.ngrok-free.app/webhook/line
```

**注意**：無料版 ngrok の URL は再起動のたびに変わります。固定したい場合は予約
ドメインを使って `ngrok http 18889 --domain=your-domain.ngrok-free.app` のよう
に実行してください。

---

## 4. Cloudflare Tunnel（長期安定運用向け）

本番運用に最適：無料で URL も安定しており、ポート転送も不要です。

```bash
# 1. Install cloudflared
brew install cloudflared  # macOS

# 2. Login
cloudflared tunnel login

# 3. Create tunnel
cloudflared tunnel create duduclaw

# 4. Configure (in ~/.cloudflared/config.yml)
cat > ~/.cloudflared/config.yml << 'EOF'
tunnel: YOUR_TUNNEL_ID
credentials-file: /Users/YOU/.cloudflared/YOUR_TUNNEL_ID.json

ingress:
  - hostname: duduclaw.yourdomain.com
    service: http://localhost:18889
  - service: http_status:404
EOF

# 5. Add DNS record
cloudflared tunnel route dns duduclaw duduclaw.yourdomain.com

# 6. Run
cloudflared tunnel run duduclaw
```

LINE Webhook を設定：`https://duduclaw.yourdomain.com/webhook/line`

---

## 5. リバースプロキシ（Caddy / Nginx）

### Caddy（自動 TLS）

```Caddyfile
duduclaw.yourdomain.com {
    reverse_proxy localhost:18889

    # WebSocket support (auto-detected by Caddy)
    # No extra config needed
}
```

```bash
caddy run --config Caddyfile
```

### Nginx

```nginx
server {
    listen 443 ssl;
    server_name duduclaw.yourdomain.com;

    ssl_certificate     /etc/letsencrypt/live/duduclaw.yourdomain.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/duduclaw.yourdomain.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:18889;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_read_timeout 86400;
    }
}
```

### WebSocket Origin 許可リスト（リバースプロキシ／tailnet 利用者は必読）

ダッシュボードのリアルタイム接続（WebSocket、WebChat）は、デフォルトでは
loopback（`localhost` / `127.0.0.1` / `[::1]`）からのブラウザ `Origin` しか
受け付けません。**リバースプロキシのドメイン**や **Tailscale/tailnet のアドレ
ス**からダッシュボードを開いた場合、HTTP ページ自体は正常に読み込まれますが、
WebSocket のアップグレードが 403 で拒否され、画面がずっとくるくる回り続けま
す。外部ドメインを許可リストに追加すれば解決します。

```toml
# ~/.duduclaw/config.toml
[gateway]
# host、host:port、または scheme 付きの完全な origin のいずれでも可（読み込み時に正規化されます）
allowed_origins = ["duduclaw.yourdomain.com", "box.your-tailnet.ts.net"]
```

または環境変数で指定することもできます（カンマ区切り。config.toml のリストと
は置き換えではなく**マージ**されます）。

```bash
DUDUCLAW_ALLOWED_ORIGINS="duduclaw.yourdomain.com,box.your-tailnet.ts.net"
```

- 組み込みの loopback 3 種は常に有効で、リストに書く必要はありません。リスト
  が空のときの挙動は旧バージョンと完全に同じです。
- 各エントリは host または host:port の**完全一致**で判定され、ワイルドカー
  ドには対応していません。ポートを省略したエントリは、その host の任意のポー
  トにマッチします。サフィックス攻撃（`duduclaw.yourdomain.com.evil.com`）は
  拒否されます。
- 起動時に有効な追加 origin を 1 行の info ログとして出力するので、トラブル
  シューティングに使えます。
- ダッシュボードの**設定 → システム → リモートアクセス URL**からも直接追
  加・削除でき、config.toml を手で編集する必要はありません。**保存すると即
  座に反映され、gateway の再起動は不要です**（環境変数から与えたエントリはそ
  のまま保持されます）。

### チャネルへのプッシュ通知に付くダッシュボードのディープリンク（`[dashboard] public_url`）

AI社員が LINE／Telegram／Slack などのチャネルで「ダッシュボードで対応してく
ださい」というメッセージをプッシュ通知する際、そのタスクや承認の詳細ページ
（トップページではなく）へ直接ジャンプできるリンクが添付されます。このリン
クは次のように組み立てられます。

1. まず `config.toml` の `[dashboard] public_url`（リバースプロキシや
   tailnet 経由で公開している外部ドメイン）を読み込みます。
2. 設定されていない場合は `http://localhost:<[gateway] port>` にフォール
   バックしますが、これはユーザーが gateway と同じマシン上にいる場合しか実
   際には開けません。
3. どちらも無ければリンクは付与されず、メッセージ本文はそのままです（空リ
   ンクが出ることはありません）。

リバースプロキシや tailnet 経由でダッシュボードを外部公開する場合は、
`public_url` を設定することをおすすめします。

```toml
# ~/.duduclaw/config.toml
[dashboard]
public_url = "https://duduclaw.yourdomain.com"
```

### Telegram 内の承認詳細カード（`[miniapp] enabled`、実験的機能、デフォルト無効）

`public_url` が **https** の場合、実験的な機能をもう一つ有効にできます。
Telegram の高リスク操作の承認カードに「🔎 詳細を見る」ボタンが追加され、チャ
ット内で完全な説明・シミュレーション結果・期限までのカウントダウンをその場
で展開できます。確認したらブラウザに切り替えることなく、その場で承認または
拒否できます。

```toml
# ~/.duduclaw/config.toml
[miniapp]
enabled = true
```

`public_url` が https でない場合、またはカードがグループに送信される場合
（Telegram の仕様上こうしたボタンは個人チャットにしか表示できません）は、こ
のボタンは付かず、カードは機能をオフにしている場合と全く同じになります。詳
細と安全性モデルについては
[docs/features/43-telegram-miniapp.md](../../features/ja-JP/43-telegram-miniapp.md)
を参照してください。

---

## 6. Docker Compose

> **→ 詳細版：** [docs/guides/docker.md](../docker.md) — 3 大 CLI 認証設定、ポートの詳細、ボリュームのバックアップ、watchtower、トラブルシューティングを含みます。

マウントする `~/.duduclaw` はコンテナ内の UID 1000 が所有し、グループやその他のユーザーが書き込めない必要があります。満たさない場合、gateway は使用を拒否します。Compose の起動前に設定してください：

```bash
mkdir -p ~/.duduclaw
sudo chown 1000:1000 ~/.duduclaw
sudo chmod 700 ~/.duduclaw
```

```bash
cd /path/to/DuDuClaw
docker compose up -d
```


```yaml
# docker-compose.yml
services:
  gateway:
    build:
      context: .
      dockerfile: container/Dockerfile.server
    ports:
      - "18889:18889"
    volumes:
      - ~/.duduclaw:/home/duduclaw/.duduclaw
    environment:
      - DUDUCLAW_HOME=/home/duduclaw/.duduclaw
    env_file:
      - .env
    restart: unless-stopped
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:18889/health"]
      interval: 30s
      timeout: 10s
      retries: 3
      start_period: 10s
```

`.env` ファイル：

```bash
# Required for channel bots (encrypted at rest via duduclaw onboard)
# ANTHROPIC_API_KEY=sk-ant-...  # Only if not using encrypted config
```

---

## 7. システムサービス（launchd / systemd）

```bash
# Install as system service (auto-detects OS)
duduclaw service install

# Management
duduclaw service start
duduclaw service stop
duduclaw service restart
duduclaw service status
duduclaw service logs --lines 50
duduclaw service uninstall
```

`install` / `uninstall` は**ユーザーレベル**の自動起動エントリを登録（また
は削除）します。sudo 権限は不要で、実行中の gateway に影響を与えることもあ
りません。変更は次回ログイン時に反映されます。同じ登録はダッシュボード（設
定 → 一般 → ログイン時に起動）からも切り替えられ、オンボーディングウィザー
ドの最終ステップでも同じオプションが提供されます。

### macOS（launchd）

`~/Library/LaunchAgents/com.duduclaw.gateway.plist` を作成します。

gateway の更新検証とファイル置換が成功すると、独立した一度だけ実行する
LaunchAgent が自動的に再登録・再起動します。helper は gateway の保存と接続終了を
最大 55 秒待ってからジョブをアンロードし、再登録します。インストール済みの
binary を使い、再登録処理の制限時間は 90 秒です。無限には再試行しません。
元のプロセスが 55 秒以内に終了しない場合は、強制アンロードせず停止します。
ログは `~/.duduclaw-update-relaunch/relaunch.log` に保存され、非公開の plist は
実行開始時に削除されます。終了した helper の登録は再実行されず、次の更新で置換されます。
自動再起動に失敗した場合や `duduclaw doctor` が launchd の終了コード 78 を報告した
場合は、`duduclaw service restart` で新しい binary を再登録してください。
この修正を含まない旧版からの最初の更新では、手動の再起動が必要な場合があります。新しい gateway が起動してから新方式が有効になります。

### Linux（systemd）

`~/.config/systemd/user/duduclaw.service` を作成し、`default.target.wants`
のシンボリックリンク経由で有効化します（`systemctl --user enable duduclaw`
と同等です）。

### Windows

`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 配下に `DuDuClaw` の値
を作成します。

---

## 8. 自動アップデート

gateway は 6 時間ごとに GitHub Releases を確認し、ダッシュボード（設定 →
アップデート）には手動の**確認／インストール**フローも用意されています。ど
ちらの経路も同じパイプラインを共有しています。

1. プラットフォームごとのアセット（`duduclaw-<platform>.tar.gz` / `.zip`）
   をダウンロードします。
2. SHA-256 のサイドカーファイルと minisign の Ed25519 署名
   （`<asset>.minisig`、公開鍵はバイナリに埋め込み済み）の両方を検証しま
   す。署名がない、または改ざんされたリリースは無条件で拒否され、回避手段
   はありません。
3. 新しいバイナリが実際に実行できるか（`duduclaw version`）を確認したうえ
   で、アトミックにその場で入れ替えます（バックアップ＋リネーム、失敗時は
   自動ロールバック）。
4. macOS の DuDuClaw 標準・旧 LaunchAgent では上記の独立した helper が再登録します。
   他のインストール方法では、これまでどおり終了処理後に同一プロセス内で再実行します
   （Unix では PID を維持）。デスクトップアプリのサイドカーは引き続きアプリが更新・再起動します。
3. 新しいバイナリが実行できるか（`duduclaw version`）を確認してから置き換えます。
   Unix ではインストール先と同じディレクトリに権限 `0755` の一時ファイルを排他的に作成し、
   同期後に一度のリネームで既存パスを置き換え、ディレクトリも同期します。事前にハードリンク
   または同期済みコピーで旧版を保存し、復元も一度のリネームで行います。Windows はバックアップ付き
   `ReplaceFileW`、続いて置換・書き込み完了待ちを指定した `MoveFileExW` を試します。
   実行中のファイルが両方を妨げる場合は旧版を退避してから新版を移動し、失敗が返ったら旧版を復元します。
   この二つの移動の間でクラッシュすると、インストール先が空になる可能性は残ります。
   復元はネイティブの置換だけを使い、妨げられた場合は復旧用コピーを保持して報告します。CLI の自己更新も同じ処理です。
   保護された Linux サービスとデスクトップ版は別のインストーラーを使います。
4. グレースフルシャットダウン後、**同一プロセス内で新しいバイナリを再実
   行**します。macOS/Linux では PID がそのまま維持されるため launchd/systemd
   の監視は継続し、監視されていないフォアグラウンド実行（npm wrapper、
   `duduclaw run`）も再起動されます。
5. 開いているダッシュボードのタブには再起動バナーが表示され、自動的にリ
   ロードされます。

無人アップデートを有効にするには：

```toml
# ~/.duduclaw/config.toml
[gateway]
auto_update = true   # default: false — dashboard notification only
```

あるいは `DUDUCLAW_AUTO_UPDATE=1`（環境変数が設定ファイルより優先されます）。

インストール方法別の注意点：

| インストール方法 | 挙動 |
|----------------|----------|
| Standalone／npm | その場で自己アップデートします（npm レジストリのメタデータは次回の `npm i -g duduclaw` まで古いままになりますが、無害です） |
| Homebrew（提供終了） | 自己アップデートを拒否します。この tap はすでに廃止され、新しいバージョンが配信されることはありません。npm かデスクトップアプリで再インストールしてください。 |
| ソースからのビルド（`cargo`/`target/`） | 自己アップデートは可能ですが、再ビルドすると上書きされます |

### トラブルシューティング：v1.79.2 以前から v1.79.3 へのダッシュボード更新が失敗する

macOS Apple Silicon 向けの初期 v1.79.3 実行ファイルは 210,561,920 bytes
（200.8 MiB）で、v1.79.2 以前の更新プログラムの展開上限 200 MiB
（209,715,200 bytes）を超えています。再試行しても失敗し、古いダッシュボードには
「更新失敗」だけが表示される場合があります。新しい版で上限を引き上げても、現在
動作中の古い更新プログラムには反映されません。今後のリリースではシンボルを削除し、
公開前にアーカイブ内の実行ファイルサイズを確認して互換性を維持します。

通常のスタンドアロン環境では、一度だけ実行ファイルを手動で交換してください。

1. [GitHub Releases](https://github.com/zhixuli0406/DuDuClaw/releases) から、
   対象バージョン・OS・CPU のアーカイブと同名の `.sha256`、`.minisig` を取得します。
   必要なら先に `minisign` をインストールしてください。macOS Apple Silicon の
   v1.79.3 の例です。

```sh
version=1.79.3
asset=duduclaw-darwin-arm64.tar.gz
stage=$(mktemp -d)
cd "$stage"
base="https://github.com/zhixuli0406/DuDuClaw/releases/download/v$version"
curl -fL "$base/$asset" -o "$asset"
curl -fL "$base/$asset.sha256" -o "$asset.sha256"
curl -fL "$base/$asset.minisig" -o "$asset.minisig"
shasum -a 256 -c "$asset.sha256" &&
  minisign -Vm "$asset" -x "$asset.minisig" \
    -P 'RWTh5pOpk0YmdBgm3VyB2bzxFtajNLXr7zFDhbcc75TgM8YfeV+NSzXh'
```

2. **両方の検証に成功した場合だけ**続行します。上記の鍵は更新プログラムにも埋め
   込まれた公式リリース公開鍵です。アーカイブと一緒に取得した未知の鍵に置き換えない
   でください。`tar -xzf "$asset" duduclaw` で展開し、`./duduclaw version` で
   バージョンを確認します。
3. 第 7 節の launchd plist または systemd unit でサービスが使用する実行ファイルの
   パスを確認し、シンボリックリンクを解決します。npm の `duduclaw` コマンドは
   JavaScript ラッパーの場合があり、ネイティブ実行ファイルで上書きしてはいけません。
   実際の実行ファイルを `<binary>.pre-upgrade` などにコピーして保存します。
4. サービスを停止して停止状態を確認します。macOS はインストール済み実行ファイルの
   `service stop`、Linux は `systemctl --user stop duduclaw` を使用します。
   フォアグラウンド実行なら元の端末で停止します。検証済みの `./duduclaw` を実際の
   実行ファイルのパスへコピーし、`chmod 755 <binary>` で実行権限を戻します。
   データディレクトリはそのまま残します。
5. 同じサービスを起動します。macOS は `<binary> service restart` で登録済み
   LaunchAgent を再読み込みし、Linux は `systemctl --user start duduclaw` を実行
   します。フォアグラウンドなら従来の起動コマンドを使います。サービス状態とダッシュ
   ボードのバージョンを確認します。起動に失敗した場合は停止して保存した実行ファイルを
   戻し、再起動してください。確認が終わるまでバックアップを残します。

Linux のアーカイブは `duduclaw-linux-x64.tar.gz` または
`duduclaw-linux-arm64.tar.gz` です。`shasum` がなければ `sha256sum -c` を使います。
この手順は通常のインストール向けです。デスクトップアプリはアプリの更新機能を、
保護された Linux サービスは[専用のアップグレード手順](linux-protected-service.md)を
使用してください。


---

## 9. Prometheus + Grafana モニタリング

### Prometheus のスクレイプ設定

```yaml
# prometheus.yml
scrape_configs:
  - job_name: 'duduclaw'
    static_configs:
      - targets: ['localhost:18889']
    metrics_path: '/metrics'
    scrape_interval: 30s
```

### 利用可能なメトリクス（v0.12.0+）

| メトリクス | 種類 | 説明 |
|--------|------|-------------|
| `duduclaw_failover_total` | Counter | プロバイダーフェイルオーバーの発生回数 |
| `duduclaw_goal_loop_bail_pattern_total` | Counter | goal loop の早期切り上げ表現、パターン別 |
| `duduclaw_tick_events_total` / `_dropped_total` | Counter | 常駐センシングの観測数と破棄数、ソース別 |
| `duduclaw_prompt_compression_runs_total` | Counter | プロンプト圧縮ステージの実行回数、ステージ別 |
| `duduclaw_relay_frames_total` | Counter | relay WebSocket フレーム、チャネルと結果別 |

> **2026-09に削除。** `duduclaw_requests_total`、`duduclaw_tokens_total`、
> `duduclaw_request_duration_seconds`、`duduclaw_active_sessions`、
> `duduclaw_channel_connected`、`duduclaw_budget_remaining_cents` の6系列は
> スクレイプのたびに描画されていましたが、本番コードから一度もインクリメント
> されていませんでした——これらの上に作ったGrafanaパネルはアイドルではなく
> 恒久的なゼロを表示します。飾りとして残すのではなく削除しました。リクエスト
> 単位のトークンとコストはcost telemetryのSQLite（`cost_summary` /
> `cost_agents` / `cost_recent` MCPツールとダッシュボードのコストページ）に、
> チャネル接続状態はダッシュボードのチャネルページにあります。`pty_pool_*`と
> `worker_*`の2系列は同じリリースでPTYプールとともに削除されました。

### Grafana ダッシュボード

以下の JSON を Grafana にインポートします（Dashboards > Import）：

```json
{
  "dashboard": {
    "title": "DuDuClaw",
    "panels": [
      {"title": "Failovers/min", "type": "stat", "targets": [{"expr": "rate(duduclaw_failover_total[5m])*60"}]},
      {"title": "Sensing events", "type": "timeseries", "targets": [{"expr": "rate(duduclaw_tick_events_total[5m])*60"}]},
      {"title": "Sensing drops", "type": "timeseries", "targets": [{"expr": "rate(duduclaw_tick_dropped_total[5m])*60"}]},
      {"title": "Relay frames", "type": "table", "targets": [{"expr": "duduclaw_relay_frames_total"}]}
    ]
  }
}
```

### モニタリングのクイックスタート

```bash
# docker-compose with monitoring
docker compose -f docker-compose.yml -f docker-compose.monitoring.yml up -d
```

---

## 10. 企業 LAN 環境へのデプロイ（社員のデスクトップ → 会社の gateway）

よくある企業構成は、共有サーバー上で 1 台の gateway を稼働させ、各社員の
**デスクトップアプリ**をオフィスネットワーク経由でそこに接続させるというも
のです。デスクトップアプリには**Gateway picker**（ログイン前に表示）が組み
込まれており、mDNS 経由で LAN 上の gateway を自動的に見つけるため、社員が
IP アドレスを手入力する必要はありません。

### サーバー側：LAN 上でアドバタイズする

gateway は mDNS/DNS-SD 経由で `_duduclaw._tcp.local.` として自身をアドバタ
イズします。アドバタイズ機能は**デフォルトで無効**（オプトイン）です。意図
的に「オフィス gateway」としてマークした gateway だけが LAN 上に現れるた
め、社員のデスクトップや偶発的に立ち上がったインスタンスが誤って発見可能な
gateway になることはありません。共有サーバー側では、この機能を有効にした
うえで LAN インターフェースにバインドしてください（loopback ではなく）。

```toml
# ~/.duduclaw/config.toml on the gateway server
[gateway]
bind = "0.0.0.0"        # reachable on the LAN (default 127.0.0.1 = local only)
port = 18889

[general]
name = "Office Gateway"  # shown as the instance name in the desktop picker

[server]
mdns_advertise = true    # default FALSE; set true to broadcast on the LAN
tls = false              # set true when the gateway is fronted by HTTPS (below)
```

ファイルを編集する代わりに、ダッシュボードの**設定 → システム → サーバー**
（管理者限定）からこれらを切り替えることもできます。表示名、バインドする
インターフェース、mDNS のスイッチはすべてそこから編集できます（バインド／
ブロードキャストの変更には gateway の再起動が必要である旨が表示されます）。

- `mdns_advertise = false`（デフォルト）の場合、gateway は一切ブロードキャ
  ストせず、社員は picker で `host:port` を手入力して接続することになりま
  す。
- 環境変数 `DUDUCLAW_MDNS_ADVERTISE=0|1` は設定ファイルより優先されます。
  デスクトップアプリに同梱された sidecar 自体が `=0` を設定するため、
  `config.toml` の内容にかかわらず、デスクトップアプリを実行しているノー
  ト PC がネットワーク上にアドバタイズされることはありません。
- アドバタイズ内容の TXT レコードには gateway の**バージョン**、**表示
  名**、**`tls` フラグ**のみが含まれ、資格情報や機密情報がブロードキャス
  トされることはありません。
- アドバタイズはベストエフォートです。mDNS の登録に失敗した場合（ネット
  ワークがロックダウンされている、マルチキャスト非対応など）、gateway は
  警告をログに記録したうえで通常どおりサービスを提供します。
- gateway がグレースフルシャットダウンする際にはアドバタイズを取り下げま
  す（mDNS goodbye）。これにより、社員がすでに落ちている gateway をいつま
  でも見続けることはありません。

### HTTPS に関する推奨事項

mDNS ディスカバリーで得られるのは素の `http://<ip>:<port>` エンドポイント
で、**信頼できる内部ネットワーク**であればそれで問題ありません。信頼できな
いセグメントをまたぐ場合（あるいはデフォルトの強化策として）は、gateway の
手前に TLS を終端するリバースプロキシを置き（第 5 節の Caddy/Nginx を参
照）、`[server] tls = true` を設定して picker がエンドポイントを HTTPS と
して表示するようにしてください。社員は HTTPS プロキシのホスト名を手入力す
ることもできます。プロキシのホスト名を `[gateway] allowed_origins`（第 5
節の WebSocket Origin 許可リストを参照）に追加するのを忘れないでくださ
い。追加しないとダッシュボードの WS アップグレードが拒否されます。

### 社員側：デスクトップの Gateway picker

デスクトップアプリは起動時に**自動的に** gateway を選んで、確認なしで接続
します。判断できない場合にのみ picker にフォールバックします。

1. gateway を**記憶していて**、その gateway の `/healthz` が応答する場合
   は、そのまま即座に接続します（picker もカウントダウンも表示されませ
   ん）。
2. それ以外の場合は LAN をスキャンします。ちょうど**1 台**見つかればそれ
   に接続して短いトーストを表示し、**複数台**見つかれば picker のリスト
   を表示し、**1 台も**見つからなければローカル内蔵の gateway を起動して
   接続します。
3. 記憶していた gateway に接続できない場合は picker にフォールバックし、
   社員が自分で選べるようにします。

picker 自体は 3 通りの接続方法を提供します。

1. **本機 / Local**：アプリに内蔵された gateway（単独利用向け）。
2. **區網偵測 / On your network**：mDNS で発見された gateway。再スキャン
   ボタン付きで、各行に名前・`host:port`・バージョンが表示されます。
3. **手動輸入 / Manual**：`192.168.1.10:18889` や `https://gw.company.com`
   を入力します。接続前にそのアドレスが `/healthz` で検証され、無効なア
   ドレスの場合はエラーが表示されて画面遷移**しません**。

後で gateway を切り替えたい場合は、アプリのトレイメニューにある**切換
Gateway / Switch Gateway**を使うと picker が再度開きます。リモートの
gateway を選ぶとローカルの sidecar は解放されます（競合するローカルインス
タンスが残ることはありません）。受け付けられるのは `http`/`https` アドレ
スのみです（fail-closed、検証に失敗すれば必ず拒否されます）。

> ディスカバリー機能がアドバタイズするのは*表示名*だけであり、認証の境界
> ではありません。ログインと認可は常に接続先の gateway 側で強制されるた
> め、なりすましのアドバタイズがあったとしても、誤解を招く名前が表示され
> る程度で、認証を回避することはできません。

---

## クイックリファレンス

| 方法 | URL | 用途 |
|--------|-----|----------|
| ローカルのみ | `http://localhost:18889` | 開発 |
| 企業 LAN | mDNS 自動検出（デスクトップ picker） | 社員 → 会社の gateway |
| Tailscale | `https://xxx.ts.net` | 自宅サーバー、LINE webhook |
| ngrok | `https://xxx.ngrok-free.app` | 簡易デモ |
| Cloudflare | `https://duduclaw.yourdomain.com` | 本番運用 |
| Docker | `docker compose up -d` | サーバーデプロイ |
| Service | `duduclaw service install` | 起動時に自動実行 |

## 自前・その他の互換サービス

管理者のアカウント画面から自前の推論サービスを追加します。URL、LAN の確認、API キーについては[互換サービスの設定](../../features/ja-JP/81-ai-accounts-and-model-tiers.md#自前その他の互換サービス)を参照してください。
