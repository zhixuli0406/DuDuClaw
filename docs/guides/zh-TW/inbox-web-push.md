# 收件匣裝置推播

企業版 Dashboard 可把管理員送給成員的收件匣通知推播到個人裝置。鎖定畫面只顯示「你有一則新通知」。點擊會打開原本的收件項目，網站用目前登入的帳號重新確認讀取權限。

## 在手機開啟

1. **iPhone 或 iPad**使用 iOS 或 iPadOS 16.4 以上版本。從 Safari 開啟 Dashboard，透過分享選單將網站加入主畫面，再從主畫面的 DuDuClaw 圖示開啟。**Android** 可直接在支援 Web Push 的瀏覽器開啟 HTTPS Dashboard，例如 Chrome。安裝為主畫面 App 可依個人需要選用。[WebKit](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/)
2. 登入後到「收件匣 → 裝置推播」，按「開啟這部裝置的推播」，再允許系統顯示通知。每部裝置獨立設定。設定完成後，新寫入且仍未處理的通知才會排送。[MDN PushManager](https://developer.mozilla.org/en-US/docs/Web/API/PushManager/subscribe)
3. 要取消時按「關閉這部裝置的推播」。同一網站範圍只綁定一個 Dashboard 登入。瀏覽器會在登入、登出或恢復登入時核對舊訂閱。同一範圍有其他帳號、已登出或尚未確認登入的視窗時，瀏覽器暫停顯示推播。換帳號時會清理舊訂閱，完成後新帳號才可啟用。如提示清理尚未完成，重新連線或重新開啟「裝置推播」會再試一次。

瀏覽器會把推播的登入歸屬和裝置資料分開儲存。登出或切換帳號時，Dashboard 會核對 Gateway 的撤銷回執與本機停用狀態。若看到「推播撤銷待完成」，請保持此頁開啟，重新連線後按「重試撤銷」。完成確認前，頁面會保持鎖定。已送達瀏覽器的提醒會在顯示及開啟前重新核對訂閱。清除網站資料後，請重新開啟這部裝置的推播。

若曾拒絕通知，從作業系統或瀏覽器的網站權限允許通知，再打開「裝置推播」。每位成員最多可同時登錄 10 部裝置。訂閱在啟用七天後或瀏覽器指定的較早時刻到期，到期後可再次開啟。

## 自架設定

1. 讓使用者以受信任憑證的 HTTPS 網址開啟 Dashboard。在 Gateway 的 `config.toml` 設定完整網址，例如 `[dashboard]` 下的 `public_url = "https://dashboard.example.com/team/"`，並讓 `[gateway] allowed_origins` 包含 `"https://dashboard.example.com"`，以支援登入與 WebSocket。若已設定反向代理前綴，請沿用該前綴轉送 Dashboard 頁面、`assets/`、`web-push.webmanifest`、`web-push-sw.js`、`api/` 和 WebSocket 路徑。變更公開網址後重啟 Gateway，使內嵌網站引用的前綴同步更新。
2. 在 Gateway home 建立只允許服務帳號讀取的 `web-push/`，將 NIST P-256 PEM 私鑰放在 `web-push/vapid.pem`。Unix 的目錄權限應為 `0700`，私鑰為 `0600`。Windows 的目錄要使用 Gateway 私有狀態的保護 DACL，私鑰只允許該服務帳號及平台信任的管理主體存取。以下命令應由 Unix Gateway 的服務帳號在首次設定時執行，並將路徑改成實際的 Gateway home。

   ```sh
   umask 077
   mkdir -m 700 /path/to/gateway-home/web-push
   openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 \
     -out /path/to/gateway-home/web-push/vapid.pem
   ```

3. 防火牆須允許 Gateway 直接透過 HTTPS 443 與瀏覽器的推播服務通訊。Apple 使用 `*.push.apple.com`，Chrome 使用 `fcm.googleapis.com`，支援的 Firefox 端點是 `updates.push.services.mozilla.com`。Gateway 只連線到通過驗證的公開位址，TLS 仍驗證原始服務名稱。相同服務來源、簽章金鑰與聯絡網址共用 VAPID JWT 90 分鐘，Gateway 重啟後也可接續使用。Safari 收到有效的新提醒時，Service Worker 會直接顯示通知。[Apple 開發者文件](https://developer.apple.com/documentation/usernotifications/sending-web-push-notifications-in-web-apps-and-browsers) · [RFC 8292 VAPID](https://www.rfc-editor.org/rfc/rfc8292)

金鑰只應留在 Gateway 主機的私有目錄或受控的加密備份。若要更換 `vapid.pem`，或直接編輯 `config.toml` 的公開網址，請先停止該安裝的 Gateway 並確認程序已退出，再替換檔案並重新啟動。直接覆寫檔案不會取得 Gateway 管理介面的設定鎖。重啟後，舊訂閱會失效，裝置須再次同意。供應商在停機前已受理的通知仍可能抵達。

啟用時若保留裝置的回應中斷，同一分頁會使用原申請編號重試，原保留的有效期不會延長。未啟用的保留在五分鐘後釋出額度。

## 查詢送出狀態

Gateway 在私有 `web-push/web-push.db` 保存裝置憑證、送出回執及短效 VAPID JWT。Windows 路徑為 `web-push/secure-db/web-push.db`。SQLite 使用復原日誌及 `secure_delete`，退訂會清除該裝置的端點與加密材料。資料庫並未加密，手動與排程備份及 CLI 匯出會排除這些私有檔案。以檔案系統工具製作額外備份時，也要排除此目錄，或使用受控的加密備份。從產品備份還原後，請在 Gateway 重新配置金鑰並由成員重新開啟推播。

管理員可用唯讀 SQLite 工具查詢 `web_push_receipts` 的狀態、嘗試次數及下一次送出時間。真機驗收只需保留供應商類別、HTTP 狀態及手機顯示證據。端點、JWT、裝置清理碼與加密材料須留在私有儲存中。

| 狀態 | 意義 |
| --- | --- |
| `queued` / `sending` | 已排程 / 已取得本次送出權 |
| `retry` | 等待重試，會再次核對裝置、帳號、來源與收件狀態 |
| `accepted` | 推播服務確認受理 |
| `canceled` / `expired` | 資格失效或超過 15 分鐘投遞期限 |
| `failed` | 推播服務拒絕，或可判定的重試已用完 |
| `unknown` | 外部送出結果不明，且目前已停止重試 |

供應商受理、手機顯示及成員已讀由不同系統記錄。Gateway 在解析推播服務網域之前確認授權，並在送出權寫入資料庫前再次確認帳號、裝置與收件狀態。已寫入送出權的請求可能正在傳輸，供應商已受理的通知仍可能在有效期限內抵達。送出結果不明時，Gateway 在期限內沿用原收件 ID、裝置和推播主題重試。瀏覽器會記下已顯示的通知 ID，重複到達只會顯示一次。
