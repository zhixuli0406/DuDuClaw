import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type ModelTierLevel } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';

/** Cap state is tied to the current principal; stale responses never grant access. */
export function useModelCap() {
  const user = useAuthStore(s => s.user);
  const { locale } = useIntl();
  const required = !!user && user.role !== 'admin';
  const key = `${user?.id}:${user?.role}:${locale}`;
  const [state, setState] = useState<{ key: string; cap: string | null; levels: ModelTierLevel[]; error: boolean }>();
  useEffect(() => {
    if (!required) return;
    let alive = true;
    api.modelTiers.me(locale).then(result => {
      if (!Array.isArray(result.levels) || !result.levels.length ||
        !(result.effective_cap === null || result.levels.some(l => l.id === result.effective_cap))) throw new Error('Invalid cap');
      if (alive) setState({ key, cap: result.effective_cap, levels: result.levels, error: false });
    }).catch(() => { if (alive) setState({ key, cap: null, levels: [], error: true }); });
    return () => { alive = false; };
  }, [required, key, locale]);
  const current = state?.key === key ? state : undefined;
  return { required, loading: required && !current, error: required && !!current?.error,
    cap: current?.cap ?? null, levels: current?.levels ?? [] };
}
