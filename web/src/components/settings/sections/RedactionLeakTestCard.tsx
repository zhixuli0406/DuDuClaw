import { useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type RedactionLeakTestSummary } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useAdminStepUp } from '@/components/step-up/useAdminStepUp';
import { ConfirmDialog } from '@/components/settings/controls';
import { Button, Card, CardContent, CardHeader, CardTitle, Input, Textarea, Switch,
  Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/mds';

const TOOLS = ['db_select', 'db_query', 'csv_read', 'xlsx_read'] as const;
const CHECKS = ['canaries_absent', 'originals_absent', 'residuals_absent', 'reply_restored'] as const;

export function RedactionLeakTestCard() {
  const admin = useAuthStore((s) => s.user?.role === 'admin');
  return admin ? <LeakTest /> : null;
}

function LeakTest() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `redaction.leakTest.${key}` });
  const [agent, setAgent] = useState('');
  const [tool, setTool] = useState<(typeof TOOLS)[number]>('db_select');
  const [args, setArgs] = useState('');
  const [userText, setUserText] = useState('');
  const [keep, setKeep] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const [failed, setFailed] = useState(false);
  const [summary, setSummary] = useState<RedactionLeakTestSummary | null>(null);
  const stepUp = useAdminStepUp();
  const rawArgs = args.split('\n').filter((line) => line.length > 0);
  const valid = /^[A-Za-z0-9_-]{1,64}$/.test(agent) && rawArgs.length <= 32
    && rawArgs.every((line) => /^[A-Za-z0-9_]+=/.test(line))
    && new Set(rawArgs.map((line) => line.split('=', 1)[0])).size === rawArgs.length;
  const run = async () => {
    if (!valid || inFlight.current) return;
    inFlight.current = true;
    // Snapshot exactly what was displayed in the confirmation.
    const input = { agent, tool, args: rawArgs, user_text: userText || null, keep };
    setConfirm(false); setBusy(true); setFailed(false); setSummary(null);
    try {
      const proof = await stepUp.ensure(t('explanation'));
      if (!proof) return;
      const result = await api.redaction.leakTest.run(input, proof);
      setSummary(result);
    } catch { stepUp.invalidate(); setFailed(true); }
    finally { inFlight.current = false; setBusy(false); }
  };
  const confirmation = `${t('agent')}: ${agent}\n${t('tool')}: ${tool}\n${t('args')}:\n${args}\n${t('userText')}:\n${userText}\n${t('keep')}: ${t(keep ? 'yes' : 'no')}`;
  return <Card>
    <CardHeader><CardTitle>{t('title')}</CardTitle></CardHeader>
    <CardContent className="space-y-3">
      <p className="text-sm text-muted-foreground">{t('hint')}</p>
      <fieldset disabled={busy || confirm} className="space-y-3">
        <label className="block space-y-1 text-sm">{t('agent')}<Input value={agent} maxLength={64} onChange={(event) => setAgent(event.target.value)} /></label>
        <div className="space-y-1 text-sm"><span>{t('tool')}</span>
          <Select value={tool} onValueChange={(value) => setTool(String(value) as (typeof TOOLS)[number])} disabled={busy || confirm}>
            <SelectTrigger aria-label={t('tool')}><SelectValue>{tool}</SelectValue></SelectTrigger>
            <SelectContent>{TOOLS.map((name) => <SelectItem key={name} value={name}>{name}</SelectItem>)}</SelectContent>
          </Select>
        </div>
        <label className="block space-y-1 text-sm">{t('args')}<Textarea value={args} maxLength={16384} onChange={(event) => setArgs(event.target.value)} /></label>
        <p className="text-xs text-muted-foreground">{t('argsHint')}</p>
        <label className="block space-y-1 text-sm">{t('userText')}<Textarea value={userText} maxLength={16384} onChange={(event) => setUserText(event.target.value)} /></label>
        <label className="flex items-center gap-2 text-sm"><Switch checked={keep} onCheckedChange={setKeep} disabled={busy || confirm} />{t('keep')}</label>
      </fieldset>
      <Button disabled={!valid || busy || confirm} aria-busy={busy} onClick={() => setConfirm(true)}>{t(busy ? 'running' : 'run')}</Button>
      {failed && <p role="alert" className="text-sm text-destructive">{t('failed')}</p>}
      {summary && <div role="status" className="space-y-2 text-sm">
        <p>{t(summary.passed ? 'passed' : 'notPassed')}</p>
        <dl><dt>{t('requests')}</dt><dd>{summary.requests}</dd><dt>{t('mappings')}</dt><dd>{summary.mappings}</dd>
          {CHECKS.map((check) => <div key={check}><dt>{t(check)}</dt><dd>{t(summary.checks[check] ? 'yes' : 'no')}</dd></div>)}
        </dl>
      </div>}
      <ConfirmDialog open={confirm} onClose={() => setConfirm(false)} onConfirm={() => void run()} title={t('confirm')} message={t('explanation')} confirmLabel={t('continue')} destructive={false}>
        <pre className="max-h-64 overflow-auto whitespace-pre-wrap break-all rounded bg-muted p-3 text-sm">{confirmation}</pre>
      </ConfirmDialog>
      {stepUp.dialog}
    </CardContent>
  </Card>;
}
