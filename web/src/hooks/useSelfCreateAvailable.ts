import { useEffect, useState } from 'react';
import { selfCreateApi } from '@/lib/self-create';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useSystemStore } from '@/stores/system-store';

/** Navigation fails closed until this browser session receives an affirmative status. */
export function useSelfCreateAvailable(): boolean {
  const user = useAuthStore(s => s.user);
  const connection = useConnectionStore(s => s.state);
  const personal = useSystemStore(s => s.status?.edition_profile === 'personal');
  const [result, setResult] = useState<{ user: typeof user; available: boolean } | null>(null);
  useEffect(() => {
    let disposed = false;
    let sequence = 0;
    setResult(null);
    if (personal || !user || !['employee', 'manager'].includes(user.role) || connection !== 'authenticated') return;
    const refresh = async () => {
      const request = ++sequence;
      try {
        const status = await selfCreateApi.status();
        if (!disposed && request === sequence) setResult({ user, available: status.available === true });
      } catch {
        if (!disposed && request === sequence) setResult({ user, available: false });
      }
    };
    void refresh();
    window.addEventListener('focus', refresh);
    return () => { disposed = true; window.removeEventListener('focus', refresh); };
  }, [user, personal, connection]);
  return !personal && connection === 'authenticated' && result?.user === user && result?.available === true;
}
