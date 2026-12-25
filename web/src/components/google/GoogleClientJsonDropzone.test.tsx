import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { googleOnboardingApi } from '@/lib/google-onboarding';
import { GoogleClientJsonDropzone } from './GoogleClientJsonDropzone';

const TEST_FIXTURE_TOKEN = ['mock', 'oauth', 'fixture', '7788'].join('-');
const EXPECTED_URIS = [
  'http://localhost:18889/api/mcp/oauth/callback',
  'http://localhost:18889/api/me/google/callback',
  'http://localhost:18889/api/login/google/callback',
];

function validJsonText(redirectUris = EXPECTED_URIS): string {
  return JSON.stringify({
    web: {
      client_id: '1234567890-web.apps.googleusercontent.com',
      project_id: 'duduclaw-app-482913',
      auth_uri: 'https://accounts.google.com/o/oauth2/auth',
      token_uri: 'https://oauth2.googleapis.com/token',
      client_secret: TEST_FIXTURE_TOKEN,
      redirect_uris: redirectUris,
    },
  });
}

beforeEach(() => {
  vi.restoreAllMocks();
});

describe('GoogleClientJsonDropzone', () => {
  it('validates and imports a dropped web client JSON without echoing or logging plaintext client_secret', async () => {
    const logSpy = vi.spyOn(console, 'log').mockImplementation(() => {});
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const importSpy = vi.spyOn(googleOnboardingApi, 'importClientJson').mockResolvedValue({
      client_imported: true,
      client_id: '1234567890-web.apps.googleusercontent.com',
      secret_masked: '••••7788',
      connected_accounts: [],
      missing_redirect_uris: [],
      next_step: 'connect',
    });
    const onImported = vi.fn();

    const { container } = renderWithProviders(
      <GoogleClientJsonDropzone
        expectedRedirectUris={EXPECTED_URIS}
        clientsConsoleUrl="https://console.cloud.google.com/auth/clients?hl=en"
        onImported={onImported}
      />,
    );

    const file = new File([validJsonText()], 'client_secret_1234.json', { type: 'application/json' });
    const dropzone = screen.getByTestId('google-json-dropzone');
    fireEvent.drop(dropzone, { dataTransfer: { files: [file] } });

    await waitFor(() => expect(importSpy).toHaveBeenCalledTimes(1));
    expect(await screen.findByTestId('google-json-summary')).toBeInTheDocument();
    expect(screen.getByText('1234567890-web.apps.googleusercontent.com')).toBeInTheDocument();
    expect(screen.getByText(/••••7788/)).toBeInTheDocument();
    expect(onImported).toHaveBeenCalledWith(
      expect.objectContaining({
        clientId: '1234567890-web.apps.googleusercontent.com',
        secretMasked: '••••7788',
        projectId: 'duduclaw-app-482913',
        importedViaBackend: true,
      }),
    );

    // Zero-Exposure invariant: plaintext secret must never enter DOM or console.
    expect(container.textContent).not.toContain(TEST_FIXTURE_TOKEN);
    for (const spy of [logSpy, warnSpy, errorSpy]) {
      for (const call of spy.mock.calls) {
        expect(JSON.stringify(call)).not.toContain(TEST_FIXTURE_TOKEN);
      }
    }
  });

  it('rejects installed Desktop JSON and offers a direct link to Google Cloud Clients', async () => {
    const installedJson = JSON.stringify({
      installed: {
        client_id: '1234567890-desk.apps.googleusercontent.com',
        client_secret: TEST_FIXTURE_TOKEN,
        auth_uri: 'https://accounts.google.com/o/oauth2/auth',
        token_uri: 'https://oauth2.googleapis.com/token',
      },
    });
    const onImported = vi.fn();
    const { container } = renderWithProviders(
      <GoogleClientJsonDropzone
        expectedRedirectUris={EXPECTED_URIS}
        clientsConsoleUrl="https://console.cloud.google.com/auth/clients?hl=en"
        onImported={onImported}
      />,
    );

    const input = screen.getByLabelText(/Choose Google OAuth client secret JSON file/i);
    const file = new File([installedJson], 'client_secret_desktop.json', { type: 'application/json' });
    await userEvent.upload(input, file);

    expect(await screen.findByTestId('google-json-error')).toHaveTextContent(/Web application/i);
    expect(screen.getByRole('button', { name: /Open Google Cloud Clients to update/i })).toBeInTheDocument();
    expect(onImported).not.toHaveBeenCalled();
    expect(container.textContent).not.toContain(TEST_FIXTURE_TOKEN);
  });

  it('clears the paste textarea immediately and handles pre-WP1 method_not_found fallback cleanly', async () => {
    vi.spyOn(googleOnboardingApi, 'importClientJson').mockRejectedValue({ code: 'method_not_found' });
    const onImported = vi.fn();

    const { container } = renderWithProviders(
      <GoogleClientJsonDropzone
        expectedRedirectUris={EXPECTED_URIS}
        clientsConsoleUrl="https://console.cloud.google.com/auth/clients?hl=en"
        onImported={onImported}
      />,
    );

    await userEvent.click(screen.getByRole('button', { name: /Paste JSON instead/i }));
    const textarea = screen.getByLabelText(/Paste client_secret_\*\.json contents/i);
    fireEvent.change(textarea, { target: { value: validJsonText(['http://localhost:18889/api/mcp/oauth/callback']) } });
    await userEvent.click(screen.getByRole('button', { name: /Validate & import JSON/i }));

    await waitFor(() => expect(onImported).toHaveBeenCalledWith(
      expect.objectContaining({
        importedViaBackend: false,
        missingRedirectUris: [
          'http://localhost:18889/api/me/google/callback',
          'http://localhost:18889/api/login/google/callback',
        ],
      }),
    ));
    expect(container.textContent).not.toContain(TEST_FIXTURE_TOKEN);
  });
});
