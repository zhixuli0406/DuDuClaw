// Owner decisions must survive an IndexedDB failure in the device store.
// The worker reads this same scope-local Cache Storage record.
type Selection = { owner: string | null; intent: number; generation: number };
type OwnerState = { instance: string; counter: number; selection?: Selection };
export type OwnerIntent = { instance: string; sequence: number; previous?: Selection };
export type OwnerAttempt = Omit<OwnerIntent, 'sequence'> & { sequence: number | null };

const cacheName = 'duduclaw-web-push-owners-v1';
const ownerTimeout = 1000;

async function updateOwnerState<T>(
  scope: string,
  update: (state: OwnerState) => { state?: OwnerState; result: T },
): Promise<T> {
  // Cache has no compare-and-swap. Serialize writers across Dashboard tabs.
  const deadline = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const updateUnderLock = navigator.locks.request(`duduclaw-web-push-owner:${scope}`, {
      signal: deadline.signal,
    }, async () => {
      const key = new URL('.web-push-owner', scope).href;
      const cache = await caches.open(cacheName);
      const stored = await cache.match(key);
      const previous: OwnerState = stored ? await stored.json() : { instance: crypto.randomUUID(), counter: 0 };
      if (deadline.signal.aborted) throw deadline.signal.reason;
      const { state, result } = update(previous);
      if (state) await cache.put(key, new Response(JSON.stringify(state)));
      return result;
    });
    return await Promise.race([updateUnderLock, new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        const error = new Error('Push owner storage timed out');
        deadline.abort(error);
        reject(error);
      }, ownerTimeout);
    })]);
  } finally {
    clearTimeout(timer);
  }
}

export function reserveOwnerIntent(scope: string, captured?: (ticket: OwnerIntent) => void): Promise<OwnerIntent> {
  return updateOwnerState(scope, (state) => {
    const next = state.counter + 1;
    if (!Number.isSafeInteger(next) || next <= 0) throw new Error('Invalid push owner sequence');
    const result = { instance: state.instance, sequence: next, previous: state.selection };
    captured?.(result);
    return { state: { ...state, counter: next }, result };
  });
}

export function publishOwnerIntent(
  scope: string, ticket: OwnerAttempt, owner: string | null,
  expected: string | undefined, isCurrent: () => boolean,
): Promise<boolean> {
  return updateOwnerState(scope, (state) => {
    const previous = state.selection;
    const intent = ticket.sequence;
    if (!isCurrent() || ticket.instance !== state.instance || intent === null
      || !Number.isSafeInteger(intent) || intent <= 0 || intent > state.counter) return { result: false };
    if (previous && previous.intent >= intent) return { result: previous.owner === owner };
    if (previous && expected !== undefined && previous.owner !== expected && previous.owner !== owner) {
      return { result: false };
    }
    const generation = previous?.owner === owner ? previous.generation : intent;
    return { state: { ...state, selection: { owner, intent, generation } }, result: true };
  });
}
