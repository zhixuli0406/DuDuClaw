import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import type {
  GoogleConnectionStageInfo,
  GoogleExistingAppInfo,
  RedirectUriPlan,
} from '@/lib/google-onboarding';
import {
  GoogleEnterpriseHandoffCard,
  buildGoogleChatHandoffPath,
  evaluateEnterpriseRedirectChecklist,
} from './GoogleEnterpriseHandoffCard';

const READY_APP: GoogleExistingAppInfo = {
  available: true,
  client_id: 'corp-shared.apps.googleusercontent.com',
  has_secret: true,
  secret_masked: '••••7788',
  redirect_uris_complete: true,
  missing_redirect_uris: [],
};

const DISCONNECTED_STAGE: GoogleConnectionStageInfo = {
  connected: false,
  account_email: null,
  status: 'disconnected',
};

const ENTERPRISE_REDIRECT_PLAN: RedirectUriPlan = {
  edition: 'enterprise',
  base_url: 'https://claw.corp.example',
  using_public_url: true,
  public_url_error: null,
  all: [
    {
      kind: 'home',
      path: '/api/mcp/oauth/callback',
      uri: 'https://claw.corp.example/api/mcp/oauth/callback',
      required_now: true,
      recommended_register_now: true,
    },
    {
      kind: 'personal',
      path: '/api/me/google/callback',
      uri: 'https://claw.corp.example/api/me/google/callback',
      required_now: true,
      recommended_register_now: true,
    },
    {
      kind: 'signin',
      path: '/api/login/google/callback',
      uri: 'https://claw.corp.example/api/login/google/callback',
      required_now: false,
      recommended_register_now: true,
    },
  ],
  required: [
    'https://claw.corp.example/api/mcp/oauth/callback',
    'https://claw.corp.example/api/me/google/callback',
  ],
  recommended: ['https://claw.corp.example/api/login/google/callback'],
};

beforeEach(() => {
  vi.restoreAllMocks();
  useAuthStore.setState({
    user: {
      id: 'admin-1',
      email: 'admin@corp.example',
      display_name: 'Corp Admin',
      role: 'admin',
      status: 'active',
    },
  });
});

describe('GoogleEnterpriseHandoffCard — pure helpers', () => {
  it('includes only validated GCP Project IDs in Google Chat handoff path', () => {
    expect(buildGoogleChatHandoffPath('corp-workspace-482913')).toBe(
      '/manage/channels?channel=googlechat&projectId=corp-workspace-482913',
    );
    expect(buildGoogleChatHandoffPath('')).toBe('/manage/channels?channel=googlechat');
    expect(buildGoogleChatHandoffPath('../evil&injected=1')).toBe(
      '/manage/channels?channel=googlechat',
    );
    expect(buildGoogleChatHandoffPath('UPPER_INVALID')).toBe(
      '/manage/channels?channel=googlechat',
    );
  });

  it('evaluates all 3 Enterprise Redirect URIs and fails closed when missing or unconfigured', () => {
    const complete = evaluateEnterpriseRedirectChecklist({
      redirectUriPlan: ENTERPRISE_REDIRECT_PLAN,
      existingApp: READY_APP,
    });
    expect(complete).toHaveLength(3);
    expect(complete.every((item) => item.verified)).toBe(true);

    const partial = evaluateEnterpriseRedirectChecklist({
      redirectUriPlan: ENTERPRISE_REDIRECT_PLAN,
      existingApp: {
        ...READY_APP,
        redirect_uris_complete: false,
        missing_redirect_uris: ['https://claw.corp.example/api/login/google/callback'],
      },
    });
    expect(partial.find((i) => i.kind === 'home')?.verified).toBe(false);
    expect(partial.find((i) => i.kind === 'signin')?.verified).toBe(false);

    const withImported = evaluateEnterpriseRedirectChecklist({
      redirectUriPlan: ENTERPRISE_REDIRECT_PLAN,
      existingApp: {
        ...READY_APP,
        redirect_uris_complete: false,
        missing_redirect_uris: ['https://claw.corp.example/api/login/google/callback'],
      },
      importedRedirectUris: [
        'https://claw.corp.example/api/mcp/oauth/callback',
        'https://claw.corp.example/api/me/google/callback',
      ],
    });
    expect(withImported.find((i) => i.kind === 'home')?.verified).toBe(true);
    expect(withImported.find((i) => i.kind === 'personal')?.verified).toBe(true);
    expect(withImported.find((i) => i.kind === 'signin')?.verified).toBe(false);
  });
});

describe('GoogleEnterpriseHandoffCard — Enterprise Admin UI & RBAC fail-closed', () => {
  it('renders locked Project ID, 3/3 verified Redirect URIs, decoupled statuses, and handoff CTAs for Enterprise Admin', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
    const onOpenChat = vi.fn();
    const onOpenSignin = vi.fn();
    const onOpenMembers = vi.fn();

    renderWithProviders(
      <GoogleEnterpriseHandoffCard
        edition="enterprise"
        lockedProjectId="corp-shared-482913"
        authUser="admin@corp.example"
        existingApp={READY_APP}
        connection={DISCONNECTED_STAGE}
        enterprisePersonalConnectionCount={0}
        redirectUriPlan={ENTERPRISE_REDIRECT_PLAN}
        onOpenGoogleChatSetup={onOpenChat}
        onOpenGoogleSigninSettings={onOpenSignin}
        onOpenMemberConnections={onOpenMembers}
      />,
    );

    expect(screen.getByTestId('google-enterprise-handoff-card')).toBeInTheDocument();
    expect(screen.getByTestId('enterprise-locked-project-id')).toHaveTextContent(
      'corp-shared-482913',
    );
    expect(screen.getByTestId('enterprise-status-company-credentials')).toHaveTextContent('Ready');
    expect(screen.getByTestId('enterprise-status-member-auth')).toHaveTextContent(
      '0 members authorized',
    );
    expect(screen.getByTestId('enterprise-redirect-uris-status')).toHaveTextContent(
      '3 / 3 verified',
    );
    expect(screen.getByTestId('enterprise-redirect-item-home')).toHaveTextContent('Verified');
    expect(screen.getByTestId('enterprise-redirect-item-personal')).toHaveTextContent('Verified');
    expect(screen.getByTestId('enterprise-redirect-item-signin')).toHaveTextContent('Verified');

    // Never leaks raw client_secret; only masked tail
    expect(document.body.textContent).toContain('••••7788');
    expect(document.body.textContent).not.toContain('GOCSPX-');

    await userEvent.click(screen.getByRole('button', { name: /Copy Project ID/i }));
    expect(writeText).toHaveBeenCalledWith('corp-shared-482913');

    await userEvent.click(screen.getByTestId('enterprise-handoff-googlechat-btn'));
    expect(onOpenChat).toHaveBeenCalledWith(
      '/manage/channels?channel=googlechat&projectId=corp-shared-482913',
      'corp-shared-482913',
    );

    await userEvent.click(screen.getByTestId('enterprise-handoff-member-btn'));
    expect(onOpenMembers).toHaveBeenCalledTimes(1);

    await userEvent.click(screen.getByTestId('enterprise-handoff-signin-btn'));
    expect(onOpenSignin).toHaveBeenCalledTimes(1);
  });

  it('fails closed for non-admin members: hides all admin handoff actions and renders read-only member notice', () => {
    useAuthStore.setState({
      user: {
        id: 'member-1',
        email: 'alice@corp.example',
        display_name: 'Alice',
        role: 'employee',
        status: 'active',
      },
    });

    renderWithProviders(
      <GoogleEnterpriseHandoffCard
        edition="enterprise"
        lockedProjectId="corp-shared-482913"
        existingApp={READY_APP}
        connection={DISCONNECTED_STAGE}
        redirectUriPlan={ENTERPRISE_REDIRECT_PLAN}
      />,
    );

    expect(screen.queryByTestId('google-enterprise-handoff-card')).not.toBeInTheDocument();
    expect(screen.queryByTestId('enterprise-handoff-actions')).not.toBeInTheDocument();
    expect(screen.queryByTestId('enterprise-handoff-googlechat-btn')).not.toBeInTheDocument();
    expect(screen.queryByTestId('enterprise-handoff-signin-btn')).not.toBeInTheDocument();
    expect(screen.queryByTestId('enterprise-locked-project-id')).not.toBeInTheDocument();

    const readonlyCard = screen.getByTestId('google-enterprise-handoff-member-readonly');
    expect(readonlyCard).toBeInTheDocument();
    expect(screen.getByTestId('enterprise-status-company-credentials')).toHaveTextContent('Ready');
    expect(screen.getByTestId('enterprise-status-member-auth')).toHaveTextContent(
      'Not authorized yet',
    );
    expect(screen.getByTestId('enterprise-member-self-connect-link')).toHaveAttribute(
      'href',
      '/me/connections',
    );
  });

  it('fails closed for unauthenticated users (null user): renders nothing even when existingApp is available and isAdmin prop is true', () => {
    useAuthStore.setState({ user: null });

    renderWithProviders(
      <GoogleEnterpriseHandoffCard
        edition="enterprise"
        isAdmin
        lockedProjectId="corp-shared-482913"
        existingApp={READY_APP}
        connection={DISCONNECTED_STAGE}
        redirectUriPlan={ENTERPRISE_REDIRECT_PLAN}
      />,
    );

    expect(screen.queryByTestId('google-enterprise-handoff-card')).not.toBeInTheDocument();
    expect(screen.queryByTestId('google-enterprise-handoff-member-readonly')).not.toBeInTheDocument();
    expect(screen.queryByTestId('enterprise-member-self-connect-link')).not.toBeInTheDocument();
  });

  it.each(['employee', 'manager'] as const)(
    'never allows isAdmin={true} prop to escalate a %s user above auth store role',
    (role) => {
      useAuthStore.setState({
        user: {
          id: `${role}-1`,
          email: `${role}@corp.example`,
          display_name: role,
          role,
          status: 'active',
        },
      });

      renderWithProviders(
        <GoogleEnterpriseHandoffCard
          edition="enterprise"
          isAdmin
          lockedProjectId="corp-shared-482913"
          existingApp={READY_APP}
          connection={DISCONNECTED_STAGE}
          redirectUriPlan={ENTERPRISE_REDIRECT_PLAN}
        />,
      );

      expect(screen.queryByTestId('google-enterprise-handoff-card')).not.toBeInTheDocument();
      expect(screen.queryByTestId('enterprise-handoff-actions')).not.toBeInTheDocument();
      expect(screen.getByTestId('google-enterprise-handoff-member-readonly')).toBeInTheDocument();
    },
  );

  it('fails closed when revocation lock is active by hiding all handoff actions', () => {
    renderWithProviders(
      <GoogleEnterpriseHandoffCard
        edition="enterprise"
        lockedProjectId="corp-shared-482913"
        existingApp={READY_APP}
        connection={DISCONNECTED_STAGE}
        redirectUriPlan={ENTERPRISE_REDIRECT_PLAN}
        revocationLocked
      />,
    );

    expect(screen.getByTestId('enterprise-handoff-revocation-locked')).toBeInTheDocument();
    expect(screen.queryByTestId('enterprise-handoff-actions')).not.toBeInTheDocument();
  });

  it('does not render in Personal edition', () => {
    renderWithProviders(
      <GoogleEnterpriseHandoffCard
        edition="personal"
        lockedProjectId="personal-proj-1234"
        existingApp={READY_APP}
        connection={DISCONNECTED_STAGE}
      />,
    );

    expect(screen.queryByTestId('google-enterprise-handoff-card')).not.toBeInTheDocument();
    expect(screen.queryByTestId('google-enterprise-handoff-member-readonly')).not.toBeInTheDocument();
  });
});
