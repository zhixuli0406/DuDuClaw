import { beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { act, screen } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import type { LicenseSnapshot } from '@/lib/api';
import { LicenseExpiryBanner } from './LicenseExpiryBanner';

const FINGERPRINT = 'macos-uuid-v2:5b43082f0123456789abcdef67c9abcd';

const commercial: LicenseSnapshot = {
  tier: 'self_host_pro',
  mode: 'commercial',
  installed: true,
  days_until_expiry: 120,
  days_since_phone_home: 2,
  grace_days_remaining: 28,
  phone_home_overdue: false,
  binding_format: 'macos_uuid_v2',
};

function show(snapshot: LicenseSnapshot) {
  mockWsClient.call.mockImplementation(async (method: string) => {
    if (method === 'license.status') return snapshot;
    return null;
  });
  return renderWithProviders(<LicenseExpiryBanner />);
}

async function settle() {
  await vi.waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('license.status'));
  await act(async () => {
    await Promise.resolve();
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never, bindings: [] });
  useConnectionStore.setState({ state: 'authenticated' });
});

describe('license reminder banners (RM235 §3.6)', () => {
  it('shows a yellow banner while a rebind waits for the account holder', async () => {
    show({ ...commercial, rebind_state: 'pending' });
    expect(await screen.findByRole('status')).toHaveTextContent('waiting for the account holder');
    expect(screen.getByRole('status')).toHaveTextContent('The license is working');
    expect(screen.queryByText(FINGERPRINT)).not.toBeInTheDocument();
  });

  it('says an NFR rebind was sent and is waiting on the manufacturer', async () => {
    show({ ...commercial, rebind_state: 'pending_manufacturer', nfr: true });
    expect(await screen.findByRole('status')).toHaveTextContent('request has been sent');
  });

  it.each(['rejected', 'expired', 'closed'] as const)('warns when the rebind is %s and the license still works', async (state) => {
    show({ ...commercial, rebind_state: state });
    expect(await screen.findByRole('status')).toHaveTextContent('refused or has expired');
    expect(screen.getByRole('status')).toHaveTextContent('The license is working');
  });

  it('shows how many days the phone-home is overdue and how much grace is left', async () => {
    const user = userEvent.setup();
    show({
      ...commercial,
      phone_home_overdue: true,
      days_since_phone_home: 12,
      grace_days_remaining: 20,
    });
    const banner = await screen.findByRole('status');
    expect(banner).toHaveTextContent('for 12 days');
    expect(banner).toHaveTextContent('20 days of grace remain');
    await user.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('uses a red banner, with no dismiss button, when 7 or fewer grace days remain', async () => {
    show({
      ...commercial,
      phone_home_overdue: true,
      days_since_phone_home: 23,
      grace_days_remaining: 7,
      rebind_state: 'pending',
    });
    const banner = await screen.findByRole('alert');
    expect(banner).toHaveTextContent('In 7 days this license drops to the free edition');
    expect(screen.queryByRole('button', { name: 'Dismiss' })).not.toBeInTheDocument();
    expect(screen.queryByText(/account holder/)).not.toBeInTheDocument();
    expect(screen.queryByText(/grace remain/)).not.toBeInTheDocument();
  });

  it('does not raise the grace banner above 7 days', async () => {
    show({ ...commercial, grace_days_remaining: 8, phone_home_overdue: false });
    await settle();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.queryByText(/free edition/)).not.toBeInTheDocument();
  });

  it('keeps a completed migration and a pending conversion off the cross-page banner', async () => {
    show({ ...commercial, binding_migration: 'migrated', binding_format: 'macos_uuid_v2' });
    await settle();
    expect(screen.queryByText(/new machine identity/)).not.toBeInTheDocument();
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('does not banner a legacy binding that will convert on the next sync', async () => {
    show({ ...commercial, binding_format: 'legacy_hash', binding_migration: 'pending_auto' });
    await settle();
    expect(screen.queryByText(/will convert to the new style/)).not.toBeInTheDocument();
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('adds the automatic-request line when a mismatch already sent a rebind', async () => {
    show({
      ...commercial,
      mode: 'opensource',
      tier: 'open_source',
      validation_warning: 'machine_mismatch',
      rebind_state: 'pending',
    });
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('does not match the licensed machine');
    expect(alert).toHaveTextContent('sent to the vendor automatically');
    expect(alert).not.toHaveTextContent('The license is working');
    expect(alert).not.toHaveTextContent(FINGERPRINT);
  });

  it.each(['machine_mismatch', 'weak_binding', 'grace_period_expired'] as const)(
    'says automatic rebind is off for %s when nothing was sent',
    async (warning) => {
      show({
        ...commercial,
        mode: 'opensource',
        tier: 'open_source',
        validation_warning: warning,
        binding_migration: 'needs_approval',
        rebind_state: null,
      });
      const alert = await screen.findByRole('alert');
      expect(alert).toHaveTextContent('Automatic binding changes are turned off');
      expect(alert).toHaveTextContent('duduclaw license rebind');
      expect(alert).not.toHaveTextContent(FINGERPRINT);
    },
  );

  it.each(['manager', 'operator', 'viewer'] as const)('hides the new banners from %s', async (role) => {
    useAuthStore.setState({ user: { id: 'u', role } as never, bindings: [] });
    show({
      ...commercial,
      days_until_expiry: 120,
      rebind_state: 'pending',
      phone_home_overdue: true,
      days_since_phone_home: 12,
      grace_days_remaining: 3,
      binding_migration: 'migrated',
      validation_warning: 'machine_mismatch',
    });
    if (role === 'manager') await settle();
    expect(screen.queryByText(/account holder/)).not.toBeInTheDocument();
    expect(screen.queryByText(/free edition/)).not.toBeInTheDocument();
    expect(screen.queryByText(/sent to the vendor automatically/)).not.toBeInTheDocument();
    expect(screen.queryByText(/does not match/)).not.toBeInTheDocument();
    expect(screen.queryByText(FINGERPRINT)).not.toBeInTheDocument();
  });

  it('still shows the expiry banner to a manager, without the admin phone-home reminder', async () => {
    useAuthStore.setState({ user: { id: 'u', role: 'manager' } as never, bindings: [] });
    show({
      ...commercial,
      days_until_expiry: 3,
      phone_home_overdue: true,
      days_since_phone_home: 12,
      grace_days_remaining: 20,
    });
    expect(await screen.findByText(/expires in 3 days/)).toBeInTheDocument();
    expect(screen.queryByText(/has not finished syncing/)).not.toBeInTheDocument();
  });
});
