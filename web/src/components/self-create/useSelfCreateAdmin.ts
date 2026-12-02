import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type SelfCreateAdminSnapshot } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';

export function useSelfCreateAdmin() {
  const userId = useAuthStore(s => s.user?.id);
  const admin = useAuthStore(s => s.user?.role === 'admin');
  const enterprise = useSystemStore(s => s.status?.edition_profile === 'enterprise');
  const allowed = admin && enterprise;
  const [data, setData] = useState<SelfCreateAdminSnapshot | null>(null);
  const [error, setError] = useState(false);
  const [loading, setLoading] = useState(true);
  const request = useRef(0);
  const reload = useCallback(async () => {
    const id = ++request.current;
    setData(null);
    setError(false);
    setLoading(true);
    if (!allowed) { setLoading(false); return; }
    try {
      const value = await api.selfCreate.get();
      if (id === request.current) setData(value);
    } catch { if (id === request.current) setError(true); }
    finally { if (id === request.current) setLoading(false); }
  }, [allowed, userId]);
  useEffect(() => { void reload(); return () => { request.current++; }; }, [reload]);
  return { allowed, data: allowed ? data : null, error, loading, reload };
}
