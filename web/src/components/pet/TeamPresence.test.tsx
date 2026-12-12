import { act, renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useTeamMood } from './TeamPresence';
import { sendTeamMood } from '@/lib/pet';

afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });

it('sends only a mood to the mascot window and expires a lost connection', async () => {
  vi.useFakeTimers();
  const emitTo = vi.fn(async () => {});
  const stop = vi.fn();
  let deliver!: (event: { payload: unknown }) => void;
  const listen = vi.fn(async (_: string, handler: typeof deliver) => { deliver = handler; return stop; });
  vi.stubGlobal('__TAURI__', { event: { emitTo, listen } });
  const view = renderHook(() => useTeamMood());
  await act(async () => { sendTeamMood('working'); });
  expect(emitTo).toHaveBeenCalledWith('mascot', 'pet://team-mood', 'working');
  act(() => deliver({ payload: 'working' }));
  expect(view.result.current).toBe('working');
  act(() => deliver({ payload: { name: 'private' } }));
  expect(view.result.current).toBe('working');
  act(() => vi.advanceTimersByTime(30001));
  expect(view.result.current).toBe('idle');
  view.unmount();
  expect(stop).toHaveBeenCalledOnce();
});
