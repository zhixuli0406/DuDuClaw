import { describe, expect, it } from 'vitest';
import { applyTimeline, parseProcess, reconcileTimeline, startTurnTimeline } from './chat-timeline';

const narration = (seq = 1) => ({ type: 'narration', seq, id: 'n0', text: 'Inspecting', withheld: false, ts: 100 });
const step = (seq: number, phase: string, ts: number) => ({ type: 'step', seq, phase, tool: 'Bash', depth: 0, ts });
const thought = (seq: number, block = 't0', kind = 'summary') => ({
  type: 'thinking', seq, phase: 'update', block, kind, text: 'masked', started_at: 110,
});
const fold = (...frames: unknown[]) => frames.reduce<ReturnType<typeof startTurnTimeline>>(
  (turn, frame) => applyTimeline(turn, frame, 120), startTurnTimeline());

describe('turn timeline', () => {
  it('sorts out-of-order frames by the first block sequence and pairs delayed step starts', () => {
    const turn = fold(thought(5), step(4, 'end', 140), narration(), step(2, 'start', 120), thought(3));
    expect(turn.items.map(i => [i.kind, i.seq])).toEqual([['narration', 1], ['step', 2], ['thinking', 3]]);
    expect(turn.items[1]).toMatchObject({ phase: 'end', duration_ms: 20 });
    expect(turn.items[2]).toMatchObject({ text: 'masked', started_ts: 110 });
  });

  it('deduplicates frame replays and upserts narration, thinking and todo snapshots', () => {
    const first = narration();
    const turn = fold(first, first, { ...first, seq: 2, text: 'Next' }, thought(3), thought(4),
      { type: 'progress', kind: 'todo', content: 'one' }, { type: 'progress', kind: 'todo', content: 'two' });
    expect(turn.items).toHaveLength(3);
    expect(turn.items.map(i => i.text)).toEqual(['Next', 'masked', 'two']);
    expect(turn.items.map(i => i.seq)).toEqual([1, 3, 5]);
  });

  it('does not lose a sequenced frame that collides with an estimated todo position', () => {
    const turn = fold(narration(), { type: 'progress', kind: 'todo', content: 'Tasks' }, thought(2));
    expect(turn.items.map(i => i.kind)).toEqual(['narration', 'todo', 'thinking']);
  });

  it('pairs repeated tools separately and ignores duplicate boundary frames', () => {
    const end = step(2, 'end', 120);
    const turn = fold(step(1, 'start', 100), end, end, step(3, 'start', 130), step(4, 'end', 160));
    expect(turn.items.map(i => i.duration_ms)).toEqual([20, 30]);
  });

  it('keeps unfinished blocks when end is missing and ignores whole-turn usage', () => {
    const turn = fold(step(1, 'start', 100), thought(2), thought(3, 'turn'));
    expect(turn.items).toHaveLength(2);
    expect(turn.items[0].duration_ms).toBeUndefined();
    expect(turn.items[1].phase).toBe('update');
  });

  it('redaction clears past and future thinking, even with delayed or repeated starts', () => {
    const turn = fold(thought(1), thought(3, 't1'), thought(2, 't0', 'redacted'),
      { ...thought(4), phase: 'start' }, narration(5));
    expect(turn.items.filter(i => i.kind === 'thinking').every(i => i.text === undefined && i.kind_detail === 'redacted')).toBe(true);
    expect(turn.items.find(i => i.kind === 'narration')?.text).toBe('Inspecting');
  });

  it('withheld narration and text-less thinking snapshots clear prior text', () => {
    const turn = fold(narration(), { ...narration(2), withheld: true }, thought(3), { ...thought(4), text: undefined });
    expect(turn.items.every(i => i.text === undefined)).toBe(true);
  });

  it('replaces rather than merges live items on reconciliation, including empty snapshots', () => {
    const turn = fold(narration());
    const process = { version: 1, agent: 'sales', items: [{ seq: 3, kind: 'todo', id: 'todo', started_ts: 1, text: 'done' }], truncated: true };
    expect(reconcileTimeline(turn, process)).toEqual(process);
    expect(reconcileTimeline(turn, { version: 1, items: [] }).items).toEqual([]);
    expect(reconcileTimeline(turn, { version: 99, items: [] }).items).toEqual([]);
    expect(reconcileTimeline(turn, undefined).items).toEqual(turn.items);
    expect(turn.items).toHaveLength(1);
  });

  it('drops bad frames and validates field types without throwing', () => {
    const base = startTurnTimeline();
    for (const raw of [null, [], 42, {}, { type: 'narration' }, { ...step(1, 'start', 2), depth: '0' }, { ...thought(1), phase: 'bad' }]) {
      expect(applyTimeline(base, raw)).toBe(base);
    }
    for (const raw of [null, [], 'oops', { version: 2, items: [] }, { version: 1, items: {} }]) {
      expect(parseProcess(raw)).toBeUndefined();
    }
    expect(parseProcess({ version: 1, items: [null, { kind: 'new' },
      { seq: '1', kind: 'todo', id: 'todo', started_ts: 1 },
      { seq: 1, kind: 'todo', id: 'todo', started_ts: 1, text: 42, tokens: '5', truncated: 'yes', extra: 'drop' },
      { seq: 2, kind: 'thinking', id: 't0', started_ts: 1, kind_detail: 'redacted', text: 'hidden' },
    ] })?.items).toEqual([
      { seq: 1, kind: 'todo', id: 'todo', started_ts: 1 },
      { seq: 2, kind: 'thinking', id: 't0', started_ts: 1, kind_detail: 'redacted', text: undefined },
    ]);
  });
});
