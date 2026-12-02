import { beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useConversationsStore } from '@/stores/conversations-store';
import { useChatStore } from '@/stores/chat-store';
import { ContinuedConversation } from './ContinuedConversation';

const content = '<continued_context channel="telegram" from="a" to="b">\n〔使用者〕&lt;script&gt;hello&lt;/script&gt;\n〔AI〕Prior reply\n</continued_context>';
beforeEach(() => {
  vi.restoreAllMocks();
  useConversationsStore.setState({ continuedFrom: { session_id: `view:v1:s:${'a'.repeat(64)}`, channel: 'telegram' }, viewOnly: false, viewError: false });
  useChatStore.setState({ sessionId: 'webchat:new', selectedAgentId: 'sales' });
});

it('starts collapsed and expands inert context with an accessible region', () => {
  const { container } = renderWithProviders(<ContinuedConversation content={content} />);
  const toggle = screen.getByRole('button', { name: 'Continued from Telegram' });
  expect(toggle).toHaveAttribute('aria-expanded', 'false');
  expect(screen.queryByRole('region')).not.toBeInTheDocument();
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute('aria-expanded', 'true');
  expect(screen.getByRole('region', { name: 'Previous conversation context' })).toHaveTextContent('You: <script>hello</script>');
  expect(container.querySelector('script')).toBeNull();
  expect(screen.queryByText(/<continued_context/)).not.toBeInTheDocument();
});

it('shows unavailable source when the backend no longer returns a link', () => {
  useConversationsStore.setState({ continuedFrom: null });
  renderWithProviders(<ContinuedConversation content={content} />);
  expect(screen.getByText('The original conversation is no longer available')).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'View original conversation' })).not.toBeInTheDocument();
});

it('opens the original through the read-only history store', async () => {
  const resume = vi.spyOn(useConversationsStore.getState(), 'resume').mockResolvedValue(true);
  renderWithProviders(<ContinuedConversation content={content} />);
  fireEvent.click(screen.getByRole('button', { name: 'View original conversation' }));
  await waitFor(() => expect(resume).toHaveBeenCalledWith(expect.objectContaining({ channel: 'telegram', read_only: true, own_channel: true })));
});

it('retains the web conversation and disables the link if source access was revoked', async () => {
  vi.spyOn(useConversationsStore.getState(), 'resume').mockImplementation(async () => {
    useConversationsStore.setState({ viewOnly: true, viewError: true });
    return false;
  });
  renderWithProviders(<ContinuedConversation content={content} />);
  fireEvent.click(screen.getByRole('button', { name: 'View original conversation' }));
  await screen.findByText('The original conversation is no longer available');
  expect(useConversationsStore.getState().viewOnly).toBe(false);
  expect(useChatStore.getState().sessionId).toBe('webchat:new');
});
