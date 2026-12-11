import { useAuthStore } from '@/stores/auth-store';
import { hasMinRole } from '@/lib/roles';
import { useProductPolicy } from '@/lib/product-policy';
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type BrainCatalog } from '@/lib/api';

export interface AvailableModel {
  id: string;
  label: string;
  type: 'cloud' | 'local';
  provider?: string;
  runtime?: string;
  reasoning_levels?: string[];
  vendor?: string;
  has_account?: boolean;
  account_count?: number;
  tier?: { id: string; label: string } | null;
  within_cap?: boolean;
  /** Discovery source: live_api / cli_catalog / cli_bundled / cli_probe / help_parse / pty_probe / fallback. */
  source?: string;
  /** RFC3339 timestamp of the last probe for this provider. */
  fetched_at?: string;
  file?: string;
  size_bytes?: number;
}

export interface AvailableModelsResult {
  brainCatalog?: BrainCatalog;
  models: AvailableModel[];
  loading: boolean;
  /** Non-null when the model list could not be fetched — UI must degrade to
   *  manual input, never fabricate a list. */
  error: string | null;
  /** RFC3339 timestamp of the whole discovery run (null until first fetch). */
  discoveredAt: string | null;
  /** True while a manual `models.refresh` re-probe is in flight. */
  refreshing: boolean;
  /** Force a live re-probe of every provider, bypassing the local cache. */
  refresh: () => Promise<void>;
}

interface Snapshot {
  brainCatalog?: BrainCatalog;
  models: AvailableModel[];
  discoveredAt: string | null;
}

const TTL_MS = 60_000;
const caches = new Map<string, { at: number; snapshot: Snapshot }>();
const inflights = new Map<string, Promise<Snapshot>>();

function isFresh(key: string): boolean {
  const cache = caches.get(key);
  return !!cache && Date.now() - cache.at < TTL_MS;
}

function fetchModels(key: string, agentId?: string): Promise<Snapshot> {
  if (isFresh(key)) return Promise.resolve(caches.get(key)!.snapshot);
  if (inflights.has(key)) return inflights.get(key)!;
  const inflight = api.models
    .list(agentId)
    .then((res) => {
      const snapshot: Snapshot = {
        models: res?.models ?? [],
        brainCatalog: res?.brain_catalog,
        discoveredAt: res?.discovered_at ?? null,
      };
      caches.set(key, { at: Date.now(), snapshot });
      return snapshot;
    })
    .finally(() => {
      inflights.delete(key);
    });
  inflights.set(key, inflight);
  return inflight;
}

/** Force a live re-probe: invalidate the cache and call `models.refresh`. */
function refreshModels(key: string, agentId?: string): Promise<Snapshot> {
  caches.delete(key);
  return api.models.refresh().then(res => agentId ? api.models.list(agentId) : res).then((res) => {
    const snapshot: Snapshot = {
      models: res?.models ?? [],
      brainCatalog: res?.brain_catalog,
      discoveredAt: res?.discovered_at ?? null,
    };
    caches.set(key, { at: Date.now(), snapshot });
    return snapshot;
  });
}

/**
 * Fetches the live model registry (`models.list`) once on mount, deduped +
 * cached for 60s across all consumers. On failure returns an empty list plus an
 * `error` string so the UI can fall back to manual model entry. `refresh()`
 * triggers a server-side live re-probe (`models.refresh`).
 */
export function useAvailableModels(agentId?: string): AvailableModelsResult {
  const user = useAuthStore(s => s.user);
  const key = `${user?.id}:${user?.role}:${agentId ?? ''}`;
  const [loadedKey, setLoadedKey] = useState(key);
  const activeKey = useRef(key);
  activeKey.current = key;
  const policy = useProductPolicy();
  const [brainCatalog, setBrainCatalog] = useState<BrainCatalog | undefined>(() => isFresh(key) ? caches.get(key)!.snapshot.brainCatalog : undefined);
  const [models, setModels] = useState<AvailableModel[]>(() =>
    isFresh(key) ? caches.get(key)!.snapshot.models : []
  );
  const [discoveredAt, setDiscoveredAt] = useState<string | null>(() =>
    isFresh(key) ? caches.get(key)!.snapshot.discoveredAt : null
  );
  const [loading, setLoading] = useState(!isFresh(key));
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    setRefreshing(false);
    fetchModels(key, agentId)
      .then((snap) => {
        if (!alive) return;
        setLoadedKey(key);
        setModels(snap.models);
        setBrainCatalog(snap.brainCatalog);
        setDiscoveredAt(snap.discoveredAt);
        setError(null);
      })
      .catch((e: unknown) => {
        if (!alive) return;
        setLoadedKey(key);
        setModels([]);
        setBrainCatalog(undefined);
        setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [key, agentId]);

  const refresh = useCallback(async () => {
    if (!hasMinRole(useAuthStore.getState().user?.role, 'manager')) return;
    setRefreshing(true);
    try {
      const snap = await refreshModels(key, agentId);
      if (activeKey.current !== key || useAuthStore.getState().user?.id !== user?.id) return;
      setLoadedKey(key);
      setModels(snap.models);
      setBrainCatalog(snap.brainCatalog);
      setDiscoveredAt(snap.discoveredAt);
      setError(null);
    } catch (e: unknown) {
      if (activeKey.current !== key) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (activeKey.current === key) setRefreshing(false);
    }
  }, [key, agentId, user?.id]);

  return { brainCatalog, models: (loadedKey === key ? models : []).filter(m => m.type === 'local' || policy.allows('providers', m.provider ?? '')), loading: loading || loadedKey !== key, error, discoveredAt, refreshing, refresh };
}
