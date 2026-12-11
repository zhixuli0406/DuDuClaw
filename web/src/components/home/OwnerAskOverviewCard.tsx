import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { CircleHelp, MessageCircleQuestion } from 'lucide-react';
import { api, type AgentInfo, type OwnerAskRange, type OwnerAskStatsResponse } from '@/lib/api';
import { ActorAvatar, Button, Card, CardContent, CardHeader, CardTitle } from '@/components/mds';
import { ADVANCED_SETTINGS_PATH } from '@/components/settings/advanced-settings-catalog';
import { cn } from '@/lib/utils';

/** Fixed home section; all figures come from the server's current ACL scope. */
export function OwnerAskOverviewCard({ agents, personal, admin }: {
  agents: ReadonlyArray<AgentInfo>; personal: boolean; admin: boolean;
}) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `home.ownerAsks.${key}` }, values);
  const [range, setRange] = useState<OwnerAskRange>('7d');
  const [attempt, setAttempt] = useState(0);
  const [data, setData] = useState<OwnerAskStatsResponse | null>(null);
  const [error, setError] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [tip, setTip] = useState(false);
  useEffect(() => {
    let alive = true;
    setData(null);
    setError(false);
    api.ownerAsks.stats(range).then((result) => {
      if (alive) setData(result);
    }).catch(() => { if (alive) setError(true); });
    return () => { alive = false; };
  }, [range, attempt]);

  const pickRange = (next: OwnerAskRange) => {
    if (next === range) return;
    setData(null);
    setError(false);
    setExpanded(false);
    setRange(next);
  };
  if (data && !data.enabled) return null;
  const rows = (data?.agents ?? []).filter((row) => row.asked > 0)
    .sort((a, b) => b.asked - a.asked || a.agent_id.localeCompare(b.agent_id));
  const shown = expanded ? rows : rows.slice(0, 5);
  const sum = (key: 'asked' | 'answered' | 'picked_default' | 'option_answers' | 'timeout_default' | 'timeout_paused') =>
    rows.reduce((total, row) => total + row[key], 0);
  const number = (n: number) => intl.formatNumber(n);
  const percent = (n: number | null) => n === null ? '—' : intl.formatNumber(n, { style: 'percent', maximumFractionDigits: 0 });
  const ratio = (n: number, d: number) => percent(d > 0 ? n / d : null);
  const resolved = sum('answered') + sum('timeout_default') + sum('timeout_paused');
  const columns = ['asked', 'answerRate', 'defaultPickRate', 'timeoutDefault'] as const;
  const tiles = [
    { value: number(sum('asked')), sub: t('askedBy', { count: rows.length }) },
    { value: ratio(sum('answered'), resolved), sub: t('answeredCount', { count: sum('answered') }) },
    { value: ratio(sum('picked_default'), sum('option_answers')), sub: t('pickedHint') },
    { value: number(sum('timeout_default')), sub: t('timeoutHint') },
  ];
  const employee = (id: string) => {
    const agent = agents.find((a) => a.name === id);
    return <div className="flex min-w-0 items-center gap-2.5">
      <ActorAvatar actorType="agent" size="lg" aria-hidden="true" />
      <div className="min-w-0">
        <p className="break-words font-normal text-foreground">{agent?.display_name || id}</p>
        {!personal && agent?.department && <p className="text-xs font-normal text-muted-foreground">{agent.department}</p>}
      </div>
    </div>;
  };
  return (
    <Card role="region" aria-label={t('title')}>
      <CardHeader className="flex flex-wrap items-start justify-between gap-3 sm:flex-row">
        <div className="space-y-1">
          <CardTitle className="flex items-center gap-2"><MessageCircleQuestion className="size-4 text-brand" aria-hidden="true" />{t('title')}</CardTitle>
          <p className="text-sm text-muted-foreground">{t(personal ? 'scopePersonal' : admin ? 'scopeAdmin' : 'scopeManager', { days: range === '7d' ? 7 : 30 })}</p>
        </div>
        <div role="radiogroup" aria-label={t('range')} className="inline-flex shrink-0 gap-0.5 rounded-lg bg-muted p-0.5">
          {(['7d', '30d'] as const).map((value) => <button key={value} type="button" role="radio"
            aria-checked={range === value} tabIndex={range === value ? 0 : -1}
            onKeyDown={(event) => {
              if (['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) {
                event.preventDefault();
                const next = event.key === 'Home' ? '7d' : event.key === 'End' ? '30d' : value === '7d' ? '30d' : '7d';
                pickRange(next);
                const buttons = event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('[role="radio"]');
                buttons?.[next === '7d' ? 0 : 1]?.focus();
              }
            }}
            onClick={() => pickRange(value)}
            className={cn('min-h-9 rounded-md px-3 text-sm focus-visible:outline-2 focus-visible:outline-ring', range === value ? 'bg-surface text-foreground shadow-sm' : 'text-muted-foreground')}>
            {t('days', { days: value === '7d' ? 7 : 30 })}
          </button>)}
        </div>
      </CardHeader>
      <CardContent className="space-y-4">
        {error ? <div role="alert" className="flex flex-wrap items-start gap-3 rounded-xl bg-destructive/10 p-4">
          <div className="flex-1"><p>{t('error')}</p><p className="text-sm text-muted-foreground">{t('errorHint')}</p></div>
          <Button size="sm" variant="secondary" onClick={() => { setError(false); setAttempt((n) => n + 1); }}>{t('retry')}</Button>
        </div> : !data ? <div role="status" className="space-y-3" aria-label={t('loading')}>
          <div aria-hidden="true" className="grid grid-cols-2 gap-3 md:grid-cols-4">{columns.map((key) => <div key={key} className="h-24 rounded-xl bg-muted motion-safe:animate-pulse" />)}</div>
          <p className="text-sm text-muted-foreground">{t('loading')}</p>
        </div> : rows.length === 0 ? <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed border-surface-border px-4 py-7 text-center">
          <MessageCircleQuestion className="size-7 text-muted-foreground" aria-hidden="true" />
          <p>{t('empty')}</p><p className="max-w-lg text-sm text-muted-foreground">{t('emptyHint')}</p>
          {range === '7d' && <Button size="sm" variant="outline" onClick={() => pickRange('30d')}>{t('see30')}</Button>}
        </div> : <>
          <dl className="grid grid-cols-2 overflow-hidden rounded-xl border border-surface-border md:grid-cols-4">
            {columns.map((column, index) => <div key={column} className="space-y-1 border-surface-border p-4 max-md:odd:border-r max-md:nth-[-n+2]:border-b md:not-last:border-r">
              <dt className="text-xs text-muted-foreground">{t(column)}</dt><dd className="font-mono text-2xl tabular-nums">{tiles[index].value}</dd>
              <dd className="text-xs text-muted-foreground">{tiles[index].sub}</dd>
            </div>)}
          </dl>
          <div className="flex justify-end">
            <Button variant="ghost" size="sm" aria-expanded={tip} onClick={() => setTip(!tip)}><CircleHelp className="size-4" aria-hidden="true" />{t('explain')}</Button>
          </div>
          {tip && <p role="note" className="rounded-lg border border-surface-border bg-muted p-3 text-sm">{t('defaultPickHelp')}</p>}
          <table className="hidden w-full table-fixed border-collapse text-sm md:table">
            <thead><tr className="border-b border-surface-border text-xs text-muted-foreground">
              <th scope="col" className="w-[28%] py-2 text-left font-medium">{t('employee')}</th>
              {columns.map((column) => <th scope="col" key={column} className="px-2 py-2 text-right font-medium">{t(column)}</th>)}
            </tr></thead>
            <tbody>{shown.map((row) => <tr key={row.agent_id} className="border-b border-surface-border/60">
              <th scope="row" className="py-3 pr-3 text-left">{employee(row.agent_id)}</th>
              <td className="px-2 py-3 text-right font-mono tabular-nums">{number(row.asked)}</td>
              <td className="px-2 py-3"><div className="flex items-center justify-end gap-2"><span className="font-mono tabular-nums">{percent(row.answer_rate)}</span>
                <span aria-hidden="true" className="hidden h-1.5 w-16 overflow-hidden rounded-full bg-muted lg:block"><span className="block h-full rounded-full bg-brand" style={{ width: `${(row.answer_rate ?? 0) * 100}%` }} /></span></div></td>
              <td className="px-2 py-3 text-right font-mono tabular-nums">{percent(row.default_pick_rate)}</td>
              <td className="px-2 py-3 text-right font-mono tabular-nums">{number(row.timeout_default)}</td>
            </tr>)}</tbody>
          </table>
          <ul className="space-y-2.5 md:hidden">{shown.map((row) => <li key={row.agent_id} className="space-y-3 rounded-xl border border-surface-border p-3">
            {employee(row.agent_id)}
            <dl className="grid grid-cols-2 gap-x-3 gap-y-2">{[number(row.asked), percent(row.answer_rate), percent(row.default_pick_rate), number(row.timeout_default)].map((value, index) =>
              <div key={columns[index]}><dt className="text-xs text-muted-foreground">{t(columns[index])}</dt><dd className="font-mono text-base tabular-nums">{value}</dd></div>)}</dl>
          </li>)}</ul>
          <div className="flex flex-wrap items-center justify-between gap-2">
            {rows.length > 5 && <Button variant="outline" size="sm" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>{t(expanded ? 'collapse' : 'expand', { count: rows.length })}</Button>}
            {admin && <Link to={ADVANCED_SETTINGS_PATH} className="inline-flex min-h-9 items-center text-sm text-brand hover:underline">{t('settings')}</Link>}
          </div>
          <p className="text-xs text-muted-foreground">{t('rateHelp')}</p>
        </>}
      </CardContent>
    </Card>
  );
}
