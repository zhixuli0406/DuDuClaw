import { useId, useState } from 'react';
import { useIntl } from 'react-intl';
import { Button, ErrorState, Input } from '@/components/mds';
import { ConfirmDialog } from '@/components/settings/controls';
import { useAdminStepUp } from '@/components/step-up/useAdminStepUp';
import { api, type GrokLeftoverPurge, type GrokLeftoverScan } from '@/lib/api';
import { isStepUpToken } from '@/lib/step-up';

export function GrokLeftoversSection() {
  const intl = useIntl();
  const { ensure, dialog } = useAdminStepUp();
  const [scan, setScan] = useState<GrokLeftoverScan | null>(null);
  const [result, setResult] = useState<GrokLeftoverPurge | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [password, setPassword] = useState('');
  const passwordId = useId();
  const passwordOnly = scan?.totp_configured === false;

  const counts = (folders: number, files: number, bytes: number) =>
    intl.formatMessage({ id: 'settings.doctor.grokLeftovers.counts' }, { folders, files, bytes });

  const onScan = async () => {
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      setScan(await api.system.grokLeftoversScan());
    } catch (caught) {
      setScan(null);
      setError(caught);
    } finally {
      setBusy(false);
    }
  };

  const closeConfirm = () => {
    setConfirmOpen(false);
    setPassword('');
  };

  const onPurge = async () => {
    if (!scan) return;
    const current = scan;
    const typed = password;
    closeConfirm();
    let token: number[] | null = null;
    if (current.totp_configured === false) {
      if (!typed) return;
      setBusy(true);
      setError(null);
      try {
        const step = await api.system.grokLeftoversStepUp(typed);
        if (step.verified !== true || step.step_up !== 'password' || !isStepUpToken(step.step_up_csrf)) {
          throw new Error('Invalid step-up response');
        }
        token = step.step_up_csrf;
      } catch (caught) {
        setError(caught);
        setBusy(false);
        return;
      }
    } else {
      const ensured = await ensure(intl.formatMessage({ id: 'settings.doctor.grokLeftovers.stepUp' }));
      if (!ensured) return;
      token = ensured;
      setBusy(true);
      setError(null);
    }
    try {
      setResult(await api.system.grokLeftoversPurge(current.scan_id, token));
      setScan(null);
    } catch (caught) {
      setError(caught);
    } finally {
      setBusy(false);
    }
  };

  const canClear = scan != null && (scan.total.directories > 0 || scan.total.files > 0);

  return (
    <section className="space-y-3 rounded-xl border border-surface-border bg-surface p-5" aria-labelledby="grok-leftovers-title">
      <h3 id="grok-leftovers-title" className="font-medium text-foreground">
        {intl.formatMessage({ id: 'settings.doctor.grokLeftovers.title' })}
      </h3>
      <p className="text-sm text-muted-foreground">
        {intl.formatMessage({
          id: passwordOnly
            ? 'settings.doctor.grokLeftovers.descriptionPassword'
            : 'settings.doctor.grokLeftovers.description',
        })}
      </p>
      <Button variant="secondary" size="sm" onClick={() => void onScan()} disabled={busy}>
        {intl.formatMessage({ id: 'settings.doctor.grokLeftovers.scan' })}
      </Button>
      {error != null && (
        <ErrorState
          variant="inline"
          error={error}
          title={intl.formatMessage({ id: 'errorState.manage.actionFailed' })}
          onRetry={() => void onScan()}
        />
      )}
      {scan && (
        <div className="space-y-2 text-sm">
          <p>{counts(scan.total.directories, scan.total.files, scan.total.bytes)}</p>
          {scan.rows.length === 0 ? (
            <p>{intl.formatMessage({ id: 'settings.doctor.grokLeftovers.empty' })}</p>
          ) : (
            <ul className="list-disc pl-5">
              {scan.rows.map((row) => (
                <li key={`${row.agent_id}:${row.kind}`}>
                  {intl.formatMessage(
                    { id: 'settings.doctor.grokLeftovers.agent' },
                    { agent: row.agent_id, files: row.counts.files },
                  )}
                </li>
              ))}
            </ul>
          )}
          {scan.memory_unverified && <p>{intl.formatMessage({ id: 'settings.doctor.grokLeftovers.memory' })}</p>}
          {scan.links_refused && <p>{intl.formatMessage({ id: 'settings.doctor.grokLeftovers.links' })}</p>}
          <Button variant="destructive" size="sm" onClick={() => setConfirmOpen(true)} disabled={busy || !canClear}>
            {intl.formatMessage({ id: 'settings.doctor.grokLeftovers.clear' })}
          </Button>
        </div>
      )}
      {result && (
        <div className="space-y-2">
          <p role="status">
            {intl.formatMessage(
              { id: result.complete ? 'settings.doctor.grokLeftovers.result' : 'settings.doctor.grokLeftovers.incomplete' },
              { folders: result.deleted.directories, files: result.deleted.files, bytes: result.deleted.bytes },
            )}
          </p>
          {result.audit_failed === true && (
            <p role="alert" className="rounded-lg border border-warning/40 bg-warning/10 p-3 text-sm text-foreground">
              {intl.formatMessage({ id: 'settings.doctor.grokLeftovers.auditFailed' })}
            </p>
          )}
        </div>
      )}
      <ConfirmDialog
        open={confirmOpen}
        onClose={closeConfirm}
        onConfirm={() => { void onPurge(); }}
        title={intl.formatMessage({ id: 'settings.doctor.grokLeftovers.confirmTitle' })}
        message={intl.formatMessage(
          { id: 'settings.doctor.grokLeftovers.confirmMessage' },
          {
            folders: scan?.total.directories ?? 0,
            files: scan?.total.files ?? 0,
            bytes: scan?.total.bytes ?? 0,
          },
        )}
        confirmLabel={intl.formatMessage({ id: 'settings.doctor.grokLeftovers.confirm' })}
        confirmDisabled={passwordOnly && password.length === 0}
        busy={busy}
      >
        {passwordOnly && (
          <div className="grid gap-1.5">
            <label htmlFor={passwordId}>{intl.formatMessage({ id: 'settings.doctor.grokLeftovers.passwordLabel' })}</label>
            <Input
              id={passwordId}
              type="password"
              autoComplete="current-password"
              maxLength={4096}
              required
              value={password}
              onChange={(event) => setPassword(event.target.value)}
            />
            <p className="text-xs text-muted-foreground">
              {intl.formatMessage({ id: 'settings.doctor.grokLeftovers.passwordOnly' })}
            </p>
          </div>
        )}
      </ConfirmDialog>
      {dialog}
    </section>
  );
}
