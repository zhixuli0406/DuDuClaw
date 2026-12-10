import { expect, it } from 'vitest';
import { buildUpdatePayload, isAdminOnlyPath, type EditFormState } from '@/pages/agent-form/editPayload';
import { DEFAULT_ADVANCED, DEFAULT_CAPABILITIES, DEFAULT_EVOLUTION_ADVANCED, DEFAULT_ODOO, DEFAULT_OS_WATCH, DEFAULT_RESEARCH, DEFAULT_RUNTIME, DEFAULT_V168 } from '@/pages/agent-form/defaults';
const state: EditFormState = {
  form: { display_name: 'Renamed' }, caps: DEFAULT_CAPABILITIES, osWatch: DEFAULT_OS_WATCH,
  research: DEFAULT_RESEARCH, runtime: { ...DEFAULT_RUNTIME, fallback: 'grok', fallbacks: ['codex', 'kimi'] },
  evoAdv: DEFAULT_EVOLUTION_ADVANCED, odoo: { ...DEFAULT_ODOO, unblock_models: [], clear_api_key: false, clear_password: false },
  adv: DEFAULT_ADVANCED, v: { ...DEFAULT_V168, effort: 'max', effort_by_runtime: { codex: 'xhigh', claude: 'max' } },
};
const context = { savedCloudPreferred: '', savedCloudFallback: '', hasSavedLocal: false, firstCloudModel: '' };
it('writes both effort fields together without losing advanced saved values', () => {
  expect(buildUpdatePayload(state, new Set(['v.effort', 'v.effort_by_runtime']), context).payload).toEqual({ model: { effort: 'max', effort_by_runtime: { codex: 'xhigh', claude: 'max' } } });
});
it('writes an ordered chain using the legacy first hop and additional hops', () => {
  expect(buildUpdatePayload(state, new Set(['runtime.fallback', 'runtime.fallbacks']), context).payload).toEqual({ runtime: { fallback: 'grok', fallbacks: ['codex', 'kimi'] } });
});
it('clears both fallback fields and the override map explicitly', () => {
  const cleared = { ...state, runtime: { ...state.runtime, fallback: '', fallbacks: [] }, v: { ...state.v, effort_by_runtime: {} } };
  expect(buildUpdatePayload(cleared, new Set(['runtime.fallback', 'runtime.fallbacks', 'v.effort_by_runtime']), context).payload).toEqual({ runtime: { fallback: '', fallbacks: [] }, model: { effort_by_runtime: {} } });
});
it('leaves effort and chain untouched on an unrelated save and marks both chain keys admin-only', () => {
  expect(buildUpdatePayload(state, new Set(['form.display_name']), context).payload).toEqual({ display_name: 'Renamed' });
  expect(isAdminOnlyPath('runtime.fallback')).toBe(true);
  expect(isAdminOnlyPath('runtime.fallbacks')).toBe(true);
  expect(isAdminOnlyPath('v.effort_by_runtime')).toBe(false);
});
