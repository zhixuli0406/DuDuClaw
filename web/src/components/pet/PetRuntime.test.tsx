/**
 * PetRuntime autonomous-wander engine — deterministic fake-timer tests.
 *
 * The engine must leave `idle` on its own (walk / rest / wave / jump) and
 * come back. A field report ("桌寵不會走動、坐下") motivated pinning this
 * with real clock advancement instead of code reading.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { clips, standardRows } from './spriteLayout';
import { render, act, cleanup, fireEvent } from '@testing-library/react';
import { PetRuntime } from './PetRuntime';
import type { PetRuntimePayload } from '@/lib/pet';

const finishPetDrag = vi.fn();
const petMoveBy = vi.fn(async (_dx: number) => false);
const isTauriMock = vi.fn(() => true);

vi.mock('@/lib/pet', () => ({
  isTauri: () => isTauriMock(),
  petMoveBy: (dx: number) => petMoveBy(dx),
  onPetAgentSignal: async () => () => {},
  openPetContextMenu: async () => {},
  finishPetDrag: (dx: number, dy: number) => finishPetDrag(dx, dy),
  startWindowDrag: async () => {},
}));

const proceduralPet: PetRuntimePayload = {
  slug: 'test-pet',
  displayName: '測試寵',
  mode: 'procedural',
  imageDataUrl: 'data:image/png;base64,iVBORw0KGgo=',
  spriteSheet: null,
} as unknown as PetRuntimePayload;

function currentState(container: HTMLElement): string {
  return container.querySelector('[data-pet-state]')!.getAttribute('data-pet-state')!;
}

describe('PetRuntime wander engine', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    petMoveBy.mockClear();
    isTauriMock.mockReturnValue(true);
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('leaves idle on its own within the first pick window', async () => {
    // Force the non-idle branch deterministically: r=0.5 → rest.
    vi.spyOn(Math, 'random').mockReturnValue(0.5);
    const { container } = render(<PetRuntime pet={proceduralPet} />);
    expect(currentState(container)).toBe('idle');
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000); // > WANDER_MIN+EXTRA at r=0.5
    });
    expect(currentState(container)).toBe('rest');
    // …and settles back to idle after the rest window.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(currentState(container)).toBe('idle');
  });

  it('walks (moving the window) and stops at the walk deadline', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0.1); // walk branch, dir = -1
    const { container } = render(<PetRuntime pet={proceduralPet} />);
    // Pick fires at 6000 + 0.1·8000 = 6.8s; walk deadline 2.4s later (9.2s).
    await act(async () => {
      await vi.advanceTimersByTimeAsync(7_000);
    });
    expect(currentState(container)).toBe('walk-left');
    expect(petMoveBy).toHaveBeenCalled();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_000); // past the walk deadline
    });
    expect(currentState(container)).toBe('idle');
  });

  it('falls back to a non-walk behavior outside Tauri', async () => {
    isTauriMock.mockReturnValue(false);
    vi.spyOn(Math, 'random').mockReturnValue(0.1); // walk range, but no Tauri
    const { container } = render(<PetRuntime pet={proceduralPet} />);
    // Pick at 6.8s; rest window 4.5s (ends 11.3s) — check inside it.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(7_000);
    });
    // r=0.1 < 0.62 → rest branch when walking is unavailable.
    expect(currentState(container)).toBe('rest');
    expect(petMoveBy).not.toHaveBeenCalled();
  });
});

it('shows attention ahead of work, then returns to work and idle', () => {
  const view = render(<PetRuntime pet={proceduralPet} mood="working" />);
  expect(currentState(view.container)).toBe('working');
  view.rerender(<PetRuntime pet={proceduralPet} pendingCount={2} mood="working" />);
  expect(currentState(view.container)).toBe('notify');
  view.rerender(<PetRuntime pet={proceduralPet} mood="working" />);
  expect(currentState(view.container)).toBe('working');
  view.rerender(<PetRuntime pet={proceduralPet} mood="idle" />);
  expect(currentState(view.container)).toBe('idle');
});

describe('custom sprite glance', () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });
  it.each([1872, 2288])('guards row 10 in a %i pixel sheet', (height) => {
    const drawImage = vi.fn();
    const canvas: { getContext: (id: string) => unknown } = HTMLCanvasElement.prototype;
    vi.spyOn(canvas, 'getContext').mockReturnValue({ clearRect: vi.fn(), drawImage });
    vi.stubGlobal(
      'Image',
      class {
        naturalWidth = 1536;
        naturalHeight = height;
        onload?: () => void;
        set src(_: string) {
          this.onload?.();
        }
      },
    );
    const p: PetRuntimePayload = {
      ...proceduralPet,
      mode: 'sprite',
      spriteSheet: {
        frameWidth: 192,
        frameHeight: 208,
        cols: 8,
        animations: Object.values(clips).map(([row, n]) => ({
          row,
          state: standardRows[row],
          frames: height === 1872 ? 8 : n,
          fps: 10,
        })),
      },
    };
    const { container, rerender } = render(<PetRuntime pet={p} />);
    const root = container.querySelector('[data-pet-state]')!;
    fireEvent.pointerMove(root, { clientX: -70, clientY: 0 });
    expect(drawImage.mock.calls.at(-1)?.slice(1, 3)).toEqual(
      height === 1872 ? [0, 0] : [4 * 192, 10 * 208],
    );
    fireEvent.pointerLeave(root);
    expect(drawImage.mock.calls.at(-1)?.slice(1, 3)).toEqual([0, 0]);
    rerender(<PetRuntime pet={p} mood="review" />);
    expect(drawImage.mock.calls.at(-1)?.[2]).toBe(8 * 208);
    rerender(<PetRuntime pet={p} mood="failed" />);
    expect(drawImage.mock.calls.at(-1)?.[2]).toBe(5 * 208);
    rerender(<PetRuntime pet={p} mood="notify" />);
    expect(drawImage.mock.calls.at(-1)?.[2]).toBe((height === 1872 ? 3 : 6) * 208);
  });
});

it('moves the custom pet on a fast drop without opening the dashboard', () => {
  const open = vi.fn();
  const view = render(<PetRuntime pet={proceduralPet} onActivate={open} />);
  const root = view.container.querySelector('[data-pet-state]')!;
  fireEvent.pointerDown(root, { pointerId: 1, button: 0, clientX: 20, clientY: 10 });
  fireEvent.pointerUp(root, { pointerId: 1, button: 0, clientX: 51, clientY: 36 });
  expect(finishPetDrag).toHaveBeenCalledWith(31, 26);
  expect(open).not.toHaveBeenCalled();
  expect(currentState(view.container)).toBe('fall');
});
