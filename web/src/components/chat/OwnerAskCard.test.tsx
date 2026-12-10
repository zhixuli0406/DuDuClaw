import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import type { OwnerAskQuestion } from '@/lib/api';
import { OwnerAskCard } from './OwnerAskCard';

let question: OwnerAskQuestion;
beforeEach(() => {
  mockWsClient.call.mockClear();
  useAuthStore.setState({ user: { id: 'owner', role: 'admin' } as never });
  question = { id: 'q1', agent_id: 'alice', question: 'Which version?', options: ['New', 'Old'], default_index: 0,
    expires_at: Date.now() + 120000, state: 'waiting', picked_index: null, free_text: false, timeout_action: 'default' };
  mockWsClient.call.mockImplementation(async (method: string, params: unknown) => {
    if (method === 'owner_asks.get') return { ...question };
    if (method === 'owner_asks.answer') {
      const answer = params as { picked_index?: number; free_text?: string };
      question = { ...question, state: answer.free_text ? 'answered_text' : 'answered_option', picked_index: answer.picked_index ?? null };
      return { id: 'q1', accepted: true };
    }
    return {};
  });
});
afterEach(() => vi.useRealTimers());

describe('OwnerAskCard', () => {
  it('marks the default accessibly and sends an option once', async () => {
    renderWithProviders(<OwnerAskCard id="q1" />);
    const option = await screen.findByRole('button', { name: 'New', description: 'Default' });
    expect(option).toHaveAccessibleDescription('Default');
    expect(screen.getByRole('group', { name: 'Question from alice' })).toBeInTheDocument();
    expect(screen.getByRole('timer')).toHaveAttribute('aria-live', 'polite');
    expect(screen.getByRole('timer')).toHaveTextContent('Default will be taken in 2 min');
    expect(document.activeElement).not.toBe(option);
    fireEvent.click(option); fireEvent.click(option);
    expect(await screen.findByText('You chose: New')).toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'owner_asks.answer')).toEqual([
      ['owner_asks.answer', { id: 'q1', picked_index: 0 }],
    ]);
  });

  it('submits trimmed free text and rejects empty or oversized input', async () => {
    renderWithProviders(<OwnerAskCard id="q1" />);
    const input = await screen.findByLabelText('Other answer');
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    fireEvent.change(input, { target: { value: 'a'.repeat(2001) } });
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    fireEvent.change(input, { target: { value: '  Both versions  ' } });
    fireEvent.submit(input.closest('form')!);
    expect(await screen.findByText('You replied with text')).toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('owner_asks.answer', { id: 'q1', free_text: 'Both versions' });
  });

  it.each([
    ['timeout_default', 'Timed out. Adopted default: New'],
    ['timeout_paused', 'Timed out. The AI has paused this work.'],
    ['cancelled', 'Cancelled'],
    ['answered_elsewhere', 'Answered on another channel'],
  ] as const)('renders %s without answer controls', async (state, text) => {
    question.state = state;
    renderWithProviders(<OwnerAskCard id="q1" />);
    expect(await screen.findByText(text)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'New', description: 'Default' })).not.toBeInTheDocument();
  });

  it('waits for the authoritative outcome when the countdown expires', async () => {
    vi.useFakeTimers();
    question.expires_at = Date.now() + 1000;
    question.timeout_action = 'pause';
    renderWithProviders(<OwnerAskCard id="q1" />);
    await act(async () => { await Promise.resolve(); });
    expect(screen.getByRole('timer')).toHaveTextContent('Work will pause in 1 min');
    await act(async () => { vi.advanceTimersByTime(1000); });
    expect(screen.getByRole('timer')).toHaveTextContent('Checking the outcome');
    expect(screen.getByRole('button', { name: 'New', description: 'Default' })).toBeDisabled();
    expect(screen.queryByText('Timed out. The AI has paused this work.')).not.toBeInTheDocument();
    question.state = 'timeout_paused';
    await act(async () => { vi.advanceTimersByTime(5000); });
    expect(screen.getByText('Timed out. The AI has paused this work.')).toBeInTheDocument();
  });

  it('refreshes after a race and preserves the authoritative answer', async () => {
    renderWithProviders(<OwnerAskCard id="q1" />);
    const button = await screen.findByRole('button', { name: 'New', description: 'Default' });
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'owner_asks.answer') throw new Error('Already answered');
      return { ...question, state: 'answered_elsewhere' };
    });
    fireEvent.click(button);
    expect(await screen.findByText('Answered on another channel')).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('Could not confirm');
  });

  it('never shows answer controls when the authorized read fails', async () => {
    mockWsClient.call.mockRejectedValue('permission_denied');
    renderWithProviders(<OwnerAskCard id="q1" />);
    expect(await screen.findByText('You do not have permission to view this card.')).toBeInTheDocument();
    expect(screen.queryByLabelText('Other answer')).not.toBeInTheDocument();
    expect(screen.queryByText('Which version?')).not.toBeInTheDocument();
  });
});
