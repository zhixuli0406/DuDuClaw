const $ = (id) => document.getElementById(id);

function show(text, ok) {
  $('msg').textContent = text;
  $('msg').style.color = ok ? '#059669' : '#e11d48';
}

async function ensureHostPermission(url) {
  try {
    const origin = new URL(url).origin + '/*';
    const granted = await chrome.permissions.contains({ origins: [origin] });
    if (granted) return true;
    return await chrome.permissions.request({ origins: [origin] });
  } catch {
    return false;
  }
}

async function isDuduClawGateway(url) {
  try {
    const res = await fetch(url + '/healthz', {
      signal: AbortSignal.timeout(750),
    });
    const body = await res.json();
    return body?.service === 'duduclaw-gateway';
  } catch {
    return false;
  }
}

$('loginBtn').addEventListener('click', async () => {
  const gateway = ($('gateway').value.trim() || 'http://127.0.0.1:18889').replace(/\/+$/, '');
  const email = $('email').value.trim();
  const password = $('password').value;
  if (!email || !password) { show('請填 Email 與密碼', false); return; }

  // Non-loopback gateways need a runtime host permission for the login fetch.
  const loopback = /^https?:\/\/(127\.0\.0\.1|localhost)(:\d+)?$/.test(gateway);
  if (!loopback && !(await ensureHostPermission(gateway))) {
    show('需要授權存取 ' + gateway + ' 才能登入', false);
    return;
  }

  show('登入中…', true);
  try {
    const identityKeys = ['gatewayUrl', 'sessionIdentity'];
    const previous = await chrome.storage.local.get(identityKeys);
    if (!(await isDuduClawGateway(gateway))) {
      show('拒絕傳送密碼：目標不是 DuDuClaw gateway', false);
      return;
    }
    const res = await fetch(gateway + '/api/login', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ email, password }),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok || !data.access_token) {
      show('登入失敗：' + (data.error || res.status), false);
      return;
    }
    const saved = await navigator.locks.request('duduclaw-chrome-config', async () => {
      const current = await chrome.storage.local.get(identityKeys);
      if (identityKeys.some((key) => current[key] !== previous[key])) return false;
      await chrome.storage.local.set({
        gatewayUrl: gateway,
        sessionIdentity: crypto.randomUUID(),
        accessToken: data.access_token,
        refreshToken: data.refresh_token || null,
        gatewayMigrationPending: false,
      });
      return true;
    });
    if (!saved) {
      show('\u767b\u5165\u8a2d\u5b9a\u5df2\u8b8a\u66f4\uff0c\u8acb\u91cd\u65b0\u767b\u5165', false);
      return;
    }
    $('password').value = '';
    show('登入成功，可以回側邊欄開始對話了', true);
  } catch (e) {
    show('連不上 gateway：' + e, false);
  }
});

(async function init() {
  const cfg = await chrome.storage.local.get(['gatewayUrl']);
  $('gateway').value = cfg.gatewayUrl || 'http://127.0.0.1:18889';
  $('extid').textContent = chrome.runtime.id;
  $('copyId').addEventListener('click', () => navigator.clipboard.writeText(chrome.runtime.id));
})();
