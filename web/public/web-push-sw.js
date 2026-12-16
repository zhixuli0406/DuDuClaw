/* global self, indexedDB */
'use strict';

const uuidV4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const validId = (id) => typeof id === 'string' && id.length === 36 && uuidV4.test(id);
const validProof = (proof) => typeof proof === 'string' && /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(proof);
const validOwner = (value) => typeof value === 'string' && value.length === 73
  && value.split(':').length === 2 && value.split(':').every(validId);
const scope = new URL(self.registration.scope);
const tagPrefix = 'duduclaw-member:';
const seenLifetime = 86400;
const deviceLifetime = 7 * 86400000;
const storageTimeout = 1000;
let operations = Promise.resolve();
const stopping = new Set();

function serialize(operation) {
  const next = operations.then(operation);
  operations = next.catch(() => {});
  return next;
}

function openState() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(`duduclaw-web-push:${scope.pathname}`, 1);
    let abandoned = false;
    const failed = (error) => {
      abandoned = true;
      clearTimeout(timer);
      reject(error);
    };
    const timer = setTimeout(() => failed(new Error('Push device database timed out')), storageTimeout);
    request.onupgradeneeded = () => {
      if (abandoned) {
        request.transaction.abort();
        return;
      }
      request.result.createObjectStore('device');
      request.result.createObjectStore('seen').createIndex('expires', 'expires');
    };
    request.onsuccess = () => {
      clearTimeout(timer);
      if (abandoned) request.result.close();
      else resolve(request.result);
    };
    request.onerror = () => failed(request.error);
    request.onblocked = () => failed(new Error('Push device database is blocked'));
  });
}

async function state(storeName, mode, operation) {
  const db = await openState();
  try {
    return await new Promise((resolve, reject) => {
      const tx = db.transaction(storeName, mode);
      const result = operation(tx.objectStore(storeName));
      const timer = setTimeout(() => {
        try { tx.abort(); } catch { /* Already finished. */ }
        reject(new Error('Push device transaction timed out'));
      }, storageTimeout);
      tx.oncomplete = () => { clearTimeout(timer); resolve(result.result); };
      tx.onabort = () => { clearTimeout(timer); reject(tx.error); };
    });
  } finally {
    db.close();
  }
}

const currentDevice = () => state('device', 'readonly', (store) => store.get('current'));
const writeDevice = (device) => state('device', 'readwrite', (store) => store.put(device, 'current'));
async function readBeforeTimeout(read) {
  let timer;
  try {
    return await Promise.race([read(), new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error('Push state read timed out')), storageTimeout);
    })]);
  } finally {
    clearTimeout(timer);
  }
}

function currentSelection() {
  return readBeforeTimeout(async () => {
    const response = await caches.match(new URL('.web-push-owner', scope).href, {
      cacheName: 'duduclaw-web-push-owners-v1',
    });
    if (!response) return;
    const stored = await response.json();
    if (stored.selection && validId(stored.instance)) return { ...stored.selection, instance: stored.instance };
  });
}

async function subscriptionFingerprint(endpoint) {
  const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(endpoint));
  return Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, '0')).join('');
}

async function hasBoundSubscription(device) {
  const subscription = await readBeforeTimeout(() => self.registration.pushManager.getSubscription());
  return !!subscription && device.subscription === await subscriptionFingerprint(subscription.endpoint);
}

function ownsDevice(selection, device) {
  return !!device && validOwner(selection?.owner) && selection.owner === device.owner
    && validId(selection.instance) && selection.instance === device.ownerStore
    && Number.isSafeInteger(selection.generation) && selection.generation > 0
    && selection.generation === device.generation;
}

function needsCleanup(selection, device) {
  return !!device && (!ownsDevice(selection, device) || device.stopped || stopping.has(device.id)
    || !Number.isSafeInteger(device.until) || device.until <= Date.now());
}

async function remember(device, id, now) {
  try {
    await state('seen', 'readwrite', (store) => {
      const expired = store.index('expires').openCursor(IDBKeyRange.upperBound(now));
      expired.onsuccess = () => {
        const cursor = expired.result;
        if (cursor) {
          cursor.delete();
          cursor.continue();
        }
      };
      return store.add({ expires: now + seenLifetime }, `${device}:${id}`);
    });
    return true;
  } catch {
    // Duplicate key or unavailable storage. Suppress the notification.
    return false;
  }
}

function inScope(url) {
  return url.protocol === 'https:' && url.origin === scope.origin
    && url.pathname.startsWith(scope.pathname);
}

function content(data) {
  if (!data || typeof data !== 'object' || Array.isArray(data) || Object.keys(data).length !== 4
    || data.type !== 'member_notification' || !validId(data.id) || !validId(data.device)
    || !Number.isSafeInteger(data.expires) || data.expires <= 0) return null;
  return data;
}

async function gatewayDevice(action, device) {
  if (!validId(device.id) || !validProof(device.proof)) return;
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), 5000);
  try {
    const response = await fetch(new URL('api/web-push', scope), {
      method: 'POST',
      credentials: 'omit',
      redirect: 'error',
      signal: abort.signal,
      headers: { 'Content-Type': 'application/json', 'X-DuDuClaw-CSRF': '1' },
      body: JSON.stringify({ action, id: device.id, proof: device.proof, scope: scope.pathname }),
    });
    if (response.ok) return await response.json();
  } finally {
    clearTimeout(timer);
  }
}

async function stopWithReceipt(device, remove = true) {
  if (device.id) stopping.add(device.id);
  const saved = writeDevice({ ...device, enabled: false, stopped: true });
  const provider = (async () => {
    if (!self.registration.pushManager) return;
    const subscription = await self.registration.pushManager.getSubscription();
    if (subscription && device.subscription && device.subscription !== await subscriptionFingerprint(subscription.endpoint)) return;
    if (subscription && !await subscription.unsubscribe() && await self.registration.pushManager.getSubscription()) {
      throw new Error('Browser subscription still present');
    }
  })();
  const gateway = (async () => {
    if (!device.id) return { confirmed: true };
    // The unpublished candidate used UUID proofs and a different DB path.
    // Its browser subscriptions are local cleanup only after upgrading.
    if (validId(device.proof)) return { confirmed: true };
    return gatewayDevice('revoke', device);
  })();
  const closeNotifications = (async () => {
    const notifications = await self.registration.getNotifications();
    for (const notification of notifications) {
      if (notification.tag.startsWith(tagPrefix) && notification.data?.device === device.id) notification.close();
    }
  })();
  const [server, browser, closed, local] = await Promise.allSettled([gateway, provider, closeNotifications, saved]);
  const persisted = local.status === 'fulfilled' && await currentDevice().then((row) =>
    !!row && row.stopped === true && row.id === device.id && row.attempt === device.attempt, () => false);
  const nativeGone = browser.status === 'fulfilled' && await readBeforeTimeout(async () => {
    const subscription = await self.registration.pushManager?.getSubscription();
    return !subscription || (device.subscription && device.subscription !== await subscriptionFingerprint(subscription.endpoint));
  }).catch(() => false);
  const receipt = { local: (persisted || nativeGone) && closed.status === 'fulfilled',
    gateway: server.status === 'fulfilled' && server.value?.confirmed === true,
    retired: server.status === 'fulfilled' && server.value?.session_retired === true,
    nativeGone: !!nativeGone, empty: false };
  if (persisted) stopping.delete(device.id);
  if (remove && receipt.local && receipt.gateway && nativeGone) {
    try {
      await state('device', 'readwrite', (store) => store.delete('current'));
      stopping.delete(device.id);
    } catch { /* The independently verified stop still holds. */ }
  }
  return receipt;
}

async function stop(device) {
  const receipt = await stopWithReceipt(device);
  return receipt.local && receipt.gateway && receipt.nativeGone;
}

async function windowClients(includeUncontrolled = false) {
  return (await self.clients.matchAll({ type: 'window', includeUncontrolled }))
    .filter((client) => inScope(new URL(client.url)));
}

async function command(data, source) {
  const device = await currentDevice();
  if (data.type === 'stop' && validId(data.id)) {
    return device?.id === data.id ? stop(device) : true;
  }
  if (data.type === 'depart' && (data.next === null || validOwner(data.next))) {
    if (!device) {
      const absent = !await readBeforeTimeout(() => self.registration.pushManager?.getSubscription());
      return { local: absent, gateway: absent, empty: absent };
    }
    if (device.owner === data.next && !device.stopped) {
      const selection = await currentSelection();
      if (ownsDevice(selection, device)) {
        const replacing = validOwner(data.owner) && data.owner !== data.next;
        const retained = !replacing || (device.enabled && !device.pending && await hasBoundSubscription(device)
          && (await gatewayDevice('verify', device))?.active === true);
        return { local: retained, gateway: retained && !replacing, empty: false };
      }
      if (!device.ownerStore) return stopWithReceipt(device);
      return false;
    }
    const exact = validId(data.instance) && Number.isSafeInteger(data.generation);
    if (validOwner(data.owner) && device.owner !== data.owner) {
      const selection = await currentSelection();
      const replacement = ownsDevice(selection, device) && device.enabled && !device.pending
        && await hasBoundSubscription(device) && (await gatewayDevice('verify', device))?.active === true;
      // The registration has only the newer bound endpoint. Do not unsubscribe
      // it or turn that fact into a Gateway receipt for the departing owner.
      return { local: replacement, gateway: false };
    }
    if (!validOwner(data.owner)
      || (exact && (device.ownerStore !== data.instance || device.generation !== data.generation))) return false;
    if (data.authenticated !== true) {
      const selection = await currentSelection();
      if (!exact || !selection || selection.instance !== data.instance
        || !Number.isSafeInteger(data.sequence) || selection.intent > data.sequence) return false;
    }
    const receipt = await stopWithReceipt(device, false);
    const ownerDenies = await currentSelection().then((selection) => !ownsDevice(selection, device), () => false);
    return { ...receipt, local: receipt.local || ownerDenies, gateway: !!device.id && receipt.gateway };
  }
  if (data.type === 'stop-owner' && validOwner(data.owner) && validId(data.instance)
    && Number.isSafeInteger(data.generation)) {
    // Cache publication failed. The ticket captured this generation before
    // authentication began. A replacement owner's device cannot match it.
    return device?.owner === data.owner && device.ownerStore === data.instance
      && device.generation === data.generation ? stop(device) : true;
  }
  const selection = await currentSelection();
  if (data.type === 'sync' && (data.owner === null || validOwner(data.owner))) {
    // The document has already committed its verified intent in Cache Storage.
    // A delayed message or a reloaded client can only reconcile that decision.
    if (needsCleanup(selection, device)) {
      const cleaned = await stop(device);
      return { ready: cleaned && (await currentSelection())?.owner === data.owner, id: null };
    }
    if (selection?.owner !== data.owner) return { ready: false, id: null };
    if (!device) return { ready: true, id: null };
    if (!device.pending) return { ready: true, id: device.id };
    const resume = !device.id && device.client === source.id && device.attempt === data.attempt;
    return { ready: resume, id: null };
  }
  if (data.type === 'begin' && validOwner(data.owner) && validId(data.attempt)) {
    if (selection?.owner !== data.owner || !Number.isSafeInteger(selection.generation)) {
      return { ready: false, granted: false };
    }
    if (device) {
      // Same-account concurrent clicks may share a browser subscription.
      // A losing tab cannot unsubscribe or revoke the winning tab's slot.
      if (needsCleanup(selection, device)) {
        return { ready: await stop(device), granted: false };
      }
      if (device.pending && !device.id && device.owner === data.owner
        && device.client === source.id && device.attempt === data.attempt) return { ready: true, granted: true };
      return { ready: false, granted: false };
    }
    await writeDevice({ attempt: data.attempt, client: source.id, owner: data.owner,
      ownerStore: selection.instance, generation: selection.generation, pending: true,
      until: Date.now() + 5 * 60000, enabled: false });
    return { ready: true, granted: true };
  }
  if (data.type === 'bind' && device?.pending && !needsCleanup(selection, device)
    && device.client === source.id
    && device.attempt === data.attempt && device.until > Date.now()
    && validId(data.id) && validProof(data.proof) && (!device.id || device.id === data.id)
    && typeof data.endpoint === 'string') {
    const subscription = await self.registration.pushManager.getSubscription();
    if (subscription?.endpoint !== data.endpoint) return false;
    const until = Math.min(subscription.expirationTime ?? Infinity, Date.now() + deviceLifetime);
    if (!Number.isSafeInteger(until) || until <= Date.now()) return false;
    const fingerprint = await subscriptionFingerprint(subscription.endpoint);
    await writeDevice({ ...device, id: data.id, proof: data.proof, validUntil: until, enabled: true, subscription: fingerprint });
    return true;
  }
  if (data.type === 'confirm' && device?.enabled && !needsCleanup(selection, device)
    && device.client === source.id
    && device.attempt === data.attempt && device.id === data.id) {
    if (device.pending) {
      if (!Number.isSafeInteger(device.validUntil) || device.validUntil <= Date.now()) return false;
      await writeDevice({ ...device, pending: false, until: device.validUntil });
    }
    return true;
  }
  if (data.type === 'abort' && validId(data.attempt)) {
    if (!device?.pending || device.attempt !== data.attempt || device.client !== source.id) return true;
    const fallback = !device.id && validId(data.id) && validProof(data.proof) ? { id: data.id, proof: data.proof } : {};
    return stop({ ...device, ...fallback });
  }
  return false;
}

self.addEventListener('install', (event) => event.waitUntil(self.skipWaiting()));
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));

self.addEventListener('message', (event) => {
  const port = event.ports[0];
  if (!port || !event.source?.url || !inScope(new URL(event.source.url)) || !event.data) return;
  event.waitUntil(serialize(() => command(event.data, event.source))
    .then((result) => port.postMessage({ result }), () => port.postMessage({ result: false })));
});

self.addEventListener('pushsubscriptionchange', (event) => {
  event.waitUntil(serialize(async () => {
    const device = await currentDevice();
    if (device) await stopWithReceipt(device, false);
  }));
});

self.addEventListener('push', (event) => {
  event.waitUntil(serialize(async () => {
    if (scope.protocol !== 'https:') return;
    let parsed;
    try {
      if (!event.data || event.data.text().length > 256) return;
      parsed = event.data.json();
    } catch {
      return;
    }
    const now = Math.floor(Date.now() / 1000);
    const data = content(parsed);
    if (!data || data.expires <= now || data.expires > now + 3600) return;
    const device = await currentDevice();
    const selection = await currentSelection();
    if (needsCleanup(selection, device)) {
      await stopWithReceipt(device, false);
      return;
    }
    if (!device?.enabled || device.pending || device.id !== data.device || !await hasBoundSubscription(device)
      || !(await matchingWindows(selection)).allowed
      || (await gatewayDevice('verify', device))?.active !== true
      || !await remember(device.id, data.id, now)
      || needsCleanup(await currentSelection(), device)) return;
    const language = self.navigator.language?.toLowerCase();
    const message = language?.startsWith('zh') ? '你有一則新通知'
      : language?.startsWith('ja') ? '新しい通知があります' : 'You have a new notification';
    await self.registration.showNotification('DuDuClaw', {
      body: message,
      tag: tagPrefix + data.id,
      icon: new URL('assets/web-push-192.png', scope).href,
      data,
    });
  }).catch(() => {}));
});

function queryOwner(client) {
  return new Promise((resolve) => {
    const channel = new MessageChannel();
    const finish = (match) => {
      clearTimeout(timer);
      channel.port1.close();
      resolve(match);
    };
    const timer = setTimeout(() => finish(null), 500);
    channel.port1.onmessage = (event) => finish(event.data ?? null);
    try {
      client.postMessage({ type: 'duduclaw-web-push-owner', scope: scope.href }, [channel.port2]);
    } catch {
      finish(null);
    }
  });
}

async function matchingWindows(selection) {
  const [windows, controlled] = await Promise.all([windowClients(true), windowClients()]);
  const controlledIds = new Set(controlled.map((client) => client.id));
  if (windows.some((client) => !controlledIds.has(client.id))) return { allowed: false };
  const sessions = await Promise.all(windows.map(queryOwner));
  let existing;
  for (const [index, client] of windows.entries()) {
    const session = sessions[index];
    if (!session?.initialized || !session.verified || session.scope !== scope.href
      || session.owner !== selection.owner) return { allowed: false };
    existing ??= client;
  }
  const queriedIds = new Set(windows.map((client) => client.id));
  if ((await windowClients(true)).some((client) => !queriedIds.has(client.id))) return { allowed: false };
  return { allowed: true, existing };
}

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil(serialize(async () => {
    const raw = content(event.notification.data);
    if (scope.protocol !== 'https:' || !raw || event.notification.tag !== tagPrefix + raw.id) return;
    const device = await currentDevice();
    const selection = await currentSelection();
    if (needsCleanup(selection, device)) {
      await stopWithReceipt(device, false);
      return;
    }
    if (!device?.enabled || device.pending || device.id !== raw.device || !await hasBoundSubscription(device)) return;
    const target = new URL('inbox', scope);
    target.searchParams.set('item', `notification:${raw.id}`);
    if (!inScope(target)) return;
    const { allowed, existing } = await matchingWindows(selection);
    if (!allowed || (await gatewayDevice('verify', device))?.active !== true
      || needsCleanup(await currentSelection(), device)) return;
    if (existing) {
      const navigated = await existing.navigate(target.href);
      if (navigated) {
        await navigated.focus();
        return;
      }
    }
    await self.clients.openWindow(target.href);
  }).catch(() => {}));
});
