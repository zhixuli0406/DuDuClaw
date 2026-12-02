import { describe, expect, it } from 'vitest';
import { createIntl, createIntlCache } from 'react-intl';
import type { ChatSessionSummary } from './api';
import { conversationCutoff, conversationTitle } from './conversation-title';
import en from '@/i18n/en.json';
import ja from '@/i18n/ja-JP.json';
import zh from '@/i18n/zh-TW.json';
const row: ChatSessionSummary = { session_id: 'view:opaque', agent_id: 'sales', title: 'Telegram conversation',
  channel: 'telegram', read_only: true, own_channel: true, last_active: '', tokens: 0, turns: 0 };

describe.each([['en', en], ['ja-JP', ja], ['zh-TW', zh]] as const)('conversation labels in %s', (locale, messages) => {
  const intl = createIntl({ locale, messages }, createIntlCache());
  it('preserves the backend generic title without replacing it with external-conversation text', () => {
    expect(conversationTitle(row, intl)).toBe('Telegram conversation');
    expect(conversationTitle({ ...row, own_channel: false }, intl)).toBe(messages['boundHistory.label']);
  });
  it('localizes a missing own title and the cutoff without exposing the session id', () => {
    expect(conversationTitle({ ...row, title: '' }, intl)).toContain('Telegram');
    const cutoff = conversationCutoff('2026-12-02T00:00:00Z', intl);
    expect(cutoff).toBeTruthy();
    expect(cutoff).not.toContain('ownHistory.');
    expect(conversationCutoff('invalid', intl)).toBeNull();
  });
});
