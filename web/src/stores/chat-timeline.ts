/** Pure, per-turn timeline folding and shared live/history wire validation. */
import { applyThinking, startTurnThinking, type ThinkingFrame } from './chat-thinking';

export type TimelineKind = 'narration' | 'step' | 'thinking' | 'todo';
export interface TimelineItem {
  readonly seq: number;
  readonly kind: TimelineKind;
  readonly id: string;
  readonly started_ts: number;
  readonly text?: string;
  readonly withheld?: boolean;
  readonly tool?: string;
  readonly summary?: string;
  readonly depth?: number;
  readonly phase?: string;
  readonly kind_detail?: string;
  readonly duration_ms?: number;
  readonly tokens?: number;
  readonly truncated?: boolean;
}
export interface ChatProcess {
  readonly version: 1;
  readonly agent?: string | null;
  readonly items: readonly TimelineItem[];
  readonly truncated: boolean;
}
type Event = Record<string, unknown> & { seq: number };
export interface TurnTimeline {
  readonly items: readonly TimelineItem[];
  /** Replay in wire sequence order so delayed boundaries pair deterministically. */
  readonly events: readonly Event[];
}
const record = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === 'object' && !Array.isArray(v);
const uint = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const kinds = new Set(['narration', 'step', 'thinking', 'todo']);
const details = new Set(['summary', 'raw', 'progress', 'redacted', 'omitted']);

export function parseProcess(raw: unknown): ChatProcess | undefined {
  if (!record(raw) || raw.version !== 1 || !Array.isArray(raw.items)) return;
  const items: TimelineItem[] = [];
  for (const value of raw.items) {
    if (!record(value) || typeof value.kind !== 'string' || !kinds.has(value.kind)
      || typeof value.id !== 'string' || !value.id || !uint(value.seq) || !uint(value.started_ts)) continue;
    const item: Record<string, unknown> = {
      seq: value.seq, kind: value.kind, id: value.id, started_ts: value.started_ts,
    };
    for (const key of ['text', 'tool', 'summary']) if (typeof value[key] === 'string') item[key] = value[key];
    for (const key of ['depth', 'duration_ms', 'tokens']) if (uint(value[key])) item[key] = value[key];
    for (const key of ['withheld', 'truncated']) if (typeof value[key] === 'boolean') item[key] = value[key];
    if (typeof value.phase === 'string' && ['start', 'update', 'end'].includes(value.phase)) item.phase = value.phase;
    if (typeof value.kind_detail === 'string' && details.has(value.kind_detail)) item.kind_detail = value.kind_detail;
    if (item.withheld === true || item.kind_detail === 'redacted'
      || (item.kind === 'thinking' && !['summary', 'raw', 'progress'].includes(String(item.kind_detail)))) delete item.text;
    items.push(item as unknown as TimelineItem);
  }
  // Redaction is a whole-turn barrier, including blocks seen before the refusal.
  const revoked = items.some(item => item.kind === 'thinking' && item.kind_detail === 'redacted');
  return { version: 1, ...(typeof raw.agent === 'string' || raw.agent === null ? { agent: raw.agent } : {}),
    truncated: raw.truncated === true,
    items: items.map(item => revoked && item.kind === 'thinking'
      ? { ...item, text: undefined, kind_detail: 'redacted' } : item).sort((a, b) => a.seq - b.seq) };
}

export function startTurnTimeline(): TurnTimeline { return { items: [], events: [] }; }

export function reconcileTimeline(timeline: TurnTimeline, process: unknown): ChatProcess {
  // Presence is authoritative, even if validation leaves an empty snapshot.
  return process !== undefined ? parseProcess(process) ?? { version: 1, items: [], truncated: false }
    : { version: 1, items: timeline.items, truncated: false };
}

export function applyTimeline(timeline: TurnTimeline, raw: unknown, now = 0): TurnTimeline {
  if (!record(raw)) return timeline;
  const { type } = raw;
  if (type === 'narration') {
    if (typeof raw.id !== 'string' || !raw.id || !uint(raw.ts) || typeof raw.withheld !== 'boolean') return timeline;
  } else if (type === 'step') {
    if (typeof raw.phase !== 'string' || !['start', 'end'].includes(raw.phase) || typeof raw.tool !== 'string' || !raw.tool
      || !uint(raw.depth) || !uint(raw.ts)) return timeline;
  } else if (type === 'thinking') {
    if (typeof raw.phase !== 'string' || !['start', 'update', 'end'].includes(raw.phase) || typeof raw.block !== 'string'
      || !raw.block || raw.block === 'turn') return timeline;
  } else if (type === 'progress') {
    if (raw.kind !== 'todo' || typeof raw.content !== 'string') return timeline;
  } else return timeline;
  const seq = uint(raw.seq) ? raw.seq : Math.max(0, ...timeline.events.map(e => e.seq)) + 1;
  if (uint(raw.seq) && timeline.events.some(e => e.wire_seq === true && e.seq === seq)) return timeline;
  const event: Event = { ...raw, seq, wire_seq: uint(raw.seq), received_ts: now };
  const events = [...timeline.events, event].sort((a, b) => a.seq - b.seq);
  const items: TimelineItem[] = [];
  let thinking = startTurnThinking(0);
  const revoked = events.some(e => e.type === 'thinking' && e.kind === 'redacted');
  for (const e of events) {
    if (e.type === 'step') {
      const open = e.phase === 'end' ? items.findLastIndex(i => i.kind === 'step' && i.tool === e.tool
        && i.depth === e.depth && i.phase === 'start') : -1;
      if (open >= 0) items[open] = { ...items[open], phase: 'end', duration_ms: Math.max(0, Number(e.ts) - items[open].started_ts) };
      else items.push({ seq: e.seq, kind: 'step', id: `s${e.seq}`, started_ts: Number(e.ts),
        tool: String(e.tool), depth: Number(e.depth), phase: String(e.phase),
        ...(typeof e.summary === 'string' ? { summary: e.summary } : {}) });
      continue;
    }
    const kind = e.type === 'progress' ? 'todo' : e.type as TimelineKind;
    const id = String(kind === 'thinking' ? e.block : kind === 'todo' ? 'todo' : e.id);
    const index = items.findIndex(i => i.kind === kind && i.id === id);
    const prev = items[index];
    const base = { seq: prev?.seq ?? e.seq, kind, id,
      started_ts: prev?.started_ts ?? (uint(e.ts) ? e.ts : uint(e.started_at) ? e.started_at : Number(e.received_ts)) };
    let item: TimelineItem;
    if (kind === 'thinking') {
      thinking = applyThinking(thinking, { ...e, phase: prev && e.phase === 'start' ? 'update' : e.phase, kind: revoked ? 'redacted' : e.kind } as unknown as ThinkingFrame);
      const block = thinking.blocks.find(b => b.id === id)!;
      item = { ...base, kind_detail: block.kind, phase: block.done ? 'end' : String(e.phase), text: typeof e.text === 'string' ? block.text : undefined,
        duration_ms: block.durationMs, tokens: block.tokens, truncated: block.truncated };
    } else if (kind === 'narration') {
      item = { ...base, withheld: e.withheld === true, truncated: e.truncated === true,
        ...(e.withheld !== true && typeof e.text === 'string' ? { text: e.text } : {}) };
    } else item = { ...base, text: String(e.content) };
    if (index < 0) items.push(item); else items[index] = item;
  }
  return { items: items.sort((a, b) => a.seq - b.seq), events };
}
