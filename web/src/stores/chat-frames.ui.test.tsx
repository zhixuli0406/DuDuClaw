import { expect, it } from 'vitest';
import { screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { TimelineMessages } from '@/components/chat/TimelineMessages';
import { startTurnThinking } from './chat-thinking';
import { startTurnTimeline } from './chat-timeline';
import type { ChatMessage } from './chat-store';

it.each([false, true])('shows a busy answer without announcing every chunk (compact=%s)', compact => {
  const user: ChatMessage = { id: 'u', role: 'user', content: 'question', turnId: 'turn', delivery: 'running', timestamp: 0 };
  const answer: ChatMessage = { id: 'a', role: 'assistant', content: 'partial', turnId: 'turn', timestamp: 0 };
  const props = { compact, activeMessageId: 'turn', timeline: startTurnTimeline(), thinking: startTurnThinking(0),
    renderMessage: (message: ChatMessage) => <p>{message.content}</p> };
  const { rerender } = renderWithProviders(<TimelineMessages {...props} messages={[user, answer]} isStreaming />);
  expect(screen.getByText('partial').parentElement).toHaveAttribute('aria-busy', 'true');
  expect(screen.getByText('partial').closest('[aria-live]')).toBeNull();
  expect(screen.getByText('Writing…')).toBeInTheDocument();
  expect(screen.getByTestId('turn-timeline-live')).toHaveTextContent('AI employee is working');
  rerender(<TimelineMessages {...props} messages={[user, { ...answer, content: '' }]} isStreaming />);
  expect(screen.queryByText('partial')).not.toBeInTheDocument();
  expect(screen.queryByText('Writing…')).not.toBeInTheDocument();
  expect(screen.getByTestId('turn-timeline-live')).toBeInTheDocument();
});
