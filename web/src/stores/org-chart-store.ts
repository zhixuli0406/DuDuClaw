import { useEffect } from 'react';
import { create } from 'zustand';
import { api, type OrgChartResult } from '@/lib/api';
import { buildCombinedOrgTree, type CombinedOrgTree } from '@/lib/org-combined';
import { subscribeInvalidations } from '@/lib/live-events';
import { useAuthStore } from './auth-store';
import { useSystemStore } from './system-store';

export type OrgChartLoadStatus = 'idle' | 'loading' | 'ready' | 'too_large' | 'error';
export interface OrgChartState {
  status: OrgChartLoadStatus;
  data: OrgChartResult | null;
  tree: CombinedOrgTree | null;
  error: unknown;
  load: () => Promise<void>;
  reset: () => void;
}
const empty = { status: 'idle' as const, data: null, tree: null, error: null };
let generation = 0;
let pending: Promise<void> | null = null;

/** Directory data only. Never use a chart node as an authorization grant. */
export const useOrgChartStore = create<OrgChartState>((set) => ({
  ...empty,
  reset: () => {
    generation += 1;
    pending = null;
    set(empty);
  },
  load: () => {
    if (pending) return pending;
    const ticket = generation;
    // Defer dispatch so the promise is published before any reentrant load.
    const request = Promise.resolve().then(async () => {
      if (ticket !== generation) return;
      try {
        const data = await api.org.chart();
        if (ticket !== generation) return;
        const tree = buildCombinedOrgTree(data);
        set({ data, tree, status: 'ready', error: null });
      } catch (error) {
        if (ticket !== generation) return;
        const tooLarge = !!error && typeof error === 'object' && 'code' in error && error.code === 'org_chart_too_large';
        set({ data: null, tree: null, status: tooLarge ? 'too_large' : 'error', error });
      }
    }).finally(() => { if (pending === request) pending = null; });
    pending = request;
    set({ data: null, tree: null, status: 'loading', error: null });
    return request;
  },
}));

useAuthStore.subscribe((next, prev) => {
  if (next.user !== prev.user || next.jwt !== prev.jwt || next.bindings !== prev.bindings) useOrgChartStore.getState().reset();
});
useSystemStore.subscribe((next, prev) => {
  if (next.status?.edition_profile !== prev.status?.edition_profile) useOrgChartStore.getState().reset();
});

/** P6 opts in for the enterprise chart; personal editions keep the legacy AI RPC. */
export function useOrgChart(enabled = true) {
  const state = useOrgChartStore();
  const user = useAuthStore(s => s.user);
  const jwt = useAuthStore(s => s.jwt);
  const bindings = useAuthStore(s => s.bindings);
  const edition = useSystemStore(s => s.status?.edition_profile);
  useEffect(() => {
    if (!enabled) return;
    void state.load();
    return subscribeInvalidations(['connection.ready', 'events_lost', 'agent.status_changed'], () => state.load(), state.reset);
  }, [enabled, user, jwt, bindings, edition, state.load, state.reset]);
  return { ...state, refresh: state.load };
}
