import { useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link, Navigate, useNavigate } from 'react-router';
import { Bot, Check, RefreshCw, Trash2 } from 'lucide-react';
import { Button, Dialog, DialogContent, DialogDescription, DialogFooter, DialogTitle, Input, PageHeader } from '@/components/mds';
import { selfCreateApi, type SelfCreateStatus, type SelfCreateTemplate, type SelfCreatedEmployee } from '@/lib/self-create';
import { rpcErrorCode } from '@/lib/rpc-error';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useSystemStore } from '@/stores/system-store';
import { useChatStore } from '@/stores/chat-store';
import { useConversationsStore } from '@/stores/conversations-store';

export function SelfCreatePage() {
  const user = useAuthStore(s => s.user);
  const personal = useSystemStore(s => s.status?.edition_profile === 'personal');
  if (personal || !user || !['employee', 'manager'].includes(user.role)) return <Navigate to="/chat" replace />;
  return <SelfCreateContent key={user.id} />;
}

function SelfCreateContent() {
  const intl = useIntl();
  const navigate = useNavigate();
  const connection = useConnectionStore(s => s.state);
  const principal = useAuthStore(s => s.user);
  const identity = useRef(principal);
  identity.current = principal;
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `memberSelfCreate.${key}` }, values);
  const [status, setStatus] = useState<SelfCreateStatus | null>(null);
  const [templates, setTemplates] = useState<SelfCreateTemplate[]>([]);
  const [employees, setEmployees] = useState<SelfCreatedEmployee[]>([]);
  const [loading, setLoading] = useState(true);
  const [revision, setRevision] = useState(0);
  const [loadFailed, setLoadFailed] = useState(false);
  const [blocked, setBlocked] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [step, setStep] = useState(0);
  const [selected, setSelected] = useState<string>('');
  const [name, setName] = useState('');
  const [nameError, setNameError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [created, setCreated] = useState<{ agent_name: string; display_name: string } | null>(null);
  const [deleting, setDeleting] = useState<SelfCreatedEmployee | null>(null);
  const [confirmation, setConfirmation] = useState('');
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const deleteInput = useRef<HTMLInputElement>(null);
  const actionPending = useRef(false);
  const template = templates.find(item => item.template_id === selected);
  const validName = [...name.trim()].length >= 1 && [...name.trim()].length <= 64 && !/[\u0000-\u001f\u007f-\u009f]/u.test(name);
  const current = (owner: typeof principal) => mounted.current && identity.current === owner && useAuthStore.getState().user === owner;
  const errorText = (e: unknown, deletion = false) => {
    const code = rpcErrorCode(e);
    const known = ['self_create_disabled', 'self_create_protected_mode', 'self_create_ineligible', 'self_create_browser_only', 'self_create_rate_limited', 'self_create_name_invalid', 'self_create_template_unavailable', 'self_create_template_changed', 'self_create_member_limit', 'self_create_company_full', 'self_create_name_taken', 'self_create_tools_unbounded', 'self_create_policy_violation', 'self_create_delete_pending'];
    return t(known.includes(code ?? '') ? `error.${code}` : deletion ? 'deleteRefused' : 'retryError');
  };
  useEffect(() => {
    let cancelled = false;
    setLoading(true); setLoadFailed(false); setBlocked(false); setError(null); setStatus(null); setTemplates([]); setEmployees([]);
    if (connection !== 'authenticated') return;
    void (async () => {
      try {
        const nextStatus = await selfCreateApi.status();
        if (cancelled) return;
        setStatus(nextStatus);
        if (nextStatus.reason === 'self_create_protected_mode') return;
        // Existing employees remain manageable when the administrator disables creation.
        const [own, available] = await Promise.all([selfCreateApi.list(), nextStatus.available ? selfCreateApi.templates() : Promise.resolve([])]);
        if (!cancelled) { setEmployees(own); setTemplates(available); }
      } catch (e) { if (!cancelled) { setLoadFailed(true); setError(errorText(e)); } }
      finally { if (!cancelled) setLoading(false); }
    })();
    return () => { cancelled = true; };
    // Locale changes do not need another round of member RPCs.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connection, revision]);

  const disabled = loading || busy || connection !== 'authenticated' || loadFailed || blocked || !status?.available || status.remaining <= 0 || status.company_seats_full;
  const protectedMode = status?.reason === 'self_create_protected_mode';
  const reload = () => { setNameError(false); setStep(0); setSelected(''); setRevision(n => n + 1); };
  async function createEmployee() {
    if (!template || !validName || disabled || actionPending.current) return;
    const owner = principal;
    actionPending.current = true; setBusy(true); setError(null);
    try {
      const result = await selfCreateApi.create(template, name.trim());
      if (!current(owner)) return;
      setCreated(result); setRevision(n => n + 1);
    } catch (e) {
      if (!current(owner)) return;
      setError(errorText(e));
      const code = rpcErrorCode(e);
      setBlocked(!['self_create_name_invalid', 'self_create_name_taken', 'self_create_template_changed', 'self_create_template_unavailable'].includes(code ?? ''));
      if (code === 'self_create_name_invalid' || code === 'self_create_name_taken') { setNameError(true); setStep(1); }
      if (code === 'self_create_template_changed' || code === 'self_create_template_unavailable') {
        setStep(0); setSelected('');
        try { const next = await selfCreateApi.templates(); if (current(owner)) setTemplates(next); } catch { /* Keep the original refusal visible. */ }
      }
    } finally { actionPending.current = false; if (current(owner)) setBusy(false); }
  }
  async function deleteEmployee() {
    if (!deleting || confirmation !== deleting.display_name || busy || actionPending.current || connection !== 'authenticated') return;
    const owner = principal;
    actionPending.current = true; setBusy(true); setDeleteError(null);
    try {
      const result = await selfCreateApi.delete(deleting.agent_name);
      if (!current(owner)) return;
      if (!result.deleted) { setDeleteError(t('deleteRefused')); return; }
      setDeleting(null); setConfirmation(''); reload();
      if (result.warning) setDeleteError(t('cleanupPending'));
    } catch (e) { if (current(owner)) setDeleteError(errorText(e, true)); }
    finally { actionPending.current = false; if (current(owner)) setBusy(false); }
  }
  const card = 'rounded-xl border border-surface-border bg-surface p-4 shadow-[var(--surface-shadow)]';
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <PageHeader><Bot className="size-4" aria-hidden="true" /><h1 className="text-sm font-medium">{t('title')}</h1>
      <Button variant="ghost" className="ml-auto min-h-11" disabled={loading || busy} onClick={reload} aria-label={t('refresh')}><RefreshCw /></Button>
    </PageHeader>
    <div className="min-w-0 overflow-y-auto p-4 sm:p-6"><div className="mx-auto max-w-4xl space-y-6">
      <p className="text-sm text-muted-foreground">{t('description')}</p>
      {loading && <p role="status">{t('loading')}</p>}
      {error && <div role="alert" className="rounded-lg bg-destructive/10 p-3 text-sm text-destructive">{error} <Button variant="outline" onClick={reload}>{t('refresh')}</Button></div>}
      {protectedMode ? <section className={card}><p>{t('error.self_create_protected_mode')}</p><Link className="mt-3 inline-block underline" to="/me/account?tab=personal-employees">{t('request')}</Link></section> : <>
        {!loading && status && <>
          {!status.available && <p role="status">{t('error.self_create_disabled')}</p>}
          {status.available && status.remaining <= 0 && <p role="status" className="rounded-lg bg-muted p-3 text-sm">{t('memberLimit', { used: status.used })}</p>}
          {status.company_seats_full && <p role="status">{t('error.self_create_company_full')}</p>}
          {created ? <section className={card} aria-live="polite"><h2 className="flex items-center gap-2 font-medium"><Check className="size-4" />{t('success', { name: created.display_name })}</h2><p className="my-3 text-sm text-muted-foreground">{t('responsibility')}</p><div className="flex flex-wrap gap-2">
            <Button className="min-h-11" onClick={() => { useConversationsStore.getState().startNew(); useChatStore.getState().selectAgent(created.agent_name); navigate('/chat'); }}>{t('chat')}</Button>
            <Button variant="outline" className="min-h-11" onClick={() => { setCreated(null); setName(''); reload(); }}>{t('backToList')}</Button>
          </div></section> : status.available && <section className={card}>
            <div className="mb-4 flex flex-wrap items-center justify-between gap-2"><h2 className="font-medium">{t('newEmployee')}</h2><span className="text-xs text-muted-foreground">{t('quota', { used: status.used, limit: status.limit })}</span></div>
            <ol className="mb-5 flex flex-wrap gap-4 text-sm" aria-label={t('steps')}>{['choose', 'name', 'review'].map((key, index) => <li key={key} aria-current={step === index ? 'step' : undefined} className={step === index ? 'font-medium text-foreground' : 'text-muted-foreground'}>{index + 1}. {t(key)}</li>)}</ol>
            {step === 0 && <fieldset disabled={disabled} className="space-y-3"><legend className="mb-3 text-sm font-medium">{t('choose')}</legend>
              {!templates.length && !loadFailed && <p className="text-sm text-muted-foreground">{t('noTemplates')}</p>}
              <div className="grid gap-3 sm:grid-cols-2">{templates.map(item => <label key={item.template_id} className={`relative cursor-pointer rounded-xl border p-4 ${selected === item.template_id ? 'border-primary ring-1 ring-primary' : 'border-surface-border'}`}>
                <div className="flex items-center gap-2"><input type="radio" name="self-create-template" value={item.template_id} checked={selected === item.template_id} onChange={() => { setSelected(item.template_id); setError(null); }} aria-label={item.name} /><span className="font-medium">{item.name}</span></div>
                <p className="mt-2 text-sm text-muted-foreground">{item.description}</p><p className="mt-2 text-xs">{t('skills')}: {item.skills.join('、') || t('none')}</p>
                <p className="mt-3 text-xs font-medium">{t('disabledCapabilities')}</p><ul className="mt-1 space-y-1 text-xs text-muted-foreground">{[...new Set(item.disabled.map(key => {
                  const field = key.split('.').pop() ?? '';
                  return ['can_create_agents', 'system_operator', 'os_native', 'codrive', 'recording', 'computer_use', 'browser_via_bash', 'git_credentials'].includes(field) ? t(`capability.${field}`) : t('capability.other');
                }))].map(label => <li key={label}>{label}</li>)}</ul>
              </label>)}</div>
            </fieldset>}
            {step === 1 && <div className="space-y-2"><label htmlFor="self-create-name" className="text-sm font-medium">{t('displayName')}</label><Input id="self-create-name" autoFocus value={name} disabled={disabled} onChange={e => { setName(e.target.value); setError(null); setNameError(false); }} aria-invalid={nameError || (name.length > 0 && !validName)} aria-describedby="self-create-name-help" /><p id="self-create-name-help" className={nameError ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'}>{nameError && error ? error : t('error.self_create_name_invalid')}</p></div>}
            {step === 2 && <div className="space-y-3 text-sm"><p className="font-medium">{name.trim()} · {template?.name}</p><p className="rounded-lg bg-muted p-3 leading-relaxed">{t('responsibility')}</p></div>}
            <div className="sticky bottom-0 mt-5 flex justify-end gap-2 border-t border-surface-border bg-surface py-3">
              {step > 0 && <Button variant="outline" className="min-h-11" disabled={busy} onClick={() => { setStep(n => n - 1); setError(null); }}>{t('back')}</Button>}
              {step < 2 ? <Button className="min-h-11" disabled={disabled || (step === 0 ? !template : !validName)} onClick={() => setStep(n => n + 1)}>{t('next')}</Button> : <Button className="min-h-11" disabled={disabled || !validName || !template} onClick={() => void createEmployee()}>{t(busy ? 'creating' : 'create')}</Button>}
            </div>
          </section>}
          <section className={card}><h2 className="mb-4 font-medium">{t('myEmployees')}</h2>
            {!employees.length && <p className="text-sm text-muted-foreground">{t('empty')}</p>}
            <ul className="divide-y divide-surface-border">{employees.map((item, index) => <li key={`${item.agent_name}-${item.created_at}-${index}`} className="flex flex-wrap items-center justify-between gap-3 py-3"><div className="min-w-0 space-y-1"><p className="break-words font-medium">{item.display_name}</p><p className="text-xs text-muted-foreground">{item.template_name} · {Number.isNaN(Date.parse(item.created_at)) ? t('unknownDate') : intl.formatDate(item.created_at, { year: 'numeric', month: 'short', day: 'numeric' })}</p><span className="text-xs text-muted-foreground">{t(`status.${['active', 'running', 'idle', 'paused', 'terminated', 'unreadable', 'archived', 'deleted', 'unavailable', 'stopped', 'error'].includes(item.status) ? item.status : 'other'}`)}</span></div>
              {item.status !== 'deleted' && <Button variant="destructive" className="min-h-11" disabled={busy || connection !== 'authenticated'} aria-label={t('deleteNamed', { name: item.display_name })} onClick={() => { setDeleting(item); setConfirmation(''); setDeleteError(null); }}><Trash2 />{t('delete')}</Button>}
            </li>)}</ul>
          </section>
        </>}
      </>}
      {deleteError && !deleting && <p role="alert" className="text-sm text-destructive">{deleteError}</p>}
    </div></div>
    <Dialog open={!!deleting} onOpenChange={open => { if (!open && !busy) { setDeleting(null); setConfirmation(''); setDeleteError(null); } }}>
      <DialogContent initialFocus={deleteInput} showClose={false} className="max-sm:inset-0 max-sm:h-dvh max-sm:max-w-none max-sm:translate-x-0 max-sm:translate-y-0 max-sm:content-start max-sm:rounded-none sm:max-w-lg">
        <DialogTitle>{t('deleteTitle', { name: deleting?.display_name ?? '' })}</DialogTitle>
        <DialogDescription>{t('deleteConsequences')}</DialogDescription>
        <label htmlFor="self-create-delete-name" className="text-sm font-medium">{t('confirmName', { name: deleting?.display_name ?? '' })}</label>
        <Input ref={deleteInput} id="self-create-delete-name" value={confirmation} disabled={busy} onChange={e => setConfirmation(e.target.value)} autoComplete="off" />
        {deleteError && <p role="alert" className="text-sm text-destructive">{deleteError}</p>}
        <DialogFooter><Button variant="outline" className="min-h-11" disabled={busy} onClick={() => { setDeleting(null); setConfirmation(''); setDeleteError(null); }}>{t('cancel')}</Button><Button variant="destructive" className="min-h-11" disabled={busy || connection !== 'authenticated' || !deleting || confirmation !== deleting.display_name} onClick={() => void deleteEmployee()}>{t(busy ? 'deleting' : 'deletePermanently')}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
  </div>;
}
