import type { SpriteSheet } from '@/lib/pet';
// Row, occupied columns, milliseconds per frame. Look poses are selected directly.
export const clips = {
  idle: [0, 6, 230],
  right: [1, 8, 88],
  left: [2, 8, 88],
  wave: [3, 4, 145],
  jump: [4, 5, 109],
  failed: [5, 8, 155],
  waiting: [6, 6, 175],
  working: [7, 6, 115],
  review: [8, 6, 165],
} as const;
export type Clip = keyof typeof clips;
export function direction(x: number, y: number) {
  return (Math.round((Math.atan2(x, -y) * 8) / Math.PI) + 16) % 16;
}

export const standardRows = [
  'idle',
  'running-right',
  'running-left',
  'waving',
  'jumping',
  'failed',
  'waiting',
  'running',
  'review',
] as const;
export function hasLookRows(sheet: SpriteSheet, width: number, height: number) {
  return (
    width === 1536 &&
    height === 2288 &&
    sheet.frameWidth === 192 &&
    sheet.frameHeight === 208 &&
    sheet.cols === 8 &&
    Object.values(clips).every(([row, count]) =>
      sheet.animations.some((a) => a.state === standardRows[row] && a.row === row && a.frames === count),
    )
  );
}
