import { useCallback, useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { api } from '@/lib/api';
import { mfaApi } from '@/lib/mfa-api';
import { useAuthStore } from '@/stores/auth-store';
import { useAdminStepUp } from '@/components/step-up/useAdminStepUp';
import { ConfirmDialog } from '@/components/settings/controls';
import { Card, CardHeader, CardTitle, CardContent, Button } from '@/components/mds';

export function RedactionKeysCard({ organization }: { organization: boolean }) {
  const admin = useAuthStore((s) => s.user?.role === 'admin');
  return admin ? <Keys organization={organization} /> : null;
}

function Keys({ organization }: { organization: boolean }) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `redaction.keys.${key}` });
  const [subjects, setSubjects] = useState<Array<{ id: string; label: string }>>([]);
  const [enrolled, setEnrolled] = useState<boolean | null>(null);
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  const [target, setTarget] = useState<{ id: string; label: string } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [result, setResult] = useState<'done' | 'failed' | null>(null);
  const stepUp = useAdminStepUp();
  const load = useCallback(async () => {
    setLoading(true); setFailed(false); setEnrolled(null);
    try {
      const [roster, mfa] = await Promise.all([api.agents.list(), mfaApi.status()]);
      setSubjects(roster.agents.map((agent) => ({ id: `agent:${agent.name}`, label: agent.display_name || agent.name })));
      setEnrolled(mfa.enabled === true && mfa.factors?.totp === true);
    } catch { setFailed(true); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { void load(); }, [load]);
  const rotate = async () => {
    if (!target || busy || !enrolled) return;
    const selected = target;
    setTarget(null); setBusy(selected.id); setResult(null);
    try {
      const proof = await stepUp.ensure(t('explanation'));
      if (!proof) return;
      const reply = await api.redaction.keys.rotate(selected.id, proof);
      if (!reply.ok) throw new Error('Rotation refused');
      setResult('done');
    } catch { stepUp.invalidate(); setResult('failed'); }
    finally { setBusy(null); }
  };
  const rows = organization ? [{ id: 'organization', label: t('organization') }, ...subjects] : subjects;
  return <Card>
    <CardHeader><CardTitle>{t('title')}</CardTitle></CardHeader>
    <CardContent className="space-y-3">
      <p className="text-sm text-muted-foreground">{t('hint')}</p>
      <p className="text-xs text-muted-foreground">{t('datesUnavailable')}</p>
      {loading && <p role="status">{t('loading')}</p>}
      {failed && <div role="alert" className="text-sm text-destructive">{t('loadFailed')} <Button size="sm" variant="outline" onClick={() => void load()}>{t('retry')}</Button></div>}
      {enrolled === false && <p role="alert" className="text-sm text-warning">{t('noMfa')} <Link className="underline" to="/me/account">{t('account')}</Link></p>}
      {!loading && !failed && <ul className="divide-y divide-surface-border">{rows.map((row) => <li key={row.id} className="flex flex-wrap items-center justify-between gap-3 py-3 text-sm">
        <span className="min-w-0 break-words">{row.label}</span><Button size="sm" variant="outline" aria-label={intl.formatMessage({ id: 'redaction.keys.rotateSubject' }, { name: row.label })} disabled={busy !== null || enrolled !== true} aria-busy={busy === row.id} onClick={() => { setResult(null); setTarget(row); }}>{t(busy === row.id ? 'busy' : 'rotate')}</Button>
      </li>)}</ul>}
      {result && <p role="status" className={result === 'done' ? 'text-sm text-success' : 'text-sm text-destructive'}>{t(result)}</p>}
      <ConfirmDialog open={target !== null} onClose={() => setTarget(null)} onConfirm={() => void rotate()} title={intl.formatMessage({ id: 'redaction.keys.confirm' }, { name: target?.label ?? '' })} message={t('explanation')} confirmLabel={t('continue')} destructive={false} />
      {stepUp.dialog}
    </CardContent>
  </Card>;
}
