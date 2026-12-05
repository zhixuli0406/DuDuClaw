import { describe, expect, it } from 'vitest';
import { noticeLabelId, noticeName, noticeNameParts } from './session-notice';
import { historyToMessages } from '@/stores/chat-store';
import zhTW from '@/i18n/zh-TW.json';
import en from '@/i18n/en.json';
import jaJP from '@/i18n/ja-JP.json';

describe('stored notification labels', () => {
  it('labels web reminders in all three locales', () => {
    const label = noticeLabelId('reminder');
    expect(label).toBe('chat.notice.reminder');
    expect(zhTW['chat.notice.reminder']).toBe('提醒');
    expect(en['chat.notice.reminder']).toBe('Reminder');
    expect(jaJP['chat.notice.reminder']).toBe('リマインダー');
  });
  it.each(['scheduled_result', 'reminder', 'proactive', 'employee_notice', 'agent_message', 'continued_from'])('preserves %s as an assistant data message', kind => {
    const [message] = historyToMessages([{ role: 'assistant', content: 'daily\n\npayload', timestamp: '2026-12-02T01:00:00Z', notice_kind: kind }]);
    expect(message.role).toBe('assistant');
    expect(message.noticeKind).toBe(kind);
    expect(message.content).toBe('daily\n\npayload');
    expect(noticeLabelId(message.noticeKind)).toMatch(/^chat\.notice\./);
  });
  it('keeps failures separate and ignores unknown notice labels', () => {
    expect(noticeLabelId('turn_failure')).toBeUndefined();
    expect(noticeLabelId('unknown')).toBeUndefined();
    expect(noticeLabelId(null)).toBeUndefined();
    expect(historyToMessages([{role: 'assistant', content: 'failed', timestamp: '', notice_kind: 'turn_failure'}])[0].role).toBe('system');
  });
});


describe('projected schedule names', () => {
  it('uses only the projected text', () => {
    expect(noticeName('scheduled_result', 'daily\n\nreport')).toBe('daily');
    expect(noticeName('reminder', 'daily\n\nreport')).toBe('');
    expect(noticeName('scheduled_result', 'legacy result')).toBe('');
    const mask = { t: 'mask', cat: 'person', n: 1 };
    expect(noticeNameParts('scheduled_result', [mask, { t: 'text', v: ' report\n\nbody' }]))
      .toEqual([mask, { t: 'text', v: ' report' }]);
  });
});
