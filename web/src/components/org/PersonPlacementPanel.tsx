import { useEffect, useId, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Button } from '@/components/mds';
import { api, type ChartPerson, type ManagerChangePreview, type OrgChartResult } from '@/lib/api';
import { orgErrorCode } from '@/lib/org-change';
import { toast } from '@/lib/toast';
import { useAuthStore } from '@/stores/auth-store';

export interface PersonPlacementDraft { manager: string; nonce: number }
interface Props {
  person: ChartPerson;
  chart: OrgChartResult;
  draft?: PersonPlacementDraft;
  onChanged: () => void;
}

export function PersonPlacementPanel(props: Props) {
  const intl = useIntl();
  const user = useAuthStore(s => s.user);
  const t = (id: string) => intl.formatMessage({ id });
  const { person, chart } = props;
  const manager = [...chart.people, ...chart.people_stubs].find(p => p.id === person.manager_id);
  return <div className="space-y-5 text-sm">
    <dl className="space-y-4">
      {[[t('org.combined.role'), t(`users.org.role.${person.role}`)],
        [t('org.combined.department'), person.department || t('org.combined.unassigned')],
        [t('org.combined.manager'), manager?.display_name || t('org.combined.noManager')]].map(([label, value]) =>
        <div key={label}><dt className="text-xs text-muted-foreground">{label}</dt><dd className="mt-1 break-words">{value}</dd></div>)}
    </dl>
    {user?.role === 'admin' && <PersonEditor key={`${user.id}:${person.id}:${props.draft?.nonce ?? 0}`} {...props} />}
  </div>;
}

function PersonEditor({ person, chart, draft, onChanged }: Props) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `org.personEdit.${key}` }, values);
  const id = useId();
  const [manager, setManager] = useState(draft?.manager ?? person.manager_id ?? '');
  const [department, setDepartment] = useState(person.department ?? '');
  const [preview, setPreview] = useState<ManagerChangePreview | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [stale, setStale] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const revision = useRef(0);
  const submitting = useRef(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; revision.current++; }; }, []);
  const changed = manager !== (person.manager_id ?? '') || department !== (person.department ?? '');
  // Send identical target fields to preview and confirm, including explicit clears.
  const fields = { user_id: person.id,
    ...(manager !== (person.manager_id ?? '') ? { manager_user_id: manager || null } : {}),
    ...(department !== (person.department ?? '') ? { department } : {}),
  };
  const failure = (err: unknown) => {
    const code = orgErrorCode(err);
    return ['manager_cycle', 'manager_too_deep', 'manager_role', 'manager_not_found', 'manager_inactive', 'manager_has_reports', 'permission_denied', 'forbidden', 'invalid_setting', 'user_not_found'].includes(code ?? '')
      ? t(`err.${code}`) : t('err.generic');
  };
  useEffect(() => {
    const ticket = ++revision.current;
    setPreview(null);
    setError(null);
    if (!changed) { setLoading(false); return; }
    setLoading(true);
    // The changed check guarantees at least one target field is present.
    void api.users.managerChangePreview(fields as Parameters<typeof api.users.managerChangePreview>[0]).then(result => {
      if (ticket !== revision.current) return;
      if (!result.digest) { setError(t('err.generic')); return; }
      setPreview(result);
    }).catch(err => { if (ticket === revision.current) setError(failure(err)); })
      .finally(() => { if (ticket === revision.current) setLoading(false); });
    return () => { revision.current++; };
    // Only target changes and explicit retries request a new preview.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [manager, department, person.id, person.manager_id, person.department, attempt]);
  function invalidate() {
    revision.current++;
    setPreview(null);
    setError(null);
    setStale(false);
  }
  async function confirm() {
    if (!preview || loading || submitting.current || !changed || useAuthStore.getState().user?.role !== 'admin') return;
    submitting.current = true;
    setSaving(true);
    setError(null);
    const ticket = revision.current;
    try {
      await api.users.update({ ...fields, preview_digest: preview.digest });
      if (!mounted.current || ticket !== revision.current) return;
      setPreview(null);
      toast.success(t('success'));
      onChanged();
    } catch (err) {
      if (!mounted.current || ticket !== revision.current) return;
      setPreview(null);
      if (orgErrorCode(err) === 'manager_preview_stale') {
        setStale(true);
        setAttempt(n => n + 1);
      } else setError(failure(err));
    } finally {
      submitting.current = false;
      if (mounted.current) setSaving(false);
    }
  }
  const people = [...chart.people, ...chart.people_stubs];
  const personName = (userId: string) => people.find(p => p.id === userId)?.display_name ?? userId;
  const agentName = (name: string) => chart.agents.find(a => a.name === name)?.display_name || name;
  const managerName = (value: string) => value ? personName(value) : intl.formatMessage({ id: 'org.combined.noManager' });
  const deptName = (value: string) => value || intl.formatMessage({ id: 'org.combined.unassigned' });
  const managerOptions = people.filter(p => p.id !== person.id && (p.role === 'admin' || p.role === 'manager'));
  const departments = [...new Set(['', ...chart.departments.map(d => d.name), person.department ?? ''])];
  const selectClass = 'min-h-11 w-full rounded-lg border border-input bg-background px-3 text-sm focus-visible:outline-ring disabled:opacity-50';
  const history = preview?.history_oversight;
  const gained = (preview?.call_access.gained.length ?? 0) + (history?.enabled ? history.gained.length : 0);
  const lost = (preview?.call_access.lost.length ?? 0) + (history?.enabled ? history.lost.length : 0);
  return <section aria-label={t('title')} className="space-y-4 border-t border-surface-border pt-4" aria-busy={loading || saving}>
    <h4 className="font-medium">{t('title')}</h4>
    <div className="space-y-1.5"><label htmlFor={`${id}-manager`}>{t('manager')}</label>
      <select id={`${id}-manager`} className={selectClass} value={manager} disabled={saving} onChange={e => { invalidate(); setManager(e.target.value); }}>
        <option value="">{managerName('')}</option>
        {managerOptions.map(p => <option key={p.id} value={p.id}>{p.display_name}</option>)}
        {manager && !managerOptions.some(p => p.id === manager) && <option value={manager}>{managerName(manager)}</option>}
      </select></div>
    <div className="space-y-1.5"><label htmlFor={`${id}-department`}>{t('department')}</label>
      <select id={`${id}-department`} className={selectClass} value={department} disabled={saving} onChange={e => { invalidate(); setDepartment(e.target.value); }}>
        {departments.map(d => <option key={d} value={d}>{deptName(d)}</option>)}
      </select></div>
    {changed && <dl className="space-y-2 rounded-lg bg-muted p-3">
      <div><dt className="text-muted-foreground">{t('before')}</dt><dd className="break-words">{deptName(person.department ?? '')} · {managerName(person.manager_id ?? '')}</dd></div>
      <div><dt className="text-muted-foreground">{t('after')}</dt><dd className="break-words">{deptName(department)} · {managerName(manager)}</dd></div>
    </dl>}
    {stale && <p role="status">{t('stale')}</p>}
    {loading && <p role="status">{t('loading')}</p>}
    {error && <div role="alert" className="space-y-2 text-destructive"><p>{error}</p><Button variant="outline" disabled={saving} onClick={() => { invalidate(); setAttempt(n => n + 1); }}>{t('retry')}</Button></div>}
    {preview && <div className="space-y-3" role="status" aria-live="polite">
      <p>{t('summary', { gained, lost })}</p>
      {gained === 0 && lost === 0 && <p>{t('noChange')}</p>}
      <h5 className="font-medium">{t('callAccess')}</h5>
      <ul className="space-y-2 break-words">{(['gained', 'lost'] as const).flatMap(kind => preview.call_access[kind].map((row, index) =>
        <li key={`${kind}-${index}`}>{t(`call.${kind}`, { user: personName(row.user_id), agent: agentName(row.agent_name), level: t(`level.${row.level}`) })}</li>))}</ul>
      {history?.enabled && <><h5 className="font-medium">{t('history')}</h5><ul className="space-y-2 break-words">
        {(['gained', 'lost'] as const).flatMap(kind => history[kind].map((row, index) => <li key={`${kind}-${index}`}>{t(`history.${kind}`, { viewer: personName(row.viewer_user_id), user: personName(row.user_id), agent: agentName(row.agent_name) })}</li>))}
      </ul></>}
      {department !== (person.department ?? '') && <p className="text-muted-foreground">{t('routingNote')}</p>}
    </div>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button variant="outline" disabled={saving} onClick={() => { invalidate(); setManager(person.manager_id ?? ''); setDepartment(person.department ?? ''); }}>{t('cancel')}</Button>
      <Button disabled={!changed || !preview || loading || saving || !!error} onClick={() => void confirm()}>{t(saving ? 'saving' : 'confirm')}</Button>
    </div>
  </section>;
}
