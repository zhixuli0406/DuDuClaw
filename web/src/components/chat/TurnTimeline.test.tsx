import { describe, expect, it } from 'vitest';
import { fireEvent, screen, within } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import type { TimelineItem } from '@/stores/chat-timeline';
import type { ChatMessage } from '@/stores/chat-store';
import { TurnTimeline } from './TurnTimeline';
import { TimelineMessages } from './TimelineMessages';

const items: TimelineItem[] = [
  { id: 'n1', seq: 1, started_ts: 0, kind: 'narration', text: 'First explanation' },
  { id: 's1', seq: 2, started_ts: 0, kind: 'step', tool: 'Search', summary: 'Find reports', phase: 'end', duration_ms: 1000 },
  { id: 'n2', seq: 3, started_ts: 0, kind: 'narration', text: 'Second explanation' },
];
const process = { version: 1 as const, items, truncated: false };
const user: ChatMessage = { id: 'u', turnId: 'turn', role: 'user', content: 'Question', timestamp: 0, delivery: 'running' };
const answer: ChatMessage = { id: 'a', turnId: 'turn', role: 'assistant', content: 'Final answer', timestamp: 1, process };

describe('TurnTimeline', () => {
  it('keeps narration, step, narration order live, then collapses before the answer and expands', () => {
    const props = { timeline: { items, events: [] }, thinking: null, activeMessageId: 'turn', renderMessage: (m: ChatMessage) => <p>{m.content}</p> };
    const { rerender } = renderWithProviders(<TimelineMessages {...props} messages={[user]} isStreaming />);
    const rows = within(screen.getByRole('list')).getAllByRole('listitem');
    expect(rows.map(row => row.textContent)).toEqual([
      'First explanation', expect.stringContaining('Search'), 'Second explanation',
    ]);
    rerender(<TimelineMessages {...props} messages={[{ ...user, delivery: 'done' }, answer]} isStreaming={false} />);
    const toggle = screen.getByRole('button', { name: /Work process/ });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByText('First explanation')).not.toBeVisible();
    expect(screen.getByText('Final answer')).toBeVisible();
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByText('First explanation')).toBeVisible();
    expect(screen.getByTestId('turn-timeline').compareDocumentPosition(screen.getByText('Final answer')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('keeps a manually opened live timeline open when the assistant row appears', () => {
    const props = { timeline: { items, events: [] }, thinking: null, activeMessageId: 'turn', renderMessage: (m: ChatMessage) => <p>{m.content}</p> };
    const { rerender } = renderWithProviders(<TimelineMessages {...props} messages={[user]} isStreaming />);
    fireEvent.click(screen.getByRole('button', { name: /Work process/ }));
    fireEvent.click(screen.getByRole('button', { name: /Work process/ }));
    rerender(<TimelineMessages {...props} messages={[{ ...user, delivery: 'done' }, answer]} isStreaming={false} />);
    expect(screen.getByRole('button', { name: /Work process/ })).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByText('First explanation')).toBeVisible();
  });

  it('renders no shell for missing or empty history process', () => {
    const { container, rerender } = renderWithProviders(<TurnTimeline />);
    expect(container).toBeEmptyDOMElement();
    rerender(<TurnTimeline process={{ items: [], truncated: true }} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('treats an empty completion snapshot as authoritative', () => {
    const { rerender } = renderWithProviders(<TurnTimeline process={process} live />);
    rerender(<TurnTimeline process={{ items: [], truncated: false }} />);
    expect(screen.queryByTestId('turn-timeline')).toBeNull();
  });

  it('shows neutral statuses without missing text or withheld payloads', () => {
    const statuses: TimelineItem[] = [
      { id: 'n', seq: 1, started_ts: 0, kind: 'narration' },
      { id: 'w', seq: 2, started_ts: 0, kind: 'narration', withheld: true, text: 'SECRET' },
      { id: 't', seq: 3, started_ts: 0, kind: 'thinking', kind_detail: 'summary', duration_ms: 2000, tokens: 123 },
      { id: 's', seq: 4, started_ts: 0, kind: 'step', tool: 'Read', phase: 'start' },
    ];
    renderWithProviders(<TurnTimeline process={{ items: statuses, truncated: false }} incomplete />);
    expect(screen.getByText('Content unavailable')).toBeVisible();
    expect(screen.getByText('This narration was withheld by safety rules')).toBeVisible();
    expect(screen.queryByText('SECRET')).toBeNull();
    expect(screen.getByText('Thought for 2s')).toBeVisible();
    expect(screen.getByText('~123 tokens')).toBeVisible();
    expect(screen.getByText('End not reported')).toBeVisible();
  });

  it('uses compact previews with keyboard-operable full-text disclosures', () => {
    renderWithProviders(<TurnTimeline process={process} live compact />);
    const first = within(screen.getByRole('list')).getAllByRole('listitem')[0];
    expect(within(first).getByText('First explanation', { selector: 'p' })).toHaveClass('line-clamp-2');
    const toggle = within(first).getByRole('button', { name: /Show full text/ });
    expect(toggle).toHaveAttribute('type', 'button');
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(document.getElementById(toggle.getAttribute('aria-controls')!)).toBeVisible();
  });

  it('keeps an item expanded after completion', () => {
    const { rerender } = renderWithProviders(<TurnTimeline process={process} live compact />);
    const first = within(screen.getByRole('list')).getAllByRole('listitem')[0];
    fireEvent.click(within(first).getByRole('button', { name: /Show full text/ }));
    rerender(<TurnTimeline process={process} compact />);
    expect(screen.getByRole('button', { name: /Work process/ })).toHaveAttribute('aria-expanded', 'true');
    expect(within(first).getByRole('button', { name: /Hide full text/ })).toHaveAttribute('aria-expanded', 'true');
  });

  it('shows only a waiting timer when live items are absent', () => {
    renderWithProviders(<TurnTimeline live />);
    expect(screen.queryByRole('list')).toBeNull();
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.getByText(/Thinking…/)).toBeVisible();
  });

  it('renders process payloads as plain text', () => {
    const { container } = renderWithProviders(<TurnTimeline live process={{ items: [{ ...items[0], text: '<img src=x onerror=alert(1)> **text**' }], truncated: false }} />);
    expect(screen.getByText('<img src=x onerror=alert(1)> **text**')).toBeVisible();
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('strong')).toBeNull();
  });

  it('announces only fixed lifecycle text and gates animation behind motion-safe', () => {
    const { rerender } = renderWithProviders(<TurnTimeline process={process} live />);
    const liveRegion = screen.getByTestId('turn-timeline-live');
    expect(liveRegion).toHaveAttribute('aria-live', 'polite');
    expect(liveRegion).toHaveTextContent(/^AI employee is working$/);
    expect(screen.getByRole('list')).not.toHaveAttribute('aria-live');
    for (const row of screen.getAllByRole('listitem')) expect(row).toHaveClass('motion-safe:animate-in', 'motion-safe:duration-150');
    rerender(<TurnTimeline process={{ ...process, items: [...items, { ...items[0], id: 'n3', seq: 4, text: 'New token content' }] }} live />);
    expect(screen.getByTestId('turn-timeline-live')).toHaveTextContent(/^AI employee is working$/);
    rerender(<TurnTimeline process={process} />);
    expect(screen.getByTestId('turn-timeline-live')).toHaveTextContent(/^Reply complete$/);
  });

  it('retains an unfinished turn locally after cancellation', () => {
    const { rerender } = renderWithProviders(<TurnTimeline process={process} live />);
    rerender(<TurnTimeline incomplete />);
    expect(screen.getByText('First explanation')).toBeVisible();
    expect(screen.getByRole('button', { name: /Work process/ })).toHaveTextContent('Incomplete');
  });
});
