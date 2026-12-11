import { expect, it, vi } from 'vitest';
import { filterModels, hasModelAccount, withinModelTierCap, modelPreferenceKey, readShowAll, writeShowAll } from './model-picker-filter';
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
it('keeps tier caps enforced when the account filter is lifted', () => {
  const catalogue: AvailableModel[] = [
    ...models,
    { id: 'permitted', label: 'Permitted', type: 'cloud', has_account: true, within_cap: true },
    { id: 'over-cap', label: 'Over cap', type: 'cloud', has_account: true, within_cap: false },
    { id: 'over-cap-missing', label: 'Over cap missing', type: 'cloud', has_account: false, within_cap: false },
    { id: 'over-cap-local', label: 'Over cap local', type: 'local', within_cap: false },
  ];
  expect(filterModels(catalogue, [withinModelTierCap, hasModelAccount]).map(m => m.id))
    .toEqual(['added', 'local:a', 'permitted']);
  expect(filterModels(catalogue, [withinModelTierCap]).map(m => m.id))
    .toEqual(['added', 'missing', 'unknown', 'local:a', 'permitted']);
});
it('tolerates preference read and write errors', () => {
  const read = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('blocked'); });
  const write = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('blocked'); });
  expect(readShowAll('key')).toBe(false);
  expect(() => writeShowAll('key', true)).not.toThrow();
  read.mockRestore(); write.mockRestore();
});
