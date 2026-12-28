// DuDuClaw Stream Deck plugin — physical HITL.
//
// Safety posture: a hardware "approve" button must never be a blind approve.
// The key's LCD title always shows the pending item's summary (truncated),
// polled every 15s — the operator reads WHAT they're approving on the key
// itself before pressing. Decisions route through the gateway's normal
// `approvals.decide` RPC: same authorization, idempotency and accounting as
// the dashboard buttons. Node `ws` carries no browser Origin, so the
// gateway's origin gate treats us as a non-browser client (same architecture
// as the VS Code extension).
import streamDeck, { action, KeyDownEvent, SingletonAction, WillAppearEvent } from '@elgato/streamdeck';
import WebSocket from 'ws';

type GlobalSettings = {
  gatewayUrl?: string;
  email?: string;
  password?: string;
  refreshToken?: string;
};

const NEW_GATEWAY = 'http://127.0.0.1:18889';
const LEGACY_GATEWAY = 'http://127.0.0.1:18789';

async function isDuduClawGateway(base: string): Promise<boolean> {
  try {
    const res = await fetch(`${base}/healthz`, {
      signal: AbortSignal.timeout(500),
    });
    const body = (await res.json()) as { service?: unknown };
    return body.service === 'duduclaw-gateway';
  } catch {
    return false;
  }
}

function sameIdentity(left: GlobalSettings, right: GlobalSettings): boolean {
  return left.gatewayUrl === right.gatewayUrl && left.email === right.email && left.password === right.password;
}

let settingsQueue: Promise<unknown> = Promise.resolve();
function writeSettings(
  expected: GlobalSettings, patch: Partial<GlobalSettings>, isCurrent: () => boolean,
): Promise<GlobalSettings | undefined> {
  const write = settingsQueue.then(async () => {
    if (!isCurrent()) return;
    const latest = await streamDeck.settings.getGlobalSettings<GlobalSettings>();
    if (!isCurrent() || !sameIdentity(latest, expected) || latest.refreshToken !== expected.refreshToken) return;
    const next = { ...latest, ...patch };
    await streamDeck.settings.setGlobalSettings(next);
    return isCurrent() ? next : undefined;
  });
  settingsQueue = write.catch(() => {});
  return write;
}

async function resolveImplicitGateway(
  settings: GlobalSettings, isCurrent: () => boolean,
): Promise<GlobalSettings | undefined> {
  if (settings.gatewayUrl) return settings;
  const legacyLive = await isDuduClawGateway(LEGACY_GATEWAY);
  const hasCredentials = Boolean(settings.email || settings.password || settings.refreshToken);
  const gatewayUrl = hasCredentials ? legacyLive ? LEGACY_GATEWAY : undefined : NEW_GATEWAY;
  if (!gatewayUrl) return settings;
  return writeSettings(settings, { gatewayUrl }, isCurrent);
}

type Approval = {
  id: string;
  agent_id?: string;
  action_kind?: string;
  summary?: string;
  description?: string;
};

// ── Gateway client (login + JSON-RPC over WS) ────────────────────────────────

class Gateway {
  private ws: WebSocket | undefined;
  private connecting: Promise<void> | undefined;
  private authenticated = false;
  private retired = false;
  private seq = 0;
  private pending = new Map<string, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  private accessToken: string | undefined;
  private refreshToken: string | undefined;
  private writingRefresh: { token: string | undefined } | undefined;

  constructor(private settings: GlobalSettings) {
    this.refreshToken = settings.refreshToken || undefined;
  }

  private async persistRefreshToken(token: string | undefined): Promise<void> {
    const expected = this.settings;
    this.refreshToken = token;
    this.writingRefresh = { token };
    try {
      const updated = await writeSettings(expected, { refreshToken: token }, () => !this.retired);
      if (!updated) throw new Error('\u767b\u5165\u8a2d\u5b9a\u5df2\u8b8a\u66f4');
      this.settings = updated;
    } finally {
      this.writingRefresh = undefined;
    }
  }

  private ensureCurrent(): void {
    if (this.retired) throw new Error('\u767b\u5165\u8a2d\u5b9a\u5df2\u8b8a\u66f4');
  }

  private base(): string {
    if (!this.settings.gatewayUrl) {
      throw new Error('尚未確認 DuDuClaw gateway，請先在設定中指定 gateway URL');
    }
    return this.settings.gatewayUrl.replace(/\/+$/, '');
  }

  private async login(): Promise<void> {
    this.ensureCurrent();
    const { email, password } = this.settings;
    if (!email || !password) throw new Error('未設定帳密（按鍵設定頁填 gateway/Email/密碼）');
    const res = await fetch(`${this.base()}/api/login`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-duduclaw-client': 'streamdeck/1.90',
      },
      body: JSON.stringify({ email, password }),
    });
    const data = (await res.json().catch(() => ({}))) as {
      access_token?: string;
      refresh_token?: string;
      error?: string;
    };
    if (!res.ok || !data.access_token) throw new Error(`登入失敗：${data.error ?? res.status}`);
    this.ensureCurrent();
    await this.persistRefreshToken(data.refresh_token);
    this.ensureCurrent();
    this.accessToken = data.access_token;
  }

  private async refresh(): Promise<boolean> {
    this.ensureCurrent();
    const refreshToken = this.refreshToken;
    if (!refreshToken) return false;
    const base = this.base();
    if (!(await isDuduClawGateway(base))) return false;
    this.ensureCurrent();
    const res = await fetch(`${base}/api/refresh`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-duduclaw-client': 'streamdeck/1.90',
      },
      body: JSON.stringify({ refresh_token: refreshToken }),
    });
    this.ensureCurrent();
    if (res.status === 401 || res.status === 403) {
      await this.persistRefreshToken(undefined);
      return false;
    }
    if (!res.ok) throw new Error(`\u7e8c\u671f\u5931\u6557\uff1a${res.status}`);
    const data = (await res.json()) as { access_token?: string; refresh_token?: string };
    this.ensureCurrent();
    if (!data.access_token) throw new Error('\u7e8c\u671f\u56de\u61c9\u7f3a\u5c11\u6191\u8b49');
    if (data.refresh_token) await this.persistRefreshToken(data.refresh_token);
    this.ensureCurrent();
    this.accessToken = data.access_token;
    return true;
  }

  private connect(): Promise<void> {
    if (this.authenticated && this.ws?.readyState === WebSocket.OPEN) return Promise.resolve();
    if (this.connecting) return this.connecting;
    this.connecting = (async () => {
      if (!(await isDuduClawGateway(this.base()))) {
        throw new Error('拒絕傳送憑證：目標不是 DuDuClaw gateway');
      }
      this.ensureCurrent();
      if (!this.accessToken && !(await this.refresh())) await this.login();
      try {
        await this.openSocket();
      } catch (error) {
        this.accessToken = undefined;
        if (!(await this.refresh())) throw error;
        await this.openSocket();
      }
    })().finally(() => { this.connecting = undefined; });
    return this.connecting;
  }

  private async openSocket(): Promise<void> {
    this.ensureCurrent();
    const sock = new WebSocket(this.base().replace(/^http/, 'ws') + '/ws');
    this.ws = sock;
    // Replies are `{type:"res", id, ok, payload, error}` (see
    // `crates/duduclaw-gateway/src/protocol.rs`); `error` is a bare JSON
    // value, and server-pushed `event` frames carry no `id`.
    sock.on('message', (raw: Buffer) => {
      if (this.ws !== sock || this.retired) return;
      let f: {
        type?: string;
        id?: unknown;
        ok?: boolean;
        payload?: unknown;
        error?: unknown;
      };
      try {
        f = JSON.parse(raw.toString('utf8'));
      } catch {
        return;
      }
      if (f.type !== 'res' || f.id == null) return;
      const p = this.pending.get(String(f.id));
      if (!p) return;
      this.pending.delete(String(f.id));
      if (f.ok === false) {
        const msg = typeof f.error === 'string' ? f.error : JSON.stringify(f.error);
        p.reject(new Error(msg || 'rpc error'));
      } else {
        p.resolve(f.payload);
      }
    });
    sock.on('close', () => {
      if (this.ws !== sock) return;
      this.ws = undefined;
      this.authenticated = false;
      for (const [, p] of this.pending) p.reject(new Error('connection closed'));
      this.pending.clear();
    });
    try {
      await new Promise<void>((resolve, reject) => {
        sock.once('open', () => resolve());
        sock.once('error', (error: Error) => reject(error));
        sock.once('close', () => reject(new Error('connection closed')));
      });
      this.ensureCurrent();
      await this.raw('connect', { jwt: this.accessToken });
      this.ensureCurrent();
      if (this.ws !== sock || sock.readyState !== WebSocket.OPEN) throw new Error('connection closed');
      this.authenticated = true;
    } catch (error) {
      sock.close();
      throw error;
    }
  }

  private raw(method: string, params: unknown): Promise<unknown> {
    return new Promise((resolve, reject) => {
      const id = String(++this.seq);
      this.pending.set(id, { resolve, reject });
      // `type: 'req'` is mandatory — an untagged frame fails the gateway's
      // `WsFrame` deserialization and gets the socket closed as an auth failure.
      this.ws?.send(JSON.stringify({ type: 'req', id, method, params }));
      setTimeout(() => {
        if (this.pending.delete(id)) reject(new Error(`${method} timeout`));
      }, 15000);
    });
  }

  async rpc(method: string, params: unknown): Promise<unknown> {
    await this.connect();
    this.ensureCurrent();
    return this.raw(method, params);
  }

  matches(settings: GlobalSettings): boolean {
    return sameIdentity(settings, this.settings)
      && (settings.refreshToken === this.settings.refreshToken
        || (this.writingRefresh && settings.refreshToken === this.writingRefresh.token) === true);
  }

  retire(): void {
    this.retired = true;
    this.ws?.close();
  }
}

let gateway = new Gateway({});
let observedSettings: GlobalSettings = {};
let settingsRevision = 0;
streamDeck.settings.onDidReceiveGlobalSettings<GlobalSettings>((ev) => {
  const settings = ev.settings;
  if (!sameIdentity(observedSettings, settings)) {
    settingsRevision++;
    observedSettings = settings;
  }
  if (!gateway.matches(settings)) {
    gateway.retire();
    gateway = new Gateway(settings);
  }
  if (settings.gatewayUrl) return;
  const revision = settingsRevision;
  const isCurrent = () => settingsRevision === revision;
  void resolveImplicitGateway(settings, isCurrent).then((resolved) => {
    if (!resolved || !isCurrent() || gateway.matches(resolved)) return;
    observedSettings = resolved;
    settingsRevision++;
    gateway.retire();
    gateway = new Gateway(resolved);
  }).catch(() => {});
});

async function oldestApproval(): Promise<Approval | undefined> {
  const res = (await gateway.rpc('approvals.list', {})) as { approvals?: Approval[] };
  return res.approvals?.[0];
}

function keyTitle(prefix: string, a: Approval | undefined, count: number): string {
  if (!a) return `${prefix}\n(無待審)`;
  const label = (a.summary ?? a.description ?? a.action_kind ?? a.id).slice(0, 24);
  return `${prefix} ${count}件\n${label}`;
}

// ── Actions ──────────────────────────────────────────────────────────────────

abstract class DecideAction extends SingletonAction {
  protected abstract prefix: string;
  protected abstract approve: boolean;
  private timer: NodeJS.Timeout | undefined;

  override async onWillAppear(ev: WillAppearEvent): Promise<void> {
    const refresh = async () => {
      try {
        const res = (await gateway.rpc('approvals.list', {})) as { approvals?: Approval[] };
        const items = res.approvals ?? [];
        await ev.action.setTitle(keyTitle(this.prefix, items[0], items.length));
      } catch (e) {
        await ev.action.setTitle(`${this.prefix}\n⚠ 未連線`);
        streamDeck.logger.warn(`refresh failed: ${e}`);
      }
    };
    await refresh();
    this.timer = setInterval(refresh, 15000);
  }

  override async onKeyDown(ev: KeyDownEvent): Promise<void> {
    try {
      const a = await oldestApproval();
      if (!a) {
        await ev.action.showOk();
        return;
      }
      await gateway.rpc('approvals.decide', { id: a.id, approve: this.approve });
      await ev.action.showOk();
      await ev.action.setTitle(`${this.prefix}\n已${this.approve ? '同意' : '拒絕'}`);
    } catch (e) {
      streamDeck.logger.error(`decide failed: ${e}`);
      await ev.action.showAlert();
    }
  }
}

@action({ UUID: 'com.duduclaw.deck.approve' })
class ApproveAction extends DecideAction {
  protected prefix = '✅';
  protected approve = true;
}

@action({ UUID: 'com.duduclaw.deck.deny' })
class DenyAction extends DecideAction {
  protected prefix = '⛔';
  protected approve = false;
}

@action({ UUID: 'com.duduclaw.deck.status' })
class StatusAction extends SingletonAction {
  override async onWillAppear(ev: WillAppearEvent): Promise<void> {
    const refresh = async () => {
      try {
        const res = (await gateway.rpc('approvals.list', {})) as { approvals?: Approval[] };
        await ev.action.setTitle(`DuDuClaw\n待審 ${res.approvals?.length ?? 0}`);
      } catch {
        await ev.action.setTitle('DuDuClaw\n未連線');
      }
    };
    await refresh();
    setInterval(refresh, 15000);
  }

  override async onKeyDown(): Promise<void> {
    const settings = await streamDeck.settings.getGlobalSettings<GlobalSettings>();
    const url = settings.gatewayUrl ?? NEW_GATEWAY;
    await streamDeck.system.openUrl(url);
  }
}

streamDeck.actions.registerAction(new ApproveAction());
streamDeck.actions.registerAction(new DenyAction());
streamDeck.actions.registerAction(new StatusAction());
streamDeck.connect();
