import { it, expect, afterEach, vi } from 'vitest';
import { fireEvent, screen, act } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { PixelPet, PixelFrame } from './PixelPet';
import { clips, direction, hasLookRows, standardRows } from './spriteLayout';
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
it('uses 57 animated frames and 16 clockwise directions starting at noon', () => {
  expect(Object.values(clips).reduce((total, [, n]) => total + n, 0)).toBe(57);
  for (let i = 0; i < 16; i++) {
    expect(direction(Math.sin((i * Math.PI) / 8), -Math.cos((i * Math.PI) / 8))).toBe(i);
  }
});
it('never samples the padding after the last wave frame', () => {
  vi.useFakeTimers();
  const { container } = renderWithProviders(<PixelFrame size={104} clip="wave" />);
  const cell = () => container.querySelector('[data-cell]')?.getAttribute('data-cell');
  expect(cell()).toBe('24');
  act(() => vi.advanceTimersByTime(145 * 3));
  expect(cell()).toBe('27');
  act(() => vi.advanceTimersByTime(145));
  expect(cell()).toBe('24');
});
it('opens a keyboard menu and resumes the correct team signal after jumping', () => {
  vi.useFakeTimers();
  const { container } = renderWithProviders(
    <PixelPet label="Cat" size={180} mood="review" open={() => {}} />,
  );
  fireEvent.keyDown(screen.getByRole('button'), { key: 'F10', shiftKey: true });
  fireEvent.click(screen.getByRole('menuitem', { name: 'Jump' }));
  expect(container.querySelector('[data-clip="jump"]')).toBeTruthy();
  act(() => vi.advanceTimersByTime(550));
  expect(container.querySelector('[data-clip="review"]')).toBeTruthy();
});
it('sends a native drag once without opening pending work', () => {
  const open = vi.fn(),
    startDragging = vi.fn(async () => {});
  vi.stubGlobal('__TAURI__', { window: { getCurrentWindow: () => ({ startDragging }) } });
  renderWithProviders(<PixelPet label="Cat" size={180} mood="notify" open={open} />);
  const el = screen.getByRole('button');
  const pointer = { button: 0, isPrimary: true, pointerId: 3, clientX: 5, clientY: 8 };
  fireEvent.pointerDown(el, pointer);
  fireEvent.pointerMove(el, { ...pointer, clientX: 8 });
  expect(startDragging).not.toHaveBeenCalled();
  fireEvent.pointerMove(el, { ...pointer, clientX: 30 });
  fireEvent.pointerMove(el, { ...pointer, clientX: 35 });
  fireEvent.pointerUp(el, pointer);
  expect(startDragging).toHaveBeenCalledOnce();
  expect(open).not.toHaveBeenCalled();
  fireEvent.pointerDown(el, pointer);
  fireEvent.pointerUp(el, pointer);
  expect(open).toHaveBeenCalledOnce();
});
it('enters and leaves rest from the menu', () => {
  const { container } = renderWithProviders(
    <PixelPet label="Cat" size={180} mood="idle" open={() => {}} />,
  );
  fireEvent.contextMenu(screen.getByRole('button'));
  fireEvent.click(screen.getByText('Rest'));
  expect(container.querySelector('[data-clip="rest"]')).toBeTruthy();
  fireEvent.keyDown(screen.getByRole('button'), { key: 'ContextMenu' });
  fireEvent.click(screen.getByText('Resume'));
  expect(container.querySelector('[data-clip="idle"]')).toBeTruthy();
});

it('requires the v2 dimensions and animation counts before looking past row nine', () => {
  const meta = {
    frameWidth: 192,
    frameHeight: 208,
    cols: 8,
    animations: Object.values(clips).map(([row, frames]) => ({
      row,
      frames,
      state: standardRows[row],
      fps: 10,
    })),
  };
  expect(hasLookRows(meta, 1536, 2288)).toBe(true);
  expect(hasLookRows(meta, 1536, 1872)).toBe(false);
  expect(hasLookRows({ ...meta, cols: 7 }, 1536, 2288)).toBe(false);
  expect(
    hasLookRows({ ...meta, animations: meta.animations.map((a) => ({ ...a, frames: 8 })) }, 1536, 2288),
  ).toBe(false);
});

it('finishes a fast drop when WebKit delivers release before the OS moves', () => {
  const invoke = vi.fn(async () => false);
  const open = vi.fn();
  vi.stubGlobal('__TAURI__', { core: { invoke } });
  renderWithProviders(<PixelPet label="Cat" size={180} mood="notify" open={open} />);
  const el = screen.getByRole('button');
  const pointer = { button: 0, isPrimary: true, pointerId: 7, clientX: 5, clientY: 8 };
  fireEvent.pointerDown(el, pointer);
  fireEvent.pointerUp(el, { ...pointer, clientX: 42, clientY: 32 });
  expect(invoke).toHaveBeenCalledWith('pet_move_by', { dx: 37, dy: 24 });
  expect(open).not.toHaveBeenCalled();
});
