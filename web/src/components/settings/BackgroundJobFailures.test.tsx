import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { api } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { BackgroundJobFailures } from './BackgroundJobFailures';

beforeEach(() => {
  vi.restoreAllMocks();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
});

describe('BackgroundJobFailures', () => {
  it('shows the job, employee, sanitized reason, count and last time', async () => {
    vi.spyOn(api.system, 'backgroundFailures').mockResolvedValue({ failures: [{
      job: 'summary', agent_id: 'worker', agent_name: 'Alice',
      reason: 'not_logged_in', count: 4, last_time: 1796256000,
    }] });
    renderWithProviders(<BackgroundJobFailures />);
    expect(await screen.findByText(/Alice · Conversation summary/)).toBeInTheDocument();
    expect(screen.getByText(/Not signed in, or sign-in has expired/)).toBeInTheDocument();
    expect(screen.getByText(/4 consecutive failures/)).toBeInTheDocument();
    expect(document.querySelector('time')).toHaveAttribute('dateTime', new Date(1796256000 * 1000).toISOString());
  });

  it.each(['manager', 'employee', undefined])('does not fetch or render for %s', async (role) => {
    useAuthStore.setState({ user: role ? { id: 'viewer', role } as never : null });
    const request = vi.spyOn(api.system, 'backgroundFailures');
    const { container } = renderWithProviders(<BackgroundJobFailures />);
    expect(container).toBeEmptyDOMElement();
    expect(request).not.toHaveBeenCalled();
  });

  it('distinguishes unavailable status from no recorded failures', async () => {
    vi.spyOn(api.system, 'backgroundFailures').mockRejectedValue(new Error('private backend detail'));
    renderWithProviders(<BackgroundJobFailures />);
    expect(await screen.findByRole('status')).toHaveTextContent('Unable to load background job status.');
    expect(screen.queryByText(/No recorded/)).not.toBeInTheDocument();
    expect(screen.queryByText(/private backend/)).not.toBeInTheDocument();
  });

  it('shows empty state after a successful read', async () => {
    const request = vi.spyOn(api.system, 'backgroundFailures').mockResolvedValue({ failures: [] });
    renderWithProviders(<BackgroundJobFailures />);
    await waitFor(() => expect(request).toHaveBeenCalledOnce());
    expect(await screen.findByText('No recorded background job failures.')).toBeInTheDocument();
  });

  it('never displays an unknown raw reason', async () => {
    vi.spyOn(api.system, 'backgroundFailures').mockResolvedValue({ failures: [{
      job: 'title', agent_id: '', agent_name: null, reason: 'private backend detail', count: 1, last_time: 0,
    }] });
    renderWithProviders(<BackgroundJobFailures />);
    expect(await screen.findByText('The background job failed.')).toBeInTheDocument();
    expect(screen.queryByText(/private backend/)).not.toBeInTheDocument();
  });
});
