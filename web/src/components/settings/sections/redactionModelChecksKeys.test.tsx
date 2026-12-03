import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { RedactionKeysCard } from './RedactionKeysCard';

const stepUp = vi.hoisted(() => ({ ensure: vi.fn(), invalidate: vi.fn() }));
vi.mock('@/components/step-up/useAdminStepUp', () => ({ useAdminStepUp: () => ({ ...stepUp, dialog: null }) }));
const proof = Array(32).fill(7);

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { role: 'admin' } as never });
  stepUp.ensure.mockResolvedValue(proof);
  mockWsClient.call.mockImplementation((method: string) => {
    if (method === 'agents.list') return Promise.resolve({ agents: [{ name: 'helper', display_name: 'Helper' }] });
    if (method === 'mfa.status') return Promise.resolve({ enabled: true, factors: { totp: true } });
    return Promise.resolve({ ok: true });
  });
});

describe('model checks key controls', () => {
  it('does not list key owners for employees', () => {
    useAuthStore.setState({ user: { role: 'employee' } as never });
    renderWithProviders(<RedactionKeysCard organization />);
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
  it('requires the explanation and step-up before sending the canonical subject', async () => {
    renderWithProviders(<RedactionKeysCard organization />);
    await userEvent.click(await screen.findByRole('button', { name: 'Rotate key for Helper' }));
    expect(mockWsClient.call).not.toHaveBeenCalledWith('redaction.keys.rotate', expect.anything());
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.keys.rotate', { subject: 'agent:helper', step_up_csrf: proof }));
    expect(stepUp.ensure).toHaveBeenCalled();
    expect(await screen.findByRole('status')).toHaveTextContent('Key rotated.');
    expect(screen.getByRole('button', { name: 'Rotate key for Company-wide' })).toBeInTheDocument();
  });
  it('does not rotate when strengthened confirmation is cancelled', async () => {
    stepUp.ensure.mockResolvedValue(null);
    renderWithProviders(<RedactionKeysCard organization={false} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Rotate key for Helper' }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    await waitFor(() => expect(stepUp.ensure).toHaveBeenCalled());
    expect(mockWsClient.call).not.toHaveBeenCalledWith('redaction.keys.rotate', expect.anything());
    expect(screen.queryByText('Company-wide')).not.toBeInTheDocument();
  });
  it('disables rotation when no authenticator is enrolled', async () => {
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'agents.list'
      ? { agents: [{ name: 'helper', display_name: 'Helper' }] }
      : { enabled: false, factors: { totp: false } }));
    renderWithProviders(<RedactionKeysCard organization={false} />);
    expect(await screen.findByRole('button', { name: 'Rotate key for Helper' })).toBeDisabled();
    expect(screen.getByRole('link', { name: 'Go to account settings' })).toHaveAttribute('href', '/me/account');
  });
  it('reports an uncertain rotation instead of success', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'agents.list') return Promise.resolve({ agents: [{ name: 'helper', display_name: 'Helper' }] });
      if (method === 'mfa.status') return Promise.resolve({ enabled: true, factors: { totp: true } });
      return Promise.reject(new Error('unavailable'));
    });
    renderWithProviders(<RedactionKeysCard organization={false} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Rotate key for Helper' }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    expect(await screen.findByRole('status')).toHaveTextContent('Rotation could not be confirmed.');
    expect(stepUp.invalidate).toHaveBeenCalled();
  });
});
