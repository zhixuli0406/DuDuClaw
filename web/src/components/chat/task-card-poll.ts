import { useSyncExternalStore } from 'react';
import { api, type TaskInfo } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';

type State = { tasks?: TaskInfo[]; loading: boolean; error?: unknown };
let state: State = { loading: true };
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | undefined;
let unsubscribeAuth: (() => void) | undefined;
let generation = 0;
let pending: Promise<void> | undefined;
const emit = () => listeners.forEach(listener => listener());
async function poll() {
  if (pending) return pending;
  const current = generation;
  const request = (async () => {
    try {
      const result = await api.tasks.list();
      if (current === generation) state = { tasks: result.tasks, loading: false };
    } catch (error) {
      if (current === generation) state = { error, loading: false };
    } finally {
      if (current === generation) { pending = undefined; emit(); }
    }
  })();
  pending = request;
  return request;
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  if (listeners.size === 1) {
    void poll();
    timer = setInterval(() => void poll(), 30_000);
    unsubscribeAuth = useAuthStore.subscribe(() => {
      // Never reuse another account's visibility or an old binding snapshot.
      generation++; pending = undefined; state = { loading: true }; emit(); void poll();
    });
  }
  return () => {
    listeners.delete(listener);
    if (!listeners.size) {
      clearInterval(timer); unsubscribeAuth?.();
      generation++; pending = undefined; state = { loading: true };
    }
  };
}
export function useTaskCardPoll() {
  return { ...useSyncExternalStore(subscribe, () => state), retry: () => { void poll(); } };
}
