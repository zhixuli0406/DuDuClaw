import { applyTimeline, type TurnTimeline } from './chat-timeline';

/** Transient wire cursor; kept on its reply so concurrent turns stay independent. */
export interface AnswerStream {
  readonly epoch?: number;
  readonly block?: number;
  readonly seq?: number;
  readonly stopped?: boolean;
}
const uint = (value: unknown): value is number => Number.isSafeInteger(value) && Number(value) >= 0;

export function applyAnswerChunk(content: string, cursor: AnswerStream | undefined, frame: Record<string, unknown>) {
  if (typeof frame.content !== 'string' || cursor?.stopped) return;
  for (const key of ['epoch', 'block', 'seq']) if (frame[key] !== undefined && !uint(frame[key])) return;
  const epoch = uint(frame.epoch) ? frame.epoch : cursor?.epoch;
  const changedEpoch = epoch !== undefined && cursor?.epoch !== undefined && epoch > cursor.epoch;
  if (epoch !== undefined && cursor?.epoch !== undefined && epoch < cursor.epoch) return;
  if (!changedEpoch && uint(frame.seq) && cursor?.seq !== undefined && frame.seq <= cursor.seq) return;
  const block = uint(frame.block) ? frame.block : changedEpoch ? undefined : cursor?.block;
  if (!changedEpoch && block !== undefined && cursor?.block !== undefined && block < cursor.block) return;
  const changedBlock = !changedEpoch && block !== undefined && cursor?.block !== undefined && block > cursor.block;
  return {
    content: (changedEpoch || changedBlock ? '' : content) + frame.content,
    cursor: { epoch, block, seq: uint(frame.seq) ? frame.seq : changedEpoch ? undefined : cursor?.seq },
    prior: changedBlock ? content : '',
    changedEpoch,
  };
}

export function clearAnswerTimeline(timeline: TurnTimeline): TurnTimeline {
  const events = timeline.events.filter(event => event.answer_stream !== true);
  return events.reduce((result, event) => applyTimeline(result, event, Number(event.received_ts)), { items: [], events: [] } as TurnTimeline);
}

/** Narration is authoritative; synthetic prior blocks only fill missing live narration. */
export function answerNarration(timeline: TurnTimeline, text: string, cursor: AnswerStream | undefined, now: number): TurnTimeline {
  if (!text || timeline.items.some(item => item.kind === 'narration' && (item.withheld || sameNarration(item.text, text)))) return timeline;
  return applyTimeline(timeline, { type: 'narration', id: `answer-stream:${cursor?.epoch ?? 0}:${cursor?.block ?? 0}`,
    text, withheld: false, ts: now, seq: cursor?.seq, answer_stream: true }, now);
}

function sameNarration(a: unknown, b: unknown): boolean {
  return typeof a === 'string' && typeof b === 'string' && !!a.trim() && !!b.trim()
    && (a.trim().startsWith(b.trim()) || b.trim().startsWith(a.trim()));
}

export function applyAnswerNarration(timeline: TurnTimeline, frame: Record<string, unknown>, now: number): TurnTimeline {
  const events = timeline.events.filter(event => event.answer_stream !== true
    || (frame.withheld !== true && !sameNarration(event.text, frame.text)));
  const base = events.length === timeline.events.length ? timeline
    : events.reduce((result, event) => applyTimeline(result, event, Number(event.received_ts)), { items: [], events: [] } as TurnTimeline);
  return applyTimeline(base, frame, now);
}
