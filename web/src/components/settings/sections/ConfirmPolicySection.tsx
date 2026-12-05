import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { api, type ConfirmCategory, type ConfirmMode, type ConfirmPolicy, type ConfirmPolicySnapshot } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { settingsWriteRefusal } from '@/lib/settings-refusal';
import { Button, Card, CardHeader, CardTitle, CardDescription, CardContent, Input,
  Dialog, DialogContent, DialogTitle, DialogDescription, DialogFooter } from '@/components/mds';

const editable: ConfirmCategory[] = ['mail_external', 'mail_internal', 'chat_on_behalf', 'odoo_message'];
const fixed: ConfirmCategory[] = ['external_api', 'delete', 'purchase'];
const categories = [...editable, ...fixed];

/** Compare configured authority, including domain reclassification and inherited overrides. */
export function confirmPolicyLoosens(before: ConfirmPolicy, after: ConfirmPolicy): boolean {
  const mode = (p: ConfirmPolicy, agent: string, key: ConfirmCategory) => p.agents[agent]?.[key] ?? p[key];
  return ['', ...Object.keys(before.agents), ...Object.keys(after.agents)].some((agent) =>
    categories.some((key) => mode(before, agent, key) === 'approver' && mode(after, agent, key) === 'owner') ||
    [...before.internal_domains, ...after.internal_domains].some((domain) =>
      mode(before, agent, before.internal_domains.includes(domain) ? 'mail_internal' : 'mail_external') === 'approver' &&
      mode(after, agent, after.internal_domains.includes(domain) ? 'mail_internal' : 'mail_external') === 'owner'));
}

// Reuse the dashboard dialog primitives, with the acknowledgement as initial focus.
export function PolicyRiskDialog({ open, title, body, busy, onClose, onConfirm }: {
  open: boolean; title: string; body: string; busy: boolean; onClose: () => void; onConfirm: () => void;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `security.confirmPolicy.${key}` });
  const [ack, setAck] = useState(false);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => { setAck(false); }, [open]);
  return <Dialog open={open} onOpenChange={(next) => { if (!next && !busy) onClose(); }}>
    <DialogContent initialFocus={ref} showClose={false}>
      <DialogTitle>{title}</DialogTitle><DialogDescription>{body}</DialogDescription>
      <label className="flex min-h-11 items-center gap-2"><input ref={ref} type="checkbox" checked={ack} disabled={busy} onChange={(e) => setAck(e.target.checked)} />{t('ack')}</label>
      <p className="text-xs text-muted-foreground">{t('audit')}</p>
      <DialogFooter><Button variant="outline" disabled={busy} onClick={onClose}>{t('cancel')}</Button><Button disabled={!ack || busy} onClick={onConfirm}>{t('confirm')}</Button></DialogFooter>
    </DialogContent>
  </Dialog>;
}

const selectClass = 'min-h-11 w-full rounded-lg border border-input bg-surface px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-60';
export function ConfirmPolicySection({ onLegacySaved }: { onLegacySaved?: () => void } = {}) {
  const isAdmin = useAuthStore((s) => s.user?.role) === 'admin';
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `security.confirmPolicy.${key}` });
  const [snapshot, setSnapshot] = useState<ConfirmPolicySnapshot | null>(null);
  const [form, setForm] = useState<ConfirmPolicy | null>(null);
  const [domains, setDomains] = useState('');
  const [agents, setAgents] = useState<Array<{ name: string; display_name: string }>>([]);
  const [agentError, setAgentError] = useState(false);
  const [agent, setAgent] = useState('');
  const [adding, setAdding] = useState('');
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<{ kind: 'load' } | { kind: 'save'; message: string } | null>(null);
  const [saved, setSaved] = useState(false);
  const [risk, setRisk] = useState<'save' | 'migrate' | null>(null);
  const load = useCallback(async () => {
    setLoading(true); setError(null); setSaved(false); setSnapshot(null); setForm(null);
    try {
      const next = await api.confirmPolicy.get();
      // A malformed RPC response must never turn into an editable factory policy.
      if (!next.policy || !next.effective || !Array.isArray(next.policy.internal_domains) || !next.policy.agents) throw new Error();
      const { loosened_ack: _ack, ...policy } = next.policy;
      setSnapshot(next); setForm(policy); setDomains(policy.internal_domains.join('\n'));
      return true;
    } catch { setError({ kind: 'load' }); return false; }
    finally { setLoading(false); }
  }, []);
  useEffect(() => {
    if (!isAdmin) return;
    void load();
    void api.agents.list().then((result) => { setAgents(result.agents ?? []); setAgentError(false); }).catch(() => setAgentError(true));
  }, [isAdmin, load]);
  if (!isAdmin) return null;
  const disabled = loading || saving || !snapshot?.hash || !form;
  const modeOptions = <><option value="owner">{t('owner')}</option><option value="approver">{t('approver')}</option></>;
  function change(next: ConfirmPolicy) { setForm(next); setError(null); setSaved(false); }
  function candidate(): ConfirmPolicy {
    return { ...form!, internal_domains: [...new Set(domains.split(/[\s,，]+/u).filter(Boolean).map((d) => d.toLowerCase().replace(/\.$/, '')))] };
  }
  async function save(ack = false) {
    if (disabled || !form || !snapshot?.hash) return;
    const next = candidate();
    if (!ack && confirmPolicyLoosens(snapshot.policy, next)) { setRisk('save'); return; }
    setSaving(true); setError(null); setSaved(false); setRisk(null);
    try {
      await api.confirmPolicy.set({ expected_hash: snapshot.hash, policy: next, ...(ack ? { acknowledge_risk: true } : {}) });
      setSaved(await load());
    } catch (err) {
      // Restore the displayed persisted values after a refused write. Retain the CAS token;
      // a concurrent writer will keep refusing until the Admin explicitly refreshes.
      const { loosened_ack: _ack, ...policy } = snapshot.policy;
      setForm(policy); setDomains(policy.internal_domains.join('\n'));
      setError({ kind: 'save', message: settingsWriteRefusal(err, t('saveError'), t('staleError')) });
    } finally { setSaving(false); }
  }
  async function migrate() {
    setRisk(null); setSaving(true); setError(null);
    try { await api.system.updateConfig({ security: { mail_requester_approval: true } }); onLegacySaved?.(); await load(); }
    catch (err) { setError({ kind: 'save', message: settingsWriteRefusal(err, t('saveError'), t('staleError')) }); }
    finally { setSaving(false); }
  }
  function override(key: ConfirmCategory, value?: ConfirmMode) {
    if (!form || !agent) return;
    const overrides = { ...form.agents[agent] };
    if (value === undefined || value === form[key]) delete overrides[key]; else overrides[key] = value;
    const nextAgents = { ...form.agents };
    if (Object.keys(overrides).length) nextAgents[agent] = overrides; else delete nextAgents[agent];
    change({ ...form, agents: nextAgents });
  }
  return <Card id="confirm-policy">
    <CardHeader><CardTitle>{t('title')}</CardTitle><CardDescription>{t('description')}</CardDescription></CardHeader>
    <CardContent className="space-y-5">
      {loading && <p role="status">{t('loading')}</p>}
      {error && <p role="alert" className="text-sm text-destructive">{error.kind === 'load' ? t('loadError') : error.message}</p>}
      <Button variant="outline" disabled={loading || saving} onClick={() => void load()}>{t('reload')}</Button>
      {form && snapshot && <>
        {!snapshot.readable && <p role="status" className="text-sm text-warning">{t('unreadable')}</p>}
        {!snapshot.mail_requester_approval && <div className="space-y-2 text-sm"><p>{t('legacy')}</p><Button disabled={disabled} variant="outline" onClick={() => setRisk('migrate')}>{t('migrate')}</Button></div>}
        {snapshot.forbid_self_approval && <p role="status" className="text-sm text-warning">{t('forbidden')}</p>}
        <div role="table" aria-label={t('title')} className="space-y-3 sm:space-y-0">
          <div role="row" className="hidden grid-cols-[1fr_1fr_2fr] gap-4 border-b pb-2 text-sm font-medium sm:grid">{['category', 'mode', 'help'].map((key) => <span role="columnheader" key={key}>{t(key)}</span>)}</div>
          {categories.map((key) => <div role="row" key={key} className="grid gap-2 rounded-lg border p-3 sm:grid-cols-[1fr_1fr_2fr] sm:items-center sm:gap-4 sm:rounded-none sm:border-0 sm:border-b sm:px-0">
            <label role="cell" htmlFor={`confirm-${key}`} className="text-sm font-medium">{t(key)}</label>
            <div role="cell"><select id={`confirm-${key}`} aria-describedby={`confirm-${key}-help`} className={selectClass} value={fixed.includes(key) ? 'approver' : form[key]} disabled={!!disabled || fixed.includes(key)} onChange={(e) => change({ ...form, [key]: e.target.value as ConfirmMode })}>{modeOptions}</select></div>
            <p role="cell" id={`confirm-${key}-help`} className="text-sm text-muted-foreground">{fixed.includes(key) ? t('fixed') : t(`${key}Help`)}</p>
          </div>)}
          <div role="row" className="grid gap-2 border-b py-3 sm:grid-cols-[1fr_1fr_2fr] sm:gap-4"><span role="cell" className="text-sm font-medium">{t('drive')}</span><span role="cell" className="text-sm">{t('driveMode')}</span><Link role="cell" className="text-sm underline underline-offset-4" to="/manage/integrations?tab=google">{t('driveLink')}</Link></div>
        </div>
        <div className="space-y-2"><label htmlFor="confirm-domains" className="text-sm font-medium">{t('domains')}</label><Input id="confirm-domains" value={domains} disabled={!!disabled} aria-describedby="confirm-domains-help" onChange={(e) => { setDomains(e.target.value); setSaved(false); }} /><p id="confirm-domains-help" className="text-sm text-muted-foreground">{t('domainsHelp')}</p></div>
        <section className="space-y-3 border-t pt-4" aria-label={t('exceptions')}>
          <h3 className="text-sm font-medium">{t('exceptions')}</h3><p className="text-sm text-muted-foreground">{t('exceptionsHelp')}</p>
          {agentError && <p role="alert">{t('agentsError')}</p>}
          <label className="sr-only" htmlFor="confirm-agent">{t('chooseAgent')}</label>
          <select id="confirm-agent" className={selectClass} value={agent} disabled={!!disabled} onChange={(e) => { setAgent(e.target.value); setAdding(''); }}><option value="">{t('chooseAgent')}</option>{[...new Set([...agents.map((a) => a.name), ...Object.keys(form.agents)])].map((id) => <option key={id} value={id}>{agents.find((a) => a.name === id)?.display_name || id}</option>)}</select>
          {agent && <>
            {editable.filter((key) => form.agents[agent]?.[key] && form.agents[agent][key] !== form[key]).map((key) => <div key={key} className="grid gap-2 border-b pb-3 sm:grid-cols-3 sm:items-center"><label htmlFor={`override-${key}`}>{t(key)}</label><select id={`override-${key}`} className={selectClass} disabled={!!disabled} value={form.agents[agent][key]} onChange={(e) => override(key, e.target.value as ConfirmMode)}>{modeOptions}</select><Button variant="outline" disabled={!!disabled} onClick={() => override(key)}>{t('inherit')}</Button></div>)}
            <div className="flex flex-col gap-2 sm:flex-row"><label className="sr-only" htmlFor="confirm-add">{t('add')}</label><select id="confirm-add" value={adding} className={selectClass} disabled={!!disabled} onChange={(e) => setAdding(e.target.value)}><option value="">{t('add')}</option>{editable.filter((key) => !form.agents[agent]?.[key] || form.agents[agent][key] === form[key]).map((key) => <option key={key} value={key}>{t(key)}</option>)}</select><Button variant="outline" disabled={!!disabled || !adding} onClick={() => { const key = adding as ConfirmCategory; override(key, form[key] === 'owner' ? 'approver' : 'owner'); setAdding(''); }}>{t('add')}</Button></div>
          </>}
        </section>
        <div className="flex flex-wrap justify-end gap-2"><Button variant="outline" disabled={!!disabled} onClick={() => { const { loosened_ack: _ack, ...policy } = snapshot.policy; setForm(policy); setDomains(policy.internal_domains.join('\n')); setSaved(false); }}>{t('reset')}</Button><Button disabled={!!disabled} onClick={() => void save()}>{t('save')}</Button></div>
        {saved && <p role="status">{t('saved')}</p>}
      </>}
      <PolicyRiskDialog open={risk !== null} title={t(risk === 'migrate' ? 'migrate' : 'riskTitle')} body={t('riskBody')} busy={saving} onClose={() => setRisk(null)} onConfirm={() => { if (risk === 'migrate') void migrate(); else void save(true); }} />
    </CardContent>
  </Card>;
}
