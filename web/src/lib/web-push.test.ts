// @vitest-environment-options {"url":"https://dashboard.test/team/inbox"}
import { readFileSync } from 'node:fs';
import { createHash, webcrypto } from 'node:crypto';
import { resolve } from 'node:path';
import { runInNewContext } from 'node:vm';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { beginPushOwnerIntent, browserPushCapability, disableBrowserPush, enableBrowserPush, hasPendingPushDeparture, prepareBrowserPush, pushOwner, reconcilePushOwner, type PushDevice } from './web-push';
import { publishOwnerIntent, reserveOwnerIntent } from './web-push-owner';
import { memberNotificationReturn } from './member-notification-link';

const member = '11111111-1111-4111-8111-111111111111';
const session = '22222222-2222-4222-8222-222222222222';
const item = '33333333-3333-4333-8333-333333333333';
const deviceId = '44444444-4444-4444-8444-444444444444';
const owner = `${member}:${session}`;
const nextOwner = `${item}:${deviceId}`;
const jwt = `header.${btoa(JSON.stringify({ sub: member, jti: session, exp: Date.now() / 1000 + 300 })).replace(/=+$/, '')}.signature`;
const scope = 'https://dashboard.test/team/';
const proof = 'A'.repeat(43);
const endpoint = 'https://web.push.apple.com/synthetic_token_1234';
const subscriptionHash = createHash('sha256').update(endpoint).digest('hex');

function mockedBrowser(path = '/team/', existingScript?: string) {
  const browserScope = new URL(path, scope).href;
  const messages: Record<string, string>[] = [];
  let dispatch: ((message: Record<string, string>) => Promise<unknown>) | undefined;
  const subscribe = vi.fn().mockResolvedValue({
    endpoint,
    toJSON: () => ({ endpoint,
      keys: { p256dh: 'synthetic-key', auth: 'synthetic-auth' }, expirationTime: null }),
  });
  const worker = {
    scriptURL: `${browserScope}web-push-sw.js`, state: 'activated',
    postMessage: (message: Record<string, string>, [port]: MessagePort[]) => {
      messages.push(message);
      if (dispatch) {
        void dispatch(message).then((result) => port.postMessage({ result }));
        return;
      }
      const value = message.type === 'depart' ? { local: true, gateway: true, empty: true }
        : message.type === 'sync' ? { ready: true, id: null }
        : message.type === 'begin' ? { ready: true, granted: true } : true;
      port.postMessage({ result: value });
    },
  };
  const registration = { scope: browserScope, active: worker, pushManager: { subscribe, getSubscription: vi.fn().mockResolvedValue(null) } };
  const register = vi.fn().mockResolvedValue(registration);
  const getRegistration = vi.fn().mockResolvedValue(existingScript
    ? { ...registration, waiting: { scriptURL: existingScript } } : registration);
  vi.stubGlobal('navigator', { serviceWorker: { register, getRegistration, addEventListener: vi.fn() },
    userAgent: 'Android', platform: 'Linux' });
  vi.stubGlobal('isSecureContext', true);
  vi.stubGlobal('PushManager', class {});
  vi.stubGlobal('Notification', { permission: 'default' });
  vi.stubGlobal('matchMedia', vi.fn().mockReturnValue({ matches: false }));
  vi.stubGlobal('MessageChannel', class {
    port1 = { onmessage: (_event: { data: unknown }) => {}, close: vi.fn() };
    port2 = { postMessage: (data: unknown) => queueMicrotask(() => this.port1.onmessage({ data })) };
  });
  const fetcher = vi.fn(async (_path: string, options: RequestInit) => {
    const data = JSON.parse(String(options.body));
    return { ok: true, json: async () => {
      if (data.action === 'status') return { scope: path, public_key: 'A'.repeat(87), active: false };
      if (data.action === 'reserve') return { id: deviceId, proof };
      if (data.action === 'retire') return { confirmed: true };
      return { active: true };
    } };
  });
  vi.stubGlobal('fetch', fetcher);
  return { messages, register, getRegistration, subscribe, fetcher,
    forwardCommands: (send: typeof dispatch) => { dispatch = send; } };
}

beforeEach(() => {
  const meta = document.createElement('meta');
  meta.name = 'duduclaw-base';
  meta.content = '/team';
  document.head.appendChild(meta);
});
afterEach(() => {
  document.head.querySelector('meta[name="duduclaw-base"]')?.remove();
  localStorage.removeItem(`duduclaw-web-push-departure:${scope}`);
  vi.unstubAllGlobals();
});

describe('Inbox browser Web Push registration', () => {
  it('keeps preparation quiet and requests permission only on explicit enable', async () => {
    const browser = mockedBrowser();
    const value = await prepareBrowserPush(jwt, () => true);
    expect(browser.register).toHaveBeenCalledWith(`${scope}web-push-sw.js`, { scope, updateViaCache: 'none' });
    expect(browser.subscribe).not.toHaveBeenCalled();
    const enrollment = enableBrowserPush(value, jwt, () => true);
    expect(browser.subscribe).toHaveBeenCalledWith({ userVisibleOnly: true, applicationServerKey: expect.any(Uint8Array) });
    const id = await enrollment;
    expect(browser.messages).toContainEqual(expect.objectContaining({ type: 'begin', owner }));
    expect(browser.messages).toContainEqual(expect.objectContaining({ type: 'bind', id, proof, endpoint }));
    const attempt = browser.messages.find(message => message.type === 'begin')?.attempt;
    expect(JSON.parse(String(browser.fetcher.mock.calls[1][1].body))).toEqual({ action: 'reserve', attempt });
    expect(JSON.parse(String(browser.fetcher.mock.calls[2][1].body))).toMatchObject({ action: 'activate', attempt });
    expect(browser.fetcher.mock.calls.map(([path, init]) => [path, JSON.parse(String(init.body)).action]))
      .toEqual(Array.from(['status', 'reserve', 'activate'], action => ['/team/api/web-push', action]));
  });

  it('leaves the gateway untouched when consent is refused', async () => {
    const browser = mockedBrowser();
    const value = await prepareBrowserPush(jwt, () => true);
    browser.fetcher.mockClear();
    browser.subscribe.mockRejectedValue(new DOMException('', 'NotAllowedError'));
    await expect(enableBrowserPush(value, jwt, () => true)).rejects.toMatchObject({ name: 'NotAllowedError' });
    expect(browser.fetcher).not.toHaveBeenCalled();
    expect(browser.messages.map(message => message.type)).toEqual(['sync']);
  });

  it('does not activate when the login changes while reserving a device', async () => {
    const browser = mockedBrowser();
    const value = await prepareBrowserPush(jwt, () => true);
    let current = true;
    browser.fetcher.mockImplementationOnce(async () => {
      current = false;
      return { ok: true, json: async () => ({ id: deviceId, proof }) };
    });
    await expect(enableBrowserPush(value, jwt, () => current)).rejects.toThrow();
    expect(browser.fetcher).toHaveBeenCalledTimes(2);
    expect(browser.messages.map(message => message.type)).toEqual(['sync', 'begin', 'abort']);
  });

  it('stops only the recorded device on opt-out and commits logout before notifying the worker', async () => {
    const browser = mockedBrowser();
    const { storage } = serviceWorker();
    const value: PushDevice = { ...await prepareBrowserPush(jwt, () => true), id: deviceId };
    await disableBrowserPush(value);
    reconcilePushOwner(null, reserveOwnerIntent(scope), owner);
    await vi.waitFor(() => {
      expect(browser.messages).toContainEqual({ type: 'stop', id: deviceId });
      expect(browser.messages).toContainEqual({ type: 'sync', owner: null });
      expect(storage.selection).toEqual({ owner: null, intent: 2, generation: 2 });
    });
    expect(pushOwner(jwt)).toBe(owner);
    expect(pushOwner('not-a-dashboard-token')).toBeNull();
  });

  it('announces a restored login even when this tab has no previous owner', async () => {
    const browser = mockedBrowser();
    const { storage } = serviceWorker();
    reconcilePushOwner(nextOwner, reserveOwnerIntent(scope));
    await vi.waitFor(() => {
      expect(browser.messages).toContainEqual({ type: 'sync', owner: nextOwner });
      expect(storage.selection).toEqual({ owner: nextOwner, intent: 2, generation: 2 });
    });
  });

  it('gives iPhone browser tabs Home Screen instructions', () => {
    mockedBrowser();
    vi.stubGlobal('navigator', { userAgent: 'iPhone', platform: 'iPhone' });
    expect(browserPushCapability()).toBe('install');
  });

  it.each(['/', '/team', '/team/'])('registers only the canonical dashboard scope for %s', async (input) => {
    document.querySelector('meta[name="duduclaw-base"]')?.setAttribute('content', input);
    const path = input === '/' ? '/' : '/team/';
    const browser = mockedBrowser(path);
    await prepareBrowserPush(jwt, () => true);
    const expected = new URL(path, scope).href;
    expect(browser.register).toHaveBeenCalledWith(`${expected}web-push-sw.js`, { scope: expected, updateViaCache: 'none' });
  });

  it('refuses to replace a different worker at the same scope', async () => {
    const browser = mockedBrowser('/team/', `${scope}another-worker.js`);
    await expect(prepareBrowserPush(jwt, () => true)).rejects.toThrow('Another service worker');
    expect(browser.register).not.toHaveBeenCalled();
  });

  it('recovers a committed activation after its HTTP reply is lost', async () => {
    const browser = mockedBrowser();
    const value = await prepareBrowserPush(jwt, () => true);
    browser.fetcher
      .mockResolvedValueOnce({ ok: true, json: async () => ({ id: deviceId, proof }) })
      .mockRejectedValueOnce(new Error('response lost'))
      .mockResolvedValueOnce({ ok: true, json: async () => ({ active: true }) });
    await expect(enableBrowserPush(value, jwt, () => true)).resolves.toBe(deviceId);
    expect(browser.messages.map(message => message.type)).toEqual(['sync', 'begin', 'bind', 'confirm']);
  });

  it('keeps the same reserve attempt after lost responses and a manual retry', async () => {
    const browser = mockedBrowser();
    const value = await prepareBrowserPush(jwt, () => true);
    const lost = new Error('response lost');
    browser.fetcher.mockRejectedValueOnce(lost).mockRejectedValueOnce(lost);
    await expect(enableBrowserPush(value, jwt, () => true)).rejects.toThrow();
    expect(browser.messages.map(message => message.type)).toEqual(['sync', 'begin']);
    await expect(enableBrowserPush(value, jwt, () => true)).resolves.toBe(deviceId);
    const attempts = browser.fetcher.mock.calls.map(([, init]) => JSON.parse(String(init.body)))
      .filter(row => row.action === 'reserve').map(row => row.attempt);
    expect(attempts).toHaveLength(3);
    expect(new Set(attempts)).toHaveProperty('size', 1);
  });
});

type WorkerDevice = { id?: string; owner: string; enabled: boolean; proof?: string; pending?: boolean; ownerStore?: string; generation?: number; until?: number; subscription?: string };
type Selection = { owner: string | null; intent: number; generation: number };
type WorkerStorage = { device: WorkerDevice | null; selection: Selection | null; counter: number; instance?: string; seen: Set<string>; subscribed: boolean };
const activeDevice = () => ({ id: deviceId, owner, enabled: true, proof, ownerStore: session, generation: 1,
  until: Date.now() + 3600000, subscription: subscriptionHash });

function serviceWorker(settings: {
  scope?: string;
  seen?: Set<string>;
  storage?: WorkerStorage;
  device?: WorkerDevice | null;
  clients?: object[];
  uncontrolled?: object[];
  writeFails?: boolean | ((device: WorkerDevice) => boolean);
  writeHangs?: boolean;
  openBlocked?: boolean;
  gatewayOk?: boolean;
  gatewayRetired?: boolean;
  deliveryActive?: boolean;
  unsubscribeFails?: boolean;
} = {}) {
  const workerScope = settings.scope ?? scope;
  const handlers: Record<string, (event: object) => void> = {};
  const showNotification = vi.fn();
  const openWindow = vi.fn();
  const storage = settings.storage ?? {
    device: settings.device === undefined ? activeDevice() : settings.device,
    selection: { owner, intent: 1, generation: 1 }, counter: 1, instance: session,
    seen: settings.seen ?? new Set<string>(), subscribed: true,
  };
  const unsubscribe = vi.fn(async () => {
    if (settings.unsubscribeFails) return false;
    storage.subscribed = false;
    return true;
  });
  const close = vi.fn();
  const gateway = vi.fn().mockResolvedValue({ ok: settings.gatewayOk ?? true,
    json: async () => ({ confirmed: settings.gatewayOk ?? true, session_retired: settings.gatewayRetired ?? false }) });
  const verify = vi.fn(async () => ({ ok: true, json: async () => ({ active: settings.deliveryActive ?? true }) }));
  const registration = { scope: workerScope, showNotification,
    getNotifications: async () => [{ tag: `duduclaw-member:${item}`, data: { device: deviceId }, close }],
    pushManager: { getSubscription: async () => storage.subscribed ? { endpoint, unsubscribe } : null } };
  const indexedDB = { open: () => {
    const request = {
      onsuccess: () => {},
      onblocked: () => {},
      result: {
        transaction: () => {
          let writing = false;
          const tx = {
            oncomplete: () => {}, onabort: () => {},
            abort: () => tx.onabort(),
            objectStore: () => ({
              get: () => {
                const request = { result: undefined as unknown, onsuccess: undefined as (() => void) | undefined };
                queueMicrotask(() => {
                  request.result = storage.device;
                  if (request.onsuccess) {
                    request.onsuccess();
                    if (!writing) tx.oncomplete();
                  } else tx.oncomplete();
                });
                return request;
              },
              put: (value: WorkerDevice) => {
                writing = true;
                if (settings.writeHangs) return { result: 'current' };
                queueMicrotask(() => {
                  const fails = typeof settings.writeFails === 'function'
                    ? settings.writeFails(value) : settings.writeFails;
                  if (fails) tx.onabort();
                  else {
                    storage.device = value;
                    tx.oncomplete();
                  }
                });
                return { result: 'current' };
              },
              delete: () => {
                queueMicrotask(() => {
                  if (settings.writeFails === true) tx.onabort();
                  else { storage.device = null; tx.oncomplete(); }
                });
                return { result: undefined };
              },
              add: (_value: unknown, key: string) => {
                queueMicrotask(() => {
                  if (storage.seen.has(key)) tx.onabort();
                  else { storage.seen.add(key); tx.oncomplete(); }
                });
                return { result: key };
              },
              index: () => ({ openCursor: () => ({}) }),
            }),
          };
          return tx;
        },
        close: () => {},
      },
    };
    queueMicrotask(() => settings.openBlocked ? request.onblocked() : request.onsuccess());
    return request;
  } };
  const ownerKey = new URL('.web-push-owner', workerScope).href;
  const ownerCache = {
    match: vi.fn(async (key: string) => key === ownerKey && storage.instance
      ? new Response(JSON.stringify({ instance: storage.instance, counter: storage.counter, selection: storage.selection })) : undefined),
    put: vi.fn(async (key: string, response: Response) => {
      if (key !== ownerKey) throw new Error('Invalid owner cache key');
      const value = await response.json();
      storage.instance = value.instance;
      storage.selection = value.selection ?? null;
      storage.counter = value.counter;
    }),
  };
  const caches = { match: ownerCache.match, open: vi.fn(async () => ownerCache) };
  let ownerWrites = Promise.resolve();
  const locks = {
    request: (_name: string, _options: LockOptions, callback: () => Promise<unknown>) => {
      const next = ownerWrites.then(callback);
      ownerWrites = next.then(() => {}, () => {});
      return next;
    },
  };
  vi.stubGlobal('indexedDB', indexedDB);
  vi.stubGlobal('caches', caches);
  vi.stubGlobal('navigator', new Proxy(navigator, {
    get(target, key) { return key === 'locks' ? locks : Reflect.get(target, key, target); },
  }));
  const filename = resolve('public/web-push-sw.js');
  runInNewContext(readFileSync(filename, 'utf8'), {
    URL, indexedDB, caches, IDBKeyRange: { upperBound: vi.fn() }, AbortController, setTimeout, clearTimeout,
    MessageChannel, fetch: (url: URL, init: RequestInit) =>
      JSON.parse(String(init.body)).action === 'verify' ? verify() : gateway(url, init),
    crypto: webcrypto, TextEncoder,
    self: { registration, navigator: { language: 'zh-TW' },
      addEventListener: (name: string, run: (event: object) => void) => { handlers[name] = run; },
      clients: { matchAll: async ({ includeUncontrolled }: { includeUncontrolled: boolean }) => [
        ...settings.clients ?? [], ...(includeUncontrolled ? settings.uncontrolled ?? [] : []),
      ], openWindow } },
  }, { filename });
  const dispatch = (type: string, event: object) => new Promise<void>((done, failed) => {
    handlers[type]({ ...event, waitUntil: (work: Promise<void>) => void work.then(done, failed) });
  });
  const expires = Math.floor(Date.now() / 1000) + 120;
  const content = { type: 'member_notification', id: item, device: deviceId, expires };
  const push = (data: object) => dispatch('push', { data: { text: () => JSON.stringify(data), json: () => data } });
  const command = async (data: object, clientId = 'first-tab') => {
    const posted = vi.fn();
    await dispatch('message', { ports: [{ postMessage: posted }], source: { id: clientId, url: `${workerScope}inbox` }, data });
    return posted.mock.calls[0][0].result;
  };
  return { dispatch, command, push, content, showNotification, openWindow, unsubscribe, gateway, close, seen: storage.seen, storage, ownerCache, verify, caches,
    changeDevice: (id: string) => { storage.device = { ...activeDevice(), id }; } };
}

describe('embedded Web Push service worker', () => {
  it('validates data and device binding and remembers displays across repeated push events', async () => {
    const sw = serviceWorker();
    await sw.push({ ...sw.content, id: 42 });
    await sw.push({ ...sw.content, agent: 'private' });
    await sw.push({ ...sw.content, expires: 1 });
    await sw.push({ ...sw.content, device: item });
    expect(sw.showNotification).not.toHaveBeenCalled();
    await sw.push(sw.content);
    await sw.push(sw.content);
    const restarted = serviceWorker({ seen: sw.seen });
    await restarted.push(sw.content);
    expect(restarted.showNotification).not.toHaveBeenCalled();
    expect(sw.showNotification).toHaveBeenCalledTimes(1);
    expect(sw.showNotification).toHaveBeenCalledWith('DuDuClaw', expect.objectContaining({
      body: '你有一則新通知', tag: `duduclaw-member:${item}`,
    }));
  });

  it('ignores a prior device and builds the normal Inbox sign-in return within the deployment prefix', async () => {
    const sw = serviceWorker();
    const notification = { data: sw.content,
      tag: `duduclaw-member:${item}`, close: vi.fn() };
    sw.changeDevice(member);
    await sw.dispatch('notificationclick', { notification });
    expect(sw.openWindow).not.toHaveBeenCalled();
    sw.changeDevice(deviceId);
    await sw.dispatch('notificationclick', { notification: { ...notification, data: { ...sw.content, url: 'https://foreign.test/' } } });
    expect(sw.openWindow).not.toHaveBeenCalled();
    await sw.dispatch('notificationclick', { notification });
    const target = new URL(String(sw.openWindow.mock.calls[0][0]));
    expect(target.origin + target.pathname).toBe(`${scope}inbox`);
    expect(memberNotificationReturn(target.pathname.slice('/team'.length) + target.search)).toBe(`/inbox?item=notification%3A${item}`);
  });

  it('attempts all three cleanup actions despite IndexedDB failure and reports pending cleanup', async () => {
    const sw = serviceWorker({ writeFails: true, gatewayOk: false });
    await expect(sw.command({ type: 'stop', id: deviceId })).resolves.toBe(false);
    expect(sw.unsubscribe).toHaveBeenCalledOnce();
    expect(sw.close).toHaveBeenCalledOnce();
    expect(sw.gateway).toHaveBeenCalledWith(new URL('api/web-push', scope), expect.objectContaining({
      body: JSON.stringify({ action: 'revoke', id: deviceId, proof, scope: '/team/' }),
    }));
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
  });

  it('allows only the claimed tab to abort enrollment and leaves a completed device intact', async () => {
    const sw = serviceWorker({ device: null });
    const first = session;
    const second = member;
    await expect(sw.command({ type: 'begin', attempt: first, owner })).resolves.toEqual({ ready: true, granted: true });
    await expect(sw.command({ type: 'begin', attempt: second, owner }, 'second-tab')).resolves.toEqual({ ready: false, granted: false });
    await expect(sw.command({ type: 'begin', attempt: first, owner }, 'second-tab')).resolves.toEqual({ ready: false, granted: false });
    await sw.command({ type: 'abort', attempt: second }, 'second-tab');
    await sw.command({ type: 'abort', attempt: first }, 'second-tab');
    expect(sw.unsubscribe).not.toHaveBeenCalled();
    await expect(sw.command({ type: 'bind', attempt: first, id: deviceId, proof, endpoint })).resolves.toBe(true);
    await expect(sw.command({ type: 'confirm', attempt: first, id: deviceId })).resolves.toBe(true);
    await sw.command({ type: 'abort', attempt: first });
    expect(sw.unsubscribe).not.toHaveBeenCalled();
    expect(sw.gateway).not.toHaveBeenCalled();
    await sw.push(sw.content);
    expect(sw.showNotification).toHaveBeenCalledOnce();
  });

  it.each([true, false])('recovers an interrupted bind (write blocked: %s) under the same claim', async (writeBlocked) => {
    const sw = serviceWorker({ device: null, writeFails: (device) => writeBlocked && device.enabled });
    await expect(sw.command({ type: 'begin', attempt: session, owner })).resolves.toEqual({ ready: true, granted: true });
    expect(await sw.command({ type: 'bind', attempt: session, id: deviceId, proof, endpoint })).toBe(!writeBlocked);
    // A failed write or a lost response can both use the same abort. Only the
    // owner of this unfinished attempt can run it.
    await expect(sw.command({ type: 'abort', attempt: session, id: deviceId, proof })).resolves.toBe(true);
    expect(sw.unsubscribe).toHaveBeenCalledOnce();
    expect(sw.gateway).toHaveBeenCalledOnce();
    await expect(sw.command({ type: 'begin', attempt: item, owner })).resolves.toEqual({ ready: true, granted: true });
  });

  it.each([scope, 'https://dashboard.test/'])('reuses only a matching signed-in dashboard window under %s', async (deployment) => {
    const report = (login: string, reportedScope = deployment) =>
      vi.fn((_data, [port]: MessagePort[]) => port.postMessage({ scope: reportedScope, owner: login, initialized: true, verified: true }));
    const neighbor = { id: 'neighbor', url: deployment === scope ? 'https://dashboard.test/teamish/inbox' : 'https://other.test/inbox',
      postMessage: report(owner, 'https://dashboard.test/teamish/'), navigate: vi.fn() };
    const wrong = { id: 'wrong', url: `${deployment}inbox`, postMessage: report(`${item}:${session}`), navigate: vi.fn() };
    const focus = vi.fn();
    const dashboard = { id: 'dashboard', url: `${deployment}employees`, postMessage: report(owner), navigate: vi.fn().mockResolvedValue({ focus }) };
    const clients = [neighbor, dashboard, wrong];
    const sw = serviceWorker({ scope: deployment, clients });
    const click = () => sw.dispatch('notificationclick', { notification: { data: sw.content, tag: `duduclaw-member:${item}`, close: vi.fn() } });
    await click();
    expect(dashboard.navigate).not.toHaveBeenCalled();
    clients.pop();
    await click();
    expect(neighbor.postMessage).not.toHaveBeenCalled();
    expect(neighbor.navigate).not.toHaveBeenCalled();
    expect(wrong.navigate).not.toHaveBeenCalled();
    expect(dashboard.navigate).toHaveBeenCalledWith(`${deployment}inbox?item=notification%3A${item}`);
    expect(focus).toHaveBeenCalledOnce();
    expect(sw.openWindow).not.toHaveBeenCalled();
  });

  it('fences an older A intent on its first late completion after B and retries cleanup after reload', async () => {
    const sw = serviceWorker({ gatewayOk: false });
    const intentA = await reserveOwnerIntent(scope);
    const intentB = await reserveOwnerIntent(scope);
    expect(intentA.sequence).toBeLessThan(intentB.sequence);
    await expect(publishOwnerIntent(scope, intentB, nextOwner, undefined, () => true)).resolves.toBe(true);
    await expect(sw.command({ type: 'sync', owner: nextOwner }, 'second-tab')).resolves.toEqual({ ready: false, id: null });
    expect(sw.unsubscribe).toHaveBeenCalledOnce();
    await expect(publishOwnerIntent(scope, intentA, owner, undefined, () => true)).resolves.toBe(false);
    await sw.command({ type: 'sync', owner }, 'first-late-tab');
    expect(sw.storage.selection).toEqual({ owner: nextOwner, generation: intentB.sequence, intent: intentB.sequence });
    const staleLogout = await reserveOwnerIntent(scope);
    await expect(publishOwnerIntent(scope, staleLogout, null, owner, () => true)).resolves.toBe(false);
    expect(sw.storage.selection?.owner).toBe(nextOwner);
    expect(sw.close).toHaveBeenCalled();
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
    await expect(sw.command({ type: 'begin', owner: nextOwner, attempt: session }, 'second-tab'))
      .resolves.toEqual({ ready: false, granted: false });

    const restarted = serviceWorker({ storage: sw.storage });
    await expect(restarted.command({ type: 'sync', owner: nextOwner }, 'new-client-after-reload'))
      .resolves.toEqual({ ready: true, id: null });
    await restarted.push(sw.content);
    expect(restarted.showNotification).not.toHaveBeenCalled();
    expect(restarted.gateway).toHaveBeenCalledOnce();
    await expect(restarted.command({ type: 'begin', owner: nextOwner, attempt: session }, 'second-tab'))
      .resolves.toEqual({ ready: true, granted: true });
  });

  it('suppresses a cold signed-out scope and retries a lost logout response after worker restart', async () => {
    const sw = serviceWorker();
    const coldLogout = await reserveOwnerIntent(scope);
    await expect(publishOwnerIntent(scope, coldLogout, null, undefined, () => true)).resolves.toBe(true);
    sw.gateway.mockRejectedValueOnce(new Error('logout response lost'));
    await expect(sw.command({ type: 'sync', owner: null })).resolves.toEqual({ ready: false, id: null });
    expect(sw.storage.selection?.owner).toBeNull();
    expect(sw.storage.device?.enabled).toBe(false);
    const restarted = serviceWorker({ storage: sw.storage });
    await restarted.push(sw.content);
    expect(restarted.showNotification).not.toHaveBeenCalled();
    expect(restarted.gateway).toHaveBeenCalledOnce();
    await expect(restarted.command({ type: 'sync', owner: null }, 'reloaded-login'))
      .resolves.toEqual({ ready: true, id: null });
  });

  it.each([
    ['denied write', { writeFails: true }],
    ['blocked database', { openBlocked: true }],
    ['hung write', { writeHangs: true }],
  ] as const)('keeps logout durable across %s and a zero-window restart', async (_, failure) => {
    const sw = serviceWorker({ ...failure, gatewayOk: false, unsubscribeFails: true });
    // The actual account transition publishes independently of the failed IDB.
    await reconcilePushOwner(null, reserveOwnerIntent(scope), owner);
    expect(sw.storage.selection?.owner).toBeNull();
    const cleaning = sw.command({ type: 'sync', owner: null });
    if (!('openBlocked' in failure)) {
      await vi.waitFor(() => {
        expect(sw.unsubscribe).toHaveBeenCalledOnce();
        expect(sw.gateway).toHaveBeenCalledOnce();
        expect(sw.close).toHaveBeenCalledOnce();
      });
    }
    await expect(cleaning).resolves.toEqual('openBlocked' in failure ? false : { ready: false, id: null });
    expect(sw.storage.device).toMatchObject({ id: deviceId, owner, enabled: true, generation: 1 });

    // The database is readable again, but the stale active row was never changed.
    const restarted = serviceWorker({ storage: sw.storage, writeFails: true, gatewayOk: false, unsubscribeFails: true });
    await restarted.push(sw.content);
    await restarted.dispatch('notificationclick', {
      notification: { data: sw.content, tag: `duduclaw-member:${item}`, close: vi.fn() },
    });
    expect(restarted.showNotification).not.toHaveBeenCalled();
    expect(restarted.openWindow).not.toHaveBeenCalled();
  });

  it('denies A after a cold switch with failed writes and leaves the new B device alone on late cleanup', async () => {
    const sw = serviceWorker({ writeFails: true, gatewayOk: false, unsubscribeFails: true });
    const older = await reserveOwnerIntent(scope);
    const b = await reserveOwnerIntent(scope);
    await reconcilePushOwner(nextOwner, Promise.resolve(b));
    await sw.command({ type: 'sync', owner: nextOwner });
    expect(sw.storage.device?.id).toBe(deviceId);
    const restarted = serviceWorker({ storage: sw.storage });
    await restarted.dispatch('notificationclick', {
      notification: { data: sw.content, tag: `duduclaw-member:${item}`, close: vi.fn() },
    });
    expect(restarted.openWindow).not.toHaveBeenCalled();
    await expect(restarted.command({ type: 'sync', owner: nextOwner })).resolves.toEqual({ ready: true, id: null });
    expect(restarted.storage.device).toBeNull();
    restarted.storage.subscribed = true;
    await expect(restarted.command({ type: 'begin', owner: nextOwner, attempt: session })).resolves.toEqual({ ready: true, granted: true });
    await expect(restarted.command({ type: 'bind', attempt: session, id: member, proof, endpoint })).resolves.toBe(true);
    await expect(restarted.command({ type: 'confirm', attempt: session, id: member })).resolves.toBe(true);

    await expect(publishOwnerIntent(scope, older, owner, undefined, () => true)).resolves.toBe(false);
    await restarted.command({ type: 'sync', owner });
    await restarted.command({ type: 'stop', id: deviceId });
    await restarted.command({ type: 'stop-owner', owner, instance: older.instance, generation: 1 });
    expect(restarted.unsubscribe).toHaveBeenCalledOnce();
    expect(restarted.gateway).toHaveBeenCalledTimes(2);
    await restarted.push(sw.content);
    await restarted.push({ ...sw.content, device: member });
    expect(restarted.showNotification).toHaveBeenCalledOnce();
  });

  it.each(['rejected', 'hung'] as const)('uses the bound browser subscription when publication is %s', async (failure) => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ writeFails: true, gatewayOk: false });
    browser.forwardCommands(sw.command);
    const ticket = await reserveOwnerIntent(scope);
    if (failure === 'rejected') sw.ownerCache.put.mockRejectedValueOnce(new Error('Owner write rejected'));
    else sw.ownerCache.put.mockImplementationOnce(() => new Promise(() => {}));
    await expect(reconcilePushOwner(null, Promise.resolve(ticket), owner, () => true, jwt)).resolves.toBe(true);
    expect(sw.storage.selection?.owner).toBe(owner);
    expect(sw.storage.device?.enabled).toBe(true);
    expect(sw.unsubscribe).toHaveBeenCalledOnce();
    expect(sw.storage.subscribed).toBe(false);
    const restarted = serviceWorker({ storage: sw.storage });
    await restarted.push(sw.content);
    await restarted.dispatch('notificationclick', {
      notification: { data: sw.content, tag: `duduclaw-member:${item}`, close: vi.fn() },
    });
    expect(restarted.showNotification).not.toHaveBeenCalled();
    expect(restarted.openWindow).not.toHaveBeenCalled();
  });

  it('can stop the captured device when reserving an owner ticket fails', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ writeFails: true, gatewayOk: false });
    browser.forwardCommands(sw.command);
    sw.ownerCache.put.mockRejectedValueOnce(new Error('Ticket write rejected'));
    await expect(reconcilePushOwner(null, beginPushOwnerIntent(), owner, () => true, jwt)).resolves.toBe(true);
    expect(sw.unsubscribe).toHaveBeenCalledOnce();
    expect(sw.storage.subscribed).toBe(false);
  });

  it('retains pending state when Cache capture and both revocation paths fail', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ writeFails: true, gatewayOk: false, unsubscribeFails: true, deliveryActive: false });
    browser.forwardCommands(sw.command);
    browser.fetcher.mockRejectedValueOnce(new Error('Gateway offline'));
    sw.caches.open.mockRejectedValueOnce(new Error('Unavailable before owner capture'));
    await expect(reconcilePushOwner(null, beginPushOwnerIntent(), owner, () => true, jwt)).resolves.toBe(false);
    expect(hasPendingPushDeparture()).toBe(true);
    expect(sw.storage.selection?.owner).toBe(owner);
    const marker = localStorage.getItem(`duduclaw-web-push-departure:${scope}`);
    expect(marker).not.toContain(jwt);
    expect(marker).not.toContain(proof);
    expect(marker).not.toContain(endpoint);

    const restarted = serviceWorker({ storage: sw.storage, deliveryActive: false });
    await restarted.push(sw.content);
    await restarted.dispatch('notificationclick', {
      notification: { data: sw.content, tag: `duduclaw-member:${item}`, close: vi.fn() },
    });
    expect(restarted.verify).toHaveBeenCalledTimes(2);
    expect(restarted.showNotification).not.toHaveBeenCalled();
    expect(restarted.openWindow).not.toHaveBeenCalled();
  });

  it('does not treat a late Cache write or an unconfirmed stop as a completed departure', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ writeFails: true, gatewayOk: false, unsubscribeFails: true });
    browser.forwardCommands(sw.command);
    browser.fetcher.mockResolvedValueOnce({ ok: true, json: async () => ({ confirmed: false }) });
    const ticket = await reserveOwnerIntent(scope);
    const put = sw.ownerCache.put.getMockImplementation()!;
    let finishWrite: (() => Promise<void>) | undefined;
    sw.ownerCache.put.mockImplementationOnce((key, response) => new Promise<void>((resolve) => {
      finishWrite = () => put(key, response).then(resolve);
    }));
    await expect(reconcilePushOwner(nextOwner, Promise.resolve(ticket), owner, () => true, jwt)).resolves.toBe(false);
    await finishWrite?.();
    expect(sw.storage.selection?.owner).toBe(nextOwner);
    expect(hasPendingPushDeparture()).toBe(true);
    const restarted = serviceWorker({ storage: sw.storage, writeFails: true, gatewayOk: false, unsubscribeFails: true });
    await restarted.push(sw.content);
    expect(restarted.showNotification).not.toHaveBeenCalled();
  });

  it('recovers an authenticated retirement receipt after reloading without storing the JWT', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ gatewayOk: false });
    browser.forwardCommands(sw.command);
    browser.fetcher.mockRejectedValueOnce(new Error('Retirement response lost'));
    const ticket = await reserveOwnerIntent(scope);
    await expect(reconcilePushOwner(null, Promise.resolve(ticket), owner, () => true, jwt)).resolves.toBe(false);
    expect(hasPendingPushDeparture()).toBe(true);
    expect(sw.storage.device?.enabled).toBe(false);

    const reloaded = mockedBrowser();
    const restarted = serviceWorker({ storage: sw.storage, gatewayRetired: true });
    reloaded.forwardCommands(restarted.command);
    await expect(reconcilePushOwner(null, reserveOwnerIntent(scope))).resolves.toBe(true);
    expect(hasPendingPushDeparture()).toBe(false);
    expect(reloaded.fetcher).not.toHaveBeenCalled();
    await restarted.push(sw.content);
    expect(restarted.showNotification).not.toHaveBeenCalled();
  });

  it('confirms delayed A logout using the Gateway receipt and preserves the already-bound B device', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ device: { ...activeDevice(), id: member, owner: nextOwner, generation: 2 } });
    sw.storage.selection = { owner: nextOwner, intent: 2, generation: 2 };
    sw.storage.counter = 2;
    browser.forwardCommands(sw.command);
    await expect(reconcilePushOwner(null, reserveOwnerIntent(scope), owner, () => true, jwt)).resolves.toBe(true);
    expect(hasPendingPushDeparture()).toBe(false);
    expect(sw.storage.device?.id).toBe(member);
    expect(sw.storage.selection?.owner).toBe(nextOwner);
    expect(sw.unsubscribe).not.toHaveBeenCalled();
    expect(sw.gateway).not.toHaveBeenCalled();
    expect(JSON.parse(String(browser.fetcher.mock.calls[0][1].body))).toEqual({ action: 'retire', scope: '/team/' });
    await sw.push({ ...sw.content, device: member });
    expect(sw.showNotification).toHaveBeenCalledOnce();
  });

  it('completes normal Dashboard logout after persisting denial even when device writes fail', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker({ writeFails: true, gatewayOk: false, unsubscribeFails: true });
    browser.forwardCommands(sw.command);
    const { useAuthStore } = await import('@/stores/auth-store');
    useAuthStore.setState({ jwt, isAuthenticated: true, initialized: true });
    await vi.waitFor(() => expect(sw.storage.selection?.intent).toBe(2));
    const signedOut = useAuthStore.getState().logout();
    expect(useAuthStore.getState().jwt).toBeNull();
    expect(useAuthStore.getState().initialized).toBe(false);
    await signedOut;
    expect(useAuthStore.getState().initialized).toBe(true);
    expect(sw.storage.selection?.owner).toBeNull();
    expect(sw.storage.device?.enabled).toBe(true);
    const restarted = serviceWorker({ storage: sw.storage });
    await restarted.push(sw.content);
    expect(restarted.showNotification).not.toHaveBeenCalled();
  });

  it('retries pending Dashboard revocation on online and only unlocks after both confirmations', async () => {
    const browser = mockedBrowser();
    const sw = serviceWorker();
    let localConfirmed = true;
    browser.forwardCommands(async (message) => message.type === 'depart' && message.next === null
      ? { local: localConfirmed, gateway: false }
      : sw.command(message));
    const { useAuthStore } = await import('@/stores/auth-store');
    useAuthStore.setState({ jwt, isAuthenticated: true, initialized: true, pushRevocationPending: false });
    await vi.waitFor(() => expect(browser.messages).toContainEqual({ type: 'sync', owner }));
    const normalLookups = browser.getRegistration.mock.calls.length;
    window.dispatchEvent(new Event('online'));
    expect(browser.getRegistration).toHaveBeenCalledTimes(normalLookups);
    expect(useAuthStore.getState().jwt).toBe(jwt);

    const retire = vi.fn(async () => Response.json({ confirmed: true }))
      .mockRejectedValueOnce(new Error('Offline at sign out'))
      .mockResolvedValueOnce(Response.json({ confirmed: false }, { status: 401 }));
    browser.fetcher.mockImplementation(async (path, options) => {
      if (path === '/team/api/logout') return Response.json({ ok: true });
      if (path === '/team/api/web-push' && JSON.parse(String(options.body)).action === 'retire') {
        return retire();
      }
      throw new Error(`Unexpected request: ${path}`);
    });
    await useAuthStore.getState().logout();
    expect(browser.fetcher).toHaveBeenCalledWith('/team/api/logout', expect.objectContaining({
      method: 'POST', headers: expect.objectContaining({ Authorization: `Bearer ${jwt}` }),
    }));
    expect(retire).toHaveBeenCalledOnce();
    expect(useAuthStore.getState().pushRevocationPending).toBe(true);
    expect(hasPendingPushDeparture()).toBe(true);

    window.dispatchEvent(new Event('online'));
    await vi.waitFor(() => expect(retire).toHaveBeenCalledTimes(2));
    expect(useAuthStore.getState().pushRevocationPending).toBe(true);

    localConfirmed = false;
    window.dispatchEvent(new Event('online'));
    await vi.waitFor(() => expect(JSON.parse(localStorage.getItem(`duduclaw-web-push-departure:${scope}`) ?? '{}').retired)
      .toBe(true));
    expect(useAuthStore.getState().pushRevocationPending).toBe(true);

    localConfirmed = true;
    window.dispatchEvent(new Event('online'));
    await vi.waitFor(() => expect(useAuthStore.getState().pushRevocationPending).toBe(false));
    expect(hasPendingPushDeparture()).toBe(false);
    const completedLookups = browser.getRegistration.mock.calls.length;
    const completedRequests = browser.fetcher.mock.calls.length;
    window.dispatchEvent(new Event('online'));
    expect(browser.getRegistration).toHaveBeenCalledTimes(completedLookups);
    expect(browser.fetcher).toHaveBeenCalledTimes(completedRequests);
  });

  const tab = (id: string, login: string | null, initialized = true, verified = true) => ({
    id, url: `${scope}inbox`, postMessage: vi.fn((_message: unknown, [port]: MessagePort[]) =>
      port.postMessage({ scope, owner: login, initialized, verified })),
  });

  it.each([[nextOwner, true, true], [null, true, true], [owner, false, true], [owner, true, false]] as const)(
    'suppresses a notification with a competing or unverified window (%s, %s, %s)',
    async (login, initialized, verified) => {
      const sw = serviceWorker({ clients: [tab('a', owner), tab('b', login, initialized, verified)] });
      await sw.push(sw.content);
      expect(sw.showNotification).not.toHaveBeenCalled();
      expect(sw.gateway).not.toHaveBeenCalled();
    },
  );

  it('blocks an uncontrolled B window even if it would reply', async () => {
    const other = tab('b', nextOwner);
    const sw = serviceWorker({ clients: [tab('a', owner)], uncontrolled: [other] });
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
    expect(other.postMessage).not.toHaveBeenCalled();
  });

  it('blocks a controlled window that cannot answer the owner query', async () => {
    const sw = serviceWorker({ clients: [{ ...tab('a', owner), postMessage: vi.fn() }] });
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
  });

  it('displays once to two verified same-owner windows and retains owner generation', async () => {
    const sw = serviceWorker({ clients: [tab('a', owner), tab('a2', owner)] });
    const secondLogin = await reserveOwnerIntent(scope);
    await expect(publishOwnerIntent(scope, secondLogin, owner, undefined, () => true)).resolves.toBe(true);
    expect(sw.storage.selection?.generation).toBe(1);
    await sw.push(sw.content);
    expect(sw.showNotification).toHaveBeenCalledOnce();
  });

  it('never revives a previous device when A signs in again after B', async () => {
    const sw = serviceWorker();
    const b = await reserveOwnerIntent(scope);
    const returning = await reserveOwnerIntent(scope);
    await publishOwnerIntent(scope, b, nextOwner, undefined, () => true);
    await publishOwnerIntent(scope, returning, owner, undefined, () => true);
    expect(sw.storage.selection?.generation).toBe(returning.sequence);
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
    expect(sw.gateway).toHaveBeenCalledOnce();
  });

  it('never reuses an old owner intent or active device after only owner storage is lost', async () => {
    const sw = serviceWorker();
    const old = await reserveOwnerIntent(scope);
    sw.storage.instance = undefined;
    const fresh = await reserveOwnerIntent(scope);
    expect(fresh.instance).not.toBe(old.instance);
    await expect(publishOwnerIntent(scope, old, nextOwner, undefined, () => true)).resolves.toBe(false);
    await expect(publishOwnerIntent(scope, fresh, owner, undefined, () => true)).resolves.toBe(true);
    // The numeric generation matches the old device, but the store instance does not.
    expect(sw.storage.selection?.generation).toBe(sw.storage.device?.generation);
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
    expect(sw.gateway).toHaveBeenCalledOnce();
  });

  it('suppresses bound pending devices, cleans them on expiry, and keeps zero-window background delivery', async () => {
    const sw = serviceWorker({ device: { ...activeDevice(), pending: true } });
    await sw.push(sw.content);
    expect(sw.showNotification).not.toHaveBeenCalled();
    expect(sw.gateway).not.toHaveBeenCalled();
    if (sw.storage.device) sw.storage.device.until = Date.now() - 1;
    await sw.push(sw.content);
    expect(sw.gateway).toHaveBeenCalledOnce();
    expect(sw.showNotification).not.toHaveBeenCalled();
    const confirmed = serviceWorker();
    await confirmed.push(confirmed.content);
    expect(confirmed.showNotification).toHaveBeenCalledOnce();
  });

  it('cleans an expired confirmed device and a development device without persisted ownership', async () => {
    const expired = serviceWorker({ device: { ...activeDevice(), until: Date.now() - 1 } });
    await expired.push(expired.content);
    expect(expired.gateway).toHaveBeenCalledOnce();
    expect(expired.showNotification).not.toHaveBeenCalled();
    const legacy = serviceWorker({ device: { id: deviceId, owner, enabled: true, proof } });
    legacy.storage.selection = null;
    const ticket = await reserveOwnerIntent(scope);
    await publishOwnerIntent(scope, ticket, owner, undefined, () => true);
    await expect(legacy.command({ type: 'sync', owner })).resolves.toEqual({ ready: true, id: null });
    expect(legacy.gateway).toHaveBeenCalledOnce();
    await legacy.push(legacy.content);
    expect(legacy.showNotification).not.toHaveBeenCalled();
  });
});
