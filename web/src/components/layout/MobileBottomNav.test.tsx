import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router';
import { IntlProvider } from 'react-intl';
import en from '@/i18n/en.json';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { useConversationsStore } from '@/stores/conversations-store';
import { MobileBottomNav } from './MobileBottomNav';

function Location() {
  return <output data-testid="location">{useLocation().pathname}</output>;
}
const originalStartNew = useConversationsStore.getState().startNew;
afterEach(() => {
  vi.restoreAllMocks();
  // Zustand merges copy actions into new state objects; restoring a spy on an
  // old object does not restore the action in the current store.
  useConversationsStore.setState({ startNew: originalStartNew });
});

describe('mobile new conversation', () => {
  it.each(['admin', 'manager', 'employee'] as const)('hides task navigation and resets chat for %s', role => {
    useAuthStore.setState({ user: { id: 'u1', role } as never });
    useSystemStore.setState({ status: { edition_profile: 'enterprise', employee_tasks: true } as never });
    const startNew = vi.fn();
    useConversationsStore.setState({ startNew });
    const { container } = renderWithProviders(<><MobileBottomNav /><Location /></>);
    expect(container.querySelector('a[href="/tasks"], a[href="/goals"], a[href="/assign"]')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'New chat' }));
    expect(startNew).toHaveBeenCalledOnce();
    expect(screen.getByTestId('location')).toHaveTextContent('/chat');
  });
});

describe('mobile task entry switch', () => {
  for (const role of ['admin', 'manager', 'employee'] as const) {
    for (const edition of ['enterprise', 'personal']) {
      it.each([true, false, undefined, 'true'])(`uses task_entries=%s for ${role}/${edition}`, taskEntries => {
        useAuthStore.setState({ user: { id: 'u1', role } as never });
        useSystemStore.setState({ status: { edition_profile: edition, task_entries: taskEntries, employee_tasks: false } as never });
        const { container } = render(<IntlProvider messages={en} locale="en"><MemoryRouter initialEntries={['/assign']}><MobileBottomNav /><Location /></MemoryRouter></IntlProvider>);
        const enabled = taskEntries === true;
        expect(!!container.querySelector('a[href="/tasks"]')).toBe(enabled);
        const button = screen.getByRole('button', { name: enabled ? 'New task' : 'New chat' });
        expect(button.getAttribute('aria-current')).toBe(enabled ? 'page' : null);
        fireEvent.click(button);
        expect(screen.getByTestId('location')).toHaveTextContent(enabled ? '/assign' : '/chat');
      });
    }
  }

  it('hides the board again when status becomes unreadable', () => {
    useSystemStore.setState({ status: { task_entries: true } as never });
    const { container } = renderWithProviders(<MobileBottomNav />);
    expect(container.querySelector('a[href="/tasks"]')).not.toBeNull();
    act(() => useSystemStore.setState({ status: null }));
    expect(container.querySelector('a[href="/tasks"]')).toBeNull();
    expect(screen.getByRole('button', { name: 'New chat' })).toBeInTheDocument();
  });
});
