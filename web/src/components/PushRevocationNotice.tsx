import { useState } from 'react';
import { FormattedMessage } from 'react-intl';
import { useAuthStore } from '@/stores/auth-store';

export function PushRevocationNotice() {
  const retry = useAuthStore((state) => state.retryPushRevocation);
  const [busy, setBusy] = useState(false);
  return (
    <main className="flex min-h-screen items-center justify-center bg-background p-6">
      <section role="status" className="w-full max-w-md space-y-4 rounded-lg border bg-card p-6">
        <h1 className="font-semibold"><FormattedMessage id="auth.pushRevocation.title" /></h1>
        <p className="text-sm text-muted-foreground"><FormattedMessage id="auth.pushRevocation.body" /></p>
        <button type="button" disabled={busy} className="rounded-md bg-primary px-4 py-2 text-primary-foreground"
          onClick={() => {
            setBusy(true);
            void retry().catch(() => {}).finally(() => setBusy(false));
          }}>
          <FormattedMessage id={busy ? 'auth.pushRevocation.retrying' : 'auth.pushRevocation.retry'} />
        </button>
      </section>
    </main>
  );
}
