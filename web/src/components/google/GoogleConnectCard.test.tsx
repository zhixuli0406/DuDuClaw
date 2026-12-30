import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { api } from '@/lib/api';
import { buildGcpStepUrls } from '@/lib/google-onboarding';
import { GoogleConnectCard } from './GoogleConnectCard';

const STEP_URLS = buildGcpStepUrls({ lockedProjectId: 'duduclaw-app-482913' });

beforeEach(() => {
  vi.restoreAllMocks();
  vi.spyOn(api.googleCredentials, 'get').mockResolvedValue({
    integration_enabled: true,
    effective: 'none',
    required_scopes: [],
    service_account: { configured: false, error: '' },
    apps_script: { configured: false, error: '' },
  });
  vi.spyOn(api.googleCredentials, 'set').mockResolvedValue({ ok: true, mode: 'oauth' });
  vi.spyOn(api.mcp, 'oauthStatus').mockResolvedValue({ authenticated: false, expires_at: null, connected_at: null });
});

describe('GoogleConnectCard', () => {
  it('separates Credentials Stored from Account OAuth Authorized and shows proactive Connect card', () => {
    renderWithProviders(
      <GoogleConnectCard
        existingApp={{
          available: true,
          client_id: '123456.apps.googleusercontent.com',
          has_secret: true,
          secret_masked: '••••9f3c',
        }}
        connection={{
          connected: false,
          account_email: null,
          status: 'disconnected',
        }}
        stepUrls={STEP_URLS}
        onAuthorized={vi.fn()}
      />,
    );

    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('Credentials stored');
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Not authorized yet');
    expect(screen.getByTestId('google-recovery-credentials_stored_not_connected')).toBeInTheDocument();
    expect(screen.getByTestId('google-connect-action-card')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Connect Google account now' })).toBeDisabled();
  });

  it('requires GoogleDataDisclosure and surfaces popup-blocked fallback when window.open returns null', async () => {
    vi.spyOn(api.mcp, 'oauthStart').mockResolvedValue({
      auth_url: 'https://accounts.google.com/o/oauth2/v2/auth?state=xyz',
      state: 'xyz',
    });
    vi.spyOn(window, 'open').mockReturnValue(null);

    renderWithProviders(
      <GoogleConnectCard
        existingApp={{
          available: true,
          client_id: '123456.apps.googleusercontent.com',
          has_secret: true,
          secret_masked: '••••9f3c',
        }}
        connection={{
          connected: false,
          account_email: null,
          status: 'disconnected',
        }}
        stepUrls={STEP_URLS}
        onAuthorized={vi.fn()}
      />,
    );

    await userEvent.click(screen.getByRole('checkbox', { name: /understand how my Google data is accessed/i }));
    await userEvent.click(screen.getByRole('button', { name: 'Connect Google account now' }));

    await waitFor(() =>
      expect(screen.getByTestId('google-connect-manual-fallback')).toHaveTextContent(/blocked the new window/i),
    );
    expect(screen.getByRole('link', { name: /Open Google sign-in page/i })).toHaveAttribute(
      'href',
      'https://accounts.google.com/o/oauth2/v2/auth?state=xyz',
    );
  });

  it('blocks new connections fail-closed when revocationLocked is active', () => {
    renderWithProviders(
      <GoogleConnectCard
        existingApp={{
          available: true,
          client_id: '123456.apps.googleusercontent.com',
          has_secret: true,
          secret_masked: '••••9f3c',
        }}
        connection={{
          connected: false,
          account_email: null,
          status: 'revocation_locked',
        }}
        revocationLocked
        stepUrls={STEP_URLS}
        onAuthorized={vi.fn()}
      />,
    );

    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent(/revocation lock/i);
    expect(screen.getByTestId('google-recovery-revocation_locked')).toBeInTheDocument();
    expect(screen.queryByTestId('google-connect-action-card')).not.toBeInTheDocument();
  });
});
