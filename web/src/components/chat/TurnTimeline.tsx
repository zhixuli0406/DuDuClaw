import { useEffect, useId, useState } from 'react';
import { useIntl } from 'react-intl';
import { Check, ChevronDown, Circle, Clock } from 'lucide-react';
import type { ChatProcess, TimelineItem } from '@/stores/chat-timeline';
import type { TurnThinking } from '@/stores/chat-thinking';
import { cn } from '@/lib/utils';
import { formatThinkingDuration, formatThinkingTokens, useElapsedSeconds } from './thinking-format';

function ProcessItem({ item, live, compact, onExpand }: { item: TimelineItem; live: boolean; compact: boolean; onExpand: () => void }) {
  const intl = useIntl();
  const [open, setOpen] = useState(false);
  const panelId = useId();
  const t = (name: string) => intl.formatMessage({ id: `chat.process.${name}` });
  const thinking = item.kind === 'thinking';
  const withheld = item.withheld || item.kind_detail === 'redacted';
  // Keep status-only and withheld items useful without exposing their payload.
  const text = withheld ? undefined : item.text?.trim();
  const label = item.kind === 'step' ? item.tool || t('step')
    : thinking ? formatThinkingDuration(intl, Math.ceil((item.duration_ms ?? 0) / 1000), live && item.phase !== 'end')
      : t(item.kind);
  const note = withheld ? (thinking
    ? intl.formatMessage({ id: 'chat.thinking.redacted' }) : t('withheld'))
    : thinking && item.kind_detail === 'omitted' ? intl.formatMessage({ id: 'chat.thinking.omitted' })
      : !text && item.kind !== 'step' && !thinking ? t('statusOnly') : undefined;
  const detail = note || (item.kind === 'step' ? item.summary : text);
  const expandable = !!detail && (compact || thinking || item.kind === 'step');
  const running = item.kind === 'step' && item.phase !== 'end';
  const Icon = item.kind === 'step' && !running ? Check : Circle;
  const content = <>
    {(item.kind === 'step' || thinking || !detail) && <span className="font-medium">{label}</span>}
    {detail && <span className={cn('whitespace-pre-wrap break-words [overflow-wrap:anywhere]',
      !open && compact && (item.kind === 'narration' ? 'line-clamp-2' : 'line-clamp-1'),
      !open && item.kind === 'step' && 'line-clamp-1')}>{detail}</span>}
    {item.kind === 'step' && <span className="text-xs text-muted-foreground">{running ? t(live ? 'running' : 'unreported')
      : item.duration_ms !== undefined ? intl.formatMessage({ id: 'chat.process.seconds' }, { seconds: Math.round(item.duration_ms / 100) / 10 }) : t('done')}</span>}
    {thinking && item.tokens !== undefined && <span className="text-xs tabular-nums">{formatThinkingTokens(intl, item.tokens)}</span>}
    {item.truncated && <span className="text-xs">{intl.formatMessage({ id: 'chat.thinking.truncated' })}</span>}
  </>;
  return <li className="flex min-w-0 gap-2 motion-safe:animate-in motion-safe:fade-in-0 motion-safe:duration-150"
    style={{ paddingInlineStart: `${Math.min(item.depth ?? 0, 6) * 12}px` }}>
    <Icon className="mt-1 size-3.5 shrink-0" aria-hidden="true" />
    {expandable ? <div className="min-w-0 flex-1">
      <button type="button" aria-expanded={open} aria-controls={panelId}
        onClick={() => { if (!open) onExpand(); setOpen(value => !value); }}
        className="flex min-h-9 w-full min-w-0 items-start gap-2 rounded text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
        <span className="min-w-0 flex-1">{label}</span>
        {item.kind === 'step' && <span className="shrink-0 text-xs tabular-nums">{running ? t(live ? 'running' : 'unreported')
          : item.duration_ms !== undefined ? intl.formatMessage({ id: 'chat.process.seconds' }, { seconds: Math.round(item.duration_ms / 100) / 10 }) : t('done')}</span>}
        <span className="shrink-0 text-xs underline">{t(open ? 'hide' : 'show')}</span>
      </button>
      <div id={panelId} hidden={!open} className="space-y-1">{content}</div>
      {!open && (compact || item.kind === 'step') && !thinking && <div className="text-muted-foreground">{detail && <p className={item.kind === 'narration' ? 'line-clamp-2 whitespace-pre-wrap break-words' : 'truncate'}>{detail}</p>}</div>}
    </div> : <div className="min-w-0 flex-1 space-y-1">{content}</div>}
  </li>;
}

/** Plain-text process shared by live turns, history and the operator console. */
export function TurnTimeline({ process, live = false, incomplete = false, compact = false, thinking }: {
  process?: Pick<ChatProcess, 'items' | 'truncated'>;
  live?: boolean;
  incomplete?: boolean;
  compact?: boolean;
  thinking?: TurnThinking | null;
}) {
  const intl = useIntl();
  // null follows the turn lifecycle; an explicit user choice survives completion.
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const [mountedAt] = useState(Date.now);
  const panelId = useId();
  const seconds = useElapsedSeconds(thinking?.startedAt ?? mountedAt, live ? undefined : thinking?.endedAt ?? mountedAt);
  const [previous, setPrevious] = useState(process);
  useEffect(() => { if (live && process) setPrevious(process); }, [live, process]);
  const displayed = incomplete && !process?.items.length ? previous : process;
  const items = [...(displayed?.items ?? [])].sort((a, b) => a.seq - b.seq);
  const open = manualOpen ?? (live || incomplete);
  const steps = items.filter(item => item.kind === 'step').length;
  const thinkingMs = items.filter(item => item.kind === 'thinking').reduce((sum, item) => sum + (item.duration_ms ?? 0), 0);
  const t = (name: string) => intl.formatMessage({ id: `chat.process.${name}` });
  if (!items.length && !live) return null;

  return <section data-testid="turn-timeline" className={cn('min-w-0 rounded-xl border border-surface-border bg-surface text-muted-foreground', compact ? 'px-3 py-1' : 'px-3 py-2')}>
    <span className="sr-only" aria-live="polite" data-testid="turn-timeline-live">{live ? t('working') : incomplete ? t('incomplete') : t('complete')}</span>
    {items.length > 0 && <>
      <button type="button" aria-expanded={open} aria-controls={panelId}
        onClick={() => setManualOpen(!open)}
        className="flex min-h-11 w-full items-center gap-2 rounded text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
        <ChevronDown aria-hidden="true" className={cn('size-3.5 shrink-0 motion-safe:transition-transform', !open && '-rotate-90')} />
        <span className="font-medium text-foreground">{t('title')}</span>
        <span className="min-w-0">{live ? t('running') : incomplete ? t('incomplete') : <>
          {steps > 0 && <> · {intl.formatMessage({ id: 'chat.process.steps' }, { count: steps })}</>}
          {thinkingMs > 0 && <> · {formatThinkingDuration(intl, Math.ceil(thinkingMs / 1000), false)}</>}
        </>}</span>
      </button>
      <div id={panelId} hidden={!open}>
        <ol className="space-y-3 border-l border-surface-border pl-3 text-xs leading-relaxed">
          {items.map(item => <ProcessItem key={`${item.kind}:${item.id}`} item={item} live={live} compact={compact} onExpand={() => setManualOpen(true)} />)}
        </ol>
        {thinking?.rawNeedsRedaction && <p className="mt-2 text-xs">{intl.formatMessage({ id: 'chat.thinking.rawNeedsRedaction' })}</p>}
        {displayed?.truncated && <p className="mt-2 text-xs">{intl.formatMessage({ id: 'chat.thinking.truncated' })}</p>}
      </div>
    </>}
    {live && <div className="flex items-center gap-2 py-2 text-xs tabular-nums">
      <Clock className="size-3.5" aria-hidden="true" />
      <span>{formatThinkingDuration(intl, seconds, true)}</span>
    </div>}
  </section>;
}
