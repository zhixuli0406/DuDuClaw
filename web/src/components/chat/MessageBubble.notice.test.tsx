import { describe, expect, it } from 'vitest';
import { screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import type { ChatMessage } from '@/stores/chat-store';
import { MessageBubble } from './MessageBubble';

describe('conversation notice labels', () => {
  it.each([
    ['scheduled_result', 'daily\n\nDelivered report', 'Scheduled result：daily'],
    ['reminder', 'Take a break', 'Reminder'],
    ['proactive', 'Found an issue', 'Proactive notice'],
    ['employee_notice', 'Deployment finished', 'Employee notice'],
    ['agent_message', 'I sent an update', 'AI message'],
  ])('renders %s before its message content', (noticeKind, content, label) => {
    const message: ChatMessage = { id: 'notice', role: 'assistant', content, timestamp: 0, noticeKind };
    const { container } = renderWithProviders(<MessageBubble message={message} />);
    const bubble = container.querySelector('.bg-surface');
    expect(bubble?.querySelector('div.text-xs.font-medium')).toHaveTextContent(label);
    expect(bubble?.textContent).toContain(content.split('\n')[0]);
  });

  it('keeps unknown notice kinds unlabeled and turn failures in the existing system style', () => {
    const { container, rerender } = renderWithProviders(<MessageBubble message={{ id: 'unknown', role: 'assistant', content: 'Plain message', timestamp: 0, noticeKind: 'future_kind' }} />);
    expect(screen.queryByText('future_kind')).not.toBeInTheDocument();
    expect(container.querySelector('.bg-surface')?.querySelector('div.text-xs.font-medium')).toBeNull();

    rerender(<MessageBubble message={{ id: 'failure', role: 'system', content: 'Turn failed', timestamp: 0, noticeKind: 'turn_failure' }} />);
    const failureBubble = container.querySelector('[class*="bg-destructive/10"]');
    expect(failureBubble).toHaveTextContent('Turn failed');
    expect(failureBubble?.querySelector('div.text-xs.font-medium')).toBeNull();
  });
});
