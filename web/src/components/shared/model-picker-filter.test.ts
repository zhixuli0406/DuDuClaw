import { expect, it, vi } from 'vitest';
import { filterModels, hasModelAccount, modelPreferenceKey, readShowAll, writeShowAll } from './model-picker-filter';
import type { AvailableModel } from '@/hooks/useAvailableModels';

const models: AvailableModel[] = [
  { id: 'added', label: 'Added', type: 'cloud', has_account: true },
  { id: 'missing', label: 'Missing', type: 'cloud', has_account: false },
  { id: 'unknown', label: 'Unknown', type: 'cloud' },
  { id: 'local:a', label: 'Local', type: 'local' },
];
it('composes account and future predicates without mutating the list', () => {
  expect(filterModels(models, [hasModelAccount]).map(m => m.id)).toEqual(['added', 'local:a']);
  expect(filterModels(models, [hasModelAccount, m => m.id !== 'added']).map(m => m.id)).toEqual(['local:a']);
  expect(filterModels(models, [])).toEqual(models);
  expect(models).toHaveLength(4);
});
it('isolates saved preferences per viewer', () => {
  localStorage.clear();
  writeShowAll(modelPreferenceKey('alice'), true);
  expect(readShowAll(modelPreferenceKey('alice'))).toBe(true);
  expect(readShowAll(modelPreferenceKey('bob'))).toBe(false);
});
it('tolerates preference read and write errors', () => {
  const read = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('blocked'); });
  const write = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('blocked'); });
  expect(readShowAll('key')).toBe(false);
  expect(() => writeShowAll('key', true)).not.toThrow();
  read.mockRestore(); write.mockRestore();
});
