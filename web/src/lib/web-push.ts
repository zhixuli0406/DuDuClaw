import { dashboardBasePath, dashboardEndpoint } from '@/lib/dashboard-base';
import { publishOwnerIntent, reserveOwnerIntent, type OwnerAttempt } from '@/lib/web-push-owner';

const uuidV4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const cleanupProof = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;

export class PushCleanupPending extends Error {}
class PushReservationPending extends PushCleanupPending {}

interface OwnerTransition {
  intent: Promise<OwnerAttempt | null>;
  scope: string;
  owner: string | null;
  expected?: string;
  settled: boolean;
  confirmed: boolean;
  isCurrent: () => boolean;
  departingJwt?: string;
  departure?: Departure;
}

interface Departure { id: string; owner?: string; instance?: string; generation?: number; authenticated?: boolean; retired?: boolean }

let ownerTransition: OwnerTransition | undefined;
let retryEnrollment: { owner: string; scope: string; attempt: string } | undefined;

/** Only a local binding guard. The gateway validates the original bearer and session. */
export function pushOwner(jwt: string | null, requireFresh = true): string | null {
  if (!jwt) return null;
  try {
    const payload = jwt.split('.')[1].replace(/-/g, '+').replace(/_/g, '/');
    const claims = JSON.parse(atob(payload)) as { sub?: unknown; jti?: unknown; exp?: unknown };
    if (typeof claims.sub === 'string' && uuidV4.test(claims.sub)
      && typeof claims.jti === 'string' && uuidV4.test(claims.jti)
      && (!requireFresh || (typeof claims.exp === 'number' && claims.exp > Date.now() / 1000))) {
      return `${claims.sub}:${claims.jti}`;
    }
  } catch { /* invalid or legacy dashboard token */ }
  return null;
}

export function browserPushCapability(): 'available' | 'install' | 'unsupported' {
  if (!window.isSecureContext || window.location.protocol !== 'https:') return 'unsupported';
  const appleMobile = /iPhone|iPad|iPod/.test(navigator.userAgent)
    || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
  const standalone = window.matchMedia('(display-mode: standalone)').matches
    || (navigator as Navigator & { standalone?: boolean }).standalone === true;
  if (appleMobile && !standalone) return 'install';
  return 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window
    ? 'available' : 'unsupported';
}

function workerScope(): string {
  return new URL(dashboardBasePath(), window.location.origin).href;
}

function departureKey(): string { return `duduclaw-web-push-departure:${workerScope()}`; }

function storedDeparture(): Departure | undefined {
  try {
    const value = JSON.parse(localStorage.getItem(departureKey()) ?? 'null') as Departure | null;
    if (value && uuidV4.test(value.id)) return value;
  } catch { /* An unavailable marker cannot serve as a receipt. */ }
}

export function hasPendingPushDeparture(): boolean { return !!storedDeparture(); }

function keepDeparture(change: OwnerTransition, departure: Omit<Departure, 'id'>): Departure {
  const current = storedDeparture() ?? change.departure;
  if (current) return current;
  const record = { ...departure, id: crypto.randomUUID() };
  try { localStorage.setItem(departureKey(), JSON.stringify(record)); } catch { /* Keep this page locked. */ }
  return record;
}

function finishDeparture(departure?: Departure): void {
  if (departure && storedDeparture()?.id === departure.id) {
    try { localStorage.removeItem(departureKey()); } catch { /* Retain the retry marker. */ }
  }
}

function saveRetirement(departure?: Departure): void {
  if (departure && storedDeparture()?.id === departure.id) {
    try { localStorage.setItem(departureKey(), JSON.stringify({ ...departure, retired: true })); }
    catch { /* The Gateway can confirm the retirement again. */ }
  }
}

async function existingWorker(): Promise<ServiceWorkerRegistration | undefined> {
  if (!window.isSecureContext || window.location.protocol !== 'https:' || !('serviceWorker' in navigator)) return;
  const scope = workerScope();
  const registration = await navigator.serviceWorker.getRegistration(scope);
  if (registration?.scope === scope
    && registration.active?.scriptURL === new URL('web-push-sw.js', scope).href) return registration;
}

async function installWorker(): Promise<ServiceWorkerRegistration> {
  const scope = workerScope();
  const script = new URL('web-push-sw.js', scope).href;
  const existing = await navigator.serviceWorker.getRegistration(scope);
  if (existing?.scope === scope && [existing.installing, existing.waiting, existing.active]
    .some((worker) => worker && worker.scriptURL !== script)) {
    throw new Error('Another service worker owns this scope');
  }
  const registration = await navigator.serviceWorker.register(script, { scope, updateViaCache: 'none' });
  if (registration.scope !== scope) throw new Error('Invalid push worker scope');
  if (registration.active?.scriptURL === script && registration.active.state === 'activated') return registration;
  const worker = registration.installing ?? registration.waiting ?? registration.active;
  if (!worker || worker.scriptURL !== script) throw new Error('Push worker unavailable');
  await new Promise<void>((resolve, reject) => {
    const finish = (error?: Error) => {
      clearTimeout(timer);
      worker.removeEventListener('statechange', verify);
      if (error) reject(error); else resolve();
    };
    const verify = () => {
      if (worker.state === 'activated') finish();
      else if (worker.state === 'redundant') finish(new Error('Push worker unavailable'));
    };
    const timer = setTimeout(() => finish(new Error('Push worker timed out')), 8000);
    worker.addEventListener('statechange', verify);
    verify();
  });
  return registration;
}

function command<T>(registration: ServiceWorkerRegistration, payload: object): Promise<T> {
  return new Promise((resolve, reject) => {
    const active = registration.active;
    if (!active) {
      reject(new Error('Push worker unavailable'));
      return;
    }
    const channel = new MessageChannel();
    const timer = setTimeout(() => {
      channel.port1.close();
      reject(new Error('Push worker timed out'));
    }, 12000);
    channel.port1.onmessage = (event) => {
      clearTimeout(timer);
      channel.port1.close();
      resolve(event.data.result as T);
    };
    try {
      active.postMessage(payload, [channel.port2]);
    } catch (error) {
      clearTimeout(timer);
      channel.port1.close();
      channel.port2.close();
      reject(error);
    }
  });
}

export function beginPushOwnerIntent(): Promise<OwnerAttempt | null> {
  if (typeof window === 'undefined' || !window.isSecureContext || window.location.protocol !== 'https:'
    || !('serviceWorker' in navigator) || !navigator.locks || typeof caches === 'undefined') return Promise.resolve(null);
  let fallback: OwnerAttempt | null = null;
  return reserveOwnerIntent(workerScope(), (ticket) => { fallback = { ...ticket, sequence: null }; })
    .catch(() => fallback);
}

async function commitOwner(change: OwnerTransition): Promise<boolean> {
  const intent = await change.intent;
  if (!intent || intent.sequence === null || ownerTransition !== change || !change.isCurrent()) return false;
  change.settled = await publishOwnerIntent(change.scope, intent, change.owner, change.expected,
    () => ownerTransition === change && change.isCurrent());
  return change.settled;
}

async function sendOwnerTransition(change: OwnerTransition): Promise<boolean> {
  const registration = await existingWorker().catch(() => false as const);
  if (ownerTransition !== change || !change.isCurrent()) return false;
  if (registration === false) {
    change.departure = keepDeparture(change, { owner: change.expected,
      authenticated: !!change.departingJwt && change.expected !== change.owner });
    return false;
  }
  if (!registration) {
    await commitOwner(change).catch(() => false);
    if (change.departure?.authenticated && !change.departure.retired) {
      if (!change.departingJwt || change.expected !== change.departure.owner) return false;
      const retired = await request<{ confirmed: boolean }>(change.departingJwt, { action: 'retire', scope: dashboardBasePath() })
        .then((receipt) => receipt.confirmed === true, () => false);
      if (!retired || ownerTransition !== change || !change.isCurrent()) return false;
      change.departingJwt = undefined;
    }
    finishDeparture(change.departure);
    change.confirmed = true;
    return true;
  }
  const ticket = await change.intent;
  const captured = ticket?.previous;
  if (ownerTransition !== change || !change.isCurrent()) return false;
  const previous = change.departure?.owner ?? change.expected ?? captured?.owner;
  const bound = captured?.owner && captured.owner === previous ? captured : undefined;
  const instance = change.departure?.instance ?? (bound ? ticket?.instance : undefined);
  const generation = change.departure?.generation ?? bound?.generation;
  const retiring = !!change.departingJwt && !!change.expected
    && change.expected === previous && previous !== change.owner;
  if (!change.departure && (!ticket || previous !== change.owner)) {
    change.departure = keepDeparture(change, { owner: previous ?? undefined, instance, generation,
      authenticated: retiring });
  }
  const publication = commitOwner(change).catch(() => false);
  const credential = retiring ? change.departingJwt : undefined;
  const retirement = credential
    ? request<{ confirmed: boolean }>(credential, { action: 'retire', scope: dashboardBasePath() })
      .then((receipt) => receipt.confirmed === true, () => false)
    : Promise.resolve(false);
  const departure = command<{ local: boolean; gateway: boolean; retired?: boolean } | false>(registration, {
    type: 'depart', owner: previous, next: change.owner,
    instance, generation, authenticated: retiring || change.departure?.authenticated === true,
    sequence: ticket?.sequence,
  }).catch(() => false as const);
  const [, retired, device] = await Promise.all([publication, retirement, departure]);
  if (ownerTransition !== change || !change.isCurrent()) return false;

  if (retired || (device && device.retired)) saveRetirement(change.departure);
  const stored = storedDeparture();
  const retirementReceipt = stored?.id === change.departure?.id && stored?.retired === true;
  const requireRetirement = retiring || change.departure?.authenticated === true;
  if (!device || !device.local || !(requireRetirement ? retired || device.retired || retirementReceipt : device.gateway)) return false;
  change.departingJwt = undefined;
  finishDeparture(change.departure);
  change.confirmed = true;
  void command(registration, { type: 'sync', owner: change.owner }).catch(() => {});
  return true;
}

export function reconcilePushOwner(
  owner: string | null, intent: Promise<OwnerAttempt | null>, expected?: string, isCurrent = () => true, departingJwt?: string,
): Promise<boolean> {
  const change: OwnerTransition = {
    intent, scope: workerScope(), owner, expected, settled: false, confirmed: false, isCurrent, departingJwt,
    departure: storedDeparture(),
  };
  ownerTransition = change;
  retryEnrollment = undefined;
  return sendOwnerTransition(change);
}

export function retryPushOwner(): Promise<boolean | null> {
  if (!ownerTransition?.isCurrent()) return Promise.resolve(null);
  if (!ownerTransition.settled) {
    // A failed reservation cannot become a winner later. Resolve a fresh
    // snapshot for the still-current transition while preserving its target.
    ownerTransition.intent = beginPushOwnerIntent();
  }
  return sendOwnerTransition(ownerTransition);
}

export function answerPushOwnerQueries(readSession: () => { owner: string | null; initialized: boolean }): void {
  if (typeof navigator === 'undefined' || !('serviceWorker' in navigator)) return;
  navigator.serviceWorker.addEventListener('message', (event) => {
    if (event.data?.type !== 'duduclaw-web-push-owner' || !event.ports[0]) return;
    const scope = workerScope();
    const source = event.source;
    if (event.data.scope !== scope || !source || !('scriptURL' in source)
      || source.scriptURL !== new URL('web-push-sw.js', scope).href) return;
    const session = readSession();
    const change = ownerTransition?.owner === session.owner ? ownerTransition : undefined;
    event.ports[0].postMessage({ scope, ...session, verified: !!change?.settled && change.confirmed });
  });
}

interface Status {
  active: boolean;
  public_key: string;
  scope: string;
}

class PushRequestError extends Error {
  constructor(readonly status: number) { super('Web Push unavailable'); }
}

async function request<T>(jwt: string, data: object): Promise<T> {
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), 8000);
  try {
    const response = await fetch(dashboardEndpoint('/api/web-push'), {
      method: 'POST',
      credentials: 'omit',
      redirect: 'error',
      signal: abort.signal,
      headers: {
        'Authorization': `Bearer ${jwt}`, 'Content-Type': 'application/json', 'X-DuDuClaw-CSRF': '1',
      },
      body: JSON.stringify(data),
    });
    if (!response.ok) throw new PushRequestError(response.status);
    return await response.json() as T;
  } finally {
    clearTimeout(timer);
  }
}

export interface PushDevice {
  registration: ServiceWorkerRegistration;
  publicKey: Uint8Array<ArrayBuffer>;
  id: string | null;
  owner: string;
}

export async function prepareBrowserPush(jwt: string, isCurrent: () => boolean): Promise<PushDevice> {
  if (hasPendingPushDeparture()) throw new PushCleanupPending();
  const owner = pushOwner(jwt);
  if (!owner) throw new Error('No dashboard session');
  const status = await request<Status>(jwt, { action: 'status' });
  if (!isCurrent() || status.scope !== dashboardBasePath() || !/^[A-Za-z0-9_-]{87}$/.test(status.public_key)) {
    throw new Error('Invalid Web Push configuration');
  }
  const registration = await installWorker();
  if (!isCurrent()) throw new Error('Dashboard session changed');
  if (ownerTransition?.owner === owner && !ownerTransition.settled) {
    await commitOwner(ownerTransition).catch(() => {});
    if (!ownerTransition?.settled) throw new PushCleanupPending();
  }
  if (!isCurrent()) throw new Error('Dashboard session changed');
  const local = await command<{ id: string | null; ready: boolean } | false>(registration, {
    type: 'sync', owner,
    attempt: retryEnrollment?.owner === owner && retryEnrollment.scope === registration.scope
      ? retryEnrollment.attempt : undefined,
  });
  if (!isCurrent()) throw new Error('Dashboard session changed');
  if (!local || !local.ready) throw new PushCleanupPending();
  const browserSubscription = await registration.pushManager.getSubscription();
  let id = local.id;
  if (id) {
    const stored = await request<Status>(jwt, { action: 'status', id });
    if (!isCurrent()) throw new Error('Dashboard session changed');
    if (!stored.active || stored.public_key !== status.public_key || !browserSubscription || Notification.permission === 'denied') {
      if (!await command<boolean>(registration, { type: 'stop', id })) throw new PushCleanupPending();
      id = null;
    }
  }
  const publicKey = Uint8Array.from(atob(status.public_key.replace(/-/g, '+').replace(/_/g, '/')),
    (char) => char.charCodeAt(0));
  return { registration, publicKey, id, owner };
}

export async function enableBrowserPush(device: PushDevice, jwt: string, isCurrent: () => boolean): Promise<string> {
  if (hasPendingPushDeparture()) throw new PushCleanupPending();
  if (device.id || !isCurrent()) throw new Error('Invalid push device');
  // Call synchronously from the Inbox click while the browser's transient
  // activation is live. This is the only operation that may prompt consent.
  const subscription = await device.registration.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: device.publicKey,
  });
  const scope = device.registration.scope;
  const attempt = retryEnrollment?.owner === device.owner && retryEnrollment.scope === scope
    ? retryEnrollment.attempt : crypto.randomUUID();
  let allocated: { id: string; proof: string } | undefined;
  try {
    if (!isCurrent()) throw new Error('Dashboard session changed');
    const slot = await command<{ ready: boolean; granted: boolean } | false>(device.registration, {
      type: 'begin', attempt, owner: device.owner,
    });
    if (!slot || !slot.granted) {
      if (!slot || !slot.ready) throw new PushCleanupPending();
      throw new Error('The previous browser subscription was closed. Try enabling again.');
    }
    if (!isCurrent()) throw new Error('Dashboard session changed');
    retryEnrollment = { owner: device.owner, scope, attempt };
    const reserve = () => request<{ id: string; proof: string }>(jwt, { action: 'reserve', attempt });
    const retryable = (error: unknown) => isCurrent()
      && (!(error instanceof PushRequestError) || error.status === 429 || error.status >= 500);
    const reserved = await reserve().catch(async (error: unknown) => {
      if (!retryable(error)) throw error;
      if (error instanceof PushRequestError && error.status === 429) throw new PushReservationPending();
      return await reserve().catch((second: unknown) => {
        if (retryable(second)) throw new PushReservationPending();
        throw second;
      });
    });
    if (!uuidV4.test(reserved.id) || !cleanupProof.test(reserved.proof)) throw new Error('Invalid device reservation');
    allocated = reserved;
    if (!isCurrent()) throw new Error('Dashboard session changed');
    const { id, proof } = reserved;
    if (!await command<boolean>(device.registration, { type: 'bind', attempt, id, proof, endpoint: subscription.endpoint })
      || !isCurrent()) throw new Error('Device enrollment interrupted');
    const json = subscription.toJSON();
    const expiration_time = typeof json.expirationTime === 'number' ? Math.floor(json.expirationTime) : null;
    const response = await request<{ active: boolean }>(jwt, {
      action: 'activate', id, attempt, endpoint: subscription.endpoint, p256dh: json.keys?.p256dh, auth: json.keys?.auth,
      expiration_time,
    }).catch(async (error: unknown) => {
      if (!isCurrent()) throw error;
      // Recover a committed activation whose HTTP response was lost.
      return await request<Status>(jwt, { action: 'status', id });
    });
    if (!response.active || !isCurrent()) throw new Error('Device enrollment interrupted');
    const confirm = () => command<boolean>(device.registration, { type: 'confirm', attempt, id });
    if (!await confirm().catch(confirm) || !isCurrent()) throw new Error('Device enrollment interrupted');
    if (retryEnrollment?.attempt === attempt) retryEnrollment = undefined;
    return id;
  } catch (error) {
    if (error instanceof PushReservationPending && isCurrent()) throw error;
    if (retryEnrollment?.attempt === attempt) retryEnrollment = undefined;
    // Abort only our unfinished slot. A losing tab and an ambiguous reply
    // from a completed enrollment must leave the winning subscription alone.
    if (!await command<boolean>(device.registration, { type: 'abort', attempt, ...allocated }).catch(() => false)) {
      throw new PushCleanupPending();
    }
    throw error;
  }
}

export async function disableBrowserPush(device: PushDevice): Promise<void> {
  if (!device.id || !await command<boolean>(device.registration, { type: 'stop', id: device.id })) {
    throw new PushCleanupPending();
  }
}
