import { beforeEach, expect, it } from 'vitest';
import { fireEvent, screen } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { TemplateSelfCreate } from './TemplateSelfCreate';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import type { LibraryTemplateDetail } from '@/lib/template-library';
import en from '@/i18n/en.json';

beforeEach(() => {
  mockWsClient.call.mockReset();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
});
it.each([
  [{ code: 'stale_hash' }, 'changed'],
  ['self_create_template_changed', 'changed'],
  [{ code: -32000, data: { code: 'permission_denied' } }, 'permissionError'],
  ['需要管理員權限。', 'permissionError'],
  [new Error('offline'), 'retryError'],
])('maps template save failure %s to %s', async (failure, message) => {
  mockWsClient.call.mockImplementation(async method => {
    if (method === 'templates.self_create.get') return { settings: { valid: true, enabled: true }, openings: [{ template_key: 'sales', status: 'open', revision: 1 }] };
    if (method === 'templates.self_create.preview') return { eligible: true, revision: 1 };
    throw failure;
  });
  renderWithProviders(<TemplateSelfCreate template={{ id: 'company:sales', source: 'company', revision: 1, kind: 'agent', allowed_tools: ['mail'] } as LibraryTemplateDetail} onReload={() => {}} />);
  fireEvent.click(await screen.findByRole('switch'));
  expect(await screen.findByRole('alert')).toHaveTextContent(en[`selfCreate.${message}` as keyof typeof en]);
});
