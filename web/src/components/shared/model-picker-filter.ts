import type { AvailableModel } from '@/hooks/useAvailableModels';

export type ModelPredicate = (model: AvailableModel) => boolean;

/** Independent predicates let account, product and tier filters compose. */
export function filterModels(models: readonly AvailableModel[], predicates: readonly ModelPredicate[]): AvailableModel[] {
  return models.filter(model => predicates.every(predicate => predicate(model)));
}

export const hasModelAccount: ModelPredicate = model => model.type === 'local' || model.has_account === true;

/** An omitted cap is supported by unscoped/legacy catalogues; an explicit denial is always enforced. */
export const withinModelTierCap: ModelPredicate = model => model.within_cap !== false;

export function modelPreferenceKey(viewer: string): string {
  return `duduclaw.models.showAll:${viewer}`;
}

export function readShowAll(key: string): boolean {
  try { return localStorage.getItem(key) === 'true'; } catch { return false; }
}

export function writeShowAll(key: string, value: boolean): void {
  try { localStorage.setItem(key, String(value)); } catch { /* Preference persistence is optional. */ }
}
