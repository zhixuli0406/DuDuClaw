import { useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { api, type SelfCreatePermission, type SelfCreatePreview } from '@/lib/api';
import type { LibraryTemplateDetail } from '@/lib/template-library';
import { Badge, Button, Checkbox, Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, Switch } from '@/components/mds';
import { rpcErrorCode, rpcErrorMessage } from '@/lib/rpc-error';
import { useSelfCreateAdmin } from './useSelfCreateAdmin';

export const keepablePermissions: SelfCreatePermission[] = ['can_send_cross_agent', 'can_schedule_tasks', 'can_modify_own_skills', 'can_modify_own_soul'];

export function TemplateSelfCreate({ template, onReload }: { template: LibraryTemplateDetail; onReload: () => void }) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `selfCreate.${key}` });
  const state = useSelfCreateAdmin();
  const [dialog, setDialog] = useState(false);
  const [kept, setKept] = useState<SelfCreatePermission[]>([]);
  const [preview, setPreview] = useState<SelfCreatePreview | null>(null);
  const [assessed, setAssessed] = useState<SelfCreatePreview | null>(null);
  const [loading, setLoading] = useState(false);
  const [ack, setAck] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const request = useRef(0);
  const reason = template.source !== 'company' ? 'builtin' : template.kind === 'team' ? 'team'
    : template.locked ? 'paid' : !template.allowed_tools.length ? 'unbounded' : null;
  useEffect(() => {
    let active = true;
    setAssessed(null);
    if (state.allowed && !reason) {
      api.selfCreate.preview(template.id).then(value => { if (active) setAssessed(value); })
        .catch(() => { if (active) setError(t('previewError')); });
    }
    return () => { active = false; request.current++; };
    // Locale changes must not repeat the assessment or invalidate an open preview.
    // The parent keys this component by the template's identity and revision.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state.allowed, template.id, template.revision, reason]);
  useEffect(() => {
    if (!dialog) return;
    const id = ++request.current;
    setLoading(true); setAck(false); setPreview(null); setError('');
    api.selfCreate.preview(template.id, kept).then(value => {
      if (id !== request.current) return;
      if (value.revision !== assessed?.revision || value.revision !== template.revision) { setError(t('changed')); return; }
      setPreview(value);
    }).catch(() => { if (id === request.current) setError(t('previewError')); })
      .finally(() => { if (id === request.current) setLoading(false); });
    return () => { request.current++; };
    // Locale changes only affect labels; preview refreshes are tied to the selected permissions and revision.
    // The parent remounts for a new template revision.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dialog, kept, template.id, assessed?.revision]);
  if (!state.allowed) return null;
  const opening = state.data?.openings.find(o => `company:${o.template_key}` === template.id);
  const open = opening?.status === 'open' && opening.revision === template.revision;
  const run = async (action: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true); setError('');
    try { await action(); setDialog(false); await state.reload(); }
    catch (failure) {
      const code = rpcErrorCode(failure) ?? rpcErrorMessage(failure);
      const changed = ['stale_hash', 'changed', 'self_create_template_changed'].includes(code ?? '');
      const permission = ['forbidden', 'permission_denied', 'unauthorized', '需要管理員權限。'].includes(code ?? '');
      setError(t(changed ? 'changed' : permission ? 'permissionError' : 'retryError'));
      setPreview(null); setAck(false);
    }
    finally { setBusy(false); }
  };
  const rejected = reason || (assessed && !assessed.eligible ? 'unavailable' : null);
  return <section className="space-y-3 border-t pt-5" aria-label={t('templateTitle')}>
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h3 className="text-sm font-medium">{t('templateTitle')}</h3>
      {!rejected && assessed?.eligible && state.data && !state.loading && !state.error && state.data.settings.valid && <Switch aria-label={t('templateTitle')} checked={open} disabled={busy} onCheckedChange={checked => {
        if (checked) { setKept([]); setAck(false); setDialog(true); }
        else void run(() => api.selfCreate.close(template.id));
      }} />}
    </div>
    {rejected ? <p className="text-sm text-muted-foreground">{t(`reason.${rejected}`)}</p> : <>
      {(state.loading || !assessed) && !error && <p role="status" className="text-sm">{t('loading')}</p>}
      {(state.error || state.data?.settings.valid === false) && <p role="alert" className="text-sm text-destructive">{t('readError')}</p>}
      <div className="flex flex-wrap items-center gap-2">
        {open && <Badge variant="secondary">{intl.formatMessage({ id: 'selfCreate.openRevision' }, { revision: opening.revision! })}</Badge>}
        {opening && !open && <Badge variant="outline">{t('lapsed')}</Badge>}
        {opening && !open && assessed?.eligible && <Button variant="outline" disabled={busy || !state.data?.settings.valid} onClick={() => { setKept([]); setDialog(true); }}>{t('reopen')}</Button>}
        {state.data && (!state.data.settings.enabled || !state.data.settings.valid) && <Badge variant="outline">{t('off')}</Badge>}
      </div>
      <p className="text-sm text-muted-foreground">{t('templateHelp')}</p>
      <Link to="/app/system/settings/advanced#memberSelfCreate" className="text-sm underline underline-offset-4">{t('settingsLink')}</Link>
    </>}
    {error && !dialog && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {(state.error || error || state.data?.settings.valid === false) && !dialog && <Button variant="outline" onClick={() => { onReload(); }}>{t('reload')}</Button>}
    <Dialog open={dialog} onOpenChange={next => { if (!busy) setDialog(next); }}>
      <DialogContent className="max-sm:h-dvh max-sm:max-w-none max-sm:rounded-none sm:max-w-xl" showClose={!busy}>
        <DialogHeader><DialogTitle>{intl.formatMessage({ id: 'selfCreate.openTitle' }, { name: template.name })}</DialogTitle><DialogDescription>{t('risk')}</DialogDescription></DialogHeader>
        <div className="min-h-0 space-y-4 overflow-y-auto text-sm">
          {loading && <p role="status">{t('loading')}</p>}
          {preview && <>
            {!preview.eligible && <p role="alert">{t('reason.unavailable')}</p>}
            <div><h4 className="font-medium">{t('forcedTitle')}</h4><ul className="list-disc space-y-1 pl-5" aria-label={t('forcedTitle')}>
              {['create', 'system', 'computer', 'git'].map(key => <li key={key}>{t(`forced.${key}`)}</li>)}
            </ul><p className="mt-2 text-muted-foreground">{intl.formatMessage({ id: 'selfCreate.deniedCount' }, { count: preview.forced_denied_tools_count })}</p></div>
            <p>{intl.formatMessage({ id: 'selfCreate.budget' }, { cents: preview.budget_monthly_limit_cents ?? 0 })}</p>
          </>}
          <fieldset disabled={busy || loading} className="space-y-3"><legend className="mb-2 font-medium">{t('keepTitle')}</legend>{keepablePermissions.map(key => <div key={key} className="space-y-1">
            <label className="flex min-h-11 items-center gap-2"><Checkbox checked={kept.includes(key)} aria-describedby={`impact-${key}`} onCheckedChange={checked => { setAck(false); setPreview(null); setKept(current => checked ? [...current, key] : current.filter(k => k !== key)); }} />{t(`permission.${key}`)}</label>
            <p id={`impact-${key}`} className="text-xs text-muted-foreground">{t(`impact.${key}`)}</p>
          </div>)}</fieldset>
          {error && <p role="alert" className="text-destructive">{error}</p>}
          <label className="flex min-h-11 items-center gap-2"><Checkbox checked={ack} disabled={busy || loading || !preview?.eligible || !!error} onCheckedChange={setAck} />{t('ack')}</label>
        </div>
        <DialogFooter><Button variant="outline" disabled={busy} onClick={() => setDialog(false)}>{t('cancel')}</Button><Button disabled={busy || loading || !ack || !preview?.eligible || !!error} onClick={() => {
          if (ack && preview?.eligible && !loading && !error) void run(() => api.selfCreate.open(template.id, preview.revision, preview.kept_permissions));
        }}>{t('confirmOpen')}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
  </section>;
}
